//! The OpenAI API key comes from the environment or the system's credential
//! store (the login Keychain on macOS, Credential Manager on Windows), never a file.

#[cfg(target_os = "macos")] mod mac;
#[cfg(target_os = "macos")] use mac as platform;
#[cfg(windows)] mod win;
#[cfg(windows)] use win as platform;

use anyhow::{Context, bail};

pub const KEY_ENV: &str = "OPENAI_API_KEY";

/// The key from the environment, else the credential store.
pub fn stored_key() -> Option<String> {
    if let Ok(key) = std::env::var(KEY_ENV)
        && !key.trim().is_empty()
    {
        return Some(key.trim().to_string());
    }
    platform::load()
}

pub fn api_key() -> anyhow::Result<String> {
    match stored_key() {
        Some(key) => Ok(key),
        None => bail!("no OpenAI key: add one in Parachute's setup, set {KEY_ENV}, or run `parachute auth`"),
    }
}

pub fn store(key: &str) -> anyhow::Result<()> {
    platform::save(key)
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
    eprintln!("Saved to {}.", platform::LOCATION);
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
