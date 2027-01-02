use super::*;
use codex_app_server_protocol::TurnInputSource;
use codex_protocol::items::AsyncUserInputQuestion;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc::UnboundedReceiver;

fn rejected_history() -> UserMessageHistoryRecord {
    UserMessageHistoryRecord::Override(UserMessageHistoryOverride {
        text: "original rejected edit".into(),
        text_elements: vec![],
    })
}

async fn restore_rejected_input(chat: &mut ChatWidget) {
    let (mut before, _events, mut ops) = make_chatwidget_manual(None).await;
    before.thread_id = chat.thread_id;
    handle_turn_started(&mut before, "old");
    assert!(before.submit_user_message_with_history_record(
        UserMessage::from("rejected wire text"),
        rejected_history(),
    ));
    let _ = next_submit_op(&mut ops);
    assert!(before.enqueue_rejected_steer(None));
    before.pause_for_disconnect();
    let mut parked = before.capture_thread_input_state().unwrap();
    parked.reconnect_pending = true;
    parked.settle_input_terminals(
        &HashMap::from([("old", AppServerTurnStatus::Interrupted)]),
        &Default::default(),
    );
    chat.restore_reconnected_input(Some(parked), &[]);
    assert_rejected_input_held(chat);
}

fn assert_rejected_input_held(chat: &mut ChatWidget) {
    let state = chat.capture_thread_input_state().unwrap();
    assert!(state.has_manual_hold());
    assert!(state.pending_steers.is_empty());
    assert_eq!(chat.queued_user_message_texts(), ["rejected wire text"]);
    assert_eq!(
        state.queued_user_messages[0].source,
        UserMessageSource::Prompt
    );
    assert_eq!(
        state.queued_user_messages[0].history_record,
        rejected_history()
    );
    assert!(!chat.maybe_send_next_queued_input());
}

fn start_explicit_turn(chat: &mut ChatWidget, ops: &mut UnboundedReceiver<Op>, turn: &str) {
    chat.apply_external_edit("new work".into());
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let Op::UserTurn { items, .. } = next_submit_op(ops) else {
        unreachable!()
    };
    assert_matches!(items.as_slice(), [UserInput::Text { text, .. }] if text == "new work");
    handle_turn_started(chat, turn);
}

fn submit_answer(
    chat: &mut ChatWidget,
    ops: &mut UnboundedReceiver<Op>,
    owner: &str,
) -> (String, Vec<UserInput>) {
    chat.add_async_questions(
        owner,
        "question",
        &[AsyncUserInputQuestion {
            title: "Which way?".into(),
            options: None,
        }],
    );
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    chat.bottom_pane.handle_paste("North".into());
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let Op::UserTurn {
        items,
        client_user_message_id,
        input_source,
        ..
    } = next_submit_op(ops)
    else {
        unreachable!()
    };
    assert_eq!(input_source, Some(TurnInputSource::AsyncQuestionAnswer));
    let [UserInput::Text { text, .. }] = items.as_slice() else {
        panic!("expected one answer envelope")
    };
    assert_eq!(
        crate::async_question_reply::display_text(text).as_deref(),
        Some("> Which way?\n\nNorth")
    );
    (client_user_message_id, items)
}

fn confirm_answer(chat: &mut ChatWidget, owner: &str, client: &str, items: &[UserInput]) {
    chat.handle_thread_item(
        AppServerThreadItemPayload::UserMessage {
            id: "answer-receipt".into(),
            client_id: Some(client.into()),
            content: items.to_vec(),
        },
        owner.into(),
        ThreadItemRenderSource::Live,
    );
}

