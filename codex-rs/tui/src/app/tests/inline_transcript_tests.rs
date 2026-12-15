//! Scrollback composer, temporary transcript pager, and prompt browsing.

use super::*;
use crate::app::test_support::attach_thread;
use crate::app::test_support::buffer_text;
use crate::app::test_support::user_cell;
use crate::history_cell::HistoryRenderMode;
use crate::pager_overlay::TranscriptHistoryState;
use codex_app_server_protocol::ModelProviderError;
use pretty_assertions::assert_eq;
use ratatui::buffer::Buffer;

#[tokio::test]
async fn inline_select_mode_routes_find_and_returns_to_the_preserved_draft() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    attach_thread(&mut app, ThreadId::new());
    app.transcript_cells = vec![user_cell("needle in history")];
    app.chat_widget
        .apply_external_edit("preserved inline draft".to_string());
    app.keymap = RuntimeKeymap::from_config(&serde_json::from_value(serde_json::json!({
        "global": {"find_transcript": "f4"},
        "pager": {"scroll_down": "f4"}
    }))?)
    .expect("pager motion takes precedence in select mode");
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);

    for key in [
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        KeyCode::Char('[').into(),
    ] {
        app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(key))
            .await?;
    }
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyCode::F(4).into()),
    )
    .await?;
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Transcript(overlay))
            if overlay.is_select_mode() && !overlay.is_search_editing()
    ));
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyCode::F(3).into()),
    )
    .await?;
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Transcript(overlay)) if overlay.is_search_editing()
    ));

    for key in [KeyCode::Esc, KeyCode::Char('q')] {
        app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(key.into()))
            .await?;
    }
    assert!(app.overlay.is_none());
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "preserved inline draft"
    );

    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn inline_transcript_search_draws_and_escape_precedes_backtrack() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    attach_thread(&mut app, ThreadId::new());
    app.transcript_cells = vec![user_cell("needle in history")];
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);
    for event in [
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
        TuiEvent::Paste("needle".to_string()),
        TuiEvent::Draw,
    ] {
        app.handle_backtrack_overlay_event(&mut tui, &mut app_server, event)
            .await?;
    }
    let rendered = buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
        &tui.terminal,
    ));
    assert!(
        rendered.contains("enter accept"),
        "search advances on the inline overlay draw path"
    );
    app.handle_backtrack_overlay_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyCode::Enter.into()),
    )
    .await?;
    assert!(
        matches!(&app.overlay, Some(Overlay::Transcript(overlay)) if overlay.has_active_interaction() && !overlay.is_search_editing())
    );
    assert!(!app.backtrack.overlay_preview_active);
    app.handle_backtrack_overlay_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
    )
    .await?;
    assert!(!app.backtrack.overlay_preview_active);
    app.handle_backtrack_overlay_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
    )
    .await?;
    assert!(app.backtrack.overlay_preview_active);
    app.close_transcript_overlay(&mut tui);
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn find_owns_editor_chords_without_changing_the_composer_draft() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    app.transcript_cells = vec![user_cell("alpha beta")];
    app.chat_widget
        .apply_external_edit("draft remains intact".to_string());
    app.keymap = RuntimeKeymap::from_config(&serde_json::from_value(serde_json::json!({
        "global": {"find_transcript": "f4", "open_external_editor": "ctrl-g e"},
        "editor": {"move_line_start": "ctrl-x h"},
        "pager": {"find": "f4"}
    }))?)
    .expect("independent query bindings");
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);
    for event in [
        TuiEvent::Key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE)),
        TuiEvent::Draw,
        TuiEvent::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)),
        TuiEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
        TuiEvent::Paste("alpha beta".to_string()),
        // A global chord cannot own the next query character.
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        // Configured editor chords use the same query TextArea.
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE)),
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
        TuiEvent::Key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)),
    ] {
        let pasted = matches!(event, TuiEvent::Paste(_));
        app.handle_tui_event(&mut tui, &mut app_server, event)
            .await?;
        if pasted {
            app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
                .await?;
            let rendered = buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
                &tui.terminal,
            ));
            assert!(
                rendered.contains("enter accept"),
                "Find must resume after pasting over selection"
            );
        }
        if app.key_chord_matcher.is_pending() {
            app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
                .await?;
            let rendered = buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
                &tui.terminal,
            ));
            let cursor = tui.terminal.last_known_cursor_pos;
            let query_row = rendered
                .lines()
                .nth(usize::from(cursor.y))
                .expect("visible query caret");
            assert_eq!(query_row.trim(), "Find: alpha betax");
            assert!(rendered.contains("h move line start"));
            insta::assert_snapshot!(
                "find_pending_chord_footer",
                rendered
                    .lines()
                    .skip(usize::from(cursor.y))
                    .take(/*n*/ 2)
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
        .await?;
    let rendered = buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
        &tui.terminal,
    ));
    assert!(
        rendered
            .lines()
            .any(|line| line.trim() == "Find: apha betax")
    );
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "draft remains intact"
    );
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
    )
    .await?;
    assert!(
        matches!(&app.overlay, Some(Overlay::Transcript(overlay)) if !overlay.is_search_editing())
    );
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "draft remains intact"
    );
    app.close_transcript_overlay(&mut tui);
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn offline_backtrack_keeps_the_preview_and_draft_without_reverting() -> Result<()> {
    let (mut app, mut events, _operations) = make_test_app_with_channels().await;
    attach_thread(&mut app, ThreadId::new());
    app.transcript_cells = vec![user_cell("earlier prompt"), user_cell("historical prompt")];
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
    )
    .await?;
    app.chat_widget
        .apply_external_edit("offline draft".to_string());
    app.reconnect.offline = true;
    for key in [
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
    ] {
        app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(key))
            .await?;
    }
    assert_eq!(app.backtrack.nth_user_message, 0);
    assert!(matches!(&app.overlay, Some(Overlay::Transcript(overlay)) if overlay.is_detailed()));
    assert!(matches!(
        app.handle_tui_event(
            &mut tui,
            &mut app_server,
            TuiEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        )
        .await?,
        AppRunControl::Continue
    ));
    assert_eq!(
        (
            app.backtrack.overlay_preview_active,
            app.chat_widget.composer_text_with_pending()
        ),
        (true, "offline draft".to_string())
    );
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::RevertSessionForPromptEdit { .. }))
    );
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE)),
    )
    .await?;
    assert!(
        matches!(&app.overlay, Some(Overlay::Transcript(overlay)) if overlay.is_search_editing())
    );
    for preview_active in [true, false] {
        app.handle_tui_event(
            &mut tui,
            &mut app_server,
            TuiEvent::Key(KeyCode::Esc.into()),
        )
        .await?;
        assert_eq!(app.backtrack.overlay_preview_active, preview_active);
        assert_eq!(
            app.chat_widget.composer_text_with_pending(),
            "offline draft"
        );
    }
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn find_refreshes_live_details_before_searching_the_first_query() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    crate::chatwidget::tests::helpers::set_active_cell(
        &mut app.chat_widget,
        Box::new(crate::exec_cell::new_active_exec_command(
            "live".into(),
            vec!["printf visible\nprintf needle".into()],
            Vec::new(),
            codex_app_server_protocol::CommandExecutionSource::Agent,
            /*interaction_input*/ None,
            /*animations_enabled*/ false,
        )),
    );
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);
    let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
        panic!("expected transcript overlay");
    };
    overlay.set_presentation(/*detailed*/ false, HistoryRenderMode::Rich);
    for event in [
        TuiEvent::Key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE)),
        TuiEvent::Paste("needle".into()),
        TuiEvent::Draw,
    ] {
        app.handle_tui_event(&mut tui, &mut app_server, event)
            .await?;
    }
    let rendered = buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
        &tui.terminal,
    ));
    assert!(rendered.contains("printf needle"), "{rendered}");
    insta::assert_snapshot!("compact_overlay_finds_hidden_live_text", rendered);
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn browsing_footer_adapts_to_width() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    attach_thread(&mut app, ThreadId::new());
    app.transcript_cells = vec![user_cell("first prompt"), user_cell("second prompt")];
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.handle_backtrack_esc_key(&mut tui);
    app.handle_backtrack_esc_key(&mut tui);
    for width in [100, 80, 60, 40, 20, 8] {
        let footer = app
            .prompt_navigation_footer(width)
            .expect("browsing footer");
        assert!(footer.width() <= usize::from(width));
    }
    let mut snapshots = Vec::new();
    for width in [80, 32] {
        let area = Rect::new(/*x*/ 0, /*y*/ 0, width, /*height*/ 8);
        let footer = app
            .prompt_navigation_footer(width.saturating_sub(/*rhs*/ 2))
            .expect("browsing footer");
        let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
            panic!("expected inline browsing");
        };
        overlay.browsing_footer = Some(footer);
        let mut buffer = Buffer::empty(area);
        overlay.render(area, &mut buffer);
        snapshots.push(format!("{width} columns\n{}", buffer_text(&buffer)));
    }
    insta::assert_snapshot!("browsing_footer", snapshots.join("\n\n"));
    let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
        panic!("expected inline browsing");
    };
    overlay.set_history_state(TranscriptHistoryState::Failed);
    let footer = app.prompt_navigation_footer(/*width*/ 78);
    let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
        panic!("expected inline browsing");
    };
    overlay.browsing_footer = footer;
    let area = Rect::new(
        /*x*/ 0, /*y*/ 0, /*width*/ 80, /*height*/ 8,
    );
    let mut buffer = Buffer::empty(area);
    overlay.render(area, &mut buffer);
    assert!(buffer_text(&buffer).contains("Retry history"));
    app.close_transcript_overlay(&mut tui);
    Ok(())
}

