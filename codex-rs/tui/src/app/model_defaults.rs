//! Apply complete session model choices after server acceptance, separately from saved defaults.
//!
//! A successful config write can still be overridden. Report that distinction without
//! replacing the active task's explicit selection with launch-time configuration.

use super::App;
use crate::app_server_session::AppServerSession;
use crate::app_server_session::ThreadSettingsOwner;
use crate::backend_id::BackendId;
use crate::chatwidget::PickerInputOrigin;
use crate::service_tier_resolution;
use codex_app_server_client::AppServerRequestHandle;
use codex_app_server_protocol::ConfigEdit;
use codex_app_server_protocol::ThreadSettings;
use codex_app_server_protocol::WriteStatus;
use codex_protocol::ThreadId;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::openai_models::ReasoningEffort;
use color_eyre::eyre::Result;

pub(super) struct PendingModelDefaultSelection {
    thread_id: ThreadId,
    model: String,
    choice: ModelSelectionChoice,
    mode: ModeKind,
    offer_sparkle: bool,
    request_handle: AppServerRequestHandle,
    backend_id: BackendId,
    picker_input_uses_app_events: bool,
}

enum ModelSelectionChoice {
    Default(Option<ReasoningEffort>),
    AllModes(Option<ReasoningEffort>),
    Advanced(ReasoningEffort),
}

impl ModelSelectionChoice {
    fn effort(&self) -> Option<ReasoningEffort> {
        match self {
            Self::Default(effort) | Self::AllModes(effort) => effort.clone(),
            Self::Advanced(effort) => Some(effort.clone()),
        }
    }
}

impl App {
    // Merge-safety anchor: a combined picker choice saves through its originating server only after applied settings match.
    pub(super) async fn apply_default_model_selection(
        &mut self,
        app_server: &mut AppServerSession,
        model: String,
        effort: Option<ReasoningEffort>,
        offer_sparkle: bool,
    ) {
        self.apply_model_selection(
            app_server,
            model,
            ModelSelectionChoice::Default(effort),
            offer_sparkle,
        )
        .await;
    }

    pub(super) async fn apply_advanced_model_selection(
        &mut self,
        app_server: &mut AppServerSession,
        model: String,
        effort: ReasoningEffort,
        offer_sparkle: bool,
    ) {
        self.apply_model_selection(
            app_server,
            model,
            ModelSelectionChoice::Advanced(effort),
            offer_sparkle,
        )
        .await;
    }

    pub(super) async fn apply_all_modes_model_selection(
        &mut self,
        app_server: &mut AppServerSession,
        model: String,
        effort: Option<ReasoningEffort>,
        offer_sparkle: bool,
    ) {
        self.apply_model_selection(
            app_server,
            model,
            ModelSelectionChoice::AllModes(effort),
            offer_sparkle,
        )
        .await;
    }

    async fn apply_model_selection(
        &mut self,
        app_server: &mut AppServerSession,
        model: String,
        choice: ModelSelectionChoice,
        offer_sparkle: bool,
    ) {
        let replaced_pending = self.pending_model_default_selection.take().is_some();
        let effort = choice.effort();
        if let Some(mut params) = self.active_thread_model_setting_update_params(model.clone()) {
            let effective = self.chat_widget.effective_collaboration_mode();
            let unchanged = !replaced_pending
                && effective.model() == model
                && effective.reasoning_effort() == effort;
            params.effort = effort.clone();
            params.collaboration_mode = Some(effective.with_updates(
                Some(model.clone()),
                Some(effort.clone()),
                /*developer_instructions*/ None,
            ));
            if self.send_model_settings_update(app_server, params).await {
                let selection = PendingModelDefaultSelection {
                    thread_id: self
                        .active_thread_id
                        .expect("active thread supplied params"),
                    model,
                    choice,
                    mode: effective.mode,
                    offer_sparkle,
                    request_handle: app_server.request_handle(),
                    backend_id: app_server.backend_id(),
                    picker_input_uses_app_events: self.chat_widget.picker_input_uses_app_events(),
                };
                if unchanged {
                    self.finish_default_model_selection(
                        selection, /*live_confirmation*/ false,
                    )
                    .await;
                } else {
                    self.pending_model_default_selection = Some(selection);
                }
                return;
            }
            if app_server.thread_settings_update_supported {
                self.chat_widget
                    .retain_input_after_failed_permission_selection();
                return;
            }
        }

        // A legacy server without the settings API, or no active thread, keeps the local path.
        let all_modes = matches!(&choice, ModelSelectionChoice::AllModes(_));
        match choice {
            ModelSelectionChoice::Default(effort) | ModelSelectionChoice::AllModes(effort) => {
                let model_changed = self.chat_widget.current_model() != model
                    || self.chat_widget.current_collaboration_mode().model() != model;
                if model_changed {
                    self.chat_widget.set_model(&model);
                    self.sync_active_thread_service_tier_to_cached_session()
                        .await;
                }
                self.on_update_reasoning_effort(effort.clone());
                if all_modes {
                    self.config.model = Some(model.clone());
                    self.on_update_plan_mode_reasoning_effort(effort.clone());
                }
                self.persist_model_selection(
                    app_server.request_handle(),
                    model,
                    effort.clone(),
                    all_modes.then_some(&effort),
                    /*displayed*/ true,
                )
                .await;
            }
            ModelSelectionChoice::Advanced(effort) => {
                self.finish_advanced_model_selection(
                    app_server.request_handle(),
                    model,
                    effort,
                    /*displayed*/ true,
                    /*offer_sparkle*/ false,
                )
                .await;
            }
        }
    }

