//! Private physical conversion. The caller owns the thread lock, recovery and publication.
//! Never reserialize history: existing byte cutoffs and ordinal gaps belong to the source.

use std::fs;
use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::ThreadId;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadHistoryMode;

use super::Part;
use super::SealedStart;
use super::branch;
use super::invalid;
use super::sync_dir;
use crate::RolloutItem;
use crate::compression::access_metadata;
use crate::parse_rollout_line_bytes;
use crate::rollout_file_name::RolloutFileName;

#[cfg(test)]
#[path = "staging_tests.rs"]
mod tests;

/// Stage an exact old physical birth file in an empty, private branch directory.
/// The caller must discard the private directory on error; the source is never modified.
pub fn stage_paginated_rollout(
    source: &Path,
    destination: &Path,
    owner: ThreadId,
) -> io::Result<()> {
    let dir = branch(destination).ok_or_else(|| invalid("expected rollout branch directory"))?;
    if !dir.symlink_metadata()?.is_dir() || dir.read_dir()?.next().transpose()?.is_some() {
        return Err(invalid("expected an empty staging directory"));
    }
    let layout = Layout::inspect(source, destination, Some(owner))?;
    let parts_dir = dir.join("parts");
    if layout.parts.len() > 1 {
        fs::create_dir(&parts_dir)?;
    }
    let original = File::open(source)?;
    let mut input = decoded(source)?;
    for (part, len) in layout.ranges() {
        let path = layout.physical_path(part, destination);
        let mut range = input.by_ref().take(len);
        let mut output = File::create_new(&path)?;
        if layout.compressed {
            let mut encoder = zstd::stream::write::Encoder::new(&mut output, 3)?;
            encoder.set_pledged_src_size(Some(len))?;
            io::copy(&mut range, &mut encoder)?;
            encoder.finish()?;
        } else {
            io::copy(&mut range, &mut output)?;
        }
        if range.limit() != 0 {
            return Err(invalid("rollout shortened during staging"));
        }
        access_metadata::copy(&original, &output)?;
        output.sync_all()?;
    }
    layout.check_parts(destination, |sealed| sealed.write(&parts_dir))?;
    if let Some(head) = layout.parts.last().filter(|part| part.number != 0) {
        head.write_head(&parts_dir)?;
        sync_dir(&parts_dir)?;
    }
    sync_dir(dir)?;
    layout.verify(source, destination)
}

/// Recheck a privately staged or interrupted conversion against its exact original file.
pub fn verify_staged_rollout(source: &Path, destination: &Path) -> io::Result<()> {
    let layout = Layout::inspect(source, destination, None)?;
    layout.check_parts(destination, |_| Ok(()))?;
    layout.verify(source, destination)
}

/// Only part boundaries survive the scan, not the contents of the checkpoint or other rows.
struct Layout {
    parts: Vec<Part>,
    len: u64,
    compressed: bool,
}

impl Layout {
    fn inspect(source: &Path, destination: &Path, owner: Option<ThreadId>) -> io::Result<Self> {
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(RolloutFileName::parse)
            .ok_or_else(|| invalid("invalid source rollout name"))?;
        let plain = crate::plain_rollout_path(source);
        let canonical = name.render().map_err(io::Error::other)?;
        if plain.file_name() != Some(canonical.as_ref())
            || source.file_name() != destination.file_name()
            || branch(destination).is_none()
            || owner.is_some_and(|id| id != name.thread_id())
            || !source.symlink_metadata()?.is_file()
        {
            return Err(invalid("invalid rollout staging identity"));
        }
        Self::scan(source, name.thread_id(), source != plain)
    }

