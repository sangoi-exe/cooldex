use anyhow::Context as _;
use anyhow::Result;
use anyhow::ensure;
use std::fs;
use std::process::Command;
use std::time::Duration;

struct AgentsAdmissionFixture {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    codex: std::path::PathBuf,
    env: std::collections::HashMap<String, String>,
}

impl AgentsAdmissionFixture {
    fn new() -> Result<Self> {
        let home = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let codex = codex_utils_cargo_bin::cargo_bin("codex")?.canonicalize()?;
        fs::write(
            home.path().join("config.toml"),
            "tui.app_server_mode = \"upstream\"\nanalytics.enabled = false\ncli_auth_credentials_store = \"file\"\n",
        )?;
        fs::write(
            home.path().join("auth.json"),
            r#"{"OPENAI_API_KEY":"daemon-startup-test","tokens":null,"last_refresh":null}"#,
        )?;
        let managed = home
            .path()
            .join("packages/app-server-daemon/current/bin/codex");
        fs::create_dir_all(managed.parent().context("managed binary has no parent")?)?;
        std::os::unix::fs::symlink(&codex, managed)?;
        fs::create_dir(home.path().join("app-server-daemon"))?;
        fs::write(
            home.path().join("app-server-daemon/settings.json"),
            r#"{"shutdownGraceSeconds":0,"updater":{"autoUpdateEnabled":false}}"#,
        )?;
        let mut env = std::env::vars().collect::<std::collections::HashMap<_, _>>();
        for key in [
            "CODEX_EXEC_SERVER_URL",
            "CODEX_ACCESS_TOKEN",
            "CODEX_API_KEY",
            "CODEX_CLOUD_TASKS_MODE",
            "OPENAI_API_KEY",
            "OPENAI_FEDERATION_RULE_ID",
            "OPENAI_IDENTITY_TOKEN_FILE",
            "OPENAI_WORKLOAD_IDENTITY_CONTEXT",
        ] {
            env.remove(key);
        }
        env.insert("CODEX_HOME".into(), home.path().display().to_string());
        env.insert(
            "CODEX_SQLITE_HOME".into(),
            home.path().display().to_string(),
        );
        env.insert("TERM".into(), "xterm-256color".into());
        Ok(Self {
            home,
            workspace,
            codex,
            env,
        })
    }

