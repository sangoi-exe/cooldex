use codex_history::CompactedItem;
use codex_history::HandoffPreparation;
use codex_history::RolloutItem;
use uuid::Uuid;

use crate::context::bounded_reminder;
use crate::state::PostCompactRecoveryFailureClass;
use crate::state::PostCompactRecoveryIdentity;
use crate::state::PostCompactRecoveryRuntimeState;

#[derive(Debug)]
pub(super) struct PostCompactRecoveryReplayItem<'a> {
    pub(super) index: usize,
    pub(super) item: &'a RolloutItem,
    turn_id: Option<String>,
}

impl<'a> PostCompactRecoveryReplayItem<'a> {
    pub(super) fn new(index: usize, item: &'a RolloutItem, turn_id: Option<String>) -> Self {
        Self {
            index,
            item,
            turn_id,
        }
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum RecoveryDisposition {
    Inactive,
    Pending,
    Consumed,
}

pub(super) struct RecoverySelection {
    pub(super) checkpoint_index: Option<usize>,
    pub(super) replacement_index: Option<usize>,
    pub(super) application_indices: Vec<usize>,
    pub(super) effective: Result<
        (RecoveryDisposition, PostCompactRecoveryRuntimeState),
        PostCompactRecoveryFailureClass,
    >,
}

impl RecoverySelection {
    pub(super) fn runtime(self) -> PostCompactRecoveryRuntimeState {
        match self.effective {
            Ok((_, state)) => state,
            Err(failure) => PostCompactRecoveryRuntimeState::Blocked(failure),
        }
    }
}

// Merge-safety anchor: select the newest surviving checkpoint once, including an
// unmarked supersession. An applied marker without a note is consumed, not inactive.
pub(super) fn select_recovery(replay: &[PostCompactRecoveryReplayItem<'_>]) -> RecoverySelection {
    let mut checkpoint = None;
    let mut replacement_index = None;
    let mut applications = Vec::new();
    'replay: for (position, entry) in replay.iter().enumerate() {
        let record = match entry.item {
            RolloutItem::Compacted(record) => Some(record.as_ref()),
            _ => None,
        };
        let application = matches!(entry.item, RolloutItem::PostCompactRecoveryApplied(_));
        // SAFETY: input-only branches. A legacy checkpoint owns recovery but
        // does not bound model history; keep looking for a physical replacement.
        unsafe {
            core::arch::asm!(
                "test {selected}, {selected}",
                "jnz 2f",
                "test {application}, {application}",
                "jnz {remember}",
                "test {checkpoint}, {checkpoint}",
                "jz 3f",
                "test {physical}, {physical}",
                "jnz {both}",
                "jmp {legacy}",
                "2:",
                "test {physical}, {physical}",
                "jnz {base}",
                "3:",
                selected = in(reg_byte) u8::from(checkpoint.is_some()),
                application = in(reg_byte) u8::from(application),
                checkpoint = in(reg_byte) u8::from(record.is_some()),
                physical = in(reg_byte) u8::from(record.and_then(|r| r.replacement_history.as_ref()).is_some()),
                remember = label { applications.push(entry); },
                legacy = label { checkpoint = Some((position, record.expect("legacy checkpoint"))); },
                both = label {
                    checkpoint = Some((position, record.expect("physical checkpoint")));
                    replacement_index = Some(entry.index);
                    break 'replay;
                },
                base = label {
                    replacement_index = Some(entry.index);
                    break 'replay;
                },
                options(nomem, nostack),
            );
        }
    }
    applications.reverse();
    RecoverySelection {
        checkpoint_index: checkpoint.map(|(position, _)| replay[position].index),
        replacement_index,
        application_indices: applications.iter().map(|entry| entry.index).collect(),
        effective: resolve(
            checkpoint.map(|(_, record)| record),
            &applications,
            checkpoint.map_or(&[][..], |(position, _)| &replay[position + 1..]),
        ),
    }
}

fn resolve(
    checkpoint: Option<&CompactedItem>,
    applications: &[&PostCompactRecoveryReplayItem<'_>],
    older: &[PostCompactRecoveryReplayItem<'_>],
) -> Result<(RecoveryDisposition, PostCompactRecoveryRuntimeState), PostCompactRecoveryFailureClass>
{
    use PostCompactRecoveryFailureClass::MalformedApplicationProof;
    use PostCompactRecoveryRuntimeState::Absent;
    let marker = checkpoint.and_then(|record| record.post_compact_recovery.as_ref());
    let has_application = !applications.is_empty();
    // SAFETY: no memory access; the fallthrough requires a marked checkpoint.
    unsafe {
        core::arch::asm!(
            "test {marked}, {marked}",
            "jnz 2f",
            "test {applied}, {applied}",
            "jnz {malformed}",
            "jmp {inactive}",
            "2:",
            marked = in(reg_byte) u8::from(marker.is_some()),
            applied = in(reg_byte) u8::from(has_application),
            malformed = label { return Err(MalformedApplicationProof); },
            inactive = label { return Ok((RecoveryDisposition::Inactive, Absent)); },
            options(nomem, nostack),
        );
    }
    let identity = identity_from_compaction(checkpoint.expect("marked checkpoint"))?;
    for entry in older {
        let RolloutItem::PostCompactRecoveryApplied(proof) = entry.item else {
            continue;
        };
        // SAFETY: compare the two exact ID observations without accessing their storage.
        unsafe {
            core::arch::asm!(
                "test {window}, {boundary}",
                "jnz {malformed}",
                window = in(reg_byte) u8::from(proof.compaction_window_id == identity.compaction_window_id),
                boundary = in(reg_byte) u8::from(proof.boundary_item_id == identity.boundary_item_id),
                malformed = label { return Err(MalformedApplicationProof); },
                options(nomem, nostack),
            );
        }
    }
    for entry in applications {
        let RolloutItem::PostCompactRecoveryApplied(proof) = entry.item else {
            unreachable!("selected application");
        };
        let turn = entry.turn_id.as_deref();
        // SAFETY: only scalar lengths and equality observations are read. Check
        // structural errors before identity mismatch, in persisted proof order.
        unsafe {
            core::arch::asm!(
                "test {window_len}, {window_len}",
                "jz {malformed}",
                "test {boundary_len}, {boundary_len}",
                "jz {malformed}",
                "test {turn_len}, {turn_len}",
                "jz {malformed}",
                "test {turn}, {turn}",
                "jz {malformed}",
                "test {window}, {boundary}",
                "jz {mismatch}",
                window_len = in(reg) proof.compaction_window_id.len(),
                boundary_len = in(reg) proof.boundary_item_id.len(),
                turn_len = in(reg) proof.turn_id.len(),
                turn = in(reg_byte) u8::from(turn == Some(proof.turn_id.as_str())),
                window = in(reg_byte) u8::from(proof.compaction_window_id == identity.compaction_window_id),
                boundary = in(reg_byte) u8::from(proof.boundary_item_id == identity.boundary_item_id),
                malformed = label { return Err(MalformedApplicationProof); },
                mismatch = label { return Err(PostCompactRecoveryFailureClass::BoundaryMismatch); },
                options(nomem, nostack),
            );
        }
    }
    let text = marker.expect("marked checkpoint").handoff_text.as_deref();
    // SAFETY: input-only branches; Rust owns the note and identity on every exit.
    unsafe {
        core::arch::asm!(
            "test {applied}, {applied}",
            "jz {pending}",
            "test {note}, {note}",
            "jz {consumed}",
            applied = in(reg_byte) u8::from(has_application),
            note = in(reg_byte) u8::from(text.is_some()),
            pending = label {
                return Ok((RecoveryDisposition::Pending, PostCompactRecoveryRuntimeState::pending(identity, text.map(str::to_owned))));
            },
            consumed = label { return Ok((RecoveryDisposition::Consumed, Absent)); },
            options(nomem, nostack),
        );
    }
    let note = bounded_reminder(text.expect("consumed handoff"))
        .map_err(|_| PostCompactRecoveryFailureClass::PacketCap)?;
    Ok((
        RecoveryDisposition::Consumed,
        PostCompactRecoveryRuntimeState::ReminderOnly { identity, note },
    ))
}

pub(crate) fn identity_from_compaction(
    compacted: &CompactedItem,
) -> Result<PostCompactRecoveryIdentity, PostCompactRecoveryFailureClass> {
    let marker = compacted
        .post_compact_recovery
        .as_ref()
        .ok_or(PostCompactRecoveryFailureClass::MalformedMarker)?;
    if let Some(text) = &marker.handoff_text
        && (text.trim().is_empty() || marker.handoff_preparation != HandoffPreparation::Available)
    {
        return Err(PostCompactRecoveryFailureClass::MalformedMarker);
    }
    let compaction_window_id = compacted
        .window_id
        .as_deref()
        .filter(|window_id| is_uuid_v7(window_id))
        .ok_or(PostCompactRecoveryFailureClass::MalformedMarker)?;
    let replacement_history = compacted
        .replacement_history
        .as_deref()
        .ok_or(PostCompactRecoveryFailureClass::MalformedMarker)?;
    let boundary_item_id = replacement_history
        .last()
        .and_then(|item| item.id())
        .map(ToString::to_string)
        .filter(|boundary_item_id| !boundary_item_id.is_empty())
        .ok_or(PostCompactRecoveryFailureClass::MalformedMarker)?;
    let boundary_occurrences = replacement_history
        .iter()
        .filter(|item| {
            item.id()
                .is_some_and(|item_id| item_id.as_str() == boundary_item_id.as_str())
        })
        .count();
    if boundary_occurrences != 1 {
        return Err(PostCompactRecoveryFailureClass::MalformedMarker);
    }

    if marker.boundary_item_id.is_empty() {
        return Err(PostCompactRecoveryFailureClass::MalformedMarker);
    }
    if marker.boundary_item_id != boundary_item_id {
        return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
    }
    let live_start_item_id = if let Some(first_live) = &marker.first_live_item_id {
        if marker.after_replacement || first_live.is_empty() {
            return Err(PostCompactRecoveryFailureClass::MalformedMarker);
        }
        Some(
            crate::compact::live_start_item_id(replacement_history, first_live)
                .map_err(|_| PostCompactRecoveryFailureClass::BoundaryMismatch)?,
        )
    } else {
        None
    };

    Ok(PostCompactRecoveryIdentity {
        compaction_window_id: compaction_window_id.to_string(),
        boundary_item_id,
        live_start_item_id,
        after_replacement: marker.after_replacement,
    })
}

fn is_uuid_v7(value: &str) -> bool {
    Uuid::parse_str(value)
        .ok()
        .is_some_and(|uuid| uuid.get_version_num() == 7)
}

#[cfg(test)]
#[path = "post_compact_recovery_tests.rs"]
mod tests;
