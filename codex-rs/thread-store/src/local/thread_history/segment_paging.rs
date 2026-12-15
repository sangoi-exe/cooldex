use codex_protocol::ThreadId;
use sqlx::FromRow;
use sqlx::QueryBuilder;
use sqlx::Sqlite;

use super::super::rollout_lineage::RolloutLineage;
use super::super::rollout_lineage::RolloutLineageSegment;
use super::read::CursorScope;
use super::read::HistoryCursor;
use super::read::RolloutHistoryPosition;
use super::read::StoredSummaryColumns;
use super::read::StoredThreadItemRow;
use super::read::StoredTurnRow;
use super::read::history_window::ResolvedHistoryWindow;
use super::read::hydration::hydrate;
use super::read::invalid_cursor;
use super::read::parse_cursor;
use super::read::serialize_cursor;
use super::read::stored_thread_item_row;
use super::read::stored_turn_row;
use super::thread_history_error;
use crate::ItemSortKey;
use crate::ListItemsParams;
use crate::ListItemsPosition;
use crate::SortDirection;
use crate::StoredTurnItemsView;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

const SUMMARY_COLUMNS: &str = r#"
    first_user.turn_id AS summary_first_user_turn_id,
    first_user.item_id AS summary_first_user_item_id,
    first_user.rollout_ordinal AS summary_first_user_rollout_ordinal,
    first_user.updated_at_ordinal AS summary_first_user_updated_at_ordinal,
    first_user.created_at_ms AS summary_first_user_created_at_ms,
    first_user.started_at_ms AS summary_first_user_started_at_ms,
    first_user.completed_at_ms AS summary_first_user_completed_at_ms,
    first_user.item_json AS summary_first_user_item_json,
    final_agent.turn_id AS summary_final_agent_turn_id,
    final_agent.item_id AS summary_final_agent_item_id,
    final_agent.rollout_ordinal AS summary_final_agent_rollout_ordinal,
    final_agent.updated_at_ordinal AS summary_final_agent_updated_at_ordinal,
    final_agent.created_at_ms AS summary_final_agent_created_at_ms,
    final_agent.started_at_ms AS summary_final_agent_started_at_ms,
    final_agent.completed_at_ms AS summary_final_agent_completed_at_ms,
    final_agent.item_json AS summary_final_agent_item_json
"#;

pub(super) struct SegmentPage<T> {
    pub rows: Vec<T>,
    pub next_cursor: Option<String>,
    pub backwards_cursor: Option<String>,
}

pub(super) fn validate_page_size(page_size: usize) -> ThreadStoreResult<()> {
    if page_size == 0 {
        return Err(ThreadStoreError::InvalidRequest {
            message: "page size must be positive".to_string(),
        });
    }
    let limit = page_size.checked_add(1).ok_or_else(page_size_too_large)?;
    i64::try_from(limit).map_err(|_| page_size_too_large())?;
    Ok(())
}

