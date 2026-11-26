use super::*;
use crate::agent::api::AgentInfo;
use crate::agent::control::StatusSubscription;
use crate::agent::status::is_final;
use crate::session::InputQueueActivity;
use crate::thread_input::InputWaitOutcome as WaitActivityOutcome;
use crate::thread_input::subscribe_input_activity;
use crate::thread_input::wait_for_activity;
use crate::tools::handlers::multi_agents_spec::WaitAgentTimeoutOptions;
use crate::tools::handlers::multi_agents_spec::create_wait_agent_tool_v2;
use codex_protocol::ThreadId;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::protocol::CollabAgentRef;
use codex_tools::ToolSpec;
use futures::FutureExt;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::sync::watch;
use tokio::time::Instant;

#[derive(Default)]
pub(crate) struct Handler {
    options: WaitAgentTimeoutOptions,
}

impl Handler {
    pub(crate) fn new(options: WaitAgentTimeoutOptions) -> Self {
        Self { options }
    }
}

impl ToolExecutor<ToolInvocation> for Handler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("wait_agent")
    }

    fn spec(&self) -> ToolSpec {
        create_wait_agent_tool_v2(self.options)
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(self.handle_call(invocation))
    }
}

impl Handler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            session,
            turn,
            payload,
            call_id,
            ..
        } = invocation;
        let arguments = function_arguments(payload)?;
        let wait_mode = parse_arguments::<WaitArgs>(&arguments)?.into_mode()?;

        match wait_mode {
            WaitMode::Activity {
                requested_timeout_ms,
            } => {
                let min_timeout_ms = turn.config.multi_agent_v2.min_wait_timeout_ms;
                let max_timeout_ms = turn.config.multi_agent_v2.max_wait_timeout_ms;
                let default_timeout_ms = turn.config.multi_agent_v2.default_wait_timeout_ms;
                let timeout_ms = match requested_timeout_ms {
                    Some(ms) if ms > max_timeout_ms => {
                        return Err(FunctionCallError::RespondToModel(format!(
                            "timeout_ms must be at most {max_timeout_ms}"
                        )));
                    }
                    Some(ms) => ms.max(min_timeout_ms),
                    None => default_timeout_ms,
                };

                let (activity_rx, pending_activity) =
                    subscribe_input_activity(&session, &turn.sub_id).await;

                session
                    .emit_turn_item_started(
                        &turn,
                        &wait_tool_call_item(
                            call_id.clone(),
                            CollabAgentToolCallStatus::InProgress,
                            session.thread_id,
                            Vec::new(),
                            Vec::new(),
                            HashMap::new(),
                        ),
                    )
                    .await;

                let wait_started = Instant::now();
                let outcome = tokio::time::timeout(
                    Duration::from_millis(timeout_ms as u64),
                    wait_for_activity(activity_rx, pending_activity),
                )
                .await
                .unwrap_or(WaitActivityOutcome::TimedOut);
                // A completed wait may wake for a message, user input, or its timeout.
                // Dropped waits do not have an observed outcome and are not included.
                turn.session_telemetry.record_duration(
                    "codex.multi_agent.wait.duration_ms",
                    wait_started.elapsed(),
                    &[(
                        "outcome",
                        match outcome {
                            WaitActivityOutcome::MailboxActivity => "mailbox",
                            WaitActivityOutcome::Steered => "steered",
                            WaitActivityOutcome::TimedOut => "timed_out",
                        },
                    )],
                );
                let result = WaitAgentResult::from_activity_outcome(
                    outcome,
                    requested_timeout_ms,
                    timeout_ms,
                );

                session
                    .emit_turn_item_completed(
                        &turn,
                        wait_tool_call_item(
                            call_id,
                            CollabAgentToolCallStatus::Completed,
                            session.thread_id,
                            Vec::new(),
                            Vec::new(),
                            HashMap::new(),
                        ),
                    )
                    .await;

                Ok(boxed_tool_output(result))
            }
            WaitMode::Condition {
                targets,
                return_when,
            } => {
                // Merge-safety anchor: conditional waits retain their activity receiver for
                // repeated queue reconciliation instead of consuming it in the generic wait.
                let turn_state = session
                    .input_queue
                    .turn_state_for_sub_id(&session.active_turn, &turn.sub_id)
                    .await;
                let (mut activity_rx, _) = session
                    .input_queue
                    .subscribe_activity(turn_state.as_deref())
                    .await;
                let mut targets = resolve_condition_targets(&session, &turn, targets).await?;
                let receiver_thread_ids = targets
                    .iter()
                    .map(|target| target.thread_id)
                    .collect::<Vec<_>>();
                // Merge-safety anchor: both lifecycle events use the same ordered identity
                // snapshots from the conditional targets' existing status subscriptions.
                let receiver_agents = targets
                    .iter()
                    .filter_map(|target| target.receiver_agent.clone())
                    .collect::<Vec<_>>();

                session
                    .emit_turn_item_started(
                        &turn,
                        &wait_tool_call_item(
                            call_id.clone(),
                            CollabAgentToolCallStatus::InProgress,
                            session.thread_id,
                            receiver_thread_ids.clone(),
                            receiver_agents.clone(),
                            HashMap::new(),
                        ),
                    )
                    .await;

                let outcome = wait_for_condition(
                    session.as_ref(),
                    turn_state.as_deref(),
                    &mut targets,
                    return_when,
                    &mut activity_rx,
                )
                .await;
                let result = WaitAgentResult::from_condition(outcome, &targets);
                let lifecycle_status = match outcome {
                    WaitConditionOutcome::AnyFinal
                    | WaitConditionOutcome::AllFinal
                    | WaitConditionOutcome::MailboxActivity => CollabAgentToolCallStatus::Completed,
                    WaitConditionOutcome::Errored => CollabAgentToolCallStatus::Failed,
                    WaitConditionOutcome::Steered => CollabAgentToolCallStatus::Interrupted,
                };

                session
                    .emit_turn_item_completed(
                        &turn,
                        wait_tool_call_item(
                            call_id,
                            lifecycle_status,
                            session.thread_id,
                            receiver_thread_ids,
                            receiver_agents,
                            condition_target_lifecycle_states(&targets),
                        ),
                    )
                    .await;

                Ok(boxed_tool_output(result))
            }
        }
    }
}

