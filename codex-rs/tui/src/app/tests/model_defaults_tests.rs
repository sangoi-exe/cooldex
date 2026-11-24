use super::*;
use crate::collaboration_modes;
use codex_app_server_client::AppServerClient;
use codex_config::LoaderOverrides;
use codex_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE;
use crossterm::event::KeyCode;
use pretty_assertions::assert_eq;

// Exercise real app-event dispatch with navigation queued ahead of the confirmed release.
async fn picker_release_stays_with_origin(
    offscreen_confirmation: bool,
    queued_plan: bool,
) -> Result<()> {
    let queued_text = if queued_plan {
        "/plan draft a small plan"
    } else {
        "queued for the origin"
    };
    let submitted_text = if queued_plan {
        "draft a small plan"
    } else {
        queued_text
    };
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    set_test_initial_prompt(&mut app, String::new());
    app.chat_widget.initial_user_message = None;
    let origin_cwd = app.config.codex_home.join("picker-origin");
    let other_cwd = app.config.codex_home.join("picker-other");
    std::fs::create_dir_all(&origin_cwd)?;
    std::fs::create_dir_all(&other_cwd)?;
    let mut origin_config = app.config.clone();
    origin_config.cwd =
        codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(&origin_cwd)?;
    let mut other_config = app.config.clone();
    other_config.cwd = codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(&other_cwd)?;
    let (mut server, requests, proxy) = session_lifecycle_requests::start_recording_app_server(
        &app.config,
        /*blocked_thread_list*/ None,
        /*failed_thread_name*/ None,
    )
    .await?;
    let (mut other_backend, other_requests, other_proxy) =
        session_lifecycle_requests::start_recording_app_server(
            &app.config,
            /*blocked_thread_list*/ None,
            /*failed_thread_name*/ None,
        )
        .await?;
    let started = server.start_thread(&origin_config).await?;
    let thread_id = started.session.thread_id;
    let other_started = server.start_thread(&other_config).await?;
    let other = other_started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.ensure_thread_channel(other)
        .store
        .lock()
        .await
        .set_session(other_started.session, other_started.turns);
    app.chat_widget.set_collaboration_mask(
        collaboration_modes::plan_mask(app.model_catalog.as_ref()).unwrap(),
    );
    app.chat_widget
        .set_plan_mode_reasoning_effort(Some(ReasoningEffortConfig::High));
    app.sync_active_thread_plan_mode_reasoning_setting(&mut server)
        .await;
    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    while events.try_recv().is_ok() {}

    app.chat_widget
        .set_queue_autosend_suppressed(/*suppressed*/ true);
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyModelSelection {
            model: "gpt-5.6-terra".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
    ))
    .await?;
    assert!(app.pending_model_default_selection.is_some());
    if queued_plan {
        assert!(app.chat_widget.queue_user_message_with_options(
            queued_text.into(),
            crate::bottom_pane::QueuedInputAction::ParseSlash,
            Vec::new()
        ));
    } else {
        app.chat_widget
            .restore_user_message_to_composer(queued_text.into());
        app.chat_widget.handle_key_event(KeyCode::Enter.into());
    }
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec![queued_text]
    );
    Box::pin(app.handle_event(&mut tui, &mut server, AppEvent::SettingsSelectionSettled)).await?;
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec![queued_text]
    );
    assert!(session_lifecycle_requests::recorded_params(&requests, "turn/start").is_empty());
    let settings = next_thread_settings_updated(&mut server, thread_id).await;

    let mut exercised_other_backend = false;
    if !offscreen_confirmation {
        app.app_event_tx.send(AppEvent::SelectAgentThread(other));
        drive_picker_events(
            &mut app,
            &mut events,
            &mut tui,
            &mut server,
            &mut other_backend,
            thread_id,
            &mut exercised_other_backend,
        )
        .await?;
        app.app_event_tx
            .send(AppEvent::SelectAgentThread(thread_id));
        drive_picker_events(
            &mut app,
            &mut events,
            &mut tui,
            &mut server,
            &mut other_backend,
            thread_id,
            &mut exercised_other_backend,
        )
        .await?;
        assert!(app.pending_model_default_selection.is_some());
        assert_eq!(
            app.chat_widget.queued_user_message_texts(),
            vec![queued_text]
        );
        assert!(session_lifecycle_requests::recorded_params(&requests, "turn/start").is_empty());
    }
    app.app_event_tx.send(AppEvent::SelectAgentThread(other));
    if offscreen_confirmation {
        drive_picker_events(
            &mut app,
            &mut events,
            &mut tui,
            &mut server,
            &mut other_backend,
            thread_id,
            &mut exercised_other_backend,
        )
        .await?;
        assert_eq!(app.active_thread_id, Some(other));
        // Use the overview representation here; the displayed-confirmation case uses the channel store.
        let parked = app.thread_event_channels[&thread_id]
            .store
            .lock()
            .await
            .input_state
            .take()
            .expect("parked origin input");
        app.agents_overview.input_states.insert(thread_id, parked);
    }
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    assert!(app.pending_model_default_selection.is_none());
    drive_picker_events(
        &mut app,
        &mut events,
        &mut tui,
        &mut server,
        &mut other_backend,
        thread_id,
        &mut exercised_other_backend,
    )
    .await?;
    assert_eq!(app.active_thread_id, Some(other));
    assert!(session_lifecycle_requests::recorded_params(&requests, "turn/start").is_empty());
    assert!(session_lifecycle_requests::recorded_params(&requests, "turn/steer").is_empty());
    assert!(app.transcript_cells.iter().all(|cell| {
        !lines_to_single_string(&cell.display_lines(/*width*/ 100)).contains(submitted_text)
    }));

    let requests_before_return = requests.lock().expect("request recorder lock").len();
    app.app_event_tx
        .send(AppEvent::SelectAgentThread(thread_id));
    drive_picker_events(
        &mut app,
        &mut events,
        &mut tui,
        &mut server,
        &mut other_backend,
        thread_id,
        &mut exercised_other_backend,
    )
    .await?;
    assert_eq!(app.active_thread_id, Some(thread_id));
    assert!(
        exercised_other_backend,
        "the actual replay release was checked against the other backend"
    );
    assert!(session_lifecycle_requests::recorded_params(&other_requests, "turn/start").is_empty());
    assert!(session_lifecycle_requests::recorded_params(&other_requests, "turn/steer").is_empty());
    let turns = session_lifecycle_requests::recorded_params(&requests, "turn/start");
    assert_eq!(turns.len(), 1);
    if queued_plan {
        let recorded = requests.lock().expect("request recorder lock");
        let replay_requests = &recorded[requests_before_return..];
        let turn_index = replay_requests
            .iter()
            .position(|request| request.method == "turn/start")
            .expect("origin turn request");
        let settings_index = replay_requests
            .iter()
            .position(|request| {
                request.method == "thread/settings/update"
                    && request.params.as_ref().is_some_and(|params| {
                        params["threadId"] == thread_id.to_string()
                            && params["collaborationMode"]["mode"] == "plan"
                    })
            })
            .expect("queued Plan settings update");
        assert!(
            settings_index < turn_index,
            "queued Plan settings must precede its turn"
        );
    }
    assert!(session_lifecycle_requests::recorded_params(&requests, "turn/steer").is_empty());
    let turn: codex_app_server_protocol::TurnStartParams =
        serde_json::from_value(turns[0].clone())?;
    assert_eq!(turn.thread_id, thread_id.to_string());
    assert_eq!(turn.cwd.as_deref(), Some(origin_cwd.as_path()));
    assert_eq!(turn.model.as_deref(), Some("gpt-5.6-terra"));
    assert_eq!(turn.effort, Some(ReasoningEffortConfig::High));
    assert_eq!(
        turn.input,
        vec![UserInput::Text {
            text: submitted_text.into(),
            text_elements: Vec::new()
        }]
    );
    let mode = turn.collaboration_mode.expect("confirmed Plan mode");
    assert_eq!(mode.mode, codex_protocol::config_types::ModeKind::Plan);
    assert_eq!(mode.model(), "gpt-5.6-terra");
    assert_eq!(mode.reasoning_effort(), Some(ReasoningEffortConfig::High));
    assert_eq!(
        app.transcript_cells
            .iter()
            .filter(
                |cell| lines_to_single_string(&cell.display_lines(/*width*/ 100))
                    .contains(submitted_text)
            )
            .count(),
        1
    );
    server.shutdown().await?;
    other_backend.shutdown().await?;
    proxy.await??;
    other_proxy.await??;
    Ok(())
}

