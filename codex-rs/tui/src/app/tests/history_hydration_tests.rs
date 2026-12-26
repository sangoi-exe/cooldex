//! Public history requests preserve bounded metadata loading, cursor ownership and retry settings.

use super::disconnect::serve_reconnect_requests;
use super::session_lifecycle_requests::recorded_params;
use super::session_lifecycle_requests::start_recording_app_server;
use super::*;
use crate::app_event::TranscriptExportDestination;
use crate::app_server_session::HistoryHydrationScope;
use crate::app_server_session::ResumeWindow;
use crate::legacy_core::config::TerminalResizeReflowMaxRows;
use crate::session_start::SessionStartAction;
use crate::session_start::SessionStartConfig;
use crate::session_start::SessionStartOutcome;
use crate::session_start::complete_session_start;
use app_test_support::create_fake_rollout;
use app_test_support::rollout_path;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::ThreadItemsListResponse;
use codex_app_server_protocol::ThreadReadParams;
use codex_app_server_protocol::ThreadResumeHistoryWindow;
use codex_app_server_protocol::ThreadResumeParams;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::TurnItemsView;
use codex_protocol::items::FunctionCallOutputItem;
use codex_protocol::items::TurnItem;
use codex_protocol::items::UserMessageItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::user_input::UserInput as CoreUserInput;
use codex_state::SqliteConfig;
use pretty_assertions::assert_eq;
use pretty_assertions::assert_ne;
use serde_json::json;
use tokio::net::TcpListener;

// Merge-safety anchor: a persisted export must finish paging without substituting the visible excerpt or a legacy read.
#[derive(Clone, Copy)]
enum ExportPages {
    TurnStarted,
    ItemCycle,
    RepeatedTurn,
    Orphan,
    FailedFetch,
    Complete,
}

async fn export_with_pages(pages: ExportPages, path: PathBuf) -> Result<Result<(), String>> {
    let mut app = make_test_app().await;
    let id = ThreadId::new();
    let cwd = app.config.cwd.to_path_buf();
    app.chat_widget
        .handle_thread_session(test_thread_session(id, cwd.clone()));
    app.transcript_cells
        .push(Arc::new(crate::history_cell::new_user_prompt(
            "visible excerpt".into(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let header = |turn_id| {
            let mut turn = test_turn(turn_id, TurnStatus::Completed, Vec::new());
            turn.items_view = TurnItemsView::NotLoaded;
            turn
        };
        let item = |turn_id: &str| {
            let item = ThreadItem::untimed(ThreadItemPayload::UserMessage {
                id: format!("item-{turn_id}"),
                client_id: None,
                content: vec![UserInput::Text {
                    text: turn_id.into(),
                    text_elements: Vec::new(),
                }],
            });
            json!({"turnId": turn_id, "item": item, "startedAtMs": null, "completedAtMs": null})
        };
        serve_reconnect_requests(tokio_tungstenite::accept_async(stream).await?, |request| {
            assert!(!matches!(pages, ExportPages::TurnStarted), "a stale complete export must not request history");
            let params = request.params.unwrap_or_default();
            assert!(params["historyWindow"].is_null());
            let response = match (request.method.as_str(), params["cursor"].as_str()) {
                ("thread/read", _) => {
                    assert_ne!(params["includeTurns"], true);
                    json!({"result": {"thread": {
                        "id": id, "sessionId": id, "preview": "", "ephemeral": false,
                        "historyMode": "paginated", "modelProvider": "test-provider",
                        "createdAt": 1, "updatedAt": 2, "status": {"type": "idle"},
                        "cwd": cwd, "cliVersion": "0.0.0", "source": "cli", "turns": []
                    }}})
                }
                ("thread/turns/list", None) => json!({"result": {
                    "data": [header("new")], "nextCursor": "headers", "backwardsCursor": null
                }}),
                ("thread/items/list", None) => json!({"result": {
                    "data": [item("new")], "nextCursor": "middle", "backwardsCursor": null
                }}),
                ("thread/items/list", Some("middle")) => match pages {
                    ExportPages::FailedFetch => json!({"error": {"code": -32603, "message": "fetch failed"}}),
                    _ => json!({"result": {"data": [], "nextCursor": "last", "backwardsCursor": null}}),
                },
                ("thread/items/list", Some("last")) => match pages {
                    ExportPages::ItemCycle => json!({"result": {"data": [], "nextCursor": "middle", "backwardsCursor": null}}),
                    _ => json!({"result": {"data": [item("old")], "nextCursor": null, "backwardsCursor": null}}),
                },
                ("thread/turns/list", Some("headers")) => {
                    let turns = if matches!(pages, ExportPages::Orphan) {
                        Vec::new()
                    } else {
                        vec![header("old")]
                    };
                    let next = matches!(pages, ExportPages::RepeatedTurn).then_some("headers");
                    json!({"result": {"data": turns, "nextCursor": next, "backwardsCursor": null}})
                }
                other => panic!("unexpected export request: {other:?}"),
            };
            std::future::ready(Some(response))
        }).await
    });
    let mut session = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        crate::connect_remote_app_server(endpoint).await?,
        crate::app_server_session::ThreadParamsMode::Remote,
    );
    let mut tui = crate::tui::test_support::make_test_tui()?;
    if matches!(pages, ExportPages::TurnStarted) {
        app.chat_widget.handle_server_notification(
            turn_started_notification(id, "new"),
            /*replay_kind*/ None,
        );
    }
    let result = app
        .export_transcript(
            &mut tui,
            &mut session,
            TranscriptExportDestination::File(path),
            /*loaded_only*/ false,
        )
        .await;
    session.shutdown().await?;
    server.await??;
    Ok(result)
}

#[tokio::test]
async fn complete_export_refuses_a_new_turn_before_hydration() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("conversation.md");
    let error = export_with_pages(ExportPages::TurnStarted, path.clone())
        .await?
        .unwrap_err();
    assert!(error.contains("A turn started"), "{error}");
    assert!(!path.try_exists()?);
    Ok(())
}

