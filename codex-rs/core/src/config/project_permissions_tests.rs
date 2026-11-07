use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use super::*;
use crate::config::Config;
use crate::config::ConfigBuilder;
use crate::config::ConfigOverrides;
use codex_config::CONFIG_TOML_FILE;
use codex_config::test_support::CloudConfigBundleFixture;
use codex_utils_absolute_path::AbsolutePathBuf;
use tempfile::TempDir;
use toml::Value as TomlValue;

struct ProjectFixture {
    home: TempDir,
    root: TempDir,
    cwd: PathBuf,
}

impl ProjectFixture {
    fn new() -> io::Result<Self> {
        let home = TempDir::new()?;
        let root = TempDir::new()?;
        fs::create_dir(root.path().join(".git"))?;
        fs::write(root.path().join(".git/HEAD"), "ref: refs/heads/main\n")?;
        let cwd = root.path().join("src");
        fs::create_dir(&cwd)?;
        let cwd = fs::canonicalize(cwd)?;
        Ok(Self { home, root, cwd })
    }

    fn builder(&self) -> ConfigBuilder {
        ConfigBuilder::without_managed_config_for_tests()
            .codex_home(self.home.path().to_path_buf())
            .fallback_cwd(Some(self.cwd.clone()))
            .observe_user_config(true)
    }

    fn write_user(
        &self,
        preamble: &str,
        cwd_settings: &str,
        root_settings: &str,
        global_trust: bool,
    ) -> io::Result<()> {
        let trust = if global_trust {
            "trust_level = \"trusted\""
        } else {
            ""
        };
        fs::write(
            self.home.path().join(CONFIG_TOML_FILE),
            format!(
                "{preamble}\n[windows]\nsandbox = \"elevated\"\n[projects]\n{trust}\n[projects.{}]\n{cwd_settings}\n[projects.{}]\n{root_settings}\n",
                toml_path(&self.cwd),
                toml_path(&fs::canonicalize(self.root.path())?),
            ),
        )
    }

    fn write_project(&self, contents: &str) -> io::Result<()> {
        let directory = self.root.path().join(".codex");
        fs::create_dir_all(&directory)?;
        fs::write(directory.join(CONFIG_TOML_FILE), contents)
    }

    fn write_cwd_project(&self, contents: &str) -> io::Result<()> {
        let directory = self.cwd.join(".codex");
        fs::create_dir_all(&directory)?;
        fs::write(directory.join(CONFIG_TOML_FILE), contents)
    }
}

fn toml_path(path: &Path) -> String {
    TomlValue::String(path.to_string_lossy().into_owned()).to_string()
}

fn is_writable(config: &Config, path: &Path) -> bool {
    config
        .permissions
        .file_system_sandbox_policy()
        .can_write_local_path_with_cwd(path, config.cwd.as_path())
}

#[tokio::test]
async fn layered_project_fields_respect_path_and_source_precedence() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    fixture.write_user(
        "sandbox_mode = \"read-only\"\n[sandbox_workspace_write]\nnetwork_access = false",
        "sandbox_mode = \"workspace-write\"",
        "network_access = true",
        true,
    )?;
    let config = fixture.builder().build().await?;
    assert!(config.active_project.is_trusted());
    assert!(is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Enabled,
    );

    fixture.write_project(
        "sandbox_mode = \"read-only\"\n[sandbox_workspace_write]\nnetwork_access = false\n",
    )?;
    let config = fixture.builder().build().await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );

    fixture.write_user(
        "sandbox_mode = \"read-only\"\n[sandbox_workspace_write]\nnetwork_access = false",
        "sandbox_mode = \"workspace-write\"\nnetwork_access = true",
        "network_access = true",
        true,
    )?;
    fixture.write_project(&format!(
        "[projects.{}]\nnetwork_access = false\n",
        toml_path(&fs::canonicalize(fixture.root.path())?),
    ))?;
    let config = fixture.builder().build().await?;
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Enabled,
    );

    fixture.write_project(&format!(
        "[projects.{}]\nsandbox_mode = \"workspace-write\"\nnetwork_access = true\n",
        toml_path(&fixture.cwd),
    ))?;
    fixture.write_cwd_project(
        "sandbox_mode = \"read-only\"\n[sandbox_workspace_write]\nnetwork_access = false\n",
    )?;
    let config = fixture.builder().build().await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );

    fixture.write_cwd_project(&format!(
        "sandbox_mode = \"read-only\"\n[sandbox_workspace_write]\nnetwork_access = false\n[projects.{}]\nsandbox_mode = \"workspace-write\"\nnetwork_access = true\n",
        toml_path(&fixture.cwd),
    ))?;
    let config = fixture.builder().build().await?;
    assert!(is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Enabled,
    );
    Ok(())
}

