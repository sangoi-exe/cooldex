//! The bottom-pane footer renders transient hints and context indicators.
//!
//! The footer is pure rendering: it measures and paints selected content without mutating state.
//! It intentionally does not decide *which* footer content should be shown; that is owned by the
//! `ChatComposer` (which selects a `FooterMode`) and by higher-level state machines like
//! `ChatWidget` (which decides when quit/interrupt is allowed).
//!
//! The shortcut reference lives in `shortcut_overlay`; its responsive layout is shared by
//! footer measurement and rendering so resizing does not clip a differently measured layout.
//!
//! Some footer content is time-based rather than event-based, such as the "press again to quit"
//! hint. The owning widgets schedule redraws so time-based hints can expire even if the UI is
//! otherwise idle.
//!
//! Terminology used in this module:
//! - "status line" means the configurable contextual row built from `/statusline` items such as
//!   model, git branch, and context usage.
//! - "instructional footer" means a row that tells the user what to do next, such as quit
//!   confirmation, shortcut help, or queue hints.
//! - "contextual footer" means the footer is free to show ambient context instead of an
//!   instruction. In that state, the footer may render the configured status line, the active
//!   agent label, side-conversation state, or some combination of those.
//!
//! Single-line collapse overview:
//! 1. The composer decides the current `FooterMode` and hint flags, then calls
//!    `single_line_footer_layout` for the base single-line modes.
//! 2. `single_line_footer_layout` applies the width-based fallback rules:
//!    (If this description is hard to follow, just try it out by resizing
//!    your terminal width; these rules were built out of trial and error.)
//!    - Start with the fullest left-side hint plus the right-side context.
//!    - When the queue hint is active, prefer keeping that queue hint visible,
//!      even if it means dropping the right-side context earlier; the queue
//!      hint may also be shortened before it is removed.
//!    - If the remaining hint cannot fit, fall back to no left-side footer.
//! 3. The composer renders the chosen line, the default `FooterProps` mapping, or no left content.
pub(crate) mod footer_content;

use self::footer_content::FooterContent;
use super::shortcut_overlay;
use super::status_line_style::STATUS_LINE_SEPARATOR;
use crate::key_hint;
use crate::key_hint::KeyBinding;
use crate::key_hint::ShortcutHint;
use crate::render::line_utils::prefix_lines;
use crate::status::format_tokens_compact;
use crate::style::secondary_text_style;
use crate::terminal_hyperlinks::HyperlinkLine;
use crate::ui_consts::FOOTER_INDENT_COLS;
use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Styled;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Widget;

/// The rendering inputs for the footer area under the composer.
///
/// Callers are expected to construct `FooterProps` from higher-level state (`ChatComposer`,
/// `BottomPane`, and `ChatWidget`) and pass it to the footer content and layout helpers. The
/// footer treats these values as authoritative and does not attempt to infer missing state
/// (for example, it does not query whether a task is running).
#[derive(Clone, Debug)]
pub(crate) struct FooterProps {
    pub(crate) mode: FooterMode,
    pub(crate) esc_backtrack_hint: bool,
    pub(crate) is_task_running: bool,
    pub(crate) queue_submissions: bool,
    #[cfg(test)]
    pub(crate) is_wsl: bool,
    /// Which key the user must press again to quit.
    ///
    /// This is rendered when `mode` is `FooterMode::QuitShortcutReminder`.
    pub(crate) quit_shortcut_key: KeyBinding,
    pub(crate) status_line_value: Option<FooterContent>,
    pub(crate) status_line_enabled: bool,
    pub(crate) key_hints: FooterKeyHints,
    /// Active thread label shown when the footer is rendering contextual information instead of an
    /// instructional hint.
    ///
    /// When both this label and the configured status line are available, they are rendered on the
    /// same row separated by ` · `.
    pub(crate) active_agent_label: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GoalStatusIndicator {
    Active { usage: Option<String> },
    Paused,
    Blocked,
    UsageLimited,
    BudgetLimited { usage: Option<String> },
    Complete { usage: Option<String> },
}

const FOOTER_CONTEXT_GAP_COLS: u16 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FooterKeyHints {
    pub(crate) paste_image: Option<ShortcutHint>,
    pub(crate) agents: Option<ShortcutHint>,
    pub(crate) toggle_shortcuts: Option<ShortcutHint>,
    pub(crate) queue: Option<ShortcutHint>,
    pub(crate) insert_newline: Option<ShortcutHint>,
    pub(crate) external_editor: Option<ShortcutHint>,
    pub(crate) edit_previous: Option<ShortcutHint>,
    pub(crate) show_transcript: Option<ShortcutHint>,
    pub(crate) find_transcript: Option<ShortcutHint>,
    pub(crate) focus_activity: Option<ShortcutHint>,
    pub(crate) history_search: Option<ShortcutHint>,
    pub(crate) reasoning_down: Option<ShortcutHint>,
    pub(crate) reasoning_up: Option<ShortcutHint>,
    pub(crate) toggle_voice: Option<ShortcutHint>,
}

impl FooterKeyHints {
    #[cfg(test)]
    pub(crate) fn default_bindings() -> Self {
        Self {
            paste_image: Some(key_hint::ctrl(KeyCode::Char('v')).into()),
            agents: None,
            toggle_shortcuts: Some(key_hint::plain(KeyCode::Char('?')).into()),
            queue: Some(key_hint::plain(KeyCode::Tab).into()),
            insert_newline: Some(key_hint::ctrl(KeyCode::Char('j')).into()),
            external_editor: Some(key_hint::ctrl(KeyCode::Char('g')).into()),
            edit_previous: Some(key_hint::plain(KeyCode::Esc).into()),
            show_transcript: Some(key_hint::ctrl(KeyCode::Char('t')).into()),
            find_transcript: Some(key_hint::plain(KeyCode::F(3)).into()),
            focus_activity: Some(key_hint::plain(KeyCode::F(4)).into()),
            history_search: Some(key_hint::ctrl(KeyCode::Char('r')).into()),
            reasoning_down: Some(key_hint::alt(KeyCode::Char(',')).into()),
            reasoning_up: Some(key_hint::alt(KeyCode::Char('.')).into()),
            toggle_voice: Some(key_hint::plain(KeyCode::F(8)).into()),
        }
    }
}

/// Selects which footer content is rendered.
///
/// The current mode is owned by `ChatComposer`, which may override it based on transient state
/// (for example, showing `QuitShortcutReminder` only while its timer is active).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FooterMode {
    /// Single-line query prompt for history recall or Vim buffer search.
    HistorySearch,
    /// Transient "press again to quit" reminder (Ctrl+C/Ctrl+D).
    QuitShortcutReminder,
    /// Multi-line shortcut overlay shown after pressing `?`.
    ShortcutOverlay,
    /// Transient "press Esc again" hint shown after the first Esc while idle.
    EscHint,
    /// Base single-line footer when the composer is empty.
    ComposerEmpty,
    /// Base single-line footer when the composer contains a draft.
    ///
    /// The shortcuts hint is suppressed here; when a task is running, this
    /// mode can show the queue hint instead.
    ComposerHasDraft,
}

