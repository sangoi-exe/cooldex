//! Filesystem candidate collection for rollout listing.
//!
//! Both sort orders need a global view: family placement dates can precede a child's creation.
//! Scans check cancellation between directory entries and candidate metadata lookups.

use codex_protocol::RolloutId;
use codex_protocol::ThreadId;
use std::collections::HashSet;
use std::io;
use std::path::Path;
use time::OffsetDateTime;
use uuid::Uuid;

use super::MAX_SCAN_FILES;
use super::ThreadCandidate;
use super::truncate_to_millis;
use crate::compression;
use crate::rollout_file_name::RolloutFileName;

const MAX_SIBLING_ROLLOUT_IDS: usize = 64;

/// Runs a scan whose worker observes cancellation when its async waiter is dropped.
async fn run_scan<T, F>(read: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&Scan) -> io::Result<T> + Send + 'static,
{
    let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
    let result = tokio::task::spawn_blocking(move || {
        let scan = Scan { stop };
        scan.check_cancelled()?;
        let result = read(&scan);
        scan.check_cancelled()?;
        result
    })
    .await
    .map_err(io::Error::other)?;
    drop(keep_running);
    result
}

struct Scan {
    stop: tokio::sync::oneshot::Sender<()>,
}

impl Scan {
    fn check_cancelled(&self) -> io::Result<()> {
        if self.stop.is_closed() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "rollout scan cancelled",
            ));
        }
        Ok(())
    }
}

const BRANCH_DEPTH: usize = 6;

/// Physical placement of a managed rollout, independent of its history mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManagedRolloutLayout {
    Monolith,
    Family,
}

/// Classifies a birth path relative to the sessions or archived_sessions directory.
/// This is a lexical check; discovery must also verify directory and file types.
pub fn managed_rollout_layout(root: &Path, path: &Path) -> Option<ManagedRolloutLayout> {
    managed_rollout(root, path).map(|(layout, _)| layout)
}

// Merge-safety anchor: old paginated files stay discoverable until writable resume converts them.
// Neither a staged directory nor an individual numbered part is a managed source.
pub(crate) fn managed_rollout(
    root: &Path,
    path: &Path,
) -> Option<(ManagedRolloutLayout, RolloutFileName)> {
    let archived = match root.file_name()?.to_str()? {
        crate::SESSIONS_SUBDIR => false,
        crate::ARCHIVED_SESSIONS_SUBDIR => true,
        _ => return None,
    };
    let relative = path.strip_prefix(root).ok()?;
    let basename = relative.file_name()?.to_str()?;
    let name = RolloutFileName::parse(basename)?;
    if name.render().ok()? != compression::parse_rollout_file_name(basename)? {
        return None;
    }
    let parent = relative.parent()?;
    if archived && parent.as_os_str().is_empty() {
        return Some((ManagedRolloutLayout::Monolith, name));
    }
    let mut dirs = parent.iter();
    let year = dirs.next()?.to_str()?;
    let month = dirs.next()?.to_str()?;
    let day = dirs.next()?.to_str()?;
    if !managed_directory(0, year) || !managed_directory(1, month) || !managed_directory(2, day) {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)?;
    let Some(session) = dirs.next() else {
        return (!archived).then_some((ManagedRolloutLayout::Monolith, name));
    };
    if !managed_directory(3, session.to_str()?)
        || dirs.next()?.to_str()? != name.thread_id().to_string()
        || dirs.next()?.to_str()? != name.rollout_id().to_string()
        || dirs.next().is_some()
    {
        return None;
    }
    Some((ManagedRolloutLayout::Family, name))
}

pub(crate) fn managed_directory(depth: usize, name: &str) -> bool {
    match depth {
        0 => name.len() == 4 && name.bytes().all(|b| b.is_ascii_digit()),
        1 | 2 => name.len() == 2 && name.bytes().all(|b| b.is_ascii_digit()),
        3..=5 => Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name),
        _ => false,
    }
}

