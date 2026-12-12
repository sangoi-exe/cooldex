//! Local admission state for provider items while a human steer is pending.

use crate::session::session::Session;
use crate::tools::registry::ToolArgumentDiffConsumer;
use codex_protocol::ResponseItemId;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseItem;
use tokio_util::sync::CancellationToken;

pub(super) async fn should_defer_new_item(
    sess: &Session,
    sub_id: &str,
    human_input: &CancellationToken,
    draining_for_human: bool,
) -> bool {
    draining_for_human
        || human_input.is_cancelled()
        || sess
            .input_queue
            .has_pending_human_input(&sess.active_turn, sub_id)
            .await
}

#[derive(Default)]
pub(super) struct StartedItems {
    items: Vec<Option<StartedItem>>,
    current: Option<usize>,
    count: usize,
}

pub(super) struct StartedItem {
    id: Option<ResponseItemId>,
    pub(super) call_id: Option<String>,
    kind: &'static str,
    pub(super) turn_item: Option<TurnItem>,
    pub(super) streaming: bool,
    pub(super) consumer: Option<Box<dyn ToolArgumentDiffConsumer>>,
    pub(super) admitted: bool,
}

impl StartedItem {
    fn matches(&self, item: &ResponseItem) -> bool {
        if self.kind != item.item_type() {
            return false;
        }
        if let Some((started, completed)) = self.call_id.as_deref().zip(call_id(item))
            && !started.is_empty()
            && !completed.is_empty()
        {
            return started == completed;
        }
        self.id.as_ref().zip(item.id()).is_some_and(|(a, b)| a == b)
    }

    fn matches_call_delta(&self, item_id: &str, call_id: Option<&str>) -> bool {
        if !matches!(self.kind, "function_call" | "custom_tool_call") {
            return false;
        }
        if let Some((a, b)) = self.call_id.as_deref().zip(call_id)
            && !a.is_empty()
            && !b.is_empty()
        {
            return a == b;
        }
        self.id.as_ref().is_some_and(|id| id.as_str() == item_id)
    }

    pub(super) fn restore_id(&self, item: &mut ResponseItem) {
        if let Some(id) = &self.id {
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
            .any(|started| started.admitted && started.matches(item))
    }

    pub(super) fn start(&mut self, item: &ResponseItem) -> usize {
        self.track(item, true)
    }

    pub(super) fn announce_call(&mut self, item: &ResponseItem) -> usize {
        self.track(item, false)
    }

    fn track(&mut self, item: &ResponseItem, admitted: bool) -> usize {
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
            started.kind = item.item_type();
            if admitted && !started.admitted {
                started.admitted = true;
                self.count += 1;
            }
            if started.admitted {
                self.current = Some(index);
            }
            return index;
        }
        let index = self.items.len();
        self.items.push(Some(StartedItem {
            id: item.id().cloned(),
            call_id: call_id(item).map(str::to_owned),
            kind: item.item_type(),
            turn_item: None,
            streaming: false,
            consumer: None,
            admitted,
        }));
        if admitted {
            self.count += 1;
            self.current = Some(index);
        }
        index
    }

    pub(super) fn admit_call_delta(
        &mut self,
        item_id: &str,
        call_id: Option<&str>,
    ) -> Option<usize> {
        let index = self.items.iter().position(|started| {
            started
                .as_ref()
                .is_some_and(|started| started.matches_call_delta(item_id, call_id))
        })?;
        let started = self.items[index]
            .as_mut()
            .expect("announced item is present");
        if !started.admitted {
            started.admitted = true;
            self.count += 1;
        }
        self.current = Some(index);
        Some(index)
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
        self.items
            .iter_mut()
            .flatten()
            .find(|started| started.matches_call_delta(item_id, call_id))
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
        let started = self.items[index].take().expect("matched item is present");
        if started.admitted {
            self.count -= 1;
            Some(started)
        } else {
            None
        }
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
    fn an_announced_call_is_not_started_until_its_arguments() {
        let mut started = StartedItems::default();
        started.announce_call(&call("item-a", "call-a"));
        assert!(started.is_empty());
        assert!(!started.contains(&call("item-a", "call-a")));
        started.admit_call_delta("item-a", Some("call-a"));
        assert!(!started.is_empty());
        assert!(started.take(&call("item-a", "call-a")).is_some());
        assert!(started.is_empty());
    }

    #[test]
    fn unannounced_delta_does_not_start_a_call() {
        let mut started = StartedItems::default();
        assert!(started.admit_call_delta("item-a", Some("call-a")).is_none());
        assert!(started.is_empty());
    }

    #[test]
    fn argument_delta_preserves_the_announced_item_and_call_identity() {
        let mut started = StartedItems::default();
        started.announce_call(&call("server-item", "call-a"));
        assert!(started.admit_call_delta("server-item", None).is_some());
        let mut done = call("mapper-item", "call-a");
        let admitted = started.take(&done).expect("matching call id");
        admitted.restore_id(&mut done);
        assert_eq!(done.id().map(ResponseItemId::as_str), Some("server-item"));
        assert_eq!(call_id(&done), Some("call-a"));
    }
}
