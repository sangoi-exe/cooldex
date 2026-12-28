use super::*;
use codex_core::SteerSubmission;
use codex_core::UserMessageAdmission;
use codex_core::UserMessageAdmissionError;
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::models::ImageReference;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputMode;
use core_test_support::responses::continuation_note_index;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed_with_tokens;
use core_test_support::responses::mount_pre_compact_handoff_once;
use core_test_support::wait_for_successful_turn;
use pretty_assertions::assert_eq;
use test_case::test_case;

#[path = "attachment_injection.rs"]
mod injection;
#[path = "attachment_lite.rs"]
mod lite;
#[path = "attachment_resume.rs"]
mod resume;
#[path = "attachment_suffix.rs"]
mod suffix;

pub(super) const CAPTION: &str = "inspect the steered photo";
const TEXT: &str = "ordinary text steer";
const ANSWER: &str = "Examine the green folder first.";
pub(super) const PHOTO: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

pub(super) fn attachment_test() -> TestCodexBuilder {
    step_settings_test().with_config(|config| {
        for model in &mut config.model_catalog.as_mut().expect("test models").models {
            if model.slug == MODEL_B {
                model.input_modalities = vec![InputModality::Text];
            }
        }
    })
}

fn gated_prompt(prompt: &'static str) -> TestCodexBuilder {
    attachment_test()
        .with_config(trust_discovered_hooks)
        .with_pre_build_hook(move |home| {
            let command = format!(
                r#"input=$(cat)
case "$input" in
  *"{prompt}"*)
    printf '%s\n' "$input" > '{}'
    while test ! -e '{}'; do sleep 0.02; done ;;
esac"#,
                home.join("UserPromptSubmit.jsonl").display(),
                home.join("release-prompt").display(),
            );
            let hooks = json!({"hooks": {"UserPromptSubmit": [{"hooks": [
                {"type": "command", "command": command}
            ]}]}});
            std::fs::write(home.join("hooks.json"), hooks.to_string()).expect("write prompt hook");
        })
}

pub(super) fn photo_request() -> TurnInputRequest {
    TurnInputRequest::new(TurnInput::UserInput {
        client_id: Some("steered-photo".into()),
        content: vec![
            UserInput::Image {
                image: ImageReference::Inline {
                    image_url: PHOTO.into(),
                },
                detail: None,
            },
            UserInput::Text {
                text: CAPTION.into(),
                text_elements: Vec::new(),
            },
        ],
    })
}

async fn steer_text(thread: &CodexThread, turn_id: &str) -> Result<()> {
    let request = TurnInputRequest::user_input(vec![UserInput::Text {
        text: TEXT.into(),
        text_elements: Vec::new(),
    }]);
    assert_eq!(
        thread.steer_turn(request, turn_id.into()).await?,
        SteerSubmission::Steered {
            turn_id: turn_id.into(),
        }
    );
    Ok(())
}

#[test_case(false; "isolated photo")]
#[test_case(true; "second text steer before sampling")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steered_photo_keeps_checked_model_across_prompt_hook_switch(
    second_steer: bool,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        vec![
            paused_response("initial", "before-photo"),
            paused_response("receiving", "after-photo"),
            sse_completed("done"),
        ],
    )
    .await;
    let test = gated_prompt(CAPTION).build_with_auto_env(&server).await?;
    let thread = &test.codex;
    let paused = start_paused_turn(thread).await?;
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
    let home = test.codex_home_path();
    wait_for_hook_inputs(home, "UserPromptSubmit", /*count*/ 1).await?;
    apply_turn_settings(
        thread,
        &paused.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_B.into()),
            ..Default::default()
        },
    )
    .await?;
    if second_steer {
        steer_text(thread, &paused.turn_id).await?;
    }
    std::fs::write(home.join("release-prompt"), "")?;
    assert_eq!(
        receipt.await.expect("record photo"),
        UserMessageAdmission::Steered {
            turn_id: paused.turn_id.clone(),
        }
    );

    let next = wait_for_event_match(thread, |event| match event {
        EventMsg::RequestUserInput(request) => Some(request.clone()),
        _ => None,
    })
    .await;
    assert_eq!(next.turn_id, paused.turn_id);
    answer_paused_turn(thread, &next.turn_id).await?;
    wait_for_successful_turn(thread).await;

    let requests = responses.requests();
    let [initial, receiving, following] = requests.as_slice() else {
        panic!("expected three model requests, got {}", requests.len());
    };
    assert!(initial.message_input_image_urls("user").is_empty());
    assert_eq!(receiving.body_json()["model"], MODEL_A);
    assert_eq!(receiving.message_input_image_urls("user"), [PHOTO]);
    let texts = receiving.message_input_texts("user");
    assert_eq!(texts.iter().filter(|text| *text == CAPTION).count(), 1);
    assert_eq!(
        texts.iter().filter(|text| *text == TEXT).count(),
        usize::from(second_steer)
    );
    assert!(
        !texts
            .iter()
            .any(|text| text.contains("image content omitted"))
    );
    assert_eq!(following.body_json()["model"], MODEL_B);
    Ok(())
}

