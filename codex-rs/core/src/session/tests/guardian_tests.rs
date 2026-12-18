use super::*;
use crate::config::Constrained;
use crate::exec_policy::ExecPolicyManager;
use crate::guardian::GUARDIAN_REVIEWER_NAME;
use crate::plugins::plugins_manager_for_config;
use crate::sandboxing::SandboxPermissions;
use crate::session::step_context::StepContext;
use crate::session::tests::update_turn_settings_for_test;
use crate::session::turn_context::NewTurnContextOptions;
use crate::test_support::models_manager_with_provider;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::handlers::PreparedPermissionRequest;
use crate::tools::orchestrator::ToolOrchestrator;
use crate::tools::sandboxing::Approvable;
use crate::tools::sandboxing::ApprovalAction;
use crate::tools::sandboxing::ExecApprovalRequirement;
use crate::tools::sandboxing::SandboxAttempt;
use crate::tools::sandboxing::Sandboxable;
use crate::tools::sandboxing::ToolCtx;
use crate::tools::sandboxing::ToolError;
use crate::tools::sandboxing::ToolRuntime;
use crate::turn_diff_tracker::TurnDiffTracker;
use codex_config::ConfigLayerEntry;
use codex_config::ConfigLayerSource;
use codex_config::ConfigRequirements;
use codex_config::ConfigRequirementsToml;
use codex_exec_server::EnvironmentManager;
use codex_execpolicy::Decision;
use codex_execpolicy::Evaluation;
use codex_execpolicy::Policy;
use codex_execpolicy::RuleMatch;
use codex_features::Feature;
use codex_network_proxy::EnvironmentNetworkPolicy;
use codex_network_proxy::NetworkDecision;
use codex_network_proxy::NetworkDecisionSource;
use codex_network_proxy::NetworkPolicyDecision;
use codex_network_proxy::NetworkPolicyRequest;
use codex_network_proxy::NetworkProtocol;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::error::SandboxErr;
use codex_protocol::models::AdditionalPermissionProfile as PermissionProfile;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::NetworkPermissions;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::network_policy::NetworkPolicyDecisionPayload;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::request_permissions::RequestPermissionProfile;
use core_test_support::PathExt;
use core_test_support::TempDirExt;
use core_test_support::codex_linux_sandbox_exe_or_skip;
use pretty_assertions::assert_eq;
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use tempfile::tempdir;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

fn expect_text_output<T>(output: &T) -> String
where
    T: ToolOutput + ?Sized,
{
    let response = output.to_response_item(
        "call-guardian",
        &ToolPayload::Function {
            arguments: "{}".to_string(),
        },
    );
    match response {
        ResponseInputItem::FunctionCallOutput { output, .. }
        | ResponseInputItem::CustomToolCallOutput { output, .. } => {
            output.body.to_text().unwrap_or_default()
        }
        other => panic!("expected function output, got {other:?}"),
    }
}

async fn activate_turn_with_new_review_authority(session: &Arc<Session>) -> Arc<TurnContext> {
    let (current_turn, _) = session
        .apply_turn_settings_for_test(
            "current-authority-turn".to_string(),
            SessionSettingsUpdate {
                step_settings: StepSettingsUpdate {
                    approval_policy: Some(AskForApproval::Never),
                    approvals_reviewer: Some(ApprovalsReviewer::User),
                    ..Default::default()
                },
                permission_profile: Some(codex_protocol::models::PermissionProfile::Disabled),
                ..Default::default()
            },
            NewTurnContextOptions::default(),
        )
        .await
        .expect("next turn should accept different approval authority");
    session
        .start_task(
            current_turn,
            Vec::new(),
            super::NeverEndingTask {
                kind: crate::state::TaskKind::Regular,
                listen_to_cancellation_token: true,
            },
            None,
        )
        .await;

    let (active_turn, settings, _) = session
        .active_turn_context_and_settings()
        .await
        .expect("next turn should have active review authority");
    assert_eq!(
        (settings.approval_policy(), settings.approvals_reviewer()),
        (AskForApproval::Never, ApprovalsReviewer::User)
    );
    assert_eq!(
        active_turn.permission_profile(),
        codex_protocol::models::PermissionProfile::Disabled
    );
    active_turn
}

