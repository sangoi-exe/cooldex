use super::*;
use crate::StartThreadOptions;
use crate::ThreadManager;
use crate::ThreadStoreBuilder;
use crate::agent::child_config::apply_spawn_agent_service_tier;
use crate::agent::child_config::build_agent_resume_config;
use crate::agent::child_config::build_agent_spawn_config;
use crate::config::AgentRoleConfig;
use crate::config::DEFAULT_AGENT_MAX_DEPTH;
use crate::config::PermissionProfileSnapshot;
use crate::environment_selection::EnvironmentAttachment;
use crate::environment_selection::EnvironmentConfigOrigin;
use crate::environment_selection::TurnEnvironmentState;
use crate::function_tool::FunctionCallError;
use crate::init_state_db;
use crate::local_agent_graph_store_from_state_db;
use crate::session::UserInputMetadata;
use crate::session::session::SessionSettingsUpdate;
use crate::session::step_context::StepContext;
use crate::session::step_settings::StepSettingsUpdate;
use crate::session::tests::make_session_and_context;
use crate::session::tests::make_session_and_context_with_auth_config_home_and_rx;
use crate::session::tests::make_session_and_context_with_rx;
use crate::session::tests::update_selected_settings_for_test;
use crate::session::tests::update_turn_settings_for_test;
use crate::session::turn_context::TurnContext;
use crate::session_prefix::format_inter_agent_completion_message;
use crate::state::TaskKind;
use crate::tasks::SessionTask;
use crate::tasks::SessionTaskResult;
use crate::tools::context::ToolOutput;
use crate::tools::handlers::multi_agents_v2::FollowupTaskHandler as FollowupTaskHandlerV2;
use crate::tools::handlers::multi_agents_v2::InterruptAgentHandler;
use crate::tools::handlers::multi_agents_v2::ListAgentsHandler as ListAgentsHandlerV2;
use crate::tools::handlers::multi_agents_v2::SendMessageHandler as SendMessageHandlerV2;
use crate::tools::handlers::multi_agents_v2::SpawnAgentHandler as SpawnAgentHandlerV2;
use crate::tools::handlers::multi_agents_v2::WaitAgentHandler as WaitAgentHandlerV2;
use crate::turn_diff_tracker::TurnDiffTracker;
use codex_extension_api::empty_extension_registry;
use codex_features::Feature;
use codex_history::InitialHistory;
use codex_history::RolloutItem;
use codex_history::UserInputOrigin;
use codex_login::AuthManager;
use codex_login::CodexAuth;
use codex_model_provider::create_model_provider;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::built_in_model_providers;
use codex_models_manager::manager::ModelCatalogSettings;
use codex_models_manager::manager::StaticModelsManager;
use codex_otel::MULTI_AGENT_SPAWN_FAILURE_METRIC;
use codex_otel::MetricsClient;
use codex_otel::MetricsConfig;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::config_types::ShellEnvironmentPolicy;
use codex_protocol::items::CollabAgentTool;
use codex_protocol::items::CollabAgentToolCallItem;
use codex_protocol::items::CollabAgentToolCallStatus;
use codex_protocol::items::TurnItem;
use codex_protocol::mcp::ClientMcpExtensions;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::BaseInstructionsProvenance;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::SandboxEnforcement;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::CollabAgentRef;
use codex_protocol::protocol::ErrorEvent;
use codex_protocol::protocol::Event;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::FileSystemAccessMode;
use codex_protocol::protocol::FileSystemPath;
use codex_protocol::protocol::FileSystemSandboxEntry;
use codex_protocol::protocol::FileSystemSandboxPolicy;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::ItemStartedEvent;
use codex_protocol::protocol::NetworkSandboxPolicy;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::SandboxPolicy;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::protocol::TurnAbortedEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::turn_input::TurnInput as SubmittedTurnInput;
use codex_protocol::user_input::UserInput;
use codex_state::DirectionalThreadSpawnEdgeStatus;
use core_test_support::TempDirExt;
use futures::StreamExt;
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use opentelemetry_sdk::metrics::data::AggregatedMetrics;
use opentelemetry_sdk::metrics::data::MetricData;
use pretty_assertions::assert_eq;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const V2_ROLE_INSTRUCTIONS: &str = "Role-specific instructions for this child.";
const V2_GLOBAL_CHILD_INSTRUCTIONS: &str = "Global instructions for fresh descendants.";

fn set_agent_control(
    session: &mut crate::session::session::Session,
    control: crate::agent::LocalAgentControl,
) {
    session.services.local_agent_runtime = control.runtime.clone();
    session.services.agent_control = Arc::new(control);
}

fn invocation(
    session: Arc<crate::session::session::Session>,
    turn: Arc<TurnContext>,
    tool_name: &str,
    payload: ToolPayload,
) -> ToolInvocation {
    let step_context = StepContext::for_test(Arc::clone(&turn));
    ToolInvocation {
        session,
        step_context,
        turn,
        cancellation_token: CancellationToken::new(),
        tracker: Arc::new(Mutex::new(TurnDiffTracker::default())),
        call_id: "call-1".to_string(),
        tool_name: codex_tools::ToolName::plain(tool_name),
        source: crate::tools::context::ToolCallSource::Direct,
        payload,
        environments: Default::default(),
    }
}

fn function_payload(args: serde_json::Value) -> ToolPayload {
    ToolPayload::Function {
        arguments: args.to_string(),
    }
}

fn parse_agent_id(id: &str) -> ThreadId {
    ThreadId::from_string(id).expect("agent id should be valid")
}

async fn wait_for_recorded_user_input(thread: &crate::CodexThread, expected: &[UserInput]) {
    timeout(Duration::from_secs(5), async {
        loop {
            let event = thread
                .next_event()
                .await
                .expect("event stream should stay open");
            if let EventMsg::ItemCompleted(ItemCompletedEvent {
                item: TurnItem::UserMessage(item),
                ..
            }) = event.msg
            {
                assert_eq!(item.content, expected);
                return;
            }
        }
    })
    .await
    .expect("timed out waiting for recorded user input");
}

fn thread_manager() -> ThreadManager {
    ThreadManager::with_models_provider_for_tests(
        CodexAuth::from_api_key("dummy"),
        built_in_model_providers(/* openai_base_url */ /*openai_base_url*/ None)["openai"].clone(),
    )
}

async fn install_role_with_model_override(turn: &mut TurnContext) -> String {
    let role_name = "fork-context-role".to_string();
    tokio::fs::create_dir_all(&turn.config.codex_home)
        .await
        .expect("codex home should be created");
    let role_config_path = turn
        .config
        .codex_home
        .as_path()
        .join("fork-context-role.toml");
    tokio::fs::write(
        &role_config_path,
        r#"model = "gpt-5-role-override"
model_provider = "custom-role-provider"
model_reasoning_effort = "minimal"
"#,
    )
    .await
    .expect("role config should be written");

    let mut config = (*turn.config).clone();
    config.agent_roles.insert(
        role_name.clone(),
        AgentRoleConfig {
            description: Some("Role with model overrides".to_string()),
            config_file: Some(role_config_path),
            nickname_candidates: None,
        },
    );
    turn.config = Arc::new(config);

    role_name
}

fn set_turn_config(turn: &mut TurnContext, config: crate::config::Config) {
    turn.multi_agent_version = config.multi_agent_version_from_features();
    turn.config = Arc::new(config);
}

fn expect_text_output<T>(output: T) -> (String, Option<bool>)
where
    T: ToolOutput,
{
    let response = output.to_response_item(
        "call-1",
        &ToolPayload::Function {
            arguments: "{}".to_string(),
        },
    );
    match response {
        ResponseInputItem::FunctionCallOutput { output, .. }
        | ResponseInputItem::CustomToolCallOutput { output, .. } => {
            let content = match output.body {
                FunctionCallOutputBody::Text(text) => text,
                FunctionCallOutputBody::ContentItems(items) => {
                    codex_protocol::models::function_call_output_content_items_to_text(&items)
                        .unwrap_or_default()
                }
            };
            (content, output.success)
        }
        other => panic!("expected function output, got {other:?}"),
    }
}

#[derive(Clone, Copy)]
struct SteerableConditionalWaitTask;

impl SessionTask for SteerableConditionalWaitTask {
    fn kind(&self) -> TaskKind {
        TaskKind::Regular
    }

    fn span_name(&self) -> &'static str {
        "session_task.multi_agent_v2_wait_test"
    }

    async fn run(
        self: Arc<Self>,
        _session: Arc<crate::session::session::Session>,
        _ctx: Arc<TurnContext>,
        _input: Vec<crate::session::TurnInput>,
        cancellation_token: CancellationToken,
    ) -> SessionTaskResult {
        cancellation_token.cancelled().await;
        Ok(Default::default())
    }
}

// Merge-safety anchor: V2 conditional wait tests preserve generic mailbox wake behavior while
// proving mailbox liveness, outcome precedence, closed-receiver reconciliation, completion-body
// redaction, and retained mailbox content.
async fn multi_agent_v2_wait_fixture() -> (
    Arc<crate::session::session::Session>,
    Arc<TurnContext>,
    ThreadManager,
) {
    let (session, turn, manager, _events) = multi_agent_v2_wait_fixture_with_events().await;
    (session, turn, manager)
}

async fn multi_agent_v2_wait_fixture_with_events() -> (
    Arc<crate::session::session::Session>,
    Arc<TurnContext>,
    ThreadManager,
    async_channel::Receiver<Event>,
) {
    let (mut session, mut turn, events) = make_session_and_context_with_rx().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    {
        let session = Arc::get_mut(&mut session).expect("fixture session should be uniquely owned");
        set_agent_control(session, manager.agent_control());
        session.thread_id = root.thread_id;
    }
    {
        let turn = Arc::get_mut(&mut turn).expect("fixture turn should be uniquely owned");
        let mut config = (*turn.config).clone();
        config
            .features
            .enable(Feature::MultiAgentV2)
            .expect("test config should allow feature update");
        set_turn_config(turn, config);
    }
    (session, turn, manager, events)
}

async fn spawn_multi_agent_v2_wait_target(
    session: &Arc<crate::session::session::Session>,
    turn: &Arc<TurnContext>,
    task_name: &str,
) -> ThreadId {
    spawn_multi_agent_v2_wait_target_with_role(session, turn, task_name, None)
        .await
        .0
}

async fn spawn_multi_agent_v2_wait_target_with_role(
    session: &Arc<crate::session::session::Session>,
    turn: &Arc<TurnContext>,
    task_name: &str,
    role: Option<&str>,
) -> (ThreadId, Option<String>) {
    let mut args = json!({
        "message": format!("boot {task_name}"),
        "task_name": task_name,
    });
    if let Some(role) = role {
        args["agent_type"] = json!(role);
        args["fork_turns"] = json!("none");
    }
    let output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(args),
        ))
        .await
        .expect("spawn worker");
    let (content, _) = expect_text_output(output);
    let result: serde_json::Value =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let nickname = result["nickname"].as_str().map(str::to_owned);
    let thread_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, task_name)
        .await
        .expect("spawned task should resolve");
    (thread_id, nickname)
}

async fn complete_multi_agent_v2_wait_target(
    manager: &ThreadManager,
    agent_id: ThreadId,
    final_message: &str,
) {
    let thread = manager
        .get_thread(agent_id)
        .await
        .expect("worker thread should exist");
    let child_turn = thread.session.new_default_turn().await;
    thread
        .session
        .send_event(
            child_turn.as_ref(),
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: child_turn.sub_id.clone(),
                started_at: None,
                last_agent_message: Some(final_message.to_string()),
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            }),
        )
        .await;
}

async fn error_multi_agent_v2_wait_target(
    manager: &ThreadManager,
    agent_id: ThreadId,
    error_message: &str,
) {
    let thread = manager
        .get_thread(agent_id)
        .await
        .expect("worker thread should exist");
    let child_turn = thread.session.new_default_turn().await;
    thread
        .session
        .send_event(
            child_turn.as_ref(),
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: child_turn.sub_id.clone(),
                started_at: None,
                last_agent_message: None,
                error: Some(ErrorEvent {
                    misalignment: None,
                    message: error_message.to_string(),
                    codex_error_info: None,
                }),
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            }),
        )
        .await;
}

async fn enqueue_multi_agent_v2_wait_mailbox(
    session: &Arc<crate::session::session::Session>,
    sender: AgentPath,
    body: &str,
) {
    session
        .input_queue
        .enqueue_mailbox_communication(
            InterAgentCommunication::new(
                sender,
                AgentPath::root(),
                Vec::new(),
                body.to_string(),
                /*trigger_turn*/ false,
            )
            .into(),
            Default::default(),
        )
        .await;
}

async fn next_completed_wait_lifecycle(
    events: &async_channel::Receiver<Event>,
) -> CollabAgentToolCallItem {
    timeout(Duration::from_secs(1), async {
        loop {
            let event = events.recv().await.expect("event stream should stay open");
            if let EventMsg::ItemCompleted(ItemCompletedEvent {
                item: TurnItem::CollabAgentToolCall(item),
                ..
            }) = event.msg
                && item.tool == CollabAgentTool::Wait
            {
                return item;
            }
        }
    })
    .await
    .expect("timed out waiting for completed wait lifecycle item")
}

async fn next_started_wait_lifecycle(
    events: &async_channel::Receiver<Event>,
) -> CollabAgentToolCallItem {
    timeout(Duration::from_secs(1), async {
        loop {
            let event = events.recv().await.expect("event stream should stay open");
            if let EventMsg::ItemStarted(ItemStartedEvent {
                item: TurnItem::CollabAgentToolCall(item),
                ..
            }) = event.msg
                && item.tool == CollabAgentTool::Wait
            {
                return item;
            }
        }
    })
    .await
    .expect("timed out waiting for started wait lifecycle item")
}

#[derive(Debug, Deserialize)]
struct ListAgentsResult {
    agents: Vec<ListedAgentResult>,
}

#[derive(Debug, Deserialize)]
struct ListedAgentResult {
    agent_name: String,
    agent_status: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct InterruptAgentResult {
    previous_status: AgentStatus,
}

#[tokio::test]
async fn handler_rejects_non_function_payloads() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        ToolPayload::Custom {
            input: "hello".to_string(),
        },
    );
    let Err(err) = SpawnAgentHandler::default().handle(invocation).await else {
        panic!("payload should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "collab handler received unsupported payload".to_string()
        )
    );
}

#[tokio::test]
async fn spawn_agent_rejects_empty_message() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({"message": "   "})),
    );
    let Err(err) = SpawnAgentHandler::default().handle(invocation).await else {
        panic!("empty message should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel("Empty message can't be sent to an agent".to_string())
    );
}

#[tokio::test]
async fn spawn_agent_rejects_when_message_and_items_are_both_set() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({
            "message": "hello",
            "items": [{"type": "mention", "name": "drive", "path": "app://drive"}]
        })),
    );
    let Err(err) = SpawnAgentHandler::default().handle(invocation).await else {
        panic!("message+items should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "Provide either message or items, but not both".to_string()
        )
    );
}

#[tokio::test]
async fn spawn_agent_limit_failure_emits_bounded_metric() {
    let metrics = MetricsClient::new(
        MetricsConfig::in_memory(
            "test",
            "codex-core",
            env!("CARGO_PKG_VERSION"),
            InMemoryMetricExporter::default(),
        )
        .with_runtime_reader(),
    )
    .expect("create in-memory metrics client");
    let (mut session, mut turn) = make_session_and_context().await;
    turn.session_telemetry = turn.session_telemetry.clone().with_metrics(metrics.clone());
    let mut config = (*turn.config).clone();
    config.agent_max_threads = Some(0);
    config.apps_mcp_product_sku = Some("codex".to_string());
    turn.config = Arc::new(config);
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());

    let Err(err) = SpawnAgentHandler::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({"message": "inspect this repo"})),
        ))
        .await
    else {
        panic!("spawn_agent should respect the thread limit");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "collab spawn failed: agent thread limit reached".to_string()
        )
    );

    let snapshot = metrics.snapshot().expect("snapshot spawn metrics");
    let failure_metric = snapshot
        .scope_metrics()
        .flat_map(opentelemetry_sdk::metrics::data::ScopeMetrics::metrics)
        .find(|metric| metric.name() == MULTI_AGENT_SPAWN_FAILURE_METRIC)
        .expect("spawn failure metric");
    let AggregatedMetrics::U64(MetricData::Sum(sum)) = failure_metric.data() else {
        panic!("expected spawn failure counter");
    };
    let points = sum.data_points().collect::<Vec<_>>();
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].value(), 1);
    assert_eq!(
        points[0]
            .attributes()
            .map(|attribute| (
                attribute.key.as_str().to_string(),
                attribute.value.as_str().to_string(),
            ))
            .collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            ("detail".to_string(), "registry_capacity".to_string()),
            ("error_kind".to_string(), "agent_limit_reached".to_string()),
            ("fork_mode".to_string(), "none".to_string()),
            ("multi_agent_version".to_string(), "v1".to_string()),
            ("product_sku".to_string(), "codex".to_string()),
            ("reason".to_string(), "limit_reached".to_string()),
        ])
    );
}

#[tokio::test]
async fn spawn_agent_uses_explorer_role_and_preserves_approval_policy() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        agent_id: String,
        nickname: Option<String>,
    }

    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let mut config = (*turn.config).clone();
    let provider_info = ModelProviderInfo {
        name: "Custom".to_string(),
        base_url: Some("http://localhost:8123/v1".to_string()),
        requires_openai_auth: false,
        ..Default::default()
    };
    config.model_provider_id = "custom".to_string();
    config.model_provider = provider_info.clone();
    config
        .model_providers
        .insert("custom".to_string(), provider_info.clone());
    config
        .permissions
        .approval_policy
        .set(AskForApproval::OnRequest)
        .expect("approval policy should be set");
    turn.provider = create_model_provider(provider_info, turn.auth_manager.clone());
    turn.config = Arc::new(config);

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({
            "message": "inspect this repo",
            "agent_type": "explorer"
        })),
    );
    let output = SpawnAgentHandler::default()
        .handle(invocation)
        .await
        .expect("spawn_agent should succeed");
    let (content, _) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let agent_id = parse_agent_id(&result.agent_id);
    assert!(
        result
            .nickname
            .as_deref()
            .is_some_and(|nickname| !nickname.is_empty())
    );
    let snapshot = manager
        .get_thread(agent_id)
        .await
        .expect("spawned agent thread should exist")
        .config_snapshot()
        .await;
    assert_eq!(snapshot.approval_policy, AskForApproval::OnRequest);
    assert_eq!(snapshot.model_provider_id, "custom");
}

#[tokio::test]
async fn spawn_agent_fork_context_rejects_agent_type_override() {
    let (mut session, mut turn) = make_session_and_context().await;
    let role_name = install_role_with_model_override(&mut turn).await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let err = SpawnAgentHandler::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "agent_type": role_name,
                "fork_context": true
            })),
        ))
        .await
        .err()
        .expect("fork_context should reject agent_type overrides");

    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "Full-history forked agents inherit the parent agent type; omit agent_type, or spawn without a full-history fork.".to_string(),
        )
    );
}

