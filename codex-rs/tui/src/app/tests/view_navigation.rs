use super::*;
use crate::app::backend_sessions::BackendSessions;
use crate::app::view_navigation::Direction;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn navigation_keys_restore_side_and_parent_drafts_after_a_blocked_attempt() -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    let parent = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.chat_widget.insert_str("parent draft");
    app.record_conversation(server.backend_id());

    let side = ThreadId::new();
    let channel = ThreadEventChannel::new(/*capacity*/ 1);
    channel.store.lock().await.set_session(
        test_thread_session(side, app.config.cwd.to_path_buf()),
        Vec::new(),
    );
    app.thread_event_channels.insert(side, channel);
    app.side_threads.insert(side, SideThreadState::new(parent));
    Box::pin(app.select_agent_thread(&mut tui, &mut server, side)).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.chat_widget.insert_str("side draft");
    app.record_conversation(server.backend_id());

    let mut backends = BackendSessions::new(server);
    let slot = backends.displayed;
    let back = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT);
    let repeat = KeyEvent {
        kind: KeyEventKind::Repeat,
        ..back
    };
    app.handle_tui_event(
        &mut tui,
        backends.session_at_mut(slot),
        TuiEvent::Key(repeat),
    )
    .await?;
    assert_eq!(app.navigation.pending, None);

    app.chat_widget.windows_sandbox_local_server = true;
    let preset = codex_utils_approval_presets::builtin_approval_presets()
        .into_iter()
        .find(|preset| preset.id == "auto")
        .expect("auto preset");
    app.windows_sandbox.pending_setup = Some((
        crate::app_event::WindowsSandboxEnableMode::Elevated,
        preset,
        None,
    ));
    let forward = KeyEvent::new(KeyCode::Right, KeyModifiers::ALT | KeyModifiers::SHIFT);
    for (key, direction, expected, draft) in [
        (back, Direction::Back, side, "side draft"),
        (back, Direction::Back, parent, "parent draft"),
        (forward, Direction::Forward, side, "side draft"),
    ] {
        app.handle_tui_event(&mut tui, backends.session_at_mut(slot), TuiEvent::Key(key))
            .await?;
        let requested = app.navigation.pending.take().expect("navigation request");
        assert_eq!(requested, direction);
        Box::pin(app.navigate_views(&mut tui, &mut backends, requested)).await?;
        app.record_conversation(backends.displayed_owner());
        drain_app_events(
            &mut app,
            &mut tui,
            backends.session_at_mut(slot),
            &mut events,
        )
        .await?;
        assert_eq!(app.primary_thread_id, Some(parent));
        assert_eq!(app.current_displayed_thread_id(), Some(expected));
        assert_eq!(app.chat_widget.composer_text_with_pending(), draft);
        app.windows_sandbox.pending_setup = None;
    }
    backends.shutdown().await?;
    Ok(())
}
