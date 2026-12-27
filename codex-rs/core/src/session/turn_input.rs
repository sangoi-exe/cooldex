//! Handles reply-bearing turn-input operations.
//!
//! This is the one place Core decides whether submitted input starts a turn,
//! steers an active turn, or is rejected. It replies after that decision; it
//! does not wait for user-prompt hooks, updating the in-memory model context,
//! rollout persistence, or sampling.
//!
//! Persistent thread settings apply on Started and Steered. Turn start
//! options only update turn context on Started; input provenance follows each request.
//! Host shutdown admission is checked before reserving or starting a new turn.
//! Parent-delegated subagent input bypasses drain; automatic starts remain gated.
//! Realtime drain refusals are returned to the fanout for ordered session teardown.
//! Sender evidence is read without the active-turn lock and bound to the accepted turn.

use super::SteerInputError;
use super::TurnInput;
use super::UserInputMetadata;
use super::inject::validate_injected_response_item;
use super::session::Session;
use super::session::SessionConfiguration;
use super::session::SessionSettingsUpdate;
use super::thread_settings;
use super::turn_context::NewTurnContextOptions;
use super::turn_context::TurnContext;
use crate::WithTurnExtensionData;
use crate::context::ContextualUserFragment;
use crate::context::GuardianSenderMessages;
use crate::state::ActiveTurn;
use crate::state::AdditionalContextFormat;
use crate::state::TurnState;
use crate::tasks::AdmittedTurn;
use crate::tasks::RegularTask;
use codex_features::Feature;
use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_history::SenderUserMessages;
use codex_history::UserInputOrigin;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::AdditionalContextEntry;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::ErrorEvent;
use codex_protocol::protocol::Event;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::NonSteerableTurnKind;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::turn_input::AnnotatedResponseItem;
use codex_protocol::turn_input::NotSubmittedReason;
use codex_protocol::turn_input::ResponsesApiClientMetadataUpdate;
use codex_protocol::turn_input::TurnInput as SubmittedTurnInput;
use codex_protocol::turn_input::TurnInputMode;
use codex_protocol::turn_input::TurnInputRequest;
use codex_protocol::turn_input::TurnInputSubmission;
use codex_protocol::turn_input::TurnStartOptions;
use codex_protocol::user_input::UserInput;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

#[path = "turn_input_agent.rs"]
mod agent;

#[cfg(test)]
#[path = "turn_input_tests.rs"]
mod tests;

/// Why input is starting a turn; shared by admission and input delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnStartKind {
    User,
    Automatic,
    Recovery,
}

/// Thread settings and start-only options prepared before Core knows whether
/// turn input starts or steers.
///
/// Thread settings are validated up front but only applied after Core accepts
/// the input. Start-only options are only consumed by `admit_start`.
struct PreparedTurnInputSettings {
    thread_settings_update: Option<SessionSettingsUpdate>,
    start_options: TurnStartOptions,
}

impl PreparedTurnInputSettings {
    /// Validates turn-input settings without applying them so rejected input
    /// leaves the thread unchanged.
    async fn prepare(
        session: &Session,
        thread_settings: impl Into<WithTurnExtensionData<ThreadSettingsOverrides>>,
        start_options: TurnStartOptions,
    ) -> CodexResult<Self> {
        let thread_settings = thread_settings.into();
        let thread_settings_update = if thread_settings.request
            == ThreadSettingsOverrides::default()
            && thread_settings.turn_extension_init.is_none()
        {
            None
        } else {
            let updates = thread_settings::prepare_update(
                thread_settings,
                &session.services.selected_capability_roots,
            );
            session
                .preview_settings(&updates)
                .await
                .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
            Some(updates)
        };
        Ok(Self {
            thread_settings_update,
            start_options,
        })
    }

    fn required_active_final_output_json_schema(&self) -> Option<&Value> {
        self.start_options.final_output_json_schema.as_ref()
    }

