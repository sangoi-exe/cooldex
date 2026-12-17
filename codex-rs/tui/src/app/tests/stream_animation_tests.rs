use super::*;
use futures::FutureExt;
use pretty_assertions::assert_eq;

const TABLE: &str = "Intro line before table with a sufficiently long prefix.\n\n| Pattern | Outcome |\n| --- | --- |\n| Table tail | Preserved |\n";

fn complete_table(app: &mut App, thread_id: ThreadId, text: &str) {
    app.chat_widget.handle_server_notification(
        ServerNotification::ItemCompleted(
            codex_app_server_protocol::ItemCompletedNotification::new(
                thread_id.to_string(),
                "turn-1".into(),
                ThreadItemPayload::AgentMessage {
                    id: "msg-1".into(),
                    text: text.into(),
                    phase: None,
                    memory_citation: None,
                    delivery: None,
                    questions: None,
                },
                /*started_at_ms*/ None,
                /*completed_at_ms*/ 0,
            ),
        ),
        /*replay_kind*/ None,
    );
}

fn queued_text(tui: &crate::tui::Tui) -> String {
    tui.pending_history_lines_for_test()
        .iter()
        .map(rendered_line_text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn streamed_table_appends_only_held_rows_and_resizes_before_paint() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let thread_id = ThreadId::new();
    let size = tui.terminal.last_known_screen_size;
    app.handle_draw_pre_render(&mut tui, size)?;
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "msg-1", TABLE),
        /*replay_kind*/ None,
    );
    for _ in 0..5 {
        app.chat_widget.on_commit_tick();
    }
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    let prefix = queued_text(&tui);
    assert_eq!(prefix.matches("Intro line").count(), 1);
    assert!(!prefix.contains("Preserved"));
    app.render_chat_widget_frame(&mut tui, size)?;
    assert!(buffer_text(tui.terminal.previous_buffer()).contains("Preserved"));
    complete_table(&mut app, thread_id, TABLE);
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyCode::Char('é').into()),
    )
    .await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    let suffix = queued_text(&tui);
    assert!(!suffix.contains("Intro line"), "{suffix}");
    assert_eq!(suffix.matches("Preserved").count(), 1);
    assert_eq!(app.transcript_cells.len(), 1);
    assert!(app.transcript_cells[0].as_any().is::<AgentMarkdownCell>());
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "msg-2", "Next response"),
        /*replay_kind*/ None,
    );
    assert!(app.chat_widget.has_active_agent_stream());
    let resized = Size::new(/*width*/ 40, size.height);
    app.handle_draw_pre_render(&mut tui, resized)?;
    let replay = queued_text(&tui);
    assert_eq!(replay.matches("Intro line").count(), 1);
    assert!(
        !replay.contains("Intro line before table with a sufficiently long prefix."),
        "{replay}"
    );
    assert_eq!(replay.matches("Preserved").count(), 1, "{replay}");
    assert_eq!(app.chat_widget.composer_text_with_pending(), "é");
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn interrupted_table_keeps_one_answer_before_blocked_clear_notice() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let thread_id = ThreadId::new();
    app.chat_widget.handle_server_notification(
        turn_started_notification(thread_id, "turn-1"),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "msg-1", TABLE),
        /*replay_kind*/ None,
    );
    app.chat_widget.on_commit_tick();
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
    )
    .await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    let before = queued_text(&tui);
    assert!(
        before.contains("Intro line") && before.contains("Ctrl+L is disabled"),
        "{before}"
    );
    assert!(!before.contains("Preserved"));
    app.chat_widget.handle_server_notification(
        turn_completed_notification(thread_id, "turn-1", TurnStatus::Interrupted),
        /*replay_kind*/ None,
    );
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    let transcript = app
        .transcript_cells
        .iter()
        .flat_map(|cell| cell.transcript_lines(80))
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    for text in [transcript, queued_text(&tui)] {
        for marker in ["Intro line", "Preserved", "Ctrl+L is disabled"] {
            assert_eq!(text.matches(marker).count(), 1, "{text}");
        }
        assert!(text.find("Intro line") < text.find("Preserved"), "{text}");
        assert!(
            text.find("Preserved") < text.find("Ctrl+L is disabled"),
            "{text}"
        );
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn completed_table_replays_changed_prefix_and_preserves_interleaved_notices() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let thread_id = ThreadId::new();
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "msg-1", TABLE),
        /*replay_kind*/ None,
    );
    app.chat_widget.on_commit_tick();
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert!(queued_text(&tui).contains("Intro line"));
    app.insert_history_cell(
        &mut tui,
        Box::new(history_cell::PlainHistoryCell::new(vec![
            "Interleaved notice".into(),
        ])),
    );
    complete_table(
        &mut app,
        thread_id,
        &TABLE.replace("Intro line", "Corrected line"),
    );
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.flush_native_history(&mut tui);
    let replay = queued_text(&tui);
    assert!(!replay.contains("Intro line"), "{replay}");
    for text in ["Corrected line", "Preserved", "Interleaved notice"] {
        assert_eq!(replay.matches(text).count(), 1, "{replay}");
    }
    assert!(replay.find("Preserved") < replay.find("Interleaved notice"));
    assert_eq!(app.transcript_cells.len(), 2);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn completed_table_replays_when_visible_text_matches_but_style_or_link_differs() -> Result<()>
{
    use crate::terminal_hyperlinks::HyperlinkLine;
    use ratatui::style::Stylize;

    for linked in [false, true] {
        let mut app = make_test_app().await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let mut row = HyperlinkLine::new(Line::default());
        if linked {
            row.push_span("Intro".into(), Some("https://example.com/"));
        } else {
            row.push_span("Intro".bold(), None);
        }
        app.insert_history_cell(
            &mut tui,
            Box::new(AgentMessageCell::new_hyperlink_lines(vec![row], true)),
        );
        let size = tui.terminal.last_known_screen_size;
        app.render_chat_widget_frame(&mut tui, size)?;
        app.handle_consolidate_agent_message(
            &mut tui,
            AgentMarkdownCell::new(
                "Intro\n\n| A | B |\n|---|---|\n| final | value |\n".into(),
                Path::new("/tmp"),
            ),
            ConsolidationScrollbackReflow::HeldTable {
                emitted_cells: 2,
                verify_prefix: true,
            },
            Some(Box::new(AgentMessageCell::new(vec!["held".into()], false))),
        )?;
        let replay = queued_text(&tui);
        assert_eq!(replay.matches("Intro").count(), 1, "{replay}");
        assert_eq!(replay.matches("final").count(), 1, "{replay}");
        assert!(
            tui.pending_history_lines_for_test()[0]
                .hyperlinks
                .is_empty()
        );
    }
    Ok(())
}

