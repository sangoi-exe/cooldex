use core_test_support::test_codex::local_requests;
use std::sync::Arc;
use std::time::Duration;

use codex_core::CodexThread;
use codex_core::InputWaitOutcome;
use codex_core::StartIfIdleSubmission;
use codex_core::StartThreadOptions;
use codex_core::TurnInput;
use codex_core::TurnInputRequest;
use codex_core::TurnInputSubmission;
use codex_core::TurnStartOptions;
use codex_core::UserMessageAdmissionError;
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_core::config::CurrentTimeReminderConfig;
use codex_extension_items::ExtensionItem;
use codex_extension_items::sleep::SleepItem;
use codex_features::Feature;
use codex_history::RolloutItem;
use codex_login::CodexAuth;
use codex_protocol::AgentPath;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Settings;
use codex_protocol::dynamic_tools::DynamicToolCallOutputContentItem;
use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
use codex_protocol::dynamic_tools::DynamicToolResponse;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::items::TurnItem;
use codex_protocol::models::AgentMessageInputContent;
use codex_protocol::models::ContentItem;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::openai_models::ToolMode;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::turn_input::CyberAccessProgram;
use codex_protocol::turn_input::TurnInputMode;
use codex_protocol::user_input::UserInput;
use core_test_support::context_snapshot;
use core_test_support::context_snapshot::ContextSnapshotOptions;
use core_test_support::context_snapshot::SnapshotEntry;
use core_test_support::responses;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_completed_with_tokens;
use core_test_support::responses::ev_custom_tool_call;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_function_call_with_namespace;
use core_test_support::responses::ev_message_item_added;
use core_test_support::responses::ev_output_text_delta;
use core_test_support::responses::ev_reasoning_item;
use core_test_support::responses::ev_reasoning_item_added;
use core_test_support::responses::ev_response_created;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::StreamingSseServer;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::TestCodexBuilder;
use core_test_support::test_codex::test_codex;
use core_test_support::test_codex::turn_permission_fields;
use core_test_support::wait_for_event;
use core_test_support::wait_for_event_match;
use core_test_support::wait_for_successful_turn;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::from_slice;
use serde_json::json;
use test_case::test_case;
use tokio::sync::Notify;
use tokio::sync::oneshot;
use wiremock::Mock;
use wiremock::Request;
use wiremock::matchers::method;
use wiremock::matchers::path_regex;

mod continuation;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_response_items_include_pending_mailbox_in_first_request() -> anyhow::Result<()> {
    let server = responses::start_mock_server().await;
    let response = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            ev_response_created("idle-response-items"),
            ev_completed("idle-response-items"),
        ]),
    )
    .await;
    let test = test_codex().build_with_auto_env(&server).await?;

    submit_queue_only_agent_mail(test.codex.as_ref(), "pending mailbox input").await;
    let submission = test
        .codex
        .start_turn_if_idle(TurnInputRequest::new(TurnInput::ResponseItem(
            responses::user_message_item("automatic response item"),
        )))
        .await?;
    let StartIfIdleSubmission::Started { turn_id, .. } = submission else {
        panic!("automatic input should start a turn");
    };
    wait_for_turn_complete(test.codex.as_ref()).await;

    let request = response.single_request();
    let request_body = request.body_json();
    responses::assert_root_turn(&request_body, Some(&turn_id))?;
    responses::assert_parent_turn(&request_body, /*expected*/ None)?;
    let user_messages = request.message_input_texts("user");
    assert!(
        user_messages
            .iter()
            .any(|message| message == "automatic response item")
    );
    assert!(
        request
            .inputs_of_type("agent_message")
            .iter()
            .any(|message| {
                message["author"] == "/root/worker"
                    && message["recipient"] == "/root"
                    && message["content"].as_array().is_some_and(|content| {
                        content.iter().any(|item| {
                            item["type"] == "input_text" && item["text"] == "pending mailbox input"
                        })
                    })
            })
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_tool_output_starts_instruction_turn() -> anyhow::Result<()> {
    let server = responses::start_mock_server().await;
    let response = responses::mount_sse_once(
        &server,
        responses::sse(vec![ev_response_created("turn"), ev_completed("turn")]),
    )
    .await;
    let test = test_codex().build_with_auto_env(&server).await?;

    let expected_output = json!({
        "type": "function_call_output",
        "name": "send_message_to_thread",
        "namespace": "codex_app",
        "output": "delegated work",
    });
    let output = serde_json::from_value(expected_output.clone())?;

    let submission = test
        .codex
        .start_or_steer_turn(TurnInputRequest::new(TurnInput::ResponseItem(output)))
        .await?;
    let TurnInputSubmission::Started { turn_id, .. } = submission else {
        panic!("standalone output should start a turn");
    };
    wait_for_turn_complete(test.codex.as_ref()).await;

    let request = response.single_request();
    responses::assert_root_turn(&request.body_json(), Some(&turn_id))?;
    let output = &request.inputs_of_type("function_call_output")[0];
    assert_eq!(output["name"], expected_output["name"]);
    assert_eq!(output["namespace"], expected_output["namespace"]);
    assert_eq!(output["output"], expected_output["output"]);
    assert!(output.get("call_id").is_none());

    Ok(())
}

// Merge-safety anchor: idle TurnSlot admission carries submitted input into the first model request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_user_input_reaches_the_first_model_request() -> anyhow::Result<()> {
    let server = responses::start_mock_server().await;
    let response = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            ev_response_created("idle-user-input"),
            ev_completed("idle-user-input"),
        ]),
    )
    .await;
    let test = test_codex().build_with_auto_env(&server).await?;

    let expected_input = vec![UserInput::Text {
        text: "queued user input reaches the first request".to_string(),
        text_elements: Vec::new(),
    }];
    let submission = test
        .codex
        .start_turn_if_idle(TurnInputRequest::new(TurnInput::UserInput {
            content: expected_input.clone(),
            client_id: Some("queued-user-message".to_string()),
        }))
        .await?;
    assert!(matches!(submission, StartIfIdleSubmission::Started { .. }));

    let user_message = core_test_support::wait_for_event_match(test.codex.as_ref(), |event| {
        let EventMsg::ItemCompleted(event) = event else {
            return None;
        };
        let TurnItem::UserMessage(item) = &event.item else {
            return None;
        };
        Some(item.clone())
    })
    .await;
    assert_eq!(
        Some("queued-user-message".to_string()),
        user_message.client_id
    );
    assert_eq!(expected_input, user_message.content);
    wait_for_turn_complete(test.codex.as_ref()).await;

    let request = response.single_request();
    let request_body = request.body_json();
    let turn_id = request_body["client_metadata"]["turn_id"]
        .as_str()
        .expect("idle user turn id");
    responses::assert_root_turn(&request_body, Some(turn_id))?;
    assert!(
        request
            .message_input_texts("user")
            .iter()
            .any(|text| text == "queued user input reaches the first request"),
        "the first Responses request should contain the queued user message"
    );

    Ok(())
}

fn ev_message_item_done(id: &str, text: &str) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "message",
            "role": "assistant",
            "id": id,
            "content": [{"type": "output_text", "text": text}]
        }
    })
}

fn sse_event(event: Value) -> String {
    responses::sse(vec![event])
}

fn message_input_texts(body: &Value, role: &str) -> Vec<String> {
    body.get("input")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("message"))
        .filter(|item| item.get("role").and_then(Value::as_str) == Some(role))
        .filter_map(|item| item.get("content").and_then(Value::as_array))
        .flatten()
        .filter(|span| span.get("type").and_then(Value::as_str) == Some("input_text"))
        .filter_map(|span| span.get("text").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn function_call_output_text<'a>(body: &'a Value, call_id: &str) -> Option<&'a str> {
    body.get("input")
        .and_then(Value::as_array)?
        .iter()
        .find(|item| {
            item.get("type").and_then(Value::as_str) == Some("function_call_output")
                && item.get("call_id").and_then(Value::as_str) == Some(call_id)
        })?
        .get("output")?
        .as_str()
}

fn request_body_contains(request: &wiremock::Request, text: &str) -> bool {
    let body = match request
        .headers
        .get("content-encoding")
        .and_then(|encoding| encoding.to_str().ok())
    {
        Some(encoding) if encoding.eq_ignore_ascii_case("zstd") => {
            zstd::stream::decode_all(std::io::Cursor::new(&request.body)).ok()
        }
        _ => Some(request.body.clone()),
    };
    body.and_then(|body| String::from_utf8(body).ok())
        .is_some_and(|body| body.contains(text))
}

fn assert_interrupted_sleep_output(output: Option<&str>) {
    let Some(output) = output else {
        panic!("sleep output missing");
    };
    let Some(wall_time) = output
        .strip_prefix("Wall time: ")
        .and_then(|output| output.strip_suffix(" seconds\nSleep interrupted by new input."))
    else {
        panic!("sleep output should include wall time");
    };
    assert!(
        wall_time.parse::<f64>().is_ok(),
        "sleep wall time should be a number"
    );
}

fn chunk(event: Value) -> StreamingSseChunk {
    StreamingSseChunk {
        gate: None,
        body: responses::sse(vec![event]),
    }
}

fn gated_chunk(gate: oneshot::Receiver<()>, events: Vec<Value>) -> StreamingSseChunk {
    StreamingSseChunk {
        gate: Some(gate),
        body: responses::sse(events),
    }
}

fn response_completed_chunks(response_id: &str) -> Vec<StreamingSseChunk> {
    vec![
        chunk(ev_response_created(response_id)),
        chunk(ev_completed(response_id)),
    ]
}

// Merge-safety anchor: direct streaming compaction fixtures reserve the operation-local handoff response before each compaction response so later streams retain their asserted request roles.
fn pre_compact_handoff_chunks() -> Vec<StreamingSseChunk> {
    vec![
        chunk(ev_message_item_done(
            "pre-compact-handoff",
            "continue after compaction",
        )),
        chunk(ev_completed("pre-compact-handoff")),
    ]
}

async fn build_codex(server: &StreamingSseServer) -> Arc<CodexThread> {
    test_codex()
        .with_config(|config| config.update_plan_enabled = true)
        .with_model("gpt-5.4")
        .build_with_streaming_server(server)
        .await
        .expect("build streaming Codex test session")
        .codex
}

async fn submit_user_input(codex: &CodexThread, text: &str) {
    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: text.to_string(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("submit user input");
}

async fn submit_danger_full_access_user_turn(test: &TestCodex, text: &str) {
    let (sandbox_policy, permission_profile) =
        turn_permission_fields(PermissionProfile::Disabled, test.config.cwd.as_path());
    test.codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: text.to_string(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                environments: Some(local_requests(test.config.cwd.clone())),
                approval_policy: Some(AskForApproval::Never),
                sandbox_policy: Some(sandbox_policy),
                permission_profile,
                collaboration_mode: Some(CollaborationMode {
                    mode: ModeKind::Default,
                    settings: Settings {
                        model: test.session_configured.model.clone(),
                        reasoning_effort: None,
                        developer_instructions: None,
                    },
                }),
                ..Default::default()
            }),
        )
        .await
        .expect("submit user turn");
}

async fn steer_user_input(codex: &CodexThread, text: &str) {
    let submission = codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: text.to_string(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("steer user input");
    assert!(matches!(submission, TurnInputSubmission::Steered { .. }));
}

async fn enqueue_queue_only_agent_mail(codex: &CodexThread, text: &str) {
    codex
        .submit(Op::InterAgentCommunication {
            communication: InterAgentCommunication::new(
                AgentPath::try_from("/root/worker").expect("worker path should parse"),
                AgentPath::root(),
                Vec::new(),
                text.to_string(),
                /*trigger_turn*/ false,
            ),
            start_options: Default::default(),
        })
        .await
        .expect("submit queue-only agent mail");
}

async fn submit_queue_only_agent_mail(codex: &CodexThread, text: &str) {
    enqueue_queue_only_agent_mail(codex, text).await;
    codex
        .submit(Op::RealtimeConversationListVoices)
        .await
        .expect("submit list-voices barrier");
    wait_for_event(codex, |event| {
        matches!(event, EventMsg::RealtimeConversationListVoicesResponse(_))
    })
    .await;
}

async fn wait_for_reasoning_item_started(codex: &CodexThread) {
    wait_for_event(codex, |event| {
        matches!(
            event,
            EventMsg::ItemStarted(item_started)
                if matches!(&item_started.item, TurnItem::Reasoning(_))
        )
    })
    .await;
}

async fn wait_for_agent_message(codex: &CodexThread, text: &str) {
    let final_message = wait_for_event(
        codex,
        |event| matches!(event, EventMsg::AgentMessage(message) if message.message == text),
    )
    .await;
    assert!(matches!(final_message, EventMsg::AgentMessage(_)));
}

async fn wait_for_turn_complete(codex: &CodexThread) {
    wait_for_event(codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;
}

async fn wait_for_sleep_item_started(codex: &CodexThread, call_id: &str, duration_ms: u64) {
    let event = wait_for_event(codex, |event| {
        matches!(
            event,
            EventMsg::ItemStarted(started)
                if matches!(
                    &started.item,
                    TurnItem::Extension(ExtensionItem::Sleep(item)) if item.id == call_id
                )
        )
    })
    .await;
    let EventMsg::ItemStarted(started) = event else {
        unreachable!("wait predicate only accepts item/started events");
    };
    let TurnItem::Extension(ExtensionItem::Sleep(item)) = started.item else {
        unreachable!("wait predicate only accepts sleep items");
    };
    assert_eq!(
        item,
        SleepItem {
            id: call_id.to_string(),
            duration_ms,
        }
    );
}

async fn wait_for_sleep_item_completed(codex: &CodexThread, call_id: &str, duration_ms: u64) {
    let event = wait_for_event(codex, |event| {
        matches!(
            event,
            EventMsg::ItemCompleted(completed)
                if matches!(
                    &completed.item,
                    TurnItem::Extension(ExtensionItem::Sleep(item)) if item.id == call_id
                )
        )
    })
    .await;
    let EventMsg::ItemCompleted(completed) = event else {
        unreachable!("wait predicate only accepts item/completed events");
    };
    let TurnItem::Extension(ExtensionItem::Sleep(item)) = completed.item else {
        unreachable!("wait predicate only accepts sleep items");
    };
    assert_eq!(
        item,
        SleepItem {
            id: call_id.to_string(),
            duration_ms,
        }
    );
}

struct SleepingRootExtension;

impl codex_extension_api::ThreadLifecycleContributor<codex_core::config::Config>
    for SleepingRootExtension
{
    fn on_thread_start<'a>(
        &'a self,
        input: codex_extension_api::ThreadStartInput<'a, codex_core::config::Config>,
    ) -> codex_extension_api::ExtensionFuture<'a, ()> {
        Box::pin(async move {
            input.thread_store.insert(SleepItem {
                id: "clock-wait-1".to_string(),
                duration_ms: 60_000,
            });
        })
    }
}