async fn drive_picker_events(
    app: &mut App,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    tui: &mut crate::tui::Tui,
    server: &mut AppServerSession,
    other_backend: &mut AppServerSession,
    origin_thread: ThreadId,
    exercised_other_backend: &mut bool,
) -> Result<()> {
    let mut handled = 0;
    while let Ok(event) = events.try_recv() {
        handled += 1;
        assert!(handled < 256, "picker event queue did not settle");
        if let AppEvent::ReleasePickerInput { origin, kind } = &event
            && app.active_thread_id == Some(origin_thread)
            && !*exercised_other_backend
        {
            Box::pin(app.handle_event(
                tui,
                other_backend,
                AppEvent::ReleasePickerInput {
                    origin: origin.clone(),
                    kind: *kind,
                },
            ))
            .await?;
            *exercised_other_backend = true;
        }
        Box::pin(app.handle_event(tui, server, event)).await?;
    }
    Ok(())
}

#[tokio::test]
async fn combined_picker_keeps_restored_queue_until_live_confirmation() -> Result<()> {
    picker_release_stays_with_origin(
        /*offscreen_confirmation*/ false, /*queued_plan*/ false,
    )
    .await
}

#[tokio::test]
async fn offscreen_confirmation_waits_for_origin_replay_to_drain_queue() -> Result<()> {
    picker_release_stays_with_origin(
        /*offscreen_confirmation*/ true, /*queued_plan*/ false,
    )
    .await
}

#[tokio::test]
async fn queued_plan_picker_release_uses_origin_dispatch() -> Result<()> {
    picker_release_stays_with_origin(
        /*offscreen_confirmation*/ false, /*queued_plan*/ true,
    )
    .await
}

