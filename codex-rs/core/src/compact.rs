use std::sync::Arc;
use std::time::Instant;

use crate::Prompt;
use crate::agents_md_manager::StagedAgentsMd;
use crate::client::ModelClientSession;
use crate::client_common::ResponseEvent;
use crate::compact_handoff::PreparedCompactionInput;
use crate::compact_handoff::PreparedPreCompactHandoff;
use crate::compact_handoff::prepare_pre_compact_handoff;
use crate::context::BaseInstructionsFragment;
use crate::context::CompactionSummary;
use crate::context::ContextualUserFragment;
use crate::context::world_state::WorldState;
use crate::context::world_state::WorldStateSnapshot;
use crate::context::world_state::split_prefix_updates;
use crate::context_manager::updates::merge_world_state_updates;
use crate::hook_runtime::PostCompactHookOutcome;
use crate::hook_runtime::PreCompactHookOutcome;
use crate::hook_runtime::run_post_compact_hooks;
use crate::hook_runtime::run_pre_compact_hooks;
use crate::responses_metadata::CodexResponsesMetadata;
use crate::responses_metadata::CompactionTurnMetadata;
use crate::session::RequestEffortUsage;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::step_settings::ResolvedStepSettings;
use crate::session::step_settings::validate_live_approval_review;
use crate::session::turn::get_last_assistant_message_from_turn;
use crate::session::turn_context::TurnContext;
use crate::state::AutoCompactWindowIds;
use codex_analytics::CodexCompactionEvent;
use codex_analytics::CompactionImplementation;
use codex_analytics::CompactionPhase;
use codex_analytics::CompactionReason;
use codex_analytics::CompactionStatus;
use codex_analytics::CompactionStrategy;
use codex_analytics::CompactionTrigger;
use codex_analytics::now_unix_seconds;
use codex_async_utils::OrCancelExt;
use codex_context_fragments::AnnotatedContent;
use codex_context_fragments::set_annotated_content;
use codex_context_fragments::truncate_annotated_text;
use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_http_client::RetryAfter;
use codex_protocol::ResponseItemId;
use codex_protocol::ResponseUsageMetadata;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::items::ContextCompactionItem;
use codex_protocol::items::TurnItem;
use codex_protocol::models::AgentMessageInputContent;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::ContextCompactionPhase;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::user_input::UserInput;
use codex_rollout_trace::InferenceTraceContext;
use codex_utils_output_truncation::approx_token_count;
use futures::prelude::*;
use tokio_util::sync::CancellationToken;
use tracing::error;

pub use codex_prompts::SUMMARIZATION_PROMPT;
pub use codex_prompts::SUMMARY_PREFIX;
const COMPACT_USER_MESSAGE_MAX_TOKENS: usize = 20_000;

// Merge-safety anchor: close the prefix over tool occurrences while their native source metadata is still available.
pub(crate) fn compaction_cut(
    items: &[ResponseItemEnvelope],
    first_id: &ResponseItemId,
) -> CodexResult<usize> {
    let index = undispatched_input_index(items.iter().map(|entry| &entry.item), first_id)?;
    Ok(crate::tool_batch::dependency_safe_cut(items, index))
}

/// Normalization and recovery can move the cut. Carry its stable item ID, not a raw offset.
pub(crate) fn live_start_item_id(
    items: &[ResponseItemEnvelope],
    first_id: &ResponseItemId,
) -> CodexResult<ResponseItemId> {
    let start = compaction_cut(items, first_id)?;
    items[start].id().cloned().ok_or_else(|| {
        CodexErr::Fatal("undispatched input dependency has no stable item ID".into())
    })
}

pub(crate) fn undispatched_input_index<'a>(
    items: impl Iterator<Item = &'a ResponseItem>,
    id: &ResponseItemId,
) -> CodexResult<usize> {
    let mut matches = items.enumerate().filter(|(_, item)| item.id() == Some(id));
    match (matches.next(), matches.next()) {
        (Some((index, _)), None) => Ok(index),
        _ => Err(CodexErr::Fatal(
            "undispatched input has no unique compaction boundary".into(),
        )),
    }
}

// Merge-safety anchor: transient foreground phases share the canonical item identity, and clearing an abandoned phase never fabricates a durable item lifecycle.
/// The canonical item and transient visibility for one foreground compaction attempt.
pub(crate) struct CompactionProgress {
    item: TurnItem,
    visible: bool,
}

impl CompactionProgress {
    pub(crate) fn new() -> Self {
        Self {
            item: TurnItem::ContextCompaction(ContextCompactionItem::new()),
            visible: false,
        }
    }

