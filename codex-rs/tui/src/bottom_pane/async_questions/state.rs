//! Keep typed answers in the thread's question editor until sent, skipped, or resolved remotely.
//! Message IDs survive removal so replay cannot reopen an answered or skipped question.

use super::*;
use codex_context_fragments::AnsweredQuestion;
use codex_context_fragments::ContextualUserFragment;

impl PendingQuestion {
    fn live_for(&self, turn_id: Option<&str>) -> bool {
        self.turn_id
            .as_deref()
            .is_some_and(|owner| turn_id.is_none_or(|id| owner == id))
    }
}

impl QuestionState {
    /// A detached editor keeps only typed answers, never an unattended countdown.
    pub(crate) fn into_drafts(mut self) -> Option<Self> {
        self.retire(/*turn_id*/ None);
        self.expanded = false;
        (!self.pending.is_empty()).then_some(self)
    }

    pub(crate) fn committed_answer_ids(
        content: &[codex_app_server_protocol::UserInput],
    ) -> Vec<String> {
        crate::async_question_reply::parse_input(content)
            .into_iter()
            .flatten()
            .map(|reply| reply.question_item_id)
            .collect()
    }

    /// Remove committed replies from live or parked state and report whether the cursor lost its page.
    pub(crate) fn resolve_answers(&mut self, question_ids: &[String]) -> bool {
        // History can arrive before live questions or before restoring local drafts.
        self.answered_ids.extend(question_ids.iter().cloned());
        // Older desktop replies identify the whole source message instead of one question.
        let answered = |question: &PendingQuestion| {
            question_ids.contains(&question.question_id)
                || question_ids.contains(&question.message_id)
        };
        if !self.pending.iter().any(answered) {
            return false;
        }
        let current_answered = self.pending.get(self.current_idx).is_some_and(answered);
        let current_idx = self
            .pending
            .iter()
            .take(self.current_idx)
            .filter(|question| !answered(question))
            .count();
        self.pending.retain(|question| !answered(question));
        self.current_idx = if current_idx < self.pending.len() {
            current_idx
        } else {
            0
        };
        self.expanded &= !self.pending.is_empty();
        current_answered
    }

    pub(crate) fn retire(&mut self, turn_id: Option<&str>) {
        if self
            .pending
            .get(self.current_idx)
            .is_some_and(|q| q.live_for(turn_id))
        {
            self.expanded = false;
        }
        let keep = |q: &PendingQuestion| !q.live_for(turn_id) || !q.draft.text.trim().is_empty();
        let retained_before_current = self
            .pending
            .iter()
            .take(self.current_idx)
            .filter(|q| keep(q))
            .count();
        self.pending.retain(keep);
        for question in self.pending.iter_mut().filter(|q| q.live_for(turn_id)) {
            question.turn_id = None;
            question.expires_at = None;
            // Reopen directly on the typed answer, not a previously highlighted suggestion.
            if let Some(options) = &question.question.options
                && !options.is_empty()
            {
                question.options_state.selected_idx = Some(options.len());
            }
        }
        self.current_idx = retained_before_current.min(self.pending.len().saturating_sub(1));
    }
}

impl AsyncQuestions {
    pub(crate) fn append(
        &mut self,
        turn_id: &str,
        message_id: &str,
        questions: &[AsyncUserInputQuestion],
    ) {
        if questions.is_empty() || !self.state.seen_ids.insert(message_id.to_string()) {
            return;
        }
        let was_empty = self.state.pending.is_empty();
        let expires_at = (!self.expanded).then(|| Instant::now() + Duration::from_secs(30));
        for (index, question) in questions.iter().enumerate() {
            // Merge-safety anchor: a WhatsApp reply must close the same question the TUI displays.
            let question_id = AnsweredQuestion::question_id(message_id, index);
            if self.state.answered_ids.contains(&question_id)
                || self.state.answered_ids.contains(message_id)
            {
                continue;
            }
            // Bound work before cloning or wrapping model-authored suggestions.
            let question = AsyncUserInputQuestion {
                title: question.title.clone(),
                options: question.options.as_ref().map(|options| {
                    options
                        .iter()
                        .take(32)
                        .filter(|label| label.len() <= 512)
                        .cloned()
                        .collect()
                }),
            };
            let has_options = question
                .options
                .as_ref()
                .is_some_and(|options| !options.is_empty());
            let mut options_state = ScrollState::new();
            options_state.selected_idx = has_options.then_some(0);
            self.state.pending.push(PendingQuestion {
                turn_id: Some(turn_id.into()),
                message_id: message_id.into(),
                question_id,
                question,
                options_state,
                draft: ComposerDraft::default(),
                expires_at,
            });
        }
        if was_empty {
            self.state.current_idx = 0;
            self.restore_current_draft();
        }
    }

    pub(crate) fn set_expanded(&mut self, expanded: bool) {
        self.visible_options.set((0, 0));
        self.save_current_draft();
        self.expanded = expanded && !self.state.pending.is_empty();
        if self.expanded {
            self.snooze_auto_resolution();
        }
    }

    pub(crate) fn navigate(&mut self, forward: bool) -> bool {
        let next = if forward {
            self.state.current_idx.checked_add(1)
        } else {
            self.state.current_idx.checked_sub(1)
        };
        let Some(next) = next.filter(|&index| index < self.state.pending.len()) else {
            return false;
        };
        self.save_current_draft();
        self.visible_options.set((0, 0));
        self.state.current_idx = next;
        self.restore_current_draft();
        true
    }

