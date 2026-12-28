use super::*;
use pretty_assertions::assert_eq;

const OLD_PROJECT: &str = "Original workspace directions.";
const NEW_PROJECT: &str = "Refreshed workspace directions.";
const CLIENT_PROJECT: &str = "Client-supplied project note.";
const CLIENT_BASE: &str = "Client-supplied base note.";
const CONFIGURED_BASE: &str = "Configured synthesis instructions.";
const CLIENT_ID: &str = "msg_client_project";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn injected_project_item_opens_live_suffix_before_photo_rollover() -> Result<()> {
    skip_if_no_network!(Ok(()));
    const SUMMARY: &str = "Summarize dispatched messages only.";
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
                ev_function_call("probe", "workspace_probe", "{}"),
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
    let test = gated_request()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.base_instructions = Some(CONFIGURED_BASE.into());
            config.model_context_window = None;
            config.model_auto_compact_token_limit = Some(220_000);
            config.model_auto_compact_token_limit_scope = AutoCompactTokenLimitScope::Total;
            config.token_budget = None;
            config.compact_prompt = Some(SUMMARY.into());
            config.model_provider.name = "Local compaction test".into();
            for feature in [Feature::TokenBudget, Feature::AsyncCompaction] {
                config.features.disable(feature).expect("local compaction");
            }
            for model in &mut config.model_catalog.as_mut().expect("test models").models {
                model.use_responses_lite = false;
                model.tool_mode = Some(ToolMode::Direct);
                if model.slug == MODEL_A {
                    model.context_window = Some(208_000);
                    model.effective_context_window_percent = 95;
                }
            }
        })
        .build_with_auto_env(&server)
        .await?;
    let project = test.workspace_path_uri("AGENTS.md")?;
    test.fs()
        .write_file(&project, OLD_PROJECT.into(), Default::default(), None)
        .await?;
    let thread = test
        .thread_manager
        .start_thread(StartThreadOptions {
            dynamic_tools: vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "workspace_probe".into(),
                description: "Inspect the workspace.".into(),
                input_schema: json!({"type": "object", "properties": {}}),
                defer_loading: false,
            })],
            ..test.start_thread_options().await
        })
        .await?
        .thread;
    thread
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "Inspect this workspace.".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let probe = wait_for_event_match(&thread, |event| match event {
        EventMsg::DynamicToolCallRequest(request) => Some(request.clone()),
        _ => None,
    })
    .await;
    assert_eq!(probe.call_id, "probe");
    let home = test.codex_home_path();
    let hold = home.join("hold-request");
    std::fs::write(&hold, "")?;
    // A machine result does not open a live-input boundary ahead of these client items.
    thread
        .inject_response_items(vec![
            serde_json::from_value(json!({
                "type": "message", "id": CLIENT_ID, "role": "user",
                "content": [{"type": "input_text", "text": CLIENT_PROJECT}],
                "internal_chat_message_metadata_passthrough": {"content_item_kinds": ["agents_md.instructions"]}
            }))?,
            serde_json::from_value(json!({
                "type": "message", "role": "developer",
                "content": [{"type": "input_text", "text": CLIENT_BASE}],
                "internal_chat_message_metadata_passthrough": {"content_item_kinds": ["model.base_instructions"]}
            }))?,
        ])
        .await?;
    thread
        .submit(Op::DynamicToolResponse {
            id: probe.call_id,
            response: DynamicToolResponse {
                content_items: vec![DynamicToolCallOutputContentItem::InputText {
                    text: "Workspace probe completed.".into(),
                }],
                success: true,
            },
        })
        .await?;
    let pre = wait_for_hook_inputs(home, "PreModelRequest", /*count*/ 1).await?;
    assert_eq!(pre[0]["model"], MODEL_B);
    test.fs()
        .write_file(&project, NEW_PROJECT.into(), Default::default(), None)
        .await?;
    apply_turn_settings(
        &thread,
        &probe.turn_id,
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
                expected_turn_id: probe.turn_id.clone(),
            },
            Some(UserMessageAttachment::Image),
        )
        .await
        .expect("route photo")
    else {
        panic!("photo must steer the held request");
    };
    assert_eq!(responses.requests().len(), 1);
    std::fs::remove_file(hold)?;
    assert_eq!(
        receipt.await.expect("record photo"),
        UserMessageAdmission::Steered {
            turn_id: probe.turn_id
        }
    );
    wait_for_successful_turn(&thread).await;

    let requests = responses.requests();
    let [initial, compact, receiving] = requests.as_slice() else {
        panic!("expected a single summary before delivery");
    };
    assert_eq!(initial.body_json()["model"], MODEL_B);
    assert!(initial.body_contains_text(OLD_PROJECT));
    assert!(compact.body_contains_text(SUMMARY));
    let synthesis = handoff.single_request();
    let developer = synthesis.message_input_texts("developer");
    assert_eq!(
        developer
            .iter()
            .filter(|text| *text == CONFIGURED_BASE)
            .count(),
        1
    );
    for request in [initial, &synthesis, compact] {
        for excluded in [CLIENT_PROJECT, CLIENT_BASE, CAPTION, PHOTO] {
            assert!(!request.body_contains_text(excluded), "{excluded}");
        }
    }
    assert_eq!(receiving.body_json()["model"], MODEL_A);
    assert!(receiving.body_contains_text("Compacted history"));
    assert!(!receiving.body_contains_text(OLD_PROJECT));
    let note = assert_photo_after_note(receiving, [CAPTION])?;
    let input = receiving.input();
    let all = serde_json::to_string(&input)?;
    for expected in [NEW_PROJECT, CLIENT_PROJECT, CLIENT_BASE] {
        assert_eq!(all.matches(expected).count(), 1, "{expected}");
    }
    let mut suffix = input[note + 1..].iter();
    assert!(suffix.any(|item| item["id"] == CLIENT_ID
        && item["role"] == "user"
        && item["content"][0]["text"] == CLIENT_PROJECT));
    assert!(
        suffix.any(|item| item["role"] == "developer" && item["content"][0]["text"] == CLIENT_BASE)
    );
    assert!(suffix.any(|item| item.to_string().contains(PHOTO)));

    thread.flush_rollout().await?;
    let history = thread.load_history(/*include_archived*/ false).await?;
    let checkpoint = history
        .items
        .iter()
        .find_map(|item| match item {
            RolloutItem::Compacted(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .expect("installed replacement");
    let marker = checkpoint
        .post_compact_recovery
        .as_ref()
        .expect("recovery marker");
    assert_eq!(
        marker.first_live_item_id.as_ref().map(|id| id.as_str()),
        Some(CLIENT_ID)
    );
    let replacement = checkpoint.replacement_history.as_ref().expect("history");
    assert!(replacement.iter().any(|entry| matches!(
        &entry.item,
        ResponseItem::Message { role, content, .. } if role == "user"
            && content.contains(&codex_protocol::models::input_text(CAPTION))
    )));
    for (text, kind) in [
        (CLIENT_PROJECT, "agents_md.instructions"),
        (CLIENT_BASE, "model.base_instructions"),
    ] {
        assert!(replacement.iter().any(|entry| matches!(
            &entry.item,
            ResponseItem::Message {
                content,
                internal_chat_message_metadata_passthrough: Some(metadata),
                ..
            } if matches!(content.as_slice(), [ContentItem::InputText { text: value }] if value == text)
                && matches!(metadata.content_item_kinds.as_deref(), Some([tag]) if tag.as_str() == kind)
        )));
    }
    Ok(())
}