#[tokio::test]
async fn explicit_mode_and_session_fields_override_only_their_project_fields() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    fixture.write_user(
        "",
        "sandbox_mode = \"workspace-write\"\nnetwork_access = true",
        "",
        true,
    )?;
    let config = fixture
        .builder()
        .harness_overrides(ConfigOverrides {
            sandbox_mode: Some(SandboxMode::ReadOnly),
            ..Default::default()
        })
        .build()
        .await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Enabled,
    );

    let config = fixture
        .builder()
        .cli_overrides(vec![
            ("sandbox_mode".into(), TomlValue::String("read-only".into())),
            (
                "sandbox_workspace_write.network_access".into(),
                TomlValue::Boolean(false),
            ),
        ])
        .build()
        .await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );

    fixture.write_user(
        "",
        "sandbox_mode = \"danger-full-access\"\nnetwork_access = false",
        "",
        true,
    )?;
    let config = fixture
        .builder()
        .harness_overrides(ConfigOverrides {
            permission_profile: Some(PermissionProfile::read_only()),
            ..Default::default()
        })
        .build()
        .await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );
    Ok(())
}

#[tokio::test]
async fn disabled_project_layer_does_not_outrank_user_project_fields() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    fixture.write_user(
        "",
        "trust_level = \"untrusted\"\nsandbox_mode = \"read-only\"\nnetwork_access = true",
        "",
        false,
    )?;
    fixture.write_project(
        "sandbox_mode = \"danger-full-access\"\n[sandbox_workspace_write]\nnetwork_access = false\n",
    )?;
    let config = fixture.builder().build().await?;
    assert!(config.active_project.is_untrusted());
    assert!(
        config
            .config_layer_stack
            .all_layers_low_to_high()
            .any(|layer| {
                matches!(layer.name, ConfigLayerSource::Project { .. }) && layer.is_disabled()
            })
    );
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Enabled,
    );
    Ok(())
}

#[tokio::test]
async fn network_only_project_customizes_read_only_without_reselectable_profile() -> io::Result<()>
{
    let fixture = ProjectFixture::new()?;
    fixture.write_user("", "", "", false)?;
    let baseline = fixture.builder().build().await?;
    assert!(!is_writable(&baseline, &fixture.cwd));
    assert_eq!(
        baseline.permissions.active_permission_profile().unwrap().id,
        ":read-only",
    );
    assert_eq!(
        baseline.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );

    fixture.write_user(
        "[sandbox_workspace_write]",
        "network_access = true",
        "",
        false,
    )?;
    let config = fixture
        .builder()
        .cli_overrides(vec![(
            "sandbox_workspace_write".into(),
            TomlValue::Table(Default::default()),
        )])
        .build()
        .await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Enabled,
    );
    assert_eq!(config.permissions.active_permission_profile(), None);
    Ok(())
}