    pub(super) fn snooze_auto_resolution(&mut self) {
        for question in &mut self.state.pending {
            question.expires_at = None;
        }
    }

    pub(super) fn timer_remaining(&self, now: Instant) -> Option<Duration> {
        self.state
            .pending
            .iter()
            .filter_map(|question| question.expires_at?.checked_duration_since(now))
            .filter(|remaining| !remaining.is_zero())
            .min()
    }

    pub(crate) fn countdown(&self, now: Instant) -> Option<String> {
        self.timer_remaining(now)
            .filter(|remaining| *remaining <= Duration::from_secs(20))
            .map(|remaining| format!("{}s", remaining.as_secs_f64().ceil() as u64))
    }

    pub(super) fn go_next_or_submit(&mut self) {
        self.save_current_draft();
        if !self.delivery_enabled {
            return;
        }
        let Some(answer) = self.current_answer() else {
            return;
        };
        let selected = answer
            .options_state
            .selected_idx
            .and_then(|index| answer.question.options.as_ref()?.get(index))
            .map(String::as_str)
            .unwrap_or_default();
        // Only a fully displayed model-authored option may become user authorization.
        let (first, count) = self.visible_options.get();
        let index = self.selected_option_index().unwrap_or(0);
        if !self.focus_is_notes() && !(first..first + count).contains(&index) {
            self.composer.show_footer_flash(
                "Expand terminal to read the entire option".into(),
                Duration::from_secs(5),
            );
            return;
        }
        let text = if self.focus_is_notes() {
            answer.draft.text_with_pending()
        } else {
            selected.to_string()
        };
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let reply = AnsweredQuestion::new(&answer.question_id, &answer.question.title, text)
            .render()
            .into_text()
            .unwrap_or_default();
        if reply.chars().count() > codex_protocol::user_input::MAX_USER_INPUT_TEXT_CHARS {
            self.composer.show_footer_flash(
                "Answer too long; shorten it before sending".into(),
                Duration::from_secs(5),
            );
        } else {
            self.submission = Some(QuestionSubmission::Submit(reply));
        }
    }

    /// Return whether resolving these answers changed the expanded question's input target.
    pub(crate) fn resolve_answers(&mut self, question_ids: &[String]) -> bool {
        let before = self.state.pending.len();
        let current_answered = self.state.resolve_answers(question_ids);
        if before == self.state.pending.len() {
            return false;
        }
        let displayed_answer_changed = self.expanded && current_answered;
        if current_answered {
            self.composer.cancel_history_search();
            self.composer.flush_pending_input();
        }
        self.expanded &= !self.state.pending.is_empty();
        self.visible_options.set((0, 0));
        if current_answered {
            self.restore_current_draft();
            self.composer.reset_vim_mode();
        }
        displayed_answer_changed
    }

    pub(crate) fn accept_answer(&mut self) {
        if self.state.pending.is_empty() {
            return;
        }
        self.composer.flush_pending_input();
        self.visible_options.set((0, 0));
        let handled = self.state.pending.remove(self.state.current_idx);
        self.state.answered_ids.insert(handled.question_id);
        if self.state.current_idx >= self.state.pending.len() {
            self.state.current_idx = 0;
        }
        self.expanded &= !self.state.pending.is_empty();
        self.restore_current_draft();
        self.composer.reset_vim_mode();
    }

    pub(crate) fn clear_pending(&mut self) {
        // Keep seen_ids so replay cannot restore questions from the previous prompt.
        self.composer.cancel_history_search();
        self.composer.flush_pending_input();
        self.state.pending.clear();
        self.state.current_idx = 0;
        self.expanded = false;
        self.submission = None;
        self.visible_options.set((0, 0));
        self.restore_current_draft();
        self.composer.reset_vim_mode();
    }

    // Merge-safety anchor: even failed and superseded turns keep unsent answers here, never in the main prompt or its queue.
    pub(crate) fn retire(&mut self, turn_id: Option<&str>) -> bool {
        if !self.state.pending.iter().any(|q| q.live_for(turn_id)) {
            return false;
        }
        let current_retired = self.current_answer().is_some_and(|q| q.live_for(turn_id));
        if current_retired {
            self.composer.cancel_history_search();
            self.save_current_draft();
            self.expanded = false;
            self.submission = None;
            self.visible_options.set((0, 0));
        }
        self.state.retire(turn_id);
        if current_retired {
            self.restore_current_draft();
            self.composer.reset_vim_mode();
        }
        true
    }

    pub(crate) fn capture(&mut self) -> QuestionState {
        self.composer.cancel_history_search();
        self.save_current_draft();
        self.state.expanded = self.expanded;
        self.state.clone()
    }

    pub(crate) fn restore(&mut self, saved: QuestionState) {
        self.visible_options.set((0, 0));
        let incoming = std::mem::replace(&mut self.state, saved);
        let mut answered_ids = incoming.answered_ids;
        answered_ids.extend(self.state.answered_ids.iter().cloned());
        self.state.pending.extend(
            incoming
                .pending
                .into_iter()
                .filter(|question| !self.state.seen_ids.contains(&question.message_id)),
        );
        self.state.seen_ids.extend(incoming.seen_ids);
        self.expanded = self.state.expanded && !self.state.pending.is_empty();
        if self.expanded {
            self.snooze_auto_resolution();
        }
        self.restore_current_draft();
        self.resolve_answers(&answered_ids.into_iter().collect::<Vec<_>>());
    }
}
