//! OpenAI's realtime speech-to-speech models. Both protocols turn the same
//! upstream stream (mic audio, screen frames, text, tool results) into their
//! wire format and map their events back to `Down`: GPT-Live (`live.rs`, full
//! duplex, the default) and the Realtime API (`openai.rs`).

mod live;
mod openai;
mod rtc;

pub use rtc::Video;

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::Value;
use tokio::sync::mpsc::{Receiver, Sender};

use crate::capture::Frame;
use crate::tools::ToolSpec;
use crate::worker::Report;

pub enum Up {
    Audio(Vec<i16>),
    Frame(Frame),
    /// Something the user typed.
    Text(String),
    /// Something Parachute itself tells the model, such as that the user stopped a task.
    Note(String),
    ToolResult { id: String, name: String, result: Value },
    /// Whether the model answers aloud or in text only.
    SpeakReplies(bool),
    /// Listening paused or resumed. Paused, speech the model has not yet
    /// heard out is discarded, and a live session hangs up.
    Listening(bool),
    /// What is under the pointer, focused and selected as the user starts
    /// to speak. Background for the next reply, never a request.
    Context(String),
    /// What the worker has to say about the task it was given.
    Report(Report),
    /// A request for the backend model GPT-Live delegates to, sent as is.
    Backend(Value),
}

/// A worker report, as a message for a voice model to pass on.
fn relay(report: Report) -> String {
    match report {
        Report::Progress(text) => format!("[Progress from your assistant. Tell the user in a few words: {text}]"),
        Report::Finished(summary) => format!("[Task finished. Tell the user briefly: {summary}]"),
        Report::NeedsUser(question) => format!("[Your assistant needs the user to continue. Ask them: {question}]"),
        Report::Failed(error) => format!("[The task failed: {error}. Tell the user briefly.]"),
    }
}

#[derive(Debug)]
pub enum Down {
    Ready,
    Audio(Vec<i16>),
    /// Someone started talking. It may not be to us, so speech is turned
    /// down rather than cut off.
    UserSpeaking,
    /// A new reply replaces what was still being said.
    Interrupted,
    /// A tool call has begun; its arguments may follow as `ToolArgs` pieces
    /// before the complete `ToolCall`. Providers that send calls whole skip both.
    ToolCallStarted { id: String, name: String },
    ToolArgs { id: String, delta: String },
    ToolCall { id: String, name: String, args: Value },
    Heard(String),
    Said(String),
    TurnComplete,
    /// GPT-Live handed a request to its backend model, which has started on it.
    Delegated,
    /// An event from that backend model's response.
    Backend(Value),
}

pub struct SessionConfig {
    pub model: Option<String>,
    pub voice: Option<String>,
    pub instructions: String,
    pub tools: Vec<ToolSpec>,
    /// Tools the model calls instead of replying: their results get no
    /// answer, and calling them does not cut off what is being said.
    pub quiet_tools: &'static [&'static str],
    pub speak_replies: bool,
    /// The screen as live video, for a model that takes it.
    pub video: Option<Video>,
    /// GPT-Live's delegation settings for a backend Responses model it runs
    /// itself; `None` delegates to Parachute's own worker instead.
    pub backend: Option<Value>,
}

/// Who carries out a task GPT-Live delegates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Delegation {
    /// Parachute's own worker, on its own connection to the Responses API.
    #[default]
    Client,
    /// The same worker model, run by GPT-Live as its backend.
    Responses,
}

impl Delegation {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "client" => Some(Self::Client),
            "responses" => Some(Self::Responses),
            _ => None,
        }
    }
}

pub struct FramePolicy {
    /// Never send frames closer together than this.
    pub min_interval: Duration,
    /// Re-send an unchanged screen this often, if at all.
    pub keepalive: Option<Duration>,
    /// Whether the frame after an action must also respect `min_interval`.
    pub throttle_action_frames: bool,
}

/// Microphone audio is 24 kHz mono PCM for both protocols.
pub const MIC_RATE: u32 = 24_000;
pub const DEFAULT_MODEL: &str = live::DEFAULT_MODEL;
pub const DEFAULT_VOICE: &str = openai::DEFAULT_VOICE;

/// Whether `model` is OpenAI's full-duplex GPT-Live, which has its own
/// protocol, delegates instead of calling tools, and takes video, not frames.
pub fn is_live(model: &str) -> bool {
    live::is_live(model)
}

