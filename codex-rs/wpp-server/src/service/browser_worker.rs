use std::path::PathBuf;

use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tracing::warn;

use crate::browser::Browser;
use crate::browser::IncomingQuote;
use crate::browser::PageEvent;
use crate::browser::ProfileInUse;
use crate::browser::SendError;
use crate::protocol::LinkState;
use crate::protocol::PairingPage;

use super::browser_diagnostic;

pub(super) struct BrowserJob {
    pub id: u64,
    pub work: BrowserWork,
}

pub(super) enum BrowserWork {
    Download {
        quote: IncomingQuote,
    },
    Restart {
        expected: LinkState,
    },
    Probe,
    Pair,
    Logout,
    Send {
        text: String,
        permit: watch::Receiver<bool>,
    },
}

pub(super) enum BrowserResult {
    Download(anyhow::Result<crate::protocol::Attachment>),
    Restart(anyhow::Result<LinkState>),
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

fn unavailable(work: &BrowserWork, state: LinkState, error: anyhow::Error) -> BrowserResult {
    match work {
        BrowserWork::Probe => BrowserResult::Probe(state),
        BrowserWork::Pair => BrowserResult::Pair(Err(error)),
        BrowserWork::Logout => BrowserResult::Logout(Err(error)),
        BrowserWork::Send { .. } => BrowserResult::Send(Err(SendError::Failed(error))),
        BrowserWork::Download { .. } => BrowserResult::Download(Err(error)),
        BrowserWork::Restart { .. } => BrowserResult::Restart(Err(error)),
    }
}

struct Worker {
    chromium_path: PathBuf,
    profile: PathBuf,
    target: String,
    events: mpsc::UnboundedSender<BrowserEvent>,
    active: Option<(Browser, mpsc::UnboundedReceiver<PageEvent>)>,
    stopped: LinkState,
}

impl Worker {
    fn publish(&self, link: LinkState) {
        let _ = self
            .events
            .send(BrowserEvent::Page(PageEvent::LinkState(link)));
    }

    async fn launch(&mut self) {
        match Browser::launch(&self.chromium_path, &self.profile, &self.target).await {
            Ok(active) => self.active = Some(active),
            Err(error) => {
                warn!(reason = %browser_diagnostic(&error), "WhatsApp browser could not start");
                self.stopped = if error.is::<ProfileInUse>() {
                    LinkState::ProfileInUse
                } else {
                    LinkState::BrowserMissing
                };
                self.publish(self.stopped);
            }
        }
    }

    async fn close(&mut self) -> anyhow::Result<()> {
        if let Some((browser, incoming)) = self.active.take() {
            drop(incoming);
            if let Err(error) = browser.close().await {
                warn!(reason = %browser_diagnostic(&error), "WhatsApp browser did not close cleanly");
                self.stopped = LinkState::Unavailable;
                self.publish(self.stopped);
                return Err(error);
            }
        }
        Ok(())
    }

    async fn lost(&mut self) {
        if self.close().await.is_ok() {
            self.stopped = Browser::missing_status(&self.profile);
            self.publish(self.stopped);
        }
    }

    async fn restart(&mut self, expected: LinkState) -> anyhow::Result<LinkState> {
        let confirmed = match (&mut self.active, expected) {
            (Some((browser, _)), LinkState::PageUnresponsive) => {
                browser.confirm_unresponsive().await
            }
            (None, LinkState::BrowserMissing) if self.stopped == expected => {
                self.stopped = Browser::missing_status(&self.profile);
                if self.stopped != expected {
                    self.publish(self.stopped);
                }
                self.stopped == expected
            }
            _ => false,
        };
        anyhow::ensure!(
            confirmed,
            "WhatsApp browser recovery is no longer applicable"
        );
        self.close().await?;
        self.publish(LinkState::Checking);
        self.launch().await;
        let Some((browser, incoming)) = &mut self.active else {
            return Ok(self.stopped);
        };
        let observed = browser.link_status().await;
        if incoming.is_closed() {
            self.lost().await;
            return Ok(self.stopped);
        }
        Ok(observed)
    }

