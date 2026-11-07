use super::*;
use codex_app_server_protocol::ThreadHistoryWindow;
use std::future::Future;

pub(in crate::request_processors) async fn paginated_turns_page(
    store: &dyn ThreadStore,
    thread_id: ThreadId,
    cursor: Option<String>,
    limit: Option<u32>,
    sort_direction: Option<SortDirection>,
    items_view: Option<TurnItemsView>,
    window: Option<&ThreadHistoryWindow>,
) -> Result<ThreadTurnsListResponse, JSONRPCErrorError> {
    let items_view = items_view.unwrap_or(TurnItemsView::Summary);
    let sort_direction = match sort_direction.unwrap_or(SortDirection::Desc) {
        SortDirection::Asc => StoreSortDirection::Asc,
        SortDirection::Desc => StoreSortDirection::Desc,
    };
    let stored_items_view = match items_view {
        TurnItemsView::NotLoaded => StoredTurnItemsView::NotLoaded,
        TurnItemsView::Summary => StoredTurnItemsView::Summary,
        TurnItemsView::Full => StoredTurnItemsView::NotLoaded,
    };
    let page = store
        .list_turns(StoreListTurnsParams {
            history_window: window.cloned(),
            thread_id,
            include_archived: true,
            cursor,
            page_size: thread_turns_page_size(limit),
            sort_direction,
            items_view: stored_items_view,
        })
        .await
        .map_err(|err| match err {
            ThreadStoreError::InvalidRequest { message } => invalid_request(message),
            ThreadStoreError::Unsupported { operation } => {
                unsupported_thread_store_operation(operation)
            }
            ThreadStoreError::ThreadNotFound { thread_id } => {
                invalid_request(format!("no rollout found for thread id {thread_id}"))
            }
            err => internal_error(format!("failed to list thread history: {err}")),
        })?;
    let mut turns = Vec::with_capacity(page.turns.len());
    for turn in page.turns {
        let mut turn = stored_turn_to_api_turn(turn, items_view)?;
        if matches!(items_view, TurnItemsView::Full) {
            turn.items = paginated_turn_full_items(store, thread_id, &turn.id, window).await?;
        }
        turns.push(turn);
    }
    Ok(ThreadTurnsListResponse {
        data: turns,
        next_cursor: page.next_cursor,
        backwards_cursor: page.backwards_cursor,
    })
}

async fn paginated_turn_full_items(
    store: &dyn ThreadStore,
    thread_id: ThreadId,
    turn_id: &str,
    window: Option<&ThreadHistoryWindow>,
) -> Result<Vec<ThreadItem>, JSONRPCErrorError> {
    let mut cursor = None;
    let mut items = Vec::new();
    loop {
        let page = store
            .list_items(StoreListItemsParams {
                history_window: window.cloned(),
                item_ids: None,
                thread_id,
                turn_id: Some(turn_id.to_string()),
                include_archived: true,
                position: cursor.clone().map(StoreListItemsPosition::Cursor),
                page_size: THREAD_ITEMS_MAX_LIMIT,
                sort_direction: StoreSortDirection::Asc,
                sort_key: StoreItemSortKey::CreatedAtOrdinal,
                after_updated_at_ordinal: None,
            })
            .await
            .map_err(paginated_history_list_error)?;
        for item in &page.items {
            items.push(stored_thread_item_to_api_item(item)?);
        }
        let Some(next_cursor) = page.next_cursor else {
            return Ok(items);
        };
        if cursor.as_ref() == Some(&next_cursor) {
            return Err(internal_error(format!(
                "failed to load full turn items for {turn_id}: thread store returned a repeated cursor"
            )));
        }
        cursor = Some(next_cursor);
    }
}

pub(in crate::request_processors) async fn paginated_full_turns(
    store: &dyn ThreadStore,
    thread_id: ThreadId,
    window: Option<&ThreadHistoryWindow>,
) -> Result<Vec<Turn>, JSONRPCErrorError> {
    collect_full_turns(thread_id, |cursor| {
        paginated_turns_page(
            store,
            thread_id,
            cursor,
            Some(THREAD_TURNS_MAX_LIMIT as u32),
            Some(SortDirection::Asc),
            Some(TurnItemsView::Full),
            window,
        )
    })
    .await
}

pub(super) async fn collect_full_turns<F, Fut>(
    thread_id: ThreadId,
    mut fetch_page: F,
) -> Result<Vec<Turn>, JSONRPCErrorError>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<ThreadTurnsListResponse, JSONRPCErrorError>>,
{
    let mut cursor = None;
    let mut turns = Vec::new();
    loop {
        let page = fetch_page(cursor.clone()).await?;
        turns.extend(page.data);
        let Some(next_cursor) = page.next_cursor else {
            return Ok(turns);
        };
        if cursor.as_ref() == Some(&next_cursor) {
            return Err(internal_error(format!(
                "failed to load full thread turns for {thread_id}: thread store returned a repeated cursor"
            )));
        }
        cursor = Some(next_cursor);
    }
}

pub(in crate::request_processors) async fn paginated_initial_page(
    store: &dyn ThreadStore,
    thread_id: ThreadId,
    params: &ThreadResumeInitialTurnsPageParams,
    window: Option<&ThreadHistoryWindow>,
) -> Result<codex_app_server_protocol::TurnsPage, JSONRPCErrorError> {
    paginated_turns_page(
        store,
        thread_id,
        None,
        params.limit,
        params.sort_direction,
        params.items_view,
        window,
    )
    .await
    .map(Into::into)
}

pub(in crate::request_processors) async fn paginated_initial_page_with_active_slot(
    store: &dyn ThreadStore,
    thread_id: ThreadId,
    params: &ThreadResumeInitialTurnsPageParams,
    window: Option<&ThreadHistoryWindow>,
) -> Result<codex_app_server_protocol::TurnsPage, JSONRPCErrorError> {
    let page_size = thread_turns_page_size(params.limit);
    if page_size == 1 {
        let mut page = paginated_initial_page(store, thread_id, params, window).await?;
        page.next_cursor = page.backwards_cursor.clone();
        page.data.clear();
        return Ok(page);
    }
    let mut params = params.clone();
    params.limit = Some((page_size - 1) as u32);
    paginated_initial_page(store, thread_id, &params, window).await
}

pub(in crate::request_processors) async fn paginated_backwards_cursors(
    store: &dyn ThreadStore,
    thread_id: ThreadId,
    window: Option<&ThreadHistoryWindow>,
) -> Result<(Option<String>, Option<String>), JSONRPCErrorError> {
    let turns_page = store
        .list_turns(StoreListTurnsParams {
            history_window: window.cloned(),
            thread_id,
            include_archived: true,
            cursor: None,
            page_size: 1,
            sort_direction: StoreSortDirection::Desc,
            items_view: StoredTurnItemsView::NotLoaded,
        })
        .await
        .map_err(paginated_history_list_error)?;
    let items_page = store
        .list_items(StoreListItemsParams {
            history_window: window.cloned(),
            item_ids: None,
            thread_id,
            turn_id: None,
            include_archived: true,
            position: None,
            page_size: 1,
            sort_direction: StoreSortDirection::Desc,
            sort_key: StoreItemSortKey::CreatedAtOrdinal,
            after_updated_at_ordinal: None,
        })
        .await
        .map_err(paginated_history_list_error)?;
    Ok((turns_page.backwards_cursor, items_page.backwards_cursor))
}
