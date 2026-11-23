mod admission;
mod compact;
mod lifecycle;
mod regular;
mod review;
mod user_shell;

use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use codex_diagnostics::Gauge;
use codex_exec_server::ExecutorCapabilityDiscoveryV2Cache;
use codex_extension_api::ThreadIdleCause;
use futures::future::BoxFuture;
use tokio::select;
use tokio::sync::Mutex;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::Instrument;
use tracing::Span;
use tracing::field;
use tracing::info_span;
use tracing::trace;
use tracing::trace_span;
use tracing::warn;

use crate::agent::AgentStatus;
use crate::codex_thread::BackgroundTerminalInfo;
use crate::config::Config;
use crate::context::ContextualUserFragment;
use crate::hook_runtime::run_turn_interrupt_hooks;
use crate::session::TurnInput;
use crate::session::session::Session;
use crate::session::turn::McpStartupRequirements;
use crate::session::turn::run_hooks_and_record_inputs;
use crate::session::turn_context::NewTurnContextOptions;
use crate::session::turn_context::TurnContext;
use crate::session::turn_context::TurnContextBuildError;
use crate::state::ActiveTurn;
use crate::state::RunningTask;
use crate::state::TaskKind;
use crate::state::TurnState;
use codex_analytics::TurnProfileFact;
use codex_analytics::TurnTokenUsageFact;
use codex_context_fragments::RenderedFragment;
use codex_otel::SessionTelemetry;
use codex_otel::TURN_E2E_DURATION_METRIC;
use codex_otel::TURN_MEMORY_METRIC;
use codex_otel::TURN_NETWORK_PROXY_METRIC;
use codex_otel::TURN_TOOL_CALL_METRIC;
use codex_otel::TURN_UNIFIED_EXEC_RUNNING_PROCESSES_METRIC;
use codex_otel::auth_storage::AuthStorageOriginator;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::ErrorEvent;
use codex_protocol::protocol::Event;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::protocol::TurnAbortedEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::WarningEvent;
use codex_thread_store::PersistContext;

pub(crate) use admission::HostTurnStarted;
use codex_features::Feature;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::error::Result as CodexResult;
pub(crate) use compact::CompactTask;
pub(crate) use regular::RegularTask;
pub(crate) use review::ReviewTask;
pub(crate) use user_shell::UserShellCommandMode;
pub(crate) use user_shell::UserShellCommandTask;
pub(crate) use user_shell::execute_user_shell_command;

pub(crate) const GRACEFULL_INTERRUPTION_TIMEOUT_MS: u64 = 100;
const TASK_COMPACT_METRIC: &str = "codex.task.compact";
static ACTIVE_TURNS: Gauge = Gauge::new("core.turns.active");

pub(crate) type SessionTaskResult = CodexResult<Option<regular::RegularTaskOutput>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InterruptedTurnHistoryMarker {
    Disabled,
    ContextualUser,
    Developer,
}

impl InterruptedTurnHistoryMarker {
    pub(crate) fn from_config_and_version(
        config: &Config,
        multi_agent_version: MultiAgentVersion,
    ) -> Self {
        if !config.agent_interrupt_message_enabled {
            return Self::Disabled;
        }
        if multi_agent_version == MultiAgentVersion::V2 {
            Self::Developer
        } else {
            Self::ContextualUser
        }
    }
}

/// Shared model-visible marker used by both the real interrupt path and
/// interrupted fork snapshots.
pub(crate) fn interrupted_turn_history_marker(
    marker: InterruptedTurnHistoryMarker,
) -> Option<ResponseItem> {
    match marker {
        InterruptedTurnHistoryMarker::Disabled => None,
        InterruptedTurnHistoryMarker::ContextualUser => Some(ContextualUserFragment::into(
            crate::context::TurnAborted::new(crate::context::TurnAborted::INTERRUPTED_GUIDANCE),
        )),
        InterruptedTurnHistoryMarker::Developer => {
            let marker = crate::context::TurnAborted::new(
                crate::context::TurnAborted::INTERRUPTED_DEVELOPER_GUIDANCE,
            );
            let (_, content) = marker.render_fragment().into_parts();
            Some(RenderedFragment::new("developer", content).into())
        }
    }
}

fn emit_turn_network_proxy_metric(
    session_telemetry: &SessionTelemetry,
    network_proxy_active: bool,
    tmp_mem: (&str, &str),
) {
    let active = if network_proxy_active {
        "true"
    } else {
        "false"
    };
    session_telemetry.counter(
        TURN_NETWORK_PROXY_METRIC,
        /*inc*/ 1,
        &[("active", active), tmp_mem],
    );
}

fn emit_turn_memory_metric(
    session_telemetry: &SessionTelemetry,
    feature_enabled: bool,
    config_enabled: bool,
    has_citations: bool,
) {
    let read_allowed = feature_enabled && config_enabled;
    session_telemetry.counter(
        TURN_MEMORY_METRIC,
        /*inc*/ 1,
        &[
            ("read_allowed", bool_tag(read_allowed)),
            ("feature_enabled", bool_tag(feature_enabled)),
            ("config_use_memories", bool_tag(config_enabled)),
            ("has_citations", bool_tag(has_citations)),
        ],
    );
}

pub(crate) fn emit_compact_metric(
    session_telemetry: &SessionTelemetry,
    compact_type: &'static str,
    manual: bool,
) {
    session_telemetry.counter(
        TASK_COMPACT_METRIC,
        /*inc*/ 1,
        &[("type", compact_type), ("manual", bool_tag(manual))],
    );
}