#[tokio::test]
async fn inline_browsing_is_compact_and_escape_restores_the_existing_overlay() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    attach_thread(&mut app, ThreadId::new());
    app.transcript_cells = vec![user_cell("first prompt"), user_cell("second prompt")];
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);
    for (key, expected_details, browsing) in [
        (KeyEvent::from(KeyCode::Esc), false, true),
        (
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            true,
            true,
        ),
        (KeyEvent::from(KeyCode::Esc), true, false),
    ] {
        app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key))
            .await?;
        let Some(Overlay::Transcript(overlay)) = &app.overlay else {
            panic!("overlay must remain open")
        };
        assert_eq!(
            (overlay.is_detailed(), app.backtrack.overlay_preview_active),
            (expected_details, browsing)
        );
    }
    app.close_transcript_overlay(&mut tui);
    app.handle_backtrack_esc_key(&mut tui);
    app.handle_backtrack_esc_key(&mut tui);
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into()))
        .await?;
    assert!(app.overlay.is_none());
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn browsing_details_use_the_remapped_chord_without_cancelling_preview() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    attach_thread(&mut app, ThreadId::new());
    app.transcript_cells = vec![
        user_cell("first prompt"),
        user_cell(&"second prompt\n".repeat(80)),
    ];
    let config = toml::from_str(
        "[global]\nopen_transcript = [\"ctrl-x ctrl-t\", \"left f6\", \"enter f6\"]\ncopy = [\"ctrl-x ctrl-p\"]\n[pager]\nclose_transcript = [\"ctrl-x ctrl-t\"]\nscroll_up = []\nclose = [\"up ctrl-x\"]\npage_down = [\"ctrl-x ctrl-p\"]\njump_top = [\"ctrl-x ctrl-h\"]\n[composer]\nsubmit = []\n[editor]\nmove_left = []\ninsert_newline = []\n[vim_normal]\nmove_left = []",
    )?;
    app.keymap = RuntimeKeymap::from_config(&config).expect("valid transcript chord");
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.handle_backtrack_esc_key(&mut tui);
    app.handle_backtrack_esc_key(&mut tui);
    assert!(
        app.prompt_navigation_footer(/*width*/ 100)
            .expect("footer")
            .to_string()
            .contains("⌃x ⌃t")
    );
    for (keys, expected_details) in [
        (
            [
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            ],
            true,
        ),
        ([KeyCode::Left.into(), KeyCode::F(6).into()], false),
        ([KeyCode::Enter.into(), KeyCode::F(6).into()], true),
    ] {
        for key in keys {
            app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key))
                .await?;
            assert!(app.backtrack.overlay_preview_active);
        }
        let Some(Overlay::Transcript(overlay)) = &app.overlay else {
            panic!("expected transcript overlay");
        };
        assert_eq!(overlay.is_detailed(), expected_details);
    }
    for completion in ['h', 'p'] {
        app.handle_tui_event(&mut tui, &mut server, TuiEvent::Draw)
            .await?;
        for code in ['x', completion] {
            app.handle_tui_event(
                &mut tui,
                &mut server,
                TuiEvent::Key(KeyEvent::new(KeyCode::Char(code), KeyModifiers::CONTROL)),
            )
            .await?;
            if code == 'x' {
                app.handle_tui_event(&mut tui, &mut server, TuiEvent::Draw)
                    .await?;
                let text = buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
                    &tui.terminal,
                ));
                assert!(text.contains("page down"), "pending pager chord is visible");
            }
        }
    }
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Draw)
        .await?;
    let text = buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
        &tui.terminal,
    ));
    assert!(
        !text.contains("first prompt"),
        "configured page-down moved the viewport"
    );
    assert!(text.contains("second prompt"));
    assert!(app.backtrack.overlay_preview_active);
    for code in [KeyCode::Char('h'), KeyCode::Right] {
        let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
            panic!("expected transcript overlay");
        };
        overlay.set_history_state(TranscriptHistoryState::LoadingBeginning);
        app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(code.into()))
            .await?;
        let Some(Overlay::Transcript(overlay)) = &app.overlay else {
            panic!("expected transcript overlay");
        };
        assert_eq!(
            overlay.history_state(),
            TranscriptHistoryState::LoadingOlder
        );
    }
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Up.into()))
        .await?;
    assert!(app.backtrack.overlay_preview_active);
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
    )
    .await?;
    assert!(!app.backtrack.overlay_preview_active);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn browsing_requires_fresh_escape_presses_and_ignores_confirmation_repeats() -> Result<()> {
    let (mut app, mut events, _operations) = make_test_app_with_channels().await;
    attach_thread(&mut app, ThreadId::new());
    app.transcript_cells = vec![user_cell("first prompt"), user_cell("second prompt")];
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.chat_widget.apply_external_edit("draft".to_string());
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into()))
        .await?;
    assert!(!app.backtrack.overlay_preview_active);
    assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
    app.chat_widget.apply_external_edit(String::new());
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into()))
        .await?;
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        )),
    )
    .await?;
    assert!(!app.backtrack.overlay_preview_active);
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into()))
        .await?;
    for (code, kind) in [
        (KeyCode::Esc, KeyEventKind::Repeat),
        (KeyCode::Enter, KeyEventKind::Repeat),
        (KeyCode::Enter, KeyEventKind::Release),
    ] {
        app.handle_tui_event(
            &mut tui,
            &mut server,
            TuiEvent::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind)),
        )
        .await?;
        assert!(app.backtrack.overlay_preview_active);
    }
    // Enter during history loading has no selected prompt to confirm.
    app.backtrack.nth_user_message = usize::MAX;
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Enter.into()))
        .await?;
    assert!(app.backtrack.overlay_preview_active);
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::RevertSessionForPromptEdit { .. }))
    );
    app.close_transcript_overlay(&mut tui);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn provider_error_escape_opens_resume_picker() -> Result<()> {
    for draft in ["", "unsent draft"] {
        let (mut app, mut events, _operations) = make_test_app_with_channels().await;
        attach_thread(&mut app, ThreadId::new());
        app.transcript_cells = vec![user_cell("first prompt"), user_cell("second prompt")];
        app.chat_widget.apply_external_edit(draft.to_string());
        app.chat_widget.show_provider_error(
            ModelProviderError::ModelProviderMismatch {
                model_provider: "old-provider".into(),
                current_model_provider: "test-provider".into(),
            },
            /*rejected_message_id*/ None,
        );
        let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        while events.try_recv().is_ok() {}
        app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into()))
            .await?;
        assert_eq!(
            std::iter::from_fn(|| events.try_recv().ok())
                .filter(|event| matches!(event, AppEvent::OpenResumePicker))
                .count(),
            1
        );
        assert_eq!(
            (
                app.chat_widget.has_provider_error(),
                app.backtrack.primed,
                app.backtrack.overlay_preview_active,
                app.chat_widget.composer_text_with_pending(),
                app.transcript_cells.len(),
            ),
            (true, false, false, draft.to_string(), 2)
        );
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn external_writer_escape_returns_to_command_center_without_editing() -> Result<()> {
    for offline in [false, true] {
        let mut app = crate::app::test_support::make_test_app().await;
        attach_thread(&mut app, ThreadId::new());
        app.transcript_cells = vec![user_cell("First prompt"), user_cell("Second prompt")];
        app.app_server_target = AppServerTarget::Remote {
            endpoint: crate::resolve_remote_addr("ws://127.0.0.1:4500")?,
        };
        app.chat_widget.show_external_writer_thread();
        if offline {
            assert!(app.begin_reconnect());
        }
        let mut app_server =
            Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let mut tui = crate::tui::test_support::make_test_tui()?;

        app.handle_tui_event(
            &mut tui,
            &mut app_server,
            TuiEvent::Key(KeyCode::Esc.into()),
        )
        .await?;

        assert!(app.chat_widget.has_active_view());
        assert_eq!(
            (
                app.backtrack.primed,
                app.backtrack.overlay_preview_active,
                app.chat_widget.composer_text_with_pending(),
            ),
            (false, false, String::new()),
        );
        if offline {
            assert!(app.agents_overview.request_id.is_none());
            assert!(app.reconnect.presentation == reconnect::ReconnectPresentation::Overview);
            insta::assert_snapshot!(
                "external_writer_escape_offline_command_center",
                crate::chatwidget::tests::helpers::normalize_agent_center_snapshot(
                    crate::chatwidget::tests::helpers::render_bottom_popup(
                        &app.chat_widget,
                        /*width*/ 96,
                    )
                )
            );
        } else {
            insta::assert_snapshot!(
                "external_writer_escape_command_center",
                crate::chatwidget::tests::helpers::normalize_agent_center_snapshot(
                    crate::chatwidget::tests::helpers::render_bottom_popup(
                        &app.chat_widget,
                        /*width*/ 96,
                    )
                )
            );
        }
        app_server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn escape_closes_shortcut_help_before_transcript_backtracking() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let toggle = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE);
    assert!(app.should_handle_backtrack_esc(escape));
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(toggle))
        .await?;
    assert!(app.chat_widget.shortcut_overlay_visible());
    assert!(!app.should_handle_backtrack_esc(escape));
    assert!(!app.should_reject_side_backtrack_esc(escape));

    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(escape))
        .await?;
    assert!(!app.chat_widget.shortcut_overlay_visible());
    assert!(!app.backtrack.primed);
    assert!(app.should_handle_backtrack_esc(escape));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn inline_confirmation_preserves_compact_viewport_without_replaying_history() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    attach_thread(&mut app, ThreadId::new());
    app.local_settings.tui.animations = false;
    app.chat_widget
        .apply_external_edit("preserved draft".to_string());
    app.transcript_cells = vec![user_cell("Completed conversation behind the confirmation")];
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let size = Size::new(/*width*/ 80, /*height*/ 24);
    app.show_replace_thread_goal_confirmation(
        ThreadId::new(),
        crate::goal_files::GoalDraft {
            objective: "A replacement goal".to_string(),
            ..Default::default()
        },
    );
    app.render_chat_widget_frame(&mut tui, size)?;
    assert!(tui.terminal.viewport_area.height < size.height);
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    app.render_chat_widget_frame(&mut tui, size)?;
    assert!(tui.terminal.viewport_area.height < size.height);
    assert!(app.last_rendered_history_tail.is_none());
    assert!(
        buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
            &tui.terminal
        ))
        .contains("preserved draft")
    );
    Ok(())
}

