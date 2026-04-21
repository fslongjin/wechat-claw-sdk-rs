use std::time::Duration;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),

    #[error("failed to decode JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("URL parse error: {0}")]
    Url(#[from] url::ParseError),

    #[error("{label} returned HTTP {status}: {body}")]
    HttpStatus {
        label: &'static str,
        status: u16,
        body: String,
    },

    #[error("{label} returned protocol error ret={ret:?} errcode={errcode:?} errmsg={errmsg:?}")]
    Protocol {
        label: &'static str,
        ret: Option<i32>,
        errcode: Option<i32>,
        errmsg: Option<String>,
    },

    #[error("missing persisted account `{account_id}`")]
    MissingAccount { account_id: String },

    #[error("missing configured {store} for {operation}")]
    MissingStore {
        store: &'static str,
        operation: &'static str,
    },

    #[error("session paused for account `{account_id}` ({remaining:?} remaining)")]
    SessionPaused {
        account_id: String,
        remaining: Duration,
    },

    #[error("invalid response: {0}")]
    InvalidResponse(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("state store error: {0}")]
    State(String),

    #[error("unsupported media type for `{0}`")]
    UnsupportedMedia(String),
}
