use anyhow::Result;
use anyhow::anyhow;
use codex_config::LoaderOverrides;
use codex_config::test_support::CloudConfigBundleFixture;
use codex_core::ConfigRefreshOutcome;
use codex_core::TurnInputRequest;
use codex_core::compact::SUMMARIZATION_PROMPT;
use codex_core::compact::SUMMARY_PREFIX;
use codex_core::config::Config;
use codex_core::config::ConfigBuilder;
use codex_core::config::TokenBudgetConfig;
use codex_features::Feature;
use codex_history::HandoffPreparation;
use codex_history::PostCompactRecoveryPayloadKind;
use codex_history::RolloutItem;
use codex_login::CodexAuth;
use codex_model_provider_info::ModelProviderCapabilities;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::RemoteCompactionSupport;
use codex_model_provider_info::built_in_model_providers;
use codex_models_manager::bundled_models_response;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::config_types::Settings;
use codex_protocol::error::CodexErr;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ImageReference;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelServiceTier;
use codex_protocol::openai_models::ModelsResponse;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::ContextCompactionPhase;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HookEventName;
use codex_protocol::protocol::HookRunStatus;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::ItemStartedEvent;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::request_user_input::RequestUserInputAnswer;
use codex_protocol::request_user_input::RequestUserInputResponse;
use codex_protocol::turn_input::TurnInputSource;
use codex_protocol::user_input::UserInput;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use core_test_support::PathBufExt;
use core_test_support::context_snapshot;
use core_test_support::context_snapshot::ContextSnapshotOptions;
use core_test_support::hooks::trust_discovered_hooks;
use core_test_support::responses;
use core_test_support::responses::CONTINUATION_NOTE_PREFIX;
use core_test_support::responses::DEFAULT_PRE_COMPACT_HANDOFF;
use core_test_support::responses::continuation_note_index;
use core_test_support::responses::ev_reasoning_item;
use core_test_support::responses::mount_models_once;
use core_test_support::responses::strip_response_item_ids_from_json;
use core_test_support::skip_if_no_network;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::TestCodexBuilder;
use core_test_support::test_codex::local_requests;
use core_test_support::test_codex::test_codex;
use core_test_support::test_codex::turn_permission_fields;
use core_test_support::test_path_buf;
use core_test_support::wait_for_event;
use core_test_support::wait_for_event_match;
use std::path::PathBuf;

use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_completed_with_tokens;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::mount_response_sequence;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::mount_sse_once_match;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::sse_failed;
use core_test_support::responses::sse_response;
use core_test_support::responses::start_mock_server;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use test_case::test_case;
use wiremock::MockServer;

// Merge-safety anchor: local compaction coverage distinguishes the hidden operation-local
// handoff request from provider compaction and verifies developer recovery before the window note.
// --- Test helpers -----------------------------------------------------------

pub(super) const FIRST_REPLY: &str = "FIRST_REPLY";
pub(super) const SUMMARY_TEXT: &str = "SUMMARY_ONLY_CONTEXT";
const THIRD_USER_MSG: &str = "next turn";
const AUTO_SUMMARY_TEXT: &str = "AUTO_SUMMARY";
const FIRST_AUTO_MSG: &str = "token limit start";
const SECOND_AUTO_MSG: &str = "token limit push";
const MULTI_AUTO_MSG: &str = "multi auto";
const SECOND_LARGE_REPLY: &str = "SECOND_LARGE_REPLY";
const FIRST_AUTO_SUMMARY: &str = "FIRST_AUTO_SUMMARY";
const SECOND_AUTO_SUMMARY: &str = "SECOND_AUTO_SUMMARY";
const FINAL_REPLY: &str = "FINAL_REPLY";
const CONTEXT_LIMIT_MESSAGE: &str =
    "Your input exceeds the context window of this model. Please adjust your input and try again.";
const DUMMY_FUNCTION_NAME: &str = "test_tool";
const DUMMY_CALL_ID: &str = "call-multi-auto";
const FUNCTION_CALL_LIMIT_MSG: &str = "function call limit push";
const POST_AUTO_USER_MSG: &str = "post auto follow-up";
const PRETURN_CONTEXT_DIFF_CWD: &str = "/tmp/PRETURN_CONTEXT_DIFF_CWD";
const GLOBAL_AGENTS_FILENAME: &str = "AGENTS.md";
const GLOBAL_AGENTS_OVERRIDE_FILENAME: &str = "AGENTS.override.md";
const NEW_GLOBAL_INSTRUCTIONS: &str = "new global instructions";
const OLD_GLOBAL_INSTRUCTIONS: &str = "old global instructions";
const OLD_PROJECT_INSTRUCTIONS: &str = "old project instructions";
const NEW_PROJECT_INSTRUCTIONS: &str = "new project instructions";
const REMOTE_V2_SUMMARY: &str = "global-instructions-remote-v2-summary";

fn ev_exec_command_call(call_id: &str, command: &str) -> serde_json::Value {
    ev_function_call(
        call_id,
        "exec_command",
        &json!({ "cmd": command }).to_string(),
    )
}

pub(super) fn allow_echo_commands(home: &Path) {
    let rules_dir = home.join("rules");
    fs::create_dir_all(&rules_dir).expect("create exec policy rules directory");
    fs::write(
        rules_dir.join("default.rules"),
        r#"prefix_rule(pattern=["echo"], decision="allow")"#,
    )
    .expect("write echo exec policy rule");
}

fn disabled_permission_user_turn(
    text: impl Into<String>,
    cwd: PathBuf,
    model: String,
) -> TurnInputRequest {
    let (sandbox_policy, permission_profile) =
        turn_permission_fields(PermissionProfile::Disabled, cwd.as_path());
    TurnInputRequest::user_input(vec![UserInput::Text {
        text: text.into(),
        text_elements: Vec::new(),
    }])
    .with_thread_settings(ThreadSettingsOverrides {
        environments: Some(local_requests(cwd.abs())),
        approval_policy: Some(AskForApproval::Never),
        sandbox_policy: Some(sandbox_policy),
        permission_profile,
        collaboration_mode: Some(CollaborationMode {
            mode: ModeKind::Default,
            settings: Settings {
                model,
                reasoning_effort: None,
                developer_instructions: None,
            },
        }),
        ..Default::default()
    })
}

fn auto_summary(summary: &str) -> String {
    summary.to_string()
}

fn summary_with_prefix(summary: &str) -> String {
    format!("{SUMMARY_PREFIX}\n{summary}")
}

fn set_test_compact_prompt(config: &mut Config) {
    config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
}

async fn set_live_model_review_requirement(
    test: &TestCodex,
    model: &str,
    required: bool,
) -> Result<()> {
    let current = test.codex.config().await;
    let mut builder = ConfigBuilder::default()
        .loader_overrides(LoaderOverrides::without_managed_config_for_tests())
        .codex_home(test.codex_home_path().to_path_buf())
        .fallback_cwd(Some(test.config.cwd.to_path_buf()));
    if required {
        builder = builder.cloud_config_bundle(
            CloudConfigBundleFixture::loader_with_enterprise_requirement(format!(
                "[auto_review]\nrequired_on_models = [\"{model}\"]\n"
            )),
        );
    }
    let refreshed = builder.build().await?;
    assert_eq!(
        test.codex.refresh_mcp_config(current, refreshed).await,
        ConfigRefreshOutcome::Published
    );
    assert_eq!(
        test.codex
            .config()
            .await
            .config_layer_stack
            .requirements()
            .auto_review_required_for_model(model),
        required
    );
    Ok(())
}

fn ev_completed_with_usage(id: &str, input_tokens: i64, output_tokens: i64) -> Value {
    json!({
        "type": "response.completed",
        "response": {
            "id": id,
            "usage": {
                "input_tokens": input_tokens,
                "input_tokens_details": null,
                "output_tokens": output_tokens,
                "output_tokens_details": null,
                "total_tokens": input_tokens + output_tokens
            }
        }
    })
}

fn body_contains_text(body: &str, text: &str) -> bool {
    body.contains(&json_fragment(text))
}

fn response_item_text_starts_with(item: &Value, marker: &str) -> bool {
    item.get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|content| content.get("text").and_then(Value::as_str))
        .any(|text| text.starts_with(marker))
}

fn assert_resumed_window(post_compact: &[Value], resumed: &[Value]) {
    let note = continuation_note_index(post_compact, DEFAULT_PRE_COMPACT_HANDOFF);
    assert!(response_item_text_starts_with(
        &post_compact[note - 1],
        "<post_compact_recovery>"
    ));
    assert_eq!(
        continuation_note_index(resumed, DEFAULT_PRE_COMPACT_HANDOFF),
        note - 1
    );
    assert!(
        resumed
            .iter()
            .all(|item| !response_item_text_starts_with(item, "<post_compact_recovery>"))
    );
    let mut expected = post_compact.to_vec();
    expected.remove(note - 1);
    assert!(resumed.starts_with(&expected));
}

fn json_fragment(text: &str) -> String {
    serde_json::to_string(text)
        .expect("serialize text to JSON")
        .trim_matches('"')
        .to_string()
}

fn read_hook_inputs(path: &Path) -> Vec<Value> {
    let text = fs::read_to_string(path).expect("failed to read hook input log");
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("failed to parse hook input log line"))
        .collect()
}

fn python_hook_command(script_path: &Path) -> String {
    format!("python3 \"{}\"", script_path.display())
}

fn write_unsupported_blocking_pre_compact_hook(home: &Path) {
    let script_path = home.join("pre_compact_block.py");
    let log_path = home.join("pre_compact_block_log.jsonl");
    let script = format!(
        r#"import json
from pathlib import Path
import sys

payload = json.load(sys.stdin)
with Path(r"{log_path}").open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(payload) + "\n")

print(json.dumps({{"decision": "block", "reason": "blocked by policy"}}))
"#,
        log_path = log_path.display(),
    );
    let hooks = json!({
        "hooks": {
            "PreCompact": [{
                "matcher": "manual",
                "hooks": [{
                    "type": "command",
                    "command": python_hook_command(&script_path),
                    "statusMessage": "checking compact policy",
                }]
            }]
        }
    });

    fs::write(&script_path, script).expect("write pre compact hook script");
    fs::write(home.join("hooks.json"), hooks.to_string()).expect("write hooks.json");
}

fn write_matching_compact_hooks(home: &Path) {
    let auto_script_path = home.join("pre_compact_auto.py");
    let auto_log_path = home.join("pre_compact_auto_log.jsonl");
    let manual_post_script_path = home.join("post_compact_manual.py");
    let manual_post_log_path = home.join("post_compact_manual_log.jsonl");
    let auto_script = format!(
        r#"import json
from pathlib import Path
import sys

payload = json.load(sys.stdin)
with Path(r"{auto_log_path}").open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(payload) + "\n")
"#,
        auto_log_path = auto_log_path.display(),
    );
    let manual_post_script = format!(
        r#"import json
from pathlib import Path
import sys

payload = json.load(sys.stdin)
with Path(r"{manual_post_log_path}").open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(payload) + "\n")
"#,
        manual_post_log_path = manual_post_log_path.display(),
    );
    let hooks = json!({
        "hooks": {
            "PreCompact": [{
                "matcher": "auto",
                "hooks": [{
                    "type": "command",
                    "command": python_hook_command(&auto_script_path),
                }]
            }],
            "PostCompact": [{
                "matcher": "manual",
                "hooks": [{
                    "type": "command",
                    "command": python_hook_command(&manual_post_script_path),
                }]
            }]
        }
    });

    fs::write(&auto_script_path, auto_script).expect("write auto pre compact hook script");
    fs::write(&manual_post_script_path, manual_post_script)
        .expect("write manual post compact hook script");
    fs::write(home.join("hooks.json"), hooks.to_string()).expect("write hooks.json");
}

fn non_openai_model_provider(server: &MockServer) -> ModelProviderInfo {
    let mut provider =
        built_in_model_providers(/* openai_base_url */ /*openai_base_url*/ None)["openai"].clone();
    provider.name = "OpenAI (test)".into();
    provider.base_url = Some(format!("{}/v1", server.uri()));
    provider.supports_websockets = false;
    provider
}

fn openai_model_provider(server: &MockServer) -> ModelProviderInfo {
    let mut provider =
        built_in_model_providers(/* openai_base_url */ /*openai_base_url*/ None)["openai"].clone();
    provider.base_url = Some(format!("{}/v1", server.uri()));
    provider.supports_websockets = false;
    provider
}

fn invalid_request_response(message: impl Into<String>) -> wiremock::ResponseTemplate {
    wiremock::ResponseTemplate::new(/*status*/ 400).set_body_json(json!({
        "detail": message.into(),
    }))
}

fn model_not_found_response(model: &str) -> wiremock::ResponseTemplate {
    wiremock::ResponseTemplate::new(/*status*/ 404).set_body_json(json!({
        "error": {
            "message": format!("Model not found {model}"),
            "type": "invalid_request_error",
            "param": "model",
            "code": null,
        }
    }))
}

fn write_global_file(
    home: &TempDir,
    filename: &str,
    contents: impl AsRef<[u8]>,
) -> Result<AbsolutePathBuf> {
    let path = home.path().join(filename);
    std::fs::write(&path, contents)?;
    Ok(path.abs())
}

fn instruction_fragments(request: &responses::ResponsesRequest) -> Vec<String> {
    request
        .message_input_texts("user")
        .into_iter()
        .filter(|text| text.starts_with("# AGENTS.md instructions"))
        .collect()
}

fn instruction_fragments_in_items(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .filter(|item| {
            item.get("type").and_then(Value::as_str) == Some("message")
                && item.get("role").and_then(Value::as_str) == Some("user")
        })
        .filter_map(|item| item.get("content").and_then(Value::as_array))
        .flatten()
        .filter_map(|span| span.get("text").and_then(Value::as_str))
        .filter(|text| text.starts_with("# AGENTS.md instructions"))
        .map(str::to_string)
        .collect()
}

fn test_with_project_instructions() -> TestCodexBuilder {
    test_codex().with_workspace_setup(|cwd, _| async move {
        fs::write(cwd.join("AGENTS.md"), OLD_PROJECT_INSTRUCTIONS)?;
        Ok(())
    })
}

fn project_instruction_fragment(test: &TestCodex, global: &str, project: &str) -> String {
    let cwd = test.config.cwd.display();
    format!(
        "# AGENTS.md instructions for {cwd}\n\n<INSTRUCTIONS>\n{global}\n\n--- project-doc ---\n\n{project}\n</INSTRUCTIONS>"
    )
}

fn assert_single_instruction_fragment(request: &responses::ResponsesRequest, expected: &str) {
    assert_eq!(instruction_fragments(request), vec![expected.to_string()]);
}

fn replacement_history_from_rollout(path: &Path) -> Result<Vec<Value>> {
    let rollout_text = super::read_rollout(path)?;
    let mut replacement_history = None;
    for line in rollout_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let entry = codex_rollout::parse_rollout_line(line)?;
        if let RolloutItem::Compacted(compacted) = entry.item
            && let Some(items) = compacted.replacement_history
        {
            replacement_history = Some(
                items
                    .into_iter()
                    .map(|envelope| serde_json::to_value(envelope.item))
                    .collect::<std::result::Result<Vec<_>, _>>()?,
            );
        }
    }
    replacement_history.ok_or_else(|| anyhow!("expected rollout replacement history"))
}

fn remote_v2_compaction_response() -> String {
    responses::sse(vec![
        json!({
            "type": "response.output_item.done",
            "item": {
                "type": "compaction",
                "encrypted_content": REMOTE_V2_SUMMARY,
            }
        }),
        responses::ev_completed("remote-v2-compact-response"),
    ])
}

fn local_compaction_provider(server: &wiremock::MockServer) -> ModelProviderInfo {
    let mut provider = built_in_model_providers(/*openai_base_url*/ None)["openai"].clone();
    provider.name = "OpenAI-compatible test provider".to_string();
    provider.base_url = Some(format!("{}/v1", server.uri()));
    provider.supports_websockets = false;
    provider
}

fn model_info_with_context_window(slug: &str, context_window: i64) -> ModelInfo {
    let models_response = bundled_models_response().expect("bundled models.json should parse");
    let mut model_info = models_response
        .models
        .into_iter()
        .find(|model| model.slug == "gpt-5.5")
        .expect("model missing from models.json");
    model_info.slug = slug.to_string();
    model_info.context_window = Some(context_window);
    model_info.max_context_window = Some(context_window);
    model_info.comp_hash = None;
    model_info
}

fn model_info_with_optional_comp_hash(slug: &str, comp_hash: Option<&str>) -> ModelInfo {
    let mut model_info = model_info_with_context_window(slug, /*context_window*/ 273_000);
    model_info.comp_hash = comp_hash.map(str::to_string);
    model_info
}

fn assert_pre_sampling_switch_compaction_requests(
    first: &serde_json::Value,
    compact: &serde_json::Value,
    follow_up: &serde_json::Value,
    previous_model: &str,
    next_model: &str,
) {
    assert_eq!(first["model"].as_str(), Some(previous_model));
    assert_eq!(compact["model"].as_str(), Some(previous_model));
    assert_eq!(follow_up["model"].as_str(), Some(next_model));

    let compact_body = compact.to_string();
    assert!(
        body_contains_text(&compact_body, SUMMARIZATION_PROMPT),
        "pre-sampling compact request should include summarization prompt"
    );
    assert!(
        !compact_body.contains("<model_switch>"),
        "pre-sampling compact request should strip trailing model-switch update item"
    );
    let follow_up_body = follow_up.to_string();
    assert!(
        follow_up_body.contains("<model_switch>"),
        "follow-up request after successful model-switch compaction should include model-switch update item"
    );
}

async fn assert_compaction_uses_turn_lifecycle_id(codex: &std::sync::Arc<codex_core::CodexThread>) {
    let mut turn_started_id = None;
    let mut turn_completed_id = None;
    let mut compact_started_id = None;
    let mut compact_completed_id = None;

    while turn_completed_id.is_none() {
        let event = codex.next_event().await.expect("next event");
        match event.msg {
            EventMsg::TurnStarted(_) => turn_started_id = Some(event.id.clone()),
            EventMsg::ItemStarted(ItemStartedEvent {
                item: TurnItem::ContextCompaction(_),
                ..
            }) => compact_started_id = Some(event.id.clone()),
            EventMsg::ItemCompleted(ItemCompletedEvent {
                item: TurnItem::ContextCompaction(_),
                ..
            }) => compact_completed_id = Some(event.id.clone()),
            EventMsg::Error(error) => panic!("unexpected compaction error: {error:?}"),
            EventMsg::TurnComplete(_) => turn_completed_id = Some(event.id.clone()),
            _ => {}
        }
    }

    let turn_started_id = turn_started_id.expect("turn started id");
    let turn_completed_id = turn_completed_id.expect("turn complete id");

    assert_eq!(
        turn_completed_id, turn_started_id,
        "turn start and complete should use the same event id"
    );
    assert_eq!(
        compact_started_id,
        Some(turn_started_id.clone()),
        "compaction item start should use the turn event id"
    );
    assert_eq!(
        compact_completed_id,
        Some(turn_started_id),
        "compaction item completion should use the turn event id"
    );
}
fn context_snapshot_options() -> ContextSnapshotOptions {
    ContextSnapshotOptions::default().rewrite_known_segments()
}

fn format_labeled_requests_snapshot(
    scenario: &str,
    sections: &[(&str, &core_test_support::responses::ResponsesRequest)],
) -> String {
    context_snapshot::format_labeled_requests_snapshot(
        scenario,
        sections,
        &context_snapshot_options(),
    )
}

fn format_history_snapshot(
    scenario: &str,
    requests: &[core_test_support::responses::ResponsesRequest],
) -> String {
    context_snapshot::format_request_history_snapshot(
        scenario,
        requests,
        &ContextSnapshotOptions::default().rewrite_known_segments(),
    )
}