#[tokio::test]
async fn interrupted_answer_receipt_releases_only_its_own_hold() {
    for older_rejection in [false, true] {
        let (mut chat, _events, mut ops) = make_chatwidget_manual(None).await;
        chat.thread_id = Some(ThreadId::new());
        if older_rejection {
            restore_rejected_input(&mut chat).await;
        }
        handle_turn_started(&mut chat, "A");
        let (client, items) = submit_answer(&mut chat, &mut ops, "A");
        handle_turn_interrupted(&mut chat, "A");
        assert_eq!(chat.composer_text_with_pending(), "");
        let interrupted = chat.capture_thread_input_state().unwrap();
        assert!(interrupted.has_manual_hold());
        assert!(
            interrupted
                .queued_user_messages
                .iter()
                .any(|entry| entry.source == UserMessageSource::QuestionAnswer)
        );
        assert_no_submit_op(&mut ops);

        start_explicit_turn(&mut chat, &mut ops, "B");
        chat.apply_external_edit("new follow-up".into());
        chat.handle_key_event(KeyEvent::from(KeyCode::Tab));
        chat.apply_external_edit("draft".into());
        for _ in 0..2 {
            confirm_answer(&mut chat, "A", &client, &items);
            assert_eq!(chat.composer_text_with_pending(), "draft");
            let state = chat.capture_thread_input_state().unwrap();
            assert_eq!(state.has_manual_hold(), older_rejection);
            assert!(
                state
                    .queued_user_messages
                    .iter()
                    .all(|entry| entry.source == UserMessageSource::Prompt)
            );
            assert_no_submit_op(&mut ops);
        }
        handle_turn_completed(&mut chat, "B", None);
        let Op::UserTurn {
            items,
            input_source,
            ..
        } = next_submit_op(&mut ops)
        else {
            unreachable!()
        };
        assert_eq!(input_source, None);
        assert_matches!(items.as_slice(), [UserInput::Text { text, .. }] if text == "new follow-up");
        handle_turn_started(&mut chat, "C");
        handle_turn_completed(&mut chat, "C", None);
        assert_eq!(chat.composer_text_with_pending(), "draft");
        if older_rejection {
            assert_rejected_input_held(&mut chat);
        } else {
            assert!(chat.queued_user_message_texts().is_empty());
        }
        assert_no_submit_op(&mut ops);
    }
}

enum Receipts {
    BeforeCompletion,
    AfterCompletion,
    SurvivingSecond,
    FirstThenSecond,
    SecondThenFirst,
    Grouped,
}

enum Release {
    AfterReceipts,
    Settings,
    Running,
    Reconnect,
}

#[tokio::test]
async fn unreleased_retry_only_recovers_edits_from_its_interruption() {
    use Receipts::*;
    use Release::*;
    check_retry_recovery([
        (BeforeCompletion, AfterReceipts),
        (AfterCompletion, AfterReceipts),
        (SurvivingSecond, AfterReceipts),
        (FirstThenSecond, AfterReceipts),
        (SecondThenFirst, AfterReceipts),
        (Grouped, AfterReceipts),
        (FirstThenSecond, Settings),
        (SecondThenFirst, Settings),
        (Grouped, Settings),
    ])
    .await;
}

#[tokio::test]
async fn running_turn_recovers_first_then_second_in_queue_order() {
    check_retry_recovery([(Receipts::FirstThenSecond, Release::Running)]).await;
}

#[tokio::test]
async fn running_turn_recovers_second_then_first_in_queue_order() {
    check_retry_recovery([(Receipts::SecondThenFirst, Release::Running)]).await;
}

#[tokio::test]
async fn running_turn_recovers_grouped_receipts_in_queue_order() {
    check_retry_recovery([(Receipts::Grouped, Release::Running)]).await;
}

#[tokio::test]
async fn primary_reconnect_preserves_first_then_second_receipt_order() {
    check_retry_recovery([(Receipts::FirstThenSecond, Release::Reconnect)]).await;
}

#[tokio::test]
async fn primary_reconnect_preserves_second_then_first_receipt_order() {
    check_retry_recovery([(Receipts::SecondThenFirst, Release::Reconnect)]).await;
}