fn captured_step_with_user_reviewer(
    turn: &mut Arc<TurnContext>,
    admitted_policy: AskForApproval,
    captured_policy: AskForApproval,
) -> Arc<StepContext> {
    let config = Arc::make_mut(
        &mut Arc::get_mut(turn)
            .expect("turn should not be shared")
            .config,
    );
    config
        .permissions
        .approval_policy
        .set(admitted_policy)
        .expect("set admitted turn approval policy");
    config.approvals_reviewer = ApprovalsReviewer::User;

    let mut step = StepContext::for_test(Arc::clone(turn));
    let captured = Arc::get_mut(&mut step).expect("step context should not be shared");
    update_selected_settings_for_test(Arc::make_mut(&mut captured.settings), |selected| {
        selected
            .approval_policy
            .set(captured_policy)
            .expect("set captured approval policy");
        selected.approvals_reviewer = ApprovalsReviewer::User;
    });
    step
}

async fn next_exec_approval(
    events: &async_channel::Receiver<Event>,
) -> codex_protocol::protocol::ExecApprovalRequestEvent {
    timeout(Duration::from_secs(5), async {
        loop {
            if let EventMsg::ExecApprovalRequest(approval) =
                events.recv().await.expect("receive approval event").msg
            {
                break approval;
            }
        }
    })
    .await
    .expect("captured action should request user approval")
}

#[tokio::test]
async fn request_permissions_uses_issuing_step_policy_and_reviewer() {
    let (session, turn, events) = make_session_and_context_with_auth_and_config_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        Vec::new(),
        |config| {
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::Never);
            config.approvals_reviewer = ApprovalsReviewer::User;
        },
    )
    .await;
    *session.active_turn.lock().await = Some(ActiveTurn::default());
    assert_eq!(turn.approval_policy(), AskForApproval::Never);
    assert_eq!(turn.config.approvals_reviewer, ApprovalsReviewer::User);

    let mut step = StepContext::for_test(turn);
    let captured = Arc::get_mut(&mut step).expect("unshared step");
    // The issuing step differs from the admitted Never/User turn.
    update_selected_settings_for_test(Arc::make_mut(&mut captured.settings), |selected| {
        selected
            .approval_policy
            .set(AskForApproval::OnRequest)
            .expect("set step policy");
        selected.approvals_reviewer = ApprovalsReviewer::AutoReview;
    });
    let environment_id = step
        .environments
        .primary()
        .expect("primary environment")
        .selection
        .environment_id
        .clone();

    let response = timeout(
        Duration::from_secs(5),
        session.request_permissions_for_environment(
            &step,
            "step-permissions".to_string(),
            PreparedPermissionRequest {
                environment_id: environment_id.clone(),
                reason: Some("need network".to_string()),
                permissions: RequestPermissionProfile {
                    network: Some(NetworkPermissions {
                        enabled: Some(true),
                    }),
                    ..Default::default()
                },
            },
            CancellationToken::new(),
        ),
    )
    .await
    .expect("issuing step should refuse unavailable review");
    let Err(FunctionCallError::RespondToModel(message)) = response else {
        panic!("expected issuing step to refuse unavailable review");
    };
    assert_eq!(message, "automatic approval review is unavailable");
    assert!(matches!(
        events.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    ));
    assert!(
        session
            .active_turn
            .lock()
            .await
            .as_mut()
            .expect("active turn")
            .turn_state
            .lock()
            .await
            .remove_pending_request_permissions("step-permissions")
            .is_none()
    );
    assert_eq!(step.turn.granted_permissions(&environment_id), None);
    assert!(
        !session
            .services
            .granted_permissions_by_environment_id
            .lock()
            .expect("session permission grants lock poisoned")
            .contains_key(&environment_id)
    );
}

