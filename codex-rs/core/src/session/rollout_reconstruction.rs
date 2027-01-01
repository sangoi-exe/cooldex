use super::*;
use crate::context::world_state::WorldStateSnapshot;
use crate::context_manager::is_user_turn_boundary;
use codex_history::ResponseItemEnvelope;
use codex_history::TurnAttribution;
use codex_protocol::protocol::SessionContextWindow;
use codex_utils_output_truncation::TruncationPolicy;
use uuid::Uuid;

mod fork_rollbacks;
mod post_compact_recovery;

use fork_rollbacks::ForkRollbacks;
use post_compact_recovery::PostCompactRecoveryReplayItem;
use post_compact_recovery::RecoveryDisposition;
use post_compact_recovery::RecoverySelection;
pub(crate) use post_compact_recovery::identity_from_compaction;
use post_compact_recovery::select_recovery;

// Return value of `Session::reconstruct_history_from_rollout`, bundling the rebuilt history with
// the resume/fork hydration metadata derived from the same replay.
#[derive(Debug, PartialEq)]
pub(crate) struct RolloutReconstruction {
    pub(super) history: Vec<ResponseItemEnvelope>,
    pub(crate) retained_context: codex_history::RetainedContext,
    pub(super) guardian_history: Option<codex_history::GuardianHistoryCheckpoint>,
    pub(super) last_started_turn_id: Option<String>,
    pub(super) previous_turn_settings: Option<PreviousTurnSettings>,
    pub(super) reference_context_item: Option<TurnContextItem>,
    pub(super) turn_attribution: Option<TurnAttribution>,
    pub(super) world_state_baseline: Option<WorldStateSnapshot>,
    pub(super) window_number: u64,
    pub(super) first_window_id: Option<Uuid>,
    pub(super) previous_window_id: Option<Uuid>,
    pub(super) window_id: Option<Uuid>,
    pub(super) latest_surviving_compaction_index: Option<usize>,
    pub(super) post_compact_recovery: crate::state::PostCompactRecoveryRuntimeState,
}

#[derive(Debug, Clone, Copy)]
struct ReconstructedWindow {
    number: u64,
    first_id: Option<Uuid>,
    previous_id: Option<Uuid>,
    id: Option<Uuid>,
}

#[derive(Debug, Default)]
enum TurnReferenceContextItem {
    /// No `TurnContextItem` has been seen for this replay span yet.
    ///
    /// This differs from `Cleared`: `NeverSet` means there is no evidence this turn ever
    /// established a baseline, while `Cleared` means a baseline existed and a later compaction
    /// invalidated it. Only the latter must emit an explicit clearing segment for resume/fork
    /// hydration.
    #[default]
    NeverSet,
    /// A previously established baseline was invalidated by later compaction.
    Cleared,
    /// The latest baseline established by this replay span.
    Latest(Box<TurnContextItem>),
}

#[derive(Debug, Clone, Copy)]
// Merge-safety anchor: one selected checkpoint and its replay tail form the canonical surviving
// history base. The latest surviving legacy compaction can supersede recovery without replacing that base.
struct ReplayCheckpoint<'a> {
    item: &'a RolloutItem,
    compacted: &'a CompactedItem,
    suffix: &'a [RolloutItem],
    index: usize,
}

/// Selects the newest compaction that can safely bound replay.
///
/// Returns `None` when reconstruction must replay all supplied items, either because there is no
/// compaction or the newest compaction cannot bound replay.
fn select_input_compaction(rollout_items: &[RolloutItem]) -> Option<ReplayCheckpoint<'_>> {
    // Only the newest compaction can bound replay. If it is incomplete, an older compaction
    // cannot replace the history or window state that the newer one may have changed.
    let (index, item, compacted) =
        rollout_items
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, item)| match item {
                RolloutItem::Compacted(compacted) => Some((index, item, compacted)),
                _ => None,
            })?;
    // Merge-safety anchor: a numbered replacement bounds replay even without optional resume metadata.
    // SAFETY: input-only checkpoint facts; an incomplete newest record requires full replay.
    unsafe {
        core::arch::asm!(
            "test {replacement}, {numbered}",
            "jz {full}",
            replacement = in(reg_byte) u8::from(compacted.replacement_history.is_some()),
            numbered = in(reg_byte) u8::from(compacted.window_number.is_some()),
            full = label { return None; },
            options(nomem, nostack),
        );
    }
    Some(ReplayCheckpoint {
        item,
        compacted,
        suffix: &rollout_items[index + 1..],
        index,
    })
}

#[derive(Debug, Default)]
struct ActiveReplaySegment<'a> {
    turn_id: Option<String>,
    turn_completed: bool,
    counts_as_user_turn: bool,
    previous_turn_settings: Option<PreviousTurnSettings>,
    reference_context_item: TurnReferenceContextItem,
    turn_attribution: Option<TurnAttribution>,
    world_state_replay: Vec<&'a RolloutItem>,
    window: Option<ReconstructedWindow>,
    post_compact_recovery_replay: Vec<(usize, &'a RolloutItem)>,
}

