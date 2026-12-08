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
        retained_turns: &mut [Turn],
        had_older_history: bool,
    ) -> Result<()> {
        let history_window = self.thread_history_window(thread_id);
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
            let is_prompt =
                |item: &&ThreadItem| matches!(item.payload, ThreadItemPayload::UserMessage { .. });
            if !turn
                .items
                .iter()
                .filter(is_prompt)
                .map(ThreadItem::id)
                .eq(surviving.iter().filter(is_prompt).map(ThreadItem::id))
            {
                color_eyre::eyre::bail!("retained prompts no longer match the reverted thread");
            }
            turn.items = surviving;
        }
        // The old opaque cursors address the discarded lineage, even when loaded items survive.
        let (turn_cursor, attachment_item_cursor) = if history_window.is_some() {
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
        let next_item_cursor = attachment_item_cursor.clone().filter(|_| had_older_history);
        let can_page = next_item_cursor.is_some();
        self.history_pagination.insert(
            thread_id,
            ThreadHistoryPagination {
                history_mode: ThreadHistoryMode::Paginated,
                history_window,
                next_item_cursor,
                attachment_item_cursor,
                next_turn_cursor: turn_cursor.filter(|_| can_page),
                rebased_turn_scan: can_page,
                ..ThreadHistoryPagination::default()
            },
        );
        Ok(())
    }

    /// An inclusive tip can overlap the entire retained view, including a fresh full-turn seed. Advertise a page only when its cursor yields an unseen item.
    pub(crate) async fn select_older_page_after_prompt_edit(
        &mut self,
        thread_id: ThreadId,
        retained: &[Turn],
    ) -> Result<()> {
        let state = self.history_pagination.get(&thread_id).ok_or_else(|| {
            color_eyre::eyre::eyre!("the reverted thread has no pagination state")
        })?;
        let Some(mut cursor) = state.next_item_cursor.clone() else {
            return Ok(());
        };
        let window = state.history_window.clone();
        let loaded: HashSet<_> = retained
            .iter()
            .flat_map(|turn| {
                turn.items
                    .iter()
                    .map(move |item| (turn.id.as_str(), item.id()))
            })
            .collect();
        let mut seen_cursors = HashSet::new();
        let next_item_cursor = loop {
            if !seen_cursors.insert(cursor.clone()) {
                color_eyre::eyre::bail!("older history repeated its item cursor");
            }
            let page = self
                .thread_items_page_in_window(
                    thread_id,
                    None,
                    Some(cursor.clone()),
                    HISTORY_ITEM_PAGE_LIMIT,
                    window.clone(),
                )
                .await?;
            if page
                .data
                .iter()
                .any(|entry| !loaded.contains(&(entry.turn_id.as_str(), entry.item.id())))
            {
                break Some(cursor);
            }
            let Some(next) = page.next_cursor else {
                break None;
            };
            cursor = next;
        };
        let state = self
            .history_pagination
            .get_mut(&thread_id)
            .expect("listing thread items does not replace the pagination state");
        if next_item_cursor.is_none() {
            state.next_turn_cursor = None;
            state.rebased_turn_scan = false;
        }
        state.next_item_cursor = next_item_cursor;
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