fn gated_request() -> TestCodexBuilder {
    attachment_test()
        .with_config(trust_discovered_hooks)
        .with_model(MODEL_B)
        .with_pre_build_hook(|home| {
            let command = format!(
                r#"input=$(cat)
if test -e '{home}/hold-request'; then
    printf '%s\n' "$input" > '{home}/PreModelRequest.jsonl'
    while test -e '{home}/hold-request'; do sleep 0.02; done
fi"#,
                home = home.display(),
            );
            let hooks = json!({"hooks": {"PreModelRequest": [{"hooks": [
                {"type": "command", "command": command}
            ]}]}});
            std::fs::write(home.join("hooks.json"), hooks.to_string()).expect("write request hook");
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rollover {
    Local,
    ForegroundV2,
    TokenBudget,
    ConsumingModelLimit,
}

#[test_case(Rollover::Local; "local")]
#[test_case(Rollover::ForegroundV2; "foreground v2")]
#[test_case(Rollover::TokenBudget; "token budget")]
#[test_case(Rollover::ConsumingModelLimit; "consuming model limit")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skipped_photo_survives_compaction_before_first_dispatch(rollover: Rollover) -> Result<()> {
    skip_if_no_network!(Ok(()));
    const COMPACT_PROMPT: &str = "Summarize the dispatched history.";
    let server = start_mock_server().await;
    let handoff = mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("note", "Continue after the pause."),
            ev_completed("handoff"),
        ]),
    )
    .await;
    let hard_limit = rollover == Rollover::ConsumingModelLimit;
    let mut bodies = vec![sse(vec![
        ev_response_created("initial"),
        pause_call("before-photo"),
        ev_completed_with_tokens("initial", /*total_tokens*/ 198_500),
    ])];
    if rollover != Rollover::TokenBudget {
        let summary = if rollover == Rollover::ForegroundV2 {
            json!({"type": "response.output_item.done", "item": {"type": "compaction", "encrypted_content": "encrypted-summary"}})
        } else {
            ev_assistant_message("summary", "Compacted history")
        };
        bodies.push(sse(vec![summary, ev_completed("compact")]));
    }
    bodies.push(sse_completed("done"));
    let responses = mount_sse_sequence(&server, bodies).await;
    let test = gated_request()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(move |config| {
            // The standard image estimate exceeds the 1,500-token soft margin. For
            // the hard case only A's usable window (197,600) is already exhausted.
            config.model_auto_compact_token_limit =
                Some(if hard_limit { 220_000 } else { 200_000 });
            config.model_auto_compact_token_limit_scope = AutoCompactTokenLimitScope::Total;
            if hard_limit {
                config.model_context_window = None;
                let model = config
                    .model_catalog
                    .as_mut()
                    .expect("test models")
                    .models
                    .iter_mut()
                    .find(|model| model.slug == MODEL_A)
                    .expect("consuming model");
                model.context_window = Some(208_000);
                model.effective_context_window_percent = 95;
            }
            config.token_budget = None;
            config
                .features
                .set_enabled(Feature::TokenBudget, rollover == Rollover::TokenBudget)
                .expect("select token-budget rollover");
            config
                .features
                .disable(Feature::AsyncCompaction)
                .expect("use foreground compaction");
            config.compact_prompt = Some(COMPACT_PROMPT.into());
            config.model_provider.name = if rollover == Rollover::ForegroundV2 {
                config
                    .features
                    .enable(Feature::ReasoningEffortOverride)
                    .unwrap();
                for model in &mut config.model_catalog.as_mut().expect("test models").models {
                    model.supports_reasoning_effort_updates = true;
                }
                "OpenAI"
            } else {
                "Local compaction test"
            }
            .into();
        })
        .build_with_auto_env(&server)
        .await?;
    let thread = &test.codex;
    let paused = start_paused_turn(thread).await?;
    apply_turn_settings(
        thread,
        &paused.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_A.into()),
            effort: (rollover == Rollover::ForegroundV2).then_some(Some(ReasoningEffort::High)),
            ..Default::default()
        },
    )
    .await?;
    let home = test.codex_home_path();
    let hold = home.join("hold-request");
    if !hard_limit {
        std::fs::write(&hold, "")?;
    }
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
    if !hard_limit {
        answer_paused_turn_with(thread, &paused.turn_id, ANSWER).await?;
        let pre = wait_for_hook_inputs(home, "PreModelRequest", /*count*/ 1).await?;
        assert_eq!(pre[0]["model"], MODEL_A);
    }
    apply_turn_settings(
        thread,
        &paused.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_B.into()),
            ..Default::default()
        },
    )
    .await?;
    if hard_limit {
        answer_paused_turn_with(thread, &paused.turn_id, ANSWER).await?;
    }
    assert_eq!(
        receipt.await.expect("record photo"),
        UserMessageAdmission::Steered {
            turn_id: paused.turn_id.clone(),
        }
    );
    if !hard_limit {
        if rollover == Rollover::Local {
            // Merge-safety anchor: these items are still together in the pending queue
            // when a later steer skips the held request and triggers maintenance.
            thread.inject_response_items(vec![
                serde_json::from_value(json!({
                    "type":"custom_tool_call", "name":"exec", "call_id":"injected", "input":"text(23)"
                }))?,
                serde_json::from_value(json!({
                    "type":"custom_tool_call_output", "name":"exec", "call_id":"injected", "output":"injected reply"
                }))?,
                serde_json::from_value(json!({
                    "type":"custom_tool_call", "namespace":"other", "name":"exec", "call_id":"other-exec", "input":"text(42)"
                }))?,
                serde_json::from_value(json!({
                    "type":"custom_tool_call_output", "name":"exec", "call_id":"other-exec", "output":"namespaced reply"
                }))?,
            ]).await?;
        }
        steer_text(thread, &paused.turn_id).await?;
        assert_eq!(responses.requests().len(), 1);
        std::fs::remove_file(hold)?;
    }
    wait_for_successful_turn(thread).await;

    let requests = responses.requests();
    let [initial, maintenance @ .., receiving] = requests.as_slice() else {
        panic!("expected initial and receiving requests");
    };
    assert_eq!(initial.body_json()["model"], MODEL_B);
    match (rollover, maintenance) {
        (Rollover::TokenBudget, []) => assert!(receiving.inputs_of_type("compaction").is_empty()),
        (Rollover::ForegroundV2, [compact]) => {
            assert_eq!(compact.inputs_of_type("compaction_trigger").len(), 1);
            assert_eq!(receiving.inputs_of_type("compaction").len(), 1);
            assert_eq!(receiving.body_json()["reasoning"]["effort"], "high");
            assert!(receiving.inputs_of_type("configuration_update").is_empty());
        }
        (Rollover::Local | Rollover::ConsumingModelLimit, [compact]) => {
            assert!(compact.body_contains_text(COMPACT_PROMPT));
            assert!(receiving.body_contains_text("Compacted history"));
        }
        _ => panic!(
            "unexpected maintenance request count: {}",
            maintenance.len()
        ),
    }
    for request in [initial, &handoff.single_request()]
        .into_iter()
        .chain(maintenance)
    {
        assert!(request.message_input_image_urls("user").is_empty());
        assert!(!request.body_contains_text(CAPTION));
        assert!(!request.body_contains_text(TEXT));
        assert!(!request.body_contains_text(ANSWER));
        assert!(!request.body_contains_text("before-photo"));
        assert!(!request.body_contains_text("injected reply"));
        assert!(!request.body_contains_text("namespaced reply"));
        for id in ["injected", "other-exec"] {
            assert!(!request.input().iter().any(|item| item["call_id"] == id));
        }
    }
    assert_eq!(receiving.body_json()["model"], MODEL_A);
    let note = assert_photo_after_note(
        receiving,
        [CAPTION].into_iter().chain((!hard_limit).then_some(TEXT)),
    )?;
    let input = receiving.input();
    let answer_items: Vec<_> = input
        .iter()
        .enumerate()
        .filter(|(_, item)| item["call_id"] == "before-photo")
        .collect();
    let [(question_index, question), (_, answer)] = answer_items.as_slice() else {
        panic!("expected exactly the question and its real answer")
    };
    assert!(*question_index > note);
    assert_eq!(question["type"], "function_call");
    assert_eq!(question["name"], "request_user_input");
    assert_eq!(answer["type"], "function_call_output");
    let payload = receiving
        .function_call_output_content_and_success("before-photo")
        .and_then(|(text, _)| text)
        .expect("serialized answer");
    assert_eq!(
        serde_json::from_str::<Value>(&payload)?["answers"]["continue"]["answers"],
        json!([ANSWER])
    );
    if rollover == Rollover::Local {
        thread.flush_rollout().await?;
        let history = thread.load_history(/*include_archived*/ false).await?;
        for (id, namespace, source, reply) in [
            ("injected", None, "text(23)", "injected reply"),
            ("other-exec", Some("other"), "text(42)", "namespaced reply"),
        ] {
            let injected: Vec<_> = input.iter().filter(|item| item["call_id"] == id).collect();
            let [call, result] = injected.as_slice() else {
                panic!("expected one injected pair for {id}")
            };
            assert_eq!(call["type"], "custom_tool_call");
            assert_eq!(call["name"], "exec");
            assert_eq!(call["namespace"].as_str(), namespace);
            assert_eq!(call["input"], source);
            assert_eq!(result["type"], "custom_tool_call_output");
            assert_eq!(result["output"], reply);
            // An executed call would record a generated result in addition to the supplied reply.
            let outputs: Vec<_> = history
                .items
                .iter()
                .filter_map(|item| {
                    let RolloutItem::ResponseItem(entry) = item else {
                        return None;
                    };
                    match &entry.item {
                        ResponseItem::CustomToolCallOutput {
                            call_id, output, ..
                        } if call_id == id => Some(output.text_content()),
                        _ => None,
                    }
                })
                .collect();
            assert_eq!(outputs, [Some(reply)]);
        }
    }
    let boundary = input[..note].last().expect("boundary before note");
    assert_eq!(boundary["role"], "developer");
    assert!(
        boundary["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("<post_compact_recovery>"))
    );
    if rollover == Rollover::TokenBudget {
        resume::assert_budget_recovery(&test).await?;
    }
    Ok(())
}

