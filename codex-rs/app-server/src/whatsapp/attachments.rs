//! Temporary document ownership follows the live thread, not its persisted ID.

use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;

use anyhow::Context;
use codex_core::CodexThread;
use codex_core::ThreadManager;
use codex_protocol::openai_models::InputModality;
use codex_utils_image::PromptImageMode;
use codex_wpp_server::Attachment;
use codex_wpp_server::AttachmentKind;
use tempfile::TempDir;
use tempfile::TempPath;

const DOCUMENT_BUDGET: usize = 64 * 1024 * 1024;

pub(super) enum PreparedAttachment {
    Image(String),
    Document(PendingDocument),
}

#[derive(Default)]
pub(super) struct Documents(Mutex<Storage>);

#[derive(Default)]
struct Storage {
    bytes: usize,
    directory: Option<TempDir>,
}

pub(super) struct PendingDocument {
    owner: Weak<Documents>,
    path: TempPath,
    size: usize,
}

impl PendingDocument {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn retain(mut self) {
        // Only the thread directory owns cleanup after successful submission.
        self.path.disable_cleanup(true);
        self.owner = Weak::new();
    }
}

impl Drop for PendingDocument {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.upgrade() {
            let mut storage = owner
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            storage.bytes -= self.size;
        }
    }
}

impl Documents {
    fn stage(
        self: &Arc<Self>,
        bytes: &[u8],
        filename: Option<&str>,
        readable: impl FnOnce(&Path) -> bool,
    ) -> anyhow::Result<PendingDocument> {
        let mut storage = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        anyhow::ensure!(
            bytes.len() <= DOCUMENT_BUDGET - storage.bytes,
            "thread document budget exceeded"
        );
        if storage.directory.is_none() {
            storage.directory = Some(
                tempfile::Builder::new()
                    .prefix("codex-whatsapp-")
                    .permissions(Permissions::from_mode(0o700))
                    .tempdir_in("/tmp")?,
            );
        }
        let directory = storage
            .directory
            .as_ref()
            .expect("initialized document directory");
        let extension = filename
            .and_then(|name| Path::new(name).extension()?.to_str())
            .filter(|ext| {
                (1..=10).contains(&ext.len())
                    && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
            .map(|ext| format!(".{ext}"))
            .unwrap_or_default();
        let mut file = tempfile::Builder::new()
            .prefix("document-")
            .suffix(&extension)
            .permissions(Permissions::from_mode(0o600))
            .tempfile_in(directory.path())?;
        anyhow::ensure!(
            readable(file.path()),
            "document is not readable by the thread"
        );
        file.write_all(bytes)?;
        storage.bytes += bytes.len();
        Ok(PendingDocument {
            owner: Arc::downgrade(self),
            path: file.into_temp_path(),
            size: bytes.len(),
        })
    }
}

fn image_url(bytes: Vec<u8>) -> anyhow::Result<String> {
    Ok(codex_utils_image::load_for_prompt_bytes(
        Path::new("whatsapp-image"),
        bytes,
        PromptImageMode::HIGH_DETAIL,
    )?
    .into_data_url())
}

pub(super) async fn prepare(
    manager: &ThreadManager,
    thread: &CodexThread,
    media: Attachment,
) -> anyhow::Result<PreparedAttachment> {
    let snapshot = thread.config_snapshot().await;
    match media.kind {
        AttachmentKind::Image => {
            let model = manager
                .get_models_manager()
                .get_model_info(
                    &snapshot.model,
                    &thread.config().await.to_models_manager_config(),
                )
                .await;
            anyhow::ensure!(
                model.input_modalities.contains(&InputModality::Image),
                "model cannot receive images"
            );
            tokio::task::spawn_blocking(move || {
                image_url(media.decode()?).map(PreparedAttachment::Image)
            })
            .await?
        }
        AttachmentKind::Document => {
            let primary = snapshot
                .environment_selections()
                .first()
                .context("no execution environment")?;
            anyhow::ensure!(
                snapshot.is_primary_environment_configured(),
                "environment is unavailable"
            );
            // A steer can reach a turn that captured different settings from the next idle start.
            if let Some(active) = thread.active_turn_environment_selections().await {
                anyhow::ensure!(
                    active.first() == Some(primary),
                    "active execution environment differs"
                );
            }
            let environment = manager
                .environment_manager()
                .get_environment(&primary.environment_id)
                .context("unknown execution environment")?;
            anyhow::ensure!(
                !environment.is_remote(),
                "document requires local execution"
            );
            let cwd = primary.cwd.to_abs_path()?;
            let policy = snapshot.permission_profile.file_system_sandbox_policy();
            let documents = thread
                .thread_extension_data()
                .get::<Documents>()
                .context("document storage unavailable")?;
            tokio::task::spawn_blocking(move || {
                let bytes = media.decode()?;
                documents
                    .stage(&bytes, media.filename.as_deref(), |path| {
                        policy.can_read_local_path_with_cwd(path, cwd.as_path())
                    })
                    .map(PreparedAttachment::Document)
            })
            .await?
        }
    }
}

#[cfg(test)]
#[path = "attachment_tests.rs"]
mod tests;
