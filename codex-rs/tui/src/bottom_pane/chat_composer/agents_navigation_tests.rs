use super::tests::new_test_composer;
use super::tests::snapshot_composer_state_with_width;
use super::tests::type_chars_humanlike;
use super::*;
use assert_matches::assert_matches;
use pretty_assertions::assert_eq;

#[test]
fn parent_owned_thread_allows_local_commands() {
    for (command, expected) in [
        ("/agents", SlashCommand::Agents),
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        ("/viewers", SlashCommand::Viewers),
        ("/subagents", SlashCommand::MultiAgents),
        ("/side", SlashCommand::Side),
        ("/btw", SlashCommand::Btw),
        ("/diff ", SlashCommand::Diff),
        ("/daemon", SlashCommand::Daemon),
        ("/warnings", SlashCommand::Warnings),
    ] {
        let (mut composer, _rx) = new_test_composer();
        composer.set_parent_owned_thread();
        composer.set_text_content(command.to_string(), Vec::new(), Vec::new());

        assert_eq!(
            composer.handle_submission(/*should_queue*/ false).0,
            InputResult::Command(expected)
        );
    }

    for (command, args) in [
        (SlashCommand::Title, "model"),
        (SlashCommand::Statusline, "model --no-colors"),
    ] {
        let (mut composer, _rx) = new_test_composer();
        composer.set_parent_owned_thread();
        let name = command.command();
        composer.set_text_content(format!("/{name} {args}"), Vec::new(), Vec::new());

        assert_eq!(
            composer.handle_key_event(KeyCode::Enter.into()).0,
            InputResult::CommandWithArgs(command, args.into(), Vec::new())
        );
    }
}

#[test]
fn parent_owned_thread_allows_safe_command_selected_from_prefix() {
    let (mut composer, _rx) = new_test_composer();
    composer.set_parent_owned_thread();
    type_chars_humanlike(&mut composer, &['/', 'a', 'g']);

    let result = composer
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .0;

    assert_eq!(result, InputResult::Command(SlashCommand::Agents));
}

#[test]
fn agents_visibility_refreshes_open_popup_and_preserves_subagents() {
    let (mut composer, _rx) = new_test_composer();
    let popup_items = |composer: &ChatComposer| match &composer.popups.active {
        ActivePopup::Command(popup) => popup.filtered_items(),
        _ => Vec::new(),
    };
    composer.set_text_content("/".to_string(), Vec::new(), Vec::new());
    assert!(popup_items(&composer).contains(&CommandItem::Builtin(SlashCommand::Agents)));
    assert!(popup_items(&composer).contains(&CommandItem::Builtin(SlashCommand::MultiAgents)));

    composer.set_agents_command_hidden(true);
    assert!(!popup_items(&composer).contains(&CommandItem::Builtin(SlashCommand::Agents)));
    assert!(popup_items(&composer).contains(&CommandItem::Builtin(SlashCommand::MultiAgents)));

    composer.set_text_content("/ag".to_string(), Vec::new(), Vec::new());
    assert!(!popup_items(&composer).contains(&CommandItem::Builtin(SlashCommand::Agents)));
    composer.set_text_content("/sub".to_string(), Vec::new(), Vec::new());
    assert!(popup_items(&composer).contains(&CommandItem::Builtin(SlashCommand::MultiAgents)));

    composer.set_text_content("/".to_string(), Vec::new(), Vec::new());
    composer.set_agents_command_hidden(false);
    assert!(popup_items(&composer).contains(&CommandItem::Builtin(SlashCommand::Agents)));
}

#[test]
fn hidden_agents_command_remains_dispatchable_and_queueable() {
    for queued in [false, true] {
        let (mut composer, _rx) = new_test_composer();
        composer.set_agents_command_hidden(true);
        composer.set_task_running(queued);
        composer.set_text_content("/agents".to_string(), Vec::new(), Vec::new());
        let key = if queued { KeyCode::Tab } else { KeyCode::Enter };
        let result = composer.handle_key_event(key.into()).0;
        if queued {
            assert_matches!(
                result,
                InputResult::Queued { text, action: QueuedInputAction::ParseSlash, .. } if text == "/agents"
            );
        } else {
            assert_eq!(result, InputResult::Command(SlashCommand::Agents));
        }
    }
}

