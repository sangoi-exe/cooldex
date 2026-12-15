use std::fs;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::ThreadId;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Settings;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HistoryPosition;
use codex_protocol::protocol::SessionMeta;
use codex_protocol::protocol::SessionMetaLine;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadSettingsAppliedEvent;
use codex_protocol::protocol::ThreadSettingsSnapshot;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutLine;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::*;
use crate::LoadThreadHistoryParams;
use crate::ThreadStore;
use crate::local::test_support::test_config;

#[tokio::test]
async fn loads_latest_snapshot_from_leaf_segment() {
    let home = TempDir::new().expect("temp dir");
    let root_id = ThreadId::new();
    let root_path = write_paginated_rollout(
        home.path(),
        root_id,
        None,
        vec![thread_settings_applied_item(
            root_id,
            settings_snapshot(home.path(), "root-model", Some(false)),
        )],
    );
    let child_id = ThreadId::new();
    write_paginated_rollout(
        home.path(),
        child_id,
        Some(history_position(
            root_path.as_path(),
            root_id,
            /*end_ordinal_exclusive*/ 2,
        )),
        vec![thread_settings_applied_item(
            child_id,
            settings_snapshot(home.path(), "child-model", Some(true)),
        )],
    );
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);

    let snapshot = store
        .load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
            thread_id: child_id,
            include_archived: false,
        })
        .await
        .expect("load latest settings snapshot")
        .expect("child snapshot");

    assert_eq!(snapshot.model, "child-model");
    assert_eq!(snapshot.shell_tool_enabled, Some(true));
}

#[tokio::test]
async fn loads_latest_owned_settings_without_reading_a_short_sealed_body() {
    let home = TempDir::new().expect("temp dir");
    let thread_id = ThreadId::new();
    let anchor = write_paginated_rollout(home.path(), thread_id, None, Vec::new());
    let parts = anchor.with_file_name("parts");
    fs::create_dir(&parts).expect("create parts");
    // The header survives, but the published sealed range extends beyond its physical EOF.
    let head = serde_json::json!({
        "number": 1,
        "byte_start": anchor.metadata().expect("anchor metadata").len() + 2,
        "line_start": 2,
        "ordinal_start": 2,
        "window_id": "next"
    });
    let settings = |ordinal, owner, model: &str| {
        rollout_line(
            ordinal,
            thread_settings_applied_item(owner, settings_snapshot(home.path(), model, None)),
        )
    };
    // Keep the newest owned event and its delimiter within one reverse scan chunk.
    let older = settings(2, thread_id, &"x".repeat(128 * 1024));
    let latest = settings(3, thread_id, "latest");
    let foreign = settings(4, ThreadId::new(), "foreign");
    fs::write(
        parts.join("1.jsonl"),
        format!("{older}\n{latest}\n{foreign}\n"),
    )
    .expect("write active part");
    fs::write(parts.join("head.json"), head.to_string()).expect("publish head");
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    let snapshot = store
        .load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
            thread_id,
            include_archived: false,
        })
        .await
        .expect("scan active suffix")
        .expect("owned snapshot");
    assert_eq!(snapshot.model, "latest");
}

