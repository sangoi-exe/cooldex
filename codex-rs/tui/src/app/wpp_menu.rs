//! Local controls for the one personal WhatsApp channel.
//!
//! The controller is retained for the TUI lifetime, including while a pairing page is open.
//! Pairing capabilities never enter the app-event queue or a history cell.

use std::future::Future;
use std::net::Ipv4Addr;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::app_server_session::AppServerConnectionKind;
use codex_wpp_server::ChannelStatus;
use codex_wpp_server::Controller;
use codex_wpp_server::LinkState;
use codex_wpp_server::OrphanSocket;
use codex_wpp_server::PairingPage;
use codex_wpp_server::PairingStatus;
use codex_wpp_server::SettingChange;
use ratatui::buffer::Buffer;
use ratatui::widgets::Paragraph;
use tokio::sync::Mutex;
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

mod doctor;
mod live;

const WPP_VIEW_ID: &str = "wpp-personal-channel";
const BROWSER_UNAVAILABLE: &str =
    "Não foi possível abrir a página no navegador. Selecione Vincular para tentar novamente.";

struct InitiatedPairing {
    id: u64,
    revision: u64,
    opened: bool,
}

#[derive(Default)]
pub(super) struct WppMenuState {
    controller: Arc<Mutex<Option<WppConnection>>>,
    status: Option<ChannelStatus>,
    orphan: Option<OrphanSocket>,
    next_request_id: u64,
    pending: Option<(u64, crate::backend_id::BackendId)>,
    presentation: Option<(u64, crate::backend_id::BackendId)>,
    forwarder: Option<AbortOnDropHandle<()>>,
    initiated: Option<InitiatedPairing>,
    selected: Option<usize>,
    doctor: Option<u64>,
}

impl WppMenuState {
    // In-flight work retains the shared controller lease; only its old-channel presentation ends.
    pub(super) fn retire_discarded_presentation(&mut self) {
        self.presentation = None;
        self.forwarder = None;
        self.initiated = None;
        self.selected = None;
        self.doctor = None;
        self.pending = None;
        self.status = None;
        self.orphan = None;
    }
}

struct WppConnection {
    home: PathBuf,
    executable: PathBuf,
    controller: Controller,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum WppAction {
    Dismiss(u64),
    Doctor,
    Back(u64),
    RestartBrowser(u64, u64),
    ReleaseSocket(u64),
    Pair(u64),
    ConfirmLogout(u64),
    Logout(u64),
    SetEnabled(bool),
    SetSubagents(bool),
}

#[derive(Debug)]
enum WppRequest {
    Status,
    Diagnose,
    RestartBrowser(u64),
    ReleaseSocket(OrphanSocket),
    Pair(u64),
    Logout(u64),
    Set(SettingChange),
}

#[derive(Debug)]
pub(crate) enum WppOutcome {
    Subscribed(ChannelStatus, watch::Receiver<Option<ChannelStatus>>),
    Status(ChannelStatus),
    Pairing {
        started: Option<u64>,
        revision: u64,
        opened: bool,
    },
}

#[derive(Debug)]
pub(crate) enum WppFailure {
    DiagnosisUnavailable,
    Unconfigured,
    InvalidConfig,
    Unavailable,
    ActionUncertain,
    LocalIdentity,
    OrphanSocket(OrphanSocket),
}

struct WppHeader(Vec<Line<'static>>);

impl Renderable for WppHeader {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        Renderable::render(
            &Paragraph::new(crate::wrapping::word_wrap_lines(
                &self.0,
                usize::from(area.width),
            )),
            area,
            buf,
        );
    }

    fn desired_height(&self, width: u16) -> u16 {
        crate::wrapping::word_wrap_lines(&self.0, usize::from(width)).len() as u16
    }
}

fn failure_message(failure: WppFailure) -> &'static str {
    match failure {
        WppFailure::DiagnosisUnavailable => {
            "Diagnóstico inconclusivo. Nenhuma recuperação foi iniciada. Reabra /wpp para verificar."
        }
        WppFailure::Unconfigured => "Canal não configurado no config.toml do usuário.",
        WppFailure::InvalidConfig => {
            "Configuração do canal incompleta ou inválida no config.toml do usuário."
        }
        WppFailure::Unavailable => "Canal indisponível. Verifique a configuração e reabra /wpp.",
        WppFailure::ActionUncertain => {
            "A ação não pôde ser confirmada; o estado pode ter mudado. Reabra /wpp para verificar."
        }
        WppFailure::LocalIdentity => {
            "Não foi possível confirmar a pasta local do servidor. Gerencie o canal no próprio host."
        }
        WppFailure::OrphanSocket(_) => "Socket órfão detectado",
    }
}

