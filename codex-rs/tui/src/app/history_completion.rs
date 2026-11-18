//! Separate older history at every turn boundary; only successful turns gain completion metadata.
//! A page splitting a turn only adds completion metadata when it contains that turn's last item.
//! Item IDs are unique only within their turn.

use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnStatus;
use std::collections::HashMap;

pub(super) fn group_completed_turn_items(
    items: Vec<(String, ThreadItemPayload)>,
    turns: &[Turn],
) -> Vec<(Vec<(String, ThreadItemPayload)>, Option<&Turn>)> {
    // Merge-safety anchor: paginated groups receive completion metadata only at the turn's last item and only for successful turns.
    let boundaries: HashMap<_, _> = turns
        .iter()
        .filter_map(|turn| {
            turn.items
                .last()
                .map(|item| ((turn.id.as_str(), item.id()), turn))
        })
        .collect();
    let mut groups = Vec::new();
    let mut pending = Vec::new();
    for (turn_id, item) in items {
        let boundary = boundaries.get(&(turn_id.as_str(), item.id())).copied();
        pending.push((turn_id, item));
        if let Some(turn) = boundary {
            let completed_turn = (turn.status == TurnStatus::Completed).then_some(turn);
            groups.push((std::mem::take(&mut pending), completed_turn));
        }
    }
    if !pending.is_empty() {
        groups.push((pending, None));
    }
    groups
}

#[cfg(test)]
#[path = "history_completion_tests.rs"]
mod tests;
