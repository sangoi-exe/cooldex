use super::*;
use codex_protocol::models::WebSearchAction;
use codex_protocol::protocol::AgentMessageEvent;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::McpInvocation;
use codex_protocol::protocol::McpToolCallEndEvent;
use codex_protocol::protocol::ThreadRolledBackEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnStartedEvent;
use codex_protocol::protocol::UserMessageEvent;
use codex_protocol::protocol::WebSearchBeginEvent;
use codex_protocol::protocol::WebSearchEndEvent;
use codex_rollout::CompactedItem;
use pretty_assertions::assert_eq;

fn position(offset: u64) -> Option<RolloutBytePosition> {
    Some(RolloutBytePosition {
        rollout_id: ThreadId::from_u128(1),
        byte_offset: offset,
    })
}

fn start(id: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
        turn_attribution: None,
        turn_id: id.into(),
        root_turn_id: None,
        trace_id: None,
        started_at: None,
        model_context_window: None,
        collaboration_mode_kind: Default::default(),
    }))
}

fn complete(id: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
        root_turn_id: None,
        turn_id: id.into(),
        started_at: None,
        last_agent_message: None,
        error: None,
        completed_at: None,
        duration_ms: None,
        time_to_first_token_ms: None,
    }))
}

fn user(message: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::UserMessage(UserMessageEvent {
        message: message.into(),
        ..Default::default()
    }))
}

fn agent(message: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::AgentMessage(AgentMessageEvent {
        message: message.into(),
        phase: None,
        memory_citation: None,
        delivery: None,
        questions: None,
    }))
}

fn compacted() -> RolloutItem {
    RolloutItem::Compacted(Box::new(CompactedItem {
        message: String::new(),
        replacement_history: None,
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

fn search_end(id: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::WebSearchEnd(WebSearchEndEvent {
        call_id: id.into(),
        query: "query".into(),
        action: WebSearchAction::Search {
            query: Some("query".into()),
            queries: None,
        },
        results: None,
    }))
}

fn positioned(items: Vec<RolloutItem>) -> Vec<(RolloutRecordSpan, RolloutItem)> {
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let start = index as u64 * 10;
            (
                RolloutRecordSpan {
                    byte_start: start,
                    byte_end: start + 1,
                    ordinal: None,
                },
                item,
            )
        })
        .collect()
}

#[test]
fn legacy_cut_preserves_full_replay_ids_and_rollback() {
    let records = positioned(vec![
        start("first"),
        user("old"),
        complete("first"),
        start("cut"),
        user("before"),
        RolloutItem::EventMsg(EventMsg::WebSearchBegin(WebSearchBeginEvent {
            call_id: "call".into(),
        })),
        compacted(),
        search_end("call"),
        agent("after"),
        complete("cut"),
        start("removed"),
        user("rolled back"),
        complete("removed"),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 1,
        })),
        start("last"),
        user("last"),
        complete("last"),
    ]);
    let rollout_id = ThreadId::from_u128(1);
    let window = ThreadHistoryWindow {
        checkpoint: Some(ThreadHistoryCheckpoint {
            rollout_id,
            byte_offset: 61,
            ordinal: None,
        }),
        excluded_items: Vec::new(),
    };
    let all_items = records
        .iter()
        .map(|(_, item)| item.clone())
        .collect::<Vec<_>>();
    let ordinary = build_legacy_api_turns_from_rollout_items(&all_items);
    let (filtered, unfiltered) = legacy_turns(&records, rollout_id, &window).unwrap();
    assert_eq!(unfiltered, ordinary);
    assert_eq!(
        ordinary
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["first", "cut", "last"]
    );
    assert_eq!(
        filtered
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["cut", "last"]
    );
    assert_eq!(filtered[0].items, ordinary[1].items[1..]);
    assert_eq!(filtered[1].items, ordinary[2].items);
    let mut excluded = window;
    excluded.excluded_items.push(ThreadHistoryExcludedItem {
        rollout_id,
        turn_id: "cut".into(),
        item_id: "call".into(),
    });
    let (filtered, _) = legacy_turns(&records, rollout_id, &excluded).unwrap();
    assert_eq!(
        filtered[0]
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["item-3"]
    );
}

