//! In-app session picker transitions, preserving per-thread input and the view on cancellation.

use super::*;

impl App {
    pub(super) fn confirm_picker_attachment(
        &mut self,
        server: &mut AppServerSession,
        id: ThreadId,
    ) {
        if self.primary_thread_id == Some(id)
            && self.active_thread_id == Some(id)
            && self.thread_event_channels.get(&id).is_some_and(|channel| {
                channel.attachment() == ThreadEventAttachment::Live
                    && channel
                        .backend_id
                        .is_none_or(|backend| backend == server.backend_id())
            })
            && server.attach_picker_restore(id)
        {
            // A pending discovery may already have consumed the old archive on this stream.
            self.agents_overview.removed_threads.remove(&id);
            if let Some(pending) = self.agents_overview.refresh_notifications.get_mut(&id) {
                pending.retain(|notification| {
                    !matches!(notification, ServerNotification::ThreadArchived(_))
                });
            }
            self.navigation.replaced_attachment(server.backend_id(), id);
        }
    }

    pub(super) async fn capture_session_inputs(&mut self) {
        for (id, channel) in &self.thread_event_channels {
            if let Some(input_state) = channel.store.lock().await.input_state.clone() {
                self.agents_overview.input_states.insert(*id, input_state);
            }
        }
        if let Some(current_thread_id) = self.current_displayed_thread_id()
            && let Some(input_state) = self.chat_widget.capture_thread_input_state()
        {
            self.agents_overview
                .input_states
                .insert(current_thread_id, input_state);
        }
    }

    pub(super) async fn open_resume_picker_for_backends(
        &mut self,
        tui: &mut tui::Tui,
        backends: &mut super::backend_sessions::BackendSessions,
    ) -> Result<AppRunControl> {
        let displayed_session = backends.displayed;
        let displayed_owner = backends.displayed_owner();
        let selection =
            crate::resume_picker::run_resume_picker_from_existing_session_with_app_servers(
                crate::uses_remote_workspace_or_environment(
                    &self.app_server_target,
                    &self.environment_manager,
                ),
                tui,
                &self.config,
                &self.local_settings,
                /*show_all*/ false,
                /*include_non_interactive*/ false,
                crate::resume_picker::ResumePickerAppServers::new(
                    backends.picker_views(),
                    displayed_owner,
                ),
                self.primary_thread_id
                    .or(self.current_displayed_thread_id()),
            )
            .await;
        match selection {
            Ok(mut outcome) => {
                // A deferred selection can poll its parked stream before activation. Loss or deletion must invalidate the receipt there too.
                if let Some(restore) = outcome
                    .restored
                    .take_if(|restore| restore.backend != displayed_owner)
                    && let Some(slot) = backends.listening_slot(restore.backend)
                {
                    backends
                        .session_at_mut(slot)
                        .set_picker_restore(Some(restore));
                }
                self.apply_resume_picker_outcome(
                    tui,
                    backends.session_at_mut(displayed_session),
                    outcome,
                )
                .await
            }
            Err(err) => {
                self.add_session_picker_error(format!("Failed to open session picker: {err}"));
                self.chat_widget.maybe_send_next_queued_input();
                Ok(AppRunControl::Continue)
            }
        }
    }

    pub(super) async fn apply_resume_picker_outcome(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        outcome: crate::resume_picker::PickerOutcome,
    ) -> Result<AppRunControl> {
        // Merge-safety anchor: dispose the archived lifetime before capturing inputs or restoring a selection, even when the same picker already unarchived it.
        for (backend, id) in outcome.archived {
            self.navigation.retire(backend, id);
            let channel = self.thread_event_channels.get(&id);
            if channel
                .and_then(|channel| channel.backend_id)
                .unwrap_or(app_server.backend_id())
                != backend
            {
                continue;
            }
            if self.current_displayed_thread_id() == Some(id) {
                self.chat_widget.retire_archived_input();
            }
            if let Some(channel) = self.thread_event_channels.get_mut(&id) {
                channel.mark_replay_only();
            }
            self.retire_parked_input(id).await;
        }
        app_server.set_picker_restore(outcome.restored);
        let result = self
            .apply_resume_picker_selection(tui, app_server, outcome.selection)
            .await;
        app_server.set_picker_restore(None);
        result
    }

    pub(super) async fn retire_parked_input(&mut self, id: ThreadId) {
        if let Some(channel) = self.thread_event_channels.get(&id) {
            let mut store = channel.store.lock().await;
            store.discard_questions();
            if let Some(input) = store.input_state.as_mut() {
                input.retire_archived_input();
            }
        }
        if let Some(input) = self.agents_overview.input_states.get_mut(&id) {
            input.retire_archived_input();
        }
        self.agents_overview.detached_answers.remove(&id);
    }

    pub(super) async fn apply_resume_picker_selection(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        selection: SessionSelection,
    ) -> Result<AppRunControl> {
        match selection {
            SessionSelection::Resume(target_session) => {
                if target_session.backend_id != app_server.backend_id() {
                    self.app_event_tx
                        .send(AppEvent::ResumeBackendSession(target_session));
                    return Ok(AppRunControl::Continue);
                }
                let thread_id = target_session.thread_id;
                let switching_threads = self.current_displayed_thread_id() != Some(thread_id);
                if switching_threads {
                    self.capture_session_inputs().await;
                }
                if let AppRunControl::Exit(reason) = self
                    .resume_target_session(tui, app_server, target_session)
                    .await?
                {
                    return Ok(AppRunControl::Exit(reason));
                }
                if switching_threads
                    && self.current_displayed_thread_id() == Some(thread_id)
                    && let Some(mut input_state) =
                        self.agents_overview.input_states.remove(&thread_id)
                {
                    input_state.provider_error = None;
                    self.restore_session_draft(thread_id, input_state, None)
                        .await;
                }
                if self.active_thread_id == Some(thread_id)
                    && self
                        .chat_widget
                        .selected_index_for_present_view(AGENTS_OVERVIEW_VIEW_ID)
                        .is_some()
                {
                    if let Ok(mut state) = self.agents_overview.view_state.lock() {
                        state.completion = Some(crate::bottom_pane::ViewCompletion::Accepted);
                    }
                    self.chat_widget.pre_draw_tick();
                }
            }
            SessionSelection::Exit
            | SessionSelection::StartFresh
            | SessionSelection::AgentsOverview => {
                self.refresh_in_memory_config_from_disk_best_effort("closing the session picker")
                    .await;
            }
            SessionSelection::Fork(_) => {}
        }

        self.chat_widget.maybe_send_next_queued_input();
        // Leaving alt-screen may blank the inline viewport; force a redraw either way.
        tui.frame_requester().schedule_frame();
        Ok(AppRunControl::Continue)
    }

    pub(super) fn add_session_picker_error(&mut self, message: String) {
        if self
            .chat_widget
            .selected_index_for_present_view(AGENTS_OVERVIEW_VIEW_ID)
            .is_some()
        {
            self.chat_widget.show_selection_view(SelectionViewParams {
                title: Some("Unable to resume session".to_string()),
                subtitle: Some(message.clone()),
                items: vec![SelectionItem {
                    name: "Return to command center".to_string(),
                    dismiss_on_select: true,
                    ..Default::default()
                }],
                ..SelectionViewParams::picker()
            });
        }
        self.chat_widget.add_error_message(message);
    }
}
