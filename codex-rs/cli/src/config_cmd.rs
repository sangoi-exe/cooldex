use anyhow::Context;
use clap::Parser;
use codex_config::CONFIG_TOML_FILE;
use codex_config::ConfigLoadOptions;
use codex_config::NoopThreadConfigLoader;
use codex_config::loader::ensure_user_config_write_targets_distinct;
use codex_config::loader::load_config_layers_state;
use codex_config::loader::read_existing_config;
use codex_core::config::find_codex_home;
use codex_core::config::global_config::update_global_config;
use codex_exec_server::LOCAL_FS;
use codex_tui::Cli as TuiCli;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_cli::CliConfigOverrides;
use codex_utils_path::resolve_symlink_write_paths;
use codex_utils_path::write_atomically;

#[cfg(test)]
#[path = "config_cmd_tests.rs"]
mod tests;

#[derive(Debug, Parser)]
pub(super) struct ConfigCommand {
    #[command(subcommand)]
    command: ConfigSubcommand,
}

#[derive(Debug, clap::Subcommand)]
enum ConfigSubcommand {
    /// Add missing global settings while preserving existing values and comments.
    Update(UpdateArgs),
}

#[derive(Debug, clap::Args)]
struct UpdateArgs {
    /// Error out on unrecognized configuration fields.
    #[arg(long = "strict-config")]
    strict_config: bool,
}

pub(super) async fn run(
    command: ConfigCommand,
    overrides: &CliConfigOverrides,
    interactive: &TuiCli,
    remote: Option<&str>,
    remote_auth_token_env: Option<&str>,
) -> anyhow::Result<()> {
    reject_options(overrides, interactive, remote, remote_auth_token_env)?;
    let ConfigSubcommand::Update(args) = command.command;
    let codex_home = find_codex_home()?;
    let status = update_in_home(
        &codex_home,
        ConfigLoadOptions {
            strict_config: interactive.strict_config || args.strict_config,
            ..Default::default()
        },
    )
    .await?;
    let path = codex_home.join(CONFIG_TOML_FILE);
    match status {
        UpdateStatus::Updated => println!("Updated {}", path.display()),
        UpdateStatus::Unchanged => println!("Unchanged {}", path.display()),
    }
    Ok(())
}

fn reject_options(
    overrides: &CliConfigOverrides,
    interactive: &TuiCli,
    remote: Option<&str>,
    remote_auth_token_env: Option<&str>,
) -> anyhow::Result<()> {
    super::reject_remote_mode_for_subcommand(remote, remote_auth_token_env, "config update")?;
    if !overrides.raw_overrides.is_empty()
        || !interactive.config_overrides.raw_overrides.is_empty()
        || interactive.prompt.is_some()
        || !interactive.images.is_empty()
        || interactive.model.is_some()
        || interactive.oss
        || interactive.oss_provider.is_some()
        || interactive.sandbox_mode.is_some()
        || interactive.auto_review
        || interactive.dangerously_bypass_approvals_and_sandbox
        || interactive.bypass_hook_trust
        || interactive.cwd.is_some()
        || interactive.worktree
        || !interactive.add_dir.is_empty()
        || interactive.approval_policy.is_some()
        || interactive.web_search
        || interactive.no_alt_screen
        || interactive.no_daemon
    {
        anyhow::bail!(
            "`codex config update` does not accept temporary configuration or interactive options"
        );
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum UpdateStatus {
    Updated,
    Unchanged,
}

async fn update_in_home(
    codex_home: &AbsolutePathBuf,
    options: ConfigLoadOptions,
) -> anyhow::Result<UpdateStatus> {
    let path = codex_home.join(CONFIG_TOML_FILE);
    let existing = read_existing_config(path.as_path())
        .with_context(|| format!("failed to read {}", path.display()))?
        .unwrap_or_default();
    let stack = load_config_layers_state(
        LOCAL_FS.as_ref(),
        codex_home.as_path(),
        /*cwd*/ None,
        /*cli_overrides*/ &[],
        options,
        &NoopThreadConfigLoader,
    )
    .await?;
    let updated = update_global_config(&existing, &stack, &path)?;
    if updated == existing {
        return Ok(UpdateStatus::Unchanged);
    }

    ensure_user_config_write_targets_distinct(codex_home.as_path())?;
    let write_paths = resolve_symlink_write_paths(path.as_path())?;
    write_atomically(&write_paths.write_path, &updated)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(UpdateStatus::Updated)
}
