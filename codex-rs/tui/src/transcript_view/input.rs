//! Transcript gestures leave ordinary typing and composer editing with the existing input path.
//! Stationary link clicks open on release; dragging or scrolling keeps the gesture in selection.
//! Shift-click extends the existing selection from its original text unit.
//! Optional automatic copying happens only when a nonempty mouse selection is released.
//! Automatic copies optionally clear the selection; explicit copies always clear it after
//! confirmed delivery.
//! Wheel input accumulates fractional rows and discards the remainder when direction reverses.

use crate::key_hint::KeyBindingListExt;
use crate::keymap::KeymapContext;
use crate::keymap::chord_stroke_matches;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use crossterm::event::MouseButton;
use crossterm::event::MouseEvent;
use crossterm::event::MouseEventKind;
use ratatui::layout::Position as ScreenPosition;

use super::*;

pub(crate) enum ViewAction {
    Changed,
    ExitSelectMode,
    Copy(String),
    CopyOnSelect(String),
    PrimarySelection(String),
    CopyAndFollow(String),
    OpenLink(String),
}

/// Transcript jumps shared with input routing so legacy terminals preserve their Alt modifier.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum JumpTarget {
    Beginning,
    Latest,
}

impl JumpTarget {
    /// Include the Alt alternative for terminals that do not send Ctrl+Home/End.
    pub(crate) fn hint_label(self) -> String {
        let (control, alternate) = match self {
            Self::Beginning => (KeyCode::Home, KeyCode::Char('<')),
            Self::Latest => (KeyCode::End, KeyCode::Char('>')),
        };
        let alternate = crate::key_hint::alt(alternate).display_label();
        format!(
            "{alternate}/{}",
            crate::key_hint::ctrl(control).display_label()
        )
    }

    pub(crate) fn from_key(key: KeyEvent) -> Option<Self> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Home, KeyModifiers::CONTROL) => Some(Self::Beginning),
            (KeyCode::End, KeyModifiers::CONTROL) => Some(Self::Latest),
            // Zellij can omit the shifted alternate character from enhanced key events.
            (KeyCode::Char(','), modifiers)
                if modifiers == (KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                Some(Self::Beginning)
            }
            (KeyCode::Char('.'), modifiers)
                if modifiers == (KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                Some(Self::Latest)
            }
            // Terminals differ on whether shifted punctuation retains the Shift modifier.
            (KeyCode::Char('<'), modifiers)
                if modifiers.difference(KeyModifiers::SHIFT) == KeyModifiers::ALT =>
            {
                Some(Self::Beginning)
            }
            (KeyCode::Char('>'), modifiers)
                if modifiers.difference(KeyModifiers::SHIFT) == KeyModifiers::ALT =>
            {
                Some(Self::Latest)
            }
            _ => None,
        }
    }
}

impl TranscriptView {
    /// Automatic copies may deselect but still publish PRIMARY, so retain their source.
    pub(crate) fn selection_copy(&self, action: &ViewAction) -> SelectionCopy {
        match action {
            ViewAction::CopyOnSelect(_) => SelectionCopy::on_select(
                /*clipboard*/ true,
                self.primary_selection,
                self.copy_on_select_clear_selection,
            ),
            ViewAction::PrimarySelection(_) => SelectionCopy::on_select(
                /*clipboard*/ false, /*primary*/ true, /*clear_selection*/ false,
            ),
            ViewAction::Changed
            | ViewAction::ExitSelectMode
            | ViewAction::Copy(_)
            | ViewAction::CopyAndFollow(_)
            | ViewAction::OpenLink(_) => SelectionCopy::EXPLICIT,
        }
    }

    /// Resolve links in the last rendered transcript, sharing geometry with click activation.
    pub(crate) fn link_at(&self, column: u16, row: u16) -> Option<String> {
        if !self.area.contains(ScreenPosition::new(column, row)) {
            return None;
        }
        let visible = self.visible.get(usize::from(row - self.area.y))?;
        visible.layout.link_at(visible.row, column - self.area.x)
    }