    pub(crate) fn item(&self) -> &TurnItem {
        &self.item
    }

    pub(crate) async fn report(
        &mut self,
        sess: &Session,
        turn_context: &TurnContext,
        phase: ContextCompactionPhase,
    ) {
        self.visible = true;
        sess.send_event(
            turn_context,
            EventMsg::ContextCompactionProgress {
                item_id: self.item.id(),
                phase,
            },
        )
        .await;
    }

    pub(crate) async fn clear(&mut self, sess: &Session, turn_context: &TurnContext) {
        if self.visible {
            self.visible = false;
            sess.send_event(
                turn_context,
                EventMsg::ContextCompactionProgress {
                    item_id: self.item.id(),
                    phase: ContextCompactionPhase::Cleared,
                },
            )
            .await;
        }
    }
}

// Merge-safety anchor: each compaction request checks current requirements against its captured model and reviewer without changing the request's settings.
pub(crate) async fn validate_compaction_request(
    sess: &Session,
    settings: &ResolvedStepSettings,
) -> CodexResult<()> {
    let current_config = sess.get_config().await;
    validate_live_approval_review(
        current_config.config_layer_stack.requirements(),
        &settings.model_info.slug,
        settings.approvals_reviewer(),
    )
    .map_err(|error| CodexErr::InvalidRequest(error.to_string()))
}

/// Thread-local policy that preserves inherited context without changing model or skill budgets.
/// Insert into `StartThreadOptions::thread_extension_init` to disable automatic compaction.
pub struct AutoCompactionDisabled;

// Merge-safety anchor: prepared auto-compaction reserves recovery/durability before persistence while the completed response supplies upstream provenance.
/// Metadata for a new compaction checkpoint, kept separate from its replacement history.
///
/// The shared installer assigns missing item IDs before constructing the persisted `CompactedItem` so that live and persisted histories use the same IDs.
pub(crate) struct CompactedHistoryMetadata {
    pub(crate) message: String,
    pub(crate) window_number: u64,
    pub(crate) window_ids: AutoCompactWindowIds,
    pub(crate) compaction_response_id: Option<String>,
    pub(crate) reviewer_compaction_hash: Option<String>,
}

impl CompactedHistoryMetadata {
    pub(crate) fn with_prepared_handoff(
        self,
        prepared_handoff: PreparedPreCompactHandoff,
    ) -> crate::session::CompactedHistoryInstallation<'static> {
        crate::session::CompactedHistoryInstallation::Complete {
            metadata: self,
            prepared_handoff: Some(prepared_handoff),
        }
    }
}

// Merge-safety anchor: rendered replacement context keeps its captured snapshot and reserved window identity paired through durable installation.
/// Renders the window prefix and ordinary context with their comparison baseline.
pub(crate) async fn build_compaction_replacement_history<'a>(
    sess: &'a Session,
    step_context: &StepContext,
    world_state: &WorldState,
    window_ids: AutoCompactWindowIds,
    compacted_history: Vec<ResponseItemEnvelope>,
    cancellation_token: &CancellationToken,
) -> CodexResult<(
    Vec<ResponseItemEnvelope>,
    WorldStateSnapshot,
    StagedAgentsMd<'a>,
)> {
    let (updates, snapshot, staged) = sess
        .prepare_compaction_context(
            step_context,
            world_state,
            window_ids,
            Some(cancellation_token),
        )
        .await?;
    let (prefix, context) = split_prefix_updates(updates);
    let context = merge_world_state_updates(context);
    Ok((
        assemble_compaction_history(compacted_history, prefix, context),
        snapshot,
        staged,
    ))
}

fn assemble_compaction_history(
    compacted_history: Vec<ResponseItemEnvelope>,
    prefix: Vec<ResponseItem>,
    context: Vec<ResponseItem>,
) -> Vec<ResponseItemEnvelope> {
    let history = insert_initial_context_before_last_real_user_or_summary(
        compacted_history,
        context.into_iter().map(ResponseItemEnvelope::new).collect(),
    );
    prefix
        .into_iter()
        .map(ResponseItemEnvelope::new)
        .chain(history)
        .collect()
}

// Merge-safety anchor: pre-turn request waits must yield to prompt preservation before forced teardown. Never race durable installation against cancellation.
pub(crate) async fn wait_for_compaction_request<T: Send>(
    phase: CompactionPhase,
    cancellation_token: &CancellationToken,
    request: impl Future<Output = T> + Send,
) -> CodexResult<T> {
    if matches!(phase, CompactionPhase::PreTurn) {
        request
            .or_cancel(cancellation_token)
            .await
            .map_err(CodexErr::from)
    } else {
        Ok(request.await)
    }
}

