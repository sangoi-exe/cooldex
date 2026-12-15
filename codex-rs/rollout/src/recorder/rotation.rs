//! Publish a complete checkpoint through the recorder's ordinary serialized writer.

use std::fs::File;
use std::io;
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
use crate::segments::SealedStart;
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
            ordinal_start: Some(ordinal.current()?),
            window_id: marker.window_id.clone(),
        };
        let mut file = old.file.into_std().await;
        let previous = self.part.clone();
        let anchor = self.rollout_path.clone();
        let (sealed, staged, output) = spawn_blocking(move || {
            file.sync_all()?;
            file.rewind()?;
            let sealed = SealedStart::scan(previous, BufReader::new(file))?;
            let dir = anchor
                .parent()
                .ok_or_else(|| io::Error::other("missing rollout directory"))?;
            let staged = NamedTempFile::new_in(dir)?;
            let output = staged.reopen()?;
            Ok::<_, io::Error>((sealed, staged, output))
        })
        .await
        .map_err(io::Error::other)??;
        next.line_start = sealed.end_line();
        let mut writer = JsonlWriter::new(tokio::fs::File::from_std(output), next.byte_start);
        let mut records = Vec::with_capacity(items.len());
        for item in &items {
            records.push(writer.write_rollout_item(item, ordinal.current()?).await?);
            ordinal.advance();
        }
        let frontier = writer.position;
        drop(writer.file.into_std().await);
        let anchor = self.rollout_path.clone();
        let (part, file) = spawn_blocking(move || {
            let file = publish_part(&anchor, &sealed, &next, staged)?;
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