#[test]
fn legacy_cut_keeps_late_post_cut_item_in_an_earlier_turn() {
    let records = positioned(vec![
        start("older"),
        user("old"),
        complete("older"),
        start("current"),
        user("before"),
        compacted(),
        RolloutItem::EventMsg(EventMsg::McpToolCallEnd(McpToolCallEndEvent {
            call_id: "late-mcp".into(),
            turn_id: "older".into(),
            invocation: McpInvocation {
                server: "server".into(),
                tool: "tool".into(),
                arguments: None,
            },
            connector_id: None,
            mcp_app_resource_uri: None,
            mcp_app_ui: None,
            link_id: None,
            app_name: None,
            action_name: None,
            plugin_id: None,
            read_only_hint: None,
            duration: std::time::Duration::from_millis(1),
            result: Err("failed".into()),
        })),
        agent("after"),
        complete("current"),
    ]);
    let rollout_id = ThreadId::from_u128(1);
    let mut window = ThreadHistoryWindow {
        checkpoint: Some(ThreadHistoryCheckpoint {
            rollout_id,
            byte_offset: 51,
            ordinal: None,
        }),
        excluded_items: Vec::new(),
    };
    let (turns, _) = legacy_turns(&records, rollout_id, &window).unwrap();
    assert_eq!(
        turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["older", "current"]
    );
    assert_eq!(
        turns[0]
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["late-mcp"]
    );
    window.excluded_items.push(ThreadHistoryExcludedItem {
        rollout_id,
        turn_id: "older".into(),
        item_id: "late-mcp".into(),
    });
    let (turns, _) = legacy_turns(&records, rollout_id, &window).unwrap();
    assert_eq!(
        turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        ["current"]
    );
}

#[tokio::test]
async fn legacy_writer_checkpoint_uses_recorded_bytes_and_full_replay() -> anyhow::Result<()> {
    use codex_protocol::models::BaseInstructions;
    use codex_protocol::protocol::AgentUsageHintBinding;
    use codex_protocol::protocol::SessionSource;
    use codex_protocol::protocol::ThreadMemoryMode;
    use codex_thread_store::AppendThreadItemPosition;
    use codex_thread_store::AppendThreadItemsParams;
    use codex_thread_store::CreateThreadParams;
    use codex_thread_store::LocalThreadStore;
    use codex_thread_store::LocalThreadStoreConfig;
    use codex_thread_store::PersistContext;
    use codex_thread_store::ThreadPersistenceMetadata;
    use codex_thread_store::ThreadStore;

    let home = tempfile::TempDir::new()?;
    let sqlite = codex_state::SqliteConfig::new_for_testing(
        codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(home.path())?,
    );
    let state_db = codex_state::StateRuntime::init(sqlite.clone(), "test-provider".into()).await?;
    let store = LocalThreadStore::new(
        LocalThreadStoreConfig {
            codex_home: home.path().to_path_buf(),
            sqlite,
            default_model_provider_id: "test-provider".into(),
        },
        Some(state_db),
    );
    let thread_id = ThreadId::new();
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
            originator: "test".into(),
            base_instructions: BaseInstructions::default(),
            dynamic_tools: Vec::new(),
            selected_capability_roots: Vec::new(),
            multi_agent_version: None,
            agent_usage_hint_binding: AgentUsageHintBinding::Resolve,
            history_mode: ThreadHistoryMode::Legacy,
            history_base: None,
            subagent_history_start_ordinal: None,
            initial_window_id: uuid::Uuid::now_v7().to_string(),
            runtime_workspace_roots: None,
            metadata: ThreadPersistenceMetadata {
                cwd: Some(home.path().to_path_buf()),
                model_provider: "test-provider".into(),
                memory_mode: ThreadMemoryMode::Enabled,
            },
        })
        .await?;
    store
        .persist_thread(thread_id, PersistContext::Standard)
        .await?;
    let receipt = store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: vec![
                start("first"),
                user("old"),
                complete("first"),
                start("cut"),
                user("before"),
                compacted(),
                agent("after"),
                complete("cut"),
            ],
        })
        .await?
        .expect("canonical writer receipt");
    let AppendThreadItemPosition::Persisted(span) = &receipt.positions[5] else {
        panic!("checkpoint must be persisted");
    };
    let expected = ThreadHistoryCheckpoint {
        rollout_id: receipt.rollout_id,
        byte_offset: span.byte_end,
        ordinal: None,
    };
    let path = store.live_rollout_path(thread_id).await?;
    let checkpoint = latest_legacy_checkpoint(
        &path,
        thread_id,
        RolloutBytePosition {
            rollout_id: receipt.rollout_id,
            byte_offset: receipt.frontier,
        },
    )
    .await
    .expect("resolve the Legacy checkpoint");
    assert_eq!(checkpoint, Some(expected));
    store.shutdown_thread(thread_id).await?;
    let history = load_legacy_history(
        &path,
        thread_id,
        &ThreadHistoryWindow {
            checkpoint,
            excluded_items: Vec::new(),
        },
    )
    .await
    .expect("load the Legacy history");
    assert_eq!(
        history.unfiltered_turns,
        build_legacy_api_turns_from_rollout_items(&history.items)
    );
    assert_eq!(history.turns.len(), 1);
    assert_eq!(history.turns[0].id, "cut");
    assert_eq!(
        history.turns[0]
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["item-3"]
    );
    Ok(())
}

