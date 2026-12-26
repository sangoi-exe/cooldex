use super::*;
use tokio::sync::mpsc::UnboundedReceiver;

pub(super) async fn live_menu() -> color_eyre::Result<(
    Box<App>,
    AppServerSession,
    UnboundedReceiver<AppEvent>,
    watch::Sender<Option<ChannelStatus>>,
)> {
    let mut app = make_test_app().await;
    let server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (chat, sender, rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;
    app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path("/not-a-real-codex")?);
    let (updates, subscription) = watch::channel(None);
    app.chat_widget
        .show_selection_view(wpp_menu_params(None, None));
    app.wpp_menu.next_request_id = 1;
    app.wpp_menu.presentation = Some((1, server.backend_id()));
    app.wpp_menu.pending = Some((1, server.backend_id()));
    app.finish_wpp_request(
        &server,
        1,
        Ok(WppOutcome::Subscribed(
            status(LinkState::Unlinked),
            subscription,
        )),
    );
    Ok((app, server, rx, updates))
}

pub(super) async fn deliver(
    app: &mut App,
    server: &AppServerSession,
    rx: &mut UnboundedReceiver<AppEvent>,
    updates: &watch::Sender<Option<ChannelStatus>>,
    snapshot: ChannelStatus,
) -> color_eyre::Result<()> {
    updates.send(Some(snapshot))?;
    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await?;
    let Some(AppEvent::WppStatusChanged {
        presentation,
        status,
    }) = event
    else {
        panic!("expected the live status event, got {event:?}");
    };
    app.wpp_status_changed(server, presentation, status);
    Ok(())
}

#[tokio::test]
async fn peer_tracks_pairing_settings_and_unlink_beneath_a_confirmation() -> color_eyre::Result<()>
{
    let (mut app, server, mut rx, updates) = live_menu().await?;
    app.chat_widget.handle_key_event(KeyCode::Down.into());
    let mut snapshot = status(LinkState::Unlinked);
    snapshot.revision = 8;
    snapshot.pairing = PairingStatus::Pending(11);
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Vínculo em andamento"));

    snapshot.revision = 9;
    snapshot.pairing = PairingStatus::Confirmed(11);
    snapshot.link = LinkState::Linked;
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Vínculo: vinculado"));
    assert!(!popup.contains("sucesso"));
    app.chat_widget.show_selection_view(logout_confirmation(9));
    snapshot.revision = 10;
    snapshot.settings.enabled = false;
    snapshot.settings.include_subagent_messages = true;
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Desvincular este dispositivo?"));
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Canal: Desligado"));
    assert!(popup.contains("Incluir subagentes: Sim"));

    snapshot.revision = 11;
    snapshot.link = LinkState::Unlinked;
    snapshot.pairing = PairingStatus::Idle;
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("não vinculado"));
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv()?,
        AppEvent::WppAction(WppAction::SetEnabled(true))
    ));
    Ok(())
}

