//! Safety-buffered turn retries that preserve the source thread.

use super::session_lifecycle::ThreadAttachPresentation;
use super::*;
use crate::app_server_session::ForkGoalContinuation;
use crate::app_server_session::HISTORY_ITEM_PAGE_LIMIT;
use crate::app_server_session::INITIAL_HISTORY_TURN_LIMIT;
use crate::app_server_session::turn_permissions_overrides;
use crate::chatwidget::ThreadInputState;
use crate::chatwidget::ThreadInputStateRestoreMode;
use crate::chatwidget::UserMessage;
use codex_app_server_protocol::ThreadItem;
use codex_app_server_protocol::TurnItemsView;
use codex_app_server_protocol::UserInput;

pub(super) struct SafetyBufferedRetry {
    pub(super) thread_id: ThreadId,
    pub(super) turn_id: String,
    pub(super) model: String,
    pub(super) turn: AppCommand,
    pub(super) prompt: UserMessage,
}

impl App {
    // Merge-safety anchor: persist the client choice to the selected user file before updating live preferences.
    pub(super) async fn save_safety_buffering_choice(
        &mut self,
        choice: codex_config::types::SafetyBufferingChoice,
    ) {
        use crate::config_update::format_config_error;
        use crate::legacy_core::config::edit::ConfigEdit;
        use crate::legacy_core::config::edit::ConfigEditsBuilder;

        let result =
            ConfigEditsBuilder::for_config_path(self.local_settings.user_config_path.as_path())
                .with_edits([ConfigEdit::SetPath {
                    segments: vec!["tui".into(), "safety_buffering_last_choice".into()],
                    value: toml_edit::value(choice.as_str()),
                }])
                .apply()
                .await;
        match result {
            Ok(()) => {
                self.local_settings.tui.safety_buffering_last_choice = Some(choice);
                self.chat_widget
                    .local_settings
                    .tui
                    .safety_buffering_last_choice = Some(choice);
            }
            Err(error) => self.chat_widget.add_error_message(format!(
                "Failed to save safety-buffering choice: {}",
                format_config_error(&error),
            )),
        }
    }

    // Merge-safety anchor: foreground readiness and the final interrupt must agree on the retry's source.
    pub(super) fn is_safety_retry_source(&self, thread_id: ThreadId) -> bool {
        self.active_thread_id == Some(thread_id)
            && self.chat_widget.thread_id() == Some(thread_id)
            && self.primary_thread_id == Some(thread_id)
    }

