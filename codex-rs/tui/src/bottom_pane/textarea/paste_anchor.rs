//! Preserve an image insertion target across disjoint edits; overlapping edits cancel it.

use super::*;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub(super) struct PasteAnchor {
    cancel: CancellationToken,
    _cancel: tokio_util::sync::DropGuard,
    range: Range<usize>,
}

// Insertions at an empty anchor follow the anchor, not the other way around.
fn edit_offset(tracked: &Range<usize>, edit: &Range<usize>, inserted: usize) -> Option<isize> {
    if tracked.end <= edit.start {
        Some(0)
    } else {
        (edit.end <= tracked.start).then_some(inserted as isize - edit.len() as isize)
    }
}

impl TextArea {
    pub(crate) fn insert_image_at(&mut self, target: EditTarget, label: &str) {
        let current = self.edit_target();
        let delta =
            edit_offset(&current.range, &target.range, label.len()).filter(|_| current != target);
        let cursor = self.cursor_pos;
        let selection = self.mouse_selection.take();
        self.insert_element_at_target(target, label);
        if let Some(delta) = delta {
            self.set_cursor(cursor.saturating_add_signed(delta));
            self.mouse_selection = selection;
            self.shift_selection_origin(0, delta);
        }
    }

    pub(crate) fn reserve_image_paste(&mut self, cancel: CancellationToken) {
        self.deferred_shell_prefix = None;
        self.paste_anchor = Some(PasteAnchor {
            _cancel: cancel.clone().drop_guard(),
            cancel,
            range: self.edit_target().range,
        });
    }

    pub(crate) fn pending_image_target(&self) -> Option<EditTarget> {
        let anchor = self.paste_anchor.as_ref()?;
        let range = self.expand_range_to_element_boundaries(anchor.range.clone());
        (!anchor.cancel.is_cancelled() && range == anchor.range).then_some(EditTarget { range })
    }

    pub(crate) fn cancel_image_paste(&mut self) {
        self.paste_anchor = None;
    }

    pub(in crate::bottom_pane) fn defer_shell_prefix(&mut self) {
        self.deferred_shell_prefix = Some(0..1);
    }

    pub(in crate::bottom_pane) fn take_deferred_shell_prefix(&mut self) -> bool {
        self.deferred_shell_prefix.take() == Some(0..1) && self.text.starts_with('!')
    }

    pub(super) fn edit_paste_anchor(&mut self, range: Range<usize>, inserted: usize) {
        self.update_paste_anchor(range, inserted, /*rename*/ false);
    }

    pub(super) fn rename_paste_anchor(&mut self, range: Range<usize>, inserted: usize) {
        self.update_paste_anchor(range, inserted, /*rename*/ true);
    }

    fn update_paste_anchor(&mut self, range: Range<usize>, inserted: usize, rename: bool) {
        if let Some(prefix) = &mut self.deferred_shell_prefix {
            if let Some(delta) = edit_offset(prefix, &range, inserted) {
                prefix.start = prefix.start.saturating_add_signed(delta);
                prefix.end = prefix.end.saturating_add_signed(delta);
            } else {
                self.deferred_shell_prefix = None;
            }
        }
        let Some(anchor) = &mut self.paste_anchor else {
            return;
        };
        if rename && anchor.range.start <= range.start && range.end <= anchor.range.end {
            anchor.range.end = anchor
                .range
                .end
                .saturating_add_signed(inserted as isize - range.len() as isize);
        } else if let Some(delta) = edit_offset(&anchor.range, &range, inserted) {
            anchor.range = anchor.range.start.saturating_add_signed(delta)
                ..anchor.range.end.saturating_add_signed(delta);
        } else {
            self.paste_anchor = None;
        }
    }
}
