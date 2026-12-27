use super::*;
use codex_core::UserMessageAdmission;
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_protocol::models::ImageReference;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputMode;
use core_test_support::wait_for_successful_turn;
use pretty_assertions::assert_eq;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steered_photo_keeps_checked_model_across_prompt_hook_switch() -> Result<()> {
    skip_if_no_network!(Ok(()));
    const CAPTION: &str = "inspect the steered photo";
    const PHOTO: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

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
    let test = step_settings_test()
        .with_pre_build_hook(|home| {
            let command = format!(
                r#"input=$(cat)
case "$input" in
  *"{CAPTION}"*)
    printf '%s\n' "$input" > '{}'
    while test ! -e '{}'; do sleep 0.02; done ;;
esac"#,
                home.join("UserPromptSubmit.jsonl").display(),
                home.join("release-photo").display(),
            );
            let hooks = json!({"hooks": {"UserPromptSubmit": [{"hooks": [
                {"type": "command", "command": command}
            ]}]}});
            std::fs::write(home.join("hooks.json"), hooks.to_string()).expect("write prompt hook");
        })
        .with_config(trust_discovered_hooks)
        .with_config(|config| {
            for model in &mut config.model_catalog.as_mut().expect("test models").models {
                if model.slug == MODEL_B {
                    model.input_modalities = vec![InputModality::Text];
                }
            }
        })
        .build_with_auto_env(&server)
        .await?;
    let thread = &test.codex;
    let paused = start_paused_turn(thread).await?;
    let request = TurnInputRequest::new(TurnInput::UserInput {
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
    std::fs::write(home.join("release-photo"), "")?;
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
    assert!(
        !texts
            .iter()
            .any(|text| text.contains("image content omitted"))
    );
    assert_eq!(following.body_json()["model"], MODEL_B);
    Ok(())
}
