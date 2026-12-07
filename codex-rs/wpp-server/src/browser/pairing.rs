//! A transient loopback handoff to the already-owned WhatsApp page.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::extract::State;
use axum::http::Method;
use axum::http::StatusCode;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use uuid::Uuid;

const FOCUS_TIMEOUT: Duration = Duration::from_secs(5);

type FocusRequest = oneshot::Sender<bool>;

#[derive(Clone)]
struct LinkState {
    path: Arc<str>,
    active: Arc<AtomicBool>,
    requests: mpsc::UnboundedSender<FocusRequest>,
}

pub(super) struct PairingLink {
    url: String,
    active: Arc<AtomicBool>,
    requests: mpsc::UnboundedReceiver<FocusRequest>,
    server: JoinHandle<()>,
    server_finished: bool,
}

impl PairingLink {
    pub(super) async fn open() -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let path = format!("/pair/{}", Uuid::new_v4());
        let url = format!("http://{address}{path}");
        let active = Arc::new(AtomicBool::new(true));
        let (sender, requests) = mpsc::unbounded_channel();
        let app = Router::new().fallback(handoff).with_state(LinkState {
            path: Arc::from(path),
            active: Arc::clone(&active),
            requests: sender,
        });
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            url,
            active,
            requests,
            server,
            server_finished: false,
        })
    }

    pub(super) fn url(&self) -> &str {
        &self.url
    }

    pub(super) async fn next_request(&mut self) -> Option<FocusRequest> {
        tokio::select! {
            request = self.requests.recv() => request,
            _ = &mut self.server => {
                self.server_finished = true;
                None
            }
        }
    }

    pub(super) async fn close(&mut self) {
        self.active.store(false, Ordering::Release);
        if !self.server_finished {
            self.server.abort();
            let _ = (&mut self.server).await;
            self.server_finished = true;
        }
    }
}

impl Drop for PairingLink {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.server.abort();
    }
}

async fn handoff(State(state): State<LinkState>, request: Request) -> StatusCode {
    if request.method() != Method::GET
        || request.uri().path_and_query().map(|value| value.as_str()) != Some(state.path.as_ref())
        || !state.active.load(Ordering::Acquire)
    {
        return StatusCode::NOT_FOUND;
    }
    let (reply, response) = oneshot::channel();
    if state.requests.send(reply).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    if matches!(timeout(FOCUS_TIMEOUT, response).await, Ok(Ok(true)))
        && state.active.load(Ordering::Acquire)
    {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}