#[tokio::test]
async fn exec_command_allows_valid_additional_permissions() {
    let (mut session, mut turn_context_raw) = make_session_and_context().await;
    Arc::make_mut(&mut turn_context_raw.config)
        .permissions
        .approval_policy
        .set(AskForApproval::OnRequest)
        .expect("test setup should allow updating approval policy");
    session
        .features
        .enable(Feature::ExecPermissionApprovals)
        .expect("test setup should allow enabling request permissions");
    let mut config = (*turn_context_raw.config).clone();
    config
        .permissions
        .set_permission_profile(codex_protocol::models::PermissionProfile::Disabled)
        .expect("test setup should allow disabling the permission profile");
    let TurnEnvironmentState::Ready(environment) =
        &mut turn_context_raw.initial_environments.environments[0]
    else {
        panic!("primary environment should be ready");
    };
    environment.config_mut().permission_profile =
        config.permissions.permission_profile_state().snapshot();
    config.codex_linux_sandbox_exe = codex_linux_sandbox_exe_or_skip!();
    config.approvals_reviewer = ApprovalsReviewer::User;
    turn_context_raw.config = Arc::new(config);
    let session = Arc::new(session);
    let turn_context = Arc::new(turn_context_raw);
    let yield_time_ms: u64 = 10_000;

    let handler = crate::tools::handlers::ExecCommandHandler::default();
    #[allow(deprecated)]
    let workdir = Some(turn_context.cwd.to_string_lossy().to_string());
    let step_context = StepContext::for_test(Arc::clone(&turn_context));
    let resp = handler
        .handle(ToolInvocation {
            session: Arc::clone(&session),
            turn: Arc::clone(&turn_context),
            step_context,
            cancellation_token: CancellationToken::new(),
            tracker: Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
            call_id: "test-call".to_string(),
            tool_name: codex_tools::ToolName::plain("exec_command"),
            source: crate::tools::context::ToolCallSource::Direct,
            environments: Default::default(),
            payload: ToolPayload::Function {
                arguments: serde_json::json!({
                    "cmd": "echo hi",
                    "login": false,
                    "workdir": workdir,
                    "yield_time_ms": yield_time_ms,
                    "sandbox_permissions": SandboxPermissions::WithAdditionalPermissions,
                    "additional_permissions": PermissionProfile {
                        network: Some(NetworkPermissions {
                            enabled: Some(true),
                        }),
                        file_system: None,
                    },
                    "justification": Some("test"),
                })
                .to_string(),
            },
        })
        .await;

    let output = expect_text_output(&resp.expect("expected Ok result"));
    assert!(output.contains("hi"));
}

#[tokio::test]
async fn network_approval_uses_published_task_authority_within_same_turn() {
    let (session, turn, events) = make_session_and_context_with_auth_and_config_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        Vec::new(),
        |config| {
            config.permissions.approval_policy = Constrained::allow_any(AskForApproval::Never);
            config.approvals_reviewer = ApprovalsReviewer::User;
            config
                    .permissions
                    .set_permission_profile(
                        codex_protocol::models::PermissionProfile::workspace_write(),
                    )
                    .expect("set managed permissions");
        },
    )
    .await;
    assert_eq!(turn.approval_policy(), AskForApproval::Never);
    session
        .start_task(
            Arc::clone(&turn),
            Vec::new(),
            super::NeverEndingTask {
                kind: crate::state::TaskKind::Regular,
                listen_to_cancellation_token: true,
            },
            None,
        )
        .await;
    // Inject later-step authority directly while live policy changes remain gated.
    {
        let active = session.active_turn.lock().await;
        let task = active
            .as_ref()
            .expect("active turn")
            .task()
            .expect("active task");
        let mut settings = task.turn_context.next_step_settings.load_full();
        update_selected_settings_for_test(Arc::make_mut(&mut settings), |selected| {
            selected
                .approval_policy
                .set(AskForApproval::OnRequest)
                .expect("update policy");
            selected.approvals_reviewer = ApprovalsReviewer::User;
        });
        task.turn_context.next_step_settings.store(settings);
    }
    let (_, current_settings, _) = session
        .active_turn_context_and_settings()
        .await
        .expect("active task settings");
    assert_eq!(
        current_settings.approval_policy(),
        AskForApproval::OnRequest
    );
    assert_eq!(
        current_settings.approvals_reviewer(),
        ApprovalsReviewer::User
    );
    let decision = session
        .services
        .network_approval
        .handle_inline_policy_request(
            Arc::clone(&session),
            NetworkPolicyRequest {
                protocol: NetworkProtocol::Http,
                host: "example.com".to_string(),
                port: 80,
                environment_id: None,
                client_addr: None,
                method: None,
                command: None,
                exec_policy_hint: None,
                execution_id: None,
                disconnect: None,
                cancellation: None,
            },
        );
    tokio::pin!(decision);
    let approval = timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                result = &mut decision => panic!("expected user network approval, got {result:?}"),
                event = events.recv() => {
                    match event.expect("approval event").msg {
                        EventMsg::ExecApprovalRequest(approval) => break approval,
                        EventMsg::GuardianAssessment(_) => panic!("expected the current user reviewer"),
                        _ => {}
                    }
                }
            }
        }
    })
    .await
    .expect("network approval requested");
    assert_eq!(approval.turn_id, turn.sub_id);
    session
        .notify_approval(&approval.call_id, ReviewDecision::Approved)
        .await;
    assert_eq!(
        timeout(Duration::from_secs(5), decision)
            .await
            .expect("network decision"),
        NetworkDecision::Allow
    );
    session.abort_all_tasks(TurnAbortReason::Interrupted).await;
}

