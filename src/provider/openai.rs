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
        Up::Listening(true) | Up::Backend(_) => {}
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

    fn config(speak_replies: bool, voice: Option<&str>) -> SessionConfig {
        SessionConfig {
            model: None,
            voice: voice.map(str::to_string),
            instructions: "Be brief.".into(),
            tools: vec![crate::tools::ToolSpec {
                name: "act",
                description: "Operate the Mac.",
                parameters: json!({"type": "object", "properties": {"commands": {"type": "string"}}}),
            }],
            quiet_tools: &["ignore"],
            speak_replies,
            video: None,
            backend: None,
        }
    }

    fn types(out: &[Value]) -> Vec<&str> {
        out.iter().map(|m| m["type"].as_str().unwrap()).collect()
    }

    fn creates(out: &[Value]) -> usize {
        out.iter().filter(|m| m["type"] == "response.create").count()
    }

    #[test]
    fn session_update_declares_tools_audio_and_turn_taking() {
        let update = session_update(&config(true, None), "gpt-realtime-x");
        assert_eq!(update["type"], "session.update");
        let session = &update["session"];
        assert_eq!(session["type"], "realtime");
        assert_eq!(session["model"], "gpt-realtime-x");
        assert_eq!(session["instructions"], "Be brief.");
        assert_eq!(session["output_modalities"], json!(["audio"]));
        assert_eq!(
            session["tools"],
            json!([{"type": "function", "name": "act", "description": "Operate the Mac.",
                "parameters": {"type": "object", "properties": {"commands": {"type": "string"}}}}])
        );
        assert_eq!(session["tool_choice"], "auto");
        assert_eq!(session["parallel_tool_calls"], false);

        let input = &session["audio"]["input"];
        assert_eq!(input["format"], json!({"type": "audio/pcm", "rate": 24000}));
        assert_eq!(input["transcription"]["model"], "gpt-transcribe");
        let turns = &input["turn_detection"];
        assert_eq!(turns["type"], "semantic_vad");
        assert_eq!(turns["create_response"], true);
        // Interrupting is decided here, not by the server's voice detection.
        assert_eq!(turns["interrupt_response"], false);

        let output = &session["audio"]["output"];
        assert_eq!(output["format"], json!({"type": "audio/pcm", "rate": 24000}));
        assert_eq!(output["voice"], DEFAULT_VOICE);
    }

    #[test]
    fn session_update_honours_the_chosen_voice_and_text_replies() {
        let session = &session_update(&config(false, Some("cedar")), DEFAULT_MODEL)["session"];
        assert_eq!(session["output_modalities"], json!(["text"]));
        assert_eq!(session["audio"]["output"]["voice"], "cedar");
        // Quiet tools are still offered to the model; only their handling differs.
        assert_eq!(session["tools"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_frame_is_an_image_item_that_asks_for_no_reply() {
        let mut state = State::default();
        let mut out = Vec::new();
        encode(Up::Frame(crate::capture::Frame { jpeg: vec![0xff, 0xd8], version: 7 }), &mut state, &mut out);
        assert_eq!(types(&out), ["conversation.item.create"]);
        let item = &out[0]["item"];
        assert_eq!(item["id"], "frame_1");
        assert_eq!(item["role"], "user");
        assert_eq!(item["content"][0]["type"], "input_image");
        assert_eq!(item["content"][0]["image_url"], format!("data:image/jpeg;base64,{}", B64.encode([0xff, 0xd8])));
        assert!(!state.response_active);
    }

    #[test]
    fn old_frames_are_deleted_oldest_first_as_new_ones_arrive() {
        let mut state = State::default();
        let mut out = Vec::new();
        for version in 0..FRAMES_KEPT as u64 {
            encode(Up::Frame(crate::capture::Frame { jpeg: vec![1], version }), &mut state, &mut out);
        }
        assert!(out.iter().all(|m| m["type"] != "conversation.item.delete"));
        for version in 0..3 {
            out.clear();
            encode(Up::Frame(crate::capture::Frame { jpeg: vec![1], version }), &mut state, &mut out);
            assert_eq!(types(&out), ["conversation.item.create", "conversation.item.delete"]);
            assert_eq!(out[1]["item_id"], format!("frame_{}", version + 1));
        }
        assert_eq!(state.frames, ["frame_4", "frame_5"]);
    }

    #[test]
    fn only_the_latest_context_is_kept_and_it_asks_for_no_reply() {
        let mut state = State::default();
        let mut out = Vec::new();
        encode(Up::Context("Pointer over Save.".into()), &mut state, &mut out);
        assert_eq!(types(&out), ["conversation.item.create"]);
        assert_eq!(out[0]["item"]["role"], "system");
        assert_eq!(out[0]["item"]["content"][0], json!({"type": "input_text", "text": "Pointer over Save."}));
        let first = out[0]["item"]["id"].clone();

        // Frames and contexts share one counter, so ids never collide.
        encode(Up::Frame(crate::capture::Frame { jpeg: vec![1], version: 0 }), &mut state, &mut out);
        out.clear();
        encode(Up::Context("Pointer over Cancel.".into()), &mut state, &mut out);
        assert_eq!(types(&out), ["conversation.item.create", "conversation.item.delete"]);
        assert_eq!(out[0]["item"]["id"], "context_3");
        assert_eq!(out[1]["item_id"], first);
        assert_eq!(state.frames.len(), 1);
        assert_eq!(creates(&out), 0);
    }

    #[test]
    fn typed_text_and_notes_are_user_messages_that_ask_for_a_reply() {
        for up in [Up::Text("Open Mail".into()), Up::Note("The user stopped the task.".into())] {
            let mut state = State::default();
            let mut out = Vec::new();
            encode(up, &mut state, &mut out);
            assert_eq!(types(&out), ["conversation.item.create", "response.create"]);
            assert_eq!(out[0]["item"]["role"], "user");
            assert_eq!(out[0]["item"]["content"][0]["type"], "input_text");
            assert!(state.response_active);
        }
    }

    #[test]
    fn a_report_is_relayed_as_a_message_that_asks_for_a_reply() {
        let mut state = State::default();
        let mut out = Vec::new();
        encode(Up::Report(crate::worker::Report::Finished("Sent.".into())), &mut state, &mut out);
        assert_eq!(types(&out), ["conversation.item.create", "response.create"]);
        assert_eq!(out[0]["item"]["content"][0]["text"], "[Task finished. Tell the user briefly: Sent.]");
    }

    #[test]
    fn a_tool_result_is_a_call_output_that_asks_for_a_reply() {
        let mut state = State { quiet_tools: &["ignore"], ..State::default() };
        let mut out = Vec::new();
        encode(Up::ToolResult { id: "c9".into(), name: "act".into(), result: json!({"ok": true}) }, &mut state, &mut out);
        assert_eq!(types(&out), ["conversation.item.create", "response.create"]);
        assert_eq!(out[0]["item"], json!({"type": "function_call_output", "call_id": "c9", "output": "{\"ok\":true}"}));
    }

    #[test]
    fn a_quiet_tool_result_neither_asks_for_a_reply_nor_queues_one() {
        let mut state = State { quiet_tools: &["ignore"], response_active: true, ..State::default() };
        let mut out = Vec::new();
        encode(Up::ToolResult { id: "c1".into(), name: "ignore".into(), result: json!({}) }, &mut state, &mut out);
        assert_eq!(types(&out), ["conversation.item.create"]);
        assert!(!state.create_pending);
        out.clear();
        handle(&json!({"type": "response.done"}), &mut state, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn replies_asked_for_during_a_response_are_sent_once_when_it_is_done() {
        let mut state = State::default();
        let mut out = Vec::new();
        assert!(handle(&json!({"type": "response.created"}), &mut state, &mut out).is_empty());
        encode(Up::Text("one".into()), &mut state, &mut out);
        encode(Up::ToolResult { id: "c1".into(), name: "act".into(), result: json!({}) }, &mut state, &mut out);
        assert_eq!(creates(&out), 0);
        assert!(state.create_pending);

        out.clear();
        let events = handle(&json!({"type": "response.done"}), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::TurnComplete]));
        assert_eq!(types(&out), ["response.create"]);
        assert!(state.response_active && !state.create_pending);

        // The deferred reply is now the active one; its end asks for nothing more.
        out.clear();
        let events = handle(&json!({"type": "response.done"}), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::TurnComplete]));
        assert!(out.is_empty());
        assert!(!state.response_active);

        encode(Up::Text("two".into()), &mut state, &mut out);
        assert_eq!(creates(&out), 1);
    }

    #[test]
    fn mic_audio_is_appended_and_pausing_clears_it() {
        let mut state = State::default();
        let mut out = Vec::new();
        encode(Up::Audio(vec![1, -2]), &mut state, &mut out);
        assert_eq!(out[0], json!({"type": "input_audio_buffer.append", "audio": pcm_to_b64(&[1, -2])}));
        out.clear();
        encode(Up::Listening(true), &mut state, &mut out);
        assert!(out.is_empty());
        encode(Up::Listening(false), &mut state, &mut out);
        assert_eq!(types(&out), ["input_audio_buffer.clear"]);
        encode(Up::SpeakReplies(true), &mut state, &mut out);
        assert_eq!(out[1]["session"], json!({"type": "realtime", "output_modalities": ["audio"]}));
    }

    #[test]
    fn ready_only_on_the_first_session_update() {
        let mut state = State::default();
        let mut out = Vec::new();
        assert!(matches!(&handle(&json!({"type": "session.updated"}), &mut state, &mut out)[..], [Down::Ready]));
        assert!(handle(&json!({"type": "session.updated"}), &mut state, &mut out).is_empty());
        assert!(out.is_empty());
    }

    fn audio_delta(item_id: &str, samples: &[i16]) -> Value {
        json!({"type": "response.output_audio.delta", "item_id": item_id, "delta": pcm_to_b64(samples)})
    }

    #[test]
    fn audio_deltas_play_and_add_up_per_item() {
        let mut state = State::default();
        let mut out = Vec::new();
        let events = handle(&audio_delta("a", &[5, -5]), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::Audio(pcm)] if pcm == &[5, -5]));
        let half_second = vec![0; OUTPUT_RATE as usize / 2];
        let events = handle(&audio_delta("a", &half_second), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::Audio(pcm)] if pcm.len() == half_second.len()));
        let speaking = state.speaking.as_ref().unwrap();
        assert_eq!(speaking.item_id, "a");
        assert!((speaking.total_ms - (500.0 + 2.0 * 1000.0 / OUTPUT_RATE as f64)).abs() < 1e-6);
        assert!(out.is_empty());
    }

    #[test]
    fn a_new_reply_cuts_off_the_one_still_playing_where_it_was() {
        let mut state = State::default();
        let mut out = Vec::new();
        state.speaking = Some(Speaking { item_id: "old".into(), started: Instant::now(), total_ms: 60_000.0 });
        let events = handle(&audio_delta("new", &[1]), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::Interrupted, Down::Audio(_)]));
        assert_eq!(types(&out), ["conversation.item.truncate"]);
        assert_eq!(out[0]["item_id"], "old");
        assert_eq!(out[0]["content_index"], 0);
        assert!(out[0]["audio_end_ms"].as_u64().unwrap() < 60_000);
        assert_eq!(state.speaking.as_ref().unwrap().item_id, "new");
    }

    #[test]
    fn a_reply_that_finished_playing_is_not_truncated() {
        let mut state = State::default();
        let mut out = Vec::new();
        state.speaking = Some(Speaking { item_id: "old".into(), started: Instant::now(), total_ms: 0.0 });
        let events = handle(&audio_delta("new", &[1]), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::Audio(_)]));
        assert!(out.is_empty());
    }

    #[test]
    fn transcripts_and_speech_map_to_events() {
        let mut state = State::default();
        let mut out = Vec::new();
        let mut one = |v: Value| handle(&v, &mut state, &mut out);
        assert!(matches!(&one(json!({"type": "response.output_audio_transcript.delta", "delta": "Sure"}))[..], [Down::Said(t)] if t == "Sure"));
        assert!(matches!(
            &one(json!({"type": "conversation.item.input_audio_transcription.completed", "transcript": "open mail"}))[..],
            [Down::Heard(t)] if t == "open mail"
        ));
        assert!(matches!(&one(json!({"type": "input_audio_buffer.speech_started"}))[..], [Down::UserSpeaking]));
        for quiet in [
            json!({"type": "input_audio_buffer.speech_stopped"}),
            json!({"type": "conversation.item.input_audio_transcription.failed", "error": {}}),
            json!({"type": "error", "error": {"message": "x"}}),
            json!({"type": "rate_limits.updated"}),
            json!({"type": "response.output_item.added", "item": {"type": "message", "id": "m1"}}),
            json!({}),
        ] {
            assert!(one(quiet).is_empty());
        }
        assert!(out.is_empty());
    }

    #[test]
    fn a_completed_call_carries_its_parsed_arguments() {
        let mut state = State::default();
        let mut out = Vec::new();
        handle(&json!({"type": "response.output_item.added", "item": {"type": "function_call", "id": "i1", "call_id": "c1", "name": "act"}}), &mut state, &mut out);
        let done = handle(
            &json!({"type": "response.function_call_arguments.done", "item_id": "i1", "call_id": "c1", "name": "act", "arguments": "{\"commands\":\"k return\"}"}),
            &mut state,
            &mut out,
        );
        let [Down::ToolCall { id, name, args }] = &done[..] else { panic!("{done:?}") };
        assert_eq!((id.as_str(), name.as_str()), ("c1", "act"));
        assert_eq!(args, &json!({"commands": "k return"}));
        // The item is forgotten once its call is complete.
        assert!(state.call_ids.is_empty());

        let broken = handle(
            &json!({"type": "response.function_call_arguments.done", "item_id": "i2", "call_id": "c2", "name": "act", "arguments": "{\"comm"}),
            &mut state,
            &mut out,
        );
        assert!(matches!(&broken[..], [Down::ToolCall { args, .. }] if args == &json!({})));
    }

    #[test]
    fn a_call_starting_with_nothing_playing_interrupts_nothing() {
        let mut state = State::default();
        let mut out = Vec::new();
        let events = handle(&json!({"type": "response.output_item.added", "item": {"type": "function_call", "id": "i1", "call_id": "c1", "name": "act"}}), &mut state, &mut out);
        assert!(matches!(&events[..], [Down::ToolCallStarted { id, name }] if id == "c1" && name == "act"));
        assert!(out.is_empty());
        assert_eq!(state.call_ids.get("i1").map(String::as_str), Some("c1"));
    }
}
