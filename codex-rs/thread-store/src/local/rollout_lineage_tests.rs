use std::fs;
use std::io::Write;
use std::num::NonZeroUsize;
use std::path::Path;

use codex_protocol::ThreadId;
use codex_protocol::history_window::ThreadHistoryCheckpoint;
use codex_protocol::items::ContextCompactionItem;
use codex_protocol::items::TurnItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HistoryPosition;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::RolloutBytePosition;
use codex_protocol::protocol::SessionMeta;
use codex_protocol::protocol::SessionMetaLine;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::protocol::TurnAbortedEvent;
use codex_protocol::protocol::TurnStartedEvent;
use codex_rollout::CompactedItem;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutLine;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::super::LocalThreadStore;
use super::super::test_support::test_config;
use super::RolloutLineageSegment;
use crate::ForkBoundary;
use crate::LoadThreadHistoryParams;
use crate::PrepareForkParams;
use crate::StoredThreadHistory;
use crate::ThreadStore;
use crate::ThreadStoreError;

// Merge-safety anchor: paginated resume uses accepted persisted checkpoints, not projected visual compaction items.
#[tokio::test]
async fn latest_checkpoint_ignores_visual_items_and_selects_the_last_compacted_record() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let thread_id = ThreadId::new();
    let path = write_rollout(
        home.path(),
        thread_id,
        /*history_base*/ None,
        /*next_ordinal*/ 1,
    );

    assert_eq!(latest_checkpoint(&store, thread_id).await, None);
    append_rollout_lines(&path, [(1, visual_compaction(thread_id))]);
    assert_eq!(latest_checkpoint(&store, thread_id).await, None);
    append_rollout_lines(&path, [(2, compacted("first"))]);
    assert_eq!(
        latest_checkpoint(&store, thread_id).await,
        Some(checkpoint(&path, thread_id, 2))
    );
    append_rollout_lines(&path, [(3, compacted("latest"))]);
    assert_eq!(
        latest_checkpoint(&store, thread_id).await,
        Some(checkpoint(&path, thread_id, 3))
    );
}

#[tokio::test]
async fn captured_source_frontier_excludes_a_later_checkpoint() {
    let home = TempDir::new().expect("temp dir");
    let config = test_config(home.path());
    let state_db = codex_state::StateRuntime::init(
        config.sqlite.clone(),
        config.default_model_provider_id.clone(),
    )
    .await
    .expect("initialize state database");
    let thread_id = ThreadId::from_u128(101);
    let path = write_rollout(
        home.path(),
        thread_id,
        /*history_base*/ None,
        /*next_ordinal*/ 1,
    );
    append_rollout_lines(&path, [(1, compacted("at capture"))]);
    let first = checkpoint(&path, thread_id, 1);
    let captured = RolloutBytePosition {
        rollout_id: thread_id,
        byte_offset: fs::metadata(&path).expect("captured source").len(),
    };
    append_rollout_lines(&path, [(2, compacted("after capture"))]);
    let later = checkpoint(&path, thread_id, 2);
    let mut metadata = codex_state::ThreadMetadataBuilder::new(
        thread_id,
        path.clone(),
        chrono::Utc::now(),
        codex_protocol::protocol::SessionSource::Exec,
    );
    metadata.history_mode = ThreadHistoryMode::Paginated;
    state_db
        .upsert_thread(&metadata.build(config.default_model_provider_id.as_str()))
        .await
        .expect("seed paginated thread metadata");
    let store = LocalThreadStore::new(config, Some(state_db));
    assert_eq!(
        store
            .latest_paginated_compacted_checkpoint(thread_id, captured)
            .await
            .expect("checkpoint at captured frontier"),
        Some(first)
    );
    assert_eq!(
        store
            .latest_paginated_compacted_checkpoint(
                thread_id,
                RolloutBytePosition {
                    rollout_id: thread_id,
                    byte_offset: fs::metadata(&path).expect("current source").len(),
                },
            )
            .await
            .expect("checkpoint at current frontier"),
        Some(later)
    );
}

#[tokio::test]
async fn latest_checkpoint_respects_ancestor_cutoff_and_source_rollout_identity() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let owner = ThreadId::new();
    let source_rollout = ThreadId::new();
    let child = ThreadId::new();
    let original = write_rollout(
        home.path(),
        owner,
        /*history_base*/ None,
        /*next_ordinal*/ 1,
    );
    append_rollout_lines(
        &original,
        [(1, compacted("included")), (3, compacted("excluded"))],
    );
    let source = create_branch(home.path().join("sessions"), owner, source_rollout).join(format!(
        "rollout-2026-07-16T00-00-00-{owner}_{source_rollout}.jsonl"
    ));
    fs::rename(original, &source).expect("name reverted source rollout");
    let cutoff = history_position(&source, source_rollout, /*end_ordinal_exclusive*/ 2);
    let child_path = write_rollout(home.path(), child, Some(cutoff), /*next_ordinal*/ 1);
    let expected = Some(checkpoint(&source, source_rollout, 1));
    assert_eq!(latest_checkpoint(&store, child).await, expected);
    let reads = super::AncestorReads::default();
    let ordinal_cutoff = HistoryPosition {
        end_byte_offset: fs::metadata(&source).expect("source metadata").len(),
        ..cutoff
    };
    let byte_cutoff = HistoryPosition {
        end_ordinal_exclusive: 4,
        ..cutoff
    };
    for end in [ordinal_cutoff, byte_cutoff] {
        assert_eq!(
            super::super::thread_history_materialization::latest_paginated_compacted_checkpoint(
                &store,
                source_rollout,
                &source,
                &reads,
                /*start_ordinal*/ 1,
                Some(end),
                /*source_byte_cap*/ None,
            )
            .await
            .expect("scan bounded source"),
            expected
        );
    }

    let compressed = source.with_extension("jsonl.zst");
    let input = fs::File::open(&source).expect("open source rollout");
    let output = fs::File::create(&compressed).expect("create compressed rollout");
    zstd::stream::copy_encode(input, output, /*level*/ 3).expect("compress source rollout");
    fs::remove_file(&source).expect("remove plain source rollout");
    assert_eq!(latest_checkpoint(&store, child).await, expected);

    append_rollout_lines(&child_path, [(3, compacted("child"))]);
    assert_eq!(
        latest_checkpoint(&store, child).await,
        Some(checkpoint(&child_path, child, 3))
    );
    assert_eq!(
        store
            .resolve_rollout_lineage_for_history_page(child)
            .await
            .expect("resolve history-page lineage")
            .latest_paginated_compacted_checkpoint(
                &store,
                RolloutBytePosition {
                    rollout_id: source_rollout,
                    byte_offset: expected.expect("source checkpoint").byte_offset,
                }
            )
            .await
            .expect("scan only through the captured ancestor"),
        expected
    );
}

