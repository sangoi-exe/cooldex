use super::*;
use crate::CodexThread;
use crate::StateDbHandle;
use crate::ThreadManager;
use crate::TurnStartOptions;
use crate::agent::agent_status_from_event;
use crate::agent::api::AgentControl;
use crate::agent::api::AgentInfo;
use crate::agent::api::AgentInput;
use crate::agent::api::AgentTarget;
use crate::agent::api::SendRequest;
use crate::agent::api::SpawnRequest;
use crate::agent::child_config::build_agent_resume_config;
use crate::agent::next_thread_spawn_depth;
use crate::agent::role::apply_role_to_config;
use crate::agent::types::AgentMessage;
use crate::agent::types::LiveAgent;
use crate::agent::types::MessageDeliveryMode;
use crate::agent::types::SpawnAgentForkMode;
use crate::agent::types::SpawnAgentOptions;
use crate::agent_communication::AgentCommunicationContext;
use crate::agent_communication::AgentCommunicationKind;
use crate::config::AgentRoleConfig;
use crate::config::Config;
use crate::config::ConfigBuilder;
use crate::context::BaseInstructionsFragment;
use crate::context::ContextualUserFragment;
use crate::context::ManagedDeveloperInstructions;
use crate::context::ModelInstructions;
use crate::context::MultiAgentRoleInstructions;
use crate::context::MultiAgentUsageHint;
use crate::context::SubagentNotification;
use crate::context::world_state::IncrementalToolsHint;
use crate::context::world_state::RemovedTools;
use crate::context::world_state::split_prefix_updates;
use crate::context::world_state::test_support::expect_fragments;
use crate::init_state_db;
use crate::responses_metadata::CodexResponsesRequestKind;
use crate::session::SessionSettingsUpdate;
use crate::session::multi_agents::full_history_usage_hint_binding;
use crate::session::multi_agents::usage_hint_text_for_turn;
use crate::session::step_context::StepContext;
use crate::session::step_settings::StepSettingsUpdate;
use crate::thread_manager::ForkSnapshot;
use crate::thread_manager::StartThreadOptions;
use crate::tools::handlers::multi_agents_common::thread_spawn_source;
use assert_matches::assert_matches;
use codex_extension_api::ExtensionDataInit;
use codex_extension_api::Instructions;
use codex_extension_api::LoadInstructionsFuture;
use codex_extension_api::LoadedUserInstructions;
use codex_extension_api::ThreadInstructionsProvider;
use codex_extension_api::empty_extension_registry;
use codex_features::Feature;
use codex_history::CompactedItem;
use codex_history::RolloutItem;
use codex_login::AuthManager;
use codex_login::CodexAuth;
use codex_models_manager::manager::ModelCatalogSettings;
use codex_models_manager::model_info::model_info_from_slug;
use codex_protocol::AgentPath;
use codex_protocol::ResponseItemId;
use codex_protocol::capabilities::CapabilityRootLocation;
use codex_protocol::capabilities::SelectedCapabilityRoot;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::config_types::Settings;
use codex_protocol::error::AgentErrorContext;
use codex_protocol::error::CodexErrKind;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::items::TurnItem;
use codex_protocol::items::UserMessageItem;
use codex_protocol::mcp::ClientMcpExtensions;
use codex_protocol::mcp::McpAttribution;
use codex_protocol::mcp::McpAttributionErrorReason;
use codex_protocol::mcp::McpAttributionSource;
use codex_protocol::mcp::McpAttributionStatus;
use codex_protocol::mcp::OPENAI_FORM_EXTENSION_ID;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::BaseInstructionsProvenance;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::InternalChatMessageMetadataPassthrough;
use codex_protocol::models::MessagePhase;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelsResponse;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::AgentUsageHintBinding;
use codex_protocol::protocol::AgentUsageHintInstructions;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::EnvironmentConfigState;
use codex_protocol::protocol::ErrorEvent;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HistoryPosition;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadSettingsAppliedEvent;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::protocol::ThreadSettingsSnapshot;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::protocol::TokenUsageRecord;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::protocol::TurnAbortedEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnEnvironmentRequests;
use codex_protocol::protocol::TurnEnvironmentSelection;
use codex_protocol::protocol::TurnEnvironmentSelections;
use codex_protocol::protocol::TurnStartedEvent;
use codex_protocol::protocol::WorldStateItem;
use codex_protocol_test_support::ContentItemTestExt;
use codex_thread_store::ArchiveThreadParams;
use codex_thread_store::InMemoryThreadStore;
use codex_thread_store::LocalThreadStore;
use codex_thread_store::LocalThreadStoreConfig;
use codex_thread_store::PersistContext;
use codex_thread_store::ThreadStore;
use codex_utils_path_uri::PathUri;
use core_test_support::responses::strip_response_item_ids;
use pretty_assertions::assert_eq;
use std::future::Future;
use std::future::poll_fn;
use std::sync::RwLock;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;
use tempfile::TempDir;
use tokio::time::Duration;
use tokio::time::sleep;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use toml::Value as TomlValue;

#[path = "control/fork_rollback_tests.rs"]
mod fork_rollback;
#[path = "control/spawn_publication_tests.rs"]
mod spawn_publication;

impl LocalAgentControl {
    /// Create a child fixture through the production spawn entry point.
    pub(crate) async fn spawn_agent_with_metadata(
        &self,
        config: Config,
        initial_input: Vec<UserInput>,
        source: SessionSource,
        options: SpawnAgentOptions,
    ) -> CodexResult<LiveAgent> {
        let caller = source
            .parent_thread_id()
            .expect("child fixture has a parent");
        self.spawn(SpawnRequest {
            caller,
            config,
            input: AgentInput::UserInput(initial_input),
            source,
            options,
        })
        .await
        .map(|(agent, _)| agent)
    }
}

async fn test_config_with_cli_overrides(
    mut cli_overrides: Vec<(String, TomlValue)>,
) -> (TempDir, Config) {
    let home = TempDir::new().expect("create temp dir");
    cli_overrides.push((
        "model".to_string(),
        TomlValue::String("gpt-5.5".to_string()),
    ));
    let config = ConfigBuilder::without_managed_config_for_tests()
        .codex_home(home.path().to_path_buf())
        .cli_overrides(cli_overrides)
        .build()
        .await
        .expect("load default test config");
    (home, config)
}

async fn test_config() -> (TempDir, Config) {
    test_config_with_cli_overrides(Vec::new()).await
}

fn text_input(text: &str) -> Vec<UserInput> {
    vec![UserInput::Text {
        text: text.to_string(),
        text_elements: Vec::new(),
    }]
}

fn captured_op_matches(actual: &(ThreadId, Op), expected: &(ThreadId, Op)) -> bool {
    if actual.0 != expected.0 {
        return false;
    }
    match (&actual.1, &expected.1) {
        (
            Op::InterAgentCommunication {
                communication: actual,
                ..
            },
            Op::InterAgentCommunication {
                communication: expected,
                ..
            },
        ) => actual == expected,
        _ => false,
    }
}

fn rollout_response_item(item: ResponseItem) -> RolloutItem {
    RolloutItem::ResponseItem(item.into())
}

fn user_message(text: &str) -> ResponseItem {
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: text.to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn assistant_message(text: &str, phase: Option<MessagePhase>) -> ResponseItem {
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: text.to_string(),
        }],
        phase,
        internal_chat_message_metadata_passthrough: None,
    }
}

#[test]
fn register_session_root_skips_threads_with_explicit_parent() {
    let control = LocalAgentControl::default();

    control
        .runtime
        .register_session_root(ThreadId::new(), Some(ThreadId::new()));

    assert_eq!(
        control
            .runtime
            .registry
            .agent_id_for_path(&AgentPath::root()),
        None
    );
}

fn spawn_agent_call(call_id: &str) -> ResponseItem {
    ResponseItem::FunctionCall {
        status: None,
        encrypted_content: None,
        id: None,
        name: "spawn_agent".to_string(),
        namespace: None,
        arguments: "{}".to_string(),
        call_id: call_id.to_string(),
        encrypted_function_args: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

struct AgentControlHarness {
    _home: TempDir,
    config: Config,
    state_db: Option<StateDbHandle>,
    manager: ThreadManager,
    control: LocalAgentControl,
}

impl AgentControlHarness {
    async fn new() -> Self {
        let (home, config) = test_config().await;
        Self::new_with_config(home, config).await
    }

    async fn new_with_config(home: TempDir, config: Config) -> Self {
        let state_db = init_state_db(&config).await;
        let manager = ThreadManager::with_models_provider_home_and_state_for_tests(
            CodexAuth::from_api_key("dummy"),
            config.model_provider.clone(),
            config.codex_home.to_path_buf(),
            std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
            state_db.clone(),
        );
        let control = manager.agent_control();
        Self {
            _home: home,
            config,
            state_db,
            manager,
            control,
        }
    }

    async fn start_thread(&self) -> (ThreadId, Arc<CodexThread>) {
        let new_thread = self
            .manager
            .start_thread(StartThreadOptions::new(self.config.clone()))
            .await
            .expect("start thread");
        (new_thread.thread_id, new_thread.thread)
    }

    async fn start_paginated_thread(&self) -> (ThreadId, Arc<CodexThread>) {
        let new_thread = self
            .manager
            .start_thread(StartThreadOptions {
                environments: Some(Vec::new()),
                ..StartThreadOptions::new(self.config.clone())
            })
            .await
            .expect("start paginated thread");
        (new_thread.thread_id, new_thread.thread)
    }

    async fn spawn_anonymous_child(
        &self,
        parent_thread_id: ThreadId,
        options: SpawnAgentOptions,
    ) -> ThreadId {
        self.control
            .spawn_agent_with_metadata(
                self.config.clone(),
                text_input("child task"),
                SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                    parent_thread_id,
                    depth: 1,
                    agent_path: None,
                    agent_nickname: None,
                    agent_role: None,
                }),
                options,
            )
            .await
            .expect("child spawn should succeed")
            .thread_id
    }
}

async fn persisted_originator(thread: &CodexThread) -> String {
    thread.ensure_rollout_materialized().await;
    thread
        .flush_rollout()
        .await
        .expect("thread rollout should flush");
    let stored_thread = thread
        .read_thread(
            /*include_archived*/ true, /*include_history*/ false,
        )
        .await
        .expect("thread should be readable");
    stored_thread
        .originator
        .expect("originator should be persisted")
}

fn has_subagent_notification<'a>(
    history_items: impl IntoIterator<Item = &'a ResponseItem>,
) -> bool {
    history_items.into_iter().any(|item| {
        let ResponseItem::Message { role, content, .. } = item else {
            return false;
        };
        if role != "user" {
            return false;
        }
        content.iter().any(|content_item| match content_item {
            ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => {
                SubagentNotification::matches_text(text)
            }
            ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } => false,
        })
    })
}

/// Returns true when any message item contains `needle` in a text span.
fn history_contains_text<'a>(
    history_items: impl IntoIterator<Item = &'a ResponseItem>,
    needle: &str,
) -> bool {
    history_items.into_iter().any(|item| {
        let ResponseItem::Message { content, .. } = item else {
            return false;
        };
        content.iter().any(|content_item| match content_item {
            ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => {
                text.contains(needle)
            }
            ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } => false,
        })
    })
}

async fn wait_for_recorded_user_message(thread: &CodexThread, needle: &str) {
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
                && item.content.iter().any(
                    |input| matches!(input, UserInput::Text { text, .. } if text.contains(needle)),
                )
            {
                return;
            }
        }
    })
    .await
    .expect("timed out waiting for user message recording");
}

fn history_contains_assistant_inter_agent_communication<'a>(
    history_items: impl IntoIterator<Item = &'a ResponseItem>,
    expected: &InterAgentCommunication,
) -> bool {
    history_items.into_iter().any(|item| {
        let ResponseItem::Message { role, content, .. } = item else {
            return false;
        };
        if role != "assistant" {
            return false;
        }
        content.iter().any(|content_item| match content_item {
            ContentItem::OutputText { text, .. } => {
                serde_json::from_str::<InterAgentCommunication>(text)
                    .ok()
                    .as_ref()
                    == Some(expected)
            }
            ContentItem::InputText { .. }
            | ContentItem::InputImage { .. }
            | ContentItem::InputAudio { .. } => false,
        })
    })
}

async fn wait_for_subagent_notification(parent_thread: &Arc<CodexThread>) -> bool {
    let wait = async {
        loop {
            let history = parent_thread.session.clone_history().await;
            if has_subagent_notification(history.raw_items()) {
                return true;
            }
            sleep(Duration::from_millis(25)).await;
        }
    };
    // CI can take several seconds to schedule the detached completion watcher,
    // especially on slower Windows runners.
    timeout(Duration::from_secs(10), wait).await.is_ok()
}

async fn persist_thread_for_tree_resume(thread: &Arc<CodexThread>, message: &str) {
    // These tests only need a durable resume fixture. Stop the child prompt
    // first so this marker records directly instead of waiting behind an
    // unrelated active turn.
    thread
        .session
        .abort_all_tasks(TurnAbortReason::Interrupted)
        .await;
    thread
        .inject_response_items(vec![user_message(message)])
        .await
        .expect("inject thread resume context");
    thread
        .session
        .ensure_rollout_materialized(PersistContext::Standard)
        .await;
    thread
        .session
        .flush_rollout()
        .await
        .expect("test thread rollout should flush");
}

/// Builds a request entirely in process; it does not install a transport or send anything.
/// The destination filtering behavior is covered separately in `client_tests`.
async fn mcp_attribution_in_constructed_request(thread: &CodexThread) -> McpAttribution {
    let turn_context = thread.session.new_default_turn().await;
    let step_context = StepContext::for_test(Arc::clone(&turn_context));
    let prompt = crate::session::turn::build_prompt(
        thread
            .session
            .clone_history()
            .await
            .for_prompt(
                &step_context.settings.model_info.input_modalities,
                thread.session.services.image_store.as_ref(),
            )
            .await,
        &step_context,
        thread.session.top_level_instructions(&step_context).await,
    );
    let metadata = thread
        .session
        .responses_metadata(&step_context, CodexResponsesRequestKind::Turn)
        .await;
    let request = thread
        .session
        .services
        .model_client
        .build_responses_request(
            &prompt,
            &step_context.settings.model_info,
            /*effort*/ None,
            ReasoningSummary::None,
            /*service_tier*/ None,
            &metadata,
            /*include_internal*/ true,
        )
        .expect("construct request");
    serde_json::from_str(
        request
            .client_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("mcp_attribution"))
            .expect("request MCP attribution"),
    )
    .expect("valid request MCP attribution")
}

