//! Folder consent for startup and task navigation.
//! Local daemon resumes recheck folders changed during consent.

use super::OnboardingResult;
use super::OnboardingScreen;
use super::Step;
use super::run_onboarding_screen;
use crate::AppServerTarget;
use crate::app_server_session::AppServerSession;
use crate::config_update::ProjectTrustCheck;
use crate::config_update::RemoteProjectTrust;
use crate::config_update::read_remote_project_trust;
use crate::legacy_core::config::Config;
use crate::onboarding::trust_directory::TrustCancelAction;
use crate::onboarding::trust_directory::TrustDirectorySelection;
use crate::onboarding::trust_directory::TrustDirectoryWidget;
use crate::startup_draft::StartupDraftPump;
use crate::tui::Tui;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::Thread;
use codex_app_server_protocol::ThreadReadParams;
use codex_app_server_protocol::ThreadReadResponse;
use codex_protocol::config_types::TrustLevel;
use color_eyre::eyre::Result;
use std::collections::VecDeque;
use std::path::Path;
use uuid::Uuid;

#[derive(Clone, Copy, Default)]
pub(crate) struct DirectoryTrustOptions<'a> {
    pub resumed_thread: Option<&'a Thread>,
    pub cancel: Option<TrustCancelAction>,
}

pub(crate) async fn check_directory_trust(
    tui: &mut Tui,
    app_server: &AppServerSession,
    config: &Config,
    target: &AppServerTarget,
    cwd: &Path,
    options: DirectoryTrustOptions<'_>,
    mut startup_draft: Option<&mut StartupDraftPump>,
) -> Result<(
    OnboardingResult,
    Vec<crate::config_update::ProjectTrustNotices>,
)> {
    let DirectoryTrustOptions {
        resumed_thread,
        cancel,
    } = options;
    let connected = !matches!(target, AppServerTarget::Embedded);
    let mut consent = OnboardingResult::default();
    // Another client can load the saved task while consent is pending. Check both folders.
    let saved_cwd = resumed_thread
        .filter(|thread| {
            matches!(target, AppServerTarget::LocalDaemon { .. }) && thread.cwd.as_path() != cwd
        })
        .map(|thread| thread.cwd.as_path());
    let mut pending_cwds: VecDeque<_> = std::iter::once(cwd)
        .chain(saved_cwd)
        .map(Path::to_path_buf)
        .collect();
    let mut checked_cwds = Vec::new();
    let mut observations = Vec::new();
    while let Some(cwd) = pending_cwds.pop_front() {
        if checked_cwds.contains(&cwd) {
            continue;
        }
        checked_cwds.push(cwd.clone());
        let cwd = cwd.as_path();
        let lookup = read_remote_project_trust(app_server.request_handle(), cwd);
        let check = if let Some(draft) = startup_draft.as_deref_mut() {
            draft.run_until(tui, lookup).await??
        } else {
            lookup.await?
        };
        let checked_cwd = check.cwd.clone();
        let route = route_project_trust(check, target.uses_remote_workspace(), &mut consent);
        observations.push(crate::config_update::ProjectTrustNotices {
            cwd: checked_cwd,
            notices: std::mem::take(&mut consent.project_trust_notices),
        });
        let Some((project, notice)) = route else {
            continue;
        };
        if cancel == Some(TrustCancelAction::CurrentTask)
            && project.trust_level == Some(TrustLevel::Untrusted)
            && !config.active_project.is_untrusted()
        {
            color_eyre::eyre::bail!(
                "Folder trust changed. Reopen the destination with its restricted settings."
            );
        }
        let remote_trust_key = Some(project.trust_target.clone());
        if let Some(draft) = startup_draft.as_deref_mut() {
            draft.flush_pending_events(tui).await?;
        }
        let screen = OnboardingScreen {
            request_frame: tui.frame_requester(),
            steps: vec![Step::TrustDirectory(TrustDirectoryWidget {
                restricted: project.trust_level == Some(TrustLevel::Untrusted),
                existing_task: connected && resumed_thread.is_some(),
                cancel: cancel.unwrap_or(TrustCancelAction::AgentsOverview),
                cwd: project.cwd,
                trust_target: project.trust_target.into(),
                trust_notice: notice,
                show_windows_create_sandbox_hint: false,
                should_quit: false,
                selection: None,
                highlighted: TrustDirectorySelection::Trust,
                error: None,
            })],
            remote_trust_key,
            is_done: false,
            should_exit: false,
        };
        let result = run_onboarding_screen(
            screen,
            Some(app_server.request_handle()),
            /*app_server*/ None,
            tui,
        )
        .await?;
        tui.terminal.clear()?;
        tui.frame_requester().schedule_frame();
        if result.directory_trust_persisted {
            // Merge-safety anchor: a trust write invalidates every earlier observation in this confirmation loop.
            observations.clear();
        }
        if result.should_exit {
            return Ok((result, observations));
        }
        consent.directory_trust_persisted |= result.directory_trust_persisted;
        if matches!(target, AppServerTarget::LocalDaemon { .. })
            && let Some(thread) = resumed_thread
        {
            // Another client may have reopened this task in a different folder during consent.
            let request_handle = app_server.request_handle();
            let recheck = request_handle.request_typed(ClientRequest::ThreadRead {
                request_id: RequestId::String(format!("tui-trust-recheck-{}", Uuid::new_v4())),
                params: ThreadReadParams {
                    thread_id: thread.id.clone(),
                    include_turns: false,
                },
            });
            let latest: ThreadReadResponse = if let Some(draft) = startup_draft.as_deref_mut() {
                draft.run_until(tui, recheck).await??
            } else {
                recheck.await?
            };
            pending_cwds.push_back(latest.thread.cwd.to_path_buf());
        }
    }
    Ok((consent, observations))
}

fn route_project_trust(
    check: ProjectTrustCheck,
    remote: bool,
    result: &mut OnboardingResult,
) -> Option<(RemoteProjectTrust, Option<String>)> {
    let ProjectTrustCheck {
        consent, notice, ..
    } = check;
    if let Some(project) = consent
        && !(remote && project.trust_level == Some(TrustLevel::Untrusted))
    {
        return Some((project, notice));
    }
    if let Some(notice) = notice {
        result.project_trust_notices.push(notice);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn no_dialog_trust_notices_are_returned_for_delivery() {
        for consent in [
            None,
            Some(RemoteProjectTrust {
                trust_level: Some(TrustLevel::Untrusted),
                cwd: PathBuf::from("/project"),
                trust_target: "/project".to_string(),
            }),
        ] {
            let mut result = OnboardingResult::default();
            let check = ProjectTrustCheck {
                consent,
                notice: Some("admission differs".to_string()),
                cwd: PathBuf::from("/project"),
            };
            assert!(route_project_trust(check, /*remote*/ true, &mut result).is_none());
            assert_eq!(
                result.project_trust_notices,
                vec!["admission differs".to_string()]
            );
        }
    }

    #[test]
    fn local_dialog_receives_notice_without_queueing_it() {
        let mut result = OnboardingResult::default();
        let check = ProjectTrustCheck {
            consent: Some(RemoteProjectTrust {
                trust_level: Some(TrustLevel::Untrusted),
                cwd: PathBuf::from("/project"),
                trust_target: "/project".to_string(),
            }),
            notice: Some("admission differs".to_string()),
            cwd: PathBuf::from("/project"),
        };
        let (_, notice) = route_project_trust(check, /*remote*/ false, &mut result).unwrap();
        assert_eq!(notice.as_deref(), Some("admission differs"));
        assert!(result.project_trust_notices.is_empty());
    }
}
