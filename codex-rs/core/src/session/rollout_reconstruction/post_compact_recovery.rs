use codex_history::CompactedItem;
use codex_history::HandoffPreparation;
use codex_history::RolloutItem;
use uuid::Uuid;

use crate::context::bounded_reminder;
use crate::state::PostCompactRecoveryFailureClass;
use crate::state::PostCompactRecoveryIdentity;
use crate::state::PostCompactRecoveryRuntimeState;

#[derive(Debug)]
pub(super) struct PostCompactRecoveryReplayItem<'a> {
    pub(super) index: usize,
    pub(super) item: &'a RolloutItem,
    turn_id: Option<String>,
}

impl<'a> PostCompactRecoveryReplayItem<'a> {
    pub(super) fn new(index: usize, item: &'a RolloutItem, turn_id: Option<String>) -> Self {
        Self {
            index,
            item,
            turn_id,
        }
    }
}

pub(super) fn reconstruct_post_compact_recovery(
    mut replay: Vec<PostCompactRecoveryReplayItem<'_>>,
) -> PostCompactRecoveryRuntimeState {
    replay.reverse();
    let Some((compaction_index, compacted)) =
        replay
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, replay_item)| match replay_item.item {
                RolloutItem::Compacted(compacted) => Some((index, compacted)),
                _ => None,
            })
    else {
        return if replay.iter().any(|replay_item| {
            matches!(replay_item.item, RolloutItem::PostCompactRecoveryApplied(_))
        }) {
            PostCompactRecoveryRuntimeState::Blocked(
                PostCompactRecoveryFailureClass::MalformedApplicationProof,
            )
        } else {
            PostCompactRecoveryRuntimeState::Absent
        };
    };

    if compacted.post_compact_recovery.is_none() {
        return if replay[compaction_index + 1..].iter().any(|replay_item| {
            matches!(replay_item.item, RolloutItem::PostCompactRecoveryApplied(_))
        }) {
            PostCompactRecoveryRuntimeState::Blocked(
                PostCompactRecoveryFailureClass::MalformedApplicationProof,
            )
        } else {
            PostCompactRecoveryRuntimeState::Absent
        };
    }

    let identity = match identity_from_compaction(compacted) {
        Ok(identity) => identity,
        Err(failure) => return PostCompactRecoveryRuntimeState::Blocked(failure),
    };

    if replay[..compaction_index].iter().any(|replay_item| {
        matches!(
            replay_item.item,
            RolloutItem::PostCompactRecoveryApplied(applied)
                if applied.compaction_window_id == identity.compaction_window_id
                    && applied.boundary_item_id == identity.boundary_item_id
        )
    }) {
        return PostCompactRecoveryRuntimeState::Blocked(
            PostCompactRecoveryFailureClass::MalformedApplicationProof,
        );
    }

    let applications = replay[compaction_index + 1..]
        .iter()
        .filter_map(|replay_item| match replay_item.item {
            RolloutItem::PostCompactRecoveryApplied(applied) => {
                Some((applied, replay_item.turn_id.as_deref()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let handoff_text = compacted
        .post_compact_recovery
        .as_ref()
        .and_then(|marker| marker.handoff_text.as_deref());
    if applications.is_empty() {
        return PostCompactRecoveryRuntimeState::pending(identity, handoff_text.map(str::to_owned));
    }
    for (applied, containing_turn_id) in applications {
        if applied.compaction_window_id.is_empty()
            || applied.boundary_item_id.is_empty()
            || applied.turn_id.is_empty()
            || containing_turn_id.is_none()
            || containing_turn_id != Some(applied.turn_id.as_str())
        {
            return PostCompactRecoveryRuntimeState::Blocked(
                PostCompactRecoveryFailureClass::MalformedApplicationProof,
            );
        }
        if applied.compaction_window_id != identity.compaction_window_id
            || applied.boundary_item_id != identity.boundary_item_id
        {
            return PostCompactRecoveryRuntimeState::Blocked(
                PostCompactRecoveryFailureClass::BoundaryMismatch,
            );
        }
    }
    let Some(text) = handoff_text else {
        return PostCompactRecoveryRuntimeState::Absent;
    };
    match bounded_reminder(text) {
        Ok(note) => PostCompactRecoveryRuntimeState::ReminderOnly { identity, note },
        Err(_) => {
            PostCompactRecoveryRuntimeState::Blocked(PostCompactRecoveryFailureClass::PacketCap)
        }
    }
}

pub(crate) fn identity_from_compaction(
    compacted: &CompactedItem,
) -> Result<PostCompactRecoveryIdentity, PostCompactRecoveryFailureClass> {
    let marker = compacted
        .post_compact_recovery
        .as_ref()
        .ok_or(PostCompactRecoveryFailureClass::MalformedMarker)?;
    if let Some(text) = &marker.handoff_text
        && (text.trim().is_empty() || marker.handoff_preparation != HandoffPreparation::Available)
    {
        return Err(PostCompactRecoveryFailureClass::MalformedMarker);
    }
    let compaction_window_id = compacted
        .window_id
        .as_deref()
        .filter(|window_id| is_uuid_v7(window_id))
        .ok_or(PostCompactRecoveryFailureClass::MalformedMarker)?;
    let replacement_history = compacted
        .replacement_history
        .as_deref()
        .ok_or(PostCompactRecoveryFailureClass::MalformedMarker)?;
    let boundary_item_id = replacement_history
        .last()
        .and_then(|item| item.id())
        .map(ToString::to_string)
        .filter(|boundary_item_id| !boundary_item_id.is_empty())
        .ok_or(PostCompactRecoveryFailureClass::MalformedMarker)?;
    let boundary_occurrences = replacement_history
        .iter()
        .filter(|item| {
            item.id()
                .is_some_and(|item_id| item_id.as_str() == boundary_item_id.as_str())
        })
        .count();
    if boundary_occurrences != 1 {
        return Err(PostCompactRecoveryFailureClass::MalformedMarker);
    }

    if marker.boundary_item_id.is_empty() {
        return Err(PostCompactRecoveryFailureClass::MalformedMarker);
    }
    if marker.boundary_item_id != boundary_item_id {
        return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
    }
    if let Some(first_live) = &marker.first_live_item_id {
        if marker.after_replacement || first_live.is_empty() {
            return Err(PostCompactRecoveryFailureClass::MalformedMarker);
        }
        crate::compact::undispatched_input_index(
            replacement_history.iter().map(|entry| &entry.item),
            first_live,
        )
        .map_err(|_| PostCompactRecoveryFailureClass::BoundaryMismatch)?;
    }

    Ok(PostCompactRecoveryIdentity {
        compaction_window_id: compaction_window_id.to_string(),
        boundary_item_id,
        first_live_item_id: marker.first_live_item_id.clone(),
        after_replacement: marker.after_replacement,
    })
}

fn is_uuid_v7(value: &str) -> bool {
    Uuid::parse_str(value)
        .ok()
        .is_some_and(|uuid| uuid.get_version_num() == 7)
}

#[cfg(test)]
#[path = "post_compact_recovery_tests.rs"]
mod tests;
