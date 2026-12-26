use super::*;
use crate::app::test_support::make_test_app;
use crate::chatwidget::tests::helpers::render_bottom_popup;
use crate::chatwidget::tests::make_chatwidget_manual_with_sender;
use codex_wpp_server::ChannelSettings;
use crossterm::event::KeyCode;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

fn status(link: LinkState) -> ChannelStatus {
    ChannelStatus {
        settings: ChannelSettings {
            enabled: true,
            include_subagent_messages: false,
        },
        link,
        pairing: PairingStatus::Idle,
        revision: 7,
    }
}

async fn wait_wpp_finished(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
) -> color_eyre::Result<(u64, std::result::Result<WppOutcome, WppFailure>)> {
    Ok(tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Some(AppEvent::WppFinished { request_id, result }) => break (request_id, result),
                Some(_) => {}
                None => panic!("app event channel closed before WPP completion"),
            }
        }
    })
    .await?)
}

#[tokio::test]
async fn embedded_menu_first_and_stale_logout_never_starts_control() -> color_eyre::Result<()> {
    let mut app = make_test_app().await;
    let server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (chat, sender, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;
    app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path("/not-a-real-codex")?);
    app.app_server_target = AppServerTarget::LocalDaemon {
        allow_embedded_fallback: true,
        endpoint: crate::RemoteAppServerEndpoint::UnixSocket {
            socket_path: AbsolutePathBuf::from_absolute_path("/not-a-real-socket")?,
        },
    };
    app.open_wpp_menu(&server);
    assert!(app.wpp_menu.pending.is_none());
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Não foi possível confirmar"));
    app.app_server_target = AppServerTarget::Embedded;
    app.open_wpp_menu(&server);
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Aguarde"));
    let (request_id, result) = wait_wpp_finished(&mut rx).await?;
    assert!(matches!(&result, Err(WppFailure::Unconfigured)));
    app.finish_wpp_request(&server, request_id, result);
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("não configurado"));

    let linked = status(LinkState::Linked);
    app.wpp_menu.status = Some(linked);
    app.replace_wpp_menu(Some(linked), None);
    app.handle_wpp_action(&server, WppAction::Logout(linked.revision - 1));
    assert!(app.wpp_menu.pending.is_none());
    assert!(app.wpp_menu.controller.try_lock().unwrap().is_none());
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("mudou"));

    app.wpp_menu.pending = Some((42, crate::backend_id::BackendId::new()));
    app.finish_wpp_request(&server, 42, Ok(WppOutcome::Status(linked)));
    assert!(app.wpp_menu.status.is_none());
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Não foi possível confirmar"));
    Ok(())
}