#[test_case(false, Some("automation"), None, false; "live_root")]
#[test_case(true, Some("automation"), None, false; "reloaded_root")]
#[test_case(true, Some("automation"), Some("original-parent"), false; "reloaded_delegated")]
#[test_case(true, None, None, false; "reloaded_unknown")]
#[test_case(false, Some("automation"), Some("original-parent"), true; "settings_while_asleep")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_only_agent_mail_wakes_sleeping_root_with_previous_turn_context(
    reload: bool,
    trigger: Option<&str>,
    parent: Option<&str>,
    update_settings: bool,
) -> anyhow::Result<()> {
    const CHILD_MESSAGE: &str = "worker completed";

    let server = responses::start_mock_server().await;
    let requests = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse_completed("resp-earlier-human"),
            responses::sse_completed("resp-initial"),
            responses::sse_completed("resp-wake"),
        ],
    )
    .await;
    let mut extensions =
        codex_extension_api::ExtensionRegistryBuilder::<codex_core::config::Config>::new();
    extensions.thread_lifecycle_contributor(Arc::new(SleepingRootExtension));
    let mut builder = test_codex()
        .with_model("gpt-5.4")
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_extensions(Arc::new(extensions.build()));
    let mut test = builder.build_with_auto_env(&server).await?;

    test.codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "establish an earlier human context".to_string(),
                text_elements: Vec::new(),
            }])
            .on_start(TurnStartOptions {
                turn_trigger: Some("composer".to_string()),
                ..Default::default()
            }),
        )
        .await?;
    wait_for_turn_complete(&test.codex).await;
    // Automatic turns need not replace the model-context baseline on replay.
    let TurnInputSubmission::Started { turn_id, .. } = test
        .codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(Vec::new()).on_start(TurnStartOptions {
                turn_trigger: trigger.map(str::to_owned),
                parent_turn_id: parent.map(str::to_owned),
                root_turn_id: parent.map(|_| "original-root".to_string()),
                cyber_access_program: Some(CyberAccessProgram::Standard),
                ..Default::default()
            }),
        )
        .await?
    else {
        panic!("expected an automatic turn");
    };
    wait_for_turn_complete(&test.codex).await;
    if reload {
        if let Some(url) = test.executor_environment().exec_server_url() {
            builder = builder.with_exec_server_url(url);
        }
        test = builder.restart(&server, &test).await?;
    }
    if update_settings {
        core_test_support::submit_thread_settings(
            &test.codex,
            ThreadSettingsOverrides {
                effort: Some(Some(ReasoningEffort::Low)),
                ..Default::default()
            },
        )
        .await?;
    }
    enqueue_queue_only_agent_mail(&test.codex, CHILD_MESSAGE).await;
    wait_for_turn_complete(&test.codex).await;

    let captured = requests.requests();
    let metadata = captured
        .iter()
        .skip(1)
        .map(|request| {
            serde_json::from_str::<Value>(
                &request.header("x-codex-turn-metadata").expect("metadata"),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let root = parent.map_or(turn_id.as_str(), |_| "original-root");
    assert_eq!(
        metadata
            .iter()
            .map(|value| (
                value["turn_trigger"].as_str(),
                value["parent_turn_id"].as_str(),
                value["root_turn_id"].as_str(),
            ))
            .collect::<Vec<_>>(),
        vec![(trigger, parent, Some(root)); 2],
    );
    assert_ne!(metadata[0]["turn_id"], metadata[1]["turn_id"]);
    // Live wake keeps the existing execution-setting behavior. Attribution after
    // reload must use the automatic turn, not the earlier human context baseline.
    if !reload {
        assert_eq!(
            captured
                .iter()
                .skip(1)
                .map(|request| request.body_json()["access_programs"].clone())
                .collect::<Vec<_>>(),
            vec![json!({"cyber": "standard"}); 2],
        );
    }
    let history = test
        .codex
        .load_history(/*include_archived*/ true)
        .await
        .expect("load persisted thread history");
    assert!(history.items.iter().any(|item| {
        matches!(
            item,
            RolloutItem::ResponseItem(envelope)
                if matches!(
                    &envelope.item,
                    codex_protocol::models::ResponseItem::AgentMessage { content, .. }
                        if content.iter().any(|content| matches!(
                            content,
                            codex_protocol::models::AgentMessageInputContent::InputText { text }
                                if text == CHILD_MESSAGE
                        ))
                )
        )
    }));

    if parent.is_none() {
        return Ok(());
    }
    let followup =
        responses::mount_sse_once(&server, responses::sse_completed("resp-followup")).await;
    test.codex
        .submit(Op::InterAgentCommunication {
            communication: InterAgentCommunication::new(
                AgentPath::try_from("/root/worker").expect("worker path should parse"),
                AgentPath::root(),
                Vec::new(),
                "start different work".to_string(),
                /*trigger_turn*/ true,
            ),
            start_options: TurnStartOptions {
                turn_trigger: Some("composer".to_string()),
                parent_turn_id: Some("new-parent".to_string()),
                root_turn_id: Some("new-root".to_string()),
                ..Default::default()
            },
        })
        .await?;
    wait_for_turn_complete(&test.codex).await;
    let followup: Value = serde_json::from_str(
        &followup
            .single_request()
            .header("x-codex-turn-metadata")
            .expect("metadata"),
    )?;
    assert_eq!(
        (
            followup["turn_trigger"].as_str(),
            followup["parent_turn_id"].as_str(),
            followup["root_turn_id"].as_str(),
        ),
        (Some("composer"), Some("new-parent"), Some("new-root")),
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum WaitInput {
    UserSteer,
    PendingInjection,
    LiveInjection,
}

#[test_case(WaitInput::UserSteer; "user_steer")]
#[test_case(WaitInput::PendingInjection; "already_pending_injection")]
#[test_case(WaitInput::LiveInjection; "injection_while_waiting")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_interrupts_wait_agent_and_is_sent_in_follow_up_request(input: WaitInput) {
    const WAIT_CALL_ID: &str = "wait-call";
    const INITIAL_PROMPT: &str = "wait for an agent";
    const STEER_PROMPT: &str = "stop waiting and continue";
    const MULTI_AGENT_V2_NAMESPACE: &str = "collaboration";

    let (release_wait, wait_gate) = oneshot::channel();
    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        gated_chunk(
            wait_gate,
            vec![
                ev_function_call_with_namespace(
                    WAIT_CALL_ID,
                    MULTI_AGENT_V2_NAMESPACE,
                    "wait_agent",
                    r#"{"timeout_ms":10000}"#,
                ),
                ev_completed("resp-1"),
            ],
        ),
    ];
    let (server, _completions) =
        start_streaming_sse_server(vec![first_chunks, response_completed_chunks("resp-2")]).await;
    let codex = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config
                .features
                .enable(Feature::MultiAgentV2)
                .expect("test config should allow feature update");
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build Codex test session")
        .codex;

    submit_user_input(&codex, INITIAL_PROMPT).await;
    server.wait_for_request_count(/*count*/ 1).await;
    if matches!(input, WaitInput::PendingInjection) {
        // Hold the tool call until the injection and its activity signal are queued.
        codex
            .inject_if_running(vec![responses::user_message_item(STEER_PROMPT)])
            .await
            .expect("inject into active turn");
    }
    release_wait.send(()).expect("release wait tool call");
    wait_for_event(&codex, |event| {
        matches!(event, EventMsg::CollabWaitingBegin(_))
    })
    .await;

    match input {
        WaitInput::UserSteer => steer_user_input(&codex, STEER_PROMPT).await,
        WaitInput::LiveInjection => codex
            .inject_if_running(vec![responses::user_message_item(STEER_PROMPT)])
            .await
            .expect("inject into active turn"),
        WaitInput::PendingInjection => {}
    }
    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 2);
    let second: Value = from_slice(&requests[1]).expect("parse second request");
    let relevant_user_input = message_input_texts(&second, "user")
        .into_iter()
        .filter(|text| text == INITIAL_PROMPT || text == STEER_PROMPT)
        .collect::<Vec<_>>();
    assert_eq!(
        relevant_user_input,
        vec![INITIAL_PROMPT.to_string(), STEER_PROMPT.to_string()]
    );
    let wait_output = function_call_output_text(&second, WAIT_CALL_ID).expect("wait_agent output");
    assert_eq!(
        serde_json::from_str::<Value>(wait_output).expect("parse wait_agent output"),
        json!({
            "message": "Wait interrupted by new input.",
            "timed_out": false,
        })
    );

    server.shutdown().await;
}

#[test_case("all_final"; "all final")]
#[test_case("any_final"; "any final")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// Merge-safety anchor: a V2 targeted wait returns on real pending child mail without consuming it;
// the next parent sampling request owns the normal agent-message delivery.
async fn targeted_wait_delivers_pending_child_mail_to_next_parent_request(return_when: &str) {
    const ROOT_PROMPT: &str = "spawn and wait for a running worker";
    const CHILD_PROMPT: &str = "remain available while the parent waits";
    const CHILD_STEER_PROMPT: &str = "send the parent an update and remain available";
    const CHILD_MESSAGE: &str = "the running worker has an update";
    const SPAWN_CALL_ID: &str = "spawn-running-worker";
    const CHILD_INITIAL_WAIT_CALL_ID: &str = "hold-running-worker";
    const CHILD_SEND_CALL_ID: &str = "send-running-worker-update";
    const CHILD_SECOND_WAIT_CALL_ID: &str = "hold-after-sending-update";
    const PARENT_WAIT_CALL_ID: &str = "wait-for-running-worker";

    let server = responses::start_mock_server().await;
    let spawn_arguments = json!({
        "message": CHILD_PROMPT,
        "task_name": "worker",
        "fork_turns": "none",
    })
    .to_string();
    let parent_wait_arguments = json!({
        "targets": ["/root/worker"],
        "return_when": return_when,
        "disable_timeout": true,
    })
    .to_string();
    let child_send_arguments = json!({
        "target": "/root",
        "message": CHILD_MESSAGE,
    })
    .to_string();
    let mut child_send_event = ev_function_call_with_namespace(
        CHILD_SEND_CALL_ID,
        "collaboration",
        "send_message",
        &child_send_arguments,
    );
    child_send_event["item"]["encrypted_function_args"] = json!([]);

    let _root_spawn_request = responses::mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_body_contains(request, ROOT_PROMPT)
                && !request_body_contains(request, SPAWN_CALL_ID)
        },
        responses::sse(vec![
            ev_response_created("resp-root-spawn"),
            ev_function_call_with_namespace(
                SPAWN_CALL_ID,
                "collaboration",
                "spawn_agent",
                &spawn_arguments,
            ),
            ev_completed("resp-root-spawn"),
        ]),
    )
    .await;
    let _child_initial_wait_request = responses::mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_body_contains(request, CHILD_PROMPT)
                && !request_body_contains(request, ROOT_PROMPT)
                && !request_body_contains(request, CHILD_INITIAL_WAIT_CALL_ID)
        },
        responses::sse(vec![
            ev_response_created("resp-child-wait"),
            ev_function_call_with_namespace(
                CHILD_INITIAL_WAIT_CALL_ID,
                "collaboration",
                "wait_agent",
                r#"{"timeout_ms":3600000}"#,
            ),
            ev_completed("resp-child-wait"),
        ]),
    )
    .await;
    let _root_wait_request = responses::mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_body_contains(request, ROOT_PROMPT)
                && request_body_contains(request, SPAWN_CALL_ID)
                && !request_body_contains(request, PARENT_WAIT_CALL_ID)
        },
        responses::sse(vec![
            ev_response_created("resp-root-wait"),
            ev_function_call_with_namespace(
                PARENT_WAIT_CALL_ID,
                "collaboration",
                "wait_agent",
                &parent_wait_arguments,
            ),
            ev_completed("resp-root-wait"),
        ]),
    )
    .await;
    let _child_send_request = responses::mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_body_contains(request, CHILD_PROMPT)
                && request_body_contains(request, CHILD_STEER_PROMPT)
                && request_body_contains(request, CHILD_INITIAL_WAIT_CALL_ID)
                && !request_body_contains(request, CHILD_SEND_CALL_ID)
                && !request_body_contains(request, ROOT_PROMPT)
        },
        responses::sse(vec![
            ev_response_created("resp-child-send"),
            child_send_event,
            ev_completed("resp-child-send"),
        ]),
    )
    .await;
    let _child_second_wait_request = responses::mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_body_contains(request, CHILD_PROMPT)
                && request_body_contains(request, CHILD_SEND_CALL_ID)
                && !request_body_contains(request, CHILD_SECOND_WAIT_CALL_ID)
                && !request_body_contains(request, ROOT_PROMPT)
        },
        responses::sse(vec![
            ev_response_created("resp-child-second-wait"),
            ev_function_call_with_namespace(
                CHILD_SECOND_WAIT_CALL_ID,
                "collaboration",
                "wait_agent",
                r#"{"timeout_ms":3600000}"#,
            ),
            ev_completed("resp-child-second-wait"),
        ]),
    )
    .await;
    let next_parent_request = responses::mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_body_contains(request, ROOT_PROMPT)
                && request_body_contains(request, PARENT_WAIT_CALL_ID)
        },
        responses::sse(vec![
            ev_response_created("resp-root-delivery"),
            ev_completed("resp-root-delivery"),
        ]),
    )
    .await;

    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            for feature in [Feature::Collab, Feature::MultiAgentV2] {
                config
                    .features
                    .enable(feature)
                    .expect("test config should allow feature update");
            }
        })
        .build_with_auto_env(&server)
        .await
        .expect("build Codex test session");
    let mut created_threads = test.thread_manager.subscribe_thread_created();

    submit_user_input(test.codex.as_ref(), ROOT_PROMPT).await;
    let child_thread_id = created_threads
        .recv()
        .await
        .expect("spawn should create the running worker");
    let child = test
        .thread_manager
        .get_thread(child_thread_id)
        .await
        .expect("look up spawned worker");

    wait_for_event_match(test.codex.as_ref(), |event| match event {
        EventMsg::CollabWaitingBegin(wait)
            if wait.call_id == PARENT_WAIT_CALL_ID
                && wait.receiver_thread_ids == vec![child_thread_id] =>
        {
            Some(())
        }
        EventMsg::Error(error) => panic!(
            "parent failed before entering targeted wait: {}",
            error.message
        ),
        EventMsg::TurnComplete(completed) => {
            panic!("parent completed before entering targeted wait: {completed:?}")
        }
        _ => None,
    })
    .await;
    wait_for_event_match(child.as_ref(), |event| match event {
        EventMsg::CollabWaitingBegin(wait) if wait.call_id == CHILD_INITIAL_WAIT_CALL_ID => {
            Some(())
        }
        EventMsg::Error(error) => panic!("child failed before holding: {}", error.message),
        EventMsg::TurnComplete(completed) => {
            panic!("child completed before sending its update: {completed:?}")
        }
        _ => None,
    })
    .await;
    assert_eq!(
        child.agent_status().await,
        AgentStatus::Running,
        "the sender must remain nonfinal before it sends mail"
    );

    steer_user_input(child.as_ref(), CHILD_STEER_PROMPT).await;
    wait_for_event_match(child.as_ref(), |event| match event {
        EventMsg::CollabWaitingBegin(wait) if wait.call_id == CHILD_SECOND_WAIT_CALL_ID => Some(()),
        EventMsg::Error(error) => panic!("child failed before its second hold: {}", error.message),
        EventMsg::TurnComplete(completed) => {
            panic!("child completed after sending its update: {completed:?}")
        }
        _ => None,
    })
    .await;
    wait_for_event_match(test.codex.as_ref(), |event| match event {
        EventMsg::TurnComplete(completed) if completed.error.is_none() => Some(()),
        EventMsg::Error(error) => panic!(
            "parent failed while returning from targeted wait: {}",
            error.message
        ),
        EventMsg::TurnComplete(completed) => {
            panic!("parent completed with an error after targeted wait: {completed:?}")
        }
        _ => None,
    })
    .await;

    assert_eq!(
        child.agent_status().await,
        AgentStatus::Running,
        "the sender must remain nonfinal after its mail releases the parent"
    );
    let request = next_parent_request.single_request();
    let body = request.body_json();
    let wait_output = function_call_output_text(&body, PARENT_WAIT_CALL_ID)
        .expect("next parent request should contain targeted wait output");
    assert_eq!(
        serde_json::from_str::<Value>(wait_output).expect("parse targeted wait output"),
        json!({
            "message": "Wait completed.",
            "timed_out": false,
            "status": {"/root/worker": "running"},
        })
    );
    assert!(
        !wait_output.contains(CHILD_MESSAGE),
        "queued mail must not be embedded in the targeted wait result"
    );
    assert_eq!(
        responses::strip_response_item_ids_from_json(responses::strip_metadata_from_json(
            Value::Array(request.inputs_of_type("agent_message")),
        )),
        Value::Array(vec![json!({
            "type": "agent_message",
            "author": "/root/worker",
            "recipient": "/root",
            "content": [{
                "type": "input_text",
                "text": format!(
                    "Message Type: MESSAGE\nTask name: /root\nSender: /root/worker\nPayload:\n{CHILD_MESSAGE}"
                ),
            }],
        })])
    );
}

