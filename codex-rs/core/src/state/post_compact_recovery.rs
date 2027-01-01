use codex_history::PostCompactRecoveryAppliedItem;
use codex_history::PostCompactRecoveryPayloadKind;

use crate::context::InternalModelContextFragment;
use crate::context::PostCompactRecoveryContext;
use crate::context::RecoveryProjection;
use crate::context::bounded_reminder;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PostCompactRecoveryIdentity {
    pub(crate) compaction_window_id: String,
    pub(crate) boundary_item_id: String,
    /// Derived from the marker's first contribution and its installed call dependencies before prompt projection.
    pub(crate) live_start_item_id: Option<codex_protocol::ResponseItemId>,
    pub(crate) after_replacement: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingPostCompactRecovery {
    identity: PostCompactRecoveryIdentity,
    content: PendingPostCompactRecoveryContent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PendingPostCompactRecoveryContent {
    Unprepared { handoff_text: Option<String> },
    Prepared(PostCompactRecoveryContext),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PostCompactRecoveryFailureClass {
    #[error("canonical_persistence_indeterminate")]
    CanonicalPersistenceIndeterminate,
    #[error("malformed_marker")]
    MalformedMarker,
    #[error("malformed_application_proof")]
    MalformedApplicationProof,
    #[error("boundary_mismatch")]
    BoundaryMismatch,
    #[error("serialization")]
    Serialization,
    #[error("packet_cap")]
    PacketCap,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PostCompactRecoveryRuntimeState {
    #[default]
    Absent,
    Pending(PendingPostCompactRecovery),
    ReminderOnly {
        identity: PostCompactRecoveryIdentity,
        note: InternalModelContextFragment,
    },
    Blocked(PostCompactRecoveryFailureClass),
}

impl PostCompactRecoveryRuntimeState {
    pub(crate) fn pending(
        identity: PostCompactRecoveryIdentity,
        handoff_text: Option<String>,
    ) -> Self {
        Self::Pending(PendingPostCompactRecovery {
            identity,
            content: PendingPostCompactRecoveryContent::Unprepared { handoff_text },
        })
    }

    pub(crate) fn pending_with_packet(
        identity: PostCompactRecoveryIdentity,
        packet: PostCompactRecoveryContext,
    ) -> Self {
        Self::Pending(PendingPostCompactRecovery {
            identity,
            content: PendingPostCompactRecoveryContent::Prepared(packet),
        })
    }

    pub(crate) fn prompt_identity(
        &self,
    ) -> Result<Option<&PostCompactRecoveryIdentity>, PostCompactRecoveryFailureClass> {
        match self {
            Self::Absent => Ok(None),
            Self::Blocked(failure) => Err(*failure),
            Self::Pending(pending) => Ok(Some(&pending.identity)),
            Self::ReminderOnly { identity, .. } => Ok(Some(identity)),
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_identity(&self) -> Option<&PostCompactRecoveryIdentity> {
        match self {
            Self::Pending(pending) => Some(&pending.identity),
            Self::Absent | Self::ReminderOnly { .. } | Self::Blocked(_) => None,
        }
    }

    // Merge-safety anchor: synthesis and prewarm can read a saved note before developer recovery is prepared, without populating the cache or consuming the proof.
    pub(crate) fn projection_snapshot(
        &self,
    ) -> Result<
        Option<(PostCompactRecoveryIdentity, RecoveryProjection)>,
        PostCompactRecoveryFailureClass,
    > {
        match self {
            Self::Absent => Ok(None),
            Self::Blocked(failure) => Err(*failure),
            Self::ReminderOnly { identity, note } => Ok(Some((
                identity.clone(),
                RecoveryProjection::Reminder(note.clone()),
            ))),
            Self::Pending(pending) => {
                let projection = match &pending.content {
                    PendingPostCompactRecoveryContent::Unprepared { handoff_text: None } => {
                        return Ok(None);
                    }
                    PendingPostCompactRecoveryContent::Unprepared {
                        handoff_text: Some(text),
                    } => RecoveryProjection::Reminder(
                        bounded_reminder(text)
                            .map_err(|_| PostCompactRecoveryFailureClass::PacketCap)?,
                    ),
                    PendingPostCompactRecoveryContent::Prepared(packet) => {
                        RecoveryProjection::Pending(packet.clone())
                    }
                };
                Ok(Some((pending.identity.clone(), projection)))
            }
        }
    }

    pub(crate) fn blocked_failure(&self) -> Option<PostCompactRecoveryFailureClass> {
        match self {
            Self::Blocked(failure) => Some(*failure),
            Self::Absent | Self::ReminderOnly { .. } | Self::Pending(_) => None,
        }
    }

    pub(crate) fn pending_content(
        &self,
    ) -> Result<
        Option<(
            PostCompactRecoveryIdentity,
            PendingPostCompactRecoveryContent,
        )>,
        PostCompactRecoveryFailureClass,
    > {
        match self {
            Self::Absent | Self::ReminderOnly { .. } => Ok(None),
            Self::Blocked(failure) => Err(*failure),
            Self::Pending(pending) => Ok(Some((pending.identity.clone(), pending.content.clone()))),
        }
    }

    pub(crate) fn cache_packet(
        &mut self,
        identity: &PostCompactRecoveryIdentity,
        packet: PostCompactRecoveryContext,
    ) -> Result<(), PostCompactRecoveryFailureClass> {
        match self {
            Self::Blocked(failure) => Err(*failure),
            Self::Pending(pending) if pending.identity == *identity => match &pending.content {
                PendingPostCompactRecoveryContent::Prepared(cached) if cached != &packet => {
                    Err(PostCompactRecoveryFailureClass::BoundaryMismatch)
                }
                PendingPostCompactRecoveryContent::Prepared(_) => Ok(()),
                PendingPostCompactRecoveryContent::Unprepared { .. } => {
                    pending.content = PendingPostCompactRecoveryContent::Prepared(packet);
                    Ok(())
                }
            },
            Self::Absent | Self::ReminderOnly { .. } | Self::Pending(_) => {
                Err(PostCompactRecoveryFailureClass::BoundaryMismatch)
            }
        }
    }

    pub(crate) fn application_for_sampling_success(
        &self,
        identity: &PostCompactRecoveryIdentity,
        turn_id: &str,
    ) -> Result<PostCompactRecoveryAppliedItem, PostCompactRecoveryFailureClass> {
        // Merge-safety anchor: every application must match the pending packet. Persistent threads require durable proof; ephemeral threads consume only their own copy. Explicit recall retains its independent thread-mismatch diagnostics.
        match self {
            Self::Blocked(failure) => Err(*failure),
            Self::Pending(pending)
                if pending.identity == *identity && !turn_id.trim().is_empty() =>
            {
                let payload_kind = match &pending.content {
                    PendingPostCompactRecoveryContent::Prepared(packet)
                        if packet.handoff().is_some() =>
                    {
                        PostCompactRecoveryPayloadKind::HandoffAndRecovery
                    }
                    PendingPostCompactRecoveryContent::Prepared(_) => {
                        PostCompactRecoveryPayloadKind::RecoveryOnly
                    }
                    PendingPostCompactRecoveryContent::Unprepared { .. } => {
                        return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
                    }
                };
                Ok(PostCompactRecoveryAppliedItem {
                    compaction_window_id: identity.compaction_window_id.clone(),
                    boundary_item_id: identity.boundary_item_id.clone(),
                    turn_id: turn_id.to_string(),
                    payload_kind,
                })
            }
            Self::Absent | Self::ReminderOnly { .. } | Self::Pending(_) => {
                Err(PostCompactRecoveryFailureClass::BoundaryMismatch)
            }
        }
    }

    pub(crate) fn clear_after_application(
        &mut self,
        applied: &PostCompactRecoveryAppliedItem,
    ) -> Result<(), PostCompactRecoveryFailureClass> {
        let Self::Pending(pending) = self else {
            return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
        };
        if pending.identity.compaction_window_id != applied.compaction_window_id
            || pending.identity.boundary_item_id != applied.boundary_item_id
            || applied.turn_id.trim().is_empty()
        {
            return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
        }
        let PendingPostCompactRecoveryContent::Prepared(packet) = &pending.content else {
            return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
        };
        *self = match packet.handoff() {
            Some(note) => Self::ReminderOnly {
                identity: pending.identity.clone(),
                note: note.clone(),
            },
            None => Self::Absent,
        };
        Ok(())
    }

    pub(crate) fn block(&mut self, failure: PostCompactRecoveryFailureClass) {
        *self = Self::Blocked(failure);
    }
}

#[cfg(test)]
#[path = "post_compact_recovery_tests.rs"]
mod tests;