pub(crate) fn toggle_shortcut_mode(
    current: FooterMode,
    ctrl_c_hint: bool,
    is_empty: bool,
) -> FooterMode {
    if ctrl_c_hint && matches!(current, FooterMode::QuitShortcutReminder) {
        return current;
    }

    let base_mode = if is_empty {
        FooterMode::ComposerEmpty
    } else {
        FooterMode::ComposerHasDraft
    };

    match current {
        FooterMode::ShortcutOverlay | FooterMode::QuitShortcutReminder => base_mode,
        _ => FooterMode::ShortcutOverlay,
    }
}

pub(crate) fn esc_hint_mode(current: FooterMode, is_task_running: bool) -> FooterMode {
    if is_task_running {
        current
    } else {
        FooterMode::EscHint
    }
}

pub(crate) fn reset_mode_after_activity(current: FooterMode) -> FooterMode {
    match current {
        FooterMode::EscHint
        | FooterMode::ShortcutOverlay
        | FooterMode::QuitShortcutReminder
        | FooterMode::HistorySearch
        | FooterMode::ComposerHasDraft => FooterMode::ComposerEmpty,
        other => other,
    }
}

pub(crate) fn footer_height(props: &FooterProps, width: u16) -> u16 {
    match props.mode {
        FooterMode::ShortcutOverlay => {
            shortcut_overlay::lines(props, width.saturating_sub(FOOTER_INDENT_COLS as u16)).len()
                as u16
        }
        FooterMode::ComposerEmpty
        | FooterMode::ComposerHasDraft
        | FooterMode::HistorySearch
        | FooterMode::QuitShortcutReminder
        | FooterMode::EscHint => 1,
    }
}

/// Render a single precomputed footer line.
pub(crate) fn render_footer_line(area: Rect, buf: &mut Buffer, line: Line<'static>) {
    Paragraph::new(prefix_lines(
        vec![line],
        " ".repeat(FOOTER_INDENT_COLS).into(),
        " ".repeat(FOOTER_INDENT_COLS).into(),
    ))
    .render(area, buf);
}

/// Render footer content directly from `FooterProps`.
///
/// This is intentionally not part of the width-based collapse/fallback logic.
/// Transient instructional states (shortcut overlay, Esc hint, quit reminder)
/// prioritize "what to do next" instructions. When collapse logic has already
/// chosen a specific single line, prefer `render_footer_line`.
pub(crate) fn render_footer_from_props(
    area: Rect,
    buf: &mut Buffer,
    props: &FooterProps,
    show_shortcuts_hint: bool,
    show_queue_hint: bool,
) {
    if props.mode == FooterMode::ShortcutOverlay {
        shortcut_overlay::render(props, inset_footer_hint_area(area), buf);
        return;
    }
    Paragraph::new(prefix_lines(
        footer_from_props_lines(props, show_shortcuts_hint, show_queue_hint),
        " ".repeat(FOOTER_INDENT_COLS).into(),
        " ".repeat(FOOTER_INDENT_COLS).into(),
    ))
    .render(area, buf);
}

