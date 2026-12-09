//! Find and transcript selection retain control keys ahead of configurable chord prefixes.

use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn inline_popup_navigation_precedes_editor_chord_at_app_dispatch() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let config = toml::from_str(r#"editor.move_line_start = ["ctrl-up h", "alt-v h"]"#)?;
    app.keymap = RuntimeKeymap::from_config(&config).expect("valid editor chords");
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Paste("/".to_string()))
        .await?;
    assert!(!app.chat_widget.no_modal_or_popup_active());

    let selected_row = |app: &App| {
        let rendered = crate::chatwidget::tests::render_bottom_popup(&app.chat_widget, 80);
        rendered
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("› /") && *line != "› /")
            .expect("selected slash command row")
            .to_string()
    };
    let ctrl_up = KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL);
    let before = selected_row(&app);
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(ctrl_up))
        .await?;
    assert_ne!(selected_row(&app), before);
    assert!(!app.key_chord_matcher.is_pending());

    let alt_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT);
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(alt_v))
        .await?;
    assert!(app.key_chord_matcher.is_pending());
    let before = selected_row(&app);
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(ctrl_up))
        .await?;
    assert_ne!(selected_row(&app), before);
    assert!(!app.key_chord_matcher.is_pending());

    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(alt_v))
        .await?;
    assert!(app.key_chord_matcher.is_pending());
    let before = selected_row(&app);
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        let mut escape = KeyEvent::from(KeyCode::Esc);
        escape.kind = kind;
        app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(escape))
            .await?;
        assert!(app.key_chord_matcher.is_pending());
        assert_eq!(selected_row(&app), before);
    }
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into()))
        .await?;
    assert!(!app.key_chord_matcher.is_pending());
    assert_eq!(selected_row(&app), before);
    assert!(!app.chat_widget.no_modal_or_popup_active());
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into()))
        .await?;
    assert!(app.chat_widget.no_modal_or_popup_active());
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Paste("m".to_string()))
        .await?;
    assert!(
        app.chat_widget
            .inline_popup_owns_physical_key_event(ctrl_up)
    );
    app.chat_widget
        .show_selection_view(crate::bottom_pane::SelectionViewParams::picker());
    assert!(app.chat_widget.has_active_view());
    assert!(
        !app.chat_widget
            .inline_popup_owns_physical_key_event(ctrl_up)
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn replay_only_editor_chord_takes_precedence_over_retained_popup() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let id = ThreadId::new();
    app.active_thread_id = Some(id);
    app.primary_thread_id = Some(id);
    app.app_server_target = AppServerTarget::Remote {
        endpoint: crate::resolve_remote_addr("ws://127.0.0.1:1")?,
    };
    app.chat_widget
        .handle_thread_session(crate::app::tests::test_thread_session(
            id,
            app.config.cwd.to_path_buf(),
        ));
    app.ensure_thread_channel(id).mark_replay_only();
    app.chat_widget.pause_unavailable_thread();
    assert!(!app.reconnect.offline);
    assert!(app.thread_unavailable(id));

    let config = toml::from_str(r#"editor.move_line_start = "ctrl-up h""#)?;
    app.keymap = RuntimeKeymap::from_config(&config).expect("valid editor chord");
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Paste("/model".to_string()))
        .await?;
    assert!(!app.chat_widget.no_modal_or_popup_active());
    assert_eq!(app.chat_widget.composer_text_with_pending(), "/model");

    let ctrl_up = KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL);
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(ctrl_up))
        .await?;
    assert!(app.key_chord_matcher.is_pending());
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyCode::Char('h').into()),
    )
    .await?;
    assert!(!app.key_chord_matcher.is_pending());
    assert_eq!(app.chat_widget.composer_text_with_pending(), "/model");
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Paste("x".to_string()))
        .await?;
    assert_eq!(app.chat_widget.composer_text_with_pending(), "x/model");
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn popup_editor_bindings_own_image_paste_key_and_chord() -> Result<()> {
    for binding in ["alt-v", "alt-v h"] {
        let mut app = crate::app::test_support::make_test_app().await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let config = toml::from_str(&format!("editor.move_line_start = '{binding}'"))?;
        app.keymap = RuntimeKeymap::from_config(&config).expect("valid editor binding");
        app.chat_widget.apply_keymap_update(config, &app.keymap);
        app.chat_widget.handle_paste("/mod".to_string());
        assert!(!app.chat_widget.no_modal_or_popup_active());

        let alt_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT);
        let routed = app.route_key_chord_event(&mut tui, alt_v);
        let key = if binding.contains(' ') {
            assert_eq!(routed, None);
            assert!(app.key_chord_matcher.is_pending());
            app.route_key_chord_event(&mut tui, KeyCode::Char('h').into())
                .expect("completed editor chord")
        } else {
            routed.expect("single editor binding")
        };
        assert!(matches!(
            app.chat_widget
                .handle_key_event_with_activation_key(key, /*activation_key*/ None),
            crate::chatwidget::KeyEventAction::None
        ));
        app.chat_widget.handle_paste("x".to_string());
        assert_eq!(app.chat_widget.composer_text_with_pending(), "x/mod");
    }
    Ok(())
}

