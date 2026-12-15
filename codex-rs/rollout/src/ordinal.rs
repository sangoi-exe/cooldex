use std::fs::File;
use std::io;
use std::path::Path;

use codex_protocol::protocol::HistoryPosition;

use crate::RolloutItem;
use crate::reverse_jsonl_scanner::ReverseJsonlScanner;
use crate::reverse_jsonl_scanner::ScanOutcome;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RolloutOrdinalState {
    next: Option<u64>,
}

impl RolloutOrdinalState {
    pub(crate) fn for_new_rollout(history_base: Option<HistoryPosition>) -> Self {
        Self {
            next: Some(history_base.map_or(0, |base| base.end_ordinal_exclusive)),
        }
    }

    pub(crate) fn current(&self) -> io::Result<u64> {
        self.next
            .ok_or_else(|| io::Error::other("paginated rollout record ordinal overflow"))
    }

    pub(crate) fn advance(&mut self) {
        self.next = self.next.and_then(|ordinal| ordinal.checked_add(1));
    }
}

pub(crate) fn ordinal_state_for_rollout(
    file: &mut File,
    path: &Path,
    subagent_history_start_ordinal: Option<u64>,
) -> io::Result<RolloutOrdinalState> {
    let mut scanner = ReverseJsonlScanner::new(file)?;
    let record = loop {
        match scanner.scan_next_rollout_line()? {
            Some(ScanOutcome::Parsed(record)) => break record,
            Some(ScanOutcome::Rejected(_)) => continue,
            None => {
                return Err(io::Error::other(format!(
                    "rollout at {} contains no valid records",
                    path.display()
                )));
            }
        }
    };
    let ordinal = record.ordinal.ok_or_else(|| {
        io::Error::other(format!(
            "final paginated rollout record at {} is missing an ordinal",
            path.display()
        ))
    })?;
    // Child records must start at `subagent_history_start_ordinal`. If initialization died while
    // copying the inherited parent records, resuming would append child records before that
    // boundary.
    if let Some(prefix_end) = subagent_history_start_ordinal.and_then(|start| start.checked_sub(1))
        && ordinal < prefix_end
    {
        return Err(io::Error::other(format!(
            "paginated subagent rollout at {} is incomplete: expected inherited prefix through ordinal {prefix_end}, found final durable ordinal {ordinal}",
            path.display()
        )));
    }
    Ok(RolloutOrdinalState {
        next: ordinal.checked_add(1),
    })
}

// Merge-safety anchor: only the birth part carries the mode and inherited prefix; reverse scanning starts in the active part.
pub(crate) async fn read_subagent_history_start_ordinal(path: &Path) -> io::Result<Option<u64>> {
    let anchor = path.to_path_buf();
    crate::compression::read_rollout_lines(path, move |lines| {
        for line in lines {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let record = crate::parse_rollout_line(line.as_str()).map_err(|error| {
                io::Error::other(format!(
                    "failed to parse first rollout record at {}: {error}",
                    anchor.display()
                ))
            })?;
            let RolloutItem::SessionMeta(session_meta) = record.item else {
                return Err(io::Error::other(format!(
                    "rollout at {} does not start with session metadata",
                    anchor.display()
                )));
            };
            return Ok(session_meta.meta.subagent_history_start_ordinal);
        }
        Err(io::Error::other("empty session file"))
    })
    .await
}
