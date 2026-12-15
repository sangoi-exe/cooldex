//! One physical cutover per writable thread. SQLite alone selects a branch. The private
//! operation record survives publication until every matching old file is durably retired.

use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::io;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

use codex_protocol::ThreadId;
use codex_rollout::ARCHIVED_SESSIONS_SUBDIR;
use codex_rollout::ManagedRolloutLayout;
use codex_rollout::RolloutCollection;
use codex_rollout::SESSIONS_SUBDIR;
use codex_rollout::managed_rollout_layout;
use codex_rollout::plain_rollout_path;
use serde::Deserialize;
use serde::Serialize;

use super::LocalThreadStore;
use super::WriterLockGuard;
use super::helpers;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

#[cfg(test)]
#[path = "layout_import_tests.rs"]
mod tests;

#[derive(Serialize, Deserialize)]
struct Operation {
    expected: PathBuf,
    original: PathBuf,
    directory: PathBuf,
    branches: Vec<Branch>,
}

#[derive(Serialize, Deserialize)]
struct Branch {
    source: PathBuf,
    revision: Revision,
    compressed_sibling: Option<Revision>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Revision {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

fn revision(path: &Path) -> io::Result<Option<Revision>> {
    let meta = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Err(invalid(path)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    Ok(Some(Revision {
        len: meta.len(),
        modified: meta.modified()?,
        #[cfg(unix)]
        identity: {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        },
    }))
}

fn invalid(path: &Path) -> io::Error {
    io::Error::other(format!("conflicting rollout layout at {}", path.display()))
}

fn failure(error: impl std::fmt::Display) -> ThreadStoreError {
    ThreadStoreError::Internal {
        message: format!("failed to publish paginated history: {error}"),
    }
}

pub(super) async fn on_resume(
    store: &LocalThreadStore,
    owner: ThreadId,
    requested: &Path,
    path: PathBuf,
    lock: WriterLockGuard,
) -> ThreadStoreResult<PathBuf> {
    let home = tokio::fs::canonicalize(&store.config.codex_home)
        .await
        .map_err(failure)?;
    let marker = codex_rollout::layout_import_marker(&home, owner);
    let recovery = tokio::fs::try_exists(&marker).await.map_err(failure)?;
    let requested = store.config.codex_home.join(requested);
    let mut managed = None;
    for name in [SESSIONS_SUBDIR, ARCHIVED_SESSIONS_SUBDIR] {
        let root = match RolloutCollection::resolve(&store.config.codex_home, name) {
            Ok(root) => root,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(failure(err)),
        };
        // After conversion the catalog stores the physical spelling, even for a linked root.
        // Only the collection root and the plain/compressed spelling may change on resolution.
        let requested_here = managed_rollout_layout(&root.configured, &requested).is_some()
            || root.layout(&requested).is_some();
        if requested_here && root.rollout_key(&requested) != root.rollout_key(&path) {
            return Err(failure(invalid(&requested)));
        }
        if let Some(layout) = root.layout(&path) {
            managed = Some((root, layout));
            if requested_here {
                break;
            }
        }
    }
    let Some((root, layout)) = managed else {
        if recovery {
            return Err(failure(invalid(&path)));
        }
        return Ok(path);
    };
    // An unloaded revert can select a family edit before the first writable resume.
    // A primary family birth cannot be the result of that transition.
    if layout == ManagedRolloutLayout::Family
        && !recovery
        && codex_rollout::rollout_id_from_path(&path) == Some(owner)
    {
        return Ok(path);
    }
    let mut paths = codex_rollout::managed_thread_rollouts(&root.configured, owner)
        .await
        .map_err(failure)?;
    if layout == ManagedRolloutLayout::Family
        && !recovery
        && !paths.iter().any(|candidate| {
            managed_rollout_layout(&root.configured, candidate)
                == Some(ManagedRolloutLayout::Monolith)
        })
    {
        return Ok(path);
    }
    let work = marker.parent().expect("import work directory").to_owned();

    let db = store
        .state_db
        .clone()
        .ok_or(ThreadStoreError::Unsupported {
            operation: "paginated layout publication",
        })?;
    let selected = db
        .find_rollout_path_by_id(
            owner,
            Some(root.configured.ends_with(ARCHIVED_SESSIONS_SUBDIR)),
        )
        .await
        .map_err(failure)?
        .ok_or(ThreadStoreError::ThreadNotFound { thread_id: owner })?;
    let resolved =
        super::read_thread::resolve_requested_rollout_path(store, selected.clone()).await?;
    if resolved != path {
        return Err(failure(invalid(&path)));
    }
    let session = session_id(&path, owner).await?;
    let day = helpers::resolve_family_day(store, session, &path).await?;
    let directory = root
        .target
        .join(day.format("%Y/%m/%d").to_string())
        .join(session.to_string())
        .join(owner.to_string());
    for candidate in &mut paths {
        let suffix = candidate.strip_prefix(&root.configured).map_err(failure)?;
        *candidate = root.target.join(suffix);
    }
    if !paths.contains(&path) {
        return Err(failure(invalid(&path)));
    }
    for candidate in &paths {
        if session_id(candidate, owner).await? != session {
            return Err(failure(invalid(candidate)));
        }
    }

    // A cancelled request must not release writer ownership underneath blocking I/O or
    // an in-flight SQLite update. Each detached job retains the same process lock.
    let stage_lock = lock.clone();
    let staging_work = work.clone();
    let (operation, replacement) = tokio::task::spawn_blocking(move || {
        let _lock = stage_lock;
        let work = staging_work;
        let operation = if recovery {
            serde_json::from_slice::<Operation>(&fs::read(&marker)?)?
        } else {
            Operation::prepare(&root, owner, &work, &directory, &selected, &path, &paths)?
        };
        let destination = operation.validate(&root, owner, &directory, &path, &paths)?;
        // The recorder exposes the plain logical birth even when only its active part
        // materializes. Keep the original SQL spelling solely for the compare-and-swap.
        let replacement = plain_rollout_path(&destination);
        let switched = layout == ManagedRolloutLayout::Family;
        let expected = if switched && !operation.original.starts_with(&directory) {
            &replacement
        } else {
            &operation.expected
        };
        if &selected != expected {
            return Err(invalid(&selected));
        }
        operation.publish(&work, switched, recovery)?;
        Ok::<_, io::Error>((operation, replacement))
    })
    .await
    .map_err(failure)?
    .map_err(failure)?;

    tokio::spawn(async move {
        if layout == ManagedRolloutLayout::Monolith
            && !db
                .replace_rollout_path_if_current(owner, &operation.expected, &replacement)
                .await
                .map_err(failure)?
        {
            return Err(failure(invalid(&operation.expected)));
        }
        tokio::task::spawn_blocking(move || {
            let _lock = lock;
            operation.retire(&work)?;
            Ok::<_, io::Error>(replacement)
        })
        .await
        .map_err(failure)?
        .map_err(failure)
    })
    .await
    .map_err(failure)?
}

async fn session_id(path: &Path, owner: ThreadId) -> ThreadStoreResult<ThreadId> {
    let meta = codex_rollout::read_session_meta_line(path)
        .await
        .map_err(failure)?
        .meta;
    if meta.id != owner || codex_rollout::thread_id_from_rollout_path(path) != Some(owner) {
        return Err(failure(invalid(path)));
    }
    Ok(meta.session_id.into())
}

impl Operation {
    fn prepare(
        root: &RolloutCollection,
        owner: ThreadId,
        work: &Path,
        directory: &Path,
        selected: &Path,
        original: &Path,
        paths: &[PathBuf],
    ) -> io::Result<Self> {
        let selected_edit = original.starts_with(directory);
        if directory.try_exists()? != selected_edit {
            return Err(invalid(directory));
        }
        let mut branches = Vec::new();
        let mut ids = HashSet::new();
        for source in paths {
            let id = codex_rollout::rollout_id_from_path(source).ok_or_else(|| invalid(source))?;
            if !ids.insert(id) {
                return Err(invalid(source));
            }
            if selected_edit && source.starts_with(directory) {
                continue;
            }
            if root.layout(source) != Some(ManagedRolloutLayout::Monolith)
                || directory.join(id.to_string()).try_exists()?
            {
                return Err(invalid(source));
            }
            let compressed_sibling = if source == &plain_rollout_path(source) {
                revision(&source.with_extension("jsonl.zst"))?
            } else {
                None
            };
            branches.push(Branch {
                source: source.clone(),
                revision: revision(source)?.ok_or_else(|| invalid(source))?,
                compressed_sibling,
            });
        }
        let operation = Self {
            expected: selected.to_path_buf(),
            original: original.to_path_buf(),
            directory: directory.to_path_buf(),
            branches,
        };
        // Both publication paths use rename. Refuse a separate volume before reserving
        // the source or writing any private transcript bytes.
        #[cfg(unix)]
        if existing_device(work)? != existing_device(directory)? {
            return Err(io::Error::new(
                io::ErrorKind::CrossesDevices,
                "rollout conversion requires the same filesystem as CODEX_HOME",
            ));
        }
        create_directories(work)?;
        let stage = work.join("staging");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(work, fs::Permissions::from_mode(0o700))?;
        }
        // This reserved scratch never contains a published branch. Before the marker is
        // installed, an interrupted build can only leave an incomplete private copy.
        if stage.try_exists()? {
            fs::remove_dir_all(&stage)?;
        }
        fs::create_dir(&stage)?;
        if let Err(err) = operation.stage(&stage, owner) {
            fs::remove_dir_all(&stage)?;
            return Err(err);
        }
        helpers::rename_branch(&stage.join("operation.tmp"), &work.join("operation.json"))?;
        sync_dir(&stage)?;
        sync_dir(work)?;
        Ok(operation)
    }

    fn stage(&self, stage: &Path, owner: ThreadId) -> io::Result<()> {
        for branch in &self.branches {
            let destination = branch.destination(stage)?;
            fs::create_dir(destination.parent().expect("branch directory"))?;
            if branch.compressed_sibling.is_some() {
                verify_compressed_prefix(&branch.source)?;
            }
            codex_rollout::stage_paginated_rollout(&branch.source, &destination, owner)?;
            branch.check_source(false)?;
        }
        let temporary = stage.join("operation.tmp");
        let file = File::create_new(&temporary)?;
        serde_json::to_writer(&file, self)?;
        file.sync_all()?;
        sync_dir(stage)
    }

    fn validate(
        &self,
        root: &RolloutCollection,
        owner: ThreadId,
        directory: &Path,
        path: &Path,
        paths: &[PathBuf],
    ) -> io::Result<PathBuf> {
        if self.directory != directory {
            return Err(invalid(directory));
        }
        let mut allowed = HashSet::new();
        let mut ids = HashSet::new();
        let selected_edit = self.original.starts_with(directory);
        let mut selected = (selected_edit && self.original == path).then(|| path.to_owned());
        for branch in &self.branches {
            let source = &branch.source;
            let id = codex_rollout::rollout_id_from_path(source).ok_or_else(|| invalid(source))?;
            if root.layout(source) != Some(ManagedRolloutLayout::Monolith)
                || codex_rollout::thread_id_from_rollout_path(source) != Some(owner)
                || !ids.insert(id)
            {
                return Err(invalid(source));
            }
            let destination = branch.destination(directory)?;
            if source == &self.original && (path == source || path == destination) {
                selected = Some(destination.clone());
            }
            allowed.insert(source.clone());
            allowed.insert(destination);
        }
        for candidate in paths {
            if allowed.contains(candidate) {
                continue;
            }
            let existing_edit = selected_edit
                && candidate.starts_with(directory)
                && codex_rollout::rollout_id_from_path(candidate)
                    .is_some_and(|id| !ids.contains(&id));
            if !existing_edit {
                return Err(invalid(candidate));
            }
        }
        selected.ok_or_else(|| invalid(path))
    }

    fn publish(&self, work: &Path, switched: bool, recovery: bool) -> io::Result<()> {
        let stage = work.join("staging");
        let staged = stage.try_exists()?;
        let selected_edit = self.original.starts_with(&self.directory);
        if staged && switched && !selected_edit {
            return Err(invalid(&stage));
        }
        for branch in &self.branches {
            let staged_file = branch.destination(&stage)?;
            let pending = staged && staged_file.try_exists()?;
            let destination = if pending {
                staged_file
            } else {
                branch.destination(&self.directory)?
            };
            if !destination.symlink_metadata()?.is_file() {
                return Err(invalid(&destination));
            }
            if branch.check_source(switched && !pending)? && recovery {
                codex_rollout::verify_staged_rollout(&branch.source, &destination)?;
            }
            if selected_edit && pending {
                // The selected edit already lives here. Publish only missing immutable
                // branch directories, never replace or retarget the existing selection.
                let published = branch.destination(&self.directory)?;
                helpers::rename_branch(
                    destination.parent().expect("staged branch"),
                    published.parent().expect("published branch"),
                )?;
            }
        }
        let family = self.directory.parent().expect("session directory");
        if selected_edit {
            sync_dir(&self.directory)?;
            if staged {
                fs::remove_dir(&stage)?;
            }
        } else if staged {
            create_directories(family)?;
            helpers::rename_branch(&stage, &self.directory)?;
        }
        // Recovery can arrive after rename but before either directory was synced.
        sync_dir(family)?;
        sync_dir(work)?;
        for branch in &self.branches {
            branch.check_source(switched)?;
        }
        Ok(())
    }

    fn retire(&self, work: &Path) -> io::Result<()> {
        for branch in &self.branches {
            if branch.check_source(true)? {
                if branch.compressed_sibling.is_some() {
                    let sibling = branch.source.with_extension("jsonl.zst");
                    if revision(&sibling)?.is_some() {
                        fs::remove_file(sibling)?;
                    }
                }
                fs::remove_file(&branch.source)?;
            }
            sync_dir(branch.source.parent().expect("managed source parent"))?;
        }
        fs::remove_file(work.join("operation.json"))?;
        sync_dir(work)?;
        fs::remove_dir(work)?;
        sync_dir(work.parent().expect("private import root"))
    }
}

#[cfg(unix)]
fn existing_device(mut path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    while !path.try_exists()? {
        path = path.parent().ok_or_else(|| invalid(path))?;
    }
    Ok(path.metadata()?.dev())
}

/// A published operation belongs to resume. Check the private directory before any
/// deletion in the batch, even when the owner's original files are already missing.
pub(super) fn unpublished_work(home: &Path, owner: ThreadId) -> ThreadStoreResult<Option<PathBuf>> {
    let home = home.canonicalize().map_err(failure)?;
    let marker = codex_rollout::layout_import_marker(&home, owner);
    let work = marker.parent().expect("private import directory");
    match work.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(failure(err)),
        Ok(meta) if !meta.is_dir() => return Err(failure(invalid(work))),
        Ok(_) => {}
    }
    if work.canonicalize().map_err(failure)? != work {
        return Err(failure(invalid(work)));
    }
    for entry in work.read_dir().map_err(failure)? {
        let entry = entry.map_err(failure)?;
        if entry.file_name() != "staging" || !entry.file_type().map_err(failure)?.is_dir() {
            return Err(failure(invalid(&entry.path())));
        }
    }
    Ok(Some(work.to_owned()))
}

pub(super) fn discard_unpublished(work: &Path) -> ThreadStoreResult<()> {
    let stage = work.join("staging");
    if stage.try_exists().map_err(failure)? {
        fs::remove_dir_all(&stage).map_err(failure)?;
    }
    fs::remove_dir(work).map_err(failure)?;
    sync_dir(work.parent().expect("private import root")).map_err(failure)
}

impl Branch {
    fn destination(&self, directory: &Path) -> io::Result<PathBuf> {
        let id = codex_rollout::rollout_id_from_path(&self.source)
            .ok_or_else(|| invalid(&self.source))?;
        Ok(directory
            .join(id.to_string())
            .join(self.source.file_name().expect("rollout filename")))
    }