fn isolated_wpp_menu_fixture(home: &Path) -> color_eyre::Result<(PathBuf, PathBuf)> {
    let executable = home.join("test-codex");
    let whatsapp = home.join("whatsapp");
    let runtime = whatsapp.join("runtime");
    let lane = runtime.join("source");
    for directory in [&whatsapp, &runtime, &lane] {
        std::fs::create_dir(directory)?;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::write(
        home.join("config.toml"),
        "[whatsapp]\ntarget_number = \"15551234567\"\nchromium_path = \"/missing-chromium\"\n",
    )?;
    Ok((executable, lane.join("service.sock")))
}

#[tokio::test]
async fn orphan_menu_waits_for_selection_then_starts_and_displays_real_status()
-> color_eyre::Result<()> {
    let home = tempfile::tempdir()?;
    let (executable, socket) = isolated_wpp_menu_fixture(home.path())?;
    std::fs::write(
        &executable,
        r##"#!/usr/bin/env python3
import json, os, socket, sys
from pathlib import Path
assert sys.argv[1:] == ['wpp-server']
home = Path(os.environ['CODEX_HOME'])
with (home / 'starts').open('a') as log:
    print('start', file=log)
with socket.socket(socket.AF_UNIX) as listener:
    listener.bind(str(home / 'whatsapp/runtime/source/service.sock'))
    os.chmod(home / 'whatsapp/runtime/source/service.sock', 0o600)
    listener.listen(1)
    connection, _ = listener.accept()
    with connection:
        connection.sendall(b'{"type":"ready"}\n')
        with connection.makefile('rb') as incoming:
            for line in incoming:
                with (home / 'requests').open('ab') as log:
                    log.write(line)
                assert json.loads(line) == {'type': 'control', 'data': 'Status'}
                connection.sendall(b'{"type":"control","data":{"Status":{"Ok":{"settings":{"enabled":false,"include_subagent_messages":true},"link":"Linked","pairing":"Idle","revision":91}}}}\n')
(home / 'stopped').touch()
"##,
    )?;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))?;
    let stale = tokio::net::UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    drop(stale);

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
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Socket órfão detectado"));
    assert!(popup.contains("Doctor"));
    assert!(!popup.contains("Liberar socket e reconectar"));
    enter_orphan_doctor(&mut app, &server, &mut rx)?;
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let AppEvent::WppAction(action @ WppAction::Back(_)) = rx.try_recv()? else {
        panic!("default selection must cancel recovery");
    };
    app.handle_wpp_action(&server, action);
    assert!(app.wpp_menu.pending.is_none());
    assert!(socket.exists());
    assert!(!home.path().join("starts").exists());
    assert!(rx.try_recv().is_err());

    let action = confirm_orphan(&mut app, &server, &mut rx)?;
    app.handle_wpp_action(&server, action);
    let (request_id, result) = wait_wpp_finished(&mut rx).await?;
    let outcome = result.expect("explicit recovery reaches the isolated service");
    let WppOutcome::Subscribed(snapshot, _) = &outcome else {
        panic!("expected a status subscription")
    };
    assert_eq!(snapshot.link, LinkState::Linked);
    assert_eq!(snapshot.revision, 91);
    assert!(!snapshot.settings.enabled);
    assert!(snapshot.settings.include_subagent_messages);
    app.finish_wpp_request(&server, request_id, Ok(outcome));
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Vínculo: vinculado"));
    assert!(popup.contains("Canal: Desligado"));
    assert!(popup.contains("Incluir subagentes: Sim"));
    assert_eq!(
        std::fs::read_to_string(home.path().join("starts"))?,
        "start\n"
    );
    drop(app);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !home.path().join("stopped").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert_eq!(
        std::fs::read_to_string(home.path().join("requests"))?
            .lines()
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn reopening_menu_detects_orphan_after_cached_controller_status_fails()
-> color_eyre::Result<()> {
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
        let mut line = String::new();
        input.read_line(&mut line).await.unwrap();
        assert_eq!(line, "{\"type\":\"control\",\"data\":\"Status\"}\n");
        input.get_mut().write_all(b"{\"type\":\"control\",\"data\":{\"Status\":{\"Ok\":{\"settings\":{\"enabled\":true,\"include_subagent_messages\":false},\"link\":\"Linked\",\"pairing\":\"Idle\",\"revision\":4}}}}\n").await.unwrap();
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
    service.await?;

    app.open_wpp_menu(&server);
    let (request_id, result) = wait_wpp_finished(&mut rx).await?;
    assert!(matches!(&result, Err(WppFailure::OrphanSocket(_))));
    app.finish_wpp_request(&server, request_id, result);
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Socket órfão detectado"));
    assert!(socket.exists());
    assert!(app.wpp_menu.controller.lock().await.is_none());
    Ok(())
}

#[path = "wpp_menu_recovery_lifecycle_tests.rs"]
mod recovery_lifecycle;

#[path = "wpp_menu_live_tests.rs"]
mod live_menu;

#[path = "wpp_menu_doctor_tests.rs"]
mod doctor_tests;
use doctor_tests::confirm_orphan;
use doctor_tests::enter_orphan_doctor;

#[tokio::test]
async fn menu_exposes_link_state_and_desired_global_settings_without_opening_a_browser() {
    let (mut chat, _, mut rx, _) = make_chatwidget_manual_with_sender().await;
    chat.show_selection_view(wpp_menu_params(Some(status(LinkState::Unlinked)), None));
    let popup = render_bottom_popup(&chat, 100);
    assert!(popup.contains("não vinculado"));
    assert!(popup.contains("Vincular"));
    assert!(popup.contains("Canal: Ligado"));
    assert!(popup.contains("Incluir subagentes: Não"));
    assert!(rx.try_recv().is_err());
    chat.handle_key_event(KeyCode::Down.into());
    chat.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv(),
        Ok(AppEvent::WppAction(WppAction::SetEnabled(false)))
    ));
    chat.handle_key_event(KeyCode::Down.into());
    chat.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv(),
        Ok(AppEvent::WppAction(WppAction::SetSubagents(true)))
    ));
    assert!(rx.try_recv().is_err());

    for (state, label) in [
        (LinkState::Checking, "verificando"),
        (LinkState::Unavailable, "indisponível"),
        (LinkState::Linked, "vinculado"),
    ] {
        chat.show_selection_view(wpp_menu_params(Some(status(state)), None));
        assert!(render_bottom_popup(&chat, 100).contains(label));
    }
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn pairing_and_logout_require_explicit_actions_and_confirmation_defaults_to_cancel() {
    let (mut chat, _, mut rx, _) = make_chatwidget_manual_with_sender().await;
    chat.show_selection_view(wpp_menu_params(Some(status(LinkState::Unlinked)), None));
    chat.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv(),
        Ok(AppEvent::WppAction(WppAction::Pair(7)))
    ));
    assert!(rx.try_recv().is_err());

    chat.show_selection_view(wpp_menu_params(Some(status(LinkState::Linked)), None));
    chat.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv(),
        Ok(AppEvent::WppAction(WppAction::ConfirmLogout(7)))
    ));
    chat.show_selection_view(logout_confirmation(7));
    chat.handle_key_event(KeyCode::Enter.into());
    assert!(rx.try_recv().is_err());
    chat.show_selection_view(logout_confirmation(7));
    chat.handle_key_event(KeyCode::Down.into());
    chat.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv(),
        Ok(AppEvent::WppAction(WppAction::Logout(7)))
    ));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn local_target_binding_requires_real_backend_and_same_canonical_home() {
    use AppServerConnectionKind::InProcess;
    use AppServerConnectionKind::InstanceChild;
    use AppServerConnectionKind::Remote;

    let daemon = AppServerTarget::LocalDaemon {
        allow_embedded_fallback: false,
        endpoint: crate::RemoteAppServerEndpoint::UnixSocket {
            socket_path: AbsolutePathBuf::relative_to_current_dir("socket").unwrap(),
        },
    };
    let remote = AppServerTarget::Remote {
        endpoint: crate::RemoteAppServerEndpoint::UnixSocket {
            socket_path: AbsolutePathBuf::relative_to_current_dir("other-socket").unwrap(),
        },
    };
    assert_eq!(
        wpp_target_home(&AppServerTarget::Embedded, Some(InProcess), None),
        Some(None)
    );
    assert_eq!(
        wpp_target_home(&AppServerTarget::Embedded, None, None),
        None
    );
    for (target, connection) in [
        (&daemon, Remote),
        (&AppServerTarget::InstanceChild, InstanceChild),
    ] {
        assert_eq!(
            wpp_target_home(target, Some(connection), Some("/home/example")),
            Some(Some(PathBuf::from("/home/example")))
        );
        assert_eq!(wpp_target_home(target, Some(connection), None), None);
        assert_eq!(
            wpp_target_home(target, Some(connection), Some("relative")),
            None
        );
        assert_eq!(
            wpp_target_home(target, Some(InProcess), Some("/home/example")),
            None
        );
    }
    assert_eq!(
        wpp_target_home(&daemon, Some(InstanceChild), Some("/home/example")),
        None
    );
    assert_eq!(
        wpp_target_home(
            &AppServerTarget::InstanceChild,
            Some(Remote),
            Some("/home/example")
        ),
        None
    );
    assert_eq!(
        wpp_target_home(&remote, Some(Remote), Some("/home/example")),
        None
    );
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let other = root.path().join("other");
    let link = root.path().join("link");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&other).unwrap();
    std::os::unix::fs::symlink(&home, &link).unwrap();
    assert!(same_home(&home, &link).await);
    assert!(!same_home(&home, &other).await);
    assert!(!same_home(&home, &root.path().join("missing")).await);
}

