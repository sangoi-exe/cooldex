use super::*;
use pretty_assertions::assert_eq;
use rmcp::model::ResourceContents;
use serde_json::json;

#[test]
fn non_startup_resource_error_keeps_the_operation_and_cause() {
    let error = anyhow::anyhow!("resource not found").context("could not read memo://missing");
    let FunctionCallError::RespondToModel(message) =
        resource_operation_error("resources/read", error)
    else {
        panic!("a resource error must reach the model");
    };
    assert_eq!(
        message,
        "resources/read failed: could not read memo://missing: resource not found"
    );
}

fn resource(uri: &str, name: &str) -> Resource {
    Resource::new(uri, name)
}

fn template(uri_template: &str, name: &str) -> ResourceTemplate {
    ResourceTemplate::new(uri_template, name)
}

#[test]
fn resource_with_server_serializes_server_field() {
    let entry = ResourceWithServer::new("test".to_string(), resource("memo://id", "memo"));
    let value = serde_json::to_value(&entry).expect("serialize resource");

    assert_eq!(value["server"], json!("test"));
    assert_eq!(value["uri"], json!("memo://id"));
    assert_eq!(value["name"], json!("memo"));
}

#[test]
fn list_resources_payload_from_single_server_copies_next_cursor() {
    let mut result = ListResourcesResult::with_all_items(vec![resource("memo://id", "memo")]);
    result.next_cursor = Some("cursor-1".to_string());
    let payload = ListResourcesPayload::from_single_server("srv".to_string(), result);
    let value = serde_json::to_value(&payload).expect("serialize payload");

    assert_eq!(value["server"], json!("srv"));
    assert_eq!(value["nextCursor"], json!("cursor-1"));
    let resources = value["resources"].as_array().expect("resources array");
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["server"], json!("srv"));
    assert!(value.get("deferredServers").is_none());
}

#[test]
fn aggregate_resource_payloads_report_deferred_names_without_claiming_resources() {
    let resources = ListResourcesPayload::from_all_servers(McpResourceListing {
        by_server: HashMap::new(),
        deferred_servers: vec!["alpha".into(), "zeta".into()],
    });
    assert_eq!(
        serde_json::to_value(resources).unwrap(),
        json!({"resources": [], "deferredServers": ["alpha", "zeta"]})
    );

    let templates = ListResourceTemplatesPayload::from_all_servers(McpResourceListing {
        by_server: HashMap::new(),
        deferred_servers: vec!["alpha".into()],
    });
    assert_eq!(
        serde_json::to_value(templates).unwrap(),
        json!({"resourceTemplates": [], "deferredServers": ["alpha"]})
    );
}

#[test]
fn list_resources_payload_from_all_servers_is_sorted() {
    let mut map = HashMap::new();
    map.insert("beta".to_string(), vec![resource("memo://b-1", "b-1")]);
    map.insert(
        "alpha".to_string(),
        vec![resource("memo://a-1", "a-1"), resource("memo://a-2", "a-2")],
    );

    let payload = ListResourcesPayload::from_all_servers(McpResourceListing {
        by_server: map,
        deferred_servers: Vec::new(),
    });
    let value = serde_json::to_value(&payload).expect("serialize payload");
    let uris: Vec<String> = value["resources"]
        .as_array()
        .expect("resources array")
        .iter()
        .map(|entry| entry["uri"].as_str().unwrap().to_string())
        .collect();

    assert_eq!(
        uris,
        vec![
            "memo://a-1".to_string(),
            "memo://a-2".to_string(),
            "memo://b-1".to_string()
        ]
    );
}

#[test]
fn call_tool_result_from_content_marks_success() {
    let result = call_tool_result_from_content("{}", Some(true));
    assert_eq!(result.is_error, Some(false));
    assert_eq!(result.content.len(), 1);
}