#[tokio::test]
async fn delayed_exec_command_uses_its_captured_authority_after_next_turn_starts() {
    let (mut session, mut action_turn, events) = make_session_and_context_with_rx().await;
    // Windows can allow safe echo commands without prompting when its sandbox is disabled.
    let mut exec_policy = Policy::empty();
    exec_policy
        .add_prefix_rule(
            &["echo".to_string(), "captured-action-authority".to_string()],
            Decision::Prompt,
        )
        .expect("test command should require approval");
    Arc::get_mut(&mut session)
        .expect("session should not be shared")
        .services
        .exec_policy = Arc::new(ExecPolicyManager::new(Arc::new(exec_policy)));
    let step_context = captured_step_with_user_reviewer(
        &mut action_turn,
        AskForApproval::Never,
        AskForApproval::OnRequest,
    );
    let current_turn = activate_turn_with_new_review_authority(&session).await;
    assert_ne!(action_turn.sub_id, current_turn.sub_id);
    assert_ne!(
        action_turn.permission_profile(),
        current_turn.permission_profile()
    );
    assert_eq!(
        step_context.settings.approval_policy(),
        AskForApproval::OnRequest
    );

    let call_id = "delayed-captured-authority-shell-command";
    let command = "echo captured-action-authority";
    let handler = crate::tools::handlers::ExecCommandHandler::default();
    let invocation = handler.handle(ToolInvocation {
        session: Arc::clone(&session),
        turn: Arc::clone(&action_turn),
        step_context,
        cancellation_token: CancellationToken::new(),
        tracker: Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
        call_id: call_id.to_string(),
        tool_name: codex_tools::ToolName::plain("exec_command"),
        source: ToolCallSource::Direct,
        environments: Default::default(),
        payload: ToolPayload::Function {
            arguments: serde_json::json!({
                "cmd": command,
                "login": false,
                "sandbox_permissions": SandboxPermissions::RequireEscalated,
                "justification": "verify captured action authority",
            })
            .to_string(),
        },
    });
    let approve = async {
        let approval = next_exec_approval(&events).await;
        assert_eq!(approval.call_id, call_id);
        assert_eq!(approval.turn_id, action_turn.sub_id);
        assert!(approval.command.join(" ").contains(command));
        session
            .notify_approval(call_id, ReviewDecision::Approved)
            .await;
    };

    let (output, ()) = tokio::join!(invocation, approve);
    let output = output.expect("approved shell command should succeed");
    assert!(expect_text_output(output.as_ref()).contains("captured-action-authority"));
}

