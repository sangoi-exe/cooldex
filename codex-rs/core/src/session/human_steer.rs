//! Local admission state for provider items while a human steer is pending.

use crate::client_common::ResponseEvent;
use crate::session::turn_context::TurnContext;
use crate::tools::parallel::ToolCallRuntime;
use crate::tools::registry::ToolArgumentDiffConsumer;
use crate::util::error_or_panic;
use codex_protocol::ResponseItemId;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_tools::ToolName;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct StartedItems {
    items: Vec<StartedItem>,
    current: Option<usize>,
    count: usize,
    human_input: CancellationToken,
    discarded_suffix: bool,
}

pub(super) struct StartedItem {
    id: Option<ResponseItemId>,
    call_id: Option<String>,
    kind: &'static str,
    streamed: Option<TurnItem>,
    consumer: Option<Box<dyn ToolArgumentDiffConsumer>>,
    admitted: bool,
}

#[derive(Default)]
pub(super) struct CompletedItem {
    pub(super) streamed: Option<TurnItem>,
    pub(super) consumer: Option<Box<dyn ToolArgumentDiffConsumer>>,
}

impl StartedItem {
    pub(super) fn prepare_streaming(
        &mut self,
        item: &ResponseItem,
        runtime: &ToolCallRuntime,
        draining_for_mailbox: bool,
        defer_for_contributors: bool,
    ) -> bool {
        // Do not start a new diff consumer during a mailbox drain. An existing consumer
        // can still report argument progress; that does not authorize tool dispatch.
        if draining_for_mailbox {
            return false;
        }
        if let ResponseItem::CustomToolCall {
            name, namespace, ..
        } = item
        {
            let tool_name = ToolName::new(namespace.clone(), name.as_str());
            self.consumer = runtime.create_diff_consumer(&tool_name);
        }
        !defer_for_contributors
    }

    pub(super) fn shown(&mut self, item: TurnItem) {
        self.streamed = Some(item);
    }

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

