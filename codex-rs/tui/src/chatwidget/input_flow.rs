//! User input submission, queue draining, and draft restore flow for `ChatWidget`.
//!
//! The queue data itself lives in `input_queue`; this module owns the app-level
//! effects around taking composer input, submitting user turns, draining queued
//! follow-ups, and restoring draft state across interrupts or thread switches.
//! Composer submissions resume transcript following before dispatch or startup queueing,
//! except for reversible settings pickers that preserve the reading position.

use super::*;
use crate::bottom_pane::prompt_args::parse_slash_name;
use crate::bottom_pane::slash_commands::SlashCommandItem;
use crate::bottom_pane::slash_commands::find_slash_command;

impl ChatWidget {
    pub(crate) fn picker_input_uses_app_events(&self) -> bool {
        matches!(self.codex_op_target, CodexOpTarget::AppEvent)
    }

    // Merge-safety anchor: picker-held input remains in its thread state until its confirmed origin dispatches it.
    pub(crate) fn hold_picker_input(&mut self, origin: PickerInputOrigin, release_initial: bool) {
        if !matches!(self.codex_op_target, CodexOpTarget::AppEvent)
            || self.thread_id != Some(origin.thread_id)
        {
            return;
        }
        let initial = release_initial && self.initial_user_message.is_some();
        let rejected = self.input_queue.rejected_steers_queue.len();
        self.input_queue.picker_input_release = super::user_messages::hold_picker_input(
            origin,
            initial,
            rejected,
            &mut self.input_queue.queued_user_messages,
        );
    }

    pub(super) fn retain_picker_release_for_requeue(&mut self, origin: &PickerInputOrigin) {
        if self.input_queue.picker_input_release.is_none() {
            self.input_queue.picker_input_release =
                Some(super::user_messages::PickerInputRelease {
                    origin: origin.clone(),
                    initial: false,
                    rejected: 0,
                });
        }
    }

    pub(crate) fn picker_input_matches(&self, origin: &PickerInputOrigin) -> bool {
        self.picker_origin_matches(origin)
            && self
                .input_queue
                .picker_input_release
                .as_ref()
                .is_some_and(|release| &release.origin == origin)
    }

    pub(crate) fn picker_origin_matches(&self, origin: &PickerInputOrigin) -> bool {
        let mode = self.effective_collaboration_mode();
        self.thread_id == Some(origin.thread_id)
            && mode.mode == origin.mode
            && mode.model() == origin.model
            && mode.reasoning_effort() == origin.effort
    }

    pub(crate) fn prepare_picker_input(
        &mut self,
        origin: PickerInputOrigin,
        kind: PickerInputKind,
    ) -> ReadyPickerInput {
        let mut ready = ReadyPickerInput {
            origin,
            effects: Vec::new(),
            op: None,
        };
        match kind {
            PickerInputKind::Initial => {
                self.submit_initial_user_message_for_picker(Some(&mut ready))
            }
            PickerInputKind::Queued => {
                self.maybe_send_next_queued_input_for_picker(Some(&mut ready));
            }
        }
        ready
    }

    fn next_picker_held_queue_turn(&self) -> bool {
        let Some(release) = self.input_queue.picker_input_release.as_ref() else {
            return false;
        };
        if let Some(message) = self.input_queue.rejected_steers_queue.front() {
            return release.rejected > 0 && !message.text.starts_with('!');
        }
        self.input_queue
            .queued_user_messages
            .front()
            .is_some_and(|message| {
                message.picker_held
                    && match message.action {
                        QueuedInputAction::Plain | QueuedInputAction::RunShell => {
                            !message.text.starts_with('!')
                        }
                        QueuedInputAction::Literal => true,
                        QueuedInputAction::ParseSlash => {
                            self.queued_slash_submits_user_turn(&message.text)
                        }
                    }
            })
    }