#[test_case(true, InputWaitOutcome::Steered; "already_pending")]
#[test_case(false, InputWaitOutcome::Steered; "arrives_while_waiting")]
#[test_case(false, InputWaitOutcome::MailboxActivity; "agent_message_while_waiting")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_wait_wakes_on_turn_input(
    queue_before_wait: bool,
    injection_outcome: InputWaitOutcome,
) -> anyhow::Result<()> {
    let server = responses::start_mock_server().await;
    let test = test_codex()
        .with_config(|config| {
            config.agents_enabled = false;
            config
                .features
                .disable(Feature::MultiAgentV2)
                .expect("disable native MA");
        })
        .build_with_auto_env(&server)
        .await?;
    // The host owns this plugin tool; the thread has no native MA tools or runtime.
    let thread = test
        .thread_manager
        .start_thread(StartThreadOptions {
            dynamic_tools: vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "plugin_wait".to_string(),
                description: "Wait for worker results or new input.".to_string(),
                input_schema: json!({"type": "object", "properties": {}}),
                defer_loading: false,
            })],
            ..StartThreadOptions::new(test.config.clone())
        })
        .await?
        .thread;
    let first = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            ev_response_created("plugin-wait"),
            ev_function_call("wait-call", "plugin_wait", "{}"),
            ev_completed("plugin-wait"),
        ]),
    )
    .await;
    let TurnInputSubmission::Started { turn_id, .. } = thread
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "wait for the workers".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?
    else {
        panic!("initial input should start a turn");
    };
    let (notification, wait_message) = if injection_outcome == InputWaitOutcome::MailboxActivity {
        (
            json!({
                "type": "agent_message", "author": "/root/worker", "recipient": "/root",
                "content": [{"type": "input_text", "text": "worker is done"}],
            }),
            "Wait completed.",
        )
    } else {
        (
            json!({
                "type": "function_call_output", "namespace": "local_ma",
                "name": "worker_result", "output": "worker is done",
            }),
            "Wait interrupted by new input.",
        )
    };
    let mut followups = Vec::new();
    // Exercise injection and user steering in the same turn. The second wait
    // must start clean after the model consumes the first delivery.
    for (call_id, injected_input) in [
        (
            "wait-call",
            Some(serde_json::from_value(notification.clone())?),
        ),
        ("wait-after-injection", None),
    ] {
        wait_for_event(&thread, |event| {
            matches!(event, EventMsg::DynamicToolCallRequest(request) if request.call_id == call_id)
        })
        .await;
        assert_eq!(
            thread.multi_agent_version(),
            Some(MultiAgentVersion::Disabled)
        );
        let response = if injected_input.is_some() {
            responses::sse(vec![
                ev_response_created("after-injection"),
                ev_function_call("wait-after-injection", "plugin_wait", "{}"),
                ev_completed("after-injection"),
            ])
        } else {
            responses::sse_completed("followup")
        };
        followups.push(responses::mount_sse_once(&server, response).await);

        // Dropping a wait must leave both the turn and its input untouched.
        let mut cancelled_wait = Box::pin(thread.wait_for_input_activity(&turn_id, Duration::MAX));
        assert!(futures::poll!(cancelled_wait.as_mut()).is_pending());
        drop(cancelled_wait);
        let wait = thread.wait_for_input_activity(&turn_id, Duration::from_secs(10));
        let deliver = async {
            if let Some(item) = injected_input {
                thread.inject_response_items(vec![item]).await?;
                anyhow::Ok((injection_outcome, wait_message))
            } else {
                steer_user_input(&thread, "stop waiting and work on X").await;
                Ok((InputWaitOutcome::Steered, "Wait interrupted by new input."))
            }
        };
        let (observed, (expected, message)) = if queue_before_wait {
            let delivered = deliver.await?;
            (wait.await, delivered)
        } else {
            tokio::try_join!(biased; async { anyhow::Ok(wait.await) }, deliver)?
        };
        assert_eq!(observed, expected);
        // Another observer sees the same input: waiting never consumes it.
        assert_eq!(
            tokio::time::timeout(
                Duration::from_secs(10),
                thread.wait_for_input_activity(&turn_id, Duration::MAX),
            )
            .await?,
            expected
        );
        thread
            .submit(Op::DynamicToolResponse {
                id: call_id.to_string(),
                response: DynamicToolResponse {
                    content_items: vec![DynamicToolCallOutputContentItem::InputText {
                        text: message.to_string(),
                    }],
                    success: true,
                },
            })
            .await?;
    }
    wait_for_turn_complete(&thread).await;
    first.single_request();
    let requests = followups
        .iter()
        .map(responses::ResponseMock::single_request)
        .collect::<Vec<_>>();
    for request in &requests {
        assert_eq!(
            request
                .inputs_of_type(notification["type"].as_str().expect("item type"))
                .into_iter()
                .filter(|item| item["name"] == notification["name"])
                .map(responses::strip_metadata_from_json)
                .map(responses::strip_response_item_ids_from_json)
                .collect::<Vec<_>>(),
            vec![notification.clone()],
        );
    }
    let request = requests.last().expect("final model request");
    assert_eq!(
        request
            .message_input_texts("user")
            .into_iter()
            .filter(|text| matches!(
                text.as_str(),
                "wait for the workers" | "stop waiting and work on X"
            ))
            .collect::<Vec<_>>(),
        vec!["wait for the workers", "stop waiting and work on X"],
    );
    assert!(
        request.function_call_output("wait-call")["output"]
            .as_str()
            .expect("plugin output is text")
            .contains(wait_message)
    );
    assert_eq!(
        thread
            .wait_for_input_activity(&turn_id, Duration::ZERO)
            .await,
        InputWaitOutcome::TimedOut
    );
    Ok(())
}

#[test_case(true; "interrupted")]
#[test_case(false; "completed")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_input_wait_observes_activity_after_original_turn_ends(
    interrupt: bool,
) -> anyhow::Result<()> {
    let (release_first, first_gate) = oneshot::channel();
    let (release_second, second_gate) = oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![gated_chunk(
            first_gate,
            vec![ev_response_created("first"), ev_completed("first")],
        )],
        vec![gated_chunk(
            second_gate,
            vec![ev_response_created("second"), ev_completed("second")],
        )],
    ])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.agents_enabled = false;
            config
                .features
                .disable(Feature::MultiAgentV2)
                .expect("disable native MA");
            config
                .features
                .disable(Feature::InstantInterrupt)
                .expect("keep the held response active");
        })
        .build_with_streaming_server(&server)
        .await?;
    let TurnInputSubmission::Started { turn_id, .. } = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "first task".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?
    else {
        panic!("initial input should start a turn");
    };
    server.wait_for_request_count(/*count*/ 1).await;
    let wait = test
        .codex
        .wait_for_input_activity(&turn_id, Duration::from_secs(10));
    tokio::pin!(wait);
    let end_original_turn = async {
        if interrupt {
            test.codex.submit(Op::Interrupt).await?;
            wait_for_event(&test.codex, |event| {
                matches!(event, EventMsg::TurnAborted(_))
            })
            .await;
        }
        let _ = release_first.send(());
        if !interrupt {
            wait_for_turn_complete(&test.codex).await;
        }
        anyhow::Ok(())
    };
    tokio::select! {
        biased;
        outcome = &mut wait => panic!("wait ended before replacement input: {outcome:?}"),
        result = end_original_turn => result?,
    }

    // Poll both observers before driving the replacement and while it acquires the turn lock.
    let (original, late, ()) = tokio::join!(
        biased;
        wait,
        test.codex.wait_for_input_activity(&turn_id, Duration::from_secs(10)),
        async {
            submit_user_input(&test.codex, "replacement task").await;
            server.wait_for_request_count(/*count*/ 2).await;
            steer_user_input(&test.codex, "input for the replacement").await;
        },
    );
    assert_eq!(original, InputWaitOutcome::Steered);
    assert_eq!(late, InputWaitOutcome::Steered);
    test.codex.submit(Op::Interrupt).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnAborted(_))
    })
    .await;
    let _ = release_second.send(());
    server.shutdown().await;
    Ok(())
}

#[test_case(WaitInput::UserSteer; "user_steer")]
#[test_case(WaitInput::PendingInjection; "already_pending_injection")]
#[test_case(WaitInput::LiveInjection; "injection_while_waiting")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn any_new_input_interrupts_sleep(input: WaitInput) {
    const FIRST_SLEEP_CALL_ID: &str = "sleep-call-1";
    const SECOND_SLEEP_CALL_ID: &str = "sleep-call-2";
    const SLEEP_DURATION_MS: u64 = 3_600_000;
    const INITIAL_PROMPT: &str = "sleep for a while";
    const STEER_PROMPT: &str = "stop sleeping and continue";
    let sleep_arguments = json!({ "duration_ms": SLEEP_DURATION_MS }).to_string();

    let (release_sleep, sleep_gate) = oneshot::channel();
    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        gated_chunk(
            sleep_gate,
            vec![
                ev_function_call_with_namespace(
                    FIRST_SLEEP_CALL_ID,
                    "clock",
                    "sleep",
                    &sleep_arguments,
                ),
                ev_completed("resp-1"),
            ],
        ),
    ];
    let second_chunks = vec![
        chunk(ev_response_created("resp-2")),
        chunk(ev_function_call_with_namespace(
            SECOND_SLEEP_CALL_ID,
            "clock",
            "sleep",
            &sleep_arguments,
        )),
        chunk(ev_completed("resp-2")),
    ];
    let (server, _completions) = start_streaming_sse_server(vec![
        first_chunks,
        second_chunks,
        response_completed_chunks("resp-3"),
    ])
    .await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config
                .features
                .enable(Feature::CurrentTimeReminder)
                .expect("test config should allow current-time reminders");
            config.current_time_reminder = Some(CurrentTimeReminderConfig {
                sleep_tool: true,
                ..CurrentTimeReminderConfig::default()
            });
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build Codex test session");
    let codex = test.codex.clone();

    submit_user_input(&codex, INITIAL_PROMPT).await;
    server.wait_for_request_count(/*count*/ 1).await;
    if matches!(input, WaitInput::PendingInjection) {
        codex
            .inject_if_running(vec![responses::user_message_item(STEER_PROMPT)])
            .await
            .expect("inject into active turn");
    }
    release_sleep.send(()).expect("release sleep tool call");
    wait_for_sleep_item_started(&codex, FIRST_SLEEP_CALL_ID, SLEEP_DURATION_MS).await;

    match input {
        WaitInput::UserSteer => steer_user_input(&codex, STEER_PROMPT).await,
        WaitInput::LiveInjection => codex
            .inject_if_running(vec![responses::user_message_item(STEER_PROMPT)])
            .await
            .expect("inject into active turn"),
        WaitInput::PendingInjection => {}
    }
    wait_for_sleep_item_completed(&codex, FIRST_SLEEP_CALL_ID, SLEEP_DURATION_MS).await;
    wait_for_sleep_item_started(&codex, SECOND_SLEEP_CALL_ID, SLEEP_DURATION_MS).await;

    // The list-voices barrier can consume the sleep completion that we need to observe next.
    enqueue_queue_only_agent_mail(&codex, "new mailbox input").await;
    wait_for_sleep_item_completed(&codex, SECOND_SLEEP_CALL_ID, SLEEP_DURATION_MS).await;
    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 3);
    let second: Value = from_slice(&requests[1]).expect("parse second request");
    let relevant_user_input = message_input_texts(&second, "user")
        .into_iter()
        .filter(|text| text == INITIAL_PROMPT || text == STEER_PROMPT)
        .collect::<Vec<_>>();
    assert_eq!(
        relevant_user_input,
        vec![INITIAL_PROMPT.to_string(), STEER_PROMPT.to_string()]
    );
    assert_interrupted_sleep_output(function_call_output_text(&second, FIRST_SLEEP_CALL_ID));

    let third: Value = from_slice(&requests[2]).expect("parse third request");
    assert_interrupted_sleep_output(function_call_output_text(&third, SECOND_SLEEP_CALL_ID));

    codex.submit(Op::Shutdown).await.expect("shutdown session");
    wait_for_event(&codex, |event| matches!(event, EventMsg::ShutdownComplete)).await;

    let rollout_path = codex.rollout_path().expect("rollout path");
    let rollout = tokio::fs::read_to_string(rollout_path)
        .await
        .expect("read rollout");
    let persisted_sleep_items = rollout
        .lines()
        .filter_map(|line| codex_rollout::parse_rollout_line(line).ok())
        .filter_map(|line| match line.item {
            RolloutItem::EventMsg(EventMsg::ItemCompleted(event)) => match event.item {
                TurnItem::Extension(ExtensionItem::Sleep(item)) => Some(item),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        persisted_sleep_items,
        vec![
            SleepItem {
                id: FIRST_SLEEP_CALL_ID.to_string(),
                duration_ms: SLEEP_DURATION_MS,
            },
            SleepItem {
                id: SECOND_SLEEP_CALL_ID.to_string(),
                duration_ms: SLEEP_DURATION_MS,
            },
        ]
    );

    server.shutdown().await;
}

fn assert_two_responses_input_snapshot(snapshot_name: &str, requests: &[Vec<u8>]) {
    assert_eq!(requests.len(), 2);
    let options = ContextSnapshotOptions::default().rewrite_known_segments();
    let first: Value = from_slice(&requests[0]).expect("parse first request");
    let second: Value = from_slice(&requests[1]).expect("parse second request");
    let snapshot = context_snapshot::format_context_snapshot(
        "/responses POST bodies with pending input",
        &[
            SnapshotEntry::body(&first).labeled("First request"),
            SnapshotEntry::body(&second).labeled("Second request"),
        ],
        &options,
    );
    insta::assert_snapshot!(snapshot_name, snapshot);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "TODO(aibrahim): flaky"]
async fn injected_user_input_triggers_follow_up_request_with_deltas() {
    let (gate_completed_tx, gate_completed_rx) = oneshot::channel();

    let first_chunks = vec![
        StreamingSseChunk {
            gate: None,
            body: sse_event(ev_response_created("resp-1")),
        },
        StreamingSseChunk {
            gate: None,
            body: sse_event(ev_message_item_added("msg-1", "")),
        },
        StreamingSseChunk {
            gate: None,
            body: sse_event(ev_output_text_delta("first ")),
        },
        StreamingSseChunk {
            gate: None,
            body: sse_event(ev_output_text_delta("turn")),
        },
        StreamingSseChunk {
            gate: None,
            body: sse_event(ev_message_item_done("msg-1", "first turn")),
        },
        StreamingSseChunk {
            gate: Some(gate_completed_rx),
            body: sse_event(ev_completed("resp-1")),
        },
    ];

    let second_chunks = vec![
        StreamingSseChunk {
            gate: None,
            body: sse_event(ev_response_created("resp-2")),
        },
        StreamingSseChunk {
            gate: None,
            body: sse_event(ev_completed("resp-2")),
        },
    ];

    let (server, _completions) =
        start_streaming_sse_server(vec![first_chunks, second_chunks]).await;

    let codex = test_codex()
        .with_model("gpt-5.4")
        .build_with_streaming_server(&server)
        .await
        .unwrap()
        .codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "first prompt".into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();

    wait_for_event(&codex, |event| {
        matches!(event, EventMsg::AgentMessageContentDelta(_))
    })
    .await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "second prompt".into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();

    let _ = gate_completed_tx.send(());

    wait_for_event(&codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 2);

    let first_body: Value = serde_json::from_slice(&requests[0]).expect("parse first request");
    let second_body: Value = serde_json::from_slice(&requests[1]).expect("parse second request");

    let first_texts = message_input_texts(&first_body, "user");
    assert!(first_texts.iter().any(|text| text == "first prompt"));
    assert!(!first_texts.iter().any(|text| text == "second prompt"));

    let second_texts = message_input_texts(&second_body, "user");
    assert!(second_texts.iter().any(|text| text == "first prompt"));
    assert!(second_texts.iter().any(|text| text == "second prompt"));

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_inter_agent_mail_triggers_follow_up_after_reasoning_item() {
    let (gate_reasoning_done_tx, gate_reasoning_done_rx) = oneshot::channel();

    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_reasoning_item_added("reason-1", &["thinking"])),
        gated_chunk(
            gate_reasoning_done_rx,
            vec![
                ev_reasoning_item("reason-1", &["thinking"], &[]),
                ev_function_call(
                    "call-stale",
                    "shell",
                    r#"{"command":"echo stale tool call"}"#,
                ),
                ev_message_item_added("msg-stale", ""),
                ev_output_text_delta("stale final"),
                ev_message_item_done("msg-stale", "stale final"),
                ev_completed("resp-1"),
            ],
        ),
    ];

    let (server, _completions) =
        start_streaming_sse_server(vec![first_chunks, response_completed_chunks("resp-2")]).await;

    let codex = build_codex(&server).await;

    submit_user_input(&codex, "first prompt").await;

    wait_for_reasoning_item_started(&codex).await;

    submit_queue_only_agent_mail(&codex, "queued child update").await;

    let _ = gate_reasoning_done_tx.send(());

    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    assert_two_responses_input_snapshot("pending_input_queued_mail_after_reasoning", &requests);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_inter_agent_mail_triggers_follow_up_after_commentary_message_item() {
    let (gate_message_done_tx, gate_message_done_rx) = oneshot::channel();

    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_message_item_added("msg-1", "")),
        gated_chunk(
            gate_message_done_rx,
            vec![
                ev_output_text_delta("first answer"),
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "message",
                        "role": "assistant",
                        "id": "msg-1",
                        "content": [{"type": "output_text", "text": "first answer"}],
                        "phase": "commentary",
                    }
                }),
                ev_function_call(
                    "call-stale",
                    "shell",
                    r#"{"command":"echo stale tool call"}"#,
                ),
                ev_message_item_added("msg-stale", ""),
                ev_output_text_delta("stale final"),
                ev_message_item_done("msg-stale", "stale final"),
                ev_completed("resp-1"),
            ],
        ),
    ];

    let (server, _completions) =
        start_streaming_sse_server(vec![first_chunks, response_completed_chunks("resp-2")]).await;

    let codex = build_codex(&server).await;

    submit_user_input(&codex, "first prompt").await;

    wait_for_event(&codex, |event| {
        matches!(
            event,
            EventMsg::ItemStarted(item_started)
                if matches!(&item_started.item, TurnItem::AgentMessage(_))
        )
    })
    .await;

    submit_queue_only_agent_mail(&codex, "queued child update").await;

    let _ = gate_message_done_tx.send(());

    wait_for_agent_message(&codex, "first answer").await;

    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    assert_two_responses_input_snapshot("pending_input_queued_mail_after_commentary", &requests);

    server.shutdown().await;
}

