use super::*;
use crate::app::backend_sessions::BackendSessions;
use crate::app::view_navigation::Direction;
use pretty_assertions::assert_eq;

pub(super) async fn navigate_with_key(
    app: &mut App,
    tui: &mut crate::tui::Tui,
    backends: &mut BackendSessions,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    key: KeyEvent,
) -> Result<()> {
    let slot = backends.displayed;
    app.handle_tui_event(tui, backends.session_at_mut(slot), TuiEvent::Key(key))
        .await?;
    loop {
        app.record_conversation(backends.displayed_owner());
        if let Some(direction) = app.take_ready_navigation(events) {
            Box::pin(app.navigate_views(tui, backends, direction)).await?;
            app.record_conversation(backends.displayed_owner());
            return Ok(());
        }
        let event = events.try_recv()?;
        Box::pin(app.handle_event(tui, backends.session_at_mut(slot), event)).await?;
    }
}

#[tokio::test]
async fn embedded_back_exports_the_outgoing_conversation_before_switching() -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let older = server.start_thread(&app.config).await?;
    let older_id = older.session.thread_id;
    app.agents_overview
        .blank_sessions
        .insert(older_id, older.clone());
    app.enqueue_primary_thread_session(older.session, older.turns)
        .await?;
    app.record_conversation(server.backend_id());
    Box::pin(app.handle_event(&mut tui, &mut server, AppEvent::NewSession { name: None })).await?;
    assert_ne!(app.primary_thread_id, Some(older_id));
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.transcript_cells
        .push(Arc::new(crate::history_cell::new_user_prompt(
            "outgoing message".into(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )));
    let dir = tempdir()?;
    let path = dir.path().join("outgoing.md");
    app.app_event_tx.send(AppEvent::ExportTranscript {
        destination: crate::app_event::TranscriptExportDestination::File(path.clone()),
        loaded_only: true,
    });
    let mut backends = BackendSessions::new(server);
    Box::pin(navigate_with_key(
        &mut app,
        &mut tui,
        &mut backends,
        &mut events,
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT),
    ))
    .await?;
    assert_eq!(app.current_displayed_thread_id(), Some(older_id));
    assert!(std::fs::read_to_string(path)?.contains("outgoing message"));
    backends.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn failed_back_does_not_restore_a_sent_prompt_after_new_session() -> Result<()> {
    let (mut app, mut events, mut ops) = Box::pin(make_test_app_with_channels()).await;
    let (_home, source) = super::external_writer_fork_tests::saved_conversation(&mut app)?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let missing = ThreadId::new();
    app.primary_thread_id = Some(missing);
    app.active_thread_id = Some(missing);
    app.record_conversation(server.backend_id());
    app.active_thread_id = None;
    let started = server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            source,
            app.resume_model_settings(),
        )
        .await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.chat_widget.set_queue_autosend_suppressed(true);
    app.chat_widget.insert_str("send once");
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let back = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT);
    let mut backends = BackendSessions::new(server);
    Box::pin(navigate_with_key(
        &mut app,
        &mut tui,
        &mut backends,
        &mut events,
        back,
    ))
    .await?;
    assert_eq!(app.current_displayed_thread_id(), Some(source));
    assert_eq!(app.chat_widget.queued_user_message_texts(), ["send once"]);
    assert!(!app.agents_overview.input_states.contains_key(&source));
    app.chat_widget.set_queue_autosend_suppressed(false);
    assert!(app.chat_widget.maybe_send_next_queued_input());
    assert_matches!(next_user_turn_op(&mut ops), Op::UserTurn { items, .. }
        if items == vec![UserInput::Text { text: "send once".to_string(), text_elements: Vec::new() }]);
    let slot = backends.displayed;
    let server = backends.session_at_mut(slot);
    Box::pin(app.handle_event(&mut tui, server, AppEvent::NewSession { name: None })).await?;
    assert_ne!(app.current_displayed_thread_id(), Some(source));
    Box::pin(navigate_with_key(
        &mut app,
        &mut tui,
        &mut backends,
        &mut events,
        back,
    ))
    .await?;
    assert_eq!(app.current_displayed_thread_id(), Some(source));
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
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
    assert!(
        !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
    );
    backends.shutdown().await?;
    Ok(())
}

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