#[tokio::test]
async fn multi_agent_v2_full_history_rejects_every_identity_override_before_spawn() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    let mut turn = turn;
    turn.config = Arc::new(config);
    turn.multi_agent_version = codex_protocol::protocol::MultiAgentVersion::V2;

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    for (field, value) in [
        ("agent_type", json!("")),
        ("model", json!("")),
        ("reasoning_effort", json!("high")),
        ("service_tier", json!("")),
    ] {
        let mut arguments = json!({
            "message": "inspect this repo",
            "task_name": format!("reject_{field}"),
        });
        arguments[field] = value;
        let err = SpawnAgentHandlerV2::default()
            .handle(invocation(
                Arc::clone(&session),
                Arc::clone(&turn),
                "spawn_agent",
                function_payload(arguments),
            ))
            .await
            .err()
            .expect("default full-history fork should reject identity overrides");

        assert_eq!(
            err,
            FunctionCallError::RespondToModel(format!(
                "Full-history forks inherit agent_type, model, reasoning_effort, and service_tier from the parent; remove these identity overrides ({field}) or set fork_turns to none"
            ))
        );
    }
    assert_eq!(manager.captured_ops().len(), 0);
}

#[tokio::test]
async fn multi_agent_v2_full_history_rejects_oversized_usage_hint_before_spawn() {
    let (mut session, mut turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.root_agent_usage_hint_text = Some(format!("{}x", "é".repeat(20_000)));
    set_turn_config(&mut turn, config.clone());
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new(config))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;

    let err = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "oversized_usage_hint"
            })),
        ))
        .await
        .err()
        .expect("full-history spawn must reject an oversized captured usage hint");
    let FunctionCallError::RespondToModel(message) = err else {
        panic!("expected a model-visible spawn error");
    };
    assert!(message.contains("agent_usage_hint_binding"));
    assert!(message.contains("10000-token limit"));
    assert!(message.contains("10001 estimated tokens"));
    assert_eq!(manager.captured_ops().len(), 0);
}

#[tokio::test]
// Merge-safety anchor: public V2 full-history spawn compares the invoking step's captured hint
// identity, not an ordinary Resolve snapshot that would hide a child-side hint re-resolution.
async fn multi_agent_v2_full_history_child_matches_parent_identity() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        task_name: String,
    }

    let (_session, turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.base_instructions = Some("custom parent base instructions".to_string());
    config.base_instructions_provenance = Some(BaseInstructionsProvenance::Custom);
    config.multi_agent_v2.root_agent_usage_hint_text =
        Some("public parent root guidance".to_string());
    config.multi_agent_v2.subagent_usage_hint_text =
        Some("public child subagent guidance".to_string());
    let mut turn = turn;
    set_turn_config(&mut turn, config.clone());
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new(config))
        .await
        .expect("root thread should start");
    let session = Arc::clone(&root.thread.session);
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    assert_eq!(
        session.get_base_instructions().await.provenance,
        Some(BaseInstructionsProvenance::Custom)
    );
    let expected_identity = session
        .full_history_agent_identity_snapshot(step_context.as_ref())
        .await;

    let output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "identity_child"
            })),
        ))
        .await
        .expect("full-history spawn should succeed");
    let (content, _) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let child_thread_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(
            session.thread_id,
            &turn.session_source,
            result.task_name.as_str(),
        )
        .await
        .expect("spawned task name should resolve");
    let actual_identity = manager
        .get_thread(child_thread_id)
        .await
        .expect("spawned child should exist")
        .session
        .agent_identity_snapshot()
        .await;

    assert_eq!(actual_identity, expected_identity);
}

#[tokio::test]
async fn multi_agent_v2_full_history_bypasses_unresolvable_child_defaults() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        task_name: String,
    }

    let (_session, mut turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.base_instructions = Some("custom parent base instructions".to_string());
    config.base_instructions_provenance = Some(BaseInstructionsProvenance::Custom);
    config.agent_default_subagent_model = Some("unresolvable-child-model".to_string());
    config.agent_default_subagent_reasoning_effort = Some(ReasoningEffort::Custom(
        "unresolvable-child-effort".to_string(),
    ));
    set_turn_config(&mut turn, config.clone());
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new(config))
        .await
        .expect("root thread should start");
    let session = Arc::clone(&root.thread.session);
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    assert_eq!(
        session.get_base_instructions().await.provenance,
        Some(BaseInstructionsProvenance::Custom)
    );
    let expected_identity = session
        .full_history_agent_identity_snapshot(step_context.as_ref())
        .await;

    let output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "identity_without_child_defaults"
            })),
        ))
        .await
        .expect("full-history spawn should not resolve child-only defaults");
    let (content, _) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let child_thread_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(
            session.thread_id,
            &turn.session_source,
            result.task_name.as_str(),
        )
        .await
        .expect("spawned task name should resolve");

    assert_eq!(
        manager
            .get_thread(child_thread_id)
            .await
            .expect("spawned child should exist")
            .session
            .agent_identity_snapshot()
            .await,
        expected_identity
    );
}

fn service_tier_test_catalog() -> codex_protocol::openai_models::ModelsResponse {
    let mut catalog = codex_models_manager::bundled_models_response().expect("bundled models");
    let mut model = catalog
        .models
        .iter()
        .find(|model| model.slug == "gpt-5.5")
        .expect("current model")
        .clone();
    model.slug = "test-model-without-fast".to_string();
    model.service_tiers.clear();
    model.additional_speed_tiers.clear();
    model.default_service_tier = None;
    catalog.models.push(model);
    catalog
}

#[tokio::test]
async fn spawn_agent_service_tier_uses_root_preference_when_root_model_cannot_support_it() {
    let (_session, turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config.model = Some("test-model-without-fast".to_string());
    config.model_catalog = Some(service_tier_test_catalog());
    config.service_tier = Some(ServiceTier::Fast.request_value().to_string());
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("root thread should start");
    assert_eq!(root.thread.config_snapshot().await.service_tier, None);

    config.model = Some("gpt-5.5".to_string());
    apply_spawn_agent_service_tier(root.thread.session.as_ref(), &mut config)
        .await
        .expect("root preference should be resolved against the child model");

    assert_eq!(
        config.service_tier,
        Some(ServiceTier::Fast.request_value().to_string())
    );
}

#[tokio::test]
async fn spawn_agent_service_tier_inheritance_uses_root_preference_and_child_model() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        agent_id: String,
    }

    {
        let (mut session, turn) = make_session_and_context().await;
        let mut turn = turn
            .with_model("gpt-5.5".to_string(), &session.services.models_manager)
            .await;
        let mut config = (*turn.config).clone();
        config.model_catalog = Some(service_tier_test_catalog());
        config.service_tier = Some(ServiceTier::Fast.request_value().to_string());
        turn.config = Arc::new(config);
        let manager = thread_manager();
        let root = manager
            .start_thread(StartThreadOptions::new((*turn.config).clone()))
            .await
            .expect("root thread should start");
        set_agent_control(
            &mut session,
            root.thread
                .session
                .services
                .local_agent_runtime
                .control(root.thread.session.session_id()),
        );
        session.services.models_manager = Arc::new(StaticModelsManager::new(
            /*auth_manager*/ None,
            service_tier_test_catalog(),
            codex_models_manager::ModelOrigin::ExplicitConfig,
        ));
        session.thread_id = root.thread_id;

        let output = SpawnAgentHandler::default()
            .handle(invocation(
                Arc::new(session),
                Arc::new(turn),
                "spawn_agent",
                function_payload(json!({"message": "inspect this repo"})),
            ))
            .await
            .expect("spawn_agent should inherit a supported parent service tier");
        let (content, _) = expect_text_output(output);
        let result: SpawnAgentResult =
            serde_json::from_str(&content).expect("spawn_agent result should be json");
        let snapshot = manager
            .get_thread(parse_agent_id(&result.agent_id))
            .await
            .expect("spawned agent thread should exist")
            .config_snapshot()
            .await;

        assert_eq!(
            snapshot.service_tier,
            Some(ServiceTier::Fast.request_value().to_string())
        );
    }

    {
        let (mut session, turn) = make_session_and_context().await;
        let mut turn = turn
            .with_model("gpt-5.5".to_string(), &session.services.models_manager)
            .await;
        let mut config = (*turn.config).clone();
        config.model_catalog = Some(service_tier_test_catalog());
        config.service_tier = Some(ServiceTier::Fast.request_value().to_string());
        turn.config = Arc::new(config);
        let manager = thread_manager();
        let root = manager
            .start_thread(StartThreadOptions::new((*turn.config).clone()))
            .await
            .expect("root thread should start");
        set_agent_control(
            &mut session,
            root.thread
                .session
                .services
                .local_agent_runtime
                .control(root.thread.session.session_id()),
        );
        session.services.models_manager = Arc::new(StaticModelsManager::new(
            /*auth_manager*/ None,
            service_tier_test_catalog(),
            codex_models_manager::ModelOrigin::ExplicitConfig,
        ));
        session.thread_id = root.thread_id;

        let output = SpawnAgentHandler::default()
            .handle(invocation(
                Arc::new(session),
                Arc::new(turn),
                "spawn_agent",
                function_payload(json!({
                    "message": "inspect this repo",
                    "model": "test-model-without-fast"
                })),
            ))
            .await
            .expect("spawn_agent should clear unsupported inherited service tier");
        let (content, _) = expect_text_output(output);
        let result: SpawnAgentResult =
            serde_json::from_str(&content).expect("spawn_agent result should be json");
        let snapshot = manager
            .get_thread(parse_agent_id(&result.agent_id))
            .await
            .expect("spawned agent thread should exist")
            .config_snapshot()
            .await;

        assert_eq!(snapshot.service_tier, None);
    }

    {
        let (mut session, mut turn) = make_session_and_context().await;
        tokio::fs::create_dir_all(&turn.config.codex_home)
            .await
            .expect("codex home should be created");
        let role_config_path = turn
            .config
            .codex_home
            .as_path()
            .join("service-tier-role.toml");
        tokio::fs::write(
            &role_config_path,
            r#"model = "gpt-5.5"
service_tier = "priority"
"#,
        )
        .await
        .expect("role config should be written");

        let role_name = "service-tier-role".to_string();
        let mut config = (*turn.config).clone();
        config.agent_roles.insert(
            role_name.clone(),
            AgentRoleConfig {
                description: Some("Role with a child service tier".to_string()),
                config_file: Some(role_config_path),
                nickname_candidates: None,
            },
        );
        turn.config = Arc::new(config);
        let manager = thread_manager();
        let root = manager
            .start_thread(StartThreadOptions::new((*turn.config).clone()))
            .await
            .expect("root thread should start");
        set_agent_control(&mut session, manager.agent_control());
        session.thread_id = root.thread_id;

        let output = SpawnAgentHandler::default()
            .handle(invocation(
                Arc::new(session),
                Arc::new(turn),
                "spawn_agent",
                function_payload(json!({
                    "message": "inspect this repo",
                    "agent_type": role_name
                })),
            ))
            .await
            .expect("spawn_agent should ignore the child role service tier");
        let (content, _) = expect_text_output(output);
        let result: SpawnAgentResult =
            serde_json::from_str(&content).expect("spawn_agent result should be json");
        let snapshot = manager
            .get_thread(parse_agent_id(&result.agent_id))
            .await
            .expect("spawned agent thread should exist")
            .config_snapshot()
            .await;

        assert_eq!(snapshot.service_tier, None);
    }
}

#[tokio::test]
async fn spawn_agent_role_service_tier_cannot_override_root_preference() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        agent_id: String,
    }

    let (mut session, turn) = make_session_and_context().await;
    let mut turn = turn
        .with_model("gpt-5.5".to_string(), &session.services.models_manager)
        .await;
    tokio::fs::create_dir_all(&turn.config.codex_home)
        .await
        .expect("codex home should be created");
    let role_config_path = turn.config.codex_home.as_path().join("tiered-role.toml");
    tokio::fs::write(
        &role_config_path,
        r#"model = "gpt-5.5"
service_tier = "turbo"
"#,
    )
    .await
    .expect("role config should be written");

    let role_name = "tiered-role".to_string();
    let mut config = (*turn.config).clone();
    config.service_tier = Some(ServiceTier::Fast.request_value().to_string());
    config.agent_roles.insert(
        role_name.clone(),
        AgentRoleConfig {
            description: Some("Role with an unsupported child tier".to_string()),
            config_file: Some(role_config_path),
            nickname_candidates: None,
        },
    );
    turn.config = Arc::new(config);
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(
        &mut session,
        root.thread
            .session
            .services
            .local_agent_runtime
            .control(root.thread.session.session_id()),
    );
    session.thread_id = root.thread_id;

    let output = SpawnAgentHandler::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "agent_type": role_name
            })),
        ))
        .await
        .expect("spawn_agent should fall back to the supported parent tier");
    let (content, _) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let snapshot = manager
        .get_thread(parse_agent_id(&result.agent_id))
        .await
        .expect("spawned agent thread should exist")
        .config_snapshot()
        .await;

    assert_eq!(
        snapshot.service_tier,
        Some(ServiceTier::Fast.request_value().to_string())
    );
}

#[tokio::test]
async fn spawn_agent_full_history_fork_inherits_root_service_tier() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        agent_id: String,
    }

    let (mut session, turn) = make_session_and_context().await;
    let mut turn = turn
        .with_model("gpt-5.5".to_string(), &session.services.models_manager)
        .await;
    let mut config = (*turn.config).clone();
    config.service_tier = Some(ServiceTier::Fast.request_value().to_string());
    turn.config = Arc::new(config);
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(
        &mut session,
        root.thread
            .session
            .services
            .local_agent_runtime
            .control(root.thread.session.session_id()),
    );
    session.thread_id = root.thread_id;

    let output = SpawnAgentHandler::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "fork_context": true
            })),
        ))
        .await
        .expect("full-history fork should inherit the root service tier");
    let (content, _) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let snapshot = manager
        .get_thread(parse_agent_id(&result.agent_id))
        .await
        .expect("spawned agent thread should exist")
        .config_snapshot()
        .await;

    assert_eq!(
        snapshot.service_tier,
        Some(ServiceTier::Fast.request_value().to_string())
    );
}

// Merge-safety anchor: V2 tier fixtures use a recognized priority-capable model without a default tier so explicit selection and parent inheritance remain observable.
#[tokio::test]
async fn multi_agent_v2_spawn_without_history_accepts_explicit_service_tier() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        task_name: String,
    }

    let (mut session, turn) = make_session_and_context().await;
    let mut turn = turn
        .with_model("gpt-5.5".to_string(), &session.services.models_manager)
        .await;
    let mut config = (*turn.config).clone();
    config.service_tier = None;
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    assert_eq!(root.thread.config_snapshot().await.service_tier, None);
    set_agent_control(
        &mut session,
        root.thread
            .session
            .services
            .local_agent_runtime
            .control(root.thread.session.session_id()),
    );
    session.thread_id = root.thread_id;
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "fresh_with_tier",
                "fork_turns": "none",
                "service_tier": ServiceTier::Fast.request_value()
            })),
        ))
        .await
        .expect("multi-agent v2 spawn without history should accept explicit service tier");
    let (content, _) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let child_thread_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(
            session.thread_id,
            &turn.session_source,
            result.task_name.as_str(),
        )
        .await
        .expect("spawned task name should resolve");
    let snapshot = manager
        .get_thread(child_thread_id)
        .await
        .expect("spawned agent thread should exist")
        .config_snapshot()
        .await;

    assert_eq!(
        snapshot.service_tier,
        Some(ServiceTier::Fast.request_value().to_string())
    );
    let rejected = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "fresh_with_invalid_tier",
                "fork_turns": "none",
                "service_tier": "unsupported-test-tier"
            })),
        ))
        .await;
    let Err(FunctionCallError::RespondToModel(message)) = rejected else {
        panic!("unsupported explicit tier must be rejected before child startup");
    };
    assert!(
        message
            .contains("Service tier `unsupported-test-tier` is not supported for model `gpt-5.5`")
    );
}

#[tokio::test]
async fn multi_agent_v2_full_history_fork_inherits_effective_parent_service_tier() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        task_name: String,
    }

    let (mut session, turn) = make_session_and_context().await;
    let mut turn = turn
        .with_model("gpt-5.5".to_string(), &session.services.models_manager)
        .await;
    let mut config = (*turn.config).clone();
    config.service_tier = Some(ServiceTier::Fast.request_value().to_string());
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    session.services.local_agent_runtime = root.thread.session.services.local_agent_runtime.clone();
    session.services.agent_control = root.thread.session.services.agent_control.clone();
    session.thread_id = root.thread_id;
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "full_history_with_tier"
            })),
        ))
        .await
        .expect("multi-agent v2 full-history fork should inherit the root service tier");
    let (content, _) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let child_thread_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(
            session.thread_id,
            &turn.session_source,
            result.task_name.as_str(),
        )
        .await
        .expect("spawned task name should resolve");
    let snapshot = manager
        .get_thread(child_thread_id)
        .await
        .expect("spawned agent thread should exist")
        .config_snapshot()
        .await;

    assert_eq!(snapshot.service_tier, Some("priority".to_string()));
}

#[tokio::test]
async fn multi_agent_v2_spawn_without_history_allows_agent_type_override() {
    let (mut session, mut turn) = make_session_and_context().await;
    let role_name = install_role_with_model_override(&mut turn).await;
    let role_path = turn.config.agent_roles[&role_name]
        .config_file
        .clone()
        .expect("role config path");
    let mut role_contents = tokio::fs::read_to_string(&role_path)
        .await
        .expect("read role config");
    role_contents.push_str(
        "\n[features.multi_agent_v2]\nsubagent_instructions_file = \"role-instructions.md\"\n",
    );
    tokio::fs::write(&role_path, role_contents)
        .await
        .expect("write role instruction override");
    tokio::fs::write(
        turn.config.codex_home.join("role-instructions.md"),
        V2_ROLE_INSTRUCTIONS,
    )
    .await
    .expect("write role instructions");
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.subagent_instructions = Some(Arc::from(V2_GLOBAL_CHILD_INSTRUCTIONS));
    let mut turn = turn;
    turn.config = Arc::new(config);
    turn.multi_agent_version = codex_protocol::protocol::MultiAgentVersion::V2;
    let parent_provider_id = turn.config.model_provider_id.clone();

    let output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "fresh_agent",
                "agent_type": role_name,
                "fork_turns": "none"
            })),
        ))
        .await
        .expect("fresh agent should allow agent_type overrides");
    let (content, _) = expect_text_output(output);
    let result: serde_json::Value =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    assert_eq!(result["task_name"], "/root/fresh_agent");
    let agent_id = manager
        .captured_ops()
        .into_iter()
        .map(|(thread_id, _)| thread_id)
        .find(|thread_id| *thread_id != root.thread_id)
        .expect("spawned agent should receive an op");
    let child = manager
        .get_thread(agent_id)
        .await
        .expect("spawned agent thread should exist");
    let snapshot = child.config_snapshot().await;

    assert_eq!(snapshot.model, "gpt-5-role-override");
    assert_eq!(snapshot.model_provider_id, parent_provider_id);
    assert_eq!(snapshot.reasoning_effort, Some(ReasoningEffort::Minimal));
    assert_eq!(
        child.session.get_base_instructions().await,
        BaseInstructions {
            text: V2_ROLE_INSTRUCTIONS.to_string(),
            provenance: Some(BaseInstructionsProvenance::Custom),
        }
    );
    assert_eq!(
        child
            .session
            .get_config()
            .await
            .multi_agent_v2
            .subagent_instructions
            .as_deref(),
        Some(V2_GLOBAL_CHILD_INSTRUCTIONS)
    );
}

