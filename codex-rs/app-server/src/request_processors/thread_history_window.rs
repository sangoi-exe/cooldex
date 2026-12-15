use super::*;
use codex_app_server_protocol::ThreadHistoryCheckpoint;
use codex_app_server_protocol::ThreadHistoryExcludedItem;
use codex_app_server_protocol::ThreadHistoryItemIdSource;
use codex_app_server_protocol::ThreadHistoryTurnSnapshot;
use codex_app_server_protocol::ThreadHistoryWindow;
use codex_app_server_protocol::ThreadResumeHistoryWindow;
use codex_protocol::protocol::RolloutBytePosition;

pub(in crate::request_processors) struct WindowedResume {
    pub(in crate::request_processors) window: ThreadHistoryWindow,
    pub(in crate::request_processors) active_turn: Option<Turn>,
    pub(in crate::request_processors) token_usage_turn_id: Option<String>,
}

pub(in crate::request_processors) async fn prepare_windowed_resume(
    thread_id: ThreadId,
    pending: &mut crate::thread_state::PendingThreadResumeRequest,
    frontier: Option<RolloutBytePosition>,
    snapshot: Option<ThreadHistoryTurnSnapshot>,
) -> Result<WindowedResume, JSONRPCErrorError> {
    let store = pending
        .window_store
        .as_deref()
        .ok_or_else(|| internal_error("windowed resume has no thread store"))?;
    let choice = pending
        .history_window
        .as_ref()
        .ok_or_else(|| internal_error("windowed resume has no window choice"))?;
    let window = match choice {
        ThreadResumeHistoryWindow::Resolved { window } => window.clone(),
        ThreadResumeHistoryWindow::LatestCompaction => {
            let frontier = frontier
                .ok_or_else(|| internal_error("cannot capture a rollout source for history"))?;
            let checkpoint = store
                .latest_paginated_compacted_checkpoint(thread_id, frontier)
                .await
                .map_err(paginated_history_list_error)?;
            ThreadHistoryWindow {
                checkpoint,
                excluded_items: active_exclusions(
                    snapshot.as_ref(),
                    checkpoint,
                    Some(frontier.rollout_id),
                )?,
            }
        }
    };
    let current_source = frontier.map(|frontier| frontier.rollout_id);
    let active_turn = filter_active_snapshot(snapshot, &window, current_source)?;

    if pending.include_turns {
        pending.paginated_turns = Some(
            super::thread_history_pages::paginated_full_turns(store, thread_id, Some(&window))
                .await?,
        );
    }
    if let Some(params) = pending.initial_turns_page.as_ref() {
        pending.paginated_initial_turns_page = Some(
            super::thread_history_pages::paginated_initial_page(
                store,
                thread_id,
                params,
                Some(&window),
            )
            .await?,
        );
        if matches!(
            params.sort_direction.unwrap_or(SortDirection::Desc),
            SortDirection::Desc
        ) {
            pending.paginated_initial_turns_page_with_active_slot = Some(
                super::thread_history_pages::paginated_initial_page_with_active_slot(
                    store,
                    thread_id,
                    params,
                    Some(&window),
                )
                .await?,
            );
        }
    }

    let cold_usage_history = pending
        .cold_resume_history
        .as_deref()
        .filter(|_| pending.thread_summary.forked_from_id.is_none());
    let replay_usage = pending.include_turns || cold_usage_history.is_some();
    let token_usage_turn_id = if replay_usage {
        let turns = if pending.include_turns {
            super::thread_history_pages::paginated_full_turns(store, thread_id, None).await?
        } else {
            match pending.initial_turns_page.as_ref() {
                Some(params) => {
                    super::thread_history_pages::paginated_initial_page(
                        store, thread_id, params, None,
                    )
                    .await?
                    .data
                }
                None => Vec::new(),
            }
        };
        let history = cold_usage_history.unwrap_or(&pending.history_items);
        Some(restored_token_usage_turn_id(history, &turns))
    } else {
        None
    };
    Ok(WindowedResume {
        window,
        active_turn,
        token_usage_turn_id,
    })
}

