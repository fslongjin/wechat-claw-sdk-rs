//! Rust SDK for connecting host runtimes to the Weixin Claw gateway.
//!
//! The crate offers two layers:
//! - A high-level [`WeixinClawClient`] that provides login, long-polling, and
//!   sending helpers, while letting the host explicitly choose how state is
//!   stored.
//! - A low-level [`protocol::api::WeixinGateway`] for raw protocol access.
//!
//! ```no_run
//! use wechat_claw_sdk_rs::WeixinClawClient;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let client = WeixinClawClient::builder().build()?;
//! let login = client.login_qr(None).await?;
//! println!("scan: {}", login.qrcode_url);
//! # Ok(())
//! # }
//! ```

pub mod auth;
pub mod client;
pub mod error;
pub mod inbound;
pub mod media;
pub mod poller;
pub mod protocol;
pub mod state;

pub use auth::qr::{DEFAULT_ILINK_BOT_TYPE, QrLoginResult, QrLoginStart, QrWaitOptions};
pub use client::{
    DEFAULT_BASE_URL, DEFAULT_CDN_BASE_URL, InboundEvent, InboundMessage, PollControl,
    SendMediaRequest, SendTextRequest, SendTypingRequest, WeixinClawClient,
    WeixinClawClientBuilder,
};
pub use error::{Error, Result};
pub use inbound::{
    InboundCdnRef, InboundMedia, InboundMediaAesKeySource, InboundMediaHandleRequest,
    InboundMediaHandler, InboundMediaKind, InboundMediaPayload, InboundMediaPolicy,
    InboundMediaRole, InboundMediaSource, shared_inbound_media_handler,
};
pub use poller::{PollLoopConfig, SessionPauseRegistry};
pub use protocol::api::{ProtocolMetadata, TimeoutConfig, WeixinGateway};
pub use protocol::types::{
    BaseInfo, CDNMedia, FileItem, GetConfigResp, GetUpdatesReq, GetUpdatesResp, GetUploadUrlReq,
    GetUploadUrlResp, ImageItem, MessageItem, MessageItemType, MessageState, MessageType,
    QrCodeResponse, QrLoginStatus, QrStatusResponse, RefMessage, SendMessageReq, SendTypingReq,
    TypingStatus, UploadMediaType, VideoItem, VoiceItem, WeixinMessage,
};
pub use state::{
    AccountRecord, ContextTokenStore, CredentialStore, FsStateStore, MemoryStateStore,
    PollCursorStore, StateStore,
};
