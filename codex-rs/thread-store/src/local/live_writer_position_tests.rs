use std::sync::Arc;
use std::time::Duration;

use codex_protocol::ThreadId;
use codex_protocol::items::CommandExecutionItem;
use codex_protocol::items::CommandExecutionStatus;
use codex_protocol::items::TurnItem;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ResponseItem;
use codex_protocol::parse_command::ParsedCommand;
use codex_protocol::protocol::AgentUsageHintBinding;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ExecCommandSource;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadMemoryMode;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnStartedEvent;
use codex_protocol::protocol::UserMessageEvent;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutRecordSpan;
use codex_utils_absolute_path::test_support::PathExt;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::LocalThreadStore;
use super::history_revision;
use super::live_writer::live_writer_parts;
use super::test_support::checkpoint;
use super::test_support::test_config;
use crate::AppendThreadItemPosition;
use crate::AppendThreadItemsParams;
use crate::CreateThreadParams;
use crate::InMemoryThreadStore;
use crate::LiveThread;
use crate::ResumeThreadParams;
use crate::RevertThreadParams;
use crate::ThreadPersistenceMetadata;
use crate::ThreadStore;

#[tokio::test]
async fn revision_tracks_published_cut_and_active_append() -> std::io::Result<()> {
    let home = TempDir::new()?;
    let store = Arc::new(LocalThreadStore::new(test_config(home.path()), None));
    let thread_id = ThreadId::new();
    let live = LiveThread::create(
        store.clone(),
        create_params(thread_id, ThreadHistoryMode::Paginated),
    )
    .await
    .expect("create thread");
    let anchor = store.live_rollout_path(thread_id).await.expect("anchor");
    assert!(history_revision::read(&anchor).await.is_none());
    live.append_items(&[turn_started("turn")])
        .await
        .expect("start turn");
    let birth = history_revision::read(&anchor)
        .await
        .expect("birth revision");
    live.install_compaction(&checkpoint(home.path())?)
        .await
        .expect("install checkpoint");
    let cut = history_revision::read(&anchor).await.expect("cut revision");
    assert_ne!(birth, cut);
    let active = codex_rollout::active_rollout_path(&anchor)?;
    assert_ne!(active, anchor);
    live.append_items(&[turn_completed("turn")])
        .await
        .expect("complete turn");
    let appended = history_revision::read(&anchor)
        .await
        .expect("tail revision");
    assert_ne!(cut, appended);
    live.shutdown().await.expect("shutdown");
    std::fs::remove_file(active)?;
    assert!(history_revision::read(&anchor).await.is_none());
    Ok(())
}

#[tokio::test]
async fn first_recorder_preserves_a_distinct_session_without_a_root_thread() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), None);
    let thread_id = ThreadId::new();
    let session_id = codex_protocol::SessionId::new();
    let mut params = create_params(thread_id, ThreadHistoryMode::Paginated);
    params.session_id = session_id;
    store
        .create_thread(params)
        .await
        .expect("create first member");
    store
        .persist_thread(thread_id, crate::PersistContext::Standard)
        .await
        .expect("persist first member");
    let anchor = store.live_rollout_path(thread_id).await.expect("anchor");
    let family = anchor.ancestors().nth(3).expect("session directory");
    assert!(family.ends_with(session_id.to_string()));
    let meta = codex_rollout::read_session_meta_line(&anchor)
        .await
        .expect("read birth metadata")
        .meta;
    assert_eq!((meta.session_id, meta.id), (session_id, thread_id));
}

#[tokio::test]
async fn child_uses_deferred_root_without_materializing_it() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let root = ThreadId::new();
    store
        .create_thread(create_params(root, ThreadHistoryMode::Paginated))
        .await
        .expect("reserve root");
    let anchor = store.live_rollout_path(root).await.expect("root anchor");
    let child = ThreadId::new();
    let mut params = create_params(child, ThreadHistoryMode::Paginated);
    params.session_id = root.into();
    params.parent_thread_id = Some(root);
    store.create_thread(params).await.expect("create child");
    let path = store.live_rollout_path(child).await.expect("child anchor");
    assert_eq!(path.ancestors().nth(3), anchor.ancestors().nth(3));
    assert!(!anchor.exists());
}

