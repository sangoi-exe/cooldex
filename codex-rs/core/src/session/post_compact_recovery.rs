use codex_context_fragments::set_annotated_content;
use codex_context_fragments::to_annotated_content;
use codex_history::RolloutItem;
use codex_protocol::ResponseItemId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemProvenance;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use tracing::warn;

use super::Session;
use super::TurnContext;
use crate::context::CompactionSummary;
use crate::context::ContextualUserFragment;
use crate::context::PostCompactRecoveryContext;
use crate::context::PostCompactRecoveryContextError;
use crate::context::RecoveryProjection;
use crate::context::UserGoalUpdate;
use crate::context::is_contextual_user_fragment;
use crate::event_mapping::user_input_parts_with_kinds;
use crate::state::PendingPostCompactRecoveryContent;
use crate::state::PostCompactRecoveryFailureClass;
use crate::state::PostCompactRecoveryIdentity;
use crate::tool_batch::ToolItemKind;
use crate::tool_batch::classify_tool_item;
use crate::tool_batch::complete_trailing_tool_batch;

impl Session {
    pub(super) async fn prepare_post_compact_recovery(
        &self,
        input: &mut Vec<ResponseItem>,
    ) -> CodexResult<Option<PostCompactRecoveryIdentity>> {
        let state = self.state.lock().await;
        let Some((identity, content)) = state
            .post_compact_recovery
            .pending_content()
            .map_err(blocked_error)?
        else {
            let projection = state
                .post_compact_recovery
                .projection_snapshot()
                .map_err(blocked_error)?;
            drop(state);
            if let Some((identity, projection)) = projection
                && let Err(failure) =
                    insert_post_compact_recovery_packet(input, &identity, projection)
            {
                return Err(self.block_post_compact_recovery(failure).await);
            }
            return Ok(None);
        };
        drop(state);
        let packet = match content {
            PendingPostCompactRecoveryContent::Prepared(packet) => packet,
            PendingPostCompactRecoveryContent::Unprepared { handoff_text } => {
                let packet = match PostCompactRecoveryContext::new(
                    &identity.compaction_window_id,
                    &identity.boundary_item_id,
                    handoff_text.as_deref(),
                ) {
                    Ok(packet) => packet,
                    Err(error) => {
                        return Err(self
                            .block_post_compact_recovery(context_failure_class(&error))
                            .await);
                    }
                };
                let cache_result = {
                    let mut state = self.state.lock().await;
                    state
                        .post_compact_recovery
                        .cache_packet(&identity, packet.clone())
                };
                if let Err(failure) = cache_result {
                    return Err(self.block_post_compact_recovery(failure).await);
                }
                packet
            }
        };

        // Merge-safety anchor: normal sampling retains its current failure-to-block behavior;
        // the extracted placement helper is also used by a read-only pre-compaction snapshot.
        match insert_post_compact_recovery_packet(
            input,
            &identity,
            RecoveryProjection::Pending(packet),
        ) {
            Ok(()) => Ok(Some(identity)),
            Err(failure) => Err(self.block_post_compact_recovery(failure).await),
        }
    }

    /// Records a recovery proof only while the sampling task remains uncancelled after persistence-publication admission, and publishes proof failures before retirement can hide them.
    pub(crate) async fn record_post_compact_recovery_sampling_success_for_task(
        &self,
        identity: &PostCompactRecoveryIdentity,
        turn_context: &TurnContext,
        cancellation_token: &tokio_util::sync::CancellationToken,
    ) -> CodexResult<()> {
        // Merge-safety anchor: retain the shared persistence-publication permit from the application proof through the matching live clear or fatal error publication, so retirement cannot hide a proven failure while tools drain. A retiring lifecycle cancels this task token before releasing the shared permit.
        let _persistence_guard = self.acquire_thread_settings_persistence().await;
        if cancellation_token.is_cancelled() {
            return Err(CodexErr::TurnAborted);
        }
        let result = self
            .record_post_compact_recovery_sampling_success_inner(identity, turn_context)
            .await;
        if let Err(error) = &result {
            self.emit_turn_error_lifecycle(
                turn_context,
                error.to_codex_protocol_error(),
                error.details(),
            )
            .await;
            self.track_turn_codex_error(turn_context, error);
            self.send_event(
                turn_context,
                EventMsg::Error(error.to_error_event(/*message_prefix*/ None)),
            )
            .await;
        }
        result
    }