#[tokio::test]
async fn latest_checkpoint_hides_attached_parent_and_inherited_abort() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let parent = ThreadId::new();
    let child = ThreadId::new();
    let parent_path = write_rollout(
        home.path(),
        parent,
        /*history_base*/ None,
        /*next_ordinal*/ 1,
    );
    append_rollout_lines(&parent_path, [(1, compacted("hidden parent"))]);
    let cutoff = history_position(&parent_path, parent, /*end_ordinal_exclusive*/ 2);
    let child_path = write_rollout(home.path(), child, Some(cutoff), /*next_ordinal*/ 1);
    update_rollout_meta(&child_path, |meta| {
        meta.attached_thread = true;
        meta.forked_from_id = Some(parent);
        meta.forked_from_ordinal_exclusive = Some(cutoff.end_ordinal_exclusive);
    });
    append_rollout_lines(&child_path, [(3, parent_abort())]);

    assert_eq!(latest_checkpoint(&store, child).await, None);
    let existing = store
        .resolve_rollout_lineage(child, /*initial_path*/ None)
        .await
        .expect("resolve complete lineage");
    assert_eq!(
        existing
            .latest_paginated_compacted_checkpoint(
                &store,
                RolloutBytePosition {
                    rollout_id: child,
                    byte_offset: fs::metadata(&child_path).expect("child metadata").len(),
                }
            )
            .await
            .expect("scan visible lineage"),
        None
    );
    append_rollout_lines(&child_path, [(4, compacted("visible child"))]);
    assert_eq!(
        latest_checkpoint(&store, child).await,
        Some(checkpoint(&child_path, child, 4))
    );
}

#[tokio::test]
async fn latest_checkpoint_hides_copied_subagent_prefix() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let thread_id = ThreadId::new();
    let path = write_rollout(
        home.path(),
        thread_id,
        /*history_base*/ None,
        /*next_ordinal*/ 1,
    );
    update_rollout_meta(&path, |meta| meta.subagent_history_start_ordinal = Some(5));
    append_rollout_lines(&path, [(1, compacted("hidden copied history"))]);
    assert_eq!(latest_checkpoint(&store, thread_id).await, None);

    append_rollout_lines(&path, [(5, compacted("visible subagent"))]);
    assert_eq!(
        latest_checkpoint(&store, thread_id).await,
        Some(checkpoint(&path, thread_id, 5))
    );
}

#[tokio::test]
async fn latest_checkpoint_uses_projection_line_and_ordinal_admission() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let thread_id = ThreadId::new();
    let path = write_rollout(
        home.path(),
        thread_id,
        /*history_base*/ None,
        /*next_ordinal*/ 1,
    );
    append_rollout_lines(
        &path,
        [
            (1, compacted("accepted")),
            (2, turn_started("turn")),
            (2, compacted("duplicate")),
            (1, compacted("regressed")),
        ],
    );
    assert_eq!(
        latest_checkpoint(&store, thread_id).await,
        Some(checkpoint(&path, thread_id, 1))
    );

    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open rollout");
    writeln!(file, "{{\"timestamp\":\"2026-07-16T00:00:00.000Z\",\"ordinal\":90,\"type\":\"unknown_future_item\",\"payload\":{{}}}}").expect("append unknown line");
    writeln!(file, "{}", rollout_line(3, compacted("after unknown"))).expect("append checkpoint");
    assert_eq!(
        latest_checkpoint(&store, thread_id).await,
        Some(checkpoint(&path, thread_id, 3))
    );

    write!(file, "{}", rollout_line(4, compacted("unfinished")))
        .expect("append partial checkpoint");
    assert_eq!(
        latest_checkpoint(&store, thread_id).await,
        Some(checkpoint(&path, thread_id, 3))
    );
    writeln!(file).expect("finish checkpoint");
    assert_eq!(
        latest_checkpoint(&store, thread_id).await,
        Some(checkpoint(&path, thread_id, 4))
    );
}

// Merge-safety anchor: finite Recall can cross a frozen fork boundary without decoding an older closed interval.
#[tokio::test]
async fn finite_recall_stops_at_the_opening_checkpoint_across_a_frozen_parent_prefix() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let parent = ThreadId::new();
    let child = ThreadId::new();
    let parent_path = write_rollout(home.path(), parent, None, /*next_ordinal*/ 1);
    // An invalid earlier record distinguishes a bounded read from full replay followed by slicing.
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&parent_path)
        .expect("open parent");
    writeln!(file, "invalid record").expect("write older corruption");
    drop(file);
    append_rollout_lines(
        &parent_path,
        [(2, compacted("opening")), (3, turn_started("parent"))],
    );
    let cutoff = HistoryPosition {
        thread_id: parent,
        end_ordinal_exclusive: 4,
        end_byte_offset: fs::metadata(&parent_path).expect("parent prefix").len(),
    };
    append_rollout_lines(&parent_path, [(4, compacted("outside fork"))]);
    let child_path = write_rollout(home.path(), child, Some(cutoff), /*next_ordinal*/ 1);
    append_rollout_lines(
        &child_path,
        [
            (5, turn_started("child")),
            (6, compacted("closing")),
            (7, turn_started("open tail")),
        ],
    );
    let params = LoadThreadHistoryParams {
        thread_id: child,
        include_archived: true,
    };
    let items = store
        .load_recall_items(params.clone(), NonZeroUsize::MIN)
        .await
        .expect("read newest closed interval");
    assert_eq!(
        serde_json::to_value(items).expect("serialize interval"),
        serde_json::json!([
            turn_started("parent"),
            turn_started("child"),
            compacted("closing")
        ])
    );
    store
        .load_recall_items(params, NonZeroUsize::MAX)
        .await
        .expect_err("the older interval must reject its invalid record when requested");
}

