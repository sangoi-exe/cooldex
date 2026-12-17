//! Older page completion preserves answer order, navigation intent, and pending request ownership.

use super::active_reconnect::drain_history;
use super::prompt_edit_tests::append_checkpoint;
use super::prompt_edit_tests::append_item;
use super::prompt_edit_tests::append_turn_start;
use super::prompt_edit_tests::create_prompt_edit_rollout;
use super::session_lifecycle_requests::recorded_params;
use super::session_lifecycle_requests::start_recording_app_server;
use super::*;
use crate::app_server_session::ResumeModelSettings;
use crate::app_server_session::ResumeWindow;
use crate::pager_overlay::TranscriptHistoryState;
use app_test_support::create_fake_rollout;
use app_test_support::rollout_path;
use chrono::TimeZone;
use codex_app_server_protocol::ThreadItemsListResponse;
use codex_protocol::items::AgentMessageContent;
use codex_protocol::items::AgentMessageItem;
use codex_protocol::items::TurnItem;
use codex_protocol::items::UserMessageItem;
use codex_protocol::protocol::ErrorEvent;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::protocol::TurnAbortedEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::user_input::UserInput as CoreUserInput;
use codex_state::SqliteConfig;
use pretty_assertions::assert_eq;

// Merge-safety anchor: the initial and older scan limits must not strand a turn's terminal row.
#[path = "pagination_scan_tests.rs"]
mod scan_limits;

pub(super) async fn completed_history_app(
    names: &[&str],
) -> Result<(Box<App>, tempfile::TempDir, ThreadId)> {
    let mut app = make_test_app().await;
    let codex_home = tempdir()?;
    app.config.codex_home = codex_home.path().to_path_buf().abs();
    app.config.sqlite = SqliteConfig::new_for_testing(codex_home.path().abs());
    // The inline scrollback row cap fixes the page boundary used by this regression.
    app.local_settings.tui.alternate_screen = codex_config::types::AltScreenMode::Never;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(2);
    let completed_at = chrono::Local
        .with_ymd_and_hms(
            /*year*/ 2000, /*month*/ 9, /*day*/ 6, /*hour*/ 14,
            /*min*/ 32, /*sec*/ 0,
        )
        .single()
        .expect("unambiguous local completion time");
    let timestamp = completed_at.to_rfc3339();
    let filename_timestamp = "2000-09-06T14-32-00";
    let thread_id = create_fake_rollout(
        codex_home.path(),
        filename_timestamp,
        &timestamp,
        "completed pagination",
        Some(app.config.model_provider_id.as_str()),
        /*git_info*/ None,
    )
    .map_err(|error| color_eyre::eyre::eyre!(error))?;
    let path = rollout_path(codex_home.path(), filename_timestamp, &thread_id);
    let thread_id = ThreadId::from_string(&thread_id)?;
    let mut records = std::fs::read_to_string(&path)?
        .lines()
        .take(/*n*/ 1)
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?;
    for (index, name) in names.iter().enumerate() {
        let turn_id = format!("turn-{index}");
        let finished = completed_at.timestamp() + index as i64 * 60;
        let mut events = vec![EventMsg::TurnStarted(TurnStartedEvent {
            turn_attribution: None,
            turn_id: turn_id.clone(),
            root_turn_id: None,
            trace_id: None,
            started_at: Some(finished - 125),
            model_context_window: None,
            collaboration_mode_kind: Default::default(),
        })];
        let items = [
            TurnItem::UserMessage(UserMessageItem {
                id: format!("prompt-{index}"),
                client_id: None,
                content: vec![CoreUserInput::Text {
                    text: format!("{name} prompt"),
                    text_elements: Vec::new(),
                }],
            }),
            TurnItem::AgentMessage(AgentMessageItem {
                id: format!("answer-{index}"),
                content: vec![AgentMessageContent::Text {
                    text: format!("{name} answer"),
                }],
                phase: None,
                memory_citation: None,
                delivery: None,
                questions: None,
            }),
        ];
        events.extend(items.into_iter().map(|item| {
            EventMsg::ItemCompleted(ItemCompletedEvent {
                content_token_count: None,
                thread_id,
                turn_id: turn_id.clone(),
                item,
                started_at_ms: None,
                completed_at_ms: finished * 1_000,
            })
        }));
        events.push(EventMsg::TurnComplete(TurnCompleteEvent {
            root_turn_id: None,
            turn_id,
            last_agent_message: Some(format!("{name} answer")),
            error: None,
            started_at: Some(finished - 125),
            completed_at: Some(finished),
            duration_ms: Some(125_000),
            time_to_first_token_ms: None,
        }));
        for event in events {
            records.push(serde_json::json!({
                "timestamp": timestamp,
                "ordinal": records.len(),
                "type": "event_msg",
                "payload": event,
            }));
        }
    }
    let records = records
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, format!("{records}\n"))?;
    Ok((app, codex_home, thread_id))
}

