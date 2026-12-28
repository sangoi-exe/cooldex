use super::*;
use codex_app_server_protocol::ContextCompactionProgressNotification;
use codex_protocol::protocol::ContextCompactionPhase;
use pretty_assertions::assert_eq;

fn normalize_compaction_snapshot(text: String) -> String {
    let elapsed = regex_lite::Regex::new(r"\b\d+(?:h \d+m \d+s|m \d+s|s)\b").unwrap();
    elapsed
        .replace_all(&normalize_snapshot_paths(text), "<elapsed>")
        .into_owned()
}

fn compaction_started(id: &str) -> ServerNotification {
    ServerNotification::ItemStarted(ItemStartedNotification::new(
        "thread-1".to_string(),
        "turn-1".to_string(),
        AppServerThreadItemPayload::ContextCompaction { id: id.to_string() },
        chrono::Utc::now().timestamp_millis(),
    ))
}

fn compaction_completed(id: &str) -> ServerNotification {
    ServerNotification::ItemCompleted(ItemCompletedNotification::new(
        "thread-1".to_string(),
        "turn-1".to_string(),
        AppServerThreadItemPayload::ContextCompaction { id: id.to_string() },
        /*started_at_ms*/ None,
        /*completed_at_ms*/ 0,
    ))
}

fn compaction_progress(
    thread_id: ThreadId,
    turn_id: &str,
    item_id: &str,
    phase: ContextCompactionPhase,
) -> ServerNotification {
    ServerNotification::ContextCompactionProgress(ContextCompactionProgressNotification {
        thread_id: thread_id.to_string(),
        turn_id: turn_id.to_string(),
        item_id: item_id.to_string(),
        phase,
    })
}

#[tokio::test]
async fn compaction_status_survives_follow_up_and_preserves_turn_time() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    handle_turn_started(&mut chat, "turn-1");
    chat.bottom_pane
        .reset_status_timer(Duration::from_secs(/*secs*/ 600));
    chat.on_agent_message_delta("Previous commentary\n".to_string());
    chat.on_commit_tick();
    assert!(!chat.bottom_pane.status_indicator_visible());
    chat.handle_server_notification(
        compaction_progress(
            thread_id,
            "turn-1",
            "compact-1",
            ContextCompactionPhase::PreparingHandoff,
        ),
        /*replay_kind*/ None,
    );
    chat.on_commit_tick();
    assert!(chat.bottom_pane.status_indicator_visible());

    let started_at = Instant::now() - Duration::from_secs(/*secs*/ 83);
    chat.status_state.compaction.as_mut().unwrap().started_at = started_at;
    chat.bottom_pane.set_status_timer_origin(Some(started_at));
    // Later phases and the canonical start preserve the progress-only timer.
    chat.handle_server_notification(
        compaction_progress(
            thread_id,
            "turn-1",
            "compact-1",
            ContextCompactionPhase::Compacting,
        ),
        /*replay_kind*/ None,
    );
    chat.handle_server_notification(compaction_started("compact-1"), /*replay_kind*/ None);
    chat.handle_server_notification(compaction_started("compact-1"), /*replay_kind*/ None);
    assert!(chat.bottom_pane.status_indicator_visible());
    assert_eq!(
        chat.status_state.compaction.as_ref().unwrap().started_at,
        started_at
    );
    assert_chatwidget_snapshot!(
        "compaction_running",
        normalize_compaction_snapshot(render_bottom_popup(&chat, /*width*/ 80))
    );
    assert_chatwidget_snapshot!(
        "compaction_running_narrow",
        normalize_compaction_snapshot(render_bottom_popup(&chat, /*width*/ 40))
    );

    chat.handle_composer_input_result(
        InputResult::Submitted {
            text: "keep going".to_string(),
            text_elements: Vec::new(),
        },
        /*had_modal_or_popup*/ false,
    );
    assert_matches!(next_submit_op(&mut op_rx), Op::UserTurn { .. });
    assert_eq!(chat.input_queue.pending_steers.len(), 1);
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Compacting context"
    );
    drain_insert_history(&mut rx);

    chat.handle_server_notification(compaction_completed("compact-1"), /*replay_kind*/ None);
    let history = drain_insert_history(&mut rx);
    let lines: Vec<_> = history.into_iter().flatten().collect();
    assert_chatwidget_snapshot!(
        "compaction_completed",
        normalize_compaction_snapshot(lines_to_single_string(&lines))
    );
    assert!(chat.status_state.compaction.is_none());
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Working"
    );
    assert!(chat.bottom_pane.status_elapsed().unwrap() >= Duration::from_secs(/*secs*/ 600));
}