#[test_case::test_case(false, false; "checklist disabled")]
#[test_case::test_case(true, false; "checklist enabled")]
#[test_case::test_case(false, true; "custom instructions with checklist disabled")]
#[test_case::test_case(true, true; "custom instructions with checklist enabled")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn summarize_context_three_requests_and_instructions(
    enable_plan: bool,
    custom_instructions: bool,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    const CUSTOM_INSTRUCTIONS: &str = "## Plan tool\nNever deploy without explicit approval.\n";
    const ORIGINAL_FIRST_PART: &str =
        "Example from our runbook:\n```sh\ndeploy --environment production";

    // Set up a mock server that we can inspect after the run.
    let server = start_mock_server().await;

    // SSE 1: assistant replies normally so it is recorded in history.
    let sse1 = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed("r1"),
    ]);

    // SSE 2: summarizer returns a summary message.
    let sse2 = sse(vec![
        ev_assistant_message("m2", SUMMARY_TEXT),
        ev_completed("r2"),
    ]);

    // SSE 3: minimal completed; we only need to capture the request body.
    let sse3 = sse(vec![ev_completed("r3")]);

    // Mount the three expected requests in sequence so the assertions below can
    // inspect them without relying on specific prompt markers.
    let request_log = mount_sse_sequence(&server, vec![sse1, sse2, sse3]).await;

    // Build config pointing to the mock server and spawn Codex.
    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex().with_config(move |config| {
        config.model = Some("gpt-5.2".to_string());
        config.update_plan_enabled = enable_plan;
        if custom_instructions {
            config.base_instructions = Some(CUSTOM_INSTRUCTIONS.to_string());
        }
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        config.model_auto_compact_token_limit = Some(200_000);
    });
    let test = builder.build(&server).await?;
    let codex = test.codex.clone();
    let rollout_path = test.session_configured.rollout_path.expect("rollout path");

    // 1) Normal user input – should hit server once.
    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![
            UserInput::Text {
                text: ORIGINAL_FIRST_PART.into(),
                text_elements: Vec::new(),
            },
            UserInput::Text {
                text: String::new(),
                text_elements: Vec::new(),
            },
            UserInput::Text {
                text: "```\nDo not deploy to production. Only inspect the configuration.".into(),
                text_elements: Vec::new(),
            },
        ]))
        .await?;
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    // 2) Summarize – second hit should include the summarization prompt.
    codex.submit(Op::Compact).await?;
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    // 3) Next user input – third hit; history should include only the summary.
    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: THIRD_USER_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    // Inspect the three captured requests.
    let requests = request_log.requests();
    assert_eq!(requests.len(), 3, "expected exactly three requests");
    let body2 = requests[1].body_json();
    let body3 = requests[2].body_json();
    let original_user_message = requests[0]
        .input()
        .into_iter()
        .find(|item| item["role"] == "user" && item["content"][0]["text"] == ORIGINAL_FIRST_PART)
        .expect("original multipart user message");

    // Manual compact should keep the baseline developer instructions.
    let instr1 = requests[0].instructions_text();
    let instr2 = requests[1].instructions_text();
    if custom_instructions {
        assert_eq!(instr1, CUSTOM_INSTRUCTIONS);
    } else {
        assert_eq!(instr1.contains("update_plan"), enable_plan);
    }
    assert_eq!(
        instr1, instr2,
        "manual compact should keep the standard developer instructions"
    );
    assert_eq!(requests[2].instructions_text(), instr1);

    // The summarization request should include the injected user input marker.
    let body2_str = body2.to_string();
    let input2 = body2["input"].as_array().expect("compaction input array");
    let has_compact_prompt = body_contains_text(&body2_str, SUMMARIZATION_PROMPT);
    assert!(
        has_compact_prompt,
        "compaction request should include the summarize trigger"
    );
    // The last item is the user message created from the injected input.
    let last2 = input2.last().expect("summarization prompt");
    assert_eq!(last2["type"], "message");
    assert_eq!(last2["role"], "user");
    let text2 = last2["content"][0]["text"]
        .as_str()
        .expect("summarization prompt text");
    assert_eq!(
        text2, SUMMARIZATION_PROMPT,
        "expected summarize trigger, got `{text2}`"
    );

    // Third request must contain refreshed instructions, the summary, the note and fresh input.
    let input3 = body3["input"].as_array().expect("follow-up input array");

    assert!(
        input3.len() >= 3,
        "expected refreshed context and new user message in third request"
    );

    let mut messages: Vec<(String, String)> = Vec::new();
    let expected_summary_message = summary_with_prefix(SUMMARY_TEXT);

    for item in input3 {
        if let Some("message") = item.get("type").and_then(|v| v.as_str()) {
            let role = item
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let text = item
                .get("content")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|entry| entry.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            messages.push((role, text));
        }
    }

    assert!(messages.iter().all(|(role, _)| role != "assistant"));
    continuation_note_index(input3, DEFAULT_PRE_COMPACT_HANDOFF);
    assert!(
        messages
            .iter()
            .any(|(r, t)| r == "user" && t == THIRD_USER_MSG),
        "third request should include the new user message"
    );
    for part in original_user_message["content"].as_array().unwrap() {
        if let Some(text) = part["text"].as_str().filter(|text| !text.is_empty()) {
            assert!(
                !requests[2]
                    .message_input_texts("user")
                    .iter()
                    .any(|item| item == text)
            );
        }
    }
    assert!(
        messages
            .iter()
            .any(|(r, t)| r == "user" && t == &expected_summary_message),
        "third request should include the summary message"
    );
    assert!(
        !messages
            .iter()
            .any(|(_, text)| text.contains(SUMMARIZATION_PROMPT)),
        "third request should not include the summarize trigger"
    );

    // Shut down Codex to flush rollout entries before inspecting the file.
    codex.submit(Op::Shutdown).await?;
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::ShutdownComplete)).await;

    let replacement_history = replacement_history_from_rollout(&rollout_path)
        .expect("local compaction should persist replacement history");
    let compacted_user_message = replacement_history
        .iter()
        .find(|item| item["content"][0]["text"] == ORIGINAL_FIRST_PART)
        .expect("persisted replacement history should contain the compacted user message");
    assert_eq!(
        json!({
            "type": compacted_user_message["type"],
            "role": compacted_user_message["role"],
            "content": compacted_user_message["content"],
            "content_item_kinds": compacted_user_message
                ["internal_chat_message_metadata_passthrough"]["content_item_kinds"],
        }),
        json!({
            "type": "message",
            "role": "user",
            "content": original_user_message["content"],
            "content_item_kinds": ["user.text", "user.text", "user.text"],
        }),
    );

    // Verify rollout contains user-turn TurnContext entries and a Compacted entry.
    println!("rollout path: {}", rollout_path.display());
    let text = super::read_rollout(&rollout_path).expect("failed to read rollout file");
    let mut turn_context_count = 0usize;
    let mut saw_compacted_summary = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = codex_rollout::parse_rollout_line(trimmed) else {
            continue;
        };
        match entry.item {
            RolloutItem::TurnContext(_) => {
                turn_context_count += 1;
            }
            RolloutItem::Compacted(ci) if ci.message == expected_summary_message => {
                let marker = ci
                    .post_compact_recovery
                    .as_ref()
                    .expect("local compaction recovery marker");
                assert_eq!(
                    marker.handoff_text.as_deref(),
                    Some(DEFAULT_PRE_COMPACT_HANDOFF)
                );
                let boundary = ci
                    .replacement_history
                    .as_ref()
                    .and_then(|history| history.last())
                    .and_then(|item| item.id())
                    .expect("local compaction replacement boundary");
                assert_eq!(marker.boundary_item_id, boundary.as_str());
                let summary_item = ci
                    .replacement_history
                    .as_ref()
                    .and_then(|history| history.last())
                    .expect("compacted history should retain its summary");
                let summary_item =
                    serde_json::to_value(&summary_item.item).expect("serialize compacted summary");
                assert_eq!(
                    json!({
                        "role": summary_item["role"],
                        "content": summary_item["content"],
                        "content_item_kinds": summary_item
                            ["internal_chat_message_metadata_passthrough"]["content_item_kinds"],
                    }),
                    json!({
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": expected_summary_message,
                        }],
                        "content_item_kinds": ["compaction.summary"],
                    })
                );
                saw_compacted_summary = true;
            }
            _ => {}
        }
    }

    assert_eq!(
        turn_context_count, 3,
        "rollout should contain two user-turn contexts and the compaction baseline"
    );
    assert!(
        saw_compacted_summary,
        "expected a Compacted entry containing the summarizer output"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_pre_compact_block_decision_does_not_block_compaction() {
    skip_if_no_network!();

    let server = start_mock_server().await;
    let first_turn = sse(vec![
        ev_assistant_message("m0", FIRST_REPLY),
        ev_completed_with_tokens("r0", /*total_tokens*/ 80),
    ]);
    let compact_turn = sse(vec![
        ev_assistant_message("m1", SUMMARY_TEXT),
        ev_completed_with_tokens("r1", /*total_tokens*/ 100),
    ]);
    let request_log = mount_sse_sequence(&server, vec![first_turn, compact_turn]).await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex()
        .with_pre_build_hook(write_unsupported_blocking_pre_compact_hook)
        .with_config(move |config| {
            config.model_provider = model_provider;
            trust_discovered_hooks(config);
            set_test_compact_prompt(config);
        });
    let test = builder.build(&server).await.expect("create conversation");
    let codex = test.codex.clone();

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "hello before blocked compact".to_string(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("submit first user turn");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex.submit(Op::Compact).await.expect("trigger compact");

    let completed = wait_for_event_match(&codex, |ev| match ev {
        EventMsg::HookCompleted(completed)
            if completed.run.event_name == HookEventName::PreCompact =>
        {
            Some(completed.clone())
        }
        _ => None,
    })
    .await;
    assert_eq!(completed.run.status, HookRunStatus::Failed);
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        2,
        "unsupported PreCompact block output should not prevent the compact request"
    );

    let hook_inputs = read_hook_inputs(&test.codex_home_path().join("pre_compact_block_log.jsonl"));
    assert_eq!(hook_inputs.len(), 1);
    let input = &hook_inputs[0];
    assert_eq!(input["hook_event_name"], "PreCompact");
    assert_eq!(
        input["transcript_path"],
        json!(codex.rollout_path().expect("birth path"))
    );
    assert_eq!(input["trigger"], "manual");
    assert!(input.get("reason").is_none());
    assert!(input.get("phase").is_none());
    assert!(input.get("implementation").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_hooks_respect_matchers_and_post_runs_after_compaction() {
    skip_if_no_network!();

    let server = start_mock_server().await;
    let first_turn = sse(vec![
        ev_assistant_message("m0", FIRST_REPLY),
        ev_completed_with_tokens("r0", /*total_tokens*/ 80),
    ]);
    let compact_turn = sse(vec![
        ev_assistant_message("m1", SUMMARY_TEXT),
        ev_completed_with_tokens("r1", /*total_tokens*/ 100),
    ]);
    let request_log = mount_sse_sequence(&server, vec![first_turn, compact_turn]).await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex()
        .with_pre_build_hook(write_matching_compact_hooks)
        .with_config(move |config| {
            config.model_provider = model_provider;
            trust_discovered_hooks(config);
            set_test_compact_prompt(config);
        });
    let test = builder.build(&server).await.expect("create conversation");
    let codex = test.codex.clone();

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "hello before matched compact".to_string(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("submit first user turn");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex.submit(Op::Compact).await.expect("trigger compact");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    assert_eq!(request_log.requests().len(), 2);
    assert!(
        !test
            .codex_home_path()
            .join("pre_compact_auto_log.jsonl")
            .exists(),
        "auto matcher should not run for manual compaction"
    );

    let hook_inputs =
        read_hook_inputs(&test.codex_home_path().join("post_compact_manual_log.jsonl"));
    assert_eq!(hook_inputs.len(), 1);
    let input = &hook_inputs[0];
    assert_eq!(input["hook_event_name"], "PostCompact");
    // Merge-safety anchor: the hook opens a physical file whose first record is the installed checkpoint.
    let transcript = Path::new(input["transcript_path"].as_str().expect("hook transcript"));
    assert_ne!(transcript, codex.rollout_path().expect("birth path"));
    let text = fs::read_to_string(transcript).expect("read active transcript");
    let first = codex_rollout::parse_rollout_line(text.lines().next().expect("checkpoint line"))
        .expect("parse checkpoint");
    assert!(matches!(first.item, RolloutItem::Compacted(_)));
    assert_eq!(input["trigger"], "manual");
    assert!(input.get("compact_summary").is_none());
    assert!(input.get("status").is_none());
    assert!(input.get("error").is_none());
    assert!(input.get("reason").is_none());
    assert!(input.get("phase").is_none());
    assert!(input.get("implementation").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compact_uses_custom_prompt() {
    skip_if_no_network!();

    let server = start_mock_server().await;
    let first_turn = sse(vec![
        ev_assistant_message("m0", FIRST_REPLY),
        ev_completed_with_tokens("r0", /*total_tokens*/ 80),
    ]);
    let compact_turn = sse(vec![
        ev_assistant_message("m1", SUMMARY_TEXT),
        ev_completed_with_tokens("r1", /*total_tokens*/ 100),
    ]);
    let request_log = mount_sse_sequence(&server, vec![first_turn, compact_turn]).await;

    let custom_prompt = "Use this compact prompt instead";

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        config.compact_prompt = Some(custom_prompt.to_string());
    });
    let codex = builder
        .build(&server)
        .await
        .expect("create conversation")
        .codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "USER_ONE".to_string(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("submit first user turn");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex.submit(Op::Compact).await.expect("trigger compact");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        2,
        "expected first turn and compact requests"
    );
    let body = requests[1].body_json();

    let input = body
        .get("input")
        .and_then(|v| v.as_array())
        .expect("input array");
    let mut found_custom_prompt = false;
    let mut found_default_prompt = false;

    for item in input {
        if item["type"].as_str() != Some("message") {
            continue;
        }
        let text = item["content"][0]["text"].as_str().unwrap_or_default();
        if text == custom_prompt {
            found_custom_prompt = true;
        }
        if text == SUMMARIZATION_PROMPT {
            found_default_prompt = true;
        }
    }

    let used_prompt = found_custom_prompt || found_default_prompt;
    if used_prompt {
        assert!(found_custom_prompt, "custom prompt should be injected");
        assert!(
            !found_default_prompt,
            "default prompt should be replaced when a compact prompt is used"
        );
    } else {
        assert!(
            !found_default_prompt,
            "summarization prompt should not appear if compaction omits a prompt"
        );
    }
}

#[test_case::test_case(false; "success")]
#[test_case::test_case(true; "failure")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_effort_override_remote_v2_compaction_resets_pinned_effort(
    fail_compaction: bool,
) -> Result<()> {
    use codex_protocol::openai_models::ReasoningEffort;

    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "first reply"),
                ev_completed("r1"),
            ]),
            sse(vec![
                ev_assistant_message("m2", "second reply"),
                ev_completed("r2"),
            ]),
            if fail_compaction {
                sse_failed("r3", "server_error", "compaction failed")
            } else {
                remote_v2_compaction_response()
            },
            sse(vec![
                ev_assistant_message("m4", "third reply"),
                ev_completed("r4"),
            ]),
            sse(vec![ev_completed("r5")]),
            sse(vec![ev_completed("r6")]),
        ],
    )
    .await;

    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model_info_override("gpt-5.4", |model| {
            model.use_responses_lite = true;
            model.supports_reasoning_effort_updates = true;
        })
        .with_config(move |config| {
            config.model_provider.stream_max_retries = Some(0);
            config.model_reasoning_effort = Some(ReasoningEffort::Medium);
            config
                .features
                .enable(Feature::ReasoningEffortOverride)
                .expect("test config should allow feature update");
            set_test_compact_prompt(config);
        })
        .build_with_auto_env(&server)
        .await?;

    test.submit_text_turn("first message").await?;
    core_test_support::submit_thread_settings(
        &test.codex,
        ThreadSettingsOverrides {
            effort: Some(Some(ReasoningEffort::High)),
            ..Default::default()
        },
    )
    .await?;
    test.submit_text_turn("second message").await?;
    test.codex.submit(Op::Compact).await?;
    if fail_compaction {
        wait_for_event(&test.codex, |event| matches!(event, EventMsg::Error(_))).await;
    }
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    test.submit_text_turn("after compaction").await?;
    test.submit_text_turn("unchanged effort").await?;
    core_test_support::submit_thread_settings(
        &test.codex,
        ThreadSettingsOverrides {
            effort: Some(Some(ReasoningEffort::Low)),
            ..Default::default()
        },
    )
    .await?;
    test.submit_text_turn("changed effort").await?;

    let requests = request_log.requests();
    assert_eq!(requests.len(), 6);
    let first_body = requests[0].body_json();
    let second_body = requests[1].body_json();
    assert_eq!(first_body["reasoning"]["effort"], "medium");
    assert_eq!(second_body["reasoning"]["effort"], "medium");
    assert_eq!(requests[2].body_json()["reasoning"]["effort"], "medium");
    let post_compaction_effort = if fail_compaction { "medium" } else { "high" };
    assert_eq!(
        requests[3..]
            .iter()
            .map(|request| request.body_json()["reasoning"]["effort"].clone())
            .collect::<Vec<_>>(),
        vec![json!(post_compaction_effort); 3],
    );
    let updates = requests
        .iter()
        .map(|request| {
            request
                .input()
                .into_iter()
                .filter(|item| item["type"] == "configuration_update")
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let medium = json!({
        "type": "configuration_update",
        "reasoning": {"effort": "medium"},
    });
    let high = json!({
        "type": "configuration_update",
        "reasoning": {"effort": "high"},
    });
    let low = json!({
        "type": "configuration_update",
        "reasoning": {"effort": "low"},
    });
    let retained = if fail_compaction {
        vec![medium.clone(), high.clone()]
    } else {
        vec![]
    };
    let mut changed = retained.clone();
    changed.push(low);
    assert_eq!(
        updates,
        [
            vec![medium.clone()],
            vec![medium.clone(), high.clone()],
            vec![medium, high],
            retained.clone(),
            retained,
            changed,
        ]
    );

    Ok(())
}

#[test_case::test_case(json!({"input_tokens": 120_000, "output_tokens": 30_000, "total_tokens": 150_000}); "reported_usage")]
#[test_case::test_case(Value::Null; "missing_usage")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_response_during_compaction_is_terminal_and_counted(
    reported_usage: Value,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    for (provider, expected_error) in [
        (
            non_openai_model_provider as fn(&MockServer) -> ModelProviderInfo,
            "Incomplete response returned, reason: max_output_tokens",
        ),
        (
            openai_model_provider,
            "Error running remote compact task: Incomplete response returned, reason: max_output_tokens",
        ),
    ] {
        let server = start_mock_server().await;
        let previous_model = "gpt-5.4";
        let selected_model = "gpt-5.2";
        let incomplete = sse(vec![
            ev_assistant_message("discarded", "DISCARDED_INCOMPLETE_SUMMARY"),
            json!({
                "type": "response.incomplete",
                "response": {
                    "id": "incomplete-compaction",
                    "incomplete_details": {"reason": "max_output_tokens"},
                    "usage": reported_usage
                }
            }),
        ]);
        let response_mock = mount_sse_sequence(
            &server,
            vec![
                sse(vec![
                    ev_assistant_message("initial", "Initial reply."),
                    ev_completed_with_tokens("initial", /*total_tokens*/ 120_000),
                ]),
                incomplete.clone(),
                incomplete,
            ],
        )
        .await;
        let model_provider = provider(&server);
        let test = test_codex()
            .with_model(previous_model)
            .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
            .with_config(move |config| {
                config.model_provider = model_provider;
                config.model_catalog = Some(ModelsResponse {
                    models: vec![
                        model_info_with_context_window(
                            previous_model,
                            /*context_window*/ 273_000,
                        ),
                        model_info_with_context_window(
                            selected_model,
                            /*context_window*/ 125_000,
                        ),
                    ],
                });
                config.model_provider.stream_max_retries = Some(2);
                set_test_compact_prompt(config);
            })
            .build_with_auto_env(&server)
            .await?;
        // A real large history remains installed after failure. Server usage also
        // includes request overhead that the local history estimate does not count.
        test.submit_turn(&"x".repeat(440_000)).await?;
        // A smaller selected model forces compaction with the previous model.
        // An incomplete result must stop both retries and fallback to the selected model.
        test.codex
            .start_or_steer_turn(
                TurnInputRequest::user_input(vec![UserInput::Text {
                    text: "continue with the smaller model".into(),
                    text_elements: Vec::new(),
                }])
                .with_thread_settings(ThreadSettingsOverrides {
                    collaboration_mode: Some(CollaborationMode {
                        mode: ModeKind::Default,
                        settings: Settings {
                            model: selected_model.to_string(),
                            reasoning_effort: None,
                            developer_instructions: None,
                        },
                    }),
                    ..Default::default()
                }),
            )
            .await?;
        let mut errors = Vec::new();
        wait_for_event(&test.codex, |event| {
            match event {
                EventMsg::Error(error) => errors.push(error.message.clone()),
                EventMsg::StreamError(value) => panic!("unexpected compaction retry: {value:?}"),
                EventMsg::RawResponseCompleted(value) => {
                    panic!("incomplete response marked complete: {value:?}")
                }
                _ => {}
            }
            matches!(event, EventMsg::TurnComplete(_))
        })
        .await;
        assert_eq!(errors, vec![expected_error]);
        assert_eq!(
            test.codex
                .token_usage_info()
                .await
                .expect("partial usage")
                .total_token_usage
                .total_tokens,
            if reported_usage.is_null() {
                120_000
            } else {
                270_000
            },
        );
        assert_eq!(
            response_mock
                .requests()
                .iter()
                .map(|request| request.body_json()["model"].clone())
                .collect::<Vec<_>>(),
            vec![json!(previous_model), json!(previous_model)],
        );
        // Failure has not made the original oversized history fit the smaller model.
        // The next turn must attempt compaction again without retaining partial output.
        test.codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
                text: "continue after the failed compaction".into(),
                text_elements: Vec::new(),
            }]))
            .await?;
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::TurnComplete(_))
        })
        .await;
        let requests = response_mock.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].body_json()["model"], json!(previous_model));
        assert!(
            body_contains_text(&requests[2].body_json().to_string(), SUMMARIZATION_PROMPT)
                || !requests[2].inputs_of_type("compaction_trigger").is_empty()
        );
        assert!(!body_contains_text(
            &requests[2].body_json().to_string(),
            "DISCARDED_INCOMPLETE_SUMMARY",
        ));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_compaction_preserves_history_after_restart() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let initial = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("before-tool", "Checking the original state."),
                ev_exec_command_call("original-tool", "echo ORIGINAL_TOOL_RESULT"),
                ev_completed_with_tokens("tool-response", /*total_tokens*/ 1_000),
            ]),
            sse(vec![
                ev_assistant_message("after-tool", FIRST_REPLY),
                ev_completed_with_tokens("initial-response", /*total_tokens*/ 2_000),
            ]),
        ],
    )
    .await;
    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex()
        .with_pre_build_hook(allow_echo_commands)
        .with_config(move |config| {
            config.model_provider = model_provider;
            config.model_provider.stream_max_retries = Some(0);
            set_test_compact_prompt(config);
        });
    let test = builder.build_with_auto_env(&server).await?;
    test.submit_turn("inspect the original state").await?;
    assert_eq!(initial.requests().len(), 2);
    let original_usage = test.codex.token_usage_info().await.expect("original usage");

    let failed_compaction = mount_sse_once(
        &server,
        sse(vec![
            ev_reasoning_item("discarded-reasoning", &["Summarizing"], &[]),
            ev_assistant_message("discarded-summary", "DISCARDED_PARTIAL_SUMMARY"),
        ]),
    )
    .await;
    test.codex.submit(Op::Compact).await?;
    let mut errors = Vec::new();
    wait_for_event(&test.codex, |event| {
        if let EventMsg::Error(error) = event {
            errors.push(error.message.clone());
        }
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert_eq!(
        errors,
        vec!["stream disconnected before completion: stream closed before response.completed"]
    );
    assert_eq!(test.codex.token_usage_info().await, Some(original_usage));

    let original_request = failed_compaction.single_request();
    let original_items = original_request
        .input()
        .into_iter()
        .filter(|item| {
            item["role"] == "assistant"
                || item["type"] == "reasoning"
                || item["call_id"] == "original-tool"
        })
        .collect::<Vec<_>>();
    assert_eq!(original_items.len(), 4);
    assert!(
        original_request
            .function_call_output("original-tool")
            .to_string()
            .contains("ORIGINAL_TOOL_RESULT")
    );

    // A live follow-up and a compaction retry after restart must both see the original evidence.
    let follow_up = mount_sse_once(&server, sse(vec![ev_completed("follow-up")])).await;
    test.submit_text_turn("continue after the failed compaction")
        .await?;
    let model_provider = test.config.model_provider.clone();
    builder = builder.with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
    });
    let resumed = builder.restart_with_auto_env(&server, &test).await?;
    let retry = mount_sse_once(
        &server,
        sse(vec![
            ev_assistant_message("valid-summary", SUMMARY_TEXT),
            ev_completed("successful-compaction"),
        ]),
    )
    .await;
    resumed.codex.submit(Op::Compact).await?;
    assert_compaction_uses_turn_lifecycle_id(&resumed.codex).await;
    for request in [follow_up.single_request(), retry.single_request()] {
        let retained_items = request
            .input()
            .into_iter()
            .filter(|item| {
                item["role"] == "assistant"
                    || item["type"] == "reasoning"
                    || item["call_id"] == "original-tool"
            })
            .collect::<Vec<_>>();
        assert_eq!(retained_items, original_items);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compact_records_durable_and_local_token_usage() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    // Compact run where the API reports zero tokens in usage. Our local
    // estimator should still compute a non-zero context size for the compacted
    // history.
    let sse_compact = sse(vec![
        ev_assistant_message("m1", SUMMARY_TEXT),
        ev_completed_with_tokens("r1", /*total_tokens*/ 0),
    ]);
    mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("initial", FIRST_REPLY),
                ev_completed_with_tokens("initial", /*total_tokens*/ 1_000),
            ]),
            sse_compact,
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
    });
    let test = builder.build_with_auto_env(&server).await.unwrap();
    test.submit_turn("hello").await.unwrap();
    let rollout_path = test.codex.rollout_path().expect("rollout path");
    let codex = test.codex;

    // Trigger manual compact and collect TokenCount events for the compact turn.
    codex.submit(Op::Compact).await.unwrap();
    wait_for_event(&codex, |event| {
        matches!(event, EventMsg::RawResponseCompleted(response) if response.response_id == "r1")
    })
    .await;

    // First TokenCount: from the compact API call (usage.total_tokens = 0).
    let first = wait_for_event_match(&codex, |ev| match ev {
        EventMsg::TokenCount(tc) => tc
            .info
            .as_ref()
            .map(|info| info.last_token_usage.total_tokens),
        _ => None,
    })
    .await;

    // Second TokenCount: from the local post-compaction estimate.
    let last = wait_for_event_match(&codex, |ev| match ev {
        EventMsg::TokenCount(tc) => tc
            .info
            .as_ref()
            .map(|info| info.last_token_usage.total_tokens),
        _ => None,
    })
    .await;

    // Ensure the compact task itself completes.
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    assert_eq!(
        first, 0,
        "expected first TokenCount from compact API usage to be zero"
    );
    assert!(
        last > 0,
        "second TokenCount should reflect a non-zero estimated context size after compaction"
    );
    let rollout_items = super::read_rollout(rollout_path)
        .expect("read rollout")
        .lines()
        .filter_map(|line| codex_rollout::parse_rollout_line(line).ok())
        .map(|line| line.item)
        .collect::<Vec<_>>();
    let records = rollout_items
        .iter()
        .filter_map(|item| match item {
            RolloutItem::TokenUsageRecord(record) => Some(record),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].response_id, "r1");
    assert_eq!(records[1].usage.total_tokens, 0);
    let compacted = rollout_items
        .iter()
        .find_map(|item| match item {
            RolloutItem::Compacted(compacted) => Some(compacted),
            _ => None,
        })
        .expect("compaction checkpoint");
    assert_eq!(
        (
            compacted.compaction_response_id.as_deref(),
            compacted.latest_token_usage_record.as_ref(),
        ),
        (Some("r1"), records.last().copied())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compact_emits_context_compaction_items() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let sse1 = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed("r1"),
    ]);
    let reasoning = ev_reasoning_item("compact-reasoning", &["Summarizing the conversation"], &[]);
    let summary = ev_assistant_message("m2", SUMMARY_TEXT);
    let mut expected_summary = summary["item"].clone();
    expected_summary["internal_chat_message_metadata_passthrough"] =
        json!({ "content_item_kinds": ["unknown"] });
    let mut expected_raw_items = [reasoning["item"].clone(), expected_summary]
        .map(|item| serde_json::from_value::<ResponseItem>(item).unwrap())
        .to_vec();
    let sse2 = sse(vec![reasoning, summary, ev_completed("r2")]);
    mount_sse_sequence(&server, vec![sse1, sse2]).await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
    });
    let test = builder.build_with_auto_env(&server).await.unwrap();
    let codex = &test.codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "manual compact".into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;

    let compact_turn_id = codex.submit(Op::Compact).await.unwrap();
    for item in &mut expected_raw_items {
        item.set_turn_id_if_missing(&compact_turn_id);
    }

    let mut started_item = None;
    let mut completed_item = None;
    let mut legacy_event = false;
    let mut saw_turn_complete = false;
    let mut raw_items = Vec::new();
    let mut raw_items_at_response_completion = None;

    while !saw_turn_complete || started_item.is_none() || completed_item.is_none() || !legacy_event
    {
        let event = codex.next_event().await.unwrap();
        match event.msg {
            EventMsg::ItemStarted(ItemStartedEvent {
                item: TurnItem::ContextCompaction(item),
                ..
            }) => {
                started_item = Some(item);
            }
            EventMsg::ItemCompleted(ItemCompletedEvent {
                item: TurnItem::ContextCompaction(item),
                ..
            }) => {
                completed_item = Some(item);
            }
            EventMsg::ContextCompacted(_) => {
                legacy_event = true;
            }
            EventMsg::TurnComplete(_) => {
                saw_turn_complete = true;
            }
            EventMsg::RawResponseItem(event) => raw_items.push(event.item),
            EventMsg::RawResponseCompleted(_) => {
                raw_items_at_response_completion = Some(raw_items.clone());
            }
            _ => {}
        }
    }

    let started_item = started_item.expect("context compaction item started");
    let completed_item = completed_item.expect("context compaction item completed");
    assert_eq!(started_item.id, completed_item.id);
    assert!(legacy_event);
    // Raw output remains observable before the terminal response notification,
    // independently of when the summary is installed into conversation history.
    assert_eq!(
        raw_items_at_response_completion,
        Some(expected_raw_items.clone())
    );

    let rollout = super::read_rollout(test.codex.rollout_path().expect("rollout path"))
        .expect("read rollout");
    let persisted_output = rollout
        .lines()
        .map(|line| {
            codex_rollout::parse_rollout_line(line)
                .expect("rollout item")
                .item
        })
        .filter_map(|item| match item {
            RolloutItem::ResponseItem(envelope)
                if envelope
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.compaction_output) =>
            {
                Some(envelope.item)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(persisted_output, expected_raw_items);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multiple_auto_compact_per_task_runs_after_token_limit_hit() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let non_openai_provider_name = non_openai_model_provider(&server).name;
    let test = test_codex()
        .with_pre_build_hook(allow_echo_commands)
        .with_config(move |config| {
            config.model_provider.name = non_openai_provider_name;
        })
        .build(&server)
        .await
        .expect("build codex");

    // user message
    let user_message = "create an app";

    // Prepare the mock responses from the model

    // summary texts from model
    let first_summary_text = "The task is to create an app. I started to create a react app.";
    let second_summary_text = "The task is to create an app. I started to create a react app. then I realized that I need to create a node app.";
    let third_summary_text = "The task is to create an app. I started to create a react app. then I realized that I need to create a node app. then I realized that I need to create a python app.";
    // summary texts with prefix
    let prefixed_first_summary = summary_with_prefix(first_summary_text);
    let prefixed_second_summary = summary_with_prefix(second_summary_text);
    let prefixed_third_summary = summary_with_prefix(third_summary_text);
    // token used count after long work
    let token_count_used = 270_000;
    // token used count after compaction
    let token_count_used_after_compaction = 80000;

    // mock responses from the model

    let reasoning_response_1 = ev_reasoning_item("m1", &["I will create a react app"], &[]);
    let encrypted_content_1 = reasoning_response_1["item"]["encrypted_content"]
        .as_str()
        .unwrap();

    // first chunk of work
    let model_reasoning_response_1_sse = sse(vec![
        reasoning_response_1.clone(),
        ev_exec_command_call("r1-shell", "echo make-react"),
        ev_completed_with_tokens("r1", token_count_used),
    ]);

    // first compaction response
    let model_compact_response_1_sse = sse(vec![
        ev_assistant_message("m2", first_summary_text),
        ev_completed_with_tokens("r2", token_count_used_after_compaction),
    ]);

    let reasoning_response_2 = ev_reasoning_item("m3", &["I will create a node app"], &[]);
    let encrypted_content_2 = reasoning_response_2["item"]["encrypted_content"]
        .as_str()
        .unwrap();

    // second chunk of work
    let model_reasoning_response_2_sse = sse(vec![
        reasoning_response_2.clone(),
        ev_exec_command_call("r3-shell", "echo make-node"),
        ev_completed_with_tokens("r3", token_count_used),
    ]);

    // second compaction response
    let model_compact_response_2_sse = sse(vec![
        ev_assistant_message("m4", second_summary_text),
        ev_completed_with_tokens("r4", token_count_used_after_compaction),
    ]);

    let reasoning_response_3 = ev_reasoning_item("m6", &["I will create a python app"], &[]);
    let encrypted_content_3 = reasoning_response_3["item"]["encrypted_content"]
        .as_str()
        .unwrap();

    // third chunk of work
    let model_reasoning_response_3_sse = sse(vec![
        ev_reasoning_item("m6", &["I will create a python app"], &[]),
        ev_exec_command_call("r6-shell", "echo make-python"),
        ev_completed_with_tokens("r6", token_count_used),
    ]);

    // third compaction response
    let model_compact_response_3_sse = sse(vec![
        ev_assistant_message("m7", third_summary_text),
        ev_completed_with_tokens("r7", token_count_used_after_compaction),
    ]);

    // final response
    let model_final_response_sse = sse(vec![
        ev_assistant_message(
            "m8",
            "The task is to create an app. I started to create a react app. then I realized that I need to create a node app. then I realized that I need to create a python app.",
        ),
        ev_completed_with_tokens("r8", token_count_used_after_compaction + 1000),
    ]);

    // mount the mock responses from the model
    let bodies = vec![
        model_reasoning_response_1_sse,
        model_compact_response_1_sse,
        model_reasoning_response_2_sse,
        model_compact_response_2_sse,
        model_reasoning_response_3_sse,
        model_compact_response_3_sse,
        model_final_response_sse,
    ];
    let request_log = mount_sse_sequence(&server, bodies).await;

    // Start the conversation with the user message
    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            user_message,
            test.cwd.path().to_path_buf(),
            test.session_configured.model.clone(),
        ))
        .await
        .expect("submit user input");
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    // collect the requests payloads from the model
    let requests_payloads = request_log.requests();
    let body = requests_payloads[0].body_json();
    let input = body.get("input").and_then(|v| v.as_array()).unwrap();

    fn strip_agents_parts_from_user_message(
        value: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        let content = value
            .get("content")
            .and_then(|content| content.as_array())?;
        let filtered_content = content
            .iter()
            .filter(|item| {
                !item
                    .get("text")
                    .and_then(|text| text.as_str())
                    .is_some_and(|text| text.starts_with("# AGENTS.md instructions"))
            })
            .cloned()
            .collect::<Vec<_>>();
        if filtered_content.is_empty() {
            return None;
        }
        let mut normalized = value.clone();
        normalized["content"] = serde_json::Value::Array(filtered_content);
        Some(normalized)
    }

    fn normalize_inputs(values: &[serde_json::Value]) -> Vec<serde_json::Value> {
        values
            .iter()
            .filter_map(|value| {
                let value = strip_response_item_ids_from_json(value.clone());
                if value
                    .get("type")
                    .and_then(|ty| ty.as_str())
                    .is_some_and(|ty| ty == "function_call_output")
                {
                    return None;
                }
                if response_item_text_starts_with(&value, "<post_compact_recovery>") {
                    return None;
                }
                if response_item_text_starts_with(&value, CONTINUATION_NOTE_PREFIX) {
                    return None;
                }

                // Ignore instruction prefixes since they are not relevant to the history
                // being compacted and can change as bundled prompts evolve.
                let role = value.get("role").and_then(|role| role.as_str());
                if role == Some("developer") {
                    return None;
                }
                if role == Some("user") {
                    return strip_agents_parts_from_user_message(&value);
                }
                Some(value)
            })
            .collect()
    }

    let initial_input = normalize_inputs(input);
    let environment_message = initial_input[0]["content"][0]["text"].as_str().unwrap();

    // Sampling sees the summary and note, while provider compaction retains the original request.
    let compaction_indices = [2, 4, 6];
    let expected_summaries = [
        prefixed_first_summary.as_str(),
        prefixed_second_summary.as_str(),
        prefixed_third_summary.as_str(),
    ];
    for (i, expected_summary) in compaction_indices.into_iter().zip(expected_summaries) {
        let body = requests_payloads.clone()[i].body_json();
        let input = body.get("input").and_then(|v| v.as_array()).unwrap();
        let recovery_indices = input
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                response_item_text_starts_with(item, "<post_compact_recovery>").then_some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            recovery_indices.len(),
            1,
            "request after compaction at index {i} should contain one recovery boundary"
        );
        let summary_index = input
            .iter()
            .position(|item| response_item_text_starts_with(item, expected_summary))
            .expect("request after compaction should include the expected summary");
        let note_index = continuation_note_index(input, DEFAULT_PRE_COMPACT_HANDOFF);
        assert!(summary_index < recovery_indices[0] && recovery_indices[0] < note_index);
    }

    // test 2: the expected requests inputs should be as follows:
    let expected_requests_inputs = json!([
    [
        // 0: first request of the user message.
      {
        "content": [
          {
            "text": environment_message,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": "create an app",
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      }
    ]
    ,
    [
        // 1: first automatic compaction request.
      {
        "content": [
          {
            "text": environment_message,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": "create an app",
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": null,
        "encrypted_content": encrypted_content_1,
        "summary": [
          {
            "text": "I will create a react app",
            "type": "summary_text"
          }
        ],
        "type": "reasoning"
      },
      {
        "arguments": "{\"cmd\":\"echo make-react\"}",
        "call_id": "r1-shell",
        "name": "exec_command",
        "type": "function_call"
      },
      {
        "call_id": "r1-shell",
        "output": "execution error: Io(Os { code: 2, kind: NotFound, message: \"No such file or directory\" })",
        "type": "function_call_output"
      },
      {
        "content": [
          {
            "text": SUMMARIZATION_PROMPT,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      }
    ]
    ,
    [
      // 2: request after first automatic compaction.
      {
        "content": [
          {
            "text": environment_message,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": prefixed_first_summary.clone(),
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      }
    ]
    ,
    [
        // 3: request for second automatic compaction.
      {
        "content": [
          {
            "text": environment_message,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": "create an app",
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": prefixed_first_summary.clone(),
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": null,
        "encrypted_content": encrypted_content_2,
        "summary": [
          {
            "text": "I will create a node app",
            "type": "summary_text"
          }
        ],
        "type": "reasoning"
      },
      {
        "arguments": "{\"cmd\":\"echo make-node\"}",
        "call_id": "r3-shell",
        "name": "exec_command",
        "type": "function_call"
      },
      {
        "call_id": "r3-shell",
        "output": "execution error: Io(Os { code: 2, kind: NotFound, message: \"No such file or directory\" })",
        "type": "function_call_output"
      },
      {
        "content": [
          {
            "text": SUMMARIZATION_PROMPT,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      }
    ]
    ,
    // 4: request after second automatic compaction.
    [
      {
        "content": [
          {
            "text": environment_message,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": prefixed_second_summary.clone(),
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      }
    ]
    ,
    [
      // 5: request for third automatic compaction.
      {
        "content": [
          {
            "text": environment_message,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": "create an app",
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": prefixed_second_summary.clone(),
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": null,
        "encrypted_content": encrypted_content_3,
        "summary": [
          {
            "text": "I will create a python app",
            "type": "summary_text"
          }
        ],
        "type": "reasoning"
      },
      {
        "arguments": "{\"cmd\":\"echo make-python\"}",
        "call_id": "r6-shell",
        "name": "exec_command",
        "type": "function_call"
      },
      {
        "call_id": "r6-shell",
        "output": "execution error: Io(Os { code: 2, kind: NotFound, message: \"No such file or directory\" })",
        "type": "function_call_output"
      },
      {
        "content": [
          {
            "text": SUMMARIZATION_PROMPT,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      }
    ]
    ,
    [
      {
        // 6: request after third automatic compaction.
        "content": [
          {
            "text": environment_message,
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      },
      {
        "content": [
          {
            "text": prefixed_third_summary.clone(),
            "type": "input_text"
          }
        ],
        "role": "user",
        "type": "message"
      }
    ]
    ]);

    for (i, request) in requests_payloads.iter().enumerate() {
        let body = request.body_json();
        let input = body.get("input").and_then(|v| v.as_array()).unwrap();
        if !compaction_indices.contains(&i) {
            assert!(
                input
                    .iter()
                    .all(|item| !response_item_text_starts_with(item, CONTINUATION_NOTE_PREFIX)),
                "initial sampling and provider maintenance must not receive the note"
            );
        }
        let expected_input = expected_requests_inputs[i].as_array().unwrap();
        assert_eq!(normalize_inputs(input), normalize_inputs(expected_input));
    }

    // test 3: the number of requests should be 7
    assert_eq!(requests_payloads.len(), 7);
}

#[test_case(RemoteCompactionSupport::Unsupported; "local")]
#[test_case(RemoteCompactionSupport::V2; "remote_v2")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_during_pre_turn_foreground_compaction_preserves_prompt(
    compaction: RemoteCompactionSupport,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    const MODEL: &str = "gpt-5.5";
    const PROMPT: &str = "FOREGROUND_PENDING_PROMPT";
    let (release, gate) = tokio::sync::oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("seed", FIRST_REPLY),
                ev_completed_with_tokens("seed", /*total_tokens*/ 1_998),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("handoff", "continue after compaction"),
                ev_completed("handoff"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: Some(gate),
            body: match compaction {
                RemoteCompactionSupport::V2 => remote_v2_compaction_response(),
                RemoteCompactionSupport::Unsupported => sse(vec![
                    ev_assistant_message("summary", AUTO_SUMMARY_TEXT),
                    ev_completed("summary"),
                ]),
            },
        }],
    ])
    .await;
    let test = test_codex()
        .with_model(MODEL)
        .with_config(move |config| {
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.model_provider.supports_websockets = false;
            config.model_provider.capabilities = Some(ModelProviderCapabilities {
                remote_compaction: Some(compaction),
                ..Default::default()
            });
            config.model_auto_compact_token_limit = Some(2_000);
            config.features.disable(Feature::AsyncCompaction).unwrap();
            config.features.disable(Feature::TokenBudget).unwrap();
            set_test_compact_prompt(config);
        })
        .build_with_streaming_server(&server)
        .await?;
    test.submit_text_turn("seed").await?;
    let input = |text: &str| {
        TurnInputRequest::user_input(vec![UserInput::Text {
            text: text.to_owned(),
            text_elements: Vec::new(),
        }])
    };
    test.codex.start_or_steer_turn(input(PROMPT)).await?;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.wait_for_request_count(3),
    )
    .await?;
    let requests = server.requests().await;
    assert!(std::str::from_utf8(&requests[1])?.contains("Write a concise continuation note"));
    let foreground = std::str::from_utf8(&requests[2])?;
    match compaction {
        RemoteCompactionSupport::V2 => assert!(foreground.contains("compaction_trigger")),
        RemoteCompactionSupport::Unsupported => {
            assert!(body_contains_text(foreground, SUMMARIZATION_PROMPT))
        }
    }
    assert!(!foreground.contains(PROMPT));
    assert!(matches!(
        test.codex
            .start_or_steer_turn(input("pending steer"))
            .await?,
        codex_core::TurnInputSubmission::Steered { .. }
    ));
    test.codex.submit(Op::Interrupt).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnAborted(_))
    })
    .await;
    drop(release);

    let restart = start_mock_server().await;
    let response = mount_sse_once(&restart, sse(vec![ev_completed("resumed")])).await;
    let resumed = test_codex()
        .with_model(MODEL)
        .restart_with_auto_env(&restart, &test)
        .await?;
    resumed.submit_text_turn("after restart").await?;
    let messages = response.single_request().message_input_texts("user");
    assert_eq!(messages.iter().filter(|text| *text == PROMPT).count(), 1);
    assert!(!messages.iter().any(|text| text == "pending steer"));
    Ok(())
}

// Merge-safety anchor: local and V2 foreground summaries share the handoff capture, not the later live goal history.
#[path = "compact_foreground_goal.rs"]
mod foreground_goal;

// Merge-safety anchor: a completed answer survives refusal of a later local or V2 compaction request under refreshed requirements.
#[test_case(RemoteCompactionSupport::Unsupported; "local")]
#[test_case(RemoteCompactionSupport::V2; "remote_v2")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_turn_compaction_rechecks_review_after_handoff_started(
    compaction: RemoteCompactionSupport,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    const MODEL: &str = "gpt-5.5";
    let (release_handoff, handoff_gate) = tokio::sync::oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("completed-answer", "completed answer"),
                ev_completed_with_tokens("completed-answer", /*total_tokens*/ 10_000),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: Some(handoff_gate),
            body: sse(vec![
                ev_assistant_message("allowed-handoff", "continue after compaction"),
                ev_completed("allowed-handoff"),
            ]),
        }],
    ])
    .await;
    let test = test_codex()
        .with_model(MODEL)
        .with_config(move |config| {
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.model_provider.supports_websockets = false;
            config.model_provider.capabilities = Some(ModelProviderCapabilities {
                remote_compaction: Some(compaction),
                ..Default::default()
            });
            config.model_context_window = Some(10_000);
            config.model_post_turn_compact_threshold_percent = 100;
            config.model_provider.stream_max_retries = Some(0);
            config.features.disable(Feature::AsyncCompaction).unwrap();
            config.features.disable(Feature::TokenBudget).unwrap();
            set_test_compact_prompt(config);
        })
        .build_with_streaming_server(&server)
        .await?;

    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "start before requirements change".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.wait_for_request_count(2),
    )
    .await?;
    let requests = server.requests().await;
    let initial: Value = serde_json::from_slice(&requests[0])?;
    let handoff: Value = serde_json::from_slice(&requests[1])?;
    assert_eq!(initial["model"], MODEL);
    assert_eq!(handoff["model"], MODEL);
    assert!(
        handoff
            .to_string()
            .contains("Write a concise continuation note")
    );

    // The response is still gated: observe the live phase before allowing synthesis to finish.
    let (handoff_item_id, mut started_ids) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut started_ids = Vec::new();
            loop {
                match test.codex.next_event().await.expect("turn event").msg {
                    EventMsg::ItemStarted(ItemStartedEvent {
                        item: TurnItem::ContextCompaction(item),
                        ..
                    }) => started_ids.push(item.id),
                    EventMsg::ContextCompactionProgress {
                        item_id,
                        phase: ContextCompactionPhase::PreparingHandoff,
                    } => break (item_id, started_ids),
                    _ => {}
                }
            }
        })
        .await?;
    if matches!(compaction, RemoteCompactionSupport::V2) {
        assert_eq!(started_ids, [handoff_item_id.clone()]);
    } else {
        assert!(
            started_ids.is_empty(),
            "local start follows handoff synthesis"
        );
    }

    set_live_model_review_requirement(&test, MODEL, true).await?;
    release_handoff.send(()).expect("release admitted handoff");
    let (phases, completed) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut phases = Vec::new();
        loop {
            match test.codex.next_event().await.expect("turn event").msg {
                EventMsg::ItemStarted(ItemStartedEvent {
                    item: TurnItem::ContextCompaction(item),
                    ..
                }) => started_ids.push(item.id),
                EventMsg::ContextCompactionProgress { item_id, phase } => {
                    assert_eq!(item_id, handoff_item_id);
                    phases.push(phase);
                }
                EventMsg::TurnComplete(completed) => break (phases, completed),
                _ => {}
            }
        }
    })
    .await?;
    assert_eq!(started_ids, [handoff_item_id]);
    assert_eq!(phases, [ContextCompactionPhase::Cleared]);
    assert_eq!(
        completed.last_agent_message.as_deref(),
        Some("completed answer")
    );
    assert!(completed.error.is_none());
    assert_eq!(
        server.requests().await.len(),
        2,
        "the later compaction request must not be sent"
    );
    server.shutdown().await;
    Ok(())
}

// Merge-safety anchor: a denied hidden handoff records an unattempted boundary and does not prevent a requestless token-budget rollover.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refreshed_review_denies_handoff_but_preserves_token_budget_recovery() -> Result<()> {
    skip_if_no_network!(Ok(()));

    const MODEL: &str = "gpt-5.5";
    let (release_initial, initial_gate) = tokio::sync::oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: Some(initial_gate),
            body: sse(vec![
                ev_function_call("remaining-call", "get_context_remaining", "{}"),
                ev_completed_with_tokens("before-refresh", /*total_tokens*/ 9_500),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("after-refresh", "continued"),
                ev_completed("after-refresh"),
            ]),
        }],
    ])
    .await;
    let test = test_codex()
        .with_model(MODEL)
        .with_config(|config| {
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.model_provider.supports_websockets = false;
            config.model_context_window = Some(10_000);
            config.token_budget = Some(TokenBudgetConfig {
                reminder_threshold_tokens: Some(16_384),
                reminder_message_template: "Bridge reminder: {n_remaining} tokens remain."
                    .to_string(),
                ..TokenBudgetConfig::default()
            });
            config.features.enable(Feature::TokenBudget).unwrap();
        })
        .build_with_streaming_server(&server)
        .await?;
    let rollout_path = test
        .codex
        .rollout_path()
        .expect("persistent thread rollout");

    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "trigger rollover".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.wait_for_request_count(1),
    )
    .await?;
    let first: Value = serde_json::from_slice(&server.requests().await[0])?;
    assert_eq!(first["model"], MODEL);
    set_live_model_review_requirement(&test, MODEL, true).await?;
    release_initial.send(()).expect("release admitted response");

    let (started, finished, phases, denied) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut started = None;
            let mut finished = None;
            let mut phases = Vec::new();
            loop {
                match test.codex.next_event().await.expect("turn event").msg {
                    EventMsg::ItemStarted(ItemStartedEvent {
                        item: TurnItem::ContextCompaction(item),
                        ..
                    }) => started = Some(item.id),
                    EventMsg::ItemCompleted(ItemCompletedEvent {
                        item: TurnItem::ContextCompaction(item),
                        ..
                    }) => finished = Some(item.id),
                    EventMsg::ContextCompactionProgress { item_id, phase } => {
                        phases.push((item_id, phase));
                    }
                    EventMsg::TurnComplete(completed) => {
                        break (started, finished, phases, completed);
                    }
                    _ => {}
                }
            }
        })
        .await?;
    let started = started.expect("requestless rollover must start");
    assert_eq!(finished.as_deref(), Some(started.as_str()));
    assert_eq!(phases, [(started, ContextCompactionPhase::Installing)]);
    assert!(
        denied
            .error
            .expect("next sampling is refused")
            .message
            .contains("automatic approval review")
    );
    assert_eq!(
        server.requests().await.len(),
        1,
        "denied handoff must send nothing"
    );

    set_live_model_review_requirement(&test, MODEL, false).await?;
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "continue after policy change".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let EventMsg::TurnComplete(completed) = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::TurnComplete(_))
        }),
    )
    .await?
    else {
        unreachable!("predicate guarantees turn completion");
    };
    assert!(completed.error.is_none());
    assert_eq!(completed.last_agent_message.as_deref(), Some("continued"));
    let requests = server.requests().await;
    assert_eq!(requests.len(), 2);
    let continuation: Value = serde_json::from_slice(&requests[1])?;
    assert_eq!(continuation["model"], MODEL);
    assert!(continuation.to_string().contains("<post_compact_recovery>"));
    assert!(!body_contains_text(
        &continuation.to_string(),
        CONTINUATION_NOTE_PREFIX
    ));

    test.codex.shutdown_and_wait().await?;
    let rollout = super::read_rollout(rollout_path)?
        .lines()
        .map(codex_rollout::parse_rollout_line)
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .map(|line| line.item)
        .collect::<Vec<_>>();
    let markers = rollout
        .iter()
        .filter_map(|item| match item {
            RolloutItem::Compacted(compacted) => compacted.post_compact_recovery.as_ref(),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(markers.len(), 1);
    assert_eq!(
        markers[0].handoff_preparation,
        HandoffPreparation::NotAttempted
    );
    let applications = rollout
        .iter()
        .filter_map(|item| match item {
            RolloutItem::PostCompactRecoveryApplied(applied) => Some(applied),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(applications.len(), 1);
    assert_eq!(
        applications[0].boundary_item_id,
        markers[0].boundary_item_id
    );
    assert_eq!(
        applications[0].payload_kind,
        PostCompactRecoveryPayloadKind::RecoveryOnly
    );
    server.shutdown().await;
    Ok(())
}

// Windows CI only: bump to 4 workers to prevent SSE/event starvation and test timeouts.
#[cfg_attr(windows, tokio::test(flavor = "multi_thread", worker_threads = 4))]
#[cfg_attr(not(windows), tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn auto_compact_runs_after_token_limit_hit() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let sse1 = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_tokens("r1", /*total_tokens*/ 70_000),
    ]);

    let sse2 = sse(vec![
        ev_assistant_message("m2", "SECOND_REPLY"),
        ev_completed_with_tokens("r2", /*total_tokens*/ 330_000),
    ]);

    let sse3 = sse(vec![
        ev_assistant_message("m3", AUTO_SUMMARY_TEXT),
        ev_completed_with_tokens("r3", /*total_tokens*/ 200),
    ]);
    let sse4 = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_tokens("r4", /*total_tokens*/ 120),
    ]);
    let prefixed_auto_summary = AUTO_SUMMARY_TEXT;

    let request_log = mount_sse_sequence(&server, vec![sse1, sse2, sse3, sse4]).await;

    let model_provider = non_openai_model_provider(&server);

    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        config.model_auto_compact_token_limit = Some(200_000);
    });
    let codex = builder.build(&server).await.unwrap().codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: FIRST_AUTO_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();

    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: SECOND_AUTO_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();

    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: POST_AUTO_USER_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();

    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let requests = request_log.requests();
    let request_bodies: Vec<String> = requests
        .iter()
        .map(|request| request.body_json().to_string())
        .collect();
    assert_eq!(
        request_bodies.len(),
        4,
        "expected user turns, a compaction request, and the follow-up turn; got {}",
        request_bodies.len()
    );
    let auto_compact_count = request_bodies
        .iter()
        .filter(|body| body_contains_text(body, SUMMARIZATION_PROMPT))
        .count();
    assert_eq!(
        auto_compact_count, 1,
        "expected exactly one auto compact request"
    );
    let auto_compact_index = request_bodies
        .iter()
        .enumerate()
        .find_map(|(idx, body)| body_contains_text(body, SUMMARIZATION_PROMPT).then_some(idx))
        .expect("auto compact request missing");
    assert_eq!(
        auto_compact_index, 2,
        "auto compact should add a third request"
    );

    let follow_up_index = request_bodies
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, body)| {
            (body.contains(POST_AUTO_USER_MSG) && !body_contains_text(body, SUMMARIZATION_PROMPT))
                .then_some(idx)
        })
        .expect("follow-up request missing");
    assert_eq!(follow_up_index, 3, "follow-up request should be last");

    let body_auto = requests[auto_compact_index].body_json();
    let body_follow_up = requests[follow_up_index].body_json();
    let instructions = requests[auto_compact_index].instructions_text();
    let baseline_instructions = requests[0].instructions_text();
    assert_eq!(
        instructions, baseline_instructions,
        "auto compact should keep the standard developer instructions",
    );

    let input_auto = body_auto.get("input").and_then(|v| v.as_array()).unwrap();
    let last_auto = input_auto
        .last()
        .expect("auto compact request should append a user message");
    assert_eq!(
        last_auto.get("type").and_then(|v| v.as_str()),
        Some("message")
    );
    assert_eq!(last_auto.get("role").and_then(|v| v.as_str()), Some("user"));
    let last_text = last_auto
        .get("content")
        .and_then(|v| v.as_array())
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(|text| text.as_str())
        .unwrap_or_default();
    assert_eq!(
        last_text, SUMMARIZATION_PROMPT,
        "auto compact should send the summarization prompt as a user message",
    );

    let input_follow_up = body_follow_up
        .get("input")
        .and_then(|v| v.as_array())
        .unwrap();
    let user_texts: Vec<String> = input_follow_up
        .iter()
        .filter(|item| item.get("type").and_then(|v| v.as_str()) == Some("message"))
        .filter(|item| item.get("role").and_then(|v| v.as_str()) == Some("user"))
        .filter_map(|item| {
            item.get("content")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|entry| entry.get("text"))
                .and_then(|v| v.as_str())
                .map(std::string::ToString::to_string)
        })
        .collect();
    assert!(
        !user_texts
            .iter()
            .any(|text| text == FIRST_AUTO_MSG || text == SECOND_AUTO_MSG)
    );
    continuation_note_index(input_follow_up, DEFAULT_PRE_COMPACT_HANDOFF);
    assert!(
        user_texts.iter().any(|text| text == POST_AUTO_USER_MSG),
        "auto compact follow-up request should include the new user message"
    );
    assert!(
        user_texts
            .iter()
            .any(|text| text.contains(prefixed_auto_summary)),
        "auto compact follow-up request should include the summary message"
    );
}

