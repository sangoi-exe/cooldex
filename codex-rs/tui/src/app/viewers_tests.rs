use super::*;
use crate::app::test_support::attach_thread;
use crate::app::test_support::make_test_app;
use crate::chatwidget::tests::helpers::render_bottom_popup;
use crate::chatwidget::tests::make_chatwidget_manual_with_sender;
use codex_protocol::computer_use::DesktopViewer;
use codex_protocol::computer_use::SessionViewer;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;

const ROOT: &str = "http://127.0.0.1:41001/0123456789abcdef0123456789abcdef/";
const CHILD: &str = "http://127.0.0.1:41002/fedcba9876543210fedcba9876543210/";

fn row(agent: &str, display: &str, url: &str) -> SessionViewer {
    SessionViewer {
        thread_id: ThreadId::new(),
        agent: agent.into(),
        desktop: DesktopViewer {
            desktop_id: uuid::Uuid::new_v4().to_string(),
            display: display.into(),
            url: url.into(),
            connected: false,
            human_control: false,
        },
    }
}

fn response(data: &SessionViewers) -> McpResourceReadResponse {
    McpResourceReadResponse {
        origin_call_id: None,
        contents: vec![McpResourceContent::Text {
            uri: SESSION_VIEWERS_URI.into(),
            mime_type: Some("application/json".into()),
            text: serde_json::to_string(data).unwrap(),
            meta: None,
        }],
    }
}

#[tokio::test]
async fn viewer_picker_shows_live_states_and_filters_unsafe_links() {
    let (mut chat, _, mut rx, _) = make_chatwidget_manual_with_sender().await;
    let request = ViewerRequest {
        id: uuid::Uuid::new_v4(),
        backend: BackendId::new(),
        anchor: ThreadId::new(),
    };
    let mut first = row("Principal", ":90", ROOT);
    first.desktop.connected = true;
    let mut second = row("Ana", ":91", CHILD);
    second.desktop.connected = true;
    second.desktop.human_control = true;
    let data = SessionViewers {
        viewers: vec![first, second, row("Inválido", ":92", &format!("{CHILD}?x"))],
        unavailable: 0,
    };
    let data = decode(response(&data)).unwrap();
    let event = AppEvent::Viewers(ViewerEvent::Loaded(request, None, Some(data.clone())));
    assert!(!format!("{event:?}").contains("127.0.0.1"));
    chat.show_selection_view(results(request, Some(data), None));
    let popup = render_bottom_popup(&chat, 150);
    for label in [
        "Consulta incompleta",
        ":90",
        "Principal",
        "somente leitura",
        ":91",
        "Ana",
        "controle humano",
        ROOT,
        CHILD,
        "Atualizar",
    ] {
        assert!(popup.contains(label), "missing {label}: {popup}");
    }
    assert!(!popup.contains("Inválido"));
    chat.handle_key_event(KeyCode::Down.into());
    chat.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv(),
        Ok(AppEvent::Viewers(ViewerEvent::Read(_, None)))
    ));

    chat.replace_selection_view_if_present(
        VIEW_ID,
        results(request, Some(SessionViewers::default()), None),
    );
    assert!(render_bottom_popup(&chat, 100).contains("Nenhum desktop ativo"));
    chat.replace_selection_view_if_present(VIEW_ID, results(request, None, None));
    assert!(render_bottom_popup(&chat, 100).contains(UNAVAILABLE));
}

#[tokio::test]
async fn viewer_changed_list_does_not_open_the_replacement_on_held_enter() {
    let (mut chat, _, mut rx, _) = make_chatwidget_manual_with_sender().await;
    let request = ViewerRequest {
        id: uuid::Uuid::new_v4(),
        backend: BackendId::new(),
        anchor: ThreadId::new(),
    };
    let replacement = row("/root/observer", ":91", CHILD);
    let data = SessionViewers {
        viewers: vec![replacement.clone()],
        unavailable: 0,
    };
    chat.show_selection_view(results(request, Some(data), Some(CHANGED)));
    chat.handle_key_event(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(AppEvent::Viewers(ViewerEvent::Read(_, None)))
    ));
    chat.handle_key_event(KeyCode::Down.into());
    chat.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv(),
        Ok(AppEvent::Viewers(ViewerEvent::Read(_, Some(selected))))
            if selected.owner == replacement.thread_id
                && selected.desktop_id == replacement.desktop.desktop_id
    ));
}

