use super::*;
use tokio::sync::mpsc::UnboundedReceiver;

fn accept(app: &mut App, rx: &mut UnboundedReceiver<AppEvent>) -> color_eyre::Result<WppAction> {
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let AppEvent::WppAction(action) = rx.try_recv()? else {
        panic!("expected WhatsApp action");
    };
    Ok(action)
}

pub(super) fn enter_orphan_doctor(
    app: &mut App,
    server: &AppServerSession,
    rx: &mut UnboundedReceiver<AppEvent>,
) -> color_eyre::Result<()> {
    let action = accept(app, rx)?;
    assert!(matches!(action, WppAction::Doctor));
    app.handle_wpp_action(server, action);
    assert!(app.wpp_menu.pending.is_none());
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Liberar socket e reconectar"));
    assert!(popup.contains("Cancelar"));
    Ok(())
}

pub(super) fn confirm_orphan(
    app: &mut App,
    server: &AppServerSession,
    rx: &mut UnboundedReceiver<AppEvent>,
) -> color_eyre::Result<WppAction> {
    enter_orphan_doctor(app, server, rx)?;
    app.chat_widget.handle_key_event(KeyCode::Down.into());
    let action = accept(app, rx)?;
    assert!(matches!(action, WppAction::ReleaseSocket(_)));
    Ok(action)
}

#[tokio::test(start_paused = true)]
async fn doctor_timeout_and_rejected_restart_never_retry_or_open_qr() {
    let mut control = fake();
    control.stall_diagnosis = true;
    let result = execute_wpp_request(&mut control, WppRequest::Diagnose, unexpected_open).await;
    assert!(matches!(result, Err(WppFailure::DiagnosisUnavailable)));
    assert_eq!(control.calls, [Call::Diagnose]);
    let result =
        execute_wpp_request(&mut control, WppRequest::RestartBrowser(6), unexpected_open).await;
    assert!(matches!(result, Err(WppFailure::ActionUncertain)));
    assert_eq!(control.calls, [Call::Diagnose, Call::RestartBrowser(6)]);
}

#[tokio::test]
async fn doctor_probes_same_controller_and_reports_observed_restart_state() -> color_eyre::Result<()>
{
    use tokio::io::AsyncBufReadExt;
    use tokio::io::AsyncWriteExt;

    let home = tempfile::tempdir()?;
    let (executable, socket) = isolated_wpp_menu_fixture(home.path())?;
    let listener = tokio::net::UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    let service = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(b"{\"type\":\"ready\"}\n").await.unwrap();
        let mut input = tokio::io::BufReader::new(stream);
        for (expected, link, revision) in [
            (serde_json::json!("Status"), "Linked", 7),
            (serde_json::json!("Diagnose"), "BrowserMissing", 8),
            (serde_json::json!("Diagnose"), "PageUnresponsive", 9),
            (
                serde_json::json!({"RestartBrowser":{"expected_revision":9}}),
                "Checking",
                10,
            ),
        ] {
            let mut line = String::new();
            input.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&line).unwrap(),
                serde_json::json!({"type":"control","data":expected})
            );
            let response = serde_json::json!({"type":"control","data":{"Status":{"Ok":{
                "settings":{"enabled":true,"include_subagent_messages":false},
                "link":link,"revision":revision,"pairing":"Idle"
            }}}});
            input
                .get_mut()
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
        assert_eq!(input.read_line(&mut String::new()).await.unwrap(), 0);
    });
    let mut app = make_test_app().await;
    app.config.codex_home = AbsolutePathBuf::from_absolute_path(home.path())?;
    app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path(&executable)?);
    let server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (chat, sender, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;
    app.open_wpp_menu(&server);
    let (id, result) = wait_wpp_finished(&mut rx).await?;
    app.finish_wpp_request(&server, id, result);
    for (condition, cancel) in [("não está em execução", true), ("não respondeu", false)] {
        app.chat_widget.handle_key_event(KeyCode::End.into());
        let action = accept(&mut app, &mut rx)?;
        assert!(matches!(action, WppAction::Doctor));
        app.handle_wpp_action(&server, action);
        let (id, result) = wait_wpp_finished(&mut rx).await?;
        app.finish_wpp_request(&server, id, result);
        let popup = render_bottom_popup(&app.chat_widget, 100);
        assert!(popup.contains(condition), "{popup}");
        assert!(popup.contains("Reiniciar só o Chromium"));
        if cancel {
            let action = accept(&mut app, &mut rx)?;
            assert!(matches!(action, WppAction::Back(_)));
            app.handle_wpp_action(&server, action);
            assert!(app.wpp_menu.pending.is_none());
        }
    }
    app.chat_widget.handle_key_event(KeyCode::Down.into());
    let action = accept(&mut app, &mut rx)?;
    assert!(matches!(action, WppAction::RestartBrowser(_, 9)));
    app.handle_wpp_action(&server, action);
    let (id, result) = wait_wpp_finished(&mut rx).await?;
    app.finish_wpp_request(&server, id, result);
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Vínculo: verificando"));
    drop(app);
    tokio::time::timeout(Duration::from_secs(5), service).await??;
    Ok(())
}

