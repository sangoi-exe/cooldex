//! Exercises retained instructions through compaction, resume, and user fork.

use anyhow::Result;
use codex_core::ForkSnapshot;
use codex_core::config::ThreadStoreConfig;
use codex_features::Feature;
use codex_history::InitialHistory;
use codex_history::ResumedHistory;
use codex_history::RetainedContextEntry;
use codex_history::RolloutItem;
use codex_protocol::mcp::ClientMcpExtensions;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_thread_store::ForkBoundary;
use codex_thread_store::InMemoryThreadStore;
use codex_thread_store::LoadThreadHistoryParams;
use codex_thread_store::PrepareForkParams;
use core_test_support::responses::ev_completed;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use test_case::test_case;

#[test_case(ThreadHistoryMode::Paginated, ThreadStoreConfig::Local; "paginated")]
// The pathless test store only supports Legacy mode; this case tests the store interface,
// not legacy rollout compatibility.
#[test_case(ThreadHistoryMode::Legacy, ThreadStoreConfig::InMemory {
    id: uuid::Uuid::new_v4().to_string(),
}; "pathless")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_instructions_survive_restart_and_user_fork(
    history_mode: ThreadHistoryMode,
    store_config: ThreadStoreConfig,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let pathless_store = match &store_config {
        ThreadStoreConfig::Local => None,
        ThreadStoreConfig::InMemory { id } => Some(InMemoryThreadStore::for_id(id)),
    };
    let mut builder = test_codex()
        .with_history_mode(history_mode)
        .with_config(move |config| {
            config.experimental_thread_store = store_config;
            config
                .features
                .enable(Feature::TokenBudget)
                .expect("enable token budget");
        });
    let initial = builder.build_with_auto_env(&server).await?;
    let authorization = "You may publish the reviewed release.";
    mount_sse_once(&server, sse(vec![ev_completed("authorized")])).await;
    initial.submit_text_turn(authorization).await?;
    initial.codex.submit(Op::Compact).await?;
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let restriction = "Keep the release private.";
    mount_sse_once(&server, sse(vec![ev_completed("restriction")])).await;
    initial.submit_text_turn(restriction).await?;
    initial.codex.shutdown_and_wait().await?;
    let thread_id = initial.session_configured.thread_id;
    initial.thread_manager.remove_thread(&thread_id).await;
    let model_context = initial
        .thread_store
        .load_latest_model_context(LoadThreadHistoryParams {
            thread_id,
            include_archived: false,
        })
        .await?;
    // Cross the wire boundary even for the pathless in-memory store: replay must not rely on
    // retained runtime metadata or the original live ContextManager.
    let items: Vec<RolloutItem> =
        serde_json::from_value(serde_json::to_value(model_context.items)?)?;
    let history = InitialHistory::Resumed(ResumedHistory {
        history_revision: None,
        conversation_id: thread_id,
        history: Arc::new(items),
        rollout_path: None,
    });
    let fork = if history_mode == ThreadHistoryMode::Paginated {
        let prepared = initial
            .thread_store
            .prepare_fork(PrepareForkParams {
                thread_id,
                boundary: ForkBoundary::Latest,
            })
            .await?;
        initial
            .thread_manager
            .fork_prepared_thread(
                codex_core::StartThreadOptions::new(initial.config.clone()),
                prepared,
            )
            .await?
    } else {
        initial
            .thread_manager
            .fork_thread_from_history(
                ForkSnapshot::Interrupted,
                codex_core::StartThreadOptions::new(initial.config.clone()),
                history.clone(),
            )
            .await?
    };
    let resumed = initial
        .thread_manager
        .resume_thread_with_history(
            initial.config.clone(),
            history,
            initial.thread_manager.auth_manager(),
            /*parent_trace*/ None,
            ClientMcpExtensions::default(),
        )
        .await?;
    for thread in [&fork.thread, &resumed.thread] {
        if pathless_store.is_some() {
            assert_eq!(thread.rollout_path(), None);
        }
        let snapshot = thread.conversation_history_snapshot().await;
        let retained = snapshot.retained_context().expect("retained context");
        let instructions = retained
            .ordered_entries()
            .filter_map(|(_, entry)| match entry {
                RetainedContextEntry::UserMessage(message) => Some(message.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(instructions, vec![authorization, restriction]);
        thread.shutdown_and_wait().await?;
    }
    if let Some(store) = pathless_store {
        assert_eq!(store.calls().await.read_thread_by_rollout_path, 0);
        if let ThreadStoreConfig::InMemory { id } = &initial.config.experimental_thread_store {
            InMemoryThreadStore::remove_id(id);
        }
    }
    Ok(())
}