#[tokio::test]
async fn confirmed_model_with_another_modal_preserves_initial_as_draft() -> Result<()> {
    let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    while events.try_recv().is_ok() {}
    while ops.try_recv().is_ok() {}
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyModelSelection {
            model: "gpt-5.6-terra".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
    ))
    .await?;
    app.chat_widget.initial_user_message =
        create_initial_user_message(Some("keep initial input".into()), Vec::new(), Vec::new());
    app.chat_widget.open_plan_reasoning_scope_prompt(
        "gpt-5.6-terra".into(),
        Some(ReasoningEffortConfig::High),
    );
    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    assert!(app.chat_widget.initial_user_message.is_none());
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "keep initial input"
    );
    assert!(ops.try_recv().is_err());
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            AppEvent::SettingsSelectionClosed | AppEvent::SettingsSelectionSettled
        ) {
            Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
        }
    }
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "keep initial input"
    );
    assert!(ops.try_recv().is_err());
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn all_modes_picker_saves_one_batch_only_after_live_acceptance() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    app.config.model = Some("gpt-5.5".into());
    app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Low);
    app.config.plan_mode_reasoning_effort = Some(ReasoningEffortConfig::Low);
    let path = app.config.codex_home.join("config.toml");
    let original =
        "model = 'gpt-5.5'\nmodel_reasoning_effort = 'low'\nplan_mode_reasoning_effort = 'low'\n";
    std::fs::write(&path, original)?;
    let (mut server, requests, proxy) = session_lifecycle_requests::start_recording_app_server(
        &app.config,
        /*blocked_thread_list*/ None,
        /*failed_thread_name*/ None,
    )
    .await?;
    let started = server.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.chat_widget.set_collaboration_mask(
        collaboration_modes::plan_mask(app.model_catalog.as_ref()).unwrap(),
    );
    app.sync_active_thread_plan_mode_reasoning_setting(&mut server)
        .await;
    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    while events.try_recv().is_ok() {}
    let mut tui = crate::tui::test_support::make_test_tui()?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyAllModesModelSelection {
            model: "gpt-5.5".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
    ))
    .await?;
    assert!(app.pending_model_default_selection.is_some());
    assert_eq!(std::fs::read_to_string(&path)?, original);
    assert!(session_lifecycle_requests::recorded_params(&requests, "config/batchWrite").is_empty());

    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    assert!(app.pending_model_default_selection.is_none());
    assert_eq!(app.chat_widget.current_model(), "gpt-5.5");
    assert_eq!(
        app.chat_widget.current_collaboration_mode().model(),
        "gpt-5.5"
    );
    assert_eq!(
        app.chat_widget
            .current_collaboration_mode()
            .reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
    assert_eq!(
        app.chat_widget.current_reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
    assert_eq!(
        app.chat_widget.config_ref().plan_mode_reasoning_effort,
        Some(ReasoningEffortConfig::High)
    );
    assert_eq!(
        app.config.plan_mode_reasoning_effort,
        Some(ReasoningEffortConfig::High)
    );
    let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&path)?)?;
    assert_eq!(persisted["model"].as_str(), Some("gpt-5.5"));
    assert_eq!(persisted["model_reasoning_effort"].as_str(), Some("high"));
    assert_eq!(
        persisted["plan_mode_reasoning_effort"].as_str(),
        Some("high")
    );
    assert_eq!(
        session_lifecycle_requests::recorded_params(&requests, "config/batchWrite").len(),
        1
    );
    let saved_high = std::fs::read_to_string(&path)?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyAllModesModelSelection {
            model: "gpt-5.5".into(),
            effort: None,
        },
    ))
    .await?;
    assert!(app.pending_model_default_selection.is_some());
    assert_eq!(std::fs::read_to_string(&path)?, saved_high);
    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    assert_eq!(settings.thread_settings.effort, None);
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    assert!(app.pending_model_default_selection.is_none());
    assert_eq!(app.config.model_reasoning_effort, None);
    assert_eq!(app.config.plan_mode_reasoning_effort, None);
    assert_eq!(
        app.chat_widget.config_ref().plan_mode_reasoning_effort,
        None
    );
    assert_eq!(
        app.chat_widget
            .current_collaboration_mode()
            .reasoning_effort(),
        None
    );
    let cleared: toml::Value = toml::from_str(&std::fs::read_to_string(&path)?)?;
    assert!(cleared.get("model_reasoning_effort").is_none());
    assert!(cleared.get("plan_mode_reasoning_effort").is_none());
    assert_eq!(
        session_lifecycle_requests::recorded_params(&requests, "config/batchWrite").len(),
        2
    );
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn all_modes_picker_refusal_preserves_input_active_settings_and_config() -> Result<()> {
    let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
    app.config.ephemeral = false;
    app.config.model = Some("gpt-5.5".into());
    app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Low);
    app.config.plan_mode_reasoning_effort = Some(ReasoningEffortConfig::Low);
    let path = app.config.codex_home.join("config.toml");
    let original =
        "model = 'gpt-5.5'\nmodel_reasoning_effort = 'low'\nplan_mode_reasoning_effort = 'low'\n";
    std::fs::write(&path, original)?;
    let mut legacy = start_config_write_test_app_server(&app).await?;
    let started = legacy.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    legacy.thread_inject_items(thread_id, vec![serde_json::from_value(serde_json::json!({
        "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "saved history"}]
    }))?]).await?;
    legacy.shutdown().await?;
    let requirements = app.config.codex_home.join("requirements.toml");
    std::fs::write(
        &requirements,
        "[auto_review]\nrequired_on_models = ['gpt-5.5']\n",
    )?;
    let (mut server, requests, proxy) =
        session_lifecycle_requests::start_recording_app_server_with_history(
            &app.config,
            session_lifecycle_requests::HistoryCapabilities::Current,
            /*blocked_thread_list*/ None,
            /*failed_thread_name*/ None,
            crate::app_server_session::ThreadParamsMode::Embedded,
            LoaderOverrides {
                system_requirements_path: Some(requirements.to_path_buf()),
                ..LoaderOverrides::without_managed_config_for_tests()
            },
        )
        .await?;
    let started = server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            thread_id,
            crate::app_server_session::ResumeModelSettings::RestoreFromThread,
        )
        .await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    assert_eq!(app.chat_widget.current_model(), "gpt-5.5");
    app.chat_widget.set_collaboration_mask(
        collaboration_modes::plan_mask(app.model_catalog.as_ref()).unwrap(),
    );
    app.chat_widget
        .set_plan_mode_reasoning_effort(Some(ReasoningEffortConfig::Low));
    let before = app.chat_widget.effective_collaboration_mode();
    let before_plan = app
        .chat_widget
        .config_ref()
        .plan_mode_reasoning_effort
        .clone();
    while events.try_recv().is_ok() {}
    while ops.try_recv().is_ok() {}
    app.chat_widget
        .set_queue_autosend_suppressed(/*suppressed*/ true);
    app.chat_widget
        .restore_user_message_to_composer("keep queued input".into());
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    app.chat_widget.initial_user_message =
        create_initial_user_message(Some("keep initial input".into()), Vec::new(), Vec::new());
    let mut tui = crate::tui::test_support::make_test_tui()?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyAllModesModelSelection {
            model: "gpt-5.5".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
    ))
    .await?;
    assert!(app.pending_model_default_selection.is_none());
    app.handle_event(&mut tui, &mut server, AppEvent::SettingsSelectionClosed)
        .await?;
    let mut messages = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            AppEvent::SettingsSelectionSettled => {
                Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
            }
            AppEvent::InsertHistoryCell(cell) => messages.push(lines_to_single_string(
                &cell.transcript_lines(/*width*/ 200),
            )),
            _ => {}
        }
    }
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Failed to update thread settings"))
    );
    assert!(
        messages
            .iter()
            .all(|message| !message.contains("Model changed"))
    );
    assert_eq!(app.chat_widget.effective_collaboration_mode(), before);
    assert_eq!(
        app.chat_widget.config_ref().plan_mode_reasoning_effort,
        before_plan
    );
    assert_eq!(
        app.config.plan_mode_reasoning_effort,
        Some(ReasoningEffortConfig::Low)
    );
    assert_eq!(
        app.config.model_reasoning_effort,
        Some(ReasoningEffortConfig::Low)
    );
    assert_eq!(std::fs::read_to_string(&path)?, original);
    assert!(session_lifecycle_requests::recorded_params(&requests, "config/batchWrite").is_empty());
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec!["keep queued input"]
    );
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "keep initial input"
    );
    assert!(
        ops.try_recv().is_err(),
        "refused selection must retain the queued input"
    );
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn all_modes_legacy_selection_can_clear_both_saved_efforts() -> Result<()> {
    let (mut app, _events, _ops) = make_test_app_with_channels().await;
    app.config.plan_mode_reasoning_effort = Some(ReasoningEffortConfig::High);
    let path = app.config.codex_home.join("config.toml");
    std::fs::write(
        &path,
        "model = 'gpt-5.5'\nmodel_reasoning_effort = 'high'\nplan_mode_reasoning_effort = 'high'\n",
    )?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.chat_widget.set_collaboration_mask(
        collaboration_modes::plan_mask(app.model_catalog.as_ref()).unwrap(),
    );
    app.chat_widget
        .set_plan_mode_reasoning_effort(Some(ReasoningEffortConfig::High));
    server.thread_settings_update_supported = false;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyAllModesModelSelection {
            model: "gpt-5.5".into(),
            effort: None,
        },
    ))
    .await?;
    assert_eq!(app.config.model_reasoning_effort, None);
    assert_eq!(app.config.plan_mode_reasoning_effort, None);
    assert_eq!(
        app.chat_widget.config_ref().plan_mode_reasoning_effort,
        None
    );
    let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&path)?)?;
    assert_eq!(persisted["model"].as_str(), Some("gpt-5.5"));
    assert!(persisted.get("model_reasoning_effort").is_none());
    assert!(persisted.get("plan_mode_reasoning_effort").is_none());
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn offscreen_plan_picker_projects_ephemeral_ultra_to_both_parked_inputs() -> Result<()> {
    for (configured_plan, selected) in [
        (
            ReasoningEffortConfig::Low,
            Some(ReasoningEffortConfig::High),
        ),
        (ReasoningEffortConfig::Low, None),
        (
            ReasoningEffortConfig::Ultra,
            Some(ReasoningEffortConfig::High),
        ),
    ] {
        let (mut app, mut events, _ops) = make_test_app_with_channels().await;
        app.config.model = Some("gpt-5.5".into());
        app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Low);
        app.config.plan_mode_reasoning_effort = Some(configured_plan.clone());
        let path = app.config.codex_home.join("config.toml");
        std::fs::write(
            &path,
            format!(
                "model = 'gpt-5.5'\nmodel_reasoning_effort = 'low'\nplan_mode_reasoning_effort = '{configured_plan}'\n"
            ),
        )?;
        let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let started = server.start_thread(&app.config).await?;
        let thread_id = started.session.thread_id;
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await?;
        app.chat_widget.set_collaboration_mask(
            collaboration_modes::plan_mask(app.model_catalog.as_ref()).unwrap(),
        );
        app.sync_active_thread_plan_mode_reasoning_setting(&mut server)
            .await;
        let settings = next_thread_settings_updated(&mut server, thread_id).await;
        app.enqueue_thread_notification(
            thread_id,
            ServerNotification::ThreadSettingsUpdated(settings),
        )
        .await?;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        Box::pin(app.handle_event(
            &mut tui,
            &mut server,
            AppEvent::ApplyAdvancedReasoning {
                model: "gpt-5.6-terra".into(),
                effort: ReasoningEffortConfig::Ultra,
            },
        ))
        .await?;
        let settings = next_thread_settings_updated(&mut server, thread_id).await;
        app.enqueue_thread_notification(
            thread_id,
            ServerNotification::ThreadSettingsUpdated(settings),
        )
        .await?;
        assert_eq!(
            app.chat_widget.config_ref().plan_mode_reasoning_effort,
            Some(ReasoningEffortConfig::Ultra)
        );
        while events.try_recv().is_ok() {}

        Box::pin(app.handle_event(
            &mut tui,
            &mut server,
            AppEvent::ApplyModelSelection {
                model: "gpt-5.5".into(),
                effort: selected.clone(),
            },
        ))
        .await?;
        assert!(app.pending_model_default_selection.is_some());
        let input = app
            .chat_widget
            .capture_thread_input_state()
            .expect("origin input");
        app.agents_overview.input_states.insert(thread_id, input);
        app.store_active_thread_receiver().await;
        app.active_thread_id = None;
        let other = ThreadId::new();
        app.ensure_thread_channel(other);
        app.activate_thread_channel(other).await;
        app.chat_widget.handle_thread_session(test_thread_session(
            other,
            test_path_buf("/tmp/other-thread"),
        ));
        let other_mode = app.chat_widget.effective_collaboration_mode();
        let other_plan = app
            .chat_widget
            .config_ref()
            .plan_mode_reasoning_effort
            .clone();
        while events.try_recv().is_ok() {}
        let settings = next_thread_settings_updated(&mut server, thread_id).await;
        assert_eq!(settings.thread_settings.effort, selected);
        app.enqueue_thread_notification(
            thread_id,
            ServerNotification::ThreadSettingsUpdated(settings),
        )
        .await?;
        assert!(app.pending_model_default_selection.is_none());
        assert_eq!(app.chat_widget.effective_collaboration_mode(), other_mode);
        assert_eq!(
            app.chat_widget.config_ref().plan_mode_reasoning_effort,
            other_plan
        );
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .all(|event| !matches!(event, AppEvent::SettingsSelectionSettled))
        );
        let store = app
            .thread_event_channels
            .get(&thread_id)
            .unwrap()
            .store
            .lock()
            .await;
        assert!(store.session.is_some());
        assert!(store.buffer.iter().all(|event| !matches!(
            event,
            ThreadBufferedEvent::Notification(notification)
                if matches!(notification.as_ref(), ServerNotification::ThreadSettingsUpdated(_))
        )));
        let stored = store.input_state.clone();
        drop(store);
        assert_eq!(
            stored.as_ref(),
            app.agents_overview.input_states.get(&thread_id)
        );

        app.store_active_thread_receiver().await;
        app.active_thread_id = None;
        let (receiver, snapshot) = app.activate_thread_for_replay(thread_id).await.unwrap();
        app.active_thread_id = Some(thread_id);
        app.active_thread_rx = Some(receiver);
        app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);
        let expected_plan = if configured_plan == ReasoningEffortConfig::Ultra {
            Some(ReasoningEffortConfig::Ultra)
        } else {
            selected.clone()
        };
        assert_eq!(
            app.chat_widget.config_ref().plan_mode_reasoning_effort,
            expected_plan
        );
        let expected_active =
            if configured_plan != ReasoningEffortConfig::Ultra && selected.is_none() {
                collaboration_modes::plan_mask(app.model_catalog.as_ref())
                    .unwrap()
                    .reasoning_effort
                    .flatten()
            } else {
                selected.clone()
            };
        assert_eq!(app.chat_widget.current_reasoning_effort(), expected_active);
        assert_eq!(
            app.chat_widget
                .current_collaboration_mode()
                .reasoning_effort(),
            selected
        );
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn combined_model_picker_rejection_does_not_publish_or_keep_replaced_choice() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let mut session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    session.model = "protected-model".into();
    session.reasoning_effort = Some(ReasoningEffortConfig::High);
    app.enqueue_primary_thread_session(session, Vec::new())
        .await?;
    let config_path = app.config.codex_home.join("config.toml");
    let original = "model = 'gpt-5.5'\nmodel_reasoning_effort = 'medium'\n";
    std::fs::write(&config_path, original)?;
    let original_model = app.chat_widget.current_model().to_string();
    let original_effort = app.chat_widget.current_reasoning_effort();
    let original_plan_effort = app
        .chat_widget
        .config_ref()
        .plan_mode_reasoning_effort
        .clone();
    let original_config_model = app.config.model.clone();
    let original_config_effort = app.config.model_reasoning_effort.clone();
    let (client, mut commands, _server_events) =
        codex_app_server_client::CloudClient::channel(/*capacity*/ 1);
    let mut server = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        AppServerClient::Cloud(client),
        crate::app_server_session::ThreadParamsMode::Remote,
    );
    let mut tui = crate::tui::test_support::make_test_tui()?;
    while events.try_recv().is_ok() {}

    for (model, effort, advanced, rejected) in [
        ("gpt-5.6-terra", ReasoningEffortConfig::High, false, false),
        (
            "another-protected-model",
            ReasoningEffortConfig::High,
            false,
            true,
        ),
        ("protected-model", ReasoningEffortConfig::High, false, true),
        (
            "protected-ultra-model",
            ReasoningEffortConfig::Ultra,
            true,
            true,
        ),
    ] {
        let event = if advanced {
            AppEvent::ApplyAdvancedReasoning {
                model: model.into(),
                effort: effort.clone(),
            }
        } else {
            AppEvent::ApplyModelSelection {
                model: model.into(),
                effort: Some(effort.clone()),
            }
        };
        let params = {
            let operation = app.handle_event(&mut tui, &mut server, event);
            tokio::pin!(operation);
            let command = tokio::select! {
                result = &mut operation => panic!("settings request ended before reaching server: {result:?}"),
                command = commands.recv() => command.expect("combined settings request"),
            };
            let codex_app_server_client::CloudOperation::Request(request) = command.operation
            else {
                panic!("expected settings request")
            };
            let ClientRequest::ThreadSettingsUpdate { params, .. } = *request else {
                panic!("expected thread/settings/update")
            };
            let response = if rejected {
                Err(JSONRPCErrorError {
                    code: -32600,
                    data: None,
                    message: "protected model requires unavailable automatic approval review"
                        .into(),
                })
            } else {
                Ok(serde_json::json!({}))
            };
            command
                .response
                .send(Ok(response))
                .expect("request still waiting");
            let mut unexpected_requests = 0;
            let result = loop {
                tokio::select! {
                    result = &mut operation => break result,
                    command = commands.recv() => {
                        let command = command.expect("server request channel stays open");
                        unexpected_requests += 1;
                        command.response.send(Ok(Err(JSONRPCErrorError {
                            code: -32600,
                            data: None,
                            message: "unexpected extra request".into(),
                        }))).expect("extra request still waiting");
                    }
                }
            };
            result?;
            assert_eq!(
                unexpected_requests, 0,
                "selection must not send an extra request"
            );
            params
        };
        assert_eq!(params.thread_id, thread_id.to_string());
        assert_eq!(params.model.as_deref(), Some(model));
        assert_eq!(params.effort, Some(effort.clone()));
        let collaboration = params
            .collaboration_mode
            .expect("combined collaboration settings");
        assert_eq!(collaboration.model(), model);
        assert_eq!(collaboration.reasoning_effort(), Some(effort));
        assert_eq!(app.pending_model_default_selection.is_some(), !rejected);
        assert_eq!(app.chat_widget.current_model(), original_model);
        assert_eq!(app.chat_widget.current_reasoning_effort(), original_effort);
        assert_eq!(
            app.chat_widget.config_ref().plan_mode_reasoning_effort,
            original_plan_effort
        );
        assert_eq!(app.config.model, original_config_model);
        assert_eq!(app.config.model_reasoning_effort, original_config_effort);
        assert_eq!(std::fs::read_to_string(&config_path)?, original);
    }

    let mut messages = Vec::new();
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, AppEvent::PersistModelSelection { .. }));
        assert!(!matches!(event, AppEvent::FollowTranscript));
        if let AppEvent::InsertHistoryCell(cell) = event {
            messages.push(lines_to_single_string(
                &cell.transcript_lines(/*width*/ 200),
            ));
        }
    }
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Failed to update thread settings"))
    );
    assert!(
        !messages
            .iter()
            .any(|message| message.contains("Model changed"))
    );
    assert!(
        commands.try_recv().is_err(),
        "rejection must not send a config write"
    );
    Ok(())
}

