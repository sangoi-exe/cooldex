mod bel;
mod osc9;

use std::io;

use bel::BelBackend;
use codex_config::types::NotificationMethod;
use codex_terminal_detection::Multiplexer;
use codex_terminal_detection::TerminalInfo;
use codex_terminal_detection::TerminalName;
use codex_terminal_detection::terminal_info;
use osc9::Osc9Backend;

#[derive(Debug)]
pub enum DesktopNotificationBackend {
    Osc9(Osc9Backend),
    Bel(BelBackend),
}

impl DesktopNotificationBackend {
    pub fn for_method(method: NotificationMethod) -> Self {
        match method {
            NotificationMethod::Auto => Self::for_auto(&terminal_info()),
            NotificationMethod::Osc9 => Self::Osc9(Osc9Backend::new()),
            NotificationMethod::Bel => Self::Bel(BelBackend),
        }
    }

    fn for_auto(terminal: &TerminalInfo) -> Self {
        if !is_tmux(terminal) && supports_osc9(terminal) {
            Self::Osc9(Osc9Backend::new())
        } else {
            Self::Bel(BelBackend)
        }
    }

    pub fn method(&self) -> NotificationMethod {
        match self {
            DesktopNotificationBackend::Osc9(_) => NotificationMethod::Osc9,
            DesktopNotificationBackend::Bel(_) => NotificationMethod::Bel,
        }
    }

    pub fn notify(&mut self, message: &str) -> io::Result<()> {
        match self {
            DesktopNotificationBackend::Osc9(backend) => backend.notify(message),
            DesktopNotificationBackend::Bel(backend) => backend.notify(message),
        }
    }
}

pub fn detect_backend(method: NotificationMethod) -> DesktopNotificationBackend {
    DesktopNotificationBackend::for_method(method)
}

// Merge-safety anchor: Auto uses BEL in tmux, while forced OSC 9 remains selected and fails at emission.
fn is_tmux(terminal: &TerminalInfo) -> bool {
    std::env::var_os("TMUX").is_some()
        || std::env::var_os("TMUX_PANE").is_some()
        || matches!(terminal.multiplexer, Some(Multiplexer::Tmux { .. }))
}

fn supports_osc9(terminal: &TerminalInfo) -> bool {
    matches!(
        terminal.name,
        TerminalName::Ghostty
            | TerminalName::Iterm2
            | TerminalName::Kitty
            | TerminalName::WarpTerminal
            | TerminalName::WezTerm
    )
}

#[cfg(test)]
mod tests {
    use super::detect_backend;
    use super::is_tmux;
    use super::supports_osc9;
    use codex_config::types::NotificationMethod;
    use codex_terminal_detection::Multiplexer;
    use codex_terminal_detection::TerminalInfo;
    use codex_terminal_detection::TerminalName;
    use pretty_assertions::assert_eq;

    struct EnvVarGuard {
        name: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn new(name: &'static str, value: Option<&str>) -> Self {
            let previous = std::env::var_os(name);
            match value {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
            Self { name, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var(self.name, value) },
                None => unsafe { std::env::remove_var(self.name) },
            }
        }
    }

    fn test_terminal(name: TerminalName) -> TerminalInfo {
        TerminalInfo {
            backend: None,
            name,
            term_program: None,
            version: None,
            term: None,
            multiplexer: None,
        }
    }

    #[test]
    fn selects_osc9_method() {
        assert!(matches!(
            detect_backend(NotificationMethod::Osc9),
            super::DesktopNotificationBackend::Osc9(_)
        ));
    }

    #[test]
    fn selects_bel_method() {
        assert!(matches!(
            detect_backend(NotificationMethod::Bel),
            super::DesktopNotificationBackend::Bel(_)
        ));
    }

    #[test]
    #[serial_test::serial]
    fn recognizes_typed_tmux_detection() {
        let _tmux = EnvVarGuard::new("TMUX", /*value*/ None);
        let _pane = EnvVarGuard::new("TMUX_PANE", /*value*/ None);
        let mut terminal = test_terminal(TerminalName::Ghostty);
        terminal.multiplexer = Some(Multiplexer::Tmux { version: None });

        assert!(is_tmux(&terminal));
        assert_eq!(
            super::DesktopNotificationBackend::for_auto(&terminal).method(),
            NotificationMethod::Bel
        );
    }

    #[test]
    #[serial_test::serial]
    fn raw_tmux_pane_marker_selects_bel_but_forced_osc9_fails() {
        // Initialize the detector before changing the process environment for this test.
        let _ = codex_terminal_detection::terminal_info();
        let _tmux = EnvVarGuard::new("TMUX", /*value*/ None);
        let _pane = EnvVarGuard::new("TMUX_PANE", /*value*/ None);
        let terminal = test_terminal(TerminalName::Ghostty);
        assert_eq!(
            super::DesktopNotificationBackend::for_auto(&terminal).method(),
            NotificationMethod::Osc9
        );
        let mut forced = detect_backend(NotificationMethod::Osc9);
        unsafe {
            std::env::set_var("TMUX_PANE", "");
        }

        assert_eq!(
            super::DesktopNotificationBackend::for_auto(&terminal).method(),
            NotificationMethod::Bel
        );
        assert_eq!(
            detect_backend(NotificationMethod::Auto).method(),
            NotificationMethod::Bel
        );
        assert_eq!(forced.method(), NotificationMethod::Osc9);
        assert_eq!(
            forced.notify("not delivered").unwrap_err().kind(),
            std::io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn supports_osc9_for_supported_terminals() {
        for name in [
            TerminalName::Ghostty,
            TerminalName::Iterm2,
            TerminalName::Kitty,
            TerminalName::WarpTerminal,
            TerminalName::WezTerm,
        ] {
            assert!(
                supports_osc9(&test_terminal(name)),
                "{name:?} should support OSC 9"
            );
        }
    }

    #[test]
    fn supports_osc9_for_unsupported_terminals() {
        for name in [
            TerminalName::AppleTerminal,
            TerminalName::Alacritty,
            TerminalName::Dumb,
            TerminalName::GnomeTerminal,
            TerminalName::Konsole,
            TerminalName::Unknown,
            TerminalName::VsCode,
            TerminalName::Vte,
            TerminalName::WindowsTerminal,
        ] {
            assert_eq!(
                supports_osc9(&test_terminal(name)),
                false,
                "{name:?} should not support OSC 9"
            );
        }
    }
}
