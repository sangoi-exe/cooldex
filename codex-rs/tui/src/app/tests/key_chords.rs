use super::App;
use super::AppEvent;
use super::AppServerSession;
use super::AppServerTarget;
use super::ChatWidget;
use super::ExitMode;
use super::Result;
use super::RuntimeKeymap;
use super::ThreadId;
use super::TuiEvent;
use super::make_test_app;
use super::make_test_app_with_channels;
use super::start_config_write_test_app_server;
use super::test_thread_session;
use crate::app_command::AppCommand as Op;
use crate::bottom_pane::SelectionItem;
use crate::bottom_pane::SelectionViewParams;
use crate::chatwidget::tests::helpers::render_bottom_popup;
use crate::chatwidget::tests::helpers::set_active_cell;
use crate::keymap::KeymapContext;
use crate::test_support::test_path_display;
use crate::tui::Tui;
use codex_app_server_protocol::McpServerElicitationAction;
use codex_app_server_protocol::McpServerElicitationRequest;
use codex_app_server_protocol::McpServerElicitationRequestParams;
use codex_app_server_protocol::RequestId as AppServerRequestId;
use codex_app_server_protocol::ToolRequestUserInputOption;
use codex_app_server_protocol::ToolRequestUserInputQuestion;
use codex_config::types::KeybindingSpec;
use codex_config::types::KeybindingsSpec;
use codex_config::types::TuiKeymap;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use pretty_assertions::assert_eq;

async fn chord_app() -> Result<(Box<App>, Tui, AppServerSession)> {
    let mut app = make_test_app().await;
    let mut config = TuiKeymap::default();
    config.global.open_transcript = Some(KeybindingsSpec::One(KeybindingSpec(
        "ctrl-x ctrl-t".to_string(),
    )));
    config.chat.interrupt_turn = Some(KeybindingsSpec::One(KeybindingSpec(
        "ctrl-x ctrl-u".to_string(),
    )));
    config.list.move_down = Some(KeybindingsSpec::One(KeybindingSpec("ctrl-x j".to_string())));
    config.list.accept = Some(KeybindingsSpec::One(KeybindingSpec(
        "ctrl-x enter".to_string(),
    )));
    let runtime =
        RuntimeKeymap::from_config(&config).map_err(|error| color_eyre::eyre::eyre!(error))?;
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;

    let app_server = start_config_write_test_app_server(&app).await?;
    let tui = crate::tui::test_support::make_test_tui()?;
    Ok((app, tui, app_server))
}

async fn press(
    app: &mut App,
    tui: &mut Tui,
    app_server: &mut AppServerSession,
    key: KeyEvent,
) -> Result<()> {
    app.handle_tui_event(tui, app_server, TuiEvent::Key(key))
        .await?;
    Ok(())
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn open_test_mcp_form(
    app: &mut App,
    thread_id: ThreadId,
    request_id: i64,
    schema: serde_json::Value,
) {
    app.chat_widget.handle_elicitation_request_now(
        AppServerRequestId::Integer(request_id),
        McpServerElicitationRequestParams {
            thread_id: thread_id.to_string(),
            turn_id: None,
            server_name: "numeric-server".to_string(),
            request: McpServerElicitationRequest::Form {
                meta: None,
                message: "Provide a count".to_string(),
                requested_schema: serde_json::from_value(schema).unwrap(),
            },
        },
    );
}

#[tokio::test]
async fn inline_popup_owns_physical_movement_but_not_other_draft_undo_keys() -> Result<()> {
    let (mut app, mut tui, mut server) = chord_app().await?;
    let config: TuiKeymap = toml::from_str("[composer]\nundo = ['ctrl-up', 'f7', 'ctrl-x u']")?;
    let runtime = RuntimeKeymap::from_config(&config).expect("valid draft undo bindings");
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL);
    app.chat_widget.handle_paste("/".into());
    assert!(!app.chat_widget.no_modal_or_popup_active());
    let first = render_bottom_popup(&app.chat_widget, 80);
    press(&mut app, &mut tui, &mut server, up).await?;
    assert_eq!(app.chat_widget.composer_text_with_pending(), "/");
    assert_ne!(render_bottom_popup(&app.chat_widget, 80), first);
    press(&mut app, &mut tui, &mut server, KeyCode::Esc.into()).await?;
    assert!(app.chat_widget.no_modal_or_popup_active());
    press(&mut app, &mut tui, &mut server, up).await?;
    assert_eq!(app.chat_widget.composer_text_with_pending(), "");

    for keys in [
        vec![KeyCode::F(7).into()],
        vec![ctrl('x'), KeyCode::Char('u').into()],
    ] {
        app.chat_widget.handle_paste("/".into());
        assert!(!app.chat_widget.no_modal_or_popup_active());
        for key in keys {
            press(&mut app, &mut tui, &mut server, key).await?;
        }
        assert_eq!(app.chat_widget.composer_text_with_pending(), "");
    }
    Ok(())
}

#[tokio::test]
async fn mcp_form_f6_declines_and_enter_submits_through_app_routing() -> Result<()> {
    for binding in ["f6", "f6 enter"] {
        let (mut app, mut events, _) = make_test_app_with_channels().await;
        let thread_id = ThreadId::new();
        app.chat_widget
            .handle_thread_session(test_thread_session(thread_id, app.config.cwd.to_path_buf()));
        let config: TuiKeymap = toml::from_str(&format!("[composer]\nsubmit = '{binding}'"))?;
        let runtime = RuntimeKeymap::from_config(&config).expect("valid composer submit binding");
        app.chat_widget.apply_keymap_update(config, &runtime);
        app.keymap = runtime;
        let mut server = start_config_write_test_app_server(&app).await?;
        let mut tui = crate::tui::test_support::make_test_tui()?;

        // The same F6 mapping still submits an ordinary chat draft, including its chord.
        app.chat_widget.insert_str("outside the form");
        press(&mut app, &mut tui, &mut server, KeyCode::F(6).into()).await?;
        if binding == "f6 enter" {
            assert!(app.key_chord_matcher.is_pending());
            assert_eq!(
                app.chat_widget.composer_text_with_pending(),
                "outside the form"
            );
            press(&mut app, &mut tui, &mut server, KeyCode::Enter.into()).await?;
        }
        assert!(!app.key_chord_matcher.is_pending());
        assert!(app.chat_widget.composer_text_with_pending().is_empty());

        let schema = serde_json::json!({
            "type": "object",
            "properties": {"count": {"type": "integer", "default": 42}},
            "required": ["count"],
        });
        open_test_mcp_form(&mut app, thread_id, 41, schema.clone());
        let screen = render_bottom_popup(&app.chat_widget, /*width*/ 80);
        assert!(screen.contains("enter to submit"), "{screen}");
        assert!(screen.contains("f6 to decline"), "{screen}");
        assert!(!screen.contains("f6 to submit"), "{screen}");
        assert!(!screen.contains("f6 enter to submit"), "{screen}");
        press(&mut app, &mut tui, &mut server, KeyCode::F(6).into()).await?;
        assert!(!app.key_chord_matcher.is_pending());
        let decline = std::iter::from_fn(|| events.try_recv().ok()).find(|event| {
            matches!(
                event,
                AppEvent::SubmitThreadOp {
                    op: Op::ResolveElicitation {
                        request_id: AppServerRequestId::Integer(41),
                        ..
                    },
                    ..
                }
            )
        });
        assert!(matches!(decline, Some(AppEvent::SubmitThreadOp {
            thread_id: resolved_thread_id,
            op: Op::ResolveElicitation {
                server_name, decision: McpServerElicitationAction::Decline, content: None, ..
            },
        }) if resolved_thread_id == thread_id && server_name == "numeric-server"));

        open_test_mcp_form(&mut app, thread_id, 42, schema);
        press(&mut app, &mut tui, &mut server, KeyCode::Enter.into()).await?;
        let accepted = std::iter::from_fn(|| events.try_recv().ok()).find(|event| {
            matches!(
                event,
                AppEvent::SubmitThreadOp {
                    op: Op::ResolveElicitation {
                        request_id: AppServerRequestId::Integer(42),
                        ..
                    },
                    ..
                }
            )
        });
        assert!(matches!(accepted, Some(AppEvent::SubmitThreadOp {
            thread_id: resolved_thread_id,
            op: Op::ResolveElicitation {
                server_name, decision: McpServerElicitationAction::Accept, content: Some(content), ..
            },
        }) if resolved_thread_id == thread_id && server_name == "numeric-server" && content == serde_json::json!({"count": 42})));
    }
    Ok(())
}

