#[cfg(target_os = "linux")]
mod browser;
#[cfg(target_os = "linux")]
mod client;
#[cfg(target_os = "linux")]
mod protocol;
#[cfg(target_os = "linux")]
mod service;

#[cfg(target_os = "linux")]
pub use client::Client;
#[cfg(target_os = "linux")]
pub use client::Controller;
#[cfg(target_os = "linux")]
pub use client::OrphanSocket;
#[cfg(target_os = "linux")]
pub use protocol::Answer;
#[cfg(target_os = "linux")]
pub use protocol::Attachment;
#[cfg(target_os = "linux")]
pub use protocol::AttachmentKind;
#[cfg(target_os = "linux")]
pub use protocol::ChannelSettings;
#[cfg(target_os = "linux")]
pub use protocol::ChannelStatus;
#[cfg(target_os = "linux")]
pub use protocol::LinkState;
#[cfg(target_os = "linux")]
pub use protocol::MAX_ATTACHMENT_BYTES;
#[cfg(target_os = "linux")]
pub use protocol::Message;
#[cfg(target_os = "linux")]
pub use protocol::MessageBody;
#[cfg(target_os = "linux")]
pub use protocol::PairingPage;
#[cfg(target_os = "linux")]
pub use protocol::PairingStatus;
#[cfg(target_os = "linux")]
pub use protocol::PublicationOrigin;
#[cfg(target_os = "linux")]
pub use protocol::QuestionRef;
#[cfg(target_os = "linux")]
pub use protocol::ReplyHandler;
#[cfg(target_os = "linux")]
pub use protocol::SaveSetting;
#[cfg(target_os = "linux")]
pub use protocol::SettingChange;
#[cfg(target_os = "linux")]
pub use protocol::TextKind;
#[cfg(target_os = "linux")]
pub use service::serve;
