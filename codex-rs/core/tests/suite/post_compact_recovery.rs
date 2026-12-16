use std::any::Any;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use codex_core::TurnInputSubmission;
use codex_core::compact::SUMMARIZATION_PROMPT;
use codex_core::config::Constrained;
use codex_core::config::ThreadStoreConfig;
use codex_features::Feature;
use codex_history::HandoffPreparation;
use codex_history::PostCompactRecoveryPayloadKind;
use codex_history::RolloutItem;
use codex_login::CodexAuth;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::items::TurnItem;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::request_user_input::RequestUserInputAnswer;
use codex_protocol::request_user_input::RequestUserInputResponse;
use codex_protocol::user_input::UserInput;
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
use codex_thread_store::StoredThread;
use codex_thread_store::StoredThreadHistory;
use codex_thread_store::ThreadPage;
use codex_thread_store::ThreadStore;
use codex_thread_store::ThreadStoreError;
use codex_thread_store::ThreadStoreFuture;
use codex_thread_store::UpdateThreadMetadataParams;
use core_test_support::fs_wait;
use core_test_support::hooks::trust_discovered_hooks;
use core_test_support::responses::ResponsesRequest;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_completed_with_tokens;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_function_call_with_namespace;
use core_test_support::responses::ev_reasoning_item;
use core_test_support::responses::ev_reasoning_item_added;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_pre_compact_handoff_once;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::responses::start_websocket_server;
use core_test_support::skip_if_no_network;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::submit_thread_settings;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::json;
use test_case::test_case;
use tokio::sync::oneshot;

// Merge-safety anchor: persisted rollout tests use codex_rollout's canonical JSONL decoder.

const FIRST_USER: &str = "historical user request";
const FIRST_REPLY: &str = "historical assistant response";
const SUMMARY: &str = "bounded compact summary";
const LIVE_USER: &str = "continue only the live work";
const PRE_STOP_REPLY: &str = "draft before stop hook";
const STOP_CONTINUATION_PROMPT: &str = "continue after the blocking stop hook";
const AFTER_RECOVERY_USER: &str = "start a genuinely new turn";
const STEER_DURING_STOP: &str = "steer while the stop hook is waiting";
const CUSTOM_RECOVERY_INSTRUCTIONS: &str = "Use the configured post-compact recovery instructions.";

type RecoveryFragment = (usize, (String, String));

fn user_turn(text: &str) -> codex_protocol::turn_input::TurnInputRequest {
    codex_protocol::turn_input::TurnInputRequest::user_input(vec![UserInput::Text {
        text: text.to_string(),
        text_elements: Vec::new(),
    }])
}

fn test_rollout_path(test: &TestCodex) -> PathBuf {
    test.session_configured
        .rollout_path
        .clone()
        .expect("rollout path")
}

fn read_rollout_items(path: &Path) -> Vec<RolloutItem> {
    super::read_rollout(path)
        .expect("read rollout")
        .lines()
        .map(|line| codex_rollout::parse_rollout_line(line).expect("parse rollout line"))
        .map(|line| line.item)
        .collect()
}

fn matching_recovery_fragments(
    request: &ResponsesRequest,
    expected_role: &str,
    expected_content_type: &str,
    marker: &str,
) -> Vec<RecoveryFragment> {
    request
        .input()
        .into_iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let id = item.get("id").and_then(serde_json::Value::as_str)?;
            let content = item
                .get("content")
                .and_then(serde_json::Value::as_array)
                .and_then(|content| content.first())?;
            let text = content.get("text").and_then(serde_json::Value::as_str)?;
            (item.get("role").and_then(serde_json::Value::as_str) == Some(expected_role)
                && content.get("type").and_then(serde_json::Value::as_str)
                    == Some(expected_content_type)
                && text.starts_with(marker))
            .then(|| (index, (id.to_string(), text.to_string())))
        })
        .collect()
}

fn recovery_fragment(
    request: &ResponsesRequest,
    expected_role: &str,
    expected_content_type: &str,
    marker: &str,
) -> RecoveryFragment {
    let matches =
        matching_recovery_fragments(request, expected_role, expected_content_type, marker);
    assert_eq!(
        matches.len(),
        1,
        "request should contain exactly one {expected_role}/{expected_content_type} item starting with {marker}"
    );
    matches.into_iter().next().expect("one recovery fragment")
}

