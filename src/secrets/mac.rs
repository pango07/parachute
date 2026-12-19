//! The key in the login Keychain.

use anyhow::Context;
use security_framework::passwords::{get_generic_password, set_generic_password};

const SERVICE: &str = "parachute";
const ACCOUNT: &str = "openai";
/// Where the key was kept before the app was renamed; read once and moved.
const LEGACY_SERVICE: &str = "updraft";

pub const LOCATION: &str = "your login Keychain (service “parachute”)";

pub fn load() -> Option<String> {
    let read = |service| get_generic_password(service, ACCOUNT).ok().and_then(|b| String::from_utf8(b).ok());
    if let Some(key) = read(SERVICE) {
        return Some(key);
    }
    let key = read(LEGACY_SERVICE)?;
    if let Err(e) = save(&key) {
        tracing::warn!("could not move the key to its new Keychain item: {e:#}");
    }
    Some(key)
}

pub fn save(key: &str) -> anyhow::Result<()> {
    set_generic_password(SERVICE, ACCOUNT, key.trim().as_bytes()).context("save to Keychain")
}
