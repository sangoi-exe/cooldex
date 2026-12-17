//! Bounded app-server transcript loading for resume, fork, and transcript views.

use codex_app_server_protocol::ThreadItem;
use std::collections::HashSet;

use super::AppServerSession;
use crate::history_cell::HistoryRenderMode;
use crate::legacy_core::config::Config;
use crate::resize_reflow_cap::resize_reflow_max_rows;
use crate::thread_transcript::RawReasoningVisibility;
use crate::thread_transcript::thread_items_to_transcript_cells;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::Thread;
use codex_app_server_protocol::ThreadHistoryWindow;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadItemsListCursor;
use codex_app_server_protocol::ThreadItemsListParams;
use codex_app_server_protocol::ThreadItemsListResponse;
use codex_app_server_protocol::ThreadTurnsListParams;
use codex_app_server_protocol::ThreadTurnsListResponse;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnItemsView;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::TurnsPage;
use codex_protocol::ThreadId;
use color_eyre::eyre::Result;
use color_eyre::eyre::WrapErr;

#[path = "prompt_edit_history.rs"]
mod prompt_edit_history;

pub(crate) const INITIAL_HISTORY_TURN_LIMIT: u32 = 5;
pub(crate) const HISTORY_ITEM_PAGE_LIMIT: u32 = 100;
pub(crate) const HISTORY_ITEM_SCAN_LIMIT: usize = 4 * HISTORY_ITEM_PAGE_LIMIT as usize;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HistoryHydrationScope {
    Initial,
    Complete,
    /// Read all item pages and reject known gaps before writing an export.
    Export,
}

/// Limits initial hydration independently from the number of items retained by later paging.
struct HistoryLoadBudget {
    rows: Option<usize>,
    items: Option<usize>,
}

impl HistoryLoadBudget {
    fn new(
        scope: HistoryHydrationScope,
        config: Option<&Config>,
        local_settings: Option<&crate::local_settings::LocalSettings>,
    ) -> Self {
        // Merge-safety anchor: initial display uses the scrollback cap, independent of viewport height.
        let rows = local_settings
            .and_then(|settings| resize_reflow_max_rows(settings.terminal_resize_reflow()));
        let items = match (scope, config, rows) {
            (HistoryHydrationScope::Complete | HistoryHydrationScope::Export, _, _)
            | (HistoryHydrationScope::Initial, Some(_), None) => None,
            (HistoryHydrationScope::Initial, Some(_), Some(max_rows)) => {
                Some(max_rows.saturating_add(HISTORY_ITEM_SCAN_LIMIT))
            }
            (HistoryHydrationScope::Initial, None, _) => Some(HISTORY_ITEM_PAGE_LIMIT as usize),
        };
        Self { rows, items }
    }

    fn next_page_size(&self, rendered_rows: usize, scanned_items: usize) -> Option<u32> {
        let remaining_rows = self.rows.map(|budget| budget.saturating_sub(rendered_rows));
        let remaining_items = self
            .items
            .map(|budget| budget.saturating_sub(scanned_items));
        if remaining_rows == Some(0) || remaining_items == Some(0) {
            return None;
        }
        let limit = remaining_items
            .unwrap_or(HISTORY_ITEM_PAGE_LIMIT as usize)
            .min(HISTORY_ITEM_PAGE_LIMIT as usize);
        // After the first page, hidden items must not reduce requests to one item.
        let limit = if scanned_items != 0 {
            limit
        } else {
            limit.min(remaining_rows.unwrap_or(limit))
        };
        Some(limit as u32)
    }
}

pub(crate) fn thread_items_page_params(
    thread_id: ThreadId,
    turn_id: Option<&str>,
    cursor: Option<String>,
    limit: u32,
    history_window: Option<ThreadHistoryWindow>,
) -> ThreadItemsListParams {
    ThreadItemsListParams {
        thread_id: thread_id.to_string(),
        turn_id: turn_id.map(str::to_string),
        cursor: cursor.map(ThreadItemsListCursor::Opaque),
        limit: Some(limit),
        sort_direction: Some(SortDirection::Desc),
        history_window,
    }
}

