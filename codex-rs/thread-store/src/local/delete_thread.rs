//! Local hard-delete support for persisted threads.
//!
//! Existing rollout files are deleted before this operation reports success. A rollout file that
//! vanishes after discovery counts as already deleted. Main state DB rows are deleted after every
//! associated rollout is removed, under the same lifecycle lock, so queued artifact mutations cannot
//! use deleted thread metadata. Host-owned data is cleaned after reference and writer checks,
//! before removing rollouts, so cleanup failures remain retryable even without a state DB.

use std::collections::HashMap;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::ThreadId;
use codex_rollout::ARCHIVED_SESSIONS_SUBDIR;
use codex_rollout::RolloutReferenceIndex;
use codex_rollout::SESSIONS_SUBDIR;
use codex_rollout::remove_thread_name_entries;

use super::LocalThreadStore;
use super::helpers::ManagedSource;
use super::helpers::managed_source;
use crate::DeleteThreadParams;
use crate::DeleteThreadsParams;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

struct ThreadRollouts {
    thread_id: codex_protocol::ThreadId,
    rollout_ids: HashSet<codex_protocol::ThreadId>,
    paths: Vec<PathBuf>,
    unpublished_work: Option<PathBuf>,
}

impl LocalThreadStore {
    /// Reject deletion while any candidate has attached threads. Call before stopping live work;
    /// deletion repeats this check under existing writer ownership to cover concurrent creation.
    pub async fn ensure_no_attached_threads(
        &self,
        thread_ids: &[ThreadId],
    ) -> ThreadStoreResult<()> {
        let reference_index = scan_reference_index(self).await?;
        check_attached_children(&reference_index, thread_ids)
    }
}

fn check_attached_children(
    reference_index: &RolloutReferenceIndex,
    thread_ids: &[ThreadId],
) -> ThreadStoreResult<()> {
    let Some(child) = reference_index.attached_child(thread_ids) else {
        return Ok(());
    };
    Err(ThreadStoreError::InvalidRequest {
        message: format!(
            "cannot delete thread while attached thread {child} exists; delete the attached thread first"
        ),
    })
}

impl ThreadRollouts {
    // Merge-safety anchor: discover every proven source before checking references, including
    // projection-owned replacements whose files vanished. A requested ID alone proves no ownership.
    async fn discover(
        store: &LocalThreadStore,
        reference_index: &RolloutReferenceIndex,
        thread_id: ThreadId,
    ) -> ThreadStoreResult<Self> {
        let mut rollout_ids: HashSet<_> =
            super::thread_history::owned_rollout_ids(store, thread_id)
                .await?
                .into_iter()
                .collect();
        let home = &store.config.codex_home;
        let mut paths = Vec::new();
        let candidates = reference_index
            .deletion_candidates(thread_id, &rollout_ids)
            .map_err(|err| ThreadStoreError::InvalidRequest {
                message: err.to_string(),
            })?;
        for (id, path) in candidates {
            if let Some(anchor) = codex_rollout::existing_rollout_path(path).await
                && let ManagedSource::Family(branch) =
                    managed_source(home, collection(home, &anchor), thread_id, &anchor)?
            {
                validate_family_targets(&branch, &anchor).map_err(|err| {
                    ThreadStoreError::InvalidRequest {
                        message: format!(
                            "unsafe rollout deletion target {}: {err}",
                            anchor.display()
                        ),
                    }
                })?;
            }
            rollout_ids.insert(id);
            paths.push(path.to_path_buf());
        }
        let unpublished_work = super::layout_import::unpublished_work(home, thread_id)?;
        if unpublished_work.is_some() && rollout_ids.is_empty() {
            return Err(ThreadStoreError::InvalidRequest {
                message: format!(
                    "cannot establish ownership of unpublished history for {thread_id}"
                ),
            });
        }
        Ok(Self {
            thread_id,
            rollout_ids,
            paths,
            unpublished_work,
        })
    }
}

fn collection(home: &Path, anchor: &Path) -> &'static str {
    if anchor.starts_with(home.join(ARCHIVED_SESSIONS_SUBDIR)) {
        ARCHIVED_SESSIONS_SUBDIR
    } else {
        SESSIONS_SUBDIR
    }
}