pub(crate) async fn assert_private_child_menu_reaches_broker(
    server: &AppServerSession,
    home: &Path,
) -> color_eyre::Result<()> {
    let mut app = make_test_app().await;
    let (chat, sender, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;
    let executable = home.join("wpp-test-codex");
    app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path(&executable)?);
    app.app_server_target = AppServerTarget::InstanceChild;
    assert_eq!(
        server.connection_kind(),
        Some(AppServerConnectionKind::InstanceChild)
    );
    assert!(
        same_home(
            home,
            Path::new(server.server_codex_home().expect("child home"))
        )
        .await
    );

    let other_home = home.join("other-home");
    std::fs::create_dir(&other_home)?;
    app.config.codex_home = AbsolutePathBuf::from_absolute_path(&other_home)?;
    app.open_wpp_menu(server);
    assert!(app.wpp_menu.pending.is_some());
    let (request_id, result) = wait_wpp_finished(&mut rx).await?;
    assert!(matches!(&result, Err(WppFailure::LocalIdentity)));
    app.finish_wpp_request(server, request_id, result);
    assert!(app.wpp_menu.controller.lock().await.is_none());
    assert!(!other_home.join("whatsapp").exists());

    app.config.codex_home = AbsolutePathBuf::from_absolute_path(home)?;
    // The production broker uses unavailable Chromium and distinct settings so the menu must display its response, not just pass a target predicate.
    let broker_home = home.to_path_buf();
    let broker = tokio::spawn(async move {
        let missing_chromium = broker_home.join("missing-chromium");
        codex_wpp_server::serve(
            &executable,
            &broker_home,
            &missing_chromium,
            "15551234567",
            ChannelSettings {
                enabled: false,
                include_subagent_messages: true,
            },
            Arc::new(|_| Box::pin(async { Ok(()) })),
        )
        .await
    });
    let socket = home.join("whatsapp/runtime/source/service.sock");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !socket.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;

    app.open_wpp_menu(server);
    assert!(app.wpp_menu.pending.is_some());
    let (request_id, result) = wait_wpp_finished(&mut rx).await?;
    let outcome = result.expect("matching-home child should reach the production broker");
    let WppOutcome::Subscribed(snapshot, _) = &outcome else {
        panic!("expected a status subscription")
    };
    assert_eq!(snapshot.link, LinkState::Unavailable);
    assert!(!snapshot.settings.enabled);
    assert!(snapshot.settings.include_subagent_messages);
    app.finish_wpp_request(server, request_id, Ok(outcome));
    let popup = render_bottom_popup(&app.chat_widget, 100);
    assert!(popup.contains("Canal: Desligado"));
    assert!(popup.contains("Incluir subagentes: Sim"));

    drop(app);
    tokio::time::timeout(Duration::from_secs(5), broker)
        .await??
        .map_err(|error| color_eyre::eyre::eyre!("{error:#}"))?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Diagnose,
    RestartBrowser(u64),
    Status,
    Set(SettingChange),
    Pair(u64),
    Logout(u64),
}

