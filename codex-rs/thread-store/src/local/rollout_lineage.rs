use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::ThreadId;
use codex_protocol::history_window::ThreadHistoryCheckpoint;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HistoryPosition;
use codex_protocol::protocol::RolloutBytePosition;
use codex_rollout::RolloutItem;

mod ancestor_reads;
mod recall;
pub(super) use ancestor_reads::AncestorReads;
use ancestor_reads::FailedAncestor;

use super::LocalThreadStore;
use super::thread_rollout_resolver;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

/// One immutable rollout range contributing to a paginated thread's history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RolloutLineageSegment {
    pub(super) owner: ThreadId,
    pub(super) rollout_id: ThreadId,
    pub(super) rollout_path: PathBuf,
    pub(super) start_ordinal: u64,
    pub(super) end: Option<HistoryPosition>,
    hides_parent: bool,
}

/// Ordered rollout ranges contributing to one forked history.
///
/// This is the only local abstraction that follows SessionMeta.history_base pointers. Readers
/// consume its bounded rollout segments without resolving or mutating fork pointers themselves.
#[derive(Clone, Debug)]
pub(super) struct RolloutLineage {
    pub(super) segments: Vec<RolloutLineageSegment>,
    pub(super) reads: AncestorReads,
    requested_thread_id: ThreadId,
    mode: LineageResolutionMode,
}

impl LocalThreadStore {
    pub(super) async fn resolve_rollout_lineage(
        &self,
        requested_thread_id: ThreadId,
        initial_path: Option<PathBuf>,
    ) -> ThreadStoreResult<RolloutLineage> {
        self.resolve_rollout_lineage_with_mode(
            requested_thread_id,
            LineageResolutionMode::Existing,
            initial_path,
            &HashMap::new(),
        )
        .await
    }

    pub(super) async fn resolve_rollout_lineage_for_history_page(
        &self,
        requested_thread_id: ThreadId,
    ) -> ThreadStoreResult<RolloutLineage> {
        self.resolve_rollout_lineage_with_mode(
            requested_thread_id,
            LineageResolutionMode::HistoryPage,
            /*initial_path*/ None,
            &HashMap::new(),
        )
        .await
    }

    pub(super) async fn resolve_rollout_lineage_for_reference(
        &self,
        requested_thread_id: ThreadId,
    ) -> ThreadStoreResult<RolloutLineage> {
        self.resolve_rollout_lineage_with_mode(
            requested_thread_id,
            LineageResolutionMode::PlainForReference,
            /*initial_path*/ None,
            &HashMap::new(),
        )
        .await
    }

