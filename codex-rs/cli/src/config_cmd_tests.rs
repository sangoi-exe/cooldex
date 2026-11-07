use std::fs;
use std::path::Path;

use anyhow::Context;
use codex_config::LoaderOverrides;
use codex_config::loader::user_config_appendix_path;
use tempfile::TempDir;

use super::*;

fn test_options(root: &Path, strict_config: bool) -> ConfigLoadOptions {
    ConfigLoadOptions {
        loader_overrides: LoaderOverrides {
            managed_config_path: Some(root.join("managed.toml")),
            system_config_path: Some(root.join("system.toml")),
            system_requirements_path: Some(root.join("requirements.toml")),
            ..LoaderOverrides::without_managed_config_for_tests()
        },
        strict_config,
        ..Default::default()
    }
}

fn test_home(root: &TempDir) -> anyhow::Result<AbsolutePathBuf> {
    Ok(AbsolutePathBuf::from_absolute_path(
        root.path().join("home"),
    )?)
}

fn validate_args(args: &[&str]) -> anyhow::Result<bool> {
    let mut cli = crate::config_override_args::try_parse_from(args.iter().copied())?;
    crate::reject_unsupported_worktree_for_subcommand(
        cli.interactive.shared.worktree,
        &cli.subcommand,
    )?;
    cli.config_overrides
        .raw_overrides
        .extend(cli.feature_toggles.to_overrides()?);
    crate::apply_runtime_psp_override(cli.psp, &mut cli.config_overrides);
    cli.interactive
        .shared
        .take_auto_review_config_overrides(&mut cli.config_overrides);
    crate::reject_root_strict_config_for_subcommand(
        cli.interactive.strict_config,
        &cli.subcommand,
    )?;
    let Some(crate::Subcommand::Config(command)) = cli.subcommand.as_ref() else {
        anyhow::bail!("expected config command");
    };
    crate::profile_v2_for_subcommand(&cli.interactive, cli.subcommand.as_ref().unwrap())?;
    reject_options(
        &cli.config_overrides,
        &cli.interactive,
        cli.remote.remote.as_deref(),
        cli.remote.remote_auth_token_env.as_deref(),
    )?;
    let ConfigSubcommand::Update(args) = &command.command;
    Ok(cli.interactive.strict_config || args.strict_config)
}

#[test]
fn config_update_parser_and_option_gates() -> anyhow::Result<()> {
    assert!(!validate_args(&["codex", "config", "update"])?);
    assert!(validate_args(&[
        "codex",
        "--strict-config",
        "config",
        "update"
    ])?);
    assert!(validate_args(&[
        "codex",
        "config",
        "update",
        "--strict-config"
    ])?);
    assert!(crate::config_override_args::try_parse_from(["codex", "config"]).is_err());
    assert!(crate::config_override_args::try_parse_from(["codex", "config", "doctor"]).is_err());

    for args in [
        vec!["codex", "--profile", "work", "config", "update"],
        vec![
            "codex",
            "--remote",
            "ws://localhost:1234",
            "config",
            "update",
        ],
        vec![
            "codex",
            "--remote-auth-token-env",
            "TOKEN",
            "config",
            "update",
        ],
        vec!["codex", "-c", "model=override", "config", "update"],
        vec!["codex", "--config", "model=override", "config", "update"],
        vec!["codex", "config", "-c", "model=override", "update"],
        vec!["codex", "config", "update", "-c", "model=override"],
        vec!["codex", "config", "update", "--config", "model=override"],
        vec!["codex", "--enable", "plugin_auto_sync", "config", "update"],
        vec!["codex", "config", "update", "--disable", "plugin_auto_sync"],
        vec!["codex", "--psp", "config", "update"],
        vec!["codex", "--model", "selected", "config", "update"],
        vec!["codex", "--sandbox", "read-only", "config", "update"],
        vec!["codex", "--approve-for-me", "config", "update"],
        vec!["codex", "--search", "config", "update"],
        vec!["codex", "--cd", "/tmp", "config", "update"],
    ] {
        crate::config_override_args::try_parse_from(args.iter().copied())
            .with_context(|| format!("expected options to parse: {args:?}"))?;
        assert!(validate_args(&args).is_err(), "accepted {args:?}");
    }
    Ok(())
}

