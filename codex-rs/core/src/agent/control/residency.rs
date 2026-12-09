//! Accounts for resident MAv2 children and unloads exact idle runtimes while preserving their state.

use super::LocalAgentControl;
use super::LocalAgentRuntime;
use super::runtime::AgentTreeMembership;
use crate::agent::AgentStatus;
use crate::agent::registry::EvictedEnvironments;
use crate::codex_thread::CodexThread;
use crate::config::Config;
use crate::thread_manager::ThreadManagerState;
use crate::thread_manager::remove_registered_thread;
use codex_protocol::ThreadId;
use codex_protocol::error::AgentErrorContext;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrKind;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use tracing::warn;

/// The result of trying to unload one exact MAv2 child runtime.
#[derive(Debug, PartialEq, Eq)]
pub enum ThreadEvictionOutcome {
    /// Work or another teardown owns the runtime; retry later.
    Busy,
    /// This operation stopped and removed the runtime.
    Evicted,
    /// The runtime was removed or replaced; leave its replacement alone.
    NotCurrent,
}

impl ThreadManagerState {
    pub(crate) async fn try_evict_v2_thread(
        self: &Arc<Self>,
        thread: Arc<CodexThread>,
        membership: &AgentTreeMembership,
    ) -> CodexResult<ThreadEvictionOutcome> {
        let Ok(residency_guard) = Arc::clone(&thread.residency_gate).try_write_owned() else {
            return Ok(ThreadEvictionOutcome::Busy);
        };
        let thread_id = thread.session.thread_id;
        if !self
            .get_thread(thread_id)
            .await
            .is_ok_and(|registered| Arc::ptr_eq(&registered, &thread))
        {
            return Ok(ThreadEvictionOutcome::NotCurrent);
        }
        if thread
            .session
            .services
            .local_agent_runtime
            .residency
            .has_pending(thread_id)
        {
            return Ok(ThreadEvictionOutcome::Busy);
        }
        if !is_resident_candidate(&thread) || !is_unloadable(&thread).await {
            return Ok(ThreadEvictionOutcome::Busy);
        }
        let manager = Arc::clone(self);
        let teardown = membership
            .clone()
            .into_teardown_guard("resident_eviction", Some(thread_id));
        // Once shutdown is submitted, cancellation cannot release delivery or capacity early.
        tokio::spawn(async move {
            let _residency_guard = residency_guard;
            thread.ensure_rollout_materialized().await;
            if let Err(err) = thread.shutdown_and_wait().await {
                teardown.record_shutdown_failure("stop_resident", CodexErrKind::from(&err).into());
                teardown.complete();
                return Err(err);
            }
            // Dispatch has stopped and the residency guard excludes senders. A tree
            // shutdown deliberately discards its mailbox instead of retaining it.
            let mail = thread
                .session
                .input_queue
                .drain_mailbox()
                .await
                .into_iter()
                .map(|mail| mail.communication)
                .collect();
            let runtime = &thread.session.services.local_agent_runtime;
            let _ = runtime.mailboxes.enqueue(thread_id, /*id*/ None, mail);
            // Reuse the same effective configuration snapshot as a fork. This includes live
            // permissions and network restrictions that a profile name cannot reconstruct.
            let (config, ..) = thread.session.fork_config().await;
            // Preserve configured bindings across eviction without retaining turn-only attachments.
            // Raw bindings keep the original pending owner configuration alive.
            let environments = EvictedEnvironments {
                config: Arc::new(config),
                selections: thread.environment_selections().await,
                bindings: thread
                    .session
                    .services
                    .turn_environments
                    .configured_snapshot_now(),
            };
            let mut threads = manager.threads.write().await;
            if threads
                .get(&thread_id)
                .is_some_and(|registered| !Arc::ptr_eq(registered, &thread))
            {
                teardown.complete();
                return Ok(ThreadEvictionOutcome::NotCurrent);
            }
            runtime
                .registry
                .save_evicted_environments(thread_id, environments);
            let removed = remove_registered_thread(&mut threads, &thread_id).is_some();
            if !removed {
                runtime.residency.remove(thread_id);
            }
            teardown.complete();
            Ok(if removed {
                ThreadEvictionOutcome::Evicted
            } else {
                ThreadEvictionOutcome::NotCurrent
            })
        })
        .await?
    }
}

#[derive(Default)]
pub(super) struct V2Residency {
    state: Mutex<V2ResidencyState>,
}

