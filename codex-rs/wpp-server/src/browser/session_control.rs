//! Manual self-session control and the bounded pairing handoff for the owned page.

use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;
use anyhow::bail;
use base64::Engine;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::time::timeout;

use super::BrowserState;
use super::CLOSE_TIMEOUT;
use super::Cdp;
use super::Control;
use super::IncomingQuote;
use super::PageEvent;
use super::ProviderError;
use super::SETUP_TIMEOUT;
use super::adapter_operation_expression;
use super::evaluate;
use super::pairing::PairingEvent;
use super::pairing::PairingLink;
use super::pairing::QrRequest;
use super::pairing::QrResponse;
use super::poll_expression;
use crate::protocol::LinkState;
use crate::protocol::PairingPage;

const QR_SCRIPT: &str = include_str!("qr.js");
const MAX_QR_PNG_BYTES: usize = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct PollReply {
    state: String,
    #[serde(default)]
    synced: bool,
    #[serde(default)]
    unpaired: bool,
    #[serde(default)]
    messages: Vec<IncomingQuote>,
}

pub(super) async fn control_page(
    cdp: Arc<Cdp>,
    url: String,
    origin: String,
    number: String,
    state: watch::Sender<BrowserState>,
    incoming: mpsc::UnboundedSender<PageEvent>,
    mut commands: mpsc::UnboundedReceiver<Control>,
    mut stop: oneshot::Receiver<()>,
) {
    let mut pairing = PairingState::Idle;
    let result = tokio::select! {
        result = run_page(&cdp, &url, &origin, &number, &state, &incoming, &mut pairing, &mut commands) => result,
        _ = &mut stop => Ok(()),
    };
    finish_pairing(&mut pairing, &incoming).await;
    if let Err(error) = result {
        publish_state(
            &state,
            &incoming,
            BrowserState::Unavailable(error.to_string()),
        );
    }
}

pub(super) enum PairingState {
    Idle,
    Active(PairingLink),
}

pub(super) async fn finish_pairing(
    pairing: &mut PairingState,
    incoming: &mpsc::UnboundedSender<PageEvent>,
) {
    if let PairingState::Active(mut link) = std::mem::replace(pairing, PairingState::Idle) {
        link.close().await;
        let _ = incoming.send(PageEvent::PairingEnded);
    }
}

async fn next_pairing_request(pairing: &mut PairingState) -> Option<PairingEvent> {
    match pairing {
        PairingState::Active(link) => link.next_request().await,
        PairingState::Idle => std::future::pending().await,
    }
}

async fn revoke_pairing(
    pairing: &mut PairingState,
    incoming: &mpsc::UnboundedSender<PageEvent>,
    cdp: &Cdp,
    session: &str,
    origin: &str,
) {
    let had_link = matches!(pairing, PairingState::Active(_));
    finish_pairing(pairing, incoming).await;
    if had_link {
        clear_pairing_qr(cdp, session, origin).await;
    }
}

// A page evaluation can outlast the listener while the event loop is waiting for CDP.
async fn revoke_expired_pairing(
    pairing: &mut PairingState,
    incoming: &mpsc::UnboundedSender<PageEvent>,
    cdp: &Cdp,
    session: &str,
    origin: &str,
) -> bool {
    if matches!(&*pairing, PairingState::Active(link) if link.is_expired()) {
        revoke_pairing(pairing, incoming, cdp, session, origin).await;
        return true;
    }
    false
}

fn publish_state(
    state: &watch::Sender<BrowserState>,
    incoming: &mpsc::UnboundedSender<PageEvent>,
    next: BrowserState,
) {
    let previous = state.borrow().clone();
    if previous != next {
        let link = next.link_state();
        let _ = state.send(next);
        if previous.link_state() != link {
            let _ = incoming.send(PageEvent::LinkState(link));
        }
    }
}

fn complete_probe(probe: &mut Option<oneshot::Sender<LinkState>>, link: LinkState) {
    if link != LinkState::Checking
        && let Some(reply) = probe.take()
    {
        let _ = reply.send(link);
    }
}

