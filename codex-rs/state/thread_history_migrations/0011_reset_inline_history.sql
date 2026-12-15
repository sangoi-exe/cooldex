-- Preserve ownership and defer replacing inline items until each source is read.
UPDATE thread_history_projection_state
SET next_rollout_byte_offset = 0,
    next_rollout_ordinal = 0,
    latest_compaction_ordinal = NULL,
    latest_compaction_end_byte_offset = NULL,
    compaction_checked_through_byte_offset = NULL,
    compaction_next_ordinal = NULL;
