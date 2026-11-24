//! Guardian history projections, transcript collection, and bounded evidence helpers.
// Merge-safety anchor: retain history and root projections without restoring the retired Guardian evaluator registry.

use codex_protocol::models::ResponseItem;

mod native_tool_call;

pub use action::ActionPresentation;
pub use action::PlannedAction;
pub use action::PlannedActionKind;
pub use action::action_for_review;
pub use authorization::GuardianRootMessage;
pub use authorization::RootConversationContent;
pub use preparation::root::RootAssistantCandidate;
pub use preparation::root::RootAssistantContent;
pub use preparation::root::RootConversationCandidates;
pub use preparation::root::RootConversationInput;
pub use preparation::root::RootConversationSource;
pub use preparation::root::RootDeliveredMessage;
pub use preparation::root::RootMessageCandidate;
pub use preparation::root::RootRetainedAssistant;
pub use section::ContextSection;

pub use entry::ConversationTranscriptEntry;
pub use entry::ConversationTranscriptEntryKind;
pub use entry::RetainedTranscriptSource;
pub use entry::TranscriptContent;
pub use history::TranscriptHistory;
pub use transcript::ConversationTranscriptConfig;
pub use transcript::ConversationTranscriptOptions;
pub use transcript::MANUAL_APPROVAL_DEVELOPER_PREFIX;
pub use transcript::TranscriptEntryLimits;
pub use transcript::TranscriptRetentionConfig;
pub use transcript::collect_transcript;
pub use transcript::is_inherited_manual_approval;
pub use truncation::truncate_text;

mod verified_answers;
pub use verified_answers::RenderedVerifiedAnswers;
pub use verified_answers::TrustedUserAnswer;
pub use verified_answers::collect_verified_answer_candidates;
pub use verified_answers::render_original_verified_answer;
pub use verified_answers::render_verified_answer;
pub use verified_answers::render_verified_answers;

mod retained_instructions;
pub use retained_instructions::RetainedInstructionItem;
pub use retained_instructions::retained_assistant_message;

mod action;
mod allocation;
pub use allocation::PreparedElasticContext;
mod enforcement;
pub(crate) use enforcement::BudgetPriority;
pub use enforcement::Budgeted;
pub use enforcement::HistoryTruncation;
pub(crate) use enforcement::Retention;
mod budget;
mod composition;
mod cursor;
pub use budget::DEFAULT_MAX_INPUT_TOKENS;
pub use budget::ElasticBudgetConfig;
pub use budget::ElasticSection;
pub use budget::ElasticSectionLimits;
pub use budget::ElasticSectionLimitsError;
pub use budget::REQUEST_TOKENS_BOUNDARIES;
pub use budget::REQUEST_TOKENS_METRIC;
pub use budget::RequestBudget;
pub use budget::SECTION_COST_BOUNDARIES;
pub use budget::SECTION_COST_METRIC;
pub use budget::SectionCost;
pub use budget::effective_input_token_limit;
pub use budget::estimate_input_tokens;
pub use budget::estimate_input_tokens_from_serialized_len;
pub use budget::request_token_bucket;
pub use cursor::TranscriptCursor;
pub use cursor::TranscriptMode;
pub use cursor::TranscriptSelection;
mod preparation;
pub use codex_protocol::TranscriptFormat;
pub use composition::CollectedContext;
pub use composition::ComposedContext;
pub use composition::ContextPresentation;
pub use composition::MAX_TEXT_PART_ESTIMATED_TOKENS;
pub use composition::PreparedTranscript;
pub use preparation::ContextBudgeting;
pub use preparation::ContextProfile;
pub use preparation::root::PreparedRootContext;
pub use preparation::root::prepare_root_context;
mod authorization;
mod entry;
mod history;
mod images;
pub use node_repl::NodeReplContext;
pub use node_repl::NodeReplResponse;
pub use node_repl::NodeReplReviewEvidenceMode;
pub use node_repl::RenderedNodeReplEvidence;
use preparation::repl as node_repl;
mod permissions;
pub use images::TranscriptImageInput;
pub use images::TranscriptImages;
mod guardian_tool_descriptions;
pub use guardian_tool_descriptions::GuardianToolDescriptions;
mod trusted_skills;
mod trusted_tool;
pub use trusted_skills::TrustedSkills;
pub use trusted_tool::TrustedTool;
pub use trusted_tool::TrustedToolSource;
mod reviews;
pub use reviews::MAX_PREVIOUS_REVIEWS;
pub use reviews::PreviousReview;
pub use reviews::PreviousReviews;
pub use reviews::RenderedReviewEvidence;
pub use reviews::ReviewEvidence;
pub use reviews::render_review_evidence;
pub use truncation::TruncationObservation;
mod section;
pub use permissions::PermissionContext;
mod transcript;
mod transcript_record;
pub use transcript_record::TRANSCRIPT_JSON_INSTRUCTIONS;
pub use transcript_record::TranscriptRecord;
mod truncation;