#[tokio::test]
async fn stream_animation_preserves_pacing_and_discards_stopped_ticks() -> Result<()> {
    let mut app = make_test_app().await;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let (replacement, _tx, _rx, _ops) = make_chatwidget_manual_with_sender().await;
    time::pause();
    let started_at = time::Instant::now();

    app.handle_event(&mut tui, &mut app_server, AppEvent::StartCommitAnimation)
        .await?;
    time::advance(COMMIT_ANIMATION_TICK / 2).await;
    app.handle_event(&mut tui, &mut app_server, AppEvent::StartCommitAnimation)
        .await?;
    time::advance(COMMIT_ANIMATION_TICK).await;
    let interval = app.commit_animation.as_mut().expect("animation started");
    assert_eq!(
        interval.tick().now_or_never(),
        Some(started_at + COMMIT_ANIMATION_TICK)
    );

    // A blocked UI consumes one overdue tick, not a burst of obsolete ticks.
    time::advance(COMMIT_ANIMATION_TICK * 4).await;
    assert!(interval.tick().now_or_never().is_some());
    assert!(interval.tick().now_or_never().is_none());
    let next_tick = time::Instant::now() + COMMIT_ANIMATION_TICK;
    time::advance(COMMIT_ANIMATION_TICK + Duration::from_millis(/*millis*/ 1)).await;
    assert_eq!(interval.tick().now_or_never(), Some(next_tick));

    // Restart while the previous timer is overdue; only the new deadline survives.
    time::advance(COMMIT_ANIMATION_TICK * 3).await;
    app.handle_event(&mut tui, &mut app_server, AppEvent::StopCommitAnimation)
        .await?;
    assert!(app.commit_animation.is_none());
    app.handle_event(&mut tui, &mut app_server, AppEvent::StartCommitAnimation)
        .await?;
    let interval = app.commit_animation.as_mut().expect("animation restarted");
    assert!(interval.tick().now_or_never().is_none());
    let next_tick = time::Instant::now() + COMMIT_ANIMATION_TICK;
    time::advance(COMMIT_ANIMATION_TICK + Duration::from_millis(/*millis*/ 1)).await;
    assert_eq!(interval.tick().now_or_never(), Some(next_tick));

    app.replace_chat_widget(replacement);
    assert!(app.commit_animation.is_none());
    time::resume();
    Ok(())
}
