//! Keep historical notices and completion labels on the page that reaches their turn boundary.
//! Item IDs are unique only within their turn.

use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnItemsView;
use codex_app_server_protocol::TurnStatus;
use std::collections::HashMap;

pub(super) fn group_turn_items(
    items: Vec<(String, ThreadItemPayload)>,
    turns: &[Turn],
) -> Vec<(Vec<(String, ThreadItemPayload)>, Option<&Turn>)> {
    // Merge-safety anchor: only a page containing the last item owns the turn's terminal row.
    let boundaries: HashMap<_, _> = turns
        .iter()
        .enumerate()
        .filter_map(|(index, turn)| {
            turn.items
                .last()
                .map(|item| ((turn.id.as_str(), item.id()), index))
        })
        .collect();
    let mut groups = reached_empty_turns(turns).collect::<Vec<_>>();
    let mut pending = Vec::new();
    for (turn_id, item) in items {
        let boundary = boundaries.get(&(turn_id.as_str(), item.id())).copied();
        pending.push((turn_id, item));
        if let Some(index) = boundary {
            groups.push((std::mem::take(&mut pending), Some(&turns[index])));
            groups.extend(reached_empty_turns(&turns[index + 1..]));
        }
    }
    if !pending.is_empty() {
        groups.push((pending, None));
    }
    groups
}

// Empty turns have no last item. They follow the preceding group, or lead the final page.
// Full seeds already replayed their notices; NotLoaded headers still await an older page.
fn reached_empty_turns(
    turns: &[Turn],
) -> impl Iterator<Item = (Vec<(String, ThreadItemPayload)>, Option<&Turn>)> {
    turns
        .iter()
        .take_while(|turn| turn.items.is_empty())
        .filter(|turn| {
            turn.items_view == TurnItemsView::Summary && turn.status != TurnStatus::InProgress
        })
        .map(|turn| (Vec::new(), Some(turn)))
}

#[cfg(test)]
#[path = "history_completion_tests.rs"]
mod tests;
