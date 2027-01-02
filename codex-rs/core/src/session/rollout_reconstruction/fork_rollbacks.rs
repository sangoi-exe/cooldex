use super::*;
use crate::state::PostCompactRecoveryFailureClass;
use std::borrow::Cow;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Origin {
    Record(usize),
    Slot(usize, usize),
    Rebuilt,
}

struct Occurrence {
    origin: Origin,
    boundary: bool,
    lost_call: bool,
}

struct DiscardedSegment {
    // One-based within the marker; zero denotes a non-counting segment.
    debit: usize,
    records: Vec<usize>,
}

pub(super) struct Projection {
    pub(super) materialize: bool,
    pub(super) verify_legacy: bool,
}

pub(super) struct ForkRollbacks<'a> {
    keep: &'a dyn Fn(&RolloutItem, &ResponseItem) -> bool,
    sanitize_developer: &'a dyn Fn(&mut ResponseItemEnvelope) -> bool,
    last_rollback: usize,
    affected: bool,
    // The threshold is the canonical outstanding debt before this marker. Nested
    // rollbacks own the segments finalized against their own debt first.
    markers: Vec<(usize, usize)>,
    segment: Vec<usize>,
    metadata: HashMap<usize, Vec<DiscardedSegment>>,
    occurrences: Vec<Occurrence>,
    positions: Vec<usize>,
    discarded: HashSet<usize>,
    dropped_slots: HashSet<(usize, usize)>,
    trimmed: HashMap<Origin, ResponseItem>,
    residual: HashMap<usize, u32>,
}

impl<'a> ForkRollbacks<'a> {
    pub(super) fn new(
        keep: &'a dyn Fn(&RolloutItem, &ResponseItem) -> bool,
        sanitize_developer: &'a dyn Fn(&mut ResponseItemEnvelope) -> bool,
        last_rollback: usize,
    ) -> Self {
        Self {
            keep,
            sanitize_developer,
            last_rollback,
            affected: false,
            markers: Vec::new(),
            segment: Vec::new(),
            metadata: HashMap::new(),
            occurrences: Vec::new(),
            positions: Vec::new(),
            discarded: HashSet::new(),
            dropped_slots: HashSet::new(),
            trimmed: HashMap::new(),
            residual: HashMap::new(),
        }
    }

    // Reverse segments count raw instructions even when forward replay removes
    // a different occurrence. A later cut can depend on that segment boundary.
    pub(super) fn boundary(&mut self, index: usize, record: &RolloutItem, message: &ResponseItem) {
        // SAFETY: read only source positions and the child filter observation.
        unsafe {
            core::arch::asm!(
                "cmp {index}, {last}",
                "jae 2f",
                "test {kept}, {kept}",
                "jz {project}",
                "2:",
                index = in(reg) index,
                last = in(reg) self.last_rollback,
                kept = in(reg_byte) u8::from((self.keep)(record, message)),
                project = label { self.affected = true; },
                options(nomem, nostack),
            );
        }
    }

    pub(super) fn marker(&mut self, index: usize, pending: usize) {
        self.markers.push((index, pending));
    }

    pub(super) fn observe(&mut self, index: usize) {
        self.segment.push(index);
    }

    pub(super) fn finish_survivor(&mut self) {
        self.markers.clear();
        self.segment.clear();
    }

    pub(super) fn discard_segment(&mut self, pending: usize, charged: bool) {
        while let Some(&(marker, threshold)) = self.markers.last() {
            // Merge-safety anchor: only a segment that spends reverse debt can own
            // the residual legacy rollback. Exhausted inner markers relinquish it.
            // SAFETY: input-only comparisons select the owner before subtraction.
            unsafe {
                core::arch::asm!(
                    "cmp {pending}, {threshold}",
                    "jbe {retire}",
                    "test {charged}, {charged}",
                    "jz {skip}",
                    "jmp {charge}",
                    pending = in(reg) pending,
                    threshold = in(reg) threshold,
                    charged = in(reg_byte) u8::from(charged),
                    retire = label { self.markers.pop(); },
                    skip = label {
                        self.remember_segment(marker, 0);
                        return;
                    },
                    charge = label {
                        self.remember_segment(marker, pending - threshold);
                        return;
                    },
                    options(noreturn, nomem, nostack),
                );
            }
        }
        unreachable!("positive reverse debt has a rollback marker");
    }

