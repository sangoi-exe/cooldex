use codex_history::CompactedItem;
use codex_history::CompactionResumeMetadata;
use codex_history::DynamicToolsSnapshot;
use codex_history::HandoffPreparation;
use codex_history::PostCompactRecoveryMarker;
use codex_history::ResponseItemEnvelope;
use codex_history::RolloutItem;
use codex_protocol::ResponseItemId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::TurnContextItem;
use codex_protocol::protocol::WorldStateItem;
use std::collections::HashMap;
use tokio_util::sync::CancellationToken;

use super::CompactionPrefix;
use super::Session;
use super::TurnContext;
use super::thread_settings;
use crate::agents_md_manager::StagedAgentsMd;
use crate::compact;
use crate::compact::CompactedHistoryMetadata;
use crate::compact_handoff::PreparedPreCompactHandoff;
use crate::context::ModelSwitchInstructions;
use crate::context::PostCompactRecoveryContext;
use crate::context::UserInstructions;
use crate::context::world_state::WorldStateSnapshot;
use crate::context_manager::HistoryReplacement;
use crate::state::AutoCompactWindowIds;
use crate::state::PostCompactRecoveryFailureClass;
use crate::state::PostCompactRecoveryIdentity;
use crate::state::PostCompactRecoveryRuntimeState;
use crate::state::ReasoningEffortPin;

pub(crate) enum CompactedHistoryInstallation<'a> {
    Complete {
        metadata: CompactedHistoryMetadata,
        prepared_handoff: Option<PreparedPreCompactHandoff>,
    },
    Prefix {
        prefix: CompactionPrefix,
        window_number: u64,
        window_ids: AutoCompactWindowIds,
        prepared_handoff: PreparedPreCompactHandoff,
        prefix_context: Vec<ResponseItem>,
        initial_context: Vec<ResponseItemEnvelope>,
        reset_world_state_sections: Vec<&'static str>,
        model_info: &'a ModelInfo,
        compaction_response_id: String,
        reviewer_compaction_hash: Option<String>,
        turn_context: &'a TurnContext,
        started_item: Option<&'a TurnItem>,
    },
}

impl From<CompactedHistoryMetadata> for CompactedHistoryInstallation<'_> {
    fn from(metadata: CompactedHistoryMetadata) -> Self {
        Self::Complete {
            metadata,
            prepared_handoff: None,
        }
    }
}

fn append_live_suffix(
    items: &mut Vec<ResponseItemEnvelope>,
    history: &[ResponseItemEnvelope],
    start: usize,
    rebuilt_model_context: bool,
) {
    let (prefix, suffix) = history.split_at(start);
    let calls = crate::tool_batch::missing_suffix_calls(
        prefix.iter().map(|entry| &entry.item),
        suffix.iter().map(|entry| &entry.item),
        items.iter().map(|entry| &entry.item),
    );
    for (index, source) in suffix.iter().enumerate() {
        // Compaction resets the effort pin. Old-window overrides have no item ID
        // and must not replace the new request's selected baseline.
        if matches!(source.item, ResponseItem::ConfigurationUpdate { .. }) {
            continue;
        }
        // Complete renders the current model again. Prefix starts from the earlier
        // snapshot, so its later model changes are still live.
        if rebuilt_model_context
            && let ResponseItem::Message {
                role,
                internal_chat_message_metadata_passthrough: Some(metadata),
                ..
            } = &source.item
            && role == "developer"
            && matches!(metadata.content_item_kinds.as_deref(), Some([kind]) if kind.as_str() == ModelSwitchInstructions::KIND)
        {
            continue;
        }
        if let Some(&call) = calls.get(&index) {
            items.push(prefix[call].clone());
        }
        let mut envelope = source.clone();
        if UserInstructions::retain_other_parts(&mut envelope.item) {
            items.push(envelope);
        }
    }
}