pub(crate) async fn run_inline_auto_compact_task(
    sess: Arc<Session>,
    step_context: Arc<StepContext>,
    replacement_step_context: Arc<StepContext>,
    world_state: Arc<WorldState>,
    reason: CompactionReason,
    phase: CompactionPhase,
    cancellation_token: &CancellationToken,
) -> CodexResult<()> {
    let turn_context = Arc::clone(&step_context.turn);
    let prompt = turn_context
        .config
        .compact_prompt
        .as_deref()
        .unwrap_or(SUMMARIZATION_PROMPT)
        .to_string();
    let input = vec![UserInput::Text {
        text: prompt,
        // Compaction prompt is synthesized; no UI element ranges to preserve.
        text_elements: Vec::new(),
    }];

    run_compact_task_inner(
        sess,
        step_context,
        replacement_step_context,
        input,
        world_state,
        CompactionTurnMetadata::new(
            CompactionTrigger::Auto,
            reason,
            CompactionImplementation::Responses,
            phase,
        ),
        cancellation_token,
    )
    .await?;
    Ok(())
}

pub(crate) async fn run_compact_task(
    sess: Arc<Session>,
    step_context: Arc<StepContext>,
    world_state: Arc<WorldState>,
    input: Vec<UserInput>,
    cancellation_token: &CancellationToken,
) -> CodexResult<()> {
    run_compact_task_inner(
        sess,
        Arc::clone(&step_context),
        step_context,
        input,
        world_state,
        CompactionTurnMetadata::new(
            CompactionTrigger::Manual,
            CompactionReason::UserRequested,
            CompactionImplementation::Responses,
            CompactionPhase::StandaloneTurn,
        ),
        cancellation_token,
    )
    .await?;
    Ok(())
}

async fn run_compact_task_inner(
    sess: Arc<Session>,
    step_context: Arc<StepContext>,
    replacement_step_context: Arc<StepContext>,
    input: Vec<UserInput>,
    world_state: Arc<WorldState>,
    compaction_metadata: CompactionTurnMetadata,
    cancellation_token: &CancellationToken,
) -> CodexResult<()> {
    let turn_context = Arc::clone(&step_context.turn);
    let trigger = compaction_metadata.trigger();
    let reason = compaction_metadata.reason();
    let phase = compaction_metadata.phase();
    let attempt = CompactionAnalyticsAttempt::begin(
        sess.as_ref(),
        turn_context.as_ref(),
        trigger,
        reason,
        CompactionImplementation::Responses,
        phase,
    )
    .await;
    let pre_compact_outcome = run_pre_compact_hooks(&sess, &turn_context, trigger).await;
    match pre_compact_outcome {
        PreCompactHookOutcome::Continue => {}
        PreCompactHookOutcome::Stopped => {
            let error = CodexErr::TurnAborted;
            attempt
                .track(
                    sess.as_ref(),
                    CompactionStatus::Interrupted,
                    Some(&error),
                    CompactionAnalyticsDetails::default(),
                )
                .await;
            return Err(error);
        }
    }
    let mut progress = CompactionProgress::new();
    let prepared = match prepare_pre_compact_handoff(
        &sess,
        step_context.as_ref(),
        &mut progress,
        cancellation_token,
    )
    .await
    {
        Ok(handoff) => handoff,
        Err(error) => {
            progress.clear(&sess, &turn_context).await;
            return Err(error);
        }
    };
    let result = run_compact_task_inner_impl(
        Arc::clone(&sess),
        step_context,
        replacement_step_context,
        input,
        world_state,
        compaction_metadata,
        prepared,
        &mut progress,
        cancellation_token,
    )
    .await;
    if result.is_err() {
        progress.clear(&sess, &turn_context).await;
    }
    let status = compaction_status_from_result(&result);
    let codex_error = result.as_ref().err();
    if result.is_ok() {
        let post_compact_outcome = run_post_compact_hooks(&sess, &turn_context, trigger).await;
        if let PostCompactHookOutcome::Stopped = post_compact_outcome {
            attempt
                .track(
                    sess.as_ref(),
                    status,
                    codex_error,
                    CompactionAnalyticsDetails::default(),
                )
                .await;
            return Err(CodexErr::TurnAborted);
        }
    }
    attempt
        .track(
            sess.as_ref(),
            status,
            codex_error,
            CompactionAnalyticsDetails::default(),
        )
        .await;
    if let Err(err) = &result
        && !matches!(phase, CompactionPhase::PostTurn)
        && !matches!(
            err.details(),
            CodexErrorDetails::Interrupted | CodexErrorDetails::TurnAborted
        )
    {
        sess.track_turn_codex_error(turn_context.as_ref(), err);
        // Pre-turn failures are reported after preserving the incoming prompt.
        if !matches!(phase, CompactionPhase::PreTurn) {
            let event = EventMsg::Error(err.to_error_event(/*message_prefix*/ None));
            sess.send_event(&turn_context, event).await;
        }
    }
    result.map(|_| ())
}