    fn remember_segment(&mut self, marker: usize, debit: usize) {
        self.metadata
            .entry(marker)
            .or_default()
            .push(DiscardedSegment {
                debit,
                records: std::mem::take(&mut self.segment),
            });
    }

    // Merge-safety anchor: a checkpoint slot is not its container. Even a restored
    // exec and its source output have distinct positions but share one raw owner.
    pub(super) fn record(
        &mut self,
        index: usize,
        record: &RolloutItem,
        history: &[ResponseItemEnvelope],
    ) {
        if matches!(record, RolloutItem::Compacted(_)) {
            self.positions.clear();
        }
        for (slot, entry) in history.iter().enumerate().skip(self.positions.len()) {
            let origin = match record {
                RolloutItem::Compacted(compacted) if compacted.replacement_history.is_some() => {
                    Origin::Slot(index, slot)
                }
                RolloutItem::Compacted(_) => Origin::Rebuilt,
                _ => Origin::Record(index),
            };
            let boundary = is_user_turn_boundary(&entry.item);
            if boundary && matches!(origin, Origin::Slot(..)) {
                self.boundary(index, record, &entry.item);
            }
            self.positions.push(self.occurrences.len());
            self.occurrences.push(Occurrence {
                origin,
                boundary,
                lost_call: false,
            });
        }
    }

