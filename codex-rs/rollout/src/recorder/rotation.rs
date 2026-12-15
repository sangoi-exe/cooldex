//! Publish a complete checkpoint through the recorder's ordinary serialized writer.

use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Seek;

use codex_protocol::protocol::EventMsg;
use tempfile::NamedTempFile;
use tokio::sync::oneshot;
use tokio::task::spawn_blocking;

use super::JsonlWriter;
use super::RolloutAppendResult;
use super::RolloutCmd;
use super::RolloutItem;
use super::RolloutRecorder;
use super::RolloutWriterState;
use crate::segments::Part;
use crate::segments::publish_part;

impl RolloutRecorder {
    /// Seal the active part and durably install the new window before acknowledging it.
    /// Copied checkpoints belong on the ordinary append path.
    pub async fn install_compaction(
        &self,
        items: &[RolloutItem],
    ) -> io::Result<RolloutAppendResult> {
        let [
            RolloutItem::Compacted(marker),
            RolloutItem::WorldState(world),
            RolloutItem::TurnContext(_),
            RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(_)),
        ] = items
        else {
            return Err(io::Error::other(
                "expected a complete compaction checkpoint",
            ));
        };
        if !world.full || marker.window_id.as_deref().is_none_or(str::is_empty) {
            return Err(io::Error::other(
                "expected a window ID and full world state",
            ));
        }
        let (ack, result) = oneshot::channel();
        self.tx
            .send(RolloutCmd::InstallCompaction {
                items: items.to_vec(),
                ack,
            })
            .await
            .map_err(|e| {
                self.writer_task.terminal_failure().unwrap_or_else(|| {
                    io::Error::other(format!("failed to queue compaction checkpoint: {e}"))
                })
            })?;
        result.await.map_err(|e| {
            self.writer_task.terminal_failure().unwrap_or_else(|| {
                io::Error::other(format!("failed waiting for compaction checkpoint: {e}"))
            })
        })?
    }
}

impl Part {
    pub(super) fn end_position(&self, file: &File) -> io::Result<u64> {
        self.byte_start
            .checked_add(file.metadata()?.len())
            .ok_or_else(|| io::Error::other("rollout byte position overflow"))
    }

    // Count the sealed tail once, not on each resume or offline append. Even rejected and
    // blank lines consume raw line positions, so record ordinals cannot supply this count.
    fn end_line(&self, mut file: File) -> io::Result<u64> {
        file.rewind()?;
        let mut reader = BufReader::new(file);
        let mut count = self.line_start;
        loop {
            let bytes = reader.fill_buf()?;
            let len = bytes.len();
            if len == 0 {
                return Ok(count);
            }
            count = count
                .checked_add(memchr::memchr_iter(b'\n', bytes).count() as u64)
                .ok_or_else(|| io::Error::other("rollout line position overflow"))?;
            reader.consume(len);
        }
    }
}

impl RolloutWriterState {
    pub(super) async fn rotate(
        &mut self,
        items: Vec<RolloutItem>,
    ) -> io::Result<RolloutAppendResult> {
        let Some(RolloutItem::Compacted(marker)) = items.first() else {
            return Err(io::Error::other("missing compaction marker"));
        };
        let old = self
            .writer
            .take()
            .ok_or_else(|| io::Error::other("rollout writer is not open"))?;
        let mut ordinal = self.ordinal_state;
        let mut next = Part {
            number: self
                .part
                .number
                .checked_add(1)
                .ok_or_else(|| io::Error::other("rollout part number overflow"))?,
            byte_start: old.position,
            line_start: 0,
            ordinal_start: ordinal.current()?,
            window_id: marker.window_id.clone(),
        };
        let file = old.file.into_std().await;
        let previous = self.part.clone();
        let anchor = self.rollout_path.clone();
        let (line_start, staged, output) = spawn_blocking(move || {
            file.sync_all()?;
            let line_start = previous.end_line(file)?;
            let dir = anchor
                .parent()
                .ok_or_else(|| io::Error::other("missing rollout directory"))?;
            let staged = NamedTempFile::new_in(dir)?;
            let output = staged.reopen()?;
            Ok::<_, io::Error>((line_start, staged, output))
        })
        .await
        .map_err(io::Error::other)??;
        next.line_start = line_start;
        let mut writer = JsonlWriter::new(tokio::fs::File::from_std(output), next.byte_start);
        let mut records = Vec::with_capacity(items.len());
        for item in &items {
            records.push(writer.write_rollout_item(item, ordinal.current()?).await?);
            ordinal.advance();
        }
        let frontier = writer.position;
        drop(writer.file.into_std().await);
        let previous = self.part.clone();
        let anchor = self.rollout_path.clone();
        let (part, file) = spawn_blocking(move || {
            let file = publish_part(&anchor, &previous, &next, staged)?;
            Ok::<_, io::Error>((next, file))
        })
        .await
        .map_err(io::Error::other)??;
        self.part = part;
        self.writer = Some(JsonlWriter::new(tokio::fs::File::from_std(file), frontier));
        self.ordinal_state = ordinal;
        Ok(RolloutAppendResult { records, frontier })
    }
}
