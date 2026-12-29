//! User-message models and helpers for the chat widget.
//!
//! The app-server preserves user input as structured chunks, while chat history
//! renders a single prompt row. This module owns the draft/message data models,
//! merge/remap behavior, display projection, and the small compare key used to
//! suppress duplicate rows for pending steers.

use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::ops::Deref;
use std::path::Path;
use std::path::PathBuf;

use crate::backend_id::BackendId;
use crate::bottom_pane::LocalImageAttachment;
use crate::bottom_pane::MentionBinding;
use crate::bottom_pane::QueuedInputAction;
use crate::history_cell::UserHistoryCell;
use crate::history_cell::new_user_prompt;
use codex_app_server_protocol::ImageReference;
use codex_app_server_protocol::TextElement as AppServerTextElement;
use codex_app_server_protocol::UserInput;
use codex_protocol::ThreadId;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::CollaborationModeMask;
use codex_protocol::models::local_image_label_text;
use codex_protocol::openai_models::ReasoningEffort as ReasoningEffortConfig;
use codex_protocol::user_input::ByteRange;
use codex_protocol::user_input::TextElement;
use codex_utils_plugins::mention_syntax::PLUGIN_TEXT_MENTION_SIGIL;
use codex_utils_plugins::mention_syntax::TOOL_MENTION_SIGIL;