#[tokio::test]
async fn spawn_agent_returns_agent_id_without_task_name() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());

    let output = SpawnAgentHandler::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: serde_json::Value =
        serde_json::from_str(&content).expect("spawn_agent result should be json");

    assert!(result["agent_id"].is_string());
    assert!(result.get("task_name").is_none());
    assert!(result.get("nickname").is_some());
    assert_eq!(success, Some(true));
}

#[tokio::test]
async fn multi_agent_v2_spawn_requires_task_name() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({
            "message": "inspect this repo"
        })),
    );
    let Err(err) = SpawnAgentHandlerV2::default().handle(invocation).await else {
        panic!("missing task_name should be rejected");
    };
    let FunctionCallError::RespondToModel(message) = err else {
        panic!("missing task_name should surface as a model-facing error");
    };
    assert!(message.contains("missing field `task_name`"));
}

#[tokio::test]
async fn multi_agent_v2_spawn_rejects_legacy_items_field() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({
            "message": "inspect this repo",
            "items": [{"type": "text", "text": "inspect this repo"}],
            "task_name": "worker"
        })),
    );
    let Err(err) = SpawnAgentHandlerV2::default().handle(invocation).await else {
        panic!("legacy items field should be rejected");
    };
    let FunctionCallError::RespondToModel(message) = err else {
        panic!("legacy items field should surface as a model-facing error");
    };
    assert!(message.contains("unknown field `items`"));
}

#[tokio::test]
async fn spawn_agent_errors_when_manager_dropped() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({"message": "hello"})),
    );
    let Err(err) = SpawnAgentHandler::default().handle(invocation).await else {
        panic!("spawn should fail without a manager");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel("collab manager unavailable".to_string())
    );
}

#[tokio::test]
async fn multi_agent_v2_spawn_returns_path_and_send_message_accepts_relative_path() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        task_name: String,
        nickname: Option<String>,
    }

    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    // V2 tools and model context must use the controller's tree, even when the
    // caller's local runtime has no registry entries.
    session.services.local_agent_runtime = crate::agent::LocalAgentControl::default().runtime;

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    let spawn_output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "encrypted-spawn-message",
                "task_name": "test_process"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");
    let (content, _) = expect_text_output(spawn_output);
    let spawn_result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn result should parse");
    assert_eq!(spawn_result.task_name, "/root/test_process");
    assert_eq!(spawn_result.nickname, None);

    let child_thread_id = session
        .services
        .agent_control
        .resolve(
            session.thread_id,
            turn.parent_thread_id,
            &turn.session_source,
            "test_process",
        )
        .await
        .expect("relative path should resolve");
    let child_snapshot = manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist")
        .config_snapshot()
        .await;
    assert_eq!(
        child_snapshot.session_source.get_agent_path().as_deref(),
        Some("/root/test_process")
    );
    assert!(manager.captured_ops().iter().any(|(id, op)| {
        *id == child_thread_id
            && matches!(
                op,
                Op::InterAgentCommunication { communication, .. }
                    if communication.author == AgentPath::root()
                        && communication.recipient.as_str() == "/root/test_process"
                        && communication.other_recipients.is_empty()
                        && communication.content.is_empty()
                        && communication.encrypted_content.as_deref() == Some("encrypted-spawn-message")
                        && communication.trigger_turn
            )
    }));

    let step_context = StepContext::for_test(Arc::clone(&turn));
    let world_state = session
        .build_world_state_for_step(&step_context, /*new_window*/ true)
        .await
        .expect("world state should build");
    assert_eq!(
        world_state.render_full().0.into_object()["environments"]["subagents"],
        json!(r#"<agent name="/root/test_process" />"#),
    );

    SendMessageHandlerV2
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "send_message",
            function_payload(json!({
                "target": "test_process",
                "message": "encrypted-send-message"
            })),
        ))
        .await
        .expect("send_message should accept v2 path");

    assert!(manager.captured_ops().iter().any(|(id, op)| {
        *id == child_thread_id
            && matches!(
                op,
                Op::InterAgentCommunication { communication, .. }
                    if communication.author == AgentPath::root()
                        && communication.recipient.as_str() == "/root/test_process"
                        && communication.other_recipients.is_empty()
                        && communication.content.is_empty()
                        && communication.encrypted_content.as_deref() == Some("encrypted-send-message")
                        && !communication.trigger_turn
            )
    }));
}

#[tokio::test]
async fn multi_agent_v2_spawn_rejects_legacy_fork_context() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let err = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "worker",
                "fork_context": true
            })),
        ))
        .await
        .err()
        .expect("legacy fork_context should be rejected");

    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "fork_context is not supported in MultiAgentV2; use fork_turns instead".to_string()
        )
    );
}

// Merge-safety anchor: positive numeric turn counts remain invalid V2 input.
#[test_case::test_case("banana"; "invalid string")]
#[test_case::test_case("0"; "zero turns")]
#[test_case::test_case("1"; "positive turns")]
#[tokio::test]
async fn multi_agent_v2_spawn_rejects_invalid_fork_turns_string(fork_turns: &str) {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let err = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "worker",
                "fork_turns": fork_turns
            })),
        ))
        .await
        .err()
        .expect("invalid fork_turns should be rejected");

    assert_eq!(
        err,
        FunctionCallError::RespondToModel("fork_turns must be `none` or `all`".to_string())
    );
}

#[tokio::test]
async fn multi_agent_v2_send_message_accepts_root_target_from_child() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;

    let child_path = AgentPath::try_from("/root/worker").expect("agent path");
    let child_thread_id = session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .spawn_agent_with_metadata(
            (*turn.config).clone(),
            vec![UserInput::Text {
                text: "inspect this repo".to_string(),
                text_elements: Vec::new(),
            }],
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: root.thread_id,
                depth: 1,
                agent_path: Some(child_path.clone()),
                agent_nickname: None,
                agent_role: None,
            }),
            crate::agent::types::SpawnAgentOptions::default(),
        )
        .await
        .expect("worker spawn should succeed")
        .thread_id;
    session.thread_id = child_thread_id;
    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: root.thread_id,
        depth: 1,
        agent_path: Some(child_path.clone()),
        agent_nickname: None,
        agent_role: None,
    });

    SendMessageHandlerV2
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "send_message",
            function_payload(json!({
                "target": "/root",
                "message": "encrypted-done"
            })),
        ))
        .await
        .expect("send_message should accept the root agent path");

    assert!(manager.captured_ops().iter().any(|(id, op)| {
        *id == root.thread_id
            && matches!(
                op,
                Op::InterAgentCommunication { communication, .. }
                    if communication.author == child_path
                        && communication.recipient == AgentPath::root()
                        && communication.other_recipients.is_empty()
                        && communication.content.is_empty()
                        && communication.encrypted_content.as_deref() == Some("encrypted-done")
                        && !communication.trigger_turn
            )
    }));
}

#[tokio::test]
async fn multi_agent_v2_followup_task_rejects_root_target_from_child() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;

    let child_path = AgentPath::try_from("/root/worker").expect("agent path");
    let child_thread_id = session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .spawn_agent_with_metadata(
            (*turn.config).clone(),
            vec![UserInput::Text {
                text: "inspect this repo".to_string(),
                text_elements: Vec::new(),
            }],
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: root.thread_id,
                depth: 1,
                agent_path: Some(child_path.clone()),
                agent_nickname: None,
                agent_role: None,
            }),
            crate::agent::types::SpawnAgentOptions::default(),
        )
        .await
        .expect("worker spawn should succeed")
        .thread_id;
    session.thread_id = child_thread_id;
    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: root.thread_id,
        depth: 1,
        agent_path: Some(child_path),
        agent_nickname: None,
        agent_role: None,
    });

    let Err(err) = FollowupTaskHandlerV2
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "followup_task",
            function_payload(json!({
                "target": "/root",
                "message": "run this",
            })),
        ))
        .await
    else {
        panic!("followup_task should reject the root target");
    };

    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "Follow-up tasks can't target the root agent".to_string()
        )
    );
    let root_ops = manager
        .captured_ops()
        .into_iter()
        .filter_map(|(id, op)| (id == root.thread_id).then_some(op))
        .collect::<Vec<_>>();
    assert!(!root_ops.iter().any(|op| matches!(op, Op::Interrupt)));
    assert!(
        !root_ops
            .iter()
            .any(|op| matches!(op, Op::InterAgentCommunication { .. }))
    );
}

// Merge-safety anchor: V2 list output redacts only completed final-response bodies; canonical
// lifecycle status remains available to internal control-plane consumers.
#[tokio::test]
async fn multi_agent_v2_list_agents_returns_completed_status() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config);

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    let spawn_output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");
    let _ = expect_text_output(spawn_output);

    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker path should resolve");
    let child_thread = manager
        .get_thread(agent_id)
        .await
        .expect("child thread should exist");
    let child_turn = child_thread.session.new_default_turn().await;
    let final_message = "UNMISTAKABLY_SENSITIVE_LIST_AGENTS_FINAL_RESPONSE_BODY_".repeat(2048);
    child_thread
        .session
        .send_event(
            child_turn.as_ref(),
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: child_turn.sub_id.clone(),
                started_at: None,
                last_agent_message: Some(final_message.clone()),
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            }),
        )
        .await;

    assert_eq!(
        session
            .services
            .local_agent_runtime
            .control(session.session_id())
            .get_status(agent_id)
            .await,
        AgentStatus::Completed(Some(final_message.clone()))
    );

    let output = ListAgentsHandlerV2
        .handle(invocation(
            session,
            turn,
            "list_agents",
            function_payload(json!({})),
        ))
        .await
        .expect("list_agents should succeed");
    let (content, success) = expect_text_output(output);
    let result: ListAgentsResult =
        serde_json::from_str(&content).expect("list_agents result should be json");

    let agent_names = result
        .agents
        .iter()
        .map(|agent| agent.agent_name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(agent_names, vec!["/root", "/root/worker"]);
    let worker = result
        .agents
        .iter()
        .find(|agent| agent.agent_name == "/root/worker")
        .expect("worker agent should be listed");
    assert_eq!(worker.agent_status, json!({"completed": null}));
    assert!(!content.contains(final_message.as_str()));
    assert!(
        content.len() < final_message.len(),
        "serialized list output should stay smaller than an omitted large final body"
    );
    assert_eq!(success, Some(true));
}

#[tokio::test]
async fn multi_agent_v2_list_agents_filters_by_relative_path_prefix() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let mut config = (*turn.config).clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config.clone());
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;

    let researcher_path = AgentPath::from_string("/root/researcher".to_string()).expect("path");
    let worker_path = AgentPath::from_string("/root/researcher/worker".to_string()).expect("path");
    session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .spawn_agent_with_metadata(
            config.clone(),
            vec![UserInput::Text {
                text: "research".to_string(),
                text_elements: Vec::new(),
            }],
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: root.thread_id,
                depth: 1,
                agent_path: Some(researcher_path.clone()),
                agent_nickname: None,
                agent_role: None,
            }),
            crate::agent::types::SpawnAgentOptions::default(),
        )
        .await
        .expect("researcher agent should spawn");
    session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .spawn_agent_with_metadata(
            config,
            vec![UserInput::Text {
                text: "build".to_string(),
                text_elements: Vec::new(),
            }],
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: root.thread_id,
                depth: 2,
                agent_path: Some(worker_path.clone()),
                agent_nickname: None,
                agent_role: None,
            }),
            crate::agent::types::SpawnAgentOptions::default(),
        )
        .await
        .expect("worker agent should spawn");

    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: root.thread_id,
        depth: 1,
        agent_path: Some(researcher_path),
        agent_nickname: None,
        agent_role: None,
    });

    let output = ListAgentsHandlerV2
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "list_agents",
            function_payload(json!({
                "path_prefix": "worker"
            })),
        ))
        .await
        .expect("list_agents should succeed");
    let (content, _) = expect_text_output(output);
    let result: ListAgentsResult =
        serde_json::from_str(&content).expect("list_agents result should be json");

    assert_eq!(result.agents.len(), 1);
    assert_eq!(result.agents[0].agent_name, worker_path.as_str());
}

#[tokio::test]
async fn multi_agent_v2_list_agents_omits_closed_agents() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config);

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    let spawn_output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");
    let _ = expect_text_output(spawn_output);

    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker path should resolve");
    session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .close_agent(agent_id)
        .await
        .expect("close_agent should succeed");

    let output = ListAgentsHandlerV2
        .handle(invocation(
            session,
            turn,
            "list_agents",
            function_payload(json!({})),
        ))
        .await
        .expect("list_agents should succeed");
    let (content, _) = expect_text_output(output);
    let result: ListAgentsResult =
        serde_json::from_str(&content).expect("list_agents result should be json");

    assert_eq!(result.agents.len(), 1);
    assert_eq!(result.agents[0].agent_name, "/root");
}

#[tokio::test]
async fn multi_agent_v2_list_agents_keeps_interrupted_resident_agents() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config);

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    let spawn_output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");
    let _ = expect_text_output(spawn_output);

    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker path should resolve");
    let agent_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata should exist")
        .agent_path
        .expect("worker path should exist");
    let interrupt_output = InterruptAgentHandler
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "interrupt_agent",
            function_payload(json!({"target": "worker"})),
        ))
        .await
        .expect("interrupt_agent should succeed");
    let _ = expect_text_output(interrupt_output);

    let output = ListAgentsHandlerV2
        .handle(invocation(
            session,
            turn,
            "list_agents",
            function_payload(json!({})),
        ))
        .await
        .expect("list_agents should succeed");
    let (content, _) = expect_text_output(output);
    let result: ListAgentsResult =
        serde_json::from_str(&content).expect("list_agents result should be json");

    assert_eq!(result.agents.len(), 2);
    assert_eq!(result.agents[0].agent_name, "/root");
    assert_eq!(result.agents[1].agent_name, agent_path.as_str());
}

#[tokio::test]
async fn multi_agent_v2_send_message_rejects_legacy_items_field() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = turn.config.as_ref().clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "boot worker",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");
    let invocation = invocation(
        session,
        turn,
        "send_message",
        function_payload(json!({
            "target": agent_id.to_string(),
            "items": [
                {"type": "mention", "name": "drive", "path": "app://google_drive"},
                {"type": "text", "text": "read the folder"}
            ]
        })),
    );

    let Err(err) = SendMessageHandlerV2.handle(invocation).await else {
        panic!("legacy items field should be rejected in v2");
    };
    let FunctionCallError::RespondToModel(message) = err else {
        panic!("legacy items field should surface as a model-facing error");
    };
    assert!(message.contains("unknown field `items`"));
}

#[tokio::test]
async fn multi_agent_v2_send_message_rejects_interrupt_parameter() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = turn.config.as_ref().clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "boot worker",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");

    let invocation = invocation(
        session,
        turn,
        "send_message",
        function_payload(json!({
            "target": agent_id.to_string(),
            "message": "continue",
            "interrupt": true
        })),
    );

    let Err(err) = SendMessageHandlerV2.handle(invocation).await else {
        panic!("send_message interrupt parameter should be rejected");
    };
    let FunctionCallError::RespondToModel(message) = err else {
        panic!("expected model-facing parse error");
    };
    assert!(message.starts_with(
        "failed to parse function arguments: unknown field `interrupt`, expected `target` or `message`"
    ));

    let ops = manager.captured_ops();
    let ops_for_agent: Vec<&Op> = ops
        .iter()
        .filter_map(|(id, op)| (*id == agent_id).then_some(op))
        .collect();
    assert!(!ops_for_agent.iter().any(|op| matches!(op, Op::Interrupt)));
    assert!(!ops_for_agent.iter().any(|op| matches!(
        op,
        Op::InterAgentCommunication { communication, .. }
            if communication.author == AgentPath::root()
                && communication.recipient.as_str() == "/root/worker"
                && communication.other_recipients.is_empty()
                && communication.content.is_empty()
                && communication.encrypted_content.as_deref() == Some("continue")
                && !communication.trigger_turn
    )));
}

