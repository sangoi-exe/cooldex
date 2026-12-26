use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::time::timeout;

use super::Browser;
use super::BrowserProcess;
use super::BrowserState;
use super::Cdp;
use super::Control;
use super::PageEvent;
use super::ProviderError;
use super::SendError;
use super::WHATSAPP_ORIGIN;
use super::WHATSAPP_URL;
use super::control_page;
use super::evaluate;
use super::evaluate_send;
use super::pairing::PairingEvent;
use super::pairing::PairingLink;
use super::poll_expression;
use super::send_text;
use super::send_text_with_prepare_timeout;
use super::session_control::PairingState;
use super::session_control::begin_pairing;
use super::session_control::clear_pairing_qr;
use super::session_control::finish_pairing;
use super::session_control::pairing_expression;
use super::session_control::qr_expression;
use super::spawn_chromium;
use crate::protocol::LinkState;
use crate::protocol::PairingPage;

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

struct ControlledPage {
    reader: BufReader<tokio::io::ReadHalf<DuplexStream>>,
    writer: tokio::io::WriteHalf<DuplexStream>,
    incoming: mpsc::UnboundedReceiver<PageEvent>,
    state: watch::Receiver<BrowserState>,
    commands: mpsc::UnboundedSender<Control>,
    stop: Option<oneshot::Sender<()>>,
    controller: tokio::task::JoinHandle<()>,
    cdp_reader: tokio::task::JoinHandle<()>,
    cdp_writer: tokio::task::JoinHandle<()>,
    pair_calls: usize,
}

impl ControlledPage {
    async fn new() -> anyhow::Result<Self> {
        let (client, server) = tokio::io::duplex(32768);
        let (client_reader, client_writer) = tokio::io::split(client);
        let (server_reader, mut writer) = tokio::io::split(server);
        let mut reader = BufReader::new(server_reader);
        let (cdp, cdp_reader, cdp_writer) = Cdp::new(client_writer, client_reader);
        let (state_tx, state) = watch::channel(BrowserState::Checking);
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = oneshot::channel();
        let controller = tokio::spawn(control_page(
            cdp,
            WHATSAPP_URL.to_owned(),
            WHATSAPP_ORIGIN.to_owned(),
            "5511999999999".to_owned(),
            state_tx,
            incoming_tx,
            command_rx,
            stop_rx,
        ));
        let create = frame(&mut reader).await?;
        assert_eq!(create["method"], "Target.createTarget");
        assert_eq!(create["params"]["url"], WHATSAPP_URL);
        reply(
            &mut writer,
            json!({"id":create["id"],"result":{"targetId":"owned-page"}}),
        )
        .await?;
        let attach = frame(&mut reader).await?;
        assert_eq!(attach["params"]["targetId"], "owned-page");
        reply(
            &mut writer,
            json!({"id":attach["id"],"result":{"sessionId":"owned-session"}}),
        )
        .await?;
        Ok(Self {
            reader,
            writer,
            incoming,
            state,
            commands,
            stop: Some(stop),
            controller,
            cdp_reader,
            cdp_writer,
            pair_calls: 0,
        })
    }

    async fn poll(&mut self, status: &str, synced: bool, unpaired: bool) -> anyhow::Result<()> {
        loop {
            let request = timeout(Duration::from_secs(2), frame(&mut self.reader)).await??;
            let expression = request["params"]["expression"]
                .as_str()
                .context("missing expression")?;
            if expression.contains("__cooldexPairingQr") && !expression.contains(".poll()") {
                reply(
                    &mut self.writer,
                    json!({"id":request["id"],"result":{"result":{"value":true}}}),
                )
                .await?;
                continue;
            }
            assert!(expression.contains(".poll()"));
            assert!(expression.contains("window !== window.top"));
            reply(&mut self.writer, json!({"id":request["id"],"result":{"result":{"value":{"state":status,"synced":synced,"unpaired":unpaired,"messages":[]}}}})).await?;
            let expected = match status {
                "linked" => LinkState::Linked,
                "unpaired" => LinkState::Unlinked,
                "origin" => LinkState::Unavailable,
                _ => LinkState::Checking,
            };
            timeout(Duration::from_secs(2), async {
                loop {
                    if self.state.borrow_and_update().link_state() == expected {
                        return Ok::<_, anyhow::Error>(());
                    }
                    self.state.changed().await?;
                }
            })
            .await??;
            return Ok(());
        }
    }

    async fn pair(&mut self, id: u64) -> anyhow::Result<PairingPage> {
        self.pair_observing(id, "unpaired").await
    }

