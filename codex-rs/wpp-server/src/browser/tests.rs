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
use super::PageEvent;
use super::PairingEvent;
use super::PairingLink;
use super::PairingState;
use super::ProviderError;
use super::SendError;
use super::WHATSAPP_ORIGIN;
use super::WHATSAPP_URL;
use super::clear_pairing_qr;
use super::control_page;
use super::evaluate;
use super::evaluate_send;
use super::finish_pairing;
use super::qr_expression;
use super::spawn_chromium;
use crate::PairingNotice;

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
    stop: Option<oneshot::Sender<()>>,
    controller: tokio::task::JoinHandle<()>,
    cdp_reader: tokio::task::JoinHandle<()>,
    cdp_writer: tokio::task::JoinHandle<()>,
}

impl ControlledPage {
    async fn new() -> anyhow::Result<Self> {
        let (client, server) = tokio::io::duplex(32768);
        let (client_reader, client_writer) = tokio::io::split(client);
        let (server_reader, mut writer) = tokio::io::split(server);
        let mut reader = BufReader::new(server_reader);
        let (cdp, cdp_reader, cdp_writer) = Cdp::new(client_writer, client_reader);
        let (state_tx, state) = watch::channel(BrowserState::Starting);
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let (stop, stop_rx) = oneshot::channel();
        let controller = tokio::spawn(control_page(
            cdp,
            WHATSAPP_URL.to_owned(),
            WHATSAPP_ORIGIN.to_owned(),
            "5511999999999".to_owned(),
            state_tx,
            incoming_tx,
            stop_rx,
        ));
        let create = frame(&mut reader).await?;
        assert_eq!(create["method"], "Target.createTarget");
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
            stop: Some(stop),
            controller,
            cdp_reader,
            cdp_writer,
        })
    }

    async fn poll(
        &mut self,
        state: &str,
        synced: bool,
        unpaired: bool,
        error: Value,
    ) -> anyhow::Result<()> {
        loop {
            let request = timeout(Duration::from_secs(2), frame(&mut self.reader)).await??;
            assert_eq!(request["method"], "Runtime.evaluate");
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
            return reply(&mut self.writer, json!({"id":request["id"],"result":{"result":{"value":{"state":state,"synced":synced,"unpaired":unpaired,"error":error,"messages":[]}}}})).await;
        }
    }

    async fn notice(&mut self) -> anyhow::Result<PairingNotice> {
        let event = timeout(Duration::from_secs(2), self.incoming.recv())
            .await?
            .context("missing pairing notice")?;
        let PageEvent::Pairing(notice) = event else {
            anyhow::bail!("unexpected message event");
        };
        Ok(notice)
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
            reply(&mut page.writer, json!({"id":command["id"],"result":{"result":{"value":{"state":"pairing","synced":false,"unpaired":true,"error":null,"messages":[]}}}})).await?;
            continue;
        }
        assert!(expression.contains("WAWebSocketModel"));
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
    anyhow::ensure!(
        timeout(
            Duration::from_secs(2),
            tokio::net::TcpStream::connect(address)
        )
        .await?
        .is_err(),
        "pairing listener remained reachable"
    );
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
async fn available_send_result_wins_over_simultaneous_page_failure() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(8192);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (state_tx, mut state) = watch::channel(BrowserState::Ready("owned-session".into()));
    let sending = evaluate_send(&cdp, "owned-session", "send".into(), &mut state);
    tokio::pin!(sending);
    assert!(futures::poll!(sending.as_mut()).is_pending());
    let request = frame(&mut server_reader).await?;
    assert_eq!(request["params"]["awaitPromise"], true);
    reply(
        &mut server_writer,
        json!({"id":request["id"], "result":{"result":{"value":{"id":"sent", "error":null}}}}),
    )
    .await?;
    timeout(Duration::from_secs(1), async {
        loop {
            if cdp.pending.lock().unwrap().requests.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    state_tx.send(BrowserState::Failed("page failed".into()))?;
    assert_eq!(sending.await.unwrap()["id"], "sent");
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
    let (_state_tx, mut state) = watch::channel(BrowserState::Ready("owned-session".into()));
    let sending = evaluate_send(&cdp, "owned-session", "send".into(), &mut state);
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

#[tokio::test]
async fn controller_uses_owned_page_and_exports_only_adapter_replies() -> anyhow::Result<()> {
    let (client, server) = tokio::io::duplex(32768);
    let (client_reader, client_writer) = tokio::io::split(client);
    let (server_reader, mut server_writer) = tokio::io::split(server);
    let mut server_reader = BufReader::new(server_reader);
    let (cdp, reader, writer) = Cdp::new(client_writer, client_reader);
    let (state_tx, mut state_rx) = watch::channel(BrowserState::Starting);
    let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel();
    let (_stop, stop_rx) = oneshot::channel();
    let controller = tokio::spawn(control_page(
        Arc::clone(&cdp),
        WHATSAPP_URL.to_owned(),
        WHATSAPP_ORIGIN.to_owned(),
        "5511999999999".to_owned(),
        state_tx,
        incoming_tx,
        stop_rx,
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
    reply(&mut server_writer, json!({"id":poll["id"], "result":{"result":{"value":{"state":"ready","synced":true,"unpaired":false,"error":null,"messages":[{"id":"actual-incoming","quoted_id":"actual-quoted","text":"answer"}]}}}})).await?;
    timeout(Duration::from_secs(1), state_rx.changed()).await??;
    assert!(
        matches!(&*state_rx.borrow(), BrowserState::Ready(session) if session == "owned-session")
    );
    let event = timeout(Duration::from_secs(1), incoming_rx.recv())
        .await?
        .context("missing incoming quote")?;
    let PageEvent::Quote(answer) = event else {
        anyhow::bail!("restored synced startup must not produce a pairing notice");
    };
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
async fn pairing_link_is_single_use_per_attempt_and_does_not_admit_sends() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("pairing", false, false, Value::Null).await?;
    assert!(page.incoming.try_recv().is_err());
    page.poll("pairing", false, true, Value::Null).await?;
    let PairingNotice::Required { url } = page.notice().await? else {
        anyhow::bail!("unpaired page did not expose a pairing URL");
    };
    page.poll("pairing", false, true, Value::Null).await?;
    assert!(page.incoming.try_recv().is_err());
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
        http_request(&url, "GET", "/wrong")
            .await?
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        http_request(&url, "HEAD", "/qr.png")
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
    let html = http_request(&url, "GET", "").await?;
    let headers = html.to_ascii_lowercase();
    assert!(headers.starts_with("http/1.1 200"));
    assert!(headers.contains("content-type: text/html; charset=utf-8"));
    assert!(headers.contains("cache-control: no-store"));
    assert!(headers.contains("referrer-policy: no-referrer"));
    assert!(headers.contains("frame-ancestors 'none'"));
    assert!(headers.contains("cross-origin-resource-policy: same-origin"));

    let pending = request_qr(&mut page, &url, json!({"status":"pending"})).await?;
    assert!(pending.starts_with(b"HTTP/1.1 204"));
    assert!(http_body(&pending)?.is_empty());
    let first = request_qr(&mut page, &url, json!({"status":"image","data":PNG_ONE})).await?;
    assert!(first.starts_with(b"HTTP/1.1 200"));
    assert!(String::from_utf8_lossy(&first).contains("content-type: image/png"));
    let first_body = http_body(&first)?;
    assert!(first_body.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"));
    assert_eq!(&first_body[16..24], &[0, 0, 0, 1, 0, 0, 0, 1]);
    let repaint = request_qr(&mut page, &url, json!({"status":"pending"})).await?;
    assert!(repaint.starts_with(b"HTTP/1.1 204"));
    assert!(http_body(&repaint)?.is_empty());
    let second = request_qr(&mut page, &url, json!({"status":"image","data":PNG_TWO})).await?;
    assert!(http_body(&second)?.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"));
    assert_ne!(http_body(&first)?, http_body(&second)?);
    assert!(matches!(&*page.state.borrow(), BrowserState::Starting));

    page.poll("pairing", false, false, Value::Null).await?;
    assert!(page.incoming.try_recv().is_err());
    page.poll("pairing", true, false, Value::Null).await?;
    assert_eq!(page.notice().await?, PairingNotice::Synchronized);
    assert_link_closed(&url).await?;
    page.poll("ready", true, false, Value::Null).await?;
    timeout(Duration::from_secs(2), async {
        loop {
            if matches!(&*page.state.borrow_and_update(), BrowserState::Ready(session) if session == "owned-session") { break Ok::<_, anyhow::Error>(()); }
            page.state.changed().await?;
        }
    }).await??;
    page.poll("pairing", false, true, Value::Null).await?;
    assert!(page.incoming.try_recv().is_err());
    page.stop().await
}

#[tokio::test]
async fn pairing_sync_retires_link_even_when_chat_initialization_fails() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("pairing", false, true, Value::Null).await?;
    let PairingNotice::Required { url } = page.notice().await? else {
        anyhow::bail!("unpaired page did not expose a pairing URL");
    };
    page.poll(
        "error",
        true,
        false,
        json!({"stage":"initialize","name":"TargetNotRegistered","code":null}),
    )
    .await?;
    assert_eq!(page.notice().await?, PairingNotice::Synchronized);
    assert_link_closed(&url).await?;
    let cleanup = timeout(Duration::from_secs(2), frame(&mut page.reader)).await??;
    assert!(
        cleanup["params"]["expression"]
            .as_str()
            .is_some_and(|value| value.contains("__cooldexPairingQr"))
    );
    reply(
        &mut page.writer,
        json!({"id":cleanup["id"],"result":{"result":{"value":true}}}),
    )
    .await?;
    timeout(Duration::from_secs(2), async {
        loop {
            if matches!(&*page.state.borrow_and_update(), BrowserState::Failed(_)) {
                break Ok::<_, anyhow::Error>(());
            }
            page.state.changed().await?;
        }
    })
    .await??;
    page.stop().await
}

#[tokio::test]
async fn pairing_link_closes_when_pairing_status_reports_failure() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("pairing", false, true, Value::Null).await?;
    let PairingNotice::Required { url } = page.notice().await? else {
        anyhow::bail!("unpaired page did not expose a pairing URL");
    };
    page.poll(
        "pairing",
        false,
        true,
        json!({"stage":"load","name":"Error","code":null}),
    )
    .await?;
    assert_eq!(page.notice().await?, PairingNotice::Unavailable);
    assert_link_closed(&url).await?;
    let cleanup = timeout(Duration::from_secs(2), frame(&mut page.reader)).await??;
    assert!(
        cleanup["params"]["expression"]
            .as_str()
            .is_some_and(|value| value.contains("__cooldexPairingQr"))
    );
    reply(
        &mut page.writer,
        json!({"id":cleanup["id"],"result":{"result":{"value":true}}}),
    )
    .await?;
    timeout(Duration::from_secs(2), async {
        loop {
            if matches!(&*page.state.borrow_and_update(), BrowserState::Failed(_)) {
                break Ok::<_, anyhow::Error>(());
            }
            page.state.changed().await?;
        }
    })
    .await??;
    page.stop().await
}

#[tokio::test]
async fn pairing_link_closes_on_owned_page_detach_and_orderly_stop() -> anyhow::Result<()> {
    for detach in [false, true] {
        let mut page = ControlledPage::new().await?;
        page.poll("pairing", false, true, Value::Null).await?;
        let PairingNotice::Required { url } = page.notice().await? else {
            anyhow::bail!("unpaired page did not expose a pairing URL");
        };
        if detach {
            reply(&mut page.writer, json!({"method":"Target.detachedFromTarget","params":{"sessionId":"owned-session"}})).await?;
        } else if let Some(stop) = page.stop.take() {
            let _ = stop.send(());
        }
        assert_eq!(page.notice().await?, PairingNotice::Unavailable);
        assert_link_closed(&url).await?;
        page.stop().await?;
    }
    Ok(())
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
    let (incoming, mut notices) = mpsc::unbounded_channel();
    let mut state = PairingState::Active(link);
    finish_pairing(&mut state, PairingNotice::Unavailable, &incoming).await;
    assert!(matches!(
        notices.recv().await,
        Some(PageEvent::Pairing(PairingNotice::Unavailable))
    ));
    finish_pairing(&mut state, PairingNotice::Synchronized, &incoming).await;
    assert!(notices.try_recv().is_err());
    assert_link_closed(&url).await
}

#[tokio::test]
async fn pairing_qr_refuses_unavailable_or_invalid_page_results() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("pairing", false, true, Value::Null).await?;
    let PairingNotice::Required { url } = page.notice().await? else {
        anyhow::bail!("unpaired page did not expose a pairing URL");
    };
    let unavailable = request_qr(&mut page, &url, json!({"status":"unavailable"})).await?;
    assert!(unavailable.starts_with(b"HTTP/1.1 404"));
    assert!(http_body(&unavailable)?.is_empty());
    let invalid = request_qr(
        &mut page,
        &url,
        json!({"status":"image","data":"data:image/png;base64,ZmFrZQ=="}),
    )
    .await?;
    assert!(invalid.starts_with(b"HTTP/1.1 503"));
    assert!(http_body(&invalid)?.is_empty());
    page.poll("origin", false, false, Value::Null).await?;
    assert_eq!(page.notice().await?, PairingNotice::Unavailable);
    assert_link_closed(&url).await?;
    page.stop().await
}

#[tokio::test]
async fn pairing_qr_sync_observation_revokes_before_chat_initialization() -> anyhow::Result<()> {
    let mut page = ControlledPage::new().await?;
    page.poll("pairing", false, true, Value::Null).await?;
    let PairingNotice::Required { url } = page.notice().await? else {
        anyhow::bail!("unpaired page did not expose a pairing URL");
    };
    let response = request_qr(&mut page, &url, json!({"status":"synced"})).await?;
    assert!(response.starts_with(b"HTTP/1.1 404") || response.starts_with(b"HTTP/1.1 410"));
    assert!(http_body(&response)?.is_empty());
    assert_eq!(page.notice().await?, PairingNotice::Synchronized);
    assert_link_closed(&url).await?;
    assert!(matches!(&*page.state.borrow(), BrowserState::Starting));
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
            result = {'result': {'value': {'state': 'pairing', 'error': None, 'messages': []}}}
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
    let mut process = BrowserProcess::new(child)?;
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
        window.fixtureSocket = { state: 'UNPAIRED' };
        window.require = name => name === 'WAWebSocketModel' ? { Socket: window.fixtureSocket } : null;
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
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureSocket.state = 'UNPAIRED_IDLE'; return true; })()".to_owned(),
        false,
    )
    .await?;
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "image"
    );
    evaluate(cdp, session, "(() => { window.fixtureHolder.title = 'cosmetic'; window.fixtureCanvas.style.opacity = '0.8'; return true; })()".to_owned(), false).await?;
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["data"],
        first["data"]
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
        "(() => { window.fixtureSocket.state = 'OPENING'; return true; })()".to_owned(),
        false,
    )
    .await?;
    assert_eq!(
        evaluate(cdp, session, qr.clone(), false).await?["status"],
        "unavailable"
    );
    evaluate(
        cdp,
        session,
        "(() => { window.fixtureSocket.hasSynced = true; return true; })()".to_owned(),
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
