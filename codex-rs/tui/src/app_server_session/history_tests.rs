use super::HistoryHydrationScope;
use super::HistoryLoadBudget;
use super::advancing_cursor;
use crate::legacy_core::config::ConfigBuilder;
use crate::legacy_core::config::TerminalResizeReflowMaxRows;
use crate::local_settings::LocalSettings;
use pretty_assertions::assert_eq;
use std::collections::HashSet;

#[test]
fn advancing_cursor_rejects_repeated_cursors() -> color_eyre::eyre::Result<()> {
    let mut seen_cursors = HashSet::new();
    let mut advance = |current: Option<&str>, next: Option<&str>| {
        advancing_cursor(
            current,
            next.map(str::to_string),
            &mut seen_cursors,
            /*strict_export*/ false,
        )
    };
    assert_eq!(advance(None, Some("first"))?, Some("first".to_string()));
    assert_eq!(
        advance(Some("first"), Some("second"))?,
        Some("second".to_string())
    );
    assert_eq!(advance(Some("second"), Some("first"))?, None);
    assert_eq!(advance(Some("second"), None)?, None);
    Ok(())
}

#[tokio::test]
async fn initial_history_respects_scrollback_and_hidden_item_limits() {
    let codex_home = tempfile::tempdir().expect("temporary codex home");
    let mut config = ConfigBuilder::default()
        .codex_home(codex_home.path().to_path_buf())
        .build()
        .await
        .expect("config");
    config.terminal_resize_reflow.max_rows = TerminalResizeReflowMaxRows::Limit(30);
    let local_settings = LocalSettings::from(&config);
    let budget = HistoryLoadBudget::new(
        HistoryHydrationScope::Initial,
        Some(&config),
        Some(&local_settings),
    );

    assert_eq!(
        [
            budget.next_page_size(/*rendered_rows*/ 0, /*scanned_items*/ 0),
            budget.next_page_size(/*rendered_rows*/ 29, /*scanned_items*/ 10),
            budget.next_page_size(/*rendered_rows*/ 30, /*scanned_items*/ 11),
            budget.next_page_size(/*rendered_rows*/ 0, /*scanned_items*/ 429),
            budget.next_page_size(/*rendered_rows*/ 0, /*scanned_items*/ 430),
        ],
        [Some(30), Some(100), None, Some(1), None],
    );

    let complete = HistoryLoadBudget::new(
        HistoryHydrationScope::Complete,
        Some(&config),
        /*local_settings*/ None,
    );
    assert_eq!(
        complete.next_page_size(/*rendered_rows*/ 10_000, /*scanned_items*/ 10_000),
        Some(100),
    );

    config.terminal_resize_reflow.max_rows = TerminalResizeReflowMaxRows::Disabled;
    let unlimited = HistoryLoadBudget::new(
        HistoryHydrationScope::Initial,
        Some(&config),
        Some(&LocalSettings::from(&config)),
    );
    assert_eq!(
        unlimited.next_page_size(/*rendered_rows*/ 10_000, /*scanned_items*/ 10_000),
        Some(100),
    );
}
