use super::*;
use codex_app_server_protocol::ImageReference;
use pretty_assertions::assert_eq;
use std::collections::VecDeque;

#[tokio::test]
async fn compact_steer_rejection_queues_follow_up_before_existing_queued_messages() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "turn-1");
    let _ = drain_insert_history(&mut rx);
    chat.input_queue
        .queued_user_messages
        .push_back(UserMessage::from("queued later").into());

    chat.submit_user_message(UserMessage::from("compact follow-up one"));
    chat.submit_user_message(UserMessage::from("compact follow-up two"));

    assert_eq!(chat.input_queue.pending_steers.len(), 2);
    match next_submit_op(&mut op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: "compact follow-up one".to_string(),
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected running-turn steer submit, got {other:?}"),
    }
    match next_submit_op(&mut op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: "compact follow-up two".to_string(),
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected second running-turn steer submit, got {other:?}"),
    }

    handle_error(
        &mut chat,
        "cannot steer a compact turn",
        Some(CodexErrorInfo::ActiveTurnNotSteerable {
            turn_kind: NonSteerableTurnKind::Compact,
        }),
    );
    handle_error(
        &mut chat,
        "cannot steer a compact turn",
        Some(CodexErrorInfo::ActiveTurnNotSteerable {
            turn_kind: NonSteerableTurnKind::Compact,
        }),
    );

    assert!(chat.input_queue.pending_steers.is_empty());
    assert_eq!(
        chat.queued_user_message_texts(),
        vec![
            "compact follow-up one",
            "compact follow-up two",
            "queued later"
        ]
    );
    assert!(drain_insert_history(&mut rx).is_empty());

    handle_turn_completed(&mut chat, "turn-1", /*duration_ms*/ None);

    match next_submit_op(&mut op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: "compact follow-up one\ncompact follow-up two".to_string(),
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected merged rejected-steer follow-up submit, got {other:?}"),
    }

    handle_turn_completed(&mut chat, "turn-1", /*duration_ms*/ None);

    match next_submit_op(&mut op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: "queued later".to_string(),
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected queued draft submit after rejected steers, got {other:?}"),
    }
}

#[tokio::test]
async fn restore_thread_input_state_restores_pending_steers_without_downgrading_them() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let expected_compare_key = PendingSteerCompareKey {
        message: "hidden IDE context\npending steer".to_string(),
        image_count: 0,
    };
    let expected_pending = PendingSteer {
        client_id: "saved-submission".to_string(),
        compare_key: expected_compare_key,
        ..pending_steer("pending steer")
    };
    let mut rejected_steers_queue = VecDeque::new();
    rejected_steers_queue.push_back(UserMessage::from("already rejected"));
    let mut queued_user_messages = VecDeque::new();
    queued_user_messages.push_back(UserMessage::from("queued draft").into());

    chat.restore_thread_input_state(
        Some(ThreadInputState {
            provider_error: None,
            pending_thread_settings: None,
            questions: None,
            initial_user_message: None,
            picker_input_release: None,
            startup_submission: None,
            composer: None,
            safety_buffering_prompt: None,
            safety_buffering_source: UserMessageSource::Prompt,
            pending_steers: VecDeque::from([expected_pending.clone()]),
            rejected_steers_queue,
            rejected_steer_sources: VecDeque::new(),
            rejected_steer_history_records: VecDeque::new(),
            queued_user_messages,
            queued_user_message_history_records: VecDeque::new(),
            recovered_queue: false,
            reconnect_pending: false,
            user_turn_pending_start: false,
            pending_user_message_client_id: None,
            submit_pending_steers_after_interrupt: false,
            current_collaboration_mode: chat.current_collaboration_mode.clone(),
            active_collaboration_mask: chat.active_collaboration_mask.clone(),
            status_surface_overrides: StatusSurfaceOverrides::default(),
            task_running: false,
            agent_turn_running: false,
            input_turn_id: None,
        }),
        ThreadInputStateRestoreMode {
            preserve_in_flight_turn: true,
        },
    );

    assert_eq!(
        chat.queued_user_message_texts(),
        vec!["already rejected", "queued draft"]
    );
    assert_eq!(
        chat.input_queue.pending_steers,
        VecDeque::from([expected_pending])
    );
}

