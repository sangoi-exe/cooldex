//! Resume and read-only history loading from paginated history.

use super::AppServerSession;
use super::AppServerStartedThread;
use super::HistoryHydrationScope;
use super::INITIAL_HISTORY_TURN_LIMIT;
use super::ResumeModelSettings;
use super::ThreadSettingsOwner;
use super::bootstrap_request_error;
use super::history::WindowedHistorySeed;
use super::started_thread_from_resume_response;
use super::thread_resume_params_from_config;
use super::thread_session_state_from_thread_response;
use crate::legacy_core::config::Config;
use codex_app_server_protocol::AskForApproval;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::ThreadHistoryWindow;
use codex_app_server_protocol::ThreadResumeHistoryWindow;
use codex_app_server_protocol::ThreadResumeInitialTurnsPageParams;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::ThreadTurnsListParams;
use codex_app_server_protocol::ThreadTurnsListResponse;
use codex_app_server_protocol::TurnItemsView;
use codex_protocol::ThreadId;
use codex_utils_absolute_path::AbsolutePathBuf;
use color_eyre::eyre::Result;

// Bound recovery to recent messages when item paging is unavailable.
const READ_ONLY_HISTORY_TURN_LIMIT: u32 = 100;

pub(crate) enum ResumeWindow {
    FreshInstance,
    Full(ThreadResumeHistoryWindow),
}

impl AppServerSession {
    /// Read a conflicting thread without taking its writer lease. This is a snapshot, not an
    /// attachment: the caller must not route turns through this session.
    pub(crate) async fn read_thread_for_viewing(
        &mut self,
        config: &Config,
        local_settings: &crate::local_settings::LocalSettings,
        thread_id: ThreadId,
    ) -> Result<(AppServerStartedThread, Option<&'static str>)> {
        if local_settings.tui.resume_from_last_compaction {
            color_eyre::eyre::bail!(
                "A compaction-bounded history view requires a successful thread resume; read-only viewing cannot resolve its window."
            );
        }
        let mut thread = self.thread_read(thread_id, /*include_turns*/ false).await?;
        let mut history_notice = None;
        if let Err(error) = self
            .hydrate_initial_thread_history(
                &mut thread,
                /*turn_cursor*/ None,
                /*item_cursor*/ None,
                Some(config),
                Some(local_settings),
                HistoryHydrationScope::Initial,
            )
            .await
        {
            // Summary pages retain user messages and final replies without scanning
            // every tool item when the item-paging endpoint is unavailable.
            tracing::warn!(%error, "Failed to page read-only thread history; trying summary pages");
            let request_id = self.next_request_id();
            let page: ThreadTurnsListResponse = self
                .request_handle
                .request_typed(ClientRequest::ThreadTurnsList {
                    request_id,
                    params: ThreadTurnsListParams {
                        thread_id: thread_id.to_string(),
                        cursor: None,
                        limit: Some(READ_ONLY_HISTORY_TURN_LIMIT),
                        sort_direction: Some(SortDirection::Desc),
                        items_view: Some(TurnItemsView::Summary),
                        history_window: None,
                    },
                })
                .await?;
            thread.turns = page.data.into_iter().rev().collect();
            self.history_pagination.remove(&thread_id);
            history_notice = Some(
                "Showing up to 100 recent prompts and final replies. Intermediate messages and tool activity are unavailable.",
            );
        }
        let session = thread_session_state_from_thread_response(
            &thread.id,
            crate::windows_sandbox::host_from_environments(thread.environments.as_deref()),
            thread.forked_from_id.clone(),
            thread.name.clone(),
            thread.path.clone(),
            thread.model.clone().unwrap_or_default(),
            thread.model_provider.clone(),
            config.service_tier.clone(),
            AskForApproval::from(config.permissions.approval_policy.value()),
            config.approvals_reviewer,
            config.permissions.permission_profile().clone(),
            config.permissions.active_permission_profile(),
            thread.cwd.clone(),
            config.workspace_roots.clone(),
            Vec::new(),
            thread.reasoning_effort,
            local_settings,
        )
        .await
        .map_err(color_eyre::eyre::Report::msg)?;
        self.freeze_viewed_receipt(thread_id);
        Ok((
            AppServerStartedThread {
                session,
                turns: thread.turns,
                blocks_direct_input: false,
                task_tools_available: false,
            },
            history_notice,
        ))
    }

    pub(crate) fn with_local_codex_home(mut self, codex_home: &AbsolutePathBuf) -> Self {
        self.task_tool_capabilities_dir =
            Some(codex_home.join("tui-thread-reference-capabilities"));
        self
    }

    // Merge-safety anchor: deliberate resume resolves latest; automatic reattachment reuses the prior fixed window.
    pub(crate) fn resume_window(
        local_settings: &crate::local_settings::LocalSettings,
    ) -> Option<ResumeWindow> {
        local_settings
            .tui
            .resume_from_last_compaction
            .then_some(ResumeWindow::Full(
                ThreadResumeHistoryWindow::LatestCompaction,
            ))
    }

    pub(crate) fn reattachment_window(&self, thread_id: ThreadId) -> Option<ResumeWindow> {
        self.thread_history_window(thread_id)
            .map(|window| ResumeWindow::Full(ThreadResumeHistoryWindow::Resolved { window }))
    }

    #[cfg(test)]
    pub(crate) async fn resume_thread(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
        model_settings: ResumeModelSettings,
    ) -> Result<AppServerStartedThread> {
        Box::pin(self.resume_thread_with_permission_overrides(
            local_settings,
            config,
            thread_id,
            model_settings,
            crate::resume_permissions::ResumePermissions::default(),
        ))
        .await
    }

