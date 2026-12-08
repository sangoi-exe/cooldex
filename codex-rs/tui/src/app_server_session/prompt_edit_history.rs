//! Identity-checked prompt rewind and reconciliation of the retained display history.

use super::AppServerSession;
use super::HISTORY_ITEM_PAGE_LIMIT;
use super::ThreadHistoryPagination;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::ThreadHistoryMode;
use codex_app_server_protocol::ThreadItem;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadRevertParams;
use codex_app_server_protocol::ThreadRevertResponse;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnItemsView;
use codex_protocol::ThreadId;
use color_eyre::eyre::Result;
use std::collections::HashMap;
use std::collections::HashSet;

impl AppServerSession {
    pub(crate) async fn revert_thread(
        &mut self,
        thread_id: ThreadId,
        before_turn_id: String,
    ) -> std::result::Result<ThreadRevertResponse, codex_app_server_client::TypedRequestError> {
        let request_id = self.next_request_id();
        self.request_handle
            .request_typed(ClientRequest::ThreadRevert {
                request_id,
                params: ThreadRevertParams {
                    thread_id: thread_id.to_string(),
                    before_turn_id,
                },
            })
            .await
    }

    /// Refresh only loaded items in retained turns: a late result from an earlier turn can
    /// disappear when the later selected turn is removed from the recording.
    pub(crate) async fn refresh_retained_history_after_prompt_edit(
        &mut self,
        thread_id: ThreadId,
        response: &ThreadRevertResponse,
        retained_turns: &mut Vec<Turn>,
        refreshed_turns: &[Turn],
        had_older_history: bool,
    ) -> Result<()> {
        let history_window = self.thread_history_window(thread_id);
        let has_older_history = had_older_history || self.has_older_history(thread_id);
        let mut prompt_orders: HashMap<String, Vec<Vec<String>>> = HashMap::new();
        for turn in retained_turns.iter().chain(refreshed_turns) {
            prompt_orders.entry(turn.id.clone()).or_default().push(
                turn.items
                    .iter()
                    .filter(|item| matches!(item.payload, ThreadItemPayload::UserMessage { .. }))
                    .map(|item| item.id().to_string())
                    .collect(),
            );
        }
        if !refreshed_turns.is_empty() {
            let needed = retained_turns
                .iter()
                .chain(refreshed_turns)
                .map(|turn| turn.id.clone())
                .collect::<HashSet<_>>();
            let mut headers = self
                .prompt_edit_turn_headers(thread_id, needed.clone())
                .await?;
            headers.retain(|turn| needed.contains(&turn.id));
            for header in &mut headers {
                for source in retained_turns
                    .iter()
                    .chain(refreshed_turns)
                    .filter(|turn| turn.id == header.id)
                {
                    for item in &source.items {
                        if !header.items.iter().any(|known| known.id() == item.id()) {
                            header.items.push(item.clone());
                        }
                    }
                }
                if !header.items.is_empty() {
                    header.items_view = TurnItemsView::Summary;
                }
            }
            *retained_turns = headers;
        }
        for turn in retained_turns
            .iter_mut()
            .filter(|turn| !turn.items.is_empty())
        {
            let mut remaining = turn
                .items
                .iter()
                .map(|item| item.id().to_string())
                .collect::<HashSet<_>>();
            let mut surviving = Vec::new();
            let mut cursor = None;
            let mut seen_cursors = HashSet::new();
            loop {
                let page = self
                    .thread_items_page_in_window(
                        thread_id,
                        Some(&turn.id),
                        cursor.clone(),
                        HISTORY_ITEM_PAGE_LIMIT,
                        history_window.clone(),
                    )
                    .await?;
                for entry in page.data {
                    if entry.turn_id != turn.id {
                        color_eyre::eyre::bail!(
                            "a retained turn item page returned a different turn"
                        );
                    }
                    if remaining.remove(entry.item.id()) {
                        surviving.push(ThreadItem::from(entry));
                    }
                }
                if remaining.is_empty() {
                    break;
                }
                let Some(next) = page.next_cursor else {
                    break;
                };
                if !seen_cursors.insert(next.clone()) {
                    color_eyre::eyre::bail!("a retained turn item page repeated its cursor");
                }
                cursor = Some(next);
            }
            surviving.reverse();
            for expected in prompt_orders.get(&turn.id).into_iter().flatten() {
                let ids = expected.iter().map(String::as_str).collect::<HashSet<_>>();
                if !expected.iter().map(String::as_str).eq(surviving
                    .iter()
                    .filter(|item| ids.contains(item.id()))
                    .map(ThreadItem::id))
                {
                    color_eyre::eyre::bail!("retained prompts no longer match the reverted thread");
                }
            }
            turn.items = surviving;
        }
        // The old opaque cursors address the discarded lineage, even when loaded items survive.
        let (turn_cursor, item_cursor) = if history_window.is_some() {
            let turns = self
                .thread_turns_page_in_window(
                    thread_id,
                    None,
                    1,
                    TurnItemsView::NotLoaded,
                    history_window.clone(),
                )
                .await?;
            let items = self
                .thread_items_page_in_window(thread_id, None, None, 1, history_window.clone())
                .await?;
            (turns.backwards_cursor, items.backwards_cursor)
        } else {
            (
                response.turns_backwards_cursor.clone(),
                response.items_backwards_cursor.clone(),
            )
        };
        self.history_pagination.insert(
            thread_id,
            ThreadHistoryPagination {
                history_mode: ThreadHistoryMode::Paginated,
                history_window,
                attachment_item_cursor: item_cursor.clone(),
                next_turn_cursor: has_older_history.then_some(turn_cursor).flatten(),
                next_item_cursor: has_older_history.then_some(item_cursor).flatten(),
                rebased_turn_scan: has_older_history,
                ..ThreadHistoryPagination::default()
            },
        );
        Ok(())
    }

