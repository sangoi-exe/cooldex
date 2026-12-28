use super::attachment_admission::CAPTION;
use super::attachment_admission::PHOTO;
use super::attachment_admission::attachment_test;
use super::attachment_admission::photo_request;
use super::*;
use codex_core::UserMessageAdmission;
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_protocol::AgentPath;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputMode;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed_with_tokens;
use core_test_support::responses::ev_reasoning_item;
use core_test_support::responses::mount_pre_compact_handoff_once;
use core_test_support::responses::sse_failed;
use core_test_support::wait_for_successful_turn;
use pretty_assertions::assert_eq;
use test_case::test_case;

const SUMMARY: &str = "Summarize the dispatched prefix.";
const MAIL: &str = "queued before the photo opener";

fn window_test(remote: bool) -> TestCodexBuilder {
    attachment_test()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(move |config| {
            config.model_context_window = None;
            config.model_auto_compact_token_limit = Some(90_000);
            config.model_auto_compact_token_limit_scope = AutoCompactTokenLimitScope::Total;
            config.model_post_turn_compact_threshold_percent = 0;
            config.token_budget = None;
            for feature in [
                Feature::TokenBudget,
                Feature::AsyncCompaction,
                Feature::IncrementalTools,
                Feature::IncrementalExecTools,
            ] {
                config
                    .features
                    .disable(feature)
                    .expect("foreground direct tools");
            }
            config.model_provider.name = if remote {
                "OpenAI"
            } else {
                "Local compaction test"
            }
            .into();
            config.compact_prompt = Some(SUMMARY.into());
            for model in &mut config.model_catalog.as_mut().expect("test models").models {
                model.use_responses_lite = false;
                model.tool_mode = Some(ToolMode::Direct);
                model.context_window = Some(if model.slug == MODEL_C {
                    75_000
                } else {
                    100_000
                });
                model.effective_context_window_percent = 80;
            }
        })
}

fn seed(usage: i64) -> String {
    sse(vec![
        ev_response_created("seed"),
        ev_assistant_message("previous", "Dispatched answer."),
        ev_completed_with_tokens("seed", usage),
    ])
}

fn summary() -> String {
    sse(vec![
        ev_assistant_message("summary", "Short summary."),
        ev_completed("compact"),
    ])
}

async fn open_photo(thread: &CodexThread) {
    let UserMessageRouting::Pending(receipt) = thread
        .submit_user_input_for_recording(
            photo_request(),
            TurnInputMode::StartIfIdle,
            Some(UserMessageAttachment::Image),
        )
        .await
        .expect("route fresh photo")
    else {
        panic!("photo was not submitted")
    };
    assert!(matches!(
        receipt.await.expect("record photo"),
        UserMessageAdmission::Started { .. }
    ));
}

async fn expect_failure(
    thread: &CodexThread,
    expected: CodexErrorInfo,
    remote: bool,
    full_window: Option<i64>,
) {
    let mut errors = Vec::new();
    let mut usage = None;
    wait_for_event(thread, |event| {
        match event {
            EventMsg::TokenCount(count) => {
                if let Some(info) = &count.info {
                    usage = Some((
                        info.model_context_window,
                        info.total_token_usage.total_tokens,
                    ));
                }
            }
            EventMsg::Error(error) => errors.push(error.clone()),
            EventMsg::TurnComplete(done) => {
                assert_eq!(errors.len(), 1);
                assert_eq!(done.error.as_ref(), errors.first());
                assert_eq!(done.last_agent_message, None);
                return true;
            }
            EventMsg::TurnAborted(_) => panic!("expected terminal failure, not cancellation"),
            _ => {}
        }
        false
    })
    .await;
    assert_eq!(errors[0].codex_error_info, Some(expected));
    if remote {
        assert!(
            errors[0]
                .message
                .contains("Error running remote compact task")
        );
    }
    if let Some(window) = full_window {
        assert_eq!(usage, Some((Some(window), window)));
    }
}

