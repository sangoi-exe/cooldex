//! Input queue restore and thread-input snapshot behavior for `ChatWidget`.

use std::collections::HashSet;

use codex_protocol::models::local_image_label_text;

use crate::bottom_pane::ComposerDraftSnapshot;
use crate::bottom_pane::KillBufferSnapshot;
use crate::bottom_pane::MentionUsage;
use crate::bottom_pane::ShellPrefixHandling;

use super::input_queue::NextInput;
use super::user_messages::remap_colliding_paste_placeholders;
use super::*;

impl ChatWidget {
    pub(crate) fn mention_usage_mut(&mut self) -> &mut MentionUsage {
        self.bottom_pane.mention_usage_mut()
    }

    pub(crate) fn take_kill_buffer_snapshot(&mut self) -> KillBufferSnapshot {
        self.bottom_pane.take_kill_buffer_snapshot()
    }

    pub(crate) fn restore_kill_buffer_snapshot(&mut self, snapshot: KillBufferSnapshot) {
        self.bottom_pane.restore_kill_buffer_snapshot(snapshot);
    }

    pub(crate) fn composer_draft_snapshot(&mut self) -> ComposerDraftSnapshot {
        self.bottom_pane.flush_pending_composer_input();
        let mut draft = self.bottom_pane.composer_draft_snapshot();
        // This snapshot comes from an active host, where disabled shell commands
        // also mean a leading bang was entered literally.
        draft.shell_mode = Some(draft.shell_mode.unwrap_or(false));
        draft
    }

    /// Restore the exact draft entered before the fully initialized composer became available.
    pub(crate) fn restore_startup_draft(&mut self, draft: ComposerDraftSnapshot) {
        self.bottom_pane
            .inherit_startup_sparkle(draft.sparkle_draft);
        let existing_draft = self.bottom_pane.composer_draft_snapshot();
        let existing_cursor = existing_draft.cursor;
        let existing_message = UserMessage {
            text: existing_draft.text,
            text_elements: existing_draft.text_elements,
            local_images: existing_draft.local_images,
            remote_image_urls: existing_draft.remote_image_urls,
            mention_bindings: existing_draft.mention_bindings,
        };
        let existing_has_content =
            !self.bottom_pane.composer_is_empty() || !existing_draft.pending_pastes.is_empty();

        let startup_message = UserMessage {
            text: draft.text,
            text_elements: draft.text_elements,
            local_images: draft.local_images,
            remote_image_urls: draft.remote_image_urls,
            mention_bindings: draft.mention_bindings,
        };
        let startup_has_content = !startup_message.text.is_empty()
            || !startup_message.local_images.is_empty()
            || !startup_message.remote_image_urls.is_empty()
            || !draft.pending_pastes.is_empty();
        let startup_undo = (startup_has_content && !self.local_settings.tui.vim_mode_default)
            .then(|| self.bottom_pane.startup_undo_draft())
            .flatten();

        let cursor = if existing_has_content && startup_has_content {
            let mut used_paste_placeholders = HashSet::new();
            let (existing_message, mut pending_pastes) = remap_colliding_paste_placeholders(
                existing_message,
                existing_draft.pending_pastes,
                &mut used_paste_placeholders,
            );
            let startup_offset = existing_message.text.len().saturating_add(1);
            let preceding_text_element = startup_message
                .text_elements
                .iter()
                .enumerate()
                .take_while(|(_, element)| element.byte_range.end <= draft.cursor)
                .last()
                .map(|(index, element)| (index, element.byte_range.end));
            let (startup_message, startup_pending_pastes) = remap_colliding_paste_placeholders(
                startup_message,
                draft.pending_pastes,
                &mut used_paste_placeholders,
            );
            let cursor_adjustment = preceding_text_element.map_or(0, |(index, original_end)| {
                startup_message.text_elements[index]
                    .byte_range
                    .end
                    .saturating_sub(original_end)
            });
            pending_pastes.extend(startup_pending_pastes);
            self.restore_composer_state(Self::composer_state_from_user_message(
                merge_user_messages(vec![existing_message, startup_message]),
                pending_pastes,
                existing_draft.shell_mode,
            ));
            startup_offset
                .saturating_add(draft.cursor)
                .saturating_add(cursor_adjustment)
        } else if existing_has_content || !startup_has_content {
            existing_cursor
        } else {
            self.restore_composer_state(Self::composer_state_from_user_message(
                startup_message,
                draft.pending_pastes,
                draft.shell_mode,
            ));
            draft.cursor
        };
        if let Some(destination) = startup_undo {
            self.bottom_pane.record_startup_undo(destination);
        }
        self.bottom_pane.set_composer_cursor(cursor);
        self.bottom_pane.restore_startup_composer_state(
            draft.last_composer_activity_at,
            draft.startup_local_history,
        );
        if startup_has_content && self.local_settings.tui.vim_mode_default {
            self.bottom_pane.enable_vim_in_insert_mode();
        }
        crate::startup_recovery::handed_off(|| self.bottom_pane.composer_recovery_snapshot());
    }

