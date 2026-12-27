//! Session-local history of visible conversations, not snapshots of their contents.

use super::backend_sessions::BackendSessions;
use super::*;
use crate::activation_key_guard::ActivationKeyGuard;
use crate::backend_id::BackendId;

const MAX_VISITS: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Destination {
    backend: BackendId,
    root: ThreadId,
    focused: ThreadId,
}

struct Visit {
    destination: Destination,
    retired: bool,
}

pub(super) struct DeferredRestore {
    pub(super) target: (BackendId, ThreadId),
    pub(super) awaiting_unarchive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Back,
    Forward,
}

#[derive(Default)]
pub(super) struct Navigation {
    visits: Vec<Visit>,
    cursor: usize,
    detached: bool,
    pub(super) pending: Option<Direction>,
    opening: Option<Destination>,
    activation: Option<ActivationKeyGuard>,
    pub(super) deferred_restore: Option<DeferredRestore>,
    awaiting_unarchive: std::collections::VecDeque<(BackendId, ThreadId)>,
}

impl Navigation {
    // Merge-safety anchor: only a locally restored and reattached thread supersedes an archive. The ordered unarchive broadcast closes that window even after focus moves.
    pub(super) fn note_restored_attachment(&mut self, backend: BackendId, id: ThreadId) {
        if self.awaiting_unarchive.len() == MAX_VISITS {
            self.awaiting_unarchive.pop_front();
        }
        self.awaiting_unarchive.push_back((backend, id));
    }

    fn reset_restores(&mut self, backend: BackendId) {
        self.awaiting_unarchive
            .retain(|(owner, _)| *owner != backend);
        if let Some(restore) = &mut self.deferred_restore
            && restore.target.0 == backend
        {
            restore.awaiting_unarchive = false;
        }
    }

    pub(super) fn superseded_archive(
        &mut self,
        backend: BackendId,
        event: &codex_app_server_client::AppServerEvent,
    ) -> bool {
        use codex_app_server_client::AppServerEvent;
        let notification = match event {
            AppServerEvent::ServerNotification(notification) => notification.as_ref(),
            AppServerEvent::Lagged { .. } | AppServerEvent::Disconnected { .. } => {
                self.reset_restores(backend);
                return false;
            }
            AppServerEvent::ServerRequest(_) => return false,
        };
        let id = match notification {
            ServerNotification::ThreadArchived(event) => &event.thread_id,
            ServerNotification::ThreadUnarchived(event) => &event.thread_id,
            ServerNotification::ThreadDeleted(event) => &event.thread_id,
            _ => return false,
        };
        let Ok(id) = ThreadId::from_string(id) else {
            return false;
        };
        let key = (backend, id);
        if matches!(notification, ServerNotification::ThreadArchived(_)) {
            return self.awaiting_unarchive.contains(&key);
        }
        if matches!(notification, ServerNotification::ThreadDeleted(_)) {
            self.awaiting_unarchive.retain(|pending| *pending != key);
        } else if let Some(index) = self
            .awaiting_unarchive
            .iter()
            .position(|pending| *pending == key)
        {
            self.awaiting_unarchive.remove(index);
            return false;
        }
        if let Some(restore) = &mut self.deferred_restore
            && restore.target == key
        {
            restore.awaiting_unarchive = false;
        }
        false
    }

    // A replay can replace the entire widget before the chord suffix is released.
    pub(super) fn consume_activation(&mut self, key: KeyEvent) -> bool {
        self.activation
            .as_mut()
            .is_some_and(|guard| guard.consume(KeyBinding::from_event(key), key.kind))
    }

    fn visit(&mut self, destination: Destination) {
        let detached = std::mem::take(&mut self.detached);
        if let Some(current) = self.visits.get_mut(self.cursor)
            && current.destination == destination
        {
            // Merge-safety anchor: a redraw cannot revive a removed conversation. A fresh attachment after departure replaces only this retired slot.
            if detached && current.retired {
                current.retired = false;
                self.visits.truncate(self.cursor + 1);
            }
            return;
        }
        self.visits.truncate(self.cursor + 1);
        if self.visits.len() == MAX_VISITS {
            self.visits.remove(0);
        }
        self.cursor = self.visits.len();
        self.visits.push(Visit {
            destination,
            retired: false,
        });
    }

