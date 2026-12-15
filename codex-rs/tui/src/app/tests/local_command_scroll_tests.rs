//! Local command feedback, settings persistence, and independent pickers.

use super::*;
use codex_app_server_protocol::RateLimitResetCreditsSummary;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use pretty_assertions::assert_eq;

fn submit_local_command(app: &mut App, command: &str) {
    app.chat_widget.apply_external_edit(command.to_owned());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    // Closing the slash popup can require one Enter before submitting. Stop as
    // soon as the command is consumed so a newly opened picker stays untouched.
    for _ in 0..2 {
        app.chat_widget
            .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        if app.chat_widget.composer_text_with_pending().is_empty() {
            break;
        }
    }
    assert_eq!(app.chat_widget.composer_text_with_pending(), "");
}

#[tokio::test]
async fn settings_pickers_open_and_close_from_the_composer() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = start_config_write_test_app_server(&app).await?;
    app.chat_widget.handle_thread_session(test_thread_session(
        ThreadId::new(),
        app.config.cwd.to_path_buf(),
    ));
    app.sync_tui_theme_selection("base16-ocean-dark".to_string());

    for (command, close) in [
        ("/model", KeyCode::Esc),
        ("/theme", KeyCode::Enter),
        ("/keymap", KeyCode::Esc),
        ("/memories", KeyCode::Esc),
        ("/title", KeyCode::Esc),
        ("/statusline", KeyCode::Esc),
    ] {
        while events.try_recv().is_ok() {}
        submit_local_command(&mut app, command);
        while let Ok(event) = events.try_recv() {
            app.handle_event(&mut tui, &mut server, event).await?;
        }
        assert!(app.chat_widget.has_active_view(), "{command}");

        app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(close.into()))
            .await?;
        let mut selected_theme = None;
        while let Ok(event) = events.try_recv() {
            if let AppEvent::SyntaxThemeSelected { name } = &event {
                selected_theme = Some(name.clone());
            }
            app.handle_event(&mut tui, &mut server, event).await?;
        }
        if command == "/theme" {
            assert_eq!(selected_theme, Some("base16-ocean-dark".to_string()));
        }
        assert!(!app.chat_widget.has_active_view(), "{command}");
    }

    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn settings_picker_save_failures_reveal_their_errors() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = start_config_write_test_app_server(&app).await?;
    app.sync_tui_theme_selection("base16-ocean-dark".to_string());
    // Break writes only after startup, as can happen when the config is edited externally.
    std::fs::write(app.local_settings.user_config_path.as_path(), "[broken")?;

    for event in [
        AppEvent::SyntaxThemeSelected {
            name: "base16-ocean-dark".into(),
        },
        AppEvent::StatusLineSetup {
            items: vec![],
            use_theme_colors: false,
        },
        AppEvent::TerminalTitleSetup { items: vec![] },
        AppEvent::PersistModelSelection {
            model: "gpt-5.5".into(),
            effort: Some(ReasoningEffortConfig::High),
        },
        AppEvent::ApplyAdvancedReasoning {
            model: "gpt-5.5".into(),
            effort: ReasoningEffortConfig::Ultra,
        },
        AppEvent::SaveQuickDial {
            slot: 1,
            dial: None,
        },
        AppEvent::UpdateMemorySettings {
            use_memories: true,
            generate_memories: true,
        },
        AppEvent::EnableFeatureForNewThreads(Feature::MemoryTool),
        AppEvent::KeymapCaptured {
            context: "global".into(),
            action: "find_transcript".into(),
            key: "f12".into(),
            intent: crate::app_event::KeymapEditIntent::ReplaceAll,
        },
        AppEvent::KeymapCleared {
            context: "global".into(),
            action: "find_transcript".into(),
        },
    ] {
        while events.try_recv().is_ok() {}
        let selection = format!("{event:?}");
        let previous_cells = app.transcript_cells.len();
        let is_theme = matches!(event, AppEvent::SyntaxThemeSelected { .. });
        if is_theme {
            submit_local_command(&mut app, "/theme");
            app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Enter.into()))
                .await?;
        } else {
            app.handle_event(&mut tui, &mut server, event).await?;
        }
        while let Ok(event) = events.try_recv() {
            app.handle_event(&mut tui, &mut server, event).await?;
        }
        let error = app.transcript_cells[previous_cells..]
            .last()
            .expect("save error");
        assert!(
            lines_to_single_string(&error.display_lines(/*width*/ 80)).contains("Failed to"),
            "{selection}"
        );
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn settings_confirmations_reveal_their_history_output() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = start_config_write_test_app_server(&app).await?;
    // A stale thread id makes the active-thread update fail independently of config writes.
    let thread_id = ThreadId::new();
    app.active_thread_id = Some(thread_id);
    app.chat_widget
        .handle_thread_session(test_thread_session(thread_id, app.config.cwd.to_path_buf()));
    for (event, output) in [
        (
            AppEvent::SelectSessionModel {
                model: "gpt-5.5".into(),
                effort: Some(ReasoningEffortConfig::High),
                service_tier: None,
            },
            "Failed to update thread settings",
        ),
        (
            AppEvent::UpdateLunaReserveReasoning {
                thread_id,
                effort: Some(ReasoningEffortConfig::High),
            },
            "Failed to update thread settings",
        ),
        (AppEvent::ResetMemories, "Reset local memories."),
        (
            AppEvent::KeymapCaptured {
                context: "global".into(),
                action: "find_transcript".into(),
                key: "f12".into(),
                intent: crate::app_event::KeymapEditIntent::ReplaceAll,
            },
            "global.find_transcript",
        ),
        (
            AppEvent::KeymapCleared {
                context: "global".into(),
                action: "find_transcript".into(),
            },
            "Removed custom shortcut",
        ),
    ] {
        while events.try_recv().is_ok() {}
        if matches!(event, AppEvent::UpdateLunaReserveReasoning { .. }) {
            app.chat_widget
                .set_model(crate::model_catalog::LUNA_RESERVE_MODEL);
        }
        let previous_cells = app.transcript_cells.len();
        app.handle_event(&mut tui, &mut server, event).await?;
        while let Ok(event) = events.try_recv() {
            app.handle_event(&mut tui, &mut server, event).await?;
        }
        let messages = app.transcript_cells[previous_cells..]
            .iter()
            .map(|cell| lines_to_single_string(&cell.display_lines(/*width*/ 80)))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(messages.contains(output), "expected {output:?}: {messages}");
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn keymap_daemon_validates_before_saving_or_applying_bindings() -> Result<()> {
    use super::session_lifecycle_requests::HistoryCapabilities;
    use super::session_lifecycle_requests::recorded_params;
    use super::session_lifecycle_requests::start_recording_app_server_with_history;

    for capabilities in [
        HistoryCapabilities::Current,
        HistoryCapabilities::SuperBindingsUnsupported,
    ] {
        let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let path = app.local_settings.user_config_path.clone();
        std::fs::write(&path, "# retained config\n")?;
        let original_keymap = app.local_settings.tui.keymap.clone();
        let (mut server, requests, proxy) = start_recording_app_server_with_history(
            &app.config,
            capabilities,
            /*blocked_thread_list*/ None,
            /*failed_thread_name*/ None,
            crate::app_server_session::ThreadParamsMode::Embedded,
            LoaderOverrides::without_managed_config_for_tests(),
        )
        .await?;
        app.app_server_target = AppServerTarget::LocalDaemon {
            endpoint: crate::resolve_remote_addr("ws://127.0.0.1:4500")?,
            allow_embedded_fallback: false,
        };
        app.handle_event(
            &mut tui,
            &mut server,
            AppEvent::KeymapCaptured {
                context: "editor".into(),
                action: "move_line_start".into(),
                key: "f12".into(),
                intent: crate::app_event::KeymapEditIntent::AddAlternate,
            },
        )
        .await?;
        while let Ok(event) = events.try_recv() {
            app.handle_event(&mut tui, &mut server, event).await?;
        }
        assert_eq!(
            recorded_params(&requests, "config/value/write"),
            vec![serde_json::json!({
                "keyPath": "tui.keymap.editor.move_line_start",
                "value": ["home", "ctrl-a", "super-left", "f12"],
                "mergeStrategy": "replace",
                "filePath": path.display().to_string(),
                "expectedVersion": null,
            })],
        );
        if capabilities == HistoryCapabilities::Current {
            let saved: codex_config::config_toml::ConfigToml =
                toml::from_str(&std::fs::read_to_string(&path)?)?;
            assert_eq!(saved.tui.unwrap().keymap, app.local_settings.tui.keymap);
            assert_eq!(
                crate::keymap_setup::active_binding_specs(&app.keymap, "editor", "move_line_start")
                    .expect("editor bindings"),
                vec!["home", "ctrl-a", "super-left", "f12"],
            );
        } else {
            assert_eq!(std::fs::read_to_string(&path)?, "# retained config\n");
            assert_eq!(app.local_settings.tui.keymap, original_keymap);
            assert_eq!(
                crate::keymap_setup::active_binding_specs(&app.keymap, "editor", "move_line_start")
                    .expect("editor bindings"),
                vec!["home", "ctrl-a", "super-left"],
            );
            let error = app.transcript_cells.last().expect("save error");
            insta::assert_snapshot!(
                "keymap_daemon_rejected_binding",
                lines_to_single_string(&error.display_lines(/*width*/ 80)),
            );
        }
        server.start_thread(&app.config).await?;
        server.shutdown().await?;
        proxy.await??;
    }
    Ok(())
}

#[tokio::test]
async fn local_command_and_inline_error_reveal_their_history_output() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = start_config_write_test_app_server(&app).await?;

    for (command, output) in [
        (
            "/model",
            "Model selection is disabled until startup completes.",
        ),
        ("/status", "/status"),
        ("/keymap invalid", "Usage: /keymap [debug]"),
    ] {
        while events.try_recv().is_ok() {}
        submit_local_command(&mut app, command);
        let mut inserted = false;
        while let Ok(event) = events.try_recv() {
            if matches!(event, AppEvent::InsertHistoryCell(_)) {
                inserted = true;
            }
            app.handle_event(&mut tui, &mut server, event).await?;
        }
        assert!(inserted, "{command} should emit local history output");
        let cell = app.transcript_cells.last().expect("local command output");
        assert!(lines_to_single_string(&cell.display_lines(/*width*/ 80)).contains(output));
    }

    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn copy_shortcut_reveals_its_feedback_without_changing_the_draft() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = start_config_write_test_app_server(&app).await?;
    app.chat_widget
        .apply_external_edit("draft preserved".to_string());
    while events.try_recv().is_ok() {}

    // No response avoids the host clipboard while exercising the real shortcut route.
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)),
    )
    .await?;
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::InsertHistoryCell(_))),
        "copy requires the complete chord"
    );
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyCode::Char('o').into()),
    )
    .await?;
    while let Ok(event) = events.try_recv() {
        app.handle_event(&mut tui, &mut server, event).await?;
    }

    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "draft preserved"
    );
    let feedback = app.transcript_cells.last().expect("copy feedback");
    assert!(
        lines_to_single_string(&feedback.display_lines(/*width*/ 80))
            .contains("No agent response to copy")
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn dynamic_service_tier_command_requests_fast_mode() {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    set_fast_mode_test_catalog(&mut app.chat_widget);
    app.chat_widget.set_model("gpt-5.4");
    app.chat_widget
        .set_feature_enabled(Feature::FastMode, /*enabled*/ true);
    while events.try_recv().is_ok() {}

    submit_local_command(&mut app, "/fast");

    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
            event,
            AppEvent::PersistServiceTierSelection { service_tier: Some(tier) }
                if tier == ServiceTier::Fast.request_value()
        ))
    );
}

#[tokio::test]
async fn usage_picker_opens_analytics() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    set_chatgpt_auth(&mut app.chat_widget);
    let startup_request = app.chat_widget.start_rate_limit_reset_startup_check();
    assert!(app.chat_widget.finish_rate_limit_reset_hint_refresh(
        startup_request,
        Vec::new(),
        Ok(RateLimitResetCreditsSummary {
            available_count: 1,
            credits: None,
        }),
    ));
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = start_config_write_test_app_server(&app).await?;
    while events.try_recv().is_ok() {}

    submit_local_command(&mut app, "/usage");
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("View analytics"));
    while events.try_recv().is_ok() {}

    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let open = events.try_recv().expect("usage picker action");
    assert_matches!(&open, AppEvent::OpenAnalytics { view: None });
    app.handle_event(&mut tui, &mut server, open).await?;
    assert!(matches!(app.overlay.as_ref(), Some(Overlay::Analytics(_))));
    server.shutdown().await?;
    Ok(())
}
