//! Prepares and validates host approval actions.

use codex_protocol::protocol::ReviewDecision;
use codex_utils_path_uri::PathConvention;

use super::GuardianApprovalRequest;
use super::GuardianReviewContext;
use crate::tools::sandboxing::ApprovalAction;

pub(crate) fn from_approval_action(
    action: ApprovalAction,
    context: &GuardianReviewContext,
) -> std::io::Result<GuardianApprovalRequest> {
    let exec_command_cwd_convention = match &action {
        ApprovalAction::ExecCommand {
            environment_id,
            cwd,
            ..
        } => Some(
            match context
                .environments()
                .turn_environments()
                .find(|environment| environment.selection.environment_id == *environment_id)
                .and_then(|environment| environment.executor_platform_os.as_deref())
            {
                Some("windows") => PathConvention::Windows,
                Some(_) => PathConvention::Posix,
                // Legacy executors did not report their OS. Preserve the
                // previous spelling-based behavior for those executors.
                None => cwd
                    .infer_path_convention()
                    .unwrap_or_else(PathConvention::native),
            },
        ),
        _ => None,
    };
    action.into_guardian_request(exec_command_cwd_convention)
}

// Merge-safety anchor: independent Full Access still validates bound actions without a reviewer host.
/// Preserve the checks previously made before entering Guardian from tool approvals.
pub(super) fn validate(
    request: std::io::Result<GuardianApprovalRequest>,
    context: &GuardianReviewContext,
) -> Result<GuardianApprovalRequest, ReviewDecision> {
    let request = request.map_err(|error| {
        tracing::error!(%error, "failed to build automatic approval action");
        ReviewDecision::denied("automatic approval review could not prepare the action")
    })?;
    if let Some(environment_id) = request.target_environment_id()
        && !context
            .environments()
            .turn_environments()
            .any(|environment| environment.selection.environment_id == environment_id)
    {
        let message = if matches!(&request, GuardianApprovalRequest::WriteStdin { .. }) {
            "automatic approval review cannot access the terminal's environment; select it before retrying"
        } else {
            "automatic approval review cannot access the request's environment"
        };
        return Err(ReviewDecision::denied(message));
    }
    Ok(request)
}