    pub(super) fn request_picker_input_release(&mut self, kind: PickerInputKind) -> bool {
        let held_queue_turn = self.next_picker_held_queue_turn();
        let Some(release) = self.input_queue.picker_input_release.as_mut() else {
            return false;
        };
        if self.initial_user_message.is_none() {
            release.initial = false;
        }
        release.rejected = release
            .rejected
            .min(self.input_queue.rejected_steers_queue.len());
        let queued = self
            .input_queue
            .queued_user_messages
            .iter()
            .any(|message| message.picker_held);
        if !release.initial && release.rejected == 0 && !queued {
            self.input_queue.picker_input_release = None;
            return false;
        }
        let held = match kind {
            PickerInputKind::Initial => release.initial,
            PickerInputKind::Queued => held_queue_turn,
        };
        if held {
            self.app_event_tx.send(AppEvent::ReleasePickerInput {
                origin: release.origin.clone(),
                kind,
            });
        }
        held
    }

    pub(crate) fn set_parent_owned_thread(&mut self) {
        self.cancel_image_submission();
        self.blocks_direct_input = true;
        self.bottom_pane.set_parent_owned_thread();
    }

    pub(super) fn handle_composer_input_result(
        &mut self,
        input_result: InputResult,
        had_modal_or_popup: bool,
    ) {
        let follow_transcript = match &input_result {
            // Opening settings is not a request to leave the current reading anchor.
            // Inline commands still follow so their output (including usage errors) is visible.
            InputResult::Command(
                SlashCommand::Model
                | SlashCommand::Presets
                | SlashCommand::Keymap
                | SlashCommand::Memories
                | SlashCommand::Config
                | SlashCommand::Title
                | SlashCommand::Statusline
                | SlashCommand::Theme,
            ) => false,
            InputResult::Command(_)
            | InputResult::ServiceTierCommand(_)
            | InputResult::CommandWithArgs(..) => true,
            InputResult::Submitted { .. }
            | InputResult::Queued { .. }
            | InputResult::ParentOwnedInputBlocked
            | InputResult::None => false,
        };
        if follow_transcript {
            self.app_event_tx.send(AppEvent::FollowTranscript);
        }
        match input_result {
            InputResult::Submitted {
                text,
                text_elements,
            } => {
                let user_message = self.user_message_from_submission(text, text_elements);
                if user_message.text.is_empty()
                    && user_message.local_images.is_empty()
                    && user_message.remote_image_urls.is_empty()
                {
                    return;
                }
                self.app_event_tx.send(AppEvent::FollowTranscript);
                let should_submit_now = self.is_session_configured()
                    && !self.is_plan_streaming_in_tui()
                    && !self.input_queue.submissions_paused()
                    && !self.input_queue.rate_limit_recovery_pending
                    && (!self.input_queue.user_turn_pending_start
                        || self.turn_lifecycle.agent_turn_running);
                if should_submit_now {
                    if self.only_user_shell_commands_running()
                        && !user_message.text.starts_with('!')
                    {
                        self.queue_user_message(user_message);
                        return;
                    }
                    // Submitted is emitted when user submits.
                    // Reset any reasoning header only when we are actually submitting a turn.
                    self.reasoning_buffer.clear();
                    self.reasoning_header = None;
                    self.reasoning_summary_parts.clear();
                    self.set_status_header(String::from("Working"));
                    self.submit_user_message(user_message);
                } else {
                    self.queue_user_message(user_message);
                }
            }
            InputResult::Queued {
                text,
                text_elements,
                action,
                pending_pastes,
            } => {
                let user_message = self.user_message_from_submission(text, text_elements);
                if self.queue_user_message_with_options(user_message, action, pending_pastes) {
                    self.app_event_tx.send(AppEvent::FollowTranscript);
                }
            }
            InputResult::Command(cmd) => {
                self.handle_slash_command_dispatch(cmd);
                // A settings command can instead report why it is unavailable.
                if !follow_transcript && self.bottom_pane.no_modal_or_popup_active() {
                    self.app_event_tx.send(AppEvent::FollowTranscript);
                }
            }
            InputResult::ServiceTierCommand(command) => {
                self.handle_service_tier_command_dispatch(command);
            }
            InputResult::CommandWithArgs(cmd, args, text_elements) => {
                self.handle_slash_command_with_args_dispatch(cmd, args, text_elements);
            }
            InputResult::ParentOwnedInputBlocked => {
                self.add_error_message(PARENT_OWNED_INPUT_MESSAGE.to_string());
            }
            InputResult::None => {}
        }
        if had_modal_or_popup && self.bottom_pane.no_modal_or_popup_active() {
            self.maybe_send_next_queued_input();
        }
    }

