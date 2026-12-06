use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio::sync::watch;
use tokio::time::timeout;

use super::Browser;
use super::BrowserState;
use super::Cdp;
use super::ProviderError;
use super::WHATSAPP_ORIGIN;
use super::WHATSAPP_URL;
use super::control_page;
use super::spawn_chromium;

async fn frame(reader: &mut BufReader<tokio::io::ReadHalf<DuplexStream>>) -> anyhow::Result<Value> {
    let mut bytes = Vec::new();
    reader.read_until(0, &mut bytes).await?;
    anyhow::ensure!(bytes.pop() == Some(0), "missing frame terminator");
    Ok(serde_json::from_slice(&bytes)?)
}

async fn reply(
    writer: &mut tokio::io::WriteHalf<DuplexStream>,
    value: Value,
) -> anyhow::Result<()> {
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(0);
    writer.write_all(&bytes).await?;
    Ok(())
}

#[tokio::test]
async fn pipe_commands_match_out_of_order_responses_and_ignore_events() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let first_cdp = Arc::clone(&cdp);
    let first =
        tokio::spawn(async move { first_cdp.command("First", json!({"x": 1}), None).await });
    let second_cdp = Arc::clone(&cdp);
    let second = tokio::spawn(async move {
        second_cdp
            .command("Second", json!({}), Some("page-session"))
            .await
    });
    let a = frame(&mut server_reader).await?;
    let b = frame(&mut server_reader).await?;
    let (first_frame, second_frame) = if a["method"] == "First" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(first_frame["params"]["x"], 1);
    assert_eq!(second_frame["method"], "Second");
    assert_eq!(second_frame["sessionId"], "page-session");
    reply(
        &mut server_writer,
        json!({"method":"Runtime.unrelatedEvent", "params":{"private":"not forwarded"}}),
    )
    .await?;
    reply(
        &mut server_writer,
        json!({"id":second_frame["id"], "result":{"value":"second"}}),
    )
    .await?;
    reply(
        &mut server_writer,
        json!({"id":first_frame["id"], "result":{"value":"first"}}),
    )
    .await?;
    assert_eq!(first.await??["value"], "first");
    assert_eq!(second.await??["value"], "second");
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn cancellation_does_not_corrupt_later_frames_and_errors_do_not_leak() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let canceled_cdp = Arc::clone(&cdp);
    let canceled =
        tokio::spawn(async move { canceled_cdp.command("Canceled", json!({}), None).await });
    let old = frame(&mut server_reader).await?;
    canceled.abort();
    let _ = canceled.await;
    let next_cdp = Arc::clone(&cdp);
    let next = tokio::spawn(async move { next_cdp.command("Next", json!({}), None).await });
    let new = frame(&mut server_reader).await?;
    assert_eq!(new["method"], "Next");
    reply(&mut server_writer, json!({"id": old["id"], "result": {}})).await?;
    reply(
        &mut server_writer,
        json!({"id": new["id"], "error": {"code": -32000, "message": "private content"}}),
    )
    .await?;
    let Err(error) = next.await? else {
        anyhow::bail!("provider error must not be success");
    };
    let error = error.to_string();
    assert!(error.contains("-32000"));
    assert!(!error.contains("private content"));
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn connection_closure_also_fails_later_requests() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    drop(server);
    timeout(Duration::from_secs(1), reader).await??;
    let Err(error) = timeout(
        Duration::from_secs(1),
        cdp.command("AfterClose", json!({}), None),
    )
    .await?
    else {
        anyhow::bail!("closed pipe must fail");
    };
    assert!(error.to_string().contains("closed"));
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn controller_uses_owned_page_and_exports_only_adapter_replies() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(32768);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (state_tx, mut state_rx) = watch::channel(BrowserState::Starting);
    let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel();
    let controller = tokio::spawn(control_page(
        Arc::clone(&cdp),
        WHATSAPP_URL.to_owned(),
        WHATSAPP_ORIGIN.to_owned(),
        "5511999999999".to_owned(),
        state_tx,
        incoming_tx,
    ));

    let create = frame(&mut server_reader).await?;
    assert_eq!(create["method"], "Target.createTarget");
    assert_eq!(create["params"]["url"], WHATSAPP_URL);
    reply(
        &mut server_writer,
        json!({"id":create["id"], "result":{"targetId":"owned-page"}}),
    )
    .await?;
    let attach = frame(&mut server_reader).await?;
    assert_eq!(attach["method"], "Target.attachToTarget");
    assert_eq!(attach["params"]["targetId"], "owned-page");
    assert_eq!(attach["params"]["flatten"], true);
    reply(
        &mut server_writer,
        json!({"id":attach["id"], "result":{"sessionId":"owned-session"}}),
    )
    .await?;
    let poll = frame(&mut server_reader).await?;
    assert_eq!(poll["method"], "Runtime.evaluate");
    assert_eq!(poll["sessionId"], "owned-session");
    let expression = poll["params"]["expression"]
        .as_str()
        .context("missing expression")?;
    assert!(expression.contains("window !== window.top"));
    assert!(expression.contains("location.origin !== \"https://web.whatsapp.com\""));
    reply(
        &mut server_writer,
        json!({"method":"Runtime.consoleAPICalled", "params":{"text":"never exported"}}),
    )
    .await?;
    reply(&mut server_writer, json!({"id":poll["id"], "result":{"result":{"value":{"state":"ready","error":null,"messages":[{"id":"actual-incoming","quoted_id":"actual-quoted","text":"answer"}]}}}})).await?;
    timeout(Duration::from_secs(1), state_rx.changed()).await??;
    assert!(
        matches!(&*state_rx.borrow(), BrowserState::Ready(session) if session == "owned-session")
    );
    let answer = timeout(Duration::from_secs(1), incoming_rx.recv())
        .await?
        .context("missing incoming quote")?;
    assert_eq!(answer.id, "actual-incoming");
    assert_eq!(answer.quoted_id, "actual-quoted");
    assert_eq!(answer.text, "answer");
    assert!(incoming_rx.try_recv().is_err());
    controller.abort();
    reader.abort();
    writer.abort();
    Ok(())
}