#[test]
fn active_cut_excludes_source_slots_and_keeps_post_cut_generated_ids() {
    let mut builder = ThreadHistoryBuilder::new();
    for (event, birth) in [
        (start("turn"), position(1)),
        (user("before"), position(10)),
        (
            RolloutItem::EventMsg(EventMsg::WebSearchBegin(WebSearchBeginEvent {
                call_id: "search".into(),
            })),
            position(20),
        ),
        (agent("after"), position(70)),
    ] {
        builder.handle_rollout_item(&event, birth);
    }
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    let rollout_id = ThreadId::from_u128(1);
    let checkpoint = ThreadHistoryCheckpoint {
        rollout_id,
        byte_offset: 50,
        ordinal: None,
    };
    let exclusions =
        active_exclusions(Some(&snapshot), Some(checkpoint), Some(rollout_id)).unwrap();
    assert_eq!(
        exclusions,
        [ThreadHistoryExcludedItem {
            rollout_id,
            turn_id: "turn".into(),
            item_id: "search".into()
        }]
    );
    let mut window = ThreadHistoryWindow {
        checkpoint: Some(checkpoint),
        excluded_items: exclusions,
    };
    window.excluded_items.push(ThreadHistoryExcludedItem {
        rollout_id,
        turn_id: "turn".into(),
        item_id: "item-2".into(),
    });
    let filtered = filter_snapshot(snapshot.clone(), &window, Some(rollout_id)).unwrap();
    assert_eq!(
        filtered
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["item-2"]
    );
    let beginning = filter_snapshot(
        snapshot.clone(),
        &ThreadHistoryWindow::default(),
        Some(rollout_id),
    )
    .unwrap();
    assert_eq!(beginning, snapshot.turn);
}

#[test]
fn fixed_legacy_window_does_not_follow_later_checkpoint() {
    let records = positioned(vec![
        start("turn"),
        user("old"),
        compacted(),
        agent("kept"),
        compacted(),
        agent("later"),
    ]);
    let rollout_id = ThreadId::from_u128(1);
    let window = ThreadHistoryWindow {
        checkpoint: Some(ThreadHistoryCheckpoint {
            rollout_id,
            byte_offset: 21,
            ordinal: None,
        }),
        excluded_items: Vec::new(),
    };
    let (turns, _) = legacy_turns(&records, rollout_id, &window).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(
        turns[0]
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["item-2", "item-3"]
    );
    let (beginning, _) =
        legacy_turns(&records, rollout_id, &ThreadHistoryWindow::default()).unwrap();
    assert_eq!(beginning[0].items.len(), 3);
}