    // Merge-safety anchor: discovery can clear the dashboard's removal cache before Back.
    // Keep the cursor's slot until departure; deleting it now would select its successor.
    pub(super) fn retire(&mut self, backend: BackendId, thread_id: ThreadId) {
        for visit in &mut self.visits {
            let target = visit.destination;
            if target.backend == backend
                && (target.root == thread_id || target.focused == thread_id)
            {
                visit.retired = true;
            }
        }
    }

    fn next(&mut self, direction: Direction) -> Option<(usize, Destination)> {
        loop {
            let index = match direction {
                Direction::Back => self.cursor.checked_sub(1)?,
                Direction::Forward => self.cursor + 1,
            };
            let visit = self.visits.get(index)?;
            if !visit.retired {
                return Some((index, visit.destination));
            }
            self.forget(index);
        }
    }

    fn arrive(&mut self, index: usize, reached: Destination) {
        if self.visits[index].destination == reached {
            self.cursor = index;
            return;
        }
        // A child attachment can fail after changing roots. Insert the visible
        // parent between origin and target so another press can retry the child.
        self.cursor = index.max(self.cursor);
        self.visits.insert(
            self.cursor,
            Visit {
                destination: reached,
                retired: false,
            },
        );
        if self.visits.len() > MAX_VISITS {
            if self.cursor < MAX_VISITS / 2 {
                self.visits.pop();
            } else {
                self.forget(0);
            }
        }
    }

    fn forget(&mut self, index: usize) {
        self.visits.remove(index);
        if index < self.cursor {
            self.cursor -= 1;
        }
    }

    pub(super) fn reopening_root(&self, id: ThreadId) -> bool {
        self.opening.is_some_and(|target| target.root == id)
    }

    pub(super) fn intermediate_parent(&self, id: ThreadId) -> bool {
        self.opening
            .is_some_and(|target| target.root == id && target.focused != id)
    }
}

impl App {
    // Merge-safety anchor: inline visits use the backend loop's owner and the actual primary and focused threads, never a screen or dock.
    fn displayed_conversation(&self, backend: BackendId) -> Option<Destination> {
        Some(Destination {
            backend,
            root: self.primary_thread_id?,
            focused: self.current_displayed_thread_id()?,
        })
    }

    pub(super) fn record_conversation(&mut self, backend: BackendId) {
        if self.reconnect.offline {
            self.navigation.reset_restores(backend);
            // Reconnect replaces the foreground event queue, including any deferred resume.
            self.navigation.deferred_restore = None;
        }
        if let Some(destination) = self.displayed_conversation(backend) {
            self.navigation.visit(destination);
        } else if self.primary_thread_id.is_none() {
            self.navigation.detached = true;
        }
    }

    pub(super) fn request_view_navigation(
        &mut self,
        key: KeyEvent,
        activation: Option<KeyBinding>,
    ) -> bool {
        let direction = if self.keymap.app.back.is_pressed(key) {
            Direction::Back
        } else if self.keymap.app.forward.is_pressed(key) {
            Direction::Forward
        } else {
            return false;
        };
        if !self.active_keymap_contexts().allows_view_navigation() {
            return false;
        }
        if key.kind == KeyEventKind::Press {
            self.navigation.activation = Some(ActivationKeyGuard::new_at(
                activation.unwrap_or_else(|| KeyBinding::from_event(key)),
                std::time::Instant::now(),
                /*reported_repeats_only*/ true,
            ));
            self.navigation.pending = Some(direction);
        }
        true
    }