pub(super) fn transcript_overlay(app: &mut App) -> &mut crate::pager_overlay::TranscriptOverlay {
    let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
        panic!("expected an open transcript overlay");
    };
    overlay
}

pub(super) async fn replay_fixed_page(
    app: &mut App,
    server: &mut AppServerSession,
    thread_id: ThreadId,
    max_rows: usize,
) -> Result<()> {
    app.local_settings.tui.alternate_screen = codex_config::types::AltScreenMode::Never;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(max_rows);
    let started = server
        .resume_thread_with_window(
            &app.local_settings,
            app.config.clone(),
            thread_id,
            ResumeModelSettings::RestoreFromThread,
            crate::resume_permissions::ResumePermissions::default(),
            Some(ResumeWindow::FreshInstance),
        )
        .await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await
}

pub(super) fn interrupted_turn(id: &str) -> EventMsg {
    EventMsg::TurnAborted(TurnAbortedEvent {
        root_turn_id: None,
        turn_id: Some(id.into()),
        reason: TurnAbortReason::Interrupted,
        error: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    })
}

pub(super) fn completed_turn(id: &str, error: Option<ErrorEvent>) -> EventMsg {
    EventMsg::TurnComplete(TurnCompleteEvent {
        root_turn_id: None,
        turn_id: id.to_string(),
        last_agent_message: None,
        error,
        started_at: None,
        completed_at: None,
        duration_ms: Some(65_000),
        time_to_first_token_ms: None,
    })
}

// Merge-safety anchor: page historical errors and interruptions with their own turns,
// even when all the turn headers fit in the initial fixed window.
#[tokio::test]
async fn paged_notices_follow_their_own_turns_once() -> Result<()> {
    for late_item in [false, true] {
        Box::pin(check_paged_notices(late_item)).await?;
    }
    Ok(())
}

