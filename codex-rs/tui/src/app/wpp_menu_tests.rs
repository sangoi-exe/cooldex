use super::*;
use crate::app::test_support::make_test_app;
use crate::chatwidget::tests::helpers::render_bottom_popup;
use crate::chatwidget::tests::make_chatwidget_manual_with_sender;
use codex_wpp_server::ChannelSettings;
use crossterm::event::KeyCode;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

fn status(link: LinkState) -> ChannelStatus {
    ChannelStatus {
        settings: ChannelSettings {
            enabled: true,
            include_subagent_messages: false,
        },
        link,
        revision: 7,
    }
}

#[tokio::test]
async fn embedded_menu_first_and_stale_logout_never_starts_control() -> color_eyre::Result<()> {
    let mut app = make_test_app().await;
    let server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (chat, sender, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;
    app.daemon_cli_executable = Some(AbsolutePathBuf::from_absolute_path("/not-a-real-codex")?);
    app.open_wpp_menu(&server);
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Aguarde"));
    let (request_id, result) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(AppEvent::WppFinished { request_id, result }) = rx.recv().await {
                break (request_id, result);
            }
        }
    })
    .await?;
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
    app.finish_wpp_request(
        &server,
        42,
        Ok(WppOutcome {
            status: linked,
            pairing_opened: false,
        }),
    );
    assert!(app.wpp_menu.status.is_none());
    assert!(render_bottom_popup(&app.chat_widget, 100).contains("Não foi possível confirmar"));
    Ok(())
}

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
        wpp_target_home(&AppServerTarget::Embedded, true, None),
        Some(None)
    );
    assert_eq!(
        wpp_target_home(&AppServerTarget::Embedded, false, None),
        None
    );
    for target in [&daemon, &AppServerTarget::InstanceChild] {
        assert_eq!(
            wpp_target_home(target, false, Some("/home/example")),
            Some(Some(PathBuf::from("/home/example")))
        );
        assert_eq!(wpp_target_home(target, false, None), None);
        assert_eq!(wpp_target_home(target, true, Some("/home/example")), None);
    }
    assert_eq!(wpp_target_home(&remote, false, Some("/home/example")), None);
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

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Status,
    Set(SettingChange),
    Pair(u64),
    Logout(u64),
}

struct FakeControl {
    status: ChannelStatus,
    pair: std::result::Result<String, ()>,
    fail_logout: bool,
    calls: Vec<Call>,
}

impl WppControl for FakeControl {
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

    async fn pair(&mut self, revision: u64) -> std::result::Result<String, ()> {
        self.calls.push(Call::Pair(revision));
        self.pair.clone()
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
    assert!(!result.status.settings.enabled);
    let result = execute_wpp_request(
        &mut control,
        WppRequest::Set(SettingChange::IncludeSubagentMessages(true)),
        unexpected_open,
    )
    .await
    .unwrap();
    assert!(result.status.settings.include_subagent_messages);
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
    control.pair = Ok("http://127.0.0.1:4321/pair/00000000-0000-4000-8000-000000000000".into());
    let result = execute_wpp_request(&mut control, WppRequest::Pair(7), |_| async { false }).await;
    assert!(matches!(result, Err(WppFailure::BrowserUnavailable)));
    assert_eq!(control.calls, vec![Call::Pair(7)]);
    assert!(!failure_message(WppFailure::BrowserUnavailable).contains("127.0.0.1"));
}

#[tokio::test]
async fn explicit_pair_opens_one_valid_loopback_link_and_refreshes_status() {
    let mut control = fake();
    control.pair = Ok("http://127.0.0.1:4321/pair/00000000-0000-4000-8000-000000000000".into());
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
    assert!(result.pairing_opened);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(control.calls, vec![Call::Pair(7), Call::Status]);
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
