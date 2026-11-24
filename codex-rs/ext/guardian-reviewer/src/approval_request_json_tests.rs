#![cfg(test)]

use super::*;
use codex_utils_path_uri::PathUri;
use pretty_assertions::assert_eq;

#[test_case::test_case(SandboxPermissions::UseDefault)]
#[test_case::test_case(SandboxPermissions::RequireEscalated)]
#[test_case::test_case(SandboxPermissions::WithAdditionalPermissions)]
fn guardian_write_stdin_preserves_original_command_input_and_foreign_cwd(
    sandbox_permissions: SandboxPermissions,
) -> serde_json::Result<()> {
    let cwd = PathUri::parse("file:///C:/workspace").expect("valid executor cwd");
    let input = "confirm\n";
    let additional_permissions =
        if sandbox_permissions == SandboxPermissions::WithAdditionalPermissions {
            Some(serde_json::from_value(
                serde_json::json!({"network":{"enabled":true}}),
            )?)
        } else {
            None
        };
    let action = GuardianApprovalRequest::WriteStdin {
        id: "terminal-open".to_string(),
        approval_id: "terminal-write".to_string(),
        environment_id: "windows-executor".to_string(),
        process_id: 1000,
        original_command: "python helper.py --project 'example site'".to_string(),
        input: input.to_string(),
        cwd,
        tty: true,
        sandbox_permissions,
        additional_permissions: additional_permissions.clone(),
    };

    let mut expected = serde_json::json!({
        "tool": "write_stdin",
        "environment_id": "windows-executor",
        "session_id": 1000,
        "original_command": "python helper.py --project 'example site'",
        "chars": input,
        "cwd": r"C:\workspace",
        "sandbox_permissions": sandbox_permissions,
        "tty": true,
    });
    if let Some(permissions) = additional_permissions {
        expected["additional_permissions"] = serde_json::to_value(permissions)?;
    }
    assert_eq!(guardian_approval_request_to_json(&action)?, expected);
    Ok(())
}

#[test]
fn guardian_approval_request_to_json_renders_mcp_tool_call_shape() -> serde_json::Result<()> {
    let action = GuardianApprovalRequest::McpToolCall {
        id: "call-1".to_string(),
        server: "mcp_server".to_string(),
        tool_name: "browser_navigate".to_string(),
        arguments: Some(serde_json::json!({
            "url": "https://example.com",
        })),
        connector_id: None,
        connector_name: Some("Playwright".to_string()),
        connector_description: None,
        connected_account_email: Some("owner@example.com".to_string()),
        tool_title: Some("Navigate".to_string()),
        tool_description: None,
        annotations: Some(GuardianMcpAnnotations {
            destructive_hint: Some(true),
            open_world_hint: None,
            read_only_hint: Some(false),
        }),
        prompt_permissions: Some((
            "owner".to_string(),
            std::sync::Arc::new(
                codex_file_system::FileSystemSandboxContext::from_permission_profile(
                    codex_protocol::models::PermissionProfile::read_only(),
                    PathUri::parse("file:///workspace").expect("valid executor path"),
                ),
            ),
        )),
    };

    assert_eq!(
        guardian_approval_request_to_json(&action)?,
        serde_json::json!({
            "tool": "mcp_tool_call",
            "server": "mcp_server",
            "tool_name": "browser_navigate",
            "arguments": {
                "url": "https://example.com",
            },
            "connector_name": "Playwright",
            "connected_account_email": "owner@example.com",
            "tool_title": "Navigate",
            "annotations": {
                "destructive_hint": true,
                "read_only_hint": false,
            },
        })
    );
    Ok(())
}

#[test]
fn guardian_approval_request_to_json_renders_network_access_trigger() -> serde_json::Result<()> {
    let cwd = PathUri::parse("file:///C:/repo").expect("valid Windows path URI");
    let action = GuardianApprovalRequest::NetworkAccess {
        id: "network-1".to_string(),
        turn_id: "turn-1".to_string(),
        environment_id: "local".to_string(),
        target: "https://example.com:443".to_string(),
        host: "example.com".to_string(),
        protocol: NetworkApprovalProtocol::Https,
        port: 443,
        trigger: Some(GuardianNetworkAccessTrigger {
            call_id: "call-1".to_string(),
            tool_name: "shell".to_string(),
            command: vec!["curl".to_string(), "https://example.com".to_string()],
            cwd,
            sandbox_permissions: SandboxPermissions::UseDefault,
            additional_permissions: None,
            justification: Some("Fetch the release metadata.".to_string()),
            tty: None,
        }),
    };

    assert_eq!(
        guardian_approval_request_to_json(&action)?,
        serde_json::json!({
            "tool": "network_access",
            "environment_id": "local",
            "target": "https://example.com:443",
            "host": "example.com",
            "protocol": "https",
            "port": 443,
            "trigger": {
                "callId": "call-1",
                "toolName": "shell",
                "command": ["curl", "https://example.com"],
                "cwd": "C:\\repo",
                "sandboxPermissions": "use_default",
                "justification": "Fetch the release metadata.",
            },
        })
    );

    Ok(())
}
