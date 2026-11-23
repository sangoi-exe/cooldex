#![cfg(not(target_os = "windows"))]
#![allow(clippy::unwrap_used)]

use anyhow::Context;
use core_test_support::responses;
use core_test_support::test_codex_exec::test_codex_exec;

async fn run_exec_with_config(config_toml: &str, extra_args: &[&str]) -> anyhow::Result<String> {
    let test = test_codex_exec();
    std::fs::write(test.home_path().join("config.toml"), config_toml)?;

    let server = responses::start_mock_server().await;
    let body = responses::sse(vec![
        responses::ev_response_created("response_1"),
        responses::ev_assistant_message("response_1", "done"),
        responses::ev_completed("response_1"),
    ]);
    responses::mount_sse_once(&server, body).await;

    let mut cmd = test.cmd_with_server(&server);
    let output = cmd
        .arg("--skip-git-repo-check")
        .args(extra_args)
        .arg("check approval mode")
        .output()?;

    assert!(output.status.success(), "exec run failed: {output:?}");

    Ok(String::from_utf8(output.stderr)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_defaults_to_never_even_with_configured_approval_policy() -> anyhow::Result<()> {
    let stderr = run_exec_with_config("approval_policy = \"on-request\"", &[]).await?;
    assert!(
        stderr.contains("approval: never"),
        "stderr missing headless approval mode: {stderr}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_respects_explicit_sandbox() -> anyhow::Result<()> {
    let stderr = run_exec_with_config("", &["--sandbox", "read-only"]).await?;
    assert!(
        stderr.contains("approval: never"),
        "stderr missing headless approval mode: {stderr}"
    );
    assert!(
        stderr.contains("sandbox: read-only"),
        "stderr missing explicitly selected sandbox mode: {stderr}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_bypass_preserves_never_for_configured_approval_policy() -> anyhow::Result<()> {
    let stderr = run_exec_with_config(
        "approval_policy = \"on-request\"",
        &["--dangerously-bypass-approvals-and-sandbox"],
    )
    .await?;
    assert!(
        stderr.contains("approval: never"),
        "stderr missing bypass approval mode: {stderr}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_refuses_unavailable_automatic_reviewer_before_sampling() -> anyhow::Result<()> {
    let test = test_codex_exec();
    std::fs::write(
        test.home_path().join("config.toml"),
        "approvals_reviewer = \"auto_review\"\n",
    )?;

    let server = responses::start_mock_server().await;
    let body = responses::sse(vec![
        responses::ev_response_created("response_1"),
        responses::ev_assistant_message("response_1", "done"),
        responses::ev_completed("response_1"),
    ]);
    responses::mount_sse_once(&server, body).await;

    let output = test
        .cmd_with_server(&server)
        .arg("--skip-git-repo-check")
        .arg("check approval mode")
        .output()?;
    assert!(
        !output.status.success(),
        "exec unexpectedly succeeded: {output:?}"
    );
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("thread/start"),
        "missing start error: {stderr}"
    );
    assert!(
        stderr.contains("automatic approval review is unavailable"),
        "missing unavailable-review error: {stderr}"
    );

    let requests = server
        .received_requests()
        .await
        .context("mock server did not record requests")?;
    assert!(
        requests
            .iter()
            .all(|request| !request.url.path().ends_with("/responses")),
        "model request was sent: {requests:?}"
    );

    Ok(())
}