#[tokio::test]
async fn returns_none_when_only_an_ancestor_owns_a_snapshot() {
    let home = TempDir::new().expect("temp dir");
    let root_id = ThreadId::new();
    let root_path = write_paginated_rollout(
        home.path(),
        root_id,
        None,
        vec![
            thread_settings_applied_item(
                root_id,
                settings_snapshot(home.path(), "before-cutoff", Some(false)),
            ),
            thread_settings_applied_item(
                root_id,
                settings_snapshot(home.path(), "after-cutoff", Some(true)),
            ),
        ],
    );
    let original = fs::read_to_string(root_path.as_path()).expect("read root rollout");
    let mut original_lines = original.lines();
    let session_meta = original_lines.next().expect("root session metadata");
    let before_cutoff = original_lines.next().expect("before-cutoff snapshot");
    let after_cutoff = original_lines.next().expect("after-cutoff snapshot");
    let rejected_before_cutoff = serde_json::json!({
        "timestamp": "2026-08-26T00:00:00Z",
        "type": "future_item",
        "payload": {},
    });
    let rejected_at_cutoff = serde_json::json!({
        "timestamp": "2026-08-26T00:00:00Z",
        "ordinal": 2,
        "type": "future_item",
        "payload": {},
    });
    fs::write(
        root_path.as_path(),
        format!(
            "{session_meta}\n{{\n{rejected_before_cutoff}\n{before_cutoff}\n{rejected_at_cutoff}\n{after_cutoff}\n"
        ),
    )
    .expect("insert rejected rollout records");
    let inherited_prefix = history_position(
        root_path.as_path(),
        root_id,
        /*end_ordinal_exclusive*/ 2,
    );
    compress_rollout(root_path.as_path());

    let child_id = ThreadId::new();
    write_paginated_rollout(home.path(), child_id, Some(inherited_prefix), Vec::new());
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);

    let snapshot = store
        .load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
            thread_id: child_id,
            include_archived: false,
        })
        .await
        .expect("load latest settings snapshot");

    assert_eq!(snapshot, None);
}

#[tokio::test]
async fn returns_none_after_complete_lineage_has_no_snapshot() {
    let home = TempDir::new().expect("temp dir");
    let root_id = ThreadId::new();
    let root_path = write_paginated_rollout(home.path(), root_id, None, Vec::new());
    let child_id = ThreadId::new();
    write_paginated_rollout(
        home.path(),
        child_id,
        Some(history_position(
            root_path.as_path(),
            root_id,
            /*end_ordinal_exclusive*/ 1,
        )),
        Vec::new(),
    );
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);

    let snapshot = store
        .load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
            thread_id: child_id,
            include_archived: false,
        })
        .await
        .expect("scan complete lineage");

    assert_eq!(snapshot, None);
}

#[tokio::test]
async fn returns_found_legacy_snapshot_when_shell_state_is_missing() {
    let home = TempDir::new().expect("temp dir");
    let thread_id = ThreadId::new();
    write_paginated_rollout(
        home.path(),
        thread_id,
        None,
        vec![thread_settings_applied_item(
            thread_id,
            settings_snapshot(home.path(), "legacy-model", None),
        )],
    );
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);

    let snapshot = store
        .load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
            thread_id,
            include_archived: false,
        })
        .await
        .expect("load legacy snapshot")
        .expect("found legacy snapshot");

    assert_eq!(snapshot.model, "legacy-model");
    assert_eq!(snapshot.shell_tool_enabled, None);
}

#[tokio::test]
async fn rejects_short_ancestor_or_recovers_from_an_archived_copy() {
    for compressed in [false, true] {
        let temp = TempDir::new().expect("temp dir");
        let home = temp.path().canonicalize().expect("canonical home");
        let root_id = ThreadId::new();
        let root_path = write_paginated_rollout(
            &home,
            root_id,
            None,
            vec![thread_settings_applied_item(
                root_id,
                settings_snapshot(&home, "root-model", None),
            )],
        );
        let cutoff = history_position(&root_path, root_id, /*end_ordinal_exclusive*/ 2);
        let original = fs::read(&root_path).expect("read intact root");
        let header = original
            .split_inclusive(|byte| *byte == b'\n')
            .next()
            .expect("root header");
        fs::write(&root_path, header).expect("shorten root after its header");
        let selected_path = if compressed {
            compress_rollout(&root_path);
            root_path.with_extension("jsonl.zst")
        } else {
            root_path.clone()
        };
        let child_id = ThreadId::new();
        write_paginated_rollout(
            &home,
            child_id,
            Some(cutoff),
            vec![thread_settings_applied_item(
                child_id,
                settings_snapshot(&home, "child-model", Some(true)),
            )],
        );
        let store = LocalThreadStore::new(test_config(&home), /*state_db*/ None);
        let load = || {
            store.load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
                thread_id: child_id,
                include_archived: false,
            })
        };

        let error = load().await.expect_err("short ancestor must fail");
        assert!(
            error.to_string().contains(&format!(
                "failed to read thread settings lineage segment {}",
                selected_path.display()
            )),
            "{error}"
        );

        let archive = archive_path(&home, &root_path);
        fs::write(archive, original).expect("write intact archived alternate");
        let snapshot = load()
            .await
            .expect("recover from archived alternate")
            .expect("leaf snapshot");
        assert_eq!(snapshot.model, "child-model");
        assert_eq!(snapshot.shell_tool_enabled, Some(true));
    }
}

