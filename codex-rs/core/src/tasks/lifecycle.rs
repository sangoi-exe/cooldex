use std::sync::Arc;

use codex_analytics::TurnAnalyticsMetadata;
use codex_extension_api::ExtensionData;
use codex_extension_api::ThreadIdleCause;
use codex_extension_api::TurnStartInput;
use codex_extension_api::TurnStartPhase;
use codex_otel::SessionTelemetry;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::protocol::TurnAbortReason;

use crate::session::session::Session;
use crate::session::step_settings::ResolvedStepSettings;
use crate::session::turn_context::TurnContext;

impl Session {
    fn turn_start_input<'a>(
        &'a self,
        turn_store: &'a ExtensionData,
        collaboration_mode: &'a CollaborationMode,
        token_usage_at_turn_start: Option<&'a TokenUsage>,
    ) -> TurnStartInput<'a> {
        TurnStartInput {
            turn_id: turn_store.level_id(),
            collaboration_mode,
            token_usage_at_turn_start,
            session_store: &self.services.session_extension_data,
            thread_store: &self.services.thread_extension_data,
            turn_store,
        }
    }

    pub(super) async fn emit_turn_start_lifecycle(
        self: &Arc<Self>,
        turn_context: &TurnContext,
        token_usage_at_turn_start: Option<&TokenUsage>,
        phase: TurnStartPhase,
    ) {
        self.emit_turn_start_contributors(
            &turn_context.extension_data,
            &turn_context.initial_settings,
            turn_context.turn_metadata_state.clone(),
            turn_context.session_telemetry.clone(),
            token_usage_at_turn_start,
            phase,
        )
        .await;
    }

    // Merge-safety anchor: submitted input can run registration contributors before it is allowed to publish thread settings.
    #[tracing::instrument(level = "trace", skip_all, fields(turn_id = %turn_store.level_id(), phase = ?phase))]
    pub(crate) async fn emit_turn_start_contributors(
        self: &Arc<Self>,
        turn_store: &ExtensionData,
        settings: &ResolvedStepSettings,
        metadata: Arc<dyn TurnAnalyticsMetadata>,
        telemetry: SessionTelemetry,
        token_usage_at_turn_start: Option<&TokenUsage>,
        phase: TurnStartPhase,
    ) {
        turn_store.insert(metadata);
        turn_store.insert(telemetry);
        turn_store.insert_arc(Arc::clone(&settings.model_info.model));
        let collaboration_mode = settings.effective_collaboration_mode();
        for contributor in self.services.extensions.turn_lifecycle_contributors() {
            if contributor.turn_start_phase(&self.services.thread_extension_data) != phase {
                continue;
            }
            if phase == TurnStartPhase::RegularTaskStart
                && contributor.requires_mcp_runtime(&self.services.thread_extension_data)
            {
                self.refresh_mcp_if_dirty().await;
            }
            let input =
                self.turn_start_input(turn_store, &collaboration_mode, token_usage_at_turn_start);
            contributor.on_turn_start(input).await;
        }
    }

    pub(super) async fn emit_turn_admitted(&self, context: &TurnContext, baseline: &TokenUsage) {
        // Merge-safety anchor: revalidation can change the model or effort after preparation. Bind the accepted view without replaying any start callback.
        let turn_store = &context.extension_data;
        let metadata: Arc<dyn TurnAnalyticsMetadata> = context.turn_metadata_state.clone();
        turn_store.insert(metadata);
        turn_store.insert(context.session_telemetry.clone());
        turn_store.insert_arc(Arc::clone(&context.initial_settings.model_info.model));
        let mode = context.initial_settings.effective_collaboration_mode();
        for contributor in self.services.extensions.turn_lifecycle_contributors() {
            let input = self.turn_start_input(turn_store, &mode, Some(baseline));
            contributor.on_turn_admitted(input).await;
        }
    }

    pub(super) async fn emit_turn_stop_lifecycle(&self, turn_store: &ExtensionData) {
        for contributor in self.services.extensions.turn_lifecycle_contributors() {
            contributor
                .on_turn_stop(codex_extension_api::TurnStopInput {
                    session_store: &self.services.session_extension_data,
                    thread_store: &self.services.thread_extension_data,
                    turn_store,
                })
                .await;
        }
    }

    pub(crate) async fn emit_thread_idle_lifecycle_if_idle(&self, cause: ThreadIdleCause) {
        let cause = {
            let active_turn = self.active_turn.lock().await;
            if active_turn.is_some() {
                return;
            }
            if self.is_interrupted() {
                ThreadIdleCause::Interrupted
            } else {
                cause
            }
        };
        if self.input_queue.has_trigger_turn_mailbox_items().await {
            return;
        }

        for contributor in self.services.extensions.thread_lifecycle_contributors() {
            contributor
                .on_thread_idle(codex_extension_api::ThreadIdleInput {
                    cause,
                    session_store: &self.services.session_extension_data,
                    thread_store: &self.services.thread_extension_data,
                })
                .await;
        }
    }

    pub(super) async fn emit_turn_abort_lifecycle(
        &self,
        reason: TurnAbortReason,
        turn_store: &ExtensionData,
    ) {
        for contributor in self.services.extensions.turn_lifecycle_contributors() {
            contributor
                .on_turn_abort(codex_extension_api::TurnAbortInput {
                    reason: reason.clone(),
                    session_store: &self.services.session_extension_data,
                    thread_store: &self.services.thread_extension_data,
                    turn_store,
                })
                .await;
        }
    }

    pub(crate) async fn emit_turn_error_lifecycle(
        &self,
        turn_context: &TurnContext,
        error: CodexErrorInfo,
        error_details: &CodexErrorDetails,
    ) {
        for contributor in self.services.extensions.turn_lifecycle_contributors() {
            contributor
                .on_turn_error(codex_extension_api::TurnErrorInput {
                    turn_id: turn_context.sub_id.as_str(),
                    error: error.clone(),
                    error_details,
                    session_store: &self.services.session_extension_data,
                    thread_store: &self.services.thread_extension_data,
                    turn_store: turn_context.extension_data.as_ref(),
                })
                .await;
        }
    }
}
