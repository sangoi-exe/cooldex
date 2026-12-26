use std::sync::Arc;
use std::time::Duration;

use codex_code_mode::CodeModeOutputTruncation;
use codex_code_mode::CodeModeSessionOptions;
use codex_code_mode::CodeModeSessionProvider;
use codex_code_mode::FunctionCallOutputContentItem as CodeModeContent;
use codex_code_mode::RuntimeResponse;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::protocol::SessionSource;
use codex_rollout_trace::CodeCellRuntimeStatus;
use codex_rollout_trace::RawTraceEvent;
use codex_rollout_trace::RawTraceEventPayload;
use codex_rollout_trace::ThreadStartedTraceMetadata;
use codex_tools::ToolName;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::CodeModeExecuteHandler;
use super::CodeModeService;
use super::CodeModeWaitHandler;
use super::execute_spec::create_code_mode_tool;
use super::trace_runtime_response;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::registry::ToolExecutor;
use crate::turn_diff_tracker::TurnDiffTracker;

fn result(content_items: Vec<CodeModeContent>, error_text: Option<String>) -> RuntimeResponse {
    RuntimeResponse::Result {
        cell_id: codex_code_mode::CellId::new("cell".to_string()),
        content_items,
        error_text,
        result_buffered_for: Duration::from_millis(3),
        code_mode_host_duration: Some(Duration::from_millis(7)),
    }
}

#[test]
fn trace_projection_preserves_small_and_empty_error_status() {
    for mode in [
        CodeModeOutputTruncation::Client,
        CodeModeOutputTruncation::Server,
    ] {
        let content = if mode == CodeModeOutputTruncation::Server {
            vec![CodeModeContent::InputText {
                text: "Script error:\nshort diagnostic".to_string(),
            }]
        } else {
            Vec::new()
        };
        let response = result(content, Some("short diagnostic".to_string()));
        assert_eq!(trace_runtime_response(&response, Some(64), mode), response);
    }

    let response = result(
        vec![CodeModeContent::InputText {
            text: format!("Script error:\nshort diagnostic{}", "x".repeat(8_192)),
        }],
        Some("short diagnostic".to_string()),
    );
    let RuntimeResponse::Result { error_text, .. } =
        trace_runtime_response(&response, Some(32), CodeModeOutputTruncation::Client)
    else {
        panic!("expected a terminal result");
    };
    assert_eq!(error_text, Some(String::new()));

    for error in [None, Some(String::new())] {
        let response = result(Vec::new(), error.clone());
        let RuntimeResponse::Result { error_text, .. } =
            trace_runtime_response(&response, Some(0), CodeModeOutputTruncation::Client)
        else {
            panic!("expected a terminal result");
        };
        assert_eq!(error_text, error);
    }

    let notice = "[Code Mode session output limit reached]".to_string();
    let response = result(
        vec![CodeModeContent::InputText {
            text: notice.clone(),
        }],
        Some("oversized diagnostic".repeat(1_000)),
    );
    let RuntimeResponse::Result {
        content_items,
        error_text,
        result_buffered_for,
        code_mode_host_duration,
        ..
    } = trace_runtime_response(&response, Some(0), CodeModeOutputTruncation::Server)
    else {
        panic!("expected a terminal result");
    };
    assert_eq!(
        content_items,
        vec![CodeModeContent::InputText { text: notice }]
    );
    assert_eq!(error_text, Some(String::new()));
    assert_eq!(result_buffered_for, Duration::from_millis(3));
    assert_eq!(code_mode_host_duration, Some(Duration::from_millis(7)));

    let diagnostic = "x".repeat(80);
    let response = result(
        vec![CodeModeContent::InputText {
            text: format!("Script error:\n{diagnostic}"),
        }],
        Some(diagnostic),
    );
    let RuntimeResponse::Result { error_text, .. } =
        trace_runtime_response(&response, Some(32), CodeModeOutputTruncation::Server)
    else {
        panic!("expected a terminal result");
    };
    assert_eq!(error_text, Some(String::new()));
}