#[test_case(false; "small_visible_catalog_fits")]
#[test_case(true; "visible_catalog_exhausts_window")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn photo_window_includes_visible_catalog(large: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        vec![seed(100), summary(), sse_completed("unexpected")],
    )
    .await;
    let test = window_test(false).build_with_auto_env(&server).await?;
    let description = "catalog payload ".repeat(if large { 22_000 } else { 1 });
    let thread = test
        .thread_manager
        .start_thread(StartThreadOptions {
            dynamic_tools: vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "visible_catalog_probe".into(),
                description: description.clone(),
                input_schema: json!({"type": "object", "properties": {}}),
                defer_loading: false,
            })],
            ..StartThreadOptions::new(test.config.clone())
        })
        .await?
        .thread;
    thread
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "seed".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    wait_for_successful_turn(&thread).await;
    open_photo(&thread).await;
    if large {
        expect_failure(
            &thread,
            CodexErrorInfo::ContextWindowExceeded,
            false,
            Some(80_000),
        )
        .await;
    } else {
        wait_for_successful_turn(&thread).await;
    }
    let requests = responses.requests();
    let [initial, next] = requests.as_slice() else {
        panic!("expected seed and exactly one follow-up")
    };
    assert!(
        initial.body_json()["tools"]
            .as_array()
            .expect("visible tools")
            .iter()
            .any(|tool| tool["name"] == "visible_catalog_probe"
                && tool["description"] == description)
    );
    assert!(
        !initial.body_json()["input"]
            .to_string()
            .contains("catalog payload")
    );
    assert_eq!(next.body_contains_text(SUMMARY), large);
    assert_eq!(next.body_contains_text(PHOTO), !large);
    assert_eq!(next.body_contains_text(CAPTION), !large);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_protected_photo_fills_consuming_model_window_once() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        vec![
            paused_response("seed", "before-photo"),
            summary(),
            sse_completed("unexpected"),
        ],
    )
    .await;
    let test = window_test(false).build_with_auto_env(&server).await?;
    let thread = &test.codex;
    let paused = start_paused_turn(thread).await?;
    apply_turn_settings(
        thread,
        &paused.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_C.into()),
            ..Default::default()
        },
    )
    .await?;
    let mut request = photo_request();
    let TurnInput::UserInput { content, .. } = &mut request.input else {
        unreachable!()
    };
    content.push(UserInput::Text {
        text: "oversized ".repeat(25_000),
        text_elements: Vec::new(),
    });
    let UserMessageRouting::Pending(receipt) = thread
        .submit_user_input_for_recording(
            request,
            TurnInputMode::Steer {
                expected_turn_id: paused.turn_id.clone(),
            },
            Some(UserMessageAttachment::Image),
        )
        .await
        .expect("steer paused turn")
    else {
        panic!("photo was not submitted")
    };
    answer_paused_turn(thread, &paused.turn_id).await?;
    assert_eq!(
        receipt.await.expect("record photo"),
        UserMessageAdmission::Steered {
            turn_id: paused.turn_id
        }
    );
    expect_failure(
        thread,
        CodexErrorInfo::ContextWindowExceeded,
        false,
        Some(60_000),
    )
    .await;
    let requests = responses.requests();
    let [initial, compact] = requests.as_slice() else {
        panic!("must not sample oversized rebuilt input")
    };
    assert_eq!(initial.body_json()["model"], MODEL_A);
    assert_eq!(compact.body_json()["model"], MODEL_C);
    assert!(compact.body_contains_text(SUMMARY));
    assert!(!compact.body_contains_text(CAPTION));
    assert!(!compact.body_contains_text(PHOTO));
    Ok(())
}