    pub(super) fn take_confirmed_default_model_selection(
        &mut self,
        thread_id: ThreadId,
        settings: &ThreadSettings,
    ) -> Option<PendingModelDefaultSelection> {
        if self
            .pending_model_default_selection
            .as_ref()
            .is_some_and(|pending| {
                pending.thread_id == thread_id
                    && pending.model == settings.model
                    && pending.choice.effort() == settings.effort
                    && pending.mode == settings.collaboration_mode.mode
            })
        {
            self.pending_model_default_selection.take()
        } else {
            None
        }
    }

    pub(super) fn clear_pending_model_default_for_thread(&mut self, thread_id: Option<ThreadId>) {
        if self
            .pending_model_default_selection
            .as_ref()
            .is_some_and(|pending| Some(pending.thread_id) == thread_id)
        {
            self.pending_model_default_selection = None;
        }
    }

    pub(super) fn model_selection_pending_for_thread(&self, thread_id: Option<ThreadId>) -> bool {
        self.pending_model_default_selection
            .as_ref()
            .is_some_and(|pending| Some(pending.thread_id) == thread_id)
    }

    pub(super) async fn finish_default_model_selection(
        &mut self,
        selection: PendingModelDefaultSelection,
        live_confirmation: bool,
    ) {
        let displayed = self.active_thread_id == Some(selection.thread_id)
            && self.chat_widget.thread_id() == Some(selection.thread_id);
        let input_origin = selection
            .picker_input_uses_app_events
            .then(|| PickerInputOrigin {
                backend_id: selection.backend_id,
                thread_id: selection.thread_id,
                model: selection.model.clone(),
                mode: selection.mode,
                effort: selection.choice.effort(),
            });
        let all_modes = matches!(&selection.choice, ModelSelectionChoice::AllModes(_));
        match selection.choice {
            ModelSelectionChoice::Default(effort) | ModelSelectionChoice::AllModes(effort) => {
                self.sync_confirmed_default_model_to_cached_session(
                    selection.thread_id,
                    &selection.model,
                    &effort,
                    all_modes.then_some(&effort),
                )
                .await;
                if displayed {
                    if selection.mode == ModeKind::Plan {
                        // The server snapshot owns the active Plan settings; keep the separate default mode in sync too.
                        self.chat_widget.set_model(&selection.model);
                    }
                    self.on_update_reasoning_effort(effort.clone());
                } else {
                    self.config.model_reasoning_effort = effort.clone();
                }
                if all_modes {
                    self.config.model = Some(selection.model.clone());
                    if displayed {
                        self.on_update_plan_mode_reasoning_effort(effort.clone());
                    } else {
                        self.config.plan_mode_reasoning_effort = effort.clone();
                    }
                }
                if displayed && selection.offer_sparkle {
                    self.chat_widget
                        .on_sparkle_model_selected_from_picker(&selection.model);
                }
                self.persist_model_selection(
                    selection.request_handle,
                    selection.model,
                    effort.clone(),
                    all_modes.then_some(&effort),
                    displayed,
                )
                .await;
            }
            ModelSelectionChoice::Advanced(effort) => {
                let plan_effort = Some(effort.clone());
                self.sync_confirmed_default_model_to_cached_session(
                    selection.thread_id,
                    &selection.model,
                    &Some(effort.clone()),
                    Some(&plan_effort),
                )
                .await;
                self.finish_advanced_model_selection(
                    selection.request_handle,
                    selection.model,
                    effort,
                    displayed,
                    selection.offer_sparkle,
                )
                .await;
            }
        }
        if let Some(input_origin) = input_origin {
            self.confirm_picker_input_release(&input_origin, live_confirmation)
                .await;
        }
        if displayed
            && live_confirmation
            && !self.settle_settings_selection(/*release_model_initial*/ true)
            && let Some(initial) = self.chat_widget.initial_user_message.take()
        {
            self.chat_widget.restore_user_message_to_composer(initial);
        }
    }