#[tokio::test]
async fn durable_export_rejects_history_gaps_before_writing() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("conversation.md");
    for (pages, reason) in [
        (ExportPages::ItemCycle, "repeated a cursor"),
        (ExportPages::RepeatedTurn, "repeated a cursor"),
        (ExportPages::Orphan, "no matching turn"),
        (
            ExportPages::FailedFetch,
            "failed to load a bounded thread item page",
        ),
    ] {
        let error = export_with_pages(pages, path.clone()).await?.unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert!(error.contains("Try /export again"), "{error}");
        assert!(!path.try_exists()?);
    }
    Ok(())
}

#[tokio::test]
async fn durable_export_follows_empty_continuations_in_order() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("conversation.md");
    export_with_pages(ExportPages::Complete, path.clone())
        .await?
        .expect("complete export");
    assert_eq!(
        std::fs::read_to_string(path)?,
        "# Codex conversation\n\n## User\n\nold\n\n## User\n\nnew\n"
    );
    Ok(())
}

#[tokio::test]
async fn fresh_instance_pages_fixed_items_even_without_an_older_turn() -> Result<()> {
    let (mut app, _, _) = make_test_app_with_channels().await;
    app.local_settings.tui.resume_from_last_compaction = true;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1_000);
    let id = ThreadId::new();
    let cwd = app.config.cwd.clone();
    let fixed = json!({"checkpoint": null, "excludedItems": []});
    let mut header = test_turn("only", TurnStatus::Completed, Vec::new());
    header.items_view = TurnItemsView::NotLoaded;
    let thread = json!({
        "id": id, "sessionId": id, "preview": "", "ephemeral": false,
        "historyMode": "paginated", "modelProvider": "test-provider",
        "createdAt": 1, "updatedAt": 2, "status": {"type": "idle"},
        "cwd": cwd, "cliVersion": "0.0.0", "source": "cli", "turns": []
    });
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut pages = [("tip", "new", Some("older")), ("older", "old", None)].into_iter();
        serve_reconnect_requests(tokio_tungstenite::accept_async(stream).await?, |request| {
            let params = request.params.unwrap_or_default();
            let result = match request.method.as_str() {
                "thread/read" => {
                    assert_ne!(params["includeTurns"], true);
                    json!({"thread": thread})
                }
                "thread/resume" => {
                    let params: ThreadResumeParams = serde_json::from_value(params).unwrap();
                    assert!(params.exclude_turns);
                    assert_eq!(params.history_window, Some(ThreadResumeHistoryWindow::LatestCompaction));
                    let page = params.initial_turns_page.expect("fixed initial page");
                    assert_eq!(page.limit, Some(5));
                    assert_eq!(page.sort_direction, Some(SortDirection::Desc));
                    assert_eq!(page.items_view, Some(TurnItemsView::NotLoaded));
                    json!({
                        "thread": thread, "model": "gpt-test", "modelProvider": "test-provider", "cwd": cwd,
                        "approvalPolicy": "never", "approvalsReviewer": "user",
                        "sandbox": {"type": "dangerFullAccess"}, "reasoningEffort": null,
                        "historyWindow": fixed, "itemsBackwardsCursor": "tip",
                        "initialTurnsPage": {"data": [header], "nextCursor": null, "backwardsCursor": null}
                    })
                }
                "thread/items/list" => {
                    let (cursor, item_id, next) = pages.next().expect("only two bounded pages");
                    assert_eq!(params["historyWindow"], fixed);
                    assert_eq!(params["cursor"], cursor);
                    assert_eq!(params["sortDirection"], "desc");
                    assert!(matches!(params["limit"].as_u64(), Some(1..=100)));
                    let item = ThreadItem::untimed(ThreadItemPayload::UserMessage {
                        id: item_id.into(),
                        client_id: None,
                        content: vec![UserInput::Text {
                            text: item_id.into(),
                            text_elements: Vec::new(),
                        }],
                    });
                    json!({"data": [{"turnId": "only", "item": item, "startedAtMs": null, "completedAtMs": null}],
                        "nextCursor": next, "backwardsCursor": null})
                }
                method => panic!("unexpected history request: {method}"),
            };
            std::future::ready(Some(json!({"result": result})))
        }).await
    });
    let mut session = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        crate::connect_remote_app_server(endpoint).await?,
        crate::app_server_session::ThreadParamsMode::Remote,
    );
    let started = session
        .resume_thread_with_window(
            &app.local_settings,
            app.config.clone(),
            id,
            crate::app_server_session::ResumeModelSettings::PreserveExistingThread,
            crate::resume_permissions::ResumePermissions::default(),
            Some(ResumeWindow::FreshInstance),
        )
        .await?;
    assert_eq!(started.turns.len(), 1);
    assert_eq!(started.turns[0].id, "only");
    assert_eq!(
        started.turns[0]
            .items
            .iter()
            .map(ThreadItem::id)
            .collect::<Vec<_>>(),
        vec!["old", "new"]
    );
    assert!(!session.has_older_history(id));
    session.shutdown().await?;
    server.await??;
    Ok(())
}