#[test_case(false; "local")]
#[test_case(true; "foreground_v2")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mandatory_photo_compaction_reports_one_failure(remote: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    // The caption fits the remaining 1,000 tokens at pre-turn. Only the recorded image crosses the limit.
    let responses = mount_sse_sequence(
        &server,
        vec![
            seed(79_000),
            sse_failed("compact", "insufficient_quota", "quota exhausted"),
            sse_completed("unexpected"),
        ],
    )
    .await;
    let test = window_test(remote).build_with_auto_env(&server).await?;
    test.submit_text_turn("seed").await?;
    open_photo(&test.codex).await;
    expect_failure(
        &test.codex,
        CodexErrorInfo::UsageLimitExceeded,
        remote,
        None,
    )
    .await;
    let requests = responses.requests();
    let [_, compact] = requests.as_slice() else {
        panic!("expected one mandatory compaction")
    };
    if remote {
        assert_eq!(compact.inputs_of_type("compaction_trigger").len(), 1);
    } else {
        assert!(compact.body_contains_text(SUMMARY));
    }
    assert!(!compact.body_contains_text(PHOTO));
    assert!(!compact.body_contains_text(CAPTION));
    Ok(())
}

#[test_case(false; "mail_waits_for_first_generation")]
#[test_case(true; "compact_stop_vetoes_mail_restart")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn photo_opener_keeps_mail_deferred_across_rollover(stop: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let handoff = mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("note", "Resume after maintenance."),
            ev_completed("handoff"),
        ]),
    )
    .await;
    let responses = mount_sse_sequence(
        &server,
        vec![
            seed(79_000),
            summary(),
            sse(vec![
                ev_response_created("first"),
                ev_reasoning_item("reasoning", &["thinking"], &[]),
                ev_completed("first"),
            ]),
            sse(vec![
                ev_assistant_message("answer", "All done."),
                ev_completed("last"),
            ]),
        ],
    )
    .await;
    let mut builder = window_test(false);
    if stop {
        builder = builder.with_pre_build_hook(|home| {
            let command = format!(r#"cat > '{}' && printf '%s\n' '{{"continue":false,"stopReason":"stop after compact"}}'"#, home.join("compact-start.json").display());
            let hooks = json!({"hooks": {"SessionStart": [{"matcher": "compact", "hooks": [{"type": "command", "command": command}]}]}});
            std::fs::write(home.join("hooks.json"), hooks.to_string()).expect("install stopping compact hook");
        });
    }
    let test = builder.build_with_auto_env(&server).await?;
    test.submit_text_turn("seed").await?;
    let thread = &test.codex;
    thread
        .submit(Op::InterAgentCommunication {
            communication: InterAgentCommunication::new(
                AgentPath::root().join("worker").expect("worker path"),
                AgentPath::root(),
                Vec::new(),
                MAIL.into(),
                /*trigger_turn*/ false,
            ),
            start_options: Default::default(),
        })
        .await?;
    thread.submit(Op::RealtimeConversationListVoices).await?;
    wait_for_event(thread, |event| {
        matches!(event, EventMsg::RealtimeConversationListVoicesResponse(_))
    })
    .await;
    open_photo(thread).await;
    wait_for_successful_turn(thread).await;
    let requests = responses.requests();
    let [_, compact, ordinary @ ..] = requests.as_slice() else {
        panic!("missing opening rollover")
    };
    assert!(compact.body_contains_text(SUMMARY));
    for maintenance in [&handoff.single_request(), compact] {
        assert!(!maintenance.body_contains_text(MAIL));
        assert!(!maintenance.body_contains_text(PHOTO));
        assert!(!maintenance.body_contains_text(CAPTION));
    }
    if stop {
        let hook: Value = serde_json::from_slice(&std::fs::read(
            test.codex_home_path().join("compact-start.json"),
        )?)?;
        assert_eq!(hook["source"], "compact");
        assert!(
            ordinary.is_empty(),
            "stopped opener must not restart for mail"
        );
    } else {
        let [first, second] = ordinary else {
            panic!("expected opener then eligible mail generation")
        };
        assert!(first.body_contains_text(PHOTO));
        assert!(first.body_contains_text(CAPTION));
        assert!(!first.body_contains_text(MAIL));
        let mail = second.inputs_of_type("agent_message");
        assert_eq!(mail.len(), 1);
        assert_eq!(
            mail[0]["content"],
            json!([{"type":"input_text","text":MAIL}])
        );
    }
    Ok(())
}