// Merge-safety anchor: complete-history fixtures preserve frozen ancestry ordinals across archived and compressed rollouts without replaying excluded suffixes.
#[tokio::test]
async fn load_history_replays_nested_archived_lineage_with_frozen_ordinals() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let root = ThreadId::default();
    let middle = ThreadId::default();
    let child = ThreadId::default();
    let root_item = turn_started("root");
    let middle_item = turn_started("middle");
    let child_item = turn_started("child");
    let root_path = write_rollout_under(
        home.path().join("archived_sessions"),
        root,
        /*history_base*/ None,
        /*next_ordinal*/ 1,
    );
    append_rollout_lines(
        root_path.as_path(),
        [
            (1, root_item.clone()),
            (7, turn_started("excluded root suffix")),
        ],
    );
    let root_end = history_position(root_path.as_path(), root, /*end_ordinal_exclusive*/ 4);
    let middle_path = write_rollout(home.path(), middle, Some(root_end), /*next_ordinal*/ 1);
    append_rollout_lines(
        middle_path.as_path(),
        [
            (6, middle_item.clone()),
            (9, turn_started("excluded middle suffix")),
        ],
    );
    let middle_end = history_position(
        middle_path.as_path(),
        middle,
        /*end_ordinal_exclusive*/ 7,
    );
    let child_path = write_rollout(
        home.path(),
        child,
        Some(middle_end),
        /*next_ordinal*/ 1,
    );
    append_rollout_lines(child_path.as_path(), [(8, child_item.clone())]);
    let session_meta = codex_rollout::read_session_meta_line(child_path.as_path())
        .await
        .expect("read current session metadata");
    let expected = StoredThreadHistory {
        thread_id: child,
        revision: None,
        items: vec![
            RolloutItem::SessionMeta(Box::new(session_meta)),
            root_item,
            middle_item,
            child_item,
        ],
    };

    let history = store
        .load_history(LoadThreadHistoryParams {
            thread_id: child,
            include_archived: false,
        })
        .await
        .expect("load complete history with archived ancestry");
    assert_eq!(
        serde_json::to_value(history).expect("serialize history"),
        serde_json::to_value(&expected).expect("serialize expected history")
    );

    let archived_path = create_branch(home.path().join("archived_sessions"), child, child)
        .join(child_path.file_name().expect("child rollout filename"));
    fs::rename(child_path, &archived_path).expect("archive current rollout");
    let err = store
        .load_history(LoadThreadHistoryParams {
            thread_id: child,
            include_archived: false,
        })
        .await
        .expect_err("active-only history must reject an archived current rollout");
    assert!(matches!(err, ThreadStoreError::InvalidRequest { .. }));
    let history = store
        .load_history(LoadThreadHistoryParams {
            thread_id: child,
            include_archived: true,
        })
        .await
        .expect("load archived complete history");
    assert_eq!(
        serde_json::to_value(history).expect("serialize archived history"),
        serde_json::to_value(&expected).expect("serialize expected history")
    );

    for path in [&root_path, &middle_path, &archived_path] {
        let input = fs::File::open(path).expect("open rollout");
        let output =
            fs::File::create(path.with_extension("jsonl.zst")).expect("create compressed rollout");
        zstd::stream::copy_encode(input, output, /*level*/ 3).expect("compress rollout");
        fs::remove_file(path).expect("remove plain rollout");
    }
    let history = store
        .load_history(LoadThreadHistoryParams {
            thread_id: child,
            include_archived: true,
        })
        .await
        .expect("load complete history from compressed lineage");
    assert_eq!(
        serde_json::to_value(history).expect("serialize compressed history"),
        serde_json::to_value(expected).expect("serialize expected history")
    );
    assert!(
        [root_path, middle_path, archived_path]
            .iter()
            .all(|path| !path.exists())
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_reference_lineage_escaping_symlinked_sessions_root() {
    let home = TempDir::new().expect("temp dir");
    let external = TempDir::new().expect("external temp dir");
    let external_sessions = external.path().join("sessions");
    fs::create_dir_all(external_sessions.as_path()).expect("create external sessions");
    std::os::unix::fs::symlink(external_sessions.as_path(), home.path().join("sessions"))
        .expect("symlink sessions");
    let escaped = TempDir::new().expect("escaped temp dir");
    let escaped_rollouts = escaped.path().join("rollouts");
    fs::create_dir_all(escaped_rollouts.as_path()).expect("create escaped rollouts");
    std::os::unix::fs::symlink(escaped_rollouts.as_path(), external_sessions.join("2026"))
        .expect("symlink nested sessions directory");
    let store = store_with_state(home.path()).await;
    let thread_id = ThreadId::default();
    let path = write_rollout(
        home.path(),
        thread_id,
        /*history_base*/ None,
        /*next_ordinal*/ 3,
    );
    // Discovery skips nested symlinks. Select this path through the catalog to exercise the
    // reference reader's independent canonical-root check.
    let mut metadata = codex_state::ThreadMetadataBuilder::new(
        thread_id,
        path,
        chrono::Utc::now(),
        codex_protocol::protocol::SessionSource::Cli,
    );
    metadata.history_mode = ThreadHistoryMode::Paginated;
    store
        .state_db()
        .await
        .expect("SQLite store")
        .upsert_thread(&metadata.build("test-provider"))
        .await
        .expect("index selected rollout");

    let error = store
        .resolve_rollout_lineage_for_reference(thread_id)
        .await
        .expect_err("escaping reference lineage should be rejected");

    assert!(error.to_string().contains("must be in Codex home"));
}

#[tokio::test]
async fn resolves_nested_lineage_with_empty_intermediate_segments() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let root = ThreadId::default();
    let middle = ThreadId::default();
    let child = ThreadId::default();
    let root_path = write_rollout(
        home.path(),
        root,
        /*history_base*/ None,
        /*next_ordinal*/ 6,
    );
    let root_end = history_position(root_path.as_path(), root, /*end_ordinal_exclusive*/ 4);
    let middle_path = write_rollout(home.path(), middle, Some(root_end), /*next_ordinal*/ 1);
    let middle_end = history_position(
        middle_path.as_path(),
        middle,
        /*end_ordinal_exclusive*/ 5,
    );
    let child_path = write_rollout(
        home.path(),
        child,
        Some(middle_end),
        /*next_ordinal*/ 3,
    );

    let lineage = store
        .resolve_rollout_lineage(child, /*initial_path*/ None)
        .await
        .expect("resolve nested lineage");

    assert_eq!(
        lineage.segments,
        vec![
            RolloutLineageSegment {
                owner: root,
                rollout_id: root,
                rollout_path: root_path.clone(),
                start_ordinal: 1,
                end: Some(root_end),
                hides_parent: false,
            },
            RolloutLineageSegment {
                owner: middle,
                rollout_id: middle,
                rollout_path: middle_path.clone(),
                start_ordinal: 5,
                end: Some(middle_end),
                hides_parent: false,
            },
            RolloutLineageSegment {
                owner: child,
                rollout_id: child,
                rollout_path: child_path,
                start_ordinal: 6,
                end: None,
                hides_parent: false,
            },
        ]
    );
}

