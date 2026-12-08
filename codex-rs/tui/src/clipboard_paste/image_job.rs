//! A draft-owned image result runs on the session's existing clipboard worker.
//! Staged files remain temporary until the originating draft accepts them.

use super::PasteImageError;
use crate::tui::FrameRequester;
use std::sync::mpsc;
use std::time::Instant;
use tempfile::TempPath;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub(crate) enum Progress {
    Writing(TempPath),
    Done(Result<(), PasteImageError>),
}

pub(crate) struct ImageJob {
    pub(crate) cancel: CancellationToken,
    deadline: Instant,
    _cancel: tokio_util::sync::DropGuard,
    response: mpsc::Receiver<Progress>,
    file: Option<TempPath>,
}

impl ImageJob {
    pub(crate) fn new(deadline: Instant) -> (Self, mpsc::Sender<Progress>) {
        let cancel = CancellationToken::new();
        let (sender, response) = mpsc::channel();
        (
            Self {
                cancel: cancel.clone(),
                deadline,
                _cancel: cancel.drop_guard(),
                response,
                file: None,
            },
            sender,
        )
    }

    pub(crate) fn poll(
        &mut self,
        frames: &FrameRequester,
    ) -> Option<Result<TempPath, PasteImageError>> {
        if Instant::now() >= self.deadline {
            return Some(Err(PasteImageError::TimedOut));
        }
        frames.schedule_frame_in(self.deadline.saturating_duration_since(Instant::now()));
        loop {
            match self.response.try_recv() {
                Ok(Progress::Writing(path)) => self.file = Some(path),
                Ok(Progress::Done(Ok(()))) => {
                    return Some(
                        self.file
                            .take()
                            .ok_or_else(|| PasteImageError::IoError("missing image file".into())),
                    );
                }
                Ok(Progress::Done(Err(error))) => return Some(Err(error)),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Some(Err(PasteImageError::IoError(
                        "clipboard worker stopped".into(),
                    )));
                }
            }
        }
    }
}

pub(crate) fn read(
    deadline: Instant,
    cancel: &CancellationToken,
    response: mpsc::Sender<Progress>,
) {
    if cancel.is_cancelled() || Instant::now() >= deadline {
        return;
    }
    let result = super::paste_image_as_png();
    #[cfg(target_os = "linux")]
    let result = result.or_else(|error| super::try_wsl_clipboard_fallback(error, deadline, cancel));
    if cancel.is_cancelled() || Instant::now() >= deadline {
        return;
    }
    let result = result.and_then(|(png, _info)| {
        use std::io::Write;
        if png.len() as u64 > super::MAX_PASTED_IMAGE_BYTES {
            return Err(PasteImageError::IoError(
                "image exceeds the 1 GiB input limit".into(),
            ));
        }
        let (mut file, path) = tempfile::Builder::new()
            .prefix("codex-clipboard-")
            .suffix(".png")
            .tempfile()
            .map_err(PasteImageError::from)?
            .into_parts();
        response
            .send(Progress::Writing(path))
            .map_err(|error| PasteImageError::IoError(error.to_string()))?;
        file.write_all(&png).map_err(PasteImageError::from)
    });
    let _ = response.send(Progress::Done(result));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_job_discards_queued_file_and_cancels_backend() {
        let (mut job, response) = ImageJob::new(Instant::now());
        let cancel = job.cancel.clone();
        let staged = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        let path = staged.to_path_buf();
        response.send(Progress::Writing(staged)).unwrap();
        response.send(Progress::Done(Ok(()))).unwrap();
        assert!(matches!(
            job.poll(&FrameRequester::test_dummy()),
            Some(Err(PasteImageError::TimedOut))
        ));
        drop(job);
        assert!(cancel.is_cancelled());
        assert!(!path.exists());
    }
}
