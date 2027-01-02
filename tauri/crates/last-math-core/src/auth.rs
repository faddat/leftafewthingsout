//! Account creation and OAuth callback orchestration, independent of a GUI runtime.
//!
//! Credentials are passed directly to AccountStore and are never formatted or logged.
//! The host supplies token exchange scheduling so this module does not depend on Tauri.

use crate::accounts::{Account, AccountStore};
use crate::llm::AuthMethod;
use crate::pkce::PkceSession;

/// Form-neutral input for creating or updating an API-key account.
/// Deliberately does not implement Debug because it contains a credential.
pub struct ApiKeyAccountInput<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub model_label: Option<String>,
    pub base_url: Option<String>,
    pub credential: &'a str,
    pub label: &'a str,
    pub existing_id: Option<&'a str>,
}

pub fn add_api_key_account(
    accounts: &AccountStore,
    input: ApiKeyAccountInput<'_>,
) -> Result<Account, String> {
    accounts.add(
        input.provider,
        input.model,
        input.model_label,
        input.base_url,
        AuthMethod::ApiKey,
        input.credential,
        input.label,
        input.existing_id,
    )
}

/// Consume a pending sign-in, validate its callback, exchange its code when present,
/// and store the credential. The exchange adapter owns runtime and timeout policy.
/// The existing one-shot pending-session behavior is retained even on failure.
pub fn complete_oauth(
    accounts: &AccountStore,
    callback_url: String,
    exchange: impl FnOnce(PkceSession, String, Option<String>) -> Result<String, String>,
) -> Result<String, String> {
    let pending = accounts.take_pending_oauth()
        .ok_or("No sign-in is waiting for a callback (start one from Accounts)")?;
    let callback = crate::pkce::parse_callback(&callback_url, Some(&pending.session.state))?;
    let credential = match (callback.code, callback.access_token) {
        (Some(code), _) => exchange(pending.session.clone(), code, pending.client_id.clone())?,
        (None, Some(token)) => token,
        (None, None) => return Err("callback carried neither code nor token".into()),
    };
    let account = accounts.add(
        &pending.session.provider_id,
        &pending.model,
        pending.model_label.clone(),
        pending.base_url.clone(),
        AuthMethod::OAuthPkce,
        &credential,
        &pending.label,
        None,
    )?;
    Ok(account.label)
}