impl ActiveReplaySegment<'_> {
    fn take_checkpoint_attribution(&mut self, checkpoint: &mut Option<TurnAttribution>) {
        if checkpoint.as_ref().is_some_and(|attribution| {
            self.turn_id
                .as_ref()
                .is_none_or(|id| id == &attribution.turn_id)
        }) {
            // Consume a matching checkpoint even when rollback discards this segment.
            self.turn_attribution = self.turn_attribution.take().or(checkpoint.take());
        }
    }
}

fn turn_ids_are_compatible(active_turn_id: Option<&str>, item_turn_id: Option<&str>) -> bool {
    active_turn_id
        .is_none_or(|turn_id| item_turn_id.is_none_or(|item_turn_id| item_turn_id == turn_id))
}

#[expect(
    clippy::too_many_arguments,
    reason = "the same reverse segment drives history, hydration, recovery and optional fork projection"
)]
fn finalize_active_segment<'a>(
    active_segment: ActiveReplaySegment<'a>,
    trace: Option<&mut ForkRollbacks<'_>>,
    previous_turn_settings: &mut Option<PreviousTurnSettings>,
    reference_context_item: &mut TurnReferenceContextItem,
    world_state_replay: &mut Vec<&'a RolloutItem>,
    post_compact_recovery_replay: &mut Vec<PostCompactRecoveryReplayItem<'a>>,
    window: &mut Option<ReconstructedWindow>,
    pending_rollback_turns: &mut usize,
) -> Option<TurnAttribution> {
    // Merge-safety anchor: one reverse debit drives both survival and projected ownership.
    // SAFETY: only read registers. Rust records ownership before applying the debit.
    unsafe {
        core::arch::asm!(
            "test {pending}, {pending}",
            "jz {survive}",
            "test {counts}, {counts}",
            "jz {skip}",
            "jmp {charge}",
            pending = in(reg) *pending_rollback_turns,
            counts = in(reg_byte) u8::from(active_segment.counts_as_user_turn),
            survive = label {
                if let Some(trace) = trace {
                    trace.finish_survivor();
                }
            },
            skip = label {
                if let Some(trace) = trace {
                    trace.discard_segment(*pending_rollback_turns, false);
                }
                return None;
            },
            charge = label {
                if let Some(trace) = trace {
                    trace.discard_segment(*pending_rollback_turns, true);
                }
                *pending_rollback_turns -= 1;
                return None;
            },
            options(noreturn, nomem, nostack),
        );
    }

    let recovery_turn_id = active_segment.turn_id.clone();
    // Full world-state snapshots are persisted after installing initial context. They still
    // establish a baseline when a child fork removes the parent turn's agent message. Do not
    // count these context-only segments as user turns for rollback, or use a snapshot from
    // before the segment's latest compaction.
    let has_context_baseline = active_segment.counts_as_user_turn
        || active_segment
            .world_state_replay
            .iter()
            .take_while(|item| !matches!(item, RolloutItem::Compacted(_)))
            .any(|item| matches!(item, RolloutItem::WorldState(state) if state.full));
    world_state_replay.extend(active_segment.world_state_replay);
    post_compact_recovery_replay.extend(
        active_segment
            .post_compact_recovery_replay
            .into_iter()
            .map(|(index, item)| {
                PostCompactRecoveryReplayItem::new(index, item, recovery_turn_id.clone())
            }),
    );

    if window.is_none() {
        *window = active_segment.window;
    }

    // Restore settings from the newest surviving context baseline.
    if previous_turn_settings.is_none() && has_context_baseline {
        *previous_turn_settings = active_segment.previous_turn_settings;
    }

    // `reference_context_item` comes from the newest surviving context baseline, or
    // from a surviving compaction that explicitly cleared that baseline.
    if matches!(reference_context_item, TurnReferenceContextItem::NeverSet)
        && (has_context_baseline
            || matches!(
                active_segment.reference_context_item,
                TurnReferenceContextItem::Cleared
            ))
    {
        *reference_context_item = active_segment.reference_context_item;
    }
    // Automatic turns can persist attribution without establishing a model-context baseline.
    // Select recovery metadata from the same surviving segments, independently of that baseline.
    active_segment.turn_attribution
}

#[cfg(test)]
pub(crate) async fn prepare_consumed_recovery_for_test(
    session: &Session,
    input: &mut Vec<ResponseItem>,
) {
    assert!(
        session
            .prepare_post_compact_recovery(input)
            .await
            .expect("prepare consumed recovery")
            .is_none()
    );
}

#[cfg(test)]
pub(crate) async fn project_forked_recovery_for_test(
    session: &Session,
    source_window: &str,
) -> Vec<ResponseItem> {
    let turn = session.new_default_turn().await;
    let window = session
        .state
        .lock()
        .await
        .auto_compact_window_ids()
        .window_id
        .to_string();
    assert_ne!(window, source_window);
    let mut input = session
        .clone_history()
        .await
        .for_prompt(
            &turn.model_info().input_modalities,
            session.services.image_store.as_ref(),
        )
        .await;
    if let Some(identity) = session
        .prepare_post_compact_recovery(&mut input)
        .await
        .expect("prepare inherited recovery")
    {
        assert_eq!(identity.compaction_window_id, window);
    }
    input
}