fn recovery_fragments(request: &ResponsesRequest) -> (RecoveryFragment, Option<RecoveryFragment>) {
    let mut handoff = matching_recovery_fragments(
        request,
        "assistant",
        "output_text",
        "<post_compact_handoff>",
    );
    let handoff_carrier_count = request
        .input()
        .iter()
        .filter(|item| {
            item.get("content")
                .and_then(serde_json::Value::as_array)
                .and_then(|content| content.first())
                .and_then(|content| content.get("text"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| text.starts_with("<post_compact_handoff>"))
        })
        .count();
    assert_eq!(
        handoff.len(),
        handoff_carrier_count,
        "every post-compact handoff carrier must use assistant/output_text"
    );
    assert!(
        handoff.len() <= 1,
        "request should contain at most one post-compact handoff item"
    );
    (
        recovery_fragment(
            request,
            "developer",
            "input_text",
            "<post_compact_recovery>",
        ),
        handoff.pop(),
    )
}

fn assert_no_recovery_fragments(request: &ResponsesRequest) {
    let serialized = serde_json::to_string(&request.input()).expect("serialize request input");
    assert!(!serialized.contains("<post_compact_recovery>"));
    assert!(!serialized.contains("<post_compact_handoff>"));
}

fn assert_pending_marker_without_application(items: &[RolloutItem]) {
    assert!(
        items.iter().any(|item| matches!(
            item,
            RolloutItem::Compacted(compacted)
                if compacted.post_compact_recovery.is_some()
        )),
        "the durable compaction marker should remain pending"
    );
    assert!(
        !items
            .iter()
            .any(|item| matches!(item, RolloutItem::PostCompactRecoveryApplied(_))),
        "a request without a successful normal response must not write application proof"
    );
}

fn block_post_compact_recovery_in_rollout(path: &Path) -> Result<()> {
    let mut compacted_count = 0;
    let path = codex_rollout::active_rollout_path(path)?;
    let lines = fs::read_to_string(&path)?
        .lines()
        .map(|line| {
            let mut rollout_line: serde_json::Value = serde_json::from_str(line)?;
            if rollout_line["type"] == "compacted" {
                let marker = rollout_line
                    .pointer_mut("/payload/post_compact_recovery")
                    .expect("compacted rollout line should retain a recovery marker");
                marker["boundary_item_id"] = json!("mismatched-post-compact-recovery-boundary");
                compacted_count += 1;
            }
            serde_json::to_string(&rollout_line)
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(
        compacted_count, 1,
        "expected exactly one compacted rollout line"
    );
    fs::write(path, format!("{}\n", lines.join("\n")))?;
    Ok(())
}

async fn wait_for_successful_turn_complete(codex: &codex_core::CodexThread) {
    let EventMsg::TurnComplete(completed) =
        wait_for_event(codex, |event| matches!(event, EventMsg::TurnComplete(_))).await
    else {
        unreachable!("predicate guarantees a turn complete event");
    };
    assert_eq!(completed.error, None);
}

async fn wait_for_failed_turn_complete(codex: &codex_core::CodexThread) {
    let EventMsg::Error(error) =
        wait_for_event(codex, |event| matches!(event, EventMsg::Error(_))).await
    else {
        unreachable!("predicate guarantees an error event");
    };
    let EventMsg::TurnComplete(completed) =
        wait_for_event(codex, |event| matches!(event, EventMsg::TurnComplete(_))).await
    else {
        unreachable!("predicate guarantees a turn complete event");
    };
    assert_eq!(completed.error.as_ref(), Some(&error));
}

async fn wait_for_blocked_recovery_terminal_error(codex: &codex_core::CodexThread) {
    let EventMsg::Error(error) =
        wait_for_event(codex, |event| matches!(event, EventMsg::Error(_))).await
    else {
        unreachable!("predicate guarantees an error event");
    };
    assert_eq!(
        error.message,
        "Fatal error: post-compact recovery is blocked: boundary_mismatch"
    );
    let EventMsg::TurnComplete(completed) = wait_for_event(codex, |event| {
        assert!(
            !matches!(event, EventMsg::Error(_)),
            "blocked recovery must emit exactly one Error before TurnComplete"
        );
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await
    else {
        unreachable!("predicate guarantees a turn complete event");
    };
    assert_eq!(completed.error.as_ref(), Some(&error));
}

async fn wait_for_recovery_interrupt_event<F>(
    codex: &codex_core::CodexThread,
    expectation: &str,
    mut predicate: F,
) -> EventMsg
where
    F: FnMut(&EventMsg) -> bool,
{
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), codex.next_event())
            .await
            .unwrap_or_else(|_| panic!("timeout waiting for {expectation}"))
            .unwrap_or_else(|error| {
                panic!("event stream ended while waiting for {expectation}: {error}")
            });
        if predicate(&event.msg) {
            return event.msg;
        }
        match event.msg {
            EventMsg::Error(error) => {
                panic!("unexpected Error while waiting for {expectation}: {error:?}")
            }
            EventMsg::TurnAborted(aborted) => {
                panic!("unexpected TurnAborted while waiting for {expectation}: {aborted:?}")
            }
            EventMsg::TurnComplete(completed) => {
                panic!("unexpected TurnComplete while waiting for {expectation}: {completed:?}")
            }
            _ => {}
        }
    }
}

struct PendingRecoveryProofAppend {
    entered: oneshot::Sender<()>,
    failure: oneshot::Receiver<ThreadStoreError>,
    release: oneshot::Receiver<()>,
}

struct RecoveryProofAppendGate {
    entered: oneshot::Receiver<()>,
    failure: Option<oneshot::Sender<ThreadStoreError>>,
    release: oneshot::Sender<()>,
}

impl RecoveryProofAppendGate {
    async fn wait_until_entered(&mut self) {
        tokio::time::timeout(Duration::from_secs(10), &mut self.entered)
            .await
            .expect("post-compact recovery proof append should start")
            .expect("post-compact recovery proof append gate sender should remain open");
    }

    fn establish_failure(&mut self) {
        self.failure
            .take()
            .expect("recovery proof append gate should establish one failure")
            .send(ThreadStoreError::Internal {
                message: "injected post-compact recovery proof append failure".to_string(),
            })
            .expect("recovery proof append should remain blocked until release");
    }

    fn release(self) {
        self.release
            .send(())
            .expect("recovery proof append should remain blocked until release");
    }
}

struct GatedRecoveryProofStore {
    inner: InMemoryThreadStore,
    recovery_proof_append: Mutex<Option<PendingRecoveryProofAppend>>,
}

impl GatedRecoveryProofStore {
    fn gate_next_recovery_proof_append(&self) -> RecoveryProofAppendGate {
        let (entered_tx, entered_rx) = oneshot::channel();
        let (failure_tx, failure_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let mut gate = self
            .recovery_proof_append
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            gate.replace(PendingRecoveryProofAppend {
                entered: entered_tx,
                failure: failure_rx,
                release: release_rx,
            })
            .is_none(),
            "only one recovery proof append gate may be armed at a time"
        );
        RecoveryProofAppendGate {
            entered: entered_rx,
            failure: Some(failure_tx),
            release: release_tx,
        }
    }
}

macro_rules! delegate_recovery_proof_store_methods {
    ($(fn $name:ident($param:ident: $params:ty) -> $result:ty;)*) => {
        $(fn $name(&self, $param: $params) -> ThreadStoreFuture<'_, $result> {
            ThreadStore::$name(&self.inner, $param)
        })*
    };
}

impl ThreadStore for GatedRecoveryProofStore {
    fn as_any(&self) -> &dyn Any {
        self
    }

    delegate_recovery_proof_store_methods! {
        fn create_thread(params: CreateThreadParams) -> ();
        fn resume_thread(params: ResumeThreadParams) -> Arc<Vec<RolloutItem>>;
        fn install_compaction(params: AppendThreadItemsParams) -> Option<AppendThreadItemsResult>;
        fn discard_thread(thread_id: ThreadId) -> ();
        fn load_history(params: LoadThreadHistoryParams) -> StoredThreadHistory;
        fn read_thread(params: ReadThreadParams) -> StoredThread;
        fn read_thread_by_rollout_path(params: ReadThreadByRolloutPathParams) -> StoredThread;
        fn list_threads(params: ListThreadsParams) -> ThreadPage;
        fn archive_thread(params: ArchiveThreadParams) -> ();
        fn unarchive_thread(params: ArchiveThreadParams) -> StoredThread;
        fn delete_thread(params: DeleteThreadParams) -> ();
        fn flush_thread(thread_id: ThreadId) -> ();
        fn shutdown_thread(thread_id: ThreadId) -> ();
    }

    fn append_items(
        &self,
        params: AppendThreadItemsParams,
    ) -> ThreadStoreFuture<'_, Option<AppendThreadItemsResult>> {
        Box::pin(async move {
            let gate = params
                .items
                .iter()
                .any(|item| matches!(item, RolloutItem::PostCompactRecoveryApplied(_)))
                .then(|| {
                    self.recovery_proof_append
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                })
                .flatten();
            if let Some(gate) = gate {
                gate.entered
                    .send(())
                    .expect("test should observe the recovery proof append");
                let failure = gate
                    .failure
                    .await
                    .expect("test should establish the recovery proof append failure");
                gate.release
                    .await
                    .expect("test should release the recovery proof append");
                return Err(failure);
            }
            self.inner.append_items(params).await
        })
    }

    fn update_thread_metadata(
        &self,
        params: UpdateThreadMetadataParams,
    ) -> ThreadStoreFuture<'_, Option<StoredThread>> {
        self.inner.update_thread_metadata(params)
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
        self.inner.persist_thread(thread_id, context)
    }
}

async fn seed_and_compact(codex: &codex_core::CodexThread) -> Result<()> {
    codex.start_or_steer_turn(user_turn(FIRST_USER)).await?;
    wait_for_successful_turn_complete(codex).await;
    codex.submit(Op::Compact).await?;
    wait_for_successful_turn_complete(codex).await;
    Ok(())
}