pub(crate) fn left_fits(area: Rect, left_width: u16) -> bool {
    let max_width = area.width.saturating_sub(FOOTER_INDENT_COLS as u16);
    left_width <= max_width
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SummaryHintKind {
    None,
    Shortcuts,
    QueueMessage,
    QueueShort,
}

fn left_side_line(hint: SummaryHintKind, key_hints: FooterKeyHints) -> Line<'static> {
    let mut line = Line::from("");
    match hint {
        SummaryHintKind::None => {}
        SummaryHintKind::Shortcuts => {
            if let Some(key) = key_hints.agents {
                line.extend(key.spans());
                line.push_span(" for agents".set_style(secondary_text_style()));
                if key_hints.toggle_shortcuts.is_some() {
                    line.push_span(" · ".set_style(secondary_text_style()));
                }
            }
            if let Some(key) = key_hints.toggle_shortcuts {
                line.extend(key.spans());
                line.push_span(" for shortcuts".set_style(secondary_text_style()));
            }
        }
        SummaryHintKind::QueueMessage => {
            if let Some(key) = key_hints.queue {
                line.extend(key.spans());
                line.push_span(" to queue message".set_style(secondary_text_style()));
            }
        }
        SummaryHintKind::QueueShort => {
            if let Some(key) = key_hints.queue {
                line.extend(key.spans());
                line.push_span(" to queue".set_style(secondary_text_style()));
            }
        }
    };

    line
}

pub(crate) enum SummaryLeft {
    Default,
    Custom(Line<'static>),
    None,
}

/// Compute the single-line footer layout and whether the right-side context
/// indicator can be shown alongside it.
pub(crate) fn single_line_footer_layout(
    area: Rect,
    context_width: u16,
    show_shortcuts_hint: bool,
    show_queue_hint: bool,
    key_hints: FooterKeyHints,
) -> (SummaryLeft, bool) {
    let hint_kind = if show_queue_hint {
        SummaryHintKind::QueueMessage
    } else if show_shortcuts_hint {
        SummaryHintKind::Shortcuts
    } else {
        SummaryHintKind::None
    };
    let default_line = left_side_line(hint_kind, key_hints);
    let default_width = default_line.width() as u16;
    if default_width > 0 && can_show_left_with_context(area, default_width, context_width) {
        return (SummaryLeft::Default, true);
    }

    if show_shortcuts_hint && key_hints.agents.is_some() {
        let compact_line = left_side_line(
            hint_kind,
            FooterKeyHints {
                toggle_shortcuts: None,
                ..key_hints
            },
        );
        if can_show_left_with_context(area, compact_line.width() as u16, context_width) {
            return (SummaryLeft::Custom(compact_line), true);
        }
    }
    if show_queue_hint {
        let short_line = left_side_line(SummaryHintKind::QueueShort, key_hints);
        let short_width = short_line.width() as u16;
        if short_width > 0 && can_show_left_with_context(area, short_width, context_width) {
            return (SummaryLeft::Custom(short_line), true);
        }
        if default_width > 0 && left_fits(area, default_width) {
            return (SummaryLeft::Default, false);
        }
        if short_width > 0 && left_fits(area, short_width) {
            return (SummaryLeft::Custom(short_line), false);
        }
    }

    (SummaryLeft::None, true)
}

pub(crate) fn goal_status_indicator_line(
    indicator: Option<&GoalStatusIndicator>,
) -> Option<Line<'static>> {
    let indicator = indicator?;
    let label = match indicator {
        GoalStatusIndicator::Active { usage } => {
            if let Some(usage) = usage {
                format!("Pursuing goal ({usage})")
            } else {
                "Pursuing goal".to_string()
            }
        }
        GoalStatusIndicator::Paused => "Goal paused (/goal resume)".to_string(),
        GoalStatusIndicator::Blocked => "Goal stalled (/goal resume)".to_string(),
        GoalStatusIndicator::UsageLimited => "Goal hit usage limits (/goal resume)".to_string(),
        GoalStatusIndicator::BudgetLimited { usage } => {
            if let Some(usage) = usage {
                format!("Goal unmet ({usage})")
            } else {
                "Goal abandoned".to_string()
            }
        }
        GoalStatusIndicator::Complete { usage } => {
            if let Some(usage) = usage {
                format!("Goal achieved ({usage})")
            } else {
                "Goal achieved".to_string()
            }
        }
    };

    Some(Line::from(vec![Span::from(label).magenta()]))
}

// Merge-safety anchor: Goal and IDE status remain independent of the retired Plan-mode indicator.
pub(crate) fn status_line_right_indicator_line(
    goal_status_indicator: Option<&GoalStatusIndicator>,
    ide_context_active: bool,
) -> Option<Line<'static>> {
    let primary_indicator = goal_status_indicator_line(goal_status_indicator);
    let ide_context_indicator = ide_context_active.then(|| Line::from(vec!["IDE context".cyan()]));
    let mut line: Option<Line<'static>> = None;

    for indicator in [primary_indicator, ide_context_indicator]
        .into_iter()
        .flatten()
    {
        if let Some(line) = line.as_mut() {
            line.push_span(" · ".set_style(secondary_text_style()));
            for span in indicator.spans {
                line.push_span(span);
            }
        } else {
            line = Some(indicator);
        }
    }

    line
}

