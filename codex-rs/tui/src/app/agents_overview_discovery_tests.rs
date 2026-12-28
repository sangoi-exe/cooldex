//! Demand-driven discovery, cursor retry, and visible Show more behavior.

use super::*;
use crate::app_server_session::ThreadParamsMode;
use codex_app_server_protocol::JSONRPCMessage;
use futures::SinkExt;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

async fn archive_and_receive(
    app: &mut App,
    server: &mut AppServerSession,
    id: ThreadId,
) -> Result<()> {
    server.thread_archive(id).await?;
    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = server.next_event().await.expect("live connection");
            if let AppServerEvent::ServerNotification(notification) = &event.event
                && matches!(notification.as_ref(), ServerNotification::ThreadArchived(archive) if archive.thread_id == id.to_string())
            {
                break event;
            }
        }
    }).await?;
    Box::pin(app.handle_backend_event(server, event)).await;
    Ok(())
}

// Merge-safety anchor: replaying old discovery data cannot dispose of an editor created after reattachment.
#[tokio::test]
async fn discovery_cannot_retire_a_fresh_picker_answer_after_back() -> Result<()> {
    use crate::app::backend_sessions::BackendSessions;
    use crate::app::view_navigation::Direction;

    let (mut app, mut events, _ops) = Box::pin(make_test_app_with_channels()).await;
    app.harness_overrides.cwd = Some(app.config.cwd.to_path_buf());
    crate::legacy_core::config::set_project_trust_level(
        app.config.codex_home.as_path(),
        app.config.cwd.as_path(),
        codex_protocol::config_types::TrustLevel::Trusted,
    )
    .map_err(std::io::Error::other)?;
    let saved = ThreadId::from_string(
        &app_test_support::create_fake_rollout(
            app.config.codex_home.as_path(),
            "2025-01-05T12-00-00",
            "2025-01-05T12:00:00Z",
            "Restored conversation",
            Some(&app.config.model_provider_id),
            None,
        )
        .expect("saved conversation"),
    )?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let first = server.start_thread(&app.config).await?;
    let first_id = first.session.thread_id;
    app.agents_overview
        .blank_sessions
        .insert(first_id, first.clone());
    app.enqueue_primary_thread_session(first.session, first.turns)
        .await?;
    app.record_conversation(server.backend_id());

    // Hold the actual discovery response until the newly attached editor has been parked.
    app.refresh_agents_overview_threads(&server);
    let held = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.expect("discovery response");
            if let AppEvent::AgentsOverviewThreadsLoaded { request_id, result } = event {
                assert_eq!(app.agents_overview.request_id, Some(request_id));
                return (request_id, result.expect("discovery succeeded"));
            }
        }
    })
    .await?;
    archive_and_receive(&mut app, &mut server, saved).await?;
    assert!(app.agents_overview.removed_threads.contains(&saved));
    let outcome = Box::pin(crate::resume_picker::restore_in_picker(
        server.request_view(),
        &app.config,
        Some(first_id),
        saved,
        false,
    ))
    .await?;
    Box::pin(app.apply_resume_picker_outcome(&mut tui, &mut server, outcome)).await?;
    app.record_conversation(server.backend_id());
    assert_eq!(app.current_displayed_thread_id(), Some(saved));
    assert!(!app.agents_overview.removed_threads.contains(&saved));

    app.chat_widget.handle_server_notification(
        ServerNotification::ItemCompleted(
            codex_app_server_protocol::ItemCompletedNotification::new(
                saved.to_string(),
                "fresh-turn".into(),
                ThreadItemPayload::AgentMessage {
                    id: "fresh-question".into(),
                    text: String::new(),
                    phase: None,
                    memory_citation: None,
                    delivery: None,
                    questions: Some(vec![codex_protocol::items::AsyncUserInputQuestion {
                        title: "Which environment?".into(),
                        options: None,
                    }]),
                },
                None,
                0,
            ),
        ),
        None,
    );
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    app.chat_widget.handle_paste("New answer".into());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
    let mut backends = BackendSessions::new(server);
    let slot = backends.displayed;
    Box::pin(app.navigate_views(&mut tui, &mut backends, Direction::Back)).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(first_id));
    assert!(app.agents_overview.input_states[&saved].questions.is_some());
    assert_eq!(app.agents_overview.request_id, Some(held.0));
    app.apply_agents_overview_thread_refresh(backends.session_at(slot), held.0, Ok(held.1));
    assert!(!app.agents_overview.removed_threads.contains(&saved));
    assert!(app.agents_overview.input_states[&saved].questions.is_some());
    Box::pin(app.navigate_views(&mut tui, &mut backends, Direction::Forward)).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(saved));
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(render_bottom_popup(&app.chat_widget, 80).contains("New answer"));
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
    Box::pin(app.navigate_views(&mut tui, &mut backends, Direction::Back)).await?;
    assert!(app.agents_overview.input_states[&saved].questions.is_some());
    // Even when a removal still needs replay for row membership, only the live event owns the editor.
    app.replay_agents_overview_notification(&ServerNotification::ThreadArchived(
        ThreadArchivedNotification {
            thread_id: saved.to_string(),
        },
    ));
    assert!(!app.agents_overview.threads.contains_key(&saved));
    assert!(app.agents_overview.input_states[&saved].questions.is_some());
    archive_and_receive(&mut app, backends.session_at_mut(slot), saved).await?;
    assert!(app.agents_overview.removed_threads.contains(&saved));
    assert!(app.agents_overview.input_states[&saved].questions.is_none());
    backends.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn overview_show_more_refills_archived_rows_and_retries_without_losing_rows() -> Result<()> {
    check_discovery(/*mixed_sources*/ false).await?;
    check_discovery(/*mixed_sources*/ true).await
}

