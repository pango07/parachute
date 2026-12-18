//! The models OpenAI offers this key, read from its live list, for the
//! model pickers in Settings.

use anyhow::Context as _;
use serde_json::{Value, json};

/// Voices have no list endpoint; these are the ones OpenAI documents.
pub const VOICES: &[&str] = &["marin", "cedar", "alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse"];

/// What OpenAI's model ids say they are for, where it is not a chat model a
/// worker can drive. The list carries no capabilities, so a chosen worker
/// model is checked with a real request before it is relied on.
const NOT_FOR_WORKING: &[&str] = &[
    "realtime", "audio", "tts", "transcribe", "whisper", "embedding", "moderation", "image", "dall-e", "search",
    "instruct", "davinci", "babbage", "sora", "computer-use", "gpt-live",
];

fn openai_ids(list: &Value) -> Vec<String> {
    let mut ids: Vec<String> =
        list["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(str::to_string)).collect();
    // Newest first, as the list is unordered.
    ids.sort_by(|a, b| b.cmp(a));
    ids
}

pub fn openai_voice_models(list: &Value) -> Vec<String> {
    openai_ids(list)
        .into_iter()
        .filter(|id| (id.contains("realtime") || id.starts_with("gpt-live")) && !id.contains("transcri"))
        .collect()
}

pub fn openai_worker_models(list: &Value) -> Vec<String> {
    openai_ids(list)
        .into_iter()
        .filter(|id| id.starts_with("gpt-") || id.starts_with('o') && id.chars().nth(1).is_some_and(|c| c.is_ascii_digit()))
        .filter(|id| !NOT_FOR_WORKING.iter().any(|w| id.contains(w)))
        .collect()
}

async fn list(key: &str) -> anyhow::Result<Value> {
    let response = reqwest::Client::new()
        .get("https://api.openai.com/v1/models")
        .bearer_auth(key)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .context("could not reach OpenAI")?;
    anyhow::ensure!(response.status().is_success(), "OpenAI refused the model list ({})", response.status());
    Ok(response.json().await?)
}

/// Every picker's choices. Without a key, or when OpenAI cannot be reached,
/// the model lists are empty and the defaults stand.
pub async fn fetch() -> Value {
    let mut out = json!({"voices": VOICES, "voiceModels": [], "workerModels": []});
    if let Some(key) = crate::secrets::stored_key() {
        match list(&key).await {
            Ok(list) => {
                out["voiceModels"] = json!(openai_voice_models(&list));
                out["workerModels"] = json!(openai_worker_models(&list));
            }
            Err(e) => tracing::warn!("OpenAI model list: {e:#}"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_openai_models_by_what_they_do() {
        let list = json!({"data": [
            {"id": "gpt-6.1-terra"}, {"id": "gpt-realtime-2.1"}, {"id": "gpt-realtime-transcribe"}, {"id": "gpt-live-1.2"},
            {"id": "gpt-6-astra"}, {"id": "o5"}, {"id": "omni-moderation-latest"}, {"id": "gpt-6-audio"},
            {"id": "text-embedding-3-small"}, {"id": "gpt-image-2"},
        ]});
        assert_eq!(openai_voice_models(&list), vec!["gpt-realtime-2.1", "gpt-live-1.2"]);
        assert_eq!(openai_worker_models(&list), vec!["o5", "gpt-6.1-terra", "gpt-6-astra"]);
    }
}