#[tokio::test]
async fn child_inherits_unloaded_roots_opening_day() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let root = ThreadId::new();
    let family = home
        .path()
        .join("sessions/2025/01/03")
        .join(root.to_string());
    super::test_support::write_session_file_with(
        home.path(),
        family.join(root.to_string()).join(root.to_string()),
        "2025-01-03T12-00-00",
        root.to_string().parse().expect("root UUID"),
        "root",
        Some("test-provider"),
        ThreadHistoryMode::Paginated,
    )
    .expect("write root");
    let child = ThreadId::new();
    let mut params = create_params(child, ThreadHistoryMode::Paginated);
    params.session_id = root.into();
    params.parent_thread_id = Some(root);
    store.create_thread(params).await.expect("create child");
    let path = store.live_rollout_path(child).await.expect("child anchor");
    let branch = family.join(child.to_string()).join(child.to_string());
    assert_eq!(path.parent(), Some(branch.as_path()));
}

#[tokio::test]
async fn old_child_uses_archived_root_birth_and_rejects_a_missing_root()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let store = LocalThreadStore::new(test_config(home.path()), None);
    let root = ThreadId::new();
    let archived = super::test_support::write_session_file_with(
        home.path(),
        home.path().join("archived_sessions"),
        "2024-02-29T23-59-59",
        root.to_string().parse()?,
        "root",
        Some("test-provider"),
        ThreadHistoryMode::Paginated,
    )?;
    let original = std::fs::read(&archived)?;
    let child = ThreadId::new();
    let mut params = create_params(child, ThreadHistoryMode::Paginated);
    params.session_id = root.into();
    params.parent_thread_id = Some(root);
    store.create_thread(params).await?;
    let family = home
        .path()
        .join("sessions/2024/02/29")
        .join(root.to_string());
    assert!(store.live_rollout_path(child).await?.starts_with(&family));
    assert_eq!(std::fs::read(&archived)?, original);

    let holder = ThreadId::new();
    let path = super::test_support::write_session_file_with(
        home.path(),
        home.path().join("sessions/2025/01/04"),
        "2025-01-04T10-00-00",
        holder.to_string().parse()?,
        "old child",
        Some("test-provider"),
        ThreadHistoryMode::Paginated,
    )?;
    let mut header: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    header["payload"]["session_id"] = serde_json::json!(root);
    header["payload"]["parent_thread_id"] = serde_json::json!(root);
    std::fs::write(&path, format!("{header}\n"))?;
    assert_eq!(
        super::helpers::resolve_family_day(&store, root, &path).await?,
        chrono::NaiveDate::from_ymd_opt(2024, 2, 29).expect("root date")
    );
    std::fs::remove_file(archived)?;
    assert!(matches!(
        super::helpers::resolve_family_day(&store, root, &path).await,
        Err(crate::ThreadStoreError::ThreadNotFound { thread_id }) if thread_id == root
    ));

    header["payload"]
        .as_object_mut()
        .expect("metadata")
        .remove("parent_thread_id");
    std::fs::write(&path, format!("{header}\n"))?;
    let edit = path.with_file_name(format!(
        "rollout-2025-01-05T12-00-00-{holder}_{}.jsonl",
        ThreadId::new()
    ));
    std::fs::copy(&path, &edit)?;
    assert_eq!(
        super::helpers::resolve_family_day(&store, root, &edit).await?,
        chrono::NaiveDate::from_ymd_opt(2025, 1, 4).expect("standalone birth")
    );
    Ok(())
}

