//! Central approval policy-stage execution and reviewer routing.
//! Managed human checkpoints cannot be satisfied by hooks, automated review, or reusable approvals.

use crate::command_canonicalization::canonicalize_command_for_approval;
use crate::config::ConstraintError;
use crate::config::ConstraintResult;
use crate::exec_policy::prompt_is_rejected_by_policy;
use crate::guardian::GuardianNetworkAccessTrigger;
use crate::guardian::GuardianReviewContext;
use crate::guardian::independent_approval_decision;
use crate::hook_runtime::run_permission_request_hooks;
use crate::mcp_tool_call::request_mcp_tool_user_approval;
use crate::sandboxing::SandboxPermissions;
use crate::session::NetworkApprovalTurn;
use crate::session::session::Session;
use crate::session::step_settings::validate_live_approval_review;
use crate::tools::hook_names::HookToolName;
use crate::tools::runtimes::apply_patch::ApplyPatchApprovalKey;
use crate::tools::runtimes::unified_exec::UnifiedExecApprovalKey;
use crate::tools::sandboxing::ExecApprovalRequirement;
use crate::tools::sandboxing::PermissionRequestPayload;
use crate::tools::sandboxing::ToolError;
use crate::tools::sandboxing::with_cached_approval;
use codex_config::types::AppToolApproval;
use codex_hooks::PermissionRequestDecision;
use codex_otel::ToolDecisionSource;
use codex_prompts::ResolvedModelMessages;
use codex_protocol::approvals::ExecApprovalKind;
use codex_protocol::approvals::ExecPolicyAmendment;
use codex_protocol::approvals::NetworkApprovalContext;
use codex_protocol::approvals::NetworkApprovalProtocol;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::error::CodexErr;
use codex_protocol::mcp_approval_meta::McpApprovalCancellationReason;
use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::Event;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::FileChange;
use codex_protocol::protocol::NetworkPolicyRuleAction;
use codex_protocol::protocol::ReviewDecision;
use codex_protocol::protocol::WarningEvent;
use codex_tools::ToolName;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathConvention;
use codex_utils_path_uri::PathUri;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::error;

#[derive(Clone)]
pub(crate) struct ApprovalContext {
    /// Preserve the command's policy result through review and retries. Other actions
    /// use their existing reviewer routing without an execution policy requirement.
    pub(crate) exec_requirement: Option<ExecApprovalRequirement>,
    pub(crate) review_context: GuardianReviewContext,
    pub(crate) cancellation_token: Option<CancellationToken>,
    pub(crate) call_id: String,
    pub(crate) tool_name: ToolName,
    pub(crate) approval_reason: Option<String>,
    pub(crate) retry_reason: Option<String>,
    pub(crate) network_approval_context: Option<NetworkApprovalContext>,
}

