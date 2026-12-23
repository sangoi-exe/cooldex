//! Session-scoped Computer Use picker. Only the current presentation can open a browser.

use super::*;
use crate::app_server_session::AppServerConnectionKind;
use crate::backend_id::BackendId;
use codex_app_server_protocol::McpResourceContent;
use codex_app_server_protocol::McpResourceReadParams;
use codex_app_server_protocol::McpResourceReadResponse;
use codex_protocol::computer_use::COMPUTER_USE_SERVER_NAME;
use codex_protocol::computer_use::SESSION_VIEWERS_URI;
use codex_protocol::computer_use::SessionViewers;

const VIEW_ID: &str = "computer-use-viewers";
const UNAVAILABLE: &str = "Não foi possível consultar os desktops.";
const CHANGED: &str = "O desktop mudou, foi encerrado ou já está conectado.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewerRequest {
    id: uuid::Uuid,
    backend: BackendId,
    anchor: ThreadId,
}

#[derive(Clone)]
pub(crate) struct Selection {
    owner: ThreadId,
    desktop_id: String,
}

pub(crate) enum ViewerEvent {
    Read(ViewerRequest, Option<Selection>),
    Loaded(ViewerRequest, Option<Selection>, Option<SessionViewers>),
    Opened(ViewerRequest, bool),
}

// Do not trace the resource or any part of a browser capability, even on malformed replies.
impl std::fmt::Debug for ViewerEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Read(..) => "Read",
            Self::Loaded(..) => "Loaded",
            Self::Opened(..) => "Opened",
        })
    }
}

fn valid_link(url: &str) -> bool {
    let Some((port, token)) = url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.strip_suffix('/'))
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    port.parse::<u16>()
        .is_ok_and(|n| n != 0 && n.to_string() == port)
        && token.len() == 32
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn decode(response: McpResourceReadResponse) -> Option<SessionViewers> {
    let [
        McpResourceContent::Text {
            uri,
            mime_type,
            text,
            ..
        },
    ] = response.contents.as_slice()
    else {
        return None;
    };
    if response.origin_call_id.is_some()
        || uri != SESSION_VIEWERS_URI
        || mime_type.as_deref() != Some("application/json")
    {
        return None;
    }
    let mut data: SessionViewers = serde_json::from_str(text).ok()?;
    let count = data.viewers.len();
    data.viewers.retain(|row| valid_link(&row.desktop.url));
    data.unavailable = data.unavailable.saturating_add(count - data.viewers.len());
    Some(data)
}

fn picker(message: &str, refresh: Option<ViewerRequest>) -> SelectionViewParams {
    // A held Enter can reach a replacement list. Its first action must never open a desktop.
    let (subtitle, first_item) = match refresh {
        Some(request) => (Some(message.into()), refresh_item(request)),
        None => (
            None,
            SelectionItem {
                name: message.into(),
                is_disabled: true,
                ..Default::default()
            },
        ),
    };
    SelectionViewParams {
        view_id: Some(VIEW_ID),
        title: Some("Desktops da sessão".into()),
        subtitle,
        items: vec![first_item],
        ..SelectionViewParams::picker()
    }
}

fn refresh_item(request: ViewerRequest) -> SelectionItem {
    SelectionItem {
        name: "Atualizar".into(),
        actions: vec![Box::new(move |tx| {
            tx.send(AppEvent::Viewers(ViewerEvent::Read(request, None)))
        })],
        ..Default::default()
    }
}

fn results(
    request: ViewerRequest,
    data: Option<SessionViewers>,
    notice: Option<&str>,
) -> SelectionViewParams {
    let status = match &data {
        None => UNAVAILABLE,
        Some(data) if data.unavailable > 0 => {
            "Consulta incompleta: alguns agentes estão indisponíveis."
        }
        Some(data) if data.viewers.is_empty() => "Nenhum desktop ativo.",
        Some(_) => "Links privados. Não compartilhe.",
    };
    let message = notice.map_or_else(|| status.to_string(), |text| format!("{text} {status}"));
    let mut params = picker(&message, Some(request));
    if let Some(data) = data {
        for row in data.viewers {
            let desktop = row.desktop;
            let state = if desktop.human_control {
                "Conectado · controle humano · atualizar"
            } else if desktop.connected {
                "Conectado · somente leitura · atualizar"
            } else {
                "Abrir · desconectado"
            };
            let selection = (!desktop.connected && !desktop.human_control).then_some(Selection {
                owner: row.thread_id,
                desktop_id: desktop.desktop_id,
            });
            params.items.push(SelectionItem {
                name: format!(
                    "{} · {state} · {}  {}",
                    desktop.display, row.agent, desktop.url
                ),
                require_explicit_confirmation: true,
                actions: vec![Box::new(move |tx| {
                    tx.send(AppEvent::Viewers(ViewerEvent::Read(
                        request,
                        selection.clone(),
                    )))
                })],
                ..Default::default()
            });
        }
    }
    params
}

