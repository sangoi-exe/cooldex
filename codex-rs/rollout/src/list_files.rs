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

// Merge-safety anchor: only birth files at YYYY/MM/DD/session/thread/rollout are discovery roots.
pub(crate) const BRANCH_DEPTH: usize = 6;

pub(crate) fn managed_directory(depth: usize, name: &str) -> bool {
    match depth {
        0 => name.len() == 4 && name.bytes().all(|b| b.is_ascii_digit()),
        1 | 2 => name.len() == 2 && name.bytes().all(|b| b.is_ascii_digit()),
        3..=5 => Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name),
        _ => false,
    }
}

pub(crate) fn birth_name(path: &Path) -> Option<RolloutFileName> {
    let name = RolloutFileName::parse(path.file_name()?.to_str()?)?;
    let branch = path.parent()?;
    (branch.file_name()?.to_str()? == name.rollout_id().to_string()
        && branch.parent()?.file_name()?.to_str()? == name.thread_id().to_string())
    .then_some(name)
}

pub(super) async fn collect_sibling_rollout_ids(
    directory: &Path,
    thread_id: ThreadId,
    child_rollout_id: RolloutId,
    first_ancestor_id: RolloutId,
) -> io::Result<HashSet<RolloutId>> {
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
                    && birth_name(&file.path()).is_some_and(|name| name.thread_id() == thread_id)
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
        collect_managed_files(&root, 0, &mut candidates, scan)?;
        Ok(candidates)
    })
    .await
}

fn collect_managed_files(
    directory: &Path,
    depth: usize,
    candidates: &mut Vec<ThreadCandidate>,
    scan: &Scan,
) -> io::Result<()> {
    scan.check_cancelled()?;
    if depth == BRANCH_DEPTH {
        for (name, path) in collect_files(
            directory,
            |_, path| {
                let name = birth_name(path)?;
                let file = compression::RolloutFile::from_path(path.to_path_buf())?;
                Some((name, file.into_path()))
            },
            scan,
        )? {
            scan.check_cancelled()?;
            // Keep unreadable branches in the count: their absence must not elect a sibling.
            let updated_at = crate::active_rollout_path(&path)
                .inspect_err(
                    |err| tracing::warn!(%err, path = %path.display(), "invalid rollout head"),
                )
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
            if candidates.len() == MAX_SCAN_FILES {
                break;
            }
        }
        return Ok(());
    }

    let mut children = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        scan.check_cancelled()?;
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| managed_directory(depth, name))
        {
            children.push(entry.path());
        }
    }
    children.sort_unstable();
    while let Some(child) = children.pop() {
        collect_managed_files(&child, depth + 1, candidates, scan)?;
        if candidates.len() == MAX_SCAN_FILES {
            // A cap within one thread can hide another branch of the final candidate.
            if depth == BRANCH_DEPTH - 1
                && !children.is_empty()
                && let Some(last) = candidates.last_mut()
            {
                last.incomplete_thread = true;
            }
            break;
        }
    }
    Ok(())
}

/// Collects files in a directory and parses them with `parse`.
fn collect_files<T, F>(parent: &Path, mut parse: F, scan: &Scan) -> io::Result<Vec<T>>
where
    F: FnMut(&str, &Path) -> Option<T>,
{
    scan.check_cancelled()?;
    let dir = std::fs::read_dir(parent)?;
    let mut collected: Vec<T> = Vec::new();
    for entry in dir {
        scan.check_cancelled()?;
        let entry = entry?;
        if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false)
            && let Some(s) = entry.file_name().to_str()
            && let Some(v) = parse(s, &entry.path())
        {
            collected.push(v);
        }
    }
    Ok(collected)
}

#[cfg(test)]
#[path = "list_files_tests.rs"]
mod tests;
