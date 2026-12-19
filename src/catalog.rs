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

    fn ids(ids: &[&str]) -> Value {
        json!({"data": ids.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()})
    }

    #[test]
    fn voice_models_are_realtime_or_gpt_live_but_never_transcription() {
        let list = ids(&[
            "gpt-4o-mini-realtime-preview", "gpt-live-1.2", "gpt-realtime-transcription", "gpt-4o-transcribe",
            "x-gpt-live", "gpt-6-audio", "gpt-realtime-2.1",
        ]);
        assert_eq!(openai_voice_models(&list), vec!["gpt-realtime-2.1", "gpt-live-1.2", "gpt-4o-mini-realtime-preview"]);
    }

    #[test]
    fn worker_models_are_gpt_or_numbered_o_models_that_can_chat() {
        let list = ids(&[
            "o3", "o4-mini", "o", "omni-moderation-latest", "chatgpt-4o-latest", "davinci-002", "gpt-6",
            "gpt-4o-mini-tts", "gpt-4o-search-preview", "computer-use-preview", "gpt-5-computer-use", "gpt-3.5-turbo-instruct",
            "gpt-live-1.2", "gpt-image-2", "gpt-4o-realtime-preview", "sora-2",
        ]);
        assert_eq!(openai_worker_models(&list), vec!["o4-mini", "o3", "gpt-6"]);
    }

    #[test]
    fn lists_are_newest_first_and_tolerate_odd_entries() {
        let list = json!({"data": [{"id": "gpt-5"}, {"object": "model"}, {"id": 7}, {"id": "gpt-6"}, {"id": "gpt-5.5"}]});
        assert_eq!(openai_worker_models(&list), vec!["gpt-6", "gpt-5.5", "gpt-5"]);
        assert!(openai_worker_models(&json!({})).is_empty());
        assert!(openai_voice_models(&json!({"data": "nope"})).is_empty());
    }

    #[test]
    fn the_default_voice_is_offered() {
        assert!(VOICES.contains(&crate::provider::DEFAULT_VOICE));
    }
}
