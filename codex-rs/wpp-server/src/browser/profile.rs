//! Both package lanes share this profile, but not their service startup locks.

use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::Context;
use anyhow::ensure;

use crate::client::effective_uid;

#[derive(Debug)]
pub(crate) struct ProfileInUse;

impl std::fmt::Display for ProfileInUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("exclusive access to the WhatsApp Chromium profile could not be established")
    }
}

pub(super) fn acquire(profile: &Path) -> anyhow::Result<File> {
    let owner = profile.parent().context("missing WhatsApp profile owner")?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(owner.join("chromium.lock"))?;
    let metadata = lock.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == effective_uid() && metadata.mode() & 0o777 == 0o600,
        "invalid WhatsApp Chromium lock"
    );
    lock.try_lock()?;
    check_singleton(profile, None)?;
    Ok(lock)
}

// Never start Chromium against another live singleton: it can contact or terminate that owner.
pub(super) fn check_singleton(profile: &Path, owned_pid: Option<u32>) -> anyhow::Result<()> {
    match fs::symlink_metadata(profile) {
        Ok(metadata) => ensure!(
            metadata.is_dir() && metadata.uid() == effective_uid(),
            "invalid WhatsApp Chromium profile directory"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let target = match fs::read_link(profile.join("SingletonLock")) {
        Ok(target) => target,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            ensure!(
                !profile.join("SingletonSocket").try_exists()?,
                "unidentified Chromium socket"
            );
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let (host, pid) = target
        .to_str()
        .and_then(|target| target.rsplit_once('-'))
        .context("invalid Chromium singleton owner")?;
    let hostname = fs::read_to_string("/proc/sys/kernel/hostname")?;
    ensure!(
        !host.is_empty() && host == hostname.trim_end(),
        "unknown Chromium singleton host"
    );
    ensure!(
        pid.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid Chromium singleton PID"
    );
    let pid = pid.parse::<u32>()?;
    ensure!(
        pid > 0 && pid <= i32::MAX as u32,
        "invalid Chromium singleton PID"
    );
    if Some(pid) != owned_pid {
        ensure!(
            !Path::new("/proc").join(pid.to_string()).try_exists()?,
            "live Chromium singleton owner"
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "profile_tests.rs"]
mod tests;