#[tokio::test]
async fn append_receipt_maps_raw_positions_around_acknowledged_records() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let thread_id = ThreadId::new();
    store
        .create_thread(create_params(thread_id, ThreadHistoryMode::Paginated))
        .await
        .expect("create thread");
    let (recorder, _, _) = live_writer_parts(&store, thread_id)
        .await
        .expect("live writer");
    recorder
        .record_canonical_items(&[turn_started("prior")])
        .await
        .expect("queue prior record");
    let full_output = "x".repeat(128 * 1024);
    let command = RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
        content_token_count: None,
        thread_id,
        turn_id: "requested".to_string(),
        item: TurnItem::CommandExecution(CommandExecutionItem {
            sandbox_type: None,
            model_context: None,
            id: "exec-1".to_string(),
            plugin_id: None,
            script_path: None,
            process_id: None,
            command: vec!["echo".to_string()],
            cwd: home.path().abs().into(),
            parsed_cmd: vec![ParsedCommand::Unknown {
                cmd: "echo".to_string(),
            }],
            source: ExecCommandSource::Agent,
            interaction_input: None,
            status: CommandExecutionStatus::Completed,
            aggregated_output: Some(full_output.clone()),
            exit_code: Some(0),
            duration: Some(Duration::from_millis(12)),
        }),
        started_at_ms: Some(0),
        completed_at_ms: 1,
    }));

    let receipt = store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: vec![
                legacy_user_message("filtered before"),
                turn_started("requested"),
                legacy_user_message("filtered between"),
                turn_completed("requested"),
                legacy_user_message("filtered after second"),
                command.clone(),
                legacy_user_message("filtered after third"),
            ],
        })
        .await
        .expect("append raw items")
        .expect("canonical receipt");
    let [
        AppendThreadItemPosition::Filtered {
            byte_frontier: before,
        },
        AppendThreadItemPosition::Persisted(first),
        AppendThreadItemPosition::Filtered {
            byte_frontier: between,
        },
        AppendThreadItemPosition::Persisted(second),
        AppendThreadItemPosition::Filtered {
            byte_frontier: after_second,
        },
        AppendThreadItemPosition::Persisted(third),
        AppendThreadItemPosition::Filtered {
            byte_frontier: after_third,
        },
    ] = receipt.positions.as_slice()
    else {
        panic!("one mapped position is required for each raw input");
    };
    let bytes = tokio::fs::read(recorder.rollout_path())
        .await
        .expect("read rollout");
    let prefix = &bytes[..usize::try_from(first.byte_start).expect("byte offset")];
    let mut prefix_lines = prefix.split_inclusive(|byte| *byte == b'\n');
    let meta = codex_rollout::parse_rollout_line_bytes(prefix_lines.next().expect("metadata"))
        .expect("decode metadata");
    let prior = codex_rollout::parse_rollout_line_bytes(prefix_lines.next().expect("prior record"))
        .expect("decode prior record");
    assert!(prefix_lines.next().is_none());
    assert_eq!(meta.ordinal, Some(0));
    assert_eq!(prior.ordinal, Some(1));
    assert!(
        matches!(prior.item, RolloutItem::EventMsg(EventMsg::TurnStarted(event)) if event.turn_id == "prior")
    );
    assert_eq!(receipt.rollout_id, thread_id);
    assert_eq!(*before, first.byte_start);
    assert_eq!(*between, first.byte_end);
    assert_eq!(first.byte_end, second.byte_start);
    assert_eq!(*after_second, second.byte_end);
    assert_eq!(second.byte_end, third.byte_start);
    assert_eq!(*after_third, third.byte_end);
    assert_eq!(receipt.frontier, third.byte_end);
    assert_eq!(receipt.frontier, bytes.len() as u64);
    assert_eq!(first.ordinal, Some(2));
    assert_eq!(second.ordinal, Some(3));
    assert_eq!(third.ordinal, Some(4));
    let first_record = record_at(&bytes, first);
    let second_record = record_at(&bytes, second);
    let third_record = record_at(&bytes, third);
    assert_eq!(first_record.ordinal, first.ordinal);
    assert_eq!(second_record.ordinal, second.ordinal);
    assert_eq!(third_record.ordinal, third.ordinal);
    assert!(
        matches!(first_record.item, RolloutItem::EventMsg(EventMsg::TurnStarted(event)) if event.turn_id == "requested")
    );
    assert!(
        matches!(second_record.item, RolloutItem::EventMsg(EventMsg::TurnComplete(event)) if event.turn_id == "requested")
    );
    let RolloutItem::EventMsg(EventMsg::ItemCompleted(persisted)) = third_record.item else {
        panic!("expected the persisted command event");
    };
    let TurnItem::CommandExecution(persisted) = persisted.item else {
        panic!("expected the persisted command");
    };
    assert!(persisted.aggregated_output.expect("persisted output").len() < full_output.len());
    let RolloutItem::EventMsg(EventMsg::ItemCompleted(raw)) = command else {
        panic!("expected the original command event");
    };
    let TurnItem::CommandExecution(raw) = raw.item else {
        panic!("expected the original command");
    };
    assert_eq!(raw.aggregated_output.as_deref(), Some(full_output.as_str()));
    store.shutdown_thread(thread_id).await.expect("shutdown");
}

