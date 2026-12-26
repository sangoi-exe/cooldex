//! A menu owns its status reader, not the controller or any dispatched operation.

use super::*;
use crate::key_hint::ShortcutHint;
use crate::keymap::ListAction;
use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;

fn acknowledgment_label(keymap: &crate::keymap::ListKeymap) -> String {
    let Some(hint) = keymap.primary_hint(ListAction::Accept) else {
        return "Continuar".to_string();
    };
    let key = match hint {
        ShortcutHint::Single(binding) => match binding.parts() {
            (KeyCode::Enter, KeyModifiers::NONE) => "Enter".to_string(),
            (KeyCode::F(n), KeyModifiers::NONE) => format!("F{n}"),
            _ => hint.display_label(),
        },
        ShortcutHint::Chord { .. } => hint.display_label(),
    };
    format!("Pressione {key} para continuar.")
}

impl InitiatedPairing {
    fn matches(&self, status: ChannelStatus) -> bool {
        matches!(status.pairing, PairingStatus::Pending(id) | PairingStatus::Confirmed(id) if id == self.id)
    }
}

impl WppMenuState {
    fn observe(&mut self, status: ChannelStatus) -> bool {
        if self
            .status
            .is_some_and(|current| current.revision >= status.revision)
        {
            return false;
        }
        if let Some(receipt) = &self.initiated
            && self
                .status
                .is_some_and(|previous| receipt.matches(previous))
            && !receipt.matches(status)
        {
            self.initiated = None;
        }
        self.status = Some(status);
        true
    }
}

impl App {
    pub(super) fn replace_wpp_view(&mut self, mut params: SelectionViewParams) {
        if let Some((id, _)) = self.wpp_menu.presentation {
            params.on_cancel = Some(Box::new(move |tx| {
                tx.send(AppEvent::WppAction(WppAction::Dismiss(id)));
            }));
        }
        if !params.items.is_empty() && params.initial_selected_idx.is_none() {
            params.initial_selected_idx = self
                .chat_widget
                .selected_index_for_present_view(WPP_VIEW_ID)
                .or(self.wpp_menu.selected.take());
        }
        if !self
            .chat_widget
            .replace_selection_view_if_present(WPP_VIEW_ID, params)
        {
            self.wpp_menu.retire_discarded_presentation();
        }
    }

    pub(super) fn apply_wpp_outcome(&mut self, outcome: WppOutcome) {
        let Some((presentation, _)) = self.wpp_menu.presentation else {
            return;
        };
        match outcome {
            WppOutcome::Subscribed(status, mut updates) => {
                self.wpp_menu.observe(status);
                let tx = self.app_event_tx.clone();
                self.wpp_menu.forwarder = Some(AbortOnDropHandle::new(tokio::spawn(async move {
                    while updates.changed().await.is_ok() {
                        let status = *updates.borrow_and_update();
                        tx.send(AppEvent::WppStatusChanged {
                            presentation,
                            status,
                        });
                    }
                    tx.send(AppEvent::WppStatusChanged {
                        presentation,
                        status: None,
                    });
                })));
            }
            WppOutcome::Status(status) => {
                self.wpp_menu.observe(status);
            }
            WppOutcome::Pairing {
                started,
                revision,
                opened,
            } => {
                // Reopening the same page is not a transfer of the original scan.
                if let Some(id) = started {
                    self.wpp_menu.initiated = Some(InitiatedPairing {
                        id,
                        revision,
                        opened,
                    });
                } else if let Some(receipt) = &mut self.wpp_menu.initiated {
                    receipt.opened = opened;
                }
                if !opened
                    && let Some(status) = self.wpp_menu.status
                    && status.link == LinkState::Unlinked
                {
                    self.replace_wpp_menu(Some(status), Some(BROWSER_UNAVAILABLE));
                    return;
                }
            }
        }
        self.refresh_wpp_status(presentation, None);
    }

    pub(in crate::app) fn wpp_status_changed(
        &mut self,
        app_server: &AppServerSession,
        presentation: u64,
        status: Option<ChannelStatus>,
    ) {
        if self.wpp_menu.presentation != Some((presentation, app_server.backend_id())) {
            return;
        }
        if self.wpp_server_home(app_server).is_none() || self.daemon_cli_executable.is_none() {
            self.wpp_menu.retire_discarded_presentation();
            self.replace_wpp_menu(None, Some(failure_message(WppFailure::LocalIdentity)));
            return;
        }
        let Some(status) = status else {
            let failure = if self.wpp_menu.pending.is_some() && self.wpp_menu.doctor.is_some() {
                WppFailure::DiagnosisUnavailable
            } else if self.wpp_menu.pending.is_some() {
                WppFailure::ActionUncertain
            } else {
                WppFailure::Unavailable
            };
            self.wpp_menu.retire_discarded_presentation();
            self.replace_wpp_menu(None, Some(failure_message(failure)));
            return;
        };
        if self.wpp_menu.observe(status) && self.wpp_menu.pending.is_none() {
            self.refresh_wpp_status(presentation, None);
        }
    }

    pub(super) fn refresh_wpp_status(&mut self, presentation: u64, failure: Option<&'static str>) {
        let Some(status) = self.wpp_menu.status else {
            return;
        };
        if let Some(receipt) = &self.wpp_menu.initiated {
            if status.pairing == PairingStatus::Confirmed(receipt.id) {
                self.wpp_menu.doctor = None;
                let mut header = vec![Line::from("Vínculo efetuado com sucesso!".bold())];
                if let Some(message) = failure {
                    header.push(Line::from(message.dim()));
                }
                self.replace_wpp_view(SelectionViewParams {
                    view_id: Some(WPP_VIEW_ID),
                    allow_input_when_disconnected: true,
                    header: Box::new(WppHeader(header)),
                    items: vec![SelectionItem {
                        name: acknowledgment_label(&self.keymap.list),
                        dismiss_on_select: true,
                        actions: vec![Box::new(move |tx| {
                            tx.send(AppEvent::WppAction(WppAction::Dismiss(presentation)));
                        })],
                        ..Default::default()
                    }],
                    ..SelectionViewParams::picker()
                });
                return;
            }
            // A peer can change settings before PairingStarted arrives. A newer revision can clear the wait hint, not ownership of this job.
            if self.wpp_menu.doctor.is_none()
                && (status.revision <= receipt.revision
                    || status.pairing == PairingStatus::Pending(receipt.id))
            {
                let message = if receipt.opened {
                    "Aguardando a leitura do QR no navegador..."
                } else {
                    BROWSER_UNAVAILABLE
                };
                self.replace_wpp_menu(Some(status), failure.or(Some(message)));
                return;
            }
        }
        if let Some(id) = self.wpp_menu.doctor {
            self.replace_wpp_view(doctor::params(id, Some(status)));
            return;
        }
        let pending = matches!(status.pairing, PairingStatus::Pending(_));
        self.replace_wpp_menu(
            Some(status),
            failure.or(pending.then_some("Vínculo em andamento...")),
        );
    }
}
