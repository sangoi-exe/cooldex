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
use codex_core::UserMessageAttachment;
use codex_core::UserMessageRouting;
use codex_core::config::Config;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionEventSink;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionWarning;
use codex_extension_api::ThreadLifecycleContributor;
use codex_extension_api::ThreadReadyInput;
use codex_extension_api::ThreadStopInput;
use codex_extension_api::TurnLifecycleContributor;
use codex_protocol::ThreadId;
use codex_protocol::items::AgentMessageContent;
use codex_protocol::items::AgentMessageDelivery;
use codex_protocol::items::TurnItem;
use codex_protocol::models::MessagePhase;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadSource;
use codex_protocol::turn_input::NotSubmittedReason;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputMode;
use codex_protocol::turn_input::TurnInputRequest;
use codex_protocol::turn_input::TurnInputSource;
use codex_wpp_server::Answer;
use codex_wpp_server::Client;
use codex_wpp_server::Message;
use codex_wpp_server::MessageBody;
use codex_wpp_server::PublicationOrigin;
use codex_wpp_server::ReplyHandler;
use codex_wpp_server::TextKind;

use crate::config_manager::ConfigManager;
use crate::request_processors::TurnRequestProcessor;
use crate::request_processors::thread_input::can_accept_direct_input;
use crate::request_processors::thread_input::ensure_direct_input_allowed;
use crate::turn_admission::TurnAdmission;

mod attachments;
use attachments::Documents;
use attachments::PreparedAttachment;

pub(crate) struct Options {
    executable: PathBuf,
    codex_home: PathBuf,
}

pub(crate) fn prepare(
    config: &Config,
    paths: &Arg0DispatchPaths,
) -> Result<Option<Options>, &'static str> {
    // The broker applies the live switch; a disabled channel still needs the contributor.
    let Some(_) =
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
}