#[tokio::test]
async fn retry_discards_snapshots_from_the_failed_parent_chain() {
    let temp = TempDir::new().expect("temp dir");
    let home = temp.path().canonicalize().expect("canonical home");
    let child_id = ThreadId::new();
    let first_root_id = ThreadId::new();
    let first_root = write_paginated_rollout(
        &home,
        first_root_id,
        None,
        vec![thread_settings_applied_item(
            child_id,
            settings_snapshot(&home, "first-model", None),
        )],
    );
    let second_root_id = ThreadId::new();
    let second_root = write_paginated_rollout(
        &home,
        second_root_id,
        None,
        vec![thread_settings_applied_item(
            second_root_id,
            settings_snapshot(&home, "first-model", None),
        )],
    );
    let first_base = history_position(&first_root, first_root_id, /*end_ordinal_exclusive*/ 2);
    let second_base = history_position(
        &second_root,
        second_root_id,
        /*end_ordinal_exclusive*/ 2,
    );
    assert_eq!(first_base.end_byte_offset, second_base.end_byte_offset);

    let middle_id = ThreadId::new();
    let middle = write_paginated_rollout(
        &home,
        middle_id,
        Some(first_base),
        vec![thread_settings_applied_item(
            middle_id,
            settings_snapshot(&home, "middle-model", None),
        )],
    );
    let cutoff = history_position(&middle, middle_id, /*end_ordinal_exclusive*/ 4);
    write_paginated_rollout(&home, child_id, Some(cutoff), Vec::new());
    let store = LocalThreadStore::new(test_config(&home), /*state_db*/ None);
    let load = || {
        store.load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
            thread_id: child_id,
            include_archived: false,
        })
    };
    let first_snapshot = load()
        .await
        .expect("read first parent chain")
        .expect("first parent snapshot");
    assert_eq!(first_snapshot.model, "first-model");

    let original = fs::read_to_string(&middle).expect("read middle rollout");
    let (header, remaining) = original.split_once('\n').expect("middle header");
    let mut alternate_header: serde_json::Value =
        serde_json::from_str(header).expect("parse middle header");
    alternate_header["payload"]["history_base"] =
        serde_json::to_value(second_base).expect("serialize alternate parent");
    let alternate = format!(
        "{}\n{remaining}",
        serde_json::to_string(&alternate_header).expect("serialize alternate header")
    );
    assert_eq!(original.len(), alternate.len());
    fs::write(archive_path(&home, &middle), alternate).expect("write alternate middle rollout");
    fs::write(&middle, format!("{header}\n")).expect("shorten active middle rollout");

    assert_eq!(
        load().await.expect("retry with the alternate parent chain"),
        None
    );
}