    /// An idle caller supplies its reservation. Start-or-steer replaces previous work only after validating the requested settings.
    async fn admit_start<'a>(
        self,
        session: &'a Arc<Session>,
        submission_id: String,
        reservation: Option<Arc<Mutex<TurnState>>>,
        client_metadata: ResponsesApiClientMetadataUpdate,
    ) -> CodexResult<Option<AdmittedTurn<'a>>> {
        let TurnStartOptions {
            turn_trigger,
            final_output_json_schema,
            service_tier,
            parent_turn_id,
            initiating_agent_path,
            root_turn_id,
            cyber_access_program,
        } = self.start_options;
        let notify_settings = self.thread_settings_update.is_some();
        let mut updates = self.thread_settings_update.unwrap_or_default();
        updates.service_tier_for_turn = service_tier;
        let options = NewTurnContextOptions {
            final_output_json_schema,
            cyber_access_program,
        };
        let prepared = match session
            .prepare_turn_settings(submission_id.clone(), updates, options)
            .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                if let Some(reservation) = &reservation {
                    session
                        .cancel_reserved_turn_start(&submission_id, reservation)
                        .await;
                }
                return Err(error);
            }
        };
        let reservation = match reservation {
            Some(reservation) => {
                if !session
                    .admits_reserved_start(&submission_id, &reservation)
                    .await
                {
                    return Ok(None);
                }
                reservation
            }
            None => {
                if session.shutting_down.is_cancelled() {
                    return Ok(None);
                }
                session.abort_all_tasks(TurnAbortReason::Replaced).await;
                let Some(reservation) = session.reserve_turn_start(&submission_id).await else {
                    return Ok(None);
                };
                reservation
            }
        };
        let metadata = &prepared.scope.metadata;
        if let Some(trigger) = turn_trigger {
            metadata.set_turn_trigger(trigger);
        }
        if let Some(root) = root_turn_id {
            metadata.set_root_turn_id(root);
        }
        metadata.set_root_turn_id(submission_id.clone());
        metadata.update_responsesapi_client_metadata(client_metadata);
        let token_usage = session.total_token_usage().await.unwrap_or_default();
        session
            .emit_turn_start_contributors(
                &prepared.scope.extension_data,
                &prepared.step,
                metadata.clone(),
                prepared.step.telemetry(&session.services.session_telemetry),
                Some(&token_usage),
                codex_extension_api::TurnStartPhase::BeforeTaskRegistration,
            )
            .await;

        // Merge-safety anchor: retirement takes this permit before the active slot. Only the exact reservation that survived the callback may publish settings, and it cannot lose installation afterwards.
        let permit = session.acquire_thread_settings_persistence().await;
        if !session
            .admits_reserved_start(&submission_id, &reservation)
            .await
        {
            return Ok(None);
        }
        let (context, snapshot) = match session.commit_turn_settings(prepared).await {
            Ok(committed) => committed,
            Err(error) => {
                session
                    .cancel_reserved_turn_start(&submission_id, &reservation)
                    .await;
                return Err(error);
            }
        };
        if notify_settings {
            thread_settings::emit_applied(session, submission_id, snapshot).await;
        }
        if let Some(parent_turn_id) = parent_turn_id {
            if let Some(initiating_agent_path) = initiating_agent_path {
                context
                    .turn_metadata_state
                    .set_initiating_agent_path(initiating_agent_path);
            }
            context
                .turn_metadata_state
                .set_parent_turn_id(parent_turn_id);
        }
        Ok(Some(AdmittedTurn {
            context,
            reservation,
            token_usage,
            permit,
        }))
    }

    /// Applies only persistent settings after steering succeeds. The active
    /// turn keeps its existing context; subsequent turns see the update.
    async fn apply_steered(self, session: &Session, submission_id: String) -> CodexResult<()> {
        let Some(thread_settings_update) = self.thread_settings_update else {
            return Ok(());
        };
        thread_settings::apply_update(session, submission_id, thread_settings_update)
            .await
            .map_err(|error| CodexErr::InvalidRequest(error.to_string()))
    }
}

impl AdmittedTurn<'_> {
    async fn install(
        self,
        session: &Arc<Session>,
        kind: TurnStartKind,
        input: Option<TurnInput>,
        additional_context: BTreeMap<String, AdditionalContextEntry>,
    ) -> TurnInputSubmission {
        session
            .maybe_emit_model_warnings_for_turn(&self.context)
            .await;
        let mut task_input =
            merge_additional_context_input(session, &self.context, additional_context).await;
        match kind {
            TurnStartKind::User => {
                session.clear_connector_selection().await;
                task_input.extend(input);
            }
            TurnStartKind::Automatic | TurnStartKind::Recovery => {
                if let Some(input) = input {
                    session
                        .input_queue
                        .extend_pending_input_for_turn_state(&self.reservation, vec![input])
                        .await;
                }
            }
        }
        session.prepare_task_start(&self.context).await;
        let turn_id = self.context.sub_id.clone();
        let root_turn_id = self.context.root_turn_id();
        session
            .install_task(self, task_input, RegularTask::new())
            .await;
        TurnInputSubmission::Started {
            turn_id,
            root_turn_id,
        }
    }
}

