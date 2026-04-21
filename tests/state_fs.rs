use tempfile::tempdir;
use wechat_claw_sdk_rs::{
    AccountRecord, ContextTokenStore, CredentialStore, FsStateStore, PollCursorStore,
};

#[test]
fn account_store_merges_updates_and_lists_ids() {
    let tmp = tempdir().unwrap();
    let store = FsStateStore::new(tmp.path());

    store
        .save_account(
            "acc1",
            AccountRecord {
                token: Some("tok-1".to_string()),
                base_url: Some("https://a.example".to_string()),
                saved_at: Some("1".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .save_account(
            "acc1",
            AccountRecord {
                base_url: Some("https://b.example".to_string()),
                saved_at: Some("2".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

    let account = store.load_account("acc1").unwrap().unwrap();
    assert_eq!(account.token.as_deref(), Some("tok-1"));
    assert_eq!(account.base_url.as_deref(), Some("https://b.example"));
    assert_eq!(store.list_account_ids().unwrap(), vec!["acc1".to_string()]);
    assert!(
        tmp.path()
            .join("weixin-claw-sdk")
            .join("accounts")
            .join("acc1.json")
            .exists()
    );
}

#[test]
fn account_store_only_reads_current_paths() {
    let tmp = tempdir().unwrap();
    let store = FsStateStore::new(tmp.path());

    assert!(store.load_account("whatever").unwrap().is_none());
    assert!(store.load_sync_buf("missing-account").unwrap().is_none());
}

#[test]
fn context_tokens_are_persisted_and_searchable() {
    let tmp = tempdir().unwrap();
    let store = FsStateStore::new(tmp.path());

    store.save_context_token("acc1", "user1", "ctx-1").unwrap();
    store.save_context_token("acc1", "user2", "ctx-2").unwrap();
    store.save_context_token("acc2", "user1", "ctx-3").unwrap();

    assert_eq!(
        store
            .load_context_token("acc1", "user1")
            .unwrap()
            .as_deref(),
        Some("ctx-1")
    );
    assert_eq!(
        store
            .find_account_ids_by_context_token(&["acc1".to_string(), "acc2".to_string()], "user1")
            .unwrap(),
        vec!["acc1".to_string(), "acc2".to_string()]
    );

    store.clear_context_tokens("acc1").unwrap();
    assert!(store.load_context_token("acc1", "user1").unwrap().is_none());
}

#[test]
fn from_env_requires_explicit_state_dir_env() {
    let _guard = EnvGuard::set("WEIXIN_CLAW_STATE_DIR", None);
    let err = FsStateStore::from_env().unwrap_err();
    assert!(format!("{err}").contains("WEIXIN_CLAW_STATE_DIR"));
}

#[test]
fn from_env_uses_explicit_state_dir_env() {
    let tmp = tempdir().unwrap();
    let _guard = EnvGuard::set(
        "WEIXIN_CLAW_STATE_DIR",
        Some(tmp.path().to_string_lossy().into_owned()),
    );
    let store = FsStateStore::from_env().unwrap();
    assert_eq!(store.root(), tmp.path());
}

struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: Option<String>) -> Self {
        let previous = std::env::var_os(key);
        match value {
            Some(value) => unsafe { std::env::set_var(key, value) },
            None => unsafe { std::env::remove_var(key) },
        }
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => unsafe { std::env::set_var(self.key, value) },
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}
