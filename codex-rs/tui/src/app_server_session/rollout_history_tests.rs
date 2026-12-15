use super::super::ForkGoalContinuation;
use super::super::ForkPermissionMode;
use super::super::ResumeModelSettings;
use super::super::ThreadParamsMode;
use crate::legacy_core::config::Config;
use crate::legacy_core::config::ConfigBuilder;
use app_test_support::create_fake_rollout;
use codex_protocol::ThreadId;
use color_eyre::eyre::Result;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

async fn build_config(temp_dir: &TempDir) -> Config {
    ConfigBuilder::default()
        .codex_home(temp_dir.path().to_path_buf())
        .build()
        .await
        .expect("config should build")
}

#[tokio::test]
async fn remote_resume_restores_saved_server_profile_without_permission_overrides() -> Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.toml"),
        "default_permissions = \":workspace\"\n[permissions.server-only]\nextends = \":read-only\"\n",
    )?;
    let config = build_config(&home).await;
    let client_config = ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .cli_overrides(vec![(
            "default_permissions".to_string(),
            ":workspace".into(),
        )])
        .harness_overrides(crate::legacy_core::config::ConfigOverrides {
            default_permissions: Some(":read-only".into()),
            ..Default::default()
        })
        .build()
        .await?;
    let thread_id = ThreadId::from_string(
        &create_fake_rollout(
            home.path(),
            "2025-01-05T12-00-00",
            "2025-01-05T12:00:00Z",
            "Saved user message",
            Some(config.model_provider_id.as_str()),
            /*git_info*/ None,
        )
        .expect("create source rollout"),
    )?;
    let mut server = crate::start_embedded_app_server_for_picker(&config).await?;
    server.thread_params_mode = ThreadParamsMode::Remote;
    let local_settings = crate::local_settings::LocalSettings::from(&client_config);
    let initial = server
        .resume_thread(
            &local_settings,
            client_config.clone(),
            thread_id,
            ResumeModelSettings::RestoreFromThread,
        )
        .await?;
    assert_eq!(
        initial
            .session
            .active_permission_profile
            .map(|profile| profile.id),
        Some(":workspace".to_string())
    );
    server
        .thread_settings_update(codex_app_server_protocol::ThreadSettingsUpdateParams {
            thread_id: thread_id.to_string(),
            permissions: Some("server-only".into()),
            approval_policy: Some(codex_app_server_protocol::AskForApproval::Never),
            approvals_reviewer: Some(codex_app_server_protocol::ApprovalsReviewer::User),
            ..Default::default()
        })
        .await?;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(codex_app_server_client::AppServerEvent::ServerNotification(notification)) =
                server.next_event().await.map(|event| event.event)
                && let codex_app_server_protocol::ServerNotification::ThreadSettingsUpdated(
                    settings,
                ) = *notification
                && settings.thread_id == thread_id.to_string()
                && settings
                    .thread_settings
                    .active_permission_profile
                    .as_ref()
                    .is_some_and(|profile| profile.id == "server-only")
            {
                break;
            }
        }
    })
    .await?;
    server.shutdown().await?;

    let mut server = crate::start_embedded_app_server_for_picker(&config).await?;
    server.thread_params_mode = ThreadParamsMode::Remote;
    for mode in [ThreadParamsMode::Embedded, ThreadParamsMode::Remote] {
        server.thread_params_mode = mode;
        let resumed = server
            .resume_thread_with_permission_overrides(
                &local_settings,
                client_config.clone(),
                thread_id,
                ResumeModelSettings::RestoreFromThread,
                crate::resume_permissions::ResumePermissions::default(),
            )
            .await?;
        assert_eq!(
            (
                resumed
                    .session
                    .active_permission_profile
                    .map(|profile| profile.id),
                resumed.session.approval_policy,
                resumed.session.approvals_reviewer,
            ),
            (
                Some("server-only".to_string()),
                codex_app_server_protocol::AskForApproval::Never,
                codex_protocol::config_types::ApprovalsReviewer::User,
            ),
        );
    }
    // With no new selection, remote forks retain the saved profile.
    let forked = server
        .fork_thread_at(
            &local_settings,
            client_config.clone(),
            thread_id,
            /*last_turn_id*/ None,
            /*before_turn_id*/ None,
            ForkGoalContinuation::StartIfIdle,
            /*selected_profile*/ None,
        )
        .await?;
    assert_eq!(
        forked
            .session
            .active_permission_profile
            .as_ref()
            .map(|profile| profile.id.as_str()),
        Some("server-only")
    );
    assert_eq!(
        forked.session.approval_policy,
        codex_app_server_protocol::AskForApproval::Never
    );
    assert_eq!(
        forked.session.approvals_reviewer,
        codex_protocol::config_types::ApprovalsReviewer::User
    );
    let side = server
        .fork_side_thread(
            &local_settings,
            client_config,
            thread_id,
            /*selected_profile*/ None,
        )
        .await?;
    assert_eq!(
        side.session.active_permission_profile.unwrap().id,
        "server-only"
    );
    let explicit_config = ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .harness_overrides(crate::legacy_core::config::ConfigOverrides {
            sandbox_mode: Some(codex_protocol::config_types::SandboxMode::ReadOnly),
            approval_policy: Some(codex_protocol::protocol::AskForApproval::OnRequest),
            ..Default::default()
        })
        .build()
        .await?;
    let explicit_fork = server
        .fork_thread_with_permission_mode(
            &local_settings,
            explicit_config,
            thread_id,
            ForkPermissionMode::OverrideFromCurrentConfig {
                approvals_reviewer: false,
            },
        )
        .await?;
    assert_eq!(
        explicit_fork.session.approval_policy,
        codex_app_server_protocol::AskForApproval::OnRequest
    );
    assert_eq!(
        explicit_fork.session.permission_profile,
        codex_protocol::models::PermissionProfile::read_only()
    );
    server.shutdown().await?;
    let extra = tempfile::tempdir()?;
    let mut overrides = crate::legacy_core::config::ConfigOverrides {
        default_permissions: Some(":workspace".into()),
        additional_writable_roots: vec![extra.path().to_path_buf()],
        ..Default::default()
    };
    let config = ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .harness_overrides(overrides.clone())
        .build()
        .await?;
    let mut server = crate::start_embedded_app_server_for_picker(&config).await?;
    overrides.default_permissions = None; // Exercise --add-dir without a profile flag.
    let permissions =
        crate::resume_permissions::ResumePermissions::from_overrides(&config, &overrides);
    let resumed = server
        .resume_thread_with_permission_overrides(
            &local_settings,
            config.clone(),
            thread_id,
            ResumeModelSettings::RestoreFromThread,
            permissions,
        )
        .await?;
    assert_eq!(
        resumed.session.runtime_workspace_roots,
        config.workspace_roots
    );
    assert!(
        resumed
            .session
            .permission_profile
            .file_system_sandbox_policy()
            .can_write_local_path_with_cwd(extra.path(), config.cwd.as_path())
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn viewing_thread_reads_history_without_resuming_it() -> Result<()> {
    let codex_home = tempfile::tempdir()?;
    let config = build_config(&codex_home).await;
    let thread_id = ThreadId::from_string(
        &create_fake_rollout(
            codex_home.path(),
            "2025-01-05T12-00-00",
            "2025-01-05T12:00:00Z",
            "Saved user message",
            Some(config.model_provider_id.as_str()),
            /*git_info*/ None,
        )
        .expect("create source rollout"),
    )?;
    let mut app_server = crate::start_embedded_app_server_for_picker(&config).await?;
    let next_request_id = app_server.next_request_id;
    let (viewed, notice) = app_server
        .read_thread_for_viewing(
            &config,
            &crate::local_settings::LocalSettings::from(&config),
            thread_id,
        )
        .await?;

    assert_eq!(notice, None);
    assert_eq!(viewed.session.thread_id, thread_id);
    assert!(!viewed.turns.is_empty());
    assert!(!viewed.blocks_direct_input);
    assert!(app_server.next_request_id > next_request_id);
    app_server.shutdown().await?;
    Ok(())
}

#[test]
fn only_active_writer_failures_offer_read_only_view() {
    let conflict = color_eyre::eyre::eyre!("thread already has an active writer (code -32600)");
    let unrelated = color_eyre::eyre::eyre!("thread not found (code -32600)");
    assert!(crate::app_server_session::is_active_writer_error(&conflict));
    assert!(!crate::app_server_session::is_active_writer_error(
        &unrelated
    ));
}

#[tokio::test]
async fn resume_loads_history_after_picker_server_replacement() -> Result<()> {
    let codex_home = tempfile::tempdir().expect("tempdir");
    let config = build_config(&codex_home).await;
    let thread_id = ThreadId::from_string(
        &create_fake_rollout(
            codex_home.path(),
            "2025-01-05T12-00-00",
            "2025-01-05T12:00:00Z",
            "Saved user message",
            Some(config.model_provider_id.as_str()),
            /*git_info*/ None,
        )
        .expect("create source rollout"),
    )?;
    let mut picker_app_server = crate::start_embedded_app_server_for_picker(&config).await?;
    picker_app_server
        .thread_read(thread_id, /*include_turns*/ false)
        .await?;
    picker_app_server.shutdown().await?;

    let mut app_server = crate::start_embedded_app_server_for_picker(&config).await?;
    let resumed = app_server
        .resume_thread(
            &crate::local_settings::LocalSettings::from(&config),
            config,
            thread_id,
            ResumeModelSettings::RestoreFromThread,
        )
        .await?;

    assert!(!resumed.turns.is_empty());
    app_server.shutdown().await?;
    Ok(())
}
