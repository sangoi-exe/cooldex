//! Exercises how transcript checkpoints interact with model requests and turn completion.

use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codex_core::TurnInput;
use codex_core::TurnInputRequest;
use codex_core::TurnInputSubmission;
use codex_core::UserMessageAdmission;
use codex_core::UserMessageAdmissionError;
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_core::config::Config;
use codex_extension_api::ContextualUserFragment;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionMetrics;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::TurnInputContext;
use codex_extension_api::TurnInputContributor;
use codex_features::Feature;
use codex_history::InitialHistory;
use codex_history::ResumedHistory;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::mcp::ClientMcpExtensions;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::InputModality;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::TurnSettingsUpdate;
use codex_protocol::protocol::TurnSettingsUpdateOutcome;
use codex_protocol::turn_input::TurnInputMode;
use codex_protocol::user_input::UserInput;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutRecorder;
use codex_state::DirectionalThreadSpawnEdgeStatus;
use codex_thread_store::AppendThreadItemsParams;
use codex_thread_store::AppendThreadItemsResult;
use codex_thread_store::ArchiveThreadParams;
use codex_thread_store::CreateThreadParams;
use codex_thread_store::DeleteThreadParams;
use codex_thread_store::InMemoryThreadStore;
use codex_thread_store::ListThreadsParams;
use codex_thread_store::LoadThreadHistoryParams;
use codex_thread_store::PersistContext;
use codex_thread_store::ReadThreadByRolloutPathParams;
use codex_thread_store::ReadThreadParams;
use codex_thread_store::ResumeThreadParams;
use codex_thread_store::StoredModelContext;
use codex_thread_store::StoredThread;
use codex_thread_store::StoredThreadHistory;
use codex_thread_store::ThreadPage;
use codex_thread_store::ThreadStore;
use codex_thread_store::ThreadStoreFuture;
use codex_thread_store::UpdateThreadMetadataParams;
use core_test_support::hooks::trust_discovered_hooks;
use core_test_support::responses;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::json;
use test_case::test_case;
use tokio::sync::Barrier;
use tokio::sync::Mutex;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::time::timeout;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckpointPolicy {
    Preparation,
    Background,
    Synchronous,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputKind {
    User,
    UserSteer,
    ToolOutput,
}

#[derive(Clone, Copy)]
enum FirstInputKind {
    User,
    InterAgentCommunication,
}

#[derive(Debug)]
struct PendingCheckpoint {
    thread_id: ThreadId,
    context: PersistContext,
    complete: oneshot::Sender<()>,
}

/// Records one checkpoint and gates it only when its persistence must be synchronous.
struct GatedCheckpointStore {
    inner: InMemoryThreadStore,
    policy: CheckpointPolicy,
    armed: AtomicBool,
    arm_on: Option<PersistContext>,
    checkpoint_context: Option<PersistContext>,
    checkpoints: mpsc::UnboundedSender<PendingCheckpoint>,
    next_flush: Mutex<Option<Arc<Barrier>>>,
}

macro_rules! delegate_store_methods {
    ($(fn $name:ident($param:ident: $params:ty) -> $result:ty;)*) => {
        $(fn $name(&self, $param: $params) -> ThreadStoreFuture<'_, $result> {
            ThreadStore::$name(&self.inner, $param)
        })*
    };
}

impl ThreadStore for GatedCheckpointStore {
    fn as_any(&self) -> &dyn Any {
        self
    }

    delegate_store_methods! {
        fn create_thread(params: CreateThreadParams) -> ();
        fn resume_thread(params: ResumeThreadParams) -> Arc<Vec<RolloutItem>>;
        fn append_items(params: AppendThreadItemsParams) -> Option<AppendThreadItemsResult>;
        fn install_compaction(params: AppendThreadItemsParams) -> Option<AppendThreadItemsResult>;
        fn discard_thread(thread_id: ThreadId) -> ();
        fn load_history(params: LoadThreadHistoryParams) -> StoredThreadHistory;
        // Merge-safety anchor: full-history spawn reads the parent context before it can reach the child checkpoint.
        fn load_latest_model_context(params: LoadThreadHistoryParams) -> StoredModelContext;
        fn read_thread(params: ReadThreadParams) -> StoredThread;
        fn read_thread_by_rollout_path(params: ReadThreadByRolloutPathParams) -> StoredThread;
        fn list_threads(params: ListThreadsParams) -> ThreadPage;
        fn archive_thread(params: ArchiveThreadParams) -> ();
        fn unarchive_thread(params: ArchiveThreadParams) -> StoredThread;
        fn delete_thread(params: DeleteThreadParams) -> ();
        fn shutdown_thread(thread_id: ThreadId) -> ();
    }