    async fn resolve_rollout_lineage_with_mode(
        &self,
        requested_thread_id: ThreadId,
        mode: LineageResolutionMode,
        mut initial_path: Option<PathBuf>,
        excluded: &HashMap<ThreadId, FailedAncestor>,
    ) -> ThreadStoreResult<RolloutLineage> {
        let mut segments = Vec::new();
        let mut seen = HashSet::new();
        let mut end: Option<HistoryPosition> = None;
        let mut prefetched_paths = HashMap::new();
        let mut ancestor_paths = HashMap::new();

        loop {
            let coordination_id = end.map_or(requested_thread_id, |end| end.thread_id);
            let _writer_guard = match mode {
                LineageResolutionMode::Existing | LineageResolutionMode::HistoryPage => None,
                LineageResolutionMode::PlainForReference => {
                    Some(self.live_writer_locks.lock(coordination_id).await)
                }
            };
            let (rollout_id, (rollout_path, bounds)) = if let Some(end) = end {
                let ancestor = resolve_ancestor_rollout(
                    self,
                    requested_thread_id,
                    end,
                    mode,
                    prefetched_paths.remove(&end.thread_id),
                    excluded.get(&end.thread_id),
                )
                .await?;
                (end.thread_id, ancestor)
            } else {
                let (rollout_id, path) = match initial_path.take() {
                    Some(path) => {
                        let id = thread_rollout_resolver::required_rollout_id(&path)?;
                        (id, path)
                    }
                    None => {
                        let resolved = thread_rollout_resolver::resolve_current_including_archived(
                            self,
                            requested_thread_id,
                        )
                        .await?
                        .ok_or_else(|| {
                            malformed_lineage(requested_thread_id, "missing source rollout")
                        })?;
                        (resolved.rollout_id, resolved.path)
                    }
                };
                let (path, mut bounds) = mode
                    .read_rollout(self, path, requested_thread_id, Some(requested_thread_id))
                    .await?;
                if matches!(mode, LineageResolutionMode::HistoryPage) {
                    bounds
                        .read_history_page_bounds(&path, requested_thread_id)
                        .await?;
                }
                (rollout_id, (path, bounds))
            };
            if !seen.insert(rollout_id) {
                return Err(malformed_lineage(requested_thread_id, "cycle detected"));
            }
            let rollout_path = match mode {
                LineageResolutionMode::Existing | LineageResolutionMode::HistoryPage => {
                    rollout_path
                }
                LineageResolutionMode::PlainForReference
                    if end.is_none()
                        && bounds.parent.is_none()
                        && rollout_path.extension().is_some_and(|ext| ext == "zst") =>
                {
                    // Merge-safety anchor: publishing a plain copy removes the compressed
                    // input. A pending import must keep that exact file even after restart.
                    let live_lock = self
                        .live_recorders
                        .lock()
                        .await
                        .get(&bounds.owner)
                        .map(|entry| entry.writer_lock.clone());
                    let writer_lock = match live_lock {
                        Some(lock) => lock,
                        None => self.acquire_writer_lock(bounds.owner)?,
                    };
                    codex_rollout::materialize_rollout_for_reference(&rollout_path, writer_lock)
                        .await
                        .map_err(|err| ThreadStoreError::Internal {
                            message: format!(
                                "failed to materialize referenced rollout {}: {err}",
                                rollout_path.display()
                            ),
                        })?
                }
                // Already-shared compressed history requires a compatible reader regardless of
                // new forks. Read it without publishing decoded copies into ancestors' folders;
                // their owners may concurrently archive or unarchive those immutable files.
                LineageResolutionMode::PlainForReference => rollout_path,
            };
            if let Some(end) = end {
                ancestor_paths.insert(rollout_path.clone(), (end, bounds.owner));
            }
            segments.push(RolloutLineageSegment {
                owner: bounds.owner,
                rollout_id,
                rollout_path,
                start_ordinal: bounds.start_ordinal,
                end,
                hides_parent: bounds.hides_parent,
            });

            let Some(base) = bounds.parent else {
                break;
            };
            if matches!(mode, LineageResolutionMode::HistoryPage)
                && let [child] = segments.as_slice()
            {
                prefetched_paths = codex_rollout::prefetch_sibling_rollout_paths(
                    &self.config.codex_home,
                    &child.rollout_path,
                    base.thread_id,
                )
                .await
                .unwrap_or_default();
            }
            end = Some(base);
        }

        segments.reverse();
        Ok(RolloutLineage {
            segments,
            reads: AncestorReads::new(ancestor_paths),
            requested_thread_id,
            mode,
        })
    }
}

/// A mid-turn fork starts with its header, settings, optional model guidance, and parent abort.
/// Stop before the first child event; a real child interruption follows its own turn start.
async fn attached_history_start(path: &Path, start: u64) -> std::io::Result<u64> {
    let mut reader = codex_rollout::open_rollout_line_reader(path).await?;
    for _ in 0..4 {
        let Some(line) = reader.next_line().await? else {
            break;
        };
        let Ok(line) = codex_rollout::parse_rollout_line(&line) else {
            break;
        };
        match line.item {
            RolloutItem::SessionMeta(_)
            | RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(_))
            | RolloutItem::ResponseItem(_) => {}
            RolloutItem::EventMsg(EventMsg::TurnAborted(_)) => {
                return Ok(line.ordinal.map_or(start, |n| n.saturating_add(1)));
            }
            _ => break,
        }
    }
    Ok(start)
}

// Resume can retain either a logical or canonical path. Validate both against the same
// canonical managed roots so a nested symlink cannot escape this home.
async fn managed_rollout_path(store: &LocalThreadStore, rollout_path: &Path) -> Option<PathBuf> {
    // Merge-safety anchor: a live recorder can name a plain anchor whose sealed birth exists only as compressed bytes.
    let rollout_path = existing_regular_rollout_path(rollout_path).await?;
    let path = tokio::fs::canonicalize(rollout_path).await.ok()?;
    for subdir in [
        codex_rollout::SESSIONS_SUBDIR,
        codex_rollout::ARCHIVED_SESSIONS_SUBDIR,
    ] {
        if tokio::fs::canonicalize(store.config.codex_home.join(subdir))
            .await
            .is_ok_and(|root| path.starts_with(root))
        {
            return Some(path);
        }
    }
    None
}

