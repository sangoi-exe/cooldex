// Merge-safety anchor: retain independent approval and permission checks without restoring the retired automatic reviewer.
use super::*;
use crate::config::PermissionProfileSnapshot;
use crate::environment_selection::EnvironmentAttachment;
use crate::environment_selection::TurnEnvironmentState;
use codex_protocol::approvals::NetworkApprovalProtocol;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::SandboxPermissions;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ReviewDecision;
use codex_utils_path_uri::LegacyAppPathString;
use codex_utils_path_uri::PathUri;
use core_test_support::PathBufExt;
use core_test_support::test_path_buf;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn permission_context_includes_denied_reads_from_each_workspace_root() -> anyhow::Result<()> {
    let (_session, mut turn) = crate::session::tests::make_session_and_context().await;
    let workspace_root = test_path_buf("/repo").abs();
    let second_workspace_root = test_path_buf("/another-repo").abs();
    let denied_root = workspace_root.join("private");
    let second_denied_root = second_workspace_root.join("private");
    let denied_glob = test_path_buf("/repo/private/**").display().to_string();
    let environment_permission_profile = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(vec![
            FileSystemSandboxEntry {
                path: FileSystemPath::Special {
                    value: codex_protocol::permissions::FileSystemSpecialPath::Root,
                },
                access: FileSystemAccessMode::Read,
                missing_path_behavior: None,
            },
            FileSystemSandboxEntry {
                path: FileSystemPath::Special {
                    value: codex_protocol::permissions::FileSystemSpecialPath::project_roots(Some(
                        "private".to_string(),
                    )),
                },
                access: FileSystemAccessMode::Deny,
                missing_path_behavior: None,
            },
            FileSystemSandboxEntry {
                path: FileSystemPath::GlobPattern {
                    pattern: denied_glob.clone(),
                },
                access: FileSystemAccessMode::Deny,
                missing_path_behavior: None,
            },
        ]),
        NetworkSandboxPolicy::Restricted,
    );
    let TurnEnvironmentState::Ready(environment) = &mut turn.initial_environments.environments[0]
    else {
        panic!("parent environment should be ready");
    };
    environment.config_mut().permission_profile =
        PermissionProfileSnapshot::legacy(environment_permission_profile);
    environment.config_mut().workspace_roots = vec![
        PathUri::from_abs_path(&workspace_root),
        PathUri::from_abs_path(&second_workspace_root),
    ];
    let context = GuardianReviewContext::from(Arc::new(turn));
    let permissions = super::permissions::for_environment(&context, None)?;

    assert!(
        permissions
            .denied_paths
            .contains(&denied_root.to_string_lossy().into_owned())
    );
    assert!(
        permissions
            .denied_paths
            .contains(&second_denied_root.to_string_lossy().into_owned())
    );
    assert!(permissions.denied_globs.contains(&denied_glob));
    Ok(())
}

#[tokio::test]
async fn approval_permissions_use_the_owning_environment() -> anyhow::Result<()> {
    let (_session, mut turn) = crate::session::tests::make_session_and_context().await;
    let mut secondary = turn.initial_environments.primary().unwrap().clone();
    let cwd = test_path_buf("/guardian-secondary").abs();
    let denied = cwd.join("private");
    secondary.selection.environment_id = "secondary".to_string();
    secondary.selection.cwd = PathUri::from_abs_path(&cwd);
    secondary.config_mut().permission_profile =
        PermissionProfileSnapshot::legacy(PermissionProfile::from_runtime_permissions(
            &FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
                path: FileSystemPath::Path {
                    path: PathUri::from_abs_path(&denied),
                },
                access: FileSystemAccessMode::Deny,
                missing_path_behavior: None,
            }]),
            NetworkSandboxPolicy::Restricted,
        ));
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
    windows.config_mut().workspace_roots = vec![windows_cwd.clone()];
    windows.config_mut().permission_profile =
        PermissionProfileSnapshot::legacy(PermissionProfile::from_runtime_permissions(
            &FileSystemSandboxPolicy::restricted(vec![
                FileSystemSandboxEntry::new(
                    windows_cwd.join("private")?.into(),
                    FileSystemAccessMode::Deny,
                ),
                FileSystemSandboxEntry::new(
                    FileSystemPath::GlobPattern {
                        pattern: "*.secret".into(),
                    },
                    FileSystemAccessMode::Deny,
                ),
            ]),
            NetworkSandboxPolicy::Restricted,
        ));
    turn.initial_environments.environments.extend([
        TurnEnvironmentState::Ready(secondary),
        TurnEnvironmentState::Ready(windows),
    ]);
    let turn = Arc::new(turn);
    let context = GuardianReviewContext::from(&turn);

    assert_eq!(
        super::permissions::for_environment(&context, None)?,
        super::permissions::for_environment(
            &context,
            Some(codex_exec_server::LOCAL_ENVIRONMENT_ID),
        )?,
    );
    let secondary_permissions = super::permissions::for_environment(&context, Some("secondary"))?;
    assert_eq!(
        secondary_permissions.environment_id.as_deref(),
        Some("secondary")
    );
    assert!(
        secondary_permissions
            .denied_paths
            .contains(&denied.to_string_lossy().into_owned())
    );
    let windows_permissions = super::permissions::for_environment(&context, Some("windows"))?;
    assert_eq!(
        windows_permissions.environment_id.as_deref(),
        Some("windows")
    );
    assert!(
        windows_permissions
            .denied_paths
            .contains(&r"C:\guardian-secondary\private".to_string())
    );
    assert!(
        windows_permissions
            .denied_globs
            .contains(&r"C:\guardian-secondary\*.secret".to_string())
    );
    assert!(super::permissions::for_environment(&context, Some("missing")).is_err());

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
        let action = runtime::ReviewAction::from(request.clone());
        assert_eq!(runtime::validate(&action, &context), Ok(&request));
        assert_eq!(
            runtime::validate(&action, &missing_context),
            Err(ReviewDecision::denied(rejection)),
        );
    }
    assert_eq!(
        runtime::validate(
            &runtime::ReviewAction::from(network_request("missing")),
            &context
        ),
        Err(ReviewDecision::denied(
            "automatic approval review cannot access the request's environment",
        )),
    );
    Ok(())
}