#[tokio::test]
async fn empty_and_filtered_appends_observe_the_writer_without_empty_materialization() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let thread_id = ThreadId::new();
    store
        .create_thread(create_params(thread_id, ThreadHistoryMode::Paginated))
        .await
        .expect("create thread");
    let (recorder, _, _) = live_writer_parts(&store, thread_id)
        .await
        .expect("live writer");
    let empty = store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: Vec::new(),
        })
        .await
        .expect("observe empty writer")
        .expect("canonical receipt");
    assert_eq!(empty.rollout_id, thread_id);
    assert_eq!(empty.positions, Vec::new());
    assert_eq!(empty.frontier, 0);
    assert!(!recorder.rollout_path().exists());

    let filtered = store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: vec![legacy_user_message("filtered")],
        })
        .await
        .expect("observe filtered input")
        .expect("canonical receipt");
    assert_eq!(
        filtered.positions,
        vec![AppendThreadItemPosition::Filtered { byte_frontier: 0 }]
    );
    assert_eq!(filtered.frontier, 0);
    assert!(!recorder.rollout_path().exists());

    recorder
        .record_canonical_items(&[turn_started("queued")])
        .await
        .expect("queue prior record");
    let observed = store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: vec![legacy_user_message("filtered after queue")],
        })
        .await
        .expect("flush and observe queued work")
        .expect("canonical receipt");
    let bytes = tokio::fs::read(recorder.rollout_path())
        .await
        .expect("read rollout");
    assert!(observed.frontier > 0);
    assert_eq!(observed.frontier, bytes.len() as u64);
    assert_eq!(
        observed.positions,
        vec![AppendThreadItemPosition::Filtered {
            byte_frontier: observed.frontier,
        }]
    );
    store.shutdown_thread(thread_id).await.expect("shutdown");
}

#[tokio::test]
async fn legacy_append_receipt_retains_absent_ordinals() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let thread_id = ThreadId::new();
    store
        .create_thread(create_params(thread_id, ThreadHistoryMode::Legacy))
        .await
        .expect("create thread");
    let receipt = store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: vec![
                RolloutItem::ResponseItem(ResponseItem::Other.into()),
                legacy_user_message("legacy record"),
            ],
        })
        .await
        .expect("append legacy items")
        .expect("canonical receipt");
    let [
        AppendThreadItemPosition::Filtered { byte_frontier },
        AppendThreadItemPosition::Persisted(span),
    ] = receipt.positions.as_slice()
    else {
        panic!("expected a filtered input and a persisted legacy record");
    };
    let path = store
        .live_rollout_path(thread_id)
        .await
        .expect("rollout path");
    let bytes = tokio::fs::read(path).await.expect("read rollout");
    let record = record_at(&bytes, span);
    assert_eq!(*byte_frontier, span.byte_start);
    assert_eq!(span.ordinal, None);
    assert_eq!(record.ordinal, None);
    assert_eq!(receipt.frontier, span.byte_end);
    assert_eq!(receipt.frontier, bytes.len() as u64);
    assert!(
        matches!(record.item, RolloutItem::EventMsg(EventMsg::UserMessage(event)) if event.message == "legacy record")
    );
    store.shutdown_thread(thread_id).await.expect("shutdown");
}

