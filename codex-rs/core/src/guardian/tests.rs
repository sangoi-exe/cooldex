// Merge-safety anchor: retain independent approval and environment checks without restoring the retired automatic reviewer.
use super::*;
use crate::environment_selection::EnvironmentAttachment;
use crate::environment_selection::TurnEnvironmentState;
use codex_login::CodexAuth;
use codex_protocol::approvals::NetworkApprovalProtocol;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::SandboxPermissions;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ReviewDecision;
use codex_utils_path_uri::LegacyAppPathString;
use codex_utils_path_uri::PathUri;
use core_test_support::PathBufExt;
use core_test_support::test_path_buf;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn approval_requests_validate_the_owning_environment() -> anyhow::Result<()> {
    let (_session, mut turn) = crate::session::tests::make_session_and_context().await;
    let mut secondary = turn.initial_environments.primary().unwrap().clone();
    let cwd = test_path_buf("/guardian-secondary").abs();
    secondary.selection.environment_id = "secondary".to_string();
    secondary.selection.cwd = PathUri::from_abs_path(&cwd);
    let mut windows = secondary.clone();
    let windows_cwd = PathUri::parse("file:///C:/guardian-secondary")?;
    windows.selection.environment_id = "windows".into();
    let (attachment, _guard, _) = EnvironmentAttachment::new(
        &windows.selection.environment_id,
        Arc::new(codex_exec_server::Environment::create_for_tests(Some(
            "ws://127.0.0.1:1".into(),
        ))?),
    );
    windows.attachment = attachment;
    windows.selection.cwd = windows_cwd.clone();
    windows.config_mut().workspace_roots = vec![windows_cwd];
    turn.initial_environments.environments.extend([
        TurnEnvironmentState::Ready(secondary),
        TurnEnvironmentState::Ready(windows),
    ]);
    let turn = Arc::new(turn);
    let context = GuardianReviewContext::from(&turn);

    let network_request = |environment_id: &str| GuardianApprovalRequest::NetworkAccess {
        id: "network".to_string(),
        turn_id: turn.sub_id.clone(),
        environment_id: environment_id.to_string(),
        target: "https://example.com:443".to_string(),
        host: "example.com".to_string(),
        protocol: NetworkApprovalProtocol::Https,
        port: 443,
        trigger: None,
    };
    let requests = [
        (
            network_request("secondary"),
            "automatic approval review cannot access the request's environment",
        ),
        (
            network_request("windows"),
            "automatic approval review cannot access the request's environment",
        ),
        (
            GuardianApprovalRequest::WriteStdin {
                id: "exec-secondary".to_string(),
                approval_id: "stdin-secondary".to_string(),
                environment_id: "secondary".to_string(),
                process_id: 42,
                original_command: "bash".to_string(),
                input: "cat private/secret.txt\n".to_string(),
                cwd: cwd.into(),
                tty: true,
                sandbox_permissions: SandboxPermissions::UseDefault,
                additional_permissions: None,
            },
            "automatic approval review cannot access the terminal's environment; select it before retrying",
        ),
    ];
    let mut missing_context = context.clone();
    missing_context.environments.environments.truncate(1);
    for (request, rejection) in requests {
        assert_eq!(
            runtime::validate(Ok(request.clone()), &context),
            Ok(request.clone())
        );
        assert_eq!(
            runtime::validate(Ok(request), &missing_context),
            Err(ReviewDecision::denied(rejection)),
        );
    }
    assert_eq!(
        runtime::validate(Ok(network_request("missing")), &context),
        Err(ReviewDecision::denied(
            "automatic approval review cannot access the request's environment",
        )),
    );
    Ok(())
}

#[test_case::test_case(Some("windows"), r"C:\workspace"; "windows")]
#[test_case::test_case(Some("linux"), "/C:/workspace"; "posix")]
#[test_case::test_case(None, r"C:\workspace"; "legacy")]
#[tokio::test]
async fn guardian_exec_command_uses_executor_cwd_convention(
    platform_os: Option<&str>,
    expected_cwd: &str,
) {
    let (_session, mut turn) = crate::session::tests::make_session_and_context().await;
    let mut executor = turn.initial_environments.primary().unwrap().clone();
    executor.selection.environment_id = codex_exec_server::REMOTE_ENVIRONMENT_ID.to_string();
    executor.executor_platform_os = platform_os.map(str::to_owned);
    turn.initial_environments
        .environments
        .push(TurnEnvironmentState::Ready(executor));
    let context = GuardianReviewContext::from(Arc::new(turn));
    let cwd = PathUri::parse("file:///C:/workspace").expect("valid executor cwd");
    let action = crate::tools::sandboxing::ApprovalAction::ExecCommand {
        id: "command-1".to_string(),
        environment_id: codex_exec_server::REMOTE_ENVIRONMENT_ID.to_string(),
        command: vec!["git".to_string(), "status".to_string()],
        hook_command: "git status".to_string(),
        cwd: cwd.clone(),
        sandbox_permissions: SandboxPermissions::UseDefault,
        additional_permissions: None,
        justification: None,
        tty: false,
        proposed_execpolicy_amendment: None,
    };
    let action = from_approval_action(action, &context);
    let request = runtime::validate(action, &context).expect("executor should be selected");

    assert_eq!(
        codex_guardian_reviewer::guardian_approval_request_to_json(&request)
            .expect("approval action should render"),
        serde_json::json!({
            "tool": "exec_command",
            "environment_id": codex_exec_server::REMOTE_ENVIRONMENT_ID,
            "command": ["git", "status"],
            "cwd": expected_cwd,
            "sandbox_permissions": "use_default",
            "tty": false,
        }),
    );
    assert!(matches!(
        request,
        GuardianApprovalRequest::ExecCommand { cwd: request_cwd, guardian_cwd, .. }
            if request_cwd == cwd
                && guardian_cwd == LegacyAppPathString::from_string(expected_cwd)
    ));
}

