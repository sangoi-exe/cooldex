use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use codex_protocol::ThreadId;
use codex_protocol::protocol::SessionMeta;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadMemoryMode;
use codex_rollout::RolloutConfig;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutRecorder;
use codex_rollout::RolloutRecorderParams;
use codex_rollout::persisted_rollout_item;
use tracing::warn;

use super::LocalThreadStore;
use super::create_thread;
use crate::AppendThreadItemPosition;
use crate::AppendThreadItemsParams;
use crate::AppendThreadItemsResult;
use crate::CreateThreadParams;
use crate::ResumeThreadParams;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;
use crate::store::AppendKind;
use crate::types::canonical_history_mode_from_rollout_items;

const ROLLOUT_SIZE_BYTES_METRIC: &str = "codex.rollout.size_bytes";

pub(super) async fn create_thread(
    store: &LocalThreadStore,
    params: CreateThreadParams,
) -> ThreadStoreResult<()> {
    let thread_id = params.thread_id;
    let attachment = if params.attached_thread {
        let parent = params
            .forked_from_id
            .filter(|parent| *parent != thread_id)
            .ok_or_else(|| ThreadStoreError::InvalidRequest {
                message: "attached threads require a distinct fork source".to_string(),
            })?;
        let state = store
            .state_db
            .as_ref()
            .ok_or(ThreadStoreError::Unsupported {
                operation: "attached_threads",
            })?;
        // Keep parent deletion out until the child's canonical metadata is durable.
        let source_ownership = (
            store.live_writer_locks.lock(parent).await,
            store.acquire_writer_locks(&[parent]).await?,
        );
        super::thread_rollout_resolver::resolve_current_including_archived(store, parent)
            .await?
            .ok_or(ThreadStoreError::ThreadNotFound { thread_id: parent })?;
        Some((state, source_ownership))
    } else {
        None
    };
    let _live_writer_guard = store.live_writer_locks.lock(thread_id).await;
    let history_mode = params.history_mode;
    store.ensure_live_recorder_absent(thread_id).await?;
    let writer_lock = store.acquire_writer_lock(thread_id)?;
    let recorder = create_thread::create_thread(store, params, writer_lock.clone()).await?;
    if let Some((state, _source_ownership)) = attachment {
        recorder.persist().await.map_err(thread_store_io_error)?;
        if let Err(error) = index_attached_thread(store, state, recorder.rollout_path()).await {
            recorder.discard().await.map_err(thread_store_io_error)?;
            super::delete_thread::delete_rollout_file(store, thread_id, recorder.rollout_path())?;
            super::delete_thread::delete_state_rows(store, &[thread_id]).await?;
            return Err(error);
        }
    }
    store
        .insert_live_recorder(thread_id, recorder, thread_id, history_mode, writer_lock)
        .await
}