    async fn finish_advanced_model_selection(
        &mut self,
        request_handle: AppServerRequestHandle,
        model: String,
        effort: ReasoningEffort,
        displayed: bool,
        offer_sparkle: bool,
    ) {
        if displayed {
            self.app_event_tx
                .send(crate::app_event::AppEvent::FollowTranscript);
        }
        let default_effort = if displayed {
            let default_effort = self.on_apply_advanced_reasoning(&model, effort.clone());
            self.sync_active_thread_service_tier_to_cached_session()
                .await;
            default_effort
        } else {
            self.apply_advanced_reasoning_default(&model)
        };
        if displayed && offer_sparkle {
            self.chat_widget
                .on_sparkle_model_selected_from_picker(&model);
        }
        if let Some(default_effort) = default_effort.as_ref()
            && let Err(err) = self
                .persist_model_defaults_with_feedback(
                    request_handle,
                    crate::config_update::build_model_selection_edits(
                        model.as_str(),
                        Some(default_effort),
                    ),
                    "default model and reasoning effort",
                    displayed,
                )
                .await
        {
            let error = crate::config_update::format_config_error(&err);
            tracing::error!(error = %error, "failed to persist conversation model");
            if displayed {
                self.chat_widget
                    .add_error_message(format!("Failed to save default model: {error}"));
            }
        } else if displayed {
            self.chat_widget.add_info_message(
                format!("Model changed to {model} {effort} for this conversation"),
                /*hint*/ None,
            );
        } else {
            tracing::info!(%model, %effort, "selected model and reasoning for background conversation");
        }
    }

    pub(super) async fn persist_default_model_selection(
        &mut self,
        request_handle: AppServerRequestHandle,
        model: String,
        effort: Option<ReasoningEffort>,
        displayed: bool,
    ) {
        self.persist_model_selection(
            request_handle,
            model,
            effort,
            /*plan_effort*/ None,
            displayed,
        )
        .await;
    }

    async fn persist_model_selection(
        &mut self,
        request_handle: AppServerRequestHandle,
        model: String,
        effort: Option<ReasoningEffort>,
        plan_effort: Option<&Option<ReasoningEffort>>,
        displayed: bool,
    ) {
        if displayed {
            self.app_event_tx
                .send(crate::app_event::AppEvent::FollowTranscript);
        }
        let mut edits =
            crate::config_update::build_model_selection_edits(model.as_str(), effort.as_ref());
        if let Some(plan_effort) = plan_effort {
            edits.push(plan_effort.as_ref().map_or_else(
                || crate::config_update::clear_config_value("plan_mode_reasoning_effort"),
                |effort| {
                    crate::config_update::replace_config_value(
                        "plan_mode_reasoning_effort",
                        serde_json::json!(effort.to_string()),
                    )
                },
            ));
        }
        match self
            .persist_model_defaults_with_feedback(
                request_handle,
                edits,
                if plan_effort.is_some() {
                    "default model, reasoning effort, and Plan reasoning effort"
                } else {
                    "default model and reasoning effort"
                },
                displayed,
            )
            .await
        {
            Ok(()) => {
                let effort_label = effort
                    .as_ref()
                    .map(std::string::ToString::to_string)
                    .unwrap_or_else(|| "default".to_string());
                tracing::info!("Selected model: {model}, Selected effort: {effort_label}");
                if displayed {
                    let mut message = format!("Model changed to {model}");
                    if let Some(label) = Self::reasoning_label_for(&model, effort.as_ref()) {
                        message.push(' ');
                        message.push_str(&label);
                    }
                    self.chat_widget.add_info_message(message, /*hint*/ None);
                }
            }
            Err(err) => {
                let error = crate::config_update::format_config_error(&err);
                tracing::error!(error = %error, "failed to persist model selection");
                if displayed {
                    self.chat_widget
                        .add_error_message(format!("Failed to save default model: {error}"));
                }
            }
        }
    }