    pub(crate) fn navigate_pager(
        &mut self,
        key: KeyEvent,
        cells: &[Arc<dyn HistoryCell>],
        keymap: &crate::keymap::PagerKeymap,
    ) -> bool {
        if keymap.jump_top.is_pressed(key) {
            self.jump_to_beginning(cells);
            return true;
        }
        if keymap.jump_bottom.is_pressed(key) {
            self.jump_to_latest();
            return true;
        }
        let page = self.area.height.max(/*other*/ 1) as isize;
        let half = (page + 1) / 2;
        let delta = [
            (&keymap.scroll_up, -1),
            (&keymap.scroll_down, 1),
            (&keymap.page_up, -page),
            (&keymap.page_down, page),
            (&keymap.half_page_up, -half),
            (&keymap.half_page_down, half),
        ]
        .into_iter()
        .find_map(|(bindings, delta)| bindings.is_pressed(key).then_some(delta));
        let Some(delta) = delta else {
            return false;
        };
        self.scroll(cells, delta);
        true
    }

    /// A resolved activity action belongs to the view even before the list has focus.
    pub(crate) fn owns_activity_key(&self, key: KeyEvent) -> bool {
        let keymap = &self.disclosure.keymap;
        self.can_focus_activity()
            && (keymap.app.focus_activity.is_pressed(key)
                || (self.is_activity_focused() && keymap.list.action_for(key).is_some()))
    }

