//! Reserve the originating draft position while an image is being read.

use super::*;

impl ChatComposer {
    pub(crate) fn reserve_image_paste(&mut self, cancel: tokio_util::sync::CancellationToken) {
        self.draft.textarea.reserve_image_paste(cancel);
        self.show_footer_flash("Paste pending.".dim().into(), Duration::from_secs(5));
    }

    pub(crate) fn image_paste_is_current(&self) -> bool {
        self.history_search.is_none()
            && self.draft.textarea.vim_query().is_none()
            && self.draft.textarea.pending_image_target().is_some()
    }

    pub(crate) fn cancel_image_paste(&mut self) {
        let restore_shell_prefix = self.draft.textarea.take_deferred_shell_prefix();
        self.draft.textarea.cancel_image_paste();
        if restore_shell_prefix && self.config.shell_commands_enabled && !self.draft.is_bash_mode {
            self.draft.textarea.absorb_prompt_prefix(/*prefix_len*/ 1);
            self.draft.is_bash_mode = true;
        }
        if self.footer.flash.as_ref().is_some_and(|flash| {
            let text = flash.line.to_string();
            text == "Paste pending." || text == "Paste pending. Review the draft before sending."
        }) {
            self.footer.flash = None;
        }
    }

    pub(super) fn guard_pending_image(&mut self) -> bool {
        if self.draft.textarea.pending_image_target().is_none() {
            return false;
        }
        self.show_footer_flash(
            "Paste pending. Review the draft before sending."
                .dim()
                .into(),
            Duration::from_secs(3),
        );
        true
    }

    pub(crate) fn finish_image_paste(
        &mut self,
        path: tempfile::TempPath,
    ) -> Result<(), std::io::Error> {
        self.flush_pending_paste_burst();
        let Some(target) = self.draft.textarea.pending_image_target() else {
            return Ok(());
        };
        let path = path.keep().map_err(|error| error.error)?;
        self.attach_image_at(path, target);
        self.sync_popups();
        Ok(())
    }
}
