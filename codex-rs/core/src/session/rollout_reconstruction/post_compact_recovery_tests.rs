use super::*;
use codex_history::HandoffPreparation;
use codex_history::PostCompactRecoveryAppliedItem;
use codex_history::PostCompactRecoveryMarker;
use codex_history::PostCompactRecoveryPayloadKind;
use codex_history::ResponseItemEnvelope;
use codex_protocol::ResponseItemId;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::InputModality;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::user_input::UserInput;
use pretty_assertions::assert_eq;

use crate::context::PostCompactRecoveryContext;
use crate::context::RecoveryProjection;
use crate::session::post_compact_recovery::insert_post_compact_recovery_packet;
use crate::state::PendingPostCompactRecoveryContent;

const WINDOW_ID: &str = "019b3f6e-7a10-7cc3-8b6e-1d09e2f7a001";
const OTHER_WINDOW_ID: &str = "019b3f6e-7a10-7cc3-8b6e-1d09e2f7a002";
const UUID_V4_WINDOW_ID: &str = "550e8400-e29b-41d4-a716-446655440000";
const BOUNDARY_ID: &str = "msg_boundary";
const TURN_ID: &str = "turn_consuming";

fn boundary_item(id: &str) -> ResponseItemEnvelope {
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: Some(ResponseItemId::from_server(id.to_string())),
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "retained historical context".to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
    .into()
}

fn compaction(
    window_id: Option<&str>,
    marker_boundary_id: Option<&str>,
    replacement_history: Option<Vec<ResponseItemEnvelope>>,
) -> RolloutItem {
    RolloutItem::Compacted(Box::new(CompactedItem {
        message: "summary".to_string(),
        replacement_history,
        // Merge-safety anchor: local compaction fixtures explicitly track optional persisted checkpoint fields.
        guardian_history: None,
        retained_context: None,
        mcp_resource_origins: None,
        window_number: Some(1),
        first_window_id: window_id.map(ToString::to_string),
        previous_window_id: None,
        window_id: window_id.map(ToString::to_string),
        post_compact_recovery: marker_boundary_id.map(|boundary_item_id| {
            PostCompactRecoveryMarker {
                boundary_item_id: boundary_item_id.to_string(),
                handoff_preparation: HandoffPreparation::Available,
                handoff_text: None,
            }
        }),
        compaction_response_id: None,
        latest_token_usage_record: None,
        resume_metadata: None,
    }))
}

fn application(window_id: &str, boundary_item_id: &str, turn_id: &str) -> RolloutItem {
    RolloutItem::PostCompactRecoveryApplied(PostCompactRecoveryAppliedItem {
        compaction_window_id: window_id.to_string(),
        boundary_item_id: boundary_item_id.to_string(),
        turn_id: turn_id.to_string(),
        payload_kind: PostCompactRecoveryPayloadKind::HandoffAndRecovery,
    })
}

fn reconstruct(items_chronological: &[RolloutItem]) -> PostCompactRecoveryRuntimeState {
    let replay = items_chronological
        .iter()
        .rev()
        .map(|item| {
            let turn_id = match item {
                RolloutItem::PostCompactRecoveryApplied(applied) => Some(applied.turn_id.clone()),
                _ => None,
            };
            PostCompactRecoveryReplayItem::new(item, turn_id)
        })
        .collect();
    reconstruct_post_compact_recovery(replay)
}

fn reconstruct_with_application_turn(
    items_chronological: &[RolloutItem],
    application_turn_id: Option<&str>,
) -> PostCompactRecoveryRuntimeState {
    let replay = items_chronological
        .iter()
        .rev()
        .map(|item| {
            let turn_id = match item {
                RolloutItem::PostCompactRecoveryApplied(_) => {
                    application_turn_id.map(ToString::to_string)
                }
                _ => None,
            };
            PostCompactRecoveryReplayItem::new(item, turn_id)
        })
        .collect();
    reconstruct_post_compact_recovery(replay)
}

fn marked_compaction() -> RolloutItem {
    compaction(
        Some(WINDOW_ID),
        Some(BOUNDARY_ID),
        Some(vec![boundary_item(BOUNDARY_ID)]),
    )
}