    pub(super) fn apply(
        &mut self,
        items: &[RolloutItem],
        marker: usize,
        history: &mut ContextManager,
        count: u32,
    ) {
        if count == 0 {
            return;
        }
        let before = self.positions.clone();
        let trim = history.drop_last_n_user_turns_with_indices(count, Some(&mut self.positions));
        // Merge-safety anchor: pair across the checkpoint and raw suffix at each cut.
        // A later rollback or legacy rebuild can still remove a dependent output.
        if let Some(prefix) = trim.as_ref().and_then(|trim| trim.prefix_with_exclusions()) {
            let removed = |index: usize| self.positions.binary_search(&before[index]).is_err();
            for output in crate::tool_batch::orphaned_results(prefix, removed) {
                self.occurrences[before[output]].lost_call = true;
            }
        }
        if !self.affected
            && let Some(trim) = trim
        {
            self.affected = trim.changes_for_child(|index, entry| {
                let record = match self.occurrences[before[index]].origin {
                    Origin::Record(record) | Origin::Slot(record, _) => &items[record],
                    Origin::Rebuilt => return Some(Cow::Borrowed(&entry.item)),
                };
                if !(self.keep)(record, &entry.item) {
                    return None;
                }
                if matches!(&entry.item, ResponseItem::Message { role, .. } if role == "developer")
                {
                    let mut copy = entry.clone();
                    return (self.sanitize_developer)(&mut copy).then_some(Cow::Owned(copy.item));
                }
                Some(Cow::Borrowed(&entry.item))
            });
        }
        let mut retained = self.positions.iter().copied().peekable();
        let removed = before
            .into_iter()
            .filter(|index| retained.next_if_eq(index).is_none())
            .map(|index| &self.occurrences[index]);

        // Legacy compaction runs the real builder again. Leave its preimage intact
        // and replay just the cut against boundaries generated by that builder.
        let mut residual = 0u32;
        for entry in removed {
            let (record, slot) = match entry.origin {
                Origin::Record(index) => (Some(index), None),
                Origin::Slot(index, slot) => (Some(index), Some(slot)),
                Origin::Rebuilt => (None, None),
            };
            // SAFETY: source tags select a typed removal or one rebuilt debit.
            unsafe {
                core::arch::asm!(
                    "test {physical}, {physical}",
                    "jz 2f",
                    "test {slot}, {slot}",
                    "jnz {drop_slot}",
                    "jmp {drop_record}",
                    "2:",
                    "test {boundary}, {boundary}",
                    "jnz {charge}",
                    physical = in(reg_byte) u8::from(record.is_some()),
                    slot = in(reg_byte) u8::from(slot.is_some()),
                    boundary = in(reg_byte) u8::from(entry.boundary),
                    drop_slot = label {
                        self.dropped_slots.insert((record.expect("slot owner"), slot.expect("physical slot")));
                    },
                    drop_record = label { self.discarded.insert(record.expect("raw owner")); },
                    charge = label { residual += 1; },
                    options(nomem, nostack),
                );
            }
        }
        // SAFETY: input-only tests; a retained marker replays only rebuilt boundaries.
        unsafe {
            core::arch::asm!(
                "test {debt:e}, {debt:e}",
                "jz {remove}",
                "jmp {retain}",
                debt = in(reg) residual,
                remove = label { self.discarded.insert(marker); },
                retain = label { self.residual.insert(marker, residual); },
                options(noreturn, nomem, nostack),
            );
        }
        if let Some(segments) = self.metadata.remove(&marker) {
            for segment in segments {
                // SAFETY: debit zero is a skipped neighbor, never a legacy owner.
                unsafe {
                    core::arch::asm!(
                        "test {debit}, {debit}",
                        "jz {remove}",
                        "cmp {debit}, {residual}",
                        "ja {remove}",
                        debit = in(reg) segment.debit,
                        residual = in(reg) residual as usize,
                        remove = label { self.discarded.extend(segment.records); },
                        options(nomem, nostack),
                    );
                }
            }
        }

        // First-turn rollback can remove just the model/effort parts of a bundle.
        for (&position, entry) in self.positions.iter().zip(history.annotated_items()) {
            if !matches!(&entry.item, ResponseItem::Message { role, .. } if role == "developer") {
                continue;
            }
            let origin = self.occurrences[position].origin;
            let original = match origin {
                Origin::Record(index) => match &items[index] {
                    RolloutItem::ResponseItem(original) => original,
                    _ => continue,
                },
                Origin::Slot(index, slot) => match &items[index] {
                    RolloutItem::Compacted(record) => &record
                        .replacement_history
                        .as_ref()
                        .expect("physical slot has a replacement")[slot],
                    _ => unreachable!(),
                },
                Origin::Rebuilt => continue,
            };
            if original.item != entry.item {
                self.affected = true;
                self.trimmed.insert(origin, entry.item.clone());
            }
        }
    }