fn orphan_menu_params() -> SelectionViewParams {
    SelectionViewParams {
        view_id: Some(WPP_VIEW_ID),
        allow_input_when_disconnected: true,
        header: Box::new(WppHeader(vec![
            Line::from("WhatsApp pessoal".bold()),
            Line::from("Socket órfão detectado"),
        ])),
        items: vec![doctor::entry()],
        ..SelectionViewParams::picker()
    }
}

fn wpp_menu_params(
    status: Option<ChannelStatus>,
    message: Option<&'static str>,
) -> SelectionViewParams {
    let mut header = vec![Line::from("WhatsApp pessoal".bold())];
    let link_text = match status.map(|status| status.link) {
        Some(LinkState::Checking) => "Vínculo: verificando",
        Some(LinkState::Linked) => "Vínculo: vinculado",
        Some(LinkState::Unlinked) => "Vínculo: não vinculado",
        Some(LinkState::Unavailable) => "Vínculo: indisponível (causa desconhecida)",
        Some(LinkState::BrowserMissing) => "Vínculo: Chromium do canal ausente",
        Some(LinkState::PageUnresponsive) => "Vínculo: página do WhatsApp sem resposta",
        Some(LinkState::ProfileInUse) => "Vínculo: acesso exclusivo ao perfil não confirmado",
        None => "Vínculo: estado desconhecido",
    };
    header.push(Line::from(link_text));
    if let Some(message) = message {
        header.push(Line::from(message.dim()));
    }
    header.push(Line::from(
        "Desligar o canal bloqueia mensagens recebidas e enviadas, sem desvincular.".dim(),
    ));
    let mut items = Vec::new();
    if let Some(status) = status {
        match status.link {
            LinkState::Unlinked => {
                let revision = status.revision;
                items.push(SelectionItem {
                    name: "Vincular".to_string(),
                    description: Some("Abrir o QR temporário no navegador".to_string()),
                    actions: vec![Box::new(move |tx| {
                        tx.send(AppEvent::WppAction(WppAction::Pair(revision)))
                    })],
                    ..Default::default()
                });
            }
            LinkState::Linked => {
                let revision = status.revision;
                items.push(SelectionItem {
                    name: "Desvincular".to_string(),
                    description: Some("Desvincular somente este dispositivo".to_string()),
                    actions: vec![Box::new(move |tx| {
                        tx.send(AppEvent::WppAction(WppAction::ConfirmLogout(revision)))
                    })],
                    ..Default::default()
                });
            }
            LinkState::Checking
            | LinkState::Unavailable
            | LinkState::BrowserMissing
            | LinkState::PageUnresponsive
            | LinkState::ProfileInUse => {
                items.push(SelectionItem {
                    name: "Vincular / Desvincular".to_string(),
                    disabled_reason: Some("Aguarde o perfil estar disponível".to_string()),
                    ..Default::default()
                });
            }
        }
        let enabled = !status.settings.enabled;
        items.push(SelectionItem {
            name: format!(
                "Canal: {}",
                if status.settings.enabled {
                    "Ligado"
                } else {
                    "Desligado"
                }
            ),
            description: Some(if enabled { "Ligar" } else { "Desligar" }.to_string()),
            actions: vec![Box::new(move |tx| {
                tx.send(AppEvent::WppAction(WppAction::SetEnabled(enabled)))
            })],
            ..Default::default()
        });
        let include = !status.settings.include_subagent_messages;
        items.push(SelectionItem {
            name: format!(
                "Incluir subagentes: {}",
                if status.settings.include_subagent_messages {
                    "Sim"
                } else {
                    "Não"
                }
            ),
            description: Some(if include { "Incluir" } else { "Não incluir" }.to_string()),
            actions: vec![Box::new(move |tx| {
                tx.send(AppEvent::WppAction(WppAction::SetSubagents(include)))
            })],
            ..Default::default()
        });
        items.push(doctor::entry());
    }
    SelectionViewParams {
        view_id: Some(WPP_VIEW_ID),
        allow_input_when_disconnected: true,
        header: Box::new(WppHeader(header)),
        items,
        ..SelectionViewParams::picker()
    }
}

