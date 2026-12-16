use super::*;
use std::os::unix::fs::MetadataExt;

#[tokio::test]
async fn cached_status_checks_current_config_only_after_transport_loss() -> color_eyre::Result<()> {
    use tokio::io::AsyncBufReadExt;
    use tokio::io::AsyncWriteExt;

    for invalid in [false, true] {
        let home = tempfile::tempdir()?;
        let (executable, socket) = isolated_wpp_menu_fixture(home.path())?;
        let listener = tokio::net::UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        let inode = std::fs::symlink_metadata(&socket)?.ino();
        let (close_tx, close_rx) = tokio::sync::oneshot::channel();
        let service = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            drop(listener);
            stream.write_all(b"{\"type\":\"ready\"}\n").await.unwrap();
            let mut input = tokio::io::BufReader::new(stream);
            for index in 0..3 {
                let mut line = String::new();
                input.read_line(&mut line).await.unwrap();
                assert_eq!(line, "{\"type\":\"control\",\"data\":\"Status\"}\n");
                let response: &[u8] = if index == 2 {
                    b"{\"type\":\"control\",\"data\":{\"Status\":{\"Err\":\"not ready\"}}}\n"
                } else {
                    b"{\"type\":\"control\",\"data\":{\"Status\":{\"Ok\":{\"settings\":{\"enabled\":true,\"include_subagent_messages\":false},\"link\":\"Linked\",\"pairing\":\"Idle\",\"revision\":4}}}}\n"
                };
                input.get_mut().write_all(response).await.unwrap();
            }
            close_rx.await.unwrap();
        });
        let mut app = make_test_app().await;
        app.config.codex_home = AbsolutePathBuf::from_absolute_path(home.path())?;
        app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path(&executable)?);
        let server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let (chat, sender, mut rx, _) = make_chatwidget_manual_with_sender().await;
        app.chat_widget = chat;
        app.app_event_tx = sender;

        app.open_wpp_menu(&server);
        let (request_id, result) = wait_wpp_finished(&mut rx).await?;
        assert!(
            matches!(&result, Ok(WppOutcome::Subscribed(snapshot, _)) if snapshot.link == LinkState::Linked)
        );
        app.finish_wpp_request(&server, request_id, result);
        if invalid {
            std::fs::write(home.path().join("config.toml"), "[whatsapp\n")?;
        } else {
            std::fs::remove_file(home.path().join("config.toml"))?;
        }

        // A still-healthy cached controller does not re-read the changed config.
        app.open_wpp_menu(&server);
        let (request_id, result) = wait_wpp_finished(&mut rx).await?;
        assert!(
            matches!(&result, Ok(WppOutcome::Subscribed(snapshot, _)) if snapshot.link == LinkState::Linked)
        );
        app.finish_wpp_request(&server, request_id, result);

        // A rejected Status still leaves the cached controller connected.
        app.open_wpp_menu(&server);
        let (request_id, result) = wait_wpp_finished(&mut rx).await?;
        assert!(matches!(&result, Err(WppFailure::Unavailable)));
        app.finish_wpp_request(&server, request_id, result);
        assert!(app.wpp_menu.orphan.is_none());
        assert!(
            app.wpp_menu
                .controller
                .lock()
                .await
                .as_ref()
                .unwrap()
                .controller
                .is_connected()
        );

        close_tx.send(()).unwrap();
        service.await?;
        app.open_wpp_menu(&server);
        let (request_id, result) = wait_wpp_finished(&mut rx).await?;
        if invalid {
            assert!(matches!(&result, Err(WppFailure::InvalidConfig)));
        } else {
            assert!(matches!(&result, Err(WppFailure::Unconfigured)));
        }
        app.finish_wpp_request(&server, request_id, result);
        let popup = render_bottom_popup(&app.chat_widget, 100);
        assert!(popup.contains(if invalid {
            "inválida"
        } else {
            "não configurado"
        }));
        assert!(!popup.contains("Liberar socket e reconectar"));
        assert!(app.wpp_menu.orphan.is_none());
        assert_eq!(std::fs::symlink_metadata(&socket)?.ino(), inode);
    }
    Ok(())
}

