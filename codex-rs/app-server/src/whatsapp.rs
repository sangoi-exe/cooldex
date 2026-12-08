//! Linux app-server lifecycle and checked human-input bridge for the optional WhatsApp channel.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Weak;

use anyhow::Context;
use codex_app_server_protocol::UserInput as V2UserInput;
use codex_arg0::Arg0DispatchPaths;
use codex_config::whatsapp::WhatsAppConfig;
use codex_context_fragments::AnsweredQuestion;
use codex_context_fragments::ContextualUserFragment;
use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionEventSink;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionWarning;
use codex_extension_api::ThreadLifecycleContributor;
use codex_extension_api::ThreadReadyInput;
use codex_extension_api::TurnLifecycleContributor;
use codex_protocol::ThreadId;
use codex_protocol::items::AgentMessageContent;
use codex_protocol::items::TurnItem;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadSource;
use codex_protocol::turn_input::NotSubmittedReason;
use codex_protocol::turn_input::StartIfIdleSubmission;
use codex_protocol::turn_input::SteerSubmission;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputRequest;
use codex_protocol::turn_input::TurnInputSource;
use codex_protocol::turn_input::TurnInputSubmission;
use codex_wpp_server::Answer;
use codex_wpp_server::Client;
use codex_wpp_server::Message;
use codex_wpp_server::MessageBody;
use codex_wpp_server::PairingNotice;
use codex_wpp_server::ReplyHandler;
use tokio::sync::mpsc;

use crate::config_manager::ConfigManager;
use crate::request_processors::TurnRequestProcessor;
use crate::request_processors::thread_input::ensure_direct_input_allowed;
use crate::turn_admission::TurnAdmission;

pub(crate) struct Options {
    executable: PathBuf,
    codex_home: PathBuf,
    include_subagent_messages: bool,
}

pub(crate) fn prepare(
    config: &Config,
    paths: &Arg0DispatchPaths,
) -> Result<Option<Options>, &'static str> {
    let Some(channel) =
        WhatsAppConfig::from_layers(&config.config_layer_stack, config.codex_home.as_path())
            .map_err(|_| "WhatsApp is disabled because its base-user configuration is invalid.")?
    else {
        return Ok(None);
    };
    let executable = paths
        .codex_self_exe
        .as_ref()
        .filter(|path| is_executable(path))
        .ok_or("WhatsApp is disabled because the current Codex executable is unavailable.")?;
    Ok(Some(Options {
        executable: executable.clone(),
        codex_home: config.codex_home.to_path_buf(),
        include_subagent_messages: channel.include_subagent_messages,
    }))
}

fn is_executable(path: &Path) -> bool {
    path.is_absolute()
        && std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

pub(crate) struct WhatsApp {
    client: Client,
    thread_manager: Weak<ThreadManager>,
    event_sink: Arc<dyn ExtensionEventSink>,
    include_subagent_messages: bool,
}

impl WhatsApp {
    pub(crate) fn new(
        options: &Options,
        thread_manager: Weak<ThreadManager>,
        config_manager: ConfigManager,
        admission: TurnAdmission,
        event_sink: Arc<dyn ExtensionEventSink>,
        startup_warnings: mpsc::UnboundedSender<String>,
    ) -> Self {
        let answer_manager = thread_manager.clone();
        let on_answer: ReplyHandler = Arc::new(move |answer| {
            let manager = answer_manager.clone();
            let config_manager = config_manager.clone();
            let admission = admission.clone();
            Box::pin(async move { admit_answer(manager, config_manager, admission, answer).await })
        });
        let failure_sink = Arc::clone(&event_sink);
        let on_failure = Arc::new(move |thread_id: &str, turn_id: &str| {
            failure_sink.emit_warning(ExtensionWarning {
                thread_id: thread_id.to_string(),
                turn_id: Some(turn_id.to_string()),
                message: "Could not confirm WhatsApp delivery; check the channel.".to_string(),
            });
        });
        let on_pairing = Arc::new(move |notice| send_pairing_notice(&startup_warnings, notice));
        Self {
            client: Client::new(
                options.executable.clone(),
                options.codex_home.clone(),
                on_answer,
                on_failure,
                on_pairing,
            ),
            thread_manager,
            event_sink,
            include_subagent_messages: options.include_subagent_messages,
        }
    }
}

fn send_pairing_notice(warnings: &mpsc::UnboundedSender<String>, notice: PairingNotice) {
    let message = match notice {
        PairingNotice::Required { url } => format!(
            "Pair your secondary WhatsApp account: open {url} on this computer and scan the QR shown there."
        ),
        PairingNotice::Synchronized => {
            "WhatsApp session synchronized. The pairing link is no longer available.".to_string()
        }
        PairingNotice::Unavailable => {
            "The WhatsApp pairing link is no longer available. If pairing timed out, reopen the participating backend(s) to start a new pairing attempt.".to_string()
        }
    };
    let _ = warnings.send(message);
}

#[derive(Debug, PartialEq, Eq)]
enum Source {
    Lead,
    Agent {
        nickname: Option<String>,
        role: Option<String>,
    },
}

fn eligible_source(
    source: &SessionSource,
    thread_source: Option<&ThreadSource>,
    include_agents: bool,
) -> Option<Source> {
    match (source, thread_source) {
        (
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                agent_nickname,
                agent_role,
                ..
            }),
            None | Some(ThreadSource::Subagent),
        ) if include_agents => Some(Source::Agent {
            nickname: agent_nickname.clone(),
            role: agent_role.clone(),
        }),
        (
            SessionSource::Cli
            | SessionSource::VSCode
            | SessionSource::Exec
            | SessionSource::Mcp
            | SessionSource::Custom(_)
            | SessionSource::Unknown,
            None | Some(ThreadSource::User),
        ) => Some(Source::Lead),
        _ => None,
    }
}

