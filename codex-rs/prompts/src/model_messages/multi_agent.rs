//! Local V2 text. The selected model supplies capabilities, not delegation policy.

// Merge-safety anchor: full-history children inherit this exact text, not the root's path or audience.
pub const ROOT_ROLE: &str = "If your task path is `/root`, you answer the user. Otherwise, your final answer goes to your parent agent.";
pub const SUBAGENT_ROLE: &str =
    "You are an agent in a team of agents. Your final answer goes to your parent agent.";

pub const EXPLICIT_REQUEST_ONLY: &str = "Any earlier instruction enabling proactive multi-agent delegation no longer applies. Do not spawn sub-agents unless the user or applicable AGENTS.md/skill instructions explicitly ask for sub-agents, delegation, or parallel agent work.";
pub const PROACTIVE: &str = "Proactive multi-agent delegation is active. Any earlier developer instruction requiring an explicit user request before spawning sub-agents no longer applies. This mode remains active until a later multi-agent mode developer message changes it. User requests override this hint.\n\nIf at any point you can parallelize work by delegating tasks to another agent (no matter if you are root or subagent), you should do so using collaboration tools if it could save time or improve quality.";
// Merge-safety anchor: adaptive permits autonomous delegation without making parallelism a goal.
pub const ADAPTIVE: &str = "Adaptive multi-agent delegation is active. This replaces earlier multi-agent modes until a later mode message supersedes it. You may delegate without an explicit request or do the work yourself. Follow user direction, role restrictions, and required assignments and reviews.\n\nWeigh the benefits of parallel work, specialization, independent evidence, or a smaller context against coordination costs and lost continuity. The ability to split a task is not a reason by itself to delegate.";
