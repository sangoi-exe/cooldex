//! Queued user input and pending-steer state for `ChatWidget`.
//!
//! This module keeps the mutable input queues together so `ChatWidget` can
//! apply UI/protocol effects around a focused reducer-style state bag.

use std::collections::VecDeque;

use super::MessageDelivery;
use super::PendingSteer;
use super::QueuedUserMessage;
use super::UserMessage;
use super::UserMessageHistoryRecord;
use super::UserMessageSource;
use super::user_message_preview_text;
use super::user_messages::PickerInputRelease;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PendingInputPreview {
    pub(super) queued_messages: Vec<String>,
    pub(super) pending_steers: Vec<String>,
    pub(super) held_steers: Vec<String>,
    pub(super) rejected_steers: Vec<String>,
}

pub(super) enum NextInput {
    Queued(usize),
    Rejected,
}

#[derive(Debug, Default)]
pub(super) struct InputQueueState {
    pub(super) picker_input_release: Option<PickerInputRelease>,
    /// The visible draft confirmed during startup, awaiting the protected-input handoff.
    pub(super) startup_submission: Option<crate::bottom_pane::ComposerDraftSnapshot>,
    // Merge-safety anchor: turn/start can be accepted before its first notification reaches the widget.
    pub(super) accepted_turn_id: Option<String>,
    /// User inputs queued while a turn is in progress.
    pub(super) queued_user_messages: VecDeque<QueuedUserMessage>,
    /// History records for queued user messages. Slash commands such as `/goal`
    /// can render history that differs from the text submitted to core, so this
    /// stays in lockstep with `queued_user_messages`, with missing entries
    /// treated as user-message text.
    pub(super) queued_user_message_history_records: VecDeque<UserMessageHistoryRecord>,
    /// A user turn has been submitted to core, but `TurnStarted` has not arrived yet.
    pub(super) user_turn_pending_start: bool,
    pub(super) pending_user_message_client_id: Option<String>,
    /// A rejected steer precedes ordinary queued input, but not a retry the user selected with Esc.
    pub(super) rejected_steers_queue: VecDeque<UserMessage>,
    /// The origin of each rejected steer, kept in lockstep with its message.
    pub(super) rejected_steer_sources: VecDeque<UserMessageSource>,
    /// History records for rejected steers. Slash commands such as `/goal` can
    /// render history that differs from the text submitted to core, so this stays
    /// in lockstep with `rejected_steers_queue`, with missing entries treated as
    /// user-message text.
    pub(super) rejected_steer_history_records: VecDeque<UserMessageHistoryRecord>,
    /// Steers already submitted to core but not yet committed into history.
    pub(super) pending_steers: VecDeque<PendingSteer>,
    /// Exact submissions pending when the user pressed the interrupt-and-send shortcut.
    pub(super) retry_steer_ids: Vec<String>,
    pub(super) suppress_queue_autosend: bool,
    /// Hold submissions while a usage failure or backend-directed model fallback is resolved.
    pub(super) rate_limit_recovery_pending: bool,
}

impl InputQueueState {
    // Merge-safety anchor: a receipt and accepted turn identify only this submission. Shell and compact have neither.
    pub(super) fn begin_pending_start(&mut self, client_id: Option<String>) {
        self.user_turn_pending_start = true;
        self.pending_user_message_client_id = client_id;
        self.accepted_turn_id = None;
    }

    pub(super) fn clear_pending_start(&mut self) {
        self.user_turn_pending_start = false;
        self.pending_user_message_client_id = None;
        self.accepted_turn_id = None;
    }

    pub(super) fn submissions_paused(&self) -> bool {
        self.suppress_queue_autosend
    }

