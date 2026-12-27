//! Doctor uses the current presentation's pinned socket or its existing controller, never a new connection to diagnose.

use super::*;

pub(super) fn entry() -> SelectionItem {
    SelectionItem {
        name: "Doctor".to_string(),
        description: Some("Diagnosticar o canal sem alterar nada".to_string()),
        actions: vec![Box::new(|tx| {
            tx.send(AppEvent::WppAction(WppAction::Doctor))
        })],
        ..Default::default()
    }
}

fn restart_allowed(status: ChannelStatus) -> bool {
    status.link.can_restart_browser() && !matches!(status.pairing, PairingStatus::Pending(_))
}

pub(super) fn params(id: u64, status: Option<ChannelStatus>) -> SelectionViewParams {
    let mut header = vec![Line::from("WhatsApp pessoal · Doctor".bold())];
    let recovery = if let Some(status) = status {
        header.push(Line::from("O serviço está respondendo."));
        header.push(Line::from(match status.link {
            LinkState::Checking => "Verificando o vínculo. Aguarde a atualização.",
            LinkState::Linked => "Dispositivo vinculado. Isso não confirma a entrega de mensagens.",
            LinkState::Unlinked if matches!(status.pairing, PairingStatus::Pending(_)) => {
                "Dispositivo ainda não vinculado."
            }
            LinkState::Unlinked => "Dispositivo não vinculado. Volte ao menu para vincular.",
            LinkState::Unavailable => {
                "Não foi possível determinar a causa. Não é seguro reiniciar."
            }
            LinkState::BrowserMissing => "O Chromium do canal não está em execução.",
            LinkState::PageUnresponsive => {
                "A página do WhatsApp não respondeu a várias verificações."
            }
            LinkState::ProfileInUse => {
                "Não foi possível confirmar o acesso exclusivo ao perfil. Confira se outra instância de codex ou cdx está usando o canal."
            }
        }));
        if matches!(status.pairing, PairingStatus::Pending(_)) {
            header.push(Line::from("Vínculo em andamento. Aguarde a leitura do QR."));
        }
        restart_allowed(status).then_some((
            "Reiniciar só o Chromium do canal",
            WppAction::RestartBrowser(id, status.revision),
        ))
    } else {
        header.push(Line::from("Socket órfão detectado: nenhum serviço escutava nesse endereço. O socket será verificado novamente antes da remoção."));
        Some(("Liberar socket e reconectar", WppAction::ReleaseSocket(id)))
    };
    let mut items = vec![SelectionItem {
        name: if recovery.is_some() {
            "Cancelar"
        } else {
            "Voltar"
        }
        .to_string(),
        actions: vec![Box::new(move |tx| {
            tx.send(AppEvent::WppAction(WppAction::Back(id)))
        })],
        ..Default::default()
    }];
    if let Some((label, action)) = recovery {
        header.push(Line::from("A recuperação afeta todas as janelas desta instalação. Envios na fila e respostas a mensagens antigas podem se perder. Não haverá reenvio automático."));
        header.push(Line::from(
            "As configurações e o perfil serão mantidos. Não será aberto um QR.",
        ));
        items.push(SelectionItem {
            name: label.to_string(),
            require_explicit_confirmation: true,
            actions: vec![Box::new(move |tx| tx.send(AppEvent::WppAction(action)))],
            ..Default::default()
        });
    }
    SelectionViewParams {
        view_id: Some(WPP_VIEW_ID),
        allow_input_when_disconnected: true,
        header: Box::new(WppHeader(header)),
        initial_selected_idx: Some(0),
        items,
        ..SelectionViewParams::picker()
    }
}

impl App {
    pub(super) fn handle_doctor_action(
        &mut self,
        action: WppAction,
        backend: crate::backend_id::BackendId,
        home: Option<PathBuf>,
    ) {
        let Some((presentation, owner)) = self.wpp_menu.presentation else {
            return;
        };
        if owner != backend {
            return;
        }
        match action {
            WppAction::Doctor if self.wpp_menu.doctor.is_none() => {
                if self.wpp_menu.orphan.is_some() {
                    // Keep the original pin. Re-entering Doctor must not revive a canceled confirmation.
                    self.wpp_menu.next_request_id = self.wpp_menu.next_request_id.wrapping_add(1);
                    let id = self.wpp_menu.next_request_id;
                    self.wpp_menu.doctor = Some(id);
                    self.replace_wpp_view(params(id, None));
                } else if self.wpp_menu.status.is_some() {
                    self.begin_wpp_request(WppRequest::Diagnose, home, backend);
                }
            }
            WppAction::Back(id) if self.wpp_menu.doctor == Some(id) => {
                self.wpp_menu.doctor = None;
                if self.wpp_menu.orphan.is_some() {
                    self.replace_wpp_view(orphan_menu_params());
                } else {
                    self.refresh_wpp_status(presentation, None);
                }
            }
            WppAction::ReleaseSocket(id) if self.wpp_menu.doctor == Some(id) => {
                if let Some(orphan) = self.wpp_menu.orphan.take() {
                    self.begin_wpp_request(WppRequest::ReleaseSocket(orphan), home, backend);
                }
            }
            WppAction::RestartBrowser(id, revision)
                if self.wpp_menu.doctor == Some(id)
                    && self.wpp_menu.status.is_some_and(|status| {
                        status.revision == revision && restart_allowed(status)
                    }) =>
            {
                self.begin_wpp_request(WppRequest::RestartBrowser(revision), home, backend);
            }
            _ => {}
        }
    }
}