pub(super) async fn resume_thread(
    store: &LocalThreadStore,
    params: ResumeThreadParams,
) -> ThreadStoreResult<Arc<Vec<RolloutItem>>> {
    let _live_writer_guard = store.live_writer_locks.lock(params.thread_id).await;
    store.ensure_live_recorder_absent(params.thread_id).await?;
    let writer_lock = store.acquire_resume_writer_lock(params.thread_id)?;
    let rollout_path = match params.rollout_path {
        Some(rollout_path) => rollout_path,
        None => {
            let resolved = if params.include_archived {
                super::thread_rollout_resolver::resolve_current_including_archived(
                    store,
                    params.thread_id,
                )
                .await?
            } else {
                super::thread_rollout_resolver::resolve_current(store, params.thread_id).await?
            };
            resolved
                .ok_or(ThreadStoreError::ThreadNotFound {
                    thread_id: params.thread_id,
                })?
                .path
        }
    };
    let rollout_path =
        super::read_thread::resolve_requested_rollout_path(store, rollout_path).await?;
    if !params.include_archived
        && super::helpers::rollout_path_is_archived(&store.config.codex_home, &rollout_path)
    {
        return Err(ThreadStoreError::InvalidRequest {
            message: format!("thread {} is archived", params.thread_id),
        });
    }
    let cwd = params
        .metadata
        .cwd
        .clone()
        .ok_or_else(|| ThreadStoreError::InvalidRequest {
            message: "local thread store requires a cwd".to_string(),
        })?;
    // Merge-safety anchor: publish old local history under writer ownership before validating
    // a cached revision or opening a recorder. Neither preview nor a warm attach may move it.
    let rollout_path =
        super::layout_import::on_resume(store, params.thread_id, rollout_path, writer_lock.clone())
            .await?;
    let history = match params.history {
        Some(history)
            if !matches!(
                history.first(),
                Some(RolloutItem::SessionMeta(meta)) if meta.meta.id == params.thread_id
            ) =>
        {
            history
        }
        Some(history)
            if params.history_revision.is_some()
                && params.history_revision
                    == super::history_revision::read(&rollout_path).await =>
        {
            history
        }
        _ => Arc::new(
            super::model_context::load_from_rollout_path(store, params.thread_id, &rollout_path)
                .await?
                .items,
        ),
    };
    let history_mode = canonical_history_mode_from_rollout_items(&history);
    let config = RolloutConfig {
        codex_home: store.config.codex_home.clone(),
        sqlite: store.config.sqlite.clone(),
        cwd,
        model_provider_id: params.metadata.model_provider.clone(),
        generate_memories: matches!(params.metadata.memory_mode, ThreadMemoryMode::Enabled),
    };
    let rollout_id = super::thread_rollout_resolver::rollout_id_from_path_or_legacy_thread_id(
        rollout_path.as_path(),
        params.thread_id,
        history_mode,
    )?;
    let recorder = RolloutRecorder::new_with_writer_lock(
        &config,
        RolloutRecorderParams::resume(rollout_path),
        writer_lock.clone(),
    )
    .await
    .map_err(|err| ThreadStoreError::Internal {
        message: format!("failed to resume local thread recorder: {err}"),
    })?;
    store
        .insert_live_recorder(
            params.thread_id,
            recorder,
            rollout_id,
            history_mode,
            writer_lock,
        )
        .await?;
    Ok(history)
}

#[tracing::instrument(
    level = "trace",
    skip_all,
    fields(item_count = params.items.len())
)]
pub(super) async fn append_items(
    store: &LocalThreadStore,
    params: AppendThreadItemsParams,
    kind: AppendKind,
) -> ThreadStoreResult<Option<AppendThreadItemsResult>> {
    write_and_project(
        store,
        params.thread_id,
        RolloutWriteOp::AppendItems(params.items, kind),
    )
    .await
}