#[tokio::test]
async fn manual_compaction_shows_status_before_backend_events() {
    let (mut chat, _rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.dispatch_command(SlashCommand::Compact);
    assert!(chat.bottom_pane.status_indicator_visible());
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Compacting context"
    );
    assert!(render_bottom_popup(&chat, /*width*/ 80).contains("Compaction stage not available."));
    // Merge-safety anchor: a refused manual compact has no later turn event to clear its status.
    chat.cancel_unsent_manual_start(&Op::Compact);
    assert!(!chat.is_user_turn_pending_or_running());
    assert!(!chat.bottom_pane.status_indicator_visible());
}

#[tokio::test]
async fn compaction_status_clears_when_turn_ends_without_item_completion() {
    for status in [
        AppServerTurnStatus::Completed,
        AppServerTurnStatus::Interrupted,
        AppServerTurnStatus::Failed,
    ] {
        for item_started in [false, true] {
            let (mut chat, mut rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
            let thread_id = ThreadId::new();
            chat.thread_id = Some(thread_id);
            handle_turn_started(&mut chat, "turn-1");
            chat.handle_server_notification(
                compaction_progress(
                    thread_id,
                    "turn-1",
                    "compact-1",
                    ContextCompactionPhase::PreparingHandoff,
                ),
                /*replay_kind*/ None,
            );
            if item_started {
                chat.handle_server_notification(
                    compaction_started("compact-1"),
                    /*replay_kind*/ None,
                );
            }
            chat.handle_server_notification(
                ServerNotification::TurnCompleted(TurnCompletedNotification {
                    thread_id: "thread-1".to_string(),
                    turn: app_server_turn(
                        "turn-1",
                        status.clone(),
                        /*duration_ms*/ None,
                        /*error*/ None,
                    ),
                }),
                /*replay_kind*/ None,
            );
            assert!(chat.status_state.compaction.is_none());
            assert!(!chat.bottom_pane.status_indicator_visible());
            let history = drain_insert_history(&mut rx);
            let lines: Vec<_> = history.into_iter().flatten().collect();
            assert!(!lines_to_single_string(&lines).contains("Context compacted"));
            handle_turn_started(&mut chat, "turn-2");
            assert_eq!(
                chat.bottom_pane.status_widget().unwrap().header(),
                "Working"
            );
        }
    }
}

#[tokio::test]
async fn compaction_history_does_not_start_a_timer_or_finish_live_compaction() {
    let (mut chat, mut rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.handle_server_notification(
        compaction_started("old"),
        Some(ReplayKind::ResumeInitialMessages),
    );
    assert!(chat.status_state.compaction.is_none());
    assert!(!chat.bottom_pane.status_indicator_visible());
    handle_turn_started(&mut chat, "turn-1");
    chat.handle_server_notification(compaction_started("compact-1"), /*replay_kind*/ None);
    chat.handle_server_notification(
        compaction_completed("old"),
        Some(ReplayKind::ThreadSnapshot),
    );
    assert_eq!(
        chat.status_state.compaction.as_ref().unwrap().id,
        "compact-1"
    );
    let history = drain_insert_history(&mut rx);
    let lines: Vec<_> = history.into_iter().flatten().collect();
    assert_eq!(lines_to_single_string(&lines).trim(), "• Context compacted");
}

#[tokio::test]
async fn compaction_snapshot_restores_elapsed_time_and_clears_on_replayed_completion() {
    let (mut chat, mut rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    handle_turn_started(&mut chat, "turn-1");
    let ServerNotification::ItemStarted(mut started) = compaction_started("compact-1") else {
        unreachable!();
    };
    started.started_at_ms -= 12_000;
    chat.handle_server_notification(
        ServerNotification::ItemStarted(started),
        Some(ReplayKind::ThreadSnapshot),
    );
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Compacting context"
    );
    assert!(render_bottom_popup(&chat, /*width*/ 80).contains("Compaction stage not available."));
    assert!(
        chat.status_state
            .compaction
            .as_ref()
            .unwrap()
            .started_at
            .elapsed()
            >= Duration::from_secs(/*secs*/ 12)
    );

    chat.handle_server_notification(
        compaction_completed("compact-1"),
        Some(ReplayKind::ThreadSnapshot),
    );
    assert!(chat.status_state.compaction.is_none());
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Working"
    );
    let lines: Vec<_> = drain_insert_history(&mut rx)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(lines_to_single_string(&lines).trim(), "• Context compacted");
}

#[tokio::test]
async fn compaction_retry_status_returns_to_compacting() {
    let (mut chat, _rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    handle_turn_started(&mut chat, "turn-1");
    chat.handle_server_notification(
        compaction_progress(
            thread_id,
            "turn-1",
            "compact-1",
            ContextCompactionPhase::PreparingHandoff,
        ),
        /*replay_kind*/ None,
    );
    chat.handle_server_notification(
        ServerNotification::Error(ErrorNotification {
            thread_id: "thread-1".to_string(),
            turn_id: "turn-1".to_string(),
            will_retry: true,
            error: codex_app_server_protocol::TurnError {
                message: "Reconnecting".to_string(),
                codex_error_info: None,
                additional_details: None,
                misalignment: None,
            },
        }),
        /*replay_kind*/ None,
    );
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Reconnecting"
    );
    chat.handle_server_notification(
        compaction_progress(
            thread_id,
            "old-turn",
            "compact-1",
            ContextCompactionPhase::Cleared,
        ),
        /*replay_kind*/ None,
    );
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Reconnecting"
    );
    chat.handle_server_notification(
        compaction_progress(
            thread_id,
            "turn-1",
            "compact-1",
            ContextCompactionPhase::Installing,
        ),
        /*replay_kind*/ None,
    );
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Compacting context"
    );
    assert!(
        render_bottom_popup(&chat, /*width*/ 80).contains("Installing the next context window.")
    );
}