struct FakeControl {
    stall_diagnosis: bool,
    status: ChannelStatus,
    pair: std::result::Result<PairingPage, ()>,
    fail_logout: bool,
    calls: Vec<Call>,
}

impl WppControl for FakeControl {
    async fn diagnose(&mut self) -> std::result::Result<ChannelStatus, ()> {
        self.calls.push(Call::Diagnose);
        if self.stall_diagnosis {
            return std::future::pending().await;
        }
        Ok(self.status)
    }

    async fn restart_browser(&mut self, revision: u64) -> std::result::Result<ChannelStatus, ()> {
        self.calls.push(Call::RestartBrowser(revision));
        (revision == self.status.revision)
            .then_some(self.status)
            .ok_or(())
    }

    fn subscribe(&self) -> watch::Receiver<Option<ChannelStatus>> {
        watch::channel(None).1
    }

    async fn status(&mut self) -> std::result::Result<ChannelStatus, ()> {
        self.calls.push(Call::Status);
        Ok(self.status)
    }

    async fn set(&mut self, change: SettingChange) -> std::result::Result<ChannelStatus, ()> {
        self.calls.push(Call::Set(change));
        match change {
            SettingChange::Enabled(value) => self.status.settings.enabled = value,
            SettingChange::IncludeSubagentMessages(value) => {
                self.status.settings.include_subagent_messages = value
            }
        }
        Ok(self.status)
    }

    async fn pair(&mut self, revision: u64) -> std::result::Result<PairingPage, ()> {
        self.calls.push(Call::Pair(revision));
        std::mem::replace(&mut self.pair, Err(()))
    }

    async fn logout(&mut self, revision: u64) -> std::result::Result<ChannelStatus, ()> {
        self.calls.push(Call::Logout(revision));
        if self.fail_logout {
            Err(())
        } else {
            Ok(self.status)
        }
    }
}

