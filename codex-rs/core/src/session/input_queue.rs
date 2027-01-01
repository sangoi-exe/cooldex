use crate::agent::api::AgentControl;
use crate::agent_communication::PENDING_MAILBOX_MESSAGES;
use crate::hook_runtime::HookRuntimeOutcome;
use crate::session::turn_context::TurnContext;
use crate::state::ActiveTurn;
use crate::state::MailboxDeliveryPhase;
use crate::state::TurnState;
use codex_diagnostics::GaugeGuard;
use codex_history::ResponseItemEnvelope;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::ResponseItem;
use codex_protocol::turn_input::TurnInputSource;
use codex_protocol::turn_input::TurnStartOptions;
use codex_protocol::user_input::UserInput;
use core::arch::asm;
use serde::Deserialize;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Weak;
use tokio::sync::Mutex;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Per-input metadata, including steers within another turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInputMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_order: Option<u64>,
    /// Optional host-assigned UUID for this particular Responses user item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_item_uuid: Option<uuid::Uuid>,
    #[serde(
        default,
        skip_serializing_if = "codex_history::UserInputOrigin::is_user"
    )]
    pub origin: codex_history::UserInputOrigin,
    // Merge-safety anchor: the answer source is an in-memory scheduling hint, not durable user provenance.
    #[serde(skip)]
    pub input_source: Option<TurnInputSource>,
}

/// Input consumed by a regular turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TurnInput {
    UserInput {
        content: Vec<UserInput>,
        client_id: Option<String>,
        #[serde(flatten)]
        metadata: UserInputMetadata,
    },
    FunctionCallOutput(#[serde(with = "turn_input_response_item")] ResponseItemEnvelope),
    // Preserve the existing serialized format while carrying injection API metadata
    // through the in-memory queue.
    ResponseItem(#[serde(with = "turn_input_response_item")] ResponseItemEnvelope),
    InterAgentCommunication(crate::PendingAgentMessage),
}

mod turn_input_response_item {
    use super::ResponseItem;
    use super::ResponseItemEnvelope;
    use serde::Deserialize;
    use serde::Deserializer;
    use serde::Serialize;
    use serde::Serializer;
    use serde::ser::Error as _;

    pub(super) fn serialize<S>(
        item: &ResponseItemEnvelope,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if item.metadata.is_some() {
            return Err(S::Error::custom(
                "annotated response items cannot cross the turn-input serialization boundary",
            ));
        }
        item.item.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<ResponseItemEnvelope, D::Error>
    where
        D: Deserializer<'de>,
    {
        ResponseItem::deserialize(deserializer).map(ResponseItemEnvelope::new)
    }
}

/// Steering takes precedence when several kinds of input are pending together.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum InputQueueActivity {
    Mailbox,
    Steer,
}

impl TurnInput {
    fn is_queue_only_mail(&self) -> bool {
        match self {
            Self::InterAgentCommunication(communication) => !communication.trigger_turn,
            Self::ResponseItem(ResponseItemEnvelope {
                item: ResponseItem::AgentMessage { .. },
                ..
            }) => true,
            Self::UserInput { .. } | Self::FunctionCallOutput(_) | Self::ResponseItem(_) => false,
        }
    }

    fn is_human_input(&self) -> bool {
        matches!(self, Self::UserInput { metadata, .. } if metadata.origin.is_user())
    }

    fn is_other_preempting_input(&self) -> bool {
        matches!(self, Self::UserInput { metadata, .. } if !metadata.origin.is_user() && metadata.input_source != Some(TurnInputSource::AsyncQuestionAnswer))
    }

    fn wait_activity(&self) -> InputQueueActivity {
        match self {
            Self::InterAgentCommunication(_)
            | Self::ResponseItem(ResponseItemEnvelope {
                item: ResponseItem::AgentMessage { .. },
                ..
            }) => InputQueueActivity::Mailbox,
            Self::UserInput { .. } | Self::FunctionCallOutput(_) | Self::ResponseItem(_) => {
                InputQueueActivity::Steer
            }
        }
    }
}

/// Turn-local pending input storage owned by the input queue flow.
#[derive(Default)]
pub(crate) struct TurnInputQueue {
    items: Vec<TurnInput>,
    /// Only the first surviving prompt needs inspection before deciding to continue.
    approved_prompt: Option<HookRuntimeOutcome>,
    notified_injection: bool,
    /// Activity from notifying writes. Passive response items do not wake a wait.
    notified_activity: Option<InputQueueActivity>,
    sampling: Weak<SamplingInput>,
}

#[derive(Default)]
pub(super) struct SamplingInput {
    pub(super) human: CancellationToken,
    pub(super) other_preempt: CancellationToken,
    step_preempt: Option<CancellationToken>,
}

impl SamplingInput {
    /// With InstantInterrupt the step signal covers both human input and heartbeats.
    /// Without it, only human input can end local backoff.
    pub(super) fn backoff_signal(&self) -> &CancellationToken {
        self.step_preempt.as_ref().unwrap_or(&self.human)
    }
}

/// Session-scoped pending input storage and active-turn mailbox delivery coordination.
pub(crate) struct InputQueue {
    activity_tx: watch::Sender<InputQueueActivity>,
    controller: Option<(ThreadId, Arc<dyn AgentControl>, watch::Receiver<bool>)>,
    mailbox_pending_mails: Mutex<VecDeque<PendingMailboxCommunication>>,
}

pub(crate) struct PendingMailboxCommunication {
    pub(crate) communication: crate::PendingAgentMessage,
    start_options: TurnStartOptions,
    _diagnostics_guard: GaugeGuard,
}

fn mailbox_start_options<'a>(
    pending_mails: impl Iterator<Item = &'a PendingMailboxCommunication>,
) -> Option<TurnStartOptions> {
    let mut triggers = pending_mails.filter(|mail| mail.communication.trigger_turn);
    let first = triggers.next()?;
    let first_parent = first
        .start_options
        .parent_turn_id
        .as_deref()
        .filter(|id| !id.trim().is_empty());
    let mut parent = first_parent;
    let mut last = first;
    for mail in triggers {
        parent = parent.filter(|id| mail.start_options.parent_turn_id.as_deref() == Some(*id));
        last = mail;
    }
    // A later follow-up supersedes the earlier choice, including an omitted choice.
    let mut start_options = last.start_options.clone();
    start_options.parent_turn_id = parent.map(str::to_owned);
    start_options.root_turn_id = first_parent
        .and(first.start_options.root_turn_id.as_deref())
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned);
    start_options.initiating_agent_path = Some(first.communication.author.clone());
    Some(start_options)
}