#[tokio::test]
async fn global_root_opt_out_filters_both_sinks_but_keeps_explicit_grants() -> io::Result<()> {
    let dropped_dir = TempDir::new()?;
    let explicit_dir = TempDir::new()?;
    let dropped = fs::canonicalize(dropped_dir.path())?;
    let explicit = fs::canonicalize(explicit_dir.path())?;
    let dropped_abs = AbsolutePathBuf::from_absolute_path(&dropped)?;
    let explicit_abs = AbsolutePathBuf::from_absolute_path(&explicit)?;
    for legacy_mode in [false, true] {
        let fixture = ProjectFixture::new()?;
        let mode = if legacy_mode {
            "sandbox_mode = \"workspace-write\"\n"
        } else {
            ""
        };
        let preamble = format!(
            "{mode}[sandbox_workspace_write]\nwritable_roots = [{}, {}]\nexclude_tmpdir_env_var = true\nexclude_slash_tmp = true",
            toml_path(&dropped),
            toml_path(&explicit),
        );
        fixture.write_user(&preamble, "", "", true)?;
        let baseline = fixture.builder().build().await?;
        assert!(baseline.workspace_roots.contains(&dropped_abs));
        assert!(is_writable(&baseline, &dropped));

        fixture.write_user(&preamble, "inherit_global_writable_roots = false", "", true)?;
        // An empty higher parent table must not hide the global roots producer.
        fixture.write_project("[sandbox_workspace_write]\nnetwork_access = false\n")?;
        let config = fixture
            .builder()
            .harness_overrides(ConfigOverrides {
                additional_writable_roots: vec![explicit.clone()],
                ..Default::default()
            })
            .build()
            .await?;
        assert!(!config.workspace_roots.contains(&dropped_abs));
        assert!(config.workspace_roots.contains(&explicit_abs));
        assert!(is_writable(&config, &fixture.cwd));
        assert!(!is_writable(&config, &dropped));
        assert!(is_writable(&config, &explicit));
        assert!(
            !config
                .permissions
                .permission_profile()
                .file_system_sandbox_policy()
                .can_write_local_path_with_cwd(&dropped, &fixture.cwd)
        );

        let config = fixture
            .builder()
            .harness_overrides(ConfigOverrides {
                workspace_roots: Some(Vec::new()),
                ..Default::default()
            })
            .build()
            .await?;
        assert!(config.workspace_roots.is_empty());
        assert!(!is_writable(&config, &dropped));
    }
    Ok(())
}

#[tokio::test]
async fn project_and_session_root_producers_survive_global_opt_out() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    let global_dir = TempDir::new()?;
    let project_dir = TempDir::new()?;
    let session_dir = TempDir::new()?;
    let global = fs::canonicalize(global_dir.path())?;
    let project = fs::canonicalize(project_dir.path())?;
    let session = fs::canonicalize(session_dir.path())?;
    let preamble = format!(
        "sandbox_mode = \"workspace-write\"\n[sandbox_workspace_write]\nwritable_roots = [{}]\nexclude_tmpdir_env_var = true\nexclude_slash_tmp = true",
        toml_path(&global),
    );
    fixture.write_user(&preamble, "inherit_global_writable_roots = false", "", true)?;
    fixture.write_project(&format!(
        "[sandbox_workspace_write]\nwritable_roots = [{}]\n",
        toml_path(&project),
    ))?;
    let config = fixture.builder().build().await?;
    assert!(!is_writable(&config, &global));
    assert!(is_writable(&config, &project));

    let config = fixture
        .builder()
        .cli_overrides(vec![(
            "sandbox_workspace_write.writable_roots".into(),
            TomlValue::Array(vec![TomlValue::String(
                session.to_string_lossy().into_owned(),
            )]),
        )])
        .build()
        .await?;
    assert!(!is_writable(&config, &global));
    assert!(!is_writable(&config, &project));
    assert!(is_writable(&config, &session));

    let config = fixture
        .builder()
        .cli_overrides(vec![(
            "sandbox_workspace_write.writable_roots".into(),
            TomlValue::Array(Vec::new()),
        )])
        .build()
        .await?;
    assert!(!is_writable(&config, &global));
    assert!(!is_writable(&config, &project));
    assert!(is_writable(&config, &fixture.cwd));
    Ok(())
}