#[test]
fn parse_arguments_handles_empty_and_json() {
    assert!(
        parse_arguments(" \n\t").unwrap().is_none(),
        "expected None for empty arguments"
    );

    assert!(
        parse_arguments("null").unwrap().is_none(),
        "expected None for null arguments"
    );

    let value = parse_arguments(r#"{"server":"figma"}"#)
        .expect("parse json")
        .expect("value present");
    assert_eq!(value["server"], json!("figma"));
}

#[test]
fn list_resource_args_normalizes_server_and_cursor() {
    let args: ListResourceArgs = serde_json::from_value(json!({
        "server": "  hosted  ",
        "cursor": "  next-page  "
    }))
    .expect("parse resource-list arguments");

    assert_eq!(
        args.normalized(),
        ListResourceArgs {
            server: Some("hosted".to_string()),
            cursor: Some("next-page".to_string()),
        }
    );
}

#[test]
fn template_with_server_serializes_server_field() {
    let entry = ResourceWithServer::new("srv".to_string(), template("memo://{id}", "memo"));
    let value = serde_json::to_value(&entry).expect("serialize template");

    assert_eq!(
        value,
        json!({
            "server": "srv",
            "uriTemplate": "memo://{id}",
            "name": "memo"
        })
    );
}

#[test]
fn list_resource_templates_payload_from_all_servers_is_sorted() {
    let mut templates_by_server = HashMap::new();
    templates_by_server.insert(
        "beta".to_string(),
        vec![template("memo://beta/{id}", "beta")],
    );
    templates_by_server.insert(
        "alpha".to_string(),
        vec![template("memo://alpha/{id}", "alpha")],
    );

    let payload = ListResourceTemplatesPayload::from_all_servers(McpResourceListing {
        by_server: templates_by_server,
        deferred_servers: Vec::new(),
    });

    assert_eq!(
        serde_json::to_value(payload).expect("serialize resource templates"),
        json!({
            "resourceTemplates": [
                {"server": "alpha", "uriTemplate": "memo://alpha/{id}", "name": "alpha"},
                {"server": "beta", "uriTemplate": "memo://beta/{id}", "name": "beta"}
            ]
        })
    );
}

#[test]
fn serialize_function_output_preserves_small_payload() {
    let payload = json!({"server": "hosted", "resources": []});
    let expected = serde_json::to_string(&payload).expect("serialize payload");

    let output = serialize_function_output(payload, TruncationPolicy::Bytes(1_024))
        .expect("serialize function output");
    let arguments = ToolPayload::Function {
        arguments: "{}".to_string(),
    };

    assert_eq!(output.log_output(), expected);
    assert_eq!(output.code_mode_result(&arguments), json!(expected));
    assert_eq!(
        Box::new(output).into_code_mode_result(&arguments),
        json!(expected)
    );
}

#[test]
fn serialize_function_output_bounds_projections_but_keeps_the_full_result() {
    let truncation_policy = TruncationPolicy::Bytes(8_000);
    let payload = ReadResourcePayload {
        server: "hosted".to_string(),
        uri: "skill://large/SKILL.md".to_string(),
        result: ReadResourceResult::new(vec![ResourceContents::TextResourceContents {
            uri: "skill://large/SKILL.md".to_string(),
            mime_type: Some("text/markdown".to_string()),
            text: "x".repeat(16_000),
            meta: None,
        }]),
    };
    let serialized = serde_json::to_string(&payload).expect("serialize payload");
    let output =
        serialize_function_output(payload, truncation_policy).expect("serialize function output");
    let arguments = ToolPayload::Function {
        arguments: "{}".to_string(),
    };
    let bounded = output.log_output();
    assert_eq!(bounded, truncate_text(&serialized, truncation_policy * 1.2));
    assert!(bounded.len() < serialized.len());
    assert_eq!(output.code_mode_result(&arguments), json!(bounded));
    let ResponseInputItem::FunctionCallOutput {
        output: response, ..
    } = output.to_response_item("call-1", &arguments)
    else {
        panic!("expected function-call output");
    };
    assert_eq!(response.body.to_text(), Some(bounded));
    assert_eq!(
        Box::new(Box::new(output)).into_code_mode_result(&arguments),
        json!(serialized)
    );
}

#[tokio::test]
async fn resource_operation_bounds_event_hook_and_dispatch_trace() -> anyhow::Result<()> {
    use crate::tools::context::ToolCallSource;
    use crate::tools::registry::CoreToolRuntime;
    use crate::tools::tool_dispatch_trace::ToolDispatchTrace;
    use crate::turn_diff_tracker::TurnDiffTracker;
    use codex_protocol::openai_models::TruncationPolicyConfig;
    use codex_protocol::protocol::EventMsg;
    use codex_protocol::protocol::SessionSource;
    use codex_rollout_trace::ThreadStartedTraceMetadata;
    use std::path::PathBuf;
    use tokio_util::sync::CancellationToken;

    let trace_root = tempfile::tempdir()?;
    let (mut session, mut turn, events) =
        crate::session::tests::make_session_and_context_with_rx().await;
    crate::session::tests::configure_post_tool_use_hook(
        &session,
        Arc::get_mut(&mut turn).expect("turn is not yet shared"),
        "^read_mcp_resource$",
    );
    let session_mut = Arc::get_mut(&mut session).expect("session is not yet shared");
    let trace = codex_rollout_trace::ThreadTraceContext::start_root_in_root_for_test(
        trace_root.path(),
        ThreadStartedTraceMetadata {
            thread_id: session_mut.thread_id.to_string(),
            agent_path: "/root".to_string(),
            task_name: None,
            nickname: None,
            agent_role: None,
            session_source: SessionSource::Exec,
            cwd: PathBuf::from("/workspace"),
            rollout_path: None,
            model: "gpt-test".to_string(),
            provider_name: "test-provider".to_string(),
            approval_policy: "never".to_string(),
            sandbox_policy: "danger-full-access".to_string(),
        },
    )?;
    trace.record_codex_turn_started(turn.sub_id.as_str());
    trace.start_code_cell_trace(turn.sub_id.as_str(), "cell-1", "exec-1", "read resource");
    session_mut.services.rollout_thread_trace = trace;

    let mut step = StepContext::for_test(Arc::clone(&turn));
    let settings = Arc::make_mut(&mut Arc::make_mut(&mut step).settings);
    Arc::make_mut(&mut settings.model_info).truncation_policy = TruncationPolicyConfig::bytes(512);
    let arguments = json!({"server": "hosted", "uri": "skill://large"});
    let invocation = ToolInvocation {
        session: Arc::clone(&session),
        step_context: Arc::clone(&step),
        turn: Arc::clone(&turn),
        cancellation_token: CancellationToken::new(),
        tracker: Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
        call_id: "resource-call".to_string(),
        tool_name: codex_tools::ToolName::plain("read_mcp_resource"),
        source: ToolCallSource::CodeMode {
            cell_id: "cell-1".to_string(),
            runtime_tool_call_id: "tool-1".to_string(),
        },
        payload: ToolPayload::Function {
            arguments: arguments.to_string(),
        },
        environments: Default::default(),
    };
    let dispatch_trace = ToolDispatchTrace::start(&invocation);
    let payload = ReadResourcePayload {
        server: "hosted".to_string(),
        uri: "skill://large".to_string(),
        result: ReadResourceResult::new(vec![ResourceContents::TextResourceContents {
            uri: "skill://large".to_string(),
            mime_type: Some("text/plain".to_string()),
            text: "x".repeat(8_192),
            meta: None,
        }]),
    };
    let serialized = serde_json::to_string(&payload)?;
    let output = run_resource_operation(
        &session,
        &step,
        &invocation.call_id,
        McpInvocation {
            server: "hosted".to_string(),
            tool: "read_mcp_resource".to_string(),
            arguments: Some(arguments),
        },
        async { Ok(payload) },
    )
    .await?;
    let bounded = output.log_output();
    assert!(bounded.len() < serialized.len());
    assert!(bounded.contains("truncated"));

    let completed = loop {
        if let EventMsg::ItemCompleted(event) = events.try_recv()?.msg
            && let TurnItem::McpToolCall(item) = event.item
        {
            break item;
        }
    };
    assert_eq!(completed.status, McpToolCallStatus::Completed);
    assert_eq!(
        completed.result.expect("resource result").content[0]["text"],
        json!(bounded)
    );

    let handler = ReadMcpResourceHandler::new(None);
    let hook = handler
        .post_tool_use_payload(&invocation, output.as_ref())
        .expect("resource hook payload");
    assert_eq!(hook.tool_response, json!(bounded));

    dispatch_trace.record_completed(
        &invocation,
        &invocation.call_id,
        &invocation.payload,
        output.as_ref(),
    );
    let trace_dir = std::fs::read_dir(trace_root.path())?
        .next()
        .expect("trace bundle")?
        .path();
    let replayed = codex_rollout_trace::replay_bundle(&trace_dir)?;
    let result_id = replayed.tool_calls["resource-call"]
        .raw_result_payload_id
        .as_ref()
        .expect("recorded dispatch result");
    let raw = std::fs::read(trace_dir.join(&replayed.raw_payloads[result_id].path))?;
    assert_eq!(
        serde_json::from_slice::<Value>(&raw)?,
        json!({"type": "code_mode_response", "value": bounded})
    );
    assert_eq!(
        output.into_code_mode_result(&invocation.payload),
        json!(serialized)
    );
    Ok(())
}
