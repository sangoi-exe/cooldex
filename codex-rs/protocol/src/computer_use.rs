//! Private resource payloads shared by the Computer Use sidecar, local server and TUI.

use crate::ThreadId;
use serde::Deserialize;
use serde::Serialize;
use std::fmt;

pub const COMPUTER_USE_SERVER_NAME: &str = "computer_use";
pub const VIEWER_URI: &str = "codex://computer-use/viewer";
pub const SESSION_VIEWERS_URI: &str = "codex://computer-use/session-viewers";

/// A sidecar returns one optional desktop. Its ID changes on replacement and is
/// unrelated to the Codex session ID used by the app-server to select the family.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopViewer {
    pub desktop_id: String,
    pub display: String,
    pub url: String,
    pub connected: bool,
    pub human_control: bool,
}

impl fmt::Debug for DesktopViewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The URL grants access to the live screen. App events can be traced.
        f.debug_struct("DesktopViewer")
            .field("desktop_id", &self.desktop_id)
            .field("display", &self.display)
            .field("connected", &self.connected)
            .field("human_control", &self.human_control)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionViewer {
    pub thread_id: ThreadId,
    pub agent: String,
    pub desktop: DesktopViewer,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionViewers {
    pub viewers: Vec<SessionViewer>,
    pub unavailable: usize,
}