#[test_case(false; "native_v1")]
#[test_case(true; "native_v2")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_history_child_inherits_same_turn_token_budget_recovery_application(
    multi_agent_v2: bool,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let test = test_codex()
        .with_config(move |config| {
            config.experimental_thread_store = ThreadStoreConfig::Local;
            config.update_plan_enabled = true;
            config.multi_agent_v2.preserve_fork_prefix = true;
            config
                .features
                .set_enabled(Feature::MultiAgentV2, multi_agent_v2)
                .expect("select native agent version");
            for feature in [Feature::TokenBudget, Feature::Collab] {
                config
                    .features
                    .enable(feature)
                    .expect("enable test feature");
            }
        })
        .build_with_auto_env(&server)
        .await?;
    let (namespace, arguments) = if multi_agent_v2 {
        (
            "collaboration",
            r#"{"task_name":"worker","message":"Inspect the project.","fork_turns":"all"}"#,
        )
    } else {
        (
            "multi_agent_v1",
            r#"{"message":"Inspect the project.","fork_context":true}"#,
        )
    };
    // V1 sanitizes tool calls and their outputs but retains partial answers.
    let mut partial = ev_assistant_message("progress", "The project inventory is ready.");
    partial["item"]["phase"] = json!("partial_answer");
    let responses = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_function_call("rollover", "new_context", "{}"),
                ev_completed("rollover-response"),
            ]),
            // A spawn tool can run before its own response is accepted. Consume recovery in a separate step of this turn.
            sse(vec![
                partial,
                ev_function_call(
                    "recovered",
                    "update_plan",
                    r#"{"plan":[{"step":"Inspect the project","status":"in_progress"}]}"#,
                ),
                ev_completed("recovered-response"),
            ]),
            sse(vec![
                ev_function_call_with_namespace("spawn", namespace, "spawn_agent", arguments),
                ev_completed("spawn-response"),
            ]),
            sse(vec![ev_completed("done-1")]),
            sse(vec![ev_completed("done-2")]),
        ],
    )
    .await;
    let mut created = test.thread_manager.subscribe_thread_created();
    test.submit_turn(FIRST_USER).await?;
    let child_id = created.try_recv().expect("spawn created a child");
    let child = test.thread_manager.get_thread(child_id).await?;
    wait_for_successful_turn_complete(&child).await;

    let requests = responses.requests();
    let _ = recovery_fragments(&requests[1]);
    assert_no_recovery_fragments(&requests[2]);
    let child_request = requests
        .iter()
        .find(|request| request.header("thread-id") == Some(child_id.to_string()))
        .expect("child sampled with inherited history");
    assert!(child_request.body_contains_text("The project inventory is ready."));
    if multi_agent_v2 {
        assert_eq!(
            child_request.function_call_output_text("recovered"),
            Some("Plan updated".to_string())
        );
    } else {
        assert_eq!(
            child_request.header("x-openai-subagent").as_deref(),
            Some("collab_spawn")
        );
    }
    assert_no_recovery_fragments(child_request);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_recovery_fails_local_manual_compaction_terminally() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("first", FIRST_REPLY),
                ev_completed("first"),
            ]),
            sse(vec![
                ev_assistant_message("compact", SUMMARY),
                ev_completed("compact"),
            ]),
        ],
    )
    .await;
    let handoff_mock = mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("pre-compact-handoff", "continue after compaction"),
            ev_completed("pre-compact-handoff"),
        ]),
    )
    .await;
    let mut builder = test_codex().with_config(|config| {
        config
            .features
            .disable(Feature::RemoteCompactionV2)
            .expect("disable remote compaction v2");
        config.model_provider.name = "OpenAI-compatible test provider".to_string();
        config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let initial = builder.build(&server).await?;
    let home = initial.home.clone();
    let rollout_path = test_rollout_path(&initial);

    seed_and_compact(&initial.codex).await?;
    initial.codex.shutdown_and_wait().await?;
    block_post_compact_recovery_in_rollout(&rollout_path)?;

    let mut resumed_builder = test_codex().with_config(|config| {
        config
            .features
            .disable(Feature::RemoteCompactionV2)
            .expect("disable remote compaction v2");
        config.model_provider.name = "OpenAI-compatible test provider".to_string();
        config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let resumed = resumed_builder.resume(&server, home, rollout_path).await?;
    resumed.codex.submit(Op::Compact).await?;
    wait_for_blocked_recovery_terminal_error(&resumed.codex).await;
    handoff_mock.single_request();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_recovery_fails_remote_v2_manual_compaction_terminally() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("first", FIRST_REPLY),
                ev_completed("first"),
            ]),
            sse(vec![
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "compaction",
                        "encrypted_content": SUMMARY,
                    }
                }),
                ev_completed("compact"),
            ]),
        ],
    )
    .await;
    let handoff_mock = mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("pre-compact-handoff", "continue after compaction"),
            ev_completed("pre-compact-handoff"),
        ]),
    )
    .await;
    let mut builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
        });
    let initial = builder.build(&server).await?;
    let home = initial.home.clone();
    let rollout_path = test_rollout_path(&initial);

    initial
        .codex
        .start_or_steer_turn(user_turn(FIRST_USER))
        .await?;
    wait_for_successful_turn_complete(&initial.codex).await;
    initial.codex.submit(Op::Compact).await?;
    wait_for_successful_turn_complete(&initial.codex).await;
    initial.codex.shutdown_and_wait().await?;
    block_post_compact_recovery_in_rollout(&rollout_path)?;

    let mut resumed_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
        });
    let resumed = resumed_builder.resume(&server, home, rollout_path).await?;
    resumed.codex.submit(Op::Compact).await?;
    wait_for_blocked_recovery_terminal_error(&resumed.codex).await;
    handoff_mock.single_request();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_compact_recovery_stream_closes_after_created_without_sampling_success() -> Result<()>
{
    skip_if_no_network!(Ok(()));
    let (server, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("first-message", FIRST_REPLY),
                ev_completed("first"),
            ]),
        }],
        // Merge-safety anchor: streaming recovery fixtures reserve the operation-local handoff
        // request before local provider compaction so the later failed sampling stream remains
        // the user turn under test.
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("pre-compact-handoff", "continue after compaction"),
                ev_completed("pre-compact-handoff"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("compact-message", SUMMARY),
                ev_completed("compact"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![ev_response_created("created-without-completed")]),
        }],
    ])
    .await;
    let mut builder = test_codex().with_config(|config| {
        config.model_provider.name = "OpenAI-compatible test provider".to_string();
        config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let test = builder.build_with_streaming_server(&server).await?;
    let rollout_path = test_rollout_path(&test);

    seed_and_compact(&test.codex).await?;
    test.codex.start_or_steer_turn(user_turn(LIVE_USER)).await?;
    wait_for_failed_turn_complete(&test.codex).await;

    assert_pending_marker_without_application(&read_rollout_items(&rollout_path));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// Merge-safety anchor: mailbox preemption before response.completed leaves the exact pending
// recovery packet intact, so the mailbox continuation—not an unaccepted stream—consumes it.
async fn post_compact_recovery_mailbox_preemption_before_completed_keeps_packet_pending()
-> Result<()> {
    skip_if_no_network!(Ok(()));
    let (release_preemption_tx, release_preemption_rx) = oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("first-message", FIRST_REPLY),
                ev_completed("first"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("pre-compact-handoff", "continue after compaction"),
                ev_completed("pre-compact-handoff"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("compact-message", SUMMARY),
                ev_completed("compact"),
            ]),
        }],
        vec![
            StreamingSseChunk {
                gate: None,
                body: sse(vec![ev_response_created("preempted-response")]),
            },
            StreamingSseChunk {
                gate: Some(release_preemption_rx),
                body: sse(vec![
                    json!({
                        "type": "response.output_item.done",
                        "item": {
                            "type": "message",
                            "role": "assistant",
                            "id": "preempted-commentary",
                            "content": [{"type": "output_text", "text": "working"}],
                            "phase": "commentary",
                        }
                    }),
                    ev_completed("preempted-response"),
                ]),
            },
        ],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![ev_response_created("continuation-closed")]),
        }],
    ])
    .await;
    let mut builder = test_codex().with_config(|config| {
        config.model_provider.name = "OpenAI-compatible test provider".to_string();
        config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let test = builder.build_with_streaming_server(&server).await?;
    let rollout_path = test_rollout_path(&test);

    seed_and_compact(&test.codex).await?;
    test.codex.start_or_steer_turn(user_turn(LIVE_USER)).await?;
    server.wait_for_request_count(4).await;

    test.codex
        .submit(Op::InterAgentCommunication {
            communication: InterAgentCommunication::new(
                AgentPath::try_from("/root/worker").expect("worker path should parse"),
                AgentPath::root(),
                Vec::new(),
                "queued mailbox input".to_string(),
                /*trigger_turn*/ false,
            ),
            start_options: Default::default(),
        })
        .await?;
    test.codex
        .submit(Op::RealtimeConversationListVoices)
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::RealtimeConversationListVoicesResponse(_))
    })
    .await;

    release_preemption_tx
        .send(())
        .expect("release the preempted response");
    wait_for_failed_turn_complete(&test.codex).await;
    server.wait_for_request_count(5).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 5);
    for request in [&requests[3], &requests[4]] {
        assert!(
            String::from_utf8_lossy(request).contains("<post_compact_recovery>"),
            "pre-completion mailbox preemption must preserve recovery for the next sample"
        );
    }
    assert_pending_marker_without_application(&read_rollout_items(&rollout_path));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// Merge-safety anchor: an accepted response persists recovery before draining a blocking tool,