fn sender_label(source: &Source, workspace: &Path) -> String {
    let workspace = workspace
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| workspace.to_string_lossy());
    match source {
        Source::Lead => format!("Lead · {workspace}"),
        Source::Agent { nickname, role } => {
            let nickname = nickname.as_deref().filter(|value| !value.trim().is_empty());
            let role = role.as_deref().filter(|value| !value.trim().is_empty());
            match (nickname, role) {
                (Some(nickname), Some(role)) => {
                    format!("Agent {nickname} ({role}) · {workspace}")
                }
                (Some(nickname), None) => format!("Agent {nickname} · {workspace}"),
                (None, Some(role)) => format!("Agent ({role}) · {workspace}"),
                (None, None) => format!("Agent · {workspace}"),
            }
        }
    }
}

struct ThreadPublication {
    sender: String,
}

impl ThreadLifecycleContributor<Config> for WhatsApp {
    fn on_thread_ready<'a>(
        &'a self,
        input: ThreadReadyInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            let Some(manager) = self.thread_manager.upgrade() else {
                return;
            };
            let Ok(thread_id) = ThreadId::from_string(input.thread_store.level_id()) else {
                return;
            };
            let Ok(thread) = manager.get_thread(thread_id).await else {
                return;
            };
            let snapshot = thread.config_snapshot().await;
            let Some(source) = eligible_source(
                input.session_source,
                snapshot.thread_source.as_ref(),
                self.include_subagent_messages,
            ) else {
                return;
            };
            input.thread_store.insert(ThreadPublication {
                sender: sender_label(&source, snapshot.cwd().as_path()),
            });
        })
    }
}

fn messages_for_item(
    thread: &ExtensionData,
    turn: &ExtensionData,
    item: &TurnItem,
) -> Vec<Message> {
    let Some(publication) = thread.get::<ThreadPublication>() else {
        return Vec::new();
    };
    let TurnItem::AgentMessage(item) = item else {
        return Vec::new();
    };
    let bodies = if let Some(questions) = &item.questions {
        questions
            .iter()
            .enumerate()
            .map(|(index, question)| MessageBody::Question {
                index,
                title: question.title.clone(),
                options: question.options.clone().unwrap_or_default(),
            })
            .collect::<Vec<_>>()
    } else {
        let text = item
            .content
            .iter()
            .map(|content| match content {
                AgentMessageContent::Text { text } => text.as_str(),
            })
            .collect::<String>();
        if text.is_empty() {
            Vec::new()
        } else {
            vec![MessageBody::Text(text)]
        }
    };
    bodies
        .into_iter()
        .map(|body| Message {
            thread_id: thread.level_id().to_string(),
            turn_id: turn.level_id().to_string(),
            item_id: item.id.clone(),
            sender: publication.sender.clone(),
            body,
        })
        .collect()
}