    fn check_source(&self, switched: bool) -> io::Result<bool> {
        let current = revision(&self.source)?;
        let plain = plain_rollout_path(&self.source);
        let sibling = if self.source == plain {
            revision(&plain.with_extension("jsonl.zst"))?
        } else {
            if self.compressed_sibling.is_some() {
                return Err(invalid(&self.source));
            }
            revision(&plain)?
        };
        if switched && current.is_none() && sibling.is_none() {
            return Ok(false);
        }
        if current.as_ref() != Some(&self.revision)
            || (sibling != self.compressed_sibling && !(switched && sibling.is_none()))
        {
            return Err(invalid(&self.source));
        }
        Ok(true)
    }
}

// Plain wins discovery. A hidden compressed copy may predate later appends, but must
// contain the same birth and an exact prefix, never a second history.
fn verify_compressed_prefix(source: &Path) -> io::Result<()> {
    let mut plain = File::open(source)?;
    let mut compressed = zstd::Decoder::new(File::open(source.with_extension("jsonl.zst"))?)?;
    let mut expected = vec![0; 64 * 1024];
    let mut actual = vec![0; expected.len()];
    let mut has_content = false;
    let mut at_boundary = false;
    loop {
        let n = compressed.read(&mut actual)?;
        if n == 0 {
            return if has_content && (at_boundary || plain.read(&mut expected)? == 0) {
                Ok(())
            } else {
                Err(invalid(source))
            };
        }
        plain.read_exact(&mut expected[..n])?;
        if expected[..n] != actual[..n] {
            return Err(invalid(source));
        }
        has_content |= actual[..n].iter().any(|byte| !byte.is_ascii_whitespace());
        at_boundary = actual[n - 1] == b'\n';
    }
}

fn create_directories(path: &Path) -> io::Result<()> {
    if path.try_exists()? {
        if !path.symlink_metadata()?.is_dir() || path.canonicalize()? != path {
            return Err(invalid(path));
        }
        return Ok(());
    }
    let parent = path.parent().ok_or_else(|| invalid(path))?;
    create_directories(parent)?;
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(err)
            if err.kind() == io::ErrorKind::AlreadyExists && path.symlink_metadata()?.is_dir() => {}
        Err(err) => return Err(err),
    }
    sync_dir(parent)
}

fn sync_dir(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_dir)?.sync_all()?;
    Ok(())
}