#[tokio::test]
async fn independent_approval_preserves_user_flow_and_cancellation() {
    let (session, turn, events) = crate::session::tests::make_session_and_context_with_rx().await;
    let request = GuardianApprovalRequest::ApplyPatch {
        environment_id: codex_exec_server::LOCAL_ENVIRONMENT_ID.to_string(),
        id: "patch-1".to_string(),
        cwd: test_path_buf("/tmp").abs().into(),
        files: vec![test_path_buf("/tmp/guardian.txt").abs().into()],
        patch: "*** Begin Patch\n*** Update File: guardian.txt\n@@\n+hello\n*** End Patch"
            .to_string(),
    };
    let cancellation = CancellationToken::new();
    let preparations = AtomicUsize::new(0);
    let mut context = GuardianReviewContext::from(&turn);
    context.approval_policy = AskForApproval::OnRequest;
    let prepare = || {
        preparations.fetch_add(1, Ordering::SeqCst);
        Ok(request.clone())
    };
    let decision =
        super::independent_approval_decision(&session, &context, &prepare, Some(&cancellation))
            .await;
    assert_eq!(decision, None);
    assert_eq!(preparations.load(Ordering::SeqCst), 0);

    cancellation.cancel();
    let decision =
        super::independent_approval_decision(&session, &context, &prepare, Some(&cancellation))
            .await;
    assert_eq!(decision, Some(ReviewDecision::Abort));
    assert_eq!(preparations.load(Ordering::SeqCst), 0);
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(
            event.msg,
            EventMsg::GuardianAssessment(_) | EventMsg::GuardianWarning(_)
        ));
    }
}

#[tokio::test]
async fn independent_full_access_prepares_and_validates_only_its_bound_action() {
    use crate::tools::sandboxing::ApprovalAction;

    let (session, turn, _events) =
        crate::session::tests::make_session_and_context_with_auth_and_config_and_rx(
            CodexAuth::from_api_key("Test API Key"),
            Vec::new(),
            |config| {
                config
                    .permissions
                    .set_permission_profile(PermissionProfile::Disabled)
                    .expect("allow full-access profile");
            },
        )
        .await;
    let mut context = GuardianReviewContext::from(&turn);
    context.approval_policy = AskForApproval::Never;
    let TurnEnvironmentState::Ready(environment) = &mut context.environments.environments[0] else {
        panic!("initial environment should be ready");
    };
    environment.executor_platform_os = Some("linux".to_string());
    let environment_id = environment.selection.environment_id.clone();
    assert!(context.environments().has_full_access(
        context.approval_policy,
        &turn.config.permissions.effective_permission_profile(),
    ));
    let action = ApprovalAction::ExecCommand {
        id: "command-1".to_string(),
        environment_id,
        command: vec!["true".to_string()],
        hook_command: "true".to_string(),
        cwd: PathUri::parse("file:///tmp").expect("valid cwd"),
        sandbox_permissions: SandboxPermissions::UseDefault,
        additional_permissions: None,
        justification: None,
        tty: false,
        proposed_execpolicy_amendment: None,
    };
    let preparations = AtomicUsize::new(0);
    let decision = super::independent_approval_decision(
        &session,
        &context,
        || {
            preparations.fetch_add(1, Ordering::SeqCst);
            from_approval_action(action.clone(), &context)
        },
        None,
    )
    .await;
    assert_eq!(decision, Some(ReviewDecision::Approved));
    assert_eq!(preparations.load(Ordering::SeqCst), 1);

    let mut missing_environment = action.clone();
    let ApprovalAction::ExecCommand { environment_id, .. } = &mut missing_environment else {
        unreachable!();
    };
    *environment_id = "missing".to_string();
    let decision = super::independent_approval_decision(
        &session,
        &context,
        || from_approval_action(missing_environment, &context),
        None,
    )
    .await;
    assert_eq!(
        decision,
        Some(ReviewDecision::denied(
            "automatic approval review cannot access the request's environment",
        )),
    );

    let mut invalid_cwd = action.clone();
    let ApprovalAction::ExecCommand { cwd, .. } = &mut invalid_cwd else {
        unreachable!();
    };
    *cwd = PathUri::parse("file://server/share").expect("valid UNC cwd");
    let decision = super::independent_approval_decision(
        &session,
        &context,
        || from_approval_action(invalid_cwd, &context),
        None,
    )
    .await;
    assert_eq!(
        decision,
        Some(ReviewDecision::denied(
            "automatic approval review could not prepare the action",
        )),
    );

    let cancellation = CancellationToken::new();
    let decision = super::independent_approval_decision(
        &session,
        &context,
        || {
            cancellation.cancel();
            from_approval_action(action, &context)
        },
        Some(&cancellation),
    )
    .await;
    assert_eq!(decision, Some(ReviewDecision::Abort));
}
