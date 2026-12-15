//! Exercise temporary overlays in an isolated process so global terminal modes cannot race tests.

#![cfg(unix)]

use super::MouseCapture;
use super::TuiEvent;
use crate::pager_overlay::Overlay;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use pretty_assertions::assert_eq;
use ratatui::layout::Rect;
use ratatui::layout::Size;
use std::process::Command;

const CHILD_ENV: &str = "CODEX_TUI_OVERLAY_LIFECYCLE_CHILD";

#[test]
fn overlay_preserves_inline_viewport_across_handoff_and_resume() {
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "tui::overlay_lifecycle_tests::overlay_lifecycle_child",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .output()
        .expect("run isolated overlay child");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let mut terminal = vt100::Parser::new(
        /*rows*/ 24, /*cols*/ 80, /*scrollback_len*/ 0,
    );
    terminal.process(&output.stdout);
    assert!(
        output
            .stdout
            .windows(b"\x1b[?1049h".len())
            .any(|bytes| bytes == b"\x1b[?1049h")
    );
    assert_eq!(
        (
            terminal.screen().alternate_screen(),
            terminal.screen().mouse_protocol_mode()
        ),
        (false, vt100::MouseProtocolMode::None),
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "spawned by the overlay lifecycle test"]
async fn overlay_lifecycle_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let mut tui = super::test_support::make_test_tui().expect("test tui");
    let inline = Rect::new(
        /*x*/ 0, /*y*/ 4, /*width*/ 80, /*height*/ 5,
    );
    tui.terminal.set_viewport_area(inline);
    tui.set_alt_screen_enabled(/*enabled*/ false);
    tui.set_mouse_capture(MouseCapture::Enabled)
        .expect("no-alt overlay");
    tui.set_mouse_capture(MouseCapture::Inherit)
        .expect("close no-alt overlay");
    assert_eq!(
        (tui.is_alt_screen_active(), tui.terminal.viewport_area),
        (false, inline),
    );

    let mut pager = Overlay::new_static_with_lines(
        vec!["static pager".into()],
        "DETAILS".to_string(),
        crate::keymap::RuntimeKeymap::defaults().pager,
    );
    pager
        .handle_event(&mut tui, TuiEvent::FocusLost)
        .expect("request no-alt static input");
    assert!(tui.mouse_capture == MouseCapture::Disabled);
    assert!(!tui.is_alt_screen_active());
    pager
        .handle_event(
            &mut tui,
            TuiEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        )
        .expect("close no-alt static pager");
    assert!(pager.is_done());
    assert!(tui.mouse_capture == MouseCapture::Inherit);
    assert_eq!(tui.terminal.viewport_area, inline);

    tui.set_alt_screen_enabled(/*enabled*/ true);
    tui.enter_alt_screen().expect("startup overlay");
    tui.set_mouse_capture(MouseCapture::Enabled)
        .expect("nested transcript input");
    tui.leave_alt_screen_for_handoff()
        .expect("yield transcript to editor");
    assert!(tui.mouse_capture == MouseCapture::Enabled);
    tui.enter_alt_screen()
        .expect("restore transcript after editor");
    tui.set_mouse_capture(MouseCapture::Inherit)
        .expect("return to picker input");
    assert!(tui.is_alt_screen_active());
    let mut pager = Overlay::new_static_with_lines(
        vec!["static pager".into()],
        "DETAILS".to_string(),
        crate::keymap::RuntimeKeymap::defaults().pager,
    );
    pager
        .handle_event(&mut tui, TuiEvent::FocusLost)
        .expect("request native static input");
    assert!(tui.mouse_capture == MouseCapture::Disabled);
    tui.leave_alt_screen_for_handoff()
        .expect("yield static pager to editor");
    assert!(tui.mouse_capture == MouseCapture::Disabled);
    assert_eq!(tui.terminal.viewport_area, inline);
    tui.enter_alt_screen().expect("restore static pager");
    super::ALTERNATE_SCREEN
        .leave(tui.terminal.backend_mut())
        .expect("suspend static pager");
    super::job_control::PreparedResumeAction::RestoreAltScreen
        .apply(
            &mut tui.terminal,
            Size::new(/*width*/ 80, /*height*/ 24),
            tui.mouse_capture.captures_mouse(),
        )
        .expect("resume static pager");
    pager
        .handle_event(
            &mut tui,
            TuiEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        )
        .expect("close static pager back to picker");
    assert!(pager.is_done());
    assert!(tui.mouse_capture == MouseCapture::Inherit);
    assert!(tui.is_alt_screen_active());
    tui.leave_alt_screen().expect("close picker");
    assert_eq!(
        (
            tui.is_alt_screen_active(),
            tui.terminal.viewport_area,
            tui.alt_saved_viewport
        ),
        (false, inline, None),
    );
}
