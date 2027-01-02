//! Multi-account BYO-LLM pool — the Rust port of the mobile app's `MultiAccountPool`.
//!
//! Round-robins across every connected provider account, skipping accounts that are cooling
//! down after a 429. Account metadata persists in `accounts.json` under the app data dir;
//! credentials live only in the OS keychain under `llm-credential.<account id>` and are never
//! serialised, logged or sent anywhere but the provider's own endpoint.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::llm::AuthMethod;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Account {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub label: String,
    pub auth_method: AuthMethod,
    /// Model id as the provider's API spells it.
    pub model: String,
    /// Display name (Artificial Analysis model name when picked from the catalog).
    pub model_label: Option<String>,
    pub base_url: Option<String>,
    pub enabled: bool,
    /// Epoch ms until which the account cools down after a 429 / quota error.
    pub cooldown_until_ms: u64,
    pub drafted_count: u64,
    pub verified_count: u64,
    pub tokens_used: u64,
    pub created_at_ms: u64,
}

pub fn now_ms() -> u64 {
    crate::hunter::now_ms()
}

pub fn secret_name(account_id: &str) -> String {
    format!("llm-credential.{account_id}")
}

pub fn mask_credential(cred: &str) -> String {
    let chars: Vec<char> = cred.trim().chars().collect();
    if chars.len() <= 8 {
        return "••••••••".into();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

#[derive(Default, Debug)]
pub struct AccountPool {
    accounts: Vec<Account>,
    rr_cursor: usize,
}

impl AccountPool {
    pub fn list(&self) -> &[Account] {
        &self.accounts
    }

    pub fn upsert(&mut self, account: Account) {
        match self.accounts.iter_mut().find(|a| a.id == account.id) {
            Some(slot) => *slot = account,
            None => self.accounts.push(account),
        }
    }

    pub fn remove(&mut self, account_id: &str) -> bool {
        let before = self.accounts.len();
        self.accounts.retain(|a| a.id != account_id);
        if self.accounts.is_empty() {
            self.rr_cursor = 0;
        } else {
            self.rr_cursor %= self.accounts.len();
        }
        self.accounts.len() != before
    }

    pub fn get(&self, account_id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == account_id)
    }

    pub fn active_count(&self, now_ms: u64) -> usize {
        self.accounts.iter().filter(|a| is_ready(a, now_ms)).count()
    }

    /// Index of the next healthy account in round-robin order, skipping cooling-down accounts.
    pub fn acquire_next(&mut self, now_ms: u64) -> Option<usize> {
        self.acquire_next_matching(now_ms, |_| true)
    }

    /// Filter before selecting an account, without accessing any credential.
    pub fn acquire_next_matching(&mut self, now_ms: u64, mut eligible: impl FnMut(&Account) -> bool) -> Option<usize> {
        let n = self.accounts.len();
        if n == 0 {
            self.rr_cursor = 0;
            return None;
        }
        let start = self.rr_cursor % n;
        for i in 0..n {
            let idx = (start + i) % n;
            if let Some(account) = self.accounts.get(idx) {
                if is_ready(account, now_ms) && eligible(account) {
                    self.rr_cursor = (idx + 1) % n;
                    return Some(idx);
                }
            }
        }
        None
    }

    pub fn mark_rate_limited(&mut self, account_id: &str, cooldown_ms: u64, now_ms: u64) {
        if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
            a.cooldown_until_ms = now_ms.saturating_add(cooldown_ms);
        }
    }

    pub fn record_attempt(&mut self, account_id: &str, tokens_used: u64, drafted: bool) {
        if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
            a.tokens_used = a.tokens_used.saturating_add(tokens_used);
            if drafted {
                a.drafted_count = a.drafted_count.saturating_add(1);
            }
        }
    }

    pub fn record_verified(&mut self, account_id: &str) {
        if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
            a.verified_count = a.verified_count.saturating_add(1);
        }
    }

    pub fn set_enabled(&mut self, account_id: &str, enabled: bool) {
        if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
            a.enabled = enabled;
        }
    }
}