#[tracing::instrument(
    name = "codex.turn_input",
    level = "trace",
    skip_all,
    fields(conversation.id = %session.thread_id, turn.id)
)]
pub(super) async fn handle(
    session: &Arc<Session>,
    request: impl Into<WithTurnExtensionData<TurnInputRequest>>,
    mode: TurnInputMode,
    submission_id: String,
) -> CodexResult<TurnInputSubmission> {
    let request = request.into();
    if let SubmittedTurnInput::ResponseItem(item)
    | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem { item, .. }) =
        &request.request.input
    {
        validate_injected_response_item(item)?;
    }
    // Native agent follow-ups do not use the request's additional context.
    if !(matches!(mode, TurnInputMode::StartOrSteer)
        && matches!(
            request.request.input,
            SubmittedTurnInput::InterAgentCommunication(_)
        ))
    {
        request
            .request
            .additional_context
            .values()
            .try_for_each(AdditionalContextEntry::validate)
            .map_err(|message| CodexErr::InvalidRequest(message.to_owned()))?;
    }
    let result = match mode {
        TurnInputMode::StartOrSteer => start_or_steer(session, request, submission_id).await,
        TurnInputMode::StartIfIdle => {
            let kind = match &request.request.input {
                SubmittedTurnInput::UserInput { content, .. } if !content.is_empty() => {
                    TurnStartKind::User
                }
                SubmittedTurnInput::UserInput { .. }
                | SubmittedTurnInput::ResponseItem(_)
                | SubmittedTurnInput::AnnotatedResponseItem(_)
                | SubmittedTurnInput::InterAgentCommunication(_) => TurnStartKind::Automatic,
            };
            start_if_idle(
                session,
                request,
                submission_id,
                kind,
                /*expected_previous_turn_id*/ None,
            )
            .await
        }
        TurnInputMode::ContinueIfIdle {
            expected_previous_turn_id,
        } => {
            if !matches!(
                &request.request.input,
                SubmittedTurnInput::ResponseItem(_) | SubmittedTurnInput::AnnotatedResponseItem(_)
            ) {
                return Err(CodexErr::InvalidRequest(
                    "continuation requires internal response input".to_string(),
                ));
            }
            start_if_idle(
                session,
                request,
                submission_id,
                TurnStartKind::Recovery,
                Some(expected_previous_turn_id),
            )
            .await
        }
        TurnInputMode::Steer { expected_turn_id } => {
            steer(session, request, expected_turn_id, submission_id).await
        }
    };
    // Link this request's trace to the accepted turn, which may have an older trace.
    if let Ok(
        TurnInputSubmission::Started { turn_id, .. } | TurnInputSubmission::Steered { turn_id, .. },
    ) = &result
    {
        tracing::Span::current().record("turn.id", turn_id);
    }
    result
}

#[tracing::instrument(
    name = "codex.turn_input",
    level = "trace",
    skip_all,
    fields(conversation.id = %session.thread_id, turn.id)
)]
pub(super) async fn handle_recovery(
    session: &Arc<Session>,
    thread_settings: impl Into<WithTurnExtensionData<ThreadSettingsOverrides>>,
    start_options: TurnStartOptions,
    submission_id: String,
) -> CodexResult<TurnInputSubmission> {
    let WithTurnExtensionData {
        request: thread_settings,
        turn_extension_init,
    } = thread_settings.into();
    let request = TurnInputRequest::user_input(Vec::new())
        .with_thread_settings(thread_settings)
        .on_start(start_options);
    let result = start_if_idle(
        session,
        WithTurnExtensionData {
            request,
            turn_extension_init,
        },
        submission_id,
        TurnStartKind::Recovery,
        /*expected_previous_turn_id*/ None,
    )
    .await;
    if let Ok(TurnInputSubmission::Started { turn_id, .. }) = &result {
        tracing::Span::current().record("turn.id", turn_id);
    }
    result
}

// Merge-safety anchor: preserve the request's transient answer source independently of user origin.
fn user_input_metadata(request: &TurnInputRequest) -> UserInputMetadata {
    UserInputMetadata {
        origin: UserInputOrigin::from_turn_trigger(request.start.turn_trigger.as_deref()),
        response_item_uuid: request.user_item_uuid,
        input_source: request.input_source,
        ..Default::default()
    }
}