fn wait_tool_call_item(
    id: String,
    status: CollabAgentToolCallStatus,
    sender_thread_id: ThreadId,
    receiver_thread_ids: Vec<ThreadId>,
    receiver_agents: Vec<CollabAgentRef>,
    agents_states: HashMap<ThreadId, AgentStatus>,
) -> TurnItem {
    TurnItem::CollabAgentToolCall(CollabAgentToolCallItem {
        id,
        tool: CollabAgentTool::Wait,
        status,
        sender_thread_id,
        receiver_thread_ids,
        receiver_agents,
        prompt: None,
        model: None,
        reasoning_effort: None,
        // Merge-safety anchor: V2 conditional lifecycle states redact only completed-message
        // bodies while preserving canonical error status payloads for existing consumers.
        agents_states,
    })
}

impl CoreToolRuntime for Handler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    timeout_ms: Option<i64>,
    targets: Option<Vec<String>>,
    return_when: Option<ReturnWhen>,
    disable_timeout: Option<bool>,
}

impl WaitArgs {
    fn into_mode(self) -> Result<WaitMode, FunctionCallError> {
        if self.timeout_ms.is_some() && self.disable_timeout.is_some() {
            return Err(FunctionCallError::RespondToModel(
                "timeout_ms cannot accompany disable_timeout".to_string(),
            ));
        }

        match (self.targets, self.return_when, self.disable_timeout) {
            (None, None, None) => Ok(WaitMode::Activity {
                requested_timeout_ms: self.timeout_ms,
            }),
            (Some(targets), Some(return_when), Some(true)) => {
                validate_condition_targets(&targets)?;
                Ok(WaitMode::Condition {
                    targets,
                    return_when,
                })
            }
            (None, Some(_), Some(true)) => Err(FunctionCallError::RespondToModel(
                "targets must be non-empty for a conditional wait".to_string(),
            )),
            (_, Some(_), _) => Err(FunctionCallError::RespondToModel(
                "return_when requires disable_timeout to be true".to_string(),
            )),
            (_, None, Some(_)) => Err(FunctionCallError::RespondToModel(
                "disable_timeout requires return_when".to_string(),
            )),
            (Some(_), None, None) => Err(FunctionCallError::RespondToModel(
                "targets require return_when and disable_timeout to be true".to_string(),
            )),
        }
    }
}

