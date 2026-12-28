use super::attachment_admission::CAPTION;
use super::attachment_admission::PHOTO;
use super::attachment_admission::attachment_test;
use super::attachment_admission::photo_request;
use super::*;
use codex_core::StartIfIdleSubmission;
use codex_core::SteerSubmission;
use codex_core::UserMessageAdmission;
use codex_core::UserMessageAdmissionError;
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_protocol::AgentPath;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputMode;
use core_test_support::ThreadIdle;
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
    let next = if large {
        summary()
    } else {
        sse_completed("answer")
    };
    let responses = mount_sse_sequence(&server, vec![seed(100), next]).await;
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
        vec![paused_response("seed", "before-photo"), summary()],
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

const FOLLOW_UP: &str = "second deferred update";

fn mail_test() -> TestCodexBuilder {
    let mut registry = ExtensionRegistryBuilder::new();
    registry.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    window_test(false)
        .with_extensions(Arc::new(registry.build()))
        .with_config(|config| {
            config
                .features
                .disable(Feature::WakeOnAgentMessages)
                .unwrap();
        })
}

async fn queue_start_mail(thread: &CodexThread) -> Result<()> {
    for text in [MAIL, FOLLOW_UP] {
        thread
            .submit(Op::InterAgentCommunication {
                communication: InterAgentCommunication::new(
                    AgentPath::root().join("worker").expect("worker path"),
                    AgentPath::root(),
                    Vec::new(),
                    text.into(),
                    /*trigger_turn*/ false,
                ),
                start_options: Default::default(),
            })
            .await?;
    }
    thread
        .update_thread_settings(ThreadSettingsOverrides::default())
        .await?;
    Ok(())
}

fn delivery_responses() -> [String; 2] {
    [
        sse(vec![
            ev_response_created("first"),
            ev_reasoning_item("reasoning", &["thinking"], &[]),
            ev_completed("first"),
        ]),
        sse(vec![
            ev_assistant_message("answer", "All done."),
            ev_completed("last"),
        ]),
    ]
}

fn assert_photo_then_mail(requests: &[ResponsesRequest]) {
    assert_deferred_mail(requests);
    let first = &requests[0];
    assert_eq!(first.message_input_image_urls("user"), [PHOTO]);
    assert_eq!(
        first
            .message_input_texts("user")
            .iter()
            .filter(|text| text.as_str() == CAPTION)
            .count(),
        1
    );
}

fn assert_deferred_mail(requests: &[ResponsesRequest]) {
    let [first, second] = requests else {
        panic!("expected opener then eligible mail generation")
    };
    assert!(first.inputs_of_type("agent_message").is_empty());
    let mail = second.inputs_of_type("agent_message");
    assert_eq!(mail.len(), 2);
    for (item, text) in mail.iter().zip([MAIL, FOLLOW_UP]) {
        assert_eq!(item["author"], "/root/worker");
        assert_eq!(item["content"], json!([{"type":"input_text","text":text}]));
    }
}

