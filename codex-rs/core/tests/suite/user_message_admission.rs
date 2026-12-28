use anyhow::Result;
use codex_core::RecoverTurnRequest;
use codex_core::StartIfIdleSubmission;
use codex_core::StartThreadOptions;
use codex_core::TurnInput;
use codex_core::TurnInputRequest;
use codex_core::TurnInputSubmission;
use codex_core::UserMessageAdmission;
use codex_core::UserMessageAdmissionError;
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::TurnLifecycleContributor;
use codex_extension_api::TurnStartPhase;
use codex_features::Feature;
use codex_history::RolloutItem;
use codex_protocol::AgentPath;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::InputModality;
use codex_protocol::protocol::AdditionalContextEntry;
use codex_protocol::protocol::AdditionalContextKind;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::turn_input::TurnInputMode;
use codex_protocol::user_input::UserInput;
use core_test_support::ThreadIdle;
use core_test_support::responses;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::start_mock_server;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::TestCodexBuilder;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event_match;
use core_test_support::wait_for_successful_turn;
use pretty_assertions::assert_eq;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use test_case::test_case;
use tokio::sync::Notify;
use tokio::sync::oneshot;
use tokio::time::timeout;

// Merge-safety anchor: persisted user-message assertions use codex_rollout's canonical JSONL decoder.

fn persisted_user_input_request(text: &str, client_id: &str) -> TurnInputRequest {
    TurnInputRequest::new(TurnInput::UserInput {
        content: vec![UserInput::Text {
            text: text.to_string(),
            text_elements: Vec::new(),
        }],
        client_id: Some(client_id.to_string()),
    })
}

fn text_only_codex() -> TestCodexBuilder {
    test_codex().with_model_info_override("gpt-5.4", |model| {
        model.input_modalities = vec![InputModality::Text];
    })
}

fn photo_request() -> TurnInputRequest {
    TurnInputRequest::new(TurnInput::UserInput {
        client_id: Some("photo-id".into()),
        content: vec![
            UserInput::Image {
                image: ImageReference::Inline {
                    image_url: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==".into(),
                },
                detail: None,
            },
            UserInput::Text {
                text: "refused photo caption".into(),
                text_elements: Vec::new(),
            },
        ],
    })
}

fn block_refused_prompt(home: &Path) {
    let script = home.join("block.py");
    std::fs::write(
        &script,
        r#"import json, sys
if json.load(sys.stdin)["prompt"].startswith("refused "):
    print(json.dumps({"decision":"block", "reason":"blocked prompt"}))
"#,
    )
    .unwrap();
    let hooks = serde_json::json!({"hooks": {"UserPromptSubmit": [{"hooks": [{
        "type": "command", "command": format!("python3 {}", script.display())
    }]}]}});
    std::fs::write(home.join("hooks.json"), hooks.to_string()).unwrap();
}

fn refused_document(cwd: &Path) -> Result<(TurnInputRequest, UserMessageAttachment)> {
    let path = cwd.join("document.txt");
    std::fs::write(&path, "notes")?;
    Ok((
        persisted_user_input_request(
            &format!("refused document caption\nDocument: {}", path.display()),
            "document-id",
        ),
        UserMessageAttachment::LocalDocument(path),
    ))
}

const RECOVERY_TURN: &str = "recovering-turn";

#[derive(Default)]
struct RecoveryStartup {
    entered: Notify,
    release: Notify,
    pause_next_opener: AtomicBool,
}

impl TurnLifecycleContributor for RecoveryStartup {
    fn turn_start_phase(&self, _: &ExtensionData) -> TurnStartPhase {
        TurnStartPhase::RegularTaskStart
    }

    fn on_turn_start<'a>(
        &'a self,
        input: codex_extension_api::TurnStartInput<'a>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            if input.turn_id == RECOVERY_TURN
                || self.pause_next_opener.swap(false, Ordering::SeqCst)
            {
                self.entered.notify_one();
                self.release.notified().await;
            }
        })
    }
}

async fn hold_recovery(
    thread: &codex_core::CodexThread,
    startup: &RecoveryStartup,
) -> Result<String> {
    let turn_id = RECOVERY_TURN.to_string();
    let submission = thread
        .recover_turn_if_idle(RecoverTurnRequest {
            turn_id: turn_id.clone(),
            thread_settings: Default::default(),
            trace: None,
            cyber_access_program: None,
        })
        .await?;
    assert_eq!(
        submission,
        StartIfIdleSubmission::Started {
            turn_id: turn_id.clone(),
            root_turn_id: turn_id.clone(),
        }
    );
    timeout(Duration::from_secs(5), startup.entered.notified()).await?;
    Ok(turn_id)
}