    // Embedded input can run ahead of foreground actions that still belong to this widget.
    pub(super) fn take_ready_navigation(
        &mut self,
        events: &tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
        waiting_for_initial_session_configured: bool,
    ) -> Option<Direction> {
        self.navigation.pending?;
        if waiting_for_initial_session_configured
            || self.pending_startup_thread_start
            || !self.active_keymap_contexts().allows_view_navigation()
        {
            self.navigation.pending = None;
            return None;
        }
        // Let the normal active-event dispatcher handle completions and side failover.
        // A completion can enqueue an unaddressed submission for the outgoing widget.
        if !events.is_empty()
            || self
                .active_thread_rx
                .as_ref()
                .is_some_and(|rx| !rx.is_empty())
        {
            return None;
        }
        self.navigation.pending.take()
    }

    pub(super) async fn navigate_views(
        &mut self,
        tui: &mut tui::Tui,
        backends: &mut BackendSessions,
        direction: Direction,
    ) -> Result<AppRunControl> {
        let Some(current) = self.displayed_conversation(backends.displayed_owner()) else {
            return Ok(AppRunControl::Continue);
        };
        while let Some((index, target)) = self.navigation.next(direction) {
            if current == target || self.abandoned_side_threads.contains(&target.focused) {
                self.navigation.forget(index);
                continue;
            }
            self.navigation.opening = Some(target);
            let result = Box::pin(self.revisit_conversation(tui, backends, current, target)).await;
            self.navigation.opening = None;
            if let exit @ AppRunControl::Exit(_) = result? {
                return Ok(exit);
            }
            if let Some(reached) = self.displayed_conversation(backends.displayed_owner())
                && reached != current
            {
                self.navigation.arrive(index, reached);
            }
            tui.frame_requester().schedule_frame();
            break;
        }
        Ok(AppRunControl::Continue)
    }

