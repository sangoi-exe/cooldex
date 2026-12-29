use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use crate::client::ModelClientSession;
use crate::client_common::MappedResponseEvent;
use crate::client_common::Prompt;
use crate::client_common::ResponseEvent;
use crate::client_common::ResponseStream;
use crate::compact::AutoCompactionDisabled;
use crate::compact::run_inline_auto_compact_task;
use crate::compact_remote_v2::BackgroundCompactionCandidate;
use crate::compact_remote_v2::CompactionFallback;
use crate::compact_remote_v2::run_inline_remote_auto_compact_task as run_inline_remote_auto_compact_task_v2;
use crate::connectors;
use crate::context::ContextualUserFragment;
use crate::context::UserVerificationNotice;
use crate::cyber_access_program;
use crate::environment_selection::TurnEnvironmentSnapshot;
use crate::feedback_tags;
use crate::hook_environment_executor::with_environment_hooks;
use crate::hook_runtime::HookRuntimeOutcome;
use crate::hook_runtime::drain_async_hook_results;
use crate::hook_runtime::hooks_for_model_request;
use crate::hook_runtime::inspect_pending_input;
use crate::hook_runtime::legacy_notify_input_messages;
use crate::hook_runtime::record_additional_contexts;
use crate::hook_runtime::record_pending_input;
use crate::hook_runtime::reject_pending_input;
use crate::hook_runtime::run_legacy_after_agent_hook;
use crate::hook_runtime::run_model_request_hooks;
use crate::hook_runtime::run_pending_session_start_hooks;
use crate::hook_runtime::run_turn_stop_hooks;
use crate::mcp_skill_dependencies::maybe_prompt_and_install_mcp_dependencies;
use crate::mentions::build_connector_slug_counts;
use crate::mentions::collect_explicit_app_ids;
use crate::mentions::collect_explicit_plugin_mentions;
use crate::mentions::collect_tool_mentions_from_messages;
use crate::plugins::build_plugin_injections;
use crate::responses_metadata::CodexResponsesMetadata;
use crate::responses_metadata::CodexResponsesRequestKind;
use crate::responses_retry::ResponsesStreamRetryState;
use crate::responses_retry::handle_sampling_stream_error;
use crate::session::PreviousTurnSettings;
use crate::session::TurnInput;
use crate::session::daemon_recovery::RecordedTurnInput;
use crate::session::human_steer::StartedItems;
use crate::session::input_queue::SamplingInput;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::step_context::StepSelection;
use crate::session::step_settings::validate_live_approval_review;
use crate::session::turn_context::TurnContext;
use crate::skills::emit_explicit_skill_invocations;
use crate::state::PostCompactRecoveryIdentity;
use crate::stream_events_utils::HandleOutputCtx;
use crate::stream_events_utils::InFlightFuture;
use crate::stream_events_utils::ToolDispatch;
use crate::stream_events_utils::TurnItemContributorPolicy;
use crate::stream_events_utils::handle_non_tool_response_item;
use crate::stream_events_utils::handle_output_item_done;
use crate::stream_events_utils::last_assistant_message_from_item;
use crate::stream_events_utils::mark_thread_memory_mode_polluted_if_external_context;
use crate::stream_events_utils::raw_assistant_output_text_from_item;
use crate::tasks::emit_compact_metric;
use crate::tools::ToolRouter;
use crate::tools::context::SharedTurnDiffTracker;
use crate::tools::parallel::ToolCallRuntime;
use crate::tools::router::ToolSuggestCandidates;
use crate::tools::router::ToolSuggestPresentation;
use crate::tools::router::record_registration_metrics;
use crate::tools::spec_plan::build_tool_router;
use crate::tools::spec_plan::tool_suggest_enabled;
use crate::turn_diff_tracker::TurnDiffTracker;
use crate::turn_timing::record_turn_ttft_metric;
use crate::util::error_or_panic;
use codex_analytics::AppInvocation;
use codex_analytics::CompactionPhase;
use codex_analytics::CompactionReason;
use codex_analytics::InvocationType;
use codex_analytics::TurnResolvedConfigFact;
use codex_analytics::build_track_events_context;
use codex_async_utils::OrCancelExt;
use codex_connectors::AppToolPolicyEvaluator;
use codex_core_plugins::RecommendedPluginCandidatesInput;
use codex_extension_api::ExtensionData;
use codex_extension_api::TurnInputContext;
use codex_extension_api::TurnInputEnvironment;
use codex_features::Feature;
use codex_file_system::FindUpErrorPolicy;
use codex_file_system::find_nearest_ancestor_with_markers;
use codex_hooks::ModelRequestHookEvent::PostModelRequest;
use codex_hooks::ModelRequestHookEvent::PreModelRequest;
use codex_hooks::ModelRequestStatus;
use codex_login::CodexAuth;
use codex_model_provider::RemoteCompactionSupport;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::items::TurnItem;
use codex_protocol::items::build_hook_prompt_message;
use codex_protocol::models::AudioReference;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::MessagePhase;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AgentMessageContentDeltaEvent;
use codex_protocol::protocol::AgentReasoningSectionBreakEvent;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::ErrorEvent;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HookEventName;
use codex_protocol::protocol::HookExecutionMode;
use codex_protocol::protocol::InternalSessionSource;
use codex_protocol::protocol::ReasoningContentDeltaEvent;
use codex_protocol::protocol::ReasoningRawContentDeltaEvent;
use codex_protocol::protocol::SafetyBufferingEvent;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::protocol::TurnDiffEvent;
use codex_protocol::protocol::WarningEvent;
use codex_protocol::user_input::UserInput;
use codex_skills::ToolMentionKind;
use codex_skills::app_id_from_path;
use codex_skills::build_skill_name_counts;
use codex_skills::collect_explicit_skill_mentions;
use codex_skills::tool_kind_for_path;
use codex_skills_extension::HostSkillPrompts;
use codex_skills_extension::InjectedHostSkillPrompts;
use codex_skills_extension::validate_required_skills;
use codex_thread_store::PersistContext;
use codex_tools::DiscoverableTool;
use codex_tools::filter_request_plugin_install_discoverable_tools_for_client;
use codex_utils_output_truncation::approx_tokens_from_byte_count;
use codex_utils_path_uri::PathUri;
use codex_utils_stream_parser::AssistantTextChunk;
use codex_utils_stream_parser::AssistantTextStreamParser;
use futures::prelude::*;
use futures::stream::FuturesOrdered;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use tracing::error;
use tracing::field;
use tracing::info;
use tracing::instrument;
use tracing::trace;
use tracing::trace_span;
use tracing::warn;

const POST_SAMPLING_TOKEN_ESTIMATE_TARGET: &str = "codex_core::post_sampling_token_estimate";

/// Explicit MCP startup requirements retained across restarts within one user turn.
#[derive(Default)]
pub(crate) struct McpStartupRequirements {
    required_servers: Vec<String>,
    required_plugins: HashSet<String>,
}