// Merge-safety anchor: start-or-steer projects typed SteerInputError results; only NoActiveTurn
// falls through to regular-turn creation.
async fn start_or_steer(
    session: &Arc<Session>,
    request: WithTurnExtensionData<TurnInputRequest>,
    submission_id: String,
) -> CodexResult<TurnInputSubmission> {
    if session.shutting_down.is_cancelled() {
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::ServerDraining,
        });
    }
    if matches!(
        request.request.input,
        SubmittedTurnInput::InterAgentCommunication(_)
    ) {
        return agent::submit(session, request, submission_id).await;
    }
    let WithTurnExtensionData {
        request,
        turn_extension_init,
    } = request;
    let input_metadata = user_input_metadata(&request);
    let TurnInputRequest {
        mut input,
        thread_settings,
        start,
        additional_context,
        responsesapi_client_metadata,
        ..
    } = request;
    let has_explicit_input = match &input {
        SubmittedTurnInput::UserInput { content, .. } => !content.is_empty(),
        SubmittedTurnInput::ResponseItem(ResponseItem::FunctionCallOutput {
            call_id: None,
            ..
        })
        | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem {
            item: ResponseItem::FunctionCallOutput { call_id: None, .. },
            ..
        }) => true,
        _ => {
            return Err(CodexErr::InvalidRequest(
                "only user input, agent messages, or standalone function-call outputs can start or steer a turn"
                    .to_string(),
            ));
        }
    };
    let incoming_root_turn_id = start
        .parent_turn_id
        .as_ref()
        .map(|_| start.root_turn_id.clone());
    let settings = PreparedTurnInputSettings::prepare(
        session,
        WithTurnExtensionData {
            request: thread_settings,
            turn_extension_init,
        },
        start,
    )
    .await?;
    if active_turn_output_schema_mismatch(
        session,
        /*expected_turn_id*/ None,
        settings.required_active_final_output_json_schema(),
    )
    .await
    {
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::ActiveTurnOutputSchemaMismatch,
        });
    }
    let sender_messages = capture_sender_user_messages(session, &mut input).await;
    match session
        .steer_input(
            &mut input,
            sender_messages.as_ref(),
            additional_context.clone(),
            /*expected_turn_id*/ None,
            settings.required_active_final_output_json_schema(),
            responsesapi_client_metadata.clone(),
            input_metadata,
            incoming_root_turn_id,
        )
        .await
    {
        Ok((turn_id, root_turn_id)) => {
            settings.apply_steered(session, submission_id).await?;
            Ok(TurnInputSubmission::Steered {
                turn_id,
                root_turn_id,
            })
        }
        Err(SteerInputError::NoActiveTurn(retained_input)) => {
            if let SubmittedTurnInput::UserInput { content, .. } = &mut input {
                *content = retained_input;
            }
            // MAv1 sends explicit input to spawned agents as part of an existing
            // parent's work. Client RPCs are gated separately by the host.
            let is_delegated_input = settings.start_options.parent_turn_id.is_some()
                && matches!(
                    session
                        .state
                        .lock()
                        .await
                        .session_configuration
                        .session_source,
                    SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. })
                );
            let _admission = if is_delegated_input {
                None
            } else {
                let Some(admission) = session.services.extensions.admit_turn_start() else {
                    return Ok(TurnInputSubmission::NotSubmitted {
                        reason: NotSubmittedReason::ServerDraining,
                    });
                };
                Some(admission)
            };
            // Input order can wait for an older delivery that itself needs the persistence permit.
            let pending = if has_explicit_input {
                Some(
                    pending_turn_input(
                        session,
                        input,
                        sender_messages.as_ref(),
                        &submission_id,
                        input_metadata,
                    )
                    .await,
                )
            } else {
                None
            };
            let Some(turn) = settings
                .admit_start(session, submission_id, None, responsesapi_client_metadata)
                .await?
            else {
                return Ok(rejected_start(session));
            };
            Ok(turn
                .install(session, TurnStartKind::User, pending, additional_context)
                .await)
        }
        Err(error) => Ok(TurnInputSubmission::NotSubmitted {
            reason: map_steer_rejection(error)?,
        }),
    }
}

fn rejected_start(session: &Session) -> TurnInputSubmission {
    TurnInputSubmission::NotSubmitted {
        reason: if session.shutting_down.is_cancelled() {
            NotSubmittedReason::ServerDraining
        } else {
            NotSubmittedReason::NotIdle
        },
    }
}

// Merge-safety anchor: idle start reserves the sole ActiveTurn, rechecks admission, and cancels
// an unopened reservation while returning a rejection reason.
#[expect(
    clippy::await_holding_invalid_type,
    reason = "the previous-turn check and explicit idle reservation are atomic"
)]
async fn start_if_idle(
    session: &Arc<Session>,
    request: WithTurnExtensionData<TurnInputRequest>,
    submission_id: String,
    kind: TurnStartKind,
    expected_previous_turn_id: Option<String>,
) -> CodexResult<TurnInputSubmission> {
    let WithTurnExtensionData {
        request,
        turn_extension_init,
    } = request;
    let input_metadata = user_input_metadata(&request);
    let TurnInputRequest {
        mut input,
        thread_settings,
        start,
        additional_context,
        responsesapi_client_metadata,
        ..
    } = request;
    if session.input_queue.has_trigger_turn_mailbox_items().await {
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::PendingTriggerTurn,
        });
    }
    let sender_messages = capture_sender_user_messages(session, &mut input).await;
    let _admission = session.services.extensions.admit_turn_start();
    if _admission.is_none() {
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::ServerDraining,
        });
    }

    let turn_state = {
        let mut active = session.active_turn.lock().await;
        if active.is_some() {
            return Ok(TurnInputSubmission::NotSubmitted {
                reason: NotSubmittedReason::NotIdle,
            });
        }
        if let Some(expected) = expected_previous_turn_id
            && session.state.lock().await.last_started_turn_id.as_ref() != Some(&expected)
        {
            return Ok(TurnInputSubmission::NotSubmitted {
                reason: NotSubmittedReason::Superseded,
            });
        }
        if session.shutting_down.is_cancelled() {
            return Ok(rejected_start(session));
        }
        // Merge-safety anchor: continuation eligibility and the future turn's reservation commit under the same admission lock.
        let turn = active.insert(ActiveTurn::reserve(submission_id.clone()));
        Arc::clone(&turn.turn_state)
    };

    if session.input_queue.has_trigger_turn_mailbox_items().await {
        session
            .cancel_reserved_turn_start(&submission_id, &turn_state)
            .await;
        session.maybe_start_turn_for_pending_work().await;
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::PendingTriggerTurn,
        });
    }

    let settings = match PreparedTurnInputSettings::prepare(
        session,
        WithTurnExtensionData {
            request: thread_settings,
            turn_extension_init,
        },
        start,
    )
    .await
    {
        Ok(settings) => settings,
        Err(error) => {
            session
                .cancel_reserved_turn_start(&submission_id, &turn_state)
                .await;
            return Err(error);
        }
    };
    // Empty automatic user input resumes sampling without a new message.
    let pending =
        if kind != TurnStartKind::User && matches!(&input, SubmittedTurnInput::UserInput { .. }) {
            None
        } else {
            Some(
                pending_turn_input(
                    session,
                    input,
                    sender_messages.as_ref(),
                    &submission_id,
                    input_metadata,
                )
                .await,
            )
        };
    let Some(turn) = settings
        .admit_start(
            session,
            submission_id,
            Some(turn_state),
            responsesapi_client_metadata,
        )
        .await?
    else {
        return Ok(rejected_start(session));
    };
    Ok(turn
        .install(session, kind, pending, additional_context)
        .await)
}

