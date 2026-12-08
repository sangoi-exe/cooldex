//! Bounded Windows clipboard PNG extraction with no Windows temporary files.

use super::PasteImageError;
use std::process::Stdio;
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

pub(super) fn read(
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<Option<Vec<u8>>, PasteImageError> {
    if Instant::now() >= deadline {
        return Err(PasteImageError::TimedOut);
    }
    if cancel.is_cancelled() {
        return Err(PasteImageError::Cancelled);
    }
    // Automatic helpers use trusted installed locations, not workspace or ambient PATH lookup.
    let executable = codex_utils_path::system_executable("powershell.exe")
        .ok_or_else(|| PasteImageError::ClipboardUnavailable("PowerShell is unavailable".into()))?;
    let path = codex_utils_path::system_path()?;
    let script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$img = [System.Windows.Forms.Clipboard]::GetImage()
if ($null -eq $img) { exit 1 }
$png = New-Object System.IO.MemoryStream
$img.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
if ($png.Length -gt 1GB) { exit 1 }
$png.WriteTo([Console]::OpenStandardOutput())
"#;
    // Only the native shell is spawned here; launching the Windows executable happens in it.
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .env("PATH", path)
        .current_dir("/")
        .args(["-c", r#"exec "$@""#, "codex-wsl-image"])
        .arg(executable)
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", script]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(read_command(
        command,
        deadline,
        cancel,
        super::MAX_PASTED_IMAGE_BYTES,
    ))
}

async fn read_command(
    mut command: tokio::process::Command,
    deadline: Instant,
    cancel: &CancellationToken,
    limit: u64,
) -> Result<Option<Vec<u8>>, PasteImageError> {
    if Instant::now() >= deadline {
        return Err(PasteImageError::TimedOut);
    }
    if cancel.is_cancelled() {
        return Err(PasteImageError::Cancelled);
    }
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let read = async {
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("missing clipboard pipe"))?;
        let mut bytes = Vec::new();
        (&mut stdout)
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() as u64 > limit {
            return Err(PasteImageError::IoError(format!(
                "image exceeds the {limit}-byte input limit"
            )));
        }
        Ok(child.wait().await?.success().then_some(bytes))
    };
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(PasteImageError::Cancelled),
        () = tokio::time::sleep_until(deadline.into()) => Err(PasteImageError::TimedOut),
        result = read => result,
    };
    if result.is_err() {
        if let Some(pid) = child.id() {
            // SAFETY: this owned, unreaped child was assigned its own process group.
            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
        }
        let _ = child.start_kill();
        child.wait().await?;
    }
    result
}

#[cfg(test)]
#[path = "wsl_image_tests.rs"]
mod tests;