pub(super) async fn delete_thread(
    store: &LocalThreadStore,
    params: DeleteThreadParams,
) -> ThreadStoreResult<()> {
    let thread_id = params.thread_id;
    let _lifecycle_guard = store.live_writer_locks.lock_lifecycle(thread_id).await;
    let _live_writer_guard = store.live_writer_locks.lock(thread_id).await;
    let mut writer_guards = store.acquire_writer_locks(&[thread_id]).await?;
    let reference_index = scan_reference_index(store).await?;
    check_attached_children(&reference_index, &[thread_id])?;
    let thread_rollouts = ThreadRollouts::discover(store, &reference_index, thread_id).await?;
    ensure_no_external_references(&reference_index, std::slice::from_ref(&thread_rollouts))?;
    if let Some(cleanup) = &store.thread_data_cleanup {
        cleanup(vec![thread_id]).await?;
    }
    let found_rollout =
        match delete_thread_after_reference_check(store, thread_rollouts, &mut writer_guards).await
        {
            Ok(()) => true,
            Err(ThreadStoreError::ThreadNotFound { .. }) => false,
            Err(err) => return Err(err),
        };
    let deleted_state_rows = delete_state_rows(store, &[thread_id]).await?;
    if found_rollout || deleted_state_rows > 0 {
        Ok(())
    } else {
        Err(ThreadStoreError::ThreadNotFound { thread_id })
    }
}

pub(super) async fn delete_threads(
    store: &LocalThreadStore,
    params: DeleteThreadsParams,
) -> ThreadStoreResult<()> {
    let thread_ids = params.thread_ids;
    if thread_ids.is_empty() {
        return Ok(());
    }

    let mut lock_thread_ids = thread_ids.clone();
    lock_thread_ids.sort_unstable_by_key(ToString::to_string);
    lock_thread_ids.dedup();
    let mut _lifecycle_guards = Vec::with_capacity(lock_thread_ids.len());
    for thread_id in &lock_thread_ids {
        _lifecycle_guards.push(store.live_writer_locks.lock_lifecycle(*thread_id).await);
    }
    let mut _live_writer_guards = Vec::with_capacity(lock_thread_ids.len());
    for &thread_id in &lock_thread_ids {
        _live_writer_guards.push(store.live_writer_locks.lock(thread_id).await);
    }

    let mut writer_guards = store.acquire_writer_locks(&lock_thread_ids).await?;
    let reference_index = scan_reference_index(store).await?;
    check_attached_children(&reference_index, &lock_thread_ids)?;
    let mut thread_rollouts = Vec::with_capacity(thread_ids.len());
    for &thread_id in &thread_ids {
        thread_rollouts.push(ThreadRollouts::discover(store, &reference_index, thread_id).await?);
    }
    ensure_no_external_references(&reference_index, thread_rollouts.as_slice())?;
    if let Some(cleanup) = &store.thread_data_cleanup {
        cleanup(thread_ids.clone()).await?;
    }
    for thread_rollouts in thread_rollouts {
        match delete_thread_after_reference_check(store, thread_rollouts, &mut writer_guards).await
        {
            Ok(()) | Err(ThreadStoreError::ThreadNotFound { .. }) => {}
            Err(err) => return Err(err),
        }
    }
    // Retain the complete retry graph until every rollout has been removed.
    delete_state_rows(store, &thread_ids).await?;
    Ok(())
}

pub(super) async fn delete_state_rows(
    store: &LocalThreadStore,
    thread_ids: &[codex_protocol::ThreadId],
) -> ThreadStoreResult<u64> {
    let Some(state_db) = store.state_db.as_ref() else {
        return Ok(0);
    };
    state_db
        .delete_threads_strict(thread_ids)
        .await
        .map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to delete thread state: {err}"),
        })
}

fn ensure_no_external_references(
    reference_index: &RolloutReferenceIndex,
    thread_rollouts: &[ThreadRollouts],
) -> ThreadStoreResult<()> {
    let deletion_rollout_ids = thread_rollouts
        .iter()
        .flat_map(|thread_rollouts| thread_rollouts.rollout_ids.iter().copied())
        .collect::<HashSet<_>>();
    let mut internal_reference_counts = HashMap::new();
    for source_rollout_id in &deletion_rollout_ids {
        if let Some(history_base) = reference_index.history_base(*source_rollout_id)
            && history_base.thread_id != *source_rollout_id
            && deletion_rollout_ids.contains(&history_base.thread_id)
        {
            *internal_reference_counts
                .entry(history_base.thread_id)
                .or_default() += 1;
        }
    }
    for thread_rollouts in thread_rollouts {
        if thread_rollouts.rollout_ids.iter().any(|rollout_id| {
            let internal_reference_count = internal_reference_counts
                .get(rollout_id)
                .copied()
                .unwrap_or_default();
            reference_index.reference_count(*rollout_id) > internal_reference_count
        }) {
            return Err(referenced_thread_error(thread_rollouts.thread_id));
        }
    }
    Ok(())
}