#[tokio::test]
async fn named_profile_roots_survive_legacy_global_root_opt_out() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    let global_dir = TempDir::new()?;
    let named_dir = TempDir::new()?;
    let global = fs::canonicalize(global_dir.path())?;
    let named = fs::canonicalize(named_dir.path())?;
    let preamble = format!(
        "default_permissions = \"dev\"\n[sandbox_workspace_write]\nwritable_roots = [{}]\n[permissions.dev.workspace_roots]\n{} = true\n[permissions.dev.filesystem]\n\":root\" = \"read\"\n\":workspace_roots\" = \"write\"\n",
        toml_path(&global),
        toml_path(&named),
    );
    fixture.write_user(&preamble, "inherit_global_writable_roots = false", "", true)?;
    let config = fixture.builder().build().await?;
    assert!(!is_writable(&config, &global));
    assert!(is_writable(&config, &named));
    assert_eq!(
        config.permissions.active_permission_profile().unwrap().id,
        "dev"
    );
    Ok(())
}

#[test]
fn matched_project_field_requires_a_real_layer_producer() {
    let matched = ProjectPermissionMatches {
        sandbox_mode: Some(ProjectPermissionMatch {
            key: "/repo".into(),
            value: SandboxMode::WorkspaceWrite,
        }),
        ..Default::default()
    };
    let error = effective_project_overrides(
        &matched,
        &ConfigLayerStack::default(),
        /*harness_sandbox_mode*/ None,
        /*harness_permission_profile*/ false,
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("cannot determine the source"));

    let root = TempDir::new().unwrap();
    let mut config = ConfigToml {
        sandbox_workspace_write: Some(codex_config::types::SandboxWorkspaceWrite {
            writable_roots: vec![AbsolutePathBuf::from_absolute_path(root.path()).unwrap()],
            ..Default::default()
        }),
        ..Default::default()
    };
    let error = omit_inherited_global_roots(&mut config, &ConfigLayerStack::default()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("cannot determine the source"));
}

#[tokio::test]
async fn named_profile_accepts_only_redundant_project_choices() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    fixture.write_user(
        "default_permissions = \":read-only\"",
        "sandbox_mode = \"read-only\"\nnetwork_access = false",
        "",
        true,
    )?;
    let config = fixture.builder().build().await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.active_permission_profile().unwrap().id,
        ":read-only",
    );
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );

    fixture.write_user(
        "default_permissions = \":read-only\"",
        "network_access = true",
        "",
        true,
    )?;
    let error = fixture.builder().build().await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("project network_access"));

    fixture.write_user("", "sandbox_mode = \"workspace-write\"", "", true)?;
    let error = fixture
        .builder()
        .cli_overrides(vec![(
            "default_permissions".into(),
            TomlValue::String(":read-only".into()),
        )])
        .build()
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("project sandbox_mode"));
    Ok(())
}

#[tokio::test]
async fn network_only_named_profile_keeps_fine_grained_policy_and_proxy() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    let protected = fixture.cwd.join("secret");
    fs::create_dir(&protected)?;
    let socket = fixture.cwd.join("service.sock");
    let preamble = format!(
        r#"
default_permissions = "dev"
[features]
network_proxy = true
[permissions.dev.filesystem]
":root" = "read"
[permissions.dev.filesystem.":workspace_roots"]
"." = "write"
"secret" = "read"
[permissions.dev.network]
enabled = true
domains = {{ "allowed.example" = "allow" }}
unix_sockets = {{ {} = "allow" }}
"#,
        toml_path(&socket),
    );
    fixture.write_user(&preamble, "", "", true)?;
    let baseline = fixture.builder().build().await?;
    assert!(baseline.permissions.network.is_some());
    assert!(is_writable(&baseline, &fixture.cwd));
    assert!(!is_writable(&baseline, &protected));

    fixture.write_user(&preamble, "network_access = true", "", true)?;
    let config = fixture.builder().build().await?;
    assert_eq!(
        config.permissions.permission_profile(),
        baseline.permissions.permission_profile(),
    );
    assert_eq!(config.permissions.network, baseline.permissions.network);
    assert!(!is_writable(&config, &protected));

    fixture.write_user(
        &preamble,
        "sandbox_mode = \"workspace-write\"\nnetwork_access = true",
        "",
        true,
    )?;
    let error = fixture.builder().build().await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("project sandbox_mode"));
    Ok(())
}