async fn check_discovery(mixed_sources: bool) -> Result<()> {
    let mut app = make_test_app().await;
    let rows: Vec<_> = (0..24)
        .map(|index| {
            let mut thread = overview_thread(
                ThreadId::new(),
                /*parent_thread_id*/ None,
                &format!("Task {index}"),
                ThreadStatus::NotLoaded,
            );
            if mixed_sources && (index == 0 || index >= 21) {
                thread.source = SessionSource::Exec;
            }
            thread.updated_at += 24 - index;
            thread.recency_at = Some(thread.updated_at);
            thread
        })
        .collect();
    let ids: Vec<_> = rows
        .iter()
        .map(|row| ThreadId::from_string(&row.id).unwrap())
        .collect();
    let mut expected: HashMap<_, _> = rows
        .iter()
        .map(|thread| {
            (
                ThreadId::from_string(&thread.id).unwrap(),
                Some(thread.clone()),
            )
        })
        .collect();
    let reopened_pin = overview_thread(
        ThreadId::new(),
        /*parent_thread_id*/ None,
        "Pinned after reopen",
        ThreadStatus::NotLoaded,
    );
    let reopened_pin_id = ThreadId::from_string(&reopened_pin.id).unwrap();
    let show_reopened_pin = Arc::new(AtomicBool::new(false));
    let expected_first_twenty: HashSet<_> = rows[1..21]
        .iter()
        .map(|row| ThreadId::from_string(&row.id).unwrap())
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?;
    let server_show_reopened_pin = Arc::clone(&show_reopened_pin);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut socket = tokio_tungstenite::accept_async(stream).await?;
        let mut cursors = Vec::new();
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let JSONRPCMessage::Request(request) = serde_json::from_str(&text)? else {
                continue;
            };
            let params = request.params.unwrap_or_default();
            let result = match request.method.as_str() {
                "initialize" => json!({"userAgent": "overview-test/1.0"}),
                "thread/loaded/list" => json!({"data": [], "nextCursor": null}),
                "thread/list" => {
                    if params["sortKey"] == "section_position" {
                        assert_eq!(params["sectionId"], codex_state::PINNED_THREAD_SECTION_ID);
                        let interactive = params["sourceKinds"] == json!([]);
                        let cursor = params["cursor"].as_str();
                        let reopened = server_show_reopened_pin.load(Ordering::SeqCst);
                        let data = if reopened && interactive && cursor.is_none() {
                            vec![reopened_pin.clone()]
                        } else if interactive && cursor == Some("pinned-page-2") {
                            vec![rows[1].clone()]
                        } else {
                            Vec::new()
                        };
                        socket
                            .send(Message::Text(
                                json!({
                                    "id": request.id,
                                    "result": {
                                        "data": data,
                                        "nextCursor": (!reopened && interactive && cursor.is_none())
                                            .then_some("pinned-page-2"),
                                    }
                                })
                                .to_string()
                                .into(),
                            ))
                            .await?;
                        continue;
                    }
                    assert_eq!(params["sortKey"], "recency_at");
                    assert_eq!(params["limit"], 10);
                    {
                        let interactive = params["sourceKinds"] == json!([]);
                        let source_rows: Vec<_> = rows
                            .iter()
                            .filter(|row| matches!(row.source, SessionSource::Exec) != interactive)
                            .collect();
                        let cursor = params["cursor"].as_str().unwrap_or("0").parse::<usize>()?;
                        if interactive {
                            cursors.push(cursor);
                        }
                        if !mixed_sources && interactive && cursors == [0, 10] {
                            socket.send(Message::Text(json!({"id": request.id, "error": {"code": -32603, "message": "transient"}}).to_string().into())).await?;
                            continue;
                        }
                        let end = (cursor + 10).min(source_rows.len());
                        json!({"data": source_rows[cursor..end], "nextCursor": (end < source_rows.len()).then(|| end.to_string())})
                    }
                }
                "thread/read" => {
                    let thread = rows
                        .iter()
                        .find(|thread| thread.id == params["threadId"])
                        .unwrap();
                    json!({"thread": thread, "readState": {"revision": "read", "firstUnread": null}})
                }
                "thread/turns/list" => json!({"data": [], "nextCursor": null}),
                method => panic!("unexpected request: {method}"),
            };
            socket
                .send(Message::Text(
                    json!({"id": request.id, "result": result})
                        .to_string()
                        .into(),
                ))
                .await?;
        }
        Ok::<_, color_eyre::Report>(cursors)
    });
    let session = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        crate::connect_remote_app_server(endpoint).await?,
        ThreadParamsMode::Remote,
    );
    let view = app.agents_overview_view(Vec::new(), /*selected_thread_id*/ None);
    app.chat_widget.show_bottom_pane_view(Box::new(view));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    app.app_event_tx = AppEventSender::new(tx);
    app.refresh_agents_overview_threads(&session);
    finish_overview_refresh(&mut app, &session, &mut rx).await;
    assert_eq!(app.agents_overview.threads.len(), 10);
    assert_eq!(app.agents_overview.pinned_thread_ids, Some(vec![ids[1]]));
    assert!(app.agents_overview.discovery.has_more());
    app.track_agents_overview_notification(&ServerNotification::ThreadArchived(
        ThreadArchivedNotification {
            thread_id: ids[0].to_string(),
        },
    ));
    app.remove_agents_overview_thread(ids[0]); // Duplicate local completion must not refill twice.
    expected.remove(&ids[0]);
    app.refresh_agents_overview_threads(&session);
    finish_overview_refresh(&mut app, &session, &mut rx).await;
    if !mixed_sources {
        assert_eq!(app.agents_overview.threads.len(), 9);
        assert!(
            app.agents_overview
                .view_state
                .lock()
                .unwrap()
                .refresh_failed
        );
        app.show_more_agents_overview(&session);
        finish_overview_refresh(&mut app, &session, &mut rx).await;
    }
    assert_eq!(app.agents_overview.threads.len(), 10);
    assert!(app.agents_overview.threads.contains_key(&ids[10]));
    app.show_more_agents_overview(&session);
    finish_overview_refresh(&mut app, &session, &mut rx).await;
    assert_eq!(
        app.agents_overview
            .threads
            .keys()
            .copied()
            .collect::<HashSet<_>>(),
        expected_first_twenty
    );
    // Another client read this older, unloaded task while the center was closed.
    app.agents_overview.unread.insert(ids[19]);
    app.remove_agents_overview_thread(ids[1]);
    expected.remove(&ids[1]);
    app.refresh_agents_overview_threads(&session);
    finish_overview_refresh(&mut app, &session, &mut rx).await;
    assert!(!app.agents_overview.unread.contains(&ids[19]));
    assert_eq!(app.agents_overview.threads.len(), 20);
    assert!(app.agents_overview.threads.contains_key(&ids[21]));
    for &id in &ids[2..22] {
        app.remove_agents_overview_thread(id);
        expected.remove(&id);
    }
    assert!(app.agents_overview.threads.is_empty());
    app.refresh_agents_overview_threads(&session);
    finish_overview_refresh(&mut app, &session, &mut rx).await;
    assert_eq!(app.agents_overview.threads, expected);
    assert!(!app.agents_overview.discovery.has_more());
    app.agents_overview.threads.clear();
    app.agents_overview.pinned_thread_ids = Some(Vec::new());
    app.agents_overview.refill_count = 0;
    show_reopened_pin.store(true, Ordering::SeqCst);
    app.refresh_agents_overview_threads(&session);
    finish_overview_refresh(&mut app, &session, &mut rx).await;
    assert_eq!(
        app.agents_overview.pinned_thread_ids,
        Some(vec![reopened_pin_id])
    );
    assert!(app.agents_overview.threads.contains_key(&reopened_pin_id));
    session.shutdown().await?;
    assert_eq!(
        server.await??,
        if mixed_sources {
            vec![0, 10]
        } else {
            vec![0, 10, 10, 20]
        }
    );
    Ok(())
}
