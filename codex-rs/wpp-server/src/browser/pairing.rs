//! A transient loopback handoff to the already-owned WhatsApp page.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::extract::State;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::Response;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio::time::timeout;
use uuid::Uuid;

const LINK_LIFETIME: Duration = Duration::from_secs(10 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const PAGE: &str = include_str!("pairing.html");

pub(super) type QrRequest = oneshot::Sender<QrResponse>;

pub(super) enum QrResponse {
    Image(Vec<u8>),
    Pending,
    Unavailable,
    Interrupted,
}

pub(super) enum PairingEvent {
    Request(QrRequest),
    Expired,
}

#[derive(Clone)]
struct LinkState {
    path: Arc<str>,
    host: Arc<str>,
    origin: Arc<str>,
    active: Arc<AtomicBool>,
    deadline: Instant,
    requests: mpsc::UnboundedSender<QrRequest>,
}

pub(super) struct PairingLink {
    url: String,
    active: Arc<AtomicBool>,
    deadline: Instant,
    requests: mpsc::UnboundedReceiver<QrRequest>,
    server: JoinHandle<()>,
    server_finished: bool,
}

impl PairingLink {
    pub(super) async fn open() -> std::io::Result<Self> {
        Self::open_with_lifetime(LINK_LIFETIME).await
    }

    pub(super) async fn open_with_lifetime(lifetime: Duration) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let host = address.to_string();
        let origin = format!("http://{host}");
        let path = format!("/pair/{}", Uuid::new_v4());
        let url = format!("{origin}{path}");
        let active = Arc::new(AtomicBool::new(true));
        let deadline = Instant::now() + lifetime;
        let (sender, requests) = mpsc::unbounded_channel();
        let app = Router::new().fallback(handoff).with_state(LinkState {
            path: Arc::from(path),
            host: Arc::from(host),
            origin: Arc::from(origin),
            active: Arc::clone(&active),
            deadline,
            requests: sender,
        });
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            url,
            active,
            deadline,
            requests,
            server,
            server_finished: false,
        })
    }

    pub(super) fn url(&self) -> &str {
        &self.url
    }

    pub(super) fn is_expired(&self) -> bool {
        Instant::now() >= self.deadline || self.server.is_finished()
    }

    pub(super) async fn next_request(&mut self) -> Option<PairingEvent> {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(self.deadline) => Some(PairingEvent::Expired),
            _ = &mut self.server => {
                self.server_finished = true;
                None
            }
            request = self.requests.recv() => request.map(PairingEvent::Request),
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

async fn handoff(State(state): State<LinkState>, request: Request) -> Response {
    let path = request.uri().path_and_query().map(|value| value.as_str());
    let image_path = format!("{}/qr.png", state.path);
    let allowed_origin = request
        .headers()
        .get(header::ORIGIN)
        .is_none_or(|value| value.as_bytes() == state.origin.as_bytes());
    let allowed_site = request
        .headers()
        .get("sec-fetch-site")
        .is_none_or(|value| value == "same-origin" || value == "none");
    if request.method() != Method::GET
        || (path != Some(state.path.as_ref()) && path != Some(image_path.as_str()))
        || request
            .headers()
            .get(header::HOST)
            .map(|value| value.as_bytes())
            != Some(state.host.as_bytes())
        || !allowed_origin
        || !allowed_site
    {
        return response(StatusCode::NOT_FOUND, Body::empty(), None);
    }
    if !state.active.load(Ordering::Acquire) || Instant::now() >= state.deadline {
        return response(StatusCode::GONE, Body::empty(), None);
    }
    if path == Some(state.path.as_ref()) {
        return response(
            StatusCode::OK,
            Body::from(PAGE),
            Some("text/html; charset=utf-8"),
        );
    }

    let (reply, result) = oneshot::channel();
    if state.requests.send(reply).is_err() {
        return response(StatusCode::SERVICE_UNAVAILABLE, Body::empty(), None);
    }
    let result = timeout(REQUEST_TIMEOUT, result).await;
    if !state.active.load(Ordering::Acquire) || Instant::now() >= state.deadline {
        return response(StatusCode::GONE, Body::empty(), None);
    }
    match result {
        Ok(Ok(QrResponse::Image(png))) => {
            response(StatusCode::OK, Body::from(png), Some("image/png"))
        }
        Ok(Ok(QrResponse::Pending)) => response(StatusCode::NO_CONTENT, Body::empty(), None),
        Ok(Ok(QrResponse::Unavailable)) => response(StatusCode::NOT_FOUND, Body::empty(), None),
        Ok(Ok(QrResponse::Interrupted)) | Ok(Err(_)) | Err(_) => {
            response(StatusCode::SERVICE_UNAVAILABLE, Body::empty(), None)
        }
    }
}

fn response(status: StatusCode, body: Body, content_type: Option<&str>) -> Response {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header("cross-origin-resource-policy", "same-origin")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; img-src 'self' blob:; connect-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        );
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    builder.body(body).expect("static pairing response headers")
}