pub(super) async fn page_turn_rows(
    pool: &sqlx::SqlitePool,
    requested_thread_id: ThreadId,
    lineage: &RolloutLineage,
    cursor: Option<&str>,
    page_size: usize,
    direction: SortDirection,
    items_view: StoredTurnItemsView,
    window: Option<&ResolvedHistoryWindow<'_>>,
) -> ThreadStoreResult<SegmentPage<StoredTurnRow>> {
    // Merge-safety anchor: fixed-window visibility is applied before page limits and cursor derivation.
    let cursor = parse_cursor(cursor, requested_thread_id, CursorScope::Turns)?;
    let mut rows = Vec::new();
    for (segment_index, segment, segment_cursor) in
        segments_from_cursor(lineage, direction, cursor.as_ref())?
    {
        if window.is_some_and(|window| !window.includes_segment(segment_index)) {
            continue;
        }
        let remaining = remaining_limit(page_size, rows.len())?;
        if remaining == 0 {
            break;
        }
        let mut query = QueryBuilder::<Sqlite>::new("");
        if matches!(items_view, StoredTurnItemsView::Summary) {
            query.push("WITH page_turns AS (");
        }
        query.push(
            r#"SELECT
    turn_id,
    root_turn_id,
    rollout_ordinal,
    rollout_end_ordinal,
    status,
    error_json,
    started_at,
    completed_at,
    duration_ms,
    first_user_item_id,
    final_agent_item_id
FROM thread_turns
WHERE thread_id =
            "#,
        );
        query.push_bind(segment.rollout_id().to_string());
        push_segment_range(&mut query, segment)?;
        if let Some(window) = window {
            window.push_turn_predicate(&mut query, segment_index, segment, "thread_turns")?;
        }
        for newer_segment in &lineage.segments()[segment_index + 1..] {
            query
                .push(" AND NOT EXISTS (SELECT 1 FROM thread_turns AS newer_turn WHERE newer_turn.thread_id = ")
                .push_bind(newer_segment.rollout_id().to_string())
                .push(" AND newer_turn.turn_id = thread_turns.turn_id AND newer_turn.rollout_ordinal >= ")
                .push_bind(sqlite_integer(newer_segment.start_ordinal())?);
            if let Some(end_ordinal) = newer_segment.end_ordinal() {
                query
                    .push(" AND newer_turn.rollout_ordinal < ")
                    .push_bind(sqlite_integer(end_ordinal)?);
            }
            query.push(")");
        }
        push_cursor_clause(&mut query, direction, segment_cursor)?;
        push_order_and_limit(&mut query, direction, remaining);
        if matches!(items_view, StoredTurnItemsView::Summary) {
            query
                .push(") SELECT page_turns.*,")
                .push(SUMMARY_COLUMNS)
                .push(" FROM page_turns LEFT JOIN thread_items AS first_user ON first_user.thread_id = ");
            if let Some(window) = window {
                push_windowed_summary_join(
                    &mut query,
                    segment_index,
                    segment,
                    window,
                    "first_user",
                    SummaryKind::FirstUser,
                )?;
            } else {
                push_summary_item_join(&mut query, segment, "first_user", "first_user_item_id")?;
            }
            query.push(
                r#"
LEFT JOIN thread_items AS final_agent
  ON final_agent.thread_id =
                "#,
            );
            if let Some(window) = window {
                push_windowed_summary_join(
                    &mut query,
                    segment_index,
                    segment,
                    window,
                    "final_agent",
                    SummaryKind::FinalAgent,
                )?;
            } else {
                push_summary_item_join(&mut query, segment, "final_agent", "final_agent_item_id")?;
            }
            let order = match direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            query
                .push(" ORDER BY page_turns.rollout_ordinal ")
                .push(order);
        }
        rows.extend(
            query
                .build()
                .fetch_all(pool)
                .await
                .map_err(thread_history_error)?
                .into_iter()
                .map(|row| {
                    let summary_items = if matches!(items_view, StoredTurnItemsView::Summary) {
                        StoredSummaryColumns::from_row(&row)?.into_stored_items()?
                    } else {
                        Vec::new()
                    };
                    let mut turn = stored_turn_row(row)?;
                    turn.summary_items = summary_items;
                    Ok(turn)
                })
                .collect::<ThreadStoreResult<Vec<_>>>()?,
        );
    }
    finish_page(requested_thread_id, CursorScope::Turns, rows, page_size)
}