fn is_ready(a: &Account, now_ms: u64) -> bool {
    a.enabled && a.cooldown_until_ms <= now_ms
}

/// Where credentials go. Production uses the OS keychain; tests use an in-memory map so a
/// `cargo test` never touches the developer's real keychain.
#[derive(Clone)]
pub enum SecretStore {
    Os,
    #[cfg(any(test, feature = "test-support"))]
    Memory(std::sync::Arc<Mutex<std::collections::HashMap<String, String>>>),
}

impl std::fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretStore::Os => f.write_str("SecretStore::Os"),
            #[cfg(any(test, feature = "test-support"))]
            SecretStore::Memory(m) => {
                let count = m.lock().unwrap_or_else(|e| e.into_inner()).len();
                f.debug_struct("SecretStore::Memory")
                    .field("count", &count)
                    .field("entries", &"[redacted]")
                    .finish()
            }
        }
    }
}

impl SecretStore {
    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        match self {
            SecretStore::Os => crate::secrets::set(name, value).map(|_| ()).map_err(|e| e.to_string()),
    #[cfg(any(test, feature = "test-support"))]
            SecretStore::Memory(m) => {
                m.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), value.to_string());
                Ok(())
            }
        }
    }
    fn get(&self, name: &str) -> Result<Option<String>, String> {
        match self {
            SecretStore::Os => crate::secrets::get(name).map_err(|e| e.to_string()),
    #[cfg(any(test, feature = "test-support"))]
            SecretStore::Memory(m) => Ok(m.lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned()),
        }
    }
    fn delete(&self, name: &str) -> Result<(), String> {
        match self {
            SecretStore::Os => crate::secrets::delete(name).map_err(|e| e.to_string()),
    #[cfg(any(test, feature = "test-support"))]
            SecretStore::Memory(m) => {
                m.lock().unwrap_or_else(|e| e.into_inner()).remove(name);
                Ok(())
            }
        }
    }
}

/// Persistent pool. Methods take `&self`; interior mutability via a mutex so the store can sit
/// in Tauri state behind an `Arc`.
pub struct AccountStore {
    path: PathBuf,
    secrets: SecretStore,
    pool: Mutex<AccountPool>,
    /// The sign-in waiting for its browser callback (one at a time).
    pending_oauth: Mutex<Option<PendingOAuth>>,
}

impl std::fmt::Debug for AccountStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let account_count = self.pool.lock().unwrap_or_else(|e| e.into_inner()).list().len();
        let has_pending_oauth = self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        f.debug_struct("AccountStore")
            .field("path", &self.path)
            .field("secrets", &self.secrets)
            .field("account_count", &account_count)
            .field("pending_oauth", &if has_pending_oauth { Some("[redacted]") } else { None })
            .finish()
    }
}

#[derive(Clone)]
pub struct PendingOAuth {
    pub session: crate::pkce::PkceSession,
    pub client_id: Option<String>,
    pub model: String,
    pub model_label: Option<String>,
    pub base_url: Option<String>,
    pub label: String,
}

impl std::fmt::Debug for PendingOAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingOAuth")
            .field("provider_id", &self.session.provider_id)
            .field("session", &"[redacted]")
            .field("client_id", &self.client_id.as_ref().map(|_| "[redacted]"))
            .field("model", &self.model)
            .field("model_label", &self.model_label)
            .field("base_url", &self.base_url)
            .field("label", &self.label)
            .finish()
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Persisted {
    #[serde(default)]
    accounts: Vec<Account>,
}

