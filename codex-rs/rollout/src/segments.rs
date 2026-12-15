//! Physical cuts of a single logical rollout. Only the published head selects a frontier.

use std::fs;
use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufWriter;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::models::MessagePhase;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use serde::Deserialize;
use serde::Serialize;
use tempfile::NamedTempFile;

use crate::ResponseItemEnvelope;
use crate::RolloutItem;
use crate::plain_rollout_path;
use crate::rollout_id_from_path;

mod staging;

pub use staging::stage_paginated_rollout;
pub use staging::verify_staged_rollout;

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

    /// Validate the representation that append will use before it can materialize or repair it.
    pub(crate) fn append_path(&self, anchor: &Path) -> io::Result<PathBuf> {
        let plain = self.path(anchor);
        if self.number == 0 {
            return Ok(plain);
        }
        let (selected, metadata) = match plain.symlink_metadata() {
            Ok(metadata) => (plain.clone(), metadata),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let compressed = plain.with_extension("jsonl.zst");
                let metadata = compressed.symlink_metadata()?;
                (compressed, metadata)
            }
            Err(err) => return Err(err),
        };
        let branch = branch(anchor).ok_or_else(|| invalid("expected a branch rollout anchor"))?;
        let parts = branch.canonicalize()?.join("parts");
        if !metadata.is_file() || selected.canonicalize()?.parent() != Some(parts.as_path()) {
            return Err(invalid("invalid active rollout part"));
        }
        Ok(plain)
    }

    fn file_name(&self) -> String {
        format!("{}.jsonl", self.number)
    }

    pub(crate) fn write_head(&self, parts_dir: &Path) -> io::Result<()> {
        write_metadata(parts_dir, "head.json", self)
    }
}

/// Candidate positions are local to the sealed bytes: one-based raw line, zero-based byte.
/// Readers apply their own message and marker rules to the original records.
#[derive(Default, Deserialize, PartialEq, Serialize)]
struct MessagePositions {
    users: Vec<(u64, u64)>,
    commentary: Vec<(u64, u64)>,
}

impl MessagePositions {
    fn observe(&mut self, position: (u64, u64), bytes: &[u8]) {
        match crate::parse_rollout_line_bytes(bytes).map(|line| line.item) {
            Ok(RolloutItem::EventMsg(EventMsg::UserMessage(_))) => self.users.push(position),
            Ok(RolloutItem::ResponseItem(ResponseItemEnvelope {
                item: ResponseItem::Message { role, phase, .. },
                ..
            })) => {
                if role == "user" {
                    self.users.push(position);
                } else if role == "assistant" && phase == Some(MessagePhase::Commentary) {
                    self.commentary.push(position);
                }
            }
            Ok(_) => {}
            Err(_) => {
                // Never hide a malformed record from a reader that would otherwise inspect it.
                self.users.push(position);
                self.commentary.push(position);
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SealedStart {
    #[serde(flatten)]
    part: Part,
    messages: MessagePositions,
    #[serde(skip)]
    end_line: u64,
    #[serde(skip)]
    end_byte: u64,
}

impl SealedStart {
    /// Scan exactly one decoded part, counting even blank and rejected raw records.
    pub(crate) fn scan(part: Part, mut reader: impl BufRead) -> io::Result<Self> {
        let mut messages = MessagePositions::default();
        let mut end_line = part.line_start;
        let mut end_byte = part.byte_start;
        let mut line = Vec::new();
        loop {
            line.clear();
            let len = reader.read_until(b'\n', &mut line)?;
            if len == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                return Err(invalid("partial line at sealed rollout boundary"));
            }
            end_line = end_line
                .checked_add(1)
                .ok_or_else(|| invalid("rollout line position overflow"))?;
            messages.observe(
                (end_line - part.line_start, end_byte - part.byte_start),
                &line,
            );
            end_byte = end_byte
                .checked_add(len as u64)
                .ok_or_else(|| invalid("rollout byte position overflow"))?;
        }
        Ok(Self {
            part,
            messages,
            end_line,
            end_byte,
        })
    }

    #[cfg(test)]
    pub(crate) fn scan_plain(anchor: &Path, part: &Part) -> io::Result<Self> {
        let file = File::open(part.path(anchor))?;
        Self::scan(part.clone(), io::BufReader::new(file))
    }

    pub(crate) fn end_line(&self) -> u64 {
        self.end_line
    }

    pub(crate) fn write(&self, parts_dir: &Path) -> io::Result<()> {
        write_metadata(parts_dir, &format!("{}.start.json", self.part.number), self)
    }
}

fn write_metadata(dir: &Path, name: &str, value: &impl Serialize) -> io::Result<()> {
    let mut staged = NamedTempFile::new_in(dir)?;
    {
        let mut writer = BufWriter::new(&mut staged);
        serde_json::to_writer(&mut writer, value)?;
        writer.flush()?;
    }
    staged.as_file().sync_all()?;
    staged.persist(dir.join(name))?;
    Ok(())
}

/// Returns the plain path of the selected append target without materializing compressed bytes.
pub fn active_rollout_path(anchor: &Path) -> io::Result<PathBuf> {
    Ok(Part::head(anchor)?.path(anchor))
}

/// Caller holds exclusive writer ownership and has synced the previous part. An error after
/// publication requires reopening the branch, never resuming writes through the old handle.
pub(crate) fn publish_part(
    anchor: &Path,
    sealed: &SealedStart,
    next: &Part,
    mut staged: NamedTempFile,
) -> io::Result<File> {
    let branch = branch(anchor).ok_or_else(|| invalid("expected a branch rollout anchor"))?;
    let previous = &sealed.part;
    if previous.number.checked_add(1) != Some(next.number)
        || !next.follows(previous)
        || next.byte_start != sealed.end_byte
        || next.line_start != sealed.end_line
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
        sealed.write(pending.path())?;
        next.write_head(pending.path())?;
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
    sealed.write(&parts)?;
    sync_dir(&parts)?;
    next.write_head(&parts)?;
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