fn marked_compaction_with_handoff(preparation: HandoffPreparation, text: &str) -> RolloutItem {
    let mut compacted = marked_compaction();
    let RolloutItem::Compacted(checkpoint) = &mut compacted else {
        unreachable!("fixture is a compaction");
    };
    let marker = checkpoint.post_compact_recovery.as_mut().expect("marker");
    marker.handoff_preparation = preparation;
    marker.handoff_text = Some(text.to_string());
    compacted
}

#[test]
fn recovery_placement_precedes_an_interleaved_native_tool_batch() {
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: WINDOW_ID.to_string(),
        boundary_item_id: BOUNDARY_ID.to_string(),
    };
    let mut input = vec![
        ResponseItem::FunctionCall {
            status: None,
            encrypted_content: None,
            id: None,
            name: "shell".to_string(),
            namespace: None,
            arguments: "{}".to_string(),
            encrypted_function_args: None,
            call_id: "call-1".to_string(),
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::Message {
            status: None,
            encrypted_content: None,
            id: None,
            role: "assistant".to_string(),
            content: vec![ContentItem::OutputText {
                text: "interleaved response item".to_string(),
                annotations: None,
                logprobs: None,
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::FunctionCallOutput {
            id: Some(ResponseItemId::from_server(BOUNDARY_ID.to_string())),
            call_id: Some("call-1".to_string()),
            name: Some("shell".to_string()),
            namespace: None,
            output: FunctionCallOutputPayload::from_text("done".to_string()),
            internal_chat_message_metadata_passthrough: None,
        },
    ];
    let native_batch = input.clone();
    let packet = PostCompactRecoveryContext::new(WINDOW_ID, BOUNDARY_ID, "continue", None)
        .expect("recovery packet");

    insert_post_compact_recovery_packet(
        &mut input,
        &identity,
        RecoveryProjection::Pending(packet),
        None,
    )
    .expect("place recovery before the complete native batch");

    assert!(matches!(
        &input[0],
        ResponseItem::Message { role, .. } if role == "developer"
    ));
    assert_eq!(&input[1..], native_batch.as_slice());
}

#[test]
fn applied_reminder_preserves_media_annotations_and_nonhuman_context() {
    let mixed: ResponseItem = serde_json::from_value(serde_json::json!({
        "type": "message", "role": "user",
        "content": [
            {"type": "input_text", "text": "<image>"},
            {"type": "input_image", "image_url": "file://image.png"},
            {"type": "input_text", "text": "</image>"},
            {"type": "input_text", "text": "old request"},
            {"type": "input_text", "text": "project instructions"}
        ],
        "internal_chat_message_metadata_passthrough": {
            "content_item_kinds": ["user.text", "user.image", "user.text", "user.text", "project.context"],
            "content_item_metadata": [
                {"provenance": {"type": "user"}}, {"provenance": {"type": "user"}},
                {"provenance": {"type": "user"}}, {"provenance": {"type": "user"}},
                {"provenance": {"type": "agents_md"}}
            ]
        }
    })).unwrap();
    let checkpoint = ResponseItem::Compaction {
        id: Some(ResponseItemId::from_server(BOUNDARY_ID.to_string())),
        encrypted_content: "checkpoint".to_string(),
        internal_chat_message_metadata_passthrough: None,
    };
    let mut input = vec![mixed, checkpoint.clone()];
    let state = reconstruct(&[
        marked_compaction_with_handoff(HandoffPreparation::Available, "saved note"),
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
    ]);
    let (identity, projection) = state.projection_snapshot().unwrap().unwrap();
    insert_post_compact_recovery_packet(&mut input, &identity, projection, None).unwrap();
    assert_eq!(input.len(), 3);
    assert_eq!(input[1], checkpoint);
    let parts = codex_context_fragments::to_annotated_content(&mut input[0]).unwrap();
    assert_eq!(parts.len(), 4);
    assert!(matches!(parts[0].content(), ContentItem::InputText { text } if text == "<image>"));
    assert!(matches!(parts[1].content(), ContentItem::InputImage { .. }));
    assert!(matches!(parts[2].content(), ContentItem::InputText { text } if text == "</image>"));
    let (content, kind, source) = parts.into_iter().last().unwrap().into_parts();
    assert_eq!(
        content,
        codex_protocol::models::input_text("project instructions")
    );
    assert_eq!(kind.as_str(), "project.context");
    assert_eq!(
        source,
        codex_protocol::models::ContentItemMetadata::agents_md()
    );
}

#[test]
fn budget_reminder_precedes_late_goals_without_assuming_a_covered_range() {
    let mut goal =
        crate::context::ContextualUserFragment::into(crate::context::UserGoalUpdate::Clear);
    goal.set_id(Some(ResponseItemId::from_server(BOUNDARY_ID.to_string())));
    let original = boundary_item("not-covered").item;
    let mut input = vec![original.clone(), goal.clone()];
    let state = reconstruct(&[
        marked_compaction_with_handoff(HandoffPreparation::Available, "saved note"),
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
    ]);
    let (identity, projection) = state.projection_snapshot().unwrap().unwrap();
    insert_post_compact_recovery_packet(&mut input, &identity, projection, None).unwrap();
    assert_eq!(input.len(), 3);
    assert_eq!(input[0], original);
    assert_eq!(input[2], goal);
}

#[tokio::test]
async fn covered_local_media_keeps_normalized_labels_and_generated_diagnostics() {
    let (session, _) = crate::session::tests::make_session_and_context().await;
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("example.png");
    let audio = dir.path().join("example.wav");
    let empty_audio = dir.path().join("empty.wav");
    std::fs::write(&empty_audio, []).unwrap();
    let unsupported = dir.path().join("example.flac");
    for path in [&image, &audio, &unsupported] {
        std::fs::write(path, b"deferred media").unwrap();
    }
    let diagnostic = format!(
        "Codex cannot attach audio at `{}`: unsupported audio format; use wav, mp3, m4a, webm, or ogg.",
        unsupported.display()
    );
    let mut message = session.response_item_from_user_input(vec![
        UserInput::Text {
            text: "an earlier question".into(),
            text_elements: Vec::new(),
        },
        UserInput::LocalImage {
            path: image.clone(),
            detail: None,
        },
        UserInput::LocalAudio {
            path: audio.clone(),
        },
        UserInput::LocalAudio {
            path: empty_audio.clone(),
        },
        UserInput::Text {
            text: diagnostic.clone(),
            text_elements: Vec::new(),
        },
        UserInput::LocalAudio { path: unsupported },
        UserInput::LocalImage {
            path: dir.path().join("missing.png"),
            detail: None,
        },
    ]);
    codex_utils_audio::prepare_response_items(std::slice::from_mut(&mut message));
    let mut history = crate::context_manager::ContextManager::new();
    history.replace(vec![
        message,
        ResponseItem::Compaction {
            id: Some(ResponseItemId::from_server(BOUNDARY_ID.to_string())),
            encrypted_content: "checkpoint".into(),
            internal_chat_message_metadata_passthrough: None,
        },
    ]);
    let mut input = history
        .for_prompt(
            &[InputModality::Text],
            &codex_attachment_store::InlineAttachmentStore,
        )
        .await;
    let state = reconstruct(&[
        marked_compaction_with_handoff(HandoffPreparation::Available, "saved note"),
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
    ]);
    let (identity, projection) = state.projection_snapshot().unwrap().unwrap();
    insert_post_compact_recovery_packet(&mut input, &identity, projection, None).unwrap();
    let parts = codex_context_fragments::to_annotated_content(&mut input[0]).unwrap();
    assert_eq!(parts.len(), 11);
    let text = |index: usize| parts[index].content().clone().into_text().unwrap();
    assert!(text(0).contains(&image.display().to_string()));
    assert_eq!(parts[1].kind().as_str(), "images.unsupported");
    assert_eq!(text(2), "</image>");
    assert!(text(3).contains(&audio.display().to_string()));
    assert_eq!(parts[4].kind().as_str(), "audio.unsupported");
    assert_eq!(text(5), "</audio>");
    assert!(text(6).contains(&empty_audio.display().to_string()));
    assert_eq!(parts[7].kind().as_str(), "user.audio");
    assert_eq!(
        text(7),
        "audio content omitted because it could not be processed"
    );
    assert_eq!(text(8), "</audio>");
    assert_eq!(text(9), diagnostic);
    assert!(text(10).contains("missing.png"));
    for part in parts.into_iter().skip(9) {
        assert_eq!(part.into_parts().2, ContentItemMetadata::harness());
    }
}

#[test]
fn recovery_placement_keeps_standalone_and_server_outputs_as_boundaries() {
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: WINDOW_ID.to_string(),
        boundary_item_id: BOUNDARY_ID.to_string(),
    };
    let standalone_output = ResponseItem::FunctionCallOutput {
        id: Some(ResponseItemId::from_server(BOUNDARY_ID.to_string())),
        call_id: None,
        name: Some("send_message_to_thread".to_string()),
        namespace: Some("codex_app".to_string()),
        output: FunctionCallOutputPayload::from_text("delegated work".to_string()),
        internal_chat_message_metadata_passthrough: None,
    };
    let mut standalone_input = vec![standalone_output.clone()];
    let standalone_packet =
        PostCompactRecoveryContext::new(WINDOW_ID, BOUNDARY_ID, "continue", None)
            .expect("recovery packet");

    insert_post_compact_recovery_packet(
        &mut standalone_input,
        &identity,
        RecoveryProjection::Pending(standalone_packet),
        /*undispatched_input_id*/ None,
    )
    .expect("place recovery after the standalone output");

    assert_eq!(standalone_input[0], standalone_output);
    assert!(matches!(
        &standalone_input[1],
        ResponseItem::Message { role, .. } if role == "developer"
    ));

    let server_output = ResponseItem::ToolSearchOutput {
        id: Some(ResponseItemId::from_server(BOUNDARY_ID.to_string())),
        call_id: Some("server-search".to_string()),
        status: "completed".to_string(),
        execution: "server".to_string(),
        tools: Vec::new(),
        internal_chat_message_metadata_passthrough: None,
    };
    let mut server_input = vec![server_output.clone()];
    let server_packet = PostCompactRecoveryContext::new(WINDOW_ID, BOUNDARY_ID, "continue", None)
        .expect("recovery packet");

    insert_post_compact_recovery_packet(
        &mut server_input,
        &identity,
        RecoveryProjection::Pending(server_packet),
        /*undispatched_input_id*/ None,
    )
    .expect("place recovery after the server output");

    assert_eq!(server_input[0], server_output);
    assert!(matches!(
        &server_input[1],
        ResponseItem::Message { role, .. } if role == "developer"
    ));
}

#[test]
fn marked_compaction_without_application_is_pending() {
    let state = reconstruct(&[marked_compaction()]);

    assert_eq!(
        state.pending_content().expect("legacy pending recovery"),
        Some((
            PostCompactRecoveryIdentity {
                compaction_window_id: WINDOW_ID.to_string(),
                boundary_item_id: BOUNDARY_ID.to_string(),
            },
            PendingPostCompactRecoveryContent::Unprepared { handoff_text: None },
        ))
    );
}

#[test]
fn saved_handoff_is_pending_without_constructing_a_packet() {
    let text = " first line\n<&> second line ";
    let state = reconstruct(&[marked_compaction_with_handoff(
        HandoffPreparation::Available,
        text,
    )]);
    assert_eq!(
        state.pending_content().expect("pending recovery"),
        Some((
            PostCompactRecoveryIdentity {
                compaction_window_id: WINDOW_ID.to_string(),
                boundary_item_id: BOUNDARY_ID.to_string(),
            },
            PendingPostCompactRecoveryContent::Unprepared {
                handoff_text: Some(text.to_string()),
            },
        ))
    );
    assert!(matches!(
        state.projection_snapshot().expect("snapshot"),
        Some((_, RecoveryProjection::Reminder(_)))
    ));
}

#[test]
fn malformed_saved_handoff_blocks_reconstruction() {
    for (preparation, text) in [
        (HandoffPreparation::Available, " \n\t"),
        (HandoffPreparation::NotAttempted, "note"),
        (HandoffPreparation::RequestFailed, "note"),
        (HandoffPreparation::LegacyUnknown, "note"),
    ] {
        let compacted = marked_compaction_with_handoff(preparation, text);
        for items in [
            vec![compacted.clone()],
            vec![compacted, application(WINDOW_ID, BOUNDARY_ID, TURN_ID)],
        ] {
            let state = reconstruct(&items);
            assert_eq!(
                state.blocked_failure(),
                Some(PostCompactRecoveryFailureClass::MalformedMarker)
            );
            assert_eq!(
                state.pending_content(),
                Err(PostCompactRecoveryFailureClass::MalformedMarker)
            );
        }
    }
}

#[test]
fn matching_application_consumes_without_generic_turn_complete() {
    let state = reconstruct(&[
        marked_compaction(),
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
    ]);

    assert_eq!(state, PostCompactRecoveryRuntimeState::Absent);
}

#[test]
fn available_preparation_with_recovery_only_application_is_valid_after_reconstruction() {
    let application = RolloutItem::PostCompactRecoveryApplied(PostCompactRecoveryAppliedItem {
        compaction_window_id: WINDOW_ID.to_string(),
        boundary_item_id: BOUNDARY_ID.to_string(),
        turn_id: TURN_ID.to_string(),
        payload_kind: PostCompactRecoveryPayloadKind::RecoveryOnly,
    });

    assert_eq!(
        reconstruct(&[marked_compaction(), application.clone()]),
        PostCompactRecoveryRuntimeState::Absent
    );
    let state = reconstruct(&[
        marked_compaction_with_handoff(HandoffPreparation::Available, "saved note"),
        application,
    ]);
    assert_eq!(state.pending_identity(), None);
    assert!(matches!(
        state,
        PostCompactRecoveryRuntimeState::ReminderOnly { .. }
    ));
}

#[test]
fn oversized_saved_note_is_not_projected_before_or_after_application() {
    let checkpoint =
        marked_compaction_with_handoff(HandoffPreparation::Available, &"x".repeat(50 * 1024));
    for items in [
        vec![checkpoint.clone()],
        vec![checkpoint, application(WINDOW_ID, BOUNDARY_ID, TURN_ID)],
    ] {
        assert_eq!(
            reconstruct(&items).projection_snapshot(),
            Err(PostCompactRecoveryFailureClass::PacketCap)
        );
    }
}

#[test]
fn latest_compaction_owns_recovery_after_multiple_windows() {
    let older = marked_compaction_with_handoff(HandoffPreparation::Available, "older note");
    let latest_boundary_id = "msg_latest_boundary";
    let latest = compaction(
        Some(OTHER_WINDOW_ID),
        Some(latest_boundary_id),
        Some(vec![boundary_item(latest_boundary_id)]),
    );
    let state = reconstruct(&[older, application(WINDOW_ID, BOUNDARY_ID, TURN_ID), latest]);

    assert_eq!(
        state.pending_content().expect("latest pending recovery"),
        Some((
            PostCompactRecoveryIdentity {
                compaction_window_id: OTHER_WINDOW_ID.to_string(),
                boundary_item_id: latest_boundary_id.to_string(),
            },
            PendingPostCompactRecoveryContent::Unprepared { handoff_text: None },
        ))
    );
}

#[test]
fn generic_turn_complete_without_application_does_not_consume() {
    let state = reconstruct(&[
        marked_compaction(),
        RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
            root_turn_id: None,
            turn_id: TURN_ID.to_string(),
            last_agent_message: None,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        })),
    ]);

    assert!(state.pending_identity().is_some());
}

