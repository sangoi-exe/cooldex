use super::session_lifecycle_requests::recorded_params;
use super::session_lifecycle_requests::start_recording_app_server;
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
    let source = app.current_displayed_thread_id();
    app.handle_tui_event(
        tui,
        backends.session_at_mut(backends.displayed),
        TuiEvent::Key(key),
    )
    .await?;
    finish_navigation(app, tui, backends, events, source).await
}

async fn finish_navigation(
    app: &mut App,
    tui: &mut crate::tui::Tui,
    backends: &mut BackendSessions,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    source: Option<ThreadId>,
) -> Result<()> {
    let slot = backends.displayed;
    loop {
        app.record_conversation(backends.displayed_owner());
        if let Some(control) = app
            .run_foreground_continuation(
                tui, backends, events, /*waiting_for_initial_session_configured*/ false,
            )
            .await?
        {
            assert!(matches!(control, AppRunControl::Continue));
            if !app.navigation.switch_pending() {
                app.record_conversation(backends.displayed_owner());
                return Ok(());
            }
        } else if let Ok(event) = events.try_recv() {
            if let Some(event) =
                app.admit_foreground_switch(backends.displayed_owner(), event, events)
            {
                let control =
                    Box::pin(app.handle_event(tui, backends.session_at_mut(slot), event)).await?;
                assert!(matches!(control, AppRunControl::Continue));
                // A ready switch can finish in direct event dispatch without a continuation.
                if !app.navigation.switch_pending() && app.current_displayed_thread_id() != source {
                    app.record_conversation(backends.displayed_owner());
                    return Ok(());
                }
            }
        } else {
            let event = app
                .active_thread_rx
                .as_mut()
                .expect("active receiver")
                .try_recv()?
                .event;
            Box::pin(app.handle_active_thread_event(tui, backends.session_at_mut(slot), event))
                .await?;
        }
    }
}

// Observe the surviving view after attachment replay, not an emitted cell that
// a later ResetTranscriptForThreadSwitch can still erase.
async fn settled_history(
    app: &mut App,
    tui: &mut crate::tui::Tui,
    backends: &mut BackendSessions,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
) -> Result<String> {
    let slot = backends.displayed;
    loop {
        if let Some(control) = app
            .run_foreground_continuation(
                tui, backends, events, /*waiting_for_initial_session_configured*/ false,
            )
            .await?
        {
            assert!(matches!(control, AppRunControl::Continue));
            continue;
        }
        let Ok(event) = events.try_recv() else {
            if !app.reconnect.offline
                && let Some(rx) = app.active_thread_rx.as_mut()
                && let Ok(delivery) = rx.try_recv()
            {
                Box::pin(app.handle_active_thread_event(
                    tui,
                    backends.session_at_mut(slot),
                    delivery.event,
                ))
                .await?;
                continue;
            }
            break;
        };
        if let Some(event) = app.admit_foreground_switch(backends.displayed_owner(), event, events)
        {
            let control =
                Box::pin(app.handle_event(tui, backends.session_at_mut(slot), event)).await?;
            assert!(matches!(control, AppRunControl::Continue));
        }
    }
    assert_eq!(app.pending_thread_switch_resets, 0);
    Ok(app
        .transcript_cells
        .iter()
        .map(|cell| lines_to_single_string(&cell.display_lines(512)))
        .collect::<Vec<_>>()
        .join("\n"))
}

async fn open_two_conversations(
    app: &mut App,
    tui: &mut crate::tui::Tui,
    server: &mut AppServerSession,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
) -> Result<(ThreadId, ThreadId)> {
    let older = server.start_thread(&app.config).await?;
    let older_id = older.session.thread_id;
    app.agents_overview
        .blank_sessions
        .insert(older_id, older.clone());
    app.enqueue_primary_thread_session(older.session, older.turns)
        .await?;
    app.record_conversation(server.backend_id());
    Box::pin(app.handle_event(tui, server, AppEvent::NewSession { name: None })).await?;
    let current = app.primary_thread_id.expect("fresh conversation");
    assert_ne!(current, older_id);
    drain_app_events(app, tui, server, events).await?;
    app.record_conversation(server.backend_id());
    Ok((older_id, current))
}

#[tokio::test]
async fn embedded_back_exports_the_outgoing_conversation_before_switching() -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (older_id, _) = Box::pin(open_two_conversations(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
    ))
    .await?;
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
async fn back_finishes_buffered_turn_and_submits_follow_up_once_on_its_source() -> Result<()> {
    buffered_completion_before_switch(FocusSwitch::Back).await
}

#[tokio::test]
async fn dashboard_finishes_buffered_turn_and_submits_follow_up_once_on_its_source() -> Result<()> {
    buffered_completion_before_switch(FocusSwitch::Dashboard).await
}

#[tokio::test]
async fn dashboard_resume_settles_the_source_before_opening_the_picker() -> Result<()> {
    buffered_completion_before_switch(FocusSwitch::Resume).await
}

#[tokio::test]
async fn side_toggle_finishes_buffered_and_posted_follow_ups_on_their_source() -> Result<()> {
    for switch in [FocusSwitch::Toggle, FocusSwitch::ToggleAfterCompletion] {
        buffered_completion_before_switch(switch).await?;
    }
    Ok(())
}

#[tokio::test]
async fn side_command_sends_only_its_literal_input_on_the_retained_side() -> Result<()> {
    buffered_completion_before_switch(FocusSwitch::SideCommand).await
}

#[tokio::test]
async fn inline_side_refuses_competing_queued_departures_on_its_source() -> Result<()> {
    for command in ["/new", "/clear", "/resume other-conversation"] {
        buffered_completion_before_switch(FocusSwitch::Competing(command)).await?;
    }
    Ok(())
}

#[tokio::test]
async fn inline_side_supersedes_a_posted_but_uncommitted_new_session() -> Result<()> {
    buffered_completion_before_switch(FocusSwitch::PostedNew).await
}

#[tokio::test]
async fn inline_side_preempts_queued_directory_change_in_either_order() -> Result<()> {
    for first in [false, true] {
        side_against_departure(Departure::Directory, first).await?;
    }
    Ok(())
}

#[tokio::test]
async fn inline_side_preempts_dashboard_fork_selection_and_ready_phase() -> Result<()> {
    for first in [false, true] {
        side_against_departure(Departure::Fork, first).await?;
        side_against_departure(Departure::ForkReady, first).await?;
    }
    Ok(())
}

#[tokio::test]
async fn inline_side_retains_completed_checkout_without_switching() -> Result<()> {
    for first in [false, true] {
        side_against_departure(Departure::Checkout, first).await?;
    }
    Ok(())
}

#[tokio::test]
async fn refused_directory_change_does_not_replace_failed_side_edit() -> Result<()> {
    for first in [false, true] {
        side_against_departure(Departure::DirectoryWithFailedSide, first).await?;
        side_against_departure(Departure::CheckoutWithFailedSide, first).await?;
    }
    Ok(())
}

#[tokio::test]
async fn inline_side_preempts_automatic_safety_retry_in_either_order() -> Result<()> {
    for first in [false, true] {
        side_against_departure(Departure::AutomaticRetry, first).await?;
    }
    Ok(())
}

#[tokio::test]
async fn dashboard_checkout_before_inline_side_keeps_the_side() -> Result<()> {
    side_against_departure(Departure::Dashboard, true).await
}

#[tokio::test]
async fn dashboard_checkout_after_inline_side_keeps_the_side() -> Result<()> {
    side_against_departure(Departure::Dashboard, false).await
}

#[tokio::test]
async fn dashboard_checkout_before_refused_side_keeps_the_edit() -> Result<()> {
    side_against_departure(Departure::DashboardWithFailedSide, true).await
}

#[tokio::test]
async fn dashboard_checkout_after_refused_side_keeps_the_edit() -> Result<()> {
    side_against_departure(Departure::DashboardWithFailedSide, false).await
}

#[tokio::test]
async fn automatic_retry_waits_for_buffered_answer() -> Result<()> {
    side_against_departure(Departure::RetryWithoutSide(RetryActivity::Answer), false).await
}

#[tokio::test]
async fn automatic_retry_interrupts_without_buffered_answer() -> Result<()> {
    side_against_departure(Departure::RetryWithoutSide(RetryActivity::None), false).await
}

#[tokio::test]
async fn completed_turn_releases_queued_clear_instead_of_automatic_retry() -> Result<()> {
    side_against_departure(
        Departure::RetryWithoutSide(RetryActivity::CompleteWithClear),
        false,
    )
    .await
}

#[derive(Clone, Copy)]
enum RetryActivity {
    None,
    Answer,
    CompleteWithClear,
}