#[tokio::test]
async fn resolves_archived_ancestors() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let root = ThreadId::default();
    let child = ThreadId::default();
    let root_path = write_rollout_under(
        home.path().join("archived_sessions"),
        root,
        /*history_base*/ None,
        /*next_ordinal*/ 3,
    );
    write_rollout(
        home.path(),
        child,
        Some(history_position(
            root_path.as_path(),
            root,
            /*end_ordinal_exclusive*/ 3,
        )),
        /*next_ordinal*/ 2,
    );

    let lineage = store
        .resolve_rollout_lineage(child, /*initial_path*/ None)
        .await
        .expect("resolve archived ancestor");

    assert_eq!(lineage.segments[0].rollout_path, root_path);
}

#[tokio::test]
async fn unreadable_ancestor_recovers_from_another_copy_of_the_same_rollout() {
    let temp = TempDir::new().expect("temp dir");
    let home = temp.path().canonicalize().expect("canonical home");
    let store = store_with_state(&home).await;
    let owner = ThreadId::new();
    let root = ThreadId::new();
    let child = ThreadId::new();
    let original = write_rollout(
        &home, owner, /*history_base*/ None, /*next_ordinal*/ 5,
    );
    // Reverted rollout filenames contain the owner's stable thread ID and a distinct rollout ID.
    let name = format!("rollout-2026-07-16T00-00-00-{owner}_{root}.jsonl");
    let active = create_branch(home.join("sessions"), owner, root).join(&name);
    fs::rename(original, &active).expect("name reverted rollout");
    let end = history_position(&active, root, /*end_ordinal_exclusive*/ 3);
    let child_path = write_rollout(&home, child, Some(end), /*next_ordinal*/ 2);
    let archived = create_branch(home.join("archived_sessions"), owner, root).join(name);
    let contents = fs::read_to_string(&active).expect("read active rollout");
    let load_context = || {
        store.load_latest_model_context(LoadThreadHistoryParams {
            thread_id: child,
            include_archived: false,
        })
    };
    let load_history = || {
        store.load_history(LoadThreadHistoryParams {
            thread_id: child,
            include_archived: false,
        })
    };
    let expected = load_context().await.expect("load intact context").items;
    let expected = serde_json::to_value(expected).expect("serialize context");
    let expected_history = load_history().await.expect("load intact history").items;
    let expected_history = serde_json::to_value(expected_history).expect("serialize history");
    let compressed = active.with_extension("jsonl.zst");
    let header = contents
        .split_inclusive('\n')
        .next()
        .expect("session header");
    write_unfinished_frame(&compressed, header);
    fs::remove_file(&active).expect("remove plain rollout");

    let assert_original_error = async || {
        let err = load_context().await.expect_err("no usable copy");
        assert!(
            err.to_string()
                .ends_with(&format!("{}: incomplete frame", compressed.display())),
            "{err}"
        );
        let err = load_history().await.expect_err("no usable history copy");
        assert!(
            err.to_string()
                .ends_with(&format!("{}: incomplete frame", compressed.display())),
            "{err}"
        );
    };
    assert_original_error().await;
    // History pages read projected rows and only need the ancestor header for its bounds.
    let page = store
        .resolve_rollout_lineage_for_history_page(child)
        .await
        .expect("page with only the short active copy");
    assert_eq!(page.segments[0].rollout_path, compressed);
    let child_contents = fs::read_to_string(&child_path).expect("read child");
    let checkpoint = serde_json::json!({
        "timestamp": "2026-07-16T00:00:00.000Z", "ordinal": 5, "type": "compacted",
        "payload": {"message": "child checkpoint", "replacement_history": [], "window_number": 1}
    });
    fs::write(&child_path, format!("{child_contents}{checkpoint}\n")).expect("append checkpoint");
    let context = load_context()
        .await
        .expect("resume at the newer checkpoint");
    assert!(matches!(
        context.items.as_slice(),
        [RolloutItem::SessionMeta(_), RolloutItem::Compacted(item)] if item.message == "child checkpoint"
    ));
    fs::write(&child_path, child_contents).expect("restore child");
    fs::write(
        &archived,
        contents.replace(&owner.to_string(), &root.to_string()),
    )
    .expect("stage another owner's history");
    assert_original_error().await;

    let archive = contents.split_inclusive('\n').take(4).collect::<String>();
    fs::write(&archived, archive).expect("restore matching archived copy");
    let context = load_context().await.expect("resume from archive").items;
    assert_eq!(
        serde_json::to_value(context).expect("serialize resumed context"),
        expected
    );
    let history = load_history()
        .await
        .expect("load history from archive")
        .items;
    assert_eq!(
        serde_json::to_value(history).expect("serialize resumed history"),
        expected_history
    );
    let fork = store
        .prepare_fork(PrepareForkParams {
            thread_id: child,
            boundary: ForkBoundary::Latest,
        })
        .await
        .expect("fork from archive");
    assert_eq!(
        serde_json::to_value(fork.model_context.as_ref()).expect("serialize fork context"),
        expected
    );

    let assert_archive_projected = async |expected_offset| {
        let err = store
            .prepare_fork(PrepareForkParams {
                thread_id: child,
                boundary: ForkBoundary::ThroughTurn("missing".to_string()),
            })
            .await
            .expect_err("turn is missing after projection");
        assert!(
            matches!(&err, crate::ThreadStoreError::InvalidRequest { message } if message == "turn not found: missing"),
            "{err}"
        );
        let projection = super::super::thread_history::projection_state(&store, root)
            .await
            .expect("read checkpoint")
            .expect("ancestor projected");
        assert_eq!(projection.next_byte_offset, expected_offset);
    };
    assert_archive_projected(end.end_byte_offset).await;

    // The ancestor's own projection can advance beyond the child's inherited prefix.
    super::super::thread_history_materialization::materialize_to_sqlite(&store, root, &archived)
        .await
        .expect("project the rest of the archive");
    let projected = fs::metadata(&archived).expect("archive size").len();
    let prefix = &contents.as_bytes()[..end.end_byte_offset as usize];
    let compressed_prefix = zstd::encode_all(prefix, /*level*/ 0).expect("compress prefix");
    fs::write(&compressed, compressed_prefix).expect("replace active copy with a shorter stream");
    fs::write(&archived, prefix).expect("shorten archive to the inherited prefix");
    assert_archive_projected(projected).await;
}

