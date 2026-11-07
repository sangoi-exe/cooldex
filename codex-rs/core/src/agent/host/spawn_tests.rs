#![cfg(test)]

//! Tests same-manager child bindings and invocation lifetime.

use crate::CodexThread;
use crate::ConfigRefreshOutcome;
use crate::HostThreadSpawnReservation;
use crate::HostToolInvocationLookup;
use crate::ThreadManager;
use crate::agent::host::InvocationReservation;
use crate::agent::types::SpawnAgentForkMode;
use crate::config::ConfigBuilder;
use crate::thread_manager::StartThreadOptions;
use crate::thread_spawn::ThreadCreateRequest;
use crate::thread_spawn::ThreadSpawnError;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use codex_config::ScopedSkillsConfig;
use codex_config::test_support::CloudConfigBundleFixture;
use codex_exec_server::ExecServerError;
use codex_exec_server::RemoteEnvironmentOptions;
use codex_execpolicy::Decision;
use codex_features::Feature;
use codex_login::CodexAuth;
use codex_protocol::ThreadId;
use codex_protocol::approvals::ExecPolicyAmendment;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::EnvironmentConfigState;
use codex_tools::ToolName;
use pretty_assertions::assert_eq;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

async fn spawn_call(parent: &CodexThread) -> anyhow::Result<ToolInvocation> {
    parent
        .thread_extension_data()
        .insert(HostToolInvocationLookup);
    let session = &parent.session;
    let step = session
        .capture_step_context(session.new_default_turn().await, &CancellationToken::new())
        .await?;
    Ok(ToolInvocation {
        session: Arc::clone(session),
        turn: Arc::clone(&step.turn),
        step_context: step,
        cancellation_token: CancellationToken::new(),
        tracker: Default::default(),
        call_id: "spawn-call".into(),
        tool_name: ToolName::plain("host_spawn"),
        source: ToolCallSource::Direct,
        payload: ToolPayload::Function {
            arguments: "{}".into(),
        },
        native_call: None,
        environments: Default::default(),
    })
}

#[tokio::test]
async fn prepare_child_retains_loaded_exec_policy_requirements_after_mcp_refresh()
-> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let builder =
        || ConfigBuilder::without_managed_config_for_tests().codex_home(home.path().to_path_buf());
    let mut config = builder()
        .cloud_config_bundle(CloudConfigBundleFixture::loader_with_enterprise_requirement(
            "[[rules.prefix_rules]]\npattern = [{ token = 'managed-command' }]\ndecision = 'forbidden'",
        ))
        .build()
        .await?;
    config.features.enable(Feature::MultiAgentV2)?;
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        home.path().to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let parent = manager
        .start_thread(StartThreadOptions::new(config))
        .await?
        .thread;
    let startup = parent.config().await;
    let loaded = startup
        .config_layer_stack
        .requirements()
        .exec_policy
        .as_deref()
        .expect("startup has a managed exec policy");
    assert_eq!(
        parent
            .refresh_mcp_config(Arc::clone(&startup), builder().build().await?)
            .await,
        ConfigRefreshOutcome::Published
    );
    let call = spawn_call(&parent).await?;
    assert_eq!(
        call.turn
            .config
            .config_layer_stack
            .requirements()
            .exec_policy,
        None
    );
    let reservation = InvocationReservation::default();
    reservation.reserve(&parent.session, &call.turn, &call.call_id)?;
    let _guard = reservation.activate(&call);
    let invocation = parent.tool_invocation(&call.turn.sub_id, &call.call_id)?;
    let prepared = parent.prepare_child(&invocation).await?;
    assert_eq!(
        prepared.exec_policy_source_requirements.as_deref(),
        Some(loaded)
    );
    assert_eq!(
        prepared
            .exec_policy
            .check(&["managed-command".into()], &|_| Decision::Allow)
            .decision,
        Decision::Forbidden
    );
    parent.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test]