    pub(super) fn defer_input_until_settings_applied(&mut self) {
        if !self.bottom_pane.no_modal_or_popup_active() {
            self.input_queue.suppress_queue_autosend = true;
        }
    }

    pub(super) fn on_modal_or_popup_closed(&mut self) {
        if self.apply_pending_permission_profile() {
            return;
        }
        if self.cancel_pending_permission_profile_selection() {
            return;
        }
        if self.input_queue.suppress_queue_autosend {
            self.app_event_tx.send(AppEvent::SettingsSelectionClosed);
        } else {
            self.maybe_send_next_queued_input();
        }
    }

    pub(super) fn queue_user_message(&mut self, user_message: UserMessage) -> bool {
        self.queue_user_message_with_options_and_source(
            user_message,
            QueuedInputAction::Plain,
            Vec::new(),
            UserMessageSource::Prompt,
        )
    }

    pub(crate) fn set_queue_submissions_until_session_configured(&mut self, queue: bool) {
        self.bottom_pane
            .set_queue_submissions(queue && !self.is_session_configured());
    }

    pub(crate) fn queue_user_message_with_options(
        &mut self,
        user_message: UserMessage,
        action: QueuedInputAction,
        pending_pastes: Vec<(String, String)>,
    ) -> bool {
        self.queue_user_message_with_options_and_source(
            user_message,
            action,
            pending_pastes,
            UserMessageSource::Prompt,
        )
    }

    pub(super) fn queue_user_message_with_options_and_source(
        &mut self,
        user_message: UserMessage,
        action: QueuedInputAction,
        pending_pastes: Vec<(String, String)>,
        source: UserMessageSource,
    ) -> bool {
        if self.has_misalignment_policy_violation() {
            return false;
        }
        let should_run_now = self.is_session_configured()
            && !self.is_user_turn_pending_or_running()
            && !self.input_queue.submissions_paused()
            && !self.input_queue.rate_limit_recovery_pending;
        if action != QueuedInputAction::ParseSlash {
            self.empty_state_animation.borrow_mut().dismiss();
        }
        if !should_run_now || action != QueuedInputAction::Plain {
            let queued_slash_prompt = action == QueuedInputAction::ParseSlash
                && parse_slash_name(&user_message.text).is_none_or(|(name, args, _)| {
                    if name.contains('/') {
                        return true;
                    }
                    !args.trim().is_empty()
                        && find_slash_command(
                            name,
                            self.builtin_command_flags(),
                            &self.current_model_service_tier_commands(),
                        )
                        .is_some_and(|command| {
                            !command.supports_inline_args()
                                || matches!(
                                    command,
                                    SlashCommandItem::Builtin(
                                        SlashCommand::Plan | SlashCommand::Review
                                    )
                                )
                        })
                });
            let model_prompt = source == UserMessageSource::Prompt
                && (action == QueuedInputAction::Literal
                    || action == QueuedInputAction::Plain && !user_message.text.starts_with('!')
                    || queued_slash_prompt);
            self.input_queue
                .queued_user_messages
                .push_back(QueuedUserMessage {
                    user_message,
                    prepared_images: None,
                    action,
                    delivery: MessageDelivery::Unsent,
                    pending_pastes,
                    source,
                    picker_held: false,
                });
            self.input_queue
                .queued_user_message_history_records
                .push_back(UserMessageHistoryRecord::UserMessageText);
            self.refresh_pending_input_preview();
            if model_prompt && !should_run_now {
                self.bottom_pane.clear_pending_questions();
            }
            if should_run_now {
                self.maybe_send_next_queued_input();
            }
            true
        } else {
            self.submit_user_message_with_history_and_shell_escape_policy(
                user_message,
                UserMessageHistoryRecord::UserMessageText,
                ShellEscapePolicy::Allow,
                source,
            )
            .0
        }
    }