#[derive(Clone, Copy)]
enum Departure {
    Directory,
    DirectoryWithFailedSide,
    Fork,
    ForkReady,
    Checkout,
    CheckoutWithFailedSide,
    Dashboard,
    DashboardWithFailedSide,
    AutomaticRetry,
    RetryWithoutSide(RetryActivity),
}

async fn retain_side(
    app: &mut App,
    server: &mut AppServerSession,
    source: ThreadId,
) -> Result<ThreadId> {
    let side = Box::pin(server.start_thread(&app.config)).await?;
    let id = side.session.thread_id;
    assert_ne!(id, source);
    app.thread_event_channels.insert(
        id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            side.session,
            side.turns,
        ),
    );
    app.side_threads.insert(id, SideThreadState::new(source));
    app.sync_side_thread_ui();
    Ok(id)
}

fn synthetic_checkout(
    app: &App,
    target: &Path,
) -> (
    codex_worktree::WorktreeManager,
    codex_worktree::ManagedWorktree,
) {
    let manager = codex_worktree::WorktreeManager::new(
        codex_worktree::WorktreeSettings::for_cli(&app.config.codex_home, None)
            .expect("test worktree settings"),
    );
    let checkout = codex_worktree::ManagedWorktree {
        root: target.to_path_buf(),
        cwd: target.to_path_buf(),
        source_root: app.config.cwd.to_path_buf(),
        source_cwd: app.config.cwd.to_path_buf(),
        head_sha: "a".repeat(40),
        branch: None,
    };
    (manager, checkout)
}

fn checkout_completion(app: &mut App, source: ThreadId, target: &Path, failed: bool) -> AppEvent {
    app.pending_managed_worktree_creation = true;
    let result = if failed {
        Err("checkout creation failed".into())
    } else {
        Ok(synthetic_checkout(app, target))
    };
    AppEvent::ManagedWorktreeCreated(Box::new(crate::app_event::ManagedWorktreeCreated {
        source_thread_id: source,
        source_cwd: app.config.cwd.clone(),
        mode: crate::app_event::ManagedWorktreeMode::New,
        name: None,
        result,
    }))
}

#[tokio::test]
async fn explicit_side_close_discards_follow_up_despite_unusable_checkout() -> Result<()> {
    for checkout in [CloseCheckout::Failed, CloseCheckout::Stale] {
        for checkout_first in [true, false] {
            Box::pin(close_side_during_checkout(checkout, checkout_first)).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn explicit_side_close_preempts_matching_dashboard_checkout() -> Result<()> {
    Box::pin(close_side_during_checkout(CloseCheckout::Dashboard, true)).await
}

#[tokio::test]
async fn matching_dashboard_checkout_respects_pending_side_close() -> Result<()> {
    Box::pin(close_side_during_checkout(CloseCheckout::Dashboard, false)).await
}

#[derive(Clone, Copy)]
enum CloseCheckout {
    Failed,
    Stale,
    Dashboard,
}

async fn close_side_during_checkout(checkout: CloseCheckout, checkout_first: bool) -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let fixture = tempdir()?;
    if matches!(checkout, CloseCheckout::Dashboard) {
        app.config.cwd = fixture.path().abs();
        app.harness_overrides.cwd = Some(fixture.path().to_path_buf());
    }
    let (mut server, requests, proxy) =
        Box::pin(session_lifecycle_requests::record_queued_turns(&app.config)).await?;
    let started = Box::pin(server.start_thread(&app.config)).await?;
    let parent = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let side = retain_side(&mut app, &mut server, parent).await?;
    let target = app.config.cwd.to_path_buf().join("retained-checkout");
    let failed = matches!(checkout, CloseCheckout::Failed);
    let ordinary = (!matches!(checkout, CloseCheckout::Dashboard))
        .then(|| checkout_completion(&mut app, parent, &target, failed));
    Box::pin(app.select_agent_thread(&mut tui, &mut server, side)).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(side));
    let result = if let Some(event) = ordinary {
        event
    } else {
        // Exercise the delivered value only. The cleanup guard cannot resolve a
        // nonexistent root in this private directory, even on a failed assertion.
        assert_eq!(target, fixture.path().join("retained-checkout"));
        assert!(!target.try_exists()?);
        let (manager, checkout) = synthetic_checkout(&app, &target);
        app.pending_managed_worktree_creation = true;
        app.agents_overview
            .view_state
            .lock()
            .unwrap()
            .creating_worktree = true;
        AppEvent::AgentsOverviewWorktreeCreated(Ok(PendingWorktree {
            origin: app.dashboard_origin(server.backend_id()),
            manager,
            checkout: Some(checkout),
        }))
    };
    app.enqueue_thread_notification(side, turn_started_notification(side, "running"))
        .await?;
    Box::pin(app.drain_active_thread_events(&mut tui)).await?;
    app.chat_widget.apply_external_edit("discard Q".into());
    app.chat_widget.handle_key_event(KeyCode::Tab.into());
    assert_eq!(app.chat_widget.queued_user_message_texts(), ["discard Q"]);
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.enqueue_thread_notification(
        side,
        turn_completed_notification(side, "running", TurnStatus::Completed),
    )
    .await?;
    assert!(!app.active_thread_rx.as_ref().unwrap().is_empty());
    if checkout_first {
        app.app_event_tx.send(result);
        assert!(app.request_side_return());
    } else {
        assert!(app.request_side_return());
        app.app_event_tx.send(result);
    }
    let mut backends = BackendSessions::new(server);
    if matches!(checkout, CloseCheckout::Dashboard) {
        // Close must be ready before processing the buffered completion. Never
        // open the synthetic checkout even when the wrong departure wins.
        let owner = backends.displayed_owner();
        while let Ok(event) = events.try_recv() {
            assert!(app.admit_foreground_switch(owner, event, &events).is_none());
        }
        let close = app
            .take_ready_foreground_switch(owner, &events)
            .expect("close must not wait for the side's buffered completion");
        assert!(matches!(
            close,
            AppEvent::SwitchSideConversation { close: true, .. }
        ));
        let control = Box::pin(app.handle_event(
            &mut tui,
            backends.session_at_mut(backends.displayed),
            close,
        ))
        .await?;
        assert!(matches!(control, AppRunControl::Continue));
    } else {
        Box::pin(finish_navigation(
            &mut app,
            &mut tui,
            &mut backends,
            &mut events,
            Some(side),
        ))
        .await?;
    }
    let history = Box::pin(settled_history(
        &mut app,
        &mut tui,
        &mut backends,
        &mut events,
    ))
    .await?;
    assert_eq!(app.current_displayed_thread_id(), Some(parent));
    assert!(!app.side_threads.contains_key(&side));
    assert!(!app.pending_managed_worktree_creation);
    assert!(
        !app.agents_overview
            .view_state
            .lock()
            .unwrap()
            .creating_worktree
    );
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
    for method in ["turn/start", "turn/steer", "thread/shellCommand"] {
        assert!(recorded_params(&requests, method).is_empty(), "{method}");
    }
    let expected = if failed {
        "checkout creation failed".to_string()
    } else {
        format!("A checkout was retained at {}", target.display())
    };
    assert!(history.contains(&expected), "{history}");
    backends.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn queued_side_keeps_declined_checkout_notice_after_attachment() -> Result<()> {
    Box::pin(queued_side_during_checkout(false)).await
}

#[tokio::test]
async fn replayed_side_keeps_declined_checkout_notice_after_both_attachments() -> Result<()> {
    Box::pin(queued_side_during_checkout(true)).await
}

async fn queued_side_during_checkout(offscreen: bool) -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let (mut server, requests, proxy) =
        Box::pin(session_lifecycle_requests::record_queued_turns(&app.config)).await?;
    let started = Box::pin(server.start_thread(&app.config)).await?;
    let source = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let side = retain_side(&mut app, &mut server, source).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.record_conversation(server.backend_id());
    app.enqueue_thread_notification(source, turn_started_notification(source, "running"))
        .await?;
    Box::pin(app.drain_active_thread_events(&mut tui)).await?;
    app.chat_widget.apply_external_edit("/side question".into());
    app.chat_widget.handle_key_event(KeyCode::Tab.into());
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        ["/side question"]
    );
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    if offscreen {
        Box::pin(app.select_agent_thread(&mut tui, &mut server, side)).await?;
        drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
        assert_eq!(app.current_displayed_thread_id(), Some(side));
    }
    app.enqueue_thread_notification(
        source,
        turn_completed_notification(source, "running", TurnStatus::Completed),
    )
    .await?;
    if offscreen {
        // Returning to the parent replays completion and releases the queued
        // side command behind the first attachment's transcript reset.
        app.app_event_tx.send(AppEvent::SwitchSideConversation {
            origin: side,
            close: false,
        });
    } else {
        assert!(!app.active_thread_rx.as_ref().unwrap().is_empty());
    }
    let target = app.config.cwd.to_path_buf().join("retained-checkout");
    let stale = checkout_completion(&mut app, side, &target, false);
    app.app_event_tx.send(stale);
    let mut backends = BackendSessions::new(server);
    let history = Box::pin(settled_history(
        &mut app,
        &mut tui,
        &mut backends,
        &mut events,
    ))
    .await?;
    assert_eq!(app.current_displayed_thread_id(), Some(side));
    let turns = recorded_params(&requests, "turn/start");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["threadId"], side.to_string());
    assert_eq!(turns[0]["input"][0]["text"], "question");
    assert!(
        history.contains(&format!("A checkout was retained at {}", target.display())),
        "{history}"
    );
    backends.shutdown().await?;
    proxy.await??;
    Ok(())
}