#[test]
fn trace_projection_preserves_media_metadata() {
    let response = RuntimeResponse::Yielded {
        cell_id: codex_code_mode::CellId::new("cell".to_string()),
        content_items: vec![
            CodeModeContent::InputImage {
                image_url: "data:image/png;base64,AA==".to_string(),
                detail: None,
            },
            CodeModeContent::InputImage {
                image_url: "data:image/png;base64,AQ==".to_string(),
                detail: Some(codex_code_mode::ImageDetail::Original),
            },
            CodeModeContent::InputAudio {
                audio_url: "data:audio/wav;base64,AA==".to_string(),
            },
        ],
        code_mode_host_duration: Some(Duration::ZERO),
    };
    for mode in [
        CodeModeOutputTruncation::Client,
        CodeModeOutputTruncation::Server,
    ] {
        assert_eq!(
            trace_runtime_response(&response, Some(100_000), mode),
            response
        );
    }
}

fn model_output(
    output: &dyn ToolOutput,
    call_id: &str,
    payload: &ToolPayload,
) -> (String, Option<bool>) {
    let response = output.to_response_item(call_id, payload);
    let output = match response {
        ResponseInputItem::CustomToolCallOutput { output, .. }
        | ResponseInputItem::FunctionCallOutput { output, .. } => output,
        _ => panic!("expected code-mode tool output"),
    };
    (output.body.to_text().expect("text output"), output.success)
}