fn push_summary_item_join(
    query: &mut QueryBuilder<Sqlite>,
    segment: &RolloutLineageSegment,
    alias: &str,
    item_id_column: &str,
) -> ThreadStoreResult<()> {
    query
        .push_bind(segment.rollout_id().to_string())
        .push(" AND ")
        .push(alias)
        .push(".turn_id = page_turns.turn_id AND ")
        .push(alias)
        .push(".item_id = page_turns.")
        .push(item_id_column)
        .push(" AND ")
        .push(alias)
        .push(".rollout_ordinal >= ")
        .push_bind(sqlite_integer(segment.start_ordinal())?);
    if let Some(end_ordinal) = segment.end_ordinal() {
        query
            .push(" AND ")
            .push(alias)
            .push(".rollout_ordinal < ")
            .push_bind(sqlite_integer(end_ordinal)?);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum SummaryKind {
    FirstUser,
    FinalAgent,
}

fn push_windowed_summary_join(
    query: &mut QueryBuilder<Sqlite>,
    index: usize,
    segment: &RolloutLineageSegment,
    window: &ResolvedHistoryWindow<'_>,
    alias: &str,
    kind: SummaryKind,
) -> ThreadStoreResult<()> {
    query
        .push_bind(segment.rollout_id().to_string())
        .push(" AND ")
        .push(alias)
        .push(".turn_id = page_turns.turn_id AND ")
        .push(alias)
        .push(".item_id = ");
    push_windowed_summary_candidate(query, index, segment, window, kind)
}

// Merge-safety anchor: windowed summaries retain native user/final-answer precedence and respect the recorded terminal boundary when selecting visible records.
fn push_windowed_summary_candidate(
    query: &mut QueryBuilder<Sqlite>,
    index: usize,
    segment: &RolloutLineageSegment,
    window: &ResolvedHistoryWindow<'_>,
    kind: SummaryKind,
) -> ThreadStoreResult<()> {
    query
        .push(
            "(SELECT candidate.item_id FROM thread_items AS candidate WHERE candidate.thread_id = ",
        )
        .push_bind(segment.rollout_id().to_string())
        .push(" AND candidate.turn_id = page_turns.turn_id AND candidate.rollout_ordinal >= ")
        .push_bind(sqlite_integer(segment.start_ordinal())?);
    if let Some(end) = segment.end_ordinal() {
        query
            .push(" AND candidate.rollout_ordinal < ")
            .push_bind(sqlite_integer(end)?);
    }
    window.push_item_predicate(query, index, segment, "candidate");
    query.push(" AND (page_turns.rollout_end_ordinal IS NULL OR candidate.rollout_ordinal <= page_turns.rollout_end_ordinal)");
    match kind {
        SummaryKind::FirstUser => {
            query.push(" AND (candidate.item_type = 'userMessage' OR (candidate.item_type = '' AND json_extract(candidate.item_json, '$.type') = 'userMessage')) ORDER BY candidate.rollout_ordinal ASC LIMIT 1)");
        }
        SummaryKind::FinalAgent => {
            query.push(" AND (candidate.item_type = 'agentMessage' OR (candidate.item_type = '' AND json_extract(candidate.item_json, '$.type') = 'agentMessage')) AND (json_extract(candidate.item_json, '$.phase') = 'final_answer' OR (page_turns.status IN ('completed', 'interrupted', 'failed') AND json_extract(candidate.item_json, '$.phase') IS NULL)) ORDER BY CASE WHEN json_extract(candidate.item_json, '$.phase') = 'final_answer' THEN 0 ELSE 1 END, candidate.rollout_ordinal DESC LIMIT 1)");
        }
    }
    Ok(())
}

pub(super) async fn load_windowed_inherited_summary_items(
    pool: &sqlx::SqlitePool,
    lineage: &RolloutLineage,
    turn_id: &str,
    window: &ResolvedHistoryWindow<'_>,
) -> ThreadStoreResult<Vec<crate::StoredThreadItem>> {
    for (index, segment) in lineage.segments().iter().enumerate() {
        if !window.includes_segment(index) {
            continue;
        }
        let mut query = QueryBuilder::<Sqlite>::new("SELECT ");
        query
            .push(SUMMARY_COLUMNS)
            .push(" FROM thread_turns AS page_turns LEFT JOIN thread_items AS first_user ON first_user.thread_id = ");
        push_windowed_summary_join(
            &mut query,
            index,
            segment,
            window,
            "first_user",
            SummaryKind::FirstUser,
        )?;
        query.push(" LEFT JOIN thread_items AS final_agent ON final_agent.thread_id = ");
        push_windowed_summary_join(
            &mut query,
            index,
            segment,
            window,
            "final_agent",
            SummaryKind::FinalAgent,
        )?;
        query
            .push(" WHERE page_turns.thread_id = ")
            .push_bind(segment.rollout_id().to_string())
            .push(" AND page_turns.turn_id = ")
            .push_bind(turn_id.to_string())
            .push(" AND page_turns.rollout_ordinal >= ")
            .push_bind(sqlite_integer(segment.start_ordinal())?);
        if let Some(end) = segment.end_ordinal() {
            query
                .push(" AND page_turns.rollout_ordinal < ")
                .push_bind(sqlite_integer(end)?);
        }
        window.push_turn_predicate(&mut query, index, segment, "page_turns")?;
        if let Some(row) = query
            .build()
            .fetch_optional(pool)
            .await
            .map_err(thread_history_error)?
        {
            return StoredSummaryColumns::from_row(&row)?.into_stored_items();
        }
    }
    Err(ThreadStoreError::InvalidRequest {
        message: format!("turn not found: {turn_id}"),
    })
}

pub(super) async fn page_item_rows(
    pool: &sqlx::SqlitePool,
    lineage: &RolloutLineage,
    params: &ListItemsParams,
) -> ThreadStoreResult<SegmentPage<StoredThreadItemRow>> {
    let window = ResolvedHistoryWindow::resolve(lineage, params.history_window.as_ref())?;
    let (cursor, anchor_item_id) = match params.position.as_ref() {
        Some(ListItemsPosition::Cursor(cursor)) => (Some(cursor.as_str()), None),
        Some(ListItemsPosition::ItemAnchor { item_id }) => (None, Some(item_id.as_str())),
        None => (None, None),
    };
    if anchor_item_id.is_some()
        && (params.sort_key != ItemSortKey::CreatedAtOrdinal
            || params.after_updated_at_ordinal.is_some())
    {
        return Err(ThreadStoreError::InvalidRequest {
            message: "item anchors require creation-order paging without an update watermark"
                .to_string(),
        });
    }
    // Update ordinals are local to a rollout. Forked lineages need a structured
    // watermark before incremental replay can safely span their segments.
    if params.after_updated_at_ordinal.is_some() && lineage.segments().len() > 1 {
        return Err(ThreadStoreError::InvalidRequest {
            message: "incremental item replay is not supported for forked threads".to_string(),
        });
    }
    if matches!(params.sort_key, ItemSortKey::UpdatedAtOrdinal) {
        let Some(after_updated_at_ordinal) = params.after_updated_at_ordinal else {
            return Err(ThreadStoreError::InvalidRequest {
                message: "update-ordinal item sorting requires an update watermark".to_string(),
            });
        };
        return page_updated_item_rows(
            pool,
            lineage,
            params,
            cursor,
            after_updated_at_ordinal,
            window.as_ref(),
        )
        .await;
    }
    let cursor = if let Some(anchor_item_id) = anchor_item_id {
        let turn_id = params
            .turn_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ThreadStoreError::InvalidRequest {
                message: "turnId is required when cursor is an item anchor".to_string(),
            })?;
        if anchor_item_id.is_empty() {
            return Err(invalid_item_anchor());
        }
        let mut anchor = None;
        for (index, segment) in lineage.segments().iter().enumerate() {
            if window
                .as_ref()
                .is_some_and(|window| !window.includes_segment(index))
            {
                continue;
            }
            let mut query = QueryBuilder::<Sqlite>::new(
                "SELECT rollout_ordinal FROM thread_items WHERE thread_id = ",
            );
            query.push_bind(segment.rollout_id().to_string());
            query.push(" AND item_id = ").push_bind(anchor_item_id);
            push_segment_range(&mut query, segment)?;
            if let Some(window) = window.as_ref() {
                window.push_item_predicate(&mut query, index, segment, "thread_items");
            }
            query.push(" AND turn_id = ").push_bind(turn_id);
            if let Some(ordinal) = query
                .build_query_scalar::<i64>()
                .fetch_optional(pool)
                .await
                .map_err(thread_history_error)?
            {
                anchor = Some(ordinal);
                break;
            }
        }
        Some(HistoryCursor {
            requested_thread_id: params.thread_id,
            rollout_ordinal: u64::try_from(anchor.ok_or_else(invalid_item_anchor)?)
                .map_err(thread_history_error)?,
            include_anchor: false,
            scope: CursorScope::ItemsByCreatedAtOrdinal,
        })
    } else {
        parse_cursor(
            cursor,
            params.thread_id,
            CursorScope::ItemsByCreatedAtOrdinal,
        )?
    };
    let mut rows = Vec::new();
    for (index, segment, segment_cursor) in
        segments_from_cursor(lineage, params.sort_direction, cursor.as_ref())?
    {
        if window
            .as_ref()
            .is_some_and(|window| !window.includes_segment(index))
        {
            continue;
        }
        let remaining = remaining_limit(params.page_size, rows.len())?;
        if remaining == 0 {
            break;
        }
        let mut query = QueryBuilder::<Sqlite>::new(
            r#"
SELECT turn_id, item_id, rollout_ordinal, updated_at_ordinal, created_at_ms, started_at_ms, completed_at_ms, item_type, item_json
FROM thread_items"#,
        );
        if params.item_ids.is_some() {
            // Seek each requested ID instead of scanning the turn in rollout order.
            query.push(" INDEXED BY sqlite_autoindex_thread_items_1");
        } else if params.turn_id.is_some() && params.after_updated_at_ordinal.is_none() {
            // A thread-wide index can scan earlier turns when a turn's final page is underfilled.
            query.push(" INDEXED BY idx_thread_items_by_turn_page");
        }
        query
            .push(" WHERE thread_id = ")
            .push_bind(segment.rollout_id().to_string());
        push_segment_range(&mut query, segment)?;
        if let Some(window) = window.as_ref() {
            window.push_item_predicate(&mut query, index, segment, "thread_items");
        }
        if let Some(after_updated_at_ordinal) = params.after_updated_at_ordinal {
            query
                .push(" AND updated_at_ordinal > ")
                .push_bind(sqlite_integer(after_updated_at_ordinal)?);
        }
        if let Some(turn_id) = params.turn_id.as_deref() {
            query.push(" AND turn_id = ").push_bind(turn_id);
        }
        if let Some(item_ids) = params.item_ids.as_deref() {
            query.push(" AND item_id IN (");
            let mut ids = query.separated(", ");
            for item_id in item_ids {
                ids.push_bind(item_id);
            }
            ids.push_unseparated(")");
        }
        push_cursor_clause(&mut query, params.sort_direction, segment_cursor)?;
        push_order_and_limit(&mut query, params.sort_direction, remaining);
        let selected = query.build().fetch_all(pool).await?;
        // Merge-safety anchor: resolve spans within their selected source, excluding the cursor lookahead.
        rows.extend(
            hydrate(
                &lineage.reads,
                segment,
                selected,
                params.page_size - rows.len(),
            )
            .await?
            .into_iter()
            .map(stored_thread_item_row)
            .collect::<ThreadStoreResult<Vec<_>>>()?,
        );
    }
    finish_page(
        params.thread_id,
        CursorScope::ItemsByCreatedAtOrdinal,
        rows,
        params.page_size,
    )
}

async fn page_updated_item_rows(
    pool: &sqlx::SqlitePool,
    lineage: &RolloutLineage,
    params: &ListItemsParams,
    cursor: Option<&str>,
    after_updated_at_ordinal: u64,
    window: Option<&ResolvedHistoryWindow<'_>>,
) -> ThreadStoreResult<SegmentPage<StoredThreadItemRow>> {
    let [segment] = lineage.segments() else {
        return Err(ThreadStoreError::Internal {
            message: "update-ordinal item paging requires one rollout segment".to_string(),
        });
    };
    let cursor = parse_cursor(
        cursor,
        params.thread_id,
        CursorScope::ItemsByUpdatedAtOrdinal,
    )?;
    let mut query = QueryBuilder::<Sqlite>::new(
        r#"
SELECT turn_id, item_id, updated_at_ordinal AS rollout_ordinal, updated_at_ordinal, created_at_ms, started_at_ms, completed_at_ms, item_type, item_json
FROM thread_items
WHERE thread_id =
        "#,
    );
    query
        .push_bind(segment.rollout_id().to_string())
        .push(" AND updated_at_ordinal > ")
        .push_bind(sqlite_integer(after_updated_at_ordinal)?);
    if let Some(window) = window {
        // Updated-order replay still admits items by their original creation position.
        window.push_item_predicate(&mut query, 0, segment, "thread_items");
    }
    if let Some(turn_id) = params.turn_id.as_deref() {
        query.push(" AND turn_id = ").push_bind(turn_id);
    }
    if let Some(cursor) = cursor {
        let comparator = match (params.sort_direction, cursor.include_anchor) {
            (SortDirection::Asc, true) => ">=",
            (SortDirection::Asc, false) => ">",
            (SortDirection::Desc, true) => "<=",
            (SortDirection::Desc, false) => "<",
        };
        query
            .push(" AND updated_at_ordinal ")
            .push(comparator)
            .push(" ")
            .push_bind(sqlite_integer(cursor.rollout_ordinal)?);
    }
    let order = match params.sort_direction {
        SortDirection::Asc => "ASC",
        SortDirection::Desc => "DESC",
    };
    query
        .push(" ORDER BY updated_at_ordinal ")
        .push(order)
        .push(" LIMIT ")
        .push_bind(remaining_limit(params.page_size, /*row_count*/ 0)?);
    let selected = query.build().fetch_all(pool).await?;
    let rows = hydrate(&lineage.reads, segment, selected, params.page_size)
        .await?
        .into_iter()
        .map(stored_thread_item_row)
        .collect::<ThreadStoreResult<Vec<_>>>()?;
    finish_page(
        params.thread_id,
        CursorScope::ItemsByUpdatedAtOrdinal,
        rows,
        params.page_size,
    )
}

fn segments_from_cursor<'a>(
    lineage: &'a RolloutLineage,
    direction: SortDirection,
    cursor: Option<&'a HistoryCursor>,
) -> ThreadStoreResult<Vec<(usize, &'a RolloutLineageSegment, Option<&'a HistoryCursor>)>> {
    let segments = lineage.segments();
    let cursor_index = cursor
        .map(|cursor| {
            lineage
                .segment_index_for_ordinal(cursor.rollout_ordinal)
                .ok_or_else(|| invalid_cursor("position outside thread lineage"))
        })
        .transpose()?;
    let indexes: Vec<usize> = match direction {
        SortDirection::Asc => (cursor_index.unwrap_or(0)..segments.len()).collect(),
        SortDirection::Desc => {
            let end = cursor_index.unwrap_or_else(|| segments.len().saturating_sub(1));
            (0..=end).rev().collect()
        }
    };
    Ok(indexes
        .into_iter()
        .map(|index| {
            let segment_cursor = if Some(index) == cursor_index {
                cursor
            } else {
                None
            };
            (index, &segments[index], segment_cursor)
        })
        .collect())
}

