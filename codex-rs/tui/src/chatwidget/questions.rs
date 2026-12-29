//! Connect the retained question editor to ordinary input delivery and queue navigation.
//! Only an accepted local send or queue operation consumes an asynchronous answer.

use super::*;
use crate::bottom_pane::QuestionSubmission;
use codex_protocol::items::AsyncUserInputQuestion;

impl ChatWidget {
    pub(crate) fn retire_archived_input(&mut self) {
        // Merge-safety anchor: only outstanding work needs recovery. Restoring an idle
        // replay-only widget would lift its delivery pause without a live attachment.
        if (self.is_user_turn_pending_or_running()
            || self.has_queued_follow_up_messages()
            || !self.input_queue.pending_steers.is_empty())
            && let Some(mut input) = self.capture_thread_input_state()
        {
            input.retire_archived_input();
            self.restore_thread_input_state(
                Some(input),
                ThreadInputStateRestoreMode {
                    preserve_in_flight_turn: false,
                },
            );
        }
        self.bottom_pane.questions = None;
        self.clear_resolved_question_notification();
        self.refresh_pending_input_preview();
        self.request_redraw();
    }

    pub(crate) fn restore_question_state(
        &mut self,
        questions: Option<crate::bottom_pane::QuestionState>,
    ) {
        if !self.has_misalignment_policy_violation() {
            self.bottom_pane.restore_questions(questions);
            self.clear_resolved_question_notification();
        }
    }

    // Merge-safety anchor: retire only the owning turn's live pages and keep typed answers outside the main composer.
    pub(super) fn retire_questions(&mut self, turn_id: Option<&str>) {
        if let Some(questions) = &mut self.bottom_pane.questions
            && questions.retire(turn_id)
        {
            self.clear_resolved_question_notification();
            self.request_redraw();
        }
    }

    pub(super) fn clear_resolved_question_notification(&mut self) {
        if matches!(
            self.pending_notification,
            Some(Notification::AsyncQuestion { .. })
        ) && self
            .bottom_pane
            .questions
            .as_ref()
            .is_none_or(|q| q.live_count() == 0)
        {
            self.pending_notification = None;
        }
    }

    pub(super) fn add_async_questions(
        &mut self,
        turn_id: &str,
        message_id: &str,
        questions: &[AsyncUserInputQuestion],
    ) {
        if self.has_misalignment_policy_violation() {
            return;
        }
        let previous_count = self.bottom_pane.question_editor().unanswered_count();
        self.bottom_pane
            .push_async_questions(turn_id, message_id, questions);
        let added_count = self.bottom_pane.question_editor().unanswered_count() - previous_count;
        if added_count > 0 {
            let title = match questions {
                [question] if !question.title.trim().is_empty() => {
                    truncate_text(question.title.trim(), /*max_graphemes*/ 30)
                }
                _ if added_count == 1 => "Question requested".to_string(),
                _ => format!("{added_count} questions requested"),
            };
            self.notify(Notification::AsyncQuestion { title });
        }
        self.refresh_pending_input_preview();
    }

    pub(super) fn handle_question_key(&mut self, key: KeyEvent) -> bool {
        if self.bottom_pane.has_active_view() {
            return false;
        }
        if key.kind == KeyEventKind::Release {
            return self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| q.expanded);
        }
        let expanded = self
            .bottom_pane
            .questions
            .as_ref()
            .is_some_and(|q| q.expanded);
        let editing = expanded
            && self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| q.handles_key_as_editing(key));
        let forward = self.chat_keymap.edit_queued_message.is_pressed(key);
        let backward = self.chat_keymap.prompt_stack_back.is_pressed(key);
        if key.kind == KeyEventKind::Press && !editing && (forward || backward) {
            if let Some(questions) = self.bottom_pane.questions.as_mut().filter(|q| q.expanded) {
                if questions.navigate(forward) {
                    self.request_redraw();
                    return true;
                }
                if backward {
                    questions.set_expanded(/*expanded*/ false);
                    self.request_redraw();
                    return true;
                }
            } else if forward
                && self.bottom_pane.no_modal_or_popup_active()
                && let Some(questions) = self
                    .bottom_pane
                    .questions
                    .as_mut()
                    .filter(|q| q.unanswered_count() > 0)
            {
                questions.set_expanded(/*expanded*/ true);
                self.request_redraw();
                return true;
            }
            if expanded
                && forward
                && !self.blocks_direct_input
                && let Some(composer) = self.pop_latest_queued_composer_state()
            {
                if let Some(questions) = &mut self.bottom_pane.questions {
                    questions.set_expanded(/*expanded*/ false);
                }
                self.restore_composer_state(composer);
                self.refresh_pending_input_preview();
                self.request_redraw();
                return true;
            }
            return expanded;
        }
        if !expanded {
            return false;
        }
        if key.code == KeyCode::Esc && self.local_settings.tui.question_esc_back && !editing {
            if let Some(questions) = &mut self.bottom_pane.questions {
                questions.set_expanded(/*expanded*/ false);
            }
        } else if key_hint::ctrl(KeyCode::Char('c')).is_press(key) {
            self.on_ctrl_c();
        } else {
            let interrupting = !editing && self.chat_keymap.interrupt_turn.is_pressed(key);
            self.bottom_pane.handle_key_event(key);
            if interrupting {
                self.pause_active_goal_for_interrupt();
            }
            let submission = self
                .bottom_pane
                .questions
                .as_mut()
                .and_then(|q| q.submission.take());
            if let Some(submission) = submission {
                let (text, queued) = match submission {
                    QuestionSubmission::Submit(text) => (text, false),
                    QuestionSubmission::Queue(text) => (text, true),
                };
                if self.blocks_direct_input {
                    self.add_error_message(PARENT_OWNED_INPUT_MESSAGE.to_string());
                    return true;
                }
                if self.has_misalignment_policy_violation() {
                    return true;
                }
                let main = self.bottom_pane.composer_draft_snapshot();
                let accepted = if queued
                    || self.input_queue.submissions_paused()
                    || self.input_queue.user_turn_pending_start
                        && !self.turn_lifecycle.agent_turn_running
                    || self.only_user_shell_commands_running()
                {
                    self.queue_user_message_with_options_and_source(
                        UserMessage::from(text),
                        QueuedInputAction::Plain,
                        Vec::new(),
                        UserMessageSource::QuestionAnswer,
                    )
                } else {
                    self.submit_user_message_with_history_and_shell_escape_policy(
                        UserMessage::from(text),
                        UserMessageHistoryRecord::UserMessageText,
                        ShellEscapePolicy::Disallow,
                        UserMessageSource::QuestionAnswer,
                    )
                    .0
                };
                if accepted {
                    if let Some(questions) = &mut self.bottom_pane.questions {
                        questions.accept_answer();
                    }
                } else if self.bottom_pane.composer_draft_snapshot() != main {
                    let cursor = main.cursor;
                    self.restore_composer_state(ThreadComposerState {
                        text: main.text,
                        shell_mode: main.shell_mode,
                        text_elements: main.text_elements,
                        local_images: main.local_images,
                        remote_image_urls: main.remote_image_urls,
                        mention_bindings: main.mention_bindings,
                        pending_pastes: main.pending_pastes,
                    });
                    self.bottom_pane.set_composer_cursor(cursor);
                }
            }
        }
        self.clear_resolved_question_notification();
        self.request_redraw();
        true
    }
}
