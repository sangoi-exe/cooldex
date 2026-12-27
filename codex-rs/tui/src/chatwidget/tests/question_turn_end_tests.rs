//! Turn ends retire typed answers in the question editor without changing the main draft.

use super::*;
use codex_app_server_protocol::TurnInputSource;
use codex_protocol::items::AsyncUserInputQuestion;
use pretty_assertions::assert_eq;

fn questions(chat: &mut ChatWidget, message_id: &str, title: &str) {
    chat.add_async_questions(
        "turn",
        message_id,
        &[AsyncUserInputQuestion {
            title: title.into(),
            options: None,
        }],
    );
}

#[tokio::test]
async fn question_turn_end_keeps_shell_input_and_tagged_delivery_separate() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "turn");
    chat.bottom_pane
        .set_composer_text("!echo partial".into(), Vec::new(), Vec::new());
    questions(&mut chat, "question", "Which way?");
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    chat.bottom_pane.handle_paste("answer".into());
    handle_turn_completed(&mut chat, "turn", /*duration_ms*/ None);
    assert_retained_draft(&mut chat, "!echo partial");
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    assert_matches!(ops.try_recv(), Ok(Op::RunUserShellCommand { command }) if command == "echo partial");
    assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 1);
}

#[tokio::test]
async fn question_turn_end_retains_open_drafts_and_ignores_stale_completion() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.show_welcome_banner = false;
    handle_turn_started(&mut chat, "turn");
    chat.bottom_pane
        .record_replayed_user_message_history(crate::bottom_pane::HistoryEntry::new(
            "Earlier answer".into(),
        ));
    let element = TextElement::new((0..5).into(), Some("$tool".into()));
    chat.bottom_pane.set_composer_text(
        "$tool existing draft".into(),
        vec![element.clone()],
        Vec::new(),
    );
    chat.bottom_pane.set_composer_cursor(/*cursor*/ 0);
    questions(&mut chat, "first", "Which style?");
    questions(&mut chat, "second", "What budget?");
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    chat.bottom_pane.handle_paste("  Over-ear  ".into());
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    chat.bottom_pane.handle_paste("Under 250".into());
    chat.handle_key_event(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    chat.handle_key_event(KeyEvent::from(KeyCode::Char('e')));

    chat.input_queue
        .queued_user_messages
        .push_back(UserMessage::from("queued prompt").into());
    handle_turn_completed(&mut chat, "ended-turn", /*duration_ms*/ None);
    assert!(chat.turn_lifecycle.agent_turn_running);
    assert_eq!(chat.input_queue.queued_user_messages.len(), 1);
    assert!(ops.try_recv().is_err());
    assert_eq!(chat.bottom_pane.question_editor().live_count(), 2);
    assert!(chat.bottom_pane.question_editor().expanded);
    handle_turn_completed(&mut chat, "turn", /*duration_ms*/ None);
    assert_eq!(chat.bottom_pane.composer_text(), "$tool existing draft");
    assert_eq!(chat.bottom_pane.composer_text_elements(), vec![element]);
    assert_eq!(chat.bottom_pane.question_editor().live_count(), 0);
    assert!(render_bottom_popup(&chat, 80).contains("2 answer drafts"));
    assert!(matches!(ops.try_recv().unwrap(), Op::UserTurn { .. }));
    assert!(chat.input_queue.queued_user_messages.is_empty());
    assert!(ops.try_recv().is_err());
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(render_bottom_popup(&chat, 80).contains("Under 250"));
    chat.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
    assert!(render_bottom_popup(&chat, 80).contains("Over-ear"));
}

#[tokio::test]
async fn compact_refusal_with_fresh_id_after_completion_restores_input_and_reports_error() {
    let (mut chat, mut history, mut ops) = make_chatwidget_manual(None).await;
    let id = ThreadId::new();
    chat.thread_id = Some(id);
    handle_turn_started(&mut chat, "completed");
    handle_turn_completed(&mut chat, "completed", None);
    chat.dispatch_command(SlashCommand::Compact);
    assert!(
        std::iter::from_fn(|| history.try_recv().ok())
            .any(|event| matches!(event, AppEvent::CodexOp(Op::Compact)))
    );
    assert!(chat.is_user_turn_pending_or_running());
    assert!(chat.bottom_pane.status_indicator_visible());
    chat.handle_server_notification(
        ServerNotification::Error(ErrorNotification {
            thread_id: id.to_string(),
            turn_id: "compact-submission".into(),
            will_retry: false,
            error: AppServerTurnError {
                message: "Cannot compact this conversation".into(),
                codex_error_info: Some(CodexErrorInfo::BadRequest),
                additional_details: None,
                misalignment: None,
            },
        }),
        None,
    );
    assert!(!chat.is_user_turn_pending_or_running());
    assert!(!chat.bottom_pane.status_indicator_visible());
    assert!(drain_insert_history(&mut history).iter().any(|lines| {
        lines_to_single_string(lines).contains("Cannot compact this conversation")
    }));
    chat.apply_external_edit("continue".into());
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    assert!(matches!(ops.try_recv(), Ok(Op::UserTurn { .. })));
    assert!(chat.queued_user_message_texts().is_empty());
}

