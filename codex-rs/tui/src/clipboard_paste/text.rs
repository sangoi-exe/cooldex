//! Native keyboard fallback text reads on the shared clipboard worker.

use codex_protocol::user_input::MAX_USER_INPUT_TEXT_CHARS;
use std::time::Instant;

/// Constructed on the clipboard worker, never on the UI thread.
pub(crate) fn reader() -> impl FnMut(Instant) -> Result<String, String> {
    |deadline| {
        if crate::clipboard_copy::is_ssh_session() {
            return Err("clipboard text is unavailable over SSH".into());
        }
        #[cfg(not(target_os = "android"))]
        {
            native_result(
                arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()),
                deadline,
            )
        }
        #[cfg(target_os = "android")]
        {
            validate(String::new(), deadline)
        }
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) fn native_result(
    result: Result<String, arboard::Error>,
    deadline: Instant,
) -> Result<String, String> {
    let text = match result {
        Ok(text) => text,
        Err(arboard::Error::ContentNotAvailable) => String::new(),
        Err(_) => return Err("clipboard text is unavailable".into()),
    };
    validate(text, deadline)
}

fn validate(text: String, deadline: Instant) -> Result<String, String> {
    if Instant::now() >= deadline {
        Err("clipboard read timed out".into())
    } else if text.chars().count() > MAX_USER_INPUT_TEXT_CHARS {
        Err("clipboard text exceeds the message size limit".into())
    } else {
        Ok(text)
    }
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;
