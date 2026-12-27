use crate::environment_selection::TurnEnvironmentSnapshot;
use crate::environment_selection::TurnEnvironmentState;
use crate::hook_runtime::HookRuntimeOutcome;
use crate::session::TurnInput;
use crate::session::step_context::StepSelection;
use crate::session::turn_context::TurnContext;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::openai_models::InputModality;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::permissions::ReadDenyMatcher;
use codex_protocol::turn_input::NotSubmittedReason;
use codex_utils_path_uri::PathUri;
use futures::future::BoxFuture;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use tokio::sync::oneshot;

/// What the receiving turn must be able to consume before recording a user message.
#[derive(Clone, Debug)]
pub enum UserMessageAttachment {
    Image,
    LocalDocument(PathBuf),
}

impl UserMessageAttachment {
    fn supported_by(
        &self,
        turn: &TurnContext,
        model: &ModelInfo,
        environments: &TurnEnvironmentSnapshot,
    ) -> bool {
        match self {
            Self::Image => model.input_modalities.contains(&InputModality::Image),
            Self::LocalDocument(path) => {
                let Some(TurnEnvironmentState::Ready(primary)) = environments.environments.first()
                else {
                    return false;
                };
                if primary.environment().is_remote() {
                    return false;
                }
                let Ok(path) = PathUri::from_host_native_path(path) else {
                    return false;
                };
                let sandbox = primary
                    .sandbox_context(turn.granted_permissions(&primary.selection.environment_id));
                let context = sandbox.policy_context();
                let policy = sandbox
                    .permissions
                    .clone()
                    .materialize_project_roots_with_path_uris(&sandbox.workspace_roots)
                    .file_system_sandbox_policy();
                policy.resolve_access(&path, &context).can_read()
                    && !ReadDenyMatcher::from_context(&policy, &context)
                        .is_some_and(|matcher| matcher.is_read_denied_uri(&path, &context))
            }
        }
    }
}

/// Routing is complete. The caller can release its submission permit before waiting for hooks.
pub enum UserMessageRouting<'a> {
    Pending(BoxFuture<'a, Result<UserMessageAdmission, UserMessageAdmissionError>>),
    NotSubmitted(NotSubmittedReason),
}

#[derive(Clone)]
pub(crate) enum AdmissionTarget {
    Routed,
    Recorded(Option<UserMessageAttachment>),
    Persisted,
}

/// The turn that accepted a submitted user message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UserMessageAdmission {
    /// Core installed a new turn for the submitted message.
    Started { turn_id: String },
    /// Core accepted the submitted message into an already-running turn.
    Steered { turn_id: String },
}

/// Explains why a submitted user message did not reach its requested admission point.
#[derive(Debug)]
pub enum UserMessageAdmissionError {
    /// Core rejected the submission before admitting it to a turn.
    Admission(CodexErr),
    /// A user-prompt hook rejected the submitted message.
    RejectedByHook,
    /// The owning task finished before the submitted message was persisted.
    TaskEndedBeforePersistence,
    /// The admitted message could not be durably written to the rollout.
    PersistenceFailed(CodexErr),
}

impl From<UserMessageAdmissionError> for CodexErr {
    fn from(error: UserMessageAdmissionError) -> Self {
        match error {
            UserMessageAdmissionError::Admission(error) => error,
            UserMessageAdmissionError::RejectedByHook => {
                Self::InvalidRequest("user message was rejected by a hook".to_string())
            }
            UserMessageAdmissionError::TaskEndedBeforePersistence => Self::InternalAgentDied,
            UserMessageAdmissionError::PersistenceFailed(error) => error,
        }
    }
}

#[derive(Default)]
pub(crate) struct PendingUserMessageAdmissions {
    pending: Mutex<HashMap<String, PendingUserMessageAdmission>>,
}