    async fn next_page(&mut self) -> Option<PageEvent> {
        match &mut self.active {
            Some((_, incoming)) => incoming.recv().await,
            None => std::future::pending().await,
        }
    }

    async fn run(&mut self, jobs: &mut mpsc::UnboundedReceiver<BrowserJob>) {
        loop {
            let job = tokio::select! {
                event = self.next_page() => {
                    if let Some(event) = event {
                        let _ = self.events.send(BrowserEvent::Page(event));
                    } else {
                        self.lost().await;
                    }
                    continue;
                }
                job = jobs.recv() => match job {
                    Some(job) => job,
                    None => return,
                },
            };
            let id = job.id;
            if let BrowserWork::Restart { expected } = job.work {
                let result = BrowserResult::Restart(self.restart(expected).await);
                let _ = self.events.send(BrowserEvent::Finished { id, result });
                continue;
            }
            if self.active.is_none() {
                if self.stopped == LinkState::Checking {
                    self.launch().await;
                } else if matches!(job.work, BrowserWork::Probe)
                    && self.stopped != LinkState::Unavailable
                {
                    self.stopped = Browser::missing_status(&self.profile);
                }
            }
            let Some((browser, incoming)) = &mut self.active else {
                let result = unavailable(
                    &job.work,
                    self.stopped,
                    anyhow::anyhow!("WhatsApp browser is unavailable"),
                );
                let _ = self.events.send(BrowserEvent::Finished { id, result });
                continue;
            };
            let lost = {
                let operation = perform(browser, &job);
                tokio::pin!(operation);
                loop {
                    tokio::select! {
                        biased;
                        result = &mut operation => {
                            let lost = matches!(&result, BrowserResult::Send(Err(SendError::Interrupted(_))));
                            let _ = self.events.send(BrowserEvent::Finished { id, result });
                            break lost;
                        }
                        event = incoming.recv() => match event {
                            Some(event) => { let _ = self.events.send(BrowserEvent::Page(event)); }
                            None => {
                                let error = anyhow::anyhow!("Chromium controller stopped during operation");
                                let result = if matches!(job.work, BrowserWork::Send { .. }) {
                                    BrowserResult::Send(Err(SendError::Interrupted(error)))
                                } else {
                                    unavailable(&job.work, LinkState::Unavailable, error)
                                };
                                let _ = self.events.send(BrowserEvent::Finished { id, result });
                                break true;
                            }
                        },
                    }
                }
            };
            if lost {
                self.lost().await;
            }
        }
    }
}

async fn perform(browser: &mut Browser, job: &BrowserJob) -> BrowserResult {
    match &job.work {
        BrowserWork::Probe => BrowserResult::Probe(browser.link_status().await),
        BrowserWork::Pair => BrowserResult::Pair(browser.pair(job.id).await),
        BrowserWork::Logout => BrowserResult::Logout(browser.logout().await),
        BrowserWork::Send { text, permit } => {
            BrowserResult::Send(browser.send_text(text, permit.clone()).await)
        }
        BrowserWork::Download { quote } => BrowserResult::Download(browser.download(quote).await),
        BrowserWork::Restart { .. } => unreachable!("restart is handled by the worker"),
    }
}

pub(super) async fn browser_worker(
    chromium_path: PathBuf,
    profile: PathBuf,
    target: String,
    mut jobs: mpsc::UnboundedReceiver<BrowserJob>,
    events: mpsc::UnboundedSender<BrowserEvent>,
    shutdown: oneshot::Receiver<()>,
) {
    let mut worker = Worker {
        chromium_path,
        profile,
        target,
        events,
        active: None,
        stopped: LinkState::Checking,
    };
    tokio::select! {
        _ = shutdown => {}
        _ = worker.run(&mut jobs) => {}
    }
    let _ = worker.close().await;
    let _ = worker.events.send(BrowserEvent::Exited);
}

#[cfg(test)]
#[path = "browser_worker_tests.rs"]
mod tests;
