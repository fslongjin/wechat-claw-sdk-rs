use std::time::Duration;

use base64::Engine;
use reqwest::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use url::Url;

use crate::error::{Error, Result};
use crate::protocol::types::{
    BaseInfo, GetConfigResp, GetUpdatesResp, GetUploadUrlReq, GetUploadUrlResp, QrCodeResponse,
    QrStatusResponse, SendMessageReq, SendTypingReq,
};

const DEFAULT_APP_ID: &str = "bot";

#[derive(Debug, Clone)]
pub struct TimeoutConfig {
    pub long_poll: Duration,
    pub api: Duration,
    pub config: Duration,
    pub qr_long_poll: Duration,
}

impl Default for TimeoutConfig {
    fn default() -> Self {
        Self {
            long_poll: Duration::from_secs(35),
            api: Duration::from_secs(15),
            config: Duration::from_secs(10),
            qr_long_poll: Duration::from_secs(35),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProtocolMetadata {
    pub app_id: String,
    pub channel_version: String,
    pub app_client_version: u32,
    pub route_tag: Option<String>,
}

impl Default for ProtocolMetadata {
    fn default() -> Self {
        let channel_version = env!("CARGO_PKG_VERSION").to_string();
        Self {
            app_id: DEFAULT_APP_ID.to_string(),
            app_client_version: build_client_version(&channel_version),
            channel_version,
            route_tag: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WeixinGateway {
    client: reqwest::Client,
    metadata: ProtocolMetadata,
    timeouts: TimeoutConfig,
}

impl Default for WeixinGateway {
    fn default() -> Self {
        Self::new(ProtocolMetadata::default(), TimeoutConfig::default())
            .expect("default gateway construction should not fail")
    }
}

impl WeixinGateway {
    pub fn new(metadata: ProtocolMetadata, timeouts: TimeoutConfig) -> Result<Self> {
        let client = reqwest::Client::builder().build()?;
        Ok(Self {
            client,
            metadata,
            timeouts,
        })
    }

    pub fn metadata(&self) -> &ProtocolMetadata {
        &self.metadata
    }

    pub fn timeouts(&self) -> &TimeoutConfig {
        &self.timeouts
    }

    pub fn build_base_info(&self) -> BaseInfo {
        BaseInfo {
            channel_version: Some(self.metadata.channel_version.clone()),
        }
    }

    pub(crate) fn http_client(&self) -> reqwest::Client {
        self.client.clone()
    }

    pub async fn get_updates(
        &self,
        base_url: &str,
        token: Option<&str>,
        get_updates_buf: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<GetUpdatesResp> {
        let buf = get_updates_buf.unwrap_or("").to_string();
        let body = json!({
            "get_updates_buf": buf,
            "base_info": self.build_base_info(),
        });
        match self
            .post_json::<GetUpdatesResp>(
                "getUpdates",
                base_url,
                "ilink/bot/getupdates",
                token,
                body,
                timeout.unwrap_or(self.timeouts.long_poll),
            )
            .await
        {
            Ok(resp) => Ok(resp),
            Err(Error::Request(err)) if err.is_timeout() => Ok(GetUpdatesResp {
                ret: Some(0),
                msgs: Vec::new(),
                get_updates_buf: Some(buf),
                ..Default::default()
            }),
            Err(other) => Err(other),
        }
    }

    pub async fn get_upload_url(
        &self,
        base_url: &str,
        token: Option<&str>,
        req: GetUploadUrlReq,
        timeout: Option<Duration>,
    ) -> Result<GetUploadUrlResp> {
        let body = merge_base_info(req, self.build_base_info())?;
        self.post_json(
            "getUploadUrl",
            base_url,
            "ilink/bot/getuploadurl",
            token,
            body,
            timeout.unwrap_or(self.timeouts.api),
        )
        .await
    }

    pub async fn send_message(
        &self,
        base_url: &str,
        token: Option<&str>,
        req: SendMessageReq,
        timeout: Option<Duration>,
    ) -> Result<()> {
        let body = merge_base_info(req, self.build_base_info())?;
        self.post_empty(
            "sendMessage",
            base_url,
            "ilink/bot/sendmessage",
            token,
            body,
            timeout.unwrap_or(self.timeouts.api),
        )
        .await
    }

    pub async fn get_config(
        &self,
        base_url: &str,
        token: Option<&str>,
        ilink_user_id: &str,
        context_token: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<GetConfigResp> {
        let body = json!({
            "ilink_user_id": ilink_user_id,
            "context_token": context_token,
            "base_info": self.build_base_info(),
        });
        self.post_json(
            "getConfig",
            base_url,
            "ilink/bot/getconfig",
            token,
            body,
            timeout.unwrap_or(self.timeouts.config),
        )
        .await
    }

    pub async fn send_typing(
        &self,
        base_url: &str,
        token: Option<&str>,
        req: SendTypingReq,
        timeout: Option<Duration>,
    ) -> Result<()> {
        let body = merge_base_info(req, self.build_base_info())?;
        self.post_empty(
            "sendTyping",
            base_url,
            "ilink/bot/sendtyping",
            token,
            body,
            timeout.unwrap_or(self.timeouts.config),
        )
        .await
    }

    pub async fn fetch_qr_code(&self, qr_base_url: &str, bot_type: &str) -> Result<QrCodeResponse> {
        let endpoint = format!(
            "ilink/bot/get_bot_qrcode?bot_type={}",
            encode_query_value(bot_type)
        );
        self.get_json("fetchQRCode", qr_base_url, &endpoint, None)
            .await
    }

    pub async fn poll_qr_status(&self, base_url: &str, qrcode: &str) -> Result<QrStatusResponse> {
        let endpoint = format!(
            "ilink/bot/get_qrcode_status?qrcode={}",
            encode_query_value(qrcode)
        );
        match self
            .get_json::<QrStatusResponse>(
                "pollQRStatus",
                base_url,
                &endpoint,
                Some(self.timeouts.qr_long_poll),
            )
            .await
        {
            Ok(resp) => Ok(resp),
            Err(Error::Request(err)) if err.is_timeout() => Ok(QrStatusResponse::default()),
            Err(Error::HttpStatus { .. }) => Ok(QrStatusResponse::default()),
            Err(other) => Err(other),
        }
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        label: &'static str,
        base_url: &str,
        endpoint: &str,
        timeout: Option<Duration>,
    ) -> Result<T> {
        let url = build_url(base_url, endpoint)?;
        let response = self
            .client
            .request(Method::GET, url)
            .headers(self.build_common_headers()?)
            .timeout(timeout.unwrap_or(self.timeouts.api))
            .send()
            .await?;
        read_json_response(label, response).await
    }

    async fn post_json<T: DeserializeOwned>(
        &self,
        label: &'static str,
        base_url: &str,
        endpoint: &str,
        token: Option<&str>,
        body: Value,
        timeout: Duration,
    ) -> Result<T> {
        let response = self
            .send_post(base_url, endpoint, token, body, timeout)
            .await?;
        read_json_response(label, response).await
    }

    async fn post_empty(
        &self,
        label: &'static str,
        base_url: &str,
        endpoint: &str,
        token: Option<&str>,
        body: Value,
        timeout: Duration,
    ) -> Result<()> {
        let response = self
            .send_post(base_url, endpoint, token, body, timeout)
            .await?;
        read_empty_response(label, response).await
    }

    async fn send_post(
        &self,
        base_url: &str,
        endpoint: &str,
        token: Option<&str>,
        body: Value,
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        let url = build_url(base_url, endpoint)?;
        let body_text = serde_json::to_string(&body)?;
        Ok(self
            .client
            .request(Method::POST, url)
            .headers(self.build_post_headers(token, &body_text)?)
            .body(body_text)
            .timeout(timeout)
            .send()
            .await?)
    }

    fn build_common_headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("ilink-app-id"),
            HeaderValue::from_str(&self.metadata.app_id)
                .map_err(|err| Error::InvalidInput(format!("invalid iLink-App-Id: {err}")))?,
        );
        headers.insert(
            HeaderName::from_static("ilink-app-clientversion"),
            HeaderValue::from_str(&self.metadata.app_client_version.to_string()).map_err(
                |err| Error::InvalidInput(format!("invalid iLink-App-ClientVersion: {err}")),
            )?,
        );
        if let Some(route_tag) = &self.metadata.route_tag {
            headers.insert(
                HeaderName::from_static("skroutetag"),
                HeaderValue::from_str(route_tag)
                    .map_err(|err| Error::InvalidInput(format!("invalid SKRouteTag: {err}")))?,
            );
        }
        Ok(headers)
    }

    fn build_post_headers(&self, token: Option<&str>, body: &str) -> Result<HeaderMap> {
        let mut headers = self.build_common_headers()?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("authorizationtype"),
            HeaderValue::from_static("ilink_bot_token"),
        );
        headers.insert(
            HeaderName::from_static("x-wechat-uin"),
            HeaderValue::from_str(&random_wechat_uin())
                .map_err(|err| Error::InvalidInput(format!("invalid X-WECHAT-UIN: {err}")))?,
        );
        headers.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&body.len().to_string())
                .map_err(|err| Error::InvalidInput(format!("invalid Content-Length: {err}")))?,
        );
        if let Some(token) = token.filter(|token| !token.trim().is_empty()) {
            let value = format!("Bearer {}", token.trim());
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(&value)
                    .map_err(|err| Error::InvalidInput(format!("invalid Authorization: {err}")))?,
            );
        }
        Ok(headers)
    }
}

fn build_url(base_url: &str, endpoint: &str) -> Result<Url> {
    let mut url = base_url.to_string();
    if !url.ends_with('/') {
        url.push('/');
    }
    let base = Url::parse(&url)?;
    Ok(base.join(endpoint)?)
}

async fn read_empty_response(label: &'static str, response: reqwest::Response) -> Result<()> {
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(Error::HttpStatus {
            label,
            status: status.as_u16(),
            body,
        });
    }
    Ok(())
}

async fn read_json_response<T: DeserializeOwned>(
    label: &'static str,
    response: reqwest::Response,
) -> Result<T> {
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        return Err(Error::HttpStatus {
            label,
            status: status.as_u16(),
            body,
        });
    }
    Ok(serde_json::from_str(&body)?)
}

