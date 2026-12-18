//! OpenAI Realtime over WebSocket: native audio in and out. The Realtime API
//! has no video input, so screen frames go in as image items and only the
//! most recent few are kept in the conversation.

use std::collections::VecDeque;
use std::time::Instant;

use anyhow::Context;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::{Receiver, Sender};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::{Down, SessionConfig, Up, b64_to_pcm, pcm_to_b64, ws_json, ws_text};
use crate::audio::OUTPUT_RATE;

pub const DEFAULT_MODEL: &str = "gpt-realtime-2.1";
pub const DEFAULT_VOICE: &str = "marin";
const FRAMES_KEPT: usize = 2;

fn session_update(config: &SessionConfig, model: &str) -> Value {
    let tools: Vec<Value> = config
        .tools
        .iter()
        .map(|t| json!({"type": "function", "name": t.name, "description": t.description, "parameters": t.parameters}))
        .collect();
    json!({"type": "session.update", "session": {
        "type": "realtime",
        "model": model,
        "instructions": config.instructions,
        "output_modalities": modalities(config.speak_replies),
        "audio": {
            "input": {
                "format": {"type": "audio/pcm", "rate": 24000},
                "noise_reduction": {"type": "near_field"},
                "transcription": {"model": "gpt-transcribe"},
                // Speech that was not meant for us must not cut a reply off,
                // so interrupting is ours to decide: see `interrupt`.
                "turn_detection": {"type": "semantic_vad", "eagerness": "high", "create_response": true, "interrupt_response": false},
            },
            "output": {"format": {"type": "audio/pcm", "rate": 24000}, "voice": config.voice.as_deref().unwrap_or(DEFAULT_VOICE)},
        },
        "reasoning": {"effort": "minimal"},
        "tools": tools,
        "tool_choice": "auto",
        "parallel_tool_calls": false,
    }})
}

fn modalities(speak: bool) -> Value {
    json!([if speak { "audio" } else { "text" }])
}

/// What we need to truncate the model's speech where the user cut in.
struct Speaking {
    item_id: String,
    started: Instant,
    total_ms: f64,
}

#[derive(Default)]
struct State {
    quiet_tools: &'static [&'static str],
    frames: VecDeque<String>,
    context: Option<String>,
    frame_counter: u64,
    response_active: bool,
    create_pending: bool,
    speaking: Option<Speaking>,
    ready: bool,
    /// Function call item id to call id, for argument pieces that carry only the item.
    call_ids: std::collections::HashMap<String, String>,
}