#[tokio::test]
async fn doctor_live_updates_reject_stale_restart_and_preserve_initiating_receipt()
-> color_eyre::Result<()> {
    let (mut app, server, mut rx, updates) = live_menu::live_menu().await?;
    app.wpp_menu.doctor = Some(2);
    let mut snapshot = status(LinkState::BrowserMissing);
    snapshot.revision = 8;
    live_menu::deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    app.chat_widget.handle_key_event(KeyCode::Down.into());
    let stale = accept(&mut app, &mut rx)?;
    assert!(matches!(stale, WppAction::RestartBrowser(2, 8)));
    app.handle_doctor_action(stale, crate::backend_id::BackendId::new(), None);
    app.handle_wpp_action(&server, WppAction::RestartBrowser(1, 8));
    assert!(app.wpp_menu.pending.is_none());
    snapshot.revision = 9;
    snapshot.link = LinkState::PageUnresponsive;
    live_menu::deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    app.handle_wpp_action(&server, stale);
    assert!(app.wpp_menu.pending.is_none());
    assert_eq!(
        app.chat_widget.selected_index_for_present_view(WPP_VIEW_ID),
        Some(0)
    );
    for (link, label) in [
        (LinkState::ProfileInUse, "acesso exclusivo ao perfil"),
        (LinkState::Unavailable, "determinar a causa"),
        (LinkState::Checking, "Verificando"),
        (LinkState::Unlinked, "não vinculado"),
        (LinkState::Linked, "Dispositivo vinculado"),
    ] {
        snapshot.revision += 1;
        snapshot.link = link;
        live_menu::deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
        let popup = render_bottom_popup(&app.chat_widget, 100);
        assert!(popup.contains(label), "{popup}");
        assert!(!popup.contains("Reiniciar"));
    }
    app.wpp_menu.initiated = Some(InitiatedPairing {
        id: 17,
        revision: snapshot.revision,
        opened: true,
    });
    snapshot.revision += 1;
    snapshot.pairing = PairingStatus::Pending(17);
    snapshot.link = LinkState::BrowserMissing;
    live_menu::deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Vínculo em andamento"));
    assert!(!popup.contains("Reiniciar"));
    snapshot.revision += 1;
    snapshot.link = LinkState::Unlinked;
    live_menu::deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Aguarde a leitura do QR"), "{popup}");
    assert!(!popup.contains("Volte ao menu para vincular"), "{popup}");
    snapshot.revision += 1;
    snapshot.pairing = PairingStatus::Confirmed(17);
    snapshot.link = LinkState::Linked;
    live_menu::deliver(&mut app, &server, &mut rx, &updates, snapshot).await?;
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Vínculo efetuado com sucesso"));
    let dismiss = accept(&mut app, &mut rx)?;
    app.handle_wpp_action(&server, dismiss);
    app.handle_wpp_action(&server, stale);
    app.finish_wpp_request(&server, 2, Ok(WppOutcome::Status(snapshot)));
    app.wpp_status_changed(&server, 1, Some(snapshot));
    assert!(!app.chat_widget.has_active_view());
    assert!(app.wpp_menu.pending.is_none());
    Ok(())
}

#[tokio::test]
async fn dismissed_doctor_ignores_pending_diagnosis_and_disconnect() -> color_eyre::Result<()> {
    let (mut app, server, mut rx, _updates) = live_menu::live_menu().await?;
    let controller = Arc::clone(&app.wpp_menu.controller);
    let lease = controller.lock().await;
    app.handle_wpp_action(&server, WppAction::Doctor);
    assert_eq!(app.wpp_menu.pending, Some((2, server.backend_id())));
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    let AppEvent::WppAction(action @ WppAction::Dismiss(1)) = rx.try_recv()? else {
        panic!("expected dismissal of the original menu");
    };
    app.handle_wpp_action(&server, action);
    drop(lease);
    let (id, result) = wait_wpp_finished(&mut rx).await?;
    assert_eq!(id, 2);
    assert!(matches!(&result, Err(WppFailure::DiagnosisUnavailable)));
    app.finish_wpp_request(&server, id, result);
    app.wpp_status_changed(&server, 1, None);
    assert!(!app.chat_widget.has_active_view());
    assert!(app.wpp_menu.presentation.is_none());
    assert!(controller.lock().await.is_none());
    Ok(())
}
