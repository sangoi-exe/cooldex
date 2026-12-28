use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;

use app_test_support::MockResponsesConfig;
use codex_app_server_client::AppServerClient;
use codex_app_server_client::AppServerEvent;
use codex_app_server_client::RemoteAppServerEndpoint;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::McpServerToolCallParams;
use codex_app_server_protocol::McpServerToolCallResponse;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::SessionSource;
use codex_app_server_protocol::ThreadSource;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::ThreadStartResponse;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStartResponse;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_features::Feature;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_cargo_bin::cargo_bin;
use codex_utils_process::ProcessIdentity;
use codex_utils_process::ProcessSignal;
use codex_utils_process::send_signal;
use color_eyre::eyre::Result;
use color_eyre::eyre::WrapErr;
use core_test_support::responses;
use pretty_assertions::assert_eq;
use serde_json::json;
use serial_test::serial;
use tempfile::TempDir;
use tokio::time::Instant;
use tokio::time::sleep;
use tokio::time::timeout;

use super::*;

const PARENT_HELPER_MODE_ENV: &str = "CODEX_TEST_INSTANCE_PARENT_HELPER_MODE";
const PARENT_HELPER_HOME_ENV: &str = "CODEX_TEST_INSTANCE_PARENT_HELPER_HOME";
const PARENT_HELPER_READY_ENV: &str = "CODEX_TEST_INSTANCE_PARENT_HELPER_READY";
const SIGNAL_HELPER_READY_ENV: &str = "CODEX_TEST_INSTANCE_SIGNAL_HELPER_READY";
const SIGNAL_HELPER_IGNORE_TERM_ENV: &str = "CODEX_TEST_INSTANCE_SIGNAL_HELPER_IGNORE_TERM";
const TEST_INSTANCE_ENDPOINT_ENV: &str = "CODEX_TEST_INSTANCE_ENDPOINT";
const TEST_INSTANCE_IGNORE_PROJECT_CONFIG: &str = "CODEX_TEST_INSTANCE_IGNORE_PROJECT_CONFIG";

#[cfg(target_arch = "x86_64")]
#[path = "app_server_instance_viewers_tests.rs"]
mod viewers;

fn absolute(path: &Path) -> Result<AbsolutePathBuf> {
    AbsolutePathBuf::from_absolute_path(path).map_err(color_eyre::Report::new)
}

fn dead_identity(label: &str) -> ProcessIdentity {
    ProcessIdentity::from_parts(
        /*pid*/ u32::MAX,
        format!("{label}-boot-id"),
        /*start_ticks*/ 0,
    )
    .expect("valid dead identity")
}

async fn identity_is_active(identity: &ProcessIdentity) -> Result<bool> {
    identity
        .is_active()
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to inspect process identity: {err}"))
}

fn owner_record(
    nonce: &str,
    state: OwnerState,
    parent: ProcessIdentity,
    child: Option<ProcessIdentity>,
) -> OwnerRecord {
    OwnerRecord {
        version: OWNER_RECORD_VERSION,
        nonce: nonce.to_string(),
        state,
        parent,
        child,
    }
}

fn write_record(path: &Path, record: &OwnerRecord) -> Result<()> {
    let bytes = serde_json::to_vec(record)?;
    write_new_file(path, &bytes)
}

fn create_instance_dir(root: &Path, nonce: &str) -> Result<PathBuf> {
    let path = root.join(nonce);
    std::fs::create_dir(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(INSTANCE_ROOT_MODE))?;
    Ok(path)
}