/// Takes initial turn input and runs a loop where, at each sampling request,
/// the model replies with either:
///
/// - requested function calls
/// - an assistant message
///
/// While it is possible for the model to return multiple of these items in a
/// single sampling request, in practice, we generally one item per sampling request:
///
/// - If the model requests a function call, we execute it and send the output
///   back to the model in the next sampling request.
/// - If the model sends only an assistant message, we record it in the
///   conversation history and consider the turn complete.
///
pub(crate) async fn run_turn(
    sess: Arc<Session>,
    turn_context: Arc<TurnContext>,
    initial_input: Option<Vec<TurnInput>>,
    mcp_startup_requirements: &mut McpStartupRequirements,
    previous_answer: Option<String>,
    prewarmed_client_session: Option<ModelClientSession>,
    cancellation_token: CancellationToken,
) -> CodexResult<Option<String>> {
    // Merge-safety anchor: an empty initial batch can be recovery or automatic work.
    // Only a reopened task has a prior result and late input to check before preparation.
    let reopening = initial_input.is_none();
    if reopening && !prepare_continuation(&sess, &turn_context).await? {
        return Ok(previous_answer);
    }
    let mut input = initial_input.unwrap_or_default();
    if input.iter().any(turn_input_has_uploaded_audio_file) {
        let result = record_unsampled_inputs(
            &sess,
            &turn_context,
            (input, None),
            PersistContext::TurnStart,
        )
        .await;
        return match result {
            Err(err) => Err(err),
            Ok(_) => Err(uploaded_audio_disabled_error()),
        };
    }
    // Merge-safety anchor: reject the whole attachment, including its caption, before
    // estimating input tokens or resolving skill, plugin and MCP dependencies.
    let attachment_step =
        select_attachment_step(&sess, &turn_context, &mut input, &cancellation_token).await?;
    if attachment_step.is_some() && user_input_items(&input).next().is_none() {
        // The context cache already merged passive fragments. Keep them for the next
        // valid prompt without treating them as the refused opener.
        record_unsampled_inputs(
            &sess,
            &turn_context,
            (input, None),
            PersistContext::TurnStart,
        )
        .await?;
        return Ok(None);
    }
    let auto_compaction_enabled = sess
        .services
        .thread_extension_data
        .get::<AutoCompactionDisabled>()
        .is_none();
    let auto_summarization_enabled =
        auto_compaction_enabled && !turn_context.config.features.enabled(Feature::TokenBudget);
    // Record results from hooks that finished after the previous turn before this turn's user prompt.
    drain_async_hook_results(&sess, &turn_context, /*before_user_prompt*/ true).await;

    let mut client_session =
        prewarmed_client_session.unwrap_or_else(|| sess.services.model_client.new_session());
    // Reserve only borrowed user text. Attachments and pending input stay outside the summary.
    let pending_tokens = if auto_summarization_enabled {
        let text_bytes = user_input_items(&input)
            .filter_map(|item| match item {
                UserInput::Text { text, .. } => Some(text.len()),
                _ => None,
            })
            .sum();
        i64::try_from(approx_tokens_from_byte_count(text_bytes)).unwrap_or(i64::MAX)
    } else {
        // Token-budget resets discard history and must use recorded usage alone.
        0
    };
    if auto_compaction_enabled
        && let Err(err) = run_pre_sampling_compact(
            &sess,
            &turn_context,
            &mut client_session,
            &cancellation_token,
            pending_tokens,
        )
        .await
    {
        // Compaction runs before the new input is recorded, so preserve it on every failure.
        let _ = record_unsampled_inputs(
            &sess,
            &turn_context,
            (input, None),
            PersistContext::Standard,
        )
        .await;
        if matches!(err.details(), CodexErrorDetails::TurnAborted) {
            return Err(err);
        }
        if matches!(err.details(), CodexErrorDetails::ToolCollision(_)) {
            return Err(err);
        }
        let error = err.to_codex_protocol_error();
        sess.emit_turn_error_lifecycle(turn_context.as_ref(), error.clone(), err.details())
            .await;
        // Publish the failure only after prompt hooks finish, so clients cannot react to
        // an error by steering follow-up input into a turn still preserving its prompt.
        let message_prefix = match turn_context.provider.capabilities().remote_compaction {
            RemoteCompactionSupport::V2 => Some("Error running remote compact task".to_string()),
            RemoteCompactionSupport::Unsupported => None,
        };
        sess.send_event(
            turn_context.as_ref(),
            EventMsg::Error(err.to_error_event(message_prefix)),
        )
        .await;
        error!("Failed to run pre-sampling compact");
        return Ok(None);
    }

    let user_input = turn_user_input(&input);
    let allow_plugin_mentions =
        !crate::guardian::is_basic_session_source(&turn_context.session_source);
    let McpStartupRequirements {
        required_servers,
        required_plugins,
    } = mcp_startup_requirements;
    if allow_plugin_mentions {
        required_plugins.extend(crate::plugins::collect_explicit_plugin_ids(&user_input));
    }
    let (input_required_servers, mentioned_plugins) =
        match required_mcp_servers_for_input(&sess, turn_context.as_ref(), &user_input)
            .or_cancel(&cancellation_token)
            .await
        {
            Ok(requirements) => requirements,
            Err(err) => {
                let _ = record_unsampled_inputs(
                    &sess,
                    &turn_context,
                    (input, None),
                    PersistContext::Standard,
                )
                .await;
                return Err(err.into());
            }
        };

    required_servers.extend(input_required_servers);
    required_servers.sort_unstable();
    required_servers.dedup();

    // run_turn owns the step used to seed context and make the first sampling request.
    let first_step_context = match sess
        .capture_step_context_with_required_mcp_servers(
            Arc::clone(&turn_context),
            &cancellation_token,
            attachment_step.clone(),
            required_servers,
            required_plugins,
        )
        .await
    {
        Ok(step_context) => step_context,
        Err(err) if matches!(err.details(), CodexErrorDetails::TurnAborted) => {
            let _ = record_unsampled_inputs(
                &sess,
                &turn_context,
                (input, None),
                PersistContext::Standard,
            )
            .await;
            return Err(err);
        }
        Err(err) => return Err(err),
    };
    // Record initial context while preparing diff display roots.
    let (record_context, display_roots) = tokio::join!(
        sess.record_context_updates_and_set_reference_context_item(first_step_context.as_ref()),
        async {
            // Guardian must not wait for remote Git discovery just to display diff paths.
            if crate::guardian::is_basic_session_source(&turn_context.session_source)
                || first_step_context
                    .turn
                    .config
                    .features
                    .enabled(Feature::CwdRelativeTurnDiffs)
            {
                first_step_context
                    .environments
                    .turn_environments()
                    .map(|environment| {
                        (
                            environment.selection().environment_id,
                            environment.cwd().clone(),
                        )
                    })
                    .collect()
            } else {
                turn_diff_display_roots(first_step_context.as_ref()).await
            }
        },
    );
    let mut world_state = record_context?;

    let Some((injection_items, explicitly_enabled_connectors)) = build_skills_and_plugins(
        &sess,
        first_step_context.as_ref(),
        &user_input,
        &mentioned_plugins,
        &cancellation_token,
    )
    .await
    else {
        return Ok(None);
    };

    if run_pending_session_start_hooks(&sess, &turn_context).await {
        return Ok(None);
    }
    let mut can_drain_pending_input = input.is_empty();
    if run_hooks_and_record_inputs(
        &sess,
        &turn_context,
        &first_step_context.settings.model_info,
        (&input, None),
        PersistContext::TurnStart,
        attachment_step,
    )
    .await?
    .blocked_only
    {
        return Ok(None);
    }
    if !input.is_empty() {
        sess.input_queue
            .accept_start_opener(&sess.active_turn, &turn_context)
            .await;
    }

    // Only speculate after hooks accept the turn, using its finalized tools and permissions.
    {
        let mut state = sess.state.lock().await;
        if state.shell_snapshot_prewarm.is_none() {
            state.shell_snapshot_prewarm =
                sess.prewarm_shell_snapshots(first_step_context.as_ref());
        }
    }

    sess.merge_connector_selection(explicitly_enabled_connectors.clone())
        .await;
    sess.set_previous_turn_settings(Some(PreviousTurnSettings {
        model: turn_context.model_info().slug.clone(),
        cyber_access_program: turn_context.cyber_access_program,
        comp_hash: turn_context.model_info().comp_hash.clone(),
        realtime_active: Some(turn_context.realtime_active),
    }))
    .await;
    for response_item in injection_items {
        sess.record_continuation_items(
            &turn_context,
            &first_step_context.settings.model_info,
            vec![codex_history::ResponseItemEnvelope::new(response_item)],
        )
        .await;
    }

    if super::async_compaction::enabled(&turn_context) {
        let token_status = super::context_window::context_window_token_status(
            sess.as_ref(),
            turn_context.as_ref(),
        )
        .await;
        super::async_compaction::maybe_start(
            &sess,
            &first_step_context,
            &world_state,
            CompactionPhase::PreTurn,
            &cancellation_token,
            &token_status,
            client_session.turn_state_with_auth_owner(),
        )
        .await;
    }
    track_turn_resolved_config_analytics(&sess, &first_step_context, &input).await;

    let mut last_agent_message: Option<String> = None;
    let mut stop_hook_active = false;
    // Although from the perspective of codex.rs, TurnDiffTracker has the lifecycle of a Task which contains
    // many turns, from the perspective of the user, it is a single turn.
    let turn_diff_tracker = Arc::new(tokio::sync::Mutex::new(
        TurnDiffTracker::with_environment_display_roots(display_roots),
    ));

    // `ModelClientSession` is turn-scoped and caches WebSocket + sticky routing state, so we reuse
    // one instance across retries within this turn.
    // Pending input is drained into history before building the next model request.
    // However, we defer that drain until after sampling in two cases:
    // 1. At the start of a turn, so the fresh turn input in `input` gets sampled first.
    // 2. After auto-compact, while a model/tool continuation is pending and no human input is queued.

    let mut next_step_context = Some(first_step_context);
    let mut compacted_input = None;
    loop {
        // Note that pending_input would be something like a message the user
        // submitted through the UI while the model was running. Though the UI
        // may support this, the model might not.
        let (pending_input, approved_prompt) = if can_drain_pending_input {
            sess.input_queue
                .take_for_sampling(&sess.active_turn, &turn_context)
                .await?
        } else {
            (Vec::new(), None)
        };

        let pending_user_input = if pending_input.is_empty() {
            Vec::new()
        } else {
            let model = turn_context.capture_current_model_info();
            let recorded = run_hooks_and_record_inputs(
                &sess,
                &turn_context,
                &model,
                (&pending_input, approved_prompt),
                PersistContext::SteeredUserInput,
                None,
            )
            .await?;
            // Merge-safety anchor: a first drain with no opener is already admitted
            // automatic or recovery work. A rejected steer cannot cancel that work.
            recorded.steered_content
        };

        // Input and turn-start injections are recorded before recovery can continue this turn.
        turn_context.extension_data.insert(RecordedTurnInput);
        let window_id = sess.current_window_id().await;
        super::rollout_budget::maybe_record_reminder(
            sess.as_ref(),
            turn_context.as_ref(),
            &window_id,
        )
        .await;

        // Capture once so context, advertised tools, and tool calls share one request view.
        let step_context = match next_step_context.take() {
            Some(step_context) if pending_input.is_empty() => step_context,
            Some(_) | None => {
                if !pending_input.is_empty() {
                    if allow_plugin_mentions {
                        required_plugins.extend(crate::plugins::collect_explicit_plugin_ids(
                            &pending_user_input,
                        ));
                    }
                    let (pending_required_servers, _) = required_mcp_servers_for_input(
                        &sess,
                        turn_context.as_ref(),
                        &pending_user_input,
                    )
                    .or_cancel(&cancellation_token)
                    .await?;
                    required_servers.extend(pending_required_servers);
                    required_servers.sort_unstable();
                    required_servers.dedup();
                }
                sess.capture_step_context_with_required_mcp_servers(
                    Arc::clone(&turn_context),
                    &cancellation_token,
                    sess.attachment_selection(&turn_context).await,
                    required_servers,
                    required_plugins,
                )
                .await?
            }
        };
        let sampling_request_result: CodexResult<_> = async {
            super::time_reminder::maybe_record_current_time_reminder(
                sess.as_ref(),
                turn_context.as_ref(),
                &window_id,
            )
            .await?;

            world_state = sess
                .record_step_world_state_if_changed(step_context.as_ref())
                .await?;

            // Isolated Guardian reviewers deliberately have no skill catalog.
            if !crate::guardian::is_basic_session_source(&turn_context.session_source) {
                validate_required_skills(
                    &step_context.extension_data,
                    step_context.environments.required_skills(),
                )
                .map_err(CodexErr::Fatal)?;
            }

            // Keep the override after accepted input so history truncation removes them together.
            sess.record_reasoning_effort_override(step_context.as_ref())
                .await;

            // Construct the input that we will send to the model.
            let sampling_request_input = sess
                .sampling_input_snapshot(&step_context)
                .instrument(trace_span!("run_turn.prepare_sampling_request_input"))
                .await?;

            run_sampling_request(
                Arc::clone(&sess),
                Arc::clone(&step_context),
                Arc::clone(&turn_diff_tracker),
                &mut client_session,
                sampling_request_input,
                cancellation_token.child_token(),
            )
            .await
        }
        .await;
        match sampling_request_result {
            Ok(SamplingOutcome::CompactBeforeDispatch(id)) => {
                // Merge-safety anchor: a smaller consuming model can require a new
                // window before the first send. Another summary cannot shrink the
                // same protected suffix if it still exceeds the rebuilt window.
                if !auto_compaction_enabled || compacted_input.as_ref() == Some(&id) {
                    sess.set_total_tokens_full(&step_context).await;
                    return Err(CodexErr::ContextWindowExceeded);
                }
                if let Err(err) = run_auto_compact(
                    &sess,
                    Arc::clone(&step_context),
                    Arc::clone(&step_context),
                    &mut client_session,
                    CompactionReason::ContextLimit,
                    CompactionPhase::MidTurn,
                    None,
                    CompactionFallback::Foreground,
                    &cancellation_token,
                )
                .await
                {
                    return finish_failed_mid_turn_compaction(&sess, &turn_context, err).await;
                }
                compacted_input = Some(id);
                if run_pending_session_start_hooks(&sess, &turn_context).await {
                    return Ok(None);
                }
                // Maintenance did not consume the opener. Its first ordinary request still precedes mail.
                continue;
            }
            Ok(SamplingOutcome::Finished(sampling_request_output, notify_messages)) => {
                let SamplingRequestResult {
                    continuation,
                    last_agent_message: sampling_request_last_agent_message,
                } = sampling_request_output;
                let mandatory_follow_up = continuation != SamplingContinuation::InspectPending;
                let model_needs_follow_up = continuation == SamplingContinuation::Independent;
                if mandatory_follow_up {
                    sess.input_queue
                        .accept_mailbox_delivery_for_current_turn(
                            &sess.active_turn,
                            &turn_context.sub_id,
                        )
                        .await;
                }
                can_drain_pending_input = true;
                // Process async hooks only after sampling and its tools have finished.
                drain_async_hook_results(&sess, &turn_context, /*before_user_prompt*/ false).await;
                let (has_pending_input, token_status) = async {
                    let has_pending_input = if mandatory_follow_up {
                        sess.input_queue.has_pending_input(&sess.active_turn).await
                    } else {
                        prepare_continuation(&sess, &turn_context).await?
                    };
                    let token_status = super::context_window::context_window_token_status(
                        sess.as_ref(),
                        turn_context.as_ref(),
                    )
                    .await;
                    CodexResult::Ok((has_pending_input, token_status))
                }
                .instrument(trace_span!("run_turn.collect_post_sampling_state"))
                .await?;
                let needs_follow_up = mandatory_follow_up || has_pending_input;
                let token_limit_reached = token_status.token_limit_reached;

                super::async_compaction::maybe_start(
                    &sess,
                    &step_context,
                    &world_state,
                    if needs_follow_up {
                        CompactionPhase::MidTurn
                    } else {
                        CompactionPhase::PostTurn
                    },
                    &cancellation_token,
                    &token_status,
                    client_session.turn_state_with_auth_owner(),
                )
                .await;

                trace!(
                    turn_id = %turn_context.sub_id,
                    total_usage_tokens = token_status.active_context_tokens,
                    auto_compact_scope_tokens = token_status.auto_compact_scope_tokens,
                    auto_compact_scope_limit = ?token_status.auto_compact_scope_limit,
                    auto_compact_limit_scope = ?turn_context.config.model_auto_compact_token_limit_scope,
                    auto_compact_window_prefill_tokens = ?token_status.auto_compact_window_prefill_tokens,
                    full_context_window_limit = ?token_status.full_context_window_limit,
                    full_context_window_limit_reached = token_status.full_context_window_limit_reached,
                    token_limit_reached,
                    model_needs_follow_up,
                    ?continuation,
                    has_pending_input,
                    needs_follow_up,
                    "post sampling token usage"
                );
                if tracing::event_enabled!(
                    target: POST_SAMPLING_TOKEN_ESTIMATE_TARGET,
                    tracing::Level::TRACE,
                    turn_id,
                    estimated_token_count,
                    message
                ) {
                    let estimated_token_count =
                        sess.get_estimated_token_count(turn_context.as_ref()).await;
                    trace!(
                        target: POST_SAMPLING_TOKEN_ESTIMATE_TARGET,
                        turn_id = %turn_context.sub_id,
                        estimated_token_count = ?estimated_token_count,
                        "post sampling token estimate"
                    );
                }

                let candidate = if needs_follow_up {
                    super::async_compaction::take_ready(&sess, &turn_context).await
                } else {
                    None
                };
                let reset_requested = auto_compaction_enabled
                    && needs_follow_up
                    && sess.take_new_context_window_request().await;
                let should_roll_over = auto_compaction_enabled
                    && needs_follow_up
                    && (reset_requested || token_limit_reached || candidate.is_some());
                if auto_compaction_enabled {
                    let allow_auto_compact_fallback = !should_roll_over && !token_limit_reached;
                    super::token_budget::maybe_record(
                        sess.as_ref(),
                        turn_context.as_ref(),
                        token_status.base_window_tokens_remaining,
                        allow_auto_compact_fallback,
                    )
                    .await;
                }

                // as long as compaction works well in getting us way below the token limit, we shouldn't worry about being in an infinite loop.
                if should_roll_over {
                    let compacted = run_auto_compact(
                        &sess,
                        Arc::clone(&step_context),
                        Arc::clone(&step_context),
                        &mut client_session,
                        CompactionReason::ContextLimit,
                        CompactionPhase::MidTurn,
                        candidate,
                        if token_limit_reached || reset_requested {
                            CompactionFallback::Foreground
                        } else {
                            CompactionFallback::Skip
                        },
                        &cancellation_token,
                    )
                    .await;
                    match compacted {
                        Ok(true) => {
                            compacted_input = sess.state.lock().await.undispatched_input.first_id();
                            if run_pending_session_start_hooks(&sess, &turn_context).await {
                                return Ok(None);
                            }
                            // Merge-safety anchor: only independent work may run ahead of mail.
                            // A mailbox cutoff needs the queued input on this first ordinary request.
                            can_drain_pending_input = !model_needs_follow_up
                                || step_context
                                    .preempt
                                    .as_ref()
                                    .is_some_and(CancellationToken::is_cancelled)
                                || sess
                                    .input_queue
                                    .has_pending_human_input(
                                        &sess.active_turn,
                                        &turn_context.sub_id,
                                    )
                                    .await;
                            continue;
                        }
                        Ok(false) => {}
                        Err(err) => {
                            return finish_failed_mid_turn_compaction(&sess, &turn_context, err)
                                .await;
                        }
                    }
                }

                if !needs_follow_up {
                    last_agent_message = sampling_request_last_agent_message;
                    let stop_outcome = run_turn_stop_hooks(
                        &sess,
                        &step_context,
                        stop_hook_active,
                        last_agent_message.clone(),
                    )
                    .await;
                    if matches!(
                        turn_context.session_source,
                        SessionSource::Internal(InternalSessionSource::MemoryConsolidation)
                    ) && (stop_outcome.should_block || stop_outcome.should_stop)
                    {
                        // Do not feed managed rejections back into an unattended memory loop.
                        return Err(CodexErr::InvalidRequest(
                            "Memory consolidation was rejected by a Stop hook.".to_string(),
                        ));
                    }
                    if stop_outcome.should_block {
                        if let Some(hook_prompt_message) =
                            build_hook_prompt_message(&stop_outcome.continuation_fragments)
                        {
                            sess.record_response_item_and_emit_turn_item(
                                &turn_context,
                                &step_context.settings.model_info,
                                hook_prompt_message,
                            )
                            .await;
                            sess.input_queue
                                .accept_mailbox_delivery_for_current_turn(
                                    &sess.active_turn,
                                    &turn_context.sub_id,
                                )
                                .await;
                            stop_hook_active = true;
                            continue;
                        } else {
                            sess.send_event(
                                &turn_context,
                                EventMsg::Warning(WarningEvent {
                                    message: "Stop hook requested continuation without a prompt; ignoring the block.".to_string(),
                                }),
                            )
                            .await;
                        }
                    }
                    if stop_outcome.should_stop {
                        break;
                    }
                    if run_legacy_after_agent_hook(
                        &sess,
                        &turn_context,
                        notify_messages,
                        last_agent_message.clone(),
                    )
                    .await
                    {
                        return Ok(None);
                    }
                    // Token-budget resets do not summarize, so preserve their existing rollover
                    // policy. Keep summarizing compaction in this task to serialize history updates.
                    let config = &turn_context.config;
                    if auto_summarization_enabled
                        && config.model_post_turn_compact_threshold_percent > 0
                        && !sess.input_queue.has_pending_input(&sess.active_turn).await
                        && !cancellation_token.is_cancelled()
                    {
                        let token_status = super::context_window::context_window_token_status(
                            sess.as_ref(),
                            turn_context.as_ref(),
                        )
                        .await;
                        let foreground_due = token_status.turn_end_compaction_threshold_reached;
                        let candidate =
                            super::async_compaction::take_ready(&sess, &turn_context).await;
                        if (foreground_due || candidate.is_some())
                            && let Err(err) = run_auto_compact(
                                &sess,
                                Arc::clone(&step_context),
                                Arc::clone(&step_context),
                                &mut client_session,
                                CompactionReason::ContextLimit,
                                CompactionPhase::PostTurn,
                                candidate,
                                if foreground_due {
                                    CompactionFallback::Foreground
                                } else {
                                    CompactionFallback::Skip
                                },
                                &cancellation_token,
                            )
                            .await
                        {
                            if matches!(
                                err.details(),
                                CodexErrorDetails::Fatal(_)
                                    | CodexErrorDetails::Interrupted
                                    | CodexErrorDetails::TurnAborted
                            ) {
                                return Err(err);
                            }
                            let error = err.to_codex_protocol_error();
                            if matches!(error, CodexErrorInfo::UsageLimitExceeded) {
                                // Preserve the completed answer while stopping automatic work.
                                sess.emit_turn_error_lifecycle(
                                    turn_context.as_ref(),
                                    error,
                                    err.details(),
                                )
                                .await;
                            }
                            warn!(error = %err, "Post-turn compaction failed; preserving the completed turn");
                        }
                    }
                    break;
                }
                continue;
            }
            Err(err) if matches!(err.details(), CodexErrorDetails::TurnAborted) => {
                return Err(err);
            }
            Err(codex_error)
                if matches!(
                    codex_error.details(),
                    CodexErrorDetails::InvalidImageRequest()
                ) =>
            {
                sess.track_turn_codex_error(turn_context.as_ref(), &codex_error);
                let error = CodexErrorInfo::BadRequest;
                sess.emit_turn_error_lifecycle(
                    turn_context.as_ref(),
                    error.clone(),
                    codex_error.details(),
                )
                .await;
                let event = EventMsg::Error(ErrorEvent {
                    misalignment: None,
                    message: "Invalid image in your last message. Please remove it and try again."
                        .to_string(),
                    codex_error_info: Some(error),
                });
                sess.send_event(&turn_context, event).await;
                break;
            }
            Err(e) => {
                let error_event = e.to_error_event(/*message_prefix*/ None);
                // Merge-safety anchor: recovery-proof failures are published under the shared persistence permit before tool drain; do not report that same error twice.
                if turn_context.terminal_error.lock().await.as_ref() == Some(&error_event) {
                    break;
                }
                info!("Turn error: {e:#}");
                if matches!(
                    e.details(),
                    CodexErrorDetails::MisalignmentPolicyViolation { .. }
                ) {
                    sess.conversation.retire_handoffs_for_misalignment().await;
                }
                let error = e.to_codex_protocol_error();
                sess.emit_turn_error_lifecycle(turn_context.as_ref(), error.clone(), e.details())
                    .await;
                sess.track_turn_codex_error(turn_context.as_ref(), &e);
                sess.send_event(&turn_context, EventMsg::Error(error_event))
                    .await;
                // let the user continue the conversation
                break;
            }
        }
    }

    Ok(last_agent_message)
}

