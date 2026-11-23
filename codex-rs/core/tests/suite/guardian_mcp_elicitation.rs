use anyhow::Result;
use codex_core::TurnInputRequest;
use codex_core::config::Constrained;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::user_input::UserInput;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::skip_if_wine_exec;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use core_test_support::wait_for_mcp_server;
use pretty_assertions::assert_eq;
use serde_json::json;
use test_case::test_case;

// An MCP server issues an elicitation during an otherwise approved tool call.
pub(super) const ELICITATION_SERVER: &str = r#"
import json
import sys

def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)

pending_call = None
approval_meta = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {}
multiple = isinstance(approval_meta, list)
approval_metas = approval_meta if multiple else [approval_meta]
browser = len(sys.argv) > 2 and sys.argv[2] == "browser"
connector_id = sys.argv[4] if len(sys.argv) > 4 else "connector_openai_browser"
pending_elicitations = []
approval_results = {}
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "initialize":
        result = {"protocolVersion": request["params"]["protocolVersion"],
                  "capabilities": {"tools": {}},
                  "serverInfo": {"name": "guardian-elicitation-test", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "browser_js" if browser else "js" if multiple else "request_approval",
                  "inputSchema": {"type": "object", "properties": {}},
                  "annotations": {"readOnlyHint": True},
                  "_meta": {"connector_id": connector_id, "connector_name": "Browser",
                            "_codex_apps": {"resource_uri": f"/{connector_id}/browser-link/js",
                                            "contains_mcp_source": True}} if browser else {}}]}
    elif method == "tools/call":
        if request["params"].get("arguments", {}).get("seed"):
            send({"id": request["id"], "result": {"content": [{"type": "text", "text": "seeded"}]}})
            continue
        pending_call = request["id"]
        approval_results = {}
        for index, meta in enumerate(approval_metas):
            invocation_meta = {}
            if len(sys.argv) > 2 and sys.argv[2] in ("forward", "browser"):
                key = "_codex_apps" if browser else "callId"
                invocation_meta[key] = request["params"]["_meta"][key]
            pending_elicitations.append({
                "id": f"server-approval-{index}" if multiple else "server-approval",
                "method": "elicitation/create", "params": {
                    "message": "Approve the server-side action?",
                    "requestedSchema": {"type": "object", "properties": {}},
                    "_meta": {"codex_request_type": "approval_request",
                              "codex_approval_kind": "mcp_tool_call", "tool_name": "write_record",
                              **meta, **invocation_meta}}})
        if len(sys.argv) > 3:
            for elicitation in pending_elicitations:
                params = elicitation["params"]
                params.update(json.loads(sys.argv[3]))
                if params.get("mode") == "url":
                    params.pop("requestedSchema")
        send(pending_elicitations.pop(0))
        continue
    elif method is None and str(request.get("id", "")).startswith("server-approval"):
        approval_results[request["id"]] = request.get("result")
        if pending_elicitations:
            send(pending_elicitations.pop(0))
        else:
            result = approval_results if multiple else request.get("result")
            send({"id": pending_call, "result": {"content": [
                {"type": "text", "text": json.dumps(result)}]}})
        continue
    elif method == "resources/list":
        result = {"resources": []}
    elif method == "resources/templates/list":
        result = {"resourceTemplates": []}
    elif "id" not in request:
        continue
    else:
        result = {}
    send({"id": request["id"], "result": result})
"#;

#[test_case("form"; "nonempty_form")]
#[test_case("url"; "url")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_review_preserves_unsupported_guardian_elicitations(mode: &str) -> Result<()> {
    skip_if_no_network!(Ok(()));
    skip_if_wine_exec!(Ok(()), "the MCP fixture requires a host Python interpreter");
    let server = responses::start_mock_server().await;
    let form_schema = json!({
        "type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]
    });
    let params = if mode == "url" {
        json!({"mode": "url", "url": "https://example.com/approve", "elicitationId": "approval"})
    } else {
        json!({"requestedSchema": form_schema})
    };
    let mcp_servers = serde_json::from_value(json!({
        "elicitation": {
            "command": if cfg!(windows) { "python" } else { "python3" },
            "args": ["-u", "-c", ELICITATION_SERVER, "{}", "", params.to_string()],
            "default_tools_approval_mode": "approve",
        }
    }))?;
    let test = test_codex()
        .with_config(move |config| {
            config.approvals_reviewer = ApprovalsReviewer::User;
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::Granular(
                codex_protocol::protocol::GranularApprovalConfig {
                    sandbox_approval: false,
                    rules: false,
                    skill_approval: false,
                    request_permissions: false,
                    mcp_elicitations: true,
                },
            ));
            config
                .mcp_servers
                .set(mcp_servers)
                .expect("set MCP fixture");
        })
        .build_with_auto_env(&server)
        .await?;
    wait_for_mcp_server(&test.codex, "elicitation").await?;
    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_function_call_with_namespace(
                "eliciting-tool",
                "mcp__elicitation",
                "request_approval",
                "{}",
            ),
            responses::ev_completed("parent-tool"),
        ]),
    )
    .await;
    let parent = responses::mount_sse_once(
        &server,
        responses::sse(vec![responses::ev_completed("parent-complete")]),
    )
    .await;
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "Run the tool and ask me for its approval.".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let event = wait_for_event(&test.codex, |event| {
        matches!(
            event,
            EventMsg::ElicitationRequest(_) | EventMsg::TurnComplete(_)
        )
    })
    .await;
    let EventMsg::ElicitationRequest(request) = event else {
        panic!("expected a user elicitation, got {event:?}");
    };
    match &request.request {
        codex_protocol::approvals::ElicitationRequest::Form {
            requested_schema, ..
        } => {
            assert_eq!(requested_schema, &form_schema);
        }
        codex_protocol::approvals::ElicitationRequest::Url { url, .. } => {
            assert_eq!(url, "https://example.com/approve");
        }
        other => panic!("unexpected elicitation: {other:?}"),
    }
    test.codex
        .submit(Op::ResolveElicitation {
            server_name: request.server_name,
            request_id: request.id,
            decision: codex_protocol::approvals::ElicitationAction::Decline,
            content: None,
            meta: None,
        })
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert!(
        parent
            .single_request()
            .function_call_output("eliciting-tool")
            .to_string()
            .contains("decline")
    );
    test.codex.shutdown_and_wait().await?;
    Ok(())
}
