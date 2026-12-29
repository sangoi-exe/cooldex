//! Observe actual submissions and restored drafts when a permission popup delays release.

use super::*;
use pretty_assertions::assert_eq;

async fn settle_with_permissions_open(
    app: &mut App,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    ops: &mut tokio::sync::mpsc::UnboundedReceiver<Op>,
    notifications: [ServerNotification; 2],
) -> Result<()> {
    let mut server = start_config_write_test_app_server(app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.chat_widget.apply_external_edit("/permissions".into());
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let mut opened = false;
    while let Ok(event) = events.try_recv() {
        match event {
            AppEvent::OpenPermissionsPopup => {
                Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
                opened = true;
            }
            AppEvent::CodexOp(Op::UserTurn { .. })
            | AppEvent::SubmitThreadOp {
                op: Op::UserTurn { .. },
                ..
            } => panic!("unexpected submission before settlement"),
            _ => {}
        }
    }
    assert!(opened && !app.chat_widget.no_modal_or_popup_active());
    app.chat_widget.apply_external_edit("draft".into());
    for notification in notifications {
        app.chat_widget
            .handle_server_notification(notification, None);
    }
    assert!(
        !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
    );
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    let mut closed = false;
    let mut settled = false;
    while let Ok(event) = events.try_recv() {
        match event {
            AppEvent::SettingsSelectionClosed => closed = true,
            AppEvent::SettingsSelectionSettled => {
                assert!(closed);
                settled = true;
            }
            AppEvent::CodexOp(Op::UserTurn { .. })
            | AppEvent::SubmitThreadOp {
                op: Op::UserTurn { .. },
                ..
            } => panic!("unexpected posted submission"),
            _ => continue,
        }
        Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
    }
    assert!(settled && app.chat_widget.no_modal_or_popup_active());
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn permissions_dismissal_never_substitutes_edits_for_a_confirmed_retry() -> Result<()> {
    for (early, survivor) in [(true, false), (false, false), (false, true)] {
        let (mut app, mut events, mut ops) = Box::pin(make_test_app_with_channels()).await;
        let id = ThreadId::new();
        app.chat_widget
            .handle_thread_session_quiet(test_thread_session(id, app.config.cwd.to_path_buf()));
        app.chat_widget
            .handle_server_notification(turn_started_notification(id, "turn"), None);
        app.chat_widget.apply_external_edit("queued".into());
        app.chat_widget.handle_key_event(KeyCode::Tab.into());
        app.chat_widget.apply_external_edit("rejected".into());
        app.chat_widget.handle_key_event(KeyCode::Enter.into());
        let _ = next_user_turn_op(&mut ops);
        assert!(app.chat_widget.enqueue_rejected_steer(None));
        app.chat_widget.apply_external_edit("confirmed".into());
        app.chat_widget.handle_key_event(KeyCode::Enter.into());
        let confirmed = next_user_turn_op(&mut ops);
        if survivor {
            app.chat_widget.apply_external_edit("survivor".into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
            let _ = next_user_turn_op(&mut ops);
        }
        app.chat_widget.handle_key_event(KeyCode::Esc.into());
        assert!(std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::Interrupt)));
        let receipt = steer_receipt(id, "turn", "user", confirmed);
        let terminal = turn_completed_notification(id, "turn", TurnStatus::Interrupted);
        let notifications = if early {
            [receipt, terminal]
        } else {
            [terminal, receipt]
        };
        settle_with_permissions_open(&mut app, &mut events, &mut ops, notifications).await?;
        if survivor {
            let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
                unreachable!()
            };
            assert_eq!(
                items,
                [UserInput::Text {
                    text: "survivor".into(),
                    text_elements: vec![]
                }]
            );
            assert_eq!(
                app.chat_widget.queued_user_message_texts(),
                ["rejected", "queued"]
            );
            assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
        } else {
            assert!(app.chat_widget.queued_user_message_texts().is_empty());
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "rejected\nqueued\ndraft"
            );
        }
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
    }
    Ok(())
}

