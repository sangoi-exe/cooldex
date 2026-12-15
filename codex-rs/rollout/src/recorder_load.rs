//! Native rollout admission shared by item-only and positioned replay.

use std::io;
use std::path::Path;

use codex_protocol::ThreadId;
use serde_json::Value;
use tracing::trace;
use tracing::warn;

use super::RolloutRecordSpan;
use super::reject_unknown_thread_history_mode;
use super::strip_legacy_ghost_snapshot_rollout_line;
use crate::RolloutItem;
use crate::RolloutLine;
use crate::compression;

pub(super) async fn load_rollout_items(
    path: &Path,
) -> io::Result<(Vec<RolloutItem>, Option<ThreadId>, usize)> {
    trace!("Resuming rollout from {path:?}");
    compression::read_rollout_lines(path, |reader| {
        admit_records(
            reader.map(|line| line.map(|line| ((), line))),
            |(), line| line.item,
        )
    })
    .await
}

pub(super) async fn load_rollout_items_with_positions(
    path: &Path,
    decoded_byte_limit: Option<u64>,
) -> io::Result<(
    Vec<(RolloutRecordSpan, RolloutItem)>,
    Option<ThreadId>,
    usize,
)> {
    trace!("Resuming rollout from {path:?}");
    compression::read_rollout_records(path, decoded_byte_limit, |reader| {
        admit_records(
            reader.map(|record| {
                record.map(|record| ((record.byte_start, record.byte_end), record.text))
            }),
            |(byte_start, byte_end), line| {
                (
                    RolloutRecordSpan {
                        byte_start,
                        byte_end,
                        ordinal: line.ordinal,
                    },
                    line.item,
                )
            },
        )
    })
    .await
}

fn admit_records<S, T>(
    reader: impl Iterator<Item = io::Result<(S, String)>>,
    mut project: impl FnMut(S, RolloutLine) -> T,
) -> io::Result<(Vec<T>, Option<ThreadId>, usize)> {
    let mut items = Vec::new();
    let mut thread_id: Option<ThreadId> = None;
    let mut parse_errors = 0usize;
    let mut saw_non_empty_line = false;
    for record in reader {
        let (span, line) = record?;
        if line.trim().is_empty() {
            continue;
        }
        saw_non_empty_line = true;
        let mut value: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(e) => {
                warn!("failed to parse line as JSON: {line:?}, error: {e}");
                parse_errors = parse_errors.saturating_add(1);
                continue;
            }
        };
        if strip_legacy_ghost_snapshot_rollout_line(&mut value) {
            trace!("skipping legacy ghost_snapshot rollout line");
            continue;
        }
        // A copied ancestor's metadata must never replace an invalid birth header.
        let is_birth = thread_id.is_none()
            && value.get("type").and_then(Value::as_str) == Some("session_meta");
        if is_birth {
            reject_unknown_thread_history_mode(&value)?;
        }

        let rollout_line = match crate::decode_rollout_line(value) {
            Ok(rollout_line) => rollout_line,
            Err(e) if is_birth => {
                return Err(io::Error::other(format!("invalid session metadata: {e}")));
            }
            Err(e) => {
                trace!("failed to parse rollout line: {e}");
                parse_errors = parse_errors.saturating_add(1);
                continue;
            }
        };

        // Use the FIRST SessionMeta encountered in the file as the canonical
        // thread id and main session information. Keep all items intact.
        if thread_id.is_none()
            && let RolloutItem::SessionMeta(session_meta_line) = &rollout_line.item
        {
            thread_id = Some(session_meta_line.meta.id);
        }
        items.push(project(span, rollout_line));
    }
    if !saw_non_empty_line {
        return Err(io::Error::other("empty session file"));
    }

    tracing::debug!(
        "Resumed rollout with {} items, thread ID: {:?}, parse errors: {}",
        items.len(),
        thread_id,
        parse_errors,
    );
    Ok((items, thread_id, parse_errors))
}

#[cfg(test)]
#[path = "recorder_load_tests.rs"]
mod tests;