async fn scan_reference_index(
    store: &LocalThreadStore,
) -> ThreadStoreResult<RolloutReferenceIndex> {
    RolloutReferenceIndex::scan(store.config.codex_home.as_path())
        .await
        .map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to scan fork history references: {err}"),
        })
}

fn referenced_thread_error(thread_id: codex_protocol::ThreadId) -> ThreadStoreError {
    ThreadStoreError::InvalidRequest {
        message: format!("cannot delete thread {thread_id}: forked history still references it"),
    }
}

async fn delete_thread_after_reference_check(
    store: &LocalThreadStore,
    thread_rollouts: ThreadRollouts,
    writer_guards: &mut Vec<super::WriterLockGuard>,
) -> ThreadStoreResult<()> {
    let thread_id = thread_rollouts.thread_id;
    let found_rollout = !thread_rollouts.rollout_ids.is_empty();
    if let Some(work) = thread_rollouts.unpublished_work {
        super::layout_import::discard_unpublished(&work)?;
    }

    // Stop queued file work before removing files, retaining ownership until cleanup finishes.
    let live_entry = store.live_recorders.lock().await.remove(&thread_id);
    if let Some(entry) = live_entry {
        writer_guards.push(entry.writer_lock);
        entry
            .recorder
            .discard()
            .await
            .map_err(|err| ThreadStoreError::Internal {
                message: format!("failed to stop thread writer before deletion: {err}"),
            })?;
    }
    for rollout_path in thread_rollouts.paths {
        delete_rollout_file(store, thread_id, rollout_path.as_path())?;
    }
    // Merge-safety anchor: until physical removal succeeds, a damaged predecessor
    // beside a readable edit may need its projection to prove ownership on retry.
    for rollout_id in thread_rollouts.rollout_ids {
        super::thread_history::delete_thread(store, rollout_id).await?;
    }
    remove_thread_name_entries(store.config.codex_home.as_path(), thread_id)
        .await
        .map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to delete thread name index entries for {thread_id}: {err}"),
        })?;

    if !found_rollout {
        return Err(ThreadStoreError::ThreadNotFound { thread_id });
    }

    Ok(())
}

// Merge-safety anchor: delete physical parts only beneath a validated owned branch. Remove the
// birth files last so a failed part cleanup remains discoverable on retry.
pub(super) fn delete_rollout_file(
    store: &LocalThreadStore,
    thread_id: ThreadId,
    rollout_path: &Path,
) -> ThreadStoreResult<bool> {
    let home = &store.config.codex_home;
    let plain = codex_rollout::plain_rollout_path(rollout_path);
    let compressed = plain.with_extension("jsonl.zst");
    let io_error = |err: std::io::Error| ThreadStoreError::Internal {
        message: format!("failed to delete rollout {}: {err}", rollout_path.display()),
    };
    let anchor = if plain.try_exists().map_err(io_error)? {
        &plain
    } else if compressed.try_exists().map_err(io_error)? {
        &compressed
    } else {
        return Ok(false);
    };
    match managed_source(home, collection(home, anchor), thread_id, anchor)? {
        ManagedSource::Monolith(files) => {
            for file in files {
                remove_if_present(&file).map_err(io_error)?;
            }
        }
        ManagedSource::Family(branch) => {
            delete_parts(&branch.join("parts")).map_err(io_error)?;
            for path in [compressed, plain] {
                remove_if_present(&path).map_err(io_error)?;
            }
            remove_empty_dir(&branch).map_err(io_error)?;
        }
    }
    Ok(true)
}

fn validate_family_targets(branch: &Path, anchor: &Path) -> std::io::Result<()> {
    let plain = codex_rollout::plain_rollout_path(anchor);
    for path in [plain.with_extension("jsonl.zst"), plain] {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            _ => return Err(std::io::Error::other("invalid rollout birth file")),
        }
    }
    visit_parts(&branch.join("parts"), |_| Ok(()))
}

fn delete_parts(parts: &Path) -> std::io::Result<()> {
    visit_parts(parts, remove_if_present)?;
    remove_empty_dir(parts)
}