async fn side_against_departure(departure: Departure, departure_first: bool) -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let fixture = tempdir()?;
    let failed = matches!(
        departure,
        Departure::DirectoryWithFailedSide
            | Departure::CheckoutWithFailedSide
            | Departure::DashboardWithFailedSide
    );
    // The recording proxy rejects a fork when its cwd ends in "failure".
    let cwd = fixture
        .path()
        .join(if failed { "failure" } else { "source" });
    let mut target = fixture.path().join("trusted");
    std::fs::create_dir(&cwd)?;
    std::fs::create_dir(&target)?;
    app.config.cwd = cwd.clone().abs();
    app.harness_overrides.cwd = Some(cwd.clone());
    let dashboard = matches!(
        departure,
        Departure::Dashboard | Departure::DashboardWithFailedSide
    );
    if dashboard {
        let _git = super::background_task_defaults_tests::init_dashboard_project(&cwd)?;
        let home = fixture.path().join("home");
        std::fs::create_dir(&home)?;
        app.config.codex_home = home.abs();
        app.chat_widget.windows_sandbox_local_server = cfg!(target_os = "windows");
        super::background_task_defaults_tests::trust_launch_folder(&mut app);
    }
    let (mut server, requests, proxy) =
        Box::pin(session_lifecycle_requests::record_queued_turns(&app.config)).await?;
    let started = Box::pin(server.start_thread(&app.config)).await?;
    let source = started.session.thread_id;
    let saved = serde_json::from_str(
        r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"saved source history"}]}"#,
    )?;
    server.thread_inject_items(source, vec![saved]).await?;
    if matches!(
        departure,
        Departure::AutomaticRetry | Departure::RetryWithoutSide(_)
    ) {
        // The manual widget writes commands to a test channel. A real attachment
        // binds the submitted prompt to the recording server's turn/start ID.
        Box::pin(app.replace_chat_widget_with_app_server_thread(
            &mut tui,
            started,
            crate::app::session_lifecycle::ThreadAttachPresentation::SessionLineage,
            None,
            crate::app::session_lifecycle::OutgoingInput::QuestionsAndPicker,
        ))
        .await?;
    } else {
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await?;
    }
    app.record_conversation(server.backend_id());
    assert_eq!(app.chat_widget.config_ref().cwd.as_path(), cwd);
    assert!(app.chat_widget.can_change_working_directory(source));
    assert!(
        app.chat_widget
            .rollout_path()
            .as_deref()
            .is_some_and(rollout_path_is_resumable)
    );
    assert!(!app.agents_overview.blank_sessions.contains_key(&source));
    let destination = if failed || matches!(departure, Departure::RetryWithoutSide(_)) {
        source
    } else {
        retain_side(&mut app, &mut server, source).await?
    };
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    requests.lock().unwrap().clear();
    let mut competitor = match departure {
        Departure::Directory | Departure::DirectoryWithFailedSide => {
            app.enqueue_thread_notification(source, turn_started_notification(source, "running"))
                .await?;
            Box::pin(app.drain_active_thread_events(&mut tui)).await?;
            app.chat_widget.apply_external_edit("/cd ../trusted".into());
            app.chat_widget.handle_key_event(KeyCode::Tab.into());
            assert_eq!(
                app.chat_widget.queued_user_message_texts(),
                ["/cd ../trusted"]
            );
            drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
            app.enqueue_thread_notification(
                source,
                turn_completed_notification(source, "running", TurnStatus::Completed),
            )
            .await?;
            if departure_first {
                Box::pin(app.drain_active_thread_events(&mut tui)).await?;
                assert!(!events.is_empty());
            }
            None
        }
        Departure::Fork => Some(AppEvent::ForkAgentsOverviewThread { thread_id: source }),
        Departure::ForkReady => Some(AppEvent::ForkAgentsOverviewThreadReady {
            thread_id: source,
            trust: None,
        }),
        Departure::Checkout | Departure::CheckoutWithFailedSide => {
            Some(checkout_completion(&mut app, source, &target, false))
        }
        Departure::Dashboard | Departure::DashboardWithFailedSide => {
            Box::pin(app.new_agents_overview_worktree(
                &mut tui,
                &mut server,
                Some(cwd.clone().abs()),
            ))
            .await;
            assert!(app.pending_managed_worktree_creation);
            let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    let event = events.recv().await.expect("dashboard worker");
                    if let AppEvent::AgentsOverviewWorktreeCreated(result) = event {
                        break result.expect("dashboard checkout");
                    }
                    let control = Box::pin(app.handle_event(&mut tui, &mut server, event))
                        .await
                        .expect("dashboard setup");
                    assert!(matches!(control, AppRunControl::Continue));
                }
            })
            .await?;
            target = result
                .checkout
                .as_ref()
                .expect("nonempty checkout")
                .root
                .clone();
            assert!(target.starts_with(fixture.path()));
            Some(AppEvent::AgentsOverviewWorktreeCreated(Ok(result)))
        }
        Departure::AutomaticRetry | Departure::RetryWithoutSide(_) => {
            let choice = Some(codex_config::types::SafetyBufferingChoice::RetryWithFasterModel);
            app.local_settings.tui.safety_buffering_last_choice = choice;
            app.local_settings.tui.safety_buffering_auto_apply = true;
            app.chat_widget
                .local_settings
                .tui
                .safety_buffering_last_choice = choice;
            app.chat_widget
                .local_settings
                .tui
                .safety_buffering_auto_apply = true;
            app.chat_widget
                .apply_external_edit("source question".into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
            drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
            assert_eq!(recorded_params(&requests, "turn/start").len(), 1);
            requests.lock().unwrap().clear();
            app.enqueue_thread_notification(
                source,
                turn_started_notification(source, "queue-turn"),
            )
            .await?;
            Box::pin(app.drain_active_thread_events(&mut tui)).await?;
            if matches!(
                departure,
                Departure::RetryWithoutSide(RetryActivity::CompleteWithClear)
            ) {
                app.chat_widget.apply_external_edit("/clear".into());
                app.chat_widget.handle_key_event(KeyCode::Tab.into());
                assert_eq!(app.chat_widget.queued_user_message_texts(), ["/clear"]);
            }
            drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
            app.enqueue_thread_notification(
                source,
                ServerNotification::ModelSafetyBufferingUpdated(
                    codex_app_server_protocol::ModelSafetyBufferingUpdatedNotification {
                        thread_id: source.to_string(),
                        turn_id: "queue-turn".into(),
                        model: "gpt-5".into(),
                        use_cases: Vec::new(),
                        reasons: Vec::new(),
                        show_buffering_ui: true,
                        faster_model: Some("gpt-5-mini".into()),
                    },
                ),
            )
            .await?;
            if let Departure::RetryWithoutSide(activity) = departure {
                let buffered = match activity {
                    RetryActivity::None => None,
                    RetryActivity::Answer => Some(agent_message_delta_notification(
                        source,
                        "queue-turn",
                        "reply",
                        "answer",
                    )),
                    RetryActivity::CompleteWithClear => Some(turn_completed_notification(
                        source,
                        "queue-turn",
                        TurnStatus::Completed,
                    )),
                };
                if let Some(notification) = buffered {
                    app.enqueue_thread_notification(source, notification)
                        .await?;
                }
                let mut backends = BackendSessions::new(server);
                let history = Box::pin(settled_history(
                    &mut app,
                    &mut tui,
                    &mut backends,
                    &mut events,
                ))
                .await?;
                let interrupts = recorded_params(&requests, "turn/interrupt");
                if !matches!(activity, RetryActivity::None) {
                    assert!(interrupts.is_empty(), "{interrupts:?}: {history}");
                    assert!(recorded_params(&requests, "thread/fork").is_empty());
                    if matches!(activity, RetryActivity::CompleteWithClear) {
                        let starts = recorded_params(&requests, "thread/start");
                        assert_eq!(starts.len(), 1, "{history}");
                        assert_eq!(starts[0]["sessionStartSource"], "clear");
                        assert_ne!(
                            app.current_displayed_thread_id().expect("fresh session"),
                            source
                        );
                    }
                } else {
                    // The proxy acknowledges turn/start but does not persist the synthetic turn.
                    assert_eq!(
                        interrupts,
                        vec![
                            serde_json::json!({"threadId": source.to_string(), "turnId": "queue-turn"})
                        ]
                    );
                }
                backends.shutdown().await?;
                proxy.await??;
                return Ok(());
            }
            if departure_first {
                Box::pin(app.drain_active_thread_events(&mut tui)).await?;
                assert!(app.chat_widget.can_retry_safety_buffered_turn("queue-turn"));
            }
            None
        }
    };
    if departure_first && let Some(event) = competitor.take() {
        app.app_event_tx.send(event);
    }
    app.chat_widget
        .apply_external_edit("/side !literal S".into());
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Enter.into()))
        .await?;
    if let Some(event) = competitor {
        app.app_event_tx.send(event);
    }
    // The guard suppresses new keys, not a side submission already in the event queue.
    app.chat_widget.fork_in_progress = matches!(departure, Departure::ForkReady);
    let mut backends = BackendSessions::new(server);
    let slot = backends.displayed;
    Box::pin(finish_navigation(
        &mut app,
        &mut tui,
        &mut backends,
        &mut events,
        Some(source),
    ))
    .await?;
    let history = Box::pin(settled_history(
        &mut app,
        &mut tui,
        &mut backends,
        &mut events,
    ))
    .await?;
    if dashboard {
        assert_eq!(
            app.current_displayed_thread_id(),
            Some(destination),
            "{history}"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("subdir/file"))?,
            "default branch"
        );
    } else if matches!(departure, Departure::AutomaticRetry) {
        assert!(history.contains("Faster retry was skipped"), "{history}");
        assert!(recorded_params(&requests, "turn/interrupt").is_empty());
        assert_eq!(
            app.local_settings.tui.safety_buffering_last_choice,
            Some(codex_config::types::SafetyBufferingChoice::RetryWithFasterModel)
        );
        assert!(app.local_settings.tui.safety_buffering_auto_apply);
    } else {
        assert!(history.contains("Another conversation change was skipped to keep the side message on its original conversation."), "{history}");
    }
    if dashboard
        || matches!(
            departure,
            Departure::Checkout | Departure::CheckoutWithFailedSide
        )
    {
        assert!(
            history.contains(&format!("A checkout was retained at {}", target.display())),
            "{history}"
        );
        assert!(!app.pending_managed_worktree_creation);
    }
    assert_eq!(app.current_displayed_thread_id(), Some(destination));
    assert!(!app.chat_widget.fork_in_progress);
    drain_app_events(
        &mut app,
        &mut tui,
        backends.session_at_mut(slot),
        &mut events,
    )
    .await?;
    if failed {
        assert_eq!(app.chat_widget.composer_text_with_pending(), "!literal S");
        assert!(recorded_params(&requests, "turn/start").is_empty());
        let forks = recorded_params(&requests, "thread/fork");
        assert_eq!(forks.len(), 1);
        assert_eq!(forks[0]["cwd"], cwd.to_string_lossy().as_ref());
    } else {
        Box::pin(navigate_with_key(
            &mut app,
            &mut tui,
            &mut backends,
            &mut events,
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::CONTROL),
        ))
        .await?;
        drain_app_events(
            &mut app,
            &mut tui,
            backends.session_at_mut(slot),
            &mut events,
        )
        .await?;
        let turns = recorded_params(&requests, "turn/start");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0]["threadId"], destination.to_string());
        assert_eq!(turns[0]["input"].as_array().unwrap().len(), 1);
        assert_eq!(turns[0]["input"][0]["text"], "!literal S");
        assert!(recorded_params(&requests, "thread/fork").is_empty());
        assert!(app.chat_widget.composer_text_with_pending().is_empty());
    }
    assert_eq!(app.current_displayed_thread_id(), Some(source));
    assert_eq!(app.config.cwd.as_path(), cwd);
    assert!(!app.chat_widget.fork_in_progress);
    assert!(!app.navigation.switch_pending());
    assert!(!app.pending_open_resume_picker);
    assert!(app.pending_start_managed_worktree.is_none());
    assert!(app.pending_working_directory_change.is_none());
    assert!(app.pending_managed_worktree_created.is_none());
    assert!(app.pending_managed_worktree_transition.is_none());
    assert!(app.pending_managed_worktree_attach.is_none());
    for method in [
        "thread/start",
        "thread/unsubscribe",
        "thread/shellCommand",
        "turn/steer",
    ] {
        assert!(recorded_params(&requests, method).is_empty(), "{method}");
    }
    backends.shutdown().await?;
    proxy.await??;
    Ok(())
}