#[tokio::test]
async fn child_pages_retry_unreadable_ancestor_for_projection_and_hydration()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let home = temp.path().canonicalize()?;
    let store = store_with_state(&home).await;
    let root = ThreadId::new();
    let child = ThreadId::new();
    let active = write_rollout(&home, root, None, 1);
    let header = fs::read_to_string(&active)?;
    let call = RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
        thread_id: root,
        turn_id: "turn".to_owned(),
        item: TurnItem::McpToolCall(serde_json::from_value(serde_json::json!({
            "id": "call", "server": "fixture", "tool": "inherited",
            "arguments": {}, "status": "completed",
        }))?),
        content_token_count: None,
        started_at_ms: Some(0),
        completed_at_ms: 1,
    }));
    append_rollout_lines(
        &active,
        [
            (1, turn_started("turn")),
            (2, call),
            (3, compacted("inherited")),
        ],
    );
    let end = history_position(&active, root, 4);
    append_rollout_lines(&active, [(4, compacted("excluded"))]);
    let child_path = write_rollout(&home, child, Some(end), 1);
    let metadata = codex_state::ThreadMetadataBuilder::new(
        child,
        child_path,
        chrono::Utc::now(),
        codex_protocol::protocol::SessionSource::Cli,
    );
    store
        .state_db()
        .await
        .expect("state")
        .upsert_thread(&metadata.build("test-provider"))
        .await?;
    let archived = create_branch(home.join("archived_sessions"), root, root)
        .join(active.file_name().expect("filename"));
    let contents = fs::read_to_string(&active)?;
    write_unfinished_frame(&active.with_extension("jsonl.zst"), &header);
    fs::remove_file(active)?;
    let page = || {
        store.list_items(crate::ListItemsParams {
            thread_id: child,
            history_window: None,
            item_ids: None,
            turn_id: None,
            include_archived: false,
            position: None,
            page_size: 10,
            sort_direction: crate::SortDirection::Asc,
            sort_key: crate::ItemSortKey::CreatedAtOrdinal,
            after_updated_at_ordinal: None,
        })
    };
    let original = page().await.expect_err("missing alternative");
    assert!(
        original.to_string().contains("incomplete frame"),
        "{original}"
    );
    fs::write(
        &archived,
        contents.replace(&root.to_string(), &child.to_string()),
    )?;
    assert_eq!(
        page().await.expect_err("wrong owner").to_string(),
        original.to_string()
    );
    fs::write(&archived, &contents)?;
    let cold = page().await?;
    assert_eq!(cold.items.len(), 1);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&cold.items[0].item_json)?["tool"],
        "inherited"
    );
    assert_eq!(
        super::super::thread_history::projection_state(&store, root)
            .await?
            .expect("projection")
            .next_byte_offset,
        end.end_byte_offset
    );
    fs::remove_file(&archived)?;
    let inline = store
        .list_turns(crate::ListTurnsParams {
            thread_id: child,
            history_window: None,
            include_archived: false,
            cursor: None,
            page_size: 10,
            sort_direction: crate::SortDirection::Asc,
            items_view: crate::StoredTurnItemsView::NotLoaded,
        })
        .await?;
    assert_eq!(inline.turns.len(), 1);
    assert_eq!(inline.turns[0].turn_id, "turn");
    assert!(
        page()
            .await
            .expect_err("warm page still needs payload")
            .to_string()
            .contains("incomplete frame")
    );
    fs::write(&archived, contents)?;
    assert_eq!(page().await?.items, cold.items);
    assert_eq!(
        store
            .resolve_paginated_compacted_checkpoint(
                child,
                RolloutBytePosition {
                    rollout_id: root,
                    byte_offset: end.end_byte_offset,
                }
            )
            .await?,
        Some(checkpoint(&archived, root, 3))
    );
    let timeline = store
        .list_timeline(crate::ListTimelineParams {
            thread_id: child,
            cursor: None,
            page_size: 10,
        })
        .await?;
    assert!(timeline.items.iter().any(|entry| matches!(entry,
        codex_app_server_protocol::ThreadTimelineEntry::Item { item, .. }
        if matches!(&item.payload, codex_app_server_protocol::ThreadItemPayload::McpToolCall { tool, .. } if tool == "inherited")
    )));
    Ok(())
}

