use codex_protocol::history_window::ThreadHistoryExcludedItem;
use codex_protocol::history_window::ThreadHistoryWindow;
use sqlx::QueryBuilder;
use sqlx::Sqlite;

use super::super::super::rollout_lineage::RolloutLineage;
use super::super::super::rollout_lineage::RolloutLineageSegment;
use super::super::sqlite_integer;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

/// The caller's fixed cut resolved against the current visible source lineage.
pub(in crate::local::thread_history) struct ResolvedHistoryWindow<'a> {
    checkpoint: Option<(usize, i64)>,
    excluded_items: &'a [ThreadHistoryExcludedItem],
}

impl<'a> ResolvedHistoryWindow<'a> {
    pub(in crate::local::thread_history) fn resolve(
        lineage: &RolloutLineage,
        window: Option<&'a ThreadHistoryWindow>,
    ) -> ThreadStoreResult<Option<Self>> {
        let Some(window) = window else {
            return Ok(None);
        };
        let checkpoint = window
            .checkpoint
            .map(|checkpoint| -> ThreadStoreResult<_> {
                let segment = lineage
                    .segments()
                    .iter()
                    .position(|segment| segment.rollout_id() == checkpoint.rollout_id)
                    .ok_or_else(|| ThreadStoreError::InvalidRequest {
                        message: "checkpoint source is outside the visible thread lineage"
                            .to_string(),
                    })?;
                let ordinal =
                    checkpoint
                        .ordinal
                        .ok_or_else(|| ThreadStoreError::InvalidRequest {
                            message: "paginated checkpoint requires an ordinal".to_string(),
                        })?;
                let source = &lineage.segments()[segment];
                if ordinal < source.start_ordinal()
                    || source.end_ordinal().is_some_and(|end| ordinal >= end)
                {
                    return Err(ThreadStoreError::InvalidRequest {
                        message: "checkpoint ordinal is outside its visible rollout segment"
                            .to_string(),
                    });
                }
                Ok((segment, sqlite_integer(ordinal, "checkpoint ordinal")?))
            })
            .transpose()?;
        if checkpoint.is_none() && window.excluded_items.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            checkpoint,
            excluded_items: &window.excluded_items,
        }))
    }

    pub(in crate::local::thread_history) fn includes_segment(&self, index: usize) -> bool {
        self.checkpoint
            .is_none_or(|(checkpoint, _)| index >= checkpoint)
    }

    pub(in crate::local::thread_history) fn push_item_predicate(
        &self,
        query: &mut QueryBuilder<Sqlite>,
        index: usize,
        segment: &RolloutLineageSegment,
        alias: &str,
    ) {
        if let Some((checkpoint_segment, ordinal)) = self.checkpoint
            && index == checkpoint_segment
        {
            query
                .push(" AND ")
                .push(alias)
                .push(".rollout_ordinal > ")
                .push_bind(ordinal);
        }
        for excluded in self
            .excluded_items
            .iter()
            .filter(|item| item.rollout_id == segment.rollout_id())
        {
            query
                .push(" AND NOT (")
                .push(alias)
                .push(".turn_id = ")
                .push_bind(excluded.turn_id.clone())
                .push(" AND ")
                .push(alias)
                .push(".item_id = ")
                .push_bind(excluded.item_id.clone())
                .push(")");
        }
    }

    pub(in crate::local::thread_history) fn push_turn_predicate(
        &self,
        query: &mut QueryBuilder<Sqlite>,
        index: usize,
        segment: &RolloutLineageSegment,
        alias: &str,
    ) -> ThreadStoreResult<()> {
        let Some((checkpoint_segment, ordinal)) = self.checkpoint else {
            return Ok(());
        };
        if index != checkpoint_segment {
            return Ok(());
        }
        query
            .push(" AND (")
            .push(alias)
            .push(".rollout_ordinal > ")
            .push_bind(ordinal)
            .push(" OR ")
            .push(alias)
            .push(".rollout_end_ordinal > ")
            .push_bind(ordinal)
            .push(" OR ")
            .push(alias)
            .push(".status = 'inProgress' OR EXISTS (SELECT 1 FROM thread_items AS visible_item WHERE visible_item.thread_id = ")
            .push(alias)
            .push(".thread_id AND visible_item.turn_id = ")
            .push(alias)
            .push(".turn_id AND visible_item.rollout_ordinal >= ")
            .push_bind(sqlite_integer(segment.start_ordinal(), "rollout ordinal")?);
        if let Some(end) = segment.end_ordinal() {
            query
                .push(" AND visible_item.rollout_ordinal < ")
                .push_bind(sqlite_integer(end, "rollout ordinal")?);
        }
        self.push_item_predicate(query, index, segment, "visible_item");
        query.push("))");
        Ok(())
    }
}
