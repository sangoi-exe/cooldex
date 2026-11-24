//! Guardian session identity, historical evidence, and bound-action data.

// Merge-safety anchor: retained request data must not restore the retired review action envelope or evaluator mappings.
mod approval_request;
mod context_mode;
mod prompt;
mod review_evidence;
mod sender_evidence;
mod session;
mod settings;

pub use approval_request::GuardianApprovalRequest;
pub use approval_request::GuardianMcpAnnotations;
pub use approval_request::GuardianNetworkAccessTrigger;
pub use context_mode::GuardianContextMode;
pub use prompt::guardian_truncate_text;
pub use review_evidence::GuardianAuthorizationVersion;
pub use review_evidence::GuardianReviewEvidence;
pub use review_evidence::GuardianReviewEvidenceRecord;
pub use review_evidence::GuardianRootSnapshot;
pub use review_evidence::GuardianUserInputSnapshot;
pub use sender_evidence::GuardianSenderExchange;
pub use sender_evidence::guardian_sender_exchanges;
pub use session::GUARDIAN_REVIEWER_NAME;
pub use session::is_basic_session_source;
pub use session::prompt_cache_key_override_for_review_session;
pub use settings::reviewer_tool_policy;
