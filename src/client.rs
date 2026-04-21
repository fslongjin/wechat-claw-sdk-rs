use std::collections::{HashMap, hash_map::Entry};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use tokio::time::sleep;

use crate::auth::qr::{
    DEFAULT_ILINK_BOT_TYPE, MAX_QR_REFRESH_COUNT, QrLoginManager, QrLoginResult, QrLoginStart,
    QrWaitOptions,
};
use crate::error::{Error, Result};
use crate::inbound::{
    self, InboundMedia, InboundMediaHandleRequest, InboundMediaHandler, InboundMediaPolicy,
};
use crate::media::{
    DEFAULT_ATTACHMENT_FILE_NAME, UploadedFileInfo, build_file_item, build_image_item,
    build_video_item, download_inbound_media, persist_inbound_media, select_upload_media_type,
    upload_file_attachment_to_weixin, upload_image_to_weixin, upload_video_to_weixin,
};
use crate::poller::{PollLoopConfig, SESSION_EXPIRED_ERRCODE, SessionPauseRegistry};
use crate::protocol::api::{
    ProtocolMetadata, TimeoutConfig, WeixinGateway, ensure_protocol_ok, is_protocol_error,
};
use crate::protocol::types::{
    GetUpdatesResp, MessageItem, MessageItemType, MessageState, MessageType, QrLoginStatus,
    SendMessageReq, SendTypingReq, TextItem, TypingStatus, UploadMediaType, WeixinMessage,
};
use crate::state::{
    AccountRecord, ContextTokenStore, CredentialStore, FsStateStore, PollCursorStore, StateStore,
};

pub const DEFAULT_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
pub const DEFAULT_CDN_BASE_URL: &str = "https://novac2c.cdn.weixin.qq.com/c2c";

