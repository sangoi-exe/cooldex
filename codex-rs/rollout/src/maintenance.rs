//! Serializes rollout compression scans within one Codex home.
//!
//! Merge-safety anchor: writable resume converts history under the thread's writer lock, not this home-wide lock. Compression also checks that thread's writer and pending import before publication. The durable run marker limits scan frequency.

use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::path::Path;

const ROLLOUT_MAINTENANCE_LOCK: &str = "rollout-maintenance.lock";

#[cfg(test)]
#[path = "maintenance_tests.rs"]
mod tests;

/// Holds the home-wide compression lock.
pub struct RolloutMaintenanceGuard {
    file: File,
}

impl Drop for RolloutMaintenanceGuard {
    fn drop(&mut self) {
        // Release the lock even if a child inherited the file before exec.
        let _ = self.file.unlock();
    }
}

/// Try to claim the next compression scan without waiting for another process.
pub fn try_acquire_rollout_maintenance_lock(
    codex_home: &Path,
) -> io::Result<Option<RolloutMaintenanceGuard>> {
    let directory = codex_home.join(".tmp");
    fs::create_dir_all(&directory)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(ROLLOUT_MAINTENANCE_LOCK))?;

    match file.try_lock() {
        Ok(()) => Ok(Some(RolloutMaintenanceGuard { file })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}