    /// Items recorded after the display attachment, in the fixed display window.
    async fn prompt_edit_live_items(
        &mut self,
        thread_id: ThreadId,
    ) -> Result<Vec<(String, ThreadItem)>> {
        let state = self
            .history_pagination
            .get(&thread_id)
            .cloned()
            .unwrap_or_default();
        let mut cursor = state.attachment_item_cursor;
        let mut skip_attachment_item = cursor.is_some();
        let mut seen_cursors = HashSet::new();
        let mut items = Vec::new();
        loop {
            let page = self
                .thread_items_page_ordered(
                    thread_id,
                    None,
                    cursor.clone(),
                    HISTORY_ITEM_PAGE_LIMIT,
                    state.history_window.clone(),
                    SortDirection::Asc,
                )
                .await?;
            for entry in page.data {
                if skip_attachment_item {
                    skip_attachment_item = false;
                    continue;
                }
                items.push((entry.turn_id.clone(), ThreadItem::from(entry)));
            }
            let Some(next) = page.next_cursor else { break };
            if !seen_cursors.insert(next.clone()) {
                color_eyre::eyre::bail!("live history repeated its item cursor");
            }
            cursor = Some(next);
        }
        if skip_attachment_item {
            color_eyre::eyre::bail!("the history attachment boundary no longer exists");
        }
        Ok(items)
    }

    /// Read through the selected item from the start of its unwindowed turn.
    pub(crate) async fn prompt_edit_raw_turn_items(
        &mut self,
        thread_id: ThreadId,
        turn_id: &str,
        item_id: &str,
    ) -> Result<Vec<ThreadItem>> {
        let mut cursor = None;
        let mut seen_cursors = HashSet::new();
        let mut items = Vec::new();
        loop {
            let page = self
                .thread_items_page_ordered(
                    thread_id,
                    Some(turn_id),
                    cursor.clone(),
                    HISTORY_ITEM_PAGE_LIMIT,
                    None,
                    SortDirection::Asc,
                )
                .await?;
            for entry in page.data {
                if entry.turn_id != turn_id {
                    color_eyre::eyre::bail!("a selected turn item page returned a different turn");
                }
                let selected = entry.item.id() == item_id;
                items.push(ThreadItem::from(entry));
                if selected {
                    return Ok(items);
                }
            }
            let Some(next) = page.next_cursor else {
                color_eyre::eyre::bail!("the selected prompt was not found in the persisted turn");
            };
            if !seen_cursors.insert(next.clone()) {
                color_eyre::eyre::bail!("the selected turn repeated its item cursor");
            }
            cursor = Some(next);
        }
    }