fn logout_confirmation(revision: u64) -> SelectionViewParams {
    SelectionViewParams {
        header: Box::new(WppHeader(vec![
            Line::from("Desvincular este dispositivo?".bold()),
            Line::from("A conta do WhatsApp não será apagada; somente este vínculo será removido."),
        ])),
        allow_input_when_disconnected: true,
        items: vec![
            SelectionItem {
                name: "Cancelar".to_string(),
                dismiss_on_select: true,
                ..Default::default()
            },
            SelectionItem {
                name: "Desvincular".to_string(),
                actions: vec![Box::new(move |tx| {
                    tx.send(AppEvent::WppAction(WppAction::Logout(revision)))
                })],
                require_explicit_confirmation: true,
                dismiss_on_select: true,
                ..Default::default()
            },
        ],
        ..SelectionViewParams::confirmation()
    }
}

impl App {
    fn wpp_server_home(&self, app_server: &AppServerSession) -> Option<Option<PathBuf>> {
        wpp_target_home(
            &self.app_server_target,
            app_server.connection_kind(),
            app_server.server_codex_home(),
        )
    }

    pub(super) fn open_wpp_menu(&mut self, app_server: &AppServerSession) {
        self.wpp_menu.retire_discarded_presentation();
        // Always show the menu first; opening it never opens the pairing page.
        let loading = || wpp_menu_params(None, Some("Verificando o canal..."));
        if !self
            .chat_widget
            .replace_selection_view_if_present(WPP_VIEW_ID, loading())
        {
            self.chat_widget.show_selection_view(loading());
        }
        let Some(server_home) = self.wpp_server_home(app_server) else {
            self.replace_wpp_menu(None, Some("Não foi possível confirmar este servidor e a pasta local do Codex. Gerencie o canal no próprio host."));
            return;
        };
        if self.daemon_cli_executable.is_none() {
            self.replace_wpp_menu(None, Some("Execute o CLI local para gerenciar o canal."));
        } else {
            self.begin_wpp_request(WppRequest::Status, server_home, app_server.backend_id());
        }
    }

    fn replace_wpp_menu(&mut self, status: Option<ChannelStatus>, message: Option<&'static str>) {
        self.replace_wpp_view(wpp_menu_params(status, message));
    }

    pub(super) fn handle_wpp_action(&mut self, app_server: &AppServerSession, action: WppAction) {
        if let WppAction::Dismiss(id) = action {
            if self
                .wpp_menu
                .presentation
                .is_some_and(|(current, _)| current == id)
            {
                self.wpp_menu.retire_discarded_presentation();
            }
            return;
        }
        let Some(server_home) = self
            .wpp_server_home(app_server)
            .filter(|_| self.daemon_cli_executable.is_some())
        else {
            self.wpp_menu.retire_discarded_presentation();
            self.replace_wpp_menu(None, Some("Controle local indisponível. Reabra /wpp."));
            return;
        };
        if self.wpp_menu.pending.is_some() {
            return;
        }
        if matches!(
            action,
            WppAction::Doctor
                | WppAction::Back(_)
                | WppAction::ReleaseSocket(_)
                | WppAction::RestartBrowser(..)
        ) {
            self.handle_doctor_action(action, app_server.backend_id(), server_home);
            return;
        }
        if self.wpp_menu.doctor.is_some() {
            return;
        }
        let Some(status) = self.wpp_menu.status else {
            self.replace_wpp_menu(
                None,
                Some("Estado desconhecido. Reabra /wpp para verificar."),
            );
            return;
        };
        match action {
            WppAction::Pair(revision)
                if status.link == LinkState::Unlinked && status.revision == revision =>
            {
                self.begin_wpp_request(
                    WppRequest::Pair(revision),
                    server_home,
                    app_server.backend_id(),
                );
            }
            WppAction::ConfirmLogout(revision)
                if status.link == LinkState::Linked && status.revision == revision =>
            {
                self.chat_widget
                    .show_selection_view(logout_confirmation(revision));
            }
            WppAction::Logout(revision)
                if status.link == LinkState::Linked && status.revision == revision =>
            {
                self.begin_wpp_request(
                    WppRequest::Logout(revision),
                    server_home,
                    app_server.backend_id(),
                );
            }
            WppAction::SetEnabled(enabled) => self.begin_wpp_request(
                WppRequest::Set(SettingChange::Enabled(enabled)),
                server_home,
                app_server.backend_id(),
            ),
            WppAction::SetSubagents(include) => self.begin_wpp_request(
                WppRequest::Set(SettingChange::IncludeSubagentMessages(include)),
                server_home,
                app_server.backend_id(),
            ),
            _ => self.replace_wpp_menu(
                Some(status),
                Some("O estado do vínculo mudou. Confira antes de tentar novamente."),
            ),
        }
    }