#[tokio::test]
async fn multi_agent_v2_followup_task_completion_notifies_parent_on_every_turn() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let mut config = turn.config.as_ref().clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config);
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    // Production spawn_agent calls happen after the parent turn has resolved
    // and stored its runtime; mirror that before using the synthetic handler.
    root.thread.session.new_default_turn().await;
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "boot worker",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");
    let thread = manager
        .get_thread(agent_id)
        .await
        .expect("worker thread should exist");
    let worker_path = AgentPath::try_from("/root/worker").expect("worker path");

    let first_turn = thread.session.new_default_turn().await;
    thread
        .session
        .send_event(
            first_turn.as_ref(),
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: first_turn.sub_id.clone(),
                started_at: None,
                last_agent_message: Some("first done".to_string()),
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            }),
        )
        .await;

    FollowupTaskHandlerV2
        .handle(invocation(
            session,
            turn,
            "followup_task",
            function_payload(json!({
                "target": agent_id.to_string(),
                "message": "continue",
            })),
        ))
        .await
        .expect("followup_task should succeed");

    assert!(manager.captured_ops().iter().any(|(id, op)| {
        *id == agent_id
            && matches!(
                op,
                Op::InterAgentCommunication { communication, .. }
                    if communication.author == AgentPath::root()
                        && communication.recipient == worker_path
                        && communication.encrypted_content.as_deref() == Some("continue")
                        && communication.trigger_turn
            )
    }));

    let second_turn = thread.session.new_default_turn().await;
    thread
        .session
        .send_event(
            second_turn.as_ref(),
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: second_turn.sub_id.clone(),
                started_at: None,
                last_agent_message: Some("second done".to_string()),
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            }),
        )
        .await;

    let first_notification = format_inter_agent_completion_message(
        AgentPath::root(),
        worker_path.clone(),
        &AgentStatus::Completed(Some("first done".to_string())),
    )
    .expect("completed status should render");
    let second_notification = format_inter_agent_completion_message(
        AgentPath::root(),
        worker_path.clone(),
        &AgentStatus::Completed(Some("second done".to_string())),
    )
    .expect("completed status should render");

    let notifications = timeout(Duration::from_secs(5), async {
        loop {
            let notifications = manager
                .captured_ops()
                .into_iter()
                .filter_map(|(id, op)| {
                    (id == root.thread_id)
                        .then_some(op)
                        .and_then(|op| match op {
                            Op::InterAgentCommunication { communication, .. }
                                if communication.author == worker_path
                                    && communication.recipient == AgentPath::root()
                                    && communication.other_recipients.is_empty()
                                    && !communication.trigger_turn =>
                            {
                                Some(communication.content)
                            }
                            _ => None,
                        })
                })
                .collect::<Vec<_>>();
            let first_count = notifications
                .iter()
                .filter(|message| **message == first_notification)
                .count();
            let second_count = notifications
                .iter()
                .filter(|message| **message == second_notification)
                .count();
            if first_count == 1 && second_count == 1 {
                break notifications;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("parent should receive one completion notification per child turn");

    assert_eq!(notifications.len(), 2);
}

// Merge-safety anchor: public V2 follow-ups retain legitimate committed settings and immutable birth binding rather than rejecting loaded agents against their birth snapshots.
#[test_case::test_case(false; "full history")]
#[test_case::test_case(true; "fresh role")]
#[tokio::test]
async fn multi_agent_v2_followup_task_preserves_loaded_agent_committed_service_tier(
    uses_role_instruction_snapshot: bool,
) {
    let (mut session, mut turn) = make_session_and_context().await;
    let role_fixture = if uses_role_instruction_snapshot {
        let role_name = install_role_with_model_override(&mut turn).await;
        let role_path = turn.config.agent_roles[&role_name]
            .config_file
            .clone()
            .expect("role config path");
        let role_instructions_path = turn.config.codex_home.join("role-instructions.md");
        tokio::fs::write(
            &role_path,
            "[features.multi_agent_v2]\nsubagent_instructions_file = \"role-instructions.md\"\n",
        )
        .await
        .expect("write role instruction override");
        tokio::fs::write(&role_instructions_path, V2_ROLE_INSTRUCTIONS)
            .await
            .expect("write role instructions");
        Some((role_name, role_path, role_instructions_path))
    } else {
        None
    };
    let manager = thread_manager();
    let mut config = turn.config.as_ref().clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow multi-agent v2");
    if uses_role_instruction_snapshot {
        config.multi_agent_v2.subagent_instructions = Some(Arc::from(V2_GLOBAL_CHILD_INSTRUCTIONS));
    }
    set_turn_config(&mut turn, config.clone());
    let root = manager
        .start_thread(StartThreadOptions::new(config))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let mut spawn_args = json!({
        "message": "boot worker",
        "task_name": "worker"
    });
    if let Some((role_name, _, _)) = &role_fixture {
        spawn_args["agent_type"] = json!(role_name);
        spawn_args["fork_turns"] = json!("none");
    }
    SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            "spawn_agent",
            function_payload(spawn_args),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");
    let worker = manager
        .get_thread(agent_id)
        .await
        .expect("worker should remain globally loaded");
    let birth_identity = worker.session.agent_identity_snapshot().await;
    let birth_instructions = worker.session.get_base_instructions().await;
    if uses_role_instruction_snapshot {
        assert_eq!(
            birth_instructions,
            BaseInstructions {
                text: V2_ROLE_INSTRUCTIONS.to_string(),
                provenance: Some(BaseInstructionsProvenance::Custom),
            }
        );
    }
    let birth_binding = worker
        .session
        .get_config()
        .await
        .agent_usage_hint_binding
        .clone();
    let worker_source = worker.session_source.clone();
    assert_eq!(worker_source.parent_thread_id(), Some(root.thread_id));
    let worker_path = AgentPath::from_string("/root/worker".to_string()).expect("worker path");
    worker
        .session
        .update_settings(SessionSettingsUpdate {
            step_settings: StepSettingsUpdate {
                service_tier: Some(Some(ServiceTier::Fast.request_value().to_string())),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .expect("committed service tier should be accepted");
    let committed_settings = worker.session.thread_settings_snapshot().await;
    assert_eq!(
        committed_settings.service_tier.as_deref(),
        Some(ServiceTier::Fast.request_value()),
    );
    let committed_identity = worker.session.agent_identity_snapshot().await;
    assert_ne!(committed_identity, birth_identity);

    if let Some((_, role_path, role_instructions_path)) = role_fixture {
        tokio::fs::write(&role_instructions_path, "Changed after child birth.")
            .await
            .expect("rewrite role instructions after birth");
        tokio::fs::remove_file(&role_path)
            .await
            .expect("remove role config after birth");
    }
    FollowupTaskHandlerV2
        .handle(invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            "followup_task",
            function_payload(json!({
                "target": "worker",
                "message": "continue"
            })),
        ))
        .await
        .expect("followup should accept legitimate committed settings");

    assert_eq!(
        worker.session.thread_settings_snapshot().await,
        committed_settings,
    );
    assert_eq!(
        worker.session.agent_identity_snapshot().await,
        committed_identity,
    );
    assert_eq!(
        worker.session.get_base_instructions().await,
        birth_instructions
    );
    if uses_role_instruction_snapshot {
        assert_eq!(
            worker
                .session
                .get_config()
                .await
                .multi_agent_v2
                .subagent_instructions
                .as_deref(),
            Some(V2_GLOBAL_CHILD_INSTRUCTIONS)
        );
    }
    assert_eq!(
        worker.session.get_config().await.agent_usage_hint_binding,
        birth_binding,
    );
    let loaded_worker = manager.get_thread(agent_id).await.expect("loaded worker");
    assert!(Arc::ptr_eq(&worker, &loaded_worker));
    assert_eq!(loaded_worker.session_source, worker_source);
    assert!(manager.captured_ops().iter().any(|(thread_id, op)| {
        *thread_id == agent_id
            && matches!(
                op,
                Op::InterAgentCommunication { communication, .. }
                    if communication.author == AgentPath::root()
                        && communication.recipient == worker_path
                        && communication.encrypted_content.as_deref() == Some("continue")
                        && communication.trigger_turn
            )
    }));
}

#[tokio::test]
async fn multi_agent_v2_followup_task_rejects_legacy_items_field() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = turn.config.as_ref().clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "boot worker",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");
    let invocation = invocation(
        session,
        turn,
        "followup_task",
        function_payload(json!({
            "target": agent_id.to_string(),
            "items": [{"type": "text", "text": "continue"}],
        })),
    );

    let Err(err) = FollowupTaskHandlerV2.handle(invocation).await else {
        panic!("legacy items field should be rejected in v2");
    };
    let FunctionCallError::RespondToModel(message) = err else {
        panic!("legacy items field should surface as a model-facing error");
    };
    assert!(message.contains("unknown field `items`"));
}

#[tokio::test]
async fn multi_agent_v2_interrupted_turn_does_not_notify_parent() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = turn.config.as_ref().clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "boot worker",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");
    let thread = manager
        .get_thread(agent_id)
        .await
        .expect("worker thread should exist");

    let aborted_turn = thread.session.new_default_turn().await;
    thread
        .session
        .send_event(
            aborted_turn.as_ref(),
            EventMsg::TurnAborted(TurnAbortedEvent {
                root_turn_id: None,
                turn_id: Some(aborted_turn.sub_id.clone()),
                started_at: None,
                reason: TurnAbortReason::Interrupted,
                error: None,
                completed_at: None,
                duration_ms: None,
            }),
        )
        .await;

    let notifications = manager
        .captured_ops()
        .into_iter()
        .filter_map(|(id, op)| {
            (id == root.thread_id)
                .then_some(op)
                .and_then(|op| match op {
                    Op::InterAgentCommunication { communication, .. }
                        if communication.author.as_str() == "/root/worker"
                            && communication.recipient == AgentPath::root()
                            && communication.other_recipients.is_empty()
                            && !communication.trigger_turn =>
                    {
                        Some(communication.content)
                    }
                    _ => None,
                })
        })
        .collect::<Vec<_>>();

    assert_eq!(notifications, Vec::<String>::new());
}

#[tokio::test]
async fn multi_agent_v2_spawn_omits_agent_id_when_named() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "test_process"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: serde_json::Value =
        serde_json::from_str(&content).expect("spawn_agent result should be json");

    assert!(result.get("agent_id").is_none());
    assert_eq!(result["task_name"], "/root/test_process");
    assert!(result.get("nickname").is_none());
    assert_eq!(success, Some(true));
}

#[tokio::test]
async fn multi_agent_v2_spawn_surfaces_task_name_validation_errors() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({
            "message": "inspect this repo",
            "task_name": "BadName"
        })),
    );
    let Err(err) = SpawnAgentHandlerV2::default().handle(invocation).await else {
        panic!("invalid agent name should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "agent_name must use only lowercase letters, digits, and underscores".to_string()
        )
    );
}

// TODO(anp): Restore this test on Linux once sandbox helpers work inside test microVMs.
#[cfg_attr(target_os = "linux", ignore)]
#[tokio::test]
async fn spawn_agent_reapplies_runtime_sandbox_after_role_config() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        agent_id: String,
        nickname: Option<String>,
    }

    let (mut session, mut turn) = make_session_and_context().await;
    let server = core_test_support::responses::start_mock_server().await;
    let sandbox_runtime = core_test_support::test_codex::test_codex()
        .build_with_auto_env(&server)
        .await
        .expect("sandbox-capable test environment should start");
    let environment_manager = sandbox_runtime.thread_manager.environment_manager();
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        built_in_model_providers(/*openai_base_url*/ None)["openai"].clone(),
        turn.config.codex_home.to_path_buf(),
        Arc::clone(&environment_manager),
    );
    set_agent_control(&mut session, manager.agent_control());
    let expected_sandbox = turn.config.legacy_sandbox_policy();
    #[allow(deprecated)]
    let mut expected_file_system_sandbox_policy =
        FileSystemSandboxPolicy::from_legacy_sandbox_policy_for_cwd(&expected_sandbox, &turn.cwd);
    expected_file_system_sandbox_policy
        .entries
        .push(FileSystemSandboxEntry {
            path: FileSystemPath::GlobPattern {
                pattern: "**/.env".to_string(),
            },
            // TODO(anp): Configure this fixture with the elevated Windows backend so it can
            // enforce denied reads while reapplying the owner's restrictive policy.
            access: if cfg!(windows) {
                FileSystemAccessMode::Read
            } else {
                FileSystemAccessMode::Deny
            },
            missing_path_behavior: None,
        });
    let expected_network_sandbox_policy = NetworkSandboxPolicy::from(&expected_sandbox);
    let expected_permission_profile = PermissionProfile::from_runtime_permissions_with_enforcement(
        SandboxEnforcement::from_legacy_sandbox_policy(&expected_sandbox),
        &expected_file_system_sandbox_policy,
        expected_network_sandbox_policy,
    );
    Arc::make_mut(&mut turn.config)
        .permissions
        .approval_policy
        .set(AskForApproval::OnRequest)
        .expect("approval policy should be set");
    let mut config = (*turn.config).clone();
    config.approvals_reviewer = ApprovalsReviewer::AutoReview;
    config
        .permissions
        .set_permission_profile(PermissionProfile::Disabled)
        .expect("test setup should allow updating permission profile");
    set_turn_config(&mut turn, config);
    let role_name = install_role_with_model_override(&mut turn).await;
    let mut role_config = (*turn.config).clone();
    crate::agent::role::apply_role_to_config(&mut role_config, Some(role_name.as_str()))
        .await
        .expect("non-empty role config should apply");
    let TurnEnvironmentState::Ready(environment) = turn
        .initial_environments
        .environments
        .first_mut()
        .expect("parent environment should exist")
    else {
        panic!("parent environment should be ready");
    };
    let (attachment, _guard, _) = EnvironmentAttachment::new(
        &environment.selection.environment_id,
        environment_manager
            .default_environment()
            .expect("sandbox-capable test environment should exist"),
    );
    environment.attachment = attachment;
    environment.config_mut().permission_profile =
        PermissionProfileSnapshot::legacy(expected_permission_profile.clone());
    environment.config_origin = EnvironmentConfigOrigin::Owner;
    assert_ne!(
        role_config.permissions.effective_permission_profile(),
        expected_permission_profile,
        "role config must discard the runtime permission override before it is reapplied"
    );
    assert_ne!(
        expected_permission_profile,
        turn.config.permissions.effective_permission_profile(),
        "test requires an environment profile that differs from the thread profile"
    );

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({
            "message": "await this command",
            "agent_type": role_name
        })),
    );
    let output = SpawnAgentHandler::default()
        .handle(invocation)
        .await
        .expect("spawn_agent should succeed");
    let (content, _) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    let agent_id = parse_agent_id(&result.agent_id);
    assert!(
        result
            .nickname
            .as_deref()
            .is_some_and(|nickname| !nickname.is_empty())
    );

    let snapshot = manager
        .get_thread(agent_id)
        .await
        .expect("spawned agent thread should exist")
        .config_snapshot()
        .await;
    assert_eq!(snapshot.sandbox_policy(), expected_sandbox);
    assert_eq!(snapshot.approval_policy, AskForApproval::OnRequest);
    assert_eq!(snapshot.approvals_reviewer, ApprovalsReviewer::AutoReview);
    assert_eq!(snapshot.permission_profile, expected_permission_profile);
    let child_thread = manager
        .get_thread(agent_id)
        .await
        .expect("spawned agent thread should exist");
    let child_turn = child_thread.session.new_default_turn().await;
    assert_eq!(
        child_turn.file_system_sandbox_policy(),
        expected_file_system_sandbox_policy
    );
    assert_eq!(
        child_turn.network_sandbox_policy(),
        expected_network_sandbox_policy
    );
    assert_eq!(child_turn.permission_profile(), expected_permission_profile);
    assert_ne!(
        child_turn.config.permissions.permission_profile(),
        &expected_permission_profile
    );
}

#[tokio::test]
async fn spawn_agent_rejects_when_depth_limit_exceeded() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());

    let max_depth = turn.config.agent_max_depth;
    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: session.thread_id,
        depth: max_depth,
        agent_path: None,
        agent_nickname: None,
        agent_role: None,
    });

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({"message": "hello"})),
    );
    let Err(err) = SpawnAgentHandler::default().handle(invocation).await else {
        panic!("spawn should fail when depth limit exceeded");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "Agent depth limit reached. Solve the task yourself.".to_string()
        )
    );
}

#[tokio::test]
async fn spawn_agent_allows_depth_up_to_configured_max_depth() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        agent_id: String,
        nickname: Option<String>,
    }

    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());

    let mut config = (*turn.config).clone();
    config.agent_max_depth = DEFAULT_AGENT_MAX_DEPTH + 1;
    turn.config = Arc::new(config);
    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: session.thread_id,
        depth: DEFAULT_AGENT_MAX_DEPTH,
        agent_path: None,
        agent_nickname: None,
        agent_role: None,
    });

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({"message": "hello"})),
    );
    let output = SpawnAgentHandler::default()
        .handle(invocation)
        .await
        .expect("spawn should succeed within configured depth");
    let (content, success) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    assert!(!result.agent_id.is_empty());
    assert!(
        result
            .nickname
            .as_deref()
            .is_some_and(|nickname| !nickname.is_empty())
    );
    assert_eq!(success, Some(true));
}

#[tokio::test]
async fn multi_agent_v2_spawn_agent_ignores_configured_max_depth() {
    #[derive(Debug, Deserialize)]
    struct SpawnAgentResult {
        task_name: String,
        nickname: Option<String>,
    }

    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let mut config = (*turn.config).clone();
    config.agent_max_depth = 1;
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    let root = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    set_turn_config(&mut turn, config);
    let parent_path = AgentPath::try_from("/root/parent").expect("agent path");
    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: root.thread_id,
        depth: 1,
        agent_path: Some(parent_path),
        agent_nickname: None,
        agent_role: None,
    });

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "spawn_agent",
        function_payload(json!({
            "message": "hello",
            "task_name": "child",
            "fork_turns": "none"
        })),
    );
    let output = SpawnAgentHandlerV2::default()
        .handle(invocation)
        .await
        .expect("multi-agent v2 spawn should ignore max depth");
    let (content, success) = expect_text_output(output);
    let result: SpawnAgentResult =
        serde_json::from_str(&content).expect("spawn_agent result should be json");
    assert_eq!(result.task_name, "/root/parent/child");
    assert_eq!(result.nickname, None);
    assert_eq!(success, Some(true));
}

#[tokio::test]
async fn send_input_rejects_empty_message() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "send_input",
        function_payload(json!({"target": ThreadId::new().to_string(), "message": ""})),
    );
    let Err(err) = SendInputHandler.handle(invocation).await else {
        panic!("empty message should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel("Empty message can't be sent to an agent".to_string())
    );
}

#[tokio::test]
async fn send_input_rejects_when_message_and_items_are_both_set() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "send_input",
        function_payload(json!({
            "target": ThreadId::new().to_string(),
            "message": "hello",
            "items": [{"type": "mention", "name": "drive", "path": "app://drive"}]
        })),
    );
    let Err(err) = SendInputHandler.handle(invocation).await else {
        panic!("message+items should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "Provide either message or items, but not both".to_string()
        )
    );
}

#[tokio::test]
async fn send_input_rejects_invalid_id() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "send_input",
        function_payload(json!({"target": "not-a-uuid", "message": "hi"})),
    );
    let Err(err) = SendInputHandler.handle(invocation).await else {
        panic!("invalid id should be rejected");
    };
    let FunctionCallError::RespondToModel(msg) = err else {
        panic!("expected respond-to-model error");
    };
    assert!(msg.starts_with("invalid agent id not-a-uuid:"));
}

#[tokio::test]
async fn send_input_reports_missing_agent() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let agent_id = ThreadId::new();
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "send_input",
        function_payload(json!({"target": agent_id.to_string(), "message": "hi"})),
    );
    let Err(err) = SendInputHandler.handle(invocation).await else {
        panic!("missing agent should be reported");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(format!("agent with id {agent_id} not found"))
    );
}

#[tokio::test]
async fn send_input_interrupts_before_prompt() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let config = turn.config.as_ref().clone();
    let thread = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start thread");
    let agent_id = thread.thread_id;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "send_input",
        function_payload(json!({
            "target": agent_id.to_string(),
            "message": "hi",
            "interrupt": true
        })),
    );
    SendInputHandler
        .handle(invocation)
        .await
        .expect("send_input should succeed");

    let ops = manager.captured_ops();
    let ops_for_agent: Vec<&Op> = ops
        .iter()
        .filter_map(|(id, op)| (*id == agent_id).then_some(op))
        .collect();
    assert_eq!(ops_for_agent.len(), 1);
    assert!(matches!(ops_for_agent[0], Op::Interrupt));
    wait_for_recorded_user_input(
        thread.thread.as_ref(),
        &[UserInput::Text {
            text: "hi".to_string(),
            text_elements: Vec::new(),
        }],
    )
    .await;

    let _ = thread
        .thread
        .submit(Op::Shutdown {})
        .await
        .expect("shutdown should submit");
}

#[tokio::test]
async fn send_input_accepts_structured_items() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let config = turn.config.as_ref().clone();
    let thread = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start thread");
    let agent_id = thread.thread_id;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "send_input",
        function_payload(json!({
            "target": agent_id.to_string(),
            "items": [
                {"type": "mention", "name": "drive", "path": "app://google_drive"},
                {"type": "text", "text": "read the folder"}
            ]
        })),
    );
    SendInputHandler
        .handle(invocation)
        .await
        .expect("send_input should succeed");

    wait_for_recorded_user_input(
        thread.thread.as_ref(),
        &[
            UserInput::Mention {
                name: "drive".to_string(),
                path: "app://google_drive".to_string(),
            },
            UserInput::Text {
                text: "read the folder".to_string(),
                text_elements: Vec::new(),
            },
        ],
    )
    .await;

    let _ = thread
        .thread
        .submit(Op::Shutdown {})
        .await
        .expect("shutdown should submit");
}

