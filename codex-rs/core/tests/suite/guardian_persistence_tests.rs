//! Checks that sender-history reads do not block unrelated turn progress.

use codex_core::TurnInputRequest;
use codex_core::TurnInputSubmission;
use codex_history::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::user_input::UserInput;
use codex_thread_store::AppendThreadItemsParams;
use codex_thread_store::AppendThreadItemsResult;
use codex_thread_store::ArchiveThreadParams;
use codex_thread_store::CreateThreadParams;
use codex_thread_store::DeleteThreadParams;
use codex_thread_store::InMemoryThreadStore;
use codex_thread_store::ListThreadsParams;
use codex_thread_store::LoadThreadHistoryParams;
use codex_thread_store::PersistContext;
use codex_thread_store::ReadThreadByRolloutPathParams;
use codex_thread_store::ReadThreadParams;
use codex_thread_store::ResumeThreadParams;
use codex_thread_store::StoredModelContext;
use codex_thread_store::StoredThread;
use codex_thread_store::StoredThreadHistory;
use codex_thread_store::ThreadPage;
use codex_thread_store::ThreadStore;
use codex_thread_store::ThreadStoreFuture;
use codex_thread_store::UpdateThreadMetadataParams;
use core_test_support::responses;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::any::Any;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::time::timeout;

struct GatedHistoryReadStore {
    inner: InMemoryThreadStore,
    reads: mpsc::UnboundedSender<oneshot::Sender<()>>,
}

macro_rules! delegate_store_methods {
    ($(fn $name:ident($param:ident: $params:ty) -> $result:ty;)*) => {
        $(fn $name(&self, $param: $params) -> ThreadStoreFuture<'_, $result> {
            ThreadStore::$name(&self.inner, $param)
        })*
    };
}

impl ThreadStore for GatedHistoryReadStore {
    fn as_any(&self) -> &dyn Any {
        self
    }

    delegate_store_methods! {
        fn create_thread(params: CreateThreadParams) -> ();
        fn resume_thread(params: ResumeThreadParams) -> Arc<Vec<RolloutItem>>;
        fn append_items(params: AppendThreadItemsParams) -> Option<AppendThreadItemsResult>;
        fn install_compaction(params: AppendThreadItemsParams) -> Option<AppendThreadItemsResult>;
        fn discard_thread(thread_id: ThreadId) -> ();
        fn load_history(params: LoadThreadHistoryParams) -> StoredThreadHistory;
        fn read_thread(params: ReadThreadParams) -> StoredThread;
        fn read_thread_by_rollout_path(params: ReadThreadByRolloutPathParams) -> StoredThread;
        fn list_threads(params: ListThreadsParams) -> ThreadPage;
        fn update_thread_metadata(params: UpdateThreadMetadataParams) -> Option<StoredThread>;
        fn archive_thread(params: ArchiveThreadParams) -> ();
        fn unarchive_thread(params: ArchiveThreadParams) -> StoredThread;
        fn delete_thread(params: DeleteThreadParams) -> ();
        fn shutdown_thread(thread_id: ThreadId) -> ();
        fn flush_thread(thread_id: ThreadId) -> ();
    }

    fn persist_thread(
        &self,
        thread_id: ThreadId,
        context: PersistContext,
    ) -> ThreadStoreFuture<'_, ()> {
        self.inner.persist_thread(thread_id, context)
    }

    fn load_latest_model_context(
        &self,
        params: LoadThreadHistoryParams,
    ) -> ThreadStoreFuture<'_, StoredModelContext> {
        Box::pin(async move {
            let (complete, completed) = oneshot::channel();
            self.reads.send(complete).expect("read receiver");
            completed.await.expect("release the sender read");
            ThreadStore::load_latest_model_context(&self.inner, params).await
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sender_history_read_does_not_block_turn_completion() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let (finish, gate) = oneshot::channel();
    let (streaming, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: Some(gate),
            body: responses::sse(vec![responses::ev_completed("first")]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: responses::sse(vec![responses::ev_completed("delivery")]),
        }],
    ])
    .await;
    let (reads, mut pending_reads) = mpsc::unbounded_channel();
    let store = Arc::new(GatedHistoryReadStore {
        inner: InMemoryThreadStore::default(),
        reads,
    });
    let base_url = format!("{}/v1", streaming.uri());
    let test = test_codex()
        .with_thread_store(store.clone())
        .with_config(move |config| config.model_provider.base_url = Some(base_url))
        .build_with_auto_env(&server)
        .await?;
    let first = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "Inspect staging.".to_owned(),
            text_elements: Vec::new(),
        }]))
        .await?;
    streaming.wait_for_request_count(/*count*/ 1).await;
    let source = ThreadId::new();
    let delivery: ResponseItem = serde_json::from_value(json!({
        "type": "function_call_output", "id": "delivery",
        "name": "send_message", "namespace": "cloud_threads",
        "output": format!("<codex_delegation><source_thread_id>{source}</source_thread_id><input>Inspect.</input></codex_delegation>"),
    }))?;
    let codex = Arc::clone(&test.codex);
    let admission = tokio::spawn(async move {
        codex
            .start_or_steer_turn(TurnInputRequest::new(TurnInput::ResponseItem(delivery)))
            .await
    });
    let read = timeout(Duration::from_secs(/*secs*/ 3), pending_reads.recv())
        .await?
        .expect("sender read");
    finish.send(()).expect("finish first turn");
    // This must finish before the five-second sender-read timeout. Completion and
    // cancellation both need the active-turn lock; submission-loop interrupts are serial.
    timeout(
        Duration::from_secs(/*secs*/ 3),
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::TurnComplete(_))
        }),
    )
    .await?;
    read.send(()).expect("release sender read");
    let accepted = timeout(Duration::from_secs(/*secs*/ 3), admission).await???;
    assert_ne!(accepted, first);
    let TurnInputSubmission::Started { turn_id, .. } = accepted else {
        panic!("delivery must start a new turn after the first finishes");
    };
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let history = test.codex.conversation_history_snapshot().await;
    let evidence = history
        .retained_context()
        .expect("retained context")
        .sender_user_messages()
        .expect("explicit missing sender evidence");
    assert_eq!(evidence.receiver_turn_id, turn_id);
    assert_eq!(evidence.receiver_message_id, "delivery");
    assert!(
        evidence
            .text
            .contains("No sender user messages are available.")
    );
    assert_eq!(store.inner.calls().await.load_latest_model_context, 1);
    test.codex.shutdown_and_wait().await?;
    streaming.shutdown().await;
    Ok(())
}