    /// If idle and there are queued inputs, submit exactly one to start the next turn.
    pub(crate) fn maybe_send_next_queued_input(&mut self) -> bool {
        self.maybe_send_next_queued_input_for_picker(None)
    }

    fn maybe_send_next_queued_input_for_picker(
        &mut self,
        mut ready: Option<&mut ReadyPickerInput>,
    ) -> bool {
        if !self.is_session_configured()
            || self.fork_in_progress
            || self.has_misalignment_policy_violation()
            || self.input_queue.submissions_paused()
            || self.input_queue.rate_limit_recovery_pending
            || self.input_queue.recovered_queue
            || self.input_queue.has_unconfirmed_messages()
        {
            return false;
        }
        if self.blocks_direct_input {
            return false;
        }
        if self.is_user_turn_pending_or_running() {
            return false;
        }
        let mut submitted_follow_up = false;
        while !self.is_user_turn_pending_or_running() {
            if ready.is_none() && self.request_picker_input_release(PickerInputKind::Queued) {
                break;
            }
            let held_rejected = self
                .input_queue
                .picker_input_release
                .as_ref()
                .map_or(0, |release| release.rejected);
            if ready.is_some() && !self.next_picker_held_queue_turn() {
                break;
            }
            let limit = (ready.is_some() && held_rejected > 0).then_some(held_rejected);
            let Some((queued_message, history_record)) =
                self.pop_next_queued_user_message_with_limit(limit)
            else {
                break;
            };
            match queued_message.action {
                QueuedInputAction::Plain => {
                    let source = queued_message.source;
                    submitted_follow_up = self
                        .submit_user_message_for_picker(
                            queued_message.into_user_message(),
                            history_record,
                            ShellEscapePolicy::Allow,
                            source,
                            None,
                            ready.as_deref_mut(),
                        )
                        .0;
                    break;
                }
                QueuedInputAction::Literal => {
                    let QueuedUserMessage {
                        user_message,
                        prepared_images,
                        pending_pastes,
                        source,
                        ..
                    } = queued_message;
                    let mut restored_pending_pastes = self.bottom_pane.composer_pending_pastes();
                    let mut used_paste_placeholders = restored_pending_pastes
                        .iter()
                        .map(|(placeholder, _)| placeholder.clone())
                        .collect();
                    let (mut user_message, pending_pastes) =
                        super::user_messages::remap_colliding_paste_placeholders(
                            user_message,
                            pending_pastes,
                            &mut used_paste_placeholders,
                        );
                    if !self.current_model().trim().is_empty()
                        && (self.current_model_supports_images()
                            || (user_message.local_images.is_empty()
                                && user_message.remote_image_urls.is_empty()))
                    {
                        (user_message.text, user_message.text_elements) =
                            crate::bottom_pane::ChatComposer::expand_pending_pastes(
                                &user_message.text,
                                user_message.text_elements,
                                &pending_pastes,
                            );
                    }
                    submitted_follow_up = self
                        .submit_user_message_for_picker(
                            user_message,
                            history_record,
                            ShellEscapePolicy::Disallow,
                            source,
                            prepared_images,
                            ready.as_deref_mut(),
                        )
                        .0;
                    if !submitted_follow_up {
                        restored_pending_pastes.extend(pending_pastes);
                        self.bottom_pane
                            .set_composer_pending_pastes(restored_pending_pastes);
                    }
                    break;
                }
                QueuedInputAction::ParseSlash => {
                    let drain = self.submit_queued_slash_prompt_for_picker(
                        queued_message,
                        ready.as_deref_mut(),
                    );
                    if drain == QueueDrain::Stop {
                        submitted_follow_up = self.is_user_turn_pending_or_running();
                        break;
                    }
                }
                QueuedInputAction::RunShell => {
                    let drain = self.submit_queued_shell_prompt(
                        queued_message.into_user_message(),
                        ready.as_deref_mut(),
                    );
                    if drain == QueueDrain::Stop {
                        submitted_follow_up = self.is_user_turn_pending_or_running();
                        break;
                    }
                }
            }
        }
        // Update the list to reflect the remaining queued messages (if any).
        self.refresh_pending_input_preview();
        submitted_follow_up
    }