    /// Includes protected prompts deferred by streaming or the approval idle timer.
    pub(crate) fn has_pending_protected_request(&self) -> bool {
        self.bottom_pane.has_pending_approval() || self.interrupts.has_pending_prompt()
    }

    /// Transfer startup input only after protected views and required sandbox setup finish.
    pub(crate) fn restore_startup_draft_when_ready(
        &mut self,
        pending_draft: &mut Option<ComposerDraftSnapshot>,
    ) {
        if let Some(draft) = pending_draft.as_ref() {
            self.bottom_pane
                .inherit_startup_sparkle(draft.sparkle_draft);
        }
        if self.has_active_view()
            || self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| q.expanded)
            || self.has_pending_protected_request()
            || !self.bottom_pane.composer_input_enabled()
        {
            return;
        }
        #[cfg(any(target_os = "windows", test))]
        if self.windows_sandbox_host == crate::app::WindowsSandboxHost::Local
            && (self.windows_sandbox_local_server
                && self.windows_sandbox_config.requirements.is_none()
                || self.elevated_windows_sandbox_setup_required())
        {
            return;
        }
        if let Some(draft) = pending_draft.take() {
            self.restore_startup_draft(draft);
        }
    }

    pub(crate) fn set_initial_user_message_submit_suppressed(&mut self, suppressed: bool) {
        self.suppress_initial_user_message_submit = suppressed;
    }

    pub(crate) fn submit_initial_user_message_if_pending(&mut self) {
        self.submit_initial_user_message_for_picker(None);
    }

    pub(super) fn submit_initial_user_message_for_picker(
        &mut self,
        ready: Option<&mut ReadyPickerInput>,
    ) {
        if self.suppress_initial_user_message_submit || self.input_queue.rate_limit_recovery_pending
        {
            return;
        }
        #[cfg(any(target_os = "windows", test))]
        if self.windows_sandbox_local_server
            && self.windows_sandbox_host != crate::app::WindowsSandboxHost::Remote
            && self.windows_sandbox_config.requirements.is_none()
        {
            return;
        }
        #[cfg(any(target_os = "windows", test))]
        if self.windows_sandbox_host == crate::app::WindowsSandboxHost::Local
            && self.elevated_windows_sandbox_setup_required()
        {
            return;
        }
        #[cfg(any(target_os = "windows", test))]
        if matches!(
            self.windows_sandbox_host,
            crate::app::WindowsSandboxHost::Mixed | crate::app::WindowsSandboxHost::Unknown
        ) && self.elevated_windows_sandbox_setup_required()
        {
            if let Some(user_message) = self.initial_user_message.take() {
                self.restore_user_message_to_composer(user_message);
            }
            return;
        }
        if self.blocks_direct_input {
            if let Some(user_message) = self.initial_user_message.take() {
                self.restore_user_message_to_composer(user_message);
            }
            return;
        }
        if ready.is_none() && self.request_picker_input_release(PickerInputKind::Initial) {
            return;
        }
        if ready.is_some()
            && !self
                .input_queue
                .picker_input_release
                .as_ref()
                .is_some_and(|release| release.initial)
        {
            return;
        }
        if let Some(user_message) = self.initial_user_message.take() {
            if let Some(release) = self.input_queue.picker_input_release.as_mut() {
                release.initial = false;
            }
            // Command-line input bypasses the composer, which normally records local recall.
            let mut entry = HistoryEntry {
                text: user_message.text.clone(),
                text_elements: user_message.text_elements.clone(),
                local_image_paths: user_message
                    .local_images
                    .iter()
                    .map(|image| image.path.clone())
                    .collect(),
                remote_image_urls: user_message.remote_image_urls.clone(),
                mention_bindings: user_message.mention_bindings.clone(),
                pending_pastes: Vec::new(),
            };
            // CLI images have no composer elements. Give recalled attachments owned placeholders
            // so the composer retains them when the user submits the recalled prompt again.
            for index in 0..entry.local_image_paths.len() {
                let placeholder = local_image_label_text(entry.remote_image_urls.len() + index + 1);
                if entry
                    .text_elements
                    .iter()
                    .any(|element| element.placeholder(&entry.text) == Some(placeholder.as_str()))
                {
                    continue;
                }
                if !entry.text.is_empty() {
                    entry.text.push(' ');
                }
                let start = entry.text.len();
                entry.text.push_str(&placeholder);
                entry.text_elements.push(TextElement::new(
                    (start..entry.text.len()).into(),
                    Some(placeholder),
                ));
            }
            if self
                .submit_user_message_for_picker(
                    user_message,
                    UserMessageHistoryRecord::UserMessageText,
                    ShellEscapePolicy::Allow,
                    UserMessageSource::Prompt,
                    None,
                    ready,
                )
                .0
            {
                self.bottom_pane.record_local_user_message_history(entry);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn pop_next_queued_user_message(
        &mut self,
    ) -> Option<(QueuedUserMessage, UserMessageHistoryRecord)> {
        self.pop_next_queued_user_message_with_limit(None)
    }

    pub(super) fn pop_next_queued_user_message_with_limit(
        &mut self,
        rejected_limit: Option<usize>,
    ) -> Option<(QueuedUserMessage, UserMessageHistoryRecord)> {
        if let NextInput::Queued(index) = self.input_queue.next_input()? {
            let queue = &mut self.input_queue.queued_user_messages;
            let history = &mut self.input_queue.queued_user_message_history_records;
            let mut message = queue.remove(index)?;
            let mut record = history
                .remove(index)
                .unwrap_or(UserMessageHistoryRecord::UserMessageText);
            // Merge-safety anchor: keep each original retry ID until writable selection. Answers and picker boundaries must stay separate.
            if let MessageDelivery::Retry { batch, .. } = message.delivery
                && message.source == UserMessageSource::Prompt
            {
                let count = queue
                    .iter()
                    .skip(index)
                    .take_while(|next| {
                        matches!(next.delivery, MessageDelivery::Retry { batch: next_batch, .. } if next_batch == batch)
                            && next.source == UserMessageSource::Prompt
                            && next.picker_held == message.picker_held
                    })
                    .count();
                if count > 0 {
                    let mut group = vec![(message.user_message, record)];
                    for next in queue.drain(index..index + count) {
                        group.push((
                            next.user_message,
                            history
                                .remove(index)
                                .unwrap_or(UserMessageHistoryRecord::UserMessageText),
                        ));
                    }
                    (message.user_message, record) = merge_user_messages_with_history_record(group);
                }
            }
            if let MessageDelivery::Retry {
                batch,
                rejected_before: Some(_),
                ..
            } = message.delivery
            {
                // Only an actual dequeue releases this batch. A remaining answer
                // can still be acknowledged, but cannot interrupt a later edit.
                for entry in queue {
                    match &mut entry.delivery {
                        MessageDelivery::Deferred(owner) if *owner == batch => {
                            entry.delivery = MessageDelivery::Unsent;
                        }
                        MessageDelivery::Retry {
                            batch: owner,
                            rejected_before,
                            ..
                        } if *owner == batch => {
                            *rejected_before = None;
                        }
                        _ => {}
                    }
                }
            }
            Some((message, record))
        } else {
            // Reply envelopes must remain separate messages so other clients can read them.
            let count = self
                .input_queue
                .rejected_steers_queue
                .iter()
                .position(|message| crate::async_question_reply::parse(&message.text).is_some())
                .map(|index| index.max(/*other*/ 1))
                .unwrap_or(self.input_queue.rejected_steers_queue.len());
            // Merge-safety anchor: retry each question-editor answer separately, including plain fallbacks.
            let answer_boundary = self
                .input_queue
                .rejected_steer_sources
                .iter()
                .take(self.input_queue.rejected_steers_queue.len())
                .position(|source| *source == UserMessageSource::QuestionAnswer)
                .map(|index| index.max(/*other*/ 1))
                .unwrap_or(self.input_queue.rejected_steers_queue.len());
            let count = count.min(answer_boundary);
            let count = rejected_limit.map_or(count, |limit| count.min(limit));
            if let Some(release) = self.input_queue.picker_input_release.as_mut() {
                release.rejected = release.rejected.saturating_sub(count);
            }
            let rejected_messages = self
                .input_queue
                .rejected_steers_queue
                .drain(..count)
                .collect::<Vec<_>>();
            let sources = self
                .input_queue
                .rejected_steer_sources
                .drain(..count.min(self.input_queue.rejected_steer_sources.len()))
                .collect::<Vec<_>>();
            let source = if !rejected_messages.is_empty()
                && sources.len() == rejected_messages.len()
                && sources
                    .iter()
                    .all(|source| *source == UserMessageSource::QuestionAnswer)
            {
                UserMessageSource::QuestionAnswer
            } else {
                UserMessageSource::Prompt
            };
            let mut history_records = self
                .input_queue
                .rejected_steer_history_records
                .drain(..count.min(self.input_queue.rejected_steer_history_records.len()))
                .collect::<Vec<_>>();
            history_records.resize(
                rejected_messages.len(),
                UserMessageHistoryRecord::UserMessageText,
            );
            let (message, history_record) = merge_user_messages_with_history_record(
                rejected_messages
                    .into_iter()
                    .zip(history_records)
                    .collect::<Vec<_>>(),
            );
            Some((
                QueuedUserMessage {
                    source,
                    ..QueuedUserMessage::new(message, QueuedInputAction::Literal)
                },
                history_record,
            ))
        }
    }

    pub(super) fn pop_latest_queued_composer_state(&mut self) -> Option<ThreadComposerState> {
        if let Some(user_message) = self.input_queue.queued_user_messages.pop_back() {
            let history_record = self
                .input_queue
                .queued_user_message_history_records
                .pop_back()
                .unwrap_or(UserMessageHistoryRecord::UserMessageText);
            let QueuedUserMessage {
                user_message,
                pending_pastes,
                action,
                ..
            } = user_message;
            Some(Self::composer_state_from_user_message(
                user_message_for_restore(user_message, &history_record),
                pending_pastes,
                (action == QueuedInputAction::Literal).then_some(false),
            ))
        } else {
            let user_message = self.input_queue.rejected_steers_queue.pop_back()?;
            if let Some(release) = self.input_queue.picker_input_release.as_mut() {
                release.rejected = release
                    .rejected
                    .min(self.input_queue.rejected_steers_queue.len());
            }
            self.input_queue.rejected_steer_sources.pop_back();
            let history_record = self
                .input_queue
                .rejected_steer_history_records
                .pop_back()
                .unwrap_or(UserMessageHistoryRecord::UserMessageText);
            Some(Self::composer_state_from_user_message(
                user_message_for_restore(user_message, &history_record),
                Vec::new(),
                Some(false),
            ))
        }
    }

    pub(crate) fn enqueue_rejected_steer(&mut self, client_id: Option<&str>) -> bool {
        // Merge-safety anchor: only an unidentified notification can reject the front occurrence.
        let index = match client_id {
            Some(id) => self
                .input_queue
                .pending_steers
                .iter()
                .position(|steer| steer.client_id == id),
            None => Some(0),
        };
        let Some(pending_steer) =
            index.and_then(|index| self.input_queue.pending_steers.remove(index))
        else {
            tracing::warn!(
                "received active-turn-not-steerable error without a matching pending steer"
            );
            return false;
        };
        if pending_steer.manual_hold {
            self.input_queue
                .queued_user_messages
                .push_front(QueuedUserMessage {
                    source: pending_steer.source,
                    delivery: MessageDelivery::Held(None),
                    ..QueuedUserMessage::new(pending_steer.user_message, QueuedInputAction::Literal)
                });
            self.input_queue
                .queued_user_message_history_records
                .push_front(pending_steer.history_record);
            self.refresh_pending_input_preview();
            return true;
        }
        self.input_queue
            .rejected_steers_queue
            .push_back(pending_steer.user_message);
        self.input_queue
            .rejected_steer_sources
            .push_back(pending_steer.source);
        self.input_queue
            .rejected_steer_history_records
            .push_back(pending_steer.history_record);
        self.refresh_pending_input_preview();
        true
    }

    pub(super) fn show_interruption_notice(
        &mut self,
        reason: TurnAbortReason,
        steer_notice: Option<&str>,
    ) {
        if self.interrupted_turn_notice_mode == InterruptedTurnNoticeMode::Suppress {
            return;
        }
        if let Some(message) = steer_notice {
            self.add_to_history(history_cell::new_info_event(
                message.to_owned(),
                /*hint*/ None,
            ));
        } else {
            self.add_to_history(match reason {
                TurnAbortReason::BudgetLimited => history_cell::new_error_event(
                    "Goal budget reached - the turn was stopped.".to_string(),
                ),
                TurnAbortReason::Interrupted => history_cell::new_interruption_notice(),
            });
        }
    }

    /// Handle a turn aborted due to user interrupt (Esc) or budget exhaustion.
    /// When there are queued user messages, restore them into the composer
    /// separated by newlines rather than auto-submitting the next one.
    pub(super) fn on_interrupted_turn(&mut self, reason: TurnAbortReason) {
        self.requeue_image_submission();
        // Merge-safety anchor: finalize_turn clears pending start. The notice needs that prior state and the fork's follow-up queue.
        let turn_pending_start = self.input_queue.user_turn_pending_start;
        let elected = !self.input_queue.retry_steer_ids.is_empty();
        let retry = self.input_queue.queue_recovery().interrupt();
        let steer_notice = if retry {
            Some("Model interrupted to submit steer instructions.")
        } else if !elected || reason == TurnAbortReason::BudgetLimited {
            None
        } else if turn_pending_start || self.has_queued_follow_up_messages() {
            Some("Interrupted.")
        } else {
            Some("Interrupted. Send a follow-up to continue.")
        };
        // Confirm the interrupted edits before normal finalization makes outstanding requests manual.
        self.finalize_turn();
        if reason == TurnAbortReason::Interrupted {
            self.status_state.program_status_after_turn =
                crate::terminal_program_status::ProgramStatus::Idle;
        }
        self.show_interruption_notice(reason, steer_notice);
        self.restore_interrupted_input_if_ready();
        if retry {
            self.maybe_send_next_queued_input();
        }
        self.refresh_pending_input_preview();
        self.request_redraw();
    }

    // Merge-safety anchor: an archive can cross multiple visible and parked lifetimes before the last receipt. Only then may its ordinary edits leave the queue.
    pub(super) fn restore_interrupted_input_if_ready(&mut self) {
        if !self.input_queue.has_unconfirmed_messages()
            && let Some(combined) = self.drain_pending_messages_for_restore()
        {
            self.restore_composer_state(combined);
        }
    }

    /// Merge only the interrupted entries with the current draft, rebasing attachment indices, element ranges and pending paste placeholders.
    fn drain_pending_messages_for_restore(&mut self) -> Option<ThreadComposerState> {
        if !self
            .input_queue
            .queued_user_messages
            .iter()
            .any(QueuedUserMessage::returns_to_editor)
        {
            return None;
        }

        self.bottom_pane.flush_pending_composer_input();
        let composer = self.bottom_pane.composer_draft_snapshot();
        let composer_pending_pastes = composer.pending_pastes;
        let existing_message = UserMessage {
            text: composer.text,
            text_elements: composer.text_elements,
            local_images: composer.local_images,
            remote_image_urls: composer.remote_image_urls,
            mention_bindings: composer.mention_bindings,
        };

        let mut to_merge = Vec::new();
        let mut shell_mode = None;
        let mut pending_pastes = Vec::new();
        let mut used_paste_placeholders = HashSet::new();
        let queue = &mut self.input_queue.queued_user_messages;
        let history = &mut self.input_queue.queued_user_message_history_records;
        history.resize(queue.len(), UserMessageHistoryRecord::UserMessageText);
        for _ in 0..queue.len() {
            let message = queue.pop_front().expect("original queue entry");
            let history_record = history.pop_front().expect("aligned queue history");
            if !message.returns_to_editor() {
                queue.push_back(message);
                history.push_back(history_record);
                continue;
            }
            // Merge-safety anchor: a submitted model steer may start with a literal bang. Only the leading recovered occurrence owns the merged draft's shell intent.
            if to_merge.is_empty() {
                shell_mode = (message.action == QueuedInputAction::Literal).then_some(false);
            }
            let (message, message_pastes) = remap_colliding_paste_placeholders(
                user_message_for_restore(message.user_message, &history_record),
                message.pending_pastes,
                &mut used_paste_placeholders,
            );
            pending_pastes.extend(message_pastes);
            to_merge.push(message);
        }
        let has_existing_message = !existing_message.text.is_empty()
            || !existing_message.local_images.is_empty()
            || !existing_message.remote_image_urls.is_empty();
        if has_existing_message {
            let (existing_message, composer_pending_pastes) = remap_colliding_paste_placeholders(
                existing_message,
                composer_pending_pastes,
                &mut used_paste_placeholders,
            );
            to_merge.push(existing_message);
            pending_pastes.extend(composer_pending_pastes);
        }

        Some(Self::composer_state_from_user_message(
            merge_user_messages(to_merge),
            pending_pastes,
            shell_mode,
        ))
    }

    pub(crate) fn restore_user_message_to_composer(&mut self, user_message: UserMessage) {
        let draft = self.bottom_pane.composer_draft_snapshot();
        let pending_pastes = draft.pending_pastes;
        let draft_message = UserMessage {
            text: draft.text,
            text_elements: draft.text_elements,
            local_images: draft.local_images,
            remote_image_urls: draft.remote_image_urls,
            mention_bindings: draft.mention_bindings,
        };
        let mut messages = vec![user_message];
        if !draft_message.text.is_empty()
            || !draft_message.local_images.is_empty()
            || !draft_message.remote_image_urls.is_empty()
        {
            messages.push(draft_message);
        }
        self.restore_composer_state(Self::composer_state_from_user_message(
            merge_user_messages(messages),
            pending_pastes,
            Some(false),
        ));
    }

    pub(super) fn restore_composer_state(&mut self, composer: ThreadComposerState) {
        let ThreadComposerState {
            text,
            shell_mode,
            local_images,
            remote_image_urls,
            text_elements,
            mention_bindings,
            pending_pastes,
        } = composer;
        let local_image_paths = local_images.into_iter().map(|img| img.path).collect();
        self.set_remote_image_urls(remote_image_urls);
        self.bottom_pane.set_composer_text_with_mention_bindings(
            text,
            text_elements,
            local_image_paths,
            mention_bindings,
            if shell_mode == Some(false) {
                ShellPrefixHandling::Literal
            } else {
                ShellPrefixHandling::Interpret
            },
        );
        self.bottom_pane.set_composer_pending_pastes(pending_pastes);
    }

    fn composer_state_from_user_message(
        user_message: UserMessage,
        pending_pastes: Vec<(String, String)>,
        shell_mode: Option<bool>,
    ) -> ThreadComposerState {
        let UserMessage {
            text,
            local_images,
            remote_image_urls,
            text_elements,
            mention_bindings,
        } = user_message;
        ThreadComposerState {
            text,
            shell_mode,
            local_images,
            remote_image_urls,
            text_elements,
            mention_bindings,
            pending_pastes,
        }
    }

    pub(crate) fn bind_accepted_turn(&mut self, client_id: &str, turn_id: &str) {
        if self.input_queue.user_turn_pending_start
            && self.input_queue.pending_user_message_client_id.as_deref() == Some(client_id)
        {
            self.input_queue.accepted_turn_id = Some(turn_id.to_owned());
        }
    }

    pub(crate) fn capture_thread_input_state(&mut self) -> Option<ThreadInputState> {
        self.cancel_image_submission();
        let draft = self.bottom_pane.composer_recovery_snapshot();
        let composer = ThreadComposerState {
            text: draft.text,
            shell_mode: Some(draft.shell_mode.unwrap_or(false)),
            text_elements: draft.text_elements,
            local_images: draft.local_images,
            remote_image_urls: draft.remote_image_urls,
            mention_bindings: draft.mention_bindings,
            pending_pastes: draft.pending_pastes,
        };
        Some(ThreadInputState {
            provider_error: self.provider_error.clone(),
            questions: self
                .bottom_pane
                .questions
                .as_deref_mut()
                .map(crate::bottom_pane::AsyncQuestions::capture),
            pending_thread_settings: None,
            initial_user_message: self.initial_user_message.clone(),
            picker_input_release: self.input_queue.picker_input_release.clone(),
            startup_submission: self.input_queue.startup_submission.clone(),
            composer: composer.has_content().then_some(composer),
            safety_buffering_prompt: self.safety_buffering_prompt.clone(),
            safety_buffering_source: self.safety_buffering_source,
            pending_steers: self.input_queue.pending_steers.clone(),
            rejected_steers_queue: self.input_queue.rejected_steers_queue.clone(),
            rejected_steer_sources: self.input_queue.rejected_steer_sources.clone(),
            rejected_steer_history_records: self.input_queue.rejected_steer_history_records.clone(),
            queued_user_messages: self.input_queue.queued_user_messages.clone(),
            queued_user_message_history_records: self
                .input_queue
                .queued_user_message_history_records
                .clone(),
            reconnect_pending: false,
            user_turn_pending_start: self.input_queue.user_turn_pending_start,
            pending_user_message_client_id: self.input_queue.pending_user_message_client_id.clone(),
            retry_steer_ids: self.input_queue.retry_steer_ids.clone(),
            current_collaboration_mode: self.current_collaboration_mode.clone(),
            active_collaboration_mask: self.active_collaboration_mask.clone(),
            status_surface_overrides: self.status_surface_overrides.clone(),
            task_running: self.bottom_pane.is_task_running(),
            agent_turn_running: self.turn_lifecycle.agent_turn_running,
            input_turn_id: if self.input_queue.user_turn_pending_start {
                self.input_queue.accepted_turn_id.clone()
            } else if self.turn_lifecycle.agent_turn_running {
                self.last_turn_id().map(str::to_owned)
            } else {
                None
            },
        })
    }

    pub(crate) fn restore_running_input_owner(&mut self, turn_id: &str) {
        self.turn_lifecycle.last_turn_id = Some(turn_id.to_owned());
        self.turn_lifecycle.restore_running(true, Instant::now());
        self.update_task_running_state();
    }

    pub(crate) fn restore_thread_input_state(
        &mut self,
        input_state: Option<ThreadInputState>,
        restore_mode: ThreadInputStateRestoreMode,
    ) {
        let provider_error = input_state
            .as_ref()
            .and_then(|state| state.provider_error.clone());
        let preserve_in_flight_turn = restore_mode.preserve_in_flight_turn;
        let restored_task_running =
            preserve_in_flight_turn && input_state.as_ref().is_some_and(|state| state.task_running);
        if let Some(input_state) = input_state {
            let needs_receipts =
                input_state.reconnect_pending || input_state.has_unconfirmed_messages();
            // Merge-safety anchor: older uncertain input does not disconnect the running owner's elected steers.
            let continued_election = needs_receipts
                && !input_state.reconnect_pending
                && input_state.running_input_owner().is_some();
            self.restore_question_state(input_state.questions);
            // Merge-safety anchor: primary attachment replays before restoring the draft; a matching start has already become the running owner.
            let already_running = self.turn_lifecycle.agent_turn_running
                && self
                    .last_turn_id()
                    .is_some_and(|id| input_state.input_turn_id.as_deref() == Some(id));
            if preserve_in_flight_turn && input_state.user_turn_pending_start && !already_running {
                self.input_queue
                    .begin_pending_start(input_state.pending_user_message_client_id);
                self.input_queue.accepted_turn_id = input_state.input_turn_id;
            } else {
                self.input_queue.clear_pending_start();
            }
            self.initial_user_message = input_state.initial_user_message;
            self.input_queue.picker_input_release = input_state.picker_input_release;
            self.input_queue.startup_submission = input_state.startup_submission;
            if self.input_queue.startup_submission.is_some() {
                self.bottom_pane.set_footer_hint_override(Some(vec![
                    ("Waiting for startup".into(), String::new()),
                    ("esc".into(), "cancel".into()),
                ]));
            }
            self.current_collaboration_mode = input_state.current_collaboration_mode;
            self.active_collaboration_mask = input_state.active_collaboration_mask;
            self.restore_status_surface_overrides(input_state.status_surface_overrides);
            self.safety_buffering_prompt = input_state.safety_buffering_prompt;
            self.safety_buffering_source = input_state.safety_buffering_source;
            self.turn_lifecycle.restore_running(
                preserve_in_flight_turn
                    && (self.turn_lifecycle.agent_turn_running || input_state.agent_turn_running),
                Instant::now(),
            );
            self.input_queue.retry_steer_ids = if preserve_in_flight_turn || continued_election {
                input_state.retry_steer_ids
            } else {
                Vec::new()
            };
            self.update_goal_status_indicator();
            self.refresh_model_dependent_surfaces();
            self.restore_composer_state(input_state.composer.unwrap_or_default());
            let pending_steers = input_state.pending_steers;
            let mut queued_user_messages = input_state.queued_user_messages;
            let mut queued_user_message_history_records =
                input_state.queued_user_message_history_records;
            if preserve_in_flight_turn {
                self.input_queue.pending_steers = pending_steers;
            } else {
                self.input_queue.pending_steers.clear();
                for pending in pending_steers.into_iter().rev() {
                    if continued_election
                        && pending.eligible_for_retry()
                        && self
                            .input_queue
                            .retry_steer_ids
                            .contains(&pending.client_id)
                    {
                        self.input_queue.pending_steers.push_front(pending);
                        continue;
                    }
                    queued_user_messages.push_front(QueuedUserMessage {
                        source: pending.source,
                        delivery: if needs_receipts {
                            MessageDelivery::Unconfirmed(Some(pending.client_id))
                        } else if pending.manual_hold {
                            MessageDelivery::Held(Some(pending.client_id))
                        } else {
                            MessageDelivery::Unsent
                        },
                        ..QueuedUserMessage::new(pending.user_message, QueuedInputAction::Literal)
                    });
                    queued_user_message_history_records.push_front(pending.history_record);
                }
            }
            self.input_queue.rejected_steers_queue = input_state.rejected_steers_queue;
            self.input_queue.rejected_steer_sources = input_state.rejected_steer_sources;
            self.input_queue.rejected_steer_sources.resize(
                self.input_queue.rejected_steers_queue.len(),
                UserMessageSource::Prompt,
            );
            self.input_queue.rejected_steer_history_records =
                input_state.rejected_steer_history_records;
            self.input_queue.rejected_steer_history_records.resize(
                self.input_queue.rejected_steers_queue.len(),
                UserMessageHistoryRecord::UserMessageText,
            );
            self.input_queue.queued_user_messages = queued_user_messages;
            self.input_queue.queued_user_message_history_records =
                queued_user_message_history_records;
            self.input_queue.queued_user_message_history_records.resize(
                self.input_queue.queued_user_messages.len(),
                UserMessageHistoryRecord::UserMessageText,
            );
        } else {
            self.turn_lifecycle
                .restore_running(/*running*/ false, Instant::now());
            self.safety_buffering_prompt = None;
            self.safety_buffering_source = UserMessageSource::Prompt;
            self.input_queue.clear();
            self.restore_composer_state(Default::default());
        }
        // Merge-safety anchor: consume only the settled parked input. Replaying its notice must not retry steers or finalize a newer turn.
        self.restore_interrupted_input_if_ready();
        let effort = self.effective_reasoning_effort();
        self.bottom_pane
            .set_active_reasoning_effort_baseline(effort.as_ref());
        self.turn_lifecycle
            .restore_running(self.turn_lifecycle.agent_turn_running, Instant::now());
        self.update_task_running_state();
        if restored_task_running && !self.bottom_pane.is_task_running() {
            self.bottom_pane.set_task_running(/*running*/ true);
            self.refresh_status_surfaces();
        }
        if let Some(error) = provider_error {
            self.show_provider_error(error, /*rejected_message_id*/ None);
        }
        self.refresh_pending_input_preview();
        self.request_redraw();
    }

    pub(crate) fn set_queue_autosend_suppressed(&mut self, suppressed: bool) {
        self.input_queue.suppress_queue_autosend = suppressed;
    }
}
