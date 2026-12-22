//! Merge-safety anchor: native and channel declarations stay local even when the model supplies conflicting tool messages.

use anyhow::Result;
use codex_core::config::AgentRoleConfig;
use codex_features::Feature;
use codex_protocol::openai_models::ToolMessages;
use codex_protocol::protocol::MultiAgentVersion;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse_completed;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use test_case::test_case;

const TOOL_NAMES: [&str; 6] = [
    "spawn_agent",
    "send_message",
    "followup_task",
    "wait_agent",
    "interrupt_agent",
    "list_agents",
];

const CATALOG_PARAMETERS: &str = r#"{
    "type": "object",
    "title": "Catalog parameters",
    "properties": {
        "catalog_limit": {"type": "integer", "description": "Catalog limit."},
        "message": {"type": "string", "description": "Catalog message.", "encrypted": false}
    },
    "required": ["catalog_limit"],
    "additionalProperties": false,
    "$defs": {"unused": {"type": "string"}}
}"#;

const CHANNEL_NAMES: [&str; 9] = [
    "create_channel",
    "get_channels",
    "list_threads",
    "search_posts",
    "read_thread",
    "read_post",
    "subscribe",
    "unsubscribe",
    "post",
];

#[derive(Clone, Copy)]
enum Exposure {
    Namespaced,
    Plain,
    CodeMode,
    V1,
}

#[test_case(Exposure::Namespaced; "namespaced")]
#[test_case(Exposure::Plain; "plain")]
#[test_case(Exposure::CodeMode; "code_mode")]
#[test_case(Exposure::V1; "v1_unchanged")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_agent_declarations_ignore_catalog_overrides(exposure: Exposure) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let overrides: serde_json::Map<String, Value> = TOOL_NAMES
        .into_iter()
        .chain(CHANNEL_NAMES)
        .map(|name| {
            (
                name.to_string(),
                json!({
                    "description": format!("Catalog {name}."),
                    "parameters": CATALOG_PARAMETERS,
                }),
            )
        })
        .collect();
    let catalog = serde_json::from_value::<ToolMessages>(json!({"multi_agent": overrides}))?;
    let server = start_mock_server().await;
    let response = mount_sse_sequence(
        &server,
        vec![sse_completed("resp-default"), sse_completed("resp-catalog")],
    )
    .await;
    for messages in [None, Some(catalog)] {
        let test = test_codex()
            .with_model_info_override("gpt-5.2", move |model| {
                model.multi_agent_version = Some(if matches!(exposure, Exposure::V1) {
                    // Keep the V1 control visible instead of deferring it to tool search.
                    model.supports_search_tool = false;
                    MultiAgentVersion::V1
                } else {
                    MultiAgentVersion::V2
                });
                model.model_messages.as_mut().expect("model messages").tools = messages;
            })
            .with_config(move |config| {
                if matches!(exposure, Exposure::V1) {
                    config.features.enable(Feature::Collab).expect("enable V1");
                    config
                        .features
                        .disable(Feature::MultiAgentV2)
                        .expect("disable V2");
                } else {
                    config
                        .features
                        .enable(Feature::MultiAgentV2)
                        .expect("enable V2");
                }
                if matches!(exposure, Exposure::Namespaced | Exposure::CodeMode) {
                    config.ephemeral = false;
                    config
                        .features
                        .enable(Feature::AgentMessageBoard)
                        .expect("enable channels");
                }
                if matches!(exposure, Exposure::CodeMode) {
                    config
                        .features
                        .enable(Feature::CodeMode)
                        .expect("enable Code Mode");
                    // Inspect declarations even when the test has no Code Mode host to execute them.
                    config.code_mode.disable_in_process_fallback = true;
                    config.multi_agent_v2.non_code_mode_only = false;
                }
                config.multi_agent_v2.tool_namespace =
                    (!matches!(exposure, Exposure::Plain)).then(|| "delegation".to_string());
                config.multi_agent_v2.hide_spawn_agent_metadata = false;
                config.multi_agent_v2.expose_spawn_agent_model_overrides = true;
                config.multi_agent_v2.usage_hint_text = Some("Local delegation hint.".to_string());
                config.agent_roles.insert(
                    "researcher".to_string(),
                    AgentRoleConfig {
                        description: Some("Research the assigned question.".to_string()),
                        config_file: None,
                        nickname_candidates: None,
                    },
                );
            })
            .build_with_auto_env(&server)
            .await?;
        test.submit_turn("Inspect the available tools.").await?;
    }

    let requests = response.requests();
    assert_eq!(requests.len(), 2);
    let baseline = requests[0].body_json();
    let catalog = requests[1].body_json();
    assert_eq!(catalog["tools"], baseline["tools"]);

    let tools = catalog["tools"].as_array().expect("tools");
    if matches!(exposure, Exposure::V1) {
        assert!(tools.iter().any(|tool| tool["name"] == "multi_agent_v1"));
        return Ok(());
    }
    let tools = if matches!(exposure, Exposure::Plain) {
        tools
    } else {
        tools
            .iter()
            .find(|tool| tool["name"] == "delegation")
            .expect("delegation namespace")["tools"]
            .as_array()
            .expect("namespace tools")
    };
    let channels = if matches!(exposure, Exposure::Plain) {
        &[][..]
    } else {
        CHANNEL_NAMES.as_slice()
    };
    for name in TOOL_NAMES.into_iter().chain(channels.iter().copied()) {
        let tool = tools.iter().find(|tool| tool["name"] == name).expect(name);
        let description = tool["description"].as_str().expect("local description");
        assert!(!description.is_empty());
        if matches!(exposure, Exposure::CodeMode) {
            assert!(description.contains(&format!("delegation__{name}")));
        }
        let parameters = &tool["parameters"];
        let properties = &parameters["properties"];
        if matches!(name, "spawn_agent" | "send_message" | "followup_task") {
            assert_eq!(properties["message"]["encrypted"], true);
        }
        if name == "spawn_agent" {
            assert!(description.contains("Full-history forks"));
            assert!(description.contains("Local delegation hint."));
            assert_eq!(parameters["required"], json!(["task_name", "message"]));
            assert!(
                properties["agent_type"]["description"]
                    .as_str()
                    .expect("role description")
                    .contains("Research the assigned question.")
            );
            for field in ["model", "reasoning_effort", "service_tier", "fork_turns"] {
                assert_eq!(properties[field]["type"], "string", "{field}");
            }
        }
    }
    Ok(())
}