// Windows CI only: bump to 4 workers to prevent SSE/event starvation and test timeouts.
#[cfg_attr(windows, tokio::test(flavor = "multi_thread", worker_threads = 4))]
#[cfg_attr(not(windows), tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn auto_compact_emits_context_compaction_items() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let sse1 = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_tokens("r1", /*total_tokens*/ 70_000),
    ]);
    let sse2 = sse(vec![
        ev_assistant_message("m2", "SECOND_REPLY"),
        ev_completed_with_tokens("r2", /*total_tokens*/ 330_000),
    ]);
    let sse3 = sse(vec![
        ev_assistant_message("m3", AUTO_SUMMARY_TEXT),
        ev_completed_with_tokens("r3", /*total_tokens*/ 200),
    ]);
    let sse4 = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_tokens("r4", /*total_tokens*/ 120),
    ]);

    mount_sse_sequence(&server, vec![sse1, sse2, sse3, sse4]).await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        config.model_auto_compact_token_limit = Some(200_000);
    });
    let codex = builder.build(&server).await.unwrap().codex;

    let mut started_item = None;
    let mut completed_item = None;
    let mut legacy_event = false;

    for user in [FIRST_AUTO_MSG, SECOND_AUTO_MSG, POST_AUTO_USER_MSG] {
        codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
                text: user.into(),
                text_elements: Vec::new(),
            }]))
            .await
            .unwrap();

        loop {
            let event = codex.next_event().await.unwrap();
            match event.msg {
                EventMsg::ItemStarted(ItemStartedEvent {
                    item: TurnItem::ContextCompaction(item),
                    ..
                }) => {
                    started_item = Some(item);
                }
                EventMsg::ItemCompleted(ItemCompletedEvent {
                    item: TurnItem::ContextCompaction(item),
                    ..
                }) => {
                    completed_item = Some(item);
                }
                EventMsg::ContextCompacted(_) => {
                    legacy_event = true;
                }
                EventMsg::TurnComplete(_) if !event.id.starts_with("auto-compact-") => {
                    break;
                }
                _ => {}
            }
        }
    }

    let started_item = started_item.expect("context compaction item started");
    let completed_item = completed_item.expect("context compaction item completed");
    assert_eq!(started_item.id, completed_item.id);
    assert!(legacy_event);
}