    async fn record_post_compact_recovery_sampling_success_inner(
        &self,
        identity: &PostCompactRecoveryIdentity,
        turn_context: &TurnContext,
    ) -> CodexResult<()> {
        let application = {
            let state = self.state.lock().await;
            state
                .post_compact_recovery
                .application_for_sampling_success(identity, &turn_context.sub_id)
        };
        let application = match application {
            Ok(application) => application,
            Err(failure) => return Err(self.block_post_compact_recovery(failure).await),
        };
        if !turn_context.config.ephemeral {
            let live_thread = match self
                .live_thread_for_persistence("append the post-compact recovery application proof")
            {
                Ok(live_thread) => live_thread,
                Err(error) => {
                    return Err(CodexErr::Fatal(format!(
                        "failed to persist post-compact recovery application proof: {error}"
                    )));
                }
            };
            if let Err(error) = live_thread
                .append_items_durably(&[RolloutItem::PostCompactRecoveryApplied(
                    application.clone(),
                )])
                .await
            {
                return Err(CodexErr::Fatal(format!(
                    "failed to persist post-compact recovery application proof: {error}"
                )));
            }
        }
        let mut state = self.state.lock().await;
        if let Err(failure) = state
            .post_compact_recovery
            .clear_after_application(&application)
        {
            state.post_compact_recovery.block(failure);
            return Err(CodexErr::Fatal(format!(
                "post-compact recovery application no longer matches live state: {failure}"
            )));
        }
        Ok(())
    }

    async fn block_post_compact_recovery(
        &self,
        failure: PostCompactRecoveryFailureClass,
    ) -> CodexErr {
        let mut state = self.state.lock().await;
        state.post_compact_recovery.block(failure);
        blocked_error(failure)
    }
}

pub(super) struct RecoveryLandmarks {
    boundary_index: usize,
    live_start: Option<usize>,
    ends_in_output: bool,
}

// Merge-safety anchor: fork validation and prompt insertion require the same unique terminal and live start in the rebuilt history.
pub(super) fn recovery_landmarks<'a>(
    input: impl Clone + Iterator<Item = &'a ResponseItem>,
    identity: &PostCompactRecoveryIdentity,
) -> Result<RecoveryLandmarks, PostCompactRecoveryFailureClass> {
    let mut boundary = None;
    for (index, item) in input.clone().enumerate() {
        if item
            .id()
            .is_some_and(|item_id| item_id.as_str() == identity.boundary_item_id.as_str())
            && boundary.replace((index, item)).is_some()
        {
            return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
        }
    }
    let Some((boundary_index, terminal)) = boundary else {
        return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
    };
    let ends_in_output = match classify_tool_item(terminal) {
        ToolItemKind::UnsupportedOutput => {
            return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
        }
        ToolItemKind::Output => true,
        ToolItemKind::Call | ToolItemKind::UnsupportedCall | ToolItemKind::NonTool => false,
    };
    if identity.after_replacement && identity.live_start_item_id.is_some() {
        return Err(PostCompactRecoveryFailureClass::BoundaryMismatch);
    }
    // A live injection can itself contain a checkpoint-shaped response item.
    // Only the historical prefix can identify what the operation summarized.
    let live_start = identity
        .live_start_item_id
        .as_ref()
        .map(|id| crate::compact::undispatched_input_index(input.take(boundary_index + 1), id))
        .transpose()
        .map_err(|_| PostCompactRecoveryFailureClass::BoundaryMismatch)?;
    Ok(RecoveryLandmarks {
        boundary_index,
        live_start,
        ends_in_output,
    })
}

