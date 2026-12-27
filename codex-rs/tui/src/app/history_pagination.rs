//! Load bounded history pages for terminal scrollback and the transcript overlay.

use std::ops::Range;

use super::*;
use crate::app_server_session::HISTORY_ITEM_PAGE_LIMIT;
use crate::app_server_session::thread_items_page_params;
use crate::history_cell::is_session_history_prefix_cell;
use crate::pager_overlay::TranscriptHistoryState;
use crate::thread_transcript::RawReasoningVisibility;
use crate::thread_transcript::thread_items_with_turns_to_transcript_cells;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ThreadItemsListResponse;
use codex_app_server_protocol::TurnItemsView;

#[path = "history_completion.rs"]
mod completion;

const SCROLLBACK_REFILL_MAX_WAIT: Duration = Duration::from_secs(5);

impl App {
    /// Start one bounded page request shared by scrollback refill and the transcript overlay.
    pub(crate) fn request_older_history_page(
        &self,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
    ) -> bool {
        // Merge-safety anchor: asynchronous older-page requests carry the fixed window with the cursor.
        let Some((cursor, history_window)) = app_server.begin_older_history_page(thread_id) else {
            return false;
        };
        tracing::debug!(
            %thread_id,
            %cursor,
            overlay = self.overlay.is_some(),
            "loading older transcript history page"
        );
        let request_id = app_server.next_request_id();
        let request_handle = app_server.request_handle();
        let app_event_tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let result = request_handle
                .request_typed::<ThreadItemsListResponse>(ClientRequest::ThreadItemsList {
                    request_id,
                    params: thread_items_page_params(
                        thread_id,
                        /*turn_id*/ None,
                        Some(cursor.clone()),
                        HISTORY_ITEM_PAGE_LIMIT,
                        history_window,
                    ),
                })
                .await
                .map_err(|err| err.to_string());
            app_event_tx.send(AppEvent::OlderThreadHistoryLoaded {
                thread_id,
                cursor,
                result,
            });
        });
        true
    }

    pub(super) async fn handle_older_history_page(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        cursor: &str,
        result: Result<ThreadItemsListResponse, String>,
    ) -> Result<()> {
        if !app_server.is_older_history_page_pending(thread_id, cursor) {
            return Ok(());
        }
        if self.chat_widget.thread_id() != Some(thread_id) {
            app_server.cancel_older_history_page(thread_id, cursor);
            return Ok(());
        }
        let page = result.map_err(|err| color_eyre::eyre::eyre!(err))?;
        let Some(store) = self
            .thread_event_channels
            .get(&thread_id)
            .map(|channel| Arc::clone(&channel.store))
        else {
            app_server.cancel_older_history_page(thread_id, cursor);
            return Ok(());
        };
        let (cwd, mut turns) = {
            let store = store.lock().await;
            (
                store
                    .session
                    .as_ref()
                    .map_or_else(|| self.config.cwd.clone(), |session| session.cwd.clone()),
                store.turns.clone(),
            )
        };
        // Merge-safety anchor: an edit can replay a known-empty turn before the
        // preceding turn's page arrives. That page must not repeat the notice.
        let replayed_empty_turns = turns
            .iter()
            .filter(|turn| {
                turn.items.is_empty()
                    && turn.items_view != TurnItemsView::NotLoaded
                    && turn.status != TurnStatus::InProgress
            })
            .map(|turn| turn.id.clone())
            .collect::<HashSet<_>>();
        let Some(items) = app_server
            .apply_older_history_page(thread_id, cursor, page, &mut turns)
            .await?
        else {
            // Merge-safety anchor: keep the newly discovered headers, but wait for their owning item page
            // before inserting any cells or moving the viewport.
            merge_older_turns(&mut store.lock().await.turns, turns);
            self.request_older_history_page(app_server, thread_id);
            return Ok(());
        };
        // Merge-safety anchor: settle drafts from accepted pages without replaying user submissions or widening the window.
        for (_, item) in &items {
            if let ThreadItemPayload::UserMessage { content, .. } = item {
                self.chat_widget.reconcile_question_receipt(content);
            }
        }
        let overlap_only = items.is_empty();
        let visibility = if self.config.show_raw_agent_reasoning {
            RawReasoningVisibility::Visible
        } else {
            RawReasoningVisibility::Hidden
        };
        let width = tui.terminal.last_known_screen_size.width;
        // Merge-safety anchor: older pages retain inputs without native Review-only filtering.
        let cells = self.project_older_history_cells(
            items,
            &turns,
            &replayed_empty_turns,
            thread_id,
            &cwd,
            visibility,
        );
        let inserted = self.prepend_older_transcript_cells(cells);
        if !inserted.is_empty() {
            self.join_older_activity_group(inserted.end, &turns);
        }
        merge_older_turns(&mut store.lock().await.turns, turns);
        self.scrollback_has_older_history = app_server.has_older_history(thread_id);
        if overlap_only
            && self.scrollback_has_older_history
            && app_server.has_rebased_history(thread_id)
            && self.request_older_history_page(app_server, thread_id)
        {
            return Ok(());
        }
        if self.backtrack.overlay_preview_active
            && self.backtrack.nth_user_message == usize::MAX
            && !self.scrollback_has_older_history
        {
            self.cancel_transcript_browsing(tui);
            self.chat_widget.add_info_message(
                "No previous message to edit.".to_string(),
                /*hint*/ None,
            );
        }

        self.finish_history_page(tui, app_server, thread_id, width);
        Ok(())
    }

    /// Project terminal rows with their history, without replaying live turn events.
    fn project_older_history_cells(
        &mut self,
        items: Vec<(String, ThreadItemPayload)>,
        turns: &[Turn],
        replayed_empty_turns: &HashSet<String>,
        thread_id: ThreadId,
        cwd: &AbsolutePathBuf,
        visibility: RawReasoningVisibility,
    ) -> Vec<Arc<dyn HistoryCell>> {
        let mut cells = Vec::new();
        for (items, turn) in completion::group_turn_items(items, turns) {
            cells.extend(thread_items_with_turns_to_transcript_cells(
                Some(thread_id),
                cwd,
                items,
                visibility,
                Some(&self.config),
            ));
            if let Some(turn) = turn
                && !replayed_empty_turns.contains(&turn.id)
                && let Some(cell) = self.chat_widget.older_turn_end_cell(turn)
            {
                cells.push(cell);
            }
        }
        for cell in cells.iter_mut().filter_map(Arc::get_mut) {
            self.link_viewed_image(cell);
        }
        cells
    }

    /// Insert each page once, keeping session headers and any backtrack selection in place.
    fn prepend_older_transcript_cells(&mut self, cells: Vec<Arc<dyn HistoryCell>>) -> Range<usize> {
        if self.backtrack.overlay_preview_active {
            let added_prompts = crate::app_backtrack::user_count(&cells);
            self.backtrack.nth_user_message = if self.backtrack.nth_user_message == usize::MAX {
                added_prompts.checked_sub(1).unwrap_or(usize::MAX)
            } else {
                self.backtrack
                    .nth_user_message
                    .saturating_add(added_prompts)
            };
        }
        let index = if let Some(Overlay::Transcript(overlay)) = self.overlay.as_mut() {
            overlay.prepend(cells.clone())
        } else {
            self.transcript_cells
                .iter()
                .rposition(|cell| is_session_history_prefix_cell(cell.as_ref()))
                .map_or(/*default*/ 0, |index| index.saturating_add(/*rhs*/ 1))
        };
        let inserted = index..index + cells.len();
        self.transcript_cells.splice(index..index, cells);
        inserted
    }

    /// Continue overlay traversal or refill terminal scrollback.
    fn finish_history_page(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        width: u16,
    ) {
        if let Some(Overlay::Transcript(overlay)) = self.overlay.as_mut() {
            let previous_state = overlay.set_history_state(if self.scrollback_has_older_history {
                TranscriptHistoryState::Partial
            } else {
                TranscriptHistoryState::Complete
            });
            if previous_state == TranscriptHistoryState::LoadingBeginning
                && self.scrollback_has_older_history
                && self.request_older_history_page(app_server, thread_id)
                && let Some(Overlay::Transcript(overlay)) = self.overlay.as_mut()
            {
                overlay.set_history_state(TranscriptHistoryState::LoadingBeginning);
            } else if self.transcript_reflow.refill_deadline.take().is_some()
                || previous_state == TranscriptHistoryState::Partial
            {
                // Merge-safety anchor: Latest can inherit a native request after replay consumed its deadline.
                self.schedule_immediate_resize_reflow(tui);
            }
        } else {
            let wrap_width = self.chat_widget.history_wrap_width(width);
            let rendered_rows = self
                .render_transcript_lines_for_reflow(wrap_width)
                .lines
                .len();
            if self.scrollback_history_needs_top_up(rendered_rows)
                && self.request_older_history_page(app_server, thread_id)
            {
                // Merge-safety anchor: never batch the first visible tail behind another page.
                // Keep the refill marker until replay so it cannot start a duplicate request.
                if !self.transcript_reflow.emitted_conversation {
                    self.transcript_reflow.refill_deadline = Some(Instant::now());
                    self.schedule_immediate_resize_reflow(tui);
                } else if self.transcript_reflow.refill_deadline.is_none() {
                    self.transcript_reflow.refill_deadline =
                        Some(Instant::now() + SCROLLBACK_REFILL_MAX_WAIT);
                    tui.frame_requester()
                        .schedule_frame_in(SCROLLBACK_REFILL_MAX_WAIT);
                }
                return;
            }
            self.transcript_reflow.refill_deadline = None;
            self.schedule_immediate_resize_reflow(tui);
        }
        if self.backtrack.overlay_preview_active {
            self.apply_backtrack_selection_internal(self.backtrack.nth_user_message);
        }
        tui.frame_requester().schedule_frame();
    }
}