#[tokio::test]
async fn resumed_append_receipt_uses_reverted_source_rollout_id() {
    let home = TempDir::new().expect("temp dir");
    let config = test_config(home.path());
    let state_db = codex_state::StateRuntime::init(
        config.sqlite.clone(),
        config.default_model_provider_id.clone(),
    )
    .await
    .expect("initialize state database");
    let store = LocalThreadStore::new(config, Some(state_db.clone()));
    let thread_id = ThreadId::new();
    store
        .create_thread(create_params(thread_id, ThreadHistoryMode::Paginated))
        .await
        .expect("create thread");
    store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: vec![
                turn_started("turn-1"),
                turn_completed("turn-1"),
                turn_started("turn-2"),
                turn_completed("turn-2"),
            ],
        })
        .await
        .expect("append turns")
        .expect("canonical receipt");
    let original_path = store
        .live_rollout_path(thread_id)
        .await
        .expect("rollout path");
    store.shutdown_thread(thread_id).await.expect("shutdown");
    codex_rollout::state_db::reconcile_rollout(
        Some(state_db.as_ref()),
        original_path.as_path(),
        "test-provider",
        /*builder*/ None,
        &[],
        /*archived_only*/ Some(false),
        /*new_thread_memory_mode*/ None,
    )
    .await;
    store
        .revert_thread(RevertThreadParams {
            thread_id,
            before_turn_id: "turn-2".to_string(),
            multi_agent_version: None,
        })
        .await
        .expect("revert thread");
    let replacement_path = state_db
        .get_thread(thread_id)
        .await
        .expect("read metadata")
        .expect("thread metadata")
        .rollout_path;
    let rollout_id =
        codex_rollout::rollout_id_from_path(&replacement_path).expect("replacement rollout id");
    assert_ne!(rollout_id, thread_id);
    let before = tokio::fs::read(&replacement_path)
        .await
        .expect("read replacement before append");
    store
        .resume_thread(ResumeThreadParams {
            history_revision: None,
            thread_id,
            rollout_path: None,
            history: None,
            include_archived: false,
            metadata: thread_metadata(),
        })
        .await
        .expect("resume reverted thread");
    let receipt = store
        .append_items(AppendThreadItemsParams {
            thread_id,
            items: vec![turn_started("new-turn")],
        })
        .await
        .expect("append to reverted thread")
        .expect("canonical receipt");
    let [AppendThreadItemPosition::Persisted(span)] = receipt.positions.as_slice() else {
        panic!("expected one persisted position");
    };
    let after = tokio::fs::read(&replacement_path)
        .await
        .expect("read replacement after append");
    assert_eq!(receipt.rollout_id, rollout_id);
    assert_eq!(span.byte_start, before.len() as u64);
    assert_eq!(span.byte_end, after.len() as u64);
    assert_eq!(receipt.frontier, span.byte_end);
    assert!(span.ordinal.is_some());
    let record = record_at(&after, span);
    assert_eq!(record.ordinal, span.ordinal);
    assert!(
        matches!(record.item, RolloutItem::EventMsg(EventMsg::TurnStarted(event)) if event.turn_id == "new-turn")
    );
    store.shutdown_thread(thread_id).await.expect("shutdown");
}

#[tokio::test]
async fn in_memory_append_reports_no_canonical_position() {
    let store = InMemoryThreadStore::default();
    let receipt = ThreadStore::append_items(
        &store,
        AppendThreadItemsParams {
            thread_id: ThreadId::new(),
            items: vec![turn_started("turn")],
        },
    )
    .await
    .expect("append in memory");
    assert_eq!(receipt, None);
}

