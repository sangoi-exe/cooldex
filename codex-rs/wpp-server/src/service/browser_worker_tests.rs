use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use anyhow::Context;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::BrowserEvent;
use super::BrowserJob;
use super::BrowserResult;
use super::BrowserWork;
use super::LinkState;
use super::PageEvent;
use super::browser_worker;

async fn next(events: &mut mpsc::UnboundedReceiver<BrowserEvent>) -> anyhow::Result<BrowserEvent> {
    timeout(Duration::from_secs(15), events.recv())
        .await?
        .context("worker exited")
}

#[tokio::test]
async fn recovery_rechecks_the_other_lane_before_launch() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let lock = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(home.path().join("chromium.lock"))?;
    lock.try_lock()?;
    let (jobs, work) = mpsc::unbounded_channel();
    let (notices, mut events) = mpsc::unbounded_channel();
    let (shutdown, stop) = oneshot::channel();
    let worker = tokio::spawn(browser_worker(
        home.path().join("missing-chromium"),
        home.path().join("chromium"),
        "15551234567".into(),
        work,
        notices,
        stop,
    ));
    jobs.send(BrowserJob {
        id: 1,
        work: BrowserWork::Probe,
    })?;
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Page(PageEvent::LinkState(LinkState::ProfileInUse))
    ));
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Finished {
            id: 1,
            result: BrowserResult::Probe(LinkState::ProfileInUse)
        }
    ));
    lock.unlock()?;
    jobs.send(BrowserJob {
        id: 2,
        work: BrowserWork::Probe,
    })?;
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Finished {
            id: 2,
            result: BrowserResult::Probe(LinkState::BrowserMissing)
        }
    ));
    lock.try_lock()?;
    jobs.send(BrowserJob {
        id: 3,
        work: BrowserWork::Restart {
            expected: LinkState::BrowserMissing,
        },
    })?;
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Page(PageEvent::LinkState(LinkState::ProfileInUse))
    ));
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Finished {
            id: 3,
            result: BrowserResult::Restart(Err(_))
        }
    ));
    let _ = shutdown.send(());
    timeout(Duration::from_secs(5), worker).await??;
    Ok(())
}

#[tokio::test]
async fn sustained_timeout_rechecks_the_live_page_before_replacement() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let executable = home.path().join("fake-chromium");
    fs::write(
        &executable,
        r#"#!/usr/bin/env python3
import json, os, pathlib
home = pathlib.Path(__file__).parent
launches = home / 'launches'
replacement = launches.exists()
with launches.open('a') as log:
    print('start', file=log)
pending = b''
while chunk := os.read(3, 65536):
    pending += chunk
    while b'\0' in pending:
        frame, pending = pending.split(b'\0', 1)
        command = json.loads(frame)
        method = command['method']
        if method == 'Target.createTarget':
            result = {'targetId': 'owned-page'}
        elif method == 'Target.attachToTarget':
            result = {'sessionId': 'owned-session'}
        elif method == 'Runtime.evaluate':
            assert '.poll()' in command['params']['expression']
            if not replacement:
                if not (home / 'recover-once').exists():
                    continue
                (home / 'recover-once').unlink()
            result = {'result': {'value': {'state': 'linked', 'synced': True}}}
        elif method == 'Browser.close':
            raise SystemExit(0)
        else:
            raise AssertionError(method)
        os.write(4, json.dumps({'id':command['id'], 'result':result}).encode() + b'\0')
"#,
    )?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
    let (jobs, work) = mpsc::unbounded_channel();
    let (notices, mut events) = mpsc::unbounded_channel();
    let (shutdown, stop) = oneshot::channel();
    let worker = tokio::spawn(browser_worker(
        executable,
        home.path().join("chromium"),
        "15551234567".into(),
        work,
        notices,
        stop,
    ));
    let restart = |id| BrowserJob {
        id,
        work: BrowserWork::Restart {
            expected: LinkState::PageUnresponsive,
        },
    };
    jobs.send(BrowserJob {
        id: 1,
        work: BrowserWork::Probe,
    })?;
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Finished {
            id: 1,
            result: BrowserResult::Probe(LinkState::Checking)
        }
    ));
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Page(PageEvent::LinkState(LinkState::PageUnresponsive))
    ));

    fs::write(home.path().join("recover-once"), "")?;
    jobs.send(restart(2))?;
    let mut refused = false;
    let mut linked = false;
    while !refused || !linked {
        match next(&mut events).await? {
            BrowserEvent::Finished {
                id: 2,
                result: BrowserResult::Restart(Err(_)),
            } => refused = true,
            BrowserEvent::Page(PageEvent::LinkState(LinkState::Linked)) => linked = true,
            _ => anyhow::bail!("the recovered browser was replaced"),
        }
    }
    assert_eq!(fs::read_to_string(home.path().join("launches"))?, "start\n");
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Page(PageEvent::LinkState(LinkState::Checking))
    ));
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Page(PageEvent::LinkState(LinkState::PageUnresponsive))
    ));
    jobs.send(restart(3))?;
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Page(PageEvent::LinkState(LinkState::Checking))
    ));
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Finished {
            id: 3,
            result: BrowserResult::Restart(Ok(LinkState::Linked))
        }
    ));
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Page(PageEvent::LinkState(LinkState::Linked))
    ));
    jobs.send(restart(4))?;
    assert!(matches!(
        next(&mut events).await?,
        BrowserEvent::Finished {
            id: 4,
            result: BrowserResult::Restart(Err(_))
        }
    ));
    assert_eq!(
        fs::read_to_string(home.path().join("launches"))?,
        "start\nstart\n"
    );
    let _ = shutdown.send(());
    timeout(Duration::from_secs(5), worker).await??;
    Ok(())
}