#[tokio::test]
async fn ordinal_stop_finishes_the_remaining_prefix_as_raw_bytes() {
    let temp = TempDir::new().expect("temp dir");
    let home = temp.path().canonicalize().expect("canonical home");
    let root_id = ThreadId::new();
    let child_id = ThreadId::new();
    let root = write_paginated_rollout(
        &home,
        root_id,
        None,
        vec![
            thread_settings_applied_item(child_id, settings_snapshot(&home, "before-cutoff", None)),
            thread_settings_applied_item(child_id, settings_snapshot(&home, "after-cutoff", None)),
        ],
    );
    let mut cutoff = history_position(&root, root_id, /*end_ordinal_exclusive*/ 2);
    let mut contents = fs::read(&root).expect("read root");
    contents.extend_from_slice(&[0xff, 0xfe, b'\n']);
    cutoff.end_byte_offset = u64::try_from(contents.len()).expect("fixture length");
    fs::write(&root, &contents).expect("write raw suffix");
    write_paginated_rollout(&home, child_id, Some(cutoff), Vec::new());
    let store = LocalThreadStore::new(test_config(&home), /*state_db*/ None);
    let load = || {
        store.load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
            thread_id: child_id,
            include_archived: false,
        })
    };

    let snapshot = load()
        .await
        .expect("finish raw suffix")
        .expect("snapshot before cutoff");
    assert_eq!(snapshot.model, "before-cutoff");

    contents.pop();
    fs::write(&root, contents).expect("shorten raw suffix");
    let error = load().await.expect_err("short raw suffix must fail");
    assert!(
        error.to_string().contains(&format!(
            "failed to finish thread settings lineage segment {}",
            root.display()
        )),
        "{error}"
    );
}

#[tokio::test]
async fn missing_ancestor_ordinal_is_not_retried_as_an_io_failure() {
    let temp = TempDir::new().expect("temp dir");
    let home = temp.path().canonicalize().expect("canonical home");
    let root_id = ThreadId::new();
    let child_id = ThreadId::new();
    let root = write_paginated_rollout(
        &home,
        root_id,
        None,
        vec![thread_settings_applied_item(
            child_id,
            settings_snapshot(&home, "alternate-model", None),
        )],
    );
    let cutoff = history_position(&root, root_id, /*end_ordinal_exclusive*/ 2);
    let original = fs::read_to_string(&root).expect("read root");
    fs::write(archive_path(&home, &root), &original).expect("write valid alternate");
    let (header, record) = original.split_once('\n').expect("root header");
    let mut record: serde_json::Value = serde_json::from_str(record).expect("parse record");
    record
        .as_object_mut()
        .expect("record object")
        .remove("ordinal");
    let mut missing_ordinal = format!(
        "{header}\n{}\n",
        serde_json::to_string(&record).expect("serialize record")
    );
    let cutoff_len = usize::try_from(cutoff.end_byte_offset).expect("fixture length");
    assert!(missing_ordinal.len() <= cutoff_len);
    missing_ordinal.push_str(&" ".repeat(cutoff_len - missing_ordinal.len()));
    fs::write(&root, missing_ordinal).expect("remove record ordinal");
    write_paginated_rollout(&home, child_id, Some(cutoff), Vec::new());
    let store = LocalThreadStore::new(test_config(&home), /*state_db*/ None);

    let error = store
        .load_latest_thread_settings_snapshot(LoadThreadHistoryParams {
            thread_id: child_id,
            include_archived: false,
        })
        .await
        .expect_err("decoded ancestor record requires an ordinal");
    assert!(
        matches!(&error, ThreadStoreError::InvalidRequest { message } if message.contains("is missing an ordinal") && message.contains(&root.display().to_string())),
        "{error}"
    );
}

fn archive_path(home: &Path, path: &Path) -> PathBuf {
    let archive = home.join("archived_sessions").join(
        path.strip_prefix(home.join("sessions"))
            .expect("managed rollout"),
    );
    fs::create_dir_all(archive.parent().expect("archive parent"))
        .expect("create archive directory");
    archive
}