#[tokio::test]
async fn compaction_disconnect_replaces_live_phase_with_reconnect_status() {
    for item_started in [false, true] {
        let (mut chat, mut rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
        let thread_id = ThreadId::new();
        chat.thread_id = Some(thread_id);
        handle_turn_started(&mut chat, "turn-1");
        chat.bottom_pane
            .reset_status_timer(Duration::from_secs(/*secs*/ 600));
        chat.handle_server_notification(
            compaction_progress(
                thread_id,
                "turn-1",
                "compact-1",
                ContextCompactionPhase::PreparingHandoff,
            ),
            /*replay_kind*/ None,
        );
        if item_started {
            chat.handle_server_notification(
                compaction_started("compact-1"),
                /*replay_kind*/ None,
            );
        }
        let live = render_bottom_popup(&chat, /*width*/ 120);
        assert!(live.contains("Writing the continuation note."));
        assert!(!live.contains("10m"));

        chat.pause_for_disconnect();
        let disconnected = render_bottom_popup(&chat, /*width*/ 120);
        assert!(disconnected.contains("Reconnecting to server…"));
        assert!(!disconnected.contains("Writing the continuation note."));
        assert!(disconnected.contains("10m"));
        assert!(chat.status_state.compaction.is_none());

        chat.handle_server_notification(
            compaction_progress(
                thread_id,
                "turn-1",
                "compact-1",
                ContextCompactionPhase::Installing,
            ),
            /*replay_kind*/ None,
        );
        assert!(render_bottom_popup(&chat, /*width*/ 120).contains("Reconnecting to server…"));
        chat.reconnect_failed();
        let failed = render_bottom_popup(&chat, /*width*/ 120);
        assert!(failed.contains("Reconnect failed — check the endpoint, then relaunch"));
        assert!(!failed.contains("Installing the next context window."));
        assert!(!failed.contains("Writing the continuation note."));
        let history: Vec<_> = drain_insert_history(&mut rx)
            .into_iter()
            .flatten()
            .collect();
        assert!(!lines_to_single_string(&history).contains("Context compacted"));
    }
}

#[tokio::test]
async fn compaction_live_phases_render_without_becoming_history() {
    let (mut chat, mut rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    handle_turn_started(&mut chat, "turn-1");

    for (phase, detail) in [
        (
            ContextCompactionPhase::WaitingForBackground,
            "Waiting for background compaction.",
        ),
        (
            ContextCompactionPhase::PreparingHandoff,
            "Writing the continuation note.",
        ),
        (
            ContextCompactionPhase::Compacting,
            "Compacting conversation history.",
        ),
        (
            ContextCompactionPhase::Installing,
            "Installing the next context window.",
        ),
    ] {
        chat.handle_server_notification(
            compaction_progress(thread_id, "turn-1", "compact-1", phase),
            /*replay_kind*/ None,
        );
        assert!(render_bottom_popup(&chat, /*width*/ 80).contains(detail));
    }
    assert!(!chat.status_state.compaction.as_ref().unwrap().item_started);
    let history: Vec<_> = drain_insert_history(&mut rx)
        .into_iter()
        .flatten()
        .collect();
    let history = lines_to_single_string(&history);
    for text in [
        "Context compacted",
        "Waiting for background compaction.",
        "Writing the continuation note.",
        "Compacting conversation history.",
        "Installing the next context window.",
    ] {
        assert!(!history.contains(text));
    }
}

#[tokio::test]
async fn compaction_progress_clear_and_stale_ids_do_not_create_history() {
    let (mut chat, mut rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    handle_turn_started(&mut chat, "turn-1");
    let progress = |thread, turn, item, phase| compaction_progress(thread, turn, item, phase);
    chat.handle_server_notification(
        progress(
            thread_id,
            "turn-1",
            "candidate",
            ContextCompactionPhase::PreparingHandoff,
        ),
        /*replay_kind*/ None,
    );
    let started_at = chat.status_state.compaction.as_ref().unwrap().started_at;
    for stale in [
        progress(
            thread_id,
            "old-turn",
            "candidate",
            ContextCompactionPhase::Cleared,
        ),
        progress(
            thread_id,
            "turn-1",
            "old-item",
            ContextCompactionPhase::Cleared,
        ),
        progress(
            thread_id,
            "turn-1",
            "old-item",
            ContextCompactionPhase::Installing,
        ),
        progress(
            ThreadId::new(),
            "turn-1",
            "candidate",
            ContextCompactionPhase::Installing,
        ),
    ] {
        chat.handle_server_notification(stale, /*replay_kind*/ None);
        assert!(
            render_bottom_popup(&chat, /*width*/ 80).contains("Writing the continuation note.")
        );
        assert_eq!(
            chat.status_state.compaction.as_ref().unwrap().started_at,
            started_at
        );
    }
    chat.handle_server_notification(
        progress(
            thread_id,
            "turn-1",
            "candidate",
            ContextCompactionPhase::Cleared,
        ),
        /*replay_kind*/ None,
    );
    assert!(chat.status_state.compaction.is_none());
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Working"
    );
    chat.handle_server_notification(
        progress(
            thread_id,
            "turn-1",
            "candidate",
            ContextCompactionPhase::Installing,
        ),
        /*replay_kind*/ None,
    );
    assert!(chat.status_state.compaction.is_none());
    chat.handle_server_notification(
        progress(
            thread_id,
            "turn-1",
            "next-item",
            ContextCompactionPhase::Compacting,
        ),
        /*replay_kind*/ None,
    );
    chat.handle_server_notification(
        progress(
            thread_id,
            "turn-1",
            "candidate",
            ContextCompactionPhase::Cleared,
        ),
        /*replay_kind*/ None,
    );
    assert!(render_bottom_popup(&chat, /*width*/ 80).contains("Compacting conversation history."));
    handle_turn_completed(&mut chat, "turn-1", /*duration_ms*/ None);
    chat.handle_server_notification(
        progress(
            thread_id,
            "turn-1",
            "next-item",
            ContextCompactionPhase::Installing,
        ),
        /*replay_kind*/ None,
    );
    assert!(chat.status_state.compaction.is_none());
    handle_turn_started(&mut chat, "turn-2");
    chat.handle_server_notification(
        progress(
            thread_id,
            "turn-1",
            "next-item",
            ContextCompactionPhase::Installing,
        ),
        /*replay_kind*/ None,
    );
    assert!(chat.status_state.compaction.is_none());
    assert_eq!(
        chat.bottom_pane.status_widget().unwrap().header(),
        "Working"
    );
    chat.handle_server_notification(
        progress(
            thread_id,
            "turn-1",
            "candidate",
            ContextCompactionPhase::Installing,
        ),
        /*replay_kind*/ None,
    );
    assert!(chat.status_state.compaction.is_none());
    let history: Vec<_> = drain_insert_history(&mut rx)
        .into_iter()
        .flatten()
        .collect();
    assert!(!lines_to_single_string(&history).contains("Context compacted"));
}

#[tokio::test]
async fn compaction_clear_after_item_start_keeps_neutral_canonical_lifecycle() {
    let (mut chat, mut rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    handle_turn_started(&mut chat, "turn-1");
    chat.handle_server_notification(compaction_started("compact-1"), /*replay_kind*/ None);
    for phase in [
        ContextCompactionPhase::Compacting,
        ContextCompactionPhase::Cleared,
    ] {
        chat.handle_server_notification(
            compaction_progress(thread_id, "turn-1", "compact-1", phase),
            /*replay_kind*/ None,
        );
    }
    assert!(chat.status_state.compaction.as_ref().unwrap().item_started);
    assert!(render_bottom_popup(&chat, /*width*/ 80).contains("Compaction stage not available."));
    let history: Vec<_> = drain_insert_history(&mut rx)
        .into_iter()
        .flatten()
        .collect();
    assert!(!lines_to_single_string(&history).contains("Context compacted"));
    chat.handle_server_notification(
        compaction_progress(
            thread_id,
            "turn-1",
            "compact-1",
            ContextCompactionPhase::Installing,
        ),
        /*replay_kind*/ None,
    );
    assert!(render_bottom_popup(&chat, /*width*/ 80).contains("Compaction stage not available."));
    chat.handle_server_notification(
        ServerNotification::TurnCompleted(TurnCompletedNotification {
            thread_id: thread_id.to_string(),
            turn: app_server_turn(
                "turn-1",
                AppServerTurnStatus::Interrupted,
                /*duration_ms*/ None,
                /*error*/ None,
            ),
        }),
        /*replay_kind*/ None,
    );
    assert!(chat.status_state.compaction.is_none());
    let history: Vec<_> = drain_insert_history(&mut rx)
        .into_iter()
        .flatten()
        .collect();
    assert!(!lines_to_single_string(&history).contains("Context compacted"));
}

#[tokio::test]
async fn replayed_compaction_progress_never_restores_a_stage() {
    let (mut chat, _rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    handle_turn_started(&mut chat, "turn-1");
    chat.handle_server_notification(
        compaction_progress(
            thread_id,
            "turn-1",
            "compact-1",
            ContextCompactionPhase::PreparingHandoff,
        ),
        Some(ReplayKind::ThreadSnapshot),
    );
    assert!(chat.status_state.compaction.is_none());
    chat.handle_server_notification(
        compaction_started("compact-1"),
        Some(ReplayKind::ThreadSnapshot),
    );
    assert!(render_bottom_popup(&chat, /*width*/ 80).contains("Compaction stage not available."));
}

#[tokio::test]
async fn submit_user_message_queues_while_compaction_turn_is_running() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    chat.handle_server_notification(
        ServerNotification::TurnStarted(TurnStartedNotification {
            thread_id: thread_id.to_string(),
            turn: AppServerTurn {
                id: "turn-1".to_string(),
                root_turn_id: None,
                items_view: codex_app_server_protocol::TurnItemsView::Full,
                items: Vec::new(),
                status: AppServerTurnStatus::InProgress,
                error: None,
                started_at: Some(0),
                completed_at: None,
                duration_ms: None,
            },
        }),
        /*replay_kind*/ None,
    );

    chat.submit_user_message(UserMessage::from("queued while compacting"));

    assert_eq!(chat.input_queue.pending_steers.len(), 1);
    match next_submit_op(&mut op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: "queued while compacting".to_string(),
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected running-turn compact steer submit, got {other:?}"),
    }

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
        vec!["queued while compacting"]
    );

    chat.handle_server_notification(
        ServerNotification::TurnCompleted(TurnCompletedNotification {
            thread_id: thread_id.to_string(),
            turn: AppServerTurn {
                id: "turn-1".to_string(),
                root_turn_id: None,
                items_view: codex_app_server_protocol::TurnItemsView::Full,
                items: Vec::new(),
                status: AppServerTurnStatus::Completed,
                error: None,
                started_at: None,
                completed_at: Some(0),
                duration_ms: None,
            },
        }),
        /*replay_kind*/ None,
    );

    match next_submit_op(&mut op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: "queued while compacting".to_string(),
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected queued compact follow-up Op::UserTurn, got {other:?}"),
    }
}