pub(super) async fn collect_sibling_rollout_ids(
    root: &Path,
    directory: &Path,
    thread_id: ThreadId,
    child_rollout_id: RolloutId,
    first_ancestor_id: RolloutId,
) -> io::Result<HashSet<RolloutId>> {
    let root = root.to_path_buf();
    let directory = directory.to_path_buf();
    run_scan(move |scan| {
        let mut ids = HashSet::new();
        for entry in std::fs::read_dir(directory)?.take(MAX_SCAN_FILES) {
            scan.check_cancelled()?;
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| RolloutId::from_string(name).ok())
            else {
                continue;
            };
            if id == child_rollout_id {
                continue;
            }
            // Reserve the last slot for the first ancestor until it is found.
            if ids.len() == MAX_SIBLING_ROLLOUT_IDS - 1
                && id != first_ancestor_id
                && !ids.contains(&first_ancestor_id)
            {
                continue;
            }
            for file in std::fs::read_dir(entry.path())? {
                scan.check_cancelled()?;
                let file = file?;
                if file.file_type()?.is_file()
                    && managed_rollout(&root, &file.path()).is_some_and(|(_, name)| {
                        name.thread_id() == thread_id && name.rollout_id() == id
                    })
                {
                    ids.insert(id);
                    break;
                }
            }
            if ids.len() == MAX_SIBLING_ROLLOUT_IDS {
                break;
            }
        }
        Ok(ids)
    })
    .await
}

pub(super) async fn collect_candidates(root: &Path) -> io::Result<Vec<ThreadCandidate>> {
    let root = root.to_path_buf();
    run_scan(move |scan| {
        let mut candidates = Vec::new();
        if collect_managed_files(&root, &root, 0, &mut candidates, scan)? {
            // Unlike a family, a monolith can have a later edit in a different day directory.
            for candidate in &mut candidates {
                scan.check_cancelled()?;
                if managed_rollout_layout(&root, &candidate.path)
                    == Some(ManagedRolloutLayout::Monolith)
                {
                    candidate.incomplete_thread = true;
                }
            }
        }
        Ok(candidates)
    })
    .await
}

/// Returns whether the budget left part of this subtree unvisited.
fn collect_managed_files(
    root: &Path,
    directory: &Path,
    depth: usize,
    candidates: &mut Vec<ThreadCandidate>,
    scan: &Scan,
) -> io::Result<bool> {
    let mut children = Vec::new();
    let truncated = visit_entries(directory, scan, |entry| {
        let kind = entry.file_type()?;
        if kind.is_dir()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| managed_directory(depth, name))
        {
            children.push(entry.path());
        }
        if !kind.is_file() {
            return Ok(false);
        }
        let path = entry.path();
        let Some((_, name)) = managed_rollout(root, &path) else {
            return Ok(false);
        };
        let Some(file) = compression::RolloutFile::from_path(path) else {
            return Ok(false);
        };
        if candidates.len() == MAX_SCAN_FILES {
            return Ok(true);
        }
        let path = file.into_path();
        // Keep unreadable branches in the count: their absence must not elect a sibling.
        let updated_at = crate::active_rollout_path(&path)
            .inspect_err(|err| tracing::warn!(%err, path = %path.display(), "invalid rollout head"))
            .ok()
            .and_then(|active| compression::existing_rollout_with_metadata_sync(&active))
            .and_then(|(_, metadata)| metadata.modified().ok())
            .map(OffsetDateTime::from)
            .and_then(truncate_to_millis);
        candidates.push(ThreadCandidate {
            path,
            id: Uuid::parse_str(&name.thread_id().to_string()).map_err(io::Error::other)?,
            created_at: name.timestamp(),
            updated_at,
            incomplete_thread: false,
        });
        Ok(false)
    })?;
    if truncated {
        return Ok(true);
    }
    children.sort_unstable();
    while let Some(child) = children.pop() {
        if candidates.len() == MAX_SCAN_FILES {
            // A cap within one thread can hide another branch of the final candidate.
            if depth == BRANCH_DEPTH - 1
                && let Some(last) = candidates.last_mut()
            {
                last.incomplete_thread = true;
            }
            return Ok(true);
        }
        if collect_managed_files(root, &child, depth + 1, candidates, scan)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn visit_entries(
    parent: &Path,
    scan: &Scan,
    mut visit: impl FnMut(std::fs::DirEntry) -> io::Result<bool>,
) -> io::Result<bool> {
    scan.check_cancelled()?;
    for entry in std::fs::read_dir(parent)? {
        scan.check_cancelled()?;
        if visit(entry?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
#[path = "list_files_tests.rs"]
mod tests;