// The filename scan skips file symlinks. Following one here could change which plain
// sibling the reader prefers after canonicalizing a compressed rollout.
async fn existing_regular_rollout_path(path: &Path) -> Option<PathBuf> {
    let path = codex_rollout::existing_rollout_path(path).await?;
    let metadata = tokio::fs::symlink_metadata(&path).await.ok()?;
    metadata.is_file().then_some(path)
}

/// Resolve the representation the reader will open and check its immutable ID inside managed storage.
async fn managed_ancestor_path(
    store: &LocalThreadStore,
    path: &Path,
    rollout_id: ThreadId,
) -> Option<PathBuf> {
    if codex_rollout::rollout_id_from_path(path) != Some(rollout_id) {
        return None;
    }
    let path = managed_rollout_path(store, path).await?;
    (codex_rollout::rollout_id_from_path(&path) == Some(rollout_id)).then_some(path)
}

struct RolloutBounds {
    owner: ThreadId,
    start_ordinal: u64,
    subagent_history_start_ordinal: Option<u64>,
    parent: Option<HistoryPosition>,
    hides_parent: bool,
}

async fn resolve_ancestor_rollout(
    store: &LocalThreadStore,
    requested_thread_id: ThreadId,
    end: HistoryPosition,
    mode: LineageResolutionMode,
    prefetched_path: Option<PathBuf>,
    excluded: Option<&FailedAncestor>,
) -> ThreadStoreResult<(PathBuf, RolloutBounds)> {
    if end.end_ordinal_exclusive == 0 {
        return Err(malformed_lineage(
            requested_thread_id,
            "cutoff cannot include source session metadata",
        ));
    }
    let (path, mut bounds) = resolve_ancestor_candidate(
        store,
        requested_thread_id,
        end.thread_id,
        mode,
        prefetched_path,
        excluded,
    )
    .await?;
    if matches!(mode, LineageResolutionMode::HistoryPage)
        && let Err(error) = bounds
            .read_history_page_bounds(&path, requested_thread_id)
            .await
    {
        let failed = FailedAncestor {
            path: tokio::fs::canonicalize(&path).await.unwrap_or(path),
            owner: bounds.owner,
            error,
        };
        let (path, mut bounds) = resolve_ancestor_candidate(
            store,
            requested_thread_id,
            end.thread_id,
            mode,
            /*prefetched_path*/ None,
            Some(&failed),
        )
        .await
        .map_err(|_| failed.error.clone())?;
        bounds
            .read_history_page_bounds(&path, requested_thread_id)
            .await
            .map_err(|_| failed.error)?;
        return Ok((path, bounds));
    }
    Ok((path, bounds))
}

