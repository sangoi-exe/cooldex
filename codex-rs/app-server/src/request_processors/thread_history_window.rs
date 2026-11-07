use super::*;
use codex_app_server_protocol::ThreadHistoryCheckpoint;
use codex_app_server_protocol::ThreadHistoryExcludedItem;
use codex_app_server_protocol::ThreadHistoryItemIdSource;
use codex_app_server_protocol::ThreadHistoryTurnSnapshot;
use codex_app_server_protocol::ThreadHistoryWindow;
use codex_app_server_protocol::ThreadResumeHistoryWindow;
use codex_protocol::protocol::RolloutBytePosition;
use codex_rollout::RolloutRecordSpan;
use codex_rollout::RolloutRecorder;

pub(in crate::request_processors) struct LegacyHistory {
    pub(in crate::request_processors) items: Vec<RolloutItem>,
    pub(in crate::request_processors) turns: Vec<Turn>,
    pub(in crate::request_processors) unfiltered_turns: Vec<Turn>,
}

pub(in crate::request_processors) struct WindowedResume {
    pub(in crate::request_processors) window: ThreadHistoryWindow,
    pub(in crate::request_processors) active_turn: Option<Turn>,
    pub(in crate::request_processors) legacy_turns: Option<Vec<Turn>>,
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
    let paginated = matches!(
        pending.config_snapshot.history_mode,
        ThreadHistoryMode::Paginated
    );
    let choice = pending
        .history_window
        .as_ref()
        .ok_or_else(|| internal_error("windowed resume has no window choice"))?;
    let window = match choice {
        ThreadResumeHistoryWindow::Resolved { window } => window.clone(),
        ThreadResumeHistoryWindow::LatestCompaction => {
            let frontier = frontier
                .ok_or_else(|| internal_error("cannot capture a rollout source for history"))?;
            let checkpoint = if paginated {
                store
                    .latest_paginated_compacted_checkpoint(thread_id, frontier)
                    .await
                    .map_err(paginated_history_list_error)?
            } else {
                let path = pending
                    .history_source_path
                    .as_deref()
                    .ok_or_else(|| internal_error("Legacy resume has no rollout path"))?;
                latest_legacy_checkpoint(path, thread_id, frontier).await?
            };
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

    let mut legacy_turns = None;
    let mut legacy_unfiltered_turns = None;
    if paginated {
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
    } else {
        let path = pending
            .history_source_path
            .as_deref()
            .ok_or_else(|| internal_error("Legacy resume has no rollout path"))?;
        let history = load_legacy_history(path, thread_id, &window).await?;
        pending.history_items = history.items;
        legacy_turns = Some(history.turns);
        legacy_unfiltered_turns = Some(history.unfiltered_turns);
    }

    let cold_usage_history = pending
        .cold_resume_history
        .as_deref()
        .filter(|_| !paginated || pending.thread_summary.forked_from_id.is_none());
    let replay_usage = pending.include_turns || (paginated && cold_usage_history.is_some());
    let token_usage_turn_id = if replay_usage {
        let turns = if paginated && pending.include_turns {
            super::thread_history_pages::paginated_full_turns(store, thread_id, None).await?
        } else if paginated {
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
        } else {
            legacy_unfiltered_turns
                .ok_or_else(|| internal_error("Legacy resume has no unfiltered replay"))?
        };
        let history = cold_usage_history.unwrap_or(&pending.history_items);
        Some(restored_token_usage_turn_id(history, &turns))
    } else {
        None
    };
    Ok(WindowedResume {
        window,
        active_turn,
        legacy_turns,
        token_usage_turn_id,
    })
}

pub(super) fn legacy_source_id(
    path: &Path,
    thread_id: ThreadId,
) -> Result<ThreadId, JSONRPCErrorError> {
    codex_thread_store::rollout_id_from_path_or_legacy_thread_id(
        path,
        thread_id,
        ThreadHistoryMode::Legacy,
    )
    .map_err(|err| internal_error(format!("failed to identify rollout source: {err}")))
}

pub(in crate::request_processors) async fn latest_legacy_checkpoint(
    path: &Path,
    thread_id: ThreadId,
    frontier: RolloutBytePosition,
) -> Result<Option<ThreadHistoryCheckpoint>, JSONRPCErrorError> {
    let rollout_id = legacy_source_id(path, thread_id)?;
    if rollout_id != frontier.rollout_id {
        return Err(internal_error(
            "captured source does not match Legacy rollout",
        ));
    }
    let (records, _, _) =
        RolloutRecorder::load_rollout_items_with_positions(path, Some(frontier.byte_offset))
            .await
            .map_err(|err| internal_error(format!("failed to load Legacy rollout: {err}")))?;
    Ok(records.into_iter().rev().find_map(|(span, item)| {
        matches!(item, RolloutItem::Compacted(_)).then_some(ThreadHistoryCheckpoint {
            rollout_id,
            byte_offset: span.byte_end,
            ordinal: None,
        })
    }))
}

pub(in crate::request_processors) async fn load_legacy_history(
    path: &Path,
    thread_id: ThreadId,
    window: &ThreadHistoryWindow,
) -> Result<LegacyHistory, JSONRPCErrorError> {
    let rollout_id = legacy_source_id(path, thread_id)?;
    let (records, _, _) = RolloutRecorder::load_rollout_items_with_positions(path, None)
        .await
        .map_err(|err| internal_error(format!("failed to load Legacy rollout: {err}")))?;
    let items = records.iter().map(|(_, item)| item.clone()).collect();
    let (turns, unfiltered_turns) = legacy_turns(&records, rollout_id, window)?;
    Ok(LegacyHistory {
        items,
        turns,
        unfiltered_turns,
    })
}

fn legacy_turns(
    records: &[(RolloutRecordSpan, RolloutItem)],
    rollout_id: ThreadId,
    window: &ThreadHistoryWindow,
) -> Result<(Vec<Turn>, Vec<Turn>), JSONRPCErrorError> {
    if let Some(checkpoint) = window.checkpoint
        && (checkpoint.rollout_id != rollout_id || checkpoint.ordinal.is_some())
    {
        return Err(invalid_request(
            "checkpoint does not identify this Legacy rollout",
        ));
    }
    let mut builder = ThreadHistoryBuilder::new();
    let mut cut_turn_start = None;
    for (span, item) in records {
        let Some(admitted) = persisted_rollout_item(item, ThreadHistoryMode::Legacy) else {
            continue;
        };
        builder.handle_rollout_item(
            admitted.as_ref(),
            Some(RolloutBytePosition {
                rollout_id,
                byte_offset: span.byte_start,
            }),
        );
        if window.checkpoint.is_some_and(|checkpoint| {
            checkpoint.byte_offset == span.byte_end
                && matches!(admitted.as_ref(), RolloutItem::Compacted(_))
        }) {
            cut_turn_start = builder.active_turn_start_index();
        }
    }
    if window.checkpoint.is_some() && cut_turn_start.is_none() {
        return Err(invalid_request(
            "Legacy checkpoint is not present in the rollout",
        ));
    }
    let snapshots = builder.finish_with_births();
    let unfiltered_turns = snapshots
        .iter()
        .map(|snapshot| snapshot.turn.clone())
        .collect();
    let mut turns = Vec::new();
    for snapshot in snapshots {
        let starts_before_cut =
            cut_turn_start.is_some_and(|start| snapshot.rollout_start_index < start);
        let turn = filter_snapshot(snapshot, window, Some(rollout_id))?;
        if !starts_before_cut || !turn.items.is_empty() {
            turns.push(turn);
        }
    }
    Ok((turns, unfiltered_turns))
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