#[tokio::test]
async fn windowed_resume_reuses_full_seed_and_keeps_fixed_context_on_pages() -> Result<()> {
    let (mut app, _, _) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1);
    let id = ThreadId::new();
    let cwd = app.config.cwd.clone();
    let fixed = json!({"checkpoint": null, "excludedItems": []});
    let later = json!({"checkpoint": {"rolloutId": id, "byteOffset": 123, "ordinal": 3}, "excludedItems": []});
    let seed = test_turn(
        "seed",
        TurnStatus::InProgress,
        ["seed-old", "seed-new", "live-only"]
            .into_iter()
            .map(|id| ThreadItemPayload::UserMessage {
                id: id.into(),
                client_id: None,
                content: vec![UserInput::Text {
                    text: id.into(),
                    text_elements: Vec::new(),
                }],
            })
            .collect(),
    );
    let older = test_turn("older", TurnStatus::Completed, Vec::new());
    let older_item = ThreadItem::untimed(ThreadItemPayload::UserMessage {
        id: "older-item".into(),
        client_id: None,
        content: vec![UserInput::Text {
            text: "older".into(),
            text_elements: Vec::new(),
        }],
    });
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut resumes = 0;
        serve_reconnect_requests(tokio_tungstenite::accept_async(stream).await?, |request| {
            let params = request.params.unwrap_or_default();
            let response = match request.method.as_str() {
                "thread/read" => {
                    assert_ne!(params["includeTurns"], true);
                    json!({"result": {"thread": {
                        "id": id, "sessionId": id, "preview": "", "ephemeral": false,
                        "historyMode": "paginated", "modelProvider": "test-provider",
                        "createdAt": 1, "updatedAt": 2, "status": {"type": "idle"},
                        "cwd": cwd, "cliVersion": "0.0.0", "source": "cli", "turns": []
                    }}})
                }
                "thread/resume" => {
                    resumes += 1;
                    let window = match resumes {
                        1 | 2 => { assert!(params["historyWindow"].is_null()); None }
                        3 => { assert_eq!(params["historyWindow"], json!({"type": "latestCompaction"})); Some(fixed.clone()) }
                        4 => { assert_eq!(params["historyWindow"], json!({"type": "resolved", "window": fixed})); Some(fixed.clone()) }
                        5..=7 => { assert_eq!(params["historyWindow"], json!({"type": "latestCompaction"})); Some(later.clone()) }
                        _ => panic!("unexpected resume"),
                    };
                    let initial = if resumes <= 2 {
                        assert!(params["initialTurnsPage"].is_null());
                        None
                    } else {
                        assert_eq!(params["initialTurnsPage"], json!({"limit": 5, "sortDirection": "desc", "itemsView": "full"}));
                        if resumes == 7 {
                            Some(json!({"data": [], "nextCursor": null, "backwardsCursor": null}))
                        } else {
                            Some(json!({"data": [seed], "nextCursor": "turn-next", "backwardsCursor": null}))
                        }
                    };
                    json!({"result": {
                        "thread": {"id": id, "sessionId": id, "preview": "", "ephemeral": false,
                            "historyMode": "paginated", "modelProvider": "test-provider", "createdAt": 1,
                            "updatedAt": 2, "status": {"type": "idle"}, "cwd": cwd,
                            "cliVersion": "0.0.0", "source": "cli", "turns": []},
                        "model": "gpt-test", "modelProvider": "test-provider", "cwd": cwd,
                        "approvalPolicy": "never", "approvalsReviewer": "user",
                        "sandbox": {"type": "dangerFullAccess"}, "reasoningEffort": null,
                        "historyWindow": if resumes == 6 { None } else { window },
                        "initialTurnsPage": initial, "itemsBackwardsCursor": if resumes <= 2 || resumes == 7 { None } else { Some("item-start") }
                    }})
                }
                "thread/turns/list" if params["historyWindow"].is_null() =>
                    json!({"result": {"data": [], "nextCursor": null, "backwardsCursor": null}}),
                "thread/turns/list" => {
                    assert_eq!(params["historyWindow"], fixed);
                    assert_eq!(params["cursor"], "turn-next");
                    json!({"result": {"data": [older], "nextCursor": null, "backwardsCursor": null}})
                }
                "thread/items/list" if params["historyWindow"].is_null() =>
                    json!({"result": {"data": [], "nextCursor": null, "backwardsCursor": null}}),
                "thread/items/list" => {
                    assert_eq!(params["historyWindow"], fixed);
                    assert_eq!(params["cursor"], "item-start");
                    json!({"result": {"data": [
                        {"turnId": "seed", "item": seed.items[1], "startedAtMs": null, "completedAtMs": null},
                        {"turnId": "seed", "item": seed.items[0], "startedAtMs": null, "completedAtMs": null},
                        {"turnId": "older", "item": older_item, "startedAtMs": null, "completedAtMs": null}
                    ], "nextCursor": null, "backwardsCursor": null}})
                }
                method => panic!("unexpected history request: {method}"),
            };
            std::future::ready(Some(response))
        }).await
    });
    let mut session = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        crate::connect_remote_app_server(endpoint).await?,
        crate::app_server_session::ThreadParamsMode::Remote,
    );
    session
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            id,
            crate::app_server_session::ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    app.local_settings.tui.resume_from_last_compaction = true;
    assert!(
        session
            .refresh_history_after_prompt_edit(
                &app.local_settings,
                app.config.clone(),
                id,
                session.thread_history_window(id).as_ref(),
            )
            .await?
            .is_none()
    );
    session
        .reattach_thread(
            &app.local_settings,
            app.config.clone(),
            id,
            crate::app_server_session::ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    assert_eq!(session.thread_history_window(id), None);
    let mut started = session
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            id,
            crate::app_server_session::ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    assert_eq!(
        started
            .turns
            .iter()
            .flat_map(|turn| turn.items.iter().map(ThreadItem::id))
            .collect::<Vec<_>>(),
        vec!["seed-old", "seed-new", "live-only"]
    );
    assert!(session.has_older_history(id));
    app.local_settings.tui.resume_from_last_compaction = false;
    assert!(
        session
            .refresh_history_after_prompt_edit(
                &app.local_settings,
                app.config.clone(),
                id,
                session.thread_history_window(id).as_ref(),
            )
            .await?
            .is_none()
    );
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    app.app_event_tx = crate::app_event_sender::AppEventSender::new(tx);
    assert!(app.request_older_history_page(&mut session, id));
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await?
        .expect("older page");
    let AppEvent::OlderThreadHistoryLoaded { cursor, result, .. } = event else {
        panic!("expected older page")
    };
    let items = session
        .apply_older_history_page(
            id,
            &cursor,
            result.map_err(color_eyre::eyre::Report::msg)?,
            &mut started.turns,
        )
        .await?
        .expect("the older turn has no unresolved notices");
    assert_eq!(
        items
            .iter()
            .map(|(turn_id, item)| (turn_id.as_str(), item.id()))
            .collect::<Vec<_>>(),
        vec![("older", "older-item")]
    );
    assert_eq!(
        started
            .turns
            .iter()
            .flat_map(|turn| turn.items.iter().map(ThreadItem::id))
            .collect::<Vec<_>>(),
        vec!["older-item", "seed-old", "seed-new", "live-only"]
    );
    app.local_settings.tui.resume_from_last_compaction = false;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1_000);
    let reattached = session
        .reattach_thread(
            &app.local_settings,
            app.config.clone(),
            id,
            crate::app_server_session::ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    assert_eq!(
        reattached
            .turns
            .iter()
            .flat_map(|turn| turn.items.iter().map(ThreadItem::id))
            .collect::<Vec<_>>(),
        vec!["older-item", "seed-old", "seed-new", "live-only"]
    );
    assert_eq!(
        serde_json::to_value(session.thread_history_window(id))?,
        json!({"checkpoint": null, "excludedItems": []})
    );
    app.local_settings.tui.resume_from_last_compaction = true;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1);
    session
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            id,
            crate::app_server_session::ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    let selected = session.thread_history_window(id);
    assert!(
        selected
            .as_ref()
            .and_then(|window| window.checkpoint)
            .is_some()
    );
    app.local_settings.tui.resume_from_last_compaction = false;
    assert!(
        session
            .refresh_history_after_prompt_edit(
                &app.local_settings,
                app.config.clone(),
                id,
                selected.as_ref(),
            )
            .await
            .is_err()
    );
    assert_eq!(session.thread_history_window(id), selected);
    app.local_settings.tui.resume_from_last_compaction = true;
    assert!(
        session
            .read_thread_for_viewing(&app.config, &app.local_settings, id)
            .await
            .is_err()
    );
    let empty = session
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            id,
            crate::app_server_session::ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    assert!(empty.turns.is_empty());
    assert!(!session.has_older_history(id));
    session.shutdown().await?;
    let methods = server.await??;
    assert_eq!(
        methods
            .iter()
            .filter(|method| *method == "thread/items/list")
            .count(),
        4
    );
    Ok(())
}