#[tokio::test]
async fn retired_orphan_action_cannot_release_its_old_socket() -> color_eyre::Result<()> {
    let home = tempfile::tempdir()?;
    let (executable, socket) = isolated_wpp_menu_fixture(home.path())?;
    let stale = tokio::net::UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    drop(stale);
    let inode = std::fs::symlink_metadata(&socket)?.ino();
    let mut app = make_test_app().await;
    app.config.codex_home = AbsolutePathBuf::from_absolute_path(home.path())?;
    app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path(&executable)?);
    let server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (chat, sender, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;
    app.open_wpp_menu(&server);
    let (request_id, result) = wait_wpp_finished(&mut rx).await?;
    assert!(matches!(&result, Err(WppFailure::OrphanSocket(_))));
    app.finish_wpp_request(&server, request_id, result);
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let action = match rx.try_recv()? {
        AppEvent::WppAction(action @ WppAction::ReleaseSocket(_)) => action,
        other => panic!("unexpected menu event: {other:?}"),
    };

    app.wpp_menu.retire_discarded_presentation();
    app.handle_wpp_action(&server, action);
    assert!(app.wpp_menu.pending.is_none());
    assert!(app.wpp_menu.orphan.is_none());
    assert_eq!(std::fs::symlink_metadata(&socket)?.ino(), inode);
    app.wpp_menu.status = Some(status(LinkState::Linked));
    app.wpp_menu.retire_discarded_presentation();
    assert!(app.wpp_menu.status.is_none());
    Ok(())
}

#[tokio::test]
async fn release_rechecks_config_after_orphan_was_presented() -> color_eyre::Result<()> {
    let home = tempfile::tempdir()?;
    let (executable, socket) = isolated_wpp_menu_fixture(home.path())?;
    let stale = tokio::net::UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    drop(stale);
    let inode = std::fs::symlink_metadata(&socket)?.ino();
    let mut app = make_test_app().await;
    app.config.codex_home = AbsolutePathBuf::from_absolute_path(home.path())?;
    app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path(&executable)?);
    let server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (chat, sender, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;
    app.open_wpp_menu(&server);
    let (request_id, result) = wait_wpp_finished(&mut rx).await?;
    assert!(matches!(&result, Err(WppFailure::OrphanSocket(_))));
    app.finish_wpp_request(&server, request_id, result);
    std::fs::remove_file(home.path().join("config.toml"))?;
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let action = match rx.try_recv()? {
        AppEvent::WppAction(action @ WppAction::ReleaseSocket(_)) => action,
        other => panic!("unexpected menu event: {other:?}"),
    };
    app.handle_wpp_action(&server, action);
    let (request_id, result) = wait_wpp_finished(&mut rx).await?;
    assert!(matches!(&result, Err(WppFailure::Unconfigured)));
    app.finish_wpp_request(&server, request_id, result);
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("não configurado"));
    assert_eq!(std::fs::symlink_metadata(&socket)?.ino(), inode);
    Ok(())
}

