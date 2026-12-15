use codex_app_server_protocol::ThreadHistoryChangeSet;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::TurnStatus;
use codex_protocol::ThreadId;
use codex_protocol::models::MessagePhase;
use codex_protocol::realtime::RealtimeItem;
use codex_state::SqlitePoolWriteExt;
use serde::Deserialize;
use serde::Serialize;
use tracing::warn;

use super::LocalThreadStore;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

mod read;
mod realtime;
mod search;
mod segment_paging;
mod turn_lookup;

pub(super) use read::list_items;
pub(super) use read::list_turns;
pub(super) use realtime::list_timeline;
pub(super) use search::search_thread_occurrences;
pub(super) use turn_lookup::find_source_turn;
pub(super) use turn_lookup::find_visible_turn;

/// A valid complete rollout line with its absolute byte span in durable JSONL.
///
/// `start_byte_offset..end_byte_offset` includes the terminating newline.
pub(super) struct ProjectedRolloutLine {
    pub ordinal: u64,
    pub start_byte_offset: u64,
    pub end_byte_offset: u64,
    pub fallback_created_at_ms: Option<i64>,
    pub changes: ThreadHistoryChangeSet,
    pub realtime_item: Option<RealtimeItem>,
    pub is_compacted: bool,
}

/// One ordered update to apply while advancing a rollout projection checkpoint.
///
/// Skipped ordinal ranges keep the byte and ordinal checkpoints describing the same durable
/// prefix even when a complete rollout line cannot be projected.
pub(super) enum RolloutProjectionStep {
    Line(Box<ProjectedRolloutLine>),
    SkippedOrdinalRange {
        start_ordinal: u64,
        end_ordinal_exclusive: u64,
    },
}

/// Absolute decoded range of a completed item, including the record's newline.
#[derive(Serialize, Deserialize)]
pub(super) struct ItemSpan {
    pub(super) byte_start: u64,
    pub(super) byte_end: u64,
}

fn source_item_type(payload: &ThreadItemPayload) -> Option<&'static str> {
    match payload {
        ThreadItemPayload::CommandExecution { .. } => Some("commandExecution"),
        ThreadItemPayload::McpToolCall { .. } => Some("mcpToolCall"),
        _ => None,
    }
}

pub(super) struct RolloutProjectionState {
    pub next_byte_offset: u64,
    pub next_ordinal: u64,
}

/// A latest compact and the complete source prefix checked after it. Without a compact,
/// the checked prefix is known to contain none from the beginning of this rollout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CompactionProof {
    pub latest: Option<(u64, u64)>,
    pub checked_through: u64,
    pub next_ordinal: u64,
}

impl CompactionProof {
    fn from_columns(
        ordinal: Option<i64>,
        end: Option<i64>,
        checked: Option<i64>,
        next: Option<i64>,
    ) -> Option<Self> {
        let checked_through = u64::try_from(checked?).ok()?;
        let next_ordinal = u64::try_from(next?).ok()?;
        let latest = match (ordinal, end) {
            (None, None) => None,
            (Some(ordinal), Some(end)) => {
                let ordinal = u64::try_from(ordinal).ok()?;
                let end = u64::try_from(end).ok()?;
                if ordinal >= next_ordinal || end > checked_through {
                    return None;
                }
                Some((ordinal, end))
            }
            _ => return None,
        };
        Some(Self {
            latest,
            checked_through,
            next_ordinal,
        })
    }
}

type ProjectionColumns = (i64, i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>);

#[derive(Clone, Copy)]
pub(super) struct CompactionSnapshot {
    columns: ProjectionColumns,
    pub proof: Option<CompactionProof>,
}