    fn begin_wpp_request(
        &mut self,
        request: WppRequest,
        server_home: Option<PathBuf>,
        backend_id: crate::backend_id::BackendId,
    ) {
        let Some(executable) = self
            .daemon_cli_executable
            .as_ref()
            .map(|path| path.to_path_buf())
        else {
            return;
        };
        let home = self.config.codex_home.to_path_buf();
        self.wpp_menu.next_request_id = self.wpp_menu.next_request_id.wrapping_add(1);
        let request_id = self.wpp_menu.next_request_id;
        if matches!(request, WppRequest::Status) {
            self.wpp_menu.presentation = Some((request_id, backend_id));
        }
        self.wpp_menu.pending = Some((request_id, backend_id));
        self.wpp_menu.doctor = matches!(request, WppRequest::Diagnose).then_some(request_id);
        self.wpp_menu.selected = self
            .chat_widget
            .selected_index_for_present_view(WPP_VIEW_ID);
        self.wpp_menu.orphan = None;
        self.replace_wpp_menu(None, Some("Aguarde..."));
        let controller = Arc::clone(&self.wpp_menu.controller);
        let tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let result =
                perform_wpp_request(controller, executable, home, server_home, request).await;
            tx.send(AppEvent::WppFinished { request_id, result });
        });
    }

    pub(super) fn finish_wpp_request(
        &mut self,
        app_server: &AppServerSession,
        request_id: u64,
        result: std::result::Result<WppOutcome, WppFailure>,
    ) {
        let Some((pending_id, pending_backend)) = self.wpp_menu.pending else {
            return;
        };
        if pending_id != request_id {
            return;
        }
        self.wpp_menu.pending = None;
        if pending_backend != app_server.backend_id() || self.wpp_server_home(app_server).is_none()
        {
            self.wpp_menu.retire_discarded_presentation();
            self.replace_wpp_menu(None, Some("Não foi possível confirmar este servidor e a pasta local do Codex. Gerencie o canal no próprio host."));
            return;
        }
        match result {
            Ok(outcome) => self.apply_wpp_outcome(outcome),
            Err(WppFailure::OrphanSocket(orphan)) => {
                self.wpp_menu.status = None;
                self.wpp_menu.orphan = Some(orphan);
                self.replace_wpp_view(orphan_menu_params());
            }
            Err(failure) => {
                self.wpp_menu.doctor = None;
                self.wpp_menu.orphan = None;
                if matches!(
                    failure,
                    WppFailure::ActionUncertain | WppFailure::DiagnosisUnavailable
                ) && self.wpp_menu.status.is_some()
                    && let Some((presentation, _)) = self.wpp_menu.presentation
                {
                    self.refresh_wpp_status(presentation, Some(failure_message(failure)));
                } else {
                    self.wpp_menu.retire_discarded_presentation();
                    self.replace_wpp_menu(None, Some(failure_message(failure)));
                }
            }
        }
    }
}

fn wpp_target_home(
    target: &AppServerTarget,
    connection: Option<AppServerConnectionKind>,
    server_home: Option<&str>,
) -> Option<Option<PathBuf>> {
    match (target, connection) {
        (AppServerTarget::Embedded, Some(AppServerConnectionKind::InProcess)) => Some(None),
        (AppServerTarget::LocalDaemon { .. }, Some(AppServerConnectionKind::Remote))
        | (AppServerTarget::InstanceChild, Some(AppServerConnectionKind::InstanceChild)) => {
            server_home
                .filter(|home| Path::new(home).is_absolute())
                .map(|home| Some(PathBuf::from(home)))
        }
        _ => None,
    }
}