#[instrument(level = "trace", skip_all)]
async fn turn_diff_display_roots(step_context: &StepContext) -> Vec<(String, PathUri)> {
    let mut display_roots = Vec::new();
    for turn_environment in step_context.environments.turn_environments() {
        let cwd = turn_environment.cwd();
        // A turn cwd is expected to be a directory. If it is a file, the failed `<cwd>/.git` probe
        // is ignored and ancestor search continues from its parent.
        let root = find_nearest_ancestor_with_markers(
            turn_environment.environment().get_filesystem().as_ref(),
            cwd,
            vec![".git".to_string()],
            FindUpErrorPolicy::Ignore,
            /*sandbox*/ None,
        )
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| cwd.clone());
        display_roots.push((turn_environment.selection.environment_id.clone(), root));
    }
    display_roots
}

// Merge-safety anchor: local and V2 compactors can already have published the terminal
// error with provider context. Task completion owns failures that have not been published.
async fn finish_failed_mid_turn_compaction(
    sess: &Session,
    turn: &TurnContext,
    err: CodexErr,
) -> CodexResult<Option<String>> {
    if matches!(err.details(), CodexErrorDetails::TurnAborted)
        || turn.terminal_error.lock().await.is_none()
    {
        return Err(err);
    }
    sess.emit_turn_error_lifecycle(turn, err.to_codex_protocol_error(), err.details())
        .await;
    Ok(None)
}

/// Decide whether pending work supersedes a completed answer. Inspect only up to
/// the first accepted prompt. The usual drain then records it and its siblings
/// in order, after any compaction, together with eligible mail.
#[expect(
    clippy::await_holding_invalid_type,
    reason = "the conditional prompt batch belongs to the installed sampling task"
)]
async fn prepare_continuation(sess: &Arc<Session>, turn: &Arc<TurnContext>) -> CodexResult<bool> {
    while sess.input_queue.has_pending_input(&sess.active_turn).await {
        let (state, batch) = {
            let active = sess.active_turn.lock().await;
            let state = active
                .as_ref()
                .and_then(|active| active.installed_state_for(turn))
                .ok_or(CodexErr::TurnAborted)?;
            let Some(batch) = state.lock().await.pending_input.take_conditional_batch() else {
                return Ok(true);
            };
            (Arc::clone(state), batch)
        };
        let mut retained = Vec::with_capacity(batch.len());
        let mut items = batch.into_iter();
        while let Some(item) = items.next() {
            if !matches!(item, TurnInput::UserInput { .. }) {
                retained.push(item);
                continue;
            }
            let hook = inspect_pending_input(sess, turn, &item).await;
            if hook.should_stop {
                reject_pending_input(sess, &item);
                record_additional_contexts(sess, turn, hook.additional_contexts).await;
                continue;
            }
            retained.push(item);
            retained.extend(items);
            state
                .lock()
                .await
                .pending_input
                .restore_approved_batch(retained, hook);
            return Ok(true);
        }
        // A refusal does not decide whether the model supplied a terminal answer.
        // Leave mail with its owner until the next eligible drain or task finish.
        state
            .lock()
            .await
            .pending_input
            .restore_queue_only_mail(&mut retained);
        record_unsampled_inputs(sess, turn, (retained, None), PersistContext::Standard).await?;
        // A new steer or notification may have arrived while the prompt hook ran.
    }
    Ok(false)
}

async fn select_attachment_step(
    sess: &Arc<Session>,
    turn: &Arc<TurnContext>,
    input: &mut Vec<TurnInput>,
    cancellation_token: &CancellationToken,
) -> CodexResult<Option<StepSelection>> {
    let admissions = &sess.pending_user_message_admissions;
    if !input.iter().any(|item| admissions.is_attachment(item)) {
        return Ok(None);
    }
    let selection = match sess.capture_step_selection(turn, cancellation_token).await {
        Ok(selection) => selection,
        Err(err) => {
            let _ = record_unsampled_inputs(
                sess,
                turn,
                (std::mem::take(input), None),
                PersistContext::Standard,
            )
            .await;
            return Err(err);
        }
    };
    input.retain(|item| selection.accepts_input(sess, turn, item));
    Ok(Some(selection))
}

impl StepSelection {
    fn accepts_input(&self, sess: &Session, turn: &TurnContext, item: &TurnInput) -> bool {
        sess.pending_user_message_admissions.accepts_input(
            item,
            turn,
            &self.settings.model_info,
            &self.environments,
        )
    }
}

/// Aborted and unstarted tasks have no sampling step. Check their retained input
/// without preparing tools or waiting for an executor that may never start.
pub(crate) async fn record_unsampled_inputs(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    (mut input, mut approved_prompt): (Vec<TurnInput>, Option<HookRuntimeOutcome>),
    persist_context: PersistContext,
) -> CodexResult<()> {
    let model = turn_context.capture_current_model_info();
    if input
        .iter()
        .any(|item| sess.pending_user_message_admissions.is_attachment(item))
    {
        let environments = turn_context.initial_environments.refresh_readiness();
        let mut first_prompt = true;
        input.retain(|item| {
            let accepted = sess.pending_user_message_admissions.accepts_input(
                item,
                turn_context,
                &model,
                &environments,
            );
            if first_prompt && matches!(item, TurnInput::UserInput { .. }) {
                first_prompt = false;
                if !accepted {
                    approved_prompt = None;
                }
            }
            accepted
        });
    }
    run_hooks_and_record_inputs(
        sess,
        turn_context,
        &model,
        (&input, approved_prompt),
        persist_context,
        None,
    )
    .await?;
    Ok(())
}

struct RecordedInputs {
    blocked_only: bool,
    /// A blocked sibling cannot contribute a plugin or server mention to the next step.
    steered_content: Vec<UserInput>,
}

#[instrument(level = "trace", skip_all)]
async fn run_hooks_and_record_inputs(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    model_info: &ModelInfo,
    (input, mut approved_prompt): (&[TurnInput], Option<HookRuntimeOutcome>),
    persist_context: PersistContext,
    mut opener_step: Option<StepSelection>,
) -> CodexResult<RecordedInputs> {
    let mut blocked_input = false;
    let mut accepted_user_input = false;
    let mut steered_content = Vec::new();
    for input_item in recordable_inputs(input) {
        let input_item = input_item?;
        let admissions = &sess.pending_user_message_admissions;
        let hook_outcome = if matches!(input_item.as_ref(), TurnInput::UserInput { .. })
            && let Some(approved) = approved_prompt.take()
        {
            approved
        } else {
            inspect_pending_input(sess, turn_context, &input_item).await
        };
        if hook_outcome.should_stop {
            blocked_input = true;
            // Merge-safety anchor: rejected UserPromptSubmit input must resolve durable admission
            // as RejectedByHook before hook context is preserved for a later accepted turn.
            reject_pending_input(sess, input_item.as_ref());
            record_additional_contexts(sess, turn_context, hook_outcome.additional_contexts).await;
        } else {
            // Tool outputs retain their durability barrier, including in mixed input batches.
            let input_persist_context = if persist_context == PersistContext::SteeredUserInput
                && matches!(input_item.as_ref(), TurnInput::FunctionCallOutput(_))
            {
                PersistContext::Standard
            } else {
                persist_context
            };
            let selection = if admissions.is_attachment(&input_item) {
                opener_step
                    .take()
                    .or_else(|| admissions.take_steer_step(&input_item))
            } else {
                None
            };
            let pending = sess.attachment_selection(turn_context).await;
            let recording_model = selection
                .as_ref()
                .or(pending.as_ref())
                .map_or(model_info, |step| &step.settings.model_info);
            if let TurnInput::UserInput { content, .. } = input_item.as_ref()
                && !content.is_empty()
            {
                if persist_context == PersistContext::SteeredUserInput {
                    if !accepted_user_input {
                        // A steer can be the first accepted prompt after a refused opener.
                        for mail in sess
                            .input_queue
                            .claim_start_mail_for_steer(&sess.active_turn, turn_context)
                            .await
                        {
                            record_pending_input(
                                sess,
                                turn_context,
                                recording_model,
                                mail,
                                Vec::new(),
                                persist_context,
                                None,
                            )
                            .await;
                        }
                    }
                    steered_content.extend_from_slice(content);
                }
                accepted_user_input = true;
            }
            record_pending_input(
                sess,
                turn_context,
                recording_model,
                input_item.into_owned(),
                hook_outcome.additional_contexts,
                input_persist_context,
                selection.as_ref(),
            )
            .await;
        }
    }
    Ok(RecordedInputs {
        blocked_only: blocked_input && !accepted_user_input,
        steered_content,
    })
}

/// Yields usable input in order, then reports unsupported audio after valid siblings can be recorded.
pub(crate) fn recordable_inputs(
    input: &[TurnInput],
) -> impl Iterator<Item = CodexResult<Cow<'_, TurnInput>>> {
    let rejected_audio = input.iter().any(turn_input_has_uploaded_audio_file);
    input
        .iter()
        .filter_map(|item| {
            let mut item = Cow::Borrowed(item);
            if turn_input_has_uploaded_audio_file(&item)
                && let TurnInput::UserInput { content, .. } = item.to_mut()
            {
                content.retain(|part| !is_uploaded_audio_file(part));
                if content.is_empty() {
                    return None;
                }
            }
            Some(Ok(item))
        })
        .chain(rejected_audio.then(|| Err(uploaded_audio_disabled_error())))
}

pub(super) fn turn_input_has_uploaded_audio_file(input: &TurnInput) -> bool {
    matches!(input, TurnInput::UserInput { content, .. } if content.iter().any(is_uploaded_audio_file))
}

fn uploaded_audio_disabled_error() -> CodexErr {
    CodexErr::UnsupportedOperation(
        "Uploaded audio file inputs are not enabled in this build.".to_string(),
    )
}

fn is_uploaded_audio_file(input: &UserInput) -> bool {
    matches!(
        input,
        UserInput::Audio {
            audio: AudioReference::File { .. }
        }
    )
}

fn user_input_items(input: &[TurnInput]) -> impl Iterator<Item = &UserInput> {
    input
        .iter()
        .filter_map(|item| match item {
            TurnInput::UserInput { content, .. } => Some(content.as_slice()),
            TurnInput::ResponseItem(_)
            | TurnInput::FunctionCallOutput(_)
            | TurnInput::InterAgentCommunication(_) => None,
        })
        .flatten()
}

fn turn_user_input(input: &[TurnInput]) -> Vec<UserInput> {
    user_input_items(input).cloned().collect()
}