fn merge_base_info<T: serde::Serialize>(payload: T, base_info: BaseInfo) -> Result<Value> {
    let mut value = serde_json::to_value(payload)?;
    let map = value.as_object_mut().ok_or_else(|| {
        Error::InvalidInput("payload must serialize to a JSON object".to_string())
    })?;
    map.insert("base_info".to_string(), serde_json::to_value(base_info)?);
    Ok(value)
}

fn encode_query_value(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

pub fn build_client_version(version: &str) -> u32 {
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let major = parts.next().unwrap_or(0) & 0xff;
    let minor = parts.next().unwrap_or(0) & 0xff;
    let patch = parts.next().unwrap_or(0) & 0xff;
    (major << 16) | (minor << 8) | patch
}

pub fn random_wechat_uin() -> String {
    let value = rand::random::<u32>();
    let decimal = value.to_string();
    base64::engine::general_purpose::STANDARD.encode(decimal.as_bytes())
}

pub fn is_protocol_error(ret: Option<i32>, errcode: Option<i32>) -> bool {
    matches!(ret, Some(value) if value != 0) || matches!(errcode, Some(value) if value != 0)
}

pub fn ensure_protocol_ok(
    label: &'static str,
    ret: Option<i32>,
    errcode: Option<i32>,
    errmsg: Option<&str>,
) -> Result<()> {
    if is_protocol_error(ret, errcode) {
        return Err(Error::Protocol {
            label,
            ret,
            errcode,
            errmsg: errmsg.map(ToOwned::to_owned),
        });
    }
    Ok(())
}

pub fn is_retryable_status(status: StatusCode) -> bool {
    status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS
}