impl TurnLifecycleContributor for WhatsApp {
    fn on_item_completed<'a>(
        &'a self,
        thread: &'a ExtensionData,
        turn: &'a ExtensionData,
        item: &'a TurnItem,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            for message in messages_for_item(thread, turn, item) {
                if self.client.publish(message).is_err() {
                    self.event_sink.emit_warning(ExtensionWarning {
                        thread_id: thread.level_id().to_string(),
                        turn_id: Some(turn.level_id().to_string()),
                        message: "WhatsApp could not queue an assistant message.".to_string(),
                    });
                }
            }
        })
    }
}

fn answer_request(answer: &Answer) -> anyhow::Result<TurnInputRequest> {
    let text = answer.text.as_str();
    anyhow::ensure!(!text.trim().is_empty(), "empty reply");
    let (text, input_source) = match &answer.question {
        Some(question) => {
            let id = AnsweredQuestion::question_id(&answer.item_id, question.index);
            let text = AnsweredQuestion::new(&id, &question.title, text.trim())
                .render()
                .into_text()
                .context("failed to render question reply")?;
            (text, Some(TurnInputSource::AsyncQuestionAnswer))
        }
        None => (text.to_string(), None),
    };
    let input = V2UserInput::Text {
        text,
        text_elements: Vec::new(),
    };
    TurnRequestProcessor::validate_v2_input_limit(std::slice::from_ref(&input))
        .map_err(|_| anyhow::anyhow!("reply exceeds the input limit"))?;
    Ok(TurnInputRequest::new(TurnInput::UserInput {
        content: vec![input.into_core()],
        client_id: Some(answer.whatsapp_id.clone()),
    })
    .with_input_source(input_source))
}

async fn admit_answer(
    manager: Weak<ThreadManager>,
    config_manager: ConfigManager,
    admission: TurnAdmission,
    answer: Answer,
) -> anyhow::Result<()> {
    let _permit = admission
        .admit()
        .map_err(|_| anyhow::anyhow!("input is unavailable"))?;
    let manager = manager.upgrade().context("thread is unavailable")?;
    let thread_id = ThreadId::from_string(&answer.thread_id)
        .map_err(|_| anyhow::anyhow!("invalid thread identity"))?;
    anyhow::ensure!(!answer.turn_id.is_empty(), "invalid turn identity");
    let thread = manager
        .get_thread(thread_id)
        .await
        .map_err(|_| anyhow::anyhow!("thread is unavailable"))?;
    ensure_direct_input_allowed(&thread)
        .await
        .map_err(|_| anyhow::anyhow!("thread does not accept direct input"))?;
    config_manager
        .check_thread_model_provider_for_input(thread.config().await.as_ref())
        .await
        .map_err(|_| anyhow::anyhow!("thread provider does not accept input"))?;
    let request = answer_request(&answer)?;
    if answer.question.is_some() {
        // Multiple answers can outlive their original turn and arrive while a newer turn is active.
        return match thread
            .start_or_steer_turn(request)
            .await
            .map_err(|_| anyhow::anyhow!("reply was not accepted"))?
        {
            TurnInputSubmission::Started { .. } | TurnInputSubmission::Steered { .. } => Ok(()),
            TurnInputSubmission::Accepted | TurnInputSubmission::NotSubmitted { .. } => {
                Err(anyhow::anyhow!("reply was not accepted"))
            }
        };
    }
    match thread
        .steer_turn(request.clone(), answer.turn_id)
        .await
        .map_err(|_| anyhow::anyhow!("reply was not accepted"))?
    {
        SteerSubmission::Steered { .. } => Ok(()),
        SteerSubmission::NotSubmitted {
            reason: NotSubmittedReason::NoActiveTurn,
        } => {
            match thread
                .start_turn_if_idle(request)
                .await
                .map_err(|_| anyhow::anyhow!("reply was not accepted"))?
            {
                StartIfIdleSubmission::Started { .. } => Ok(()),
                StartIfIdleSubmission::NotSubmitted { .. } => {
                    Err(anyhow::anyhow!("reply was not accepted"))
                }
            }
        }
        SteerSubmission::NotSubmitted { .. } => Err(anyhow::anyhow!("reply was not accepted")),
    }
}

#[cfg(test)]
#[path = "whatsapp/tests.rs"]
mod tests;