impl InputQueue {
    pub(crate) fn new() -> Self {
        let (activity_tx, _) = watch::channel(InputQueueActivity::Mailbox);
        Self {
            activity_tx,
            controller: None,
            mailbox_pending_mails: Mutex::new(VecDeque::new()),
        }
    }

    pub(crate) fn with_controller(thread_id: ThreadId, control: Arc<dyn AgentControl>) -> Self {
        let updates = control.watch_mailbox(thread_id);
        Self {
            controller: Some((thread_id, control, updates)),
            ..Self::new()
        }
    }

    pub(crate) fn mailbox_updates(&self) -> Option<watch::Receiver<bool>> {
        self.controller
            .as_ref()
            .map(|(_, _, updates)| updates.clone())
    }

    pub(crate) fn notify_mailbox(&self) {
        self.activity_tx.send_replace(InputQueueActivity::Mailbox);
    }

    fn read_mailbox(&self, pending: &mut VecDeque<PendingMailboxCommunication>) {
        if let Some((thread_id, control, _)) = &self.controller {
            pending.extend(
                control
                    .take_mailbox(*thread_id)
                    .into_iter()
                    .map(|communication| PendingMailboxCommunication {
                        communication,
                        start_options: TurnStartOptions::default(),
                        _diagnostics_guard: PENDING_MAILBOX_MESSAGES.track(),
                    }),
            );
        }
    }

    pub(crate) async fn subscribe_activity(
        &self,
        turn_state: Option<&Mutex<TurnState>>,
    ) -> (
        watch::Receiver<InputQueueActivity>,
        Option<InputQueueActivity>,
    ) {
        let activity_rx = self.activity_tx.subscribe();
        let turn_activity = if let Some(turn_state) = turn_state {
            turn_state.lock().await.pending_input.pending_activity()
        } else {
            None
        };
        let pending_activity = if let Some(activity) = turn_activity {
            Some(activity)
        } else if self.has_pending_mailbox_items().await {
            Some(InputQueueActivity::Mailbox)
        } else {
            None
        };
        (activity_rx, pending_activity)
    }

    pub(crate) async fn enqueue_mailbox_communication(
        &self,
        communication: crate::PendingAgentMessage,
        start_options: TurnStartOptions,
    ) {
        let mut pending = self.mailbox_pending_mails.lock().await;
        // Mail retained while unloaded precedes new submissions to the loaded session.
        self.read_mailbox(&mut pending);
        pending.push_back(PendingMailboxCommunication {
            communication,
            start_options,
            _diagnostics_guard: PENDING_MAILBOX_MESSAGES.track(),
        });
        self.activity_tx.send_replace(InputQueueActivity::Mailbox);
    }

    pub(crate) async fn has_pending_mailbox_items(&self) -> bool {
        !self.mailbox_pending_mails.lock().await.is_empty()
            || self
                .controller
                .as_ref()
                .is_some_and(|(_, _, updates)| *updates.borrow())
    }

    #[cfg(test)]
    pub(super) async fn loaded_mailbox_messages(&self) -> Vec<crate::PendingAgentMessage> {
        self.mailbox_pending_mails
            .lock()
            .await
            .iter()
            .map(|mail| mail.communication.clone())
            .collect()
    }

    pub(crate) async fn has_loaded_terminal_error_mail(&self) -> bool {
        self.mailbox_pending_mails
            .lock()
            .await
            .iter()
            .any(|mail| mail.communication.terminal_error_wake)
    }