#[expect(
    clippy::too_many_arguments,
    reason = "local compaction keeps frozen source, replacement context, prepared handoff, and cancellation ownership explicit"
)]
async fn run_compact_task_inner_impl(
    sess: Arc<Session>,
    step_context: Arc<StepContext>,
    replacement_step_context: Arc<StepContext>,
    input: Vec<UserInput>,
    world_state: Arc<WorldState>,
    compaction_metadata: CompactionTurnMetadata,
    prepared: PreparedCompactionInput,
    progress: &mut CompactionProgress,
    cancellation_token: &CancellationToken,
) -> CodexResult<String> {
    let turn_context = &step_context.turn;
    sess.emit_turn_item_started(turn_context, progress.item())
        .await;
    let initial_input_for_turn: ResponseInputItem = ResponseInputItem::from(input);

    let frozen_history = prepared
        .history
        .into_compaction_prefix(prepared.handoff.undispatched_input_id())?;
    let mut history = frozen_history.clone();
    history.record_items(
        &[initial_input_for_turn.into()],
        step_context.settings.model_info.truncation_policy.into(),
    );
    let mut fallback_instructions = prepared.handoff.source().base_instructions.clone();
    if let Some(text) = history
        .raw_items()
        .find_map(BaseInstructionsFragment::text_from_item)
    {
        fallback_instructions.text = text.to_owned();
    } else if history.has_tool_declarations() {
        // An incremental window has no recorded base item when its instructions are empty.
        fallback_instructions.text.clear();
    }

    let max_retries = turn_context.provider.info().stream_max_retries();
    let mut retries = 0;
    // Merge-safety anchor: local summarization reuses one operation-local maintenance session across retries without consuming or publishing the normal turn's transport state.
    let mut client_session = sess.services.model_client.new_maintenance_session();
    let compaction_response = loop {
        // Merge-safety anchor: the compaction step can select a different model, and projection must not alter retained history.
        let mut turn_input = history
            .clone()
            .for_prompt(
                &step_context.settings.model_info.input_modalities,
                sess.services.image_store.as_ref(),
            )
            .await;
        sess.services
            .executed_tool_calls
            .attach_to_compaction_prompt(&mut turn_input);
        let turn_input_len = turn_input.len();
        let base_instructions = if turn_input
            .iter()
            .any(|item| BaseInstructionsFragment::text_from_item(item).is_some())
        {
            BaseInstructions {
                text: String::new(),
                provenance: None,
            }
        } else {
            fallback_instructions.clone()
        };
        let prompt = Prompt {
            input: turn_input,
            base_instructions,
            cyber_access_program: turn_context.cyber_access_program,
            ..Default::default()
        };
        let responses_metadata = sess
            .compaction_responses_metadata(turn_context.as_ref(), compaction_metadata)
            .await;
        let request = drain_to_completed(
            &sess,
            step_context.as_ref(),
            &mut client_session,
            &responses_metadata,
            &prompt,
            progress,
        );
        let attempt_result =
            wait_for_compaction_request(compaction_metadata.phase(), cancellation_token, request)
                .await?;

        match attempt_result {
            Ok(response) => {
                break response;
            }
            Err(e) if matches!(e.details(), CodexErrorDetails::ContextWindowExceeded) => {
                if turn_input_len > 1 {
                    // Trim from the beginning to preserve cache (prefix-based) and keep recent messages intact.
                    error!(
                        "Context window exceeded while compacting; removing oldest history item. Error: {e}"
                    );
                    history.remove_first_item();
                    retries = 0;
                    continue;
                }
                sess.set_total_tokens_full(&step_context).await;
                return Err(e);
            }
            Err(e) if retries < max_retries => {
                retries += 1;
                let Some(delay) = e.retry_delay(retries) else {
                    return Err(e);
                };
                let retry_after = e.retry_after();
                sess.notify_stream_error(
                    turn_context.as_ref(),
                    format!("Reconnecting... {retries}/{max_retries}"),
                    e,
                )
                .await;
                let retry_at = retry_after
                    .map(RetryAfter::deadline)
                    .unwrap_or_else(|| tokio::time::Instant::now() + delay);
                wait_for_compaction_request(
                    compaction_metadata.phase(),
                    cancellation_token,
                    tokio::time::sleep_until(retry_at),
                )
                .await?;
            }
            Err(e) => return Err(e),
        }
    };

    // Merge-safety anchor: local compaction keeps failed-attempt output private, publishes successful non-post-turn originals through the native recorder before their response-completed event, and installs replacement history only through the durable handoff/recovery boundary.
    if !matches!(compaction_metadata.phase(), CompactionPhase::PostTurn) {
        for item in &compaction_response.items {
            sess.record_annotated_conversation_items(
                turn_context.as_ref(),
                &step_context.settings.model_info,
                vec![ResponseItemEnvelope {
                    item: item.clone(),
                    metadata: Some(CodexHarnessMetadata {
                        compaction_output: true,
                        ..Default::default()
                    }),
                }],
            )
            .await;
        }
    }
    sess.record_observed_response_completed(
        turn_context.as_ref(),
        &compaction_response.response_id,
        compaction_response.token_usage.as_ref(),
        compaction_response.usage_metadata.as_ref(),
    )
    .await;
    sess.update_token_usage_info(
        turn_context.as_ref(),
        compaction_response.token_usage.as_ref(),
        compaction_response.includes_reasoning,
    )
    .await?;

    let history_items = frozen_history.annotated_items();
    let summary_suffix = if matches!(compaction_metadata.phase(), CompactionPhase::PostTurn) {
        get_last_assistant_message_from_turn(compaction_response.items.iter())
            .filter(|summary| !summary.trim().is_empty())
            .ok_or_else(|| {
                CodexErr::Stream(
                    "Post-turn compaction completed without an assistant summary".to_string(),
                )
            })?
    } else {
        get_last_assistant_message_from_turn(compaction_response.items.iter()).unwrap_or_default()
    };
    let summary_text = format!("{SUMMARY_PREFIX}\n{summary_suffix}");
    let user_messages = collect_annotated_user_messages(history_items);

    let mut new_history = build_compacted_history(Vec::new(), &user_messages, &summary_text);
    if let Some(summary_item) = new_history.last_mut() {
        // This replacement history skips `record_conversation_items`; only the appended summary
        // belongs to this compaction turn.
        summary_item.set_turn_id_if_missing(&turn_context.sub_id);
    }
    progress
        .report(&sess, turn_context, ContextCompactionPhase::Installing)
        .await;
    let (window_number, window_ids) = sess.prepare_auto_compact_window().await;

    let (new_history, world_state_baseline, staged) = build_compaction_replacement_history(
        sess.as_ref(),
        &replacement_step_context,
        &world_state,
        window_ids,
        new_history,
        cancellation_token,
    )
    .await?;
    sess.replace_compacted_history_for_task(
        cancellation_token,
        new_history,
        replacement_step_context.to_turn_context_item(),
        world_state_baseline,
        Some(staged),
        CompactedHistoryMetadata {
            message: summary_text,
            window_number,
            window_ids,
            compaction_response_id: Some(compaction_response.response_id),
            reviewer_compaction_hash: None,
        }
        .with_prepared_handoff(prepared.handoff),
    )
    .await?;
    sess.recompute_token_usage(&replacement_step_context.turn)
        .await;

    sess.emit_turn_item_completed(turn_context, progress.item().clone())
        .await;
    Ok(summary_suffix)
}