#[tokio::test]
async fn blocked_document_during_startup_preserves_recovery_and_notified_input() -> Result<()> {
    let server = start_mock_server().await;
    let requests = responses::mount_sse_once(&server, responses::sse_completed("recovered")).await;
    let startup = Arc::new(RecoveryStartup::default());
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(startup.clone());
    let test = test_codex()
        .with_extensions(Arc::new(registry.build()))
        .with_pre_build_hook(block_refused_prompt)
        .with_config(core_test_support::hooks::trust_discovered_hooks)
        .build(&server)
        .await?;
    let thread = &test.codex;
    let turn_id = hold_recovery(thread, &startup).await?;
    assert!(
        thread
            .inject_if_running(vec![responses::user_message_item("notified context")])
            .await
            .is_ok()
    );
    let (request, attachment) = refused_document(test.cwd_path())?;
    let routing = timeout(
        Duration::from_secs(5),
        thread.submit_user_input_for_recording(
            request,
            TurnInputMode::Steer {
                expected_turn_id: turn_id,
            },
            Some(attachment),
        ),
    )
    .await;
    startup.release.notify_one();
    let UserMessageRouting::Pending(receipt) = routing?.expect("eligible document") else {
        panic!("expected recording waiter");
    };
    assert!(matches!(
        timeout(Duration::from_secs(10), receipt).await?,
        Err(UserMessageAdmissionError::RejectedByHook)
    ));
    wait_for_successful_turn(thread).await;
    let request = requests.single_request();
    assert_eq!(
        request
            .message_input_texts("user")
            .iter()
            .filter(|text| text.as_str() == "notified context")
            .count(),
        1
    );
    assert!(!request.body_contains_text("refused document caption"));
    Ok(())
}

#[tokio::test]
async fn refused_photo_during_startup_preserves_empty_input_recovery() -> Result<()> {
    let server = start_mock_server().await;
    let requests = responses::mount_sse_once(&server, responses::sse_completed("recovered")).await;
    let startup = Arc::new(RecoveryStartup::default());
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(startup.clone());
    let test = text_only_codex()
        .with_extensions(Arc::new(registry.build()))
        .build_with_auto_env(&server)
        .await?;
    let thread = &test.codex;
    let turn_id = hold_recovery(thread, &startup).await?;
    let routing = timeout(
        Duration::from_secs(5),
        thread.submit_user_input_for_recording(
            photo_request(),
            TurnInputMode::Steer {
                expected_turn_id: turn_id,
            },
            Some(UserMessageAttachment::Image),
        ),
    )
    .await?;
    startup.release.notify_one();
    assert!(matches!(
        routing,
        Err(UserMessageAdmissionError::Admission(_))
    ));
    wait_for_successful_turn(thread).await;
    let request = requests.single_request();
    assert!(request.message_input_image_urls("user").is_empty());
    assert!(!request.body_contains_text("refused photo caption"));
    Ok(())
}

#[tokio::test]
async fn refused_photo_with_additional_context_does_not_start_sampling() -> Result<()> {
    let server = start_mock_server().await;
    let requests = responses::mount_sse_once(&server, responses::sse_completed("accepted")).await;
    let test = text_only_codex().build_with_auto_env(&server).await?;
    let thread = &test.codex;
    let context = BTreeMap::from([(
        "browser_info".to_string(),
        AdditionalContextEntry::new("current tab title".into(), AdditionalContextKind::Untrusted),
    )]);
    let UserMessageRouting::Pending(receipt) = thread
        .submit_user_input_for_recording(
            photo_request().with_additional_context(context.clone()),
            TurnInputMode::StartOrSteer,
            Some(UserMessageAttachment::Image),
        )
        .await
        .expect("route idle photo")
    else {
        panic!("idle photo must be checked by the starting turn");
    };
    assert!(matches!(
        timeout(Duration::from_secs(5), receipt).await?,
        Err(UserMessageAdmissionError::Admission(_))
    ));
    wait_for_event_match(thread, |event| {
        matches!(event, EventMsg::TurnComplete(_)).then_some(())
    })
    .await;
    assert!(requests.requests().is_empty());

    thread
        .start_or_steer_turn(
            persisted_user_input_request("inspect the tab", "text-id")
                .with_additional_context(context),
        )
        .await?;
    wait_for_successful_turn(thread).await;
    let request = requests.single_request();
    assert!(request.body_contains_text("inspect the tab"));
    assert!(request.body_contains_text("current tab title"));
    assert!(!request.body_contains_text("refused photo caption"));
    assert!(request.message_input_image_urls("user").is_empty());
    Ok(())
}