#[tokio::test]
async fn picker_attachment_keeps_cached_intent_and_uses_preference_for_discovery() -> Result<()> {
    let (mut app, _, _) = make_test_app_with_channels().await;
    let primary = ThreadId::new();
    let fixed = ThreadId::new();
    let external = ThreadId::new();
    let discovered = ThreadId::new();
    let cwd = app.config.cwd.to_path_buf();
    let window = codex_app_server_protocol::ThreadHistoryWindow::default();
    let cached_turn = test_turn(
        "cached",
        TurnStatus::Completed,
        vec![ThreadItemPayload::UserMessage {
            id: "cached-item".into(),
            client_id: None,
            content: vec![UserInput::Text {
                text: "cached history".into(),
                text_elements: Vec::new(),
            }],
        }],
    );
    let fallback_turn = test_turn(
        "fallback",
        TurnStatus::Completed,
        vec![ThreadItemPayload::UserMessage {
            id: "fallback-item".into(),
            client_id: None,
            content: vec![UserInput::Text {
                text: "full history".into(),
                text_elements: Vec::new(),
            }],
        }],
    );
    let primary_session = test_thread_session(primary, cwd.clone());
    app.primary_thread_id = Some(primary);
    app.primary_session_configured = Some(primary_session.clone());
    app.active_thread_id = Some(primary);
    app.chat_widget
        .handle_thread_session(primary_session.clone());
    app.ensure_thread_channel(primary)
        .store
        .lock()
        .await
        .set_session(primary_session, Vec::new());
    let fixed_channel = app.ensure_thread_channel(fixed);
    fixed_channel.mark_replay_only();
    let fixed_store = Arc::clone(&fixed_channel.store);
    fixed_store.lock().await.set_session(
        test_thread_session(fixed, cwd.clone()),
        vec![cached_turn.clone()],
    );
    app.upsert_agent_picker_thread(
        fixed, /*agent_nickname*/ None, /*agent_role*/ None, /*is_closed*/ false,
    );
    let external_channel = app.ensure_thread_channel(external);
    external_channel.mark_external_writer();
    external_channel
        .store
        .lock()
        .await
        .set_session(test_thread_session(external, cwd.clone()), Vec::new());

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?;
    app.app_server_target = AppServerTarget::Remote {
        endpoint: endpoint.clone(),
    };
    let (request_tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let server_window = serde_json::to_value(&window)?;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        serve_reconnect_requests(tokio_tungstenite::accept_async(stream).await?, |request| {
            let params = request.params.unwrap_or_default();
            request_tx.send((request.method.clone(), params.clone())).expect("request observer");
            let id = params["threadId"].as_str().unwrap_or_default();
            let is_fixed = id == fixed.to_string();
            let is_external = id == external.to_string();
            let is_discovered = id == discovered.to_string();
            let thread = |id: ThreadId| json!({
                "id": id, "sessionId": id, "preview": "task", "ephemeral": false,
                "historyMode": "paginated", "modelProvider": "test-provider", "createdAt": 1,
                "updatedAt": 2, "status": {"type": "idle"}, "cwd": cwd,
                "cliVersion": "0.0.0", "source": "cli", "turns": []
            });
            let response = match request.method.as_str() {
                "thread/read" => {
                    assert!(is_fixed || is_external || is_discovered);
                    let include_turns = params["includeTurns"].as_bool().unwrap_or(false);
                    assert!(!include_turns);
                    let id = if is_fixed { fixed } else if is_external { external } else { discovered };
                    json!({"result": {"thread": thread(id), "readState": if is_external {
                        Some(json!({"firstUnread": {"type": "threadStart"}, "revision": "external-revision"}))
                    } else { None }}})
                }
                "thread/turns/list" if is_external => {
                    let mut header = fallback_turn.clone();
                    header.items.clear();
                    header.items_view = codex_app_server_protocol::TurnItemsView::NotLoaded;
                    json!({"result": {"data": [header], "nextCursor": null, "backwardsCursor": null}})
                }
                "thread/items/list" if is_external => json!({"result": {
                    "data": [{"turnId": "fallback", "item": fallback_turn.items[0], "startedAtMs": null, "completedAtMs": null}],
                    "nextCursor": null, "backwardsCursor": "attachment"
                }}),
                "thread/resume" if is_fixed => {
                    assert_eq!(params["historyWindow"], json!({"type": "resolved", "window": server_window}));
                    json!({"error": {"code": -32603, "message": "resume failed"}})
                }
                "thread/resume" if is_external => {
                    assert!(params["historyWindow"].is_null());
                    json!({"error": {"code": -32603, "message": "external writer"}})
                }
                "thread/resume" if is_discovered => {
                    assert_eq!(params["historyWindow"], json!({"type": "latestCompaction"}));
                    assert_eq!(params["initialTurnsPage"]["itemsView"], "full");
                    json!({"result": {
                        "thread": thread(discovered),
                        "model": "gpt-test", "modelProvider": "test-provider", "cwd": cwd,
                        "approvalPolicy": "never", "approvalsReviewer": "user",
                        "sandbox": {"type": "dangerFullAccess"}, "reasoningEffort": null,
                        "historyWindow": server_window,
                        "initialTurnsPage": {"data": [fallback_turn], "nextCursor": null, "backwardsCursor": null}
                    }})
                }
                "thread/goal/get" => json!({"result": {"goal": null}}),
                method => panic!("unexpected picker attachment request: {method}"),
            };
            std::future::ready(Some(response))
        }).await
    });
    let mut session = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        crate::connect_remote_app_server(endpoint).await?,
        crate::app_server_session::ThreadParamsMode::Remote,
    );
    session.set_history_pagination(HashMap::from([
        (
            fixed,
            crate::app_server_session::ThreadHistoryPagination::for_test(
                Some(window.clone()),
                None,
            ),
        ),
        (
            external,
            crate::app_server_session::ThreadHistoryPagination::for_test(None, None),
        ),
        // Metadata can exist before a channel; it must not turn discovery into reattachment.
        (
            discovered,
            crate::app_server_session::ThreadHistoryPagination::for_test(None, None),
        ),
    ]));
    app.local_settings.tui.resume_from_last_compaction = false;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    Box::pin(app.select_agent_thread(&mut tui, &mut session, fixed)).await?;
    assert_eq!(app.chat_widget.thread_id(), Some(fixed));
    assert!(Arc::ptr_eq(
        &fixed_store,
        &app.thread_event_channels[&fixed].store
    ));
    assert_eq!(
        app.thread_event_channels[&fixed].attachment(),
        ThreadEventAttachment::ReplayOnly
    );
    assert_eq!(fixed_store.lock().await.turns, vec![cached_turn]);
    assert_eq!(session.thread_history_window(fixed), Some(window.clone()));

    app.local_settings.tui.resume_from_last_compaction = true;
    assert!(!Box::pin(app.attach_live_thread_for_selection(&mut session, external)).await?);
    assert_eq!(
        app.thread_event_channels[&external].attachment(),
        ThreadEventAttachment::ExternalWriter
    );
    assert_eq!(session.thread_history_window(external), None);
    assert_eq!(
        session.frozen_receipt,
        Some((external, "external-revision".into()))
    );
    assert!(!app.thread_event_channels.contains_key(&discovered));
    assert!(Box::pin(app.attach_live_thread_for_selection(&mut session, discovered)).await?);
    assert_eq!(session.thread_history_window(discovered), Some(window));
    session.shutdown().await?;
    server.await??;

    let recorded = std::iter::from_fn(|| requests.try_recv().ok()).collect::<Vec<_>>();
    let reads = |id: ThreadId| {
        recorded
            .iter()
            .filter(|(method, params)| {
                method == "thread/read" && params["threadId"] == id.to_string()
            })
            .map(|(_, params)| params["includeTurns"].as_bool().unwrap_or(false))
            .collect::<Vec<_>>()
    };
    assert_eq!(reads(fixed), vec![false, false]);
    assert_eq!(reads(external), vec![false, false]);
    assert_eq!(reads(discovered), vec![false]);
    Ok(())
}