struct PendingUserMessageAdmission {
    client_id: Option<String>,
    sender: oneshot::Sender<Result<UserMessageAdmission, UserMessageAdmissionError>>,
    target: AdmissionTarget,
    steer_step: Option<StepSelection>,
    approved_hook: Option<HookRuntimeOutcome>,
    state: PendingUserMessageAdmissionState,
}

enum PendingUserMessageAdmissionState {
    WaitingForAdmission,
    Admitted(UserMessageAdmission),
    Settled,
}

impl PendingUserMessageAdmissions {
    pub(crate) fn register(
        &self,
        submission_id: String,
        client_id: Option<String>,
        target: AdmissionTarget,
    ) -> (
        PendingUserMessageAdmissionGuard<'_>,
        oneshot::Receiver<Result<UserMessageAdmission, UserMessageAdmissionError>>,
    ) {
        let (sender, receiver) = oneshot::channel();
        // Only the routing reply is needed for immediate admission. Otherwise either the
        // recorder or the routing reply may arrive first.
        let state = if matches!(target, AdmissionTarget::Routed) {
            PendingUserMessageAdmissionState::Settled
        } else {
            PendingUserMessageAdmissionState::WaitingForAdmission
        };
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                submission_id.clone(),
                PendingUserMessageAdmission {
                    client_id: client_id.filter(|_| !matches!(target, AdmissionTarget::Routed)),
                    sender,
                    target,
                    steer_step: None,
                    approved_hook: None,
                    state,
                },
            );
        (
            PendingUserMessageAdmissionGuard {
                admissions: self,
                submission_id,
            },
            receiver,
        )
    }

    pub(crate) fn complete(
        &self,
        submission_id: &str,
        admission: CodexResult<UserMessageAdmission>,
    ) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = pending.get_mut(submission_id) else {
            return;
        };

        match admission {
            Ok(admission) => match &entry.state {
                PendingUserMessageAdmissionState::WaitingForAdmission => {
                    entry.state = PendingUserMessageAdmissionState::Admitted(admission);
                }
                PendingUserMessageAdmissionState::Settled => {
                    if let Some(entry) = pending.remove(submission_id) {
                        let _ = entry.sender.send(Ok(admission));
                    }
                }
                PendingUserMessageAdmissionState::Admitted(_) => {}
            },
            Err(error) => {
                if let Some(entry) = pending.remove(submission_id) {
                    let _ = entry
                        .sender
                        .send(Err(UserMessageAdmissionError::Admission(error)));
                }
            }
        }
    }

    pub(crate) fn target(&self, client_id: &str) -> Option<AdmissionTarget> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|entry| entry.client_id.as_deref() == Some(client_id))
            .map(|entry| entry.target.clone())
    }

    pub(crate) fn is_attachment(&self, input: &TurnInput) -> bool {
        matches!(input, TurnInput::UserInput { client_id: Some(id), .. }
            if matches!(self.target(id), Some(AdmissionTarget::Recorded(Some(_)))))
    }

    fn with_input<T>(
        &self,
        input: &TurnInput,
        update: impl FnOnce(&mut PendingUserMessageAdmission) -> T,
    ) -> Option<T> {
        let TurnInput::UserInput {
            client_id: Some(id),
            ..
        } = input
        else {
            return None;
        };
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values_mut()
            .find(|entry| entry.client_id.as_ref() == Some(id))
            .map(update)
    }

    pub(crate) fn bind_steer_step(&self, input: &TurnInput, step: StepSelection) -> bool {
        self.with_input(input, |entry| entry.steer_step = Some(step))
            .is_some()
    }

    pub(crate) fn take_steer_step(&self, input: &TurnInput) -> Option<StepSelection> {
        self.with_input(input, |entry| entry.steer_step.take())
            .flatten()
    }

    pub(crate) fn approve_reopen(&self, input: &TurnInput, hook: HookRuntimeOutcome) -> bool {
        self.with_input(input, |entry| entry.approved_hook = Some(hook))
            .is_some()
    }

    pub(crate) fn take_approved_hook(&self, input: &TurnInput) -> Option<HookRuntimeOutcome> {
        self.with_input(input, |entry| entry.approved_hook.take())
            .flatten()
    }

    pub(crate) fn accepts_input(
        &self,
        input: &TurnInput,
        turn: &TurnContext,
        model: &ModelInfo,
        environments: &TurnEnvironmentSnapshot,
    ) -> bool {
        if let TurnInput::UserInput {
            client_id: Some(id),
            ..
        } = input
            && let Some(AdmissionTarget::Recorded(Some(attachment))) = self.target(id)
            && !attachment.supported_by(turn, model, environments)
        {
            self.settle(
                id,
                Err(UserMessageAdmissionError::Admission(
                    CodexErr::InvalidRequest(
                        "the receiving turn cannot use this attachment".to_string(),
                    ),
                )),
            );
            return false;
        }
        true
    }

    pub(crate) fn associate_steered_by_client_id(&self, client_id: &str, turn_id: &str) {
        let submission_id = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find_map(|(submission_id, entry)| {
                (matches!(
                    &entry.state,
                    PendingUserMessageAdmissionState::WaitingForAdmission
                        | PendingUserMessageAdmissionState::Settled
                ) && entry.client_id.as_deref() == Some(client_id))
                .then(|| submission_id.clone())
            });
        if let Some(submission_id) = submission_id {
            self.complete(
                &submission_id,
                Ok(UserMessageAdmission::Steered {
                    turn_id: turn_id.to_string(),
                }),
            );
        }
    }

    pub(crate) fn settle(&self, client_id: &str, result: Result<(), UserMessageAdmissionError>) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(submission_id) = pending.iter().find_map(|(submission_id, entry)| {
            (entry.client_id.as_deref() == Some(client_id)).then(|| submission_id.clone())
        }) else {
            return;
        };

        if let Err(error) = result {
            if let Some(entry) = pending.remove(&submission_id) {
                let _ = entry.sender.send(Err(error));
            }
            return;
        }

        let Some(entry) = pending.get_mut(&submission_id) else {
            return;
        };
        match std::mem::replace(&mut entry.state, PendingUserMessageAdmissionState::Settled) {
            PendingUserMessageAdmissionState::Admitted(admission) => {
                if let Some(entry) = pending.remove(&submission_id) {
                    let _ = entry.sender.send(Ok(admission));
                }
            }
            PendingUserMessageAdmissionState::WaitingForAdmission
            | PendingUserMessageAdmissionState::Settled => {}
        }
    }

    pub(crate) fn complete_task_end(&self, turn_id: &str) -> bool {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let submission_ids = pending
            .iter()
            .filter_map(|(submission_id, entry)| {
                let belongs_to_turn = match &entry.state {
                    PendingUserMessageAdmissionState::WaitingForAdmission => {
                        submission_id == turn_id
                    }
                    PendingUserMessageAdmissionState::Admitted(
                        UserMessageAdmission::Started {
                            turn_id: admission_turn_id,
                        }
                        | UserMessageAdmission::Steered {
                            turn_id: admission_turn_id,
                        },
                    ) => admission_turn_id == turn_id,
                    PendingUserMessageAdmissionState::Settled => false,
                };
                belongs_to_turn.then(|| submission_id.clone())
            })
            .collect::<Vec<_>>();

        let had_pending_admissions = !submission_ids.is_empty();
        for submission_id in submission_ids {
            if let Some(entry) = pending.remove(&submission_id) {
                let _ = entry
                    .sender
                    .send(Err(UserMessageAdmissionError::TaskEndedBeforePersistence));
            }
        }
        had_pending_admissions
    }

    fn remove(&self, submission_id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(submission_id);
    }
}

pub(crate) struct PendingUserMessageAdmissionGuard<'a> {
    admissions: &'a PendingUserMessageAdmissions,
    submission_id: String,
}

impl Drop for PendingUserMessageAdmissionGuard<'_> {
    fn drop(&mut self) {
        self.admissions.remove(&self.submission_id);
    }
}