// Merge-safety anchor: inherited history resolves immutable rollout IDs, not a logical thread's newer replacement after revert.
async fn resolve_ancestor_candidate(
    store: &LocalThreadStore,
    requested_thread_id: ThreadId,
    rollout_id: ThreadId,
    mode: LineageResolutionMode,
    prefetched_path: Option<PathBuf>,
    excluded: Option<&FailedAncestor>,
) -> ThreadStoreResult<(PathBuf, RolloutBounds)> {
    let mut rejected = None;
    let path = if excluded.is_none()
        && let Some(path) = prefetched_path
        && let Some(path) = existing_regular_rollout_path(&path).await
    {
        path
    } else {
        // SQLite records the current path by thread ID. An original rollout shares its owner's
        // ID, but the current path can also name a later rollout created by a revert.
        if excluded.is_none()
            && let Some(state_db) = store.state_db().await
            && let Ok(Some(path)) = state_db
                .find_rollout_path_by_id(rollout_id, /*archived_only*/ None)
                .await
            && let Some(path) = managed_ancestor_path(store, &path, rollout_id).await
        {
            match RolloutBounds::read(&path, requested_thread_id, Some(rollout_id)).await {
                Ok(bounds) => return Ok((path, bounds)),
                Err(error) => rejected = Some((path, error)),
            }
        }
        let excluded_path = excluded
            .map(|failed| failed.path.as_path())
            .or_else(|| rejected.as_ref().map(|(path, _)| path.as_path()));
        codex_rollout::find_rollout_path_by_rollout_id_excluding(
            &store.config.codex_home,
            rollout_id,
            excluded_path,
        )
        .await
        .map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to locate rollout {rollout_id}: {err}"),
        })
        .and_then(|path| {
            path.ok_or_else(|| malformed_lineage(rollout_id, "missing source rollout"))
        })
        .map_err(|scan_error| rejected.take().map_or(scan_error, |(_, error)| error))?
    };
    if let Some(failed) = excluded {
        let path = managed_ancestor_path(store, &path, rollout_id)
            .await
            .ok_or_else(|| malformed_lineage(rollout_id, "invalid replacement rollout path"))?;
        // A revert can give a rollout a new ID without changing the thread that owns its history.
        let bounds = RolloutBounds::read(&path, requested_thread_id, Some(failed.owner)).await?;
        return Ok((path, bounds));
    }
    mode.read_rollout(
        store,
        path,
        requested_thread_id,
        rejected.is_some().then_some(rollout_id),
    )
    .await
    .map_err(|scan_error| rejected.map_or(scan_error, |(_, error)| error))
}

#[derive(Clone, Copy, Debug)]
enum LineageResolutionMode {
    Existing,
    HistoryPage,
    PlainForReference,
}

impl LineageResolutionMode {
    async fn read_rollout(
        self,
        store: &LocalThreadStore,
        path: PathBuf,
        requested_thread_id: ThreadId,
        expected_owner: Option<ThreadId>,
    ) -> ThreadStoreResult<(PathBuf, RolloutBounds)> {
        let path = match self {
            Self::Existing | Self::HistoryPage => path,
            Self::PlainForReference => {
                managed_rollout_path(store, &path).await.ok_or_else(|| {
                    ThreadStoreError::InvalidRequest {
                        message: format!(
                            "rollout path `{}` must be in Codex home directory",
                            path.display()
                        ),
                    }
                })?
            }
        };
        let bounds = RolloutBounds::read(&path, requested_thread_id, expected_owner).await?;
        Ok((path, bounds))
    }
}

impl RolloutBounds {
    async fn read(
        path: &Path,
        requested_thread_id: ThreadId,
        expected_owner: Option<ThreadId>,
    ) -> ThreadStoreResult<Self> {
        let meta = codex_rollout::read_session_meta_line(path)
            .await
            .map_err(|err| ThreadStoreError::Internal {
                message: format!("failed to read lineage metadata {}: {err}", path.display()),
            })?;
        if expected_owner.is_some_and(|owner| owner != meta.meta.id) {
            return Err(malformed_lineage(
                requested_thread_id,
                "source rollout belongs to another thread",
            ));
        }
        let Some(base) = meta.meta.history_base else {
            return Ok(RolloutBounds {
                owner: meta.meta.id,
                start_ordinal: 1,
                subagent_history_start_ordinal: meta.meta.subagent_history_start_ordinal,
                parent: None,
                hides_parent: false,
            });
        };
        let start_ordinal = base
            .end_ordinal_exclusive
            .checked_add(1)
            .ok_or_else(|| malformed_lineage(requested_thread_id, "source ordinal overflow"))?;
        // Reverts can point to earlier records of the same child. Stop at the original parent bookmark.
        let hides_parent = meta.meta.attached_thread
            && codex_rollout::forked_from_ordinal_exclusive(&meta.meta, Some(path))
                .is_some_and(|end| base.end_ordinal_exclusive <= end);
        Ok(RolloutBounds {
            owner: meta.meta.id,
            start_ordinal,
            subagent_history_start_ordinal: meta.meta.subagent_history_start_ordinal,
            parent: Some(base),
            hides_parent,
        })
    }

    async fn read_history_page_bounds(
        &mut self,
        path: &Path,
        requested_thread_id: ThreadId,
    ) -> ThreadStoreResult<()> {
        if self.hides_parent {
            self.start_ordinal = attached_history_start(path, self.start_ordinal)
                .await
                .map_err(|err| malformed_lineage(requested_thread_id, &err.to_string()))?;
            self.parent = None;
            self.hides_parent = false;
        }
        // Copied model context remains available to replay and Recall, but not to pages or search.
        if let Some(start) = self.subagent_history_start_ordinal {
            self.start_ordinal = self.start_ordinal.max(start);
        }
        Ok(())
    }
}