pub(crate) fn side_conversation_context_line(label: &str) -> Line<'static> {
    let mut line = Line::default();
    let rest = if let Some(rest) = label.strip_prefix("Side ") {
        line.extend(["Side".magenta().bold(), " ".into()]);
        rest
    } else {
        label
    };
    for (index, part) in rest.split(" · ").enumerate() {
        if index > 0 {
            line.push_span(" · ".set_style(secondary_text_style()));
        }
        if let Some((keys, action)) = [" to switch", " to close", " for side"]
            .into_iter()
            .find_map(|action| part.strip_suffix(action).map(|keys| (keys, action)))
        {
            line.extend(key_hint::key_label_spans(keys));
            line.push_span(action.set_style(secondary_text_style()));
        } else {
            line.push_span(part.to_owned().magenta());
        }
    }
    line
}

fn right_aligned_x(area: Rect, content_width: u16) -> Option<u16> {
    if area.is_empty() {
        return None;
    }

    let right_padding = FOOTER_INDENT_COLS as u16;
    let max_width = area.width.saturating_sub(right_padding);
    if content_width == 0 || max_width == 0 {
        return None;
    }

    if content_width >= max_width {
        return Some(area.x.saturating_add(right_padding));
    }

    Some(
        area.x
            .saturating_add(area.width)
            .saturating_sub(content_width)
            .saturating_sub(right_padding),
    )
}

pub(crate) fn max_left_width_for_right(area: Rect, right_width: u16) -> Option<u16> {
    let context_x = right_aligned_x(area, right_width)?;
    let left_start = area.x + FOOTER_INDENT_COLS as u16;

    // minimal one column gap between left and right
    let gap = FOOTER_CONTEXT_GAP_COLS;

    if context_x <= left_start + gap {
        return Some(0);
    }

    Some(context_x.saturating_sub(left_start + gap))
}

pub(crate) fn can_show_left_with_context(area: Rect, left_width: u16, context_width: u16) -> bool {
    let Some(context_x) = right_aligned_x(area, context_width) else {
        return true;
    };
    if left_width == 0 {
        return true;
    }
    left_width
        <= context_x
            .saturating_sub(area.x)
            .saturating_sub(FOOTER_INDENT_COLS as u16 + FOOTER_CONTEXT_GAP_COLS)
}

pub(crate) fn render_context_right(area: Rect, buf: &mut Buffer, line: &Line<'static>) {
    if area.is_empty() {
        return;
    }

    let context_width = line.width() as u16;
    let Some(mut x) = right_aligned_x(area, context_width) else {
        return;
    };
    let y = area.y + area.height.saturating_sub(1);
    let max_x = area.x.saturating_add(area.width);

    for span in &line.spans {
        if x >= max_x {
            break;
        }
        let span_width = span.width() as u16;
        if span_width == 0 {
            continue;
        }
        let remaining = max_x.saturating_sub(x);
        let draw_width = span_width.min(remaining);
        buf.set_span(x, y, span, draw_width);
        x = x.saturating_add(span_width);
    }
}

pub(crate) fn inset_footer_hint_area(mut area: Rect) -> Rect {
    if area.width > 2 {
        area.x += 2;
        area.width = area.width.saturating_sub(2);
    }
    area
}

pub(crate) fn render_footer_hint_items(area: Rect, buf: &mut Buffer, items: &[(String, String)]) {
    if items.is_empty() {
        return;
    }

    footer_hint_items_line(items).render(inset_footer_hint_area(area), buf);
}

/// Map `FooterProps` to footer lines without width-based collapse.
///
/// This is the canonical FooterMode-to-text mapping. It powers transient,
/// instructional states (shortcut overlay, Esc hint, quit reminder) and also
/// the default rendering for base states when collapse is not applied (or when
/// `single_line_footer_layout` returns `SummaryLeft::Default`). Collapse and
/// fallback decisions live in `single_line_footer_layout`; this function only
/// formats the chosen/default content.
fn footer_from_props_lines(
    props: &FooterProps,
    show_shortcuts_hint: bool,
    show_queue_hint: bool,
) -> Vec<Line<'static>> {
    let key_hints = props.key_hints;
    // The configurable status line has its own layout. An agent label by itself still belongs
    // to the ordinary footer flow.
    if shows_passive_footer_line(props) && props.active_agent_label.is_some() {
        return vec![passive_footer_suffix(props, /*has_status*/ false)];
    }
    match props.mode {
        FooterMode::QuitShortcutReminder => {
            vec![quit_shortcut_reminder_line(props.quit_shortcut_key)]
        }
        FooterMode::HistorySearch => {
            vec![Line::from("reverse-i-search: ").set_style(secondary_text_style())]
        }
        FooterMode::ComposerEmpty => {
            let hint = if show_shortcuts_hint {
                SummaryHintKind::Shortcuts
            } else {
                SummaryHintKind::None
            };
            vec![left_side_line(hint, key_hints)]
        }
        FooterMode::ShortcutOverlay => shortcut_overlay::lines(props, u16::MAX),
        FooterMode::EscHint => vec![esc_hint_line(props.esc_backtrack_hint)],
        FooterMode::ComposerHasDraft => {
            let hint = if show_queue_hint {
                SummaryHintKind::QueueMessage
            } else if show_shortcuts_hint {
                SummaryHintKind::Shortcuts
            } else {
                SummaryHintKind::None
            };
            vec![left_side_line(hint, key_hints)]
        }
    }
}