#[tokio::test]
async fn stale_snapshot_completion_and_errors_leave_the_active_question_and_queue_alone() {
    for replay in [Some(ReplayKind::ThreadSnapshot), None] {
        let (mut chat, mut history, mut ops) = make_chatwidget_manual(None).await;
        let id = ThreadId::new();
        chat.thread_id = Some(id);
        chat.handle_server_notification(
            ServerNotification::TurnStarted(TurnStartedNotification {
                thread_id: id.to_string(),
                turn: app_server_turn("turn", AppServerTurnStatus::InProgress, None, None),
            }),
            replay,
        );
        questions(&mut chat, "current", "Still running?");
        chat.input_queue
            .queued_user_messages
            .push_back(UserMessage::from("queued").into());
        for stale in [
            ServerNotification::TurnCompleted(TurnCompletedNotification {
                thread_id: id.to_string(),
                turn: app_server_turn("previous", AppServerTurnStatus::Completed, None, None),
            }),
            ServerNotification::Error(ErrorNotification {
                thread_id: id.to_string(),
                turn_id: "previous".into(),
                will_retry: false,
                error: AppServerTurnError {
                    message: "Previous turn failed".into(),
                    codex_error_info: None,
                    additional_details: None,
                    misalignment: None,
                },
            }),
        ] {
            chat.handle_server_notification(stale, replay);
            assert!(chat.turn_lifecycle.agent_turn_running);
            assert_eq!(chat.last_turn_id(), Some("turn"));
            assert_eq!(chat.bottom_pane.question_editor().live_count(), 1);
            assert_eq!(chat.queued_user_message_texts(), vec!["queued"]);
            assert!(ops.try_recv().is_err());
        }
        assert!(
            drain_insert_history(&mut history)
                .iter()
                .any(|lines| lines_to_single_string(lines).contains("Previous turn failed"))
        );
        handle_error(&mut chat, "Current turn failed", None);
        assert_eq!(chat.bottom_pane.question_editor().live_count(), 0);
        assert!(matches!(ops.try_recv().unwrap(), Op::UserTurn { .. }));
        assert!(ops.try_recv().is_err());
    }
}

pub(super) fn defer_question_behind_partial_answer(chat: &mut ChatWidget) {
    handle_agent_message_delta(chat, "Partial answer\n");
    chat.on_commit_tick();
    chat.on_request_user_input(crate::bottom_pane::UserInputRequest {
        request_id: codex_app_server_protocol::RequestId::String("question".into()),
        thread_id: chat.thread_id.unwrap(),
        questions: vec![ToolRequestUserInputQuestion {
            id: "scope".into(),
            header: "Scope".into(),
            question: "Which change should I review?".into(),
            is_other: false,
            is_secret: false,
            options: None,
        }],
        is_blocking: true,
    });
    assert!(chat.interrupts.has_pending_prompt());
    assert!(!chat.bottom_pane.has_active_view());
}

