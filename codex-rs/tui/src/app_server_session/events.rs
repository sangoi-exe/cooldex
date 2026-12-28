//! Retains the logical backend that produced a session event before UI dispatch.
//! Backend identity survives reconnects; it is not a transport generation or wire ID.

use crate::backend_id::BackendId;
use codex_app_server_client::AppServerEvent;
use codex_app_server_client::ArchiveOrder;
use codex_app_server_protocol::ServerNotification;
use codex_protocol::ThreadId;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) struct AppServerSessionEvent {
    pub(crate) backend_id: BackendId,
    pub(crate) event: AppServerEvent,
}

pub(crate) struct PickerRestore {
    pub(crate) backend: BackendId,
    pub(crate) thread: ThreadId,
    pub(crate) cut: Option<(Arc<ArchiveOrder>, u64)>,
}

#[derive(Default)]
pub(super) struct Archives {
    pub(super) order: Option<Arc<ArchiveOrder>>,
    pub(super) delivered: u64,
    pub(super) through: HashMap<ThreadId, u64>,
    pub(super) pending: Option<PickerRestore>,
}

impl Archives {
    // Merge-safety anchor: backend identity survives reconnects, but a restore cut belongs to exactly one event stream.
    pub(super) fn attach(&mut self, backend: BackendId, thread: ThreadId) -> bool {
        let Some(restore) = self.pending.take() else {
            return false;
        };
        if (restore.backend, restore.thread) != (backend, thread) {
            return false;
        }
        if let Some((source, cut)) = restore.cut {
            if !self
                .order
                .as_ref()
                .is_some_and(|order| Arc::ptr_eq(order, &source))
            {
                return false;
            }
            if cut > self.delivered {
                self.through.insert(thread, cut);
            }
        }
        true
    }

    pub(super) fn superseded(&mut self, event: &AppServerEvent) -> bool {
        let notification = match event {
            AppServerEvent::Lagged { .. } | AppServerEvent::Disconnected { .. } => {
                self.pending = None;
                self.through.clear();
                return false;
            }
            AppServerEvent::ServerNotification(n) => n.as_ref(),
            AppServerEvent::ServerRequest(_) => return false,
        };
        match notification {
            ServerNotification::ThreadArchived(notice) => {
                self.delivered += 1;
                let skip = ThreadId::from_string(&notice.thread_id)
                    .is_ok_and(|id| self.through.contains_key(&id));
                self.through.retain(|_, cut| *cut > self.delivered);
                skip
            }
            ServerNotification::ThreadDeleted(notice) => {
                if let Ok(id) = ThreadId::from_string(&notice.thread_id) {
                    self.through.remove(&id);
                    self.pending.take_if(|restore| restore.thread == id);
                }
                false
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_app_server_protocol::RequestId;
    use codex_app_server_protocol::ThreadArchivedNotification;

    #[test]
    fn restore_cut_belongs_only_to_the_surviving_ordered_stream() {
        let backend = BackendId::new();
        let thread = ThreadId::new();
        let source = Arc::new(ArchiveOrder::default());
        let mut receipt = source.watch_restore(RequestId::Integer(2));
        source.received_response(&RequestId::Integer(1), 1);
        source.received_response(&RequestId::Integer(2), 2);
        source.received_response(&RequestId::Integer(3), 3);
        let cut = receipt.try_recv().unwrap();
        let restore = || PickerRestore {
            backend,
            thread,
            cut: Some((Arc::clone(&source), cut)),
        };
        let mut archives = Archives {
            order: Some(Arc::default()),
            pending: Some(restore()),
            ..Default::default()
        };
        assert!(!archives.attach(backend, thread));
        archives.order = Some(Arc::clone(&source));
        archives.pending = Some(restore());
        assert!(archives.attach(backend, thread));
        let archive = |id: ThreadId| {
            AppServerEvent::ServerNotification(Box::new(ServerNotification::ThreadArchived(
                ThreadArchivedNotification {
                    thread_id: id.to_string(),
                },
            )))
        };
        assert!(!archives.superseded(&archive(ThreadId::new())));
        assert!(archives.superseded(&archive(thread)));
        assert!(!archives.superseded(&archive(thread)));
        let mut interrupted = Archives {
            order: Some(Arc::clone(&source)),
            pending: Some(restore()),
            ..Default::default()
        };
        assert!(interrupted.attach(backend, thread));
        assert!(!interrupted.superseded(&AppServerEvent::Lagged { skipped: 1 }));
        assert!(!interrupted.superseded(&archive(thread)));
    }
}
