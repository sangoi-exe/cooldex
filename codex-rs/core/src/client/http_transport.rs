//! Scope the routing token and HTTP pool to one owner and turn. Rebuild and sign every request.

use super::CurrentClientSetup;
use codex_api::ReqwestTransport;
use codex_http_client::ClientRouteClass;
use codex_http_client::HttpClient;
use codex_http_client::HttpClientFactory;
use codex_login::default_client::ClientRedirectPolicy;
use codex_login::default_client::create_client_for_route;
use codex_login::default_client::default_headers;
use codex_model_provider::ResponsesConnectionKey;
use codex_protocol::error::Result;
use std::sync::Arc;
use std::sync::OnceLock;
use tokio::sync::oneshot;

pub(crate) struct ResponsesTurnState {
    pub(super) owner: Option<u64>,
    pub(super) token: Arc<OnceLock<String>>,
    pub(super) http: ResponsesTransportCache,
}

impl ResponsesTurnState {
    pub(crate) fn new(owner: Option<u64>, token: Option<String>) -> Self {
        Self {
            owner,
            token: Arc::new(token.map(OnceLock::from).unwrap_or_default()),
            http: ResponsesTransportCache::default(),
        }
    }

    pub(super) async fn http_for_request(
        &mut self,
        setup: &CurrentClientSetup,
    ) -> Result<(ReqwestTransport, Option<oneshot::Sender<()>>)> {
        if self.owner != setup.auth_owner_generation {
            *self = Self::new(setup.auth_owner_generation, None);
        }
        self.http.for_request(setup).await
    }
}

/// Keep the unused cache small on turns that use WebSockets exclusively.
#[derive(Default)]
pub(super) struct ResponsesTransportCache(Option<Box<CachedTransport>>);

struct CachedTransport {
    key: TransportKey,
    client: HttpClient,
    completed: oneshot::Receiver<()>,
}

#[derive(PartialEq, Eq)]
struct TransportKey {
    connection: ResponsesConnectionKey,
    runtime_id: Option<String>,
    redirects: ClientRedirectPolicy,
    factory: HttpClientFactory,
}

impl ResponsesTransportCache {
    async fn for_request(
        &mut self,
        setup: &CurrentClientSetup,
    ) -> Result<(ReqwestTransport, Option<oneshot::Sender<()>>)> {
        let key = TransportKey {
            connection: ResponsesConnectionKey::new(&setup.api_provider, setup.auth_revision),
            runtime_id: setup.runtime_id.clone(),
            redirects: setup.http_redirect_policy(),
            factory: setup.http_client_factory.clone(),
        };
        let reusable = key.factory.can_reuse_connections();
        if reusable
            && let Some(cached) = &mut self.0
            && cached.key == key
            && cached.completed.try_recv().is_ok()
            && cached.client.has_default_headers(&default_headers())
        {
            let (tx, rx) = oneshot::channel();
            cached.completed = rx;
            return Ok((
                ReqwestTransport::from_http_client(cached.client.clone()),
                Some(tx),
            ));
        }

        // Drop the old pool even if a fresh build fails or the caller cancels it.
        self.0 = None;
        // Proxy discovery may outlive cancellation. Keep it off the runtime
        // without holding the shared client-build permit across unrelated turns.
        let factory = key.factory.clone();
        let url = setup.api_provider.url_for_path("/responses");
        let client = tokio::task::spawn_blocking(move || {
            create_client_for_route(&factory, &url, ClientRouteClass::Api, key.redirects)
        })
        .await?
        .map_err(std::io::Error::from)?;
        let completion = if reusable {
            let (tx, rx) = oneshot::channel();
            self.0 = Some(Box::new(CachedTransport {
                key,
                client: client.clone(),
                completed: rx,
            }));
            Some(tx)
        } else {
            None
        };
        Ok((ReqwestTransport::from_http_client(client), completion))
    }
}