// Merge-safety anchor: explicit steering retains expected-turn routing and typed SteerInputError
// projection without falling back to a new task.
async fn steer(
    session: &Arc<Session>,
    request: WithTurnExtensionData<TurnInputRequest>,
    expected_turn_id: String,
    submission_id: String,
) -> CodexResult<TurnInputSubmission> {
    let WithTurnExtensionData {
        request,
        turn_extension_init,
    } = request;
    let input_metadata = user_input_metadata(&request);
    let TurnInputRequest {
        mut input,
        thread_settings,
        start,
        additional_context,
        responsesapi_client_metadata,
        ..
    } = request;
    if !matches!(&input, SubmittedTurnInput::UserInput { .. }) {
        return Err(CodexErr::InvalidRequest(
            "only user input can steer a turn".to_string(),
        ));
    }
    let incoming_root_turn_id = start
        .parent_turn_id
        .as_ref()
        .map(|_| start.root_turn_id.clone());
    let settings = PreparedTurnInputSettings::prepare(
        session,
        WithTurnExtensionData {
            request: thread_settings,
            turn_extension_init,
        },
        start,
    )
    .await?;
    if active_turn_output_schema_mismatch(
        session,
        Some(expected_turn_id.as_str()),
        settings.required_active_final_output_json_schema(),
    )
    .await
    {
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::ActiveTurnOutputSchemaMismatch,
        });
    }
    match session
        .steer_input(
            &mut input,
            /*sender_messages*/ None,
            additional_context,
            Some(expected_turn_id.as_str()),
            settings.required_active_final_output_json_schema(),
            responsesapi_client_metadata,
            input_metadata,
            incoming_root_turn_id,
        )
        .await
    {
        Ok((turn_id, root_turn_id)) => {
            settings.apply_steered(session, submission_id).await?;
            Ok(TurnInputSubmission::Steered {
                turn_id,
                root_turn_id,
            })
        }
        Err(error) => Ok(TurnInputSubmission::NotSubmitted {
            reason: map_steer_rejection(error)?,
        }),
    }
}

impl Session {
    async fn admits_reserved_start(
        &self,
        turn_id: &str,
        reservation: &Arc<Mutex<TurnState>>,
    ) -> bool {
        let mut active = self.active_turn.lock().await;
        if !active
            .as_ref()
            .is_some_and(|turn| turn.matches_reservation(turn_id, reservation))
        {
            return false;
        }
        if self.shutting_down.is_cancelled() {
            *active = None;
            return false;
        }
        true
    }