async fn perform_wpp_request(
    controller: Arc<Mutex<Option<WppConnection>>>,
    executable: PathBuf,
    home: PathBuf,
    server_home: Option<PathBuf>,
    request: WppRequest,
) -> std::result::Result<WppOutcome, WppFailure> {
    let home = tokio::fs::canonicalize(home)
        .await
        .map_err(|_| WppFailure::LocalIdentity)?;
    if let Some(server_home) = server_home {
        if !same_home(&home, &server_home).await {
            return Err(WppFailure::LocalIdentity);
        }
    }
    let mut slot = controller.lock().await;
    if slot
        .as_ref()
        .is_some_and(|connection| connection.home != home || connection.executable != executable)
    {
        return Err(WppFailure::LocalIdentity);
    }
    let is_recovery = matches!(&request, WppRequest::ReleaseSocket(_));
    let is_status = matches!(&request, WppRequest::Status);
    let request = if slot.is_none() {
        if matches!(&request, WppRequest::Diagnose) {
            return Err(WppFailure::DiagnosisUnavailable);
        }
        if !matches!(&request, WppRequest::Status | WppRequest::ReleaseSocket(_)) {
            return Err(WppFailure::ActionUncertain);
        }
        validate_wpp_config(&home).await?;
        let controller = match request {
            WppRequest::Status => match Controller::connect(&executable, &home).await {
                Ok(controller) => controller,
                Err(_) => return Err(inspect_orphan(&executable, &home).await),
            },
            WppRequest::ReleaseSocket(orphan) => orphan
                .reconnect(&executable, &home)
                .await
                .map_err(|_| WppFailure::Unavailable)?,
            _ => unreachable!("only status or recovery can connect"),
        };
        *slot = Some(WppConnection {
            home: home.clone(),
            executable: executable.clone(),
            controller,
        });
        WppRequest::Status
    } else if is_recovery {
        return Err(WppFailure::ActionUncertain);
    } else {
        request
    };
    let control = &mut slot
        .as_mut()
        .expect("controller was just connected")
        .controller;
    let result = execute_wpp_request(control, request, |url| async move {
        // The opener is synchronous and webbrowser logs its command at debug level.
        // Suppress that thread's tracing subscriber only for this call, never globally.
        tokio::task::spawn_blocking(move || {
            open_pairing_link(&url, |url| {
                tracing::subscriber::with_default(
                    tracing::subscriber::NoSubscriber::default(),
                    || webbrowser::open(url).is_ok(),
                )
            })
        })
        .await
        .unwrap_or(false)
    })
    .await;
    let lost_transport = result.is_err()
        && !slot
            .as_ref()
            .is_some_and(|connection| connection.controller.is_connected());
    if lost_transport {
        // A transport error may follow an applied operation. Never reconnect or replay it automatically.
        *slot = None;
    }
    if is_status && lost_transport {
        validate_wpp_config(&home).await?;
        return Err(inspect_orphan(&executable, &home).await);
    }
    result
}

async fn validate_wpp_config(home: &Path) -> std::result::Result<(), WppFailure> {
    let home = home.to_path_buf();
    match tokio::task::spawn_blocking(move || {
        codex_config::whatsapp::WhatsAppConfig::load_base(&home)
    })
    .await
    .map_err(|_| WppFailure::InvalidConfig)?
    {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(WppFailure::Unconfigured),
        Err(_) => Err(WppFailure::InvalidConfig),
    }
}

async fn inspect_orphan(executable: &Path, home: &Path) -> WppFailure {
    match OrphanSocket::inspect(executable, home).await {
        Ok(Some(orphan)) => WppFailure::OrphanSocket(orphan),
        Ok(None) | Err(_) => WppFailure::Unavailable,
    }
}

async fn same_home(local: &Path, server: &Path) -> bool {
    match (
        tokio::fs::canonicalize(local).await,
        tokio::fs::canonicalize(server).await,
    ) {
        (Ok(local), Ok(server)) => local == server,
        _ => false,
    }
}