#[test]
fn provider_errors_keep_code_without_untrusted_text() {
    let error = ProviderError {
        stage: "send".to_owned(),
        name: "private message!".to_owned(),
        code: Some(503),
    };
    assert_eq!(error.describe(), "WhatsApp send failed: Error (code 503)");
}

#[tokio::test]
async fn owned_pipe_process_closes_while_pairing_is_pending() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let executable = directory.path().join("fake-chromium");
    std::fs::write(
        &executable,
        r#"#!/usr/bin/env python3
import json
import os

pending = b''
while True:
    chunk = os.read(3, 65536)
    if not chunk:
        break
    pending += chunk
    while b'\0' in pending:
        frame, pending = pending.split(b'\0', 1)
        request = json.loads(frame)
        method = request['method']
        if method == 'Target.createTarget':
            result = {'targetId': 'owned-page'}
        elif method == 'Target.attachToTarget':
            result = {'sessionId': 'owned-session'}
        elif method == 'Runtime.evaluate':
            result = {'result': {'value': {'state': 'pairing', 'error': None, 'messages': []}}}
        else:
            result = {}
        os.write(4, json.dumps({'id': request['id'], 'result': result}).encode() + b'\0')
"#,
    )?;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))?;
    let (mut browser, _incoming) =
        Browser::launch(&executable, directory.path(), "5511999999999").await?;
    let pid = browser
        .process
        .child
        .id()
        .context("missing owned process")?;
    assert!(
        timeout(Duration::from_millis(200), browser.send_text("message"))
            .await
            .is_err()
    );
    timeout(Duration::from_secs(5), browser.close()).await??;
    // SAFETY: signal 0 probes only whether the just-reaped PID exists.
    assert_eq!(unsafe { libc::kill(i32::try_from(pid)?, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicitly selected Chromium and unprivileged network namespaces"]
async fn real_chromium_pipe_works_offline() -> anyhow::Result<()> {
    let executable = PathBuf::from(
        std::env::var_os("COOLDEX_WPP_TEST_CHROMIUM")
            .context("set COOLDEX_WPP_TEST_CHROMIUM to the explicit Chromium executable")?,
    );
    anyhow::ensure!(executable.is_absolute(), "Chromium path must be absolute");
    let executable = executable.to_str().context("Chromium path is not UTF-8")?;
    let quoted = executable.replace('\'', "'\\''");
    let directory = tempfile::tempdir()?;
    let launcher = directory.path().join("offline-chromium");
    // This wrapper exists only in the disposable test directory. The network
    // namespace prevents background traffic; Chromium's sandbox stays enabled.
    std::fs::write(
        &launcher,
        format!(
            "#!/bin/sh\nexec unshare --user --map-current-user --net -- '{quoted}' --headless=new --disable-background-networking \"$@\"\n"
        ),
    )?;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;
    let mut transport = spawn_chromium(&launcher, directory.path())?;
    let cdp = &transport.cdp;
    let version = timeout(
        Duration::from_secs(20),
        cdp.command("Browser.getVersion", json!({}), None),
    )
    .await??;
    assert!(
        version["product"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    let created = timeout(
        Duration::from_secs(20),
        cdp.command("Target.createTarget", json!({"url":"about:blank"}), None),
    )
    .await??;
    let target = created["targetId"].as_str().context("missing target ID")?;
    let attached = timeout(
        Duration::from_secs(20),
        cdp.command(
            "Target.attachToTarget",
            json!({"targetId":target,"flatten":true}),
            None,
        ),
    )
    .await??;
    let session = attached["sessionId"]
        .as_str()
        .context("missing session ID")?;
    let navigated = timeout(Duration::from_secs(20), cdp.command("Page.navigate", json!({"url":"data:text/html,<title>cooldex-offline</title><script>window.fixtureValue=73</script>"}), Some(session))).await??;
    assert!(
        navigated["frameId"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(navigated.get("errorText").is_none());
    timeout(Duration::from_secs(20), async {
        loop {
            let result = cdp.command("Runtime.evaluate", json!({"expression":"({title: document.title, value: window.fixtureValue})","returnByValue":true}), Some(session)).await;
            if let Ok(result) = result
                && result["result"]["value"]["title"] == "cooldex-offline"
                && result["result"]["value"]["value"] == 73
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await.context("Chromium did not evaluate the offline page")?;
    let _ = timeout(
        Duration::from_secs(2),
        cdp.command("Browser.close", json!({}), None),
    )
    .await;
    transport.process.terminate().await?;
    transport.reader.abort();
    transport.writer.abort();
    Ok(())
}