use super::ChatWidget;
use super::StatusSurfaceOverrides;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UserMessage {
    pub(crate) text: String,
    pub(crate) local_images: Vec<LocalImageAttachment>,
    /// Remote image attachments represented as URLs (for example data URLs)
    /// provided by app-server clients.
    ///
    /// Unlike `local_images`, these are not created by TUI image attach/paste
    /// flows. The TUI can restore and remove them while editing/backtracking.
    pub(crate) remote_image_urls: Vec<String>,
    pub(crate) text_elements: Vec<TextElement>,
    pub(crate) mention_bindings: Vec<MentionBinding>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum UserMessageHistoryRecord {
    UserMessageText,
    Override(UserMessageHistoryOverride),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct UserMessageHistoryOverride {
    pub(super) text: String,
    pub(super) text_elements: Vec<TextElement>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ShellEscapePolicy {
    Allow,
    Disallow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UserMessageSource {
    Prompt,
    QuestionAnswer,
    SafetyRecourse,
}

/// Whether a recovered message can be submitted without risking a duplicate.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum MessageDelivery {
    Unsent,
    /// Already queued at this interruption. Later edits must not inherit its cancellation.
    Deferred(usize),
    /// Manual recovery protects this occurrence only. A submitted answer may still be confirmed.
    Held(Option<String>),
    /// Image preparation was canceled, but the running turn can still complete before the interrupt.
    InterruptRequested(Option<String>),
    /// A receipt can cancel this ID until dequeue. Only before the first release
    /// of the batch can it also restore the edits covered by that cut.
    Retry {
        client_id: String,
        batch: usize,
        released: bool,
    },
    Unconfirmed(Option<String>),
    /// An interrupted steer can still have a receipt in a history page that has not been reconciled yet.
    /// An unsent edit has no client ID.
    Interrupted(Option<String>),
}

impl MessageDelivery {
    pub(super) fn receipt_id(&self) -> Option<&str> {
        match self {
            Self::Interrupted(id)
            | Self::Unconfirmed(id)
            | Self::Held(id)
            | Self::InterruptRequested(id) => id.as_deref(),
            Self::Retry { client_id, .. } => Some(client_id),
            Self::Unsent | Self::Deferred(_) => None,
        }
    }

    fn interruption(&self) -> Option<usize> {
        match self {
            Self::Retry { batch, .. } | Self::Deferred(batch) => Some(*batch),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct QueuedUserMessage {
    pub(super) user_message: UserMessage,
    // Merge-safety anchor: history and rejection order belong to the occurrence through every recovery.
    pub(super) history_record: UserMessageHistoryRecord,
    pub(super) rejected: bool,
    pub(super) prepared_images: Option<Vec<UserInput>>,
    pub(super) action: QueuedInputAction,
    pub(super) delivery: MessageDelivery,
    pub(super) pending_pastes: Vec<(String, String)>,
    pub(super) source: UserMessageSource,
    pub(super) picker_held: bool,
}

impl QueuedUserMessage {
    pub(super) fn eligible_for_submission(&self) -> bool {
        matches!(
            self.delivery,
            MessageDelivery::Unsent | MessageDelivery::Retry { .. }
        )
    }

    pub(super) fn active_rejection(&self) -> bool {
        self.rejected
            && matches!(
                self.delivery,
                MessageDelivery::Unsent | MessageDelivery::Deferred(_)
            )
    }

    // Merge-safety anchor: both typed and legacy reply envelopes stay separate from literal prompt groups.
    pub(super) fn can_merge_with(&self, next: &Self) -> bool {
        let same_group = match (&self.delivery, &next.delivery) {
            (MessageDelivery::Retry { batch, .. }, MessageDelivery::Retry { batch: other, .. }) => {
                batch == other
            }
            (MessageDelivery::Unsent, MessageDelivery::Unsent) => self.rejected && next.rejected,
            _ => false,
        };
        same_group
            && self.picker_held == next.picker_held
            && [self, next].iter().all(|entry| {
                entry.action == QueuedInputAction::Literal
                    && entry.source == UserMessageSource::Prompt
                    && crate::async_question_reply::parse(&entry.text).is_none()
            })
    }

    pub(super) fn returns_to_editor(&self) -> bool {
        matches!(self.delivery, MessageDelivery::Interrupted(_))
    }

    pub(super) fn new(user_message: UserMessage, action: QueuedInputAction) -> Self {
        Self {
            user_message,
            history_record: UserMessageHistoryRecord::UserMessageText,
            rejected: false,
            prepared_images: None,
            action,
            delivery: MessageDelivery::Unsent,
            pending_pastes: Vec::new(),
            source: UserMessageSource::Prompt,
            picker_held: false,
        }
    }

    pub(super) fn into_user_message(self) -> UserMessage {
        self.user_message
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PickerInputOrigin {
    pub(crate) backend_id: BackendId,
    pub(crate) thread_id: ThreadId,
    pub(crate) model: String,
    pub(crate) effort: Option<ReasoningEffortConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PickerInputKind {
    Initial,
    Queued,
}

/// Tracks only input held when the picker choice was confirmed.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PickerInputRelease {
    pub(super) origin: PickerInputOrigin,
    pub(super) initial: bool,
}

pub(super) fn hold_picker_input(
    origin: PickerInputOrigin,
    initial: bool,
    queued: &mut VecDeque<QueuedUserMessage>,
) -> Option<PickerInputRelease> {
    for message in queued.iter_mut() {
        message.picker_held |= message.eligible_for_submission()
            || matches!(message.delivery, MessageDelivery::Deferred(_));
    }
    (initial || queued.iter().any(|message| message.picker_held))
        .then_some(PickerInputRelease { origin, initial })
}

impl From<UserMessage> for QueuedUserMessage {
    fn from(user_message: UserMessage) -> Self {
        Self::new(user_message, QueuedInputAction::Plain)
    }
}

impl Deref for QueuedUserMessage {
    type Target = UserMessage;

    fn deref(&self) -> &Self::Target {
        &self.user_message
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QueueDrain {
    Continue,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct ThreadComposerState {
    pub(super) text: String,
    pub(super) shell_mode: Option<bool>,
    pub(super) local_images: Vec<LocalImageAttachment>,
    pub(super) remote_image_urls: Vec<String>,
    pub(super) text_elements: Vec<TextElement>,
    pub(super) mention_bindings: Vec<MentionBinding>,
    pub(super) pending_pastes: Vec<(String, String)>,
}

impl ThreadComposerState {
    pub(super) fn has_content(&self) -> bool {
        !self.text.is_empty()
            || !self.local_images.is_empty()
            || !self.remote_image_urls.is_empty()
            || !self.text_elements.is_empty()
            || !self.mention_bindings.is_empty()
            || !self.pending_pastes.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThreadInputState {
    pub(crate) provider_error: Option<codex_app_server_protocol::ModelProviderError>,
    pub(crate) questions: Option<crate::bottom_pane::QuestionState>,
    pub(crate) pending_thread_settings:
        Option<codex_app_server_protocol::ThreadSettingsUpdatedNotification>,
    pub(super) initial_user_message: Option<UserMessage>,
    pub(super) picker_input_release: Option<PickerInputRelease>,
    pub(super) startup_submission: Option<crate::bottom_pane::ComposerDraftSnapshot>,
    pub(super) composer: Option<ThreadComposerState>,
    pub(super) safety_buffering_prompt: Option<UserMessage>,
    pub(super) safety_buffering_source: UserMessageSource,
    pub(crate) pending_steers: VecDeque<PendingSteer>,
    pub(super) queued_user_messages: VecDeque<QueuedUserMessage>,
    /// Reconcile delivery after transport recovery, not after a fork or ordinary thread switch.
    pub(crate) reconnect_pending: bool,
    pub(super) user_turn_pending_start: bool,
    pub(super) pending_user_message_client_id: Option<String>,
    pub(super) retry_steer_ids: Vec<String>,
    pub(super) current_collaboration_mode: CollaborationMode,
    pub(super) active_collaboration_mask: Option<CollaborationModeMask>,
    pub(super) status_surface_overrides: StatusSurfaceOverrides,
    pub(super) task_running: bool,
    pub(super) agent_turn_running: bool,
    // Merge-safety anchor: keep the accepted or running owner across bounded replacement until the input is restored.
    pub(super) input_turn_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThreadInputStateRestoreMode {
    pub(crate) preserve_in_flight_turn: bool,
}

impl From<String> for UserMessage {
    fn from(text: String) -> Self {
        Self {
            text,
            local_images: Vec::new(),
            remote_image_urls: Vec::new(),
            // Plain text conversion has no UI element ranges.
            text_elements: Vec::new(),
            mention_bindings: Vec::new(),
        }
    }
}

impl From<&str> for UserMessage {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_string(),
            local_images: Vec::new(),
            remote_image_urls: Vec::new(),
            // Plain text conversion has no UI element ranges.
            text_elements: Vec::new(),
            mention_bindings: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PendingSteer {
    /// Preserved across request retries and thread switches until this submission commits.
    pub(crate) client_id: String,
    /// A failed selection must not turn an in-flight steer into an automatic retry.
    pub(super) manual_hold: bool,
    pub(super) user_message: UserMessage,
    pub(super) history_record: UserMessageHistoryRecord,
    pub(super) source: UserMessageSource,
    pub(super) compare_key: PendingSteerCompareKey,
}

impl PendingSteer {
    pub(super) fn into_queued(
        self,
        delivery: impl FnOnce(String) -> MessageDelivery,
    ) -> QueuedUserMessage {
        QueuedUserMessage {
            delivery: delivery(self.client_id),
            source: self.source,
            history_record: self.history_record,
            ..QueuedUserMessage::new(self.user_message, QueuedInputAction::Literal)
        }
    }

    pub(super) fn eligible_for_retry(&self) -> bool {
        !self.manual_hold
    }
}

pub(crate) fn create_initial_user_message(
    text: Option<String>,
    local_image_paths: Vec<PathBuf>,
    text_elements: Vec<TextElement>,
) -> Option<UserMessage> {
    let text = text.unwrap_or_default();
    if text.is_empty() && local_image_paths.is_empty() {
        None
    } else {
        let local_images = local_image_paths
            .into_iter()
            .enumerate()
            .map(|(idx, path)| LocalImageAttachment {
                placeholder: local_image_label_text(idx + 1),
                path,
            })
            .collect();
        Some(UserMessage {
            text,
            local_images,
            remote_image_urls: Vec::new(),
            text_elements,
            mention_bindings: Vec::new(),
        })
    }
}

fn append_text_with_rebased_elements(
    target_text: &mut String,
    target_text_elements: &mut Vec<TextElement>,
    text: &str,
    text_elements: impl IntoIterator<Item = TextElement>,
) {
    let offset = target_text.len();
    target_text.push_str(text);
    target_text_elements.extend(text_elements.into_iter().map(|mut element| {
        element.byte_range.start += offset;
        element.byte_range.end += offset;
        element
    }));
}

pub(super) fn app_server_text_elements(elements: &[TextElement]) -> Vec<AppServerTextElement> {
    elements.iter().cloned().map(Into::into).collect()
}

fn build_placeholder_mapping(
    local_images: Vec<LocalImageAttachment>,
    next_label: &mut usize,
) -> (HashMap<String, String>, Vec<LocalImageAttachment>) {
    let mut mapping: HashMap<String, String> = HashMap::new();
    let mut remapped_images = Vec::new();
    for attachment in local_images {
        let new_placeholder = local_image_label_text(*next_label);
        *next_label += 1;
        mapping.insert(attachment.placeholder.clone(), new_placeholder.clone());
        remapped_images.push(LocalImageAttachment {
            placeholder: new_placeholder,
            path: attachment.path,
        });
    }
    (mapping, remapped_images)
}

fn remap_placeholders_in_text(
    text: String,
    text_elements: Vec<TextElement>,
    mapping: &HashMap<String, String>,
) -> (String, Vec<TextElement>) {
    if mapping.is_empty() {
        return (text, text_elements);
    }

    let mut elements = text_elements;
    elements.sort_by_key(|elem| elem.byte_range.start);

    let mut cursor = 0usize;
    let mut rebuilt = String::new();
    let mut rebuilt_elements = Vec::new();
    for mut elem in elements {
        let start = elem.byte_range.start.min(text.len());
        let end = elem.byte_range.end.min(text.len());
        if let Some(segment) = text.get(cursor..start) {
            rebuilt.push_str(segment);
        }

        let original = text.get(start..end).unwrap_or("");
        let placeholder = elem.placeholder(&text);
        let replacement = placeholder
            .and_then(|ph| mapping.get(ph))
            .map(String::as_str)
            .unwrap_or(original);

        let elem_start = rebuilt.len();
        rebuilt.push_str(replacement);
        let elem_end = rebuilt.len();

        if let Some(remapped) = placeholder.and_then(|ph| mapping.get(ph)) {
            elem.set_placeholder(Some(remapped.clone()));
        }
        elem.byte_range = (elem_start..elem_end).into();
        rebuilt_elements.push(elem);
        cursor = end;
    }
    if let Some(segment) = text.get(cursor..) {
        rebuilt.push_str(segment);
    }

    (rebuilt, rebuilt_elements)
}

pub(super) fn remap_colliding_paste_placeholders(
    mut message: UserMessage,
    mut pending_pastes: Vec<(String, String)>,
    used: &mut HashSet<String>,
) -> (UserMessage, Vec<(String, String)>) {
    let mut mapping = HashMap::new();
    for (placeholder, text) in &mut pending_pastes {
        if used.insert(placeholder.clone()) {
            continue;
        }

        let base = format!("[Pasted Content {} chars]", text.chars().count());
        let mut suffix = 2;
        let replacement = loop {
            let candidate = format!("{base} #{suffix}");
            if used.insert(candidate.clone()) {
                break candidate;
            }
            suffix += 1;
        };
        mapping.insert(placeholder.clone(), replacement.clone());
        *placeholder = replacement;
    }
    (message.text, message.text_elements) =
        remap_placeholders_in_text(message.text, message.text_elements, &mapping);
    (message, pending_pastes)
}

// When merging multiple queued drafts (e.g., after interrupt), each draft starts numbering
// its attachments at [Image #1]. Reassign placeholder labels based on the attachment list so
// the combined local_image_paths order matches the labels, even if placeholders were moved
// in the text (e.g., [Image #2] appearing before [Image #1]). Apply the same remapping to
// history overrides so restored drafts and rendered transcript entries agree.
fn remap_placeholders_for_message_and_history_record(
    message: UserMessage,
    history_record: UserMessageHistoryRecord,
    next_label: &mut usize,
) -> (UserMessage, UserMessageHistoryRecord) {
    let UserMessage {
        text,
        text_elements,
        local_images,
        remote_image_urls,
        mention_bindings,
    } = message;
    let (mapping, remapped_images) = build_placeholder_mapping(local_images, next_label);
    let (text, text_elements) = remap_placeholders_in_text(text, text_elements, &mapping);
    let history_record = match history_record {
        UserMessageHistoryRecord::Override(history) if !history.text.is_empty() => {
            let (text, text_elements) =
                remap_placeholders_in_text(history.text, history.text_elements, &mapping);
            UserMessageHistoryRecord::Override(UserMessageHistoryOverride {
                text,
                text_elements,
            })
        }
        record => record,
    };

    (
        UserMessage {
            text,
            local_images: remapped_images,
            remote_image_urls,
            text_elements,
            mention_bindings,
        },
        history_record,
    )
}

#[cfg(test)]
pub(super) fn remap_placeholders_for_message(
    message: UserMessage,
    next_label: &mut usize,
) -> UserMessage {
    remap_placeholders_for_message_and_history_record(
        message,
        UserMessageHistoryRecord::UserMessageText,
        next_label,
    )
    .0
}

fn remap_user_messages_with_history_records(
    messages: Vec<(UserMessage, UserMessageHistoryRecord)>,
) -> Vec<(UserMessage, UserMessageHistoryRecord)> {
    let total_remote_images = messages
        .iter()
        .map(|(message, _)| message.remote_image_urls.len())
        .sum::<usize>();
    let mut next_image_label = total_remote_images + 1;
    messages
        .into_iter()
        .map(|(message, history_record)| {
            remap_placeholders_for_message_and_history_record(
                message,
                history_record,
                &mut next_image_label,
            )
        })
        .collect()
}

pub(super) fn merge_user_messages(messages: Vec<UserMessage>) -> UserMessage {
    let messages = remap_user_messages_with_history_records(
        messages
            .into_iter()
            .map(|message| (message, UserMessageHistoryRecord::UserMessageText))
            .collect(),
    );
    merge_remapped_user_messages(messages.into_iter().map(|(message, _)| message))
}

fn merge_remapped_user_messages(messages: impl IntoIterator<Item = UserMessage>) -> UserMessage {
    let mut combined = UserMessage {
        text: String::new(),
        text_elements: Vec::new(),
        local_images: Vec::new(),
        remote_image_urls: Vec::new(),
        mention_bindings: Vec::new(),
    };

    for (idx, message) in messages.into_iter().enumerate() {
        if idx > 0 {
            combined.text.push('\n');
        }
        let UserMessage {
            text,
            text_elements,
            local_images,
            remote_image_urls,
            mention_bindings,
        } = message;
        append_text_with_rebased_elements(
            &mut combined.text,
            &mut combined.text_elements,
            &text,
            text_elements,
        );
        combined.local_images.extend(local_images);
        combined.remote_image_urls.extend(remote_image_urls);
        combined.mention_bindings.extend(mention_bindings);
    }

    combined
}

pub(super) fn user_message_for_restore(
    mut message: UserMessage,
    history_record: &UserMessageHistoryRecord,
) -> UserMessage {
    match history_record {
        UserMessageHistoryRecord::Override(history) if !history.text.is_empty() => UserMessage {
            text: history.text.clone(),
            text_elements: history.text_elements.clone(),
            ..message
        },
        UserMessageHistoryRecord::Override(_) | UserMessageHistoryRecord::UserMessageText => {
            if let Some(text) = crate::async_question_reply::display_text(&message.text) {
                message.text = text;
                message.text_elements.clear();
            }
            message
        }
    }
}

pub(super) fn user_message_preview_text(
    message: &UserMessage,
    history_record: Option<&UserMessageHistoryRecord>,
) -> String {
    match history_record {
        Some(UserMessageHistoryRecord::Override(history)) if !history.text.is_empty() => {
            history.text.clone()
        }
        Some(UserMessageHistoryRecord::Override(_))
        | Some(UserMessageHistoryRecord::UserMessageText)
        | None => crate::async_question_reply::display_text(&message.text)
            .unwrap_or_else(|| message.text.clone()),
    }
}

pub(super) fn user_message_display_for_history(
    message: UserMessage,
    history_record: &UserMessageHistoryRecord,
) -> UserMessageDisplay {
    let message = match history_record {
        UserMessageHistoryRecord::UserMessageText => message,
        UserMessageHistoryRecord::Override(_) => user_message_for_restore(message, history_record),
    };
    ChatWidget::user_message_display_from_parts(
        message.text,
        message.text_elements,
        message
            .local_images
            .into_iter()
            .map(|image| image.path)
            .collect(),
        message.remote_image_urls,
    )
}

pub(super) fn merge_user_messages_with_history_record(
    messages: Vec<(UserMessage, UserMessageHistoryRecord)>,
) -> (UserMessage, UserMessageHistoryRecord) {
    let messages = remap_user_messages_with_history_records(messages);
    let history_record = if messages
        .iter()
        .all(|(_, record)| *record == UserMessageHistoryRecord::UserMessageText)
    {
        UserMessageHistoryRecord::UserMessageText
    } else {
        let mut history_text = String::new();
        let mut history_text_elements = Vec::new();
        let mut history_segment_count = 0usize;
        let mut append_history_segment = |text: &str, text_elements: Vec<TextElement>| {
            if history_segment_count > 0 {
                history_text.push('\n');
            }
            append_text_with_rebased_elements(
                &mut history_text,
                &mut history_text_elements,
                text,
                text_elements,
            );
            history_segment_count += 1;
        };
        for (message, record) in &messages {
            match record {
                UserMessageHistoryRecord::Override(history) if !history.text.is_empty() => {
                    append_history_segment(&history.text, history.text_elements.clone());
                }
                UserMessageHistoryRecord::Override(_) if message.text.is_empty() => {}
                UserMessageHistoryRecord::Override(_)
                | UserMessageHistoryRecord::UserMessageText => {
                    append_history_segment(&message.text, message.text_elements.clone());
                }
            }
        }
        UserMessageHistoryRecord::Override(UserMessageHistoryOverride {
            text: history_text,
            text_elements: history_text_elements,
        })
    };

    (
        merge_remapped_user_messages(messages.into_iter().map(|(message, _)| message)),
        history_record,
    )
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UserMessageDisplay {
    pub(crate) message: String,
    // Keep distinct replies distinct when their visible question and answer text match.
    pub(super) replies: Vec<crate::async_question_reply::AsyncQuestionReply>,
    pub(crate) remote_image_urls: Vec<String>,
    pub(crate) local_images: Vec<PathBuf>,
    pub(crate) text_elements: Vec<TextElement>,
}

impl UserMessageDisplay {
    // Merge-safety anchor: a paged prompt and a live prompt must expose the same text and ranges to editing.
    pub(crate) fn into_history_cell(
        self,
        source: Option<(&str, &str)>,
        cwd: &Path,
    ) -> Option<UserHistoryCell> {
        if self.message.trim().is_empty()
            && self.text_elements.is_empty()
            && self.local_images.is_empty()
            && self.remote_image_urls.is_empty()
        {
            return None;
        }
        Some(
            new_user_prompt(
                self.message,
                self.text_elements,
                self.local_images,
                self.remote_image_urls,
            )
            .with_source(source)
            .with_async_replies(self.replies, cwd),
        )
    }
}

pub(crate) fn mention_bindings_from_user_inputs(
    items: &[UserInput],
    message: &str,
) -> Vec<MentionBinding> {
    let mention_start = |sigil: char, mention: &str| {
        let token = format!("{sigil}{mention}");
        message.match_indices(&token).find_map(|(start, _)| {
            let end = start + token.len();
            message
                .as_bytes()
                .get(end)
                .is_none_or(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'-'))
                .then_some(start)
        })
    };
    let mut mention_bindings: Vec<MentionBinding> = items
        .iter()
        .filter_map(|item| match item {
            UserInput::Skill { name, path } => Some(MentionBinding {
                sigil: TOOL_MENTION_SIGIL,
                mention: name.clone(),
                path: path.to_string_lossy().into_owned(),
            }),
            UserInput::Mention { name, path } => {
                let plugin_id = path.strip_prefix("plugin://");
                let mention = if let Some(plugin_id) = plugin_id {
                    plugin_id
                        .split_once('@')
                        .map(|(plugin_name, _)| plugin_name)
                        .unwrap_or(plugin_id)
                        .to_string()
                } else if path.starts_with("app://") {
                    codex_connectors::metadata::connector_mention_slug_from_name(name)
                } else {
                    name.clone()
                };
                let sigil = if plugin_id.is_some()
                    && mention_start(PLUGIN_TEXT_MENTION_SIGIL, &mention).is_some()
                {
                    PLUGIN_TEXT_MENTION_SIGIL
                } else {
                    TOOL_MENTION_SIGIL
                };
                Some(MentionBinding {
                    sigil,
                    mention,
                    path: path.clone(),
                })
            }
            UserInput::Text { .. }
            | UserInput::Image { .. }
            | UserInput::LocalImage { .. }
            | UserInput::Audio { .. }
            | UserInput::LocalAudio { .. } => None,
        })
        .collect();
    for item in items {
        let UserInput::Text {
            text,
            text_elements,
        } = item
        else {
            continue;
        };
        for element in text_elements {
            if let Some((mention, path, end)) =
                crate::task_mentions::parse_task_link(text, element.byte_range.start)
                && end == element.byte_range.end
                && element
                    .placeholder()
                    .and_then(|placeholder| placeholder.strip_prefix('@'))
                    == Some(mention.as_str())
            {
                mention_bindings.push(MentionBinding {
                    sigil: '@',
                    mention,
                    path,
                });
            }
        }
    }
    mention_bindings.sort_by_key(|binding| {
        let token = if crate::task_mentions::valid_thread_path(&binding.path).is_some() {
            crate::task_mentions::format_task_link(&binding.mention, &binding.path)
        } else {
            format!("{}{}", binding.sigil, binding.mention)
        };
        let mut text_offset = 0;
        items
            .iter()
            .find_map(|item| {
                let UserInput::Text {
                    text,
                    text_elements,
                } = item
                else {
                    return None;
                };
                let offset = text_offset;
                text_offset += text.len();
                text_elements.iter().find_map(|element| {
                    (text.get(element.byte_range.start..element.byte_range.end)
                        == Some(token.as_str()))
                    .then_some(offset + element.byte_range.start)
                })
            })
            .or_else(|| mention_start(binding.sigil, &binding.mention))
            .unwrap_or(usize::MAX)
    });
    mention_bindings
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingSteerCompareKey {
    pub(super) message: String,
    pub(super) image_count: usize,
}

impl ChatWidget {
    pub(super) fn user_message_display_from_parts(
        message: String,
        text_elements: Vec<TextElement>,
        local_images: Vec<PathBuf>,
        remote_image_urls: Vec<String>,
    ) -> UserMessageDisplay {
        let replies = crate::async_question_reply::parse(&message);
        let (message, prompt_request_offset) =
            crate::user_prompt::extract_prompt_request_with_offset(&message);
        if let Some(replies) = replies.or_else(|| crate::async_question_reply::parse(message)) {
            return UserMessageDisplay {
                message: crate::async_question_reply::display_replies(&replies),
                replies,
                text_elements: Vec::new(),
                local_images,
                remote_image_urls,
            };
        }
        let prompt_request_end = prompt_request_offset + message.len();
        // Prompt context uses the same delimiter and stripping behavior as the desktop app and IDE
        // extension. The raw user message goes to the agent, but every surface renders only the
        // request after that delimiter, so keep elements inside the visible request and shift their
        // byte ranges to match.
        let text_elements = text_elements
            .into_iter()
            .filter_map(|element| {
                let range = element.byte_range;
                if range.start < prompt_request_offset || range.end > prompt_request_end {
                    return None;
                }

                Some(element.map_range(|range| ByteRange {
                    start: range.start - prompt_request_offset,
                    end: range.end - prompt_request_offset,
                }))
            })
            .collect();

        UserMessageDisplay {
            message: message.to_string(),
            replies: Vec::new(),
            remote_image_urls,
            local_images,
            text_elements,
        }
    }

    /// Build the legacy content key for app servers that do not echo submission IDs.
    pub(super) fn pending_steer_compare_key_from_items(
        items: &[UserInput],
    ) -> PendingSteerCompareKey {
        let mut message = String::new();
        let mut image_count = 0;

        for item in items {
            match item {
                UserInput::Text { text, .. } => message.push_str(text),
                UserInput::Image { .. } | UserInput::LocalImage { .. } => image_count += 1,
                UserInput::Audio { .. } // TODO: Include audio inputs in pending steer comparison.
                | UserInput::LocalAudio { .. } // TODO: Include audio inputs in pending steer comparison.
                | UserInput::Skill { .. }
                | UserInput::Mention { .. } => {}
            }
        }

        PendingSteerCompareKey {
            message,
            image_count,
        }
    }

    pub(crate) fn user_message_display_from_inputs(items: &[UserInput]) -> UserMessageDisplay {
        if items
            .iter()
            .any(|item| matches!(item, UserInput::Audio { .. } | UserInput::LocalAudio { .. }))
        {
            tracing::warn!("audio user inputs are not supported by the TUI and will be omitted");
        }
        // TODO(kc) preserve file-backed images when the TUI can resolve or replay them.
        if items.iter().any(|item| {
            matches!(
                item,
                UserInput::Image {
                    image: ImageReference::File { .. },
                    ..
                }
            )
        }) {
            tracing::warn!(
                "file-backed image inputs are not supported by the TUI and will be omitted"
            );
        }
        let mut message = String::new();
        let mut remote_image_urls = Vec::new();
        let mut local_images = Vec::new();
        let mut text_elements = Vec::new();

        for item in items {
            match item {
                UserInput::Text {
                    text,
                    text_elements: current_text_elements,
                    ..
                } => append_text_with_rebased_elements(
                    &mut message,
                    &mut text_elements,
                    text,
                    current_text_elements.iter().map(|element| {
                        let range = element.byte_range.clone();
                        TextElement::new(
                            range.clone().into(),
                            element
                                .placeholder()
                                .or_else(|| text.get(range.start..range.end))
                                .map(str::to_string),
                        )
                    }),
                ),
                UserInput::Image {
                    image: ImageReference::Inline { url },
                    ..
                } => remote_image_urls.push(url.clone()),
                UserInput::Image {
                    image: ImageReference::File { .. },
                    ..
                } => {}
                UserInput::LocalImage { path, .. } => local_images.push(path.clone()),
                UserInput::Audio { .. } // TODO: Include audio inputs in the user message display.
                | UserInput::LocalAudio { .. } // TODO: Include audio inputs in the user message display.
                | UserInput::Skill { .. }
                | UserInput::Mention { .. } => {}
            }
        }

        (message, text_elements) = crate::task_mentions::decode_task_links(&message, text_elements);

        Self::user_message_display_from_parts(
            message,
            text_elements,
            local_images,
            remote_image_urls,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingRecovery {
    Restore,
    Continued,
    Disconnected,
}

// Merge-safety anchor: live and parked recovery must choose the same entries, preserving receipt and history alignment. Neither disposition applies to future input.
pub(super) struct QueueRecovery<'a> {
    pub(super) queue: &'a mut VecDeque<QueuedUserMessage>,
    pub(super) pending: &'a mut VecDeque<PendingSteer>,
    pub(super) elected: &'a mut Vec<String>,
}

impl QueueRecovery<'_> {
    pub(super) fn hold(self) {
        self.mark(MessageDelivery::Held);
    }

    pub(super) fn request_interrupt(self) {
        self.mark(MessageDelivery::InterruptRequested);
    }

    pub(super) fn keep_uninterrupted_edits(self) {
        self.elected.clear();
        for message in self.queue {
            if let MessageDelivery::InterruptRequested(id) = &mut message.delivery {
                message.delivery = MessageDelivery::Held(id.take());
            }
        }
    }

    // Merge-safety anchor: both parked and live interruptions retain each elected ID until writable dequeue. A late receipt can still remove it.
    pub(super) fn interrupt(mut self) -> bool {
        if self
            .queue
            .iter()
            .any(|entry| matches!(entry.delivery, MessageDelivery::Unconfirmed(_)))
        {
            self.recover_pending(PendingRecovery::Continued);
        }
        let elected = std::mem::take(self.elected);
        let (retry, discarded): (Vec<_>, _) = self
            .pending
            .drain(..)
            .partition(|steer| steer.eligible_for_retry() && elected.contains(&steer.client_id));
        for steer in discarded.into_iter().rev() {
            self.prepend(steer, None);
        }
        if retry.is_empty() {
            self.mark(MessageDelivery::Interrupted);
            return false;
        }
        // Merge-safety anchor: an uncertain opener can block automatic release
        // across several explicit turns. Only retained cuts need a relative order.
        let batch = self
            .queue
            .iter()
            .filter_map(|entry| entry.delivery.interruption())
            .max()
            .unwrap_or_default()
            + 1;
        for entry in self.queue.iter_mut() {
            if entry.delivery == MessageDelivery::Unsent {
                entry.delivery = MessageDelivery::Deferred(batch);
            }
        }
        for steer in retry.into_iter().rev() {
            self.prepend(steer, Some(batch));
        }
        true
    }

    fn prepend(&mut self, steer: PendingSteer, batch: Option<usize>) {
        let hold = steer.manual_hold || steer.source == UserMessageSource::QuestionAnswer;
        self.queue
            .push_front(steer.into_queued(|client_id| match batch {
                Some(batch) => MessageDelivery::Retry {
                    client_id,
                    batch,
                    released: false,
                },
                None if hold => MessageDelivery::Held(Some(client_id)),
                None => MessageDelivery::Interrupted(Some(client_id)),
            }));
    }

    // An older unresolved transmission blocks automatic delivery. Only the existing Esc election
    // can keep its pending identity for a later interruption; never retry a new peer implicitly.
    pub(super) fn recover_pending(&mut self, recovery: PendingRecovery) {
        for _ in 0..self.pending.len() {
            let steer = self.pending.pop_back().expect("original pending steer");
            if recovery == PendingRecovery::Continued
                && steer.eligible_for_retry()
                && self.elected.contains(&steer.client_id)
            {
                self.pending.push_front(steer);
                continue;
            }
            let manual = steer.manual_hold;
            self.queue
                .push_front(steer.into_queued(|id| match recovery {
                    PendingRecovery::Disconnected => MessageDelivery::Unconfirmed(Some(id)),
                    _ if manual => MessageDelivery::Held(Some(id)),
                    PendingRecovery::Continued => MessageDelivery::Unconfirmed(Some(id)),
                    PendingRecovery::Restore => MessageDelivery::Unsent,
                }));
        }
    }

    pub(super) fn confirm(mut self, disconnected: bool, confirmed: impl Fn(&str) -> bool) {
        // Classify a late peer before a combined receipt page can remove the older uncertainty.
        if !disconnected && !self.elected.is_empty() && self.queue.iter().any(|entry| {
            matches!(&entry.delivery, MessageDelivery::Unconfirmed(Some(id)) if confirmed(id))
        }) {
            self.recover_pending(PendingRecovery::Continued);
        }
        self.pending
            .retain(|pending| !confirmed(&pending.client_id));
        self.retain(|message| !message.delivery.receipt_id().is_some_and(&confirmed));
    }

    // Merge-safety anchor: neither a receipt nor disposal of the last controller is a writable release.
    pub(super) fn retain(self, keep: impl Fn(&QueuedUserMessage) -> bool) {
        let mut cancellations = HashSet::new();
        self.queue.retain(|message| {
            if keep(message) {
                return true;
            }
            if let MessageDelivery::Retry {
                batch,
                released: false,
                ..
            } = message.delivery
            {
                cancellations.insert(batch);
            }
            false
        });
        self.cancel_unreleased(cancellations);
    }

    pub(super) fn remove_for_edit(self, index: usize) -> Option<QueuedUserMessage> {
        let message = self.queue.remove(index)?;
        if let MessageDelivery::Retry {
            batch,
            released: false,
            ..
        } = message.delivery
        {
            self.cancel_unreleased(HashSet::from([batch]));
        }
        Some(message)
    }

    fn cancel_unreleased(self, mut cancellations: HashSet<usize>) {
        if cancellations.is_empty() {
            return;
        }
        for entry in self.queue.iter() {
            if let MessageDelivery::Retry { batch, .. } = entry.delivery {
                cancellations.remove(&batch);
            }
        }
        if let Some(batch) = cancellations.into_iter().max() {
            self.mark_through(MessageDelivery::Interrupted, Some(batch));
        }
    }

    fn mark(self, ordinary: fn(Option<String>) -> MessageDelivery) {
        self.mark_through(ordinary, None);
    }

    fn mark_through(self, ordinary: fn(Option<String>) -> MessageDelivery, batch: Option<usize>) {
        let disposition = |source, id| {
            if source == UserMessageSource::QuestionAnswer {
                MessageDelivery::Held(id)
            } else {
                ordinary(id)
            }
        };
        for message in self.queue.iter_mut() {
            let covered = match batch {
                Some(cut) => message
                    .delivery
                    .interruption()
                    .is_some_and(|order| order <= cut),
                None => {
                    message.eligible_for_submission()
                        || matches!(
                            message.delivery,
                            MessageDelivery::InterruptRequested(_) | MessageDelivery::Deferred(_)
                        )
                }
            };
            if covered {
                message.delivery = disposition(
                    message.source,
                    message.delivery.receipt_id().map(str::to_owned),
                );
            }
        }
    }
}

impl ThreadInputState {
    pub(crate) fn has_pending_start(&self) -> bool {
        self.user_turn_pending_start
    }

    pub(crate) fn running_input_owner(&self) -> Option<&str> {
        if self.agent_turn_running && !self.user_turn_pending_start {
            self.input_turn_id.as_deref()
        } else {
            None
        }
    }

    pub(crate) fn rebind_running_input(&mut self, turn_id: &str) {
        if self
            .running_input_owner()
            .is_some_and(|owner| owner != turn_id)
        {
            self.queue_recovery().keep_uninterrupted_edits();
            self.input_turn_id = Some(turn_id.to_owned());
        }
    }

    pub(crate) fn retire_archived_input(&mut self) {
        self.questions = None;
        // Merge-safety anchor: disposal is not delivery evidence. Keep uncertain sends identified and return ordinary follow-ups to the editor.
        if self.user_turn_pending_start
            && let Some(client_id) = self.pending_user_message_client_id.take()
            && let Some(prompt) = self.safety_buffering_prompt.take()
        {
            self.queued_user_messages.push_front(QueuedUserMessage {
                source: self.safety_buffering_source,
                delivery: MessageDelivery::Unconfirmed(Some(client_id)),
                ..QueuedUserMessage::new(prompt, QueuedInputAction::Literal)
            });
        }
        self.retire_turn_ownership();
        self.queue_recovery().mark(MessageDelivery::Interrupted);
        self.reconnect_pending = !self.pending_steers.is_empty() || self.has_unconfirmed_messages();
    }

    pub(super) fn queue_recovery(&mut self) -> QueueRecovery<'_> {
        QueueRecovery {
            queue: &mut self.queued_user_messages,
            pending: &mut self.pending_steers,
            elected: &mut self.retry_steer_ids,
        }
    }

    pub(crate) fn hold_queued_input(&mut self) {
        self.queue_recovery().hold();
    }

    #[cfg(test)]
    pub(crate) fn has_manual_hold(&self) -> bool {
        self.queued_user_messages
            .iter()
            .any(|message| matches!(message.delivery, MessageDelivery::Held(_)))
            || self.pending_steers.iter().any(|steer| steer.manual_hold)
    }

    pub(crate) fn bind_receiptless_start(&mut self, turn_id: &str) {
        if self.user_turn_pending_start
            && self.pending_user_message_client_id.is_none()
            && self.input_turn_id.is_none()
        {
            self.input_turn_id = Some(turn_id.to_owned());
        }
    }

    fn retire_turn_ownership(&mut self) {
        self.queue_recovery().keep_uninterrupted_edits();
        self.user_turn_pending_start = false;
        self.pending_user_message_client_id = None;
        self.input_turn_id = None;
        self.task_running = false;
        self.agent_turn_running = false;
        self.safety_buffering_prompt = None;
    }

    pub(crate) fn note_input_receipt(&mut self, client_id: &str, turn_id: &str) {
        if self.user_turn_pending_start
            && self.input_turn_id.as_deref().is_none_or(|id| id == turn_id)
            && self.pending_user_message_client_id.as_deref() == Some(client_id)
        {
            self.input_turn_id = Some(turn_id.to_owned());
            self.safety_buffering_prompt = None;
        }
    }

    pub(crate) fn settle_input_terminals(
        &mut self,
        terminals: &HashMap<&str, codex_app_server_protocol::TurnStatus>,
        confirmed: &HashSet<&str>,
    ) {
        let terminal = self
            .input_turn_id
            .as_deref()
            .and_then(|id| terminals.get(id));
        if let Some(questions) = &mut self.questions {
            for owner in terminals.keys() {
                questions.retire(Some(owner));
            }
        }
        if !confirmed.is_empty() {
            let disconnected = self.reconnect_pending;
            self.queue_recovery()
                .confirm(disconnected, |id| confirmed.contains(id));
        }
        if let Some(status) = terminal {
            let interrupted = *status == codex_app_server_protocol::TurnStatus::Interrupted;
            if interrupted {
                if self.reconnect_pending {
                    self.hold_queued_input();
                } else {
                    self.queue_recovery().interrupt();
                }
            }
            if self.user_turn_pending_start
                && self.pending_user_message_client_id.is_some()
                && self.safety_buffering_prompt.is_some()
                && (self.reconnect_pending || self.has_unconfirmed_messages())
            {
                return;
            }
            self.retire_turn_ownership();
        }
    }

    // Merge-safety anchor: fork handoffs can carry local prompt input, never the original thread's question identities.
    pub(crate) fn for_fork(mut self) -> Self {
        self.questions = None;
        self.retry_steer_ids.clear();
        self.input_turn_id = None;
        for message in &mut self.queued_user_messages {
            if matches!(message.delivery, MessageDelivery::Deferred(_)) {
                message.delivery = MessageDelivery::Unsent;
            } else if matches!(
                message.delivery,
                MessageDelivery::Interrupted(_)
                    | MessageDelivery::InterruptRequested(_)
                    | MessageDelivery::Held(_)
                    | MessageDelivery::Retry { .. }
            ) {
                message.delivery = MessageDelivery::Held(None);
            }
        }
        self
    }

    pub(crate) fn hold_picker_input(&mut self, origin: PickerInputOrigin, release_initial: bool) {
        self.picker_input_release = hold_picker_input(
            origin,
            release_initial && self.initial_user_message.is_some(),
            &mut self.queued_user_messages,
        );
    }

    // Merge-safety anchor: a confirmed picker baseline must survive parked input restoration.
    pub(crate) fn apply_confirmed_model_selection(
        &mut self,
        model: &str,
        effort: &Option<ReasoningEffortConfig>,
    ) {
        self.current_collaboration_mode = self.current_collaboration_mode.with_updates(
            Some(model.to_string()),
            Some(effort.clone()),
            /*developer_instructions*/ None,
        );
        if let Some(mask) = self.active_collaboration_mask.as_mut() {
            mask.model = Some(model.to_string());
            mask.reasoning_effort = Some(effort.clone());
        }
    }

    pub(crate) fn has_unconfirmed_messages(&self) -> bool {
        self.queued_user_messages
            .iter()
            .any(|message| matches!(message.delivery, MessageDelivery::Unconfirmed(_)))
    }
}
