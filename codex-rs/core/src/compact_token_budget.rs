use std::sync::Arc;

use crate::compact::CompactionProgress;
use crate::compact_handoff::prepare_pre_compact_handoff;
use crate::context::world_state::WorldState;
use crate::hook_runtime::PostCompactHookOutcome;
use crate::hook_runtime::PreCompactHookOutcome;
use crate::hook_runtime::run_post_compact_hooks;
use crate::hook_runtime::run_pre_compact_hooks;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use codex_analytics::CompactionTrigger;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::protocol::ContextCompactionPhase;
use tokio_util::sync::CancellationToken;

// Merge-safety anchor: token-budget rollover follows the same accepted-hook, transient-handoff,
// and shared installer boundary as provider-backed compaction without adding a server fallback.
/// Runs token-budget manual compaction as a normal compaction lifecycle.
///
/// Token-budget compaction skips model/server summarization and installs a fresh context window
/// instead. It is still modeled as compaction so compact hooks and `ContextCompaction` turn items
/// observe the same lifecycle as local or remote compaction.
pub(crate) async fn run_manual_compact_task(
    sess: Arc<Session>,
    step_context: Arc<StepContext>,
    world_state: Arc<WorldState>,
    cancellation_token: &CancellationToken,
) -> CodexResult<()> {
    run_compact_task_inner(
        &sess,
        &step_context,
        world_state,
        CompactionTrigger::Manual,
        cancellation_token,
    )
    .await
}

/// Runs token-budget inline auto-compaction as a normal compaction lifecycle.
///
/// Token-budget compaction skips model/server summarization and installs a fresh context window
/// instead. It is still modeled as compaction so compact hooks and `ContextCompaction` turn items
/// observe the same lifecycle as local or remote compaction.
pub(crate) async fn run_inline_auto_compact_task(
    sess: Arc<Session>,
    step_context: Arc<StepContext>,
    world_state: Arc<WorldState>,
    cancellation_token: &CancellationToken,
) -> CodexResult<()> {
    run_compact_task_inner(
        &sess,
        &step_context,
        world_state,
        CompactionTrigger::Auto,
        cancellation_token,
    )
    .await
}

async fn run_compact_task_inner(
    sess: &Arc<Session>,
    step_context: &Arc<StepContext>,
    world_state: Arc<WorldState>,
    trigger: CompactionTrigger,
    cancellation_token: &CancellationToken,
) -> CodexResult<()> {
    let turn_context = &step_context.turn;
    let pre_compact_outcome = run_pre_compact_hooks(sess, turn_context, trigger).await;
    match pre_compact_outcome {
        PreCompactHookOutcome::Continue => {}
        PreCompactHookOutcome::Stopped => return Err(CodexErr::TurnAborted),
    }
    let mut progress = CompactionProgress::new();
    let prepared_handoff = match prepare_pre_compact_handoff(
        sess,
        step_context.as_ref(),
        &mut progress,
        cancellation_token,
    )
    .await
    {
        Ok(handoff) => handoff,
        Err(error) => {
            progress.clear(sess, turn_context).await;
            return Err(error);
        }
    };

    sess.emit_turn_item_started(turn_context, progress.item())
        .await;
    progress
        .report(sess, turn_context, ContextCompactionPhase::Installing)
        .await;
    let result = sess
        .start_new_context_window_with_prepared_handoff_for_task(
            step_context,
            world_state,
            prepared_handoff,
            cancellation_token,
        )
        .await;
    if let Err(error) = result {
        progress.clear(sess, turn_context).await;
        return Err(error);
    }
    sess.emit_turn_item_completed(turn_context, progress.item().clone())
        .await;

    let post_compact_outcome = run_post_compact_hooks(sess, turn_context, trigger).await;
    if let PostCompactHookOutcome::Stopped = post_compact_outcome {
        return Err(CodexErr::TurnAborted);
    }

    Ok(())
}
