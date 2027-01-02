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
    let t = cred.trim();
    if t.len() <= 8 {
        return "••••••••".into();
    }
    format!("{}••••{}", &t[..4], &t[t.len() - 4..])
}

#[derive(Default)]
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
        for i in 0..n {
            let idx = (self.rr_cursor + i) % n;
            if is_ready(&self.accounts[idx], now_ms) && eligible(&self.accounts[idx]) {
                self.rr_cursor = (idx + 1) % n;
                return Some(idx);
            }
        }
        None
    }

    pub fn mark_rate_limited(&mut self, account_id: &str, cooldown_ms: u64, now_ms: u64) {
        if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
            a.cooldown_until_ms = now_ms + cooldown_ms;
        }
    }

    pub fn record_attempt(&mut self, account_id: &str, tokens_used: u64, drafted: bool) {
        if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
            a.tokens_used += tokens_used;
            if drafted {
                a.drafted_count += 1;
            }
        }
    }

    pub fn record_verified(&mut self, account_id: &str) {
        if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
            a.verified_count += 1;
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

#[derive(Clone, Debug)]
pub struct PendingOAuth {
    pub session: crate::pkce::PkceSession,
    pub client_id: Option<String>,
    pub model: String,
    pub model_label: Option<String>,
    pub base_url: Option<String>,
    pub label: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Persisted {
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
        let json = serde_json::to_string_pretty(&Persisted { accounts: pool.accounts.clone() }).unwrap_or_default();
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::copy(&tmp, &self.path);
        }
        out
    }

    /// Round-robin selection changes only the in-memory cursor, so it needs no
    /// account-file rewrite. The predicate runs before credentials can be read.
    pub fn acquire_next_matching(&self, now_ms: u64, eligible: impl FnMut(&Account) -> bool) -> Option<Account> {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        pool.acquire_next_matching(now_ms, eligible).map(|i| pool.list()[i].clone())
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
            .map(str::to_string)
            .unwrap_or_else(|| format!("acc_{}", &hex::encode(sha2::Sha256::digest(cred.as_bytes()))[..10]));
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
        crate::catalog::validate_model(provider_id, model).map_err(|e| e)?;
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
}