pub(super) async fn compaction_snapshot(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<Option<CompactionSnapshot>> {
    if store.state_db.is_none() {
        return Ok(None);
    }
    let path = store.config.sqlite.thread_history_db_path();
    if !tokio::fs::try_exists(path)
        .await
        .map_err(thread_history_error)?
    {
        return Ok(None);
    }
    let pool = store.thread_history_db().await?;
    let columns = sqlx::query_as::<_, ProjectionColumns>(
        "SELECT next_rollout_byte_offset, next_rollout_ordinal, latest_compaction_ordinal, latest_compaction_end_byte_offset, compaction_checked_through_byte_offset, compaction_next_ordinal FROM thread_history_projection_state WHERE thread_id = ? AND next_rollout_byte_offset != 0",
    )
    .bind(thread_id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(thread_history_error)?;
    Ok(columns.map(|columns| CompactionSnapshot {
        proof: CompactionProof::from_columns(columns.2, columns.3, columns.4, columns.5),
        columns,
    }))
}

pub(super) async fn publish_compaction_proof(
    store: &LocalThreadStore,
    thread_id: ThreadId,
    snapshot: CompactionSnapshot,
    proof: CompactionProof,
) -> ThreadStoreResult<()> {
    if snapshot.proof.is_some_and(|old| {
        old.checked_through > proof.checked_through
            || old.next_ordinal > proof.next_ordinal
            || match (old.latest, proof.latest) {
                (Some(_), None) => true,
                (Some(old), Some(new)) => {
                    old.0 > new.0 || (old.0 == new.0 && old.1 != new.1) || old.1 > new.1
                }
                (None, Some(new)) => new.1 <= old.checked_through,
                (None, None) => false,
            }
    }) {
        return Ok(());
    }
    // A read can observe a rollout ordinal that SQLite cannot represent. The lookup remains
    // valid even when its optional projection certificate cannot be stored.
    let (Ok(checked), Ok(next)) = (
        i64::try_from(proof.checked_through),
        i64::try_from(proof.next_ordinal),
    ) else {
        return Ok(());
    };
    let (latest_ordinal, latest_end) = if let Some((ordinal, end)) = proof.latest {
        let (Ok(ordinal), Ok(end)) = (i64::try_from(ordinal), i64::try_from(end)) else {
            return Ok(());
        };
        (Some(ordinal), Some(end))
    } else {
        (None, None)
    };
    let pool = store.thread_history_db().await?;
    // Merge-safety anchor: a proven checkpoint survives certificate publication failures, but projection reads still fail normally.
    let mut transaction = match pool.begin_immediate().await {
        Ok(transaction) => transaction,
        Err(error) => {
            warn!(%thread_id, %error, "failed to publish compaction certificate");
            return Ok(());
        }
    };
    let current = sqlx::query_as::<_, ProjectionColumns>(
        "SELECT next_rollout_byte_offset, next_rollout_ordinal, latest_compaction_ordinal, latest_compaction_end_byte_offset, compaction_checked_through_byte_offset, compaction_next_ordinal FROM thread_history_projection_state WHERE thread_id = ?",
    )
    .bind(thread_id.to_string())
    .fetch_optional(&mut *transaction)
    .await
    .map_err(thread_history_error)?;
    let publication = async {
        if current == Some(snapshot.columns) {
            sqlx::query(
                "UPDATE thread_history_projection_state SET latest_compaction_ordinal = ?, latest_compaction_end_byte_offset = ?, compaction_checked_through_byte_offset = ?, compaction_next_ordinal = ? WHERE thread_id = ?",
            )
            .bind(latest_ordinal)
            .bind(latest_end)
            .bind(checked)
            .bind(next)
            .bind(thread_id.to_string())
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await
    }
    .await;
    if let Err(error) = publication {
        warn!(%thread_id, %error, "failed to publish compaction certificate");
    }
    Ok(())
}

pub(super) async fn projection_state(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<Option<RolloutProjectionState>> {
    if store.state_db.is_none() {
        return Ok(None);
    }
    let db_path = store.config.sqlite.thread_history_db_path();
    if !tokio::fs::try_exists(db_path.as_path())
        .await
        .map_err(thread_history_error)?
    {
        return Ok(None);
    }

    let pool = store.thread_history_db().await?;
    let state = sqlx::query_as::<_, (i64, i64)>(
        r#"
SELECT next_rollout_byte_offset, next_rollout_ordinal
FROM thread_history_projection_state
WHERE thread_id = ? AND next_rollout_byte_offset != 0
        "#,
    )
    .bind(thread_id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(thread_history_error)?;
    state
        .map(|(next_byte_offset, next_ordinal)| {
            Ok(RolloutProjectionState {
                next_byte_offset: u64::try_from(next_byte_offset).map_err(|_| {
                    ThreadStoreError::Internal {
                        message: format!(
                            "thread history projection for {thread_id} has a negative byte offset"
                        ),
                    }
                })?,
                next_ordinal: u64::try_from(next_ordinal).map_err(|_| {
                    ThreadStoreError::Internal {
                        message: format!(
                            "thread history projection for {thread_id} has a negative ordinal"
                        ),
                    }
                })?,
            })
        })
        .transpose()
}

pub(super) async fn apply_projection(
    store: &LocalThreadStore,
    rollout_id: ThreadId,
    owner: ThreadId,
    start_offset: u64,
    next_offset: u64,
    initial_ordinal: u64,
    projections: Vec<RolloutProjectionStep>,
) -> ThreadStoreResult<()> {
    let pool = store.thread_history_db().await?;
    // Write the projected rows and advance the JSONL offset and ordinal in one transaction. If
    // SQLite fails, it stays behind the durable rollout instead of claiming data it did not
    // materialize.
    let mut transaction = pool.begin_immediate().await.map_err(thread_history_error)?;
    let thread_id = rollout_id.to_string();
    let projection_state =
        sqlx::query_as::<_, (i64, i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>)>(
            r#"
SELECT next_rollout_byte_offset, next_rollout_ordinal,
       latest_compaction_ordinal, latest_compaction_end_byte_offset,
       compaction_checked_through_byte_offset, compaction_next_ordinal
FROM thread_history_projection_state
WHERE thread_id = ?
        "#,
        )
        .bind(thread_id.as_str())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(thread_history_error)?;
    let initial_ordinal = sqlite_integer(initial_ordinal, "rollout ordinal")?;
    // Merge-safety anchor: migration invalidates progress, not ownership. Replace stale rows with the first batch at the source's inherited ordinal in this same transaction.
    let projection_state = match projection_state {
        Some((0, ..)) => {
            clear_projection_rows(&mut transaction, &thread_id).await?;
            None
        }
        state => state,
    };
    let (expected_offset, mut next_ordinal, mut proof) = match projection_state {
        Some((offset, ordinal, compact_ordinal, compact_end, checked, next)) => (
            offset,
            ordinal,
            CompactionProof::from_columns(compact_ordinal, compact_end, checked, next),
        ),
        None => (
            0,
            initial_ordinal,
            Some(CompactionProof {
                latest: None,
                checked_through: 0,
                next_ordinal: u64::try_from(initial_ordinal).expect("nonnegative initial ordinal"),
            }),
        ),
    };
    let start_offset = sqlite_integer(start_offset, "rollout byte offset")?;
    if expected_offset != start_offset {
        return Err(ThreadStoreError::Internal {
            message: format!("thread history projection for {thread_id} is behind durable rollout"),
        });
    }

    // Merge-safety anchor: compaction proof advances with admitted batches, not an older writer's general projection progress.
    let contiguous = proof.is_some_and(|proof| {
        i64::try_from(proof.checked_through).ok() == Some(start_offset)
            && i64::try_from(proof.next_ordinal).ok() == Some(next_ordinal)
    });
    let mut batch_latest = None;
    for projection in projections {
        match projection {
            RolloutProjectionStep::Line(projection) => {
                let ordinal = sqlite_integer(projection.ordinal, "rollout ordinal")?;
                if ordinal != next_ordinal {
                    return Err(ThreadStoreError::Internal {
                        message: format!(
                            "thread history projection for {thread_id} expected ordinal {next_ordinal}, got {ordinal}"
                        ),
                    });
                }
                if projection.is_compacted {
                    batch_latest = Some((projection.ordinal, projection.end_byte_offset));
                }
                apply_change_set(
                    &mut transaction,
                    thread_id.as_str(),
                    ordinal,
                    ItemSpan {
                        byte_start: projection.start_byte_offset,
                        byte_end: projection.end_byte_offset,
                    },
                    projection.fallback_created_at_ms,
                    projection.changes,
                )
                .await?;
                if let Some(item) = projection.realtime_item {
                    let item_json = serde_json::to_string(&item).map_err(thread_history_error)?;
                    sqlx::query(
                        r#"
INSERT INTO thread_realtime_items (
    thread_id,
    item_id,
    rollout_ordinal,
    created_at_ms,
    item_type,
    item_json
) VALUES (?, ?, ?, ?, json_extract(?, '$.type'), ?)
ON CONFLICT(thread_id, item_id) DO NOTHING
                        "#,
                    )
                    .bind(thread_id.as_str())
                    .bind(item.id.as_str())
                    .bind(ordinal)
                    .bind(projection.fallback_created_at_ms.ok_or_else(|| {
                        ThreadStoreError::Internal {
                            message: "realtime rollout item is missing its timestamp".to_string(),
                        }
                    })?)
                    .bind(item_json.as_str())
                    .bind(item_json.as_str())
                    .execute(&mut *transaction)
                    .await
                    .map_err(thread_history_error)?;
                }
                next_ordinal =
                    next_ordinal
                        .checked_add(1)
                        .ok_or_else(|| ThreadStoreError::Internal {
                            message: "rollout ordinal exceeds SQLite integer range".to_string(),
                        })?;
            }
            RolloutProjectionStep::SkippedOrdinalRange {
                start_ordinal,
                end_ordinal_exclusive,
            } => {
                let start_ordinal = sqlite_integer(start_ordinal, "rollout ordinal")?;
                if start_ordinal != next_ordinal {
                    return Err(ThreadStoreError::Internal {
                        message: format!(
                            "thread history projection for {thread_id} expected ordinal {next_ordinal}, got {start_ordinal}"
                        ),
                    });
                }
                let end_ordinal_exclusive =
                    sqlite_integer(end_ordinal_exclusive, "rollout ordinal")?;
                if end_ordinal_exclusive <= start_ordinal {
                    return Err(ThreadStoreError::Internal {
                        message: format!(
                            "thread history projection for {thread_id} has an empty skipped ordinal range"
                        ),
                    });
                }
                next_ordinal = end_ordinal_exclusive;
            }
        }
    }

    let next_offset_i64 = sqlite_integer(next_offset, "rollout byte offset")?;
    let next_ordinal_u64 = u64::try_from(next_ordinal).map_err(|_| ThreadStoreError::Internal {
        message: format!("thread history projection for {thread_id} has a negative ordinal"),
    })?;
    if contiguous {
        let current = proof.as_mut().expect("contiguous proof exists");
        current.latest = batch_latest.or(current.latest);
        current.checked_through = next_offset;
        current.next_ordinal = next_ordinal_u64;
    } else if let Some(latest) = batch_latest
        && proof.is_none_or(|current| {
            latest.1 > current.checked_through
                && latest.0 >= current.next_ordinal
                && current.latest.is_none_or(|old| latest.0 > old.0)
        })
    {
        // A newly admitted compact establishes the latest answer even across an old-writer gap.
        proof = Some(CompactionProof {
            latest: Some(latest),
            checked_through: next_offset,
            next_ordinal: next_ordinal_u64,
        });
    }
    let (latest_ordinal, latest_end, checked, proof_next) = match proof {
        Some(proof) => (
            proof
                .latest
                .map(|latest| sqlite_integer(latest.0, "rollout ordinal"))
                .transpose()?,
            proof
                .latest
                .map(|latest| sqlite_integer(latest.1, "rollout byte offset"))
                .transpose()?,
            Some(sqlite_integer(
                proof.checked_through,
                "rollout byte offset",
            )?),
            Some(sqlite_integer(proof.next_ordinal, "rollout ordinal")?),
        ),
        None => (None, None, None, None),
    };

    // Merge-safety anchor: the logical owner authorizes deletion, even if a replacement rollout's file disappears. Never transfer that authority to another thread.
    let result = sqlx::query(
        r#"
INSERT INTO thread_history_projection_state (
    thread_id,
    owner_thread_id,
    next_rollout_byte_offset,
    next_rollout_ordinal,
    latest_compaction_ordinal,
    latest_compaction_end_byte_offset,
    compaction_checked_through_byte_offset,
    compaction_next_ordinal
) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
ON CONFLICT(thread_id) DO UPDATE SET
    owner_thread_id = excluded.owner_thread_id,
    next_rollout_byte_offset = excluded.next_rollout_byte_offset,
    next_rollout_ordinal = excluded.next_rollout_ordinal,
    latest_compaction_ordinal = excluded.latest_compaction_ordinal,
    latest_compaction_end_byte_offset = excluded.latest_compaction_end_byte_offset,
    compaction_checked_through_byte_offset = excluded.compaction_checked_through_byte_offset,
    compaction_next_ordinal = excluded.compaction_next_ordinal
WHERE thread_history_projection_state.owner_thread_id IS NULL
   OR thread_history_projection_state.owner_thread_id = excluded.owner_thread_id
        "#,
    )
    .bind(thread_id.as_str())
    .bind(owner.to_string())
    .bind(next_offset_i64)
    .bind(next_ordinal)
    .bind(latest_ordinal)
    .bind(latest_end)
    .bind(checked)
    .bind(proof_next)
    .execute(&mut *transaction)
    .await
    .map_err(thread_history_error)?;
    if result.rows_affected() != 1 {
        return Err(ThreadStoreError::Internal {
            message: format!("rollout {thread_id} already belongs to another thread"),
        });
    }
    transaction.commit().await.map_err(thread_history_error)
}

pub(super) async fn owned_rollout_ids(
    store: &LocalThreadStore,
    owner: ThreadId,
) -> ThreadStoreResult<Vec<ThreadId>> {
    if !tokio::fs::try_exists(store.config.sqlite.thread_history_db_path())
        .await
        .map_err(thread_history_delete_error)?
    {
        return Ok(Vec::new());
    }
    sqlx::query_scalar::<_, String>(
        "SELECT thread_id FROM thread_history_projection_state WHERE owner_thread_id = ?",
    )
    .bind(owner.to_string())
    .fetch_all(store.thread_history_db().await?)
    .await
    .map_err(thread_history_delete_error)?
    .into_iter()
    .map(|id| ThreadId::from_string(&id).map_err(thread_history_delete_error))
    .collect()
}

pub(super) async fn delete_thread(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<()> {
    let db_path = store.config.sqlite.thread_history_db_path();
    if !tokio::fs::try_exists(db_path.as_path())
        .await
        .map_err(thread_history_delete_error)?
    {
        return Ok(());
    }

    let pool = store.thread_history_db().await?;
    let mut transaction = pool
        .begin_immediate()
        .await
        .map_err(thread_history_delete_error)?;
    let thread_id = thread_id.to_string();
    clear_projection_rows(&mut transaction, &thread_id)
        .await
        .map_err(thread_history_delete_error)?;
    sqlx::query("DELETE FROM thread_history_projection_state WHERE thread_id = ?")
        .bind(thread_id.as_str())
        .execute(&mut *transaction)
        .await
        .map_err(thread_history_delete_error)?;
    transaction
        .commit()
        .await
        .map_err(thread_history_delete_error)
}

async fn clear_projection_rows(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    thread_id: &str,
) -> Result<(), sqlx::Error> {
    for query in [
        "DELETE FROM thread_items WHERE thread_id = ?",
        "DELETE FROM thread_realtime_items WHERE thread_id = ?",
        "DELETE FROM thread_turns WHERE thread_id = ?",
    ] {
        sqlx::query(query)
            .bind(thread_id)
            .execute(&mut **transaction)
            .await?;
    }
    Ok(())
}

async fn apply_change_set(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    thread_id: &str,
    rollout_ordinal: i64,
    span: ItemSpan,
    fallback_created_at_ms: Option<i64>,
    changes: ThreadHistoryChangeSet,
) -> ThreadStoreResult<()> {
    let rollout_byte_offset = sqlite_integer(span.byte_start, "rollout byte offset")?;
    let rollout_end_byte_offset = sqlite_integer(span.byte_end, "rollout byte offset")?;
    for turn in changes.changed_turns {
        let turn_id = turn.turn_id;
        let error_json = turn
            .error
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(thread_history_error)?;
        let (terminal_ordinal, terminal_byte_offset) = match &turn.status {
            TurnStatus::Completed | TurnStatus::Interrupted | TurnStatus::Failed => {
                (Some(rollout_ordinal), Some(rollout_end_byte_offset))
            }
            TurnStatus::InProgress => (None, None),
        };
        // The same turn can appear again as it moves from started to completed. Update its latest
        // status, error, and timestamps, but keep the rollout ordinal from the first record that
        // created it.
        sqlx::query(
            r#"
INSERT INTO thread_turns (
    thread_id,
    turn_id,
    root_turn_id,
    rollout_ordinal,
    rollout_byte_offset,
    rollout_end_ordinal,
    rollout_end_byte_offset,
    status,
    error_json,
    started_at,
    completed_at,
    duration_ms
) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
ON CONFLICT(thread_id, turn_id) DO UPDATE SET
    root_turn_id = COALESCE(thread_turns.root_turn_id, excluded.root_turn_id),
    rollout_end_ordinal = excluded.rollout_end_ordinal,
    rollout_end_byte_offset = excluded.rollout_end_byte_offset,
    status = excluded.status,
    error_json = excluded.error_json,
    started_at = excluded.started_at,
    completed_at = excluded.completed_at,
    duration_ms = excluded.duration_ms
WHERE thread_turns.rollout_end_ordinal IS NULL
  AND thread_turns.status = 'inProgress'
            "#,
        )
        .bind(thread_id)
        .bind(turn_id.as_str())
        .bind(turn.root_turn_id)
        .bind(rollout_ordinal)
        .bind(rollout_byte_offset)
        .bind(terminal_ordinal)
        .bind(terminal_byte_offset)
        .bind(turn_status(&turn.status))
        .bind(error_json)
        .bind(turn.started_at)
        .bind(turn.completed_at)
        .bind(turn.duration_ms)
        .execute(&mut **transaction)
        .await
        .map_err(thread_history_error)?;

        sqlx::query(
            r#"
UPDATE thread_turns
SET
    first_user_item_id = COALESCE(
        first_user_item_id,
        (
            SELECT item_id
            FROM thread_items
            WHERE thread_id = ?
              AND turn_id = ?
              AND (
                item_type = 'userMessage'
                OR (item_type = '' AND json_extract(item_json, '$.type') = 'userMessage')
              )
            ORDER BY rollout_ordinal
            LIMIT 1
        )
    ),
    final_agent_item_id = COALESCE(
        (
            SELECT item_id
            FROM thread_items
            WHERE thread_id = ?
              AND turn_id = ?
              AND (
                item_type = 'agentMessage'
                OR (item_type = '' AND json_extract(item_json, '$.type') = 'agentMessage')
              )
              AND json_extract(item_json, '$.phase') = 'final_answer'
            ORDER BY rollout_ordinal DESC
            LIMIT 1
        ),
        CASE
            WHEN status IN ('completed', 'interrupted', 'failed') THEN (
                SELECT item_id
                FROM thread_items
                WHERE thread_id = ?
                  AND turn_id = ?
                  AND (
                    item_type = 'agentMessage'
                    OR (item_type = '' AND json_extract(item_json, '$.type') = 'agentMessage')
                  )
                  AND json_extract(item_json, '$.phase') IS NULL
                ORDER BY rollout_ordinal DESC
                LIMIT 1
            )
        END,
        final_agent_item_id
    )
WHERE thread_id = ?
  AND turn_id = ?
  AND (
    rollout_end_ordinal = ?
    OR status = 'inProgress'
  )
            "#,
        )
        .bind(thread_id)
        .bind(turn_id.as_str())
        .bind(thread_id)
        .bind(turn_id.as_str())
        .bind(thread_id)
        .bind(turn_id.as_str())
        .bind(thread_id)
        .bind(turn_id.as_str())
        .bind(rollout_ordinal)
        .execute(&mut **transaction)
        .await
        .map_err(thread_history_error)?;
    }

    for change in changes.changed_items {
        let item = change.item;
        let created_at_ms =
            item.started_at_ms
                .or(fallback_created_at_ms)
                .ok_or_else(|| ThreadStoreError::Internal {
                    message: format!(
                        "thread history projection for {thread_id} is missing an item creation timestamp"
                    ),
                })?;
        let item_id = item.id().to_string();
        // Merge-safety anchor: large completions retain only their source span. Duplicate completions move the span, not the creation ordinal.
        let source_type = source_item_type(&item.payload);
        let item_json = if source_type.is_some() {
            serde_json::to_string(&span)
        } else {
            serde_json::to_string(&item.payload)
        }
        .map_err(thread_history_error)?;
        // Completed items are immutable: local producers emit ItemCompleted exactly once per
        // item. Tolerate an unexpected duplicate defensively so it cannot poison materialization,
        // preserving the original creation ordinal and timestamp while updating its snapshot.
        sqlx::query(
            r#"
INSERT INTO thread_items (
    thread_id,
    turn_id,
    item_id,
    rollout_ordinal,
    updated_at_ordinal,
    created_at_ms,
    started_at_ms,
    completed_at_ms,
    item_type,
    item_json
) VALUES (?, ?, ?, ?, ?, ?, ?, ?, COALESCE(?, json_extract(?, '$.type')), ?)
ON CONFLICT(thread_id, turn_id, item_id) DO UPDATE SET
    updated_at_ordinal = excluded.updated_at_ordinal,
    started_at_ms = COALESCE(thread_items.started_at_ms, excluded.started_at_ms),
    completed_at_ms = COALESCE(thread_items.completed_at_ms, excluded.completed_at_ms),
    item_type = excluded.item_type,
    item_json = excluded.item_json
            "#,
        )
        .bind(thread_id)
        .bind(change.turn_id.as_str())
        .bind(item_id.as_str())
        .bind(rollout_ordinal)
        .bind(rollout_ordinal)
        .bind(created_at_ms)
        .bind(item.started_at_ms)
        .bind(item.completed_at_ms)
        .bind(source_type)
        .bind(item_json.as_str())
        .bind(item_json)
        .execute(&mut **transaction)
        .await
        .map_err(thread_history_error)?;

        // Keep summary item IDs on the turn row so reads do not need to scan every item in the
        // turn.
        match item.payload {
            ThreadItemPayload::UserMessage { .. } => {
                sqlx::query(
                    r#"
UPDATE thread_turns
SET first_user_item_id = COALESCE(first_user_item_id, ?)
WHERE thread_id = ?
  AND turn_id = ?
  AND rollout_end_ordinal IS NULL
  AND status = 'inProgress'
                    "#,
                )
                .bind(item_id.as_str())
                .bind(thread_id)
                .bind(change.turn_id.as_str())
                .execute(&mut **transaction)
                .await
                .map_err(thread_history_error)?;
            }
            ThreadItemPayload::AgentMessage {
                phase: Some(MessagePhase::FinalAnswer),
                ..
            } => {
                sqlx::query(
                    r#"
UPDATE thread_turns
SET final_agent_item_id = ?
WHERE thread_id = ?
  AND turn_id = ?
  AND rollout_end_ordinal IS NULL
  AND status = 'inProgress'
                    "#,
                )
                .bind(item_id.as_str())
                .bind(thread_id)
                .bind(change.turn_id.as_str())
                .execute(&mut **transaction)
                .await
                .map_err(thread_history_error)?;
            }
            ThreadItemPayload::AgentMessage {
                phase: Some(MessagePhase::Commentary | MessagePhase::PartialAnswer) | None,
                ..
            }
            | ThreadItemPayload::HookPrompt { .. }
            | ThreadItemPayload::FunctionCallOutput { .. }
            | ThreadItemPayload::Reasoning { .. }
            | ThreadItemPayload::CommandExecution { .. }
            | ThreadItemPayload::FileChange { .. }
            | ThreadItemPayload::McpToolCall { .. }
            | ThreadItemPayload::DynamicToolCall { .. }
            | ThreadItemPayload::CollabAgentToolCall { .. }
            | ThreadItemPayload::SubAgentActivity { .. }
            | ThreadItemPayload::WebSearch(_)
            | ThreadItemPayload::ImageView { .. }
            | ThreadItemPayload::Sleep(_)
            | ThreadItemPayload::ImageGeneration(_)
            | ThreadItemPayload::ContextCompaction { .. } => {}
        }
    }
    Ok(())
}

fn turn_status(status: &TurnStatus) -> &'static str {
    match status {
        TurnStatus::Completed => "completed",
        TurnStatus::Interrupted => "interrupted",
        TurnStatus::Failed => "failed",
        TurnStatus::InProgress => "inProgress",
    }
}

fn sqlite_integer(value: u64, field: &str) -> ThreadStoreResult<i64> {
    i64::try_from(value).map_err(|_| ThreadStoreError::Internal {
        message: format!("{field} exceeds SQLite integer range"),
    })
}

fn thread_history_error(err: impl std::fmt::Display) -> ThreadStoreError {
    ThreadStoreError::Internal {
        message: format!("failed to access thread history: {err}"),
    }
}

impl From<sqlx::Error> for ThreadStoreError {
    fn from(err: sqlx::Error) -> Self {
        thread_history_error(err)
    }
}

fn thread_history_delete_error(err: impl std::fmt::Display) -> ThreadStoreError {
    ThreadStoreError::Internal {
        message: format!("failed to delete thread history: {err}"),
    }
}