    fn scan(source: &Path, owner: ThreadId, compressed: bool) -> io::Result<Self> {
        let mut reader = BufReader::new(decoded(source)?);
        let mut line = Vec::new();
        let mut len = 0_u64;
        let mut lines = 0_u64;
        let mut local_start = None;
        let mut parts = vec![Part::first()];
        let mut pending: Option<Part> = None;
        loop {
            line.clear();
            let size = reader.read_until(b'\n', &mut line)?;
            if size == 0 {
                break;
            }
            let byte_start = len;
            let line_start = lines;
            len = len
                .checked_add(size as u64)
                .ok_or_else(|| invalid("rollout byte overflow"))?;
            lines = lines
                .checked_add(1)
                .ok_or_else(|| invalid("rollout line overflow"))?;
            let Some(start) = local_start else {
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                local_start = Some(first_local_ordinal(&line, owner)?);
                continue;
            };
            let Ok(record) = parse_rollout_line_bytes(&line) else {
                pending = None;
                continue;
            };
            let Some(ordinal) = record.ordinal.filter(|ordinal| *ordinal >= start) else {
                pending = None;
                continue;
            };
            if let RolloutItem::Compacted(marker) = record.item {
                // Installation evidence is the entire adjacent bundle, not a copied marker.
                if marker
                    .resume_metadata
                    .as_ref()
                    .and_then(|meta| meta.dynamic_tools.as_ref())
                    .is_some_and(|tools| tools.thread_id != owner)
                {
                    pending = None;
                    continue;
                }
                pending = marker.window_id.filter(|id| !id.is_empty()).map(|id| Part {
                    number: parts.len() as u64,
                    byte_start,
                    line_start,
                    ordinal_start: Some(ordinal),
                    window_id: Some(id),
                });
                continue;
            }
            let Some(candidate) = pending.take() else {
                continue;
            };
            let step = line_start - candidate.line_start;
            if candidate
                .ordinal_start
                .and_then(|first| first.checked_add(step))
                != Some(ordinal)
            {
                continue;
            }
            match (step, record.item) {
                (1, RolloutItem::WorldState(world)) if world.full => pending = Some(candidate),
                (2, RolloutItem::TurnContext(_)) => pending = Some(candidate),
                (3, RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(settings)))
                    if settings.thread_id == Some(owner) =>
                {
                    parts.push(candidate)
                }
                _ => {}
            }
        }
        if local_start.is_none() {
            return Err(invalid("missing rollout birth"));
        }
        Ok(Self {
            parts,
            len,
            compressed,
        })
    }

    fn ranges(&self) -> impl Iterator<Item = (&Part, u64)> {
        self.parts.iter().enumerate().map(|(index, part)| {
            let end = self
                .parts
                .get(index + 1)
                .map_or(self.len, |next| next.byte_start);
            (part, end - part.byte_start)
        })
    }

    fn physical_path(&self, part: &Part, destination: &Path) -> PathBuf {
        let path = part.path(destination);
        if self.compressed {
            path.with_extension("jsonl.zst")
        } else {
            path
        }
    }

    // A logical reader stops at each declared boundary and cannot see extra sealed bytes.
    // Check the entire physical span and its sparse locations before trusting that view.
    fn check_parts(
        &self,
        destination: &Path,
        on_sealed: impl Fn(&SealedStart) -> io::Result<()>,
    ) -> io::Result<()> {
        for (index, (part, len)) in self.ranges().enumerate() {
            let path = self.physical_path(part, destination);
            let metadata = path.symlink_metadata()?;
            if !metadata.is_file() || self.compressed && part.path(destination).try_exists()? {
                return Err(invalid("invalid staged rollout representation"));
            }
            if let Some(next) = self.parts.get(index + 1) {
                let sealed = SealedStart::scan(part.clone(), BufReader::new(decoded(&path)?))?;
                if sealed.end_byte != next.byte_start || sealed.end_line() != next.line_start {
                    return Err(invalid("staged rollout cut does not match source"));
                }
                on_sealed(&sealed)?;
                let start = destination
                    .with_file_name("parts")
                    .join(format!("{}.start.json", part.number));
                let stored: SealedStart = serde_json::from_slice(&fs::read(start)?)?;
                if &stored.part != part || stored.messages != sealed.messages {
                    return Err(invalid("staged rollout start mismatch"));
                }
                continue;
            }
            let actual = if self.compressed {
                io::copy(&mut decoded(&path)?, &mut io::sink())?
            } else {
                metadata.len()
            };
            if actual != len {
                return Err(invalid("staged rollout physical length mismatch"));
            }
        }
        Ok(())
    }

    fn verify(&self, source: &Path, destination: &Path) -> io::Result<()> {
        let head = Part::head(destination)?;
        if self.parts.last() != Some(&head) {
            return Err(invalid("staged rollout head mismatch"));
        }
        let mut staged: Box<dyn Read + '_> =
            match crate::seekable_reader::open_segmented_stream(destination)? {
                Some(stream) => Box::new(stream),
                None => Box::new(crate::open_rollout_seekable_reader(destination, || false)?),
            };
        let mut input = decoded(source)?;
        let mut expected = vec![0; 64 * 1024];
        let mut actual = vec![0; expected.len()];
        loop {
            let n = input.read(&mut expected)?;
            if n == 0 {
                return if staged.read(&mut actual)? == 0 {
                    Ok(())
                } else {
                    Err(invalid("staged rollout outlasts source"))
                };
            }
            staged.read_exact(&mut actual[..n])?;
            if expected[..n] != actual[..n] {
                return Err(invalid("staged rollout bytes differ from source"));
            }
        }
    }
}

fn first_local_ordinal(line: &[u8], owner: ThreadId) -> io::Result<u64> {
    let record = parse_rollout_line_bytes(line)?;
    let RolloutItem::SessionMeta(header) = record.item else {
        return Err(invalid("rollout does not start with session metadata"));
    };
    let meta = header.meta;
    let first = meta
        .history_base
        .map_or(0, |base| base.end_ordinal_exclusive);
    if meta.id != owner
        || meta.history_mode != ThreadHistoryMode::Paginated
        || record.ordinal != Some(first)
    {
        return Err(invalid("invalid paginated rollout birth"));
    }
    Ok(meta
        .subagent_history_start_ordinal
        .map_or(first, |start| start.max(first)))
}

/// Open exactly the physical input chosen under the writer lock, not a preferred sibling.
fn decoded(path: &Path) -> io::Result<Box<dyn Read>> {
    let file = File::open(path)?;
    if path.extension().is_some_and(|ext| ext == "zst") {
        Ok(Box::new(zstd::stream::read::Decoder::new(file)?))
    } else {
        Ok(Box::new(file))
    }
}