    /// Read ordered unwindowed headers through every turn already relevant to the display.
    async fn prompt_edit_turn_headers(
        &mut self,
        thread_id: ThreadId,
        mut needed: HashSet<String>,
    ) -> Result<Vec<Turn>> {
        let mut cursor = None;
        let mut seen_cursors = HashSet::new();
        let mut turns = Vec::new();
        loop {
            let page = self
                .thread_turns_page(thread_id, cursor.clone(), HISTORY_ITEM_PAGE_LIMIT)
                .await?;
            for turn in page.data {
                needed.remove(&turn.id);
                turns.push(turn);
            }
            if needed.is_empty() {
                break;
            }
            let Some(next) = page.next_cursor else {
                color_eyre::eyre::bail!("the loaded history boundary no longer exists");
            };
            if !seen_cursors.insert(next.clone()) {
                color_eyre::eyre::bail!("history repeated its turn cursor");
            }
            cursor = Some(next);
        }
        turns.reverse();
        Ok(turns)
    }

    /// Combine the retained attachment with window-visible items recorded since it.
    pub(crate) async fn history_with_live_items(
        &mut self,
        thread_id: ThreadId,
        stored_turns: &[Turn],
        latest_turn_id: Option<&str>,
        visible_sources: &[(String, String)],
    ) -> Result<Vec<Turn>> {
        let mut items = stored_turns
            .iter()
            .flat_map(|turn| {
                turn.items
                    .iter()
                    .cloned()
                    .map(|item| (turn.id.clone(), item))
            })
            .collect::<Vec<_>>();
        for (turn_id, item) in self.prompt_edit_live_items(thread_id).await? {
            if !items
                .iter()
                .any(|(known_turn, known)| known_turn == &turn_id && known.id() == item.id())
            {
                items.push((turn_id, item));
            }
        }
        let history_window = self.thread_history_window(thread_id);
        let mut missing_by_turn: HashMap<String, HashSet<String>> = HashMap::new();
        for (turn_id, item_id) in visible_sources {
            if items
                .iter()
                .any(|(known_turn, item)| known_turn == turn_id && item.id() == item_id.as_str())
            {
                continue;
            }
            missing_by_turn
                .entry(turn_id.clone())
                .or_default()
                .insert(item_id.clone());
        }
        for (turn_id, mut remaining) in missing_by_turn {
            remaining.extend(
                items
                    .iter()
                    .filter(|(id, _)| id == &turn_id)
                    .map(|(_, item)| item.id().to_string()),
            );
            let mut ordered = Vec::new();
            let mut cursor = None;
            let mut seen_cursors = HashSet::new();
            while !remaining.is_empty() {
                let page = self
                    .thread_items_page_ordered(
                        thread_id,
                        Some(&turn_id),
                        cursor.clone(),
                        HISTORY_ITEM_PAGE_LIMIT,
                        history_window.clone(),
                        SortDirection::Asc,
                    )
                    .await?;
                for entry in page.data {
                    if entry.turn_id != turn_id {
                        color_eyre::eyre::bail!(
                            "a visible turn item page returned a different turn"
                        );
                    }
                    if remaining.remove(entry.item.id()) {
                        ordered.push(ThreadItem::from(entry));
                    }
                }
                if remaining.is_empty() {
                    break;
                }
                let Some(next) = page.next_cursor else {
                    color_eyre::eyre::bail!(
                        "a visible item no longer exists in the displayed history"
                    );
                };
                if !seen_cursors.insert(next.clone()) {
                    color_eyre::eyre::bail!("a visible turn repeated its item cursor");
                }
                cursor = Some(next);
            }
            items.retain(|(id, _)| id != &turn_id);
            items.extend(ordered.into_iter().map(|item| (turn_id.clone(), item)));
        }
        let mut needed = stored_turns
            .iter()
            .map(|turn| turn.id.clone())
            .collect::<HashSet<_>>();
        needed.extend(items.iter().map(|(turn_id, _)| turn_id.clone()));
        if let Some(id) = latest_turn_id {
            needed.insert(id.to_string());
        }
        if needed.is_empty() {
            return Ok(Vec::new());
        }
        let mut turns = self
            .prompt_edit_turn_headers(thread_id, needed.clone())
            .await?;
        if turns.last().map(|turn| turn.id.as_str()) != latest_turn_id {
            color_eyre::eyre::bail!(
                "thread history changed; reload the session before editing this prompt"
            );
        }
        turns.retain(|turn| needed.contains(&turn.id));
        for turn in &mut turns {
            turn.items = items
                .iter()
                .filter(|(turn_id, _)| turn_id == &turn.id)
                .map(|(_, item)| item.clone())
                .collect();
            if !turn.items.is_empty() {
                turn.items_view = TurnItemsView::Summary;
            }
        }
        Ok(turns)
    }
}
