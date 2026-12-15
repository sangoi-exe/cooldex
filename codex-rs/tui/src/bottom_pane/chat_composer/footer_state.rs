//! Footer and status-row presentation state for the chat composer.
//! Owners schedule flash expiry redraws; replacing a draft clears its flash.
//! One resolved layout supplies the input, popup, and hint rectangles to each consumer.
//! Slash-command and unified mention suggestions preserve passive footer content while keeping input.
//! A pending quit contributes a derived release hint without changing stored footer state.
//! Warning notices use the passive hint row, including while typing, and yield to input controls.
//! Shortcut help occupies the space above the composer and keeps its close hint on the final row.

use std::time::Instant;

use super::super::footer::footer_height;
use super::super::footer::reset_mode_after_activity;
use super::ActivePopup;
use crate::bottom_pane::footer::FooterKeyHints;
use crate::bottom_pane::footer::FooterProps;
use crate::bottom_pane::footer_content::FooterContent;
use crate::key_hint;
use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::text::Text;

use crate::bottom_pane::footer::FooterMode;
use crate::bottom_pane::footer::GoalStatusIndicator;
use crate::key_hint::KeyBinding;
use crate::key_hint::ShortcutHint;
use std::time::Duration;

/// Resolved rectangles shared by painting and cursor placement, without retained layout state.
pub(super) struct ComposerLayout {
    pub(super) composer: Rect,
    pub(super) remote_images: Rect,
    pub(super) thumbnails: Rect,
    pub(super) textarea: Rect,
    pub(super) popup: Rect,
    pub(super) footer: Rect,
}

/// The transcript pager's footer text and optional search cursor.
pub(crate) struct TranscriptFooter {
    pub(crate) text: Text<'static>,
    pub(crate) cursor_column: Option<u16>,
}

/// A borrowed presentation shared by measurement, painting, and cursor placement.
#[derive(Clone, Copy, Default)]
pub(crate) struct ComposerRenderOptions<'a> {
    pub(crate) image_previews: Option<&'a crate::transcript_image::composer::ComposerImages>,
    pub(crate) warning_count: usize,
    pub(crate) textarea_right_reserve: u16,
}

impl super::ChatComposer {
    // Merge-safety anchor: the image-paste hint uses the same App-effective contexts as key dispatch.
    pub(crate) fn image_paste_hint_for_host(
        &self,
        host: Option<crate::tui::VscodeDetection>,
    ) -> Option<ShortcutHint> {
        let key = crate::clipboard_paste::image_paste_shortcut_for(host);
        let (code, modifiers) = key.parts();
        self.footer
            .image_paste_keymap
            .allows_image_paste(
                crossterm::event::KeyEvent::new(code, modifiers),
                self.footer.image_paste_contexts,
            )
            .then_some(key.into())
    }