fn validate_condition_targets(targets: &[String]) -> Result<(), FunctionCallError> {
    if targets.is_empty() {
        return Err(FunctionCallError::RespondToModel(
            "targets must be non-empty for a conditional wait".to_string(),
        ));
    }

    let mut seen = HashSet::with_capacity(targets.len());
    if targets.iter().any(|target| !seen.insert(target)) {
        return Err(FunctionCallError::RespondToModel(
            "targets must not contain duplicates".to_string(),
        ));
    }

    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ReturnWhen {
    AnyFinal,
    AllFinal,
}

enum WaitMode {
    Activity {
        requested_timeout_ms: Option<i64>,
    },
    Condition {
        targets: Vec<String>,
        return_when: ReturnWhen,
    },
}

struct ConditionTarget {
    reference: String,
    thread_id: ThreadId,
    receiver_agent: Option<CollabAgentRef>,
    status_rx: Option<StatusSubscription>,
    status: AgentStatus,
    initially_final: bool,
}

async fn resolve_condition_targets(
    session: &std::sync::Arc<crate::session::session::Session>,
    turn: &std::sync::Arc<crate::session::turn_context::TurnContext>,
    target_references: Vec<String>,
) -> Result<Vec<ConditionTarget>, FunctionCallError> {
    // Merge-safety anchor: conditional V2 waits use the existing local status owner without changing reconciliation priority or canonical statuses.
    let local_agent_control = session
        .services
        .local_agent_runtime
        .control(session.session_id());
    let mut targets = Vec::with_capacity(target_references.len());
    let mut resolved_thread_ids = HashSet::with_capacity(target_references.len());
    for reference in target_references {
        let thread_id = resolve_agent_target(session, turn, &reference)
            .await
            .map_err(|err| {
                FunctionCallError::RespondToModel(format!(
                    "target `{reference}` could not be resolved: {err:?}"
                ))
            })?;
        if !resolved_thread_ids.insert(thread_id) {
            return Err(FunctionCallError::RespondToModel(
                "targets must not resolve to the same agent".to_string(),
            ));
        }
        let mut status_rx = local_agent_control
            .subscribe_status(thread_id)
            .await
            .map_err(|err| {
                FunctionCallError::RespondToModel(format!(
                    "target `{reference}` could not be resolved: {err}"
                ))
            })?;
        let initial_update = status_rx.next().await;
        let receiver_agent = initial_update
            .as_ref()
            .and_then(|update| update.as_ref().ok())
            .map(AgentInfo::metadata)
            .filter(|metadata| metadata.agent_nickname.is_some() || metadata.agent_role.is_some())
            .map(|metadata| CollabAgentRef {
                thread_id,
                agent_nickname: metadata.agent_nickname.clone(),
                agent_role: metadata.agent_role.clone(),
            });
        let status = match &initial_update {
            Some(Ok(agent)) => match agent.status() {
                Some(status) => status.clone(),
                None => local_agent_control.get_status(thread_id).await,
            },
            Some(Err(error)) => AgentStatus::Errored(error.to_string()),
            None => local_agent_control.get_status(thread_id).await,
        };
        targets.push(ConditionTarget {
            reference,
            thread_id,
            receiver_agent,
            initially_final: is_final(&status),
            status_rx: matches!(initial_update, Some(Ok(agent)) if agent.status().is_some())
                .then_some(status_rx),
            status,
        });
    }
    Ok(targets)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitConditionOutcome {
    AnyFinal,
    AllFinal,
    Errored,
    Steered,
    MailboxActivity,
}

async fn wait_for_condition(
    session: &crate::session::session::Session,
    turn_state: Option<&Mutex<crate::state::TurnState>>,
    targets: &mut [ConditionTarget],
    return_when: ReturnWhen,
    activity_rx: &mut watch::Receiver<InputQueueActivity>,
) -> WaitConditionOutcome {
    if let Some(outcome) = reconcile_condition_wait(session, turn_state, targets, return_when).await
    {
        return outcome;
    }

    let mut activity_closed = false;
    loop {
        let mut status_changes = FuturesUnordered::new();
        for (index, target) in targets.iter_mut().enumerate() {
            if let Some(status_rx) = target.status_rx.as_mut() {
                status_changes.push(async move { (index, status_rx.next().await) });
            }
        }

        tokio::select! {
            Some((index, status_update)) = status_changes.next() => {
                drop(status_changes);
                apply_condition_target_status_update(session, &mut targets[index], status_update).await;
                if let Some(outcome) =
                    reconcile_condition_wait(session, turn_state, targets, return_when).await
                {
                    return outcome;
                }
            }
            changed = activity_rx.changed(), if !activity_closed => {
                drop(status_changes);
                match changed {
                    Ok(()) => {
                        drop(activity_rx.borrow_and_update());
                        if let Some(outcome) =
                            reconcile_condition_wait(session, turn_state, targets, return_when).await
                        {
                            return outcome;
                        }
                    }
                    Err(_) => activity_closed = true,
                }
            }
        }
    }
}

// Merge-safety anchor: every V2 conditional-wait reconciliation refreshes target state and
// retires closed receivers through canonical lookup before lower-priority mailbox selection.
async fn reconcile_condition_wait(
    session: &crate::session::session::Session,
    turn_state: Option<&Mutex<crate::state::TurnState>>,
    targets: &mut [ConditionTarget],
    return_when: ReturnWhen,
) -> Option<WaitConditionOutcome> {
    refresh_condition_target_statuses(session, targets).await;

    let (_, pending_activity) = session.input_queue.subscribe_activity(turn_state).await;

    if pending_activity == Some(InputQueueActivity::Steer) {
        return Some(WaitConditionOutcome::Steered);
    }
    if let Some(outcome) = condition_outcome(targets, return_when) {
        return Some(outcome);
    }
    if pending_activity == Some(InputQueueActivity::Mailbox) {
        return Some(WaitConditionOutcome::MailboxActivity);
    }
    None
}

async fn refresh_condition_target_statuses(
    session: &crate::session::session::Session,
    targets: &mut [ConditionTarget],
) {
    for target in targets {
        while let Some(status_update) = target
            .status_rx
            .as_mut()
            .and_then(|status_rx| status_rx.next().now_or_never())
        {
            apply_condition_target_status_update(session, target, status_update).await;
        }
    }
}

async fn apply_condition_target_status_update(
    session: &crate::session::session::Session,
    target: &mut ConditionTarget,
    status_update: Option<CodexResult<AgentInfo>>,
) {
    match status_update {
        Some(Ok(agent)) => {
            if let Some(status) = agent.status() {
                target.status = status.clone();
            } else {
                retire_condition_target_status_receiver(session, target).await;
            }
        }
        Some(Err(error)) => {
            target.status = AgentStatus::Errored(error.to_string());
            target.status_rx = None;
        }
        None => retire_condition_target_status_receiver(session, target).await,
    }
}

async fn retire_condition_target_status_receiver(
    session: &crate::session::session::Session,
    target: &mut ConditionTarget,
) {
    if target.status_rx.take().is_some() && !is_final(&target.status) {
        target.status = session
            .services
            .local_agent_runtime
            .control(session.session_id())
            .get_status(target.thread_id)
            .await;
    }
}

fn condition_outcome(
    targets: &[ConditionTarget],
    return_when: ReturnWhen,
) -> Option<WaitConditionOutcome> {
    if targets
        .iter()
        .any(|target| matches!(target.status, AgentStatus::Errored(_)))
    {
        return Some(WaitConditionOutcome::Errored);
    }

    match return_when {
        ReturnWhen::AllFinal if targets.iter().all(|target| is_final(&target.status)) => {
            Some(WaitConditionOutcome::AllFinal)
        }
        ReturnWhen::AnyFinal if targets.iter().all(|target| target.initially_final) => {
            Some(WaitConditionOutcome::AllFinal)
        }
        ReturnWhen::AnyFinal
            if targets
                .iter()
                .any(|target| !target.initially_final && is_final(&target.status)) =>
        {
            Some(WaitConditionOutcome::AnyFinal)
        }
        ReturnWhen::AllFinal | ReturnWhen::AnyFinal => None,
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct WaitAgentResult {
    pub(crate) message: String,
    pub(crate) timed_out: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<BTreeMap<String, AgentStatus>>,
}

impl WaitAgentResult {
    fn from_activity_outcome(
        outcome: WaitActivityOutcome,
        requested_timeout_ms: Option<i64>,
        timeout_ms: i64,
    ) -> Self {
        let message = match outcome {
            WaitActivityOutcome::MailboxActivity => "Wait completed.",
            WaitActivityOutcome::Steered => "Wait interrupted by new input.",
            WaitActivityOutcome::TimedOut => "Wait timed out.",
        };
        let message = match requested_timeout_ms {
            Some(requested_timeout_ms) if requested_timeout_ms < timeout_ms => format!(
                "{message}\n\nRequested timeout of {requested_timeout_ms}ms was clamped to the minimum of {timeout_ms}ms."
            ),
            Some(_) | None => message.to_string(),
        };
        Self {
            message,
            timed_out: outcome == WaitActivityOutcome::TimedOut,
            status: None,
        }
    }

    fn from_condition(outcome: WaitConditionOutcome, targets: &[ConditionTarget]) -> Self {
        let message = match outcome {
            WaitConditionOutcome::AnyFinal => "Wait completed: a target reached a final status.",
            WaitConditionOutcome::AllFinal => "Wait completed: all targets are final.",
            WaitConditionOutcome::Errored => "Wait ended because a target errored.",
            WaitConditionOutcome::Steered => "Wait interrupted by new input.",
            WaitConditionOutcome::MailboxActivity => "Wait completed.",
        };
        Self {
            message: message.to_string(),
            timed_out: false,
            status: Some(
                targets
                    .iter()
                    .map(|target| {
                        (
                            target.reference.clone(),
                            redacted_condition_target_status(&target.status),
                        )
                    })
                    .collect(),
            ),
        }
    }
}

fn condition_target_lifecycle_states(
    targets: &[ConditionTarget],
) -> HashMap<ThreadId, AgentStatus> {
    targets
        .iter()
        .map(|target| {
            (
                target.thread_id,
                redacted_condition_target_status(&target.status),
            )
        })
        .collect()
}

fn redacted_condition_target_status(status: &AgentStatus) -> AgentStatus {
    match status {
        AgentStatus::Completed(_) => AgentStatus::Completed(None),
        _ => status.clone(),
    }
}

impl ToolOutput for WaitAgentResult {
    fn log_output(&self) -> String {
        tool_output_json_text(self, "wait_agent")
    }

    fn success_for_logging(&self) -> bool {
        true
    }

    fn to_response_item(&self, call_id: &str, payload: &ToolPayload) -> ResponseInputItem {
        tool_output_response_item(call_id, payload, self, /*success*/ None, "wait_agent")
    }

    fn code_mode_result(&self, _payload: &ToolPayload) -> JsonValue {
        tool_output_code_mode_result(self, "wait_agent")
    }
}
