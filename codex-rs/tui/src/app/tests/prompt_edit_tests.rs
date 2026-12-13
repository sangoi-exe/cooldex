use super::*;
use crate::legacy_core::config::Config;
use codex_protocol::items::AgentMessageContent;
use codex_protocol::items::AgentMessageItem;
use codex_protocol::items::TurnItem;
use codex_protocol::items::UserMessageItem;
use codex_protocol::models::ImageReference;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::user_input::TextElement;
use codex_protocol::user_input::UserInput;
use pretty_assertions::assert_eq;

pub(super) async fn append_item(
    path: &Path,
    thread_id: ThreadId,
    turn_id: &str,
    item: TurnItem,
) -> Result<()> {
    codex_rollout::append_rollout_item_to_path(
        path,
        &RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
            content_token_count: None,
            thread_id,
            turn_id: turn_id.to_string(),
            item,
            started_at_ms: None,
            completed_at_ms: 0,
        })),
    )
    .await?;
    Ok(())
}

pub(super) async fn append_turn_start(path: &Path, turn_id: &str) -> Result<()> {
    codex_rollout::append_rollout_item_to_path(
        path,
        &RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
            turn_attribution: None,
            turn_id: turn_id.to_string(),
            root_turn_id: None,
            trace_id: None,
            started_at: None,
            model_context_window: None,
            collaboration_mode_kind: ModeKind::default(),
        })),
    )
    .await?;
    Ok(())
}

pub(super) async fn append_turn_complete(path: &Path, turn_id: &str) -> Result<()> {
    codex_rollout::append_rollout_item_to_path(
        path,
        &RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
            root_turn_id: None,
            turn_id: turn_id.to_string(),
            last_agent_message: None,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        })),
    )
    .await?;
    Ok(())
}

pub(super) async fn append_checkpoint(path: &Path) -> Result<()> {
    codex_rollout::append_rollout_item_to_path(
        path,
        &RolloutItem::Compacted(Box::new(codex_rollout::CompactedItem {
            message: String::new(),
            replacement_history: Some(Vec::new()),
            retained_context: None,
            guardian_history: None,
            mcp_resource_origins: None,
            window_number: None,
            first_window_id: None,
            previous_window_id: None,
            window_id: None,
            post_compact_recovery: None,
            compaction_response_id: None,
            latest_token_usage_record: None,
            resume_metadata: None,
        })),
    )
    .await?;
    Ok(())
}

pub(super) async fn create_prompt_edit_rollout(
    config: &Config,
    turns: &[(&str, &str, bool, bool, Option<&str>, &[TextElement])],
    late_reasoning_after: Option<&str>,
) -> Result<(ThreadId, PathBuf)> {
    let filename_ts = "2025-01-05T12-00-00";
    let id = app_test_support::create_fake_paginated_rollout(
        config.codex_home.as_path(),
        filename_ts,
        "2025-01-05T12:00:00Z",
        "unused preview",
        Some(config.model_provider_id.as_str()),
        /*git_info*/ None,
    )
    .expect("materialized rollout should be created");
    let path = app_test_support::rollout_path(config.codex_home.as_path(), filename_ts, &id);
    let session_meta = std::fs::read_to_string(&path)?
        .lines()
        .next()
        .expect("fake rollout should have session metadata")
        .to_string();
    std::fs::write(&path, format!("{session_meta}\n"))?;
    let thread_id = ThreadId::from_string(&id)?;
    for &(turn_id, message, images, checkpoint, answer, text_elements) in turns {
        let mut content = vec![UserInput::Text {
            text: message.to_string(),
            text_elements: text_elements.to_vec(),
        }];
        if images {
            content.push(UserInput::Image {
                image: ImageReference::Inline {
                    image_url: "https://example.com/backtrack.png".to_string(),
                },
                detail: None,
            });
            content.push(UserInput::LocalImage {
                path: PathBuf::from("/tmp/fake-image.png"),
                detail: None,
            });
        }
        append_turn_start(&path, turn_id).await?;
        if checkpoint {
            append_checkpoint(&path).await?;
        }
        append_item(
            &path,
            thread_id,
            turn_id,
            TurnItem::UserMessage(UserMessageItem {
                id: format!("user-{turn_id}"),
                client_id: None,
                content,
            }),
        )
        .await?;
        if let Some(answer) = answer {
            append_item(
                &path,
                thread_id,
                turn_id,
                TurnItem::AgentMessage(AgentMessageItem {
                    id: format!("answer-{turn_id}"),
                    content: vec![AgentMessageContent::Text {
                        text: answer.to_string(),
                    }],
                    phase: None,
                    memory_citation: None,
                    delivery: None,
                    questions: None,
                }),
            )
            .await?;
        }
        append_turn_complete(&path, turn_id).await?;
        if late_reasoning_after == Some(turn_id) {
            append_item(
                &path,
                thread_id,
                "turn-0",
                TurnItem::Reasoning(codex_protocol::items::ReasoningItem {
                    id: "late-result".into(),
                    summary_text: Vec::new(),
                    raw_content: Vec::new(),
                }),
            )
            .await?;
        }
    }
    Ok((thread_id, path))
}