    fn flush_thread(&self, thread_id: ThreadId) -> ThreadStoreFuture<'_, ()> {
        Box::pin(async move {
            let gate = self.next_flush.lock().await.take();
            if let Some(gate) = gate {
                // Let the test submit input while this flush is still in progress.
                gate.wait().await;
                gate.wait().await;
            }
            self.inner.flush_thread(thread_id).await
        })
    }

    fn update_thread_metadata(
        &self,
        params: UpdateThreadMetadataParams,
    ) -> ThreadStoreFuture<'_, Option<StoredThread>> {
        Box::pin(async move {
            if self.policy == CheckpointPolicy::Preparation {
                std::future::pending::<()>().await;
            }
            self.inner.update_thread_metadata(params).await
        })
    }

    fn record_thread_metadata(
        &self,
        params: UpdateThreadMetadataParams,
    ) -> ThreadStoreFuture<'_, ()> {
        Box::pin(async move { self.inner.update_thread_metadata(params).await.map(|_| ()) })
    }

    fn persist_thread(
        &self,
        thread_id: ThreadId,
        context: PersistContext,
    ) -> ThreadStoreFuture<'_, ()> {
        Box::pin(async move {
            if self.arm_on == Some(context) {
                self.armed.store(true, Ordering::SeqCst);
            }
            if self.policy == CheckpointPolicy::Preparation
                && context == PersistContext::ThreadPreparation
            {
                return Ok(());
            }
            let should_checkpoint = self
                .checkpoint_context
                .is_none_or(|checkpoint_context| checkpoint_context == context);
            if should_checkpoint && self.armed.swap(false, Ordering::SeqCst) {
                let (complete, completed) = oneshot::channel();
                self.checkpoints
                    .send(PendingCheckpoint {
                        thread_id,
                        context,
                        complete,
                    })
                    .expect("checkpoint receiver should stay alive");
                if self.policy == CheckpointPolicy::Synchronous
                    || !context.allows_background_persistence()
                {
                    completed.await.expect("test should complete checkpoint");
                }
            }
            self.inner.persist_thread(thread_id, context).await
        })
    }
}