impl Session {
    pub(super) async fn reconstruct_history_from_rollout(
        &self,
        turn_context: &TurnContext,
        rollout_items: &[RolloutItem],
    ) -> RolloutReconstruction {
        ContextManager::reconstruct_rollout(
            rollout_items,
            ContextManager::for_session(
                turn_context.root_capabilities_restricted,
                &turn_context.config.features,
            ),
            turn_context.model_info().truncation_policy.into(),
        )
    }
}

struct SurvivingReplay<'a> {
    history_checkpoint: Option<ReplayCheckpoint<'a>>,
    recovery: RecoverySelection,
    last_started_turn_id: Option<String>,
    previous_turn_settings: Option<PreviousTurnSettings>,
    reference_context_item: TurnReferenceContextItem,
    turn_attribution: Option<TurnAttribution>,
    world_state_replay: Vec<&'a RolloutItem>,
    window: Option<ReconstructedWindow>,
}

pub(crate) struct ForkRecovery {
    pub(crate) checkpoint_index: usize,
    pub(crate) application_indices: Vec<usize>,
    pub(crate) rollback_projected: bool,
}

#[derive(Default)]
pub(crate) struct ForkProjection {
    pub(crate) recovery: Option<ForkRecovery>,
    pub(crate) legacy_expectation: Option<LegacyReplayExpectation>,
}

pub(crate) struct LegacyReplayExpectation {
    turn_attribution: Option<TurnAttribution>,
    replacement_ordinal: Option<usize>,
    recovery: RecoveryDisposition,
}

// Sanitation preserves physical replacements in order, but shifts their record
// indices. A legacy rebuild is not a replacement and window IDs need not be unique.
fn replacement_ordinal(
    items: &[RolloutItem],
    selected: usize,
    retained: impl Fn(usize) -> bool,
) -> usize {
    items[..selected]
        .iter()
        .enumerate()
        .filter(|(index, item)| {
            matches!(item, RolloutItem::Compacted(record) if record.replacement_history.is_some())
                && retained(*index)
        })
        .count()
}

impl LegacyReplayExpectation {
    // Merge-safety anchor: losing a counting message can change the legacy
    // rebuild's preimage even when a newer turn masks the transferred debit.
    pub(crate) fn validate(
        self,
        child: &[RolloutItem],
    ) -> Result<(), crate::state::PostCompactRecoveryFailureClass> {
        let surviving = ContextManager::surviving_replay(child, None);
        let (recovery, state) = surviving.recovery.effective?;
        let replacement = surviving
            .history_checkpoint
            .map(|base| replacement_ordinal(child, base.index, |_| true));
        // SAFETY: only exact comparisons and scalar disposition tags cross the branch.
        unsafe {
            core::arch::asm!(
                "test {attribution}, {replacement}",
                "jz {reject}",
                "cmp {child}, {parent}",
                "jne {reject}",
                attribution = in(reg_byte) u8::from(surviving.turn_attribution == self.turn_attribution),
                replacement = in(reg_byte) u8::from(replacement == self.replacement_ordinal),
                child = in(reg_byte) recovery as u8,
                parent = in(reg_byte) self.recovery as u8,
                reject = label { return Err(crate::state::PostCompactRecoveryFailureClass::BoundaryMismatch); },
                options(nomem, nostack),
            );
        }
        // Merge-safety anchor: a rebound proof can name a retained item that a subsequent legacy rebuild omits.
        if let Some(identity) = state.prompt_identity()? {
            let mut history = ContextManager::new();
            history.replay_model_history(
                child,
                surviving.history_checkpoint,
                TruncationPolicy::Bytes(usize::MAX),
                None,
            );
            super::post_compact_recovery::recovery_landmarks(history.raw_items(), identity)?;
        }
        Ok(())
    }
}

