//! Local admission state for provider items while a human steer is pending.

use crate::tools::registry::ToolArgumentDiffConsumer;
use codex_protocol::ResponseItemId;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseItem;

#[derive(Default)]
pub(super) struct StartedItems {
    items: Vec<Option<StartedItem>>,
    current: Option<usize>,
    count: usize,
}

pub(super) struct StartedItem {
    id: Option<ResponseItemId>,
    pub(super) call_id: Option<String>,
    kind: Option<&'static str>,
    pub(super) turn_item: Option<TurnItem>,
    pub(super) streaming: bool,
    pub(super) consumer: Option<Box<dyn ToolArgumentDiffConsumer>>,
}

impl StartedItem {
    fn matches(&self, item: &ResponseItem) -> bool {
        if self.kind.is_some_and(|kind| kind != item.item_type()) {
            return false;
        }
        if let Some((started, completed)) = self.call_id.as_deref().zip(call_id(item))
            && !started.is_empty()
            && !completed.is_empty()
        {
            return started == completed;
        }
        if self.kind.is_none()
            && self.call_id.is_none()
            && self
                .id
                .as_ref()
                .zip(call_id(item))
                .is_some_and(|(id, call)| id.as_str() == call)
        {
            return true;
        }
        self.id.as_ref().zip(item.id()).is_some_and(|(a, b)| a == b)
    }

    pub(super) fn restore_id(&self, item: &mut ResponseItem) {
        if self.kind.is_some()
            && let Some(id) = &self.id
        {
            item.set_id(Some(id.clone()));
        }
    }
}

fn call_id(item: &ResponseItem) -> Option<&str> {
    match item {
        ResponseItem::FunctionCall { call_id, .. }
        | ResponseItem::CustomToolCall { call_id, .. } => Some(call_id),
        ResponseItem::LocalShellCall { call_id, .. }
        | ResponseItem::ToolSearchCall { call_id, .. } => call_id.as_deref(),
        _ => None,
    }
}

impl StartedItems {
    pub(super) fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub(super) fn contains(&self, item: &ResponseItem) -> bool {
        self.items
            .iter()
            .flatten()
            .any(|started| started.matches(item))
    }

    pub(super) fn was_started_by_delta(&self, item: &ResponseItem) -> bool {
        self.items
            .iter()
            .flatten()
            .any(|started| started.kind.is_none() && started.matches(item))
    }

    pub(super) fn start(&mut self, item: &ResponseItem) -> usize {
        if let Some(index) = self.items.iter().position(|started| {
            started
                .as_ref()
                .is_some_and(|started| started.matches(item))
        }) {
            let started = self.items[index].as_mut().expect("started item is present");
            started.id = item.id().cloned().or_else(|| started.id.clone());
            started.call_id = call_id(item)
                .map(str::to_owned)
                .or_else(|| started.call_id.clone());
            started.kind = Some(item.item_type());
            self.current = Some(index);
            return index;
        }
        let index = self.items.len();
        self.items.push(Some(StartedItem {
            id: item.id().cloned(),
            call_id: call_id(item).map(str::to_owned),
            kind: Some(item.item_type()),
            turn_item: None,
            streaming: false,
            consumer: None,
        }));
        self.count += 1;
        self.current = Some(index);
        index
    }

    pub(super) fn start_call_delta(&mut self, item_id: &str, call_id: Option<&str>) {
        let index = self.items.len();
        self.items.push(Some(StartedItem {
            id: (!item_id.is_empty()).then(|| ResponseItemId::from_server(item_id.to_string())),
            call_id: call_id.map(str::to_owned),
            kind: None,
            turn_item: None,
            streaming: false,
            consumer: None,
        }));
        self.count += 1;
        self.current = Some(index);
    }

    pub(super) fn get_mut(&mut self, index: usize) -> &mut StartedItem {
        self.items[index].as_mut().expect("started item is present")
    }

    pub(super) fn current(&self) -> Option<&StartedItem> {
        // Text and reasoning deltas have no item identity; during overlap they cannot be attributed, but completed items remain authoritative.
        if self.count != 1 {
            return None;
        }
        self.current.and_then(|index| self.items[index].as_ref())
    }

    pub(super) fn call_delta_mut(
        &mut self,
        item_id: &str,
        call_id: Option<&str>,
    ) -> Option<&mut StartedItem> {
        self.items.iter_mut().flatten().find(|started| {
            if let Some((a, b)) = started.call_id.as_deref().zip(call_id)
                && !a.is_empty()
                && !b.is_empty()
            {
                return a == b;
            }
            started.id.as_ref().is_some_and(|id| id.as_str() == item_id)
        })
    }

    pub(super) fn take(&mut self, item: &ResponseItem) -> Option<StartedItem> {
        let index = self.items.iter().position(|started| {
            started
                .as_ref()
                .is_some_and(|started| started.matches(item))
        })?;
        if self.current == Some(index) {
            self.current = None;
        }
        self.count -= 1;
        self.items[index].take()
    }

    pub(super) fn reject_current(&mut self) {
        self.current = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, call_id: &str) -> ResponseItem {
        serde_json::from_value(serde_json::json!({
            "type": "function_call",
            "id": id,
            "call_id": call_id,
            "name": "test",
            "arguments": "{}"
        }))
        .expect("function call")
    }

    #[test]
    fn overlapping_starts_match_call_ids_before_ambiguous_item_ids() {
        let mut started = StartedItems::default();
        started.start(&call("item-a", "call-a"));
        started.start(&call("item-b", "call-b"));
        // A mapper can assign a different item ID on done; call ID selects the admitted call.
        let a = started.take(&call("item-b", "call-a")).expect("call a");
        assert_eq!(a.call_id.as_deref(), Some("call-a"));
        assert!(started.take(&call("item-b", "call-c")).is_none());
        assert!(started.take(&call("item-b", "call-b")).is_some());
        assert!(started.is_empty());
    }

    #[test]
    fn a_delta_then_added_is_one_started_action() {
        let mut started = StartedItems::default();
        started.start_call_delta("item-a", Some("call-a"));
        started.start(&call("item-a", "call-a"));
        assert!(started.take(&call("item-a", "call-a")).is_some());
        assert!(started.is_empty());
    }

    #[test]
    fn delta_call_id_fallback_matches_later_call() {
        let mut started = StartedItems::default();
        started.start_call_delta("call-a", None);
        assert!(started.take(&call("generated-item", "call-a")).is_some());
        assert!(started.is_empty());
    }
}