#[test_case(CheckpointPolicy::Background, InputKind::User; "background_user_input")]
#[test_case(CheckpointPolicy::Background, InputKind::UserSteer; "explicit_steered_user_input")]
#[test_case(CheckpointPolicy::Synchronous, InputKind::User; "synchronous_store")]
#[test_case(CheckpointPolicy::Background, InputKind::ToolOutput; "tool_output_stays_synchronous")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steered_input_checkpoint_controls_next_request(
    policy: CheckpointPolicy,
    input_kind: InputKind,
) -> anyhow::Result<()> {
    let (first_completed, first_completion) = oneshot::channel();
    let (second_completed, second_completion) = oneshot::channel();
    let (server, _completions) = start_streaming_sse_server(vec![
        vec![
            StreamingSseChunk {
                gate: None,
                body: responses::sse(vec![
                    responses::ev_response_created("first"),
                    responses::ev_message_item_added("first-message", ""),
                    responses::ev_output_text_delta("original answer"),
                ]),
            },
            StreamingSseChunk {
                gate: Some(first_completion),
                body: responses::sse(vec![
                    responses::ev_assistant_message("first-message", "original answer"),
                    responses::ev_completed("first"),
                ]),
            },
        ],
        vec![StreamingSseChunk {
            gate: Some(second_completion),
            body: responses::sse(vec![
                responses::ev_response_created("second"),
                responses::ev_completed("second"),
            ]),
        }],
    ])
    .await;
    let (checkpoints, mut checkpoint_requests) = mpsc::unbounded_channel();
    let store = Arc::new(GatedCheckpointStore {
        inner: InMemoryThreadStore::default(),
        policy,
        armed: AtomicBool::new(false),
        arm_on: None,
        checkpoint_context: None,
        checkpoints,
        next_flush: Mutex::default(),
    });
    let base_url = format!("{}/v1", server.uri());
    let config_server = responses::start_mock_server().await;
    let test = test_codex()
        .with_thread_store(store.clone())
        .with_config(move |config| {
            config.model_provider.base_url = Some(base_url);
        })
        .build_with_auto_env(&config_server)
        .await?;
    let first = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "first prompt".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let TurnInputSubmission::Started { turn_id, .. } = first else {
        panic!("first input should start a turn");
    };
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::AgentMessageContentDelta(_))
    })
    .await;
    store.armed.store(true, Ordering::SeqCst);
    let input = match input_kind {
        InputKind::User | InputKind::UserSteer => {
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "steered input".to_string(),
                text_elements: Vec::new(),
            }])
        }
        InputKind::ToolOutput => {
            TurnInputRequest::new(TurnInput::ResponseItem(serde_json::from_value(json!({
                "type": "function_call_output",
                "name": "send_message_to_thread",
                "namespace": "codex_app",
                "output": "steered input",
            }))?))
        }
    }
    .with_responses_metadata(Some(HashMap::from([(
        "admission_marker".to_owned(),
        "steered".to_owned(),
    )])));
    // Merge-safety anchor: both steering entry points and standalone outputs preserve the accepted turn and client metadata through real queue consumption and the existing checkpoint boundary.
    if input_kind == InputKind::UserSteer {
        assert_eq!(
            test.codex.steer_turn(input, turn_id.clone()).await?,
            codex_core::SteerSubmission::Steered {
                turn_id: turn_id.clone()
            }
        );
    } else {
        assert_eq!(
            test.codex.start_or_steer_turn(input).await?,
            TurnInputSubmission::Steered {
                root_turn_id: turn_id.clone(),
                turn_id: turn_id.clone()
            }
        );
    }
    assert!(checkpoint_requests.try_recv().is_err());
    first_completed
        .send(())
        .expect("finish the started message");
    let checkpoint = timeout(Duration::from_secs(10), checkpoint_requests.recv())
        .await?
        .expect("Core should checkpoint the accepted input");
    assert_eq!(
        checkpoint.context,
        match input_kind {
            InputKind::User | InputKind::UserSteer => PersistContext::SteeredUserInput,
            InputKind::ToolOutput => PersistContext::Standard,
        }
    );
    let should_overlap =
        policy == CheckpointPolicy::Background && input_kind != InputKind::ToolOutput;
    if !should_overlap {
        assert!(
            timeout(
                Duration::from_millis(50),
                server.wait_for_request_count(/*count*/ 2)
            )
            .await
            .is_err()
        );
        checkpoint.complete.send(()).expect("complete checkpoint");
    }
    timeout(
        Duration::from_secs(10),
        server.wait_for_request_count(/*count*/ 2),
    )
    .await?;
    let requests = server.requests().await;
    assert_eq!(requests.len(), 2);
    assert!(!String::from_utf8_lossy(&requests[0]).contains("steered input"));
    assert!(String::from_utf8_lossy(&requests[1]).contains("steered input"));
    let first_request: serde_json::Value = serde_json::from_slice(&requests[0])?;
    let next_request: serde_json::Value = serde_json::from_slice(&requests[1])?;
    let first_turn_metadata: serde_json::Value = serde_json::from_str(
        first_request["client_metadata"]["x-codex-turn-metadata"]
            .as_str()
            .expect("first request must carry structured turn metadata"),
    )?;
    let next_turn_metadata: serde_json::Value = serde_json::from_str(
        next_request["client_metadata"]["x-codex-turn-metadata"]
            .as_str()
            .expect("next request must carry structured turn metadata"),
    )?;
    assert_eq!(
        first_turn_metadata["admission_marker"],
        serde_json::Value::Null
    );
    assert_eq!(next_turn_metadata["admission_marker"], "steered");
    assert_eq!(first_turn_metadata["turn_id"], turn_id);
    assert_eq!(next_turn_metadata["turn_id"], turn_id);
    assert_eq!(
        next_request["input"]
            .to_string()
            .matches("steered input")
            .count(),
        1,
        "accepted input must reach the same turn exactly once"
    );
    second_completed
        .send(())
        .expect("finish follow-up inference");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

struct Preparations(AtomicUsize);

impl TurnInputContributor for Preparations {
    fn contribute<'a>(
        &'a self,
        _input: TurnInputContext<'a>,
        _extension_metrics: Option<Arc<dyn ExtensionMetrics>>,
        _session_store: &'a ExtensionData,
        _thread_store: &'a ExtensionData,
        _turn_store: &'a ExtensionData,
    ) -> ExtensionFuture<'a, Vec<Box<dyn ContextualUserFragment + Send>>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Vec::new() })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LateSteer {
    Text,
    Document,
    RefusedPhoto,
    BlockedDocument,
    BlockedText,
    BothBlocked,
    TextAndBlockedDocument,
    InjectionAndBlockedDocument,
}

impl LateSteer {
    fn has_hook(self) -> bool {
        !matches!(self, Self::Document | Self::RefusedPhoto)
    }

    fn switches_model(self) -> bool {
        matches!(self, Self::Text | Self::TextAndBlockedDocument)
    }

    fn includes_text(self) -> bool {
        matches!(
            self,
            Self::Text | Self::BlockedText | Self::BothBlocked | Self::TextAndBlockedDocument
        )
    }

    fn includes_document(self) -> bool {
        matches!(
            self,
            Self::Document
                | Self::BlockedDocument
                | Self::BothBlocked
                | Self::TextAndBlockedDocument
                | Self::InjectionAndBlockedDocument
        )
    }