    async fn pair_observing(&mut self, id: u64, observed: &str) -> anyhow::Result<PairingPage> {
        let (tx, mut rx) = oneshot::channel();
        self.commands.send(Control::Pair(id, tx))?;
        loop {
            tokio::select! {
                result = &mut rx => return result?,
                command = timeout(Duration::from_secs(2), frame(&mut self.reader)) => {
                    let command = command??;
                    let expression = command["params"]["expression"].as_str().context("missing expression")?;
                    let value = if expression.contains(".startPairing(") {
                        self.pair_calls += 1;
                        assert!(expression.contains("true))"));
                        json!({"state":observed})
                    } else if expression.contains(".poll()") {
                        json!({"state":"unpaired","synced":false,"unpaired":true,"messages":[]})
                    } else {
                        json!(true)
                    };
                    reply(&mut self.writer, json!({"id":command["id"],"result":{"result":{"value":value}}})).await?;
                }
            }
        }
    }

    async fn event(&mut self) -> anyhow::Result<PageEvent> {
        timeout(Duration::from_secs(2), self.incoming.recv())
            .await?
            .context("missing page event")
    }

    async fn stop(mut self) -> anyhow::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        timeout(Duration::from_secs(2), &mut self.controller).await??;
        self.cdp_reader.abort();
        self.cdp_writer.abort();
        Ok(())
    }
}

const PNG_ONE: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aN90AAAAASUVORK5CYII=";
const PNG_TWO: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

async fn http_bytes(
    url: &str,
    method: &str,
    path_suffix: &str,
    extra_headers: &str,
) -> anyhow::Result<Vec<u8>> {
    let rest = url
        .strip_prefix("http://")
        .context("unexpected URL scheme")?;
    let (address, path) = rest.split_once('/').context("missing URL path")?;
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream.write_all(format!("{method} /{path}{path_suffix} HTTP/1.1\r\nHost: {address}\r\n{extra_headers}Connection: close\r\n\r\n").as_bytes()).await?;
    let mut response = Vec::new();
    timeout(Duration::from_secs(3), stream.read_to_end(&mut response)).await??;
    Ok(response)
}

async fn http_request(url: &str, method: &str, path_suffix: &str) -> anyhow::Result<String> {
    Ok(String::from_utf8(
        http_bytes(url, method, path_suffix, "").await?,
    )?)
}

fn http_body(response: &[u8]) -> anyhow::Result<&[u8]> {
    let end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .context("missing HTTP header terminator")?;
    Ok(&response[end + 4..])
}

async fn request_qr(page: &mut ControlledPage, url: &str, value: Value) -> anyhow::Result<Vec<u8>> {
    let url = url.to_owned();
    let get = tokio::spawn(async move { http_bytes(&url, "GET", "/qr.png", "").await });
    loop {
        let command = timeout(Duration::from_secs(2), frame(&mut page.reader)).await??;
        assert_eq!(command["method"], "Runtime.evaluate");
        assert_eq!(command["sessionId"], "owned-session");
        let expression = command["params"]["expression"]
            .as_str()
            .context("missing expression")?;
        if expression.contains(".poll()") {
            reply(&mut page.writer, json!({"id":command["id"],"result":{"result":{"value":{"state":"unpaired","synced":false,"unpaired":true,"messages":[]}}}})).await?;
            continue;
        }
        assert!(expression.contains("window.__cooldexWhatsApp.linkState()"));
        assert!(expression.contains("https://web.whatsapp.com"));
        reply(
            &mut page.writer,
            json!({"id":command["id"],"result":{"result":{"value":value}}}),
        )
        .await?;
        break;
    }
    timeout(Duration::from_secs(2), get).await??
}