#[test_case::test_case(CodeModeOutputTruncation::Client; "client")]
#[test_case::test_case(CodeModeOutputTruncation::Server; "server")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trace_records_budgeted_initial_output_and_wait_error(
    mode: CodeModeOutputTruncation,
) -> anyhow::Result<()> {
    let trace_root = tempfile::tempdir()?;
    let (mut session, turn) = make_session_and_context().await;
    let trace = codex_rollout_trace::ThreadTraceContext::start_root_in_root_for_test(
        trace_root.path(),
        ThreadStartedTraceMetadata {
            thread_id: session.thread_id.to_string(),
            agent_path: "/root".to_string(),
            task_name: None,
            nickname: None,
            agent_role: None,
            session_source: SessionSource::Exec,
            cwd: std::path::PathBuf::from("/workspace"),
            rollout_path: None,
            model: "gpt-test".to_string(),
            provider_name: "test-provider".to_string(),
            approval_policy: "never".to_string(),
            sandbox_policy: "danger-full-access".to_string(),
        },
    )?;
    trace.record_codex_turn_started(turn.sub_id.as_str());
    session.services.rollout_thread_trace = trace;

    let provider = Arc::new(
        crate::code_mode_host::ProcessOwnedGrpcCodeModeSessionProvider::with_host_program(
            codex_utils_cargo_bin::cargo_bin("codex-code-mode-host")?,
        ),
    );
    let runtime = provider
        .create_session_with_options(CodeModeSessionOptions {
            output_truncation: mode,
            ..Default::default()
        })
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(runtime.output_truncation(), mode);
    let service = CodeModeService::new(
        session.thread_id,
        provider,
        &turn.config.code_mode,
        session.services.executed_tool_calls.clone(),
    );
    assert!(service.session.set(runtime).is_ok());
    session.services.code_mode_service = service;
    let session = Arc::new(session);
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    let invocation = |call_id: &str, name: &str, payload: ToolPayload| ToolInvocation {
        session: Arc::clone(&session),
        turn: Arc::clone(&turn),
        step_context: Arc::clone(&step_context),
        cancellation_token: CancellationToken::new(),
        tracker: Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
        call_id: call_id.to_string(),
        tool_name: ToolName::plain(name),
        source: ToolCallSource::Direct,
        payload,
        environments: Default::default(),
    };
    let exec = CodeModeExecuteHandler::new(
        create_code_mode_tool("Execute JavaScript".to_string()),
        Vec::new(),
    );
    let exec_payload = ToolPayload::Custom {
        input: r#"// @exec: {"yield_time_ms": 10000, "max_output_tokens": 32}
text("A".repeat(8192) + "EMISSION_INTERIOR_SENTINEL" + "Z".repeat(8192));
yield_control();
throw new Error("B".repeat(8192) + "ERROR_INTERIOR_SENTINEL" + "Y".repeat(8192));"#
            .to_string(),
    };
    let initial = exec
        .handle(invocation("exec-call", "exec", exec_payload.clone()))
        .await?;
    let (initial_model, success) = model_output(initial.as_ref(), "exec-call", &exec_payload);
    assert_eq!(success, Some(true));
    assert!(initial_model.len() < 1_000);
    assert!(!initial_model.contains("EMISSION_INTERIOR_SENTINEL"));
    let cell_id = initial_model
        .strip_prefix("Script running with cell ID ")
        .and_then(|text| text.split('\n').next())
        .expect("initial response must yield");

    let wait_payload = ToolPayload::Function {
        arguments: json!({"cell_id": cell_id, "yield_time_ms": 10000, "max_tokens": 32})
            .to_string(),
    };
    let wait = CodeModeWaitHandler::new(None, None);
    let terminal = wait
        .handle(invocation("wait-call", "wait", wait_payload.clone()))
        .await?;
    let (terminal_model, success) = model_output(terminal.as_ref(), "wait-call", &wait_payload);
    assert_eq!(success, Some(false));
    assert!(terminal_model.starts_with("Script failed\nWall time "));
    assert!(terminal_model.len() < 1_000);
    assert!(!terminal_model.contains("ERROR_INTERIOR_SENTINEL"));
    assert_eq!(terminal_model.matches("Script error:").count(), 1);

    let trace_dir = std::fs::read_dir(trace_root.path())?
        .next()
        .expect("trace bundle")?
        .path();
    let events = std::fs::read_to_string(trace_dir.join("trace.jsonl"))?
        .lines()
        .map(serde_json::from_str::<RawTraceEvent>)
        .collect::<Result<Vec<_>, _>>()?;
    let observations = events
        .iter()
        .filter_map(|event| match &event.payload {
            RawTraceEventPayload::CodeCellInitialResponse {
                runtime_cell_id,
                status,
                response_payload: Some(payload),
            }
            | RawTraceEventPayload::CodeCellEnded {
                runtime_cell_id,
                status,
                response_payload: Some(payload),
            } if runtime_cell_id == cell_id => Some((status, payload)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(observations.len(), 2);
    assert_eq!(observations[0].0, &CodeCellRuntimeStatus::Yielded);
    assert_eq!(observations[1].0, &CodeCellRuntimeStatus::Failed);
    let read_response = |index: usize| -> anyhow::Result<RuntimeResponse> {
        let raw = std::fs::read(trace_dir.join(&observations[index].1.path))?;
        let value: serde_json::Value = serde_json::from_slice(&raw)?;
        Ok(serde_json::from_value(value["response"].clone())?)
    };
    let RuntimeResponse::Yielded {
        cell_id: initial_id,
        content_items: initial_items,
        code_mode_host_duration: Some(_),
    } = read_response(0)?
    else {
        panic!("expected timed yielded trace");
    };
    assert_eq!(initial_id.as_str(), cell_id);
    let initial_trace = serde_json::to_string(&initial_items)?;
    assert!(initial_trace.len() < 1_000 && initial_trace.contains("truncated"));
    assert!(!initial_trace.contains("EMISSION_INTERIOR_SENTINEL"));
    let RuntimeResponse::Result {
        cell_id: terminal_id,
        content_items: terminal_items,
        error_text,
        code_mode_host_duration: Some(_),
        ..
    } = read_response(1)?
    else {
        panic!("expected timed failure trace");
    };
    assert_eq!(terminal_id.as_str(), cell_id);
    assert_eq!(error_text, Some(String::new()));
    let terminal_trace = serde_json::to_string(&terminal_items)?;
    assert!(terminal_trace.len() < 1_000);
    assert!(!terminal_trace.contains("ERROR_INTERIOR_SENTINEL"));
    assert_eq!(terminal_trace.matches("Script error:").count(), 1);
    session
        .services
        .code_mode_service
        .shutdown()
        .await
        .map_err(anyhow::Error::msg)?;
    Ok(())
}
