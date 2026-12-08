//! Handle clipboard feedback and image paste after the app checks worker availability.
//! Pending feedback belongs to this widget, so switching conversations discards it.

use super::*;
use crate::clipboard_copy::worker::CopyResult;
use crate::clipboard_paste::image_job::ImageJob;
use crate::tui::TuiEvent;

pub(super) const IMAGE_PASTE_REPEAT_WINDOW: Duration = Duration::from_millis(/*millis*/ 250);

pub(super) enum PendingCopy {
    Message(u64, String),
    Selection(u64),
}

pub(super) struct PendingImagePaste {
    job: ImageJob,
    thread: Option<ThreadId>,
}

impl ChatWidget {
    pub(crate) fn paste_image(&mut self) -> Result<(), crate::clipboard_paste::PasteImageError> {
        let result = crate::clipboard_paste::paste_image_to_temp_png();
        self.suppress_image_paste_until = Instant::now() + IMAGE_PASTE_REPEAT_WINDOW;
        let (path, info) = result?;
        tracing::debug!(
            "pasted image size={}x{} format={}",
            info.width,
            info.height,
            info.encoded_format.label()
        );
        self.attach_image(path);
        Ok(())
    }

    pub(crate) fn start_image_paste(
        &mut self,
        read: impl FnOnce(FrameRequester) -> Result<Option<ImageJob>, String>,
    ) {
        if self.pending_image_paste.is_some()
            || self.bottom_pane.has_active_view()
            || !self.can_attach_clipboard_image()
        {
            return;
        }
        match read(self.frame_requester.clone()) {
            Ok(Some(job)) => {
                self.bottom_pane.reserve_image_paste(job.cancel.clone());
                self.pending_image_paste = Some(PendingImagePaste {
                    job,
                    thread: self.thread_id,
                });
                self.request_redraw();
            }
            Ok(None) => self.add_info_message("Clipboard busy; try again".into(), None),
            Err(error) => self.add_error_message(format!("Failed to paste image: {error}")),
        }
    }

    pub(crate) fn cancel_image_paste(&mut self) {
        if self.pending_image_paste.take().is_some() {
            self.bottom_pane.cancel_image_paste();
            self.request_redraw();
        }
    }

    pub(crate) fn finish_image_paste(&mut self, event: &TuiEvent, visible: bool) {
        let Some(pending) = self.pending_image_paste.as_mut() else {
            return;
        };
        if !visible
            || matches!(event, TuiEvent::FocusLost | TuiEvent::Resume)
            || pending.thread != self.thread_id
            || !self.bottom_pane.image_paste_is_current()
        {
            self.cancel_image_paste();
            return;
        }
        if !matches!(event, TuiEvent::Draw) {
            return;
        }
        let Some(result) = pending.job.poll(&self.frame_requester) else {
            return;
        };
        match result {
            Ok(path) => {
                if self.can_attach_clipboard_image() {
                    if let Err(error) = self.bottom_pane.finish_image_paste(path) {
                        self.add_error_message(format!("Failed to paste image: {error}"));
                    } else {
                        self.refresh_startup_recovery();
                    }
                }
            }
            Err(error) => self.add_error_message(format!("Failed to paste image: {error}")),
        }
        self.cancel_image_paste();
    }

    pub(super) fn show_clipboard_flash(&mut self, result: &CopyResult) {
        let line = match result {
            Ok(status) => Line::from(status.message("selection").dim()),
            Err(error) => Line::from(format!("Copy failed: {error}").red()),
        };
        self.bottom_pane
            .show_footer_flash(line, Duration::from_secs(/*secs*/ 3));
    }

    pub(crate) fn finish_clipboard(
        &mut self,
        completion: &(u64, CopyResult),
        composer_visible: bool,
    ) -> Option<usize> {
        let pending_id = match &self.pending_clipboard {
            Some(PendingCopy::Message(id, _) | PendingCopy::Selection(id)) => Some(*id),
            None => None,
        };
        if pending_id == Some(completion.0) {
            match self.pending_clipboard.take() {
                Some(PendingCopy::Message(_, label)) => match &completion.1 {
                    Ok(status) => self.add_info_message(status.message(&label), /*hint*/ None),
                    Err(error) => self.add_error_message(format!("Copy failed: {error}")),
                },
                Some(PendingCopy::Selection(_)) => self.show_clipboard_flash(&completion.1),
                None => {}
            }
        }
        self.bottom_pane
            .finish_composer_copy(completion, composer_visible)
    }
}