fn write_paginated_rollout(
    home: &Path,
    thread_id: ThreadId,
    history_base: Option<HistoryPosition>,
    items: Vec<RolloutItem>,
) -> PathBuf {
    let directory = home.join(format!(
        "sessions/2026/08/26/{thread_id}/{thread_id}/{thread_id}"
    ));
    fs::create_dir_all(directory.as_path()).expect("create rollout directory");
    let path = directory.join(format!("rollout-2026-08-26T00-00-00-{thread_id}.jsonl"));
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
    lines.extend(items.into_iter().enumerate().map(|(index, item)| {
        rollout_line(
            initial_ordinal
                .checked_add(u64::try_from(index).expect("fixture ordinal"))
                .and_then(|ordinal| ordinal.checked_add(1))
                .expect("fixture ordinal"),
            item,
        )
    }));
    fs::write(path.as_path(), format!("{}\n", lines.join("\n"))).expect("write rollout");
    path
}

fn history_position(
    path: &Path,
    thread_id: ThreadId,
    end_ordinal_exclusive: u64,
) -> HistoryPosition {
    let expected_ordinal = end_ordinal_exclusive
        .checked_sub(1)
        .expect("fixture cutoff must include a source record");
    let contents = fs::read_to_string(path).expect("read rollout");
    let mut end_byte_offset = 0_u64;
    for raw_line in contents.split_inclusive('\n') {
        let line_len = u64::try_from(raw_line.len()).expect("fixture line length");
        let raw_line = raw_line.trim();
        if raw_line.is_empty() {
            end_byte_offset += line_len;
            continue;
        }
        end_byte_offset += line_len;
        let Ok(value) = serde_json::from_str(raw_line) else {
            continue;
        };
        let Ok(line) = codex_rollout::decode_rollout_line(value) else {
            continue;
        };
        if line.ordinal == Some(expected_ordinal) {
            return HistoryPosition {
                thread_id,
                end_ordinal_exclusive,
                end_byte_offset,
            };
        }
    }
    panic!("missing fixture rollout ordinal {expected_ordinal}");
}

fn rollout_line(ordinal: u64, item: RolloutItem) -> String {
    serde_json::to_string(&RolloutLine {
        timestamp: "2026-08-26T00:00:00Z".to_string(),
        ordinal: Some(ordinal),
        item,
    })
    .expect("serialize rollout line")
}

fn thread_settings_applied_item(
    thread_id: ThreadId,
    snapshot: ThreadSettingsSnapshot,
) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(
        ThreadSettingsAppliedEvent {
            thread_id: Some(thread_id),
            thread_settings: snapshot,
        },
    ))
}

fn settings_snapshot(
    cwd: &Path,
    model: &str,
    shell_tool_enabled: Option<bool>,
) -> ThreadSettingsSnapshot {
    ThreadSettingsSnapshot {
        model: model.to_string(),
        model_provider_id: "test-provider".to_string(),
        service_tier: None,
        approval_policy: AskForApproval::Never,
        approvals_reviewer: ApprovalsReviewer::User,
        permission_profile: PermissionProfile::read_only(),
        active_permission_profile: None,
        cwd: serde_json::from_value(serde_json::json!(cwd)).expect("absolute cwd"),
        runtime_workspace_roots: None,
        reasoning_effort: None,
        reasoning_summary: None,
        personality: None,
        collaboration_mode: CollaborationMode {
            mode: ModeKind::Default,
            settings: Settings {
                model: model.to_string(),
                reasoning_effort: None,
                developer_instructions: None,
            },
        },
        developer_instructions: Some(None),
        disabled_plugin_ids: Vec::new(),
        shell_tool_enabled,
        agent_role_daybreak: None,
        agent_role_feature_opt_outs: Some(Vec::new()),
        agent_role_skill_restrictions: Some(Default::default()),
        model_context_window: Some(None),
        model_auto_compact_token_limit: Some(None),
        model_auto_compact_token_limit_scope: Some(Default::default()),
    }
}

fn compress_rollout(path: &Path) {
    let contents = fs::read(path).expect("read rollout");
    let compressed =
        zstd::stream::encode_all(contents.as_slice(), /*level*/ 3).expect("compress rollout");
    fs::write(path.with_extension("jsonl.zst"), compressed).expect("write compressed rollout");
    fs::remove_file(path).expect("remove plain rollout");
}