pub(super) async fn prompt_edit_reverts_earlier_and_first_visible_prompts_in_place_scenario()
-> Result<String> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let config = app.chat_widget.config_ref().clone();
    let (source_thread_id, _) = create_prompt_edit_rollout(
        &config,
        &[
            ("turn-0", "older prompt", false, false, None, &[]),
            ("turn-1", "retained prompt", false, false, None, &[]),
            (
                "turn-2",
                "selected prompt [Image #1]",
                true,
                false,
                None,
                &[],
            ),
            (
                "turn-3",
                "selected prompt [Image #1]",
                true,
                false,
                None,
                &[],
            ),
        ],
        Some("turn-3"),
    )
    .await?;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    // Bound fixture hydration independently from the owned viewport exercised below.
    // Inline hydration's row cap leaves the oldest prompt on an unloaded page.
    let mut local_settings = crate::local_settings::LocalSettings::from(&config);
    local_settings.transcript_mode = crate::transcript_mode::TranscriptMode::Terminal;
    local_settings.tui.alternate_screen = codex_config::types::AltScreenMode::Never;
    local_settings.tui.terminal_resize_reflow_max_rows = Some(3);
    let started = app_server
        .resume_thread(
            &local_settings,
            config.clone(),
            source_thread_id,
            crate::app_server_session::ResumeModelSettings::OverrideFromCurrentConfig,
        )
        .await?;
    assert!(app_server.has_older_history(source_thread_id));
    assert_eq!(
        started.turns[0]
            .items
            .iter()
            .map(ThreadItem::id)
            .collect::<Vec<_>>(),
        vec!["late-result"]
    );
    assert!(started.turns[1].items.is_empty());
    let selected_turn = started.turns[3].clone();
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.scrollback_has_older_history = app_server.has_older_history(source_thread_id);
    {
        let mut store = app
            .thread_event_channels
            .get(&source_thread_id)
            .expect("source thread event channel")
            .store
            .lock()
            .await;
        // The selected prompt can outlive its bounded replay-buffer entries.
        store.turns.truncate(/*len*/ 2);
        store.push_notification(turn_started_notification(
            source_thread_id,
            &selected_turn.id,
        ));
        for item in selected_turn.items {
            store.push_notification(ServerNotification::ItemCompleted(
                codex_app_server_protocol::ItemCompletedNotification::new(
                    source_thread_id.to_string(),
                    selected_turn.id.clone(),
                    item.payload,
                    /*started_at_ms*/ None,
                    /*completed_at_ms*/ 0,
                ),
            ));
        }
        store.push_notification(turn_completed_notification(
            source_thread_id,
            &selected_turn.id,
            TurnStatus::Interrupted,
        ));
    }
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            app.transcript_cells.push(Arc::from(cell));
        }
    }
    assert_eq!(crate::app_backtrack::user_count(&app.transcript_cells), 2);
    let child_id = ThreadId::new();
    let child = Arc::clone(&app.ensure_thread_channel(child_id).store);
    let goal = app_server
        .thread_goal_set(
            source_thread_id,
            Some("Keep this goal".into()),
            Some(codex_app_server_protocol::ThreadGoalStatus::Paused),
            /*token_budget*/ None,
        )
        .await?
        .goal;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.set_owned_screen(/*owned*/ true)?;
    let size = Size::new(/*width*/ 80, /*height*/ 24);
    app.render_owned_transcript(&mut tui, size)?;
    app.transcript_view
        .scroll(&app.transcript_cells, /*rows*/ -1);
    app.render_owned_transcript(&mut tui, size)?;
    // Freeze a visible selection before the same thread's authoritative history changes.
    let selected_row = crate::custom_terminal::test_support::last_rendered_buffer(&tui.terminal)
        .content()
        .chunks(usize::from(size.width))
        .position(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                .contains("selected prompt")
        })
        .expect("selected prompt should be visible") as u16;
    for (kind, column) in [
        (
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            2,
        ),
        (
            crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            8,
        ),
    ] {
        app.transcript_view.handle_mouse(
            crossterm::event::MouseEvent {
                kind,
                column,
                row: selected_row,
                modifiers: KeyModifiers::NONE,
            },
            &app.transcript_cells,
        );
    }
    assert!(
        app.transcript_view
            .selected_text(&app.transcript_cells)
            .is_some()
    );
    let prompt = crate::chatwidget::UserMessage {
        text: "selected prompt [Image #1]".to_string(),
        local_images: vec![crate::bottom_pane::LocalImageAttachment {
            placeholder: "[Image #1]".to_string(),
            path: PathBuf::from("/tmp/fake-image.png"),
        }],
        remote_image_urls: vec!["https://example.com/backtrack.png".to_string()],
        text_elements: Vec::new(),
        mention_bindings: Vec::new(),
    };

    Box::pin(app.handle_event(
        &mut tui,
        &mut app_server,
        AppEvent::UpdateModel("gpt-5.4".into()),
    ))
    .await?;
    app.app_server_target = crate::AppServerTarget::Remote {
        endpoint: crate::RemoteAppServerEndpoint::WebSocket {
            websocket_url: "ws://127.0.0.1:4500".to_string(),
            auth_token: None,
        },
    };
    let before = app_server
        .thread_read(source_thread_id, /*include_turns*/ true)
        .await?;
    for text in [None, Some("/help"), Some(" \t!")] {
        let mut remote_prompt = prompt.clone();
        if let Some(text) = text {
            remote_prompt.text = text.into();
            remote_prompt.local_images.clear();
        }
        Box::pin(app.handle_event(
            &mut tui,
            &mut app_server,
            AppEvent::RevertSessionForPromptEdit {
                thread_id: source_thread_id,
                selected_cell: Arc::clone(
                    &app.transcript_cells
                        [nth_user_position(&app.transcript_cells, /*nth*/ 1).unwrap()],
                ),
                prompt: remote_prompt,
            },
        ))
        .await?;
        assert!(app.chat_widget.composer_is_empty());
        assert_eq!(
            app_server
                .thread_read(source_thread_id, /*include_turns*/ true)
                .await?
                .turns,
            before.turns
        );
    }
    app.app_server_target = crate::AppServerTarget::Embedded;
    let selection = AppEvent::RevertSessionForPromptEdit {
        thread_id: source_thread_id,
        selected_cell: Arc::clone(
            &app.transcript_cells[nth_user_position(&app.transcript_cells, /*nth*/ 1).unwrap()],
        ),
        prompt: prompt.clone(),
    };
    // A queued page shifts both identical prompts before confirmation is dispatched.
    let (cursor, _) = app_server
        .begin_older_history_page(source_thread_id)
        .expect("older page");
    let page = app_server
        .thread_items_page(
            source_thread_id,
            /*turn_id*/ None,
            Some(cursor.clone()),
            /*limit*/ 1,
        )
        .await?;
    app.handle_older_history_page(
        &mut tui,
        &mut app_server,
        source_thread_id,
        &cursor,
        Ok(page),
    )
    .await?;
    let control = Box::pin(app.handle_event(&mut tui, &mut app_server, selection)).await?;

    while let Ok(event) = app_event_rx.try_recv() {
        match event {
            event @ (AppEvent::ResetTranscriptForThreadSwitch
            | AppEvent::InsertHistoryCell(_)
            | AppEvent::FinishPromptRevert { .. }) => {
                Box::pin(app.handle_event(&mut tui, &mut app_server, event)).await?;
            }
            _ => {}
        }
    }
    assert_eq!(
        (
            app.transcript_view.is_following(),
            app.transcript_view.selected_text(&app.transcript_cells)
        ),
        (true, None),
    );
    let bottom = app.render_owned_transcript(&mut tui, size)?;
    let buffer = crate::custom_terminal::test_support::last_rendered_buffer(&tui.terminal);
    let transcript = buffer
        .content()
        .chunks(usize::from(size.width))
        .take(usize::from(bottom.y))
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let stable_cwd = "/tmp/project";
    let cwd = test_path_buf(stable_cwd).display().to_string();
    let transcript = transcript.replace(&cwd, &format!("{stable_cwd:<width$}", width = cwd.len()));
    assert!(Arc::ptr_eq(
        &child,
        &app.thread_event_channels[&child_id].store
    ));
    assert_eq!(app.chat_widget.current_model(), "gpt-5.4");
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 120).contains("Goal paused"));
    assert!(matches!(control, AppRunControl::Continue));
    let reverted_thread_id = app
        .chat_widget
        .thread_id()
        .expect("prompt edit should keep the current thread");
    assert_eq!(reverted_thread_id, source_thread_id);
    assert_eq!(app.chat_widget.composer_text_with_pending(), prompt.text);
    assert_eq!(
        app.chat_widget.remote_image_urls(),
        prompt.remote_image_urls
    );
    assert_eq!(
        app_server
            .thread_read(reverted_thread_id, /*include_turns*/ true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-0", "turn-1", "turn-2"]
    );
    {
        let store = app.thread_event_channels[&source_thread_id]
            .store
            .lock()
            .await;
        assert!(
            store
                .turns
                .iter()
                .find(|turn| turn.id == "turn-0")
                .unwrap()
                .items
                .is_empty()
        );
        assert!(
            store
                .turns
                .iter()
                .find(|turn| turn.id == "turn-1")
                .unwrap()
                .items
                .iter()
                .any(|item| item.id() == "user-turn-1")
        );
        assert!(
            store
                .turns
                .iter()
                .find(|turn| turn.id == "turn-2")
                .unwrap()
                .items
                .iter()
                .any(|item| item.id() == "user-turn-2")
        );
    }

    let history = app
        .transcript_cells
        .iter()
        .map(|cell| lines_to_single_string(&cell.display_lines(/*width*/ 120)))
        .collect::<Vec<_>>();
    let retained_index = history
        .iter()
        .position(|line| line.contains("retained prompt"))
        .expect("revert should keep the earlier prompt");
    let notice_index = history
        .iter()
        .position(|line| {
            line == "• Conversation reverted to this point. File changes are unchanged."
        })
        .expect("prompt edit should emit the revert notice");
    assert!(retained_index < notice_index);
    assert!(
        !history
            .iter()
            .any(|line| line.contains("Thread forked from"))
    );
    // Editing the first visible prompt also discards search state from the removed window.
    app.transcript_view.begin_search();
    assert!(app.transcript_view.is_search_editing());
    app.chat_widget.restore_thread_input_state(
        /*input_state*/ None,
        crate::chatwidget::ThreadInputStateRestoreMode {
            preserve_in_flight_turn: false,
        },
    );
    Box::pin(app.handle_event(
        &mut tui,
        &mut app_server,
        AppEvent::RevertSessionForPromptEdit {
            thread_id: source_thread_id,
            selected_cell: Arc::clone(
                &app.transcript_cells[nth_user_position(&app.transcript_cells, /*nth*/ 0).unwrap()],
            ),
            prompt: "retained prompt".into(),
        },
    ))
    .await?;
    while let Ok(event) = app_event_rx.try_recv() {
        if matches!(
            event,
            AppEvent::ResetTranscriptForThreadSwitch
                | AppEvent::InsertHistoryCell(_)
                | AppEvent::FinishPromptRevert { .. }
        ) {
            Box::pin(app.handle_event(&mut tui, &mut app_server, event)).await?;
        }
    }
    assert!(!app.transcript_view.is_search_editing());
    assert!(app.transcript_view.is_following());
    assert_eq!(app.chat_widget.thread_id(), Some(source_thread_id));
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "retained prompt"
    );
    assert_eq!(crate::app_backtrack::user_count(&app.transcript_cells), 0);
    assert_eq!(
        app_server
            .thread_read(source_thread_id, /*include_turns*/ true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-0"]
    );
    tui.set_owned_screen(/*owned*/ true)?;
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
        .await?;
    assert_eq!(
        app.transcript_view.history,
        crate::pager_overlay::TranscriptHistoryState::LoadingOlder
    );
    loop {
        let event = app_event_rx.recv().await.expect("older history page");
        if let AppEvent::OlderThreadHistoryLoaded { .. } = event {
            Box::pin(app.handle_event(&mut tui, &mut app_server, event)).await?;
            break;
        }
    }
    tui.set_owned_screen(/*owned*/ false)?;
    let prompts = app
        .transcript_cells
        .iter()
        .filter_map(|cell| {
            cell.as_any()
                .downcast_ref::<crate::history_cell::UserHistoryCell>()
        })
        .map(|cell| cell.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(prompts, vec!["older prompt"]);
    assert!(!app_server.has_older_history(source_thread_id));
    assert_eq!(
        app_server.thread_goal_get(source_thread_id).await?.goal,
        Some(goal)
    );
    tui.set_owned_screen(/*owned*/ false)?;
    app_server.shutdown().await?;

    Ok(transcript)
}

#[tokio::test]
async fn prompt_edit_preserves_fixed_beginning_full_turn_seed() -> Result<()> {
    let (mut app, mut events, _) = make_test_app_with_channels().await;
    let config = app.chat_widget.config_ref().clone();
    let (thread_id, _) = create_prompt_edit_rollout(
        &config,
        &[
            ("turn-0", "older 0", false, false, None, &[]),
            ("turn-1", "older 1", false, false, None, &[]),
            ("turn-2", "retained 2", false, false, None, &[]),
            ("turn-3", "retained 3", false, false, None, &[]),
            ("turn-4", "retained 4", false, false, None, &[]),
            ("turn-5", "retained 5", false, false, None, &[]),
            ("turn-6", "selected", false, false, None, &[]),
        ],
        Some("turn-5"),
    )
    .await?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    app.local_settings.transcript_mode = crate::transcript_mode::TranscriptMode::Terminal;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1);
    app.local_settings.tui.resume_from_last_compaction = true;
    let started = server
        .resume_thread(
            &app.local_settings,
            config,
            thread_id,
            crate::app_server_session::ResumeModelSettings::OverrideFromCurrentConfig,
        )
        .await?;
    let window = server
        .thread_history_window(thread_id)
        .expect("fixed-beginning window");
    assert!(window.checkpoint.is_none());
    assert_eq!(
        started
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-2", "turn-3", "turn-4", "turn-5", "turn-6"]
    );
    assert!(started.turns.iter().all(|turn| turn.items.len() == 1));
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    while let Ok(event) = events.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            app.transcript_cells.push(Arc::from(cell));
        }
    }
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let selected_cell =
        Arc::clone(&app.transcript_cells[nth_user_position(&app.transcript_cells, 4).unwrap()]);
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::RevertSessionForPromptEdit {
            thread_id,
            selected_cell,
            prompt: "selected".into(),
        },
    ))
    .await?;
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            AppEvent::ResetTranscriptForThreadSwitch
                | AppEvent::InsertHistoryCell(_)
                | AppEvent::FinishPromptRevert { .. }
        ) {
            Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
        }
    }
    assert_eq!(
        server.thread_history_window(thread_id),
        Some(window.clone())
    );
    let persisted = server
        .thread_read(thread_id, /*include_turns*/ true)
        .await?;
    assert!(
        persisted.turns[0]
            .items
            .iter()
            .any(|item| item.id() == "late-result")
    );
    let store = app.thread_event_channels[&thread_id].store.lock().await;
    let prompts = store
        .turns
        .iter()
        .flat_map(|turn| {
            turn.items.iter().filter_map(|item| {
                matches!(item.payload, ThreadItemPayload::UserMessage { .. })
                    .then(|| item.id().to_string())
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        vec!["user-turn-2", "user-turn-3", "user-turn-4", "user-turn-5"]
    );
    drop(store);

    app.chat_widget.restore_thread_input_state(
        /*input_state*/ None,
        crate::chatwidget::ThreadInputStateRestoreMode {
            preserve_in_flight_turn: false,
        },
    );
    let selected_cell =
        Arc::clone(&app.transcript_cells[nth_user_position(&app.transcript_cells, 0).unwrap()]);
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::RevertSessionForPromptEdit {
            thread_id,
            selected_cell,
            prompt: "retained 2".into(),
        },
    ))
    .await?;
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            AppEvent::ResetTranscriptForThreadSwitch
                | AppEvent::InsertHistoryCell(_)
                | AppEvent::FinishPromptRevert { .. }
        ) {
            Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
        }
    }
    assert_eq!(
        server.thread_history_window(thread_id),
        Some(window.clone())
    );
    assert_eq!(
        server
            .thread_read(thread_id, /*include_turns*/ true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-0", "turn-1"]
    );
    assert!(server.has_older_history(thread_id));
    assert_eq!(crate::app_backtrack::user_count(&app.transcript_cells), 0);
    assert!(app.request_older_history_page(&mut server, thread_id));
    let older = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("older history page");
            if matches!(event, AppEvent::OlderThreadHistoryLoaded { .. }) {
                break event;
            }
        }
    })
    .await?;
    Box::pin(app.handle_event(&mut tui, &mut server, older)).await?;
    let prompts = app
        .transcript_cells
        .iter()
        .filter_map(|cell| cell.as_any().downcast_ref::<UserHistoryCell>())
        .map(|cell| cell.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(prompts, vec!["older 0", "older 1"]);
    assert!(!server.has_older_history(thread_id));
    assert_eq!(
        server.thread_history_window(thread_id),
        Some(window.clone())
    );
    app.chat_widget.restore_thread_input_state(
        /*input_state*/ None,
        crate::chatwidget::ThreadInputStateRestoreMode {
            preserve_in_flight_turn: false,
        },
    );
    let selected_cell =
        Arc::clone(&app.transcript_cells[nth_user_position(&app.transcript_cells, 1).unwrap()]);
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::RevertSessionForPromptEdit {
            thread_id,
            selected_cell,
            prompt: "older 1".into(),
        },
    ))
    .await?;
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            AppEvent::ResetTranscriptForThreadSwitch
                | AppEvent::InsertHistoryCell(_)
                | AppEvent::FinishPromptRevert { .. }
        ) {
            Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
        }
    }
    assert_eq!(server.thread_history_window(thread_id), Some(window));
    assert_eq!(app.chat_widget.composer_text_with_pending(), "older 1");
    assert_eq!(
        server
            .thread_read(thread_id, /*include_turns*/ true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-0"]
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn prompt_edit_reanchors_checkpoint_and_replays_retained_history() -> Result<()> {
    for remaining_checkpoint in [false, true] {
        boxed_future!(
            prompt_edit_reanchors_checkpoint_and_replays_retained_history_scenario(
                remaining_checkpoint,
            )
        )
        .await?;
    }
    Ok(())
}

async fn prompt_edit_reanchors_checkpoint_and_replays_retained_history_scenario(
    remaining_checkpoint: bool,
) -> Result<()> {
    let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
    let config = app.chat_widget.config_ref().clone();
    let selected_text = "selected prompt [Image #2]";
    let placeholder = "[Image #2]";
    let selected_elements = [TextElement::new(
        (selected_text.len() - placeholder.len()..selected_text.len()).into(),
        Some(placeholder.to_string()),
    )];
    let (thread_id, _) = create_prompt_edit_rollout(
        &config,
        &[
            (
                "turn-0",
                "retained 0",
                false,
                remaining_checkpoint,
                None,
                &[],
            ),
            ("turn-1", "retained 1", false, false, None, &[]),
            ("turn-2", "retained 2", false, false, None, &[]),
            ("turn-3", "retained 3", false, false, None, &[]),
            ("turn-4", "retained 4", false, false, None, &[]),
            ("turn-5", "retained 5", false, false, None, &[]),
            (
                "turn-6",
                "retained 6",
                false,
                false,
                Some("retained answer"),
                &[],
            ),
            (
                "turn-7",
                selected_text,
                true,
                true,
                None,
                &selected_elements,
            ),
            ("turn-8", "later prompt", false, false, None, &[]),
        ],
        None,
    )
    .await?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    app.local_settings.transcript_mode = crate::transcript_mode::TranscriptMode::Terminal;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1);
    app.local_settings.tui.resume_from_last_compaction = true;
    let started = server
        .resume_thread(
            &app.local_settings,
            config.clone(),
            thread_id,
            crate::app_server_session::ResumeModelSettings::OverrideFromCurrentConfig,
        )
        .await?;
    let old_window = server
        .thread_history_window(thread_id)
        .expect("resolved window");
    assert!(old_window.checkpoint.is_some());
    assert_eq!(
        started
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-7", "turn-8"]
    );
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    while let Ok(event) = events.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            app.transcript_cells.push(Arc::from(cell));
        }
    }
    assert_eq!(crate::app_backtrack::user_count(&app.transcript_cells), 2);
    let child_id = ThreadId::new();
    let child = Arc::clone(&app.ensure_thread_channel(child_id).store);
    let goal = server
        .thread_goal_set(
            thread_id,
            Some("Keep this goal".into()),
            Some(codex_app_server_protocol::ThreadGoalStatus::Paused),
            /*token_budget*/ None,
        )
        .await?
        .goal;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.set_owned_screen(/*owned*/ true)?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::UpdateModel("gpt-5.4".into()),
    ))
    .await?;
    let prompt = crate::chatwidget::UserMessage {
        text: selected_text.into(),
        // Backtrack reconstructs local labels independently of remote image rows.
        local_images: vec![crate::bottom_pane::LocalImageAttachment {
            placeholder: "[Image #1]".into(),
            path: PathBuf::from("/tmp/fake-image.png"),
        }],
        remote_image_urls: vec!["https://example.com/backtrack.png".into()],
        text_elements: selected_elements.to_vec(),
        mention_bindings: Vec::new(),
    };
    let selected_cell = Arc::clone(
        &app.transcript_cells[nth_user_position(&app.transcript_cells, /*nth*/ 0).unwrap()],
    );
    // This insertion belongs to the old basis even though it is still queued at mutation time.
    app.app_event_tx.send(AppEvent::InsertHistoryCell(Box::new(
        crate::history_cell::PlainHistoryCell::new(vec!["old queued sentinel".into()]),
    )));
    app.local_settings.tui.resume_from_last_compaction = false;
    let control = Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::RevertSessionForPromptEdit {
            thread_id,
            selected_cell,
            prompt: prompt.clone(),
        },
    ))
    .await?;
    assert!(matches!(control, AppRunControl::Continue));
    assert_eq!(app.pending_thread_switch_resets, 2);
    assert_eq!(app.chat_widget.composer_text_with_pending(), prompt.text);
    while let Ok(op) = ops.try_recv() {
        assert!(
            !matches!(op, Op::UserTurn { .. }),
            "input must stay suppressed before replay finishes"
        );
    }

    let mut saw_reset = false;
    let mut saw_finish = false;
    let mut replay_insertions = 0;
    while let Ok(event) = events.try_recv() {
        match event {
            event @ AppEvent::ResetTranscriptForThreadSwitch => {
                assert!(!saw_reset);
                saw_reset = true;
                Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
            }
            event @ AppEvent::FinishPromptRevert { .. } => {
                assert!(saw_reset);
                assert!(replay_insertions > 0);
                saw_finish = true;
                Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
            }
            event @ AppEvent::InsertHistoryCell(_) => {
                if saw_reset && !saw_finish {
                    replay_insertions += 1;
                }
                Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
            }
            _ => {}
        }
    }
    assert!(saw_reset && saw_finish);
    assert_eq!(app.pending_thread_switch_resets, 0);
    let window = server
        .thread_history_window(thread_id)
        .expect("replacement window");
    assert_eq!(window.checkpoint.is_some(), remaining_checkpoint);
    assert_ne!(window.checkpoint, old_window.checkpoint);
    assert!(server.has_older_history(thread_id));
    assert_eq!(app.chat_widget.thread_id(), Some(thread_id));
    assert_eq!(app.chat_widget.current_model(), "gpt-5.4");
    assert_eq!(app.chat_widget.composer_text_with_pending(), prompt.text);
    assert_eq!(
        app.chat_widget.remote_image_urls(),
        prompt.remote_image_urls
    );
    assert!(Arc::ptr_eq(
        &child,
        &app.thread_event_channels[&child_id].store
    ));
    assert_eq!(server.thread_goal_get(thread_id).await?.goal, Some(goal));
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 120).contains("Goal paused"));
    let prompts = |app: &App| {
        app.transcript_cells
            .iter()
            .filter_map(|cell| {
                cell.as_any()
                    .downcast_ref::<crate::history_cell::UserHistoryCell>()
                    .map(|cell| cell.message.clone())
            })
            .collect::<Vec<_>>()
    };
    let answer_count = |app: &App| {
        app.transcript_cells
            .iter()
            .map(|cell| lines_to_single_string(&cell.display_lines(80)))
            .filter(|line| line.contains("retained answer"))
            .count()
    };
    assert_eq!(
        prompts(&app),
        vec![
            "retained 2",
            "retained 3",
            "retained 4",
            "retained 5",
            "retained 6"
        ]
    );
    assert!(!app.transcript_cells.iter().any(|cell| {
        lines_to_single_string(&cell.display_lines(80)).contains("old queued sentinel")
    }));
    assert_eq!(answer_count(&app), 1);
    let stored = app.thread_event_channels[&thread_id].store.lock().await;
    assert_eq!(
        stored
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-2", "turn-3", "turn-4", "turn-5", "turn-6"]
    );
    let stored_path = stored
        .session
        .as_ref()
        .and_then(|session| session.rollout_path.clone());
    drop(stored);
    assert_eq!(
        stored_path,
        server
            .thread_read(thread_id, /*include_turns*/ false)
            .await?
            .path
    );

    // The original checkpoint is no longer reachable from the replacement lineage.
    let request_id = server.next_request_id();
    let stale: std::result::Result<codex_app_server_protocol::ThreadTurnsListResponse, _> = server
        .request_handle()
        .request_typed(codex_app_server_protocol::ClientRequest::ThreadTurnsList {
            request_id,
            params: codex_app_server_protocol::ThreadTurnsListParams {
                thread_id: thread_id.to_string(),
                cursor: None,
                limit: Some(5),
                sort_direction: Some(codex_app_server_protocol::SortDirection::Desc),
                items_view: Some(codex_app_server_protocol::TurnItemsView::Full),
                history_window: Some(old_window),
            },
        })
        .await;
    assert!(stale.is_err());
    assert_eq!(
        server
            .thread_read(thread_id, /*include_turns*/ true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "turn-0", "turn-1", "turn-2", "turn-3", "turn-4", "turn-5", "turn-6"
        ]
    );
    assert!(app.request_older_history_page(&mut server, thread_id));
    let older = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("older history event");
            if matches!(event, AppEvent::OlderThreadHistoryLoaded { .. }) {
                break event;
            }
        }
    })
    .await?;
    Box::pin(app.handle_event(&mut tui, &mut server, older)).await?;
    assert_eq!(
        prompts(&app),
        vec![
            "retained 0",
            "retained 1",
            "retained 2",
            "retained 3",
            "retained 4",
            "retained 5",
            "retained 6"
        ]
    );
    assert!(!server.has_older_history(thread_id));
    assert_eq!(answer_count(&app), 1);

    // Inspect the existing dry-run operation to prove the local attachment survived replay.
    app.chat_widget.snapshot_local_images = false;
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let Op::UserTurn { items, .. } = next_user_turn_op(&mut ops) else {
        unreachable!()
    };
    assert!(items.iter().any(|item| matches!(item, AppServerUserInput::LocalImage { path, .. } if path == Path::new("/tmp/fake-image.png"))));
    assert!(
        items
            .iter()
            .any(|item| matches!(item, AppServerUserInput::Image { .. }))
    );
    tui.set_owned_screen(/*owned*/ false)?;
    server.shutdown().await?;
    Ok(())
}