    pub(super) fn action(
        &self,
        selected: Option<usize>,
        items: &[RolloutItem],
        history: &[ResponseItemEnvelope],
        rebuilt_legacy: bool,
        has_prompt_identity: bool,
    ) -> Result<Projection, PostCompactRecoveryFailureClass> {
        for (&position, entry) in self.positions.iter().zip(history) {
            let occurrence = &self.occurrences[position];
            let index = match occurrence.origin {
                Origin::Record(index) | Origin::Slot(index, _) => index,
                Origin::Rebuilt => continue,
            };
            // SAFETY: only surviving positions participate; apply the actual
            // child filter to the output, never rematch against the shortened list.
            unsafe {
                core::arch::asm!(
                    "test {lost}, {visible}",
                    "jnz {reject}",
                    lost = in(reg_byte) u8::from(occurrence.lost_call),
                    visible = in(reg_byte) u8::from((self.keep)(&items[index], &entry.item)),
                    reject = label { return Err(PostCompactRecoveryFailureClass::BoundaryMismatch); },
                    options(nomem, nostack),
                );
            }
        }
        // Merge-safety anchor: a legacy summary can supersede recovery after the last debit is removed, or drop a rebound prompt landmark even when the cut is unchanged.
        // SAFETY: branch on scalar facts from the completed trace, including physical base ownership.
        unsafe {
            core::arch::asm!(
                "test {affected}, {affected}",
                "jz 2f",
                "test {legacy}, {legacy}",
                "jz {project}",
                "test {discarded}, {discarded}",
                "jnz {reject}",
                "jmp {replay}",
                "2:",
                "test {legacy}, {prompt}",
                "jnz {verify}",
                "jmp {unchanged}",
                affected = in(reg_byte) u8::from(self.affected),
                legacy = in(reg_byte) u8::from(rebuilt_legacy),
                prompt = in(reg_byte) u8::from(has_prompt_identity),
                discarded = in(reg_byte) u8::from(selected.is_some_and(|i| self.discarded.contains(&i))),
                unchanged = label { return Ok(Projection { materialize: false, verify_legacy: false }); },
                verify = label { return Ok(Projection { materialize: false, verify_legacy: true }); },
                project = label { return Ok(Projection { materialize: true, verify_legacy: false }); },
                replay = label { return Ok(Projection { materialize: true, verify_legacy: true }); },
                reject = label { return Err(PostCompactRecoveryFailureClass::BoundaryMismatch); },
                options(noreturn, nomem, nostack),
            );
        }
    }

    pub(super) fn project(
        mut self,
        items: &mut [RolloutItem],
        source: Option<&ForkRecovery>,
    ) -> Result<HashSet<usize>, PostCompactRecoveryFailureClass> {
        for (index, item) in items.iter_mut().enumerate() {
            match item {
                RolloutItem::ResponseItem(entry) => {
                    if let Some(trimmed) = self.trimmed.remove(&Origin::Record(index)) {
                        entry.item = trimmed;
                    }
                }
                RolloutItem::Compacted(record) => {
                    let Some(history) = &mut record.replacement_history else {
                        continue;
                    };
                    // A parent rollback is not child sanitation and cannot move proof.
                    let active = source.is_some_and(|source| source.checkpoint_index == index);
                    let removed = |slot| self.dropped_slots.contains(&(index, slot));
                    let lost_terminal = history.len().checked_sub(1).is_some_and(removed);
                    let mut next_slot = 0;
                    let mut edited = false;
                    history.retain_mut(|entry| {
                        let slot = next_slot;
                        next_slot += 1;
                        if let Some(trimmed) = self.trimmed.remove(&Origin::Slot(index, slot)) {
                            edited = true;
                            entry.item = trimmed;
                        }
                        !removed(slot)
                    });
                    // SAFETY: read only tags and lengths. Terminal loss takes
                    // precedence over revalidating the surviving live boundary.
                    let remaining = history.len();
                    unsafe {
                        core::arch::asm!(
                            "test {active}, {marked}",
                            "jz 2f",
                            "test {lost}, {lost}",
                            "jnz {reject}",
                            "test {edited}, {edited}",
                            "jnz {validate}",
                            "cmp {original}, {remaining}",
                            "jne {validate}",
                            "2:",
                            active = in(reg_byte) u8::from(active),
                            marked = in(reg_byte) u8::from(record.post_compact_recovery.is_some()),
                            lost = in(reg_byte) u8::from(lost_terminal),
                            edited = in(reg_byte) u8::from(edited),
                            original = in(reg) next_slot,
                            remaining = in(reg) remaining,
                            reject = label { return Err(PostCompactRecoveryFailureClass::BoundaryMismatch); },
                            validate = label { identity_from_compaction(record)?; },
                            options(nomem, nostack),
                        );
                    }
                }
                RolloutItem::EventMsg(EventMsg::ThreadRolledBack(rollback)) => {
                    if let Some(residual) = self.residual.get(&index) {
                        rollback.num_turns = *residual;
                    }
                }
                _ => {}
            }
        }
        Ok(self.discarded)
    }
}