    pub(super) fn queue_recovery(&mut self) -> super::user_messages::QueueRecovery<'_> {
        super::user_messages::QueueRecovery {
            queue: &mut self.queued_user_messages,
            history: &mut self.queued_user_message_history_records,
            rejected: &mut self.rejected_steers_queue,
            sources: &mut self.rejected_steer_sources,
            records: &mut self.rejected_steer_history_records,
            picker: self.picker_input_release.as_mut(),
            pending: &mut self.pending_steers,
            elected: &mut self.retry_steer_ids,
        }
    }

    pub(super) fn has_retryable_steers(&self) -> bool {
        self.pending_steers
            .iter()
            .any(PendingSteer::eligible_for_retry)
    }

    pub(super) fn hold_queued_input(&mut self) {
        self.queue_recovery().hold();
    }

    pub(super) fn hold_pending_input(&mut self) {
        self.hold_queued_input();
        for steer in &mut self.pending_steers {
            steer.manual_hold = true;
        }
    }

    #[cfg(test)]
    pub(super) fn has_manual_hold(&self) -> bool {
        self.queued_user_messages
            .iter()
            .any(|message| matches!(message.delivery, MessageDelivery::Held(_)))
            || self.pending_steers.iter().any(|steer| steer.manual_hold)
    }

    // Merge-safety anchor: picker authorization and dequeue must select the same occurrence, including retries elected before an asynchronous interruption.
    pub(super) fn next_input(&self) -> Option<NextInput> {
        if let Some(index) = self
            .queued_user_messages
            .iter()
            .position(|item| matches!(item.delivery, MessageDelivery::Retry { .. }))
        {
            return Some(NextInput::Queued(index));
        }
        if !self.rejected_steers_queue.is_empty() {
            return Some(NextInput::Rejected);
        }
        self.queued_user_messages
            .iter()
            .position(QueuedUserMessage::eligible_for_submission)
            .map(NextInput::Queued)
    }

    pub(super) fn has_unconfirmed_messages(&self) -> bool {
        self.queued_user_messages
            .iter()
            .any(|message| matches!(message.delivery, MessageDelivery::Unconfirmed(_)))
    }

    pub(super) fn has_queued_follow_up_messages(&self) -> bool {
        !self.rejected_steers_queue.is_empty() || !self.queued_user_messages.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.picker_input_release = None;
        self.startup_submission = None;
        self.clear_pending_start();
        self.queued_user_messages.clear();
        self.queued_user_message_history_records.clear();
        self.rejected_steers_queue.clear();
        self.rejected_steer_sources.clear();
        self.rejected_steer_history_records.clear();
        self.pending_steers.clear();
        self.retry_steer_ids.clear();
        self.rate_limit_recovery_pending = false;
    }

    pub(super) fn preview(&self) -> PendingInputPreview {
        let queued_messages = self
            .queued_user_messages
            .iter()
            .enumerate()
            .map(|(idx, message)| {
                user_message_preview_text(
                    message,
                    self.queued_user_message_history_records.get(idx),
                )
            })
            .collect();
        let mut pending_steers = Vec::new();
        let mut held_steers = Vec::new();
        for steer in &self.pending_steers {
            let preview =
                user_message_preview_text(&steer.user_message, Some(&steer.history_record));
            if steer.eligible_for_retry() {
                pending_steers.push(preview);
            } else {
                held_steers.push(preview);
            }
        }
        let rejected_steers = self
            .rejected_steers_queue
            .iter()
            .enumerate()
            .map(|(idx, message)| {
                user_message_preview_text(message, self.rejected_steer_history_records.get(idx))
            })
            .collect();

        PendingInputPreview {
            queued_messages,
            pending_steers,
            held_steers,
            rejected_steers,
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn preview_keeps_queue_categories_separate() {
        let mut state = InputQueueState::default();
        state
            .queued_user_messages
            .push_back(UserMessage::from("queued").into());
        state
            .rejected_steers_queue
            .push_back(UserMessage::from("rejected"));
        state.pending_steers.push_back(PendingSteer {
            client_id: "test-submission".to_string(),
            manual_hold: false,
            user_message: UserMessage::from("pending"),
            history_record: UserMessageHistoryRecord::UserMessageText,
            source: UserMessageSource::Prompt,
            compare_key: crate::chatwidget::user_messages::PendingSteerCompareKey {
                message: "pending".to_string(),
                image_count: 0,
            },
        });

        assert_eq!(
            state.preview(),
            PendingInputPreview {
                queued_messages: vec!["queued".to_string()],
                pending_steers: vec!["pending".to_string()],
                held_steers: Vec::new(),
                rejected_steers: vec!["rejected".to_string()],
            }
        );
    }

    #[test]
    fn clear_resets_all_input_queues() {
        let mut state = InputQueueState::default();
        state
            .queued_user_messages
            .push_back(UserMessage::from("queued").into());
        state
            .rejected_steers_queue
            .push_back(UserMessage::from("rejected"));
        state.user_turn_pending_start = true;
        state.retry_steer_ids.push("test-submission".into());

        state.clear();

        assert!(state.queued_user_messages.is_empty());
        assert!(state.queued_user_message_history_records.is_empty());
        assert!(!state.user_turn_pending_start);
        assert!(state.rejected_steers_queue.is_empty());
        assert!(state.rejected_steer_history_records.is_empty());
        assert!(state.pending_steers.is_empty());
        assert!(state.retry_steer_ids.is_empty());
    }
}
