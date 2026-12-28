use codex_context_fragments::set_annotated_content;
use codex_context_fragments::to_annotated_content;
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
use codex_protocol::protocol::TurnContextItem;
use codex_protocol::protocol::WorldStateItem;
use tokio_util::sync::CancellationToken;

use super::CompactionPrefix;
use super::Session;
use super::TurnContext;
use super::thread_settings;
use crate::agents_md_manager::StagedAgentsMd;
use crate::compact;
use crate::compact::CompactedHistoryMetadata;
use crate::compact_handoff::PreparedPreCompactHandoff;
use crate::context::BaseInstructionsFragment;
use crate::context::ModelInstructions;
use crate::context::ModelSwitchInstructions;
use crate::context::PostCompactRecoveryContext;
use crate::context::UserInstructions;
use crate::context::world_state::IncrementalToolsHint;
use crate::context::world_state::RemovedTools;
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

fn regenerated_fragment(kind: &str) -> bool {
    matches!(
        kind,
        ModelSwitchInstructions::KIND
            | ModelInstructions::KIND
            | BaseInstructionsFragment::KIND
            | IncrementalToolsHint::KIND
            | RemovedTools::KIND
    )
}

pub(super) fn world_state_entry(item: ResponseItem) -> ResponseItemEnvelope {
    let generated = match &item {
        ResponseItem::AdditionalTools { .. } => true,
        ResponseItem::Message {
            role,
            internal_chat_message_metadata_passthrough: Some(data),
            ..
        } if role == "developer" => data
            .content_item_kinds
            .as_deref()
            .is_some_and(|kinds| kinds.iter().any(|kind| regenerated_fragment(kind.as_str()))),
        _ => false,
    };
    let mut entry = ResponseItemEnvelope::new(item);
    if generated {
        entry.metadata.get_or_insert_default().generated_world_state = true;
    }
    entry
}

// Merge-safety anchor: a client can inject the same item or kind as the runtime. Only
// strip regenerated parts of a world-state update; preserve its other contributions.
fn retain_non_regenerated_context(envelope: &mut ResponseItemEnvelope) -> bool {
    if !envelope
        .metadata
        .as_ref()
        .is_some_and(|metadata| metadata.generated_world_state)
    {
        return true;
    }
    match &envelope.item {
        ResponseItem::AdditionalTools { .. } => return false,
        ResponseItem::Message { role, .. } if role == "developer" => {}
        _ => return true,
    }
    let Some(mut parts) = to_annotated_content(&mut envelope.item) else {
        unreachable!("annotated content is available for every message");
    };
    parts.retain(|part| !regenerated_fragment(part.kind().as_str()));
    if parts.is_empty() {
        return false;
    }
    set_annotated_content(&mut envelope.item, parts);
    true
}

fn append_live_suffix(
    items: &mut Vec<ResponseItemEnvelope>,
    history: &[ResponseItemEnvelope],
    start: usize,
    rebuilt_model_context: bool,
) {
    let (prefix, suffix) = history.split_at(start);
    let calls = crate::tool_batch::missing_suffix_calls(prefix, suffix, items);
    for (index, source) in suffix.iter().enumerate() {
        // Compaction resets the effort pin. Old-window overrides have no item ID
        // and must not replace the new request's selected baseline.
        if matches!(source.item, ResponseItem::ConfigurationUpdate { .. }) {
            continue;
        }
        if let Some(&call) = calls.get(&index) {
            items.push(prefix[call].clone());
        }
        let mut envelope = source.clone();
        // Prefix starts from the earlier snapshot; its later model and catalog changes are still live.
        if (!rebuilt_model_context || retain_non_regenerated_context(&mut envelope))
            && UserInstructions::retain_other_parts(&mut envelope.item)
        {
            items.push(envelope);
        }
    }
}