async fn store_with_state(home: &Path) -> LocalThreadStore {
    let config = test_config(home);
    let state = codex_state::StateRuntime::init(
        config.sqlite.clone(),
        config.default_model_provider_id.clone(),
    )
    .await
    .expect("initialize sqlite");
    LocalThreadStore::new(config, Some(state))
}

fn write_unfinished_frame(path: &Path, prefix: &str) {
    let mut encoder = zstd::Encoder::new(Vec::new(), /*level*/ 0).expect("create encoder");
    encoder
        .set_pledged_src_size(Some(prefix.len() as u64))
        .expect("set frame size");
    encoder.write_all(prefix.as_bytes()).expect("write prefix");
    encoder.flush().expect("flush unfinished frame");
    fs::write(path, encoder.get_ref()).expect("write unfinished frame");
}

#[tokio::test]
async fn indexed_ancestor_must_be_managed_and_owned_by_the_indexed_thread() {
    let temp = TempDir::new().expect("temp dir");
    let home = temp.path().canonicalize().expect("canonical home");
    let external_home = TempDir::new().expect("external home");
    let store = store_with_state(&home).await;
    let state = store.state_db().await.expect("SQLite store");
    let root = ThreadId::new();
    let child = ThreadId::new();
    let active = write_rollout(
        &home, root, /*history_base*/ None, /*next_ordinal*/ 3,
    );
    let archived = write_rollout_under(
        home.join("archived_sessions"),
        root,
        /*history_base*/ None,
        /*next_ordinal*/ 4,
    );
    let external = write_rollout(
        external_home.path(),
        root,
        /*history_base*/ None,
        /*next_ordinal*/ 3,
    );
    let end = history_position(&active, root, /*end_ordinal_exclusive*/ 3);
    write_rollout(&home, child, Some(end), /*next_ordinal*/ 2);
    let assert_lookup = async |indexed: &Path, expected: &Path| {
        let mut metadata = codex_state::ThreadMetadataBuilder::new(
            root,
            indexed.to_owned(),
            chrono::Utc::now(),
            codex_protocol::protocol::SessionSource::Cli,
        );
        metadata.history_mode = ThreadHistoryMode::Paginated;
        state
            .upsert_thread(&metadata.build("test-provider"))
            .await
            .expect("index ancestor");
        let existing = store
            .resolve_rollout_lineage(child, /*initial_path*/ None)
            .await
            .expect("resolve ancestor");
        let reference = store
            .resolve_rollout_lineage_for_reference(child)
            .await
            .expect("resolve reference");
        for lineage in [existing, reference] {
            assert_eq!(lineage.segments[0].rollout_path, expected);
        }
    };
    assert_lookup(&archived, &archived).await;
    assert_lookup(&external, &active).await;
    let contents = fs::read_to_string(&archived).expect("read archive");
    let (header, events) = contents.split_once('\n').expect("header and events");
    let legacy = header.replace("\"paginated\"", "\"legacy\"");
    fs::write(&archived, header).expect("shorten indexed archive");
    assert_lookup(&archived, &archived).await;
    fs::write(&archived, format!("{legacy}\n{events}")).expect("write legacy archive");
    assert_lookup(&archived, &active).await;
    let compressed = archived.with_extension("jsonl.zst");
    fs::write(
        &compressed,
        zstd::encode_all(contents.as_bytes(), /*level*/ 0).expect("compress archive"),
    )
    .expect("write complete compressed copy");
    fs::remove_file(&archived).expect("remove plain archive");
    assert_lookup(&compressed, &compressed).await;
    let load_context = || {
        store.load_latest_model_context(LoadThreadHistoryParams {
            thread_id: child,
            include_archived: false,
        })
    };
    let items = async || {
        serde_json::to_value(load_context().await.expect("load context").items)
            .expect("serialize context")
    };
    let expected = items().await;
    for prefix in [contents.as_str(), &contents[..header.len() + 1]] {
        write_unfinished_frame(&compressed, prefix);
        assert_lookup(&compressed, &compressed).await;
        assert_eq!(items().await, expected);
        let fork = store
            .prepare_fork(PrepareForkParams {
                thread_id: child,
                boundary: ForkBoundary::Latest,
            })
            .await
            .expect("fork using the intact active copy");
        assert_eq!(
            serde_json::to_value(fork.model_context.as_ref()).expect("serialize fork"),
            expected
        );
        let page = store
            .resolve_rollout_lineage_for_history_page(child)
            .await
            .expect("resolve page");
        assert_eq!(page.segments[0].rollout_path, compressed);
    }
    let wrong_owner = contents.replace(&root.to_string(), &ThreadId::new().to_string());
    fs::write(&active, &wrong_owner).expect("substitute another thread's history");
    let error = load_context()
        .await
        .expect_err("reject wrong owner on retry");
    assert!(
        error
            .to_string()
            .ends_with(&format!("{}: incomplete frame", compressed.display())),
        "{error}"
    );
    fs::remove_file(&compressed).expect("remove truncated archive");
    fs::write(&archived, &contents).expect("restore archive");
    assert_lookup(&active, &archived).await;
    fs::write(&active, []).expect("empty indexed rollout");
    assert_lookup(&active, &archived).await;
    fs::remove_file(&archived).expect("remove fallback");
    assert_invalid_lineage(
        &store,
        child,
        &format!("rollout at {} is empty", active.display()),
    )
    .await;

    #[cfg(unix)]
    {
        fs::copy(&external, &active).expect("restore active rollout");
        fs::write(
            &compressed,
            zstd::encode_all(contents.as_bytes(), /*level*/ 0).expect("compress archive"),
        )
        .expect("restore compressed archive");
        std::os::unix::fs::symlink(&external, &archived).expect("link plain sibling outside home");
        let alias = active.with_file_name(format!("rollout-2026-07-16T00-00-01-{root}.jsonl.zst"));
        std::os::unix::fs::symlink(&compressed, &alias).expect("link indexed compressed rollout");
        assert_lookup(&alias, &active).await;
    }
}