#[tokio::test]
async fn composer_thumbnails_follow_draft_deletion_and_resize() -> Result<()> {
    use crate::custom_terminal::test_support::last_rendered_buffer;
    use crate::pets::ImageProtocol;
    use crate::pets::PetImageSupport;
    use crate::pets::PetImageUnsupportedReason;

    let dir = tempfile::tempdir()?;
    let banner = dir.path().join("banner.png");
    let portrait = dir.path().join("portrait.png");
    let red = image::Rgba([255, 0, 0, 255]);
    image::RgbaImage::from_pixel(/*width*/ 400, /*height*/ 1, red).save(&banner)?;

    image::RgbaImage::new(/*width*/ 4, /*height*/ 400).save(&portrait)?;
    let mut app = crate::app::test_support::make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.chat_widget
        .set_pet_image_support_for_tests(PetImageSupport::Supported(ImageProtocol::Kitty));
    app.chat_widget.attach_image(portrait.clone());
    app.chat_widget.handle_key_event(KeyCode::Home.into());
    app.chat_widget.attach_image(banner.clone());
    app.chat_widget.handle_key_event(KeyCode::End.into());
    app.chat_widget.attach_image(banner.clone());

    let narrow = Size::new(/*width*/ 20, /*height*/ 24);
    app.render_chat_widget_frame(&mut tui, narrow)?;
    let placements = &tui.retained_images;
    assert_eq!(placements.len(), 2);
    let pixels = &placements[0].image.pixels;
    // The whole panorama fits in a single pixel row inside the outlined tile.
    assert_eq!(
        pixels.pixels().filter(|pixel| **pixel == red).count(),
        (pixels.width() - 2) as usize
    );
    let clear = &placements[1].image.pixels;
    assert_eq!(
        clear.get_pixel(clear.width() / 2, clear.height() / 2),
        clear.get_pixel(/*x*/ 1, /*y*/ 1)
    );
    assert_ne!(
        clear.get_pixel(/*x*/ 0, /*y*/ 0),
        clear.get_pixel(/*x*/ 1, /*y*/ 1)
    );

    let buffer = last_rendered_buffer(&tui.terminal);
    assert!(buffer_text(buffer).contains("+1"));

    let wide = Size::new(/*width*/ 60, /*height*/ 24);
    app.render_chat_widget_frame(&mut tui, wide)?;
    assert_eq!(tui.retained_images.len(), 3);
    let portrait_image = tui.retained_images[1].image.clone();
    app.chat_widget.handle_key_event(KeyCode::Home.into());
    app.chat_widget.handle_key_event(KeyCode::Delete.into());
    app.render_chat_widget_frame(&mut tui, wide)?;
    assert_eq!(tui.retained_images.len(), 2);
    assert_eq!(tui.retained_images[0].image.pixels, portrait_image.pixels);
    // A draft submits the current file, even if it was replaced since attachment.
    image::RgbaImage::from_pixel(/*width*/ 2, /*height*/ 2, red).save(&portrait)?;
    app.render_chat_widget_frame(&mut tui, wide)?;
    let updated = &tui.retained_images[0].image.pixels;
    assert!(updated.pixels().any(|pixel| *pixel == red));
    // Both insufficient height and an unsupported terminal leave the references editable.
    for (height, support) in [
        (5, PetImageSupport::Supported(ImageProtocol::Kitty)),
        (
            24,
            PetImageSupport::Unsupported(PetImageUnsupportedReason::Terminal),
        ),
    ] {
        app.chat_widget.set_pet_image_support_for_tests(support);
        app.render_chat_widget_frame(&mut tui, Size::new(wide.width, height))?;
        assert!(tui.retained_images.is_empty());
        assert!(buffer_text(last_rendered_buffer(&tui.terminal)).contains("[Image #1][Image #2]"));
    }
    Ok(())
}

