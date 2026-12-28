//! Unsent input and delayed Code Mode output across the first consuming request.

use super::*;
use codex_core::InputWaitOutcome;
use core_test_support::responses::user_message_item;
use pretty_assertions::assert_eq;
use std::time::Duration;
use test_case::test_case;
use tokio::sync::Notify;

const SUMMARY_PROMPT: &str = "Summarize only dispatched messages.";
const NOTE: &str = "Resume the interrupted conversation.";

fn smaller_photo_model() -> TestCodexBuilder {
    gated_request()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_context_window = None;
            config.model_auto_compact_token_limit = Some(220_000);
            config.model_auto_compact_token_limit_scope = AutoCompactTokenLimitScope::Total;
            config
                .features
                .disable(Feature::TokenBudget)
                .expect("use local summary");
            config.model_provider.name = "Local compaction test".into();
            config.compact_prompt = Some(SUMMARY_PROMPT.into());
            for model in &mut config.model_catalog.as_mut().expect("test models").models {
                model.use_responses_lite = false;
                model
                    .model_messages
                    .as_mut()
                    .expect("model messages")
                    .instructions_template = Some(format!("Instructions for {}.", model.slug));
                if model.slug == MODEL_A {
                    model.context_window = Some(208_000);
                    model.effective_context_window_percent = 95;
                }
            }
        })
}

async fn mount_suffix_handoff(
    server: &wiremock::MockServer,
) -> core_test_support::responses::ResponseMock {
    mount_pre_compact_handoff_once(
        server,
        sse(vec![
            ev_assistant_message("note", NOTE),
            ev_completed("handoff"),
        ]),
    )
    .await
}

fn assert_live_suffix(
    handoff: &ResponsesRequest,
    compact: &ResponsesRequest,
    receiving: &ResponsesRequest,
    live_text: &[&str],
) -> Vec<Value> {
    assert!(compact.body_contains_text(SUMMARY_PROMPT));
    for request in [handoff, compact] {
        assert!(request.message_input_image_urls("user").is_empty());
        for text in live_text {
            assert!(
                !request.body_contains_text(text),
                "maintenance received live input"
            );
        }
    }
    assert_eq!(receiving.body_json()["model"], MODEL_A);
    assert!(receiving.body_contains_text("Dispatched history summary"));
    assert_eq!(receiving.message_input_image_urls("user"), [PHOTO]);
    let developer = receiving.message_input_texts("developer").join("\n");
    assert_eq!(developer.matches("<model_switch>").count(), 1);
    assert_eq!(
        developer
            .matches(&format!("Instructions for {MODEL_A}."))
            .count(),
        1
    );
    let input = receiving.input();
    let note = continuation_note_index(&input, NOTE);
    assert!(
        input[..note].iter().any(|item| item["role"] == "developer"
            && item.to_string().contains("<post_compact_recovery>"))
    );
    let all_input = serde_json::to_string(&input).expect("serialize request input");
    let suffix = &input[note + 1..];
    let live = serde_json::to_string(suffix).expect("serialize live input");
    for (index, &text) in live_text.iter().enumerate() {
        assert_eq!(all_input.matches(text).count(), 1, "live input {index}");
        assert!(
            live.contains(text),
            "recovery must precede live input {index}"
        );
    }
    assert!(live.contains(PHOTO));
    suffix.to_vec()
}

#[derive(Clone, Copy)]
enum EarlierInput {
    Text,
    Notification,
    StandaloneOutput,
}