pub(crate) struct CompactionAnalyticsAttempt {
    thread_id: String,
    turn_id: String,
    trigger: CompactionTrigger,
    reason: CompactionReason,
    implementation: CompactionImplementation,
    phase: CompactionPhase,
    active_context_tokens_before: i64,
    started_at: u64,
    start_instant: Instant,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct CompactionAnalyticsDetails {
    pub(crate) active_context_tokens_before: Option<i64>,
    pub(crate) retained_image_count: Option<usize>,
    pub(crate) compaction_summary_tokens: Option<i64>,
    pub(crate) cached_input_tokens: Option<i64>,
    pub(crate) cache_write_input_tokens: Option<i64>,
}

impl CompactionAnalyticsAttempt {
    pub(crate) async fn begin(
        sess: &Session,
        turn_context: &TurnContext,
        trigger: CompactionTrigger,
        reason: CompactionReason,
        implementation: CompactionImplementation,
        phase: CompactionPhase,
    ) -> Self {
        let active_context_tokens_before = sess.get_total_token_usage().await;
        Self {
            thread_id: sess.thread_id.to_string(),
            turn_id: turn_context.sub_id.clone(),
            trigger,
            reason,
            implementation,
            phase,
            active_context_tokens_before,
            started_at: now_unix_seconds(),
            start_instant: Instant::now(),
        }
    }