#[test]
fn live_births_are_compared_only_within_their_source() {
    let current = ThreadId::from_u128(1);
    let ancestor = ThreadId::from_u128(2);
    let checkpoint = ThreadHistoryCheckpoint {
        rollout_id: ancestor,
        byte_offset: 999,
        ordinal: Some(5),
    };
    assert!(!born_before_checkpoint(position(1), checkpoint, Some(current)).unwrap());
    assert!(born_before_checkpoint(position(1), checkpoint, Some(ancestor)).is_err());
    assert!(born_before_checkpoint(None, checkpoint, Some(current)).is_err());
}

#[test]
fn filtered_in_progress_turn_keeps_its_empty_shell() {
    let mut builder = ThreadHistoryBuilder::new();
    builder.handle_rollout_item(&start("turn"), position(1));
    builder.handle_rollout_item(&user("before"), position(10));
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    let rollout_id = ThreadId::from_u128(1);
    let window = ThreadHistoryWindow {
        checkpoint: Some(ThreadHistoryCheckpoint {
            rollout_id,
            byte_offset: 50,
            ordinal: None,
        }),
        excluded_items: Vec::new(),
    };
    let turn = filter_active_snapshot(Some(snapshot), &window, Some(rollout_id))
        .unwrap()
        .expect("in-progress shell");
    assert!(turn.items.is_empty());
    assert_eq!(turn.status, TurnStatus::InProgress);
}

#[test]
fn fixed_beginning_keeps_an_empty_completed_live_turn() {
    let mut builder = ThreadHistoryBuilder::new();
    builder.handle_rollout_item(&start("turn"), position(1));
    builder.handle_rollout_item(&complete("turn"), position(2));
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    let beginning = filter_active_snapshot(
        Some(snapshot.clone()),
        &ThreadHistoryWindow::default(),
        Some(ThreadId::from_u128(1)),
    )
    .unwrap();
    assert_eq!(beginning, Some(snapshot.turn));
}

#[test]
fn legacy_filter_precedes_summary_full_and_cursor_pagination() {
    let records = positioned(vec![
        start("first"),
        user("old"),
        compacted(),
        user("visible"),
        agent("answer"),
        complete("first"),
        start("second"),
        user("next"),
        agent("next answer"),
        complete("second"),
    ]);
    let rollout_id = ThreadId::from_u128(1);
    let window = ThreadHistoryWindow {
        checkpoint: Some(ThreadHistoryCheckpoint {
            rollout_id,
            byte_offset: 21,
            ordinal: None,
        }),
        excluded_items: Vec::new(),
    };
    let (turns, _) = legacy_turns(&records, rollout_id, &window).unwrap();
    let first = super::super::paginate_thread_turns_response(
        turns.clone(),
        super::super::ThreadTurnsPageOptions {
            cursor: None,
            limit: Some(1),
            sort_direction: SortDirection::Asc,
            items_view: TurnItemsView::Summary,
        },
    )
    .unwrap();
    assert_eq!(first.data[0].id, "first");
    assert_eq!(
        first.data[0]
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["item-2", "item-3"]
    );
    let second = super::super::paginate_thread_turns_response(
        turns.clone(),
        super::super::ThreadTurnsPageOptions {
            cursor: first.next_cursor.as_deref(),
            limit: Some(1),
            sort_direction: SortDirection::Asc,
            items_view: TurnItemsView::Full,
        },
    )
    .unwrap();
    assert_eq!(second.data[0].id, "second");
    assert!(second.next_cursor.is_none());
    let full = super::super::paginate_thread_turns_response(
        turns,
        super::super::ThreadTurnsPageOptions {
            cursor: None,
            limit: Some(1),
            sort_direction: SortDirection::Asc,
            items_view: TurnItemsView::Full,
        },
    )
    .unwrap();
    assert_eq!(
        full.data[0]
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["item-2", "item-3"]
    );
}
