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
use core::arch::asm;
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
        // An existing consumer can still report argument progress in a mail drain.
        // SAFETY: only scalar flags are read. Consumer construction is a Rust effect.
        let show = 'presentation: {
            unsafe {
                asm!(
                    "test {mail}, {mail}",
                    "jnz {skip}",
                    "test {defer}, {defer}",
                    "jnz {delay}",
                    "jmp {show}",
                    mail = in(reg_byte) draining_for_mailbox as u8,
                    defer = in(reg_byte) defer_for_contributors as u8,
                    skip = label { return false; },
                    delay = label { break 'presentation false; },
                    show = label { break 'presentation true; },
                    options(noreturn, nomem, nostack)
                )
            }
        };
        if let ResponseItem::CustomToolCall {
            name, namespace, ..
        } = item
        {
            let tool_name = ToolName::new(namespace.clone(), name.as_str());
            self.consumer = runtime.create_diff_consumer(&tool_name);
        }
        show
    }

    pub(super) fn shown(&mut self, item: TurnItem) {
        self.streamed = Some(item);
    }

    fn matches(&self, item: &ResponseItem) -> bool {
        self.kind == item.item_type()
            && self.matches_identity(item.id().map(ResponseItemId::as_str), call_id(item))
    }

    fn matches_call_delta(&self, item_id: &str, call_id: Option<&str>) -> bool {
        matches!(self.kind, "function_call" | "custom_tool_call")
            && self.matches_identity(Some(item_id), call_id)
    }

    fn matches_identity(&self, item_id: Option<&str>, call_id: Option<&str>) -> bool {
        let started = self.call_id.as_deref().unwrap_or_default();
        let incoming = call_id.unwrap_or_default();
        // SAFETY: the scalar lengths only select the exact Rust string lookup.
        unsafe {
            asm!(
                "test {started}, {started}",
                "jz {by_item}",
                "test {incoming}, {incoming}",
                "jnz {by_call}",
                "jmp {by_item}",
                started = in(reg) started.len(),
                incoming = in(reg) incoming.len(),
                by_call = label { return started == incoming; },
                by_item = label { return self.id.as_ref().is_some_and(|id| Some(id.as_str()) == item_id); },
                options(noreturn, nomem, nostack)
            )
        }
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

#[derive(Clone, Copy)]
enum Frame {
    OtherAdded,
    OtherDone,
    Added,
    Call,
    Arguments,
    Done,
}

impl Frame {
    fn for_item(self, item: &ResponseItem) -> Self {
        match (self, item) {
            (Self::Added, ResponseItem::Other) => Self::OtherAdded,
            (Self::Done, ResponseItem::Other) => Self::OtherDone,
            _ => self,
        }
    }
}

enum Admission {
    Ignore,
    Remember,
    Announce,
    Start,
    Resume,
    Discard,
}

// Merge-safety anchor: stopped mappers can carry actual argument bytes or Done.
// A steer preserves admitted work, but a stopped mapper cannot resume it.
impl StartedItems {
    fn admission(
        &self,
        frame: Frame,
        index: Option<usize>,
        stopped: bool,
        call: Option<(&str, &str)>,
        arguments: &str,
    ) -> Admission {
        let (name, id) = call.unwrap_or_default();
        // SAFETY: read-only scalar inputs. All paths leave through declared labels.
        unsafe {
            asm!(
                // An unknown item never opens work. Its ordinary live Done still goes to raw-event subscribers.
                "cmp {frame}, {other_added}",
                "je {ignore}",
                "cmp {frame}, {other_done}",
                "jne 8f",
                "test {stopped}, {stopped}",
                "jnz {ignore}",
                "test {human}, {human}",
                "jnz {ignore}",
                "jmp {start}",
                "8:",
                "cmp {frame}, {arguments_frame}",
                "jne 2f",
                "test {arguments}, {arguments}",
                "jz {ignore}",
                "test {known}, {known}",
                "jz {ignore}",
                "jmp 3f",
                "2:",
                "cmp {frame}, {done}",
                "jne 4f",
                "3:",
                "test {stopped}, {stopped}",
                "jnz {discard}",
                "test {active}, {active}",
                "jnz {resume}",
                "jmp 6f",
                "4:",
                "test {active}, {active}",
                "jnz {ignore}",
                "cmp {frame}, {call}",
                "jne 5f",
                "test {name}, {name}",
                "jz {ignore}",
                "test {id}, {id}",
                "jz {ignore}",
                "test {arguments}, {arguments}",
                "jz 7f",
                "5:",
                "test {stopped}, {stopped}",
                "jnz {discard}",
                "6:",
                "test {human}, {human}",
                "jnz {discard}",
                "jmp {start}",
                "7:",
                "test {stopped}, {stopped}",
                "jnz {remember}",
                "test {human}, {human}",
                "jnz {remember}",
                "jmp {announce}",
                frame = in(reg_byte) frame as u8,
                other_added = const Frame::OtherAdded as u8,
                other_done = const Frame::OtherDone as u8,
                call = const Frame::Call as u8,
                arguments_frame = const Frame::Arguments as u8,
                done = const Frame::Done as u8,
                known = in(reg_byte) index.is_some() as u8,
                active = in(reg_byte) index.is_some_and(|i| self.items[i].admitted) as u8,
                human = in(reg_byte) self.human_input.is_cancelled() as u8,
                stopped = in(reg_byte) stopped as u8,
                name = in(reg) name.len(),
                id = in(reg) id.len(),
                arguments = in(reg) arguments.len(),
                ignore = label { return Admission::Ignore; },
                remember = label { return Admission::Remember; },
                announce = label { return Admission::Announce; },
                start = label { return Admission::Start; },
                resume = label { return Admission::Resume; },
                discard = label { return Admission::Discard; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(super) fn new(human_input: &CancellationToken) -> Self {
        Self {
            human_input: human_input.clone(),
            ..Default::default()
        }
    }

    pub(super) fn discarded_suffix(&self) -> bool {
        self.discarded_suffix
    }

    pub(super) fn discard_mapped(&mut self, event: &ResponseEvent) {
        match event {
            ResponseEvent::OutputItemAdded(item) => {
                let _ = self.record_added(item, /*stopped*/ true);
            }
            ResponseEvent::OutputItemDone(item) => {
                let action = self.admission(Frame::Done.for_item(item), None, true, None, "");
                self.discarded_suffix |= matches!(action, Admission::Discard);
            }
            ResponseEvent::ToolCallInputDelta {
                item_id,
                call_id,
                delta,
            } => {
                let index = self.delta_index(item_id, call_id.as_deref());
                let action = self.admission(Frame::Arguments, index, true, None, delta);
                self.discarded_suffix |= matches!(action, Admission::Discard);
            }
            _ => {}
        }
    }

    pub(super) fn added(&mut self, item: &ResponseItem) -> Option<&mut StartedItem> {
        self.record_added(item, /*stopped*/ false)
    }

    // Merge-safety anchor: an empty call announcement records identity without admitting its effect before arguments start.
    fn record_added(&mut self, item: &ResponseItem, stopped: bool) -> Option<&mut StartedItem> {
        let existing = self.matching_index(item);
        let action = match item {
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
            } => self.admission(
                Frame::Call,
                existing,
                stopped,
                Some((name, call_id)),
                arguments,
            ),
            _ => self.admission(Frame::Added.for_item(item), existing, stopped, None, ""),
        };
        let admitted = match action {
            Admission::Ignore => return None,
            Admission::Discard => {
                self.discarded_suffix = true;
                self.current = None;
                return None;
            }
            Admission::Remember | Admission::Announce => false,
            Admission::Start => true,
            Admission::Resume => unreachable!("an Added frame cannot resume a call"),
        };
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
        if matches!(action, Admission::Remember) {
            return None;
        }
        Some(&mut self.items[index])
    }

    pub(super) fn done(&mut self, item: &mut ResponseItem) -> Option<CompletedItem> {
        let index = self.matching_index(item);
        let action = self.admission(Frame::Done.for_item(item), index, false, None, "");
        let started = index.map(|index| self.remove(index));
        match action {
            Admission::Ignore => None,
            Admission::Resume => {
                let started = started.expect("resuming an admitted item");
                started.restore_id(item);
                Some(CompletedItem {
                    streamed: started.streamed,
                    consumer: started.consumer,
                })
            }
            Admission::Start => Some(CompletedItem::default()),
            Admission::Discard => {
                self.discarded_suffix = true;
                None
            }
            _ => unreachable!("invalid Done transition"),
        }
    }

    pub(super) fn tool_delta(
        &mut self,
        turn: &TurnContext,
        item_id: &str,
        call_id: Option<String>,
        delta: &str,
    ) -> Option<EventMsg> {
        let started = self.admit_call_delta(item_id, call_id.as_deref(), delta)?;
        let call_id = call_id.or_else(|| started.call_id.clone())?;
        started
            .consumer
            .as_mut()?
            .consume_diff(turn, call_id, delta)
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
        delta: &str,
    ) -> Option<&mut StartedItem> {
        let index = self.delta_index(item_id, call_id);
        let action = self.admission(Frame::Arguments, index, false, None, delta);
        match action {
            Admission::Ignore => return None,
            Admission::Discard => {
                self.discarded_suffix = true;
                self.current = None;
                return None;
            }
            Admission::Start | Admission::Resume => {}
            Admission::Announce | Admission::Remember => {
                unreachable!("invalid argument transition")
            }
        }
        let index = index.expect("admitted argument has a matching announcement");
        let started = &mut self.items[index];
        if matches!(action, Admission::Start) {
            started.admitted = true;
            self.count += 1;
        }
        self.current = Some(index);
        Some(started)
    }

    pub(super) fn current_streamed(&self, event: Option<&str>) -> Option<&TurnItem> {
        // Text and reasoning deltas have no identity. During overlap only completed
        // items are authoritative. A keyed summary can also arrive without a start.
        // SAFETY: only scalar observations are read; Rust owns the indexed lookup.
        unsafe {
            asm!(
                "cmp {count}, 1",
                "je {current}",
                "ja {skip}",
                "test {human}, {human}",
                "jnz {skip}",
                "jmp {missing}",
                count = in(reg) self.count,
                human = in(reg_byte) self.human_input.is_cancelled() as u8,
                current = label { return self.items[self.current?].streamed.as_ref(); },
                skip = label { return None; },
                missing = label {
                    if let Some(event) = event {
                        error_or_panic(format!("{event} without active item"));
                    }
                    return None;
                },
                options(noreturn, nomem, nostack)
            )
        }
    }

    fn delta_index(&self, item_id: &str, call_id: Option<&str>) -> Option<usize> {
        self.items
            .iter()
            .position(|started| started.matches_call_delta(item_id, call_id))
    }

    fn remove(&mut self, index: usize) -> StartedItem {
        self.current = match self.current {
            Some(current) if current == index => None,
            Some(current) if current > index => Some(current - 1),
            current => current,
        };
        let started = self.items.remove(index);
        if started.admitted {
            self.count -= 1;
        }
        started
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
        assert!(started.done(&mut call("item-b", "call-c", "{}")).is_some());
        assert!(!started.is_empty());
        assert!(started.done(&mut call("item-b", "call-b", "{}")).is_some());
        assert!(started.is_empty());
    }

    #[test]
    fn an_announced_call_is_not_started_until_its_arguments() {
        let mut started = StartedItems::default();
        started.added(&call("item-a", "call-a", "")).unwrap();
        assert!(started.is_empty());
        assert!(
            started
                .admit_call_delta("item-a", Some("call-a"), "")
                .is_none()
        );
        assert!(started.is_empty());
        started
            .admit_call_delta("item-a", Some("call-a"), "{")
            .unwrap();
        assert!(!started.is_empty());
        assert!(started.done(&mut call("item-a", "call-a", "{}")).is_some());
        assert!(started.is_empty());
    }

    #[test]
    fn unannounced_delta_does_not_start_a_call() {
        let mut started = StartedItems::default();
        assert!(
            started
                .admit_call_delta("item-a", Some("call-a"), "{")
                .is_none()
        );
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
        assert!(started.admit_call_delta("item-a", None, "{").is_none());
        assert!(!started.discarded_suffix());

        // No streamable handle escapes to create an argument consumer.
        assert!(started.added(&custom("apply_patch")).is_none());
        assert!(started.is_empty());
        assert!(started.admit_call_delta("item-b", None, "{").is_none());
        assert!(!started.discarded_suffix());
        assert!(started.admit_call_delta("item-a", None, "{").is_none());
        assert!(started.discarded_suffix());
    }

    #[test]
    fn argument_delta_preserves_the_announced_item_and_call_identity() {
        let mut started = StartedItems::default();
        started.added(&call("server-item", "call-a", "")).unwrap();
        assert!(started.admit_call_delta("server-item", None, "{").is_some());
        let mut done = call("mapper-item", "call-a", "{}");
        started.done(&mut done).expect("matching call id");
        assert_eq!(done.id().map(ResponseItemId::as_str), Some("server-item"));
        assert_eq!(call_id(&done), Some("call-a"));
    }
}