    pub(crate) async fn track(
        self,
        sess: &Session,
        status: CompactionStatus,
        codex_error: Option<&CodexErr>,
        details: CompactionAnalyticsDetails,
    ) {
        let CompactionAnalyticsDetails {
            active_context_tokens_before,
            retained_image_count,
            compaction_summary_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
        } = details;
        let active_context_tokens_before =
            active_context_tokens_before.unwrap_or(self.active_context_tokens_before);
        let active_context_tokens_after = sess.get_total_token_usage().await;
        sess.services
            .analytics_events_client
            .track_compaction(CodexCompactionEvent {
                thread_id: self.thread_id,
                turn_id: self.turn_id,
                trigger: self.trigger,
                reason: self.reason,
                implementation: self.implementation,
                phase: self.phase,
                strategy: CompactionStrategy::Memento,
                status,
                codex_error_kind: codex_error.map(Into::into),
                codex_error_http_status_code: codex_error
                    .and_then(CodexErr::http_status_code_value),
                usage_limit_window_minutes: codex_error.and_then(|error| match error.details() {
                    CodexErrorDetails::UsageLimitReached(error) => error.limit_window_minutes,
                    _ => None,
                }),
                active_context_tokens_before,
                active_context_tokens_after,
                retained_image_count,
                compaction_summary_tokens,
                cached_input_tokens,
                cache_write_input_tokens,
                started_at: self.started_at,
                completed_at: now_unix_seconds(),
                duration_ms: Some(
                    u64::try_from(self.start_instant.elapsed().as_millis()).unwrap_or(u64::MAX),
                ),
            });
    }
}

pub(crate) fn compaction_status_from_result<T>(result: &CodexResult<T>) -> CompactionStatus {
    match result {
        Ok(_) => CompactionStatus::Completed,
        Err(err)
            if matches!(
                err.details(),
                CodexErrorDetails::Interrupted | CodexErrorDetails::TurnAborted
            ) =>
        {
            CompactionStatus::Interrupted
        }
        Err(_) => CompactionStatus::Failed,
    }
}

pub fn content_items_to_text(content: &[ContentItem]) -> Option<String> {
    let mut pieces = Vec::new();
    for item in content {
        match item {
            ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => {
                if !text.is_empty() {
                    pieces.push(text.as_str());
                }
            }
            ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } => {}
        }
    }
    if pieces.is_empty() {
        None
    } else {
        Some(pieces.join("\n"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompactedUserMessage<'a> {
    // Flattened text is only for budgeting and recognizing summaries. The
    // output is built from original parts, never reconstructed from this text.
    // Borrow from the history snapshot until selected output is materialized.
    message: String,
    original: &'a ResponseItem,
    harness_metadata: Option<&'a CodexHarnessMetadata>,
}

#[cfg(test)]
pub(crate) fn collect_user_messages(items: &[ResponseItem]) -> Vec<CompactedUserMessage<'_>> {
    items
        .iter()
        .filter_map(|item| compacted_user_message(item, /*harness_metadata*/ None))
        .collect()
}

pub(crate) fn collect_annotated_user_messages(
    items: &[ResponseItemEnvelope],
) -> Vec<CompactedUserMessage<'_>> {
    items
        .iter()
        .filter_map(|envelope| compacted_user_message(&envelope.item, envelope.metadata.as_ref()))
        .collect()
}

fn compacted_user_message<'a>(
    item: &'a ResponseItem,
    harness_metadata: Option<&'a CodexHarnessMetadata>,
) -> Option<CompactedUserMessage<'a>> {
    let Some(TurnItem::UserMessage(user)) = crate::event_mapping::parse_turn_item(item) else {
        return None;
    };
    let message = user.message();
    if is_summary_message(&message) {
        return None;
    }
    Some(CompactedUserMessage {
        message,
        original: item,
        harness_metadata,
    })
}

pub(crate) fn is_summary_message(message: &str) -> bool {
    message.starts_with(format!("{SUMMARY_PREFIX}\n").as_str())
}

fn is_assistant_generated_history(item: &ResponseItemEnvelope) -> bool {
    match &item.item {
        ResponseItem::Message { role, .. } => role == "assistant",
        ResponseItem::AgentMessage { .. } => true,
        _ => false,
    }
}

pub(crate) fn is_real_user_or_agent_message(item: &ResponseItem) -> bool {
    if let ResponseItem::AgentMessage { content, .. } = item {
        return !matches!(
            content.first(),
            Some(AgentMessageInputContent::InputText { text })
                if text.starts_with("Message Type: FINAL_ANSWER\n")
        );
    }
    matches!(item, ResponseItem::Message { role, .. } if role == "user")
        && matches!(
            crate::event_mapping::parse_turn_item(item),
            Some(TurnItem::UserMessage(user)) if !is_summary_message(&user.message())
        )
}