pub async fn run(key: String, config: SessionConfig, mut up: Receiver<Up>, down: Sender<Down>) -> anyhow::Result<()> {
    let model = config.model.clone().unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let mut request = format!("wss://api.openai.com/v1/realtime?model={model}").into_client_request()?;
    request.headers_mut().insert("Authorization", format!("Bearer {key}").parse()?);
    let (ws, _) = connect_async(request).await.context("connect to OpenAI Realtime")?;
    let (mut tx, mut rx) = ws.split();
    tx.send(ws_text(&session_update(&config, &model))).await?;

    let mut state = State { quiet_tools: config.quiet_tools, ..State::default() };
    loop {
        let mut outgoing = Vec::new();
        tokio::select! {
            item = up.recv() => {
                let Some(item) = item else { return Ok(()) };
                encode(item, &mut state, &mut outgoing);
            }
            msg = rx.next() => {
                let msg = match msg {
                    None => anyhow::bail!("OpenAI closed the session"),
                    Some(Err(e)) => anyhow::bail!("OpenAI connection failed: {e}"),
                    Some(Ok(Message::Close(frame))) => {
                        anyhow::bail!("OpenAI closed the session: {}", frame.map(|f| f.reason.to_string()).unwrap_or_default())
                    }
                    Some(Ok(m)) => m,
                };
                let Some(v) = ws_json(&msg) else { continue };
                for event in handle(&v, &mut state, &mut outgoing) {
                    if down.send(event).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
        for message in outgoing {
            tx.send(ws_text(&message)).await?;
        }
    }
}

fn request_response(state: &mut State, out: &mut Vec<Value>) {
    if state.response_active {
        state.create_pending = true;
    } else {
        out.push(json!({"type": "response.create"}));
        state.response_active = true;
    }
}

fn encode(up: Up, state: &mut State, out: &mut Vec<Value>) {
    match up {
        Up::Audio(samples) => out.push(json!({"type": "input_audio_buffer.append", "audio": pcm_to_b64(&samples)})),
        Up::Frame(frame) => {
            state.frame_counter += 1;
            let id = format!("frame_{}", state.frame_counter);
            out.push(json!({"type": "conversation.item.create", "item": {
                "id": id, "type": "message", "role": "user",
                "content": [{"type": "input_image", "detail": "high",
                    "image_url": format!("data:image/jpeg;base64,{}", B64.encode(&frame.jpeg))}],
            }}));
            state.frames.push_back(id);
            while state.frames.len() > FRAMES_KEPT {
                let old = state.frames.pop_front().unwrap();
                out.push(json!({"type": "conversation.item.delete", "item_id": old}));
            }
        }
        Up::Report(report) => encode(Up::Text(super::relay(report)), state, out),
        Up::Text(text) | Up::Note(text) => {
            out.push(json!({"type": "conversation.item.create", "item": {
                "type": "message", "role": "user", "content": [{"type": "input_text", "text": text}],
            }}));
            request_response(state, out);
        }
        Up::ToolResult { id, name, result } => {
            out.push(json!({"type": "conversation.item.create", "item": {
                "type": "function_call_output", "call_id": id, "output": result.to_string(),
            }}));
            if !state.quiet_tools.contains(&name.as_str()) {
                request_response(state, out);
            }
        }
        Up::SpeakReplies(on) => out.push(json!({"type": "session.update", "session": {
            "type": "realtime", "output_modalities": modalities(on),
        }})),
        Up::Listening(false) => out.push(json!({"type": "input_audio_buffer.clear"})),
        Up::Listening(true) => {}
        // Only the latest is kept: it describes the moment the user spoke.
        Up::Context(text) => {
            state.frame_counter += 1;
            let id = format!("context_{}", state.frame_counter);
            out.push(json!({"type": "conversation.item.create", "item": {
                "id": id, "type": "message", "role": "system", "content": [{"type": "input_text", "text": text}],
            }}));
            if let Some(old) = state.context.replace(id) {
                out.push(json!({"type": "conversation.item.delete", "item_id": old}));
            }
        }
    }
}

/// Cuts off what is still being said, for a reply that replaces it, and
/// tells the model how much of it was heard.
fn interrupt(state: &mut State, out: &mut Vec<Value>) -> Option<Down> {
    let sp = state.speaking.take()?;
    let played = sp.started.elapsed().as_secs_f64() * 1000.0;
    if played >= sp.total_ms {
        return None;
    }
    out.push(json!({"type": "conversation.item.truncate", "item_id": sp.item_id,
        "content_index": 0, "audio_end_ms": played as u64}));
    Some(Down::Interrupted)
}

fn handle(v: &Value, state: &mut State, out: &mut Vec<Value>) -> Vec<Down> {
    let s = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or_default().to_string();
    match v["type"].as_str().unwrap_or_default() {
        "session.updated" if !std::mem::replace(&mut state.ready, true) => return vec![Down::Ready],
        "response.created" => state.response_active = true,
        "response.done" => {
            state.response_active = false;
            if std::mem::take(&mut state.create_pending) {
                out.push(json!({"type": "response.create"}));
                state.response_active = true;
            }
            return vec![Down::TurnComplete];
        }
        "response.output_audio.delta" => {
            let pcm = b64_to_pcm(&s("/delta"));
            let item_id = s("/item_id");
            let ms = pcm.len() as f64 * 1000.0 / OUTPUT_RATE as f64;
            let mut events = Vec::new();
            match &mut state.speaking {
                Some(sp) if sp.item_id == item_id => sp.total_ms += ms,
                _ => {
                    events.extend(interrupt(state, out));
                    state.speaking = Some(Speaking { item_id, started: Instant::now(), total_ms: ms });
                }
            }
            events.push(Down::Audio(pcm));
            return events;
        }
        "response.output_audio_transcript.delta" | "response.output_text.delta" => return vec![Down::Said(s("/delta"))],
        "conversation.item.input_audio_transcription.completed" => return vec![Down::Heard(s("/transcript"))],
        "input_audio_buffer.speech_stopped" => tracing::debug!("speech stopped"),
        "conversation.item.input_audio_transcription.failed" => {
            tracing::warn!(error = %v["error"], "could not transcribe the user's speech")
        }
        "input_audio_buffer.speech_started" => {
            tracing::debug!("speech started");
            return vec![Down::UserSpeaking];
        }
        "response.output_item.added" if v.pointer("/item/type").and_then(Value::as_str) == Some("function_call") => {
            state.call_ids.insert(s("/item/id"), s("/item/call_id"));
            let name = s("/item/name");
            let mut events = Vec::new();
            if !state.quiet_tools.contains(&name.as_str()) {
                events.extend(interrupt(state, out));
            }
            events.push(Down::ToolCallStarted { id: s("/item/call_id"), name });
            return events;
        }
        "response.function_call_arguments.delta" => {
            let id = Some(s("/call_id"))
                .filter(|id| !id.is_empty())
                .or_else(|| state.call_ids.get(&s("/item_id")).cloned())
                .unwrap_or_default();
            return vec![Down::ToolArgs { id, delta: s("/delta") }];
        }
        "response.function_call_arguments.done" => {
            state.call_ids.remove(&s("/item_id"));
            let args = serde_json::from_str(&s("/arguments")).unwrap_or(json!({}));
            return vec![Down::ToolCall { id: s("/call_id"), name: s("/name"), args }];
        }
        "error" => tracing::warn!(error = %v["error"], "OpenAI Realtime error"),
        _ => {}
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_recent_frames() {
        let mut state = State::default();
        let mut out = Vec::new();
        for version in 0..4 {
            encode(Up::Frame(crate::capture::Frame { jpeg: vec![1], version }), &mut state, &mut out);
        }
        let deletes: Vec<_> = out.iter().filter(|m| m["type"] == "conversation.item.delete").collect();
        assert_eq!(deletes.len(), 2);
        assert_eq!(deletes[0]["item_id"], "frame_1");
        assert_eq!(state.frames.len(), FRAMES_KEPT);
    }

    #[test]
    fn streams_tool_arguments() {
        let mut state = State::default();
        let mut out = Vec::new();
        let started = handle(&json!({"type": "response.output_item.added", "item": {"type": "function_call", "call_id": "c1", "name": "act"}}), &mut state, &mut out);
        assert!(matches!(&started[..], [Down::ToolCallStarted { id, name }] if id == "c1" && name == "act"));
        let started = handle(&json!({"type": "response.output_item.added", "item": {"type": "function_call", "id": "i2", "call_id": "c2", "name": "act"}}), &mut state, &mut out);
        assert_eq!(started.len(), 1);
        let piece = handle(&json!({"type": "response.function_call_arguments.delta", "call_id": "c1", "delta": "{\"com"}), &mut state, &mut out);
        assert!(matches!(&piece[..], [Down::ToolArgs { id, delta }] if id == "c1" && delta == "{\"com"));
        let by_item = handle(&json!({"type": "response.function_call_arguments.delta", "item_id": "i2", "delta": "x"}), &mut state, &mut out);
        assert!(matches!(&by_item[..], [Down::ToolArgs { id, .. }] if id == "c2"));
    }

    #[test]
    fn a_quiet_tool_neither_cuts_speech_off_nor_gets_a_reply() {
        let mut state = State { quiet_tools: &["ignore"], ..State::default() };
        let mut out = Vec::new();
        state.speaking = Some(Speaking { item_id: "a".into(), started: Instant::now(), total_ms: 5000.0 });
        let events = handle(&json!({"type": "response.output_item.added", "item": {"type": "function_call", "call_id": "c1", "name": "ignore"}}), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::ToolCallStarted { .. }]));
        assert!(out.is_empty() && state.speaking.is_some());
        encode(Up::ToolResult { id: "c1".into(), name: "ignore".into(), result: json!({}) }, &mut state, &mut out);
        assert!(out.iter().all(|m| m["type"] != "response.create"));

        let events = handle(&json!({"type": "response.output_item.added", "item": {"type": "function_call", "call_id": "c2", "name": "act"}}), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::Interrupted, Down::ToolCallStarted { .. }]));
        assert_eq!(out.last().unwrap()["type"], "conversation.item.truncate");
    }

    #[test]
    fn switches_replies_between_speech_and_text() {
        let mut out = Vec::new();
        encode(Up::SpeakReplies(false), &mut State::default(), &mut out);
        assert_eq!(out[0]["session"]["output_modalities"], json!(["text"]));
        let said = handle(&json!({"type": "response.output_text.delta", "delta": "Hi"}), &mut State::default(), &mut out);
        assert!(matches!(&said[..], [Down::Said(t)] if t == "Hi"));
    }

        #[test]
    fn defers_response_while_one_is_active() {
        let mut state = State { response_active: true, ..State::default() };
        let mut out = Vec::new();
        encode(Up::ToolResult { id: "c1".into(), name: "click".into(), result: json!({}) }, &mut state, &mut out);
        assert!(out.iter().all(|m| m["type"] != "response.create"));
        out.clear();
        handle(&json!({"type": "response.done"}), &mut state, &mut out);
        assert_eq!(out[0]["type"], "response.create");
    }
}