#[tokio::test]
async fn mcp_form_preserves_nonconflicting_submit_chord_through_app_routing() -> Result<()> {
    let (mut app, mut events, _) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let config: TuiKeymap = toml::from_str("[composer]\nsubmit = 'ctrl-x enter'")?;
    let runtime = RuntimeKeymap::from_config(&config).expect("valid composer chord");
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    let mut server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    open_test_mcp_form(
        &mut app,
        thread_id,
        43,
        serde_json::json!({
            "type": "object",
            "properties": {"count": {"type": "integer", "default": 7}},
            "required": ["count"],
        }),
    );
    let screen = render_bottom_popup(&app.chat_widget, /*width*/ 80);
    assert!(screen.contains("⌃x enter to submit"), "{screen}");
    press(&mut app, &mut tui, &mut server, ctrl('x')).await?;
    assert!(app.key_chord_matcher.is_pending());
    press(&mut app, &mut tui, &mut server, KeyCode::Enter.into()).await?;
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
            AppEvent::SubmitThreadOp {
                thread_id: resolved_thread_id,
                op: Op::ResolveElicitation {
                    request_id: AppServerRequestId::Integer(43),
                    decision: McpServerElicitationAction::Accept,
                    content: Some(content), ..
                },
            } if resolved_thread_id == thread_id && content == serde_json::json!({"count": 7})
        ))
    );
    Ok(())
}

#[tokio::test]
async fn mcp_form_decline_cancels_a_pending_submit_chord() -> Result<()> {
    let (mut app, mut events, _) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let config: TuiKeymap = toml::from_str("[composer]\nsubmit = 'ctrl-x f6'")?;
    let runtime = RuntimeKeymap::from_config(&config).expect("valid composer chord");
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    let mut server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    open_test_mcp_form(
        &mut app,
        thread_id,
        46,
        serde_json::json!({
            "type": "object",
            "properties": {"count": {"type": "integer", "default": 7}},
            "required": ["count"],
        }),
    );
    press(&mut app, &mut tui, &mut server, ctrl('x')).await?;
    assert!(app.key_chord_matcher.is_pending());
    press(&mut app, &mut tui, &mut server, KeyCode::F(6).into()).await?;
    assert!(!app.key_chord_matcher.is_pending());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
            AppEvent::SubmitThreadOp {
                thread_id: resolved_thread_id,
                op: Op::ResolveElicitation {
                    request_id: AppServerRequestId::Integer(46),
                    decision: McpServerElicitationAction::Decline, content: None, ..
                },
            } if resolved_thread_id == thread_id
        ))
    );
    Ok(())
}

#[tokio::test]
async fn mcp_select_form_f6_conflicts_do_not_change_other_lists() -> Result<()> {
    for binding in ["f6", "f6 enter"] {
        let (mut app, mut events, _) = make_test_app_with_channels().await;
        let thread_id = ThreadId::new();
        let config: TuiKeymap = toml::from_str(&format!("[list]\naccept = '{binding}'"))?;
        let runtime = RuntimeKeymap::from_config(&config).expect("valid list accept binding");
        app.chat_widget.apply_keymap_update(config, &runtime);
        app.keymap = runtime;
        let mut server = start_config_write_test_app_server(&app).await?;
        let mut tui = crate::tui::test_support::make_test_tui()?;

        app.chat_widget.show_selection_view(SelectionViewParams {
            view_id: Some("ordinary-list"),
            items: vec![SelectionItem {
                name: "First".to_string(),
                dismiss_on_select: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        press(&mut app, &mut tui, &mut server, KeyCode::F(6).into()).await?;
        if binding == "f6 enter" {
            assert!(app.key_chord_matcher.is_pending());
            assert_eq!(
                app.chat_widget
                    .selected_index_for_present_view("ordinary-list"),
                Some(0)
            );
            press(&mut app, &mut tui, &mut server, KeyCode::Enter.into()).await?;
        }
        assert_eq!(
            app.chat_widget
                .selected_index_for_present_view("ordinary-list"),
            None
        );

        let schema = serde_json::json!({
            "type": "object", "properties": {"enabled": {"type": "boolean"}},
            "required": ["enabled"],
        });
        open_test_mcp_form(&mut app, thread_id, 47, schema.clone());
        app.chat_widget.show_selection_view(SelectionViewParams {
            view_id: Some("covering-list"),
            items: vec![SelectionItem {
                name: "Cover".to_string(),
                dismiss_on_select: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        press(&mut app, &mut tui, &mut server, KeyCode::F(6).into()).await?;
        if binding == "f6 enter" {
            assert!(app.key_chord_matcher.is_pending());
            press(&mut app, &mut tui, &mut server, KeyCode::Enter.into()).await?;
        }
        assert_eq!(
            app.chat_widget
                .selected_index_for_present_view("covering-list"),
            None
        );
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                event,
                AppEvent::SubmitThreadOp {
                    op: Op::ResolveElicitation {
                        request_id: AppServerRequestId::Integer(47),
                        ..
                    },
                    ..
                }
            ))
        );
        press(&mut app, &mut tui, &mut server, KeyCode::F(6).into()).await?;
        assert!(
            std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                event,
                AppEvent::SubmitThreadOp {
                    op: Op::ResolveElicitation {
                        request_id: AppServerRequestId::Integer(47),
                        decision: McpServerElicitationAction::Decline,
                        ..
                    },
                    ..
                }
            ))
        );

        open_test_mcp_form(&mut app, thread_id, 44, schema.clone());
        let screen = render_bottom_popup(&app.chat_widget, /*width*/ 80);
        assert!(screen.contains("enter to submit"), "{screen}");
        assert!(screen.contains("f6 to decline"), "{screen}");
        press(&mut app, &mut tui, &mut server, KeyCode::F(6).into()).await?;
        assert!(
            std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
                AppEvent::SubmitThreadOp {
                    thread_id: resolved_thread_id,
                    op: Op::ResolveElicitation {
                        request_id: AppServerRequestId::Integer(44),
                        decision: McpServerElicitationAction::Decline, content: None, ..
                    },
                } if resolved_thread_id == thread_id
            ))
        );
        open_test_mcp_form(&mut app, thread_id, 45, schema);
        press(&mut app, &mut tui, &mut server, KeyCode::Enter.into()).await?;
        assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
            AppEvent::SubmitThreadOp {
                thread_id: resolved_thread_id,
                op: Op::ResolveElicitation {
                    request_id: AppServerRequestId::Integer(45),
                    decision: McpServerElicitationAction::Accept, content: Some(content), ..
                },
            } if resolved_thread_id == thread_id && content == serde_json::json!({"enabled": true})
        )));
    }
    Ok(())
}

