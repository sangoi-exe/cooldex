//! Completion metadata for live and restored turns. Saved timestamps are authoritative;
//! only a live completion may fall back to the local clock. Labels are deduplicated per thread.

use super::*;

impl ChatWidget {
    // Merge-safety anchor: loading an older page must not finalize the active turn,
    // restore queued inputs, or reopen a recovery prompt for a historical error.
    pub(crate) fn older_turn_end_cell(&mut self, turn: &Turn) -> Option<Arc<dyn HistoryCell>> {
        match turn.status {
            TurnStatus::Completed => Some(Arc::new(
                self.completion_cell(turn, Some(ReplayKind::ResumeInitialMessages))?,
            )),
            TurnStatus::Interrupted => match self.interrupted_turn_notice_mode {
                InterruptedTurnNoticeMode::Default => {
                    Some(Arc::new(history_cell::new_interruption_notice()))
                }
                InterruptedTurnNoticeMode::Suppress => None,
            },
            TurnStatus::Failed => {
                let error = turn.error.as_ref()?;
                let info = error.codex_error_info.as_ref();
                if info == Some(&AppServerCodexErrorInfo::MisalignmentPolicyViolation) {
                    return None;
                }
                if info.is_some_and(is_app_server_cyber_policy_error) {
                    return Some(Arc::new(history_cell::new_cyber_policy_error_event(
                        self.cyber_policy_notice(),
                    )));
                }
                if turn_runtime::is_bio_policy_error(&error.message) {
                    return Some(Arc::new(history_cell::new_safety_access_block_event()));
                }
                if matches!(
                    info.and_then(app_server_rate_limit_error_kind),
                    Some(RateLimitErrorKind::ServerOverloaded)
                ) {
                    return Some(Arc::new(history_cell::new_overload_event(
                        error.message.clone(),
                    )));
                }
                Some(Arc::new(history_cell::new_error_event(
                    error.message.clone(),
                )))
            }
            TurnStatus::InProgress => None,
        }
    }

    pub(crate) fn completion_cell(
        &mut self,
        turn: &Turn,
        replay_kind: Option<ReplayKind>,
    ) -> Option<history_cell::FinalMessageSeparator> {
        if self
            .turn_lifecycle
            .rendered_completion_turn_ids
            .contains(&turn.id)
        {
            return None;
        }
        let elapsed_seconds = turn
            .duration_ms
            .and_then(|duration| u64::try_from(duration).ok())
            .map(|duration| duration / 1_000)
            .or_else(|| {
                if replay_kind.is_none() {
                    self.bottom_pane
                        .status_elapsed()
                        .map(|elapsed| elapsed.as_secs())
                } else {
                    None
                }
            });
        let completed_at = turn
            .completed_at
            .and_then(|timestamp| chrono::DateTime::from_timestamp(timestamp, /*nsecs*/ 0))
            .map(|timestamp| timestamp.with_timezone(&Local))
            .or_else(|| replay_kind.is_none().then(Local::now));
        if completed_at.is_none() && elapsed_seconds.is_none() {
            return None;
        }
        self.turn_lifecycle
            .rendered_completion_turn_ids
            .insert(turn.id.clone());
        let cell = history_cell::FinalMessageSeparator::new(
            elapsed_seconds,
            /*runtime_metrics*/ None,
        );
        Some(match completed_at {
            Some(completed_at) => {
                cell.with_completed_at(completed_at, crate::clock_format::ClockFormat::system())
            }
            None => cell,
        })
    }
}