// Windows CI only: bump to 4 workers to prevent SSE/event starvation and test timeouts.
#[cfg_attr(windows, tokio::test(flavor = "multi_thread", worker_threads = 4))]
#[cfg_attr(not(windows), tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn auto_compact_starts_after_turn_started() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let sse1 = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_tokens("r1", /*total_tokens*/ 70_000),
    ]);
    let sse2 = sse(vec![
        ev_assistant_message("m2", "SECOND_REPLY"),
        ev_completed_with_tokens("r2", /*total_tokens*/ 330_000),
    ]);
    let sse3 = sse(vec![
        ev_assistant_message("m3", AUTO_SUMMARY_TEXT),
        ev_completed_with_tokens("r3", /*total_tokens*/ 200),
    ]);
    let sse4 = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_tokens("r4", /*total_tokens*/ 120),
    ]);

    mount_sse_sequence(&server, vec![sse1, sse2, sse3, sse4]).await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        config.model_auto_compact_token_limit = Some(200_000);
    });
    let codex = builder.build(&server).await.unwrap().codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: FIRST_AUTO_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: SECOND_AUTO_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: POST_AUTO_USER_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();

    let first = wait_for_event_match(&codex, |ev| match ev {
        EventMsg::TurnStarted(_) => Some("turn"),
        EventMsg::ItemStarted(ItemStartedEvent {
            item: TurnItem::ContextCompaction(_),
            ..
        }) => Some("compaction"),
        _ => None,
    })
    .await;
    assert_eq!(first, "turn", "compaction started before turn started");

    wait_for_event(&codex, |ev| {
        matches!(
            ev,
            EventMsg::ItemStarted(ItemStartedEvent {
                item: TurnItem::ContextCompaction(_),
                ..
            })
        )
    })
    .await;

    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_runs_after_resume_when_token_usage_is_over_limit() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let limit = 200_000;
    let over_limit_tokens = 250_000;
    let remote_summary = REMOTE_V2_SUMMARY;

    let mut builder = test_codex().with_config(move |config| {
        set_test_compact_prompt(config);
        config.model_auto_compact_token_limit = Some(limit);
    });
    let initial = builder.build(&server).await.unwrap();

    // A single over-limit completion should not auto-compact until the next user message.
    let initial_response = mount_sse_once(
        &server,
        sse(vec![
            ev_assistant_message("m1", FIRST_REPLY),
            ev_completed_with_tokens("r1", over_limit_tokens),
        ]),
    )
    .await;
    initial.submit_turn("OVER_LIMIT_TURN").await.unwrap();

    let initial_requests = initial_response.requests();
    assert_eq!(initial_requests.len(), 1);
    assert!(
        initial_requests[0]
            .inputs_of_type("compaction_trigger")
            .is_empty(),
        "remote compaction should not run before the next user message"
    );

    let mut resume_builder = test_codex().with_config(move |config| {
        set_test_compact_prompt(config);
        config.model_auto_compact_token_limit = Some(limit);
    });
    let resumed = resume_builder.restart(&server, &initial).await.unwrap();

    let follow_up_user = "AFTER_RESUME_USER";
    let compact_turn = remote_v2_compaction_response();
    let sse_follow_up = sse(vec![
        ev_assistant_message("m2", FINAL_REPLY),
        ev_completed("r2"),
    ]);
    let response_mock = mount_sse_sequence(&server, vec![compact_turn, sse_follow_up]).await;

    resumed
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            follow_up_user,
            resumed.cwd.path().to_path_buf(),
            resumed.session_configured.model.clone(),
        ))
        .await
        .unwrap();

    wait_for_event(&resumed.codex, |event| {
        matches!(event, EventMsg::ContextCompacted(_))
    })
    .await;
    wait_for_event(&resumed.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let requests = response_mock.requests();
    assert_eq!(
        requests.len(),
        2,
        "remote compaction should run once after resume before sampling"
    );
    assert_eq!(
        requests[0].path(),
        "/v1/responses",
        "remote compaction should use the responses endpoint"
    );
    assert_eq!(requests[0].inputs_of_type("compaction_trigger").len(), 1);
    let follow_up_body = requests[1].body_json().to_string();
    assert!(follow_up_body.contains(follow_up_user));
    assert!(follow_up_body.contains(remote_summary));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_runs_on_switch_to_smaller_context_model() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "gpt-5.4";
    let next_model = "gpt-5.2";

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_context_window(previous_model, /*context_window*/ 273_000),
                model_info_with_context_window(next_model, /*context_window*/ 125_000),
            ],
        },
    )
    .await;

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 120_000),
            ]),
            sse(vec![
                ev_assistant_message("m2", "PRE_SAMPLING_SUMMARY"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ]),
            sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.update_plan_enabled = true;
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let test = builder.build(&server).await.expect("build test codex");

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            test.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            test.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit second user turn");
    assert_compaction_uses_turn_lifecycle_id(&test.codex).await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests.len(),
        3,
        "expected user, compact, and follow-up requests"
    );
    assert_pre_sampling_switch_compaction_requests(
        &requests[0].body_json(),
        &requests[1].body_json(),
        &requests[2].body_json(),
        previous_model,
        next_model,
    );

    insta::assert_snapshot!(
        "pre_sampling_model_switch_compaction_shapes",
        format_labeled_requests_snapshot(
            "Pre-sampling compaction on model switch to a smaller context window: current behavior compacts using prior-turn history only (incoming user message excluded), and the follow-up request carries compacted history plus the new user message.",
            &[
                ("Initial Request (Previous Model)", &requests[0]),
                ("Pre-sampling Compaction Request", &requests[1]),
                (
                    "Post-Compaction Follow-up Request (Next Model)",
                    &requests[2]
                ),
            ]
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_runs_when_comp_hash_changes() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "gpt-5.4";
    let next_model = "gpt-5.2";

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_optional_comp_hash(previous_model, Some("hash-a")),
                model_info_with_optional_comp_hash(next_model, Some("hash-b")),
            ],
        },
    )
    .await;

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 100),
            ]),
            sse(vec![
                ev_assistant_message("m2", "COMP_HASH_SUMMARY"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ]),
            sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            config.model_auto_compact_token_limit = Some(30_000);
            set_test_compact_prompt(config);
        });
    let test = builder.build(&server).await.expect("build test codex");

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            test.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch".repeat(12_000),
            test.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit second user turn");
    assert_compaction_uses_turn_lifecycle_id(&test.codex).await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests.len(),
        3,
        "a comp-hash change should compact before sampling the next turn"
    );
    assert_pre_sampling_switch_compaction_requests(
        &requests[0].body_json(),
        &requests[1].body_json(),
        &requests[2].body_json(),
        previous_model,
        next_model,
    );
}

// Merge-safety anchor: protected historical models cannot summarize, but metadata-only and replacement-model rollovers stay usable.
#[test_case(true, false, false, true; "hash change refuses previous model")]
#[test_case(false, true, false, true; "downshift refuses previous model")]
#[test_case(false, false, false, false; "metadata only does not refuse")]
#[test_case(true, false, true, false; "token budget uses replacement")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previous_model_compaction_respects_current_review_requirements(
    hash_changed: bool,
    downshift: bool,
    token_budget: bool,
    expect_refusal: bool,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let previous_model = "gpt-5.4";
    let next_model = "gpt-5.2";
    let mut responses = vec![sse(vec![
        ev_assistant_message("m1", "before switch"),
        ev_completed_with_tokens("r1", if downshift { 130_000 } else { 100 }),
    ])];
    if !expect_refusal {
        responses.push(sse(vec![
            ev_assistant_message("m2", "after switch"),
            ev_completed("r2"),
        ]));
    }
    let request_log = mount_sse_sequence(&server, responses).await;

    let model_provider = non_openai_model_provider(&server);
    let initial = test_codex()
        .with_model(previous_model)
        .with_model_info_override(previous_model, |model| {
            model.context_window = Some(273_000);
            model.max_context_window = Some(273_000);
            model.comp_hash = Some("hash-a".to_string());
        })
        .with_config(move |config| {
            config.model_provider = model_provider;
            config.model_auto_compact_token_limit = Some(200_000);
            set_test_compact_prompt(config);
        })
        .build(&server)
        .await?;
    initial.submit_text_turn("before switch").await?;

    let model_provider = non_openai_model_provider(&server);
    let resumed = test_codex()
        .with_cloud_config_bundle(
            CloudConfigBundleFixture::loader_with_enterprise_requirement(
                "[auto_review]\nrequired_on_models = [\"gpt-5.4\"]\n",
            ),
        )
        .with_model(previous_model)
        .with_model_info_override(previous_model, |model| {
            model.context_window = Some(273_000);
            model.max_context_window = Some(273_000);
            model.comp_hash = Some("hash-a".to_string());
        })
        .with_model_info_override(next_model, move |model| {
            let context_window = if downshift { 125_000 } else { 273_000 };
            model.context_window = Some(context_window);
            model.max_context_window = Some(context_window);
            model.comp_hash = Some(if hash_changed { "hash-b" } else { "hash-a" }.to_string());
        })
        .with_config(move |config| {
            config.model_provider = model_provider;
            config.model_auto_compact_token_limit = Some(200_000);
            set_test_compact_prompt(config);
            if token_budget {
                config.features.enable(Feature::TokenBudget).unwrap();
            } else {
                config.features.disable(Feature::TokenBudget).unwrap();
            }
        })
        .restart(&server, &initial)
        .await?;

    resumed
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            resumed.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await?;
    let (errors, compact_started, completed) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut errors = Vec::new();
            let mut compact_started = false;
            loop {
                let event = resumed.codex.next_event().await.expect("turn event");
                match event.msg {
                    EventMsg::Error(error) => errors.push(error),
                    EventMsg::ItemStarted(ItemStartedEvent {
                        item: TurnItem::ContextCompaction(_),
                        ..
                    }) => compact_started = true,
                    EventMsg::TurnComplete(completed) => {
                        break (errors, compact_started, completed);
                    }
                    _ => {}
                }
            }
        })
        .await?;
    if expect_refusal {
        assert_eq!(errors.len(), 1);
        assert!(errors[0].message.contains(previous_model));
        assert!(errors[0].message.contains("automatic approval review"));
        assert!(errors[0].message.contains("unavailable"));
        assert!(!compact_started);
        assert_eq!(request_log.requests().len(), 1);
    } else {
        assert!(errors.is_empty(), "unexpected turn errors: {errors:?}");
        assert!(completed.error.is_none());
        assert_eq!(compact_started, token_budget);
        assert_eq!(request_log.requests().len(), 2);
        let requests = responses::received_responses_requests(&server).await;
        assert_eq!(requests[0].body_json()["model"], previous_model);
        for request in &requests[1..] {
            assert_eq!(request.body_json()["model"], next_model);
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previous_model_compaction_resolves_selected_settings() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed("r1"),
            ]),
            sse(vec![
                ev_assistant_message("m2", "COMPACTION_SUMMARY"),
                ev_completed("r2"),
            ]),
            responses::sse_completed("r3"),
        ],
    )
    .await;
    let model_provider = non_openai_model_provider(&server);
    let test = test_codex()
        .with_model_info_override("gpt-5.4", |model| {
            model.comp_hash = Some("hash-a".to_string());
            model.default_reasoning_summary = ReasoningSummary::Detailed;
            model.service_tiers = vec![ModelServiceTier {
                id: ServiceTier::Fast.request_value().to_string(),
                name: "Fast".to_string(),
                description: "Priority processing".to_string(),
            }];
        })
        .with_model_info_override("gpt-5.2", |model| {
            model.comp_hash = Some("hash-b".to_string());
            model.default_reasoning_summary = ReasoningSummary::Auto;
            model.service_tiers.clear();
        })
        .with_model("gpt-5.4")
        .with_config(move |config| {
            config.model_provider = model_provider;
            config.model_reasoning_summary = None;
            config.service_tier = Some(ServiceTier::Fast.request_value().to_string());
            config
                .features
                .enable(Feature::FastMode)
                .expect("enable FastMode");
            set_test_compact_prompt(config);
        })
        .build_with_auto_env(&server)
        .await?;
    test.submit_text_turn("before switch").await?;
    test.codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "after switch".to_string(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                model: Some("gpt-5.2".to_string()),
                ..Default::default()
            }),
        )
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    // The retained priority selection is filtered out for B, restored for
    // compaction on A, and still omitted from the following B request.
    let actual = request_log
        .requests()
        .iter()
        .map(|request| {
            let body = request.body_json();
            json!([
                body["model"],
                body["reasoning"]["summary"],
                body["service_tier"]
            ])
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            json!(["gpt-5.4", "detailed", "priority"]),
            json!(["gpt-5.4", "detailed", "priority"]),
            json!(["gpt-5.2", "auto", null]),
        ]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_falls_back_from_retired_previous_model_after_rename() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let retired_model = "gpt-5.5";
    let previous_model_family = "gpt-5.5";
    let renamed_model = "gpt-5.6";
    let mut previous_model_info = model_info_with_optional_comp_hash("gpt-5.4", Some("hash-a"));
    previous_model_info.slug = previous_model_family.to_string();
    let mut renamed_model_info = model_info_with_optional_comp_hash("gpt-5.4", Some("hash-b"));
    renamed_model_info.slug = renamed_model.to_string();

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![previous_model_info, renamed_model_info],
        },
    )
    .await;

    let request_log = mount_response_sequence(
        &server,
        vec![
            sse_response(sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 100),
            ])),
            invalid_request_response(format!(
                "The '{retired_model}' model is not supported when using Codex with a ChatGPT account."
            )),
            sse_response(sse(vec![
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "compaction",
                        "encrypted_content": "RETIRED_MODEL_SUMMARY",
                    }
                }),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ])),
            sse_response(sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ])),
        ],
    )
    .await;

    let model_provider = openai_model_provider(&server);
    let mut initial_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(retired_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let initial = initial_builder
        .build(&server)
        .await
        .expect("build initial test codex");
    let home = initial.home.clone();
    let rollout_path = initial
        .session_configured
        .rollout_path
        .clone()
        .expect("rollout path");

    initial
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            initial.cwd.path().to_path_buf(),
            retired_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    initial
        .codex
        .submit(Op::Shutdown)
        .await
        .expect("shutdown initial session");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;

    let model_provider = openai_model_provider(&server);
    let mut resumed_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(retired_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let resumed = resumed_builder
        .resume(&server, home, rollout_path)
        .await
        .expect("resume codex");

    resumed
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            resumed.cwd.path().to_path_buf(),
            renamed_model.to_string(),
        ))
        .await
        .expect("submit renamed-model turn");
    assert_compaction_uses_turn_lifecycle_id(&resumed.codex).await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests.len(),
        4,
        "the renamed-model turn should retry compaction and then sample"
    );
    assert_eq!(
        requests[0].body_json()["model"].as_str(),
        Some(retired_model)
    );
    assert_eq!(
        requests[1].body_json()["model"].as_str(),
        Some(retired_model)
    );
    assert_eq!(
        requests[2].body_json()["model"].as_str(),
        Some(renamed_model)
    );
    assert_eq!(
        requests[3].body_json()["model"].as_str(),
        Some(renamed_model)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_falls_back_when_previous_model_is_not_found() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let retired_model = "gpt-5.5";
    let previous_model_family = "gpt-5.5";
    let renamed_model = "gpt-5.6";
    let mut previous_model_info = model_info_with_optional_comp_hash("gpt-5.4", Some("hash-a"));
    previous_model_info.slug = previous_model_family.to_string();
    let mut renamed_model_info = model_info_with_optional_comp_hash("gpt-5.4", Some("hash-b"));
    renamed_model_info.slug = renamed_model.to_string();

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![previous_model_info, renamed_model_info],
        },
    )
    .await;

    let request_log = mount_response_sequence(
        &server,
        vec![
            sse_response(sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 100),
            ])),
            model_not_found_response(retired_model),
            sse_response(sse(vec![
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "compaction",
                        "encrypted_content": "RETIRED_MODEL_SUMMARY",
                    }
                }),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ])),
            sse_response(sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ])),
        ],
    )
    .await;

    let model_provider = openai_model_provider(&server);
    let mut initial_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(retired_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let initial = initial_builder
        .build(&server)
        .await
        .expect("build initial test codex");
    let home = initial.home.clone();
    let rollout_path = initial
        .session_configured
        .rollout_path
        .clone()
        .expect("rollout path");

    initial
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            initial.cwd.path().to_path_buf(),
            retired_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    initial
        .codex
        .submit(Op::Shutdown)
        .await
        .expect("shutdown initial session");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;

    let mut model_provider = openai_model_provider(&server);
    model_provider.stream_max_retries = Some(0);
    let mut resumed_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(retired_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let resumed = resumed_builder
        .resume(&server, home, rollout_path)
        .await
        .expect("resume codex");

    resumed
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            resumed.cwd.path().to_path_buf(),
            renamed_model.to_string(),
        ))
        .await
        .expect("submit renamed-model turn");
    assert_compaction_uses_turn_lifecycle_id(&resumed.codex).await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests.len(),
        4,
        "the renamed-model turn should retry compaction and then sample"
    );
    assert_eq!(
        requests[0].body_json()["model"].as_str(),
        Some(retired_model)
    );
    assert_eq!(
        requests[1].body_json()["model"].as_str(),
        Some(retired_model)
    );
    assert_eq!(
        requests[2].body_json()["model"].as_str(),
        Some(renamed_model)
    );
    assert_eq!(
        requests[3].body_json()["model"].as_str(),
        Some(renamed_model)
    );
}

#[test_case::test_case("openai"; "built in provider")]
#[test_case::test_case("local"; "cloud agent provider alias")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_falls_back_after_previous_model_invalid_request_on_downshift(
    provider_id: &'static str,
) {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let retired_model = "gpt-5.6";
    let previous_model_family = "gpt-5.6";
    let next_model = "gpt-5.5";
    let mut previous_model_info =
        model_info_with_context_window("gpt-5.4", /*context_window*/ 273_000);
    previous_model_info.slug = previous_model_family.to_string();
    previous_model_info.use_responses_lite = true;
    let mut next_model_info =
        model_info_with_context_window("gpt-5.4", /*context_window*/ 125_000);
    next_model_info.slug = next_model.to_string();
    next_model_info.use_responses_lite = false;

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![previous_model_info, next_model_info],
        },
    )
    .await;

    let request_log = mount_response_sequence(
        &server,
        vec![
            sse_response(sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 120_000),
            ])),
            invalid_request_response("previous-model compaction was rejected"),
            sse_response(sse(vec![
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "compaction",
                        "encrypted_content": "DOWNSHIFT_SUMMARY",
                    }
                }),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ])),
            sse_response(sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ])),
        ],
    )
    .await;

    let model_provider = openai_model_provider(&server);
    let mut builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(retired_model)
        .with_config(move |config| {
            config.model_provider_id = provider_id.to_owned();
            config.model_provider = model_provider;
            config.tool_registry.turn_metadata_includes_tool_info = true;
            set_test_compact_prompt(config);
        });
    let test = builder
        .build_with_auto_env(&server)
        .await
        .expect("build test codex");

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            test.cwd.path().to_path_buf(),
            retired_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            test.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit smaller-model turn");
    assert_compaction_uses_turn_lifecycle_id(&test.codex).await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests.len(),
        4,
        "the smaller-model turn should retry compaction and then sample"
    );
    assert_eq!(
        requests[0].body_json()["model"].as_str(),
        Some(retired_model)
    );
    assert_eq!(
        requests[1].body_json()["model"].as_str(),
        Some(retired_model)
    );
    assert_eq!(requests[2].body_json()["model"].as_str(), Some(next_model));
    assert_eq!(requests[3].body_json()["model"].as_str(), Some(next_model));

    // Preparing the non-Lite fallback must not clear the previous model's inventory
    // before its compaction attempt is sent.
    let [first_metadata, compact_metadata] = [&requests[0], &requests[1]].map(|request| {
        serde_json::from_str::<Value>(
            request.body_json()["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .expect("request should include turn metadata"),
        )
        .expect("turn metadata should be valid JSON")
    });
    let inventory = first_metadata["tool_namespaces_info"]
        .as_object()
        .expect("Responses Lite request should include tool inventory");
    assert!(!inventory.is_empty());
    assert_eq!(
        compact_metadata["tool_namespaces_info"],
        first_metadata["tool_namespaces_info"],
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_falls_back_after_previous_model_stream_retries_are_exhausted() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "gpt-5.4";
    let selected_model = "gpt-5.2";
    let _models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_context_window(previous_model, /*context_window*/ 273_000),
                model_info_with_context_window(selected_model, /*context_window*/ 125_000),
            ],
        },
    )
    .await;

    let compaction_failure = sse_failed(
        "compact-failure",
        "server_error",
        "previous-model compaction failed",
    );
    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 120_000),
            ]),
            compaction_failure.clone(),
            compaction_failure.clone(),
            compaction_failure,
            remote_v2_compaction_response(),
            sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let mut model_provider = openai_model_provider(&server);
    model_provider.stream_max_retries = Some(2);
    let mut builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let test = builder.build(&server).await.expect("build test codex");

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            test.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            test.cwd.path().to_path_buf(),
            selected_model.to_string(),
        ))
        .await
        .expect("submit selected-model turn");
    assert_compaction_uses_turn_lifecycle_id(&test.codex).await;

    let actual_models = request_log
        .requests()
        .iter()
        .map(|request| {
            request.body_json()["model"]
                .as_str()
                .expect("request model")
                .to_string()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual_models,
        vec![
            previous_model, // Initial turn.
            previous_model, // Compaction attempt.
            previous_model, // First retry.
            previous_model, // Second retry.
            selected_model, // Fallback compaction.
            selected_model, // Turn sampling.
        ]
    );
}

