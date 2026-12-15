//! Validates snapshots of append-only local rollouts before reusing them for resume.
//!
//! Capture before and after reading; any change or unavailable metadata disables reuse. The
//! selected path prevents reuse for a different rollout. Validate under writer ownership,
//! before opening the recorder can materialize a compressed file.

use std::path::Path;

pub(super) async fn read(path: &Path) -> Option<String> {
    // Merge-safety anchor: a cut changes the selected part without changing the birth file.
    let anchor = codex_rollout::plain_rollout_path(path);
    let active = tokio::task::spawn_blocking({
        let anchor = anchor.clone();
        move || codex_rollout::active_rollout_path(&anchor)
    })
    .await
    .ok()?
    .ok()?;
    let birth = file_revision(&anchor).await?;
    let tail = if active == anchor {
        None
    } else {
        Some(file_revision(&active).await?)
    };
    serde_json::to_string(&("local", birth, tail)).ok()
}

async fn file_revision(path: &Path) -> Option<impl serde::Serialize> {
    let path = codex_rollout::existing_rollout_path(path).await?;
    let path = tokio::fs::canonicalize(path).await.ok()?;
    let metadata = tokio::fs::metadata(&path).await.ok()?;
    let modified = metadata.modified().ok()?;
    let created = metadata.created().ok();
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        Some((
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ))
    };
    #[cfg(not(unix))]
    let identity: Option<(u64, u64, i64, i64)> = None;
    Some((path, metadata.len(), modified, created, identity))
}