#[tokio::test]
async fn resume_agent_rejects_invalid_id() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "resume_agent",
        function_payload(json!({"id": "not-a-uuid"})),
    );
    let Err(err) = ResumeAgentHandler.handle(invocation).await else {
        panic!("invalid id should be rejected");
    };
    let FunctionCallError::RespondToModel(msg) = err else {
        panic!("expected respond-to-model error");
    };
    assert!(msg.starts_with("invalid agent id not-a-uuid:"));
}

#[tokio::test]
async fn resume_agent_reports_missing_agent() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let agent_id = ThreadId::new();
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "resume_agent",
        function_payload(json!({"id": agent_id.to_string()})),
    );
    let Err(err) = ResumeAgentHandler.handle(invocation).await else {
        panic!("missing agent should be reported");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(format!("agent with id {agent_id} not found"))
    );
}

#[tokio::test]
async fn resume_agent_noops_for_active_agent() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let config = turn.config.as_ref().clone();
    let thread = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start thread");
    let agent_id = thread.thread_id;
    let status_before = manager.agent_control().get_status(agent_id).await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "resume_agent",
        function_payload(json!({"id": agent_id.to_string()})),
    );

    let output = ResumeAgentHandler
        .handle(invocation)
        .await
        .expect("resume_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: resume_agent::ResumeAgentResult =
        serde_json::from_str(&content).expect("resume_agent result should be json");
    assert_eq!(result.status, status_before);
    assert_eq!(success, Some(true));

    let thread_ids = manager.list_thread_ids().await;
    assert_eq!(thread_ids, vec![agent_id]);

    let _ = thread
        .thread
        .submit(Op::Shutdown {})
        .await
        .expect("shutdown should submit");
}

#[tokio::test]
async fn resume_agent_restores_closed_agent_and_accepts_send_input() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let config = turn.config.as_ref().clone();
    let thread = manager
        .resume_thread_with_history(
            config.clone(),
            InitialHistory::Forked(vec![RolloutItem::ResponseItem(
                ResponseItem::Message {
                    status: None,
                    encrypted_content: None,
                    id: None,
                    role: "user".to_string(),
                    content: vec![ContentItem::InputText {
                        text: "materialized".to_string(),
                    }],
                    phase: None,
                    internal_chat_message_metadata_passthrough: None,
                }
                .into(),
            )]),
            AuthManager::from_auth_for_testing(CodexAuth::from_api_key("dummy")),
            /*parent_trace*/ None,
            ClientMcpExtensions::default(),
        )
        .await
        .expect("start thread");
    let agent_id = thread.thread_id;
    let _ = manager
        .agent_control()
        .shutdown_live_agent(agent_id)
        .await
        .expect("shutdown agent");
    assert_eq!(
        manager.agent_control().get_status(agent_id).await,
        AgentStatus::NotFound
    );
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let resume_invocation = invocation(
        session.clone(),
        turn.clone(),
        "resume_agent",
        function_payload(json!({"id": agent_id.to_string()})),
    );
    let output = ResumeAgentHandler
        .handle(resume_invocation)
        .await
        .expect("resume_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: resume_agent::ResumeAgentResult =
        serde_json::from_str(&content).expect("resume_agent result should be json");
    assert_ne!(result.status, AgentStatus::NotFound);
    assert_eq!(success, Some(true));

    let send_invocation = invocation(
        session,
        turn,
        "send_input",
        function_payload(json!({"target": agent_id.to_string(), "message": "hello"})),
    );
    let output = SendInputHandler
        .handle(send_invocation)
        .await
        .expect("send_input should succeed after resume");
    let (content, success) = expect_text_output(output);
    let result: serde_json::Value =
        serde_json::from_str(&content).expect("send_input result should be json");
    let submission_id = result
        .get("submission_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    assert!(!submission_id.is_empty());
    assert_eq!(success, Some(true));

    let _ = manager
        .agent_control()
        .shutdown_live_agent(agent_id)
        .await
        .expect("shutdown resumed agent");
}

#[tokio::test]
async fn resume_agent_rejects_when_depth_limit_exceeded() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());

    let max_depth = turn.config.agent_max_depth;
    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: session.thread_id,
        depth: max_depth,
        agent_path: None,
        agent_nickname: None,
        agent_role: None,
    });

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "resume_agent",
        function_payload(json!({"id": ThreadId::new().to_string()})),
    );
    let Err(err) = ResumeAgentHandler.handle(invocation).await else {
        panic!("resume should fail when depth limit exceeded");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "Agent depth limit reached. Solve the task yourself.".to_string()
        )
    );
}

#[tokio::test]
async fn wait_agent_rejects_non_positive_timeout() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "wait_agent",
        function_payload(json!({
            "targets": [ThreadId::new().to_string()],
            "timeout_ms": 0
        })),
    );
    let Err(err) = WaitAgentHandler::default().handle(invocation).await else {
        panic!("non-positive timeout should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel("timeout_ms must be greater than zero".to_string())
    );
}

#[tokio::test]
async fn wait_agent_rejects_invalid_target() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "wait_agent",
        function_payload(json!({"targets": ["invalid"]})),
    );
    let Err(err) = WaitAgentHandler::default().handle(invocation).await else {
        panic!("invalid id should be rejected");
    };
    let FunctionCallError::RespondToModel(msg) = err else {
        panic!("expected respond-to-model error");
    };
    assert!(msg.starts_with("invalid agent id invalid:"));
}

#[tokio::test]
async fn wait_agent_rejects_empty_targets() {
    let (session, turn) = make_session_and_context().await;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "wait_agent",
        function_payload(json!({"targets": []})),
    );
    let Err(err) = WaitAgentHandler::default().handle(invocation).await else {
        panic!("empty ids should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel("agent ids must be non-empty".to_string())
    );
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_accepts_timeout_only_argument() {
    let (session, turn, _manager, events) = multi_agent_v2_wait_fixture_with_events().await;

    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "boot worker",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");
    let worker_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata")
        .agent_path
        .expect("worker path");

    let wait_task = tokio::spawn({
        let session = session.clone();
        let turn = turn.clone();
        async move {
            WaitAgentHandlerV2::default()
                .handle(invocation(
                    session,
                    turn,
                    "wait_agent",
                    function_payload(json!({"timeout_ms": 10_000})),
                ))
                .await
        }
    });
    tokio::task::yield_now().await;

    session
        .input_queue
        .enqueue_mailbox_communication(
            InterAgentCommunication::new(
                worker_path,
                AgentPath::root(),
                Vec::new(),
                "hello from worker".to_string(),
                /*trigger_turn*/ false,
            )
            .into(),
            Default::default(),
        )
        .await;

    let output = wait_task
        .await
        .expect("wait task should join")
        .expect("timeout-only args should be accepted in v2 mode");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed.".to_string(),
            timed_out: false,
            status: None,
        }
    );
    assert_eq!(success, None);
    let started_item = next_started_wait_lifecycle(&events).await;
    let completed_item = next_completed_wait_lifecycle(&events).await;
    assert!(started_item.receiver_thread_ids.is_empty());
    assert!(started_item.receiver_agents.is_empty());
    assert!(completed_item.receiver_thread_ids.is_empty());
    assert!(completed_item.receiver_agents.is_empty());
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_clamps_timeout_below_configured_min() {
    let (session, mut turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.min_wait_timeout_ms = 50;
    config.multi_agent_v2.max_wait_timeout_ms = 1_000;
    config.multi_agent_v2.default_wait_timeout_ms = 50;
    set_turn_config(&mut turn, config);

    tokio::time::pause();
    let started_at = tokio::time::Instant::now();
    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "wait_agent",
            function_payload(json!({"timeout_ms": 1})),
        ))
        .await
        .expect("wait_agent should succeed");
    let elapsed = started_at.elapsed();
    tokio::time::resume();

    assert!(
        elapsed >= Duration::from_millis(/*millis*/ 50)
            && elapsed <= Duration::from_millis(/*millis*/ 51),
        "wait_agent should time out at the configured minimum: {elapsed:?}"
    );
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message:
                "Wait timed out.\n\nRequested timeout of 1ms was clamped to the minimum of 50ms."
                    .to_string(),
            timed_out: true,
            status: None,
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_accepts_explicit_timeout_at_configured_min() {
    let (session, mut turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.min_wait_timeout_ms = 1;
    config.multi_agent_v2.max_wait_timeout_ms = 1_000;
    config.multi_agent_v2.default_wait_timeout_ms = 50;
    set_turn_config(&mut turn, config);

    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "wait_agent",
            function_payload(json!({"timeout_ms": 1})),
        ))
        .await
        .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait timed out.".to_string(),
            timed_out: true,
            status: None,
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_uses_configured_default_timeout() {
    let (session, mut turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.min_wait_timeout_ms = 1;
    config.multi_agent_v2.max_wait_timeout_ms = 1_000;
    config.multi_agent_v2.default_wait_timeout_ms = 50;
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let early = timeout(
        Duration::from_millis(/*millis*/ 20),
        WaitAgentHandlerV2::default().handle(invocation(
            session.clone(),
            turn.clone(),
            "wait_agent",
            function_payload(json!({})),
        )),
    )
    .await;
    assert!(
        early.is_err(),
        "wait_agent should not return before the configured default timeout"
    );

    let output = timeout(
        Duration::from_secs(/*secs*/ 1),
        WaitAgentHandlerV2::default().handle(invocation(
            session,
            turn,
            "wait_agent",
            function_payload(json!({})),
        )),
    )
    .await
    .expect("configured default should be shorter than the test timeout")
    .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait timed out.".to_string(),
            timed_out: true,
            status: None,
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_allows_zero_configured_timeout() {
    let (session, mut turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.min_wait_timeout_ms = 0;
    config.multi_agent_v2.max_wait_timeout_ms = 0;
    config.multi_agent_v2.default_wait_timeout_ms = 0;
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let output = timeout(
        Duration::from_secs(/*secs*/ 1),
        WaitAgentHandlerV2::default().handle(invocation(
            session,
            turn,
            "wait_agent",
            function_payload(json!({})),
        )),
    )
    .await
    .expect("zero timeout should complete immediately")
    .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait timed out.".to_string(),
            timed_out: true,
            status: None,
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_rejects_timeout_above_configured_max() {
    let (session, mut turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.min_wait_timeout_ms = 1;
    config.multi_agent_v2.max_wait_timeout_ms = 50;
    config.multi_agent_v2.default_wait_timeout_ms = 1;
    set_turn_config(&mut turn, config);

    let Err(err) = WaitAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "wait_agent",
            function_payload(json!({"timeout_ms": 500})),
        ))
        .await
    else {
        panic!("timeout above configured maximum should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel("timeout_ms must be at most 50".to_string())
    );
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_accepts_explicit_timeout_at_configured_max() {
    let (session, mut turn) = make_session_and_context().await;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.min_wait_timeout_ms = 1;
    config.multi_agent_v2.max_wait_timeout_ms = 1;
    config.multi_agent_v2.default_wait_timeout_ms = 1;
    set_turn_config(&mut turn, config);

    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "wait_agent",
            function_payload(json!({"timeout_ms": 1})),
        ))
        .await
        .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait timed out.".to_string(),
            timed_out: true,
            status: None,
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn wait_agent_returns_not_found_for_missing_agents() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let id_a = ThreadId::new();
    let id_b = ThreadId::new();
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "wait_agent",
        function_payload(json!({
            "targets": [id_a.to_string(), id_b.to_string()],
            "timeout_ms": 10_000
        })),
    );
    let output = WaitAgentHandler::default()
        .handle(invocation)
        .await
        .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        wait::WaitAgentResult {
            status: HashMap::from([
                (id_a.to_string(), AgentStatus::NotFound),
                (id_b.to_string(), AgentStatus::NotFound),
            ]),
            timed_out: false
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn wait_agent_times_out_when_status_is_not_final() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let config = turn.config.as_ref().clone();
    let thread = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start thread");
    let agent_id = thread.thread_id;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "wait_agent",
        function_payload(json!({
            "targets": [agent_id.to_string()],
            "timeout_ms": MIN_WAIT_TIMEOUT_MS
        })),
    );
    let output = WaitAgentHandler::default()
        .handle(invocation)
        .await
        .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        wait::WaitAgentResult {
            status: HashMap::new(),
            timed_out: true
        }
    );
    assert_eq!(success, None);

    let _ = thread
        .thread
        .submit(Op::Shutdown {})
        .await
        .expect("shutdown should submit");
}

#[tokio::test]
async fn wait_agent_clamps_short_timeouts_to_minimum() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let config = turn.config.as_ref().clone();
    let thread = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start thread");
    let agent_id = thread.thread_id;
    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "wait_agent",
        function_payload(json!({
            "targets": [agent_id.to_string()],
            "timeout_ms": 10
        })),
    );

    let early = timeout(
        Duration::from_millis(50),
        WaitAgentHandler::default().handle(invocation),
    )
    .await;
    assert!(
        early.is_err(),
        "wait_agent should not return before the minimum timeout clamp"
    );

    let _ = thread
        .thread
        .submit(Op::Shutdown {})
        .await
        .expect("shutdown should submit");
}