// Merge-safety anchor: a non-Lite commentary cutoff needs mail after rollover unless a tool independently requires the next request.
#[test_case(false; "mail_only")]
#[test_case(true; "independent_tool")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn commentary_cutoff_preserves_mail_order_across_compaction(
    tool: bool,
) -> anyhow::Result<()> {
    const OPENING: &str = "reserved before the first prompt";
    const LATER: &str = "arrived during commentary";
    const COMPACT: &str = "Summarize the completed commentary.";
    // 120,000 bytes of commentary alone exceed the 20,000-token threshold. The cutoff has no usage event.
    let text = "commentary. ".repeat(10_000);
    let mut commentary = ev_message_item_done("progress", &text);
    commentary["item"]["phase"] = json!("commentary");
    let (release, gate) = oneshot::channel();
    let (hold_open, unfinished) = oneshot::channel();
    let mut first = vec![chunk(ev_response_created("first"))];
    if tool {
        first.push(chunk(ev_function_call(
            "plan-call",
            "update_plan",
            r#"{"plan":[{"step":"Read the updates","status":"in_progress"}]}"#,
        )));
    }
    first.extend([
        chunk(ev_message_item_added("progress", "")),
        gated_chunk(gate, vec![ev_output_text_delta(&text), commentary]),
        gated_chunk(unfinished, Vec::new()),
    ]);
    let mut exchanges = vec![
        first,
        pre_compact_handoff_chunks(),
        vec![
            chunk(ev_message_item_done("summary", "Commentary summarized.")),
            chunk(ev_completed("compact")),
        ],
    ];
    if tool {
        exchanges.push(vec![
            chunk(ev_response_created("tool-continuation")),
            chunk(ev_reasoning_item("reading", &["Checking progress"], &[])),
            chunk(ev_completed("tool-continuation")),
        ]);
    }
    exchanges.push(vec![
        chunk(ev_response_created("delivery")),
        chunk(ev_message_item_done("answer", "Received both updates.")),
        chunk(ev_completed("delivery")),
    ]);
    let (server, _completions) = start_streaming_sse_server(exchanges).await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model| {
            model.use_responses_lite = false;
            model.tool_mode = Some(ToolMode::Direct);
        })
        .with_config(|config| {
            config.update_plan_enabled = true;
            config.model_provider.name = "Local compaction test".into();
            config.model_provider.supports_websockets = false;
            config.model_auto_compact_token_limit = Some(20_000);
            config.model_auto_compact_token_limit_scope = AutoCompactTokenLimitScope::Total;
            config.model_post_turn_compact_threshold_percent = 0;
            config.compact_prompt = Some(COMPACT.into());
            config.token_budget = None;
            for feature in [
                Feature::AsyncCompaction,
                Feature::TokenBudget,
                Feature::WakeOnAgentMessages,
                Feature::DeferMailboxPreemption,
            ] {
                config.features.disable(feature).unwrap();
            }
        })
        .build_with_streaming_server(&server)
        .await?;
    let thread = &test.codex;
    enqueue_queue_only_agent_mail(thread, OPENING).await;
    thread
        .update_thread_settings(ThreadSettingsOverrides::default())
        .await?;
    submit_user_input(thread, "first prompt").await;
    wait_for_event(thread, |event| {
        matches!(event, EventMsg::ItemStarted(started) if matches!(&started.item, TurnItem::AgentMessage(_)))
    })
    .await;
    enqueue_queue_only_agent_mail(thread, LATER).await;
    thread
        .update_thread_settings(ThreadSettingsOverrides::default())
        .await?;
    release.send(()).expect("finish commentary");
    wait_for_successful_turn(thread).await;
    drop(hold_open);
    let requests = server.requests().await;
    let bodies = requests
        .iter()
        .map(|bytes| from_slice::<Value>(bytes))
        .collect::<Result<Vec<_>, _>>()?;
    let [opening, handoff, compact, continuation @ ..] = bodies.as_slice() else {
        panic!("missing opener, handoff or compact request")
    };
    let metadata: Value = serde_json::from_str(
        handoff["client_metadata"]["x-codex-turn-metadata"]
            .as_str()
            .expect("handoff metadata"),
    )?;
    assert_eq!(metadata["request_kind"], "pre_compact_handoff");
    assert!(
        message_input_texts(opening, "user")
            .iter()
            .any(|text| text == "first prompt")
    );
    assert!(
        message_input_texts(compact, "user")
            .iter()
            .any(|text| text == COMPACT)
    );
    for request in [handoff, compact] {
        assert!(request["input"].to_string().contains(&text));
        assert_eq!(
            function_call_output_text(request, "plan-call"),
            tool.then_some("Plan updated")
        );
    }
    assert_eq!(continuation.len(), 1 + usize::from(tool));
    assert!(
        continuation[0]["input"]
            .to_string()
            .contains("Commentary summarized.")
    );
    let (delivery, earlier) = bodies.split_last().expect("mail delivery");
    for request in earlier {
        let input = request["input"].to_string();
        assert!(!input.contains(OPENING));
        assert!(!input.contains(LATER));
    }
    let mail = delivery["input"]
        .as_array()
        .expect("delivery input")
        .iter()
        .filter(|item| item["type"] == "agent_message")
        .collect::<Vec<_>>();
    assert_eq!(mail.len(), 2);
    for (item, text) in mail.iter().zip([OPENING, LATER]) {
        assert_eq!(item["author"], "/root/worker");
        assert_eq!(
            item["content"],
            json!([{"type": "input_text", "text": text}])
        );
    }
    server.shutdown().await;
    Ok(())
}

#[test_case("first answer"; "visible_final")]
#[test_case(""; "empty_final")]
#[test_case(" \n\t"; "whitespace_final")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_inter_agent_mail_does_not_restart_after_final_answer(final_answer: &str) {
    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_message_item_added("msg-1", "")),
        chunk(ev_output_text_delta(final_answer)),
        chunk(json!({
            "type": "response.output_item.done",
            "item": {
                "type": "message",
                "role": "assistant",
                "id": "msg-1",
                "content": [{"type": "output_text", "text": final_answer}],
                "phase": "final_answer",
            }
        })),
        chunk(ev_completed("resp-1")),
    ];

    let (server, _completions) = start_streaming_sse_server(vec![
        first_chunks,
        response_completed_chunks("unexpected-resp-2"),
    ])
    .await;
    let codex = build_codex(&server).await;

    submit_queue_only_agent_mail(&codex, "queued child update").await;
    submit_user_input(&codex, "first prompt").await;
    wait_for_turn_complete(&codex).await;

    let mut requests = server.requests().await;
    assert_eq!(requests.len(), 1);
    let request: Value = from_slice(&requests[0]).expect("parse request");
    assert!(
        request["input"]
            .as_array()
            .expect("request input")
            .iter()
            .all(|item| item.get("type").and_then(Value::as_str) != Some("agent_message"))
    );

    submit_user_input(&codex, "second prompt").await;
    wait_for_turn_complete(&codex).await;

    requests = server.requests().await;
    assert_eq!(requests.len(), 2);
    let request: Value = from_slice(&requests[1]).expect("parse request");
    let input = request["input"].as_array().expect("request input");
    let agent_message = input
        .iter()
        .find(|item| item.get("type").and_then(Value::as_str) == Some("agent_message"))
        .expect("queued child update should be included in the next turn");
    assert_eq!(
        agent_message["content"],
        json!([{"type": "input_text", "text": "queued child update"}])
    );
    let user_input = message_input_texts(&request, "user")
        .into_iter()
        .filter(|text| text == "second prompt")
        .collect::<Vec<_>>();
    assert_eq!(user_input, vec!["second prompt"]);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_inter_agent_mail_after_final_does_not_preempt_trailing_reasoning() {
    let (release, gate) = oneshot::channel();
    let mut answer = responses::ev_assistant_message("final", "The answer is ready.");
    answer["item"]["phase"] = json!("final_answer");
    let (server, _completions) = start_streaming_sse_server(vec![
        vec![
            chunk(ev_response_created("first")),
            chunk(answer),
            chunk(ev_reasoning_item_added("after-final", &["Done"])),
            gated_chunk(
                gate,
                vec![
                    ev_reasoning_item("after-final", &["Done"], &[]),
                    ev_completed("first"),
                ],
            ),
        ],
        response_completed_chunks("unexpected-follow-up"),
    ])
    .await;
    let codex = build_codex(&server).await;
    submit_user_input(&codex, "first prompt").await;
    wait_for_reasoning_item_started(&codex).await;
    // Native mail must arrive after the final, not transfer into turn-local input at startup.
    submit_queue_only_agent_mail(&codex, "late child update").await;
    release.send(()).expect("release trailing reasoning");
    wait_for_successful_turn(&codex).await;
    assert_eq!(server.requests().await.len(), 1);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn injected_response_item_reopens_turn_after_final_answer() {
    const INITIAL_PROMPT: &str = "first prompt";
    const INJECTED_CONTEXT: &str = "late injected context";
    const EXTERNAL_CONTEXT: &str = "external injected context";
    let (gate_completed_tx, gate_completed_rx) = oneshot::channel();

    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_message_item_added("msg-1", "")),
        chunk(ev_output_text_delta("first answer")),
        chunk(json!({
            "type": "response.output_item.done",
            "item": {
                "type": "message",
                "role": "assistant",
                "id": "msg-1",
                "content": [{"type": "output_text", "text": "first answer"}],
                "phase": "final_answer",
            }
        })),
        // Keep the response open past an observable event so the answer boundary is established
        // before the late context is injected.
        chunk(ev_reasoning_item_added("reason-after-final", &["done"])),
        gated_chunk(
            gate_completed_rx,
            vec![
                ev_reasoning_item("reason-after-final", &["done"], &[]),
                ev_completed("resp-1"),
            ],
        ),
    ];
    let (server, _completions) =
        start_streaming_sse_server(vec![first_chunks, response_completed_chunks("resp-2")]).await;
    let codex = build_codex(&server).await;

    submit_user_input(&codex, INITIAL_PROMPT).await;
    wait_for_reasoning_item_started(&codex).await;

    let rejected = vec![
        responses::user_message_item("rejected injection prefix"),
        serde_json::from_value(json!({
            "type": "message", "role": "user",
            "content": [{"type": "input_audio", "file_id": "file_live_injection"}],
        }))
        .expect("raw audio message"),
    ];
    assert_eq!(
        codex.inject_if_running(rejected.clone()).await,
        Err(rejected)
    );
    assert!(
        codex
            .inject_if_running(vec![responses::user_message_item(INJECTED_CONTEXT)])
            .await
            .is_ok()
    );
    codex
        .inject_response_items(vec![responses::user_message_item(EXTERNAL_CONTEXT)])
        .await
        .expect("external context should be injected");
    let _ = gate_completed_tx.send(());

    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 2);
    let first: Value = from_slice(&requests[0]).expect("parse first request");
    let first_turn_id = first["client_metadata"]["turn_id"]
        .as_str()
        .expect("first request should include its turn ID");
    responses::assert_root_turn(&first, Some(first_turn_id))
        .expect("initial root should be trusted");
    let second: Value = from_slice(&requests[1]).expect("parse second request");
    responses::assert_root_turn(&second, Some(first_turn_id))
        .expect("external injection should preserve the active turn root");
    assert!(
        !message_input_texts(&second, "user")
            .iter()
            .any(|text| text == "rejected injection prefix")
    );
    let relevant_user_input = message_input_texts(&second, "user")
        .into_iter()
        .filter(|text| {
            text == INITIAL_PROMPT || text == INJECTED_CONTEXT || text == EXTERNAL_CONTEXT
        })
        .collect::<Vec<_>>();
    assert_eq!(
        relevant_user_input,
        vec![INITIAL_PROMPT, INJECTED_CONTEXT, EXTERNAL_CONTEXT]
    );

    server.shutdown().await;
}

fn refusal_at_response_boundary(hold_post_request: bool) -> TestCodexBuilder {
    test_codex()
        .with_pre_build_hook(move |home| {
            let script = home.join("boundary.py");
            std::fs::write(
                &script,
                r#"import json, sys, time
from pathlib import Path
home = Path(__file__).parent
event = json.load(sys.stdin)
kind = event["hook_event_name"]
if kind == "UserPromptSubmit" and event["prompt"].startswith("refused document: "):
    print(json.dumps({"decision": "block", "reason": "blocked by test"}))
elif kind == "PostModelRequest" and not (home / "release").exists():
    assert event["status"] == "completed"
    (home / "completed").touch()
    while not (home / "release").exists():
        time.sleep(0.01)
elif kind == "Stop":
    with (home / "stops").open("a") as log:
        print(json.dumps(event.get("last_assistant_message")), file=log)
"#,
            )
            .expect("write boundary hook");
            let handler = json!([{"hooks": [{
                "type": "command", "command": format!("python3 \"{}\"", script.display()), "async": false
            }]}]);
            let mut hooks = json!({"UserPromptSubmit": handler, "Stop": handler});
            if hold_post_request {
                hooks["PostModelRequest"] = handler;
            }
            std::fs::write(home.join("hooks.json"), json!({"hooks": hooks}).to_string())
                .expect("install boundary hook");
        })
        .with_config(core_test_support::hooks::trust_discovered_hooks)
}

async fn route_blocked_document(test: &TestCodex) -> anyhow::Result<UserMessageRouting<'_>> {
    let path = test.cwd_path().join("notes.txt");
    std::fs::write(&path, "notes")?;
    let request = TurnInputRequest::new(TurnInput::UserInput {
        client_id: Some("refused-document".into()),
        content: vec![UserInput::Text {
            text: format!("refused document: {}", path.display()),
            text_elements: Vec::new(),
        }],
    });
    let mode = TurnInputMode::Steer {
        expected_turn_id: test.codex.installed_turn_id().await.expect("active turn"),
    };
    Ok(tokio::time::timeout(
        Duration::from_secs(10),
        test.codex.submit_user_input_for_recording(
            request,
            mode,
            Some(UserMessageAttachment::LocalDocument(path)),
        ),
    )
    .await?
    .expect("document must be eligible before the hook"))
}

async fn assert_hook_refusal(routed: UserMessageRouting<'_>) -> anyhow::Result<()> {
    let UserMessageRouting::Pending(receipt) = routed else {
        panic!("document did not reach the active turn");
    };
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(10), receipt).await?,
        Err(UserMessageAdmissionError::RejectedByHook)
    ));
    Ok(())
}

async fn assert_boundary_stop(test: &TestCodex, answer: Option<&str>) -> anyhow::Result<String> {
    let EventMsg::TurnComplete(completed) = wait_for_event(&test.codex, |event| {
        if let EventMsg::UserMessage(message) = event {
            assert!(!message.message.contains("refused document:"));
        }
        assert!(
            !matches!(event, EventMsg::ExecCommandBegin(begin) if begin.call_id == "stale-call")
        );
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await
    else {
        unreachable!();
    };
    assert!(completed.error.is_none());
    assert_eq!(completed.last_agent_message.as_deref(), answer);
    assert_eq!(
        std::fs::read_to_string(test.codex_home_path().join("stops"))?,
        format!("{}\n", json!(answer))
    );
    Ok(completed.turn_id)
}

#[derive(Debug, Default)]
struct BufferedFinal {
    handling_answer: Notify,
    completed: Arc<Notify>,
    release: Notify,
}

impl codex_extension_api::TurnItemContributor for BufferedFinal {
    fn contribute<'a>(
        &'a self,
        _thread_store: &'a codex_extension_api::ExtensionData,
        _turn_store: &'a codex_extension_api::ExtensionData,
        item: &'a mut TurnItem,
    ) -> codex_extension_api::ExtensionFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if item.id() == "buffered-answer" {
                self.handling_answer.notify_one();
                self.release.notified().await;
            }
            Ok(())
        })
    }
}

struct ObserveCompletion(Arc<Notify>);

impl codex_extension_api::ModelRequestContributor for BufferedFinal {
    fn request(
        &self,
        _input: codex_extension_api::ModelRequestInput<'_>,
    ) -> Option<Box<dyn codex_extension_api::ModelResponseInterceptor>> {
        Some(Box::new(ObserveCompletion(self.completed.clone())))
    }
}

