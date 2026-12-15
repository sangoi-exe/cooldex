//! Resolve the atomic insertion boundary once for context-sensitive edits. Text insertion retains Vim Replace and repeat policies; atomic elements are inserted literally.

use super::*;

/// Merge-safety anchor: paste classification and insertion use the same cursor even at atomic element boundaries.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EditTarget {
    pub(super) range: Range<usize>,
}

impl EditTarget {
    pub(crate) fn start(&self) -> usize {
        self.range.start
    }
}

impl TextArea {
    pub(crate) fn edit_target(&self) -> EditTarget {
        let cursor = self.clamp_pos_for_insertion(self.cursor_pos);
        EditTarget {
            range: cursor..cursor,
        }
    }

    pub fn insert_str(&mut self, text: &str) {
        self.insert_str_at_target(self.edit_target(), text);
    }

    pub(crate) fn insert_str_at_target(&mut self, target: EditTarget, text: &str) {
        let filtered = self.filter_line_breaks(text);
        let text = filtered.as_ref();
        // Empty text must not create a Vim replacement step.
        if text.is_empty() {
            if !self.is_vim_replace_mode() {
                self.insert_str_at(self.cursor_pos, text);
            }
            return;
        }
        self.record_vim_inserted_text(text);
        if self.is_vim_replace_mode() {
            self.replace_vim_text(text);
        } else {
            self.replace_range(target.range, text);
        }
    }

    pub fn insert_element(&mut self, text: &str) -> u64 {
        self.insert_element_at_target(self.edit_target(), text)
    }

    pub(crate) fn insert_element_at_target(&mut self, target: EditTarget, text: &str) -> u64 {
        let filtered = self.filter_line_breaks(text);
        let text = filtered.as_ref();
        let start = target.start();
        self.replace_range(target.range, text);
        let end = start + text.len();
        let id = self.add_element(start..end);
        self.set_cursor(end);
        id
    }
}

#[cfg(test)]
#[path = "editing_tests.rs"]
mod tests;