#[tokio::test]
async fn wait_agent_returns_final_status_without_timeout() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let config = turn.config.as_ref().clone();
    let thread = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start thread");
    let agent_id = thread.thread_id;
    let mut status_rx = thread.thread.subscribe_status();

    let _ = thread
        .thread
        .submit(Op::Shutdown {})
        .await
        .expect("shutdown should submit");
    let _ = timeout(Duration::from_secs(1), status_rx.changed())
        .await
        .expect("shutdown status should arrive");

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "wait_agent",
        function_payload(json!({
            "targets": [agent_id.to_string()],
            "timeout_ms": 10_000
        })),
    );
    let output = WaitAgentHandler::default()
        .handle(invocation)
        .await
        .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        wait::WaitAgentResult {
            status: HashMap::from([(agent_id.to_string(), AgentStatus::Shutdown)]),
            timed_out: false
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_returns_summary_for_mailbox_activity() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    let spawn_output = SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "test_process"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");
    let _ = expect_text_output(spawn_output);

    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "test_process")
        .await
        .expect("relative path should resolve");
    let worker_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata")
        .agent_path
        .expect("worker path");
    let wait_task = tokio::spawn({
        let session = session.clone();
        let turn = turn.clone();
        async move {
            WaitAgentHandlerV2::default()
                .handle(invocation(
                    session,
                    turn,
                    "wait_agent",
                    function_payload(json!({"timeout_ms": 10_000})),
                ))
                .await
        }
    });
    tokio::task::yield_now().await;

    session
        .input_queue
        .enqueue_mailbox_communication(
            InterAgentCommunication::new(
                worker_path,
                AgentPath::root(),
                Vec::new(),
                "completed".to_string(),
                /*trigger_turn*/ false,
            )
            .into(),
            Default::default(),
        )
        .await;

    let wait_output = wait_task
        .await
        .expect("wait task should join")
        .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(wait_output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed.".to_string(),
            timed_out: false,
            status: None,
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_returns_for_already_queued_mail() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "boot worker",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");
    let worker_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata")
        .agent_path
        .expect("worker path");

    session
        .input_queue
        .enqueue_mailbox_communication(
            InterAgentCommunication::new(
                worker_path,
                AgentPath::root(),
                Vec::new(),
                "already queued".to_string(),
                /*trigger_turn*/ false,
            )
            .into(),
            Default::default(),
        )
        .await;

    let output = timeout(
        Duration::from_millis(500),
        WaitAgentHandlerV2::default().handle(invocation(
            session,
            turn,
            "wait_agent",
            function_payload(json!({"timeout_ms": 10_000})),
        )),
    )
    .await
    .expect("already queued mail should complete wait_agent immediately")
    .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed.".to_string(),
            timed_out: false,
            status: None,
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_wakes_on_any_mailbox_notification() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    for task_name in ["worker_a", "worker_b"] {
        SpawnAgentHandlerV2::default()
            .handle(invocation(
                session.clone(),
                turn.clone(),
                "spawn_agent",
                function_payload(json!({
                    "message": format!("boot {task_name}"),
                    "task_name": task_name
                })),
            ))
            .await
            .expect("spawn worker");
    }
    let worker_b_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker_b")
        .await
        .expect("worker_b should resolve");
    let worker_b_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(worker_b_id)
        .expect("worker_b metadata")
        .agent_path
        .expect("worker_b path");

    let wait_task = tokio::spawn({
        let session = session.clone();
        let turn = turn.clone();
        async move {
            WaitAgentHandlerV2::default()
                .handle(invocation(
                    session,
                    turn,
                    "wait_agent",
                    function_payload(json!({"timeout_ms": 10_000})),
                ))
                .await
        }
    });
    tokio::task::yield_now().await;

    session
        .input_queue
        .enqueue_mailbox_communication(
            InterAgentCommunication::new(
                worker_b_path,
                AgentPath::root(),
                Vec::new(),
                "from worker b".to_string(),
                /*trigger_turn*/ false,
            )
            .into(),
            Default::default(),
        )
        .await;

    let output = wait_task
        .await
        .expect("wait task should join")
        .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed.".to_string(),
            timed_out: false,
            status: None,
        }
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_does_not_return_completed_content() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "boot worker",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn worker");
    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker should resolve");
    let worker_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata")
        .agent_path
        .expect("worker path");
    let wait_task = tokio::spawn({
        let session = session.clone();
        let turn = turn.clone();
        async move {
            WaitAgentHandlerV2::default()
                .handle(invocation(
                    session,
                    turn,
                    "wait_agent",
                    function_payload(json!({"timeout_ms": 10_000})),
                ))
                .await
        }
    });
    tokio::task::yield_now().await;

    session
        .input_queue
        .enqueue_mailbox_communication(
            InterAgentCommunication::new(
                worker_path,
                AgentPath::root(),
                Vec::new(),
                "sensitive child output".to_string(),
                /*trigger_turn*/ false,
            )
            .into(),
            Default::default(),
        )
        .await;

    let output = wait_task
        .await
        .expect("wait task should join")
        .expect("wait_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed.".to_string(),
            timed_out: false,
            status: None,
        }
    );
    assert!(!content.contains("sensitive child output"));
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_rejects_invalid_condition_arguments() {
    let (session, turn, _manager) = multi_agent_v2_wait_fixture().await;
    for (arguments, message) in [
        (
            json!({"return_when": "all_final"}),
            "return_when requires disable_timeout to be true",
        ),
        (
            json!({"disable_timeout": true}),
            "disable_timeout requires return_when",
        ),
        (
            json!({"targets": ["worker"]}),
            "targets require return_when and disable_timeout to be true",
        ),
        (
            json!({
                "targets": ["worker"],
                "return_when": "all_final",
                "disable_timeout": false,
            }),
            "return_when requires disable_timeout to be true",
        ),
        (
            json!({
                "targets": ["worker"],
                "return_when": "all_final",
                "disable_timeout": true,
                "timeout_ms": 1,
            }),
            "timeout_ms cannot accompany disable_timeout",
        ),
    ] {
        let Err(err) = WaitAgentHandlerV2::default()
            .handle(invocation(
                session.clone(),
                turn.clone(),
                "wait_agent",
                function_payload(arguments),
            ))
            .await
        else {
            panic!("invalid conditional arguments should be rejected");
        };
        assert_eq!(err, FunctionCallError::RespondToModel(message.to_string()));
    }
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_rejects_invalid_condition_targets() {
    let (session, turn, _manager) = multi_agent_v2_wait_fixture().await;
    for (arguments, message) in [
        (
            json!({
                "targets": [],
                "return_when": "all_final",
                "disable_timeout": true,
            }),
            "targets must be non-empty for a conditional wait",
        ),
        (
            json!({
                "targets": ["worker", "worker"],
                "return_when": "all_final",
                "disable_timeout": true,
            }),
            "targets must not contain duplicates",
        ),
    ] {
        let Err(err) = WaitAgentHandlerV2::default()
            .handle(invocation(
                session.clone(),
                turn.clone(),
                "wait_agent",
                function_payload(arguments),
            ))
            .await
        else {
            panic!("invalid targets should be rejected");
        };
        assert_eq!(err, FunctionCallError::RespondToModel(message.to_string()));
    }

    let _ = spawn_multi_agent_v2_wait_target(&session, &turn, "worker").await;
    let Err(err) = WaitAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "wait_agent",
            function_payload(json!({
                "targets": ["worker", "/root/worker"],
                "return_when": "all_final",
                "disable_timeout": true,
            })),
        ))
        .await
    else {
        panic!("aliases resolving to one target should be rejected");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel("targets must not resolve to the same agent".to_string())
    );

    let Err(err) = WaitAgentHandlerV2::default()
        .handle(invocation(
            session,
            turn,
            "wait_agent",
            function_payload(json!({
                "targets": ["missing"],
                "return_when": "all_final",
                "disable_timeout": true,
            })),
        ))
        .await
    else {
        panic!("unresolved targets should be rejected");
    };
    let FunctionCallError::RespondToModel(message) = err else {
        panic!("expected a model-facing resolution error");
    };
    assert!(message.starts_with("target `missing` could not be resolved:"));
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_resolves_absolute_targets_with_completion_body_redacted_statuses()
 {
    let (session, turn, manager) = multi_agent_v2_wait_fixture().await;
    let agent_id = spawn_multi_agent_v2_wait_target(&session, &turn, "worker").await;
    complete_multi_agent_v2_wait_target(&manager, agent_id, "sensitive final body").await;

    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            session,
            turn,
            "wait_agent",
            function_payload(json!({
                "targets": ["/root/worker"],
                "return_when": "all_final",
                "disable_timeout": true,
            })),
        ))
        .await
        .expect("all-final wait should succeed for an already-final target");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed: all targets are final.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([(
                "/root/worker".to_string(),
                AgentStatus::Completed(None),
            )])),
        }
    );
    assert!(!content.contains("sensitive final body"));
    assert!(!content.contains("\"outcome\""));
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_any_final_waits_for_an_initially_nonfinal_target() {
    let (session, turn, manager) = multi_agent_v2_wait_fixture().await;
    let already_final = spawn_multi_agent_v2_wait_target(&session, &turn, "already_final").await;
    let later_final = spawn_multi_agent_v2_wait_target(&session, &turn, "later_final").await;
    complete_multi_agent_v2_wait_target(&manager, already_final, "first sensitive body").await;

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn.clone(),
        "wait_agent",
        function_payload(json!({
            "targets": ["already_final", "later_final"],
            "return_when": "any_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(
        futures::poll!(wait.as_mut()).is_pending(),
        "any_final must wait for an initially non-final target"
    );

    complete_multi_agent_v2_wait_target(&manager, later_final, "second sensitive body").await;
    let output = wait.await.expect("any-final wait should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed: a target reached a final status.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([
                ("already_final".to_string(), AgentStatus::Completed(None)),
                ("later_final".to_string(), AgentStatus::Completed(None)),
            ])),
        }
    );
    assert!(!content.contains("first sensitive body"));
    assert!(!content.contains("second sensitive body"));
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_all_final_waits_for_every_target_in_sorted_output_order() {
    let (session, mut turn, manager, events) = multi_agent_v2_wait_fixture_with_events().await;
    let turn_config = Arc::get_mut(&mut turn).expect("fixture turn should be uniquely owned");
    let mut config = (*turn_config.config).clone();
    config.multi_agent_v2.hide_spawn_agent_metadata = false;
    config.agent_roles.insert(
        "wait_role".to_string(),
        AgentRoleConfig {
            description: Some("Wait target role".to_string()),
            config_file: None,
            nickname_candidates: Some(vec!["Atlas".to_string()]),
        },
    );
    set_turn_config(turn_config, config);
    let (first, first_nickname) =
        spawn_multi_agent_v2_wait_target_with_role(&session, &turn, "first", Some("wait_role"))
            .await;
    let (second, second_nickname) =
        spawn_multi_agent_v2_wait_target_with_role(&session, &turn, "second", Some("wait_role"))
            .await;
    assert_eq!(first_nickname.as_deref(), Some("Atlas"));
    assert_eq!(second_nickname.as_deref(), Some("Atlas the 2nd"));
    let receiver_agents = vec![
        CollabAgentRef {
            thread_id: second,
            agent_nickname: second_nickname,
            agent_role: Some("wait_role".to_string()),
        },
        CollabAgentRef {
            thread_id: first,
            agent_nickname: first_nickname,
            agent_role: Some("wait_role".to_string()),
        },
    ];

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn,
        "wait_agent",
        function_payload(json!({
            "targets": ["second", "first"],
            "return_when": "all_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(futures::poll!(wait.as_mut()).is_pending());
    let started_item = next_started_wait_lifecycle(&events).await;
    assert_eq!(started_item.status, CollabAgentToolCallStatus::InProgress);
    assert_eq!(started_item.receiver_thread_ids, vec![second, first]);
    assert_eq!(started_item.receiver_agents, receiver_agents);
    assert!(started_item.agents_states.is_empty());

    complete_multi_agent_v2_wait_target(&manager, first, "first complete").await;
    assert!(
        futures::poll!(wait.as_mut()).is_pending(),
        "all_final must wait for every target"
    );

    complete_multi_agent_v2_wait_target(&manager, second, "second complete").await;
    enqueue_multi_agent_v2_wait_mailbox(
        &session,
        AgentPath::try_from("/root/non_target").expect("non-target path should parse"),
        "mailbox after final targets",
    )
    .await;
    let output = wait.await.expect("all-final wait should succeed");
    let (content, success) = expect_text_output(output);
    assert_eq!(
        content,
        r#"{"message":"Wait completed: all targets are final.","timed_out":false,"status":{"first":{"completed":null},"second":{"completed":null}}}"#
    );
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed: all targets are final.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([
                ("first".to_string(), AgentStatus::Completed(None)),
                ("second".to_string(), AgentStatus::Completed(None)),
            ])),
        }
    );
    assert!(session.input_queue.has_pending_mailbox_items().await);
    assert_eq!(success, None);
    let completed_item = next_completed_wait_lifecycle(&events).await;
    assert_eq!(completed_item.status, CollabAgentToolCallStatus::Completed);
    assert_eq!(completed_item.receiver_thread_ids, vec![second, first]);
    assert_eq!(completed_item.receiver_agents, receiver_agents);
    assert_eq!(
        completed_item.agents_states,
        HashMap::from([
            (first, AgentStatus::Completed(None)),
            (second, AgentStatus::Completed(None)),
        ])
    );
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_retires_closed_status_receivers_before_waiting_for_later_targets()
 {
    let (session, turn, manager, events) = multi_agent_v2_wait_fixture_with_events().await;
    let first = spawn_multi_agent_v2_wait_target(&session, &turn, "first").await;
    let second = spawn_multi_agent_v2_wait_target(&session, &turn, "second").await;

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn,
        "wait_agent",
        function_payload(json!({
            "targets": ["first", "second"],
            "return_when": "all_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(futures::poll!(wait.as_mut()).is_pending());
    let started_item = next_started_wait_lifecycle(&events).await;
    assert_eq!(started_item.receiver_thread_ids, vec![first, second]);

    session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .shutdown_live_agent(first)
        .await
        .expect("first target should shut down and close its status sender");
    assert!(
        futures::poll!(wait.as_mut()).is_pending(),
        "the first poll after shutdown should record its final status while the second remains nonfinal"
    );
    assert!(
        futures::poll!(wait.as_mut()).is_pending(),
        "the next poll must retire the closed first receiver before the second target completes"
    );
    complete_multi_agent_v2_wait_target(&manager, second, "second complete").await;

    let output = timeout(Duration::from_secs(1), wait.as_mut())
        .await
        .expect("closed status receiver must not starve a later target completion")
        .expect("all-final wait should succeed after the later target completes");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed: all targets are final.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([
                ("first".to_string(), AgentStatus::Shutdown),
                ("second".to_string(), AgentStatus::Completed(None)),
            ])),
        }
    );
    assert!(!content.contains("second complete"));
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_reconciles_closed_nonfinal_target_before_mailbox_selection() {
    let (session, turn, manager, events) = multi_agent_v2_wait_fixture_with_events().await;
    let worker = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("idle worker thread should start");
    let worker_id = worker.thread_id;
    drop(worker);
    assert_eq!(
        session
            .services
            .local_agent_runtime
            .control(session.session_id())
            .get_status(worker_id)
            .await,
        AgentStatus::PendingInit,
        "the removed target must still be nonfinal when the wait subscribes"
    );

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn.clone(),
        "wait_agent",
        function_payload(json!({
            "targets": [worker_id.to_string()],
            "return_when": "all_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(futures::poll!(wait.as_mut()).is_pending());
    let started_item = next_started_wait_lifecycle(&events).await;
    assert_eq!(started_item.receiver_thread_ids, vec![worker_id]);
    assert!(started_item.receiver_agents.is_empty());
    let mut status_rx = session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .subscribe_status(worker_id)
        .await
        .expect("target status should be subscribed");
    assert_eq!(
        status_rx
            .next()
            .await
            .expect("target status stream should publish its initial snapshot")
            .expect("target status stream initial snapshot should succeed")
            .status(),
        Some(&AgentStatus::PendingInit)
    );

    let removed = manager
        .remove_thread(&worker_id)
        .await
        .expect("worker runtime should be removed while still nonfinal");
    drop(removed);
    assert_eq!(
        session
            .services
            .local_agent_runtime
            .control(session.session_id())
            .get_status(worker_id)
            .await,
        AgentStatus::NotFound,
        "the canonical status owner must report the removed runtime unavailable"
    );
    assert!(
        timeout(Duration::from_secs(1), status_rx.next())
            .await
            .expect("removed target status stream should close")
            .is_none(),
        "the retained nonfinal status stream must close before mailbox activity is observed"
    );
    enqueue_multi_agent_v2_wait_mailbox(
        &session,
        AgentPath::try_from("/root/non_target").expect("non-target path should parse"),
        "mailbox after closed target",
    )
    .await;

    let output = timeout(Duration::from_secs(1), wait.as_mut())
        .await
        .expect("closed nonfinal target must reconcile promptly")
        .expect("all-final wait should succeed after the unavailable target becomes not found");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed: all targets are final.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([(
                worker_id.to_string(),
                AgentStatus::NotFound,
            )])),
        }
    );
    assert!(session.input_queue.has_pending_mailbox_items().await);
    assert_eq!(success, None);

    let lifecycle_item = next_completed_wait_lifecycle(&events).await;
    assert_eq!(lifecycle_item.status, CollabAgentToolCallStatus::Completed);
    assert_eq!(lifecycle_item.receiver_thread_ids, vec![worker_id]);
    assert!(lifecycle_item.receiver_agents.is_empty());
    assert_eq!(
        lifecycle_item.agents_states,
        HashMap::from([(worker_id, AgentStatus::NotFound)])
    );
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_refreshes_cross_target_errors_after_closed_receiver() {
    let (session, turn, manager, events) = multi_agent_v2_wait_fixture_with_events().await;
    let first = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("first idle worker should start");
    let second = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("second idle worker should start");
    let first_id = first.thread_id;
    let second_id = second.thread_id;
    drop(first);
    drop(second);
    assert_eq!(
        session
            .services
            .local_agent_runtime
            .control(session.session_id())
            .get_status(first_id)
            .await,
        AgentStatus::PendingInit
    );
    assert_eq!(
        session
            .services
            .local_agent_runtime
            .control(session.session_id())
            .get_status(second_id)
            .await,
        AgentStatus::PendingInit
    );

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn.clone(),
        "wait_agent",
        function_payload(json!({
            "targets": [first_id.to_string(), second_id.to_string()],
            "return_when": "any_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(futures::poll!(wait.as_mut()).is_pending());
    let started_item = next_started_wait_lifecycle(&events).await;
    assert_eq!(started_item.receiver_thread_ids, vec![first_id, second_id]);

    let mut first_status_rx = session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .subscribe_status(first_id)
        .await
        .expect("first target status should be subscribed");
    assert_eq!(
        first_status_rx
            .next()
            .await
            .expect("first target status stream should publish its initial snapshot")
            .expect("first target status stream initial snapshot should succeed")
            .status(),
        Some(&AgentStatus::PendingInit)
    );
    let removed = manager
        .remove_thread(&first_id)
        .await
        .expect("first idle runtime should be removed");
    drop(removed);
    assert!(
        timeout(Duration::from_secs(1), first_status_rx.next())
            .await
            .expect("removed target status stream should close")
            .is_none(),
        "the first status stream must close before publishing the second target error"
    );
    assert_eq!(
        session
            .services
            .local_agent_runtime
            .control(session.session_id())
            .get_status(first_id)
            .await,
        AgentStatus::NotFound
    );
    error_multi_agent_v2_wait_target(&manager, second_id, "cross-target error").await;

    let output = timeout(Duration::from_secs(1), wait.as_mut())
        .await
        .expect("closed receiver and unread error should end the conditional wait")
        .expect("conditional wait should succeed with an error outcome");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait ended because a target errored.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([
                (first_id.to_string(), AgentStatus::NotFound),
                (
                    second_id.to_string(),
                    AgentStatus::Errored("cross-target error".to_string()),
                ),
            ])),
        }
    );
    assert!(content.contains("cross-target error"));
    assert_eq!(success, None);

    let lifecycle_item = next_completed_wait_lifecycle(&events).await;
    assert_eq!(lifecycle_item.status, CollabAgentToolCallStatus::Failed);
    assert_eq!(
        lifecycle_item.receiver_thread_ids,
        vec![first_id, second_id]
    );
    assert_eq!(
        lifecycle_item.agents_states,
        HashMap::from([
            (first_id, AgentStatus::NotFound),
            (
                second_id,
                AgentStatus::Errored("cross-target error".to_string()),
            ),
        ])
    );
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_any_final_returns_when_all_targets_were_final() {
    let (session, turn, manager) = multi_agent_v2_wait_fixture().await;
    let first = spawn_multi_agent_v2_wait_target(&session, &turn, "first").await;
    let second = spawn_multi_agent_v2_wait_target(&session, &turn, "second").await;
    complete_multi_agent_v2_wait_target(&manager, first, "first body").await;
    complete_multi_agent_v2_wait_target(&manager, second, "second body").await;

    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            session,
            turn,
            "wait_agent",
            function_payload(json!({
                "targets": ["first", "second"],
                "return_when": "any_final",
                "disable_timeout": true,
            })),
        ))
        .await
        .expect("any-final wait should return when every target was already final");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed: all targets are final.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([
                ("first".to_string(), AgentStatus::Completed(None)),
                ("second".to_string(), AgentStatus::Completed(None)),
            ])),
        }
    );
    assert!(!content.contains("first body"));
    assert!(!content.contains("second body"));
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_ends_for_errors_at_start_and_during_wait() {
    let (session, turn, manager) = multi_agent_v2_wait_fixture().await;
    let completed = spawn_multi_agent_v2_wait_target(&session, &turn, "completed").await;
    let errored = spawn_multi_agent_v2_wait_target(&session, &turn, "errored").await;
    complete_multi_agent_v2_wait_target(&manager, completed, "sensitive completed body").await;
    error_multi_agent_v2_wait_target(&manager, errored, "sensitive start error").await;
    enqueue_multi_agent_v2_wait_mailbox(
        &session,
        AgentPath::try_from("/root/non_target").expect("non-target path should parse"),
        "mailbox after error",
    )
    .await;

    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "wait_agent",
            function_payload(json!({
                "targets": ["completed", "errored"],
                "return_when": "all_final",
                "disable_timeout": true,
            })),
        ))
        .await
        .expect("errored target should end a condition wait");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait ended because a target errored.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([
                ("completed".to_string(), AgentStatus::Completed(None)),
                (
                    "errored".to_string(),
                    AgentStatus::Errored("sensitive start error".to_string()),
                ),
            ])),
        }
    );
    assert!(content.contains("sensitive start error"));
    assert!(!content.contains("sensitive completed body"));
    assert!(session.input_queue.has_pending_mailbox_items().await);
    assert_eq!(success, None);

    let (session, turn, manager) = multi_agent_v2_wait_fixture().await;
    let later_error = spawn_multi_agent_v2_wait_target(&session, &turn, "later_error").await;
    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session,
        turn,
        "wait_agent",
        function_payload(json!({
            "targets": ["later_error"],
            "return_when": "any_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(futures::poll!(wait.as_mut()).is_pending());
    error_multi_agent_v2_wait_target(&manager, later_error, "sensitive later error").await;
    let output = wait
        .await
        .expect("errored target should end an active condition wait");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait ended because a target errored.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([(
                "later_error".to_string(),
                AgentStatus::Errored("sensitive later error".to_string()),
            )])),
        }
    );
    assert!(content.contains("sensitive later error"));
    assert_eq!(success, None);
}