#[derive(Default)]
struct V2ResidencyState {
    residents: VecDeque<ThreadId>,
    // Each reservation owns an entry, even when several refer to the same thread.
    pending: Vec<Option<ThreadId>>,
}

impl V2ResidencyState {
    // Merge-safety anchor: resident pins and duplicate known reservations share one slot, while anonymous reservations and claim lifetimes stay distinct.
    fn occupied_slots(&self) -> usize {
        let mut known = self.residents.iter().copied().collect::<HashSet<_>>();
        known.extend(self.pending.iter().flatten().copied());
        known
            .len()
            .saturating_add(self.pending.iter().filter(|id| id.is_none()).count())
    }

    fn contains(&self, thread_id: ThreadId) -> bool {
        self.residents.contains(&thread_id) || self.pending.contains(&Some(thread_id))
    }

    fn remove_pending(&mut self, thread_id: Option<ThreadId>) {
        let index = self
            .pending
            .iter()
            .position(|pending| *pending == thread_id)
            .expect("active residency reservation must have an entry");
        self.pending.swap_remove(index);
    }
}

pub(in crate::agent) struct V2ResidencySlot {
    residency: Arc<V2Residency>,
    thread_id: Option<ThreadId>,
    active: bool,
}

impl V2ResidencySlot {
    pub(super) fn bind(&mut self, thread_id: ThreadId) {
        assert!(self.thread_id.is_none(), "residency slot is already bound");
        let mut state = self.residency.state();
        let pending = state
            .pending
            .iter_mut()
            .find(|pending| pending.is_none())
            .expect("active anonymous residency reservation must have an entry");
        *pending = Some(thread_id);
        self.thread_id = Some(thread_id);
    }

    pub(super) fn commit(mut self) {
        let thread_id = self.thread_id.expect("residency slot must be bound");
        let mut state = self.residency.state();
        state.remove_pending(Some(thread_id));
        touch_resident(&mut state.residents, thread_id);
        self.active = false;
    }

    pub(super) fn into_lease(self) -> V2ResidencyLease {
        V2ResidencyLease(Arc::new(self))
    }
}

// Merge-safety anchor: startup and provisional cleanup share one bound claim without creating another capacity record.
/// Multiple cleanup owners retain one pending reservation, not separate slots.
#[derive(Clone)]
pub(crate) struct V2ResidencyLease(Arc<V2ResidencySlot>);

impl V2ResidencyLease {
    pub(super) fn commit(self) {
        Arc::try_unwrap(self.0)
            .unwrap_or_else(|_| panic!("startup residency lease must be released before commit"))
            .commit();
    }
}

impl Drop for V2ResidencySlot {
    fn drop(&mut self) {
        if self.active {
            self.residency.state().remove_pending(self.thread_id);
        }
    }
}

impl LocalAgentControl {
    pub(super) async fn reserve_v2_residency_slot(
        &self,
        state: &Arc<ThreadManagerState>,
        config: &Config,
        membership: &AgentTreeMembership,
        thread_id: Option<ThreadId>,
    ) -> CodexResult<V2ResidencySlot> {
        let capacity = config
            .effective_agent_max_threads(MultiAgentVersion::V2)
            .unwrap_or(usize::MAX);
        Arc::clone(&self.runtime.residency)
            .reserve_slot(state, capacity, membership, thread_id)
            .await
    }
}

impl LocalAgentRuntime {
    pub(crate) fn forget_v2_residency(&self, thread_id: ThreadId) {
        self.residency.remove(thread_id);
    }

    /// Pins and touches the registered runtime without waiting for unrelated eviction.
    pub(crate) async fn pin_v2_residency(
        &self,
        thread: &CodexThread,
    ) -> CodexResult<Option<tokio::sync::OwnedRwLockReadGuard<()>>> {
        if !is_resident_candidate(thread) {
            return Ok(None);
        }
        let guard = Arc::clone(&thread.residency_gate).read_owned().await;
        let thread_id = thread.session.thread_id;
        let manager = self.upgrade()?;
        let threads = manager.threads.read().await;
        if !threads
            .get(&thread_id)
            .is_some_and(|registered| std::ptr::eq(thread, registered.as_ref()))
        {
            return Err(CodexErr::ThreadNotFound(thread_id));
        }
        self.residency.touch(thread_id);
        Ok(Some(guard))
    }
}