#[tokio::test]
async fn interruption_delivers_other_turn_diagnostic_after_partial_answer() {
    let (mut chat, mut events, _ops) = make_chatwidget_manual(None).await;
    let id = ThreadId::new();
    chat.thread_id = Some(id);
    handle_turn_started(&mut chat, "turn");
    defer_question_behind_partial_answer(&mut chat);
    chat.handle_server_notification(
        ServerNotification::Error(ErrorNotification {
            thread_id: id.to_string(),
            turn_id: "previous".into(),
            will_retry: false,
            error: AppServerTurnError {
                message: "Previous turn failed".into(),
                codex_error_info: None,
                additional_details: None,
                misalignment: None,
            },
        }),
        None,
    );
    handle_turn_interrupted(&mut chat, "turn");
    // Merge-safety anchor: termination settles diagnostics behind a protected prompt without opening it.
    assert!(chat.interrupts.has_pending_prompt());
    assert!(!chat.bottom_pane.has_active_view());
    let output = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::ConsolidateAgentMessage { source, .. } => Some(source.trim_end().to_string()),
            AppEvent::InsertHistoryCell(cell)
                if cell
                    .raw_lines()
                    .iter()
                    .any(|line| line.to_string().contains("Previous turn failed")) =>
            {
                Some("diagnostic".into())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(output, ["Partial answer", "diagnostic"]);
}

#[tokio::test]
async fn supersession_and_snapshot_completion_retire_only_their_own_requests() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "turn");
    questions(&mut chat, "old", "Which way?");
    questions(&mut chat, "untouched", "Another?");
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    chat.bottom_pane.handle_paste("old answer".into());
    handle_turn_started(&mut chat, "next");
    assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 1);
    chat.add_async_questions(
        "next",
        "new",
        &[AsyncUserInputQuestion {
            title: "Fresh?".into(),
            options: None,
        }],
    );
    let saved = chat.capture_thread_input_state();
    let (mut restored, _rx, mut restored_ops) = make_chatwidget_manual(None).await;
    restored.restore_reconnected_input(saved, &[]);
    for (owner, expected_live) in [("turn", 1), ("next", 0)] {
        restored.handle_server_notification(
            ServerNotification::TurnCompleted(TurnCompletedNotification {
                thread_id: "thread".into(),
                turn: app_server_turn(owner, AppServerTurnStatus::Completed, None, None),
            }),
            Some(ReplayKind::ThreadSnapshot),
        );
        assert_eq!(
            restored.bottom_pane.question_editor().live_count(),
            expected_live
        );
        assert_eq!(
            restored.bottom_pane.terminal_title_requires_action(),
            expected_live > 0
        );
    }
    restored.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(render_bottom_popup(&restored, 80).contains("old answer"));
    restored.handle_key_event(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::CONTROL));
    questions(&mut restored, "old", "Which way?");
    assert_eq!(restored.bottom_pane.question_editor().unanswered_count(), 0);
    assert!(ops.try_recv().is_err());
    assert!(restored_ops.try_recv().is_err());
}