    async fn run(
        &self,
        args: &[String],
        remote: Option<&tokio::net::TcpListener>,
    ) -> Result<(bool, Option<i32>, String)> {
        let spawned = codex_utils_pty::spawn_pty_process(
            &self.codex.to_string_lossy(),
            args,
            self.workspace.path(),
            &self.env,
            /*arg0*/ &None,
            codex_utils_pty::TerminalSize {
                rows: 40,
                cols: 120,
            },
            codex_utils_pty::ChildFds::Inherited(&[]),
        )
        .await?;
        let mut stdout = spawned.stdout_rx;
        let mut exit = spawned.exit_rx;
        let writer = spawned.session.writer_sender();
        let mut output = String::new();
        let mut queries: Vec<(&str, &[u8])> = vec![
            ("\x1b[6n", b"\x1b[1;1R"),
            ("\x1b[?u", b"\x1b[?0u\x1b[?1;2c"),
            ("\x1b[c", b"\x1b[?1;2c"),
            ("\x1b]10;?", b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\"),
            ("\x1b]11;?", b"\x1b]11;rgb:0000/0000/0000\x1b\\"),
        ];
        let mut exit_code = None;
        let result = tokio::time::timeout(Duration::from_secs(45), async {
            let mut stdout_open = true;
            loop {
                if let Some(code) = exit_code
                    && !stdout_open
                {
                    return Ok::<_, anyhow::Error>((false, Some(code)));
                }
                tokio::select! {
                    accepted = async { remote.expect("remote listener").accept().await }, if remote.is_some() => {
                        let (stream, _) = accepted?;
                        drop(stream);
                        return Ok((true, None));
                    }
                    status = &mut exit, if exit_code.is_none() => exit_code = Some(status?),
                    bytes = stdout.recv(), if stdout_open => {
                        if let Some(bytes) = bytes {
                            output.push_str(&String::from_utf8_lossy(&bytes));
                            for (query, reply) in &mut queries {
                                if !query.is_empty() && output.contains(*query) {
                                    writer.send(reply.to_vec()).await?;
                                    *query = "";
                                }
                            }
                        } else {
                            stdout_open = false;
                        }
                    }
                }
            }
        })
        .await;
        if !matches!(&result, Ok(Ok((false, Some(_))))) {
            spawned.session.terminate();
            if exit_code.is_none() {
                let _ = tokio::time::timeout(Duration::from_secs(5), &mut exit).await;
            }
        }
        let (tcp_accepted, status) =
            result.with_context(|| format!("agents launch timed out: {output}"))??;
        Ok((tcp_accepted, status, output))
    }

    fn check_no_retained_server_artifacts(&self) -> Result<()> {
        let daemon_pid_exists = self
            .home
            .path()
            .join("app-server-daemon/daemon.pid")
            .exists();
        let child_root_exists = self.home.path().join("tmp/app-server-instances").exists();
        if daemon_pid_exists {
            Command::new(&self.codex)
                .env_clear()
                .envs(&self.env)
                .args(["app-server", "daemon", "stop"])
                .output()?;
        }
        ensure!(!daemon_pid_exists, "agents left a shared daemon PID file");
        ensure!(
            !child_root_exists,
            "agents left an instance-child root directory"
        );
        Ok(())
    }
}

#[tokio::test]
async fn agents_reject_effective_instance_child() -> Result<()> {
    for source in ["override", "profile", "cwd"] {
        let fixture = AgentsAdmissionFixture::new()?;
        let mut args = vec!["--no-alt-screen".to_string()];
        match source {
            "override" => {
                args.extend(["-c".into(), "tui.app_server_mode=\"instance_child\"".into()])
            }
            "profile" => {
                fs::write(
                    fixture.home.path().join("work.config.toml"),
                    "tui.app_server_mode = \"instance_child\"\n",
                )?;
                args.extend(["--profile".into(), "work".into()]);
            }
            "cwd" => {
                let project = fixture.workspace.path().join("project");
                fs::create_dir_all(project.join(".codex"))?;
                let project = project.canonicalize()?;
                fs::write(
                    fixture.home.path().join("config.toml"),
                    format!(
                        "tui.app_server_mode = \"upstream\"\n[projects.{}]\ntrust_level = \"trusted\"\n",
                        serde_json::to_string(&project)?
                    ),
                )?;
                fs::write(
                    project.join(".codex/config.toml"),
                    "tui.app_server_mode = \"instance_child\"\n",
                )?;
                args.extend(["--cd".into(), project.display().to_string()]);
            }
            _ => unreachable!(),
        }
        args.push("agents".into());
        let result = fixture.run(&args, None).await;
        let no_artifacts = fixture.check_no_retained_server_artifacts();
        let (_, status, output) = result?;
        no_artifacts?;
        ensure!(
            status.is_some_and(|status| status != 0),
            "{source}: {output}"
        );
        ensure!(
            output.contains(
                "`codex agents` is unavailable with `tui.app_server_mode = \"instance_child\"`"
            ),
            "{source}: {output}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn agents_reject_invalid_user_configuration() -> Result<()> {
    let fixture = AgentsAdmissionFixture::new()?;
    fs::write(
        fixture.home.path().join("config.toml"),
        "model_provider = \"unknown-test-provider\"\ntui.app_server_mode = \"upstream\"\nanalytics.enabled = false\ncli_auth_credentials_store = \"file\"\n",
    )?;
    let args = ["--no-alt-screen", "agents"].map(str::to_string);
    let result = fixture.run(&args, None).await;
    let no_artifacts = fixture.check_no_retained_server_artifacts();
    let (_, status, output) = result?;
    no_artifacts?;
    ensure!(status.is_some_and(|status| status != 0), "{output}");
    ensure!(
        output.contains("Model provider `unknown-test-provider` not found"),
        "{output}"
    );
    Ok(())
}

#[tokio::test]
async fn agents_explicit_remote_attempts_tcp_despite_instance_child_mode() -> Result<()> {
    let fixture = AgentsAdmissionFixture::new()?;
    fs::write(
        fixture.home.path().join("config.toml"),
        "tui.app_server_mode = \"instance_child\"\nanalytics.enabled = false\ncli_auth_credentials_store = \"file\"\n",
    )?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let args = [
        "--no-alt-screen".to_string(),
        "agents".to_string(),
        "--remote".to_string(),
        format!("ws://{}", listener.local_addr()?),
    ];
    let result = fixture.run(&args, Some(&listener)).await;
    let no_artifacts = fixture.check_no_retained_server_artifacts();
    let (tcp_accepted, _, output) = result?;
    no_artifacts?;
    ensure!(
        tcp_accepted,
        "explicit remote TCP was not accepted: {output}"
    );
    Ok(())
}