async fn same_manager_creation_retains_step_executor_and_shares_exec_policy() -> anyhow::Result<()>
{
    let home = tempfile::tempdir()?;
    let mut config = ConfigBuilder::without_managed_config_for_tests()
        .codex_home(home.path().to_path_buf())
        .build()
        .await?;
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        home.path().to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    config.features.enable(Feature::MultiAgentV2)?;
    config.features.enable(Feature::DeferredExecutor)?;
    let environments = manager.environment_manager();
    // Leave the handshake pending so the registration stays attached throughout the spawn.
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let url = format!("ws://{}", listener.local_addr()?);
    environments.upsert_environment_with_options(
        "workspace".into(),
        RemoteEnvironmentOptions {
            exec_server_url: url.clone(),
            connect_timeout: Some(Duration::from_secs(300)),
            http_headers: Default::default(),
        },
        ScopedSkillsConfig {
            required: vec!["original-skill".into()],
        },
    )?;
    let mut requests = manager.default_environment_requests(&config.cwd, &config.workspace_roots);
    requests
        .iter_mut()
        .find(|request| request.environment_id == "workspace")
        .expect("registered workspace")
        .config = EnvironmentConfigState::Pending;
    let parent = manager
        .start_thread(StartThreadOptions {
            environments: Some(requests),
            ..StartThreadOptions::new(config)
        })
        .await?
        .thread;
    let session = &parent.session;
    let call = spawn_call(&parent).await?;
    let reservation = InvocationReservation::default();
    reservation.reserve(session, &call.turn, &call.call_id)?;
    assert!(
        parent
            .tool_invocation(&call.turn.sub_id, &call.call_id)
            .is_err()
    );
    let guard = reservation.activate(&call);
    let invocation = parent.tool_invocation(&call.turn.sub_id, &call.call_id)?;
    let before = parent.prepare_child(&invocation).await?.exec_policy;
    let amendment = ExecPolicyAmendment::new(vec!["snapshot-tool".into(), "check".into()]);
    session.persist_execpolicy_amendment(&amendment).await?;
    let after = parent.prepare_child(&invocation).await?.exec_policy;
    assert!(!before.get_allowed_prefixes().contains(&amendment.command));
    assert!(after.get_allowed_prefixes().contains(&amendment.command));
    environments.upsert_environment("workspace".into(), url, /*connect_timeout*/ None)?;
    let child_id = ThreadId::new();
    parent
        .create_child(
            &invocation,
            ThreadCreateRequest {
                task_name: "worker".into(),
                fork_mode: None,
                agent_type: None,
                model: None,
                reasoning_effort: None,
            },
            HostThreadSpawnReservation {
                thread_id: child_id,
                control: Arc::clone(&session.services.agent_control),
                turn_admission: None,
                usage_accounting: None,
            },
        )
        .await?;
    let child = manager.get_thread(child_id).await?;
    assert!(
        child
            .thread_extension_data()
            .get::<HostToolInvocationLookup>()
            .is_some()
    );
    let snapshot = child.session.services.turn_environments.snapshot_now();
    assert_eq!(
        snapshot
            .required_skills()
            .find(|required| required.environment_id == "workspace")
            .expect("child retained the original executor registration")
            .skill_names,
        ["original-skill"]
    );
    let pending = snapshot
        .starting()
        .find(|starting| starting.selection.environment_id == "workspace")
        .expect("child awaits the workspace");
    let failure = "owner failed to configure workspace";
    parent
        .environment_failed(&pending.selection, failure.into())
        .await?;
    let error = tokio::time::timeout(Duration::from_secs(5), pending.wait_until_ready())
        .await?
        .expect_err("child should receive the owner's failure");
    assert!(matches!(error.as_ref(), ExecServerError::Protocol(message) if message == failure));
    assert!(Arc::ptr_eq(
        &session.services.exec_policy,
        &child.session.services.exec_policy,
    ));
    drop(guard);
    assert!(
        parent
            .tool_invocation(&call.turn.sub_id, &call.call_id)
            .is_err()
    );
    drop(reservation);
    let next = InvocationReservation::default();
    next.reserve(session, &call.turn, &call.call_id)?;
    let _next_guard = next.activate(&call);
    parent.tool_invocation(&call.turn.sub_id, &call.call_id)?;
    assert!(matches!(
        parent.prepare_child(&invocation).await,
        Err(ThreadSpawnError::Preparation(message)) if message == "spawning tool call finished"
    ));
    child.shutdown_and_wait().await?;
    parent.shutdown_and_wait().await?;
    Ok(())
}

