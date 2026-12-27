//! Destination and filename prompts for on-demand transcript exports.

use super::*;
use crate::app_event::TranscriptExportDestination;
use crate::bottom_pane::popup_consts::picker_hint_line_for_keymap;

const LOADED_ONLY_WARNING: &str = "Export loaded messages only. Older pages may be missing.";

impl ChatWidget {
    pub(crate) fn show_live_export_feedback(&mut self, message: String) {
        self.bottom_pane
            .show_footer_flash(message.into(), Duration::from_secs(3));
    }

    // Merge-safety anchor: only the assistant stream owns live Markdown fragments; native Plan is retired.
    pub(crate) fn live_export_snapshot(
        &self,
        cells: &[Arc<dyn HistoryCell>],
    ) -> Vec<Arc<dyn HistoryCell>> {
        let mut snapshot = if let Some(controller) = &self.stream_controller {
            // Notices and steers can separate fragments of the unfinished answer.
            let is_fragment =
                |cell: &Arc<dyn HistoryCell>| cell.as_any().is::<history_cell::AgentMessageCell>();
            let first = (0..cells.len())
                .rev()
                .filter(|&i| is_fragment(&cells[i]))
                .take(controller.emitted_cells())
                .last()
                .unwrap_or(cells.len());
            let (prior, streamed) = cells.split_at(first);
            let mut snapshot = prior.to_vec();
            let parsed =
                parse_assistant_markdown(&controller.source_snapshot(), self.config.cwd.as_path());
            snapshot.push(Arc::new(
                history_cell::AgentMarkdownCell::new_with_inline_visualizations(
                    parsed.visible_markdown,
                    self.config.cwd.as_path(),
                    /*inline_visualization_context*/ None,
                ),
            ));
            snapshot.extend(streamed.iter().filter(|cell| !is_fragment(cell)).cloned());
            snapshot
        } else {
            cells.to_vec()
        };
        if !self.active_cell_is_stream_tail()
            && let Some(active) = &self.transcript.active_cell
        {
            snapshot.push(Arc::new(PlainHistoryCell::new(active.raw_lines())));
        }
        snapshot
    }

    pub(super) fn show_transcript_export_popup(&mut self) {
        let loaded_only = self.is_user_turn_pending_or_running();
        let (description, copy) = if loaded_only {
            (LOADED_ONLY_WARNING, "Copy the loaded Markdown transcript")
        } else {
            (
                "Save the complete conversation as Markdown",
                "Copy the complete Markdown transcript",
            )
        };
        self.show_selection_view(SelectionViewParams {
            header: Box::new(
                Paragraph::new(vec![
                    Line::from("Export conversation".bold()),
                    Line::from(description.dim()),
                ])
                .wrap(Wrap { trim: false }),
            ),
            footer_hint: Some(picker_hint_line_for_keymap(&self.bottom_pane.list_keymap())),
            items: vec![
                SelectionItem {
                    name: "Copy to clipboard".to_string(),
                    description: Some(copy.to_string()),
                    is_disabled: cfg!(target_os = "android"),
                    actions: vec![Box::new(move |tx| {
                        tx.send(AppEvent::ExportTranscript {
                            loaded_only,
                            destination: TranscriptExportDestination::Clipboard,
                        });
                    })],
                    dismiss_on_select: true,
                    ..Default::default()
                },
                SelectionItem {
                    name: "Save to file".to_string(),
                    description: Some("Choose a Markdown filename".to_string()),
                    actions: vec![Box::new(move |tx| {
                        tx.send(AppEvent::OpenTranscriptExportFilePrompt { loaded_only });
                    })],
                    dismiss_on_select: true,
                    ..Default::default()
                },
            ],
            ..SelectionViewParams::picker()
        });
        self.defer_input_until_settings_applied();
        self.request_redraw();
    }

    pub(crate) fn show_transcript_export_file_prompt(&mut self, loaded_only: bool) {
        let tx = self.app_event_tx.clone();
        let filename = self.thread_id().map_or_else(
            || "codex-session.md".to_string(),
            |thread_id| format!("codex-session-{thread_id}.md"),
        );
        let view = CustomPromptView::new(
            if loaded_only {
                "Save loaded messages only"
            } else {
                "Save conversation"
            }
            .to_string(),
            "Type a filename and press Enter".to_string(),
            filename,
            /*context_label*/ None,
            Box::new(move |filename| {
                tx.send(AppEvent::ExportTranscript {
                    loaded_only,
                    destination: TranscriptExportDestination::File(PathBuf::from(filename)),
                });
            }),
        );
        self.bottom_pane.show_text_prompt(view);
        self.request_redraw();
    }
}