impl codex_extension_api::ModelResponseInterceptor for ObserveCompletion {
    fn intercept(
        self: Box<Self>,
        stream: codex_extension_api::ModelResponseStream,
    ) -> codex_extension_api::ModelResponseStream {
        Box::pin(stream.inspect(move |event| {
            if let Ok(codex_extension_api::ResponseEvent::Completed { response_id, .. }) = event
                && response_id == "original"
            {
                self.0.notify_one();
            }
        }))
    }
}

#[derive(Clone, Copy)]
enum CallTail {
    None,
    Announcement,
    Delta,
    Done,
}

impl CallTail {
    fn append(self, events: &mut Vec<Value>) {
        if matches!(self, Self::None) {
            return;
        }
        events.push(json!({"type": "response.output_item.added", "item": {
            "type": "function_call", "id": "stale-item", "call_id": "stale-call",
            "name": "exec_command", "arguments": ""
        }}));
        match self {
            Self::Delta => events.push(json!({
                "type": "response.function_call_arguments.delta", "item_id": "stale-item", "delta": "{"
            })),
            Self::Done => events.push(ev_function_call("stale-call", "exec_command", r#"{"cmd":"echo stale"}"#)),
            Self::None | Self::Announcement => {}
        }
    }

    fn discarded_work(self) -> bool {
        matches!(self, Self::Delta | Self::Done)
    }
}

// Merge-safety anchor: a non-Lite stop request cannot undo a completion already observed by the mapper.
#[tokio::test(flavor = "current_thread")]
async fn blocked_steer_with_buffered_sse_final_preserves_stop() -> anyhow::Result<()> {
    buffered_sse_final(CallTail::None).await
}

#[test_case(CallTail::Announcement; "announcement_only")]
#[test_case(CallTail::Delta; "matching_argument")]
#[test_case(CallTail::Done; "matching_done")]
#[tokio::test(flavor = "current_thread")]
async fn blocked_steer_with_buffered_call(tail: CallTail) -> anyhow::Result<()> {
    buffered_sse_final(tail).await
}

async fn buffered_sse_final(tail: CallTail) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let mut answer = ev_message_item_done("buffered-answer", "original answer");
    answer["item"]["phase"] = json!("final_answer");
    let mut original = vec![ev_response_created("original"), answer];
    tail.append(&mut original);
    original.push(ev_completed("original"));
    let mut bodies = vec![responses::sse(original)];
    if tail.discarded_work() {
        bodies.push(responses::sse(vec![
            ev_response_created("next"),
            ev_message_item_done("recovery", "recovered"),
            ev_completed("next"),
        ]));
    }
    responses::mount_sse_sequence(&server, bodies).await;
    let gate = Arc::new(BufferedFinal::default());
    let mut extensions =
        codex_extension_api::ExtensionRegistryBuilder::<codex_core::config::Config>::new();
    extensions.turn_item_contributor(gate.clone());
    extensions.model_request_contributor(gate.clone());
    let test = refusal_at_response_boundary(/*hold_post_request*/ false)
        .with_extensions(Arc::new(extensions.build()))
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model| model.use_responses_lite = false)
        .build(&server)
        .await?;
    submit_user_input(&test.codex, "first prompt").await;
    // The mapper polls the interceptor itself. Hold the sampler inside the done item until that poll returns Completed.
    tokio::time::timeout(Duration::from_secs(10), async {
        gate.handling_answer.notified().await;
        gate.completed.notified().await;
    })
    .await?;
    let routed = route_blocked_document(&test).await?;
    gate.release.notify_one();
    assert_hook_refusal(routed).await?;
    assert_boundary_stop(
        &test,
        Some(if tail.discarded_work() {
            "recovered"
        } else {
            "original answer"
        }),
    )
    .await?;
    test.codex.shutdown_and_wait().await?;
    let requests = responses::received_responses_requests(&server).await;
    assert_eq!(requests.len(), 1 + usize::from(tail.discarded_work()));
    for request in requests {
        let body = request.body_json().to_string();
        assert!(!body.contains("stale-call"));
        assert!(!body.contains("refused document:"));
    }
    Ok(())
}

// Merge-safety anchor: a blocked prompt cannot supersede an admitted Lite final or release deferred mail, even on close without completion.
#[test_case("original answer", false; "visible_final")]
#[test_case("", false; "empty_final")]
#[test_case("original answer", true; "close_visible_final")]
#[test_case("", true; "close_empty_final")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_steer_during_lite_final_preserves_stop(
    answer: &str,
    close: bool,
) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let mut added = ev_message_item_added("final", "");
    added["item"]["phase"] = json!("final_answer");
    let mut done = ev_message_item_done("final", answer);
    done["item"]["phase"] = json!("final_answer");
    let mut drain = vec![json!({"type": "response.interrupt.accepted", "response_id": "original"})];
    if !close {
        drain.push(ev_completed_with_tokens(
            "original", /*total_tokens*/ 42,
        ));
    }
    let last_event = drain.last().expect("interrupt acknowledgement").clone();
    let server = responses::start_websocket_server(vec![vec![
        vec![ev_response_created("warm"), ev_completed("warm")],
        vec![
            ev_response_created("original"),
            added,
            ev_output_text_delta(answer),
            done.clone(),
        ],
        drain,
    ]])
    .await;
    let mut item_gate = server.observe_response_event(&done);
    let release_drain = server.gate_response_event(&last_event);
    let test = refusal_at_response_boundary(/*hold_post_request*/ false)
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model| model.use_responses_lite = true)
        .with_config(|config| {
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable Lite interrupts");
        })
        .build_with_websocket_server(&server)
        .await?;
    submit_user_input(&test.codex, "first prompt").await;
    wait_for_event(
        &test.codex,
        |event| matches!(event, EventMsg::ItemStarted(started) if started.item.id() == "final"),
    )
    .await;
    item_gate.wait_until_reached().await?;
    let routed = route_blocked_document(&test).await?;
    tokio::time::timeout(Duration::from_secs(10), item_gate.probe()).await??;
    assert!(item_gate.release().await?.is_empty());
    let interrupt = tokio::time::timeout(Duration::from_secs(10), server.wait_for_request(0, 2))
        .await?
        .body_json();
    assert_eq!(
        interrupt,
        json!({"type": "response.interrupt", "response_id": "original", "mode": "discard_partial_items"})
    );
    submit_queue_only_agent_mail(&test.codex, "deferred update").await;
    release_drain.send(()).expect("finish the Lite drain");
    assert_hook_refusal(routed).await?;
    if !close {
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::TokenCount(count)
                if count.info.as_ref().is_some_and(|info| info.last_token_usage.total_tokens == 42))
        })
        .await;
    }
    let turn_id = assert_boundary_stop(&test, (!answer.is_empty()).then_some(answer)).await?;
    assert_eq!(
        test.codex
            .wait_for_input_activity(&turn_id, Duration::from_secs(10))
            .await,
        InputWaitOutcome::MailboxActivity
    );
    let frames = server.single_connection();
    assert_eq!(frames.len(), 3, "only warmup, generation and interrupt");
    assert_eq!(frames[0].body_json()["generate"], false);
    let generation = frames[1].body_json();
    assert_eq!(generation["type"], "response.create");
    assert!(!generation.to_string().contains("refused document:"));
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

#[test_case(false; "mail_only")]
#[test_case(true; "mail_and_blocked_document")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_completion_delivers_eligible_mail(block_document: bool) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let responses = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse(vec![
                ev_response_created("first"),
                ev_reasoning_item("thinking", &["Reading the request"], &[]),
                ev_completed("first"),
            ]),
            responses::sse(vec![
                ev_response_created("second"),
                ev_message_item_done("answer", "received the update"),
                ev_completed("second"),
            ]),
        ],
    )
    .await;
    let test = refusal_at_response_boundary(/*hold_post_request*/ true)
        .build(&server)
        .await?;
    submit_user_input(&test.codex, "first prompt").await;
    let home = test.codex_home_path();
    core_test_support::fs_wait::wait_for_path_exists(
        home.join("completed"),
        Duration::from_secs(10),
    )
    .await?;
    submit_queue_only_agent_mail(&test.codex, "eligible update").await;
    let routed = if block_document {
        Some(route_blocked_document(&test).await?)
    } else {
        None
    };
    std::fs::write(home.join("release"), "")?;
    if let Some(routed) = routed {
        assert_hook_refusal(routed).await?;
    }
    assert_boundary_stop(&test, Some("received the update")).await?;
    let requests = responses.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].inputs_of_type("agent_message").is_empty());
    let mail = requests[1].inputs_of_type("agent_message");
    assert_eq!(mail.len(), 1);
    assert_eq!(
        mail[0]["content"],
        json!([{"type": "input_text", "text": "eligible update"}])
    );
    assert!(!requests[1].body_contains_text("refused document:"));
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

// Merge-safety anchor: Lite may drain only after the admitted item finishes, and cannot continue from an excluded provider tail.
#[test_case(false, Some("response.interrupt.accepted"); "accepted_with_late_tool")]
#[test_case(true, Some("response.interrupt.accepted"); "accepted_with_discarded_partial")]
#[test_case(false, Some("response.interrupt.failed"); "rejected_interrupt")]
#[test_case(false, None; "missing_acknowledgement")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_drains_lite_after_started_item(
    discard_partial: bool,
    acknowledgement: Option<&str>,
) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));

    let reasoning = ev_reasoning_item("reason-1", &["thinking"], &[]);
    let mut interrupted = ev_completed_with_tokens("resp-interrupted", /*total_tokens*/ 42);
    if acknowledgement == Some("response.interrupt.accepted") {
        interrupted["type"] = json!("response.incomplete");
        interrupted["response"]["status"] = json!("incomplete");
        interrupted["response"]["incomplete_details"] = json!({"reason": "interrupted"});
    }
    let follow_up_events = vec![
        ev_response_created("resp-follow-up"),
        ev_completed("resp-follow-up"),
    ];
    let server = responses::start_websocket_server(vec![
        vec![
            vec![ev_response_created("warm-1"), ev_completed("warm-1")],
            vec![
                ev_response_created("resp-interrupted"),
                ev_reasoning_item_added("reason-1", &["thinking"]),
                reasoning.clone(),
            ],
            [
                acknowledgement.map(|kind| {
                    json!({
                        "type": kind, "response_id": "resp-interrupted", "sequence_number": 3,
                    })
                }),
                Some(if discard_partial {
                    json!({
                        "type": "response.output_item.interrupted",
                        "response_id": "resp-interrupted",
                        "item_id": "stale-item",
                        "output_index": 1,
                        "sequence_number": 4,
                    })
                } else {
                    ev_function_call("stale-call", "exec_command", r#"{"cmd":"echo stale"}"#)
                }),
                Some(interrupted),
            ]
            .into_iter()
            .flatten()
            .collect(),
            follow_up_events.clone(),
        ],
        vec![follow_up_events],
    ])
    .await;
    let mut gate = server.observe_response_event(&reasoning);
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model_info| {
            model_info.use_responses_lite = true;
        })
        .with_config(|config| {
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable InstantInterrupt feature");
        })
        .build_with_websocket_server(&server)
        .await?;
    let codex = &test.codex;

    submit_user_input(codex, "first prompt").await;
    wait_for_reasoning_item_started(codex).await;
    let initial_request = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 1)
        .await
        .body_json();
    assert_eq!(initial_request["previous_response_id"], "warm-1");

    gate.wait_until_reached().await?;
    steer_user_input(codex, "second prompt").await;
    tokio::time::timeout(Duration::from_secs(10), gate.probe()).await??;
    let observed = gate.release().await?;
    assert!(
        observed.is_empty(),
        "inbound frames observed while reasoning was held: {observed:?}"
    );
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(codex, |event| {
            matches!(event, EventMsg::ItemCompleted(completed)
            if matches!(&completed.item, TurnItem::Reasoning(item) if item.id == "reason-1"))
        }),
    )
    .await?;
    let interrupt = tokio::time::timeout(Duration::from_secs(10), server.wait_for_request(0, 2))
        .await?
        .body_json();
    assert_eq!(
        interrupt,
        json!({"type": "response.interrupt", "response_id": "resp-interrupted", "mode": "discard_partial_items"}),
    );
    let follow_up = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            request = server.wait_for_request(0, 3) => request.body_json(),
            request = server.wait_for_request(1, 0) => request.body_json(),
        }
    })
    .await?;
    if !discard_partial {
        assert_ne!(
            follow_up["previous_response_id"], "resp-interrupted",
            "a completed excluded provider tail cannot be reused"
        );
    }
    let prompts = message_input_texts(&follow_up, "user")
        .into_iter()
        .filter(|text| text == "first prompt" || text == "second prompt")
        .collect::<Vec<_>>();
    if follow_up["previous_response_id"] == "resp-interrupted" {
        assert_eq!(prompts, vec!["second prompt"]);
    } else {
        assert_eq!(prompts, vec!["first prompt", "second prompt"]);
        assert!(
            follow_up["input"]
                .as_array()
                .expect("input")
                .iter()
                .any(|item| item["type"] == "reasoning")
        );
    }
    assert!(!follow_up.to_string().contains("stale-call"));
    let mut saw_usage = false;
    tokio::time::timeout(Duration::from_secs(10), wait_for_event(codex, |event| {
        assert!(!matches!(event, EventMsg::RawResponseItem(raw)
            if matches!(&raw.item, ResponseItem::FunctionCall { call_id, .. } if call_id == "stale-call")));
        assert!(!matches!(event, EventMsg::ExecCommandBegin(begin) if begin.call_id == "stale-call"));
        if matches!(event, EventMsg::TokenCount(count)
            if count.info.as_ref().is_some_and(|info| info.last_token_usage.total_tokens == 42)) {
            saw_usage = true;
        }
        matches!(event, EventMsg::TurnComplete(completed) if completed.error.is_none())
    })).await?;
    assert!(saw_usage, "drain must retain genuine usage");
    codex.flush_rollout().await?;
    let history = codex.load_history(/*include_archived*/ false).await?;
    assert_eq!(history.items.iter().filter(|item| matches!(item,
        RolloutItem::ResponseItem(envelope) if matches!(&envelope.item,
            ResponseItem::Reasoning { id, .. } if id.as_ref().is_some_and(|id| id.as_str() == "reason-1")))).count(), 1);
    codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_preserves_lite_drain_started_by_heartbeat() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));

    let mut interrupted = ev_completed_with_tokens("first", /*total_tokens*/ 42);
    interrupted["type"] = json!("response.incomplete");
    interrupted["response"]["status"] = json!("incomplete");
    interrupted["response"]["incomplete_details"] = json!({"reason": "interrupted"});
    let stale = ev_function_call("stale-call", "exec_command", r#"{"cmd":"echo stale"}"#);
    let server = responses::start_websocket_server(vec![
        vec![
            vec![ev_response_created("warmup"), ev_completed("warmup")],
            vec![
                ev_response_created("first"),
                ev_reasoning_item_added("boundary", &[]),
                ev_reasoning_item("boundary", &["thinking"], &[]),
            ],
            vec![
                json!({"type": "response.interrupt.accepted", "response_id": "first"}),
                stale.clone(),
                interrupted,
            ],
        ],
        vec![vec![ev_response_created("next"), ev_completed("next")]],
    ])
    .await;
    let release = server.gate_response_event(&stale);
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model_info| {
            model_info.use_responses_lite = true;
        })
        .with_config(|config| {
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable InstantInterrupt feature");
        })
        .build_with_websocket_server(&server)
        .await?;
    let codex = &test.codex;
    submit_user_input(codex, "first prompt").await;
    wait_for_event(
        codex,
        |event| matches!(event, EventMsg::ItemCompleted(item) if item.item.id() == "boundary"),
    )
    .await;
    let submission = codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "scheduled check".to_owned(),
                text_elements: Vec::new(),
            }])
            .on_start(TurnStartOptions {
                turn_trigger: Some("automation_heartbeat_scheduled".to_owned()),
                ..Default::default()
            }),
        )
        .await?;
    assert!(matches!(submission, TurnInputSubmission::Steered { .. }));
    let interrupt = tokio::time::timeout(Duration::from_secs(10), server.wait_for_request(0, 2))
        .await?
        .body_json();
    assert_eq!(
        interrupt,
        json!({"type": "response.interrupt", "response_id": "first", "mode": "discard_partial_items"})
    );
    steer_user_input(codex, "human steer").await;
    // Neither input may be delivered while the provider still owes the interrupted completion.
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            wait_for_event(codex, |event| {
                assert!(
                    !matches!(event, EventMsg::Error(_) | EventMsg::StreamError(_)),
                    "{event:?}"
                );
                matches!(event, EventMsg::UserMessage(_) | EventMsg::TurnComplete(_))
            }),
        )
        .await
        .is_err(),
        "steering abandoned the heartbeat drain"
    );
    release
        .send(())
        .expect("release excluded tail and completion");
    let mut saw_usage = false;
    wait_for_event(codex, |event| {
        assert!(
            !matches!(event, EventMsg::ExecCommandBegin(begin) if begin.call_id == "stale-call")
        );
        if matches!(event, EventMsg::TokenCount(count)
            if count.info.as_ref().is_some_and(|info| info.last_token_usage.total_tokens == 42))
        {
            saw_usage = true;
        }
        matches!(event, EventMsg::TurnComplete(completed) if completed.error.is_none())
    })
    .await;
    assert!(saw_usage, "drain must retain genuine usage");
    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[0].len(), 3);
    assert_eq!(connections[1].len(), 1);
    let follow_up = connections[1][0].body_json();
    assert_eq!(follow_up["type"], "response.create");
    assert_eq!(follow_up["previous_response_id"], Value::Null);
    assert!(!follow_up.to_string().contains("stale-call"));
    let prompts = message_input_texts(&follow_up, "user")
        .into_iter()
        .filter(|text| text == "scheduled check" || text == "human steer")
        .collect::<Vec<_>>();
    assert_eq!(prompts, vec!["scheduled check", "human steer"]);
    codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