// so an interrupt cannot restore the packet or inject it into a later request.
async fn post_compact_recovery_completion_before_blocking_tool_interrupt_remains_consumed()
-> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let blocking_tool_args = serde_json::json!({
        "cmd": "sleep 60",
        "yield_time_ms": 60_000,
    })
    .to_string();
    let requests = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("first-message", FIRST_REPLY),
                ev_completed("first"),
            ]),
            sse(vec![
                ev_assistant_message("compact-message", SUMMARY),
                ev_completed("compact"),
            ]),
            sse(vec![
                ev_function_call("blocking-tool", "exec_command", &blocking_tool_args),
                ev_completed("recovery-tool-response"),
            ]),
            sse(vec![
                ev_assistant_message("after-interrupt", "continued after interruption"),
                ev_completed("after-interrupt"),
            ]),
        ],
    )
    .await;
    let mut builder = test_codex().with_config(|config| {
        config.model_provider.name = "OpenAI-compatible test provider".to_string();
        config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
        config.permissions.approval_policy = Constrained::allow_any(AskForApproval::Never);
        config
            .permissions
            .set_permission_profile(PermissionProfile::Disabled)
            .expect("blocking recovery fixture should allow direct command execution");
    });
    let test = builder.build(&server).await?;
    let rollout_path = test_rollout_path(&test);

    seed_and_compact(&test.codex).await?;
    test.codex.start_or_steer_turn(user_turn(LIVE_USER)).await?;
    let mut saw_exec_command_begin = false;
    let mut saw_recovery_response_completed = false;
    while !saw_exec_command_begin || !saw_recovery_response_completed {
        let expectation = match (saw_exec_command_begin, saw_recovery_response_completed) {
            (false, false) => {
                "ExecCommandBegin or RawResponseCompleted for the recovery-tool-response"
            }
            (true, false) => "RawResponseCompleted for the recovery-tool-response",
            (false, true) => "ExecCommandBegin for the blocking recovery tool",
            (true, true) => {
                unreachable!("loop condition requires a pending recovery interrupt event")
            }
        };
        let event =
            wait_for_recovery_interrupt_event(&test.codex, expectation, |event| match event {
                EventMsg::ExecCommandBegin(_) => true,
                EventMsg::RawResponseCompleted(completed) => {
                    completed.response_id == "recovery-tool-response"
                }
                _ => false,
            })
            .await;
        match event {
            EventMsg::ExecCommandBegin(_) => saw_exec_command_begin = true,
            EventMsg::RawResponseCompleted(completed) => {
                assert_eq!(completed.response_id, "recovery-tool-response");
                saw_recovery_response_completed = true;
            }
            other => unreachable!("recovery interrupt wait returned unexpected event: {other:?}"),
        }
    }
    assert_eq!(requests.requests().len(), 3);

    test.codex.submit(Op::Interrupt).await?;
    wait_for_recovery_interrupt_event(
        &test.codex,
        "TurnAborted after interrupting the blocking recovery tool",
        |event| matches!(event, EventMsg::TurnAborted(_)),
    )
    .await;
    test.codex.flush_rollout().await?;
    let application_items_after_interrupt = read_rollout_items(&rollout_path)
        .into_iter()
        .filter(|item| matches!(item, RolloutItem::PostCompactRecoveryApplied(_)))
        .count();
    test.codex.submit(Op::CleanBackgroundTerminals).await?;

    assert_eq!(
        application_items_after_interrupt, 1,
        "the accepted response must write one proof before the blocking tool is interrupted"
    );
    test.codex
        .start_or_steer_turn(user_turn(AFTER_RECOVERY_USER))
        .await?;
    let EventMsg::TurnComplete(completed) = wait_for_recovery_interrupt_event(
        &test.codex,
        "successful TurnComplete after the interrupted recovery tool",
        |event| matches!(event, EventMsg::TurnComplete(_)),
    )
    .await
    else {
        unreachable!("predicate guarantees a turn complete event");
    };
    assert_eq!(completed.error, None);

    let requests = requests.requests();
    assert_eq!(requests.len(), 4);
    let _ = recovery_fragments(&requests[2]);
    assert_no_recovery_fragments(&requests[3]);
    Ok(())
}

#[derive(Clone, Copy)]
enum RecoveryFailureToolResolution {
    Interrupt,
    Answer,
}