#[test]
fn left_navigation_and_hint_follow_effective_target_capability() {
    let endpoint = crate::resolve_remote_addr("ws://127.0.0.1:4500").unwrap();
    for (target, expected) in [
        (crate::AppServerTarget::Embedded, true),
        (crate::AppServerTarget::InstanceChild, false),
        (
            crate::AppServerTarget::LocalDaemon {
                endpoint: endpoint.clone(),
                allow_embedded_fallback: true,
            },
            true,
        ),
        (crate::AppServerTarget::Remote { endpoint }, true),
    ] {
        let (mut composer, mut events) = new_test_composer();
        composer.command_center_enabled = target.supports_command_center();
        assert_eq!(composer.agents_navigation_key_available(), expected);
        assert_eq!(composer.footer_props().key_hints.agents.is_some(), expected);
        composer.handle_key_event(KeyCode::Left.into());
        assert_eq!(
            matches!(events.try_recv(), Ok(AppEvent::OpenAgentsOverview)),
            expected,
            "{target:?}"
        );
    }
}

#[test]
fn left_navigates_only_from_an_empty_prompt() {
    let (mut composer, mut events) = new_test_composer();
    composer.command_center_enabled = true;
    composer.insert_str("ab");
    composer.handle_key_event(KeyCode::Left.into());
    composer.insert_str("!");
    assert_eq!(composer.current_text(), "a!b");
    assert!(events.try_recv().is_err());

    composer.clear_for_ctrl_c();
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        composer.handle_key_event(KeyEvent::new_with_kind(
            KeyCode::Left,
            KeyModifiers::NONE,
            kind,
        ));
    }
    assert!(events.try_recv().is_err());
    composer.handle_key_event(KeyCode::Left.into());
    assert_matches!(events.try_recv(), Ok(AppEvent::OpenAgentsOverview));
}

#[test]
fn left_respects_attachments_pastes_and_other_input_surfaces() {
    let setups: [fn(&mut ChatComposer); 4] = [
        |composer| composer.config = ChatComposerConfig::plain_text(),
        |composer| composer.set_remote_image_urls(vec!["https://example.com/image.png".into()]),
        |composer| {
            composer.handle_key_event(KeyCode::Char('x').into());
        },
        |composer| {
            composer.handle_key_event(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        },
    ];
    for setup in setups {
        let (mut composer, mut events) = new_test_composer();
        composer.command_center_enabled = true;
        setup(&mut composer);
        composer.handle_key_event(KeyCode::Left.into());
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, AppEvent::OpenAgentsOverview))
        );
    }
}

#[test]
fn agents_navigation_hint_snapshots() {
    for name in [
        "agents_navigation_enabled",
        "agents_navigation_help",
        "agents_navigation_status",
    ] {
        snapshot_composer_state_with_width(
            name,
            /*width*/ 80,
            /*enhanced_keys_supported*/ false,
            |composer| {
                composer.command_center_enabled = true;
                match name {
                    "agents_navigation_help" => {
                        composer.handle_key_event(KeyCode::Char('?').into());
                    }
                    "agents_navigation_status" => {
                        composer.set_status_line_enabled(/*enabled*/ true);
                        composer.set_status_line(Some(Line::from("model · project").into()));
                    }
                    _ => {}
                }
            },
        );
    }
}

#[test]
fn left_respects_editor_and_vim_history_remaps() {
    use codex_config::types::KeybindingSpec;
    use codex_config::types::KeybindingsSpec;
    use codex_config::types::TuiKeymap;

    for vim in [false, true] {
        let (mut composer, mut events) = new_test_composer();
        composer.command_center_enabled = true;
        composer.insert_str("previous");
        composer.handle_key_event(KeyCode::Enter.into());
        let mut config = TuiKeymap::default();
        if vim {
            config.vim_normal.move_left = Some(KeybindingsSpec::One(KeybindingSpec("h".into())));
            config.vim_normal.move_up = Some(KeybindingsSpec::One(KeybindingSpec("left".into())));
        } else {
            config.editor.move_left = Some(KeybindingsSpec::One(KeybindingSpec("ctrl-b".into())));
            config.editor.move_up = Some(KeybindingsSpec::One(KeybindingSpec("left".into())));
        }
        composer.set_keymap_bindings(&RuntimeKeymap::from_config(&config).unwrap());
        composer.set_vim_enabled(vim);
        assert!(composer.footer_props().key_hints.agents.is_none());
        composer.handle_key_event(KeyCode::Left.into());
        assert_eq!(composer.current_text(), "previous");
        assert!(events.try_recv().is_err());
    }
}