/// Consumer for which a Guardian context is composed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextTarget {
    /// The reusable synchronous Guardian reviewer.
    Sync,
    /// The asynchronous Guardian action scorer.
    Async,
}

/// Supplies repeatable, zero-copy access to a host-owned conversation snapshot.
///
/// Implementations return a fresh iterator for every call without cloning response items or taking ownership away from the host.
pub trait SectionHistory: Send + Sync {
    /// Returns borrowed response items in their original conversation order.
    fn items(&self) -> Box<dyn Iterator<Item = &ResponseItem> + Send + '_>;

    /// Original source metadata stays attached to the exact unshortened history item.
    /// Legacy providers cannot establish completeness from a message ID alone.
    fn items_with_sources(
        &self,
    ) -> Box<dyn Iterator<Item = (&ResponseItem, Option<&codex_history::RetainedSource>)> + Send + '_>
    {
        Box::new(self.items().map(|item| (item, None)))
    }

    /// Bounded host-owned facts from the same snapshot as the current items.
    fn retained_context(&self) -> Option<&codex_history::RetainedContext> {
        None
    }
}

impl SectionHistory for Vec<ResponseItem> {
    fn items(&self) -> Box<dyn Iterator<Item = &ResponseItem> + Send + '_> {
        Box::new(self.iter())
    }
}

impl<const LENGTH: usize> SectionHistory for [ResponseItem; LENGTH] {
    fn items(&self) -> Box<dyn Iterator<Item = &ResponseItem> + Send + '_> {
        Box::new(self.iter())
    }
}

/// A section could not provide the evidence needed for a valid review context.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SectionError {
    /// One native message or tool-call ID identifies different evidence.
    ConflictingNativeMessage,
    /// Configured reservations must neither overcommit nor underfill the nominal budget.
    SectionMinimumTotalMismatch { total: u128 },
    /// A section cannot be delivered by the requested consumer.
    UnsupportedDelivery { section: &'static str },
    /// Supplied evidence exceeds the section's count or rendered-size limit.
    EvidenceLimitExceeded { section: &'static str },
}

impl std::fmt::Display for SectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SectionMinimumTotalMismatch { total } => write!(
                formatter,
                "elastic section minimums must sum to DEFAULT_MAX_INPUT_TOKENS ({DEFAULT_MAX_INPUT_TOKENS}), got {total}"
            ),
            Self::ConflictingNativeMessage => {
                formatter.write_str("conflicting native messages or tool calls share an ID")
            }
            Self::UnsupportedDelivery { section } => {
                write!(formatter, "unsupported delivery for section {section}")
            }
            Self::EvidenceLimitExceeded { section } => {
                write!(formatter, "evidence exceeds limits for section {section}")
            }
        }
    }
}

impl std::error::Error for SectionError {}
