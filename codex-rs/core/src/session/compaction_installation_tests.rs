use super::*;
use crate::session::post_compact_recovery::insert_post_compact_recovery_packet;
use crate::state::PostCompactRecoveryFailureClass;
use pretty_assertions::assert_eq;
use test_case::test_case;

#[test_case(true; "checkpoint")]
#[test_case(false; "live contribution")]
fn recovery_rejects_unnamed_output_despite_placement_evidence(checkpoint: bool) {
    let mut first = if checkpoint {
        ContextualUserFragment::into(crate::context::CompactionSummary::new("summary"))
    } else {
        user_message("new contribution")
    };
    first.set_id(Some(ResponseItemId::new("msg")));
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: Uuid::now_v7().to_string(),
        boundary_item_id: "result".into(),
        live_start_item_id: if checkpoint {
            None
        } else {
            first.id().cloned()
        },
        after_replacement: false,
    };
    let packet = crate::context::PostCompactRecoveryContext::new(
        &identity.compaction_window_id,
        &identity.boundary_item_id,
        None,
    )
    .unwrap();
    for name in [None, Some("standalone")] {
        let mut input = vec![
            first.clone(),
            serde_json::from_value(json!({
                "type":"function_call_output", "id":"result", "name":name, "output":"text"
            }))
            .unwrap(),
        ];
        let result = insert_post_compact_recovery_packet(
            &mut input,
            &identity,
            RecoveryProjection::Pending(packet.clone()),
        );
        if name.is_some() {
            result.unwrap();
        } else {
            assert_eq!(
                result,
                Err(PostCompactRecoveryFailureClass::BoundaryMismatch)
            );
            assert_eq!(input.len(), 2);
        }
    }
}

#[tokio::test]
async fn queued_exec_pairs_precede_recovery_in_live_and_cold_budget_windows() {
    let (mut session, turn, events) = make_session_and_context_with_rx().await;
    let path = attach_thread_persistence(Arc::get_mut(&mut session).unwrap()).await;
    start_regular_never_ending_task(&session, &turn).await;
    let state = session
        .input_queue
        .turn_state_for_sub_id(&session.active_turn, &turn.sub_id)
        .await
        .unwrap();
    let mut history = Vec::new();
    let mut queued = Vec::new();
    for cell in ["one", "two"] {
        let call: ResponseItem = serde_json::from_value(json!({
            "type":"custom_tool_call","id":cell,"call_id":cell,"name":"exec","input":"work"
        }))
        .unwrap();
        let output = |text: &str| -> ResponseItem {
            serde_json::from_value(json!({
                "type":"custom_tool_call_output","id":format!("{cell}-{text}"),"call_id":cell,"name":"exec","output":text
            })).unwrap()
        };
        let mut notify = ResponseItemEnvelope::new(output("later"));
        notify
            .metadata
            .get_or_insert_default()
            .exec_notification_origin = Some(Arc::new(call.clone()));
        queued.push(TurnInput::ResponseItem(notify));
        history.extend([call, output("original")]);
    }
    session
        .record_conversation_items(&turn, turn.model_info(), &history)
        .await;
    let recorded = session
        .clone_history()
        .await
        .raw_items()
        .cloned()
        .collect::<Vec<_>>();
    session
        .input_queue
        .extend_pending_input_for_turn_state(&state, queued)
        .await;
    let (window_number, window_ids) = session.prepare_auto_compact_window().await;
    session
        .replace_compacted_history(
            Vec::new(),
            turn.to_turn_context_item(),
            WorldStateSnapshot::default(),
            CompactedHistoryMetadata {
                message: String::new(),
                window_number,
                window_ids,
                compaction_response_id: None,
                reviewer_compaction_hash: None,
            },
        )
        .await
        .unwrap();
    session.flush_rollout().await.unwrap();
    let (items, _, _) = RolloutRecorder::load_rollout_items(&path).await.unwrap();
    let replay = session
        .reconstruct_history_from_rollout(&turn, &items)
        .await;
    let live = session.clone_history().await;
    assert_eq!(live.annotated_items(), replay.history.as_slice());
    let (pending, _) = session
        .input_queue
        .take_pending_input_for_turn_state(&state)
        .await;
    let TurnInput::ResponseItem(notification) = &pending[0] else {
        panic!("missing notification")
    };
    let live_recovery = session.state.lock().await.post_compact_recovery.clone();
    for recovery in [live_recovery, replay.post_compact_recovery] {
        let identity = recovery.pending_identity().unwrap().clone();
        assert!(identity.after_replacement);
        assert_eq!(identity.live_start_item_id, None);
        session.state.lock().await.post_compact_recovery = recovery;
        let mut input = live.raw_items().cloned().collect::<Vec<_>>();
        input.push(notification.item.clone());
        session
            .prepare_post_compact_recovery(&mut input)
            .await
            .unwrap();
        assert_eq!(&input[..4], recorded.as_slice());
        assert_eq!(input.len(), 6);
        assert_eq!(input[5], notification.item);
        assert!(matches!(&input[4], ResponseItem::Message {role, ..} if role == "developer"));
    }
    let mut with_note = items;
    let record = with_note
        .iter_mut()
        .find_map(|item| match item {
            RolloutItem::Compacted(record) => Some(record),
            _ => None,
        })
        .unwrap();
    let marker = record.post_compact_recovery.as_mut().unwrap();
    marker.handoff_preparation = codex_history::HandoffPreparation::Available;
    marker.handoff_text = Some("Continue after both cells".into());
    let replay = session
        .reconstruct_history_from_rollout(&turn, &with_note)
        .await;
    session.state.lock().await.post_compact_recovery = replay.post_compact_recovery;
    let mut input = recorded.clone();
    input.push(notification.item.clone());
    session
        .prepare_post_compact_recovery(&mut input)
        .await
        .unwrap();
    assert_eq!(&input[..4], recorded.as_slice());
    assert_eq!(input.len(), 7);
    assert!(input[4].id().unwrap().ends_with("-recovery"));
    assert!(input[5].id().unwrap().ends_with("-handoff"));
    assert_eq!(input[6], notification.item);

    // The same legacy pair without positive placement evidence remains a live trailing batch.
    let mut legacy = history[2..].to_vec();
    let identity = PostCompactRecoveryIdentity {
        compaction_window_id: Uuid::now_v7().to_string(),
        boundary_item_id: legacy[1].id().unwrap().to_string(),
        live_start_item_id: None,
        after_replacement: false,
    };
    let packet = crate::context::PostCompactRecoveryContext::new(
        &identity.compaction_window_id,
        &identity.boundary_item_id,
        None,
    )
    .unwrap();
    insert_post_compact_recovery_packet(
        &mut legacy,
        &identity,
        RecoveryProjection::Pending(packet),
    )
    .unwrap();
    assert_eq!(&legacy[1..], &history[2..]);
    session.abort_all_tasks(TurnAbortReason::Interrupted).await;
    recv_terminal_event(&events, TerminalEventKind::TurnAborted).await;
}