#[tokio::test]
async fn fresh_update_creates_global_file_without_appendix_and_repeats_unchanged()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = test_home(&root)?;
    let path = home.join(CONFIG_TOML_FILE);

    assert_eq!(
        update_in_home(&home, test_options(root.path(), true)).await?,
        UpdateStatus::Updated
    );
    let contents = fs::read_to_string(path.as_path())?;
    let value: toml::Value = toml::from_str(&contents)?;
    assert_eq!(
        value["features"]["local_thread_store_compression"].as_bool(),
        Some(false)
    );
    assert_eq!(
        value["include_permissions_instructions"].as_bool(),
        Some(true)
    );
    assert!(!user_config_appendix_path(home.as_path()).exists());

    assert_eq!(
        update_in_home(&home, test_options(root.path(), true)).await?,
        UpdateStatus::Unchanged
    );
    assert_eq!(fs::read_to_string(path.as_path())?, contents);
    assert!(!user_config_appendix_path(home.as_path()).exists());
    Ok(())
}

#[tokio::test]
async fn update_preserves_existing_rows_comments_and_appendix() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = test_home(&root)?;
    fs::create_dir(home.as_path())?;
    let path = home.join(CONFIG_TOML_FILE);
    let appendix_path = user_config_appendix_path(home.as_path());
    let main = r#"model = "selected" # model comment
unknown = "keep" # unknown comment

[features]
plugin_auto_sync = true # explicit preference

[mcp_servers.example]
command = "existing-command" # server comment

[projects."/existing"]
trust_level = "trusted" # project comment

[[skills.config]]
name = "old-skill" # skill comment
enabled = true

[plugins."chosen@market"]
enabled = true # plugin comment
"#;
    let appendix = "# authoritative appendix\n[plugins.\"other@market\"]\nenabled = false\n";
    fs::write(path.as_path(), main)?;
    fs::write(&appendix_path, appendix)?;

    assert_eq!(
        update_in_home(&home, test_options(root.path(), false)).await?,
        UpdateStatus::Updated
    );
    let contents = fs::read_to_string(path.as_path())?;
    let value: toml::Value = toml::from_str(&contents)?;
    assert_eq!(value["model"].as_str(), Some("selected"));
    assert_eq!(value["unknown"].as_str(), Some("keep"));
    assert_eq!(value["features"]["plugin_auto_sync"].as_bool(), Some(true));
    assert_eq!(
        value["mcp_servers"]["example"]["command"].as_str(),
        Some("existing-command")
    );
    assert_eq!(
        value["projects"]["/existing"]["trust_level"].as_str(),
        Some("trusted")
    );
    assert_eq!(
        value["skills"]["config"][0]["name"].as_str(),
        Some("old-skill")
    );
    assert_eq!(
        value["plugins"]["chosen@market"]["enabled"].as_bool(),
        Some(true)
    );
    for comment in [
        "model comment",
        "unknown comment",
        "explicit preference",
        "server comment",
        "project comment",
        "skill comment",
        "plugin comment",
    ] {
        assert!(contents.contains(comment), "lost {comment}");
    }
    assert_eq!(fs::read_to_string(&appendix_path)?, appendix);
    assert_eq!(
        update_in_home(&home, test_options(root.path(), false)).await?,
        UpdateStatus::Unchanged
    );
    assert_eq!(fs::read_to_string(path.as_path())?, contents);
    assert_eq!(fs::read_to_string(appendix_path)?, appendix);
    Ok(())
}

#[tokio::test]
async fn update_uses_native_inherited_global_settings() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = test_home(&root)?;
    fs::write(
        root.path().join("system.toml"),
        "[tui]\nvim_mode_default = true\n",
    )?;
    fs::write(
        root.path().join("requirements.toml"),
        "cli_auth_credentials_store = 'keyring'\n",
    )?;

    update_in_home(&home, test_options(root.path(), false)).await?;
    let contents = fs::read_to_string(home.join(CONFIG_TOML_FILE).as_path())?;
    let value: toml::Value = toml::from_str(&contents)?;
    assert!(
        value
            .get("tui")
            .and_then(|tui| tui.get("vim_mode_default"))
            .is_none()
    );
    assert!(contents.contains("# tui.vim_mode_default:"));
    assert!(value.get("cli_auth_credentials_store").is_none());
    assert!(contents.contains("# cli_auth_credentials_store:"));
    Ok(())
}

