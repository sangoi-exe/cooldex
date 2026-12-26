//! Own question-editor creation, restoration, and the collapsed entry point.

use super::*;

impl BottomPane {
    pub(crate) fn push_async_questions(
        &mut self,
        turn_id: &str,
        message_id: &str,
        questions: &[codex_protocol::items::AsyncUserInputQuestion],
    ) {
        self.question_editor()
            .append(turn_id, message_id, questions);
        self.schedule_active_view_frame();
        self.request_redraw();
    }

    pub(crate) fn clear_pending_questions(&mut self) {
        if let Some(questions) = &mut self.questions {
            questions.clear_pending();
            self.request_redraw();
        }
    }

    pub(crate) fn question_editor(&mut self) -> &mut AsyncQuestions {
        self.questions.get_or_insert_with(|| {
            let mut questions = AsyncQuestions::new(
                self.app_event_tx.clone(),
                self.has_input_focus,
                self.enhanced_keys_supported,
                self.disable_paste_burst,
                self.keymap.clone(),
            );
            questions.set_vim_enabled(self.composer.is_vim_enabled());
            Box::new(questions)
        })
    }

    pub(crate) fn restore_questions(&mut self, state: Option<QuestionState>) {
        if let Some(state) = state {
            self.question_editor().restore(state);
        }
        self.request_redraw();
    }

    pub(super) fn question_summary(&self, now: Instant) -> Option<Vec<Line<'static>>> {
        let questions = self
            .questions
            .as_ref()
            .filter(|q| !q.expanded && q.unanswered_count() > 0)?;
        let count = questions.live_count();
        let drafts = questions.unanswered_count() - count;
        let mut labels = Vec::new();
        if count > 0 {
            labels.push(format!(
                "{count} question{}",
                if count == 1 { "" } else { "s" }
            ));
        }
        if drafts > 0 {
            labels.push(format!(
                "{drafts} answer draft{}",
                if drafts == 1 { "" } else { "s" }
            ));
        }
        let countdown = questions
            .countdown(now)
            .map(|text| format!(" · {text}"))
            .unwrap_or_default();
        let mut lines = vec![Line::from(vec![
            "  ? ".dim(),
            Span::styled(labels.join(" · "), crate::style::accent_style()).bold(),
            countdown.dim(),
        ])];
        if let Some(binding) = self.pending_input_preview.edit_binding {
            let mut hint = Line::from("    ");
            hint.spans.extend(binding.spans());
            hint.spans
                .push(if count == 0 { " to edit" } else { " to answer" }.dim());
            lines.push(hint);
        }
        Some(lines)
    }
}