    async fn revisit_conversation(
        &mut self,
        tui: &mut tui::Tui,
        backends: &mut BackendSessions,
        current: Destination,
        target: Destination,
    ) -> Result<AppRunControl> {
        let Some(slot) = backends.listening_slot(target.backend) else {
            return Ok(AppRunControl::Continue);
        };
        self.startup_protected_input_boundary = true;
        let leaving_side = self.active_side_parent_thread_id().is_some();
        let server = backends.session_at_mut(slot);
        let control = if current.backend != target.backend {
            // The startup picker maps even transient read errors to a missing target.
            let thread = match server
                .thread_read(target.root, /*include_turns*/ false)
                .await
            {
                Ok(thread) => thread,
                Err(error) => {
                    self.add_agents_overview_error(format!("Could not open conversation: {error}"));
                    return Ok(AppRunControl::Continue);
                }
            };
            let Some(session) =
                crate::session_target_from_app_server_thread(target.backend, thread)
                    .filter(|session| session.thread_id == target.root)
            else {
                return Ok(AppRunControl::Continue);
            };
            self.resume_backend_session(tui, backends, session).await?
        } else if current.root != target.root {
            Box::pin(self.select_agents_overview_thread(tui, server, target.root))
                .await?
                .0
        } else {
            AppRunControl::Continue
        };
        if !matches!(control, AppRunControl::Continue)
            || backends.displayed_owner() != target.backend
            || self.primary_thread_id != Some(target.root)
        {
            return Ok(control);
        }
        if self.current_displayed_thread_id() != Some(target.focused)
            && !self.chat_widget.has_misalignment_policy_violation()
        {
            Box::pin(self.select_agent_thread(tui, backends.session_at_mut(slot), target.focused))
                .await?;
        }
        if leaving_side && self.active_side_parent_thread_id().is_none() {
            self.surface_pending_inactive_thread_interactive_requests()
                .await?;
        }
        Ok(AppRunControl::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_app_server_client::AppServerEvent;
    use codex_app_server_protocol::ThreadArchivedNotification;
    use codex_app_server_protocol::ThreadUnarchivedNotification;
    use pretty_assertions::assert_eq;

    #[test]
    fn restore_evidence_expires_on_its_own_backend_and_not_on_another() {
        let mut history = Navigation::default();
        let owner = BackendId::new();
        let parked = BackendId::new();
        let id = ThreadId::new();
        let archived = AppServerEvent::ServerNotification(Box::new(
            ServerNotification::ThreadArchived(ThreadArchivedNotification {
                thread_id: id.to_string(),
            }),
        ));
        let restored = AppServerEvent::ServerNotification(Box::new(
            ServerNotification::ThreadUnarchived(ThreadUnarchivedNotification {
                thread_id: id.to_string(),
            }),
        ));
        history.note_restored_attachment(owner, id);
        history.deferred_restore = Some(DeferredRestore {
            target: (parked, id),
            awaiting_unarchive: true,
        });
        assert!(!history.superseded_archive(parked, &archived));
        assert!(!history.superseded_archive(parked, &restored));
        assert!(!history.deferred_restore.take().unwrap().awaiting_unarchive);
        assert!(history.superseded_archive(owner, &archived));
        history.superseded_archive(owner, &AppServerEvent::Lagged { skipped: 1 });
        assert!(!history.superseded_archive(owner, &archived));
    }

    #[test]
    fn history_bounds_visits_and_branches_only_on_a_new_arrival() {
        let mut history = Navigation::default();
        let backend = BackendId::new();
        let root = ThreadId::new();
        let visits: Vec<_> = (0..101)
            .map(|_| Destination {
                backend,
                root,
                focused: ThreadId::new(),
            })
            .collect();
        for &visit in &visits {
            history.visit(visit);
        }
        assert!(
            history
                .visits
                .iter()
                .map(|visit| visit.destination)
                .eq(visits[1..].iter().copied())
        );
        history.arrive(98, visits[99]);
        history.visit(visits[99]);
        assert_eq!(history.next(Direction::Forward), Some((99, visits[100])));
        let standalone = Destination {
            root: visits[99].focused,
            ..visits[99]
        };
        history.visit(standalone);
        assert_eq!(history.next(Direction::Forward), None);
        assert_eq!(history.next(Direction::Back), Some((98, visits[99])));
        history.visit(Destination {
            backend: BackendId::new(),
            ..standalone
        });
        assert_eq!(history.next(Direction::Back), Some((98, standalone)));
    }

    #[test]
    fn retired_visits_do_not_claim_the_cursor_or_another_backend() {
        let mut history = Navigation::default();
        let id = ThreadId::new();
        let root = Destination {
            backend: BackendId::new(),
            root: id,
            focused: id,
        };
        let other = Destination {
            backend: BackendId::new(),
            ..root
        };
        let child = Destination {
            focused: ThreadId::new(),
            ..root
        };
        let standalone = Destination {
            root: child.focused,
            ..child
        };
        for destination in [other, root, child, root, standalone] {
            history.visit(destination);
        }
        history.arrive(2, child);
        history.retire(root.backend, id);
        history.visit(child);
        assert!(history.visits[2].retired);
        assert_eq!(history.next(Direction::Forward), Some((3, standalone)));
        // A new arrival replaces the old forward branch, even after the current visit was retired.
        let fresh = Destination {
            focused: ThreadId::new(),
            ..other
        };
        history.visit(fresh);
        assert_eq!(history.next(Direction::Forward), None);
        assert_eq!(history.next(Direction::Back), Some((0, other)));
        history.arrive(0, other);
        history.retire(fresh.backend, fresh.focused);
        assert_eq!(history.next(Direction::Forward), None);
    }

    #[test]
    fn partial_parent_arrival_keeps_the_child_and_origin_reachable() {
        let mut history = Navigation::default();
        let root = ThreadId::new();
        let parent = Destination {
            backend: BackendId::new(),
            root,
            focused: root,
        };
        let child = Destination {
            focused: ThreadId::new(),
            ..parent
        };
        let other = ThreadId::new();
        let origin = Destination {
            root: other,
            focused: other,
            ..parent
        };
        history.visit(child);
        history.visit(origin);
        history.arrive(0, parent);
        assert_eq!(history.next(Direction::Back), Some((0, child)));
        assert_eq!(history.next(Direction::Forward), Some((2, origin)));
    }
}