#[tokio::test]
async fn early_confirmation_waits_for_opener_then_enter_only_dismisses() -> color_eyre::Result<()> {
    let (mut app, server, mut rx, updates) = live_menu().await?;
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let AppEvent::WppAction(WppAction::Pair(revision)) = rx.try_recv()? else {
        panic!("expected explicit pairing");
    };
    app.wpp_menu.pending = Some((2, server.backend_id()));
    app.replace_wpp_menu(None, Some("Aguarde..."));
    let mut snapshot = status(LinkState::Linked);
    snapshot.revision = 9;
    snapshot.pairing = PairingStatus::Confirmed(11);
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Aguarde..."));
    let mut control = fake();
    control.pair = Ok(PairingPage {
        url: "http://127.0.0.1:4321/pair/00000000-0000-4000-8000-000000000000".into(),
        started: Some(11),
    });
    let result = execute_wpp_request(&mut control, WppRequest::Pair(revision), |url| async move {
        open_pairing_link(&url, |_| true)
    })
    .await;
    app.finish_wpp_request(&server, 2, result);
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Vínculo efetuado com sucesso!"));
    assert!(popup.contains("Pressione Enter para continuar."));
    snapshot.revision = 10;
    snapshot.link = LinkState::Checking;
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Pressione Enter para continuar."));
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(!app.chat_widget.has_active_view());
    let AppEvent::WppAction(action @ WppAction::Dismiss(_)) = rx.try_recv()? else {
        panic!("Enter must only dismiss the success view");
    };
    app.handle_wpp_action(&server, action);
    assert!(app.wpp_menu.forwarder.is_none());
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn matching_scan_survives_interleaved_settings_updates() -> color_eyre::Result<()> {
    let (mut app, server, mut rx, updates) = live_menu().await?;
    app.wpp_menu.pending = Some((2, server.backend_id()));
    let mut snapshot = status(LinkState::Unlinked);
    snapshot.revision = 8;
    snapshot.settings.include_subagent_messages = true;
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    app.finish_wpp_request(
        &server,
        2,
        Ok(WppOutcome::Pairing {
            opened: true,
            started: Some(11),
            revision: 7,
        }),
    );
    snapshot.revision = 9;
    snapshot.pairing = PairingStatus::Pending(11);
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Aguardando a leitura"));
    app.wpp_menu.pending = Some((3, server.backend_id()));
    snapshot.revision = 10;
    snapshot.settings.enabled = false;
    let response = WppOutcome::Status(snapshot);
    snapshot.revision = 11;
    snapshot.link = LinkState::Linked;
    snapshot.pairing = PairingStatus::Confirmed(11);
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    app.finish_wpp_request(&server, 3, Ok(response));
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Vínculo efetuado com sucesso!"));
    snapshot.revision = 12;
    snapshot.link = LinkState::Unlinked;
    snapshot.pairing = PairingStatus::Idle;
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Vínculo: não vinculado"));
    assert!(!popup.contains("sucesso"));
    assert!(app.wpp_menu.initiated.is_none());
    Ok(())
}

#[tokio::test]
async fn explicit_retry_reuses_receipt_and_remapped_accept_dismisses_after_recheck()
-> color_eyre::Result<()> {
    let (mut app, server, mut rx, updates) = live_menu().await?;
    let mut control = fake();
    let mut snapshot = status(LinkState::Unlinked);
    for (request, started, opened) in [(2, Some(11), false), (3, None, true)] {
        app.chat_widget.handle_key_event(KeyCode::Enter.into());
        let AppEvent::WppAction(WppAction::Pair(revision)) = rx.try_recv()? else {
            panic!("expected explicit pairing");
        };
        app.wpp_menu.pending = Some((request, server.backend_id()));
        control.pair = Ok(PairingPage {
            url: "http://127.0.0.1:4321/pair/00000000-0000-4000-8000-000000000000".into(),
            started,
        });
        let result =
            execute_wpp_request(&mut control, WppRequest::Pair(revision), |url| async move {
                open_pairing_link(&url, |_| opened)
            })
            .await;
        app.finish_wpp_request(&server, request, result);
        if !opened {
            snapshot.revision = 8;
            snapshot.pairing = PairingStatus::Pending(11);
            deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
            let popup = render_bottom_popup(&app.chat_widget, 100);
            assert!(popup.contains("Não foi possível abrir a página"));
            assert!(!popup.contains("127.0.0.1"));
        }
    }
    assert_eq!(control.calls, vec![Call::Pair(7), Call::Pair(8)]);
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Aguardando a leitura"));

    let config = serde_json::from_value(serde_json::json!({"list": {"accept": "f6"}}))?;
    app.keymap = crate::keymap::RuntimeKeymap::from_config(&config).expect("valid remap");
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    snapshot.pairing = PairingStatus::Confirmed(11);
    for link in [LinkState::Linked, LinkState::Checking, LinkState::Linked] {
        snapshot.revision += 1;
        snapshot.link = link;
        deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
        let popup = render_bottom_popup(&app.chat_widget, 100);
        assert!(popup.contains("Vínculo efetuado com sucesso!"));
        assert!(popup.contains("Pressione F6 para continuar."));
        assert!(!popup.contains("Pressione Enter"));
    }
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(app.chat_widget.has_active_view());
    assert!(rx.try_recv().is_err());
    app.chat_widget.handle_key_event(KeyCode::F(6).into());
    assert!(!app.chat_widget.has_active_view());
    assert!(matches!(
        rx.try_recv()?,
        AppEvent::WppAction(WppAction::Dismiss(1))
    ));
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn broker_confirmation_outweighs_launch_failure_without_advertising_an_unbound_key()
-> color_eyre::Result<()> {
    let (mut app, server, mut rx, updates) = live_menu().await?;
    let config = serde_json::from_value(serde_json::json!({"list": {"accept": []}}))?;
    app.keymap = crate::keymap::RuntimeKeymap::from_config(&config).expect("unbound accept");
    app.chat_widget.apply_keymap_update(config, &app.keymap);
    app.wpp_menu.pending = Some((2, server.backend_id()));
    let mut snapshot = status(LinkState::Linked);
    snapshot.revision = 9;
    snapshot.pairing = PairingStatus::Confirmed(11);
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    app.finish_wpp_request(
        &server,
        2,
        Ok(WppOutcome::Pairing {
            started: Some(11),
            revision: 7,
            opened: false,
        }),
    );
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Vínculo efetuado com sucesso!"));
    assert!(popup.contains("Continuar"));
    assert!(!popup.contains("Pressione"));
    assert!(!popup.contains("tentar novamente"));
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    assert!(!app.chat_widget.has_active_view());
    Ok(())
}

#[tokio::test]
async fn expired_reused_and_retired_attempts_cannot_claim_a_later_link() -> color_eyre::Result<()> {
    let (mut app, server, mut rx, updates) = live_menu().await?;
    app.wpp_menu.pending = Some((2, server.backend_id()));
    app.finish_wpp_request(
        &server,
        2,
        Ok(WppOutcome::Pairing {
            opened: true,
            started: Some(11),
            revision: 7,
        }),
    );
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Aguardando a leitura"));
    let mut snapshot = status(LinkState::Unlinked);
    snapshot.revision = 9;
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(!render_bottom_popup(&app.chat_widget, 100).contains("Aguardando a leitura"));
    snapshot.revision = 10;
    snapshot.pairing = PairingStatus::Pending(12);
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    app.wpp_menu.pending = Some((3, server.backend_id()));
    app.finish_wpp_request(
        &server,
        3,
        Ok(WppOutcome::Pairing {
            opened: true,
            started: None,
            revision: 10,
        }),
    );
    snapshot.revision = 11;
    snapshot.pairing = PairingStatus::Confirmed(12);
    snapshot.link = LinkState::Linked;
    deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Vínculo: vinculado"));
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    let AppEvent::WppAction(action @ WppAction::Dismiss(_)) = rx.try_recv()? else {
        panic!("expected cancellation");
    };
    app.handle_wpp_action(&server, action);
    app.wpp_status_changed(&server, 1, Some(snapshot));
    assert!(!app.chat_widget.has_active_view());
    app.open_wpp_menu(&server);
    app.wpp_status_changed(&server, 1, Some(snapshot));
    app.finish_wpp_request(
        &server,
        3,
        Ok(WppOutcome::Pairing {
            opened: true,
            started: Some(12),
            revision: 10,
        }),
    );
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Aguarde"));
    let (id, result) = wait_wpp_finished(&mut rx).await?;
    app.finish_wpp_request(&server, id, result);
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("não configurado"));
    Ok(())
}