/// Identify the original application records, not just their IDs: a rollback can discard one occurrence.
pub(crate) fn fork_recovery(
    items: &mut [RolloutItem],
    keep: impl Fn(&RolloutItem, &ResponseItem) -> bool,
    sanitize_developer: impl Fn(&mut ResponseItemEnvelope) -> bool,
    discarded: &mut HashSet<usize>,
) -> Result<ForkProjection, crate::state::PostCompactRecoveryFailureClass> {
    let last_rollback = items.iter().rposition(|item| {
        matches!(item, RolloutItem::EventMsg(EventMsg::ThreadRolledBack(rollback)) if rollback.num_turns > 0)
    });
    if last_rollback.is_none()
        && !items.iter().any(|item| {
            matches!(item, RolloutItem::Compacted(record) if record.post_compact_recovery.is_some())
                || matches!(item, RolloutItem::PostCompactRecoveryApplied(_))
        })
    {
        return Ok(ForkProjection::default());
    }
    let mut trace =
        last_rollback.map(|index| ForkRollbacks::new(&keep, &sanitize_developer, index));
    let surviving = ContextManager::surviving_replay(items, trace.as_mut());
    let (recovery, _) = surviving.recovery.effective?;
    let mut source = surviving
        .recovery
        .checkpoint_index
        .map(|checkpoint_index| ForkRecovery {
            checkpoint_index,
            rollback_projected: false,
            application_indices: surviving.recovery.application_indices,
        });
    let mut legacy_expectation = None;
    if let Some(mut trace) = trace {
        let mut history = ContextManager::new();
        let rebuilt_legacy = history.replay_model_history(
            items,
            surviving.history_checkpoint,
            TruncationPolicy::Bytes(usize::MAX),
            Some(&mut trace),
        );
        // Merge-safety anchor: decide once after all cuts, since an earlier projected cut can change the reverse segment owning a later application.
        let selected = surviving.history_checkpoint.map(|base| base.index);
        let turn_attribution = surviving.turn_attribution;
        match trace.action(selected, items, history.annotated_items(), rebuilt_legacy)? {
            fork_rollbacks::Projection::Unchanged => {}
            fork_rollbacks::Projection::Materialize { verify_legacy } => {
                *discarded = trace.project(items, source.as_ref())?;
                if verify_legacy {
                    legacy_expectation = Some(LegacyReplayExpectation {
                        turn_attribution,
                        recovery,
                        replacement_ordinal: selected.map(|base| {
                            replacement_ordinal(items, base, |index| !discarded.contains(&index))
                        }),
                    });
                }
                if let Some(source) = &mut source {
                    source.rollback_projected = true;
                }
            }
        }
    }
    Ok(ForkProjection {
        recovery: source,
        legacy_expectation,
    })
}

