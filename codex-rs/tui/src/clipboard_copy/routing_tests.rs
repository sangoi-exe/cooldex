//! Clipboard routing, native ownership, and payload-boundary regressions.

use super::ClipboardLease;
use super::CopyEnvironment;
use super::CopyFormat;
use super::CopyOutcome;
use super::CopyStatus;
use super::copy_to_clipboard_with;
use pretty_assertions::assert_eq;
use std::cell::RefCell;

#[test]
fn local_tmux_preserves_native_html_without_terminal_forwarding() {
    let calls = RefCell::new(Vec::new());
    let result = copy_to_clipboard_with(
        "**hello**",
        CopyFormat::Markdown,
        CopyEnvironment {
            herdr_session: false,
            ssh_session: false,
            forwarded_x11: false,
            tmux_session: true,
            wsl_session: false,
        },
        |_| panic!("tmux must not forward to the terminal"),
        |text, html| {
            assert_eq!(
                (text, html),
                ("**hello**", Some("<p><strong>hello</strong></p>\n"))
            );
            calls.borrow_mut().push("native");
            Ok(Some(ClipboardLease::test()))
        },
        |_| panic!("native copy succeeded"),
    );
    assert!(matches!(result, Ok(CopyOutcome::Copied(Some(_)))));
    assert_eq!(calls.into_inner(), vec!["native"]);
}

fn local_tmux_environment() -> CopyEnvironment {
    CopyEnvironment {
        herdr_session: false,
        tmux_session: true,
        ssh_session: false,
        forwarded_x11: false,
        wsl_session: false,
    }
}

#[test]
fn herdr_forwards_to_osc52_even_when_native_copy_succeeds() {
    let calls = RefCell::new(Vec::new());
    let result = copy_to_clipboard_with(
        "hello",
        CopyFormat::PlainText,
        CopyEnvironment {
            herdr_session: true,
            ssh_session: false,
            forwarded_x11: false,
            tmux_session: false,
            wsl_session: false,
        },
        |_| {
            calls.borrow_mut().push("osc52");
            Ok(())
        },
        |text, html| {
            assert_eq!((text, html), ("hello", None));
            calls.borrow_mut().push("native");
            Ok(Some(ClipboardLease::test()))
        },
        |_| panic!("native copy succeeded"),
    );

    assert!(matches!(result, Ok(CopyOutcome::Copied(Some(_)))));
    assert_eq!(calls.into_inner(), vec!["native", "osc52"]);
}

#[test]
fn empty_copy_reports_failure_without_touching_clipboards() {
    let result = copy_to_clipboard_with(
        "",
        CopyFormat::PlainText,
        local_tmux_environment(),
        |_| panic!("empty input must not reach OSC 52"),
        |_, _| panic!("empty input must not reach the native clipboard"),
        |_| panic!("empty input must not reach PowerShell"),
    );
    insta::assert_snapshot!(result.err().expect("empty selection should fail"));
}

#[test]
fn confirmed_copy_without_new_lease_preserves_native_ownership() {
    let mut lease = Some(ClipboardLease::test());

    assert_eq!(
        CopyOutcome::Copied(None).store(&mut lease),
        CopyStatus::Confirmed
    );
    assert!(lease.is_some());
}

#[test]
fn screen_forwards_one_complete_osc52_across_bounded_passthrough_strings() {
    for text in ["hello", &"世界".repeat(500)] {
        let sequence = super::osc52_sequence(text, super::Osc52Target::Screen).unwrap();
        let chunks = sequence
            .strip_prefix("\x1bP")
            .unwrap()
            .strip_suffix("\x1b\\")
            .unwrap();
        let mut forwarded = String::new();
        for chunk in chunks.split("\x1b\\\x1bP") {
            assert!(chunk.len() < 256);
            forwarded.push_str(chunk);
        }
        assert_eq!(
            forwarded,
            super::osc52_sequence(text, super::Osc52Target::Direct).unwrap()
        );
    }
}