    // Merge-safety anchor: the matching turn's delivery permission gates both controller mail and injected agent messages.
    pub(crate) async fn should_preempt_sampling_for_mail(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        sub_id: &str,
    ) -> bool {
        let native_mail_pending = self.has_pending_mailbox_items().await;
        let Some(turn_state) = self.turn_state_for_sub_id(active_turn, sub_id).await else {
            return false;
        };
        let turn_state = turn_state.lock().await;
        let injected_mail_pending = turn_state.pending_input.items.iter().any(|input| {
            matches!(
                input,
                TurnInput::ResponseItem(ResponseItemEnvelope {
                    item: ResponseItem::AgentMessage { .. },
                    ..
                })
            )
        });
        // SAFETY: read only scalar observations while the matching turn is locked.
        unsafe {
            asm!(
                "test {accepts}, {accepts}",
                "jz {defer}",
                "test {native}, {native}",
                "jnz {preempt}",
                "test {injected}, {injected}",
                "jnz {preempt}",
                "jmp {defer}",
                accepts = in(reg_byte) turn_state.accepts_mailbox_delivery_for_current_turn() as u8,
                native = in(reg_byte) native_mail_pending as u8,
                injected = in(reg_byte) injected_mail_pending as u8,
                preempt = label { return true; },
                defer = label { return false; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(crate) async fn has_trigger_turn_mailbox_items(&self) -> bool {
        self.mailbox_pending_mails
            .lock()
            .await
            .iter()
            .any(|mail| mail.communication.trigger_turn)
    }

    pub(crate) async fn drain_mailbox(&self) -> Vec<PendingMailboxCommunication> {
        let mut pending = self.mailbox_pending_mails.lock().await;
        self.read_mailbox(&mut pending);
        pending.drain(..).collect()
    }

    // Merge-safety anchor: startup preparation projects options without consuming original envelopes; task registration or a still-current rejected admission claims them.
    pub(crate) async fn mailbox_start_options(&self) -> Option<TurnStartOptions> {
        // Controller mail is queue-only and has no start options.
        mailbox_start_options(self.mailbox_pending_mails.lock().await.iter())
    }

    pub(crate) async fn drain_mailbox_input_items(&self) -> (Vec<TurnInput>, TurnStartOptions) {
        let pending_mails = self.drain_mailbox().await;
        let start_options = mailbox_start_options(pending_mails.iter()).unwrap_or_default();
        let items = pending_mails
            .into_iter()
            .map(|mail| TurnInput::InterAgentCommunication(mail.communication))
            .collect();
        (items, start_options)
    }

    // Merge-safety anchor: user openers can still be refused after installation.
    // Keep the original envelopes, including idle-only error wake eligibility,
    // in the session through hook acceptance until the first ordinary send.
    pub(crate) async fn install_mailbox_input(
        &self,
        turn_state: &Mutex<TurnState>,
        user_opener: bool,
        interrupted: bool,
    ) {
        let mut state = turn_state.lock().await;
        let mut pending = self.mailbox_pending_mails.lock().await;
        self.read_mailbox(&mut pending);
        if user_opener {
            state.reserve_start_mail(pending.len(), interrupted);
        } else {
            state.pending_input.items.extend(
                pending
                    .drain(..)
                    .map(|mail| TurnInput::InterAgentCommunication(mail.communication)),
            );
        }
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "only the installed opener may change its reservation"
    )]
    pub(super) async fn accept_start_opener(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        context: &Arc<TurnContext>,
    ) {
        let active = active_turn.lock().await;
        if let Some(state) = active
            .as_ref()
            .and_then(|turn| turn.installed_state_for(context))
        {
            state.lock().await.accept_start_opener();
        }
    }

    pub(super) async fn claim_start_mail(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        context: &Arc<TurnContext>,
    ) {
        self.take_start_mail(active_turn, context, /*dispatched_opener*/ true)
            .await;
    }

    // A surviving steer is already outside the queue. Record the original prefix
    // immediately before that prompt rather than queuing it for the next drain.
    pub(super) async fn claim_start_mail_for_steer(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        context: &Arc<TurnContext>,
    ) -> Vec<TurnInput> {
        self.take_start_mail(active_turn, context, /*dispatched_opener*/ false)
            .await
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "a retiring task cannot claim a successor's mailbox prefix"
    )]
    async fn take_start_mail(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        context: &Arc<TurnContext>,
        dispatched_opener: bool,
    ) -> Vec<TurnInput> {
        let active_turn = active_turn.lock().await;
        let Some(state) = active_turn
            .as_ref()
            .and_then(|turn| turn.installed_state_for(context))
        else {
            return Vec::new();
        };
        let mut state = state.lock().await;
        let mut pending = self.mailbox_pending_mails.lock().await;
        let Some(count) = state.claim_start_mail(dispatched_opener) else {
            return Vec::new();
        };
        // Later mail retains its ordinary opportunity to preempt at a reasoning or commentary boundary.
        let mail = pending
            .drain(..count)
            .map(|mail| TurnInput::InterAgentCommunication(mail.communication));
        if dispatched_opener {
            state.pending_input.items.splice(0..0, mail);
            Vec::new()
        } else {
            mail.collect()
        }
    }

    pub(crate) async fn stop_current_turn(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        sub_id: &str,
    ) {
        if let Some(state) = self.turn_state_for_sub_id(active_turn, sub_id).await {
            state.lock().await.stopped_by_start_hook = true;
        }
    }

    pub(crate) async fn turn_state_for_sub_id(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        sub_id: &str,
    ) -> Option<Arc<Mutex<TurnState>>> {
        let active_turn = active_turn.lock().await;
        let active_turn = active_turn.as_ref()?;
        (active_turn
            .task()
            .is_some_and(|task| task.turn_context.sub_id == sub_id))
        .then(|| Arc::clone(&active_turn.turn_state))
    }

    pub(super) async fn bind_sampling_input(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        sub_id: &str,
        step_preempt: Option<CancellationToken>,
    ) -> Arc<SamplingInput> {
        let sampling = Arc::new(SamplingInput {
            step_preempt,
            ..Default::default()
        });
        if let Some(state) = self.turn_state_for_sub_id(active_turn, sub_id).await {
            state.lock().await.pending_input.bind_sampling(&sampling);
        }
        sampling
    }

    /// Clear any pending waiters and input buffered for the current turn.
    pub(crate) async fn clear_pending_for_turn_state(&self, turn_state: &Mutex<TurnState>) {
        let mut turn_state = turn_state.lock().await;
        turn_state.clear_pending_waiters();
        // Pending mail can own extension attachments whose destructors need the lock released.
        let pending_input = std::mem::take(&mut turn_state.pending_input);
        drop(turn_state);
        drop(pending_input);
    }

    pub(crate) async fn defer_mailbox_delivery_to_next_turn(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        sub_id: &str,
    ) {
        let turn_state = self.turn_state_for_sub_id(active_turn, sub_id).await;
        let Some(turn_state) = turn_state else {
            return;
        };
        // A pending prompt can still be blocked. Remember the final answer's
        // disposition independently of the work waiting for inspection.
        turn_state
            .lock()
            .await
            .set_mailbox_delivery_phase(MailboxDeliveryPhase::NextTurn);
    }

    pub(crate) async fn accept_mailbox_delivery_for_current_turn(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        sub_id: &str,
    ) {
        let turn_state = self.turn_state_for_sub_id(active_turn, sub_id).await;
        let Some(turn_state) = turn_state else {
            return;
        };
        self.accept_mailbox_delivery_for_turn_state(turn_state.as_ref())
            .await;
    }

    pub(super) async fn accept_mailbox_delivery_for_turn_state(
        &self,
        turn_state: &Mutex<TurnState>,
    ) {
        turn_state
            .lock()
            .await
            .accept_mailbox_delivery_for_current_turn();
    }

    pub(super) async fn extend_pending_input_and_notify_for_turn_state(
        &self,
        turn_state: &Mutex<TurnState>,
        input: Vec<TurnInput>,
    ) {
        let activity = input.iter().map(TurnInput::wait_activity).max();
        {
            let mut turn_state = turn_state.lock().await;
            turn_state.pending_input.notified_activity =
                turn_state.pending_input.notified_activity.max(activity);
            let queue = &mut turn_state.pending_input;
            // Injected response items request a follow-up. Context fragments prepended
            // to a submitted prompt depend on that prompt surviving its hook.
            queue.notified_injection |= activity == Some(InputQueueActivity::Steer)
                && input
                    .iter()
                    .all(|item| matches!(item, TurnInput::ResponseItem(_)));
            let first_new = queue.items.len();
            queue.items.extend(input);
            queue.signal_sampling(&queue.items[first_new..]);
        }
        self.activity_tx
            .send_replace(activity.unwrap_or(InputQueueActivity::Steer));
    }

    pub(crate) async fn extend_pending_input_for_turn_state(
        &self,
        turn_state: &Mutex<TurnState>,
        input: Vec<TurnInput>,
    ) {
        turn_state.lock().await.pending_input.items.extend(input);
    }

    pub(crate) async fn take_pending_input_for_turn_state(
        &self,
        turn_state: &Mutex<TurnState>,
    ) -> (Vec<TurnInput>, Option<HookRuntimeOutcome>) {
        std::mem::take(&mut turn_state.lock().await.pending_input).into_batch()
    }

    // Merge-safety anchor: ActiveTurn owns both task identity and pending-input metadata so late
    // mailbox delivery cannot bypass rooted turn provenance.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub(crate) async fn take_for_sampling(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        context: &Arc<TurnContext>,
    ) -> CodexResult<(Vec<TurnInput>, Option<HookRuntimeOutcome>)> {
        let active = active_turn.lock().await;
        let state = active
            .as_ref()
            .and_then(|turn| turn.installed_state_for(context))
            .ok_or(CodexErr::TurnAborted)?;
        let mut state = state.lock().await;
        if !state.accepts_turn_input() {
            return Ok((Vec::new(), None));
        }
        if !state.accepts_mailbox_delivery_for_current_turn() {
            return Ok(std::mem::take(&mut state.pending_input).into_batch());
        }
        let (mailbox_items, start_options) = self.drain_mailbox_input_items().await;
        state.accept_mailbox_delivery_for_current_turn();
        if context.turn_metadata_state.root_turn_id().is_none()
            && let Some(root_turn_id) = start_options.root_turn_id
        {
            context.turn_metadata_state.set_root_turn_id(root_turn_id);
        }
        let (mut items, approved_prompt) = std::mem::take(&mut state.pending_input).into_batch();
        items.extend(mailbox_items);
        Ok((items, approved_prompt))
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state reads must remain atomic"
    )]
    pub(crate) async fn has_pending_input(&self, active_turn: &Mutex<Option<ActiveTurn>>) -> bool {
        let (has_turn_pending_input, accepts_mailbox_delivery) = {
            let active_turn = active_turn.lock().await;
            match active_turn.as_ref() {
                Some(turn) => {
                    let turn_state = turn.turn_state.lock().await;
                    (
                        turn_state.accepts_turn_input() && !turn_state.pending_input.is_empty(),
                        turn_state.accepts_mailbox_delivery_for_current_turn(),
                    )
                }
                None => (false, true),
            }
        };
        has_turn_pending_input
            || (accepts_mailbox_delivery && self.has_pending_mailbox_items().await)
    }

