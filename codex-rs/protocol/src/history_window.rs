use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use ts_rs::TS;

use crate::ThreadId;

/// A fixed history cut and the active item slots excluded at that cut.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadHistoryWindow {
    pub checkpoint: Option<ThreadHistoryCheckpoint>,
    pub excluded_items: Vec<ThreadHistoryExcludedItem>,
}

/// The source position immediately after an admitted compaction record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadHistoryCheckpoint {
    pub rollout_id: ThreadId,
    /// Exclusive record end in decoded JSONL bytes, not physical compressed-file bytes.
    pub byte_offset: u64,
    /// Legacy records do not necessarily have an ordinal.
    pub ordinal: Option<u64>,
}

/// One active item born before the fixed history cut.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadHistoryExcludedItem {
    pub rollout_id: ThreadId,
    pub turn_id: String,
    pub item_id: String,
}
