use codex_protocol::ThreadId;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutRecordSpan;

/// Parameters for appending rollout items to a live thread.
#[derive(Clone, Debug)]
pub struct AppendThreadItemsParams {
    /// Thread id to append to.
    pub thread_id: ThreadId,
    /// Raw rollout items to append in order.
    ///
    /// Store implementations are responsible for applying the shared rollout persistence policy
    /// before writing durable replay history or any implementation-owned projections.
    pub items: Vec<RolloutItem>,
}

/// An acknowledged position for one raw append input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppendThreadItemPosition {
    /// The persisted representation's source span, which need not contain the full live payload.
    Persisted(RolloutRecordSpan),
    /// The inter-record byte frontier at which the input was filtered by the persistence policy.
    Filtered { byte_frontier: u64 },
}

/// Ephemeral source positions acknowledged by a canonical rollout writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppendThreadItemsResult {
    /// The actual source rollout ID, which can differ from the stable thread ID.
    pub rollout_id: ThreadId,
    /// One position for each raw input, in input order.
    pub positions: Vec<AppendThreadItemPosition>,
    /// Exclusive byte frontier acknowledged after this append.
    pub frontier: u64,
}