async fn required_mcp_servers_for_input(
    sess: &Arc<Session>,
    turn_context: &TurnContext,
    user_input: &[UserInput],
) -> (Vec<String>, Vec<crate::plugins::PluginCapabilitySummary>) {
    if crate::guardian::is_basic_session_source(&turn_context.session_source) {
        return (Vec::new(), Vec::new());
    }

    // Plugin capabilities depend on authentication, so project them only after
    // the runtime has aligned the plugin manager with its current account.
    sess.refresh_mcp_if_dirty().await;
    let loaded_plugins = sess
        .services
        .plugins_manager
        .plugins_for_config(&turn_context.config.plugins_config_input())
        .await
        .without_plugins(&turn_context.disabled_plugin_ids);
    let current_config = sess.services.mcp_runtime.current_config();
    let mentioned_plugins =
        collect_explicit_plugin_mentions(user_input, loaded_plugins.capability_summaries());
    let mut required_servers = mentioned_plugins
        .iter()
        .flat_map(|plugin| plugin.mcp_server_names.iter().cloned())
        .collect::<HashSet<_>>();

    let messages = user_input
        .iter()
        .filter_map(|input| match input {
            UserInput::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mentions = collect_tool_mentions_from_messages(&messages);
    let paths = user_input
        .iter()
        .filter_map(|input| match input {
            UserInput::Mention { path, .. } => Some(path.clone()),
            _ => None,
        })
        .chain(mentions.paths);
    required_servers.extend(paths.filter_map(|path| {
        path.strip_prefix("mcp://")
            .filter(|server| !server.is_empty())
            .map(str::to_string)
    }));

    let connector_slug_counts = if turn_context.apps_enabled() && !mentions.plain_names.is_empty() {
        let cached_connectors =
            connectors::list_cached_accessible_connectors_from_mcp_tools(&turn_context.config)
                .await;
        let accessible_connectors = match cached_connectors {
            Some(connectors) => connectors,
            None => sess
                .services
                .mcp_runtime
                .current_binding()
                .await
                .map(|binding| connectors::accessible_connectors_from_mcp_tools(binding.tools()))
                .unwrap_or_default(),
        };
        let connector_ids = current_config
            .iter()
            .flat_map(|config| config.connector_snapshot.connector_ids())
            .map(|connector_id| connector_id.0.clone());
        build_connector_slug_counts(
            &codex_connectors::merge::merge_plugin_connectors_with_accessible(
                connector_ids,
                accessible_connectors,
            ),
        )
    } else {
        HashMap::new()
    };
    let skills_snapshot = turn_context.skills_snapshot();
    let skills_outcome = skills_snapshot.outcome();
    let mentioned_skills =
        collect_explicit_skill_mentions(user_input, skills_outcome, &connector_slug_counts);
    for skill in mentioned_skills {
        if let Some(dependencies) = skill.dependencies {
            required_servers.extend(
                dependencies
                    .tools
                    .into_iter()
                    .filter(|tool| tool.r#type.eq_ignore_ascii_case("mcp"))
                    .map(|tool| tool.value),
            );
        }
        if let Some(plugin_id) = skill.plugin_id.as_deref()
            && let Some(plugin) = loaded_plugins
                .capability_summaries()
                .iter()
                .find(|plugin| plugin.config_name == plugin_id)
        {
            required_servers.extend(plugin.mcp_server_names.iter().cloned());
        }
    }

    (required_servers.into_iter().collect(), mentioned_plugins)
}

#[instrument(level = "trace", skip_all)]
async fn build_skills_and_plugins(
    sess: &Arc<Session>,
    step_context: &StepContext,
    user_input: &[UserInput],
    mentioned_plugins: &[crate::plugins::PluginCapabilitySummary],
    cancellation_token: &CancellationToken,
) -> Option<(Vec<ResponseItem>, HashSet<String>)> {
    let turn_context = step_context.turn.as_ref();
    // Guardian input embeds the parent transcript as untrusted evidence. Do not interpret skill or
    // plugin mentions from that generated prompt as requests to inject additional instructions.
    if crate::guardian::is_basic_session_source(&turn_context.session_source) {
        return Some((Vec::new(), HashSet::new()));
    }

    let tracking = build_track_events_context(
        turn_context.model_info().slug.clone(),
        sess.thread_id.to_string(),
        turn_context.sub_id.clone(),
        turn_context.originator.clone(),
        Some(turn_context.turn_metadata_state.clone()),
    );
    let connector_snapshot = step_context.mcp.config().connector_snapshot.clone();
    let mcp_tools = if turn_context.apps_enabled() || !mentioned_plugins.is_empty() {
        // Plugin mentions need raw MCP/app inventory even when app tools
        // are normally hidden so we can describe the plugin's currently
        // usable capabilities for this turn.
        step_context.mcp.tools()
    } else {
        &[]
    };
    let available_connectors = if turn_context.apps_enabled() {
        let connectors = codex_connectors::merge::merge_plugin_connectors_with_accessible(
            connector_snapshot
                .connector_ids()
                .iter()
                .map(|connector_id| connector_id.0.clone()),
            connectors::accessible_connectors_from_mcp_tools(mcp_tools),
        );
        AppToolPolicyEvaluator::new(&turn_context.config.config_layer_stack)
            .apply_app_enabled_state(connectors)
    } else {
        Vec::new()
    };
    let skills_snapshot = turn_context.skills_snapshot();
    let skills_outcome = skills_snapshot.outcome();
    let connector_slug_counts = build_connector_slug_counts(&available_connectors);
    let extension_injection_items =
        build_extension_turn_input_items(sess, step_context, user_input, cancellation_token)
            .await?;
    let skill_name_counts_lower =
        build_skill_name_counts(&skills_outcome.skills, &skills_outcome.disabled_paths).1;
    let mentioned_skills =
        collect_explicit_skill_mentions(user_input, skills_outcome, &connector_slug_counts);
    maybe_prompt_and_install_mcp_dependencies(
        sess,
        turn_context,
        cancellation_token,
        &mentioned_skills,
        Some(sess.mcp_elicitation_reviewer()),
    )
    .await;

    let injected_host_skill_prompts = turn_context
        .extension_data
        .get::<InjectedHostSkillPrompts>();
    let HostSkillPrompts {
        fragments,
        injected: injected_host_skills,
        warnings: host_skill_warnings,
    } = skills_snapshot.load_skill_prompts(&mentioned_skills).await;
    emit_explicit_skill_invocations(
        sess,
        turn_context,
        &mentioned_skills,
        &injected_host_skills,
        tracking.clone(),
    )
    .await;
    for message in host_skill_warnings {
        sess.send_event(turn_context, EventMsg::Warning(WarningEvent { message }))
            .await;
    }
    let skill_items = fragments
        .into_iter()
        .map(ContextualUserFragment::into_boxed_response_item)
        .collect::<Vec<_>>();
    let skill_connector_ids = collect_explicit_app_ids_from_skill_items(
        &skill_items,
        &available_connectors,
        &skill_name_counts_lower,
    );
    let plugin_items = build_plugin_injections(
        mentioned_plugins,
        mcp_tools,
        &available_connectors,
        &turn_context.config.features,
        codex_prompts::ResolvedModelMessages::from_model(&step_context.settings.model_info),
    );
    let mut explicitly_enabled_connectors = collect_explicit_app_ids(user_input);
    explicitly_enabled_connectors.extend(skill_connector_ids);
    let connector_names_by_id = available_connectors
        .iter()
        .map(|connector| (connector.id.as_str(), connector.name.as_str()))
        .collect::<HashMap<&str, &str>>();
    let mentioned_app_invocations = explicitly_enabled_connectors
        .iter()
        .map(|connector_id| AppInvocation {
            connector_id: Some(connector_id.clone()),
            app_name: connector_names_by_id
                .get(connector_id.as_str())
                .map(|name| (*name).to_string()),
            invocation_type: Some(InvocationType::Explicit),
        })
        .collect::<Vec<_>>();
    sess.services
        .analytics_events_client
        .track_app_mentioned(tracking.clone(), mentioned_app_invocations);
    for summary in mentioned_plugins {
        if let Some(plugin) = sess
            .services
            .plugins_manager
            .telemetry_metadata_for_capability_summary(summary)
        {
            sess.services
                .analytics_events_client
                .track_plugin_used(tracking.clone(), plugin);
        }
    }

    let mut injection_items = match injected_host_skill_prompts {
        Some(injected_host_skill_prompts) => skill_items
            .into_iter()
            .zip(injected_host_skills.iter())
            .filter_map(|(item, skill)| {
                (!injected_host_skill_prompts
                    .contains_path(&skill.path_to_skills_md.inferred_native_path_string()))
                .then_some(item)
            })
            .collect(),
        None => skill_items,
    };
    injection_items.extend(plugin_items);
    injection_items.extend(extension_injection_items);
    Some((injection_items, explicitly_enabled_connectors))
}

#[tracing::instrument(
    level = "trace",
    skip_all,
    fields(user_input_count = user_input.len())
)]
async fn build_extension_turn_input_items(
    sess: &Arc<Session>,
    step_context: &StepContext,
    user_input: &[UserInput],
    cancellation_token: &CancellationToken,
) -> Option<Vec<ResponseItem>> {
    let turn_context = step_context.turn.as_ref();
    let contributors = sess.services.extensions.turn_input_contributors().to_vec();
    if contributors.is_empty() {
        return Some(Vec::new());
    }

    let environment_accessors = step_context.environments();
    let environments = environment_accessors
        .iter()
        .enumerate()
        .map(|(index, (environment, fs))| TurnInputEnvironment {
            environment_id: environment.selection.environment_id.clone(),
            cwd: environment.cwd().clone(),
            is_primary: index == 0,
            fs,
        })
        .collect::<Vec<_>>();

    let input = TurnInputContext {
        step_store: &step_context.extension_data,
        turn_id: turn_context.sub_id.to_string(),
        user_input: user_input.to_vec(),
        environments,
    };
    let extension_metrics =
        super::extension_metrics::from_session_telemetry(turn_context.session_telemetry.clone());

    let mut items = Vec::new();
    for contributor in contributors {
        let contributed_fragments = contributor
            .contribute(
                input.clone(),
                Some(Arc::clone(&extension_metrics)),
                &sess.services.session_extension_data,
                &sess.services.thread_extension_data,
                turn_context.extension_data.as_ref(),
            )
            .or_cancel(cancellation_token)
            .await
            .ok()?;
        items.extend(
            contributed_fragments
                .into_iter()
                .map(ContextualUserFragment::into_boxed_response_item),
        );
    }

    Some(items)
}

#[tracing::instrument(
    level = "trace",
    skip_all,
    fields(input_count = input.len())
)]
async fn track_turn_resolved_config_analytics(
    sess: &Session,
    first_step: &StepContext,
    input: &[TurnInput],
) {
    let turn_context = &first_step.turn;
    let thread_config = sess.thread_config_snapshot().await;
    let is_first_turn = {
        let mut state = sess.state.lock().await;
        state.take_next_turn_is_first()
    };
    sess.services
        .analytics_events_client
        .track_turn_resolved_config(TurnResolvedConfigFact {
            turn_id: turn_context.sub_id.clone(),
            thread_id: sess.thread_id.to_string(),
            turn_metadata: turn_context.turn_metadata_state.clone(),
            active_plugin_ids_at_turn_start: turn_context.active_plugin_ids_for_telemetry(
                first_step
                    .extension_data
                    .get::<codex_extension_api::SelectedPluginSnapshot>()
                    .as_deref(),
            ),
            num_input_images: user_input_items(input)
                .filter(|item| {
                    matches!(item, UserInput::Image { .. } | UserInput::LocalImage { .. })
                })
                .count(),
            submission_type: None,
            ephemeral: thread_config.ephemeral,
            session_source: thread_config.session_source,
            model: turn_context.model_info().slug.clone(),
            model_provider: turn_context.config.model_provider_id.clone(),
            permission_profile: turn_context.permission_profile(),
            #[allow(deprecated)]
            permission_profile_cwd: turn_context.cwd.to_path_buf(),
            reasoning_effort: turn_context.reasoning_effort().cloned(),
            reasoning_summary: Some(turn_context.reasoning_summary()),
            service_tier: turn_context
                .config
                .service_tier
                .as_deref()
                .and_then(ServiceTier::from_request_value),
            approval_policy: turn_context.approval_policy(),
            approvals_reviewer: turn_context.config.approvals_reviewer,
            guardian_v2_enabled: false,
            sandbox_network_access: turn_context.network_sandbox_policy().is_enabled(),
            multi_agent_version: turn_context.multi_agent_version,
            collaboration_mode: turn_context.mode(),
            personality: turn_context.personality(),
            workspace_kind: turn_context.turn_metadata_state.workspace_kind(),
            is_first_turn,
        });
}

#[instrument(level = "trace", skip_all)]
async fn run_pre_sampling_compact(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    client_session: &mut ModelClientSession,
    cancellation_token: &CancellationToken,
    pending_tokens: i64,
) -> CodexResult<()> {
    let compacted = maybe_run_previous_model_inline_compact(
        sess,
        turn_context,
        client_session,
        cancellation_token,
    )
    .await?;
    let token_status =
        super::context_window::context_window_token_status(sess.as_ref(), turn_context.as_ref())
            .await;
    let candidate = super::async_compaction::take_ready(sess, turn_context).await;
    // A synchronous submit hook can still reject the input. Keep the recorded
    // usage decision in that case, including after a background summary.
    let input_overflow =
        pending_tokens > 0 && token_status.input_reaches_limit(pending_tokens, compacted);
    let fallback = if pending_tokens > 0
        && (input_overflow || candidate.is_some())
        && token_status.can_compact_for_input()
        && with_environment_hooks(
            sess,
            turn_context,
            &turn_context.initial_environments.refresh_readiness(),
        )
        .execution_mode_for_event(HookEventName::UserPromptSubmit)
            != Some(HookExecutionMode::Sync)
    {
        CompactionFallback::BeforeInput {
            tokens: pending_tokens,
            foreground_required: token_status.token_limit_reached || input_overflow,
        }
    } else if token_status.token_limit_reached {
        CompactionFallback::Foreground
    } else {
        CompactionFallback::Skip
    };
    if fallback.requires_foreground() || candidate.is_some() {
        // Pre-turn compaction runs before run_turn creates the normal sampling step.
        let step_context = sess
            .capture_step_context(Arc::clone(turn_context), cancellation_token)
            .await?;
        run_auto_compact(
            sess,
            Arc::clone(&step_context),
            step_context,
            client_session,
            CompactionReason::ContextLimit,
            CompactionPhase::PreTurn,
            candidate,
            fallback,
            cancellation_token,
        )
        .await?;
    }
    Ok(())
}

/// Returns true only when both turns declare compaction compatibility hashes and they differ.
/// A missing hash does not provide enough information to trigger compaction.
fn comp_hash_changed(previous: Option<&str>, current: Option<&str>) -> bool {
    previous
        .zip(current)
        .is_some_and(|(previous, current)| previous != current)
}

/// Runs pre-sampling compaction against the previous model when its compaction compatibility
/// hash changed or when switching to a smaller context-window model.
///
/// Returns whether compaction replaced the history.
async fn maybe_run_previous_model_inline_compact(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    client_session: &mut ModelClientSession,
    cancellation_token: &CancellationToken,
) -> CodexResult<bool> {
    let Some(previous_turn_settings) = sess.previous_turn_settings().await else {
        return Ok(false);
    };
    let should_compact_for_comp_hash_change = comp_hash_changed(
        previous_turn_settings.comp_hash.as_deref(),
        turn_context.model_info().comp_hash.as_deref(),
    );
    let previous_model = previous_turn_settings.model;
    if !should_compact_for_comp_hash_change && previous_model == turn_context.model_info().slug {
        return Ok(false);
    }
    let mut previous_model_turn_context = turn_context
        .with_model(previous_model.clone(), &sess.services.models_manager)
        .await;
    // `with_model` preserves the current turn's access program. Restore the previous
    // turn's program so compaction uses the same model/cyber_access_program pair as that turn.
    // Combining the previous model with the current turn's program can produce a pair
    // that the server rejects.
    previous_model_turn_context.cyber_access_program = cyber_access_program::for_provider(
        &previous_model_turn_context.config,
        previous_turn_settings.cyber_access_program,
    );
    let previous_model_turn_context = Arc::new(previous_model_turn_context);

    let reason = if should_compact_for_comp_hash_change {
        CompactionReason::CompHashChanged
    } else {
        let Some(old_context_window) = previous_model_turn_context.model_context_window() else {
            return Ok(false);
        };
        let Some(new_context_window) = turn_context.model_context_window() else {
            return Ok(false);
        };
        let active_context_tokens = sess.get_total_token_usage().await;
        let previous_model_limit_reached =
            match turn_context.config.model_auto_compact_token_limit_scope {
                AutoCompactTokenLimitScope::Total => {
                    let new_auto_compact_limit = turn_context
                        .model_info()
                        .auto_compact_token_limit()
                        .unwrap_or(i64::MAX);
                    active_context_tokens > new_auto_compact_limit
                        || active_context_tokens >= new_context_window
                }
                AutoCompactTokenLimitScope::BodyAfterPrefix => {
                    active_context_tokens >= new_context_window
                }
            };
        if !previous_model_limit_reached
            || previous_model_turn_context.model_info().slug == turn_context.model_info().slug
            || old_context_window <= new_context_window
        {
            return Ok(false);
        }
        CompactionReason::ModelDownshift
    };

    // Merge-safety anchor: previous-model compaction requires live admission; token-budget rollover uses the replacement model.
    if !turn_context.config.features.enabled(Feature::TokenBudget) {
        let current_config = sess.get_config().await;
        validate_live_approval_review(
            current_config.config_layer_stack.requirements(),
            &previous_model_turn_context.model_info().slug,
            previous_model_turn_context
                .initial_settings
                .approvals_reviewer(),
        )
        .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
    }

    let step_context = sess
        .capture_step_context(previous_model_turn_context, cancellation_token)
        .await?;
    // The previous model summarizes the old window; the current model owns its replacement.
    // Reuse the replacement step if the compaction request needs to fall back to that model.
    let replacement_step_context = sess
        .capture_speculative_step_context(Arc::clone(turn_context), cancellation_token)
        .await?;
    run_auto_compact(
        sess,
        step_context,
        replacement_step_context,
        client_session,
        reason,
        CompactionPhase::PreTurn,
        /*candidate*/ None,
        CompactionFallback::Foreground,
        cancellation_token,
    )
    .await
}