#[test]
fn duplicate_matching_application_is_idempotent_but_mismatch_blocks() {
    let duplicate = reconstruct(&[
        marked_compaction(),
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
    ]);
    assert_eq!(duplicate, PostCompactRecoveryRuntimeState::Absent);

    let retry_in_another_turn = reconstruct(&[
        marked_compaction(),
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
        application(WINDOW_ID, BOUNDARY_ID, "turn_retry"),
    ]);
    assert_eq!(
        retry_in_another_turn,
        PostCompactRecoveryRuntimeState::Absent
    );

    let mismatched = reconstruct(&[
        marked_compaction(),
        application(OTHER_WINDOW_ID, BOUNDARY_ID, TURN_ID),
    ]);
    assert_eq!(
        mismatched.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::BoundaryMismatch)
    );

    let wrong_containing_turn = reconstruct_with_application_turn(
        &[
            marked_compaction(),
            application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
        ],
        Some("different_turn"),
    );
    assert_eq!(
        wrong_containing_turn.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::MalformedApplicationProof)
    );

    let empty_turn_id = reconstruct_with_application_turn(
        &[marked_compaction(), application(WINDOW_ID, BOUNDARY_ID, "")],
        Some(""),
    );
    assert_eq!(
        empty_turn_id.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::MalformedApplicationProof)
    );
}