async fn check_paged_notices(late_item: bool) -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let (thread_id, path) = create_prompt_edit_rollout(&app.config, &[], None).await?;
    for id in ["earlier", "alpha", "beta", "gamma", "delta"] {
        append_turn_start(&path, id).await?;
        append_item(
            &path,
            thread_id,
            id,
            TurnItem::UserMessage(UserMessageItem {
                id: format!("prompt-{id}"),
                client_id: None,
                content: vec![CoreUserInput::Text {
                    text: format!("message-{id}"),
                    text_elements: Vec::new(),
                }],
            }),
        )
        .await?;
        let event = match id {
            "alpha" => interrupted_turn(id),
            "beta" => completed_turn(
                id,
                Some(ErrorEvent {
                    message: "beta failed".into(),
                    codex_error_info: None,
                    misalignment: None,
                }),
            ),
            _ => completed_turn(id, None),
        };
        codex_rollout::append_rollout_item_to_path(&path, &RolloutItem::EventMsg(event)).await?;
    }
    if late_item {
        append_item(
            &path,
            thread_id,
            "earlier",
            TurnItem::AgentMessage(AgentMessageItem {
                id: "late".into(),
                content: vec![AgentMessageContent::Text {
                    text: "late answer".into(),
                }],
                phase: None,
                memory_citation: None,
                delivery: None,
                questions: None,
            }),
        )
        .await?;
    }
    let (mut server, requests, proxy) = start_recording_app_server(&app.config, None, None).await?;
    replay_fixed_page(&mut app, &mut server, thread_id, 1).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let first = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    assert!(first.contains(if late_item {
        "late answer"
    } else {
        "message-delta"
    }));
    assert!(!first.contains("Conversation interrupted"));
    assert!(!first.contains("beta failed"));

    assert!(app.request_older_history_page(&mut server, thread_id));
    let page = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            if matches!(event, AppEvent::OlderThreadHistoryLoaded { .. }) {
                return event;
            }
        }
        panic!("missing older page")
    })
    .await?;
    Box::pin(app.handle_event(&mut tui, &mut server, page)).await?;
    let all = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    let reads = recorded_params(&requests, "thread/items/list");
    if late_item {
        assert_eq!(reads.len(), 3);
        assert_eq!(reads[1]["turnId"], "alpha");
        assert_eq!(reads[1]["limit"], 1);
        assert_eq!(reads[1]["cursor"], reads[2]["cursor"]);
        assert_eq!(reads[1]["historyWindow"], reads[0]["historyWindow"]);
    } else {
        assert_eq!(reads.len(), 2);
    }
    let mut remaining = all.as_str();
    for text in [
        "message-alpha",
        "Conversation interrupted",
        "message-beta",
        "beta failed",
        "message-gamma",
        "message-delta",
    ] {
        assert_eq!(all.matches(text).count(), 1, "{all}");
        remaining = remaining.split_once(text).expect("ordered transcript").1;
    }
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn fixed_itemless_turn_replays_saved_duration_without_fetching_items() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let (thread_id, path) = create_prompt_edit_rollout(&app.config, &[], None).await?;
    append_turn_start(&path, "cut").await?;
    append_checkpoint(&path).await?;
    codex_rollout::append_rollout_item_to_path(
        &path,
        &RolloutItem::EventMsg(completed_turn("cut", None)),
    )
    .await?;
    let (mut server, requests, proxy) = start_recording_app_server(&app.config, None, None).await?;
    replay_fixed_page(&mut app, &mut server, thread_id, 1).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let rendered = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_eq!(rendered.matches("1m 5s").count(), 1, "{rendered}");
    assert!(recorded_params(&requests, "thread/items/list").is_empty());
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn older_pagination_completion_footers_follow_answers_without_overlap_duplicates()
-> Result<()> {
    let (mut app, codex_home, thread_id) =
        completed_history_app(&["Oldest", "Middle", "Newest"]).await?;
    // A completed answer and a later prompt may share an ID across turns.
    let path = rollout_path(
        codex_home.path(),
        "2000-09-06T14-32-00",
        &thread_id.to_string(),
    );
    std::fs::write(
        &path,
        std::fs::read_to_string(&path)?.replace("answer-0", "prompt-1"),
    )?;
    let (mut app_server, _requests, proxy) = start_recording_app_server(
        &app.config,
        /*blocked_thread_list*/ None,
        /*failed_thread_name*/ None,
    )
    .await?;
    let started = app_server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            thread_id,
            crate::app_server_session::ResumeModelSettings::RestoreFromThread,
        )
        .await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    // Snapshot only the prepended pages; the newest turn is already hydrated in the store.
    app.local_settings.tui.terminal_resize_reflow_max_rows = None;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);
    let mut overlapping_answer = None;
    let mut snapshots = Vec::new();
    for limit in [1, 100] {
        let (cursor, _) = app_server
            .begin_older_history_page(thread_id)
            .expect("older page");
        let mut page: ThreadItemsListResponse = app_server
            .thread_items_page(
                thread_id,
                /*turn_id*/ None,
                Some(cursor.clone()),
                limit,
            )
            .await?;
        if let Some(answer) = overlapping_answer.take() {
            // The later response repeats the preceding page's completed answer.
            page.data.insert(/*index*/ 0, answer);
        } else {
            overlapping_answer = page.data.first().cloned();
        }
        app.handle_older_history_page(&mut tui, &mut app_server, thread_id, &cursor, Ok(page))
            .await?;
        snapshots.push(
            app.render_transcript_lines_for_reflow(/*width*/ 80)
                .lines
                .iter()
                .map(rendered_line_text)
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    // Canonicalize the fixture's afternoon clock while retaining minute differences.
    let afternoon_clock = regex_lite::Regex::new(r"at 14:(\d\d)").unwrap();
    insta::assert_snapshot!(afternoon_clock.replace_all(
        &snapshots.join("\n\n--- next overlapping page ---\n\n"),
        "at 2:$1 PM",
    ));
    app_server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn beginning_navigation_holds_the_view_until_the_last_page_arrives() -> Result<()> {
    for initial_scroll in [0, -1] {
        let (mut app, _codex_home, thread_id) =
            completed_history_app(&["Oldest", "Middle", "Newest"]).await?;
        let (mut app_server, _requests, proxy) = start_recording_app_server(
            &app.config,
            /*blocked_thread_list*/ None,
            /*failed_thread_name*/ None,
        )
        .await?;
        let started = app_server
            .resume_thread(
                &app.local_settings,
                app.config.clone(),
                thread_id,
                crate::app_server_session::ResumeModelSettings::RestoreFromThread,
            )
            .await?;
        app.transcript_cells = crate::thread_transcript::thread_items_to_transcript_cells(
            Some(thread_id),
            &app.config.cwd,
            started.turns.iter().flat_map(Turn::item_payloads).cloned(),
            crate::thread_transcript::RawReasoningVisibility::Hidden,
            Some(&app.config),
        );
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await?;
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        app.app_event_tx = crate::app_event_sender::AppEventSender::new(event_tx);
        app.scrollback_has_older_history = app_server.has_older_history(thread_id);
        let mut tui = crate::tui::test_support::make_test_tui()?;
        app.open_transcript_overlay(&mut tui);
        let render = |app: &mut App| {
            let area = Rect::new(
                /*x*/ 0, /*y*/ 0, /*width*/ 80, /*height*/ 8,
            );
            let mut buffer = Buffer::empty(area);
            transcript_overlay(app).render(area, &mut buffer);
            // Compare transcript rows, not the loading indicator in the pager footer.
            crate::app::test_support::buffer_text(&buffer)
                .lines()
                .skip(1)
                .take(3)
                .collect::<Vec<_>>()
                .join("\n")
        };
        render(&mut app);
        if initial_scroll != 0 {
            transcript_overlay(&mut app).scroll(initial_scroll);
        }
        let before = render(&mut app);

        // Hold a small first page so the test can inspect each request/completion boundary.
        let (cursor, _) = app_server
            .begin_older_history_page(thread_id)
            .expect("older page");
        let first_page = app_server
            .thread_items_page(
                thread_id,
                /*turn_id*/ None,
                Some(cursor.clone()),
                /*limit*/ 1,
            )
            .await?;
        let final_cursor = first_page.next_cursor.clone().expect("another older page");
        transcript_overlay(&mut app).handle_event(&mut tui, TuiEvent::Key(KeyCode::Home.into()))?;
        assert_eq!(
            (
                render(&mut app),
                transcript_overlay(&mut app).history_state()
            ),
            (before.clone(), TranscriptHistoryState::LoadingBeginning),
        );
        app.handle_older_history_page(
            &mut tui,
            &mut app_server,
            thread_id,
            &cursor,
            Ok(first_page),
        )
        .await?;
        assert!(app_server.is_older_history_page_pending(thread_id, &final_cursor));
        let final_event = tokio::time::timeout(Duration::from_secs(/*secs*/ 5), event_rx.recv())
            .await?
            .expect("final page completion");
        assert!(matches!(
            &final_event,
            AppEvent::OlderThreadHistoryLoaded { result: Ok(page), .. }
                if page.next_cursor.is_none()
        ));
        // A draw while the completion is waiting must leave the viewport and loading intent intact.
        assert_eq!(
            (
                render(&mut app),
                transcript_overlay(&mut app).history_state()
            ),
            (before, TranscriptHistoryState::LoadingBeginning),
        );
        Box::pin(app.handle_event(&mut tui, &mut app_server, final_event)).await?;
        let visible = render(&mut app);
        assert!(visible.contains("Oldest prompt"), "visible: {visible}");
        assert_eq!(
            (
                transcript_overlay(&mut app).history_state(),
                transcript_overlay(&mut app).is_scrolled_to_bottom(),
                app_server.has_older_history(thread_id),
            ),
            (TranscriptHistoryState::Complete, false, false),
        );
        app_server.shutdown().await?;
        proxy.await??;
    }
    Ok(())
}

#[tokio::test]
async fn returning_to_latest_retains_pending_pages_without_continuing_to_the_beginning()
-> Result<()> {
    let (mut app, _codex_home, thread_id) =
        completed_history_app(&["Oldest", "Middle", "Newest"]).await?;
    let (mut app_server, _requests, proxy) = start_recording_app_server(
        &app.config,
        /*blocked_thread_list*/ None,
        /*failed_thread_name*/ None,
    )
    .await?;
    let started = app_server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            thread_id,
            crate::app_server_session::ResumeModelSettings::RestoreFromThread,
        )
        .await?;
    app.transcript_cells = crate::thread_transcript::thread_items_to_transcript_cells(
        Some(thread_id),
        &app.config.cwd,
        started.turns.iter().flat_map(Turn::item_payloads).cloned(),
        crate::thread_transcript::RawReasoningVisibility::Hidden,
        Some(&app.config),
    );
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.scrollback_has_older_history = app_server.has_older_history(thread_id);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);

    for (limit, expected_history) in [
        (1, TranscriptHistoryState::Partial),
        (100, TranscriptHistoryState::Complete),
    ] {
        transcript_overlay(&mut app).handle_event(&mut tui, TuiEvent::Key(KeyCode::Home.into()))?;
        let (cursor, _) = app_server
            .begin_older_history_page(thread_id)
            .expect("older page");
        let page = app_server
            .thread_items_page(
                thread_id,
                /*turn_id*/ None,
                Some(cursor.clone()),
                limit,
            )
            .await?;
        let next_cursor = page.next_cursor.clone();
        let before = app.transcript_cells.len();
        transcript_overlay(&mut app).handle_event(&mut tui, TuiEvent::Key(KeyCode::End.into()))?;
        app.handle_older_history_page(&mut tui, &mut app_server, thread_id, &cursor, Ok(page))
            .await?;
        assert!(
            app.transcript_cells.len() > before,
            "received history is retained"
        );
        assert_eq!(
            (
                transcript_overlay(&mut app).history_state(),
                transcript_overlay(&mut app).is_scrolled_to_bottom()
            ),
            (expected_history, true),
        );
        if let Some(next_cursor) = next_cursor {
            assert!(!app_server.is_older_history_page_pending(thread_id, &next_cursor));
        }
    }
    app_server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn stale_history_completions_preserve_the_current_request_and_failure_can_retry() -> Result<()>
{
    let (mut app, _codex_home, thread_id) =
        completed_history_app(&["Oldest", "Middle", "Newest"]).await?;
    let (mut app_server, _requests, proxy) = start_recording_app_server(
        &app.config,
        /*blocked_thread_list*/ None,
        /*failed_thread_name*/ None,
    )
    .await?;
    let started = app_server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            thread_id,
            crate::app_server_session::ResumeModelSettings::RestoreFromThread,
        )
        .await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.scrollback_has_older_history = app_server.has_older_history(thread_id);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.open_transcript_overlay(&mut tui);
    transcript_overlay(&mut app).set_history_state(TranscriptHistoryState::LoadingBeginning);
    let (cursor, _) = app_server
        .begin_older_history_page(thread_id)
        .expect("older page");
    let page = app_server
        .thread_items_page(
            thread_id,
            /*turn_id*/ None,
            Some(cursor.clone()),
            /*limit*/ 1,
        )
        .await?;
    for result in [Ok(page.clone()), Err("obsolete request failed".to_string())] {
        app.handle_older_history_page(
            &mut tui,
            &mut app_server,
            thread_id,
            "obsolete-cursor",
            result,
        )
        .await?;
        assert_eq!(
            (
                app.transcript_cells.len(),
                transcript_overlay(&mut app).history_state(),
                app_server.is_older_history_page_pending(thread_id, &cursor),
            ),
            (0, TranscriptHistoryState::LoadingBeginning, true),
        );
    }
    let failure = AppEvent::OlderThreadHistoryLoaded {
        thread_id,
        cursor: cursor.clone(),
        result: Err("current request failed".to_string()),
    };
    Box::pin(app.handle_event(&mut tui, &mut app_server, failure)).await?;
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
        .await?;
    assert_eq!(
        (
            transcript_overlay(&mut app).history_state(),
            app_server.is_older_history_page_pending(thread_id, &cursor),
        ),
        (TranscriptHistoryState::Failed, false),
    );
    assert_eq!(
        app_server.begin_older_history_page(thread_id),
        Some((cursor.clone(), None))
    );
    app_server.cancel_older_history_page(thread_id, "obsolete-cursor");
    assert!(app_server.is_older_history_page_pending(thread_id, &cursor));
    let overlay = transcript_overlay(&mut app);
    overlay.set_history_state(TranscriptHistoryState::LoadingOlder);
    overlay.begin_search();
    overlay.handle_event(&mut tui, TuiEvent::Paste("Middle answer".into()))?;
    overlay.draw(&mut tui)?;
    let next_cursor = page.next_cursor.clone().expect("another older page");
    app.handle_older_history_page(&mut tui, &mut app_server, thread_id, &cursor, Ok(page))
        .await?;
    assert_eq!(
        transcript_overlay(&mut app).history_state(),
        TranscriptHistoryState::Partial
    );
    assert!(!app.transcript_cells.is_empty());
    // The received page must be searched before another page can start, even near the top.
    assert!(!app_server.is_older_history_page_pending(thread_id, &next_cursor));
    // A scan can yield at the completion footer before reaching the answer.
    for _ in 0..8 {
        transcript_overlay(&mut app).draw(&mut tui)?;
    }
    let buffer = crate::custom_terminal::test_support::last_rendered_buffer(&tui.terminal);
    let highlighted = buffer
        .content()
        .iter()
        .filter(|cell| cell.modifier.contains(ratatui::style::Modifier::REVERSED))
        .map(ratatui::buffer::Cell::symbol)
        .collect::<String>();
    assert!(highlighted.contains("Middle answer"), "{highlighted}");

    assert_eq!(
        app_server.begin_older_history_page(thread_id),
        Some((next_cursor.clone(), None))
    );
    app.handle_older_history_page(
        &mut tui,
        &mut app_server,
        thread_id,
        &cursor,
        Err("previous page failed late".to_string()),
    )
    .await?;
    assert!(app_server.is_older_history_page_pending(thread_id, &next_cursor));
    let history = transcript_overlay(&mut app).history_state();
    let cell_count = app.transcript_cells.len();
    app.chat_widget.handle_thread_session(test_thread_session(
        ThreadId::new(),
        app.config.cwd.to_path_buf(),
    ));
    app.handle_older_history_page(
        &mut tui,
        &mut app_server,
        thread_id,
        &next_cursor,
        Err("previous thread failed late".to_string()),
    )
    .await?;
    assert_eq!(
        (
            transcript_overlay(&mut app).history_state(),
            app.transcript_cells.len(),
            app_server.is_older_history_page_pending(thread_id, &next_cursor),
        ),
        (history, cell_count, false),
    );
    app_server.shutdown().await?;
    proxy.await??;
    Ok(())
}
