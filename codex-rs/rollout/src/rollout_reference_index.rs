//! Indexes direct fork references and attached children found in local rollout files.

use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::ops::ControlFlow;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::RolloutId;
use codex_protocol::ThreadId;
use codex_protocol::protocol::HistoryPosition;

use crate::ARCHIVED_SESSIONS_SUBDIR;
use crate::SESSIONS_SUBDIR;
use crate::list::visit_rollout_filenames;

/// Fork relationships discovered from local rollout metadata.
///
/// Rollouts are indexed by immutable rollout IDs, not a thread's selected lineage. Attached
/// children refer to their parent's stable thread ID.
#[derive(Debug, Default)]
pub struct RolloutReferenceIndex {
    rollouts_by_id: HashMap<RolloutId, IndexedRollout>,
    reference_counts_by_rollout: HashMap<RolloutId, usize>,
    unreadable: HashMap<RolloutId, (ThreadId, PathBuf)>,
    conflicting_owners: HashSet<ThreadId>,
}

#[derive(Debug)]
struct IndexedRollout {
    thread_id: ThreadId,
    path: PathBuf,
    history_base: Option<HistoryPosition>,
    attached_to_thread_id: Option<ThreadId>,
}

impl RolloutReferenceIndex {
    /// Scans active and archived local rollout metadata.
    pub async fn scan(codex_home: &Path) -> io::Result<Self> {
        Self::scan_paths(
            vec![
                codex_home.join(SESSIONS_SUBDIR),
                codex_home.join(ARCHIVED_SESSIONS_SUBDIR),
            ],
            /*thread_ids*/ None,
        )
        .await
    }

    /// Scans only unarchived rollouts to locate files that still need to be archived.
    ///
    /// Reference counts exclude archived history and must not be used to decide whether a
    /// rollout can be deleted or compressed.
    pub async fn scan_unarchived(codex_home: &Path) -> io::Result<Self> {
        Self::scan_paths(
            vec![codex_home.join(SESSIONS_SUBDIR)],
            /*thread_ids*/ None,
        )
        .await
    }

    /// Scans unarchived files whose canonical filenames belong to the requested threads.
    ///
    /// Skips unrelated rollout contents, including compressed files. Metadata still determines
    /// ownership among the candidates. Reference counts are partial and must not be used to
    /// decide whether a rollout can be deleted or compressed.
    pub async fn scan_unarchived_threads(
        codex_home: &Path,
        thread_ids: &[ThreadId],
    ) -> io::Result<Self> {
        let thread_ids = thread_ids.iter().copied().collect();
        Self::scan_paths(vec![codex_home.join(SESSIONS_SUBDIR)], Some(&thread_ids)).await
    }

    /// Scans archived files whose canonical filenames belong to the requested threads.
    ///
    /// Metadata still determines ownership among the candidates. Reference counts are partial
    /// and must not be used to decide whether a rollout can be deleted or compressed.
    pub async fn scan_archived_threads(
        codex_home: &Path,
        thread_ids: &[ThreadId],
    ) -> io::Result<Self> {
        let thread_ids = thread_ids.iter().copied().collect();
        Self::scan_paths(
            vec![codex_home.join(ARCHIVED_SESSIONS_SUBDIR)],
            Some(&thread_ids),
        )
        .await
    }