/// Inserts canonical initial context into compacted replacement history at the
/// model-expected boundary.
///
/// Placement rules:
/// - Prefer immediately before the last real user, agent message, or retained standalone output.
/// - If no real user messages remain, insert before the compaction summary so
///   the summary stays last.
/// - If there are no user messages, insert before the last compaction item so
///   that item remains last (remote compaction may return only compaction items).
/// - If there are no user messages or compaction items, append the context.
/// - Move the context to index zero whenever assistant-generated history would
///   otherwise precede it.
pub(crate) fn insert_initial_context_before_last_real_user_or_summary(
    mut compacted_history: Vec<ResponseItemEnvelope>,
    initial_context: Vec<ResponseItemEnvelope>,
) -> Vec<ResponseItemEnvelope> {
    let mut last_user_or_summary_index = None;
    let mut last_real_user_index = None;
    for (i, item) in compacted_history.iter().enumerate().rev() {
        if crate::compact_retained_tool_outputs::is_retained_tool_output(item)
            || is_real_user_or_agent_message(&item.item)
        {
            last_real_user_index = Some(i);
            break;
        }
        // Compaction summaries are encoded as user messages, so track both:
        // the last real user message (preferred insertion point) and the last
        // user-message-like item (fallback summary insertion point).
        if matches!(
            crate::event_mapping::parse_turn_item(&item.item),
            Some(TurnItem::UserMessage(_))
        ) {
            last_user_or_summary_index.get_or_insert(i);
        }
    }
    let last_compaction_index = compacted_history
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, item)| {
            matches!(
                &item.item,
                ResponseItem::Compaction { .. } | ResponseItem::ContextCompaction { .. }
            )
            .then_some(i)
        });
    let mut insertion_index = last_real_user_index
        .or(last_user_or_summary_index)
        .or(last_compaction_index);

    if insertion_index.is_none() && compacted_history.iter().any(is_assistant_generated_history) {
        insertion_index = Some(0);
    }
    if insertion_index.is_some_and(|index| {
        compacted_history[..index]
            .iter()
            .any(is_assistant_generated_history)
    }) {
        insertion_index = Some(0);
    }

    // Re-inject canonical context from the current session since we stripped it
    // from the pre-compaction history. Prefer placing it before the last real
    // user message; if there is no real user message left, place it before the
    // summary or compaction item so the compaction item remains last.
    if let Some(insertion_index) = insertion_index {
        compacted_history.splice(insertion_index..insertion_index, initial_context);
    } else {
        compacted_history.extend(initial_context);
    }

    compacted_history
}