    pub(super) async fn retry_safety_buffered_turn(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        retry: SafetyBufferedRetry,
    ) {
        let SafetyBufferedRetry {
            thread_id,
            turn_id,
            model,
            mut turn,
            prompt,
        } = retry;
        if !self.is_safety_retry_source(thread_id) {
            return;
        }
        if !self.chat_widget.can_retry_safety_buffered_turn(&turn_id) {
            return;
        }

        let retry_config = self.chat_widget.config_ref().clone();
        let mut input_state = self.chat_widget.capture_thread_input_state();
        let AppCommand::UserTurn {
            items,
            client_user_message_id,
            cwd,
            active_permission_profile,
            approval_policy,
            approvals_reviewer,
            model: turn_model,
            effort,
            collaboration_mode,
            ..
        } = &mut turn
        else {
            self.chat_widget.add_error_message(
                "Failed to retry with a faster model: original turn is unavailable.".to_string(),
            );
            return;
        };
        let retry_client_id = client_user_message_id.clone();
        let permissions_override = Self::turn_permissions_override_from_config(
            &retry_config,
            active_permission_profile.as_ref(),
            self.runtime_permission_profile_override
                .as_ref()
                .and_then(RuntimePermissionProfileOverride::turn_permission_profile),
        );
        if let Err(err) = turn_permissions_overrides(permissions_override, cwd.as_path()) {
            self.chat_widget
                .add_error_message(format!("Failed to retry with a faster model: {err}"));
            return;
        }
        let daybreak_enabled = self.chat_widget.daybreak_enabled
            && !self.chat_widget.side_conversation_active()
            && !self.side_threads.contains_key(&thread_id);
        let eligible_account = self.chat_widget.daybreak_account_eligible();
        if let Err(message) = crate::daybreak::program_for_turn(
            &self.chat_widget.model_catalog().models,
            &model,
            eligible_account,
            daybreak_enabled,
        ) {
            self.chat_widget.add_error_message(message);
            return;
        }
        *turn_model = model.clone();
        *effort = Some(ReasoningEffortConfig::Low);
        *collaboration_mode = collaboration_mode.as_ref().map(|mode| {
            mode.with_updates(
                Some(model),
                Some(Some(ReasoningEffortConfig::Low)),
                /*developer_instructions*/ None,
            )
        });

        if let Err(err) = app_server.turn_interrupt(thread_id, turn_id.clone()).await {
            self.chat_widget
                .add_error_message(format!("Failed to retry with a faster model: {err}"));
            return;
        }

        let thread = match async {
            let mut thread = app_server
                .thread_read(thread_id, /*include_turns*/ false)
                .await?;
            // Merge-safety anchor: A model retry must bound both the turn lookup and the input recovered for replay.
            let page = app_server
                .thread_turns_page(thread_id, /*cursor*/ None, INITIAL_HISTORY_TURN_LIMIT)
                .await?;
            thread.turns = page.data.into_iter().rev().collect();
            if let Some(turn_index) = thread.turns.iter().position(|turn| turn.id == turn_id) {
                let page = app_server
                    .thread_items_page(
                        thread_id,
                        Some(&turn_id),
                        /*cursor*/ None,
                        HISTORY_ITEM_PAGE_LIMIT,
                    )
                    .await?;
                if page.next_cursor.is_some() {
                    color_eyre::eyre::bail!(
                        "Cannot safely retry a turn whose input exceeds the bounded history page."
                    );
                }
                let turn = &mut thread.turns[turn_index];
                turn.items = page.data.into_iter().rev().map(ThreadItem::from).collect();
                turn.items_view = TurnItemsView::Full;
            }
            Ok::<_, color_eyre::Report>(thread)
        }
        .await
        {
            Ok(thread) => thread,
            Err(err) => {
                self.fail_safety_buffered_branch(input_state, prompt, err);
                return;
            }
        };
        let source = match safety_retry_fork_point(&thread.turns, &turn_id) {
            Ok(source) => source,
            Err(err) => {
                self.fail_safety_buffered_branch(input_state, prompt, err);
                return;
            }
        };
        // Merge-safety anchor: the bounded source page can contain commits whose notifications
        // have not reached the captured widget. Fold the same IDs whose text enters the retry.
        let mut confirmed = HashSet::new();
        for (client_id, content) in source
            .item_payloads()
            .filter_map(|item| match item {
                ThreadItemPayload::UserMessage {
                    client_id, content, ..
                } => Some((client_id.as_deref(), content)),
                _ => None,
            })
            .skip(/*original prompt*/ 1)
        {
            if let Some(id) = client_id {
                confirmed.insert(id);
            }
            items.push(UserInput::Text {
                text: "\n".to_string(),
                text_elements: Vec::new(),
            });
            items.extend_from_slice(content);
        }
        if let Some(input) = &mut input_state {
            input.settle_input_terminals(&HashMap::new(), &confirmed);
        }
        let retry_display = ChatWidget::user_message_display_from_inputs(items);

        self.config = retry_config.clone();
        let selected_profile = self.selected_server_profile(thread_id);
        let started = app_server
            .fork_thread_at(
                &self.local_settings,
                retry_config,
                thread_id,
                /*last_turn_id*/ None,
                /*before_turn_id*/ Some(turn_id),
                ForkGoalContinuation::DeferUntilNextTurn,
                selected_profile.as_ref(),
            )
            .await;
        let started = match started {
            Ok(started) => started,
            Err(err) => {
                self.fail_safety_buffered_branch(input_state, prompt, err);
                return;
            }
        };
        let retry_thread_id = started.session.thread_id;
        *approval_policy = started.session.approval_policy;
        *approvals_reviewer = Some(started.session.approvals_reviewer);
        *active_permission_profile = started.session.active_permission_profile.clone();

        self.detach_current_thread_for_navigation(app_server, Some(retry_thread_id))
            .await;
        let attachment = self
            .replace_chat_widget_with_app_server_thread(
                tui,
                started,
                ThreadAttachPresentation::SessionLineage,
                /*initial_user_message*/ None,
                session_lifecycle::OutgoingInput::QuestionsAndPicker,
            )
            .await;
        let input_state =
            self.retry_input_after_attachment(retry_thread_id, input_state, &confirmed);
        if let Err(err) = attachment {
            self.fail_safety_buffered_branch(input_state, prompt, err);
            return;
        }

        if let Some(selection) = &selected_profile {
            self.adopt_inherited_server_selection(selection);
        }
        let failure_input_state = input_state.clone();
        self.chat_widget.restore_thread_input_state(
            input_state,
            ThreadInputStateRestoreMode {
                preserve_in_flight_turn: false,
            },
        );
        self.chat_widget
            .prepare_safety_buffered_retry_submission(prompt.clone(), &retry_client_id);
        if let Err(err) = self
            .submit_thread_op(app_server, retry_thread_id, turn)
            .await
        {
            self.fail_safety_buffered_branch(failure_input_state, prompt, err);
            return;
        }
        self.chat_widget
            .commit_safety_buffered_retry_submission(retry_display, &retry_client_id);
    }