#[test]
fn markerless_compactions_have_no_recovery_obligation() {
    let stable = reconstruct(&[compaction(
        Some(WINDOW_ID),
        None,
        Some(vec![boundary_item(BOUNDARY_ID)]),
    )]);
    assert_eq!(stable, PostCompactRecoveryRuntimeState::Absent);

    let missing_window = reconstruct(&[compaction(
        None,
        None,
        Some(vec![boundary_item(BOUNDARY_ID)]),
    )]);
    assert_eq!(missing_window, PostCompactRecoveryRuntimeState::Absent);

    let missing_boundary = reconstruct(&[compaction(Some(WINDOW_ID), None, Some(Vec::new()))]);
    assert_eq!(missing_boundary, PostCompactRecoveryRuntimeState::Absent);

    let duplicate_boundary = reconstruct(&[compaction(
        Some(WINDOW_ID),
        None,
        Some(vec![boundary_item(BOUNDARY_ID), boundary_item(BOUNDARY_ID)]),
    )]);
    assert_eq!(duplicate_boundary, PostCompactRecoveryRuntimeState::Absent);

    let wrong_uuid_version = reconstruct(&[compaction(
        Some(UUID_V4_WINDOW_ID),
        None,
        Some(vec![boundary_item(BOUNDARY_ID)]),
    )]);
    assert_eq!(wrong_uuid_version, PostCompactRecoveryRuntimeState::Absent);
}