    fn reopens(self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Document
                | Self::TextAndBlockedDocument
                | Self::InjectionAndBlockedDocument
        )
    }
}

fn install_late_prompt_hook(home: &std::path::Path, steer: LateSteer) {
    let script = home.join("late_prompt.py");
    let block_text = matches!(steer, LateSteer::BlockedText | LateSteer::BothBlocked);
    let hold_text = steer.switches_model();
    std::fs::write(
        &script,
        r#"import json, sys, time
from pathlib import Path
home = Path(__file__).parent
prompt = json.load(sys.stdin)["prompt"]
with (home / "prompts.jsonl").open("a", encoding="utf-8") as log:
    print(json.dumps(prompt), file=log)
if prompt == "late steer" and sys.argv[1] == "true":
    (home / "held").touch()
    while not (home / "release").exists():
        time.sleep(0.01)
if prompt.startswith("late document: ") or (prompt == "late steer" and sys.argv[2] == "true"):
    print(json.dumps({"decision": "block", "reason": "late prompt blocked"}))
"#,
    )
    .expect("write prompt hook");
    let hooks = json!({"hooks": {"UserPromptSubmit": [{"hooks": [{
        "type": "command",
        "command": format!("python3 \"{}\" {hold_text} {block_text}", script.display())
    }]}]}});
    std::fs::write(home.join("hooks.json"), hooks.to_string()).expect("write hooks");
}

fn assert_deferred_mail(request: &responses::ResponsesRequest) {
    let messages = request.inputs_of_type("agent_message");
    let [message] = messages.as_slice() else {
        panic!("expected one deferred message, got {messages:?}");
    };
    assert_eq!(message["author"], "/root/worker");
    assert_eq!(message["recipient"], "/root");
    assert_eq!(
        message["content"],
        json!([{"type": "input_text", "text": "deferred update"}])
    );
}

async fn update_model_during_text_hook(test: &TestCodex, turn_id: &str) -> anyhow::Result<()> {
    let home = test.codex_home_path();
    core_test_support::fs_wait::wait_for_path_exists(home.join("held"), Duration::from_secs(10))
        .await?;
    let (reply, outcome) = oneshot::channel();
    test.codex
        .submit(Op::TurnSettings {
            turn_id: turn_id.to_string(),
            update: TurnSettingsUpdate {
                model: Some("late-text-model".into()),
                ..Default::default()
            },
            reply,
        })
        .await?;
    let applied = timeout(Duration::from_secs(10), outcome).await;
    std::fs::write(home.join("release"), "")?;
    assert_eq!(applied??, TurnSettingsUpdateOutcome::Applied);
    Ok(())
}

async fn final_flush_fixture(
    server: &wiremock::MockServer,
    steer: LateSteer,
) -> anyhow::Result<(TestCodex, Arc<Preparations>, Arc<Barrier>)> {
    let (checkpoints, _checkpoint_requests) = mpsc::unbounded_channel();
    let store = Arc::new(GatedCheckpointStore {
        inner: InMemoryThreadStore::default(),
        policy: CheckpointPolicy::Synchronous,
        armed: AtomicBool::new(false),
        arm_on: None,
        checkpoint_context: None,
        checkpoints,
        next_flush: Mutex::default(),
    });
    let preparations = Arc::new(Preparations(AtomicUsize::new(0)));
    let mut extensions = ExtensionRegistryBuilder::<Config>::new();
    extensions.turn_input_contributor(preparations.clone());
    let mut builder = test_codex()
        .with_extensions(Arc::new(extensions.build()))
        .with_thread_store(store.clone());
    if steer == LateSteer::RefusedPhoto {
        builder = builder.with_model_info_override("gpt-5.4", |model| {
            model.input_modalities = vec![InputModality::Text];
        });
    }
    if steer.has_hook() {
        builder = builder
            .with_pre_build_hook(move |home| install_late_prompt_hook(home, steer))
            .with_config(trust_discovered_hooks);
    }
    if steer.switches_model() {
        builder = builder
            .with_model_info_override("late-text-model", |_| {})
            .with_model("gpt-5.5")
            .with_config(|config| {
                config
                    .features
                    .enable(Feature::StepModelSwitching)
                    .expect("enable model switching");
            });
    }
    let test = if steer.includes_document() {
        builder.build(server).await?
    } else {
        builder.build_with_auto_env(server).await?
    };
    let flush = Arc::new(Barrier::new(/*n*/ 2));
    *store.next_flush.lock().await = Some(flush.clone());
    Ok((test, preparations, flush))
}

