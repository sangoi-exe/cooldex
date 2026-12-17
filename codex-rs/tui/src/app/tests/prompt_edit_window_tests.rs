//! Prompt-edit replacement windows, retained prefixes, and regular fork attachments.

use super::*;
use crate::app::tests::active_reconnect::drain_history;
use crate::app::tests::pagination_completion_tests::completed_turn;
use crate::app::tests::pagination_completion_tests::interrupted_turn;
use crate::app::tests::pagination_completion_tests::replay_fixed_page;
use crate::app::tests::prompt_edit_regression_tests::agent_item;
use crate::app::tests::prompt_edit_regression_tests::drain_insertions;
use crate::app::tests::prompt_edit_regression_tests::user_cells;
use crate::app::tests::prompt_edit_regression_tests::user_item;
use crate::app::tests::prompt_edit_tests::append_item;
use crate::app::tests::prompt_edit_tests::append_turn_complete;
use crate::app::tests::prompt_edit_tests::append_turn_start;
use crate::app::tests::prompt_edit_tests::create_prompt_edit_rollout;
use crate::history_cell::ForkedThreadHistoryCell;
use crate::history_cell::SessionInfoCell;
use codex_protocol::protocol::ErrorEvent;
use pretty_assertions::assert_eq;

async fn edit_visible_prompt(
    app: &mut App,
    tui: &mut crate::tui::Tui,
    server: &mut AppServerSession,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    thread_id: ThreadId,
    text: &str,
) -> Result<()> {
    assert!(app.chat_widget.is_normal_backtrack_mode());
    assert!(app.chat_widget.composer_is_empty());
    let nth = user_cells(app)
        .iter()
        .position(|cell| cell.message == text)
        .expect("visible prompt");
    let selected =
        Arc::clone(&app.transcript_cells[nth_user_position(&app.transcript_cells, nth).unwrap()]);
    app.backtrack.base_id = Some(thread_id);
    app.backtrack.nth_user_message = nth;
    let selection = app
        .confirm_backtrack_from_main()
        .expect("backtrack selection");
    assert_eq!(selection.prompt.text, text);
    app.apply_backtrack_selection(selection);
    let event = std::iter::from_fn(|| events.try_recv().ok())
        .find(|event| matches!(event, AppEvent::RevertSessionForPromptEdit { .. }))
        .expect("prompt edit event");
    if let AppEvent::RevertSessionForPromptEdit { selected_cell, .. } = &event {
        assert!(Arc::ptr_eq(selected_cell, &selected));
    }
    Box::pin(app.handle_event(tui, server, event)).await?;
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            AppEvent::ResetTranscriptForThreadSwitch
                | AppEvent::InsertHistoryCell(_)
                | AppEvent::FinishPromptRevert { .. }
        ) {
            Box::pin(app.handle_event(tui, server, event)).await?;
        }
    }
    Ok(())
}

async fn load_older_prompts(
    app: &mut App,
    tui: &mut crate::tui::Tui,
    server: &mut AppServerSession,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    thread_id: ThreadId,
) -> Result<()> {
    let before = user_cells(app).len();
    assert!(app.request_older_history_page(server, thread_id));
    let page = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("older history event");
            if matches!(event, AppEvent::OlderThreadHistoryLoaded { .. }) {
                break event;
            }
        }
    })
    .await?;
    Box::pin(app.handle_event(tui, server, page)).await?;
    assert!(
        user_cells(app).len() > before,
        "older page must add prompts"
    );
    Ok(())
}