/// The replacement context may use a different model than the compactor.
// Merge-safety anchor: each compaction path shares task cancellation while replacement state belongs to its frozen step, not the compactor's model.
#[allow(clippy::too_many_arguments)]
#[instrument(
    level = "trace",
    skip_all,
    fields(reason = ?reason, phase = ?phase)
)]
async fn run_auto_compact(
    sess: &Arc<Session>,
    step_context: Arc<StepContext>,
    replacement_step_context: Arc<StepContext>,
    client_session: &mut ModelClientSession,
    reason: CompactionReason,
    phase: CompactionPhase,
    candidate: Option<Box<BackgroundCompactionCandidate>>,
    fallback: CompactionFallback,
    cancellation_token: &CancellationToken,
) -> CodexResult<bool> {
    let turn_context = &step_context.turn;
    let world_state = Arc::new(
        sess.build_world_state_for_step(&replacement_step_context, /*new_window*/ true)
            .await?,
    );
    let _profile_guard = turn_context.turn_timing_state.begin_compaction();
    let _compaction_span = trace_span!(
        "codex.compaction",
        codex.turn.phase = "compaction",
        conversation.id = %sess.thread_id,
        turn.id = %turn_context.sub_id,
    );
    if turn_context.config.features.enabled(Feature::TokenBudget) {
        // Compaction is the reset request, so force a new context window
        // instead of consuming a pending `new_context` tool request.
        crate::compact_token_budget::run_inline_auto_compact_task(
            Arc::clone(sess),
            replacement_step_context,
            world_state,
            cancellation_token,
        )
        .await?;
        return Ok(true);
    }

    match turn_context.provider.capabilities().remote_compaction {
        RemoteCompactionSupport::V2 => {
            let has_candidate = candidate.is_some();
            if !has_candidate {
                emit_compact_metric(
                    &sess.services.session_telemetry,
                    "remote_v2",
                    /*manual*/ false,
                );
            }
            let installed = run_inline_remote_auto_compact_task_v2(
                Arc::clone(sess),
                step_context,
                replacement_step_context,
                client_session,
                world_state,
                reason,
                phase,
                candidate,
                fallback,
                cancellation_token,
            )
            .await?;
            if has_candidate && installed {
                emit_compact_metric(
                    &sess.services.session_telemetry,
                    "remote_v2",
                    /*manual*/ false,
                );
            }
            Ok(installed)
        }
        RemoteCompactionSupport::Unsupported => {
            emit_compact_metric(
                &sess.services.session_telemetry,
                "local",
                /*manual*/ false,
            );
            run_inline_auto_compact_task(
                Arc::clone(sess),
                step_context,
                replacement_step_context,
                world_state,
                reason,
                phase,
                cancellation_token,
            )
            .await?;
            Ok(true)
        }
    }
}

pub(super) fn collect_explicit_app_ids_from_skill_items(
    skill_items: &[ResponseItem],
    connectors: &[connectors::AppInfo],
    skill_name_counts_lower: &HashMap<String, usize>,
) -> HashSet<String> {
    if skill_items.is_empty() || connectors.is_empty() {
        return HashSet::new();
    }

    let skill_messages = skill_items
        .iter()
        .filter_map(|item| match item {
            ResponseItem::Message { content, .. } => {
                content.iter().find_map(|content_item| match content_item {
                    ContentItem::InputText { text } => Some(text.clone()),
                    _ => None,
                })
            }
            _ => None,
        })
        .collect::<Vec<String>>();
    if skill_messages.is_empty() {
        return HashSet::new();
    }

    let mentions = collect_tool_mentions_from_messages(&skill_messages);
    let mention_names_lower = mentions
        .plain_names
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect::<HashSet<String>>();
    let mut connector_ids = mentions
        .paths
        .iter()
        .filter(|path| tool_kind_for_path(path) == ToolMentionKind::App)
        .filter_map(|path| app_id_from_path(path).map(str::to_string))
        .collect::<HashSet<String>>();

    let connector_slug_counts = build_connector_slug_counts(connectors);
    for connector in connectors {
        let slug = codex_connectors::metadata::connector_mention_slug(connector);
        let connector_count = connector_slug_counts.get(&slug).copied().unwrap_or(0);
        let skill_count = skill_name_counts_lower.get(&slug).copied().unwrap_or(0);
        if connector_count == 1 && skill_count == 0 && mention_names_lower.contains(&slug) {
            connector_ids.insert(connector.id.clone());
        }
    }

    connector_ids
}

#[instrument(level = "trace", skip_all)]
pub(crate) fn build_prompt(
    input: Vec<ResponseItem>,
    step_context: &StepContext,
    top_level_instructions: Option<BaseInstructions>,
) -> Prompt {
    let turn_context = &step_context.turn;
    Prompt {
        input,
        // Merge-safety anchor: incremental history carries the complete catalog, including web search.
        tools: if top_level_instructions.is_none() {
            Arc::default()
        } else {
            step_context.tool_router.model_visible_specs()
        },
        parallel_tool_calls: true,
        base_instructions: top_level_instructions.unwrap_or_else(|| BaseInstructions {
            text: String::new(),
            provenance: None,
        }),
        output_schema: turn_context.final_output_json_schema.clone(),
        output_schema_strict: !crate::guardian::is_basic_session_source(
            &turn_context.session_source,
        ),
        // Merge-safety anchor: normal turn sampling stays uncapped unless an isolated caller opts in.
        max_output_tokens: None,
        cyber_access_program: turn_context.cyber_access_program,
        request_dispatched: None,
    }
}

struct SamplingAttempt {
    prompt: Prompt,
    acceptance: SamplingAcceptance,
}

enum SamplingOutcome {
    Finished(SamplingRequestResult, Vec<String>),
    CompactBeforeDispatch(codex_protocol::ResponseItemId),
}

struct SamplingAcceptance {
    input_item_count: usize,
    recovery: Option<PostCompactRecoveryIdentity>,
}

enum SamplingFailure {
    Request(CodexErr),
    RecoveryApplication(CodexErr),
}

impl SamplingAcceptance {
    // Merge-safety anchor: a genuine response.completed consumes recovery after accounting, even when tools still need to run. Interrupted responses count usage only.
    async fn accept_completed(
        self,
        sess: &Session,
        step_context: &StepContext,
        token_usage: Option<&TokenUsage>,
        includes_reasoning: bool,
        interrupted: bool,
        cancellation_token: &CancellationToken,
    ) -> Result<(), SamplingFailure> {
        sess.record_token_usage_info(
            &step_context.turn,
            &step_context.settings,
            token_usage,
            super::TokenUsageContext::Sampling {
                includes_reasoning,
                input_item_count: self.input_item_count,
            },
        )
        .await
        .map_err(SamplingFailure::Request)?;
        if interrupted {
            return Ok(());
        }
        // Merge-safety anchor: response acceptance covers the captured input even without usage, never developer items appended during sampling.
        sess.state
            .lock()
            .await
            .history
            .accept_sampling_input(self.input_item_count);
        if let Some(recovery) = self.recovery {
            sess.record_post_compact_recovery_sampling_success_for_task(
                &recovery,
                &step_context.turn,
                cancellation_token,
            )
            .await
            .map_err(SamplingFailure::RecoveryApplication)?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(deprecated)]
#[instrument(level = "trace",
    skip_all,
    fields(
        turn_id = %step_context.turn.sub_id,
        model = %step_context.settings.model_info.slug,
        cwd = %step_context.turn.cwd.display()
    )
)]
async fn run_sampling_request(
    sess: Arc<Session>,
    step_context: Arc<StepContext>,
    turn_diff_tracker: SharedTurnDiffTracker,
    client_session: &mut ModelClientSession,
    input: super::undispatched_input::SamplingInputSnapshot,
    cancellation_token: CancellationToken,
) -> CodexResult<SamplingOutcome> {
    let turn_context = Arc::clone(&step_context.turn);
    let sampling_input = sess
        .input_queue
        .bind_sampling_input(
            &sess.active_turn,
            &turn_context.sub_id,
            step_context.preempt.clone(),
        )
        .await;

    let tool_runtime = ToolCallRuntime::new(
        Arc::clone(&sess),
        Arc::clone(&step_context),
        Arc::clone(&turn_diff_tracker),
    );
    let _code_mode_worker = sess.services.code_mode_service.start_turn_worker(
        &sess,
        Arc::clone(&step_context),
        Arc::clone(&turn_diff_tracker),
    );
    let max_retries = turn_context.provider.info().stream_max_retries();
    let top_level_instructions = sess.top_level_instructions(&step_context).await;
    record_registration_metrics(
        &step_context.tool_router,
        &step_context.session_telemetry,
        top_level_instructions.is_none(),
    );
    client_session.begin_foreground_request();
    let mut retry_state = ResponsesStreamRetryState::default();
    let mut initial_input = Some(input);
    let mut notify_messages = Vec::new();
    let mut executed_tool_calls_by_output = HashMap::new();
    let mut prepare_attempt = async |history: crate::context_manager::ContextManager,
                                     first_attempt: bool| {
        let input_item_count = history.raw_items().len();
        let mut prompt_input = history
            .for_prompt(
                &step_context.settings.model_info.input_modalities,
                sess.services.image_store.as_ref(),
            )
            .await;
        sess.services
            .executed_tool_calls
            .attach_to_prompt(&mut prompt_input, &mut executed_tool_calls_by_output);
        // Merge-safety anchor: notify sees the original human inputs, not the filtered prompt or its transient reminder.
        if first_attempt && turn_context.config.notify.is_some() {
            notify_messages = legacy_notify_input_messages(&prompt_input);
        }
        let recovery = sess
            .prepare_post_compact_recovery(&mut prompt_input)
            .await?;
        CodexResult::Ok(SamplingAttempt {
            prompt: build_prompt(
                prompt_input,
                step_context.as_ref(),
                top_level_instructions.clone(),
            ),
            acceptance: SamplingAcceptance {
                input_item_count,
                recovery,
            },
        })
    };
    loop {
        // Running code-mode cells can request review while this response is in flight.
        // Keep the latest received ID until response.created replaces it.
        let first_attempt = initial_input.is_some();
        let super::undispatched_input::SamplingInputSnapshot {
            history,
            first_attachment_batch,
            dispatched,
        } = if let Some(input) = initial_input.take() {
            input
        } else {
            sess.sampling_input_snapshot(&step_context).await?
        };
        let budget = first_attachment_batch.map(|id| (id, history.get_total_token_usage()));
        let mut attempt = prepare_attempt(history, first_attempt).await?;
        let _native_search = crate::model_search::SearchOwner::reserve_server_fallback(
            &step_context.extension_data,
            &sess.services.thread_extension_data,
            &mut attempt.prompt.tools,
        );
        // Merge-safety anchor: a WebSocket stream can exist before response.create
        // is written. A skipped or failed pre-send attempt must keep this selection.
        let model = &step_context.settings.model_info;
        if let Some((first_id, reported_usage)) = budget
            && let Some(limit) = model.usable_context_window()
            && (reported_usage >= limit
                || attempt
                    .prompt
                    .estimated_token_count(model.use_responses_lite)?
                    >= limit)
        {
            return Ok(SamplingOutcome::CompactBeforeDispatch(first_id));
        }
        attempt.prompt.request_dispatched = Some(Arc::clone(&dispatched));
        let mut start_mail_dispatch = Some(dispatched);
        let responses_metadata = sess
            .responses_metadata(step_context.as_ref(), CodexResponsesRequestKind::Turn)
            .await;
        let mut cause = AttemptContinuation::default();
        let sampling_result = try_run_sampling_request(
            tool_runtime.clone(),
            Arc::clone(&sess),
            Arc::clone(&step_context),
            client_session,
            &responses_metadata,
            Arc::clone(&turn_diff_tracker),
            attempt,
            cancellation_token.child_token(),
            &sampling_input,
            &mut cause,
            &mut start_mail_dispatch,
        )
        .await;
        settle_start_mail(&sess, &turn_context, &mut start_mail_dispatch).await;
        let err = match sampling_result {
            Ok(output) => {
                return Ok(SamplingOutcome::Finished(output, notify_messages));
            }
            Err(err) => match err.details() {
                // Merge-safety anchor: a fatal recovery-proof failure must reach completion unchanged, not be replaced by cancellation of stream-retry handling.
                CodexErrorDetails::Fatal(_) => return Err(err),
                CodexErrorDetails::ContextWindowExceeded => {
                    sess.set_total_tokens_full(&step_context).await;
                    return Err(err);
                }
                CodexErrorDetails::UsageLimitReached(e) => {
                    let rate_limits = e.rate_limits.clone();
                    if let Some(rate_limits) = rate_limits {
                        sess.update_rate_limits(&turn_context, *rate_limits).await;
                    }
                    return Err(err);
                }
                CodexErrorDetails::SessionBudgetExceeded => return Err(err),
                _ => err,
            },
        };

        // Merge-safety anchor: only a task abort can cancel classification or a server deadline.
        let backoff_signal = sampling_input.backoff_signal();
        let retry = handle_sampling_stream_error(
            &mut retry_state,
            max_retries,
            err,
            client_session,
            &sess,
            &step_context,
            backoff_signal,
        )
        .or_cancel(&cancellation_token)
        .await
        .map_err(|_| CodexErr::TurnAborted)?;
        if cancellation_token.is_cancelled() {
            return Err(CodexErr::TurnAborted);
        }
        retry?;
        let preempted = backoff_signal.is_cancelled();
        if preempted || cause.draining_for_mailbox {
            return Ok(SamplingOutcome::Finished(
                SamplingRequestResult {
                    continuation: cause.cutoff(preempted),
                    last_agent_message: None,
                },
                notify_messages,
            ));
        }
        turn_context.turn_timing_state.record_sampling_retry();
    }
}

pub(crate) struct PreparedToolRecommendations {
    auth: Option<CodexAuth>,
    endpoint_candidates: Option<Vec<DiscoverableTool>>,
}

#[instrument(level = "trace", skip_all)]
pub(crate) async fn prepare_tool_recommendations(
    sess: &Session,
    turn_context: &TurnContext,
) -> PreparedToolRecommendations {
    let loaded_plugins = sess
        .services
        .plugins_manager
        .plugins_for_config(&turn_context.config.plugins_config_input())
        .await
        .without_plugins(&turn_context.disabled_plugin_ids);
    let tool_suggest_is_enabled = tool_suggest_enabled(turn_context);
    let auth = if tool_suggest_is_enabled {
        sess.services.auth_manager.auth().await
    } else {
        None
    };
    let endpoint_candidates = if tool_suggest_is_enabled {
        let plugins_config = turn_context.config.plugins_config_input();
        sess.services
            .plugins_manager
            .recommended_plugin_candidates_for_config(RecommendedPluginCandidatesInput {
                plugins_config: &plugins_config,
                loaded_plugins: &loaded_plugins,
                auth: auth.as_ref(),
                disabled_tools: &turn_context.config.tool_suggest.disabled_tools,
                app_server_client_name: turn_context.app_server_client_name.as_deref(),
            })
            .await
    } else {
        None
    };

    PreparedToolRecommendations {
        auth,
        endpoint_candidates,
    }
}