#[tokio::test]
async fn mcp_select_form_cancel_decline_and_submit_are_distinct() -> Result<()> {
    let (mut app, mut events, _) = make_test_app_with_channels().await;
    let mut take_resolutions = || {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                AppEvent::SubmitThreadOp {
                    thread_id,
                    op:
                        Op::ResolveElicitation {
                            request_id,
                            decision,
                            content,
                            ..
                        },
                } => Some((thread_id, request_id, decision, content)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let thread_id = ThreadId::new();
    let config: TuiKeymap = toml::from_str("[list]\naccept = 'f6'\ncancel = 'enter'")?;
    let runtime = RuntimeKeymap::from_config(&config).expect("valid list bindings");
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    let mut server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let schema = serde_json::json!({
        "type": "object", "properties": {"enabled": {"type": "boolean"}},
        "required": ["enabled"],
    });

    for (request_id, key, expected_action, expected_content) in [
        (
            51,
            KeyCode::Enter.into(),
            McpServerElicitationAction::Cancel,
            None,
        ),
        (
            52,
            KeyCode::F(6).into(),
            McpServerElicitationAction::Decline,
            None,
        ),
        (
            53,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
            McpServerElicitationAction::Accept,
            Some(serde_json::json!({"enabled": true})),
        ),
    ] {
        open_test_mcp_form(&mut app, thread_id, request_id, schema.clone());
        let screen = render_bottom_popup(&app.chat_widget, /*width*/ 80);
        assert!(screen.contains("⌥enter to submit"), "{screen}");
        assert!(screen.contains("f6 to decline"), "{screen}");
        press(&mut app, &mut tui, &mut server, key).await?;
        assert_eq!(
            take_resolutions(),
            vec![(
                thread_id,
                AppServerRequestId::Integer(request_id),
                expected_action,
                expected_content
            )]
        );
    }

    let choices: Vec<_> = (0..12).map(|index| format!("option-{index}")).collect();
    open_test_mcp_form(
        &mut app,
        thread_id,
        54,
        serde_json::json!({
            "type": "object", "properties": {"choice": {"type": "string", "enum": choices}},
        }),
    );
    let screen = render_bottom_popup(&app.chat_widget, /*width*/ 80);
    assert!(screen.contains("⌥enter to submit"), "{screen}");
    press(&mut app, &mut tui, &mut server, KeyCode::Backspace.into()).await?;
    press(
        &mut app,
        &mut tui,
        &mut server,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
    )
    .await?;
    assert_eq!(
        take_resolutions(),
        vec![(
            thread_id,
            AppServerRequestId::Integer(54),
            McpServerElicitationAction::Accept,
            Some(serde_json::json!({}))
        )]
    );
    Ok(())
}

#[tokio::test]
async fn mcp_select_form_prefers_reachable_configured_accept_chord() -> Result<()> {
    let (mut app, mut events, _) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let config: TuiKeymap =
        toml::from_str("[list]\naccept = ['f6', 'ctrl-x enter']\ncancel = 'enter'")?;
    let runtime = RuntimeKeymap::from_config(&config).expect("valid list bindings");
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    let mut server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    open_test_mcp_form(
        &mut app,
        thread_id,
        55,
        serde_json::json!({
            "type": "object", "properties": {"enabled": {"type": "boolean"}},
            "required": ["enabled"],
        }),
    );
    let screen = render_bottom_popup(&app.chat_widget, /*width*/ 80);
    assert!(screen.contains("⌃x enter to submit"), "{screen}");
    assert!(!screen.contains("⌥enter to submit"), "{screen}");
    press(&mut app, &mut tui, &mut server, ctrl('x')).await?;
    assert!(app.key_chord_matcher.is_pending());
    press(&mut app, &mut tui, &mut server, KeyCode::Enter.into()).await?;
    assert!(!app.key_chord_matcher.is_pending());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
            AppEvent::SubmitThreadOp {
                thread_id: resolved_thread_id,
                op: Op::ResolveElicitation {
                    request_id: AppServerRequestId::Integer(55),
                    decision: McpServerElicitationAction::Accept, content: Some(content), ..
                },
            } if resolved_thread_id == thread_id && content == serde_json::json!({"enabled": true})
        ))
    );
    Ok(())
}

#[tokio::test]
async fn mcp_select_form_submit_hint_yields_to_list_actions_and_chord_prefixes() -> Result<()> {
    for (config, expected_hint, navigation, submit) in [
        (
            "[list]\naccept = 'f6'\nmove_down = 'enter j'",
            "⌥enter to submit",
            vec![KeyCode::Enter.into(), KeyCode::Char('j').into()],
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        ),
        (
            "[list]\naccept = ['f6', 'f10']\ncancel = 'enter'\nmove_down = 'alt-enter'",
            "f10 to submit",
            vec![KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)],
            KeyCode::F(10).into(),
        ),
    ] {
        let (mut app, mut events, _) = make_test_app_with_channels().await;
        let thread_id = ThreadId::new();
        let config: TuiKeymap = toml::from_str(config)?;
        let runtime = RuntimeKeymap::from_config(&config).expect("valid list bindings");
        app.chat_widget.apply_keymap_update(config, &runtime);
        app.keymap = runtime;
        let mut server = start_config_write_test_app_server(&app).await?;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        open_test_mcp_form(
            &mut app,
            thread_id,
            56,
            serde_json::json!({
                "type": "object", "properties": {"enabled": {"type": "boolean"}},
                "required": ["enabled"],
            }),
        );
        let screen = render_bottom_popup(&app.chat_widget, /*width*/ 80);
        assert!(screen.contains(expected_hint), "{screen}");
        for (index, key) in navigation.iter().enumerate() {
            press(&mut app, &mut tui, &mut server, *key).await?;
            if navigation.len() > 1 && index == 0 {
                assert!(app.key_chord_matcher.is_pending());
            }
        }
        assert!(!app.key_chord_matcher.is_pending());
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                event,
                AppEvent::SubmitThreadOp {
                    op: Op::ResolveElicitation { .. },
                    ..
                }
            ))
        );
        press(&mut app, &mut tui, &mut server, submit).await?;
        assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
            AppEvent::SubmitThreadOp {
                thread_id: resolved_thread_id,
                op: Op::ResolveElicitation {
                    request_id: AppServerRequestId::Integer(56),
                    decision: McpServerElicitationAction::Accept, content: Some(content), ..
                },
            } if resolved_thread_id == thread_id && content == serde_json::json!({"enabled": false})
        )));
    }
    Ok(())
}

#[tokio::test]
async fn empty_thread_backend_chord_preserves_draft_until_first_submission() -> Result<()> {
    let (mut app, mut events, _operations) = make_test_app_with_channels().await;
    let session = test_thread_session(ThreadId::new(), app.config.cwd.to_path_buf());
    app.chat_widget.handle_thread_session(session);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.chat_widget
        .apply_external_edit("first draft".to_string());
    app.chat_widget
        .set_new_backend_control(Some("Cloud".to_string()));
    let screen = render_bottom_popup(&app.chat_widget, /*width*/ 80);
    insta::assert_snapshot!(screen.lines().find(|line| line.trim_start().starts_with("Cloud")).unwrap().trim(), @"Cloud  ⌃x b to cycle");

    // Cursor movement remains available while the backend selector is visible.
    let key = app.route_key_chord_event(&mut tui, ctrl('b')).unwrap();
    app.chat_widget.handle_key_event(key);
    app.chat_widget.handle_paste("!".to_string());
    assert_eq!(app.chat_widget.composer_text_with_pending(), "first draf!t");

    assert_eq!(app.route_key_chord_event(&mut tui, ctrl('x')), None);
    let key = app
        .route_key_chord_event(&mut tui, KeyCode::Char('b').into())
        .expect("backend chord dispatch");
    app.chat_widget.handle_key_event(key);
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::CycleNewConversationBackend))
    );
    assert_eq!(app.chat_widget.composer_text_with_pending(), "first draf!t");

    // A single-key remap takes precedence over cursor movement in the same draft.
    let config = toml::from_str("[global]\nchange_host = 'ctrl-b'")?;
    app.keymap = RuntimeKeymap::from_config(&config).unwrap();
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    app.chat_widget.handle_key_event(ctrl('b'));
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::CycleNewConversationBackend))
    );

    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(
        !render_bottom_popup(&app.chat_widget, /*width*/ 80)
            .lines()
            .any(|line| line.trim_start().starts_with("Cloud"))
    );

    app.chat_widget.handle_key_event(ctrl('b'));
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::CycleNewConversationBackend))
    );
    Ok(())
}

#[tokio::test]
async fn vim_buffer_jumps_route_default_chords_in_normal_and_operator_contexts() -> Result<()> {
    for (input, command, expected) in [
        ("one\ntwo\nthree", "gg", "!one\ntwo\nthree"),
        ("one\ntwo\nthree", "dgg", "!"),
        ("ag bg", "0fg", "a!g bg"),
        ("ag bg", "0dfg", "! bg"),
    ] {
        let (mut app, mut tui, mut app_server) = chord_app().await?;
        app.chat_widget.toggle_vim_mode_and_notify();
        app.chat_widget.insert_str(input);

        for (index, key) in command.chars().enumerate() {
            press(
                &mut app,
                &mut tui,
                &mut app_server,
                KeyCode::Char(key).into(),
            )
            .await?;
            if key == 'g' && index + 1 < command.len() {
                assert!(app.key_chord_matcher.is_pending());
            }
        }

        assert!(!app.key_chord_matcher.is_pending());
        app.chat_widget.insert_str("!");
        assert_eq!(app.chat_widget.composer_text_with_pending(), expected);
    }
    Ok(())
}

