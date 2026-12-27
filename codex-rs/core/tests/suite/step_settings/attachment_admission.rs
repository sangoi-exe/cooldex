use super::*;
use codex_core::SteerSubmission;
use codex_core::UserMessageAdmission;
use codex_core::UserMessageAdmissionError;
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::models::ImageReference;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputMode;
use core_test_support::wait_for_successful_turn;
use pretty_assertions::assert_eq;
use test_case::test_case;

const CAPTION: &str = "inspect the steered photo";
const TEXT: &str = "ordinary text steer";
const PHOTO: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

fn attachment_test() -> TestCodexBuilder {
    step_settings_test()
        .with_config(trust_discovered_hooks)
        .with_config(|config| {
            for model in &mut config.model_catalog.as_mut().expect("test models").models {
                if model.slug == MODEL_B {
                    model.input_modalities = vec![InputModality::Text];
                }
            }
        })
}

fn gated_prompt(prompt: &'static str) -> TestCodexBuilder {
    attachment_test().with_pre_build_hook(move |home| {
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

fn photo_request() -> TurnInputRequest {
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
    let test = attachment_test()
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
        .build_with_auto_env(&server)
        .await?;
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
