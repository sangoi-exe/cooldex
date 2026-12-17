//! Local activity disclosure keyed by retained tool identities, independent of text selection.
//! Controls appear only while activity is focused; copied text and full-transcript search remain source based.

use crate::style::accent_color;
use std::collections::HashSet;

use crate::bottom_pane::TranscriptFooter;
use crate::key_hint::KeyBindingListExt;
use crate::keymap::ListAction;
use crate::keymap::RuntimeKeymap;
use crossterm::event::KeyEvent;
use ratatui::style::Modifier;
use ratatui::style::Style;

use super::*;

// Merge-safety anchor: a group tracks all retained members; a command follows
// its own ID even when an older page changes its ordinal in the group.
pub(super) enum Focus {
    Group(Vec<String>),
    Command(String),
}

impl Focus {
    fn ids(&self) -> &[String] {
        match self {
            Self::Group(ids) => ids,
            Self::Command(id) => std::slice::from_ref(id),
        }
    }
}

pub(super) struct Disclosure {
    pub(super) expanded: HashSet<String>,
    pub(super) commands: HashSet<String>,
    pub(super) focused: Option<Focus>,
    pub(super) keymap: RuntimeKeymap,
}

impl Default for Disclosure {
    fn default() -> Self {
        Self {
            expanded: HashSet::new(),
            commands: HashSet::new(),
            focused: None,
            keymap: RuntimeKeymap::defaults(),
        }
    }
}

impl Disclosure {
    pub(super) fn is_expanded(&self, ids: &[String]) -> bool {
        ids.iter().any(|id| self.expanded.contains(id))
    }
}

impl TranscriptView {
    pub(crate) fn is_activity_focused(&self) -> bool {
        self.disclosure.focused.is_some() && !self.detailed && self.mode == HistoryRenderMode::Rich
    }

    pub(crate) fn clear_activity_focus(&mut self) {
        self.disclosure.focused = None;
    }

