//! Resolve selected command and MCP spans against the same lineage source that supplied the page.

use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;

use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::project_rollout_line;
use codex_protocol::protocol::EventMsg;
use codex_rollout::RolloutItem;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use super::super::ItemSpan;
use super::super::source_item_type;
use super::super::thread_history_error;
use super::stored_updated_at_ordinal;
use crate::ThreadStoreResult;
use crate::local::rollout_lineage::AncestorReads;
use crate::local::rollout_lineage::RolloutLineageSegment;

pub(in crate::local::thread_history) struct HydratedRow {
    pub(in crate::local::thread_history) row: SqliteRow,
    pub(in crate::local::thread_history) payload: Option<Box<ThreadItemPayload>>,
}

pub(in crate::local::thread_history) async fn hydrate(
    reads: &AncestorReads,
    segment: &RolloutLineageSegment,
    rows: Vec<SqliteRow>,
    selected: usize,
) -> ThreadStoreResult<Vec<HydratedRow>> {
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|row| HydratedRow { row, payload: None })
        .collect();
    // The extra row only establishes that another page exists. It must not require source I/O.
    let mut pending = Vec::new();
    for (index, entry) in rows.iter().take(selected).enumerate() {
        if matches!(
            entry.row.try_get::<Option<&str>, _>("item_type")?,
            Some("commandExecution" | "mcpToolCall")
        ) {
            pending.push(index);
        }
    }
    if pending.is_empty() {
        return Ok(rows);
    }
    let segment = segment.clone();
    let reads = reads.clone();
    let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
    let result = tokio::task::spawn_blocking(move || {
        let mut source = reads
            .open(&segment.rollout_path, || stop.is_closed())
            .map_err(thread_history_error)?;
        for index in pending {
            let entry = &mut rows[index];
            entry.payload = Some(Box::new(read_payload(
                &mut source,
                &reads,
                &segment,
                &entry.row,
            )?));
        }
        Ok(rows)
    })
    .await
    .map_err(thread_history_error)?;
    drop(keep_running);
    result
}

fn read_payload(
    source: &mut (impl Read + Seek),
    reads: &AncestorReads,
    segment: &RolloutLineageSegment,
    row: &SqliteRow,
) -> ThreadStoreResult<ThreadItemPayload> {
    let span: ItemSpan =
        serde_json::from_str(row.try_get("item_json")?).map_err(thread_history_error)?;
    let ordinal = stored_updated_at_ordinal(row.try_get("updated_at_ordinal")?)?;
    if span.byte_start >= span.byte_end
        || ordinal < segment.start_ordinal()
        || segment.end.is_some_and(|end| {
            ordinal >= end.end_ordinal_exclusive || span.byte_end > end.end_byte_offset
        })
    {
        return Err(thread_history_error("item span outside admitted rollout"));
    }
    source
        .seek(SeekFrom::Start(span.byte_start))
        .inspect_err(|_| reads.record_failure(&segment.rollout_path))
        .map_err(thread_history_error)?;
    let length = span.byte_end - span.byte_start;
    let mut record = Vec::new();
    let read = BufReader::new(source.take(length))
        .read_until(b'\n', &mut record)
        .inspect_err(|_| reads.record_failure(&segment.rollout_path))
        .map_err(thread_history_error)?;
    if read as u64 != length || !record.ends_with(b"\n") {
        return Err(thread_history_error(
            "incomplete or invalid item record span",
        ));
    }
    let line = codex_rollout::parse_rollout_line_bytes(&record).map_err(thread_history_error)?;
    if line.ordinal != Some(ordinal)
        || !matches!(&line.item, RolloutItem::EventMsg(EventMsg::ItemCompleted(event)) if event.thread_id == segment.owner)
    {
        return Err(thread_history_error(
            "item record does not match rollout source",
        ));
    }
    let mut changes = project_rollout_line(&line).changed_items;
    let change = changes
        .pop()
        .ok_or_else(|| thread_history_error("missing completed item"))?;
    if change.turn_id != row.try_get::<&str, _>("turn_id")?
        || change.item.id() != row.try_get::<&str, _>("item_id")?
        || source_item_type(&change.item.payload) != Some(row.try_get::<&str, _>("item_type")?)
    {
        return Err(thread_history_error(
            "item record does not match projection",
        ));
    }
    Ok(change.item.payload)
}