#[tokio::test]
async fn global_chord_keeps_hints_and_completes_before_deadline() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;

    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    assert!(app.key_chord_matcher.is_pending());
    assert!(app.overlay.is_none());
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_millis(/*millis*/ 500)).await;
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
        .await?;
    assert!(app.key_chord_matcher.is_pending());
    insta::assert_snapshot!(
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
            .replace(&test_path_display("/tmp/project"), "/tmp/project"),
        @"
    › Ask Codex to do anything

      ⌃x then · ⌃t open transcript · ⌃u interrupt turn · esc cancel
    "
    );

    press(&mut app, &mut tui, &mut app_server, ctrl('t')).await?;
    assert!(!app.key_chord_matcher.is_pending());
    assert!(app.overlay.is_some());
    Ok(())
}

#[tokio::test]
async fn private_child_ignores_configured_agents_keys_but_keeps_shared_prefix_actions() -> Result<()>
{
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = start_config_write_test_app_server(&app).await?;
    app.app_server_target = AppServerTarget::InstanceChild;
    let config: TuiKeymap = toml::from_str(
        "[global]\nopen_agents = ['f9', 'ctrl-x a']\ntoggle_raw_output = 'ctrl-x r'",
    )?;
    app.keymap = RuntimeKeymap::from_config(&config).expect("valid configured shortcuts");
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    while events.try_recv().is_ok() {}

    press(&mut app, &mut tui, &mut server, KeyCode::F(9).into()).await?;
    assert!(app.chat_widget.no_modal_or_popup_active());
    press(&mut app, &mut tui, &mut server, ctrl('x')).await?;
    assert!(app.key_chord_matcher.is_pending());
    let hint = render_bottom_popup(&app.chat_widget, /*width*/ 100);
    assert!(hint.contains("toggle raw output"));
    assert!(!hint.contains("open agents"));
    press(&mut app, &mut tui, &mut server, KeyCode::Char('a').into()).await?;
    assert!(app.chat_widget.no_modal_or_popup_active());
    press(&mut app, &mut tui, &mut server, ctrl('x')).await?;
    press(&mut app, &mut tui, &mut server, KeyCode::Char('r').into()).await?;
    assert!(app.chat_widget.raw_output_mode());

    // Reapplying a newly resolved map does not rewrite or reactivate the saved action.
    let updated: TuiKeymap = toml::from_str("[global]\nopen_agents = 'f10'")?;
    app.keymap = RuntimeKeymap::from_config(&updated).expect("valid replacement shortcut");
    app.chat_widget.apply_keymap_update(updated, &app.keymap);
    assert!(!app.keymap.app.open_agents.is_empty());
    press(&mut app, &mut tui, &mut server, KeyCode::F(10).into()).await?;
    assert!(app.chat_widget.no_modal_or_popup_active());
    assert!(!std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        match event {
            AppEvent::InsertHistoryCell(cell) => {
                super::lines_to_single_string(&cell.display_lines(100))
                    .contains("agents dashboard is unavailable")
            }
            _ => false,
        }
    }));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn configured_agents_keys_remain_available_for_other_targets() -> Result<()> {
    for target in [
        AppServerTarget::Embedded,
        AppServerTarget::LocalDaemon {
            endpoint: crate::RemoteAppServerEndpoint::UnixSocket {
                socket_path: super::AbsolutePathBuf::relative_to_current_dir("codex.sock")?,
            },
            allow_embedded_fallback: true,
        },
        AppServerTarget::Remote {
            endpoint: crate::resolve_remote_addr("ws://127.0.0.1:4500")?,
        },
    ] {
        for keys in [
            vec![KeyCode::F(9).into()],
            vec![ctrl('x'), KeyCode::Char('a').into()],
        ] {
            let (mut app, mut tui, mut server) = chord_app().await?;
            app.app_server_target = target.clone();
            let config: TuiKeymap = toml::from_str("[global]\nopen_agents = ['f9', 'ctrl-x a']")?;
            app.keymap = RuntimeKeymap::from_config(&config).expect("valid configured shortcuts");
            app.chat_widget.apply_keymap_update(config, &app.keymap);
            for key in keys {
                press(&mut app, &mut tui, &mut server, key).await?;
            }
            assert!(
                app.chat_widget
                    .active_view_is(super::AGENTS_OVERVIEW_VIEW_ID)
            );
            server.shutdown().await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn private_external_writer_does_not_open_agents_from_keys_online_or_offline() -> Result<()> {
    for offline in [false, true] {
        let (mut app, mut events, _ops) = make_test_app_with_channels().await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let mut server = start_config_write_test_app_server(&app).await?;
        app.app_server_target = AppServerTarget::InstanceChild;
        let init = app.chatwidget_init_for_forked_or_resumed_thread(
            &mut tui,
            app.config.clone(),
            /*initial_user_message*/ None,
        );
        app.replace_chat_widget(ChatWidget::new_with_app_event(init));
        let config: TuiKeymap = toml::from_str("[global]\nopen_agents = ['f9', 'ctrl-x a']")?;
        app.keymap = RuntimeKeymap::from_config(&config).expect("valid configured shortcuts");
        app.chat_widget.apply_keymap_update(config, &app.keymap);
        app.chat_widget.show_external_writer_thread();
        app.reconnect.offline = offline;
        while events.try_recv().is_ok() {}
        for key in [
            KeyCode::F(9).into(),
            ctrl('x'),
            KeyCode::Char('a').into(),
            KeyCode::Esc.into(),
            KeyCode::Left.into(),
        ] {
            press(&mut app, &mut tui, &mut server, key).await?;
        }
        assert!(app.chat_widget.no_modal_or_popup_active());
        assert!(app.agents_overview.request_id.is_none());
        assert!(!std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            match event {
                AppEvent::OpenAgentsOverview => true,
                AppEvent::InsertHistoryCell(cell) => {
                    super::lines_to_single_string(&cell.display_lines(100))
                        .contains("agents dashboard is unavailable")
                }
                _ => false,
            }
        }));
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn embedded_external_writer_keeps_agents_navigation_online_and_offline() -> Result<()> {
    for offline in [false, true] {
        for key in [KeyCode::Esc, KeyCode::Left] {
            let (mut app, _events, _ops) = make_test_app_with_channels().await;
            let mut tui = crate::tui::test_support::make_test_tui()?;
            let mut server = start_config_write_test_app_server(&app).await?;
            app.app_server_target = AppServerTarget::Embedded;
            let init = app.chatwidget_init_for_forked_or_resumed_thread(
                &mut tui,
                app.config.clone(),
                /*initial_user_message*/ None,
            );
            app.replace_chat_widget(ChatWidget::new_with_app_event(init));
            app.chat_widget.show_external_writer_thread();
            app.reconnect.offline = offline;
            press(&mut app, &mut tui, &mut server, key.into()).await?;
            assert!(
                app.chat_widget
                    .active_view_is(super::AGENTS_OVERVIEW_VIEW_ID)
            );
            server.shutdown().await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn private_external_writer_keeps_transcript_fork_and_exit_shortcuts() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = start_config_write_test_app_server(&app).await?;
    app.app_server_target = AppServerTarget::InstanceChild;
    let init = app.chatwidget_init_for_forked_or_resumed_thread(
        &mut tui,
        app.config.clone(),
        /*initial_user_message*/ None,
    );
    app.replace_chat_widget(ChatWidget::new_with_app_event(init));
    app.chat_widget.show_external_writer_thread();
    while events.try_recv().is_ok() {}

    press(&mut app, &mut tui, &mut server, KeyCode::F(3).into()).await?;
    assert!(app.overlay.is_some());
    app.overlay = None;
    press(&mut app, &mut tui, &mut server, KeyCode::Char('f').into()).await?;
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::ForkCurrentSession { name: None }))
    );
    app.chat_widget.fork_in_progress = false;
    press(&mut app, &mut tui, &mut server, KeyCode::Char('q').into()).await?;
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::Exit(ExitMode::Immediate)))
    );
    server.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn private_child_agents_keys_do_not_prevent_legacy_vim_escape_recovery() -> Result<()> {
    let (mut app, mut tui, mut server) = chord_app().await?;
    let config: TuiKeymap = toml::from_str(
        "[global]\nopen_agents = ['alt-q', 'alt-z a', 'ctrl-x alt-h']\ntoggle_raw_output = 'ctrl-x r'",
    )?;
    app.keymap = RuntimeKeymap::from_config(&config).expect("valid configured shortcuts");
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    app.chat_widget.toggle_vim_mode_and_notify();
    app.chat_widget.insert_str("abc");
    press(&mut app, &mut tui, &mut server, KeyCode::Char('i').into()).await?;
    for character in ['q', 'z'] {
        let key = KeyEvent::new(KeyCode::Char(character), KeyModifiers::ALT);
        app.app_server_target = AppServerTarget::InstanceChild;
        assert!(app.should_recover_vim_insert_escape(key));
        app.app_server_target = AppServerTarget::Embedded;
        assert!(!app.should_recover_vim_insert_escape(key));
    }
    for (target, recover) in [
        (AppServerTarget::InstanceChild, true),
        (AppServerTarget::Embedded, false),
    ] {
        app.app_server_target = target;
        press(&mut app, &mut tui, &mut server, ctrl('x')).await?;
        assert!(app.key_chord_matcher.is_pending());
        assert_eq!(
            app.should_recover_vim_insert_escape(KeyEvent::new(
                KeyCode::Char('h'),
                KeyModifiers::ALT
            ),),
            recover
        );
        app.cancel_pending_key_chord();
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn completed_global_chords_toggle_output_and_request_external_editor() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;
    let config = toml::from_str(
        "[global]\ntoggle_raw_output = [\"ctrl-x r\", \"pageup\"]\nopen_external_editor = [\"ctrl-x e\"]",
    )?;
    app.keymap = RuntimeKeymap::from_config(&config).expect("valid global chords");
    app.chat_widget.apply_keymap_update(config, &app.keymap);

    for key in [ctrl('x'), KeyCode::Char('r').into()] {
        press(&mut app, &mut tui, &mut app_server, key).await?;
    }
    assert!(app.chat_widget.raw_output_mode());
    press(&mut app, &mut tui, &mut app_server, KeyCode::PageUp.into()).await?;
    assert!(!app.chat_widget.raw_output_mode());
    let config = toml::from_str(
        "[composer]\nsubmit = 'pageup'\n[editor]\nmove_line_start = 'pagedown'\n[global]\nopen_external_editor = 'ctrl-x e'",
    )?;
    app.keymap = RuntimeKeymap::from_config(&config).expect("valid composer and editor bindings");
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    app.chat_widget.apply_external_edit("draft".to_string());
    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyCode::PageDown.into(),
    )
    .await?;
    app.chat_widget.insert_str("X");
    assert_eq!(app.chat_widget.composer_text_with_pending(), "Xdraft");

    for key in [ctrl('x'), KeyCode::Char('e').into()] {
        press(&mut app, &mut tui, &mut app_server, key).await?;
    }
    assert_eq!(
        app.chat_widget.external_editor_state(),
        super::ExternalEditorState::Requested
    );
    Ok(())
}

