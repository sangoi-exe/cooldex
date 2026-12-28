//! Request-scoped settings and capabilities, with live grants bound to the originating turn.

use std::sync::Arc;
use std::sync::OnceLock;

use crate::agents_md::LoadedAgentsMd;
use crate::config::TokenBudgetConfig;
use crate::environment_selection::TurnEnvironmentSnapshot;
use crate::realtime_conversation::RealtimeConversationSnapshot;
use crate::session::step_settings::ResolvedStepSettings;
use crate::session::turn_context::TurnContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::router::ToolRouter;
use codex_extension_api::ExtensionData;
use codex_file_system::EnvironmentAccess;
use codex_mcp::McpBinding;
use codex_otel::SessionTelemetry;
use codex_plugin::ExecutorPluginHookSource;
use codex_protocol::ResponseItemId;
use codex_protocol::items::ModelInvocationContext;
use codex_protocol::protocol::TurnContextItem;
use tokio_util::sync::CancellationToken;

// Merge-safety anchor: freeze the model and executors before attachment captions can request tools.
#[derive(Clone)]
pub(crate) struct StepSelection {
    pub(super) settings: Arc<ResolvedStepSettings>,
    pub(super) environments: TurnEnvironmentSnapshot,
    pub(super) inherited_environments: TurnEnvironmentSnapshot,
}

// Merge-safety anchor: all outstanding input stays on the live side of a rollover.
// Only a checked attachment pins the selection, and only actual dispatch retires the batch.
pub(super) struct UndispatchedInput {
    pub(super) selection: Option<StepSelection>,
    pub(super) first_input_id: ResponseItemId,
    pub(super) dispatched: Arc<OnceLock<()>>,
}

impl TurnContext {
    pub(super) fn undispatched_input(&self) -> Option<Arc<UndispatchedInput>> {
        self.extension_data
            .get::<UndispatchedInput>()
            .filter(|input| input.dispatched.get().is_none())
    }

    pub(super) fn attachment_selection(&self) -> Option<StepSelection> {
        self.undispatched_input()
            .and_then(|input| input.selection.clone())
    }

    pub(super) fn note_recorded_input(&self, id: ResponseItemId, selection: Option<StepSelection>) {
        let pending = self.undispatched_input();
        if pending.is_some() && selection.is_none() {
            return;
        }
        self.extension_data.insert(UndispatchedInput {
            selection,
            first_input_id: pending.map_or(id, |input| input.first_input_id.clone()),
            dispatched: Arc::default(),
        });
    }

    pub(crate) fn undispatched_input_id(&self) -> Option<ResponseItemId> {
        self.undispatched_input()
            .map(|input| input.first_input_id.clone())
    }
}

/// Request-scoped state that may change between model sampling requests.
#[derive(Clone)]
pub(crate) struct StepContext {
    pub(crate) turn: Arc<TurnContext>,
    /// Remains bound to the originating turn even when a Code Mode cell survives it.
    pub(crate) turn_cancellation: CancellationToken,
    /// Preempts this request and yields its code-mode observations when user input arrives.
    pub(crate) preempt: Option<CancellationToken>,
    /// Realtime call activity and instructions captured for this sampling request.
    pub(crate) realtime: RealtimeConversationSnapshot,
    /// One immutable settings version captured before request preparation.
    pub(crate) settings: Arc<ResolvedStepSettings>,
    /// Frozen turn preferences resolved against this step's captured model.
    pub(crate) token_budget: Option<TokenBudgetConfig>,
    /// Telemetry context tagged with this sampling request's model.
    pub(crate) session_telemetry: SessionTelemetry,
    pub(crate) environments: TurnEnvironmentSnapshot,
    /// Child bindings captured with this step; configured-only when opted in.
    pub(crate) inherited_environments: TurnEnvironmentSnapshot,
    /// Admitted executor hooks bound to this step's discovery, plugin policy, and MCP routing.
    pub(crate) executor_hook_sources: Vec<ExecutorPluginHookSource>,
    /// Keeps the extension inputs used to build this step's tools for its World State as well.
    pub(crate) extension_data: Arc<ExtensionData>,
    /// The exact MCP connections, configuration, and catalog captured for this step.
    pub(crate) mcp: Arc<McpBinding>,
    /// The finalized tool plan advertised and executed for this exact sampling request.
    pub(crate) tool_router: Arc<ToolRouter>,
    /// The canonical AGENTS.md value observed with this environment snapshot.
    pub(crate) loaded_agents_md: Option<Arc<LoadedAgentsMd>>,
}

impl StepContext {
    /// Whether new context windows should record tool declarations in history.
    pub(crate) fn incremental_tools_enabled(&self) -> bool {
        self.settings.model_info.use_responses_lite
            && self
                .turn
                .config
                .features
                .enabled(codex_features::Feature::IncrementalTools)
    }

    /// Pairs the step's environments with access using current session and originating-turn grants.
    pub(crate) fn environments(&self) -> Vec<(&TurnEnvironment, impl EnvironmentAccess + '_)> {
        self.environments
            .turn_environments()
            .map(|environment| (environment, self.fs_accessor(environment)))
            .collect()
    }

    pub(crate) fn fs_accessor<'a>(
        &self,
        environment: &'a TurnEnvironment,
    ) -> impl EnvironmentAccess + 'a + use<'a> {
        let grants = self
            .turn
            .granted_permissions(&environment.selection.environment_id);
        environment.fs_accessor(grants)
    }

    /// Persist the context captured for this request, even after a live update.
    pub(crate) fn to_turn_context_item(&self) -> TurnContextItem {
        let mut item = self.turn.to_turn_context_item();
        item.realtime_active = Some(self.realtime.active);
        item
    }

    pub(crate) fn model_context(&self) -> ModelInvocationContext {
        ModelInvocationContext {
            model_slug: self.settings.model_info.slug.clone(),
            reasoning_effort: self
                .settings
                .effective_reasoning_effort()
                .map(|effort| effort.to_string()),
        }
    }
}