async fn history_fixture(
    item_counts: &[usize],
) -> Result<(Box<App>, tempfile::TempDir, SessionTarget)> {
    let mut app = make_test_app().await;
    let codex_home = tempdir()?;
    app.config.codex_home = codex_home.path().to_path_buf().abs();
    app.config.sqlite = SqliteConfig::new_for_testing(codex_home.path().abs());
    let filename_timestamp = "2026-01-02T00-00-00";
    let timestamp = "2026-01-02T00:00:00Z";
    let id = create_fake_rollout(
        codex_home.path(),
        filename_timestamp,
        timestamp,
        "history hydration",
        Some(app.config.model_provider_id.as_str()),
        /*git_info*/ None,
    )
    .map_err(|error| color_eyre::eyre::eyre!(error))?;
    let thread_id = ThreadId::from_string(&id)?;
    let path = rollout_path(codex_home.path(), filename_timestamp, &id);
    let mut records = std::fs::read_to_string(&path)?
        .lines()
        .take(/*n*/ 1)
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?;
    for (index, count) in item_counts.iter().enumerate() {
        let turn_id = format!("turn-{index}");
        let mut events = vec![EventMsg::TurnStarted(TurnStartedEvent {
            turn_attribution: None,
            turn_id: turn_id.clone(),
            root_turn_id: None,
            trace_id: None,
            started_at: None,
            model_context_window: None,
            collaboration_mode_kind: Default::default(),
        })];
        for item in 0..*count {
            events.push(EventMsg::ItemCompleted(ItemCompletedEvent {
                content_token_count: None,
                thread_id,
                turn_id: turn_id.clone(),
                started_at_ms: None,
                completed_at_ms: 0,
                item: TurnItem::UserMessage(UserMessageItem {
                    id: format!("item-{index}-{item}"),
                    client_id: None,
                    content: vec![CoreUserInput::Text {
                        text: format!("prompt {index} {item}"),
                        text_elements: Vec::new(),
                    }],
                }),
            }));
        }
        events.push(EventMsg::TurnComplete(TurnCompleteEvent {
            root_turn_id: None,
            turn_id,
            last_agent_message: None,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        }));
        for event in events {
            records.push(serde_json::json!({
                "timestamp": timestamp, "ordinal": records.len(),
                "type": "event_msg", "payload": event,
            }));
        }
    }
    let contents = records
        .into_iter()
        .map(|record| record.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, format!("{contents}\n"))?;
    let target = SessionTarget {
        backend_id: crate::backend_id::BackendId::new(),
        path: Some(path),
        thread_id,
        cwd: None,
    };
    Ok((app, codex_home, target))
}