#[tokio::test]
async fn project_network_conflict_does_not_change_legacy_full_access_defaults() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    let preamble =
        "sandbox_mode = \"danger-full-access\"\n[sandbox_workspace_write]\nnetwork_access = false";
    fixture.write_user(preamble, "", "", true)?;
    let baseline = fixture.builder().build().await?;
    assert_eq!(
        baseline.permissions.permission_profile(),
        &PermissionProfile::Disabled
    );

    fixture.write_user(preamble, "network_access = false", "", true)?;
    let error = fixture.builder().build().await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("danger-full-access"));
    Ok(())
}

#[tokio::test]
async fn saved_snapshot_wins_but_restored_named_profile_keeps_compatibility_checks()
-> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    fixture.write_user(
        "",
        "sandbox_mode = \"danger-full-access\"\nnetwork_access = false",
        "",
        true,
    )?;
    let config = fixture
        .builder()
        .harness_overrides(ConfigOverrides {
            persisted_permission_profile: Some(PermissionProfile::read_only()),
            ..Default::default()
        })
        .build()
        .await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );

    fixture.write_user("", "sandbox_mode = \"workspace-write\"", "", true)?;
    let error = fixture
        .builder()
        .harness_overrides(ConfigOverrides {
            persisted_permission_profile_id: Some(":read-only".into()),
            ..Default::default()
        })
        .build()
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("project sandbox_mode"));
    Ok(())
}

#[tokio::test]
async fn managed_selection_and_final_constraints_remain_authoritative() -> io::Result<()> {
    let fixture = ProjectFixture::new()?;
    fixture.write_user(
        "",
        "sandbox_mode = \"workspace-write\"\nnetwork_access = true",
        "",
        true,
    )?;
    let requirement = "default_permissions = \":read-only\"\n[allowed_permission_profiles]\n\":read-only\" = true\n";
    let config = fixture
        .builder()
        .cloud_config_bundle(
            CloudConfigBundleFixture::loader_with_enterprise_requirement(requirement),
        )
        .build()
        .await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );

    fixture.write_user(
        "default_permissions = \":read-only\"",
        "sandbox_mode = \"workspace-write\"",
        "",
        true,
    )?;
    let error = fixture
        .builder()
        .cloud_config_bundle(
            CloudConfigBundleFixture::loader_with_enterprise_requirement(requirement),
        )
        .build()
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("project sandbox_mode"));

    fixture.write_user("", "sandbox_mode = \"workspace-write\"", "", true)?;
    let config = fixture
        .builder()
        .cloud_config_bundle(
            CloudConfigBundleFixture::loader_with_enterprise_requirement(
                "allowed_sandbox_modes = [\"read-only\"]",
            ),
        )
        .build()
        .await?;
    assert!(!is_writable(&config, &fixture.cwd));

    fixture.write_user(
        "",
        "sandbox_mode = \"danger-full-access\"\nnetwork_access = false",
        "",
        true,
    )?;
    let config = fixture
        .builder()
        .cloud_config_bundle(
            CloudConfigBundleFixture::loader_with_enterprise_requirement(
                "allowed_sandbox_modes = [\"read-only\"]",
            ),
        )
        .build()
        .await?;
    assert!(!is_writable(&config, &fixture.cwd));
    assert_eq!(
        config.permissions.network_sandbox_policy(),
        NetworkSandboxPolicy::Restricted,
    );
    assert_eq!(config.permissions.active_permission_profile(), None);
    assert!(config.startup_warnings.iter().any(|warning| {
        warning.contains("permission_profile") && warning.contains("falling back")
    }));
    Ok(())
}