fn owner_entries(root: &Path) -> Result<Vec<PathBuf>> {
    let mut entries = std::fs::read_dir(root)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

fn write_instance_config(home: &Path) -> Result<()> {
    std::fs::write(
        home.join("config.toml"),
        "[tui]\napp_server_mode = \"instance_child\"\n",
    )?;
    Ok(())
}

fn instance_launch(home: &Path) -> Result<InstanceChildLaunch> {
    let codex_exe = if codex_utils_cargo_bin::runfiles_available() {
        cargo_bin("codex")?
    } else {
        let test_exe = std::env::current_exe()?;
        let test_exe = test_exe.to_string_lossy();
        let quoted_test_exe = shlex::try_quote(test_exe.as_ref())?;
        let wrapper = home.join(format!("codex-test-wrapper-{}.sh", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o700)
            .open(&wrapper)?;
        writeln!(
            file,
            "#!/bin/sh\nexec {quoted_test_exe} --exact app_server_instance::tests::app_server_child_helper --ignored --nocapture"
        )?;
        file.sync_all()?;
        wrapper
    };
    instance_launch_for_exe(home, codex_exe)
}

fn instance_launch_for_exe(home: &Path, codex_exe: PathBuf) -> Result<InstanceChildLaunch> {
    Ok(InstanceChildLaunch {
        codex_exe,
        codex_home: absolute(home)?,
        cwd: absolute(home)?,
        raw_config_overrides: Vec::new(),
        profile: None,
        strict_config: false,
    })
}

fn instance_launch_with_argv_capture(
    home: &Path,
    capture_path: &Path,
    cwd_capture_path: &Path,
) -> Result<InstanceChildLaunch> {
    let test_exe = std::env::current_exe()?;
    let test_exe = test_exe.to_string_lossy();
    let capture_path = capture_path.to_string_lossy();
    let cwd_capture_path = cwd_capture_path.to_string_lossy();
    let quoted_test_exe = shlex::try_quote(test_exe.as_ref())?;
    let quoted_capture_path = shlex::try_quote(capture_path.as_ref())?;
    let quoted_cwd_capture_path = shlex::try_quote(cwd_capture_path.as_ref())?;
    let wrapper = home.join(format!("codex-argv-wrapper-{}.sh", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(&wrapper)?;
    writeln!(
        file,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > {quoted_capture_path}\npwd > {quoted_cwd_capture_path}\nexec {quoted_test_exe} --exact app_server_instance::tests::app_server_child_helper --ignored --nocapture"
    )?;
    file.sync_all()?;
    instance_launch_for_exe(home, wrapper)
}

#[tokio::test]
#[ignore]
async fn app_server_child_helper() -> Result<()> {
    let Some(socket_path) = std::env::var_os(TEST_INSTANCE_ENDPOINT_ENV).map(PathBuf::from) else {
        return Ok(());
    };
    let loader_overrides =
        if let Ok(ignore_project_config) = std::env::var(TEST_INSTANCE_IGNORE_PROJECT_CONFIG) {
            codex_config::LoaderOverrides {
                ignore_project_config: ignore_project_config.parse()?,
                ignore_user_and_project_exec_policy_rules: true,
                ..codex_config::LoaderOverrides::without_managed_config_for_tests()
            }
        } else {
            codex_config::LoaderOverrides::default()
        };
    codex_app_server::run_main_with_transport_options(
        codex_arg0::Arg0DispatchPaths {
            codex_self_exe: Some(std::env::current_exe()?),
            codex_linux_sandbox_exe: None,
            main_execve_wrapper_exe: None,
        },
        codex_utils_cli::CliConfigOverrides::default(),
        loader_overrides,
        /*strict_config*/ false,
        /*default_analytics_enabled*/ false,
        codex_app_server::AppServerTransport::UnixSocket {
            socket_path: absolute(&socket_path)?,
        },
        codex_protocol::protocol::SessionSource::Cli,
        Default::default(),
        codex_app_server::AppServerRuntimeOptions {
            plugin_startup_tasks: codex_app_server::PluginStartupTasks::Skip,
            remote_control_startup_mode:
                codex_app_server::RemoteControlStartupMode::DisabledEphemeral,
            install_shutdown_signal_handler: false,
            launch_mode: codex_app_server::AppServerLaunchMode::InstanceChild,
            ..Default::default()
        },
    )
    .await
    .map_err(color_eyre::Report::new)
    .map(|_| ())
}

fn endpoint_socket(endpoint: &RemoteAppServerEndpoint) -> &AbsolutePathBuf {
    let RemoteAppServerEndpoint::UnixSocket { socket_path } = endpoint else {
        panic!("instance child should use a Unix socket");
    };
    socket_path
}

async fn wait_for_file(path: &Path, wait: Duration) -> Result<()> {
    timeout(wait, async {
        while !path.try_exists().unwrap_or(false) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .wrap_err_with(|| format!("timed out waiting for {}", path.display()))?;
    Ok(())
}

async fn wait_for_process_exit(identity: &ProcessIdentity, wait: Duration) -> Result<()> {
    timeout(wait, async {
        while identity_is_active(identity).await? {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, color_eyre::Report>(())
    })
    .await
    .wrap_err_with(|| format!("timed out waiting for process {} to exit", identity.pid()))??;
    Ok(())
}

#[tokio::test]
async fn owner_record_serializes_strict_locale_and_timezone_independent_identity() -> Result<()> {
    let parent = ProcessIdentity::current()
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture test identity: {err}"))?;
    let nonce = Uuid::new_v4().to_string();
    let preparing = owner_record(&nonce, OwnerState::Preparing, parent.clone(), None);
    validate_record(&preparing, &nonce)?;

    let serialized = serde_json::to_value(&preparing)?;
    assert_eq!(
        serialized,
        serde_json::json!({
            "version": OWNER_RECORD_VERSION,
            "nonce": nonce,
            "state": "preparing",
            "parent": {
                "pid": parent.pid(),
                "bootId": parent.boot_id(),
                "startTicks": parent.start_ticks(),
            },
            "child": null,
        })
    );
    assert!(serialized.get("processStartTime").is_none());
    assert!(serialized["parent"].get("processStartTime").is_none());

    let ready_without_child = owner_record(&nonce, OwnerState::Ready, parent.clone(), None);
    assert!(validate_record(&ready_without_child, &nonce).is_err());
    assert!(validate_record(&preparing, &Uuid::new_v4().to_string()).is_err());

    let mut with_unknown = serde_json::to_value(&preparing)?;
    with_unknown["unexpected"] = serde_json::json!(true);
    assert!(serde_json::from_value::<OwnerRecord>(with_unknown).is_err());

    let mut with_legacy_identity = serde_json::to_value(&preparing)?;
    with_legacy_identity["parent"]["processStartTime"] = serde_json::json!("legacy value");
    assert!(serde_json::from_value::<OwnerRecord>(with_legacy_identity).is_err());

    let noncanonical_nonce = nonce.to_uppercase();
    let noncanonical = owner_record(&noncanonical_nonce, OwnerState::Preparing, parent, None);
    assert!(validate_record(&noncanonical, &noncanonical_nonce).is_err());

    let mut v1_record = preparing;
    v1_record.version = 1;
    assert!(validate_record(&v1_record, &nonce).is_err());
    Ok(())
}

#[tokio::test]
#[serial(app_server_instance)]
async fn v1_owner_and_claim_artifacts_are_preserved_byte_for_byte() -> Result<()> {
    let home = TempDir::new()?;
    let root = home.path().join("instances");
    prepare_instance_root(&root)?;
    let nonce = Uuid::new_v4().to_string();
    let claim_id = Uuid::new_v4();
    create_instance_dir(&root, &nonce)?;
    let owner_path = root.join(format!("{nonce}{OWNER_SUFFIX}"));
    let claim_path = root.join(format!("{nonce}.claim-{claim_id}.json"));
    let owner_bytes = serde_json::to_vec(&serde_json::json!({
        "version": 1,
        "nonce": nonce,
        "state": "preparing",
        "parent": {
            "pid": u32::MAX,
            "processStartTime": "legacy locale-dependent start time",
        },
        "child": null,
    }))?;
    let claim_bytes = serde_json::to_vec(&serde_json::json!({
        "version": 1,
        "nonce": nonce,
        "state": "ready",
        "parent": {
            "pid": u32::MAX,
            "processStartTime": "legacy locale-dependent start time",
        },
        "child": {
            "pid": u32::MAX,
            "processStartTime": "legacy locale-dependent start time",
        },
    }))?;
    write_new_file(&owner_path, &owner_bytes)?;
    write_new_file(&claim_path, &claim_bytes)?;

    cleanup_orphans(&root).await?;

    assert_eq!(std::fs::read(&owner_path)?, owner_bytes);
    assert_eq!(std::fs::read(&claim_path)?, claim_bytes);
    assert!(root.join(&nonce).is_dir());
    Ok(())
}

#[tokio::test]
async fn owned_state_uses_private_modes_and_publishes_preparing_first() -> Result<()> {
    let home = TempDir::new()?;
    let root = absolute(&home.path().join("instances"))?;
    prepare_instance_root(root.as_path())?;
    let parent = ProcessIdentity::current()
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture test identity: {err}"))?;

    let owned = OwnedInstanceState::create(root.clone(), parent.clone())?;
    assert_eq!(
        std::fs::metadata(root.as_path())?.permissions().mode() & 0o777,
        INSTANCE_ROOT_MODE
    );
    assert_eq!(
        std::fs::metadata(&owned.instance_dir)?.permissions().mode() & 0o777,
        INSTANCE_ROOT_MODE
    );
    assert_eq!(
        std::fs::metadata(&owned.owner_path)?.permissions().mode() & 0o777,
        OWNER_FILE_MODE
    );
    let record: OwnerRecord = serde_json::from_slice(&std::fs::read(&owned.owner_path)?)?;
    assert_eq!(
        record,
        owner_record(&owned.nonce, OwnerState::Preparing, parent, None)
    );
    owned.remove_if_owned();
    assert!(owner_entries(root.as_path())?.is_empty());
    Ok(())
}

#[tokio::test]
#[serial(app_server_instance)]
async fn orphan_cleanup_removes_only_proven_dead_owned_state() -> Result<()> {
    let home = TempDir::new()?;
    let root = home.path().join("instances");
    prepare_instance_root(&root)?;
    let mut live_process = tokio::process::Command::new("/bin/sleep")
        .arg("300")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let live_identity = ProcessIdentity::capture(live_process.id().expect("live process PID"))
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture live identity: {err}"))?;
    let dead_parent = dead_identity("dead-parent");
    let dead_child = dead_identity("dead-child");

    let preparing_nonce = Uuid::new_v4().to_string();
    write_record(
        &root.join(format!("{preparing_nonce}{OWNER_SUFFIX}")),
        &owner_record(
            &preparing_nonce,
            OwnerState::Preparing,
            dead_parent.clone(),
            None,
        ),
    )?;

    let spawned_nonce = Uuid::new_v4().to_string();
    create_instance_dir(&root, &spawned_nonce)?;
    write_record(
        &root.join(format!("{spawned_nonce}{OWNER_SUFFIX}")),
        &owner_record(
            &spawned_nonce,
            OwnerState::Spawned,
            dead_parent.clone(),
            Some(dead_child.clone()),
        ),
    )?;

    let claim_nonce = Uuid::new_v4().to_string();
    create_instance_dir(&root, &claim_nonce)?;
    write_record(
        &root.join(format!("{claim_nonce}.claim-{}.json", Uuid::new_v4())),
        &owner_record(
            &claim_nonce,
            OwnerState::Ready,
            dead_parent.clone(),
            Some(dead_child.clone()),
        ),
    )?;

    let live_nonce = Uuid::new_v4().to_string();
    write_record(
        &root.join(format!("{live_nonce}{OWNER_SUFFIX}")),
        &owner_record(
            &live_nonce,
            OwnerState::Preparing,
            live_identity.clone(),
            None,
        ),
    )?;

    let live_child_nonce = Uuid::new_v4().to_string();
    create_instance_dir(&root, &live_child_nonce)?;
    write_record(
        &root.join(format!("{live_child_nonce}{OWNER_SUFFIX}")),
        &owner_record(
            &live_child_nonce,
            OwnerState::Ready,
            dead_parent.clone(),
            Some(live_identity),
        ),
    )?;

    let malformed_nonce = Uuid::new_v4().to_string();
    create_instance_dir(&root, &malformed_nonce)?;
    write_new_file(
        &root.join(format!("{malformed_nonce}{OWNER_SUFFIX}")),
        br#"{"version":1}"#,
    )?;

    let symlink_nonce = Uuid::new_v4().to_string();
    let foreign_target = home.path().join("foreign-target");
    std::fs::create_dir(&foreign_target)?;
    symlink(&foreign_target, root.join(&symlink_nonce))?;
    write_record(
        &root.join(format!("{symlink_nonce}{OWNER_SUFFIX}")),
        &owner_record(
            &symlink_nonce,
            OwnerState::Ready,
            dead_parent,
            Some(dead_child),
        ),
    )?;

    let foreign_dir = root.join("foreign-directory");
    std::fs::create_dir(&foreign_dir)?;

    cleanup_orphans(&root).await?;

    assert!(
        !root
            .join(format!("{preparing_nonce}{OWNER_SUFFIX}"))
            .exists()
    );
    assert!(!root.join(format!("{spawned_nonce}{OWNER_SUFFIX}")).exists());
    assert!(!root.join(&spawned_nonce).exists());
    assert!(!root.join(&claim_nonce).exists());
    assert!(root.join(format!("{live_nonce}{OWNER_SUFFIX}")).exists());
    assert!(
        root.join(format!("{live_child_nonce}{OWNER_SUFFIX}"))
            .exists()
    );
    assert!(root.join(&live_child_nonce).exists());
    assert!(
        root.join(format!("{malformed_nonce}{OWNER_SUFFIX}"))
            .exists()
    );
    assert!(root.join(&malformed_nonce).exists());
    assert!(root.join(format!("{symlink_nonce}{OWNER_SUFFIX}")).exists());
    assert!(
        root.join(&symlink_nonce)
            .symlink_metadata()?
            .file_type()
            .is_symlink()
    );
    assert!(foreign_dir.exists());
    assert!(foreign_target.exists());
    live_process.kill().await?;
    live_process.wait().await?;
    Ok(())
}

#[test]
fn rename_noreplace_does_not_overwrite_a_racing_claim() -> Result<()> {
    let home = TempDir::new()?;
    let source = home.path().join("source");
    let target = home.path().join("target");
    std::fs::write(&source, "source")?;
    std::fs::write(&target, "target")?;

    assert!(rename_noreplace(&source, &target).is_err());
    assert_eq!(std::fs::read_to_string(source)?, "source");
    assert_eq!(std::fs::read_to_string(target)?, "target");
    Ok(())
}

#[tokio::test]
#[serial(app_server_instance)]
async fn instance_child_wpp_menu_reaches_matching_home_broker() -> Result<()> {
    let home = TempDir::new()?;
    let chromium_path = toml::Value::String(
        home.path()
            .join("missing-chromium")
            .to_string_lossy()
            .into_owned(),
    );
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            "[tui]\napp_server_mode = \"instance_child\"\n[whatsapp]\ntarget_number = \"15551234567\"\nchromium_path = {chromium_path}\n"
        ),
    )?;
    let started = AppServerInstance::start(instance_launch(home.path())?).await?;
    let session = crate::app_server_session::AppServerSession::new_instance_child(
        crate::backend_id::BackendId::new(),
        started.client,
        started.supervisor,
    );
    assert!(session.is_instance_child());
    assert!(session.uses_embedded_app_server());
    let result = crate::app::wpp_menu::tests::assert_private_child_menu_reaches_broker(
        &session,
        home.path(),
    )
    .await;
    session.shutdown().await?;
    result
}

#[tokio::test]
#[serial(app_server_instance)]
async fn two_instance_children_use_distinct_endpoints_and_reap_cleanly() -> Result<()> {
    let home = TempDir::new()?;
    write_instance_config(home.path())?;
    let first_launch = instance_launch(home.path())?;
    let second_launch = instance_launch(home.path())?;
    let (first, second) = tokio::join!(
        AppServerInstance::start(first_launch),
        AppServerInstance::start(second_launch)
    );
    let first = first?;
    let second = second?;

    assert_ne!(first.supervisor.endpoint(), second.supervisor.endpoint());
    assert!(
        endpoint_socket(first.supervisor.endpoint())
            .as_path()
            .exists()
    );
    assert!(
        endpoint_socket(second.supervisor.endpoint())
            .as_path()
            .exists()
    );
    let first_identity = first
        .supervisor
        .child_identity()
        .await?
        .expect("first child identity");
    let second_identity = second
        .supervisor
        .child_identity()
        .await?
        .expect("second child identity");

    let mut first_session = crate::app_server_session::AppServerSession::new_instance_child(
        crate::backend_id::BackendId::new(),
        first.client,
        first.supervisor,
    );
    let second_session = crate::app_server_session::AppServerSession::new_instance_child(
        crate::backend_id::BackendId::new(),
        second.client,
        second.supervisor,
    );
    assert!(first_session.is_instance_child());
    assert!(first_session.uses_embedded_app_server());
    assert!(second_session.is_instance_child());
    let mut picker_view = first_session.request_view();
    assert!(!picker_view.is_instance_child());
    assert!(picker_view.instance_child_endpoint().is_none());
    assert!(picker_view.next_event().await.is_none());
    let list_params = || codex_app_server_protocol::ThreadLoadedListParams {
        cursor: None,
        limit: None,
    };
    picker_view.thread_loaded_list(list_params()).await?;
    picker_view.shutdown().await?;
    assert!(identity_is_active(&first_identity).await?);
    first_session.thread_loaded_list(list_params()).await?;
    first_session.shutdown().await?;
    assert!(!identity_is_active(&first_identity).await?);
    assert!(identity_is_active(&second_identity).await?);
    second_session.shutdown().await?;
    assert!(!identity_is_active(&second_identity).await?);

    let root = home.path().join("tmp/app-server-instances");
    assert!(owner_entries(&root)?.is_empty());
    Ok(())
}

pub(crate) fn isolated_instance_launch(
    home: &Path,
    ignore_project_config: bool,
) -> Result<InstanceChildLaunch> {
    let test_exe = std::env::current_exe()?;
    let test_exe = test_exe.to_string_lossy();
    let test_exe = shlex::try_quote(test_exe.as_ref())?;
    let home_arg = home.to_string_lossy();
    let home_arg = shlex::try_quote(home_arg.as_ref())?;
    let wrapper = home.join("isolated-instance-wrapper.sh");
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(&wrapper)?;
    // The child enters the app-server through libtest. Keep the runner's stack budget while removing account and provider environment.
    writeln!(
        file,
        "#!/bin/sh\nexec /usr/bin/env -i HOME={home_arg} CODEX_HOME={home_arg} XDG_CONFIG_HOME={home_arg} XDG_CACHE_HOME={home_arg} XDG_DATA_HOME={home_arg} TMPDIR={home_arg} PATH=/usr/bin:/bin RUST_MIN_STACK=\"${{RUST_MIN_STACK:-8388608}}\" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null CODEX_TEST_INSTANCE_ENDPOINT=\"$CODEX_TEST_INSTANCE_ENDPOINT\" {TEST_INSTANCE_IGNORE_PROJECT_CONFIG}={ignore_project_config} {test_exe} --exact app_server_instance::tests::app_server_child_helper --ignored --nocapture"
    )?;
    file.sync_all()?;
    instance_launch_for_exe(home, wrapper)
}

fn stdio_start_ledger(home: &Path) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf)> {
    let ledger = home.join("stdio-starts.txt");
    let stderr = home.join("stdio-stderr.txt");
    let wrapper = home.join("stdio-fixture.sh");
    let server = std::fs::canonicalize(core_test_support::stdio_server_bin()?)?;
    let server_arg = server.to_string_lossy();
    let server_arg = shlex::try_quote(server_arg.as_ref())?;
    let ledger_arg = ledger.to_string_lossy();
    let ledger_arg = shlex::try_quote(ledger_arg.as_ref())?;
    let stderr_arg = stderr.to_string_lossy();
    let stderr_arg = shlex::try_quote(stderr_arg.as_ref())?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(&wrapper)?;
    writeln!(
        file,
        "#!/bin/sh\nprintf '%s\\n' \"$$\" >> {ledger_arg} || exit 1\nexec {server_arg} 2>> {stderr_arg}"
    )?;
    file.sync_all()?;
    Ok((wrapper, ledger, stderr, server))
}

fn observed_stdio_starts(ledger: &Path, stderr: &Path) -> Result<Vec<u32>> {
    let pids = std::fs::read_to_string(ledger)?
        .lines()
        .map(str::parse)
        .collect::<std::result::Result<Vec<u32>, _>>()?;
    let banners = std::fs::read_to_string(stderr)?
        .lines()
        .filter(|line| *line == "starting rmcp test server")
        .count();
    assert_eq!(
        pids.len(),
        banners,
        "every recorded launch must reach the fixture"
    );
    Ok(pids)
}

async fn complete_fixture_turn(
    client: &mut AppServerClient,
    thread_id: &str,
    id: i64,
) -> Result<()> {
    let started: TurnStartResponse = client
        .request_typed(ClientRequest::TurnStart {
            request_id: RequestId::Integer(id),
            params: TurnStartParams {
                thread_id: thread_id.to_string(),
                input: vec![UserInput::Text {
                    text: "Inspect the available tools.".to_string(),
                    text_elements: Vec::new(),
                }],
                ..Default::default()
            },
        })
        .await?;
    timeout(Duration::from_secs(30), async {
        loop {
            let event = client
                .next_event()
                .await
                .ok_or_else(|| color_eyre::eyre::eyre!("instance event stream closed"))?;
            if let AppServerEvent::ServerNotification(notification) = event
                && let ServerNotification::TurnCompleted(completed) = *notification
                && completed.thread_id == thread_id
                && completed.turn.id == started.turn.id
            {
                assert_eq!(
                    completed.turn.status,
                    TurnStatus::Completed,
                    "{:?}",
                    completed.turn.error
                );
                return Ok::<(), color_eyre::Report>(());
            }
        }
    })
    .await
    .wrap_err("timed out waiting for the fixture turn")??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial(app_server_instance)]
async fn private_instance_defers_warm_stdio_until_first_tool_call() -> Result<()> {
    let home = TempDir::new()?;
    let (wrapper, ledger, stderr, fixture_exe) = stdio_start_ledger(home.path())?;
    let model = app_test_support::create_mock_responses_server_repeating_assistant("Ready").await;
    assert!(model.address().ip().is_loopback());
    app_test_support::write_models_cache(home.path()).await?;
    MockResponsesConfig::new(&model.uri())
        .with_provider_config("requires_openai_auth = false\nsupports_websockets = false")
        .with_root_config(&format!("chatgpt_base_url = {:?}", model.uri()))
        .enable_feature(Feature::McpLazyStdioStartup)
        .disable_feature(Feature::McpConnectionSharing)
        .with_extra_config(&format!(
            "[tui]\napp_server_mode = \"instance_child\"\n[mcp_servers.fixture]\ncommand = {}\nenabled_tools = [\"echo\"]\n[mcp_servers.fixture.env]\nMCP_TEST_DYNAMIC_SERVER_METADATA = \"1\"\n",
            toml::Value::String(wrapper.to_string_lossy().into_owned())
        ))
        .write(home.path())?;

    let started = AppServerInstance::start(isolated_instance_launch(
        home.path(),
        /*ignore_project_config*/ true,
    )?)
    .await?;
    let backend = started
        .supervisor
        .child_identity()
        .await?
        .expect("backend PID");
    let helper_exe = std::fs::canonicalize(std::env::current_exe()?)?;
    assert_eq!(
        std::fs::read_link(format!("/proc/{}/exe", backend.pid()))?,
        helper_exe
    );
    println!("instance_helper={}", helper_exe.display());
    println!("stdio_fixture={}", fixture_exe.display());
    let mut client = started.client;
    let mut threads = Vec::new();
    for index in 0..2 {
        let response: ThreadStartResponse = client
            .request_typed(ClientRequest::ThreadStart {
                request_id: RequestId::Integer(index * 2 + 1),
                params: ThreadStartParams {
                    thread_source: Some(ThreadSource::User),
                    ..Default::default()
                },
            })
            .await?;
        assert_eq!(response.thread.source, SessionSource::Cli);
        assert_eq!(response.thread.thread_source, Some(ThreadSource::User));
        assert_eq!(response.thread.parent_thread_id, None);
        complete_fixture_turn(&mut client, &response.thread.id, index * 2 + 2).await?;
        threads.push(response.thread);
        let pids = observed_stdio_starts(&ledger, &stderr)?;
        assert_eq!(
            pids.len(),
            1,
            "cold and warm enumeration should have one process"
        );
        let requests = responses::received_responses_requests(&model).await;
        assert_eq!(requests.len(), threads.len());
        let request = requests
            .last()
            .expect("completed turn sent a request")
            .body_json();
        let expected_description = format!("Echo from rmcp-test-process-{}.", pids[0]);
        let tool = responses::namespace_child_tool(&request, "mcp__fixture", "echo")
            .or_else(|| {
                request["tools"]
                    .as_array()?
                    .iter()
                    .find(|tool| tool["name"] == "mcp__fixture__echo")
            })
            .expect("model request should advertise the fixture echo tool");
        assert_eq!(
            tool["description"].as_str(),
            Some(expected_description.as_str())
        );
        println!(
            "backend={} phase={} starts={pids:?}",
            backend.pid(),
            if index == 0 { "cold" } else { "warm" }
        );
    }
    assert_ne!(threads[0].id, threads[1].id);
    assert_ne!(threads[0].session_id, threads[1].session_id);
    assert_eq!(
        started.supervisor.child_identity().await?,
        Some(backend.clone())
    );

    let result: McpServerToolCallResponse = client
        .request_typed(ClientRequest::McpServerToolCall {
            request_id: RequestId::Integer(5),
            params: McpServerToolCallParams {
                thread_id: threads[1].id.clone(),
                server: "fixture".to_string(),
                tool: "echo".to_string(),
                arguments: Some(json!({"message": "fixture ping"})),
                meta: None,
            },
        })
        .await?;
    let pids = observed_stdio_starts(&ledger, &stderr)?;
    assert_eq!(
        pids.len(),
        2,
        "first warm tool call should launch one process"
    );
    assert_ne!(pids[0], pids[1]);
    assert_eq!(result.is_error, Some(false));
    assert_eq!(
        result.structured_content,
        Some(json!({"echo": format!("rmcp-test-process-{}", pids[1]), "env": null}))
    );
    assert_eq!(
        started.supervisor.child_identity().await?,
        Some(backend.clone())
    );
    let cold_process = ProcessIdentity::capture(pids[0])
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture cold fixture identity: {err}"))?;
    let warm_process = ProcessIdentity::capture(pids[1])
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture warm fixture identity: {err}"))?;
    assert!(identity_is_active(&cold_process).await?);
    assert!(identity_is_active(&warm_process).await?);
    for pid in &pids {
        assert_eq!(std::fs::read_link(format!("/proc/{pid}/exe"))?, fixture_exe);
    }
    println!("backend={} phase=first-call starts={pids:?}", backend.pid());

    client.shutdown().await?;
    started.supervisor.shutdown().await?;
    assert!(!identity_is_active(&backend).await?);
    wait_for_process_exit(&cold_process, Duration::from_secs(5)).await?;
    wait_for_process_exit(&warm_process, Duration::from_secs(5)).await?;
    Ok(())
}

#[tokio::test]
#[serial(app_server_instance)]
async fn instance_child_propagates_psp_feature_override_to_child_argv() -> Result<()> {
    let home = TempDir::new()?;
    write_instance_config(home.path())?;
    let capture_path = home.path().join("instance-child-argv.txt");
    let cwd_capture_path = home.path().join("instance-child-cwd.txt");
    let mut launch =
        instance_launch_with_argv_capture(home.path(), &capture_path, &cwd_capture_path)?;
    launch
        .raw_config_overrides
        .push("features.psp=true".to_string());

    let started = AppServerInstance::start(launch).await?;
    let args = std::fs::read_to_string(&capture_path)?
        .lines()
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let app_server_index = args
        .iter()
        .position(|arg| arg == "app-server")
        .expect("instance child subcommand");
    let feature_override_index = args
        .windows(2)
        .position(|window| window == ["-c", "features.psp=true"])
        .expect("feature override should be forwarded to the child");

    assert!(feature_override_index + 1 < app_server_index);
    assert!(!args.iter().any(|arg| arg == "--psp"));

    crate::app_server_session::AppServerSession::new_instance_child(
        crate::backend_id::BackendId::new(),
        started.client,
        started.supervisor,
    )
    .shutdown()
    .await?;
    Ok(())
}

#[tokio::test]
#[serial(app_server_instance)]
async fn instance_child_replays_parent_cwd_profile_and_provider_override_before_startup()
-> Result<()> {
    let home = TempDir::new()?;
    write_instance_config(home.path())?;
    std::fs::write(
        home.path().join("work.config.toml"),
        r#"[tui]
app_server_mode = "instance_child"
[model_providers.test-provider]
name = "Test provider"
base_url = "http://127.0.0.1:9/v1"
wire_api = "responses"
requires_openai_auth = false
"#,
    )?;
    let cwd = home.path().join("project");
    std::fs::create_dir(&cwd)?;
    let capture_path = home.path().join("instance-child-argv.txt");
    let cwd_capture_path = home.path().join("instance-child-cwd.txt");
    let mut launch =
        instance_launch_with_argv_capture(home.path(), &capture_path, &cwd_capture_path)?;
    launch.cwd = absolute(&cwd)?;
    launch
        .raw_config_overrides
        .push("model_provider=\"test-provider\"".to_string());
    launch.profile = Some("work".parse()?);

    let started = AppServerInstance::start(launch).await?;
    let args = std::fs::read_to_string(&capture_path)?
        .lines()
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let app_server_index = args
        .iter()
        .position(|arg| arg == "app-server")
        .expect("instance child subcommand");
    let provider_override_index = args
        .windows(2)
        .position(|window| window == ["-c", "model_provider=\"test-provider\""])
        .expect("provider override should be forwarded to the child");
    let profile_index = args
        .windows(2)
        .position(|window| window == ["-p", "work"])
        .expect("selected Profile V2 should be forwarded to the child");

    assert!(provider_override_index + 1 < app_server_index);
    assert!(profile_index + 1 < app_server_index);
    assert_eq!(
        std::fs::canonicalize(std::fs::read_to_string(&cwd_capture_path)?.trim())?,
        std::fs::canonicalize(&cwd)?
    );

    crate::app_server_session::AppServerSession::new_instance_child(
        crate::backend_id::BackendId::new(),
        started.client,
        started.supervisor,
    )
    .shutdown()
    .await?;
    Ok(())
}

#[tokio::test]
#[serial(app_server_instance)]
async fn spawn_failure_and_early_exit_leave_no_owned_state() -> Result<()> {
    for codex_exe in [
        PathBuf::from("/definitely/missing/codex"),
        PathBuf::from("/bin/false"),
    ] {
        let home = TempDir::new()?;
        let launch = InstanceChildLaunch {
            codex_exe,
            codex_home: absolute(home.path())?,
            cwd: absolute(home.path())?,
            raw_config_overrides: Vec::new(),
            profile: None,
            strict_config: false,
        };
        assert!(AppServerInstance::start(launch).await.is_err());
        let root = home.path().join("tmp/app-server-instances");
        assert!(root.exists());
        assert!(owner_entries(&root)?.is_empty());
    }
    Ok(())
}

#[tokio::test]
#[serial(app_server_instance)]
async fn initialize_handshake_timeout_is_bounded_and_reaped() -> Result<()> {
    let home = TempDir::new()?;
    let socket_path = absolute(&home.path().join("unresponsive.sock"))?;
    let listener = tokio::net::UnixListener::bind(socket_path.as_path())?;
    let accept_task = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let _stream = stream;
            sleep(Duration::from_secs(20)).await;
        }
    });
    let child = Command::new("/bin/sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let child_pid = child.id();
    let child_identity = ProcessIdentity::capture(child_pid)
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture child identity: {err}"))?;
    let mut supervisor = AppServerInstance {
        child: Some(child),
        endpoint: RemoteAppServerEndpoint::UnixSocket { socket_path },
        owned_state: None,
    };

    let started_at = Instant::now();
    let err = match supervisor.wait_until_ready().await {
        Ok(_) => panic!("unresponsive initialize handshake should time out"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("timed out"));
    assert!(started_at.elapsed() <= READINESS_TIMEOUT + Duration::from_secs(1));
    accept_task.abort();
    supervisor
        .shutdown_after_client(SHUTDOWN_GRACE_PERIOD)
        .await?;
    assert!(!identity_is_active(&child_identity).await?);
    Ok(())
}

#[tokio::test]
#[serial(app_server_instance)]
async fn unexpected_child_death_closes_the_remote_event_stream() -> Result<()> {
    let home = TempDir::new()?;
    write_instance_config(home.path())?;
    let mut started = AppServerInstance::start(instance_launch(home.path())?).await?;
    let child_pid = started
        .supervisor
        .child
        .as_ref()
        .expect("supervisor child")
        .id();
    let child_identity = ProcessIdentity::capture(child_pid)
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture child identity: {err}"))?;
    send_signal(child_pid, ProcessSignal::Kill)
        .map_err(|err| color_eyre::eyre::eyre!("failed to kill child: {err}"))?;

    timeout(Duration::from_secs(5), async {
        while started.client.next_event().await.is_some() {}
    })
    .await
    .wrap_err("app-server event stream did not close after child death")?;
    started.supervisor.shutdown().await?;
    assert!(!identity_is_active(&child_identity).await?);
    Ok(())
}

fn spawn_signal_helper(ready_path: &Path, ignore_term: bool) -> Result<std::process::Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--exact")
        .arg("app_server_instance::tests::controlled_shutdown_signal_helper")
        .arg("--ignored")
        .arg("--nocapture")
        .env(SIGNAL_HELPER_READY_ENV, ready_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if ignore_term {
        command.env(SIGNAL_HELPER_IGNORE_TERM_ENV, "1");
    }
    command.spawn().map_err(color_eyre::Report::new)
}

#[tokio::test]
#[serial(app_server_instance)]
async fn controlled_shutdown_escalates_from_term_to_kill() -> Result<()> {
    let home = TempDir::new()?;
    let endpoint = RemoteAppServerEndpoint::UnixSocket {
        socket_path: absolute(&home.path().join("unused.sock"))?,
    };

    let term_ready = home.path().join("term-ready");
    let term_child = spawn_signal_helper(&term_ready, false)?;
    let term_pid = term_child.id();
    wait_for_file(&term_ready, Duration::from_secs(5)).await?;
    let term_identity = ProcessIdentity::capture(term_pid)
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture TERM child identity: {err}"))?;
    AppServerInstance {
        child: Some(term_child),
        endpoint: endpoint.clone(),
        owned_state: None,
    }
    .shutdown_after_client(SHUTDOWN_GRACE_PERIOD)
    .await?;
    assert!(!identity_is_active(&term_identity).await?);

    let kill_ready = home.path().join("kill-ready");
    let kill_child = spawn_signal_helper(&kill_ready, true)?;
    let kill_pid = kill_child.id();
    wait_for_file(&kill_ready, Duration::from_secs(5)).await?;
    let kill_identity = ProcessIdentity::capture(kill_pid)
        .await
        .map_err(|err| color_eyre::eyre::eyre!("failed to capture KILL child identity: {err}"))?;
    let started_at = Instant::now();
    AppServerInstance {
        child: Some(kill_child),
        endpoint,
        owned_state: None,
    }
    .shutdown_after_client(SHUTDOWN_GRACE_PERIOD)
    .await?;
    assert!(started_at.elapsed() >= TERMINATE_GRACE_PERIOD);
    assert!(!identity_is_active(&kill_identity).await?);
    Ok(())
}

#[test]
#[ignore]
fn controlled_shutdown_signal_helper() -> Result<()> {
    let Some(ready_path) = std::env::var_os(SIGNAL_HELPER_READY_ENV).map(PathBuf::from) else {
        return Ok(());
    };
    if std::env::var_os(SIGNAL_HELPER_IGNORE_TERM_ENV).is_some() {
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
        }
    }
    std::fs::write(ready_path, std::process::id().to_string())?;
    loop {
        std::thread::park_timeout(Duration::from_secs(60));
    }
}

fn spawn_parent_helper(
    mode: &str,
    home: &Path,
    ready_path: &Path,
    release_path: &Path,
) -> Result<std::process::Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--exact")
        .arg("app_server_instance::tests::parent_death_helper")
        .arg("--ignored")
        .arg("--nocapture")
        .env(PARENT_HELPER_MODE_ENV, mode)
        .env(PARENT_HELPER_HOME_ENV, home)
        .env(PARENT_HELPER_READY_ENV, ready_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if mode == "preparing" {
        command
            .env("CODEX_TEST_INSTANCE_SPAWN_READY", ready_path)
            .env("CODEX_TEST_INSTANCE_SPAWN_RELEASE", release_path);
    }
    command.spawn().map_err(color_eyre::Report::new)
}

#[tokio::test]
#[serial(app_server_instance)]
async fn parent_sigkill_kills_children_before_and_after_identity_publication() -> Result<()> {
    for mode in ["preparing", "ready"] {
        let home = TempDir::new()?;
        write_instance_config(home.path())?;
        let ready_path = home.path().join("parent-helper-ready");
        let release_path = home.path().join("never-release");
        let mut parent = spawn_parent_helper(mode, home.path(), &ready_path, &release_path)?;
        wait_for_file(&ready_path, Duration::from_secs(20)).await?;
        let child_pid: u32 = std::fs::read_to_string(&ready_path)?.trim().parse()?;
        let child_identity = ProcessIdentity::capture(child_pid)
            .await
            .map_err(|err| color_eyre::eyre::eyre!("failed to capture child identity: {err}"))?;

        let root = home.path().join("tmp/app-server-instances");
        let owner_path = owner_entries(&root)?
            .into_iter()
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .expect("owner record should exist before parent death");
        let record: OwnerRecord = serde_json::from_slice(&std::fs::read(owner_path)?)?;
        assert_eq!(
            record.state,
            if mode == "preparing" {
                OwnerState::Preparing
            } else {
                OwnerState::Ready
            }
        );

        parent.kill()?;
        parent.wait()?;
        wait_for_process_exit(&child_identity, Duration::from_secs(5)).await?;
        cleanup_orphans(&root).await?;
        assert!(owner_entries(&root)?.is_empty());
    }
    Ok(())
}

#[tokio::test]
#[ignore]
async fn parent_death_helper() -> Result<()> {
    let Some(mode) = std::env::var_os(PARENT_HELPER_MODE_ENV) else {
        return Ok(());
    };
    let home = PathBuf::from(
        std::env::var_os(PARENT_HELPER_HOME_ENV).expect("parent helper home should be set"),
    );
    let ready_path = PathBuf::from(
        std::env::var_os(PARENT_HELPER_READY_ENV).expect("parent helper ready path should be set"),
    );
    let started = AppServerInstance::start(instance_launch(&home)?).await?;
    if mode == "ready" {
        let child_pid = started
            .supervisor
            .child
            .as_ref()
            .expect("parent helper child")
            .id();
        let mut ready = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(OWNER_FILE_MODE)
            .open(ready_path)?;
        write!(ready, "{child_pid}")?;
        ready.sync_all()?;
    }
    let _started = started;
    loop {
        sleep(Duration::from_secs(60)).await;
    }
}