impl AccountStore {
    pub fn load(path: impl Into<PathBuf>) -> Self {
        Self::with_secrets(path, SecretStore::Os)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn in_memory(path: impl Into<PathBuf>) -> Self {
        Self::with_secrets(path, SecretStore::Memory(Default::default()))
    }

    fn with_secrets(path: impl Into<PathBuf>, secrets: SecretStore) -> Self {
        let path = path.into();
        let accounts = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Persisted>(&b).ok())
            .map(|p| p.accounts)
            .unwrap_or_default();
        Self { path, secrets, pool: Mutex::new(AccountPool { accounts, rr_cursor: 0 }), pending_oauth: Mutex::new(None) }
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run `f` with exclusive access to the pool and persist afterwards.
    pub fn edit<T>(&self, f: impl FnOnce(&mut AccountPool) -> T) -> T {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let out = f(&mut pool);
        if let Ok(json) = serde_json::to_string_pretty(&Persisted { accounts: pool.accounts.clone() }) {
            if let Some(parent) = self.path.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            let tmp = self.path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, &self.path).is_err() {
                let _ = std::fs::copy(&tmp, &self.path);
                let _ = std::fs::remove_file(&tmp);
            }
        }
        out
    }

    /// Round-robin selection changes only the in-memory cursor, so it needs no
    /// account-file rewrite. The predicate runs before credentials can be read.
    pub fn acquire_next_matching(&self, now_ms: u64, eligible: impl FnMut(&Account) -> bool) -> Option<Account> {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        pool.acquire_next_matching(now_ms, eligible)
            .and_then(|i| pool.list().get(i).cloned())
    }

    pub fn snapshot(&self) -> Vec<Account> {
        self.pool.lock().unwrap_or_else(|e| e.into_inner()).list().to_vec()
    }