#[tokio::test]
async fn malformed_main_or_appendix_and_strict_unknown_fields_fail_without_writes()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = test_home(&root)?;
    fs::create_dir(home.as_path())?;
    let path = home.join(CONFIG_TOML_FILE);
    let appendix_path = user_config_appendix_path(home.as_path());

    let malformed_main = "model = [\n";
    fs::write(path.as_path(), malformed_main)?;
    assert!(
        update_in_home(&home, test_options(root.path(), false))
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(path.as_path())?, malformed_main);
    assert!(!appendix_path.exists());

    let main = "model = 'selected'\n";
    let malformed_appendix = "[plugins\n";
    fs::write(path.as_path(), main)?;
    fs::write(&appendix_path, malformed_appendix)?;
    assert!(
        update_in_home(&home, test_options(root.path(), false))
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(path.as_path())?, main);
    assert_eq!(fs::read_to_string(&appendix_path)?, malformed_appendix);

    fs::remove_file(path.as_path())?;
    assert!(
        update_in_home(&home, test_options(root.path(), false))
            .await
            .is_err()
    );
    assert!(!path.as_path().exists());
    assert_eq!(fs::read_to_string(&appendix_path)?, malformed_appendix);

    fs::remove_file(&appendix_path)?;
    let unknown = "unknown_field_for_strict_config = 'keep'\n";
    fs::write(path.as_path(), unknown)?;
    assert!(
        update_in_home(&home, test_options(root.path(), true))
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(path.as_path())?, unknown);
    assert_eq!(
        update_in_home(&home, test_options(root.path(), false)).await?,
        UpdateStatus::Updated
    );
    assert!(fs::read_to_string(path.as_path())?.contains(unknown.trim()));

    fs::remove_file(path.as_path())?;
    fs::create_dir(path.as_path())?;
    assert!(
        update_in_home(&home, test_options(root.path(), false))
            .await
            .is_err()
    );
    assert!(path.as_path().is_dir());
    assert!(!appendix_path.exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn update_follows_valid_main_symlink_and_rejects_dangling_or_cyclic_links()
-> anyhow::Result<()> {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir()?;
    let home = test_home(&root)?;
    fs::create_dir(home.as_path())?;
    let path = home.join(CONFIG_TOML_FILE);
    let target = home.join("actual.toml");
    fs::write(target.as_path(), "model = 'linked' # linked comment\n")?;
    symlink("actual.toml", path.as_path())?;

    assert_eq!(
        update_in_home(&home, test_options(root.path(), false)).await?,
        UpdateStatus::Updated
    );
    assert!(
        fs::symlink_metadata(path.as_path())?
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_link(path.as_path())?, Path::new("actual.toml"));
    let contents = fs::read_to_string(target.as_path())?;
    assert!(contents.contains("model = 'linked' # linked comment"));
    assert_eq!(
        update_in_home(&home, test_options(root.path(), false)).await?,
        UpdateStatus::Unchanged
    );

    fs::remove_file(path.as_path())?;
    symlink("missing.toml", path.as_path())?;
    assert!(
        update_in_home(&home, test_options(root.path(), false))
            .await
            .is_err()
    );
    assert_eq!(fs::read_link(path.as_path())?, Path::new("missing.toml"));
    assert!(!home.join("missing.toml").as_path().exists());

    fs::remove_file(path.as_path())?;
    symlink(CONFIG_TOML_FILE, path.as_path())?;
    assert!(
        update_in_home(&home, test_options(root.path(), false))
            .await
            .is_err()
    );
    assert_eq!(fs::read_link(path.as_path())?, Path::new(CONFIG_TOML_FILE));
    assert_eq!(fs::read_to_string(target.as_path())?, contents);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn update_rejects_shared_main_and_appendix_write_target() -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir()?;
    let home = test_home(&root)?;
    fs::create_dir(home.as_path())?;
    let path = home.join(CONFIG_TOML_FILE);
    let appendix_path = user_config_appendix_path(home.as_path());
    let main = "[plugins.demo]\nenabled = true\n";
    fs::write(path.as_path(), main)?;
    symlink(CONFIG_TOML_FILE, &appendix_path)?;

    let error = update_in_home(&home, test_options(root.path(), false))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("same write target"));
    assert_eq!(fs::read_to_string(path.as_path())?, main);
    assert_eq!(fs::read_link(appendix_path)?, Path::new(CONFIG_TOML_FILE));
    Ok(())
}