fn advancing_cursor(
    current: Option<&str>,
    next: Option<String>,
    seen_cursors: &mut HashSet<String>,
    strict_export: bool,
) -> Result<Option<String>> {
    if let Some(current) = current {
        seen_cursors.insert(current.to_string());
    }
    if let Some(cursor) = &next
        && !seen_cursors.insert(cursor.clone())
    {
        if strict_export {
            color_eyre::eyre::bail!("history pagination repeated a cursor");
        }
        return Ok(None);
    }
    Ok(next)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ThreadHistoryPagination {
    // Merge-safety anchor: only durable export rejects gaps; display paging remains best-effort.
    strict_export: bool,
    // Merge-safety anchor: every transcript page reuses the resume-resolved window, including a fixed beginning.
    history_window: Option<ThreadHistoryWindow>,
    // Merge-safety anchor: the attachment boundary stays fixed while older-page cursors advance.
    attachment_item_cursor: Option<String>,
    next_turn_cursor: Option<String>,
    next_item_cursor: Option<String>,
    // A replacement cursor starts at the tip and can overlap already loaded headers.
    rebased_turn_scan: bool,
    turn_scan_frontier: Option<String>,
    seen_turn_cursors: HashSet<String>,
    seen_item_cursors: HashSet<String>,
    // Empty neighbors confirmed for a page not yet ready to display.
    pending_empty_turns: HashSet<String>,
    loading_older: bool,
}

impl ThreadHistoryPagination {
    fn publish_empty_turns(&mut self, turns: &mut [Turn]) {
        for turn in turns {
            if turn.items_view == TurnItemsView::NotLoaded
                && turn.status != TurnStatus::InProgress
                && (self.next_item_cursor.is_none() || self.pending_empty_turns.contains(&turn.id))
            {
                turn.items_view = TurnItemsView::Summary;
            }
        }
        self.pending_empty_turns.clear();
    }
}

#[cfg(test)]
impl ThreadHistoryPagination {
    pub(crate) fn for_test(
        history_window: Option<ThreadHistoryWindow>,
        next_item_cursor: Option<String>,
    ) -> Self {
        Self {
            history_window,
            next_item_cursor,
            ..Self::default()
        }
    }
}

// Merge-safety anchor: fixed seeds must match the requested view; only Full includes live items.
pub(super) struct WindowedHistorySeed {
    pub(super) window: ThreadHistoryWindow,
    pub(super) items_view: TurnItemsView,
    pub(super) initial_turns_page: TurnsPage,
}

impl AppServerSession {
    pub(crate) fn history_pagination_for_reconnect(
        &self,
    ) -> std::collections::HashMap<ThreadId, ThreadHistoryPagination> {
        let mut pages = self.history_pagination.clone();
        for page in pages.values_mut() {
            page.loading_older = false;
        }
        pages
    }

    pub(crate) fn set_history_pagination(
        &mut self,
        pages: std::collections::HashMap<ThreadId, ThreadHistoryPagination>,
    ) {
        self.history_pagination = pages;
    }

    pub(crate) fn thread_history_window(&self, thread_id: ThreadId) -> Option<ThreadHistoryWindow> {
        self.history_pagination
            .get(&thread_id)
            .and_then(|page| page.history_window.clone())
    }

    pub(crate) fn has_older_history(&self, thread_id: ThreadId) -> bool {
        self.history_pagination
            .get(&thread_id)
            .is_some_and(|page| page.next_item_cursor.is_some())
    }

    pub(crate) fn has_rebased_history(&self, thread_id: ThreadId) -> bool {
        self.history_pagination
            .get(&thread_id)
            .is_some_and(|page| page.rebased_turn_scan)
    }

    pub(crate) fn begin_older_history_page(
        &mut self,
        thread_id: ThreadId,
    ) -> Option<(String, Option<ThreadHistoryWindow>)> {
        let page = self.history_pagination.get_mut(&thread_id)?;
        if page.loading_older {
            return None;
        }
        let cursor = page.next_item_cursor.clone()?;
        page.loading_older = true;
        Some((cursor, page.history_window.clone()))
    }

    /// Match a completion to the page still pending for this thread, before interpreting its result.
    pub(crate) fn is_older_history_page_pending(&self, thread_id: ThreadId, cursor: &str) -> bool {
        self.pending_older_history_cursor(thread_id) == Some(cursor)
    }

    pub(crate) fn pending_older_history_cursor(&self, thread_id: ThreadId) -> Option<&str> {
        self.history_pagination
            .get(&thread_id)
            .filter(|page| page.loading_older)
            .and_then(|page| page.next_item_cursor.as_deref())
    }

    pub(crate) fn cancel_older_history_page(&mut self, thread_id: ThreadId, cursor: &str) {
        if let Some(page) = self.history_pagination.get_mut(&thread_id)
            && page.next_item_cursor.as_deref() == Some(cursor)
        {
            page.loading_older = false;
        }
    }

    /// None defers the whole page at the same cursor until its notices are ready.
    pub(crate) async fn apply_older_history_page(
        &mut self,
        thread_id: ThreadId,
        cursor: &str,
        page: ThreadItemsListResponse,
        turns: &mut Vec<Turn>,
    ) -> Result<Option<Vec<(String, ThreadItemPayload)>>> {
        if !self.is_older_history_page_pending(thread_id, cursor) {
            return Ok(Some(Vec::new()));
        }
        let Some(mut state) = self.history_pagination.get(&thread_id).cloned() else {
            return Ok(Some(Vec::new()));
        };
        let mut gap_scans = 0;
        let items = self
            .merge_thread_item_page(
                thread_id,
                page,
                &mut state,
                turns,
                Some(HISTORY_ITEM_PAGE_LIMIT as usize),
                &mut gap_scans,
            )
            .await?;
        if state.next_item_cursor.is_none() {
            state.publish_empty_turns(turns);
        }
        state.loading_older = false;
        self.history_pagination.insert(thread_id, state);
        Ok(items)
    }

    pub(crate) async fn thread_items_page(
        &mut self,
        thread_id: ThreadId,
        turn_id: Option<&str>,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<ThreadItemsListResponse> {
        self.thread_items_page_in_window(thread_id, turn_id, cursor, limit, None)
            .await
    }

    async fn thread_items_page_in_window(
        &mut self,
        thread_id: ThreadId,
        turn_id: Option<&str>,
        cursor: Option<String>,
        limit: u32,
        history_window: Option<ThreadHistoryWindow>,
    ) -> Result<ThreadItemsListResponse> {
        self.thread_items_page_ordered(
            thread_id,
            turn_id,
            cursor,
            limit,
            history_window,
            SortDirection::Desc,
        )
        .await
    }

    // Merge-safety anchor: a late item can cross turn boundaries. Resolve each gap
    // before releasing its preceding item, the only place its notice can be inserted.
    async fn terminal_gaps_ready(
        &mut self,
        thread_id: ThreadId,
        turns: &[Turn],
        state: &mut ThreadHistoryPagination,
        page: &ThreadItemsListResponse,
        scan_limit: Option<usize>,
        scans: &mut usize,
    ) -> Result<bool> {
        // Complete reads reach the end without probes. An exhausted cursor proves emptiness.
        let (Some(limit), Some(cursor)) = (scan_limit, &page.next_cursor) else {
            return Ok(true);
        };
        let incoming = page
            .data
            .iter()
            .map(|entry| entry.turn_id.as_str())
            .collect::<HashSet<_>>();
        let mut reached = false;
        for turn in turns {
            if !turn.items.is_empty() {
                reached = false;
                continue;
            }
            if incoming.contains(turn.id.as_str()) {
                // The first item reached in descending order is the turn's last item.
                reached = true;
                continue;
            }
            if !reached
                || turn.status == TurnStatus::InProgress
                || turn.items_view != TurnItemsView::NotLoaded
                || state.pending_empty_turns.contains(&turn.id)
            {
                continue;
            }
            if *scans >= limit {
                return Ok(false);
            }
            let unseen = self
                .thread_items_page_in_window(
                    thread_id,
                    Some(&turn.id),
                    Some(cursor.clone()),
                    1,
                    state.history_window.clone(),
                )
                .await?;
            *scans += 1;
            if unseen.data.is_empty() {
                state.pending_empty_turns.insert(turn.id.clone());
            } else {
                reached = false;
            }
        }
        Ok(true)
    }

    async fn thread_items_page_ordered(
        &mut self,
        thread_id: ThreadId,
        turn_id: Option<&str>,
        cursor: Option<String>,
        limit: u32,
        history_window: Option<ThreadHistoryWindow>,
        direction: SortDirection,
    ) -> Result<ThreadItemsListResponse> {
        let request_id = self.next_request_id();
        let mut params =
            thread_items_page_params(thread_id, turn_id, cursor, limit, history_window);
        params.sort_direction = Some(direction);
        self.request_handle
            .request_typed(ClientRequest::ThreadItemsList { request_id, params })
            .await
            .wrap_err("failed to load a bounded thread item page")
    }

    pub(crate) async fn thread_turns_page(
        &mut self,
        thread_id: ThreadId,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<ThreadTurnsListResponse> {
        self.thread_turns_page_in_window(thread_id, cursor, limit, TurnItemsView::NotLoaded, None)
            .await
    }

    async fn thread_turns_page_in_window(
        &mut self,
        thread_id: ThreadId,
        cursor: Option<String>,
        limit: u32,
        items_view: TurnItemsView,
        history_window: Option<ThreadHistoryWindow>,
    ) -> Result<ThreadTurnsListResponse> {
        let request_id = self.next_request_id();
        self.request_handle
            .request_typed(ClientRequest::ThreadTurnsList {
                request_id,
                params: ThreadTurnsListParams {
                    thread_id: thread_id.to_string(),
                    cursor,
                    limit: Some(limit),
                    sort_direction: Some(SortDirection::Desc),
                    items_view: Some(items_view),
                    history_window,
                },
            })
            .await
            .wrap_err("failed to load a bounded thread history page")
    }

    async fn load_page_turns(
        &mut self,
        thread_id: ThreadId,
        page: &ThreadItemsListResponse,
        state: &mut ThreadHistoryPagination,
        turns: &mut Vec<Turn>,
    ) -> Result<()> {
        let mut missing_turn_ids = page
            .data
            .iter()
            .filter(|entry| !turns.iter().any(|turn| turn.id == entry.turn_id))
            .map(|entry| entry.turn_id.clone())
            .collect::<HashSet<_>>();
        for entry in &page.data {
            while !turns.iter().any(|turn| turn.id == entry.turn_id) {
                let Some(cursor) = state.next_turn_cursor.take() else {
                    if state.strict_export {
                        color_eyre::eyre::bail!("a history item has no matching turn");
                    }
                    break;
                };
                // Fetch only the remaining item-backed turns so metadata does not run ahead
                // of this page. Empty turns between them may require another bounded request.
                let limit = missing_turn_ids.len().min(HISTORY_ITEM_PAGE_LIMIT as usize) as u32;
                let page = self
                    .thread_turns_page_in_window(
                        thread_id,
                        Some(cursor.clone()),
                        limit,
                        TurnItemsView::NotLoaded,
                        state.history_window.clone(),
                    )
                    .await?;
                state.next_turn_cursor = advancing_cursor(
                    Some(&cursor),
                    page.next_cursor,
                    &mut state.seen_turn_cursors,
                    state.strict_export,
                )?;
                if state.rebased_turn_scan {
                    let mut insertion = state
                        .turn_scan_frontier
                        .as_ref()
                        .and_then(|id| turns.iter().position(|turn| &turn.id == id))
                        .unwrap_or(turns.len());
                    for turn in page.data {
                        missing_turn_ids.remove(&turn.id);
                        state.turn_scan_frontier = Some(turn.id.clone());
                        if let Some(index) = turns.iter().position(|known| known.id == turn.id) {
                            insertion = index;
                        } else {
                            turns.insert(insertion, turn);
                        }
                    }
                } else {
                    for turn in &page.data {
                        missing_turn_ids.remove(&turn.id);
                    }
                    turns.splice(0..0, page.data.into_iter().rev());
                }
            }
        }
        Ok(())
    }

    async fn merge_thread_item_page(
        &mut self,
        thread_id: ThreadId,
        page: ThreadItemsListResponse,
        state: &mut ThreadHistoryPagination,
        turns: &mut Vec<Turn>,
        scan_limit: Option<usize>,
        scans: &mut usize,
    ) -> Result<Option<Vec<(String, ThreadItemPayload)>>> {
        self.load_page_turns(thread_id, &page, state, turns).await?;
        if !self
            .terminal_gaps_ready(thread_id, turns, state, &page, scan_limit, scans)
            .await?
        {
            return Ok(None);
        }
        state.next_item_cursor = advancing_cursor(
            state.next_item_cursor.as_deref(),
            page.next_cursor,
            &mut state.seen_item_cursors,
            state.strict_export,
        )?;
        let mut items = Vec::new();
        for entry in page.data {
            if let Some(turn) = turns.iter_mut().find(|turn| turn.id == entry.turn_id)
                && !turn.items.iter().any(|item| item.id() == entry.item.id())
            {
                items.push((entry.turn_id.clone(), entry.item.payload.clone()));
                turn.items.insert(/*index*/ 0, ThreadItem::from(entry));
                turn.items_view = TurnItemsView::Summary;
            }
        }
        if state.next_item_cursor.is_some() && !state.pending_empty_turns.is_empty() {
            state.publish_empty_turns(turns);
        }
        items.reverse();
        Ok(Some(items))
    }

    /// Hydrates paginated threads through bounded turn and item pages.
    pub(crate) async fn hydrate_initial_thread_history(
        &mut self,
        thread: &mut Thread,
        turn_cursor: Option<String>,
        item_cursor: Option<String>,
        config: Option<&Config>,
        local_settings: Option<&crate::local_settings::LocalSettings>,
        scope: HistoryHydrationScope,
    ) -> Result<()> {
        self.hydrate_thread_history(
            thread,
            turn_cursor,
            item_cursor,
            config,
            local_settings,
            scope,
            None,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "share the existing hydration and budget owner"
    )]
    pub(super) async fn hydrate_thread_history(
        &mut self,
        thread: &mut Thread,
        turn_cursor: Option<String>,
        item_cursor: Option<String>,
        config: Option<&Config>,
        local_settings: Option<&crate::local_settings::LocalSettings>,
        scope: HistoryHydrationScope,
        seed: Option<WindowedHistorySeed>,
    ) -> Result<()> {
        let thread_id = ThreadId::from_string(&thread.id)
            .wrap_err("invalid thread id in bounded history response")?;
        let (page, history_window, next_item_cursor) = if let Some(seed) = seed {
            let page = seed.initial_turns_page;
            if page
                .data
                .iter()
                .any(|turn| turn.items_view != seed.items_view)
            {
                color_eyre::eyre::bail!("windowed history page changed the requested items view");
            }
            // A header-only seed still needs item pages even when it covers every turn.
            let next_item_cursor =
                if seed.items_view == TurnItemsView::Full && page.next_cursor.is_none() {
                    None
                } else {
                    item_cursor.clone()
                };
            (page, Some(seed.window), next_item_cursor)
        } else {
            (
                self.thread_turns_page(thread_id, turn_cursor, INITIAL_HISTORY_TURN_LIMIT)
                    .await?
                    .into(),
                None,
                item_cursor.clone(),
            )
        };
        let windowed = history_window.is_some();
        thread.turns = page.data.into_iter().rev().collect();
        let mut state = ThreadHistoryPagination {
            strict_export: scope == HistoryHydrationScope::Export,
            history_window,
            attachment_item_cursor: item_cursor,
            next_turn_cursor: page.next_cursor,
            next_item_cursor,
            ..ThreadHistoryPagination::default()
        };
        let width = crossterm::terminal::size().map_or(80, |(width, _)| width.max(1));
        let budget = HistoryLoadBudget::new(scope, config, local_settings);
        // A Full seed can contain live items unavailable from item pages. Keep it intact and
        // account for it before deciding whether the viewport needs any additional requests.
        let seed_items = thread
            .turns
            .iter()
            .flat_map(|turn| turn.items.iter().map(|item| item.payload.clone()))
            .collect::<Vec<_>>();
        let mut scanned_items = seed_items.len();
        let mut rendered_rows = if let Some((config, local_settings)) = config.zip(local_settings) {
            rendered_history_rows(
                thread_id,
                thread,
                seed_items,
                config,
                local_settings,
                width,
                0,
            )
        } else {
            scanned_items
        };
        while let Some(limit) = budget.next_page_size(rendered_rows, scanned_items) {
            if windowed && state.next_item_cursor.is_none() {
                break;
            }
            let mut page = self
                .thread_items_page_in_window(
                    thread_id,
                    /*turn_id*/ None,
                    state.next_item_cursor.clone(),
                    limit,
                    state.history_window.clone(),
                )
                .await?;
            if page.data.is_empty() && !state.strict_export {
                state.next_item_cursor = None;
                break;
            }
            // A regular fork has no resume cursor. The first descending page identifies its attachment tip.
            if config.is_some() && state.attachment_item_cursor.is_none() {
                state.attachment_item_cursor =
                    Some(page.backwards_cursor.take().ok_or_else(|| {
                        color_eyre::eyre::eyre!(
                            "nonempty attachment item page omitted its backwards cursor"
                        )
                    })?);
            }
            scanned_items = scanned_items.saturating_add(page.data.len());
            let Some(items) = self
                .merge_thread_item_page(
                    thread_id,
                    page,
                    &mut state,
                    &mut thread.turns,
                    budget.items,
                    &mut scanned_items,
                )
                .await?
            else {
                // A first unwindowed read starts without a cursor. Its inclusive
                // attachment tip lets older paging repeat this exact boundary.
                if state.next_item_cursor.is_none() {
                    state
                        .next_item_cursor
                        .clone_from(&state.attachment_item_cursor);
                }
                break;
            };
            if state.next_item_cursor.is_none() {
                break;
            }
            if budget.rows.is_none() {
                continue;
            }
            if let Some((config, local_settings)) = config.zip(local_settings) {
                rendered_rows = rendered_history_rows(
                    thread_id,
                    thread,
                    items.into_iter().map(|(_, item)| item).collect(),
                    config,
                    local_settings,
                    width,
                    rendered_rows,
                );
            } else {
                rendered_rows = rendered_rows.saturating_add(items.len());
            }
        }
        if state.next_item_cursor.is_none() {
            state.publish_empty_turns(&mut thread.turns);
        }
        if config.is_some() {
            self.history_pagination.insert(thread_id, state);
        }
        Ok(())
    }
}

fn rendered_history_rows(
    thread_id: ThreadId,
    thread: &Thread,
    items: Vec<ThreadItemPayload>,
    config: &Config,
    local_settings: &crate::local_settings::LocalSettings,
    width: u16,
    rendered_rows: usize,
) -> usize {
    let visibility = if config.show_raw_agent_reasoning {
        RawReasoningVisibility::Visible
    } else {
        RawReasoningVisibility::Hidden
    };
    let mode = if local_settings.tui.raw_output_mode {
        HistoryRenderMode::Raw
    } else {
        HistoryRenderMode::Rich
    };
    thread_items_to_transcript_cells(
        Some(thread_id),
        &thread.cwd,
        items,
        visibility,
        Some(config),
    )
    .into_iter()
    .fold(rendered_rows, |rows, cell| {
        let height = usize::from(cell.desired_height_for_mode(width, mode));
        rows + height + usize::from(height != 0 && rows != 0 && !cell.is_stream_continuation())
    })
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