impl ContextManager {
    // Merge-safety anchor: inherited proof ownership and cold replay must use the same surviving turn segments.
    fn surviving_replay<'a>(
        rollout_items: &'a [RolloutItem],
        mut trace: Option<&mut ForkRollbacks<'_>>,
    ) -> SurvivingReplay<'a> {
        // Select the compaction and suffix that can affect reconstruction.
        let has_legacy_compaction_without_window_number =
            rollout_items.iter().any(|item| {
                matches!(item, RolloutItem::Compacted(compacted) if compacted.window_number.is_none())
            });
        let initial_window = if has_legacy_compaction_without_window_number {
            None
        } else {
            rollout_items.iter().find_map(|item| match item {
                RolloutItem::SessionMeta(session_meta) => session_meta
                    .meta
                    .context_window
                    .as_ref()
                    .and_then(reconstructed_window_from_session_context_window),
                _ => None,
            })
        };
        let input_checkpoint = select_input_compaction(rollout_items);
        let replay_items = input_checkpoint.map_or(rollout_items, |checkpoint| checkpoint.suffix);
        let offset = rollout_items.len() - replay_items.len();
        let resume_metadata =
            input_checkpoint.and_then(|checkpoint| checkpoint.compacted.resume_metadata.as_ref());
        let mut window = input_checkpoint
            .and_then(|checkpoint| reconstructed_window_from_compaction(checkpoint.compacted));

        // Scan the selected items backward to find the newest surviving turn state.
        let mut started_turn_ids = replay_items
            .iter()
            .rev()
            .filter_map(|item| match item {
                RolloutItem::EventMsg(EventMsg::TurnStarted(event)) => Some(event.turn_id.as_str()),
                RolloutItem::DynamicToolsUpdated { .. }
                | RolloutItem::SessionMeta(_)
                | RolloutItem::ResponseItem(_)
                | RolloutItem::InterAgentCommunication(_)
                | RolloutItem::InterAgentCommunicationMetadata { .. }
                | RolloutItem::TurnContext(_)
                | RolloutItem::WorldState(_)
                | RolloutItem::RetainedContext(_)
                | RolloutItem::SecurityRiskScore(_)
                | RolloutItem::TokenUsageRecord(_)
                | RolloutItem::RealtimeItem(_)
                | RolloutItem::Compacted(_)
                | RolloutItem::PostCompactRecoveryApplied(_)
                | RolloutItem::EventMsg(_) => None,
            })
            .peekable();
        let last_started_turn_id = started_turn_ids
            .peek()
            .map(|id| (*id).to_owned())
            .or_else(|| resume_metadata.and_then(|metadata| metadata.last_started_turn_id.clone()));
        // Saved attribution still identifies the turn when continuation eligibility was cleared.
        let checkpoint_turn_id = resume_metadata.and_then(|metadata| {
            metadata.last_started_turn_id.as_deref().or_else(|| {
                metadata
                    .turn_attribution
                    .as_ref()
                    .map(|attribution| attribution.turn_id.as_str())
            })
        });

        let mut previous_turn_settings = None;
        let mut reference_context_item = TurnReferenceContextItem::NeverSet;
        let mut turn_attribution = None;
        let mut world_state_replay = Vec::new();
        let mut post_compact_recovery_replay = Vec::new();
        // Rollback is "drop the newest N user turns". While scanning in reverse, that becomes
        // "skip the next N user-turn segments we finalize".
        let mut pending_rollback_turns = 0usize;
        // Reverse replay accumulates rollout items into the newest in-progress turn segment until
        // we hit its matching `TurnStarted`, at which point the segment can be finalized.
        let mut checkpoint_attribution =
            resume_metadata.and_then(|metadata| metadata.turn_attribution.clone());
        let mut late_completed_turn_ids = HashSet::new();
        let mut active_segment: Option<ActiveReplaySegment<'_>> = None;

        for (index, item) in replay_items.iter().enumerate().rev() {
            let preceding_turn_id = started_turn_ids.peek().copied().or(checkpoint_turn_id);
            match item {
                RolloutItem::Compacted(compacted) => {
                    let active_segment =
                        active_segment.get_or_insert_with(ActiveReplaySegment::default);
                    active_segment.world_state_replay.push(item);
                    active_segment
                        .post_compact_recovery_replay
                        .push((offset + index, item));
                    if active_segment.window.is_none()
                        && let Some(compaction_window) =
                            reconstructed_window_from_compaction(compacted)
                    {
                        active_segment.window = Some(compaction_window);
                    }
                    // Looking backward, compaction clears any older baseline unless a newer
                    // `TurnContextItem` in this same segment has already re-established it.
                    if matches!(
                        active_segment.reference_context_item,
                        TurnReferenceContextItem::NeverSet
                    ) {
                        active_segment.reference_context_item = TurnReferenceContextItem::Cleared;
                    }
                }
                RolloutItem::EventMsg(EventMsg::ThreadRolledBack(rollback)) => {
                    let previous = pending_rollback_turns;
                    // SAFETY: register-only saturating accumulation. Carry selects the maximum.
                    unsafe {
                        core::arch::asm!(
                            "add {pending}, {count}",
                            "cmovc {pending}, {maximum}",
                            pending = inout(reg) pending_rollback_turns,
                            count = in(reg) rollback.num_turns as usize,
                            maximum = in(reg) usize::MAX,
                            options(nomem, nostack),
                        );
                    }
                    if let Some(trace) = trace.as_deref_mut() {
                        trace.marker(offset + index, previous);
                    }
                }
                RolloutItem::EventMsg(EventMsg::TurnComplete(event)) => {
                    // Stop hooks can finish after a newer turn has started.
                    if !turn_ids_are_compatible(preceding_turn_id, Some(event.turn_id.as_str())) {
                        late_completed_turn_ids.insert(event.turn_id.as_str());
                        continue;
                    }
                    let active_segment =
                        active_segment.get_or_insert_with(ActiveReplaySegment::default);
                    active_segment.turn_completed = true;
                    // Reverse replay often sees `TurnComplete` before any turn-scoped metadata.
                    // Capture the turn id early so later `TurnContext` / abort items can match it.
                    if active_segment.turn_id.is_none() {
                        active_segment.turn_id = Some(event.turn_id.clone());
                    }
                }
                RolloutItem::EventMsg(EventMsg::TurnAborted(event)) => {
                    if !turn_ids_are_compatible(preceding_turn_id, event.turn_id.as_deref()) {
                        continue;
                    }
                    if let Some(active_segment) = active_segment.as_mut() {
                        if active_segment.turn_id.is_none()
                            && let Some(turn_id) = &event.turn_id
                        {
                            active_segment.turn_id = Some(turn_id.clone());
                        }
                    } else if let Some(turn_id) = &event.turn_id {
                        active_segment = Some(ActiveReplaySegment {
                            turn_id: Some(turn_id.clone()),
                            ..Default::default()
                        });
                    }
                }
                RolloutItem::EventMsg(EventMsg::UserMessage(_)) => {
                    let active_segment =
                        active_segment.get_or_insert_with(ActiveReplaySegment::default);
                    active_segment.counts_as_user_turn = true;
                }
                RolloutItem::TurnContext(ctx) => {
                    let active_segment =
                        active_segment.get_or_insert_with(ActiveReplaySegment::default);
                    // `TurnContextItem` can attach metadata to an existing segment, but only a
                    // real `UserMessage` event should make the segment count as a user turn.
                    if active_segment.turn_id.is_none() {
                        active_segment.turn_id = ctx.turn_id.clone();
                    }
                    if turn_ids_are_compatible(
                        active_segment.turn_id.as_deref(),
                        ctx.turn_id.as_deref(),
                    ) {
                        if let Some(trace) = trace.as_deref_mut() {
                            trace.observe(offset + index);
                        }
                        active_segment.previous_turn_settings = Some(PreviousTurnSettings {
                            model: ctx.model.clone(),
                            cyber_access_program: ctx.cyber_access_program,
                            comp_hash: ctx.comp_hash.clone(),
                            realtime_active: ctx.realtime_active,
                        });
                        if matches!(
                            active_segment.reference_context_item,
                            TurnReferenceContextItem::NeverSet
                        ) {
                            active_segment.reference_context_item =
                                TurnReferenceContextItem::Latest(Box::new(ctx.clone()));
                        }
                    }
                }
                RolloutItem::WorldState(_) => {
                    let active_segment =
                        active_segment.get_or_insert_with(ActiveReplaySegment::default);
                    active_segment.world_state_replay.push(item);
                }
                RolloutItem::PostCompactRecoveryApplied(_) => {
                    let active_segment =
                        active_segment.get_or_insert_with(ActiveReplaySegment::default);
                    let source_index = offset + index;
                    active_segment
                        .post_compact_recovery_replay
                        .push((source_index, item));
                }
                RolloutItem::EventMsg(EventMsg::TurnStarted(event)) => {
                    started_turn_ids.next();
                    // Startup can be suspended before any input or context is written.
                    // Explicit start attribution is authoritative, including unknown fields.
                    if let Some(attribution) = &event.turn_attribution
                        && attribution.turn_id == event.turn_id
                    {
                        let segment =
                            active_segment.get_or_insert_with(ActiveReplaySegment::default);
                        if turn_ids_are_compatible(
                            segment.turn_id.as_deref(),
                            Some(event.turn_id.as_str()),
                        ) {
                            segment.turn_attribution = Some(attribution.clone());
                        }
                    }
                    // `TurnStarted` is the oldest boundary of the active reverse segment.
                    if active_segment.as_ref().is_some_and(|active_segment| {
                        turn_ids_are_compatible(
                            active_segment.turn_id.as_deref(),
                            Some(event.turn_id.as_str()),
                        )
                    }) && let Some(mut active_segment) = active_segment.take()
                    {
                        active_segment
                            .turn_id
                            .get_or_insert_with(|| event.turn_id.clone());
                        if let Some(trace) = trace.as_deref_mut() {
                            trace.observe(offset + index);
                        }
                        active_segment.take_checkpoint_attribution(&mut checkpoint_attribution);
                        let segment_context = finalize_active_segment(
                            active_segment,
                            trace.as_deref_mut(),
                            &mut previous_turn_settings,
                            &mut reference_context_item,
                            &mut world_state_replay,
                            &mut post_compact_recovery_replay,
                            &mut window,
                            &mut pending_rollback_turns,
                        );
                        turn_attribution = turn_attribution.or(segment_context);
                    }
                }
                RolloutItem::ResponseItem(response_item) => {
                    let active_segment =
                        active_segment.get_or_insert_with(ActiveReplaySegment::default);
                    if is_user_turn_boundary(&response_item.item) {
                        active_segment.counts_as_user_turn = true;
                        if let Some(trace) = trace.as_deref_mut() {
                            trace.boundary(offset + index, item, &response_item.item);
                        }
                    }
                }
                RolloutItem::InterAgentCommunication(communication) => {
                    if let Some(trace) = trace.as_deref_mut() {
                        trace.boundary(offset + index, item, &communication.to_model_input_item());
                    }
                    let active_segment =
                        active_segment.get_or_insert_with(ActiveReplaySegment::default);
                    active_segment.counts_as_user_turn = true;
                }
                RolloutItem::EventMsg(_)
                | RolloutItem::DynamicToolsUpdated { .. }
                | RolloutItem::SessionMeta(_)
                | RolloutItem::RealtimeItem(_)
                | RolloutItem::RetainedContext(_)
                | RolloutItem::SecurityRiskScore(_)
                | RolloutItem::TokenUsageRecord(_)
                | RolloutItem::InterAgentCommunicationMetadata { .. } => {}
            }
            if let Some(trace) = trace.as_deref_mut()
                && (matches!(
                    item,
                    RolloutItem::WorldState(_)
                        | RolloutItem::PostCompactRecoveryApplied(_)
                        | RolloutItem::EventMsg(
                            EventMsg::TurnComplete(_)
                                | EventMsg::TurnAborted(_)
                                | EventMsg::UserMessage(_)
                        )
                ) || matches!(item, RolloutItem::Compacted(record) if record.replacement_history.is_some()))
            {
                trace.observe(offset + index);
            }
        }

        if let Some(mut active_segment) = active_segment.take() {
            active_segment.take_checkpoint_attribution(&mut checkpoint_attribution);
            active_segment.turn_completed |= active_segment
                .turn_id
                .as_deref()
                .or(checkpoint_turn_id)
                .is_some_and(|turn_id| late_completed_turn_ids.contains(turn_id));
            // A companion turn context only restores the context baseline. Once that turn
            // completes, its settings are newer than the compaction metadata.
            if resume_metadata.is_some() && !active_segment.turn_completed {
                active_segment.previous_turn_settings = None;
            }
            let segment_context = finalize_active_segment(
                active_segment,
                trace,
                &mut previous_turn_settings,
                &mut reference_context_item,
                &mut world_state_replay,
                &mut post_compact_recovery_replay,
                &mut window,
                &mut pending_rollback_turns,
            );
            turn_attribution = turn_attribution.or(segment_context);
        }

        // SAFETY: an outstanding debit also suppresses attribution from the bounded prefix.
        unsafe {
            core::arch::asm!(
                "test {pending}, {pending}",
                "jnz 2f",
                "test {attributed}, {attributed}",
                "jz {restore}",
                "2:",
                pending = in(reg) pending_rollback_turns,
                attributed = in(reg_byte) u8::from(turn_attribution.is_some()),
                restore = label { turn_attribution = checkpoint_attribution; },
                options(nomem, nostack),
            );
        }

        if previous_turn_settings.is_none() {
            previous_turn_settings =
                resume_metadata.and_then(|metadata| metadata.previous_turn_settings.clone());
        }

        if let Some(checkpoint) = input_checkpoint {
            post_compact_recovery_replay.push(PostCompactRecoveryReplayItem::new(
                checkpoint.index,
                checkpoint.item,
                /*turn_id*/ None,
            ));
        }

        let recovery = select_recovery(&post_compact_recovery_replay);
        let history_checkpoint = recovery.replacement_index.map(|index| {
            let item = &rollout_items[index];
            let RolloutItem::Compacted(compacted) = item else {
                unreachable!("selected replacement");
            };
            ReplayCheckpoint {
                item,
                compacted,
                index,
                suffix: &rollout_items[index + 1..],
            }
        });
        SurvivingReplay {
            history_checkpoint,
            recovery,
            last_started_turn_id,
            previous_turn_settings,
            reference_context_item,
            turn_attribution,
            world_state_replay,
            window: window.or(initial_window),
        }
    }

    fn replay_model_history(
        &mut self,
        rollout_items: &[RolloutItem],
        history_checkpoint: Option<ReplayCheckpoint<'_>>,
        truncation_policy: TruncationPolicy,
        mut trace: Option<&mut ForkRollbacks<'_>>,
    ) -> bool {
        let history = self;
        // Build model-visible history from the selected compaction and its newer suffix.
        let mut saw_legacy_compaction_without_replacement_history = false;
        if let Some(checkpoint) = history_checkpoint
            && let Some(items) = &checkpoint.compacted.replacement_history
        {
            history.replace_annotated(items.clone());
            if let Some(trace) = trace.as_deref_mut() {
                trace.record(checkpoint.index, checkpoint.item, items);
            }
            history.restore_review_context(
                checkpoint.compacted.retained_context.as_ref(),
                checkpoint.compacted.guardian_history.as_ref(),
                // Reconstruct retained context without a reviewer hash.
                /*reviewer_compaction_hash*/
                None,
            );
        }
        let rollout_suffix =
            history_checkpoint.map_or(rollout_items, |checkpoint| checkpoint.suffix);
        let offset = rollout_items.len() - rollout_suffix.len();
        for (index, item) in rollout_suffix.iter().enumerate() {
            match item {
                RolloutItem::RetainedContext(event) => {
                    history.record_retained_context(event);
                }
                RolloutItem::ResponseItem(response_item) => {
                    history.replay_annotated_item(response_item, truncation_policy);
                }
                RolloutItem::InterAgentCommunication(communication) => {
                    let response_item = communication.to_model_input_item();
                    history.record_items(std::iter::once(&response_item), truncation_policy);
                }
                RolloutItem::InterAgentCommunicationMetadata { .. } => {}
                RolloutItem::Compacted(compacted) => {
                    // Reverse replay already chose the newest surviving compaction. Any newer
                    // replacement compaction belongs to a rolled-back turn; replay its original
                    // items so the rollback can still find the removed user boundary.
                    if compacted.replacement_history.is_none() {
                        saw_legacy_compaction_without_replacement_history = true;
                        // Legacy rollouts without `replacement_history` should rebuild the
                        // historical TurnContext at the correct insertion point from persisted
                        // `TurnContextItem`s. These are rare enough that we currently just clear
                        // `reference_context_item`, reinject canonical context at the end of the
                        // resumed conversation, and accept the temporary out-of-distribution
                        // prompt shape.
                        // TODO(ccunningham): if we drop support for None replacement_history compaction items,
                        // we can get rid of this second loop entirely and just build `history` directly in the first loop.
                        let user_messages =
                            compact::collect_annotated_user_messages(history.annotated_items());
                        let rebuilt = compact::build_compacted_history(
                            Vec::new(),
                            &user_messages,
                            &compacted.message,
                        );
                        let retained_context = history.retained_context().clone();
                        history.replace_annotated(rebuilt);
                        history.restore_retained_context(Some(&retained_context));
                    }
                }
                RolloutItem::EventMsg(EventMsg::ThreadRolledBack(rollback)) => {
                    if let Some(trace) = trace.as_deref_mut() {
                        trace.apply(rollout_items, offset + index, history, rollback.num_turns);
                    } else {
                        history.drop_last_n_user_turns(rollback.num_turns);
                    }
                }
                RolloutItem::EventMsg(_)
                | RolloutItem::TurnContext(_)
                | RolloutItem::RealtimeItem(_)
                | RolloutItem::WorldState(_)
                | RolloutItem::SecurityRiskScore(_)
                | RolloutItem::TokenUsageRecord(_)
                | RolloutItem::DynamicToolsUpdated { .. }
                | RolloutItem::PostCompactRecoveryApplied(_)
                | RolloutItem::SessionMeta(_) => {}
            }
            if let Some(trace) = trace.as_deref_mut()
                && !matches!(item, RolloutItem::Compacted(record) if record.replacement_history.is_some())
            {
                trace.record(offset + index, item, history.annotated_items());
            }
        }
        saw_legacy_compaction_without_replacement_history
    }

    /// Replays stored history without starting a session or acquiring its writer.
    pub(crate) fn reconstruct_rollout(
        rollout_items: &[RolloutItem],
        mut history: Self,
        truncation_policy: TruncationPolicy,
    ) -> RolloutReconstruction {
        let SurvivingReplay {
            history_checkpoint,
            recovery,
            last_started_turn_id,
            previous_turn_settings,
            reference_context_item,
            turn_attribution,
            mut world_state_replay,
            window,
        } = Self::surviving_replay(rollout_items, None);
        let fallback_window_number = u64::try_from(
            rollout_items
                .iter()
                .filter(|item| matches!(item, RolloutItem::Compacted(_)))
                .count(),
        )
        .unwrap_or(u64::MAX);

        let saw_legacy_compaction_without_replacement_history = history.replay_model_history(
            rollout_items,
            history_checkpoint,
            truncation_policy,
            None,
        );

        let reference_context_item = match reference_context_item {
            TurnReferenceContextItem::NeverSet | TurnReferenceContextItem::Cleared => None,
            TurnReferenceContextItem::Latest(turn_reference_context_item) => {
                Some(*turn_reference_context_item)
            }
        };
        let reference_context_item = if saw_legacy_compaction_without_replacement_history {
            None
        } else {
            reference_context_item
        };

        // Replay the collected world-state records chronologically so compaction resets and merge
        // patches keep their original meaning.
        world_state_replay.reverse();
        let mut world_state_baseline: Option<WorldStateSnapshot> = None;
        for item in world_state_replay {
            match item {
                RolloutItem::Compacted(_) => world_state_baseline = None,
                RolloutItem::WorldState(world_state) if world_state.full => {
                    world_state_baseline = Some(WorldStateSnapshot::from(&world_state.state));
                }
                RolloutItem::WorldState(world_state) => {
                    let Some(baseline) = world_state_baseline.as_mut() else {
                        tracing::warn!("ignored world-state patch without a full snapshot");
                        continue;
                    };
                    baseline.apply_merge_patch(&world_state.state);
                }
                RolloutItem::DynamicToolsUpdated { .. }
                | RolloutItem::SessionMeta(_)
                | RolloutItem::ResponseItem(_)
                | RolloutItem::InterAgentCommunication(_)
                | RolloutItem::InterAgentCommunicationMetadata { .. }
                | RolloutItem::TurnContext(_)
                | RolloutItem::RealtimeItem(_)
                | RolloutItem::TokenUsageRecord(_)
                | RolloutItem::RetainedContext(_)
                | RolloutItem::SecurityRiskScore(_)
                | RolloutItem::PostCompactRecoveryApplied(_)
                | RolloutItem::EventMsg(_) => {
                    unreachable!("only world-state replay items are collected")
                }
            }
        }

        let window = window.unwrap_or(ReconstructedWindow {
            number: fallback_window_number,
            first_id: None,
            previous_id: None,
            id: None,
        });
        RolloutReconstruction {
            retained_context: history.retained_context().clone(),
            guardian_history: history.guardian_history_checkpoint(),
            last_started_turn_id,
            history: history.into_annotated_items(),
            previous_turn_settings,
            reference_context_item,
            turn_attribution,
            world_state_baseline,
            window_number: window.number,
            first_window_id: window.first_id,
            previous_window_id: window.previous_id,
            window_id: window.id,
            latest_surviving_compaction_index: recovery.checkpoint_index,
            post_compact_recovery: recovery.runtime(),
        }
    }
}

fn parse_uuid_v7(value: &str) -> Option<Uuid> {
    Uuid::parse_str(value)
        .ok()
        .filter(|uuid| uuid.get_version_num() == 7)
}

fn reconstructed_window_from_compaction(compacted: &CompactedItem) -> Option<ReconstructedWindow> {
    Some(ReconstructedWindow {
        number: compacted.window_number?,
        first_id: compacted.first_window_id.as_deref().and_then(parse_uuid_v7),
        previous_id: compacted
            .previous_window_id
            .as_deref()
            .and_then(parse_uuid_v7),
        id: compacted.window_id.as_deref().and_then(parse_uuid_v7),
    })
}

fn reconstructed_window_from_session_context_window(
    context_window: &SessionContextWindow,
) -> Option<ReconstructedWindow> {
    let id = parse_uuid_v7(&context_window.window_id)?;
    Some(ReconstructedWindow {
        number: 0,
        first_id: Some(id),
        previous_id: None,
        id: Some(id),
    })
}