#[tokio::test]
async fn permission_context_uses_captured_workspace_when_environment_is_unavailable()
-> anyhow::Result<()> {
    let (_session, mut turn) = crate::session::tests::make_session_and_context().await;
    let original_root = test_path_buf("/original-workspace").abs();
    let captured_root = test_path_buf("/captured-workspace").abs();
    let thread_profile = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(vec![
            FileSystemSandboxEntry::new(
                FileSystemPath::Special {
                    value: codex_protocol::permissions::FileSystemSpecialPath::Root,
                },
                FileSystemAccessMode::Read,
            ),
            FileSystemSandboxEntry::new(
                FileSystemPath::Special {
                    value: codex_protocol::permissions::FileSystemSpecialPath::project_roots(Some(
                        "private".into(),
                    )),
                },
                FileSystemAccessMode::Deny,
            ),
        ]),
        NetworkSandboxPolicy::Restricted,
    );
    let permissions = &mut Arc::make_mut(&mut turn.config).permissions;
    permissions.set_permission_profile(thread_profile)?;
    permissions.set_workspace_roots(vec![original_root.clone()]);
    let TurnEnvironmentState::Ready(original) = &mut turn.initial_environments.environments[0]
    else {
        panic!("initial environment should be ready");
    };
    original.config_mut().permission_profile =
        PermissionProfileSnapshot::legacy(PermissionProfile::Disabled);
    let mut selection = original.selection();
    selection.cwd = PathUri::from_abs_path(&captured_root);
    selection.workspace_roots = vec![selection.cwd.clone()];
    selection.config = codex_protocol::protocol::EnvironmentConfigState::Failed("offline".into());
    let captured = crate::environment_selection::TurnEnvironmentSnapshot {
        environments: vec![TurnEnvironmentState::Failed {
            required_skills: Vec::new(),
            selection,
            error: "offline".into(),
        }],
    };
    let turn = Arc::new(turn);
    let context = GuardianReviewContext::from_resolved_settings(
        Arc::clone(&turn),
        &turn.initial_settings,
        &captured,
    );
    let permissions = super::permissions::for_environment(&context, None)?;

    assert_eq!(permissions.environment_id, None);
    assert!(
        permissions
            .denied_paths
            .contains(&captured_root.join("private").to_string_lossy().into_owned())
    );
    assert!(
        !permissions
            .denied_paths
            .contains(&original_root.join("private").to_string_lossy().into_owned())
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
    let request = runtime::validate(&action, &context).expect("executor should be selected");

    assert!(matches!(
        request,
        GuardianApprovalRequest::ExecCommand { cwd: request_cwd, guardian_cwd, .. }
            if request_cwd == &cwd
                && guardian_cwd == &LegacyAppPathString::from_string(expected_cwd)
    ));
    assert_eq!(
        action
            .action
            .as_ref()
            .expect("approval action should render"),
        &serde_json::json!({
            "tool": "exec_command",
            "environment_id": codex_exec_server::REMOTE_ENVIRONMENT_ID,
            "command": ["git", "status"],
            "cwd": expected_cwd,
            "sandbox_permissions": "use_default",
            "tty": false,
        }),
    );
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
    let mut context = GuardianReviewContext::from(&turn);
    context.approval_policy = AskForApproval::OnRequest;
    let request = runtime::ReviewAction::from(request);
    let decision =
        super::independent_approval_decision(&session, &context, &request, Some(&cancellation))
            .await;
    assert_eq!(decision, None);

    cancellation.cancel();
    let decision =
        super::independent_approval_decision(&session, &context, &request, Some(&cancellation))
            .await;
    assert_eq!(decision, Some(ReviewDecision::Abort));
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(
            event.msg,
            EventMsg::GuardianAssessment(_) | EventMsg::GuardianWarning(_)
        ));
    }
}