// Merge-safety anchor: prove the same source operation at the server, not just an empty composer on arrival.
#[derive(Clone, Copy)]
enum FocusSwitch {
    Back,
    Dashboard,
    Resume,
    Toggle,
    ToggleAfterCompletion,
    SideCommand,
    Competing(&'static str),
    PostedNew,
}

async fn buffered_completion_before_switch(switch: FocusSwitch) -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let competing = match switch {
        FocusSwitch::Competing(command) => Some(command),
        FocusSwitch::PostedNew => Some("/new"),
        _ => None,
    };
    let non_git = competing.map(|_| tempdir()).transpose()?;
    if let Some(dir) = &non_git {
        app.config.cwd = dir.path().abs();
        app.harness_overrides.cwd = Some(dir.path().to_path_buf());
    }
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let (mut server, requests, proxy) =
        Box::pin(start_recording_app_server(&app.config, None, None)).await?;
    let (older, source) = Box::pin(open_two_conversations(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
    ))
    .await?;
    if let Some(dir) = &non_git {
        assert_eq!(app.chat_widget.config_ref().cwd.as_path(), dir.path());
    }
    let destination = match switch {
        FocusSwitch::Back | FocusSwitch::Dashboard => older,
        FocusSwitch::Resume => source,
        FocusSwitch::Toggle
        | FocusSwitch::ToggleAfterCompletion
        | FocusSwitch::SideCommand
        | FocusSwitch::Competing(_)
        | FocusSwitch::PostedNew => retain_side(&mut app, &mut server, source).await?,
    };
    app.enqueue_thread_notification(source, turn_started_notification(source, "running"))
        .await?;
    let started = app
        .active_thread_rx
        .as_mut()
        .expect("source receiver")
        .try_recv()?
        .event;
    Box::pin(app.handle_active_thread_event(&mut tui, &mut server, started)).await?;
    let queued = competing.unwrap_or("only on source");
    app.chat_widget.apply_external_edit(queued.to_string());
    app.chat_widget.handle_key_event(KeyCode::Tab.into());
    assert_eq!(app.chat_widget.queued_user_message_texts(), [queued]);
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert!(recorded_params(&requests, "turn/start").is_empty());
    app.enqueue_thread_notification(
        source,
        turn_completed_notification(source, "running", TurnStatus::Completed),
    )
    .await?;
    assert!(
        !app.active_thread_rx
            .as_ref()
            .expect("source receiver")
            .is_empty()
    );
    let starts = recorded_params(&requests, "thread/start").len();
    let lists = recorded_params(&requests, "thread/list").len();
    if matches!(switch, FocusSwitch::PostedNew) {
        // Completion posts NewSession before Enter posts StartSide; neither has dispatched yet.
        Box::pin(app.drain_active_thread_events(&mut tui)).await?;
        assert!(app.chat_widget.queued_user_message_texts().is_empty());
        assert!(!events.is_empty());
    }
    if matches!(switch, FocusSwitch::ToggleAfterCompletion) {
        // Embedded can poll the key after rendering completion but before dispatching its operation.
        Box::pin(app.drain_active_thread_events(&mut tui)).await?;
        assert!(app.chat_widget.queued_user_message_texts().is_empty());
        assert!(
            app.chat_widget
                .capture_thread_input_state()
                .unwrap()
                .has_pending_start()
        );
        assert!(!events.is_empty());
        assert!(recorded_params(&requests, "turn/start").is_empty());
    }
    let mut backends = BackendSessions::new(server);
    let slot = backends.displayed;
    let back = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT);
    let forward = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT);
    let toggle = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::CONTROL);
    let keys = match switch {
        FocusSwitch::Dashboard | FocusSwitch::Resume => {
            let row = crate::app::agents_overview::tests::overview_thread(
                older,
                None,
                "Other task",
                codex_app_server_protocol::ThreadStatus::Idle,
            );
            let overview = app.agents_overview_view(vec![row], Some(older));
            app.chat_widget.show_bottom_pane_view(Box::new(overview));
            if matches!(switch, FocusSwitch::Resume) {
                vec![KeyEvent::from(KeyCode::Char('o'))]
            } else {
                vec![KeyEvent::from(KeyCode::Right), back]
            }
        }
        FocusSwitch::Back => vec![back, forward],
        FocusSwitch::Toggle | FocusSwitch::ToggleAfterCompletion => vec![toggle, toggle],
        FocusSwitch::SideCommand | FocusSwitch::Competing(_) | FocusSwitch::PostedNew => {
            app.chat_widget
                .apply_external_edit("/side !literal S".into());
            vec![KeyCode::Enter.into(), toggle]
        }
    };
    for (key, displayed) in keys.into_iter().zip([destination, source]) {
        Box::pin(navigate_with_key(
            &mut app,
            &mut tui,
            &mut backends,
            &mut events,
            key,
        ))
        .await?;
        assert_eq!(app.current_displayed_thread_id(), Some(displayed));
        // The source operation must reach the server before we dispatch the destination's events.
        let submitted = recorded_params(&requests, "turn/start");
        if competing.is_some() {
            if displayed == destination {
                let history = Box::pin(settled_history(
                    &mut app,
                    &mut tui,
                    &mut backends,
                    &mut events,
                ))
                .await?;
                assert!(history.contains("Another conversation change was skipped to keep the side message on its original conversation."), "{history}");
            }
        } else {
            let first = submitted.first().expect("source follow-up before switch");
            assert_eq!(first["threadId"], source.to_string());
            assert_eq!(first["input"][0]["text"], "only on source");
            assert_eq!(first["input"].as_array().unwrap().len(), 1);
        }
        if matches!(switch, FocusSwitch::Resume) {
            assert!(std::mem::take(&mut app.pending_open_resume_picker));
            Box::pin(app.apply_resume_picker_selection(
                &mut tui,
                backends.session_at_mut(slot),
                SessionSelection::Exit,
            ))
            .await?;
            assert_eq!(app.current_displayed_thread_id(), Some(source));
        }
        drain_app_events(
            &mut app,
            &mut tui,
            backends.session_at_mut(slot),
            &mut events,
        )
        .await?;
        assert!(app.chat_widget.queued_user_message_texts().is_empty());
        let turns = recorded_params(&requests, "turn/start");
        let inline = matches!(switch, FocusSwitch::SideCommand) || competing.is_some();
        assert_eq!(
            turns.len(),
            if matches!(switch, FocusSwitch::SideCommand) {
                2
            } else {
                1
            }
        );
        if inline {
            let side = turns.last().expect("inline side turn");
            assert_eq!(side["threadId"], destination.to_string());
            assert_eq!(side["input"].as_array().unwrap().len(), 1);
            assert_eq!(side["input"][0]["text"], "!literal S");
            assert!(recorded_params(&requests, "thread/shellCommand").is_empty());
        }
        if competing.is_some() {
            assert_eq!(recorded_params(&requests, "thread/start").len(), starts);
            assert_eq!(recorded_params(&requests, "thread/list").len(), lists);
            assert!(app.chat_widget.composer_text_with_pending().is_empty());
        }
        assert!(recorded_params(&requests, "turn/steer").is_empty());
    }
    backends.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn deferred_worktree_start_checks_the_source_before_back() -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let older_cwd = tempdir()?;
    let mut older_config = app.config.clone();
    older_config.cwd = older_cwd.path().abs();
    let older = server.start_thread(&older_config).await?;
    let older_id = older.session.thread_id;
    assert_ne!(older.session.cwd, app.config.cwd);
    app.agents_overview
        .blank_sessions
        .insert(older_id, older.clone());
    app.enqueue_primary_thread_session(older.session, older.turns)
        .await?;
    app.record_conversation(server.backend_id());
    let current = server.start_thread(&app.config).await?;
    let source = current.session.thread_id;
    Box::pin(app.replace_chat_widget_with_app_server_thread(
        &mut tui,
        current,
        crate::app::session_lifecycle::ThreadAttachPresentation::Fresh,
        None,
        crate::app::session_lifecycle::OutgoingInput::QuestionsAndPicker,
    ))
    .await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.record_conversation(server.backend_id());
    // Reject at source admission, before any Git or worktree allocation.
    app.config.active_project.trust_level =
        Some(codex_protocol::config_types::TrustLevel::Untrusted);
    let source_cwd = app.config.cwd.clone();
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::StartManagedWorktree {
            mode: crate::app_event::ManagedWorktreeMode::New,
            name: None,
        },
    ))
    .await?;
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT)),
    )
    .await?;
    let mut backends = BackendSessions::new(server);
    assert!(matches!(
        app.run_foreground_continuation(
            &mut tui,
            &mut backends,
            &events,
            /*waiting_for_initial_session_configured*/ false
        )
        .await?,
        Some(AppRunControl::Continue)
    ));
    assert_eq!(app.navigation.pending, Some(Direction::Back));
    assert_eq!(app.current_displayed_thread_id(), Some(source));
    assert_eq!(app.config.cwd, source_cwd);
    assert!(app.pending_start_managed_worktree.is_none());
    assert!(next_history_message(&mut events).contains("explicitly untrusted source"));
    backends.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn ineligible_back_is_canceled_even_with_buffered_active_events() -> Result<()> {
    let (mut app, events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let source = ThreadId::new();
    app.enqueue_primary_thread_session(
        test_thread_session(source, app.config.cwd.to_path_buf()),
        Vec::new(),
    )
    .await?;
    app.enqueue_thread_notification(source, turn_started_notification(source, "pending"))
        .await?;
    for (waiting, offline) in [(true, false), (false, true), (false, false)] {
        app.navigation.pending = Some(Direction::Back);
        app.reconnect.offline = offline;
        if !waiting && !offline {
            app.chat_widget.show_selection_view(SelectionViewParams {
                items: vec![SelectionItem {
                    name: "Stay here".into(),
                    ..Default::default()
                }],
                ..SelectionViewParams::picker()
            });
        }
        assert_eq!(app.take_ready_navigation(&events, waiting), None);
        assert_eq!(app.navigation.pending, None);
    }
    assert!(
        !app.active_thread_rx
            .as_ref()
            .expect("source receiver")
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn failed_back_does_not_restore_a_sent_prompt_after_new_session() -> Result<()> {
    let (mut app, mut events, mut ops) = Box::pin(make_test_app_with_channels()).await;
    let source = super::external_writer_fork_tests::saved_conversation(&app)?;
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

fn saved_conversation_in_test_project(app: &mut App) -> Result<ThreadId> {
    trust_test_project(app)?;
    super::external_writer_fork_tests::saved_conversation(app)
}

fn trust_test_project(app: &mut App) -> Result<()> {
    // The saved rollout uses the filesystem root. Resume in the test project without a directory picker.
    app.harness_overrides.cwd = Some(app.config.cwd.to_path_buf());
    crate::legacy_core::config::set_project_trust_level(
        app.config.codex_home.as_path(),
        app.config.cwd.as_path(),
        codex_protocol::config_types::TrustLevel::Trusted,
    )
    .map_err(std::io::Error::other)?;
    Ok(())
}

async fn restore_archived_conversation(
    app: &mut App,
    tui: &mut crate::tui::Tui,
    server: &mut AppServerSession,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    id: ThreadId,
) -> Result<()> {
    assert_eq!(app.primary_thread_id, None);
    app.record_conversation(server.backend_id());
    server.thread_unarchive(id).await?;
    Box::pin(app.handle_app_server_event(
        server,
        codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
            ServerNotification::ThreadUnarchived(ThreadUnarchivedNotification {
                thread_id: id.to_string(),
            }),
        )),
    ))
    .await;
    Box::pin(app.select_agents_overview_thread(tui, server, id)).await?;
    drain_app_events(app, tui, server, events).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(id));
    app.record_conversation(server.backend_id());
    Ok(())
}

#[tokio::test]
async fn picker_restore_keeps_the_new_attachment_when_archive_broadcasts_arrive_late() -> Result<()>
{
    Box::pin(picker_restore_across_focus_change(
        /*back_before_broadcasts*/ false,
    ))
    .await
}

#[tokio::test]
async fn picker_restore_preserves_forward_and_fresh_answer_after_immediate_back() -> Result<()> {
    Box::pin(picker_restore_across_focus_change(
        /*back_before_broadcasts*/ true,
    ))
    .await
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(app_server_instance)]
async fn another_clients_restore_does_not_preserve_the_old_subscription() -> Result<()> {
    Box::pin(supervised_picker_restore(RestoreCase::OtherClient)).await
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(app_server_instance)]
async fn supervised_startup_restore_covers_earlier_foreign_cycle_but_not_later_archive()
-> Result<()> {
    Box::pin(supervised_picker_restore(RestoreCase::Startup)).await
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(app_server_instance)]
async fn supervised_same_id_restore_keeps_draft_and_replaces_retired_visit() -> Result<()> {
    Box::pin(supervised_picker_restore(RestoreCase::SameId)).await
}

#[cfg(target_os = "linux")]
enum RestoreCase {
    OtherClient,
    Startup,
    SameId,
}

#[cfg(target_os = "linux")]
async fn supervised_picker_restore(case: RestoreCase) -> Result<()> {
    use crate::app_server_instance::AppServerInstance;
    use crate::app_server_instance::isolated_instance_launch;
    use crate::app_server_session::ThreadParamsMode;
    use crate::backend_id::BackendId;

    let home = tempdir()?;
    std::fs::write(
        home.path().join("config.toml"),
        "[tui]\napp_server_mode = \"instance_child\"\n",
    )?;
    let (mut original, mut original_events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let (mut restoring, mut restoring_events, _other_ops) =
        Box::pin(make_test_app_with_channels()).await;
    // The picker reads trust from the shared server, not from either client's home.
    let project = home.path().join("project");
    std::fs::create_dir(&project)?;
    original.config.cwd = project.abs();
    restoring.config.cwd = project.abs();
    restoring.harness_overrides.cwd = Some(project.clone());
    crate::legacy_core::config::set_project_trust_level(
        home.path(),
        &project,
        codex_protocol::config_types::TrustLevel::Trusted,
    )
    .map_err(std::io::Error::other)?;
    let id = ThreadId::from_string(
        &app_test_support::create_fake_rollout(
            home.path(),
            "2026-01-01T00-00-00",
            "2026-01-01T00:00:00Z",
            "Shared conversation",
            Some(original.config.model_provider_id.as_str()),
            None,
        )
        .expect("shared rollout"),
    )?;
    let started = AppServerInstance::start(isolated_instance_launch(
        home.path(),
        /*ignore_project_config*/ false,
    )?)
    .await?;
    let backend = BackendId::new();
    let mut second = AppServerSession::new(
        backend,
        crate::connect_remote_app_server(started.supervisor.endpoint().clone()).await?,
        ThreadParamsMode::Embedded,
    );
    let mut first =
        AppServerSession::new_instance_child(backend, started.client, started.supervisor);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    original.app_server_target = AppServerTarget::InstanceChild;
    original.harness_overrides.cwd = Some(project.clone());
    let mut older_id = None;
    if matches!(case, RestoreCase::Startup) {
        second.thread_archive(id).await?;
        second.thread_unarchive(id).await?;
        let mut owner = Some(first);
        let picker = crate::startup_resume_picker_session(&mut owner);
        let outcome = Box::pin(crate::resume_picker::restore_in_picker(
            picker,
            &original.config,
            None,
            id,
            true,
        ))
        .await?;
        assert_matches!(outcome.into_startup_selection(owner.as_mut()), crate::resume_picker::SessionSelection::Resume(target) if target.thread_id == id);
        first = owner.expect("supervised connection survives the picker");
        assert!(first.is_instance_child());
    } else if matches!(case, RestoreCase::SameId) {
        let older = first.start_thread(&original.config).await?;
        older_id = Some(older.session.thread_id);
        original
            .agents_overview
            .blank_sessions
            .insert(older.session.thread_id, older.clone());
        original.primary_thread_id = older_id;
        original.active_thread_id = older_id;
        original.record_conversation(backend);
        original.active_thread_id = None;
    }
    let opened = Box::pin(first.resume_thread(
        &original.local_settings,
        original.config.clone(),
        id,
        original.resume_model_settings(),
    ))
    .await?;
    original
        .enqueue_primary_thread_session(opened.session, opened.turns)
        .await?;
    drain_app_events(&mut original, &mut tui, &mut first, &mut original_events).await?;
    original.record_conversation(backend);
    if matches!(case, RestoreCase::Startup) {
        original.confirm_picker_attachment(&mut first, id);
        for _ in 0..2 {
            let unarchive = next_removal_broadcast(&mut first, id, true).await?;
            Box::pin(original.handle_backend_event(&first, unarchive)).await;
        }
        assert!(!original.thread_unavailable(id));
        Box::pin(original.submit_thread_op(&mut first, id, Op::set_thread_name("restored".into())))
            .await?;
        assert_eq!(
            first.thread_read(id, false).await?.name.as_deref(),
            Some("restored")
        );
        second.thread_archive(id).await?;
        let archive = next_removal_broadcast(&mut first, id, false).await?;
        Box::pin(original.handle_backend_event(&first, archive)).await;
        assert!(original.thread_unavailable(id));
        drain_app_events(&mut original, &mut tui, &mut first, &mut original_events).await?;
        Box::pin(original.submit_thread_op(&mut first, id, Op::set_thread_name("blocked".into())))
            .await?;
        assert!(next_history_message(&mut original_events).contains("no operation was sent"));
        second.shutdown().await?;
        first.shutdown().await?;
        return Ok(());
    }
    original.chat_widget.insert_str("main draft");
    super::session_lifecycle_requests::type_question_answer(&mut original, id);
    assert!(
        original
            .chat_widget
            .capture_thread_input_state()
            .unwrap()
            .questions
            .is_some()
    );

    if let Some(older) = older_id {
        second.thread_archive(id).await?;
        let outcome = Box::pin(crate::resume_picker::restore_in_picker(
            first.request_view(),
            &original.config,
            Some(id),
            id,
            false,
        ))
        .await?;
        Box::pin(original.apply_resume_picker_outcome(&mut tui, &mut first, outcome)).await?;
        drain_app_events(&mut original, &mut tui, &mut first, &mut original_events).await?;
        let event = next_removal_broadcast(&mut first, id, true).await?;
        Box::pin(original.handle_backend_event(&first, event)).await;
        assert!(!original.thread_unavailable(id));
        assert_eq!(
            original.chat_widget.composer_text_with_pending(),
            "main draft"
        );
        assert!(
            original
                .chat_widget
                .capture_thread_input_state()
                .unwrap()
                .questions
                .is_none()
        );
        let mut backends = BackendSessions::new(first);
        for (key, expected) in [('h', older), ('l', id)] {
            Box::pin(navigate_with_key(
                &mut original,
                &mut tui,
                &mut backends,
                &mut original_events,
                KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT),
            ))
            .await?;
            assert_eq!(original.current_displayed_thread_id(), Some(expected));
            let slot = backends.displayed;
            drain_app_events(
                &mut original,
                &mut tui,
                backends.session_at_mut(slot),
                &mut original_events,
            )
            .await?;
        }
        assert_eq!(
            original.chat_widget.composer_text_with_pending(),
            "main draft"
        );
        second.shutdown().await?;
        backends.shutdown().await?;
        return Ok(());
    }
    let current = second.start_thread(&restoring.config).await?;
    let other_id = current.session.thread_id;
    restoring
        .enqueue_primary_thread_session(current.session, current.turns)
        .await?;
    restoring.record_conversation(backend);
    let outcome = Box::pin(crate::resume_picker::archive_then_restore_in_picker(
        &second,
        &restoring.config,
        other_id,
        id,
    ))
    .await?;
    Box::pin(restoring.apply_resume_picker_outcome(&mut tui, &mut second, outcome)).await?;
    drain_app_events(&mut restoring, &mut tui, &mut second, &mut restoring_events).await?;
    restoring.record_conversation(backend);
    assert_eq!(
        restoring.current_displayed_thread_id(),
        Some(id),
        "picker transcript: {:?}",
        restoring
            .transcript_cells
            .iter()
            .map(|cell| lines_to_single_string(&cell.display_lines(120)))
            .collect::<Vec<_>>()
    );
    super::session_lifecycle_requests::type_question_answer(&mut restoring, id);
    // The old connection can see a loaded thread without owning its new subscription.
    assert_ne!(
        first.thread_read(id, false).await?.status,
        codex_app_server_protocol::ThreadStatus::NotLoaded
    );
    for unarchive in [false, true] {
        let old = next_removal_broadcast(&mut first, id, unarchive).await?;
        Box::pin(original.handle_backend_event(&first, old)).await;
        if unarchive {
            let new = next_removal_broadcast(&mut second, id, true).await?;
            Box::pin(restoring.handle_backend_event(&second, new)).await;
        }
        assert_eq!(
            original.thread_event_channels[&id].attachment(),
            ThreadEventAttachment::ReplayOnly
        );
        assert_eq!(
            restoring.thread_event_channels[&id].attachment(),
            ThreadEventAttachment::Live
        );
        assert!(
            original
                .chat_widget
                .capture_thread_input_state()
                .unwrap()
                .questions
                .is_none()
        );
        assert!(
            restoring
                .chat_widget
                .capture_thread_input_state()
                .unwrap()
                .questions
                .is_some()
        );
    }
    Box::pin(original.handle_event(&mut tui, &mut first, AppEvent::NewSession { name: None }))
        .await?;
    drain_app_events(&mut original, &mut tui, &mut first, &mut original_events).await?;
    let fresh = original.current_displayed_thread_id().expect("new session");
    assert_ne!(fresh, id);
    let mut backends = BackendSessions::new(first);
    Box::pin(navigate_with_key(
        &mut original,
        &mut tui,
        &mut backends,
        &mut original_events,
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT),
    ))
    .await?;
    assert_eq!(original.current_displayed_thread_id(), Some(fresh));
    second.shutdown().await?;
    backends.shutdown().await?;
    Ok(())
}