#[tokio::test]
async fn delayed_receipt_restores_only_retired_edits_with_their_own_history() {
    let (mut chat, mut events, mut ops) = make_chatwidget_manual(None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    chat.codex_op_target = CodexOpTarget::AppEvent;
    let history = |text: &str| {
        UserMessageHistoryRecord::Override(UserMessageHistoryOverride {
            text: text.into(),
            text_elements: vec![],
        })
    };
    let rejected = |text: &str| PendingSteer {
        history_record: history(text),
        ..pending_steer("wire steer")
    };
    chat.input_queue
        .pending_steers
        .push_back(rejected("earlier rejected"));
    assert!(chat.enqueue_rejected_steer());
    let uncertain = PendingSteer {
        client_id: "archived-submission".into(),
        ..pending_steer("uncertain")
    };
    chat.input_queue.pending_steers.push_back(uncertain.clone());
    chat.input_queue
        .queued_user_messages
        .push_back(UserMessage::from("wire queued").into());
    chat.input_queue
        .queued_user_message_history_records
        .push_back(history("earlier queued"));
    chat.retire_archived_input();
    handle_turn_started(&mut chat, "B");
    chat.input_queue
        .pending_steers
        .push_back(rejected("later rejected"));
    assert!(chat.enqueue_rejected_steer());
    let live = pending_steer("still pending");
    chat.input_queue.pending_steers.push_back(live.clone());
    chat.input_queue
        .queued_user_messages
        .push_back(UserMessage::from("later queued").into());
    chat.input_queue
        .queued_user_message_history_records
        .push_back(history("later history"));
    let mode = chat.effective_collaboration_mode();
    chat.hold_picker_input(
        PickerInputOrigin {
            backend_id: crate::backend_id::BackendId::new(),
            thread_id,
            model: mode.model().to_string(),
            effort: mode.reasoning_effort(),
        },
        false,
    );
    chat.reconcile_recovered_messages(&[uncertain.client_id]);
    assert_eq!(
        chat.composer_text_with_pending(),
        "earlier rejected\nearlier queued"
    );
    assert_eq!(
        chat.queued_user_message_texts(),
        ["wire steer", "later queued"]
    );
    assert_eq!(chat.input_queue.pending_steers, VecDeque::from([live]));
    assert_eq!(
        chat.input_queue.rejected_steer_history_records,
        VecDeque::from([history("later rejected")])
    );
    assert_eq!(
        chat.input_queue.queued_user_message_history_records,
        VecDeque::from([history("later history")])
    );
    assert!(chat.input_queue.queued_user_messages[0].picker_held);
    assert_eq!(
        chat.input_queue
            .picker_input_release
            .as_ref()
            .unwrap()
            .rejected,
        1
    );
    assert_no_submit_op(&mut ops);
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
            event,
            AppEvent::CodexOp(Op::UserTurn { .. }) | AppEvent::ReleasePickerInput { .. }
        ))
    );
}

#[tokio::test]
async fn identical_steer_receipts_only_acknowledge_the_matching_submission() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let pending = pending_steer("continue");
    chat.input_queue.pending_steers.push_back(pending.clone());

    for (client_id, expected) in [
        ("older-submission", VecDeque::from([pending.clone()])),
        (pending.client_id.as_str(), VecDeque::new()),
    ] {
        chat.handle_thread_item(
            AppServerThreadItemPayload::UserMessage {
                id: client_id.to_string(),
                client_id: Some(client_id.to_string()),
                content: vec![UserInput::Text {
                    text: "continue".to_string(),
                    text_elements: Vec::new(),
                }],
            },
            "turn-1".to_string(),
            ThreadItemRenderSource::Live,
        );
        assert_eq!(chat.input_queue.pending_steers, expected);
    }
}

#[tokio::test]
async fn steer_enter_uses_pending_steers_while_turn_is_running_without_streaming() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.on_task_started();

    chat.bottom_pane
        .set_composer_text("queued while running".to_string(), Vec::new(), Vec::new());
    chat.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert!(chat.input_queue.queued_user_messages.is_empty());
    assert_eq!(chat.input_queue.pending_steers.len(), 1);
    assert_eq!(
        chat.input_queue
            .pending_steers
            .front()
            .unwrap()
            .user_message
            .text,
        "queued while running"
    );
    match next_submit_op(&mut op_rx) {
        Op::UserTurn { .. } => {}
        other => panic!("expected Op::UserTurn, got {other:?}"),
    }
    assert!(drain_insert_history(&mut rx).is_empty());

    complete_user_message(&mut chat, "user-1", "queued while running");

    assert!(chat.input_queue.pending_steers.is_empty());
    let inserted = drain_insert_history(&mut rx);
    assert_eq!(inserted.len(), 1);
    assert!(lines_to_single_string(&inserted[0]).contains("queued while running"));
}

