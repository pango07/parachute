//! The OpenAI API key comes from the environment or the login Keychain, never a file.

use anyhow::{Context, bail};
use security_framework::passwords::{get_generic_password, set_generic_password};

const SERVICE: &str = "parachute";
const ACCOUNT: &str = "openai";
pub const KEY_ENV: &str = "OPENAI_API_KEY";
/// Where the key was kept before the app was renamed; read once and moved.
const LEGACY_SERVICE: &str = "updraft";

/// The key from the environment, else the Keychain.
pub fn stored_key() -> Option<String> {
    if let Ok(key) = std::env::var(KEY_ENV)
        && !key.trim().is_empty()
    {
        return Some(key.trim().to_string());
    }
    let read = |service| get_generic_password(service, ACCOUNT).ok().and_then(|b| String::from_utf8(b).ok());
    if let Some(key) = read(SERVICE) {
        return Some(key);
    }
    let key = read(LEGACY_SERVICE)?;
    if let Err(e) = store(&key) {
        tracing::warn!("could not move the key to its new Keychain item: {e:#}");
    }
    Some(key)
}

pub fn api_key() -> anyhow::Result<String> {
    match stored_key() {
        Some(key) => Ok(key),
        None => bail!("no OpenAI key: add one in Parachute's setup, set {KEY_ENV}, or run `parachute auth`"),
    }
}

pub fn store(key: &str) -> anyhow::Result<()> {
    set_generic_password(SERVICE, ACCOUNT, key.trim().as_bytes()).context("save to Keychain")
}

pub fn store_from_stdin() -> anyhow::Result<()> {
    eprintln!("Paste your OpenAI API key and press Return:");
    let mut key = String::new();
    std::io::stdin().read_line(&mut key)?;
    let key = key.trim();
    if key.is_empty() {
        bail!("no key entered");
    }
    store(key)?;
    eprintln!("Saved to your login Keychain (service “{SERVICE}”).");
    Ok(())
}

/// Checks a key with a cheap authenticated request.
pub async fn test_key(key: &str) -> anyhow::Result<()> {
    let response = reqwest::Client::new()
        .get("https://api.openai.com/v1/models")
        .bearer_auth(key.trim())
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .context("could not reach OpenAI")?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    let message = body
        .pointer("/error/message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| status.canonical_reason().unwrap_or("request refused"));
    bail!("{message}")
}
