//! A single local browser observes this desktop. Only the MCP runtime can grant control.
mod x11;

#[cfg(test)]
#[path = "viewer_tests.rs"]
mod tests;

use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::FromRequestParts;
use axum::extract::Request;
use axum::extract::State;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::extract::ws::WebSocket;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use axum::response::Response;
use futures::SinkExt as _;
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::sync::Semaphore;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::task::JoinSet;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::protocol::ComputerUseError;
use crate::protocol::ComputerUseErrorCode;
use crate::protocol::DesktopEnvironment;
use crate::protocol::ViewerStatus;

const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Viewer {
    url: String,
    page: Arc<Page>,
    server: JoinHandle<()>,
}

impl fmt::Debug for Viewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Viewer")
            .field("display", &self.page.display)
            .finish_non_exhaustive()
    }
}

struct Page {
    host: String,
    path: String,
    display: String,
    cookie: [u8; 16],
    slot: Arc<Semaphore>,
    access: Mutex<Access>,
    shutdown: CancellationToken,
}

#[derive(Default)]
struct Access {
    browser: Option<Browser>,
    last_grant: u64,
}

struct Browser {
    controls: x11::Controls,
    grant: watch::Sender<Option<u64>>,
}

impl Browser {
    fn revoke(&mut self) -> anyhow::Result<()> {
        let _ = self.grant.send_replace(None);
        self.controls.release()
    }
}

impl Viewer {
    pub(crate) async fn open(
        environment: &DesktopEnvironment,
        cookie: [u8; 16],
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let host = listener.local_addr()?.to_string();
        let path = format!("/{key:032x}/", key = rand::random::<u128>());
        let url = format!("http://{host}{path}");
        let page = Arc::new(Page {
            host,
            path,
            display: environment.display.clone(),
            cookie,
            slot: Arc::new(Semaphore::new(1)),
            access: Mutex::new(Access::default()),
            shutdown: CancellationToken::new(),
        });
        let app = Router::new().fallback(serve).with_state(Arc::clone(&page));
        let server = tokio::spawn(async move {
            if axum::serve(listener, app).await.is_err() {
                tracing::warn!("Computer Use viewer stopped serving local requests");
            }
        });
        Ok(Self { url, page, server })
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.server.is_finished()
    }

    pub(crate) async fn status(&self) -> ViewerStatus {
        let access = self.page.access.lock().await;
        ViewerStatus {
            url: self.url.clone(),
            connected: access.browser.is_some(),
            human_control: access
                .browser
                .as_ref()
                .is_some_and(|browser| browser.grant.borrow().is_some()),
        }
    }

    pub(crate) async fn set_human_control(&self, enabled: bool) -> Result<(), ComputerUseError> {
        let page = Arc::clone(&self.page);
        spawn_blocking(move || {
            let mut access = page.access.blocking_lock();
            let Access {
                browser,
                last_grant,
            } = &mut *access;
            let Some(browser) = browser else {
                return if enabled {
                    Err(ComputerUseError::new(
                        ComputerUseErrorCode::ViewerNotConnected,
                        "Open the local viewer before granting control.",
                        true,
                    ))
                } else {
                    Ok(())
                };
            };
            if enabled {
                if browser.grant.borrow().is_none() {
                    *last_grant += 1;
                    let _ = browser.grant.send_replace(Some(*last_grant));
                }
            } else {
                browser.revoke().map_err(|_| control_failed())?;
            }
            Ok(())
        })
        .await
        .map_err(|_| control_failed())?
    }

    pub(crate) async fn close(&mut self) {
        self.page.shutdown.cancel();
        self.server.abort();
        let _ = (&mut self.server).await;
        // Axum owns upgraded sockets independently of its listener. Wait for the
        // connected browser to release any button before its X server goes away.
        let _closed = self.page.slot.acquire().await;
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.page.shutdown.cancel();
        self.server.abort();
    }
}

fn control_failed() -> ComputerUseError {
    ComputerUseError::new(
        ComputerUseErrorCode::SessionUnhealthy,
        "Could not update desktop control.",
        true,
    )
}