/// Inserts one already-materialized packet at the canonical recovery boundary without touching
/// session state. Callers own packet construction, caching, and failure-state transitions.
pub(super) fn insert_post_compact_recovery_packet(
    input: &mut Vec<ResponseItem>,
    identity: &PostCompactRecoveryIdentity,
    projection: RecoveryProjection,
) -> Result<(), PostCompactRecoveryFailureClass> {
    let RecoveryLandmarks {
        boundary_index,
        live_start,
        ends_in_output,
    } = recovery_landmarks(input.iter(), identity)?;
    let (boundary, reminder) = match projection {
        RecoveryProjection::Pending(packet) => {
            let reminder = packet.handoff().cloned();
            (Some(packet), reminder)
        }
        RecoveryProjection::Reminder(note) => (None, Some(note)),
    };
    // Merge-safety anchor: the proof binds the final installed item. A typed checkpoint fixes placement even without a note or when later notifications reference an earlier call.
    let installed = &input[..=boundary_index];
    let historical = &installed[..live_start.unwrap_or(installed.len())];
    let mut insertion_index = if identity.after_replacement {
        installed.len()
    } else if let Some(checkpoint) = historical.iter().rposition(is_checkpoint) {
        let removed = if reminder.is_some() {
            input
                .extract_if(..checkpoint, |item| !retain_uncovered_content(item))
                .count()
        } else {
            0
        };
        checkpoint + 1 - removed
    } else if let Some(start) = live_start {
        start
    } else {
        let mut index = if ends_in_output {
            complete_trailing_tool_batch(installed)
                .map_err(|reason| {
                    warn!(%reason, "post-compact recovery boundary ends an invalid native tool batch");
                    PostCompactRecoveryFailureClass::BoundaryMismatch
                })?.range.start
        } else {
            installed.len()
        };
        while reminder.is_some()
            && index > 0
            && UserGoalUpdate::message_text(&installed[index - 1]).is_some()
        {
            index -= 1;
        }
        index
    };
    let compaction_window_id = &identity.compaction_window_id;
    if let Some(packet) = boundary {
        let mut recovery_item = ContextualUserFragment::into(packet);
        recovery_item.set_id(Some(ResponseItemId::with_suffix(
            "msg",
            format_args!("{compaction_window_id}-recovery"),
        )));
        input.insert(insertion_index, recovery_item);
        insertion_index += 1;
    }
    if let Some(note) = reminder {
        let mut item = ContextualUserFragment::into(note);
        item.set_id(Some(ResponseItemId::with_suffix(
            "msg",
            format_args!("{compaction_window_id}-handoff"),
        )));
        input.insert(insertion_index, item);
    }
    Ok(())
}

pub(crate) fn is_checkpoint(item: &ResponseItem) -> bool {
    match item {
        ResponseItem::Compaction { .. } | ResponseItem::ContextCompaction { .. } => true,
        ResponseItem::Message {
            role,
            internal_chat_message_metadata_passthrough: Some(metadata),
            ..
        } if role == "user" => metadata.content_item_kinds.as_deref().is_some_and(
            |kinds| matches!(kinds, [kind] if kind.as_str() == CompactionSummary::KIND),
        ),
        _ => false,
    }
}

fn retain_uncovered_content(item: &mut ResponseItem) -> bool {
    let ResponseItem::Message {
        role,
        content,
        internal_chat_message_metadata_passthrough,
        ..
    } = item
    else {
        return true;
    };
    if role != "user" {
        return true;
    }
    let metadata = internal_chat_message_metadata_passthrough.as_ref();
    let kinds = metadata
        .and_then(|metadata| metadata.content_item_kinds.as_deref())
        .unwrap_or_default();
    let mut remove = vec![false; content.len()];
    for (index, part) in user_input_parts_with_kinds(content, kinds) {
        if !matches!(part, ContentItem::InputText { .. }) {
            continue;
        }
        let kind = kinds.get(index);
        let source = metadata
            .and_then(|metadata| metadata.content_item_metadata.as_ref())
            .and_then(|sources| sources.get(index));
        remove[index] = kind.is_none_or(|kind| {
            matches!(
                kind.as_str(),
                "user.text" | "user.answered_question" | "unknown" | ""
            )
        }) && source.is_none_or(|source| {
            matches!(
                source.provenance,
                ContentItemProvenance::User | ContentItemProvenance::Unknown
            )
        }) && !is_contextual_user_fragment(part);
    }
    if !remove.contains(&true) {
        return true;
    }
    if remove.iter().all(|covered| *covered) {
        return false;
    }
    let parts: Vec<_> = to_annotated_content(item)
        .expect("matched message")
        .into_iter()
        .zip(remove)
        .filter_map(|(part, remove)| (!remove).then_some(part))
        .collect();
    set_annotated_content(item, parts).expect("matched message");
    true
}

fn context_failure_class(
    error: &PostCompactRecoveryContextError,
) -> PostCompactRecoveryFailureClass {
    match error {
        PostCompactRecoveryContextError::Serialization(_) => {
            PostCompactRecoveryFailureClass::Serialization
        }
        PostCompactRecoveryContextError::PacketCap => PostCompactRecoveryFailureClass::PacketCap,
    }
}

fn blocked_error(failure: PostCompactRecoveryFailureClass) -> CodexErr {
    CodexErr::Fatal(format!("post-compact recovery is blocked: {failure}"))
}