#[tokio::test]
async fn private_child_inactive_dashboard_key_does_not_hide_or_block_image_paste() -> Result<()> {
    for binding in ["alt-v", "alt-v h"] {
        let mut app = crate::app::test_support::make_test_app().await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        app.app_server_target = AppServerTarget::InstanceChild;
        app.chat_widget.set_command_center_enabled(false);
        let config = toml::from_str(&format!("global.open_agents = '{binding}'"))?;
        app.keymap = RuntimeKeymap::from_config(&config).expect("valid dashboard binding");
        app.chat_widget.apply_keymap_update(config, &app.keymap);

        app.expire_pending_key_chord(&tui);
        assert_eq!(
            app.chat_widget
                .image_paste_hint_for_host(Some(crate::tui::VscodeDetection::VsCode)),
            Some(crate::key_hint::alt(KeyCode::Char('v')).into())
        );
        let alt_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT);
        let routed = app
            .route_key_chord_event(&mut tui, alt_v)
            .expect("inactive dashboard does not consume paste");
        assert!(matches!(
            app.chat_widget
                .handle_key_event_with_activation_key(routed, /*activation_key*/ None),
            crate::chatwidget::KeyEventAction::PasteImage { .. }
        ));

        app.app_server_target = AppServerTarget::Embedded;
        app.chat_widget.set_command_center_enabled(true);
        app.expire_pending_key_chord(&tui);
        assert_eq!(
            app.chat_widget
                .image_paste_hint_for_host(Some(crate::tui::VscodeDetection::VsCode)),
            None
        );
        let routed = app.route_key_chord_event(&mut tui, alt_v);
        if binding.contains(' ') {
            assert_eq!(routed, None);
            assert!(app.key_chord_matcher.is_pending());
        } else {
            assert!(matches!(
                app.chat_widget.handle_key_event_with_activation_key(
                    routed.expect("active dashboard single key"),
                    /*activation_key*/ None
                ),
                crate::chatwidget::KeyEventAction::None
            ));
        }
    }
    Ok(())
}

#[tokio::test]
async fn selection_copy_cancels_a_pending_find_editor_chord() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.set_owned_screen(/*owned*/ true)?;
    app.keymap = RuntimeKeymap::from_config(&serde_json::from_value(serde_json::json!({
        "editor": {"move_line_start": ["ctrl-p h", "ctrl-x h"], "move_up": []}
    }))?)
    .expect("valid editor keymap");
    app.transcript_cells = vec![Arc::new(history_cell::PlainHistoryCell::new(vec![
        "needle text".into(),
    ]))];
    app.transcript_view.begin_search();
    app.transcript_view.paste_search("needle");
    for key in [
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
        KeyCode::Enter.into(),
        KeyCode::Esc.into(),
    ] {
        assert_eq!(app.route_key_chord_event(&mut tui, key), Some(key));
        assert!(!app.key_chord_matcher.is_pending());
    }
    app.render_owned_transcript(&mut tui, Size::new(/*width*/ 80, /*height*/ 24))?;
    assert_eq!(
        app.route_key_chord_event(
            &mut tui,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)
        ),
        None
    );
    assert!(app.key_chord_matcher.is_pending());
    app.transcript_view.handle_key(
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
        &app.transcript_cells,
    );
    for _ in "needle text".chars() {
        app.transcript_view
            .handle_key(KeyCode::Right.into(), &app.transcript_cells);
    }
    let copy = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(app.route_key_chord_event(&mut tui, copy), Some(copy));
    assert!(!app.key_chord_matcher.is_pending());
    assert_eq!(
        app.transcript_view
            .selected_text(&app.transcript_cells)
            .as_deref(),
        Some("needle text")
    );
    tui.set_owned_screen(/*owned*/ false)?;
    Ok(())
}

#[tokio::test]
async fn keypress_inspector_distinguishes_ctrl_alt_c_from_ctrl_c() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    for (modifier, expected, cancel) in [
        (KeyModifiers::ALT, "ctrl-alt-c", 'c'),
        (KeyModifiers::SHIFT, "ctrl-shift-c", 'C'),
    ] {
        app.chat_widget.open_keymap_debug(&app.keymap);
        let inspect = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL | modifier);
        let inspect = app
            .route_key_chord_event(&mut tui, inspect)
            .expect("physical inspector key");
        app.chat_widget.handle_key_event(inspect);
        let screen =
            crate::chatwidget::tests::render_bottom_popup(&app.chat_widget, /*width*/ 80);
        assert!(
            screen.contains(&format!("Config key: {expected}")),
            "{screen}"
        );
        app.chat_widget
            .handle_key_event(KeyEvent::new(KeyCode::Char(cancel), KeyModifiers::CONTROL));
        assert!(!app.chat_widget.has_active_view());
    }
    Ok(())
}