impl V2Residency {
    fn state(&self) -> MutexGuard<'_, V2ResidencyState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn reserve_slot(
        self: Arc<Self>,
        manager: &Arc<ThreadManagerState>,
        capacity: usize,
        membership: &AgentTreeMembership,
        thread_id: Option<ThreadId>,
    ) -> CodexResult<V2ResidencySlot> {
        loop {
            if let Some(slot) = self.try_reserve_pending_slot(capacity, thread_id) {
                return Ok(slot);
            }
            if !self
                .try_unload_one_resident(manager, membership, thread_id)
                .await
            {
                return Err(CodexErr::new(CodexErrorDetails::AgentLimitReached {
                    max_threads: capacity,
                })
                .with_agent_context(AgentErrorContext::ResidencyCapacity));
            }
        }
    }

    fn try_reserve_pending_slot(
        self: &Arc<Self>,
        capacity: usize,
        thread_id: Option<ThreadId>,
    ) -> Option<V2ResidencySlot> {
        let mut state = self.state();
        if !thread_id.is_some_and(|id| state.contains(id)) && state.occupied_slots() >= capacity {
            return None;
        }
        state.pending.push(thread_id);
        Some(V2ResidencySlot {
            residency: Arc::clone(self),
            thread_id,
            active: true,
        })
    }

    async fn try_unload_one_resident(
        self: &Arc<Self>,
        manager: &Arc<ThreadManagerState>,
        membership: &AgentTreeMembership,
        protected_thread_id: Option<ThreadId>,
    ) -> bool {
        // Keep shutting-down workers counted until removal. Each runtime's write guard
        // excludes delivery and competing evictions without blocking unrelated workers.
        let candidates = {
            let state = self.state();
            state
                .residents
                .iter()
                .copied()
                .filter(|id| !state.pending.contains(&Some(*id)))
                .collect::<Vec<_>>()
        };
        for candidate_thread_id in candidates {
            if Some(candidate_thread_id) == protected_thread_id {
                continue;
            }
            let candidate_thread = {
                let threads = manager.threads.read().await;
                match threads.get(&candidate_thread_id) {
                    Some(thread) if is_resident_candidate(thread) => Arc::clone(thread),
                    Some(_) | None => {
                        // A reload cannot publish between the lookup and stale-entry removal.
                        self.remove(candidate_thread_id);
                        return true;
                    }
                }
            };
            // Capacity eviction keeps its existing policy of retaining unstarted workers.
            if matches!(
                candidate_thread.agent_status().await,
                AgentStatus::PendingInit
            ) {
                continue;
            }
            match manager
                .try_evict_v2_thread(candidate_thread, membership)
                .await
            {
                Ok(ThreadEvictionOutcome::Evicted | ThreadEvictionOutcome::NotCurrent) => {
                    return true;
                }
                Ok(ThreadEvictionOutcome::Busy) => {}
                Err(err) => warn!("v2 resident eviction failed: {err}"),
            }
        }
        false
    }

    fn touch(&self, thread_id: ThreadId) {
        let mut state = self.state();
        touch_resident(&mut state.residents, thread_id);
    }

    fn remove(&self, thread_id: ThreadId) {
        self.state()
            .residents
            .retain(|resident_thread_id| *resident_thread_id != thread_id);
    }

    fn has_pending(&self, thread_id: ThreadId) -> bool {
        self.state().pending.contains(&Some(thread_id))
    }
}

fn touch_resident(residents: &mut VecDeque<ThreadId>, thread_id: ThreadId) {
    residents.retain(|resident_thread_id| *resident_thread_id != thread_id);
    residents.push_back(thread_id);
}

fn is_resident_candidate(thread: &CodexThread) -> bool {
    thread.multi_agent_version() == Some(MultiAgentVersion::V2)
        && is_v2_resident_session_source(&thread.session_source)
}

pub(super) fn is_v2_resident_session_source(session_source: &SessionSource) -> bool {
    matches!(session_source, SessionSource::SubAgent(_))
}

async fn is_unloadable(thread: &CodexThread) -> bool {
    matches!(
        thread.agent_status().await,
        AgentStatus::PendingInit
            | AgentStatus::Completed(_)
            | AgentStatus::Errored(_)
            | AgentStatus::Interrupted
    ) && !thread.has_active_turn().await
        && !thread.session.has_outstanding_durable_sleep()
        && !thread
            .session
            .input_queue
            .has_trigger_turn_mailbox_items()
            .await
}

#[cfg(test)]
#[path = "residency_tests.rs"]
mod tests;