#[tokio::test]
async fn sandbox_denied_retry_uses_the_action_policy_and_reviewer() {
    #[derive(Default)]
    struct DeniedOnceRuntime {
        attempts: usize,
    }

    impl Approvable<TurnEnvironment> for DeniedOnceRuntime {
        fn exec_approval_requirement(
            &self,
            _request: &TurnEnvironment,
        ) -> Option<ExecApprovalRequirement> {
            Some(ExecApprovalRequirement::Skip {
                bypass_sandbox: false,
                proposed_execpolicy_amendment: None,
            })
        }

        fn approval_action(
            &self,
            request: &TurnEnvironment,
            call_id: &str,
        ) -> std::io::Result<ApprovalAction> {
            Ok(ApprovalAction::ExecCommand {
                id: call_id.to_string(),
                environment_id: codex_exec_server::LOCAL_ENVIRONMENT_ID.to_string(),
                command: vec!["echo".to_string(), "sandbox-retry".to_string()],
                hook_command: "echo sandbox-retry".to_string(),
                cwd: request.cwd().clone(),
                sandbox_permissions: SandboxPermissions::UseDefault,
                additional_permissions: None,
                justification: None,
                tty: false,
                proposed_execpolicy_amendment: None,
            })
        }
    }

    impl Sandboxable for DeniedOnceRuntime {
        fn sandbox_preference(&self) -> codex_sandboxing::SandboxablePreference {
            codex_sandboxing::SandboxablePreference::Auto
        }
    }

    impl ToolRuntime<TurnEnvironment, String> for DeniedOnceRuntime {
        fn turn_environment<'a>(&self, request: &'a TurnEnvironment) -> &'a TurnEnvironment {
            request
        }

        async fn run(
            &mut self,
            _request: &TurnEnvironment,
            _attempt: &SandboxAttempt<'_>,
            _context: &ToolCtx,
        ) -> Result<String, ToolError> {
            self.attempts += 1;
            if self.attempts == 1 {
                return Err(ToolError::Codex(CodexErr::Sandbox(SandboxErr::Denied {
                    output: Box::new(ExecToolCallOutput {
                        exit_code: 1,
                        ..Default::default()
                    }),
                    network_policy_decision: Some(NetworkPolicyDecisionPayload {
                        decision: NetworkPolicyDecision::Ask,
                        source: NetworkDecisionSource::Decider,
                        protocol: Some(NetworkApprovalProtocol::Https),
                        host: Some("example.com".to_string()),
                        port: Some(443),
                        reason: None,
                    }),
                })));
            }
            Ok("sandbox-retry-succeeded".to_string())
        }
    }

    let (session, mut action_turn, events) = make_session_and_context_with_rx().await;
    let step_context = captured_step_with_user_reviewer(
        &mut action_turn,
        AskForApproval::OnRequest,
        AskForApproval::UnlessTrusted,
    );

    let current_turn = activate_turn_with_new_review_authority(&session).await;
    assert_ne!(action_turn.sub_id, current_turn.sub_id);
    assert_ne!(
        action_turn.permission_profile(),
        current_turn.permission_profile()
    );
    assert_eq!(
        step_context.settings.approval_policy(),
        AskForApproval::UnlessTrusted
    );

    let call_id = "captured-action-sandbox-retry";
    let context = ToolCtx {
        session: Arc::clone(&session),
        step_context,
        cancellation_token: CancellationToken::new(),
        call_id: call_id.to_string(),
        tool_name: codex_tools::ToolName::plain("exec_command"),
    };
    let mut environment = context
        .step_context
        .environments
        .primary()
        .expect("primary environment")
        .clone();
    environment.config_mut().network_policy = Some(EnvironmentNetworkPolicy::from_config(
        &NetworkProxyConfig {
            enabled: true,
            ..Default::default()
        },
        /*managed_allowed_domains_only*/ false,
    ));
    let mut orchestrator = ToolOrchestrator::new();
    let mut runtime = DeniedOnceRuntime::default();
    let approve = async {
        let approval = next_exec_approval(&events).await;
        assert_eq!(approval.call_id, call_id);
        assert_eq!(approval.turn_id, action_turn.sub_id);
        assert_eq!(
            approval.network_approval_context,
            Some(NetworkApprovalContext {
                host: "example.com".to_string(),
                protocol: NetworkApprovalProtocol::Https,
            })
        );
        session
            .resolve_exec_approval(
                approval.call_id.clone(),
                Some(current_turn.sub_id.clone()),
                ReviewDecision::Abort,
            )
            .await;
        session
            .resolve_exec_approval(
                approval.call_id,
                Some(approval.turn_id),
                ReviewDecision::Approved,
            )
            .await;
    };

    let (output, ()) = tokio::join!(
        orchestrator.run(&mut runtime, &environment, &context),
        approve
    );
    assert_eq!(
        output
            .expect("approved sandbox retry should succeed")
            .output,
        "sandbox-retry-succeeded"
    );
    assert_eq!(runtime.attempts, 2);
}