fn assert_maintenance(request: &ResponsesRequest) {
    for text in [MAIL, FOLLOW_UP, PHOTO, CAPTION] {
        assert!(!request.body_contains_text(text));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Opener {
    Continue,
    Stop,
    Fail,
}

#[test_case(Opener::Continue; "mail_waits_for_first_generation")]
#[test_case(Opener::Stop; "compact_stop_vetoes_mail_restart")]
#[test_case(Opener::Fail; "compact_failure_preserves_mail")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn photo_opener_keeps_mail_deferred_across_rollover(outcome: Opener) -> Result<()> {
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
    let mut bodies = vec![
        seed(79_000),
        if outcome == Opener::Fail {
            sse_failed("compact", "insufficient_quota", "quota exhausted")
        } else {
            summary()
        },
    ];
    if outcome != Opener::Continue {
        bodies.push(summary());
    }
    bodies.extend(delivery_responses());
    let responses = mount_sse_sequence(&server, bodies).await;
    let mut builder = mail_test();
    if outcome == Opener::Stop {
        builder = builder.with_config(trust_discovered_hooks).with_pre_build_hook(|home| {
            let command = format!(r#"input=$(cat)
if test ! -e '{path}'; then
    printf '%s\n' "$input" > '{path}'
    printf '%s\n' '{{"continue":false,"stopReason":"stop after compact"}}'
fi"#, path = home.join("compact-start.json").display());
            let hooks = json!({"hooks": {"SessionStart": [{"matcher": "compact", "hooks": [{"type": "command", "command": command}]}]}});
            std::fs::write(home.join("hooks.json"), hooks.to_string()).expect("install stopping compact hook");
        });
    }
    let test = builder.build_with_auto_env(&server).await?;
    let thread = &test.codex;
    test.submit_text_turn("seed").await?;
    ThreadIdle::wait(thread).await;
    queue_start_mail(thread).await?;
    open_photo(thread).await;
    if outcome == Opener::Fail {
        expect_failure(thread, CodexErrorInfo::UsageLimitExceeded, false, None).await;
    } else {
        wait_for_successful_turn(thread).await;
    }
    ThreadIdle::wait(thread).await;
    let requests = responses.requests();
    let [_, compact, ordinary @ ..] = requests.as_slice() else {
        panic!("missing opening rollover")
    };
    assert!(compact.body_contains_text(SUMMARY));
    assert_maintenance(&handoff.single_request());
    assert_maintenance(compact);
    if outcome == Opener::Continue {
        assert_photo_then_mail(ordinary);
        return Ok(());
    }
    if outcome == Opener::Stop {
        let hook: Value = serde_json::from_slice(&std::fs::read(
            test.codex_home_path().join("compact-start.json"),
        )?)?;
        assert_eq!(hook["source"], "compact");
    }
    assert!(
        ordinary.is_empty(),
        "retired opener must not restart for mail"
    );
    thread.flush_rollout().await?;
    let history = thread.load_history(/*include_archived*/ false).await?;
    assert!(!history.items.iter().any(|item| matches!(
        item,
        RolloutItem::ResponseItem(response) if matches!(response.item, ResponseItem::AgentMessage { .. })
    )));
    let manual_handoff = mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("manual-note", "Manual maintenance."),
            ev_completed("manual-handoff"),
        ]),
    )
    .await;
    thread.submit(Op::Compact).await?;
    wait_for_successful_turn(thread).await;
    ThreadIdle::wait(thread).await;
    assert_maintenance(&manual_handoff.single_request());
    let requests = responses.requests();
    let [_, _, manual] = requests.as_slice() else {
        panic!("expected only a manual compact after retirement")
    };
    assert!(manual.body_contains_text(SUMMARY));
    assert_maintenance(manual);
    let StartIfIdleSubmission::Started { .. } = thread
        .start_turn_if_idle(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "fresh opener".into(),
            text_elements: Vec::new(),
        }]))
        .await?
    else {
        panic!("non-triggering mail reserved the next turn")
    };
    wait_for_successful_turn(thread).await;
    ThreadIdle::wait(thread).await;
    let requests = responses.requests();
    assert_photo_then_mail(&requests[3..]);
    assert!(requests[3].body_contains_text("fresh opener"));
    Ok(())
}

const REFUSED: &str = "blocked concurrent steer";