#[tokio::test]
async fn viewer_long_owner_keeps_both_control_states_visible() {
    let (mut chat, _, _, _) = make_chatwidget_manual_with_sender().await;
    let request = ViewerRequest {
        id: uuid::Uuid::new_v4(),
        backend: BackendId::new(),
        anchor: ThreadId::new(),
    };
    let owner = format!("/root/{}", "a".repeat(110));
    let mut observer = row(&owner, ":90", ROOT);
    observer.desktop.connected = true;
    let mut controlled = row(&format!("{owner}_2"), ":91", CHILD);
    controlled.desktop.connected = true;
    controlled.desktop.human_control = true;
    let data = SessionViewers {
        viewers: vec![observer, controlled],
        unavailable: 0,
    };
    chat.show_selection_view(results(request, Some(data), None));
    let popup = render_bottom_popup(&chat, 190);
    for label in ["somente leitura", "controle humano", &owner, ROOT, CHILD] {
        assert!(popup.contains(label), "missing {label}: {popup}");
    }
}

#[tokio::test]
async fn viewer_selection_rereads_owner_and_generation_before_opening() -> color_eyre::Result<()> {
    let mut app = make_test_app().await;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let (chat, sender, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_event_tx = sender;
    let root = row("Principal", ":90", ROOT);
    let child = row("Ana", ":91", CHILD);
    let anchor = root.thread_id;
    attach_thread(&mut app, anchor);
    app.ensure_thread_channel(anchor).backend_id = Some(BackendId::new());
    app.active_thread_id = Some(anchor);
    assert_eq!(app.viewer_anchor(&server), None);
    app.ensure_thread_channel(anchor).backend_id = Some(server.backend_id());
    assert_eq!(app.viewer_anchor(&server), Some(anchor));
    while rx.try_recv().is_ok() {}
    let request = ViewerRequest {
        id: uuid::Uuid::new_v4(),
        backend: server.backend_id(),
        anchor,
    };
    app.viewer_request = Some(request);
    let data = SessionViewers {
        viewers: vec![root, child.clone()],
        unavailable: 0,
    };
    app.chat_widget
        .show_selection_view(results(request, Some(data.clone()), None));
    app.chat_widget.handle_key_event(KeyCode::Down.into());
    app.chat_widget.handle_key_event(KeyCode::Down.into());
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let AppEvent::Viewers(event @ ViewerEvent::Read(_, Some(_))) = rx.try_recv()? else {
        panic!("expected a fresh read for the selected desktop");
    };
    app.handle_viewer_event(&mut server, event, |_| panic!("opened before a reply"));
    let loading = render_bottom_popup(&app.chat_widget, 100);
    assert!(loading.contains("Consultando desktops"));
    assert!(!loading.contains("no matches"), "{loading}");
    let pending = app.viewer_request.unwrap();
    assert_ne!(pending, request);
    // The fixture has no registered server thread. Keep the selected identity from the actual
    // read completion and supply controlled live rows in place of the unavailable response.
    let Some(AppEvent::Viewers(ViewerEvent::Loaded(id, Some(selection), _))) =
        tokio::time::timeout(Duration::from_secs(5), rx.recv()).await?
    else {
        panic!("expected the read completion");
    };
    assert_eq!(id, pending);
    assert_eq!(selection.owner, child.thread_id);
    let mut stale = SessionViewers::default();
    assert!(fresh_link(&stale, &selection).is_none());
    stale.viewers.push(child);
    stale.viewers[0].desktop.connected = true;
    assert!(fresh_link(&stale, &selection).is_none());
    stale.viewers[0].desktop.connected = false;
    stale.viewers[0].desktop.desktop_id = "replacement".into();
    assert!(fresh_link(&stale, &selection).is_none());
    stale.viewers[0].desktop.desktop_id = selection.desktop_id.clone();
    stale.viewers[0].thread_id = ThreadId::new();
    assert!(fresh_link(&stale, &selection).is_none());
    let (tx, opened) = tokio::sync::oneshot::channel();
    app.handle_viewer_event(
        &mut server,
        ViewerEvent::Loaded(pending, Some(selection), Some(data)),
        move |url| tx.send(url.to_owned()).is_ok(),
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), opened).await??,
        CHILD
    );
    Ok(())
}

#[test]
fn viewer_links_require_the_exact_generated_loopback_shape() {
    assert!(valid_link(ROOT));
    for invalid in [
        ROOT.replace("127.0.0.1", "localhost"),
        ROOT.replace("41001", "0"),
        ROOT.replace("41001", "65536"),
        ROOT.replace("41001", "+41001"),
        ROOT.replace("abcdef", "ABCDEF"),
        ROOT.replace("abcdef", "abc"),
        format!("{ROOT}#fragment"),
    ] {
        assert!(!valid_link(&invalid));
    }
}