#[test_case(EarlierInput::Text; "text")]
#[test_case(EarlierInput::Notification; "notified input")]
#[test_case(EarlierInput::StandaloneOutput; "named standalone output")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skipped_input_precedes_later_photo_after_compaction(earlier: EarlierInput) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let handoff = mount_suffix_handoff(&server).await;
    let responses = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("initial"),
                pause_call("before-input"),
                ev_completed_with_tokens("initial", /*total_tokens*/ 198_500),
            ]),
            sse(vec![
                ev_assistant_message("summary", "Dispatched history summary"),
                ev_completed("compact"),
            ]),
            sse_completed("done"),
        ],
    )
    .await;
    let test = smaller_photo_model().build_with_auto_env(&server).await?;
    let thread = &test.codex;
    let paused = start_paused_turn(thread).await?;
    let home = test.codex_home_path();
    let hold = home.join("hold-request");
    std::fs::write(&hold, "")?;
    match earlier {
        EarlierInput::Text => steer_text(thread, &paused.turn_id).await?,
        EarlierInput::Notification => {
            let mut omitted = user_message_item("not in model history");
            let ResponseItem::Message { role, .. } = &mut omitted else {
                unreachable!()
            };
            *role = "system".into();
            thread
                .inject_if_running(vec![omitted, user_message_item(TEXT)])
                .await
                .expect("notify active turn");
        }
        EarlierInput::StandaloneOutput => {
            let output = serde_json::from_value(json!({
                "type": "function_call_output", "name": "inspection", "namespace": "example", "output": TEXT
            }))?;
            let request = TurnInputRequest::new(TurnInput::ResponseItem(output));
            let submission = thread
                .start_or_steer_turn(request)
                .await
                .expect("submit standalone output");
            assert!(matches!(
                submission,
                codex_core::TurnInputSubmission::Steered { turn_id, .. } if turn_id == paused.turn_id
            ));
        }
    }
    answer_paused_turn(thread, &paused.turn_id).await?;
    let pre = wait_for_hook_inputs(home, "PreModelRequest", /*count*/ 1).await?;
    assert_eq!(pre[0]["model"], MODEL_B);
    apply_turn_settings(
        thread,
        &paused.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_A.into()),
            ..Default::default()
        },
    )
    .await?;
    let UserMessageRouting::Pending(receipt) = thread
        .submit_user_input_for_recording(
            photo_request(),
            TurnInputMode::Steer {
                expected_turn_id: paused.turn_id.clone(),
            },
            Some(UserMessageAttachment::Image),
        )
        .await
        .expect("route photo")
    else {
        panic!("photo must steer the held turn");
    };
    assert_eq!(responses.requests().len(), 1);
    std::fs::remove_file(hold)?;
    assert_eq!(
        receipt.await.expect("record photo"),
        UserMessageAdmission::Steered {
            turn_id: paused.turn_id
        }
    );
    wait_for_successful_turn(thread).await;

    let requests = responses.requests();
    let [initial, compact, receiving] = requests.as_slice() else {
        panic!("expected exactly one summary before delivery");
    };
    assert_eq!(initial.body_json()["model"], MODEL_B);
    assert!(initial.body_contains_text(&format!("Instructions for {MODEL_B}.")));
    let suffix = assert_live_suffix(
        &handoff.single_request(),
        compact,
        receiving,
        &[TEXT, CAPTION],
    );
    let first = suffix
        .iter()
        .position(|item| match earlier {
            EarlierInput::Text | EarlierInput::Notification => {
                item["role"] == "user" && item["content"][0]["text"] == TEXT
            }
            EarlierInput::StandaloneOutput => {
                item["type"] == "function_call_output"
                    && item["name"] == "inspection"
                    && item["namespace"] == "example"
                    && item["output"] == TEXT
            }
        })
        .expect("original input kind and content");
    assert!(suffix[first + 1..].iter().any(|item| item["role"] == "user"
        && item["content"][0]["image_url"] == PHOTO
        && item["content"][1]["text"] == CAPTION));
    Ok(())
}

#[derive(Clone)]
struct NotificationGate(Arc<Notify>);

impl ToolContributor for NotificationGate {
    fn tools(
        &self,
        _session_store: &ExtensionData,
        _thread_store: &ExtensionData,
    ) -> Vec<Arc<dyn for<'call> ToolExecutor<ToolCall<'call>>>> {
        vec![Arc::new(self.clone())]
    }
}