// Merge-safety anchor: a refused steer must not reopen preparation or deferred mail, or erase the flushed answer.
#[test_case(LateSteer::Text; "accepted_text")]
#[test_case(LateSteer::Document; "accepted_document")]
#[test_case(LateSteer::BlockedText; "blocked_text")]
#[test_case(LateSteer::BothBlocked; "blocked_text_then_blocked_document")]
#[test_case(LateSteer::TextAndBlockedDocument; "accepted_text_then_blocked_document")]
#[test_case(LateSteer::InjectionAndBlockedDocument; "notified_injection_with_blocked_document")]
#[test_case(LateSteer::RefusedPhoto; "refused_photo")]
#[test_case(LateSteer::BlockedDocument; "blocked_document")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_during_final_flush(steer: LateSteer) -> anyhow::Result<()> {
    let server = responses::start_mock_server().await;
    let answer = |id, text| {
        responses::sse(vec![
            responses::ev_response_created(id),
            responses::ev_assistant_message(id, text),
            responses::ev_completed(id),
        ])
    };
    let mut answers = vec![answer("first", "original answer")];
    if steer.reopens() {
        answers.push(answer("second", "answer to the steer"));
    } else {
        // A fresh prompt samples first. Leave a non-final boundary for deferred mail.
        answers.push(responses::sse(vec![
            responses::ev_response_created("next"),
            responses::ev_reasoning_item("reading", &["Reading the prompt"], &[]),
            responses::ev_completed("next"),
        ]));
        answers.push(answer("delivery", "received mail"));
    }
    let responses = responses::mount_sse_sequence(&server, answers).await;
    let (test, preparations, flush) = final_flush_fixture(&server, steer).await?;
    let user_message = |text: &str, client_id| {
        TurnInputRequest::new(TurnInput::UserInput {
            content: vec![UserInput::Text {
                text: text.to_string(),
                text_elements: Vec::new(),
            }],
            client_id,
        })
    };
    let TurnInputSubmission::Started {
        turn_id,
        root_turn_id,
    } = test
        .codex
        .start_or_steer_turn(user_message("first prompt", None))
        .await?
    else {
        panic!("expected a new turn");
    };

    // The regular task returned its first answer and is flushing before it completes the turn.
    timeout(Duration::from_secs(10), flush.wait()).await?;
    assert_eq!(responses.requests().len(), 1);
    assert_eq!(preparations.0.load(Ordering::SeqCst), 1);
    // Keep the injection independent: no native mail can account for its extra request.
    if steer == LateSteer::InjectionAndBlockedDocument {
        assert!(
            test.codex
                .inject_if_running(vec![responses::user_message_item("notified context")])
                .await
                .is_ok()
        );
    } else {
        test.codex
            .submit(Op::InterAgentCommunication {
                communication: InterAgentCommunication::new(
                    AgentPath::try_from("/root/worker").expect("valid agent path"),
                    AgentPath::root(),
                    Vec::new(),
                    "deferred update".to_string(),
                    /*trigger_turn*/ false,
                ),
                start_options: Default::default(),
            })
            .await?;
    }
    if steer.includes_text() {
        let request = user_message("late steer", Some("steer-id".to_string()));
        assert_eq!(
            timeout(
                Duration::from_secs(10),
                test.codex.start_or_steer_turn(request)
            )
            .await??,
            TurnInputSubmission::Steered {
                turn_id: turn_id.clone(),
                root_turn_id
            }
        );
    }
    let path = test.cwd_path().join("document.txt");
    let document = format!("late document: {}", path.display());
    let mode = TurnInputMode::Steer {
        expected_turn_id: turn_id.clone(),
    };
    let receipt = if steer.includes_document() {
        std::fs::write(&path, "synthetic document")?;
        let request = user_message(&document, Some("document-id".to_string()));
        let UserMessageRouting::Pending(receipt) = timeout(
            Duration::from_secs(10),
            test.codex.submit_user_input_for_recording(
                request,
                mode,
                Some(UserMessageAttachment::LocalDocument(path)),
            ),
        )
        .await?
        .expect("route document") else {
            panic!("expected a pending document during flush");
        };
        Some(receipt)
    } else {
        if steer == LateSteer::RefusedPhoto {
            let mut request = user_message("late steer", Some("steer-id".to_string()));
            let TurnInput::UserInput { content, .. } = &mut request.input else {
                unreachable!();
            };
            content.push(UserInput::Image {
                image: ImageReference::Inline {
                    image_url: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==".into(),
                },
                detail: None,
            });
            let routed = timeout(
                Duration::from_secs(10),
                test.codex.submit_user_input_for_recording(
                    request,
                    mode,
                    Some(UserMessageAttachment::Image),
                ),
            )
            .await?;
            assert!(matches!(
                routed,
                Err(UserMessageAdmissionError::Admission(_))
            ));
        }
        None
    };
    flush.wait().await;
    let home = test.codex_home_path();
    if steer.switches_model() {
        update_model_during_text_hook(&test, &turn_id).await?;
    }
    if let Some(receipt) = receipt {
        let result = timeout(Duration::from_secs(10), receipt).await?;
        if steer == LateSteer::Document {
            assert_eq!(
                result.expect("record document"),
                UserMessageAdmission::Steered {
                    turn_id: turn_id.clone()
                }
            );
        } else {
            assert!(matches!(
                result,
                Err(UserMessageAdmissionError::RejectedByHook)
            ));
        }
    }

    let mut starts = 0;
    let mut client_ids = Vec::new();
    let EventMsg::TurnComplete(completed) = wait_for_event(&test.codex, |event| {
        match event {
            EventMsg::TurnStarted(_) => starts += 1,
            EventMsg::UserMessage(message) => {
                client_ids.extend(message.client_id.clone());
            }
            _ => {}
        }
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await
    else {
        unreachable!();
    };
    assert_eq!(completed.turn_id, turn_id);
    assert_eq!(starts, 1);
    assert!(completed.error.is_none());
    if steer.has_hook() {
        let prompts = std::fs::read_to_string(home.join("prompts.jsonl"))?
            .lines()
            .map(serde_json::from_str::<String>)
            .collect::<Result<Vec<_>, _>>()?;
        let mut expected = vec!["first prompt"];
        if steer.includes_text() {
            expected.push("late steer");
        }
        if steer.includes_document() {
            expected.push(&document);
        }
        assert_eq!(prompts, expected);
    }
    if !steer.reopens() {
        assert_eq!(
            completed.last_agent_message.as_deref(),
            Some("original answer")
        );
        assert!(client_ids.is_empty());
        assert_eq!(responses.requests().len(), 1);
        assert_eq!(preparations.0.load(Ordering::SeqCst), 1);
        test.submit_text_turn("next prompt").await?;
        let requests = responses.requests();
        assert_eq!(requests.len(), 3);
        assert!(
            requests[1]
                .message_input_texts("user")
                .iter()
                .any(|text| text == "next prompt")
        );
        assert!(requests[1].inputs_of_type("agent_message").is_empty());
        assert_deferred_mail(&requests[2]);
        assert!(
            !requests[2]
                .message_input_texts("user")
                .iter()
                .any(|text| text.contains("late steer") || text.contains("late document:"))
        );
        return Ok(());
    }
    assert_eq!(
        completed.last_agent_message.as_deref(),
        Some("answer to the steer")
    );
    let requests = responses.requests();
    assert_eq!(requests.len(), 2);
    if steer != LateSteer::InjectionAndBlockedDocument {
        assert_deferred_mail(&requests[1]);
    }
    if steer.switches_model() {
        assert_eq!(requests[0].body_json()["model"], "gpt-5.5");
        assert_eq!(requests[1].body_json()["model"], "late-text-model");
    }
    let expected = match steer {
        LateSteer::Document => {
            assert_eq!(client_ids, ["document-id"]);
            document.as_str()
        }
        LateSteer::InjectionAndBlockedDocument => {
            assert!(client_ids.is_empty());
            "notified context"
        }
        LateSteer::Text | LateSteer::TextAndBlockedDocument => {
            assert_eq!(client_ids, ["steer-id"]);
            "late steer"
        }
        _ => unreachable!(),
    };
    let late_input = requests[1]
        .message_input_texts("user")
        .into_iter()
        .filter(|text| text.starts_with("late ") || text == "notified context")
        .collect::<Vec<_>>();
    assert_eq!(late_input, [expected]);
    Ok(())
}

#[test_case(FirstInputKind::User; "user_input")]
#[test_case(FirstInputKind::InterAgentCommunication; "inter_agent_communication")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preparation_and_first_sampling_do_not_wait_for_durable_metadata(
    input_kind: FirstInputKind,
) -> anyhow::Result<()> {
    let (complete, completion) = oneshot::channel();
    let (server, _completions) = start_streaming_sse_server(vec![vec![StreamingSseChunk {
        gate: Some(completion),
        body: responses::sse(vec![
            responses::ev_response_created("first"),
            responses::ev_completed("first"),
        ]),
    }]])
    .await;
    let (checkpoints, mut checkpoint_requests) = mpsc::unbounded_channel();
    let store = Arc::new(GatedCheckpointStore {
        inner: InMemoryThreadStore::default(),
        policy: CheckpointPolicy::Preparation,
        armed: AtomicBool::new(false),
        arm_on: None,
        checkpoint_context: None,
        checkpoints,
        next_flush: Mutex::default(),
    });
    let base_url = format!("{}/v1", server.uri());
    let config_server = responses::start_mock_server().await;
    let test = test_codex()
        .with_thread_store(store.clone())
        .with_config(move |config| config.model_provider.base_url = Some(base_url))
        .build_with_auto_env(&config_server)
        .await?;
    store.armed.store(true, Ordering::SeqCst);
    timeout(Duration::from_secs(10), test.codex.inject_response_items(vec![serde_json::from_value(json!({
        "type": "message", "role": "developer", "content": [{"type": "input_text", "text": "prepared context"}]
    }))?])).await??;
    assert!(checkpoint_requests.try_recv().is_err());
    match input_kind {
        FirstInputKind::User => {
            assert!(matches!(
                test.codex
                    .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
                        text: "first prompt".to_string(),
                        text_elements: Vec::new(),
                    }]))
                    .await?,
                TurnInputSubmission::Started { .. }
            ));
        }
        FirstInputKind::InterAgentCommunication => {
            test.codex
                .submit(Op::InterAgentCommunication {
                    communication: InterAgentCommunication::new(
                        AgentPath::try_from("/root/worker").expect("valid agent path"),
                        AgentPath::root(),
                        /*other_recipients*/ Vec::new(),
                        "first prompt".to_string(),
                        /*trigger_turn*/ true,
                    ),
                    start_options: Default::default(),
                })
                .await?;
        }
    }
    let checkpoint = timeout(Duration::from_secs(10), checkpoint_requests.recv())
        .await?
        .expect("first execution checkpoint");
    assert_eq!(
        checkpoint.context,
        match input_kind {
            FirstInputKind::User => PersistContext::TurnStart,
            // Mailbox work enters through the pending-input drain, even on its first turn.
            FirstInputKind::InterAgentCommunication => PersistContext::SteeredUserInput,
        }
    );
    timeout(
        Duration::from_secs(10),
        server.wait_for_request_count(/*count*/ 1),
    )
    .await?;
    let requests = server.requests().await;
    assert_eq!(requests.len(), 1);
    let request: serde_json::Value = serde_json::from_slice(&requests[0])?;
    let prepared_input = request["input"]
        .as_array()
        .expect("request input")
        .iter()
        .flat_map(|item| {
            item["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(move |content| {
                    let text = content["text"].as_str()?;
                    matches!(text, "prepared context" | "first prompt").then(|| {
                        (
                            item["role"]
                                .as_str()
                                .or_else(|| item["author"].as_str())
                                .expect("message role or agent author"),
                            text,
                        )
                    })
                })
        })
        .collect::<Vec<_>>();
    let first_input_author = match input_kind {
        FirstInputKind::User => "user",
        FirstInputKind::InterAgentCommunication => {
            let communication = request["input"]
                .as_array()
                .expect("request input")
                .iter()
                .find(|item| item["type"] == "agent_message")
                .expect("accepted communication should reach the model");
            assert_eq!(communication["recipient"], "/root");
            "/root/worker"
        }
    };
    assert_eq!(
        prepared_input,
        vec![
            ("developer", "prepared context"),
            (first_input_author, "first prompt")
        ]
    );
    drop(checkpoint.complete);
    complete.send(()).expect("complete inference");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_preparation_is_durable_before_first_input_and_survives_restart() -> anyhow::Result<()>
{
    const PREPARED_CONTEXT: &str = "prepared context persisted before first input";
    const FIRST_PROMPT: &str = "first prompt after restart";

    let server = responses::start_mock_server().await;
    let mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("first-response"),
            responses::ev_assistant_message("first-message", "prepared context restored"),
            responses::ev_completed("first-response"),
        ]),
    )
    .await;
    let mut builder = test_codex();
    let initial = builder.build_with_auto_env(&server).await?;
    let prepared: ResponseItem = serde_json::from_value(json!({
        "type": "message",
        "id": "msg_preparation_before_input",
        "role": "developer",
        "content": [{"type": "input_text", "text": PREPARED_CONTEXT}],
    }))?;
    initial
        .codex
        .inject_response_items(vec![prepared.clone()])
        .await?;

    // Read disk before shutdown or a first turn can add another durability barrier.
    let rollout_path = initial.codex.rollout_path().expect("local rollout path");
    let (items, _, parse_errors) = RolloutRecorder::load_rollout_items(&rollout_path).await?;
    let persisted_preparation = items
        .into_iter()
        .filter_map(|item| match item {
            RolloutItem::ResponseItem(envelope) if envelope.item.id() == prepared.id() => {
                // Core preserves this ID and adds runtime turn/creation-time metadata.
                Some(responses::strip_metadata(envelope.item))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!((parse_errors, persisted_preparation), (0, vec![prepared]));
    assert!(mock.requests().is_empty());

    initial.codex.shutdown_and_wait().await?;
    let thread_id = initial.session_configured.thread_id;
    initial.thread_manager.remove_thread(&thread_id).await;
    // Reopen persisted context by ID through a new store.
    let store = codex_core::ThreadStoreBuilder::from_config(
        &initial.config,
        codex_core::init_state_db(&initial.config).await,
    )
    .build();
    let context = store
        .load_latest_model_context(LoadThreadHistoryParams {
            thread_id,
            include_archived: false,
        })
        .await?;
    let resumed = initial
        .thread_manager
        .resume_thread_with_history(
            initial.config.clone(),
            InitialHistory::Resumed(ResumedHistory {
                history_revision: context.revision,
                conversation_id: context.thread_id,
                history: Arc::new(context.items),
                rollout_path: Some(rollout_path),
            }),
            initial.thread_manager.auth_manager(),
            /*parent_trace*/ None,
            ClientMcpExtensions::default(),
        )
        .await?;
    assert!(!Arc::ptr_eq(&initial.codex, &resumed.thread));
    resumed
        .thread
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: FIRST_PROMPT.to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    wait_for_event(&resumed.thread, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let input = mock.single_request().input();
    let prepared_input = input
        .iter()
        .flat_map(|item| {
            item["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(move |content| {
                    let text = content["text"].as_str()?;
                    matches!(text, PREPARED_CONTEXT | FIRST_PROMPT)
                        .then(|| (item["role"].as_str().expect("message role"), text))
                })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        prepared_input,
        vec![("developer", PREPARED_CONTEXT), ("user", FIRST_PROMPT)]
    );
    resumed.thread.shutdown_and_wait().await?;
    Ok(())
}

#[derive(Clone, Copy)]
enum SpawnCaller {
    NativeV1,
    NativeV2,
}

#[test_case(SpawnCaller::NativeV1; "native_v1")]
#[test_case(SpawnCaller::NativeV2; "native_v2")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_spawn_discards_provisional_child(caller: SpawnCaller) -> anyhow::Result<()> {
    let server = responses::start_mock_server().await;
    let (checkpoints, mut checkpoint_requests) = mpsc::unbounded_channel();
    let store = Arc::new(GatedCheckpointStore {
        inner: InMemoryThreadStore::default(),
        policy: CheckpointPolicy::Synchronous,
        armed: AtomicBool::new(false),
        arm_on: Some(PersistContext::SubagentSpawn),
        checkpoint_context: Some(PersistContext::Standard),
        checkpoints,
        next_flush: Mutex::default(),
    });
    let test = test_codex()
        .with_thread_store(store)
        .with_config(move |config| {
            config.agent_max_depth = 1;
            if matches!(caller, SpawnCaller::NativeV2) {
                config
                    .features
                    .enable(Feature::MultiAgentV2)
                    .expect("enable V2");
            }
            config
                .features
                .enable(Feature::Collab)
                .expect("enable collaboration");
        })
        .build_with_auto_env(&server)
        .await?;
    let (namespace, arguments) = match caller {
        SpawnCaller::NativeV1 => (
            "multi_agent_v1",
            json!({"message":"child startup task", "task_name":"worker", "fork_context":true}),
        ),
        SpawnCaller::NativeV2 => (
            "collaboration",
            json!({"message":"child startup task", "task_name":"worker", "fork_turns":"all"}),
        ),
    };
    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_function_call_with_namespace(
                "spawn-checkpoint",
                namespace,
                "spawn_agent",
                &arguments.to_string(),
            ),
            responses::ev_completed("parent-spawn"),
        ]),
    )
    .await;

    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "parent context to inherit".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let checkpoint = timeout(Duration::from_secs(10), checkpoint_requests.recv())
        .await?
        .expect("child history should reach its durability barrier");
    let child = test.thread_manager.get_thread(checkpoint.thread_id).await?;
    let state_db = codex_core::init_state_db(&test.config)
        .await
        .expect("state db should be enabled");

    test.codex.submit(Op::Interrupt).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnAborted(_))
    })
    .await;
    timeout(Duration::from_secs(10), child.wait_until_terminated()).await?;
    timeout(Duration::from_secs(10), async {
        while test
            .thread_manager
            .get_thread(checkpoint.thread_id)
            .await
            .is_ok()
        {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    timeout(Duration::from_secs(10), async {
        loop {
            let open_children = state_db
                .list_thread_spawn_children_with_status(
                    test.session_configured.thread_id,
                    DirectionalThreadSpawnEdgeStatus::Open,
                )
                .await?;
            let closed_children = state_db
                .list_thread_spawn_children_with_status(
                    test.session_configured.thread_id,
                    DirectionalThreadSpawnEdgeStatus::Closed,
                )
                .await?;
            if open_children.is_empty() && closed_children == vec![checkpoint.thread_id] {
                return Ok::<(), anyhow::Error>(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await??;

    test.codex.shutdown_and_wait().await?;
    Ok(())
}