/// How screen frames go to `model`, if it takes them at all. For the
/// Realtime API each image is a conversation item that costs tokens: send on
/// change only, and the frame after an action goes with the result at once.
pub fn frame_policy(model: &str) -> Option<FramePolicy> {
    (!is_live(model)).then_some(FramePolicy {
        min_interval: Duration::from_millis(1000),
        keepalive: None,
        throttle_action_frames: false,
    })
}

pub async fn run(key: String, config: SessionConfig, up: Receiver<Up>, down: Sender<Down>) -> anyhow::Result<()> {
    if config.model.as_deref().is_some_and(is_live) {
        live::run(key, config, up, down).await
    } else {
        openai::run(key, config, up, down).await
    }
}

fn pcm_to_b64(samples: &[i16]) -> String {
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    B64.encode(bytes)
}

fn b64_to_pcm(data: &str) -> Vec<i16> {
    B64.decode(data)
        .map(|bytes| bytes.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect())
        .unwrap_or_default()
}

fn ws_json(msg: &tokio_tungstenite::tungstenite::Message) -> Option<Value> {
    use tokio_tungstenite::tungstenite::Message;
    match msg {
        Message::Text(t) => serde_json::from_str(t.as_str()).ok(),
        Message::Binary(b) => serde_json::from_slice(b).ok(),
        _ => None,
    }
}

fn ws_text(value: &Value) -> tokio_tungstenite::tungstenite::Message {
    tokio_tungstenite::tungstenite::Message::text(value.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn delegation_is_named_client_or_responses_in_any_case() {
        assert_eq!(Delegation::from_name("Responses"), Some(Delegation::Responses));
        assert_eq!(Delegation::from_name(" client "), Some(Delegation::Client));
        assert_eq!(Delegation::from_name("server"), None);
        assert_eq!(Delegation::default(), Delegation::Client);
    }

    use super::*;

    #[test]
    fn pcm_round_trips() {
        let samples = vec![0, 1, -1, i16::MAX, i16::MIN];
        assert_eq!(b64_to_pcm(&pcm_to_b64(&samples)), samples);
    }

    #[test]
    fn pcm_is_little_endian_16_bit() {
        assert_eq!(pcm_to_b64(&[1, -2]), B64.encode([0x01, 0x00, 0xfe, 0xff]));
        assert_eq!(pcm_to_b64(&[]), "");
    }

    #[test]
    fn undecodable_audio_is_silence_and_a_stray_byte_is_dropped() {
        assert!(b64_to_pcm("not base64!").is_empty());
        assert!(b64_to_pcm("").is_empty());
        assert_eq!(b64_to_pcm(&B64.encode([0x01, 0x00, 0x7f])), vec![1]);
    }

    #[test]
    fn relays_each_report_with_what_to_tell_the_user() {
        assert_eq!(relay(Report::Progress("Two of four sent".into())), "[Progress from your assistant. Tell the user in a few words: Two of four sent]");
        assert_eq!(relay(Report::Finished("All four sent.".into())), "[Task finished. Tell the user briefly: All four sent.]");
        assert_eq!(relay(Report::NeedsUser("Which account?".into())), "[Your assistant needs the user to continue. Ask them: Which account?]");
        assert_eq!(relay(Report::Failed("no window".into())), "[The task failed: no window. Tell the user briefly.]");
    }

    #[test]
    fn only_gpt_live_is_live_and_it_takes_no_frames() {
        assert!(is_live(DEFAULT_MODEL));
        assert!(is_live("gpt-live-2"));
        assert!(!is_live("gpt-realtime-2.1"));
        assert!(!is_live("my-gpt-live"));
        assert!(frame_policy(DEFAULT_MODEL).is_none());

        let policy = frame_policy("gpt-realtime-2.1").unwrap();
        assert_eq!(policy.min_interval, Duration::from_millis(1000));
        assert!(policy.keepalive.is_none());
        assert!(!policy.throttle_action_frames);
    }

    #[test]
    fn websocket_messages_parse_as_json_whether_text_or_binary() {
        use tokio_tungstenite::tungstenite::Message;
        let event = serde_json::json!({"type": "x"});
        assert_eq!(ws_json(&ws_text(&event)), Some(event.clone()));
        assert_eq!(ws_json(&Message::binary(event.to_string().into_bytes())), Some(event));
        assert_eq!(ws_json(&Message::text("not json")), None);
        assert_eq!(ws_json(&Message::Ping(Vec::new().into())), None);
    }
}
