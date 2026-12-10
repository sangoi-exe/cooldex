//! Live compaction status. Its wall clock is separate from the turn's running time,
//! and only a matching live completion contributes a duration to the transcript.

use super::*;
use codex_app_server_protocol::ContextCompactionProgressNotification;
use codex_protocol::protocol::ContextCompactionPhase;

pub(super) const COMPACTION_HEADER: &str = "Compacting context";
pub(super) const COMPACTION_DETAILS: &str = "Compaction stage not available.";

#[derive(Debug)]
pub(super) struct ActiveCompaction {
    pub(super) turn_id: String,
    pub(super) id: String,
    pub(super) started_at: Instant,
    pub(super) phase: Option<ContextCompactionPhase>,
    pub(super) item_started: bool,
}

impl ActiveCompaction {
    pub(super) fn details(&self) -> &'static str {
        match self.phase {
            Some(ContextCompactionPhase::WaitingForBackground) => {
                "Waiting for background compaction."
            }
            Some(ContextCompactionPhase::PreparingHandoff) => "Writing the continuation note.",
            Some(ContextCompactionPhase::Compacting) => "Compacting conversation history.",
            Some(ContextCompactionPhase::Installing) => "Installing the next context window.",
            Some(ContextCompactionPhase::Cleared) | None => COMPACTION_DETAILS,
        }
    }
}

impl ChatWidget {
    pub(super) fn accepts_context_compaction_progress(
        &self,
        notification: &ContextCompactionProgressNotification,
    ) -> bool {
        if self
            .thread_id
            .is_none_or(|id| id.to_string() != notification.thread_id)
            || !self.turn_lifecycle.agent_turn_running
            || self.last_turn_id() != Some(notification.turn_id.as_str())
            || self
                .turn_lifecycle
                .retired_compaction_ids
                .contains(&notification.item_id)
        {
            return false;
        }
        match &self.status_state.compaction {
            Some(active) => {
                active.turn_id == notification.turn_id && active.id == notification.item_id
            }
            None => notification.phase != ContextCompactionPhase::Cleared,
        }
    }

    pub(super) fn on_context_compaction_progress(
        &mut self,
        notification: ContextCompactionProgressNotification,
    ) {
        if notification.phase == ContextCompactionPhase::Cleared {
            if let Some(active) = self.status_state.compaction.as_mut()
                && active.item_started
            {
                active.phase = None;
                self.turn_lifecycle
                    .retired_compaction_ids
                    .insert(notification.item_id);
                self.bottom_pane.ensure_status_indicator();
                self.set_status_header(COMPACTION_HEADER.to_string());
            } else {
                self.clear_context_compaction();
            }
            return;
        }
        if let Some(active) = self.status_state.compaction.as_mut() {
            active.phase = Some(notification.phase);
        } else {
            self.flush_answer_stream_with_separator();
            let started_at = Instant::now();
            self.status_state.compaction = Some(ActiveCompaction {
                turn_id: notification.turn_id,
                id: notification.item_id,
                started_at,
                phase: Some(notification.phase),
                item_started: false,
            });
            self.bottom_pane.set_status_timer_origin(Some(started_at));
        }
        self.bottom_pane.ensure_status_indicator();
        self.set_status_header(COMPACTION_HEADER.to_string());
    }

    // Merge-safety anchor: a live phase can precede this item. Its canonical start must keep the same timer, not start a second activity.
    pub(super) fn on_context_compaction_started(
        &mut self,
        turn_id: String,
        id: String,
        elapsed: Duration,
    ) {
        if !self.turn_lifecycle.agent_turn_running
            || self.last_turn_id() != Some(turn_id.as_str())
            || self.turn_lifecycle.retired_compaction_ids.contains(&id)
        {
            return;
        }
        if let Some(active) = self.status_state.compaction.as_mut()
            && active.turn_id == turn_id
            && active.id == id
        {
            if !active.item_started {
                active.item_started = true;
                self.flush_answer_stream_with_separator();
            }
            self.bottom_pane.ensure_status_indicator();
            return;
        }
        self.flush_answer_stream_with_separator();
        let now = Instant::now();
        let started_at = now.checked_sub(elapsed).unwrap_or(now);
        if let Some(previous) = self.status_state.compaction.replace(ActiveCompaction {
            turn_id,
            id,
            started_at,
            phase: None,
            item_started: true,
        }) {
            self.turn_lifecycle
                .retired_compaction_ids
                .insert(previous.id);
        }
        self.bottom_pane.set_status_timer_origin(Some(started_at));
        self.bottom_pane.ensure_status_indicator();
        self.set_status_header(COMPACTION_HEADER.to_string());
    }

    pub(super) fn clear_context_compaction(&mut self) {
        if let Some(active) = self.status_state.compaction.take() {
            self.turn_lifecycle.retired_compaction_ids.insert(active.id);
            self.bottom_pane
                .set_status_timer_origin(/*started_at*/ None);
            self.set_status_header("Working".to_string());
        }
    }

    pub(super) fn on_context_compaction_completed(
        &mut self,
        turn_id: &str,
        id: &str,
        from_replay: bool,
    ) {
        let mut message = "Context compacted".to_string();
        if let Some(active) = self.status_state.compaction.as_ref()
            && active.turn_id == turn_id
            && active.id == id
        {
            if !from_replay {
                let elapsed = crate::status_indicator_widget::fmt_elapsed_compact(
                    active.started_at.elapsed().as_secs(),
                );
                message = format!("Context compacted · {elapsed}");
            }
            self.clear_context_compaction();
        }
        self.add_info_message(message, /*hint*/ None);
    }
}