fn visit_parts(
    parts: &Path,
    mut visit: impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    match parts.symlink_metadata() {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
        Ok(meta) if !meta.is_dir() => {
            return Err(std::io::Error::other("invalid rollout parts directory"));
        }
        Ok(_) => {}
    }
    for entry in parts.read_dir()? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let numbered_part = [".jsonl", ".jsonl.zst", ".start.json"]
            .into_iter()
            .any(|suffix| {
                name.strip_suffix(suffix).is_some_and(|number| {
                    number
                        .parse::<u64>()
                        .is_ok_and(|n| n > 0 && n.to_string() == number)
                })
            });
        if matches!(name, "head.json" | "0.start.json") || numbered_part {
            if !entry.file_type()?.is_file() {
                return Err(std::io::Error::other("invalid rollout part file"));
            }
            visit(&entry.path())?;
        }
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn remove_empty_dir(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir(path) {
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use codex_protocol::ThreadId;
    use codex_protocol::protocol::HistoryPosition;
    use codex_protocol::protocol::ThreadMemoryMode;
    use codex_utils_absolute_path::test_support::PathExt;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use uuid::Uuid;

    use super::*;
    use crate::ResumeThreadParams;
    use crate::ThreadPersistenceMetadata;
    use crate::ThreadStore;
    use crate::local::LocalThreadStore;
    use crate::local::test_support::test_config;
    use crate::local::test_support::write_archived_session_file;
    use crate::local::test_support::write_session_file;
    use crate::local::test_support::write_session_file_with;
    use crate::local::thread_history::projection_state;
    use crate::local::thread_history_materialization::materialize_to_sqlite;

    #[test]
    fn delete_parts_owns_zero_start_but_not_zero_data_or_noncanonical_names() -> std::io::Result<()>
    {
        let home = TempDir::new()?;
        let parts = home.path().join("parts");
        std::fs::create_dir(&parts)?;
        for name in ["0.start.json", "0.jsonl", "0.jsonl.zst", "00.start.json"] {
            std::fs::write(parts.join(name), b"fixture")?;
        }
        delete_parts(&parts)?;
        assert!(!parts.join("0.start.json").exists());
        for name in ["0.jsonl", "0.jsonl.zst", "00.start.json"] {
            assert_eq!(std::fs::read(parts.join(name))?, b"fixture");
        }
        Ok(())
    }

    #[tokio::test]
    async fn delete_thread_removes_active_and_archived_rollouts() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let active_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", Uuid::from_u128(301))
                .expect("session file");
        let compressed_path = active_path.with_extension("jsonl.zst");
        std::fs::write(&compressed_path, b"compressed sibling").expect("compressed sibling");
        let parts = active_path.with_file_name("parts");
        std::fs::create_dir(&parts).expect("parts");
        std::fs::write(parts.join("0.start.json"), b"{}").expect("birth message positions");
        let birth_size = active_path.metadata().expect("birth metadata").len();
        for (number, name) in [(1_u64, "1.start.json"), (2, "head.json")] {
            let start = serde_json::json!({
                "number": number,
                "byte_start": birth_size + 3 * (number - 1),
                "line_start": number + 1,
                "window_id": format!("window-{number}"),
            });
            std::fs::write(parts.join(name), start.to_string()).expect("part metadata");
        }
        let sealed = zstd::encode_all(&b"{}\n"[..], 1).expect("compress part");
        std::fs::write(parts.join("1.jsonl.zst"), sealed).expect("sealed part");
        std::fs::write(parts.join("2.jsonl"), b"{}\n").expect("active part");
        let unrelated = active_path.with_file_name("notes.txt");
        std::fs::write(&unrelated, b"notes").expect("unrelated file");
        let cases = [
            (Uuid::from_u128(301), active_path),
            (
                Uuid::from_u128(302),
                write_archived_session_file(
                    home.path(),
                    "2025-01-03T12-00-00",
                    Uuid::from_u128(302),
                )
                .expect("archived session file"),
            ),
        ];

        for (uuid, path) in cases {
            let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
            store
                .delete_thread(DeleteThreadParams { thread_id })
                .await
                .expect("delete thread");

            assert!(!path.exists());
        }
        assert!(!compressed_path.exists());
        assert!(!parts.exists());
        assert_eq!(std::fs::read(unrelated).expect("retained notes"), b"notes");
    }

    #[tokio::test]
    async fn delete_thread_rejects_referenced_paginated_history() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let source_uuid = Uuid::from_u128(303);
        let source_thread_id =
            ThreadId::from_string(&source_uuid.to_string()).expect("valid source thread id");
        let source_path = write_session_file(home.path(), "2025-01-03T12-00-00", source_uuid)
            .expect("source session file");
        let child = Uuid::from_u128(304);
        let child_path = write_session_file_with(
            home.path(),
            home.path().join(format!(
                "archived_sessions/2025/01/03/{child}/{child}/{child}"
            )),
            "2025-01-03T12-00-01",
            child,
            "Archived user message",
            Some("test-provider"),
        )
        .expect("child session file");
        set_history_base(
            child_path.as_path(),
            HistoryPosition {
                thread_id: source_thread_id,
                end_ordinal_exclusive: 3,
                end_byte_offset: std::fs::metadata(source_path.as_path())
                    .expect("source rollout metadata")
                    .len(),
            },
        );

        let err = store
            .delete_thread(DeleteThreadParams {
                thread_id: source_thread_id,
            })
            .await
            .expect_err("referenced source should not be deleted");

        assert_eq!(
            err.to_string(),
            format!(
                "invalid thread-store request: cannot delete thread {source_thread_id}: forked history still references it"
            )
        );
        assert!(source_path.exists());
    }

    #[tokio::test]
    async fn delete_thread_rejects_reference_to_reverted_rollout() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let state_db = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state database");
        let store = LocalThreadStore::new(config, Some(state_db));
        let thread_uuid = Uuid::from_u128(320);
        let thread_id = ThreadId::from_string(&thread_uuid.to_string()).expect("thread id");
        let source_path = write_session_file(home.path(), "2025-01-03T12-00-00", thread_uuid)
            .expect("source session file");
        let replacement_uuid = Uuid::from_u128(321);
        let replacement_rollout_id =
            ThreadId::from_string(&replacement_uuid.to_string()).expect("replacement rollout id");
        let replacement_branch = source_path
            .ancestors()
            .nth(2)
            .expect("thread")
            .join(replacement_uuid.to_string());
        std::fs::create_dir(&replacement_branch).expect("replacement branch");
        let replacement_path = replacement_branch.join(format!(
            "rollout-2025-01-03T12-00-01-{thread_id}_{replacement_uuid}.jsonl"
        ));
        std::fs::copy(&source_path, &replacement_path).expect("replacement metadata");
        set_history_base(
            replacement_path.as_path(),
            HistoryPosition {
                thread_id,
                end_ordinal_exclusive: 3,
                end_byte_offset: std::fs::metadata(source_path.as_path())
                    .expect("source rollout metadata")
                    .len(),
            },
        );
        let child_path =
            write_session_file(home.path(), "2025-01-03T12-00-02", Uuid::from_u128(322))
                .expect("child session file");
        set_history_base(
            child_path.as_path(),
            HistoryPosition {
                thread_id: replacement_rollout_id,
                end_ordinal_exclusive: 4,
                end_byte_offset: std::fs::metadata(replacement_path.as_path())
                    .expect("replacement rollout metadata")
                    .len(),
            },
        );

        let err = store
            .delete_thread(DeleteThreadParams { thread_id })
            .await
            .expect_err("referenced replacement should not be deleted");

        assert_eq!(
            err.to_string(),
            format!(
                "invalid thread-store request: cannot delete thread {thread_id}: forked history still references it"
            )
        );
        assert!(source_path.exists());
        assert!(replacement_path.exists());

        // Deletion must still protect a referenced projection after both birth files vanish.
        materialize_to_sqlite(&store, replacement_rollout_id, &replacement_path)
            .await
            .expect("project the replacement");
        std::fs::remove_file(&replacement_path).expect("remove replacement outside store");
        std::fs::remove_file(&source_path).expect("remove original outside store");
        let wrong_owner = store
            .delete_thread(DeleteThreadParams {
                thread_id: replacement_rollout_id,
            })
            .await
            .expect_err("a source UUID is not its logical owner");
        assert!(matches!(
            wrong_owner,
            ThreadStoreError::ThreadNotFound { .. }
        ));
        let blocked = store
            .delete_thread(DeleteThreadParams { thread_id })
            .await
            .expect_err("missing source is still referenced");
        assert_eq!(blocked.to_string(), err.to_string());
        let blocked = store
            .delete_threads(DeleteThreadsParams {
                thread_ids: vec![thread_id],
            })
            .await
            .expect_err("batch also checks projected replacement ownership");
        assert_eq!(blocked.to_string(), err.to_string());
        assert!(
            projection_state(&store, replacement_rollout_id)
                .await
                .expect("projection")
                .is_some()
        );
        store
            .delete_thread(DeleteThreadParams {
                thread_id: ThreadId::from_u128(322),
            })
            .await
            .expect("remove referencing child");
        store
            .delete_thread(DeleteThreadParams { thread_id })
            .await
            .expect("remove owned projection");
        assert!(
            projection_state(&store, replacement_rollout_id)
                .await
                .expect("projection")
                .is_none()
        );
    }

    #[tokio::test]
    async fn delete_thread_ignores_unreadable_reference_metadata() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let source_uuid = Uuid::from_u128(305);
        let source_thread_id =
            ThreadId::from_string(&source_uuid.to_string()).expect("valid source thread id");
        let source_path = write_session_file(home.path(), "2025-01-03T12-00-00", source_uuid)
            .expect("source session file");
        let unreadable_path =
            write_session_file(home.path(), "2025-01-03T12-00-01", Uuid::from_u128(306))
                .expect("unrelated session file");
        std::fs::write(&unreadable_path, "{not json}\n").expect("unreadable rollout metadata");

        store
            .delete_thread(DeleteThreadParams {
                thread_id: source_thread_id,
            })
            .await
            .expect("unreadable metadata should not block delete");

        assert!(!source_path.exists());
        assert!(unreadable_path.exists());
    }

    #[tokio::test]
    async fn delete_threads_allows_internal_history_references() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let source_uuid = Uuid::from_u128(307);
        let source_thread_id =
            ThreadId::from_string(&source_uuid.to_string()).expect("valid source thread id");
        let source_path = write_session_file(home.path(), "2025-01-03T12-00-00", source_uuid)
            .expect("source session file");
        let child_uuid = Uuid::from_u128(308);
        let child_thread_id =
            ThreadId::from_string(&child_uuid.to_string()).expect("valid child thread id");
        let child_path = write_session_file(home.path(), "2025-01-03T12-00-01", child_uuid)
            .expect("child session file");
        set_history_base(
            child_path.as_path(),
            HistoryPosition {
                thread_id: source_thread_id,
                end_ordinal_exclusive: 3,
                end_byte_offset: std::fs::metadata(source_path.as_path())
                    .expect("source rollout metadata")
                    .len(),
            },
        );

        store
            .delete_threads(DeleteThreadsParams {
                thread_ids: vec![child_thread_id, source_thread_id],
            })
            .await
            .expect("internal references should not block batch delete");

        assert!(!source_path.exists());
        assert!(!child_path.exists());
    }

    #[tokio::test]
    async fn delete_threads_rejects_owned_descendants_before_deleting_anything() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let owner = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let parent_uuid = Uuid::from_u128(312);
        let child_uuid = Uuid::from_u128(313);
        let parent_thread_id =
            ThreadId::from_string(&parent_uuid.to_string()).expect("valid parent thread id");
        let parent_path = write_session_file(home.path(), "2025-01-03T12-00-00", parent_uuid)
            .expect("parent session file");
        let child_thread_id =
            ThreadId::from_string(&child_uuid.to_string()).expect("valid child thread id");
        let child_path = write_session_file(home.path(), "2025-01-03T12-00-01", child_uuid)
            .expect("child session file");
        let _owner_guard = owner
            .acquire_writer_lock(child_thread_id)
            .expect("acquire child writer lock");

        let error = store
            .delete_threads(DeleteThreadsParams {
                thread_ids: vec![parent_thread_id, child_thread_id],
            })
            .await
            .expect_err("owned descendant should block deletion");

        assert!(matches!(error, ThreadStoreError::Conflict { .. }));
        assert!(parent_path.exists());
        assert!(child_path.exists());
    }

    #[tokio::test]
    async fn delete_threads_rejects_owned_thread_before_rollout_materializes() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let owner = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let thread_id = ThreadId::default();
        let _owner_guard = owner
            .acquire_writer_lock(thread_id)
            .expect("acquire writer lock before rollout exists");

        let error = store
            .delete_threads(DeleteThreadsParams {
                thread_ids: vec![thread_id],
            })
            .await
            .expect_err("owned thread should block deletion before rollout exists");

        assert!(matches!(error, ThreadStoreError::Conflict { .. }));
    }

    #[tokio::test]
    async fn delete_thread_reconciles_damaged_predecessor_with_readable_edit() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let state_db = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state database");
        let store = LocalThreadStore::new(config, Some(state_db));
        let thread_id = ThreadId::from_u128(313);
        let edit_id = ThreadId::from_u128(314);
        let original = write_session_file(home.path(), "2025-01-03T12-00-00", Uuid::from_u128(313))
            .expect("original");
        let edit_dir = original
            .ancestors()
            .nth(2)
            .expect("owner")
            .join(edit_id.to_string());
        std::fs::create_dir(&edit_dir).expect("edit directory");
        let edit = edit_dir.join(format!(
            "rollout-2025-01-03T12-00-01-{thread_id}_{edit_id}.jsonl"
        ));
        std::fs::copy(&original, &edit).expect("edit");
        std::fs::write(&original, "{bad metadata}\n").expect("damage original");

        let err = store
            .delete_thread(DeleteThreadParams { thread_id })
            .await
            .expect_err("the edit alone cannot prove ownership of a damaged sibling");
        assert!(matches!(err, ThreadStoreError::InvalidRequest { .. }));
        assert!(original.is_file());
        assert!(edit.is_file());

        std::fs::copy(&edit, &original).expect("restore original");
        materialize_to_sqlite(&store, thread_id, &original)
            .await
            .expect("project original");
        std::fs::write(&original, "{bad metadata}\n").expect("damage original again");

        // Obstruct the first unlink after discovery, independent of branch enumeration order.
        let blockers = [
            original.with_extension("jsonl.zst"),
            edit.with_extension("jsonl.zst"),
        ];
        let obstructions = blockers.clone();
        let interrupted = store.clone().with_thread_data_cleanup(move |_| {
            for path in &obstructions {
                std::fs::create_dir(path).expect("block unlink");
            }
            Box::pin(async { Ok(()) })
        });
        let err = interrupted
            .delete_thread(DeleteThreadParams { thread_id })
            .await
            .expect_err("cannot unlink a directory as a compressed file");
        assert!(err.to_string().contains("failed to delete rollout"));
        assert!(original.is_file() && edit.is_file());
        assert!(
            projection_state(&store, thread_id)
                .await
                .expect("projection")
                .is_some()
        );
        for path in blockers {
            std::fs::remove_dir(path).expect("unblock retry");
        }
        store
            .delete_threads(DeleteThreadsParams {
                thread_ids: vec![thread_id],
            })
            .await
            .expect("projection independently confirms ownership");
        assert!(!original.exists());
        assert!(!edit.exists());
        assert!(
            projection_state(&store, thread_id)
                .await
                .expect("projection")
                .is_none()
        );
    }

    #[tokio::test]
    async fn delete_threads_removes_rollout_with_unreadable_metadata() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(311);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        std::fs::write(&rollout_path, "{not json}\n").expect("damage rollout metadata");

        store
            .delete_threads(DeleteThreadsParams {
                thread_ids: vec![thread_id],
            })
            .await
            .expect("delete rollout with unreadable metadata");

        assert!(!rollout_path.exists());
    }

    #[tokio::test]
    async fn delete_rollout_file_treats_vanished_path_as_already_deleted() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(305);
        let path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        std::fs::remove_file(&path).expect("remove session file");

        assert!(
            !delete_rollout_file(&store, ThreadId::from_u128(uuid.as_u128()), path.as_path())
                .expect("delete rollout")
        );
    }

    #[tokio::test]
    async fn delete_thread_without_state_db_preserves_materialized_thread_history() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let store = LocalThreadStore::new(config.clone(), /*state_db*/ None);
        let uuid = Uuid::from_u128(312);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let pool = codex_state::open_thread_history_db(&config.sqlite)
            .await
            .expect("open existing thread history database");
        let thread_id_string = thread_id.to_string();
        sqlx::query(
            "INSERT INTO thread_turns (thread_id, turn_id, rollout_ordinal, status) VALUES (?, 'turn-1', 1, 'completed')",
        )
        .bind(thread_id_string.as_str())
        .execute(&pool)
        .await
        .expect("insert turn");
        sqlx::query(
            "INSERT INTO thread_items (thread_id, turn_id, item_id, rollout_ordinal, created_at_ms, item_json) VALUES (?, 'turn-1', 'item-1', 2, 1, '{}')",
        )
        .bind(thread_id_string.as_str())
        .execute(&pool)
        .await
        .expect("insert item");
        sqlx::query(
            "INSERT INTO thread_realtime_items (thread_id, item_id, rollout_ordinal, created_at_ms, item_type, item_json) VALUES (?, 'realtime-1', 3, 1, 'realtime_session_started', '{}')",
        )
        .bind(thread_id_string.as_str())
        .execute(&pool)
        .await
        .expect("insert realtime item");
        sqlx::query(
            "INSERT INTO thread_history_projection_state (thread_id, next_rollout_byte_offset, next_rollout_ordinal) VALUES (?, 3, 3)",
        )
        .bind(thread_id_string.as_str())
        .execute(&pool)
        .await
        .expect("insert projection state");

        let error = store
            .delete_thread(DeleteThreadParams { thread_id })
            .await
            .expect_err("projected history without a state database should prevent deletion");

        assert!(matches!(
            error,
            ThreadStoreError::Unsupported {
                operation: "paginated_history"
            }
        ));
        assert!(rollout_path.exists());
        let counts = sqlx::query_as::<_, (i64, i64, i64, i64)>(
            r#"
SELECT
    (SELECT COUNT(*) FROM thread_turns WHERE thread_id = ?),
    (SELECT COUNT(*) FROM thread_items WHERE thread_id = ?),
    (SELECT COUNT(*) FROM thread_realtime_items WHERE thread_id = ?),
    (SELECT COUNT(*) FROM thread_history_projection_state WHERE thread_id = ?)
            "#,
        )
        .bind(thread_id_string.as_str())
        .bind(thread_id_string.as_str())
        .bind(thread_id_string.as_str())
        .bind(thread_id_string.as_str())
        .fetch_one(&pool)
        .await
        .expect("read preserved history rows");
        assert_eq!(counts, (1, 1, 1, 1));
    }

    #[tokio::test]
    async fn delete_thread_removes_materialized_thread_history() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let state_db = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("initialize state database for materialized history");
        let store = LocalThreadStore::new(config, Some(state_db));
        let uuid = Uuid::from_u128(306);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let pool = codex_state::open_thread_history_db(
            &codex_state::SqliteConfig::new_for_testing(home.path().abs()),
        )
        .await
        .expect("open thread history db");
        let thread_id_string = thread_id.to_string();
        sqlx::query(
            "INSERT INTO thread_turns (thread_id, turn_id, rollout_ordinal, status) VALUES (?, 'turn-1', 1, 'completed')",
        )
        .bind(thread_id_string.as_str())
        .execute(&pool)
        .await
        .expect("insert turn");
        sqlx::query(
            "INSERT INTO thread_items (thread_id, turn_id, item_id, rollout_ordinal, created_at_ms, item_json) VALUES (?, 'turn-1', 'item-1', 2, 1, '{}')",
        )
        .bind(thread_id_string.as_str())
        .execute(&pool)
        .await
        .expect("insert item");
        sqlx::query(
            "INSERT INTO thread_realtime_items (thread_id, item_id, rollout_ordinal, created_at_ms, item_type, item_json) VALUES (?, 'realtime-1', 3, 1, 'realtime_session_started', '{}')",
        )
        .bind(thread_id_string.as_str())
        .execute(&pool)
        .await
        .expect("insert realtime item");
        sqlx::query(
            "INSERT INTO thread_history_projection_state (thread_id, next_rollout_byte_offset, next_rollout_ordinal) VALUES (?, 3, 3)",
        )
        .bind(thread_id_string.as_str())
        .execute(&pool)
        .await
        .expect("insert projection state");

        store
            .resume_thread(ResumeThreadParams {
                history_revision: None,
                thread_id,
                rollout_path: Some(rollout_path),
                history: None,
                include_archived: false,
                metadata: ThreadPersistenceMetadata {
                    cwd: Some(home.path().to_path_buf()),
                    model_provider: "test-provider".to_string(),
                    memory_mode: ThreadMemoryMode::Enabled,
                },
            })
            .await
            .expect("resume paginated writer before deletion");
        let lock_path = home
            .path()
            .join("thread-writer-locks")
            .join(format!("{thread_id}.lock"));
        assert!(lock_path.exists());

        store
            .delete_thread(DeleteThreadParams { thread_id })
            .await
            .expect("delete thread");
        assert!(!lock_path.exists());

        let counts = sqlx::query_as::<_, (i64, i64, i64, i64)>(
            r#"
SELECT
    (SELECT COUNT(*) FROM thread_turns WHERE thread_id = ?),
    (SELECT COUNT(*) FROM thread_items WHERE thread_id = ?),
    (SELECT COUNT(*) FROM thread_realtime_items WHERE thread_id = ?),
    (SELECT COUNT(*) FROM thread_history_projection_state WHERE thread_id = ?)
            "#,
        )
        .bind(thread_id_string.as_str())
        .bind(thread_id_string.as_str())
        .bind(thread_id_string.as_str())
        .bind(thread_id_string.as_str())
        .fetch_one(&pool)
        .await
        .expect("read remaining history rows");
        assert_eq!(counts, (0, 0, 0, 0));
    }

    #[tokio::test]
    async fn delete_thread_reports_missing_thread() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let thread_id =
            ThreadId::from_string("00000000-0000-0000-0000-000000000304").expect("valid thread id");

        let err = store
            .delete_thread(DeleteThreadParams { thread_id })
            .await
            .expect_err("missing thread should fail");
        assert_eq!(
            err.to_string(),
            "thread 00000000-0000-0000-0000-000000000304 not found"
        );
    }

    fn set_history_base(path: &Path, history_base: HistoryPosition) {
        let mut session_meta: serde_json::Value = serde_json::from_str(
            std::fs::read_to_string(path)
                .expect("read session file")
                .lines()
                .next()
                .expect("session metadata"),
        )
        .expect("parse session metadata");
        session_meta["ordinal"] = serde_json::json!(history_base.end_ordinal_exclusive);
        session_meta["payload"]["history_base"] =
            serde_json::to_value(history_base).expect("serialize history base");
        std::fs::write(path, format!("{session_meta}\n")).expect("write session file");
    }
}