#[derive(Debug, Clone)]
pub struct SendTextRequest {
    pub to_user_id: String,
    pub text: String,
    pub context_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SendMediaRequest {
    pub to_user_id: String,
    pub text: String,
    pub path: PathBuf,
    pub context_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SendTypingRequest {
    pub to_user_id: String,
    pub status: TypingStatus,
    pub context_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMessage {
    pub account_id: String,
    pub from_user_id: String,
    pub to_user_id: String,
    pub body: String,
    pub media: Vec<InboundMedia>,
    pub context_token: Option<String>,
    pub raw: WeixinMessage,
}

impl InboundMessage {
    pub fn primary_media(&self) -> Option<&InboundMedia> {
        self.media.iter().find(|media| media.is_primary())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundEvent {
    Message(InboundMessage),
    ProtocolError {
        account_id: String,
        ret: Option<i32>,
        errcode: Option<i32>,
        errmsg: Option<String>,
    },
    SessionPaused {
        account_id: String,
        remaining: Duration,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollControl {
    Continue,
    Stop,
}

#[derive(Debug, Clone)]
struct StoredAccount {
    token: String,
    base_url: String,
}

#[derive(Clone)]
pub struct WeixinClawClient {
    gateway: WeixinGateway,
    credential_store: Option<Arc<dyn CredentialStore>>,
    poll_cursor_store: Option<Arc<dyn PollCursorStore>>,
    context_token_store: Option<Arc<dyn ContextTokenStore>>,
    inbound_media_policy: InboundMediaPolicy,
    inbound_media_handler: Option<Arc<dyn InboundMediaHandler>>,
    pending_inbound_messages: Arc<Mutex<HashMap<PendingInboundKey, PendingInboundEntry>>>,
    qr_logins: Arc<QrLoginManager>,
    session_pauses: Arc<SessionPauseRegistry>,
    cdn_base_url: String,
    qr_base_url: String,
    bot_type: String,
    poll_config: PollLoopConfig,
}

#[derive(Clone)]
pub struct WeixinClawClientBuilder {
    metadata: ProtocolMetadata,
    timeouts: TimeoutConfig,
    credential_store: Option<Arc<dyn CredentialStore>>,
    poll_cursor_store: Option<Arc<dyn PollCursorStore>>,
    context_token_store: Option<Arc<dyn ContextTokenStore>>,
    inbound_media_policy: InboundMediaPolicy,
    inbound_media_handler: Option<Arc<dyn InboundMediaHandler>>,
    state_dir: Option<PathBuf>,
    session_pause_duration: Duration,
    cdn_base_url: String,
    qr_base_url: String,
    bot_type: String,
    poll_config: PollLoopConfig,
}

impl Default for WeixinClawClientBuilder {
    fn default() -> Self {
        Self {
            metadata: ProtocolMetadata::default(),
            timeouts: TimeoutConfig::default(),
            credential_store: None,
            poll_cursor_store: None,
            context_token_store: None,
            inbound_media_policy: InboundMediaPolicy::default(),
            inbound_media_handler: None,
            state_dir: None,
            session_pause_duration: Duration::from_secs(60 * 60),
            cdn_base_url: DEFAULT_CDN_BASE_URL.to_string(),
            qr_base_url: DEFAULT_BASE_URL.to_string(),
            bot_type: DEFAULT_ILINK_BOT_TYPE.to_string(),
            poll_config: PollLoopConfig::default(),
        }
    }
}

impl WeixinClawClientBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state_store<T>(mut self, store: T) -> Self
    where
        T: StateStore + 'static,
    {
        let store = Arc::new(store);
        self.credential_store = Some(store.clone());
        self.poll_cursor_store = Some(store.clone());
        self.context_token_store = Some(store);
        self
    }

    pub fn credential_store<T>(mut self, store: T) -> Self
    where
        T: CredentialStore + 'static,
    {
        self.credential_store = Some(Arc::new(store));
        self
    }

    pub fn poll_cursor_store<T>(mut self, store: T) -> Self
    where
        T: PollCursorStore + 'static,
    {
        self.poll_cursor_store = Some(Arc::new(store));
        self
    }

    pub fn context_token_store<T>(mut self, store: T) -> Self
    where
        T: ContextTokenStore + 'static,
    {
        self.context_token_store = Some(Arc::new(store));
        self
    }

    pub fn inbound_media_policy(mut self, policy: InboundMediaPolicy) -> Self {
        self.inbound_media_policy = policy;
        self
    }

    pub fn inbound_media_handler<T>(mut self, handler: T) -> Self
    where
        T: InboundMediaHandler + 'static,
    {
        self.inbound_media_handler = Some(Arc::new(handler));
        self
    }

    pub fn shared_inbound_media_handler(mut self, handler: Arc<dyn InboundMediaHandler>) -> Self {
        self.inbound_media_handler = Some(handler);
        self
    }

    pub fn state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(path.into());
        self
    }

    pub fn app_id(mut self, app_id: impl Into<String>) -> Self {
        self.metadata.app_id = app_id.into();
        self
    }

    pub fn channel_version(mut self, channel_version: impl Into<String>) -> Self {
        let channel_version = channel_version.into();
        self.metadata.app_client_version =
            crate::protocol::api::build_client_version(&channel_version);
        self.metadata.channel_version = channel_version;
        self
    }

    pub fn route_tag(mut self, route_tag: impl Into<String>) -> Self {
        self.metadata.route_tag = Some(route_tag.into());
        self
    }

    pub fn metadata(mut self, metadata: ProtocolMetadata) -> Self {
        self.metadata = metadata;
        self
    }

    pub fn timeouts(mut self, timeouts: TimeoutConfig) -> Self {
        self.timeouts = timeouts;
        self
    }

    pub fn session_pause_duration(mut self, duration: Duration) -> Self {
        self.session_pause_duration = duration;
        self
    }

    pub fn cdn_base_url(mut self, url: impl Into<String>) -> Self {
        self.cdn_base_url = url.into();
        self
    }

    pub fn qr_base_url(mut self, url: impl Into<String>) -> Self {
        self.qr_base_url = url.into();
        self
    }

    pub fn bot_type(mut self, bot_type: impl Into<String>) -> Self {
        self.bot_type = bot_type.into();
        self
    }

    pub fn poll_config(mut self, poll_config: PollLoopConfig) -> Self {
        self.poll_config = poll_config;
        self
    }

    pub fn build(self) -> Result<WeixinClawClient> {
        let gateway = WeixinGateway::new(self.metadata, self.timeouts)?;
        let mut credential_store = self.credential_store;
        let mut poll_cursor_store = self.poll_cursor_store;
        let mut context_token_store = self.context_token_store;
        if let Some(path) = self.state_dir {
            use_state_dir_store(
                Arc::new(FsStateStore::new(path)),
                &mut credential_store,
                &mut poll_cursor_store,
                &mut context_token_store,
            );
        }
        Ok(WeixinClawClient {
            gateway,
            credential_store,
            poll_cursor_store,
            context_token_store,
            inbound_media_policy: self.inbound_media_policy,
            inbound_media_handler: self.inbound_media_handler,
            pending_inbound_messages: Arc::new(Mutex::new(HashMap::new())),
            qr_logins: Arc::new(QrLoginManager::default()),
            session_pauses: Arc::new(SessionPauseRegistry::new(self.session_pause_duration)),
            cdn_base_url: self.cdn_base_url,
            qr_base_url: self.qr_base_url,
            bot_type: self.bot_type,
            poll_config: self.poll_config,
        })
    }
}

impl WeixinClawClient {
    pub fn builder() -> WeixinClawClientBuilder {
        WeixinClawClientBuilder::new()
    }

    pub fn gateway(&self) -> &WeixinGateway {
        &self.gateway
    }

    pub fn credential_store(&self) -> Option<&Arc<dyn CredentialStore>> {
        self.credential_store.as_ref()
    }

    pub fn poll_cursor_store(&self) -> Option<&Arc<dyn PollCursorStore>> {
        self.poll_cursor_store.as_ref()
    }

    pub fn context_token_store(&self) -> Option<&Arc<dyn ContextTokenStore>> {
        self.context_token_store.as_ref()
    }

    pub fn inbound_media_policy(&self) -> &InboundMediaPolicy {
        &self.inbound_media_policy
    }

    pub fn inbound_media_handler(&self) -> Option<&Arc<dyn InboundMediaHandler>> {
        self.inbound_media_handler.as_ref()
    }

    pub async fn attach_account(
        &self,
        account_id: &str,
        token: &str,
        base_url: &str,
        user_id: Option<&str>,
    ) -> Result<()> {
        self.save_account_record(
            account_id,
            AccountRecord {
                token: Some(token.to_string()),
                base_url: Some(base_url.to_string()),
                user_id: user_id.map(ToOwned::to_owned),
                saved_at: Some(now_rfc3339ish()),
            },
        )
        .await
    }

    pub async fn connect_account(
        &self,
        account_id: &str,
        token: &str,
        base_url: &str,
        user_id: Option<&str>,
    ) -> Result<()> {
        self.attach_account(account_id, token, base_url, user_id)
            .await
    }

    pub async fn attach_login_result(&self, login: &QrLoginResult) -> Result<()> {
        let token = login.token.as_deref().ok_or_else(|| {
            Error::InvalidInput(
                "login result is missing bot token; cannot attach account".to_string(),
            )
        })?;
        let base_url = login.base_url.as_deref().ok_or_else(|| {
            Error::InvalidInput(
                "login result is missing base_url; cannot attach account".to_string(),
            )
        })?;
        self.attach_account(&login.account_id, token, base_url, login.user_id.as_deref())
            .await
    }

    pub async fn connect_login_result(&self, login: &QrLoginResult) -> Result<()> {
        self.attach_login_result(login).await
    }

    pub async fn login_qr(&self, session_key: Option<String>) -> Result<QrLoginStart> {
        let response = self
            .gateway
            .fetch_qr_code(&self.qr_base_url, &self.bot_type)
            .await?;
        self.qr_logins
            .start(session_key, &self.qr_base_url, response)
    }

    pub async fn wait_for_login(
        &self,
        session_key: &str,
        options: QrWaitOptions,
    ) -> Result<QrLoginResult> {
        self.qr_logins.ensure_session_exists(session_key)?;
        if !self.qr_logins.is_fresh(session_key) {
            self.qr_logins.remove(session_key);
            return Err(Error::InvalidInput("login QR code expired".to_string()));
        }

        let deadline = tokio::time::Instant::now() + options.timeout;
        let mut qr_refresh_count = 1;
        while tokio::time::Instant::now() < deadline {
            let (current_base_url, qrcode) = self.current_login_poll_state(session_key)?;
            let response = self
                .gateway
                .poll_qr_status(&current_base_url, &qrcode)
                .await?;
            match crate::auth::qr::QrLoginManager::interpret_status(&response) {
                QrLoginStatus::Wait | QrLoginStatus::Scaned => {}
                QrLoginStatus::ScanedButRedirect => {
                    if let Some(host) = response
                        .redirect_host
                        .filter(|host| !host.trim().is_empty())
                    {
                        let redirected =
                            if host.starts_with("http://") || host.starts_with("https://") {
                                host
                            } else {
                                format!("https://{host}")
                            };
                        self.qr_logins.set_poll_base_url(session_key, redirected)?;
                    }
                }
                QrLoginStatus::Expired => {
                    qr_refresh_count += 1;
                    if qr_refresh_count > MAX_QR_REFRESH_COUNT {
                        self.qr_logins.remove(session_key);
                        return Err(Error::InvalidResponse(
                            "login timed out: QR code expired too many times".to_string(),
                        ));
                    }
                    let refresh = self
                        .gateway
                        .fetch_qr_code(&self.qr_base_url, &self.bot_type)
                        .await?;
                    self.qr_logins.replace_qrcode(session_key, refresh)?;
                }
                QrLoginStatus::Confirmed => {
                    let account_id = response.ilink_bot_id.clone().ok_or_else(|| {
                        Error::InvalidResponse(
                            "login confirmed but ilink_bot_id is missing".to_string(),
                        )
                    })?;
                    self.qr_logins.remove(session_key);
                    return Ok(QrLoginResult {
                        account_id,
                        token: response.bot_token,
                        base_url: response.baseurl,
                        user_id: response.ilink_user_id,
                    });
                }
            }
            sleep(Duration::from_secs(1)).await;
        }

        self.qr_logins.remove(session_key);
        Err(Error::InvalidResponse("login timed out".to_string()))
    }

    pub async fn poll_once(&self, account_id: &str) -> Result<Vec<InboundEvent>> {
        let outcome = self
            .poll_once_with_timeout(account_id, self.poll_config.default_long_poll_timeout)
            .await?;
        Ok(outcome.events)
    }

    pub async fn poll_messages<F, Fut>(&self, account_id: &str, mut handler: F) -> Result<()>
    where
        F: FnMut(InboundEvent) -> Fut,
        Fut: Future<Output = Result<PollControl>>,
    {
        let mut next_timeout = self.poll_config.default_long_poll_timeout;
        let mut consecutive_failures = 0usize;
        loop {
            match self.poll_once_with_timeout(account_id, next_timeout).await {
                Ok(outcome) => {
                    consecutive_failures = 0;
                    next_timeout = outcome
                        .next_timeout
                        .unwrap_or(self.poll_config.default_long_poll_timeout);
                    for event in outcome.events {
                        match handler(event).await? {
                            PollControl::Continue => {}
                            PollControl::Stop => return Ok(()),
                        }
                    }
                }
                Err(Error::SessionPaused {
                    account_id,
                    remaining,
                }) => {
                    if let PollControl::Stop = handler(InboundEvent::SessionPaused {
                        account_id,
                        remaining,
                    })
                    .await?
                    {
                        return Ok(());
                    }
                    sleep(remaining).await;
                }
                Err(err) => {
                    consecutive_failures += 1;
                    if consecutive_failures >= self.poll_config.max_consecutive_failures {
                        consecutive_failures = 0;
                        sleep(self.poll_config.backoff_delay).await;
                    } else {
                        sleep(self.poll_config.retry_delay).await;
                    }
                    if matches!(
                        err,
                        Error::MissingAccount { .. } | Error::MissingStore { .. }
                    ) {
                        return Err(err);
                    }
                }
            }
        }
    }

    pub async fn send_text(&self, account_id: &str, request: SendTextRequest) -> Result<String> {
        let account = self.load_attached_account(account_id).await?;
        let SendTextRequest {
            to_user_id,
            text,
            context_token,
        } = request;
        let context_token = self.resolve_context_token(account_id, &to_user_id, context_token)?;
        self.send_message_items(
            &account,
            &to_user_id,
            context_token,
            text_message_items(text),
        )
        .await
    }

    pub async fn send_media(&self, account_id: &str, request: SendMediaRequest) -> Result<String> {
        let account = self.load_attached_account(account_id).await?;
        let SendMediaRequest {
            to_user_id,
            text,
            path,
            context_token,
        } = request;
        let context_token = self.resolve_context_token(account_id, &to_user_id, context_token)?;
        let media_type = select_upload_media_type(&path);
        let uploaded = self
            .upload_media_for_type(&account, &to_user_id, &path, media_type)
            .await?;
        let media_item = build_uploaded_message_item(media_type, &uploaded, &path)?;

        self.send_message_items(
            &account,
            &to_user_id,
            context_token,
            outbound_message_items(text, vec![media_item]),
        )
        .await
    }

    pub async fn send_typing(&self, account_id: &str, request: SendTypingRequest) -> Result<()> {
        let account = self.load_attached_account(account_id).await?;
        let SendTypingRequest {
            to_user_id,
            status,
            context_token,
        } = request;
        let context_token = self.resolve_context_token(account_id, &to_user_id, context_token)?;
        let config = self
            .gateway
            .get_config(
                &account.base_url,
                Some(&account.token),
                &to_user_id,
                context_token.as_deref(),
                None,
            )
            .await?;
        ensure_protocol_ok("getConfig", config.ret, None, config.errmsg.as_deref())?;
        let Some(typing_ticket) = config
            .typing_ticket
            .filter(|ticket| !ticket.trim().is_empty())
        else {
            return Ok(());
        };
        self.gateway
            .send_typing(
                &account.base_url,
                Some(&account.token),
                SendTypingReq {
                    ilink_user_id: Some(to_user_id),
                    typing_ticket: Some(typing_ticket),
                    status: Some(status),
                },
                None,
            )
            .await
    }

    pub async fn load_account(&self, account_id: &str) -> Result<Option<AccountRecord>> {
        self.required_credential_store("load_account")?
            .load_account(account_id)
    }

    async fn load_attached_account(&self, account_id: &str) -> Result<StoredAccount> {
        self.session_pauses.assert_active(account_id)?;
        let account = self
            .required_credential_store("account access")?
            .load_account(account_id)?
            .ok_or_else(|| Error::MissingAccount {
                account_id: account_id.to_string(),
            })?;
        let token = account.token.ok_or_else(|| {
            Error::InvalidResponse(format!("account `{account_id}` is missing token"))
        })?;
        let base_url = account
            .base_url
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        Ok(StoredAccount { token, base_url })
    }

    fn current_login_poll_state(&self, session_key: &str) -> Result<(String, String)> {
        let current_base_url = self
            .qr_logins
            .current_poll_base_url(session_key)
            .ok_or_else(|| unknown_login_session_error(session_key))?;
        let qrcode = self
            .qr_logins
            .current_qrcode(session_key)
            .ok_or_else(|| unknown_login_session_error(session_key))?;
        Ok((current_base_url, qrcode))
    }

    fn required_credential_store(
        &self,
        operation: &'static str,
    ) -> Result<&Arc<dyn CredentialStore>> {
        self.credential_store.as_ref().ok_or(Error::MissingStore {
            store: "credential store",
            operation,
        })
    }

    fn resolve_context_token(
        &self,
        account_id: &str,
        to_user_id: &str,
        context_token: Option<String>,
    ) -> Result<Option<String>> {
        if let Some(token) = context_token {
            return Ok(Some(token));
        }
        match self.context_token_store.as_ref() {
            Some(store) => store.load_context_token(account_id, to_user_id),
            None => Ok(None),
        }
    }

    async fn save_account_record(&self, account_id: &str, record: AccountRecord) -> Result<()> {
        self.required_credential_store("attach_account")?
            .save_account(account_id, record)
    }

    async fn upload_media_for_type(
        &self,
        account: &StoredAccount,
        to_user_id: &str,
        path: &Path,
        media_type: UploadMediaType,
    ) -> Result<UploadedFileInfo> {
        match media_type {
            UploadMediaType::Image => {
                upload_image_to_weixin(
                    &self.gateway,
                    &account.base_url,
                    Some(&account.token),
                    &self.cdn_base_url,
                    to_user_id,
                    path,
                )
                .await
            }
            UploadMediaType::Video => {
                upload_video_to_weixin(
                    &self.gateway,
                    &account.base_url,
                    Some(&account.token),
                    &self.cdn_base_url,
                    to_user_id,
                    path,
                )
                .await
            }
            UploadMediaType::File | UploadMediaType::Voice => {
                upload_file_attachment_to_weixin(
                    &self.gateway,
                    &account.base_url,
                    Some(&account.token),
                    &self.cdn_base_url,
                    to_user_id,
                    path,
                )
                .await
            }
        }
    }

    async fn send_message_items(
        &self,
        account: &StoredAccount,
        to_user_id: &str,
        context_token: Option<String>,
        items: Vec<MessageItem>,
    ) -> Result<String> {
        if items.is_empty() {
            return self
                .send_single_message(account, to_user_id, context_token, Vec::new())
                .await;
        }

        let to_user_id = to_user_id.to_string();
        let mut last_client_id = String::new();
        for item in items {
            last_client_id = self
                .send_single_message(account, &to_user_id, context_token.clone(), vec![item])
                .await?;
        }
        Ok(last_client_id)
    }

    async fn poll_once_with_timeout(
        &self,
        account_id: &str,
        timeout: Duration,
    ) -> Result<PollOutcome> {
        let account = self.load_attached_account(account_id).await?;
        let sync_buf = self.load_saved_sync_buf(account_id)?;
        let response = self
            .gateway
            .get_updates(
                &account.base_url,
                Some(&account.token),
                sync_buf.as_deref(),
                Some(timeout),
            )
            .await?;
        self.handle_get_updates_response(account_id, response).await
    }

    async fn handle_get_updates_response(
        &self,
        account_id: &str,
        response: GetUpdatesResp,
    ) -> Result<PollOutcome> {
        let next_timeout = poll_timeout_from_ms(response.longpolling_timeout_ms);
        self.save_next_sync_buf(account_id, response.get_updates_buf.as_deref())?;

        if is_protocol_error(response.ret, response.errcode) {
            let errcode = response.errcode.or(response.ret);
            if errcode == Some(SESSION_EXPIRED_ERRCODE) {
                self.session_pauses.pause(account_id);
                let remaining = self
                    .session_pauses
                    .remaining(account_id)
                    .unwrap_or_else(|| self.session_pauses.pause_duration());
                return Ok(PollOutcome {
                    events: vec![InboundEvent::SessionPaused {
                        account_id: account_id.to_string(),
                        remaining,
                    }],
                    next_timeout,
                });
            }
            return Ok(PollOutcome {
                events: vec![InboundEvent::ProtocolError {
                    account_id: account_id.to_string(),
                    ret: response.ret,
                    errcode: response.errcode,
                    errmsg: response.errmsg,
                }],
                next_timeout,
            });
        }

        self.cleanup_pending_inbound_messages();
        let mut events = Vec::new();
        for message in response.msgs {
            let from_user_id = message.from_user_id.clone().unwrap_or_default();
            self.save_context_token(account_id, &from_user_id, message.context_token.as_deref())?;
            if let Some(message) = self.normalize_inbound_message(account_id, message).await? {
                events.push(InboundEvent::Message(message));
            }
        }

        Ok(PollOutcome {
            events,
            next_timeout,
        })
    }

    fn load_saved_sync_buf(&self, account_id: &str) -> Result<Option<String>> {
        match self.poll_cursor_store.as_ref() {
            Some(store) => store.load_sync_buf(account_id),
            None => Ok(None),
        }
    }

    fn save_next_sync_buf(&self, account_id: &str, sync_buf: Option<&str>) -> Result<()> {
        let Some(sync_buf) = sync_buf.filter(|value| !value.is_empty()) else {
            return Ok(());
        };
        let Some(store) = self.poll_cursor_store.as_ref() else {
            return Ok(());
        };
        store.save_sync_buf(account_id, sync_buf)
    }

    fn save_context_token(
        &self,
        account_id: &str,
        user_id: &str,
        context_token: Option<&str>,
    ) -> Result<()> {
        let Some(context_token) = context_token else {
            return Ok(());
        };
        let Some(store) = self.context_token_store.as_ref() else {
            return Ok(());
        };
        store.save_context_token(account_id, user_id, context_token)
    }

    async fn normalize_inbound_message(
        &self,
        account_id: &str,
        message: WeixinMessage,
    ) -> Result<Option<InboundMessage>> {
        if !is_inbound_message_completed(&message) {
            self.upsert_pending_inbound_message(account_id, message);
            return Ok(None);
        }

        let key = pending_inbound_key(account_id, &message);
        self.pending_inbound_messages.lock().remove(&key);
        Ok(Some(self.build_inbound_message(account_id, message).await))
    }

    fn upsert_pending_inbound_message(&self, account_id: &str, message: WeixinMessage) {
        let now = Instant::now();
        let key = pending_inbound_key(account_id, &message);
        let mut pending = self.pending_inbound_messages.lock();
        match pending.entry(key) {
            Entry::Occupied(mut entry) => {
                entry.get_mut().last_seen_at = now;
            }
            Entry::Vacant(entry) => {
                entry.insert(PendingInboundEntry {
                    first_seen_at: now,
                    last_seen_at: now,
                });
            }
        }
    }

    fn cleanup_pending_inbound_messages(&self) {
        let now = Instant::now();
        self.pending_inbound_messages.lock().retain(|_, entry| {
            let age = now.saturating_duration_since(entry.last_seen_at);
            let lifetime = now.saturating_duration_since(entry.first_seen_at);
            age <= PENDING_INBOUND_TTL && lifetime <= PENDING_INBOUND_TTL
        });
    }

    async fn send_single_message(
        &self,
        account: &StoredAccount,
        to_user_id: &str,
        context_token: Option<String>,
        item_list: Vec<MessageItem>,
    ) -> Result<String> {
        let client_id = uuid::Uuid::new_v4().simple().to_string();
        self.gateway
            .send_message(
                &account.base_url,
                Some(&account.token),
                build_bot_message(
                    to_user_id.to_string(),
                    client_id.clone(),
                    context_token,
                    item_list,
                ),
                None,
            )
            .await?;
        Ok(client_id)
    }

    async fn build_inbound_message(
        &self,
        account_id: &str,
        message: WeixinMessage,
    ) -> InboundMessage {
        let from_user_id = message.from_user_id.clone().unwrap_or_default();
        let to_user_id = message.to_user_id.clone().unwrap_or_default();
        let normalized = inbound::normalize_inbound_message(&message);
        let media = self
            .resolve_inbound_media(account_id, &message, normalized.media)
            .await;

        InboundMessage {
            account_id: account_id.to_string(),
            from_user_id,
            to_user_id,
            body: normalized.body,
            media,
            context_token: message.context_token.clone(),
            raw: message,
        }
    }

    async fn resolve_inbound_media(
        &self,
        account_id: &str,
        message: &WeixinMessage,
        selected_media: Vec<inbound::SelectedInboundMedia>,
    ) -> Vec<InboundMedia> {
        let client = self.gateway.http_client();
        let mut resolved = Vec::with_capacity(selected_media.len());

        for (media_index, selected) in selected_media.into_iter().enumerate() {
            let mut media = selected.media.clone();
            media.payload = self
                .resolve_inbound_media_payload(&client, account_id, message, media_index, &selected)
                .await
                .unwrap_or(inbound::InboundMediaPayload::Deferred);
            resolved.push(media);
        }

        resolved
    }

    async fn resolve_inbound_media_payload(
        &self,
        client: &reqwest::Client,
        account_id: &str,
        message: &WeixinMessage,
        media_index: usize,
        selected: &inbound::SelectedInboundMedia,
    ) -> Result<inbound::InboundMediaPayload> {
        if self.inbound_media_handler.is_none()
            && matches!(self.inbound_media_policy, InboundMediaPolicy::SkipDownload)
        {
            return Ok(inbound::InboundMediaPayload::Deferred);
        }

        let bytes = match download_inbound_media(client, &self.cdn_base_url, selected).await {
            Ok(bytes) => bytes,
            Err(_) => return Ok(inbound::InboundMediaPayload::Deferred),
        };

        if let Some(handler) = self.inbound_media_handler.as_ref() {
            let request = InboundMediaHandleRequest {
                account_id: account_id.to_string(),
                message_id: message.message_id,
                media_index,
                media: selected.media.clone(),
                bytes: bytes.clone(),
            };
            return match handler.handle_media(request).await {
                Ok(payload) => Ok(payload),
                Err(_) => Ok(inbound::InboundMediaPayload::Deferred),
            };
        }

        persist_inbound_media(&selected.media, &bytes, &self.inbound_media_policy)
            .await
            .or(Ok(inbound::InboundMediaPayload::Deferred))
    }
}

struct PollOutcome {
    events: Vec<InboundEvent>,
    next_timeout: Option<Duration>,
}

const PENDING_INBOUND_TTL: Duration = Duration::from_secs(5 * 60);

#[derive(Debug)]
struct PendingInboundEntry {
    first_seen_at: Instant,
    last_seen_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PendingInboundKey {
    account_id: String,
    identity: PendingInboundIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PendingInboundIdentity {
    MessageId(i64),
    ClientId(String),
    Composite {
        from_user_id: String,
        to_user_id: String,
        session_id: Option<String>,
        seq: Option<i64>,
        create_time_ms: Option<i64>,
    },
}

fn build_uploaded_message_item(
    media_type: UploadMediaType,
    uploaded: &UploadedFileInfo,
    path: &Path,
) -> Result<MessageItem> {
    match media_type {
        UploadMediaType::Image => build_image_item(uploaded),
        UploadMediaType::Video => build_video_item(uploaded),
        UploadMediaType::File | UploadMediaType::Voice => {
            build_file_item(uploaded, attachment_file_name(path))
        }
    }
}

fn outbound_message_items(text: String, items: Vec<MessageItem>) -> Vec<MessageItem> {
    let mut batch = text_message_items(text);
    batch.extend(items);
    batch
}

fn has_incomplete_items(items: &[MessageItem]) -> bool {
    items.iter().any(|item| item.is_completed == Some(false))
}

fn is_inbound_message_completed(message: &WeixinMessage) -> bool {
    message.message_state != Some(MessageState::Generating)
        && !has_incomplete_items(&message.item_list)
}

fn pending_inbound_key(account_id: &str, message: &WeixinMessage) -> PendingInboundKey {
    let identity = if let Some(message_id) = message.message_id {
        PendingInboundIdentity::MessageId(message_id)
    } else if let Some(client_id) = message
        .client_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        PendingInboundIdentity::ClientId(client_id.to_string())
    } else {
        PendingInboundIdentity::Composite {
            from_user_id: message.from_user_id.clone().unwrap_or_default(),
            to_user_id: message.to_user_id.clone().unwrap_or_default(),
            session_id: message.session_id.clone(),
            seq: message.seq,
            create_time_ms: message.create_time_ms,
        }
    };

    PendingInboundKey {
        account_id: account_id.to_string(),
        identity,
    }
}

fn text_message_items(text: impl Into<String>) -> Vec<MessageItem> {
    let text = text.into();
    if text.is_empty() {
        Vec::new()
    } else {
        vec![build_text_message_item(text)]
    }
}

fn build_text_message_item(text: String) -> MessageItem {
    MessageItem {
        kind: Some(MessageItemType::Text),
        text_item: Some(TextItem { text: Some(text) }),
        ..Default::default()
    }
}

fn build_bot_message(
    to_user_id: String,
    client_id: String,
    context_token: Option<String>,
    item_list: Vec<MessageItem>,
) -> SendMessageReq {
    SendMessageReq {
        msg: Some(WeixinMessage {
            from_user_id: Some(String::new()),
            to_user_id: Some(to_user_id),
            client_id: Some(client_id),
            message_type: Some(MessageType::Bot),
            message_state: Some(MessageState::Finish),
            item_list,
            context_token,
            ..Default::default()
        }),
    }
}

fn attachment_file_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(DEFAULT_ATTACHMENT_FILE_NAME)
}

fn poll_timeout_from_ms(timeout_ms: Option<u64>) -> Option<Duration> {
    timeout_ms.map(Duration::from_millis)
}

fn unknown_login_session_error(session_key: &str) -> Error {
    Error::InvalidInput(format!("unknown login session `{session_key}`"))
}

fn use_state_dir_store(
    store: Arc<FsStateStore>,
    credential_store: &mut Option<Arc<dyn CredentialStore>>,
    poll_cursor_store: &mut Option<Arc<dyn PollCursorStore>>,
    context_token_store: &mut Option<Arc<dyn ContextTokenStore>>,
) {
    if credential_store.is_none() {
        *credential_store = Some(store.clone());
    }
    if poll_cursor_store.is_none() {
        *poll_cursor_store = Some(store.clone());
    }
    if context_token_store.is_none() {
        *context_token_store = Some(store);
    }
}

fn now_rfc3339ish() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{now}")
}