/// Returns the contextual footer row when the footer is not busy showing an instructional hint.
///
/// The returned line may contain the configured status line, the currently viewed agent label, or
/// both combined. Active instructional states such as quit reminders, shortcut overlays, and queue
/// prompts deliberately return `None` so those call-to-action hints stay visible.
pub(crate) fn passive_footer_status_line(props: &FooterProps) -> Option<FooterContent> {
    if !shows_passive_footer_line(props) {
        return None;
    }

    let status = props
        .status_line_value
        .as_ref()
        .filter(|_| props.status_line_enabled);
    let mut line = match status {
        Some(FooterContent::Line(line)) => HyperlinkLine::from(line.clone()),
        Some(FooterContent::HyperlinkLine(line)) => line.clone(),
        Some(content @ FooterContent::Extension { .. }) => return Some(content.clone()),
        None => HyperlinkLine::default(),
    };
    let suffix = passive_footer_suffix(props, status.is_some());
    if status.is_none() && suffix.spans.is_empty() {
        return None;
    }
    if line.width() > 0 && suffix.width() > 0 {
        line.line
            .push_span(STATUS_LINE_SEPARATOR.set_style(secondary_text_style()));
    }
    line.line.spans.extend(suffix.spans);
    Some(FooterContent::HyperlinkLine(line))
}

fn passive_footer_suffix(props: &FooterProps, has_status: bool) -> Line<'static> {
    let mut line = Line::default();
    if let Some(active_agent_label) = &props.active_agent_label {
        line.push_span(active_agent_label.clone().set_style(secondary_text_style()));
    }
    if props.mode == FooterMode::ComposerEmpty
        && let Some(key) = props.key_hints.agents
        && (has_status || !line.spans.is_empty())
    {
        if !line.spans.is_empty() {
            line.push_span(" · ".set_style(secondary_text_style()));
        }
        line.extend(key.spans());
        line.push_span(" for agents".set_style(secondary_text_style()));
    }
    line
}

/// Whether the current footer mode allows contextual information to replace instructional hints.
///
/// In practice this means the composer is idle, or it has a draft but is not currently running a
/// task, so the footer can spend the row on ambient context instead of "what to do next" text.
pub(crate) fn shows_passive_footer_line(props: &FooterProps) -> bool {
    match props.mode {
        FooterMode::ComposerEmpty => true,
        FooterMode::ComposerHasDraft => !props.is_task_running,
        FooterMode::HistorySearch
        | FooterMode::QuitShortcutReminder
        | FooterMode::ShortcutOverlay
        | FooterMode::EscHint => false,
    }
}

/// Whether callers should reserve the dedicated status-line layout for a contextual footer row.
///
/// The dedicated layout exists for the configurable `/statusline` row. An agent label by itself
/// can be rendered by the standard footer flow, so this only becomes `true` when the status line
/// feature is enabled and the current mode allows contextual footer content.
pub(crate) fn uses_passive_footer_status_layout(props: &FooterProps) -> bool {
    props.status_line_enabled && shows_passive_footer_line(props)
}

pub(crate) fn footer_line_width(
    props: &FooterProps,
    show_shortcuts_hint: bool,
    show_queue_hint: bool,
) -> u16 {
    footer_from_props_lines(props, show_shortcuts_hint, show_queue_hint)
        .last()
        .map(|line| line.width() as u16)
        .unwrap_or(0)
}

pub(crate) fn footer_hint_items_width(items: &[(String, String)]) -> u16 {
    if items.is_empty() {
        return 0;
    }
    footer_hint_items_line(items).width() as u16
}

pub(crate) fn footer_hint_items_line(items: &[(String, String)]) -> Line<'static> {
    let mut spans = Vec::with_capacity(items.len() * 4);
    for (idx, (key, label)) in items.iter().enumerate() {
        if idx > 0 {
            spans.push(" · ".set_style(secondary_text_style()));
        }
        spans.extend(key_hint::key_label_spans(key));
        if idx == 0
            && key == "voice"
            && let Some(label) = label.strip_prefix("● ")
        {
            spans.push(" ●".red());
            spans.push(format!(" {label}").set_style(secondary_text_style()));
        } else {
            spans.push(format!(" {label}").set_style(secondary_text_style()));
        }
    }
    Line::from(spans)
}

fn quit_shortcut_reminder_line(key: KeyBinding) -> Line<'static> {
    let mut line = Line::from(key.spans());
    line.push_span(" again to quit".set_style(secondary_text_style()));
    line
}

fn esc_hint_line(esc_backtrack_hint: bool) -> Line<'static> {
    let esc = key_hint::plain(KeyCode::Esc);
    if esc_backtrack_hint {
        let mut line = Line::from(esc.spans());
        line.push_span(" again to edit previous message".set_style(secondary_text_style()));
        line
    } else {
        let mut line = Line::from(esc.spans());
        line.push_span(" ".set_style(secondary_text_style()));
        line.extend(esc.spans());
        line.push_span(" to edit previous message".set_style(secondary_text_style()));
        line
    }
}