impl RolloutLineage {
    /// Use the projected paths for named turn lookup, hiding history inherited by an attached child.
    pub(super) async fn for_history_page(&self) -> ThreadStoreResult<Cow<'_, Self>> {
        let Some(first) = self
            .segments
            .iter()
            .rposition(|segment| segment.hides_parent)
        else {
            return Ok(Cow::Borrowed(self));
        };
        let mut segments = self.segments[first..].to_vec();
        let child = &mut segments[0];
        child.start_ordinal = attached_history_start(&child.rollout_path, child.start_ordinal)
            .await
            .map_err(|err| {
                self.reads.record_failure(&child.rollout_path);
                malformed_lineage(
                    self.requested_thread_id,
                    &format!(
                        "failed to read attached history {}: {err}",
                        child.rollout_path.display()
                    ),
                )
            })?;
        child.hides_parent = false;
        Ok(Cow::Owned(Self {
            segments,
            reads: self.reads.clone(),
            requested_thread_id: self.requested_thread_id,
            mode: LineageResolutionMode::HistoryPage,
        }))
    }

    pub(super) fn segments(&self) -> &[RolloutLineageSegment] {
        self.segments.as_slice()
    }

    pub(super) fn segment_index_for_ordinal(&self, ordinal: u64) -> Option<usize> {
        self.segments.iter().position(|segment| {
            ordinal >= segment.start_ordinal()
                && segment
                    .end_ordinal()
                    .is_none_or(|end_ordinal| ordinal < end_ordinal)
        })
    }

    // Merge-safety anchor: resume checkpoints use page-visible lineage and captured source bytes while retaining original rollout identity and ordinal.
    pub(super) async fn latest_paginated_compacted_checkpoint(
        &self,
        store: &LocalThreadStore,
        source_frontier: RolloutBytePosition,
    ) -> ThreadStoreResult<Option<ThreadHistoryCheckpoint>> {
        if source_frontier.byte_offset == 0 {
            return Ok(None);
        }
        let lineage = self.for_history_page().await?;
        let source_index = lineage
            .segments()
            .iter()
            .position(|segment| segment.rollout_id == source_frontier.rollout_id)
            .ok_or_else(|| ThreadStoreError::InvalidRequest {
                message: "source frontier is outside the visible thread lineage".to_string(),
            })?;
        for (index, segment) in lineage.segments()[..=source_index].iter().enumerate().rev() {
            if let Some(checkpoint) =
                super::thread_history_materialization::latest_paginated_compacted_checkpoint(
                    store,
                    segment.rollout_id,
                    &segment.rollout_path,
                    &lineage.reads,
                    segment.start_ordinal,
                    segment.end,
                    (index == source_index).then_some(source_frontier.byte_offset),
                )
                .await?
            {
                return Ok(Some(checkpoint));
            }
        }
        Ok(None)
    }

    // Merge-safety anchor: complete paginated replay keeps one current SessionMeta and every inherited non-metadata item within its immutable source byte and ordinal cutoffs.
    pub(super) async fn load_history(self) -> ThreadStoreResult<Vec<RolloutItem>> {
        let current_path = self
            .segments
            .last()
            .map(|segment| segment.rollout_path.as_path())
            .ok_or_else(|| ThreadStoreError::Internal {
                message: "rollout lineage has no segments".to_string(),
            })?;
        let session_meta = codex_rollout::read_session_meta_line(current_path)
            .await
            .map_err(|err| ThreadStoreError::Internal {
                message: format!(
                    "failed to read lineage metadata {}: {err}",
                    current_path.display()
                ),
            })?;
        let thread_id = session_meta.meta.id;
        let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
        let items = tokio::task::spawn_blocking(move || {
            let mut items = vec![RolloutItem::SessionMeta(Box::new(session_meta))];
            for segment in self.segments() {
                let file = self
                    .reads
                    .open(segment.rollout_path.as_path(), || stop.is_closed())?;
                let end_byte_offset = segment.end.map_or(u64::MAX, |end| end.end_byte_offset);
                let reader = BufReader::new(file.take(end_byte_offset));
                for line in reader.lines() {
                    let line = line?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    let line =
                        codex_rollout::parse_rollout_line(&line).map_err(io::Error::other)?;
                    let Some(ordinal) = segment.history_ordinal(&line)? else {
                        continue;
                    };
                    if segment.end_ordinal().is_some_and(|end| ordinal >= end) {
                        break;
                    }
                    if ordinal >= segment.start_ordinal() {
                        items.push(line.item);
                    }
                }
            }
            Ok::<_, io::Error>(items)
        })
        .await
        .map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to join paginated history replay: {err}"),
        })?;
        drop(keep_running);
        items.map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to load paginated history for thread {thread_id}: {err}"),
        })
    }

    pub(super) async fn truncate_at(
        mut self,
        end: HistoryPosition,
    ) -> ThreadStoreResult<RolloutLineage> {
        let segment_index = self
            .segments
            .iter()
            .position(|segment| segment.rollout_id == end.thread_id)
            .ok_or_else(|| ThreadStoreError::Internal {
                message: "fork position is outside the source lineage".to_string(),
            })?;
        self.segments.truncate(segment_index + 1);
        let segment = self
            .segments
            .last_mut()
            .ok_or_else(|| ThreadStoreError::Internal {
                message: "rollout lineage has no segments".to_string(),
            })?;
        if end.end_ordinal_exclusive < segment.start_ordinal {
            return Err(malformed_lineage(
                end.thread_id,
                "fork boundary is outside inherited source history",
            ));
        }
        if self.reads.tracks(&segment.rollout_path)
            && let Some(inherited) = segment.end
        {
            if end.end_byte_offset > inherited.end_byte_offset
                || end.end_ordinal_exclusive > inherited.end_ordinal_exclusive
            {
                return Err(malformed_lineage(
                    end.thread_id,
                    "fork boundary exceeds inherited source history",
                ));
            }
        } else {
            validate_cutoff_byte_offset(end.thread_id, &segment.rollout_path, &end).await?;
        }
        segment.end = Some(end);
        Ok(self)
    }
}