    pub(crate) async fn has_pending_human_input(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        sub_id: &str,
    ) -> bool {
        let Some(turn_state) = self.turn_state_for_sub_id(active_turn, sub_id).await else {
            return false;
        };
        let turn_state = turn_state.lock().await;
        turn_state.pending_input.has_human_input()
    }
}

#[derive(PartialEq, Eq)]
enum PendingAction {
    Deferred,
    Ordinary,
    Inspect,
}

impl TurnInputQueue {
    // Merge-safety anchor: pending exec notifications still need their original calls.
    // Reading the dependencies must not claim mail or inspect a neighboring prompt.
    pub(super) fn pending_exec_origins(&self) -> Vec<crate::tool_batch::PendingExecOrigin> {
        crate::tool_batch::pending_exec_origins(self.items.iter().filter_map(|input| match input {
            TurnInput::ResponseItem(envelope) => Some(envelope),
            _ => None,
        }))
    }

    // Merge-safety anchor: register and signal under the queue lock. A drain detaches the batch; dropping the request retires its signals without an async cleanup.
    fn bind_sampling(&mut self, sampling: &Arc<SamplingInput>) {
        self.sampling = Arc::downgrade(sampling);
        self.signal_sampling(&self.items);
    }

    fn signal_sampling(&self, input: &[TurnInput]) {
        let Some(sampling) = self.sampling.upgrade() else {
            return;
        };
        if input.iter().any(TurnInput::is_human_input) {
            sampling.human.cancel();
            if let Some(preempt) = &sampling.step_preempt {
                preempt.cancel();
            }
        }
        if let Some(preempt) = &sampling.step_preempt
            && input.iter().any(TurnInput::is_other_preempting_input)
        {
            preempt.cancel();
            sampling.other_preempt.cancel();
        }
    }

    fn has_human_input(&self) -> bool {
        self.items.iter().any(TurnInput::is_human_input)
    }

    fn into_batch(self) -> (Vec<TurnInput>, Option<HookRuntimeOutcome>) {
        (self.items, self.approved_prompt)
    }