#[test_case::test_case(
    "all_final",
    "/root/waiting",
    "watched target mailbox body";
    "all_final watched target sender"
)]
#[test_case::test_case(
    "any_final",
    "/root/non_target",
    "non-target mailbox body";
    "any_final non_target sender"
)]
#[tokio::test]
async fn multi_agent_v2_wait_agent_condition_returns_for_pending_mailbox_activity_while_target_is_nonfinal(
    return_when: &str,
    sender_path: &str,
    mailbox_body: &str,
) {
    let (session, turn, manager, events) = multi_agent_v2_wait_fixture_with_events().await;
    let completed = spawn_multi_agent_v2_wait_target(&session, &turn, "completed").await;
    let waiting = spawn_multi_agent_v2_wait_target(&session, &turn, "waiting").await;
    complete_multi_agent_v2_wait_target(&manager, completed, "sensitive completed body").await;
    let waiting_status = session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .get_status(waiting)
        .await;
    assert!(matches!(
        waiting_status,
        AgentStatus::PendingInit | AgentStatus::Running | AgentStatus::Interrupted
    ));

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn,
        "wait_agent",
        function_payload(json!({
            "targets": ["completed", "waiting"],
            "return_when": return_when,
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(
        futures::poll!(wait.as_mut()).is_pending(),
        "an initially completed target and a nonfinal target must keep either condition waiting"
    );

    enqueue_multi_agent_v2_wait_mailbox(
        &session,
        AgentPath::try_from(sender_path).expect("mailbox sender path should parse"),
        mailbox_body,
    )
    .await;
    let output = timeout(Duration::from_secs(1), wait.as_mut())
        .await
        .expect("pending mailbox activity should promptly end a targeted condition wait")
        .expect("mailbox-aware condition wait should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([
                ("completed".to_string(), AgentStatus::Completed(None)),
                ("waiting".to_string(), waiting_status.clone()),
            ])),
        }
    );
    assert!(!content.contains("sensitive completed body"));
    assert!(!content.contains(mailbox_body));
    assert!(session.input_queue.has_pending_mailbox_items().await);
    assert_eq!(success, None);

    let lifecycle_item = next_completed_wait_lifecycle(&events).await;
    assert_eq!(lifecycle_item.status, CollabAgentToolCallStatus::Completed);
    assert_eq!(lifecycle_item.receiver_thread_ids, vec![completed, waiting]);
    assert_eq!(
        lifecycle_item.agents_states,
        HashMap::from([
            (completed, AgentStatus::Completed(None)),
            (waiting, waiting_status),
        ])
    );
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_condition_returns_for_mailbox_pending_at_entry() {
    let (session, turn, _manager) = multi_agent_v2_wait_fixture().await;
    let agent_id = spawn_multi_agent_v2_wait_target(&session, &turn, "worker").await;
    let expected_status = session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .get_status(agent_id)
        .await;
    let worker_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata should exist")
        .agent_path
        .expect("worker path should exist");
    enqueue_multi_agent_v2_wait_mailbox(&session, worker_path, "entry mailbox body").await;

    let output = timeout(
        Duration::from_secs(1),
        WaitAgentHandlerV2::default().handle(invocation(
            session.clone(),
            turn,
            "wait_agent",
            function_payload(json!({
                "targets": ["worker"],
                "return_when": "all_final",
                "disable_timeout": true,
            })),
        )),
    )
    .await
    .expect("entry-state mailbox should end a targeted wait")
    .expect("mailbox-aware condition wait should succeed");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([("worker".to_string(), expected_status,)])),
        }
    );
    assert!(!content.contains("entry mailbox body"));
    assert!(session.input_queue.has_pending_mailbox_items().await);
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_condition_ignores_stale_mailbox_activity_without_pending_mail() {
    let (session, turn, manager) = multi_agent_v2_wait_fixture().await;
    let agent_id = spawn_multi_agent_v2_wait_target(&session, &turn, "worker").await;
    let worker_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata should exist")
        .agent_path
        .expect("worker path should exist");

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn,
        "wait_agent",
        function_payload(json!({
            "targets": ["worker"],
            "return_when": "all_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(futures::poll!(wait.as_mut()).is_pending());

    enqueue_multi_agent_v2_wait_mailbox(&session, worker_path, "stale mailbox body").await;
    let (drained_mail, _) = session.input_queue.drain_mailbox_input_items().await;
    assert_eq!(drained_mail.len(), 1);
    assert!(!session.input_queue.has_pending_mailbox_items().await);
    assert!(
        futures::poll!(wait.as_mut()).is_pending(),
        "a stale mailbox notification without queued communication must not end the wait"
    );

    complete_multi_agent_v2_wait_target(&manager, agent_id, "completion body").await;
    let output = wait
        .await
        .expect("all-final wait should still wait for the target");
    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait completed: all targets are final.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([(
                "worker".to_string(),
                AgentStatus::Completed(None),
            )])),
        }
    );
    assert!(!content.contains("completion body"));
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_condition_prioritizes_steer_over_error_final_and_mailbox() {
    let (session, turn, manager) = multi_agent_v2_wait_fixture().await;
    let completed = spawn_multi_agent_v2_wait_target(&session, &turn, "completed").await;
    let errored = spawn_multi_agent_v2_wait_target(&session, &turn, "errored").await;
    complete_multi_agent_v2_wait_target(&manager, completed, "sensitive completed body").await;
    error_multi_agent_v2_wait_target(&manager, errored, "sensitive error detail").await;
    session
        .spawn_task(Arc::clone(&turn), Vec::new(), SteerableConditionalWaitTask)
        .await;
    enqueue_multi_agent_v2_wait_mailbox(
        &session,
        AgentPath::try_from("/root/non_target").expect("non-target path should parse"),
        "mailbox before steer",
    )
    .await;

    let mut steer = SubmittedTurnInput::UserInput {
        content: vec![UserInput::Text {
            text: "stop waiting".to_string(),
            text_elements: Vec::new(),
        }],
        client_id: None,
    };
    assert_eq!(
        session
            .steer_input(
                &mut steer,
                /*sender_messages*/ None,
                /*additional_context*/ Default::default(),
                Some(&turn.sub_id),
                /*required_final_output_json_schema*/ None,
                /*responsesapi_client_metadata*/ Default::default(),
                UserInputMetadata {
                    origin: UserInputOrigin::User,
                    ..Default::default()
                },
                /*incoming_root_turn_id*/ None,
            )
            .await
            .expect("new user steer should be accepted")
            .0,
        turn.sub_id
    );

    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn,
            "wait_agent",
            function_payload(json!({
                "targets": ["completed", "errored"],
                "return_when": "all_final",
                "disable_timeout": true,
            })),
        ))
        .await
        .expect("steered condition wait should succeed");
    session.abort_all_tasks(TurnAbortReason::Interrupted).await;

    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(
        result,
        crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult {
            message: "Wait interrupted by new input.".to_string(),
            timed_out: false,
            status: Some(BTreeMap::from([
                ("completed".to_string(), AgentStatus::Completed(None)),
                (
                    "errored".to_string(),
                    AgentStatus::Errored("sensitive error detail".to_string()),
                ),
            ])),
        }
    );
    assert!(!content.contains("sensitive completed body"));
    assert!(content.contains("sensitive error detail"));
    assert!(!content.contains("mailbox before steer"));
    assert!(session.input_queue.has_pending_mailbox_items().await);
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_condition_returns_for_steer_after_mailbox_activity() {
    let (session, turn, _manager) = multi_agent_v2_wait_fixture().await;
    let agent_id = spawn_multi_agent_v2_wait_target(&session, &turn, "worker").await;
    let worker_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata should exist")
        .agent_path
        .expect("worker path should exist");
    session
        .spawn_task(Arc::clone(&turn), Vec::new(), SteerableConditionalWaitTask)
        .await;

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn.clone(),
        "wait_agent",
        function_payload(json!({
            "targets": ["worker"],
            "return_when": "all_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(futures::poll!(wait.as_mut()).is_pending());

    enqueue_multi_agent_v2_wait_mailbox(&session, worker_path, "mailbox before steer").await;

    let mut steer = SubmittedTurnInput::UserInput {
        content: vec![UserInput::Text {
            text: "stop waiting".to_string(),
            text_elements: Vec::new(),
        }],
        client_id: None,
    };
    assert_eq!(
        session
            .steer_input(
                &mut steer,
                /*sender_messages*/ None,
                /*additional_context*/ Default::default(),
                Some(&turn.sub_id),
                /*required_final_output_json_schema*/ None,
                /*responsesapi_client_metadata*/ Default::default(),
                UserInputMetadata {
                    origin: UserInputOrigin::User,
                    ..Default::default()
                },
                /*incoming_root_turn_id*/ None,
            )
            .await
            .expect("new user steer should be accepted")
            .0,
        turn.sub_id
    );

    let output = wait.await.expect("steered condition wait should succeed");
    session.abort_all_tasks(TurnAbortReason::Interrupted).await;

    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(result.message, "Wait interrupted by new input.");
    assert!(!result.timed_out);
    assert!(
        result
            .status
            .as_ref()
            .is_some_and(|status| status.contains_key("worker")),
        "steered condition output should retain the target status"
    );
    assert!(session.input_queue.has_pending_mailbox_items().await);
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_condition_keeps_steer_authoritative_after_later_mailbox_activity()
 {
    let (session, turn, _manager) = multi_agent_v2_wait_fixture().await;
    let agent_id = spawn_multi_agent_v2_wait_target(&session, &turn, "worker").await;
    let worker_path = session
        .services
        .local_agent_runtime
        .ensure_agent_known(agent_id)
        .expect("worker metadata should exist")
        .agent_path
        .expect("worker path should exist");
    session
        .spawn_task(Arc::clone(&turn), Vec::new(), SteerableConditionalWaitTask)
        .await;

    let handler = WaitAgentHandlerV2::default();
    let wait = handler.handle(invocation(
        session.clone(),
        turn.clone(),
        "wait_agent",
        function_payload(json!({
            "targets": ["worker"],
            "return_when": "all_final",
            "disable_timeout": true,
        })),
    ));
    tokio::pin!(wait);
    assert!(futures::poll!(wait.as_mut()).is_pending());

    let mut steer = SubmittedTurnInput::UserInput {
        content: vec![UserInput::Text {
            text: "stop waiting".to_string(),
            text_elements: Vec::new(),
        }],
        client_id: None,
    };
    assert_eq!(
        session
            .steer_input(
                &mut steer,
                /*sender_messages*/ None,
                /*additional_context*/ Default::default(),
                Some(&turn.sub_id),
                /*required_final_output_json_schema*/ None,
                /*responsesapi_client_metadata*/ Default::default(),
                UserInputMetadata {
                    origin: UserInputOrigin::User,
                    ..Default::default()
                },
                /*incoming_root_turn_id*/ None,
            )
            .await
            .expect("new user steer should be accepted")
            .0,
        turn.sub_id
    );
    session
        .input_queue
        .enqueue_mailbox_communication(
            InterAgentCommunication::new(
                worker_path,
                AgentPath::root(),
                Vec::new(),
                "mailbox after steer".to_string(),
                /*trigger_turn*/ false,
            )
            .into(),
            Default::default(),
        )
        .await;

    let output = wait.await.expect("steered condition wait should succeed");
    session.abort_all_tasks(TurnAbortReason::Interrupted).await;

    let (content, success) = expect_text_output(output);
    let result: crate::tools::handlers::multi_agents_v2::wait::WaitAgentResult =
        serde_json::from_str(&content).expect("wait_agent result should be json");
    assert_eq!(result.message, "Wait interrupted by new input.");
    assert!(!result.timed_out);
    assert!(
        result
            .status
            .as_ref()
            .is_some_and(|status| status.contains_key("worker")),
        "steered condition output should retain the target status"
    );
    assert!(
        session.input_queue.has_pending_mailbox_items().await,
        "mailbox activity that followed steer must remain queued"
    );
    assert_eq!(success, None);
}

#[tokio::test]
async fn multi_agent_v2_wait_agent_lifecycle_states_redact_completion_bodies_and_preserve_errors() {
    let (session, turn, manager, events) = multi_agent_v2_wait_fixture_with_events().await;
    let completed = spawn_multi_agent_v2_wait_target(&session, &turn, "completed").await;
    complete_multi_agent_v2_wait_target(&manager, completed, "lifecycle completion body").await;

    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "wait_agent",
            function_payload(json!({
                "targets": ["completed"],
                "return_when": "all_final",
                "disable_timeout": true,
            })),
        ))
        .await
        .expect("completed condition wait should succeed");
    let (content, _) = expect_text_output(output);
    assert!(!content.contains("lifecycle completion body"));
    let completion_item = next_completed_wait_lifecycle(&events).await;
    assert_eq!(completion_item.status, CollabAgentToolCallStatus::Completed);
    assert_eq!(completion_item.receiver_thread_ids, vec![completed]);
    assert_eq!(
        completion_item.agents_states,
        HashMap::from([(completed, AgentStatus::Completed(None))])
    );
    assert!(
        !serde_json::to_string(&completion_item.agents_states)
            .expect("lifecycle states should serialize")
            .contains("lifecycle completion body")
    );

    let errored = spawn_multi_agent_v2_wait_target(&session, &turn, "errored").await;
    error_multi_agent_v2_wait_target(&manager, errored, "lifecycle error detail").await;
    let output = WaitAgentHandlerV2::default()
        .handle(invocation(
            session,
            turn,
            "wait_agent",
            function_payload(json!({
                "targets": ["errored"],
                "return_when": "all_final",
                "disable_timeout": true,
            })),
        ))
        .await
        .expect("errored condition wait should succeed");
    let (content, _) = expect_text_output(output);
    assert!(content.contains("lifecycle error detail"));
    let error_item = next_completed_wait_lifecycle(&events).await;
    assert_eq!(error_item.status, CollabAgentToolCallStatus::Failed);
    assert_eq!(error_item.receiver_thread_ids, vec![errored]);
    assert_eq!(
        error_item.agents_states,
        HashMap::from([(
            errored,
            AgentStatus::Errored("lifecycle error detail".to_string()),
        )])
    );
}

#[tokio::test]
async fn multi_agent_v2_interrupt_agent_accepts_task_name_target() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");

    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker path should resolve");
    let worker_thread = manager
        .get_thread(agent_id)
        .await
        .expect("worker thread should be resident");
    let worker_session = worker_thread.session.clone();
    SpawnAgentHandlerV2::default()
        .handle(invocation(
            worker_session.clone(),
            worker_session.new_default_turn().await,
            "spawn_agent",
            function_payload(json!({
                "message": "inspect a child task",
                "task_name": "child"
            })),
        ))
        .await
        .expect("child spawn should succeed");
    let child_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker/child")
        .await
        .expect("child path should resolve");

    let output = InterruptAgentHandler
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "interrupt_agent",
            function_payload(json!({"target": "worker"})),
        ))
        .await
        .expect("interrupt_agent should succeed for v2 task names");
    let (content, success) = expect_text_output(output);
    let result: InterruptAgentResult =
        serde_json::from_str(&content).expect("interrupt_agent result should be json");
    assert_ne!(result.previous_status, AgentStatus::NotFound);
    assert_eq!(success, Some(true));
    assert_eq!(
        session
            .services
            .local_agent_runtime
            .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
            .await
            .expect("worker path should remain resolvable"),
        agent_id
    );
    manager
        .get_thread(agent_id)
        .await
        .expect("worker should remain resident");
    manager
        .get_thread(child_id)
        .await
        .expect("child should remain resident");
    let ops = manager.captured_ops();
    assert!(
        ops.iter()
            .any(|(thread_id, op)| *thread_id == agent_id && matches!(op, Op::Interrupt))
    );
    assert!(!ops.iter().any(|(thread_id, op)| {
        (*thread_id == agent_id || *thread_id == child_id) && matches!(op, Op::Shutdown)
    }));
    assert!(
        !ops.iter()
            .any(|(thread_id, op)| *thread_id == child_id && matches!(op, Op::Interrupt))
    );
}

#[tokio::test]
async fn multi_agent_v2_interrupt_agent_accepts_unloaded_task_name_target() {
    let codex_home = tempfile::tempdir().expect("create codex home");
    let (session, turn, _) = make_session_and_context_with_auth_config_home_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        Vec::new(),
        codex_home.path(),
        |_config| {},
    )
    .await;
    let mut session = Arc::into_inner(session).expect("unshared test session");
    let mut turn = Arc::into_inner(turn).expect("unshared test turn");
    let mut config = (*turn.config).clone();
    config.multi_agent_v2.max_concurrent_threads_per_session = 2;
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config
        .features
        .enable(Feature::Sqlite)
        .expect("test config should allow sqlite");
    let state_db = init_state_db(&config)
        .await
        .expect("sqlite state db should initialize");
    let manager = ThreadManager::with_models_provider_home_and_state_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        Some(state_db.clone()),
    );
    let root = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    set_turn_config(&mut turn, config.clone());

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    SpawnAgentHandlerV2::default()
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "spawn_agent",
            function_payload(json!({
                "message": "inspect this repo",
                "task_name": "worker"
            })),
        ))
        .await
        .expect("spawn_agent should succeed");

    let agent_id = session
        .services
        .local_agent_runtime
        .resolve_agent_reference(session.thread_id, &turn.session_source, "worker")
        .await
        .expect("worker path should resolve");
    let stale_thread = manager
        .remove_thread(&agent_id)
        .await
        .expect("worker thread should be loaded before removal");
    stale_thread
        .submit(Op::Shutdown {})
        .await
        .expect("removed worker thread should still accept shutdown");
    stale_thread.wait_until_terminated().await;

    let output = InterruptAgentHandler
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "interrupt_agent",
            function_payload(json!({"target": "worker"})),
        ))
        .await
        .expect("interrupt_agent should accept unloaded v2 task names");
    let (content, success) = expect_text_output(output);
    let result: InterruptAgentResult =
        serde_json::from_str(&content).expect("interrupt_agent result should be json");
    assert_eq!(result.previous_status, AgentStatus::NotFound);
    assert_eq!(success, Some(true));

    let open_children = state_db
        .list_thread_spawn_children_with_status(
            root.thread_id,
            DirectionalThreadSpawnEdgeStatus::Open,
        )
        .await
        .expect("open children should load");
    assert_eq!(open_children, vec![agent_id]);
    let closed_children = state_db
        .list_thread_spawn_children_with_status(
            root.thread_id,
            DirectionalThreadSpawnEdgeStatus::Closed,
        )
        .await
        .expect("closed children should load");
    assert_eq!(closed_children, Vec::<ThreadId>::new());

    let output = ListAgentsHandlerV2
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "list_agents",
            function_payload(json!({})),
        ))
        .await
        .expect("list_agents should succeed");
    let (content, _) = expect_text_output(output);
    let result: ListAgentsResult =
        serde_json::from_str(&content).expect("list_agents result should be json");
    assert_eq!(result.agents.len(), 1);
    assert_eq!(result.agents[0].agent_name, "/root");
}

#[tokio::test]
async fn multi_agent_v2_interrupt_agent_rejects_root_target_and_id() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);

    let session = Arc::new(session);
    let turn = Arc::new(turn);
    let root_path_error = InterruptAgentHandler
        .handle(invocation(
            session.clone(),
            turn.clone(),
            "interrupt_agent",
            function_payload(json!({"target": "/root"})),
        ))
        .await
        .err()
        .expect("interrupt_agent should reject the root path");
    assert_eq!(
        root_path_error,
        FunctionCallError::RespondToModel("root is not a spawned agent".to_string())
    );

    let root_id_error = InterruptAgentHandler
        .handle(invocation(
            session,
            turn,
            "interrupt_agent",
            function_payload(json!({"target": root.thread_id.to_string()})),
        ))
        .await
        .err()
        .expect("interrupt_agent should reject the root thread id");
    assert_eq!(
        root_id_error,
        FunctionCallError::RespondToModel("root is not a spawned agent".to_string())
    );
}

