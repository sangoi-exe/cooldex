//! Finite Recall walks the same frozen source ranges as complete history, newest first.

use std::io;
use std::num::NonZeroUsize;

use codex_rollout::ReverseJsonlScanner;
use codex_rollout::RolloutItem;
use codex_rollout::ScanOutcome;

use super::RolloutLineage;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

impl RolloutLineage {
    pub(in crate::local) async fn load_recall_items(
        self,
        count: NonZeroUsize,
    ) -> ThreadStoreResult<Vec<RolloutItem>> {
        let thread_id = self.requested_thread_id;
        let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
        let result = tokio::task::spawn_blocking(move || {
            self.scan_closed_intervals(count, || stop.is_closed())
        })
        .await
        .map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to join Recall scan: {err}"),
        })?;
        drop(keep_running);
        result.map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to load Recall intervals for thread {thread_id}: {err}"),
        })
    }

    fn scan_closed_intervals(
        &self,
        count: NonZeroUsize,
        is_cancelled: impl Fn() -> bool,
    ) -> io::Result<Vec<RolloutItem>> {
        let mut items = Vec::new();
        let mut closed = 0;
        'segments: for segment in self.segments().iter().rev() {
            let file = self.reads.open(&segment.rollout_path, &is_cancelled)?;
            let mut scanner = match segment.end {
                Some(end) => ReverseJsonlScanner::new_at(file, end.end_byte_offset)?,
                None => ReverseJsonlScanner::new(file)?,
            };
            while let Some(outcome) = scanner.scan_next_rollout_line()? {
                let line = match outcome {
                    ScanOutcome::Parsed(line) => line,
                    ScanOutcome::Rejected(err) => return Err(io::Error::other(err)),
                };
                let Some(ordinal) = segment.history_ordinal(&line)? else {
                    continue;
                };
                if ordinal < segment.start_ordinal()
                    || segment.end_ordinal().is_some_and(|end| ordinal >= end)
                {
                    continue;
                }
                // The newest marker closes the last requested interval. The marker immediately
                // before the oldest requested interval belongs to the unrequested prefix.
                if matches!(line.item, RolloutItem::Compacted(_)) {
                    if closed == count.get() {
                        break 'segments;
                    }
                    closed += 1;
                }
                if closed > 0 {
                    items.push(line.item);
                }
            }
        }
        items.reverse();
        Ok(items)
    }
}