impl ApprovalContext {
    fn requires_human_approval(&self) -> bool {
        matches!(
            self.exec_requirement,
            Some(ExecApprovalRequirement::NeedsHumanApproval { .. })
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ApprovalAction {
    ExecCommand {
        id: String,
        environment_id: String,
        command: Vec<String>,
        hook_command: String,
        cwd: PathUri,
        sandbox_permissions: SandboxPermissions,
        additional_permissions: Option<AdditionalPermissionProfile>,
        justification: Option<String>,
        tty: bool,
        proposed_execpolicy_amendment: Option<ExecPolicyAmendment>,
    },
    WriteStdin {
        id: String,
        approval_id: String,
        environment_id: String,
        process_id: i32,
        original_command: String,
        input: String,
        cwd: PathUri,
        tty: bool,
        sandbox_permissions: SandboxPermissions,
        additional_permissions: Option<AdditionalPermissionProfile>,
        additional_permissions_preapproved: bool,
    },
    ApplyPatch {
        id: String,
        environment_id: String,
        cwd: PathUri,
        files: Vec<PathUri>,
        patch: String,
        changes: Arc<HashMap<PathBuf, FileChange>>,
        permissions_preapproved: bool,
    },
    McpToolCall {
        id: String,
        environment_id: String,
        server: String,
        tool_name: String,
        arguments: Option<serde_json::Value>,
        connector_id: Option<String>,
        connector_name: Option<String>,
        connector_description: Option<String>,
        connected_account_email: Option<String>,
        tool_title: Option<String>,
        tool_description: Option<String>,
        annotations: Option<crate::guardian::GuardianMcpAnnotations>,
        hook_tool_name: HookToolName,
        approval_policy: AskForApproval,
        reviewer: ApprovalsReviewer,
        approval_mode: AppToolApproval,
        allow_session_remember: bool,
        allow_persistent_approval: bool,
        prompt_permissions: Option<(String, Arc<codex_file_system::FileSystemSandboxContext>)>,
    },
    NetworkAccess {
        id: String,
        turn_id: String,
        environment_id: String,
        target: String,
        host: String,
        protocol: NetworkApprovalProtocol,
        port: u16,
        trigger: Option<GuardianNetworkAccessTrigger>,
        hook_command: String,
        hook_run_id: String,
        command: Vec<String>,
        cwd: AbsolutePathBuf,
    },
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum ApprovalCacheKey {
    ExecCommand(UnifiedExecApprovalKey),
    ApplyPatch(ApplyPatchApprovalKey),
}

impl ApprovalAction {
    fn hook_environment_id(&self) -> &str {
        match self {
            Self::ExecCommand { environment_id, .. }
            | Self::WriteStdin { environment_id, .. }
            | Self::ApplyPatch { environment_id, .. }
            | Self::McpToolCall { environment_id, .. }
            | Self::NetworkAccess { environment_id, .. } => environment_id,
        }
    }

    pub(crate) fn permission_request_payload(&self) -> PermissionRequestPayload {
        let mut payload = match self {
            Self::ExecCommand {
                hook_command,
                justification,
                cwd,
                ..
            } => PermissionRequestPayload::bash(
                hook_command.clone(),
                justification.clone(),
                cwd.clone(),
            ),
            Self::WriteStdin {
                id,
                approval_id,
                environment_id,
                process_id,
                original_command: _,
                input,
                cwd,
                tty,
                sandbox_permissions,
                additional_permissions,
                additional_permissions_preapproved: _,
            } => PermissionRequestPayload {
                tool_name: HookToolName::new("write_stdin"),
                tool_cwd: Some(cwd.clone()),
                tool_input: serde_json::json!({
                    "session_id": process_id,
                    "chars": input,
                    "parent_call_id": id,
                    "approval_id": approval_id,
                    "environment_id": environment_id,
                    "cwd": cwd,
                    "tty": tty,
                    "sandbox_permissions": sandbox_permissions,
                    "additional_permissions": additional_permissions,
                }),
            },
            Self::ApplyPatch { patch, .. } => PermissionRequestPayload {
                tool_name: HookToolName::apply_patch(),
                tool_cwd: None,
                tool_input: serde_json::json!({ "command": patch }),
            },
            Self::McpToolCall {
                hook_tool_name,
                arguments,
                ..
            } => PermissionRequestPayload {
                tool_name: hook_tool_name.clone(),
                tool_cwd: None,
                tool_input: arguments
                    .clone()
                    .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new())),
            },
            Self::NetworkAccess {
                hook_command,
                target,
                cwd,
                trigger,
                ..
            } => PermissionRequestPayload::bash(
                hook_command.clone(),
                Some(format!("network-access {target}")),
                trigger.as_ref().map_or_else(
                    || PathUri::from_abs_path(cwd),
                    |trigger| trigger.cwd.clone(),
                ),
            ),
        };
        // Command hooks run on the host. Keep remote paths in the action's
        // original tool input, but never use them as the hook's top-level cwd.
        if matches!(
            self,
            Self::ExecCommand { environment_id, .. }
                | Self::WriteStdin { environment_id, .. }
                | Self::NetworkAccess { environment_id, .. }
                if environment_id != codex_exec_server::LOCAL_ENVIRONMENT_ID
        ) {
            payload.tool_cwd = None;
        }
        payload
    }

    pub(crate) fn cache_keys(&self) -> Vec<ApprovalCacheKey> {
        match self {
            Self::ExecCommand {
                environment_id,
                command,
                cwd,
                tty,
                sandbox_permissions,
                additional_permissions,
                ..
            } => vec![ApprovalCacheKey::ExecCommand(UnifiedExecApprovalKey {
                environment_id: environment_id.clone(),
                executable: command.first().cloned(),
                command: canonicalize_command_for_approval(command),
                cwd: cwd.clone(),
                tty: *tty,
                sandbox_permissions: *sandbox_permissions,
                additional_permissions: additional_permissions.clone(),
            })],
            Self::McpToolCall { .. } | Self::NetworkAccess { .. } | Self::WriteStdin { .. } => {
                Vec::new()
            }
            Self::ApplyPatch {
                environment_id,
                files,
                ..
            } => files
                .iter()
                .cloned()
                .map(|path| {
                    ApprovalCacheKey::ApplyPatch(ApplyPatchApprovalKey {
                        environment_id: environment_id.clone(),
                        path,
                    })
                })
                .collect(),
        }
    }

    pub(crate) fn into_guardian_request(
        self,
        exec_command_cwd_convention: Option<PathConvention>,
    ) -> std::io::Result<crate::guardian::GuardianApprovalRequest> {
        Ok(match self {
            Self::ExecCommand {
                id,
                environment_id,
                command,
                cwd,
                sandbox_permissions,
                additional_permissions,
                justification,
                tty,
                ..
            } => crate::guardian::GuardianApprovalRequest::ExecCommand {
                id,
                environment_id,
                command,
                guardian_cwd: codex_utils_path_uri::LegacyAppPathString::from_path_uri(
                    &cwd,
                    exec_command_cwd_convention.ok_or_else(|| {
                        std::io::Error::other("missing exec command cwd convention")
                    })?,
                )
                .map_err(std::io::Error::other)?,
                cwd,
                sandbox_permissions,
                additional_permissions,
                justification,
                tty,
            },
            Self::WriteStdin {
                id,
                approval_id,
                environment_id,
                process_id,
                original_command,
                input,
                cwd,
                tty,
                sandbox_permissions,
                additional_permissions,
                additional_permissions_preapproved: _,
            } => crate::guardian::GuardianApprovalRequest::WriteStdin {
                id,
                approval_id,
                environment_id,
                process_id,
                original_command,
                input,
                cwd,
                tty,
                sandbox_permissions,
                additional_permissions,
            },
            Self::ApplyPatch {
                id,
                environment_id,
                cwd,
                files,
                patch,
                ..
            } => crate::guardian::GuardianApprovalRequest::ApplyPatch {
                id,
                environment_id,
                cwd,
                files,
                patch,
            },
            Self::McpToolCall {
                id,
                server,
                tool_name,
                arguments,
                connector_id,
                connector_name,
                connector_description,
                connected_account_email,
                tool_title,
                tool_description,
                annotations,
                prompt_permissions,
                ..
            } => crate::guardian::GuardianApprovalRequest::McpToolCall {
                id,
                server,
                tool_name,
                arguments,
                connector_id,
                connector_name,
                connector_description,
                connected_account_email,
                tool_title,
                tool_description,
                annotations,
                prompt_permissions,
            },
            Self::NetworkAccess {
                id,
                turn_id,
                environment_id,
                target,
                host,
                protocol,
                port,
                trigger,
                ..
            } => crate::guardian::GuardianApprovalRequest::NetworkAccess {
                id,
                turn_id,
                environment_id,
                target,
                host,
                protocol,
                port,
                trigger,
            },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalResolutionSource {
    Hook,
    Config,
    User,
}

/// Preserves the approval path even when the decision becomes a tool error.
/// The source identifies the resolution path, not the actor that caused cancellation.
#[must_use]
pub(crate) struct ApprovalResult {
    pub(crate) result: Result<ReviewDecision, ToolError>,
    pub(crate) source: Option<ApprovalResolutionSource>,
    pub(crate) cancellation_reason: Option<McpApprovalCancellationReason>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalResolution {
    pub(crate) decision: ReviewDecision,
    pub(crate) source: ApprovalResolutionSource,
    pub(crate) cancellation_reason: Option<McpApprovalCancellationReason>,
}

impl ApprovalResolution {
    pub(super) fn user(decision: ReviewDecision) -> Self {
        Self {
            decision,
            source: ApprovalResolutionSource::User,
            cancellation_reason: None,
        }
    }

    fn into_tool_result(self, model_info: &ModelInfo) -> Result<ReviewDecision, ToolError> {
        let source = self.source;
        match self.decision {
            ReviewDecision::ApprovedMcpPolicyAmendment => {
                error!("Tool approval received ApprovedMcpPolicyAmendment");
                Err(ToolError::Rejected(
                    "Error while requesting approval".to_string(),
                ))
            }
            ReviewDecision::NetworkPolicyAmendment {
                network_policy_amendment,
            } if network_policy_amendment.action == NetworkPolicyRuleAction::Deny => {
                let rejection = match source {
                    ApprovalResolutionSource::Hook | ApprovalResolutionSource::Config => {
                        "rejected by configuration"
                    }
                    ApprovalResolutionSource::User => "rejected by user",
                };
                Err(ToolError::Rejected(rejection.to_string()))
            }
            ReviewDecision::Denied { rejection } => Err(ToolError::Rejected(rejection)),
            ReviewDecision::TimedOut => Err(ToolError::Rejected(
                ResolvedModelMessages::from_model(model_info)
                    .auto_review()
                    .timeout_instructions
                    .to_string(),
            )),
            ReviewDecision::Abort => Err(ToolError::Codex(CodexErr::TurnAborted)),
            decision => Ok(decision),
        }
    }
}

fn decision_grants_approval(decision: &ReviewDecision) -> bool {
    match decision {
        ReviewDecision::Approved
        | ReviewDecision::ApprovedExecpolicyAmendment { .. }
        | ReviewDecision::ApprovedForSession
        | ReviewDecision::ApprovedMcpPolicyAmendment => true,
        ReviewDecision::NetworkPolicyAmendment {
            network_policy_amendment,
        } => network_policy_amendment.action == NetworkPolicyRuleAction::Allow,
        ReviewDecision::Denied { .. } | ReviewDecision::TimedOut | ReviewDecision::Abort => false,
    }
}

pub(crate) fn routes_approval_policy_to_automatic_review(
    policy: AskForApproval,
    reviewer: ApprovalsReviewer,
) -> bool {
    matches!(
        policy,
        AskForApproval::OnRequest | AskForApproval::Granular(_)
    ) && reviewer == ApprovalsReviewer::AutoReview
}

impl Session {
    // Merge-safety anchor: action shortcuts cannot substitute for required unavailable review.
    // Merge-safety anchor: mandatory automatic review must be refused before the independent Full Access shortcut.
    pub(crate) async fn check_mandatory_approval_review(
        &self,
        model: Option<&str>,
    ) -> ConstraintResult<()> {
        let config = self.get_config().await;
        let requirements = config.config_layer_stack.requirements();
        let unavailable = match model {
            Some(model) => {
                validate_live_approval_review(requirements, model, ApprovalsReviewer::User).is_err()
            }
            None => requirements
                .approvals_reviewer
                .can_set(&ApprovalsReviewer::User)
                .is_err(),
        };
        if unavailable {
            return Err(ConstraintError::AutomaticReviewUnavailable);
        }
        Ok(())
    }

    pub(crate) async fn check_action_approval_review(
        &self,
        model: Option<&str>,
        approval_policy: AskForApproval,
        approvals_reviewer: ApprovalsReviewer,
    ) -> ConstraintResult<()> {
        self.check_mandatory_approval_review(model).await?;
        if routes_approval_policy_to_automatic_review(approval_policy, approvals_reviewer) {
            return Err(ConstraintError::AutomaticReviewUnavailable);
        }
        Ok(())
    }

    async fn check_approval_requirement(
        &self,
        action: &ApprovalAction,
        ctx: &ApprovalContext,
    ) -> Result<(), ToolError> {
        let mut approval_policy = ctx.review_context.approval_policy;
        let mut approvals_reviewer = ctx.review_context.approvals_reviewer;
        if ctx.requires_human_approval() {
            if let Some(reason) =
                prompt_is_rejected_by_policy(approval_policy, /*prompt_is_rule*/ true)
            {
                return Err(ToolError::Rejected(reason.to_string()));
            }
            // A managed human-only checkpoint is not routed by a selected reviewer.
            approvals_reviewer = ApprovalsReviewer::User;
        } else if let ApprovalAction::McpToolCall {
            approval_policy: mcp_policy,
            reviewer,
            ..
        } = action
        {
            approval_policy = *mcp_policy;
            approvals_reviewer = *reviewer;
        }
        self.check_action_approval_review(
            Some(&ctx.review_context.model_info.slug),
            approval_policy,
            approvals_reviewer,
        )
        .await
        .map_err(|error| ToolError::Rejected(error.to_string()))
    }

    async fn can_cache_user_approval(&self, ctx: &ApprovalContext) -> bool {
        self.check_mandatory_approval_review(Some(&ctx.review_context.model_info.slug))
            .await
            .is_ok()
            && ctx
                .cancellation_token
                .as_ref()
                .is_none_or(|token| !token.is_cancelled())
    }

    pub(crate) async fn request_approval(
        self: &Arc<Self>,
        action: ApprovalAction,
        ctx: ApprovalContext,
    ) -> ApprovalResult {
        self.request_approval_with_user_prompt(
            &action,
            &ctx,
            self.request_user_approval(&action, &ctx),
        )
        .await
    }

    pub(super) async fn request_approval_with_user_prompt(
        self: &Arc<Self>,
        action: &ApprovalAction,
        ctx: &ApprovalContext,
        user_prompt: impl Future<Output = ApprovalResolution>,
    ) -> ApprovalResult {
        if ctx.requires_human_approval()
            && let Err(err) = self.check_approval_requirement(action, ctx).await
        {
            return ApprovalResult {
                result: Err(err),
                source: None,
                cancellation_reason: None,
            };
        }
        // Retained authority outside current grants needs a new sandbox approval.
        // Current grants permit review of the input; they never approve the input itself.
        let policy = ctx.review_context.turn().approval_policy();
        if matches!(action, ApprovalAction::WriteStdin { sandbox_permissions, additional_permissions_preapproved, .. }
            if sandbox_permissions.requests_sandbox_override()
                && (!additional_permissions_preapproved || matches!(policy, AskForApproval::Never)))
            && let Some(reason) =
                prompt_is_rejected_by_policy(policy, /*prompt_is_rule*/ false)
        {
            return ApprovalResult {
                result: Err(ToolError::Rejected(reason.to_string())),
                source: None,
                cancellation_reason: None,
            };
        }
        let is_mcp_tool_call = matches!(action, ApprovalAction::McpToolCall { .. });
        let is_network_approval = matches!(action, ApprovalAction::NetworkAccess { .. });
        let permission_request_run_id = match action {
            ApprovalAction::NetworkAccess { hook_run_id, .. } => hook_run_id.clone(),
            _ if ctx.retry_reason.is_some() => format!("{}:retry", ctx.call_id),
            _ => ctx.call_id.clone(),
        };

        // Hook denials always win. Managed checkpoints require a person even
        // when a hook allows the action or the session uses automatic review.
        let hook_decision = run_permission_request_hooks(
            self,
            &ctx.review_context,
            &permission_request_run_id,
            action.permission_request_payload(),
            action.hook_environment_id(),
        )
        .await;
        if !matches!(&hook_decision, Some(PermissionRequestDecision::Deny { .. }))
            && let Err(err) = self.check_approval_requirement(action, ctx).await
        {
            return ApprovalResult {
                result: Err(err),
                source: None,
                cancellation_reason: None,
            };
        }
        let mut resolution = match hook_decision {
            Some(PermissionRequestDecision::Allow) if !ctx.requires_human_approval() => {
                ApprovalResolution {
                    decision: ReviewDecision::Approved,
                    source: ApprovalResolutionSource::Hook,
                    cancellation_reason: None,
                }
            }
            Some(PermissionRequestDecision::Deny { message }) => ApprovalResolution {
                decision: ReviewDecision::denied(message),
                source: ApprovalResolutionSource::Hook,
                cancellation_reason: None,
            },
            Some(PermissionRequestDecision::Allow) | None => {
                self.request_independent_or_user_approval(action, ctx, user_prompt)
                    .await
            }
        };
        if decision_grants_approval(&resolution.decision) {
            if let Err(ToolError::Rejected(reason)) =
                self.check_approval_requirement(action, ctx).await
            {
                resolution.decision = ReviewDecision::denied(reason);
            }
            if ctx.requires_human_approval()
                && ctx
                    .cancellation_token
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled)
            {
                resolution.decision = ReviewDecision::Abort;
            }
        }
        // Merge-safety anchor: persist a command approval only after the issuing step's live review checks.
        if let ReviewDecision::ApprovedExecpolicyAmendment {
            proposed_execpolicy_amendment,
        } = &resolution.decision
            && resolution.source == ApprovalResolutionSource::User
            && matches!(
                action,
                ApprovalAction::ExecCommand { .. }
                    | ApprovalAction::WriteStdin { .. }
                    | ApprovalAction::NetworkAccess { .. }
            )
            && ctx
                .cancellation_token
                .as_ref()
                .is_none_or(|token| !token.is_cancelled())
            && let Err(err) = self
                .persist_execpolicy_amendment(proposed_execpolicy_amendment)
                .await
        {
            let message = format!("Failed to apply execpolicy amendment: {err}");
            tracing::warn!("{message}");
            self.send_event_raw(Event {
                id: ctx.review_context.turn().sub_id.clone(),
                rollout_origin: None,
                msg: EventMsg::Warning(WarningEvent { message }),
            })
            .await;
        }
        // Network approvals record their final telemetry after validation and persistence.
        if !is_network_approval {
            record_resolution(ctx, &resolution);
        }
        let source = Some(resolution.source);
        let cancellation_reason = resolution.cancellation_reason;
        if is_mcp_tool_call && resolution.decision == ReviewDecision::ApprovedMcpPolicyAmendment {
            return ApprovalResult {
                result: Ok(resolution.decision),
                source,
                cancellation_reason,
            };
        }
        if is_network_approval {
            match (&resolution.decision, resolution.source) {
                (
                    ReviewDecision::NetworkPolicyAmendment {
                        network_policy_amendment,
                    },
                    _,
                ) if network_policy_amendment.action == NetworkPolicyRuleAction::Deny => {
                    return ApprovalResult {
                        result: Ok(resolution.decision),
                        source,
                        cancellation_reason,
                    };
                }
                (ReviewDecision::Abort, ApprovalResolutionSource::Config) => {
                    return ApprovalResult {
                        result: Err(ToolError::Rejected("approval was cancelled".to_string())),
                        source,
                        cancellation_reason,
                    };
                }
                _ => {}
            }
        }
        ApprovalResult {
            result: resolution.into_tool_result(ctx.review_context.turn().model_info()),
            source,
            cancellation_reason,
        }
    }

    async fn request_independent_or_user_approval(
        self: &Arc<Self>,
        action: &ApprovalAction,
        ctx: &ApprovalContext,
        user_prompt: impl Future<Output = ApprovalResolution>,
    ) -> ApprovalResolution {
        if ctx.requires_human_approval() {
            return user_prompt.await;
        }
        let mut context = ctx.review_context.clone();
        if let ApprovalAction::McpToolCall {
            approval_policy, ..
        } = action
        {
            context.approval_policy = *approval_policy;
        }
        // Merge-safety anchor: network approvals share the ordinary independent decision and cancellation path.
        if let Some(decision) = independent_approval_decision(
            self.as_ref(),
            &context,
            || crate::guardian::from_approval_action(action.clone(), &context),
            ctx.cancellation_token.as_ref(),
        )
        .await
        {
            ApprovalResolution {
                cancellation_reason: (decision == ReviewDecision::Abort)
                    .then_some(McpApprovalCancellationReason::Interrupted),
                decision,
                source: ApprovalResolutionSource::Config,
            }
        } else {
            user_prompt.await
        }
    }

    pub(super) async fn request_user_approval(
        &self,
        action: &ApprovalAction,
        ctx: &ApprovalContext,
    ) -> ApprovalResolution {
        let decision = match action {
            ApprovalAction::ExecCommand {
                environment_id,
                command,
                cwd,
                additional_permissions,
                justification,
                proposed_execpolicy_amendment,
                ..
            } => {
                let reason = ctx
                    .retry_reason
                    .clone()
                    .or_else(|| ctx.approval_reason.clone())
                    .or_else(|| justification.clone());
                let human_once = ctx.requires_human_approval();
                let request = || async {
                    self.request_command_approval(
                        ctx.review_context.turn(),
                        if human_once {
                            ExecApprovalKind::HumanCommand
                        } else {
                            ExecApprovalKind::Command
                        },
                        ctx.review_context.model_context(),
                        ctx.call_id.clone(),
                        Some(&ctx.call_id),
                        human_once.then(|| uuid::Uuid::new_v4().to_string()),
                        Some(environment_id.clone()),
                        command.clone(),
                        cwd.clone(),
                        reason,
                        if human_once {
                            None
                        } else {
                            ctx.network_approval_context
                                .clone()
                                .map(|context| (context, NetworkApprovalTurn::AnyActive))
                        },
                        if human_once {
                            None
                        } else {
                            proposed_execpolicy_amendment.clone()
                        },
                        additional_permissions.clone(),
                        human_once.then(|| {
                            vec![
                                ReviewDecision::Approved,
                                ReviewDecision::denied("rejected by user"),
                                ReviewDecision::Abort,
                            ]
                        }),
                        /*plugin_attribution_override*/ None,
                    )
                    .await
                };
                if human_once {
                    request().await
                } else {
                    let tool_name = "unified_exec";
                    let policy_fingerprint = ctx
                        .review_context
                        .environments()
                        .turn_environments()
                        .find(|environment| environment.selection.environment_id == *environment_id)
                        .and_then(|environment| environment.config().exec_policy.as_ref())
                        .map(codex_execpolicy::RequirementsExecPolicy::fingerprint);
                    let cache_keys = action
                        .cache_keys()
                        .into_iter()
                        .map(|key| (key, &policy_fingerprint))
                        .collect();
                    with_cached_approval(
                        &self.services,
                        tool_name,
                        cache_keys,
                        request,
                        self.can_cache_user_approval(ctx),
                    )
                    .await
                }
            }
            ApprovalAction::WriteStdin {
                id,
                approval_id,
                environment_id,
                process_id,
                input,
                cwd,
                additional_permissions,
                ..
            } => {
                self.request_command_approval(
                    ctx.review_context.turn(),
                    ExecApprovalKind::WriteStdin,
                    ctx.review_context.model_context(),
                    id.clone(),
                    Some(&ctx.call_id),
                    Some(approval_id.clone()),
                    Some(environment_id.clone()),
                    vec![
                        "write_stdin".to_string(),
                        "--session-id".to_string(),
                        process_id.to_string(),
                        input.clone(),
                    ],
                    cwd.clone(),
                    ctx.approval_reason.clone(),
                    /*network_approval*/ None,
                    /*proposed_execpolicy_amendment*/ None,
                    additional_permissions.clone(),
                    Some(vec![ReviewDecision::Approved, ReviewDecision::Abort]),
                    /*plugin_attribution_override*/ None,
                )
                .await
            }
            ApprovalAction::ApplyPatch {
                changes,
                permissions_preapproved,
                ..
            } => {
                let reason = ctx
                    .retry_reason
                    .clone()
                    .or_else(|| ctx.approval_reason.clone());
                if *permissions_preapproved && reason.is_none() {
                    ReviewDecision::Approved
                } else if reason.is_some() {
                    self.request_patch_approval(
                        ctx.review_context.turn(),
                        ctx.call_id.clone(),
                        changes.as_ref().clone(),
                        reason,
                        /*grant_root*/ None,
                    )
                    .await
                } else {
                    with_cached_approval(
                        &self.services,
                        "apply_patch",
                        action.cache_keys(),
                        || async {
                            self.request_patch_approval(
                                ctx.review_context.turn(),
                                ctx.call_id.clone(),
                                changes.as_ref().clone(),
                                /*reason*/ None,
                                /*grant_root*/ None,
                            )
                            .await
                        },
                        self.can_cache_user_approval(ctx),
                    )
                    .await
                }
            }
            ApprovalAction::McpToolCall { .. } => {
                return request_mcp_tool_user_approval(
                    self,
                    ctx.review_context.turn(),
                    &ctx.call_id,
                    action,
                )
                .await;
            }
            ApprovalAction::NetworkAccess {
                environment_id,
                command,
                cwd,
                trigger,
                ..
            } => {
                self.request_command_approval(
                    ctx.review_context.turn(),
                    ExecApprovalKind::Command,
                    ctx.review_context.model_context(),
                    ctx.call_id.clone(),
                    trigger.as_ref().map(|trigger| trigger.call_id.as_str()),
                    /*approval_id*/ None,
                    Some(environment_id.clone()),
                    command.clone(),
                    cwd.clone().into(),
                    ctx.approval_reason.clone(),
                    ctx.network_approval_context
                        .clone()
                        .map(|context| (context, NetworkApprovalTurn::Originating)),
                    /*proposed_execpolicy_amendment*/ None,
                    /*additional_permissions*/ None,
                    /*available_decisions*/ None,
                    /*plugin_attribution_override*/ None,
                )
                .await
            }
        };
        ApprovalResolution::user(decision)
    }
}

fn record_resolution(ctx: &ApprovalContext, resolution: &ApprovalResolution) {
    let source = match resolution.source {
        ApprovalResolutionSource::Hook | ApprovalResolutionSource::Config => {
            ToolDecisionSource::Config
        }
        ApprovalResolutionSource::User => ToolDecisionSource::User,
    };
    ctx.review_context.turn().session_telemetry.tool_decision(
        &ctx.tool_name,
        &ctx.call_id,
        &resolution.decision,
        Some(source),
    );
}

#[cfg(all(test, unix))]
#[path = "approvals_tests.rs"]
mod tests;
