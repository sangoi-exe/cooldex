use super::*;
use std::time::Duration;

#[tokio::test]
async fn bounded_binary_output_is_complete_or_rejected() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let bytes = (0..=255_u8).cycle().take(16 * 1024).collect::<Vec<_>>();
    std::fs::write(file.path(), &bytes).unwrap();
    let read = async |limit| {
        let mut command = tokio::process::Command::new("/bin/cat");
        command.arg(file.path());
        read_command(
            command,
            Instant::now() + Duration::from_secs(5),
            &CancellationToken::new(),
            limit,
        )
        .await
    };
    assert_eq!(read(bytes.len() as u64).await.unwrap(), Some(bytes.clone()));
    assert!(matches!(
        read(bytes.len() as u64 - 1).await,
        Err(PasteImageError::IoError(_))
    ));
}

#[tokio::test]
async fn cancellation_and_absolute_deadline_reap_helper() {
    for cancelled in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .args([
                "-c",
                "/bin/sleep 30 & echo $$ $! > \"$1\"; wait",
                "provider",
            ])
            .arg(&pidfile);
        let cancel = CancellationToken::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        let observe = async {
            loop {
                if let Ok(value) = std::fs::read_to_string(&pidfile)
                    && let Some((parent, child)) = value.trim().split_once(' ')
                    && let (Ok(parent), Ok(child)) = (parent.parse::<u32>(), child.parse::<u32>())
                {
                    if cancelled {
                        cancel.cancel();
                    }
                    return (parent, child);
                }
                tokio::task::yield_now().await;
            }
        };
        let (result, (parent, child)) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(read_command(command, deadline, &cancel, 1024), observe)
        })
        .await
        .unwrap();
        assert!(matches!(
            (cancelled, result),
            (true, Err(PasteImageError::Cancelled)) | (false, Err(PasteImageError::TimedOut))
        ));
        assert!(!std::path::Path::new(&format!("/proc/{parent}")).exists());
        // An orphaned child may briefly remain as a zombie while init reaps it.
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let stopped = std::fs::read_to_string(format!("/proc/{child}/stat"))
                    .map(|stat| {
                        stat.rsplit_once(')')
                            .unwrap()
                            .1
                            .trim_start()
                            .starts_with('Z')
                    })
                    .unwrap_or(true);
                if stopped {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