#[tokio::test]
async fn wrong_second_stroke_passes_through_but_escape_is_consumed() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;

    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    let wrong_second = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    assert_eq!(
        app.route_key_chord_event(&mut tui, wrong_second),
        Some(wrong_second)
    );

    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.route_key_chord_event(&mut tui, escape), None);
    assert!(!app.key_chord_matcher.is_pending());
    assert!(!app.backtrack.primed);
    Ok(())
}

#[tokio::test]
async fn config_editor_chord_preserves_physical_completion_key_until_release() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    let mut config = TuiKeymap::default();
    config.list.accept = Some(KeybindingsSpec::One(KeybindingSpec(
        "enter enter".to_string(),
    )));
    let runtime =
        RuntimeKeymap::from_config(&config).map_err(|error| color_eyre::eyre::eyre!(error))?;
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    app.reconnect.offline = true;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.chat_widget.open_config_panel();
    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyCode::Char('/').into(),
    )
    .await?;
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Paste("terminal title".to_string()),
    )
    .await?;

    for _ in 0..2 {
        press(&mut app, &mut tui, &mut app_server, KeyCode::Enter.into()).await?;
    }
    let handoff = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            crate::app_event::AppEvent::OpenConfigEditor(handoff) => Some(handoff),
            _ => None,
        })
        .expect("config editor handoff");
    assert_eq!(
        handoff.activation_key,
        crate::key_hint::plain(KeyCode::Enter)
    );
    assert!(handoff.active_at().is_some());

    app.chat_widget.open_config_editor(
        handoff,
        crate::config_panel::ResumeCurrentAvailability::Available,
    );
    assert!(
        render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("Configure Terminal Title")
    );
    let repeat = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(repeat))
        .await?;
    let release =
        KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(release))
        .await?;
    for _ in 0..2 {
        press(&mut app, &mut tui, &mut app_server, KeyCode::Enter.into()).await?;
    }
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, crate::app_event::AppEvent::TerminalTitleSetup { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn queued_config_handoff_observes_a_consumed_chord_prefix() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    let mut config = TuiKeymap::default();
    config.list.move_down = Some(KeybindingsSpec::One(KeybindingSpec("ctrl-x j".to_string())));
    let runtime =
        RuntimeKeymap::from_config(&config).map_err(|error| color_eyre::eyre::eyre!(error))?;
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.chat_widget.open_config_panel();
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Paste("terminal title".to_string()),
    )
    .await?;

    press(&mut app, &mut tui, &mut app_server, KeyCode::Enter.into()).await?;
    let handoff = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            crate::app_event::AppEvent::OpenConfigEditor(handoff) => Some(handoff),
            _ => None,
        })
        .expect("config editor handoff");
    assert!(handoff.active_at().is_some());

    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    assert_eq!(handoff.active_at(), None);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_terminal_recovers_vim_escape_before_normal_commands() -> Result<()> {
    for (key, expected) in [
        (KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT), "ab"),
        (
            KeyEvent::new(KeyCode::Char('D'), KeyModifiers::ALT | KeyModifiers::SHIFT),
            "ab",
        ),
        (KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT), "abc"),
    ] {
        let (mut app, mut tui, mut app_server) = chord_app().await?;
        app.chat_widget.toggle_vim_mode_and_notify();
        app.chat_widget.insert_str("abc");
        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyCode::Char('i').into(),
        )
        .await?;

        press(&mut app, &mut tui, &mut app_server, key).await?;

        assert_eq!(app.chat_widget.composer_text_with_pending(), expected);
        assert!(
            !app.chat_widget
                .should_handle_vim_insert_escape(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        );
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_terminal_preserves_default_and_configured_editor_alt_bindings() -> Result<()> {
    for (key, expected) in [
        ('b', "!abc def"),
        ('f', "abc! def"),
        ('d', "! def"),
        ('k', "!"),
    ] {
        let (mut app, mut tui, mut app_server) = chord_app().await?;
        if key == 'k' {
            let mut config = TuiKeymap::default();
            config.editor.kill_line_end =
                Some(KeybindingsSpec::One(KeybindingSpec("alt-k".to_string())));
            let runtime = RuntimeKeymap::from_config(&config)
                .map_err(|error| color_eyre::eyre::eyre!(error))?;
            app.chat_widget.apply_keymap_update(config, &runtime);
            app.keymap = runtime;
        }
        app.chat_widget.toggle_vim_mode_and_notify();
        app.chat_widget.insert_str("abc def");
        let insert = KeyCode::Char('i').into();
        press(&mut app, &mut tui, &mut app_server, insert).await?;
        press(&mut app, &mut tui, &mut app_server, ctrl('a')).await?;
        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT),
        )
        .await?;

        assert!(
            app.chat_widget
                .should_handle_vim_insert_escape(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        );
        app.chat_widget.insert_str("!");
        assert_eq!(app.chat_widget.composer_text_with_pending(), expected);
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_vim_recovers_implicit_navigation_but_not_explicit_back() -> Result<()> {
    let (mut app, mut tui, mut server) = chord_app().await?;
    let id = ThreadId::new();
    app.primary_thread_id = Some(id);
    app.active_thread_id = Some(id);
    app.chat_widget.toggle_vim_mode_and_notify();
    app.chat_widget.insert_str("abc");
    press(&mut app, &mut tui, &mut server, KeyCode::Char('i').into()).await?;
    let back = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT);
    let forward = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT);
    assert!(app.should_recover_vim_insert_escape(back));
    assert!(app.should_recover_vim_insert_escape(forward));
    let config: TuiKeymap = toml::from_str("[global]\nback = 'alt-h'")?;
    app.keymap = RuntimeKeymap::from_config(&config).expect("explicit back");
    app.local_settings.tui.keymap = config.clone();
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    assert!(!app.should_recover_vim_insert_escape(back));
    assert!(app.should_recover_vim_insert_escape(forward));
    press(&mut app, &mut tui, &mut server, back).await?;
    assert_eq!(
        app.navigation.pending,
        Some(crate::app::view_navigation::Direction::Back)
    );
    server.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_terminal_preserves_active_global_alt_shortcuts() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;
    app.chat_widget.toggle_vim_mode_and_notify();
    app.chat_widget.insert_str("abc");
    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyCode::Char('i').into(),
    )
    .await?;

    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT),
    )
    .await?;

    assert!(app.chat_widget.raw_output_mode());
    assert!(
        app.chat_widget
            .should_handle_vim_insert_escape(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_terminal_preserves_configured_composer_alt_shortcuts() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;
    let mut config = TuiKeymap::default();
    config.composer.history_search_previous =
        Some(KeybindingsSpec::One(KeybindingSpec("alt-q".to_string())));
    let runtime =
        RuntimeKeymap::from_config(&config).map_err(|error| color_eyre::eyre::eyre!(error))?;
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    app.chat_widget.toggle_vim_mode_and_notify();
    app.chat_widget.insert_str("abc");
    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyCode::Char('i').into(),
    )
    .await?;

    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT),
    )
    .await?;

    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("reverse-i-search:"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_terminal_preserves_active_alt_chords() -> Result<()> {
    for (binding, prefix, completion) in [
        (
            "alt-q r",
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT),
            KeyCode::Char('r').into(),
        ),
        (
            "ctrl-x alt-h",
            ctrl('x'),
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::ALT),
        ),
    ] {
        let (mut app, mut tui, mut app_server) = chord_app().await?;
        let mut config = TuiKeymap::default();
        config.global.toggle_raw_output =
            Some(KeybindingsSpec::One(KeybindingSpec(binding.to_string())));
        let runtime =
            RuntimeKeymap::from_config(&config).map_err(|error| color_eyre::eyre::eyre!(error))?;
        app.chat_widget.apply_keymap_update(config, &runtime);
        app.keymap = runtime;
        app.chat_widget.toggle_vim_mode_and_notify();
        app.chat_widget.insert_str("abc");
        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyCode::Char('i').into(),
        )
        .await?;

        press(&mut app, &mut tui, &mut app_server, prefix).await?;
        assert!(app.key_chord_matcher.is_pending());
        press(&mut app, &mut tui, &mut app_server, completion).await?;

        assert!(app.chat_widget.raw_output_mode());
        assert!(!app.key_chord_matcher.is_pending());
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_terminal_preserves_image_paste_without_reading_clipboard() -> Result<()> {
    for mode in ['i', 'R'] {
        let (mut app, mut tui, mut app_server) = chord_app().await?;
        app.chat_widget.toggle_vim_mode_and_notify();
        app.chat_widget.insert_str("abc");
        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyCode::Char(mode).into(),
        )
        .await?;
        for key in [
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT),
            KeyEvent::new(KeyCode::Char('V'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        ] {
            assert!(!app.should_recover_vim_insert_escape(key));
        }
        assert!(app.should_recover_vim_insert_escape(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::ALT,
        )));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn legacy_terminal_preserves_agent_shortcuts_without_editor_word_bindings() -> Result<()> {
    for mode in ['i', 'R'] {
        let (mut app, mut tui, mut app_server) = chord_app().await?;
        let mut config = TuiKeymap::default();
        config.editor.move_word_left = Some(KeybindingsSpec::Many(vec![]));
        config.editor.move_word_right = Some(KeybindingsSpec::Many(vec![]));
        let runtime =
            RuntimeKeymap::from_config(&config).map_err(|error| color_eyre::eyre::eyre!(error))?;
        app.chat_widget.apply_keymap_update(config, &runtime);
        app.keymap = runtime;
        app.chat_widget.toggle_vim_mode_and_notify();
        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyCode::Char(mode).into(),
        )
        .await?;

        for key in ['b', 'f'] {
            let event = KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT);
            assert!(!app.should_recover_vim_insert_escape(event));
        }
        app.chat_widget.insert_str("abc");
        for key in ['b', 'f'] {
            let event = KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT);
            assert!(app.should_recover_vim_insert_escape(event));
        }
    }
    Ok(())
}