    fn restore_id(&self, item: &mut ResponseItem) {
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
    pub(super) fn new(human_input: &CancellationToken) -> Self {
        Self {
            human_input: human_input.clone(),
            ..Default::default()
        }
    }

    pub(super) fn discarded_suffix(&self) -> bool {
        self.discarded_suffix
    }

    fn reject_new_action(&mut self) -> bool {
        if !self.human_input.is_cancelled() {
            return false;
        }
        self.discarded_suffix = true;
        true
    }

    pub(super) fn discard_mapped(&mut self, event: &ResponseEvent) {
        match event {
            ResponseEvent::OutputItemAdded(item) => {
                let _ = self.record_added(item, /*suppressed*/ true);
            }
            ResponseEvent::OutputItemDone(_) => self.discarded_suffix = true,
            ResponseEvent::ToolCallInputDelta {
                item_id,
                call_id,
                delta,
            } if !delta.is_empty() => {
                self.discarded_suffix |= self
                    .items
                    .iter()
                    .any(|item| item.matches_call_delta(item_id, call_id.as_deref()));
            }
            _ => {}
        }
    }

    pub(super) fn added(&mut self, item: &ResponseItem) -> Option<&mut StartedItem> {
        self.record_added(item, self.human_input.is_cancelled())
    }

    // Merge-safety anchor: an empty call announcement records identity without admitting its effect before arguments start.
    fn record_added(&mut self, item: &ResponseItem, suppressed: bool) -> Option<&mut StartedItem> {
        let existing = self.matching_index(item);
        if existing.is_some_and(|index| self.items[index].admitted) {
            return None;
        }
        let admitted = match item {
            ResponseItem::FunctionCall {
                name,
                call_id,
                arguments,
                ..
            }
            | ResponseItem::CustomToolCall {
                name,
                call_id,
                input: arguments,
                ..
            } => {
                if name.is_empty() || call_id.is_empty() {
                    return None;
                }
                !arguments.is_empty()
            }
            _ => true,
        };
        if suppressed && admitted {
            self.discarded_suffix = true;
            self.current = None;
            return None;
        }
        let index = existing.unwrap_or(self.items.len());
        let started = StartedItem {
            id: item.id().cloned(),
            call_id: call_id(item).map(str::to_owned),
            kind: item.item_type(),
            streamed: None,
            consumer: None,
            admitted,
        };
        if existing.is_some() {
            self.items[index] = started;
        } else {
            self.items.push(started);
        }
        if admitted {
            self.count += 1;
            self.current = Some(index);
        }
        // A suppressed announcement is only a matcher, never a new argument consumer.
        if suppressed {
            return None;
        }
        Some(&mut self.items[index])
    }

    pub(super) fn done(&mut self, item: &mut ResponseItem) -> Option<CompletedItem> {
        let completed = if let Some(started) = self.take(item) {
            started.restore_id(item);
            CompletedItem {
                streamed: started.streamed,
                consumer: started.consumer,
            }
        } else {
            if self.reject_new_action() {
                return None;
            }
            CompletedItem::default()
        };
        Some(completed)
    }

    pub(super) fn tool_delta(
        &mut self,
        turn: &TurnContext,
        item_id: &str,
        call_id: Option<String>,
        delta: &str,
    ) -> Option<EventMsg> {
        if delta.is_empty() {
            return None;
        }
        let started = self.admit_call_delta(item_id, call_id.as_deref())?;
        let call_id = call_id.or_else(|| started.call_id.clone())?;
        started
            .consumer
            .as_mut()?
            .consume_diff(turn, call_id, delta)
    }

    pub(super) fn streaming_item_for_delta(&self, event: &str) -> Option<&TurnItem> {
        if self.is_empty() && !self.human_input.is_cancelled() {
            error_or_panic(format!("{event} without active item"));
        }
        self.current_streamed()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn matching_index(&self, item: &ResponseItem) -> Option<usize> {
        self.items.iter().position(|started| started.matches(item))
    }

    fn admit_call_delta(
        &mut self,
        item_id: &str,
        call_id: Option<&str>,
    ) -> Option<&mut StartedItem> {
        let index = self
            .items
            .iter()
            .position(|started| started.matches_call_delta(item_id, call_id))?;
        if !self.items[index].admitted && self.reject_new_action() {
            self.current = None;
            return None;
        }
        let started = &mut self.items[index];
        if !started.admitted {
            started.admitted = true;
            self.count += 1;
        }
        self.current = Some(index);
        Some(started)
    }

    pub(super) fn current_streamed(&self) -> Option<&TurnItem> {
        // Text and reasoning deltas have no item identity; during overlap they cannot be attributed, but completed items remain authoritative.
        if self.count != 1 {
            return None;
        }
        self.items[self.current?].streamed.as_ref()
    }

    fn take(&mut self, item: &ResponseItem) -> Option<StartedItem> {
        let index = self.matching_index(item)?;
        self.current = match self.current {
            Some(current) if current == index => None,
            Some(current) if current > index => Some(current - 1),
            current => current,
        };
        let started = self.items.remove(index);
        if started.admitted {
            self.count -= 1;
            Some(started)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, call_id: &str, arguments: &str) -> ResponseItem {
        serde_json::from_value(serde_json::json!({
            "type": "function_call",
            "id": id,
            "call_id": call_id,
            "name": "test",
            "arguments": arguments
        }))
        .expect("function call")
    }

    #[test]
    fn overlapping_starts_match_call_ids_before_ambiguous_item_ids() {
        let mut started = StartedItems::default();
        started.added(&call("item-a", "call-a", "{}")).unwrap();
        started.added(&call("item-b", "call-b", "{}")).unwrap();
        // A mapper can assign a different item ID on done; call ID selects the admitted call.
        let mut a = call("item-b", "call-a", "{}");
        started.done(&mut a).expect("call a");
        assert_eq!(a.id().map(ResponseItemId::as_str), Some("item-a"));
        assert!(started.take(&call("item-b", "call-c", "{}")).is_none());
        assert!(started.take(&call("item-b", "call-b", "{}")).is_some());
        assert!(started.is_empty());
    }

    #[test]
    fn an_announced_call_is_not_started_until_its_arguments() {
        let mut started = StartedItems::default();
        started.added(&call("item-a", "call-a", "")).unwrap();
        assert!(started.is_empty());
        started.admit_call_delta("item-a", Some("call-a")).unwrap();
        assert!(!started.is_empty());
        assert!(started.take(&call("item-a", "call-a", "{}")).is_some());
        assert!(started.is_empty());
    }

    #[test]
    fn unannounced_delta_does_not_start_a_call() {
        let mut started = StartedItems::default();
        assert!(started.admit_call_delta("item-a", Some("call-a")).is_none());
        assert!(started.is_empty());
    }

    #[test]
    fn suppressed_custom_announcement_only_tracks_a_valid_identity() {
        let human = CancellationToken::new();
        human.cancel();
        let mut started = StartedItems::new(&human);
        let custom = |name: &str| -> ResponseItem {
            serde_json::from_value(serde_json::json!({
                "type": "custom_tool_call", "id": "item-a", "call_id": "call-a",
                "name": name, "input": ""
            }))
            .expect("custom call")
        };
        assert!(started.added(&custom("")).is_none());
        assert!(started.admit_call_delta("item-a", None).is_none());
        assert!(!started.discarded_suffix());

        // No streamable handle escapes to create an argument consumer.
        assert!(started.added(&custom("apply_patch")).is_none());
        assert!(started.is_empty());
        assert!(started.admit_call_delta("item-b", None).is_none());
        assert!(!started.discarded_suffix());
        assert!(started.admit_call_delta("item-a", None).is_none());
        assert!(started.discarded_suffix());
    }

    #[test]
    fn argument_delta_preserves_the_announced_item_and_call_identity() {
        let mut started = StartedItems::default();
        started.added(&call("server-item", "call-a", "")).unwrap();
        assert!(started.admit_call_delta("server-item", None).is_some());
        let mut done = call("mapper-item", "call-a", "{}");
        started.done(&mut done).expect("matching call id");
        assert_eq!(done.id().map(ResponseItemId::as_str), Some("server-item"));
        assert_eq!(call_id(&done), Some("call-a"));
    }
}