async fn next_removal_broadcast(
    server: &mut AppServerSession,
    id: ThreadId,
    unarchive: bool,
) -> Result<crate::app_server_session::AppServerSessionEvent> {
    let id = id.to_string();
    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = server.next_event().await.expect("live backend");
            let codex_app_server_client::AppServerEvent::ServerNotification(notification) =
                &event.event
            else {
                continue;
            };
            let restored = match notification.as_ref() {
                ServerNotification::ThreadArchived(notice) if notice.thread_id == id => false,
                ServerNotification::ThreadUnarchived(notice) if notice.thread_id == id => true,
                _ => continue,
            };
            assert_eq!(restored, unarchive);
            assert_eq!(event.backend_id, server.backend_id());
            break event;
        }
    })
    .await?;
    Ok(event)
}

#[tokio::test]
async fn picker_archive_recovers_interrupted_follow_up_without_sending() -> Result<()> {
    use codex_protocol::items::TurnItem;
    use codex_protocol::items::UserMessageItem;
    use codex_protocol::user_input::UserInput as CoreUserInput;

    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    trust_test_project(&mut app)?;
    let (id, path) =
        super::prompt_edit_tests::create_prompt_edit_rollout(&app.config, &[], None).await?;
    super::prompt_edit_tests::append_turn_start(&path, "root").await?;
    super::prompt_edit_tests::append_item(
        &path,
        id,
        "root",
        TurnItem::UserMessage(UserMessageItem::new(&[CoreUserInput::Text {
            text: "initial request".into(),
            text_elements: vec![],
        }])),
    )
    .await?;
    let (mut parked, _tx, _events, _submitted) = make_chatwidget_manual_with_sender().await;
    parked.handle_thread_session(test_thread_session(id, app.config.cwd.to_path_buf()));
    parked.handle_server_notification(turn_started_notification(id, "root"), None);
    parked.apply_external_edit("follow-up".into());
    parked.handle_key_event(KeyCode::Tab.into());
    parked.apply_external_edit("ordinary draft".into());
    assert_eq!(parked.queued_user_message_texts(), ["follow-up"]);
    app.agents_overview
        .input_states
        .insert(id, parked.capture_thread_input_state().unwrap());
    codex_rollout::append_rollout_item_to_path(
        &path,
        &RolloutItem::EventMsg(super::pagination_completion_tests::interrupted_turn("root")),
    )
    .await?;
    let (mut server, requests, proxy) =
        Box::pin(start_recording_app_server(&app.config, None, None)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let current = server.start_thread(&app.config).await?;
    let current_id = current.session.thread_id;
    app.enqueue_primary_thread_session(current.session, current.turns)
        .await?;
    let outcome = Box::pin(crate::resume_picker::archive_then_restore_in_picker(
        &server,
        &app.config,
        current_id,
        id,
    ))
    .await?;
    Box::pin(app.apply_resume_picker_outcome(&mut tui, &mut server, outcome)).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(id));
    assert!(
        app.thread_event_channels[&id]
            .store
            .lock()
            .await
            .turns
            .iter()
            .any(|turn| turn.id == "root" && turn.status == TurnStatus::Interrupted)
    );
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "follow-up\nordinary draft"
    );
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
    assert!(recorded_params(&requests, "turn/start").is_empty());
    assert!(recorded_params(&requests, "turn/steer").is_empty());
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}