async fn serve(State(page): State<Arc<Page>>, request: Request) -> Response {
    let (mut parts, _) = request.into_parts();
    if parts.method != Method::GET
        || parts
            .headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            != Some(page.host.as_str())
        || page.shutdown.is_cancelled()
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (content_type, content) = match parts.uri.path().strip_prefix(page.path.as_str()) {
        Some("") => (
            "text/html; charset=utf-8",
            include_str!("viewer/index.html"),
        ),
        Some("viewer.css") => ("text/css; charset=utf-8", include_str!("viewer/viewer.css")),
        Some("viewer.js") => (
            "text/javascript; charset=utf-8",
            include_str!("viewer/viewer.js"),
        ),
        Some("socket") => {
            let origin = format!("http://{}", page.host);
            if parts
                .headers
                .get(header::ORIGIN)
                .and_then(|h| h.to_str().ok())
                != Some(origin.as_str())
            {
                return StatusCode::FORBIDDEN.into_response();
            }
            let Ok(upgrade) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let Ok(slot) = Arc::clone(&page.slot).try_acquire_owned() else {
                return StatusCode::CONFLICT.into_response();
            };
            return upgrade
                .max_message_size(2048)
                .max_frame_size(2048)
                .on_upgrade(move |socket| async move {
                    let _slot = slot;
                    run_connection(page, socket).await;
                });
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let policy = format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src ws://{}; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        page.host
    );
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, &policy),
        ],
        content,
    )
        .into_response()
}

async fn run_connection(page: Arc<Page>, mut socket: WebSocket) {
    let target = Arc::clone(&page);
    let connect = spawn_blocking(move || x11::connect(&target.display, target.cookie));
    let (desktop, controls) = tokio::select! {
        _ = page.shutdown.cancelled() => return,
        result = connect => match result {
            Ok(Ok(connected)) => connected,
            _ => return,
        }
    };
    let (grant, changes) = watch::channel(None);
    page.access.lock().await.browser = Some(Browser { controls, grant });
    tokio::select! {
        _ = page.shutdown.cancelled() => {},
        _ = stream(&page, &mut socket, Arc::new(desktop), changes) => {},
    }
    let _ = spawn_blocking(move || {
        let mut access = page.access.blocking_lock();
        if let Some(mut browser) = access.browser.take() {
            let _ = browser.revoke();
        }
    })
    .await;
    // Receiving Close queues a reply in Tungstenite. Release the desktop first,
    // then flush the handshake before dropping the upgraded connection.
    let _ = timeout(SOCKET_WRITE_TIMEOUT, socket.close()).await;
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum RequestMessage {
    Frame,
    Return { grant: u64 },
    Input { grant: u64, event: x11::Input },
}

async fn stream(
    page: &Arc<Page>,
    socket: &mut WebSocket,
    desktop: Arc<x11::Desktop>,
    mut changes: watch::Receiver<Option<u64>>,
) -> anyhow::Result<()> {
    let mut frames = JoinSet::<anyhow::Result<Vec<u8>>>::new();
    changes.mark_changed();
    loop {
        let reply = tokio::select! {
            biased;
            changed = changes.changed() => {
                changed?;
                let grant = *changes.borrow_and_update();
                Message::Text(json!({"type":"state","display":page.display,"grant":grant}).to_string().into())
            }
            Some(done) = frames.join_next(), if !frames.is_empty() => {
                let bytes: Vec<u8> = done??;
                Message::Binary(bytes.into())
            }
            next = socket.recv() => {
                let text = match next {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => break,
                };
                match serde_json::from_str::<RequestMessage>(&text)? {
                    RequestMessage::Frame => {
                        if frames.is_empty() {
                            let desktop = Arc::clone(&desktop);
                            frames.spawn_blocking(move || desktop.frame());
                        }
                        continue;
                    }
                    request => {
                        let target = Arc::clone(page);
                        let accepted = spawn_blocking(move || apply(&target, request)).await??;
                        if accepted {
                            continue;
                        }
                        Message::Text(r#"{"type":"unavailable"}"#.into())
                    }
                }
            }
        };
        timeout(SOCKET_WRITE_TIMEOUT, socket.send(reply)).await??;
    }
    Ok(())
}

// Input and revocation use the same short critical section, never the frame
// encoder. A late event from an earlier grant cannot land after a regrant.
fn apply(page: &Page, request: RequestMessage) -> anyhow::Result<bool> {
    let mut access = page.access.blocking_lock();
    let Some(browser) = &mut access.browser else {
        return Ok(true);
    };
    let active = *browser.grant.borrow();
    match request {
        RequestMessage::Input { grant, event } if active == Some(grant) => {
            browser.controls.input(event)
        }
        RequestMessage::Return { grant } if active == Some(grant) => {
            browser.revoke()?;
            Ok(true)
        }
        _ => Ok(true),
    }
}