#[tokio::test]
async fn steer_enter_uses_pending_steers_while_final_answer_stream_is_active() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.on_task_started();
    // Keep the assistant stream open (no commit tick/finalize) to model the repro window:
    // user presses Enter while the final answer is still streaming.
    chat.on_agent_message_delta("Final answer line\n".to_string());

    chat.bottom_pane.set_composer_text(
        "queued while streaming".to_string(),
        Vec::new(),
        Vec::new(),
    );
    chat.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert!(chat.input_queue.queued_user_messages.is_empty());
    assert_eq!(chat.input_queue.pending_steers.len(), 1);
    assert_eq!(
        chat.input_queue
            .pending_steers
            .front()
            .unwrap()
            .user_message
            .text,
        "queued while streaming"
    );
    match next_submit_op(&mut op_rx) {
        Op::UserTurn { .. } => {}
        other => panic!("expected Op::UserTurn, got {other:?}"),
    }
    assert!(drain_insert_history(&mut rx).is_empty());

    complete_user_message(&mut chat, "user-1", "queued while streaming");

    assert!(chat.input_queue.pending_steers.is_empty());
    let inserted = drain_insert_history(&mut rx);
    assert_eq!(inserted.len(), 1);
    assert!(lines_to_single_string(&inserted[0]).contains("queued while streaming"));
}

#[tokio::test]
async fn failed_pending_steer_submit_does_not_add_pending_preview() {
    let (mut chat, mut rx, op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.on_task_started();
    drop(op_rx);

    chat.bottom_pane.set_composer_text(
        "queued while streaming".to_string(),
        Vec::new(),
        Vec::new(),
    );
    chat.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert!(chat.input_queue.pending_steers.is_empty());
    assert!(chat.input_queue.queued_user_messages.is_empty());
    assert!(drain_insert_history(&mut rx).is_empty());
}

#[tokio::test]
async fn item_completed_only_pops_front_pending_steer() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.input_queue
        .pending_steers
        .push_back(pending_steer("first"));
    chat.input_queue
        .pending_steers
        .push_back(pending_steer("second"));
    chat.refresh_pending_input_preview();

    complete_user_message(&mut chat, "user-other", "other");

    assert_eq!(chat.input_queue.pending_steers.len(), 2);
    assert_eq!(
        chat.input_queue
            .pending_steers
            .front()
            .unwrap()
            .user_message
            .text,
        "first"
    );
    let inserted = drain_insert_history(&mut rx);
    assert_eq!(inserted.len(), 1);
    assert!(lines_to_single_string(&inserted[0]).contains("other"));

    complete_user_message(&mut chat, "user-first", "first");

    assert_eq!(chat.input_queue.pending_steers.len(), 1);
    assert_eq!(
        chat.input_queue
            .pending_steers
            .front()
            .unwrap()
            .user_message
            .text,
        "second"
    );
    let inserted = drain_insert_history(&mut rx);
    assert_eq!(inserted.len(), 1);
    assert!(lines_to_single_string(&inserted[0]).contains("first"));
}

