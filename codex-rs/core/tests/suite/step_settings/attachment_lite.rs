use super::*;
use codex_protocol::openai_models::IncrementalToolMessages;
use pretty_assertions::assert_eq;

const ORIGINAL: &str = "Prepare a patch for the original request.";
const CURRENT: &str = "Inspect the supplied photo before running commands.";
const UPDATE: &str = "Retain earlier tools unless explicitly removed.";
const REMOVED: &str = "Withdraw these previous tool declarations:";

fn assert_lite_prefix(request: &ResponsesRequest, base: &str, shell: bool) {
    let body = request.body_json();
    assert!(body.get("instructions").is_none());
    assert!(body.get("tools").is_none());
    let declarations = request.inputs_of_type("additional_tools");
    let [catalog] = declarations.as_slice() else {
        panic!("expected one Lite catalog, got {}", declarations.len());
    };
    assert_eq!(catalog["role"], "developer");
    let functions = catalog["tools"]
        .as_array()
        .expect("Lite tools")
        .iter()
        .filter(|tool| tool["type"] == "namespace" && tool["name"] == "functions")
        .flat_map(|tool| tool["tools"].as_array().expect("namespace members"));
    for (name, expected) in [
        ("apply_patch", !shell),
        ("exec_command", shell),
        ("write_stdin", shell),
    ] {
        assert_eq!(
            functions
                .clone()
                .filter(|tool| tool["name"] == name)
                .count(),
            usize::from(expected),
            "{name}"
        );
    }
    let developer = request.message_input_texts("developer");
    assert!(developer.iter().any(|text| text == base));
    let text = developer.join("\n");
    assert_eq!(text.matches(base).count(), 1);
    for stale in ["<model_instructions>", UPDATE, REMOVED] {
        assert!(
            !text.contains(stale),
            "unexpected incremental fragment: {stale}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn complete_rebuilds_lite_catalog_and_instructions_once_before_photo_dispatch() -> Result<()>
{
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
    let responses = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("initial"),
                pause_call("before-photo"),
                ev_completed_with_tokens("initial", /*total_tokens*/ 198_500),
            ]),
            sse(vec![
                ev_assistant_message("summary", "Compacted history"),
                ev_completed("compact"),
            ]),
            sse_completed("done"),
        ],
    )
    .await;
    let test = attachment_test()
        .with_model(MODEL_B)
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.base_instructions = None;
            config.model_context_window = None;
            config.model_auto_compact_token_limit = Some(220_000);
            config.model_auto_compact_token_limit_scope = AutoCompactTokenLimitScope::Total;
            config.token_budget = None;
            config.compact_prompt = Some(COMPACT_PROMPT.into());
            config.model_provider.name = "Local compaction test".into();
            for feature in [Feature::AsyncCompaction, Feature::TokenBudget] {
                config
                    .features
                    .disable(feature)
                    .expect("foreground local compaction");
            }
            for feature in [
                Feature::IncrementalTools,
                Feature::ShellTool,
                Feature::UnifiedExec,
            ] {
                config
                    .features
                    .enable(feature)
                    .expect("enable Lite shell declarations");
            }
            config
                .permissions
                .set_permission_profile(PermissionProfile::Disabled)
                .expect("test permissions");
            for model in &mut config.model_catalog.as_mut().expect("test models").models {
                let receiving = model.slug == MODEL_A;
                model.tool_mode = Some(ToolMode::Direct);
                model.use_responses_lite = true;
                model.shell_type = if receiving {
                    ConfigShellToolType::UnifiedExec
                } else {
                    ConfigShellToolType::Disabled
                };
                model.apply_patch_tool_type = (!receiving).then_some(ApplyPatchToolType::Freeform);
                // Only the receiving model's usable window (197,600) is exhausted.
                model.context_window = Some(if receiving { 208_000 } else { 256_000 });
                model.effective_context_window_percent = 95;
                let messages = model.model_messages.get_or_insert_default();
                messages.instructions_template =
                    Some(if receiving { CURRENT } else { ORIGINAL }.into());
                messages.tools.get_or_insert_default().incremental_tools =
                    Some(IncrementalToolMessages {
                        tool_update_hint: Some(UPDATE.into()),
                        removed_tools_header: Some(REMOVED.into()),
                        ..Default::default()
                    });
            }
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
        panic!("photo must steer the paused turn");
    };
    // Keep post-response maintenance on B. Only the checked photo selects A.
    apply_turn_settings(
        thread,
        &paused.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_B.into()),
            ..Default::default()
        },
    )
    .await?;
    answer_paused_turn(thread, &paused.turn_id).await?;
    assert_eq!(
        receipt.await.expect("record photo"),
        UserMessageAdmission::Steered {
            turn_id: paused.turn_id
        }
    );
    wait_for_successful_turn(thread).await;

    let requests = responses.requests();
    let [initial, compact, receiving] = requests.as_slice() else {
        panic!(
            "expected initial, summary and receiving requests, got {}",
            requests.len()
        );
    };
    assert_eq!(initial.body_json()["model"], MODEL_B);
    assert_lite_prefix(initial, ORIGINAL, /*shell*/ false);
    assert!(compact.body_contains_text(COMPACT_PROMPT));
    for request in [initial, &handoff.single_request(), compact] {
        assert!(request.message_input_image_urls("user").is_empty());
        assert!(!request.body_contains_text(CAPTION));
    }
    assert_eq!(receiving.body_json()["model"], MODEL_A);
    assert!(receiving.body_contains_text("Compacted history"));
    assert_lite_prefix(receiving, CURRENT, /*shell*/ true);
    assert!(!receiving.body_contains_text(ORIGINAL));
    assert_photo_after_note(receiving, [CAPTION])?;
    Ok(())
}
