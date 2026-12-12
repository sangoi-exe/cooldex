use super::*;
use crate::chatwidget::UserMessage;
use codex_app_server_client::AppServerEvent;

impl App {
    pub(super) async fn revert_session_for_prompt_edit(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        selected_cell: Arc<dyn HistoryCell>,
        mut prompt: UserMessage,
    ) -> Result<()> {
        if self.chat_widget.thread_id() != Some(thread_id) {
            return Ok(());
        }
        if self.app_server_target.uses_remote_workspace()
            && (!prompt.local_images.is_empty() || prompt.text.trim_start().starts_with(['/', '!']))
        {
            self.chat_widget.add_error_message(
                "This remote prompt contains local image paths or command syntax that cannot be restored safely. Write a new message and reattach any images.".into(),
            );
            tui.frame_requester().schedule_frame();
            return Ok(());
        }
        if !self
            .transcript_cells
            .iter()
            .any(|cell| Arc::ptr_eq(cell, &selected_cell))
        {
            self.restore_backtrack_prompt_after_revert_error(
                prompt,
                "the selected prompt is no longer visible",
            );
            tui.frame_requester().schedule_frame();
            return Ok(());
        }
        let Some(selected_user) = selected_cell
            .as_any()
            .downcast_ref::<crate::history_cell::UserHistoryCell>()
        else {
            self.restore_backtrack_prompt_after_revert_error(
                prompt,
                "the selected prompt is no longer visible",
            );
            tui.frame_requester().schedule_frame();
            return Ok(());
        };
        let history_window = app_server.thread_history_window(thread_id);
        let selection: Result<(String, Vec<Turn>)> = async {
            let channel = self.thread_event_channels.get(&thread_id).ok_or_else(|| {
                color_eyre::eyre::eyre!("the selected thread is no longer available")
            })?;
            let (stored_turns, latest_turn_id) = {
                let store = channel.store.lock().await;
                (store.turns.clone(), store.latest_turn_id.clone())
            };
            let thread = app_server
                .thread_read(thread_id, /*include_turns*/ false)
                .await?;
            if thread.history_mode == codex_app_server_protocol::ThreadHistoryMode::Legacy {
                color_eyre::eyre::bail!(
                    "the app server does not support editing prompts in legacy history"
                );
            }
            let visible_sources =
                crate::app_backtrack::visible_user_sources(&self.transcript_cells);
            let mut turns = app_server
                .history_with_live_items(
                    thread_id,
                    &stored_turns,
                    latest_turn_id.as_deref(),
                    &visible_sources,
                )
                .await?;
            let (selected_turn_id, selected_item_id) =
                crate::app_backtrack::prompt_edit_item_identity(selected_user, &turns)?;
            let cut = turns
                .iter()
                .position(|turn| turn.id == selected_turn_id)
                .ok_or_else(|| color_eyre::eyre::eyre!("the selected turn disappeared"))?;
            let raw_items = app_server
                .prompt_edit_raw_turn_items(thread_id, &selected_turn_id, &selected_item_id)
                .await?;
            crate::app_backtrack::validate_prompt_edit_target(
                &turns[cut],
                &raw_items,
                &selected_item_id,
                &mut prompt,
            )?;
            turns.truncate(cut);
            Ok((selected_turn_id, turns))
        }
        .await;
        let (before_turn_id, mut retained_turns) = match selection {
            Ok(selection) => selection,
            Err(err) => {
                self.restore_backtrack_prompt_after_revert_error(prompt, err);
                tui.frame_requester().schedule_frame();
                return Ok(());
            }
        };
        let reverted = match app_server.revert_thread(thread_id, before_turn_id).await {
            Ok(reverted) => reverted,
            Err(err) => {
                // Validation and unsupported-method errors leave history unchanged. Other
                // failures can arrive after the server has already committed the revert.
                if matches!(&err, codex_app_server_client::TypedRequestError::Server { source, .. }
                if matches!(source.code, -32602..=-32600))
                {
                    self.restore_backtrack_prompt_after_revert_error(prompt, err);
                    tui.frame_requester().schedule_frame();
                    return Ok(());
                }
                self.chat_widget.restore_user_message_to_composer(prompt);
                return Err(color_eyre::Report::new(err).wrap_err(
                    "prompt edit could not be confirmed; resume this session to reload its history",
                ));
            }
        };
        self.chat_widget
            .restore_user_message_to_composer(prompt.clone());
        // Stop on any post-mutation failure: accepting input against the old displayed
        // transcript would hide the fact that server history has already changed.
        tokio::time::timeout(Duration::from_secs(/*secs*/ 10), async {
            while let Some(event) = app_server.next_event().await {
                let is_reverted = event.backend_id == app_server.backend_id() && matches!(
                    &event.event,
                    AppServerEvent::ServerNotification(notification)
                        if matches!(notification.as_ref(), ServerNotification::ThreadReverted(notification)
                            if notification.thread_id == thread_id.to_string())
                );
                self.handle_backend_event(app_server, event).await;
                if is_reverted {
                    return Ok(());
                }
            }
            Err(color_eyre::eyre::eyre!("app-server disconnected"))
        }).await
            .wrap_err("history was reverted, but refreshing the session timed out; resume this session to reload it")??;
        // Merge-safety anchor: a removed compaction must re-anchor the display after the committed edit, not during ordinary reattachment.
        let had_older_history = app_server.has_older_history(thread_id);
        let refreshed = app_server
            .refresh_history_after_prompt_edit(&self.local_settings, self.config.clone(), thread_id)
            .await
            .wrap_err("history was reverted, but refreshing the session failed; resume this session to reload it")?;
        let (rollout_path, retained_turns, session_prefix) = match refreshed {
            // A new checkpoint defines a new view; only its resumed seed and pagination apply.
            Some(started) if history_window != app_server.thread_history_window(thread_id) => {
                (started.session.rollout_path, started.turns, Vec::new())
            }
            same_view => {
                app_server.refresh_retained_history_after_prompt_edit(
                    thread_id, &reverted, &mut retained_turns, had_older_history,
                ).await
                    .wrap_err("history was reverted, but refreshing retained items failed; resume this session to reload it")?;
                // A same-view replay replaces turn items, not its session header or lineage.
                let session_prefix = self
                    .transcript_cells
                    .iter()
                    .filter(|cell| history_cell::is_session_history_prefix_cell(cell.as_ref()))
                    .cloned()
                    .collect();
                let rollout_path =
                    same_view.map_or(reverted.thread.path, |started| started.session.rollout_path);
                (rollout_path, retained_turns, session_prefix)
            }
        };
        app_server.select_older_page_after_prompt_edit(thread_id, &retained_turns).await
            .wrap_err("history was reverted, but resolving older history failed; resume this session to reload it")?;
        let latest_turn_id = match reverted.turns_backwards_cursor {
            Some(cursor) => {
                let page = app_server.thread_turns_page(thread_id, Some(cursor), 1).await
                    .wrap_err("history was reverted, but reading the replacement tail failed; resume this session to reload it")?;
                Some(
                    page.data
                        .into_iter()
                        .next()
                        .ok_or_else(|| {
                            color_eyre::eyre::eyre!(
                                "the replacement tail cursor did not identify a turn"
                            )
                        })?
                        .id,
                )
            }
            None => None,
        };
        // Preserve the widget and unrelated threads; only replace this replay store.
        self.chat_widget.restore_thread_input_state(
            /*input_state*/ None,
            crate::chatwidget::ThreadInputStateRestoreMode {
                preserve_in_flight_turn: false,
            },
        );
        self.chat_widget
            .set_queue_autosend_suppressed(/*suppressed*/ true);
        self.abort_thread_event_listener(thread_id);
        if let Some(mut rx) = self.active_thread_rx.take() {
            while let Ok(event) = rx.try_recv() {
                if let ThreadBufferedEvent::Notification(notification) = event {
                    self.chat_widget.handle_server_notification(
                        *notification,
                        Some(ReplayKind::ThreadSnapshot),
                    );
                }
            }
        }
        let stored_session = match self.thread_event_channels.get(&thread_id) {
            Some(channel) => channel
                .store
                .lock()
                .await
                .session
                .clone()
                .ok_or_else(|| color_eyre::eyre::eyre!("reverted thread has no session")),
            None => Err(color_eyre::eyre::eyre!(
                "reverted thread is no longer available"
            )),
        };
        let mut session = match stored_session {
            Ok(session) => session,
            Err(error) => {
                self.chat_widget.restore_user_message_to_composer(prompt);
                return Err(error);
            }
        };
        session.rollout_path = rollout_path.clone();
        if self.primary_thread_id == Some(thread_id) {
            self.primary_session_configured = Some(session.clone());
        }
        self.thread_event_channels.remove(&thread_id);
        self.active_thread_id = None;
        self.recap.reset_for_new_thread(Instant::now());
        self.recap.seed_from_turns(&retained_turns, Instant::now());
        self.retain_realtime_replay_state_before_replace();
        self.forget_realtime_replay_thread(thread_id);
        self.chat_widget
            .reset_after_prompt_revert(rollout_path, &[]);
        self.pending_thread_switch_resets += 1;
        self.app_event_tx
            .send(AppEvent::ResetTranscriptForThreadSwitch);
        self.chat_widget
            .replay_thread_turns(retained_turns.clone(), ReplayKind::ThreadSnapshot);
        self.chat_widget.restore_user_message_to_composer(prompt);
        {
            let channel = self.ensure_thread_channel(thread_id);
            let mut store = channel.store.lock().await;
            store.set_session(session, retained_turns);
            // Display clipping must not replace the unwindowed lifecycle tail.
            store.latest_turn_id = latest_turn_id;
        }
        self.activate_thread_channel(thread_id).await;
        // Finish after shutdown inserts and any fresh replay; the reset barrier keeps input blocked.
        self.pending_thread_switch_resets += 1;
        self.app_event_tx.send(AppEvent::FinishPromptRevert {
            thread_id,
            session_prefix,
        });
        Ok(())
    }

    pub(super) fn finish_prompt_revert(
        &mut self,
        tui: &tui::Tui,
        app_server: &AppServerSession,
        thread_id: ThreadId,
        session_prefix: Vec<Arc<dyn HistoryCell>>,
    ) {
        self.pending_thread_switch_resets -= 1;
        if self.chat_widget.thread_id() == Some(thread_id) {
            self.transcript_cells.splice(..0, session_prefix);
            self.transcript_view = Default::default();
            self.scrollback_has_older_history = app_server.has_older_history(thread_id);
            self.deferred_history_lines.clear();
            self.last_rendered_history_tail = None;
            self.last_thread_usage_status_cell = None;
            self.pending_thread_usage_history_refresh = false;
            self.backtrack_render_pending = !tui.is_owned_screen();
            self.chat_widget
                .set_queue_autosend_suppressed(/*suppressed*/ false);
            self.chat_widget.emit_prompt_edit_thread_event();
            tui.frame_requester().schedule_frame();
        }
    }
}
