// Merge-safety anchor: pre-compaction handoff synthesis remains operation-local until the shared
// installer durably binds an accepted note to the checkpoint and pending recovery.
use std::collections::HashSet;
use std::sync::Arc;

use crate::ResponseStream;
use crate::client_common::Prompt;
use crate::client_common::ResponseEvent;
use crate::compact::CompactionProgress;
use crate::compact::validate_compaction_request;
use crate::context::BaseInstructionsFragment;
use crate::context_manager::ContextManager;
use crate::responses_metadata::CodexResponsesRequestKind;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use codex_async_utils::OrCancelExt;
use codex_history::HandoffPreparation;
use codex_history::ResponseItemEnvelope;
use codex_otel::SessionTelemetry;
use codex_protocol::ResponseItemId;
use codex_protocol::config_types::ReasoningSummary as ReasoningSummaryConfig;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ReasoningEffort as ReasoningEffortConfig;
use codex_protocol::protocol::ContextCompactionPhase;
use codex_protocol::turn_input::CyberAccessProgram;
use codex_rollout_trace::InferenceTraceContext;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use tracing::field;
use tracing::trace_span;
use tracing::warn;

pub(crate) const PRE_COMPACT_HANDOFF_INSTRUCTIONS: &str = "Write a concise continuation note in the user's language and from their perspective, as a natural reminder of what they want, not a new request or a grant of authority. The operator can read this generated note. For each workstream, distinguish active objectives and unfinished work from answered questions, completed work and pauses. Preserve corrections, decisions, scoped permissions and withdrawals, limits, current state, essential real anchors and uncertainty. Distinguish proposals from decisions. Refer to coding-session-search for original human messages when exact wording or authority matters. Do not prescribe next steps, issue commands, make a checklist, invent references, dump raw messages, include private reasoning, hidden instructions or secrets, or use tools. Aim for about 1,000 visible tokens or less.";

/// Synthesis and the installation-time history projection use the same captured model settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreCompactHandoffSettings {
    pub(crate) model_info: Arc<ModelInfo>,
    reasoning_effort: Option<ReasoningEffortConfig>,
    reasoning_summary: ReasoningSummaryConfig,
    service_tier: Option<String>,
    cyber_access_program: Option<CyberAccessProgram>,
}

impl PreCompactHandoffSettings {
    pub(crate) fn from_step_context(step_context: &StepContext) -> Self {
        let settings = &step_context.settings;
        Self {
            model_info: Arc::clone(&settings.model_info.model),
            reasoning_effort: settings.reasoning_effort().cloned(),
            reasoning_summary: settings.reasoning_summary,
            service_tier: settings.service_tier.clone(),
            cyber_access_program: step_context.turn.cyber_access_program,
        }
    }
}

/// The marker identifies the actual contribution; synthesis also excludes any calls it depends on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UndispatchedBoundary {
    first_id: ResponseItemId,
    start_id: ResponseItemId,
}

impl UndispatchedBoundary {
    pub(crate) fn new(
        items: &[ResponseItemEnvelope],
        first_id: ResponseItemId,
    ) -> CodexResult<Self> {
        let start_id = crate::compact::live_start_item_id(items, &first_id)?;
        Ok(Self { first_id, start_id })
    }
}

/// The exact model-visible source captured after the compaction hook accepts an operation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreCompactHandoffInputSnapshot {
    pub(crate) undispatched: Option<UndispatchedBoundary>,
    input: Vec<ResponseItem>,
    base_instructions: BaseInstructions,
}

impl PreCompactHandoffInputSnapshot {
    pub(crate) fn new(input: Vec<ResponseItem>, base_instructions: BaseInstructions) -> Self {
        Self {
            input,
            base_instructions,
            undispatched: None,
        }
    }
}

/// Immutable source evidence retained with one operation-local preparation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreCompactHandoffSource {
    undispatched: Option<UndispatchedBoundary>,
    input: Vec<ResponseItem>,
    pub(crate) base_instructions: BaseInstructions,
    settings: PreCompactHandoffSettings,
}

impl PreCompactHandoffSource {
    pub(crate) fn input_goal_ids(&self) -> HashSet<ResponseItemId> {
        crate::context::UserGoalUpdate::message_ids(self.input.iter())
    }