// Merge-safety anchor: full Responses WebSockets reset the unfinished response instead of sending a Lite-only interrupt or reusing its excluded tail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_resets_full_websocket_after_started_item() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));

    let reasoning = ev_reasoning_item("reason-1", &["thinking"], &[]);
    let server = responses::start_websocket_server(vec![
        vec![
            vec![ev_response_created("warm-1"), ev_completed("warm-1")],
            vec![
                ev_response_created("resp-old"),
                ev_reasoning_item_added("reason-1", &["thinking"]),
                reasoning.clone(),
                ev_function_call("stale-call", "exec_command", r#"{"cmd":"echo stale"}"#),
                ev_completed("resp-old"),
            ],
            vec![],
        ],
        vec![vec![
            ev_response_created("resp-follow-up"),
            ev_completed("resp-follow-up"),
        ]],
    ])
    .await;
    let mut gate = server.observe_response_event(&reasoning);
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model_info| {
            model_info.use_responses_lite = false
        })
        .with_config(|config| config.features.enable(Feature::InstantInterrupt).unwrap())
        .build_with_websocket_server(&server)
        .await?;
    let codex = &test.codex;
    submit_user_input(codex, "first prompt").await;
    wait_for_reasoning_item_started(codex).await;
    gate.wait_until_reached().await?;
    steer_user_input(codex, "second prompt").await;
    tokio::time::timeout(Duration::from_secs(10), gate.probe()).await??;
    let observed = gate.release().await?;
    assert!(
        observed.is_empty(),
        "inbound frames observed while reasoning was held: {observed:?}"
    );

    let follow_up = tokio::time::timeout(Duration::from_secs(10), server.wait_for_request(1, 0))
        .await?
        .body_json();
    assert_eq!(follow_up["previous_response_id"], Value::Null);
    assert_eq!(
        message_input_texts(&follow_up, "user")
            .into_iter()
            .filter(|text| text == "first prompt" || text == "second prompt")
            .collect::<Vec<_>>(),
        vec!["first prompt", "second prompt"]
    );
    assert!(
        follow_up["input"]
            .as_array()
            .expect("input")
            .iter()
            .any(|item| item["type"] == "reasoning")
    );
    assert!(!follow_up.to_string().contains("stale-call"));
    tokio::time::timeout(Duration::from_secs(10), wait_for_event(codex, |event| {
        assert!(!matches!(event, EventMsg::RawResponseItem(raw)
            if matches!(&raw.item, ResponseItem::FunctionCall { call_id, .. } if call_id == "stale-call")));
        assert!(!matches!(event, EventMsg::ExecCommandBegin(begin) if begin.call_id == "stale-call"));
        matches!(event, EventMsg::TurnComplete(completed) if completed.error.is_none())
    })).await?;
    assert!(
        server
            .wait_for_closed_connections(1, Duration::from_secs(5))
            .await
    );
    assert!(
        server.connections()[0]
            .iter()
            .all(|request| request.body_json()["type"] != "response.interrupt")
    );
    codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

#[test_case(false, false; "feature disabled")]
#[test_case(true, false; "interrupt during inference")]
#[test_case(true, true; "interrupt while steer waits for item")]
#[tokio::test]
async fn turn_interrupt_stops_websocket_inference(
    interrupt_on_cancel: bool,
    steer_first: bool,
) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));

    let completed = ev_completed("resp-interrupted");
    let server = responses::start_websocket_server(vec![
        vec![
            vec![ev_response_created("warm-1"), ev_completed("warm-1")],
            vec![
                ev_response_created("resp-interrupted"),
                ev_reasoning_item_added("reason-1", &["thinking"]),
            ],
            vec![
                json!({"type": "response.interrupt.accepted", "response_id": "resp-interrupted"}),
                completed.clone(),
            ],
            vec![],
        ],
        vec![vec![
            ev_response_created("replacement"),
            ev_completed("replacement"),
        ]],
    ])
    .await;
    let release_completion = server.gate_response_event(&completed);
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model_info| {
            model_info.use_responses_lite = true;
        })
        .with_config(move |config| {
            if interrupt_on_cancel {
                config
                    .features
                    .enable(Feature::InterruptOnCancel)
                    .expect("enable InterruptOnCancel feature");
            }
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable InstantInterrupt feature");
        })
        .build_with_websocket_server(&server)
        .await?;
    let codex = &test.codex;
    submit_user_input(codex, "first prompt").await;
    wait_for_reasoning_item_started(codex).await;

    if steer_first {
        steer_user_input(codex, "second prompt").await;
        assert_eq!(server.single_connection().len(), 2);
    }
    // Freeze the cleanup deadline so waiting for it cannot make replacement succeed.
    tokio::time::pause();
    {
        let replacement = async {
            codex.submit(Op::Interrupt).await?;
            wait_for_event(codex, |event| matches!(event, EventMsg::TurnAborted(_))).await;
            if interrupt_on_cancel {
                let interrupt = tokio::time::timeout(
                    std::time::Duration::from_secs(/*secs*/ 10),
                    server.wait_for_request(/*connection_index*/ 0, /*request_index*/ 2),
                )
                .await?
                .body_json();
                assert_eq!(
                    interrupt,
                    json!({
                        "type": "response.interrupt", "response_id": "resp-interrupted",
                        "mode": "discard_partial_items"
                    })
                );
            }
            submit_user_input(codex, "replacement prompt").await;
            wait_for_successful_turn(codex).await;
            anyhow::Ok(())
        };
        tokio::pin!(replacement);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "replacement waited for cancelled response cleanup"
            );
            tokio::select! {
                result = &mut replacement => { result?; break; }
                // Keep the runtime runnable so paused time cannot auto-advance during I/O.
                () = tokio::task::yield_now() => {}
            }
        }
    }
    tokio::time::resume();
    release_completion
        .send(())
        .expect("release interrupted completion");
    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(
        connections[1][0].body_json()["previous_response_id"],
        Value::Null
    );
    codex.shutdown_and_wait().await?;
    assert!(
        server
            .wait_for_closed_connections(/*expected*/ 2, std::time::Duration::from_secs(5))
            .await
    );
    assert_eq!(
        connections[0].len(),
        if interrupt_on_cancel { 3 } else { 2 }
    );
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_during_unadvised_stream_retry_reaches_the_follow_up_request() {
    let server = responses::start_mock_server().await;
    let mock = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse_failed(
                "resp-failed",
                "temporary_failure",
                "Temporary stream failure.",
            ),
            responses::sse_completed("resp-follow-up"),
        ],
    )
    .await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable InstantInterrupt feature");
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await
        .expect("build Codex test session");
    let codex = &test.codex;

    submit_user_input(codex, "first prompt").await;
    wait_for_event(codex, |event| matches!(event, EventMsg::StreamError(_))).await;
    steer_user_input(codex, "second prompt").await;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        wait_for_successful_turn(codex),
    )
    .await
    .expect("the turn should finish with the queued steer");

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    let second = requests[1].body_json();
    let prompts = message_input_texts(&second, "user")
        .into_iter()
        .filter(|text| text == "first prompt" || text == "second prompt")
        .collect::<Vec<_>>();
    assert_eq!(prompts, vec!["first prompt", "second prompt"]);
    codex
        .shutdown_and_wait()
        .await
        .expect("shut down test session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_function_announcement_still_dispatches_a_no_argument_tool_without_steer() {
    let (server, _) = start_streaming_sse_server(vec![
        vec![
            chunk(ev_response_created("first")),
            chunk(json!({"type": "response.output_item.added", "item": {
                "type": "function_call", "id": "no-args-item", "call_id": "no-args-call",
                "name": "no_args", "arguments": ""
            }})),
            chunk(ev_function_call("no-args-call", "no_args", "{}")),
            chunk(ev_completed("first")),
        ],
        response_completed_chunks("follow-up"),
    ])
    .await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config.model_provider.supports_websockets = false;
            config
                .features
                .disable(Feature::EnableRequestCompression)
                .unwrap();
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build test session");
    let codex = test
        .thread_manager
        .start_thread(StartThreadOptions {
            dynamic_tools: vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "no_args".into(),
                description: "A no-argument tool.".into(),
                input_schema: json!({"type": "object", "properties": {}}),
                defer_loading: false,
            })],
            ..StartThreadOptions::new(test.config.clone())
        })
        .await
        .expect("start thread with dynamic tool")
        .thread;
    submit_user_input(&codex, "Call the no-argument tool.").await;
    let EventMsg::DynamicToolCallRequest(request) = wait_for_event(&codex, |event| {
        matches!(event, EventMsg::DynamicToolCallRequest(request) if request.tool == "no_args")
    }).await else {
        unreachable!("predicate guarantees a dynamic tool call");
    };
    assert_eq!(request.call_id, "no-args-call");
    codex
        .submit(Op::DynamicToolResponse {
            id: request.call_id,
            response: DynamicToolResponse {
                content_items: vec![DynamicToolCallOutputContentItem::InputText {
                    text: "done".into(),
                }],
                success: true,
            },
        })
        .await
        .expect("finish the tool");
    wait_for_turn_complete(&codex).await;
    let requests = server.requests().await;
    let follow_up: Value = from_slice(&requests[1]).expect("parse follow-up");
    assert!(call_output_text(&follow_up, "function_call_output", "no-args-call").is_some());
    codex.shutdown_and_wait().await.expect("shut down thread");
    test.codex
        .shutdown_and_wait()
        .await
        .expect("shut down initial thread");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steers_during_tool_drain_preserve_tool_output_and_each_input() {
    const TOOL_CALL_ID: &str = "held-tool";
    let (release_response, response_gate) = oneshot::channel();
    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_function_call(TOOL_CALL_ID, "held_tool", "{}")),
        gated_chunk(response_gate, vec![ev_completed("resp-1")]),
    ];
    let (server, _) =
        start_streaming_sse_server(vec![first_chunks, response_completed_chunks("resp-2")]).await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable InstantInterrupt feature");
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build Codex test session");
    let codex = test
        .thread_manager
        .start_thread(StartThreadOptions {
            dynamic_tools: vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "held_tool".to_string(),
                description: "A tool held by the test until both steers are queued.".to_string(),
                input_schema: json!({"type": "object", "properties": {}}),
                defer_loading: false,
            })],
            ..StartThreadOptions::new(test.config.clone())
        })
        .await
        .expect("start thread with dynamic tool")
        .thread;

    submit_user_input(&codex, "first prompt").await;
    let EventMsg::DynamicToolCallRequest(tool_request) = wait_for_event(&codex, |event| {
        matches!(event, EventMsg::DynamicToolCallRequest(request) if request.call_id == TOOL_CALL_ID)
    })
    .await else {
        unreachable!("predicate guarantees tool request");
    };

    steer_user_input(&codex, "second prompt").await;
    steer_user_input(&codex, "third prompt").await;
    codex
        .submit(Op::DynamicToolResponse {
            id: tool_request.call_id,
            response: DynamicToolResponse {
                content_items: vec![DynamicToolCallOutputContentItem::InputText {
                    text: "held tool result".to_string(),
                }],
                success: true,
            },
        })
        .await
        .expect("complete dynamic tool");
    wait_for_event(&codex, |event| {
        assert!(!matches!(
            event,
            EventMsg::TurnAborted(_) | EventMsg::StreamError(_)
        ));
        matches!(event, EventMsg::TurnComplete(completed) if completed.error.is_none())
    })
    .await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 2);
    let second: Value = from_slice(&requests[1]).expect("parse replacement request");
    let prompts = message_input_texts(&second, "user")
        .into_iter()
        .filter(|text| {
            matches!(
                text.as_str(),
                "first prompt" | "second prompt" | "third prompt"
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        vec!["first prompt", "second prompt", "third prompt"]
    );
    let result = function_call_output_text(&second, TOOL_CALL_ID).expect("real tool output");
    assert!(result.contains("held tool result"), "tool output: {result}");
    let input = second["input"]
        .as_array()
        .expect("request input is an array");
    let result_position = input
        .iter()
        .position(|item| item["type"] == "function_call_output" && item["call_id"] == TOOL_CALL_ID)
        .expect("actual tool output");
    let steer_positions = ["second prompt", "third prompt"].map(|text| {
        input
            .iter()
            .position(|item| {
                item["role"] == "user"
                    && item["content"] == json!([{"type": "input_text", "text": text}])
            })
            .expect("queued steer")
    });
    assert!(result_position < steer_positions[0] && steer_positions[0] < steer_positions[1]);
    assert_eq!(
        second["input"]
            .as_array()
            .expect("request input is an array")
            .iter()
            .filter(|item| item["type"] == "function_call_output" && item["call_id"] == TOOL_CALL_ID)
            .count(),
        1,
        "the direct tool result should be recorded exactly once"
    );

    // The replacement request completed while the original response was still gated.
    drop(release_response);
    server.shutdown().await;
}

#[test_case(false; "disabled")]
#[test_case(true; "enabled")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steers_yield_exec_and_wait_without_stopping_the_cell(instant_interrupt: bool) {
    const EXEC_ID: &str = "exec-call";
    const WAIT_ONE_ID: &str = "wait-one";
    const WAIT_TWO_ID: &str = "wait-two";
    let server = responses::start_mock_server().await;
    let test = test_codex()
        .with_model("test-gpt-5.1-codex")
        .with_config(move |config| {
            if instant_interrupt {
                config
                    .features
                    .enable(Feature::InstantInterrupt)
                    .expect("enable InstantInterrupt feature");
            } else {
                config
                    .features
                    .disable(Feature::InstantInterrupt)
                    .expect("disable InstantInterrupt feature");
            }
            config
                .features
                .enable(Feature::CodeMode)
                .expect("enable CodeMode feature");
            config
                .features
                .enable(Feature::CodeModeHost)
                .expect("enable CodeModeHost feature");
            config.code_mode.disable_in_process_fallback = true;
            config
                .features
                .disable(Feature::EnableRequestCompression)
                .expect("disable request compression");
            config.model_provider.supports_websockets = false;
        })
        .build_with_auto_env(&server)
        .await
        .expect("build Codex test session");
    test.codex
        .shutdown_and_wait()
        .await
        .expect("shut down unused test session");
    let codex = test
        .thread_manager
        .start_thread(StartThreadOptions {
            dynamic_tools: vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "held_tool".into(),
                description: "A tool held until the test responds.".into(),
                input_schema: json!({"type": "object", "properties": {}}),
                defer_loading: false,
            })],
            ..StartThreadOptions::new(test.config.clone())
        })
        .await
        .expect("start thread with dynamic tool")
        .thread;

    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            ev_response_created("resp-exec"),
            ev_custom_tool_call(
                EXEC_ID,
                "exec",
                "// @exec: {\"yield_time_ms\": 60000}\nawait tools.held_tool({}); text('background result');",
            ),
            ev_completed("resp-exec"),
        ]),
    )
    .await;

    if instant_interrupt {
        for (response_id, call_id) in [
            ("resp-wait-one", WAIT_ONE_ID),
            ("resp-wait-two", WAIT_TWO_ID),
        ] {
            Mock::given(method("POST"))
                .and(path_regex(".*/responses$"))
                .respond_with(move |request: &Request| {
                    let body: Value = from_slice(&request.body).expect("parse replacement request");
                    let output = call_output_text(&body, "custom_tool_call_output", EXEC_ID)
                        .expect("yielded exec output");
                    // Every follow-up includes the real cell ID in the exec output.
                    let id = output
                        .strip_prefix("Script running with cell ID ")
                        .and_then(|rest| rest.lines().next())
                        .expect("running cell ID");
                    responses::sse_response(responses::sse(vec![
                        ev_response_created(response_id),
                        ev_function_call(
                            call_id,
                            "wait",
                            &json!({"cell_id": id, "yield_time_ms": 60000}).to_string(),
                        ),
                        ev_completed(response_id),
                    ]))
                })
                .up_to_n_times(1)
                .mount(&server)
                .await;
        }
    }
    let final_response =
        responses::mount_sse_once(&server, responses::sse_completed("resp-done")).await;

    submit_user_input(&codex, "start the cell").await;
    let EventMsg::DynamicToolCallRequest(tool_request) = wait_for_event(&codex, |event| {
        matches!(event, EventMsg::DynamicToolCallRequest(request) if request.tool == "held_tool")
    })
    .await else {
        unreachable!("predicate guarantees tool request");
    };
    steer_user_input(&codex, "interrupt exec").await;
    if !instant_interrupt {
        codex
            .submit(Op::DynamicToolResponse {
                id: tool_request.call_id,
                response: DynamicToolResponse {
                    content_items: vec![DynamicToolCallOutputContentItem::InputText {
                        text: "released".into(),
                    }],
                    success: true,
                },
            })
            .await
            .expect("release nested tool");
        wait_for_turn_complete(&codex).await;
        let request = final_response.single_request().body_json();
        assert!(
            call_output_text(&request, "custom_tool_call_output", EXEC_ID)
                .expect("exec output")
                .contains("background result")
        );
        assert!(message_input_texts(&request, "user").contains(&"interrupt exec".to_string()));
        codex
            .shutdown_and_wait()
            .await
            .expect("shut down test session");
        return;
    }
    wait_for_event(&codex, |event| {
        matches!(event, EventMsg::RawResponseItem(raw) if matches!(&raw.item, ResponseItem::FunctionCall { call_id, .. } if call_id == WAIT_ONE_ID))
    })
    .await;
    steer_user_input(&codex, "interrupt wait").await;
    wait_for_event(&codex, |event| {
        matches!(event, EventMsg::RawResponseItem(raw) if matches!(&raw.item, ResponseItem::FunctionCall { call_id, .. } if call_id == WAIT_TWO_ID))
    })
    .await;
    codex
        .submit(Op::DynamicToolResponse {
            id: tool_request.call_id,
            response: DynamicToolResponse {
                content_items: vec![DynamicToolCallOutputContentItem::InputText {
                    text: "released".into(),
                }],
                success: true,
            },
        })
        .await
        .expect("release nested tool");
    wait_for_event(&codex, |event| {
        assert!(!matches!(
            event,
            EventMsg::TurnAborted(_) | EventMsg::StreamError(_)
        ));
        matches!(event, EventMsg::TurnComplete(completed) if completed.error.is_none())
    })
    .await;

    let request = final_response.single_request().body_json();
    let exec_output =
        call_output_text(&request, "custom_tool_call_output", EXEC_ID).expect("exec output");
    let id = exec_output
        .strip_prefix("Script running with cell ID ")
        .and_then(|rest| rest.lines().next())
        .expect("running cell ID");
    let wait_output =
        call_output_text(&request, "function_call_output", WAIT_ONE_ID).expect("first wait output");
    assert!(wait_output.contains(&format!("Script running with cell ID {id}")));
    let completed_output = call_output_text(&request, "function_call_output", WAIT_TWO_ID)
        .expect("second wait output");
    assert!(
        completed_output.contains("background result"),
        "{completed_output}"
    );
    let prompts = message_input_texts(&request, "user")
        .into_iter()
        .filter(|text| {
            matches!(
                text.as_str(),
                "start the cell" | "interrupt exec" | "interrupt wait"
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        vec!["start the cell", "interrupt exec", "interrupt wait"]
    );
    codex
        .shutdown_and_wait()
        .await
        .expect("shut down test session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_during_compaction_is_sent_after_compaction() {
    let (release_compact, compact_gate) = oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![
            chunk(ev_response_created("resp-first")),
            chunk(ev_function_call("call-1", "test_tool", "{}")),
            chunk(ev_completed_with_tokens(
                "resp-first",
                /*total_tokens*/ 500,
            )),
        ],
        pre_compact_handoff_chunks(),
        vec![
            chunk(ev_response_created("resp-compact")),
            gated_chunk(
                compact_gate,
                vec![
                    ev_message_item_done("msg-compact", "AUTO_COMPACT_SUMMARY"),
                    ev_completed_with_tokens("resp-compact", /*total_tokens*/ 50),
                ],
            ),
        ],
        response_completed_chunks("resp-follow-up"),
        pre_compact_handoff_chunks(),
        response_completed_chunks("resp-extra-compaction"),
        response_completed_chunks("resp-steered"),
    ])
    .await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config.model_provider.name = "OpenAI (test)".into();
            config.model_provider.supports_websockets = false;
            config.model_auto_compact_token_limit = Some(200);
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable InstantInterrupt feature");
            config
                .features
                .disable(Feature::EnableRequestCompression)
                .expect("disable request compression");
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build Codex test session");
    let codex = test.codex.clone();

    submit_user_input(&codex, "first prompt").await;
    // The handoff is a separate request; wait for the actual gated compaction before steering.
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.wait_for_request_count(/*count*/ 3),
    )
    .await
    .expect("compaction request should begin");
    steer_user_input(&codex, "old steer").await;
    release_compact.send(()).expect("finish compaction");
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        wait_for_successful_turn(&codex),
    )
    .await
    .expect("turn should complete after the steer");

    let requests = server.requests().await;
    let steer_counts = requests
        .iter()
        .skip(3)
        .map(|request| {
            let body: Value = from_slice(request).expect("parse follow-up request");
            message_input_texts(&body, "user")
                .into_iter()
                .filter(|text| text == "old steer")
                .count()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        steer_counts.first(),
        Some(&1),
        "steer counts: {steer_counts:?}"
    );
    assert!(steer_counts.iter().all(|count| *count <= 1));

    codex
        .shutdown_and_wait()
        .await
        .expect("shut down test session");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_preempts_response_and_yields_running_code_mode_call() {
    let (release_second_tx, release_second_rx) = oneshot::channel();
    let (release_final_tx, release_final_rx) = oneshot::channel();
    let (server, mut completions) = start_streaming_sse_server(vec![
        vec![
            chunk(ev_response_created("resp-calls")),
            chunk(ev_custom_tool_call(
                "first-exec",
                "exec",
                "// @exec: {\"yield_time_ms\": 60000}\nawait tools.held_tool({}); text('first completed');",
            )),
            // The second call remains unavailable while the steer is processed.
            gated_chunk(
                release_second_rx,
                vec![
                    ev_custom_tool_call(
                        "second-exec",
                        "exec",
                        "// @exec: {\"yield_time_ms\": 60000}\nawait new Promise(() => {});",
                    ),
                    ev_completed("resp-calls"),
                ],
            ),
        ],
        vec![
            chunk(ev_response_created("resp-follow-up")),
            gated_chunk(release_final_rx, vec![ev_completed("resp-follow-up")]),
        ],
    ])
    .await;
    let test = test_codex()
        .with_model("test-gpt-5.1-codex")
        .with_config(|config| {
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable InstantInterrupt feature");
            config
                .features
                .enable(Feature::CodeMode)
                .expect("enable CodeMode feature");
            config
                .features
                .enable(Feature::CodeModeHost)
                .expect("enable CodeModeHost feature");
            config.code_mode.disable_in_process_fallback = true;
            config
                .features
                .disable(Feature::EnableRequestCompression)
                .expect("disable request compression");
            config.model_provider.supports_websockets = false;
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build Codex test session");
    let codex = test
        .thread_manager
        .start_thread(StartThreadOptions {
            dynamic_tools: vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "held_tool".into(),
                description: "A tool held until the test responds.".into(),
                input_schema: json!({"type": "object", "properties": {}}),
                defer_loading: false,
            })],
            ..StartThreadOptions::new(test.config.clone())
        })
        .await
        .expect("start thread with dynamic tool")
        .thread;

    submit_user_input(&codex, "start cells").await;
    let EventMsg::DynamicToolCallRequest(held_tool) = wait_for_event(&codex, |event| {
        matches!(event, EventMsg::DynamicToolCallRequest(request) if request.tool == "held_tool")
    })
    .await else {
        unreachable!("predicate guarantees a dynamic tool request");
    };
    steer_user_input(&codex, "yield cells").await;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.wait_for_request_count(/*count*/ 2),
    )
    .await
    .expect("the first exec should yield before the follow-up");
    let requests = server.requests().await;
    let follow_up: Value = from_slice(&requests[1]).expect("parse follow-up request");
    assert!(
        call_output_text(&follow_up, "custom_tool_call_output", "first-exec")
            .expect("yielded exec output")
            .starts_with("Script running with cell ID ")
    );
    assert!(call_output_text(&follow_up, "custom_tool_call_output", "second-exec").is_none());
    assert!(message_input_texts(&follow_up, "user").contains(&"yield cells".to_string()));
    // Attempt to deliver the late call only after the replacement is running.
    let _ = release_second_tx.send(());
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), completions.remove(0))
        .await
        .expect("the old server response should finish or detect the closed client");

    codex
        .submit(Op::DynamicToolResponse {
            id: held_tool.call_id,
            response: DynamicToolResponse {
                content_items: vec![DynamicToolCallOutputContentItem::InputText {
                    text: "released".into(),
                }],
                success: true,
            },
        })
        .await
        .expect("release nested tool");
    release_final_tx
        .send(())
        .expect("finish follow-up response");
    wait_for_event(&codex, |event| {
        assert!(!matches!(
            event,
            EventMsg::RawResponseItem(raw)
                if matches!(&raw.item, ResponseItem::CustomToolCall { call_id, .. } if call_id == "second-exec")
        ));
        matches!(event, EventMsg::TurnComplete(completed) if completed.error.is_none())
    })
    .await;
    codex
        .shutdown_and_wait()
        .await
        .expect("shut down test session");
    server.shutdown().await;
}