#[tokio::test]
async fn raw_multiline_paste_submits_once() -> Result<()> {
    let mut app = crate::app::test_support::make_test_app().await;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.local_settings.tui.animations = false;
    tokio::time::pause();
    app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyCode::Char('D').into()),
    )
    .await?;
    let rest = "ebug\t한국어\tASCII\t0123456789\n".repeat(80) + "end";
    for ch in rest.chars() {
        let code = match ch {
            '\n' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            ch => KeyCode::Char(ch),
        };
        // Windows reports AltGr text as Ctrl+Alt, including with Shift held.
        #[cfg(windows)]
        let modifiers = match ch {
            '한' => KeyModifiers::CONTROL | KeyModifiers::ALT,
            '국' => KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT,
            _ => KeyModifiers::NONE,
        };
        #[cfg(not(windows))]
        let modifiers = KeyModifiers::NONE;
        app.handle_tui_event(
            &mut tui,
            &mut server,
            TuiEvent::Key(KeyEvent::new(code, modifiers)),
        )
        .await?;
    }
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
    // Wait out Windows' active-paste timeout and accidental-Enter suppression window.
    tokio::time::advance(Duration::from_secs(/*secs*/ 1)).await;
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Draw)
        .await?;
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Draw)
        .await?;
    app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Enter.into()))
        .await?;
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec![format!("D{rest}")]
    );
    tokio::time::resume();
    server.shutdown().await?;
    Ok(())
}
