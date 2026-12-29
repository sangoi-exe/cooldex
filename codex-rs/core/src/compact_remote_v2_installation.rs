//! Materializes and installs foreground or prepared V2 compaction through a shared path.
//! A rejected or still-over-budget prepared result may fall back to one foreground request.
//! Prepared prefixes are validated by the history replacement primitive before mutation.

use super::*;
use crate::compact::build_compaction_replacement_history;
use crate::compact::wait_for_compaction_request;
use crate::compact_handoff::prepare_pre_compact_handoff;
use crate::context::world_state::split_prefix_updates;
use crate::context_manager::updates::merge_world_state_updates;
use crate::session::CompactedHistoryInstallation;
use codex_rollout_trace::CompactionCheckpointTracePayload;

#[cfg(test)]
#[path = "compact_remote_v2_installation_tests.rs"]
mod tests;

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_compaction(
    sess: &Arc<Session>,
    step_context: &Arc<StepContext>,
    replacement_step_context: &Arc<StepContext>,
    mut client_session: Option<&mut ModelClientSession>,
    world_state: &WorldState,
    compaction_metadata: CompactionTurnMetadata,
    analytics_details: &mut CompactionAnalyticsDetails,
    mut started_item: bool,
    progress: &mut CompactionProgress,
    candidate: Option<BackgroundCompactionCandidate>,
    fallback: CompactionFallback,
    cancellation_token: &CancellationToken,
) -> CodexResult<bool> {
    // Merge-safety anchor: keep the cancellable wait inside progress and analytics cleanup so the turn can preserve its initial prompt.
    let candidate = if candidate.is_none() && fallback.requires_foreground() {
        let pending =
            crate::session::async_compaction::wait_for_pending(sess, step_context, progress);
        let prepared =
            wait_for_compaction_request(compaction_metadata.phase(), cancellation_token, pending)
                .await?;
        prepared.map(|candidate| *candidate)
    } else {
        candidate
    };
    if let Some(candidate) = candidate {
        let installed = build_and_install_compaction(
            sess,
            step_context,
            replacement_step_context,
            client_session.as_deref_mut(),
            world_state,
            compaction_metadata,
            analytics_details,
            started_item,
            progress,
            Some(candidate),
            cancellation_token,
        )
        .await?;
        if installed {
            let status = crate::session::context_window::context_window_token_status(
                sess,
                &replacement_step_context.turn,
            )
            .await;
            let input_overflow = match fallback {
                CompactionFallback::BeforeInput { tokens, .. } => {
                    status.input_reaches_limit(tokens, /*already_compacted*/ true)
                }
                CompactionFallback::Foreground | CompactionFallback::Skip => false,
            };
            if !status.token_limit_reached && !input_overflow {
                return Ok(true);
            }
            // The live suffix can leave an adopted prefix over budget. Try the existing
            // foreground path once, with a new item: adoption already completed its item.
            *progress = CompactionProgress::new();
            started_item = false;
        } else if !fallback.requires_foreground() {
            return Ok(false);
        } else if !started_item {
            progress.clear(sess, &step_context.turn).await;
            *progress = CompactionProgress::new();
        }
    }
    build_and_install_compaction(
        sess,
        step_context,
        replacement_step_context,
        client_session,
        world_state,
        compaction_metadata,
        analytics_details,
        started_item,
        progress,
        /*candidate*/ None,
        cancellation_token,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn build_and_install_compaction(
    sess: &Arc<Session>,
    step_context: &Arc<StepContext>,
    replacement_step_context: &Arc<StepContext>,
    client_session: Option<&mut ModelClientSession>,
    world_state: &WorldState,
    compaction_metadata: CompactionTurnMetadata,
    analytics_details: &mut CompactionAnalyticsDetails,
    started_item: bool,
    progress: &mut CompactionProgress,
    candidate: Option<BackgroundCompactionCandidate>,
    cancellation_token: &CancellationToken,
) -> CodexResult<bool> {
    let turn_context = &step_context.turn;
    if let Some(candidate) = &candidate
        && (candidate.model_info.slug != step_context.settings.model_info.slug
            || candidate.model_info.comp_hash != step_context.settings.model_info.comp_hash)
    {
        return Ok(false);
    }
    if let Some(candidate) = &candidate {
        let history = sess.clone_history().await;
        if history.history_version() != candidate.prefix.generation
            || history.annotated_items().len() < candidate.prefix.len
            || sess.services.model_client.auth_owner_generation()
                != candidate.prefix.auth_owner_generation
        {
            return Ok(false);
        }
    }
    // Merge-safety anchor: prepare operation-local handoff at actual compaction/adoption from the admitted live source, including work appended after background capture; the installer revalidates that source and captured prefix.
    let prepared =
        prepare_pre_compact_handoff(sess, step_context, progress, cancellation_token).await?;
    let prepared_handoff = prepared.handoff;
    let needs_start = !started_item;
    let compaction_item = progress.item().clone();
    let compaction_id = compaction_item.id();
    let compaction_trace = sess.services.rollout_thread_trace.compaction_trace_context(
        turn_context.sub_id.as_str(),
        compaction_id.as_str(),
        candidate
            .as_ref()
            .map_or(turn_context.model_info().slug.as_str(), |candidate| {
                candidate.model_info.slug.as_str()
            }),
        turn_context.provider.info().name.as_str(),
    );
    if needs_start && candidate.is_none() {
        sess.emit_turn_item_started(turn_context, &compaction_item)
            .await;
    }
    // Keep the standalone session alive through installation and item completion.
    let mut standalone_session;
    let (attempt, compaction_turn_context, prefix) = if let Some(candidate) = candidate {
        let mut attempt = candidate.attempt;
        if compaction_trace.is_enabled() {
            attempt.trace_input_history =
                Some(sess.clone_history().await.raw_items().cloned().collect());
        }
        (
            attempt,
            turn_context,
            Some((
                candidate.prefix,
                candidate.model_info,
                candidate.cutoff_world_state,
            )),
        )
    } else {
        // Merge-safety anchor: switching models retries the same foreground compaction with the same frozen unsent boundary.
        // Reconsider WebSocket fallback once, never on the selected-model retry.
        let client_session = match client_session {
            Some(session) => session,
            None => {
                standalone_session = sess.services.model_client.new_session();
                &mut standalone_session
            }
        };
        client_session.begin_foreground_request();
        let frozen_history = prepared
            .history
            .into_compaction_prefix(prepared_handoff.undispatched_input_id())?;
        let captured_base = &prepared_handoff.source().base_instructions;
        let attempt = run_remote_compact_v2_attempt(
            sess,
            step_context,
            &compaction_trace,
            compaction_metadata,
            analytics_details,
            RemoteCompactV2AttemptInput::Foreground(
                client_session,
                progress,
                &frozen_history,
                captured_base,
            ),
        );
        let attempt =
            wait_for_compaction_request(compaction_metadata.phase(), cancellation_token, attempt)
                .await?;
        let (attempt, compaction_turn_context) = match attempt {
            Ok(attempt) => (attempt, turn_context),
            Err(error) => {
                let fallback_turn_context = &replacement_step_context.turn;
                if !should_retry_with_current_model(&error, turn_context, fallback_turn_context) {
                    return Err(error);
                }
                sess.set_last_known_step_context(replacement_step_context)
                    .await;
                let fallback_compaction_trace =
                    sess.services.rollout_thread_trace.compaction_trace_context(
                        fallback_turn_context.sub_id.as_str(),
                        compaction_id.as_str(),
                        fallback_turn_context.model_info().slug.as_str(),
                        fallback_turn_context.provider.info().name.as_str(),
                    );
                let fallback_result = run_remote_compact_v2_attempt(
                    sess,
                    replacement_step_context,
                    &fallback_compaction_trace,
                    compaction_metadata,
                    analytics_details,
                    RemoteCompactV2AttemptInput::Foreground(
                        client_session,
                        progress,
                        &frozen_history,
                        captured_base,
                    ),
                );
                let fallback_result = wait_for_compaction_request(
                    compaction_metadata.phase(),
                    cancellation_token,
                    fallback_result,
                )
                .await?;
                record_model_fallback(
                    &sess.services.session_telemetry,
                    turn_context.model_info().slug.as_str(),
                    fallback_turn_context.model_info().slug.as_str(),
                    compaction_metadata.reason(),
                    compaction_metadata.implementation(),
                    fallback_result.as_ref().err(),
                );
                match fallback_result {
                    Ok(attempt) => (attempt, fallback_turn_context),
                    Err(_) => return Err(error),
                }
            }
        };
        (attempt, compaction_turn_context, None)
    };
    let RemoteCompactV2Attempt {
        trace_input_history,
        prompt_input,
        prompt_input_metadata,
        compaction_output,
        compaction_response_id,
        token_usage,
    } = attempt;
    if prefix.is_none()
        && let Some(token_usage) = token_usage.as_ref()
    {
        sess.record_rollout_budget_usage(&compaction_turn_context.sub_id, token_usage)
            .await?;
        analytics_details.active_context_tokens_before = Some(token_usage.input_tokens);
    }
    let producer_hash = match &prefix {
        Some((_, model, _)) => model.comp_hash.clone(),
        None => compaction_turn_context.model_info().comp_hash.clone(),
    };
    let (compacted_history, retained_images) = build_v2_compacted_history(
        prompt_input,
        prompt_input_metadata,
        compaction_output,
        producer_hash,
        sess.features().get(),
        if sess.enabled(Feature::CompactionImageBudget) {
            RetainedImageBudget::Enabled
        } else {
            RetainedImageBudget::Disabled
        },
    );
    progress
        .report(sess, turn_context, ContextCompactionPhase::Installing)
        .await;
    // Merge-safety anchor: install V2 compaction without looking up a retired reviewer model hash.
    let (window_number, window_ids) = sess.prepare_auto_compact_window().await;
    let installed = if let Some((prefix, _, cutoff_world_state)) = prefix {
        // Merge-safety anchor: retain the cutoff for ordinary sections, but discover project instructions at adoption.
        let (initial_context, world_state_baseline, staged) = sess
            .prepare_compaction_context(
                replacement_step_context,
                &cutoff_world_state,
                window_ids,
                Some(cancellation_token),
            )
            .await?;
        let (prefix_context, initial_context) = split_prefix_updates(initial_context);
        let initial_context = merge_world_state_updates(initial_context)
            .into_iter()
            .map(ResponseItemEnvelope::new)
            .collect();
        sess.replace_compacted_history_for_task(
            cancellation_token,
            compacted_history,
            replacement_step_context.to_turn_context_item(),
            world_state_baseline,
            Some(staged),
            CompactedHistoryInstallation::Prefix {
                prefix,
                window_number,
                window_ids,
                prepared_handoff,
                prefix_context,
                initial_context,
                reset_world_state_sections: world_state
                    .full_context_excluded_section_ids()
                    .chain(cutoff_world_state.full_context_excluded_section_ids())
                    .collect(),
                compaction_response_id,
                reviewer_compaction_hash: None,
                turn_context,
                started_item: needs_start.then_some(&compaction_item),
            },
        )
        .await?
    } else {
        let (new_history, world_state_baseline, staged) = build_compaction_replacement_history(
            sess,
            replacement_step_context,
            world_state,
            window_ids,
            compacted_history,
            cancellation_token,
        )
        .await?;
        let installation = CompactedHistoryMetadata {
            message: String::new(),
            window_number,
            window_ids,
            compaction_response_id: Some(compaction_response_id),
            reviewer_compaction_hash: None,
        };
        sess.replace_compacted_history_for_task(
            cancellation_token,
            new_history,
            replacement_step_context.to_turn_context_item(),
            world_state_baseline,
            Some(staged),
            installation.with_prepared_handoff(prepared_handoff),
        )
        .await?
    };
    if !installed {
        return Ok(false);
    }
    // Rejected candidates must not supply analytics for a later foreground attempt.
    if let Some(token_usage) = token_usage {
        analytics_details.compaction_summary_tokens = Some(token_usage.output_tokens);
        analytics_details.cached_input_tokens = Some(token_usage.cached_input_tokens);
        analytics_details.cache_write_input_tokens = Some(token_usage.cache_write_input_tokens);
    }
    analytics_details.retained_image_count = Some(retained_images);
    if let Some(trace_input_history) = trace_input_history.as_deref() {
        let replacement_history = sess
            .clone_history()
            .await
            .raw_items()
            .cloned()
            .collect::<Vec<_>>();
        compaction_trace.record_installed(&CompactionCheckpointTracePayload {
            input_history: trace_input_history,
            replacement_history: &replacement_history,
        });
    }
    sess.recompute_token_usage(&replacement_step_context.turn)
        .await;
    sess.emit_turn_item_completed(compaction_turn_context, compaction_item)
        .await;
    Ok(true)
}