/// Both compaction models keep the configured retry budget when the server supplies advice,
/// including the selected model's final attempt.
#[test_case::test_case(2, false; "selected_model_recovers")]
#[test_case::test_case(3, false; "selected_model_exhausts_retries")]
#[test_case::test_case(3, true; "websocket_cooldown_expires_during_compaction")]
#[tokio::test]
async fn pre_sampling_compact_advised_errors_fall_back_then_retry_on_selected_model(
    selected_model_failures: usize,
    expire_websocket_cooldown: bool,
) {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "gpt-5.4";
    let selected_model = "gpt-5.2";
    let _models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_context_window(previous_model, /*context_window*/ 273_000),
                model_info_with_context_window(selected_model, /*context_window*/ 125_000),
            ],
        },
    )
    .await;
    let overload = wiremock::ResponseTemplate::new(/*s*/ 503)
        .insert_header("Retry-After", "0")
        .set_body_json(json!({ "error": { "code": "server_is_overloaded" } }));
    let mut responses = vec![
        sse_response(sse(vec![
            ev_assistant_message("m1", "before switch"),
            ev_completed_with_tokens("r1", /*total_tokens*/ 120_000),
        ])),
        overload.clone(), // Old model: initial attempt and two retries.
        overload.clone(),
        overload.clone(),
    ];
    if expire_websocket_cooldown {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/v1/responses"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .mount(&server)
            .await;
        responses[1] = overload.clone().insert_header("Retry-After", "30");
    }
    responses.extend(vec![overload; selected_model_failures]);
    if selected_model_failures < 3 {
        responses.extend([
            sse_response(remote_v2_compaction_response()),
            sse_response(sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ])),
        ]);
    }
    let request_log = mount_response_sequence(&server, responses).await;
    let mut model_provider = openai_model_provider(&server);
    model_provider.supports_websockets = expire_websocket_cooldown;
    model_provider.request_max_retries = Some(0);
    model_provider.stream_max_retries = Some(2);
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        })
        .build_with_auto_env(&server)
        .await
        .expect("build codex");
    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            test.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit first turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            test.cwd.path().to_path_buf(),
            selected_model.to_string(),
        ))
        .await
        .expect("submit selected-model turn");
    if expire_websocket_cooldown {
        // Hold the first old-model HTTP retry until the original fallback has expired.
        let overload_details = Some(CodexErr::ServerOverloaded.to_string());
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::StreamError(error) if error.additional_details == overload_details)
        })
        .await;
        assert_eq!(request_log.requests().len(), 2);
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_mins(5)).await;
        tokio::time::resume();
    }
    if selected_model_failures < 3 {
        assert_compaction_uses_turn_lifecycle_id(&test.codex).await;
    } else {
        let mut errors = Vec::new();
        loop {
            match wait_for_event(&test.codex, |_| true).await {
                EventMsg::Error(error) => errors.push(error.codex_error_info),
                EventMsg::TurnComplete(event) => {
                    assert_eq!(
                        event.error.and_then(|error| error.codex_error_info),
                        Some(CodexErrorInfo::ServerOverloaded)
                    );
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(errors, vec![Some(CodexErrorInfo::ServerOverloaded)]);
    }
    let actual_models = request_log
        .requests()
        .iter()
        .map(|request| {
            request.body_json()["model"]
                .as_str()
                .expect("request model")
                .to_string()
        })
        .collect::<Vec<_>>();
    let mut expected_models = vec![
        previous_model, // First turn.
        previous_model, // Old-model compaction attempt and retries.
        previous_model,
        previous_model,
        selected_model, // Selected-model compaction attempt and retries.
        selected_model,
        selected_model,
    ];
    if selected_model_failures < 3 {
        expected_models.push(selected_model); // Sampling after compaction succeeds.
    }
    assert_eq!(actual_models, expected_models);
    if expire_websocket_cooldown {
        let requests = server.received_requests().await.unwrap();
        let methods: Vec<_> = requests
            .iter()
            .filter(|req| req.url.path().ends_with("/responses"))
            .map(|req| req.method.as_str())
            .collect();
        // Only prewarm and the first turn upgrade. HTTP covers that turn, the hidden
        // handoff and three attempts on each model within the same compaction.
        assert_eq!(methods[..4], ["GET"; 4]);
        assert_eq!(methods[4..], ["POST"; 8]);
    }
}

#[test_case::test_case("invalid", false, 1, 0; "invalid_request")]
// Merge-safety anchor: overload without server advice retains the fork's local backoff retry.
#[test_case::test_case("server_is_overloaded", false, 1, 1; "overload_local_backoff")]
#[test_case::test_case("server_is_overloaded", true, 1, 1; "overload_advice")]
#[test_case::test_case("server_is_overloaded", true, 0, 0; "advice_respects_zero_cap")]
#[test_case::test_case("policy_capacity_unavailable", false, 1, 0; "capacity_without_advice")]
#[test_case::test_case("policy_capacity_unavailable", true, 1, 1; "capacity_with_advice")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_local_compaction_uses_typed_retry_policy(
    code: &str,
    advised: bool,
    retry_limit: u64,
    retries: usize,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let mut failure = if code == "invalid" {
        invalid_request_response("invalid compact input")
    } else {
        wiremock::ResponseTemplate::new(503).set_body_json(json!({ "error": { "code": code } }))
    };
    if advised {
        failure = failure.insert_header("Retry-After", "0");
    }
    let requests = mount_response_sequence(&server, vec![failure; retries + 1]).await;
    let mut provider = local_compaction_provider(&server);
    provider.request_max_retries = Some(0);
    provider.stream_max_retries = Some(retry_limit);
    let test = test_codex()
        .with_config(move |config| config.model_provider = provider)
        .build_with_auto_env(&server)
        .await?;

    test.codex.submit(Op::Compact).await?;
    let mut reconnects = Vec::new();
    let mut errors = Vec::new();
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::StreamError(error) => reconnects.push(error.message),
            EventMsg::Error(error) => errors.push(error.codex_error_info),
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }
    let error = match code {
        "invalid" => CodexErrorInfo::Other,
        "server_is_overloaded" => CodexErrorInfo::ServerOverloaded,
        _ => CodexErrorInfo::PolicyCapacityUnavailable,
    };
    assert_eq!(errors, vec![Some(error)]);
    assert_eq!(reconnects.len(), retries);
    assert_eq!(requests.requests().len(), retries + 1);
    Ok(())
}

#[tokio::test]
async fn foreground_remote_compaction_retries_websocket_after_cooldown() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", FIRST_REPLY),
                ev_completed("r1"),
            ]),
            remote_v2_compaction_response(),
        ],
    )
    .await;
    let mut provider = openai_model_provider(&server);
    provider.supports_websockets = true;
    provider.request_max_retries = Some(0);
    provider.stream_max_retries = Some(0);
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model("gpt-5.4")
        .with_config(move |config| config.model_provider = provider)
        .build_with_auto_env(&server)
        .await?;
    test.submit_turn("before compaction").await?;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_mins(5)).await;
    tokio::time::resume();
    test.codex.submit(Op::Compact).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let requests = server.received_requests().await.unwrap();
    let methods: Vec<_> = requests
        .iter()
        .filter(|req| req.url.path().ends_with("/responses"))
        .map(|req| req.method.as_str())
        .collect();
    // The hidden handoff stays on HTTP; only the foreground compact can retry the upgrade.
    assert_eq!(methods, ["GET", "GET", "POST", "POST", "GET", "POST"]);
    assert_eq!(
        responses.requests()[1].input().last(),
        Some(&json!({"type": "compaction_trigger"}))
    );
    Ok(())
}

/// Manual compaction keeps the configured retry limit even when the server supplies advice.
#[test_case::test_case(0; "no_retries")]
#[test_case::test_case(2; "two_retries")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_remote_compact_advice_respects_retry_limit(max_retries: u64) {
    skip_if_no_network!();

    let server = start_mock_server().await;
    let overload = wiremock::ResponseTemplate::new(/*s*/ 503)
        .insert_header("Retry-After", "0")
        .set_body_json(json!({ "error": { "code": "server_is_overloaded" } }));
    let request_log =
        mount_response_sequence(&server, vec![overload; (max_retries + 1) as usize]).await;
    let mut model_provider = openai_model_provider(&server);
    model_provider.request_max_retries = Some(0);
    model_provider.stream_max_retries = Some(max_retries);
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model("gpt-5.4")
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        })
        .build_with_auto_env(&server)
        .await
        .expect("build codex");

    test.codex.submit(Op::Compact).await.expect("run /compact");
    let mut errors = Vec::new();
    let mut reconnect_messages = Vec::new();
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => errors.push(error.codex_error_info),
            EventMsg::StreamError(error) => reconnect_messages.push(error.message),
            EventMsg::TurnComplete(event) => {
                assert_eq!(
                    event.error.and_then(|error| error.codex_error_info),
                    Some(CodexErrorInfo::ServerOverloaded)
                );
                break;
            }
            _ => {}
        }
    }
    assert_eq!(errors, vec![Some(CodexErrorInfo::ServerOverloaded)]);
    assert_eq!(
        reconnect_messages,
        (1..=max_retries)
            .map(|retry| format!("Reconnecting... {retry}/{max_retries}"))
            .collect::<Vec<_>>()
    );
    let models = request_log
        .requests()
        .iter()
        .map(|request| {
            request.body_json()["model"]
                .as_str()
                .expect("request model")
                .to_string()
        })
        .collect::<Vec<_>>();
    assert_eq!(models, vec!["gpt-5.4"; (max_retries + 1) as usize]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_keeps_unknown_previous_model_for_api_key_auth_and_custom_provider() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "custom/gpt-5.5";
    let previous_model_family = "gpt-5.5";
    let next_model = "gpt-5.6";
    let mut previous_model_info = model_info_with_optional_comp_hash("gpt-5.4", Some("hash-a"));
    previous_model_info.slug = previous_model_family.to_string();
    let mut next_model_info = model_info_with_optional_comp_hash("gpt-5.4", Some("hash-b"));
    next_model_info.slug = next_model.to_string();

    let model_catalog = ModelsResponse {
        models: vec![previous_model_info, next_model_info],
    };

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 100),
            ]),
            sse(vec![
                ev_assistant_message("m2", "CUSTOM_MODEL_SUMMARY"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ]),
            sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex()
        .with_auth(CodexAuth::from_api_key("Test API Key"))
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            config.model_catalog = Some(model_catalog);
            set_test_compact_prompt(config);
        });
    let test = builder.build(&server).await.expect("build test codex");

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            test.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            test.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit next-model turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let requests = request_log.requests();
    assert_eq!(requests.len(), 3);
    assert_pre_sampling_switch_compaction_requests(
        &requests[0].body_json(),
        &requests[1].body_json(),
        &requests[2].body_json(),
        previous_model,
        next_model,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_skips_when_either_comp_hash_is_missing() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let model_without_hash = "gpt-5.4";
    let model_with_hash = "gpt-5.5";
    let next_model_without_hash = "gpt-5.2";

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_optional_comp_hash(model_without_hash, /*comp_hash*/ None),
                model_info_with_optional_comp_hash(model_with_hash, Some("hash-a")),
                model_info_with_optional_comp_hash(
                    next_model_without_hash,
                    /*comp_hash*/ None,
                ),
            ],
        },
    )
    .await;

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before hash"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 100),
            ]),
            sse(vec![
                ev_assistant_message("m2", "hash introduced"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 100),
            ]),
            sse(vec![
                ev_assistant_message("m3", "hash removed"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(model_without_hash)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let test = builder.build(&server).await.expect("build test codex");

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before hash",
            test.cwd.path().to_path_buf(),
            model_without_hash.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "hash introduced",
            test.cwd.path().to_path_buf(),
            model_with_hash.to_string(),
        ))
        .await
        .expect("submit second user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "hash removed",
            test.cwd.path().to_path_buf(),
            next_model_without_hash.to_string(),
        ))
        .await
        .expect("submit third user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests
            .iter()
            .map(|request| request.body_json()["model"].as_str().map(str::to_string))
            .collect::<Vec<_>>(),
        vec![
            Some(model_without_hash.to_string()),
            Some(model_with_hash.to_string()),
            Some(next_model_without_hash.to_string()),
        ]
    );
    assert!(requests.iter().all(|request| {
        !body_contains_text(&request.body_json().to_string(), SUMMARIZATION_PROMPT)
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn body_after_prefix_model_switch_budget_compacts_with_next_model() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "gpt-5.4";
    let next_model = "gpt-5.2";

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_context_window(previous_model, /*context_window*/ 273_000),
                model_info_with_context_window(next_model, /*context_window*/ 125_000),
            ],
        },
    )
    .await;

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before switch"),
                ev_completed_with_usage("r1", /*input_tokens*/ 100, /*output_tokens*/ 50),
            ]),
            sse(vec![
                ev_assistant_message("m2", "BODY_BUDGET_SUMMARY"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ]),
            sse(vec![
                ev_assistant_message("m3", "after switch"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
            let _ = config.features.enable(Feature::RemoteModels);
            config.model_auto_compact_token_limit = Some(20);
            config.model_auto_compact_token_limit_scope =
                AutoCompactTokenLimitScope::BodyAfterPrefix;
        });
    let test = builder.build(&server).await.expect("build test codex");

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before switch",
            test.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after switch",
            test.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit second user turn");
    assert_compaction_uses_turn_lifecycle_id(&test.codex).await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests.len(),
        3,
        "expected user, compact, and follow-up requests"
    );
    assert_eq!(
        requests[0].body_json()["model"].as_str(),
        Some(previous_model)
    );
    assert_eq!(requests[1].body_json()["model"].as_str(), Some(next_model));
    assert_eq!(requests[2].body_json()["model"].as_str(), Some(next_model));
    assert!(
        body_contains_text(&requests[1].body_json().to_string(), SUMMARIZATION_PROMPT),
        "body-budget compaction request should include summarization prompt"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_runs_after_resume_and_switch_to_smaller_model() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "gpt-5.4";
    let next_model = "gpt-5.2";

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_context_window(previous_model, /*context_window*/ 273_000),
                model_info_with_context_window(next_model, /*context_window*/ 125_000),
            ],
        },
    )
    .await;

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before resume"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 120_000),
            ]),
            sse(vec![
                ev_assistant_message("m2", "PRE_SAMPLING_SUMMARY"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ]),
            sse(vec![
                ev_assistant_message("m3", "after resume"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut initial_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let initial = initial_builder
        .build(&server)
        .await
        .expect("build initial test codex");
    let home = initial.home.clone();
    let rollout_path = initial
        .session_configured
        .rollout_path
        .clone()
        .expect("rollout path");

    initial
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before resume",
            initial.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit pre-resume turn");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    initial
        .codex
        .submit(Op::Shutdown)
        .await
        .expect("shutdown initial session");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut resumed_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let resumed = resumed_builder
        .resume(&server, home, rollout_path)
        .await
        .expect("resume codex");

    resumed
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after resume",
            resumed.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit resumed user turn");
    assert_compaction_uses_turn_lifecycle_id(&resumed.codex).await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests.len(),
        3,
        "expected user, compact, and follow-up requests"
    );
    assert_pre_sampling_switch_compaction_requests(
        &requests[0].body_json(),
        &requests[1].body_json(),
        &requests[2].body_json(),
        previous_model,
        next_model,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_recovers_comp_hash_after_resume() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "gpt-5.4";
    let next_model = "gpt-5.2";

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_optional_comp_hash(previous_model, Some("hash-a")),
                model_info_with_optional_comp_hash(next_model, Some("hash-b")),
            ],
        },
    )
    .await;

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before resume"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 100),
            ]),
            sse(vec![
                ev_assistant_message("m2", "RESUMED_COMP_HASH_SUMMARY"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 10),
            ]),
            sse(vec![
                ev_assistant_message("m3", "after resume"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut initial_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let initial = initial_builder
        .build(&server)
        .await
        .expect("build initial test codex");
    let home = initial.home.clone();
    let rollout_path = initial
        .session_configured
        .rollout_path
        .clone()
        .expect("rollout path");

    initial
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before resume",
            initial.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit pre-resume turn");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    initial
        .codex
        .submit(Op::Shutdown)
        .await
        .expect("shutdown initial session");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;

    let rollout = fs::read_to_string(&rollout_path).expect("read rollout");
    let persisted_comp_hash = rollout
        .lines()
        .filter_map(|line| codex_rollout::parse_rollout_line(line).ok())
        .find_map(|line| match line.item {
            RolloutItem::TurnContext(context) => context.comp_hash,
            _ => None,
        });
    assert_eq!(persisted_comp_hash.as_deref(), Some("hash-a"));

    let model_provider = non_openai_model_provider(&server);
    let mut resumed_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let resumed = resumed_builder
        .resume(&server, home, rollout_path)
        .await
        .expect("resume codex");

    resumed
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after resume",
            resumed.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit resumed user turn");
    assert_compaction_uses_turn_lifecycle_id(&resumed.codex).await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests.len(),
        3,
        "the resumed turn should compact using the comp hash recovered from rollout"
    );
    assert_pre_sampling_switch_compaction_requests(
        &requests[0].body_json(),
        &requests[1].body_json(),
        &requests[2].body_json(),
        previous_model,
        next_model,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_sampling_compact_skips_missing_comp_hash_after_resume() {
    skip_if_no_network!();

    let server = MockServer::start().await;
    let previous_model = "gpt-5.4";
    let next_model = "gpt-5.2";

    let models_mock = mount_models_once(
        &server,
        ModelsResponse {
            models: vec![
                model_info_with_optional_comp_hash(previous_model, /*comp_hash*/ None),
                model_info_with_optional_comp_hash(next_model, Some("hash-b")),
            ],
        },
    )
    .await;

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "before resume"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 100),
            ]),
            sse(vec![
                ev_assistant_message("m2", "after resume"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let mut initial_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let initial = initial_builder
        .build(&server)
        .await
        .expect("build initial test codex");
    let home = initial.home.clone();
    let rollout_path = initial
        .session_configured
        .rollout_path
        .clone()
        .expect("rollout path");

    initial
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "before resume",
            initial.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit pre-resume turn");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    initial
        .codex
        .submit(Op::Shutdown)
        .await
        .expect("shutdown initial session");
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;

    let rollout = fs::read_to_string(&rollout_path).expect("read rollout");
    let persisted_turn_context = rollout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["type"] == "turn_context")
        .expect("persisted turn context");
    assert!(persisted_turn_context["payload"].get("comp_hash").is_none());

    let model_provider = non_openai_model_provider(&server);
    let mut resumed_builder = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model(previous_model)
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        });
    let resumed = resumed_builder
        .resume(&server, home, rollout_path)
        .await
        .expect("resume codex");

    resumed
        .codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "after resume",
            resumed.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit resumed user turn");
    wait_for_event(&resumed.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let requests = request_log.requests();
    assert_eq!(models_mock.requests().len(), 1);
    assert_eq!(
        requests
            .iter()
            .map(|request| request.body_json()["model"].as_str().map(str::to_string))
            .collect::<Vec<_>>(),
        vec![
            Some(previous_model.to_string()),
            Some(next_model.to_string()),
        ]
    );
    assert!(requests.iter().all(|request| {
        !body_contains_text(&request.body_json().to_string(), SUMMARIZATION_PROMPT)
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_persists_rollout_entries() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let sse1 = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_tokens("r1", /*total_tokens*/ 70_000),
    ]);

    let sse2 = sse(vec![
        ev_assistant_message("m2", "SECOND_REPLY"),
        ev_completed_with_tokens("r2", /*total_tokens*/ 330_000),
    ]);

    let auto_summary_payload = auto_summary(AUTO_SUMMARY_TEXT);
    let sse3 = sse(vec![
        ev_assistant_message("m3", &auto_summary_payload),
        ev_completed_with_tokens("r3", /*total_tokens*/ 200),
    ]);
    let sse4 = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_tokens("r4", /*total_tokens*/ 120),
    ]);

    let first_matcher = |req: &wiremock::Request| {
        let body = std::str::from_utf8(&req.body).unwrap_or("");
        body.contains(FIRST_AUTO_MSG)
            && !body.contains(SECOND_AUTO_MSG)
            && !body_contains_text(body, SUMMARIZATION_PROMPT)
    };
    mount_sse_once_match(&server, first_matcher, sse1).await;

    let second_matcher = |req: &wiremock::Request| {
        let body = std::str::from_utf8(&req.body).unwrap_or("");
        body.contains(SECOND_AUTO_MSG)
            && body.contains(FIRST_AUTO_MSG)
            && !body_contains_text(body, SUMMARIZATION_PROMPT)
    };
    mount_sse_once_match(&server, second_matcher, sse2).await;

    let third_matcher = |req: &wiremock::Request| {
        let body = std::str::from_utf8(&req.body).unwrap_or("");
        body_contains_text(body, SUMMARIZATION_PROMPT)
    };
    mount_sse_once_match(&server, third_matcher, sse3).await;

    let fourth_matcher = |req: &wiremock::Request| {
        let body = std::str::from_utf8(&req.body).unwrap_or("");
        body.contains(POST_AUTO_USER_MSG) && !body_contains_text(body, SUMMARIZATION_PROMPT)
    };
    mount_sse_once_match(&server, fourth_matcher, sse4).await;

    let model_provider = non_openai_model_provider(&server);

    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        config.model_auto_compact_token_limit = Some(200_000);
    });
    let test = builder.build(&server).await.unwrap();
    let codex = test.codex.clone();
    let session_configured = test.session_configured;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: FIRST_AUTO_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: SECOND_AUTO_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: POST_AUTO_USER_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let expected_settings = codex.thread_settings_snapshot().await;
    codex.submit(Op::Shutdown).await.unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::ShutdownComplete)).await;

    let rollout_path = session_configured.rollout_path.expect("rollout path");
    let text = super::read_rollout(&rollout_path).expect("failed to read rollout file");

    let mut turn_context_count = 0usize;
    let mut saw_compaction = false;
    let mut checkpoint = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = codex_rollout::parse_rollout_line(trimmed) else {
            continue;
        };
        match entry.item {
            RolloutItem::TurnContext(_) => {
                turn_context_count += 1;
            }
            RolloutItem::Compacted(_) => saw_compaction = true,
            RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(applied))
                if saw_compaction && checkpoint.is_none() =>
            {
                checkpoint = Some((applied.thread_id, applied.thread_settings));
            }
            _ => {}
        }
    }

    assert_eq!(
        turn_context_count, 3,
        "rollout should contain one TurnContext entry per real user turn"
    );
    assert_eq!(
        checkpoint,
        Some((Some(session_configured.thread_id), expected_settings))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compact_retries_after_context_window_error() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let user_turn = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed("r1"),
    ]);
    let compact_failed = sse_failed(
        "resp-fail",
        "context_length_exceeded",
        CONTEXT_LIMIT_MESSAGE,
    );
    let compact_succeeds = sse(vec![
        ev_assistant_message("m2", SUMMARY_TEXT),
        ev_completed("r2"),
    ]);

    let request_log = mount_sse_sequence(
        &server,
        vec![
            user_turn.clone(),
            compact_failed.clone(),
            compact_succeeds.clone(),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);

    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        config.model_auto_compact_token_limit = Some(200_000);
    });
    let codex = builder.build(&server).await.unwrap().codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "first turn".into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex.submit(Op::Compact).await.unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        3,
        "expected user turn and two compact attempts"
    );

    let compact_attempt = requests[1].body_json();
    let retry_attempt = requests[2].body_json();

    let compact_input = compact_attempt["input"]
        .as_array()
        .expect("compact attempt missing input array");
    let retry_input = retry_attempt["input"]
        .as_array()
        .expect("retry attempt missing input array");
    let compact_contains_prompt =
        body_contains_text(&compact_attempt.to_string(), SUMMARIZATION_PROMPT);
    let retry_contains_prompt =
        body_contains_text(&retry_attempt.to_string(), SUMMARIZATION_PROMPT);
    assert_eq!(
        compact_contains_prompt, retry_contains_prompt,
        "compact attempts should consistently include or omit the summarization prompt"
    );
    assert_eq!(
        retry_input.len(),
        compact_input.len().saturating_sub(1),
        "retry should drop exactly one history item (before {} vs after {})",
        compact_input.len(),
        retry_input.len()
    );
    assert_eq!(compact_input.first(), retry_input.first());
    if let (Some(first_before), Some(first_after)) = (compact_input.get(1), retry_input.get(1)) {
        assert_ne!(
            first_before, first_after,
            "retry should drop the oldest conversation item"
        );
    } else {
        panic!("expected non-empty compact inputs");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// TODO(ccunningham): Re-enable after the follow-up compaction behavior PR lands.
// Current main behavior around non-context manual /compact failures is known-incorrect.
#[ignore = "behavior change covered in follow-up compaction PR"]
async fn manual_compact_non_context_failure_retries_then_emits_task_error() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let user_turn = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed("r1"),
    ]);
    let compact_failed_1 = sse_failed(
        "resp-fail-1",
        "server_error",
        "temporary compact failure one",
    );
    let compact_failed_2 = sse_failed(
        "resp-fail-2",
        "server_error",
        "temporary compact failure two",
    );

    mount_sse_sequence(&server, vec![user_turn, compact_failed_1, compact_failed_2]).await;

    let mut model_provider = non_openai_model_provider(&server);
    model_provider.stream_max_retries = Some(1);

    let codex = test_codex()
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
            config.model_auto_compact_token_limit = Some(200_000);
        })
        .build(&server)
        .await
        .expect("build codex")
        .codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "first turn".into(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("submit user input");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex.submit(Op::Compact).await.expect("trigger compact");

    let reconnect_message = wait_for_event_match(&codex, |event| match event {
        EventMsg::StreamError(stream_error) => Some(stream_error.message.clone()),
        _ => None,
    })
    .await;
    assert!(
        reconnect_message.contains("Reconnecting... 1/1"),
        "expected reconnect stream error message, got {reconnect_message}"
    );

    let task_error_message = wait_for_event_match(&codex, |event| match event {
        EventMsg::Error(err) => Some(err.message.clone()),
        _ => None,
    })
    .await;
    assert!(
        task_error_message.contains("Error running local compact task"),
        "expected local compact task error prefix, got {task_error_message}"
    );
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compact_twice_replaces_the_window_note() {
    skip_if_no_network!();

    let first_user_message = "first manual turn";
    let second_user_message = "second manual turn";
    let final_user_message = "post compact follow-up";
    let first_summary = "FIRST_MANUAL_SUMMARY";
    let second_summary = "SECOND_MANUAL_SUMMARY";
    let expected_second_summary = summary_with_prefix(second_summary);

    let server = start_mock_server().await;
    let first_note = "FIRST_WINDOW_NOTE";
    let second_note = "SECOND_WINDOW_NOTE";
    responses::mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("note1", first_note),
            ev_completed("note1"),
        ]),
    )
    .await;

    let first_turn = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed("r1"),
    ]);
    let first_compact_summary = auto_summary(first_summary);
    let first_compact = sse(vec![
        ev_assistant_message("m2", &first_compact_summary),
        ev_completed("r2"),
    ]);
    let second_turn = sse(vec![
        ev_assistant_message("m3", SECOND_LARGE_REPLY),
        ev_completed("r3"),
    ]);
    let second_compact_summary = auto_summary(second_summary);
    let second_compact = sse(vec![
        ev_assistant_message("m4", &second_compact_summary),
        ev_completed("r4"),
    ]);
    let final_turn = sse(vec![
        ev_assistant_message("m5", FINAL_REPLY),
        ev_completed("r5"),
    ]);

    let responses_mock = mount_sse_sequence(
        &server,
        vec![
            first_turn,
            first_compact,
            second_turn,
            second_compact,
            final_turn,
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);

    let mut builder = test_codex().with_config(move |config| {
        config.update_plan_enabled = true;
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
    });
    let codex = builder.build(&server).await.unwrap().codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: first_user_message.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex.submit(Op::Compact).await.unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: second_user_message.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let second_handoff = responses::mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("note2", second_note),
            ev_completed("note2"),
        ]),
    )
    .await;
    codex.submit(Op::Compact).await.unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: final_user_message.into(),
            text_elements: Vec::new(),
        }]))
        .await
        .unwrap();
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let requests = responses_mock.requests();
    assert_eq!(
        requests.len(),
        5,
        "expected exactly 5 requests (user turn, compact, user turn, compact, final turn)"
    );
    let contains_user_text = |request: &core_test_support::responses::ResponsesRequest,
                              expected: &str| {
        request
            .message_input_texts("user")
            .iter()
            .any(|text| text == expected)
    };

    assert!(
        contains_user_text(&requests[0], first_user_message),
        "first turn request missing first user message"
    );
    assert!(
        !contains_user_text(&requests[0], SUMMARIZATION_PROMPT),
        "first turn request should not include summarization prompt"
    );

    assert!(
        contains_user_text(&requests[1], first_user_message),
        "first compact request should include history before compaction"
    );
    let compact_metadata: Value = serde_json::from_str(
        &requests[1]
            .header("x-codex-turn-metadata")
            .expect("local compact request should include turn metadata"),
    )
    .expect("local compact turn metadata should be valid json");
    assert_eq!(
        compact_metadata["request_kind"].as_str(),
        Some("compaction")
    );
    assert_eq!(
        compact_metadata["window_id"].as_str(),
        requests[1].header("x-codex-window-id").as_deref()
    );
    assert_eq!(
        compact_metadata["compaction"],
        json!({
            "trigger": "manual",
            "reason": "user_requested",
            "implementation": "responses",
            "phase": "standalone_turn",
            "strategy": "memento",
        })
    );

    assert!(
        contains_user_text(&requests[2], second_user_message),
        "second turn request missing second user message"
    );
    let next_turn_metadata: Value = serde_json::from_str(
        &requests[2]
            .header("x-codex-turn-metadata")
            .expect("next regular request should include turn metadata"),
    )
    .expect("next regular turn metadata should be valid json");
    assert_eq!(
        next_turn_metadata["request_kind"].as_str(),
        Some("turn"),
        "regular requests after compaction should remain turn requests"
    );
    assert_eq!(
        next_turn_metadata["window_id"].as_str(),
        requests[2].header("x-codex-window-id").as_deref()
    );
    assert_ne!(
        compact_metadata["window_id"], next_turn_metadata["window_id"],
        "the next request should use the new compacted context window"
    );
    assert!(
        next_turn_metadata.get("compaction").is_none(),
        "regular requests after compaction should not be marked as compact requests"
    );
    assert!(!contains_user_text(&requests[2], first_user_message));
    continuation_note_index(&requests[2].input(), first_note);
    let synthesis = second_handoff.single_request();
    continuation_note_index(&synthesis.input(), first_note);
    assert!(!contains_user_text(&synthesis, first_user_message));
    assert!(contains_user_text(&synthesis, second_user_message));
    assert!(
        !synthesis
            .body_json()
            .to_string()
            .contains("<post_compact_recovery>")
    );
    assert!(contains_user_text(&requests[3], first_user_message));
    assert!(!requests[3].body_json().to_string().contains(first_note));

    assert!(
        contains_user_text(&requests[3], second_user_message),
        "second compact request should include latest history"
    );

    insta::assert_snapshot!(
        "manual_compact_with_history_shapes",
        format_history_snapshot(
            "Manual /compact with prior user history compacts existing history and the follow-up turn includes the compact summary plus new user message.",
            &requests
        )
    );

    let first_compact_has_prompt = contains_user_text(&requests[1], SUMMARIZATION_PROMPT);
    let second_compact_has_prompt = contains_user_text(&requests[3], SUMMARIZATION_PROMPT);
    assert_eq!(
        first_compact_has_prompt, second_compact_has_prompt,
        "compact requests should consistently include or omit the summarization prompt"
    );

    let first_request_user_texts = requests[0].message_input_texts("user");
    let first_turn_user_index = first_request_user_texts
        .len()
        .checked_sub(1)
        .expect("first turn request missing user messages");
    assert_eq!(
        first_request_user_texts[first_turn_user_index], first_user_message,
        "first turn request should end with the submitted user message"
    );
    let initial_seeded_user_prefix = &first_request_user_texts[..first_turn_user_index];

    let final_request = requests.last().expect("final turn request missing");
    let final_request_input = final_request.input();
    let note_index = continuation_note_index(&final_request_input, second_note);
    assert!(!final_request.body_json().to_string().contains(first_note));
    let recovery_indices = final_request_input
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            response_item_text_starts_with(item, "<post_compact_recovery>").then_some(index)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        recovery_indices.len(),
        1,
        "final request should contain exactly one recovery boundary"
    );
    let summary_index = final_request_input
        .iter()
        .position(|item| response_item_text_starts_with(item, &expected_second_summary))
        .expect("final request should include the second compact summary");
    let final_user_index = final_request_input
        .iter()
        .position(|item| response_item_text_starts_with(item, final_user_message))
        .expect("final request should include the submitted user message");
    assert!(
        summary_index < recovery_indices[0]
            && recovery_indices[0] < note_index
            && note_index < final_user_index,
        "expected summary, developer recovery, window note and fresh user input in order"
    );

    let final_request_user_texts = final_request.message_input_texts("user");
    assert!(
        !initial_seeded_user_prefix.is_empty(),
        "first turn should include seeded user prefix before the submitted user message"
    );
    let (final_request_last_user_text, final_request_before_last_user) = final_request_user_texts
        .split_last()
        .expect("final turn request missing user messages");
    assert_eq!(
        final_request_last_user_text, final_user_message,
        "final turn request should end with the submitted user message"
    );
    let mut expected_history = initial_seeded_user_prefix.to_vec();
    expected_history.push(expected_second_summary);
    expected_history.push(
        final_request_input[note_index]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string(),
    );
    assert_eq!(final_request_before_last_user, expected_history.as_slice());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_allows_multiple_attempts_when_interleaved_with_other_turn_events() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let sse1 = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_tokens("r1", /*total_tokens*/ 500),
    ]);
    let first_summary_payload = auto_summary(FIRST_AUTO_SUMMARY);
    let sse2 = sse(vec![
        ev_assistant_message("m2", &first_summary_payload),
        ev_completed_with_tokens("r2", /*total_tokens*/ 50),
    ]);
    let sse3 = sse(vec![
        ev_function_call(DUMMY_CALL_ID, DUMMY_FUNCTION_NAME, "{}"),
        ev_completed_with_tokens("r3", /*total_tokens*/ 150),
    ]);
    let sse4 = sse(vec![
        ev_assistant_message("m4", SECOND_LARGE_REPLY),
        ev_completed_with_tokens("r4", /*total_tokens*/ 450),
    ]);
    let second_summary_payload = auto_summary(SECOND_AUTO_SUMMARY);
    let sse5 = sse(vec![
        ev_assistant_message("m5", &second_summary_payload),
        ev_completed_with_tokens("r5", /*total_tokens*/ 60),
    ]);
    let sse6 = sse(vec![
        ev_assistant_message("m6", FINAL_REPLY),
        ev_completed_with_tokens("r6", /*total_tokens*/ 120),
    ]);
    let follow_up_user = "FOLLOW_UP_AUTO_COMPACT";
    let final_user = "FINAL_AUTO_COMPACT";

    let request_log = mount_sse_sequence(&server, vec![sse1, sse2, sse3, sse4, sse5, sse6]).await;

    let model_provider = non_openai_model_provider(&server);

    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        // Leave enough headroom for per-item request metadata before the second compaction.
        config.model_auto_compact_token_limit = Some(300);
    });
    let codex = builder.build(&server).await.unwrap().codex;

    let mut auto_compact_lifecycle_events = Vec::new();
    for user in [MULTI_AUTO_MSG, follow_up_user, final_user] {
        codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
                text: user.into(),
                text_elements: Vec::new(),
            }]))
            .await
            .unwrap();

        loop {
            let event = codex.next_event().await.unwrap();
            if event.id.starts_with("auto-compact-")
                && matches!(
                    event.msg,
                    EventMsg::TurnStarted(_) | EventMsg::TurnComplete(_)
                )
            {
                auto_compact_lifecycle_events.push(event);
                continue;
            }
            if let EventMsg::TurnComplete(_) = &event.msg
                && !event.id.starts_with("auto-compact-")
            {
                break;
            }
        }
    }

    assert!(
        auto_compact_lifecycle_events.is_empty(),
        "auto compact should not emit task lifecycle events"
    );

    let request_bodies: Vec<String> = request_log
        .requests()
        .into_iter()
        .map(|request| request.body_json().to_string())
        .collect();
    assert_eq!(
        request_bodies.len(),
        6,
        "expected six requests including two auto compactions"
    );
    assert!(
        request_bodies[0].contains(MULTI_AUTO_MSG),
        "first request should contain the user input"
    );
    assert!(
        body_contains_text(&request_bodies[1], SUMMARIZATION_PROMPT),
        "first auto compact request should include the summarization prompt"
    );
    assert!(
        request_bodies[3].contains(&format!("unsupported call: {DUMMY_FUNCTION_NAME}")),
        "function call output should be sent before the second auto compact"
    );
    assert!(
        body_contains_text(&request_bodies[4], SUMMARIZATION_PROMPT),
        "second auto compact request should include the summarization prompt"
    );
}