    pub(crate) fn from_snapshot(
        snapshot: PreCompactHandoffInputSnapshot,
        settings: PreCompactHandoffSettings,
    ) -> Self {
        Self {
            input: snapshot.input,
            undispatched: snapshot.undispatched,
            base_instructions: snapshot.base_instructions,
            settings,
        }
    }

    /// Only appended native goal updates can extend the frozen source. None rejects the installation.
    pub(crate) async fn current_late_goal_ids(
        &self,
        sess: &Session,
    ) -> CodexResult<Option<Vec<ResponseItemId>>> {
        let (current, _) = sess
            .snapshot_pre_compact_handoff_input(&self.settings)
            .await?;
        if self.undispatched != current.undispatched
            || self.base_instructions != current.base_instructions
        {
            return Ok(None);
        }
        let Some(extension) = current.input.strip_prefix(self.input.as_slice()) else {
            return Ok(None);
        };
        Ok(extension
            .iter()
            .map(|item| {
                crate::context::UserGoalUpdate::message_text(item)?;
                item.id().cloned()
            })
            .collect())
    }

    fn synthesis_prompt(&self) -> CodexResult<Prompt> {
        // Merge-safety anchor: compare the entire admitted source, but synthesize only the recovered prefix.
        let mut input = if let Some(boundary) = &self.undispatched {
            let end =
                crate::compact::undispatched_input_index(self.input.iter(), &boundary.start_id)?;
            self.input[..end].to_vec()
        } else {
            self.input.clone()
        };
        // A declaration excluded with the live suffix cannot supply instructions to the maintenance request.
        let base_instructions = if input
            .iter()
            .any(|item| BaseInstructionsFragment::text_from_item(item).is_some())
        {
            BaseInstructions {
                text: String::new(),
                provenance: None,
            }
        } else {
            self.base_instructions.clone()
        };
        input.push(ResponseItem::Message {
            encrypted_content: None,
            status: None,
            id: None,
            role: "developer".to_string(),
            content: vec![ContentItem::InputText {
                text: PRE_COMPACT_HANDOFF_INSTRUCTIONS.to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        });
        Ok(Prompt {
            input,
            tools: Arc::default(),
            parallel_tool_calls: false,
            base_instructions,
            output_schema: None,
            output_schema_strict: true,
            max_output_tokens: None,
            cyber_access_program: self.settings.cyber_access_program,
            request_dispatched: None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreCompactHandoffFailure {
    RequestFailed,
    ContextWindowExceeded,
    UnexpectedOutput,
    EmptyOutput,
    StreamEnded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreCompactHandoffOutcome {
    Available(String),
    Unavailable(PreCompactHandoffFailure),
    NotAttempted,
}

impl PreCompactHandoffOutcome {
    fn handoff_preparation(&self) -> HandoffPreparation {
        match self {
            Self::Available(_) => HandoffPreparation::Available,
            Self::Unavailable(failure) => match failure {
                PreCompactHandoffFailure::RequestFailed => HandoffPreparation::RequestFailed,
                PreCompactHandoffFailure::ContextWindowExceeded => {
                    HandoffPreparation::ContextWindowExceeded
                }
                PreCompactHandoffFailure::UnexpectedOutput => HandoffPreparation::UnexpectedOutput,
                PreCompactHandoffFailure::EmptyOutput => HandoffPreparation::EmptyOutput,
                PreCompactHandoffFailure::StreamEnded => HandoffPreparation::StreamEnded,
            },
            Self::NotAttempted => HandoffPreparation::NotAttempted,
        }
    }
}

/// A completed pre-compaction preparation, staged by the operation until installation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreparedPreCompactHandoff {
    source: PreCompactHandoffSource,
    outcome: PreCompactHandoffOutcome,
}

impl PreparedPreCompactHandoff {
    pub(crate) fn undispatched_input_id(&self) -> Option<&ResponseItemId> {
        self.source
            .undispatched
            .as_ref()
            .map(|boundary| &boundary.first_id)
    }

    pub(crate) fn source(&self) -> &PreCompactHandoffSource {
        &self.source
    }

    pub(crate) fn handoff_preparation(&self) -> HandoffPreparation {
        self.outcome.handoff_preparation()
    }

    pub(crate) fn handoff_text(&self) -> Option<&str> {
        match &self.outcome {
            PreCompactHandoffOutcome::Available(text) => Some(text),
            PreCompactHandoffOutcome::Unavailable(_) | PreCompactHandoffOutcome::NotAttempted => {
                None
            }
        }
    }
}

/// The raw source and handoff belong to the same capture. Only the handoff goes to installation.
#[derive(Debug)]
pub(crate) struct PreparedCompactionInput {
    pub(crate) history: ContextManager,
    pub(crate) handoff: PreparedPreCompactHandoff,
}

/// Prepares one tool-free handoff without publishing its text before installation.
pub(crate) async fn prepare_pre_compact_handoff(
    sess: &Session,
    step_context: &StepContext,
    progress: &mut CompactionProgress,
    cancellation_token: &CancellationToken,
) -> CodexResult<PreparedCompactionInput> {
    if cancellation_token.is_cancelled() {
        return Err(CodexErr::TurnAborted);
    }
    let settings = PreCompactHandoffSettings::from_step_context(step_context);
    let (snapshot, history) = sess.snapshot_pre_compact_handoff_input(&settings).await?;
    if cancellation_token.is_cancelled() {
        return Err(CodexErr::TurnAborted);
    }
    let mut prepared = PreparedCompactionInput {
        history,
        handoff: PreparedPreCompactHandoff {
            source: PreCompactHandoffSource::from_snapshot(snapshot, settings),
            outcome: PreCompactHandoffOutcome::NotAttempted,
        },
    };
    if sess.live_thread().is_none() {
        return Ok(prepared);
    }

    let source = prepared.handoff.source();
    let prompt = source.synthesis_prompt()?;
    let responses_metadata = sess
        .responses_metadata(step_context, CodexResponsesRequestKind::PreCompactHandoff)
        .await;
    let admission = tokio::select! {
        biased;
        _ = cancellation_token.cancelled() => return Err(CodexErr::TurnAborted),
        result = validate_compaction_request(sess, &step_context.settings) => result,
    };
    if let Err(error) = admission {
        warn!(%error, "pre-compaction handoff synthesis refused; continuing with boundary-only recovery");
        return Ok(prepared);
    }
    if cancellation_token.is_cancelled() {
        return Err(CodexErr::TurnAborted);
    }
    progress
        .report(
            sess,
            &step_context.turn,
            ContextCompactionPhase::PreparingHandoff,
        )
        .await;
    let outcome = match synthesize_pre_compact_handoff(
        sess,
        source,
        &prompt,
        &step_context.session_telemetry,
        &responses_metadata,
        cancellation_token,
    )
    .await
    {
        Ok(Ok(text)) => PreCompactHandoffOutcome::Available(text),
        Ok(Err(failure)) => PreCompactHandoffOutcome::Unavailable(failure),
        Err(error) => boundary_outcome_from_error(error)?,
    };
    if let PreCompactHandoffOutcome::Unavailable(failure) = &outcome {
        warn!(
            handoff_failure = ?failure,
            "pre-compaction handoff synthesis unavailable; continuing with boundary-only recovery"
        );
    }
    prepared.handoff.outcome = outcome;
    Ok(prepared)
}

async fn synthesize_pre_compact_handoff(
    sess: &Session,
    source: &PreCompactHandoffSource,
    prompt: &Prompt,
    session_telemetry: &SessionTelemetry,
    responses_metadata: &crate::CodexResponsesMetadata,
    cancellation_token: &CancellationToken,
) -> CodexResult<Result<String, PreCompactHandoffFailure>> {
    let mut client_session = sess.services.model_client.new_maintenance_session();
    let stream = match client_session
        .stream(
            prompt,
            &source.settings.model_info,
            session_telemetry,
            source.settings.reasoning_effort.clone(),
            source.settings.reasoning_summary,
            source.settings.service_tier.clone(),
            responses_metadata,
            &InferenceTraceContext::disabled(),
        )
        .or_cancel(cancellation_token)
        .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => return boundary_result_from_error(error),
        Err(_) => return Err(CodexErr::TurnAborted),
    };
    let response_span = trace_span!(
        "pre_compact_handoff_synthesis",
        model = %source.settings.model_info.slug,
        otel.name = field::Empty,
        tool_name = field::Empty,
        from = field::Empty,
        gen_ai.usage.input_tokens = field::Empty,
        gen_ai.usage.cache_read.input_tokens = field::Empty,
        gen_ai.usage.cache_write.input_tokens = field::Empty,
        gen_ai.usage.output_tokens = field::Empty,
        codex.usage.reasoning_output_tokens = field::Empty,
        codex.usage.total_tokens = field::Empty,
    );
    collect_handoff_response(stream, cancellation_token, |event| {
        session_telemetry.record_responses(&response_span, event);
    })
    .await
}

fn boundary_result_from_error(
    error: CodexErr,
) -> CodexResult<Result<String, PreCompactHandoffFailure>> {
    boundary_outcome_from_error(error).map(|outcome| match outcome {
        PreCompactHandoffOutcome::Unavailable(failure) => Err(failure),
        PreCompactHandoffOutcome::Available(_) | PreCompactHandoffOutcome::NotAttempted => {
            unreachable!("request failures can only produce boundary-only degradation")
        }
    })
}

fn boundary_outcome_from_error(error: CodexErr) -> CodexResult<PreCompactHandoffOutcome> {
    let failure = match error.details() {
        CodexErrorDetails::TurnAborted | CodexErrorDetails::Interrupted => return Err(error),
        CodexErrorDetails::ContextWindowExceeded => PreCompactHandoffFailure::ContextWindowExceeded,
        _ => PreCompactHandoffFailure::RequestFailed,
    };
    Ok(PreCompactHandoffOutcome::Unavailable(failure))
}

async fn collect_handoff_response<F>(
    mut stream: ResponseStream,
    cancellation_token: &CancellationToken,
    mut observe: F,
) -> CodexResult<Result<String, PreCompactHandoffFailure>>
where
    F: FnMut(&ResponseEvent),
{
    let mut collector = HandoffOutputCollector::default();
    loop {
        let event = match stream.next().or_cancel(cancellation_token).await {
            Ok(event) => event,
            Err(_) => return Err(CodexErr::TurnAborted),
        };
        let event = match event {
            Some(Ok(event)) => event,
            Some(Err(error)) => return boundary_result_from_error(error),
            None => return Ok(Err(PreCompactHandoffFailure::StreamEnded)),
        };
        observe(&event);
        match collector.observe(event) {
            Ok(Some(text)) => return Ok(Ok(text)),
            Ok(None) => {}
            Err(failure) => return Ok(Err(failure)),
        }
    }
}

#[derive(Default)]
struct HandoffOutputCollector {
    text: String,
}

impl HandoffOutputCollector {
    fn observe(
        &mut self,
        event: ResponseEvent,
    ) -> Result<Option<String>, PreCompactHandoffFailure> {
        match event {
            ResponseEvent::OutputItemAdded(item) => {
                if is_reasoning_item(&item) {
                    return Ok(None);
                }
                if !is_assistant_text_item(&item) {
                    return Err(PreCompactHandoffFailure::UnexpectedOutput);
                }
                Ok(None)
            }
            ResponseEvent::OutputItemDone(item) => {
                if is_reasoning_item(&item) {
                    return Ok(None);
                }
                if !is_assistant_text_item(&item) {
                    return Err(PreCompactHandoffFailure::UnexpectedOutput);
                }
                let ResponseItem::Message { content, .. } = item else {
                    unreachable!("assistant text items are messages")
                };
                for content_item in content {
                    let ContentItem::OutputText { text, .. } = content_item else {
                        return Err(PreCompactHandoffFailure::UnexpectedOutput);
                    };
                    self.text.push_str(&text);
                }
                Ok(None)
            }
            ResponseEvent::ToolCallInputDelta { .. } => {
                Err(PreCompactHandoffFailure::UnexpectedOutput)
            }
            ResponseEvent::Completed {
                interrupted: true, ..
            } => Err(PreCompactHandoffFailure::StreamEnded),
            ResponseEvent::Completed {
                interrupted: false, ..
            } => {
                if self.text.trim().is_empty() {
                    return Err(PreCompactHandoffFailure::EmptyOutput);
                }
                Ok(Some(std::mem::take(&mut self.text)))
            }
            _ => Ok(None),
        }
    }
}

fn is_reasoning_item(item: &ResponseItem) -> bool {
    matches!(item, ResponseItem::Reasoning { .. })
}

fn is_assistant_text_item(item: &ResponseItem) -> bool {
    matches!(item,
        ResponseItem::Message { role, content, .. }
            if role == "assistant"
                && content.iter().all(|content| matches!(content, ContentItem::OutputText { .. }))
    )
}

#[cfg(test)]
#[path = "compact_handoff_tests.rs"]
mod tests;