fn assert_photo_after_note(
    receiving: &ResponsesRequest,
    texts: impl IntoIterator<Item = &'static str>,
) -> Result<usize> {
    assert_eq!(receiving.message_input_image_urls("user"), [PHOTO]);
    let input = receiving.input();
    let note = continuation_note_index(&input, "Continue after the pause.");
    let mut unsent = input[note + 1..]
        .iter()
        .filter(|item| item["role"] == "user")
        .filter_map(|item| item["content"].as_array())
        .flatten();
    assert!(unsent.any(|part| part["image_url"] == PHOTO));
    let all_input = serde_json::to_string(&input)?;
    for expected in texts {
        assert!(unsent.any(|part| part["text"] == expected));
        assert_eq!(all_input.matches(expected).count(), 1);
    }
    Ok(note)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn photo_refused_until_recorded_text_only_document_is_dispatched() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        vec![
            paused_response("initial", "before-document"),
            paused_response("document", "after-document"),
            sse_completed("done"),
        ],
    )
    .await;
    let test = gated_request().build_with_auto_env(&server).await?;
    let thread = &test.codex;
    let paused = start_paused_turn(thread).await?;
    let home = test.codex_home_path();
    let hold = home.join("hold-request");
    std::fs::write(&hold, "")?;
    let path = test.cwd_path().join("document.txt");
    std::fs::write(&path, "synthetic document")?;
    let document = format!("Document: {}", path.display());
    let request = TurnInputRequest::new(TurnInput::UserInput {
        client_id: Some("steered-document".into()),
        content: vec![UserInput::Text {
            text: document.clone(),
            text_elements: Vec::new(),
        }],
    });
    let steer = TurnInputMode::Steer {
        expected_turn_id: paused.turn_id.clone(),
    };
    let UserMessageRouting::Pending(receipt) = thread
        .submit_user_input_for_recording(
            request,
            steer.clone(),
            Some(UserMessageAttachment::LocalDocument(path)),
        )
        .await
        .expect("route document")
    else {
        panic!("document must steer the paused turn");
    };
    answer_paused_turn(thread, &paused.turn_id).await?;
    let accepted = UserMessageAdmission::Steered {
        turn_id: paused.turn_id.clone(),
    };
    assert_eq!(receipt.await.expect("record document"), accepted);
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
    let refused = thread
        .submit_user_input_for_recording(
            photo_request(),
            steer.clone(),
            Some(UserMessageAttachment::Image),
        )
        .await;
    assert!(matches!(
        refused,
        Err(UserMessageAdmissionError::Admission(error))
            if matches!(error.details(), CodexErrorDetails::InvalidRequest(_))
    ));
    assert_eq!(responses.requests().len(), 1);
    std::fs::remove_file(hold)?;

    let next = wait_for_event_match(thread, |event| match event {
        EventMsg::RequestUserInput(request) => Some(request.clone()),
        _ => None,
    })
    .await;
    assert_eq!(next.turn_id, paused.turn_id);
    let UserMessageRouting::Pending(receipt) = thread
        .submit_user_input_for_recording(photo_request(), steer, Some(UserMessageAttachment::Image))
        .await
        .expect("route photo after document dispatch")
    else {
        panic!("photo must steer the same turn after document dispatch");
    };
    answer_paused_turn(thread, &next.turn_id).await?;
    assert_eq!(receipt.await.expect("record photo"), accepted);
    wait_for_successful_turn(thread).await;

    let requests = responses.requests();
    let [_, receiving, following] = requests.as_slice() else {
        panic!("expected three model requests, got {}", requests.len());
    };
    assert_eq!(receiving.body_json()["model"], MODEL_B);
    let texts = receiving.message_input_texts("user");
    assert_eq!(texts.iter().filter(|text| **text == document).count(), 1);
    assert!(!texts.iter().any(|text| text.contains(CAPTION)));
    assert!(receiving.message_input_image_urls("user").is_empty());
    assert_eq!(following.body_json()["model"], MODEL_A);
    assert_eq!(following.message_input_image_urls("user"), [PHOTO]);
    let texts = following.message_input_texts("user");
    assert_eq!(texts.iter().filter(|text| *text == CAPTION).count(), 1);
    Ok(())
}