    /// Add (or update) an account: the credential goes to the keychain, the metadata to disk.
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &self,
        provider_id: &str,
        model: &str,
        model_label: Option<String>,
        base_url: Option<String>,
        auth_method: AuthMethod,
        credential: &str,
        label: &str,
        existing_id: Option<&str>,
    ) -> Result<Account, String> {
        let cred = credential.trim();
        if cred.is_empty() {
            return Err("credential is required".into());
        }
        let id = existing_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let prefix: String = hex::encode(sha2::Sha256::digest(cred.as_bytes()))
                    .chars()
                    .take(10)
                    .collect();
                format!("acc_{prefix}")
            });
        let provider_name = crate::llm::legacy_preset(provider_id)
            .map(|p| p.name.to_string())
            .unwrap_or_else(|| crate::catalog::provider_name(provider_id).unwrap_or_else(|| provider_id.to_string()));
        let account = Account {
            id: id.clone(),
            provider_id: provider_id.to_string(),
            provider_name,
            label: if label.trim().is_empty() { format!("{provider_id}/{model}") } else { label.trim().to_string() },
            auth_method,
            model: model.trim().to_string(),
            model_label,
            base_url: base_url.map(|b| b.trim().trim_end_matches('/').to_string()).filter(|b| !b.is_empty()),
            enabled: true,
            cooldown_until_ms: 0,
            drafted_count: 0,
            verified_count: 0,
            tokens_used: 0,
            created_at_ms: now_ms(),
        };
        crate::catalog::validate_model(provider_id, model)?;
        self.secrets.set(&secret_name(&id), cred)?;
        self.edit(|pool| {
            if let Some(old) = pool.get(&id).cloned() {
                let mut merged = account.clone();
                merged.drafted_count = old.drafted_count;
                merged.verified_count = old.verified_count;
                merged.tokens_used = old.tokens_used;
                merged.created_at_ms = old.created_at_ms;
                merged.enabled = old.enabled;
                pool.upsert(merged);
            } else {
                pool.upsert(account.clone());
            }
        });
        Ok(account)
    }

    pub fn remove(&self, account_id: &str) -> Result<(), String> {
        self.secrets.delete(&secret_name(account_id))?;
        self.edit(|pool| {
            pool.remove(account_id);
        });
        Ok(())
    }

    pub fn credential(&self, account_id: &str) -> Result<String, String> {
        self.secrets
            .get(&secret_name(account_id))?
            .filter(|c| !c.trim().is_empty())
            .ok_or_else(|| format!("no credential stored for account {account_id}"))
    }

    pub fn take_pending_oauth(&self) -> Option<PendingOAuth> {
        self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn set_pending_oauth(&self, pending: PendingOAuth) {
        *self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(id: &str) -> Account {
        Account {
            id: id.into(),
            provider_id: "google".into(),
            provider_name: "Google / Gemini".into(),
            label: id.into(),
            auth_method: AuthMethod::ApiKey,
            model: "gemini-2.5-pro".into(),
            model_label: None,
            base_url: None,
            enabled: true,
            cooldown_until_ms: 0,
            drafted_count: 0,
            verified_count: 0,
            tokens_used: 0,
            created_at_ms: 0,
        }
    }

    #[test]
    fn filtered_selection_preserves_round_robin_and_readiness() {
        let mut pool = AccountPool { accounts: vec![acct("paid"), acct("free-a"), acct("free-b")], rr_cursor: 0 };
        for expected in ["free-a", "free-b", "free-a"] {
            let i = pool.acquire_next_matching(10, |a| a.id.starts_with("free-")).unwrap();
            assert_eq!(pool.list()[i].id, expected);
        }
        pool.set_enabled("free-a", false);
        pool.mark_rate_limited("free-b", 20, 10);
        assert!(pool.acquire_next_matching(10, |a| a.id.starts_with("free-")).is_none());
        assert_eq!(pool.acquire_next_matching(30, |a| a.id.starts_with("free-")).map(|i| pool.list()[i].id.as_str()), Some("free-b"));
        assert_eq!(pool.acquire_next(10).map(|i| pool.list()[i].id.as_str()), Some("paid"));
    }

    #[test]
    fn filtered_store_selection_does_not_write_or_need_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts.json");
        let store = AccountStore::in_memory(&path);
        store.edit(|pool| pool.upsert(acct("eligible")));
        std::fs::remove_file(&path).unwrap();
        assert!(store.acquire_next_matching(0, |_| false).is_none());
        assert_eq!(store.acquire_next_matching(0, |_| true).unwrap().id, "eligible");
        assert!(!path.exists());
    }

    #[test]
    fn round_robins_and_skips_cooling_accounts() {
        let mut pool = AccountPool { accounts: vec![acct("acc-a"), acct("acc-b"), acct("acc-c")], rr_cursor: 0 };
        let now = 1_700_000_000_000;
        let ids = |p: &mut AccountPool| p.acquire_next(now).map(|i| p.list()[i].id.clone()).unwrap();
        assert_eq!(ids(&mut pool), "acc-a");
        assert_eq!(ids(&mut pool), "acc-b");
        assert_eq!(ids(&mut pool), "acc-c");
        pool.mark_rate_limited("acc-b", 45_000, now);
        assert_eq!(pool.active_count(now), 2);
        assert_eq!(ids(&mut pool), "acc-a");
        assert_eq!(ids(&mut pool), "acc-c");
        assert_eq!(ids(&mut pool), "acc-a");
        let later = now + 45_000;
        assert_eq!(pool.active_count(later), 3);
        pool.record_attempt("acc-a", 120, true);
        assert_eq!(pool.get("acc-a").unwrap().tokens_used, 120);
        assert_eq!(pool.get("acc-a").unwrap().drafted_count, 1);
        pool.set_enabled("acc-c", false);
        assert_eq!(pool.active_count(later), 2);
        assert!(pool.remove("acc-c"));
        assert_eq!(pool.list().len(), 2);
    }

    #[test]
    fn masks_credentials_without_leaking_the_middle() {
        assert_eq!(mask_credential("short"), "••••••••");
        let m = mask_credential("sk-abcdefghijklmnop");
        assert!(m.starts_with("sk-a•") && m.ends_with("mnop"));
        assert!(!m.contains("bcdefgh"));
    }

    #[test]
    fn store_persists_metadata_but_never_the_credential() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccountStore::in_memory(dir.path().join("accounts.json"));
        let a = store.add("deepseek", "deepseek-reasoner", None, None, AuthMethod::ApiKey, "sk-test-account-key-1234", "", None).unwrap();
        assert!(a.id.starts_with("acc_") && a.id.len() == 14);
        let raw = std::fs::read_to_string(dir.path().join("accounts.json")).unwrap();
        assert!(raw.contains("deepseek-reasoner"));
        assert!(!raw.contains("sk-test-account-key"), "credential leaked into accounts.json");
        assert_eq!(store.credential(&a.id).unwrap(), "sk-test-account-key-1234");
        let again = AccountStore::in_memory(dir.path().join("accounts.json"));
        assert_eq!(again.snapshot().len(), 1);
        // deterministic id: re-adding the same key updates instead of duplicating
        let b = store.add("deepseek", "deepseek-chat", None, None, AuthMethod::ApiKey, "sk-test-account-key-1234", "", None).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(store.snapshot().len(), 1);
        assert_eq!(store.snapshot()[0].model, "deepseek-chat");
        store.remove(&a.id).unwrap();
        assert!(store.snapshot().is_empty());
        assert!(store.credential(&a.id).is_err());
        assert!(store.add("deepseek", "x", None, None, AuthMethod::ApiKey, "   ", "", None).is_err());
    }

    #[test]
    fn debug_redacts_pending_oauth_secrets() {
        let session = crate::pkce::PkceSession {
            provider_id: "google".into(),
            state: "oauth-csrf-state-secret-9999".into(),
            code_verifier: "pkce-code-verifier-secret-abcdef0123456789".into(),
            code_challenge: "pkce-code-challenge-secret-xyz".into(),
            redirect_uri: "leftafewthingsout://oauth/callback".into(),
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth?state=oauth-csrf-state-secret-9999&client_id=secret-oauth-client-id".into(),
        };
        let pending = PendingOAuth {
            session,
            client_id: Some("secret-oauth-client-id".into()),
            model: "gemini-2.5-pro".into(),
            model_label: Some("Gemini 2.5 Pro".into()),
            base_url: None,
            label: "work-google".into(),
        };

        for formatted in [format!("{pending:?}"), format!("{pending:#?}")] {
            assert!(formatted.contains("[redacted]"), "{formatted}");
            assert!(formatted.contains("google"), "{formatted}");
            assert!(formatted.contains("gemini-2.5-pro"), "{formatted}");
            assert!(!formatted.contains("oauth-csrf-state-secret-9999"), "state leaked: {formatted}");
            assert!(!formatted.contains("pkce-code-verifier-secret"), "code_verifier leaked: {formatted}");
            assert!(!formatted.contains("pkce-code-challenge-secret"), "code_challenge leaked: {formatted}");
            assert!(!formatted.contains("secret-oauth-client-id"), "client_id leaked: {formatted}");
            assert!(!formatted.contains("accounts.google.com"), "authorize_url leaked: {formatted}");
        }

        let no_client_id = PendingOAuth { client_id: None, ..pending };
        let formatted = format!("{no_client_id:?}");
        assert!(formatted.contains("client_id: None"), "{formatted}");
        assert!(!formatted.contains("pkce-code-verifier-secret"), "{formatted}");
    }

    #[test]
    fn debug_redacts_secret_store_and_account_store_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccountStore::in_memory(dir.path().join("accounts.json"));
        let api_key = "sk-super-secret-api-key-9876543210";
        let oauth_token = "ya29.super-secret-oauth-access-token-abcdef";
        store
            .add("deepseek", "deepseek-chat", None, None, AuthMethod::ApiKey, api_key, "ds-key", None)
            .unwrap();
        store
            .add("google", "gemini-2.5-pro", None, None, AuthMethod::OAuthPkce, oauth_token, "goog-oauth", None)
            .unwrap();
        store.set_pending_oauth(PendingOAuth {
            session: crate::pkce::PkceSession {
                provider_id: "openrouter".into(),
                state: "pending-state-secret-42".into(),
                code_verifier: "pending-verifier-secret-42".into(),
                code_challenge: "pending-challenge-42".into(),
                redirect_uri: "leftafewthingsout://oauth/callback".into(),
                authorize_url: "https://openrouter.ai/auth?state=pending-state-secret-42".into(),
            },
            client_id: Some("pending-client-secret-42".into()),
            model: "deepseek-chat".into(),
            model_label: None,
            base_url: None,
            label: "or-pending".into(),
        });

        for formatted in [format!("{store:?}"), format!("{store:#?}")] {
            assert!(formatted.contains("[redacted]"), "{formatted}");
            assert!(!formatted.contains(api_key), "API key leaked: {formatted}");
            assert!(!formatted.contains(oauth_token), "OAuth token leaked: {formatted}");
            assert!(!formatted.contains("pending-state-secret-42"), "pending state leaked: {formatted}");
            assert!(!formatted.contains("pending-verifier-secret-42"), "pending verifier leaked: {formatted}");
            assert!(!formatted.contains("pending-client-secret-42"), "pending client_id leaked: {formatted}");
            assert!(!formatted.contains("llm-credential."), "secret key name leaked: {formatted}");
        }

        let os_debug = format!("{:?}", SecretStore::Os);
        assert_eq!(os_debug, "SecretStore::Os");

        let mem = std::sync::Arc::new(Mutex::new(std::collections::HashMap::from([(
            "llm-credential.acc_test".to_string(),
            "sk-memory-only-secret-xyz".to_string(),
        )])));
        let mem_debug = format!("{:?}", SecretStore::Memory(mem));
        assert!(mem_debug.contains("count: 1"), "{mem_debug}");
        assert!(mem_debug.contains("[redacted]"), "{mem_debug}");
        assert!(!mem_debug.contains("sk-memory-only-secret-xyz"), "{mem_debug}");
        assert!(!mem_debug.contains("llm-credential.acc_test"), "{mem_debug}");
    }

    #[test]
    fn rotation_and_cooldown_edge_cases() {
        // Empty pool behaves cleanly without panicking.
        let mut pool = AccountPool::default();
        assert_eq!(pool.active_count(0), 0);
        assert!(pool.acquire_next(0).is_none());
        assert!(pool.acquire_next_matching(0, |_| true).is_none());
        assert!(!pool.remove("missing"));
        pool.mark_rate_limited("missing", 1_000, 10);
        pool.record_attempt("missing", 10, true);
        pool.record_verified("missing");
        pool.set_enabled("missing", false);

        // Cooldown boundary: cooling at (cooldown_until_ms - 1), ready at exact cooldown_until_ms.
        pool.upsert(acct("a"));
        pool.upsert(acct("b"));
        pool.mark_rate_limited("a", 1_000, 5_000);
        pool.mark_rate_limited("b", 2_000, 5_000);
        assert_eq!(pool.active_count(5_999), 0);
        assert!(pool.acquire_next(5_999).is_none());
        assert_eq!(pool.active_count(6_000), 1);
        assert_eq!(pool.acquire_next(6_000).map(|i| pool.list()[i].id.as_str()), Some("a"));
        assert_eq!(pool.active_count(6_999), 1);
        assert_eq!(pool.active_count(7_000), 2);
        assert_eq!(pool.acquire_next(7_000).map(|i| pool.list()[i].id.as_str()), Some("b"));

        // Saturation near u64::MAX must never overflow or panic.
        pool.mark_rate_limited("a", 1_000, u64::MAX - 10);
        assert_eq!(pool.get("a").unwrap().cooldown_until_ms, u64::MAX);
        assert_eq!(pool.active_count(u64::MAX - 1), 1);
        assert_eq!(pool.active_count(u64::MAX), 2);

        pool.record_attempt("a", u64::MAX - 5, true);
        pool.record_attempt("a", 100, false);
        assert_eq!(pool.get("a").unwrap().tokens_used, u64::MAX);
        assert_eq!(pool.get("a").unwrap().drafted_count, 1);
        pool.record_verified("a");
        assert_eq!(pool.get("a").unwrap().verified_count, 1);

        // Removing accounts keeps rr_cursor valid even when shrinking below cursor or to empty.
        pool.upsert(acct("c"));
        let _ = pool.acquire_next(u64::MAX);
        let _ = pool.acquire_next(u64::MAX);
        assert!(pool.remove("b"));
        assert!(pool.remove("c"));
        assert_eq!(pool.acquire_next(u64::MAX).map(|i| pool.list()[i].id.as_str()), Some("a"));
        assert!(pool.remove("a"));
        assert!(pool.acquire_next(u64::MAX).is_none());
        pool.upsert(acct("fresh"));
        assert_eq!(pool.acquire_next(0).map(|i| pool.list()[i].id.as_str()), Some("fresh"));

        // Unicode and boundary-length credential masking never panics.
        assert_eq!(mask_credential(""), "••••••••");
        assert_eq!(mask_credential("12345678"), "••••••••");
        assert_eq!(mask_credential("  123456789  "), "1234••••6789");
        let utf8_masked = mask_credential("🔑αβγδεζηθικλμ");
        assert!(utf8_masked.starts_with("🔑αβγ••••"), "{utf8_masked}");
        assert!(utf8_masked.ends_with("ικλμ"), "{utf8_masked}");
        assert!(!utf8_masked.contains("δεζηθ"), "{utf8_masked}");
    }

    #[test]
    fn corrupt_and_empty_store_recovery() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Missing file loads cleanly as empty.
        let missing_path = dir.path().join("missing.json");
        let store = AccountStore::in_memory(&missing_path);
        assert!(store.snapshot().is_empty());

        // 2. Empty 0-byte file loads cleanly and recovers on subsequent write.
        let empty_path = dir.path().join("empty.json");
        std::fs::write(&empty_path, b"").unwrap();
        let store = AccountStore::in_memory(&empty_path);
        assert!(store.snapshot().is_empty());
        let added = store
            .add("deepseek", "deepseek-chat", None, None, AuthMethod::ApiKey, "sk-recover-empty-1234", "recovered", None)
            .unwrap();
        let reloaded = AccountStore::in_memory(&empty_path);
        assert_eq!(reloaded.snapshot().len(), 1);
        assert_eq!(reloaded.snapshot()[0].id, added.id);

        // 3. Corrupt / truncated JSON and wrong-schema files recover cleanly without panicking.
        let corrupt_payloads: &[&[u8]] = &[
            b"{not valid json",
            b"\x00\xff\xfe\xfd",
            br#"{"accounts": "not-an-array"}"#,
            br#"{"accounts": [{"id": 123}]}"#,
            b"{}",
        ];
        for (idx, payload) in corrupt_payloads.iter().enumerate() {
            let path = dir.path().join(format!("corrupt_{idx}.json"));
            std::fs::write(&path, payload).unwrap();
            let recovered = AccountStore::in_memory(&path);
            assert!(recovered.snapshot().is_empty(), "case {idx} should load empty");
            let acc = recovered
                .add("deepseek", "deepseek-chat", None, None, AuthMethod::ApiKey, "sk-recover-corrupt-9999", "ok", None)
                .unwrap();
            let after = AccountStore::in_memory(&path);
            assert_eq!(after.snapshot().len(), 1, "case {idx} should persist cleanly after recovery");
            assert_eq!(after.snapshot()[0].id, acc.id);
        }

        // 4. Directory path instead of file does not panic on load.
        let dir_as_file = dir.path().join("subdir");
        std::fs::create_dir_all(&dir_as_file).unwrap();
        let dir_store = AccountStore::in_memory(&dir_as_file);
        assert!(dir_store.snapshot().is_empty());
    }
}