#[test]
fn dynamic_read_thread_requests_only_the_newest_items_for_each_turn() -> Result<()> {
    const TEST_STACK_SIZE_BYTES: usize = 32 * 1024 * 1024;

    // The embedded fixture bypasses the executable's thread-stack setup.
    let handle = std::thread::Builder::new()
        .stack_size(TEST_STACK_SIZE_BYTES)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(read_thread_newest_items_fixture())
        })?;
    match handle.join() {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

async fn read_thread_newest_items_fixture() -> Result<()> {
    let (app, _codex_home, target) = history_fixture(&[25, 25]).await?;
    let path = target.path.as_ref().expect("rollout path");
    let mut records = std::fs::read_to_string(path)?
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?;
    for record in &mut records {
        let id = record
            .pointer("/payload/item/id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        if let Some(id) = id.filter(|id| id == "item-0-24" || id == "item-1-24") {
            record["payload"]["item"] =
                serde_json::to_value(TurnItem::FunctionCallOutput(FunctionCallOutputItem {
                    id,
                    name: "test".to_string(),
                    namespace: None,
                    output: FunctionCallOutputBody::Text("details".to_string()),
                }))?;
        }
    }
    let contents = records
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, format!("{contents}\n"))?;

    let (mut server, requests, proxy) = start_recording_app_server(
        &app.config,
        /*blocked_thread_list*/ None,
        /*failed_thread_name*/ None,
    )
    .await?;
    let _: ThreadResumeResponse = server
        .request_handle()
        .request_typed(ClientRequest::ThreadResume {
            request_id: server.next_request_id(),
            params: ThreadResumeParams {
                thread_id: target.thread_id.to_string(),
                exclude_turns: true,
                ..ThreadResumeParams::default()
            },
        })
        .await?;

    for include_outputs in [false, true] {
        requests.lock().unwrap().clear();
        let (_status_sender, status_updates) = tokio::sync::broadcast::channel(/*capacity*/ 1);
        let response = crate::dynamic_tools::execute(
            server.request_handle(),
            codex_app_server_protocol::DynamicToolCallParams {
                thread_id: target.thread_id.to_string(),
                turn_id: "turn-1".to_string(),
                call_id: "read-history".to_string(),
                namespace: Some(crate::dynamic_tools::NAMESPACE.to_string()),
                tool: "read_thread".to_string(),
                arguments: json!({
                    "threadId": target.thread_id, "turnLimit": 2, "includeOutputs": include_outputs
                }),
            },
            codex_app_server_protocol::ThreadStartParams::default(),
            app.config.features.get().clone(),
            status_updates,
            /*app_event_tx*/ None,
        )
        .await;
        assert!(response.success, "{response:?}");
        let [codex_app_server_protocol::DynamicToolCallOutputContentItem::InputText { text }] =
            response.content_items.as_slice()
        else {
            panic!("expected a JSON text response");
        };
        let read: serde_json::Value = serde_json::from_str(text)?;
        let turns = read["turns"].as_array().expect("turns");
        assert_eq!(turns.len(), 2);
        for (turn, index) in turns.iter().zip([1, 0]) {
            assert_eq!(turn["id"], format!("turn-{index}"));
            let ids = turn["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|item| item["id"].as_str().expect("item ID"))
                .collect::<Vec<_>>();
            let expected = (5..25)
                .map(|item| format!("item-{index}-{item}"))
                .collect::<Vec<_>>();
            assert_eq!(ids, expected);
            let output = &turn["items"][19];
            assert_eq!(output["type"], "functionCallOutput");
            assert_eq!(output.get("output").is_some(), include_outputs);
            if include_outputs {
                assert_eq!(output["output"]["text"], "details");
            }
        }

        let reads = recorded_params(&requests, "thread/read");
        assert_eq!(reads.len(), 1);
        let read_params: ThreadReadParams = serde_json::from_value(reads[0].clone())?;
        assert!(!read_params.include_turns);
        let metadata = recorded_params(&requests, "thread/turns/list");
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata[0]["itemsView"], "notLoaded");
        assert_eq!(metadata[0]["limit"], 2);
        assert_eq!(metadata[0]["sortDirection"], "desc");
        let item_requests = recorded_params(&requests, "thread/items/list");
        assert_eq!(item_requests.len(), 2);
        let mut requested_turns = Vec::new();
        for params in item_requests {
            assert_eq!(params["threadId"], target.thread_id.to_string());
            assert_eq!(params["limit"], 20);
            assert_eq!(params["sortDirection"], "desc");
            assert!(params["cursor"].is_null());
            assert!(params["historyWindow"].is_null());
            requested_turns.push(params["turnId"].as_str().unwrap().to_string());
        }
        requested_turns.sort();
        assert_eq!(requested_turns, vec!["turn-0", "turn-1"]);
    }
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn history_hydration_metadata_tracks_missing_turns_and_stale_completions_keep_new_request()
-> Result<()> {
    let (mut app, _codex_home, target) =
        history_fixture(&[1, 1, 1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 1]).await?;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(1);
    let (mut server, requests, proxy) = start_recording_app_server(
        &app.config,
        /*blocked_thread_list*/ None,
        /*failed_thread_name*/ None,
    )
    .await?;
    // Resume materializes the hand-written rollout into the server's item projection.
    // Exclude turns so the explicit hydration below remains the only history load.
    let _: ThreadResumeResponse = server
        .request_handle()
        .request_typed(ClientRequest::ThreadResume {
            request_id: server.next_request_id(),
            params: ThreadResumeParams {
                thread_id: target.thread_id.to_string(),
                exclude_turns: true,
                ..ThreadResumeParams::default()
            },
        })
        .await?;
    let mut thread = server
        .thread_read(target.thread_id, /*include_turns*/ false)
        .await?;
    server
        .hydrate_initial_thread_history(
            &mut thread,
            /*turn_cursor*/ None,
            /*item_cursor*/ None,
            Some(&app.config),
            Some(&app.local_settings),
            HistoryHydrationScope::Initial,
        )
        .await?;
    assert_eq!(
        thread
            .turns
            .iter()
            .flat_map(|turn| &turn.items)
            .map(codex_app_server_protocol::ThreadItem::id)
            .collect::<Vec<_>>(),
        vec!["item-12-0"]
    );
    let (old_cursor, _) = server
        .begin_older_history_page(target.thread_id)
        .expect("older page");
    let page = server
        .thread_items_page(
            target.thread_id,
            /*turn_id*/ None,
            Some(old_cursor.clone()),
            /*limit*/ 2,
        )
        .await?;
    let items = server
        .apply_older_history_page(target.thread_id, &old_cursor, page, &mut thread.turns)
        .await?
        .expect("the page fits the notice scan allowance");
    assert_eq!(
        items
            .iter()
            .map(|(turn_id, item)| (turn_id.as_str(), item.id()))
            .collect::<Vec<_>>(),
        vec![("turn-3", "item-3-0"), ("turn-5", "item-5-0")]
    );
    assert_eq!(
        thread
            .turns
            .iter()
            .flat_map(|turn| &turn.items)
            .map(codex_app_server_protocol::ThreadItem::id)
            .collect::<Vec<_>>(),
        vec!["item-3-0", "item-5-0", "item-12-0"]
    );
    let metadata = recorded_params(&requests, "thread/turns/list");
    assert_eq!(
        metadata
            .iter()
            .map(|params| params["limit"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![5, 2, 2, 1]
    );
    assert_eq!(
        recorded_params(&requests, "thread/read")
            .into_iter()
            .map(serde_json::from_value::<ThreadReadParams>)
            .collect::<Result<Vec<_>, _>>()?,
        vec![ThreadReadParams {
            thread_id: target.thread_id.to_string(),
            include_turns: false,
        }]
    );

    let (cursor, _) = server
        .begin_older_history_page(target.thread_id)
        .expect("next page");
    assert_ne!(old_cursor, cursor);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    // The response is stale even when its thread is no longer displayed. Ignore its error first.
    for result in [
        Err("obsolete transport failure".to_string()),
        Ok(ThreadItemsListResponse {
            data: Vec::new(),
            next_cursor: None,
            backwards_cursor: None,
        }),
    ] {
        app.handle_event(
            &mut tui,
            &mut server,
            AppEvent::OlderThreadHistoryLoaded {
                thread_id: target.thread_id,
                cursor: old_cursor.clone(),
                result,
            },
        )
        .await?;
        assert!(server.is_older_history_page_pending(target.thread_id, &cursor));
    }
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn history_hydration_archived_retry_uses_first_attempt_runtime_settings() -> Result<()> {
    for action in [
        SessionStartAction::Resume(
            crate::app_server_session::ResumeModelSettings::RestoreFromThread,
            crate::resume_permissions::ResumePermissions::default(),
        ),
        SessionStartAction::Fork(crate::app_server_session::ForkPermissionMode::InheritSaved),
    ] {
        let (mut app, codex_home, mut target) = history_fixture(&[500]).await?;
        app.config.tui_alternate_screen = codex_config::types::AltScreenMode::Always;
        app.config.terminal_resize_reflow.max_rows = TerminalResizeReflowMaxRows::Limit(1);
        app.local_settings = crate::local_settings::LocalSettings::from(&app.config);
        let active_path = target.path.take().unwrap();
        let archived = codex_home.path().join("archived_sessions");
        std::fs::create_dir_all(&archived)?;
        let path = archived.join(active_path.file_name().unwrap());
        std::fs::rename(active_path, &path)?;
        target.path = Some(path);
        let (mut server, requests, proxy) = start_recording_app_server(
            &app.config,
            /*blocked_thread_list*/ None,
            /*failed_thread_name*/ None,
        )
        .await?;
        let initial = match action {
            SessionStartAction::Resume(settings, _) => {
                server
                    .resume_thread(
                        &app.local_settings,
                        app.config.clone(),
                        target.thread_id,
                        settings,
                    )
                    .await
            }
            SessionStartAction::Fork(permission) => {
                server
                    .fork_thread_with_permission_mode(
                        &app.local_settings,
                        app.config.clone(),
                        target.thread_id,
                        permission,
                    )
                    .await
            }
        };
        assert!(initial.is_err());
        target.backend_id = server.backend_id();
        let outcome = complete_session_start(
            &mut server,
            SessionStartConfig {
                config: &app.config,
                local_settings: &app.local_settings,
            },
            &app.app_server_target,
            &target,
            action,
            initial,
            async || Ok(crate::unarchive_prompt::UnarchiveChoice::Unarchive),
        )
        .await?;
        let SessionStartOutcome::Started(started) = outcome else {
            panic!("retry starts session")
        };
        let count = started
            .turns
            .iter()
            .map(|turn| turn.items.len())
            .sum::<usize>();
        assert_eq!(count, 1);
        assert!(server.has_older_history(started.session.thread_id));
        let item_requests = recorded_params(&requests, "thread/items/list");
        let initial_limit = item_requests[0]["limit"].as_u64().unwrap();
        assert_eq!(initial_limit, 1);
        assert_eq!(recorded_params(&requests, "thread/unarchive").len(), 1);
        server.shutdown().await?;
        proxy.await??;
    }
    Ok(())
}