// Merge-safety anchor: queued notifications are live, but their closed source pairs are historical.
fn insert_historical_pairs(
    items: &mut Vec<ResponseItemEnvelope>,
    retained: Vec<ResponseItemEnvelope>,
    first_live_item_id: Option<&ResponseItemId>,
) -> CodexResult<bool> {
    if retained.is_empty() {
        return Ok(false);
    }
    let live_start = match first_live_item_id {
        Some(id) => compact::undispatched_input_index(items.iter().map(|entry| &entry.item), id)?,
        None => items.len(),
    };
    let before = items[..live_start]
        .iter()
        .rposition(|entry| super::post_compact_recovery::is_checkpoint(&entry.item))
        .unwrap_or(live_start);
    let after_replacement = before == items.len();
    items.splice(before..before, retained);
    Ok(after_replacement)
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
        let input_goal_ids = match &installation {
            CompactedHistoryInstallation::Complete {
                prepared_handoff, ..
            } => prepared_handoff.as_ref(),
            CompactedHistoryInstallation::Prefix {
                prepared_handoff, ..
            } => Some(prepared_handoff),
        }
        .map(|handoff| handoff.source().input_goal_ids())
        .unwrap_or_default();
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
                        reviewer_compaction_hash,
                    },
                    Some(prepared_handoff),
                    started_item.map(|item| (turn_context, item)),
                )
            }
        };
        // Merge-safety anchor: a goal accepted after capture is live even when the handoff has no note.
        let first_live_item_id = prepared_handoff.as_ref().and_then(|handoff| {
            handoff.undispatched_input_id().cloned().or_else(|| {
                items.iter().find_map(|entry| {
                    crate::context::UserGoalUpdate::message_text(&entry.item)?;
                    entry
                        .item
                        .id()
                        .filter(|id| !input_goal_ids.contains(*id))
                        .cloned()
                })
            })
        });
        let mut after_replacement = false;
        if let Some(turn_id) = reference_context_item.turn_id.as_deref()
            && let Some(state) = self
                .input_queue
                .turn_state_for_sub_id(&self.active_turn, turn_id)
                .await
        {
            let pending = state.lock().await.pending_input.pending_exec_origins();
            if !pending.is_empty() {
                let session = self.state.lock().await;
                let retained = crate::tool_batch::pending_exec_pairs(
                    &items,
                    session.history.annotated_items(),
                    pending,
                )?;
                after_replacement =
                    insert_historical_pairs(&mut items, retained, first_live_item_id.as_ref())?;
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
            if let Some(id) = first_live_item_id.as_ref() {
                compact::undispatched_input_index(items.iter().map(|item| &item.item), id)?;
            }
            Some(PostCompactRecoveryIdentity {
                compaction_window_id: metadata.window_ids.window_id.to_string(),
                boundary_item_id,
                first_live_item_id,
                after_replacement,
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
                    after_replacement: identity.after_replacement,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::ContextualUserFragment;
    use crate::context::DeveloperInstructions;
    use codex_protocol::models::ContentItemMetadata;
    use pretty_assertions::assert_eq;
    use std::sync::Arc;

    #[test]
    fn repeated_provider_id_preserves_each_native_exec_across_rollover() {
        use crate::context_manager::ContextManager;
        use crate::tool_batch::pending_exec_origins;
        use crate::tool_batch::pending_exec_pairs;
        use codex_utils_output_truncation::TruncationPolicy;
        use serde_json::json;

        let call = |id: &str| -> ResponseItem {
            serde_json::from_value(json!({
                "type":"custom_tool_call", "id":id, "call_id":"reused","name":"exec",
                "input":format!("await {id}()")
            }))
            .unwrap()
        };
        let output = |id: &str| {
            ResponseItemEnvelope::new(serde_json::from_value(json!({
            "type":"custom_tool_call_output", "id":id, "call_id":"reused", "name":"exec","output":id
        })).unwrap())
        };
        let mut history = ContextManager::new();
        let mut pending = Vec::new();
        let policy = TruncationPolicy::Tokens(128);
        for id in ["first", "second"] {
            let source = call(id);
            let mut yielded = output(&format!("{id}_yield"));
            yielded.metadata.get_or_insert_default().exec_source_item_id = source.id().cloned();
            history.record_annotated_items(
                &mut [ResponseItemEnvelope::new(source.clone()), yielded],
                policy,
            );
            let mut notify = output(&format!("{id}_later"));
            notify
                .metadata
                .get_or_insert_default()
                .exec_notification_origin = Some(Arc::new(source));
            pending.push(notify);
        }
        pending.reverse();
        let baseline = history.annotated_items().to_vec();
        assert_eq!(
            pending_exec_pairs(&[], &baseline, pending_exec_origins(pending.iter())).unwrap(),
            baseline
        );
        for (index, notification) in pending.iter().enumerate() {
            let start = if index == 0 { 2 } else { 0 };
            let pair = pending_exec_pairs(
                &[],
                &baseline,
                pending_exec_origins(std::iter::once(notification)),
            )
            .unwrap();
            assert_eq!(pair, baseline[start..start + 2]);
        }
        history.record_annotated_items(&mut pending, policy);
        assert!(pending.iter().all(|item| {
            item.metadata
                .as_ref()
                .unwrap()
                .exec_notification_origin
                .is_none()
        }));
        let mut installed = Vec::new();
        append_live_suffix(
            &mut installed,
            history.annotated_items(),
            baseline.len(),
            true,
        );
        assert_eq!(
            installed,
            [
                baseline[2].clone(),
                pending[0].clone(),
                baseline[0].clone(),
                pending[1].clone()
            ]
        );

        let orphan = output("unknown");
        let unresolved = pending_exec_origins(std::iter::once(&orphan));
        assert!(pending_exec_pairs(&[], &[], unresolved).is_err());
    }

    #[test]
    fn complete_rebuilds_only_generated_model_and_catalog_parts_while_prefix_keeps_diffs() {
        let guidance = DeveloperInstructions::new("other tool guidance")
            .with_metadata(ContentItemMetadata::tool(None));
        let namespace = IncrementalToolsHint("namespace guidance".into()).with_metadata(
            ContentItemMetadata::tool(Some("functions".to_string().into())),
        );
        let mixed = codex_context_fragments::message_from_parts(
            "developer",
            vec![
                namespace.render_fragment().into_parts().1,
                guidance.render_fragment().into_parts().1,
            ],
        );
        let catalog = ResponseItem::AdditionalTools {
            id: None,
            role: "developer".into(),
            tools: Arc::from([serde_json::json!({"name":"lookup","type":"function"})]),
        };
        let switch = ContextualUserFragment::into(ModelSwitchInstructions::new("model switch"));
        let injected = [
            ResponseItemEnvelope::new(switch.clone()),
            ResponseItemEnvelope::new(catalog.clone()),
            ResponseItemEnvelope::new(mixed.clone()),
        ];
        let generated = world_state_entry;
        let mut history = vec![
            generated(switch),
            generated(ContextualUserFragment::into(BaseInstructionsFragment(
                "base".into(),
            ))),
            generated(ContextualUserFragment::into(ModelInstructions {
                model: Some("next".into()),
                instructions: Some("new instructions".into()),
            })),
            generated(catalog),
            generated(ContextualUserFragment::into(IncrementalToolsHint(
                "changed entry".into(),
            ))),
            generated(ContextualUserFragment::into(RemovedTools::exec(vec![
                "gone".into(),
            ]))),
            generated(mixed),
        ];
        history.extend(injected.clone());
        let mut prefix = Vec::new();
        append_live_suffix(&mut prefix, &history, 0, false);
        assert_eq!(prefix, history);
        let mut complete = Vec::new();
        append_live_suffix(&mut complete, &history, 0, true);
        assert_eq!(complete[0].item, ContextualUserFragment::into(guidance));
        assert_eq!(&complete[1..], &injected);
    }
}