// Merge-safety anchor: compaction persists frozen Default-mode turn settings separately from later live settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paginated_compaction_cold_resume_from_bounded_suffix() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_function_call(
                    DUMMY_CALL_ID,
                    "request_user_input",
                    &json!({"questions": [{
                        "id": "next", "header": "Next", "question": "Continue?",
                        "options": [
                            {"label": "Yes", "description": "Continue."},
                            {"label": "No", "description": "Stop."}
                        ]
                    }]})
                    .to_string(),
                ),
                ev_completed_with_tokens("before-compact", /*total_tokens*/ 96),
            ]),
            sse(vec![
                ev_assistant_message("summary", &auto_summary(AUTO_SUMMARY_TEXT)),
                ev_completed_with_tokens("compact", /*total_tokens*/ 10),
            ]),
            sse(vec![
                ev_assistant_message("continued", "continued"),
                ev_completed_with_tokens("continued", /*total_tokens*/ 10),
            ]),
            sse(vec![ev_completed_with_tokens(
                "resumed", /*total_tokens*/ 10,
            )]),
        ],
    )
    .await;
    let provider = non_openai_model_provider(&server);
    let test = test_codex()
        .with_model_info_override("gpt-5.4", |model| {
            model.multi_agent_version = Some(codex_protocol::protocol::MultiAgentVersion::V2);
        })
        .with_config(move |config| {
            config
                .features
                .enable(Feature::DefaultModeRequestUserInput)
                .expect("enable request_user_input in Default mode");
            config
                .features
                .disable(Feature::MultiAgentV2)
                .expect("disable override");
            config.agents_enabled = true;
            config.model_provider = provider;
            config.include_environment_context = false;
            set_test_compact_prompt(config);
            config.model_context_window = Some(100);
            config.model_auto_compact_token_limit = Some(90);
        })
        .build_with_auto_env(&server)
        .await?;
    let frozen_collaboration_mode = CollaborationMode {
        mode: ModeKind::Default,
        settings: Settings {
            model: test.session_configured.model.clone(),
            reasoning_effort: Some(ReasoningEffort::Low),
            developer_instructions: Some("Preserve the compaction's current instructions.".into()),
        },
    };
    core_test_support::submit_thread_settings(
        &test.codex,
        ThreadSettingsOverrides {
            collaboration_mode: Some(frozen_collaboration_mode.clone()),
            ..Default::default()
        },
    )
    .await?;
    let frozen_settings = test.codex.thread_settings_snapshot().await;
    assert_eq!(frozen_settings.reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(frozen_settings.model, test.session_configured.model);
    assert_eq!(
        frozen_settings.collaboration_mode,
        frozen_collaboration_mode
    );
    let codex_core::TurnInputSubmission::Started { turn_id, .. } = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: FUNCTION_CALL_LIMIT_MSG.into(),
            text_elements: Vec::new(),
        }]))
        .await?
    else {
        panic!("initial turn did not start");
    };
    // Change settings while the turn is blocked, before compaction checkpoints its lineage.
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::RequestUserInput(_))
    })
    .await;
    core_test_support::submit_thread_settings(
        &test.codex,
        ThreadSettingsOverrides {
            effort: Some(Some(ReasoningEffort::High)),
            ..Default::default()
        },
    )
    .await?;
    let updated_settings = test.codex.thread_settings_snapshot().await;
    let mut expected_updated_settings = frozen_settings.clone();
    expected_updated_settings.reasoning_effort = Some(ReasoningEffort::High);
    expected_updated_settings
        .collaboration_mode
        .settings
        .reasoning_effort = Some(ReasoningEffort::High);
    assert_eq!(updated_settings, expected_updated_settings);
    test.codex.checkpoint_thread_settings().await?;
    test.codex
        .submit(Op::UserInputAnswer {
            id: turn_id.clone(),
            response: RequestUserInputResponse {
                answers: [(
                    "next".into(),
                    RequestUserInputAnswer {
                        answers: vec!["Yes".into()],
                    },
                )]
                .into(),
            },
        })
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let path = test.codex.rollout_path().expect("rollout path");
    test.codex.shutdown_and_wait().await?;
    test.thread_manager
        .remove_thread(&test.session_configured.thread_id)
        .await;

    let context = test
        .thread_store
        .load_latest_model_context(codex_thread_store::LoadThreadHistoryParams {
            thread_id: test.session_configured.thread_id,
            include_archived: false,
        })
        .await?;
    let [
        RolloutItem::SessionMeta(meta),
        RolloutItem::Compacted(compacted),
        RolloutItem::WorldState(_),
        RolloutItem::TurnContext(saved_turn),
        RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(saved_settings)),
        ..,
    ] = context.items.as_slice()
    else {
        panic!("bounded resume should include the compaction and its companion records");
    };
    assert_eq!(meta.meta.multi_agent_version, None);
    assert!(compacted.resume_metadata.is_some());
    assert_eq!(saved_turn.turn_id.as_deref(), Some(turn_id.as_str()));
    assert_eq!(saved_turn.model, frozen_settings.model);
    assert_eq!(saved_turn.effort, Some(ReasoningEffort::Low));
    assert_eq!(
        saved_turn.collaboration_mode.as_ref(),
        Some(&frozen_collaboration_mode)
    );
    assert_eq!(
        saved_settings.thread_id,
        Some(test.session_configured.thread_id)
    );
    assert_eq!(saved_settings.thread_settings, updated_settings);
    assert!(compacted.replacement_history.is_some());

    let auth_manager = codex_core::test_support::auth_manager_from_auth_with_home(
        CodexAuth::from_api_key("test"),
        test.config.codex_home.to_path_buf(),
    );
    let resume_model = test.config.model.clone().expect("resume model");
    let resume_effort = test.config.model_reasoning_effort.clone();
    let mut expected_resume_settings = updated_settings.clone();
    expected_resume_settings.model = resume_model.clone();
    expected_resume_settings.reasoning_effort = resume_effort.clone();
    expected_resume_settings.collaboration_mode.settings.model = resume_model;
    expected_resume_settings
        .collaboration_mode
        .settings
        .reasoning_effort = resume_effort;
    let resumed = test
        .thread_manager
        .resume_thread_with_history(
            test.config.clone(),
            codex_history::InitialHistory::Resumed(codex_history::ResumedHistory {
                history_revision: None,
                conversation_id: context.thread_id,
                history: Arc::new(context.items),
                rollout_path: Some(path),
            }),
            auth_manager,
            /*parent_trace*/ None,
            codex_protocol::mcp::ClientMcpExtensions::default(),
        )
        .await?;
    assert_eq!(
        resumed.thread.thread_settings_snapshot().await,
        expected_resume_settings
    );
    assert_eq!(
        resumed.thread.multi_agent_version(),
        Some(codex_protocol::protocol::MultiAgentVersion::V2)
    );
    let submission = resumed
        .thread
        .continue_turn_if_idle(
            TurnInputRequest::new(codex_core::TurnInput::ResponseItem(
                core_test_support::responses::user_message_item("continue after cold resume"),
            )),
            turn_id,
        )
        .await?;
    assert!(matches!(
        submission,
        codex_core::TurnInputSubmission::Started { .. }
    ));
    wait_for_event(&resumed.thread, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let requests = request_log.requests();
    assert_eq!(requests.len(), 4);
    assert_resumed_window(&requests[2].input(), &requests[3].input());
    assert!(
        !requests[3]
            .message_input_texts("user")
            .iter()
            .any(|text| text == FUNCTION_CALL_LIMIT_MSG)
    );
    insta::assert_snapshot!(
        "compaction_cold_resume_after_completion",
        format_history_snapshot(
            "Real paginated mid-turn compaction and cold resume from the bounded suffix.",
            &requests,
        )
    );
    Ok(())
}