// Merge-safety anchor: after the first answer starts a new turn, the old answer's receipt no longer controls that turn's edits.
#[tokio::test]
async fn permissions_dismissal_after_first_answer_retry_respects_the_new_turn() -> Result<()> {
    use codex_app_server_protocol::ItemCompletedNotification;
    use codex_app_server_protocol::TurnInputSource;
    use codex_protocol::items::AsyncUserInputQuestion;

    for (interrupted, early) in [(false, true), (false, false), (true, true), (true, false)] {
        let (mut app, mut events, mut ops) = Box::pin(make_test_app_with_channels()).await;
        let id = ThreadId::new();
        app.chat_widget
            .handle_thread_session_quiet(test_thread_session(id, app.config.cwd.to_path_buf()));
        app.chat_widget
            .handle_server_notification(turn_started_notification(id, "original"), None);
        app.chat_widget.handle_server_notification(
            ServerNotification::ItemCompleted(ItemCompletedNotification::new(
                id.to_string(),
                "original".into(),
                ThreadItemPayload::AgentMessage {
                    id: "questions".into(),
                    text: String::new(),
                    phase: None,
                    memory_citation: None,
                    delivery: None,
                    questions: Some(vec![
                        AsyncUserInputQuestion {
                            title: "Which way?".into(),
                            options: None,
                        },
                        AsyncUserInputQuestion {
                            title: "Any details?".into(),
                            options: None,
                        },
                    ]),
                },
                None,
                0,
            )),
            None,
        );
        app.chat_widget
            .handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        for answer in ["North", "Bring a map"] {
            app.chat_widget.handle_paste(answer.into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
        }
        let Op::UserTurn {
            items: first,
            client_user_message_id: original_id,
            input_source: Some(TurnInputSource::AsyncQuestionAnswer),
            ..
        } = next_user_turn_op(&mut ops)
        else {
            panic!("expected the first answer");
        };
        let [UserInput::Text { text, .. }] = first.as_slice() else {
            panic!("expected a single first answer");
        };
        assert_eq!(
            crate::async_question_reply::display_text(text).as_deref(),
            Some("> Which way?\n\nNorth")
        );
        let second = next_user_turn_op(&mut ops);
        let Op::UserTurn {
            items,
            input_source: Some(TurnInputSource::AsyncQuestionAnswer),
            ..
        } = &second
        else {
            panic!("expected the second answer");
        };
        let [UserInput::Text { text, .. }] = items.as_slice() else {
            panic!("expected a single answer envelope");
        };
        assert_eq!(
            crate::async_question_reply::display_text(text).as_deref(),
            Some("> Any details?\n\nBring a map")
        );
        let second_text = text.clone();
        let second_receipt = steer_receipt(id, "original", "second-answer", second);
        app.chat_widget.handle_key_event(KeyCode::Esc.into());
        assert!(std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::Interrupt)));
        app.chat_widget.handle_server_notification(
            turn_completed_notification(id, "original", TurnStatus::Interrupted),
            None,
        );
        let Op::UserTurn {
            items,
            client_user_message_id,
            input_source: Some(TurnInputSource::AsyncQuestionAnswer),
            ..
        } = next_user_turn_op(&mut ops)
        else {
            panic!("expected a fresh start for the first answer");
        };
        assert_ne!(client_user_message_id, original_id);
        assert_eq!(items, first);
        assert_eq!(
            app.chat_widget.queued_user_message_texts(),
            [second_text.as_str()]
        );
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        app.chat_widget
            .handle_server_notification(turn_started_notification(id, "retry"), None);
        app.chat_widget.apply_external_edit("queued".into());
        app.chat_widget.handle_key_event(KeyCode::Tab.into());
        let (receipt, status) = if interrupted {
            app.chat_widget.apply_external_edit("new steer".into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
            let steer = next_user_turn_op(&mut ops);
            app.chat_widget.handle_key_event(KeyCode::Esc.into());
            assert!(
                std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::Interrupt))
            );
            (
                steer_receipt(id, "retry", "new-steer", steer),
                TurnStatus::Interrupted,
            )
        } else {
            (second_receipt.clone(), TurnStatus::Completed)
        };
        let terminal = turn_completed_notification(id, "retry", status);
        let notifications = if early {
            [receipt, terminal]
        } else {
            [terminal, receipt]
        };
        settle_with_permissions_open(&mut app, &mut events, &mut ops, notifications).await?;
        if interrupted {
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "queued\ndraft"
            );
            assert_eq!(app.chat_widget.queued_user_message_texts(), [second_text]);
            assert!(
                app.chat_widget
                    .capture_thread_input_state()
                    .unwrap()
                    .has_manual_hold()
            );
            app.chat_widget
                .handle_server_notification(second_receipt, None);
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "queued\ndraft"
            );
        } else {
            let Op::UserTurn {
                items,
                input_source,
                ..
            } = next_user_turn_op(&mut ops)
            else {
                panic!("expected the new turn's queued prompt");
            };
            assert_eq!(input_source, None);
            assert_eq!(
                items,
                [UserInput::Text {
                    text: "queued".into(),
                    text_elements: vec![]
                }]
            );
            assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
        }
        assert!(app.chat_widget.queued_user_message_texts().is_empty());
        assert!(
            !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
        );
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                event,
                AppEvent::CodexOp(Op::UserTurn { .. })
                    | AppEvent::SubmitThreadOp {
                        op: Op::UserTurn { .. },
                        ..
                    }
            ))
        );
    }
    Ok(())
}