async fn wait_for_live_thread_spawn_children(
    control: &LocalAgentControl,
    parent_thread_id: ThreadId,
    expected_children: &[ThreadId],
) {
    let mut expected_children = expected_children.to_vec();
    expected_children.sort_by_key(std::string::ToString::to_string);

    timeout(Duration::from_secs(5), async {
        loop {
            let mut child_ids = control
                .runtime
                .open_thread_spawn_children(parent_thread_id)
                .await
                .expect("live child list should load")
                .into_iter()
                .map(|(thread_id, _)| thread_id)
                .collect::<Vec<_>>();
            child_ids.sort_by_key(std::string::ToString::to_string);
            if child_ids == expected_children {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("expected persisted child tree");
}

async fn assert_thread_not_loaded(manager: &ThreadManager, thread_id: ThreadId) {
    match manager.get_thread(thread_id).await {
        Err(err) => match err.details() {
            CodexErrorDetails::ThreadNotFound(id) => assert_eq!(*id, thread_id),
            _ => panic!("expected ThreadNotFound, got {err:?}"),
        },
        Ok(_) => panic!("expected thread not to be loaded"),
    }
}

#[tokio::test]
async fn send_input_errors_when_manager_dropped() {
    let control = LocalAgentControl::default();
    let err = control
        .send_input(
            ThreadId::new(),
            vec![UserInput::Text {
                text: "hello".to_string(),
                text_elements: Vec::new(),
            }],
            Default::default(),
        )
        .await
        .expect_err("send_input should fail without a manager");
    assert_eq!(
        err.to_string(),
        "unsupported operation: thread manager dropped"
    );
}

#[tokio::test]
async fn get_status_returns_not_found_without_manager() {
    let control = LocalAgentControl::default();
    let got = control.get_status(ThreadId::new()).await;
    assert_eq!(got, AgentStatus::NotFound);
}

#[tokio::test]
async fn on_event_updates_status_from_task_started() {
    let status = agent_status_from_event(&EventMsg::TurnStarted(TurnStartedEvent {
        turn_attribution: None,
        turn_id: "turn-1".to_string(),
        root_turn_id: None,
        trace_id: None,
        started_at: None,
        model_context_window: None,
        collaboration_mode_kind: ModeKind::Default,
    }));
    assert_eq!(status, Some(AgentStatus::Running));
}

#[tokio::test]
async fn on_event_updates_status_from_task_complete() {
    for (error, expected) in [
        (None, AgentStatus::Completed(Some("done".to_string()))),
        (
            Some(ErrorEvent {
                misalignment: None,
                message: "denied".to_string(),
                codex_error_info: None,
            }),
            AgentStatus::Errored("denied".to_string()),
        ),
    ] {
        let status = agent_status_from_event(&EventMsg::TurnComplete(TurnCompleteEvent {
            root_turn_id: None,
            turn_id: "turn-1".to_string(),
            started_at: None,
            last_agent_message: Some("done".to_string()),
            error,
            completed_at: None,
            duration_ms: None,
            time_to_first_token_ms: None,
        }));
        assert_eq!(status, Some(expected));
    }
}

#[tokio::test]
async fn on_event_updates_status_from_error() {
    let status = agent_status_from_event(&EventMsg::Error(ErrorEvent {
        misalignment: None,
        message: "boom".to_string(),
        codex_error_info: None,
    }));

    let expected = AgentStatus::Errored("boom".to_string());
    assert_eq!(status, Some(expected));
}

#[tokio::test]
async fn on_event_updates_status_from_turn_aborted() {
    let status = agent_status_from_event(&EventMsg::TurnAborted(TurnAbortedEvent {
        root_turn_id: None,
        turn_id: Some("turn-1".to_string()),
        started_at: None,
        reason: TurnAbortReason::Interrupted,
        error: None,
        completed_at: None,
        duration_ms: None,
    }));

    let expected = AgentStatus::Interrupted;
    assert_eq!(status, Some(expected));
}

#[tokio::test]
async fn on_event_updates_status_from_shutdown_complete() {
    let status = agent_status_from_event(&EventMsg::ShutdownComplete);
    assert_eq!(status, Some(AgentStatus::Shutdown));
}

#[tokio::test]
async fn spawn_failure_context_distinguishes_execution_and_residency_capacity() {
    let mut harness = AgentControlHarness::new().await;
    harness
        .config
        .multi_agent_v2
        .max_concurrent_threads_per_session = 2;
    harness
        .control
        .runtime
        .agent_execution_limiter
        .initialize(/*max_threads*/ 1);
    let source = SessionSource::SubAgent(SubAgentSource::Other("worker".to_string()));
    let running = harness
        .control
        .execution_guard(MultiAgentVersion::V2, &source);
    let execution_error = harness
        .control
        .ensure_execution_capacity(MultiAgentVersion::V2, &source)
        .expect_err("running turn fills execution capacity");
    drop(running);
    harness
        .control
        .ensure_execution_capacity(MultiAgentVersion::V2, &source)
        .expect("execution capacity released");

    let state = harness.control.runtime.upgrade().unwrap();
    let membership = harness.control.runtime.admit_start().unwrap();
    let _resident = harness
        .control
        .reserve_v2_residency_slot(
            &state,
            &harness.config,
            &membership,
            /*thread_id*/ None,
        )
        .await
        .expect("first pending resident fits");
    let residency_error = match harness
        .control
        .reserve_v2_residency_slot(
            &state,
            &harness.config,
            &membership,
            /*thread_id*/ None,
        )
        .await
    {
        Ok(_) => panic!("pending resident fills residency capacity"),
        Err(err) => err,
    };
    assert_eq!(
        [execution_error, residency_error].map(|err| (
            err.agent_context(),
            CodexErrKind::from(&err),
            err.to_string(),
        )),
        [
            (
                Some(AgentErrorContext::ExecutionCapacity),
                CodexErrKind::AgentLimitReached,
                "agent thread limit reached".to_string()
            ),
            (
                Some(AgentErrorContext::ResidencyCapacity),
                CodexErrKind::AgentLimitReached,
                "agent thread limit reached".to_string()
            ),
        ],
    );
}

#[tokio::test]
async fn spawn_failure_context_survives_manager_and_fork_errors() {
    let harness = AgentControlHarness::new().await;
    let manager_error = LocalAgentControl::default()
        .spawn_agent(
            harness.config.clone(),
            text_input("hello"),
            /*session_source*/ None,
        )
        .await
        .expect_err("missing manager");
    let fork_error = harness
        .control
        .spawn_agent_internal(
            harness.config.clone(),
            spawn::SpawnInitialInput::UserInput(text_input("hello")),
            Some(SessionSource::SubAgent(SubAgentSource::Other(
                "worker".to_string(),
            ))),
            SpawnAgentOptions {
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await
        .expect_err("fork requires a parent spawn call id");
    assert_eq!(
        [manager_error, fork_error].map(|err| (err.agent_context(), CodexErrKind::from(&err))),
        [
            (
                Some(AgentErrorContext::ManagerUnavailable),
                CodexErrKind::UnsupportedOperation
            ),
            (Some(AgentErrorContext::ForkHistory), CodexErrKind::Fatal),
        ],
    );
}

#[tokio::test]
async fn spawn_failure_context_preserves_shutdown_during_child_startup() {
    let harness = AgentControlHarness::new().await;
    let state = harness.control.runtime.upgrade().expect("live manager");
    let parent_id = ThreadId::new();
    let spawn = harness.control.spawn_agent(
        harness.config.clone(),
        text_input("hello"),
        Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: parent_id,
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: None,
        })),
    );
    tokio::pin!(spawn);
    let shutdown = {
        // Block parent lookup after outer admission. Poll synchronously so the guard
        // never crosses an await, including the one hidden inside futures::poll!.
        let _threads = state.threads.write().await;
        assert!(
            spawn
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        harness.control.runtime.request_shutdown()
    };
    let error = spawn
        .await
        .expect_err("child admission must reject shutdown");
    assert_eq!(
        (
            error.agent_context(),
            CodexErrKind::from(&error),
            error.to_string(),
        ),
        (
            Some(AgentErrorContext::RuntimeShutdown),
            CodexErrKind::InvalidRequest,
            "agent runtime is shutting down".to_string(),
        ),
    );
    shutdown
        .wait()
        .await
        .expect("spawn releases its membership");
    let closed_children = harness
        .state_db
        .as_ref()
        .expect("manager should retain state db")
        .list_thread_spawn_children_with_status(
            parent_id,
            codex_state::DirectionalThreadSpawnEdgeStatus::Closed,
        )
        .await
        .expect("closed child edges should load");
    assert_eq!(
        closed_children.len(),
        1,
        "failed startup closes its published edge"
    );
    assert_thread_not_loaded(&harness.manager, closed_children[0]).await;
}

#[tokio::test]
async fn shared_full_history_spawn_rejects_every_identity_override() {
    let harness = AgentControlHarness::new().await;
    let mut config = harness.config.clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    let parent = harness
        .manager
        .start_thread(StartThreadOptions::new(config))
        .await
        .expect("start parent thread");
    let turn = parent.thread.session.new_default_turn().await;
    let step_context = StepContext::for_test(turn);

    for field in ["agent_type", "model", "reasoning_effort", "service_tier"] {
        let mut request = crate::thread_spawn::ThreadSpawnRequest {
            task_name: "worker".to_string(),
            message: AgentMessage::Plaintext("child task".to_string()),
            fork_mode: Some(SpawnAgentForkMode::FullHistory),
            agent_type: None,
            model: None,
            reasoning_effort: None,
            service_tier: None,
        };
        match field {
            "agent_type" => request.agent_type = Some("worker".to_string()),
            "model" => request.model = Some("unknown-model".to_string()),
            "reasoning_effort" => request.reasoning_effort = Some(ReasoningEffort::High),
            "service_tier" => request.service_tier = Some("priority".to_string()),
            _ => unreachable!("only declared identity fields are exercised"),
        }
        let result = crate::thread_spawn::spawn(
            &parent.thread.session,
            &step_context,
            "rejected-spawn",
            request,
        )
        .await;
        let Err(crate::thread_spawn::ThreadSpawnError::Preparation(message)) = result else {
            panic!("{field} must be rejected before identity or child configuration preparation");
        };
        assert!(message.contains("Full-history forks inherit"));
        assert!(message.contains(&format!("({field})")));
    }
    parent
        .thread
        .submit(Op::Shutdown {})
        .await
        .expect("parent shutdown should submit");
}

#[tokio::test]
async fn cancelled_spawn_after_input_admission_discards_child() {
    let harness = AgentControlHarness::new().await;
    let state = harness.control.runtime.upgrade().expect("live manager");
    let parent_id = ThreadId::new();
    let mut spawn = harness.control.spawn(SpawnRequest {
        caller: parent_id,
        config: harness.config.clone(),
        input: AgentInput::UserInput(text_input("child task")),
        source: SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: parent_id,
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: None,
        }),
        options: SpawnAgentOptions::default(),
    });
    let child = poll_fn(|cx| {
        assert!(spawn.as_mut().poll(cx).is_pending());
        let threads = state.threads.try_read().expect("uncontended manager");
        // On this single-thread runtime the session loop cannot consume the first
        // input until this poll returns. Leave spawn waiting for its admission reply.
        match threads.values().find(|thread| !thread.io.tx_sub.is_empty()) {
            Some(child) => Poll::Ready(Arc::clone(child)),
            None => Poll::Pending,
        }
    })
    .await;
    let child_id = child.session.thread_id();
    // This no-op goes through the same FIFO submission loop. Its receipt proves the
    // earlier input has been admitted, without polling the spawn future again.
    child
        .update_thread_settings(ThreadSettingsOverrides::default())
        .await
        .expect("input admission completed before the settings barrier");
    {
        // Only the final status lookup now needs the manager lock. Cancel there,
        // after input admission but before the backend can return its receipt.
        let _threads = state.threads.write().await;
        assert!(
            spawn
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        drop(spawn);
    }
    assert!(
        harness.control.get_agent_metadata(child_id).is_none(),
        "cancelled spawn must not leave an accepted child registered"
    );
    child.wait_until_terminated().await;
    assert_thread_not_loaded(&harness.manager, child_id).await;
    harness
        .control
        .runtime
        .request_shutdown()
        .wait()
        .await
        .expect("provisional cleanup releases tree membership");
    assert_eq!(
        harness
            .state_db
            .as_ref()
            .expect("manager should retain state db")
            .list_thread_spawn_children_with_status(
                parent_id,
                codex_state::DirectionalThreadSpawnEdgeStatus::Closed,
            )
            .await
            .expect("closed child edge should load"),
        vec![child_id],
        "cancelled startup must close its published edge"
    );
}

#[tokio::test]
async fn v2_message_spawn_counts_once_until_cancelled_cleanup_finishes() {
    let mut harness = AgentControlHarness::new().await;
    harness
        .config
        .features
        .enable(Feature::MultiAgentV2)
        .unwrap();
    // The root leaves two slots for resident children.
    harness
        .config
        .multi_agent_v2
        .max_concurrent_threads_per_session = 3;
    let state = harness.control.runtime.upgrade().expect("live manager");
    let parent_id = ThreadId::new();
    let (arrived, release) = spawn::hold_message_spawn_for_test(parent_id);
    let mut spawn = harness.control.spawn(SpawnRequest {
        caller: parent_id,
        config: harness.config.clone(),
        input: AgentInput::Message {
            message: AgentMessage::Plaintext("child task".to_string()),
            mode: MessageDeliveryMode::TriggerTurn,
        },
        source: SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: parent_id,
            depth: 1,
            agent_path: Some(AgentPath::try_from("/root/worker").unwrap()),
            agent_nickname: None,
            agent_role: None,
        }),
        options: SpawnAgentOptions::default(),
    });
    let mut arrived = Box::pin(arrived);
    poll_fn(|cx| {
        assert!(spawn.as_mut().poll(cx).is_pending());
        match arrived.as_mut().poll(cx) {
            Poll::Ready(result) => {
                Poll::Ready(result.expect("message submission reached the gate"))
            }
            Poll::Pending => Poll::Pending,
        }
    })
    .await;
    let child = state
        .threads
        .read()
        .await
        .values()
        .next()
        .cloned()
        .expect("message recipient is registered");
    let child_id = child.session.thread_id();
    child
        .update_thread_settings(ThreadSettingsOverrides::default())
        .await
        .expect("the initial message was admitted before this FIFO barrier");

    let membership = harness.control.runtime.admit_start().unwrap();
    let other = harness
        .control
        .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
        .await
        .expect("the initial message pin and spawn reservation count the same child");
    let same_child = harness
        .control
        .reserve_v2_residency_slot(&state, &harness.config, &membership, Some(child_id))
        .await
        .expect("another claim on the same child fits at capacity");
    let error = harness
        .control
        .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
        .await
        .err()
        .expect("a distinct third reservation exceeds capacity");
    assert!(matches!(
        error.details(),
        CodexErrorDetails::AgentLimitReached { .. }
    ));
    drop(same_child);

    // Shutdown must acquire this lock, so cleanup can remove the child while its
    // runtime is still being stopped and the spawn reservation must remain owned.
    let active_turn_guard = child.session.active_turn.lock().await;
    assert!(child.is_running());
    drop(spawn);
    drop(release);
    timeout(Duration::from_secs(5), async {
        loop {
            if !state.threads.read().await.contains_key(&child_id) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelled cleanup removes the registered child");
    let error = harness
        .control
        .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
        .await
        .err()
        .expect("the removed child still occupies its slot while shutdown is blocked");
    assert!(matches!(
        error.details(),
        CodexErrorDetails::AgentLimitReached { .. }
    ));
    drop(active_turn_guard);
    child.wait_until_terminated().await;
    assert_thread_not_loaded(&harness.manager, child_id).await;
    assert!(harness.control.get_agent_metadata(child_id).is_none());
    let released = timeout(Duration::from_secs(5), async {
        loop {
            match harness
                .control
                .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
                .await
            {
                Ok(slot) => break slot,
                Err(err)
                    if matches!(err.details(), CodexErrorDetails::AgentLimitReached { .. }) =>
                {
                    tokio::task::yield_now().await;
                }
                Err(err) => panic!("unexpected residency error: {err}"),
            }
        }
    })
    .await
    .expect("cancelled cleanup eventually releases the reservation");
    drop(released);
    drop(other);
    drop(membership);
    harness
        .control
        .runtime
        .request_shutdown()
        .wait()
        .await
        .expect("provisional cleanup releases tree membership");
}

#[tokio::test]
async fn cancelled_v2_spawn_keeps_claim_during_unregistered_runtime_teardown() {
    let mut harness = AgentControlHarness::new().await;
    harness
        .config
        .features
        .enable(Feature::MultiAgentV2)
        .unwrap();
    harness
        .config
        .multi_agent_v2
        .max_concurrent_threads_per_session = 2;
    let state = harness.control.runtime.upgrade().unwrap();
    let parent_id = ThreadId::new();
    let threads = state.threads.read().await;
    let arrived = state.observe_child_startup_for_test();
    let mut spawn = harness.control.spawn(SpawnRequest {
        caller: parent_id,
        config: harness.config.clone(),
        input: AgentInput::Message {
            message: AgentMessage::Plaintext("child task".to_string()),
            mode: MessageDeliveryMode::TriggerTurn,
        },
        source: SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: parent_id,
            depth: 1,
            agent_path: Some(AgentPath::try_from("/root/worker").unwrap()),
            agent_nickname: None,
            agent_role: None,
        }),
        options: SpawnAgentOptions::default(),
    });
    let mut arrived = Box::pin(arrived);
    let startup = poll_fn(|cx| {
        assert!(spawn.as_mut().poll(cx).is_pending());
        arrived.as_mut().poll(cx).map(|result| result.unwrap())
    })
    .await;
    poll_fn(|cx| {
        assert!(spawn.as_mut().poll(cx).is_pending());
        if startup.io.get().is_some() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    let session = Arc::clone(startup.session.get().expect("session has started"));
    let child_id = session.thread_id();
    let termination = startup
        .io
        .get()
        .expect("session loop started")
        .session_loop_termination
        .clone();
    assert!(!threads.contains_key(&child_id));
    let active_turn = session.active_turn.lock().await;
    let membership = harness.control.runtime.admit_start().unwrap();
    let spawn_cleanup = startup.observe_spawn_cleanup_for_test();
    drop(spawn);
    drop(threads);

    // The graph cleanup can finish before the unregistered session loop stops.
    timeout(Duration::from_secs(5), spawn_cleanup)
        .await
        .expect("pending spawn completed its cleanup")
        .expect("cleanup observer notified");
    let closed = harness
        .state_db
        .as_ref()
        .unwrap()
        .list_thread_spawn_children_with_status(
            parent_id,
            codex_state::DirectionalThreadSpawnEdgeStatus::Closed,
        )
        .await
        .unwrap();
    assert!(closed.contains(&child_id));
    let mut still_running = Box::pin(termination.clone());
    assert!(futures::poll!(still_running.as_mut()).is_pending());
    assert!(matches!(
        harness
            .control
            .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
            .await
            .err()
            .expect("startup still occupies capacity")
            .details(),
        CodexErrorDetails::AgentLimitReached { .. }
    ));
    drop(active_turn);
    timeout(Duration::from_secs(5), termination)
        .await
        .expect("exact startup runtime stopped");
    timeout(Duration::from_secs(5), async {
        loop {
            if harness
                .control
                .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
                .await
                .is_ok()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("startup cleanup released the claim");
    assert_thread_not_loaded(&harness.manager, child_id).await;
}

#[tokio::test]
async fn cancelled_spawn_does_not_remove_a_different_registered_session() {
    let mut harness = AgentControlHarness::new().await;
    harness
        .config
        .features
        .enable(Feature::MultiAgentV2)
        .unwrap();
    harness.config.ephemeral = true;
    let mut losing_harness = AgentControlHarness::new().await;
    losing_harness.config.ephemeral = true;
    let child_id = ThreadId::new();
    let winner = harness
        .manager
        .start_thread(StartThreadOptions {
            reserved_thread_id: Some(child_id),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start the registered winner");
    let loser = losing_harness
        .manager
        .start_thread(StartThreadOptions {
            reserved_thread_id: Some(child_id),
            ..StartThreadOptions::new(losing_harness.config.clone())
        })
        .await
        .expect("start the distinct same-ID session");
    assert_eq!(winner.thread_id, child_id);
    assert_eq!(loser.thread_id, child_id);
    assert!(!Arc::ptr_eq(&loser.thread.session, &winner.thread.session));

    let startup = Arc::new(crate::session::startup::SessionStartup::default());
    startup.set_session(Arc::clone(&loser.thread.session));
    let state = harness.control.runtime.upgrade().unwrap();
    let membership = harness.control.runtime.admit_start().unwrap();
    let mut slot = harness
        .control
        .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
        .await
        .expect("reserve the provisional child slot");
    slot.bind(child_id);

    let spawn_cleanup = startup.observe_spawn_cleanup_for_test();
    let pending = PendingSpawn::new(
        state,
        child_id,
        membership,
        SpawnOwner::Local {
            residency: Some(slot.into_lease()),
            startup,
        },
    );
    drop(pending);
    timeout(Duration::from_secs(5), spawn_cleanup)
        .await
        .expect("pending cleanup finishes")
        .expect("cleanup observer notified");

    timeout(Duration::from_secs(5), loser.thread.shutdown_and_wait())
        .await
        .expect("the separate fixture runtime stops")
        .expect("shut down the separate fixture runtime");
    let removed_loser = losing_harness
        .manager
        .remove_thread(&child_id)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&removed_loser, &loser.thread));
    let still_registered = harness.manager.get_thread(child_id).await.unwrap();
    assert!(Arc::ptr_eq(&still_registered, &winner.thread));
    timeout(
        Duration::from_secs(5),
        winner
            .thread
            .update_thread_settings(ThreadSettingsOverrides::default()),
    )
    .await
    .expect("winner responds after cleanup")
    .expect("winning runtime remains usable");
    timeout(Duration::from_secs(5), winner.thread.shutdown_and_wait())
        .await
        .expect("winner runtime stops")
        .expect("shut down the winner runtime");
    let removed_winner = harness.manager.remove_thread(&child_id).await.unwrap();
    assert!(Arc::ptr_eq(&removed_winner, &winner.thread));
}

#[tokio::test]
async fn spawn_agent_errors_when_manager_dropped() {
    let control = LocalAgentControl::default();
    let (_home, config) = test_config().await;
    let err = control
        .spawn_agent(config, text_input("hello"), /*session_source*/ None)
        .await
        .expect_err("spawn_agent should fail without a manager");
    assert_eq!(
        err.to_string(),
        "unsupported operation: thread manager dropped"
    );
}

#[tokio::test]
async fn resume_agent_errors_when_manager_dropped() {
    let control = LocalAgentControl::default();
    let (_home, config) = test_config().await;
    let err = control
        .resume_agent_from_rollout(config, ThreadId::new(), SessionSource::Exec)
        .await
        .expect_err("resume_agent should fail without a manager");
    assert_eq!(
        err.to_string(),
        "unsupported operation: thread manager dropped"
    );
}

#[tokio::test]
async fn send_input_errors_when_thread_missing() {
    let harness = AgentControlHarness::new().await;
    let thread_id = ThreadId::new();
    let err = harness
        .control
        .send_input(
            thread_id,
            vec![UserInput::Text {
                text: "hello".to_string(),
                text_elements: Vec::new(),
            }],
            Default::default(),
        )
        .await
        .expect_err("send_input should fail for missing thread");
    assert_matches!(
        err.details(),
        CodexErrorDetails::ThreadNotFound(id) if *id == thread_id
    );
}

#[tokio::test]
async fn get_status_returns_not_found_for_missing_thread() {
    let harness = AgentControlHarness::new().await;
    let status = harness.control.get_status(ThreadId::new()).await;
    assert_eq!(status, AgentStatus::NotFound);
}

#[tokio::test]
async fn get_status_returns_pending_init_for_new_thread() {
    let harness = AgentControlHarness::new().await;
    let (thread_id, _) = harness.start_thread().await;
    let status = harness.control.get_status(thread_id).await;
    assert_eq!(status, AgentStatus::PendingInit);
}

#[tokio::test]
async fn subscribe_status_errors_for_missing_thread() {
    let harness = AgentControlHarness::new().await;
    let thread_id = ThreadId::new();
    let err = harness
        .control
        .subscribe_status(thread_id)
        .await
        .err()
        .expect("subscribe_status should fail for missing thread");
    assert_matches!(
        err.details(),
        CodexErrorDetails::ThreadNotFound(id) if *id == thread_id
    );
}

#[tokio::test]
async fn subscribe_status_updates_on_shutdown() {
    let harness = AgentControlHarness::new().await;
    let (thread_id, thread) = harness.start_thread().await;
    let mut status_rx = harness
        .control
        .subscribe_status(thread_id)
        .await
        .expect("subscribe_status should succeed");
    let _ = thread
        .submit(Op::Shutdown {})
        .await
        .expect("shutdown should submit");
    thread.wait_until_terminated().await;

    // The update arrives before the first poll, without replacing the initial snapshot.
    let initial = status_rx
        .next()
        .await
        .expect("initial snapshot")
        .expect("snapshot");
    assert_eq!(initial.status(), Some(&AgentStatus::PendingInit));
    let shutdown = status_rx
        .next()
        .await
        .expect("shutdown snapshot")
        .expect("snapshot");
    assert_eq!(shutdown.status(), Some(&AgentStatus::Shutdown));
}

#[tokio::test]
async fn send_input_submits_user_message() {
    let harness = AgentControlHarness::new().await;
    let (thread_id, thread) = harness.start_thread().await;

    let submission_id = harness
        .control
        .send_input(
            thread_id,
            vec![UserInput::Text {
                text: "hello from tests".to_string(),
                text_elements: Vec::new(),
            }],
            Default::default(),
        )
        .await
        .expect("send_input should succeed");
    assert!(!submission_id.is_empty());
    wait_for_recorded_user_message(thread.as_ref(), "hello from tests").await;
}

#[tokio::test]
async fn send_inter_agent_communication_without_turn_queues_message_without_triggering_turn() {
    let harness = AgentControlHarness::new().await;
    let (thread_id, thread) = harness.start_thread().await;
    let communication = InterAgentCommunication::new(
        AgentPath::root(),
        AgentPath::try_from("/root/worker").expect("agent path"),
        Vec::new(),
        "hello from tests".to_string(),
        /*trigger_turn*/ false,
    );

    let submission_id = harness
        .control
        .send_inter_agent_communication(
            thread_id,
            communication.clone(),
            AgentCommunicationContext::new(AgentCommunicationKind::Message, ThreadId::new()),
            Default::default(),
        )
        .await
        .expect("send_inter_agent_communication should succeed");
    assert!(!submission_id.is_empty());

    let expected = (
        thread_id,
        Op::InterAgentCommunication {
            communication: communication.clone(),
            start_options: Default::default(),
        },
    );
    let captured = harness
        .manager
        .captured_ops()
        .into_iter()
        .find(|entry| captured_op_matches(entry, &expected));
    assert!(captured.is_some());

    timeout(Duration::from_secs(5), async {
        loop {
            if thread
                .session
                .input_queue
                .has_pending_input(&thread.session.active_turn)
                .await
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("inter-agent communication should stay pending");

    let history = thread.session.clone_history().await;
    assert!(!history_contains_assistant_inter_agent_communication(
        history.raw_items(),
        &communication
    ));
}

#[tokio::test]
async fn ensure_v2_agent_loaded_reloads_registered_unloaded_agent() {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::FullIdentity,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

// Merge-safety anchor: loaded V2 admission retains legitimate committed settings without replacing the immutable child birth binding.
#[test_case::test_case(false; "sender")]
#[test_case::test_case(true; "parent")]
#[tokio::test]
async fn ensure_v2_agent_loaded_preserves_committed_settings(parent_owned: bool) {
    let (home, mut config) = test_config().await;
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("enable multi-agent v2");
    config
        .features
        .enable(Feature::Sqlite)
        .expect("enable SQLite");
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let (_, root) = harness.start_thread().await;
    let control = &root
        .session
        .services
        .local_agent_runtime
        .control(root.session.session_id());
    let child_id = spawn_v2_reload_test_child(
        control,
        harness.config.clone(),
        &root,
        "worker",
        /*agent_role*/ None,
        /*fork_mode*/ None,
    )
    .await
    .thread_id;
    let child = harness
        .manager
        .get_thread(child_id)
        .await
        .expect("loaded child");
    persist_thread_for_tree_resume(&child, "child persisted").await;
    let birth_identity = control
        .runtime
        .registry
        .agent_identity_snapshot_for_thread(child_id)
        .expect("child birth identity");
    let birth_binding = child
        .session
        .get_config()
        .await
        .agent_usage_hint_binding
        .clone();
    child
        .session
        .update_settings(SessionSettingsUpdate {
            step_settings: StepSettingsUpdate {
                model: Some("gpt-5.4".to_string()),
                effort: Some(Some(ReasoningEffort::Low)),
                reasoning_summary: Some(ReasoningSummary::Concise),
                service_tier: Some(Some("priority".to_string())),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .expect("commit child settings");
    let committed_identity = child.session.agent_identity_snapshot().await;
    let committed_settings = child.session.thread_settings_snapshot().await;
    assert_eq!(committed_settings.model, "gpt-5.4");
    assert_eq!(
        committed_settings.reasoning_effort,
        Some(ReasoningEffort::Low)
    );
    assert_eq!(
        committed_settings.reasoning_summary,
        Some(ReasoningSummary::Concise),
    );
    assert_eq!(committed_settings.service_tier.as_deref(), Some("priority"));
    assert_ne!(committed_identity, birth_identity);
    assert_eq!(
        child.session.get_config().await.agent_usage_hint_binding,
        birth_binding,
    );

    control
        .ensure_v2_agent_loaded(
            harness.config.clone(),
            child_id,
            parent_owned.then(|| Arc::clone(&root)),
        )
        .await
        .expect("loaded child should accept committed settings");

    assert!(Arc::ptr_eq(
        &child,
        &harness
            .manager
            .get_thread(child_id)
            .await
            .expect("same child"),
    ));
    assert_eq!(
        child.session.agent_identity_snapshot().await,
        committed_identity,
    );
    assert_eq!(
        child.session.thread_settings_snapshot().await,
        committed_settings,
    );
    assert_eq!(
        child.session.get_config().await.agent_usage_hint_binding,
        birth_binding,
    );
    assert_eq!(
        control
            .runtime
            .registry
            .agent_identity_snapshot_for_thread(child_id),
        Some(birth_identity),
    );
}

#[tokio::test]
async fn ensure_v2_child_loaded_preserves_evicted_parent_authority() {
    check_v2_agent_reload(
        V2ReloadRoute::NestedParent,
        V2ReloadExpectation::FullIdentity,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[tokio::test]
async fn ensure_v2_agent_loaded_recovers_settings_outside_bounded_model_context() {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::BoundedModelContext,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[tokio::test]
async fn ensure_v2_agent_loaded_rejects_absent_persisted_settings_snapshot() {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::MissingSettingsSnapshot,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[tokio::test]
async fn ensure_v2_agent_loaded_rejects_legacy_missing_shell_state() {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::MissingShellState,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[test_case::test_case("agent_role_feature_opt_outs"; "feature opt-outs")]
#[test_case::test_case("agent_role_skill_restrictions"; "skill restrictions")]
#[test_case::test_case("developer_instructions"; "developer instructions")]
#[test_case::test_case("model_context_window"; "context window")]
#[test_case::test_case("model_auto_compact_token_limit"; "auto-compaction limit")]
#[test_case::test_case("model_auto_compact_token_limit_scope"; "auto-compaction limit scope")]
#[tokio::test]
async fn ensure_v2_agent_loaded_rejects_legacy_missing_birth_identity_field(field: &'static str) {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::MissingBirthIdentityField(field),
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[tokio::test]
async fn ensure_v2_agent_loaded_restores_explicitly_absent_numeric_birth_fields_from_requesting_thread_snapshot()
 {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::ExplicitlyAbsentNumericBirthFields,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[tokio::test]
async fn ensure_v2_agent_loaded_restores_child_with_compressed_ancestor() {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::CompressedAncestor,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[test_case::test_case(FullHistoryUsageHintSource::Configured; "configured hint")]
#[test_case::test_case(FullHistoryUsageHintSource::LocalMarked; "local marked hint")]
#[tokio::test]
async fn ensure_v2_agent_loaded_restores_full_history_usage_hint_binding(
    usage_hint_source: FullHistoryUsageHintSource,
) {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::FullHistoryUsageHint,
        usage_hint_source,
    )
    .await;
}

#[test_case::test_case(FullHistoryUsageHintSource::Configured; "configured hint")]
#[test_case::test_case(FullHistoryUsageHintSource::LocalMarked; "local marked hint")]
#[tokio::test]
async fn resumed_v2_root_restores_paginated_full_history_usage_hint_binding(
    usage_hint_source: FullHistoryUsageHintSource,
) {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::ResumedRootFullHistoryUsageHint,
        usage_hint_source,
    )
    .await;
}

#[tokio::test]
async fn resumed_v2_root_rejects_missing_canonical_usage_hint_binding() {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::MissingUsageHintBinding,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[tokio::test]
async fn resumed_v2_root_rejects_oversized_canonical_usage_hint_binding() {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::OversizedUsageHintBinding,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[tokio::test]
async fn resumed_v2_root_restores_persisted_developer_instructions_after_compaction() {
    check_v2_agent_reload(
        V2ReloadRoute::Sender,
        V2ReloadExpectation::CompactedColdIdentity,
        FullHistoryUsageHintSource::Configured,
    )
    .await;
}

#[tokio::test]
async fn cancelled_v2_send_finishes_reload_registration() {
    let (home, mut config) = test_config().await;
    config.features.enable(Feature::MultiAgentV2).unwrap();
    config.features.enable(Feature::Sqlite).unwrap();
    // The root leaves exactly one resident child slot available.
    config.multi_agent_v2.max_concurrent_threads_per_session = 2;
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let (parent_id, parent) = harness.start_paginated_thread().await;
    let control = parent
        .session
        .services
        .local_agent_runtime
        .control(parent.session.session_id());
    let child = spawn_v2_reload_test_child(
        &control,
        harness.config.clone(),
        &parent,
        "worker",
        /*agent_role*/ None,
        /*fork_mode*/ None,
    )
    .await;
    let child_id = child.thread_id;
    let thread = harness.manager.get_thread(child_id).await.unwrap();
    thread
        .inject_response_items(vec![assistant_message(
            "child persisted",
            Some(MessagePhase::FinalAnswer),
        )])
        .await
        .unwrap();
    // The existing fixture has no task runner to finish its initial turn.
    thread.session.mark_interrupted();
    *thread.session.active_turn.lock().await = None;
    assert_eq!(
        harness.manager.try_evict_v2_thread(thread).await.unwrap(),
        ThreadEvictionOutcome::Evicted,
    );
    assert!(
        control
            .runtime
            .registry
            .evicted_environments(child_id)
            .is_some()
    );

    let followup_request = |message: &str| SendRequest {
        caller: parent_id,
        target: AgentTarget::Id(child_id),
        resume_config: harness.config.clone(),
        input: AgentInput::Message {
            message: AgentMessage::Plaintext(message.to_string()),
            mode: MessageDeliveryMode::TriggerTurn,
        },
        start_options: Default::default(),
    };
    let mut created = harness.manager.subscribe_thread_created();
    let state = control.runtime.upgrade().unwrap();
    let mut send = control.send(followup_request("cancelled follow-up"));
    let (reloaded, pin_blocker) = poll_fn(|cx| {
        assert!(send.as_mut().poll(cx).is_pending());
        let Ok(threads) = state.threads.try_read() else {
            return Poll::Pending;
        };
        let Some(reloaded) = threads.get(&child_id).cloned() else {
            return Poll::Pending;
        };
        // On this single-thread runtime, intercept publication before the detached
        // registration task can acquire its residency pin.
        let pin_blocker = Arc::clone(&reloaded.residency_gate)
            .try_write_owned()
            .expect("reload registration has not acquired its pin yet");
        Poll::Ready((reloaded, pin_blocker))
    })
    .await;
    tokio::task::yield_now().await;
    assert!(matches!(
        created.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    drop(send);
    drop(pin_blocker);

    assert_eq!(
        timeout(Duration::from_secs(5), created.recv())
            .await
            .expect("cancelled sender must not cancel reload registration")
            .unwrap(),
        child_id,
    );
    assert!(
        control
            .runtime
            .registry
            .evicted_environments(child_id)
            .is_none()
    );
    // Evict and reload again with the single child slot. This also catches a leaked
    // pin or pending residency reservation left behind by the cancelled sender.
    assert_eq!(
        harness.manager.try_evict_v2_thread(reloaded).await.unwrap(),
        ThreadEvictionOutcome::Evicted,
    );
    let receipt = control
        .send(followup_request("follow-up after cancellation"))
        .await
        .expect("follow-up should reload the same child after cancellation");
    assert_eq!(receipt.thread_id, child_id);
    let messages: Vec<_> = harness
        .manager
        .captured_ops()
        .into_iter()
        .filter_map(|(thread_id, op)| match op {
            Op::InterAgentCommunication { communication, .. } if thread_id == child_id => {
                Some(communication)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        messages,
        vec![InterAgentCommunication::new(
            AgentPath::root(),
            child.metadata.agent_path.unwrap(),
            Vec::new(),
            "Message Type: NEW_TASK\nTask name: /root/worker\nSender: /root\nPayload:\nfollow-up after cancellation".to_string(),
            /*trigger_turn*/ true,
        )],
    );
}

#[tokio::test]
async fn cancelled_reload_winner_pin_keeps_tree_shutdown_pending() {
    #[derive(Default)]
    struct HeldChildStart {
        gate: std::sync::Mutex<
            Option<(
                ThreadId,
                tokio::sync::oneshot::Sender<()>,
                tokio::sync::oneshot::Receiver<()>,
            )>,
        >,
    }

    impl codex_extension_api::ThreadLifecycleContributor<Config> for HeldChildStart {
        fn on_thread_start<'a>(
            &'a self,
            input: codex_extension_api::ThreadStartInput<'a, Config>,
        ) -> codex_extension_api::ExtensionFuture<'a, ()> {
            let gate = {
                let mut gate = self.gate.lock().unwrap();
                if !input.config.ephemeral
                    && gate.as_ref().is_some_and(|(parent_id, ..)| {
                        input.session_source.parent_thread_id() == Some(*parent_id)
                    })
                {
                    gate.take()
                } else {
                    None
                }
            };
            Box::pin(async move {
                if let Some((_, arrived, release)) = gate {
                    let _ = arrived.send(());
                    let _ = release.await;
                }
            })
        }
    }

    let (home, mut config) = test_config().await;
    config.features.enable(Feature::MultiAgentV2).unwrap();
    config.features.enable(Feature::Sqlite).unwrap();
    config.multi_agent_v2.max_concurrent_threads_per_session = 2;
    let state_db = init_state_db(&config).await;
    let mut manager = ThreadManager::with_models_provider_home_and_state_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        state_db.clone(),
    );
    let held_start = Arc::new(HeldChildStart::default());
    manager.set_test_thread_lifecycle_contributor(held_start.clone());
    let control = manager.agent_control();
    let harness = AgentControlHarness {
        _home: home,
        config,
        state_db,
        manager,
        control,
    };
    let (parent_id, parent) = harness.start_paginated_thread().await;
    assert_eq!(
        parent
            .session
            .set_multi_agent_version_if_unset(MultiAgentVersion::V2),
        MultiAgentVersion::V2
    );
    let control = parent
        .session
        .services
        .local_agent_runtime
        .control(parent.session.session_id());
    let child = spawn_v2_reload_test_child(
        &control,
        harness.config.clone(),
        &parent,
        "worker",
        /*agent_role*/ None,
        /*fork_mode*/ None,
    )
    .await;
    let child_id = child.thread_id;
    let original = harness.manager.get_thread(child_id).await.unwrap();
    let winner_source = original.session_source.clone();
    original
        .inject_response_items(vec![assistant_message(
            "child persisted",
            Some(MessagePhase::FinalAnswer),
        )])
        .await
        .unwrap();
    original.session.mark_interrupted();
    *original.session.active_turn.lock().await = None;
    assert_eq!(
        harness.manager.try_evict_v2_thread(original).await.unwrap(),
        ThreadEvictionOutcome::Evicted,
    );
    assert!(
        control
            .runtime
            .registry
            .evicted_environments(child_id)
            .is_some()
    );

    let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    *held_start.gate.lock().unwrap() = Some((parent_id, arrived_tx, release_rx));
    let mut reload = Box::pin(control.ensure_v2_agent_loaded(
        harness.config.clone(),
        child_id,
        /*parent*/ None,
    ));
    let mut arrived = Box::pin(arrived_rx);
    timeout(
        Duration::from_secs(5),
        poll_fn(|cx| {
            assert!(reload.as_mut().poll(cx).is_pending());
            arrived.as_mut().poll(cx).map(|result| result.unwrap())
        }),
    )
    .await
    .expect("cold reload reaches its startup callback");

    let mut winner_config = harness.config.clone();
    winner_config.ephemeral = true;
    let winner = timeout(
        Duration::from_secs(5),
        harness.manager.start_thread(StartThreadOptions {
            reserved_thread_id: Some(child_id),
            session_source: Some(winner_source),
            ..StartThreadOptions::new(winner_config)
        }),
    )
    .await
    .expect("winner startup completes while the loser is held")
    .expect("register the independently owned same-ID winner");
    assert_eq!(
        winner.thread.multi_agent_version(),
        Some(MultiAgentVersion::V2)
    );
    assert!(matches!(
        &winner.thread.session_source,
        SessionSource::SubAgent(_)
    ));
    assert!(!Arc::ptr_eq(
        &control.runtime.registry,
        &winner.thread.session.services.local_agent_runtime.registry,
    ));
    let pin_blocker = Arc::clone(&winner.thread.residency_gate)
        .write_owned()
        .await;
    assert!(
        control
            .runtime
            .registry
            .evicted_environments(child_id)
            .is_some()
    );
    release_tx.send(()).unwrap();

    // The successful registration path cannot clear this marker while the pin is held.
    timeout(
        Duration::from_secs(5),
        poll_fn(|cx| {
            assert!(reload.as_mut().poll(cx).is_pending());
            if control
                .runtime
                .registry
                .evicted_environments(child_id)
                .is_none()
            {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }),
    )
    .await
    .expect("duplicate startup reached the registered-winner fallback");
    drop(reload);

    let shutdown = harness
        .manager
        .request_agent_tree_shutdown(parent_id)
        .await
        .unwrap();
    timeout(Duration::from_secs(5), parent.shutdown_and_wait())
        .await
        .expect("parent runtime stops")
        .expect("shut down the parent runtime");
    let mut wait = Box::pin(shutdown.wait());
    assert!(
        futures::poll!(wait.as_mut()).is_pending(),
        "the admitted winner pin is still held"
    );
    drop(pin_blocker);
    timeout(Duration::from_secs(5), wait)
        .await
        .expect("tree wait finishes after the winner pin")
        .expect("tree shutdown completed cleanly");
    let registered = harness.manager.get_thread(child_id).await.unwrap();
    assert!(Arc::ptr_eq(&registered, &winner.thread));
    timeout(
        Duration::from_secs(5),
        winner
            .thread
            .update_thread_settings(ThreadSettingsOverrides::default()),
    )
    .await
    .expect("winner responds after tree shutdown")
    .expect("the winner remains usable");
    timeout(Duration::from_secs(5), winner.thread.shutdown_and_wait())
        .await
        .expect("winner runtime stops")
        .expect("shut down the winner runtime");
    harness.manager.remove_thread(&child_id).await;
    harness.manager.remove_thread(&parent_id).await;
}

struct HeldResumeLifecycle {
    gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
}

impl codex_extension_api::ThreadLifecycleContributor<Config> for HeldResumeLifecycle {
    fn on_thread_resume<'a>(
        &'a self,
        _input: codex_extension_api::ThreadResumeInput<'a>,
    ) -> codex_extension_api::ExtensionFuture<'a, ()> {
        let gate = self.gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some((arrived, release)) = gate {
                let _ = arrived.send(());
                let _ = release.await;
            }
        })
    }
}

#[tokio::test]
async fn cancelled_v2_reload_keeps_claim_during_registered_runtime_teardown() {
    let (home, mut config) = test_config().await;
    config.features.enable(Feature::MultiAgentV2).unwrap();
    config.features.enable(Feature::Sqlite).unwrap();
    config.multi_agent_v2.max_concurrent_threads_per_session = 2;
    let state_db = init_state_db(&config).await;
    let mut manager = ThreadManager::with_models_provider_home_and_state_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        state_db.clone(),
    );
    let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    manager.set_test_thread_lifecycle_contributor(Arc::new(HeldResumeLifecycle {
        gate: std::sync::Mutex::new(Some((arrived_tx, release_rx))),
    }));
    let control = manager.agent_control();
    let harness = AgentControlHarness {
        _home: home,
        config,
        state_db,
        manager,
        control,
    };
    let (parent_id, parent) = harness.start_paginated_thread().await;
    let control = parent
        .session
        .services
        .local_agent_runtime
        .control(parent.session.session_id());
    let child = spawn_v2_reload_test_child(
        &control,
        harness.config.clone(),
        &parent,
        "worker",
        None,
        None,
    )
    .await;
    let child_id = child.thread_id;
    let thread = harness.manager.get_thread(child_id).await.unwrap();
    thread
        .inject_response_items(vec![assistant_message(
            "child persisted",
            Some(MessagePhase::FinalAnswer),
        )])
        .await
        .unwrap();
    thread.session.mark_interrupted();
    *thread.session.active_turn.lock().await = None;
    assert_eq!(
        harness.manager.try_evict_v2_thread(thread).await.unwrap(),
        ThreadEvictionOutcome::Evicted
    );

    let state = control.runtime.upgrade().unwrap();
    let mut send = control.send(SendRequest {
        caller: parent_id,
        target: AgentTarget::Id(child_id),
        resume_config: harness.config.clone(),
        input: AgentInput::Message {
            message: AgentMessage::Plaintext("cancelled follow-up".to_string()),
            mode: MessageDeliveryMode::TriggerTurn,
        },
        start_options: Default::default(),
    });
    let mut arrived = Box::pin(arrived_rx);
    poll_fn(|cx| {
        assert!(send.as_mut().poll(cx).is_pending());
        arrived.as_mut().poll(cx).map(|result| result.unwrap())
    })
    .await;
    let reloaded = state
        .get_thread(child_id)
        .await
        .expect("resume callback follows registration");
    let active_turn = reloaded.session.active_turn.lock().await;
    let membership = control.runtime.admit_start().unwrap();
    drop(send);
    drop(release_tx);
    timeout(Duration::from_secs(5), async {
        loop {
            if state.get_thread(child_id).await.is_err() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cleanup removed only its registered session");
    let mut still_running = Box::pin(reloaded.wait_until_terminated());
    assert!(futures::poll!(still_running.as_mut()).is_pending());
    assert!(matches!(
        control
            .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
            .await
            .err()
            .expect("reload teardown still occupies capacity")
            .details(),
        CodexErrorDetails::AgentLimitReached { .. }
    ));
    drop(active_turn);
    timeout(Duration::from_secs(5), reloaded.wait_until_terminated())
        .await
        .expect("exact reloaded runtime stopped");
    timeout(Duration::from_secs(5), async {
        loop {
            if control
                .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
                .await
                .is_ok()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reload cleanup released the claim");
    state
        .read_stored_thread(codex_thread_store::ReadThreadParams {
            thread_id: child_id,
            include_archived: true,
            include_history: false,
        })
        .await
        .expect("cancelled reload preserves the stored child");
}

#[derive(Clone, Copy)]
enum V2ReloadRoute {
    Sender,
    NestedParent,
}

#[derive(Clone, Copy)]
enum V2ReloadExpectation {
    FullIdentity,
    FullHistoryUsageHint,
    ResumedRootFullHistoryUsageHint,
    BoundedModelContext,
    MissingSettingsSnapshot,
    MissingShellState,
    MissingBirthIdentityField(&'static str),
    ExplicitlyAbsentNumericBirthFields,
    MissingUsageHintBinding,
    OversizedUsageHintBinding,
    CompressedAncestor,
    CompactedColdIdentity,
}

#[derive(Clone, Copy)]
enum FullHistoryUsageHintSource {
    Configured,
    LocalMarked,
}

const COMPACTED_COLD_DEVELOPER_INSTRUCTIONS: &str =
    "compacted cold developer instructions survive reload";
const COMPACTED_COLD_BASE_INSTRUCTIONS: &str = "Before.\n\n## Planning\nYou have access to an `update_plan` tool which tracks steps.\n\n### Examples\nKeep steps current.\n\n## Work\nImplement.\n\n## `update_plan`\nUpdate the checklist.\n\n# Next\n## Planning\nDiscuss architecture and inspect update_plan before editing.\n";
const RELOAD_ROLE_INSTRUCTIONS: &str = "role-specific instructions survive child reload";
const RELOAD_GLOBAL_INSTRUCTIONS: &str = "global instructions remain the descendant default";

async fn spawn_v2_reload_test_child(
    control: &LocalAgentControl,
    config: Config,
    parent: &CodexThread,
    task_name: &str,
    agent_role: Option<&str>,
    fork_mode: Option<SpawnAgentForkMode>,
) -> LiveAgent {
    let source = thread_spawn_source(
        parent.session.thread_id,
        &parent.session_source,
        next_thread_spawn_depth(&parent.session_source),
        agent_role,
        Some(task_name.to_string()),
    )
    .expect("child source");
    control
        .spawn_agent_with_metadata(
            config,
            text_input("hello child"),
            source,
            SpawnAgentOptions {
                fork_parent_spawn_call_id: fork_mode
                    .as_ref()
                    .map(|_| "spawn-call-v2-reload".to_string()),
                fork_mode,
                parent_thread_id: Some(parent.session.thread_id),
                ..Default::default()
            },
        )
        .await
        .expect("spawn_agent should succeed")
}

async fn assert_reloaded_usage_hint(child: &CodexThread, step: &StepContext, expected: &str) {
    let (_, updates) = child
        .session
        .build_world_state_for_step(step, /*new_window*/ true)
        .await
        .expect("reloaded child world state should build")
        .render_full();
    // Incremental tools put base instructions in the prefix, not among the usage-hint fragments.
    let (_, context) = split_prefix_updates(updates);
    // Merge-safety anchor: both marked and unmarked frozen parent hints must render exactly once on reload.
    let hints = expect_fragments(context)
        .into_iter()
        .filter(|fragment| {
            matches!(
                fragment.content_kind().as_str(),
                MultiAgentUsageHint::KIND | MultiAgentRoleInstructions::KIND
            )
        })
        .map(|fragment| fragment.body().into_text().expect("usage hint text"))
        .collect::<Vec<_>>();
    assert_eq!(hints, [expected]);
}

// Merge-safety anchor: V2 reload and fork tests retain persisted identity, raw usage-hint text,
// marker state, and post-compaction recovery-proof invariants as rollout fields evolve.
async fn check_v2_agent_reload(
    route: V2ReloadRoute,
    expectation: V2ReloadExpectation,
    usage_hint_source: FullHistoryUsageHintSource,
) {
    let captures_explicitly_absent_numeric_birth_fields = matches!(
        expectation,
        V2ReloadExpectation::ExplicitlyAbsentNumericBirthFields
    );
    if captures_explicitly_absent_numeric_birth_fields {
        assert!(matches!(route, V2ReloadRoute::Sender));
    }
    let (home, mut config) = test_config().await;
    if matches!(route, V2ReloadRoute::Sender)
        && matches!(expectation, V2ReloadExpectation::FullIdentity)
    {
        // Parent metadata need not support Daybreak to reconstruct a Standard-only recipient.
        config.agent_role_daybreak = Some(true);
    }
    let uses_full_history_usage_hint = matches!(
        expectation,
        V2ReloadExpectation::FullHistoryUsageHint
            | V2ReloadExpectation::ResumedRootFullHistoryUsageHint
            | V2ReloadExpectation::OversizedUsageHintBinding
    );
    let uses_compacted_cold_identity =
        matches!(expectation, V2ReloadExpectation::CompactedColdIdentity);
    let uses_role_instruction_snapshot = matches!(route, V2ReloadRoute::NestedParent)
        && matches!(expectation, V2ReloadExpectation::FullIdentity);
    let _ = config.features.enable(Feature::MultiAgentV2);
    let _ = config.features.enable(Feature::Sqlite);
    if uses_compacted_cold_identity {
        config.update_plan_enabled = false;
        config.model_catalog = None;
    }
    if matches!(
        expectation,
        V2ReloadExpectation::MissingShellState | V2ReloadExpectation::CompressedAncestor
    ) {
        config
            .features
            .enable(Feature::ShellTool)
            .expect("shell tool should be enabled for persisted-state reload fixture");
    }
    config.model = Some("gpt-5.6-sol".to_string());
    if uses_full_history_usage_hint {
        match usage_hint_source {
            FullHistoryUsageHintSource::Configured => {
                config.multi_agent_v2.root_agent_usage_hint_text =
                    Some("full-history parent reload guidance".to_string());
                config.multi_agent_v2.subagent_usage_hint_text =
                    Some("full-history parent subagent guidance".to_string());
            }
            FullHistoryUsageHintSource::LocalMarked => {
                assert!(
                    config.multi_agent_v2.root_agent_usage_hint_text.is_none()
                        && config.multi_agent_v2.subagent_usage_hint_text.is_none(),
                    "local role fixture must not configure a root or subagent usage hint"
                );
            }
        }
    }
    let role_path = config.codex_home.join("worker.toml");
    let role_instructions_path = config.codex_home.join("worker-instructions.md");
    let role_instructions_config = if uses_role_instruction_snapshot {
        std::fs::write(&role_instructions_path, RELOAD_ROLE_INSTRUCTIONS)
            .expect("write worker role instructions");
        config.multi_agent_v2.subagent_instructions = Some(Arc::from(RELOAD_GLOBAL_INSTRUCTIONS));
        "\n[features.multi_agent_v2]\nsubagent_instructions_file = \"worker-instructions.md\"\n"
    } else {
        ""
    };
    let role_model_limits = if !captures_explicitly_absent_numeric_birth_fields {
        "model_context_window = 196000\nmodel_auto_compact_token_limit = 160000\nmodel_auto_compact_token_limit_scope = \"body_after_prefix\"\n"
    } else {
        Default::default()
    };
    std::fs::write(
        &role_path,
        format!(
            r#"model = "role-file-model"
daybreak = false
{role_model_limits}

[features]
apps = false
plugins = false

[skills]
include_instructions = false

[skills.bundled]
enabled = false

[[skills.config]]
name = "restricted-skill"
enabled = false
{role_instructions_config}
"#,
        ),
    )
    .expect("write worker role config");
    config.agent_roles.insert(
        "worker".to_string(),
        AgentRoleConfig {
            description: Some("Worker role used to prove reload snapshot ownership".to_string()),
            config_file: Some(role_path.clone().to_path_buf()),
            nickname_candidates: None,
        },
    );
    config.multi_agent_v2.max_concurrent_threads_per_session = 3;
    config.permissions.allow_login_shell = true;
    config
        .permissions
        .set_permission_profile(PermissionProfile::read_only())
        .expect("read-only parent profile");
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let client_mcp_extensions =
        ClientMcpExtensions::new([(OPENAI_FORM_EXTENSION_ID.to_string(), serde_json::json!({}))]);
    let root = harness
        .manager
        .start_thread(StartThreadOptions {
            client_mcp_extensions: client_mcp_extensions.clone(),
            user_instructions: Some(LoadedUserInstructions {
                instructions: Some(Instructions {
                    text: "global instructions survive parent eviction".to_string(),
                    source: None,
                }),
                warnings: Vec::new(),
            }),
            thread_instructions_provider: Some(Arc::new(TestThreadInstructionsProvider {
                text: "thread instructions survive parent eviction".into(),
                shared: false,
            })),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start root thread");
    let root_thread = root.thread;
    let control = root_thread
        .session
        .services
        .local_agent_runtime
        .control(root_thread.session.session_id());
    let parent_thread = match route {
        V2ReloadRoute::Sender => std::sync::Arc::clone(&root_thread),
        V2ReloadRoute::NestedParent => {
            let parent = spawn_v2_reload_test_child(
                &control,
                harness.config.clone(),
                &root_thread,
                "parent",
                /*agent_role*/ None,
                /*fork_mode*/ None,
            )
            .await;
            harness
                .manager
                .get_thread(parent.thread_id)
                .await
                .expect("nested parent should exist")
        }
    };
    let parent_thread_id = parent_thread.session.thread_id;
    let inherited_instructions = parent_thread.session.inherited_instructions().await;
    assert!(inherited_instructions.user.is_some());
    assert!(inherited_instructions.thread.is_some());
    let (expected_usage_hint_binding, expected_usage_hint_text) = if uses_full_history_usage_hint {
        let parent_turn = parent_thread.session.new_default_turn().await;
        let expected_usage_hint = usage_hint_text_for_turn(&parent_turn)
            .expect("full-history parent usage hint should resolve")
            .expect("full-history parent should have a usage hint");
        let expected_usage_hint_text = expected_usage_hint.body().expect_text();
        let expected_usage_hint_binding = full_history_usage_hint_binding(&parent_turn)
            .expect("full-history parent usage hint binding should resolve");
        assert_eq!(
            expected_usage_hint_binding,
            AgentUsageHintBinding::Inherited {
                instructions: Some(AgentUsageHintInstructions {
                    text: expected_usage_hint_text.clone(),
                    marked: matches!(usage_hint_source, FullHistoryUsageHintSource::LocalMarked),
                }),
            },
            "parent full-history binding should freeze the effective usage-hint text and marker"
        );
        (expected_usage_hint_binding, Some(expected_usage_hint_text))
    } else {
        (AgentUsageHintBinding::Resolve, None)
    };
    let mut child_config = harness.config.clone();
    child_config.model = Some("gpt-5.6-luna".to_string());
    if uses_compacted_cold_identity {
        child_config.base_instructions = Some(COMPACTED_COLD_BASE_INSTRUCTIONS.to_string());
        child_config.base_instructions_provenance = Some(BaseInstructionsProvenance::Model {
            model: "gpt-5.6-luna".to_string(),
        });
        child_config.developer_instructions =
            Some(COMPACTED_COLD_DEVELOPER_INSTRUCTIONS.to_string());
    }
    child_config
        .features
        .disable(Feature::ShellTool)
        .expect("shell tool should be disabled for child reload fixture");
    if uses_full_history_usage_hint {
        child_config.multi_agent_v2.root_agent_usage_hint_text =
            Some("full-history child reload root guidance".to_string());
        child_config.multi_agent_v2.subagent_usage_hint_text =
            Some("full-history child reload subagent guidance".to_string());
    }
    let role_instructions = apply_role_to_config(&mut child_config, Some("worker"))
        .await
        .expect("worker role should apply to the child birth configuration");
    if uses_role_instruction_snapshot {
        // This residency fixture starts from born config; the native spawn request is tested separately.
        child_config.base_instructions = Some(
            role_instructions
                .expect("worker role should return its instructions")
                .to_string(),
        );
        child_config.base_instructions_provenance = Some(BaseInstructionsProvenance::Custom);
    }
    // The role file deliberately carries a different model so reload can prove it does not
    // consult mutable role state; the fixture's effective child model remains explicit.
    child_config.model = Some("gpt-5.6-luna".to_string());
    let child_fork_mode = uses_full_history_usage_hint.then_some(SpawnAgentForkMode::FullHistory);
    let spawned_agent = spawn_v2_reload_test_child(
        &control,
        child_config,
        &parent_thread,
        "worker",
        Some("worker"),
        child_fork_mode,
    )
    .await;
    let agent_path = spawned_agent
        .metadata
        .agent_path
        .clone()
        .expect("agent path");
    let child_thread = harness
        .manager
        .get_thread(spawned_agent.thread_id)
        .await
        .expect("child thread should exist");
    let initial_child_turn = child_thread.session.new_default_turn().await;
    assert_eq!(initial_child_turn.config.agent_role_daybreak, Some(false));
    if uses_role_instruction_snapshot {
        assert_eq!(
            child_thread.session.get_base_instructions().await,
            BaseInstructions {
                text: RELOAD_ROLE_INSTRUCTIONS.to_string(),
                provenance: Some(BaseInstructionsProvenance::Custom),
            }
        );
        assert_eq!(
            initial_child_turn
                .config
                .multi_agent_v2
                .subagent_instructions
                .as_deref(),
            Some(RELOAD_GLOBAL_INSTRUCTIONS)
        );
    }
    assert_eq!(
        initial_child_turn.config.agent_usage_hint_binding,
        expected_usage_hint_binding
    );
    let expected_identity = child_thread.session.agent_identity_snapshot().await;
    let expected_model_context_window =
        (!captures_explicitly_absent_numeric_birth_fields).then_some(196_000);
    let expected_model_auto_compact_token_limit =
        (!captures_explicitly_absent_numeric_birth_fields).then_some(160_000);
    let expected_model_auto_compact_token_limit_scope =
        if !captures_explicitly_absent_numeric_birth_fields {
            codex_protocol::config_types::AutoCompactTokenLimitScope::BodyAfterPrefix
        } else {
            Default::default()
        };
    assert!(!initial_child_turn.config.features.enabled(Feature::Apps));
    assert!(!initial_child_turn.config.features.enabled(Feature::Plugins));
    assert!(!initial_child_turn.config.include_skill_instructions);
    assert_eq!(
        initial_child_turn.config.model_context_window,
        expected_model_context_window
    );
    assert_eq!(
        initial_child_turn.config.model_auto_compact_token_limit,
        expected_model_auto_compact_token_limit
    );
    assert_eq!(
        initial_child_turn
            .config
            .model_auto_compact_token_limit_scope,
        expected_model_auto_compact_token_limit_scope
    );
    child_thread
        .inject_response_items(vec![assistant_message(
            "child persisted",
            Some(MessagePhase::FinalAnswer),
        )])
        .await
        .expect("child rollout should persist with v2 metadata");
    if matches!(
        expectation,
        V2ReloadExpectation::BoundedModelContext | V2ReloadExpectation::CompactedColdIdentity
    ) {
        let bounded_turn_context = child_thread.session.new_default_turn().await;
        let bounded_turn_id = bounded_turn_context.sub_id.clone();
        let replacement_history = if uses_compacted_cold_identity {
            child_thread
                .session
                .clone_history()
                .await
                .annotated_items()
                .to_vec()
        } else {
            Vec::new()
        };
        let _ = child_thread
            .session
            .persist_rollout_items(&[
                RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
                    turn_attribution: None,
                    turn_id: bounded_turn_id.clone(),
                    root_turn_id: None,
                    trace_id: None,
                    started_at: None,
                    model_context_window: Some(128_000),
                    collaboration_mode_kind: ModeKind::Default,
                })),
                RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
                    content_token_count: None,
                    thread_id: spawned_agent.thread_id,
                    turn_id: bounded_turn_id,
                    item: TurnItem::UserMessage(UserMessageItem {
                        id: "bounded-context-user".to_string(),
                        client_id: None,
                        content: Vec::new(),
                    }),
                    started_at_ms: Some(0),
                    completed_at_ms: 1,
                })),
                RolloutItem::TurnContext(bounded_turn_context.to_turn_context_item()),
                RolloutItem::Compacted(Box::new(CompactedItem {
                    message: "bounded child context".to_string(),
                    replacement_history: Some(replacement_history),
                    guardian_history: None,
                    retained_context: None,
                    mcp_resource_origins: None,
                    window_number: Some(1),
                    first_window_id: None,
                    previous_window_id: None,
                    window_id: None,
                    post_compact_recovery: None,
                    compaction_response_id: None,
                    latest_token_usage_record: None,
                    resume_metadata: None,
                })),
            ])
            .await;
    }
    child_thread
        .shutdown_and_wait()
        .await
        .expect("child thread should shut down");
    let stored_child = child_thread
        .read_thread(
            /*include_archived*/ true, /*include_history*/ false,
        )
        .await
        .expect("child metadata should be readable");
    if matches!(
        expectation,
        V2ReloadExpectation::MissingSettingsSnapshot
            | V2ReloadExpectation::MissingShellState
            | V2ReloadExpectation::MissingBirthIdentityField(_)
            | V2ReloadExpectation::MissingUsageHintBinding
            | V2ReloadExpectation::OversizedUsageHintBinding
            | V2ReloadExpectation::ResumedRootFullHistoryUsageHint
            | V2ReloadExpectation::CompressedAncestor
            | V2ReloadExpectation::CompactedColdIdentity
    ) {
        assert!(matches!(route, V2ReloadRoute::Sender));
        let child_rollout_path = stored_child
            .rollout_path
            .clone()
            .expect("persisted child rollout path");
        root_thread.ensure_rollout_materialized().await;
        root_thread
            .flush_rollout()
            .await
            .expect("root rollout should flush");
        let mut root_rollout_path = root_thread
            .read_thread(
                /*include_archived*/ true, /*include_history*/ false,
            )
            .await
            .expect("root metadata should be readable")
            .rollout_path
            .expect("persisted root rollout path");
        let report = harness
            .manager
            .shutdown_all_threads_bounded(Duration::from_secs(5))
            .await;
        assert_eq!(report.submit_failed, Vec::<ThreadId>::new());
        assert_eq!(report.timed_out, Vec::<ThreadId>::new());

        match expectation {
            V2ReloadExpectation::MissingSettingsSnapshot => {
                let original_lines =
                    std::fs::read_to_string(&child_rollout_path).expect("read child rollout");
                let original_line_count = original_lines.lines().count();
                let retained_lines = original_lines
                    .lines()
                    .filter(|raw_line| {
                        let value =
                            serde_json::from_str(raw_line).expect("parse child rollout line");
                        !matches!(
                            codex_rollout::decode_rollout_line(value)
                                .expect("decode child rollout line")
                                .item,
                            RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(_))
                        )
                    })
                    .collect::<Vec<_>>();
                let removed_snapshots = original_line_count - retained_lines.len();
                std::fs::write(
                    &child_rollout_path,
                    format!("{}\n", retained_lines.join("\n")),
                )
                .expect("remove child settings snapshots");
                assert!(
                    removed_snapshots > 0,
                    "child rollout should contain a persisted settings snapshot"
                );
            }
            V2ReloadExpectation::MissingShellState => {
                let original_lines =
                    std::fs::read_to_string(&child_rollout_path).expect("read child rollout");
                let mut removed_shell_states = 0;
                let updated_lines = original_lines
                    .lines()
                    .map(|raw_line| {
                        let mut value: serde_json::Value =
                            serde_json::from_str(raw_line).expect("parse child rollout line");
                        if value
                            .pointer("/payload/type")
                            .and_then(serde_json::Value::as_str)
                            == Some("thread_settings_applied")
                        {
                            let thread_settings = value
                                .pointer_mut("/payload/thread_settings")
                                .and_then(serde_json::Value::as_object_mut)
                                .expect("thread settings payload");
                            removed_shell_states +=
                                usize::from(thread_settings.remove("shell_tool_enabled").is_some());
                        }
                        serde_json::to_string(&value).expect("serialize child rollout line")
                    })
                    .collect::<Vec<_>>();
                std::fs::write(
                    &child_rollout_path,
                    format!("{}\n", updated_lines.join("\n")),
                )
                .expect("remove persisted shell-tool state");
                assert!(
                    removed_shell_states > 0,
                    "child rollout should contain a persisted shell-tool state"
                );
            }
            V2ReloadExpectation::MissingBirthIdentityField(field) => {
                let original_lines =
                    std::fs::read_to_string(&child_rollout_path).expect("read child rollout");
                let mut removed_fields = 0;
                let updated_lines = original_lines
                    .lines()
                    .map(|raw_line| {
                        let mut value: serde_json::Value =
                            serde_json::from_str(raw_line).expect("parse child rollout line");
                        if value
                            .pointer("/payload/type")
                            .and_then(serde_json::Value::as_str)
                            == Some("thread_settings_applied")
                        {
                            let thread_settings = value
                                .pointer_mut("/payload/thread_settings")
                                .and_then(serde_json::Value::as_object_mut)
                                .expect("thread settings payload");
                            removed_fields += usize::from(thread_settings.remove(field).is_some());
                        }
                        serde_json::to_string(&value).expect("serialize child rollout line")
                    })
                    .collect::<Vec<_>>();
                std::fs::write(
                    &child_rollout_path,
                    format!("{}\n", updated_lines.join("\n")),
                )
                .expect("remove persisted birth identity field");
                assert!(
                    removed_fields > 0,
                    "child rollout should contain persisted {field}"
                );
            }
            V2ReloadExpectation::MissingUsageHintBinding => {
                let original_lines =
                    std::fs::read_to_string(&child_rollout_path).expect("read child rollout");
                let mut removed_bindings = 0;
                let updated_lines = original_lines
                    .lines()
                    .map(|raw_line| {
                        let value =
                            serde_json::from_str(raw_line).expect("parse child rollout line");
                        let mut line = codex_rollout::decode_rollout_line(value)
                            .expect("decode child rollout line");
                        if let RolloutItem::SessionMeta(session_meta) = &mut line.item
                            && session_meta.meta.id == spawned_agent.thread_id
                        {
                            removed_bindings += usize::from(
                                session_meta.meta.agent_usage_hint_binding.take().is_some(),
                            );
                        }
                        serde_json::to_string(&line).expect("serialize child rollout line")
                    })
                    .collect::<Vec<_>>();
                std::fs::write(
                    &child_rollout_path,
                    format!("{}\n", updated_lines.join("\n")),
                )
                .expect("remove child usage-hint binding");
                assert_eq!(
                    removed_bindings, 1,
                    "child rollout should contain exactly one canonical usage-hint binding"
                );
            }
            V2ReloadExpectation::OversizedUsageHintBinding => {
                let original_lines =
                    std::fs::read_to_string(&child_rollout_path).expect("read child rollout");
                let mut replaced_bindings = 0;
                let updated_lines = original_lines
                    .lines()
                    .map(|raw_line| {
                        let value =
                            serde_json::from_str(raw_line).expect("parse child rollout line");
                        let mut line = codex_rollout::decode_rollout_line(value)
                            .expect("decode child rollout line");
                        if let RolloutItem::SessionMeta(session_meta) = &mut line.item
                            && session_meta.meta.id == spawned_agent.thread_id
                        {
                            let Some(AgentUsageHintBinding::Inherited {
                                instructions: Some(instructions),
                            }) = &mut session_meta.meta.agent_usage_hint_binding
                            else {
                                panic!(
                                    "child rollout should contain an inherited usage-hint binding"
                                );
                            };
                            instructions.text = format!("{}x", "é".repeat(20_000));
                            replaced_bindings += 1;
                        }
                        serde_json::to_string(&line).expect("serialize child rollout line")
                    })
                    .collect::<Vec<_>>();
                std::fs::write(
                    &child_rollout_path,
                    format!("{}\n", updated_lines.join("\n")),
                )
                .expect("replace child usage-hint binding");
                assert_eq!(
                    replaced_bindings, 1,
                    "child rollout should contain exactly one canonical usage-hint binding"
                );
            }
            V2ReloadExpectation::ResumedRootFullHistoryUsageHint
            | V2ReloadExpectation::CompactedColdIdentity => {}
            V2ReloadExpectation::CompressedAncestor => {
                let root_contents =
                    std::fs::read_to_string(&root_rollout_path).expect("read root rollout");
                let root_last_ordinal = root_contents
                    .lines()
                    .map(|raw_line| {
                        let value =
                            serde_json::from_str(raw_line).expect("parse root rollout line");
                        codex_rollout::decode_rollout_line(value)
                            .expect("decode root rollout line")
                            .ordinal
                            .expect("paginated root ordinal")
                    })
                    .next_back()
                    .expect("root rollout record");
                let history_base = HistoryPosition {
                    thread_id: root_thread.session.thread_id,
                    end_ordinal_exclusive: root_last_ordinal
                        .checked_add(1)
                        .expect("root history ordinal"),
                    end_byte_offset: u64::try_from(root_contents.len())
                        .expect("root rollout length"),
                };
                let child_contents =
                    std::fs::read_to_string(&child_rollout_path).expect("read child rollout");
                let updated_lines = child_contents
                    .lines()
                    .enumerate()
                    .map(|(index, raw_line)| {
                        let value =
                            serde_json::from_str(raw_line).expect("parse child rollout line");
                        let mut line = codex_rollout::decode_rollout_line(value)
                            .expect("decode child rollout line");
                        line.ordinal = Some(
                            history_base
                                .end_ordinal_exclusive
                                .checked_add(u64::try_from(index).expect("child rollout index"))
                                .expect("child rollout ordinal"),
                        );
                        if let RolloutItem::SessionMeta(session_meta) = &mut line.item {
                            session_meta.meta.history_base = Some(history_base);
                        }
                        serde_json::to_string(&line).expect("serialize child rollout line")
                    })
                    .collect::<Vec<_>>();
                std::fs::write(
                    &child_rollout_path,
                    format!("{}\n", updated_lines.join("\n")),
                )
                .expect("write referenced child rollout");

                let root_contents =
                    std::fs::read(&root_rollout_path).expect("read root rollout bytes");
                let compressed_contents =
                    zstd::stream::encode_all(root_contents.as_slice(), /*level*/ 3)
                        .expect("compress root rollout");
                let compressed_root_path = root_rollout_path.with_extension("jsonl.zst");
                std::fs::write(&compressed_root_path, compressed_contents)
                    .expect("write compressed root rollout");
                std::fs::remove_file(&root_rollout_path).expect("remove plain root rollout");
                root_rollout_path = compressed_root_path;
            }
            V2ReloadExpectation::FullIdentity
            | V2ReloadExpectation::FullHistoryUsageHint
            | V2ReloadExpectation::ExplicitlyAbsentNumericBirthFields
            | V2ReloadExpectation::BoundedModelContext => {
                unreachable!("fresh-manager branch only handles persisted rollout fixtures")
            }
        }

        let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("dummy"));
        let resumed_manager = ThreadManager::with_models_provider_home_and_state_for_tests(
            CodexAuth::from_api_key("dummy"),
            harness.config.model_provider.clone(),
            harness.config.codex_home.to_path_buf(),
            std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
            harness.state_db.clone(),
        );
        let root_history = codex_rollout::RolloutRecorder::get_rollout_history(&root_rollout_path)
            .await
            .expect("load root rollout history");
        let resume_result = resumed_manager
            .resume_thread_with_history(
                harness.config.clone(),
                root_history,
                auth_manager,
                /*parent_trace*/ None,
                client_mcp_extensions,
            )
            .await;
        match expectation {
            V2ReloadExpectation::MissingSettingsSnapshot => {
                let error = match resume_result {
                    Ok(_) => panic!("root resume must reject a child without persisted settings"),
                    Err(error) => error,
                };
                assert_eq!(
                    error.to_string(),
                    format!(
                        "agent {} is missing a persisted thread settings snapshot required to restore its identity snapshot",
                        spawned_agent.thread_id
                    )
                );
            }
            V2ReloadExpectation::MissingShellState => {
                let error = match resume_result {
                    Ok(_) => {
                        panic!("root resume must reject a child without persisted shell state")
                    }
                    Err(error) => error,
                };
                assert_eq!(
                    error.to_string(),
                    format!(
                        "agent {} is missing a persisted shell_tool_enabled value required to restore its identity snapshot",
                        spawned_agent.thread_id
                    )
                );
            }
            V2ReloadExpectation::MissingBirthIdentityField(field) => {
                let error = match resume_result {
                    Ok(_) => panic!("root resume must reject a child without persisted {field}"),
                    Err(error) => error,
                };
                assert_eq!(
                    error.to_string(),
                    format!(
                        "agent {} is missing persisted {field} required to restore its identity snapshot",
                        spawned_agent.thread_id
                    )
                );
            }
            V2ReloadExpectation::MissingUsageHintBinding => {
                let error = match resume_result {
                    Ok(_) => {
                        panic!("root resume must reject a child without a canonical usage hint")
                    }
                    Err(error) => error,
                };
                assert_eq!(
                    error.to_string(),
                    format!(
                        "agent {} is missing a canonical agent_usage_hint_binding required to restore its identity snapshot",
                        spawned_agent.thread_id
                    )
                );
            }
            V2ReloadExpectation::OversizedUsageHintBinding => {
                let error = match resume_result {
                    Ok(_) => {
                        panic!("root resume must reject an oversized canonical usage hint")
                    }
                    Err(error) => error,
                };
                assert!(
                    error
                        .to_string()
                        .contains("persisted agent_usage_hint_binding")
                );
                assert!(error.to_string().contains("10000-token limit"));
                assert!(error.to_string().contains("10001 estimated tokens"));
            }
            V2ReloadExpectation::ResumedRootFullHistoryUsageHint => {
                let expected_usage_hint_text = expected_usage_hint_text
                    .as_deref()
                    .expect("full-history resumed-root test should capture a parent usage hint");
                let resumed_root = resume_result
                    .expect("root resume should restore the full-history child metadata");
                let resumed_control = resumed_root
                    .thread
                    .session
                    .services
                    .local_agent_runtime
                    .control(resumed_root.thread.session.session_id());
                resumed_control
                    .ensure_v2_agent_loaded(
                        harness.config.clone(),
                        spawned_agent.thread_id,
                        /*parent*/ None,
                    )
                    .await
                    .expect("restored full-history child should load");
                let restored_child = resumed_manager
                    .get_thread(spawned_agent.thread_id)
                    .await
                    .expect("restored child should be loaded");
                assert_eq!(
                    restored_child.session.agent_identity_snapshot().await,
                    expected_identity
                );
                let restored_turn = restored_child.session.new_default_turn().await;
                assert_eq!(
                    restored_turn.config.agent_usage_hint_binding,
                    expected_usage_hint_binding
                );
                assert_reloaded_usage_hint(
                    &restored_child,
                    &StepContext::for_test(restored_turn),
                    expected_usage_hint_text,
                )
                .await;
            }
            V2ReloadExpectation::CompactedColdIdentity => {
                let resumed_root =
                    resume_result.expect("root resume should restore compacted child metadata");
                let resumed_control = resumed_root
                    .thread
                    .session
                    .services
                    .local_agent_runtime
                    .control(resumed_root.thread.session.session_id());
                resumed_control
                    .ensure_v2_agent_loaded(
                        harness.config.clone(),
                        spawned_agent.thread_id,
                        /*parent*/ None,
                    )
                    .await
                    .expect("restored compacted child should load");
                let restored_child = resumed_manager
                    .get_thread(spawned_agent.thread_id)
                    .await
                    .expect("restored compacted child should be loaded");
                assert_eq!(
                    restored_child.session.agent_identity_snapshot().await,
                    expected_identity
                );
                let restored_turn = restored_child.session.new_default_turn().await;
                assert_eq!(
                    restored_turn.developer_instructions.as_deref(),
                    Some(COMPACTED_COLD_DEVELOPER_INSTRUCTIONS),
                    "cold identity restore must retain developer instructions from its persisted snapshot"
                );
                let restored_history = restored_child.session.clone_history().await;
                assert!(
                    history_contains_text(
                        restored_history.raw_items(),
                        COMPACTED_COLD_DEVELOPER_INSTRUCTIONS,
                    ),
                    "the rebuilt cold context must retain developer instructions from its persisted snapshot"
                );
                assert_eq!(
                    restored_child.session.get_base_instructions().await,
                    BaseInstructions {
                        text: COMPACTED_COLD_BASE_INSTRUCTIONS.to_string(),
                        provenance: Some(BaseInstructionsProvenance::Model {
                            model: "gpt-5.6-luna".to_string(),
                        }),
                    }
                );
                assert_eq!(
                    restored_child.session.get_prompt_base_instructions().await,
                    BaseInstructions {
                        text: codex_prompts::without_update_plan_instructions(
                            COMPACTED_COLD_BASE_INSTRUCTIONS,
                        ),
                        provenance: Some(BaseInstructionsProvenance::Model {
                            model: "gpt-5.6-luna".to_string(),
                        }),
                    },
                    "model provenance must preserve update-plan stripping after cold reload"
                );
            }
            V2ReloadExpectation::CompressedAncestor => {
                let resumed_root =
                    resume_result.expect("root resume should restore child metadata");
                let resumed_control = resumed_root
                    .thread
                    .session
                    .services
                    .local_agent_runtime
                    .control(resumed_root.thread.session.session_id());
                assert!(
                    resumed_control
                        .runtime
                        .ensure_agent_known(spawned_agent.thread_id)
                        .is_ok(),
                    "restored child should remain registered"
                );
                assert_thread_not_loaded(&resumed_manager, spawned_agent.thread_id).await;
                for access in 1..=2 {
                    resumed_control
                        .ensure_v2_agent_loaded(
                            harness.config.clone(),
                            spawned_agent.thread_id,
                            /*parent*/ None,
                        )
                        .await
                        .unwrap_or_else(|error| {
                            panic!("restored child access {access} should succeed: {error}")
                        });
                }
                let restored_child = resumed_manager
                    .get_thread(spawned_agent.thread_id)
                    .await
                    .expect("restored child should be loaded");
                assert!(
                    !restored_child
                        .session
                        .new_default_turn()
                        .await
                        .config
                        .features
                        .enabled(Feature::ShellTool)
                );
            }
            V2ReloadExpectation::FullIdentity
            | V2ReloadExpectation::FullHistoryUsageHint
            | V2ReloadExpectation::ExplicitlyAbsentNumericBirthFields
            | V2ReloadExpectation::BoundedModelContext => {
                unreachable!("fresh-manager branch only handles persisted rollout fixtures")
            }
        }
        return;
    }

    assert!(
        harness
            .manager
            .remove_thread(&spawned_agent.thread_id)
            .await
            .is_some()
    );
    assert_matches!(
        control
            .inspect_agent(spawned_agent.thread_id)
            .await
            .expect("inspect registered unloaded agent"),
        AgentInfo::Unloaded(_)
    );
    // Inspection must not restore the evicted runtime.
    match harness.manager.get_thread(spawned_agent.thread_id).await {
        Err(err) => match err.details() {
            CodexErrorDetails::ThreadNotFound(id) => assert_eq!(*id, spawned_agent.thread_id),
            _ => panic!("expected ThreadNotFound, got {err:?}"),
        },
        Ok(_) => panic!("expected thread to be removed"),
    }
    std::fs::remove_file(&role_path).expect("remove worker role before residency reload");
    if uses_role_instruction_snapshot {
        std::fs::remove_file(&role_instructions_path)
            .expect("remove worker instructions before residency reload");
    }

    let mut reload_config = harness.config.clone();
    reload_config.model = Some("identity-drift-model".to_string());
    reload_config.model_provider_id = "identity-drift-provider".to_string();
    reload_config.model_provider.name = "Identity drift provider".to_string();
    reload_config.model_reasoning_effort = Some(ReasoningEffort::Low);
    reload_config.model_reasoning_summary = Some(ReasoningSummary::Concise);
    reload_config.base_instructions = Some("Identity drift base instructions.".to_string());
    reload_config.developer_instructions =
        Some("Identity drift developer instructions.".to_string());
    reload_config.service_tier = Some("identity-drift-tier".to_string());
    reload_config.agent_role_daybreak = Some(true);
    reload_config.model_context_window = Some(128_000);
    reload_config.model_auto_compact_token_limit = Some(96_000);
    reload_config
        .features
        .enable(Feature::ShellTool)
        .expect("shell tool should be enabled for reload configuration");
    reload_config
        .permissions
        .approval_policy
        .set(AskForApproval::Never)
        .expect("reload approval policy should be accepted");
    reload_config.approvals_reviewer = ApprovalsReviewer::AutoReview;
    reload_config
        .permissions
        .set_permission_profile(PermissionProfile::Disabled)
        .expect("reload permission profile should be accepted");
    reload_config.cwd = reload_config.codex_home.clone();

    let mut parent_turn = parent_thread.session.new_default_turn().await;
    let residency_pin = match route {
        V2ReloadRoute::Sender => control
            .ensure_v2_agent_loaded(
                reload_config.clone(),
                spawned_agent.thread_id,
                /*parent*/ None,
            )
            .await
            .expect("known v2 agent should reload"),
        V2ReloadRoute::NestedParent => {
            let environment = parent_turn
                .initial_environments
                .primary()
                .expect("parent environment");
            let mut owner_config = environment.config().clone();
            owner_config.allow_login_shell = false;
            let mut selection = environment.selection();
            selection.config = EnvironmentConfigState::Ready(owner_config);
            parent_thread
                .session
                .update_settings(SessionSettingsUpdate {
                    environments: Some(TurnEnvironmentSelections::new(
                        parent_turn.config.cwd.clone(),
                        vec![selection],
                    )),
                    ..Default::default()
                })
                .await
                .expect("save parent environments");
            parent_thread.session.mark_interrupted();
            // The fixture has no task runner to finish the turn or consume child results.
            *parent_thread.session.active_turn.lock().await = None;
            let _ = parent_thread
                .session
                .input_queue
                .drain_mailbox_input_items()
                .await;
            // Removal freed the child's slot; fill it so reload must evict the parent.
            let state = control.runtime.upgrade().unwrap();
            let membership = control.runtime.admit_start().unwrap();
            let _pending = control
                .reserve_v2_residency_slot(&state, &harness.config, &membership, None)
                .await
                .expect("occupy the freed child slot");
            harness
                .manager
                .ensure_multi_agent_v2_child_loaded(spawned_agent.thread_id)
                .await
                .expect("known child should reload through its parent");
            parent_turn = parent_thread.session.new_default_turn().await;
            assert!(harness.manager.get_thread(parent_thread_id).await.is_err());
            None
        }
    };
    let reloaded_child = harness
        .manager
        .get_thread(spawned_agent.thread_id)
        .await
        .expect("reloaded child thread should exist");
    if matches!(route, V2ReloadRoute::Sender) {
        assert_eq!(
            harness
                .manager
                .try_evict_v2_thread(Arc::clone(&reloaded_child))
                .await
                .expect("attempt eviction before input submission"),
            crate::ThreadEvictionOutcome::Busy,
        );
    }
    let reloaded_instructions = reloaded_child.session.inherited_instructions().await;
    assert_eq!(
        (reloaded_instructions.user, reloaded_instructions.thread),
        (inherited_instructions.user, inherited_instructions.thread),
        "reloading a child must retain both parent snapshots, even if residency evicts the parent",
    );
    if matches!(route, V2ReloadRoute::NestedParent) {
        let reloaded_turn = reloaded_child.session.new_default_turn().await;
        assert_eq!(
            (
                reloaded_turn.initial_environments.to_selections(),
                reloaded_turn.permission_profile(),
                reloaded_child.client_mcp_extensions(),
            ),
            (
                parent_turn.initial_environments.to_selections(),
                parent_turn.permission_profile(),
                client_mcp_extensions,
            ),
        );
        assert!(Arc::ptr_eq(
            &reloaded_child.session.services.exec_policy,
            &parent_thread.session.services.exec_policy,
        ));
    }
    if matches!(
        expectation,
        V2ReloadExpectation::FullIdentity
            | V2ReloadExpectation::FullHistoryUsageHint
            | V2ReloadExpectation::ExplicitlyAbsentNumericBirthFields
    ) {
        assert_eq!(
            reloaded_child.session.agent_identity_snapshot().await,
            expected_identity
        );
    }
    let reloaded_turn = reloaded_child.session.new_default_turn().await;
    if uses_role_instruction_snapshot {
        assert_eq!(
            reloaded_child.session.get_base_instructions().await,
            BaseInstructions {
                text: RELOAD_ROLE_INSTRUCTIONS.to_string(),
                provenance: Some(BaseInstructionsProvenance::Custom),
            }
        );
        assert_eq!(
            reloaded_turn
                .config
                .multi_agent_v2
                .subagent_instructions
                .as_deref(),
            Some(RELOAD_GLOBAL_INSTRUCTIONS)
        );
    }
    assert_eq!(
        reloaded_turn.config.agent_usage_hint_binding,
        expected_usage_hint_binding
    );
    if matches!(expectation, V2ReloadExpectation::FullHistoryUsageHint) {
        let expected_usage_hint_text = expected_usage_hint_text
            .as_deref()
            .expect("full-history reload test should capture a parent usage hint");
        assert_reloaded_usage_hint(
            &reloaded_child,
            &StepContext::for_test(Arc::clone(&reloaded_turn)),
            expected_usage_hint_text,
        )
        .await;
    }
    let reloaded_snapshot = reloaded_child.config_snapshot().await;
    if matches!(route, V2ReloadRoute::Sender) {
        assert_eq!(reloaded_snapshot.approval_policy, AskForApproval::Never);
        assert_eq!(
            reloaded_snapshot.approvals_reviewer,
            ApprovalsReviewer::AutoReview
        );
        assert_eq!(
            reloaded_snapshot.permission_profile,
            PermissionProfile::Disabled
        );
        assert_eq!(reloaded_snapshot.cwd(), &reload_config.cwd);
    }
    assert_eq!(
        reloaded_snapshot.model, "gpt-5.6-luna",
        "residency reload must preserve the worker model instead of inheriting its parent model",
    );
    assert!(!reloaded_turn.config.features.enabled(Feature::Apps));
    assert!(!reloaded_turn.config.features.enabled(Feature::Plugins));
    assert!(!reloaded_turn.config.include_skill_instructions);
    assert_eq!(
        reloaded_turn.config.model_context_window,
        expected_model_context_window
    );
    assert_eq!(
        reloaded_turn.config.model_auto_compact_token_limit,
        expected_model_auto_compact_token_limit
    );
    assert_eq!(
        reloaded_turn.config.model_auto_compact_token_limit_scope,
        expected_model_auto_compact_token_limit_scope
    );
    assert_eq!(
        (
            reloaded_snapshot.model_provider_id,
            reloaded_child
                .session
                .new_default_turn()
                .await
                .provider
                .info()
                .clone(),
        ),
        (
            stored_child.model_provider,
            harness.config.model_provider.clone()
        ),
        "residency reload must preserve the worker provider instead of inheriting its sender's provider",
    );
    if matches!(expectation, V2ReloadExpectation::BoundedModelContext) {
        assert!(
            !reloaded_child
                .session
                .new_default_turn()
                .await
                .config
                .features
                .enabled(Feature::ShellTool),
            "identity reload must recover the disabled shell tool from settings outside bounded model context"
        );
    }

    let communication = InterAgentCommunication::new(
        AgentPath::root(),
        agent_path,
        Vec::new(),
        "hello after reload".to_string(),
        /*trigger_turn*/ false,
    );
    control
        .send_inter_agent_communication(
            spawned_agent.thread_id,
            communication.clone(),
            AgentCommunicationContext::new(AgentCommunicationKind::Message, ThreadId::new()),
            Default::default(),
        )
        .await
        .expect("send_inter_agent_communication should succeed after reload");
    drop(residency_pin);
    let expected = (
        spawned_agent.thread_id,
        Op::InterAgentCommunication {
            communication,
            start_options: Default::default(),
        },
    );
    let captured = harness
        .manager
        .captured_ops()
        .into_iter()
        .find(|entry| captured_op_matches(entry, &expected));
    assert!(captured.is_some());
}

#[tokio::test]
async fn resume_agent_from_rollout_does_not_reopen_v2_descendants() {
    let (home, mut config) = test_config().await;
    let _ = config.features.enable(Feature::MultiAgentV2);
    let _ = config.features.enable(Feature::Sqlite);
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;
    let worker_path = AgentPath::root().join("worker").expect("worker path");
    let worker_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello worker"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: Some(worker_path.clone()),
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("worker spawn should succeed");
    let reviewer_path = worker_path.join("reviewer").expect("reviewer path");
    let reviewer_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello reviewer"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: worker_thread_id,
                depth: 2,
                agent_path: Some(reviewer_path.clone()),
                agent_nickname: None,
                agent_role: Some("reviewer".to_string()),
            })),
        )
        .await
        .expect("reviewer spawn should succeed");
    let sibling_thread_id = harness
        .spawn_anonymous_child(parent_thread_id, SpawnAgentOptions::default())
        .await;

    let worker_thread = harness
        .manager
        .get_thread(worker_thread_id)
        .await
        .expect("worker thread should exist");
    let reviewer_thread = harness
        .manager
        .get_thread(reviewer_thread_id)
        .await
        .expect("reviewer thread should exist");
    let sibling_thread = harness
        .manager
        .get_thread(sibling_thread_id)
        .await
        .expect("sibling thread should exist");
    persist_thread_for_tree_resume(&parent_thread, "parent persisted").await;
    persist_thread_for_tree_resume(&worker_thread, "worker persisted").await;
    persist_thread_for_tree_resume(&reviewer_thread, "reviewer persisted").await;
    persist_thread_for_tree_resume(&sibling_thread, "sibling persisted").await;
    wait_for_live_thread_spawn_children(
        &harness.control,
        parent_thread_id,
        &[worker_thread_id, sibling_thread_id],
    )
    .await;
    wait_for_live_thread_spawn_children(&harness.control, worker_thread_id, &[reviewer_thread_id])
        .await;

    let report = harness
        .manager
        .shutdown_all_threads_bounded(Duration::from_secs(5))
        .await;
    assert_eq!(report.submit_failed, Vec::<ThreadId>::new());
    assert_eq!(report.timed_out, Vec::<ThreadId>::new());

    let resumed_manager = ThreadManager::with_models_provider_home_and_state_for_tests(
        CodexAuth::from_api_key("dummy"),
        harness.config.model_provider.clone(),
        harness.config.codex_home.to_path_buf(),
        std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        harness.state_db.clone(),
    );
    let resumed_control = resumed_manager.agent_control();
    let resumed_parent_thread_id = resumed_control
        .resume_agent_from_rollout(
            harness.config.clone(),
            parent_thread_id,
            SessionSource::Exec,
        )
        .await
        .expect("v2 root resume should succeed");
    assert_eq!(resumed_parent_thread_id, parent_thread_id);
    assert_ne!(
        resumed_control.get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );
    for thread_id in [worker_thread_id, reviewer_thread_id, sibling_thread_id] {
        assert_thread_not_loaded(&resumed_manager, thread_id).await;
        assert!(
            resumed_control
                .runtime
                .ensure_agent_known(thread_id)
                .is_ok(),
            "root resume should restore descendant metadata without reopening its runtime"
        );
    }

    resumed_control
        .close_agent(worker_thread_id)
        .await
        .expect("closing a restored sibling should succeed");

    let closed_worker = resumed_control.runtime.ensure_agent_known(worker_thread_id);
    let surviving_sibling = resumed_control
        .runtime
        .ensure_agent_known(sibling_thread_id);
    assert!(closed_worker.is_err());
    assert!(surviving_sibling.is_ok());
    assert_thread_not_loaded(&resumed_manager, sibling_thread_id).await;
}

struct TestThreadInstructionsProvider {
    text: RwLock<&'static str>,
    shared: bool,
}

impl ThreadInstructionsProvider for TestThreadInstructionsProvider {
    fn share_with_subagents(&self) -> bool {
        self.shared
    }

    fn load_thread_instructions(&self) -> LoadInstructionsFuture<'_> {
        let instructions = Instructions {
            text: self
                .text
                .read()
                .expect("read thread instructions")
                .to_string(),
            source: None,
        };
        Box::pin(async move {
            LoadedUserInstructions {
                instructions: Some(instructions),
                warnings: Vec::new(),
            }
        })
    }
}

#[test_case::test_case(false, false; "snapshot")]
#[test_case::test_case(true, false; "shared")]
#[test_case::test_case(false, true; "unshared_grandchild_without_loaded_parent")]
#[test_case::test_case(true, true; "shared_grandchild_without_loaded_parent")]
#[tokio::test]
async fn cold_resume_with_thread_instructions_preserves_lazy_v2_child_inheritance(
    shared: bool,
    nested: bool,
) {
    let (home, mut config) = test_config().await;
    let _ = config.features.enable(Feature::MultiAgentV2);
    let _ = config.features.enable(Feature::Sqlite);
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let parent = harness
        .manager
        .start_thread(StartThreadOptions {
            thread_instructions_provider: Some(Arc::new(TestThreadInstructionsProvider {
                text: "initial thread instructions".into(),
                shared,
            })),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start parent with thread instructions");
    let parent_thread_id = parent.thread_id;
    let control = &parent
        .thread
        .session
        .services
        .local_agent_runtime
        .control(parent.thread.session.session_id());
    let worker_thread_id = spawn_v2_reload_test_child(
        control,
        harness.config.clone(),
        &parent.thread,
        "worker",
        /*agent_role*/ None,
        /*fork_mode*/ None,
    )
    .await
    .thread_id;
    let worker = harness
        .manager
        .get_thread(worker_thread_id)
        .await
        .expect("worker should be loaded");
    persist_thread_for_tree_resume(&parent.thread, "parent persisted").await;
    persist_thread_for_tree_resume(&worker, "worker persisted").await;
    wait_for_live_thread_spawn_children(control, parent_thread_id, &[worker_thread_id]).await;

    let target_thread_id = if nested {
        let grandchild_id = spawn_v2_reload_test_child(
            control,
            harness.config.clone(),
            &worker,
            "reviewer",
            /*agent_role*/ None,
            /*fork_mode*/ None,
        )
        .await
        .thread_id;
        let grandchild = harness
            .manager
            .get_thread(grandchild_id)
            .await
            .expect("grandchild is loaded");
        persist_thread_for_tree_resume(&grandchild, "grandchild persisted").await;
        wait_for_live_thread_spawn_children(control, worker_thread_id, &[grandchild_id]).await;
        grandchild_id
    } else {
        worker_thread_id
    };

    let parent_path = parent.thread.rollout_path().expect("parent rollout");
    let report = harness
        .manager
        .shutdown_all_threads_bounded(Duration::from_secs(5))
        .await;
    assert_eq!(report.submit_failed, Vec::<ThreadId>::new());
    assert_eq!(report.timed_out, Vec::<ThreadId>::new());

    // Merge-safety anchor: cold restoration reads the closed root rollout, not a history payload on a metadata query.
    let initial_history = codex_rollout::RolloutRecorder::get_rollout_history(&parent_path)
        .await
        .expect("read parent history");
    let resumed_manager = ThreadManager::with_models_provider_home_and_state_for_tests(
        CodexAuth::from_api_key("dummy"),
        harness.config.model_provider.clone(),
        harness.config.codex_home.to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        harness.state_db.clone(),
    );
    let provider: Arc<dyn ThreadInstructionsProvider> = Arc::new(TestThreadInstructionsProvider {
        text: "resumed thread instructions".into(),
        shared,
    });
    let resumed_parent = resumed_manager
        .start_thread(StartThreadOptions {
            initial_history,
            session_source: Some(SessionSource::Exec),
            thread_instructions_provider: Some(provider.clone()),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("cold resume parent with updated thread instructions");
    let thread_instructions = Instructions {
        text: "resumed thread instructions".to_string(),
        source: None,
    };
    assert_eq!(
        resumed_parent
            .thread
            .session
            .inherited_instructions()
            .await
            .thread,
        Some(thread_instructions.clone()),
    );
    assert_thread_not_loaded(&resumed_manager, worker_thread_id).await;

    if nested {
        let turn = resumed_parent.thread.session.new_default_turn().await;
        let resume_config =
            build_agent_resume_config(&turn).expect("build resume config for grandchild reload");
        resumed_parent
            .thread
            .session
            .services
            .agent_control
            .send(SendRequest {
                caller: parent_thread_id,
                target: AgentTarget::Id(target_thread_id),
                resume_config,
                input: AgentInput::Message {
                    message: AgentMessage::Plaintext("hello after resume".to_string()),
                    mode: MessageDeliveryMode::QueueOnly,
                },
                start_options: TurnStartOptions {
                    root_turn_id: turn.turn_metadata_state.root_turn_id(),
                    turn_trigger: turn.turn_metadata_state.current_turn_trigger(),
                    cyber_access_program: turn.cyber_access_program,
                    ..Default::default()
                },
            })
            .await
            .expect("message should reload the grandchild");
        assert_thread_not_loaded(&resumed_manager, worker_thread_id).await;
    } else {
        resumed_manager
            .ensure_multi_agent_v2_child_loaded(worker_thread_id)
            .await
            .expect("resume v2 worker on demand");
    }
    let resumed_target = resumed_manager
        .get_thread(target_thread_id)
        .await
        .expect("resumed target should be loaded");
    let inherited = resumed_target.session.inherited_instructions().await;
    let root_provider = resumed_parent
        .thread
        .session
        .inherited_instructions()
        .await
        .thread_provider;
    assert_eq!(
        inherited
            .thread_provider
            .as_ref()
            .map(|inherited| root_provider
                .as_ref()
                .is_some_and(|root| Arc::ptr_eq(inherited, root))),
        shared.then_some(true),
    );
    assert_eq!(
        inherited.thread,
        (!nested || shared).then_some(thread_instructions),
    );
}

enum InstructionsReloadTarget {
    Sibling,
    Root,
}

#[test_case::test_case(false, InstructionsReloadTarget::Sibling; "snapshot_is_not_shared")]
#[test_case::test_case(true, InstructionsReloadTarget::Sibling; "shared_provider_survives")]
#[test_case::test_case(true, InstructionsReloadTarget::Root; "root_reuses_surviving_shared_provider")]
#[tokio::test]
async fn v2_reload_preserves_shared_instructions_after_root_unloads(
    shared: bool,
    reload_target: InstructionsReloadTarget,
) {
    let (home, mut config) = test_config().await;
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("enable multi-agent v2");
    config
        .features
        .enable(Feature::Sqlite)
        .expect("enable SQLite");
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let provider = Arc::new(TestThreadInstructionsProvider {
        text: "initial thread instructions".into(),
        shared,
    });
    let root = harness
        .manager
        .start_thread(StartThreadOptions {
            thread_instructions_provider: Some(provider.clone()),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start root");
    let expected_provider = root
        .thread
        .session
        .inherited_instructions()
        .await
        .thread_provider;
    let control = &root
        .thread
        .session
        .services
        .local_agent_runtime
        .control(root.thread.session.session_id());
    let sender_id = spawn_v2_reload_test_child(
        control,
        harness.config.clone(),
        &root.thread,
        "sender",
        /*agent_role*/ None,
        /*fork_mode*/ None,
    )
    .await
    .thread_id;
    let target_id = match reload_target {
        InstructionsReloadTarget::Root => root.thread_id,
        InstructionsReloadTarget::Sibling => {
            spawn_v2_reload_test_child(
                control,
                harness.config.clone(),
                &root.thread,
                "target",
                /*agent_role*/ None,
                /*fork_mode*/ None,
            )
            .await
            .thread_id
        }
    };
    let sender = harness
        .manager
        .get_thread(sender_id)
        .await
        .expect("loaded sender");
    let target = harness
        .manager
        .get_thread(target_id)
        .await
        .expect("loaded target");
    persist_thread_for_tree_resume(&root.thread, "root persisted").await;
    persist_thread_for_tree_resume(&sender, "sender persisted").await;
    if matches!(reload_target, InstructionsReloadTarget::Sibling) {
        persist_thread_for_tree_resume(&target, "target persisted").await;
        target.shutdown_and_wait().await.expect("shut down target");
        assert!(harness.manager.remove_thread(&target_id).await.is_some());
    }
    root.thread
        .shutdown_and_wait()
        .await
        .expect("shut down root");
    assert!(
        harness
            .manager
            .remove_thread(&root.thread_id)
            .await
            .is_some()
    );
    assert_thread_not_loaded(&harness.manager, root.thread_id).await;
    drop(root);
    drop(target);

    *provider.text.write().expect("update thread instructions") =
        "updated while target was unloaded";
    let sender_turn = sender.session.new_default_turn().await;
    let resume_config =
        build_agent_resume_config(&sender_turn).expect("build resume config for target reload");
    sender
        .session
        .services
        .agent_control
        .send(SendRequest {
            caller: sender_id,
            target: AgentTarget::Id(target_id),
            resume_config,
            input: AgentInput::Message {
                message: AgentMessage::Plaintext("wake the unloaded target".to_string()),
                mode: MessageDeliveryMode::QueueOnly,
            },
            start_options: TurnStartOptions {
                root_turn_id: sender_turn.turn_metadata_state.root_turn_id(),
                turn_trigger: sender_turn.turn_metadata_state.current_turn_trigger(),
                cyber_access_program: sender_turn.cyber_access_program,
                ..Default::default()
            },
        })
        .await
        .expect("reload target from a surviving child");
    let resumed = harness
        .manager
        .get_thread(target_id)
        .await
        .expect("reloaded target");
    let inherited = resumed.session.inherited_instructions().await;
    assert_eq!(
        inherited
            .thread_provider
            .as_ref()
            .map(|provider| expected_provider
                .as_ref()
                .is_some_and(|root| Arc::ptr_eq(provider, root))),
        shared.then_some(true)
    );
    assert_eq!(
        inherited.thread.map(|instructions| instructions.text),
        shared.then(|| "updated while target was unloaded".to_string())
    );

    *provider.text.write().expect("update thread instructions") =
        "updated after target was reloaded";
    resumed
        .session
        .capture_step_context(
            resumed.session.new_default_turn().await,
            &CancellationToken::new(),
        )
        .await
        .expect("capture next request");
    assert_eq!(
        resumed
            .session
            .inherited_instructions()
            .await
            .thread
            .map(|instructions| instructions.text),
        shared.then(|| "updated after target was reloaded".to_string())
    );
}

#[tokio::test]
async fn resumed_root_reuses_or_freezes_surviving_shared_instructions() {
    let harness = AgentControlHarness::new().await;
    let id = ThreadId::new();
    let original = Arc::new(TestThreadInstructionsProvider {
        text: "shared snapshot".into(),
        shared: true,
    });
    let shared = harness
        .manager
        .agent_control()
        .runtime
        .root_thread_instructions_provider(id, Some(original.clone()))
        .expect("shared provider");
    let snapshot = shared.load_thread_instructions().await;
    let reused = harness
        .manager
        .agent_control()
        .runtime
        .root_thread_instructions_provider(id, /*provider*/ None)
        .expect("reuse the live tree's provider");
    assert!(Arc::ptr_eq(&shared, &reused));
    assert_eq!(reused.load_thread_instructions().await, snapshot);

    let reused = harness
        .manager
        .agent_control()
        .runtime
        .root_thread_instructions_provider(id, Some(reused))
        .expect("reuse the shared wrapper supplied during root reload");
    assert!(Arc::ptr_eq(&shared, &reused));
    *original.text.write().expect("update shared provider") = "updated shared instructions";
    assert_eq!(
        reused.load_thread_instructions().await,
        original.load_thread_instructions().await
    );

    let replacement = Arc::new(TestThreadInstructionsProvider {
        text: "replacement shared instructions".into(),
        shared: true,
    });
    let replaced = harness
        .manager
        .agent_control()
        .runtime
        .root_thread_instructions_provider(id, Some(replacement.clone()))
        .expect("replace the underlying provider");
    assert!(Arc::ptr_eq(&shared, &replaced));
    let snapshot = replacement.load_thread_instructions().await;
    assert_eq!(reused.load_thread_instructions().await, snapshot);

    let private = Arc::new(TestThreadInstructionsProvider {
        text: "private replacement".into(),
        shared: false,
    });
    let root_only = harness
        .manager
        .agent_control()
        .runtime
        .root_thread_instructions_provider(id, Some(private.clone()))
        .expect("private root provider");
    *original.text.write().expect("update old provider") = "stale shared update";
    *replacement.text.write().expect("update replaced provider") = "another stale shared update";
    assert_eq!(shared.load_thread_instructions().await, snapshot);
    assert_eq!(
        root_only.load_thread_instructions().await,
        private.load_thread_instructions().await
    );
}

#[tokio::test]
async fn spawn_agent_creates_thread_and_sends_prompt() {
    let harness = AgentControlHarness::new().await;
    let thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("spawned"),
            /*session_source*/ None,
        )
        .await
        .expect("spawn_agent should succeed");
    let thread = harness
        .manager
        .get_thread(thread_id)
        .await
        .expect("thread should be registered");
    wait_for_recorded_user_message(thread.as_ref(), "spawned").await;
}

#[test_case::test_case(None, ReasoningEffort::Medium; "model default")]
#[test_case::test_case(Some(ReasoningEffort::Ultra), ReasoningEffort::XHigh; "resolved ultra")]
#[tokio::test]
async fn v2_spawn_resolves_reported_effort_without_changing_child_selection(
    selected_effort: Option<ReasoningEffort>,
    reported_effort: ReasoningEffort,
) {
    let (home, mut config) = test_config().await;
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("enable v2");
    config.model_reasoning_effort = selected_effort.clone();
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let (parent_id, parent) = harness.start_thread().await;
    let source = thread_spawn_source(
        parent_id,
        &parent.session_source,
        next_thread_spawn_depth(&parent.session_source),
        /*agent_role*/ None,
        Some("worker".to_string()),
    )
    .expect("child source");
    let (agent, snapshot) = harness
        .control
        .spawn(SpawnRequest {
            caller: parent_id,
            config: harness.config.clone(),
            input: AgentInput::Message {
                message: AgentMessage::Plaintext("child task".to_string()),
                mode: MessageDeliveryMode::TriggerTurn,
            },
            source,
            options: SpawnAgentOptions {
                parent_thread_id: Some(parent_id),
                ..Default::default()
            },
        })
        .await
        .expect("spawn child");
    let child = harness
        .manager
        .get_thread(agent.thread_id)
        .await
        .expect("child is registered");
    assert_eq!(
        (
            snapshot.reasoning_effort,
            child.config_snapshot().await.reasoning_effort,
        ),
        (Some(reported_effort), selected_effort),
    );
    child.shutdown_and_wait().await.expect("shutdown child");
    parent.shutdown_and_wait().await.expect("shutdown parent");
}

/// Pending configuration reaches descendants even when their root metadata differs.
#[tokio::test]
async fn pending_environment_failure_reaches_child_and_grandchild() {
    let (home, mut config) = test_config().await;
    for feature in [
        Feature::DeferredExecutor,
        Feature::MultiAgentV2,
        Feature::Sqlite,
    ] {
        config.features.enable(feature).expect("enable feature");
    }
    config.model = Some("gpt-5.6-sol".to_string());
    config.agent_max_depth = 2;
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let cwd = PathUri::from_abs_path(&harness.config.codex_home);
    let pending = TurnEnvironmentSelection {
        selected_capability_roots: Default::default(),
        environment_id: codex_exec_server::LOCAL_ENVIRONMENT_ID.to_string(),
        cwd: cwd.clone(),
        workspace_roots: vec![cwd.clone()],
        config: EnvironmentConfigState::Pending,
    };
    // Only the second root's environment is selected. Inherited root lists can therefore
    // give this root a different position without changing which configuration to follow.
    let roots = ["unselected", codex_exec_server::LOCAL_ENVIRONMENT_ID]
        .into_iter()
        .map(|environment_id| SelectedCapabilityRoot {
            id: environment_id.to_string(),
            location: CapabilityRootLocation::Environment {
                environment_id: environment_id.to_string(),
                path: cwd.clone(),
            },
        })
        .collect::<Vec<_>>();
    let mut thread_extension_init = ExtensionDataInit::new();
    thread_extension_init.insert(roots);
    let root = harness
        .manager
        .start_thread(StartThreadOptions {
            environments: Some(vec![pending.clone().into_request()]),
            thread_extension_init,
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start root")
        .thread;
    let control = root
        .session
        .services
        .local_agent_runtime
        .control(root.session.session_id());
    let mut parent = Arc::clone(&root);
    let mut descendants = Vec::new();
    for name in ["child", "grandchild"] {
        let agent = spawn_v2_reload_test_child(
            &control,
            harness.config.clone(),
            &parent,
            name,
            /*agent_role*/ None,
            /*fork_mode*/ None,
        )
        .await;
        let thread = harness
            .manager
            .get_thread(agent.thread_id)
            .await
            .expect("get descendant");
        let selections = thread.environment_selections().await;
        assert_eq!(
            selections
                .clone()
                .into_iter()
                .map(TurnEnvironmentSelection::into_request)
                .collect::<Vec<_>>(),
            vec![pending.clone().into_request()],
        );
        descendants.push((Arc::clone(&thread), selections));
        parent = thread;
    }

    let error = "root could not prepare the environment";
    root.environment_failed(&pending, error.to_string())
        .await
        .expect("fail root environment");
    timeout(Duration::from_secs(/*secs*/ 5), async {
        for (thread, mut expected) in descendants {
            for selection in &mut expected {
                selection.config = EnvironmentConfigState::Failed(error.to_string());
            }
            while thread.environment_selections().await != expected {
                sleep(Duration::from_millis(/*millis*/ 10)).await;
            }
        }
    })
    .await
    .expect("both descendants should receive the root failure");
}

#[tokio::test]
async fn ephemeral_spawn_does_not_persist_agent_graph_edge() {
    let (home, mut config) = test_config().await;
    config.ephemeral = true;
    let harness = AgentControlHarness::new_with_config(home, config).await;
    let (parent_thread_id, _parent_thread) = harness.start_thread().await;
    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("spawned"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            })),
        )
        .await
        .expect("ephemeral agent spawn should succeed");

    let persisted_children = harness
        .state_db
        .as_ref()
        .expect("manager should retain state db")
        .list_thread_spawn_children(parent_thread_id)
        .await
        .expect("persisted child list should load");
    assert_eq!(persisted_children, Vec::<ThreadId>::new());
    assert!(
        harness.manager.get_thread(child_thread_id).await.is_ok(),
        "ephemeral child should remain live"
    );
}

/// New children inherit omitted plugin choices independently of copied history;
/// explicit choices, including an empty list, override the parent's selection.
#[test_case::test_case(None, None, vec!["parent-plugin".to_string()]; "fresh inherits")]
#[test_case::test_case(None, Some(vec!["child-plugin".to_string()]), vec!["child-plugin".to_string()]; "fresh overrides")]
#[test_case::test_case(None, Some(Vec::new()), Vec::new(); "fresh clears")]
#[test_case::test_case(Some(SpawnAgentForkMode::FullHistory), None, vec!["parent-plugin".to_string()]; "fork inherits")]
#[test_case::test_case(Some(SpawnAgentForkMode::FullHistory), Some(vec!["child-plugin".to_string()]), vec!["child-plugin".to_string()]; "fork overrides")]
#[test_case::test_case(Some(SpawnAgentForkMode::FullHistory), Some(Vec::new()), Vec::new(); "fork clears")]
#[tokio::test]
async fn spawn_agent_disabled_plugins_follow_parent_unless_overridden(
    fork_mode: Option<SpawnAgentForkMode>,
    disabled_plugin_ids: Option<Vec<String>>,
    expected: Vec<String>,
) {
    let harness = AgentControlHarness::new().await;
    let parent = harness
        .manager
        .start_thread(StartThreadOptions {
            environments: Some(Vec::new()),
            disabled_plugin_ids: Some(vec!["parent-plugin".to_string()]),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start parent with a disabled plugin");
    let parent_spawn_call_id = "spawn-plugin-child";
    let parent_turn = parent.thread.session.new_default_turn().await;
    parent
        .thread
        .session
        .record_conversation_items(
            parent_turn.as_ref(),
            parent_turn.model_info(),
            &[spawn_agent_call(parent_spawn_call_id)],
        )
        .await;
    let child_thread_id = harness
        .spawn_anonymous_child(
            parent.thread_id,
            SpawnAgentOptions {
                fork_parent_spawn_call_id: fork_mode
                    .as_ref()
                    .map(|_| parent_spawn_call_id.to_string()),
                fork_mode,
                disabled_plugin_ids,
                ..Default::default()
            },
        )
        .await;
    let child = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child should be registered");
    assert_eq!(
        child.thread_settings_snapshot().await.disabled_plugin_ids,
        expected
    );

    harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("shut down child");
    parent
        .thread
        .shutdown_and_wait()
        .await
        .expect("shut down parent");
}

#[test_case::test_case(false; "parent in session source")]
#[test_case::test_case(true; "parent in session source and options")]
#[tokio::test]
async fn spawn_agent_fork_from_paginated_parent_uses_model_context_prefix(
    include_parent_in_options: bool,
) {
    let harness = AgentControlHarness::new().await;
    let client_mcp_extensions =
        ClientMcpExtensions::new([(OPENAI_FORM_EXTENSION_ID.to_string(), serde_json::json!({}))]);
    let parent = harness
        .manager
        .start_thread(StartThreadOptions {
            environments: Some(Vec::new()),
            client_mcp_extensions: client_mcp_extensions.clone(),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start paginated parent");
    let parent_thread_id = parent.thread_id;
    let parent_thread = parent.thread;
    parent_thread
        .inject_response_items(vec![user_message("paginated parent context")])
        .await
        .expect("inject paginated parent context");
    let turn_context = parent_thread.session.new_default_turn().await;
    let parent_spawn_call_id = "spawn-call-paginated".to_string();
    parent_thread
        .session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[spawn_agent_call(&parent_spawn_call_id)],
        )
        .await;
    let _ = parent_thread
        .session
        .persist_rollout_items(&[
            rollout_response_item(ResponseItem::Message {
                status: None,
                encrypted_content: None,
                id: None,
                role: "developer".to_string(),
                content: vec![ContentItem::InputText {
                    text: "id-less inherited context".to_string(),
                }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            }),
            RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
                content_token_count: None,
                thread_id: parent_thread_id,
                turn_id: "parent-turn".to_string(),
                item: TurnItem::UserMessage(UserMessageItem {
                    id: "parent-user".to_string(),
                    client_id: None,
                    content: Vec::new(),
                }),
                started_at_ms: Some(0),
                completed_at_ms: 1,
            })),
            RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(
                ThreadSettingsAppliedEvent {
                    thread_id: Some(parent_thread_id),
                    thread_settings: ThreadSettingsSnapshot {
                        disabled_plugin_ids: Vec::new(),
                        shell_tool_enabled: Some(
                            harness.config.features.enabled(Feature::ShellTool),
                        ),
                        model: "parent-only-model".to_string(),
                        model_provider_id: "parent-only-provider".to_string(),
                        service_tier: None,
                        approval_policy: AskForApproval::Never,
                        approvals_reviewer: ApprovalsReviewer::User,
                        permission_profile: PermissionProfile::workspace_write(),
                        active_permission_profile: None,
                        cwd: harness.config.cwd.clone(),
                        runtime_workspace_roots: None,
                        reasoning_effort: None,
                        reasoning_summary: None,
                        personality: None,
                        collaboration_mode: CollaborationMode {
                            mode: ModeKind::Default,
                            settings: Settings {
                                model: "parent-only-model".to_string(),
                                reasoning_effort: None,
                                developer_instructions: None,
                            },
                        },
                        developer_instructions: Some(None),
                        agent_role_daybreak: None,
                        agent_role_feature_opt_outs: Some(Vec::new()),
                        agent_role_skill_restrictions: Some(Default::default()),
                        model_context_window: Some(None),
                        model_auto_compact_token_limit: Some(None),
                        model_auto_compact_token_limit_scope: Some(Default::default()),
                    },
                },
            )),
        ])
        .await;

    let child_thread_id = harness
        .spawn_anonymous_child(
            parent_thread_id,
            SpawnAgentOptions {
                // The source identifies the parent in both cases. Fork startup must
                // resolve it before inheriting client MCP settings, not just for metadata.
                parent_thread_id: include_parent_in_options.then_some(parent_thread_id),
                fork_parent_spawn_call_id: Some(parent_spawn_call_id),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await;
    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    assert!(
        history_contains_text(
            child_thread.session.clone_history().await.raw_items(),
            "paginated parent context",
        ),
        "bounded parent context should remain model-visible to the child"
    );
    child_thread.ensure_rollout_materialized().await;
    child_thread
        .flush_rollout()
        .await
        .expect("child rollout should flush");
    let rollout_path = child_thread
        .rollout_path()
        .expect("child rollout should exist");
    let lines = std::fs::read_to_string(&rollout_path)
        .expect("read child rollout")
        .lines()
        .map(|line| codex_rollout::parse_rollout_line(line).expect("parse rollout line"))
        .collect::<Vec<_>>();
    let RolloutItem::SessionMeta(meta_line) = &lines[0].item else {
        panic!("child rollout should start with session metadata");
    };
    assert_eq!(meta_line.meta.history_mode, ThreadHistoryMode::Paginated);
    assert_eq!(meta_line.meta.parent_thread_id, Some(parent_thread_id));
    assert_eq!(meta_line.meta.forked_from_id, Some(parent_thread_id));
    assert_eq!(child_thread.client_mcp_extensions(), client_mcp_extensions);
    let prefix_end = usize::try_from(
        meta_line
            .meta
            .subagent_history_start_ordinal
            .expect("paginated child should mark its local history boundary"),
    )
    .expect("history boundary should fit in usize");
    let copied_prefix = &lines[1..prefix_end];
    let copied_idless_context = copied_prefix
        .iter()
        .find_map(|line| match &line.item {
            RolloutItem::ResponseItem(response_item)
                if serde_json::to_string(&response_item.item)
                    .expect("serialize response item")
                    .contains("id-less inherited context") =>
            {
                Some(response_item)
            }
            _ => None,
        })
        .expect("copied prefix should contain inherited response item");
    assert!(
        copied_idless_context.id().is_some_and(|id| !id.is_empty()),
        "copied model context should receive response item ids before persistence"
    );
    let copied_parent_context_count = lines
        .iter()
        .filter(|line| {
            serde_json::to_string(&line.item)
                .expect("serialize rollout item")
                .contains("paginated parent context")
        })
        .count();
    assert_eq!(
        copied_parent_context_count, 1,
        "copied model context should be persisted once"
    );
    assert!(
        !copied_prefix.iter().any(|line| {
            matches!(
                &line.item,
                RolloutItem::EventMsg(
                    EventMsg::ItemCompleted(_) | EventMsg::ThreadSettingsApplied(_)
                )
            )
        }),
        "copied non-structural presentation and metadata records should not enter the child rollout"
    );

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should submit");
    let _ = parent_thread
        .submit(Op::Shutdown {})
        .await
        .expect("parent shutdown should submit");
}

#[test_case::test_case(MultiAgentVersion::V1, true, false; "v1_gate_enabled")]
#[test_case::test_case(MultiAgentVersion::V2, false, false; "v2_gate_disabled")]
#[test_case::test_case(MultiAgentVersion::V2, true, true; "v2_gate_enabled")]
#[tokio::test]
async fn spawn_agent_without_fork_from_paginated_parent_stays_fresh_and_paginated(
    multi_agent_version: MultiAgentVersion,
    dynamic_tools_enabled: bool,
    inherits_dynamic_tools: bool,
) {
    let mut harness = AgentControlHarness::new().await;
    let features = &mut harness.config.features;
    features
        .disable(Feature::MultiAgentV2)
        .expect("disable raw v2 feature");
    if dynamic_tools_enabled {
        features.enable(Feature::MultiAgentV2DynamicTools)
    } else {
        features.disable(Feature::MultiAgentV2DynamicTools)
    }
    .expect("configure dynamic tool inheritance");
    let dynamic_tools = vec![codex_protocol::dynamic_tools::DynamicToolSpec::Function(
        codex_protocol::dynamic_tools::DynamicToolFunctionSpec {
            name: "echo".to_string(),
            description: "Return the supplied message.".to_string(),
            input_schema: serde_json::json!({"type": "object", "properties": {"message": {"type": "string"}}}),
            defer_loading: false,
        },
    )];
    let parent = harness
        .manager
        .start_thread(StartThreadOptions {
            environments: Some(Vec::new()),
            dynamic_tools: dynamic_tools.clone(),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start parent with dynamic tools");
    let parent_thread_id = parent.thread_id;
    let parent_thread = parent.thread;
    assert_eq!(
        parent_thread
            .session
            .set_multi_agent_version_if_unset(multi_agent_version),
        multi_agent_version
    );
    parent_thread
        .inject_response_items(vec![user_message("parent-only context")])
        .await
        .expect("inject parent-only context");

    let child_thread_id = harness
        .spawn_anonymous_child(
            parent_thread_id,
            SpawnAgentOptions {
                parent_thread_id: Some(parent_thread_id),
                ..Default::default()
            },
        )
        .await;
    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    let expected_dynamic_tools = if inherits_dynamic_tools {
        dynamic_tools
    } else {
        Vec::new()
    };
    assert_eq!(
        child_thread.session.dynamic_tools().await.as_ref(),
        expected_dynamic_tools.as_slice()
    );
    assert!(
        !history_contains_text(
            child_thread.session.clone_history().await.raw_items(),
            "parent-only context",
        ),
        "fork_turns=none should not copy parent context"
    );
    child_thread.ensure_rollout_materialized().await;
    child_thread
        .flush_rollout()
        .await
        .expect("child rollout should flush");
    let meta = codex_rollout::read_session_meta_line(
        &child_thread
            .rollout_path()
            .expect("child rollout should exist"),
    )
    .await
    .expect("read child session metadata");
    assert_eq!(meta.meta.history_mode, ThreadHistoryMode::Paginated);
    assert_eq!(meta.meta.subagent_history_start_ordinal, None);
    assert_eq!(
        meta.meta.dynamic_tools.unwrap_or_default(),
        expected_dynamic_tools
    );

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should submit");
    let _ = parent_thread
        .submit(Op::Shutdown {})
        .await
        .expect("parent shutdown should submit");
}

#[test_case::test_case(false; "creation_catalog")]
#[test_case::test_case(true; "clear_with_foreign_catalog")]
#[tokio::test]
async fn full_history_fork_captures_parent_catalog_before_removing_parent_metadata(
    clear_parent_catalog: bool,
) {
    use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
    use codex_protocol::dynamic_tools::DynamicToolSpec;

    let mut harness = AgentControlHarness::new().await;
    harness
        .config
        .features
        .enable(Feature::MultiAgentV2)
        .unwrap();
    harness
        .config
        .features
        .disable(Feature::MultiAgentV2DynamicTools)
        .unwrap();
    harness.config.multi_agent_v2.root_agent_usage_hint_text = Some("captured parent hint".into());
    let parent_tools = vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
        name: "parent_tool".into(),
        description: "Parent catalog entry".into(),
        input_schema: serde_json::json!({"type": "object", "properties": {}}),
        defer_loading: false,
    })];
    let parent = harness
        .manager
        .start_thread(StartThreadOptions {
            environments: Some(Vec::new()),
            dynamic_tools: parent_tools.clone(),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start parent");
    let parent_thread_id = parent.thread_id;
    let parent_thread = parent.thread;
    assert_eq!(
        parent_thread
            .session
            .set_multi_agent_version_if_unset(MultiAgentVersion::V2),
        MultiAgentVersion::V2
    );
    parent_thread
        .inject_response_items(vec![user_message("inherited model context")])
        .await
        .expect("inject parent context");

    let foreign_id = ThreadId::new();
    let mut records = Vec::new();
    if clear_parent_catalog {
        records.push(RolloutItem::Compacted(Box::new(CompactedItem {
            message: String::new(),
            replacement_history: Some(vec![user_message("compacted model context").into()]),
            guardian_history: None,
            retained_context: None,
            mcp_resource_origins: None,
            window_number: Some(1),
            first_window_id: None,
            previous_window_id: None,
            window_id: None,
            post_compact_recovery: None,
            compaction_response_id: None,
            latest_token_usage_record: None,
            resume_metadata: Some(codex_history::CompactionResumeMetadata {
                dynamic_tools: Some(Box::new(codex_history::DynamicToolsSnapshot {
                    thread_id: foreign_id,
                    tools: parent_tools.clone(),
                })),
                multi_agent_version: Some(MultiAgentVersion::V2),
                last_started_turn_id: Some("parent-last-turn".into()),
                turn_attribution: None,
                previous_turn_settings: None,
            }),
        })));
        records.push(RolloutItem::DynamicToolsUpdated {
            thread_id: parent_thread_id,
            tools: Vec::new(),
        });
        records.push(RolloutItem::DynamicToolsUpdated {
            thread_id: foreign_id,
            tools: parent_tools.clone(),
        });
    }
    let spawn_call_id = "catalog-fork";
    records.push(rollout_response_item(spawn_agent_call(spawn_call_id)));
    assert!(
        parent_thread
            .session
            .persist_rollout_items(&records)
            .await
            .is_ok()
    );
    parent_thread
        .flush_rollout()
        .await
        .expect("flush parent history");
    // A persisted clear, not this still-live catalog, is authoritative for a full fork.
    assert_eq!(
        parent_thread.session.dynamic_tools().await.as_ref(),
        parent_tools.as_slice()
    );

    let child_id = harness
        .spawn_anonymous_child(
            parent_thread_id,
            SpawnAgentOptions {
                parent_thread_id: Some(parent_thread_id),
                fork_parent_spawn_call_id: Some(spawn_call_id.into()),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await;
    let child = harness
        .manager
        .get_thread(child_id)
        .await
        .expect("child thread");
    let expected_tools = if clear_parent_catalog {
        Vec::new()
    } else {
        parent_tools.clone()
    };
    assert_eq!(
        child.session.dynamic_tools().await.as_ref(),
        expected_tools.as_slice()
    );
    let binding = child
        .session
        .get_config()
        .await
        .agent_usage_hint_binding
        .clone();
    assert!(
        matches!(&binding, AgentUsageHintBinding::Inherited { instructions: Some(instructions) } if instructions.text == "captured parent hint")
    );
    child.flush_rollout().await.expect("flush child history");
    let (items, _, _) = codex_rollout::RolloutRecorder::load_rollout_items(
        &child.rollout_path().expect("child rollout"),
    )
    .await
    .expect("read child rollout");
    let metas = items
        .iter()
        .filter_map(|item| match item {
            RolloutItem::SessionMeta(meta) => Some(&meta.meta),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        metas.len(),
        1,
        "copied parent metadata must not enter the child"
    );
    assert_eq!(metas[0].id, child_id);
    assert_eq!(metas[0].agent_usage_hint_binding, Some(binding));
    assert_eq!(
        metas[0].dynamic_tools.clone().unwrap_or_default(),
        expected_tools
    );
    assert!(
        !items
            .iter()
            .any(|item| matches!(item, RolloutItem::DynamicToolsUpdated { .. }))
    );
    if clear_parent_catalog {
        let resume = items
            .iter()
            .find_map(|item| match item {
                RolloutItem::Compacted(compacted) => compacted.resume_metadata.as_ref(),
                _ => None,
            })
            .expect("inherited checkpoint");
        assert_eq!(resume.dynamic_tools, None);
        assert_eq!(
            resume.last_started_turn_id.as_deref(),
            Some("parent-last-turn")
        );
        assert!(history_contains_text(
            child.session.clone_history().await.raw_items(),
            "compacted model context"
        ));
        let (parent_items, _, _) = codex_rollout::RolloutRecorder::load_rollout_items(
            &parent_thread.rollout_path().expect("parent rollout"),
        )
        .await
        .expect("read parent rollout");
        assert!(parent_items.iter().any(|item| matches!(item, RolloutItem::DynamicToolsUpdated { thread_id, tools } if *thread_id == parent_thread_id && tools.is_empty())));
        assert!(parent_items.iter().any(|item| matches!(item, RolloutItem::Compacted(compacted) if compacted.resume_metadata.as_ref().and_then(|metadata| metadata.dynamic_tools.as_ref()).is_some())));
    } else {
        assert!(history_contains_text(
            child.session.clone_history().await.raw_items(),
            "inherited model context"
        ));
    }
    harness
        .control
        .shutdown_live_agent(child_id)
        .await
        .expect("shut down child");
    parent_thread
        .shutdown_and_wait()
        .await
        .expect("shut down parent");
}

#[tokio::test]
async fn spawn_agent_fork_sanitizes_inherited_compaction_metadata() {
    let mut harness = AgentControlHarness::new().await;
    let _ = harness.config.features.disable(Feature::MultiAgentV2);

    let (parent_thread_id, parent_thread) = harness.start_paginated_thread().await;
    let parent_resume_metadata = codex_history::CompactionResumeMetadata {
        dynamic_tools: None,
        multi_agent_version: Some(MultiAgentVersion::V2),
        last_started_turn_id: Some("parent-turn".to_string()),
        turn_attribution: Some(codex_history::TurnAttribution {
            turn_id: "parent-turn".to_string(),
            turn_trigger: Some("automation".to_string()),
            parent_turn_id: Some("initiating-turn".to_string()),
            initiating_agent_path: Some(codex_protocol::AgentPath::root()),
            root_turn_id: Some("root-turn".to_string()),
        }),
        previous_turn_settings: Some(codex_history::PreviousTurnSettings {
            model: "parent-model".into(),
            comp_hash: None,
            cyber_access_program: None,
            realtime_active: None,
        }),
    };
    let parent_usage = TokenUsage {
        total_tokens: 120,
        ..TokenUsage::default()
    };
    let parent_record = TokenUsageRecord {
        thread_id: parent_thread_id,
        turn_id: "parent-turn".to_string(),
        session_id: parent_thread.session.session_id(),
        root_turn_id: "parent-turn".to_string(),
        response_id: "parent-response".to_string(),
        usage: parent_usage.clone(),
        turn_token_usage: parent_usage.clone(),
        thread_token_usage: parent_usage,
    };
    let parent_spawn_call_id = "spawn-call-token-usage".to_string();
    let _ = parent_thread
        .session
        .persist_rollout_items(&[
            RolloutItem::Compacted(Box::new(CompactedItem {
                message: String::new(),
                replacement_history: Some(vec![user_message("compacted parent context").into()]),
                retained_context: None,
                guardian_history: None,
                mcp_resource_origins: None,
                window_number: Some(1),
                first_window_id: None,
                previous_window_id: None,
                window_id: None,
                post_compact_recovery: None,
                compaction_response_id: None,
                latest_token_usage_record: Some(parent_record.clone()),
                resume_metadata: Some(parent_resume_metadata.clone()),
            })),
            RolloutItem::TokenUsageRecord(parent_record),
            rollout_response_item(spawn_agent_call(&parent_spawn_call_id)),
        ])
        .await;

    let child_thread_id = harness
        .spawn_anonymous_child(
            parent_thread_id,
            SpawnAgentOptions {
                fork_parent_spawn_call_id: Some(parent_spawn_call_id),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await;
    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");

    let child_usage = TokenUsage {
        total_tokens: 80,
        ..TokenUsage::default()
    };
    assert!(
        !child_thread
            .session
            .clone_history()
            .await
            .retained_context()
            .user_messages_complete(),
        "V1 forks lack complete retained authorization in both context modes"
    );
    let turn_context = child_thread.session.new_default_turn().await;
    child_thread
        .session
        .record_observed_response_completed(
            turn_context.as_ref(),
            "child-response",
            Some(&child_usage),
            /*usage_metadata*/ None,
        )
        .await;
    child_thread
        .flush_rollout()
        .await
        .expect("child rollout should flush");
    let rollout_path = child_thread
        .rollout_path()
        .expect("child rollout should exist");
    let lines = std::fs::read_to_string(&rollout_path)
        .expect("read child rollout")
        .lines()
        .map(|line| codex_rollout::parse_rollout_line(line).expect("parse rollout line"))
        .collect::<Vec<_>>();
    assert!(
        !lines.iter().any(|line| {
            matches!(
                &line.item,
                RolloutItem::TokenUsageRecord(record) if record.thread_id == parent_thread_id
            )
        }),
        "child rollout should not inherit parent token usage records"
    );
    assert!(
        lines.iter().all(|line| {
            !matches!(
                &line.item,
                RolloutItem::Compacted(compacted)
                    if compacted.latest_token_usage_record.is_some()
            )
        }),
        "child rollout should not inherit parent token usage checkpoints"
    );
    let inherited_resume_metadata = lines
        .iter()
        .find_map(|line| match &line.item {
            RolloutItem::Compacted(item) => item.resume_metadata.as_ref(),
            _ => None,
        })
        .expect("inherited checkpoint");
    assert_eq!(
        inherited_resume_metadata,
        &codex_history::CompactionResumeMetadata {
            multi_agent_version: Some(MultiAgentVersion::V1),
            turn_attribution: None,
            ..parent_resume_metadata
        }
    );
    let child_record = lines.iter().rev().find_map(|line| match &line.item {
        RolloutItem::TokenUsageRecord(record) => Some(record),
        _ => None,
    });
    assert_eq!(
        child_record,
        Some(&TokenUsageRecord {
            thread_id: child_thread_id,
            turn_id: turn_context.sub_id.clone(),
            session_id: child_thread.session.session_id(),
            root_turn_id: turn_context.sub_id.clone(),
            response_id: "child-response".to_string(),
            usage: child_usage.clone(),
            turn_token_usage: child_usage.clone(),
            thread_token_usage: child_usage,
        })
    );
}

#[tokio::test]
// Merge-safety anchor: full-history fixtures retain the captured parent hint and upstream partial-answer/tool baselines together, without appending a child identity layer.
async fn spawn_agent_can_fork_parent_thread_history_with_sanitized_items() {
    let managed_fragment = "<managed_developer_instructions>\nParent developer instructions.\n</managed_developer_instructions>";
    let persistent_fragment =
        "<persistent_mode>\nParent developer instructions.\n</persistent_mode>";
    let replacement_fragment = ModelInstructions {
        model: None,
        instructions: Some("Updated model instructions.".to_string()),
    }
    .render()
    .expect_text();
    let harness = AgentControlHarness::new().await;
    let mut parent_config = harness.config.clone();
    let _ = parent_config.features.enable(Feature::MultiAgentV2);
    parent_config.developer_instructions = Some("Parent developer instructions.".to_string());
    parent_config.multi_agent_v2.root_agent_usage_hint_text =
        Some("Parent root guidance.".to_string());
    parent_config.multi_agent_v2.subagent_usage_hint_text =
        Some("Parent subagent guidance.".to_string());
    let mut child_config = harness.config.clone();
    child_config.multi_agent_v2.preserve_fork_prefix = false;
    let _ = child_config.features.enable(Feature::MultiAgentV2);
    child_config.developer_instructions = Some("Child developer instructions.".to_string());
    child_config.multi_agent_v2.subagent_developer_instructions =
        Some("Child developer instructions.".to_string());
    child_config.multi_agent_v2.root_agent_usage_hint_text =
        Some("Child root guidance.".to_string());
    child_config.multi_agent_v2.subagent_usage_hint_text =
        Some("Child subagent guidance.".to_string());
    let new_thread = harness
        .manager
        .start_thread(StartThreadOptions::new(parent_config.clone()))
        .await
        .expect("start parent thread");
    let parent_thread_id = new_thread.thread_id;
    let parent_thread = new_thread.thread;
    parent_thread
        .session
        .inject_no_new_turn(
            vec![user_message("parent seed context")],
            /*current_turn_context*/ None,
        )
        .await;
    let expected_parent_seed = parent_thread
        .session
        .clone_history()
        .await
        .raw_items()
        .next()
        .cloned()
        .expect("parent seed should be recorded");
    let turn_context = parent_thread.session.new_default_turn().await;
    let parent_spawn_call_id = "spawn-call-history".to_string();
    let trigger_message = InterAgentCommunication::new(
        AgentPath::root(),
        AgentPath::try_from("/root/worker").expect("agent path"),
        Vec::new(),
        "parent trigger message".to_string(),
        /*trigger_turn*/ true,
    );
    let tool_declarations = ResponseItem::AdditionalTools {
        id: None,
        role: "developer".to_string(),
        tools: Arc::from([serde_json::json!({"type": "function", "name": "parent_tool"})]),
    };
    let withdrawal = RemovedTools::exec(vec!["Tool: tools.retired".to_string()]);
    let withdrawal_text = withdrawal.render().expect_text();
    let tool_state = serde_json::json!({"top_level_tools": {"function:parent_tool": "hash"}})
        .as_object()
        .unwrap()
        .clone();
    let standalone_output = ResponseItem::FunctionCallOutput {
        id: None,
        call_id: None,
        name: Some("notifications".to_string()),
        namespace: Some("slack".to_string()),
        output: FunctionCallOutputPayload::from_text("parent notification".to_string()),
        internal_chat_message_metadata_passthrough: None,
    };
    parent_thread
        .session
        .record_conversation_items(
            turn_context.as_ref(), turn_context.model_info(),
            &[
                ResponseItem::Message {
                    status: None,
                    encrypted_content: None,
                    id: None,
                    role: "developer".to_string(),
                    content: vec![ContentItem::InputText {
                        text: "Parent root guidance.".to_string(),
                    }],
                    phase: None,
                    internal_chat_message_metadata_passthrough: None,
                },
                ResponseItem::Message {
                    status: None,
                    encrypted_content: None,
                    id: None,
                    role: "developer".to_string(),
                    content: vec![ContentItem::InputText {
                        text: "Parent subagent guidance.".to_string(),
                    }],
                    phase: None,
                    internal_chat_message_metadata_passthrough: None,
                },
                ResponseItem::Message {
                    status: None,
                    encrypted_content: None,
                    id: None,
                    role: "developer".to_string(),
                    content: vec![
                        ContentItem::InputText {
                            text: "Developer context before.\nParent developer instructions.\nDeveloper context after."
                                .to_string(),
                        },
                        ContentItem::InputText {
                            text: "<multi_agent_mode>Proactive multi-agent delegation is active.</multi_agent_mode>"
                                .to_string(),
                        },
                        ContentItem::InputText {
                            text: "Preserved developer context.".to_string(),
                        },
                        ContentItem::InputText {
                            text: managed_fragment.to_string(),
                        },
                        ContentItem::InputText {
                            text: persistent_fragment.to_string(),
                        },
                        ContentItem::InputText {
                            text: replacement_fragment.clone(),
                        },
                    ],
                    phase: None,
                    internal_chat_message_metadata_passthrough: Some(
                        InternalChatMessageMetadataPassthrough {
                            content_item_kinds: Some(vec![
                                ContentItemKind("generic.developer_instructions".to_string()),
                                ContentItemKind("multi_agent.mode_instructions".to_string()),
                                ContentItemKind("generic.developer_policy".to_string()),
                                ContentItemKind("managed_config.developer_instructions".to_string()),
                                ContentItemKind("persistent_mode.instructions".to_string()),
                                ContentItemKind("model.instructions".to_string()),
                            ]),
                            ..Default::default()
                        },
                    ),
                },
                assistant_message("parent commentary", Some(MessagePhase::Commentary)),
                assistant_message("parent answer fragment", Some(MessagePhase::PartialAnswer)),
                assistant_message("parent final answer", Some(MessagePhase::FinalAnswer)),
                standalone_output,
                assistant_message("parent unknown phase", /*phase*/ None),
                ResponseItem::Reasoning {
                    id: Some(ResponseItemId::with_suffix("rs", "parent-reasoning")),
                    summary: Vec::new(),
                    content: None,
                    encrypted_content: None,
                    internal_chat_message_metadata_passthrough: None,
                },
                trigger_message.to_response_input_item().into(),
                tool_declarations.clone(),
                ContextualUserFragment::into(IncrementalToolsHint("Updated exec entry.".to_string())),
                ContextualUserFragment::into(withdrawal),
                spawn_agent_call(&parent_spawn_call_id),
            ],
        )
        .await;
    let expected_standalone_output = parent_thread
        .session
        .clone_history()
        .await
        .raw_items()
        .find(|item| matches!(item, ResponseItem::FunctionCallOutput { call_id: None, .. }))
        .cloned()
        .expect("standalone output should be recorded");
    let parent_reference_context_item = turn_context.to_turn_context_item();
    let _ = parent_thread
        .session
        .persist_rollout_items(&[
            RolloutItem::WorldState(WorldStateItem::full(tool_state.clone())),
            RolloutItem::TurnContext(parent_reference_context_item.clone()),
        ])
        .await;
    parent_thread
        .session
        .ensure_rollout_materialized(PersistContext::Standard)
        .await;
    parent_thread
        .session
        .flush_rollout()
        .await
        .expect("parent rollout should flush");
    let child_thread_id = harness
        .control
        .spawn_agent_with_metadata(
            child_config,
            text_input("child task"),
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            }),
            SpawnAgentOptions {
                fork_parent_spawn_call_id: Some(parent_spawn_call_id.clone()),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await
        .expect("forked spawn should succeed")
        .thread_id;

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    assert_ne!(child_thread_id, parent_thread_id);
    let history = child_thread.session.clone_history().await;
    let history_items = history.raw_items().cloned().collect::<Vec<_>>();
    let assistant_position = |history: &crate::context_manager::ContextManager| {
        history.annotated_items().iter().find(|item| {
            matches!(&item.item, ResponseItem::Message { role, phase: Some(MessagePhase::FinalAnswer), .. } if role == "assistant")
        }).expect("recorded final answer").metadata.as_ref().and_then(|metadata| metadata.user_input_order)
    };
    assert!(assistant_position(&parent_thread.session.clone_history().await).is_some());
    assert_eq!(assistant_position(&history), None);
    let parent_history = parent_thread.session.clone_history().await;
    let parent_developer_message = |expected_text: &str| {
        parent_history
            .raw_items()
            .find(|item| {
                matches!(item, ResponseItem::Message { role, content, .. } if role == "developer" && content.iter().any(|content_item| matches!(content_item, ContentItem::InputText { text } if text == expected_text)))
            })
            .cloned()
            .expect("parent developer message should be recorded")
    };
    let expected_parent_root_guidance = parent_developer_message("Parent root guidance.");
    let expected_partial_answer = parent_thread
        .session
        .clone_history()
        .await
        .raw_items()
        .find(|item| {
            matches!(
                item,
                ResponseItem::Message {
                    phase: Some(MessagePhase::PartialAnswer),
                    ..
                }
            )
        })
        .cloned()
        .expect("parent answer fragment should be recorded");
    let expected_final_answer = parent_thread
        .session
        .clone_history()
        .await
        .raw_items()
        .find(|item| {
            matches!(
                item,
                ResponseItem::Message {
                    role,
                    phase: Some(MessagePhase::FinalAnswer),
                    ..
                } if role == "assistant"
            )
        })
        .cloned()
        .expect("parent final answer should be recorded");
    let mut expected_developer_message = ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "developer".to_string(),
        content: vec![
            ContentItem::InputText {
                text: "Developer context before.\nParent developer instructions.\nDeveloper context after."
                    .to_string(),
            },
            ContentItem::InputText {
                text: "Preserved developer context.".to_string(),
            },
            ContentItem::InputText {
                text: managed_fragment.to_string(),
            },
            ContentItem::InputText {
                text: persistent_fragment.to_string(),
            },
            ContentItem::InputText {
                text: replacement_fragment,
            },
        ],
        phase: None,
        internal_chat_message_metadata_passthrough: Some(
            InternalChatMessageMetadataPassthrough {
                content_item_kinds: Some(vec![
                    ContentItemKind("generic.developer_instructions".to_string()),
                    ContentItemKind("generic.developer_policy".to_string()),
                    ContentItemKind("managed_config.developer_instructions".to_string()),
                    ContentItemKind("persistent_mode.instructions".to_string()),
                    ContentItemKind("model.instructions".to_string()),
                ]),
                ..Default::default()
            },
        ),
    };
    expected_developer_message.set_turn_id_if_missing(&turn_context.sub_id);
    expected_developer_message.set_create_time_if_missing(
        history_items
            .iter()
            .find(|item| {
                matches!(item, ResponseItem::Message { role, content, .. } if role == "developer" && content.iter().any(|content_item| matches!(content_item, ContentItem::InputText { text } if text.contains("Developer context before."))))
            })
            .expect("recorded parent developer message")
            .executed_tool_call_metadata()
            .and_then(|metadata| metadata.create_time.clone())
            .expect("recorded developer message should have a creation timestamp"),
    );
    let expected_history = [
        expected_parent_seed,
        expected_parent_root_guidance,
        expected_developer_message,
        expected_partial_answer,
        expected_final_answer,
        expected_standalone_output,
        tool_declarations,
        parent_developer_message("Updated exec entry."),
        parent_developer_message(&withdrawal_text),
    ];
    assert_eq!(
        strip_response_item_ids(&history_items),
        strip_response_item_ids(&expected_history),
        "full-history forked child history should retain the parent identity and partial/final answers while filtering unrelated hints and assistant/tool chatter"
    );
    assert_eq!(
        serde_json::to_value(child_thread.session.reference_context_item().await)
            .expect("serialize child reference context item"),
        serde_json::to_value(Some(parent_reference_context_item))
            .expect("serialize expected reference context item"),
        "full-history forked child should preserve the parent diff baseline"
    );

    assert_eq!(
        history.world_state_checkpoint().unwrap().state,
        tool_state,
        "full-history forks must retain the catalog baseline with its declarations"
    );

    let mut no_hint_child_config = harness.config.clone();
    no_hint_child_config.multi_agent_v2.preserve_fork_prefix = false;
    let _ = no_hint_child_config.features.enable(Feature::MultiAgentV2);
    no_hint_child_config.developer_instructions = Some(String::new());
    no_hint_child_config
        .multi_agent_v2
        .subagent_developer_instructions = Some(String::new());
    no_hint_child_config.multi_agent_v2.subagent_usage_hint_text = Some(String::new());
    // Captured absence is not permission to resolve a parent or generic child hint, even when
    // native prefix retention preserves the parent's other response items.
    no_hint_child_config.agent_usage_hint_binding =
        AgentUsageHintBinding::Inherited { instructions: None };
    no_hint_child_config.multi_agent_v2.preserve_fork_prefix = true;
    let no_hint_child_thread_id = harness
        .control
        .spawn_agent_with_metadata(
            no_hint_child_config,
            text_input("child task without hints"),
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            }),
            SpawnAgentOptions {
                fork_parent_spawn_call_id: Some(parent_spawn_call_id.clone()),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await
        .expect("preserved-prefix fork should honor captured hint absence")
        .thread_id;
    let no_hint_child_thread = harness
        .manager
        .get_thread(no_hint_child_thread_id)
        .await
        .expect("no-hint child thread should be registered");
    let no_hint_history = no_hint_child_thread.session.clone_history().await;
    assert!(
        !history_contains_text(no_hint_history.raw_items(), "Parent root guidance.")
            && !history_contains_text(no_hint_history.raw_items(), "Parent subagent guidance.")
            && !history_contains_text(
                no_hint_history.raw_items(),
                "You are now a newly spawned child agent."
            ),
        "captured absence must scrub inherited hints without appending a generic child layer"
    );
    assert!(
        !history_contains_text(no_hint_history.raw_items(), "Child subagent guidance.")
            && !history_contains_text(
                no_hint_history.raw_items(),
                "You are an agent in a team of agents"
            ),
        "full-history forked child should not add a child or bundled subagent guidance"
    );
    assert!(
        history_contains_text(
            no_hint_history.raw_items(),
            "Developer context before.\nParent developer instructions."
        ),
        "full-history fork must retain parent developer instructions despite child configuration"
    );
    assert!(
        history_contains_text(no_hint_history.raw_items(), managed_fragment)
            && history_contains_text(no_hint_history.raw_items(), persistent_fragment),
        "full-history fork must preserve overlapping managed and persistent instructions"
    );
    assert!(
        history_contains_text(
            no_hint_history.raw_items(),
            "Developer context before.\nParent developer instructions.\nDeveloper context after."
        ),
        "full-history fork must preserve the parent developer context"
    );
    assert!(
        history_contains_text(no_hint_history.raw_items(), "Preserved developer context."),
        "full-history fork must preserve unrelated developer fragments"
    );

    wait_for_recorded_user_message(child_thread.as_ref(), "child task").await;

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should submit");
    let _ = harness
        .control
        .shutdown_live_agent(no_hint_child_thread_id)
        .await
        .expect("no-hint child shutdown should submit");
    let _ = parent_thread
        .submit(Op::Shutdown {})
        .await
        .expect("parent shutdown should submit");
}

#[tokio::test]
async fn fork_rebases_first_live_mail_only_when_filtered() {
    check_forked_recovery(ForkRecoveryCase::FirstMail).await;
}

async fn stored_fork_source(parent: &CodexThread) -> serde_json::Value {
    parent.ensure_rollout_materialized().await;
    parent.flush_rollout().await.unwrap();
    let (items, _, _) = codex_rollout::RolloutRecorder::load_rollout_items(
        &parent.rollout_path().expect("parent rollout"),
    )
    .await
    .expect("read parent rollout");
    serde_json::to_value(items).unwrap()
}

struct RollbackFork {
    harness: AgentControlHarness,
    parent: Arc<CodexThread>,
    original: serde_json::Value,
    source: SessionSource,
}

impl RollbackFork {
    async fn new(mut records: Vec<RolloutItem>) -> Self {
        let harness = AgentControlHarness::new().await;
        let (parent_id, parent) = harness.start_thread().await;
        records.push(rollout_response_item(spawn_agent_call("fork")));
        let _ = parent
            .session
            .persist_rollout_items(&records)
            .await
            .expect("persist parent history");
        let original = stored_fork_source(&parent).await;
        let source = thread_spawn_source(
            parent_id,
            &parent.session_source,
            1,
            None,
            Some("worker".into()),
        )
        .unwrap();
        Self {
            harness,
            parent,
            original,
            source,
        }
    }

    async fn prepare(&self, config: &Config) -> CodexResult<codex_history::InitialHistory> {
        Ok(crate::agent::history::prepare_forked_history(
            &self.harness.control.runtime.upgrade().unwrap(),
            &self.source,
            &SpawnAgentOptions {
                fork_parent_spawn_call_id: Some("fork".into()),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
            config,
            MultiAgentVersion::V2,
        )
        .await?
        .initial_history)
    }

    async fn start(
        &self,
        config: Config,
        initial_history: codex_history::InitialHistory,
    ) -> Arc<CodexThread> {
        self.harness
            .manager
            .start_thread(StartThreadOptions {
                session_source: Some(self.source.clone()),
                initial_history,
                ..StartThreadOptions::new(config)
            })
            .await
            .expect("start filtered child")
            .thread
    }

    async fn finish(self) {
        assert_eq!(stored_fork_source(&self.parent).await, self.original);
        self.parent.shutdown_and_wait().await.unwrap();
    }
}

#[derive(Clone, Copy)]
enum CheckpointRollback {
    AfterReplacement,
    InReplacement,
    CommunicationRecord,
    QueuedSplit,
    QueuedCombined,
    QueuedWithoutMail,
    EarlierAnswerSplit,
}

// Merge-safety anchor: filtered forks must roll back the original occurrences, not earlier turns in the sanitized checkpoint.
#[test_case::test_case(CheckpointRollback::AfterReplacement; "mail after replacement")]
#[test_case::test_case(CheckpointRollback::InReplacement; "mail inside replacement")]
#[test_case::test_case(CheckpointRollback::CommunicationRecord; "communication record with preserved prefix")]
#[test_case::test_case(CheckpointRollback::QueuedSplit; "split cuts exclude answer after queued input")]
#[test_case::test_case(CheckpointRollback::QueuedCombined; "combined cut excludes answer after queued input")]
#[test_case::test_case(CheckpointRollback::QueuedWithoutMail; "cut without mail excludes answer after queued input")]
#[test_case::test_case(CheckpointRollback::EarlierAnswerSplit; "split cuts retain answer before queued input")]
#[tokio::test]
async fn fork_rolls_back_across_markerless_checkpoint(case: CheckpointRollback) {
    use CheckpointRollback::*;
    let communication = InterAgentCommunication::new(
        AgentPath::root(),
        AgentPath::root().join("worker").unwrap(),
        Vec::new(),
        "discarded mail".into(),
        /*trigger_turn*/ true,
    );
    let identified = |mut item: ResponseItem| {
        item.set_id(Some(ResponseItemId::new("msg")));
        // Compare the complete normalized messages, including their original content kinds.
        let ResponseItem::Message {
            role,
            internal_chat_message_metadata_passthrough,
            ..
        } = &mut item
        else {
            unreachable!()
        };
        let kind = if role == "user" {
            "user.text"
        } else {
            "unknown"
        };
        *internal_chat_message_metadata_passthrough =
            Some(InternalChatMessageMetadataPassthrough {
                content_item_kinds: Some(vec![ContentItemKind(kind.to_string())]),
                ..Default::default()
            });
        item
    };
    let first = identified(user_message("first direction"));
    let answer = identified(assistant_message(
        "prior answer",
        Some(MessagePhase::FinalAnswer),
    ));
    let second = identified(user_message("discarded direction"));
    let third = identified(user_message("new direction"));
    let exclude_answer = matches!(case, QueuedSplit | QueuedCombined | QueuedWithoutMail);
    let replacement = match case {
        QueuedSplit | QueuedCombined | QueuedWithoutMail | EarlierAnswerSplit => {
            // The queued input can be accepted before an answer that precedes it in storage.
            let orders = if exclude_answer { [0, 2, 1] } else { [0, 1, 2] };
            [first.clone(), answer.clone(), second.clone()]
                .into_iter()
                .zip(orders)
                .map(|(item, order)| codex_history::ResponseItemEnvelope {
                    item,
                    metadata: Some(codex_history::CodexHarnessMetadata {
                        user_input_order: Some(order),
                        ..Default::default()
                    }),
                })
                .collect()
        }
        AfterReplacement | InReplacement | CommunicationRecord => {
            let mut items = vec![first.clone(), answer.clone()];
            if matches!(case, InReplacement) {
                items.push(communication.to_model_input_item());
                items.push(assistant_message(
                    "discarded answer",
                    Some(MessagePhase::FinalAnswer),
                ));
            }
            items.push(second.clone());
            items.into_iter().map(Into::into).collect()
        }
    };
    let predecessor = uuid::Uuid::now_v7().to_string();
    let window_id = uuid::Uuid::now_v7().to_string();
    let mut records = vec![RolloutItem::Compacted(Box::new(CompactedItem {
        message: String::new(),
        replacement_history: Some(replacement),
        guardian_history: None,
        retained_context: None,
        mcp_resource_origins: None,
        window_number: Some(1),
        first_window_id: Some(predecessor.clone()),
        previous_window_id: Some(predecessor),
        window_id: Some(window_id.clone()),
        post_compact_recovery: None,
        compaction_response_id: None,
        latest_token_usage_record: None,
        resume_metadata: None,
    }))];
    match case {
        AfterReplacement | QueuedSplit | QueuedCombined | EarlierAnswerSplit => {
            records.push(rollout_response_item(communication.to_model_input_item()))
        }
        CommunicationRecord => records.push(RolloutItem::InterAgentCommunication(communication)),
        InReplacement | QueuedWithoutMail => {}
    }
    records.push(rollout_response_item(ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "developer".into(),
        content: vec![ContentItem::InputText {
            text: "discarded context".into(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }));
    match case {
        QueuedSplit | EarlierAnswerSplit => records.extend([fork_rollback(1), fork_rollback(1)]),
        QueuedWithoutMail => records.push(fork_rollback(1)),
        _ => records.push(fork_rollback(2)),
    }
    records.push(rollout_response_item(third.clone()));
    let fork = RollbackFork::new(records).await;
    let mut config = fork.harness.config.clone();
    config.features.enable(Feature::TokenBudget).unwrap();
    config.token_budget = Some(crate::config::TokenBudgetConfig::default());
    config.multi_agent_v2.preserve_fork_prefix = matches!(case, CommunicationRecord);
    let history = fork.prepare(&config).await.expect("prepare filtered fork");
    let items = history.get_rollout_items();
    assert!(items.iter().any(|item| matches!(item, RolloutItem::Compacted(checkpoint) if checkpoint.window_id.as_ref() == Some(&window_id) && checkpoint.post_compact_recovery.is_none())));
    assert!(!items.iter().any(|item| matches!(
        item,
        RolloutItem::PostCompactRecoveryApplied(_) | RolloutItem::InterAgentCommunication(_)
    )));
    let child = fork.start(config, history).await;
    let input = crate::session::rollout_reconstruction::project_forked_recovery_for_test(
        &child.session,
        &window_id,
    )
    .await;
    assert_eq!(
        input
            .iter()
            .filter(|item| [first.id(), answer.id(), second.id(), third.id()].contains(&item.id()))
            .collect::<Vec<_>>(),
        if exclude_answer {
            vec![&first, &third]
        } else {
            vec![&first, &answer, &third]
        }
    );
    assert!(
        !input
            .iter()
            .any(|item| matches!(item, ResponseItem::AgentMessage { .. }))
    );
    assert!(!history_contains_text(&input, "discarded"));
    if exclude_answer {
        assert!(!history_contains_text(&input, "prior answer"));
    }
    assert!(!history_contains_text(&input, "<post_compact_recovery>"));
    child.shutdown_and_wait().await.unwrap();
    fork.finish().await;
}

fn fork_rollback(num_turns: u32) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
        codex_protocol::protocol::ThreadRolledBackEvent { num_turns },
    ))
}

fn fork_turn_start(id: &str) -> TurnStartedEvent {
    TurnStartedEvent {
        turn_attribution: None,
        turn_id: id.into(),
        root_turn_id: None,
        trace_id: None,
        started_at: None,
        model_context_window: None,
        collaboration_mode_kind: ModeKind::Default,
    }
}

async fn assert_stored_fork_application(
    child: &CodexThread,
    window_id: &str,
    terminal: &ResponseItemId,
    turn: Option<&str>,
) {
    child.flush_rollout().await.unwrap();
    let (stored, _, _) = codex_rollout::RolloutRecorder::load_rollout_items(
        &child.rollout_path().expect("child rollout"),
    )
    .await
    .expect("read remapped child checkpoint");
    let child_window = stored
        .iter()
        .find_map(|item| match item {
            RolloutItem::Compacted(record) => record.window_id.as_deref(),
            _ => None,
        })
        .expect("stored child window");
    assert_ne!(child_window, window_id);
    let applied = stored
        .iter()
        .filter_map(|item| match item {
            RolloutItem::PostCompactRecoveryApplied(proof) => Some((
                proof.compaction_window_id.as_str(),
                proof.boundary_item_id.as_str(),
                proof.turn_id.as_str(),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    let expected = turn.map(|turn| (child_window, terminal.as_str(), turn));
    assert_eq!(applied.as_slice(), expected.as_slice());
}

#[derive(Clone, Copy, PartialEq)]
enum ForkRecoveryCase {
    FirstMail,
    TerminalMail,
    OnlyLiveMail,
    Applied,
    StaleBoundary,
    StaleMarker,
    EmptyReplacement,
    WrongTurn,
    RolledBack,
    MixedCheckpoint,
    MixedCheckpointApplied,
    UnsupportedPending,
    UnsupportedWithNote,
    UnsupportedApplied,
    MailRollbackPending,
    MailRollbackApplied,
    StructuredRollbackPending,
    StructuredRollbackApplied,
    SplitRollbackPending,
    SplitRollbackReapplied,
    ReverseOnlyMail,
}

#[test_case::test_case(ForkRecoveryCase::TerminalMail; "terminal mail with surviving live input")]
#[test_case::test_case(ForkRecoveryCase::OnlyLiveMail; "only live mail after historical tool batch")]
#[test_case::test_case(ForkRecoveryCase::Applied; "applied terminal mail")]
#[test_case::test_case(ForkRecoveryCase::StaleBoundary; "proof already naming future child tail")]
#[test_case::test_case(ForkRecoveryCase::StaleMarker; "marker already naming future child tail")]
#[test_case::test_case(ForkRecoveryCase::EmptyReplacement; "no retained boundary")]
#[test_case::test_case(ForkRecoveryCase::WrongTurn; "proof in wrong source turn")]
#[test_case::test_case(ForkRecoveryCase::RolledBack; "rolled back application remains pending")]
#[test_case::test_case(ForkRecoveryCase::MixedCheckpoint; "surviving checkpoint before historical pair")]
#[test_case::test_case(ForkRecoveryCase::MixedCheckpointApplied; "surviving checkpoint with applied reminder")]
#[test_case::test_case(ForkRecoveryCase::UnsupportedPending; "unsupported pending terminal")]
#[test_case::test_case(ForkRecoveryCase::UnsupportedWithNote; "unsupported projected proof with note")]
#[test_case::test_case(ForkRecoveryCase::UnsupportedApplied; "unsupported projected proof without note")]
#[test_case::test_case(ForkRecoveryCase::MailRollbackPending; "rolled back mail preserves pending checkpoint")]
#[test_case::test_case(ForkRecoveryCase::MailRollbackApplied; "rolled back mail preserves earlier application")]
#[test_case::test_case(ForkRecoveryCase::StructuredRollbackPending; "structured mail preserves pending checkpoint")]
#[test_case::test_case(ForkRecoveryCase::StructuredRollbackApplied; "structured mail preserves earlier application")]
#[test_case::test_case(ForkRecoveryCase::SplitRollbackPending; "split rollback discards earlier proof")]
#[test_case::test_case(ForkRecoveryCase::SplitRollbackReapplied; "split rollback retains only later proof")]
#[test_case::test_case(ForkRecoveryCase::ReverseOnlyMail; "reverse only mail cut preserves earlier proof")]
#[tokio::test]
async fn fork_projects_filtered_recovery(case: ForkRecoveryCase) {
    check_forked_recovery(case).await;
}

async fn check_forked_recovery(case: ForkRecoveryCase) {
    use ForkRecoveryCase::*;
    let harness = AgentControlHarness::new().await;
    let (parent_id, parent) = harness.start_thread().await;
    let mut historical = user_message("retained");
    let historical_id = ResponseItemId::new("msg");
    historical.set_id(Some(historical_id.clone()));
    let communication = InterAgentCommunication::new(
        AgentPath::root(),
        AgentPath::root().join("worker").unwrap(),
        Vec::new(),
        "parent mail".to_string(),
        /*trigger_turn*/ true,
    );
    let mut mail = communication.to_model_input_item();
    let mail_id = ResponseItemId::new("am");
    mail.set_id(Some(mail_id.clone()));
    let mut live = user_message("live");
    let live_id = ResponseItemId::new("msg");
    live.set_id(Some(live_id.clone()));
    let output_id = ResponseItemId::new("output");
    let output = ResponseItem::FunctionCallOutput {
        id: Some(output_id.clone()),
        call_id: Some("historical".into()),
        name: Some("spawn_agent".into()),
        namespace: None,
        output: FunctionCallOutputPayload::from_text("finished".into()),
        internal_chat_message_metadata_passthrough: None,
    };
    let (replacement, first_live, terminal) = match case {
        FirstMail => (vec![historical, mail, live], &mail_id, &live_id),
        TerminalMail => (vec![historical, live, mail], &live_id, &mail_id),
        MailRollbackApplied
        | MailRollbackPending
        | StructuredRollbackApplied
        | StructuredRollbackPending
        | SplitRollbackPending
        | SplitRollbackReapplied
        | ReverseOnlyMail => (vec![historical, live], &live_id, &live_id),
        MixedCheckpoint | MixedCheckpointApplied => (
            vec![
                historical,
                ResponseItem::Compaction {
                    id: Some(ResponseItemId::new("cmp")),
                    encrypted_content: "provider checkpoint".into(),
                    internal_chat_message_metadata_passthrough: None,
                },
                spawn_agent_call("historical"),
                output,
                mail,
            ],
            &mail_id,
            &mail_id,
        ),
        UnsupportedPending | UnsupportedWithNote | UnsupportedApplied => (
            vec![
                historical,
                ResponseItem::FunctionCallOutput {
                    id: Some(output_id.clone()),
                    call_id: None,
                    name: None,
                    namespace: None,
                    output: FunctionCallOutputPayload::from_text("unnamed".into()),
                    internal_chat_message_metadata_passthrough: None,
                },
                mail,
            ],
            &mail_id,
            &mail_id,
        ),
        EmptyReplacement => (vec![mail], &mail_id, &mail_id),
        _ => (
            vec![historical, spawn_agent_call("historical"), output, mail],
            &mail_id,
            &mail_id,
        ),
    };
    let predecessor = uuid::Uuid::now_v7().to_string();
    let window_id = uuid::Uuid::now_v7().to_string();
    let checkpoint = CompactedItem {
        message: String::new(),
        replacement_history: Some(replacement.into_iter().map(Into::into).collect()),
        guardian_history: None,
        retained_context: None,
        mcp_resource_origins: None,
        window_number: Some(1),
        first_window_id: Some(predecessor.clone()),
        previous_window_id: Some(predecessor),
        window_id: Some(window_id.clone()),
        post_compact_recovery: Some(codex_history::PostCompactRecoveryMarker {
            boundary_item_id: if case == StaleMarker {
                output_id.to_string()
            } else {
                terminal.to_string()
            },
            first_live_item_id: Some(first_live.clone()),
            after_replacement: false,
            handoff_preparation: if case == UnsupportedApplied {
                codex_history::HandoffPreparation::RequestFailed
            } else {
                codex_history::HandoffPreparation::Available
            },
            handoff_text: (case != UnsupportedApplied).then(|| "inherited note".into()),
        }),
        compaction_response_id: None,
        latest_token_usage_record: None,
        resume_metadata: None,
    };
    let mut records = vec![RolloutItem::Compacted(Box::new(checkpoint))];
    let started = |id: &str| RolloutItem::EventMsg(EventMsg::TurnStarted(fork_turn_start(id)));
    let mixed_checkpoint = matches!(case, MixedCheckpoint | MixedCheckpointApplied);
    let dependent_cuts = matches!(
        case,
        SplitRollbackPending | SplitRollbackReapplied | ReverseOnlyMail
    );
    let consumed = matches!(
        case,
        Applied
            | MixedCheckpointApplied
            | UnsupportedWithNote
            | UnsupportedApplied
            | MailRollbackApplied
            | StructuredRollbackApplied
            | SplitRollbackReapplied
            | ReverseOnlyMail
    );
    if consumed
        || matches!(
            case,
            StaleBoundary | WrongTurn | RolledBack | SplitRollbackPending
        )
    {
        records.push(started("consuming"));
        records.push(rollout_response_item(user_message("next turn")));
        records.push(RolloutItem::PostCompactRecoveryApplied(
            codex_history::PostCompactRecoveryAppliedItem {
                compaction_window_id: window_id.clone(),
                boundary_item_id: if case == StaleBoundary {
                    output_id.to_string()
                } else {
                    terminal.to_string()
                },
                turn_id: if case == WrongTurn {
                    "wrong"
                } else {
                    "consuming"
                }
                .into(),
                payload_kind: if case == UnsupportedApplied {
                    codex_history::PostCompactRecoveryPayloadKind::RecoveryOnly
                } else {
                    codex_history::PostCompactRecoveryPayloadKind::HandoffAndRecovery
                },
            },
        ));
        if case == RolledBack {
            records.push(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
                codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
            )));
        }
    }
    let structured = matches!(case, StructuredRollbackPending | StructuredRollbackApplied);
    let mail_rollback = structured || matches!(case, MailRollbackPending | MailRollbackApplied);
    // Merge-safety anchor: reverse replay counts turn segments while forward rollback counts inputs, even when a checkpoint needs no filtering.
    if dependent_cuts {
        if case == ReverseOnlyMail {
            records.extend([
                started("mail-only"),
                rollout_response_item(communication.to_model_input_item()),
                started("two-inputs"),
                rollout_response_item(user_message("discarded second")),
                rollout_response_item(user_message("discarded third")),
                fork_rollback(2),
            ]);
        } else {
            records.extend([
                started("non-counting"),
                rollout_response_item(assistant_message(
                    "retained answer",
                    Some(MessagePhase::FinalAnswer),
                )),
                started("user-and-mail"),
                rollout_response_item(user_message("discarded second")),
                rollout_response_item(communication.to_response_input_item().into()),
                fork_rollback(1),
                fork_rollback(1),
            ]);
        }
        records.extend([
            started("after-rollback"),
            rollout_response_item(user_message("surviving direction")),
        ]);
        if case == SplitRollbackReapplied {
            records.push(RolloutItem::PostCompactRecoveryApplied(
                codex_history::PostCompactRecoveryAppliedItem {
                    compaction_window_id: window_id.clone(),
                    boundary_item_id: terminal.to_string(),
                    turn_id: "after-rollback".into(),
                    payload_kind: codex_history::PostCompactRecoveryPayloadKind::HandoffAndRecovery,
                },
            ));
        }
    }
    if mail_rollback {
        records.push(started("discarded-mail"));
        records.push(rollout_response_item(if structured {
            communication.to_response_input_item().into()
        } else {
            communication.to_model_input_item()
        }));
        if !consumed {
            records.push(RolloutItem::PostCompactRecoveryApplied(
                codex_history::PostCompactRecoveryAppliedItem {
                    compaction_window_id: window_id.clone(),
                    boundary_item_id: terminal.to_string(),
                    turn_id: "discarded-mail".into(),
                    payload_kind: codex_history::PostCompactRecoveryPayloadKind::HandoffAndRecovery,
                },
            ));
        }
        records.push(rollout_response_item(assistant_message(
            "discarded answer",
            Some(MessagePhase::FinalAnswer),
        )));
        records.push(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(
            codex_protocol::protocol::ThreadRolledBackEvent { num_turns: 1 },
        )));
        records.push(started("after-rollback"));
        records.push(rollout_response_item(user_message("surviving direction")));
    }
    records.push(rollout_response_item(spawn_agent_call("fork")));
    let _ = parent
        .session
        .persist_rollout_items(&records)
        .await
        .expect("persist parent checkpoint");
    let original = if structured || dependent_cuts {
        Some(stored_fork_source(&parent).await)
    } else {
        None
    };
    let state = harness.control.runtime.upgrade().unwrap();
    let source = thread_spawn_source(
        parent_id,
        &parent.session_source,
        1,
        None,
        Some("worker".to_string()),
    )
    .unwrap();
    let options = SpawnAgentOptions {
        fork_parent_spawn_call_id: Some("fork".to_string()),
        fork_mode: Some(SpawnAgentForkMode::FullHistory),
        ..Default::default()
    };
    let mut config = harness.config.clone();
    config.features.enable(Feature::TokenBudget).unwrap();
    config.token_budget = Some(crate::config::TokenBudgetConfig::default());
    for preserve in [false, true] {
        if preserve && dependent_cuts {
            continue;
        }
        config.multi_agent_v2.preserve_fork_prefix = preserve;
        let prepared = crate::agent::history::prepare_forked_history(
            &state,
            &source,
            &options,
            &config,
            MultiAgentVersion::V2,
        )
        .await;
        let failure = match case {
            StaleBoundary | StaleMarker => Some("boundary_mismatch"),
            WrongTurn => Some("malformed_application_proof"),
            EmptyReplacement if !preserve => Some("malformed_marker"),
            UnsupportedPending | UnsupportedWithNote | UnsupportedApplied if !preserve => {
                Some("boundary_mismatch")
            }
            _ => None,
        };
        if let Some(failure) = failure {
            let Err(error) = prepared else {
                panic!("invalid source proof accepted")
            };
            assert!(error.to_string().contains(failure), "{error}");
            continue;
        }
        let prepared = prepared.expect("prepare child history");
        let codex_history::InitialHistory::Forked(items) = prepared.initial_history else {
            panic!("expected forked history");
        };
        let copied = items
            .iter()
            .find_map(|item| match item {
                RolloutItem::Compacted(checkpoint) => Some(checkpoint),
                _ => None,
            })
            .expect("copied checkpoint");
        let marker = copied.post_compact_recovery.as_ref().unwrap();
        let (expected_live, expected_terminal, cut) = if mail_rollback || dependent_cuts {
            (Some(&live_id), &live_id, 1)
        } else if mixed_checkpoint {
            (
                preserve.then_some(&mail_id),
                if preserve { &mail_id } else { &output_id },
                1,
            )
        } else if preserve {
            let cut = match case {
                FirstMail | TerminalMail => 1,
                UnsupportedPending | UnsupportedWithNote | UnsupportedApplied => 2,
                EmptyReplacement => 0,
                _ => 3,
            };
            (Some(first_live), terminal, cut)
        } else if matches!(case, FirstMail | TerminalMail) {
            (Some(&live_id), &live_id, 1)
        } else {
            (None, &output_id, 3)
        };
        assert_eq!(marker.first_live_item_id.as_ref(), expected_live);
        assert_eq!(
            marker.after_replacement,
            expected_live.is_none() && !mixed_checkpoint
        );
        assert_eq!(marker.boundary_item_id, expected_terminal.to_string());
        assert_eq!(copied.window_id.as_ref(), Some(&window_id));
        let proofs = items
            .iter()
            .filter_map(|item| match item {
                RolloutItem::PostCompactRecoveryApplied(proof) => Some(proof),
                _ => None,
            })
            .collect::<Vec<_>>();
        let application_turn = if case == SplitRollbackReapplied {
            "after-rollback"
        } else {
            "consuming"
        };
        if consumed {
            assert_eq!(proofs.len(), 1);
            assert_eq!(proofs[0].boundary_item_id, expected_terminal.to_string());
            assert_eq!(proofs[0].turn_id, application_turn);
            assert_eq!(
                proofs[0].payload_kind,
                if case == UnsupportedApplied {
                    codex_history::PostCompactRecoveryPayloadKind::RecoveryOnly
                } else {
                    codex_history::PostCompactRecoveryPayloadKind::HandoffAndRecovery
                }
            );
        } else if !preserve
            || !matches!(
                case,
                RolledBack | MailRollbackPending | StructuredRollbackPending
            )
        {
            assert!(proofs.is_empty());
        } else {
            assert_eq!(proofs.len(), 1);
        }
        let child = harness
            .manager
            .start_thread(StartThreadOptions {
                session_source: Some(source.clone()),
                initial_history: codex_history::InitialHistory::Forked(items),
                ..StartThreadOptions::new(config.clone())
            })
            .await
            .expect("start child from filtered checkpoint")
            .thread;
        let input = crate::session::rollout_reconstruction::project_forked_recovery_for_test(
            &child.session,
            &window_id,
        )
        .await;
        if dependent_cuts {
            assert_stored_fork_application(
                &child,
                &window_id,
                &live_id,
                consumed.then_some(application_turn),
            )
            .await;
            assert_eq!(
                history_contains_text(&input, "<post_compact_recovery>"),
                !consumed
            );
            assert!(history_contains_text(&input, "next turn"));
            assert!(!history_contains_text(&input, "discarded"));
            assert_eq!(
                history_contains_text(&input, "retained answer"),
                case != ReverseOnlyMail
            );
        }
        child.shutdown_and_wait().await.unwrap();
        if case == UnsupportedApplied {
            assert!(!history_contains_text(&input, "<post_compact_recovery>"));
            continue;
        }
        let note = cut + usize::from(!consumed);
        if !consumed {
            assert!(
                matches!(&input[cut], ResponseItem::Message {role, content, ..} if role == "developer" && matches!(content.as_slice(), [ContentItem::InputText {text}] if text.contains("<post_compact_recovery>") && text.contains(expected_terminal.as_str())))
            );
        }
        assert!(
            matches!(&input[note], ResponseItem::Message {role, content, ..} if role == "user" && matches!(content.as_slice(), [ContentItem::InputText {text}] if text.contains("inherited note")))
        );
        assert_eq!(
            input.iter().any(|item| item.id() == Some(&mail_id)),
            preserve && !mail_rollback
        );
        if mail_rollback || dependent_cuts {
            assert_eq!(input[0].id(), Some(&historical_id));
            assert!(!history_contains_text(&input, "parent mail"));
            assert!(
                !input
                    .iter()
                    .any(|item| matches!(item, ResponseItem::AgentMessage { .. }))
            );
            assert!(history_contains_text(&input, "surviving direction"));
            assert!(!history_contains_text(&input, "discarded answer"));
            if mail_rollback {
                assert_eq!(history_contains_text(&input, "next turn"), consumed);
            }
        }
        if mixed_checkpoint {
            assert!(!input.iter().any(|item| item.id() == Some(&historical_id)));
            assert!(matches!(input[0], ResponseItem::Compaction { .. }));
            assert!(matches!(input[note + 1], ResponseItem::FunctionCall { .. }));
            assert_eq!(input[note + 2].id(), Some(&output_id));
        } else if let Some(expected_live) = expected_live {
            assert_eq!(input[note + 1].id(), Some(expected_live));
        } else {
            assert_eq!(input[cut - 1].id(), Some(&output_id));
        }
    }
    if let Some(original) = original {
        assert_eq!(stored_fork_source(&parent).await, original);
    }
    parent.submit(Op::Shutdown {}).await.unwrap();
}

#[test_case::test_case(true, false; "marked catalog hints filtered fork")]
#[test_case::test_case(false, false; "unmarked bundled hints filtered fork")]
#[test_case::test_case(true, true; "marked catalog hints preserved prefix")]
#[test_case::test_case(false, true; "unmarked bundled hints preserved prefix")]
#[tokio::test]
async fn spawn_agent_fork_strips_parent_usage_hints_from_compacted_history(
    marked: bool,
    preserve_fork_prefix: bool,
) {
    let harness = AgentControlHarness::new().await;
    let mut parent_config = harness.config.clone();
    let _ = parent_config.features.enable(Feature::MultiAgentV2);
    parent_config.developer_instructions = Some("Parent developer instructions.".to_string());
    parent_config.multi_agent_v2.root_agent_usage_hint_text =
        Some("Parent root guidance.".to_string());
    parent_config.multi_agent_v2.subagent_usage_hint_text =
        Some("Parent subagent guidance.".to_string());
    let mut child_config = harness.config.clone();
    child_config.multi_agent_v2.preserve_fork_prefix = false;
    let _ = child_config.features.enable(Feature::MultiAgentV2);
    child_config.developer_instructions = Some("Child developer instructions.".to_string());
    child_config.multi_agent_v2.subagent_developer_instructions =
        Some("Child developer instructions.".to_string());
    child_config.multi_agent_v2.root_agent_usage_hint_text =
        Some("Child root guidance.".to_string());
    child_config.multi_agent_v2.subagent_usage_hint_text =
        Some("Child subagent guidance.".to_string());
    let new_thread = harness
        .manager
        .start_thread(StartThreadOptions::new(parent_config))
        .await
        .expect("start parent thread");
    let parent_thread_id = new_thread.thread_id;
    let parent_thread = new_thread.thread;
    let turn_context = parent_thread.session.new_default_turn().await;
    let parent_spawn_call_id = "spawn-call-compacted-usage-hints".to_string();
    child_config.multi_agent_v2.preserve_fork_prefix = preserve_fork_prefix;
    let historical_role = MultiAgentRoleInstructions::from_agent_usage_hint_instructions(
        AgentUsageHintInstructions {
            text: "Catalog parent root guidance.".to_string(),
            marked,
        },
    );
    let parent_task = InterAgentCommunication::new(
        AgentPath::root(),
        AgentPath::root().join("worker").expect("valid worker path"),
        Vec::new(),
        "compacted parent delegated task".to_string(),
        /*trigger_turn*/ true,
    );
    let tool_declarations = ResponseItem::AdditionalTools {
        id: None,
        role: "developer".to_string(),
        tools: Arc::from([serde_json::json!({"type": "function", "name": "compacted_tool"})]),
    };
    let tools_update = ContextualUserFragment::into(IncrementalToolsHint(
        codex_prompts::ResolvedIncrementalToolMessages::default().tool_update_hint,
    ));
    let withdrawal =
        ContextualUserFragment::into(RemovedTools::exec(vec!["Tool: tools.retired".to_string()]));
    let replacement_history = vec![
        tools_update.clone(),
        tool_declarations.clone(),
        withdrawal.clone(),
        ContextualUserFragment::into(crate::context::GuardianApprovedAction::new("parent-private-release".to_owned())),
        ResponseItem::Message {
            status: None,
            encrypted_content: None,
            id: None,
            role: "user".to_string(),
            content: vec![ContentItem::InputText {
                text: "compacted parent summary".to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        },
        ContextualUserFragment::into(historical_role),
        ContextualUserFragment::into(MultiAgentRoleInstructions::unmarked(
            "Parent root guidance.",
        )),
        parent_task.to_model_input_item(),
        ResponseItem::Message {
            status: None,
            encrypted_content: None,
            id: None,
            role: "developer".to_string(),
            content: vec![ContentItem::InputText {
                text: "Previous parent root guidance.".to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: Some(
                InternalChatMessageMetadataPassthrough {
                    content_item_kinds: Some(vec![ContentItemKind("multi_agent.usage_hint".to_string())]),
                    ..Default::default()
                },
            ),
        },
        ResponseItem::Message {
            status: None,
            encrypted_content: None,
            id: None,
            role: "developer".to_string(),
            content: vec![
                ContentItem::InputText {
                    text: "Compacted context before.\nParent developer instructions.\nCompacted context after."
                        .to_string(),
                },
                ContentItem::InputText {
                    text: "<multi_agent_mode>Proactive multi-agent delegation is active.</multi_agent_mode>"
                        .to_string(),
                },
                ContentItem::InputText {
                    text: "Preserved compacted developer context.".to_string(),
                },
            ],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        },
    ];
    let answer_event: codex_history::RetainedContextEvent = serde_json::from_value(serde_json::json!({
        "type": "verified_answer", "turn_id": "parent-answer-turn", "call_id": "parent-answer-call",
        "questions": [{"question": "Parent-local action?", "answer": "Parent only."}]
    })).expect("verified answer fixture");
    let delivery = codex_history::ResponseItemEnvelope {
        item: serde_json::from_value(serde_json::json!({
            "type": "function_call_output", "id": "parent-delivery",
            "name": "send_message_to_thread", "output": "Parent delivery"
        }))
        .unwrap(),
        metadata: Some(codex_history::CodexHarnessMetadata {
            user_input_order: Some(7),
            sender_user_messages: Some(Box::new(codex_history::SenderUserMessages {
                receiver_turn_id: "parent-turn".to_owned(),
                receiver_message_id: "parent-delivery".to_owned(),
                text: "Parent-only sender context".to_owned(),
            })),
            ..Default::default()
        }),
    };
    let mut retained_context = codex_history::RetainedContext::default();
    retained_context.record(&answer_event);
    retained_context.record_sender_user_messages(delivery.metadata.as_ref().unwrap());
    let _ = parent_thread
        .session
        .persist_rollout_items(&[
            RolloutItem::Compacted(Box::new(CompactedItem {
                message: String::new(),
                replacement_history: Some(
                    replacement_history
                        .into_iter()
                        .map(Into::into)
                        .chain([delivery.clone()])
                        .collect(),
                ),
                retained_context: Some(retained_context),
                guardian_history: Some(codex_history::GuardianHistoryCheckpoint(vec![
                    user_message("Parent-local approval must not be inherited.").into(),
                ])),
                mcp_resource_origins: None,
                window_number: None,
                first_window_id: None,
                previous_window_id: None,
                window_id: None,
                post_compact_recovery: None,
                compaction_response_id: None,
                latest_token_usage_record: None,
                resume_metadata: None,
            })),
            RolloutItem::RetainedContext(answer_event),
            RolloutItem::ResponseItem(delivery),
            RolloutItem::TurnContext(turn_context.to_turn_context_item()),
            rollout_response_item(spawn_agent_call(&parent_spawn_call_id)),
        ])
        .await;
    parent_thread
        .session
        .ensure_rollout_materialized(PersistContext::Standard)
        .await;
    parent_thread
        .session
        .flush_rollout()
        .await
        .expect("parent rollout should flush");

    let child_thread_id = harness
        .control
        .spawn_agent_with_metadata(
            child_config,
            text_input("child task"),
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            }),
            SpawnAgentOptions {
                fork_parent_spawn_call_id: Some(parent_spawn_call_id),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await
        .expect("forked spawn should sanitize compacted usage hints")
        .thread_id;

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    let history = child_thread.session.clone_history().await;
    let inherited_delivery_order = history
        .annotated_items()
        .iter()
        .find(|item| {
            matches!(&item.item, ResponseItem::FunctionCallOutput { id: Some(id), .. } if id.as_str() == "parent-delivery")
        })
        .and_then(|item| item.metadata.as_ref())
        .and_then(|metadata| metadata.user_input_order);
    assert_eq!(
        inherited_delivery_order, None,
        "forked tool output must not retain its parent's user-input order"
    );
    assert_eq!(
        strip_response_item_ids(
            &history
                .raw_items()
                .filter(|item| {
                    matches!(item, ResponseItem::AdditionalTools { .. })
                        || matches!(item, ResponseItem::Message {
                            internal_chat_message_metadata_passthrough: Some(metadata), ..
                        } if metadata.content_item_kinds.as_ref().is_some_and(|kinds| {
                            kinds.iter().any(|kind| matches!(kind.as_str(), IncrementalToolsHint::KIND | RemovedTools::KIND))
                        }))
                })
                .cloned()
                .collect::<Vec<_>>()
        ),
        vec![tools_update, tool_declarations, withdrawal],
        "full-history forks must retain tool update notices with declarations embedded in compaction checkpoints"
    );
    assert!(
        !history_contains_text(
            history.conversation_history_snapshot().review_items(),
            "Parent-local approval must not be inherited.",
        ),
        "a subagent must not inherit its parent review checkpoint",
    );
    assert_eq!(
        history_contains_text(history.raw_items(), "parent-private-release"),
        preserve_fork_prefix,
        "only native prefix retention preserves parent approval as inherited model context",
    );
    assert!(
        !history_contains_text(
            history.conversation_history_snapshot().review_items(),
            "parent-private-release",
        ),
        "inherited parent approval must not enter the child's review history",
    );
    let mut inherited_context = codex_history::RetainedContext::default();
    inherited_context.reserve_order();
    assert_eq!(history.retained_context(), &inherited_context);
    assert!(
        history_contains_text(history.raw_items(), "compacted parent summary"),
        "forked child history should retain compacted non-hint content"
    );
    assert!(
        !history_contains_text(history.raw_items(), "Catalog parent root guidance."),
        "forked child history should strip the resolved parent hint from compacted replacement history"
    );
    assert!(
        !history_contains_text(history.raw_items(), "Child subagent guidance."),
        "full-history forked child should not append a child hint after compacted-history sanitization"
    );
    assert_eq!(
        history
            .raw_items()
            .any(|item| matches!(item, ResponseItem::AgentMessage { .. })),
        preserve_fork_prefix,
        "only native prefix retention preserves historical parent agent messages"
    );
    assert!(
        !history_contains_text(
            history.raw_items(),
            "You are now a newly spawned child agent."
        ),
        "captured full-history identity must not acquire a generic child hint layer"
    );
    assert!(
        history_contains_text(history.raw_items(), "Parent root guidance."),
        "full-history forked child should retain the parent hint from compacted replacement history"
    );
    assert!(
        !history_contains_text(history.raw_items(), "Previous parent root guidance."),
        "forked child history should strip stale parent hints from compacted replacement history"
    );
    assert_eq!(
        history_contains_text(
            history.raw_items(),
            "Proactive multi-agent delegation is active."
        ),
        preserve_fork_prefix,
        "only native prefix retention preserves inherited policy fragments in compacted messages"
    );
    assert!(
        history_contains_text(history.raw_items(), "Parent developer instructions."),
        "full-history forked child should retain parent instructions in compacted replacement history"
    );
    assert!(
        history_contains_text(
            history.raw_items(),
            "Compacted context before.\nParent developer instructions.\nCompacted context after."
        ),
        "full-history forked child should retain compacted parent instructions without removing surrounding context"
    );
    assert!(
        history_contains_text(
            history.raw_items(),
            "Preserved compacted developer context."
        ),
        "forked child history should preserve unrelated compacted developer fragments"
    );

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should submit");
    let _ = parent_thread
        .submit(Op::Shutdown {})
        .await
        .expect("parent shutdown should submit");
}

/// Full-history forks preserve effective compacted context without restoring discarded parent
/// instructions.
#[tokio::test]
async fn spawn_agent_full_fork_does_not_restore_parent_instructions_after_compaction_discards_parent_fragment()
 {
    let harness = AgentControlHarness::new().await;
    let mut parent_config = harness.config.clone();
    let _ = parent_config.features.enable(Feature::MultiAgentV2);
    parent_config.developer_instructions = Some("Parent developer instructions.".to_string());
    let mut child_config = parent_config.clone();
    child_config.developer_instructions = Some("Child developer instructions.".to_string());
    child_config.multi_agent_v2.subagent_developer_instructions =
        Some("Child developer instructions.".to_string());

    let new_thread = harness
        .manager
        .start_thread(StartThreadOptions::new(parent_config))
        .await
        .expect("start parent thread");
    let parent_thread_id = new_thread.thread_id;
    let parent_thread = new_thread.thread;
    let turn_context = parent_thread.session.new_default_turn().await;
    let parent_spawn_call_id = "spawn-call-compacted-stale-instructions".to_string();
    let replacement_history = vec![
        ResponseItem::Message {
            status: None,
            encrypted_content: None,
            id: None,
            role: "user".to_string(),
            content: vec![ContentItem::InputText {
                text: "compacted parent summary".to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::Message {
            status: None,
            encrypted_content: None,
            id: None,
            role: "developer".to_string(),
            content: vec![ContentItem::InputText {
                text: "Preserved compacted developer context.".to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        },
    ];

    // Preserve the parent's live baseline while its durable checkpoint omits the
    // developer fragment that appeared in obsolete pre-compaction history.
    parent_thread
        .session
        .replace_history(
            replacement_history.clone(),
            Some(turn_context.to_turn_context_item()),
        )
        .await;
    let _ = parent_thread
        .session
        .persist_rollout_items(&[
            rollout_response_item(ResponseItem::Message {
                status: None,
                encrypted_content: None,
                id: None,
                role: "developer".to_string(),
                content: vec![ContentItem::InputText {
                    text: "Parent developer instructions.".to_string(),
                }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            }),
            RolloutItem::Compacted(Box::new(CompactedItem {
                message: String::new(),
                replacement_history: Some(
                    replacement_history.into_iter().map(Into::into).collect(),
                ),
                retained_context: None,
                guardian_history: None,
                mcp_resource_origins: None,
                window_number: None,
                first_window_id: None,
                previous_window_id: None,
                window_id: None,
                post_compact_recovery: None,
                compaction_response_id: None,
                latest_token_usage_record: None,
                resume_metadata: None,
            })),
            RolloutItem::TurnContext(turn_context.to_turn_context_item()),
            rollout_response_item(spawn_agent_call(&parent_spawn_call_id)),
        ])
        .await;
    parent_thread
        .session
        .ensure_rollout_materialized(PersistContext::Standard)
        .await;
    parent_thread
        .session
        .flush_rollout()
        .await
        .expect("parent rollout should flush");

    let child_thread_id = harness
        .control
        .spawn_agent_with_metadata(
            child_config,
            text_input("child task"),
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            }),
            SpawnAgentOptions {
                fork_parent_spawn_call_id: Some(parent_spawn_call_id),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await
        .expect("forked spawn should preserve effective compacted context")
        .thread_id;
    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    let history = child_thread.session.clone_history().await;
    assert!(
        history_contains_text(
            history.raw_items(),
            "Preserved compacted developer context."
        ),
        "full-history fork should preserve unrelated compacted developer fragments"
    );
    assert!(
        !history_contains_text(history.raw_items(), "Parent developer instructions."),
        "full-history fork should not restore parent instructions absent from effective compacted history"
    );
    assert!(
        !history_contains_text(history.raw_items(), "Child developer instructions."),
        "full-history fork should not append child instructions absent from effective compacted history"
    );

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should submit");
    let _ = parent_thread
        .submit(Op::Shutdown {})
        .await
        .expect("parent shutdown should submit");
}

/// A legacy compaction clears the child's baseline, so its first turn must
/// rebuild configured developer instructions exactly once.
#[test_case::test_case(false; "filtered fork")]
#[test_case::test_case(true; "preserve prefix fallback")]
#[tokio::test]
async fn spawn_agent_full_fork_legacy_compaction_rebuilds_child_instructions_once(
    preserve_fork_prefix: bool,
) {
    let managed_policy = "Managed policy for every agent.";
    let current_managed_fragment = format!(
        "<managed_developer_instructions>\n{managed_policy}\n</managed_developer_instructions>"
    );
    let stale_managed_fragment =
        "<managed_developer_instructions>\nOld managed policy.\n</managed_developer_instructions>";
    for (case, parent_developer_instructions) in [
        ("without parent instructions", None),
        (
            "with parent instructions",
            Some("Parent developer instructions."),
        ),
    ] {
        let mut harness = AgentControlHarness::new().await;
        let mut parent_config = harness.config.clone();
        let _ = parent_config.features.enable(Feature::MultiAgentV2);
        let _ = parent_config.features.enable(Feature::IncrementalTools);
        let mut model = model_info_from_slug("gpt-5.5");
        model.use_responses_lite = true;
        parent_config.model_catalog = Some(ModelsResponse {
            models: vec![model],
        });
        parent_config.base_instructions = Some("Current model instructions.".to_string());
        parent_config.developer_instructions = parent_developer_instructions.map(str::to_string);
        let mut requirements = parent_config.config_layer_stack.requirements().clone();
        requirements.additional_developer_instructions = Some(codex_config::Sourced::new(
            managed_policy.to_string(),
            codex_config::RequirementSource::Unknown,
        ));
        let mut requirements_toml = parent_config.config_layer_stack.requirements_toml().clone();
        requirements_toml.additional_developer_instructions = Some(managed_policy.to_string());
        parent_config.config_layer_stack = codex_config::ConfigLayerStack::new(
            parent_config
                .config_layer_stack
                .all_layers_low_to_high()
                .cloned()
                .collect(),
            requirements,
            requirements_toml,
        )
        .expect("managed requirements stack");
        let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("dummy"));
        harness.manager = ThreadManager::new(
            &parent_config,
            crate::build_startup_models(
                &parent_config,
                auth_manager.clone(),
                uuid::Uuid::new_v4().to_string(),
                Arc::new(ModelCatalogSettings::disk(
                    parent_config.codex_home.to_path_buf(),
                )),
            ),
            crate::CodexAppsToolsCache::default(),
            SessionSource::Exec,
            Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
            empty_extension_registry(),
            Arc::new(crate::test_support::EmptyUserInstructionsProvider),
            /*analytics_events_client*/ None,
            crate::thread_manager::passthrough_image_store(),
            crate::ThreadStoreBuilder::from_config(&parent_config, harness.state_db.clone())
                .build(),
            crate::thread_manager::local_agent_graph_store_from_state_db(harness.state_db.as_ref()),
            /*attestation_provider*/ None,
            /*external_time_provider*/ None,
        );
        harness.control = harness.manager.agent_control();
        let mut child_config = parent_config.clone();
        child_config.multi_agent_v2.preserve_fork_prefix = preserve_fork_prefix;
        child_config.developer_instructions = Some("Child developer instructions.".to_string());
        child_config.multi_agent_v2.subagent_developer_instructions =
            Some("Child developer instructions.".to_string());

        let new_thread = harness
            .manager
            .start_thread(StartThreadOptions::new(parent_config))
            .await
            .expect("start parent thread");
        let parent_thread_id = new_thread.thread_id;
        let parent_thread = new_thread.thread;
        let turn_context = parent_thread.session.new_default_turn().await;
        let parent_spawn_call_id = match parent_developer_instructions {
            Some(_) => "spawn-call-legacy-compact-with-parent",
            None => "spawn-call-legacy-compact-without-parent",
        };
        let parent_user_message = ResponseItem::Message {
            status: None,
            encrypted_content: None,
            id: None,
            role: "user".to_string(),
            content: vec![ContentItem::InputText {
                text: "parent task before legacy compaction".to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        };

        // A live parent can reestablish its baseline after resuming a rollout
        // whose older compaction record cannot restore that baseline to a child.
        parent_thread
            .session
            .replace_history(
                vec![parent_user_message.clone()],
                Some(turn_context.to_turn_context_item()),
            )
            .await;
        let mut rollout_items = vec![
            rollout_response_item(parent_user_message),
            RolloutItem::Compacted(Box::new(CompactedItem {
                message: "legacy compacted summary".to_string(),
                replacement_history: None,
                retained_context: None,
                guardian_history: None,
                mcp_resource_origins: None,
                window_number: None,
                first_window_id: None,
                previous_window_id: None,
                window_id: None,
                post_compact_recovery: None,
                compaction_response_id: None,
                latest_token_usage_record: None,
                resume_metadata: Some(codex_history::CompactionResumeMetadata {
                    dynamic_tools: None,
                    multi_agent_version: Some(MultiAgentVersion::V2),
                    last_started_turn_id: None,
                    turn_attribution: None,
                    previous_turn_settings: Some(codex_history::PreviousTurnSettings {
                        model: "parent-model".into(),
                        comp_hash: None,
                        cyber_access_program: None,
                        realtime_active: None,
                    }),
                }),
            })),
        ];
        if let Some(instructions) = parent_developer_instructions {
            rollout_items.push(rollout_response_item(ResponseItem::Message {
                status: None,
                encrypted_content: None,
                id: None,
                role: "developer".to_string(),
                content: vec![ContentItem::InputText {
                    text: instructions.to_string(),
                }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            }));
        }
        rollout_items.push(rollout_response_item(ResponseItem::Message {
            status: None,
            encrypted_content: None,
            id: None,
            role: "developer".to_string(),
            content: vec![ContentItem::InputText {
                text: stale_managed_fragment.to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        }));
        rollout_items.extend([
            rollout_response_item(ContextualUserFragment::into(BaseInstructionsFragment(
                "Original model instructions.".to_string(),
            ))),
            rollout_response_item(ContextualUserFragment::into(ModelInstructions {
                model: None,
                instructions: Some("Updated model instructions.".to_string()),
            })),
        ]);
        rollout_items.push(rollout_response_item(ContextualUserFragment::into(
            IncrementalToolsHint(
                codex_prompts::ResolvedIncrementalToolMessages::default().tool_update_hint,
            ),
        )));
        rollout_items.push(rollout_response_item(ContextualUserFragment::into(
            RemovedTools::exec(vec!["Tool: tools.retired".to_string()]),
        )));
        rollout_items.push(rollout_response_item(ResponseItem::AdditionalTools {
            id: None,
            role: "developer".to_string(),
            tools: Arc::from([serde_json::json!({"type": "function", "name": "parent_tool"})]),
        }));
        rollout_items.push(RolloutItem::TurnContext(
            turn_context.to_turn_context_item(),
        ));
        rollout_items.push(rollout_response_item(spawn_agent_call(
            parent_spawn_call_id,
        )));
        let _ = parent_thread
            .session
            .persist_rollout_items(&rollout_items)
            .await;
        parent_thread
            .session
            .ensure_rollout_materialized(PersistContext::Standard)
            .await;
        parent_thread
            .session
            .flush_rollout()
            .await
            .expect("parent rollout should flush");

        let child_thread_id = harness
            .control
            .spawn_agent_with_metadata(
                child_config,
                text_input("child task"),
                SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                    parent_thread_id,
                    depth: 1,
                    agent_path: None,
                    agent_nickname: None,
                    agent_role: None,
                }),
                SpawnAgentOptions {
                    fork_parent_spawn_call_id: Some(parent_spawn_call_id.to_string()),
                    fork_mode: Some(SpawnAgentForkMode::FullHistory),
                    ..Default::default()
                },
            )
            .await
            .expect("forked spawn should preserve legacy compacted history")
            .thread_id;
        let child_thread = harness
            .manager
            .get_thread(child_thread_id)
            .await
            .expect("child thread should be registered");
        child_thread
            .flush_rollout()
            .await
            .expect("flush child checkpoint");
        let (items, _, _) = codex_rollout::RolloutRecorder::load_rollout_items(
            &child_thread.rollout_path().expect("child rollout"),
        )
        .await
        .expect("read child checkpoint");
        assert_eq!(
            items
                .iter()
                .filter_map(|item| match item {
                    RolloutItem::ResponseItem(envelope)
                        if matches!(&envelope.item, ResponseItem::Message {
                            internal_chat_message_metadata_passthrough: Some(metadata), ..
                        } if metadata.content_item_kinds.as_ref().is_some_and(|kinds| {
                            kinds.iter().any(|kind| matches!(kind.as_str(), IncrementalToolsHint::KIND | RemovedTools::KIND))
                        })) =>
                        Some(envelope.item.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            Vec::<ResponseItem>::new(),
            "{case}: a legacy compaction fork must drop notices for tool declarations it rebuilds"
        );
        let inherited_state = items.into_iter().find_map(|item| match item {
            RolloutItem::Compacted(item) => item.resume_metadata,
            _ => None,
        });
        assert_eq!(
            inherited_state,
            Some(codex_history::CompactionResumeMetadata {
                dynamic_tools: None,
                multi_agent_version: Some(MultiAgentVersion::V2),
                last_started_turn_id: None,
                turn_attribution: None,
                previous_turn_settings: None,
            })
        );
        while child_thread
            .session
            .reference_context_item()
            .await
            .is_none()
        {
            tokio::task::yield_now().await;
        }
        let history = child_thread.session.clone_history().await;
        let mut instruction_count = 0;
        let mut managed_instructions = Vec::new();
        let mut model_instructions = Vec::new();
        for item in history.raw_items() {
            if let Some(base) = BaseInstructionsFragment::text_from_item(item) {
                model_instructions.push(base);
            }
            let ResponseItem::Message { role, content, .. } = item else {
                continue;
            };
            if role != "developer" {
                continue;
            }
            for content_item in content {
                if let ContentItem::InputText { text } = content_item {
                    instruction_count += usize::from(text == "Child developer instructions.");
                    if ModelInstructions::matches_text(text) {
                        model_instructions.push(text.as_str());
                    }
                    if ManagedDeveloperInstructions::matches_text(text) {
                        managed_instructions.push(text.as_str());
                    }
                }
            }
        }
        assert_eq!(
            (instruction_count, managed_instructions, model_instructions),
            (
                1,
                vec![current_managed_fragment.as_str()],
                vec!["Current model instructions."],
            ),
            "{case}: canonical context reconstruction must keep only the current child, managed, and model instructions"
        );

        let _ = harness
            .control
            .shutdown_live_agent(child_thread_id)
            .await
            .expect("child shutdown should submit");
        let _ = parent_thread
            .submit(Op::Shutdown {})
            .await
            .expect("parent shutdown should submit");
    }
}

#[test_case::test_case(false; "complete")]
#[test_case::test_case(true; "error_reason")]
#[tokio::test]
async fn resume_and_cold_fork_restore_mcp_attribution_in_constructed_requests(
    record_invalid_source: bool,
) {
    let harness = AgentControlHarness::new().await;
    let source = harness
        .manager
        .start_thread(StartThreadOptions::new(harness.config.clone()))
        .await
        .expect("start source");
    let source_thread_id = source.thread_id;
    let source_thread = source.thread;
    let turn_context = source_thread.session.new_default_turn().await;
    source_thread
        .session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[user_message("source turn")],
        )
        .await;
    let source = McpAttributionSource {
        connector_id: None,
        plugin_id: Some("messages@openai-bundled".to_string()),
        server_name: "messages".to_string(),
        tool_name: "search".to_string(),
        first_turn_id: turn_context.sub_id.clone(),
    };
    source_thread
        .session
        .services
        .executed_tool_calls
        .record_mcp_source(source.clone());
    if record_invalid_source {
        source_thread
            .session
            .services
            .executed_tool_calls
            .record_mcp_source(McpAttributionSource {
                tool_name: String::new(),
                ..source.clone()
            });
    }
    source_thread
        .session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[assistant_message("source result", /*phase*/ None)],
        )
        .await;
    source_thread.ensure_rollout_materialized().await;
    source_thread
        .flush_rollout()
        .await
        .expect("flush source rollout");
    let rollout_path = source_thread.rollout_path().expect("source rollout path");
    source_thread
        .shutdown_and_wait()
        .await
        .expect("shutdown source thread");
    assert!(
        harness
            .manager
            .remove_thread(&source_thread_id)
            .await
            .is_some()
    );
    drop(source_thread);

    let history = codex_rollout::RolloutRecorder::get_rollout_history(&rollout_path)
        .await
        .expect("read source history");
    let forked = harness
        .manager
        .fork_thread_from_history(
            ForkSnapshot::Interrupted,
            StartThreadOptions::new(harness.config.clone()),
            history.clone(),
        )
        .await
        .expect("fork unloaded source thread");
    let resumed = harness
        .manager
        .resume_thread_with_history(
            harness.config.clone(),
            history,
            AuthManager::from_auth_for_testing(CodexAuth::from_api_key("dummy")),
            /*parent_trace*/ None,
            ClientMcpExtensions::default(),
        )
        .await
        .expect("resume source thread");
    let expected = McpAttribution {
        status: if record_invalid_source {
            McpAttributionStatus::AttributionError
        } else {
            McpAttributionStatus::Complete
        },
        error_reason: record_invalid_source.then_some(McpAttributionErrorReason::SourceInvalid),
        sources: vec![source],
    };
    assert_eq!(
        mcp_attribution_in_constructed_request(&forked.thread).await,
        expected
    );
    assert_eq!(
        mcp_attribution_in_constructed_request(&resumed.thread).await,
        expected
    );

    forked
        .thread
        .shutdown_and_wait()
        .await
        .expect("shutdown forked thread");
    resumed
        .thread
        .shutdown_and_wait()
        .await
        .expect("shutdown resumed thread");
}

#[tokio::test]
async fn spawn_agent_fork_flushes_parent_rollout_before_loading_history() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;
    let turn_context = parent_thread.session.new_default_turn().await;
    let parent_spawn_call_id = "spawn-call-unflushed".to_string();
    parent_thread
        .session
        .record_conversation_items(
            turn_context.as_ref(),
            turn_context.model_info(),
            &[
                assistant_message("unflushed final answer", Some(MessagePhase::FinalAnswer)),
                spawn_agent_call(&parent_spawn_call_id),
            ],
        )
        .await;

    let child_thread_id = harness
        .control
        .spawn_agent_with_metadata(
            harness.config.clone(),
            text_input("child task"),
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            }),
            SpawnAgentOptions {
                fork_parent_spawn_call_id: Some(parent_spawn_call_id.clone()),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await
        .expect("forked spawn should flush parent rollout before loading history")
        .thread_id;

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    let history = child_thread.session.clone_history().await;
    assert!(
        history_contains_text(history.raw_items(), "unflushed final answer"),
        "forked child history should include unflushed assistant final answers after flushing the parent rollout"
    );

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should submit");
    let _ = parent_thread
        .submit(Op::Shutdown {})
        .await
        .expect("parent shutdown should submit");
}

#[tokio::test]
async fn spawn_agent_respects_legacy_max_threads_alias() {
    let max_threads = 1usize;
    let (_home, config) = test_config_with_cli_overrides(vec![(
        "agents.max_threads".to_string(),
        TomlValue::Integer(max_threads as i64),
    )])
    .await;
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let control = manager.agent_control();

    let _ = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("start thread");

    let first_agent_id = control
        .spawn_agent(
            config.clone(),
            text_input("hello"),
            /*session_source*/ None,
        )
        .await
        .expect("spawn_agent should succeed");

    let err = control
        .spawn_agent(
            config,
            text_input("hello again"),
            /*session_source*/ None,
        )
        .await
        .expect_err("spawn_agent should respect max threads");
    let CodexErrorDetails::AgentLimitReached {
        max_threads: seen_max_threads,
    } = err.details()
    else {
        panic!("expected AgentLimitReached");
    };
    assert_eq!(*seen_max_threads, max_threads);

    let _ = control
        .shutdown_live_agent(first_agent_id)
        .await
        .expect("shutdown agent");
}

#[tokio::test]
async fn spawn_agent_releases_slot_after_shutdown() {
    let max_threads = 1usize;
    let (_home, config) = test_config_with_cli_overrides(vec![(
        "agents.max_concurrent_threads_per_session".to_string(),
        TomlValue::Integer(max_threads as i64),
    )])
    .await;
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let control = manager.agent_control();

    let first_agent_id = control
        .spawn_agent(
            config.clone(),
            text_input("hello"),
            /*session_source*/ None,
        )
        .await
        .expect("spawn_agent should succeed");
    let _ = control
        .shutdown_live_agent(first_agent_id)
        .await
        .expect("shutdown agent");

    let second_agent_id = control
        .spawn_agent(
            config.clone(),
            text_input("hello again"),
            /*session_source*/ None,
        )
        .await
        .expect("spawn_agent should succeed after shutdown");
    let _ = control
        .shutdown_live_agent(second_agent_id)
        .await
        .expect("shutdown agent");
}

#[tokio::test]
async fn spawn_agent_limit_shared_across_clones() {
    let max_threads = 1usize;
    let (_home, config) = test_config_with_cli_overrides(vec![(
        "agents.max_concurrent_threads_per_session".to_string(),
        TomlValue::Integer(max_threads as i64),
    )])
    .await;
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let control = manager.agent_control();
    let cloned = control.clone();

    let first_agent_id = cloned
        .spawn_agent(
            config.clone(),
            text_input("hello"),
            /*session_source*/ None,
        )
        .await
        .expect("spawn_agent should succeed");

    let err = control
        .spawn_agent(
            config,
            text_input("hello again"),
            /*session_source*/ None,
        )
        .await
        .expect_err("spawn_agent should respect shared guard");
    let CodexErrorDetails::AgentLimitReached { max_threads } = err.details() else {
        panic!("expected AgentLimitReached");
    };
    assert_eq!(*max_threads, 1);

    let _ = control
        .shutdown_live_agent(first_agent_id)
        .await
        .expect("shutdown agent");
}

#[tokio::test]
async fn resume_agent_respects_max_threads_limit() {
    let max_threads = 1usize;
    let (_home, config) = test_config_with_cli_overrides(vec![(
        "agents.max_concurrent_threads_per_session".to_string(),
        TomlValue::Integer(max_threads as i64),
    )])
    .await;
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let control = manager.agent_control();

    let resumable_id = control
        .spawn_agent(
            config.clone(),
            text_input("hello"),
            /*session_source*/ None,
        )
        .await
        .expect("spawn_agent should succeed");
    let _ = control
        .shutdown_live_agent(resumable_id)
        .await
        .expect("shutdown resumable thread");

    let active_id = control
        .spawn_agent(
            config.clone(),
            text_input("occupy"),
            /*session_source*/ None,
        )
        .await
        .expect("spawn_agent should succeed for active slot");

    let err = control
        .resume_agent_from_rollout(config, resumable_id, SessionSource::Exec)
        .await
        .expect_err("resume should respect max threads");
    let CodexErrorDetails::AgentLimitReached {
        max_threads: seen_max_threads,
    } = err.details()
    else {
        panic!("expected AgentLimitReached");
    };
    assert_eq!(*seen_max_threads, max_threads);

    let _ = control
        .shutdown_live_agent(active_id)
        .await
        .expect("shutdown active thread");
}

#[tokio::test]
async fn resume_agent_releases_slot_after_resume_failure() {
    let max_threads = 1usize;
    let (_home, config) = test_config_with_cli_overrides(vec![(
        "agents.max_concurrent_threads_per_session".to_string(),
        TomlValue::Integer(max_threads as i64),
    )])
    .await;
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let control = manager.agent_control();

    let _ = control
        .resume_agent_from_rollout(config.clone(), ThreadId::new(), SessionSource::Exec)
        .await
        .expect_err("resume should fail for missing rollout path");

    let resumed_id = control
        .spawn_agent(config, text_input("hello"), /*session_source*/ None)
        .await
        .expect("spawn should succeed after failed resume");
    let _ = control
        .shutdown_live_agent(resumed_id)
        .await
        .expect("shutdown resumed thread");
}

#[tokio::test]
async fn spawn_child_completion_notifies_parent_history() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let _ = child_thread
        .submit(Op::Shutdown {})
        .await
        .expect("child shutdown should submit");

    assert_eq!(wait_for_subagent_notification(&parent_thread).await, true);
}

#[test_case::test_case(AgentStatus::Completed(Some("done".to_string())), None, false; "completed_loaded")]
#[test_case::test_case(AgentStatus::Completed(Some("done".to_string())), None, true; "completed_unloaded")]
#[test_case::test_case(AgentStatus::Errored("failed".to_string()), None, false; "errored_loaded")]
#[test_case::test_case(AgentStatus::Errored("failed".to_string()), None, true; "errored_unloaded")]
#[test_case::test_case(AgentStatus::Errored("safety stop".to_string()), Some(CodexErrorInfo::TooManyDenials), false; "guardian_loaded")]
#[test_case::test_case(AgentStatus::Errored("safety stop".to_string()), Some(CodexErrorInfo::TooManyDenials), true; "guardian_unloaded")]
#[tokio::test]
async fn multi_agent_v2_terminal_outcome_preserves_queue_only_wake_eligibility(
    status: AgentStatus,
    error_info: Option<CodexErrorInfo>,
    unloaded: bool,
) {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = if unloaded {
        let parent_thread_id = ThreadId::new();
        harness
            .control
            .runtime
            .register_session_root(parent_thread_id, None);
        (parent_thread_id, None)
    } else {
        let (parent_thread_id, parent_thread) = harness.start_thread().await;
        // Keep loaded mail pending so the test observes its envelope, not a sampled history item.
        parent_thread.session.mark_interrupted();
        (parent_thread_id, Some(parent_thread))
    };
    let mailbox_updates = harness.control.watch_mailbox(parent_thread_id);
    let child_path = AgentPath::root().join("worker").expect("child path");
    let expected_message = match (&status, error_info.as_ref()) {
        (AgentStatus::Errored(message), Some(CodexErrorInfo::TooManyDenials)) => {
            crate::session_prefix::format_guardian_interruption_message(
                AgentPath::root(),
                child_path.clone(),
                message,
            )
        }
        _ => crate::session_prefix::format_inter_agent_completion_message(
            AgentPath::root(),
            child_path.clone(),
            &status,
        )
        .expect("terminal result message"),
    };
    let terminal_error_wake = matches!(status, AgentStatus::Errored(_));
    harness
        .control
        .notify_parent_of_terminal_turn(
            crate::agent::api::AgentTurnOutcome {
                thread_id: ThreadId::new(),
                turn_id: "terminal-child-turn".to_string(),
                source: SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                    parent_thread_id,
                    depth: 1,
                    agent_path: Some(child_path.clone()),
                    agent_nickname: None,
                    agent_role: None,
                }),
                parent_turn_id: None,
                initiating_agent_path: None,
                status,
                error_info,
            },
            &codex_rollout_trace::ThreadTraceContext::disabled(),
        )
        .await;

    let pending = if let Some(parent_thread) = parent_thread {
        timeout(Duration::from_secs(5), async {
            while !parent_thread
                .session
                .input_queue
                .has_pending_mailbox_items()
                .await
            {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("loaded parent should receive terminal result");
        assert_eq!(
            parent_thread
                .session
                .has_terminal_error_mailbox_items()
                .await,
            terminal_error_wake,
        );
        assert!(parent_thread.session.active_turn.lock().await.is_none());
        parent_thread
            .session
            .input_queue
            .drain_mailbox_input_items()
            .await
            .0
            .into_iter()
            .map(|input| {
                let crate::session::TurnInput::InterAgentCommunication(mail) = input else {
                    panic!("expected terminal-result mail");
                };
                mail
            })
            .collect::<Vec<_>>()
    } else {
        assert!(*mailbox_updates.borrow());
        assert!(harness.manager.get_thread(parent_thread_id).await.is_err());
        let reader = crate::session::tests::make_session_with_controller(
            parent_thread_id,
            harness.control.clone(),
        )
        .await;
        assert_eq!(
            reader
                .reserve_pending_work_turn("unloaded-wake")
                .await
                .is_some(),
            terminal_error_wake
        );
        assert!(reader.input_queue.mailbox_start_options().await.is_none());
        assert!(
            *mailbox_updates.borrow(),
            "admission must not claim retained mail"
        );
        let pending = reader
            .input_queue
            .drain_mailbox()
            .await
            .into_iter()
            .map(|mail| mail.communication)
            .collect::<Vec<_>>();
        assert!(!*mailbox_updates.borrow());
        assert!(harness.control.take_mailbox(parent_thread_id).is_empty());
        pending
    };
    assert_eq!(
        pending.len(),
        1,
        "one canonical result per terminal outcome"
    );
    let mail = &pending[0];
    assert_eq!(mail.author, child_path);
    assert_eq!(mail.recipient, AgentPath::root());
    assert_eq!(mail.content, expected_message);
    assert!(!mail.trigger_turn);
    assert_eq!(mail.terminal_error_wake, terminal_error_wake);
}

#[tokio::test]
async fn multi_agent_v2_completion_ignores_dead_direct_parent() {
    let harness = AgentControlHarness::new().await;
    let mut config = harness.config.clone();
    let _ = config.features.enable(Feature::MultiAgentV2);
    let root = harness
        .manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("root thread should start");
    let root_thread_id = root.thread_id;
    let root_thread = root.thread;
    let worker_path = AgentPath::root().join("worker_a").expect("worker path");
    let worker_thread_id = harness
        .control
        .spawn_agent(
            config.clone(),
            text_input("hello worker"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: root_thread_id,
                depth: 1,
                agent_path: Some(worker_path.clone()),
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("worker spawn should succeed");
    let tester_path = worker_path.join("tester").expect("tester path");
    let tester_thread_id = harness
        .control
        .spawn_agent(
            config,
            text_input("hello tester"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: worker_thread_id,
                depth: 2,
                agent_path: Some(tester_path.clone()),
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("tester spawn should succeed");
    harness
        .control
        .shutdown_live_agent(worker_thread_id)
        .await
        .expect("worker shutdown should succeed");

    let tester_thread = harness
        .manager
        .get_thread(tester_thread_id)
        .await
        .expect("tester thread should exist");
    let tester_turn = tester_thread.session.new_default_turn().await;
    tester_thread
        .session
        .send_event(
            tester_turn.as_ref(),
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: tester_turn.sub_id.clone(),
                started_at: None,
                last_agent_message: Some("done".to_string()),
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            }),
        )
        .await;

    sleep(Duration::from_millis(100)).await;

    assert!(
        !harness
            .manager
            .captured_ops()
            .into_iter()
            .any(|(thread_id, op)| {
                thread_id == worker_thread_id
                    && matches!(
                        op,
                        Op::InterAgentCommunication { communication, .. }
                            if communication.author == tester_path
                                && communication.recipient == worker_path
                                && communication.content == "done"
                    )
            })
    );

    let root_history = root_thread.session.clone_history().await;
    assert!(!history_contains_assistant_inter_agent_communication(
        root_history.raw_items(),
        &InterAgentCommunication::new(
            tester_path,
            AgentPath::root(),
            Vec::new(),
            "done".to_string(),
            /*trigger_turn*/ true,
        )
    ));
    assert!(!has_subagent_notification(root_history.raw_items()));
}

#[tokio::test]
async fn multi_agent_v2_completion_queues_message_for_direct_parent() {
    let harness = AgentControlHarness::new().await;
    let (_root_thread_id, root_thread) = harness.start_thread().await;
    let (worker_thread_id, _worker_thread) = harness.start_thread().await;
    let mut tester_config = harness.config.clone();
    let _ = tester_config.features.enable(Feature::MultiAgentV2);
    let tester_thread_id = harness
        .manager
        .start_thread(StartThreadOptions::new(tester_config.clone()))
        .await
        .expect("tester thread should start")
        .thread_id;
    let tester_thread = harness
        .manager
        .get_thread(tester_thread_id)
        .await
        .expect("tester thread should exist");
    let worker_path = AgentPath::root().join("worker_a").expect("worker path");
    let tester_path = worker_path.join("tester").expect("tester path");
    harness.control.maybe_start_completion_watcher(
        tester_thread_id,
        Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: worker_thread_id,
            depth: 2,
            agent_path: Some(tester_path.clone()),
            agent_nickname: None,
            agent_role: Some("explorer".to_string()),
        })),
        tester_path.to_string(),
        Some(tester_path.clone()),
    );
    let tester_turn = tester_thread.session.new_default_turn().await;
    tester_thread
        .session
        .send_event(
            tester_turn.as_ref(),
            EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: tester_turn.sub_id.clone(),
                started_at: None,
                last_agent_message: Some("done".to_string()),
                error: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            }),
        )
        .await;

    let expected_message = crate::session_prefix::format_inter_agent_completion_message(
        worker_path.clone(),
        tester_path.clone(),
        &AgentStatus::Completed(Some("done".to_string())),
    )
    .expect("completed status should render");
    let expected = (
        worker_thread_id,
        Op::InterAgentCommunication {
            communication: InterAgentCommunication::new(
                tester_path.clone(),
                worker_path.clone(),
                Vec::new(),
                expected_message.clone(),
                /*trigger_turn*/ false,
            ),
            start_options: Default::default(),
        },
    );

    timeout(Duration::from_secs(5), async {
        loop {
            let captured = harness
                .manager
                .captured_ops()
                .into_iter()
                .find(|entry| captured_op_matches(entry, &expected));
            if captured.is_some() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("completion watcher should queue a direct-parent message");

    let root_history = root_thread.session.clone_history().await;
    assert!(!history_contains_assistant_inter_agent_communication(
        root_history.raw_items(),
        &InterAgentCommunication::new(
            tester_path,
            AgentPath::root(),
            Vec::new(),
            expected_message,
            /*trigger_turn*/ false,
        )
    ));
}

#[tokio::test]
async fn completion_watcher_notifies_parent_when_child_is_missing() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;
    let child_thread_id = ThreadId::new();

    harness.control.maybe_start_completion_watcher(
        child_thread_id,
        Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id,
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: Some("explorer".to_string()),
        })),
        child_thread_id.to_string(),
        /*child_agent_path*/ None,
    );

    assert_eq!(wait_for_subagent_notification(&parent_thread).await, true);

    let history = parent_thread.session.clone_history().await;
    assert_eq!(
        history_contains_text(
            history.raw_items(),
            &format!("\"agent_path\":\"{child_thread_id}\"")
        ),
        true
    );
    assert_eq!(
        history_contains_text(history.raw_items(), "\"status\":\"not_found\""),
        true
    );
}

#[tokio::test]
async fn completion_watcher_does_not_hide_tree_shutdown_failure() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, _parent_thread) = harness.start_thread().await;
    let (child_thread_id, _child_thread) = harness.start_thread().await;

    harness.control.maybe_start_completion_watcher(
        child_thread_id,
        Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id,
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: Some("explorer".to_string()),
        })),
        child_thread_id.to_string(),
        /*child_agent_path*/ None,
    );
    harness.control.runtime.record_shutdown_failure(
        crate::thread_manager::AgentTreeShutdownFailure::operation_failed(
            "completion_watcher_test",
            "test",
            Some(parent_thread_id),
            "test_error",
        ),
    );
    let shutdown = harness.control.runtime.request_shutdown();

    timeout(Duration::from_secs(5), shutdown.wait())
        .await
        .expect("completion watcher should stop during tree shutdown")
        .expect_err("recorded tree shutdown failure should be returned");
}

#[tokio::test]
async fn spawn_thread_subagent_gets_random_nickname_in_session_source() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, _parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    let snapshot = child_thread.config_snapshot().await;

    let SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: seen_parent_thread_id,
        depth,
        agent_nickname,
        agent_role,
        ..
    }) = snapshot.session_source
    else {
        panic!("expected thread-spawn sub-agent source");
    };
    assert_eq!(seen_parent_thread_id, parent_thread_id);
    assert_eq!(depth, 1);
    assert!(agent_nickname.is_some());
    assert_eq!(agent_role, Some("explorer".to_string()));
}

#[tokio::test]
async fn spawn_thread_subagents_persist_parent_originator_across_new_and_full_fork() {
    let harness = AgentControlHarness::new().await;
    let parent = harness
        .manager
        .start_thread(StartThreadOptions {
            metrics_service_name: Some("codex_work_desktop".to_string()),
            environments: Some(Vec::new()),
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("parent thread should start");
    let parent_originator = persisted_originator(&parent.thread).await;
    assert_eq!(parent_originator, "codex_work_desktop");

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: parent.thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    let child_originator = persisted_originator(&child_thread).await;
    assert_eq!(child_originator, parent_originator);

    let child = harness
        .control
        .spawn_agent_with_metadata(
            harness.config.clone(),
            text_input("hello forked child"),
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: parent.thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            }),
            SpawnAgentOptions {
                fork_parent_spawn_call_id: Some("spawn-call-full-history".to_string()),
                fork_mode: Some(SpawnAgentForkMode::FullHistory),
                ..Default::default()
            },
        )
        .await
        .expect("forked child spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child.thread_id)
        .await
        .expect("child thread should be registered");
    let child_originator = persisted_originator(&child_thread).await;
    assert_eq!(child_originator, parent_originator);
}

#[tokio::test]
async fn spawn_thread_subagent_uses_role_specific_nickname_candidates() {
    let mut harness = AgentControlHarness::new().await;
    harness.config.agent_roles.insert(
        "researcher".to_string(),
        AgentRoleConfig {
            description: Some("Research role".to_string()),
            config_file: None,
            nickname_candidates: Some(vec!["Atlas".to_string()]),
        },
    );
    let (parent_thread_id, _parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("researcher".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should be registered");
    let snapshot = child_thread.config_snapshot().await;

    let SessionSource::SubAgent(SubAgentSource::ThreadSpawn { agent_nickname, .. }) =
        snapshot.session_source
    else {
        panic!("expected thread-spawn sub-agent source");
    };
    assert_eq!(agent_nickname, Some("Atlas".to_string()));
}

/// Resume restores the child's saved metadata and roots even after its parent deselects an environment.
#[tokio::test]
async fn resume_thread_subagent_restores_stored_metadata() {
    let (home, config) = test_config().await;
    let thread_store = Arc::new(InMemoryThreadStore::default());
    let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("dummy"));
    let manager = ThreadManager::new(
        &config,
        crate::build_startup_models(
            &config,
            auth_manager.clone(),
            uuid::Uuid::new_v4().to_string(),
            Arc::new(ModelCatalogSettings::disk(config.codex_home.to_path_buf())),
        ),
        crate::CodexAppsToolsCache::default(),
        SessionSource::Exec,
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        empty_extension_registry(),
        Arc::new(crate::test_support::EmptyUserInstructionsProvider),
        /*analytics_events_client*/ None,
        crate::thread_manager::passthrough_image_store(),
        thread_store.clone(),
        /*agent_graph_store*/ None,
        /*attestation_provider*/ None,
        /*external_time_provider*/ None,
    );
    let control = manager.agent_control();
    let harness = AgentControlHarness {
        _home: home,
        config,
        state_db: None,
        manager,
        control,
    };
    let roots = vec![SelectedCapabilityRoot {
        id: "saved-root".to_string(),
        location: CapabilityRootLocation::Environment {
            environment_id: codex_exec_server::LOCAL_ENVIRONMENT_ID.to_string(),
            path: PathUri::from_abs_path(&harness.config.cwd),
        },
    }];
    let mut thread_extension_init = ExtensionDataInit::new();
    thread_extension_init.insert(roots.clone());
    let parent = harness
        .manager
        .start_thread(StartThreadOptions {
            thread_extension_init,
            ..StartThreadOptions::new(harness.config.clone())
        })
        .await
        .expect("start parent with roots");
    let parent_thread_id = parent.thread_id;
    let parent_thread = parent.thread;
    let agent_path = AgentPath::from_string("/root/explorer".to_string())
        .expect("test agent path should be valid");

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: Some(agent_path.clone()),
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    child_thread
        .session
        .ensure_rollout_materialized(PersistContext::Standard)
        .await;
    child_thread
        .session
        .flush_rollout()
        .await
        .expect("flush child rollout");
    let mut status_rx = child_thread.subscribe_status();
    if matches!(status_rx.borrow().clone(), AgentStatus::PendingInit) {
        timeout(Duration::from_secs(5), async {
            loop {
                status_rx
                    .changed()
                    .await
                    .expect("child status should advance past pending init");
                if !matches!(status_rx.borrow().clone(), AgentStatus::PendingInit) {
                    break;
                }
            }
        })
        .await
        .expect("child should initialize before shutdown");
    }
    let original_environments = child_thread.environment_selections().await;
    assert_eq!(
        child_thread.session.services.selected_capability_roots,
        roots
    );
    let original_snapshot = child_thread.config_snapshot().await;
    let original_nickname = original_snapshot
        .session_source
        .get_nickname()
        .expect("spawned sub-agent should have a nickname");
    timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(stored_thread) = thread_store
                .read_thread(ReadThreadParams {
                    thread_id: child_thread_id,
                    include_archived: true,
                    include_history: false,
                })
                .await
                && stored_thread.agent_nickname.is_some()
                && stored_thread.agent_role.as_deref() == Some("explorer")
                && stored_thread.agent_path.as_deref() == Some(agent_path.as_str())
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("child thread metadata should be persisted to sqlite before shutdown");

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should submit");

    parent_thread
        .update_thread_settings(ThreadSettingsOverrides {
            environments: Some(TurnEnvironmentRequests::new(
                harness.config.cwd.clone(),
                Vec::new(),
            )),
            ..Default::default()
        })
        .await
        .expect("deselect parent environment");
    // Resume inherits the parent's current attachments, so activate the accepted settings.
    let parent_turn = parent_thread
        .session
        .new_turn_with_default_settings("parent-deselected".to_string(), Default::default())
        .await
        .expect("valid work context");
    assert_eq!(
        parent_turn.initial_environments.selected_capability_roots(),
        Vec::new()
    );

    let resumed_thread_id = harness
        .control
        .resume_agent_from_rollout(
            harness.config.clone(),
            child_thread_id,
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            }),
        )
        .await
        .expect("resume should succeed");
    assert_eq!(resumed_thread_id, child_thread_id);

    let resumed_thread = harness
        .manager
        .get_thread(resumed_thread_id)
        .await
        .expect("resumed child thread should exist");
    assert_eq!(
        resumed_thread.session.services.selected_capability_roots,
        roots
    );
    resumed_thread
        .update_thread_settings(ThreadSettingsOverrides {
            environments: Some(TurnEnvironmentRequests::new(
                harness.config.cwd.clone(),
                original_environments
                    .clone()
                    .into_iter()
                    .map(TurnEnvironmentSelection::into_request)
                    .collect(),
            )),
            ..Default::default()
        })
        .await
        .expect("reselect child environment");
    assert_eq!(
        resumed_thread.environment_selections().await,
        original_environments
    );
    let child_turn = resumed_thread
        .session
        .new_turn_with_default_settings("child-reselected".to_string(), Default::default())
        .await
        .expect("valid work context");
    assert_eq!(
        child_turn.initial_environments.selected_capability_roots(),
        roots
    );
    let resumed_snapshot = resumed_thread.config_snapshot().await;
    let SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: resumed_parent_thread_id,
        depth: resumed_depth,
        agent_path: resumed_agent_path,
        agent_nickname: resumed_nickname,
        agent_role: resumed_role,
        ..
    }) = resumed_snapshot.session_source
    else {
        panic!("expected thread-spawn sub-agent source");
    };
    assert_eq!(resumed_parent_thread_id, parent_thread_id);
    assert_eq!(resumed_depth, 1);
    assert_eq!(resumed_agent_path, Some(agent_path));
    assert_eq!(resumed_nickname, Some(original_nickname));
    assert_eq!(resumed_role, Some("explorer".to_string()));

    let _ = harness
        .control
        .shutdown_live_agent(resumed_thread_id)
        .await
        .expect("resumed child shutdown should submit");
}

#[tokio::test]
async fn resume_agent_from_rollout_reads_archived_rollout_path() {
    let harness = AgentControlHarness::new().await;
    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello"),
            /*session_source*/ None,
        )
        .await
        .expect("child spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    persist_thread_for_tree_resume(&child_thread, "persist before archiving").await;
    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should succeed");
    let store = LocalThreadStore::new(
        LocalThreadStoreConfig::from_config(&harness.config),
        harness.state_db.clone(),
    );
    store
        .archive_thread(ArchiveThreadParams {
            thread_id: child_thread_id,
        })
        .await
        .expect("child thread should archive");

    let resumed_thread_id = harness
        .control
        .resume_agent_from_rollout(harness.config.clone(), child_thread_id, SessionSource::Exec)
        .await
        .expect("resume should find archived rollout");
    assert_eq!(resumed_thread_id, child_thread_id);

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("resumed child shutdown should succeed");
}

#[test_case::test_case(vec!["child-plugin".to_string()]; "saved disabled plugin")]
#[test_case::test_case(Vec::new(); "saved empty selection")]
#[tokio::test]
async fn resume_agent_from_paginated_rollout_loads_model_context(disabled_plugin_ids: Vec<String>) {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_paginated_thread().await;
    let child_thread_id = harness
        .spawn_anonymous_child(
            parent_thread_id,
            SpawnAgentOptions {
                parent_thread_id: Some(parent_thread_id),
                disabled_plugin_ids: Some(disabled_plugin_ids.clone()),
                ..Default::default()
            },
        )
        .await;
    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    persist_thread_for_tree_resume(&child_thread, "persist before resume").await;
    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("child shutdown should succeed");

    // Resuming restores the child's saved selection even after its parent changes.
    parent_thread
        .update_thread_settings(ThreadSettingsOverrides {
            disabled_plugin_ids: Some(vec!["parent-plugin".to_string()]),
            ..Default::default()
        })
        .await
        .expect("change parent plugin selection");

    let resumed_thread_id = harness
        .control
        .resume_agent_from_rollout(harness.config.clone(), child_thread_id, SessionSource::Exec)
        .await
        .expect("resume should load paginated model context");
    assert_eq!(resumed_thread_id, child_thread_id);
    let resumed_thread = harness
        .manager
        .get_thread(resumed_thread_id)
        .await
        .expect("resumed child thread should exist");
    assert_eq!(
        resumed_thread
            .thread_settings_snapshot()
            .await
            .disabled_plugin_ids,
        disabled_plugin_ids
    );
    assert!(
        history_contains_text(
            resumed_thread.session.clone_history().await.raw_items(),
            "persist before resume",
        ),
        "resumed child should keep its persisted model context"
    );

    let _ = harness
        .control
        .shutdown_live_agent(child_thread_id)
        .await
        .expect("resumed child shutdown should succeed");
    let _ = parent_thread
        .submit(Op::Shutdown {})
        .await
        .expect("parent shutdown should submit");
}

#[tokio::test]
async fn list_agent_subtree_thread_ids_includes_anonymous_and_closed_descendants() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, _parent_thread) = harness.start_thread().await;
    let worker_path = AgentPath::root().join("worker").expect("worker path");
    let reviewer_path = AgentPath::root().join("reviewer").expect("reviewer path");

    let worker_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello worker"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: Some(worker_path.clone()),
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("worker spawn should succeed");
    let worker_child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello worker child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: worker_thread_id,
                depth: 2,
                agent_path: Some(
                    worker_path
                        .join("child")
                        .expect("worker child path should be valid"),
                ),
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("worker child spawn should succeed");
    let no_path_child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello anonymous child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: worker_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("no-path child spawn should succeed");
    let no_path_grandchild_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello anonymous grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: no_path_child_thread_id,
                depth: 3,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("no-path grandchild spawn should succeed");
    let _reviewer_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello reviewer"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: Some(reviewer_path),
                agent_nickname: None,
                agent_role: Some("reviewer".to_string()),
            })),
        )
        .await
        .expect("reviewer spawn should succeed");

    let _ = harness
        .control
        .shutdown_live_agent(no_path_grandchild_thread_id)
        .await
        .expect("no-path grandchild shutdown should succeed");

    let mut worker_subtree_thread_ids = harness
        .manager
        .list_agent_subtree_thread_ids(worker_thread_id)
        .await
        .expect("worker subtree thread ids should load");
    worker_subtree_thread_ids.sort_by_key(ToString::to_string);
    let mut expected_worker_subtree_thread_ids = vec![
        worker_thread_id,
        worker_child_thread_id,
        no_path_child_thread_id,
        no_path_grandchild_thread_id,
    ];
    expected_worker_subtree_thread_ids.sort_by_key(ToString::to_string);
    assert_eq!(
        worker_subtree_thread_ids,
        expected_worker_subtree_thread_ids
    );

    let mut no_path_child_subtree_thread_ids = harness
        .manager
        .list_agent_subtree_thread_ids(no_path_child_thread_id)
        .await
        .expect("no-path subtree thread ids should load");
    no_path_child_subtree_thread_ids.sort_by_key(ToString::to_string);
    let mut expected_no_path_child_subtree_thread_ids =
        vec![no_path_child_thread_id, no_path_grandchild_thread_id];
    expected_no_path_child_subtree_thread_ids.sort_by_key(ToString::to_string);
    assert_eq!(
        no_path_child_subtree_thread_ids,
        expected_no_path_child_subtree_thread_ids
    );
}

#[tokio::test]
async fn list_agent_subtree_thread_ids_finds_live_descendants_of_unloaded_root() {
    let (_home, config) = test_config().await;
    let manager = ThreadManager::with_models_provider_home_and_state_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.to_path_buf(),
        std::sync::Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        /*state_db*/ None,
    );
    let control = manager.agent_control();
    let parent_thread_id = manager
        .start_thread(StartThreadOptions::new(config.clone()))
        .await
        .expect("parent should start")
        .thread_id;

    let child_thread_id = control
        .spawn_agent(
            config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");
    let grandchild_thread_id = control
        .spawn_agent(
            config,
            text_input("hello grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: child_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("grandchild spawn should succeed");

    manager.remove_thread(&parent_thread_id).await;

    let mut subtree_thread_ids = manager
        .list_agent_subtree_thread_ids(parent_thread_id)
        .await
        .expect("live subtree should load");
    subtree_thread_ids.sort_by_key(ToString::to_string);
    let mut expected_subtree_thread_ids =
        vec![parent_thread_id, child_thread_id, grandchild_thread_id];
    expected_subtree_thread_ids.sort_by_key(ToString::to_string);

    assert_eq!(subtree_thread_ids, expected_subtree_thread_ids);
}

#[tokio::test]
async fn shutdown_agent_tree_closes_live_descendants() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, _parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");
    let grandchild_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: child_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("grandchild spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let grandchild_thread = harness
        .manager
        .get_thread(grandchild_thread_id)
        .await
        .expect("grandchild thread should exist");
    persist_thread_for_tree_resume(&child_thread, "child persisted").await;
    persist_thread_for_tree_resume(&grandchild_thread, "grandchild persisted").await;
    wait_for_live_thread_spawn_children(&harness.control, parent_thread_id, &[child_thread_id])
        .await;
    wait_for_live_thread_spawn_children(&harness.control, child_thread_id, &[grandchild_thread_id])
        .await;

    let _ = harness
        .control
        .shutdown_agent_tree(parent_thread_id)
        .await
        .expect("tree shutdown should succeed");

    assert_eq!(
        harness.control.get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        harness.control.get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        harness.control.get_status(grandchild_thread_id).await,
        AgentStatus::NotFound
    );

    let shutdown_ids = harness
        .manager
        .captured_ops()
        .into_iter()
        .filter_map(|(thread_id, op)| matches!(op, Op::Shutdown).then_some(thread_id))
        .collect::<Vec<_>>();
    let mut expected_shutdown_ids = vec![parent_thread_id, child_thread_id, grandchild_thread_id];
    expected_shutdown_ids.sort_by_key(std::string::ToString::to_string);
    let mut shutdown_ids = shutdown_ids;
    shutdown_ids.sort_by_key(std::string::ToString::to_string);
    assert_eq!(shutdown_ids, expected_shutdown_ids);
}

#[tokio::test]
async fn shutdown_agent_tree_closes_descendants_when_started_at_child() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, _parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");
    let grandchild_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: child_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("grandchild spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let grandchild_thread = harness
        .manager
        .get_thread(grandchild_thread_id)
        .await
        .expect("grandchild thread should exist");
    persist_thread_for_tree_resume(&child_thread, "child persisted").await;
    persist_thread_for_tree_resume(&grandchild_thread, "grandchild persisted").await;
    wait_for_live_thread_spawn_children(&harness.control, parent_thread_id, &[child_thread_id])
        .await;
    wait_for_live_thread_spawn_children(&harness.control, child_thread_id, &[grandchild_thread_id])
        .await;

    let _ = harness
        .control
        .close_agent(child_thread_id)
        .await
        .expect("child close should succeed");

    let _ = harness
        .control
        .shutdown_agent_tree(parent_thread_id)
        .await
        .expect("tree shutdown should succeed");

    assert_eq!(
        harness.control.get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        harness.control.get_status(grandchild_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        harness.control.get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );

    let shutdown_ids = harness
        .manager
        .captured_ops()
        .into_iter()
        .filter_map(|(thread_id, op)| matches!(op, Op::Shutdown).then_some(thread_id))
        .collect::<Vec<_>>();
    let mut expected_shutdown_ids = vec![parent_thread_id, child_thread_id, grandchild_thread_id];
    expected_shutdown_ids.sort_by_key(std::string::ToString::to_string);
    let mut shutdown_ids = shutdown_ids;
    shutdown_ids.sort_by_key(std::string::ToString::to_string);
    assert_eq!(shutdown_ids, expected_shutdown_ids);
}

#[tokio::test]
async fn resume_agent_from_rollout_does_not_reopen_closed_descendants() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");
    let grandchild_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: child_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("grandchild spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let grandchild_thread = harness
        .manager
        .get_thread(grandchild_thread_id)
        .await
        .expect("grandchild thread should exist");
    persist_thread_for_tree_resume(&parent_thread, "parent persisted").await;
    persist_thread_for_tree_resume(&child_thread, "child persisted").await;
    persist_thread_for_tree_resume(&grandchild_thread, "grandchild persisted").await;
    wait_for_live_thread_spawn_children(&harness.control, parent_thread_id, &[child_thread_id])
        .await;
    wait_for_live_thread_spawn_children(&harness.control, child_thread_id, &[grandchild_thread_id])
        .await;

    let _ = harness
        .control
        .close_agent(child_thread_id)
        .await
        .expect("child close should succeed");
    let _ = harness
        .control
        .shutdown_live_agent(parent_thread_id)
        .await
        .expect("parent shutdown should succeed");

    let resumed_parent_thread_id = harness
        .control
        .resume_agent_from_rollout(
            harness.config.clone(),
            parent_thread_id,
            SessionSource::Exec,
        )
        .await
        .expect("single-thread resume should succeed");
    assert_eq!(resumed_parent_thread_id, parent_thread_id);
    assert_ne!(
        harness.control.get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        harness.control.get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        harness.control.get_status(grandchild_thread_id).await,
        AgentStatus::NotFound
    );

    let _ = harness
        .control
        .shutdown_agent_tree(parent_thread_id)
        .await
        .expect("tree shutdown after resume should succeed");
}

#[tokio::test]
async fn resume_closed_child_reopens_open_descendants() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");
    let grandchild_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: child_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("grandchild spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let grandchild_thread = harness
        .manager
        .get_thread(grandchild_thread_id)
        .await
        .expect("grandchild thread should exist");
    persist_thread_for_tree_resume(&parent_thread, "parent persisted").await;
    persist_thread_for_tree_resume(&child_thread, "child persisted").await;
    persist_thread_for_tree_resume(&grandchild_thread, "grandchild persisted").await;
    wait_for_live_thread_spawn_children(&harness.control, parent_thread_id, &[child_thread_id])
        .await;
    wait_for_live_thread_spawn_children(&harness.control, child_thread_id, &[grandchild_thread_id])
        .await;

    let _ = harness
        .control
        .close_agent(child_thread_id)
        .await
        .expect("child close should succeed");

    let resumed_child_thread_id = harness
        .control
        .resume_agent_from_rollout(
            harness.config.clone(),
            child_thread_id,
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            }),
        )
        .await
        .expect("child resume should succeed");
    assert_eq!(resumed_child_thread_id, child_thread_id);
    assert_ne!(
        harness.control.get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_ne!(
        harness.control.get_status(grandchild_thread_id).await,
        AgentStatus::NotFound
    );

    let _ = harness
        .control
        .close_agent(child_thread_id)
        .await
        .expect("child close after resume should succeed");
    let _ = harness
        .control
        .shutdown_live_agent(parent_thread_id)
        .await
        .expect("parent shutdown should succeed");
}

#[tokio::test]
async fn resume_agent_from_rollout_reopens_open_descendants_after_manager_shutdown() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");
    let grandchild_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: child_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("grandchild spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let grandchild_thread = harness
        .manager
        .get_thread(grandchild_thread_id)
        .await
        .expect("grandchild thread should exist");
    persist_thread_for_tree_resume(&parent_thread, "parent persisted").await;
    persist_thread_for_tree_resume(&child_thread, "child persisted").await;
    persist_thread_for_tree_resume(&grandchild_thread, "grandchild persisted").await;
    wait_for_live_thread_spawn_children(&harness.control, parent_thread_id, &[child_thread_id])
        .await;
    wait_for_live_thread_spawn_children(&harness.control, child_thread_id, &[grandchild_thread_id])
        .await;

    let report = harness
        .manager
        .shutdown_all_threads_bounded(Duration::from_secs(5))
        .await;
    assert_eq!(report.submit_failed, Vec::<ThreadId>::new());
    assert_eq!(report.timed_out, Vec::<ThreadId>::new());

    let resumed_parent_thread_id = harness
        .control
        .resume_agent_from_rollout(
            harness.config.clone(),
            parent_thread_id,
            SessionSource::Exec,
        )
        .await
        .expect("tree resume should succeed");
    assert_eq!(resumed_parent_thread_id, parent_thread_id);
    assert_ne!(
        harness.control.get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );
    assert_ne!(
        harness.control.get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_ne!(
        harness.control.get_status(grandchild_thread_id).await,
        AgentStatus::NotFound
    );

    let _ = harness
        .control
        .shutdown_agent_tree(parent_thread_id)
        .await
        .expect("tree shutdown after subtree resume should succeed");
}

#[tokio::test]
async fn resume_agent_from_rollout_uses_edge_data_when_descendant_metadata_source_is_stale() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");
    let grandchild_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: child_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("grandchild spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let grandchild_thread = harness
        .manager
        .get_thread(grandchild_thread_id)
        .await
        .expect("grandchild thread should exist");
    persist_thread_for_tree_resume(&parent_thread, "parent persisted").await;
    persist_thread_for_tree_resume(&child_thread, "child persisted").await;
    persist_thread_for_tree_resume(&grandchild_thread, "grandchild persisted").await;
    wait_for_live_thread_spawn_children(&harness.control, parent_thread_id, &[child_thread_id])
        .await;
    wait_for_live_thread_spawn_children(&harness.control, child_thread_id, &[grandchild_thread_id])
        .await;

    let state_db = grandchild_thread
        .state_db()
        .expect("sqlite state db should be available");
    let mut stale_metadata = state_db
        .get_thread(grandchild_thread_id)
        .await
        .expect("grandchild metadata query should succeed")
        .expect("grandchild metadata should exist");
    stale_metadata.source =
        serde_json::to_string(&SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: ThreadId::new(),
            depth: 99,
            agent_path: None,
            agent_nickname: None,
            agent_role: Some("worker".to_string()),
        }))
        .expect("stale session source should serialize");
    state_db
        .upsert_thread(&stale_metadata)
        .await
        .expect("stale grandchild metadata should persist");

    let report = harness
        .manager
        .shutdown_all_threads_bounded(Duration::from_secs(5))
        .await;
    assert_eq!(report.submit_failed, Vec::<ThreadId>::new());
    assert_eq!(report.timed_out, Vec::<ThreadId>::new());

    let resumed_parent_thread_id = harness
        .control
        .resume_agent_from_rollout(
            harness.config.clone(),
            parent_thread_id,
            SessionSource::Exec,
        )
        .await
        .expect("tree resume should succeed");
    assert_eq!(resumed_parent_thread_id, parent_thread_id);
    assert_ne!(
        harness.control.get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );
    assert_ne!(
        harness.control.get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_ne!(
        harness.control.get_status(grandchild_thread_id).await,
        AgentStatus::NotFound
    );

    let resumed_grandchild_snapshot = harness
        .manager
        .get_thread(grandchild_thread_id)
        .await
        .expect("resumed grandchild thread should exist")
        .config_snapshot()
        .await;
    let SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: resumed_parent_thread_id,
        depth: resumed_depth,
        ..
    }) = resumed_grandchild_snapshot.session_source
    else {
        panic!("expected thread-spawn sub-agent source");
    };
    assert_eq!(resumed_parent_thread_id, child_thread_id);
    assert_eq!(resumed_depth, 2);

    let _ = harness
        .control
        .shutdown_agent_tree(parent_thread_id)
        .await
        .expect("tree shutdown after subtree resume should succeed");
}

#[tokio::test]
async fn resume_agent_from_rollout_skips_descendants_when_parent_resume_fails() {
    let harness = AgentControlHarness::new().await;
    let (parent_thread_id, parent_thread) = harness.start_thread().await;

    let child_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello child"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("explorer".to_string()),
            })),
        )
        .await
        .expect("child spawn should succeed");
    let grandchild_thread_id = harness
        .control
        .spawn_agent(
            harness.config.clone(),
            text_input("hello grandchild"),
            Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: child_thread_id,
                depth: 2,
                agent_path: None,
                agent_nickname: None,
                agent_role: Some("worker".to_string()),
            })),
        )
        .await
        .expect("grandchild spawn should succeed");

    let child_thread = harness
        .manager
        .get_thread(child_thread_id)
        .await
        .expect("child thread should exist");
    let grandchild_thread = harness
        .manager
        .get_thread(grandchild_thread_id)
        .await
        .expect("grandchild thread should exist");
    persist_thread_for_tree_resume(&parent_thread, "parent persisted").await;
    persist_thread_for_tree_resume(&child_thread, "child persisted").await;
    persist_thread_for_tree_resume(&grandchild_thread, "grandchild persisted").await;
    wait_for_live_thread_spawn_children(&harness.control, parent_thread_id, &[child_thread_id])
        .await;
    wait_for_live_thread_spawn_children(&harness.control, child_thread_id, &[grandchild_thread_id])
        .await;

    let child_rollout_path = child_thread
        .rollout_path()
        .expect("child thread should have rollout path");
    let report = harness
        .manager
        .shutdown_all_threads_bounded(Duration::from_secs(5))
        .await;
    assert_eq!(report.submit_failed, Vec::<ThreadId>::new());
    assert_eq!(report.timed_out, Vec::<ThreadId>::new());
    tokio::fs::remove_file(&child_rollout_path)
        .await
        .expect("child rollout path should be removable");

    let resumed_parent_thread_id = harness
        .control
        .resume_agent_from_rollout(
            harness.config.clone(),
            parent_thread_id,
            SessionSource::Exec,
        )
        .await
        .expect("root resume should succeed");
    assert_eq!(resumed_parent_thread_id, parent_thread_id);
    assert_ne!(
        harness.control.get_status(parent_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        harness.control.get_status(child_thread_id).await,
        AgentStatus::NotFound
    );
    assert_eq!(
        harness.control.get_status(grandchild_thread_id).await,
        AgentStatus::NotFound
    );

    let _ = harness
        .control
        .shutdown_agent_tree(parent_thread_id)
        .await
        .expect("tree shutdown after partial subtree resume should succeed");
}