fn bool_tag(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

/// Async task that drives a [`Session`] turn.
///
/// Implementations encapsulate a specific Codex workflow (regular chat,
/// reviews, ghost snapshots, etc.). Each task instance is owned by a
/// [`Session`] and executed on a background Tokio task. The trait is
/// intentionally small: implementers identify themselves via
/// [`SessionTask::kind`], perform their work in [`SessionTask::run`], and may
/// release resources in [`SessionTask::abort`].
pub(crate) trait SessionTask: Send + Sync + 'static {
    /// Describes the type of work the task performs so the session can
    /// surface it in telemetry and UI.
    fn kind(&self) -> TaskKind;

    /// Whether task startup may claim pending mailbox input.
    ///
    /// Tasks that do not consume that input leave it queued for the regular
    /// next-turn path, which owns mailbox delivery and its start options.
    fn consumes_mailbox_input(&self) -> bool {
        true
    }

    /// Returns the tracing name for a spawned task span.
    fn span_name(&self) -> &'static str;

    /// Executes the task until completion or cancellation.
    ///
    /// Implementations typically stream protocol events using `session` and
    /// `ctx`, returning the sampling state for a regular turn when finished. The
    /// provided `cancellation_token` is cancelled when the session requests an
    /// abort; implementers should watch for it and terminate quickly once it
    /// fires. Returning [`Some`] lets finalization continue sampling
    /// if this regular turn accepted more input. Returning
    /// [`CodexErr::TurnAborted`] completes the task through the aborted-turn
    /// lifecycle instead.
    fn run(
        self: Arc<Self>,
        session: Arc<Session>,
        ctx: Arc<TurnContext>,
        input: Vec<TurnInput>,
        cancellation_token: CancellationToken,
    ) -> impl std::future::Future<Output = SessionTaskResult> + Send;

    /// Gives the task a chance to perform cleanup after an abort.
    ///
    /// The default implementation is a no-op; override this if additional
    /// teardown or notifications are required once
    /// [`Session::abort_all_tasks`] cancels the task.
    fn abort(
        &self,
        session: Arc<Session>,
        ctx: Arc<TurnContext>,
    ) -> impl std::future::Future<Output = ()> + Send {
        async move {
            let _ = (session, ctx);
        }
    }
}

pub(crate) trait AnySessionTask: Send + Sync + 'static {
    fn kind(&self) -> TaskKind;

    fn consumes_mailbox_input(&self) -> bool;

    fn span_name(&self) -> &'static str;

    fn run(
        self: Arc<Self>,
        session: Arc<Session>,
        ctx: Arc<TurnContext>,
        input: Vec<TurnInput>,
        cancellation_token: CancellationToken,
    ) -> BoxFuture<'static, SessionTaskResult>;

    fn abort<'a>(&'a self, session: Arc<Session>, ctx: Arc<TurnContext>) -> BoxFuture<'a, ()>;
}

impl<T> AnySessionTask for T
where
    T: SessionTask,
{
    fn kind(&self) -> TaskKind {
        SessionTask::kind(self)
    }

    fn consumes_mailbox_input(&self) -> bool {
        SessionTask::consumes_mailbox_input(self)
    }

    fn span_name(&self) -> &'static str {
        SessionTask::span_name(self)
    }

    fn run(
        self: Arc<Self>,
        session: Arc<Session>,
        ctx: Arc<TurnContext>,
        input: Vec<TurnInput>,
        cancellation_token: CancellationToken,
    ) -> BoxFuture<'static, SessionTaskResult> {
        Box::pin(SessionTask::run(
            self,
            session,
            ctx,
            input,
            cancellation_token,
        ))
    }

    fn abort<'a>(&'a self, session: Arc<Session>, ctx: Arc<TurnContext>) -> BoxFuture<'a, ()> {
        Box::pin(SessionTask::abort(self, session, ctx))
    }
}

impl Session {
    pub async fn spawn_task<T: SessionTask>(
        self: &Arc<Self>,
        turn_context: Arc<TurnContext>,
        input: Vec<TurnInput>,
        task: T,
    ) {
        self.abort_all_tasks(TurnAbortReason::Replaced).await;
        self.clear_connector_selection().await;
        let _ = self.start_task(turn_context, input, task, None).await;
    }

    /// Reserves the sole ActiveTurn owner before asynchronous turn preparation. The reservation
    /// is bound to the future turn ID and must be cleared on every rejected admission path.
    pub(crate) async fn reserve_turn_start(&self, turn_id: &str) -> Option<Arc<Mutex<TurnState>>> {
        let mut active = self.active_turn.lock().await;
        if active.is_some() {
            return None;
        }
        let turn = ActiveTurn {
            reserved_turn_id: Some(turn_id.to_string()),
            ..Default::default()
        };
        let turn_state = Arc::clone(&turn.turn_state);
        *active = Some(turn);
        Some(turn_state)
    }

    /// Cancels only the matching unopened ActiveTurn reservation.
    pub(crate) async fn cancel_reserved_turn_start(&self, turn_id: &str) {
        let mut active = self.active_turn.lock().await;
        if active.as_ref().is_some_and(|turn| {
            turn.task.is_none() && turn.reserved_turn_id.as_deref() == Some(turn_id)
        }) {
            *active = None;
        }
    }