trait WppControl {
    fn diagnose(&mut self) -> impl Future<Output = std::result::Result<ChannelStatus, ()>> + Send;
    fn restart_browser(
        &mut self,
        revision: u64,
    ) -> impl Future<Output = std::result::Result<ChannelStatus, ()>> + Send;
    fn subscribe(&self) -> watch::Receiver<Option<ChannelStatus>>;
    fn status(&mut self) -> impl Future<Output = std::result::Result<ChannelStatus, ()>> + Send;
    fn set(
        &mut self,
        change: SettingChange,
    ) -> impl Future<Output = std::result::Result<ChannelStatus, ()>> + Send;
    fn pair(
        &mut self,
        revision: u64,
    ) -> impl Future<Output = std::result::Result<PairingPage, ()>> + Send;
    fn logout(
        &mut self,
        revision: u64,
    ) -> impl Future<Output = std::result::Result<ChannelStatus, ()>> + Send;
}

impl WppControl for Controller {
    async fn diagnose(&mut self) -> std::result::Result<ChannelStatus, ()> {
        Controller::diagnose(self).await.map_err(|_| ())
    }

    async fn restart_browser(&mut self, revision: u64) -> std::result::Result<ChannelStatus, ()> {
        Controller::restart_browser(self, revision)
            .await
            .map_err(|_| ())
    }

    fn subscribe(&self) -> watch::Receiver<Option<ChannelStatus>> {
        Controller::subscribe(self)
    }

    async fn status(&mut self) -> std::result::Result<ChannelStatus, ()> {
        Controller::status(self).await.map_err(|_| ())
    }
    async fn set(&mut self, change: SettingChange) -> std::result::Result<ChannelStatus, ()> {
        Controller::set(self, change).await.map_err(|_| ())
    }
    async fn pair(&mut self, revision: u64) -> std::result::Result<PairingPage, ()> {
        Controller::pair(self, revision).await.map_err(|_| ())
    }
    async fn logout(&mut self, revision: u64) -> std::result::Result<ChannelStatus, ()> {
        Controller::logout(self, revision).await.map_err(|_| ())
    }
}

async fn execute_wpp_request<C, F, Fut>(
    control: &mut C,
    request: WppRequest,
    open: F,
) -> std::result::Result<WppOutcome, WppFailure>
where
    C: WppControl + Send,
    F: FnOnce(String) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    match request {
        WppRequest::ReleaseSocket(_) => unreachable!("recovery connects before control dispatch"),
        WppRequest::Diagnose => tokio::time::timeout(Duration::from_secs(30), control.diagnose())
            .await
            .map_err(|_| WppFailure::DiagnosisUnavailable)?
            .map(WppOutcome::Status)
            .map_err(|_| WppFailure::DiagnosisUnavailable),
        WppRequest::RestartBrowser(revision) => control
            .restart_browser(revision)
            .await
            .map(WppOutcome::Status)
            .map_err(|_| WppFailure::ActionUncertain),
        WppRequest::Status => {
            let updates = control.subscribe();
            let status = control
                .status()
                .await
                .map_err(|_| WppFailure::Unavailable)?;
            Ok(WppOutcome::Subscribed(status, updates))
        }
        WppRequest::Set(change) => control
            .set(change)
            .await
            .map(WppOutcome::Status)
            .map_err(|_| WppFailure::ActionUncertain),
        WppRequest::Logout(revision) => control
            .logout(revision)
            .await
            .map(WppOutcome::Status)
            .map_err(|_| WppFailure::ActionUncertain),
        WppRequest::Pair(revision) => {
            let PairingPage { url, started } = control
                .pair(revision)
                .await
                .map_err(|_| WppFailure::ActionUncertain)?;
            Ok(WppOutcome::Pairing {
                started,
                revision,
                opened: open(url).await,
            })
        }
    }
}

fn open_pairing_link(url: &str, opener: impl FnOnce(&str) -> bool) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let valid = parsed.scheme() == "http"
        && parsed.host() == Some(url::Host::Ipv4(Ipv4Addr::LOCALHOST))
        && parsed.port().is_some_and(|port| port != 0)
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && parsed
            .path()
            .strip_prefix("/pair/")
            .is_some_and(|token| uuid::Uuid::parse_str(token).is_ok());
    if !valid {
        return false;
    }
    opener(url)
}

#[cfg(test)]
#[path = "wpp_menu_tests.rs"]
pub(crate) mod tests;