#[tokio::test]
async fn resolves_lineage_at_explicit_history_position() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let root = ThreadId::default();
    let child = ThreadId::default();
    let root_path = write_rollout(
        home.path(),
        root,
        /*history_base*/ None,
        /*next_ordinal*/ 6,
    );
    let root_end = history_position(root_path.as_path(), root, /*end_ordinal_exclusive*/ 4);
    let child_path = write_rollout(home.path(), child, Some(root_end), /*next_ordinal*/ 4);
    let end = history_position(
        child_path.as_path(),
        child,
        /*end_ordinal_exclusive*/ 6,
    );

    let lineage = store
        .resolve_rollout_lineage(child, /*initial_path*/ None)
        .await
        .expect("resolve child lineage")
        .truncate_at(end)
        .await
        .expect("resolve explicit position");

    assert_eq!(
        lineage.segments,
        vec![
            RolloutLineageSegment {
                owner: root,
                rollout_id: root,
                rollout_path: root_path.clone(),
                start_ordinal: 1,
                end: Some(root_end),
                hides_parent: false,
            },
            RolloutLineageSegment {
                owner: child,
                rollout_id: child,
                rollout_path: child_path.clone(),
                start_ordinal: 5,
                end: Some(end),
                hides_parent: false,
            },
        ]
    );
}

#[tokio::test]
async fn rejects_missing_cycles_and_out_of_bounds_offsets() {
    let home = TempDir::new().expect("temp dir");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let missing_parent = ThreadId::default();
    let missing_child = ThreadId::default();
    write_rollout(
        home.path(),
        missing_child,
        Some(unchecked_history_position(
            missing_parent,
            /*end_ordinal_exclusive*/ 1,
        )),
        /*next_ordinal*/ 2,
    );
    assert_invalid_lineage(&store, missing_child, "missing source rollout").await;

    let cycle_a = ThreadId::default();
    let cycle_b = ThreadId::default();
    write_rollout(
        home.path(),
        cycle_a,
        Some(unchecked_history_position(
            cycle_b, /*end_ordinal_exclusive*/ 1,
        )),
        /*next_ordinal*/ 2,
    );
    write_rollout(
        home.path(),
        cycle_b,
        Some(unchecked_history_position(
            cycle_a, /*end_ordinal_exclusive*/ 1,
        )),
        /*next_ordinal*/ 2,
    );
    assert_invalid_lineage(&store, cycle_a, "cycle detected").await;

    let root = ThreadId::default();
    let invalid_child = ThreadId::default();
    let root_path = write_rollout(
        home.path(),
        root,
        /*history_base*/ None,
        /*next_ordinal*/ 2,
    );
    write_rollout(
        home.path(),
        invalid_child,
        Some(HistoryPosition {
            thread_id: root,
            end_ordinal_exclusive: 2,
            end_byte_offset: fs::metadata(root_path).expect("root metadata").len() + 1,
        }),
        /*next_ordinal*/ 2,
    );
    assert_invalid_lineage(
        &store,
        invalid_child,
        "cutoff byte offset is past the source rollout",
    )
    .await;
}

async fn assert_invalid_lineage(store: &LocalThreadStore, thread_id: ThreadId, detail: &str) {
    let err = store
        .load_latest_model_context(LoadThreadHistoryParams {
            thread_id,
            include_archived: false,
        })
        .await
        .expect_err("lineage should be invalid");
    assert!(err.to_string().contains(detail), "{err}");
    let err = store
        .load_history(LoadThreadHistoryParams {
            thread_id,
            include_archived: false,
        })
        .await
        // Merge-safety anchor: complete history and latest model context reject the same invalid lineage.
        .expect_err("complete history should reject invalid lineage");
    assert!(err.to_string().contains(detail), "{err}");
}

async fn latest_checkpoint(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> Option<ThreadHistoryCheckpoint> {
    let lineage = store
        .resolve_rollout_lineage_for_history_page(thread_id)
        .await
        .expect("resolve history-page lineage");
    let leaf = lineage.segments().last().expect("visible source");
    lineage
        .latest_paginated_compacted_checkpoint(
            store,
            RolloutBytePosition {
                rollout_id: leaf.rollout_id(),
                byte_offset: fs::metadata(&leaf.rollout_path)
                    .expect("source metadata")
                    .len(),
            },
        )
        .await
        .expect("scan visible checkpoints")
}

fn checkpoint(path: &Path, rollout_id: ThreadId, ordinal: u64) -> ThreadHistoryCheckpoint {
    let bytes = fs::read(path).expect("read rollout");
    let mut end = 0;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        end += line.len();
        if let Ok(line) = codex_rollout::parse_rollout_line_bytes(line)
            && line.ordinal == Some(ordinal)
            && matches!(line.item, RolloutItem::Compacted(_))
        {
            return ThreadHistoryCheckpoint {
                rollout_id,
                byte_offset: end as u64,
                ordinal: Some(ordinal),
            };
        }
    }
    panic!("missing checkpoint ordinal {ordinal}")
}