async fn check_retry_recovery(cases: impl IntoIterator<Item = (Receipts, Release)>) {
    use Receipts::*;
    for (order, release) in cases {
        let settings = matches!(release, Release::Settings);
        let running = matches!(release, Release::Running | Release::Reconnect);
        let cancel_both = matches!(order, FirstThenSecond | SecondThenFirst | Grouped);
        let second_interrupt = !matches!(order, BeforeCompletion | AfterCompletion);
        let (mut chat, mut events, mut ops) = make_chatwidget_manual(None).await;
        chat.thread_id = Some(ThreadId::new());
        chat.apply_external_edit("uncertain opener".into());
        chat.handle_key_event(KeyCode::Enter.into());
        let Op::UserTurn {
            client_user_message_id: opener,
            items: opening,
            ..
        } = next_submit_op(&mut ops)
        else {
            unreachable!()
        };
        chat.retire_archived_input();
        assert!(chat.input_queue.has_unconfirmed_messages());
        handle_turn_started(&mut chat, "A");
        assert!(chat.submit_user_message_with_history_record(
            UserMessage::from("wire rejection"),
            rejected_history(),
        ));
        let _ = next_submit_op(&mut ops);
        assert!(chat.enqueue_rejected_steer(None));
        if cancel_both {
            assert!(chat.queue_user_message_with_options_and_source(
                UserMessage::from("separate answer"),
                QueuedInputAction::Plain,
                Vec::new(),
                UserMessageSource::QuestionAnswer,
            ));
        }
        chat.apply_external_edit("first queued".into());
        chat.handle_key_event(KeyCode::Tab.into());
        chat.apply_external_edit("selected".into());
        chat.handle_key_event(KeyCode::Enter.into());
        let Op::UserTurn {
            client_user_message_id: selected,
            items,
            ..
        } = next_submit_op(&mut ops)
        else {
            unreachable!()
        };
        chat.handle_key_event(KeyCode::Esc.into());
        next_interrupt_op(&mut ops);
        handle_turn_interrupted(&mut chat, "A");
        assert_no_submit_op(&mut ops);

        // An uncertain opener blocks automatic release, not an explicit new turn.
        start_explicit_turn(&mut chat, &mut ops, "B");
        chat.apply_external_edit("later queued".into());
        chat.handle_key_event(KeyCode::Tab.into());
        let confirm_first = |chat: &mut ChatWidget| {
            chat.on_committed_user_message(&items, Some(&selected), false, "A", "first-steer");
        };
        if second_interrupt {
            assert!(chat.submit_user_message_with_history_record(
                UserMessage::from("later rejected"),
                UserMessageHistoryRecord::Override(UserMessageHistoryOverride {
                    text: "later rejected edit".into(),
                    text_elements: vec![],
                }),
            ));
            let _ = next_submit_op(&mut ops);
            assert!(chat.enqueue_rejected_steer(None));
            chat.apply_external_edit("second selected".into());
            chat.handle_key_event(KeyCode::Enter.into());
            let Op::UserTurn {
                client_user_message_id: second,
                items: later_items,
                ..
            } = next_submit_op(&mut ops)
            else {
                unreachable!()
            };
            chat.handle_key_event(KeyCode::Esc.into());
            next_interrupt_op(&mut ops);
            if settings {
                chat.dispatch_command(SlashCommand::Permissions);
                assert!(
                    std::iter::from_fn(|| events.try_recv().ok())
                        .any(|event| matches!(event, AppEvent::OpenPermissionsPopup))
                );
                chat.permission_popup_pending = false;
                chat.apply_external_edit("existing draft".into());
                chat.permission_discovery = Some(
                    crate::permission_discovery::PermissionDiscovery::local(&chat.config),
                );
                chat.open_permissions_popup();
                assert!(chat.bottom_pane.has_active_view());
            }
            handle_turn_interrupted(&mut chat, "B");
            if running {
                start_explicit_turn(&mut chat, &mut ops, "C");
            }
            if settings || running {
                chat.on_committed_user_message(&opening, Some(&opener), false, "older", "opener");
            }
            let confirm_second = |chat: &mut ChatWidget| {
                chat.on_committed_user_message(
                    &later_items,
                    Some(&second),
                    false,
                    "B",
                    "second-steer",
                );
            };
            match order {
                Grouped if running => {
                    chat.reconcile_recovered_messages(&[selected.clone(), second.clone()]);
                }
                Grouped => {
                    let mut parked = chat.capture_thread_input_state().unwrap();
                    parked.settle_input_terminals(
                        &HashMap::new(),
                        &std::collections::HashSet::from([selected.as_str(), second.as_str()]),
                    );
                    chat.restore_reconnected_input(Some(parked), &[]);
                }
                FirstThenSecond | SecondThenFirst => {
                    let first_is_a = matches!(order, FirstThenSecond);
                    if first_is_a {
                        confirm_first(&mut chat);
                    } else {
                        confirm_second(&mut chat);
                    }
                    if running {
                        assert_eq!(chat.composer_text_with_pending(), "");
                        assert_no_submit_op(&mut ops);
                    }
                    if matches!(release, Release::Reconnect) {
                        Box::pin(
                            chat.reconnect_primary_between_retry_receipts(&mut events, &mut ops),
                        )
                        .await;
                        assert_eq!(chat.composer_text_with_pending(), "");
                        assert_no_submit_op(&mut ops);
                    }
                    if first_is_a {
                        confirm_second(&mut chat);
                    } else {
                        confirm_first(&mut chat);
                    }
                }
                SurvivingSecond => confirm_first(&mut chat),
                _ => unreachable!(),
            }
        } else {
            if matches!(order, BeforeCompletion) {
                confirm_first(&mut chat);
            }
            handle_turn_completed(&mut chat, "B", None);
            if matches!(order, AfterCompletion) {
                confirm_first(&mut chat);
            }
        }
        assert_no_submit_op(&mut ops);
        let draft = if settings { "existing draft" } else { "" };
        if !running {
            assert_eq!(chat.composer_text_with_pending(), draft);
        }
        if settings {
            assert!(chat.bottom_pane.has_active_view());
            chat.handle_key_event(KeyCode::Esc.into());
            assert!(
                std::iter::from_fn(|| events.try_recv().ok())
                    .any(|event| matches!(event, AppEvent::SettingsSelectionClosed))
            );
            assert_eq!(chat.composer_text_with_pending(), draft);
            chat.set_queue_autosend_suppressed(false);
        } else if !running {
            chat.on_committed_user_message(&opening, Some(&opener), false, "older", "opener");
        }
        if cancel_both {
            assert_eq!(
                chat.composer_text_with_pending(),
                if settings {
                    "original rejected edit\nlater rejected edit\nfirst queued\nlater queued\nexisting draft"
                } else {
                    "original rejected edit\nlater rejected edit\nfirst queued\nlater queued"
                }
            );
            assert_eq!(chat.queued_user_message_texts(), ["separate answer"]);
            assert!(chat.input_queue.has_manual_hold());
            assert!(!chat.maybe_send_next_queued_input());
            assert_no_submit_op(&mut ops);
            if running {
                handle_turn_completed(&mut chat, "C", None);
                assert_no_submit_op(&mut ops);
                chat.handle_key_event(KeyCode::Enter.into());
                let Op::UserTurn {
                    items,
                    input_source,
                    ..
                } = next_submit_op(&mut ops)
                else {
                    unreachable!()
                };
                assert_eq!(input_source, None);
                assert_matches!(items.as_slice(), [UserInput::Text { text, .. }] if text == "original rejected edit\nlater rejected edit\nfirst queued\nlater queued");
                assert_eq!(chat.queued_user_message_texts(), ["separate answer"]);
                assert_no_submit_op(&mut ops);
            }
            continue;
        }
        assert_eq!(
            chat.composer_text_with_pending(),
            "original rejected edit\nfirst queued"
        );
        let expected: &[&str] = if second_interrupt {
            &["second selected", "later rejected", "later queued"]
        } else {
            &["later queued"]
        };
        for &text in expected {
            let Op::UserTurn { items, .. } = next_submit_op(&mut ops) else {
                unreachable!()
            };
            assert_matches!(items.as_slice(), [UserInput::Text { text: sent, .. }] if sent == text);
            assert_no_submit_op(&mut ops);
            handle_turn_started(&mut chat, text);
            handle_turn_completed(&mut chat, text, None);
        }
        assert_no_submit_op(&mut ops);
    }
}