fn gated_photo_test(interrupt: bool) -> TestCodexBuilder {
    mail_test()
        .with_config(trust_discovered_hooks)
        .with_pre_build_hook(move |home| {
            let hold = |event: &str| {
                let command = format!(
                    r#"input=$(cat)
if test ! -e '{home}/release-{event}'; then
    printf '%s\n' "$input" > '{home}/{event}.jsonl'
    while test ! -e '{home}/release-{event}'; do sleep 0.02; done
fi"#,
                    home = home.display()
                );
                json!([{"hooks": [{"type": "command", "command": command, "async": false}]}])
            };
            let mut hooks = json!({"PreModelRequest": hold("PreModelRequest")});
            if interrupt {
                hooks["PostModelRequest"] = hold("PostModelRequest");
            } else {
                let block = format!(
                    r#"case "$(cat)" in
    *"{REFUSED}"*) printf '%s\n' '{{"decision":"block","reason":"refused steer"}}' ;;
esac"#
                );
                hooks["UserPromptSubmit"] =
                    json!([{"hooks": [{"type": "command", "command": block}]}]);
            }
            std::fs::write(home.join("hooks.json"), json!({"hooks": hooks}).to_string())
                .expect("install request and steer hooks");
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_steer_before_first_photo_dispatch_does_not_release_mail() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let responses = mount_sse_sequence(&server, delivery_responses().into()).await;
    let test = gated_photo_test(/*interrupt*/ false)
        .build_with_auto_env(&server)
        .await?;
    let thread = &test.codex;
    queue_start_mail(thread).await?;
    open_photo(thread).await;
    let home = test.codex_home_path();
    wait_for_hook_inputs(home, "PreModelRequest", /*count*/ 1).await?;
    assert!(responses.requests().is_empty());
    let routing = thread
        .submit_user_input_for_recording(
            TurnInputRequest::new(TurnInput::UserInput {
                client_id: Some("blocked-steer".into()),
                content: vec![UserInput::Text {
                    text: REFUSED.into(),
                    text_elements: Vec::new(),
                }],
            }),
            TurnInputMode::Steer {
                expected_turn_id: thread.installed_turn_id().await.expect("active opener"),
            },
            None,
        )
        .await;
    std::fs::write(home.join("release-PreModelRequest"), "")?;
    let UserMessageRouting::Pending(receipt) = routing.expect("route steer") else {
        panic!("expected a pending steer")
    };
    assert!(matches!(
        receipt.await,
        Err(UserMessageAdmissionError::RejectedByHook)
    ));
    wait_for_successful_turn(thread).await;
    ThreadIdle::wait(thread).await;
    let requests = responses.requests();
    assert_photo_then_mail(&requests);
    assert!(
        requests
            .iter()
            .all(|request| !request.body_contains_text(REFUSED))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_during_skipped_post_request_preserves_start_mail() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let responses = mount_sse_sequence(&server, delivery_responses().into()).await;
    let test = gated_photo_test(/*interrupt*/ true)
        .build_with_auto_env(&server)
        .await?;
    let thread = &test.codex;
    let home = test.codex_home_path();
    queue_start_mail(thread).await?;
    open_photo(thread).await;
    wait_for_hook_inputs(home, "PreModelRequest", /*count*/ 1).await?;
    let turn_id = thread.installed_turn_id().await.expect("active opener");
    let steer = TurnInputRequest::user_input(vec![UserInput::Text {
        text: "steer before dispatch".into(),
        text_elements: Vec::new(),
    }]);
    assert_eq!(
        thread.steer_turn(steer, turn_id.clone()).await?,
        SteerSubmission::Steered {
            turn_id: turn_id.clone(),
        }
    );
    std::fs::write(home.join("release-PreModelRequest"), "")?;
    let post = wait_for_hook_inputs(home, "PostModelRequest", /*count*/ 1).await?;
    assert_eq!(post[0]["status"], "cancelled");
    assert!(responses.requests().is_empty());
    thread.submit(Op::Interrupt).await?;
    wait_for_event(thread, |event| {
        matches!(event, EventMsg::TurnAborted(abort) if abort.turn_id.as_ref() == Some(&turn_id))
    })
    .await;
    std::fs::write(home.join("release-PostModelRequest"), "")?;
    thread.flush_rollout().await?;
    let history = thread.load_history(/*include_archived*/ false).await?;
    assert!(!history.items.iter().any(|item| matches!(
        item,
        RolloutItem::ResponseItem(response) if matches!(response.item, ResponseItem::AgentMessage { .. })
    )));
    assert!(responses.requests().is_empty());
    let StartIfIdleSubmission::Started { .. } = thread
        .start_turn_if_idle(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "fresh after interrupt".into(),
            text_elements: Vec::new(),
        }]))
        .await?
    else {
        panic!("reserved mail started a turn after interruption")
    };
    wait_for_successful_turn(thread).await;
    let requests = responses.requests();
    assert_deferred_mail(&requests);
    assert!(requests[0].body_contains_text("fresh after interrupt"));
    Ok(())
}