fn compacted(message: &str) -> RolloutItem {
    RolloutItem::Compacted(Box::new(CompactedItem {
        message: message.to_string(),
        replacement_history: None,
        guardian_history: None,
        retained_context: None,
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

fn visual_compaction(thread_id: ThreadId) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
        thread_id,
        turn_id: "turn".to_string(),
        item: TurnItem::ContextCompaction(ContextCompactionItem {
            id: "visual-compaction".to_string(),
        }),
        content_token_count: None,
        started_at_ms: Some(0),
        completed_at_ms: 1,
    }))
}

fn parent_abort() -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::TurnAborted(TurnAbortedEvent {
        root_turn_id: None,
        turn_id: Some("parent".to_string()),
        reason: TurnAbortReason::Interrupted,
        error: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    }))
}

fn update_rollout_meta(path: &Path, update: impl FnOnce(&mut SessionMeta)) {
    let contents = fs::read_to_string(path).expect("read rollout");
    let (head, tail) = contents.split_once('\n').expect("session metadata line");
    let mut line = codex_rollout::parse_rollout_line(head).expect("parse session metadata line");
    let RolloutItem::SessionMeta(session_meta) = &mut line.item else {
        panic!("expected session metadata");
    };
    update(&mut session_meta.meta);
    fs::write(
        path,
        format!(
            "{}\n{tail}",
            serde_json::to_string(&line).expect("serialize session metadata")
        ),
    )
    .expect("update rollout metadata");
}

fn append_rollout_lines(path: &Path, items: impl IntoIterator<Item = (u64, RolloutItem)>) {
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open rollout for append");
    for (ordinal, item) in items {
        writeln!(file, "{}", rollout_line(ordinal, item)).expect("append rollout line");
    }
}

fn turn_started(turn_id: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
        turn_attribution: None,
        turn_id: turn_id.to_string(),
        root_turn_id: None,
        trace_id: None,
        started_at: None,
        model_context_window: None,
        collaboration_mode_kind: Default::default(),
    }))
}

fn write_rollout(
    home: &Path,
    thread_id: ThreadId,
    history_base: Option<HistoryPosition>,
    next_ordinal: u64,
) -> std::path::PathBuf {
    write_rollout_under(home.join("sessions"), thread_id, history_base, next_ordinal)
}

// Merge-safety anchor: discovery matches both the stable thread and immutable rollout directories, including archived alternatives.
fn create_branch(
    collection: std::path::PathBuf,
    thread_id: ThreadId,
    rollout_id: ThreadId,
) -> std::path::PathBuf {
    let directory = collection.join(format!("2026/07/16/{thread_id}/{thread_id}/{rollout_id}"));
    fs::create_dir_all(&directory).expect("create rollout directory");
    directory
}

fn write_rollout_under(
    collection: std::path::PathBuf,
    thread_id: ThreadId,
    history_base: Option<HistoryPosition>,
    next_ordinal: u64,
) -> std::path::PathBuf {
    let directory = create_branch(collection, thread_id, thread_id);
    let path = directory.join(format!("rollout-2026-07-16T00-00-00-{thread_id}.jsonl"));
    let initial_ordinal = history_base.map_or(0, |base| base.end_ordinal_exclusive);
    let mut lines = vec![rollout_line(
        initial_ordinal,
        RolloutItem::SessionMeta(Box::new(SessionMetaLine {
            meta: SessionMeta {
                session_id: thread_id.into(),
                id: thread_id,
                history_mode: ThreadHistoryMode::Paginated,
                history_base,
                ..SessionMeta::default()
            },
            git: None,
        })),
    )];
    for offset in 1..next_ordinal {
        let ordinal = initial_ordinal
            .checked_add(offset)
            .expect("fixture ordinal");
        lines.push(rollout_line(
            ordinal,
            RolloutItem::EventMsg(codex_protocol::protocol::EventMsg::ShutdownComplete),
        ));
    }
    fs::write(path.as_path(), format!("{}\n", lines.join("\n"))).expect("write rollout");
    path
}

fn rollout_line(ordinal: u64, item: RolloutItem) -> String {
    serde_json::to_string(&RolloutLine {
        timestamp: "2026-07-16T00:00:00.000Z".to_string(),
        ordinal: Some(ordinal),
        item,
    })
    .expect("serialize rollout line")
}

fn history_position(
    path: &Path,
    thread_id: ThreadId,
    end_ordinal_exclusive: u64,
) -> HistoryPosition {
    HistoryPosition {
        thread_id,
        end_ordinal_exclusive,
        end_byte_offset: rollout_end_byte_offset(path, end_ordinal_exclusive),
    }
}

fn rollout_end_byte_offset(path: &Path, end_ordinal_exclusive: u64) -> u64 {
    let bytes = fs::read(path).expect("read rollout");
    let end_byte_offset = bytes
        .split_inclusive(|byte| *byte == b'\n')
        .take_while(|line| {
            codex_rollout::parse_rollout_line_bytes(line)
                .expect("parse rollout fixture")
                .ordinal
                .expect("paginated rollout ordinal")
                < end_ordinal_exclusive
        })
        .map(<[u8]>::len)
        .sum::<usize>();
    u64::try_from(end_byte_offset).expect("rollout byte offset fits u64")
}

fn unchecked_history_position(thread_id: ThreadId, end_ordinal_exclusive: u64) -> HistoryPosition {
    HistoryPosition {
        thread_id,
        end_ordinal_exclusive,
        end_byte_offset: 0,
    }
}