#[tokio::test]
async fn vim_escape_recovery_preserves_enhanced_terminals_and_altgr() -> Result<()> {
    for (enhanced_keys_supported, modifiers) in [
        (true, KeyModifiers::ALT),
        (false, KeyModifiers::ALT | KeyModifiers::CONTROL),
    ] {
        let (mut app, mut tui, mut app_server) = chord_app().await?;
        app.enhanced_keys_supported = enhanced_keys_supported;
        app.chat_widget.toggle_vim_mode_and_notify();
        app.chat_widget.insert_str("abc");
        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyCode::Char('i').into(),
        )
        .await?;

        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyEvent::new(KeyCode::Char('x'), modifiers),
        )
        .await?;

        assert!(
            app.chat_widget
                .should_handle_vim_insert_escape(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        );
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn recovered_vim_escape_cancels_a_pending_key_chord_first() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;
    app.chat_widget.toggle_vim_mode_and_notify();
    app.chat_widget.insert_str("abc");
    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyCode::Char('i').into(),
    )
    .await?;
    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    assert!(app.key_chord_matcher.is_pending());

    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT),
    )
    .await?;

    assert!(!app.key_chord_matcher.is_pending());
    press(&mut app, &mut tui, &mut app_server, KeyCode::Left.into()).await?;
    assert_eq!(app.chat_widget.composer_text_with_pending(), "abcx");
    assert!(
        app.chat_widget
            .should_handle_vim_insert_escape(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
    );
    Ok(())
}

#[tokio::test]
async fn physical_dispatch_band_events_are_dropped() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;
    let (code, modifiers) = app
        .keymap
        .app
        .open_transcript
        .last()
        .expect("configured chord appends a dispatch token")
        .parts();

    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyEvent::new(code, modifiers),
    )
    .await?;

    assert!(app.overlay.is_none());
    Ok(())
}

#[tokio::test]
async fn physical_chords_route_list_and_mixed_request_input_modals() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;
    app.chat_widget.show_selection_view(SelectionViewParams {
        view_id: Some("list"),
        items: ["First", "Second"]
            .into_iter()
            .map(|name| SelectionItem {
                name: name.to_string(),
                dismiss_on_select: true,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    });
    assert_eq!(
        app.chat_widget.selected_index_for_present_view("list"),
        Some(0)
    );

    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    assert!(app.key_chord_matcher.is_pending());
    assert_eq!(
        app.chat_widget.selected_index_for_present_view("list"),
        Some(0)
    );
    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyCode::Char('j').into(),
    )
    .await?;
    assert_eq!(
        app.chat_widget.selected_index_for_present_view("list"),
        Some(1)
    );

    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    press(&mut app, &mut tui, &mut app_server, KeyCode::Enter.into()).await?;
    assert_eq!(
        app.chat_widget.selected_index_for_present_view("list"),
        None
    );

    app.chat_widget
        .handle_request_user_input_now(crate::bottom_pane::UserInputRequest {
            thread_id: codex_protocol::ThreadId::new(),
            request_id: codex_app_server_protocol::RequestId::Integer(1),
            questions: vec![ToolRequestUserInputQuestion {
                id: "choice".to_string(),
                header: "Pick one".to_string(),
                question: "Choose an option.".to_string(),
                is_other: false,
                is_secret: false,
                options: Some(
                    ["First", "Second"]
                        .into_iter()
                        .map(|label| ToolRequestUserInputOption {
                            label: label.to_string(),
                            description: label.to_string(),
                        })
                        .collect(),
                ),
            }],
            is_blocking: true,
        });
    let contexts = app.chat_widget.keymap_contexts();
    assert!(contexts.contains(KeymapContext::Chat));
    assert!(contexts.contains(KeymapContext::List));
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("› 1. First"));

    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    assert!(app.key_chord_matcher.is_pending());
    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyCode::Char('j').into(),
    )
    .await?;
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("› 2. Second"));

    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    press(&mut app, &mut tui, &mut app_server, ctrl('u')).await?;
    assert!(app.chat_widget.can_launch_external_editor());
    Ok(())
}