fn push_segment_range(
    query: &mut QueryBuilder<Sqlite>,
    segment: &RolloutLineageSegment,
) -> ThreadStoreResult<()> {
    query
        .push(" AND rollout_ordinal >= ")
        .push_bind(sqlite_integer(segment.start_ordinal())?);
    if let Some(end_ordinal) = segment.end_ordinal() {
        query
            .push(" AND rollout_ordinal < ")
            .push_bind(sqlite_integer(end_ordinal)?);
    }
    Ok(())
}

fn push_cursor_clause(
    query: &mut QueryBuilder<Sqlite>,
    direction: SortDirection,
    cursor: Option<&HistoryCursor>,
) -> ThreadStoreResult<()> {
    if let Some(cursor) = cursor {
        let comparator = match (direction, cursor.include_anchor) {
            (SortDirection::Asc, true) => ">=",
            (SortDirection::Asc, false) => ">",
            (SortDirection::Desc, true) => "<=",
            (SortDirection::Desc, false) => "<",
        };
        query
            .push(" AND rollout_ordinal ")
            .push(comparator)
            .push(" ")
            .push_bind(sqlite_integer(cursor.rollout_ordinal)?);
    }
    Ok(())
}

fn push_order_and_limit(query: &mut QueryBuilder<Sqlite>, direction: SortDirection, limit: i64) {
    let order = match direction {
        SortDirection::Asc => "ASC",
        SortDirection::Desc => "DESC",
    };
    query
        .push(" ORDER BY rollout_ordinal ")
        .push(order)
        .push(" LIMIT ")
        .push_bind(limit);
}