#[tokio::test]
async fn retried_inline_side_steer_stays_literal() {
    for (rejected, after_answer) in [(true, false), (false, false), (false, true)] {
        let (mut chat, _events, mut ops) = make_chatwidget_manual(None).await;
        chat.thread_id = Some(ThreadId::new());
        handle_turn_started(&mut chat, "A");
        if after_answer {
            submit_answer(&mut chat, &mut ops, "A");
        }
        chat.submit_user_message_as_plain_user_turn("!echo hello".into());
        let Op::UserTurn {
            items: original, ..
        } = next_submit_op(&mut ops)
        else {
            unreachable!()
        };
        if rejected {
            assert!(chat.enqueue_rejected_steer(None));
            handle_turn_completed(&mut chat, "A", None);
        } else {
            chat.handle_key_event(KeyEvent::from(KeyCode::Esc));
            next_interrupt_op(&mut ops);
            handle_turn_interrupted(&mut chat, "A");
            if after_answer {
                assert_matches!(
                    next_submit_op(&mut ops),
                    Op::UserTurn {
                        input_source: Some(TurnInputSource::AsyncQuestionAnswer),
                        ..
                    }
                );
                let fork = chat.capture_thread_input_state().unwrap().for_fork();
                assert_matches!(
                    fork.queued_user_messages[0].delivery,
                    MessageDelivery::Held(None)
                );
                handle_turn_started(&mut chat, "answer");
                handle_turn_completed(&mut chat, "answer", None);
            }
        }
        let retried = std::iter::from_fn(|| ops.try_recv().ok())
            .find(|op| matches!(op, Op::UserTurn { .. } | Op::RunUserShellCommand { .. }));
        assert_matches!(retried, Some(Op::UserTurn { items, .. }) if items == original);
    }
}