async fn picker_restore_across_focus_change(back_before_broadcasts: bool) -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let saved = saved_conversation_in_test_project(&mut app)?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let backend = server.backend_id();
    Box::pin(app.select_agents_overview_thread(&mut tui, &mut server, saved)).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(saved));
    app.record_conversation(backend);
    app.chat_widget.insert_str("kept ordinary draft");
    super::session_lifecycle_requests::type_question_answer(&mut app, saved);
    let first = server.start_thread(&app.config).await?;
    let first_id = first.session.thread_id;
    app.agents_overview.blank_sessions.insert(first_id, first);
    Box::pin(app.select_agents_overview_thread(&mut tui, &mut server, first_id)).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(first_id));
    assert!(app.agents_overview.input_states[&saved].questions.is_some());
    app.record_conversation(backend);
    app.chat_widget.insert_str("unrelated draft");
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        Box::pin(crate::resume_picker::archive_then_restore_in_picker(
            &server,
            &app.config,
            first_id,
            saved,
        )),
    )
    .await??;
    Box::pin(app.apply_resume_picker_outcome(&mut tui, &mut server, outcome)).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    app.record_conversation(backend);
    assert_eq!(app.current_displayed_thread_id(), Some(saved));
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "kept ordinary draft"
    );
    assert!(
        app.chat_widget
            .capture_thread_input_state()
            .unwrap()
            .questions
            .is_none()
    );
    app.chat_widget.apply_external_edit("new lifetime".into());
    super::session_lifecycle_requests::type_question_answer(&mut app, saved);
    let before = app.chat_widget.capture_thread_input_state().unwrap();
    assert!(before.questions.is_some());
    let mut backends = BackendSessions::new(server);
    let slot = backends.displayed;
    for (step, (key, expected, draft)) in [
        ('h', first_id, "unrelated draft"),
        ('h', first_id, "unrelated draft"),
        ('l', saved, "new lifetime"),
    ]
    .into_iter()
    .enumerate()
    {
        if step == usize::from(back_before_broadcasts) {
            let server = backends.session_at_mut(slot);
            let event = next_removal_broadcast(server, saved, true).await?;
            Box::pin(app.handle_backend_event(server, event)).await;
            assert!(!app.agents_overview.removed_threads.contains(&saved));
            if back_before_broadcasts {
                assert!(app.agents_overview.input_states[&saved].questions.is_some());
            } else {
                assert_eq!(
                    app.thread_event_channels[&saved].attachment(),
                    ThreadEventAttachment::Live
                );
                assert!(
                    app.agent_navigation
                        .visible_threads()
                        .iter()
                        .any(|(id, _)| *id == saved)
                );
                assert_eq!(
                    app.chat_widget.capture_thread_input_state().as_ref(),
                    Some(&before)
                );
            }
        }
        Box::pin(navigate_with_key(
            &mut app,
            &mut tui,
            &mut backends,
            &mut events,
            KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT),
        ))
        .await?;
        drain_app_events(
            &mut app,
            &mut tui,
            backends.session_at_mut(slot),
            &mut events,
        )
        .await?;
        assert_eq!(app.current_displayed_thread_id(), Some(expected));
        assert_eq!(app.chat_widget.composer_text_with_pending(), draft);
        assert_eq!(
            app.thread_event_channels[&expected].attachment(),
            ThreadEventAttachment::Live
        );
    }
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(render_bottom_popup(&app.chat_widget, 80).contains("Original answer"));
    let server = backends.session_at_mut(slot);
    server.thread_archive(saved).await?;
    let event = next_removal_broadcast(server, saved, /*unarchive*/ false).await?;
    Box::pin(app.handle_backend_event(server, event)).await;
    assert_eq!(
        app.thread_event_channels[&saved].attachment(),
        ThreadEventAttachment::ReplayOnly
    );
    assert!(
        app.chat_widget
            .capture_thread_input_state()
            .unwrap()
            .questions
            .is_none()
    );
    backends.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn restored_current_visit_is_reachable_by_forward_after_back() -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let saved = saved_conversation_in_test_project(&mut app)?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let first = server.start_thread(&app.config).await?;
    let first_id = first.session.thread_id;
    app.agents_overview
        .blank_sessions
        .insert(first_id, first.clone());
    app.enqueue_primary_thread_session(first.session, first.turns)
        .await?;
    app.record_conversation(server.backend_id());
    Box::pin(app.select_agents_overview_thread(&mut tui, &mut server, saved)).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(saved));
    app.record_conversation(server.backend_id());
    Box::pin(app.archive_current_thread(&mut tui, &mut server)).await?;
    Box::pin(restore_archived_conversation(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
        saved,
    ))
    .await?;
    let mut backends = BackendSessions::new(server);
    for (key, expected) in [('h', first_id), ('l', saved)] {
        app.record_conversation(backends.displayed_owner());
        Box::pin(navigate_with_key(
            &mut app,
            &mut tui,
            &mut backends,
            &mut events,
            KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT),
        ))
        .await?;
        assert_eq!(app.current_displayed_thread_id(), Some(expected));
        let slot = backends.displayed;
        drain_app_events(
            &mut app,
            &mut tui,
            backends.session_at_mut(slot),
            &mut events,
        )
        .await?;
    }
    backends.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn dashboard_archive_parks_displayed_side_until_close_and_allows_a_fresh_side() -> Result<()>
{
    Box::pin(dashboard_archive_with_side_close(
        /*close_before_archive*/ false,
    ))
    .await
}