// Merge-safety anchor: pending async answers are delivered in FIFO order on the first ordinary continuation after mid-turn compaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_answer_queued_during_mid_turn_compaction_reaches_first_continuation() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let (release_compaction, compaction_gate) = tokio::sync::oneshot::channel();
    let (server, _) = start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_function_call(DUMMY_CALL_ID, DUMMY_FUNCTION_NAME, "{}"),
                ev_completed_with_tokens("before-compaction", 9_500),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("handoff", "continue after compaction"),
                ev_completed("handoff"),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: Some(compaction_gate),
            body: sse(vec![
                ev_assistant_message("summary", AUTO_SUMMARY_TEXT),
                ev_completed_with_tokens("summary", 10),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("continuation", FINAL_REPLY),
                ev_completed_with_tokens("continuation", 10),
            ]),
        }],
    ])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.model_provider.supports_websockets = false;
            config.model_provider.capabilities = Some(ModelProviderCapabilities {
                remote_compaction: Some(RemoteCompactionSupport::Unsupported),
                ..Default::default()
            });
            config.model_provider.stream_max_retries = Some(0);
            config.model_context_window = Some(10_000);
            config.model_auto_compact_token_limit = Some(9_000);
            config.features.disable(Feature::AsyncCompaction).unwrap();
            config.features.disable(Feature::TokenBudget).unwrap();
            config.features.enable(Feature::InstantInterrupt).unwrap();
            set_test_compact_prompt(config);
        })
        .build_with_streaming_server(&server)
        .await?;
    let codex_core::TurnInputSubmission::Started { turn_id, .. } = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "start compaction".into(),
            text_elements: Vec::new(),
        }]))
        .await?
    else {
        panic!("initial input must start a turn");
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.wait_for_request_count(3),
    )
    .await?;
    let in_flight = server.requests().await;
    let compaction = std::str::from_utf8(&in_flight[2])?;
    assert!(body_contains_text(compaction, SUMMARIZATION_PROMPT));
    assert!(compaction.contains(DUMMY_CALL_ID));

    let manual = "ordinary input during compaction";
    let answer = "async answer during compaction";
    for (text, source) in [
        (manual, None),
        (answer, Some(TurnInputSource::AsyncQuestionAnswer)),
    ] {
        let result = test
            .codex
            .start_or_steer_turn(
                TurnInputRequest::user_input(vec![UserInput::Text {
                    text: text.to_string(),
                    text_elements: Vec::new(),
                }])
                .with_input_source(source),
            )
            .await?;
        assert!(
            matches!(result, codex_core::TurnInputSubmission::Steered { turn_id: id, .. } if id == turn_id)
        );
    }
    release_compaction.send(()).expect("release compaction");
    let completed = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let EventMsg::TurnComplete(completed) = test.codex.next_event().await?.msg {
                break Ok::<_, anyhow::Error>(completed);
            }
        }
    })
    .await??;
    assert_eq!(completed.last_agent_message.as_deref(), Some(FINAL_REPLY));
    assert!(completed.error.is_none());

    let requests = server.requests().await;
    assert_eq!(requests.len(), 4);
    let continuation_body = std::str::from_utf8(&requests[3])?;
    let continuation: Value = serde_json::from_str(continuation_body)?;
    let user_texts: Vec<&str> = continuation["input"]
        .as_array()
        .expect("continuation input")
        .iter()
        .filter(|item| item["role"] == "user")
        .flat_map(|item| item["content"].as_array().into_iter().flatten())
        .filter_map(|content| content["text"].as_str())
        .collect();
    let manual_index = user_texts.iter().position(|text| *text == manual).unwrap();
    let answer_index = user_texts.iter().position(|text| *text == answer).unwrap();
    assert!(
        manual_index < answer_index,
        "pending input keeps FIFO order"
    );
    assert!(!continuation_body.contains("asyncQuestionAnswer"));
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_request_shape_mid_turn_continuation_compaction() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let context_window = 100;
    let limit = context_window * 90 / 100;
    let over_limit_tokens = context_window * 95 / 100 + 1;

    let first_turn = sse(vec![
        ev_function_call(DUMMY_CALL_ID, DUMMY_FUNCTION_NAME, "{}"),
        ev_completed_with_tokens("r1", over_limit_tokens),
    ]);
    let auto_summary_payload = auto_summary(AUTO_SUMMARY_TEXT);
    let auto_compact_turn = sse(vec![
        ev_assistant_message("m2", &auto_summary_payload),
        ev_completed_with_tokens("r3", /*total_tokens*/ 10),
    ]);
    let post_auto_compact_turn = sse(vec![
        ev_assistant_message("m3", FINAL_REPLY),
        ev_completed_with_tokens("r4", /*total_tokens*/ 10),
    ]);

    // Mount responses in order and keep mocks only for the ones we assert on.
    let first_turn_mock = mount_sse_once(&server, first_turn).await;
    let auto_compact_mock = mount_sse_once(&server, auto_compact_turn).await;
    let post_auto_compact_mock = mount_sse_once(&server, post_auto_compact_turn).await;

    let model_provider = non_openai_model_provider(&server);

    let mut builder = test_codex().with_config(move |config| {
        config.update_plan_enabled = true;
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        config.model_context_window = Some(context_window);
        config.model_auto_compact_token_limit = Some(limit);
    });
    let codex = builder.build_with_auto_env(&server).await.unwrap().codex;
    let continuation = r#"{"review_target":"RB._~:-opaque"}"#;

    codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: FUNCTION_CALL_LIMIT_MSG.into(),
                text_elements: Vec::new(),
            }])
            .with_responses_metadata(Some(std::collections::HashMap::from([(
                "misalignment_override".to_string(),
                continuation.to_string(),
            )]))),
        )
        .await
        .unwrap();

    wait_for_event(&codex, |msg| matches!(msg, EventMsg::TurnComplete(_))).await;

    for (request, expected) in [
        (first_turn_mock.single_request(), Some(continuation)),
        (auto_compact_mock.single_request(), None),
        (post_auto_compact_mock.single_request(), Some(continuation)),
    ] {
        let metadata: Value = serde_json::from_str(
            request.body_json()["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .expect("turn metadata"),
        )
        .expect("valid turn metadata");
        assert_eq!(metadata["misalignment_override"].as_str(), expected);
    }

    // Assert first request captured expected user message that triggers function call.
    let first_request = first_turn_mock.single_request().input();
    assert!(
        first_request.iter().any(|item| {
            item.get("type").and_then(|value| value.as_str()) == Some("message")
                && item
                    .get("content")
                    .and_then(|content| content.as_array())
                    .and_then(|entries| entries.first())
                    .and_then(|entry| entry.get("text"))
                    .and_then(|value| value.as_str())
                    == Some(FUNCTION_CALL_LIMIT_MSG)
        }),
        "first request should include the user message that triggers the function call"
    );

    let function_call_output = auto_compact_mock
        .single_request()
        .function_call_output(DUMMY_CALL_ID);
    let output_text = function_call_output
        .get("output")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    assert!(
        output_text.contains(DUMMY_FUNCTION_NAME),
        "function call output should be sent before auto compact"
    );

    let auto_compact_body = auto_compact_mock.single_request().body_json().to_string();
    assert!(
        body_contains_text(&auto_compact_body, SUMMARIZATION_PROMPT),
        "mid-turn auto compact request should include the summarization prompt after exceeding 95% (limit {limit})"
    );

    insta::assert_snapshot!(
        "mid_turn_compaction_shapes",
        format_history_snapshot(
            "True mid-turn continuation compaction after tool output: compact request includes tool artifacts, and the continuation request includes the summary in the same turn.",
            &[
                first_turn_mock.single_request(),
                auto_compact_mock.single_request(),
                post_auto_compact_mock.single_request(),
            ]
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_clamps_config_limit_to_context_window() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let context_window = 100;
    let config_limit = 200;
    let over_limit_tokens = context_window * 90 / 100 + 1;

    let first_turn = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_tokens("r1", over_limit_tokens),
    ]);
    let auto_summary_payload = auto_summary(AUTO_SUMMARY_TEXT);
    let auto_compact_turn = sse(vec![
        ev_assistant_message("m2", &auto_summary_payload),
        ev_completed_with_tokens("r2", /*total_tokens*/ 10),
    ]);
    let post_auto_compact_turn = sse(vec![ev_completed_with_tokens(
        "r3", /*total_tokens*/ 10,
    )]);

    let first_turn_mock = mount_sse_once(&server, first_turn).await;
    let auto_compact_mock = mount_sse_once(&server, auto_compact_turn).await;
    mount_sse_once(&server, post_auto_compact_turn).await;

    let model_provider = non_openai_model_provider(&server);
    let mut builder = test_codex().with_config(move |config| {
        config.model_provider = model_provider;
        set_test_compact_prompt(config);
        config.model_context_window = Some(context_window);
        config.model_auto_compact_token_limit = Some(config_limit);
    });
    let codex = builder.build(&server).await.unwrap();

    codex.submit_turn("OVER_LIMIT_TURN").await.unwrap();
    codex.submit_turn("FOLLOW_UP_AFTER_CLAMP").await.unwrap();

    assert!(
        first_turn_mock.single_request().input().iter().any(|item| {
            item.get("type").and_then(|value| value.as_str()) == Some("message")
                && item
                    .get("content")
                    .and_then(|content| content.as_array())
                    .and_then(|entries| entries.first())
                    .and_then(|entry| entry.get("text"))
                    .and_then(|value| value.as_str())
                    == Some("OVER_LIMIT_TURN")
        }),
        "first request should contain the over-limit user input"
    );

    let auto_compact_body = auto_compact_mock.single_request().body_json().to_string();
    assert!(
        body_contains_text(&auto_compact_body, SUMMARIZATION_PROMPT),
        "auto compact should run with the summarization prompt when config limit exceeds context"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_body_after_prefix_ignores_starting_window_prefix() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let first_turn = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_usage("r1", /*input_tokens*/ 600, /*output_tokens*/ 50),
    ]);
    let second_turn = sse(vec![
        ev_assistant_message("m2", SECOND_LARGE_REPLY),
        // 695 - 600 = 95 body tokens. PREFIX_FREE_THREE adds five more.
        ev_completed_with_usage("r2", /*input_tokens*/ 645, /*output_tokens*/ 50),
    ]);
    let auto_compact_turn = sse(vec![
        ev_assistant_message("m3", AUTO_SUMMARY_TEXT),
        ev_completed_with_tokens("r3", /*total_tokens*/ 20),
    ]);
    let third_turn = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_usage("r4", /*input_tokens*/ 750, /*output_tokens*/ 20),
    ]);
    let request_log = mount_sse_sequence(
        &server,
        vec![first_turn, second_turn, auto_compact_turn, third_turn],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let test = test_codex()
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
            config.model_context_window = Some(1_000);
            config.model_auto_compact_token_limit = Some(100);
            config.model_auto_compact_token_limit_scope =
                AutoCompactTokenLimitScope::BodyAfterPrefix;
        })
        .build(&server)
        .await
        .expect("build codex");

    for user in ["PREFIX_FREE_ONE", "PREFIX_FREE_TWO"] {
        test.submit_turn(user).await.expect("submit turn");
    }

    assert_eq!(
        request_log.requests().len(),
        2,
        "the first two turns should not compact just because the prefix exceeds the body budget"
    );

    test.submit_turn("PREFIX_FREE_THREE")
        .await
        .expect("submit third turn");

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        4,
        "third turn should include pre-turn compaction plus the post-compaction request"
    );
    let compact_body = requests[2].body_json().to_string();
    assert!(
        body_contains_text(&compact_body, SUMMARIZATION_PROMPT),
        "body-after-prefix mode should compact once tokens after the first assistant sample exceed the configured budget"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_body_after_prefix_counts_growth_after_compaction() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let first_turn = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_usage("r1", /*input_tokens*/ 100, /*output_tokens*/ 50),
    ]);
    let first_auto_compact_turn = sse(vec![
        ev_assistant_message("m2", AUTO_SUMMARY_TEXT),
        ev_completed_with_tokens("r2", /*total_tokens*/ 20),
    ]);
    let second_turn = sse(vec![
        ev_assistant_message("m3", SECOND_LARGE_REPLY),
        ev_completed_with_usage(
            "r3", /*input_tokens*/ 100_000, /*output_tokens*/ 10,
        ),
    ]);
    let third_turn = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_usage(
            "r4", /*input_tokens*/ 100_100, /*output_tokens*/ 5,
        ),
    ]);
    let second_auto_compact_turn = sse(vec![
        ev_assistant_message("m5", AUTO_SUMMARY_TEXT),
        ev_completed_with_tokens("r5", /*total_tokens*/ 20),
    ]);
    let fourth_turn = sse(vec![
        ev_assistant_message("m6", FINAL_REPLY),
        ev_completed_with_usage("r6", /*input_tokens*/ 80, /*output_tokens*/ 5),
    ]);
    let request_log = mount_sse_sequence(
        &server,
        vec![
            first_turn,
            first_auto_compact_turn,
            second_turn,
            third_turn,
            second_auto_compact_turn,
            fourth_turn,
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let test = test_codex()
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
            config.model_context_window = Some(200_000);
            config.model_auto_compact_token_limit = Some(40);
            config.model_auto_compact_token_limit_scope =
                AutoCompactTokenLimitScope::BodyAfterPrefix;
        })
        .build(&server)
        .await
        .expect("build codex");

    test.submit_turn("WINDOW_PREFIX")
        .await
        .expect("submit first turn");
    test.submit_turn("GROWTH_AFTER_COMPACT")
        .await
        .expect("submit second turn");

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        3,
        "second turn should compact first and then sample the new growth"
    );

    test.submit_turn("AFTER_GROWTH")
        .await
        .expect("submit third turn");

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        4,
        "the first server-observed input in the new window should become the prefill baseline"
    );

    test.submit_turn("AFTER_GROWTH_TRIGGER")
        .await
        .expect("submit fourth turn");

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        6,
        "fourth turn should compact because later post-compaction growth counted against the body budget"
    );
    let compact_body = requests[4].body_json().to_string();
    assert!(
        body_contains_text(&compact_body, SUMMARIZATION_PROMPT),
        "post-compaction growth should trigger a second body-after-prefix compaction"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_body_after_prefix_still_caps_at_context_window() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let first_turn = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_usage("r1", /*input_tokens*/ 80, /*output_tokens*/ 5),
    ]);
    let second_turn = sse(vec![
        ev_assistant_message("m2", SECOND_LARGE_REPLY),
        ev_completed_with_usage("r2", /*input_tokens*/ 98, /*output_tokens*/ 1),
    ]);
    let auto_compact_turn = sse(vec![
        ev_assistant_message("m3", AUTO_SUMMARY_TEXT),
        ev_completed_with_tokens("r3", /*total_tokens*/ 20),
    ]);
    let third_turn = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_usage("r4", /*input_tokens*/ 80, /*output_tokens*/ 5),
    ]);
    let request_log = mount_sse_sequence(
        &server,
        vec![first_turn, second_turn, auto_compact_turn, third_turn],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let test = test_codex()
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
            config.model_context_window = Some(100);
            config.model_auto_compact_token_limit = Some(200);
            config.model_auto_compact_token_limit_scope =
                AutoCompactTokenLimitScope::BodyAfterPrefix;
        })
        .build(&server)
        .await
        .expect("build codex");

    for user in ["CONTEXT_CAP_ONE", "CONTEXT_CAP_TWO", "CONTEXT_CAP_THREE"] {
        test.submit_turn(user).await.expect("submit turn");
    }

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        4,
        "third turn should compact before sampling because total context hit the usable window"
    );
    let compact_body = requests[2].body_json().to_string();
    assert!(
        body_contains_text(&compact_body, SUMMARIZATION_PROMPT),
        "body-after-prefix mode should still clamp the total threshold to the usable context window"
    );
}

#[derive(Clone, Copy)]
enum ContinueThread {
    Live,
    Fork,
    Restart,
}

#[test_case::test_case(ContinueThread::Live; "live")]
#[test_case::test_case(ContinueThread::Fork; "fork")]
#[test_case::test_case(ContinueThread::Restart; "cold resume")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_accounts_for_encrypted_reasoning(continuation: ContinueThread) {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let pre_last_reasoning_content = "a".repeat(2_400);
    let post_last_reasoning_content = "b".repeat(4_000);

    let first_turn = sse(vec![
        ev_reasoning_item("pre-reasoning", &["pre"], &[&pre_last_reasoning_content]),
        ev_completed_with_tokens("r1", /*total_tokens*/ 10),
    ]);
    let second_turn = sse(vec![
        ev_reasoning_item("post-reasoning", &["post"], &[&post_last_reasoning_content]),
        ev_completed_with_tokens("r2", /*total_tokens*/ 80),
    ]);
    let third_turn = sse(vec![
        ev_assistant_message("m3", THIRD_USER_MSG),
        ev_completed_with_tokens("r3", /*total_tokens*/ 81),
    ]);
    let compact_turn = remote_v2_compaction_response();
    let fourth_turn = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_tokens("r4", /*total_tokens*/ 1),
    ]);

    let request_log = mount_sse_sequence(
        &server,
        vec![
            first_turn,
            second_turn,
            third_turn,
            compact_turn,
            fourth_turn,
        ],
    )
    .await;

    let builder = || {
        test_codex()
            .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
            .with_model_info_override("gpt-5.5", |model| {
                model.use_responses_lite = true;
            })
            .with_config(|config| {
                config.model = Some("gpt-5.5".to_string());
                set_test_compact_prompt(config);
                config.model_auto_compact_token_limit = Some(82);
            })
    };
    let mut test = builder()
        .build_with_auto_env(&server)
        .await
        .expect("build codex");

    for user in ["FIRST_REASONING", "SECOND_REASONING"] {
        test.submit_text_turn(user).await.expect("submit user turn");
    }

    match continuation {
        ContinueThread::Live => {}
        ContinueThread::Restart => {
            test = builder()
                .restart_with_auto_env(&server, &test)
                .await
                .expect("restart");
        }
        ContinueThread::Fork => {
            let path = test
                .session_configured
                .rollout_path
                .clone()
                .expect("rollout path");
            let options = test.start_thread_options().await;
            test.codex.shutdown_and_wait().await.expect("flush rollout");
            test.codex = test
                .thread_manager
                .fork_thread_from_history(
                    usize::MAX,
                    options,
                    test.copied_history(path).await.expect("load fork history"),
                )
                .await
                .expect("fork")
                .thread;
        }
    }

    for user in ["a", "b"] {
        test.submit_text_turn(user).await.expect("submit user turn");
    }

    let requests = request_log.requests();
    // Responses Lite includes retained reasoning in its usage without a header.
    // The one-token inputs bring 80 and 81 recorded tokens to 81 and 82.
    assert_eq!(
        requests
            .iter()
            .map(|request| request.inputs_of_type("compaction_trigger").len())
            .collect::<Vec<_>>(),
        vec![0, 0, 0, 1, 0],
    );
}

#[test_case::test_case("response.incomplete", true, true; "incomplete_with_usage")]
#[test_case::test_case("response.incomplete", false, true; "incomplete_without_usage")]
#[test_case::test_case("response.completed", false, true; "completed_without_usage")]
#[test_case::test_case("response.incomplete", false, false; "non_lite_incomplete_without_usage")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_compact_accounts_for_unreported_reasoning(
    event_type: &str,
    with_usage: bool,
    use_responses_lite: bool,
) {
    skip_if_no_network!();

    let server = start_mock_server().await;
    let mut responses = vec![sse(vec![
        ev_assistant_message("initial", "Initial reply."),
        ev_completed_with_tokens("initial", /*total_tokens*/ 80),
    ])];
    for id in ["partial-1", "partial-2"] {
        let usage = with_usage.then(|| {
            ev_completed_with_tokens(id, /*total_tokens*/ 15)["response"]["usage"].clone()
        });
        responses.push(sse(vec![
            ev_reasoning_item(id, &["partial"], &[&"r".repeat(12_000)]),
            json!({
                "type": event_type,
                "response": {
                    "id": id,
                    "incomplete_details": {"reason": "max_output_tokens"},
                    "usage": usage
                }
            }),
        ]));
    }
    responses.push(remote_v2_compaction_response());
    responses.push(sse(vec![
        ev_assistant_message("final", FINAL_REPLY),
        ev_completed_with_tokens("final", /*total_tokens*/ 1),
    ]));
    let request_log = mount_sse_sequence(&server, responses).await;
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model_info_override("gpt-5.5", move |model| {
            model.use_responses_lite = use_responses_lite;
        })
        .with_config(|config| {
            set_test_compact_prompt(config);
            config.model_auto_compact_token_limit = Some(5_000);
            config.model_provider.stream_max_retries = Some(0);
        })
        .build_with_auto_env(&server)
        .await
        .expect("build codex");

    for user in ["INITIAL", "PARTIAL_ONE", "PARTIAL_TWO", "CONTINUE"] {
        test.submit_text_turn(user).await.expect("submit user turn");
    }

    // The saved count is 80. Each partial response retains about 3,000 tokens:
    // one stays below the 5,000-token limit, but two must compact before CONTINUE.
    assert_eq!(
        request_log
            .requests()
            .iter()
            .map(|request| request.inputs_of_type("compaction_trigger").len())
            .collect::<Vec<_>>(),
        vec![0, 0, 0, 1, 0],
        "retained reasoning must trigger compaction before the continuation request",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_first_input_has_no_history_to_compact() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let requests = mount_sse_once(
        &server,
        sse(vec![
            ev_assistant_message("m1", FINAL_REPLY),
            ev_completed_with_tokens("r1", /*total_tokens*/ 80),
        ]),
    )
    .await;
    let test = test_codex()
        .with_config(|config| config.model_auto_compact_token_limit = Some(200))
        .build_with_auto_env(&server)
        .await?;
    let incoming = "NEW_INPUT_".repeat(100);
    test.submit_text_turn(&incoming).await?;
    assert!(
        requests
            .single_request()
            .message_input_texts("user")
            .contains(&incoming)
    );
    Ok(())
}

#[test_case(false; "accepted setup no longer blocks pending compaction")]
#[test_case(true; "new developer message still belongs with next prompt")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_prompt_after_completion_without_usage(fresh_injection: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let mut responses = vec![
        sse(vec![
            ev_assistant_message("seed", FIRST_REPLY),
            ev_completed_with_tokens("seed", /*total_tokens*/ 2_000),
        ]),
        sse(vec![
            ev_assistant_message("accepted", "setup accepted"),
            json!({"type":"response.completed", "response":{"id":"accepted"}}),
        ]),
    ];
    if !fresh_injection {
        responses.push(remote_v2_compaction_response());
    }
    responses.push(sse(vec![
        ev_assistant_message("answer", FINAL_REPLY),
        ev_completed("answer"),
    ]));
    let requests = mount_sse_sequence(&server, responses).await;
    let test = test_codex()
        .with_model("gpt-5.5")
        .with_config(|config| config.model_auto_compact_token_limit = Some(30_000))
        .build_with_auto_env(&server)
        .await?;
    test.submit_text_turn("first").await?;
    let developer = |text: &str| {
        serde_json::from_value(json!({
            "type": "message", "role": "developer",
            "content": [{"type": "input_text", "text": text}]
        }))
    };
    test.codex
        .inject_response_items_for_turn(vec![developer("setup")?])
        .await?;
    test.submit_text_turn("acknowledge").await?;
    if fresh_injection {
        test.codex
            .inject_response_items_for_turn(vec![developer("fresh instructions")?])
            .await?;
    }
    let prompt = "word".repeat(28_000);
    test.submit_text_turn(&prompt).await?;
    let requests = requests.requests();
    assert_eq!(requests.len(), if fresh_injection { 3 } else { 4 });
    let sample = requests.last().expect("follow-up sample");
    assert!(sample.message_input_texts("user").contains(&prompt));
    if fresh_injection {
        assert!(
            sample
                .message_input_texts("developer")
                .iter()
                .any(|text| text == "fresh instructions")
        );
    } else {
        assert_eq!(requests[2].inputs_of_type("compaction_trigger").len(), 1);
        assert!(!requests[2].message_input_texts("user").contains(&prompt));
    }
    Ok(())
}

#[test_case(false, true; "live")]
#[test_case(true, true; "cold resume")]
#[test_case(true, false; "cold resume without injection compacts")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_prompt_preserves_injected_instructions(restart: bool, inject: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let mut responses = vec![sse(vec![
        ev_assistant_message("seed", FIRST_REPLY),
        ev_completed_with_tokens("r1", /*total_tokens*/ 2_000),
    ])];
    if !inject {
        responses.push(remote_v2_compaction_response());
    }
    responses.push(sse(vec![
        ev_assistant_message("answer", FINAL_REPLY),
        ev_completed("r2"),
    ]));
    let requests = mount_sse_sequence(&server, responses).await;
    let builder = || {
        test_codex()
            .with_model("gpt-5.5")
            .with_config(|config| config.model_auto_compact_token_limit = Some(30_000))
    };
    let mut test = builder().build_with_auto_env(&server).await?;
    test.submit_text_turn("first").await?;
    let instruction = "Use the new workspace.";
    if inject {
        test.codex
            .inject_response_items(vec![serde_json::from_value(json!({
                "type": "message", "role": "developer",
                "content": [{"type": "input_text", "text": instruction}]
            }))?])
            .await?;
    }
    if restart {
        test = builder().restart_with_auto_env(&server, &test).await?;
    }
    let prompt = "word".repeat(28_500);
    test.submit_text_turn(&prompt).await?;
    let requests = requests.requests();
    if !inject {
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].inputs_of_type("compaction_trigger").len(), 1);
        assert!(!requests[1].message_input_texts("user").contains(&prompt));
        assert!(requests[2].message_input_texts("user").contains(&prompt));
        return Ok(());
    }
    assert_eq!(requests.len(), 2);
    assert!(requests[1].inputs_of_type("compaction_trigger").is_empty());
    assert_eq!(
        requests[1]
            .message_input_texts("developer")
            .iter()
            .filter(|text| text.as_str() == instruction)
            .count(),
        1
    );
    assert!(requests[1].message_input_texts("user").contains(&prompt));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_request_shape_pre_turn_compaction_including_incoming_user_message() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let sse1 = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_tokens("r1", /*total_tokens*/ 60),
    ]);
    let sse2 = sse(vec![
        ev_assistant_message("m2", "SECOND_REPLY"),
        // Only the three tokens of USER_THREE bring the next request to 200.
        ev_completed_with_tokens("r2", /*total_tokens*/ 197),
    ]);
    let sse3 = sse(vec![
        ev_assistant_message("m3", "PRE_TURN_SUMMARY"),
        ev_completed_with_tokens("r3", /*total_tokens*/ 100),
    ]);
    let sse4 = sse(vec![
        ev_assistant_message("m4", FINAL_REPLY),
        ev_completed_with_tokens("r4", /*total_tokens*/ 80),
    ]);
    let request_log = mount_sse_sequence(&server, vec![sse1, sse2, sse3, sse4]).await;

    let model_provider = non_openai_model_provider(&server);
    let codex = test_codex()
        .with_config(move |config| {
            config.update_plan_enabled = true;
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
            config.model_auto_compact_token_limit = Some(200);
        })
        .build(&server)
        .await
        .expect("build codex")
        .codex;

    for user in ["USER_ONE", "USER_TWO"] {
        codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
                text: user.to_string(),
                text_elements: Vec::new(),
            }]))
            .await
            .expect("submit user input");
        wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;
    }
    core_test_support::submit_thread_settings(
        &codex,
        ThreadSettingsOverrides {
            environments: Some(local_requests(
                test_path_buf(PRETURN_CONTEXT_DIFF_CWD).abs(),
            )),
            ..Default::default()
        },
    )
    .await
    .expect("override thread settings");
    let image_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg=="
        .to_string();
    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![
            UserInput::Image {
                image: ImageReference::Inline {
                    image_url: image_url.clone(),
                },
                detail: None,
            },
            UserInput::Text {
                text: "USER_THREE".to_string(),
                text_elements: Vec::new(),
            },
        ]))
        .await
        .expect("submit user input");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let requests = request_log.requests();
    assert_eq!(requests.len(), 4, "expected user, user, compact, follow-up");

    assert!(requests[3].message_input_texts("user").iter().any(|text| {
        text.contains(&format!(
            "<cwd>{}</cwd>",
            test_path_buf(PRETURN_CONTEXT_DIFF_CWD).display()
        ))
    }));
    insta::assert_snapshot!(
        "pre_turn_compaction_including_incoming_shapes",
        format_history_snapshot(
            "Pre-turn auto-compaction uses the prior context without the incoming user message; the follow-up carries the cwd override, image, and text.",
            &requests
        )
    );
    let compact_request_user_texts = requests[2].message_input_texts("user");
    assert!(
        !compact_request_user_texts
            .iter()
            .any(|text| text == "USER_THREE"),
        "current behavior excludes incoming user message from pre-turn compaction input"
    );
    let follow_up_user_texts = requests[3].message_input_texts("user");
    assert!(
        follow_up_user_texts.iter().any(|text| text == "USER_THREE"),
        "expected post-compaction follow-up request to keep incoming user text"
    );
    let follow_up_user_images = requests[3].message_input_image_urls("user");
    assert!(
        follow_up_user_images
            .iter()
            .any(|url| url == image_url.as_str()),
        "expected post-compaction follow-up request to keep incoming user image content"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// TODO(ccunningham): Update once pre-turn compaction context-overflow handling includes incoming
// user input and emits richer oversized-input messaging.
async fn snapshot_request_shape_pre_turn_compaction_strips_incoming_model_switch() {
    skip_if_no_network!();

    let server = start_mock_server().await;
    let previous_model = "gpt-5.4";
    let next_model = "gpt-5.2";

    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("m1", "BEFORE_SWITCH_REPLY"),
                ev_completed_with_tokens("r1", /*total_tokens*/ 500),
            ]),
            sse(vec![
                ev_assistant_message("m2", "PRETURN_SWITCH_SUMMARY"),
                ev_completed_with_tokens("r2", /*total_tokens*/ 100),
            ]),
            sse(vec![
                ev_assistant_message("m3", "AFTER_SWITCH_REPLY"),
                ev_completed_with_tokens("r3", /*total_tokens*/ 100),
            ]),
        ],
    )
    .await;

    let model_provider = non_openai_model_provider(&server);
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model_info_override(previous_model, |_| {})
        .with_config(move |config| {
            config.update_plan_enabled = true;
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
            let _ = config.features.enable(Feature::RemoteModels);
            config.model_auto_compact_token_limit = Some(200);
        })
        .build(&server)
        .await
        .expect("build codex");

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "BEFORE_SWITCH_USER",
            test.cwd.path().to_path_buf(),
            previous_model.to_string(),
        ))
        .await
        .expect("submit first user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    test.codex
        .start_or_steer_turn(disabled_permission_user_turn(
            "AFTER_SWITCH_USER",
            test.cwd.path().to_path_buf(),
            next_model.to_string(),
        ))
        .await
        .expect("submit second user turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        3,
        "expected first turn, pre-turn compact, and post-compact follow-up requests"
    );

    let compact_body = requests[1].body_json().to_string();
    assert!(
        body_contains_text(&compact_body, SUMMARIZATION_PROMPT),
        "pre-turn compaction request should include summarization prompt"
    );
    assert!(
        !compact_body.contains("<model_switch>"),
        "pre-turn compaction request should strip incoming model-switch update item"
    );

    let follow_up_body = requests[2].body_json().to_string();
    assert!(
        follow_up_body.contains("<model_switch>"),
        "post-compaction follow-up should include model-switch update item"
    );

    insta::assert_snapshot!(
        "pre_turn_compaction_strips_incoming_model_switch_shapes",
        format_labeled_requests_snapshot(
            "Pre-turn compaction during model switch (without pre-sampling model-switch compaction): current behavior strips incoming <model_switch> from the compact request and restores it in the post-compaction follow-up request.",
            &[
                ("Initial Request (Previous Model)", &requests[0]),
                ("Local Compaction Request", &requests[1]),
                ("Local Post-Compaction History Layout", &requests[2]),
            ]
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_request_shape_pre_turn_compaction_context_window_exceeded() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let first_turn = sse(vec![
        ev_assistant_message("m1", FIRST_REPLY),
        ev_completed_with_tokens("r1", /*total_tokens*/ 500),
    ]);
    let mut responses = vec![first_turn];
    responses.extend(
        (0..5).map(|_| {
            sse_failed(
                "compact-failed",
                "context_length_exceeded",
                "Your input exceeds the context window of this model. Please adjust your input and try again.",
            )
        }),
    );
    let request_log = mount_sse_sequence(&server, responses).await;

    let mut model_provider = non_openai_model_provider(&server);
    model_provider.stream_max_retries = Some(0);
    let codex = test_codex()
        .with_config(move |config| {
            config.update_plan_enabled = true;
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
            config.model_auto_compact_token_limit = Some(200);
        })
        .build(&server)
        .await
        .expect("build codex")
        .codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "USER_ONE".to_string(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("submit first user");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "USER_TWO".to_string(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("submit second user");
    let error_message = wait_for_event_match(&codex, |event| match event {
        EventMsg::Error(err) => Some(err.message.clone()),
        _ => None,
    })
    .await;
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let requests = request_log.requests();
    assert!(
        requests.len() >= 2,
        "expected first turn and at least one compaction request"
    );

    insta::assert_snapshot!(
        "pre_turn_compaction_context_window_exceeded_shapes",
        format_labeled_requests_snapshot(
            "Pre-turn auto-compaction context-window failure: compaction request excludes the incoming user message and the turn errors.",
            &[(
                "Local Compaction Request (Incoming User Excluded)",
                &requests[1]
            ),]
        )
    );

    assert!(
        error_message.contains("ran out of room in the model's context window"),
        "expected context window exceeded message, got {error_message}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_request_shape_manual_compact_without_previous_user_messages() {
    skip_if_no_network!();

    let server = start_mock_server().await;

    let compact_turn = sse(vec![
        ev_assistant_message("m1", "MANUAL_EMPTY_SUMMARY"),
        ev_completed_with_tokens("r1", /*total_tokens*/ 90),
    ]);
    let follow_up_turn = sse(vec![
        ev_assistant_message("m2", FINAL_REPLY),
        ev_completed_with_tokens("r2", /*total_tokens*/ 80),
    ]);
    let request_log = mount_sse_sequence(&server, vec![compact_turn, follow_up_turn]).await;

    let model_provider = non_openai_model_provider(&server);
    let codex = test_codex()
        .with_config(move |config| {
            config.update_plan_enabled = true;
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        })
        .build(&server)
        .await
        .expect("build codex")
        .codex;

    codex.submit(Op::Compact).await.expect("run /compact");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "AFTER_MANUAL_EMPTY_COMPACT".to_string(),
            text_elements: Vec::new(),
        }]))
        .await
        .expect("submit follow-up user input");
    wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        2,
        "expected manual /compact request and follow-up turn request"
    );

    insta::assert_snapshot!(
        "manual_compact_without_prev_user_shapes",
        format_labeled_requests_snapshot(
            "Manual /compact with no prior user turn currently still issues a compaction request; follow-up turn carries canonical context and the new user message.",
            &[
                ("Local Compaction Request", &requests[0]),
                ("Local Post-Compaction History Layout", &requests[1]),
            ]
        )
    );
}