fn fake() -> FakeControl {
    FakeControl {
        stall_diagnosis: false,
        status: status(LinkState::Unlinked),
        pair: Err(()),
        fail_logout: false,
        calls: Vec::new(),
    }
}

async fn unexpected_open(_url: String) -> bool {
    panic!("unexpected browser open")
}

#[tokio::test]
async fn control_dispatch_passes_desired_values_and_never_opens_on_status_or_settings() {
    let mut control = fake();
    execute_wpp_request(&mut control, WppRequest::Status, unexpected_open)
        .await
        .unwrap();
    let result = execute_wpp_request(
        &mut control,
        WppRequest::Set(SettingChange::Enabled(false)),
        unexpected_open,
    )
    .await
    .unwrap();
    assert!(matches!(result, WppOutcome::Status(snapshot) if !snapshot.settings.enabled));
    let result = execute_wpp_request(
        &mut control,
        WppRequest::Set(SettingChange::IncludeSubagentMessages(true)),
        unexpected_open,
    )
    .await
    .unwrap();
    assert!(
        matches!(result, WppOutcome::Status(snapshot) if snapshot.settings.include_subagent_messages)
    );
    assert_eq!(
        control.calls,
        vec![
            Call::Status,
            Call::Set(SettingChange::Enabled(false)),
            Call::Set(SettingChange::IncludeSubagentMessages(true))
        ]
    );
}

#[tokio::test]
async fn pairing_and_logout_failures_are_not_retried_and_never_open_on_stale_pair() {
    let mut control = fake();
    control.fail_logout = true;
    let count = Arc::new(AtomicUsize::new(0));
    let opened = Arc::clone(&count);
    let result = execute_wpp_request(&mut control, WppRequest::Pair(7), move |_| async move {
        opened.fetch_add(1, Ordering::SeqCst);
        true
    })
    .await;
    assert!(matches!(result, Err(WppFailure::ActionUncertain)));
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let result = execute_wpp_request(&mut control, WppRequest::Logout(7), unexpected_open).await;
    assert!(matches!(result, Err(WppFailure::ActionUncertain)));
    assert_eq!(control.calls, vec![Call::Pair(7), Call::Logout(7)]);
}

#[tokio::test]
async fn browser_failure_is_generic_and_does_not_retry_or_poll_status() {
    let mut control = fake();
    control.pair = Ok(PairingPage {
        url: "http://127.0.0.1:4321/pair/00000000-0000-4000-8000-000000000000".into(),
        started: Some(11),
    });
    let result = execute_wpp_request(&mut control, WppRequest::Pair(7), |_| async { false }).await;
    assert!(!format!("{result:?}").contains("127.0.0.1"));
    assert!(matches!(
        result,
        Ok(WppOutcome::Pairing {
            started: Some(11),
            revision: 7,
            opened: false
        })
    ));
    assert_eq!(control.calls, vec![Call::Pair(7)]);
}

#[tokio::test]
async fn explicit_pair_opens_one_valid_loopback_link_without_polling() {
    let mut control = fake();
    control.pair = Ok(PairingPage {
        url: "http://127.0.0.1:4321/pair/00000000-0000-4000-8000-000000000000".into(),
        started: Some(11),
    });
    let count = Arc::new(AtomicUsize::new(0));
    let opened = Arc::clone(&count);
    let result = execute_wpp_request(&mut control, WppRequest::Pair(7), move |url| async move {
        open_pairing_link(&url, |_| {
            opened.fetch_add(1, Ordering::SeqCst);
            true
        })
    })
    .await
    .unwrap();
    assert!(matches!(
        result,
        WppOutcome::Pairing {
            started: Some(11),
            opened: true,
            ..
        }
    ));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(control.calls, vec![Call::Pair(7)]);
}

#[test]
fn invalid_pairing_urls_are_never_sent_to_the_opener() {
    let opened = AtomicUsize::new(0);
    for url in [
        "https://127.0.0.1:4321/pair/00000000-0000-4000-8000-000000000000",
        "http://localhost:4321/pair/00000000-0000-4000-8000-000000000000",
        "http://127.0.0.1:4321/pair/not-a-token",
        "http://127.0.0.1:4321/pair/00000000-0000-4000-8000-000000000000?x=y",
    ] {
        assert!(!open_pairing_link(url, |_| {
            opened.fetch_add(1, Ordering::SeqCst);
            true
        }));
    }
    assert_eq!(opened.load(Ordering::SeqCst), 0);
}