#[allow(clippy::too_many_arguments)]
#[instrument(level = "trace",
    skip_all,
    fields(
        turn_id = %turn_context.sub_id,
        model = %model_info.slug,
        apps_enabled = turn_context.apps_enabled()
    )
)]
pub(crate) async fn built_tools(
    sess: &Session,
    turn_context: &TurnContext,
    model_info: &codex_protocol::openai_models::ModelInfo,
    environments: &TurnEnvironmentSnapshot,
    mcp: &Arc<codex_mcp::McpBinding>,
    step_store: &ExtensionData,
    prepared_recommendations: PreparedToolRecommendations,
    dynamic_tools: &[codex_protocol::dynamic_tools::DynamicToolSpec],
) -> CodexResult<Arc<ToolRouter>> {
    let all_mcp_tools = mcp.tools();
    let connector_snapshot = mcp.config().connector_snapshot.clone();

    let apps_enabled = turn_context.apps_enabled();
    let accessible_connectors =
        apps_enabled.then(|| connectors::accessible_connectors_from_mcp_tools(all_mcp_tools));
    let tool_suggest_is_enabled = tool_suggest_enabled(turn_context);
    let PreparedToolRecommendations {
        auth,
        endpoint_candidates: endpoint_recommended_plugin_candidates,
    } = prepared_recommendations;
    let tool_suggest_candidates =
        if let Some(recommended_plugin_candidates) = endpoint_recommended_plugin_candidates {
            Some(ToolSuggestCandidates {
                tools: recommended_plugin_candidates,
                presentation: ToolSuggestPresentation::RecommendationContext,
            })
        } else {
            let loaded_plugin_app_connector_ids = connector_snapshot
                .connector_ids()
                .iter()
                .map(|connector_id| connector_id.0.clone())
                .collect::<Vec<_>>();
            async {
                if apps_enabled && tool_suggest_is_enabled {
                    if let Some(accessible_connectors) = accessible_connectors.as_ref() {
                        match connectors::list_tool_suggest_discoverable_tools_with_auth(
                            &turn_context.config,
                            sess.services.plugins_manager.as_ref(),
                            auth.as_ref(),
                            accessible_connectors.as_slice(),
                            &loaded_plugin_app_connector_ids,
                        )
                        .await
                        .map(|discoverable_tools| {
                            filter_request_plugin_install_discoverable_tools_for_client(
                                discoverable_tools,
                                turn_context.app_server_client_name.as_deref(),
                            )
                        }) {
                            Ok(discoverable_tools) if discoverable_tools.is_empty() => None,
                            Ok(discoverable_tools) => Some(ToolSuggestCandidates {
                                tools: discoverable_tools,
                                presentation: ToolSuggestPresentation::ListTool,
                            }),
                            Err(err) => {
                                warn!("failed to load discoverable tool suggestions: {err:#}");
                                None
                            }
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            .instrument(trace_span!("built_tools.load_discoverable_tools"))
            .await
        };
    Ok(Arc::new(build_tool_router(
        sess,
        turn_context,
        model_info,
        environments,
        mcp,
        apps_enabled,
        step_store,
        tool_suggest_candidates.as_ref(),
        dynamic_tools,
    )?))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SamplingContinuation {
    #[default]
    InspectPending,
    Independent,
    MailboxCutoff,
}

// Merge-safety anchor: a Lite drain describes the transport, not who needs another
// request. Mail can interrupt an attempt that already owes a tool result.
#[derive(Default)]
struct AttemptContinuation {
    draining_for_mailbox: bool,
    required: SamplingContinuation,
}

impl AttemptContinuation {
    fn begin_mailbox_drain(&mut self) {
        self.draining_for_mailbox = true;
        if self.required == SamplingContinuation::InspectPending {
            self.required = SamplingContinuation::MailboxCutoff;
        }
    }

    fn cutoff(&self, preempted: bool) -> SamplingContinuation {
        if preempted || !self.draining_for_mailbox {
            SamplingContinuation::Independent
        } else {
            self.required
        }
    }

    fn completed(&self, interrupted: bool, retained_final: bool) -> SamplingContinuation {
        // A normal completion or an admitted final returns the decision to the queue.
        if self.required == SamplingContinuation::MailboxCutoff && (!interrupted || retained_final)
        {
            SamplingContinuation::InspectPending
        } else {
            self.required
        }
    }
}

#[derive(Debug)]
struct SamplingRequestResult {
    continuation: SamplingContinuation,
    last_agent_message: Option<String>,
}

// Merge-safety anchor: native Plan stream items are retired; keep citation-aware ordinary assistant streaming.
#[derive(Debug, Default)]
pub(super) struct AssistantMessageStreamParsers {
    parsers_by_item: HashMap<String, AssistantTextStreamParser>,
}

type ParsedAssistantTextDelta = AssistantTextChunk;

impl AssistantMessageStreamParsers {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn parser_mut(&mut self, item_id: &str) -> &mut AssistantTextStreamParser {
        self.parsers_by_item.entry(item_id.to_string()).or_default()
    }

    pub(super) fn seed_item_text(&mut self, item_id: &str, text: &str) -> ParsedAssistantTextDelta {
        if text.is_empty() {
            return ParsedAssistantTextDelta::default();
        }
        self.parser_mut(item_id).push_str(text)
    }

    pub(super) fn parse_delta(&mut self, item_id: &str, delta: &str) -> ParsedAssistantTextDelta {
        self.parser_mut(item_id).push_str(delta)
    }

    pub(super) fn finish_item(&mut self, item_id: &str) -> ParsedAssistantTextDelta {
        let Some(mut parser) = self.parsers_by_item.remove(item_id) else {
            return ParsedAssistantTextDelta::default();
        };
        parser.finish()
    }

    fn drain_finished(&mut self) -> Vec<(String, ParsedAssistantTextDelta)> {
        let parsers_by_item = std::mem::take(&mut self.parsers_by_item);
        parsers_by_item
            .into_iter()
            .map(|(item_id, mut parser)| (item_id, parser.finish()))
            .collect()
    }
}

/// Agent messages are text-only today; concatenate all text entries.
pub(super) fn agent_message_text(item: &codex_protocol::items::AgentMessageItem) -> String {
    item.content
        .iter()
        .map(|entry| match entry {
            codex_protocol::items::AgentMessageContent::Text { text } => text.as_str(),
        })
        .collect()
}

#[derive(Debug, PartialEq)]
pub(super) enum RealtimeEventText {
    Handoff(String, Option<MessagePhase>),
    QuietReasoning(String),
}

pub(super) fn realtime_text_for_event(msg: &EventMsg) -> Option<RealtimeEventText> {
    match msg {
        EventMsg::ElicitationRequest(request)
            if matches!(
                &request.request,
                codex_protocol::approvals::ElicitationRequest::UserVerification { .. }
            ) =>
        {
            Some(RealtimeEventText::Handoff(
                UserVerificationNotice
                    .render()
                    .into_text()
                    .unwrap_or_default(),
                None,
            ))
        }
        EventMsg::AgentMessage(event) => Some(RealtimeEventText::Handoff(
            event.message.clone(),
            event.phase.clone(),
        )),
        EventMsg::ItemCompleted(event) => match &event.item {
            TurnItem::AgentMessage(item) => Some(RealtimeEventText::Handoff(
                agent_message_text(item),
                item.phase.clone(),
            )),
            TurnItem::Reasoning(item) => item
                .summary_text
                .iter()
                .rev()
                .map(|summary| summary.trim())
                .find(|summary| !summary.is_empty())
                .map(|summary| RealtimeEventText::QuietReasoning(summary.to_owned())),
            _ => None,
        },
        EventMsg::ExecApprovalRequest(_)
        | EventMsg::RequestPermissions(_)
        | EventMsg::ApplyPatchApprovalRequest(_)
        | EventMsg::RequestUserInput(_)
        | EventMsg::ElicitationRequest(_) => {
            let message = if matches!(
                msg,
                EventMsg::RequestUserInput(_) | EventMsg::ElicitationRequest(_)
            ) {
                "I need your input. Please respond in the app."
            } else {
                "I need your approval to continue. Please review the request in the app."
            };
            serde_json::to_string(msg)
                .ok()
                .map(|request| RealtimeEventText::Handoff(format!("{message}\n\n{request}"), None))
        }
        EventMsg::Error(_)
        | EventMsg::Warning(_)
        | EventMsg::AuthRecoveryStarted(_)
        | EventMsg::AuthRecoveryCompleted(_)
        | EventMsg::GuardianWarning(_)
        | EventMsg::RealtimeConversationStarted(_)
        | EventMsg::RealtimeConversationSdp(_)
        | EventMsg::RealtimeConversationRealtime(_)
        | EventMsg::RealtimeConversationClosed(_)
        | EventMsg::ModelReroute(_)
        | EventMsg::ModelVerification(_)
        | EventMsg::TurnModerationMetadata(_)
        | EventMsg::SafetyBuffering(_)
        | EventMsg::ContextCompacted(_)
        | EventMsg::ThreadRolledBack(_)
        | EventMsg::TurnStarted(_)
        | EventMsg::ThreadSettingsApplied(_)
        | EventMsg::TurnComplete(_)
        | EventMsg::TokenCount(_)
        | EventMsg::UserMessage(_)
        | EventMsg::AgentReasoning(_)
        | EventMsg::AgentReasoningRawContent(_)
        | EventMsg::AgentReasoningSectionBreak(_)
        | EventMsg::SessionConfigured(_)
        | EventMsg::EnvironmentConnected(_)
        | EventMsg::EnvironmentDisconnected(_)
        | EventMsg::ThreadGoalUpdated(_)
        | EventMsg::ThreadQueueChanged(_)
        | EventMsg::McpStartupUpdate(_)
        | EventMsg::McpStartupComplete(_)
        | EventMsg::McpToolCallBegin(_)
        | EventMsg::McpToolCallEnd(_)
        | EventMsg::ElicitationAbandoned(_)
        | EventMsg::NetworkApprovalResolved { .. }
        | EventMsg::ContextCompactionProgress { .. }
        | EventMsg::WebSearchBegin(_)
        | EventMsg::WebSearchEnd(_)
        | EventMsg::ExecCommandBegin(_)
        | EventMsg::ExecCommandOutputDelta(_)
        | EventMsg::TerminalInteraction(_)
        | EventMsg::ExecCommandEnd(_)
        | EventMsg::PatchApplyBegin(_)
        | EventMsg::PatchApplyUpdated(_)
        | EventMsg::PatchApplyEnd(_)
        | EventMsg::ImageGenerationBegin(_)
        | EventMsg::ImageGenerationEnd(_)
        | EventMsg::ViewImageToolCall(_)
        | EventMsg::DynamicToolCallRequest(_)
        | EventMsg::DynamicToolCallResponse(_)
        | EventMsg::GuardianAssessment(_)
        | EventMsg::DeprecationNotice(_)
        | EventMsg::StreamError(_)
        | EventMsg::TurnDiff(_)
        | EventMsg::RealtimeConversationListVoicesResponse(_)
        | EventMsg::PlanUpdate(_)
        | EventMsg::TurnAborted(_)
        | EventMsg::ShutdownComplete
        | EventMsg::RawResponseItem(_)
        | EventMsg::RawResponseCompleted(_)
        | EventMsg::ItemStarted(_)
        | EventMsg::HookStarted(_)
        | EventMsg::HookCompleted(_)
        | EventMsg::AgentMessageContentDelta(_)
        | EventMsg::ReasoningContentDelta(_)
        | EventMsg::ReasoningRawContentDelta(_)
        | EventMsg::CollabAgentSpawnBegin(_)
        | EventMsg::CollabAgentSpawnEnd(_)
        | EventMsg::CollabAgentInteractionBegin(_)
        | EventMsg::CollabAgentInteractionEnd(_)
        | EventMsg::CollabWaitingBegin(_)
        | EventMsg::CollabWaitingEnd(_)
        | EventMsg::CollabCloseBegin(_)
        | EventMsg::CollabCloseEnd(_)
        | EventMsg::CollabResumeBegin(_)
        | EventMsg::CollabResumeEnd(_)
        | EventMsg::SubAgentActivity(_) => None,
    }
}

async fn emit_streamed_assistant_text_delta(
    sess: &Session,
    turn_context: &TurnContext,
    item_id: &str,
    parsed: ParsedAssistantTextDelta,
) {
    if parsed.is_empty() {
        return;
    }
    if !parsed.citations.is_empty() {
        // Citation extraction is intentionally local for now; we strip citations from display text
        // but do not yet surface them in protocol events.
        let _citations = parsed.citations;
    }
    if parsed.visible_text.is_empty() {
        return;
    }
    let event = AgentMessageContentDeltaEvent {
        thread_id: sess.thread_id.to_string(),
        turn_id: turn_context.sub_id.clone(),
        item_id: item_id.to_string(),
        delta: parsed.visible_text,
    };
    sess.send_event(turn_context, EventMsg::AgentMessageContentDelta(event))
        .await;
}

/// Flush buffered assistant text parser state when an assistant message item ends.
#[instrument(level = "trace", skip_all)]
async fn flush_assistant_text_segments_for_item(
    sess: &Session,
    turn_context: &TurnContext,
    parsers: &mut AssistantMessageStreamParsers,
    item_id: &str,
) {
    let parsed = parsers.finish_item(item_id);
    emit_streamed_assistant_text_delta(sess, turn_context, item_id, parsed).await;
}

/// Flush any remaining buffered assistant text parser state at response completion.
#[instrument(level = "trace", skip_all)]
async fn flush_assistant_text_segments_all(
    sess: &Session,
    turn_context: &TurnContext,
    parsers: &mut AssistantMessageStreamParsers,
) {
    for (item_id, parsed) in parsers.drain_finished() {
        emit_streamed_assistant_text_delta(sess, turn_context, &item_id, parsed).await;
    }
}

// Merge-safety anchor: only a real ordinary send releases opening mail. Observe it before
// stream preemption and on exit, including failures with no mapped events.
async fn settle_start_mail(
    sess: &Session,
    turn: &Arc<TurnContext>,
    dispatch: &mut Option<Arc<std::sync::OnceLock<()>>>,
) {
    if dispatch.as_ref().is_some_and(|ack| ack.get().is_some()) {
        sess.input_queue
            .claim_start_mail(&sess.active_turn, turn)
            .await;
        *dispatch = None;
    }
}

#[instrument(level = "trace", skip_all)]
async fn drain_in_flight(
    in_flight: &mut FuturesOrdered<InFlightFuture<'static>>,
    sess: Arc<Session>,
    step_context: &StepContext,
) -> CodexResult<()> {
    let turn_context = &step_context.turn;
    while let Some(res) = in_flight.next().await {
        match res {
            Ok(crate::stream_events_utils::InFlightOutput {
                envelope,
                human_answer,
            }) => {
                mark_thread_memory_mode_polluted_if_external_context(
                    sess.as_ref(),
                    turn_context.as_ref(),
                    &envelope.item,
                )
                .await;
                let model = &step_context.settings.model_info;
                if human_answer {
                    sess.record_continuation_items(turn_context, model, vec![envelope])
                        .await;
                } else {
                    sess.record_annotated_conversation_items(turn_context, model, vec![envelope])
                        .await;
                }
            }
            Err(err) => {
                error_or_panic(format!("in-flight tool future failed during drain: {err}"));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResponseDrain {
    Open,
    Lite,
    MapperStopped,
}

impl ResponseDrain {
    // Merge-safety anchor: stop new upstream reads, but keep receiving through
    // sender closure so preemption cannot discard an already-mapped error or usage.
    fn stop_mapper(&mut self, stream: &ResponseStream) {
        stream.consumer_dropped.cancel();
        *self = Self::MapperStopped;
    }

    // Merge-safety anchor: the first interrupt consumes the sender, not the obligation to
    // read the terminal event. A later steer or mailbox cutoff joins the same Lite drain.
    fn request_lite(&mut self, stream: &mut ResponseStream) -> bool {
        if let Some(interrupt) = stream.interrupt.take() {
            // A closed receiver can also mean the completion is already buffered.
            let _ = interrupt.send(codex_api::ResponseInterrupt::Drain);
            *self = Self::Lite;
        }
        *self == Self::Lite
    }
}

#[allow(clippy::too_many_arguments)]
#[instrument(level = "trace",
    skip_all,
    fields(
        turn_id = %step_context.turn.sub_id,
        model = %step_context.settings.model_info.slug
    )
)]
async fn try_run_sampling_request(
    tool_runtime: ToolCallRuntime,
    sess: Arc<Session>,
    step_context: Arc<StepContext>,
    client_session: &mut ModelClientSession,
    responses_metadata: &CodexResponsesMetadata,
    turn_diff_tracker: SharedTurnDiffTracker,
    attempt: SamplingAttempt,
    cancellation_token: CancellationToken,
    sampling_input: &SamplingInput,
    cause: &mut AttemptContinuation,
    start_mail_dispatch: &mut Option<Arc<std::sync::OnceLock<()>>>,
) -> CodexResult<SamplingRequestResult> {
    let turn_context = Arc::clone(&step_context.turn);
    feedback_tags!(
        model = step_context.settings.model_info.slug.clone(),
        approval_policy = turn_context.approval_policy(),
        sandbox_policy = &turn_context.sandbox_policy(),
        effort = step_context.settings.reasoning_effort(),
        auth_mode = sess.services.auth_manager.auth_mode(),
        tags_json = tracing::field::display(serde_json::json!(crate::feedback_config::usage_tags(
            &turn_context.config,
            &sess.features,
            &step_context.settings.model_info,
            step_context.settings.service_tier.as_deref(),
        ))),
    );
    let inference_trace = sess.services.rollout_thread_trace.inference_trace_context(
        turn_context.sub_id.as_str(),
        step_context.settings.model_info.slug.as_str(),
        turn_context.provider.info().name.as_str(),
    );
    if client_session.inference_tools_changed(&step_context.tool_router.model_visible_specs()) {
        turn_context.turn_timing_state.record_tools_change();
    }
    // Do not enter this span: overlapping tools must not retain it past sampling.
    let sampling_span = trace_span!(
        "codex.sampling",
        codex.turn.phase = "sampling",
        conversation.id = %sess.thread_id,
        turn.id = %turn_context.sub_id,
    );
    let uses_sequential_cutoff_reasoning_summaries = turn_context
        .config
        .features
        .enabled(Feature::ConcurrentReasoningSummaries)
        && turn_context.provider.info().is_openai();
    let human_input = &sampling_input.human;
    let mut listen_for_other_preempt = true;
    let effort = sess
        .reasoning_effort_for_request(&step_context.settings, super::RequestEffortUsage::Sampling)
        .await;
    let hooks = hooks_for_model_request(&sess, &step_context);
    let post_mode = hooks.execution_mode_for_event(HookEventName::PostModelRequest);
    let wait_for_post_hook = post_mode == Some(HookExecutionMode::Sync);
    let finish_post_request = post_mode.map(|_| {
        let (post_request, completed) = tokio::sync::oneshot::channel();
        let (hook_done, wait_for_hook) = tokio::sync::oneshot::channel();
        hooks.schedule_async_task({
            let hooks = Arc::clone(&hooks);
            let session = Arc::clone(&sess);
            let step = Arc::clone(&step_context);
            async move {
                let event = completed.await.unwrap_or(PostModelRequest {
                    status: ModelRequestStatus::Cancelled,
                    error: None,
                    token_usage: None,
                });
                run_model_request_hooks(&session, &step, &hooks, event).await;
                let _ = hook_done.send(());
            }
        });
        let cancellation_token = cancellation_token.clone();
        async move |event| {
            let _ = post_request.send(event);
            if wait_for_post_hook {
                // Interrupt the wait, not the session-owned hook or final token accounting.
                let _ = wait_for_hook.or_cancel(&cancellation_token).await;
            }
        }
    });
    if hooks
        .execution_mode_for_event(HookEventName::PreModelRequest)
        .is_some()
    {
        run_model_request_hooks(&sess, &step_context, &hooks, PreModelRequest).await;
    }
    // Merge-safety anchor: sampling rechecks live requirements after pre-request hooks, and reports refusal to the post observer as failed without streaming.
    let current_config = sess.get_config().await;
    if let Err(error) = validate_live_approval_review(
        current_config.config_layer_stack.requirements(),
        &step_context.settings.model_info.slug,
        step_context.settings.approvals_reviewer(),
    )
    .map_err(|error| CodexErr::InvalidRequest(error.to_string()))
    {
        if let Some(finish_post_request) = finish_post_request {
            finish_post_request(PostModelRequest {
                status: ModelRequestStatus::Failed,
                error: Some(error.to_string()),
                token_usage: None,
            })
            .await;
        }
        return Err(error);
    }
    let sampling_timing_guard = turn_context.turn_timing_state.begin_sampling();
    let mut response_completed = false;
    let mut request_token_usage = None;
    let mut includes_reasoning = step_context.settings.model_info.use_responses_lite;
    let SamplingAttempt { prompt, acceptance } = attempt;
    // Merge-safety anchor: a steer skips an unopened request, but cannot cancel an in-progress setup and bypass its HTTP retry deadline.
    let stream = if human_input.is_cancelled() {
        None
    } else {
        tokio::select! {
            biased;
            _ = cancellation_token.cancelled() => return Err(CodexErr::TurnAborted),
            stream = client_session.stream(
                &prompt,
                &step_context.settings.model_info,
                &step_context.session_telemetry,
                effort,
                step_context.settings.reasoning_summary,
                step_context.settings.service_tier.clone(),
                responses_metadata,
                &inference_trace,
            ).instrument(trace_span!("stream_request")) => Some(stream),
        }
    };
    drop(prompt);
    let Some(stream) = stream else {
        if let Some(finish_post_request) = finish_post_request {
            finish_post_request(PostModelRequest {
                status: ModelRequestStatus::Cancelled,
                error: None,
                token_usage: None,
            })
            .await;
        }
        if cancellation_token.is_cancelled() {
            return Err(CodexErr::TurnAborted);
        }
        return Ok(SamplingRequestResult {
            continuation: SamplingContinuation::Independent,
            last_agent_message: None,
        });
    };
    let mut stream = match stream {
        Ok(stream) => stream,
        Err(error) => {
            if let Some(finish_post_request) = finish_post_request {
                finish_post_request(PostModelRequest {
                    status: ModelRequestStatus::Failed,
                    error: Some(error.to_string()),
                    token_usage: None,
                })
                .await;
            }
            return Err(error);
        }
    };
    let can_interrupt = turn_context
        .config
        .features
        .enabled(Feature::InterruptOnCancel)
        && step_context.settings.model_info.use_responses_lite
        && stream.interrupt.is_some();
    if cancellation_token.is_cancelled() && !can_interrupt {
        return Err(CodexErr::TurnAborted);
    }
    let mut in_flight: FuturesOrdered<InFlightFuture<'static>> = FuturesOrdered::new();
    let mut retained_final = false;
    let mut last_agent_message: Option<String> = None;
    let mut started_items = StartedItems::new(human_input);
    let mut drain = ResponseDrain::Open;
    let mut should_emit_turn_diff = false;
    let mut should_emit_token_count = false;
    const MAX_ANALYTICS_TOOL_CALL_IDS_PER_RESPONSE: usize = 256;
    let mut analytics_tool_call_ids = Vec::new();
    let reasoning_effort = step_context
        .settings
        .reasoning_effort()
        .or(step_context
            .settings
            .model_info
            .default_reasoning_level
            .as_ref())
        .map(std::string::ToString::to_string)
        .unwrap_or_else(|| "default".to_string());
    let mut assistant_message_stream_parsers = AssistantMessageStreamParsers::new();
    let defer_streamed_turn_items_for_contributors =
        !sess.services.extensions.turn_item_contributors().is_empty();
    let receiving_span = trace_span!("receiving_stream");
    let outcome: Result<SamplingRequestResult, SamplingFailure> = loop {
        if drain == ResponseDrain::Open && started_items.is_empty() && human_input.is_cancelled() {
            // A human steer waits for every admitted action before discarding partial items.
            if !step_context.settings.model_info.use_responses_lite
                || !drain.request_lite(&mut stream)
            {
                drain.stop_mapper(&stream);
            }
        }
        let handle_responses = trace_span!(
            parent: &receiving_span,
            "handle_responses",
            otel.name = field::Empty,
            tool_name = field::Empty,
            from = field::Empty,
            codex.request.reasoning_effort = %reasoning_effort,
            gen_ai.usage.input_tokens = field::Empty,
            gen_ai.usage.cache_read.input_tokens = field::Empty,
            gen_ai.usage.cache_write.input_tokens = field::Empty,
            gen_ai.usage.output_tokens = field::Empty,
            codex.usage.reasoning_output_tokens = field::Empty,
            codex.usage.total_tokens = field::Empty,
            codex.response.receive_wait_ms = field::Empty,
        );

        let receive_started = Instant::now();
        let event = tokio::select! {
            biased;
            _ = cancellation_token.cancelled() => Err(()),
            _ = human_input.cancelled(), if started_items.is_empty() && drain == ResponseDrain::Open => continue,
            _ = sampling_input.other_preempt.cancelled(), if listen_for_other_preempt && drain == ResponseDrain::Open => {
                listen_for_other_preempt = false;
                if human_input.is_cancelled() {
                    continue;
                }
                Ok(Err(()))
            },
            event = stream.next_for_sampling().instrument(trace_span!(parent: &handle_responses, "receiving")) => Ok(Ok(event)),
        };
        // Split the existing iteration span without adding another span per streamed delta.
        handle_responses.record(
            "codex.response.receive_wait_ms",
            receive_started.elapsed().as_secs_f64() * 1000.0,
        );
        settle_start_mail(&sess, &turn_context, start_mail_dispatch).await;
        // Account for an already-received terminal error even if cancellation raced it.
        // Cancellation still stops ordinary stream events before they can run tools.
        let event = match event {
            Ok(Ok(event)) => event,
            Ok(Err(_)) => {
                cause.required = SamplingContinuation::Independent;
                if stream.interrupt.is_none() {
                    drain.stop_mapper(&stream);
                } else if step_context.settings.model_info.use_responses_lite {
                    drain.request_lite(&mut stream);
                }
                // A full WebSocket drains normally before reusing its connection and history.
                continue;
            }
            Err(_) => break Err(SamplingFailure::Request(CodexErr::TurnAborted)),
        };

        if cancellation_token.is_cancelled()
            && !matches!(event.as_ref(), Some(MappedResponseEvent::Event(Err(err)))
                if matches!(err.details(), CodexErrorDetails::ResponseIncomplete(_)))
        {
            break Err(SamplingFailure::Request(CodexErr::TurnAborted));
        }

        if event.is_none() && drain == ResponseDrain::MapperStopped {
            break Ok(SamplingRequestResult {
                continuation: SamplingContinuation::Independent,
                last_agent_message,
            });
        }
        let event = match event {
            Some(MappedResponseEvent::WebsocketClosed(_)) if drain == ResponseDrain::Lite => {
                break Ok(SamplingRequestResult {
                    continuation: cause.cutoff(sampling_input.backoff_signal().is_cancelled()),
                    last_agent_message,
                });
            }
            Some(MappedResponseEvent::WebsocketClosed(error)) => Err(error),
            Some(MappedResponseEvent::Event(event)) => event,
            None => Err(CodexErr::Stream(
                "stream closed before response.completed".into(),
            )),
        };
        let event = match event {
            Ok(event) => event,
            Err(err) => {
                if let CodexErrorDetails::ResponseIncomplete(incomplete) = err.details() {
                    request_token_usage = incomplete.token_usage.clone();
                    sess.record_incomplete_response_usage(
                        &turn_context,
                        &step_context.settings,
                        incomplete,
                    )
                    .await;
                    should_emit_token_count |= incomplete.token_usage.is_some();
                }
                break Err(SamplingFailure::Request(err));
            }
        };

        if drain == ResponseDrain::MapperStopped
            && !matches!(
                &event,
                ResponseEvent::Completed { .. }
                    | ResponseEvent::ServerReasoningIncluded(_)
                    | ResponseEvent::RateLimits(_)
            )
        {
            // This payload was already mapped but will not reach StartedItems.
            if matches!(
                event,
                ResponseEvent::OutputItemAdded(_) | ResponseEvent::OutputItemDone(_)
            ) {
                cause.required = SamplingContinuation::Independent;
            }
            continue;
        }

        sess.services
            .session_telemetry
            .record_responses(&handle_responses, &event);
        record_turn_ttft_metric(&turn_context, &event).await;

        match event {
            ResponseEvent::Created { response_id } => {
                if let Some(response_id) = response_id {
                    turn_context
                        .extension_data
                        .insert(codex_api::ResponseId(response_id));
                }
            }
            ResponseEvent::OutputItemDone(mut item) => {
                let Some(completed) = started_items.done(&mut item) else {
                    continue;
                };
                sess.reserve_assistant_message_order(&turn_context, &item)
                    .await;
                if analytics_tool_call_ids.len() < MAX_ANALYTICS_TOOL_CALL_IDS_PER_RESPONSE {
                    let call_id = match &item {
                        ResponseItem::FunctionCall { call_id, .. }
                        | ResponseItem::CustomToolCall { call_id, .. } => Some(call_id.as_str()),
                        ResponseItem::ToolSearchCall { call_id, .. }
                        | ResponseItem::LocalShellCall { call_id, .. } => call_id.as_deref(),
                        ResponseItem::WebSearchCall { id, .. }
                        | ResponseItem::ImageGenerationCall { id, .. } => {
                            id.as_ref().map(codex_protocol::ResponseItemId::as_str)
                        }
                        _ => None,
                    };
                    if let Some(call_id) = call_id {
                        analytics_tool_call_ids.push(call_id.to_string());
                    }
                }
                if let Some(mut consumer) = completed.consumer
                    && let Ok(Some(event)) = consumer.finish()
                {
                    sess.send_event(&turn_context, event).await;
                }
                let previously_streamed_item = completed.streamed;
                if let Some(previous) = previously_streamed_item.as_ref()
                    && matches!(previous, TurnItem::AgentMessage(_))
                {
                    let item_id = previous.id();
                    flush_assistant_text_segments_for_item(
                        &sess,
                        &turn_context,
                        &mut assistant_message_stream_parsers,
                        &item_id,
                    )
                    .await;
                }
                let mut ctx = HandleOutputCtx {
                    sess: sess.clone(),
                    step_context: Arc::clone(&step_context),
                    turn_store: Arc::clone(&turn_context.extension_data),
                    tool_runtime: tool_runtime.clone(),
                    tool_dispatch: if cause.draining_for_mailbox {
                        ToolDispatch::AbortForMailbox
                    } else if wait_for_post_hook {
                        ToolDispatch::AfterPostRequestHook
                    } else {
                        ToolDispatch::Immediate
                    },
                    cancellation_token: cancellation_token.child_token(),
                };

                let preempt_for_mailbox_mail = match &item {
                    ResponseItem::Message { role, phase, .. } => {
                        role == "assistant"
                            && matches!(
                                phase,
                                Some(MessagePhase::Commentary | MessagePhase::PartialAnswer)
                            )
                    }
                    ResponseItem::Reasoning { .. } => true,
                    ResponseItem::AgentMessage { .. } => false,
                    ResponseItem::AdditionalTools { .. }
                    | ResponseItem::LocalShellCall { .. }
                    | ResponseItem::FunctionCall { .. }
                    | ResponseItem::ToolSearchCall { .. }
                    | ResponseItem::FunctionCallOutput { .. }
                    | ResponseItem::CustomToolCall { .. }
                    | ResponseItem::CustomToolCallOutput { .. }
                    | ResponseItem::ToolSearchOutput { .. }
                    | ResponseItem::WebSearchCall { .. }
                    | ResponseItem::ImageGenerationCall { .. }
                    | ResponseItem::Compaction { .. }
                    | ResponseItem::ConfigurationUpdate { .. }
                    | ResponseItem::CompactionTrigger { .. }
                    | ResponseItem::ContextCompaction { .. }
                    | ResponseItem::Other => false,
                };

                let output_result =
                    match handle_output_item_done(&mut ctx, item, previously_streamed_item)
                        .instrument(handle_responses)
                        .await
                    {
                        Ok(output_result) => output_result,
                        Err(err) => break Err(SamplingFailure::Request(err)),
                    };
                if let Some(tool_future) = output_result.tool_future {
                    in_flight.push_back(tool_future);
                }
                if let Some(agent_message) = output_result.last_agent_message {
                    last_agent_message = Some(agent_message);
                }
                retained_final |= output_result.retained_final;
                if output_result.needs_follow_up {
                    cause.required = SamplingContinuation::Independent;
                }
                // Hosts can keep the current response intact and deliver mail before the next
                // model request instead of cutting off its remaining tool calls.
                if preempt_for_mailbox_mail
                    && !cause.draining_for_mailbox
                    && !human_input.is_cancelled()
                    && !turn_context
                        .config
                        .features
                        .enabled(Feature::DeferMailboxPreemption)
                    && sess
                        .input_queue
                        .should_preempt_sampling_for_mail(&sess.active_turn, &turn_context.sub_id)
                        .await
                {
                    tracing::event!(
                        name: "codex.mailbox_preemption",
                        target: "codex_otel.trace_safe",
                        tracing::Level::INFO,
                        event.name = "codex.mailbox_preemption",
                        conversation.id = %sess.thread_id,
                        turn.id = %turn_context.sub_id,
                    );
                    cause.begin_mailbox_drain();
                    if step_context.settings.model_info.use_responses_lite
                        && drain.request_lite(&mut stream)
                    {
                        continue;
                    }
                    break Ok(SamplingRequestResult {
                        continuation: cause.required,
                        last_agent_message,
                    });
                }
            }
            // Merge-safety anchor: the mapper supplies IDs; admission retains overlapping identities and defers suppressed items until Done.
            ResponseEvent::OutputItemAdded(item) => {
                let Some(started) = started_items.added(&item) else {
                    continue;
                };
                sess.reserve_assistant_message_order(&turn_context, &item)
                    .await;
                if !started.prepare_streaming(
                    &item,
                    &tool_runtime,
                    cause.draining_for_mailbox,
                    defer_streamed_turn_items_for_contributors,
                ) {
                    continue;
                }
                if let Some(mut turn_item) = handle_non_tool_response_item(
                    sess.as_ref(),
                    TurnItemContributorPolicy::Skip,
                    &item,
                )
                .await
                {
                    if matches!(turn_item, TurnItem::AgentMessage(_))
                        && let Some(raw_text) = raw_assistant_output_text_from_item(&item)
                    {
                        let item_id = turn_item.id();
                        let seeded =
                            assistant_message_stream_parsers.seed_item_text(&item_id, &raw_text);
                        if let TurnItem::AgentMessage(agent_message) = &mut turn_item {
                            agent_message.content =
                                vec![codex_protocol::items::AgentMessageContent::Text {
                                    text: seeded.visible_text,
                                }];
                        }
                    }
                    sess.emit_turn_item_started(&turn_context, &turn_item).await;
                    started.shown(turn_item);
                }
            }
            ResponseEvent::ServerModel(server_model) => {
                if !turn_context
                    .server_model_warning_emitted
                    .load(Ordering::Relaxed)
                    && sess
                        .maybe_warn_on_server_model_mismatch(&step_context, server_model)
                        .await
                {
                    turn_context
                        .server_model_warning_emitted
                        .store(true, Ordering::Relaxed);
                }
            }
            ResponseEvent::ModelVerifications(verifications) => {
                if !turn_context
                    .model_verification_emitted
                    .swap(true, Ordering::Relaxed)
                {
                    sess.emit_model_verification(&turn_context, verifications)
                        .await;
                }
            }
            ResponseEvent::TurnModerationMetadata(metadata) => {
                sess.emit_turn_moderation_metadata(&turn_context, metadata)
                    .await;
            }
            // Merge-safety anchor: recognize provider assessments without restoring retired approval scoring.
            ResponseEvent::GuardianAssessment(_) => {}
            ResponseEvent::SafetyBuffering(buffering) => {
                sess.send_event(
                    &turn_context,
                    EventMsg::SafetyBuffering(SafetyBufferingEvent {
                        model: step_context.settings.model_info.slug.clone(),
                        use_cases: buffering.use_cases,
                        reasons: buffering.reasons,
                        show_buffering_ui: buffering.show_buffering_ui,
                        faster_model: buffering.faster_model,
                    }),
                )
                .await;
            }
            ResponseEvent::ServerReasoningIncluded(included) => {
                includes_reasoning = included;
            }
            ResponseEvent::RateLimits(snapshot) => {
                // Update internal state with latest rate limits, but defer sending until
                // token usage is available to avoid duplicate TokenCount events.
                sess.record_rate_limits_info(snapshot).await;
                should_emit_token_count = true;
            }
            ResponseEvent::ModelsEtag(etag) => {
                // Update internal state with latest models etag
                sess.services
                    .models_manager
                    .refresh_if_new_etag(etag, turn_context.config.http_client_factory())
                    .await;
            }
            ResponseEvent::Completed {
                response_id,
                token_usage,
                usage_metadata,
                end_turn,
                interrupted,
            } => {
                started_items.response_completed();
                response_completed = true;
                request_token_usage = token_usage.clone();
                sess.services
                    .analytics_events_client
                    .track_code_mode_tool_call(
                        codex_analytics::CodeModeToolCallFact::SamplingResponseCompleted {
                            thread_id: sess.thread_id.to_string(),
                            turn_id: turn_context.sub_id.clone(),
                            response_id: response_id.clone(),
                            tool_call_ids: std::mem::take(&mut analytics_tool_call_ids),
                        },
                    );
                flush_assistant_text_segments_all(
                    &sess,
                    &turn_context,
                    &mut assistant_message_stream_parsers,
                )
                .await;
                sess.record_observed_response_completed(
                    &turn_context,
                    &response_id,
                    token_usage.as_ref(),
                    usage_metadata.as_ref(),
                )
                .await;
                should_emit_token_count = true;
                should_emit_turn_diff = true;
                if let Err(failure) = acceptance
                    .accept_completed(
                        &sess,
                        &step_context,
                        token_usage.as_ref(),
                        includes_reasoning,
                        interrupted,
                        &cancellation_token,
                    )
                    .await
                {
                    break Err(failure);
                }
                // Merge-safety anchor: requesting a drain does not supersede an
                // admitted final. Conditional input still has to survive its hook.
                let human_cutoff = human_input.is_cancelled()
                    && (interrupted
                        || started_items.discarded_suffix()
                        || (drain != ResponseDrain::Open && !retained_final));
                // The mapper also sets end_turn=false for an interrupted terminal.
                let mailbox_interruption = interrupted && cause.draining_for_mailbox;
                if human_cutoff || (end_turn == Some(false) && !mailbox_interruption) {
                    cause.required = SamplingContinuation::Independent;
                }
                break Ok(SamplingRequestResult {
                    continuation: cause.completed(interrupted, retained_final),
                    last_agent_message,
                });
            }
            ResponseEvent::OutputTextDelta(delta) => {
                if let Some(active) = started_items.streaming_item_for_delta("OutputTextDelta") {
                    let item_id = active.id();
                    if matches!(active, TurnItem::AgentMessage(_)) {
                        let parsed = assistant_message_stream_parsers.parse_delta(&item_id, &delta);
                        emit_streamed_assistant_text_delta(&sess, &turn_context, &item_id, parsed)
                            .await;
                    } else {
                        let event = AgentMessageContentDeltaEvent {
                            thread_id: sess.thread_id.to_string(),
                            turn_id: turn_context.sub_id.clone(),
                            item_id,
                            delta,
                        };
                        sess.send_event(&turn_context, EventMsg::AgentMessageContentDelta(event))
                            .await;
                    }
                }
            }
            ResponseEvent::ToolCallInputDelta {
                item_id,
                call_id,
                delta,
            } => {
                if let Some(event) =
                    started_items.tool_delta(&turn_context, &item_id, call_id, &delta)
                {
                    sess.send_event(&turn_context, event).await;
                }
            }
            ResponseEvent::ReasoningSummaryDelta {
                delta,
                summary_index,
            } => {
                if uses_sequential_cutoff_reasoning_summaries {
                    continue;
                }
                if let Some(active) =
                    started_items.streaming_item_for_delta("ReasoningSummaryDelta")
                {
                    let event = ReasoningContentDeltaEvent {
                        thread_id: sess.thread_id.to_string(),
                        turn_id: turn_context.sub_id.clone(),
                        item_id: active.id(),
                        delta,
                        summary_index,
                    };
                    sess.send_event(&turn_context, EventMsg::ReasoningContentDelta(event))
                        .await;
                }
            }
            ResponseEvent::ReasoningSummaryPartAdded { summary_index } => {
                if uses_sequential_cutoff_reasoning_summaries {
                    continue;
                }
                if let Some(active) =
                    started_items.streaming_item_for_delta("ReasoningSummaryPartAdded")
                {
                    let event =
                        EventMsg::AgentReasoningSectionBreak(AgentReasoningSectionBreakEvent {
                            item_id: active.id(),
                            summary_index,
                        });
                    sess.send_event(&turn_context, event).await;
                }
            }
            ResponseEvent::ReasoningSummaryDone {
                item_id,
                text,
                summary_index,
            } => {
                if !uses_sequential_cutoff_reasoning_summaries {
                    continue;
                }
                let Some(active) = started_items.current_streamed() else {
                    continue;
                };
                if active.id() != item_id {
                    continue;
                }
                if summary_index > 0 {
                    sess.send_event(
                        &turn_context,
                        EventMsg::AgentReasoningSectionBreak(AgentReasoningSectionBreakEvent {
                            item_id: item_id.clone(),
                            summary_index,
                        }),
                    )
                    .await;
                }
                let event = ReasoningContentDeltaEvent {
                    thread_id: sess.thread_id.to_string(),
                    turn_id: turn_context.sub_id.clone(),
                    item_id,
                    delta: text,
                    summary_index,
                };
                sess.send_event(&turn_context, EventMsg::ReasoningContentDelta(event))
                    .await;
            }
            ResponseEvent::ReasoningContentDelta {
                delta,
                content_index,
            } => {
                if let Some(active) =
                    started_items.streaming_item_for_delta("ReasoningRawContentDelta")
                {
                    let event = ReasoningRawContentDeltaEvent {
                        thread_id: sess.thread_id.to_string(),
                        turn_id: turn_context.sub_id.clone(),
                        item_id: active.id(),
                        delta,
                        content_index,
                    };
                    sess.send_event(&turn_context, EventMsg::ReasoningRawContentDelta(event))
                        .await;
                }
            }
        }
    };
    if cancellation_token.is_cancelled() && !response_completed && can_interrupt {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        if let Some(interrupt) = stream.interrupt.take() {
            let _ = interrupt.send(codex_api::ResponseInterrupt::Cancel { deadline });
        }
    }
    drop(stream);
    if (drain != ResponseDrain::Open && human_input.is_cancelled())
        || started_items.discarded_suffix()
    {
        // Merge-safety anchor: a locally excluded suffix must not become a WebSocket continuation prefix.
        client_session.discard_response_continuation();
    }
    drop(sampling_span);
    drop(sampling_timing_guard);
    if let Some(finish_post_request) = finish_post_request {
        let (status, error) = match (response_completed, &outcome) {
            (true, _) => (ModelRequestStatus::Completed, None),
            (false, Err(SamplingFailure::Request(error)))
                if !matches!(error.details(), CodexErrorDetails::TurnAborted) =>
            {
                (ModelRequestStatus::Failed, Some(error.to_string()))
            }
            _ => (ModelRequestStatus::Cancelled, None),
        };
        finish_post_request(PostModelRequest {
            status,
            error,
            token_usage: request_token_usage,
        })
        .await;
    }
    flush_assistant_text_segments_all(&sess, &turn_context, &mut assistant_message_stream_parsers)
        .await;

    // Merge-safety anchor: drain tools under upstream timing/tracing, but retain accepted recovery failure precedence over drain cancellation.
    let drain_result = if in_flight.is_empty() {
        Ok(())
    } else {
        let _tool_blocking_timing_guard = turn_context
            .turn_timing_state
            .begin_tool_blocking(tool_runtime.batch_timing());
        let _tool_blocking_span = trace_span!(
            "codex.tool_blocking",
            codex.turn.phase = "tool_blocking",
            conversation.id = %sess.thread_id,
            turn.id = %turn_context.sub_id,
        );
        drain_in_flight(&mut in_flight, sess.clone(), &step_context).await
    };

    let outcome = match outcome {
        Err(SamplingFailure::RecoveryApplication(error)) => {
            // Completion accounted for usage before attempting the proof.
            sess.send_token_count_event(&turn_context).await;
            return Err(error);
        }
        Err(SamplingFailure::Request(error)) => Err(error),
        Ok(output) => Ok(output),
    };
    drain_result?;

    if should_emit_token_count {
        // A tool call such as request_user_input can intentionally pause the turn. Emit token
        // counts only after pending tools resolve so clients do not see progress events while the
        // turn is waiting on the user. This also needs to happen before returning cancellation so
        // token usage already recorded from the completed response is still persisted.
        sess.send_token_count_event(&turn_context).await;
    }

    if cancellation_token.is_cancelled() {
        return Err(CodexErr::TurnAborted);
    }

    if should_emit_turn_diff {
        let unified_diff = {
            let tracker = turn_diff_tracker.lock().await;
            tracker.get_unified_diff()
        };
        if let Some(unified_diff) = unified_diff {
            let msg = EventMsg::TurnDiff(TurnDiffEvent { unified_diff });
            sess.clone().send_event(&turn_context, msg).await;
        }
    }

    outcome
}

pub(crate) fn get_last_assistant_message_from_turn<'a>(
    responses: impl DoubleEndedIterator<Item = &'a ResponseItem>,
) -> Option<String> {
    for item in responses.rev() {
        if let Some(message) = last_assistant_message_from_item(item) {
            return Some(message);
        }
    }
    None
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