impl<'call> ToolExecutor<ToolCall<'call>> for NotificationGate {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("hold_notification")
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::Function(codex_tools::ResponsesApiTool {
            name: "hold_notification".into(),
            description: "Hold the background cell until the photo has been recorded.".into(),
            strict: false,
            parameters: codex_tools::JsonSchema::default(),
            output_schema: None,
            defer_loading: None,
        })
    }

    fn handle<'a>(&'a self, _call: ToolCall<'call>) -> ToolExecutorFuture<'a>
    where
        'call: 'a,
    {
        Box::pin(async move {
            self.0.notified().await;
            Ok(Box::new(JsonToolOutput::new(json!({"released": true}))) as Box<dyn ToolOutput>)
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NotificationTiming {
    Queued,
    Recorded,
    AfterReplacement,
}

async fn observe_notification_ack(
    builder: TestCodexBuilder,
    acknowledged: Arc<Notify>,
) -> Result<(TestCodexBuilder, tokio::process::Child)> {
    use codex_code_mode::GrpcCodeModeSessionProvider;
    use http_body_util::BodyExt;
    use tonic::body::Body;
    use tonic::codegen::http::Request;
    use tower::ServiceExt;
    use tower::service_fn;

    let (host, channel) = crate::suite::code_mode::local_host_channel().await?;
    let transport = service_fn(move |request: Request<Body>| {
        let channel = channel.clone();
        let acknowledged = Arc::clone(&acknowledged);
        async move {
            let is_ack =
                request.uri().path() == "/codex.code_mode.v1.CodeModeHost/AcknowledgeNotification";
            let response = channel
                .oneshot(request)
                .await
                .map_err(|error| tonic::Status::unavailable(error.to_string()))?;
            if !is_ack {
                return Ok::<_, tonic::Status>(response);
            }
            // A request or HTTP 200 alone does not prove the host returned credit.
            Ok(response.map(|body| {
                Body::new(body.map_frame(move |frame| {
                    if frame
                        .trailers_ref()
                        .and_then(|trailers| trailers.get("grpc-status"))
                        .is_some_and(|status| status == "0")
                    {
                        acknowledged.notify_one();
                    }
                    frame
                }))
            }))
        }
    });
    let provider = GrpcCodeModeSessionProvider::with_transport(transport);
    let builder = builder
        .with_config(|config| {
            config
                .features
                .disable(Feature::CodeModeHost)
                .expect("use the observed host");
        })
        .with_thread_manager(move |manager| {
            manager.with_code_mode_session_provider(Arc::new(provider))
        });
    Ok((builder, host))
}

#[test_case(NotificationTiming::Queued; "queued_at_soft_limit")]
#[test_case(NotificationTiming::Recorded; "recorded_at_hard_limit")]
#[test_case(NotificationTiming::AfterReplacement; "emitted_after_replacement")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_exec_notification_keeps_its_call_across_photo_compaction(
    timing: NotificationTiming,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    const CALL: &str = "background-exec ";
    const RESULT: &str = "delayed inspection result";
    let server = start_mock_server().await;
    let handoff = mount_suffix_handoff(&server).await;
    // A rolls over after an interrupted attempt at 187,200 tokens. At 197,600
    // it must compact before the first photo request even reaches its hook.
    let pause_usage = match timing {
        NotificationTiming::Recorded => 180_000,
        NotificationTiming::Queued => 190_000,
        NotificationTiming::AfterReplacement => 198_500,
    };
    let responses = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("yield"),
                ev_custom_tool_call(
                    CALL,
                    "exec",
                    r#"// @exec: {"yield_time_ms": 1}
await tools.hold_notification({});
notify("delayed " + "inspection result");"#,
                ),
                ev_completed("yield"),
            ]),
            sse(vec![
                ev_response_created("pause"),
                pause_call("before-photo"),
                ev_completed_with_tokens("pause", pause_usage),
            ]),
            sse(vec![
                ev_assistant_message("summary", "Dispatched history summary"),
                ev_completed("compact"),
            ]),
            sse_completed("done"),
        ],
    )
    .await;
    let release = Arc::new(Notify::new());
    let mut extensions = ExtensionRegistryBuilder::<Config>::new();
    extensions.tool_contributor(Arc::new(NotificationGate(Arc::clone(&release))));
    let late = timing == NotificationTiming::AfterReplacement;
    let builder = smaller_photo_model()
        .with_extensions(Arc::new(extensions.build()))
        .with_config(move |config| {
            config
                .features
                .enable(Feature::CodeMode)
                .expect("enable exec");
            for model in &mut config.model_catalog.as_mut().expect("test models").models {
                model.tool_mode = Some(if late && model.slug == MODEL_A {
                    ToolMode::Direct
                } else {
                    ToolMode::CodeMode
                });
            }
        });
    let acknowledged = Arc::new(Notify::new());
    let (mut builder, _host) = if late {
        let (builder, host) = observe_notification_ack(builder, Arc::clone(&acknowledged)).await?;
        (builder, Some(host))
    } else {
        (builder, None)
    };
    let test = builder.build_with_auto_env(&server).await?;
    let thread = &test.codex;
    let paused = start_paused_turn(thread).await?;
    let requests = responses.requests();
    let [_, before_photo] = requests.as_slice() else {
        panic!("expected the pause after exec yielded");
    };
    let (output, _) = before_photo
        .custom_tool_call_output_content_and_success(CALL)
        .expect("exec result");
    assert!(
        output
            .expect("cell output")
            .starts_with("Script running with cell ID ")
    );
    apply_turn_settings(
        thread,
        &paused.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_A.into()),
            ..Default::default()
        },
    )
    .await?;
    let home = test.codex_home_path();
    let hold = home.join("hold-request");
    std::fs::write(&hold, "")?;
    let UserMessageRouting::Pending(receipt) = thread
        .submit_user_input_for_recording(
            photo_request(),
            TurnInputMode::Steer {
                expected_turn_id: paused.turn_id.clone(),
            },
            Some(UserMessageAttachment::Image),
        )
        .await
        .expect("route photo")
    else {
        panic!("photo must steer the paused turn");
    };
    answer_paused_turn(thread, &paused.turn_id).await?;
    assert_eq!(
        receipt.await.expect("record photo"),
        UserMessageAdmission::Steered {
            turn_id: paused.turn_id.clone()
        }
    );
    let pre = wait_for_hook_inputs(home, "PreModelRequest", /*count*/ 1).await?;
    assert_eq!(pre[0]["model"], MODEL_A);
    if late {
        let sent = responses.requests();
        assert_eq!(sent.len(), 3);
        assert!(sent[2].body_contains_text(SUMMARY_PROMPT));
        assert_eq!(handoff.requests().len(), 1);
    }
    release.notify_one();
    assert_eq!(
        thread
            .wait_for_input_activity(&paused.turn_id, Duration::from_secs(10))
            .await,
        InputWaitOutcome::Steered
    );
    let recorded_before_replacement = timing == NotificationTiming::Recorded;
    let text = format!(
        "Inspect the remaining material: {}",
        "x".repeat(if recorded_before_replacement {
            90_000
        } else {
            1
        })
    );
    let request = TurnInputRequest::user_input(vec![UserInput::Text {
        text: text.clone(),
        text_elements: Vec::new(),
    }]);
    assert_eq!(
        thread.steer_turn(request, paused.turn_id.clone()).await?,
        SteerSubmission::Steered {
            turn_id: paused.turn_id
        }
    );
    std::fs::remove_file(hold)?;
    wait_for_successful_turn(thread).await;

    let requests = responses.requests();
    let [_, _, compact, receiving] = requests.as_slice() else {
        panic!("expected only summary and generation after the pause");
    };
    if late {
        tokio::time::timeout(Duration::from_secs(10), acknowledged.notified())
            .await
            .expect("successful host acknowledgment before shutdown on Direct");
        let body = receiving.body_json();
        let tools = body["tools"].as_array().expect("Direct tools");
        assert!(tools.iter().any(|tool| tool["name"] == "hold_notification"));
        assert!(
            !tools
                .iter()
                .any(|tool| tool["name"] == "exec" || tool["name"] == "wait")
        );
    }
    let suffix = assert_live_suffix(
        &handoff.single_request(),
        compact,
        receiving,
        &[CAPTION, RESULT, &text],
    );
    let calls = receiving.inputs_of_type("custom_tool_call");
    assert_eq!(calls, before_photo.inputs_of_type("custom_tool_call"));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["call_id"], CALL);
    let input = receiving.input();
    let replies = receiving.inputs_of_type("custom_tool_call_output");
    let keep_yield = timing == NotificationTiming::Queued;
    assert_eq!(replies.len(), if keep_yield { 2 } else { 1 });
    if keep_yield {
        let yielded = before_photo.inputs_of_type("custom_tool_call_output");
        assert_eq!(&replies[..1], yielded.as_slice());
        assert!(input[..input.len() - suffix.len()].contains(&replies[0]));
    }
    let call = input
        .iter()
        .position(|item| item["type"] == "custom_tool_call")
        .expect("originating call");
    let result = suffix
        .iter()
        .position(|item| {
            item["type"] == "custom_tool_call_output"
                && item["call_id"] == CALL
                && item["name"] == "exec"
                && item["output"] == RESULT
        })
        .expect("paired notification");
    assert!(call < input.len() - suffix.len() + result);
    assert!(
        suffix[..result]
            .iter()
            .any(|item| item.to_string().contains(PHOTO))
    );
    assert!(
        suffix[result + 1..]
            .iter()
            .any(|item| item["content"][0]["text"] == text)
    );
    thread.shutdown_and_wait().await?;
    let path = thread.rollout_path().expect("rollout path");
    let history = codex_rollout::RolloutRecorder::get_rollout_history(&path).await?;
    let items = history.get_rollout_items();
    let (recorded, original) = items
        .iter()
        .enumerate()
        .find_map(|(index, item)| match item {
            RolloutItem::ResponseItem(envelope)
                if matches!(&envelope.item,
                    ResponseItem::CustomToolCallOutput { call_id, output, .. }
                        if call_id == CALL && output.text_content() == Some(RESULT)
                ) =>
            {
                Some((index, envelope))
            }
            _ => None,
        })
        .expect("recorded exec notification");
    assert!(
        original
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.history_truncation_token_limit.is_some())
    );
    let (installed, replacement) = items
        .iter()
        .enumerate()
        .find_map(|(index, item)| match item {
            RolloutItem::Compacted(checkpoint) => {
                Some((index, checkpoint.replacement_history.as_ref()?))
            }
            _ => None,
        })
        .expect("installed replacement");
    assert_eq!(recorded < installed, recorded_before_replacement);
    assert_eq!(replacement.contains(original), recorded_before_replacement);
    let mut raw_calls = items.iter().filter_map(|item| match item {
        RolloutItem::ResponseItem(envelope)
            if matches!(&envelope.item, ResponseItem::CustomToolCall { call_id, .. } if call_id == CALL) => Some(&envelope.item),
        _ => None,
    });
    let source = raw_calls.next().expect("recorded exec");
    assert!(raw_calls.next().is_none(), "must not record the exec twice");
    assert_eq!(
        original
            .metadata
            .as_ref()
            .unwrap()
            .exec_source_item_id
            .as_ref(),
        source.id()
    );
    assert!(!receiving.body_contains_text("exec_source_item_id"));
    assert_eq!(
        original
            .metadata
            .as_ref()
            .unwrap()
            .exec_notification_origin
            .as_deref(),
        late.then_some(source)
    );
    if late {
        assert!(!replacement.iter().any(|entry| &entry.item == source));
        let resumed_server = start_mock_server().await;
        let resumed_request = mount_sse_once(&resumed_server, sse_completed("resumed")).await;
        let resumed = smaller_photo_model()
            .with_model(MODEL_A)
            .resume(&resumed_server, test.home.clone(), path)
            .await?;
        resumed.submit_text_turn("check the late result").await?;
        resumed.codex.shutdown_and_wait().await?;
        let request = resumed_request.single_request();
        assert_eq!(request.inputs_of_type("custom_tool_call"), calls);
        assert_eq!(request.inputs_of_type("custom_tool_call_output"), replies);
        assert!(!request.body_contains_text("exec_notification_origin"));
    }
    Ok(())
}