fn call_output_text(body: &Value, output_type: &str, call_id: &str) -> Option<String> {
    let output = &body["input"]
        .as_array()?
        .iter()
        .find(|item| item["type"] == output_type && item["call_id"] == call_id)?["output"];
    match output {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

// Merge-safety anchor: disabling InstantInterrupt cannot admit a later action ahead of queued human input.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_input_follows_started_reasoning_before_later_actions() {
    let (gate_reasoning_done_tx, gate_reasoning_done_rx) = oneshot::channel();

    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_reasoning_item_added("reason-1", &["thinking"])),
        gated_chunk(
            gate_reasoning_done_rx,
            vec![
                ev_reasoning_item("reason-1", &["thinking"], &[]),
                ev_function_call(
                    "call-stale",
                    "shell",
                    r#"{"command":"echo stale tool call"}"#,
                ),
                ev_message_item_added("msg-1", ""),
                ev_output_text_delta("stale answer"),
                ev_message_item_done("msg-1", "stale answer"),
                ev_completed("resp-1"),
            ],
        ),
    ];

    let (server, _completions) =
        start_streaming_sse_server(vec![first_chunks, response_completed_chunks("resp-2")]).await;

    let codex = test_codex()
        .with_config(|config| {
            config.update_plan_enabled = true;
            config.features.disable(Feature::InstantInterrupt).unwrap();
        })
        .with_model("gpt-5.4")
        .build_with_streaming_server(&server)
        .await
        .expect("build streaming Codex test session")
        .codex;

    submit_user_input(&codex, "first prompt").await;

    wait_for_reasoning_item_started(&codex).await;

    steer_user_input(&codex, "second prompt").await;

    let _ = gate_reasoning_done_tx.send(());

    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    let second: Value = from_slice(&requests[1]).expect("parse follow-up request");
    let input = second["input"].as_array().expect("follow-up input");
    let reasoning = input
        .iter()
        .position(|item| item["type"] == "reasoning")
        .expect("completed reasoning");
    let steer = input
        .iter()
        .position(|item| {
            item["role"] == "user"
                && item["content"] == json!([{"type": "input_text", "text": "second prompt"}])
        })
        .expect("queued steer");
    assert!(reasoning < steer);
    assert!(!second.to_string().contains("call-stale"));
    assert!(!second.to_string().contains("stale answer"));
    assert_two_responses_input_snapshot("pending_input_steer_after_started_reasoning", &requests);

    server.shutdown().await;
}

#[derive(Clone, Copy)]
enum ConditionalInterruptCase {
    CurrentTurn,
    StaleTurn,
    PendingUserInput,
    PendingMailbox,
    AbandonedRequest,
}

