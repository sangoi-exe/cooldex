//! Bounded replay-buffer policy for per-thread app-server events.

use super::ServerNotification;
use super::ThreadBufferedEvent;
use super::ThreadEventStore;
use super::TurnStatus;
use std::borrow::Cow;

// Keep merged text finite so continued streaming still reaches bounded replay eviction.
const MAX_COALESCED_AGENT_MESSAGE_DELTA_BYTES: usize = 4 * 1024;
const MAX_BUFFERED_AGENT_MESSAGE_DELTA_BYTES: usize = 256 * 1024;

impl ThreadEventStore {
    pub(super) fn push_replay_notification(&mut self, notification: Cow<'_, ServerNotification>) {
        if let ServerNotification::AgentMessageDelta(delta) = notification.as_ref()
            && delta.delta.len() > MAX_BUFFERED_AGENT_MESSAGE_DELTA_BYTES
        {
            return;
        }

        if let ServerNotification::AgentMessageDelta(delta) = notification.as_ref()
            && let Some(ThreadBufferedEvent::Notification(previous)) = self.buffer.back_mut()
            && let ServerNotification::AgentMessageDelta(previous) = previous.as_mut()
            && previous.thread_id == delta.thread_id
            && previous.turn_id == delta.turn_id
            && previous.item_id == delta.item_id
            && previous.delta.len().saturating_add(delta.delta.len())
                <= MAX_COALESCED_AGENT_MESSAGE_DELTA_BYTES
        {
            previous.delta.push_str(&delta.delta);
            self.buffered_agent_message_delta_bytes = self
                .buffered_agent_message_delta_bytes
                .saturating_add(delta.delta.len());
            self.evict_overflowing_events();
            return;
        }

        self.push_buffered_event(ThreadBufferedEvent::Notification(Box::new(
            notification.into_owned(),
        )));
    }

    pub(super) fn push_buffered_event(&mut self, event: ThreadBufferedEvent) {
        if let ThreadBufferedEvent::Notification(notification) = &event
            && let ServerNotification::AgentMessageDelta(delta) = notification.as_ref()
        {
            self.buffered_agent_message_delta_bytes = self
                .buffered_agent_message_delta_bytes
                .saturating_add(delta.delta.len());
        }
        // Merge-safety anchor: an offscreen turn may have no loaded header. Settle its parked input before a receipt or terminal can fall out of the buffer.
        if let Some(input) = self.input_state.as_mut()
            && let ThreadBufferedEvent::Notification(notification) = &event
            && matches!(
                notification.as_ref(),
                ServerNotification::TurnCompleted(_)
                    | ServerNotification::ItemStarted(_)
                    | ServerNotification::ItemCompleted(_)
            )
        {
            Self::settle_replay_input(std::iter::empty(), std::iter::once(&event), input);
        }
        self.buffer.push_back(event);
        self.evict_overflowing_events();
    }

    fn evict_overflowing_events(&mut self) {
        while self.buffer.len() > self.capacity
            || self.buffered_agent_message_delta_bytes > MAX_BUFFERED_AGENT_MESSAGE_DELTA_BYTES
        {
            let Some(removed) = self.buffer.pop_front() else {
                break;
            };
            match removed {
                ThreadBufferedEvent::Notification(notification) => match *notification {
                    ServerNotification::AgentMessageDelta(delta) => {
                        self.buffered_agent_message_delta_bytes = self
                            .buffered_agent_message_delta_bytes
                            .saturating_sub(delta.delta.len());
                    }
                    ServerNotification::TurnStarted(started)
                        if self.active_turn_id() == Some(&started.turn.id) =>
                    {
                        self.evicted_active_turn = Some(Box::new(started.turn));
                    }
                    ServerNotification::TurnCompleted(done)
                        if done.turn.status != TurnStatus::InProgress =>
                    {
                        // Merge-safety anchor: once the terminal leaves the buffer, the original header must not reclaim a newer turn's replay. Keep its loaded items and paging boundary.
                        if let Some(header) = self.turns.iter_mut().find(|turn| {
                            turn.id == done.turn.id && turn.status == TurnStatus::InProgress
                        }) {
                            header.status = done.turn.status;
                            header.error = done.turn.error;
                            header.completed_at = done.turn.completed_at;
                            header.duration_ms = done.turn.duration_ms;
                        }
                    }
                    _ => {}
                },
                ThreadBufferedEvent::Request(request) => self
                    .pending_interactive_replay
                    .note_evicted_server_request(request.as_ref()),
                ThreadBufferedEvent::HistoryEntryResponse(_)
                | ThreadBufferedEvent::FeedbackSubmission(_) => {}
            }
        }
    }
}

#[cfg(test)]
#[path = "thread_event_buffer_tests.rs"]
mod tests;
