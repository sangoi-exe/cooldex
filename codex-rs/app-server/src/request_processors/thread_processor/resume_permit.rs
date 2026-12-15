//! Coordinates independent root resumes while keeping list mutations and uncertain sources exclusive.
//!
//! The request queue serializes canonical thread IDs across listener replacement. UUID aliases,
//! paths, and uncertain sources use exclusive list ordering before resolving their identity.

use super::*;
use crate::request_processors::thread_list_state::ThreadListResumePermit;
use codex_thread_store::LocalThreadStore;

pub(super) struct ResumePermit<'a> {
    list: ThreadListResumePermit<'a>,
    thread_id: Option<ThreadId>,
    verified_cold_source: Option<ThreadId>,
}

impl<'a> ResumePermit<'a> {
    /// Only canonical IDs can share: all requests for that spelling use the same queue.
    /// Callers check source ownership under the permit and retry exclusively when needed.
    pub(super) async fn acquire(
        processor: &'a ThreadRequestProcessor,
        params: &ThreadResumeParams,
        force_exclusive: bool,
    ) -> Result<Self, JSONRPCErrorError> {
        let thread_id = if !force_exclusive && params.history.is_none() && params.path.is_none() {
            ThreadId::from_string(&params.thread_id).ok()
        } else {
            None
        };
        let shared = thread_id.is_some_and(|id| id.to_string() == params.thread_id);
        let list = processor
            .thread_list_state_permit
            .acquire_resume(shared)
            .await?;
        Ok(Self {
            list,
            thread_id,
            verified_cold_source: None,
        })
    }

    pub(super) fn is_shared(&self) -> bool {
        self.list.is_shared()
    }

    pub(super) fn finish_probe(&mut self) {
        self.list.finish_probe();
    }

    pub(super) fn finish_cold_probe(
        &mut self,
        source: Option<&StoredThread>,
    ) -> Result<(), JSONRPCErrorError> {
        if self.is_shared() {
            let source =
                source.ok_or_else(|| internal_error("missing verified cold resume source"))?;
            self.check_id(source.thread_id)?;
            self.verified_cold_source = Some(source.thread_id);
        }
        self.finish_probe();
        Ok(())
    }

    pub(super) fn is_verified_cold_source(&self, thread_id: ThreadId) -> bool {
        self.verified_cold_source == Some(thread_id)
    }

    pub(super) fn cold_history_can_share(
        &self,
        source: &StoredThread,
        history: &InitialHistory,
    ) -> Result<bool, JSONRPCErrorError> {
        let InitialHistory::Resumed(resumed) = history else {
            return Ok(false);
        };
        self.check_id(resumed.conversation_id)?;
        let Some(RolloutItem::SessionMeta(meta)) = resumed.history.first() else {
            return Ok(false);
        };
        self.check_id(meta.meta.id)?;
        if resumed.rollout_path != source.rollout_path {
            return Ok(false);
        }
        self.metadata_can_share(source, &meta.meta)
    }

    pub(super) async fn running_source_can_share(
        &mut self,
        store: &dyn ThreadStore,
        source: &StoredThread,
    ) -> Result<bool, JSONRPCErrorError> {
        if !source_can_share(store, source) {
            return Ok(false);
        }
        let Some(path) = source.rollout_path.as_ref() else {
            return Ok(false);
        };
        match codex_rollout::read_session_meta_line(path).await {
            Ok(meta) => self.metadata_can_share(source, &meta.meta),
            // Retry through the original exclusive route when local ownership cannot be proven.
            Err(_) => Ok(false),
        }
    }

    fn metadata_can_share(
        &self,
        source: &StoredThread,
        meta: &codex_protocol::protocol::SessionMeta,
    ) -> Result<bool, JSONRPCErrorError> {
        self.check_id(meta.id)?;
        Ok(meta.id == source.thread_id
            && meta.source == source.source
            && meta.parent_thread_id == source.parent_thread_id
            && !meta.attached_thread
            && source_kind_can_share(&meta.source, meta.parent_thread_id))
    }

    pub(super) async fn upgrade(self) -> Result<Self, JSONRPCErrorError> {
        let Self {
            list,
            thread_id,
            verified_cold_source,
        } = self;
        Ok(Self {
            list: list.upgrade().await?,
            thread_id,
            verified_cold_source,
        })
    }

    /// Never use one thread's shared permit for another.
    pub(super) fn check_id(&self, actual: ThreadId) -> Result<(), JSONRPCErrorError> {
        if self.thread_id.is_some_and(|requested| requested != actual) {
            return Err(invalid_request(
                "thread source changed during resume; retry with the current thread ID or path",
            ));
        }
        Ok(())
    }
}

// Merge-safety anchor: a cold writer can relocate a monolith, so only established family
// anchors may pass the shared list probe. Warm reattachment does not start a writer.
pub(super) fn cold_source_can_share(
    store: &dyn ThreadStore,
    source: &StoredThread,
    codex_home: &Path,
) -> bool {
    source_can_share(store, source)
        && source.rollout_path.as_ref().is_some_and(|path| {
            codex_rollout::managed_rollout_layout(&codex_home.join("sessions"), path)
                == Some(codex_rollout::ManagedRolloutLayout::Family)
        })
}

fn source_can_share(store: &dyn ThreadStore, source: &StoredThread) -> bool {
    store.as_any().is::<LocalThreadStore>()
        && source.rollout_path.is_some()
        && source_kind_can_share(&source.source, source.parent_thread_id)
}

