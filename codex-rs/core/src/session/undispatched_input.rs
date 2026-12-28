//! Live history contributions awaiting their first ordinary model request.

use super::Session;
use super::StepContext;
use super::StepSelection;
use super::TurnContext;
use crate::context_manager::ContextManager;
use crate::user_message_admission::UserMessageAttachment;
use codex_protocol::ResponseItemId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::OnceLock;

pub(crate) enum RecordingIntent<'a> {
    History,
    Continuation,
    Attachment(&'a UserMessageAttachment, Option<&'a StepSelection>),
}

#[derive(Default)]
pub(crate) struct UndispatchedInput {
    entries: VecDeque<Contribution>,
}

struct Contribution {
    id: ResponseItemId,
    attachment: Option<UserMessageAttachment>,
    dispatched_through: Option<Arc<OnceLock<()>>>,
}

struct AttachmentSelection {
    id: ResponseItemId,
    selection: StepSelection,
}

pub(super) struct SamplingInputSnapshot {
    pub(super) history: ContextManager,
    pub(super) first_attachment_batch: Option<ResponseItemId>,
    pub(super) dispatched: Arc<OnceLock<()>>,
}

impl UndispatchedInput {
    fn outstanding(&mut self) -> &mut VecDeque<Contribution> {
        if let Some(index) = self.entries.iter().rposition(|entry| {
            entry
                .dispatched_through
                .as_ref()
                .is_some_and(|ack| ack.get().is_some())
        }) {
            self.entries.drain(..=index);
        }
        &mut self.entries
    }

    pub(crate) fn first_id(&mut self) -> Option<ResponseItemId> {
        self.outstanding().front().map(|entry| entry.id.clone())
    }

    pub(crate) fn record(&mut self, id: ResponseItemId, attachment: Option<UserMessageAttachment>) {
        self.entries.push_back(Contribution {
            id,
            attachment,
            dispatched_through: None,
        });
    }

    pub(super) fn record_prepared(
        &mut self,
        turn: &TurnContext,
        items: &[codex_history::ResponseItemEnvelope],
        intent: RecordingIntent<'_>,
    ) {
        if matches!(intent, RecordingIntent::History) {
            return;
        }
        for item in items {
            if !crate::context_manager::is_api_message(&item.item, item.metadata.as_ref()) {
                continue;
            }
            let Some(id) = item.id() else { continue };
            let mut requirement = None;
            if let RecordingIntent::Attachment(attachment, selection) = intent {
                requirement = Some(attachment.clone());
                if let Some(selection) = selection {
                    turn.bind_attachment_selection(id.clone(), selection.clone());
                }
            }
            self.record(id.clone(), requirement);
        }
    }

    fn seal(&mut self) -> Arc<OnceLock<()>> {
        // Retries with an unchanged tail acknowledge exactly the same prefix.
        self.entries
            .back_mut()
            .map(|last| Arc::clone(last.dispatched_through.get_or_insert_default()))
            .unwrap_or_default()
    }
}

impl TurnContext {
    pub(super) fn bind_attachment_selection(&self, id: ResponseItemId, selection: StepSelection) {
        self.extension_data
            .insert(AttachmentSelection { id, selection });
    }
}

impl Session {
    pub(super) async fn attachment_selection(&self, turn: &TurnContext) -> Option<StepSelection> {
        let pinned = turn.extension_data.get::<AttachmentSelection>()?;
        self.state
            .lock()
            .await
            .undispatched_input
            .outstanding()
            .iter()
            .any(|entry| entry.id == pinned.id)
            .then(|| pinned.selection.clone())
    }

    pub(super) async fn sampling_input_snapshot(
        &self,
        step: &StepContext,
    ) -> CodexResult<SamplingInputSnapshot> {
        let mut state = self.state.lock().await;
        let entries = state.undispatched_input.outstanding();
        let mut first_attachment_batch = None;
        for attachment in entries.iter().filter_map(|entry| entry.attachment.as_ref()) {
            if !attachment.supported_by(&step.turn, &step.settings.model_info, &step.environments) {
                return Err(CodexErr::InvalidRequest(
                    "the receiving turn cannot use this attachment".to_string(),
                ));
            }
            first_attachment_batch = entries.front().map(|entry| entry.id.clone());
        }
        Ok(SamplingInputSnapshot {
            history: state.clone_history(),
            first_attachment_batch,
            dispatched: state.undispatched_input.seal(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_covers_only_the_frozen_history_prefix() {
        let mut input = UndispatchedInput::default();
        let first = ResponseItemId::new("first");
        let second = ResponseItemId::new("second");
        input.record(first.clone(), None);
        let sent = input.seal();
        input.record(second.clone(), None);
        assert_eq!(input.first_id(), Some(first));
        sent.set(()).unwrap();
        assert_eq!(input.first_id(), Some(second));
        input.seal().set(()).unwrap();
        assert_eq!(input.first_id(), None);
    }
}
