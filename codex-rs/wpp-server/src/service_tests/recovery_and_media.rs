use super::*;
use crate::protocol::Attachment;
use crate::protocol::AttachmentKind;

#[tokio::test]
async fn doctor_rechecks_the_revision_and_keeps_the_broker_without_replaying_routes() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut menu = fixture.connect().await;
    let mut publisher = fixture.connect().await;
    let linked = fixture.initial_status(&mut menu, LinkState::Linked).await;
    assert_eq!(publisher.status().await, linked);
    publisher.publish(question("A", 0, "First?", &[])).await;
    let (first, _, _) = send_parts(fixture.job().await);
    fixture.sent(first, "old");

    menu.send(ClientMessage::Control(ControlRequest::Diagnose))
        .await;
    let probe = fixture.job().await;
    assert!(matches!(probe.work, BrowserWork::Probe));
    fixture.finish(probe.id, BrowserResult::Probe(LinkState::BrowserMissing));
    let ControlResponse::Status(Ok(missing)) = menu.control_reply().await else {
        panic!("expected a fresh diagnosis");
    };
    assert_eq!(missing.link, LinkState::BrowserMissing);
    assert_eq!(publisher.notice().await, missing);
    assert!(matches!(
        menu.control(ControlRequest::RestartBrowser {
            expected_revision: linked.revision
        })
        .await,
        ControlResponse::Status(Err(_))
    ));
    menu.send(ClientMessage::Control(ControlRequest::RestartBrowser {
        expected_revision: missing.revision,
    }))
    .await;
    let restart = fixture.job().await;
    assert!(matches!(
        restart.work,
        BrowserWork::Restart {
            expected: LinkState::BrowserMissing
        }
    ));
    assert_eq!(publisher.notice().await.link, LinkState::Checking);
    fixture.finish(restart.id, BrowserResult::Restart(Ok(LinkState::Linked)));
    let ControlResponse::Status(Ok(restored)) = menu.control_reply().await else {
        panic!("restart must return the observed status");
    };
    assert_eq!(restored.settings, linked.settings);
    assert_eq!(restored.link, LinkState::Linked);
    assert_eq!(publisher.notice().await, restored);
    fixture.quote("late", "old", "stale");
    publisher.publish(question("A", 0, "First?", &[])).await;
    publisher.publish(question("B", 0, "Fresh?", &[])).await;
    let (fresh, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("Fresh?"));
    fixture.sent(fresh, "new");
    fixture.quote("reply", "new", "live");
    assert_eq!(publisher.answer().await.thread_id, "B");
    drop((publisher, menu));
    fixture.stop().await;
}

fn media(id: &str, quoted: &str, kind: AttachmentKind, caption: &str) -> PageEvent {
    PageEvent::Quote(IncomingQuote {
        id: id.into(),
        quoted_id: quoted.into(),
        text: caption.into(),
        attachment_kind: Some(kind),
    })
}

fn downloaded(kind: AttachmentKind) -> BrowserResult {
    BrowserResult::Download(Ok(Attachment {
        kind,
        data_base64: "YWJj".into(),
        filename: None,
    }))
}

#[tokio::test]
async fn admitted_media_waits_for_the_exact_quote_and_the_previous_delivery() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut client = fixture.connect().await;
    fixture.initial_status(&mut client, LinkState::Linked).await;
    client.publish(question("A", 0, "Choose?", &["yes"])).await;
    let (sent, _, _) = send_parts(fixture.job().await);
    fixture.page(media("unknown", "elsewhere", AttachmentKind::Image, ""));
    fixture.page(media("photo", "out", AttachmentKind::Image, "1"));
    fixture.sent(sent, "out");
    fixture.page(media("photo", "out", AttachmentKind::Image, "1"));
    fixture.page(media("file", "out", AttachmentKind::Document, ""));
    let first = fixture.job().await;
    assert!(matches!(first.work, BrowserWork::Download { quote } if quote.id == "photo"));
    fixture.finish(first.id, downloaded(AttachmentKind::Image));
    let photo = client.answer().await;
    assert_eq!(photo.text, "1");
    assert_eq!(photo.question.unwrap().title, "Choose?");
    assert_eq!(photo.attachment.unwrap().decode().unwrap(), b"abc");
    fixture.quiet().await;

    client
        .send(ClientMessage::ReplyResult {
            whatsapp_id: photo.whatsapp_id,
            accepted: true,
        })
        .await;
    let next = fixture.job().await;
    assert!(matches!(next.work, BrowserWork::Download { quote } if quote.id == "file"));
    fixture.finish(next.id, downloaded(AttachmentKind::Document));
    let document = client.answer().await;
    assert_eq!(document.whatsapp_id, "file");
    assert!(document.text.is_empty());
    assert_eq!(document.attachment.unwrap().kind, AttachmentKind::Document);
    drop(client);
    fixture.stop().await;
}

#[tokio::test]
async fn attachments_do_not_bypass_admission_or_cross_a_forwarding_cut() {
    let mut fixture = BrokerFixture::new(enabled(), save_ok());
    let mut client = fixture.connect().await;
    fixture.initial_status(&mut client, LinkState::Linked).await;
    let mut blocked = text_message("blocked", TextKind::Update, "child");
    blocked.accepts_direct_input = false;
    client.publish(blocked).await;
    let (child, _, _) = send_parts(fixture.job().await);
    fixture.sent(child, "child");
    fixture.page(media(
        "blocked",
        "child",
        AttachmentKind::Image,
        "do not forward",
    ));
    let (refusal, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("could not deliver"));
    fixture.sent(refusal, "notice");

    client.publish(question("A", 0, "Upload?", &[])).await;
    let (sent, _, _) = send_parts(fixture.job().await);
    fixture.sent(sent, "out");
    fixture.page(media(
        "bad",
        "out",
        AttachmentKind::Image,
        "not a standalone answer",
    ));
    let fetch = fixture.job().await;
    fixture.finish(
        fetch.id,
        BrowserResult::Download(Err(anyhow::anyhow!("expired"))),
    );
    let (refusal, text, _) = send_parts(fixture.job().await);
    assert!(text.contains("could not deliver"));
    fixture.sent(refusal, "notice-2");
    fixture.page(media(
        "first",
        "out",
        AttachmentKind::Document,
        "do not forward",
    ));
    let download = fixture.job().await;
    fixture.page(media("second", "out", AttachmentKind::Image, "queued"));
    client.set(SettingChange::Enabled(false)).await.unwrap();
    client.set(SettingChange::Enabled(true)).await.unwrap();
    fixture.finish(download.id, downloaded(AttachmentKind::Document));
    fixture.quiet().await;
    client.quiet().await;
    drop(client);
    fixture.stop().await;
}