// Merge-safety anchor: the compactor sees cached project guidance; installation refreshes both the replacement and its sources before the next turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compaction_refreshes_global_instructions_for_next_turn() -> Result<()> {
    // Set up an initial turn, a manual compaction response, and a post-compaction turn.
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse(vec![
                responses::ev_response_created("first-response"),
                responses::ev_completed("first-response"),
            ]),
            responses::sse(vec![
                responses::ev_response_created("compact-response"),
                responses::ev_assistant_message("compact-message", "summary"),
                responses::ev_completed("compact-response"),
            ]),
            responses::sse(vec![
                responses::ev_response_created("follow-up-response"),
                responses::ev_completed("follow-up-response"),
            ]),
        ],
    )
    .await;
    let home = Arc::new(TempDir::new()?);
    let source = write_global_file(
        home.as_ref(),
        GLOBAL_AGENTS_FILENAME,
        OLD_GLOBAL_INSTRUCTIONS,
    )?;
    let provider = local_compaction_provider(&server);

    // Create the thread with the old global source loaded into its instruction snapshot.
    let mut builder = test_with_project_instructions()
        .with_home(Arc::clone(&home))
        .with_config(move |config| {
            config.model_provider = provider;
        });
    let test = builder.build(&server).await?;

    // Assert the pre-compaction source list points at the creation-time file.
    assert_eq!(
        test.codex.instruction_sources().await,
        vec![
            PathUri::from_abs_path(&source),
            test.workspace_path_uri("AGENTS.md")?
        ],
        "thread reports the creation-time global source before compaction"
    );

    // Materialize the old snapshot, rewrite the selected file in place, and manually compact.
    test.submit_turn("first turn").await?;
    let rewritten_source = write_global_file(
        home.as_ref(),
        GLOBAL_AGENTS_FILENAME,
        NEW_GLOBAL_INSTRUCTIONS,
    )?;
    assert_eq!(source, rewritten_source);
    fs::remove_file(test.workspace_path("AGENTS.md"))?;

    test.codex.submit(Op::Compact).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert_eq!(
        test.codex.instruction_sources().await,
        vec![PathUri::from_abs_path(&source)]
    );
    test.submit_turn("after compact").await?;

    // Removing the only project file leaves the global instructions without a cwd wrapper.
    let requests = response_mock.requests();
    assert_eq!(requests.len(), 3);
    let old_fragment =
        project_instruction_fragment(&test, OLD_GLOBAL_INSTRUCTIONS, OLD_PROJECT_INSTRUCTIONS);
    let new_fragment = format!(
        "# AGENTS.md instructions\n\n<INSTRUCTIONS>\n{NEW_GLOBAL_INSTRUCTIONS}\n</INSTRUCTIONS>"
    );
    assert_single_instruction_fragment(&requests[0], &old_fragment);
    assert_single_instruction_fragment(&requests[1], &old_fragment);
    assert_single_instruction_fragment(&requests[2], &new_fragment);
    assert_eq!(
        test.codex.instruction_sources().await,
        vec![PathUri::from_abs_path(&source)],
        "refreshing same-path instructions preserves their source"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_turn_compaction_uses_refreshed_global_instructions() -> Result<()> {
    // Set up a turn that crosses the auto-compaction limit and a post-compaction response.
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse(vec![
                responses::ev_function_call("call-1", "unsupported_tool", "{}"),
                responses::ev_completed_with_tokens("first-response", /*total_tokens*/ 96),
            ]),
            responses::sse(vec![
                responses::ev_assistant_message("compact-message", "summary"),
                responses::ev_completed_with_tokens("compact-response", /*total_tokens*/ 10),
            ]),
            responses::sse(vec![
                responses::ev_assistant_message("final-message", "done"),
                responses::ev_completed_with_tokens("follow-up-response", /*total_tokens*/ 10),
            ]),
        ],
    )
    .await;
    let home = Arc::new(TempDir::new()?);
    let source = write_global_file(
        home.as_ref(),
        GLOBAL_AGENTS_FILENAME,
        OLD_GLOBAL_INSTRUCTIONS,
    )?;
    let provider = local_compaction_provider(&server);

    // Create the thread with the old global source loaded into its instruction snapshot.
    let mut builder = test_with_project_instructions()
        .with_home(Arc::clone(&home))
        .with_config(move |config| {
            config.model_provider = provider;
            config.model_context_window = Some(100);
            config.model_auto_compact_token_limit = Some(90);
        });
    let test = builder.build(&server).await?;

    // Assert the pre-compaction source list points at the creation-time file.
    assert_eq!(
        test.codex.instruction_sources().await,
        vec![
            PathUri::from_abs_path(&source),
            test.workspace_path_uri("AGENTS.md")?
        ],
        "thread reports the creation-time global source before mid-turn compaction"
    );

    // Add a preferred override before the turn triggers automatic mid-turn compaction.
    let new_source = write_global_file(
        home.as_ref(),
        GLOBAL_AGENTS_OVERRIDE_FILENAME,
        NEW_GLOBAL_INSTRUCTIONS,
    )?;
    assert_ne!(source, new_source);
    fs::write(
        test.workspace_path("AGENTS.override.md"),
        NEW_PROJECT_INSTRUCTIONS,
    )?;
    // A permission change would independently invalidate the project cache before compaction.
    test.submit_text_turn("trigger mid-turn compaction").await?;

    // The ordinary step picks up the global override; only compaction refreshes the project.
    let requests = response_mock.requests();
    assert_eq!(requests.len(), 3);
    let before =
        project_instruction_fragment(&test, NEW_GLOBAL_INSTRUCTIONS, OLD_PROJECT_INSTRUCTIONS);
    let after =
        project_instruction_fragment(&test, NEW_GLOBAL_INSTRUCTIONS, NEW_PROJECT_INSTRUCTIONS);
    assert_single_instruction_fragment(&requests[0], &before);
    assert_single_instruction_fragment(&requests[1], &before);
    assert_single_instruction_fragment(&requests[2], &after);
    assert_eq!(
        test.codex.instruction_sources().await,
        vec![
            PathUri::from_abs_path(&new_source),
            test.workspace_path_uri("AGENTS.override.md")?
        ],
        "thread reports the refreshed global override after mid-turn compaction"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_v2_compaction_refreshes_instructions_and_preserves_them_on_cold_resume()
-> Result<()> {
    skip_if_no_network!(Ok(()));

    // Set up an ordinary turn, a remote-v2 compact response, and a post-compaction turn.
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse(vec![
                responses::ev_response_created("remote-v2-initial-response"),
                responses::ev_completed("remote-v2-initial-response"),
            ]),
            remote_v2_compaction_response(),
            responses::sse(vec![
                responses::ev_response_created("remote-v2-follow-up-response"),
                responses::ev_completed("remote-v2-follow-up-response"),
            ]),
            responses::sse(vec![
                responses::ev_response_created("remote-v2-resumed-response"),
                responses::ev_completed("remote-v2-resumed-response"),
            ]),
        ],
    )
    .await;
    let home = Arc::new(TempDir::new()?);
    let source = write_global_file(
        home.as_ref(),
        GLOBAL_AGENTS_FILENAME,
        OLD_GLOBAL_INSTRUCTIONS,
    )?;
    let mut builder = test_with_project_instructions()
        .with_home(Arc::clone(&home))
        .with_model_info_override("gpt-5.5", |model| model.use_responses_lite = true)
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing());
    let test = builder.build(&server).await?;

    // Materialize the old snapshot, rewrite the selected file in place, and compact remotely.
    test.submit_turn("before remote v2 compaction").await?;
    let rewritten_source = write_global_file(
        home.as_ref(),
        GLOBAL_AGENTS_FILENAME,
        NEW_GLOBAL_INSTRUCTIONS,
    )?;
    assert_eq!(source, rewritten_source);
    fs::write(test.workspace_path("AGENTS.md"), NEW_PROJECT_INSTRUCTIONS)?;
    test.codex.submit(Op::Compact).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    test.codex.flush_rollout().await?;
    let history = test
        .codex
        .load_history(/*include_archived*/ false)
        .await?
        .items;
    let baseline = history
        .windows(2)
        .find_map(|pair| match pair {
            [RolloutItem::Compacted(_), RolloutItem::WorldState(state)] if state.full => {
                Some(state)
            }
            _ => None,
        })
        .expect("full world state at the checkpoint");
    assert_eq!(
        baseline.state["agents_md"]["text"],
        format!("{NEW_GLOBAL_INSTRUCTIONS}\n\n--- project-doc ---\n\n{NEW_PROJECT_INSTRUCTIONS}")
    );
    test.submit_turn("after remote v2 compaction").await?;
    test.codex.flush_rollout().await?;

    // The follow-up must use the installed instructions without appending a correction.
    let requests = response_mock.requests();
    assert_eq!(requests.len(), 3);
    let old_fragment =
        project_instruction_fragment(&test, OLD_GLOBAL_INSTRUCTIONS, OLD_PROJECT_INSTRUCTIONS);
    let new_fragment =
        project_instruction_fragment(&test, NEW_GLOBAL_INSTRUCTIONS, NEW_PROJECT_INSTRUCTIONS);
    assert_single_instruction_fragment(&requests[0], &old_fragment);
    assert_single_instruction_fragment(&requests[1], &old_fragment);
    assert_single_instruction_fragment(&requests[2], &new_fragment);
    assert_eq!(
        requests[1].input().last(),
        Some(&json!({"type": "compaction_trigger"})),
        "remote-v2 compact request should append exactly one compaction trigger"
    );
    let rollout_path = test.codex.rollout_path().expect("rollout path");
    let replacement_history = replacement_history_from_rollout(&rollout_path)?;
    assert_eq!(
        instruction_fragments_in_items(&replacement_history),
        vec![new_fragment.clone()],
        "remote-v2 replacement history includes refreshed global instructions"
    );
    assert_eq!(
        test.codex.instruction_sources().await,
        vec![
            PathUri::from_abs_path(&source),
            test.workspace_path_uri("AGENTS.md")?
        ],
        "running thread retains the selected same-path source"
    );
    assert_eq!(
        fs::read_to_string(source.as_path())?,
        NEW_GLOBAL_INSTRUCTIONS,
        "the selected source path should contain the rewritten text"
    );

    // Cold-resume the persisted replacement history with freshly loaded same-path configuration.
    test.codex.submit(Op::Shutdown).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;
    let resumed_cwd = test.config.cwd.clone();
    let mut resume_builder = test_codex()
        .with_home(Arc::clone(&home))
        .with_model_info_override("gpt-5.5", |model| model.use_responses_lite = true)
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(move |config| config.cwd = resumed_cwd);
    let resumed = resume_builder
        .resume(&server, Arc::clone(&home), rollout_path)
        .await?;
    resumed
        .submit_turn("after remote v2 compaction cold resume")
        .await?;

    // Cold resume replays the refreshed context without appending unchanged instructions again.
    let requests = response_mock.requests();
    assert_eq!(requests.len(), 4);
    assert_single_instruction_fragment(&requests[3], &new_fragment);
    assert_resumed_window(&requests[2].input(), &requests[3].input());
    assert!(
        !requests[3]
            .message_input_texts("user")
            .iter()
            .any(|text| text == "before remote v2 compaction")
    );
    assert_eq!(
        resumed.codex.instruction_sources().await,
        vec![
            PathUri::from_abs_path(&source),
            test.workspace_path_uri("AGENTS.md")?
        ],
        "cold-resumed thread reports the same rewritten source path"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_pre_compact_handoff_excludes_unadmitted_input_and_follows_recovery() -> Result<()> {
    skip_if_no_network!(Ok(()));

    const HANDOFF: &str = "LOCAL_PRE_COMPACT_HANDOFF";
    let server = start_mock_server().await;
    let handoff_mock = responses::mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("handoff-local", HANDOFF),
            ev_completed("handoff-local"),
        ]),
    )
    .await;
    let response_mock = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("local-first", "LOCAL_FIRST_REPLY"),
                ev_completed_with_tokens("local-first", /*total_tokens*/ 60),
            ]),
            sse(vec![
                ev_assistant_message("local-second", "LOCAL_SECOND_REPLY"),
                ev_completed_with_tokens("local-second", /*total_tokens*/ 500),
            ]),
            sse(vec![
                ev_assistant_message("local-summary", "LOCAL_PRETURN_SUMMARY"),
                ev_completed_with_tokens("local-summary", /*total_tokens*/ 100),
            ]),
            sse(vec![
                ev_assistant_message("local-follow-up", "LOCAL_FOLLOW_UP_REPLY"),
                ev_completed_with_tokens("local-follow-up", /*total_tokens*/ 80),
            ]),
        ],
    )
    .await;
    let model_provider = non_openai_model_provider(&server);
    let codex = test_codex()
        .with_config(move |config| {
            config.model_provider = model_provider;
            config.model_auto_compact_token_limit = Some(200);
            set_test_compact_prompt(config);
        })
        .build(&server)
        .await?
        .codex;

    let mut compaction_events = Vec::new();
    for user in [
        "LOCAL_ADMITTED_ONE",
        "LOCAL_ADMITTED_TWO",
        "LOCAL_UNADMITTED_THREE",
    ] {
        codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
                text: user.to_string(),
                text_elements: Vec::new(),
            }]))
            .await?;
        loop {
            let event = codex.next_event().await?;
            let kind_and_item = match event.msg {
                EventMsg::ContextCompactionProgress { item_id, phase } => Some((
                    match phase {
                        ContextCompactionPhase::WaitingForBackground => "waiting",
                        ContextCompactionPhase::PreparingHandoff => "preparing",
                        ContextCompactionPhase::Compacting => "compacting",
                        ContextCompactionPhase::Installing => "installing",
                        ContextCompactionPhase::Cleared => "cleared",
                    },
                    item_id,
                )),
                EventMsg::ItemStarted(ItemStartedEvent {
                    item: TurnItem::ContextCompaction(item),
                    ..
                }) => Some(("started", item.id)),
                EventMsg::ItemCompleted(ItemCompletedEvent {
                    item: TurnItem::ContextCompaction(item),
                    ..
                }) => Some(("completed", item.id)),
                EventMsg::TurnComplete(_) => break,
                _ => None,
            };
            if let Some((kind, item_id)) = kind_and_item {
                compaction_events.push((kind, item_id, event.id));
            }
        }
    }

    assert_eq!(
        compaction_events
            .iter()
            .map(|(kind, _, _)| *kind)
            .collect::<Vec<_>>(),
        [
            "preparing",
            "started",
            "compacting",
            "installing",
            "completed"
        ]
    );
    let (_, item_id, turn_id) = &compaction_events[0];
    assert!(
        compaction_events
            .iter()
            .all(|(_, item, turn)| item == item_id && turn == turn_id)
    );

    let handoff_request = handoff_mock.single_request();
    let metadata: Value = serde_json::from_str(
        &handoff_request
            .header("x-codex-turn-metadata")
            .expect("handoff metadata"),
    )?;
    assert_eq!(
        metadata["request_kind"].as_str(),
        Some("pre_compact_handoff")
    );
    assert!(
        handoff_request
            .body_json()
            .get("max_output_tokens")
            .is_none(),
        "hidden handoff request must omit unsupported max_output_tokens"
    );
    assert!(
        handoff_request
            .message_input_texts("user")
            .iter()
            .any(|text| text == "LOCAL_ADMITTED_ONE")
    );
    assert!(
        handoff_request
            .message_input_texts("user")
            .iter()
            .any(|text| text == "LOCAL_ADMITTED_TWO")
    );
    assert!(
        !handoff_request
            .message_input_texts("user")
            .iter()
            .any(|text| text == "LOCAL_UNADMITTED_THREE"),
        "the incoming pre-turn user message must not enter hidden synthesis"
    );
    assert!(
        !handoff_request
            .body_json()
            .to_string()
            .contains(SUMMARIZATION_PROMPT),
        "hidden synthesis must not inherit the provider compaction trigger"
    );

    let requests = response_mock.requests();
    assert_eq!(requests.len(), 4);
    let follow_up = &requests[3];
    let input = follow_up.input();
    let note_index = continuation_note_index(&input, HANDOFF);
    let recovery_index = input
        .iter()
        .position(|item| {
            item.get("role").and_then(Value::as_str) == Some("developer")
                && response_item_text_starts_with(item, "<post_compact_recovery>")
        })
        .expect("follow-up should contain the structured recovery boundary");
    let incoming = input
        .iter()
        .position(|item| response_item_text_starts_with(item, "LOCAL_UNADMITTED_THREE"))
        .expect("fresh input");
    assert!(recovery_index < note_index && note_index < incoming);
    assert!(
        !follow_up
            .message_input_texts("user")
            .iter()
            .any(|text| text == "LOCAL_ADMITTED_ONE" || text == "LOCAL_ADMITTED_TWO")
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_compact_hook_veto_stops_before_hidden_handoff() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let handoff_mock = responses::mount_pre_compact_handoff_once(
        &server,
        sse(vec![
            ev_assistant_message("unexpected-handoff", "UNEXPECTED_HANDOFF"),
            ev_completed("unexpected-handoff"),
        ]),
    )
    .await;
    let normal_mock = mount_sse_once(
        &server,
        sse(vec![
            ev_assistant_message("unexpected-compact", "UNEXPECTED_COMPACT"),
            ev_completed("unexpected-compact"),
        ]),
    )
    .await;
    let model_provider = non_openai_model_provider(&server);
    let test = test_codex()
        .with_pre_build_hook(|home| {
            let script_path = home.join("veto_pre_compact.py");
            fs::write(
                &script_path,
                "import json\nprint(json.dumps({'continue': False, 'stopReason': 'stop compact'}))\n",
            )
            .expect("write pre-compact veto hook");
            fs::write(
                home.join("hooks.json"),
                json!({
                    "hooks": {
                        "PreCompact": [{
                            "matcher": "manual",
                            "hooks": [{
                                "type": "command",
                                "command": python_hook_command(&script_path),
                            }]
                        }]
                    }
                })
                .to_string(),
            )
            .expect("write pre-compact veto hook configuration");
        })
        .with_config(move |config| {
            config.model_provider = model_provider;
            trust_discovered_hooks(config);
            set_test_compact_prompt(config);
        })
        .build(&server)
        .await?;

    test.codex.submit(Op::Compact).await?;
    let hook = wait_for_event_match(&test.codex, |event| match event {
        EventMsg::HookCompleted(completed)
            if completed.run.event_name == HookEventName::PreCompact =>
        {
            Some(completed.clone())
        }
        _ => None,
    })
    .await;
    assert_eq!(hook.run.status, HookRunStatus::Stopped);
    let aborted = wait_for_event_match(&test.codex, |event| match event {
        EventMsg::TurnAborted(aborted) => Some(aborted.clone()),
        _ => None,
    })
    .await;
    assert_eq!(
        aborted.reason,
        codex_protocol::protocol::TurnAbortReason::Interrupted
    );
    assert!(handoff_mock.requests().is_empty());
    assert!(normal_mock.requests().is_empty());

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_handoff_continues_local_compaction_with_boundary_only_recovery() -> Result<()>
{
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let handoff_mock = responses::mount_pre_compact_handoff_once(
        &server,
        sse_failed("handoff-unavailable", "server_error", "handoff unavailable"),
    )
    .await;
    let response_mock = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("before-unavailable", "BEFORE_UNAVAILABLE"),
                ev_completed("before-unavailable"),
            ]),
            sse(vec![
                ev_assistant_message("unavailable-summary", "UNAVAILABLE_SUMMARY"),
                ev_completed("unavailable-summary"),
            ]),
            sse(vec![
                ev_assistant_message("after-unavailable", "AFTER_UNAVAILABLE"),
                ev_completed("after-unavailable"),
            ]),
        ],
    )
    .await;
    let model_provider = non_openai_model_provider(&server);
    let codex = test_codex()
        .with_config(move |config| {
            config.model_provider = model_provider;
            set_test_compact_prompt(config);
        })
        .build(&server)
        .await?
        .codex;

    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "before unavailable handoff".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    wait_for_event(&codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    codex.submit(Op::Compact).await?;
    wait_for_event(&codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "after unavailable handoff".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    wait_for_event(&codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;

    assert_eq!(handoff_mock.requests().len(), 1);
    let requests = response_mock.requests();
    assert_eq!(requests.len(), 3);
    let follow_up = requests[2].body_json().to_string();
    assert!(follow_up.contains("<post_compact_recovery>"));
    assert!(!body_contains_text(&follow_up, CONTINUATION_NOTE_PREFIX));
    assert!(
        requests[2]
            .message_input_texts("user")
            .iter()
            .any(|text| text == "before unavailable handoff")
    );
    assert!(!follow_up.contains("<post_compact_recall>"));

    Ok(())
}

#[path = "compact_program_tests.rs"]
mod program_tests;