#[test_case(true; "remote checkpoint")]
#[test_case(false; "local summary")]
#[tokio::test]
async fn installer_preserves_opaque_producers_through_persistence_and_replay(remote: bool) {
    let (mut session, turn) = make_session_and_context().await;
    let path = attach_thread_persistence(&mut session).await;
    let opaque = |label: &str, producer: &str| {
        let mut entry = ResponseItemEnvelope::new(ResponseItem::Compaction {
            id: None,
            encrypted_content: label.into(),
            internal_chat_message_metadata_passthrough: None,
        });
        entry.metadata.get_or_insert_default().compaction_model_hash = Some(producer.into());
        entry
    };
    let checkpoint = if remote {
        opaque("generated", "remote producer")
    } else {
        ResponseItemEnvelope::new(ContextualUserFragment::into(
            crate::context::CompactionSummary::new("local"),
        ))
    };
    let (window_number, window_ids) = session.prepare_auto_compact_window().await;
    session
        .replace_compacted_history(
            vec![checkpoint, opaque("copied", "previous producer")],
            turn.to_turn_context_item(),
            WorldStateSnapshot::default(),
            CompactedHistoryMetadata {
                message: String::new(),
                window_number,
                window_ids,
                compaction_response_id: remote.then(|| "response".into()),
                reviewer_compaction_hash: None,
            },
        )
        .await
        .unwrap();
    session.flush_rollout().await.unwrap();
    let (items, _, _) = RolloutRecorder::load_rollout_items(&path).await.unwrap();
    let replay = session
        .reconstruct_history_from_rollout(&turn, &items)
        .await;
    assert_eq!(
        session.clone_history().await.annotated_items(),
        replay.history.as_slice()
    );
    let hashes = replay
        .history
        .iter()
        .map(|entry| {
            entry
                .metadata
                .as_ref()
                .unwrap()
                .compaction_model_hash
                .as_deref()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        hashes,
        [
            remote.then_some("remote producer"),
            Some("previous producer")
        ]
    );
}
