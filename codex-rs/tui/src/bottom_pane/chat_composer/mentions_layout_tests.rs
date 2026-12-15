//! Suggestion menus above the draft preserve the editor cursor and native status footer.

use super::*;
use pretty_assertions::assert_eq;
use ratatui::layout::Size;
use tokio::sync::mpsc::unbounded_channel;

fn composer() -> ChatComposer {
    let (tx, _rx) = unbounded_channel::<AppEvent>();
    let mut composer = ChatComposer::new(
        /*has_input_focus*/ true,
        AppEventSender::new(tx),
        /*enhanced_keys_supported*/ false,
        "Ask Codex".to_string(),
        /*disable_paste_burst*/ true,
    );
    composer.set_status_line_enabled(/*enabled*/ true);
    composer.set_status_line(Some("MODEL STATUS".into()));
    composer.set_mentions_v2_enabled(/*enabled*/ true);
    composer.set_plugin_mentions(Some(
        (0..12)
            .map(|index| PluginCapabilitySummary {
                config_name: format!("plugin{index:02}@test"),
                display_name: format!("Plugin{index:02}"),
                plugin_namespace: None,
                description: Some(format!("Plugin description {index:02}")),
                has_skills: false,
                mcp_server_names: Vec::new(),
                app_connector_ids: Vec::new(),
            })
            .collect(),
    ));
    composer.set_text_content("@".to_string(), Vec::new(), Vec::new());
    composer.draft.textarea.set_cursor("@".len());
    composer
}

fn render(composer: &ChatComposer, size: Size) -> (Buffer, Rect, Option<(u16, u16)>) {
    let mut buffer = Buffer::empty(Rect::new(
        /*x*/ 0,
        /*y*/ 0,
        size.width,
        size.height,
    ));
    let height = composer.desired_height(size.width).min(size.height);
    let area = Rect::new(/*x*/ 0, size.height - height, size.width, height);
    composer.render(area, &mut buffer);
    let layout = composer.layout_with_options(area, ComposerRenderOptions::default());
    (buffer, layout.composer, composer.cursor_pos(area))
}

fn buffer_text(buffer: &Buffer) -> String {
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn mention_scopes_preserve_the_draft_cursor_and_footer() {
    for (width, height) in [(80, 32), (40, 32), (80, 12), (80, 7), (80, 6), (80, 5)] {
        let mut composer = composer();
        composer.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let size = Size::new(width, height);
        let (closed, composer_area, cursor) = render(&composer, size);
        let composer_start = closed.index_of(composer_area.x, composer_area.y);
        composer.popups.dismissed_mention_token = None;
        composer.sync_popups();
        let mut menu_row = None;
        for _ in 0..3 {
            let (open, area, open_cursor) = render(&composer, size);
            assert_eq!((area, open_cursor), (composer_area, cursor));
            assert_eq!(
                &open.content[composer_start..],
                &closed.content[composer_start..],
            );
            if height == 32 {
                let current_menu_row = (0..composer_area.y).find(|y| {
                    (0..width)
                        .map(|x| open[(x, *y)].symbol())
                        .collect::<String>()
                        .contains("Mentions")
                });
                assert!(current_menu_row.is_some());
                if let Some(previous) = menu_row {
                    assert_eq!(current_menu_row, Some(previous));
                }
                menu_row = current_menu_row;
            }
            composer.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        }
        composer.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(render(&composer, size), (closed, composer_area, cursor));
    }
}

#[test]
fn mention_menu_reserves_height_above_composer_and_keeps_the_draft_cursor() {
    let composer = composer();
    let options = ComposerRenderOptions::default();
    let width = 80;
    let area = Rect::new(
        /*x*/ 0,
        /*y*/ 0,
        width,
        composer.desired_height_with_options(width, options),
    );
    let mut buffer = Buffer::empty(area);
    composer.render_with_options(area, &mut buffer, /*mask_char*/ None, options);
    let ComposerLayout {
        composer: surface,
        textarea,
        popup,
        footer,
        ..
    } = composer.layout_with_options(area, options);
    assert_eq!((popup.bottom(), surface.bottom()), (surface.y, footer.y));
    assert_eq!(
        composer.cursor_pos_with_options(area, options),
        Some((3, textarea.y))
    );
    insta::assert_snapshot!("mention_menu_above_composer", buffer_text(&buffer));
}

#[test]
fn fallback_completions_keep_the_draft_cursor_and_footer_anchored() {
    for (width, height) in [(80, 24), (40, 16), (20, 5)] {
        for token in ["$", "@"] {
            let mut composer = composer();
            composer.popups.active = ActivePopup::None;
            composer.draft.textarea.set_text_clearing_elements(token);
            let size = Size::new(width, height);
            let (closed, composer_area, cursor) = render(&composer, size);
            composer.popups.active = if token == "$" {
                ActivePopup::Skill(SkillPopup::new(vec![MentionItem {
                    display_name: "Example skill".into(),
                    description: Some("Review this checkout".into()),
                    insert_text: "$example".into(),
                    search_terms: vec!["example".into()],
                    path: None,
                    category_tag: None,
                    sort_rank: 1,
                }]))
            } else {
                let mut popup = FileSearchPopup::new();
                popup.set_matches(
                    "",
                    vec![codex_file_search::FileMatch {
                        score: 1,
                        path: "src/example.rs".into(),
                        root: "/repo".into(),
                        match_type: codex_file_search::MatchType::File,
                        indices: None,
                    }],
                );
                ActivePopup::File(popup)
            };
            let (open, area, open_cursor) = render(&composer, size);
            assert_eq!((area, open_cursor), (composer_area, cursor));
            let start = open.index_of(area.x, area.y);
            assert_eq!(&open.content[start..], &closed.content[start..]);
            if height > 5 {
                assert!(buffer_text(&open).contains(if token == "$" {
                    "Example skill"
                } else {
                    "src/example.rs"
                }));
            }
        }
    }
}
