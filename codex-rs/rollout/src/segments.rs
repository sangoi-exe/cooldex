//! Physical cuts of a single logical rollout. Only the published head selects a frontier.

use std::fs;
use std::fs::File;
use std::io;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use tempfile::NamedTempFile;

use crate::plain_rollout_path;
use crate::rollout_id_from_path;

#[cfg(test)]
#[path = "segments_tests.rs"]
mod tests;

/// Starts are decoded bytes and raw JSONL lines preceding this part, not record ordinals.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Part {
    pub(crate) number: u64,
    pub(crate) byte_start: u64,
    pub(crate) line_start: u64,
    pub(crate) ordinal_start: Option<u64>,
    pub(crate) window_id: Option<String>,
}

fn branch(anchor: &Path) -> Option<&Path> {
    let parent = anchor.parent()?;
    let id = rollout_id_from_path(anchor)?;
    (parent.file_name()?.to_str()? == id.to_string()).then_some(parent)
}

impl Part {
    pub(crate) fn first() -> Self {
        Self {
            number: 0,
            byte_start: 0,
            line_start: 0,
            ordinal_start: None,
            window_id: None,
        }
    }

    pub(crate) fn head(anchor: &Path) -> io::Result<Self> {
        let Some(branch) = branch(anchor) else {
            return Ok(Self::first());
        };
        let parts = branch.join("parts");
        match parts.symlink_metadata() {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::first()),
            Err(err) => return Err(err),
            Ok(metadata) if !metadata.is_dir() => return Err(invalid("invalid parts directory")),
            Ok(_) => {}
        }
        Self::read(&parts.join("head.json"))
    }

    fn read(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                invalid("missing rollout part metadata")
            } else {
                err
            }
        })?;
        let part: Self = serde_json::from_slice(&bytes)?;
        if part.number == 0 || part.line_start < part.number || part.byte_start < part.line_start {
            return Err(invalid("invalid rollout part start"));
        }
        Ok(part)
    }

    /// Resolve against this snapshot even if the writer has since published another head.
    pub(crate) fn at(&self, anchor: &Path, number: u64) -> io::Result<Self> {
        if number > self.number {
            return Err(invalid("rollout part beyond published head"));
        }
        if number == 0 {
            return Ok(Self::first());
        }
        if number == self.number {
            return Ok(self.clone());
        }
        let path = anchor
            .with_file_name("parts")
            .join(format!("{number}.start.json"));
        let part = Self::read(&path)?;
        if part.number != number || !self.follows(&part) {
            return Err(invalid("inconsistent sealed rollout part start"));
        }
        Ok(part)
    }

    fn follows(&self, previous: &Self) -> bool {
        self.byte_start > previous.byte_start && self.line_start > previous.line_start
    }

    pub(crate) fn path(&self, anchor: &Path) -> PathBuf {
        if self.number == 0 {
            return plain_rollout_path(anchor);
        }
        anchor.with_file_name("parts").join(self.file_name())
    }

    fn file_name(&self) -> String {
        format!("{}.jsonl", self.number)
    }

    fn write(&self, dir: &Path, name: &str) -> io::Result<()> {
        let mut staged = NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut staged, self)?;
        staged.as_file().sync_all()?;
        staged.persist(dir.join(name))?;
        Ok(())
    }
}

/// Returns the plain path of the selected append target without materializing compressed bytes.
pub fn active_rollout_path(anchor: &Path) -> io::Result<PathBuf> {
    Ok(Part::head(anchor)?.path(anchor))
}

/// Caller holds exclusive writer ownership and has synced the previous part. An error after
/// publication requires reopening the branch, never resuming writes through the old handle.
pub(crate) fn publish_part(
    anchor: &Path,
    previous: &Part,
    next: &Part,
    mut staged: NamedTempFile,
) -> io::Result<File> {
    let branch = branch(anchor).ok_or_else(|| invalid("expected a branch rollout anchor"))?;
    if previous.number.checked_add(1) != Some(next.number)
        || !next.follows(previous)
        || next.byte_start < next.line_start
        || Part::head(anchor)? != *previous
    {
        return Err(invalid("invalid rollout part transition"));
    }
    staged.seek(SeekFrom::End(0))?;
    staged.as_file().sync_all()?;
    let parts = branch.join("parts");
    if previous.number == 0 {
        // The first visible parts directory must already contain a usable head.
        let pending = tempfile::tempdir_in(branch)?;
        drop(staged.persist(pending.path().join(next.file_name()))?);
        next.write(pending.path(), "head.json")?;
        sync_dir(pending.path())?;
        fs::rename(pending.path(), &parts)?;
        let _ = pending.keep();
        sync_dir(branch)?;
        let mut file = File::options()
            .read(true)
            .append(true)
            .open(next.path(anchor))?;
        file.seek(SeekFrom::End(0))?;
        return Ok(file);
    }

    // A failed attempt may have left either file behind. Neither is authoritative until
    // the head advances, and a restarted writer may have appended more to the old part.
    let file = staged.persist(next.path(anchor))?;
    previous.write(&parts, &format!("{}.start.json", previous.number))?;
    sync_dir(&parts)?;
    next.write(&parts, "head.json")?;
    sync_dir(&parts)?;
    Ok(file)
}

fn sync_dir(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_dir)?.sync_all()?;
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
