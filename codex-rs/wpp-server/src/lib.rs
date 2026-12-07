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
pub use protocol::Answer;
#[cfg(target_os = "linux")]
pub use protocol::Message;
#[cfg(target_os = "linux")]
pub use protocol::MessageBody;
#[cfg(target_os = "linux")]
pub use protocol::PairingNotice;
#[cfg(target_os = "linux")]
pub use protocol::QuestionRef;
#[cfg(target_os = "linux")]
pub use protocol::ReplyHandler;
#[cfg(target_os = "linux")]
pub use service::serve;