#[tokio::test]
async fn question_turn_end_retains_collapsed_drafts_on_completion_and_failure() {
    for status in [AppServerTurnStatus::Completed, AppServerTurnStatus::Failed] {
        let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
        chat.thread_id = Some(ThreadId::new());
        chat.bottom_pane.set_disable_paste_burst(/*disabled*/ false);
        handle_turn_started(&mut chat, "turn");
        questions(&mut chat, "question", "Which way?");
        chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        // Leave typing buffered, then collapse before completion.
        for ch in "answer".chars() {
            chat.handle_key_event(KeyEvent::from(KeyCode::Char(ch)));
        }
        chat.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
        for ch in "main".chars() {
            chat.handle_key_event(KeyEvent::from(KeyCode::Char(ch)));
        }
        chat.bottom_pane.record_replayed_user_message_history(
            crate::bottom_pane::HistoryEntry::new("earlier prompt".into()),
        );
        chat.handle_key_event(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        chat.handle_key_event(KeyEvent::from(KeyCode::Char('e')));
        if status == AppServerTurnStatus::Failed {
            chat.input_queue
                .queued_user_messages
                .push_back(UserMessage::from("queued prompt").into());
            handle_error(&mut chat, "Turn failed", /*codex_error_info*/ None);
            insta::assert_debug_snapshot!(
                chat.pending_notification.as_ref().map(Notification::display),
                @"None"
            );
            assert!(matches!(ops.try_recv().unwrap(), Op::UserTurn { .. }));
            assert_eq!(
                chat.capture_thread_input_state()
                    .unwrap()
                    .composer
                    .unwrap()
                    .text,
                "main"
            );
        }
        chat.handle_server_notification(
            ServerNotification::TurnCompleted(TurnCompletedNotification {
                thread_id: chat.thread_id.map(|id| id.to_string()).unwrap_or_default(),
                turn: app_server_turn(
                    "turn",
                    status.clone(),
                    /*duration_ms*/ None,
                    (status == AppServerTurnStatus::Failed).then(|| AppServerTurnError {
                        misalignment: None,
                        message: "Turn failed".into(),
                        codex_error_info: None,
                        additional_details: None,
                    }),
                ),
            }),
            /*replay_kind*/ None,
        );
        assert_eq!(chat.bottom_pane.composer_text(), "earlier prompt");
        assert!(!chat.bottom_pane.no_modal_or_popup_active());
        chat.handle_key_event(KeyEvent::from(KeyCode::Esc));
        assert_retained_draft(&mut chat, "main");
        assert!(ops.try_recv().is_err());
    }
}

#[tokio::test]
async fn question_turn_end_recovers_after_interruption_restores_queued_input() {
    enum MainInput {
        HistoryAccept,
        HistoryCancel,
        BufferedTyping,
    }
    for main_input in [
        MainInput::HistoryAccept,
        MainInput::HistoryCancel,
        MainInput::BufferedTyping,
    ] {
        let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
        handle_turn_started(&mut chat, "turn");
        chat.bottom_pane.set_disable_paste_burst(/*disabled*/ false);
        chat.bottom_pane
            .set_composer_text("main draft".into(), Vec::new(), Vec::new());
        questions(&mut chat, "question", "Which way?");
        chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        chat.bottom_pane.handle_paste("answer".into());
        chat.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
        let main_draft = match main_input {
            MainInput::HistoryAccept | MainInput::HistoryCancel => {
                chat.bottom_pane.record_replayed_user_message_history(
                    crate::bottom_pane::HistoryEntry::new("earlier prompt".into()),
                );
                chat.handle_key_event(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
                chat.handle_key_event(KeyEvent::from(KeyCode::Char('e')));
                assert_eq!(chat.bottom_pane.composer_text(), "earlier prompt");
                if matches!(main_input, MainInput::HistoryAccept) {
                    "earlier prompt"
                } else {
                    "main draft"
                }
            }
            MainInput::BufferedTyping => {
                chat.handle_key_event(KeyEvent::from(KeyCode::Char('+')));
                "main draft+"
            }
        };
        chat.input_queue
            .queued_user_messages
            .push_back(UserMessage::from("queued prompt").into());
        chat.input_queue
            .pending_steers
            .push_back(pending_steer("pending steer"));
        handle_turn_interrupted(&mut chat, "turn");
        if !matches!(main_input, MainInput::BufferedTyping) {
            assert_eq!(chat.bottom_pane.composer_text(), "earlier prompt");
            assert!(!chat.bottom_pane.no_modal_or_popup_active());
            assert_eq!(
                chat.capture_thread_input_state()
                    .unwrap()
                    .composer
                    .unwrap()
                    .text,
                "pending steer\nqueued prompt\nmain draft"
            );
            // A query miss and unsuccessful Enter must retain both the search and the answers.
            chat.handle_key_event(KeyEvent::from(KeyCode::Char('z')));
            chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
            assert!(!chat.bottom_pane.no_modal_or_popup_active());
            assert_eq!(chat.bottom_pane.composer_text(), "main draft");
            chat.handle_key_event(KeyEvent::from(KeyCode::Backspace));
            chat.handle_key_event(match main_input {
                MainInput::HistoryAccept => KeyEvent::from(KeyCode::Enter),
                _ => KeyEvent::from(KeyCode::Esc),
            });
        }
        if matches!(main_input, MainInput::HistoryAccept) {
            assert_retained_draft(&mut chat, "earlier prompt");
        } else {
            assert_retained_draft(
                &mut chat,
                &format!("pending steer\nqueued prompt\n{main_draft}"),
            );
        }
        assert!(!chat.has_queued_follow_up_messages());
        assert!(ops.try_recv().is_err());
    }
}

#[tokio::test]
async fn question_turn_end_preserves_large_main_paste_and_delivers_only_explicit_answer() {
    let (mut chat, _rx, mut ops) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "turn");
    let main = "pending paste ".repeat(200);
    chat.bottom_pane.handle_paste(main);
    let original = chat.bottom_pane.composer_draft_snapshot();
    assert_eq!(original.pending_pastes.len(), 1);
    questions(&mut chat, "question", "Which way?");
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    chat.bottom_pane
        .handle_paste("First answer line\n\nLast answer line".into());
    handle_turn_completed(&mut chat, "turn", /*duration_ms*/ None);
    assert!(ops.try_recv().is_err());
    assert_eq!(
        chat.bottom_pane.composer_draft_snapshot().pending_pastes,
        original.pending_pastes
    );
    assert_eq!(chat.bottom_pane.composer_text(), original.text);
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(render_bottom_popup(&chat, 80).contains("Draft"));
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let Op::UserTurn {
        items,
        input_source,
        ..
    } = ops.try_recv().unwrap()
    else {
        panic!("user turn")
    };
    assert_eq!(input_source, Some(TurnInputSource::AsyncQuestionAnswer));
    let [UserInput::Text { text, .. }] = items.as_slice() else {
        panic!("expected only the tagged answer");
    };
    assert_eq!(
        crate::async_question_reply::display_text(text).as_deref(),
        Some("> Which way?\n\nFirst answer line\n\nLast answer line")
    );
    assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 0);
    assert_eq!(
        chat.bottom_pane.composer_draft_snapshot().pending_pastes,
        original.pending_pastes
    );
}

fn assert_retained_draft(chat: &mut ChatWidget, text: &str) {
    assert_eq!(chat.bottom_pane.composer_text(), text);
    assert_eq!(chat.bottom_pane.question_editor().unanswered_count(), 1);
    assert_eq!(chat.bottom_pane.question_editor().live_count(), 0);
    assert!(!chat.bottom_pane.terminal_title_requires_action());
    assert_eq!(chat.bottom_pane.program_status_blocked_kind(), None);
    chat.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(chat.bottom_pane.question_editor().expanded);
    assert!(render_bottom_popup(chat, 80).contains("answer"));
    chat.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
}
