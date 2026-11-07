use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_mock_responses_server_repeating_assistant;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadItemsListParams;
use codex_app_server_protocol::ThreadItemsListResponse;
use codex_app_server_protocol::ThreadRealtimeItemContent;
use codex_app_server_protocol::ThreadResumeHistoryWindow;
use codex_app_server_protocol::ThreadResumeInitialTurnsPageParams;
use codex_app_server_protocol::ThreadResumeParams;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::ThreadTimelineEntry;
use codex_app_server_protocol::ThreadTimelineListParams;
use codex_app_server_protocol::ThreadTimelineListResponse;
use codex_app_server_protocol::ThreadTurnsListParams;
use codex_app_server_protocol::ThreadTurnsListResponse;
use codex_app_server_protocol::TurnItemsView;
use codex_protocol::ThreadId;
use codex_protocol::items::TurnItem;
use codex_protocol::items::UserMessageItem;
use codex_protocol::models::BaseInstructions;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadMemoryMode;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnStartedEvent;
use codex_protocol::realtime::RealtimeItem;
use codex_protocol::realtime::RealtimeItemContent;
use codex_protocol::realtime::RealtimeTranscriptRole;
use codex_protocol::user_input::UserInput;
use codex_rollout::CompactedItem;
use codex_rollout::RolloutItem;
use codex_thread_store::AppendThreadItemsParams;
use codex_thread_store::CreateThreadParams;
use codex_thread_store::LocalThreadStore;
use codex_thread_store::LocalThreadStoreConfig;
use codex_thread_store::PersistContext;
use codex_thread_store::ResumeThreadParams;
use codex_thread_store::ThreadPersistenceMetadata;
use codex_thread_store::ThreadStore;
use codex_utils_absolute_path::test_support::PathExt;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use uuid::Uuid;