#[tokio::test]
async fn recovered_inline_side_steer_stays_literal_after_edit_and_recapture() {
    for (held, draft) in [(false, ""), (false, "existing draft"), (true, "")] {
        let (mut chat, _events, mut ops) = make_chatwidget_manual(None).await;
        chat.thread_id = Some(ThreadId::new());
        handle_turn_started(&mut chat, "A");
        chat.submit_user_message_as_plain_user_turn("!echo hello".into());
        let Op::UserTurn { items, .. } = next_submit_op(&mut ops) else {
            unreachable!()
        };
        assert_matches!(items.as_slice(), [UserInput::Text { text, .. }] if text == "!echo hello");
        if held {
            assert!(chat.enqueue_rejected_steer(None));
            chat.pause_for_disconnect();
            let mut parked = chat.capture_thread_input_state().unwrap();
            parked.reconnect_pending = true;
            parked.settle_input_terminals(
                &HashMap::from([("A", AppServerTurnStatus::Interrupted)]),
                &Default::default(),
            );
            let (mut restored, _events, mut restored_ops) = make_chatwidget_manual(None).await;
            restored.thread_id = chat.thread_id;
            restored.restore_reconnected_input(Some(parked), &[]);
            assert!(!restored.maybe_send_next_queued_input());
            assert_eq!(restored.queued_user_message_texts(), ["!echo hello"]);
            restored.chat_keymap.edit_queued_message = vec![crate::key_hint::alt(KeyCode::Up)];
            restored.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
            assert_no_submit_op(&mut restored_ops);
            chat = restored;
        } else {
            chat.apply_external_edit(draft.into());
            handle_turn_interrupted(&mut chat, "A");
        }
        let text = if draft.is_empty() {
            "!echo hello"
        } else {
            "!echo hello\nexisting draft"
        };
        assert_eq!(chat.composer_text_with_pending(), text);
        assert!(chat.queued_user_message_texts().is_empty());
        chat.insert_str(" edited");
        let saved = chat.capture_thread_input_state();
        let (mut returned, _events, mut submissions) = make_chatwidget_manual(None).await;
        returned.thread_id = chat.thread_id;
        returned.restore_thread_input_state(
            saved,
            ThreadInputStateRestoreMode {
                preserve_in_flight_turn: false,
            },
        );
        assert_eq!(
            returned.composer_text_with_pending(),
            format!("{text} edited")
        );
        returned.handle_key_event(KeyEvent::from(KeyCode::Enter));
        let sent = std::iter::from_fn(|| submissions.try_recv().ok())
            .filter(|op| matches!(op, Op::UserTurn { .. } | Op::RunUserShellCommand { .. }))
            .collect::<Vec<_>>();
        let [Op::UserTurn { items, .. }] = sent.as_slice() else {
            panic!("expected exactly one literal model submission, got {sent:?}");
        };
        assert_eq!(
            items.as_slice(),
            [UserInput::Text {
                text: format!("{text} edited"),
                text_elements: vec![]
            }]
        );
    }
}