    pub(super) async fn select_session_model(
        &mut self,
        app_server: &mut AppServerSession,
        model: String,
        effort: Option<ReasoningEffort>,
        service_tier: Option<String>,
    ) {
        self.clear_pending_model_default_for_thread(self.active_thread_id);
        // Changing effort or speed for the effective model must preserve permissions.
        let model_changed = self.chat_widget.current_model() != model;
        let params = if model_changed {
            self.active_thread_model_setting_update_params(model.clone())
        } else {
            self.active_thread_reasoning_setting_update_params(effort.clone())
        };
        if let Some(mut params) = params {
            params.effort = effort.clone();
            params.collaboration_mode = Some(
                self.chat_widget
                    .effective_collaboration_mode()
                    .with_updates(
                        Some(model.clone()),
                        Some(effort.clone()),
                        /*developer_instructions*/ None,
                    ),
            );
            params.service_tier = match service_tier.as_ref() {
                Some(tier) => Some(Some(tier.clone())),
                None => service_tier_resolution::service_tier_update_for_core(
                    self.chat_widget.config_ref(),
                    &self.local_settings.notices,
                    &model,
                    &self.model_catalog.models,
                ),
            };
            if !self.send_model_settings_update(app_server, params).await {
                if app_server.thread_settings_update_supported {
                    self.chat_widget
                        .retain_input_after_failed_permission_selection();
                    return;
                }
                if app_server.thread_params_mode().settings_owner() == ThreadSettingsOwner::Server {
                    self.chat_widget.add_error_message(
                        "This cloud conversation does not support changing its model from the TUI."
                            .into(),
                    );
                    self.chat_widget
                        .retain_input_after_failed_permission_selection();
                    return;
                }
                if service_tier
                    .as_deref()
                    .is_some_and(|tier| tier != SERVICE_TIER_DEFAULT_REQUEST_VALUE)
                {
                    self.chat_widget.add_error_message(
                        "Model selection requires an app server with thread/settings/update support."
                            .into(),
                    );
                    self.chat_widget
                        .retain_input_after_failed_permission_selection();
                    return;
                }
            }
        }
        let in_plan_mode = self.chat_widget.effective_collaboration_mode().mode == ModeKind::Plan;
        let ultra = effort == Some(ReasoningEffort::Ultra);
        let clear_default_ultra = self
            .chat_widget
            .current_collaboration_mode()
            .reasoning_effort()
            == Some(ReasoningEffort::Ultra)
            && self.config.model_reasoning_effort != Some(ReasoningEffort::Ultra);
        let clear_plan_ultra = self.chat_widget.config_ref().plan_mode_reasoning_effort
            == Some(ReasoningEffort::Ultra)
            && self.config.plan_mode_reasoning_effort != Some(ReasoningEffort::Ultra);
        if model_changed {
            self.chat_widget.set_model(&model);
        }
        if !in_plan_mode
            || (self.chat_widget.current_collaboration_mode().model() == model
                && (ultra || clear_default_ultra))
        {
            self.chat_widget.set_reasoning_effort(effort.clone());
        }
        if in_plan_mode || ultra || clear_plan_ultra {
            self.chat_widget
                .set_plan_mode_reasoning_effort(effort.clone());
        }
        if let Some(service_tier) = service_tier.as_ref() {
            self.chat_widget
                .set_service_tier(Some(service_tier.clone()));
        }
        self.sync_active_thread_service_tier_to_cached_session()
            .await;
        let mut message = format!("Model changed to {model}");
        if let Some(label) = Self::reasoning_label_for(&model, effort.as_ref()) {
            message.push(' ');
            message.push_str(&label);
        }
        if let Some(service_tier) = service_tier {
            message.push(' ');
            message.push_str(if service_tier == SERVICE_TIER_DEFAULT_REQUEST_VALUE {
                "standard"
            } else if service_tier == ServiceTier::Fast.request_value() {
                "fast"
            } else {
                &service_tier
            });
        }
        message.push_str(" for this session only");
        self.chat_widget.add_info_message(message, /*hint*/ None);
    }

    pub(super) async fn persist_model_defaults(
        &mut self,
        request_handle: AppServerRequestHandle,
        edits: Vec<ConfigEdit>,
        setting: &str,
    ) -> Result<()> {
        self.persist_model_defaults_with_feedback(
            request_handle,
            edits,
            setting,
            /*displayed*/ true,
        )
        .await
    }

    async fn persist_model_defaults_with_feedback(
        &mut self,
        request_handle: AppServerRequestHandle,
        edits: Vec<ConfigEdit>,
        setting: &str,
        displayed: bool,
    ) -> Result<()> {
        let response = crate::config_update::write_config_batch(request_handle, edits).await?;
        if response.status == WriteStatus::OkOverridden {
            if displayed {
                self.chat_widget.add_warning_message(format!(
                    "Saved {setting}, but a higher-priority configuration layer overrides the saved value."
                ));
            } else {
                tracing::warn!(%setting, "saved setting is overridden by a higher-priority configuration layer");
            }
        }
        Ok(())
    }
}