// Merge-safety anchor: host full-history creation keeps the captured identity and parent-owned catalog without copying parent metadata.
#[test_case::test_case(false; "creation_catalog")]
#[test_case::test_case(true; "explicit_clear_with_foreign_update")]
#[tokio::test]
async fn same_manager_full_history_captures_birth_identity_and_persisted_catalog(
    clear_parent_catalog: bool,
) -> anyhow::Result<()> {
    use codex_history::RolloutItem;
    use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
    use codex_protocol::dynamic_tools::DynamicToolSpec;
    use codex_protocol::protocol::AgentUsageHintBinding;
    use codex_protocol::protocol::MultiAgentVersion;

    let home = tempfile::tempdir()?;
    let mut config = ConfigBuilder::without_managed_config_for_tests()
        .codex_home(home.path().to_path_buf())
        .build()
        .await?;
    config.features.enable(Feature::MultiAgentV2)?;
    config.features.disable(Feature::MultiAgentV2DynamicTools)?;
    config.multi_agent_v2.root_agent_usage_hint_text = Some("captured host hint".into());
    let manager = ThreadManager::with_models_provider_and_home_for_tests(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        home.path().to_path_buf(),
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
    );
    let parent_tools = vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
        name: "host_parent_tool".into(),
        description: "Parent catalog entry".into(),
        input_schema: serde_json::json!({"type": "object", "properties": {}}),
        defer_loading: false,
    })];
    let parent = manager
        .start_thread(StartThreadOptions {
            environments: Some(Vec::new()),
            dynamic_tools: parent_tools.clone(),
            ..StartThreadOptions::new(config)
        })
        .await?
        .thread;
    let session = &parent.session;
    assert_eq!(
        session.set_multi_agent_version_if_unset(MultiAgentVersion::V2),
        MultiAgentVersion::V2
    );
    parent.ensure_rollout_materialized().await;
    if clear_parent_catalog {
        assert!(
            session
                .persist_rollout_items(&[
                    RolloutItem::DynamicToolsUpdated {
                        thread_id: session.thread_id,
                        tools: Vec::new(),
                    },
                    RolloutItem::DynamicToolsUpdated {
                        thread_id: ThreadId::new(),
                        tools: parent_tools.clone(),
                    },
                ])
                .await
                .is_ok()
        );
    }
    parent.flush_rollout().await?;
    assert_eq!(
        session.dynamic_tools().await.as_ref(),
        parent_tools.as_slice()
    );

    let call = spawn_call(&parent).await?;
    let expected_identity = session
        .full_history_agent_identity_snapshot(&call.step_context)
        .await;
    let invocation_reservation = InvocationReservation::default();
    invocation_reservation.reserve(session, &call.turn, &call.call_id)?;
    let _guard = invocation_reservation.activate(&call);
    let invocation = parent.tool_invocation(&call.turn.sub_id, &call.call_id)?;
    let child_id = ThreadId::new();
    let request = || ThreadCreateRequest {
        task_name: "worker".into(),
        fork_mode: Some(SpawnAgentForkMode::FullHistory),
        agent_type: None,
        model: None,
        reasoning_effort: None,
    };
    let reservation = || HostThreadSpawnReservation {
        thread_id: child_id,
        control: Arc::clone(&session.services.agent_control),
        turn_admission: None,
        usage_accounting: None,
    };
    for field in ["agent_type", "model", "reasoning_effort"] {
        let mut rejected = request();
        match field {
            "agent_type" => rejected.agent_type = Some("worker".into()),
            "model" => rejected.model = Some("another-model".into()),
            "reasoning_effort" => rejected.reasoning_effort = Some(ReasoningEffort::High),
            _ => unreachable!("only declared identity fields are exercised"),
        }
        assert!(matches!(
            parent.create_child(&invocation, rejected, reservation()).await,
            Err(ThreadSpawnError::Preparation(message))
                if message.contains("Full-history forks inherit") && message.contains(&format!("({field})"))
        ));
        assert!(manager.get_thread(child_id).await.is_err());
    }
    parent
        .create_child(&invocation, request(), reservation())
        .await?;
    let child = manager.get_thread(child_id).await?;
    let expected_tools = if clear_parent_catalog {
        Vec::new()
    } else {
        parent_tools
    };
    assert_eq!(
        child.session.dynamic_tools().await.as_ref(),
        expected_tools.as_slice()
    );
    assert_eq!(
        child.session.agent_identity_snapshot().await,
        expected_identity
    );
    let binding = child
        .session
        .get_config()
        .await
        .agent_usage_hint_binding
        .clone();
    assert!(matches!(
        &binding,
        AgentUsageHintBinding::Inherited { instructions: Some(instructions) }
            if instructions.text == "captured host hint"
    ));

    child.flush_rollout().await?;
    let (items, _, _) = codex_rollout::RolloutRecorder::load_rollout_items(
        &child.rollout_path().expect("child rollout"),
    )
    .await?;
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

    child.shutdown_and_wait().await?;
    parent.shutdown_and_wait().await?;
    Ok(())
}
