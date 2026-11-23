//! Root windows follow a nested delegation chain across handoffs and compaction.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn root_handoff_delegation_preserves_projection() -> Result<()> {
    skip_if_no_network!(Ok(()));
    tokio::time::timeout(
        Duration::from_secs(/*secs*/ 30),
        super::super::guardian_subagent_authorization::root_handoff::handoff_scenario(),
    )
    .await??;
    Ok(())
}