#[tokio::test]
async fn ultra_picker_confirms_offscreen_without_changing_displayed_thread() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    app.config.model = Some("gpt-5.5".into());
    app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Low);
    app.config.plan_mode_reasoning_effort = Some(ReasoningEffortConfig::High);
    let config_path = app.config.codex_home.join("config.toml");
    let original =
        "model = 'gpt-5.5'\nmodel_reasoning_effort = 'low'\nplan_mode_reasoning_effort = 'high'\n";
    std::fs::write(&config_path, original)?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let plan = collaboration_modes::plan_mask(app.model_catalog.as_ref()).unwrap();
    app.chat_widget.set_collaboration_mask(plan);
    app.sync_active_thread_plan_mode_reasoning_setting(&mut server)
        .await;
    let plan_settings = next_thread_settings_updated(&mut server, thread_id).await;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(plan_settings),
    )
    .await?;
    while events.try_recv().is_ok() {}
    let original_model = app.chat_widget.current_model().to_string();
    let original_effort = app.chat_widget.current_reasoning_effort();
    let original_plan = app
        .chat_widget
        .config_ref()
        .plan_mode_reasoning_effort
        .clone();
    let mut tui = crate::tui::test_support::make_test_tui()?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyAdvancedReasoning {
            model: "gpt-5.6-terra".into(),
            effort: ReasoningEffortConfig::Ultra,
        },
    ))
    .await?;
    assert!(app.pending_model_default_selection.is_some());
    assert_eq!(app.chat_widget.current_model(), original_model);
    assert_eq!(app.chat_widget.current_reasoning_effort(), original_effort);
    assert_eq!(
        app.chat_widget.config_ref().plan_mode_reasoning_effort,
        original_plan
    );
    assert_eq!(app.config.model.as_deref(), Some("gpt-5.5"));
    assert_eq!(
        app.config.model_reasoning_effort,
        Some(ReasoningEffortConfig::Low)
    );
    assert_eq!(std::fs::read_to_string(&config_path)?, original);
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(
            event,
            AppEvent::FollowTranscript | AppEvent::InsertHistoryCell(_)
        ));
    }

    app.store_active_thread_receiver().await;
    app.active_thread_id = None;
    let other_id = ThreadId::new();
    app.ensure_thread_channel(other_id);
    app.activate_thread_channel(other_id).await;
    app.chat_widget.handle_thread_session(test_thread_session(
        other_id,
        test_path_buf("/tmp/other-thread"),
    ));
    let other_model = app.chat_widget.current_model().to_string();
    let other_effort = app.chat_widget.current_reasoning_effort();
    let other_plan = app
        .chat_widget
        .config_ref()
        .plan_mode_reasoning_effort
        .clone();
    while events.try_recv().is_ok() {}
    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    assert_eq!(settings.thread_settings.model, "gpt-5.6-terra");
    assert_eq!(
        settings.thread_settings.effort,
        Some(ReasoningEffortConfig::Ultra)
    );
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    assert!(app.pending_model_default_selection.is_none());
    assert_eq!(app.chat_widget.current_model(), other_model);
    assert_eq!(app.chat_widget.current_reasoning_effort(), other_effort);
    assert_eq!(
        app.chat_widget.config_ref().plan_mode_reasoning_effort,
        other_plan
    );
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(
            event,
            AppEvent::FollowTranscript | AppEvent::InsertHistoryCell(_)
        ));
    }
    let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
    assert_eq!(persisted["model"].as_str(), Some("gpt-5.6-terra"));
    assert_eq!(persisted["model_reasoning_effort"].as_str(), Some("low"));
    assert_eq!(
        persisted["plan_mode_reasoning_effort"].as_str(),
        Some("high")
    );
    assert_eq!(app.config.model.as_deref(), Some("gpt-5.6-terra"));
    assert_eq!(
        app.config.model_reasoning_effort,
        Some(ReasoningEffortConfig::Low)
    );
    assert_eq!(
        app.config.plan_mode_reasoning_effort,
        Some(ReasoningEffortConfig::High)
    );

    app.store_active_thread_receiver().await;
    app.active_thread_id = None;
    let (receiver, snapshot) = app.activate_thread_for_replay(thread_id).await.unwrap();
    app.active_thread_id = Some(thread_id);
    app.active_thread_rx = Some(receiver);
    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);
    assert_eq!(app.chat_widget.current_model(), "gpt-5.6-terra");
    assert_eq!(
        app.chat_widget.current_reasoning_effort(),
        Some(ReasoningEffortConfig::Ultra)
    );
    assert_eq!(
        app.chat_widget
            .current_collaboration_mode()
            .reasoning_effort(),
        Some(ReasoningEffortConfig::Ultra)
    );
    assert_eq!(
        app.chat_widget.config_ref().plan_mode_reasoning_effort,
        Some(ReasoningEffortConfig::Ultra)
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn combined_model_picker_persists_only_after_live_matching_settings() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    app.config.model = Some("gpt-5.5".into());
    app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Medium);
    let config_path = app.config.codex_home.join("config.toml");
    let original = "model = 'gpt-5.5'\nmodel_reasoning_effort = 'medium'\n";
    std::fs::write(&config_path, original)?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let original_model = app.chat_widget.current_model().to_string();
    let original_effort = app.chat_widget.current_reasoning_effort();
    let mut tui = crate::tui::test_support::make_test_tui()?;
    while events.try_recv().is_ok() {}

    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyModelSelection {
            model: "gpt-5.6-terra".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
    ))
    .await?;
    assert_eq!(app.chat_widget.current_model(), original_model);
    assert_eq!(app.chat_widget.current_reasoning_effort(), original_effort);
    assert_eq!(
        app.config.model_reasoning_effort,
        Some(ReasoningEffortConfig::Medium)
    );
    assert_eq!(std::fs::read_to_string(&config_path)?, original);
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, AppEvent::PersistModelSelection { .. }));
        if let AppEvent::InsertHistoryCell(cell) = event {
            assert!(
                !lines_to_single_string(&cell.transcript_lines(/*width*/ 200))
                    .contains("Model changed")
            );
        }
    }

    let other_home = tempfile::tempdir()?;
    let other_config_path = other_home.path().join("config.toml");
    let other_defaults = "model = 'other-backend'\n";
    std::fs::write(&other_config_path, other_defaults)?;
    let other_config = ConfigBuilder::default()
        .codex_home(other_home.path().to_path_buf())
        .loader_overrides(LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await?;
    let other_server = Box::pin(crate::start_embedded_app_server_for_picker(&other_config)).await?;
    // The pending choice retains its server even if the app's current config changes.
    app.config.codex_home = other_config.codex_home;

    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    assert_eq!(settings.thread_settings.model, "gpt-5.6-terra");
    assert_eq!(
        settings.thread_settings.effort,
        Some(ReasoningEffortConfig::High)
    );
    let other = ThreadId::new();
    let mut other_settings = settings.clone();
    other_settings.thread_id = other.to_string();
    app.ensure_thread_channel(other);
    app.enqueue_thread_notification(
        other,
        ServerNotification::ThreadSettingsUpdated(other_settings),
    )
    .await?;
    app.enqueue_thread_notification_inner(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings.clone()),
        /*live*/ false,
    )
    .await?;
    assert!(app.pending_model_default_selection.is_some());
    assert_eq!(std::fs::read_to_string(&config_path)?, original);
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, AppEvent::PersistModelSelection { .. }));
    }

    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings.clone()),
    )
    .await?;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    assert!(app.pending_model_default_selection.is_none());
    assert_eq!(app.chat_widget.current_model(), "gpt-5.6-terra");
    assert_eq!(
        app.chat_widget.current_reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
    let mut messages = Vec::new();
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, AppEvent::PersistModelSelection { .. }));
        if let AppEvent::InsertHistoryCell(cell) = event {
            messages.push(lines_to_single_string(
                &cell.transcript_lines(/*width*/ 200),
            ));
        }
    }
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.contains("Model changed to gpt-5.6-terra"))
            .count(),
        1
    );
    let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
    assert_eq!(persisted["model"].as_str(), Some("gpt-5.6-terra"));
    assert_eq!(persisted["model_reasoning_effort"].as_str(), Some("high"));
    assert_eq!(std::fs::read_to_string(&other_config_path)?, other_defaults);
    other_server.shutdown().await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn combined_model_picker_confirmed_in_plan_mode_keeps_default_baseline() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    app.config.model = Some("gpt-5.5".into());
    app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Medium);
    let config_path = app.config.codex_home.join("config.toml");
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let plan = collaboration_modes::plan_mask(app.model_catalog.as_ref()).unwrap();
    app.chat_widget.set_collaboration_mask(plan);
    app.sync_active_thread_plan_mode_reasoning_setting(&mut server)
        .await;
    let plan_settings = next_thread_settings_updated(&mut server, thread_id).await;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(plan_settings),
    )
    .await?;
    while events.try_recv().is_ok() {}
    let original_model = app.chat_widget.current_model().to_string();
    let original_effort = app.chat_widget.current_reasoning_effort();
    let mut tui = crate::tui::test_support::make_test_tui()?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyModelSelection {
            model: "gpt-5.6-terra".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
    ))
    .await?;
    assert_eq!(app.chat_widget.current_model(), original_model);
    assert_eq!(app.chat_widget.current_reasoning_effort(), original_effort);
    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    assert_eq!(
        settings.thread_settings.collaboration_mode.mode,
        ModeKind::Plan
    );
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    assert_eq!(app.chat_widget.current_model(), "gpt-5.6-terra");
    assert_eq!(
        app.chat_widget.current_reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
    assert_eq!(
        app.chat_widget.current_collaboration_mode().model(),
        "gpt-5.6-terra"
    );
    assert_eq!(
        app.chat_widget
            .current_collaboration_mode()
            .reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
        AppEvent::InsertHistoryCell(cell) if lines_to_single_string(&cell.transcript_lines(/*width*/ 200)).contains("Model changed to gpt-5.6-terra")
    )));

    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyModelSelection {
            model: "gpt-5.5".into(),
            effort: Some(ReasoningEffortConfig::Low),
        },
    ))
    .await?;
    assert!(app.pending_model_default_selection.is_some());
    app.store_active_thread_receiver().await;
    app.active_thread_id = None;
    let other_id = ThreadId::new();
    let other_session = test_thread_session(other_id, test_path_buf("/tmp/other-thread"));
    app.ensure_thread_channel(other_id);
    app.activate_thread_channel(other_id).await;
    app.chat_widget.handle_thread_session(other_session);
    let other_model = app.chat_widget.current_model().to_string();
    let other_effort = app.chat_widget.current_reasoning_effort();
    while events.try_recv().is_ok() {}
    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    assert_eq!(app.chat_widget.current_model(), other_model);
    assert_eq!(app.chat_widget.current_reasoning_effort(), other_effort);
    let primary = app.primary_session_configured.as_ref().unwrap();
    assert_eq!(primary.model, "gpt-5.5");
    assert_eq!(primary.reasoning_effort, Some(ReasoningEffortConfig::Low));
    let store = app
        .thread_event_channels
        .get(&thread_id)
        .unwrap()
        .store
        .lock()
        .await;
    let cached = store.session.as_ref().unwrap();
    assert_eq!(cached.model, "gpt-5.5");
    assert_eq!(cached.reasoning_effort, Some(ReasoningEffortConfig::Low));
    drop(store);
    let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
    assert_eq!(persisted["model"].as_str(), Some("gpt-5.5"));
    assert_eq!(persisted["model_reasoning_effort"].as_str(), Some("low"));
    while let Ok(event) = events.try_recv() {
        match event {
            AppEvent::FollowTranscript => {
                panic!("offscreen selection must not follow another thread")
            }
            AppEvent::InsertHistoryCell(cell) => assert!(
                !lines_to_single_string(&cell.transcript_lines(/*width*/ 200))
                    .contains("Model changed to gpt-5.5")
            ),
            _ => {}
        }
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn combined_model_picker_saves_an_already_effective_choice_without_notification() -> Result<()>
{
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    app.config.model = Some("gpt-5.5".into());
    app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Medium);
    let config_path = app.config.codex_home.join("config.toml");
    std::fs::write(&config_path, "model = 'old-default'\n")?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let model = app.chat_widget.current_model().to_string();
    let effort = app.chat_widget.current_reasoning_effort();
    let mut tui = crate::tui::test_support::make_test_tui()?;
    while events.try_recv().is_ok() {}
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ApplyModelSelection {
            model: model.clone(),
            effort: effort.clone(),
        },
    ))
    .await?;
    assert!(app.pending_model_default_selection.is_none());
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
        AppEvent::InsertHistoryCell(cell) if lines_to_single_string(&cell.transcript_lines(/*width*/ 200)).contains("Model changed")
    )));
    let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
    assert_eq!(persisted["model"].as_str(), Some(model.as_str()));
    assert_eq!(
        persisted
            .get("model_reasoning_effort")
            .and_then(toml::Value::as_str),
        effort.as_ref().map(ReasoningEffortConfig::as_str)
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn combined_model_picker_keeps_local_fallback_without_active_thread_or_settings_api()
-> Result<()> {
    for active in [false, true] {
        let (mut app, mut events, _ops) = make_test_app_with_channels().await;
        let config_path = app.config.codex_home.join("config.toml");
        std::fs::write(&config_path, "model = 'gpt-5.5'\n")?;
        let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        if active {
            let started = server.start_thread(&app.config).await?;
            app.enqueue_primary_thread_session(started.session, started.turns)
                .await?;
            server.thread_settings_update_supported = false;
        }
        while events.try_recv().is_ok() {}
        let mut tui = crate::tui::test_support::make_test_tui()?;
        Box::pin(app.handle_event(
            &mut tui,
            &mut server,
            AppEvent::ApplyModelSelection {
                model: "gpt-5.6-terra".into(),
                effort: Some(ReasoningEffortConfig::High),
            },
        ))
        .await?;
        assert!(app.pending_model_default_selection.is_none());
        assert_eq!(app.chat_widget.current_model(), "gpt-5.6-terra");
        assert_eq!(
            app.chat_widget.current_reasoning_effort(),
            Some(ReasoningEffortConfig::High)
        );
        let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
        assert_eq!(persisted["model"].as_str(), Some("gpt-5.6-terra"));
        assert_eq!(persisted["model_reasoning_effort"].as_str(), Some("high"));
        if active {
            Box::pin(app.handle_event(
                &mut tui,
                &mut server,
                AppEvent::ApplyAdvancedReasoning {
                    model: "gpt-5.6-terra".into(),
                    effort: ReasoningEffortConfig::Ultra,
                },
            ))
            .await?;
            assert!(app.pending_model_default_selection.is_none());
            assert_eq!(
                app.chat_widget.current_reasoning_effort(),
                Some(ReasoningEffortConfig::Ultra)
            );
            assert_eq!(
                app.chat_widget.config_ref().plan_mode_reasoning_effort,
                Some(ReasoningEffortConfig::Ultra)
            );
            let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
            assert_eq!(persisted["model_reasoning_effort"].as_str(), Some("high"));
        }
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn session_model_selection_preserves_defaults_and_updates_active_thread() -> Result<()> {
    for mode in [ModeKind::Default, ModeKind::Plan] {
        let (mut app, mut events, _ops) = make_test_app_with_channels().await;
        app.config.model = Some("gpt-5.5".into());
        app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Medium);
        app.config.plan_mode_reasoning_effort = Some(ReasoningEffortConfig::Low);
        let config_path = app.config.codex_home.join("config.toml");
        let original = "# My defaults\nmodel = 'gpt-5.5'\nmodel_reasoning_effort = 'medium'\nplan_mode_reasoning_effort = 'low'\n";
        std::fs::write(&config_path, original)?;
        let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let started = server.start_thread(&app.config).await?;
        let thread_id = started.session.thread_id;
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await?;
        app.chat_widget
            .set_feature_enabled(Feature::CollaborationModes, /*enabled*/ true);
        if mode == ModeKind::Plan {
            let mask = collaboration_modes::plan_mask(app.model_catalog.as_ref()).unwrap();
            app.chat_widget.set_collaboration_mask(mask);
        }
        let mut tui = crate::tui::test_support::make_test_tui()?;
        for effort in [
            ReasoningEffortConfig::High,
            ReasoningEffortConfig::Ultra,
            ReasoningEffortConfig::Max,
        ] {
            while events.try_recv().is_ok() {}
            let command = match effort {
                ReasoningEffortConfig::High => {
                    "/model gpt-5.6-terra --reasoning high --speed=standard".into()
                }
                ReasoningEffortConfig::Ultra => "/model --reasoning=ultra".into(),
                ReasoningEffortConfig::Max => "/model --reasoning max".into(),
                _ => unreachable!(),
            };
            app.chat_widget.apply_external_edit(command);
            app.chat_widget.handle_key_event(KeyCode::Esc.into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
            let mut messages = Vec::new();
            while let Ok(event) = events.try_recv() {
                if let AppEvent::InsertHistoryCell(cell) = &event {
                    messages.push(lines_to_single_string(&cell.transcript_lines(/*width*/ 80)));
                }
                Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
            }
            let settings = next_thread_settings_updated(&mut server, thread_id).await;
            assert_eq!(
                (
                    settings.thread_settings.model.as_str(),
                    settings.thread_settings.effort.clone(),
                    settings.thread_settings.service_tier.as_deref(),
                ),
                ("gpt-5.6-terra", Some(effort.clone()), Some("default"))
            );
            if mode == ModeKind::Default && effort == ReasoningEffortConfig::High {
                for command in [
                    "/model gpt-5.6-terra fast",
                    "/model gpt-5.6-terra --speeed=fast",
                    "/model gpt-5.6-terra --reasoning=invalid",
                    "/model --speed",
                    "/model --reasoning=",
                    "/model --reasoning --speed=standard",
                    "/model --speed=fast --speed standard",
                ] {
                    app.chat_widget.apply_external_edit(command.into());
                    app.chat_widget.handle_key_event(KeyCode::Esc.into());
                    app.chat_widget.handle_key_event(KeyCode::Enter.into());
                }
                while let Ok(event) = events.try_recv() {
                    assert!(!matches!(
                        event,
                        AppEvent::SelectSessionModel { .. }
                            | AppEvent::AstraSelectedFromModelPicker { .. }
                    ));
                    if let AppEvent::InsertHistoryCell(cell) = &event {
                        messages.push(lines_to_single_string(&cell.transcript_lines(/*width*/ 80)));
                    }
                    Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
                }
                insta::assert_snapshot!("session_only_model_confirmation", messages.join("\n"));
            }
            app.enqueue_thread_notification(
                thread_id,
                ServerNotification::ThreadSettingsUpdated(settings),
            )
            .await?;
            assert_eq!(
                (
                    app.chat_widget.current_model(),
                    app.chat_widget.current_reasoning_effort()
                ),
                ("gpt-5.6-terra", Some(effort))
            );
            assert_eq!(std::fs::read(&config_path)?, original.as_bytes());
        }
        let fresh = server.start_thread(&app.config).await?;
        assert_eq!(
            (fresh.session.model.as_str(), fresh.session.reasoning_effort),
            ("gpt-5.5", Some(ReasoningEffortConfig::Medium))
        );
        assert_eq!(
            app.config.plan_mode_reasoning_effort,
            Some(ReasoningEffortConfig::Low)
        );
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn standard_speed_selection_falls_back_for_older_app_servers() -> Result<()> {
    let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
    app.config.service_tier = Some("flex".into());
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.chat_widget.set_service_tier(Some("flex".into()));
    server.thread_settings_update_supported = false;
    while events.try_recv().is_ok() {}
    while ops.try_recv().is_ok() {}

    app.select_session_model(
        &mut server,
        "gpt-5.6-terra".into(),
        Some(ReasoningEffortConfig::High),
        Some(SERVICE_TIER_DEFAULT_REQUEST_VALUE.into()),
    )
    .await;

    assert_eq!(
        app.chat_widget.current_service_tier(),
        Some(SERVICE_TIER_DEFAULT_REQUEST_VALUE)
    );
    assert_eq!(app.config.service_tier.as_deref(), Some("flex"));
    app.chat_widget.apply_external_edit("continue".into());
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert_matches!(
        next_user_turn_op(&mut ops),
        Op::UserTurn { service_tier, .. }
            if service_tier == Some(Some(SERVICE_TIER_DEFAULT_REQUEST_VALUE.into()))
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cloud_model_selection_requires_server_acceptance() -> Result<()> {
    for event in [
        AppEvent::SelectSessionModel {
            model: "gpt-5.6-terra".into(),
            effort: Some(ReasoningEffortConfig::High),
            service_tier: None,
        },
        AppEvent::ApplyModelSelection {
            model: "gpt-5.6-terra".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
        AppEvent::ApplyAllModesModelSelection {
            model: "gpt-5.6-terra".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
        AppEvent::ApplyAdvancedReasoning {
            model: "gpt-5.6-terra".into(),
            effort: ReasoningEffortConfig::Ultra,
        },
    ] {
        let (mut app, mut events, _ops) = make_test_app_with_channels().await;
        let thread_id = ThreadId::new();
        app.active_thread_id = Some(thread_id);
        let original_model = app.chat_widget.current_model().to_string();
        let original_effort = app.chat_widget.current_reasoning_effort();
        let (client, mut commands, _server_events) =
            codex_app_server_client::CloudClient::channel(/*capacity*/ 1);
        let mut server = AppServerSession::new(
            crate::backend_id::BackendId::new(),
            AppServerClient::Cloud(client),
            crate::app_server_session::ThreadParamsMode::Cloud,
        );
        let mut tui = crate::tui::test_support::make_test_tui()?;
        while events.try_recv().is_ok() {}

        let (result, operation) =
            tokio::join!(app.handle_event(&mut tui, &mut server, event), async {
                let command = commands.recv().await.expect("cloud settings update");
                let codex_app_server_client::CloudOperation::Request(request) = command.operation
                else {
                    panic!("expected cloud request")
                };
                let ClientRequest::ThreadSettingsUpdate { params, .. } = *request else {
                    panic!("expected thread/settings/update request")
                };
                command
                    .response
                    .send(Ok(Err(JSONRPCErrorError {
                        code: -32601,
                        data: None,
                        message: "method not found".to_string(),
                    })))
                    .expect("model selection should still await its response");
                params
            });

        result?;
        assert_eq!(operation.thread_id, thread_id.to_string());
        assert_eq!(
            (
                app.chat_widget.current_model(),
                app.chat_widget.current_reasoning_effort(),
            ),
            (original_model.as_str(), original_effort)
        );
        let messages = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                AppEvent::InsertHistoryCell(cell) => {
                    Some(lines_to_single_string(&cell.transcript_lines(/*width*/ 80)))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        insta::allow_duplicates! {
            insta::assert_snapshot!(
                messages.join("\n"),
                @"■ This cloud conversation does not support changing its model from the TUI."
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn model_default_saves_report_server_outcomes_and_target_server_profile() -> Result<()> {
    for outcome in ["saved", "overridden", "rejected"] {
        let (mut app, mut events, _ops) = make_test_app_with_channels().await;
        app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Medium);
        let local_config_path = app.config.codex_home.join("config.toml");
        let local_config_before = std::fs::read(&local_config_path).ok();
        let server_home = tempfile::tempdir()?;
        let base_path = server_home.path().join("config.toml");
        let profile_path = server_home.path().join("work.config.toml");
        std::fs::write(&base_path, "# Base configuration stays unchanged.\n")?;
        std::fs::write(&profile_path, "")?;
        let mut loader_overrides = LoaderOverrides::without_managed_config_for_tests();
        loader_overrides.user_config_path =
            Some(AbsolutePathBuf::from_absolute_path(&profile_path)?);
        loader_overrides.user_config_profile = Some("work".parse()?);
        let overrides = if outcome == "overridden" {
            vec![
                ("model".into(), toml::Value::String("gpt-5.6-terra".into())),
                (
                    "model_reasoning_effort".into(),
                    toml::Value::String("low".into()),
                ),
                (
                    "plan_mode_reasoning_effort".into(),
                    toml::Value::String("low".into()),
                ),
                ("service_tier".into(), toml::Value::String("flex".into())),
            ]
        } else {
            Vec::new()
        };
        let config = ConfigBuilder::default()
            .codex_home(server_home.path().to_path_buf())
            .cli_overrides(overrides.clone())
            .loader_overrides(loader_overrides.clone())
            .harness_overrides(ConfigOverrides {
                cwd: Some(server_home.path().to_path_buf()),
                ..Default::default()
            })
            .build()
            .await?;
        let client = crate::start_embedded_app_server(
            codex_arg0::Arg0DispatchPaths::default(),
            config,
            overrides,
            loader_overrides,
            /*strict_config*/ false,
            codex_config::CloudConfigBundleLoader::default(),
            codex_feedback::CodexFeedback::new(),
            /*log_db*/ None,
            /*state_db*/ None,
            Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
            Default::default(),
        )
        .await?;
        let mut server = AppServerSession::new(
            crate::backend_id::BackendId::new(),
            AppServerClient::InProcess(client),
            crate::app_server_session::ThreadParamsMode::Remote,
        );
        if outcome == "rejected" {
            std::fs::write(&profile_path, "[broken")?;
        }
        while events.try_recv().is_ok() {}
        let mut tui = crate::tui::test_support::make_test_tui()?;
        for event in [
            AppEvent::PersistModelSelection {
                model: "gpt-5.5".into(),
                effort: Some(ReasoningEffortConfig::High),
            },
            AppEvent::PersistPlanModeReasoningEffort(Some(ReasoningEffortConfig::High)),
            AppEvent::PersistServiceTierSelection {
                service_tier: Some(ServiceTier::Fast.request_value().into()),
            },
            AppEvent::ApplyAdvancedReasoning {
                model: "gpt-5.5".into(),
                effort: ReasoningEffortConfig::Ultra,
            },
        ] {
            Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
        }
        let mut service_tier_error = None;
        let messages = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                AppEvent::InsertHistoryCell(cell) => {
                    if outcome == "rejected" {
                        let text = lines_to_single_string(&cell.transcript_lines(/*width*/ 200));
                        if text.contains("Failed to save default service tier") {
                            service_tier_error = Some(
                                text.replace(&profile_path.display().to_string(), "<config-path>"),
                            );
                        }
                    }
                    Some(lines_to_single_string(&cell.transcript_lines(/*width*/ 80)))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            messages.matches("higher-priority").count(),
            if outcome == "overridden" { 4 } else { 0 }
        );
        assert_eq!(
            messages.matches("Failed to save").count(),
            if outcome == "rejected" { 4 } else { 0 }
        );
        if outcome == "overridden" {
            insta::assert_snapshot!("overridden_model_defaults", messages);
        }
        let persisted = std::fs::read_to_string(&profile_path)?;
        if outcome == "rejected" {
            insta::assert_snapshot!(
                "service_tier_default_save_error",
                service_tier_error.expect("expected a service-tier save error")
            );
            assert_eq!(persisted, "[broken");
            assert!(!messages.contains("Model changed"));
            assert!(!messages.contains("Service tier set"));
        } else {
            assert_eq!(
                toml::from_str::<toml::Value>(&persisted)?,
                toml::Value::Table(toml::toml! {
                    model = "gpt-5.5"
                    model_reasoning_effort = "medium"
                    plan_mode_reasoning_effort = "high"
                    service_tier = "fast"
                })
            );
        }
        assert_eq!(std::fs::read(&local_config_path).ok(), local_config_before);
        assert_eq!(
            std::fs::read_to_string(&base_path)?,
            "# Base configuration stays unchanged.\n"
        );
        server.shutdown().await?;
    }
    Ok(())
}