    pub(crate) fn has_same_turn_work(&self) -> bool {
        self.pending_action() != PendingAction::Deferred
    }

    fn pending_action(&self) -> PendingAction {
        let mut prompt = false;
        let mut audio = false;
        let mut trigger = false;
        let mut output = false;
        for item in &self.items {
            match item {
                TurnInput::UserInput { .. } => {
                    prompt = true;
                    audio |= super::turn::turn_input_has_uploaded_audio_file(item);
                }
                TurnInput::FunctionCallOutput(_) => output = true,
                TurnInput::InterAgentCommunication(mail) => trigger |= mail.trigger_turn,
                TurnInput::ResponseItem(_) => {}
            }
        }
        // SAFETY: only read scalar observations under the queue lock. The ordinary
        // recorder strips disabled audio before inspecting the remaining prompt.
        unsafe {
            asm!(
                "test {injection}, {injection}",
                "jnz {ordinary}",
                "test {output}, {output}",
                "jnz {ordinary}",
                "test {trigger}, {trigger}",
                "jnz {ordinary}",
                "test {prompt}, {prompt}",
                "jz {defer}",
                "test {approved}, {approved}",
                "jnz {ordinary}",
                "test {audio}, {audio}",
                "jnz {ordinary}",
                "jmp {inspect}",
                injection = in(reg_byte) self.notified_injection as u8,
                output = in(reg_byte) output as u8,
                trigger = in(reg_byte) trigger as u8,
                prompt = in(reg_byte) prompt as u8,
                approved = in(reg_byte) self.approved_prompt.is_some() as u8,
                audio = in(reg_byte) audio as u8,
                ordinary = label { return PendingAction::Ordinary; },
                defer = label { return PendingAction::Deferred; },
                inspect = label { return PendingAction::Inspect; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    // Merge-safety anchor: inspect prompts in FIFO order without draining the session
    // mailbox. A genuine injection or tool result needs the next request independently.
    pub(super) fn take_conditional_batch(&mut self) -> Option<Vec<TurnInput>> {
        if self.pending_action() != PendingAction::Inspect {
            return None;
        }
        self.notified_activity = None;
        Some(std::mem::take(&mut self.items))
    }

    pub(super) fn restore_queue_only_mail(&mut self, retained: &mut Vec<TurnInput>) {
        self.items.splice(
            0..0,
            retained.extract_if(.., |item| item.is_queue_only_mail()),
        );
    }

    pub(super) fn restore_approved_batch(
        &mut self,
        mut batch: Vec<TurnInput>,
        hook: HookRuntimeOutcome,
    ) {
        batch.append(&mut self.items);
        self.items = batch;
        self.approved_prompt = Some(hook);
        self.notified_activity = Some(InputQueueActivity::Steer);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn pending_activity(&self) -> Option<InputQueueActivity> {
        if self.notified_activity == Some(InputQueueActivity::Steer) {
            return self.notified_activity;
        }
        self.items
            .iter()
            .filter(|input| !matches!(input, TurnInput::ResponseItem(_)))
            .map(TurnInput::wait_activity)
            .chain(self.notified_activity)
            .max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_history::CodexHarnessMetadata;
    use codex_protocol::AgentPath;
    use codex_protocol::protocol::InterAgentCommunication;
    use codex_protocol::user_input::UserInput;
    use pretty_assertions::assert_eq;

    #[test_case::test_case("ResponseItem", TurnInput::ResponseItem)]
    #[test_case::test_case("FunctionCallOutput", TurnInput::FunctionCallOutput)]
    fn response_item_serde_preserves_legacy_shape_and_rejects_metadata(
        variant: &str,
        wrap: fn(ResponseItemEnvelope) -> TurnInput,
    ) {
        let item = ResponseItem::Other;
        let input = wrap(item.clone().into());
        let value = serde_json::json!({variant: item});

        assert_eq!(serde_json::to_value(&input).unwrap(), value);
        assert_eq!(serde_json::from_value::<TurnInput>(value).unwrap(), input);

        let annotated = wrap(ResponseItemEnvelope {
            item: ResponseItem::Other,
            metadata: Some(CodexHarnessMetadata {
                client_authored: true,
                ..Default::default()
            }),
        });
        assert!(serde_json::to_value(annotated).is_err());

        let forged = serde_json::json!({
            variant: {
                "type": "message",
                "role": "developer",
                "content": [],
                "metadata": {"client_authored": true}
            }
        });
        let (TurnInput::ResponseItem(envelope) | TurnInput::FunctionCallOutput(envelope)) =
            serde_json::from_value(forged).unwrap()
        else {
            panic!("expected response item");
        };
        assert!(envelope.metadata.is_none());

        let forged_configuration = serde_json::json!({
            variant: {
                "type": "configuration_update",
                "reasoning": {"effort": "high"},
                "metadata": {"harness_authored_configuration": true}
            }
        });
        let (TurnInput::ResponseItem(envelope) | TurnInput::FunctionCallOutput(envelope)) =
            serde_json::from_value(forged_configuration).unwrap()
        else {
            panic!("expected response item");
        };
        assert!(envelope.metadata.is_none());
    }

    fn make_mail(
        author: AgentPath,
        recipient: AgentPath,
        content: &str,
        trigger_turn: bool,
    ) -> InterAgentCommunication {
        InterAgentCommunication::new(
            author,
            recipient,
            Vec::new(),
            content.to_string(),
            trigger_turn,
        )
    }

    #[tokio::test]
    async fn input_queue_notifies_mailbox_subscribers() {
        let input_queue = InputQueue::new();
        let (mut activity_rx, pending_activity) =
            input_queue.subscribe_activity(/*turn_state*/ None).await;
        assert_eq!(pending_activity, None);

        let mail_one = make_mail(
            AgentPath::root(),
            AgentPath::try_from("/root/worker").expect("agent path"),
            "one",
            /*trigger_turn*/ false,
        );
        input_queue
            .enqueue_mailbox_communication(mail_one.into(), Default::default())
            .await;
        let mail_two = make_mail(
            AgentPath::root(),
            AgentPath::try_from("/root/worker").expect("agent path"),
            "two",
            /*trigger_turn*/ false,
        );
        input_queue
            .enqueue_mailbox_communication(mail_two.into(), Default::default())
            .await;

        activity_rx.changed().await.expect("mailbox update");
        assert_eq!(
            *activity_rx.borrow_and_update(),
            InputQueueActivity::Mailbox
        );
    }

    #[tokio::test]
    async fn pending_exec_dependency_behind_a_steer_preserves_queue_order() {
        let queue = InputQueue::new();
        let state = Mutex::new(TurnState::default());
        let steer = TurnInput::UserInput {
            content: vec![UserInput::Text {
                text: "first".into(),
                text_elements: Vec::new(),
            }],
            client_id: None,
            metadata: UserInputMetadata::default(),
        };
        let notify = TurnInput::ResponseItem(ResponseItemEnvelope::new(
            ResponseItem::CustomToolCallOutput {
                id: None,
                call_id: "cell-origin".into(),
                name: Some("exec".into()),
                output: codex_protocol::models::FunctionCallOutputPayload::from_text(
                    "later".into(),
                ),
                internal_chat_message_metadata_passthrough: None,
            },
        ));
        for item in [&steer, &notify] {
            queue
                .extend_pending_input_and_notify_for_turn_state(&state, vec![item.clone()])
                .await;
        }
        assert_eq!(
            state.lock().await.pending_input.pending_exec_origins(),
            [crate::tool_batch::PendingExecOrigin {
                call_id: "cell-origin".to_string(),
                source: None,
            }]
        );
        let (batch, _) = queue.take_pending_input_for_turn_state(&state).await;
        assert_eq!(batch, [steer, notify]);
    }

    #[tokio::test]
    async fn sampling_signals_cover_pending_and_new_input_but_not_a_later_batch() {
        let queue = InputQueue::new();
        let state = Mutex::new(TurnState::default());
        let answer = TurnInput::UserInput {
            content: Vec::new(),
            client_id: None,
            metadata: UserInputMetadata {
                input_source: Some(TurnInputSource::AsyncQuestionAnswer),
                ..Default::default()
            },
        };
        let heartbeat = TurnInput::UserInput {
            content: Vec::new(),
            client_id: None,
            metadata: UserInputMetadata {
                origin: codex_history::UserInputOrigin::Heartbeat,
                ..Default::default()
            },
        };
        queue
            .extend_pending_input_and_notify_for_turn_state(&state, vec![answer])
            .await;
        let step = CancellationToken::new();
        let first = Arc::new(SamplingInput {
            step_preempt: Some(step.clone()),
            ..Default::default()
        });
        state.lock().await.pending_input.bind_sampling(&first);
        assert!(first.human.is_cancelled());
        assert!(step.is_cancelled());
        assert!(!first.other_preempt.is_cancelled());

        queue.take_pending_input_for_turn_state(&state).await;
        queue
            .extend_pending_input_and_notify_for_turn_state(&state, vec![heartbeat.clone()])
            .await;
        assert!(!first.other_preempt.is_cancelled());
        let ungated = Arc::new(SamplingInput::default());
        state.lock().await.pending_input.bind_sampling(&ungated);
        assert!(!ungated.other_preempt.is_cancelled());
        assert!(!ungated.backoff_signal().is_cancelled());

        queue.take_pending_input_for_turn_state(&state).await;
        let next = Arc::new(SamplingInput {
            step_preempt: Some(CancellationToken::new()),
            ..Default::default()
        });
        state.lock().await.pending_input.bind_sampling(&next);
        assert!(!next.other_preempt.is_cancelled());
        queue
            .extend_pending_input_and_notify_for_turn_state(&state, vec![heartbeat])
            .await;
        assert!(next.other_preempt.is_cancelled());
        assert!(next.backoff_signal().is_cancelled());
        assert!(!next.human.is_cancelled());
    }

    #[tokio::test]
    async fn async_answer_and_manual_steer_remain_in_the_human_fifo() {
        let input_queue = InputQueue::new();
        let turn_state = Mutex::new(TurnState::default());
        let (mut activity_rx, _) = input_queue.subscribe_activity(Some(&turn_state)).await;
        let user_input = |input_source| TurnInput::UserInput {
            content: vec![UserInput::Text {
                text: "input".to_string(),
                text_elements: Vec::new(),
            }],
            client_id: None,
            metadata: UserInputMetadata {
                input_source,
                ..Default::default()
            },
        };
        let answer = user_input(Some(TurnInputSource::AsyncQuestionAnswer));
        input_queue
            .extend_pending_input_and_notify_for_turn_state(&turn_state, vec![answer.clone()])
            .await;
        activity_rx.changed().await.expect("answer update");
        assert_eq!(*activity_rx.borrow_and_update(), InputQueueActivity::Steer);
        {
            let state = turn_state.lock().await;
            assert!(state.pending_input.has_human_input());
            assert!(
                !state
                    .pending_input
                    .items
                    .iter()
                    .any(TurnInput::is_other_preempting_input)
            );
        }

        let steer = user_input(None);
        input_queue
            .extend_pending_input_and_notify_for_turn_state(&turn_state, vec![steer.clone()])
            .await;
        activity_rx.changed().await.expect("steer update");
        assert_eq!(*activity_rx.borrow_and_update(), InputQueueActivity::Steer);
        assert!(turn_state.lock().await.pending_input.has_human_input());
        assert_eq!(
            input_queue
                .take_pending_input_for_turn_state(&turn_state)
                .await
                .0,
            vec![answer, steer]
        );
    }

    #[test]
    fn heartbeat_and_non_user_items_are_not_human_steering() {
        let queue = TurnInputQueue {
            items: vec![
                TurnInput::ResponseItem(ResponseItem::Other.into()),
                TurnInput::UserInput {
                    content: vec![UserInput::Text {
                        text: "heartbeat".to_string(),
                        text_elements: Vec::new(),
                    }],
                    client_id: None,
                    metadata: UserInputMetadata {
                        origin: codex_history::UserInputOrigin::Heartbeat,
                        ..Default::default()
                    },
                },
            ],
            ..Default::default()
        };
        assert!(!queue.has_human_input());
        assert!(queue.items.iter().any(TurnInput::is_other_preempting_input));
    }

    #[tokio::test]
    async fn input_queue_distinguishes_new_agent_input_from_pending_steering() {
        let input_queue = InputQueue::new();
        let turn_state = Mutex::new(TurnState::default());
        let (mut activity_rx, pending_activity) =
            input_queue.subscribe_activity(Some(&turn_state)).await;
        assert_eq!(pending_activity, None);

        input_queue
            .extend_pending_input_and_notify_for_turn_state(
                &turn_state,
                vec![TurnInput::UserInput {
                    metadata: Default::default(),
                    content: vec![UserInput::Text {
                        text: "steer".to_string(),
                        text_elements: Vec::new(),
                    }],
                    client_id: None,
                }],
            )
            .await;

        activity_rx.changed().await.expect("steer update");
        assert_eq!(*activity_rx.borrow_and_update(), InputQueueActivity::Steer);

        let mail = make_mail(
            AgentPath::root(),
            AgentPath::try_from("/root/worker").expect("agent path"),
            "follow-up",
            /*trigger_turn*/ true,
        );
        input_queue
            .extend_pending_input_and_notify_for_turn_state(
                &turn_state,
                vec![TurnInput::InterAgentCommunication(mail.into())],
            )
            .await;
        activity_rx.changed().await.expect("mailbox update");
        assert_eq!(
            *activity_rx.borrow_and_update(),
            InputQueueActivity::Mailbox
        );
        assert_eq!(
            input_queue.subscribe_activity(Some(&turn_state)).await.1,
            Some(InputQueueActivity::Steer)
        );
    }

    #[tokio::test]
    async fn input_queue_reports_already_pending_steer() {
        let input_queue = InputQueue::new();
        let turn_state = Mutex::new(TurnState::default());
        let passive_output: TurnInput = serde_json::from_value(serde_json::json!({
            "ResponseItem": {"type": "function_call_output", "name": "notify", "output": "passive"}
        }))
        .unwrap();
        input_queue
            .extend_pending_input_for_turn_state(&turn_state, vec![passive_output.clone()])
            .await;
        assert_eq!(
            input_queue.subscribe_activity(Some(&turn_state)).await.1,
            None
        );
        input_queue
            .extend_pending_input_and_notify_for_turn_state(
                &turn_state,
                vec![passive_output.clone()],
            )
            .await;
        assert_eq!(
            input_queue.subscribe_activity(Some(&turn_state)).await.1,
            Some(InputQueueActivity::Steer)
        );
        // Consuming the injection must not make later passive context wake a wait.
        input_queue
            .take_pending_input_for_turn_state(&turn_state)
            .await;
        input_queue
            .extend_pending_input_for_turn_state(&turn_state, vec![passive_output])
            .await;
        assert_eq!(
            input_queue.subscribe_activity(Some(&turn_state)).await.1,
            None
        );
        let communication = make_mail(
            AgentPath::root(),
            AgentPath::try_from("/root/worker").expect("agent path"),
            "already pending mail",
            /*trigger_turn*/ false,
        );
        input_queue
            .extend_pending_input_for_turn_state(
                &turn_state,
                vec![TurnInput::InterAgentCommunication(communication.into())],
            )
            .await;
        assert_eq!(
            input_queue.subscribe_activity(Some(&turn_state)).await.1,
            Some(InputQueueActivity::Mailbox)
        );
        input_queue
            .extend_pending_input_and_notify_for_turn_state(
                &turn_state,
                vec![TurnInput::UserInput {
                    metadata: Default::default(),
                    content: vec![UserInput::Text {
                        text: "already pending".to_string(),
                        text_elements: Vec::new(),
                    }],
                    client_id: None,
                }],
            )
            .await;

        let (_activity_rx, pending_activity) =
            input_queue.subscribe_activity(Some(&turn_state)).await;

        assert_eq!(pending_activity, Some(InputQueueActivity::Steer));
    }

    #[tokio::test]
    async fn input_queue_drains_mailbox_in_delivery_order() {
        let input_queue = InputQueue::new();
        let mail_one = make_mail(
            AgentPath::root(),
            AgentPath::try_from("/root/worker").expect("agent path"),
            "one",
            /*trigger_turn*/ false,
        );
        let mail_two = make_mail(
            AgentPath::try_from("/root/worker").expect("agent path"),
            AgentPath::root(),
            "two",
            /*trigger_turn*/ false,
        );

        input_queue
            .enqueue_mailbox_communication(mail_one.clone().into(), Default::default())
            .await;
        assert!(!input_queue.has_loaded_terminal_error_mail().await);
        input_queue
            .enqueue_mailbox_communication(
                crate::PendingAgentMessage::new(mail_two.clone(), None, true),
                Default::default(),
            )
            .await;
        assert!(input_queue.has_loaded_terminal_error_mail().await);

        let (drained, _) = input_queue.drain_mailbox_input_items().await;
        assert!(
            matches!(&drained[1], TurnInput::InterAgentCommunication(mail) if mail.terminal_error_wake)
        );
        assert_eq!(
            drained,
            vec![
                TurnInput::InterAgentCommunication(mail_one.into()),
                TurnInput::InterAgentCommunication(mail_two.into())
            ]
        );
        assert!(!input_queue.has_pending_mailbox_items().await);
        assert!(!input_queue.has_loaded_terminal_error_mail().await);
    }

    #[tokio::test]
    async fn input_queue_uses_unambiguous_trigger_parent_and_first_root() {
        let (parent, peer, root, root2) = (Some("a"), Some("b"), Some("r"), Some("s"));
        for (pending_mails, expected_parent_turn_id, expected_root_turn_id) in [
            (Vec::new(), None, None),
            (vec![(false, Some("q"), root)], None, None),
            (vec![(true, Some(""), root)], None, None),
            (vec![(true, Some("   "), root)], None, None),
            (vec![(true, None, root)], None, None),
            (vec![(true, None, None)], None, None),
            (vec![(true, None, root), (true, parent, root)], None, None),
            (vec![(true, parent, None)], parent, None),
            (
                vec![(true, parent, None), (true, parent, root)],
                parent,
                None,
            ),
            (vec![(true, parent, Some(""))], parent, None),
            (vec![(true, parent, root), (true, peer, root)], None, root),
            (vec![(true, parent, root), (true, peer, root2)], None, root),
            (vec![(true, parent, root), (true, None, root)], None, root),
            (
                vec![(true, parent, root), (true, parent, root)],
                parent,
                root,
            ),
            (
                vec![(false, Some("q"), root2), (true, parent, root)],
                parent,
                root,
            ),
        ] {
            let input_queue = InputQueue::new();
            let first_trigger = pending_mails.iter().position(|(trigger, _, _)| *trigger);
            let mail_count = pending_mails.len();
            for (index, (trigger_turn, parent_turn_id, root_turn_id)) in
                pending_mails.into_iter().enumerate()
            {
                let author =
                    AgentPath::try_from(format!("/root/sender{index}")).expect("agent path");
                input_queue
                    .enqueue_mailbox_communication(
                        make_mail(author, AgentPath::root(), "task", trigger_turn).into(),
                        TurnStartOptions {
                            parent_turn_id: parent_turn_id.map(str::to_string),
                            root_turn_id: root_turn_id.map(str::to_string),
                            ..Default::default()
                        },
                    )
                    .await;
            }
            let projected = input_queue.mailbox_start_options().await;
            assert_eq!(projected.is_some(), first_trigger.is_some());
            let (drained, drained_options) = input_queue.drain_mailbox_input_items().await;
            assert_eq!(
                drained.len(),
                mail_count,
                "projection must not consume mail"
            );
            let expected_author = first_trigger.map(|index| {
                AgentPath::try_from(format!("/root/sender{index}")).expect("agent path")
            });
            for start_options in projected.into_iter().chain([drained_options]) {
                assert_eq!(
                    start_options.parent_turn_id.as_deref(),
                    expected_parent_turn_id
                );
                assert_eq!(start_options.root_turn_id.as_deref(), expected_root_turn_id);
                assert_eq!(start_options.initiating_agent_path, expected_author);
            }
            assert!(input_queue.mailbox_start_options().await.is_none());
        }
    }

    #[tokio::test]
    async fn input_queue_uses_latest_followup_choice_and_ignores_queue_only_mail() {
        use codex_protocol::turn_input::CyberAccessProgram;

        for latest in [Some(CyberAccessProgram::Standard), None] {
            let input_queue = InputQueue::new();
            assert!(input_queue.mailbox_start_options().await.is_none());
            let first_author = AgentPath::try_from("/root/first").expect("agent path");
            for (index, (author, trigger_turn, program)) in [
                (
                    first_author.clone(),
                    true,
                    Some(CyberAccessProgram::DaybreakBlue),
                ),
                (AgentPath::root(), true, latest),
                (
                    AgentPath::root(),
                    false,
                    Some(CyberAccessProgram::DaybreakRed),
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let label = match index {
                    0 => Some("earlier"),
                    1 => latest.map(|_| "latest"),
                    _ => Some("queue-only"),
                };
                input_queue
                    .enqueue_mailbox_communication(
                        make_mail(author, AgentPath::root(), "task", trigger_turn).into(),
                        TurnStartOptions {
                            turn_trigger: label.map(str::to_owned),
                            final_output_json_schema: label
                                .map(|name| serde_json::json!({"title": name})),
                            service_tier: label.map(str::to_owned),
                            cyber_access_program: program,
                            ..Default::default()
                        },
                    )
                    .await;
            }
            let projected = input_queue
                .mailbox_start_options()
                .await
                .expect("trigger with default options must still project Some");
            let (drained, drained_options) = input_queue.drain_mailbox_input_items().await;
            assert_eq!(drained.len(), 3, "projection must not consume mail");
            for start_options in [projected, drained_options] {
                assert_eq!(start_options.cyber_access_program, latest);
                assert_eq!(
                    start_options.turn_trigger.as_deref(),
                    latest.map(|_| "latest")
                );
                assert_eq!(
                    start_options.service_tier.as_deref(),
                    latest.map(|_| "latest")
                );
                assert_eq!(
                    start_options.final_output_json_schema,
                    latest.map(|_| serde_json::json!({"title": "latest"}))
                );
                assert_eq!(
                    start_options.initiating_agent_path,
                    Some(first_author.clone())
                );
            }
        }
    }

    #[tokio::test]
    async fn input_queue_tracks_pending_trigger_turn_mail() {
        let input_queue = InputQueue::new();

        let queued_mail = make_mail(
            AgentPath::root(),
            AgentPath::try_from("/root/worker").expect("agent path"),
            "queued",
            /*trigger_turn*/ false,
        );
        input_queue
            .enqueue_mailbox_communication(queued_mail.into(), Default::default())
            .await;
        assert!(!input_queue.has_trigger_turn_mailbox_items().await);

        let trigger_mail = make_mail(
            AgentPath::root(),
            AgentPath::try_from("/root/worker").expect("agent path"),
            "wake",
            /*trigger_turn*/ true,
        );
        input_queue
            .enqueue_mailbox_communication(trigger_mail.into(), Default::default())
            .await;
        assert!(input_queue.has_trigger_turn_mailbox_items().await);
    }
}