    // Merge-safety anchor: a clear error leaves the settled source live. Replay can
    // fail after replacement. Only the installed fork may drop source-owned input.
    fn retry_input_after_attachment(
        &mut self,
        retry_thread_id: ThreadId,
        captured: Option<ThreadInputState>,
        confirmed: &HashSet<&str>,
    ) -> Option<ThreadInputState> {
        // SAFETY: read only the primary identity match. Rust owns both snapshots.
        unsafe {
            core::arch::asm!(
                "test {attached}, {attached}",
                "jnz {fork}",
                "jmp {source}",
                attached = in(reg_byte) u8::from(self.primary_thread_id == Some(retry_thread_id)),
                fork = label { return captured.map(ThreadInputState::for_fork); },
                source = label {
                    let mut live = self.chat_widget.capture_thread_input_state()?;
                    live.settle_input_terminals(&HashMap::new(), confirmed);
                    return Some(live);
                },
                options(noreturn, nomem, nostack)
            )
        }
    }

    fn fail_safety_buffered_branch(
        &mut self,
        input_state: Option<ThreadInputState>,
        prompt: UserMessage,
        err: impl std::fmt::Display,
    ) {
        self.chat_widget.restore_thread_input_state(
            input_state,
            ThreadInputStateRestoreMode {
                preserve_in_flight_turn: false,
            },
        );
        self.chat_widget.cancel_safety_buffered_retry_submission();
        self.chat_widget.restore_user_message_to_composer(prompt);
        self.chat_widget
            .add_error_message(format!("Failed to retry with a faster model: {err}"));
    }
}

fn safety_retry_fork_point<'a>(turns: &'a [Turn], turn_id: &str) -> Result<&'a Turn> {
    let Some(turn_index) = turns.iter().position(|turn| turn.id == turn_id) else {
        return Err(color_eyre::eyre::eyre!(
            "interrupted turn {turn_id} is missing from the source thread"
        ));
    };
    if turn_index + 1 != turns.len() {
        return Err(color_eyre::eyre::eyre!(
            "interrupted turn {turn_id} is no longer the latest turn"
        ));
    }
    if turns[turn_index].status == TurnStatus::InProgress {
        return Err(color_eyre::eyre::eyre!(
            "interrupted turn {turn_id} is still in progress"
        ));
    }

    if let Some(previous_turn) = turns[..turn_index].last()
        && previous_turn.status == TurnStatus::InProgress
    {
        return Err(color_eyre::eyre::eyre!(
            "previous turn {} is still in progress",
            previous_turn.id
        ));
    }

    Ok(&turns[turn_index])
}

#[cfg(test)]
#[path = "safety_buffering_tests.rs"]
mod tests;