#[tokio::test]
async fn unified_exec_validates_required_additional_permissions() {
    let (mut session, mut turn_context_raw) = make_session_and_context().await;
    Arc::make_mut(&mut turn_context_raw.config)
        .permissions
        .approval_policy
        .set(AskForApproval::OnRequest)
        .expect("test setup should allow updating approval policy");
    session
        .features
        .enable(Feature::ExecPermissionApprovals)
        .expect("test setup should allow enabling request permissions");
    let session = Arc::new(session);
    let turn_context = Arc::new(turn_context_raw);
    let tracker = Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new()));
    let step_context = StepContext::for_test(Arc::clone(&turn_context));

    let handler = ExecCommandHandler::default();
    let resp = handler
        .handle(ToolInvocation {
            session: Arc::clone(&session),
            turn: Arc::clone(&turn_context),
            step_context,
            cancellation_token: CancellationToken::new(),
            tracker: Arc::clone(&tracker),
            call_id: "exec-call".to_string(),
            tool_name: codex_tools::ToolName::plain("exec_command"),
            source: crate::tools::context::ToolCallSource::Direct,
            environments: Default::default(),
            payload: ToolPayload::Function {
                arguments: serde_json::json!({
                    "cmd": "echo hi",
                    "sandbox_permissions": SandboxPermissions::WithAdditionalPermissions,
                    "justification": "need additional sandbox permissions",
                })
                .to_string(),
            },
        })
        .await;

    let Err(FunctionCallError::RespondToModel(output)) = resp else {
        panic!("expected validation error result");
    };

    assert_eq!(
        output,
        "missing `additional_permissions`; provide at least one of `network` or `file_system` when using `with_additional_permissions`"
    );
}

