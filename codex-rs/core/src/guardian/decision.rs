//! Preserves independent approval outcomes while unavailable automatic review is retired.

use codex_protocol::protocol::ReviewDecision;
use tokio_util::sync::CancellationToken;

use super::GuardianApprovalRequest;
use super::GuardianReviewContext;
use super::runtime::validate;
use crate::session::session::Session;

// Merge-safety anchor: Full Access alone prepares and validates the bound action; ordinary user routing must not restore the retired evaluator.
/// `None` requests the existing user flow; it is never an implicit approval here.
pub(crate) async fn independent_approval_decision(
    session: &Session,
    context: &GuardianReviewContext,
    request: impl FnOnce() -> std::io::Result<GuardianApprovalRequest>,
    external_cancel: Option<&CancellationToken>,
) -> Option<ReviewDecision> {
    let (_, history_reset) = session.history_reset().await;
    let turn = context.turn();
    let decision = if context.environments().has_full_access(
        context.approval_policy,
        &turn.config.permissions.effective_permission_profile(),
    ) {
        Some(match validate(request(), context) {
            Ok(_) => ReviewDecision::Approved,
            Err(decision) => decision,
        })
    } else {
        None
    };
    if history_reset.is_cancelled() || external_cancel.is_some_and(CancellationToken::is_cancelled)
    {
        Some(ReviewDecision::Abort)
    } else {
        decision
    }
}