    /// Called under the active-turn lock when registering a task (or a realtime transcript turn).
    pub(crate) async fn record_started_turn(
        &self,
        turn_id: &str,
        attribution: Option<codex_history::TurnAttribution>,
    ) {
        let mut state = self.state.lock().await;
        state.last_started_turn_id = Some(turn_id.to_owned());
        if let Some(attribution) = attribution {
            state.turn_attribution = Some(attribution);
        }
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "The admission lock keeps the previous turn stable while capturing its attribution."
    )]
    pub(crate) async fn reserve_pending_work_turn(
        &self,
        sub_id: &str,
    ) -> Option<(Arc<tokio::sync::Mutex<TurnState>>, TurnStartOptions)> {
        let mut active_turn = self.active_turn.lock().await;
        if self.shutting_down.is_cancelled() || active_turn.is_some() {
            return None;
        }
        let has_trigger_turn = self.input_queue.has_trigger_turn_mailbox_items().await;
        let has_durable_sleep = self.has_outstanding_durable_sleep();
        if !has_trigger_turn && !has_durable_sleep && !self.should_wake_on_agent_messages().await {
            return None;
        }
        if self.shutting_down.is_cancelled() {
            return None;
        }
        // Merge-safety anchor: pending-work options and the unopened reservation, including automatic-message origin, are captured atomically so interrupt cleanup retains its provenance after mailbox draining.
        let active_turn = active_turn.insert(ActiveTurn::reserve(sub_id.to_owned()));
        active_turn.automatic_message_origin = !has_trigger_turn && !has_durable_sleep;
        let previous_options = if has_trigger_turn {
            Default::default()
        } else {
            self.state
                .lock()
                .await
                .turn_attribution
                .as_ref()
                .map(codex_history::TurnAttribution::start_options)
                .unwrap_or_default()
        };
        Some((Arc::clone(&active_turn.turn_state), previous_options))
    }

    /// Validates a reserved wake and selects its settings before any mail is consumed.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "capture wake settings under the admission lock"
    )]
    pub(crate) async fn pending_work_turn_configuration(
        &self,
        turn_state: &Arc<tokio::sync::Mutex<TurnState>>,
    ) -> Option<SessionConfiguration> {
        // Discovery can outlive an interrupt that cancels the reservation.
        let active = self.active_turn.lock().await;
        if active
            .as_ref()
            .is_none_or(|turn| !Arc::ptr_eq(&turn.turn_state, turn_state))
        {
            return None;
        }
        let state = self.state.lock().await;
        (!self.shutting_down.is_cancelled()).then(|| state.session_configuration.clone())
    }

    // Merge-safety anchor: inspect controller envelopes without claiming them. The presence watch cannot distinguish an ordinary completion from a terminal error.
    pub(crate) async fn has_terminal_error_mailbox_items(&self) -> bool {
        self.services
            .local_agent_runtime
            .has_terminal_error_mail(self.thread_id)
            || self.input_queue.has_loaded_terminal_error_mail().await
    }

    async fn should_wake_on_agent_messages(&self) -> bool {
        // Merge-safety anchor: terminal-error mail bypasses only the global message-wake flag, not interruption, root-only, or active-turn admission.
        if (!self.features.enabled(Feature::WakeOnAgentMessages)
            && !self.has_terminal_error_mailbox_items().await)
            || self.is_interrupted()
            || !self.input_queue.has_pending_mailbox_items().await
        {
            return false;
        }

        let state = self.state.lock().await;
        let config = &state.session_configuration;
        !config.session_source.is_non_root_agent()
    }

    pub(crate) async fn route_realtime_text_input(
        self: &Arc<Self>,
        text: String,
    ) -> Result<(), &'static str> {
        let submission_id = Uuid::now_v7().to_string();
        let submission = handle(
            self,
            TurnInputRequest::user_input(vec![UserInput::Text {
                text,
                text_elements: Vec::new(),
            }])
            .on_start(TurnStartOptions {
                turn_trigger: Some("realtime".to_string()),
                ..Default::default()
            }),
            TurnInputMode::StartOrSteer,
            submission_id.clone(),
        )
        .await;
        match submission {
            Ok(TurnInputSubmission::Accepted) => {
                unreachable!("realtime user input returns a turn outcome")
            }
            Ok(TurnInputSubmission::Started { .. } | TurnInputSubmission::Steered { .. }) => {}
            Ok(TurnInputSubmission::NotSubmitted {
                reason: NotSubmittedReason::ServerDraining,
            }) => {
                return Err("Server is draining; retry the turn after reconnecting");
            }
            Ok(TurnInputSubmission::NotSubmitted { reason }) => {
                self.send_event_raw(Event {
                    id: submission_id,
                    rollout_origin: None,
                    msg: EventMsg::Error(ErrorEvent {
                        misalignment: None,
                        message: format!("failed to submit turn input: {reason:?}"),
                        codex_error_info: Some(CodexErrorInfo::BadRequest),
                    }),
                })
                .await;
            }
            Err(error) => {
                self.send_event_raw(Event {
                    id: submission_id,
                    rollout_origin: None,
                    msg: EventMsg::Error(error.to_error_event(/*message_prefix*/ None)),
                })
                .await;
            }
        }
        Ok(())
    }
}

fn map_steer_rejection(error: SteerInputError) -> CodexResult<NotSubmittedReason> {
    match error {
        SteerInputError::NoActiveTurn(_) => Ok(NotSubmittedReason::NoActiveTurn),
        SteerInputError::ExpectedTurnMismatch { expected, actual } => {
            Ok(NotSubmittedReason::ExpectedTurnMismatch { expected, actual })
        }
        SteerInputError::ActiveTurnNotSteerable { turn_kind } => {
            Ok(NotSubmittedReason::ActiveTurnNotSteerable { turn_kind })
        }
        SteerInputError::ActiveTurnOutputSchemaMismatch => {
            Ok(NotSubmittedReason::ActiveTurnOutputSchemaMismatch)
        }
        SteerInputError::UnsupportedAttachment => Err(CodexErr::InvalidRequest(
            "the receiving turn cannot use this attachment".to_string(),
        )),
        SteerInputError::EmptyInput => Ok(NotSubmittedReason::EmptyInput),
    }
}

// Merge-safety anchor: schema preflight and steering share turn_input as their canonical owner while retaining the finishing-slot and root-provenance contracts.
async fn active_turn_output_schema_mismatch(
    session: &Session,
    expected_turn_id: Option<&str>,
    required_final_output_json_schema: Option<&Value>,
) -> bool {
    let Some(required_schema) = required_final_output_json_schema else {
        return false;
    };
    let active_turn_context = {
        let active_turn = session.active_turn.lock().await;
        let Some(active_task) = active_turn.as_ref().and_then(ActiveTurn::task) else {
            return false;
        };
        if let Some(expected_turn_id) = expected_turn_id
            && active_task.turn_context.sub_id != expected_turn_id
        {
            return false;
        }
        Arc::clone(&active_task.turn_context)
    };
    active_turn_context.final_output_json_schema.as_ref() != Some(required_schema)
}

