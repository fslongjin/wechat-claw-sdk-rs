use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::state::{
    AccountRecord, ContextTokenStore, CredentialStore, PollCursorStore, merge_account_record,
    resolve_state_dir_from_env,
};

const SDK_STATE_DIR_NAME: &str = "weixin-claw-sdk";

#[derive(Debug, Clone)]
pub struct FsStateStore {
    root: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SyncBufData {
    get_updates_buf: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ContextTokenMap {
    tokens: std::collections::HashMap<String, String>,
}

impl FsStateStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn from_env() -> Result<Self> {
        Ok(Self::new(resolve_state_dir_from_env()?))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn sdk_root(&self) -> PathBuf {
        self.root.join(SDK_STATE_DIR_NAME)
    }

    fn accounts_dir(&self) -> PathBuf {
        self.sdk_root().join("accounts")
    }

    fn context_dir(&self) -> PathBuf {
        self.sdk_root().join("context")
    }

    fn account_path(&self, account_id: &str) -> PathBuf {
        self.accounts_dir().join(format!("{account_id}.json"))
    }

    fn sync_buf_path(&self, account_id: &str) -> PathBuf {
        self.accounts_dir().join(format!("{account_id}.sync.json"))
    }

    fn context_token_path(&self, account_id: &str) -> PathBuf {
        self.context_dir().join(format!("{account_id}.json"))
    }

    fn accounts_index_path(&self) -> PathBuf {
        self.sdk_root().join("accounts.json")
    }

    fn ensure_parent(path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(())
    }

    fn read_json<T: for<'de> Deserialize<'de>>(&self, path: &Path) -> Result<Option<T>> {
        match fs::read_to_string(path) {
            Ok(raw) => Ok(Some(serde_json::from_str::<T>(&raw)?)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn write_json<T: Serialize>(&self, path: &Path, value: &T) -> Result<()> {
        Self::ensure_parent(path)?;
        let body = serde_json::to_vec(value)?;
        fs::write(path, body)?;
        Ok(())
    }

    fn read_account_index(&self) -> Result<Vec<String>> {
        let path = self.accounts_index_path();
        Ok(match self.read_json::<Vec<String>>(&path)? {
            Some(ids) => ids.into_iter().filter(|id| !id.trim().is_empty()).collect(),
            None => Vec::new(),
        })
    }

    fn remove_file_if_exists(path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn remember_account_id(&self, account_id: &str) -> Result<()> {
        let path = self.accounts_index_path();
        let mut ids = self.read_account_index()?;
        if !ids.iter().any(|id| id == account_id) {
            ids.push(account_id.to_string());
        }
        self.write_json(&path, &ids)
    }

    fn forget_account_id(&self, account_id: &str) -> Result<()> {
        let path = self.accounts_index_path();
        let mut ids = self.read_account_index()?;
        ids.retain(|id| id != account_id);
        self.write_json(&path, &ids)
    }
}

impl CredentialStore for FsStateStore {
    fn save_account(&self, account_id: &str, update: AccountRecord) -> Result<()> {
        let existing = self.load_account(account_id)?;
        let merged = merge_account_record(existing, update);
        self.write_json(&self.account_path(account_id), &merged)?;
        self.remember_account_id(account_id)?;
        Ok(())
    }

    fn load_account(&self, account_id: &str) -> Result<Option<AccountRecord>> {
        self.read_json(&self.account_path(account_id))
    }

    fn remove_account(&self, account_id: &str) -> Result<()> {
        Self::remove_file_if_exists(&self.account_path(account_id))?;
        Self::remove_file_if_exists(&self.sync_buf_path(account_id))?;
        Self::remove_file_if_exists(&self.context_token_path(account_id))?;
        self.forget_account_id(account_id)?;
        Ok(())
    }

    fn list_account_ids(&self) -> Result<Vec<String>> {
        self.read_account_index()
    }
}

impl PollCursorStore for FsStateStore {
    fn save_sync_buf(&self, account_id: &str, buf: &str) -> Result<()> {
        self.write_json(
            &self.sync_buf_path(account_id),
            &SyncBufData {
                get_updates_buf: buf.to_string(),
            },
        )
    }

    fn load_sync_buf(&self, account_id: &str) -> Result<Option<String>> {
        Ok(self
            .read_json::<SyncBufData>(&self.sync_buf_path(account_id))?
            .map(|value| value.get_updates_buf))
    }
}

impl ContextTokenStore for FsStateStore {
    fn save_context_token(&self, account_id: &str, user_id: &str, token: &str) -> Result<()> {
        let path = self.context_token_path(account_id);
        let mut map = self
            .read_json::<ContextTokenMap>(&path)?
            .unwrap_or_default();
        map.tokens.insert(user_id.to_string(), token.to_string());
        self.write_json(&path, &map)
    }

    fn load_context_token(&self, account_id: &str, user_id: &str) -> Result<Option<String>> {
        let path = self.context_token_path(account_id);
        Ok(self
            .read_json::<ContextTokenMap>(&path)?
            .and_then(|map| map.tokens.get(user_id).cloned()))
    }

    fn clear_context_tokens(&self, account_id: &str) -> Result<()> {
        Self::remove_file_if_exists(&self.context_token_path(account_id))
    }

    fn find_account_ids_by_context_token(
        &self,
        account_ids: &[String],
        user_id: &str,
    ) -> Result<Vec<String>> {
        let mut matched_account_ids = Vec::new();
        for account_id in account_ids {
            if self.load_context_token(account_id, user_id)?.is_some() {
                matched_account_ids.push(account_id.clone());
            }
        }
        Ok(matched_account_ids)
    }
}