#[test]
fn malformed_marker_or_out_of_order_application_blocks() {
    let application_without_compaction =
        reconstruct(&[application(WINDOW_ID, BOUNDARY_ID, TURN_ID)]);
    assert_eq!(
        application_without_compaction.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::MalformedApplicationProof)
    );

    let application_after_markerless_compaction = reconstruct(&[
        compaction(
            Some(WINDOW_ID),
            None,
            Some(vec![boundary_item(BOUNDARY_ID)]),
        ),
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
    ]);
    assert_eq!(
        application_after_markerless_compaction.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::MalformedApplicationProof)
    );

    let marker_without_window = reconstruct(&[compaction(
        None,
        Some(BOUNDARY_ID),
        Some(vec![boundary_item(BOUNDARY_ID)]),
    )]);
    assert_eq!(
        marker_without_window.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::MalformedMarker)
    );

    let marker_without_replacement =
        reconstruct(&[compaction(Some(WINDOW_ID), Some(BOUNDARY_ID), None)]);
    assert_eq!(
        marker_without_replacement.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::MalformedMarker)
    );

    let mismatched_marker = reconstruct(&[compaction(
        Some(WINDOW_ID),
        Some("different_boundary"),
        Some(vec![boundary_item(BOUNDARY_ID)]),
    )]);
    assert_eq!(
        mismatched_marker.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::BoundaryMismatch)
    );

    let empty_marker = reconstruct(&[compaction(
        Some(WINDOW_ID),
        Some(""),
        Some(vec![boundary_item(BOUNDARY_ID)]),
    )]);
    assert_eq!(
        empty_marker.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::MalformedMarker)
    );

    let out_of_order = reconstruct(&[
        application(WINDOW_ID, BOUNDARY_ID, TURN_ID),
        marked_compaction(),
    ]);
    assert_eq!(
        out_of_order.blocked_failure(),
        Some(PostCompactRecoveryFailureClass::MalformedApplicationProof)
    );
}
