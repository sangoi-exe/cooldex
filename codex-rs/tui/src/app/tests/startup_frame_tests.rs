//! Terminal startup frames and session history presentation.

use super::*;
use crate::custom_terminal::test_support::last_rendered_buffer;
use crate::history_cell::HistoryRenderMode;
use pretty_assertions::assert_eq;

fn frame_text(tui: &tui::Tui) -> String {
    last_rendered_buffer(&tui.terminal)
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

#[tokio::test]
async fn startup_tip_remains_in_terminal_history() {
    let mut app = crate::app::test_support::make_test_app().await;
    app.local_settings.tui.show_tooltips = true;
    app.local_settings.tui.animations = false;
    let session = test_thread_session(ThreadId::new(), app.config.cwd.to_path_buf());
    let session_info = new_session_info(
        &app.config,
        &app.local_settings,
        &session.model,
        &session.model,
        &session,
        /*is_first_event*/ false,
        Some("Use /mcp to list configured MCP tools.".into()),
        /*auth_plan*/ None,
    );
    for mode in [HistoryRenderMode::Rich, HistoryRenderMode::Raw] {
        let lines = session_info.display_lines_for_mode(/*width*/ 80, mode);
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Use /mcp"));
        assert_eq!(text.contains("model:"), mode == HistoryRenderMode::Raw);
        assert!(!text.contains('╭'));
    }
}

#[tokio::test]
async fn startup_renders_visible_decisions_and_overview_before_pending_events() -> Result<()> {
    for overview in [false, true] {
        let (mut app, events, _ops) = make_test_app_with_channels().await;
        app.app_event_tx
            .send(AppEvent::BeginInitialHistoryReplayBuffer);
        if overview {
            let view = app.agents_overview_view(Vec::new(), /*selected_thread_id*/ None);
            app.chat_widget.show_bottom_pane_view(Box::new(view));
        } else {
            let preset = codex_utils_approval_presets::builtin_approval_presets()
                .into_iter()
                .find(|preset| preset.id == "auto")
                .expect("auto preset");
            app.chat_widget
                .open_windows_sandbox_enable_prompt(preset, /*profile_selection*/ None);
        }
        let mut tui = crate::tui::test_support::make_test_tui()?;
        assert!(!events.is_empty());
        app.render_startup_frame(&mut tui)?;
        assert!(frame_text(&tui).contains(if overview {
            "Agent command center"
        } else {
            "sandbox"
        }));
    }
    Ok(())
}

#[tokio::test]
async fn inline_startup_still_renders_with_pending_history() -> Result<()> {
    let (mut app, events, _ops) = make_test_app_with_channels().await;
    app.app_event_tx
        .send(AppEvent::BeginInitialHistoryReplayBuffer);
    app.chat_widget
        .apply_external_edit("inline startup draft".into());
    let mut tui = crate::tui::test_support::make_test_tui()?;
    assert!(!events.is_empty());
    app.render_startup_frame(&mut tui)?;
    assert!(frame_text(&tui).contains("inline startup draft"));
    Ok(())
}
