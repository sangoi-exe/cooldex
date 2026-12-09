//! Retains agent-tree membership and resources throughout managed startup.
//! Cleanup releases membership only after acquisition and partial session teardown finish;
//! abandoning that ownership marks tree shutdown as failed.

use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::sync::PoisonError;

use crate::agent::control::AgentTreeMembership;
use crate::agent::control::AgentTreeTeardownGuard;
use crate::agent::control::V2ResidencyLease;
use crate::codex_thread::CodexThread;
use crate::thread_manager::remove_registered_thread_for_session;
use crate::thread_manager::thread_store_error_kind;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErrKind;
use codex_protocol::protocol::Op;
use codex_thread_store::LiveThreadInitGuard;
use futures::future::BoxFuture;
use std::collections::HashMap;
use tokio::sync::Mutex;
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

use super::SessionIo;
use super::session::Session;

#[derive(Default)]
pub(crate) struct SessionStartup {
    teardown: StdMutex<Option<AgentTreeTeardownGuard>>,
    pub(crate) persistence: Mutex<LiveThreadInitGuard>,
    pub(crate) session: OnceLock<Arc<Session>>,
    pub(crate) io: OnceLock<SessionIo>,
    #[cfg(test)]
    spawn_cleanup_observer: StdMutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl SessionStartup {
    #[cfg(test)]
    pub(crate) fn observe_spawn_cleanup_for_test(&self) -> tokio::sync::oneshot::Receiver<()> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let previous = self
            .spawn_cleanup_observer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(sender);
        assert!(previous.is_none(), "spawn cleanup observer already exists");
        receiver
    }

    #[cfg(test)]
    pub(crate) fn take_spawn_cleanup_observer_for_test(
        &self,
    ) -> Option<tokio::sync::oneshot::Sender<()>> {
        self.spawn_cleanup_observer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn lock_teardown(&self) -> MutexGuard<'_, Option<AgentTreeTeardownGuard>> {
        self.teardown.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn hold_membership(&self, membership: AgentTreeMembership) {
        let teardown = membership.into_teardown_guard("session_startup", /*thread_id*/ None);
        let previous = self.lock_teardown().replace(teardown);
        assert!(previous.is_none(), "agent-tree membership already set");
    }

    pub(crate) fn set_session(&self, session: Arc<Session>) {
        let thread_id = session.thread_id;
        let mut teardown = self.lock_teardown();
        if self.session.set(session).is_ok()
            && let Some(teardown) = teardown.as_mut()
        {
            teardown.set_thread_id(thread_id);
        }
    }

    pub(crate) fn session_teardown(&self, thread_id: ThreadId) -> Option<AgentTreeTeardownGuard> {
        let teardown = self.lock_teardown();
        let teardown = teardown.as_ref()?;
        Some(teardown.clone_for_teardown("session_loop", Some(thread_id)))
    }

    pub(crate) fn release_membership(&self) {
        if let Some(teardown) = self.lock_teardown().take() {
            teardown.complete();
        }
    }

    pub(crate) async fn cleanup(&self) {
        let mut teardown = self.lock_teardown().take();
        if let Some(teardown) = teardown.as_mut()
            && let Some(session) = self.session.get()
        {
            teardown.set_thread_id(session.thread_id);
        }
        if let Some(io) = self.io.get() {
            // The session loop owns persistence now. Preserve its shutdown semantics even
            // if registration or the caller's handoff was interrupted after the loop started.
            self.persistence.lock().await.commit();
            let _ = io.submit(Op::Interrupt).await;
            if let Err(error) = io.shutdown_and_wait().await {
                if let Some(teardown) = teardown.as_ref() {
                    teardown.record_shutdown_failure(
                        "stop_session_io",
                        CodexErrKind::from(&error).into(),
                    );
                }
                tracing::warn!("failed to stop cancelled session init: {error}");
            }
        } else {
            if let Some(session) = self.session.get() {
                // Merge-safety anchor: failed startup aborts the native runtime rather than retiring an active turn as successfully completed.
                super::handlers::shutdown_session_runtime(
                    session,
                    super::handlers::ActiveTurnShutdown::Abort,
                )
                .await;
                // The session loop never started, so it cannot close the trace itself.
                session
                    .services
                    .rollout_thread_trace
                    .record_ended(codex_rollout_trace::RolloutStatus::Aborted);
            }
            let mut persistence = std::mem::take(&mut *self.persistence.lock().await);
            if let Err(error) = persistence.discard().await {
                if let Some(teardown) = teardown.as_ref() {
                    teardown.record_shutdown_failure(
                        "discard_persistence",
                        thread_store_error_kind(&error),
                    );
                }
                tracing::warn!(
                    "failed to discard thread persistence for failed session init: {error}"
                );
            }
        }
        if let Some(teardown) = teardown {
            teardown.complete();
        }
    }
}

/// Cleans up a cancelled session start before releasing its agent-tree membership.
pub(crate) struct SessionStartupGuard {
    startup: Option<Arc<SessionStartup>>,
    residency_lease: Option<V2ResidencyLease>,
    remove_registered: Option<Arc<RwLock<HashMap<ThreadId, Arc<CodexThread>>>>>,
}

impl SessionStartupGuard {
    pub(crate) fn new(
        startup: Arc<SessionStartup>,
        residency_lease: Option<V2ResidencyLease>,
        remove_registered: Option<Arc<RwLock<HashMap<ThreadId, Arc<CodexThread>>>>>,
    ) -> Self {
        Self {
            startup: Some(startup),
            residency_lease,
            remove_registered,
        }
    }

    pub(crate) fn disarm(mut self) {
        self.startup = None;
    }

    pub(crate) fn cleanup(mut self) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            if let Some(cleanup) = self.start_cleanup() {
                cleanup.await.expect("session startup cleanup task failed");
            }
        })
    }

    // Merge-safety anchor: cancelling a cleanup waiter cannot release the startup claim before exact teardown finishes.
    fn start_cleanup(&mut self) -> Option<JoinHandle<()>> {
        let startup = self.startup.take()?;
        let residency_lease = self.residency_lease.take();
        let remove_registered = self.remove_registered.take();
        Some(tokio::spawn(async move {
            if let Some(threads) = remove_registered
                && let Some(session) = startup.session.get()
            {
                let mut threads = threads.write().await;
                let thread_id = session.thread_id();
                remove_registered_thread_for_session(&mut threads, &thread_id, session);
            }
            startup.cleanup().await;
            drop(residency_lease);
        }))
    }
}

impl Drop for SessionStartupGuard {
    fn drop(&mut self) {
        drop(self.start_cleanup());
    }
}