#[test_case(ConditionalInterruptCase::CurrentTurn; "current_turn_without_pending_input")]
#[test_case(ConditionalInterruptCase::StaleTurn; "stale_turn")]
#[test_case(ConditionalInterruptCase::PendingUserInput; "pending_user_input")]
#[test_case(ConditionalInterruptCase::PendingMailbox; "pending_mailbox")]
#[test_case(ConditionalInterruptCase::AbandonedRequest; "abandoned_request")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_if_no_pending_input_checks_turn_and_queue(
    case: ConditionalInterruptCase,
) -> anyhow::Result<()> {
    const INITIAL_PROMPT: &str = "first prompt";
    const PENDING_PROMPT: &str = "preserve this pending input";
    let (release_response, response_gate) = oneshot::channel();
    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_reasoning_item_added("reason-1", &["thinking"])),
        gated_chunk(
            response_gate,
            vec![
                ev_reasoning_item("reason-1", &["thinking"], &[]),
                ev_completed("resp-1"),
            ],
        ),
    ];
    let (server, _completions) =
        start_streaming_sse_server(vec![first_chunks, response_completed_chunks("resp-2")]).await;
    let config_server = responses::start_mock_server().await;
    let base_url = format!("{}/v1", server.uri());
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(move |config| {
            config.model_provider.base_url = Some(base_url);
            let _ = config.features.disable(Feature::EnableRequestCompression);
        })
        .build_with_auto_env(&config_server)
        .await?;
    let codex = &test.codex;
    let TurnInputSubmission::Started { turn_id, .. } = codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: INITIAL_PROMPT.to_string(),
            text_elements: Vec::new(),
        }]))
        .await?
    else {
        panic!("initial input should start a turn");
    };
    wait_for_reasoning_item_started(codex).await;
    if matches!(case, ConditionalInterruptCase::PendingUserInput) {
        steer_user_input(codex, PENDING_PROMPT).await;
    }
    if matches!(case, ConditionalInterruptCase::PendingMailbox) {
        submit_queue_only_agent_mail(codex, PENDING_PROMPT).await;
    }
    let expected_turn_id = match case {
        ConditionalInterruptCase::StaleTurn | ConditionalInterruptCase::AbandonedRequest => {
            format!("stale-{turn_id}")
        }
        ConditionalInterruptCase::CurrentTurn
        | ConditionalInterruptCase::PendingUserInput
        | ConditionalInterruptCase::PendingMailbox => turn_id.clone(),
    };
    if matches!(case, ConditionalInterruptCase::AbandonedRequest) {
        let (reply, result) = oneshot::channel();
        drop(result);
        codex
            .submit(Op::InterruptIfNoPendingInput { turn_id, reply })
            .await?;
        // Wait for the abandoned request to be handled before releasing the response.
        let (reply, result) = oneshot::channel();
        codex
            .submit(Op::InterruptIfNoPendingInput {
                turn_id: expected_turn_id.clone(),
                reply,
            })
            .await?;
        assert!(!tokio::time::timeout(std::time::Duration::from_secs(/*secs*/ 10), result).await??);
    }
    let should_abort = matches!(case, ConditionalInterruptCase::CurrentTurn);
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_secs(/*secs*/ 10),
            codex.interrupt_if_no_pending_input(&expected_turn_id),
        )
        .await??,
        should_abort,
    );

    if should_abort {
        wait_for_event(codex, |event| {
            assert!(!matches!(event, EventMsg::TurnComplete(_)));
            matches!(event, EventMsg::TurnAborted(_))
        })
        .await;
        let _ = release_response.send(());
    } else {
        release_response.send(()).expect("release model response");
        wait_for_event(codex, |event| {
            assert!(!matches!(event, EventMsg::TurnAborted(_)));
            matches!(event, EventMsg::TurnComplete(_))
        })
        .await;
    }
    let requests = server.requests().await;
    if matches!(case, ConditionalInterruptCase::PendingUserInput) {
        assert_eq!(requests.len(), 2);
        let second: Value = from_slice(&requests[1])?;
        let prompts = message_input_texts(&second, "user")
            .into_iter()
            .filter(|text| text == INITIAL_PROMPT || text == PENDING_PROMPT)
            .collect::<Vec<_>>();
        assert_eq!(prompts, vec![INITIAL_PROMPT, PENDING_PROMPT]);
    } else if matches!(case, ConditionalInterruptCase::PendingMailbox) {
        assert_eq!(requests.len(), 2);
        let second: Value = from_slice(&requests[1])?;
        let mail = second["input"]
            .as_array()
            .expect("model input")
            .iter()
            .find(|item| item["type"] == "agent_message")
            .expect("pending mailbox input");
        assert_eq!(
            mail["content"],
            json!([{ "type": "input_text", "text": PENDING_PROMPT }])
        );
    } else {
        assert_eq!(requests.len(), 1);
    }
    server.shutdown().await;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactionFailurePoint {
    PreTurn,
    MidTurn,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingInputAfterFailure {
    Steer,
    QueuedMail,
    TriggeringMail,
}

#[test_case(CompactionFailurePoint::PreTurn, PendingInputAfterFailure::Steer; "pre_turn_steer")]
#[test_case(CompactionFailurePoint::PreTurn, PendingInputAfterFailure::QueuedMail; "pre_turn_mail")]
#[test_case(CompactionFailurePoint::PreTurn, PendingInputAfterFailure::TriggeringMail; "pre_turn_triggering_mail")]
#[test_case(CompactionFailurePoint::MidTurn, PendingInputAfterFailure::Steer; "mid_turn_steer")]
#[test_case(CompactionFailurePoint::MidTurn, PendingInputAfterFailure::QueuedMail; "mid_turn_mail")]
#[test_case(CompactionFailurePoint::MidTurn, PendingInputAfterFailure::TriggeringMail; "mid_turn_triggering_mail")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_compaction_error_does_not_retry_pending_input(
    failure_point: CompactionFailurePoint,
    pending_input: PendingInputAfterFailure,
) -> anyhow::Result<()> {
    const PENDING_MESSAGE: &str = "pending input must survive the failed compaction";
    let (release_failure, failure_gate) = oneshot::channel();
    let initial_output = match failure_point {
        CompactionFailurePoint::PreTurn => ev_message_item_done("initial", "first answer"),
        CompactionFailurePoint::MidTurn => ev_function_call("call-1", "test_tool", "{}"),
    };
    let failure = responses::sse_failed("failed-compact", "insufficient_quota", "quota exhausted");
    let mut streams = vec![
        vec![
            chunk(ev_response_created("initial")),
            chunk(initial_output),
            chunk(ev_completed_with_tokens(
                "initial", /*total_tokens*/ 500_000,
            )),
        ],
        pre_compact_handoff_chunks(),
        vec![StreamingSseChunk {
            gate: Some(failure_gate),
            body: failure.clone(),
        }],
    ];
    // Mail arriving during a failed turn may start one fresh turn. That turn must also
    // stop on the terminal error, persist its mail, and not start another turn for it.
    let failed_turns = if pending_input == PendingInputAfterFailure::TriggeringMail {
        streams.extend([
            pre_compact_handoff_chunks(),
            vec![StreamingSseChunk {
                gate: None,
                body: failure,
            }],
        ]);
        2
    } else {
        1
    };
    streams.extend([
        pre_compact_handoff_chunks(),
        vec![
            chunk(json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "compaction",
                    "encrypted_content": "RECOVERED_COMPACTION",
                }
            })),
            chunk(ev_completed_with_tokens(
                "recovered-compact",
                /*total_tokens*/ 50,
            )),
        ],
        vec![
            chunk(ev_message_item_done("recovered", "recovered answer")),
            chunk(ev_completed_with_tokens(
                "recovered",
                /*total_tokens*/ 60,
            )),
        ],
    ]);
    let (server, _completions) = start_streaming_sse_server(streams).await;
    let config_server = responses::start_mock_server().await;
    let base_url = format!("{}/v1", server.uri());
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(move |config| {
            config.model_provider.base_url = Some(base_url);
            config.model_auto_compact_token_limit = Some(100_000);
            // The streaming fixture records raw request bodies for JSON assertions.
            let _ = config.features.disable(Feature::EnableRequestCompression);
        })
        .build_with_auto_env(&config_server)
        .await?;
    let codex = &test.codex;

    if failure_point == CompactionFailurePoint::PreTurn {
        submit_user_input(codex, "initial prompt").await;
        wait_for_turn_complete(codex).await;
    }
    if pending_input == PendingInputAfterFailure::QueuedMail {
        submit_queue_only_agent_mail(codex, PENDING_MESSAGE).await;
    }
    submit_user_input(codex, "prompt that needs compaction").await;
    tokio::time::timeout(
        std::time::Duration::from_secs(/*secs*/ 10),
        server.wait_for_request_count(/*count*/ 3),
    )
    .await?;
    match pending_input {
        PendingInputAfterFailure::Steer => steer_user_input(codex, PENDING_MESSAGE).await,
        PendingInputAfterFailure::QueuedMail => {}
        PendingInputAfterFailure::TriggeringMail => {
            codex
                .submit(Op::InterAgentCommunication {
                    communication: InterAgentCommunication::new(
                        AgentPath::root().join("worker").expect("valid worker path"),
                        AgentPath::root(),
                        Vec::new(),
                        PENDING_MESSAGE.to_string(),
                        /*trigger_turn*/ true,
                    ),
                    start_options: Default::default(),
                })
                .await?;
            codex.submit(Op::RealtimeConversationListVoices).await?;
            wait_for_event(codex, |event| {
                matches!(event, EventMsg::RealtimeConversationListVoicesResponse(_))
            })
            .await;
        }
    }
    release_failure.send(()).expect("release compact failure");

    let mut errors = Vec::new();
    let mut completed_turns = 0;
    wait_for_event(codex, |event| {
        match event {
            EventMsg::Error(error) => {
                assert_eq!(
                    error.codex_error_info,
                    Some(CodexErrorInfo::UsageLimitExceeded)
                );
                errors.push(error.clone());
            }
            EventMsg::TurnComplete(completed) => {
                assert_eq!(completed.error.as_ref(), errors.last());
                assert_eq!(completed.last_agent_message, None);
                completed_turns += 1;
            }
            _ => {}
        }
        completed_turns == failed_turns
    })
    .await;
    assert_eq!(errors.len(), failed_turns);
    let requests = server.requests().await;
    assert_eq!(requests.len(), 1 + 2 * failed_turns);
    for request_pair in requests[1..].chunks_exact(2) {
        let body: Value = from_slice(&request_pair[1])?;
        assert!(
            body["input"]
                .as_array()
                .expect("compact input")
                .iter()
                .any(|item| { item["type"] == "compaction_trigger" })
        );
    }

    codex.flush_rollout().await?;
    let history = codex.load_history(/*include_archived*/ false).await?;
    let saved_pending_count = |items: &[RolloutItem]| {
        items
            .iter()
            .filter(|item| {
                let RolloutItem::ResponseItem(envelope) = item else {
                    return false;
                };
                match &envelope.item {
                    ResponseItem::Message { role, content, .. } if role == "user" => {
                        pending_input == PendingInputAfterFailure::Steer
                            && content.iter().any(|item| matches!(item, ContentItem::InputText { text } if text == PENDING_MESSAGE))
                    }
                    ResponseItem::AgentMessage { content, .. } => {
                        pending_input != PendingInputAfterFailure::Steer
                            && content.iter().any(|item| matches!(item, AgentMessageInputContent::InputText { text } if text == PENDING_MESSAGE))
                    }
                    _ => false,
                }
            })
            .count()
    };
    // Merge-safety anchor: a failed pre-turn compact never dispatched the opener.
    // Its queued mail is still reserved in the session, not in the failed turn.
    let reserved_mail = failure_point == CompactionFailurePoint::PreTurn
        && pending_input == PendingInputAfterFailure::QueuedMail;
    assert_eq!(
        saved_pending_count(&history.items),
        usize::from(!reserved_mail)
    );

    // The failed turn must not poison a later explicit retry once compaction can succeed.
    submit_user_input(codex, "retry after quota resets").await;
    wait_for_agent_message(codex, "recovered answer").await;
    let completed = wait_for_event(codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    let EventMsg::TurnComplete(completed) = completed else {
        unreachable!("expected turn completion");
    };
    assert_eq!(completed.error, None);
    let requests = server.requests().await;
    assert_eq!(requests.len(), 4 + 2 * failed_turns);
    if reserved_mail {
        let retry: Value = from_slice(requests.last().expect("ordinary retry"))?;
        assert!(
            message_input_texts(&retry, "user")
                .iter()
                .any(|text| text == "retry after quota resets")
        );
        assert!(
            !retry["input"]
                .as_array()
                .expect("retry input")
                .iter()
                .any(|item| item["type"] == "agent_message")
        );
        codex.flush_rollout().await?;
        let history = codex.load_history(/*include_archived*/ false).await?;
        assert_eq!(saved_pending_count(&history.items), 1);
    }
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steered_user_input_precedes_model_continuation_after_mid_turn_compact() {
    let (release_compact, compact_gate) = oneshot::channel();
    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_function_call("call-1", "test_tool", "{}")),
        chunk(ev_completed_with_tokens(
            "resp-1", /*total_tokens*/ 500,
        )),
    ];

    let compact_chunks = vec![
        chunk(ev_response_created("resp-compact")),
        gated_chunk(
            compact_gate,
            vec![
                ev_message_item_done("msg-compact", "AUTO_COMPACT_SUMMARY"),
                ev_completed_with_tokens("resp-compact", /*total_tokens*/ 50),
            ],
        ),
    ];

    let steered_follow_up_chunks = vec![
        chunk(ev_response_created("resp-steered")),
        chunk(ev_message_item_done(
            "msg-steered",
            "processed steered prompt",
        )),
        chunk(ev_completed_with_tokens(
            "resp-steered",
            /*total_tokens*/ 70,
        )),
    ];

    let (server, _completions) = start_streaming_sse_server(vec![
        first_chunks,
        pre_compact_handoff_chunks(),
        compact_chunks,
        steered_follow_up_chunks,
    ])
    .await;

    let codex = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config.features.disable(Feature::InstantInterrupt).unwrap();
            config.model_provider.name = "OpenAI (test)".to_string();
            config.model_provider.supports_websockets = false;
            config.model_auto_compact_token_limit = Some(200);
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build streaming Codex test session")
        .codex;

    submit_user_input(&codex, "first prompt").await;
    tokio::time::timeout(Duration::from_secs(10), server.wait_for_request_count(3))
        .await
        .expect("compaction request should begin");
    steer_user_input(&codex, "second prompt").await;
    release_compact.send(()).expect("finish compaction");

    wait_for_agent_message(&codex, "processed steered prompt").await;
    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 4);

    let steered_body: Value = from_slice(&requests[3]).expect("parse post-compact request");

    let steered_user_texts = message_input_texts(&steered_body, "user");
    assert!(
        steered_user_texts
            .iter()
            .any(|text| text == "second prompt"),
        "steered input should be recorded on the first ordinary request after compaction"
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steered_user_input_follows_compact_when_only_the_steer_needs_follow_up() {
    let (gate_first_completed_tx, gate_first_completed_rx) = oneshot::channel();

    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_message_item_added("msg-1", "")),
        chunk(ev_output_text_delta("first answer")),
        chunk(ev_message_item_done("msg-1", "first answer")),
        gated_chunk(
            gate_first_completed_rx,
            vec![ev_completed_with_tokens(
                "resp-1", /*total_tokens*/ 500,
            )],
        ),
    ];

    let compact_chunks = vec![
        chunk(ev_response_created("resp-compact")),
        chunk(ev_message_item_done("msg-compact", "AUTO_COMPACT_SUMMARY")),
        chunk(ev_completed_with_tokens(
            "resp-compact",
            /*total_tokens*/ 50,
        )),
    ];

    let steered_follow_up_chunks = vec![
        chunk(ev_response_created("resp-steered")),
        chunk(ev_message_item_done(
            "msg-steered",
            "processed steered prompt",
        )),
        chunk(ev_completed_with_tokens(
            "resp-steered",
            /*total_tokens*/ 70,
        )),
    ];

    let (server, _completions) = start_streaming_sse_server(vec![
        first_chunks,
        pre_compact_handoff_chunks(),
        compact_chunks,
        steered_follow_up_chunks,
    ])
    .await;

    let codex = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config.features.disable(Feature::InstantInterrupt).unwrap();
            config.model_provider.name = "OpenAI (test)".to_string();
            config.model_provider.supports_websockets = false;
            config.model_auto_compact_token_limit = Some(200);
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build streaming Codex test session")
        .codex;

    submit_user_input(&codex, "first prompt").await;
    wait_for_agent_message(&codex, "first answer").await;
    steer_user_input(&codex, "second prompt").await;
    let _ = gate_first_completed_tx.send(());

    wait_for_agent_message(&codex, "processed steered prompt").await;
    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 4);

    let compact_body: Value = from_slice(&requests[2]).expect("parse compact request");
    let steered_body: Value = from_slice(&requests[3]).expect("parse steered request");

    let compact_user_texts = message_input_texts(&compact_body, "user");
    assert!(
        !compact_user_texts
            .iter()
            .any(|text| text == "second prompt"),
        "steered input should not be included in the compaction request"
    );

    let steered_user_texts = message_input_texts(&steered_body, "user");
    assert!(
        steered_user_texts
            .iter()
            .any(|text| text == "second prompt"),
        "steered input should follow compaction without an empty resume request when the model was already done"
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steered_user_input_precedes_continuation_when_tool_output_triggers_compact() {
    let (gate_first_completed_tx, gate_first_completed_rx) = oneshot::channel();

    let large_output_command = if cfg!(windows) {
        "[Console]::Out.Write([string]::new([char]'0', 4000))"
    } else {
        "printf '%04000d' 0"
    };
    let large_output_args = json!({
        "cmd": large_output_command,
        "login": false,
        "yield_time_ms": 2000,
    })
    .to_string();

    let first_chunks = vec![
        chunk(ev_response_created("resp-1")),
        chunk(ev_function_call(
            "call-1",
            "exec_command",
            &large_output_args,
        )),
        gated_chunk(
            gate_first_completed_rx,
            vec![ev_completed_with_tokens(
                "resp-1", /*total_tokens*/ 100,
            )],
        ),
    ];

    let compact_chunks = vec![
        chunk(ev_response_created("resp-compact")),
        chunk(ev_message_item_done("msg-compact", "TOOL_OUTPUT_SUMMARY")),
        chunk(ev_completed_with_tokens(
            "resp-compact",
            /*total_tokens*/ 50,
        )),
    ];

    let steered_follow_up_chunks = vec![
        chunk(ev_response_created("resp-steered")),
        chunk(ev_message_item_done(
            "msg-steered",
            "processed steered prompt",
        )),
        chunk(ev_completed_with_tokens(
            "resp-steered",
            /*total_tokens*/ 70,
        )),
    ];

    let (server, _completions) = start_streaming_sse_server(vec![
        first_chunks,
        pre_compact_handoff_chunks(),
        compact_chunks,
        steered_follow_up_chunks,
    ])
    .await;

    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(|config| {
            config.features.disable(Feature::InstantInterrupt).unwrap();
            config.model_provider.name = "OpenAI (test)".to_string();
            config.model_provider.supports_websockets = false;
            config.model_auto_compact_token_limit = Some(200);
        })
        .build_with_streaming_server(&server)
        .await
        .expect("build streaming Codex test session");
    let codex = test.codex.clone();

    submit_danger_full_access_user_turn(&test, "first prompt").await;
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&codex, |event| {
            matches!(event, EventMsg::ExecCommandEnd(end)
            if end.call_id == "call-1" && end.exit_code == 0 && end.aggregated_output.len() >= 4000)
        }),
    )
    .await
    .expect("the admitted command should complete before steering");
    steer_user_input(&codex, "second prompt").await;
    let _ = gate_first_completed_tx.send(());

    wait_for_turn_complete(&codex).await;

    let requests = server.requests().await;
    assert_eq!(requests.len(), 4);

    let compact_body: Value = from_slice(&requests[2]).expect("parse compact request");
    let steered_body: Value = from_slice(&requests[3]).expect("parse post-compact request");

    let compact_user_texts = message_input_texts(&compact_body, "user");
    assert!(
        !compact_user_texts
            .iter()
            .any(|text| text == "second prompt"),
        "steered input should not be included in the compaction request"
    );

    let steered_user_texts = message_input_texts(&steered_body, "user");
    assert!(
        steered_user_texts
            .iter()
            .any(|text| text == "second prompt"),
        "steered input should be recorded on the first ordinary request after compaction"
    );

    server.shutdown().await;
}
