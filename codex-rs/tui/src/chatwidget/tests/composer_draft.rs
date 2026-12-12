use super::*;

#[tokio::test]
async fn composer_draft_footer_snapshot() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(Some("gpt-5")).await;
    chat.set_token_info(Some(make_token_info(
        /*total_tokens*/ 50_000, /*context_window*/ 100_000,
    )));
    chat.bottom_pane
        .set_composer_text("make a plan".to_string(), Vec::new(), Vec::new());
    chat.pre_draw_tick();

    assert_chatwidget_snapshot!(
        "composer_draft_footer",
        normalize_snapshot_paths(render_bottom_popup(&chat, /*width*/ 80))
    );
}
