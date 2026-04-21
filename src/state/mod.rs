use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

mod fs;

pub use fs::FsStateStore;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AccountRecord {
    pub token: Option<String>,
    pub base_url: Option<String>,
    pub user_id: Option<String>,
    pub saved_at: Option<String>,
}

pub trait CredentialStore: Send + Sync {
    fn save_account(&self, account_id: &str, update: AccountRecord) -> Result<()>;
    fn load_account(&self, account_id: &str) -> Result<Option<AccountRecord>>;
    fn remove_account(&self, account_id: &str) -> Result<()>;
    fn list_account_ids(&self) -> Result<Vec<String>>;
}

pub trait PollCursorStore: Send + Sync {
    fn save_sync_buf(&self, account_id: &str, buf: &str) -> Result<()>;
    fn load_sync_buf(&self, account_id: &str) -> Result<Option<String>>;
}

pub trait ContextTokenStore: Send + Sync {
    fn save_context_token(&self, account_id: &str, user_id: &str, token: &str) -> Result<()>;
    fn load_context_token(&self, account_id: &str, user_id: &str) -> Result<Option<String>>;
    fn clear_context_tokens(&self, account_id: &str) -> Result<()>;
    fn find_account_ids_by_context_token(
        &self,
        account_ids: &[String],
        user_id: &str,
    ) -> Result<Vec<String>>;
}

pub trait StateStore: CredentialStore + PollCursorStore + ContextTokenStore {}

impl<T> StateStore for T where T: CredentialStore + PollCursorStore + ContextTokenStore + ?Sized {}

#[derive(Debug, Default)]
pub struct MemoryStateStore {
    inner: RwLock<MemoryState>,
}

#[derive(Debug, Default)]
struct MemoryState {
    accounts: HashMap<String, AccountRecord>,
    sync_bufs: HashMap<String, String>,
    context_tokens: HashMap<String, HashMap<String, String>>,
}

impl MemoryStateStore {
    pub fn new() -> Self {
        Self::default()
    }
}

pub(crate) fn merge_account_record(
    existing: Option<AccountRecord>,
    update: AccountRecord,
) -> AccountRecord {
    let mut merged = existing.unwrap_or_default();
    let AccountRecord {
        token,
        base_url,
        user_id,
        saved_at,
    } = update;
    if let Some(token) = token {
        merged.token = Some(token);
    }
    if let Some(base_url) = base_url {
        merged.base_url = Some(base_url);
    }
    if let Some(user_id) = user_id {
        merged.user_id = Some(user_id);
    }
    merged.saved_at = saved_at;
    merged
}

impl CredentialStore for MemoryStateStore {
    fn save_account(&self, account_id: &str, update: AccountRecord) -> Result<()> {
        let mut guard = self.inner.write();
        let merged = merge_account_record(guard.accounts.get(account_id).cloned(), update);
        guard.accounts.insert(account_id.to_string(), merged);
        Ok(())
    }

    fn load_account(&self, account_id: &str) -> Result<Option<AccountRecord>> {
        Ok(self.inner.read().accounts.get(account_id).cloned())
    }

    fn remove_account(&self, account_id: &str) -> Result<()> {
        let mut guard = self.inner.write();
        guard.accounts.remove(account_id);
        guard.sync_bufs.remove(account_id);
        guard.context_tokens.remove(account_id);
        Ok(())
    }

    fn list_account_ids(&self) -> Result<Vec<String>> {
        Ok(self.inner.read().accounts.keys().cloned().collect())
    }
}

impl PollCursorStore for MemoryStateStore {
    fn save_sync_buf(&self, account_id: &str, buf: &str) -> Result<()> {
        self.inner
            .write()
            .sync_bufs
            .insert(account_id.to_string(), buf.to_string());
        Ok(())
    }

    fn load_sync_buf(&self, account_id: &str) -> Result<Option<String>> {
        Ok(self.inner.read().sync_bufs.get(account_id).cloned())
    }
}

impl ContextTokenStore for MemoryStateStore {
    fn save_context_token(&self, account_id: &str, user_id: &str, token: &str) -> Result<()> {
        self.inner
            .write()
            .context_tokens
            .entry(account_id.to_string())
            .or_default()
            .insert(user_id.to_string(), token.to_string());
        Ok(())
    }

    fn load_context_token(&self, account_id: &str, user_id: &str) -> Result<Option<String>> {
        Ok(self
            .inner
            .read()
            .context_tokens
            .get(account_id)
            .and_then(|tokens| tokens.get(user_id))
            .cloned())
    }

    fn clear_context_tokens(&self, account_id: &str) -> Result<()> {
        self.inner.write().context_tokens.remove(account_id);
        Ok(())
    }

    fn find_account_ids_by_context_token(
        &self,
        account_ids: &[String],
        user_id: &str,
    ) -> Result<Vec<String>> {
        let guard = self.inner.read();
        Ok(account_ids
            .iter()
            .filter(|account_id| {
                guard
                    .context_tokens
                    .get(account_id.as_str())
                    .is_some_and(|tokens| tokens.contains_key(user_id))
            })
            .cloned()
            .collect())
    }
}

pub fn shared_state_store<T>(store: T) -> Arc<dyn StateStore>
where
    T: StateStore + 'static,
{
    Arc::new(store)
}

pub fn shared_credential_store<T>(store: T) -> Arc<dyn CredentialStore>
where
    T: CredentialStore + 'static,
{
    Arc::new(store)
}

pub fn shared_poll_cursor_store<T>(store: T) -> Arc<dyn PollCursorStore>
where
    T: PollCursorStore + 'static,
{
    Arc::new(store)
}

pub fn shared_context_token_store<T>(store: T) -> Arc<dyn ContextTokenStore>
where
    T: ContextTokenStore + 'static,
{
    Arc::new(store)
}

pub fn resolve_state_dir_from_env() -> Result<PathBuf> {
    first_non_empty_env_var(["WEIXIN_CLAW_STATE_DIR"])
        .map(PathBuf::from)
        .ok_or_else(|| Error::State("WEIXIN_CLAW_STATE_DIR is missing".to_string()))
}

fn first_non_empty_env_var<const N: usize>(keys: [&str; N]) -> Option<String> {
    for key in keys {
        let Some(value) = std::env::var_os(key) else {
            continue;
        };
        let trimmed = value.to_string_lossy().trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    None
}
