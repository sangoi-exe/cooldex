//! Shared-host capacity, callback completion, and unrelated-session progress.

use std::collections::HashMap;
use std::sync::Arc;

use codex_code_mode::CellId;
use codex_code_mode::CodeModeNestedToolCall;
use codex_code_mode::CodeModeSessionDelegate;
use codex_code_mode::CodeModeSessionProvider;
use codex_code_mode::CodeModeToolKind;
use codex_code_mode::ExecuteRequest;
use codex_code_mode::FunctionCallOutputContentItem;
use codex_code_mode::GrpcCodeModeSessionProvider;
use codex_code_mode::NotificationFuture;
use codex_code_mode::RuntimeResponse;
use codex_code_mode::ToolDefinition;
use codex_code_mode::ToolInvocationFuture;
use codex_code_mode::WaitOutcome;
use codex_code_mode::WaitRequest;
use codex_core::test_support::ProcessOwnedGrpcCodeModeSessionProvider;
use codex_protocol::ToolName;
use pretty_assertions::assert_eq;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

#[path = "support/host.rs"]
mod host;

struct BlockingDelegate {
    started: Semaphore,
    release: Semaphore,
}

impl CodeModeSessionDelegate for BlockingDelegate {
    fn invoke_tool<'a>(
        &'a self,
        invocation: CodeModeNestedToolCall,
        cancellation: CancellationToken,
    ) -> ToolInvocationFuture<'a> {
        Box::pin(async move {
            self.started.add_permits(1);
            tokio::select! {
                permit = self.release.acquire() => {
                    permit.map_err(|error| error.to_string())?.forget();
                    Ok(invocation.input.expect("callback input")["id"].clone())
                }
                _ = cancellation.cancelled() => Err("cancelled".to_string()),
            }
        })
    }

    fn notify<'a>(
        &'a self,
        _call_id: String,
        _cell_id: CellId,
        _text: String,
        _cancellation: CancellationToken,
    ) -> NotificationFuture<'a> {
        Box::pin(async { Ok(()) })
    }

    fn cell_closed(&self, _cell_id: &CellId) {}
}

#[allow(clippy::expect_used)]
async fn assert_shared_capacity(provider: &dyn CodeModeSessionProvider) {
    // Merge-safety anchor: exercise 4,096 outstanding callbacks, not thousands of V8 isolates.
    const CELLS: usize = 16;
    const CALLS_PER_CELL: usize = 256;
    let delegate = Arc::new(BlockingDelegate {
        started: Semaphore::new(/*permits*/ 0),
        release: Semaphore::new(/*permits*/ 0),
    });
    let mut sessions = Vec::new();
    for _ in 0..2 {
        sessions.push(
            provider
                .create_session()
                .await
                .expect("create shared session"),
        );
    }
    let mut pending = Vec::new();
    for index in 0..CELLS {
        let session = &sessions[index % sessions.len()];
        let request = ExecuteRequest {
            tool_call_id: format!("capacity-{index}"),
            namespace_instructions: HashMap::new(),
            enabled_tools: vec![ToolDefinition {
                name: "block".to_string(),
                tool_name: ToolName::plain("block"),
                description: String::new(),
                kind: CodeModeToolKind::Function,
                signature: Some("block(args: { id: number }): number".to_string()),
                input_schema: None,
                input_schema_max_bytes: None,
                output_schema: None,
            }],
            source: format!(
                "const results = await Promise.all(Array.from({{length: {CALLS_PER_CELL}}}, (_, i) => tools.block({{id: {index} * {CALLS_PER_CELL} + i}}))); text(results.join(','));"
            ),
            yield_time_ms: Some(1),
            max_output_tokens: None,
        };
        let started = session
            .execute(request, delegate.clone(), /*preempt*/ None)
            .await
            .unwrap_or_else(|error| panic!("admit cell {index}: {error}"));
        let cell_id = started.cell_id.clone();
        let response = started.initial_response().await.expect("initial response");
        assert!(
            matches!(response, RuntimeResponse::Yielded { .. }),
            "{response:?}"
        );
        pending.push((Arc::clone(session), cell_id));
    }
    let callbacks = CELLS * CALLS_PER_CELL;
    delegate
        .started
        .acquire_many(callbacks as u32)
        .await
        .expect("all callbacks started")
        .forget();

    let independent = provider
        .create_session()
        .await
        .expect("admit independent session");
    let probe = independent
        .execute(
            ExecuteRequest {
                tool_call_id: "unrelated-probe".to_string(),
                namespace_instructions: HashMap::new(),
                enabled_tools: Vec::new(),
                source: "await new Promise(() => {});".to_string(),
                yield_time_ms: Some(1),
                max_output_tokens: None,
            },
            delegate.clone(),
            /*preempt*/ None,
        )
        .await
        .expect("unrelated work admitted");
    let probe_id = probe.cell_id.clone();
    let initial = probe
        .initial_response()
        .await
        .expect("independent cell yielded");
    assert!(matches!(initial, RuntimeResponse::Yielded { .. }));
    let terminated = independent
        .terminate(probe_id.clone().into())
        .await
        .expect("terminate independent cell");
    assert!(
        matches!(terminated, WaitOutcome::LiveCell(RuntimeResponse::Terminated { cell_id, .. }) if cell_id == probe_id)
    );
    independent
        .shutdown()
        .await
        .expect("close independent session");

    delegate.release.add_permits(callbacks);
    for (index, (session, cell_id)) in pending.into_iter().enumerate() {
        let result = session
            .wait(
                WaitRequest {
                    cell_id,
                    yield_time_ms: 60_000,
                    max_output_tokens: None,
                },
                /*preempt*/ None,
            )
            .await
            .expect("collect callback results");
        let WaitOutcome::LiveCell(RuntimeResponse::Result {
            content_items,
            error_text,
            ..
        }) = result
        else {
            panic!("expected completed cell: {result:?}");
        };
        assert_eq!(
            (content_items, error_text),
            (
                vec![FunctionCallOutputContentItem::InputText {
                    text: (index * CALLS_PER_CELL..(index + 1) * CALLS_PER_CELL)
                        .map(|id| id.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                }],
                None
            )
        );
    }
    for session in sessions {
        session.shutdown().await.expect("close shared session");
    }
}

#[tokio::test]
async fn stdio_shared_sessions_complete_thousands_of_callbacks() {
    let provider = ProcessOwnedGrpcCodeModeSessionProvider::with_host_program(
        codex_utils_cargo_bin::cargo_bin("codex-code-mode-host").expect("host binary"),
    );
    assert_shared_capacity(&provider).await;
}

#[tokio::test]
async fn grpc_shared_sessions_complete_thousands_of_callbacks() {
    let host = host::HostHarness::start("grpc://127.0.0.1:0")
        .await
        .expect("host");
    let provider = GrpcCodeModeSessionProvider::new(host.endpoint);
    assert_shared_capacity(&provider).await;
}