impl Session {
    /// Injects additional user input or a standalone function-call output into the active task.
    ///
    /// Reservations are not steerable: only an installed ActiveTurn task may receive input.
    #[expect(
        clippy::too_many_arguments,
        reason = "steering keeps sender evidence, routing, schema, client metadata, and input provenance explicit"
    )]
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active-turn validation, context commitment, and queue insertion must remain atomic"
    )]
    pub(crate) async fn steer_input(
        &self,
        input: &mut SubmittedTurnInput,
        sender_messages: Option<&GuardianSenderMessages>,
        additional_context: BTreeMap<String, AdditionalContextEntry>,
        expected_turn_id: Option<&str>,
        required_final_output_json_schema: Option<&Value>,
        responsesapi_client_metadata: ResponsesApiClientMetadataUpdate,
        input_metadata: UserInputMetadata,
        incoming_root_turn_id: Option<Option<String>>,
    ) -> Result<(String, String), SteerInputError> {
        let retained_input = match input {
            SubmittedTurnInput::UserInput { content, .. } => content.clone(),
            _ => Vec::new(),
        };
        loop {
            let active = self.active_turn.lock().await;
            let Some(active_turn) = active.as_ref() else {
                return Err(SteerInputError::NoActiveTurn(retained_input));
            };
            // Merge-safety anchor: terminal slots remain non-admittable until their task
            // notifies retirement, so a fresh input cannot overtake the terminal event.
            if let Some(active_task) = active_turn.finishing_task() {
                let done = active_task.subscribe_done();
                drop(active);
                done.await;
                continue;
            }
            let Some(active_task) = active_turn.installed_task() else {
                return Err(SteerInputError::NoActiveTurn(retained_input));
            };
            let active_turn_id = active_task.turn_context.sub_id.clone();
            if let Some(expected_turn_id) = expected_turn_id
                && expected_turn_id != active_turn_id
            {
                return Err(SteerInputError::ExpectedTurnMismatch {
                    expected: expected_turn_id.to_string(),
                    actual: active_turn_id,
                });
            }
            match active_task.kind {
                crate::state::TaskKind::Regular => {}
                crate::state::TaskKind::Compact => {
                    return Err(SteerInputError::ActiveTurnNotSteerable {
                        turn_kind: NonSteerableTurnKind::Compact,
                    });
                }
            }
            if matches!(input, SubmittedTurnInput::UserInput { content, .. } if content.is_empty())
            {
                return Err(SteerInputError::EmptyInput);
            }
            if let Some(required_schema) = required_final_output_json_schema
                && active_task.turn_context.final_output_json_schema.as_ref()
                    != Some(required_schema)
            {
                return Err(SteerInputError::ActiveTurnOutputSchemaMismatch);
            }
            // Merge-safety anchor: capture the installed task before releasing ActiveTurn; delivery ordering must not hold it while confirmed delivery waits for persistence. Revalidate this exact context and state before committing context or admitting input.
            let active_turn_context = Arc::clone(&active_task.turn_context);
            let turn_state = Arc::clone(&active_turn.turn_state);
            let cancellation = active_task.cancellation_token.clone();
            drop(active);
            let (turn_input, client_user_message_id) = match input {
                SubmittedTurnInput::UserInput { content, client_id } => {
                    let client_id = client_id.clone();
                    (
                        TurnInput::UserInput {
                            content: std::mem::take(content),
                            client_id: client_id.clone(),
                            metadata: super::UserInputMetadata {
                                acceptance_order: Some(self.reserve_user_input_order().await),
                                ..input_metadata
                            },
                        },
                        client_id,
                    )
                }
                SubmittedTurnInput::ResponseItem(item)
                | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem {
                    item, ..
                }) if matches!(item, ResponseItem::FunctionCallOutput { call_id: None, .. }) => (
                    pending_turn_input(
                        self,
                        input.clone(),
                        sender_messages,
                        &active_turn_id,
                        input_metadata,
                    )
                    .await,
                    None,
                ),
                _ => return Err(SteerInputError::EmptyInput),
            };
            let selection = if self
                .pending_user_message_admissions
                .is_attachment(&turn_input)
            {
                Some(
                    self.capture_step_selection(&active_turn_context, &cancellation)
                        .await,
                )
            } else {
                None
            };
            let active = self.active_turn.lock().await;
            if let Some(active_task) = active.as_ref().and_then(ActiveTurn::finishing_task) {
                let done = active_task.subscribe_done();
                drop(active);
                done.await;
                return Err(SteerInputError::NoActiveTurn(retained_input));
            }
            if !active.as_ref().is_some_and(|active_turn| {
                active_turn.installed_task().is_some_and(|task| {
                    Arc::ptr_eq(&task.turn_context, &active_turn_context)
                        && Arc::ptr_eq(&active_turn.turn_state, &turn_state)
                })
            }) {
                return Err(SteerInputError::NoActiveTurn(retained_input));
            }
            // Merge-safety anchor: a notified steer can already stop a stream or wake a wait.
            // Commit the checked selection with this input before publishing any of those effects.
            if let Some(selection) = selection {
                // A previous attachment may have been recorded before its request was sent.
                // Both must fit the same step even if the operator has since changed models.
                let selection = match active_turn_context.pending_attachment() {
                    Some(pending) => pending.selection.clone(),
                    None => match selection {
                        Ok(selection) => selection,
                        Err(_) => return Err(SteerInputError::NoActiveTurn(retained_input)),
                    },
                };
                if !self.pending_user_message_admissions.accepts_input(
                    &turn_input,
                    &active_turn_context,
                    &selection.settings.model_info,
                    &selection.environments,
                ) || !self
                    .pending_user_message_admissions
                    .bind_steer_step(&turn_input, selection)
                {
                    return Err(SteerInputError::UnsupportedAttachment);
                }
            }
            // Merge-safety anchor: reject retired or replaced tasks before merging additional context; the cache and queued fragments commit under the same ActiveTurn guard.
            let mut pending_input =
                merge_additional_context_input(self, &active_turn_context, additional_context)
                    .await;
            if active_turn_context
                .turn_metadata_state
                .root_turn_id()
                .is_none()
                && let Some(Some(incoming_root_turn_id)) = incoming_root_turn_id
            {
                active_turn_context
                    .turn_metadata_state
                    .set_root_turn_id(incoming_root_turn_id);
            }
            active_turn_context
                .turn_metadata_state
                .update_responsesapi_client_metadata(responsesapi_client_metadata);
            pending_input.push(turn_input);
            self.input_queue
                .extend_pending_input_and_notify_for_turn_state(turn_state.as_ref(), pending_input)
                .await;
            drop(active);
            if let Some(client_id) = client_user_message_id.as_deref() {
                self.pending_user_message_admissions
                    .associate_steered_by_client_id(client_id, &active_turn_context.sub_id);
            }
            return Ok((active_turn_id, active_turn_context.root_turn_id()));
        }
    }
}