fn remaining_limit(page_size: usize, row_count: usize) -> ThreadStoreResult<i64> {
    let limit = page_size
        .checked_add(1)
        .and_then(|limit| limit.checked_sub(row_count))
        .ok_or_else(page_size_too_large)?;
    i64::try_from(limit).map_err(|_| page_size_too_large())
}

fn finish_page<T: HasPosition>(
    requested_thread_id: ThreadId,
    scope: CursorScope,
    mut rows: Vec<T>,
    page_size: usize,
) -> ThreadStoreResult<SegmentPage<T>> {
    let has_more = rows.len() > page_size;
    rows.truncate(page_size);
    let backwards_cursor = rows
        .first()
        .map(|row| {
            serialize_cursor(
                requested_thread_id,
                scope.clone(),
                row.position().rollout_ordinal,
                /*include_anchor*/ true,
            )
        })
        .transpose()?;
    let next_cursor = if has_more {
        rows.last()
            .map(|row| {
                serialize_cursor(
                    requested_thread_id,
                    scope,
                    row.position().rollout_ordinal,
                    /*include_anchor*/ false,
                )
            })
            .transpose()?
    } else {
        None
    };
    Ok(SegmentPage {
        rows,
        next_cursor,
        backwards_cursor,
    })
}

trait HasPosition {
    fn position(&self) -> RolloutHistoryPosition;
}

impl HasPosition for StoredTurnRow {
    fn position(&self) -> RolloutHistoryPosition {
        self.position
    }
}

impl HasPosition for StoredThreadItemRow {
    fn position(&self) -> RolloutHistoryPosition {
        self.position
    }
}

fn sqlite_integer(value: u64) -> ThreadStoreResult<i64> {
    i64::try_from(value).map_err(|_| ThreadStoreError::InvalidRequest {
        message: "rollout ordinal exceeds SQLite integer range".to_string(),
    })
}

fn page_size_too_large() -> ThreadStoreError {
    ThreadStoreError::InvalidRequest {
        message: "page size is too large".to_string(),
    }
}

fn invalid_item_anchor() -> ThreadStoreError {
    ThreadStoreError::InvalidRequest {
        message: "cursor.itemId does not identify an item in the requested history scope"
            .to_string(),
    }
}