#[tokio::test]
async fn compaction_initial_context_preserves_separate_guardian_developer_message() {
    let (session, mut turn_context) = make_session_and_context().await;
    update_turn_settings_for_test(&mut turn_context, |settings| {
        update_selected_settings_for_test(settings, |selected| {
            selected.collaboration_mode.settings.reasoning_effort =
                Some(ReasoningEffortConfig::Persistent);
        });
    });
    let guardian_policy = "guardian policy".to_string();
    let guardian_source =
        SessionSource::SubAgent(SubAgentSource::Other(GUARDIAN_REVIEWER_NAME.to_string()));

    {
        let mut state = session.state.lock().await;
        state.session_configuration.session_source = guardian_source.clone();
    }
    turn_context.session_source = guardian_source;
    turn_context.developer_instructions = Some(guardian_policy.clone());
    let turn_context = Arc::new(turn_context);
    let step_context = StepContext::for_test(Arc::clone(&turn_context));
    let world_state = Arc::new(
        session
            .build_world_state_for_step(&step_context, /*new_window*/ true)
            .await
            .expect("world state should build"),
    );
    // Merge-safety anchor: compaction context is rendered against a reserved identity before the installer publishes the new window.
    let (_, reserved_window_ids) = session.prepare_auto_compact_window().await;
    let (refreshed, _, _) = crate::compact::build_compaction_replacement_history(
        &session,
        &step_context,
        &world_state,
        reserved_window_ids,
        Vec::new(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    let developer_messages = refreshed
        .iter()
        .map(|item| &item.item)
        .filter_map(|item| match item {
            ResponseItem::Message { role, content, .. } if role == "developer" => {
                crate::content_items_to_text(content).map(|text| {
                    (
                        text,
                        item.executed_tool_call_metadata()
                            .and_then(|metadata| metadata.content_item_kinds.clone()),
                    )
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>();

    assert!(
        !developer_messages
            .iter()
            .any(|(message, _)| message.contains("<persistent_mode>")),
        "guardian context must not inherit persistent-mode proactivity"
    );
    assert!(developer_messages.len() >= 2);
    assert_eq!(
        developer_messages.last(),
        Some(&(
            guardian_policy,
            Some(vec![ContentItemKind("guardian.policy".to_string())]),
        ))
    );
}

#[tokio::test]
#[cfg(unix)]
async fn exec_command_allows_sticky_turn_permissions_without_inline_request_permissions_feature() {
    let (mut session, turn_context_raw) = make_session_and_context().await;
    session
        .features
        .enable(Feature::RequestPermissionsTool)
        .expect("test setup should allow enabling request permissions tool");
    turn_context_raw.record_granted_permissions(
        codex_exec_server::LOCAL_ENVIRONMENT_ID,
        PermissionProfile {
            network: Some(NetworkPermissions {
                enabled: Some(true),
            }),
            ..Default::default()
        },
    );
    let session = Arc::new(session);
    let turn_context = Arc::new(turn_context_raw);

    let handler = crate::tools::handlers::ExecCommandHandler::default();
    #[allow(deprecated)]
    let workdir = Some(turn_context.cwd.to_string_lossy().to_string());
    let step_context = StepContext::for_test(Arc::clone(&turn_context));
    let resp = handler
        .handle(ToolInvocation {
            session: Arc::clone(&session),
            turn: Arc::clone(&turn_context),
            step_context,
            cancellation_token: CancellationToken::new(),
            tracker: Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
            call_id: "sticky-turn-grant".to_string(),
            tool_name: codex_tools::ToolName::plain("exec_command"),
            source: crate::tools::context::ToolCallSource::Direct,
            environments: Default::default(),
            payload: ToolPayload::Function {
                arguments: serde_json::json!({
                    "cmd": "echo hi",
                    "login": false,
                    "yield_time_ms": 10_000_u64,
                    "workdir": workdir,
                })
                .to_string(),
            },
        })
        .await;

    match resp {
        Ok(output) => {
            let output = expect_text_output(&output);
            assert!(output.contains("hi"));
        }
        Err(FunctionCallError::RespondToModel(output)) => {
            assert!(
                !output.contains("additional permissions are disabled"),
                "sticky turn permissions should bypass inline validation: {output}"
            );
        }
        Err(err) => panic!("unexpected error: {err:?}"),
    }
}

#[tokio::test]
async fn guardian_subagent_does_not_inherit_parent_exec_policy_rules() {
    let codex_home = tempdir().expect("create codex home");
    let project_dir = tempdir().expect("create project dir");
    let rules_dir = project_dir.path().join("rules");
    fs::create_dir_all(&rules_dir).expect("create rules dir");
    fs::write(
        rules_dir.join("deny.rules"),
        r#"prefix_rule(pattern=["rm"], decision="forbidden")"#,
    )
    .expect("write policy file");

    let mut config = build_test_config(codex_home.path()).await;
    config.cwd = project_dir.abs();
    config.config_layer_stack = ConfigLayerStack::new(
        vec![ConfigLayerEntry::new(
            ConfigLayerSource::Project {
                dot_codex_folder: project_dir.path().abs(),
            },
            toml::Value::Table(Default::default()),
        )],
        ConfigRequirements::default(),
        ConfigRequirementsToml::default(),
    )
    .expect("config layer stack");

    let command = [vec!["rm".to_string()]];
    let parent_exec_policy = ExecPolicyManager::load(&config.config_layer_stack)
        .await
        .expect("load parent exec policy");
    assert_eq!(
        parent_exec_policy
            .current()
            .check_multiple(command.iter(), &|_| Decision::Allow),
        Evaluation {
            decision: Decision::Forbidden,
            matched_rules: vec![RuleMatch::PrefixRuleMatch {
                matched_prefix: vec!["rm".to_string()],
                decision: Decision::Forbidden,
                resolved_program: None,
                justification: None,
            }],
        }
    );

    let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("Test API Key"));
    let models_manager = models_manager_with_provider(
        config.codex_home.to_path_buf(),
        auth_manager.clone(),
        config.model_provider.clone(),
    );
    let plugins_manager = Arc::new(plugins_manager_for_config(
        &config,
        Arc::clone(&auth_manager),
    ));
    let skills_service = Arc::new(HostSkillsService::new(
        config.codex_home.clone(),
        /*bundled_skills_enabled*/ true,
    ));
    let mcp_manager = Arc::new(McpManager::new(Arc::clone(&plugins_manager)));
    let thread_store = Arc::new(codex_thread_store::LocalThreadStore::new(
        codex_thread_store::LocalThreadStoreConfig::from_config(&config),
        /*state_db*/ None,
    ));

    let mut thread_extension_init = codex_extension_api::ExtensionDataInit::default();
    thread_extension_init.insert(codex_extension_api::SessionIsolation::Isolated);
    let (session, io) = Session::spawn(SessionSpawnArgs {
        attached_thread: false,
        startup: None,
        config,
        prompt_cache_key: PromptCacheKey::default(),
        allow_provider_model_fallback: false,
        validate_resume_approval_review: false,
        instructions: Default::default(),
        installation_id: "11111111-1111-4111-8111-111111111111".to_string(),
        auth_manager,
        runtime_auth: Default::default(),
        models_manager,
        git_root_discovery: Arc::default(),
        environment_manager: Arc::new(EnvironmentManager::default_for_tests()),
        skills_service,
        plugins_manager,
        mcp_manager,
        code_mode_session_provider: Arc::new(codex_code_mode::DisabledCodeModeSessionProvider),
        extensions: codex_extension_api::empty_extension_registry(),
        conversation_history: InitialHistory::New,
        resume_preparation: None,
        history_initialization: HistoryInitialization::New,
        disabled_plugin_ids: None,
        fork_persistence: ForkPersistence::Copied,
        session_source: SessionSource::SubAgent(SubAgentSource::Other(
            GUARDIAN_REVIEWER_NAME.to_string(),
        )),
        forked_from_thread_id: None,
        parent_thread_id: None,
        thread_source: None,
        originator: "test_originator".to_string(),
        agent_control: LocalAgentControl::default().into(),
        dynamic_tools: Vec::new(),
        metrics_service_name: None,
        inherited_environments: None,
        inherited_exec_policy: Some(Arc::new(parent_exec_policy)),
        parent_rollout_thread_trace: codex_rollout_trace::ThreadTraceContext::disabled(),
        user_shell_override: None,
        parent_trace: None,
        environment_requests: Vec::new(),
        thread_extension_init,
        turn_extension_init: Default::default(),
        client_mcp_extensions: ClientMcpExtensions::default(),
        reserved_thread_id: None,
        analytics_events_client: None,
        image_store: crate::thread_manager::passthrough_image_store(),
        thread_store,
        attestation_provider: None,
        external_time_provider: None,
        inherited_multi_agent_version: None,
        git_enrichment_policy: GitEnrichmentPolicy::Skip,
        windows_sandbox_proxy_settings_mode:
            codex_sandboxing::WindowsSandboxProxySettingsMode::Preserve,
    })
    .await
    .expect("spawn guardian subagent");

    assert_eq!(
        session
            .services
            .exec_policy
            .current()
            .check_multiple(command.iter(), &|_| Decision::Allow),
        Evaluation {
            decision: Decision::Allow,
            matched_rules: vec![RuleMatch::HeuristicsRuleMatch {
                command: vec!["rm".to_string()],
                decision: Decision::Allow,
            }],
        }
    );
    drop(io);
}