#[tokio::test]
async fn dashboard_archive_retires_an_already_closed_foreground_side() -> Result<()> {
    Box::pin(dashboard_archive_with_side_close(
        /*close_before_archive*/ true,
    ))
    .await
}

async fn dashboard_archive_with_side_close(close_before_archive: bool) -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.pause_events();
    let parent = saved_conversation_in_test_project(&mut app)?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    Box::pin(app.select_agents_overview_thread(&mut tui, &mut server, parent)).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(parent));
    app.record_conversation(server.backend_id());
    Box::pin(app.handle_start_side(&mut tui, &mut server, parent, None)).await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    let side = app.side_thread_for_parent(parent).expect("original side");
    assert_eq!(app.current_displayed_thread_id(), Some(side));
    app.record_conversation(server.backend_id());
    app.chat_widget.insert_str("only on the original side");
    super::session_lifecycle_requests::type_question_answer(&mut app, side);
    app.open_agents_overview(&server);
    if close_before_archive {
        app.enqueue_thread_notification(side, thread_closed_notification(side))
            .await?;
        assert!(app.agent_navigation.get(&side).unwrap().is_closed);
        assert!(!app.active_thread_rx.as_ref().unwrap().is_empty());
    }
    Box::pin(app.run_agents_overview_action(
        &mut tui,
        &mut server,
        parent,
        crate::app_event::AgentsOverviewAction::Archive,
    ))
    .await?;
    assert_eq!(app.primary_thread_id, None);
    if !close_before_archive {
        let channel = &app.thread_event_channels[&side];
        assert!(channel.receiver.is_some());
        let store = channel.store.lock().await;
        assert!(!store.active);
        assert!(store.input_state.as_ref().unwrap().questions.is_some());
        drop(store);
        Box::pin(app.handle_app_server_event(
            &server,
            codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
                thread_closed_notification(side),
            )),
        ))
        .await;
    }
    assert_eq!(app.side_thread_for_parent(parent), None);
    assert!(!app.thread_event_channels.contains_key(&side));
    assert!(!app.agents_overview.input_states.contains_key(&side));
    assert!(!app.agents_overview.detached_answers.contains_key(&side));
    Box::pin(restore_archived_conversation(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
        parent,
    ))
    .await?;
    Box::pin(app.handle_start_side(&mut tui, &mut server, parent, None)).await?;
    let fresh = app.side_thread_for_parent(parent).expect("fresh side");
    assert_ne!(fresh, side);
    assert_eq!(app.current_displayed_thread_id(), Some(fresh));
    assert!(app.chat_widget.composer_text_with_pending().is_empty());
    assert!(
        app.chat_widget
            .capture_thread_input_state()
            .unwrap()
            .questions
            .is_none()
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn closed_side_drops_both_parked_inputs_with_and_without_a_primary() -> Result<()> {
    for archive in [false, true] {
        let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let other = saved_conversation_in_test_project(&mut app)?;
        let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let (older, parent) = Box::pin(open_two_conversations(
            &mut app,
            &mut tui,
            &mut server,
            &mut events,
        ))
        .await?;
        let side = ThreadId::new();
        app.thread_event_channels.insert(
            side,
            ThreadEventChannel::new_with_session(
                THREAD_EVENT_CHANNEL_CAPACITY,
                test_thread_session(side, app.config.cwd.to_path_buf()),
                Vec::new(),
            ),
        );
        app.side_threads.insert(side, SideThreadState::new(parent));
        app.chat_widget.insert_str("parent draft");
        Box::pin(app.select_agent_thread(&mut tui, &mut server, side)).await?;
        drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
        assert_eq!(app.current_displayed_thread_id(), Some(side));
        app.record_conversation(server.backend_id());
        app.chat_widget.insert_str("side draft");
        super::session_lifecycle_requests::type_question_answer(&mut app, side);
        Box::pin(app.select_agents_overview_thread(&mut tui, &mut server, other)).await?;
        drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
        assert_eq!(app.current_displayed_thread_id(), Some(other));
        app.record_conversation(server.backend_id());
        app.chat_widget.insert_str("unrelated draft");
        if archive {
            Box::pin(app.archive_current_thread(&mut tui, &mut server)).await?;
            assert_eq!(app.primary_thread_id, None);
        }
        assert!(app.agents_overview.input_states[&side].questions.is_some());
        assert!(
            app.thread_event_channels[&side]
                .store
                .lock()
                .await
                .input_state
                .as_ref()
                .unwrap()
                .questions
                .is_some()
        );
        Box::pin(app.handle_app_server_event(
            &server,
            codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
                thread_closed_notification(side),
            )),
        ))
        .await;
        assert!(!app.thread_event_channels.contains_key(&side));
        assert!(!app.agents_overview.input_states.contains_key(&side));
        assert!(!app.agents_overview.detached_answers.contains_key(&side));
        assert_eq!(app.side_thread_for_parent(parent), None);
        if archive {
            // The overview has no current conversation. Reopen the parent before using Back.
            Box::pin(app.select_agents_overview_thread(&mut tui, &mut server, parent)).await?;
            drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
            assert_eq!(app.current_displayed_thread_id(), Some(parent));
            assert_eq!(app.chat_widget.composer_text_with_pending(), "parent draft");
        } else {
            assert_eq!(app.current_displayed_thread_id(), Some(other));
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "unrelated draft"
            );
        }
        let mut backends = BackendSessions::new(server);
        Box::pin(navigate_with_key(
            &mut app,
            &mut tui,
            &mut backends,
            &mut events,
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT),
        ))
        .await?;
        assert_eq!(
            app.current_displayed_thread_id(),
            Some(if archive { older } else { parent })
        );
        assert!(!app.thread_event_channels.contains_key(&side));
        backends.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn back_skips_a_parked_side_closed_by_live_notification() -> Result<()> {
    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (older, parent) = Box::pin(open_two_conversations(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
    ))
    .await?;
    let side = ThreadId::new();
    let channel = ThreadEventChannel::new_with_session(
        THREAD_EVENT_CHANNEL_CAPACITY,
        test_thread_session(side, app.config.cwd.to_path_buf()),
        Vec::new(),
    );
    app.thread_event_channels.insert(side, channel);
    app.side_threads.insert(side, SideThreadState::new(parent));
    app.chat_widget.insert_str("parent draft");
    for thread_id in [side, parent] {
        Box::pin(app.select_agent_thread(&mut tui, &mut server, thread_id)).await?;
        drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
        assert_eq!(app.current_displayed_thread_id(), Some(thread_id));
        app.record_conversation(server.backend_id());
    }
    assert_eq!(app.side_thread_for_parent(parent), Some(side));
    Box::pin(app.handle_app_server_event(
        &server,
        codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
            thread_closed_notification(side),
        )),
    ))
    .await;
    assert_eq!(app.current_displayed_thread_id(), Some(parent));
    assert_eq!(app.chat_widget.composer_text_with_pending(), "parent draft");
    assert_eq!(app.side_thread_for_parent(parent), None);
    assert!(!app.thread_event_channels.contains_key(&side));
    let mut backends = BackendSessions::new(server);
    Box::pin(navigate_with_key(
        &mut app,
        &mut tui,
        &mut backends,
        &mut events,
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT),
    ))
    .await?;
    assert_eq!(app.current_displayed_thread_id(), Some(older));
    assert!(!app.thread_event_channels.contains_key(&side));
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