#[tokio::test(flavor = "multi_thread")]
async fn item_completed_pops_pending_steer_with_local_image_and_text_elements() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.on_task_started();

    let temp = tempdir().expect("tempdir");
    let image_path = temp.path().join("pending-steer.png");
    const TINY_PNG_BYTES: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 11, 73, 68, 65, 84, 120, 156, 99, 96, 0, 2, 0, 0, 5, 0,
        1, 122, 94, 171, 63, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    std::fs::write(&image_path, TINY_PNG_BYTES).expect("write image");

    let text = "note".to_string();
    let text_elements = vec![TextElement::new((0..4).into(), Some("note".to_string()))];
    chat.submit_user_message(UserMessage {
        text: text.clone(),
        local_images: vec![LocalImageAttachment {
            placeholder: "[Image #1]".to_string(),
            path: image_path,
        }],
        remote_image_urls: Vec::new(),
        text_elements,
        mention_bindings: Vec::new(),
    });

    match next_submit_op(&mut op_rx) {
        Op::UserTurn { .. } => {}
        other => panic!("expected Op::UserTurn, got {other:?}"),
    }

    assert_eq!(chat.input_queue.pending_steers.len(), 1);
    let pending = chat.input_queue.pending_steers.front().unwrap();
    assert_eq!(pending.user_message.local_images.len(), 1);
    assert_eq!(pending.user_message.text_elements.len(), 1);
    assert_eq!(pending.compare_key.message, text);
    assert_eq!(pending.compare_key.image_count, 1);

    complete_user_message_for_inputs(
        &mut chat,
        "user-1",
        vec![
            UserInput::Image {
                image: ImageReference::Inline {
                    url: "data:image/png;base64,placeholder".to_string(),
                },
                detail: None,
            },
            UserInput::Text {
                text,
                text_elements: Vec::new(),
            },
        ],
    );

    assert!(chat.input_queue.pending_steers.is_empty());

    let mut user_cell = None;
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = ev
            && let Some(cell) = cell.as_any().downcast_ref::<UserHistoryCell>()
        {
            user_cell = Some((
                cell.message.clone(),
                cell.text_elements.clone(),
                cell.local_image_paths.clone(),
                cell.remote_image_urls.clone(),
            ));
            break;
        }
    }

    let (stored_message, stored_elements, stored_images, stored_remote_image_urls) =
        user_cell.expect("expected pending steer user history cell");
    assert_eq!(stored_message, "note");
    assert_eq!(
        stored_elements,
        vec![TextElement::new((0..4).into(), Some("note".to_string()))]
    );
    assert_eq!(stored_images.len(), 1);
    assert!(stored_images[0].ends_with("pending-steer.png"));
    assert!(stored_remote_image_urls.is_empty());
}

#[tokio::test]
async fn steer_enter_during_final_stream_preserves_follow_up_prompts_in_order() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.on_task_started();
    // Simulate "dead mode" repro timing by keeping a final-answer stream active while the
    // user submits multiple follow-up prompts.
    chat.on_agent_message_delta("Final answer line\n".to_string());

    chat.bottom_pane
        .set_composer_text("first follow-up".to_string(), Vec::new(), Vec::new());
    chat.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    chat.bottom_pane
        .set_composer_text("second follow-up".to_string(), Vec::new(), Vec::new());
    chat.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert!(chat.input_queue.queued_user_messages.is_empty());
    assert_eq!(chat.input_queue.pending_steers.len(), 2);
    assert_eq!(
        chat.input_queue
            .pending_steers
            .front()
            .unwrap()
            .user_message
            .text,
        "first follow-up"
    );
    assert_eq!(
        chat.input_queue
            .pending_steers
            .back()
            .unwrap()
            .user_message
            .text,
        "second follow-up"
    );

    let first_items = match next_submit_op(&mut op_rx) {
        Op::UserTurn { items, .. } => items,
        other => panic!("expected Op::UserTurn, got {other:?}"),
    };
    assert_eq!(
        first_items,
        vec![UserInput::Text {
            text: "first follow-up".to_string(),
            text_elements: Vec::new(),
        }]
    );
    let second_items = match next_submit_op(&mut op_rx) {
        Op::UserTurn { items, .. } => items,
        other => panic!("expected Op::UserTurn, got {other:?}"),
    };
    assert_eq!(
        second_items,
        vec![UserInput::Text {
            text: "second follow-up".to_string(),
            text_elements: Vec::new(),
        }]
    );
    assert!(drain_insert_history(&mut rx).is_empty());

    complete_user_message(&mut chat, "user-1", "first follow-up");

    assert_eq!(chat.input_queue.pending_steers.len(), 1);
    assert_eq!(
        chat.input_queue
            .pending_steers
            .front()
            .unwrap()
            .user_message
            .text,
        "second follow-up"
    );
    let first_insert = drain_insert_history(&mut rx);
    assert_eq!(first_insert.len(), 1);
    assert!(lines_to_single_string(&first_insert[0]).contains("first follow-up"));

    complete_user_message(&mut chat, "user-2", "second follow-up");

    assert!(chat.input_queue.pending_steers.is_empty());
    let second_insert = drain_insert_history(&mut rx);
    assert_eq!(second_insert.len(), 1);
    assert!(lines_to_single_string(&second_insert[0]).contains("second follow-up"));
}