#[tokio::test]
async fn intentional_shell_draft_survives_thread_recapture() {
    let (mut chat, _events, _ops) = make_chatwidget_manual(None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.bottom_pane
        .set_composer_text("!pwd".into(), vec![], vec![]);
    let saved = chat.capture_thread_input_state();
    let (mut returned, _events, mut ops) = make_chatwidget_manual(None).await;
    returned.thread_id = chat.thread_id;
    returned.restore_thread_input_state(
        saved,
        ThreadInputStateRestoreMode {
            preserve_in_flight_turn: false,
        },
    );
    returned.handle_key_event(KeyEvent::from(KeyCode::Enter));
    assert_matches!(ops.try_recv(), Ok(Op::RunUserShellCommand { command }) if command == "pwd");
}

#[tokio::test]
async fn esc_retries_only_the_elected_answer_not_a_held_rejection() {
    for (confirmed, earlier_prompt) in [(false, false), (true, false), (true, true)] {
        let (mut chat, _events, mut ops) = make_chatwidget_manual(None).await;
        chat.thread_id = Some(ThreadId::new());
        restore_rejected_input(&mut chat).await;
        start_explicit_turn(&mut chat, &mut ops, "B");
        if earlier_prompt {
            chat.apply_external_edit("ordinary steer".into());
            chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
            let _ = next_submit_op(&mut ops);
        }
        let (client, original) = submit_answer(&mut chat, &mut ops, "B");
        assert_eq!(
            chat.input_queue.pending_steers.back().unwrap().client_id,
            client
        );
        chat.handle_key_event(KeyEvent::from(KeyCode::Esc));
        assert_matches!(
            std::iter::from_fn(|| ops.try_recv().ok())
                .find(|op| matches!(op, Op::Interrupt | Op::UserTurn { .. })),
            Some(Op::Interrupt)
        );
        assert_no_submit_op(&mut ops);
        if confirmed {
            confirm_answer(&mut chat, "B", &client, &original);
            assert_eq!(
                chat.input_queue.pending_steers.len(),
                usize::from(earlier_prompt)
            );
        }
        handle_turn_interrupted(&mut chat, "B");
        if !confirmed || earlier_prompt {
            let Op::UserTurn {
                items,
                input_source,
                ..
            } = next_submit_op(&mut ops)
            else {
                unreachable!()
            };
            if earlier_prompt {
                assert_eq!(input_source, None);
                assert_matches!(items.as_slice(), [UserInput::Text { text, .. }] if text == "ordinary steer");
            } else {
                assert_eq!(input_source, Some(TurnInputSource::AsyncQuestionAnswer));
                assert_eq!(items, original);
            }
            handle_turn_started(&mut chat, "retry");
            handle_turn_completed(&mut chat, "retry", None);
        }
        assert_rejected_input_held(&mut chat);
        assert_eq!(chat.composer_text_with_pending(), "");
        assert_no_submit_op(&mut ops);
    }
}