    async fn scan_paths(
        roots: Vec<PathBuf>,
        thread_ids: Option<&HashSet<ThreadId>>,
    ) -> io::Result<Self> {
        let mut rollouts_by_id = HashMap::<RolloutId, IndexedRollout>::new();
        let mut unreadable = HashMap::new();
        let mut conflicting_owners = HashSet::new();
        let mut sessions = HashMap::new();
        // Merge-safety anchor: deletion needs every managed branch, not just the catalog selection.
        for root in roots {
            let mut branches = Vec::new();
            visit_rollout_filenames::<()>(
                &root,
                /*excluded_path*/ None,
                |name| thread_ids.is_none_or(|ids| ids.contains(&name.thread_id())),
                |name, path| {
                    branches.push((name.thread_id(), name.rollout_id(), path));
                    ControlFlow::Continue(())
                },
            )
            .await?;
            for (owner, rollout_id, path) in branches {
                if let Some(existing) = rollouts_by_id.get(&rollout_id) {
                    conflicting_owners.extend([owner, existing.thread_id]);
                }
                if let Some((existing, _)) = unreadable.get(&rollout_id) {
                    conflicting_owners.extend([owner, *existing]);
                }
                let Ok(meta) = crate::read_session_meta_line(&path).await else {
                    unreadable.insert(rollout_id, (owner, path));
                    continue;
                };
                let session = meta.meta.session_id;
                let misplaced = crate::managed_rollout_layout(&root, &path)
                    == Some(crate::ManagedRolloutLayout::Family)
                    && path
                        .ancestors()
                        .nth(3)
                        .and_then(Path::file_name)
                        .and_then(|name| name.to_str())
                        != Some(session.to_string().as_str());
                if owner != meta.meta.id
                    || misplaced
                    || sessions
                        .insert(owner, session)
                        .is_some_and(|previous| previous != session)
                {
                    conflicting_owners.extend([owner, meta.meta.id]);
                }
                rollouts_by_id.entry(rollout_id).or_insert(IndexedRollout {
                    thread_id: meta.meta.id,
                    path,
                    history_base: meta.meta.history_base,
                    attached_to_thread_id: meta
                        .meta
                        .forked_from_id
                        .filter(|_| meta.meta.attached_thread),
                });
            }
        }

        let mut reference_counts_by_rollout = HashMap::new();
        for (rollout_id, rollout) in &rollouts_by_id {
            let Some(history_base) = rollout.history_base else {
                continue;
            };
            if history_base.thread_id == *rollout_id {
                continue;
            }
            *reference_counts_by_rollout
                .entry(history_base.thread_id)
                .or_default() += 1;
        }
        Ok(Self {
            rollouts_by_id,
            reference_counts_by_rollout,
            unreadable,
            conflicting_owners,
        })
    }

    /// Resolve managed deletion targets without applying the reference index's first-copy
    /// preference. A damaged sibling needs independent ownership evidence from the projection.
    pub fn deletion_candidates(
        &self,
        owner: ThreadId,
        projected: &HashSet<RolloutId>,
    ) -> io::Result<Vec<(RolloutId, &Path)>> {
        if self.conflicting_owners.contains(&owner)
            || projected.iter().any(|id| {
                self.rollouts_by_id
                    .get(id)
                    .is_some_and(|entry| entry.thread_id != owner)
                    || self
                        .unreadable
                        .get(id)
                        .is_some_and(|(claimed, _)| *claimed != owner)
            })
        {
            return Err(io::Error::other(format!(
                "conflicting rollout ownership for {owner}"
            )));
        }
        let mut candidates: Vec<_> = self.rollouts_for_thread(owner).collect();
        for (&id, (claimed, path)) in &self.unreadable {
            if *claimed != owner {
                continue;
            }
            if !projected.contains(&id) && (!candidates.is_empty() || !projected.is_empty()) {
                return Err(io::Error::other(format!(
                    "cannot establish ownership of {}",
                    path.display()
                )));
            }
            candidates.push((id, path.as_path()));
        }
        Ok(candidates)
    }

    /// Returns how many other discovered rollouts directly reference `rollout_id`.
    pub fn reference_count(&self, rollout_id: RolloutId) -> usize {
        self.reference_counts_by_rollout
            .get(&rollout_id)
            .copied()
            .unwrap_or_default()
    }

    /// Returns the direct history-base edge for `rollout_id`, if one was discovered.
    pub fn history_base(&self, rollout_id: RolloutId) -> Option<&HistoryPosition> {
        self.rollouts_by_id
            .get(&rollout_id)
            .and_then(|rollout| rollout.history_base.as_ref())
    }

    /// Find an indexed attached child of any candidate parent.
    pub fn attached_child(&self, parent_thread_ids: &[ThreadId]) -> Option<ThreadId> {
        let parents: HashSet<_> = parent_thread_ids.iter().copied().collect();
        self.rollouts_by_id.values().find_map(|rollout| {
            rollout
                .attached_to_thread_id
                .filter(|parent| parents.contains(parent))
                .map(|_| rollout.thread_id)
        })
    }

    /// Returns rollout IDs and paths whose session metadata belongs to `thread_id`.
    pub fn rollouts_for_thread(
        &self,
        thread_id: ThreadId,
    ) -> impl Iterator<Item = (RolloutId, &Path)> {
        self.rollouts_by_id
            .iter()
            .filter(move |(_, rollout)| rollout.thread_id == thread_id)
            .map(|(rollout_id, rollout)| (*rollout_id, rollout.path.as_path()))
    }
}

#[cfg(test)]
#[path = "rollout_reference_index_tests.rs"]
mod tests;