    /// `Some` admits only the captured unopened reservation without recreating it; `None` may create or reuse a matching slot.
    /// A false result means no matching unopened reservation remains at the admission check.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "record the started turn atomically with task registration"
    )]
    pub(crate) async fn start_task<T: SessionTask>(
        self: &Arc<Self>,
        turn_context: Arc<TurnContext>,
        input: Vec<TurnInput>,
        task: T,
        expected_reservation: Option<Arc<Mutex<TurnState>>>,
    ) -> bool {
        let turn_state = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(turn)
                    if turn.task.is_none()
                        && turn.reserved_turn_id.as_deref()
                            == Some(turn_context.sub_id.as_str())
                        && expected_reservation
                            .as_ref()
                            .is_none_or(|expected| Arc::ptr_eq(&turn.turn_state, expected)) =>
                {
                    Arc::clone(&turn.turn_state)
                }
                Some(_) => return false,
                None if expected_reservation.is_none() => {
                    let turn = ActiveTurn {
                        reserved_turn_id: Some(turn_context.sub_id.clone()),
                        ..Default::default()
                    };
                    let turn_state = Arc::clone(&turn.turn_state);
                    *active = Some(turn);
                    turn_state
                }
                None => return false,
            }
        };
        // Replace the cache; in-flight acquisitions retain their previous Arc.
        self.services
            .thread_extension_data
            .insert(ExecutorCapabilityDiscoveryV2Cache::default());
        if turn_context
            .config
            .features
            .enabled(Feature::ExecutorCapabilityDiscoveryV2)
        {
            // MCP contributors must project the new inventory even if their other inputs match.
            self.request_mcp_runtime_reprojection();
        }
        self.activate_plugin_selection(&turn_context).await;
        // Inherited or recovered roots are applied before task start. Otherwise this
        // task owns its turn, including background work. Later mail cannot change it.
        turn_context
            .turn_metadata_state
            .set_root_turn_id(turn_context.sub_id.clone());
        let task: Arc<dyn AnySessionTask> = Arc::new(task);
        let task_kind = task.kind();
        let span_name = task.span_name();
        let started_at = Instant::now();
        let turn_started_at_unix_ms = turn_context
            .turn_timing_state
            .mark_turn_started(started_at)
            .await;
        turn_context
            .turn_metadata_state
            .set_turn_started_at_unix_ms(turn_started_at_unix_ms);
        let token_usage_at_turn_start = self.total_token_usage().await.unwrap_or_default();

        let cancellation_token = CancellationToken::new();
        let done = Arc::new(Notify::new());

        self.emit_turn_start_lifecycle(
            turn_context.as_ref(),
            Some(&token_usage_at_turn_start),
            codex_extension_api::TurnStartPhase::BeforeTaskRegistration,
        )
        .await;

        let mut active = self.active_turn.lock().await;
        // Merge-safety anchor: task registration requires the same unopened reservation after asynchronous lifecycle work; upstream agent admission must not recreate a retired slot.
        let Some(turn) = active.as_mut().filter(|turn| {
            turn.task.is_none()
                && turn.reserved_turn_id.as_deref() == Some(turn_context.sub_id.as_str())
                && Arc::ptr_eq(&turn.turn_state, &turn_state)
        }) else {
            return false;
        };
        // Merge-safety anchor: mailbox transfer and task installation share the reservation lock; tasks that ignore mailbox input leave it queued for the next regular turn.
        if task.consumes_mailbox_input() {
            let pending_items = self.input_queue.drain_mailbox_input_items().await.0;
            self.input_queue
                .extend_pending_input_for_turn_state(turn_state.as_ref(), pending_items)
                .await;
        }
        turn_state.lock().await.token_usage_at_turn_start = token_usage_at_turn_start;
        // Record lineage only when the task starts: settings changes can invalidate a reservation.
        self.record_started_turn(
            &turn_context.sub_id,
            (task_kind == TaskKind::Regular).then(|| turn_context.attribution()),
        )
        .await;
        let host_admission = self.host_turn_admission();
        let (agent_execution_guard, task_input, pending_admission_input) = match &host_admission {
            Some(_) => (None, Vec::new(), Some(input)),
            None => (
                self.services.agent_control.admit_turn(
                    turn_context.multi_agent_version,
                    &turn_context.session_source,
                ),
                input,
                None,
            ),
        };
        let done_clone = Arc::clone(&done);
        let session = Arc::clone(self);
        let ctx = Arc::clone(&turn_context);
        let task_for_run = Arc::clone(&task);
        let task_cancellation_token = cancellation_token.child_token();
        // Task-owned turn spans keep a core-owned span open for the
        // full task lifecycle after the submission dispatch span ends.
        let reasoning_effort = turn_context.effective_reasoning_effort_for_tracing();
        let task_span = info_span!(
            "turn",
            otel.name = span_name,
            thread.id = %self.thread_id,
            turn.id = %turn_context.sub_id,
            model = %turn_context.model_info().slug,
            codex.turn.reasoning_effort = %reasoning_effort,
            codex.turn.token_usage.input_tokens = field::Empty,
            codex.turn.token_usage.cached_input_tokens = field::Empty,
            codex.turn.token_usage.cache_write_input_tokens = field::Empty,
            codex.turn.token_usage.non_cached_input_tokens = field::Empty,
            codex.turn.token_usage.output_tokens = field::Empty,
            codex.turn.token_usage.reasoning_output_tokens = field::Empty,
            codex.turn.token_usage.total_tokens = field::Empty,
        );
        let storage_originator = AuthStorageOriginator::from_client_name(&turn_context.originator);
        let task_future = async move {
            let ctx_for_finish = Arc::clone(&ctx);
            let mut task_result = async {
                let input = match host_admission {
                    Some(provider) => admission::admit(
                        &session,
                        &ctx,
                        task_kind,
                        provider.as_ref(),
                        &task_cancellation_token,
                    ).await?,
                    None => task_input,
                };
                task_for_run
                    .run(
                        Arc::clone(&session),
                        ctx,
                        input,
                        task_cancellation_token.child_token(),
                    )
                    .instrument(trace_span!("session_task.run"))
                    .await
            }.await;
            loop {
                // Private reviewers save their transcript together with the terminal event.
                // Errors and cancellation retain their existing save path.
                if (!session.is_private_guardian_reviewer().await
                    || task_cancellation_token.is_cancelled()
                    || task_result.is_err())
                    && let Err(err) = session.flush_rollout().await
                {
                    warn!("failed to flush rollout before completing turn: {err}");
                    session.send_event(
                        ctx_for_finish.as_ref(),
                        EventMsg::Warning(WarningEvent {
                            message: format!(
                                "Failed to save the conversation transcript; Codex will continue retrying. Error: {err}"
                            ),
                        }),
                    )
                    .await;
                }
                // Merge-safety anchor: direct cancellation still retires an installed task; abort paths that took the slot own their cleanup.
                let Some(requirements) = session
                    .on_task_finished(Arc::clone(&ctx_for_finish), task_result)
                    .await
                else {
                    break;
                };
                task_result = RegularTask::run_turns(
                    Arc::clone(&session),
                    Arc::clone(&ctx_for_finish),
                    Vec::new(),
                    requirements,
                    /*prewarmed_client_session*/ None,
                    task_cancellation_token.child_token(),
                )
                .await;
            }
            done_clone.notify_waiters();
        }
        .instrument(task_span);
        let handle = tokio::spawn(storage_originator.scope(task_future));
        let timer = turn_context
            .session_telemetry
            .start_timer(TURN_E2E_DURATION_METRIC, &[])
            .ok();
        let running_task = RunningTask {
            done,
            handle: AbortOnDropHandle::new(handle),
            kind: task_kind,
            task,
            cancellation_token,
            turn_context: Arc::clone(&turn_context),
            _agent_execution_guard: agent_execution_guard,
            pending_admission_input,
            _diagnostics_guard: ACTIVE_TURNS.track(),
            _timer: timer,
        };
        turn.reserved_turn_id = None;
        turn.task = Some(running_task);
        true
    }

    /// Returns whether an extension has marked this thread as durably asleep.
    pub(crate) fn has_outstanding_durable_sleep(&self) -> bool {
        self.services
            .thread_extension_data
            .get::<codex_extension_items::sleep::SleepItem>()
            .is_some()
    }

    /// Starts a regular turn when the session is idle and pending work is waiting.
    ///
    /// Mail can request a new task with `trigger_turn`, wake durable sleep, or wake a root with
    /// `wake_on_agent_messages` enabled.
    ///
    /// This helper generates a fresh sub-id for the synthetic turn before delegating to the
    /// explicit-sub-id variant.
    pub(crate) fn maybe_start_turn_for_pending_work(self: &Arc<Self>) -> BoxFuture<'static, ()> {
        let session = Arc::clone(self);
        Box::pin(async move {
            session
                .maybe_start_turn_for_pending_work_with_sub_id(uuid::Uuid::new_v4().to_string())
                .await;
        })
    }

    /// Starts a regular turn with the provided sub-id when pending work should wake an idle
    /// session.
    ///
    /// Starts an idle turn for explicit follow-ups, durable sleep, or enabled message wakes.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "claim rejected input atomically with the unopened reservation"
    )]
    pub(crate) async fn maybe_start_turn_for_pending_work_with_sub_id(
        self: &Arc<Self>,
        sub_id: String,
    ) {
        if !self.input_queue.has_pending_mailbox_items().await {
            return;
        }

        let Some((turn_state, previous_options)) = self.reserve_pending_work_turn(&sub_id).await
        else {
            return;
        };

        self.services
            .models_manager
            .refresh_after_auth_change(self.get_config().await.http_client_factory())
            .await;
        let Some(session_configuration) = self.pending_work_turn_configuration(&turn_state).await
        else {
            return;
        };
        let start_options = match self.input_queue.mailbox_start_options().await {
            Some(start_options) => start_options,
            None => {
                // Queue-only wakes retain the previous turn context without selecting a new task.
                let mut start_options = previous_options;
                start_options.cyber_access_program = self
                    .reference_context_item()
                    .await
                    .and_then(|context| context.cyber_access_program);
                start_options
            }
        };
        let turn_context = match self
            .new_turn_with_configuration(
                sub_id.clone(),
                session_configuration,
                NewTurnContextOptions {
                    final_output_json_schema: start_options.final_output_json_schema,
                    cyber_access_program: start_options.cyber_access_program,
                },
            )
            .await
        {
            Ok(turn_context) => turn_context,
            // Merge-safety anchor: unavailable review leaves original pending mail unclaimed while releasing only this unopened reservation.
            Err(TurnContextBuildError::LiveApprovalReview(error)) => {
                let released = {
                    let mut active = self.active_turn.lock().await;
                    if active.as_ref().is_some_and(|turn| {
                        turn.task.is_none()
                            && turn.reserved_turn_id.as_deref() == Some(sub_id.as_str())
                            && Arc::ptr_eq(&turn.turn_state, &turn_state)
                    }) {
                        *active = None;
                        true
                    } else {
                        false
                    }
                };
                if released {
                    self.send_event_raw(Event {
                        id: sub_id,
                        rollout_origin: None,
                        msg: EventMsg::Error(error.to_error_event(None)),
                    })
                    .await;
                }
                return;
            }
            Err(TurnContextBuildError::RecipientPolicy {
                turn_context,
                error,
            }) => {
                let input = {
                    let active = self.active_turn.lock().await;
                    if let Some(turn) = active.as_ref().filter(|turn| {
                        turn.task.is_none()
                            && turn.reserved_turn_id.as_deref() == Some(sub_id.as_str())
                            && Arc::ptr_eq(&turn.turn_state, &turn_state)
                    }) {
                        let mut input = self
                            .input_queue
                            .take_pending_input_for_turn_state(turn.turn_state.as_ref())
                            .await;
                        input.extend(self.input_queue.drain_mailbox_input_items().await.0);
                        Some(input)
                    } else {
                        None
                    }
                };
                let Some(input) = input else {
                    turn_context
                        .turn_metadata_state
                        .cancel_git_enrichment_task();
                    return;
                };
                // Merge-safety anchor: rejected recipient policy records the claimed original mail through native input hooks without starting a task.
                let _ = run_hooks_and_record_inputs(
                    self,
                    &turn_context,
                    &turn_context.capture_current_model_info(),
                    &input,
                    PersistContext::Standard,
                )
                .await;
                let error_event = error.to_error_event(None);
                self.send_event(&turn_context, EventMsg::Error(error_event.clone()))
                    .await;
                turn_context
                    .turn_metadata_state
                    .cancel_git_enrichment_task();
                {
                    let mut active = self.active_turn.lock().await;
                    if active.as_ref().is_some_and(|turn| {
                        turn.task.is_none()
                            && turn.reserved_turn_id.as_deref() == Some(sub_id.as_str())
                            && Arc::ptr_eq(&turn.turn_state, &turn_state)
                    }) {
                        *active = None;
                    }
                }
                // Merge-safety anchor: a rejected V2 child never starts a task, so emit its one terminal outcome here through the normal Session owner after mail recording and reservation cleanup.
                if turn_context.multi_agent_version == MultiAgentVersion::V2
                    && matches!(
                        &turn_context.session_source,
                        SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                            agent_path: Some(_),
                            ..
                        })
                    )
                {
                    self.notify_parent_of_terminal_status(
                        &turn_context,
                        AgentStatus::Errored(error_event.message),
                        error_event.codex_error_info,
                    )
                    .await;
                }
                return;
            }
        };
        if let Some(trigger) = start_options.turn_trigger {
            turn_context.turn_metadata_state.set_turn_trigger(trigger);
        }
        if let Some(id) = start_options.parent_turn_id {
            if let Some(initiating_agent_path) = start_options.initiating_agent_path {
                turn_context
                    .turn_metadata_state
                    .set_initiating_agent_path(initiating_agent_path);
            }
            turn_context.turn_metadata_state.set_parent_turn_id(id);
        }
        if let Some(id) = start_options.root_turn_id {
            turn_context.turn_metadata_state.set_root_turn_id(id);
        }
        self.maybe_emit_model_warnings_for_turn(turn_context.as_ref())
            .await;
        let _ = self
            .start_task(
                turn_context,
                Vec::new(),
                RegularTask::new(),
                Some(turn_state),
            )
            .await;
    }

    pub async fn abort_all_tasks(self: &Arc<Self>, reason: TurnAbortReason) {
        if let Some(active_turn) = self.take_active_turn(&reason).await {
            self.finish_turn_abort(active_turn, reason, /*error*/ None)
                .await;
        }
    }

    pub(crate) async fn abort_turn_if_active(
        self: &Arc<Self>,
        turn_id: &str,
        reason: TurnAbortReason,
        error: Option<ErrorEvent>,
    ) -> bool {
        let active_turn = {
            let _settings_guard = self.acquire_thread_settings_persistence().await;
            let mut active = self.active_turn.lock().await;
            if active.as_ref().is_some_and(|active_turn| {
                active_turn.finishing.is_none()
                    && active_turn
                        .task
                        .as_ref()
                        .is_some_and(|task| task.turn_context.sub_id == turn_id)
            }) {
                if matches!(
                    reason,
                    TurnAbortReason::Interrupted | TurnAbortReason::BudgetLimited
                ) {
                    self.mark_interrupted();
                }
                let active_turn = active.take();
                if let Some(task) = active_turn.as_ref().and_then(|turn| turn.task.as_ref()) {
                    task.cancellation_token.cancel();
                }
                active_turn
            } else {
                None
            }
        };
        let Some(active_turn) = active_turn else {
            return false;
        };

        self.finish_turn_abort(active_turn, reason, error).await;
        true
    }

    pub(crate) async fn finish_turn_abort(
        self: &Arc<Self>,
        mut active_turn: ActiveTurn,
        reason: TurnAbortReason,
        error: Option<ErrorEvent>,
    ) {
        let input_persisted = active_turn.input_persisted.take();
        let task = active_turn.task.take();
        let aborted_turn = task.is_some();
        let turn_context = task.as_ref().map(|task| Arc::clone(&task.turn_context));
        if let Some(sender) = input_persisted {
            let _ = sender.send(Err(
                crate::codex_thread::TryStartTurnIfIdleRejectionReason::TaskEndedBeforePersistence,
            ));
        }
        // Merge-safety anchor: the canonical abort handler owns the sole abort lifecycle emission, including already-cancelled tasks; fatal recovery completion uses stop instead.
        if let Some(task) = task {
            self.handle_task_abort(task, reason.clone(), &active_turn.turn_state, error)
                .await;
        }
        if let Some(turn_context) = turn_context.as_deref() {
            self.pending_user_message_admissions
                .complete_task_end(&turn_context.sub_id);
        }
        if aborted_turn {
            // Let interrupted tasks observe cancellation before dropping pending approvals, or an
            // in-flight approval wait can surface as a model-visible rejection before TurnAborted.
            self.input_queue
                .clear_pending_for_turn_state(&active_turn.turn_state)
                .await;
        }

        if reason == TurnAbortReason::Interrupted && aborted_turn {
            self.maybe_start_turn_for_pending_work().await;
        }
    }

    /// Closes admission, or returns the regular turn's sampling state if a steer won the race.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "the final input check and finishing transition must be atomic with steer admission"
    )]
    pub(crate) async fn on_task_finished(
        self: &Arc<Self>,
        turn_context: Arc<TurnContext>,
        task_result: SessionTaskResult,
    ) -> Option<McpStartupRequirements> {
        let (regular_output, abort_reason, task_error) = match task_result {
            Ok(output) => (output, None, None),
            Err(err) if matches!(err.details(), CodexErrorDetails::TurnAborted) => {
                (None, Some(TurnAbortReason::Interrupted), None)
            }
            Err(err) => {
                warn!(%err, "session task returned an unexpected error");
                (None, None, Some(err))
            }
        };
        let can_continue =
            regular_output.is_some() && turn_context.terminal_error.lock().await.is_none();
        let finishing = CancellationToken::new();
        let finish_recording = finishing.clone().drop_guard();
        let (turn_state, input_persisted, unadmitted_task, pending_admission_input) = {
            let mut active = self.active_turn.lock().await;
            let active_turn = active.as_mut()?;
            let task = active_turn.task.as_ref()?;
            if !Arc::ptr_eq(&task.turn_context, &turn_context) || active_turn.finishing.is_some() {
                return None;
            }
            if can_continue && !task.cancellation_token.is_cancelled() {
                let state = active_turn.turn_state.lock().await;
                if state.accepts_mailbox_delivery_for_current_turn()
                    && !state.pending_input.is_empty()
                {
                    return regular_output.map(|output| output.mcp_startup_requirements);
                }
            }
            let task = active_turn.task.as_mut()?;
            let pending_admission_input = task.pending_admission_input.take();
            let unadmitted_task = pending_admission_input
                .as_ref()
                .map(|_| Arc::clone(&task.task));
            // Merge-safety anchor: terminal work retains the active slot through terminal
            // event delivery, except the established private-guardian handoff below;
            // cancellation stays reserved for genuine abort paths.
            active_turn.finishing = Some(finishing);
            (
                Arc::clone(&active_turn.turn_state),
                active_turn.input_persisted.take(),
                unadmitted_task,
                pending_admission_input,
            )
        };
        turn_context
            .turn_metadata_state
            .cancel_git_enrichment_task();
        let last_agent_message = regular_output.and_then(|output| output.last_agent_message);
        let (
            turn_had_memory_citation,
            turn_tool_calls,
            token_usage_at_turn_start,
            token_usage_by_model,
        ) = {
            let mut ts = turn_state.lock().await;
            (
                ts.has_memory_citation,
                ts.tool_calls,
                ts.token_usage_at_turn_start.clone(),
                std::mem::take(&mut ts.token_usage_by_model),
            )
        };
        let record_result = if let Some(input) = pending_admission_input {
            self.record_unadmitted_input(
                &turn_context,
                turn_state.as_ref(),
                Some(input),
                abort_reason.as_ref(),
            )
            .await
        } else {
            let pending_input = self
                .input_queue
                .take_pending_input_for_turn_state(turn_state.as_ref())
                .await;
            run_hooks_and_record_inputs(
                self,
                &turn_context,
                &turn_context.capture_current_model_info(),
                &pending_input,
                PersistContext::Standard,
            )
            .await
            .map(|_| ())
        };
        if let Some(task) = unadmitted_task {
            // The task never ran. Unwind setup such as entering review mode.
            task.abort(Arc::clone(self), Arc::clone(&turn_context))
                .await;
        }
        // Recording completion does not retire the retained task or reopen admission.
        drop(finish_recording);
        if let Some(sender) = input_persisted {
            let _ = sender.send(Err(
                crate::codex_thread::TryStartTurnIfIdleRejectionReason::TaskEndedBeforePersistence,
            ));
        }
        self.pending_user_message_admissions
            .complete_task_end(&turn_context.sub_id);
        // A retry on the first error must start a new turn with the denied turn's input in history.
        for err in task_error.into_iter().chain(record_result.err()) {
            self.emit_turn_error_lifecycle(
                turn_context.as_ref(),
                err.to_codex_protocol_error(),
                err.details(),
            )
            .await;
            self.track_turn_codex_error(turn_context.as_ref(), &err);
            self.send_event(
                turn_context.as_ref(),
                EventMsg::Error(err.to_error_event(/*message_prefix*/ None)),
            )
            .await;
        }
        let turn_telemetry = &turn_context.session_telemetry;
        // Emit token usage metrics.
        {
            // TODO(jif): drop this
            let tmp_mem = (
                "tmp_mem_enabled",
                if self.enabled(Feature::MemoryTool) {
                    "true"
                } else {
                    "false"
                },
            );
            let network_proxy = self.services.network_proxy.load_full();
            let network_proxy_active = match network_proxy.as_ref() {
                Some(started_network_proxy) => {
                    match started_network_proxy.proxy().current_cfg().await {
                        Ok(config) => config.enabled,
                        Err(err) => {
                            warn!(
                                "failed to read managed network proxy state for turn metrics: {err:#}"
                            );
                            false
                        }
                    }
                }
                None => false,
            };
            emit_turn_network_proxy_metric(turn_telemetry, network_proxy_active, tmp_mem);
            turn_telemetry.histogram(
                TURN_TOOL_CALL_METRIC,
                i64::try_from(turn_tool_calls).unwrap_or(i64::MAX),
                &[tmp_mem],
            );
            let total_token_usage = self.total_token_usage().await.unwrap_or_default();
            let turn_token_usage = TokenUsage {
                input_tokens: (total_token_usage.input_tokens
                    - token_usage_at_turn_start.input_tokens)
                    .max(0),
                cached_input_tokens: (total_token_usage.cached_input_tokens
                    - token_usage_at_turn_start.cached_input_tokens)
                    .max(0),
                cache_write_input_tokens: (total_token_usage.cache_write_input_tokens
                    - token_usage_at_turn_start.cache_write_input_tokens)
                    .max(0),
                output_tokens: (total_token_usage.output_tokens
                    - token_usage_at_turn_start.output_tokens)
                    .max(0),
                reasoning_output_tokens: (total_token_usage.reasoning_output_tokens
                    - token_usage_at_turn_start.reasoning_output_tokens)
                    .max(0),
                total_tokens: (total_token_usage.total_tokens
                    - token_usage_at_turn_start.total_tokens)
                    .max(0),
                codex_rollout_budget_units: None,
            };
            let current_span = Span::current();
            current_span.record(
                "codex.turn.token_usage.input_tokens",
                turn_token_usage.input_tokens,
            );
            current_span.record(
                "codex.turn.token_usage.cached_input_tokens",
                turn_token_usage.cached_input(),
            );
            current_span.record(
                "codex.turn.token_usage.cache_write_input_tokens",
                turn_token_usage.cache_write_input_tokens,
            );
            current_span.record(
                "codex.turn.token_usage.non_cached_input_tokens",
                turn_token_usage.non_cached_input(),
            );
            current_span.record(
                "codex.turn.token_usage.output_tokens",
                turn_token_usage.output_tokens,
            );
            current_span.record(
                "codex.turn.token_usage.reasoning_output_tokens",
                turn_token_usage.reasoning_output_tokens,
            );
            current_span.record(
                "codex.turn.token_usage.total_tokens",
                turn_token_usage.total_tokens,
            );
            self.services
                .analytics_events_client
                .track_turn_token_usage(TurnTokenUsageFact {
                    turn_id: turn_context.sub_id.clone(),
                    thread_id: self.thread_id.to_string(),
                    token_usage: turn_token_usage,
                });
            token_usage_by_model.emit(turn_telemetry, tmp_mem);
        }
        emit_turn_memory_metric(
            turn_telemetry,
            turn_context.config.features.enabled(Feature::MemoryTool),
            turn_context.config.memories.use_memories,
            turn_had_memory_citation,
        );
        turn_telemetry.counter(
            TURN_UNIFIED_EXEC_RUNNING_PROCESSES_METRIC,
            i64::try_from(self.list_background_terminals().await.len()).unwrap_or(i64::MAX),
            &[],
        );
        let started_at = turn_context.turn_timing_state.started_at_unix_secs().await;
        let (completed_at, duration_ms, profile) = turn_context
            .turn_timing_state
            .complete_profile_and_duration_ms()
            .await;
        crate::turn_timing::record_terminal_turn_profile(self.thread_id, &turn_context, &profile);
        self.services
            .analytics_events_client
            .track_turn_profile(TurnProfileFact {
                turn_id: turn_context.sub_id.clone(),
                profile,
            });
        let idle_cause = if matches!(
            abort_reason.as_ref(),
            Some(TurnAbortReason::Interrupted | TurnAbortReason::BudgetLimited)
        ) {
            ThreadIdleCause::Interrupted
        } else if abort_reason.is_none() && turn_context.terminal_error.lock().await.is_some() {
            ThreadIdleCause::Failed
        } else {
            ThreadIdleCause::Completed
        };
        let event = if let Some(reason) = abort_reason {
            if reason == TurnAbortReason::Interrupted {
                run_turn_interrupt_hooks(self, &turn_context, &turn_state).await;
            }
            self.emit_turn_abort_lifecycle(reason.clone(), turn_context.extension_data.as_ref())
                .await;
            EventMsg::TurnAborted(TurnAbortedEvent {
                root_turn_id: Some(turn_context.root_turn_id()),
                turn_id: Some(turn_context.sub_id.clone()),
                reason,
                error: None,
                started_at,
                completed_at,
                duration_ms,
            })
        } else {
            let time_to_first_token_ms = turn_context
                .turn_timing_state
                .time_to_first_token_ms()
                .await;
            let error = turn_context.terminal_error.lock().await.clone();
            self.emit_turn_stop_lifecycle(turn_context.extension_data.as_ref())
                .await;
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: Some(turn_context.root_turn_id()),
                turn_id: turn_context.sub_id.clone(),
                last_agent_message,
                error,
                started_at,
                completed_at,
                duration_ms,
                time_to_first_token_ms,
            })
        };
        let saved_guardian_completion =
            matches!(event, EventMsg::TurnComplete(_)) && self.is_private_guardian_reviewer().await;
        if !saved_guardian_completion {
            self.send_event(turn_context.as_ref(), event.clone()).await;
        }

        let cleared_active_turn = {
            let mut active = self.active_turn.lock().await;
            if let Some(active_turn) = active.as_ref()
                && active_turn.finishing.is_some()
                && active_turn.task.as_ref().is_some_and(|task| {
                    Arc::ptr_eq(&task.turn_context, &turn_context)
                        && Arc::ptr_eq(&active_turn.turn_state, &turn_state)
                })
            {
                match active
                    .as_mut()
                    .and_then(|active_turn| active_turn.task.take())
                {
                    Some(task) => {
                        task.handle.detach();
                        *active = None;
                        true
                    }
                    None => {
                        warn!(
                            turn_id = %turn_context.sub_id,
                            "matching finishing active turn lost its task before terminal retirement"
                        );
                        false
                    }
                }
            } else {
                false
            }
        };
        if saved_guardian_completion {
            // Established private-guardian exception: retirement precedes delivery so the parent
            // can request another review as soon as it receives this event.
            self.send_event(turn_context.as_ref(), event).await;
        }
        if cleared_active_turn {
            self.emit_thread_idle_lifecycle_if_idle(idle_cause).await;
        }
        // Private reviewers already flushed the terminal event before delivering it.
        // Other buffering writers still need a barrier for the terminal event.
        if !saved_guardian_completion && let Err(err) = self.flush_rollout().await {
            warn!("failed to flush rollout after emitting terminal turn event: {err}");
        }
        if cleared_active_turn {
            self.maybe_start_turn_for_pending_work().await;
        }
        None
    }

    async fn take_active_turn(&self, reason: &TurnAbortReason) -> Option<ActiveTurn> {
        loop {
            let done = {
                let _settings_guard = self.acquire_thread_settings_persistence().await;
                let mut active = self.active_turn.lock().await;
                if active
                    .as_ref()
                    .is_some_and(|active_turn| active_turn.finishing.is_some())
                {
                    if !matches!(reason, TurnAbortReason::Replaced) {
                        return None;
                    }
                    let task = active.as_ref()?.task.as_ref()?;
                    let mut done = Box::pin(Arc::clone(&task.done).notified_owned());
                    let _ = done.as_mut().enable();
                    done
                } else {
                    if matches!(
                        reason,
                        TurnAbortReason::Interrupted | TurnAbortReason::BudgetLimited
                    ) && active.as_ref().is_some_and(|active_turn| {
                        active_turn.task.is_some()
                            || (active_turn.finishing.is_none()
                                && (self.enabled(Feature::WakeOnAgentMessages)
                                    || active_turn.automatic_message_origin))
                    }) {
                        self.mark_interrupted();
                    }
                    let active_turn = active.take();
                    if let Some(task) = active_turn.as_ref().and_then(|turn| turn.task.as_ref()) {
                        task.cancellation_token.cancel();
                    }
                    return active_turn;
                }
            };
            done.await;
        }
    }

    pub(crate) async fn close_unified_exec_processes(&self) {
        self.services
            .unified_exec_manager
            .terminate_all_processes()
            .await;
    }

    pub(crate) async fn list_background_terminals(&self) -> Vec<BackgroundTerminalInfo> {
        self.services.unified_exec_manager.list_processes().await
    }

    pub(crate) async fn terminate_background_terminal(&self, process_id: i32) -> bool {
        self.services
            .unified_exec_manager
            .terminate_process(process_id)
            .await
    }

    async fn handle_task_abort(
        self: &Arc<Self>,
        task: RunningTask,
        reason: TurnAbortReason,
        turn_state: &Mutex<TurnState>,
        error: Option<ErrorEvent>,
    ) {
        let sub_id = task.turn_context.sub_id.clone();
        if !task.cancellation_token.is_cancelled() {
            trace!(task_kind = ?task.kind, sub_id, "aborting running task");
            task.cancellation_token.cancel();
        }
        if reason == TurnAbortReason::Interrupted
            && task
                .turn_context
                .config
                .features
                .enabled(Feature::CodeModeInterrupt)
        {
            self.services
                .code_mode_service
                .interrupt_active_cells()
                .await;
        }
        task.turn_context
            .turn_metadata_state
            .cancel_git_enrichment_task();
        let session_task = task.task;

        select! {
            _ = task.done.notified() => {
            },
            _ = tokio::time::sleep(Duration::from_millis(GRACEFULL_INTERRUPTION_TIMEOUT_MS)) => {
                warn!("task {sub_id} didn't complete gracefully after {}ms", GRACEFULL_INTERRUPTION_TIMEOUT_MS);
                // Forced teardown can abort independently spawned tool dispatches
                // whose guards are destroyed later. Do not publish complete totals
                // for a dependency graph that has not settled.
                task.turn_context.turn_timing_state.invalidate_critical_path();
            }
        }

        task.handle.abort();
        // Aborting schedules destruction; join before freezing the turn's timing.
        let _ = task.handle.await;

        if let Err(error) = self
            .record_unadmitted_input(
                &task.turn_context,
                turn_state,
                task.pending_admission_input,
                Some(&reason),
            )
            .await
        {
            self.send_event(
                &task.turn_context,
                EventMsg::Error(error.to_error_event(/*message_prefix*/ None)),
            )
            .await;
        }

        session_task
            .abort(Arc::clone(self), Arc::clone(&task.turn_context))
            .await;

        // Merge-safety anchor: an accepted recovery-proof failure that reaches terminal error
        // reporting while tools drain must finish as that error, not a later TurnAborted.
        let terminal_error = task.turn_context.terminal_error.lock().await.clone();
        if let Some(error) = terminal_error {
            let started_at = task
                .turn_context
                .turn_timing_state
                .started_at_unix_secs()
                .await;
            let (completed_at, duration_ms, profile) = task
                .turn_context
                .turn_timing_state
                .complete_profile_and_duration_ms()
                .await;
            crate::turn_timing::record_terminal_turn_profile(
                self.thread_id,
                &task.turn_context,
                &profile,
            );
            self.services
                .analytics_events_client
                .track_turn_profile(TurnProfileFact {
                    turn_id: task.turn_context.sub_id.clone(),
                    profile,
                });
            let time_to_first_token_ms = task
                .turn_context
                .turn_timing_state
                .time_to_first_token_ms()
                .await;
            self.emit_turn_stop_lifecycle(task.turn_context.extension_data.as_ref())
                .await;
            self.send_event(
                task.turn_context.as_ref(),
                EventMsg::TurnComplete(TurnCompleteEvent {
                    root_turn_id: Some(task.turn_context.root_turn_id()),
                    turn_id: task.turn_context.sub_id.clone(),
                    last_agent_message: None,
                    error: Some(error),
                    started_at,
                    completed_at,
                    duration_ms,
                    time_to_first_token_ms,
                }),
            )
            .await;
            if let Err(err) = self.flush_rollout().await {
                warn!("failed to flush rollout after emitting terminal turn event: {err}");
            }
            return;
        }

        if reason == TurnAbortReason::Interrupted
            && let Some(marker) = interrupted_turn_history_marker(
                InterruptedTurnHistoryMarker::from_config_and_version(
                    task.turn_context.config.as_ref(),
                    task.turn_context.multi_agent_version,
                ),
            )
        {
            self.record_conversation_items(
                task.turn_context.as_ref(),
                task.turn_context.model_info(),
                std::slice::from_ref(&marker),
            )
            .await;
            // Ensure the marker is durably visible before emitting TurnAborted: some clients
            // synchronously re-read the rollout on receipt of the abort event.
            if let Err(err) = self.flush_rollout().await {
                warn!("failed to flush interrupted-turn marker before emitting TurnAborted: {err}");
            }
        }

        if reason == TurnAbortReason::Interrupted {
            run_turn_interrupt_hooks(self, &task.turn_context, turn_state).await;
        }

        let started_at = task
            .turn_context
            .turn_timing_state
            .started_at_unix_secs()
            .await;
        let (completed_at, duration_ms, profile) = task
            .turn_context
            .turn_timing_state
            .complete_profile_and_duration_ms()
            .await;
        crate::turn_timing::record_terminal_turn_profile(
            self.thread_id,
            &task.turn_context,
            &profile,
        );
        self.services
            .analytics_events_client
            .track_turn_profile(TurnProfileFact {
                turn_id: task.turn_context.sub_id.clone(),
                profile,
            });
        self.emit_turn_abort_lifecycle(reason.clone(), task.turn_context.extension_data.as_ref())
            .await;
        let event = EventMsg::TurnAborted(TurnAbortedEvent {
            root_turn_id: Some(task.turn_context.root_turn_id()),
            turn_id: Some(task.turn_context.sub_id.clone()),
            reason,
            error,
            started_at,
            completed_at,
            duration_ms,
        });
        self.send_event(task.turn_context.as_ref(), event).await;
        // Regular items were flushed before this terminal event was appended; buffering
        // thread writers may not flush it without another explicit barrier.
        if let Err(err) = self.flush_rollout().await {
            warn!("failed to flush rollout after emitting terminal turn event: {err}");
        }
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