struct FirstCompletion {
    entered: Notify,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

impl TurnLifecycleContributor for FirstCompletion {
    fn on_turn_stop<'a>(
        &'a self,
        _: codex_extension_api::TurnStopInput<'a>,
    ) -> ExtensionFuture<'a, ()> {
        let release = self.release.lock().unwrap().take();
        Box::pin(async move {
            if let Some(release) = release {
                self.entered.notify_one();
                let _ = release.await;
            }
        })
    }
}

async fn queue_deferred_update(thread: &codex_core::CodexThread) -> Result<()> {
    thread
        .submit(Op::InterAgentCommunication {
            communication: InterAgentCommunication::new(
                AgentPath::try_from("/root/worker").unwrap(),
                AgentPath::root(),
                Vec::new(),
                "deferred update".into(),
                /*trigger_turn*/ false,
            ),
            start_options: Default::default(),
        })
        .await?;
    // Fence the mailbox operation before admitting the next prompt.
    thread
        .update_thread_settings(ThreadSettingsOverrides::default())
        .await?;
    Ok(())
}

async fn refuse_idle_opener(
    thread: &codex_core::CodexThread,
    request: TurnInputRequest,
    attachment: Option<UserMessageAttachment>,
) -> Result<UserMessageAdmissionError> {
    let UserMessageRouting::Pending(receipt) = thread
        .submit_user_input_for_recording(request, TurnInputMode::StartIfIdle, attachment)
        .await
        .expect("route idle opener")
    else {
        panic!("expected an idle recording waiter");
    };
    let refusal = timeout(Duration::from_secs(10), receipt)
        .await?
        .expect_err("the opener must not be recorded");
    wait_for_event_match(thread, |event| {
        matches!(event, EventMsg::TurnComplete(_)).then_some(())
    })
    .await;
    ThreadIdle::wait(thread).await;
    Ok(refusal)
}

fn deferred_delivery_responses() -> Vec<String> {
    vec![
        responses::sse(vec![
            ev_response_created("next"),
            responses::ev_reasoning_item("reading", &["Reading the prompt"], &[]),
            ev_completed("next"),
        ]),
        responses::sse(vec![
            ev_response_created("delivery"),
            responses::ev_assistant_message("delivery", "Received mail"),
            ev_completed("delivery"),
        ]),
    ]
}