/// Preserve events received while the request was in flight and deduplicate overlapping pages.
fn merge_older_turns(current_turns: &mut Vec<Turn>, older_turns: Vec<Turn>) {
    let overlaps = older_turns
        .iter()
        .any(|turn| current_turns.iter().any(|current| current.id == turn.id));
    let mut insertion = if overlaps { current_turns.len() } else { 0 };
    for turn in older_turns.into_iter().rev() {
        if let Some(index) = current_turns
            .iter()
            .position(|current| current.id == turn.id)
        {
            let current = &mut current_turns[index];
            if current.items_view == TurnItemsView::NotLoaded {
                current.items_view = turn.items_view;
            }
            let overlaps = turn
                .items
                .iter()
                .any(|item| current.items.iter().any(|known| known.id() == item.id()));
            let mut item_insertion = if overlaps { current.items.len() } else { 0 };
            for item in turn.items.into_iter().rev() {
                if let Some(index) = current
                    .items
                    .iter()
                    .position(|known| known.id() == item.id())
                {
                    item_insertion = index;
                } else {
                    current.items.insert(item_insertion, item);
                }
            }
            insertion = index;
        } else {
            current_turns.insert(insertion, turn);
        }
    }
}

#[cfg(test)]
#[path = "history_pagination_tests.rs"]
mod tests;