    pub(crate) fn is_user_turn_pending_or_running(&self) -> bool {
        self.pending_image_submission.is_some()
            || self.input_queue.user_turn_pending_start
            || self.turn_lifecycle.agent_turn_running
            || self.review.is_review_mode
            || (self.bottom_pane.is_task_running() && self.mcp_startup_status.is_none())
    }

    pub(super) fn only_user_shell_commands_running(&self) -> bool {
        self.turn_lifecycle.agent_turn_running
            && !self.running_commands.is_empty()
            && self
                .running_commands
                .values()
                .all(|command| command.source == ExecCommandSource::UserShell)
    }

    /// Rebuild and update the bottom-pane pending-input preview.
    pub(super) fn refresh_pending_input_preview(&mut self) {
        let has_queued = self.has_queued_follow_up_messages();
        if let Some(questions) = &mut self.bottom_pane.questions {
            questions.has_queued_messages = has_queued;
        }
        let mut preview = self.input_queue.preview();
        if let Some(pending) = &self.pending_image_submission {
            preview.queued_messages.insert(
                /*index*/ 0,
                format!("Preparing images: {}", pending.message.text),
            );
        }
        self.bottom_pane.set_pending_input_preview(
            preview.queued_messages,
            preview.pending_steers,
            preview.rejected_steers,
        );
    }

    pub(crate) fn submit_user_message_with_mode(
        &mut self,
        text: String,
        mut collaboration_mode: CollaborationModeMask,
    ) {
        if self.blocks_direct_input {
            self.add_error_message(if self.external_writer_view {
                "This thread is open elsewhere. Close it there and retry resume to continue."
                    .to_string()
            } else {
                PARENT_OWNED_INPUT_MESSAGE.to_string()
            });
            return;
        }
        if collaboration_mode.mode == Some(ModeKind::Plan)
            && let Some(effort) = self.config.plan_mode_reasoning_effort.clone()
        {
            collaboration_mode.reasoning_effort = Some(Some(effort));
        }
        if self.turn_lifecycle.agent_turn_running
            && self.active_collaboration_mask.as_ref() != Some(&collaboration_mode)
        {
            self.add_error_message(
                "Cannot switch collaboration mode while a turn is running.".to_string(),
            );
            return;
        }
        self.set_collaboration_mask_from_user_action(collaboration_mode);
        let should_queue = self.is_plan_streaming_in_tui();
        let user_message = UserMessage {
            text,
            local_images: Vec::new(),
            remote_image_urls: Vec::new(),
            text_elements: Vec::new(),
            mention_bindings: Vec::new(),
        };
        if should_queue {
            self.queue_user_message(user_message);
        } else {
            self.submit_user_message(user_message);
        }
    }

    #[cfg(test)]
    pub(crate) fn queued_user_message_texts(&self) -> Vec<String> {
        self.input_queue
            .rejected_steers_queue
            .iter()
            .map(|message| message.text.clone())
            .chain(
                self.input_queue
                    .queued_user_messages
                    .iter()
                    .map(|message| message.text.clone()),
            )
            .collect()
    }
}
