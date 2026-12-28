use super::ContextualUserFragment;
use codex_context_fragments::set_annotated_content;
use codex_context_fragments::to_annotated_content;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::input_text;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UserInstructions {
    pub(crate) directory: Option<String>,
    pub(crate) text: String,
}

impl UserInstructions {
    // Merge-safety anchor: prefix adoption retires only runtime-typed instructions, never matching user text.
    pub(crate) const KIND: &'static str = "agents_md.instructions";

    /// Returns false only when removing superseded instructions empties a suffix message.
    pub(crate) fn retain_other_parts(item: &mut ResponseItem) -> bool {
        let ResponseItem::Message {
            role,
            internal_chat_message_metadata_passthrough: Some(metadata),
            ..
        } = item
        else {
            return true;
        };
        if role != "user"
            || !metadata
                .content_item_kinds
                .as_ref()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Self::KIND))
        {
            return true;
        }
        let Some(mut parts) = to_annotated_content(item) else {
            unreachable!("annotated content is available for every message");
        };
        parts.retain(|part| part.kind().as_str() != Self::KIND);
        if parts.is_empty() {
            return false;
        }
        set_annotated_content(item, parts);
        true
    }
}

impl ContextualUserFragment for UserInstructions {
    fn content_metadata(&self) -> ContentItemMetadata {
        ContentItemMetadata::agents_md()
    }

    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind(Self::KIND.to_string())
    }

    fn role(&self) -> &'static str {
        "user"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("# AGENTS.md instructions", "</INSTRUCTIONS>")
    }

    fn body(&self) -> ContentItem {
        let directory = self
            .directory
            .as_ref()
            .map(|directory| format!(" for {directory}"))
            .unwrap_or_default();
        input_text(format!("{directory}\n\n<INSTRUCTIONS>\n{}\n", self.text))
    }
}