#[tokio::test]
async fn timeline_pages_mix_items_and_resolve_the_opening_realtime_session() -> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri()).write(codex_home.path())?;

    let thread_id = ThreadId::default();
    let sqlite = codex_state::SqliteConfig::new_for_testing(codex_home.path().abs());
    let state_db =
        codex_state::StateRuntime::init(sqlite.clone(), "mock_provider".to_string()).await?;
    let store = LocalThreadStore::new(
        LocalThreadStoreConfig {
            codex_home: codex_home.path().to_path_buf(),
            sqlite,
            default_model_provider_id: "mock_provider".to_string(),
        },
        Some(state_db),
    );
    store
        .create_thread(CreateThreadParams {
            attached_thread: false,
            creator_user_id: None,
            creator_account_id: None,
            session_id: thread_id.into(),
            thread_id,
            extra_config: None,
            forked_from_id: None,
            parent_thread_id: None,
            source: SessionSource::Cli,
            thread_source: None,
            originator: "test_originator".to_string(),
            base_instructions: BaseInstructions::default(),
            dynamic_tools: Vec::new(),
            selected_capability_roots: Vec::new(),
            multi_agent_version: None,
            // Merge-safety anchor: this newly created timeline fixture carries explicit Resolve,
            // matching ordinary runtime persistence.
            agent_usage_hint_binding: codex_protocol::protocol::AgentUsageHintBinding::Resolve,
            history_mode: ThreadHistoryMode::Paginated,
            history_base: None,
            subagent_history_start_ordinal: None,
            initial_window_id: Uuid::now_v7().to_string(),
            runtime_workspace_roots: None,
            metadata: ThreadPersistenceMetadata {
                cwd: Some(codex_home.path().to_path_buf()),
                model_provider: "mock_provider".to_string(),
                memory_mode: ThreadMemoryMode::Enabled,
            },
        })
        .await?;
    store
        .persist_thread(thread_id, PersistContext::Standard)
        .await?;
    store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: vec![
                RolloutItem::RealtimeItem(RealtimeItem {
                    id: "voice-1:started".to_string(),
                    realtime_session_id: "voice-1".to_string(),
                    content: RealtimeItemContent::RealtimeSessionStarted,
                }),
                RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
                    turn_attribution: None,
                    turn_id: "turn-1".to_string(),
                    root_turn_id: None,
                    trace_id: None,
                    started_at: Some(10),
                    model_context_window: None,
                    collaboration_mode_kind: Default::default(),
                })),
                RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
                    content_token_count: None,
                    thread_id,
                    turn_id: "turn-1".to_string(),
                    item: TurnItem::UserMessage(UserMessageItem {
                        id: "user-1".to_string(),
                        client_id: None,
                        content: vec![UserInput::Text {
                            text: "check staging".to_string(),
                            text_elements: Vec::new(),
                        }],
                    }),
                    started_at_ms: Some(0),
                    completed_at_ms: 1,
                })),
                RolloutItem::RealtimeItem(RealtimeItem {
                    id: "voice-1:transcript-1".to_string(),
                    realtime_session_id: "voice-1".to_string(),
                    content: RealtimeItemContent::TranscriptSegment {
                        role: RealtimeTranscriptRole::Assistant,
                        text: "Checking staging".to_string(),
                    },
                }),
                RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
                    root_turn_id: None,
                    turn_id: "turn-1".to_string(),
                    last_agent_message: None,
                    error: None,
                    started_at: Some(10),
                    completed_at: Some(12),
                    duration_ms: Some(2000),
                    time_to_first_token_ms: None,
                })),
            ],
        })
        .await?;
    store.shutdown_thread(thread_id).await?;

    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build_initialized()
        .await?;
    let page: ThreadTimelineListResponse = app_server
        .request(|request_id| ClientRequest::ThreadTimelineList {
            request_id,
            params: ThreadTimelineListParams {
                thread_id: thread_id.to_string(),
                cursor: None,
                limit: Some(3),
            },
        })
        .await?;
    assert_eq!(page.data.len(), 3);
    assert!(matches!(
        &page.data[0],
        ThreadTimelineEntry::Item { turn_id, item, .. }
            if turn_id == "turn-1"
                && matches!(&item.payload, ThreadItemPayload::UserMessage { .. })
                && item.started_at_ms == Some(0)
                && item.completed_at_ms == Some(1)
    ));
    assert!(matches!(
        &page.data[1],
        ThreadTimelineEntry::Realtime { item, .. }
            if matches!(
                &item.content,
                ThreadRealtimeItemContent::TranscriptSegment { text, .. }
                    if text == "Checking staging"
            )
    ));
    assert_eq!(
        page.active_realtime_session_at_page_start.as_deref(),
        Some("voice-1")
    );
    assert!(matches!(
        &page.data[2],
        ThreadTimelineEntry::TurnCompleted { turn_id, duration_ms: Some(2000), .. }
            if turn_id == "turn-1"
    ));

    let older: ThreadTimelineListResponse = app_server
        .request(|request_id| ClientRequest::ThreadTimelineList {
            request_id,
            params: ThreadTimelineListParams {
                thread_id: thread_id.to_string(),
                cursor: page.next_cursor,
                limit: Some(2),
            },
        })
        .await?;
    assert_eq!(older.data.len(), 2);
    assert!(matches!(
        &older.data[0],
        ThreadTimelineEntry::Realtime { item, .. }
            if matches!(
                item.content,
                ThreadRealtimeItemContent::RealtimeSessionStarted
            )
    ));
    assert!(matches!(
        &older.data[1],
        ThreadTimelineEntry::TurnStarted { turn_id, started_at: Some(10), .. }
            if turn_id == "turn-1"
    ));
    assert_eq!(older.active_realtime_session_at_page_start, None);
    assert_eq!(older.next_cursor, None);

    let ordinary: ThreadItemsListResponse = app_server
        .request(|request_id| ClientRequest::ThreadItemsList {
            request_id,
            params: ThreadItemsListParams {
                thread_id: thread_id.to_string(),
                turn_id: None,
                cursor: None,
                limit: Some(10),
                sort_direction: Some(SortDirection::Asc),
                history_window: None,
            },
        })
        .await?;
    assert_eq!(ordinary.data.len(), 1);
    assert_eq!(ordinary.data[0].turn_id, "turn-1");

    Ok(())
}

