//! Dispatch clipboard key actions in order and apply completions to their selection owner.

use super::*;
use crate::chatwidget::KeyEventAction;
use crate::clipboard_copy::CopyFormat;
use crate::clipboard_paste::PasteImageError;
use crossterm::event::MouseEventKind;

pub(super) struct PendingPaste {
    target: (Option<ThreadId>, crate::bottom_pane::ClipboardPasteTarget),
    _request: Arc<()>,
}

impl App {
    pub(super) fn handle_clipboard_key_action(
        &mut self,
        tui: &mut tui::Tui,
        action: KeyEventAction,
    ) {
        match action {
            KeyEventAction::None => {}
            KeyEventAction::CopyLastResponse(text) => {
                let result = tui
                    .clipboard
                    .copy(text, CopyFormat::Markdown, tui.frame_requester());
                self.chat_widget.show_copy_result("last message", result);
            }
            KeyEventAction::PasteImage { text_fallback } => {
                if text_fallback.is_some() && self.clipboard_text_paste_target().is_none() {
                    return;
                }
                // Merge-safety anchor: image reads share the existing copy/text/PRIMARY arbitration.
                if tui.clipboard.is_busy() || self.pending_clipboard_text_paste.is_some() {
                    self.chat_widget
                        .add_info_message("Clipboard busy; try again".into(), /*hint*/ None);
                } else if crate::clipboard_copy::is_wsl_session() {
                    self.chat_widget
                        .start_image_paste(|frames| tui.clipboard.read_image(frames));
                } else {
                    match self.chat_widget.paste_image() {
                        Ok(()) => {}
                        Err(PasteImageError::NoImage(_)) if text_fallback.is_some() => {
                            self.start_clipboard_text_paste(tui);
                        }
                        Err(err) => {
                            tracing::warn!("failed to paste image: {err}");
                            self.chat_widget
                                .add_error_message(format!("Failed to paste image: {err}"));
                        }
                    }
                }
            }
        }
    }

    pub(super) fn finish_clipboard(&mut self, tui: &mut tui::Tui, event: &TuiEvent) {
        if let Some(completion) = tui.clipboard.poll() {
            self.chat_widget.finish_clipboard(completion);
        }
        self.chat_widget
            .finish_image_paste(event, self.overlay.is_none());
    }

    fn clipboard_text_paste_target(
        &self,
    ) -> Option<(Option<ThreadId>, crate::bottom_pane::ClipboardPasteTarget)> {
        if self.overlay.is_some() {
            return None;
        }
        Some((
            self.current_displayed_thread_id(),
            self.chat_widget.clipboard_paste_target()?,
        ))
    }

    pub(crate) fn start_clipboard_text_paste(&mut self, tui: &mut tui::Tui) {
        let Some(target) = self.clipboard_text_paste_target() else {
            return;
        };
        match tui.clipboard.read_text(tui.frame_requester()) {
            Ok(Some(request)) => {
                self.pending_clipboard_text_paste = Some(PendingPaste {
                    target,
                    _request: request,
                });
                tui.frame_requester().schedule_frame();
            }
            Ok(None) => {}
            Err(error) => self.chat_widget.add_error_message(error),
        }
    }

    /// Merge-safety anchor: the terminal owns mouse paste. Only Draw delivers keyboard fallback text.
    /// Invalidate before polling, even after completion.
    pub(super) fn invalidate_clipboard_text_paste(&mut self, event: &TuiEvent) {
        if self.pending_clipboard_text_paste.is_none() {
            return;
        }
        let keep = match event {
            TuiEvent::Draw | TuiEvent::Resize(_) | TuiEvent::FocusGained => true,
            TuiEvent::Mouse(mouse) => mouse.kind == MouseEventKind::Moved,
            TuiEvent::Key(key) => match key.code {
                KeyCode::Insert => {
                    key.kind == KeyEventKind::Release || key.modifiers == KeyModifiers::SHIFT
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'v') => {
                    key.kind == KeyEventKind::Release || key.modifiers == KeyModifiers::CONTROL
                }
                _ => false,
            },
            TuiEvent::Paste(_) | TuiEvent::FocusLost | TuiEvent::Resume => false,
        };
        if !keep {
            self.pending_clipboard_text_paste = None;
        }
    }

    pub(super) fn finish_clipboard_text_paste(
        &mut self,
        tui: &mut tui::Tui,
        event: TuiEvent,
    ) -> TuiEvent {
        if !matches!(event, TuiEvent::Draw) {
            return event;
        }
        let Some(pending) = self.pending_clipboard_text_paste.as_ref() else {
            tui.clipboard.take_text_result();
            return event;
        };
        if self.clipboard_text_paste_target().as_ref() != Some(&pending.target) {
            self.pending_clipboard_text_paste = None;
            return event;
        }
        let Some(result) = tui.clipboard.take_text_result() else {
            return event;
        };
        self.pending_clipboard_text_paste = None;
        match result {
            Ok(text) if !text.is_empty() => {
                tui.frame_requester().schedule_frame();
                TuiEvent::Paste(text)
            }
            Ok(_) => event,
            Err(error) => {
                self.chat_widget.add_error_message(error);
                event
            }
        }
    }
}
