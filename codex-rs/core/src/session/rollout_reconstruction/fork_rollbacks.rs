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
    debit: Option<usize>,
    records: Vec<usize>,
}

pub(super) struct ForkRollbacks<'a> {
    keep: &'a dyn Fn(&RolloutItem, &ResponseItem) -> bool,
    sanitize_developer: &'a dyn Fn(&mut ResponseItemEnvelope) -> bool,
    last_rollback: usize,
    pub(super) affected: bool,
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
        if index < self.last_rollback && !(self.keep)(record, message) {
            self.affected = true;
        }
    }

    pub(super) fn marker(&mut self, index: usize, pending: usize) {
        self.markers.push((index, pending));
    }

    pub(super) fn observe(&mut self, index: usize) {
        self.segment.push(index);
    }

    pub(super) fn finalize_segment(&mut self, pending: usize, counts_as_user_turn: bool) {
        while self
            .markers
            .last()
            .is_some_and(|(_, threshold)| pending <= *threshold)
        {
            self.markers.pop();
        }
        if let Some(&(marker, threshold)) = self.markers.last() {
            self.metadata
                .entry(marker)
                .or_default()
                .push(DiscardedSegment {
                    debit: counts_as_user_turn.then_some(pending - threshold),
                    records: std::mem::take(&mut self.segment),
                });
        } else {
            self.segment.clear();
        }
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
                let occurrence = &mut self.occurrences[before[output]];
                if let Origin::Record(index) | Origin::Slot(index, _) = occurrence.origin
                    && (self.keep)(&items[index], &prefix[output].item)
                {
                    occurrence.lost_call = true;
                }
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
        let mut residual = 0;
        for entry in removed {
            match entry.origin {
                Origin::Record(index) => {
                    self.discarded.insert(index);
                }
                Origin::Slot(index, slot) => {
                    self.dropped_slots.insert((index, slot));
                }
                Origin::Rebuilt => residual += u32::from(entry.boundary),
            }
        }
        if residual == 0 {
            self.discarded.insert(marker);
        } else {
            self.residual.insert(marker, residual);
        }
        if let Some(segments) = self.metadata.remove(&marker) {
            // Only counting segments spent a rollback turn. A skipped non-counting
            // neighbor must not inherit a user from the legacy rebuild's preimage.
            for segment in segments {
                if segment.debit.is_none_or(|debit| debit > residual as usize) {
                    self.discarded.extend(segment.records);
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

    pub(super) fn retains_legacy_debt(&self) -> bool {
        !self.residual.is_empty()
    }

    pub(super) fn project(
        mut self,
        items: &mut [RolloutItem],
        source: Option<&ForkRecovery>,
    ) -> Result<HashSet<usize>, PostCompactRecoveryFailureClass> {
        if self
            .positions
            .iter()
            .any(|&position| self.occurrences[position].lost_call)
        {
            return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
        }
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
                    let active_marker = active && record.post_compact_recovery.is_some();
                    let removed = |slot| self.dropped_slots.contains(&(index, slot));
                    if active_marker && history.len().checked_sub(1).is_some_and(removed) {
                        return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
                    }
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
                    if active_marker && (edited || next_slot != history.len()) {
                        identity_from_compaction(record)?;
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