    pub(super) fn footer_props(&self) -> FooterProps {
        let mode = self.footer_mode();
        // Merge-safety anchor: Linux test overrides are read only for shortcut help;
        // production footer rendering retains runtime WSL detection.
        let is_wsl = {
            #[cfg(target_os = "linux")]
            {
                if mode != FooterMode::ShortcutOverlay {
                    false
                } else {
                    #[cfg(test)]
                    if let Some(is_wsl) = self.shortcut_overlay_wsl_override {
                        self.shortcut_overlay_wsl_override_reads.set(
                            self.shortcut_overlay_wsl_override_reads
                                .get()
                                .saturating_add(1),
                        );
                        is_wsl
                    } else {
                        crate::clipboard_paste::is_probably_wsl()
                    }
                    #[cfg(not(test))]
                    crate::clipboard_paste::is_probably_wsl()
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                false
            }
        };

        FooterProps {
            mode,
            esc_backtrack_hint: self.footer.esc_backtrack_hint,
            is_task_running: self.is_task_running,
            queue_submissions: self.queue_submissions,
            quit_shortcut_key: self.footer.quit_shortcut_key,
            #[cfg(test)]
            is_wsl,
            status_line_value: self.footer.status_line_value.clone(),
            status_line_enabled: self.footer.status_line_enabled,
            key_hints: FooterKeyHints {
                paste_image: {
                    #[cfg(test)]
                    let host = if self.shortcut_overlay_wsl_override == Some(true) {
                        Some(crate::tui::VscodeDetection::Other)
                    } else {
                        is_wsl.then(crate::tui::detect_vscode_terminal)
                    };
                    #[cfg(not(test))]
                    let host = is_wsl.then(crate::tui::detect_vscode_terminal);
                    self.image_paste_hint_for_host(host)
                },
                agents: self
                    .agents_navigation_available()
                    .then_some(key_hint::plain(KeyCode::Left).into()),
                toggle_shortcuts: self.footer.toggle_shortcuts_key,
                queue: self.footer.queue_key,
                insert_newline: self.footer.insert_newline_key,
                external_editor: self.footer.external_editor_key,
                edit_previous: Some(key_hint::plain(KeyCode::Esc).into()),
                show_transcript: self.footer.show_transcript_key,
                find_transcript: self.footer.find_transcript_key,
                focus_activity: self.footer.focus_activity_key,
                history_search: self.footer.history_search_key,
                reasoning_down: self.footer.reasoning_down_key,
                reasoning_up: self.footer.reasoning_up_key,
                toggle_voice: self
                    .footer
                    .toggle_voice_key
                    .filter(|_| self.voice_command_enabled && !self.side_conversation_active),
            },
            active_agent_label: self.footer.active_agent_label.clone(),
        }
    }

    /// Resolve the effective footer mode via a small priority waterfall.
    ///
    /// The base mode is derived solely from whether the composer is empty:
    /// `ComposerEmpty` iff empty, otherwise `ComposerHasDraft`. Transient
    /// modes (Esc hint, overlay, quit reminder) can override that base when
    /// their conditions are active.
    pub(super) fn footer_mode(&self) -> FooterMode {
        if self.history_search.is_some() || self.draft.textarea.vim_query().is_some() {
            return FooterMode::HistorySearch;
        }

        let base_mode = if self.is_empty() {
            FooterMode::ComposerEmpty
        } else {
            FooterMode::ComposerHasDraft
        };

        match self.footer.mode {
            FooterMode::HistorySearch => FooterMode::HistorySearch,
            FooterMode::EscHint => FooterMode::EscHint,
            FooterMode::ShortcutOverlay => FooterMode::ShortcutOverlay,
            FooterMode::QuitShortcutReminder if self.quit_shortcut_hint_visible() => {
                FooterMode::QuitShortcutReminder
            }
            FooterMode::ComposerEmpty | FooterMode::ComposerHasDraft
                if self.quit_shortcut_hint_visible() =>
            {
                FooterMode::QuitShortcutReminder
            }
            FooterMode::QuitShortcutReminder => base_mode,
            FooterMode::ComposerEmpty | FooterMode::ComposerHasDraft => base_mode,
        }
    }

    /// Override the footer hint items displayed beneath the composer. Passing
    /// `None` restores the default shortcut footer.
    pub(crate) fn set_footer_hint_override(&mut self, items: Option<Vec<(String, String)>>) {
        self.footer.hint_override = items;
    }

    /// Show the transient "press again to quit" hint for `key`.
    ///
    /// The owner (`BottomPane`/`ChatWidget`) is responsible for scheduling a
    /// redraw after [`super::super::QUIT_SHORTCUT_TIMEOUT`] so the hint can disappear
    /// even when the UI is otherwise idle.
    pub fn show_quit_shortcut_hint(&mut self, key: KeyBinding, has_focus: bool) {
        self.footer.quit_shortcut_expires_at = Instant::now()
            .checked_add(super::super::QUIT_SHORTCUT_TIMEOUT)
            .or_else(|| Some(Instant::now()));
        self.footer.quit_shortcut_key = key;
        self.footer.mode = FooterMode::QuitShortcutReminder;
        self.set_has_focus(has_focus);
    }

    /// Clear the "press again to quit" hint immediately.
    ///
    /// Key routing calls this before dispatching ordinary input, so unrelated footer modes
    /// such as shortcut help must remain available to their own toggle handlers.
    pub fn clear_quit_shortcut_hint(&mut self, has_focus: bool) {
        self.footer.quit_shortcut_expires_at = None;
        if self.footer.mode == FooterMode::QuitShortcutReminder {
            self.footer.mode = reset_mode_after_activity(self.footer.mode);
        }
        self.set_has_focus(has_focus);
    }

    /// Whether the quit shortcut hint should currently be shown.
    ///
    /// This is time-based rather than event-based: it may become false without
    /// any additional user input, so the UI schedules a redraw when the hint
    /// expires.
    pub(crate) fn quit_shortcut_hint_visible(&self) -> bool {
        self.footer
            .quit_shortcut_expires_at
            .is_some_and(|expires_at| Instant::now() < expires_at)
    }

    pub(super) fn custom_footer_height(&self) -> Option<u16> {
        if self.draft.textarea.vim_query().is_some() || self.footer.flash_visible() {
            return Some(1);
        }
        self.footer
            .hint_override
            .as_ref()
            .map(|items| if items.is_empty() { 0 } else { 1 })
    }

    pub(crate) fn shortcut_overlay_visible(&self) -> bool {
        self.footer_mode() == FooterMode::ShortcutOverlay
            && matches!(self.popups.active, ActivePopup::None)
            && self.custom_footer_height().is_none()
    }

    pub(super) fn footer_hint_height(&self, width: u16, options: ComposerRenderOptions<'_>) -> u16 {
        if self.show_warning_notice(options) || self.shortcut_overlay_visible() {
            return 1;
        }
        self.custom_footer_height()
            .unwrap_or_else(|| footer_height(&self.footer_props(), width))
    }

    pub(crate) fn footer_flash_delay(&self) -> Option<Duration> {
        self.footer
            .flash
            .as_ref()
            .and_then(|flash| flash.expires_at.checked_duration_since(Instant::now()))
    }

    pub(crate) fn show_footer_flash(&mut self, line: Line<'static>, duration: Duration) {
        self.footer.show_flash(line, duration);
    }
}

pub(super) struct FooterState {
    pub(super) image_paste_keymap: crate::keymap::RuntimeKeymap,
    pub(super) image_paste_contexts: crate::keymap::KeymapContextSet,
    pub(super) quit_shortcut_expires_at: Option<Instant>,
    pub(super) quit_shortcut_key: KeyBinding,
    pub(super) esc_backtrack_hint: bool,
    pub(super) use_shift_enter_hint: bool,
    pub(super) mode: FooterMode,
    pub(super) hint_override: Option<Vec<(String, String)>>,
    pub(super) flash: Option<FooterFlash>,
    pub(super) context_window_percent: Option<i64>,
    pub(super) context_window_used_tokens: Option<i64>,
    pub(super) context_window_pending: bool,
    pub(super) goal_status_indicator: Option<GoalStatusIndicator>,
    pub(super) ide_context_active: bool,
    pub(super) status_line_value: Option<FooterContent>,
    pub(super) status_line_enabled: bool,
    pub(super) side_conversation_context_label: Option<String>,
    pub(super) active_agent_label: Option<String>,
    pub(super) external_editor_key: Option<ShortcutHint>,
    pub(super) show_transcript_key: Option<ShortcutHint>,
    pub(super) show_warnings_key: Option<ShortcutHint>,
    pub(super) warning_notice_area: std::cell::Cell<Option<Rect>>,
    pub(super) find_transcript_key: Option<ShortcutHint>,
    pub(super) focus_activity_key: Option<ShortcutHint>,
    pub(super) insert_newline_key: Option<ShortcutHint>,
    pub(super) queue_key: Option<ShortcutHint>,
    pub(super) toggle_shortcuts_key: Option<ShortcutHint>,
    pub(super) history_search_key: Option<ShortcutHint>,
    pub(super) reasoning_down_key: Option<ShortcutHint>,
    pub(super) reasoning_up_key: Option<ShortcutHint>,
    pub(super) toggle_voice_key: Option<ShortcutHint>,
}

#[derive(Clone, Debug)]
pub(super) struct FooterFlash {
    pub(super) line: Line<'static>,
    pub(super) expires_at: Instant,
}

impl FooterState {
    pub(super) fn flash_visible(&self) -> bool {
        self.flash
            .as_ref()
            .is_some_and(|flash| Instant::now() < flash.expires_at)
    }

    pub(super) fn show_flash(&mut self, line: Line<'static>, duration: Duration) {
        let expires_at = Instant::now()
            .checked_add(duration)
            .unwrap_or_else(Instant::now);
        self.flash = Some(FooterFlash { line, expires_at });
    }
}