fn fresh_link<'a>(data: &'a SessionViewers, selected: &Selection) -> Option<&'a str> {
    let desktop = &data
        .viewers
        .iter()
        .find(|row| {
            row.thread_id == selected.owner && row.desktop.desktop_id == selected.desktop_id
        })?
        .desktop;
    (!desktop.connected && !desktop.human_control && valid_link(&desktop.url))
        .then_some(desktop.url.as_str())
}

impl App {
    fn viewer_anchor(&self, server: &AppServerSession) -> Option<ThreadId> {
        if !matches!(
            (&self.app_server_target, server.connection_kind()),
            (
                AppServerTarget::Embedded,
                Some(AppServerConnectionKind::InProcess)
            ) | (
                AppServerTarget::InstanceChild,
                Some(AppServerConnectionKind::InstanceChild)
            ) | (
                AppServerTarget::LocalDaemon { .. },
                Some(AppServerConnectionKind::Remote)
            )
        ) {
            return None;
        }
        let id = self.active_thread_id?;
        let channel = self.thread_event_channels.get(&id)?;
        (self.chat_widget.thread_id() == Some(id)
            && channel.attachment() == ThreadEventAttachment::Live
            && channel
                .backend_id
                .is_none_or(|owner| owner == server.backend_id()))
        .then_some(id)
    }

    pub(super) fn open_viewers(&mut self, server: &mut AppServerSession, anchor: Option<ThreadId>) {
        self.viewer_request = None;
        let Some(anchor) = anchor.filter(|id| self.viewer_anchor(server) == Some(*id)) else {
            self.chat_widget.show_selection_view(picker(
                "Abra uma sessão local ativa para consultar os desktops.",
                None,
            ));
            return;
        };
        self.read_viewers(server, anchor, None);
    }

    fn read_viewers(
        &mut self,
        server: &mut AppServerSession,
        anchor: ThreadId,
        selection: Option<Selection>,
    ) {
        let request = ViewerRequest {
            id: uuid::Uuid::new_v4(),
            backend: server.backend_id(),
            anchor,
        };
        self.viewer_request = Some(request);
        let loading = || picker("Consultando desktops…", None);
        if !self
            .chat_widget
            .replace_selection_view_if_present(VIEW_ID, loading())
        {
            self.chat_widget.show_selection_view(loading());
        }
        let handle = server.request_handle();
        let request_id = server.next_request_id();
        let tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let data = handle
                .request_typed::<McpResourceReadResponse>(ClientRequest::McpResourceRead {
                    request_id,
                    params: McpResourceReadParams {
                        thread_id: Some(anchor.to_string()),
                        server: COMPUTER_USE_SERVER_NAME.into(),
                        uri: SESSION_VIEWERS_URI.into(),
                        origin_call_id: None,
                        connector_id: None,
                        target: None,
                    },
                })
                .await
                .ok()
                .and_then(decode);
            tx.send(AppEvent::Viewers(ViewerEvent::Loaded(
                request, selection, data,
            )));
        });
    }

    pub(super) fn handle_viewer_event(
        &mut self,
        server: &mut AppServerSession,
        event: ViewerEvent,
        opener: impl FnOnce(&str) -> bool + Send + 'static,
    ) {
        let request = match &event {
            ViewerEvent::Read(request, _)
            | ViewerEvent::Loaded(request, ..)
            | ViewerEvent::Opened(request, _) => *request,
        };
        if self.viewer_request != Some(request) {
            return;
        }
        if request.backend != server.backend_id()
            || self.viewer_anchor(server) != Some(request.anchor)
        {
            self.viewer_request = None;
            self.chat_widget.replace_selection_view_if_present(
                VIEW_ID,
                picker("Sessão alterada. Reabra /viewers.", None),
            );
            return;
        }
        let active = self.chat_widget.active_view_is(VIEW_ID);
        let params = match event {
            ViewerEvent::Read(_, selected) => {
                if active {
                    self.read_viewers(server, request.anchor, selected);
                }
                return;
            }
            ViewerEvent::Loaded(_, selected, data) => {
                if let (Some(selection), Some(data)) = (&selected, &data)
                    && active
                    && let Some(url) = fresh_link(data, selection)
                {
                    let url = url.to_owned();
                    let tx = self.app_event_tx.clone();
                    // webbrowser logs the command at debug level. Suppress tracing on this thread only.
                    tokio::task::spawn_blocking(move || {
                        let opened = tracing::subscriber::with_default(
                            tracing::subscriber::NoSubscriber::default(),
                            || opener(&url),
                        );
                        tx.send(AppEvent::Viewers(ViewerEvent::Opened(request, opened)));
                    });
                    picker("Abrindo no navegador…", None)
                } else {
                    let notice = if selected.is_none() || data.is_none() {
                        None
                    } else if active {
                        Some(CHANGED)
                    } else {
                        Some("Abertura cancelada.")
                    };
                    results(request, data, notice)
                }
            }
            ViewerEvent::Opened(_, opened) => {
                let message = if opened {
                    "Link enviado ao navegador."
                } else {
                    "Não foi possível abrir o navegador."
                };
                picker(message, Some(request))
            }
        };
        self.chat_widget
            .replace_selection_view_if_present(VIEW_ID, params);
    }
}

#[cfg(test)]
#[path = "viewers_tests.rs"]
mod tests;