pub(crate) fn build_compacted_history(
    initial_context: Vec<ResponseItemEnvelope>,
    user_messages: &[CompactedUserMessage<'_>],
    summary_text: &str,
) -> Vec<ResponseItemEnvelope> {
    build_compacted_history_with_limit(
        initial_context,
        user_messages,
        summary_text,
        COMPACT_USER_MESSAGE_MAX_TOKENS,
    )
}

fn build_compacted_history_with_limit(
    mut history: Vec<ResponseItemEnvelope>,
    user_messages: &[CompactedUserMessage<'_>],
    summary_text: &str,
    max_tokens: usize,
) -> Vec<ResponseItemEnvelope> {
    let mut selected_messages = Vec::new();
    if max_tokens > 0 {
        let mut remaining = max_tokens;
        for message in user_messages.iter().rev() {
            if remaining == 0 {
                break;
            }
            let tokens = approx_token_count(&message.message);
            let ResponseItem::Message {
                id,
                content,
                internal_chat_message_metadata_passthrough,
                ..
            } = message.original
            else {
                continue;
            };
            let mut harness_metadata = message.harness_metadata.cloned();
            let preserve_content = tokens <= remaining
                && content
                    .iter()
                    .all(|part| matches!(part, ContentItem::InputText { .. }));
            let mut item = ResponseItem::Message {
                status: None,
                encrypted_content: None,
                id: id.clone(),
                role: "user".to_owned(),
                content: if preserve_content {
                    content.clone()
                } else {
                    Vec::new()
                },
                phase: None,
                internal_chat_message_metadata_passthrough:
                    internal_chat_message_metadata_passthrough.clone(),
            };
            if !preserve_content {
                // Select text and its annotations by the same source index.
                // Do not clone discarded images/audio or infer their text's source.
                let metadata = internal_chat_message_metadata_passthrough.as_ref();
                let mut parts: Vec<_> = crate::event_mapping::user_input_parts(content)
                    .filter_map(|(index, part)| {
                        let ContentItem::InputText { text } = part else {
                            return None;
                        };
                        let kind = metadata
                            .and_then(|metadata| metadata.content_item_kinds.as_ref())
                            .and_then(|kinds| kinds.get(index))
                            .cloned()
                            .unwrap_or_else(|| ContentItemKind("unknown".to_string()));
                        let source = metadata
                            .and_then(|metadata| metadata.content_item_metadata.as_ref())
                            .and_then(|sources| sources.get(index))
                            .cloned()
                            .unwrap_or_default();
                        Some(AnnotatedContent::text(text, kind, source))
                    })
                    .collect();
                if parts.is_empty() {
                    // Preserve the existing empty-text fallback for media-only input.
                    parts.push(AnnotatedContent::new(
                        ContentItem::InputText {
                            text: String::new(),
                        },
                        ContentItemKind("unknown".to_string()),
                    ));
                }
                set_annotated_content(&mut item, truncate_annotated_text(parts, remaining));
            }
            if tokens > remaining
                && let Some(metadata) = &mut harness_metadata
            {
                metadata.mark_retained_sources_incomplete();
            }
            selected_messages.push(ResponseItemEnvelope {
                item,
                metadata: harness_metadata,
            });
            if tokens > remaining {
                break;
            }
            remaining = remaining.saturating_sub(tokens);
        }
        selected_messages.reverse();
    }
    history.extend(selected_messages);

    let summary_text = if summary_text.is_empty() {
        "(no summary available)".to_string()
    } else {
        summary_text.to_string()
    };

    history.push(ResponseItemEnvelope {
        item: ContextualUserFragment::into(CompactionSummary::new(summary_text)),
        metadata: Some(CodexHarnessMetadata {
            compaction_output: true,
            ..Default::default()
        }),
    });

    history
}

struct CompactionResponse {
    response_id: String,
    items: Vec<ResponseItem>,
    token_usage: Option<TokenUsage>,
    usage_metadata: Option<ResponseUsageMetadata>,
    includes_reasoning: bool,
}

async fn drain_to_completed(
    sess: &Session,
    step_context: &StepContext,
    client_session: &mut ModelClientSession,
    responses_metadata: &CodexResponsesMetadata,
    prompt: &Prompt,
    progress: &mut CompactionProgress,
) -> CodexResult<CompactionResponse> {
    let turn_context = step_context.turn.as_ref();
    let mut includes_reasoning = step_context.settings.model_info.use_responses_lite;
    let effort = sess
        .reasoning_effort_for_request(&step_context.settings, RequestEffortUsage::Compaction)
        .await;
    validate_compaction_request(sess, &step_context.settings).await?;
    progress
        .report(sess, turn_context, ContextCompactionPhase::Compacting)
        .await;
    let mut stream = client_session
        .stream(
            prompt,
            &step_context.settings.model_info,
            &step_context.session_telemetry,
            effort,
            step_context.settings.reasoning_summary,
            step_context.settings.service_tier.clone(),
            responses_metadata,
            // Rollout tracing currently models remote compaction only; local compaction streams
            // are left untraced until the reducer has a first-class local compaction lifecycle.
            &InferenceTraceContext::disabled(),
        )
        .await?;
    let mut items = Vec::new();
    loop {
        let maybe_event = stream.next().await;
        let Some(event) = maybe_event else {
            return Err(CodexErr::Stream(
                "stream closed before response.completed".into(),
            ));
        };
        match event {
            // Buffer output until its response completes successfully.
            Ok(ResponseEvent::OutputItemDone(item)) => {
                items.push(item);
            }
            Ok(ResponseEvent::ServerReasoningIncluded(included)) => {
                includes_reasoning = included;
            }
            Ok(ResponseEvent::RateLimits(snapshot)) => {
                sess.update_rate_limits(turn_context, snapshot).await;
            }
            Ok(ResponseEvent::Completed {
                response_id,
                token_usage,
                usage_metadata,
                ..
            }) => {
                return Ok(CompactionResponse {
                    response_id,
                    items,
                    token_usage,
                    usage_metadata,
                    includes_reasoning,
                });
            }
            Ok(_) => continue,
            Err(e) => {
                if let CodexErrorDetails::ResponseIncomplete(incomplete) = e.details() {
                    sess.record_incomplete_response_usage(
                        turn_context,
                        &turn_context.initial_settings,
                        incomplete,
                    )
                    .await;
                    sess.send_token_count_event(turn_context).await;
                }
                return Err(e);
            }
        }
    }
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