    pub(crate) async fn resume_thread_with_permission_overrides(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
        model_settings: ResumeModelSettings,
        permission_overrides: crate::resume_permissions::ResumePermissions,
    ) -> Result<AppServerStartedThread> {
        let history_window = Self::resume_window(local_settings);
        self.resume_thread_with_window(
            local_settings,
            config,
            thread_id,
            model_settings,
            permission_overrides,
            history_window,
        )
        .await
    }

    pub(crate) async fn reattach_thread(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
        model_settings: ResumeModelSettings,
    ) -> Result<AppServerStartedThread> {
        let history_window = self.reattachment_window(thread_id);
        self.resume_thread_with_window(
            local_settings,
            config,
            thread_id,
            model_settings,
            crate::resume_permissions::ResumePermissions::default(),
            history_window,
        )
        .await
    }

    /// Re-resolve a checkpoint only after an explicit history replacement.
    pub(crate) async fn refresh_history_after_prompt_edit(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
        previous_window: Option<&ThreadHistoryWindow>,
    ) -> Result<Option<AppServerStartedThread>> {
        // Merge-safety anchor: only a checkpoint-based view re-resolves after a confirmed prompt edit.
        if !previous_window.is_some_and(|window| window.checkpoint.is_some()) {
            return Ok(None);
        }
        self.resume_thread_with_window(
            local_settings,
            config,
            thread_id,
            ResumeModelSettings::PreserveExistingThread,
            crate::resume_permissions::ResumePermissions::default(),
            Some(ResumeWindow::Full(
                ThreadResumeHistoryWindow::LatestCompaction,
            )),
        )
        .await
        .map(Some)
    }

    pub(crate) async fn resume_thread_with_window(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
        model_settings: ResumeModelSettings,
        permission_overrides: crate::resume_permissions::ResumePermissions,
        history_window: Option<ResumeWindow>,
    ) -> Result<AppServerStartedThread> {
        if self.thread_params_mode().settings_owner() == ThreadSettingsOwner::Client {
            self.thread_tool_transport().validate_config(&config)?;
        }
        let session_config = if matches!(
            model_settings,
            ResumeModelSettings::RestoreFromThread | ResumeModelSettings::PreserveExistingThread
        ) {
            config.clone()
        } else {
            self.session_config_with_effective_service_tier(&config)
        };
        let mut params = thread_resume_params_from_config(
            session_config,
            thread_id,
            self.thread_params_mode(),
            self.remote_cwd_override.as_deref(),
            model_settings,
            permission_overrides,
        );
        if self.thread_params_mode().settings_owner() == ThreadSettingsOwner::Client
            && model_settings == ResumeModelSettings::OverrideFromCurrentConfig
        {
            params.model_provider = self.explicit_model_provider(&config);
        }
        if self.thread_params_mode().settings_owner() == ThreadSettingsOwner::Client {
            self.thread_tool_transport()
                .configure_mcp(&mut params.config);
        }
        // Capture the receipt before the resume-time history boundary. Later results are delivered live.
        self.unread_revisions.remove(&thread_id);
        let _ = Box::pin(self.thread_read(thread_id, /*include_turns*/ false)).await;
        // Merge-safety anchor: request bounded history without negotiating a full-history downgrade.
        params.exclude_turns = true;
        let seed_request = history_window.map(|window| match window {
            ResumeWindow::FreshInstance => (
                ThreadResumeHistoryWindow::LatestCompaction,
                TurnItemsView::NotLoaded,
            ),
            ResumeWindow::Full(request) => (request, TurnItemsView::Full),
        });
        if let Some((requested, items_view)) = &seed_request {
            params.history_window = Some(requested.clone());
            params.initial_turns_page = Some(ThreadResumeInitialTurnsPageParams {
                limit: Some(INITIAL_HISTORY_TURN_LIMIT),
                sort_direction: Some(SortDirection::Desc),
                items_view: Some(*items_view),
            });
        }
        let request_id = self.next_request_id();
        let mut response: ThreadResumeResponse = self
            .request_handle
            .request_typed(ClientRequest::ThreadResume { request_id, params })
            .await
            .map_err(|err| {
                bootstrap_request_error("thread/resume failed during TUI bootstrap", err)
            })?;
        let seed = if let Some((requested, items_view)) = seed_request {
            let window = response.history_window.clone().ok_or_else(|| {
                color_eyre::eyre::eyre!("thread/resume omitted the requested history window")
            })?;
            if let ThreadResumeHistoryWindow::Resolved { window: expected } = requested
                && window != expected
            {
                color_eyre::eyre::bail!("thread/resume changed the fixed history window");
            }
            let initial_turns_page = response.initial_turns_page.take().ok_or_else(|| {
                color_eyre::eyre::eyre!("thread/resume omitted the requested initial history page")
            })?;
            Some(WindowedHistorySeed {
                window,
                items_view,
                initial_turns_page,
            })
        } else {
            None
        };
        self.hydrate_thread_history(
            &mut response.thread,
            response.turns_backwards_cursor.clone(),
            response.items_backwards_cursor.clone(),
            Some(&config),
            Some(local_settings),
            HistoryHydrationScope::Initial,
            seed,
        )
        .await?;
        let fork_parent_title = self
            .fork_parent_title_from_app_server(response.thread.forked_from_id.as_deref())
            .await;
        let mut started = started_thread_from_resume_response(
            response,
            local_settings,
            self.thread_params_mode(),
        )
        .await?;
        started.session.fork_parent_title = fork_parent_title;
        if self.task_tools_available(thread_id) {
            self.remember_task_tool_thread(thread_id);
            started.task_tools_available = true;
        }
        Ok(started)
    }
}

#[cfg(test)]
#[path = "rollout_history_tests.rs"]
mod tests;