#[tokio::test]
async fn dashboard_chord_hint_survives_refresh_and_clears_on_cancel() -> Result<()> {
    let mut app = make_test_app().await;
    app.agents_overview
        .view_state
        .lock()
        .unwrap()
        .server_version_notice = Some("Older server".into());
    app.keymap =
        RuntimeKeymap::from_config(&toml::from_str("[agents]\nnew_task = [\"ctrl-x n\"]")?)
            .unwrap();
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let view = app.agents_overview_view(Vec::new(), /*selected_thread_id*/ None);
    app.chat_widget.show_bottom_pane_view(Box::new(view));
    let before = render_bottom_popup(&app.chat_widget, /*width*/ 80);
    assert_eq!(app.route_key_chord_event(&mut tui, ctrl('x')), None);
    let _ = app.agents_overview_view(Vec::new(), /*selected_thread_id*/ None);
    insta::assert_snapshot!(
        render_bottom_popup(&app.chat_widget, /*width*/ 80).lines().last().unwrap(),
        @"  ⌃x then  n new task  esc cancel"
    );
    assert_eq!(
        app.route_key_chord_event(&mut tui, KeyCode::Esc.into()),
        None
    );
    assert_eq!(render_bottom_popup(&app.chat_widget, /*width*/ 80), before);
    Ok(())
}

#[tokio::test]
async fn command_center_chords_do_not_capture_search_text() -> Result<()> {
    let mut app = make_test_app().await;
    app.keymap = RuntimeKeymap::from_config(&toml::from_str(
        "[agents]\nnew_task = 'n n'\n[ list ]\naccept = 'ctrl-x enter'",
    )?)
    .unwrap();
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let view = app.agents_overview_view(Vec::new(), /*selected_thread_id*/ None);
    app.chat_widget.show_bottom_pane_view(Box::new(view));
    app.chat_widget.handle_key_event(KeyCode::Char('/').into());
    for key in "new".chars() {
        let event = KeyCode::Char(key).into();
        assert_eq!(app.route_key_chord_event(&mut tui, event), Some(event));
        app.chat_widget.handle_key_event(event);
    }
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("Search › new"));
    assert_eq!(app.route_key_chord_event(&mut tui, ctrl('x')), None);
    assert!(app.key_chord_matcher.is_pending());
    app.route_key_chord_event(&mut tui, KeyCode::Esc.into());
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    assert_eq!(
        app.route_key_chord_event(&mut tui, KeyCode::Char('n').into()),
        None
    );
    assert!(app.key_chord_matcher.is_pending());
    Ok(())
}

#[tokio::test]
async fn preset_menu_consumes_cancel_and_new_preset_keys() -> Result<()> {
    let mut app = make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.chat_widget.handle_thread_session(test_thread_session(
        ThreadId::new(),
        app.config.cwd.to_path_buf(),
    ));

    app.chat_widget.open_quick_dial_menu();
    assert_eq!(
        app.route_key_chord_event(&mut tui, KeyCode::Esc.into()),
        None
    );

    app.chat_widget.open_quick_dial_menu();
    assert_eq!(
        app.route_key_chord_event(&mut tui, KeyCode::Char('n').into()),
        None
    );
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("New preset"));
    Ok(())
}

fn committed_activity() -> std::sync::Arc<dyn crate::history_cell::HistoryCell> {
    let mut activity = crate::exec_cell::new_active_exec_command(
        "activity".into(),
        vec!["echo visible\necho concealed".into()],
        Vec::new(),
        codex_app_server_protocol::CommandExecutionSource::Agent,
        /*interaction_input*/ None,
        /*animations_enabled*/ false,
    );
    assert!(activity.complete_call(
        "activity",
        crate::exec_cell::CommandOutput::new(
            /*exit_code*/ 0,
            "hidden output\nsecond\nthird\nlast output".into(),
        ),
        std::time::Duration::ZERO,
    ));
    std::sync::Arc::new(activity)
}