pub(crate) fn context_window_line(percent: Option<i64>, used_tokens: Option<i64>) -> Line<'static> {
    if let Some(percent) = percent {
        let percent = percent.clamp(0, 100);
        return Line::from(vec![
            Span::from(format!("{percent}% context left")).set_style(secondary_text_style()),
        ]);
    }

    if let Some(tokens) = used_tokens {
        let used_fmt = format_tokens_compact(tokens);
        return Line::from(vec![
            Span::from(format!("{used_fmt} used")).set_style(secondary_text_style()),
        ]);
    }

    Line::from(vec![
        Span::from("100% context left").set_style(secondary_text_style()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::line_truncation::truncate_line_with_ellipsis_if_overflow;
    use crate::test_backend::VT100Backend;
    use insta::assert_snapshot;
    use pretty_assertions::assert_eq;
    use ratatui::Terminal;
    use ratatui::backend::Backend;
    use ratatui::backend::TestBackend;

    #[test]
    fn voice_live_microphone_indicator_is_red() {
        let line = footer_hint_items_line(&[("voice".into(), "● listen".into())]);
        assert_eq!(line.spans[1].style.fg, Some(ratatui::style::Color::Red));
    }

    #[test]
    fn voice_footer_rendering_preserves_text_and_styles() {
        let items = [
            ("voice".into(), "● listen".into()),
            ("ctrl+m".into(), "mute".into()),
        ];
        let mut terminal =
            Terminal::new(TestBackend::new(/*width*/ 40, /*height*/ 1)).expect("create terminal");
        terminal
            .draw(|frame| render_footer_hint_items(frame.area(), frame.buffer_mut(), &items))
            .expect("render voice footer");
        let backend = terminal.backend();
        let mut previous_style = None;
        let style_runs = (0..40)
            .filter_map(|x| {
                let cell = backend.buffer().cell((x, 0))?;
                let style = cell.style();
                if previous_style == Some(style) {
                    None
                } else {
                    previous_style = Some(style);
                    Some((x, style))
                }
            })
            .collect::<Vec<_>>();
        insta::assert_debug_snapshot!(
            "voice_footer_rendered_styles",
            (backend.to_string(), style_runs)
        );
    }

    fn snapshot_footer(name: &str, props: FooterProps) {
        snapshot_footer_with_context_line(
            name,
            /*width*/ 80,
            &props,
            context_window_line(/*percent*/ None, /*used_tokens*/ None),
        );
    }

    fn snapshot_footer_with_context(
        name: &str,
        props: FooterProps,
        percent: Option<i64>,
        used_tokens: Option<i64>,
    ) {
        snapshot_footer_with_context_line(
            name,
            /*width*/ 80,
            &props,
            context_window_line(percent, used_tokens),
        );
    }

    fn draw_footer_frame<B: Backend>(
        terminal: &mut Terminal<B>,
        height: u16,
        props: &FooterProps,
        ide_context_active: bool,
        context_line: Line<'static>,
    ) {
        terminal
            .draw(|f| {
                let area = Rect::new(0, 0, f.area().width, height);
                let show_shortcuts_hint = match props.mode {
                    FooterMode::ComposerEmpty => true,
                    FooterMode::ComposerHasDraft => false,
                    FooterMode::HistorySearch
                    | FooterMode::QuitShortcutReminder
                    | FooterMode::ShortcutOverlay
                    | FooterMode::EscHint => false,
                };
                let show_queue_hint = match props.mode {
                    FooterMode::ComposerHasDraft => props.is_task_running,
                    FooterMode::HistorySearch
                    | FooterMode::QuitShortcutReminder
                    | FooterMode::ComposerEmpty
                    | FooterMode::ShortcutOverlay
                    | FooterMode::EscHint => false,
                };
                let status_line_active = uses_passive_footer_status_layout(props);
                let passive_status_line = if status_line_active {
                    passive_footer_status_line(props)
                        .map(|content| content.into_hyperlink_line().line)
                } else {
                    None
                };
                let available_width = area.width.saturating_sub(FOOTER_INDENT_COLS as u16) as usize;
                let mut truncated_status_line = if status_line_active
                    && matches!(
                        props.mode,
                        FooterMode::ComposerEmpty | FooterMode::ComposerHasDraft
                    ) {
                    passive_status_line.as_ref().map(|line| {
                        truncate_line_with_ellipsis_if_overflow(line.clone(), available_width)
                    })
                } else {
                    None
                };
                let mut left_width = if status_line_active {
                    truncated_status_line
                        .as_ref()
                        .map(|line| line.width() as u16)
                        .unwrap_or(0)
                } else {
                    footer_line_width(props, show_shortcuts_hint, show_queue_hint)
                };
                let right_line = if status_line_active {
                    status_line_right_indicator_line(
                        /*goal_status_indicator*/ None,
                        ide_context_active,
                    )
                } else {
                    Some(context_line.clone())
                };
                let right_width = right_line
                    .as_ref()
                    .map(|line| line.width() as u16)
                    .unwrap_or(0);
                if status_line_active
                    && let Some(max_left) = max_left_width_for_right(area, right_width)
                    && left_width > max_left
                    && let Some(line) = passive_status_line.as_ref().map(|line| {
                        truncate_line_with_ellipsis_if_overflow(line.clone(), max_left as usize)
                    })
                {
                    left_width = line.width() as u16;
                    truncated_status_line = Some(line);
                }
                let can_show_left_and_context =
                    can_show_left_with_context(area, left_width, right_width);
                if matches!(
                    props.mode,
                    FooterMode::ComposerEmpty | FooterMode::ComposerHasDraft
                ) {
                    if status_line_active {
                        if let Some(line) = truncated_status_line.clone() {
                            render_footer_line(area, f.buffer_mut(), line);
                        }
                        if can_show_left_and_context && let Some(line) = &right_line {
                            render_context_right(area, f.buffer_mut(), line);
                        }
                    } else {
                        let (summary_left, show_context) = single_line_footer_layout(
                            area,
                            right_width,
                            show_shortcuts_hint,
                            show_queue_hint,
                            props.key_hints,
                        );
                        match summary_left {
                            SummaryLeft::Default => {
                                render_footer_from_props(
                                    area,
                                    f.buffer_mut(),
                                    props,
                                    show_shortcuts_hint,
                                    show_queue_hint,
                                );
                            }
                            SummaryLeft::Custom(line) => {
                                render_footer_line(area, f.buffer_mut(), line);
                            }
                            SummaryLeft::None => {}
                        }
                        if show_context && let Some(line) = &right_line {
                            render_context_right(area, f.buffer_mut(), line);
                        }
                    }
                } else {
                    render_footer_from_props(
                        area,
                        f.buffer_mut(),
                        props,
                        show_shortcuts_hint,
                        show_queue_hint,
                    );
                    let show_context = can_show_left_and_context
                        && !matches!(
                            props.mode,
                            FooterMode::EscHint
                                | FooterMode::HistorySearch
                                | FooterMode::QuitShortcutReminder
                                | FooterMode::ShortcutOverlay
                        );
                    if show_context && let Some(line) = &right_line {
                        render_context_right(area, f.buffer_mut(), line);
                    }
                }
            })
            .unwrap();
    }

    fn snapshot_footer_with_context_line(
        name: &str,
        width: u16,
        props: &FooterProps,
        context_line: Line<'static>,
    ) {
        let height = footer_height(props, width).max(/*other*/ 1);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        draw_footer_frame(
            &mut terminal,
            height,
            props,
            /*ide_context_active*/ false,
            context_line,
        );
        assert_snapshot!(name, terminal.backend());
    }

    fn render_footer_with_ide_context(width: u16, props: &FooterProps) -> String {
        let height = footer_height(props, width).max(/*other*/ 1);
        let mut terminal = Terminal::new(VT100Backend::new(width, height)).expect("terminal");
        draw_footer_frame(
            &mut terminal,
            height,
            props,
            /*ide_context_active*/ true,
            context_window_line(/*percent*/ None, /*used_tokens*/ None),
        );
        terminal.backend().vt100().screen().contents()
    }

    fn snapshot_footer_with_indicators(
        name: &str,
        width: u16,
        props: &FooterProps,
        ide_context_active: bool,
    ) {
        let height = footer_height(props, width).max(/*other*/ 1);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        draw_footer_frame(
            &mut terminal,
            height,
            props,
            ide_context_active,
            context_window_line(/*percent*/ None, /*used_tokens*/ None),
        );
        assert_snapshot!(name, terminal.backend());
    }

    #[test]
    fn footer_snapshots() {
        snapshot_footer(
            "footer_shortcuts_default",
            FooterProps {
                mode: FooterMode::ComposerEmpty,
                esc_backtrack_hint: false,
                is_task_running: false,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints::default_bindings(),
                active_agent_label: None,
            },
        );

        snapshot_footer(
            "footer_shortcuts_shift_and_esc",
            FooterProps {
                mode: FooterMode::ShortcutOverlay,
                esc_backtrack_hint: true,
                is_task_running: false,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints {
                    insert_newline: Some(key_hint::shift(KeyCode::Enter).into()),
                    ..FooterKeyHints::default_bindings()
                },
                active_agent_label: None,
            },
        );

        snapshot_footer(
            "footer_shortcuts_running",
            FooterProps {
                mode: FooterMode::ShortcutOverlay,
                esc_backtrack_hint: false,
                is_task_running: true,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints::default_bindings(),
                active_agent_label: None,
            },
        );

        snapshot_footer(
            "footer_ctrl_c_quit_idle",
            FooterProps {
                mode: FooterMode::QuitShortcutReminder,
                esc_backtrack_hint: false,
                is_task_running: false,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints::default_bindings(),
                active_agent_label: None,
            },
        );

        snapshot_footer(
            "footer_esc_hint_idle",
            FooterProps {
                mode: FooterMode::EscHint,
                esc_backtrack_hint: false,
                is_task_running: false,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints::default_bindings(),
                active_agent_label: None,
            },
        );

        snapshot_footer(
            "footer_esc_hint_primed",
            FooterProps {
                mode: FooterMode::EscHint,
                esc_backtrack_hint: true,
                is_task_running: false,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints::default_bindings(),
                active_agent_label: None,
            },
        );

        snapshot_footer_with_context(
            "footer_shortcuts_context_running",
            FooterProps {
                mode: FooterMode::ComposerEmpty,
                esc_backtrack_hint: false,
                is_task_running: true,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints::default_bindings(),
                active_agent_label: None,
            },
            Some(72),
            /*used_tokens*/ None,
        );

        snapshot_footer_with_context(
            "footer_context_tokens_used",
            FooterProps {
                mode: FooterMode::ComposerEmpty,
                esc_backtrack_hint: false,
                is_task_running: false,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints::default_bindings(),
                active_agent_label: None,
            },
            /*percent*/ None,
            Some(123_456),
        );

        snapshot_footer(
            "footer_composer_has_draft_queue_hint_enabled",
            FooterProps {
                mode: FooterMode::ComposerHasDraft,
                esc_backtrack_hint: false,
                is_task_running: true,
                queue_submissions: false,
                is_wsl: false,
                quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
                status_line_value: None,
                status_line_enabled: false,
                key_hints: FooterKeyHints::default_bindings(),
                active_agent_label: None,
            },
        );

        let props = FooterProps {
            mode: FooterMode::ComposerEmpty,
            esc_backtrack_hint: false,
            is_task_running: false,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: Some(Line::from("Status line content".to_string()).into()),
            status_line_enabled: true,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: None,
        };

        snapshot_footer("footer_status_line_overrides_shortcuts", props);

        let props = FooterProps {
            mode: FooterMode::ComposerHasDraft,
            esc_backtrack_hint: false,
            is_task_running: true,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: Some(Line::from("Status line content".to_string()).into()),
            status_line_enabled: true,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: None,
        };

        snapshot_footer("footer_status_line_yields_to_queue_hint", props);

        let props = FooterProps {
            mode: FooterMode::ComposerHasDraft,
            esc_backtrack_hint: false,
            is_task_running: false,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: Some(Line::from("Status line content".to_string()).into()),
            status_line_enabled: true,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: None,
        };

        snapshot_footer("footer_status_line_overrides_draft_idle", props);

        let props = FooterProps {
            mode: FooterMode::ComposerEmpty,
            esc_backtrack_hint: false,
            is_task_running: false,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: None, // command timed out / empty
            status_line_enabled: true,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: None,
        };

        snapshot_footer_with_indicators(
            "footer_status_line_enabled_ide_context_right",
            /*width*/ 120,
            &props,
            /*ide_context_active*/ true,
        );

        let props = FooterProps {
            mode: FooterMode::ComposerEmpty,
            esc_backtrack_hint: false,
            is_task_running: false,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: None,
            status_line_enabled: false,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: None,
        };

        snapshot_footer_with_context_line(
            "footer_status_line_disabled_context_right",
            /*width*/ 120,
            &props,
            context_window_line(Some(50), /*used_tokens*/ None),
        );

        let props = FooterProps {
            mode: FooterMode::ComposerEmpty,
            esc_backtrack_hint: false,
            is_task_running: false,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: None,
            status_line_enabled: true,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: None,
        };

        snapshot_footer_with_context_line(
            "footer_status_line_enabled_no_mode_right",
            /*width*/ 120,
            &props,
            context_window_line(Some(50), /*used_tokens*/ None),
        );

        let props = FooterProps {
            mode: FooterMode::ComposerEmpty,
            esc_backtrack_hint: false,
            is_task_running: false,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: None,
            status_line_enabled: false,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: Some("Robie [explorer]".to_string()),
        };

        snapshot_footer("footer_active_agent_label", props);

        let props = FooterProps {
            mode: FooterMode::ComposerEmpty,
            esc_backtrack_hint: false,
            is_task_running: false,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: Some(Line::from("Status line content".to_string()).into()),
            status_line_enabled: true,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: Some("Robie [explorer]".to_string()),
        };

        snapshot_footer("footer_status_line_with_active_agent_label", props);
    }

    #[test]
    fn footer_status_line_truncates_to_keep_ide_indicator() {
        let props = FooterProps {
            mode: FooterMode::ComposerEmpty,
            esc_backtrack_hint: false,
            is_task_running: false,
            queue_submissions: false,
            is_wsl: false,
            quit_shortcut_key: key_hint::ctrl(KeyCode::Char('c')),
            status_line_value: Some(Line::from(
                "Status line content that is definitely too long to fit alongside the IDE label"
                    .to_string(),
            ).into()),
            status_line_enabled: true,
            key_hints: FooterKeyHints::default_bindings(),
            active_agent_label: None,
        };

        let screen = render_footer_with_ide_context(/*width*/ 80, &props);
        let collapsed = screen.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            collapsed.contains("IDE context"),
            "IDE indicator should remain visible"
        );
        assert!(
            screen.contains('…'),
            "status line should be truncated with ellipsis to keep IDE indicator"
        );
    }
}