/// Agent-owned, unknown and parent-linked sources retain the original exclusive ordering.
pub(super) fn source_kind_can_share(
    source: &SessionSource,
    parent_thread_id: Option<ThreadId>,
) -> bool {
    parent_thread_id.is_none()
        && !source.is_non_root_agent()
        && !matches!(source, SessionSource::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request_processors::thread_list_state::ThreadListState;
    use codex_thread_store::InMemoryThreadStore;
    use codex_thread_store::PersistContext;
    use core_test_support::test_codex::test_codex;

    #[tokio::test]
    async fn shared_resume_requires_verified_local_root_ownership() -> anyhow::Result<()> {
        let server = wiremock::MockServer::start().await;
        let test = test_codex().build_with_auto_env(&server).await?;
        let thread_id = test.session_configured.thread_id;
        test.thread_store
            .persist_thread(thread_id, PersistContext::Standard)
            .await?;
        let store = test.thread_store.as_ref();
        assert!(store.as_any().is::<LocalThreadStore>());
        let source = store
            .read_thread(StoreReadThreadParams {
                thread_id,
                include_archived: true,
                include_history: false,
            })
            .await?;
        let model_context = store
            .load_latest_model_context(StoreLoadThreadHistoryParams {
                thread_id,
                include_archived: true,
            })
            .await?;
        let history = InitialHistory::Resumed(ResumedHistory {
            conversation_id: model_context.thread_id,
            history: Arc::new(model_context.items),
            history_revision: model_context.revision,
            rollout_path: source.rollout_path.clone(),
        });
        let state = ThreadListState::default();
        let list = state
            .acquire_resume(/*shared*/ true)
            .await
            .map_err(|error| anyhow::anyhow!(error.message))?;
        let mut permit = ResumePermit {
            list,
            thread_id: Some(thread_id),
            verified_cold_source: None,
        };
        assert!(source_can_share(store, &source));
        let home = test.config.codex_home.as_path();
        assert!(cold_source_can_share(store, &source, home));
        let mut monolith = source.clone();
        monolith.rollout_path = Some(home.join(format!(
            "sessions/2025/01/05/rollout-2025-01-05T12-00-00-{thread_id}.jsonl"
        )));
        assert!(!cold_source_can_share(store, &monolith, home));
        assert!(
            permit
                .cold_history_can_share(&source, &history)
                .map_err(|error| anyhow::anyhow!(error.message))?
        );
        assert!(
            permit
                .running_source_can_share(store, &source)
                .await
                .map_err(|error| anyhow::anyhow!(error.message))?
        );

        let InitialHistory::Resumed(resumed) = &history else {
            unreachable!();
        };
        let Some(RolloutItem::SessionMeta(meta)) = resumed.history.first() else {
            panic!("local model context missing its canonical session metadata");
        };
        let mut changed = meta.meta.clone();
        changed.attached_thread = true;
        assert!(
            !permit
                .metadata_can_share(&source, &changed)
                .map_err(|error| anyhow::anyhow!(error.message))?
        );
        let mut attached_history = history.clone();
        let InitialHistory::Resumed(resumed) = &mut attached_history else {
            unreachable!();
        };
        let RolloutItem::SessionMeta(meta) = &mut Arc::make_mut(&mut resumed.history)[0] else {
            unreachable!();
        };
        meta.meta.attached_thread = true;
        assert!(
            !permit
                .cold_history_can_share(&source, &attached_history)
                .map_err(|error| anyhow::anyhow!(error.message))?
        );
        let Some(RolloutItem::SessionMeta(meta)) = history.get_rollout_items().first() else {
            unreachable!();
        };
        changed = meta.meta.clone();
        changed.parent_thread_id = Some(ThreadId::new());
        let mut child = source.clone();
        child.parent_thread_id = changed.parent_thread_id;
        assert!(!source_can_share(store, &child));
        assert!(
            !permit
                .metadata_can_share(&child, &changed)
                .map_err(|error| anyhow::anyhow!(error.message))?
        );
        changed = meta.meta.clone();
        changed.source = SessionSource::Unknown;
        let mut ambiguous = source.clone();
        ambiguous.source = SessionSource::Unknown;
        assert!(!source_can_share(store, &ambiguous));
        assert!(
            !permit
                .metadata_can_share(&ambiguous, &changed)
                .map_err(|error| anyhow::anyhow!(error.message))?
        );
        changed = meta.meta.clone();
        changed.source = SessionSource::SubAgent(SubAgentSource::Compact);
        child.source = changed.source.clone();
        child.parent_thread_id = None;
        assert!(!source_can_share(store, &child));
        assert!(
            !permit
                .metadata_can_share(&child, &changed)
                .map_err(|error| anyhow::anyhow!(error.message))?
        );
        changed = meta.meta.clone();
        changed.id = ThreadId::new();
        assert!(permit.metadata_can_share(&source, &changed).is_err());

        let mut pathless = source.clone();
        pathless.rollout_path = None;
        assert!(!source_can_share(store, &pathless));
        let mut missing = source.clone();
        missing.rollout_path = Some(
            test.config
                .codex_home
                .join("missing-rollout.jsonl")
                .to_path_buf(),
        );
        assert!(
            !permit
                .running_source_can_share(store, &missing)
                .await
                .map_err(|error| anyhow::anyhow!(error.message))?
        );
        let other_store = InMemoryThreadStore::default();
        assert!(!source_can_share(&other_store, &source));
        assert!(
            !permit
                .running_source_can_share(&other_store, &source)
                .await
                .map_err(|error| anyhow::anyhow!(error.message))?
        );
        Ok(())
    }
}