pub(in crate::request_processors) fn active_exclusions(
    snapshot: Option<&ThreadHistoryTurnSnapshot>,
    checkpoint: Option<ThreadHistoryCheckpoint>,
    current_source: Option<ThreadId>,
) -> Result<Vec<ThreadHistoryExcludedItem>, JSONRPCErrorError> {
    let Some(checkpoint) = checkpoint else {
        return Ok(Vec::new());
    };
    let Some(snapshot) = snapshot else {
        return Ok(Vec::new());
    };
    if snapshot.turn.items.len() != snapshot.item_provenance.len() {
        return Err(internal_error("active turn provenance is not aligned"));
    }
    let mut excluded = Vec::new();
    for (item, provenance) in snapshot.turn.items.iter().zip(&snapshot.item_provenance) {
        let before = born_before_checkpoint(provenance.birth, checkpoint, current_source)?;
        if before && provenance.id_source == ThreadHistoryItemIdSource::SourceProvided {
            let birth = provenance
                .birth
                .ok_or_else(|| internal_error("active history item has no source position"))?;
            excluded.push(ThreadHistoryExcludedItem {
                rollout_id: birth.rollout_id,
                turn_id: snapshot.turn.id.clone(),
                item_id: item.id().to_string(),
            });
        }
    }
    Ok(excluded)
}

pub(in crate::request_processors) fn filter_active_snapshot(
    snapshot: Option<ThreadHistoryTurnSnapshot>,
    window: &ThreadHistoryWindow,
    current_source: Option<ThreadId>,
) -> Result<Option<Turn>, JSONRPCErrorError> {
    Ok(snapshot
        .map(|snapshot| filter_snapshot(snapshot, window, current_source))
        .transpose()?
        .filter(|turn| {
            (window.checkpoint.is_none() && window.excluded_items.is_empty())
                || !turn.items.is_empty()
                || matches!(turn.status, TurnStatus::InProgress)
        }))
}

pub(in crate::request_processors) fn filter_snapshot(
    snapshot: ThreadHistoryTurnSnapshot,
    window: &ThreadHistoryWindow,
    current_source: Option<ThreadId>,
) -> Result<Turn, JSONRPCErrorError> {
    let ThreadHistoryTurnSnapshot {
        mut turn,
        item_provenance,
        ..
    } = snapshot;
    if turn.items.len() != item_provenance.len() {
        return Err(internal_error("turn provenance is not aligned"));
    }
    let mut kept = Vec::with_capacity(turn.items.len());
    for (item, provenance) in turn.items.into_iter().zip(item_provenance) {
        let before = match window.checkpoint {
            Some(checkpoint) => {
                born_before_checkpoint(provenance.birth, checkpoint, current_source)?
            }
            None => false,
        };
        if provenance.id_source == ThreadHistoryItemIdSource::SourceProvided
            && provenance.birth.is_none()
            && window
                .excluded_items
                .iter()
                .any(|excluded| excluded.turn_id == turn.id && excluded.item_id == item.id())
        {
            return Err(internal_error(
                "excluded history item has no source position",
            ));
        }
        let excluded = provenance.id_source == ThreadHistoryItemIdSource::SourceProvided
            && provenance.birth.is_some_and(|birth| {
                window.excluded_items.iter().any(|excluded| {
                    excluded.rollout_id == birth.rollout_id
                        && excluded.turn_id == turn.id
                        && excluded.item_id == item.id()
                })
            });
        if !before && !excluded {
            kept.push(item);
        }
    }
    turn.items = kept;
    Ok(turn)
}

fn born_before_checkpoint(
    birth: Option<RolloutBytePosition>,
    checkpoint: ThreadHistoryCheckpoint,
    current_source: Option<ThreadId>,
) -> Result<bool, JSONRPCErrorError> {
    let birth =
        birth.ok_or_else(|| internal_error("active history item has no source position"))?;
    if Some(birth.rollout_id) != current_source {
        return Err(internal_error(
            "active history item source is not the captured source",
        ));
    }
    if birth.rollout_id == checkpoint.rollout_id {
        return Ok(birth.byte_offset < checkpoint.byte_offset);
    }
    Ok(false)
}

#[cfg(test)]
#[path = "thread_history_window_tests.rs"]
mod tests;