#[test_case(false; "ordinary text alone")]
#[test_case(true; "ordinary text alongside refused photo")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_steer_uses_model_selected_after_prompt_hook(refuse_photo: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        vec![
            paused_response("initial", "before-text"),
            sse_completed("done"),
        ],
    )
    .await;
    let test = gated_prompt(TEXT)
        .with_model(MODEL_B)
        .build_with_auto_env(&server)
        .await?;
    let thread = &test.codex;
    let paused = start_paused_turn(thread).await?;
    steer_text(thread, &paused.turn_id).await?;
    if refuse_photo {
        let routing = thread
            .submit_user_input_for_recording(
                photo_request(),
                TurnInputMode::Steer {
                    expected_turn_id: paused.turn_id.clone(),
                },
                Some(UserMessageAttachment::Image),
            )
            .await;
        assert!(matches!(
            routing,
            Err(UserMessageAdmissionError::Admission(_))
        ));
    }
    answer_paused_turn(thread, &paused.turn_id).await?;
    let home = test.codex_home_path();
    wait_for_hook_inputs(home, "UserPromptSubmit", /*count*/ 1).await?;
    apply_turn_settings(
        thread,
        &paused.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_A.into()),
            ..Default::default()
        },
    )
    .await?;
    std::fs::write(home.join("release-prompt"), "")?;
    wait_for_successful_turn(thread).await;

    let requests = responses.requests();
    let [initial, receiving] = requests.as_slice() else {
        panic!("expected two model requests, got {}", requests.len());
    };
    assert_eq!(initial.body_json()["model"], MODEL_B);
    assert_eq!(receiving.body_json()["model"], MODEL_A);
    assert!(receiving.message_input_image_urls("user").is_empty());
    let texts = receiving.message_input_texts("user");
    assert_eq!(texts.iter().filter(|text| *text == TEXT).count(), 1);
    assert!(!texts.iter().any(|text| text.contains(CAPTION)));
    Ok(())
}
