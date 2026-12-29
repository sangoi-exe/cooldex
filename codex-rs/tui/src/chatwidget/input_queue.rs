//! Queued user input and pending-steer state for `ChatWidget`.
//!
//! This module keeps the mutable input queues together so `ChatWidget` can
//! apply UI/protocol effects around a focused reducer-style state bag.

use std::collections::VecDeque;

use super::MessageDelivery;
use super::PendingSteer;
use super::QueuedUserMessage;
use super::user_message_preview_text;
use super::user_messages::PickerInputRelease;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PendingInputPreview {
    pub(super) queued_messages: Vec<String>,
    pub(super) pending_steers: Vec<String>,
    pub(super) held_steers: Vec<String>,
    pub(super) rejected_steers: Vec<String>,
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
    /// A user turn has been submitted to core, but `TurnStarted` has not arrived yet.
    pub(super) user_turn_pending_start: bool,
    pub(super) pending_user_message_client_id: Option<String>,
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
    pub(super) fn next_input(&self) -> Option<usize> {
        self.queued_user_messages
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.eligible_for_submission())
            .min_by_key(|(_, entry)| match entry.delivery {
                MessageDelivery::Retry { .. } => 0,
                _ if entry.rejected => 1,
                _ => 2,
            })
            .map(|(index, _)| index)
    }

    pub(super) fn reject(&mut self, steer: PendingSteer) {
        let delivery = if steer.manual_hold {
            MessageDelivery::Held(None)
        } else {
            MessageDelivery::Unsent
        };
        let index = self
            .queued_user_messages
            .iter()
            .rposition(|entry| entry.rejected)
            .map_or(0, |index| index + 1);
        self.queued_user_messages.insert(
            index,
            QueuedUserMessage {
                rejected: true,
                ..steer.into_queued(|_| delivery)
            },
        );
    }

    pub(super) fn has_unconfirmed_messages(&self) -> bool {
        self.queued_user_messages
            .iter()
            .any(|message| matches!(message.delivery, MessageDelivery::Unconfirmed(_)))
    }

    pub(super) fn has_queued_follow_up_messages(&self) -> bool {
        !self.queued_user_messages.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.picker_input_release = None;
        self.startup_submission = None;
        self.clear_pending_start();
        self.queued_user_messages.clear();
        self.pending_steers.clear();
        self.retry_steer_ids.clear();
        self.rate_limit_recovery_pending = false;
    }

    pub(super) fn preview(&self) -> PendingInputPreview {
        let mut queued_messages = Vec::new();
        let mut rejected_steers = Vec::new();
        for message in &self.queued_user_messages {
            let preview = user_message_preview_text(message, Some(&message.history_record));
            if message.active_rejection() {
                rejected_steers.push(preview);
            } else {
                queued_messages.push(preview);
            }
        }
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
    use crate::chatwidget::UserMessage;
    use crate::chatwidget::UserMessageHistoryRecord;
    use crate::chatwidget::UserMessageSource;

    #[test]
    fn preview_keeps_queue_categories_separate() {
        let mut state = InputQueueState::default();
        state
            .queued_user_messages
            .push_back(UserMessage::from("queued").into());
        state.queued_user_messages.push_back(QueuedUserMessage {
            rejected: true,
            ..QueuedUserMessage::new(
                UserMessage::from("rejected"),
                crate::bottom_pane::QueuedInputAction::Literal,
            )
        });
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
        state.queued_user_messages.push_back(QueuedUserMessage {
            rejected: true,
            ..QueuedUserMessage::new(
                UserMessage::from("rejected"),
                crate::bottom_pane::QueuedInputAction::Literal,
            )
        });
        state.user_turn_pending_start = true;
        state.retry_steer_ids.push("test-submission".into());

        state.clear();

        assert!(state.queued_user_messages.is_empty());
        assert!(!state.user_turn_pending_start);
        assert!(state.pending_steers.is_empty());
        assert!(state.retry_steer_ids.is_empty());
    }
}