impl RolloutLineageSegment {
    fn history_ordinal(&self, line: &codex_rollout::RolloutLine) -> io::Result<Option<u64>> {
        if matches!(line.item, RolloutItem::SessionMeta(_)) {
            return Ok(None);
        }
        let ordinal = line.ordinal.ok_or_else(|| {
            io::Error::other(format!(
                "paginated rollout record at {} is missing an ordinal",
                self.rollout_path.display()
            ))
        })?;
        Ok(Some(ordinal))
    }

    pub(super) fn rollout_id(&self) -> ThreadId {
        self.rollout_id
    }

    pub(super) fn start_ordinal(&self) -> u64 {
        self.start_ordinal
    }

    pub(super) fn end_ordinal(&self) -> Option<u64> {
        self.end.map(|end| end.end_ordinal_exclusive)
    }
}

async fn validate_cutoff_byte_offset(
    requested_thread_id: ThreadId,
    rollout_path: &Path,
    end: &HistoryPosition,
) -> ThreadStoreResult<()> {
    let path = rollout_path.to_path_buf();
    let end_byte_offset = end.end_byte_offset;
    let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
    let contains_prefix = tokio::task::spawn_blocking(move || {
        codex_rollout::rollout_contains_prefix(&path, end_byte_offset, || stop.is_closed())
    })
    .await
    .map_err(|err| ThreadStoreError::Internal {
        message: format!("failed to join rollout prefix validation: {err}"),
    })?
    .map_err(|err| ThreadStoreError::Internal {
        message: format!(
            "failed to read lineage metadata {}: {err}",
            rollout_path.display()
        ),
    })?;
    drop(keep_running);
    if !contains_prefix {
        return Err(malformed_lineage(
            requested_thread_id,
            "cutoff byte offset is past the source rollout",
        ));
    }
    Ok(())
}

fn malformed_lineage(thread_id: ThreadId, detail: &str) -> ThreadStoreError {
    ThreadStoreError::InvalidRequest {
        message: format!("invalid paginated history lineage for {thread_id}: {detail}"),
    }
}

#[cfg(test)]
#[path = "rollout_lineage_tests.rs"]
mod tests;