impl WhatsApp {
    pub(crate) fn new(
        options: &Options,
        thread_manager: Weak<ThreadManager>,
        config_manager: ConfigManager,
        admission: TurnAdmission,
        event_sink: Arc<dyn ExtensionEventSink>,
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
        Self {
            client: Client::new(
                options.executable.clone(),
                options.codex_home.clone(),
                on_answer,
                on_failure,
            ),
            thread_manager,
            event_sink,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Source {
    Lead,
    Agent {
        nickname: Option<String>,
        role: Option<String>,
    },
}

fn eligible_source(source: &SessionSource, thread_source: Option<&ThreadSource>) -> Option<Source> {
    match (source, thread_source) {
        (
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                agent_nickname,
                agent_role,
                ..
            }),
            None | Some(ThreadSource::Subagent),
        ) => Some(Source::Agent {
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
    publisher_id: String,
    sender: String,
    origin: PublicationOrigin,
    accepts_direct_input: bool,
}

impl ThreadPublication {
    fn new(source: &Source, workspace: &Path, accepts_direct_input: bool) -> Self {
        Self {
            publisher_id: uuid::Uuid::now_v7().to_string(),
            accepts_direct_input,
            sender: sender_label(source, workspace),
            origin: match source {
                Source::Lead => PublicationOrigin::Lead,
                Source::Agent { .. } => PublicationOrigin::Subagent,
            },
        }
    }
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
            let Some(source) =
                eligible_source(input.session_source, snapshot.thread_source.as_ref())
            else {
                return;
            };
            input.thread_store.get_or_init(Documents::default);
            input.thread_store.insert(ThreadPublication::new(
                &source,
                snapshot.cwd().as_path(),
                can_accept_direct_input(thread.multi_agent_version(), &snapshot.session_source),
            ));
        })
    }

    fn on_thread_stop<'a>(&'a self, input: ThreadStopInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            let publication = input.thread_store.remove::<ThreadPublication>();
            input.thread_store.remove::<Documents>();
            if let Some(publication) = publication {
                // A stopped client has already lost its connection and all of its routes.
                let _ = self.client.retire(publication.publisher_id.clone());
            }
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
            // Async public messages can carry FinalAnswer while the turn is still running.
            let kind = match (item.phase.as_ref(), item.delivery) {
                (Some(MessagePhase::Commentary | MessagePhase::PartialAnswer), _)
                | (Some(MessagePhase::FinalAnswer), Some(AgentMessageDelivery::Async)) => {
                    TextKind::Update
                }
                (Some(MessagePhase::FinalAnswer), None) => TextKind::Final,
                (None, _) => TextKind::Unphased,
            };
            vec![MessageBody::Text { kind, text }]
        }
    };
    bodies
        .into_iter()
        .map(|body| Message {
            publisher_id: publication.publisher_id.clone(),
            thread_id: thread.level_id().to_string(),
            turn_id: turn.level_id().to_string(),
            item_id: item.id.clone(),
            sender: publication.sender.clone(),
            origin: publication.origin,
            accepts_direct_input: publication.accepts_direct_input,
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

fn answer_request(
    answer: &Answer,
    attachment: Option<&mut PreparedAttachment>,
) -> anyhow::Result<TurnInputRequest> {
    let mut text = answer.text.clone();
    let mut image = None;
    if let Some(attachment) = attachment {
        let description = match attachment {
            PreparedAttachment::Image(url) => {
                image = Some(V2UserInput::Image {
                    image: codex_app_server_protocol::ImageReference::Inline {
                        url: std::mem::take(url),
                    },
                    detail: None,
                });
                "Attached image".to_string()
            }
            PreparedAttachment::Document(document) => {
                format!("Attached document: {}", document.path().display())
            }
        };
        text = if text.trim().is_empty() {
            description
        } else {
            format!("{description}\n{text}")
        };
    }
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
        None => (text, None),
    };
    let input = V2UserInput::Text {
        text,
        text_elements: Vec::new(),
    };
    let mut inputs = vec![input];
    inputs.extend(image);
    TurnRequestProcessor::validate_v2_input_limit(&inputs)
        .map_err(|_| anyhow::anyhow!("reply exceeds the input limit"))?;
    Ok(TurnInputRequest::new(TurnInput::UserInput {
        content: inputs.into_iter().map(V2UserInput::into_core).collect(),
        client_id: Some(answer.whatsapp_id.clone()),
    })
    .with_input_source(input_source))
}

async fn admit_answer(
    manager: Weak<ThreadManager>,
    config_manager: ConfigManager,
    admission: TurnAdmission,
    mut answer: Answer,
) -> anyhow::Result<()> {
    let permit = admission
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
    anyhow::ensure!(
        thread
            .thread_extension_data()
            .get::<ThreadPublication>()
            .is_some_and(|publication| publication.publisher_id == answer.publisher_id),
        "reply publisher is unavailable"
    );
    ensure_direct_input_allowed(&thread)
        .await
        .map_err(|_| anyhow::anyhow!("thread does not accept direct input"))?;
    config_manager
        .check_thread_model_provider_for_input(thread.config().await.as_ref())
        .await
        .map_err(|_| anyhow::anyhow!("thread provider does not accept input"))?;
    let mut attachment = match answer.attachment.take() {
        Some(media) => Some(
            attachments::prepare(&thread, media)
                .await
                .map_err(|_| anyhow::anyhow!("could not prepare attachment"))?,
        ),
        None => None,
    };
    let request = answer_request(&answer, attachment.as_mut())?;
    let media = attachment.as_ref().map(|attachment| match attachment {
        PreparedAttachment::Image(_) => UserMessageAttachment::Image,
        PreparedAttachment::Document(document) => {
            UserMessageAttachment::LocalDocument(document.path().to_owned())
        }
    });
    let routing = if answer.question.is_some() {
        // Questions can outlive their original turn and arrive while a newer turn is active.
        thread
            .submit_user_input_for_recording(request, TurnInputMode::StartOrSteer, media)
            .await
    } else {
        let mode = TurnInputMode::Steer {
            expected_turn_id: answer.turn_id,
        };
        match thread
            .submit_user_input_for_recording(request.clone(), mode, media.clone())
            .await
        {
            Ok(UserMessageRouting::NotSubmitted(NotSubmittedReason::NoActiveTurn)) => {
                thread
                    .submit_user_input_for_recording(request, TurnInputMode::StartIfIdle, media)
                    .await
            }
            result => result,
        }
    };
    drop(permit);
    let Ok(UserMessageRouting::Pending(waiter)) = routing else {
        anyhow::bail!("reply was not accepted");
    };
    waiter
        .await
        .map_err(|_| anyhow::anyhow!("reply was not recorded"))?;
    if let Some(PreparedAttachment::Document(document)) = attachment {
        document.retain();
    }
    Ok(())
}

#[cfg(test)]
#[path = "whatsapp/tests.rs"]
mod tests;