pub(super) async fn persist_thread(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<()> {
    write_and_project(store, thread_id, RolloutWriteOp::Persist)
        .await
        .map(|_| ())
}

pub(super) async fn flush_thread(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<()> {
    write_and_project(store, thread_id, RolloutWriteOp::Flush)
        .await
        .map(|_| ())
}

pub(super) async fn shutdown_thread(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<()> {
    let mut pending_metadata = store.pending_thread_metadata.lock(thread_id).await;
    let _live_writer_guard = store.live_writer_locks.lock(thread_id).await;
    let (recorder, rollout_id, history_mode) = live_writer_parts(store, thread_id).await?;
    let rollout_path = recorder.rollout_path().to_path_buf();
    if matches!(history_mode, ThreadHistoryMode::Legacy) {
        recorder.shutdown().await.map_err(thread_store_io_error)?;
    } else {
        recorder.shutdown().await.map_err(thread_store_io_error)?;
        if let Err(err) = super::thread_history_materialization::materialize_to_sqlite(
            store,
            rollout_id,
            rollout_path.as_path(),
        )
        .await
        {
            warn!("failed to project durable rollout during shutdown for {thread_id}: {err}");
        }
    }
    sync_materialized_rollout_path(store, thread_id, rollout_path.as_path()).await?;
    if let Some(metrics) = codex_otel::global()
        && let Ok(metadata) = tokio::fs::metadata(&rollout_path).await
    {
        let size_bytes = i64::try_from(metadata.len()).unwrap_or(i64::MAX);
        let _ = metrics.histogram(ROLLOUT_SIZE_BYTES_METRIC, size_bytes, &[]);
    }
    let rollout_exists = match tokio::fs::try_exists(&rollout_path).await {
        Ok(rollout_exists) => rollout_exists,
        Err(err) => {
            warn!(
                "failed to check rollout path after shutdown for {thread_id}; preserving pending metadata: {err}"
            );
            true
        }
    };
    store.live_recorders.lock().await.remove(&thread_id);
    drop(_live_writer_guard);
    if !rollout_exists && pending_metadata.take().is_some() {
        store.pending_thread_metadata.remove(thread_id).await;
    }
    Ok(())
}

pub(super) async fn discard_thread(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<()> {
    let mut pending_metadata = store.pending_thread_metadata.lock(thread_id).await;
    let _live_writer_guard = store.live_writer_locks.lock(thread_id).await;
    if pending_metadata.take().is_some() {
        store.pending_thread_metadata.remove(thread_id).await;
    }
    let entry = store
        .live_recorders
        .lock()
        .await
        .remove(&thread_id)
        .ok_or(ThreadStoreError::ThreadNotFound { thread_id })?;
    entry
        .recorder
        .discard()
        .await
        .map_err(thread_store_io_error)
}

async fn index_attached_thread(
    store: &LocalThreadStore,
    state: &codex_state::StateRuntime,
    path: &std::path::Path,
) -> ThreadStoreResult<()> {
    let meta = codex_rollout::read_session_meta_line(path)
        .await
        .map_err(thread_store_io_error)?;
    let memory_mode = meta.meta.memory_mode.clone();
    let items = [RolloutItem::SessionMeta(Box::new(meta))];
    let mut builder = codex_rollout::builder_from_items(&items, path).ok_or_else(|| {
        ThreadStoreError::Internal {
            message: format!("invalid attached thread metadata at {}", path.display()),
        }
    })?;
    if super::helpers::rollout_path_is_archived(&store.config.codex_home, path) {
        builder.archived_at = Some(builder.updated_at.unwrap_or(builder.created_at));
    }
    state
        .apply_rollout_items(
            &builder,
            &items,
            memory_mode.as_deref(),
            /*updated_at_override*/ None,
        )
        .await
        .map_err(|err| ThreadStoreError::Internal {
            message: format!(
                "failed to index attached thread at {}: {err}",
                path.display()
            ),
        })
}

pub(super) async fn rollout_path(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<PathBuf> {
    Ok(store
        .live_recorders
        .lock()
        .await
        .get(&thread_id)
        .ok_or(ThreadStoreError::ThreadNotFound { thread_id })?
        .recorder
        .rollout_path()
        .to_path_buf())
}

async fn sync_materialized_rollout_path(
    store: &LocalThreadStore,
    thread_id: ThreadId,
    rollout_path: &std::path::Path,
) -> ThreadStoreResult<()> {
    if codex_rollout::existing_rollout_path(rollout_path)
        .await
        .is_none()
    {
        return Ok(());
    }
    let Some(state_db) = store.state_db().await else {
        return Ok(());
    };
    let result: ThreadStoreResult<()> = async {
        let Some(mut metadata) =
            state_db
                .get_thread(thread_id)
                .await
                .map_err(|err| ThreadStoreError::Internal {
                    message: format!("failed to read thread metadata for {thread_id}: {err}"),
                })?
        else {
            return Ok(());
        };
        if metadata.rollout_path != rollout_path {
            metadata.rollout_path = rollout_path.to_path_buf();
            state_db
                .upsert_thread(&metadata)
                .await
                .map_err(|err| ThreadStoreError::Internal {
                    message: format!("failed to update thread metadata for {thread_id}: {err}"),
                })?;
        }
        Ok(())
    }
    .await;
    if let Err(err) = result {
        warn!("failed to sync materialized rollout path for thread {thread_id}: {err}");
    }
    Ok(())
}

fn thread_store_io_error(err: std::io::Error) -> ThreadStoreError {
    ThreadStoreError::Internal {
        message: err.to_string(),
    }
}

/// The rollout writer has three distinct lifecycle moments:
/// - `AppendItems` adds records to the current part or installs a checkpoint in a new part.
/// - `Persist` makes the thread durable before any turn items exist; locally this can write the
///   initial `SessionMeta`.
/// - `Flush` writes any rollout records already queued in the recorder and ensures they are
///   durably persisted.
///
/// Each can advance the rollout JSONL file on disk, so we need to make sure we materialize the
/// new data into the SQLite history tables (turns and items) as necessary.
enum RolloutWriteOp {
    AppendItems(Vec<RolloutItem>, AppendKind),
    Persist,
    Flush,
}

pub(super) async fn live_writer_parts(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<(RolloutRecorder, ThreadId, ThreadHistoryMode)> {
    let live_recorders = store.live_recorders.lock().await;
    let entry = live_recorders
        .get(&thread_id)
        .ok_or(ThreadStoreError::ThreadNotFound { thread_id })?;
    Ok((entry.recorder.clone(), entry.rollout_id, entry.history_mode))
}

/// Uses the writer's creation record only until its rollout has been materialized.
pub(super) async fn unpersisted_session_meta(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> Option<(PathBuf, SessionMeta)> {
    let (recorder, _, _) = live_writer_parts(store, thread_id).await.ok()?;
    // Materialized reads should not queue behind unrelated transcript writes.
    if codex_rollout::existing_rollout_path(recorder.rollout_path())
        .await
        .is_some()
    {
        return None;
    }
    // A writer may finish shutdown after lookup; durable reads remain the fallback.
    let meta = recorder.unpersisted_session_meta().await.ok()??;
    Some((recorder.rollout_path().to_path_buf(), meta))
}

async fn write_and_project(
    store: &LocalThreadStore,
    thread_id: ThreadId,
    write_op: RolloutWriteOp,
) -> ThreadStoreResult<Option<AppendThreadItemsResult>> {
    // Every live write should have a recorder: create/resume installs one, while
    // shutdown/discard/delete removes it. Keep the lookup defensive so late writes fail after
    // teardown.
    let _live_writer_guard = store.live_writer_locks.lock(thread_id).await;
    let (recorder, rollout_id, history_mode) = live_writer_parts(store, thread_id).await?;
    let sync_rollout_path = matches!(&write_op, RolloutWriteOp::Persist | RolloutWriteOp::Flush);
    // Merge-safety anchor: the native acknowledgment orders filtered inputs around the actual persisted spans, including prior queued writes.
    let (receipt, should_project) = match write_op {
        RolloutWriteOp::AppendItems(items, kind) => {
            let mut persisted_items = Vec::with_capacity(items.len());
            let mut persisted_inputs = Vec::with_capacity(items.len());
            for item in items {
                let persisted = match persisted_rollout_item(&item, history_mode) {
                    Some(Cow::Borrowed(_)) => Some(item),
                    Some(Cow::Owned(item)) => Some(item),
                    None => None,
                };
                persisted_inputs.push(persisted.is_some());
                if let Some(item) = persisted {
                    persisted_items.push(item);
                }
            }
            let acknowledged = match kind {
                AppendKind::Ordinary => {
                    recorder
                        .record_canonical_items_and_flush(&persisted_items)
                        .await
                }
                AppendKind::InstallCompaction => {
                    recorder.install_compaction(&persisted_items).await
                }
            }
            .map_err(thread_store_io_error)?;
            let mut byte_frontier = acknowledged
                .records
                .first()
                .map_or(acknowledged.frontier, |span| span.byte_start);
            let mut spans = acknowledged.records.into_iter();
            let positions = persisted_inputs
                .into_iter()
                .map(|persisted| {
                    if persisted {
                        let span = spans
                            .next()
                            .expect("the recorder acknowledges every requested item");
                        byte_frontier = span.byte_end;
                        AppendThreadItemPosition::Persisted(span)
                    } else {
                        AppendThreadItemPosition::Filtered { byte_frontier }
                    }
                })
                .collect();
            (
                Some(AppendThreadItemsResult {
                    rollout_id,
                    positions,
                    frontier: acknowledged.frontier,
                }),
                !persisted_items.is_empty(),
            )
        }
        RolloutWriteOp::Persist => {
            recorder.persist().await.map_err(thread_store_io_error)?;
            (None, true)
        }
        RolloutWriteOp::Flush => {
            recorder.flush().await.map_err(thread_store_io_error)?;
            (None, true)
        }
    };
    if !matches!(history_mode, ThreadHistoryMode::Legacy) && should_project {
        let rollout_path = recorder.rollout_path();
        // SQLite is a rebuildable view. The flush barrier must win before projection starts so it
        // can lag JSONL after failure, but can never get ahead of canonical history.
        if let Err(err) = super::thread_history_materialization::materialize_to_sqlite(
            store,
            rollout_id,
            rollout_path,
        )
        .await
        {
            warn!("failed to project durable rollout for {thread_id}: {err}");
        }
    }
    if sync_rollout_path {
        sync_materialized_rollout_path(store, thread_id, recorder.rollout_path()).await?;
    }
    Ok(receipt)
}