#[tokio::test]
async fn live_thread_forwards_writer_receipts_after_metadata_processing() {
    let home = TempDir::new().expect("temp dir");
    let config = test_config(home.path());
    let state_db = codex_state::StateRuntime::init(
        config.sqlite.clone(),
        config.default_model_provider_id.clone(),
    )
    .await
    .expect("initialize state database");
    let store = Arc::new(LocalThreadStore::new(config, Some(state_db.clone())));
    let thread_id = ThreadId::new();
    let live_thread = LiveThread::create(
        store.clone(),
        create_params(thread_id, ThreadHistoryMode::Legacy),
    )
    .await
    .expect("create live thread");
    let path = store
        .live_rollout_path(thread_id)
        .await
        .expect("rollout path");

    let empty = live_thread
        .append_items(&[])
        .await
        .expect("observe empty writer")
        .expect("canonical receipt");
    assert_eq!(empty.rollout_id, thread_id);
    assert!(empty.positions.is_empty());
    assert_eq!(empty.frontier, 0);
    assert!(!path.exists());
    assert!(
        state_db
            .get_thread(thread_id)
            .await
            .expect("read metadata")
            .is_none()
    );

    let receipt = live_thread
        .append_items(&[
            RolloutItem::ResponseItem(ResponseItem::Other.into()),
            legacy_user_message("observed append"),
            RolloutItem::ResponseItem(ResponseItem::Other.into()),
        ])
        .await
        .expect("append through live thread")
        .expect("canonical receipt");
    let [
        AppendThreadItemPosition::Filtered {
            byte_frontier: before,
        },
        AppendThreadItemPosition::Persisted(span),
        AppendThreadItemPosition::Filtered {
            byte_frontier: after,
        },
    ] = receipt.positions.as_slice()
    else {
        panic!("expected filtered and persisted positions in raw input order");
    };
    let bytes = tokio::fs::read(&path).await.expect("read rollout");
    assert_eq!(receipt.rollout_id, thread_id);
    assert_eq!(*before, span.byte_start);
    assert_eq!(*after, span.byte_end);
    assert_eq!(receipt.frontier, span.byte_end);
    assert!(receipt.frontier <= bytes.len() as u64);
    assert!(
        matches!(record_at(&bytes, span).item, RolloutItem::EventMsg(EventMsg::UserMessage(event)) if event.message == "observed append")
    );
    let metadata = state_db
        .get_thread(thread_id)
        .await
        .expect("read metadata")
        .expect("materialized thread metadata");
    assert_eq!(
        metadata.first_user_message.as_deref(),
        Some("observed append")
    );
    assert_eq!(metadata.preview.as_deref(), Some("observed append"));
    assert_eq!(metadata.title, "observed append");

    let observed = live_thread
        .append_items(&[])
        .await
        .expect("observe materialized writer")
        .expect("canonical receipt");
    assert!(observed.positions.is_empty());
    assert_eq!(observed.rollout_id, thread_id);
    assert_eq!(observed.frontier, bytes.len() as u64);
    live_thread.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn live_thread_in_memory_returns_no_canonical_receipt() {
    let store = Arc::new(InMemoryThreadStore::default());
    let thread_id = ThreadId::new();
    let live_thread = LiveThread::create(
        store.clone(),
        create_params(thread_id, ThreadHistoryMode::Legacy),
    )
    .await
    .expect("create live thread");
    let before = store.calls().await;
    assert_eq!(
        live_thread.append_items(&[]).await.expect("empty append"),
        None
    );
    assert_eq!(store.calls().await, before);
    assert_eq!(
        live_thread
            .append_items(&[legacy_user_message("in-memory append")])
            .await
            .expect("append through live thread"),
        None
    );
    let calls = store.calls().await;
    assert_eq!(calls.append_items, before.append_items + 1);
    assert_eq!(
        calls.update_thread_metadata,
        before.update_thread_metadata + 1
    );
    live_thread.shutdown().await.expect("shutdown");
}

fn record_at(bytes: &[u8], span: &RolloutRecordSpan) -> codex_rollout::RolloutLine {
    let start = usize::try_from(span.byte_start).expect("start offset");
    let end = usize::try_from(span.byte_end).expect("end offset");
    assert_eq!(bytes[end - 1], b'\n');
    codex_rollout::parse_rollout_line_bytes(&bytes[start..end]).expect("decode record span")
}

fn create_params(thread_id: ThreadId, history_mode: ThreadHistoryMode) -> CreateThreadParams {
    CreateThreadParams {
        attached_thread: false,
        creator_user_id: None,
        creator_account_id: None,
        session_id: thread_id.into(),
        thread_id,
        extra_config: None,
        forked_from_id: None,
        parent_thread_id: None,
        source: SessionSource::Exec,
        thread_source: None,
        originator: "test_originator".to_string(),
        base_instructions: BaseInstructions::default(),
        dynamic_tools: Vec::new(),
        selected_capability_roots: Vec::new(),
        multi_agent_version: None,
        agent_usage_hint_binding: AgentUsageHintBinding::Resolve,
        history_mode,
        history_base: None,
        subagent_history_start_ordinal: None,
        initial_window_id: "window-1".to_string(),
        runtime_workspace_roots: None,
        metadata: thread_metadata(),
    }
}

fn thread_metadata() -> ThreadPersistenceMetadata {
    ThreadPersistenceMetadata {
        cwd: Some(std::env::current_dir().expect("cwd")),
        model_provider: "test-provider".to_string(),
        memory_mode: ThreadMemoryMode::Enabled,
    }
}

fn legacy_user_message(message: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::UserMessage(UserMessageEvent {
        message: message.to_string(),
        ..Default::default()
    }))
}

fn turn_started(turn_id: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
        turn_attribution: None,
        turn_id: turn_id.to_string(),
        root_turn_id: None,
        trace_id: None,
        started_at: Some(10),
        model_context_window: None,
        collaboration_mode_kind: Default::default(),
    }))
}

fn turn_completed(turn_id: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
        root_turn_id: None,
        turn_id: turn_id.to_string(),
        last_agent_message: None,
        error: None,
        started_at: Some(10),
        completed_at: Some(20),
        duration_ms: Some(10_000),
        time_to_first_token_ms: None,
    }))
}