async fn serve_wpp_test_daemon(
    stream: tokio::net::TcpStream,
    home: PathBuf,
) -> color_eyre::Result<()> {
    use codex_app_server_protocol::JSONRPCMessage;
    use futures::SinkExt;
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;

    let mut socket = tokio_tungstenite::accept_async(stream).await?;
    while let Some(Ok(frame)) = socket.next().await {
        let Message::Text(text) = frame else {
            continue;
        };
        let JSONRPCMessage::Request(request) = serde_json::from_str(&text)? else {
            continue;
        };
        let response = match request.method.as_str() {
            "initialize" => {
                serde_json::json!({"result": {"userAgent": "wpp-reconnect-test/2.0.0", "codexHome": home}})
            }
            "account/read" => {
                serde_json::json!({"result": {"account": null, "requiresOpenaiAuth": false}})
            }
            "model/list" | "thread/list" | "thread/loaded/list" => {
                serde_json::json!({"result": {"data": [], "nextCursor": null}})
            }
            "collaborationMode/list" => serde_json::json!({"result": {"data": []}}),
            "configRequirements/read" => serde_json::json!({"result": {"requirements": null}}),
            "config/read" => {
                serde_json::json!({"error": {"code": -32601, "message": "unsupported"}})
            }
            method => panic!("unexpected local-daemon request: {method}"),
        };
        let mut response = response;
        response["id"] = serde_json::json!(request.id);
        socket
            .send(Message::Text(response.to_string().into()))
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn daemon_rotation_retires_pending_release_and_reopen_serializes_status()
-> color_eyre::Result<()> {
    use crate::app::reconnect::ReconnectPresentation;
    use crate::app::reconnect::reconnect;
    use tokio::io::AsyncBufReadExt;
    use tokio::io::AsyncWriteExt;

    let home = tempfile::tempdir()?;
    let (executable, socket) = isolated_wpp_menu_fixture(home.path())?;
    let stale = tokio::net::UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    drop(stale);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?;
    let daemon_home = home.path().to_path_buf();
    let daemon = tokio::spawn(async move {
        let mut peers = tokio::task::JoinSet::new();
        for _ in 0..2 {
            let (stream, _) = listener.accept().await?;
            peers.spawn(serve_wpp_test_daemon(stream, daemon_home.clone()));
        }
        while let Some(peer) = peers.join_next().await {
            peer??;
        }
        Ok::<_, color_eyre::Report>(())
    });
    let target = AppServerTarget::LocalDaemon {
        allow_embedded_fallback: false,
        endpoint,
    };
    let client = crate::app_server_connection::connect(&target).await?;
    let mut session = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        client,
        target.thread_params_mode(),
    );
    assert_eq!(session.server_codex_home(), home.path().to_str());
    let mut app = make_test_app().await;
    app.config.codex_home = AbsolutePathBuf::from_absolute_path(home.path())?;
    app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path(&executable)?);
    app.app_server_target = target.clone();
    let (chat, sender, mut events, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;

    app.open_wpp_menu(&session);
    let (request_id, result) = wait_wpp_finished(&mut events).await?;
    assert!(matches!(&result, Err(WppFailure::OrphanSocket(_))));
    app.finish_wpp_request(&session, request_id, result);
    let startup_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(socket.parent().unwrap().join("startup.lock"))?;
    startup_lock.try_lock()?;
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let action = match events.try_recv()? {
        AppEvent::WppAction(action @ WppAction::ReleaseSocket(_)) => action,
        other => panic!("unexpected menu event: {other:?}"),
    };
    app.handle_wpp_action(&session, action);
    let old_request_id = app.wpp_menu.pending.unwrap().0;
    let controller = Arc::clone(&app.wpp_menu.controller);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if controller.try_lock().is_err() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;

    app.begin_reconnect();
    app.reconnect.presentation = ReconnectPresentation::Overview;
    let connected = tokio::time::timeout(
        Duration::from_secs(10),
        reconnect(
            session.backend_id(),
            target,
            app.config.clone(),
            app.local_settings.clone(),
            None,
            None,
            session.thread_tool_transport(),
            ReconnectPresentation::Overview,
            session.history_pagination_for_reconnect(),
        ),
    )
    .await??;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.finish_reconnect(&mut tui, &mut session, &mut events, connected, "2.1.0")
        .await?;
    assert!(app.wpp_menu.pending.is_none());
    assert!(Arc::ptr_eq(&controller, &app.wpp_menu.controller));
    assert_eq!(app.wpp_menu.next_request_id, old_request_id);

    app.open_wpp_menu(&session);
    let new_request_id = app.wpp_menu.pending.unwrap().0;
    assert_ne!(new_request_id, old_request_id);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), wait_wpp_finished(&mut events))
            .await
            .is_err()
    );

    // Simulate a cooperating recovery while the original release waits on the lock.
    std::fs::remove_file(&socket)?;
    let listener = tokio::net::UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    let inode = std::fs::symlink_metadata(&socket)?.ino();
    let service = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(b"{\"type\":\"ready\"}\n").await.unwrap();
        let mut input = tokio::io::BufReader::new(stream);
        for _ in 0..2 {
            let mut line = String::new();
            input.read_line(&mut line).await.unwrap();
            assert_eq!(line, "{\"type\":\"control\",\"data\":\"Status\"}\n");
            input.get_mut().write_all(b"{\"type\":\"control\",\"data\":{\"Status\":{\"Ok\":{\"settings\":{\"enabled\":false,\"include_subagent_messages\":true},\"link\":\"Linked\",\"pairing\":\"Idle\",\"revision\":77}}}}\n").await.unwrap();
        }
        let mut extra = String::new();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), input.read_line(&mut extra))
                .await
                .is_err()
        );
    });
    drop(startup_lock);
    let (request_id, result) = wait_wpp_finished(&mut events).await?;
    assert_eq!(request_id, new_request_id);
    assert!(
        matches!(&result, Ok(WppOutcome::Subscribed(snapshot, _)) if snapshot.revision == 77 && snapshot.link == LinkState::Linked)
    );
    app.finish_wpp_request(&session, request_id, result);
    assert!(app.wpp_menu.pending.is_none());
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Vínculo: vinculado"));
    tokio::time::timeout(Duration::from_secs(5), service).await??;
    assert_eq!(std::fs::symlink_metadata(&socket)?.ino(), inode);
    session.shutdown().await?;
    drop(app);
    tokio::time::timeout(Duration::from_secs(5), daemon).await???;
    Ok(())
}