async fn assert_link_closed(url: &str) -> anyhow::Result<()> {
    let rest = url
        .strip_prefix("http://")
        .context("unexpected URL scheme")?;
    let (address, _) = rest.split_once('/').context("missing URL path")?;
    timeout(Duration::from_secs(2), async {
        while tokio::net::TcpStream::connect(address).await.is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .context("pairing listener remained reachable")?;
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
async fn send_suppresses_closed_interval_before_dispatch() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (_state_tx, mut state) = watch::channel(BrowserState::Linked("owned-session".into()));
    let (permit_tx, permit) = watch::channel(true);
    let sending = send_text(&cdp, WHATSAPP_ORIGIN, &mut state, "text", permit);
    tokio::pin!(sending);
    assert!(futures::poll!(sending.as_mut()).is_pending());
    let prepare = frame(&mut server_reader).await?;
    assert!(
        prepare["params"]["expression"]
            .as_str()
            .unwrap()
            .contains(".prepare()")
    );
    permit_tx.send(false)?;
    permit_tx.send(true)?;
    reply(
        &mut server_writer,
        json!({"id":prepare["id"],"result":{"result":{"value":{"ready":true}}}}),
    )
    .await?;
    assert!(matches!(sending.await, Err(SendError::Suppressed)));
    assert!(
        timeout(Duration::from_millis(100), frame(&mut server_reader))
            .await
            .is_err()
    );
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn queued_send_does_not_erase_a_prior_permit_change() -> anyhow::Result<()> {
    let (client, _server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (_state_tx, mut state) = watch::channel(BrowserState::Linked("owned-session".into()));
    let (permit_tx, permit) = watch::channel(true);
    permit_tx.send(false)?;
    permit_tx.send(true)?;
    assert!(matches!(
        send_text(&cdp, WHATSAPP_ORIGIN, &mut state, "text", permit).await,
        Err(SendError::Suppressed)
    ));
    assert!(cdp.pending.lock().unwrap().requests.is_empty());
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn unlink_during_target_preparation_suppresses_send() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (state_tx, mut state) = watch::channel(BrowserState::Linked("owned-session".into()));
    let (_permit_tx, permit) = watch::channel(true);
    let sending = send_text(&cdp, WHATSAPP_ORIGIN, &mut state, "text", permit);
    tokio::pin!(sending);
    assert!(futures::poll!(sending.as_mut()).is_pending());
    let prepare = frame(&mut server_reader).await?;
    state_tx.send(BrowserState::Unlinked)?;
    reply(
        &mut server_writer,
        json!({"id":prepare["id"],"result":{"result":{"value":{"ready":true}}}}),
    )
    .await?;
    assert!(matches!(sending.await, Err(SendError::Suppressed)));
    assert!(
        timeout(Duration::from_millis(100), frame(&mut server_reader))
            .await
            .is_err()
    );
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn held_target_preparation_times_out_without_submitting_send() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, _server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (_state_tx, mut state) = watch::channel(BrowserState::Linked("owned-session".into()));
    let (_permit_tx, permit) = watch::channel(true);
    let sending = send_text_with_prepare_timeout(
        &cdp,
        WHATSAPP_ORIGIN,
        &mut state,
        "text",
        permit,
        Duration::from_millis(50),
    );
    tokio::pin!(sending);
    assert!(futures::poll!(sending.as_mut()).is_pending());
    let prepare = frame(&mut server_reader).await?;
    assert!(
        prepare["params"]["expression"]
            .as_str()
            .unwrap()
            .contains(".prepare()")
    );
    match timeout(Duration::from_secs(1), sending).await? {
        Err(SendError::Failed(error)) => assert!(error.to_string().contains("timed out preparing")),
        other => panic!("unexpected held preparation result: {other:?}"),
    }
    assert!(cdp.pending.lock().unwrap().requests.is_empty());
    assert!(
        timeout(Duration::from_millis(100), frame(&mut server_reader))
            .await
            .is_err()
    );
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn submitted_send_is_not_cancelled_when_permit_changes() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (_state_tx, mut state) = watch::channel(BrowserState::Linked("owned-session".into()));
    let (permit_tx, permit) = watch::channel(true);
    let sending = send_text(&cdp, WHATSAPP_ORIGIN, &mut state, "text", permit);
    tokio::pin!(sending);
    assert!(futures::poll!(sending.as_mut()).is_pending());
    let prepare = frame(&mut server_reader).await?;
    reply(
        &mut server_writer,
        json!({"id":prepare["id"],"result":{"result":{"value":{"ready":true}}}}),
    )
    .await?;
    timeout(Duration::from_secs(1), async {
        while !cdp.pending.lock().unwrap().requests.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(futures::poll!(sending.as_mut()).is_pending());
    let sent = frame(&mut server_reader).await?;
    assert!(
        sent["params"]["expression"]
            .as_str()
            .unwrap()
            .contains(".send(")
    );
    permit_tx.send(false)?;
    reply(
        &mut server_writer,
        json!({"id":sent["id"],"result":{"result":{"value":{"id":"sent"}}}}),
    )
    .await?;
    assert_eq!(sending.await.unwrap(), "sent");
    assert!(
        timeout(Duration::from_millis(100), frame(&mut server_reader))
            .await
            .is_err()
    );
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn closed_cdp_pipe_interrupts_an_outstanding_send() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let request = cdp.start_command(
        "Runtime.evaluate",
        json!({"expression":"send"}),
        Some("owned-session"),
    )?;
    let sending = evaluate_send(request);
    tokio::pin!(sending);
    assert!(futures::poll!(sending.as_mut()).is_pending());
    let _ = frame(&mut server_reader).await?;
    drop(server_reader);
    drop(server_writer);
    timeout(Duration::from_secs(1), reader).await??;
    assert!(matches!(sending.await, Err(SendError::Interrupted(_))));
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
async fn pairing_is_manual_reused_bounded_and_reopenable() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("unpaired", false, true).await?;
    assert!(matches!(
        page.incoming.try_recv(),
        Ok(PageEvent::LinkState(LinkState::Unlinked))
    ));
    page.poll("unpaired", false, true).await?;
    assert!(page.incoming.try_recv().is_err());

    let first = page.pair(1).await?;
    assert_eq!(first.started, Some(1));
    assert!(matches!(page.event().await?, PageEvent::PairingStarted(1)));
    let url = first.url;
    assert_eq!(page.pair_calls, 1);
    let reused = page.pair(2).await?;
    assert_eq!(reused.started, None);
    assert_eq!(reused.url, url);
    assert!(page.incoming.try_recv().is_err());
    assert_eq!(page.pair_calls, 2);
    assert!(
        http_request(&url, "HEAD", "")
            .await?
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        http_request(&url, "GET", "?other=1")
            .await?
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        http_bytes(
            &url,
            "GET",
            "/qr.png",
            "Origin: https://elsewhere.invalid\r\n"
        )
        .await?
        .starts_with(b"HTTP/1.1 404")
    );
    assert!(
        http_bytes(&url, "GET", "/qr.png", "Sec-Fetch-Site: cross-site\r\n")
            .await?
            .starts_with(b"HTTP/1.1 404")
    );
    let html = http_request(&url, "GET", "").await?.to_ascii_lowercase();
    assert!(html.starts_with("http/1.1 200"));
    assert!(html.contains("cache-control: no-store"));
    assert!(html.contains("referrer-policy: no-referrer"));
    assert!(html.contains("frame-ancestors 'none'"));
    assert!(html.contains("cross-origin-resource-policy: same-origin"));
    assert_eq!(page.pair_calls, 2);

    let pending = request_qr(&mut page, &url, json!({"status":"pending"})).await?;
    assert!(pending.starts_with(b"HTTP/1.1 204"));
    let first = request_qr(&mut page, &url, json!({"status":"image","data":PNG_ONE})).await?;
    let second = request_qr(&mut page, &url, json!({"status":"image","data":PNG_TWO})).await?;
    assert!(http_body(&first)?.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_ne!(http_body(&first)?, http_body(&second)?);

    page.poll("linked", true, false).await?;
    assert_link_closed(&url).await?;
    page.poll("unpaired", false, true).await?;
    assert!(matches!(
        page.event().await?,
        PageEvent::LinkState(LinkState::Linked)
    ));
    assert!(matches!(page.event().await?, PageEvent::PairingEnded));
    assert!(matches!(
        page.event().await?,
        PageEvent::LinkState(LinkState::Unlinked)
    ));
    let reopened = page.pair(3).await?.url;
    assert!(matches!(page.event().await?, PageEvent::PairingStarted(3)));
    assert_ne!(url, reopened);
    let invalid = request_qr(
        &mut page,
        &reopened,
        json!({"status":"image","data":"data:image/png;base64,ZmFrZQ=="}),
    )
    .await;
    if let Ok(response) = invalid
        && !response.is_empty()
    {
        // The HTTP task can observe revocation before it consumes the interrupted request result.
        assert!(response.starts_with(b"HTTP/1.1 410 ") || response.starts_with(b"HTTP/1.1 503 "));
        assert!(http_body(&response)?.is_empty());
    }
    assert_link_closed(&reopened).await?;
    assert!(matches!(page.event().await?, PageEvent::PairingEnded));
    let retry = page.pair(4).await?.url;
    assert!(matches!(page.event().await?, PageEvent::PairingStarted(4)));
    assert_ne!(reopened, retry);
    page.stop().await?;
    assert_link_closed(&retry).await
}

#[tokio::test]
async fn pairing_link_expires_on_its_monotonic_deadline() -> anyhow::Result<()> {
    let mut link = PairingLink::open_with_lifetime(Duration::from_millis(50)).await?;
    let url = link.url().to_owned();
    assert!(matches!(
        link.next_request().await,
        Some(PairingEvent::Expired)
    ));
    assert!(
        http_request(&url, "GET", "/qr.png")
            .await?
            .starts_with("HTTP/1.1 410")
    );
    let mut state = PairingState::Active(link);
    let (incoming, mut events) = mpsc::unbounded_channel();
    finish_pairing(&mut state, &incoming).await;
    assert!(matches!(events.try_recv(), Ok(PageEvent::PairingEnded)));
    assert!(matches!(state, PairingState::Idle));
    assert_link_closed(&url).await
}

#[tokio::test]
async fn explicit_pair_reopens_after_expired_attempt() -> anyhow::Result<()> {
    let mut link = PairingLink::open_with_lifetime(Duration::from_millis(50)).await?;
    let old_url = link.url().to_owned();
    assert!(matches!(
        link.next_request().await,
        Some(PairingEvent::Expired)
    ));
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (reply_tx, _reply_rx) = oneshot::channel();
    let controller_cdp = Arc::clone(&cdp);
    let (incoming, mut events) = mpsc::unbounded_channel();
    let (state, _state_rx) = watch::channel(BrowserState::Unlinked);
    let attempt = tokio::spawn(async move {
        let mut pairing = PairingState::Active(link);
        let result = begin_pairing(
            &mut pairing,
            &controller_cdp,
            "owned-session",
            WHATSAPP_ORIGIN,
            &state,
            &incoming,
            8,
            &reply_tx,
        )
        .await;
        (pairing, result, incoming)
    });
    let cleanup = frame(&mut server_reader).await?;
    assert!(
        cleanup["params"]["expression"]
            .as_str()
            .unwrap()
            .contains("__cooldexPairingQr")
    );
    reply(
        &mut server_writer,
        json!({"id":cleanup["id"],"result":{"result":{"value":true}}}),
    )
    .await?;
    let start = frame(&mut server_reader).await?;
    assert!(
        start["params"]["expression"]
            .as_str()
            .unwrap()
            .contains(".startPairing(() =>")
    );
    reply(
        &mut server_writer,
        json!({"id":start["id"],"result":{"result":{"value":{"state":"unpaired"}}}}),
    )
    .await?;
    let (mut pairing, new_page, incoming) = attempt.await?;
    assert_ne!(old_url, new_page?.url);
    assert!(matches!(events.try_recv(), Ok(PageEvent::PairingEnded)));
    assert!(matches!(
        events.try_recv(),
        Ok(PageEvent::PairingStarted(8))
    ));
    assert_link_closed(&old_url).await?;
    finish_pairing(&mut pairing, &incoming).await;
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn pairing_reuse_crossing_deadline_ends_before_link_and_never_returns_expired_url()
-> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    for observed in ["unpaired", "linked"] {
        let (reply_tx, _reply_rx) = oneshot::channel();
        let (incoming, mut events) = mpsc::unbounded_channel();
        let (state, _state_rx) = watch::channel(BrowserState::Unlinked);
        let lifetime = Duration::from_millis(100);
        let link = PairingLink::open_with_lifetime(lifetime).await?;
        let mut pairing = PairingState::Active(link);
        let attempt = begin_pairing(
            &mut pairing,
            &cdp,
            "owned-session",
            WHATSAPP_ORIGIN,
            &state,
            &incoming,
            9,
            &reply_tx,
        );
        let respond = async {
            let start = frame(&mut server_reader).await?;
            assert!(
                start["params"]["expression"]
                    .as_str()
                    .unwrap()
                    .contains(".startPairing(")
            );
            tokio::time::sleep(lifetime).await;
            reply(
                &mut server_writer,
                json!({"id":start["id"],"result":{"result":{"value":{"state":observed}}}}),
            )
            .await?;
            let cleanup = timeout(Duration::from_secs(2), frame(&mut server_reader)).await??;
            assert!(
                cleanup["params"]["expression"]
                    .as_str()
                    .unwrap()
                    .contains("observer.disconnect()")
            );
            reply(
                &mut server_writer,
                json!({"id":cleanup["id"],"result":{"result":{"value":true}}}),
            )
            .await
        };
        let (result, response) = tokio::join!(attempt, respond);
        response?;
        assert!(result.is_err());
        assert!(matches!(pairing, PairingState::Idle));
        assert!(matches!(events.try_recv(), Ok(PageEvent::PairingEnded)));
        if observed == "linked" {
            assert!(matches!(
                events.try_recv(),
                Ok(PageEvent::LinkState(LinkState::Linked))
            ));
        }
        assert!(events.try_recv().is_err());
    }
    reader.abort();
    writer.abort();
    Ok(())
}

#[tokio::test]
async fn pairing_reuse_during_sync_keeps_the_original_attempt() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("unpaired", false, true).await?;
    let original = page.pair(1).await?;
    assert!(matches!(
        page.event().await?,
        PageEvent::LinkState(LinkState::Unlinked)
    ));
    assert!(matches!(page.event().await?, PageEvent::PairingStarted(1)));
    assert!(page.pair_observing(2, "checking").await.is_err());
    assert!(page.incoming.try_recv().is_err());
    assert!(
        http_request(&original.url, "GET", "")
            .await?
            .starts_with("HTTP/1.1 200")
    );
    assert!(page.pair_observing(3, "linked").await.is_err());
    assert_eq!(page.pair_calls, 3);
    assert!(matches!(
        page.event().await?,
        PageEvent::LinkState(LinkState::Linked)
    ));
    assert!(matches!(page.event().await?, PageEvent::PairingEnded));
    assert_link_closed(&original.url).await?;
    page.stop().await
}

#[tokio::test]
async fn qr_sync_observation_revokes_the_link_before_another_poll() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("unpaired", false, true).await?;
    let url = page.pair(5).await?.url;
    assert!(matches!(
        page.event().await?,
        PageEvent::LinkState(LinkState::Unlinked)
    ));
    assert!(matches!(page.event().await?, PageEvent::PairingStarted(5)));
    let pending = request_qr(&mut page, &url, json!({"status":"pending"})).await?;
    assert!(pending.starts_with(b"HTTP/1.1 204"));
    assert!(http_body(&pending)?.is_empty());
    assert!(page.incoming.try_recv().is_err());
    let _ = request_qr(&mut page, &url, json!({"status":"synced"})).await;
    timeout(Duration::from_secs(2), async {
        loop {
            if page.state.borrow_and_update().link_state() == LinkState::Linked {
                return Ok::<_, anyhow::Error>(());
            }
            page.state.changed().await?;
        }
    })
    .await??;
    assert_link_closed(&url).await?;
    assert!(matches!(
        page.event().await?,
        PageEvent::LinkState(LinkState::Linked)
    ));
    assert!(matches!(page.event().await?, PageEvent::PairingEnded));
    page.stop().await
}

#[tokio::test]
async fn detached_owned_page_revokes_manual_pairing() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("unpaired", false, true).await?;
    let url = page.pair(5).await?.url;
    assert!(matches!(
        page.event().await?,
        PageEvent::LinkState(LinkState::Unlinked)
    ));
    assert!(matches!(page.event().await?, PageEvent::PairingStarted(5)));
    reply(
        &mut page.writer,
        json!({"method":"Target.detachedFromTarget","params":{"sessionId":"owned-session"}}),
    )
    .await?;
    timeout(Duration::from_secs(5), async {
        loop {
            if page.state.borrow_and_update().link_state() == LinkState::Unavailable {
                return Ok::<_, anyhow::Error>(());
            }
            page.state.changed().await?;
        }
    })
    .await??;
    assert_link_closed(&url).await?;
    assert!(matches!(page.event().await?, PageEvent::PairingEnded));
    assert!(matches!(
        page.event().await?,
        PageEvent::LinkState(LinkState::Unavailable)
    ));
    page.stop().await
}

#[tokio::test]
async fn logout_requires_explicit_unpaired_confirmation() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("linked", true, false).await?;
    let (tx, mut result) = oneshot::channel();
    page.commands.send(Control::Logout(tx))?;
    loop {
        let command = timeout(Duration::from_secs(2), frame(&mut page.reader)).await??;
        let expression = command["params"]["expression"]
            .as_str()
            .context("missing expression")?;
        if expression.contains("return window.__cooldexWhatsApp.logout();") {
            assert_eq!(command["sessionId"], "owned-session");
            reply(
                &mut page.writer,
                json!({"id":command["id"],"result":{"result":{"value":{"invoked":true}}}}),
            )
            .await?;
            break;
        }
        assert!(expression.contains(".poll()"));
        reply(&mut page.writer, json!({"id":command["id"],"result":{"result":{"value":{"state":"linked","synced":true,"unpaired":false,"messages":[]}}}})).await?;
    }
    assert!(result.try_recv().is_err());
    page.poll("unpaired", false, true).await?;
    result.await??;
    page.stop().await
}

#[tokio::test]
async fn ambiguous_logout_is_not_success_and_is_not_repeated() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("linked", true, false).await?;
    let (tx, mut result) = oneshot::channel();
    page.commands.send(Control::Logout(tx))?;
    let mut actions = 0;
    let outcome = timeout(Duration::from_secs(14), async {
        loop {
            tokio::select! {
                outcome = &mut result => break Ok::<_, anyhow::Error>(outcome?),
                command = frame(&mut page.reader) => {
                    let command = command?;
                    let expression = command["params"]["expression"].as_str().context("missing expression")?;
                    let value = if expression.contains("return window.__cooldexWhatsApp.logout();") {
                        actions += 1;
                        json!({"invoked":true})
                    } else {
                        assert!(expression.contains(".poll()"));
                        json!({"state":"linked","synced":true,"unpaired":false,"messages":[]})
                    };
                    reply(&mut page.writer, json!({"id":command["id"],"result":{"result":{"value":value}}})).await?;
                }
            }
        }
    }).await??;
    assert!(outcome.is_err());
    assert_eq!(actions, 1);

    let (tx, mut observed) = oneshot::channel();
    page.commands.send(Control::Probe(tx))?;
    loop {
        tokio::select! {
            result = &mut observed => { assert_eq!(result?, LinkState::Linked); break; },
            command = timeout(Duration::from_secs(2), frame(&mut page.reader)) => {
                let command = command??;
                let expression = command["params"]["expression"].as_str().context("missing expression")?;
                assert!(expression.contains(".poll()"));
                assert!(!expression.contains("return window.__cooldexWhatsApp.logout();"));
                reply(&mut page.writer, json!({"id":command["id"],"result":{"result":{"value":{"state":"linked","synced":true,"unpaired":false,"messages":[]}}}})).await?;
            }
        }
    }
    assert_eq!(actions, 1);

    let (tx, mut second) = oneshot::channel();
    page.commands.send(Control::Logout(tx))?;
    loop {
        tokio::select! {
            result = &mut second => { assert!(result?.is_err()); break; },
            command = timeout(Duration::from_secs(2), frame(&mut page.reader)) => {
                let command = command??;
                let expression = command["params"]["expression"].as_str().context("missing expression")?;
                assert!(!expression.contains("return window.__cooldexWhatsApp.logout();"));
                assert!(expression.contains(".poll()"));
                reply(&mut page.writer, json!({"id":command["id"],"result":{"result":{"value":{"state":"unpaired","synced":false,"unpaired":true,"messages":[]}}}})).await?;
                assert!(second.await?.is_ok());
                break;
            }
        }
    }
    page.stop().await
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
import sys
import time

with open(os.path.join(os.path.dirname(__file__), 'launch-evidence'), 'w') as evidence:
    json.dump({'args': sys.argv[1:], 'display': {key: os.environ.get(key) for key in ['DISPLAY', 'XAUTHORITY', 'WAYLAND_DISPLAY']}}, evidence)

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
            result = {'result': {'value': {'state': 'checking', 'messages': []}}}
        else:
            result = {}
        os.write(4, json.dumps({'id': request['id'], 'result': result}).encode() + b'\0')
        if method == 'Browser.close':
            time.sleep(0.1)
            with open(os.path.join(os.path.dirname(__file__), 'close-marker'), 'w') as marker:
                marker.write('flushed')
            raise SystemExit(0)
"#,
    )?;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))?;
    let (mut browser, _incoming) = Browser::launch(
        &executable,
        &directory.path().join("chromium"),
        "5511999999999",
    )
    .await?;
    let pid = browser
        .process
        .child
        .id()
        .context("missing owned process")?;
    let (_permit_tx, permit) = watch::channel(true);
    assert!(
        timeout(
            Duration::from_millis(200),
            browser.send_text("message", permit)
        )
        .await
        .is_err()
    );
    timeout(Duration::from_secs(5), browser.close()).await??;
    let launch: Value = serde_json::from_str(&std::fs::read_to_string(
        directory.path().join("launch-evidence"),
    )?)?;
    assert!(
        launch["args"]
            .as_array()
            .is_some_and(|args| args.iter().any(|arg| arg == "--headless=new"))
    );
    for key in ["DISPLAY", "XAUTHORITY", "WAYLAND_DISPLAY"] {
        assert!(launch["display"][key].is_null());
    }
    assert_eq!(
        std::fs::read_to_string(directory.path().join("close-marker"))?,
        "flushed"
    );
    // SAFETY: signal 0 probes only whether the just-reaped PID exists.
    assert_eq!(unsafe { libc::kill(i32::try_from(pid)?, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    Ok(())
}

#[tokio::test]
async fn stuck_owned_process_group_is_killed_after_grace_period() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let marker = directory.path().join("child-pid");
    let mut command = tokio::process::Command::new("python3");
    command
        .arg("-c")
        .arg("import os,sys,time\npid=os.fork()\nif pid == 0: time.sleep(60)\nelse:\n open(sys.argv[1], 'w').write(str(pid))\n time.sleep(60)")
        .arg(&marker)
        .process_group(0)
        .kill_on_drop(true);
    let child = command.spawn()?;
    let mut process = BrowserProcess::new(child, tempfile::tempfile()?)?;
    let child_pid = timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(&marker)
                && let Ok(pid) = value.parse::<u32>()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    timeout(Duration::from_secs(5), process.terminate()).await??;
    timeout(Duration::from_secs(2), async {
        loop {
            let status = std::fs::read_to_string(format!("/proc/{child_pid}/stat"));
            match status {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Ok(status)
                    if status
                        .rsplit_once(") ")
                        .is_some_and(|(_, rest)| rest.starts_with("Z ")) =>
                {
                    break;
                }
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .context("owned descendant survived process-group termination")?;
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
            "#!/bin/sh\nexec unshare --user --map-current-user --net -- '{quoted}' --disable-background-networking \"$@\"\n"
        ),
    )?;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;
    let mut transport = spawn_chromium(&launcher, &directory.path().join("chromium"))?;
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
    timeout(
        Duration::from_secs(20),
        assert_offline_qr_page(cdp, session),
    )
    .await
    .context("Chromium did not complete the synthetic QR checks")??;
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

async fn assert_offline_qr_page(cdp: &Cdp, session: &str) -> anyhow::Result<()> {
    evaluate(cdp, session, r#"(() => {
        window.fixtureSocket = null;
        window.fixtureRefreshes = 0;
        window.fixtureBus = { socketState: 'UNPAIRED', triggerRefreshQR() { window.fixtureRefreshes++; this.socketState = 'UNPAIRED'; } };
        window.require = name => {
            if (name === 'WAWebBackendEventBus') return { BackendEventBus: window.fixtureBus };
            if (name === 'WAWebSocketModel' && window.fixtureSocket) return { Socket: window.fixtureSocket };
            throw new Error('module unavailable');
        };
        const unrelated = document.createElement('canvas');
        unrelated.width = unrelated.height = 16;
        unrelated.getContext('2d').fillRect(0, 0, 16, 16);
        document.body.append(unrelated);
        window.fixtureHolder = document.createElement('div');
        window.fixtureHolder.setAttribute('data-ref', 'inert-first');
        window.fixtureCanvas = document.createElement('canvas');
        window.fixtureCanvas.width = window.fixtureCanvas.height = 16;
        window.fixtureHolder.append(window.fixtureCanvas);
        document.body.append(window.fixtureHolder);
        return true;
    })()"#.to_owned(), false).await?;
    assert_eq!(
        evaluate(
            cdp,
            session,
            poll_expression("null", "5511999999999")?,
            false
        )
        .await?["state"],
        "unpaired"
    );
    let qr = qr_expression("null")?;
    let iframe_qr = format!(
        "(() => {{ const frame = document.createElement('iframe'); document.body.append(frame); const result = frame.contentWindow.eval({}); frame.remove(); return result; }})()",
        serde_json::to_string(&qr)?
    );
    assert_eq!(
        evaluate(cdp, session, iframe_qr, false).await?["status"],
        "unavailable"
    );
    assert_eq!(
        evaluate(
            cdp,
            session,
            qr_expression("https://not-the-page.invalid")?,
            false
        )
        .await?["status"],
        "unavailable"
    );
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "pending"
    );
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureCanvas.getContext('2d').fillRect(0, 0, 8, 8); return true; })()"
            .to_owned(),
        false,
    )
    .await?;
    let first = evaluate(cdp, session, qr.clone(), false).await?;
    assert_eq!(first["status"], "image");
    let expected = evaluate(
        cdp,
        session,
        "window.fixtureCanvas.toDataURL('image/png')".to_owned(),
        false,
    )
    .await?;
    assert_eq!(first["data"], expected);
    // Refresh must snapshot a stale canvas even if no viewer read it in this lease.
    clear_pairing_qr(cdp, session, "null").await;
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureBus.socketState = 'UNPAIRED_IDLE'; return true; })()".to_owned(),
        false,
    )
    .await?;
    assert_eq!(
        evaluate(cdp, session, pairing_expression("null")?, true).await?["state"],
        "unpaired"
    );
    assert_eq!(
        evaluate(cdp, session, "window.fixtureRefreshes".to_owned(), false).await?,
        1
    );
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "pending"
    );
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureHolder.setAttribute('data-ref', 'inert-second'); return true; })()"
            .to_owned(),
        false,
    )
    .await?;
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "pending"
    );
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureCanvas.getContext('2d').clearRect(0, 0, 16, 16); return true; })()"
            .to_owned(),
        false,
    )
    .await?;
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "pending"
    );
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureCanvas.getContext('2d').fillRect(8, 8, 8, 8); return true; })()"
            .to_owned(),
        false,
    )
    .await?;
    let second = evaluate(cdp, session, qr.clone(), false).await?;
    assert_eq!(second["status"], "image");
    assert_ne!(first["data"], second["data"]);
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureBus.socketState = 'UNPAIRED_IDLE'; return true; })()".to_owned(),
        false,
    )
    .await?;
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "pending"
    );
    assert_eq!(
        evaluate(cdp, session, "window.fixtureRefreshes".to_owned(), false).await?,
        1
    );
    assert_eq!(
        evaluate(cdp, session, pairing_expression("null")?, true).await?["state"],
        "unpaired"
    );
    assert_eq!(
        evaluate(cdp, session, "window.fixtureRefreshes".to_owned(), false).await?,
        2
    );
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "pending"
    );
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureCanvas.getContext('2d').fillRect(0, 0, 4, 4); return true; })()"
            .to_owned(),
        false,
    )
    .await?;
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "image"
    );
    clear_pairing_qr(cdp, session, "null").await;
    assert_eq!(
        evaluate(
            cdp,
            session,
            "!('__cooldexPairingQr' in window)".to_owned(),
            false
        )
        .await?,
        Value::Bool(true)
    );
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "image"
    );
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureBus.socketState = 'OPENING'; return true; })()".to_owned(),
        false,
    )
    .await?;
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "pending"
    );
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureSocket = { hasSynced: true }; return true; })()".to_owned(),
        false,
    )
    .await?;
    assert_eq!(evaluate(cdp, session, qr, false).await?["status"], "synced");
    assert_eq!(
        evaluate(
            cdp,
            session,
            "!('__cooldexPairingQr' in window)".to_owned(),
            false
        )
        .await?,
        Value::Bool(true)
    );
    Ok(())
}
