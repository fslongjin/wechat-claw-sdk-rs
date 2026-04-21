use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::protocol::types::{QrCodeResponse, QrLoginStatus, QrStatusResponse};

pub const DEFAULT_ILINK_BOT_TYPE: &str = "3";
pub const DEFAULT_LOGIN_TTL: Duration = Duration::from_secs(5 * 60);
pub const MAX_QR_REFRESH_COUNT: usize = 3;

#[derive(Debug, Clone)]
pub struct QrLoginStart {
    pub session_key: String,
    pub qrcode: String,
    pub qrcode_url: String,
}

#[derive(Debug, Clone)]
pub struct QrLoginResult {
    pub account_id: String,
    pub token: Option<String>,
    pub base_url: Option<String>,
    pub user_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct QrWaitOptions {
    pub timeout: Duration,
}

impl Default for QrWaitOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(8 * 60),
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveLogin {
    qrcode: String,
    qrcode_url: String,
    started_at: Instant,
    current_poll_base_url: String,
}

#[derive(Debug)]
pub struct QrLoginManager {
    ttl: Duration,
    active: Mutex<HashMap<String, ActiveLogin>>,
}

impl Default for QrLoginManager {
    fn default() -> Self {
        Self::new(DEFAULT_LOGIN_TTL)
    }
}

impl QrLoginManager {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            active: Mutex::new(HashMap::new()),
        }
    }

    pub fn purge_expired(&self) {
        let ttl = self.ttl;
        self.active
            .lock()
            .retain(|_, login| login.started_at.elapsed() < ttl);
    }

    pub fn start(
        &self,
        session_key: Option<String>,
        qr_base_url: &str,
        response: QrCodeResponse,
    ) -> Result<QrLoginStart> {
        let (qrcode, qrcode_url) = parse_qr_code_response(
            response,
            "get_bot_qrcode returned empty qrcode",
            "get_bot_qrcode returned empty qrcode_img_content",
        )?;
        let session_key = session_key.unwrap_or_else(|| Uuid::new_v4().to_string());
        self.purge_expired();
        self.active.lock().insert(
            session_key.clone(),
            ActiveLogin {
                qrcode: qrcode.clone(),
                qrcode_url: qrcode_url.clone(),
                started_at: Instant::now(),
                current_poll_base_url: qr_base_url.to_string(),
            },
        );
        Ok(QrLoginStart {
            session_key,
            qrcode,
            qrcode_url,
        })
    }

    pub fn current_qrcode(&self, session_key: &str) -> Option<String> {
        self.active
            .lock()
            .get(session_key)
            .map(|login| login.qrcode.clone())
    }

    pub fn current_qrcode_url(&self, session_key: &str) -> Option<String> {
        self.active
            .lock()
            .get(session_key)
            .map(|login| login.qrcode_url.clone())
    }

    pub fn current_poll_base_url(&self, session_key: &str) -> Option<String> {
        self.active
            .lock()
            .get(session_key)
            .map(|login| login.current_poll_base_url.clone())
    }

    pub fn is_fresh(&self, session_key: &str) -> bool {
        self.active
            .lock()
            .get(session_key)
            .map(|login| login.started_at.elapsed() < self.ttl)
            .unwrap_or(false)
    }

    pub fn set_poll_base_url(&self, session_key: &str, base_url: String) -> Result<()> {
        let mut active = self.active.lock();
        let login = active
            .get_mut(session_key)
            .ok_or_else(|| Error::InvalidInput(format!("unknown login session `{session_key}`")))?;
        login.current_poll_base_url = base_url;
        Ok(())
    }

    pub fn replace_qrcode(
        &self,
        session_key: &str,
        response: QrCodeResponse,
    ) -> Result<QrLoginStart> {
        let (qrcode, qrcode_url) = parse_qr_code_response(
            response,
            "refreshed qrcode is empty",
            "refreshed qrcode_img_content is empty",
        )?;
        let mut active = self.active.lock();
        let login = active
            .get_mut(session_key)
            .ok_or_else(|| Error::InvalidInput(format!("unknown login session `{session_key}`")))?;
        login.qrcode = qrcode.clone();
        login.qrcode_url = qrcode_url.clone();
        login.started_at = Instant::now();
        Ok(QrLoginStart {
            session_key: session_key.to_string(),
            qrcode,
            qrcode_url,
        })
    }

    pub fn remove(&self, session_key: &str) {
        self.active.lock().remove(session_key);
    }

    pub fn interpret_status(response: &QrStatusResponse) -> QrLoginStatus {
        response.status.unwrap_or(QrLoginStatus::Wait)
    }

    pub fn ensure_session_exists(&self, session_key: &str) -> Result<()> {
        if self.active.lock().contains_key(session_key) {
            return Ok(());
        }
        Err(Error::InvalidInput(format!(
            "there is no active QR login session `{session_key}`"
        )))
    }
}

fn parse_qr_code_response(
    response: QrCodeResponse,
    missing_qrcode_message: &'static str,
    missing_qrcode_url_message: &'static str,
) -> Result<(String, String)> {
    let qrcode = response
        .qrcode
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| Error::InvalidResponse(missing_qrcode_message.to_string()))?;
    let qrcode_url = response
        .qrcode_img_content
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| Error::InvalidResponse(missing_qrcode_url_message.to_string()))?;
    Ok((qrcode, qrcode_url))
}