pub(super) async fn begin_pairing(
    pairing: &mut PairingState,
    cdp: &Cdp,
    session: &str,
    origin: &str,
    state: &watch::Sender<BrowserState>,
    incoming: &mpsc::UnboundedSender<PageEvent>,
    id: u64,
    reply: &oneshot::Sender<anyhow::Result<PairingPage>>,
) -> anyhow::Result<PairingPage> {
    revoke_expired_pairing(pairing, incoming, cdp, session, origin).await;
    let result = timeout(
        SETUP_TIMEOUT,
        evaluate(cdp, session, pairing_expression(origin)?, true),
    )
    .await;
    let result = match result {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => {
            revoke_pairing(pairing, incoming, cdp, session, origin).await;
            return Err(error);
        }
        Err(_) => {
            revoke_pairing(pairing, incoming, cdp, session, origin).await;
            bail!("timed out starting WhatsApp pairing");
        }
    };
    if let Some(error) = result.get("error") {
        let error = serde_json::from_value::<ProviderError>(error.clone())
            .map(|error| error.describe())
            .unwrap_or_else(|_| "invalid WhatsApp pairing error".to_owned());
        revoke_pairing(pairing, incoming, cdp, session, origin).await;
        bail!("{error}");
    }
    let expired = revoke_expired_pairing(pairing, incoming, cdp, session, origin).await;
    match result.get("state").and_then(Value::as_str) {
        Some("unpaired") if expired => bail!("WhatsApp pairing expired"),
        Some("unpaired") => {}
        Some("checking") => bail!("WhatsApp link status is not confirmed"),
        observed => {
            if observed == Some("linked") {
                publish_state(state, incoming, BrowserState::Linked(session.to_owned()));
            }
            revoke_pairing(pairing, incoming, cdp, session, origin).await;
            bail!("WhatsApp is not explicitly unpaired");
        }
    }
    if reply.is_closed() {
        bail!("WhatsApp pairing request was cancelled");
    }
    if let PairingState::Active(link) = &*pairing {
        return Ok(PairingPage {
            url: link.url().to_owned(),
            started: None,
        });
    }
    let link = PairingLink::open()
        .await
        .context("cannot start WhatsApp pairing listener")?;
    let url = link.url().to_owned();
    *pairing = PairingState::Active(link);
    let _ = incoming.send(PageEvent::PairingStarted(id));
    Ok(PairingPage {
        url,
        started: Some(id),
    })
}

