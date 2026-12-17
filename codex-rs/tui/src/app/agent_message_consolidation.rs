//! Transcript consolidation for finalized streaming agent messages.
//!
//! During streaming, the chat widget emits transient `AgentMessageCell`s so it
//! can animate stable lines into scrollback while keeping the active mutable
//! tail in the bottom pane. Once the answer finishes, the app replaces that
//! stream with a single source-backed `AgentMarkdownCell`, keeping notices that interrupt
//! a held table after the answer. This makes the
//! transcript the canonical owner of the raw markdown source used for future
//! resize re-renders. The overlay preserves its displayed revision across that replacement.

use std::sync::Arc;

use color_eyre::eyre::Result;
use ratatui::style::Style;

use super::App;
use super::resize_reflow::trailing_run_start;
use crate::app_event::ConsolidationScrollbackReflow;
use crate::history_cell;
use crate::history_cell::HistoryCell;
use crate::pager_overlay::Overlay;
use crate::tui;

fn table_fragments(cells: &[Arc<dyn HistoryCell>], emitted: usize) -> (usize, usize) {
    let mut start = cells.len();
    let mut fragments = 0;
    for (index, cell) in cells.iter().enumerate().rev() {
        if fragments == emitted
            || cell.as_any().is::<history_cell::AgentMarkdownCell>()
            || cell.as_any().is::<history_cell::UserHistoryCell>()
            || cell.as_any().is::<history_cell::FinalMessageSeparator>()
        {
            break;
        }
        if cell.as_any().is::<history_cell::AgentMessageCell>() {
            start = index;
            fragments += 1;
            if !cell.is_stream_continuation() {
                break;
            }
        }
    }
    (start, fragments)
}

impl App {
    pub(super) fn handle_consolidate_agent_message(
        &mut self,
        tui: &mut tui::Tui,
        source: history_cell::AgentMarkdownCell,
        scrollback_reflow: ConsolidationScrollbackReflow,
        deferred_history_cell: Option<Box<dyn HistoryCell>>,
    ) -> Result<()> {
        // Some finalize paths must preserve a last provisional stream cell long
        // enough for queue ordering, then fold it into the canonical
        // source-backed cell during consolidation.
        let has_deferred = deferred_history_cell.is_some();
        if let Some(cell) = deferred_history_cell {
            let cell: Arc<dyn HistoryCell> = cell.into();
            if let Some(Overlay::Transcript(t)) = &mut self.overlay {
                t.insert_cell(cell.clone());
            }
            self.transcript_cells.push(cell);
        }

        let end = self.transcript_cells.len();
        let (start, fragments) = match scrollback_reflow {
            ConsolidationScrollbackReflow::CompletedTable { emitted_cells, .. } => {
                table_fragments(&self.transcript_cells, emitted_cells)
            }
            _ => {
                let start =
                    trailing_run_start::<history_cell::AgentMessageCell>(&self.transcript_cells);
                (start, end - start)
            }
        };
        if start < end {
            tracing::debug!(
                "ConsolidateAgentMessage: replacing cells [{start}..{end}] with AgentMarkdownCell"
            );
            let consolidated: Arc<dyn HistoryCell> = Arc::new(source);
            let appended = has_deferred
                && matches!(scrollback_reflow, ConsolidationScrollbackReflow::CompletedTable { emitted_cells, verify_prefix: true } if emitted_cells == fragments)
                && end - start == fragments
                && !self.transcript_cells[start].is_stream_continuation()
                && self.append_verified_table(tui, start, &consolidated);
            if has_deferred && !appended {
                self.native_history.defer(&self.transcript_cells[end - 1]);
            }
            // Keep notices in arrival order after the complete answer, never inside its source.
            if end - start > fragments {
                self.transcript_cells[start..end]
                    .sort_by_key(|cell| !cell.as_any().is::<history_cell::AgentMessageCell>());
            }
            self.native_history.consolidate(
                &self.transcript_cells[start..start + fragments],
                &consolidated,
            );

            if let Some(Overlay::Transcript(t)) = &mut self.overlay {
                t.regroup_answer(
                    start,
                    &self.transcript_cells[start..end],
                    fragments,
                    consolidated.clone(),
                );
                tui.frame_requester().schedule_frame();
            }

            self.transcript_cells
                .splice(start..start + fragments, [consolidated]);
            if !appended {
                self.finish_agent_message_consolidation(tui, scrollback_reflow)?;
            }
        } else {
            tracing::debug!(
                "ConsolidateAgentMessage: no cells to consolidate(start={start}, end={end})",
            );
            self.maybe_finish_stream_reflow(tui)?;
        }

        Ok(())
    }

    // Merge-safety anchor: only the last provisional cell is unprinted. Earlier fragments are
    // immutable, so their native render at the recorded width is the prefix to verify.
    fn append_verified_table(
        &mut self,
        tui: &mut tui::Tui,
        start: usize,
        source: &Arc<dyn HistoryCell>,
    ) -> bool {
        let width = self
            .chat_widget
            .history_wrap_width(tui.terminal.last_known_screen_size.width);
        let printed = &self.transcript_cells[start..self.transcript_cells.len() - 1];
        if self.overlay.is_some()
            || self.initial_history_replay_buffer.is_some()
            || !self.deferred_history_lines.is_empty()
            || self.chat_widget.raw_output_mode()
            || tui.has_deferred_thread_switch_clear()
            || tui.is_alt_screen_active()
            || self.transcript_reflow.has_pending_reflow()
            || self.transcript_reflow.refill_deadline.is_some()
            || !self.native_history.can_append_table(width, printed.len())
            || self.transcript_reflow.take_stream_finish_reflow_needed()
        {
            return false;
        }
        let lines = source.display_hyperlink_lines(width);
        let mut count = 0;
        for row in printed
            .iter()
            .flat_map(|cell| cell.display_hyperlink_lines(width))
        {
            let Some(line) = lines.get(count) else {
                return false;
            };
            // Final markdown normalizes indentation-only blank lines to empty rows.
            let blank = line.line.spans.is_empty()
                && row
                    .line
                    .styled_graphemes(Style::default())
                    .all(|g| g.symbol == " " && g.style == Style::default());
            if row.hyperlinks != line.hyperlinks
                || row.line.style.bg != line.line.style.bg
                || (!blank
                    && !row
                        .line
                        .styled_graphemes(Style::default())
                        .eq(line.line.styled_graphemes(Style::default())))
            {
                return false;
            }
            count += 1;
        }
        let suffix = if printed.is_empty() {
            self.display_lines_for_history_insert(source.as_ref(), width)
        } else {
            lines[count..].to_vec()
        };
        self.last_rendered_history_tail = Some(super::history_ui::RenderedHistoryTail {
            cell: Arc::downgrade(source),
            lines,
        });
        tui.insert_history_hyperlink_lines_with_wrap_policy(
            suffix,
            self.history_line_wrap_policy(),
        );
        tui.mark_finalized_history();
        true
    }

    fn finish_agent_message_consolidation(
        &mut self,
        tui: &mut tui::Tui,
        scrollback_reflow: ConsolidationScrollbackReflow,
    ) -> Result<()> {
        match scrollback_reflow {
            ConsolidationScrollbackReflow::IfResizeReflowRan => {
                self.maybe_finish_stream_reflow(tui)?;
            }
            ConsolidationScrollbackReflow::Required
            | ConsolidationScrollbackReflow::CompletedTable { .. } => {
                self.finish_required_stream_reflow(tui)?;
            }
        }

        Ok(())
    }
}