#[test_case(RecoveryFailureToolResolution::Interrupt; "interrupted")]
#[test_case(RecoveryFailureToolResolution::Answer; "answered_without_duplicate_error")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// Merge-safety anchor: a fatal recovery-proof write remains the terminal error after the already-started blocking tool is interrupted or answered, without duplicate error delivery.
async fn post_compact_recovery_application_failure_survives_blocking_tool_interrupt(
    tool_resolution: RecoveryFailureToolResolution,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let (release_completed_tx, release_completed_rx) = oneshot::channel();
    let blocking_tool_args = json!({
        "questions": [{
            "id": "confirm",
            "header": "Confirm",
            "question": "Keep the turn blocked until cancellation?",
            "options": [{
                "label": "Continue",
                "description": "Keep waiting."
            }]
        }]
    })
    .to_string();
    let (server, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("first-message", FIRST_REPLY),
                ev_completed("first"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("pre-compact-handoff", "continue after compaction"),
                ev_completed("pre-compact-handoff"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("compact-message", SUMMARY),
                ev_completed("compact"),
            ]),
        }],
        vec![
            StreamingSseChunk {
                gate: None,
                body: sse(vec![ev_function_call(
                    "blocking-tool",
                    "request_user_input",
                    &blocking_tool_args,
                )]),
            },
            StreamingSseChunk {
                gate: Some(release_completed_rx),
                body: sse(vec![ev_completed("recovery-tool-response")]),
            },
        ],
    ])
    .await;
    let store = Arc::new(GatedRecoveryProofStore {
        inner: InMemoryThreadStore::default(),
        recovery_proof_append: Mutex::new(None),
    });
    let mut builder = test_codex()
        .with_thread_store(store.clone())
        .with_config(|config| {
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
            config
                .features
                .enable(Feature::DefaultModeRequestUserInput)
                .expect("enable request_user_input in Default mode");
        });
    let test = builder.build_with_streaming_server(&server).await?;

    seed_and_compact(&test.codex).await?;
    let mut recovery_proof_append = store.gate_next_recovery_proof_append();
    test.codex.start_or_steer_turn(user_turn(LIVE_USER)).await?;
    let EventMsg::RequestUserInput(request) = wait_for_recovery_interrupt_event(
        &test.codex,
        "RequestUserInput from the blocking recovery tool",
        |event| matches!(event, EventMsg::RequestUserInput(_)),
    )
    .await
    else {
        unreachable!("predicate guarantees a request user input event");
    };
    release_completed_tx
        .send(())
        .expect("release the completed recovery response");
    wait_for_recovery_interrupt_event(
        &test.codex,
        "RawResponseCompleted for the released recovery-tool-response",
        |event| {
            matches!(
                event,
                EventMsg::RawResponseCompleted(completed)
                    if completed.response_id == "recovery-tool-response"
            )
        },
    )
    .await;
    recovery_proof_append.wait_until_entered().await;
    recovery_proof_append.establish_failure();
    if matches!(tool_resolution, RecoveryFailureToolResolution::Interrupt) {
        test.codex.submit(Op::Interrupt).await?;
    }
    recovery_proof_append.release();

    let error = match wait_for_recovery_interrupt_event(
        &test.codex,
        "fatal Error after interrupting the blocking tool with a recovery-proof write failure",
        |event| matches!(event, EventMsg::Error(_)),
    )
    .await
    {
        EventMsg::Error(error) => error,
        event => panic!(
            "the recovery persistence failure must win over a later interrupt, got {event:?}"
        ),
    };
    assert!(
        error
            .message
            .starts_with("Fatal error: failed to persist post-compact recovery application proof:"),
        "the recovery persistence failure, not TurnAborted, must reach the terminal error path: {error:?}"
    );
    if matches!(tool_resolution, RecoveryFailureToolResolution::Answer) {
        test.codex
            .submit(Op::UserInputAnswer {
                id: request.turn_id,
                response: RequestUserInputResponse {
                    answers: std::collections::HashMap::from([(
                        "confirm".to_string(),
                        RequestUserInputAnswer {
                            answers: vec!["Continue".to_string()],
                        },
                    )]),
                },
            })
            .await?;
    }
    let EventMsg::TurnComplete(completed) = wait_for_recovery_interrupt_event(
        &test.codex,
        "TurnComplete carrying the recovery persistence failure",
        |event| matches!(event, EventMsg::TurnComplete(_)),
    )
    .await
    else {
        unreachable!("predicate guarantees a turn complete event");
    };
    assert_eq!(completed.error.as_ref(), Some(&error));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), async {
            loop {
                let event = test
                    .codex
                    .next_event()
                    .await
                    .expect("event stream should remain open after the terminal error");
                if matches!(event.msg, EventMsg::Error(_) | EventMsg::TurnAborted(_)) {
                    return event;
                }
            }
        })
        .await
        .is_err(),
        "a recovery persistence failure must not be followed by another Error or TurnAborted"
    );
    test.codex.submit(Op::CleanBackgroundTerminals).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_turn_compaction_installation_failure_fails_the_completed_turn() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let (release_compaction_tx, release_compaction_rx) = oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("completed-turn", "completed answer"),
                ev_completed_with_tokens("completed-turn", /*total_tokens*/ 10_000),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("post-turn-handoff", "continue after compaction"),
                ev_completed("post-turn-handoff"),
            ]),
        }],
        vec![
            StreamingSseChunk {
                gate: None,
                body: sse(vec![ev_response_created("post-turn-compact")]),
            },
            StreamingSseChunk {
                gate: Some(release_compaction_rx),
                body: sse(vec![
                    ev_assistant_message("post-turn-summary", SUMMARY),
                    ev_completed("post-turn-compact"),
                ]),
            },
        ],
    ])
    .await;
    let test = test_codex()
        .with_workspace_setup(|cwd, _| async move {
            fs::write(cwd.join("AGENTS.md"), "Installed project instructions.")?;
            Ok(())
        })
        .with_config(|config| {
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
            config.model_context_window = Some(10_000);
            config.model_post_turn_compact_threshold_percent = 100;
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
        })
        .build_with_streaming_server(&server)
        .await?;

    test.codex.start_or_steer_turn(user_turn(LIVE_USER)).await?;
    server.wait_for_request_count(3).await;
    let installed_sources = vec![test.workspace_path_uri("AGENTS.md")?];
    assert_eq!(test.codex.instruction_sources().await, installed_sources);
    fs::write(
        test.workspace_path("AGENTS.override.md"),
        "Uninstalled override.",
    )?;
    test.thread_store
        .shutdown_thread(test.session_configured.thread_id)
        .await?;
    release_compaction_tx
        .send(())
        .expect("release the post-turn compaction response");

    let EventMsg::Error(error) =
        wait_for_event(&test.codex, |event| matches!(event, EventMsg::Error(_))).await
    else {
        unreachable!("predicate guarantees a terminal error event");
    };
    assert!(
        error
            .message
            .starts_with("Fatal error: failed to durably install compacted history:"),
        "canonical post-turn compaction installation failure must terminate the completed turn: {error:?}"
    );
    let EventMsg::TurnComplete(completed) = wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await
    else {
        unreachable!("predicate guarantees a turn complete event");
    };
    assert_eq!(completed.error.as_ref(), Some(&error));
    assert_eq!(test.codex.instruction_sources().await, installed_sources);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// Merge-safety anchor: the first accepted normal sampling response consumes recovery before
