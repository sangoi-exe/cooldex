use super::*;
use pretty_assertions::assert_eq;

pub(super) async fn assert_budget_recovery(test: &TestCodex) -> Result<()> {
    const FOLLOW_UP: &str = "continue in the resumed window";
    let path = test.codex.rollout_path().expect("persistent thread");
    test.codex.shutdown_and_wait().await?;
    let (items, _, errors) = codex_rollout::RolloutRecorder::load_rollout_items(&path).await?;
    assert_eq!(errors, 0);
    let (index, checkpoint) = items
        .iter()
        .enumerate()
        .find_map(|(index, item)| match item {
            RolloutItem::Compacted(checkpoint) => Some((index, checkpoint)),
            _ => None,
        })
        .expect("budget checkpoint");
    let original_id = |expected: &str| {
        items[..index]
            .iter()
            .find_map(|item| {
                let RolloutItem::ResponseItem(envelope) = item else {
                    return None;
                };
                let ResponseItem::Message { role, content, .. } = &envelope.item else {
                    return None;
                };
                if role == "user"
                    && content.iter().any(
                        |part| matches!(part, ContentItem::InputText { text } if text == expected),
                    )
                {
                    return envelope.item.id();
                }
                None
            })
            .expect("original recorded steer")
    };
    let photo = original_id(CAPTION);
    let text = original_id(TEXT);
    assert_ne!(photo, text);
    let marker = checkpoint
        .post_compact_recovery
        .as_ref()
        .expect("recovery marker");
    assert_eq!(marker.first_live_item_id.as_ref(), Some(photo));
    let replacement = checkpoint
        .replacement_history
        .as_ref()
        .expect("installed history");
    assert!(
        replacement
            .iter()
            .any(|entry| entry.item.id() == Some(photo))
    );
    assert_eq!(
        replacement.last().and_then(|entry| entry.item.id()),
        Some(text)
    );
    assert_eq!(marker.boundary_item_id, text.as_str());
    let mut proofs = items.iter().filter_map(|item| match item {
        RolloutItem::PostCompactRecoveryApplied(proof) => Some(proof),
        _ => None,
    });
    let proof = proofs.next().expect("application proof");
    assert!(proofs.next().is_none());
    assert_eq!(
        Some(&proof.compaction_window_id),
        checkpoint.window_id.as_ref()
    );
    assert_eq!(proof.boundary_item_id, marker.boundary_item_id);

    let server = start_mock_server().await;
    let requests = mount_sse_once(&server, sse_completed("resumed")).await;
    let resumed = attachment_test()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config
                .features
                .enable(Feature::TokenBudget)
                .expect("budget rollover");
            config.token_budget = None;
            config.model_provider.name = "Local compaction test".into();
        })
        .resume(&server, test.home.clone(), path)
        .await?;
    resumed.submit_text_turn(FOLLOW_UP).await?;
    resumed.codex.shutdown_and_wait().await?;
    let request = requests.single_request();
    assert!(!request.body_contains_text("<post_compact_recovery>"));
    assert_photo_after_note(&request, [CAPTION, TEXT, FOLLOW_UP])?;
    Ok(())
}