#[tokio::test]
async fn windowed_resume_and_pages_keep_the_original_checkpoint() -> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri()).write(codex_home.path())?;
    let thread_id = ThreadId::new();
    let sqlite = codex_state::SqliteConfig::new_for_testing(codex_home.path().abs());
    let state_db =
        codex_state::StateRuntime::init(sqlite.clone(), "mock_provider".to_string()).await?;
    let store = LocalThreadStore::new(
        LocalThreadStoreConfig {
            codex_home: codex_home.path().to_path_buf(),
            sqlite,
            default_model_provider_id: "mock_provider".to_string(),
        },
        Some(state_db),
    );
    let metadata = ThreadPersistenceMetadata {
        cwd: Some(codex_home.path().to_path_buf()),
        model_provider: "mock_provider".to_string(),
        memory_mode: ThreadMemoryMode::Enabled,
    };
    store
        .create_thread(CreateThreadParams {
            attached_thread: false,
            creator_user_id: None,
            creator_account_id: None,
            session_id: thread_id.into(),
            thread_id,
            extra_config: None,
            forked_from_id: None,
            parent_thread_id: None,
            source: SessionSource::Cli,
            thread_source: None,
            originator: "test_originator".to_string(),
            base_instructions: BaseInstructions::default(),
            dynamic_tools: Vec::new(),
            selected_capability_roots: Vec::new(),
            multi_agent_version: None,
            agent_usage_hint_binding: codex_protocol::protocol::AgentUsageHintBinding::Resolve,
            history_mode: ThreadHistoryMode::Paginated,
            history_base: None,
            subagent_history_start_ordinal: None,
            initial_window_id: Uuid::now_v7().to_string(),
            runtime_workspace_roots: None,
            metadata: metadata.clone(),
        })
        .await?;
    store
        .persist_thread(thread_id, PersistContext::Standard)
        .await?;
    store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: window_test_turn(thread_id, "first", "user-first"),
        })
        .await?;
    let path = store.live_rollout_path(thread_id).await?;
    store.shutdown_thread(thread_id).await?;

    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized()
        .await?;
    let beginning: ThreadResumeResponse = app_server
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread_id.to_string(),
                exclude_turns: true,
                initial_turns_page: Some(ThreadResumeInitialTurnsPageParams {
                    limit: Some(5),
                    sort_direction: Some(SortDirection::Desc),
                    items_view: Some(TurnItemsView::Full),
                }),
                history_window: Some(ThreadResumeHistoryWindow::LatestCompaction),
                ..Default::default()
            },
        })
        .await?;
    let beginning_window = beginning.history_window.expect("fixed beginning");
    assert_eq!(
        beginning_window,
        codex_app_server_protocol::ThreadHistoryWindow::default()
    );
    assert_eq!(
        beginning
            .initial_turns_page
            .expect("beginning page")
            .data
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["first"]
    );
    app_server.shutdown_gracefully().await?;

    store
        .resume_thread(ResumeThreadParams {
            thread_id,
            rollout_path: Some(path.clone()),
            history: None,
            history_revision: None,
            include_archived: true,
            metadata: metadata.clone(),
        })
        .await?;
    let mut items = vec![window_test_checkpoint()];
    items.extend(window_test_turn(thread_id, "second", "user-second"));
    store
        .append_items(AppendThreadItemsParams { thread_id, items })
        .await?;
    store.shutdown_thread(thread_id).await?;

    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized()
        .await?;
    let resolved_beginning: ThreadResumeResponse = app_server
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread_id.to_string(),
                exclude_turns: true,
                initial_turns_page: Some(ThreadResumeInitialTurnsPageParams {
                    limit: Some(5),
                    sort_direction: Some(SortDirection::Desc),
                    items_view: Some(TurnItemsView::Full),
                }),
                history_window: Some(ThreadResumeHistoryWindow::Resolved {
                    window: beginning_window.clone(),
                }),
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(resolved_beginning.history_window, Some(beginning_window));
    assert_eq!(
        resolved_beginning
            .initial_turns_page
            .expect("fixed beginning page")
            .data
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["second", "first"]
    );
    let first: ThreadResumeResponse = app_server
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread_id.to_string(),
                exclude_turns: true,
                initial_turns_page: Some(ThreadResumeInitialTurnsPageParams {
                    limit: Some(5),
                    sort_direction: Some(SortDirection::Desc),
                    items_view: Some(TurnItemsView::Full),
                }),
                history_window: Some(ThreadResumeHistoryWindow::LatestCompaction),
                ..Default::default()
            },
        })
        .await?;
    let window = first.history_window.expect("resolved checkpoint");
    assert!(window.checkpoint.is_some());
    assert_eq!(
        first
            .initial_turns_page
            .expect("initial page")
            .data
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["second"]
    );
    app_server.shutdown_gracefully().await?;

    store
        .resume_thread(ResumeThreadParams {
            thread_id,
            rollout_path: Some(path),
            history: None,
            history_revision: None,
            include_archived: true,
            metadata,
        })
        .await?;
    let mut items = vec![window_test_checkpoint()];
    items.extend(window_test_turn(thread_id, "third", "user-third"));
    store
        .append_items(AppendThreadItemsParams { thread_id, items })
        .await?;
    store.shutdown_thread(thread_id).await?;

    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized()
        .await?;
    let resumed: ThreadResumeResponse = app_server
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread_id.to_string(),
                exclude_turns: true,
                initial_turns_page: Some(ThreadResumeInitialTurnsPageParams {
                    limit: Some(5),
                    sort_direction: Some(SortDirection::Desc),
                    items_view: Some(TurnItemsView::Full),
                }),
                history_window: Some(ThreadResumeHistoryWindow::Resolved {
                    window: window.clone(),
                }),
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(resumed.history_window.as_ref(), Some(&window));
    assert_eq!(
        resumed
            .initial_turns_page
            .expect("initial page")
            .data
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["third", "second"]
    );
    let first_page: ThreadTurnsListResponse = app_server
        .request(|request_id| ClientRequest::ThreadTurnsList {
            request_id,
            params: ThreadTurnsListParams {
                thread_id: thread_id.to_string(),
                cursor: None,
                limit: Some(1),
                sort_direction: Some(SortDirection::Desc),
                items_view: Some(TurnItemsView::Summary),
                history_window: Some(window.clone()),
            },
        })
        .await?;
    assert_eq!(first_page.data[0].id, "third");
    assert_eq!(first_page.data[0].items[0].id(), "user-third");
    let second_page: ThreadTurnsListResponse = app_server
        .request(|request_id| ClientRequest::ThreadTurnsList {
            request_id,
            params: ThreadTurnsListParams {
                thread_id: thread_id.to_string(),
                cursor: first_page.next_cursor,
                limit: Some(1),
                sort_direction: Some(SortDirection::Desc),
                items_view: Some(TurnItemsView::Full),
                history_window: Some(window.clone()),
            },
        })
        .await?;
    assert_eq!(second_page.data[0].id, "second");
    assert_eq!(second_page.data[0].items[0].id(), "user-second");
    let items: ThreadItemsListResponse = app_server
        .request(|request_id| ClientRequest::ThreadItemsList {
            request_id,
            params: ThreadItemsListParams {
                thread_id: thread_id.to_string(),
                turn_id: None,
                cursor: None,
                limit: Some(10),
                sort_direction: Some(SortDirection::Asc),
                history_window: Some(window.clone()),
            },
        })
        .await?;
    assert_eq!(
        items
            .data
            .iter()
            .map(|entry| entry.item.id())
            .collect::<Vec<_>>(),
        ["user-second", "user-third"]
    );
    let latest: ThreadResumeResponse = app_server
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread_id.to_string(),
                exclude_turns: true,
                initial_turns_page: Some(ThreadResumeInitialTurnsPageParams {
                    limit: Some(5),
                    sort_direction: Some(SortDirection::Desc),
                    items_view: Some(TurnItemsView::Full),
                }),
                history_window: Some(ThreadResumeHistoryWindow::LatestCompaction),
                ..Default::default()
            },
        })
        .await?;
    assert_ne!(latest.history_window.as_ref(), Some(&window));
    assert_eq!(
        latest
            .initial_turns_page
            .expect("latest page")
            .data
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["third"]
    );
    Ok(())
}

fn window_test_checkpoint() -> RolloutItem {
    RolloutItem::Compacted(Box::new(CompactedItem {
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
    }))
}

fn window_test_turn(thread_id: ThreadId, turn_id: &str, item_id: &str) -> Vec<RolloutItem> {
    vec![
        RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
            turn_attribution: None,
            turn_id: turn_id.into(),
            root_turn_id: None,
            trace_id: None,
            started_at: None,
            model_context_window: None,
            collaboration_mode_kind: Default::default(),
        })),
        RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
            content_token_count: None,
            thread_id,
            turn_id: turn_id.into(),
            item: TurnItem::UserMessage(UserMessageItem {
                id: item_id.into(),
                client_id: None,
                content: vec![UserInput::Text {
                    text: item_id.into(),
                    text_elements: Vec::new(),
                }],
            }),
            started_at_ms: None,
            completed_at_ms: 1,
        })),
        RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
            root_turn_id: None,
            turn_id: turn_id.into(),
            last_agent_message: None,
            error: None,
            started_at: None,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        })),
    ]
}