// Merge-safety anchor: a queued notify is not part of the recorded suffix yet.
// A bare call would be invalid if the checkpoint were resumed before the queue drains.
fn retain_pending_exec_pairs(
    items: &mut Vec<ResponseItemEnvelope>,
    history: &[ResponseItemEnvelope],
    mut needed: HashMap<String, Option<ResponseItemId>>,
    prepared_handoff: Option<&PreparedPreCompactHandoff>,
) -> CodexResult<()> {
    for item in items.iter() {
        if let ResponseItem::CustomToolCall { id, call_id, .. } = &item.item
            && needed
                .get(call_id)
                .is_some_and(|source| source.is_none() || source == id)
        {
            needed.remove(call_id);
        }
    }
    if needed.is_empty() {
        return Ok(());
    }

    let mut calls = HashMap::new();
    let mut retained = Vec::new();
    for (index, entry) in history.iter().enumerate() {
        match &entry.item {
            ResponseItem::CustomToolCall { id, call_id, .. }
                if needed
                    .get(call_id)
                    .is_some_and(|source| source.is_none() || source == id) =>
            {
                calls.insert(call_id, index);
            }
            ResponseItem::CustomToolCallOutput { call_id, .. } => {
                if let Some(call) = calls.remove(call_id) {
                    retained.extend([call, index]);
                    needed.remove(call_id);
                    if needed.is_empty() {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    // An earlier window may have already dropped the call. A late notification
    // carries its own source and restores it at recording, after the queue drains.
    if !calls.is_empty() || needed.values().any(Option::is_none) {
        return Err(CodexErr::Fatal(
            "queued exec notification has no complete source pair".into(),
        ));
    }
    // Multiple cells can yield in a different order from their original calls.
    retained.sort_unstable();
    let live_start = match prepared_handoff
        .and_then(PreparedPreCompactHandoff::undispatched_input_id)
    {
        Some(id) => compact::undispatched_input_index(items.iter().map(|entry| &entry.item), id)?,
        None => items.len(),
    };
    let before = items[..live_start]
        .iter()
        .rposition(|entry| super::post_compact_recovery::is_checkpoint(&entry.item))
        .unwrap_or(live_start);
    items.splice(
        before..before,
        retained.into_iter().map(|index| history[index].clone()),
    );
    Ok(())
}

impl Session {
    #[cfg(test)]
    pub(crate) async fn replace_compacted_history<'a>(
        &self,
        items: Vec<ResponseItemEnvelope>,
        reference_context_item: TurnContextItem,
        world_state_baseline: WorldStateSnapshot,
        metadata: impl Into<CompactedHistoryInstallation<'a>>,
    ) -> CodexResult<bool> {
        self.replace_compacted_history_inner(
            items,
            reference_context_item,
            world_state_baseline,
            /*staged*/ None,
            metadata.into(),
            /*cancellation_token*/ None,
        )
        .await
    }

    /// Installs a compaction checkpoint only while its originating task remains uncancelled after
    /// persistence-publication admission.
    pub(crate) async fn replace_compacted_history_for_task<'a>(
        &self,
        cancellation_token: &CancellationToken,
        items: Vec<ResponseItemEnvelope>,
        reference_context_item: TurnContextItem,
        world_state_baseline: WorldStateSnapshot,
        staged: Option<StagedAgentsMd<'_>>,
        metadata: impl Into<CompactedHistoryInstallation<'a>>,
    ) -> CodexResult<bool> {
        self.replace_compacted_history_inner(
            items,
            reference_context_item,
            world_state_baseline,
            staged,
            metadata.into(),
            Some(cancellation_token),
        )
        .await
    }

    pub(super) async fn replace_compacted_history_inner<'a>(
        &self,
        mut items: Vec<ResponseItemEnvelope>,
        reference_context_item: TurnContextItem,
        mut world_state_baseline: WorldStateSnapshot,
        mut staged: Option<StagedAgentsMd<'_>>,
        installation: CompactedHistoryInstallation<'a>,
        cancellation_token: Option<&CancellationToken>,
    ) -> CodexResult<bool> {
        // Merge-safety anchor: checkpoint only validated handoff text with its recovery identity after packet validation; publish the live history and cached packet only after that checkpoint succeeds.
        // Merge-safety anchor: take the settings-persistence permit before validating a
        // prepared source or building its recovery packet, then retain it through the durable
        // checkpoint and live publication so later settings cannot cross that boundary. Lifecycle
        // retirement cancels its exact task token under this permit, before a later publisher can
        // acquire it.
        let _settings_guard = thread_settings::acquire_persistence_lock(self).await;
        if cancellation_token.is_some_and(CancellationToken::is_cancelled) {
            return Err(CodexErr::TurnAborted);
        }
        // Merge-safety anchor: finalize a validated Prefix's live suffix and baseline before deriving the recovery boundary or any durable bytes; both modes publish a reserved window only after their shared checkpoint succeeds.
        let (metadata, prepared_handoff, started_item) = match installation {
            CompactedHistoryInstallation::Complete {
                metadata,
                prepared_handoff,
            } => {
                let state = self.state.lock().await;
                // Merge-safety anchor: carry the raw unsent suffix once, before goal deduplication and checkpoint identity.
                if let Some(id) = prepared_handoff
                    .as_ref()
                    .and_then(PreparedPreCompactHandoff::undispatched_input_id)
                {
                    let start = compact::undispatched_input_index(state.history.raw_items(), id)?;
                    append_live_suffix(
                        &mut items,
                        state.history.annotated_items(),
                        start,
                        /*rebuilt_model_context*/ true,
                    );
                }
                // Merge-safety anchor: only goals in the frozen handoff source are consumed; host goal updates accepted during preparation must survive ordinary replacement history.
                let input_goal_ids = prepared_handoff
                    .as_ref()
                    .map(|handoff| handoff.source().input_goal_ids())
                    .unwrap_or_default();
                // Goal publication holds this permit too, so newly accepted native goal edits cannot cross the final recovery boundary.
                let replacement_goal_ids = crate::context::UserGoalUpdate::message_ids(
                    items.iter().map(|envelope| &envelope.item),
                );
                items.extend(
                    state
                        .history
                        .annotated_items()
                        .iter()
                        .filter(|envelope| {
                            crate::context::UserGoalUpdate::message_text(&envelope.item).is_some()
                                && envelope.item.id().is_some_and(|id| {
                                    !input_goal_ids.contains(id)
                                        && !replacement_goal_ids.contains(id)
                                })
                        })
                        .cloned(),
                );
                (metadata, prepared_handoff, None)
            }
            CompactedHistoryInstallation::Prefix {
                prefix,
                window_number,
                window_ids,
                prepared_handoff,
                prefix_context,
                initial_context,
                reset_world_state_sections,
                model_info,
                compaction_response_id,
                reviewer_compaction_hash,
                turn_context,
                started_item,
            } => {
                let state = self.state.lock().await;
                // Validate immediately before slicing and replacing the captured prefix.
                if state.history.history_version() != prefix.generation
                    || state.history.annotated_items().len() < prefix.len
                    || self.services.model_client.auth_owner_generation()
                        != prefix.auth_owner_generation
                {
                    return Ok(false);
                }
                let suffix = &state.history.annotated_items()[prefix.len..];
                if let Some(id) = prepared_handoff.undispatched_input_id() {
                    compact::undispatched_input_index(
                        suffix.iter().map(|envelope| &envelope.item),
                        id,
                    )?;
                }
                if suffix.iter().any(|envelope| {
                    crate::compact_retained_tool_outputs::is_retained_tool_output(envelope)
                        || compact::is_real_user_or_agent_message(&envelope.item)
                }) {
                    items.extend(initial_context);
                } else {
                    items = compact::insert_initial_context_before_last_real_user_or_summary(
                        items,
                        initial_context,
                    );
                }
                items.splice(
                    0..0,
                    prefix_context.into_iter().map(ResponseItemEnvelope::new),
                );
                append_live_suffix(
                    &mut items,
                    state.history.annotated_items(),
                    prefix.len,
                    /*rebuilt_model_context*/ false,
                );
                // The suffix advances every other section through the live checkpoint.
                if let Some(checkpoint) = state.history.world_state_checkpoint() {
                    world_state_baseline = WorldStateSnapshot::from(&checkpoint.state)
                        .with_rendered_agents_md(world_state_baseline);
                }
                // Volatile sections must refresh in the new window even if their
                // previous messages and comparison state survived in the suffix.
                for section_id in reset_world_state_sections {
                    world_state_baseline.remove_section(section_id);
                }
                (
                    CompactedHistoryMetadata {
                        message: String::new(),
                        window_number,
                        window_ids,
                        compaction_response_id: Some(compaction_response_id),
                        compaction_model_hash: model_info.comp_hash.clone(),
                        reviewer_compaction_hash,
                    },
                    Some(prepared_handoff),
                    started_item.map(|item| (turn_context, item)),
                )
            }
        };
        if let Some(turn_id) = reference_context_item.turn_id.as_deref()
            && let Some(state) = self
                .input_queue
                .turn_state_for_sub_id(&self.active_turn, turn_id)
                .await
        {
            let pending = state.lock().await.pending_input.pending_exec_origins();
            if !pending.is_empty() {
                let session = self.state.lock().await;
                retain_pending_exec_pairs(
                    &mut items,
                    session.history.annotated_items(),
                    pending,
                    prepared_handoff.as_ref(),
                )?;
            }
        }
        crate::model_search::SearchOwner::checkpoint(
            &self.services.thread_extension_data,
            &mut items,
        );
        for envelope in &mut items {
            Self::assign_missing_response_item_id(&mut envelope.item);
        }
        let mcp_revision = self
            .services
            .executed_tool_calls
            .mcp_attribution_checkpoint(/*force*/ true)
            .and_then(|(attribution, revision)| {
                items.last_mut().map(|envelope| {
                    envelope.metadata.get_or_insert_default().mcp_attribution = Some(attribution);
                    revision
                })
            });
        let recovery_identity = if self.live_thread().is_some() {
            if items
                .iter()
                .any(|envelope| envelope.item.id().is_none_or(|id| id.is_empty()))
            {
                return Err(CodexErr::Fatal(
                    "compaction replacement history contains an item without a stable ID"
                        .to_string(),
                ));
            }
            let boundary_item_id = items
                .last()
                .and_then(|envelope| envelope.item.id())
                .map(ToString::to_string)
                .ok_or_else(|| {
                    CodexErr::Fatal(
                        "compaction replacement history has no stable boundary item".to_string(),
                    )
                })?;
            let first_live_item_id = prepared_handoff
                .as_ref()
                .and_then(PreparedPreCompactHandoff::undispatched_input_id);
            if let Some(id) = first_live_item_id {
                compact::undispatched_input_index(items.iter().map(|item| &item.item), id)?;
            }
            Some(PostCompactRecoveryIdentity {
                compaction_window_id: metadata.window_ids.window_id.to_string(),
                boundary_item_id,
                first_live_item_id: first_live_item_id.cloned(),
            })
        } else {
            None
        };
        if let Some(prepared_handoff) = prepared_handoff.as_ref()
            && !prepared_handoff.source().is_current_for(self).await?
        {
            return Err(CodexErr::Fatal(
                "prepared pre-compaction handoff source no longer matches live admitted prompt source"
                    .to_string(),
            ));
        }
        let recovery_packet = match (recovery_identity.as_ref(), prepared_handoff.as_ref()) {
            (Some(identity), Some(prepared_handoff)) => Some(
                PostCompactRecoveryContext::new(
                    &identity.compaction_window_id,
                    &identity.boundary_item_id,
                    prepared_handoff.handoff_text(),
                )
                .map_err(|error| {
                    CodexErr::Fatal(format!(
                        "failed to build post-compact handoff/recovery packet: {error}"
                    ))
                })?,
            ),
            (Some(_), None) | (None, Some(_)) | (None, None) => None,
        };
        if let Some(checkpoint) = items.iter_mut().rev().find(|envelope| {
            matches!(
                envelope.item,
                ResponseItem::Compaction { .. } | ResponseItem::ContextCompaction { .. }
            )
        }) {
            checkpoint
                .metadata
                .get_or_insert_default()
                .compaction_model_hash = metadata.compaction_model_hash;
        }
        // Merge-safety anchor: the forced MCP checkpoint gives every nonempty replacement a metadata sidecar; materialize its native default slots before cloning so live and persisted envelopes remain identical.
        for envelope in &mut items {
            envelope.metadata.get_or_insert_default();
        }
        let handoff_preparation = prepared_handoff
            .as_ref()
            .map(PreparedPreCompactHandoff::handoff_preparation)
            .unwrap_or(HandoffPreparation::NotAttempted);
        let mut compacted_item = CompactedItem {
            message: metadata.message,
            replacement_history: Some(items.clone()),
            retained_context: None,
            guardian_history: None,
            mcp_resource_origins: self.services.mcp_runtime.resource_origin_checkpoint(),
            window_number: Some(metadata.window_number),
            first_window_id: Some(metadata.window_ids.first_window_id.to_string()),
            previous_window_id: metadata
                .window_ids
                .previous_window_id
                .map(|id| id.to_string()),
            window_id: Some(metadata.window_ids.window_id.to_string()),
            post_compact_recovery: recovery_identity.as_ref().map(|identity| {
                PostCompactRecoveryMarker {
                    boundary_item_id: identity.boundary_item_id.clone(),
                    first_live_item_id: identity.first_live_item_id.clone(),
                    handoff_preparation,
                    handoff_text: prepared_handoff
                        .as_ref()
                        .and_then(PreparedPreCompactHandoff::handoff_text)
                        .map(str::to_string),
                }
            }),
            compaction_response_id: metadata.compaction_response_id,
            latest_token_usage_record: None,
            resume_metadata: None,
        };

        // Merge-safety anchor: derive Guardian, retained-context and complete WorldState metadata from a private history snapshot before durable append; publish them together only after the live checkpoint succeeds, retaining the no-live in-memory path.
        let (guardian_history, retained_context, latest_token_usage_record, resume_metadata) = {
            let state = self.state.lock().await;
            let mut compacted_history = state.clone_history();
            compacted_history
                .replace_compacted(items.clone(), metadata.reviewer_compaction_hash.as_deref());
            compacted_history.set_world_state_baseline(world_state_baseline.clone());
            (
                compacted_history.guardian_history_checkpoint(),
                compacted_history.retained_context().clone(),
                state.latest_token_usage_record.clone(),
                CompactionResumeMetadata {
                    dynamic_tools: Some(Box::new(DynamicToolsSnapshot {
                        thread_id: self.thread_id(),
                        tools: state.persisted_dynamic_tools.to_vec(),
                    })),
                    multi_agent_version: self.multi_agent_version(),
                    last_started_turn_id: state.last_started_turn_id.clone(),
                    turn_attribution: state.turn_attribution.clone(),
                    previous_turn_settings: state.previous_turn_settings(),
                },
            )
        };
        compacted_item.guardian_history = guardian_history;
        compacted_item.retained_context = Some(retained_context);
        compacted_item.latest_token_usage_record = latest_token_usage_record;
        compacted_item.resume_metadata = Some(resume_metadata);
        let rollout_items = [
            RolloutItem::Compacted(Box::new(compacted_item)),
            RolloutItem::WorldState(WorldStateItem::full(
                world_state_baseline.clone().into_object(),
            )),
            RolloutItem::TurnContext(reference_context_item.clone()),
            // The frozen turn context must not override current settings in persisted metadata.
            RolloutItem::EventMsg(thread_settings::applied_event(self).await),
        ];

        let live_recovery = {
            let mut state = self.state.lock().await;
            if let Some(failure) = state.post_compact_recovery.blocked_failure() {
                return Err(CodexErr::Fatal(format!(
                    "post-compact recovery is blocked: {failure}"
                )));
            }
            if let Some(recovery_identity) = recovery_identity {
                if !state
                    .can_install_auto_compact_window(metadata.window_number, metadata.window_ids)
                {
                    return Err(CodexErr::Fatal(
                        "prepared auto-compact window no longer matches live session state"
                            .to_string(),
                    ));
                }
                Some((
                    recovery_identity,
                    recovery_packet,
                    items,
                    reference_context_item,
                    world_state_baseline,
                ))
            } else {
                if !state.install_auto_compact_window(metadata.window_number, metadata.window_ids) {
                    return Err(CodexErr::Fatal(
                        "prepared auto-compact window no longer matches live session state"
                            .to_string(),
                    ));
                }
                state.replace_annotated_history(
                    items,
                    Some(reference_context_item),
                    HistoryReplacement::Compaction {
                        reviewer_compaction_hash: metadata.reviewer_compaction_hash.clone(),
                    },
                );
                // A writerless installation supersedes any recovery inherited from the previous window.
                state.post_compact_recovery = PostCompactRecoveryRuntimeState::Absent;
                state.reasoning_effort_pin = ReasoningEffortPin::Compacted;
                state.history.set_world_state_baseline(world_state_baseline);
                if let Some(staged) = staged.take() {
                    staged.publish();
                }
                state.queue_pending_session_start_source(codex_hooks::SessionStartSource::Compact);
                None
            }
        };
        if let Some((turn_context, item)) = started_item {
            self.emit_turn_item_started(turn_context, item).await;
        }
        let Some((
            recovery_identity,
            recovery_packet,
            items,
            reference_context_item,
            world_state_baseline,
        )) = live_recovery
        else {
            if self.persist_rollout_items(&rollout_items).await.is_ok()
                && let Some(revision) = mcp_revision
            {
                self.services
                    .executed_tool_calls
                    .mark_mcp_attribution_persisted(revision);
            }
            return Ok(true);
        };
        let live_thread = self
            .live_thread_for_persistence("install compacted history")
            .map_err(|error| CodexErr::Fatal(error.to_string()))?;
        if let Err(error) = live_thread.install_compaction(&rollout_items).await {
            let mut state = self.state.lock().await;
            state
                .post_compact_recovery
                .block(PostCompactRecoveryFailureClass::CanonicalPersistenceIndeterminate);
            return Err(CodexErr::Fatal(format!(
                "failed to durably install compacted history: {error}"
            )));
        }
        {
            let mut state = self.state.lock().await;
            if !state.install_auto_compact_window(metadata.window_number, metadata.window_ids) {
                state
                    .post_compact_recovery
                    .block(PostCompactRecoveryFailureClass::CanonicalPersistenceIndeterminate);
                return Err(CodexErr::Fatal(
                    "durable compaction could not be installed into live session state".to_string(),
                ));
            }
            state.replace_annotated_history(
                items,
                Some(reference_context_item),
                HistoryReplacement::Compaction {
                    reviewer_compaction_hash: metadata.reviewer_compaction_hash,
                },
            );
            state.reasoning_effort_pin = ReasoningEffortPin::Compacted;
            state.history.set_world_state_baseline(world_state_baseline);
            if let Some(staged) = staged {
                staged.publish();
            }
            state.post_compact_recovery = match recovery_packet {
                Some(packet) => {
                    PostCompactRecoveryRuntimeState::pending_with_packet(recovery_identity, packet)
                }
                None => PostCompactRecoveryRuntimeState::pending(recovery_identity, None),
            };
            state.queue_pending_session_start_source(codex_hooks::SessionStartSource::Compact);
        }
        if let Some(revision) = mcp_revision {
            self.services
                .executed_tool_calls
                .mark_mcp_attribution_persisted(revision);
        }
        Ok(true)
    }
}