#[tokio::test]
async fn prompt_edit_keeps_itemless_notice_and_saved_duration() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let (thread_id, path) = create_prompt_edit_rollout(&app.config, &[], None).await?;
    let error = ErrorEvent {
        message: "retained failure".into(),
        codex_error_info: None,
        misalignment: None,
    };
    for (id, error) in [("timed", None), ("failed", Some(error))] {
        append_turn_start(&path, id).await?;
        codex_rollout::append_rollout_item_to_path(
            &path,
            &RolloutItem::EventMsg(completed_turn(id, error)),
        )
        .await?;
    }
    append_turn_start(&path, "edit").await?;
    append_item(&path, thread_id, "edit", user_item("input", "edit me")).await?;
    append_turn_complete(&path, "edit").await?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    replay_fixed_page(&mut app, &mut server, thread_id, 1).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let before = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    edit_visible_prompt(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
        thread_id,
        "edit me",
    )
    .await?;
    let after = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(app.chat_widget.composer_text_with_pending(), "edit me");
    assert!(!server.has_older_history(thread_id));
    for transcript in [before, after] {
        assert_eq!(
            transcript.matches("retained failure").count(),
            1,
            "{transcript}"
        );
        assert_eq!(transcript.matches("1m 5s").count(), 1, "{transcript}");
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn prompt_edit_does_not_repeat_terminal_notices_when_older_items_arrive() -> Result<()> {
    for neighbor_has_prompt in [false, true] {
        Box::pin(check_edited_notice_order(neighbor_has_prompt)).await?;
    }
    Ok(())
}

async fn check_edited_notice_order(neighbor_has_prompt: bool) -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let (thread_id, path) = create_prompt_edit_rollout(&app.config, &[], None).await?;
    append_turn_start(&path, "early").await?;
    append_item(&path, thread_id, "early", user_item("old", "older prompt")).await?;
    codex_rollout::append_rollout_item_to_path(
        &path,
        &RolloutItem::EventMsg(interrupted_turn("early")),
    )
    .await?;
    append_turn_start(&path, "neighbor").await?;
    if neighbor_has_prompt {
        append_item(
            &path,
            thread_id,
            "neighbor",
            user_item("neighbor-input", "neighbor prompt"),
        )
        .await?;
    }
    let failure = ErrorEvent {
        message: "neighbor failure".into(),
        codex_error_info: None,
        misalignment: None,
    };
    codex_rollout::append_rollout_item_to_path(
        &path,
        &RolloutItem::EventMsg(completed_turn("neighbor", Some(failure))),
    )
    .await?;
    for id in ["retained", "selected"] {
        append_turn_start(&path, id).await?;
        append_item(&path, thread_id, id, user_item(id, id)).await?;
        append_turn_complete(&path, id).await?;
    }
    // The edit removes this answer, the only item from the early turn in the first page.
    append_item(&path, thread_id, "early", agent_item("late", "late answer")).await?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    replay_fixed_page(&mut app, &mut server, thread_id, 3).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let initial = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    assert!(initial.contains("late answer"));
    assert!(!initial.contains("older prompt"));
    edit_visible_prompt(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
        thread_id,
        "selected",
    )
    .await?;
    let edited = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(app.chat_widget.composer_text_with_pending(), "selected");
    assert!(!edited.contains("older prompt"));
    assert!(!edited.contains("neighbor prompt"));
    assert!(!edited.contains("late answer"));
    assert!(!edited.contains("Conversation interrupted"), "{edited}");
    assert_eq!(
        edited.matches("neighbor failure").count(),
        usize::from(!neighbor_has_prompt),
        "{edited}"
    );
    load_older_prompts(&mut app, &mut tui, &mut server, &mut events, thread_id).await?;
    let paged = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    assert!(!paged.contains("late answer"), "{paged}");
    let mut expected = vec!["older prompt", "Conversation interrupted"];
    if neighbor_has_prompt {
        expected.push("neighbor prompt");
    }
    expected.extend(["neighbor failure", "retained"]);
    let mut remaining = paged.as_str();
    for marker in expected {
        assert_eq!(paged.matches(marker).count(), 1, "{paged}");
        remaining = remaining.split_once(marker).expect("ordered transcript").1;
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn prompt_edit_adopts_newer_surviving_checkpoint_seed() -> Result<()> {
    let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
    let config = app.chat_widget.config_ref().clone();
    let (thread_id, path) = create_prompt_edit_rollout(
        &config,
        &[
            ("between", "between checkpoints", false, true, None, &[]),
            ("c2-0", "after C2 0", false, true, None, &[]),
            ("c2-1", "after C2 1", false, false, None, &[]),
            ("c2-2", "after C2 2", false, false, None, &[]),
            ("c2-3", "after C2 3", false, false, None, &[]),
            ("c2-4", "after C2 4", false, false, None, &[]),
            ("c2-5", "after C2 5", false, false, None, &[]),
            ("c2-6", "after C2 6", false, false, None, &[]),
            ("target", "edit after C2", false, false, None, &[]),
        ],
        None,
    )
    .await?;
    let (records, recorded_thread, errors) =
        codex_rollout::RolloutRecorder::load_rollout_items_with_positions(&path, None).await?;
    assert_eq!(recorded_thread, Some(thread_id));
    assert_eq!(errors, 0);
    let checkpoints = records
        .iter()
        .enumerate()
        .filter_map(|(index, (span, item))| {
            matches!(item, RolloutItem::Compacted(_)).then_some((index, span))
        })
        .collect::<Vec<_>>();
    assert_eq!(checkpoints.len(), 2);
    assert!(matches!(
        &records[checkpoints[0].0 - 1].1,
        RolloutItem::EventMsg(EventMsg::TurnStarted(started)) if started.turn_id == "between"
    ));
    assert!(
        records[..checkpoints[0].0]
            .iter()
            .all(|(_, item)| !matches!(
                item,
                RolloutItem::EventMsg(EventMsg::ItemStarted(_) | EventMsg::ItemCompleted(_))
            ))
    );
    let between = records.iter().position(|(_, item)| matches!(
        item,
        RolloutItem::EventMsg(EventMsg::ItemCompleted(completed)) if completed.item.id() == "user-between"
    )).expect("between-checkpoints input");
    assert!(checkpoints[0].0 < between && between < checkpoints[1].0);
    assert!(checkpoints[0].1.byte_end < checkpoints[1].1.byte_end);
    assert!(checkpoints.iter().all(|(_, span)| span.ordinal.is_some()));
    assert!(checkpoints[0].1.ordinal < checkpoints[1].1.ordinal);
    let rollout_id = codex_rollout::rollout_id_from_path(&path).expect("source rollout id");
    let checkpoint = |span: &codex_rollout::RolloutRecordSpan| {
        codex_app_server_protocol::ThreadHistoryCheckpoint {
            rollout_id,
            byte_offset: span.byte_end,
            ordinal: span.ordinal,
        }
    };
    let c1 = codex_app_server_protocol::ThreadHistoryWindow {
        checkpoint: Some(checkpoint(checkpoints[0].1)),
        excluded_items: Vec::new(),
    };
    let c2 = checkpoint(checkpoints[1].1);

    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1);
    app.local_settings.tui.resume_from_last_compaction = true;
    let latest = server
        .resume_thread(
            &app.local_settings,
            config.clone(),
            thread_id,
            crate::app_server_session::ResumeModelSettings::OverrideFromCurrentConfig,
        )
        .await?;
    let latest_window = server
        .thread_history_window(thread_id)
        .expect("latest checkpoint");
    assert_eq!(latest_window.checkpoint, Some(c2));
    assert!(latest_window.excluded_items.is_empty());
    assert!(latest.turns.iter().all(|turn| turn.id != "between"));
    assert!(latest.turns.iter().any(|turn| {
        turn.id == "target"
            && turn.status == TurnStatus::Completed
            && turn.items.iter().any(|item| item.id() == "user-target")
    }));
    server.set_history_pagination(HashMap::from([(
        thread_id,
        crate::app_server_session::ThreadHistoryPagination::for_test(Some(c1.clone()), None),
    )]));
    let started = server
        .reattach_thread(
            &app.local_settings,
            config,
            thread_id,
            crate::app_server_session::ResumeModelSettings::OverrideFromCurrentConfig,
        )
        .await?;
    assert_eq!(server.thread_history_window(thread_id), Some(c1));
    assert_eq!(
        started
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["c2-3", "c2-4", "c2-5", "c2-6", "target"]
    );
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    drain_insertions(&mut app, &mut events);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    load_older_prompts(&mut app, &mut tui, &mut server, &mut events, thread_id).await?;
    assert_eq!(
        user_cells(&app).first().unwrap().message,
        "between checkpoints"
    );
    assert_eq!(user_cells(&app).last().unwrap().message, "edit after C2");
    assert_eq!(
        user_cells(&app).first().unwrap().source.as_ref(),
        Some(&("between".into(), "user-between".into()))
    );
    assert_eq!(
        user_cells(&app).last().unwrap().source.as_ref(),
        Some(&("target".into(), "user-target".into()))
    );
    edit_visible_prompt(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
        thread_id,
        "edit after C2",
    )
    .await?;

    assert_eq!(server.thread_history_window(thread_id), Some(latest_window));
    assert_eq!(app.chat_widget.thread_id(), Some(thread_id));
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "edit after C2"
    );
    assert_eq!(
        server
            .thread_read(thread_id, true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "between", "c2-0", "c2-1", "c2-2", "c2-3", "c2-4", "c2-5", "c2-6"
        ]
    );
    assert_eq!(
        user_cells(&app)
            .iter()
            .map(|cell| cell.message.as_str())
            .collect::<Vec<_>>(),
        vec![
            "after C2 2",
            "after C2 3",
            "after C2 4",
            "after C2 5",
            "after C2 6"
        ]
    );
    assert!(server.has_older_history(thread_id));
    load_older_prompts(&mut app, &mut tui, &mut server, &mut events, thread_id).await?;
    assert_eq!(
        user_cells(&app)
            .iter()
            .map(|cell| cell.message.as_str())
            .collect::<Vec<_>>(),
        vec![
            "after C2 0",
            "after C2 1",
            "after C2 2",
            "after C2 3",
            "after C2 4",
            "after C2 5",
            "after C2 6"
        ]
    );
    assert!(!server.has_older_history(thread_id));
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        matches!(next_user_turn_op(&mut ops), Op::UserTurn { items, .. } if items.iter().any(|item| matches!(item, AppServerUserInput::Text { text, .. } if text == "edit after C2")))
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn prompt_edit_same_checkpoint_preserves_fork_lineage_and_pages_survivors() -> Result<()> {
    let (mut app, mut events, _) = make_test_app_with_channels().await;
    let config = app.chat_widget.config_ref().clone();
    let (source, _) = create_prompt_edit_rollout(
        &config,
        &[
            ("turn-0", "survivor 0", false, true, None, &[]),
            ("turn-1", "survivor 1", false, false, None, &[]),
            ("turn-2", "survivor 2", false, false, None, &[]),
            ("turn-3", "survivor 3", false, false, None, &[]),
            ("turn-4", "survivor 4", false, false, None, &[]),
            ("turn-5", "survivor 5", false, false, None, &[]),
            ("turn-6", "survivor 6", false, false, None, &[]),
            ("turn-7", "survivor 7", false, false, None, &[]),
            ("turn-8", "selected", false, false, None, &[]),
        ],
        None,
    )
    .await?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1);
    app.local_settings.tui.resume_from_last_compaction = true;
    server
        .resume_thread(
            &app.local_settings,
            config.clone(),
            source,
            crate::app_server_session::ResumeModelSettings::OverrideFromCurrentConfig,
        )
        .await?;
    let fork = server
        .fork_thread(&app.local_settings, config.clone(), source)
        .await?;
    let thread_id = fork.session.thread_id;
    assert_ne!(thread_id, source);
    assert_eq!(fork.session.forked_from_id, Some(source));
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
        .expect("checkpoint window");
    assert!(window.checkpoint.is_some());
    assert_eq!(started.session.forked_from_id, Some(source));
    assert_eq!(
        started
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-4", "turn-5", "turn-6", "turn-7", "turn-8"]
    );
    assert!(server.has_older_history(thread_id));
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    drain_insertions(&mut app, &mut events);
    let prefix = app
        .transcript_cells
        .iter()
        .filter(|cell| crate::history_cell::is_session_history_prefix_cell(cell.as_ref()))
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        prefix
            .iter()
            .any(|cell| cell.as_any().is::<SessionInfoCell>())
    );
    assert!(
        prefix
            .iter()
            .any(|cell| cell.as_any().is::<ForkedThreadHistoryCell>())
    );
    let mut tui = crate::tui::test_support::make_test_tui()?;
    edit_visible_prompt(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
        thread_id,
        "selected",
    )
    .await?;
    assert_eq!(server.thread_history_window(thread_id), Some(window));
    let surviving_prefix = app
        .transcript_cells
        .iter()
        .filter(|cell| crate::history_cell::is_session_history_prefix_cell(cell.as_ref()))
        .collect::<Vec<_>>();
    assert_eq!(surviving_prefix.len(), prefix.len());
    assert!(
        surviving_prefix
            .iter()
            .zip(&prefix)
            .all(|(actual, original)| Arc::ptr_eq(actual, original))
    );
    assert_eq!(
        user_cells(&app)
            .iter()
            .map(|cell| cell.message.as_str())
            .collect::<Vec<_>>(),
        vec!["survivor 4", "survivor 5", "survivor 6", "survivor 7"]
    );
    assert_eq!(
        user_cells(&app)
            .iter()
            .map(|cell| cell.source.clone())
            .collect::<Vec<_>>(),
        vec![
            Some(("turn-4".into(), "user-turn-4".into())),
            Some(("turn-5".into(), "user-turn-5".into())),
            Some(("turn-6".into(), "user-turn-6".into())),
            Some(("turn-7".into(), "user-turn-7".into()))
        ]
    );
    assert!(server.has_older_history(thread_id));
    load_older_prompts(&mut app, &mut tui, &mut server, &mut events, thread_id).await?;
    assert_eq!(
        user_cells(&app)
            .iter()
            .map(|cell| cell.message.as_str())
            .collect::<Vec<_>>(),
        vec![
            "survivor 0",
            "survivor 1",
            "survivor 2",
            "survivor 3",
            "survivor 4",
            "survivor 5",
            "survivor 6",
            "survivor 7"
        ]
    );
    assert!(!server.has_older_history(thread_id));
    assert_eq!(
        server
            .thread_read(thread_id, true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "turn-0", "turn-1", "turn-2", "turn-3", "turn-4", "turn-5", "turn-6", "turn-7"
        ]
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn prompt_edit_bounded_regular_fork_keeps_older_inputs_unloaded() -> Result<()> {
    let (mut app, mut events, _) = make_test_app_with_channels().await;
    let config = app.chat_widget.config_ref().clone();
    let (source, _) = create_prompt_edit_rollout(
        &config,
        &[
            ("turn-0", "older 0", false, false, None, &[]),
            ("turn-1", "older 1", false, false, None, &[]),
            ("turn-2", "older 2", false, false, None, &[]),
            ("turn-3", "older 3", false, false, None, &[]),
            ("turn-4", "older 4", false, false, None, &[]),
            ("turn-5", "older 5", false, false, None, &[]),
            ("turn-6", "selected", false, false, None, &[]),
        ],
        None,
    )
    .await?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1);
    server
        .resume_thread(
            &app.local_settings,
            config.clone(),
            source,
            crate::app_server_session::ResumeModelSettings::OverrideFromCurrentConfig,
        )
        .await?;
    let started = server
        .fork_thread(&app.local_settings, config, source)
        .await?;
    let thread_id = started.session.thread_id;
    assert_ne!(thread_id, source);
    assert_eq!(started.session.forked_from_id, Some(source));
    assert!(server.thread_history_window(thread_id).is_none());
    assert!(server.has_older_history(thread_id));
    assert!(
        started
            .turns
            .iter()
            .flat_map(|turn| &turn.items)
            .all(|item| item.id() != "user-turn-0")
    );
    let fork_history = server.thread_read(thread_id, true).await?;
    assert_eq!(fork_history.turns.len(), 7);
    assert_eq!(fork_history.turns[0].id, "turn-0");
    assert!(
        fork_history.turns[0]
            .items
            .iter()
            .any(|item| item.id() == "user-turn-0")
    );
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    drain_insertions(&mut app, &mut events);
    assert_eq!(
        user_cells(&app)
            .iter()
            .map(|cell| cell.message.as_str())
            .collect::<Vec<_>>(),
        vec!["selected"]
    );
    let mut tui = crate::tui::test_support::make_test_tui()?;
    edit_visible_prompt(
        &mut app,
        &mut tui,
        &mut server,
        &mut events,
        thread_id,
        "selected",
    )
    .await?;
    assert!(server.thread_history_window(thread_id).is_none());
    assert!(user_cells(&app).is_empty());
    assert!(
        app.thread_event_channels[&thread_id]
            .store
            .lock()
            .await
            .turns
            .iter()
            .flat_map(|turn| &turn.items)
            .all(|item| !matches!(item.payload, ThreadItemPayload::UserMessage { .. }))
    );
    assert_eq!(
        server
            .thread_read(thread_id, true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-0", "turn-1", "turn-2", "turn-3", "turn-4", "turn-5"]
    );
    assert_eq!(server.thread_read(source, true).await?.turns.len(), 7);
    assert!(server.has_older_history(thread_id));
    load_older_prompts(&mut app, &mut tui, &mut server, &mut events, thread_id).await?;
    assert_eq!(
        user_cells(&app)
            .iter()
            .map(|cell| cell.message.as_str())
            .collect::<Vec<_>>(),
        vec![
            "older 0", "older 1", "older 2", "older 3", "older 4", "older 5"
        ]
    );
    assert!(
        app.thread_event_channels[&thread_id]
            .store
            .lock()
            .await
            .turns
            .iter()
            .any(|turn| turn.id == "turn-0"
                && turn.items.iter().any(|item| item.id() == "user-turn-0"))
    );
    assert!(!server.has_older_history(thread_id));
    server.shutdown().await?;
    Ok(())
}