#[tokio::test]
async fn activity_shortcuts_inspect_committed_details_and_return_to_the_draft() -> Result<()> {
    use crate::app::test_support::buffer_text;
    use crate::app::test_support::user_cell;
    use crate::custom_terminal::test_support::last_rendered_buffer;
    use crate::pager_overlay::Overlay;

    let mut app = make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    app.transcript_cells = vec![user_cell("previous prompt"), committed_activity()];
    app.chat_widget.apply_external_edit("draft".to_string());

    enum Entry {
        Default,
        Remapped,
        Detailed,
        Browsing,
    }
    for entry in [
        Entry::Default,
        Entry::Remapped,
        Entry::Detailed,
        Entry::Browsing,
    ] {
        if matches!(entry, Entry::Remapped) {
            let config: TuiKeymap = toml::from_str(
                "[global]\nfocus_activity = 'ctrl-x t'\n[list]\naccept = 'ctrl-x enter'",
            )?;
            app.keymap = RuntimeKeymap::from_config(&config).expect("valid activity chords");
            app.chat_widget.apply_keymap_update(config, &app.keymap);
        }
        if matches!(entry, Entry::Detailed | Entry::Browsing) {
            press(&mut app, &mut tui, &mut app_server, ctrl('t')).await?;
            assert!(
                matches!(&app.overlay, Some(Overlay::Transcript(overlay)) if overlay.is_detailed())
            );
        }
        if matches!(entry, Entry::Browsing) {
            press(&mut app, &mut tui, &mut app_server, KeyCode::Esc.into()).await?;
        }
        if matches!(entry, Entry::Default) {
            press(&mut app, &mut tui, &mut app_server, KeyCode::F(4).into()).await?;
        } else {
            press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
            press(
                &mut app,
                &mut tui,
                &mut app_server,
                KeyCode::Char('t').into(),
            )
            .await?;
        }
        assert_eq!(
            app.backtrack.overlay_preview_active,
            matches!(entry, Entry::Browsing)
        );
        app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
            .await?;
        let preview = buffer_text(last_rendered_buffer(&tui.terminal));
        let details = if matches!(entry, Entry::Default) {
            "enter details · esc back"
        } else {
            "⌃x enter details · esc back"
        };
        assert!(preview.contains(details), "{preview}");
        assert!(
            preview.contains("last output") && preview.contains("+ 1 line"),
            "{preview}"
        );
        assert!(
            !preview.contains("to expand") && !preview.contains("hidden output"),
            "{preview}"
        );
        assert!(!preview.contains("concealed"), "{preview}");
        if !matches!(entry, Entry::Default) {
            press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
        }
        press(&mut app, &mut tui, &mut app_server, KeyCode::Enter.into()).await?;
        app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
            .await?;
        let expanded = buffer_text(last_rendered_buffer(&tui.terminal));
        assert!(expanded.contains("concealed"), "{expanded}");
        assert!(expanded.contains("hidden output"), "{expanded}");
        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyCode::Char('q').into(),
        )
        .await?;
        assert!(app.overlay.is_none());
        assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
    }
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn focused_activity_bindings_precede_passive_find_and_keep_the_match() -> Result<()> {
    use crate::app::test_support::buffer_text;
    use crate::app::test_support::user_cell;
    use crate::custom_terminal::test_support::last_rendered_buffer;
    use ratatui::style::Modifier;

    let mut app = make_test_app().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    app.transcript_cells = vec![committed_activity(), user_cell("needle")];
    app.chat_widget.apply_external_edit("draft".to_string());
    for (binding, hint, keys) in [
        (
            "ctrl-x enter",
            "⌃x enter details",
            vec![ctrl('x'), KeyCode::Enter.into()],
        ),
        (
            "enter j",
            "enter j details",
            vec![KeyCode::Enter.into(), KeyCode::Char('j').into()],
        ),
        ("f3", "f3 details", vec![KeyCode::F(3).into()]),
    ] {
        let config: TuiKeymap = toml::from_str(&format!(
            "[global]\nfocus_activity = 'ctrl-x t'\n[list]\naccept = '{binding}'"
        ))?;
        app.keymap = RuntimeKeymap::from_config(&config).expect("valid activity bindings");
        app.chat_widget.apply_keymap_update(config, &app.keymap);
        let focus = [ctrl('x'), KeyCode::Char('t').into()];
        for key in focus {
            press(&mut app, &mut tui, &mut app_server, key).await?;
        }
        for event in [
            TuiEvent::Key(KeyCode::Char('/').into()),
            TuiEvent::Paste("needle".into()),
            TuiEvent::Draw,
            TuiEvent::Key(KeyCode::Enter.into()),
            TuiEvent::Draw,
        ] {
            app.handle_tui_event(&mut tui, &mut app_server, event)
                .await?;
        }
        let accepted = buffer_text(last_rendered_buffer(&tui.terminal));
        assert!(
            accepted.contains("Find ·") && accepted.contains("esc latest"),
            "{accepted}"
        );
        for key in focus {
            press(&mut app, &mut tui, &mut app_server, key).await?;
        }
        app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
            .await?;
        let preview = buffer_text(last_rendered_buffer(&tui.terminal));
        assert!(
            preview.contains(hint) && !preview.contains("hidden output"),
            "{preview}"
        );
        for key in keys {
            press(&mut app, &mut tui, &mut app_server, key).await?;
        }
        app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
            .await?;
        let buffer = last_rendered_buffer(&tui.terminal);
        let expanded = buffer_text(buffer);
        assert!(
            expanded.contains("hidden output") && expanded.contains(hint),
            "{expanded}"
        );
        let highlighted = buffer
            .content()
            .iter()
            .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(highlighted.contains("needle"), "{expanded}");
        press(&mut app, &mut tui, &mut app_server, ctrl('t')).await?;
        assert!(app.overlay.is_none());
        assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
    }
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn transcript_fixed_keys_take_precedence_over_pager_chord_prefixes() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;
    app.keymap = RuntimeKeymap::from_config(&serde_json::from_value(serde_json::json!({
        "global": {
            "copy": ["ctrl-x ctrl-u"],
            "find_transcript": ["ctrl-space f"]
        },
        "pager": {
            "scroll_up": ["ctrl-space x", "ctrl-home x", "ctrl-end x"],
            "close_transcript": ["ctrl-x ctrl-u"]
        }
    }))?)
    .expect("valid pager chords");
    app.chat_widget.insert_str("draft");
    app.open_transcript_overlay(&mut tui);
    for code in [KeyCode::Home, KeyCode::End, KeyCode::Char(' ')] {
        let key = KeyEvent::new(code, KeyModifiers::CONTROL);
        assert_eq!(app.route_key_chord_event(&mut tui, key), Some(key));
        assert!(!app.key_chord_matcher.is_pending());
    }
    if let Some(crate::pager_overlay::Overlay::Transcript(overlay)) = &mut app.overlay {
        overlay.begin_select_mode();
        let fixed = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL);
        assert_eq!(app.route_key_chord_event(&mut tui, fixed), Some(fixed));
        assert!(!app.key_chord_matcher.is_pending());
        press(
            &mut app,
            &mut tui,
            &mut app_server,
            KeyCode::Char('q').into(),
        )
        .await?;
    }
    press(&mut app, &mut tui, &mut app_server, ctrl('x')).await?;
    press(&mut app, &mut tui, &mut app_server, ctrl('u')).await?;
    assert!(app.overlay.is_none());
    assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
    let f6 = KeyEvent::from(KeyCode::F(6));
    for (binding, keys) in [
        ("f6", vec![f6]),
        ("f6 ctrl-u", vec![f6, ctrl('u')]),
        ("ctrl-x f6", vec![ctrl('x'), f6]),
    ] {
        app.keymap = RuntimeKeymap::from_config(&toml::from_str(&format!(
            "[pager]\nclose_transcript = '{binding}'\n[global]\nopen_external_editor = '{binding}'"
        ))?)
        .expect("valid close binding");
        app.open_transcript_overlay(&mut tui);
        for key in &keys {
            press(&mut app, &mut tui, &mut app_server, *key).await?;
        }
        assert!(app.overlay.is_none());
        assert_eq!(app.chat_widget.composer_text_with_pending(), "draft");
        for key in keys {
            press(&mut app, &mut tui, &mut app_server, key).await?;
        }
        assert_eq!(
            app.chat_widget.external_editor_state(),
            crate::chatwidget::ExternalEditorState::Requested
        );
        app.reset_external_editor_state(&mut tui);
    }
    for voice in ["f9", "f9 v"] {
        app.keymap = RuntimeKeymap::from_config(&toml::from_str(&format!(
            "[chat]\ntoggle_voice = '{voice}'\n[pager]\nclose_transcript = 'f9'"
        ))?)
        .unwrap();
        app.open_transcript_overlay(&mut tui);
        press(&mut app, &mut tui, &mut app_server, KeyCode::F(9).into()).await?;
        assert!(app.overlay.is_none());
        assert!(!app.key_chord_matcher.is_pending());
    }
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn selection_after_live_commit_uses_the_refreshed_frame() -> Result<()> {
    let (mut app, mut tui, mut app_server) = chord_app().await?;
    let config: TuiKeymap = toml::from_str(
        "[global]\ntoggle_side_conversation = []\nfind_transcript = 'ctrl-7 j'\n[pager]\nscroll_down = 'ctrl-7 j'",
    )?;
    let runtime =
        RuntimeKeymap::from_config(&config).map_err(|error| color_eyre::eyre::eyre!(error))?;
    app.chat_widget.apply_keymap_update(config, &runtime);
    app.keymap = runtime;
    let area = ratatui::layout::Rect::new(
        /*x*/ 0, /*y*/ 0, /*width*/ 40, /*height*/ 12,
    );
    let mut overlay =
        crate::pager_overlay::TranscriptOverlay::new(Vec::new(), app.keymap.pager.clone());
    overlay.sync_live_tail(
        /*width*/ 40,
        /*key*/ None,
        |_| Some(vec!["committed output".into()]),
    );
    overlay.render(area, &mut ratatui::buffer::Buffer::empty(area));
    overlay.insert_cell(std::sync::Arc::new(
        crate::history_cell::PlainHistoryCell::new(vec!["committed output".into()]),
    ));
    overlay.begin_select_mode();
    app.overlay = Some(crate::pager_overlay::Overlay::Transcript(overlay));
    // The active cell has completed, but no Draw has reached the overlay yet.
    assert!(matches!(
        &app.overlay,
        Some(crate::pager_overlay::Overlay::Transcript(overlay)) if overlay.is_select_mode()
    ));
    press(&mut app, &mut tui, &mut app_server, ctrl('/')).await?;
    assert!(app.key_chord_matcher.is_pending());
    let repeat = KeyEvent::new_with_kind(
        KeyCode::Char('/'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    press(&mut app, &mut tui, &mut app_server, repeat).await?;
    assert!(app.key_chord_matcher.is_pending());
    press(
        &mut app,
        &mut tui,
        &mut app_server,
        KeyCode::Char('j').into(),
    )
    .await?;
    let Some(crate::pager_overlay::Overlay::Transcript(overlay)) = &mut app.overlay else {
        panic!("overlay closed")
    };
    assert!(overlay.has_active_interaction() && !overlay.is_search_editing());
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    overlay.render(area, &mut buffer);
    let text = buffer
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect::<String>();
    assert_eq!(text.matches("committed output").count(), 1);
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
    )
    .await?;
    set_active_cell(
        &mut app.chat_widget,
        Box::new(crate::history_cell::StreamingAgentTailCell::new(
            vec!["live continuation wraps at the resized width".into()],
            /*is_first_line*/ false,
        )),
    );
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Resize(ratatui::layout::Size::new(
            /*width*/ 20, /*height*/ 12,
        )),
    )
    .await?;
    app.close_transcript_overlay(&mut tui);
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn key_capture_receives_voice_shortcut_and_chord_prefix() -> Result<()> {
    let (mut app, mut rx, _op_rx) = super::make_test_app_with_channels().await;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    for config in ["", "[chat]\ntoggle_voice = 'f8 v'"] {
        app.keymap = RuntimeKeymap::from_config(&toml::from_str(config)?).unwrap();
        app.chat_widget.open_keymap_capture(
            "composer".into(),
            "submit".into(),
            crate::app_event::KeymapEditIntent::ReplaceAll,
            crate::app_event::KeymapCaptureMode::SingleKey,
            &app.keymap,
        );
        press(&mut app, &mut tui, &mut app_server, KeyCode::F(8).into()).await?;
        assert!(
            matches!(rx.try_recv()?, crate::app_event::AppEvent::KeymapCaptured { key: captured, .. } if captured == "f8")
        );
    }
    app_server.shutdown().await?;
    Ok(())
}