// tool and stop-hook continuations can form another request.
async fn post_compact_recovery_retry_reuses_fragments_and_sampling_success_consumes_before_continuations()
-> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let requests = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("first-message", FIRST_REPLY),
                ev_completed("first"),
            ]),
            sse(vec![
                ev_assistant_message("compact-message", SUMMARY),
                ev_completed("compact"),
            ]),
            sse(vec![ev_response_created("retry-before-response")]),
            sse(vec![
                ev_function_call("unsupported-call", "test_tool", "{}"),
                ev_completed("tool-request"),
            ]),
            sse(vec![
                ev_assistant_message("pre-stop-message", PRE_STOP_REPLY),
                ev_completed("pre-stop"),
            ]),
            sse(vec![
                ev_assistant_message("final-message", "continued after stop hook"),
                ev_completed("final"),
            ]),
            sse(vec![
                ev_assistant_message("after-recovery", "handled new turn"),
                ev_completed("after-recovery"),
            ]),
        ],
    )
    .await;
    let mut builder = test_codex()
        .with_pre_build_hook(|home| {
            let script_path = home.join("recovery_stop_hook.py");
            let marker_path = home.join("recovery_stop_hook_blocked");
            let pre_stop_reply =
                serde_json::to_string(PRE_STOP_REPLY).expect("serialize pre-stop reply");
            let continuation_prompt = serde_json::to_string(STOP_CONTINUATION_PROMPT)
                .expect("serialize stop continuation prompt");
            let script = format!(
                r#"import json
from pathlib import Path
import sys

payload = json.load(sys.stdin)
marker_path = Path(r"{marker_path}")
if payload.get("last_assistant_message") == {pre_stop_reply} and not marker_path.exists():
    marker_path.write_text("blocked", encoding="utf-8")
    print(json.dumps({{"decision": "block", "reason": {continuation_prompt}}}))
else:
    print(json.dumps({{"systemMessage": "stop hook passed"}}))
"#,
                marker_path = marker_path.display(),
            );
            let hooks = serde_json::json!({
                "hooks": {
                    "Stop": [{
                        "hooks": [{
                            "type": "command",
                            "command": format!("python3 {}", script_path.display()),
                        }]
                    }]
                }
            });
            fs::write(&script_path, script).expect("write targeted stop hook fixture");
            fs::write(home.join("hooks.json"), hooks.to_string())
                .expect("write targeted hooks.json");
        })
        .with_config(|config| {
            trust_discovered_hooks(config);
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
            config.post_compact_recovery_instructions =
                Some(CUSTOM_RECOVERY_INSTRUCTIONS.to_string());
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        });
    let test = builder.build(&server).await?;
    let rollout_path = test_rollout_path(&test);

    seed_and_compact(&test.codex).await?;
    test.codex.start_or_steer_turn(user_turn(LIVE_USER)).await?;
    wait_for_successful_turn_complete(&test.codex).await;
    test.codex
        .start_or_steer_turn(user_turn(AFTER_RECOVERY_USER))
        .await?;
    wait_for_successful_turn_complete(&test.codex).await;

    let requests = requests.requests();
    assert_eq!(requests.len(), 7);
    let ((failed_recovery_index, failed_recovery), failed_handoff) =
        recovery_fragments(&requests[2]);
    let ((retry_recovery_index, retry_recovery), retry_handoff) = recovery_fragments(&requests[3]);
    assert_eq!(failed_recovery, retry_recovery);
    assert!(failed_recovery.1.contains(CUSTOM_RECOVERY_INSTRUCTIONS));
    assert_eq!(failed_handoff, retry_handoff);
    for request in [&requests[4], &requests[5], &requests[6]] {
        assert_no_recovery_fragments(request);
    }

    let items = read_rollout_items(&rollout_path);
    let persisted_items = serde_json::to_string(&items)?;
    assert!(
        !persisted_items.contains("<post_compact_recovery>"),
        "the transient recovery packet must never enter persisted rollout items"
    );
    assert!(
        !persisted_items.contains("<post_compact_handoff>"),
        "the transient handoff packet must never enter persisted rollout items"
    );
    let compacted = items
        .iter()
        .rev()
        .find_map(|item| match item {
            RolloutItem::Compacted(compacted) => Some(compacted),
            _ => None,
        })
        .expect("recovery-aware compacted item");
    let marker = compacted
        .post_compact_recovery
        .as_ref()
        .expect("recovery marker");
    assert_eq!(
        &marker.handoff_preparation,
        &HandoffPreparation::Available,
        "the marker records successful synthesis"
    );
    assert_eq!(
        marker.handoff_text.as_deref(),
        Some("resume from the compacted state")
    );
    for (request, recovery_index, handoff_index) in [
        (
            &requests[2],
            failed_recovery_index,
            failed_handoff.as_ref().map(|(index, _)| *index),
        ),
        (
            &requests[3],
            retry_recovery_index,
            retry_handoff.as_ref().map(|(index, _)| *index),
        ),
    ] {
        let input = request.input();
        let boundary_index = input
            .iter()
            .position(|item| {
                item.get("id").and_then(serde_json::Value::as_str)
                    == Some(marker.boundary_item_id.as_str())
            })
            .expect("prompt should retain exact compaction boundary item");
        if let Some(handoff_index) = handoff_index {
            assert_eq!(handoff_index, boundary_index + 1);
            assert_eq!(recovery_index, boundary_index + 2);
        } else {
            assert_eq!(recovery_index, boundary_index + 1);
        }
        let live_user_index = input
            .iter()
            .position(|item| {
                item.get("role").and_then(serde_json::Value::as_str) == Some("user")
                    && item
                        .get("content")
                        .and_then(serde_json::Value::as_array)
                        .and_then(|content| content.first())
                        .and_then(|content| content.get("text"))
                        .and_then(serde_json::Value::as_str)
                        == Some(LIVE_USER)
            })
            .expect("genuinely new user input after standalone compact");
        assert!(
            recovery_index < live_user_index,
            "the recovery directive must precede genuinely new user input"
        );
    }
    assert!(
        requests[5].input().iter().any(|item| {
            item.get("role").and_then(serde_json::Value::as_str) == Some("user")
                && item
                    .get("content")
                    .and_then(serde_json::Value::as_array)
                    .and_then(|content| content.first())
                    .and_then(|content| content.get("text"))
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|text| text.contains(STOP_CONTINUATION_PROMPT))
        }),
        "stop hook continuation should be sampled after recovery consumption"
    );

    let application_items = items
        .iter()
        .filter_map(|item| match item {
            RolloutItem::PostCompactRecoveryApplied(applied) => Some(applied),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(application_items.len(), 1);
    assert_eq!(
        &application_items[0].payload_kind,
        &PostCompactRecoveryPayloadKind::HandoffAndRecovery,
        "the proof describes the exact recovery packet sampled by the accepted response"
    );
    assert_eq!(
        application_items[0].compaction_window_id,
        compacted.window_id.clone().expect("compaction window id")
    );
    assert_eq!(
        application_items[0].boundary_item_id,
        marker.boundary_item_id
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_compact_recovery_reuses_exact_saved_handoff_after_cold_restart() -> Result<()> {
    skip_if_no_network!(Ok(()));
    const NOTE: &str = "  Pending note\nliteral <tag> & more\n  last line  ";
    const ESCAPED_CARRIER: &str = "<post_compact_handoff>\n  Pending note\nliteral \\u003ctag\\u003e \\u0026 more\n  last line  \n</post_compact_handoff>";
    const OLD_INSTRUCTIONS: &str = "Instructions before checkpoint.";
    const CURRENT_INSTRUCTIONS: &str = "Current recovery instructions after restart.";
    let server = start_mock_server().await;
    let requests = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("first-message", FIRST_REPLY),
                ev_completed("first"),
            ]),
            sse(vec![
                ev_assistant_message("compact-message", SUMMARY),
                ev_completed("compact"),
            ]),
            sse(vec![
                ev_assistant_message("resumed-message", "resumed"),
                ev_completed("resumed"),
            ]),
            sse(vec![
                ev_assistant_message("after-resume-message", "continued"),
                ev_completed("after-resume"),
            ]),
        ],
    )
    .await;
    let handoff_mock = mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("distinct-handoff", NOTE),
            ev_completed("distinct-handoff"),
        ]),
    )
    .await;
    let mut initial_builder = test_codex().with_config(|config| {
        config
            .features
            .disable(Feature::RemoteCompactionV2)
            .expect("disable remote compaction v2");
        config.model_provider.name = "OpenAI-compatible test provider".to_string();
        config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
        config.post_compact_recovery_instructions = Some(OLD_INSTRUCTIONS.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let initial = initial_builder.build(&server).await?;
    let home = initial.home.clone();
    let rollout_path = test_rollout_path(&initial);
    seed_and_compact(&initial.codex).await?;

    let items = read_rollout_items(&rollout_path);
    assert_pending_marker_without_application(&items);
    let checkpoint = items
        .iter()
        .rev()
        .find_map(|item| match item {
            RolloutItem::Compacted(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .expect("installed checkpoint");
    assert_eq!(checkpoint.window_number, Some(1));
    let window_id = checkpoint.window_id.clone().expect("current window id");
    let marker = checkpoint.post_compact_recovery.as_ref().expect("marker");
    assert_eq!(marker.handoff_preparation, HandoffPreparation::Available);
    assert_eq!(marker.handoff_text.as_deref(), Some(NOTE));
    let boundary_id = marker.boundary_item_id.clone();
    assert_eq!(
        checkpoint
            .replacement_history
            .as_ref()
            .and_then(|history| history.last())
            .and_then(|envelope| envelope.item.id())
            .map(|id| id.as_str()),
        Some(boundary_id.as_str())
    );
    assert_eq!(
        super::read_rollout(&rollout_path)?
            .matches("Pending note")
            .count(),
        1,
        "the saved note occurs only in the checkpoint marker"
    );
    initial.codex.shutdown_and_wait().await?;

    let mut resume_builder = test_codex().with_config(|config| {
        config.model_provider.name = "OpenAI-compatible test provider".to_string();
        config.post_compact_recovery_instructions = Some(CURRENT_INSTRUCTIONS.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let resumed = resume_builder
        .resume(&server, home.clone(), rollout_path.clone())
        .await?;
    resumed
        .codex
        .start_or_steer_turn(user_turn(LIVE_USER))
        .await?;
    wait_for_successful_turn_complete(&resumed.codex).await;
    resumed.codex.shutdown_and_wait().await?;

    let sent = requests.requests();
    assert_eq!(sent.len(), 3);
    let ((recovery_index, (_, recovery_text)), handoff) = recovery_fragments(&sent[2]);
    let (handoff_index, (_, handoff_text)) = handoff.expect("saved handoff carrier");
    assert_eq!(handoff_text, ESCAPED_CARRIER);
    let recovery_document: serde_json::Value = serde_json::from_str(
        recovery_text
            .strip_prefix("<post_compact_recovery>")
            .and_then(|text| text.strip_suffix("</post_compact_recovery>"))
            .expect("recovery markers"),
    )?;
    assert_eq!(recovery_document["directive"], CURRENT_INSTRUCTIONS);
    assert_eq!(recovery_document["compaction_window_id"], window_id);
    assert_eq!(recovery_document["boundary_item_id"], boundary_id);
    let input = sent[2].input();
    let boundary_index = input
        .iter()
        .position(|item| {
            item.get("id").and_then(serde_json::Value::as_str) == Some(boundary_id.as_str())
        })
        .expect("checkpoint boundary");
    let user_index = input
        .iter()
        .position(|item| {
            item.get("role").and_then(serde_json::Value::as_str) == Some("user")
                && item
                    .pointer("/content/0/text")
                    .and_then(serde_json::Value::as_str)
                    == Some(LIVE_USER)
        })
        .expect("new user input");
    assert_eq!(handoff_index, boundary_index + 1);
    assert_eq!(recovery_index, handoff_index + 1);
    assert!(recovery_index < user_index);

    let items = read_rollout_items(&rollout_path);
    let persisted_items = serde_json::to_string(&items)?;
    assert_eq!(persisted_items.matches("Pending note").count(), 1);
    assert!(!persisted_items.contains("<post_compact_handoff>"));
    assert!(!persisted_items.contains("<post_compact_recovery>"));
    let applications = items
        .iter()
        .filter_map(|item| match item {
            RolloutItem::PostCompactRecoveryApplied(applied) => Some(applied),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(applications.len(), 1);
    assert_eq!(applications[0].compaction_window_id, window_id);
    assert_eq!(applications[0].boundary_item_id, boundary_id);
    assert_eq!(
        applications[0].payload_kind,
        PostCompactRecoveryPayloadKind::HandoffAndRecovery
    );

    let mut second_resume_builder = test_codex().with_config(|config| {
        config.post_compact_recovery_instructions = Some(CURRENT_INSTRUCTIONS.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let second_resume = second_resume_builder
        .resume(&server, home, rollout_path.clone())
        .await?;
    second_resume
        .codex
        .start_or_steer_turn(user_turn(AFTER_RECOVERY_USER))
        .await?;
    wait_for_successful_turn_complete(&second_resume.codex).await;
    second_resume.codex.shutdown_and_wait().await?;
    let sent = requests.requests();
    assert_eq!(sent.len(), 4);
    assert_no_recovery_fragments(&sent[3]);
    assert_eq!(
        read_rollout_items(&rollout_path)
            .iter()
            .filter(|item| matches!(item, RolloutItem::PostCompactRecoveryApplied(_)))
            .count(),
        1
    );
    handoff_mock.single_request();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lite_interrupted_terminal_keeps_pending_handoff_until_genuine_completion() -> Result<()> {
    skip_if_no_network!(Ok(()));
    const NOTE: &str = "note preserved through Lite interrupt";
    const CARRIER: &str =
        "<post_compact_handoff>\nnote preserved through Lite interrupt\n</post_compact_handoff>";

    fn handoff_carrier(request: &serde_json::Value) -> &str {
        let carriers = request["input"]
            .as_array()
            .expect("request input")
            .iter()
            .filter_map(|item| {
                let text = item.pointer("/content/0/text")?.as_str()?;
                (item["role"] == "assistant"
                    && item.pointer("/content/0/type")?.as_str() == Some("output_text")
                    && text.starts_with("<post_compact_handoff>"))
                .then_some(text)
            })
            .collect::<Vec<_>>();
        assert_eq!(carriers.len(), 1, "exactly one assistant handoff carrier");
        carriers[0]
    }

    let seed_server = start_mock_server().await;
    mount_sse_sequence(
        &seed_server,
        vec![
            sse(vec![
                ev_assistant_message("first-message", FIRST_REPLY),
                ev_completed("first"),
            ]),
            sse(vec![
                ev_assistant_message("compact-message", SUMMARY),
                ev_completed("compact"),
            ]),
        ],
    )
    .await;
    let handoff_mock = mount_pre_compact_handoff_once(
        &seed_server,
        sse(vec![
            ev_assistant_message("handoff", NOTE),
            ev_completed("handoff"),
        ]),
    )
    .await;
    let mut initial_builder = test_codex().with_model("gpt-5.4").with_config(|config| {
        config
            .features
            .disable(Feature::RemoteCompactionV2)
            .expect("disable remote compaction v2");
        config.model_provider.name = "OpenAI-compatible test provider".to_string();
        config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(0);
    });
    let initial = initial_builder.build(&seed_server).await?;
    let home = initial.home.clone();
    let rollout_path = test_rollout_path(&initial);
    seed_and_compact(&initial.codex).await?;
    let items = read_rollout_items(&rollout_path);
    assert_pending_marker_without_application(&items);
    let checkpoint = items
        .iter()
        .rev()
        .find_map(|item| match item {
            RolloutItem::Compacted(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .expect("compaction checkpoint");
    let marker = checkpoint.post_compact_recovery.as_ref().expect("marker");
    assert_eq!(marker.handoff_text.as_deref(), Some(NOTE));
    let boundary_id = marker.boundary_item_id.clone();
    let window_id = checkpoint.window_id.clone().expect("window id");
    initial.codex.shutdown_and_wait().await?;
    handoff_mock.single_request();

    let reasoning = ev_reasoning_item("reason-pending", &["thinking"], &[]);
    let mut interrupted = ev_completed_with_tokens("resp-interrupted", 42);
    interrupted["type"] = json!("response.incomplete");
    interrupted["response"]["status"] = json!("incomplete");
    interrupted["response"]["incomplete_details"] = json!({"reason": "interrupted"});
    let mut nonfinal_completion = ev_completed("resp-recovered");
    nonfinal_completion["response"]["end_turn"] = json!(false);
    let final_completion = ev_completed("resp-after-recovery");
    let resumed_events = vec![
        ev_response_created("resp-recovered"),
        nonfinal_completion.clone(),
    ];
    let final_events = vec![
        ev_response_created("resp-after-recovery"),
        final_completion.clone(),
    ];
    let websocket = start_websocket_server(vec![
        vec![
            vec![ev_response_created("warm"), ev_completed("warm")],
            vec![
                ev_response_created("resp-interrupted"),
                ev_reasoning_item_added("reason-pending", &["thinking"]),
                reasoning.clone(),
            ],
            vec![
                json!({"type": "response.interrupt.accepted", "response_id": "resp-interrupted"}),
                ev_function_call("stale-call", "exec_command", r#"{"cmd":"echo stale"}"#),
                interrupted,
            ],
            resumed_events.clone(),
            final_events.clone(),
        ],
        vec![resumed_events, final_events],
    ])
    .await;
    let mut reasoning_gate = websocket.observe_response_event(&reasoning);
    let release_nonfinal = websocket.gate_response_event(&nonfinal_completion);
    let release_final = websocket.gate_response_event(&final_completion);
    let websocket_url = format!("{}/v1", websocket.uri());
    let mut resume_builder = test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model| model.use_responses_lite = true)
        .with_config(move |config| {
            config.model_provider.base_url = Some(websocket_url);
            config.model_provider.supports_websockets = true;
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable Lite interrupt");
        });
    let resumed = resume_builder
        .resume(&seed_server, home, rollout_path.clone())
        .await?;
    let codex = &resumed.codex;
    codex.start_or_steer_turn(user_turn(LIVE_USER)).await?;
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(codex, |event| {
            matches!(event, EventMsg::ItemStarted(started)
            if matches!(&started.item, TurnItem::Reasoning(item) if item.id == "reason-pending"))
        }),
    )
    .await?;
    let first_request = websocket.wait_for_request(0, 1).await.body_json();
    assert_eq!(handoff_carrier(&first_request), CARRIER);
    reasoning_gate.wait_until_reached().await?;
    let steer = codex.start_or_steer_turn(user_turn("live steer")).await?;
    assert!(matches!(steer, TurnInputSubmission::Steered { .. }));
    tokio::time::timeout(Duration::from_secs(10), reasoning_gate.probe()).await??;
    assert!(reasoning_gate.release().await?.is_empty());
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(codex, |event| {
            matches!(event, EventMsg::ItemCompleted(completed)
            if matches!(&completed.item, TurnItem::Reasoning(item) if item.id == "reason-pending"))
        }),
    )
    .await?;
    let interrupt = tokio::time::timeout(Duration::from_secs(10), websocket.wait_for_request(0, 2))
        .await?
        .body_json();
    assert_eq!(
        interrupt,
        json!({"type": "response.interrupt", "response_id": "resp-interrupted", "mode": "discard_partial_items"})
    );
    let (connection, index, follow_up) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            request = websocket.wait_for_request(0, 3) => (0, 3, request.body_json()),
            request = websocket.wait_for_request(1, 0) => (1, 0, request.body_json()),
        }
    })
    .await?;
    assert_ne!(follow_up["previous_response_id"], "resp-interrupted");
    assert_eq!(handoff_carrier(&follow_up), handoff_carrier(&first_request));
    codex.flush_rollout().await?;
    assert_pending_marker_without_application(&read_rollout_items(&rollout_path));

    release_nonfinal
        .send(())
        .expect("release genuine completion");
    let next_request = tokio::time::timeout(
        Duration::from_secs(10),
        websocket.wait_for_request(connection, index + 1),
    )
    .await?
    .body_json();
    codex.flush_rollout().await?;
    let items = read_rollout_items(&rollout_path);
    let applications = items
        .iter()
        .filter_map(|item| match item {
            RolloutItem::PostCompactRecoveryApplied(applied) => Some(applied),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(applications.len(), 1);
    assert_eq!(applications[0].compaction_window_id, window_id);
    assert_eq!(applications[0].boundary_item_id, boundary_id);
    assert_eq!(
        applications[0].payload_kind,
        PostCompactRecoveryPayloadKind::HandoffAndRecovery
    );
    assert!(
        !next_request["input"]
            .to_string()
            .contains("<post_compact_handoff>")
    );

    release_final.send(()).expect("release final completion");
    let mut saw_interrupted_usage = false;
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(codex, |event| {
            if matches!(event, EventMsg::TokenCount(count)
            if count.info.as_ref().is_some_and(|info| info.last_token_usage.total_tokens == 42))
            {
                saw_interrupted_usage = true;
            }
            matches!(event, EventMsg::TurnComplete(completed) if completed.error.is_none())
        }),
    )
    .await?;
    assert!(
        saw_interrupted_usage,
        "the interrupted terminal still contributes usage"
    );
    codex.shutdown_and_wait().await?;
    assert_eq!(
        read_rollout_items(&rollout_path)
            .iter()
            .filter(|item| matches!(item, RolloutItem::PostCompactRecoveryApplied(_)))
            .count(),
        1
    );
    websocket.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_compact_recovery_steer_during_stop_hook_uses_consumed_recovery_state() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let requests = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("first-message", FIRST_REPLY),
                ev_completed("first"),
            ]),
            sse(vec![
                ev_assistant_message("compact-message", SUMMARY),
                ev_completed("compact"),
            ]),
            sse(vec![
                ev_assistant_message("pre-stop-message", PRE_STOP_REPLY),
                ev_completed("pre-stop"),
            ]),
            sse(vec![
                ev_assistant_message("after-steer", "handled steer after stop hook"),
                ev_completed("after-steer"),
            ]),
        ],
    )
    .await;
    let mut builder = test_codex()
        .with_pre_build_hook(|home| {
            let script_path = home.join("recovery_waiting_stop_hook.py");
            let started_path = home.join("recovery_waiting_stop_hook_started");
            let release_path = home.join("recovery_waiting_stop_hook_release");
            let pre_stop_reply =
                serde_json::to_string(PRE_STOP_REPLY).expect("serialize pre-stop reply");
            let script = format!(
                r#"import json
from pathlib import Path
import sys
import time

payload = json.load(sys.stdin)
started_path = Path(r"{started_path}")
release_path = Path(r"{release_path}")
if payload.get("last_assistant_message") == {pre_stop_reply}:
    started_path.write_text("waiting", encoding="utf-8")
    deadline = time.monotonic() + 10
    while not release_path.exists():
        if time.monotonic() >= deadline:
            raise TimeoutError("timed out waiting to release stop hook")
        time.sleep(0.01)
print(json.dumps({{"systemMessage": "stop hook passed"}}))
"#,
                release_path = release_path.display(),
                started_path = started_path.display(),
            );
            let hooks = serde_json::json!({
                "hooks": {
                    "Stop": [{
                        "hooks": [{
                            "type": "command",
                            "command": format!("python3 {}", script_path.display()),
                        }]
                    }]
                }
            });
            fs::write(&script_path, script).expect("write waiting stop hook fixture");
            fs::write(home.join("hooks.json"), hooks.to_string())
                .expect("write waiting hooks.json");
        })
        .with_config(|config| {
            trust_discovered_hooks(config);
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
        });
    let test = builder.build(&server).await?;
    let rollout_path = test_rollout_path(&test);
    let started_path = test
        .codex_home_path()
        .join("recovery_waiting_stop_hook_started");
    let release_path = test
        .codex_home_path()
        .join("recovery_waiting_stop_hook_release");

    seed_and_compact(&test.codex).await?;
    test.codex.start_or_steer_turn(user_turn(LIVE_USER)).await?;
    fs_wait::wait_for_path_exists(&started_path, Duration::from_secs(5)).await?;

    test.codex
        .start_or_steer_turn(user_turn(STEER_DURING_STOP))
        .await?;
    submit_thread_settings(
        &test.codex,
        ThreadSettingsOverrides {
            service_tier: Some(None),
            ..Default::default()
        },
    )
    .await?;
    // Merge-safety anchor: recovery is applied after the accepted response and before a
    // blocked stop hook permits a steered continuation.
    let application_count = read_rollout_items(&rollout_path)
        .into_iter()
        .filter(|item| matches!(item, RolloutItem::PostCompactRecoveryApplied(_)))
        .count();
    assert_eq!(application_count, 1);

    fs::write(&release_path, "release").expect("release waiting stop hook");
    wait_for_successful_turn_complete(&test.codex).await;

    let requests = requests.requests();
    assert_eq!(requests.len(), 4);
    let _ = recovery_fragments(&requests[2]);
    assert_no_recovery_fragments(&requests[3]);

    let steer_input = requests[3].input();
    assert!(
        steer_input.iter().any(|item| {
            item.get("role").and_then(serde_json::Value::as_str) == Some("user")
                && item
                    .get("content")
                    .and_then(serde_json::Value::as_array)
                    .and_then(|content| content.first())
                    .and_then(|content| content.get("text"))
                    .and_then(serde_json::Value::as_str)
                    == Some(STEER_DURING_STOP)
        }),
        "steered user input should be sampled before task completion"
    );

    let application_count = read_rollout_items(&rollout_path)
        .into_iter()
        .filter(|item| matches!(item, RolloutItem::PostCompactRecoveryApplied(_)))
        .count();
    assert_eq!(application_count, 1);
    Ok(())
}