async fn merge_additional_context_input(
    session: &Session,
    turn_context: &TurnContext,
    additional_context: BTreeMap<String, AdditionalContextEntry>,
) -> Vec<TurnInput> {
    let format = if session.enabled(Feature::UntrustedAsToolOutput) {
        AdditionalContextFormat::ToolOutputs
    } else {
        AdditionalContextFormat::Messages
    };
    let additional_context_input = {
        let mut state = session.state.lock().await;
        state
            .additional_context
            .merge(additional_context, format, &turn_context.session_telemetry)
    };
    additional_context_input
        .into_iter()
        .map(|item| session.annotate_client_response_item(item))
        .map(TurnInput::ResponseItem)
        .collect()
}

async fn capture_sender_user_messages(
    session: &Session,
    input: &mut SubmittedTurnInput,
) -> Option<GuardianSenderMessages> {
    let (SubmittedTurnInput::ResponseItem(item)
    | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem { item, .. })) = input
    else {
        return None;
    };
    if !matches!(item, ResponseItem::FunctionCallOutput { call_id: None, .. }) {
        return None;
    }
    Session::assign_missing_response_item_id(item);
    session
        .services
        .local_agent_runtime
        .capture_sender_user_messages(item, session.thread_id)
        .await
}

async fn pending_turn_input(
    session: &Session,
    input: SubmittedTurnInput,
    sender_messages: Option<&GuardianSenderMessages>,
    turn_id: &str,
    input_metadata: UserInputMetadata,
) -> TurnInput {
    let retain = match &input {
        SubmittedTurnInput::AnnotatedResponseItem(input) => input.annotations.retain,
        _ => false,
    };
    let mut input = match input {
        SubmittedTurnInput::UserInput { content, client_id } => TurnInput::UserInput {
            content,
            client_id,
            metadata: super::UserInputMetadata {
                acceptance_order: Some(session.reserve_user_input_order().await),
                ..input_metadata
            },
        },
        SubmittedTurnInput::ResponseItem(item)
        | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem { item, .. })
            if matches!(
                &item,
                ResponseItem::FunctionCallOutput { call_id: None, .. }
            ) =>
        {
            let metadata = if let Some(fragment) = sender_messages {
                let mut messages = SenderUserMessages {
                    receiver_turn_id: turn_id.to_owned(),
                    receiver_message_id: fragment.delivery.clone(),
                    text: fragment.render().into_text().unwrap_or_default(),
                };
                messages.bound();
                Some(CodexHarnessMetadata {
                    user_input_order: Some(session.reserve_user_input_order().await),
                    sender_user_messages: Some(Box::new(messages)),
                    ..Default::default()
                })
            } else {
                None
            };
            TurnInput::FunctionCallOutput(ResponseItemEnvelope { item, metadata })
        }
        SubmittedTurnInput::ResponseItem(item)
        | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem { item, .. }) => {
            TurnInput::ResponseItem(item.into())
        }
        SubmittedTurnInput::InterAgentCommunication(communication) => {
            TurnInput::InterAgentCommunication(communication.into())
        }
    };
    if retain
        && let TurnInput::ResponseItem(envelope) | TurnInput::FunctionCallOutput(envelope) =
            &mut input
        && matches!(envelope.item, ResponseItem::FunctionCallOutput { .. })
    {
        envelope.metadata.get_or_insert_default().client_authored = true;
    }
    input
}