    /// Replaced groups keep the identities of their displayed revision.
    pub(super) fn displayed_activity_ids(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Arc<[String]> {
        let Some(cell) = cells.get(index) else {
            return Arc::default();
        };
        let key = EntryKey::cell(cell);
        self.snapshot()
            .and_then(|snapshot| snapshot.activities.get(&key))
            .cloned()
            .unwrap_or_else(|| cell.activity_ids().into())
    }

    pub(super) fn render_disclosure(
        &self,
        ids: &[String],
        layout: &TextLayout,
        row: usize,
        area: Rect,
        buf: &mut Buffer,
    ) {
        let Some(focus) = &self.disclosure.focused else {
            return;
        };
        if layout.disclosure_row().is_none() {
            return;
        }
        let columns = match focus {
            Focus::Command(id) => {
                if layout.command_at(row).and_then(|index| ids.get(index)) != Some(id) {
                    return;
                }
                0..area.width
            }
            Focus::Group(group) => {
                if !ids.iter().any(|id| group.contains(id)) {
                    return;
                }
                if layout.disclosure_row() != Some(row) {
                    if row == usize::from(layout.separated) {
                        buf.set_style(area, Style::default().underlined());
                    }
                    return;
                }
                layout.disclosure_columns()
            }
        };
        buf.set_style(
            Rect::new(
                area.x + columns.start,
                area.y,
                columns.end - columns.start,
                /*height*/ 1,
            ),
            Style::default()
                .fg(accent_color())
                .bold()
                .remove_modifier(Modifier::DIM),
        );
    }

    pub(super) fn toggle_disclosure_at(
        &mut self,
        cells: &[Arc<dyn HistoryCell>],
        column: u16,
        row: u16,
    ) -> bool {
        if self.detailed || self.mode != HistoryRenderMode::Rich {
            return false;
        }
        let Some(visible) = row
            .checked_sub(self.area.y)
            .and_then(|row| self.visible.get(usize::from(row)))
        else {
            return false;
        };
        let Some(column) = column.checked_sub(self.area.x) else {
            return false;
        };
        let focus = if visible.layout.disclosure_row() == Some(visible.row)
            && visible.layout.disclosure_columns().contains(&column)
        {
            Focus::Group(visible.activity_ids.to_vec())
        } else if column < 2
            && let Some(command) = visible.layout.command_at(visible.row)
            && let Some(id) = visible.activity_ids.get(command)
        {
            Focus::Command(id.clone())
        } else {
            return false;
        };
        let Some(index) = self.canonical_activity_index(cells, focus.ids()) else {
            return false;
        };
        self.disclosure.focused = Some(focus);
        self.toggle_activity(cells, index);
        true
    }

    pub(crate) fn can_focus_activity(&self) -> bool {
        // Accepted Find results already in compact view support disclosure without changing presentation.
        self.selection.is_none()
            && self.select_mode.is_none()
            && (!self.search.is_active()
                || (self.search.is_reading()
                    && !self.detailed
                    && self.mode == HistoryRenderMode::Rich))
    }

    pub(crate) fn toggle_activity_focus(&mut self, cells: &[Arc<dyn HistoryCell>]) {
        if self.is_activity_focused() {
            self.clear_activity_focus();
            return;
        }
        self.set_presentation(/*detailed*/ false, HistoryRenderMode::Rich);
        let visible = self
            .visible
            .iter()
            .rev()
            .find_map(|row| self.canonical_activity_index(cells, &row.activity_ids));
        for index in visible.into_iter().chain((0..cells.len()).rev()) {
            if !cells[index].activity_ids().is_empty() && self.focus_activity(cells, index) {
                break;
            }
        }
    }

    pub(super) fn handle_disclosure_key(
        &mut self,
        key: KeyEvent,
        cells: &[Arc<dyn HistoryCell>],
    ) -> Option<ViewAction> {
        if self.is_search_editing() {
            return None;
        }
        if self.disclosure.keymap.app.focus_activity.is_pressed(key) {
            if self.can_focus_activity() {
                self.toggle_activity_focus(cells);
            }
            return Some(ViewAction::Changed);
        }
        if self.detailed || self.mode != HistoryRenderMode::Rich {
            return None;
        }
        let focused = self
            .disclosure
            .focused
            .as_ref()
            .and_then(|focus| self.canonical_activity_index(cells, focus.ids()));
        let Some(focused) = focused else {
            self.disclosure.focused = None;
            return None;
        };
        let Some(action) = self.disclosure.keymap.list.action_for(key) else {
            // Release focus so the pager can handle its own shortcuts.
            self.disclosure.focused = None;
            return None;
        };
        match action {
            ListAction::Cancel => self.disclosure.focused = None,
            ListAction::Accept => self.toggle_activity(cells, focused),
            ListAction::MoveLeft | ListAction::MoveRight => {
                let ids = cells[focused].activity_ids();
                let expanded = self.is_search_expanded(EntryKey::cell(&cells[focused]))
                    || match &self.disclosure.focused {
                        Some(Focus::Command(id)) => self.disclosure.commands.contains(id),
                        _ => self.disclosure.is_expanded(&ids),
                    };
                if expanded != (action == ListAction::MoveRight) {
                    self.toggle_activity(cells, focused);
                }
            }
            ListAction::MoveUp
            | ListAction::MoveDown
            | ListAction::PageUp
            | ListAction::PageDown
            | ListAction::JumpTop
            | ListAction::JumpBottom => {
                self.move_activity_focus(cells, action);
            }
        }
        Some(ViewAction::Changed)
    }

    fn move_activity_focus(&mut self, cells: &[Arc<dyn HistoryCell>], action: ListAction) {
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        let Some(focus) = &self.disclosure.focused else {
            return;
        };
        let Some(index) = self.canonical_activity_index(cells, focus.ids()) else {
            return;
        };
        let backwards = matches!(
            action,
            ListAction::MoveUp | ListAction::PageUp | ListAction::JumpBottom
        );
        let jump = matches!(action, ListAction::JumpTop | ListAction::JumpBottom);
        let mut steps = if matches!(action, ListAction::PageUp | ListAction::PageDown) {
            5
        } else {
            1
        };
        let range = if jump {
            0..cells.len()
        } else if backwards {
            0..index + 1
        } else {
            index..cells.len()
        };
        let current = match focus {
            Focus::Command(id) => cells[index]
                .activity_ids()
                .iter()
                .position(|other| other == id)
                .map_or(0, |i| i + 1),
            Focus::Group(_) => 0,
        };
        // Control zero is the group. Skip whole runs when paging, without building
        // a second list of all activities or laying out unrelated history.
        let mut next = None;
        let candidates = if backwards {
            itertools::Either::Left(range.rev())
        } else {
            itertools::Either::Right(range)
        };
        for candidate in candidates {
            if cells[candidate].activity_ids().is_empty() {
                continue;
            }
            let Some(layout) = self.layout(cells, candidate) else {
                continue;
            };
            if layout.disclosure_row().is_none() {
                continue;
            }
            let mut controls = 0..layout.command_offsets.len() + 1;
            if !jump && candidate == index {
                if backwards {
                    controls.end = current;
                } else {
                    controls.start = current + 1;
                }
            }
            let count = controls.len();
            if count == 0 {
                continue;
            }
            let distance = steps.min(count);
            let control = if backwards {
                controls.end - distance
            } else {
                controls.start + distance - 1
            };
            next = Some((candidate, control));
            steps -= distance;
            if steps == 0 {
                break;
            }
        }
        if let Some((index, control)) = next {
            if control == 0 {
                self.focus_activity(cells, index);
            } else {
                let id = cells[index].activity_ids()[control - 1].clone();
                self.focus_command(cells, index, id);
            }
        }
    }

    fn focus_command(&mut self, cells: &[Arc<dyn HistoryCell>], index: usize, id: String) {
        let Some(command) = cells[index]
            .activity_ids()
            .iter()
            .position(|other| *other == id)
        else {
            return;
        };
        let Some(layout) = self.layout(cells, index) else {
            return;
        };
        let Some(&offset) = layout.command_offsets.get(command) else {
            return;
        };
        let key = EntryKey::cell(&cells[index]);
        let row = layout.row_for_offset(offset);
        if !self
            .visible
            .iter()
            .any(|visible| visible.key == key && visible.row == row)
        {
            self.cancel_beginning();
            self.position = Position::Reading(Anchor {
                key,
                index,
                offset,
                row_bias: 0,
            });
        }
        self.disclosure.focused = Some(Focus::Command(id));
    }

    pub(super) fn canonical_activity_index(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        ids: &[String],
    ) -> Option<usize> {
        if ids.is_empty() {
            return None;
        }
        // A visible immutable cell resolves directly; replaced groups fall back to member IDs.
        if let Some(row) = self.visible.iter().find(|row| {
            row.index < cells.len()
                && row.activity_ids.iter().any(|id| ids.contains(id))
                && EntryKey::cell(&cells[row.index]) == row.key
                && cells[row.index]
                    .activity_ids()
                    .iter()
                    .any(|id| ids.contains(id))
        }) {
            return Some(row.index);
        }
        cells
            .iter()
            .position(|cell| cell.activity_ids().iter().any(|id| ids.contains(id)))
    }

    fn focus_activity(&mut self, cells: &[Arc<dyn HistoryCell>], index: usize) -> bool {
        if self
            .current_layout(cells, index)
            .is_none_or(|layout| layout.disclosure_row().is_none())
        {
            return false;
        }
        let ids = cells[index].activity_ids();
        let header_visible = self.visible.iter().any(|row| {
            row.layout.disclosure_row().is_some()
                && row.activity_ids.iter().any(|id| ids.contains(id))
                && row.row == usize::from(row.layout.separated)
        });
        self.disclosure.focused = Some(Focus::Group(ids));
        if !header_visible {
            self.jump_to_entry(cells, index);
        }
        true
    }

    fn toggle_activity(&mut self, cells: &[Arc<dyn HistoryCell>], index: usize) {
        let ids = cells[index].activity_ids();
        if ids.is_empty() {
            return;
        }
        let key = EntryKey::cell(&cells[index]);
        let matched = self.is_search_expanded(key);
        let command = match self.disclosure.focused.take() {
            Some(Focus::Command(id)) => Some(id),
            _ => None,
        };
        let previous_top = self.visible.first().map(|visible| {
            let offset = visible.layout.position_at(visible.row, /*column*/ 0);
            (
                visible.key,
                Arc::clone(&visible.activity_ids),
                offset,
                visible.layout.row_for_offset(offset) as isize - visible.row as isize,
            )
        });
        self.end_selection(cells);
        if self.search.has_active_query() && !matched {
            if let Some(snapshot) = &mut self.held_reading {
                snapshot.pinned.remove(&key);
            }
        } else {
            self.release_live_reading();
        }
        // Regrouped cells resolve through member IDs and anchor at their header.
        let anchor = previous_top
            .and_then(|(key, top_ids, offset, row_bias)| {
                let unchanged = cells.iter().position(|cell| EntryKey::cell(cell) == key);
                let top = unchanged.or_else(|| self.canonical_activity_index(cells, &top_ids))?;
                let preserve_offset =
                    unchanged.is_some() && (top != index || (command.is_some() && !matched));
                Some(Anchor {
                    key: EntryKey::cell(&cells[top]),
                    index: top,
                    offset: if preserve_offset { offset } else { 0 },
                    row_bias: if preserve_offset { row_bias } else { 0 },
                })
            })
            .unwrap_or(Anchor {
                key: EntryKey::cell(&cells[index]),
                index,
                offset: 0,
                row_bias: 0,
            });
        if let Some(id) = &command {
            self.disclosure.expanded.extend(ids.iter().cloned());
            if !self.disclosure.commands.remove(id) && !matched {
                self.disclosure.commands.insert(id.clone());
            }
        } else if matched || self.disclosure.is_expanded(&ids) {
            self.disclosure.expanded.retain(|id| !ids.contains(id));
        } else {
            self.disclosure.expanded.extend(ids.iter().cloned());
        }
        self.disclosure.focused = Some(Focus::Group(ids));
        self.position = Position::Reading(anchor);
        self.cache.clear();
        self.live_key = None;
        self.live_separated = None;
        if matched {
            self.invalidate_held_search();
        }
        if let Some(id) = command {
            self.focus_command(cells, index, id);
        }
    }

    pub(super) fn disclosure_footer(&self, width: u16) -> Option<TranscriptFooter> {
        if !self.is_activity_focused() {
            return None;
        }
        let keymap = &self.disclosure.keymap;
        let hints: Vec<_> = [
            (ListAction::MoveUp, "previous"),
            (ListAction::MoveDown, "next"),
            (ListAction::Accept, "details"),
            (ListAction::Cancel, "back"),
        ]
        .into_iter()
        .filter_map(|(action, label)| {
            keymap.list.primary_hint(action).map(|key| {
                let mut spans = key.spans();
                spans.push(format!(" {label}").dim());
                Line::from(spans)
            })
        })
        .collect();
        // Drop navigation before the details/back controls, retaining whole remapped chords.
        let text = crate::footer_hint::first_fitting_line(
            (0..hints.len()).map(|start| {
                let mut spans = Vec::new();
                for (index, hint) in hints[start..].iter().enumerate() {
                    if index > 0 {
                        spans.push(" · ".dim());
                    }
                    spans.extend(hint.spans.clone());
                }
                Line::from(spans)
            }),
            width,
        );
        Some(TranscriptFooter {
            text: text.into(),
            cursor_column: None,
        })
    }
}