async fn run_page(
    cdp: &Cdp,
    url: &str,
    origin: &str,
    number: &str,
    state: &watch::Sender<BrowserState>,
    incoming: &mpsc::UnboundedSender<PageEvent>,
    pairing: &mut PairingState,
    commands: &mut mpsc::UnboundedReceiver<Control>,
) -> anyhow::Result<()> {
    let mut detached = cdp.detached.subscribe();
    let create = timeout(
        SETUP_TIMEOUT,
        cdp.command(
            "Target.createTarget",
            json!({"url": url, "background": false}),
            None,
        ),
    )
    .await
    .context("timed out creating the WhatsApp page")??;
    let target = create
        .get("targetId")
        .and_then(Value::as_str)
        .context("Chromium did not return the page target")?;
    let attached = timeout(
        SETUP_TIMEOUT,
        cdp.command(
            "Target.attachToTarget",
            json!({"targetId": target, "flatten": true}),
            None,
        ),
    )
    .await
    .context("timed out attaching the WhatsApp page")??;
    let session = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .context("Chromium did not return the page session")?
        .to_owned();
    let expression = poll_expression(origin, number)?;
    let mut failure_since = None;
    let mut timeout_since = None;
    let mut logout_attempted = false;
    let mut logout_wait: Option<(oneshot::Sender<anyhow::Result<()>>, tokio::time::Instant)> = None;
    let mut probe_wait = None;
    let mut poll = tokio::time::interval(POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let result = tokio::select! {
            // A slow poll can make the next tick ready before a queued probe is received.
            biased;
            command = commands.recv() => {
                let Some(command) = command else { return Ok(()); };
                match command {
                    Control::Probe(reply) => {
                        if !reply.is_closed() {
                            probe_wait = Some(reply);
                            poll.reset_immediately();
                        }
                    }
                    Control::Pair(id, reply) => {
                        if reply.is_closed() { continue; }
                        let unpaired = matches!(&*state.borrow(), BrowserState::Unlinked);
                        let result = if unpaired {
                            begin_pairing(pairing, cdp, &session, origin, state, incoming, id, &reply).await
                        } else {
                            Err(anyhow::anyhow!("WhatsApp is not explicitly unpaired"))
                        };
                        let _ = reply.send(result);
                    }
                    Control::Logout(reply) => {
                        if reply.is_closed() { continue; }
                        let current = state.borrow().clone();
                        if matches!(current, BrowserState::Unlinked) {
                            let _ = reply.send(Ok(()));
                        } else if logout_wait.is_some() {
                            let _ = reply.send(Err(anyhow::anyhow!("WhatsApp logout confirmation is already pending")));
                        } else if !matches!(current, BrowserState::Linked(_)) && !logout_attempted {
                            let _ = reply.send(Err(anyhow::anyhow!("WhatsApp link status is not confirmed")));
                        } else {
                            if !logout_attempted {
                                logout_attempted = true;
                                publish_state(state, incoming, BrowserState::Checking);
                                let expression = adapter_operation_expression(origin, "logout()")?;
                                // The action is never repeated if its dispatch or result is ambiguous.
                                let _ = timeout(CLOSE_TIMEOUT, evaluate(cdp, &session, expression, false)).await;
                            }
                            logout_wait = Some((reply, tokio::time::Instant::now() + LOGOUT_TIMEOUT));
                        }
                    }
                }
                continue;
            }
            _ = async {
                match &logout_wait {
                    Some((_, deadline)) => tokio::time::sleep_until(*deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some((reply, _)) = logout_wait.take() {
                    let _ = reply.send(Err(anyhow::anyhow!("WhatsApp logout was not confirmed")));
                }
                continue;
            }
            event = next_pairing_request(pairing) => {
                match event {
                    None | Some(PairingEvent::Expired) => revoke_pairing(pairing, incoming, cdp, &session, origin).await,
                    Some(PairingEvent::Request(request)) => {
                        match respond_pairing_qr(cdp, &session, origin, request).await {
                            QrOutcome::Continue => {},
                            QrOutcome::Synced => {
                                revoke_expired_pairing(pairing, incoming, cdp, &session, origin).await;
                                publish_state(state, incoming, BrowserState::Linked(session.clone()));
                                revoke_pairing(pairing, incoming, cdp, &session, origin).await;
                            }
                            QrOutcome::Failed => revoke_pairing(pairing, incoming, cdp, &session, origin).await,
                        }
                    }
                }
                continue;
            }
            event = detached.recv() => {
                match event {
                    Ok(detached_session) if detached_session == session => bail!("WhatsApp page closed"),
                    Ok(_) => continue,
                    Err(_) => bail!("Chromium page lifecycle events unavailable"),
                }
            }
            _ = poll.tick() => {
                match timeout(CLOSE_TIMEOUT, evaluate(cdp, &session, expression.clone(), false)).await {
                    Ok(Ok(result)) => {
                        failure_since = None;
                        timeout_since = None;
                        result
                    }
                    failure => {
                        if cdp.is_closed() {
                            bail!("Chromium CDP connection closed");
                        }
                        if failure.is_err() {
                            timeout_since.get_or_insert_with(Instant::now);
                        } else {
                            timeout_since = None;
                        }
                        if failure_since.get_or_insert_with(Instant::now).elapsed() >= super::STATUS_TIMEOUT {
                            let failure = match failure {
                                Ok(Err(error)) => BrowserState::Unavailable(error.to_string()),
                                Err(_) if timeout_since.is_some_and(|since| since.elapsed() >= super::STATUS_TIMEOUT) => BrowserState::PageUnresponsive,
                                Err(_) => BrowserState::Unavailable("timed out contacting the WhatsApp page".into()),
                                Ok(Ok(_)) => unreachable!(),
                            };
                            revoke_pairing(pairing, incoming, cdp, &session, origin).await;
                            let link = failure.link_state();
                            publish_state(state, incoming, failure);
                            complete_probe(&mut probe_wait, link);
                        } else {
                            publish_state(state, incoming, BrowserState::Checking);
                        }
                        continue;
                    }
                }
            }
        };
        let reply: PollReply = match serde_json::from_value(result) {
            Ok(reply) => reply,
            Err(_) => {
                revoke_pairing(pairing, incoming, cdp, &session, origin).await;
                publish_state(
                    state,
                    incoming,
                    BrowserState::Unavailable("invalid WhatsApp adapter status".into()),
                );
                complete_probe(&mut probe_wait, LinkState::Unavailable);
                continue;
            }
        };
        let next = match reply.state.as_str() {
            "linked" if reply.synced && !reply.unpaired => BrowserState::Linked(session.clone()),
            "unpaired" if reply.unpaired && !reply.synced => BrowserState::Unlinked,
            "checking" if !reply.synced && !reply.unpaired => BrowserState::Checking,
            "origin" => {
                BrowserState::Unavailable("WhatsApp page left the authorized origin".to_owned())
            }
            _ => BrowserState::Unavailable("unrecognized WhatsApp adapter state".to_owned()),
        };
        let is_linked = matches!(next, BrowserState::Linked(_));
        let is_unlinked = matches!(next, BrowserState::Unlinked);
        let unavailable = matches!(next, BrowserState::Unavailable(_));
        let link = next.link_state();
        if is_linked {
            revoke_expired_pairing(pairing, incoming, cdp, &session, origin).await;
        }
        publish_state(state, incoming, next);
        complete_probe(&mut probe_wait, link);
        if is_unlinked {
            logout_attempted = false;
            if let Some((reply, _)) = logout_wait.take() {
                let _ = reply.send(Ok(()));
            }
        }
        if is_linked || unavailable {
            revoke_pairing(pairing, incoming, cdp, &session, origin).await;
        }
        if is_linked {
            for message in reply.messages {
                if incoming.send(PageEvent::Quote(message)).is_err() {
                    return Ok(());
                }
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum QrPageResult {
    Image { data: String },
    Pending,
    Unavailable,
    Interrupted,
    Synced,
}

enum QrOutcome {
    Continue,
    Synced,
    Failed,
}

async fn respond_pairing_qr(
    cdp: &Cdp,
    session: &str,
    origin: &str,
    request: QrRequest,
) -> QrOutcome {
    if request.is_closed() {
        return QrOutcome::Continue;
    }
    let result = timeout(CLOSE_TIMEOUT, read_pairing_qr(cdp, session, origin)).await;
    let (response, outcome) = match result {
        Ok(Ok(QrPageResult::Synced)) => (QrResponse::Unavailable, QrOutcome::Synced),
        Ok(Ok(QrPageResult::Pending)) => (QrResponse::Pending, QrOutcome::Continue),
        Ok(Ok(QrPageResult::Unavailable)) => (QrResponse::Unavailable, QrOutcome::Failed),
        Ok(Ok(QrPageResult::Interrupted)) => (QrResponse::Interrupted, QrOutcome::Failed),
        Ok(Ok(QrPageResult::Image { data })) => match decode_qr_png(&data) {
            Some(png) => (QrResponse::Image(png), QrOutcome::Continue),
            None => (QrResponse::Interrupted, QrOutcome::Failed),
        },
        Ok(Err(_)) | Err(_) => (QrResponse::Interrupted, QrOutcome::Failed),
    };
    let _ = request.send(response);
    outcome
}

async fn read_pairing_qr(cdp: &Cdp, session: &str, origin: &str) -> anyhow::Result<QrPageResult> {
    let expression = qr_expression(origin)?;
    let result = evaluate(cdp, session, expression, false).await?;
    serde_json::from_value(result).map_err(|_| anyhow::anyhow!("invalid WhatsApp QR status"))
}

pub(super) async fn clear_pairing_qr(cdp: &Cdp, session: &str, origin: &str) {
    let Ok(origin) = serde_json::to_string(origin) else {
        return;
    };
    let expression = format!(
        "(() => {{ if (window === window.top && location.origin === {origin}) {{ const state = window.__cooldexPairingQr; if (state) {{ state.observer.disconnect(); state.previous = null; delete window.__cooldexPairingQr; }} }} return true; }})()"
    );
    let _ = timeout(CLOSE_TIMEOUT, evaluate(cdp, session, expression, false)).await;
}

pub(super) fn qr_expression(origin: &str) -> anyhow::Result<String> {
    let origin = serde_json::to_string(origin)?;
    Ok(format!("({QR_SCRIPT})({origin})"))
}

pub(super) fn pairing_expression(origin: &str) -> anyhow::Result<String> {
    let origin_json = serde_json::to_string(origin)?;
    let operation = format!("startPairing(() => ({QR_SCRIPT})({origin_json}, true))");
    adapter_operation_expression(origin, &operation)
}

fn decode_qr_png(data: &str) -> Option<Vec<u8>> {
    let encoded = data.strip_prefix("data:image/png;base64,")?;
    if encoded.len() > MAX_QR_PNG_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let png = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    if png.len() > MAX_QR_PNG_BYTES
        || png.len() < 45
        || !png.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
        || !png.ends_with(b"\x00\x00\x00\x00IEND\xaeB`\x82")
    {
        return None;
    }
    let width = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?);
    if !(1..=2048).contains(&width) || !(1..=2048).contains(&height) {
        return None;
    }
    Some(png)
}
