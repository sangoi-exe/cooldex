//! Host-supplied header settings for threads on the Codex Responses endpoint.

use http::HeaderMap;

/// Controls per-item usage attribution in Responses streams for a thread and its children.
/// Seed in `StartThreadOptions::thread_extension_init` before starting the thread.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UsageAttributionPolicy {
    #[default]
    Exclude,
    Retain,
}

/// Seed in `StartThreadOptions::thread_extension_init` to supply Responses headers.
///
/// Applied only to the selected model on the OpenAI provider with Codex backend
/// auth, regardless of the base URL. The headers are sent on HTTP requests and
/// WebSocket handshakes; changes require a new socket. Other providers and
/// unrelated threads do not inherit these headers.
/// The resolved Responses format owns the Lite selector; this map cannot override it.
#[derive(Clone)]
pub struct CodexResponsesHeaders {
    pub model: String,
    pub headers: HeaderMap,
}

impl std::fmt::Debug for CodexResponsesHeaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexResponsesHeaders")
            .field("model", &self.model)
            .field("header_names", &self.headers.keys())
            .finish()
    }
}
