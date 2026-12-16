use std::path::PathBuf;

use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tracing::warn;

use crate::browser::Browser;
use crate::browser::PageEvent;
use crate::browser::SendError;
use crate::protocol::LinkState;
use crate::protocol::PairingPage;

use super::browser_diagnostic;

pub(super) struct BrowserJob {
    pub id: u64,
    pub work: BrowserWork,
}

pub(super) enum BrowserWork {
    Probe,
    Pair,
    Logout,
    Send {
        text: String,
        permit: watch::Receiver<bool>,
    },
}

#[derive(Clone, Copy)]
enum WorkKind {
    Probe,
    Pair,
    Logout,
    Send,
}

impl BrowserWork {
    fn kind(&self) -> WorkKind {
        match self {
            Self::Probe => WorkKind::Probe,
            Self::Pair => WorkKind::Pair,
            Self::Logout => WorkKind::Logout,
            Self::Send { .. } => WorkKind::Send,
        }
    }
}

pub(super) enum BrowserResult {
    Probe(LinkState),
    Pair(anyhow::Result<PairingPage>),
    Logout(anyhow::Result<()>),
    Send(Result<String, SendError>),
}

pub(super) enum BrowserEvent {
    Finished { id: u64, result: BrowserResult },
    Page(PageEvent),
    Exited,
}

fn unavailable(kind: WorkKind, error: anyhow::Error) -> BrowserResult {
    match kind {
        WorkKind::Probe => BrowserResult::Probe(LinkState::Unavailable),
        WorkKind::Pair => BrowserResult::Pair(Err(error)),
        WorkKind::Logout => BrowserResult::Logout(Err(error)),
        WorkKind::Send => BrowserResult::Send(Err(SendError::Failed(error))),
    }
}

async fn fail_unavailable_jobs(
    first: Option<(u64, WorkKind, anyhow::Error)>,
    jobs: &mut mpsc::UnboundedReceiver<BrowserJob>,
    events: &mpsc::UnboundedSender<BrowserEvent>,
    shutdown: &mut oneshot::Receiver<()>,
) {
    if let Some((id, kind, error)) = first {
        let _ = events.send(BrowserEvent::Finished {
            id,
            result: unavailable(kind, error),
        });
    }
    loop {
        tokio::select! {
            _ = &mut *shutdown => return,
            job = jobs.recv() => match job {
                Some(job) => {
                    let _ = events.send(BrowserEvent::Finished {
                        id: job.id,
                        result: unavailable(job.work.kind(), anyhow::anyhow!("WhatsApp browser is unavailable")),
                    });
                }
                None => return,
            },
        }
    }
}

async fn perform(browser: &mut Browser, job: BrowserJob) -> BrowserResult {
    match job.work {
        BrowserWork::Probe => BrowserResult::Probe(browser.link_status().await),
        BrowserWork::Pair => BrowserResult::Pair(browser.pair(job.id).await),
        BrowserWork::Logout => BrowserResult::Logout(browser.logout().await),
        BrowserWork::Send { text, permit } => {
            BrowserResult::Send(browser.send_text(&text, permit).await)
        }
    }
}

pub(super) async fn browser_worker(
    chromium_path: PathBuf,
    profile: PathBuf,
    target: String,
    mut jobs: mpsc::UnboundedReceiver<BrowserJob>,
    events: mpsc::UnboundedSender<BrowserEvent>,
    mut shutdown: oneshot::Receiver<()>,
) {
    let first = tokio::select! {
        _ = &mut shutdown => return,
        job = jobs.recv() => match job {
            Some(job) => job,
            None => return,
        },
    };
    let launched = tokio::select! {
        _ = &mut shutdown => return,
        result = Browser::launch(&chromium_path, &profile, &target) => result,
    };
    let (mut browser, mut incoming) = match launched {
        Ok(browser) => browser,
        Err(error) => {
            warn!(reason = %browser_diagnostic(&error), "WhatsApp browser could not start");
            fail_unavailable_jobs(
                Some((first.id, first.work.kind(), error)),
                &mut jobs,
                &events,
                &mut shutdown,
            )
            .await;
            return;
        }
    };

    let mut first = Some(first);
    let mut browser_lost = false;
    'worker: loop {
        let job = match first.take() {
            Some(job) => job,
            None => tokio::select! {
                _ = &mut shutdown => break,
                event = incoming.recv() => match event {
                    Some(event) => { let _ = events.send(BrowserEvent::Page(event)); continue; }
                    None => { browser_lost = true; break; }
                },
                job = jobs.recv() => match job {
                    Some(job) => job,
                    None => break,
                },
            },
        };
        let kind = job.work.kind();
        let id = job.id;
        let operation = perform(&mut browser, job);
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => break 'worker,
                result = &mut operation => {
                    browser_lost = matches!(&result, BrowserResult::Send(Err(SendError::Interrupted(_))));
                    let _ = events.send(BrowserEvent::Finished { id, result });
                    if browser_lost { break 'worker; }
                    break;
                }
                event = incoming.recv() => match event {
                    Some(event) => { let _ = events.send(BrowserEvent::Page(event)); }
                    None => {
                        browser_lost = true;
                        let _ = events.send(BrowserEvent::Finished {
                            id,
                            result: unavailable(kind, anyhow::anyhow!("Chromium controller stopped during operation")),
                        });
                        break 'worker;
                    }
                },
            }
        }
    }
    if browser_lost {
        let _ = events.send(BrowserEvent::Page(PageEvent::LinkState(
            LinkState::Unavailable,
        )));
    }
    if let Err(error) = browser.close().await {
        warn!(reason = %browser_diagnostic(&error), "WhatsApp browser did not close cleanly");
    }
    if browser_lost {
        fail_unavailable_jobs(None, &mut jobs, &events, &mut shutdown).await;
    } else {
        let _ = events.send(BrowserEvent::Exited);
    }
}