    /// Keep fixed gestures, selection and active search editing ahead of configurable chords.
    pub(crate) fn owns_interaction_key(&self, key: KeyEvent, chord_pending: bool) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        let (code, modifiers) = crate::key_hint::normalize_key_parts(key.code, key.modifiers);
        if (code == KeyCode::Char(' ') && modifiers == KeyModifiers::CONTROL)
            || JumpTarget::from_key(key).is_some()
        {
            return true;
        }
        if self.select_mode.is_some() {
            return true;
        }
        if self.selection.is_some() {
            return crate::text_selection::is_copy_key(key)
                || code == KeyCode::Esc
                || (code == KeyCode::Enter && modifiers == KeyModifiers::NONE)
                || (matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                    && matches!(
                        code,
                        KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down
                    ))
                || (modifiers == KeyModifiers::NONE
                    && matches!(code, KeyCode::PageUp | KeyCode::PageDown));
        }
        // Merge-safety anchor: passive Find must yield both strokes of an eligible
        // activity chord. Only a focused activity admits List bindings.
        if self.can_focus_activity() {
            if chord_pending
                || self
                    .disclosure
                    .keymap
                    .chords
                    .bindings
                    .iter()
                    .any(|binding| {
                        let active = match (binding.action.context, binding.action.action) {
                            (KeymapContext::Global, "focus_activity") => true,
                            (KeymapContext::List, _) => self.is_activity_focused(),
                            _ => false,
                        };
                        active && chord_stroke_matches(binding.chord.prefix, key)
                    })
            {
                return false;
            }
            if self.owns_activity_key(key) {
                return true;
            }
        }
        self.search.is_active()
            && (code == KeyCode::Esc
                || (code == KeyCode::Enter
                    && (self.is_search_editing() || modifiers == KeyModifiers::NONE))
                || (modifiers == KeyModifiers::NONE
                    && matches!(code, KeyCode::PageUp | KeyCode::PageDown))
                || (modifiers == KeyModifiers::CONTROL
                    && matches!(code, KeyCode::Char('c' | 'n' | 'p'))))
    }

    pub(crate) fn handle_key(
        &mut self,
        key: KeyEvent,
        cells: &[Arc<dyn HistoryCell>],
    ) -> Option<ViewAction> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if self.select_mode.is_some() {
            if self.is_search_editing() {
                let (code, modifiers) =
                    crate::key_hint::normalize_key_parts(key.code, key.modifiers);
                let accepting = code == KeyCode::Enter && modifiers == KeyModifiers::NONE;
                let cancelling = code == KeyCode::Esc
                    || (code == KeyCode::Char('c') && modifiers == KeyModifiers::CONTROL);
                if self.handle_search_key(key, cells) {
                    if accepting && self.search.is_reading() {
                        self.accept_search_into_select_mode(cells);
                    } else if cancelling {
                        self.restore_select_search_origin();
                    }
                    return Some(ViewAction::Changed);
                }
            }
            return self
                .handle_select_mode_key(key, cells)
                .or(Some(ViewAction::Changed));
        }
        if let Some(action) = self.handle_disclosure_key(key, cells) {
            return Some(action);
        }
        if self.selection.is_some() {
            if let Some(action) = self.handle_selection_key(key, cells) {
                return Some(action);
            }
            self.end_selection(cells);
        }
        let (code, modifiers) = crate::key_hint::normalize_key_parts(key.code, key.modifiers);
        if modifiers == KeyModifiers::CONTROL && code == KeyCode::Char(' ') {
            self.begin_selection(cells, self.area.x, self.area.y, /*clicks*/ 1);
            if let Some(selection) = &mut self.selection {
                selection.dragging = false;
                selection.resume_on_empty = false;
            }
            return Some(ViewAction::Changed);
        }
        if self.handle_search_key(key, cells) {
            return Some(ViewAction::Changed);
        }
        self.handle_scroll_key(key, cells)
    }

    pub(crate) fn handle_mouse(
        &mut self,
        event: MouseEvent,
        cells: &[Arc<dyn HistoryCell>],
    ) -> Option<ViewAction> {
        if !self.is_select_mode() {
            return self.handle_pointer_event(event, cells);
        }
        let endpoint_changed = matches!(
            event.kind,
            MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::Drag(MouseButton::Left)
                | MouseEventKind::Up(MouseButton::Left)
        );
        let before = self
            .selection
            .as_ref()
            .map(|selection| (selection.start, selection.end, selection.unit()));
        let action = self.handle_pointer_event(event, cells);
        let after = self
            .selection
            .as_ref()
            .map(|selection| (selection.start, selection.end, selection.unit()));
        if endpoint_changed && before != after {
            self.adopt_select_mouse_range();
        }
        action
    }

    fn handle_pointer_event(
        &mut self,
        event: MouseEvent,
        cells: &[Arc<dyn HistoryCell>],
    ) -> Option<ViewAction> {
        let point = ScreenPosition::new(event.column, event.row);
        if !self.is_select_mode()
            && event.kind == MouseEventKind::Down(MouseButton::Left)
            && event.modifiers.is_empty()
            && let Some((area, key)) = self.prompt_header_target
            && area.contains(point)
        {
            self.last_click = None;
            if let Some(index) = cells.iter().position(|cell| EntryKey::cell(cell) == key) {
                self.end_selection(cells);
                self.cancel_search();
                self.clear_activity_focus();
                self.jump_to_entry(cells, index);
            }
            return Some(ViewAction::Changed);
        }
        let inside = self.area.contains(point);
        let dragging = self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.dragging);
        if !inside && !dragging {
            return None;
        }
        // Wheel navigation supersedes the last drag position. A real drag event can resume it.
        if matches!(
            event.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) && let Some(selection) = &mut self.selection
        {
            selection.pointer = None;
        }
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let direction = if event.kind == MouseEventKind::ScrollUp {
                    -1.0
                } else {
                    1.0
                };
                if self.pending_mouse_scroll.signum() != direction {
                    self.pending_mouse_scroll = 0.0;
                }
                self.pending_mouse_scroll += direction * self.mouse_scroll_speed;
                // Decimal speeds can land just short of a whole row after repeated addition.
                let rounded = self.pending_mouse_scroll.round();
                if rounded != 0.0 && (self.pending_mouse_scroll - rounded).abs() < 1e-9 {
                    self.pending_mouse_scroll = rounded;
                }
                let rows = self.pending_mouse_scroll as isize;
                self.pending_mouse_scroll = self.pending_mouse_scroll.fract();
                if rows != 0 {
                    self.scroll(cells, rows);
                }
            }
            MouseEventKind::Down(MouseButton::Right) if inside => {
                return self
                    .selected_text(cells)
                    .filter(|text| !text.is_empty())
                    .map(ViewAction::Copy);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                return self.pointer_down(event, cells);
            }
            MouseEventKind::Drag(MouseButton::Left) if dragging => {
                self.extend_selection(event.column, event.row);
            }
            MouseEventKind::Up(MouseButton::Left) if dragging => {
                // Open only a stationary click. Dragging back to the origin is still selection,
                // and wheel scrolling clears the pointer even when it cannot move the viewport.
                let link = if !self.is_select_mode() {
                    self.selection.as_mut().and_then(|selection| {
                        (inside
                            && !selection.moved
                            && selection.pointer
                                == Some(ScreenPosition::new(event.column, event.row))
                            && event.modifiers.is_empty())
                        .then(|| selection.pressed_link.take())
                        .flatten()
                    })
                } else {
                    None
                };
                let link = link.filter(|destination| {
                    self.link_at(event.column, event.row).as_ref() == Some(destination)
                });
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|selection| selection.moved && selection.pointer.is_some())
                {
                    self.extend_selection(event.column, event.row);
                }
                self.end_drag();
                let selected = self.selected_text(cells);
                if selected.is_none() {
                    self.end_selection(cells);
                }
                if let Some(link) = link {
                    return Some(ViewAction::OpenLink(link));
                }
                if let Some(text) = selected.filter(|text| !text.is_empty()) {
                    if self.copy_on_select {
                        return Some(ViewAction::CopyOnSelect(text));
                    }
                    if self.primary_selection {
                        return Some(ViewAction::PrimarySelection(text));
                    }
                }
            }
            _ => return None,
        }
        Some(ViewAction::Changed)
    }

    pub(crate) fn handle_selection_key(
        &mut self,
        key: KeyEvent,
        cells: &[Arc<dyn HistoryCell>],
    ) -> Option<ViewAction> {
        if crate::text_selection::is_copy_key(key)
            || (key.modifiers == KeyModifiers::NONE && key.code == KeyCode::Enter)
        {
            return Some(
                self.selected_text(cells)
                    .filter(|text| !text.is_empty())
                    .map_or(ViewAction::Changed, |text| {
                        if key.code == KeyCode::Enter {
                            ViewAction::CopyAndFollow(text)
                        } else {
                            ViewAction::Copy(text)
                        }
                    }),
            );
        }
        if key.code == KeyCode::Esc {
            self.end_selection(cells);
            return Some(ViewAction::Changed);
        }
        if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
            && self.selection_key(cells, key.code)
        {
            return Some(ViewAction::Changed);
        }
        self.handle_scroll_key(key, cells)
    }

    pub(super) fn handle_scroll_key(
        &mut self,
        key: KeyEvent,
        cells: &[Arc<dyn HistoryCell>],
    ) -> Option<ViewAction> {
        let jump = JumpTarget::from_key(key);
        match (key.code, key.modifiers) {
            (KeyCode::PageUp | KeyCode::PageDown, KeyModifiers::NONE) => {
                // Share page-key configuration without taking the pager's typing shortcuts.
                // Full pages retain the main view's existing one-row overlap.
                let keymap = &self.disclosure.keymap.pager;
                let height = self.area.height.max(/*other*/ 1) as isize;
                let page = (height - 1).max(/*other*/ 1);
                let half = (height + 1) / 2;
                let delta = [
                    (&keymap.scroll_up, -1),
                    (&keymap.scroll_down, 1),
                    (&keymap.page_up, -page),
                    (&keymap.page_down, page),
                    (&keymap.half_page_up, -half),
                    (&keymap.half_page_down, half),
                ]
                .into_iter()
                .find_map(|(bindings, delta)| bindings.is_pressed(key).then_some(delta))?;
                self.scroll(cells, delta);
            }
            (KeyCode::Esc, KeyModifiers::NONE) if self.can_return_to_latest() => {
                self.jump_to_latest();
            }
            _ if jump == Some(JumpTarget::Beginning) => {
                self.jump_to_beginning(cells);
            }
            _ if jump == Some(JumpTarget::Latest) => self.jump_to_latest(),
            _ => return None,
        }
        Some(ViewAction::Changed)
    }

    fn pointer_down(
        &mut self,
        event: MouseEvent,
        cells: &[Arc<dyn HistoryCell>],
    ) -> Option<ViewAction> {
        if !self.is_select_mode()
            && event.modifiers.is_empty()
            && self.toggle_disclosure_at(cells, event.column, event.row)
        {
            return Some(ViewAction::Changed);
        }
        self.disclosure.focused = None;
        let visible = self
            .visible
            .get(usize::from(event.row.checked_sub(self.area.y)?))?;
        if !self.is_select_mode()
            && event
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            return self
                .link_at(event.column, event.row)
                .map(ViewAction::OpenLink);
        }
        if event.modifiers == KeyModifiers::SHIFT && self.has_selection_range() {
            self.last_click = None;
            self.extend_selection(event.column, event.row);
            if let Some(selection) = &mut self.selection {
                selection.dragging = true;
                selection.pressed_link = None;
            }
            return Some(ViewAction::Changed);
        }
        let clicks =
            crate::text_selection::click_count(&mut self.last_click, event.column, event.row);
        if clicks >= 2
            && visible
                .layout
                .position_at(visible.row, event.column.saturating_sub(self.area.x))
                == visible.layout.position_at(visible.row, u16::MAX)
        {
            return None;
        }
        let link = (!self.is_select_mode() && clicks == 1 && event.modifiers.is_empty())
            .then(|| self.link_at(event.column, event.row))
            .flatten();
        self.begin_selection(cells, event.column, event.row, clicks);
        if let Some(selection) = &mut self.selection {
            selection.pressed_link = link;
        }
        Some(ViewAction::Changed)
    }
}

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "right_click_copy_tests.rs"]
mod right_click_copy_tests;
