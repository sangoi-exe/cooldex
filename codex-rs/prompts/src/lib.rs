mod compact;
mod model_instructions;
mod model_messages;
mod multi_agent_instructions;
mod permissions_instructions;
mod realtime;
// Merge-safety anchor: manual-review prompt production is retired; historical review payloads remain data.
mod update_plan_instructions;

pub use compact::SUMMARIZATION_PROMPT;
pub use compact::SUMMARY_PREFIX;
pub use model_instructions::render_model_instructions;
pub use model_messages::ResolvedAutoReviewMessages;
pub use model_messages::ResolvedCollaborationModeMessages;
pub use model_messages::ResolvedGenericPluginMessages;
pub use model_messages::ResolvedIncrementalToolMessages;
pub use model_messages::ResolvedMessage;
pub use model_messages::ResolvedModelMessages;
pub use model_messages::ResolvedMultiAgentMessages;
pub use model_messages::ResolvedPluginRecommendationMessages;
pub use model_messages::ResolvedSelectedPluginMessages;
pub use multi_agent_instructions::MultiAgentRoleInstructions;
pub use permissions_instructions::ApprovalPromptContext;
pub use permissions_instructions::PermissionsInstructions;
pub use realtime::BACKEND_PROMPT;
pub use realtime::END_INSTRUCTIONS;
pub use realtime::START_INSTRUCTIONS;
pub use update_plan_instructions::without_update_plan_instructions;