async fn assert_deferred_delivery(
    test: &TestCodex,
    requests: &responses::ResponseMock,
    prior: usize,
) -> Result<()> {
    assert_eq!(requests.requests().len(), prior);
    let StartIfIdleSubmission::Started { turn_id, .. } = test
        .codex
        .start_turn_if_idle(persisted_user_input_request("next prompt", "next-id"))
        .await?
    else {
        panic!("deferred mail must not reserve a turn before the next prompt");
    };
    wait_for_event_match(&test.codex, |event| match event {
        EventMsg::TurnComplete(done) => {
            assert_eq!(done.turn_id, turn_id);
            assert!(done.error.is_none());
            assert_eq!(done.last_agent_message.as_deref(), Some("Received mail"));
            Some(())
        }
        _ => None,
    })
    .await;
    let requests = requests.requests();
    let [prompt, delivery] = &requests[prior..] else {
        panic!("expected only next prompt and deferred delivery");
    };
    assert!(prompt.body_contains_text("next prompt"));
    assert!(prompt.inputs_of_type("agent_message").is_empty());
    let messages = delivery.inputs_of_type("agent_message");
    let [message] = messages.as_slice() else {
        panic!("expected one deferred message, got {messages:?}");
    };
    assert_eq!(message["author"], "/root/worker");
    assert_eq!(
        message["content"],
        serde_json::json!([{"type":"input_text","text":"deferred update"}])
    );
    for request in [prompt, delivery] {
        assert!(!request.body_contains_text("refused photo caption"));
        assert!(!request.body_contains_text("refused document caption"));
        assert!(!request.body_contains_text("refused ordinary text"));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdleOpener {
    Photo,
    Document,
    Text,
}

#[test_case(IdleOpener::Photo; "capability_refused_photo")]
#[test_case(IdleOpener::Document; "hook_blocked_document")]
#[test_case(IdleOpener::Text; "hook_blocked_text")]
#[tokio::test]
async fn refused_idle_opener_preserves_deferred_mail(opener: IdleOpener) -> Result<()> {
    let server = start_mock_server().await;
    let mut answers = vec![responses::sse(vec![
        ev_response_created("first"),
        responses::ev_assistant_message("first", "Original answer"),
        ev_completed("first"),
    ])];
    answers.extend(deferred_delivery_responses());
    let requests = responses::mount_sse_sequence(&server, answers).await;
    let (release, held) = oneshot::channel();
    let completion = Arc::new(FirstCompletion {
        entered: Notify::new(),
        release: Mutex::new(Some(held)),
    });
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(completion.clone());
    registry.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    let mut builder = text_only_codex()
        .with_extensions(Arc::new(registry.build()))
        .with_config(|config| {
            config
                .features
                .disable(Feature::WakeOnAgentMessages)
                .unwrap();
        });
    if opener != IdleOpener::Photo {
        builder = builder
            .with_pre_build_hook(block_refused_prompt)
            .with_config(core_test_support::hooks::trust_discovered_hooks);
    }
    let test = builder.build(&server).await?;
    let thread = &test.codex;
    thread
        .start_or_steer_turn(persisted_user_input_request("first prompt", "first-id"))
        .await?;
    // Queue mail after the first answer is settled but before the turn completes.
    timeout(Duration::from_secs(10), completion.entered.notified()).await?;
    queue_deferred_update(thread).await?;
    release.send(()).expect("first completion is paused");
    wait_for_successful_turn(thread).await;
    ThreadIdle::wait(thread).await;
    assert_eq!(requests.requests().len(), 1);

    let (request, attachment) = match opener {
        IdleOpener::Document => {
            let (request, attachment) = refused_document(test.cwd_path())?;
            (request, Some(attachment))
        }
        IdleOpener::Photo => (photo_request(), Some(UserMessageAttachment::Image)),
        IdleOpener::Text => (
            persisted_user_input_request("refused ordinary text", "text-id"),
            None,
        ),
    };
    let refusal = refuse_idle_opener(thread, request, attachment).await?;
    if opener == IdleOpener::Photo {
        assert!(matches!(refusal, UserMessageAdmissionError::Admission(_)));
    } else {
        assert!(matches!(refusal, UserMessageAdmissionError::RejectedByHook));
    }
    assert_deferred_delivery(&test, &requests, /*prior*/ 1).await
}

fn stop_session_start(home: &Path) {
    let script = home.join("stop_startup.py");
    std::fs::write(
        &script,
        r#"import json, sys
from pathlib import Path
source = json.load(sys.stdin)["source"]
if source == "startup":
    Path(__file__).with_name("stopped").write_text(source)
    print(json.dumps({"continue": False, "stopReason": "stop before recording"}))
"#,
    )
    .unwrap();
    let hooks = serde_json::json!({"hooks": {"SessionStart": [{"hooks": [{
        "type": "command", "command": format!("python3 {}", script.display())
    }]}]}});
    std::fs::write(home.join("hooks.json"), hooks.to_string()).unwrap();
}

#[tokio::test]
async fn stopping_session_start_preserves_prequeued_mail_and_refuses_document() -> Result<()> {
    let server = start_mock_server().await;
    let requests = responses::mount_sse_sequence(&server, deferred_delivery_responses()).await;
    let mut registry = ExtensionRegistryBuilder::new();
    registry.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    let test = test_codex()
        .with_extensions(Arc::new(registry.build()))
        .with_pre_build_hook(stop_session_start)
        .with_config(|config| {
            config
                .features
                .disable(Feature::WakeOnAgentMessages)
                .unwrap();
            core_test_support::hooks::trust_discovered_hooks(config);
        })
        .build(&server)
        .await?;
    let thread = &test.codex;
    queue_deferred_update(thread).await?;
    let (request, attachment) = refused_document(test.cwd_path())?;
    assert!(matches!(
        refuse_idle_opener(thread, request, Some(attachment)).await?,
        UserMessageAdmissionError::TaskEndedBeforePersistence
    ));
    assert_eq!(
        std::fs::read_to_string(test.codex_home_path().join("stopped"))?,
        "startup"
    );
    assert_deferred_delivery(&test, &requests, /*prior*/ 0).await
}

async fn hold_document_opener<'a>(
    test: &'a TestCodex,
    startup: &RecoveryStartup,
) -> Result<(
    String,
    impl Future<Output = Result<UserMessageAdmission, UserMessageAdmissionError>> + 'a,
)> {
    queue_deferred_update(&test.codex).await?;
    let (request, attachment) = refused_document(test.cwd_path())?;
    startup.pause_next_opener.store(true, Ordering::SeqCst);
    let UserMessageRouting::Pending(receipt) = test
        .codex
        .submit_user_input_for_recording(request, TurnInputMode::StartIfIdle, Some(attachment))
        .await
        .expect("route document opener")
    else {
        panic!("expected pending document");
    };
    timeout(Duration::from_secs(10), startup.entered.notified()).await?;
    Ok((test.codex.installed_turn_id().await.unwrap(), receipt))
}

#[test_case(false; "blocked_prompt_reopens_for_steer")]
#[test_case(true; "session_stop_records_without_sampling")]
#[tokio::test]
async fn steer_during_refused_opener_respects_start_mail_and_stop(stop: bool) -> Result<()> {
    let server = start_mock_server().await;
    const SUMMARY: &str = "Summarize before resuming the stopped steer.";
    let answers = if stop {
        let mut answers = deferred_delivery_responses();
        answers.insert(
            0,
            responses::sse(vec![
                responses::ev_assistant_message("summary", "Prior context."),
                ev_completed("compact"),
            ]),
        );
        answers
    } else {
        vec![responses::sse(vec![
            ev_response_created("steer"),
            responses::ev_assistant_message("answer", "Steer received"),
            ev_completed("steer"),
        ])]
    };
    let requests = responses::mount_sse_sequence(&server, answers).await;
    let startup = Arc::new(RecoveryStartup::default());
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(startup.clone());
    registry.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    let test = test_codex()
        .with_extensions(Arc::new(registry.build()))
        .with_pre_build_hook(move |home| {
            if stop {
                stop_session_start(home);
            } else {
                block_refused_prompt(home);
            }
        })
        .with_config(move |config| {
            if stop {
                config.model_provider.name = "Local compaction test".into();
                config.features.disable(Feature::TokenBudget).unwrap();
                config.token_budget = None;
                config.compact_prompt = Some(SUMMARY.into());
            }
            config
                .features
                .disable(Feature::WakeOnAgentMessages)
                .unwrap();
            core_test_support::hooks::trust_discovered_hooks(config);
        })
        .build(&server)
        .await?;
    let (turn_id, opener) = hold_document_opener(&test, &startup).await?;
    let routing = timeout(
        Duration::from_secs(10),
        test.codex.submit_user_input_for_recording(
            persisted_user_input_request("concurrent steer", "steer-id"),
            TurnInputMode::Steer {
                expected_turn_id: turn_id.clone(),
            },
            None,
        ),
    )
    .await;
    startup.release.notify_one();
    let UserMessageRouting::Pending(steer) = routing?.expect("route concurrent steer") else {
        panic!("expected pending steer");
    };
    let refusal = timeout(Duration::from_secs(10), opener)
        .await?
        .expect_err("unrecorded opener");
    assert_eq!(
        timeout(Duration::from_secs(10), steer)
            .await?
            .expect("recorded steer"),
        UserMessageAdmission::Steered { turn_id }
    );
    wait_for_successful_turn(&test.codex).await;
    ThreadIdle::wait(&test.codex).await;
    if stop {
        assert!(matches!(
            refusal,
            UserMessageAdmissionError::TaskEndedBeforePersistence
        ));
        assert_eq!(
            std::fs::read_to_string(test.codex_home_path().join("stopped"))?,
            "startup"
        );
        assert!(requests.requests().is_empty());
        test.codex.flush_rollout().await?;
        let history = test.codex.load_history(/*include_archived*/ false).await?;
        assert!(!history.items.iter().any(|item| matches!(
            item,
            RolloutItem::ResponseItem(response) if matches!(response.item, ResponseItem::AgentMessage { .. })
        )));
        let handoff = responses::mount_pre_compact_handoff_once(
            &server,
            responses::sse(vec![
                responses::ev_assistant_message("note", "Resume the conversation."),
                ev_completed("handoff"),
            ]),
        )
        .await;
        test.codex.submit(Op::Compact).await?;
        wait_for_successful_turn(&test.codex).await;
        ThreadIdle::wait(&test.codex).await;
        let compact = requests.single_request();
        assert!(compact.body_contains_text(SUMMARY));
        for maintenance in [handoff.single_request(), compact] {
            assert!(!maintenance.body_contains_text("concurrent steer"));
            assert!(!maintenance.body_contains_text("deferred update"));
            assert!(!maintenance.body_contains_text("refused document caption"));
        }
        assert_deferred_delivery(&test, &requests, /*prior*/ 1).await?;
    } else {
        assert!(matches!(refusal, UserMessageAdmissionError::RejectedByHook));
        let request = requests.single_request();
        assert!(!request.body_contains_text("refused document caption"));
        let input = request.input();
        let mail = request.inputs_of_type("agent_message");
        let [message] = mail.as_slice() else {
            panic!("expected one prequeued message, got {mail:?}");
        };
        assert_eq!(message["content"][0]["text"], "deferred update");
        let mail_index = input.iter().position(|item| item == message).unwrap();
        let steer_index = input
            .iter()
            .position(|item| item["content"][0]["text"] == "concurrent steer")
            .unwrap();
        assert!(mail_index < steer_index);
    }
    let observed = requests.requests();
    assert_eq!(
        observed[usize::from(stop)]
            .message_input_texts("user")
            .iter()
            .filter(|text| text.as_str() == "concurrent steer")
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn notified_input_during_refused_opener_preserves_interrupted_mail() -> Result<()> {
    let server = start_mock_server().await;
    let mut answers = vec![responses::sse(vec![
        ev_response_created("injection"),
        responses::ev_assistant_message("answer", "Notified"),
        ev_completed("injection"),
    ])];
    answers.extend(deferred_delivery_responses());
    let requests = responses::mount_sse_sequence(&server, answers).await;
    let startup = Arc::new(RecoveryStartup::default());
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(startup.clone());
    registry.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    let test = test_codex()
        .with_extensions(Arc::new(registry.build()))
        .with_pre_build_hook(block_refused_prompt)
        .with_config(|config| {
            config
                .features
                .enable(Feature::WakeOnAgentMessages)
                .unwrap();
            core_test_support::hooks::trust_discovered_hooks(config);
        })
        .build(&server)
        .await?;
    let thread = &test.codex;
    hold_recovery(thread, &startup).await?;
    thread.submit(Op::Interrupt).await?;
    wait_for_event_match(thread, |event| {
        matches!(event, EventMsg::TurnAborted(_)).then_some(())
    })
    .await;
    let (_, opener) = hold_document_opener(&test, &startup).await?;
    let injected = thread
        .inject_if_running(vec![responses::user_message_item(
            "independent notification",
        )])
        .await;
    startup.release.notify_one();
    assert!(injected.is_ok());
    assert!(matches!(
        timeout(Duration::from_secs(10), opener).await?,
        Err(UserMessageAdmissionError::RejectedByHook)
    ));
    wait_for_successful_turn(thread).await;
    ThreadIdle::wait(thread).await;
    let request = requests.single_request();
    assert_eq!(
        request
            .message_input_texts("user")
            .iter()
            .filter(|text| text.as_str() == "independent notification")
            .count(),
        1
    );
    assert!(!request.body_contains_text("refused document caption"));
    assert!(request.inputs_of_type("agent_message").is_empty());
    assert_eq!(thread.agent_status().await, AgentStatus::Interrupted);
    assert_deferred_delivery(&test, &requests, /*prior*/ 1).await
}

#[tokio::test]
async fn refused_photo_does_not_release_interrupted_root_mail_with_wakes_enabled() -> Result<()> {
    let server = start_mock_server().await;
    let requests = responses::mount_sse_sequence(&server, deferred_delivery_responses()).await;
    let startup = Arc::new(RecoveryStartup::default());
    let mut registry = ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(startup.clone());
    registry.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    let test = text_only_codex()
        .with_extensions(Arc::new(registry.build()))
        .with_config(|config| {
            config
                .features
                .enable(Feature::WakeOnAgentMessages)
                .unwrap();
        })
        .build(&server)
        .await?;
    let thread = &test.codex;
    hold_recovery(thread, &startup).await?;
    thread.submit(Op::Interrupt).await?;
    wait_for_event_match(thread, |event| {
        matches!(event, EventMsg::TurnAborted(_)).then_some(())
    })
    .await;
    queue_deferred_update(thread).await?;
    assert_eq!(thread.agent_status().await, AgentStatus::Interrupted);
    assert!(matches!(
        refuse_idle_opener(thread, photo_request(), Some(UserMessageAttachment::Image)).await?,
        UserMessageAdmissionError::Admission(_)
    ));
    assert_eq!(thread.agent_status().await, AgentStatus::Interrupted);
    assert_deferred_delivery(&test, &requests, /*prior*/ 0).await
}

async fn persisted_user_message_texts(codex: &codex_core::CodexThread) -> Result<Vec<String>> {
    let rollout_path = codex.rollout_path().expect("user-message rollout path");
    let rollout = tokio::fs::read_to_string(rollout_path).await?;
    let mut texts = rollout
        .lines()
        .map(codex_rollout::parse_rollout_line)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter_map(|line| match line.item {
            RolloutItem::ResponseItem(response_item) => match response_item.item {
                ResponseItem::Message { role, content, .. } if role == "user" => {
                    let text = content
                        .into_iter()
                        .filter_map(|item| match item {
                            ContentItem::InputText { text } => Some(text),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    (!text.starts_with("<environment_context>")).then_some(text)
                }
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    texts.sort();
    Ok(texts)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_message_admission_reports_started_after_persistence() -> Result<()> {
    let server = start_mock_server().await;
    responses::mount_sse_once(&server, responses::sse_completed("resp-1")).await;
    let test = test_codex().build_with_auto_env(&server).await?;

    let admission = test
        .codex
        .submit_user_input_and_wait_for_persisted_admission(persisted_user_input_request(
            "first message",
            "client-message-1",
        ))
        .await
        .map_err(codex_protocol::error::CodexErr::from)?;
    assert!(matches!(admission, UserMessageAdmission::Started { .. }));

    assert_eq!(
        persisted_user_message_texts(test.codex.as_ref()).await?,
        vec!["first message".to_string()]
    );
    wait_for_event_match(test.codex.as_ref(), |event| {
        matches!(event, EventMsg::TurnComplete(_)).then_some(())
    })
    .await;

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_message_admission_reports_steered_after_persistence() -> Result<()> {
    let (release_response, response_gate) = oneshot::channel();
    let (server, _completions) = start_streaming_sse_server(vec![
        vec![
            StreamingSseChunk {
                gate: None,
                body: responses::sse(vec![ev_response_created("resp-1")]),
            },
            StreamingSseChunk {
                gate: Some(response_gate),
                body: responses::sse(vec![ev_completed("resp-1")]),
            },
        ],
        vec![StreamingSseChunk {
            gate: None,
            body: responses::sse(vec![ev_response_created("resp-2"), ev_completed("resp-2")]),
        }],
    ])
    .await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .build_with_streaming_server(&server)
        .await?;

    let active_turn_id = match test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "first message".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?
    {
        TurnInputSubmission::Started { turn_id, .. } => turn_id,
        other => panic!("expected initial turn start, got {other:?}"),
    };
    timeout(
        Duration::from_secs(5),
        server.wait_for_request_count(/*count*/ 1),
    )
    .await?;

    let steer_submission = tokio::spawn({
        let codex = Arc::clone(&test.codex);
        async move {
            codex
                .submit_user_input_and_wait_for_persisted_admission(persisted_user_input_request(
                    "follow-up while running",
                    "client-message-2",
                ))
                .await
        }
    });
    tokio::task::yield_now().await;
    assert!(
        !steer_submission.is_finished(),
        "persisted steer should wait for the active turn to persist the message"
    );

    release_response
        .send(())
        .expect("response gate should remain open");
    let admission = timeout(Duration::from_secs(5), steer_submission)
        .await
        .expect("steered admission should resolve once persistence succeeds")?
        .map_err(codex_protocol::error::CodexErr::from)?;
    assert_eq!(
        admission,
        UserMessageAdmission::Steered {
            turn_id: active_turn_id.clone(),
        }
    );
    assert_eq!(
        persisted_user_message_texts(test.codex.as_ref()).await?,
        vec![
            "first message".to_string(),
            "follow-up while running".to_string(),
        ]
    );
    wait_for_event_match(test.codex.as_ref(), |event| {
        matches!(event, EventMsg::TurnComplete(_)).then_some(())
    })
    .await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 2);
    let second_request = String::from_utf8(requests[1].clone())?;
    assert!(second_request.contains("follow-up while running"));

    server.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn persisted_user_message_admission_rejects_ephemeral_sessions_before_routing() -> Result<()>
{
    let server = start_mock_server().await;
    let test = test_codex().build_with_auto_env(&server).await?;
    let mut config = test.config.clone();
    config.ephemeral = true;
    let ephemeral = test
        .thread_manager
        .start_thread(StartThreadOptions::new(config))
        .await?;
    assert!(ephemeral.thread.rollout_path().is_none());

    let error = timeout(
        Duration::from_secs(5),
        ephemeral
            .thread
            .submit_user_input_and_wait_for_persisted_admission(persisted_user_input_request(
                "ephemeral message",
                "ephemeral-client-message",
            )),
    )
    .await
    .expect("ephemeral persisted admission should reject before routing")
    .expect_err("ephemeral sessions cannot durably admit user messages");
    assert!(matches!(
        error,
        UserMessageAdmissionError::Admission(error)
            if matches!(
                error.details(),
                CodexErrorDetails::Fatal(message)
                    if message == "Session persistence is disabled; cannot admit persisted user message."
            )
    ));

    let requests = server.received_requests().await.expect("recorded requests");
    assert!(
        !requests
            .iter()
            .any(|request| request.url.path().ends_with("/responses")),
        "rejected persisted admission must not start a turn"
    );

    ephemeral.thread.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_message_admission_reports_invalid_settings_and_recovers() -> Result<()> {
    let server = start_mock_server().await;
    responses::mount_sse_once(&server, responses::sse_completed("resp-1")).await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config.permissions.approval_policy =
                codex_core::config::Constrained::allow_only(AskForApproval::OnRequest);
        })
        .build_with_auto_env(&server)
        .await?;
    let codex = &test.codex;
    let mut invalid_request =
        persisted_user_input_request("invalid approval policy", "invalid-client-message");
    invalid_request.thread_settings.approval_policy = Some(AskForApproval::Never);

    let error = timeout(
        Duration::from_secs(5),
        codex.submit_user_input_and_wait_for_admission(invalid_request),
    )
    .await
    .expect("handler-side rejection should resolve promptly")
    .expect_err("disallowed approval settings should not be admitted");
    assert!(matches!(
        error.details(),
        CodexErrorDetails::InvalidRequest(_)
    ));

    let error_event = loop {
        let event = timeout(Duration::from_secs(5), codex.next_event())
            .await
            .expect("invalid settings should emit an error event promptly")?;
        match event.msg {
            EventMsg::Error(error) => break error,
            EventMsg::TurnComplete(_) => {
                panic!("invalid settings completed a turn without emitting an error")
            }
            EventMsg::StreamError(error) => {
                panic!("invalid settings unexpectedly started a model stream: {error:?}")
            }
            _ => {}
        }
    };
    assert_eq!(error_event.codex_error_info, Some(CodexErrorInfo::Other));

    let recovered = timeout(
        Duration::from_secs(5),
        codex.submit_user_input_and_wait_for_admission(persisted_user_input_request(
            "valid message after rejected settings",
            "valid-client-message",
        )),
    )
    .await
    .expect("session should accept a valid message after rejecting invalid settings")?;
    assert!(matches!(recovered, UserMessageAdmission::Started { .. }));

    loop {
        let event = timeout(Duration::from_secs(10), codex.next_event())
            .await
            .expect("recovered turn should finish promptly")?;
        match event.msg {
            EventMsg::Error(error) => panic!("settings rejection emitted another error: {error:?}"),
            EventMsg::StreamError(error) => panic!("recovered turn stream failed: {error:?}"),
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }

    Ok(())
}

#[tokio::test]
async fn user_message_admission_fails_promptly_after_session_shutdown() -> Result<()> {
    let server = start_mock_server().await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .build_with_auto_env(&server)
        .await?;
    let codex = &test.codex;
    codex.shutdown_and_wait().await?;

    let error = timeout(
        Duration::from_secs(5),
        codex.submit_user_input_and_wait_for_admission(persisted_user_input_request(
            "after shutdown",
            "client-message-1",
        )),
    )
    .await
    .expect("closed session should reject admission promptly")
    .expect_err("closed session should not accept user messages");
    assert!(matches!(
        error.details(),
        CodexErrorDetails::InternalAgentDied
    ));

    Ok(())
}