#[tokio::test]
async fn multi_agent_v2_interrupt_agent_rejects_self_target_by_id() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;

    let child_path = AgentPath::try_from("/root/worker").expect("agent path");
    let child_thread_id = session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .spawn_agent_with_metadata(
            (*turn.config).clone(),
            vec![UserInput::Text {
                text: "inspect this repo".to_string(),
                text_elements: Vec::new(),
            }],
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: root.thread_id,
                depth: 1,
                agent_path: Some(child_path.clone()),
                agent_nickname: None,
                agent_role: None,
            }),
            crate::agent::types::SpawnAgentOptions::default(),
        )
        .await
        .expect("worker spawn should succeed")
        .thread_id;
    session.thread_id = child_thread_id;
    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: root.thread_id,
        depth: 1,
        agent_path: Some(child_path),
        agent_nickname: None,
        agent_role: None,
    });

    let err = InterruptAgentHandler
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "interrupt_agent",
            function_payload(json!({"target": child_thread_id.to_string()})),
        ))
        .await
        .err()
        .expect("interrupt_agent should reject self-target by id");
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "an agent cannot interrupt itself; return your result and let the parent interrupt you if needed"
                .to_string()
        )
    );
}

#[tokio::test]
async fn multi_agent_v2_interrupt_agent_rejects_self_target_by_task_name() {
    let (mut session, mut turn) = make_session_and_context().await;
    let manager = thread_manager();
    let mut config = (*turn.config).clone();
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    set_turn_config(&mut turn, config);
    let root = manager
        .start_thread(StartThreadOptions::new((*turn.config).clone()))
        .await
        .expect("root thread should start");
    set_agent_control(&mut session, manager.agent_control());
    session.thread_id = root.thread_id;

    let child_path = AgentPath::try_from("/root/worker").expect("agent path");
    let child_thread_id = session
        .services
        .local_agent_runtime
        .control(session.session_id())
        .spawn_agent_with_metadata(
            (*turn.config).clone(),
            vec![UserInput::Text {
                text: "inspect this repo".to_string(),
                text_elements: Vec::new(),
            }],
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: root.thread_id,
                depth: 1,
                agent_path: Some(child_path.clone()),
                agent_nickname: None,
                agent_role: None,
            }),
            crate::agent::types::SpawnAgentOptions::default(),
        )
        .await
        .expect("worker spawn should succeed")
        .thread_id;
    session.thread_id = child_thread_id;
    turn.session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: root.thread_id,
        depth: 1,
        agent_path: Some(child_path.clone()),
        agent_nickname: None,
        agent_role: None,
    });

    let err = InterruptAgentHandler
        .handle(invocation(
            Arc::new(session),
            Arc::new(turn),
            "interrupt_agent",
            function_payload(json!({"target": child_path.to_string()})),
        ))
        .await
        .err()
        .expect("interrupt_agent should reject self-target by task name");
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "an agent cannot interrupt itself; return your result and let the parent interrupt you if needed"
                .to_string()
        )
    );
}

#[tokio::test]
async fn close_agent_submits_shutdown_and_returns_previous_status() {
    let (mut session, turn) = make_session_and_context().await;
    let manager = thread_manager();
    set_agent_control(&mut session, manager.agent_control());
    let config = turn.config.as_ref().clone();
    let thread = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start thread");
    let agent_id = thread.thread_id;
    let status_before = manager.agent_control().get_status(agent_id).await;

    let invocation = invocation(
        Arc::new(session),
        Arc::new(turn),
        "close_agent",
        function_payload(json!({"target": agent_id.to_string()})),
    );
    let output = CloseAgentHandler
        .handle(invocation)
        .await
        .expect("close_agent should succeed");
    let (content, success) = expect_text_output(output);
    let result: close_agent::CloseAgentResult =
        serde_json::from_str(&content).expect("close_agent result should be json");
    assert_eq!(result.previous_status, status_before);
    assert_eq!(success, Some(true));

    let ops = manager.captured_ops();
    let submitted_shutdown = ops
        .iter()
        .any(|(id, op)| *id == agent_id && matches!(op, Op::Shutdown));
    assert_eq!(submitted_shutdown, true);

    let status_after = manager.agent_control().get_status(agent_id).await;
    assert_eq!(status_after, AgentStatus::NotFound);
}

#[tokio::test]
async fn tool_handlers_cascade_close_and_resume_and_keep_explicitly_closed_subtrees_closed() {
    let codex_home = tempfile::tempdir().expect("create codex home");
    let (_session, turn, _) = make_session_and_context_with_auth_config_home_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        Vec::new(),
        codex_home.path(),
        |_config| {},
    )
    .await;
    let mut config = turn.config.as_ref().clone();
    config.agent_max_depth = 3;
    config
        .permissions
        .set_permission_profile(PermissionProfile::workspace_write())
        .expect("test config should allow workspace writes");
    config
        .features
        .enable(Feature::Sqlite)
        .expect("test config should allow sqlite");
    let state_db = init_state_db(&config).await;
    let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("dummy"));
    let manager = ThreadManager::new(
        &config,
        crate::build_startup_models(
            &config,
            auth_manager.clone(),
            "11111111-1111-4111-8111-111111111111".to_string(),
            Arc::new(ModelCatalogSettings::disk(config.codex_home.to_path_buf())),
        ),
        crate::CodexAppsToolsCache::default(),
        SessionSource::Exec,
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        empty_extension_registry(),
        Arc::new(crate::test_support::EmptyUserInstructionsProvider),
        /*analytics_events_client*/ None,
        crate::thread_manager::passthrough_image_store(),
        ThreadStoreBuilder::from_config(&config, state_db.clone()).build(),
        local_agent_graph_store_from_state_db(state_db.as_ref()),
        /*attestation_provider*/ None,
        /*external_time_provider*/ None,
    );

    let parent = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("parent thread should start");
    let parent_thread_id = parent.thread_id;
    let parent_session = parent.thread.session.clone();
    let parent_turn = parent_session.new_default_turn().await;
    let mut owner_config = parent_turn
        .initial_environments
        .primary()
        .expect("parent should have an environment")
        .config()
        .clone();
    let owner_permission_profile = PermissionProfile::read_only();
    owner_config.permission_profile =
        PermissionProfileSnapshot::legacy(owner_permission_profile.clone());
    let parent_environment = parent.thread.environment_selections().await.remove(0);
    parent
        .thread
        .environment_ready(&parent_environment, owner_config)
        .await
        .expect("owner environment should be installed");

    let child_turn = parent_session.new_default_turn().await;
    let child_spawn_output = SpawnAgentHandler::default()
        .handle(invocation(
            parent_session.clone(),
            child_turn,
            "spawn_agent",
            function_payload(json!({"message": "hello child"})),
        ))
        .await
        .expect("child spawn should succeed");
    let (child_content, child_success) = expect_text_output(child_spawn_output);
    let child_result: serde_json::Value =
        serde_json::from_str(&child_content).expect("child spawn result should be json");
    let child_thread_id = parse_agent_id(
        child_result
            .get("agent_id")
            .and_then(serde_json::Value::as_str)
            .expect("child spawn result should include agent_id"),
    );
    assert_eq!(child_success, Some(true));

    let child_thread = manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let child_session = child_thread.session.clone();
    let grandchild_spawn_output = SpawnAgentHandler::default()
        .handle(invocation(
            child_session.clone(),
            child_session.new_default_turn().await,
            "spawn_agent",
            function_payload(json!({"message": "hello grandchild"})),
        ))
        .await
        .expect("grandchild spawn should succeed");
    let (grandchild_content, grandchild_success) = expect_text_output(grandchild_spawn_output);
    let grandchild_result: serde_json::Value =
        serde_json::from_str(&grandchild_content).expect("grandchild spawn result should be json");
    let grandchild_thread_id = parse_agent_id(
        grandchild_result
            .get("agent_id")
            .and_then(serde_json::Value::as_str)
            .expect("grandchild spawn result should include agent_id"),
    );
    assert_eq!(grandchild_success, Some(true));

    let close_output = CloseAgentHandler
        .handle(invocation(
            parent_session.clone(),
            parent_session.new_default_turn().await,
            "close_agent",
            function_payload(json!({"target": child_thread_id.to_string()})),
        ))
        .await
        .expect("close_agent should close the child subtree");
    let (close_content, close_success) = expect_text_output(close_output);
    let close_result: close_agent::CloseAgentResult =
        serde_json::from_str(&close_content).expect("close_agent result should be json");
    assert_ne!(close_result.previous_status, AgentStatus::NotFound);
    assert_eq!(close_success, Some(true));
    assert_eq!(
        manager.agent_control().get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        manager
            .agent_control()
            .get_status(grandchild_thread_id)
            .await,
        AgentStatus::NotFound
    );

    let child_resume_output = ResumeAgentHandler
        .handle(invocation(
            parent_session.clone(),
            parent_session.new_default_turn().await,
            "resume_agent",
            function_payload(json!({"id": child_thread_id.to_string()})),
        ))
        .await
        .expect("resume_agent should reopen the child subtree");
    let (child_resume_content, child_resume_success) = expect_text_output(child_resume_output);
    let child_resume_result: resume_agent::ResumeAgentResult =
        serde_json::from_str(&child_resume_content).expect("resume result should be json");
    assert_ne!(child_resume_result.status, AgentStatus::NotFound);
    assert_eq!(child_resume_success, Some(true));
    assert_ne!(
        manager.agent_control().get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        manager
            .get_thread(child_thread_id)
            .await
            .expect("resumed child thread should exist")
            .config_snapshot()
            .await
            .permission_profile,
        owner_permission_profile
    );
    assert_ne!(
        manager
            .agent_control()
            .get_status(grandchild_thread_id)
            .await,
        AgentStatus::NotFound
    );

    let close_again_output = CloseAgentHandler
        .handle(invocation(
            parent_session.clone(),
            parent_session.new_default_turn().await,
            "close_agent",
            function_payload(json!({"target": child_thread_id.to_string()})),
        ))
        .await
        .expect("close_agent should be repeatable for the child subtree");
    let (close_again_content, close_again_success) = expect_text_output(close_again_output);
    let close_again_result: close_agent::CloseAgentResult =
        serde_json::from_str(&close_again_content)
            .expect("second close_agent result should be json");
    assert_ne!(close_again_result.previous_status, AgentStatus::NotFound);
    assert_eq!(close_again_success, Some(true));
    assert_eq!(
        manager.agent_control().get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        manager
            .agent_control()
            .get_status(grandchild_thread_id)
            .await,
        AgentStatus::NotFound
    );

    let operator = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("operator thread should start");
    let operator_session = operator.thread.session.clone();
    let _ = manager
        .agent_control()
        .shutdown_live_agent(parent_thread_id)
        .await
        .expect("parent shutdown should succeed");
    assert_eq!(
        manager.agent_control().get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );

    let parent_resume_output = ResumeAgentHandler
        .handle(invocation(
            operator_session,
            operator.thread.session.new_default_turn().await,
            "resume_agent",
            function_payload(json!({"id": parent_thread_id.to_string()})),
        ))
        .await
        .expect("resume_agent should reopen the parent thread");
    let (parent_resume_content, parent_resume_success) = expect_text_output(parent_resume_output);
    let parent_resume_result: resume_agent::ResumeAgentResult =
        serde_json::from_str(&parent_resume_content).expect("parent resume result should be json");
    assert_ne!(parent_resume_result.status, AgentStatus::NotFound);
    assert_eq!(parent_resume_success, Some(true));
    assert_ne!(
        manager.agent_control().get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        manager.agent_control().get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        manager
            .agent_control()
            .get_status(grandchild_thread_id)
            .await,
        AgentStatus::NotFound
    );

    let shutdown_report = manager
        .shutdown_all_threads_bounded(Duration::from_secs(5))
        .await;
    assert_eq!(shutdown_report.submit_failed, Vec::<ThreadId>::new());
    assert_eq!(shutdown_report.timed_out, Vec::<ThreadId>::new());
}

#[test_case::test_case(false; "inactive_parent")]
#[test_case::test_case(true; "active_parent")]
#[tokio::test]
async fn build_agent_spawn_config_uses_captured_step_settings_and_turn_context_values(
    parent_enabled: bool,
) {
    fn pick_allowed_sandbox_policy(
        permissions: &crate::config::Permissions,
        base: SandboxPolicy,
        cwd: &std::path::Path,
    ) -> SandboxPolicy {
        let candidates = [
            SandboxPolicy::new_read_only_policy(),
            SandboxPolicy::new_workspace_write_policy(),
            SandboxPolicy::DangerFullAccess,
        ];
        candidates
            .into_iter()
            .find(|candidate| {
                if *candidate == base {
                    return false;
                }
                permissions
                    .can_set_legacy_sandbox_policy(candidate, cwd)
                    .is_ok()
            })
            .unwrap_or(base)
    }

    let (_session, mut turn) = make_session_and_context().await;
    update_turn_settings_for_test(&mut turn, |settings| {
        update_selected_settings_for_test(settings, |selected| {
            selected.collaboration_mode.settings.model = "stale-turn-model".to_string();
            selected.collaboration_mode.settings.reasoning_effort = Some(ReasoningEffort::Low);
        });
        Arc::make_mut(&mut settings.model_info).slug = "stale-turn-model".to_string();
        settings.reasoning_summary = ReasoningSummary::Concise;
    });
    let base_instructions = BaseInstructions {
        text: "base".to_string(),
        provenance: Some(BaseInstructionsProvenance::Model {
            model: "captured-step-model".to_string(),
        }),
    };
    turn.developer_instructions = Some("dev".to_string());
    let mut config = (*turn.config).clone();
    config.compact_prompt = Some("compact".to_string());
    config.permissions.shell_environment_policy = ShellEnvironmentPolicy {
        use_profile: true,
        ..ShellEnvironmentPolicy::default()
    };
    config.codex_linux_sandbox_exe = Some(PathBuf::from("/bin/echo"));
    turn.config = Arc::new(config);
    let temp_dir = tempfile::tempdir().expect("temp dir");
    #[allow(deprecated)]
    {
        turn.cwd = temp_dir.abs();
    }
    #[allow(deprecated)]
    let turn_cwd = turn.cwd.clone();
    let sandbox_policy = pick_allowed_sandbox_policy(
        &turn.config.permissions,
        turn.config.legacy_sandbox_policy(),
        turn_cwd.as_path(),
    );
    let file_system_sandbox_policy =
        FileSystemSandboxPolicy::from_legacy_sandbox_policy_for_cwd(&sandbox_policy, &turn_cwd);
    let network_sandbox_policy = NetworkSandboxPolicy::from(&sandbox_policy);
    let permission_profile = PermissionProfile::from_runtime_permissions_with_enforcement(
        SandboxEnforcement::from_legacy_sandbox_policy(&sandbox_policy),
        &file_system_sandbox_policy,
        network_sandbox_policy,
    );
    turn.initial_environments.environments.clear();
    Arc::make_mut(&mut turn.config)
        .permissions
        .set_permission_profile(permission_profile)
        .expect("permission profile set");
    Arc::make_mut(&mut turn.config)
        .permissions
        .approval_policy
        .set(AskForApproval::OnRequest)
        .expect("approval policy set");

    let parent_config = Arc::make_mut(&mut turn.config);
    parent_config
        .prepare_token_budget_for_startup()
        .expect("capture configured token budget");
    parent_config
        .features
        .set_enabled(Feature::TokenBudget, parent_enabled)
        .expect("set parent experimental context");
    parent_config
        .token_budget
        .get_or_insert_default()
        .use_history_notes_extension = parent_enabled;
    let mut expected = parent_config.clone();
    turn.configured_token_budget = expected.token_budget.clone();
    Arc::make_mut(&mut turn.config)
        .token_budget
        .get_or_insert_default()
        .guidance_message = Some("Parent model's resolved guidance.".to_string());

    let mut step_context = StepContext::for_test(Arc::new(turn));
    let settings = Arc::make_mut(
        &mut Arc::get_mut(&mut step_context)
            .expect("step context should not be shared")
            .settings,
    );
    update_selected_settings_for_test(settings, |selected| {
        selected.collaboration_mode.settings.model = "captured-step-model".to_string();
        selected.collaboration_mode.settings.reasoning_effort = None;
    });
    let model_info = Arc::make_mut(&mut settings.model_info);
    model_info.slug = "captured-step-model".to_string();
    model_info.default_reasoning_level = Some(ReasoningEffort::High);
    settings.reasoning_summary = ReasoningSummary::Detailed;

    let turn = step_context.turn.as_ref();
    let config =
        build_agent_spawn_config(&base_instructions, step_context.as_ref()).expect("spawn config");
    expected.base_instructions_provenance = base_instructions.provenance.clone();
    expected.base_instructions = Some(base_instructions.text);
    expected.model = Some("captured-step-model".to_string());
    expected.model_provider = turn.provider.info().clone();
    expected.model_reasoning_effort = Some(ReasoningEffort::High);
    expected.model_reasoning_summary = Some(ReasoningSummary::Detailed);
    expected.developer_instructions = turn.developer_instructions.clone();
    #[allow(deprecated)]
    {
        expected.cwd = turn.cwd.clone();
    }
    expected
        .permissions
        .approval_policy
        .set(AskForApproval::OnRequest)
        .expect("approval policy set");
    assert_eq!(config, expected);
}

#[tokio::test]
async fn build_agent_resume_config_clears_base_instructions() {
    let (_session, mut turn) = make_session_and_context().await;
    let mut base_config = (*turn.config).clone();
    base_config.base_instructions = Some("caller-base".to_string());
    base_config.base_instructions_provenance = Some(BaseInstructionsProvenance::Model {
        model: turn.model_info().slug.clone(),
    });
    turn.config = Arc::new(base_config);
    Arc::make_mut(&mut turn.config)
        .permissions
        .approval_policy
        .set(AskForApproval::OnRequest)
        .expect("approval policy set");
    let environment_permission_profile =
        if turn.permission_profile() == PermissionProfile::read_only() {
            PermissionProfile::workspace_write()
        } else {
            PermissionProfile::read_only()
        };
    let TurnEnvironmentState::Ready(environment) = turn
        .initial_environments
        .environments
        .first_mut()
        .expect("parent environment should exist")
    else {
        panic!("parent environment should be ready");
    };
    environment.config_mut().permission_profile =
        PermissionProfileSnapshot::legacy(environment_permission_profile);

    let config = build_agent_resume_config(&turn).expect("resume config");

    let mut expected = (*turn.config).clone();
    expected.base_instructions = None;
    expected.base_instructions_provenance = None;
    expected.model = Some(turn.model_info().slug.clone());
    expected.model_provider = turn.provider.info().clone();
    expected.model_reasoning_effort = turn.reasoning_effort().cloned();
    expected.model_reasoning_summary = Some(turn.reasoning_summary());
    expected.developer_instructions = turn.developer_instructions.clone();
    #[allow(deprecated)]
    {
        expected.cwd = turn.cwd.clone();
    }
    expected
        .permissions
        .approval_policy
        .set(AskForApproval::OnRequest)
        .expect("approval policy set");
    assert_eq!(config, expected);
}
