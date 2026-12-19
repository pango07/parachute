//! OpenAI GPT-Live over WebSocket: a full-duplex voice that decides for
//! itself when to listen and when to speak. It has no tools of its own; it
//! delegates, and with client delegation each delegation becomes a `do_task`
//! call that the worker carries out. Its progress comes back as quiet
//! thinking and its outcome as commentary the voice may say aloud.
//!
//! The protocol is the same over both transports: WebRTC (`rtc.rs`), which
//! also carries the screen as video, and WebSocket, which carries audio only.
//! There are no turn or speech events: turns are inferred from when
//! transcripts and audible speech stop arriving.
//!
//! Over WebRTC the session goes on standby after a quiet spell (billed at a
//! lower rate, woken by speech), and pausing listening hangs up entirely and
//! reserves the next connection, so listening again starts it at once.

use std::time::Duration;

use anyhow::Context;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::time::Instant;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::{Down, SessionConfig, Up, b64_to_pcm, pcm_to_b64, rtc, ws_json, ws_text};
use crate::tools::DO_TASK;
use crate::worker::Report;

pub const DEFAULT_MODEL: &str = "gpt-live-1.2";

pub fn is_live(model: &str) -> bool {
    model.starts_with("gpt-live")
}

/// How long transcripts must stop for an utterance to count as finished.
const UTTERANCE_GAP: Duration = Duration::from_millis(700);
/// How long both sides must be quiet for the exchange to count as a turn.
const TURN_GAP: Duration = Duration::from_millis(1200);
/// How long to wait for the transcript to catch up with a delegation.
const TRANSCRIPT_WAIT: Duration = Duration::from_millis(600);
/// Output quieter than this is silence: over WebRTC the reply track never stops.
const AUDIBLE: i16 = 300;
/// Silence this soon after speech is a pause in it, and is played.
const PAUSE: Duration = Duration::from_millis(400);
/// Seconds without speech either way before a WebRTC session goes on standby.
const IDLE_TIMEOUT_S: u64 = 30;
/// Context appends are limited to 500 tokens.
const MAX_APPEND_CHARS: usize = 1800;
const CONTEXT_LINES: usize = 8;

/// What arrives from GPT-Live, whichever transport carries it.
#[derive(Debug)]
pub enum Incoming {
    Event(Value),
    Audio(Vec<i16>),
}

/// What goes to GPT-Live.
pub enum Outgoing {
    Event(Value),
    Audio(Vec<i16>),
}

/// A connected session: its events and audio in, ours out. A transport
/// failure arrives as an error on `incoming`.
pub struct Link {
    pub incoming: Receiver<anyhow::Result<Incoming>>,
    pub outgoing: mpsc::UnboundedSender<Outgoing>,
    /// Over WebRTC, dropping the link hangs up.
    pub _hangup: Option<rtc::Hangup>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Who {
    User,
    Parachute,
}

struct Pending {
    id: String,
    offset_ms: u64,
    deadline: Instant,
}

#[derive(Default)]
struct State {
    ready: bool,
    event_counter: u64,
    lines: Vec<(Who, String)>,
    /// How many lines had been handed to the worker by the last delegation.
    delegated_upto: usize,
    hearing: String,
    heard_until_ms: u64,
    last_heard: Option<Instant>,
    saying: String,
    last_said: Option<Instant>,
    last_audible: Option<Instant>,
    /// The user spoke after the voice last did, so new speech replaces whatever is still queued.
    spoke_since_output: bool,
    in_turn: bool,
    pending: Option<Pending>,
    delegation: Option<String>,
    /// GPT-Live delegates to a backend model it runs, not to Parachute's worker.
    backend: bool,
}

impl State {
    fn event_id(&mut self) -> String {
        self.event_counter += 1;
        format!("parachute_{}", self.event_counter)
    }

    fn next_deadline(&self) -> Option<Instant> {
        let utterance = self.last_heard.filter(|_| !self.hearing.is_empty()).map(|t| t + UTTERANCE_GAP);
        let turn = self.in_turn.then(|| self.last_activity().map(|t| t + TURN_GAP)).flatten();
        [utterance, turn, self.pending.as_ref().map(|p| p.deadline)].into_iter().flatten().min()
    }

    fn last_activity(&self) -> Option<Instant> {
        self.last_heard.max(self.last_said)
    }

    fn finish_utterance(&mut self) -> Option<Down> {
        let text = std::mem::take(&mut self.hearing).trim().to_string();
        if text.is_empty() {
            return None;
        }
        self.lines.push((Who::User, text.clone()));
        Some(Down::Heard(text))
    }

    fn finish_reply(&mut self) {
        let text = std::mem::take(&mut self.saying).trim().to_string();
        if !text.is_empty() {
            self.lines.push((Who::Parachute, text));
        }
    }

    /// What the user asked for, in their words, and the conversation leading up to it.
    /// The request is everything said since the last delegation: in full duplex the
    /// voice talks over the user ("On it") while they are still asking, so its
    /// replies do not mark where a request begins.
    fn task(&mut self) -> (String, String) {
        let since: Vec<&str> = self.lines[self.delegated_upto..]
            .iter()
            .filter(|(who, _)| *who == Who::User)
            .map(|(_, t)| t.as_str())
            .collect();
        let asked = if since.is_empty() {
            self.lines.iter().rev().find(|(who, _)| *who == Who::User).map(|(_, t)| t.clone()).unwrap_or_default()
        } else {
            since.join(" ")
        };
        let recent: Vec<String> = self.lines[self.lines.len().saturating_sub(CONTEXT_LINES)..]
            .iter()
            .map(|(who, t)| format!("{}: {t}", if *who == Who::User { "User" } else { "Parachute" }))
            .collect();
        self.delegated_upto = self.lines.len();
        (asked, recent.join("\n"))
    }

    /// Hands a delegation to the worker once its words are transcribed.
    fn delegate(&mut self) -> Vec<Down> {
        let Some(pending) = self.pending.take() else { return Vec::new() };
        let mut events: Vec<Down> = self.finish_utterance().into_iter().collect();
        self.finish_reply();
        let (task, context) = self.task();
        tracing::info!(id = %pending.id, %task, "delegated");
        self.delegation = Some(pending.id.clone());
        events.push(Down::ToolCall { id: pending.id, name: DO_TASK.into(), args: json!({"task": task, "context": context}) });
        events
    }

    /// Hung up: whatever was half heard or said is dropped, and a delegation
    /// still waiting for its words goes ahead without them.
    fn pause(&mut self) {
        self.finish_reply();
        self.hearing.clear();
        self.last_heard = None;
        self.heard_until_ms = 0;
        self.in_turn = false;
        self.ready = false;
    }

    /// A new session knows nothing of the last one: it is told what was said.
    fn resume(&mut self) -> Vec<Outgoing> {
        let recent: Vec<String> = self.lines[self.lines.len().saturating_sub(CONTEXT_LINES)..]
            .iter()
            .map(|(who, t)| format!("{}: {t}", if *who == Who::User { "User" } else { "Parachute" }))
            .collect();
        if recent.is_empty() {
            return Vec::new();
        }
        let note = format!("The conversation before listening was paused, for context:\n{}", recent.join("\n"));
        vec![Outgoing::Event(self.append("session.instructions.append", None, &note))]
    }

    fn append(&mut self, kind: &str, delegation: Option<&str>, content: &str) -> Value {
        let content: String = content.chars().take(MAX_APPEND_CHARS).collect();
        json!({"type": kind, "event_id": self.event_id(), "delegation_id": delegation, "content": content})
    }
}

/// The session's settings. Over WebRTC the audio format is negotiated
/// instead, and the session may go on standby.
fn session(config: &SessionConfig, model: &str, webrtc: bool) -> Value {
    let mut audio = json!({"output": {"voice": config.voice.as_deref().unwrap_or(super::openai::DEFAULT_VOICE)}});
    let delegation = match &config.backend {
        Some(backend) => json!({"type": "responses", "responses": backend}),
        None => json!({"type": "client"}),
    };
    let mut session = json!({"model": model, "instructions": config.instructions, "delegation": delegation});
    if webrtc {
        session["wake_policy"] = json!({"type": "speech"});
        session["idle_timeout_s"] = json!(IDLE_TIMEOUT_S);
    } else {
        audio["format"] = json!({"type": "audio/pcm", "rate": 24000});
    }
    session["audio"] = audio;
    session
}

/// The connection to GPT-Live: live, or, while listening is paused over
/// WebRTC, hung up with the next one reserved.
enum Line {
    Live(Link),
    Paused { reservation: Option<Box<rtc::Reservation>> },
}

pub async fn run(key: String, mut config: SessionConfig, mut up: Receiver<Up>, down: Sender<Down>) -> anyhow::Result<()> {
    let model = config.model.clone().unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let video = config.video.take();
    let settings = session(&config, &model, video.is_some());
    let mut line = Line::Live(match &video {
        Some(video) => rtc::connect(&key, settings.clone(), video.clone()).await?,
        None => websocket(&key, settings.clone()).await?,
    });
    let (reserved_tx, mut reserved_rx) = mpsc::channel::<anyhow::Result<rtc::Reservation>>(1);

    let mut state = State { backend: config.backend.is_some(), ..State::default() };
    loop {
        let mut outgoing = Vec::new();
        let mut events = Vec::new();
        let deadline = state.next_deadline();
        let refresh = match &line {
            Line::Paused { reservation: Some(r) } => Some(r.refresh_at()),
            _ => None,
        };
        tokio::select! {
            item = up.recv() => match item {
                None => return Ok(()),
                Some(Up::Listening(on)) => {
                    let Some(video) = &video else { continue };
                    match (on, &mut line) {
                        (false, Line::Live(link)) => {
                            let _ = link.outgoing.send(Outgoing::Event(json!({"type": "session.close"})));
                            tokio::time::sleep(CLOSE_FLUSH).await;
                            line = Line::Paused { reservation: None };
                            state.pause();
                            reserve(&key, &settings, video, &reserved_tx);
                        }
                        (true, Line::Paused { reservation }) => {
                            let link = match reservation.take() {
                                Some(reservation) => (*reservation).start().await,
                                None => rtc::connect(&key, settings.clone(), video.clone()).await,
                            }?;
                            line = Line::Live(link);
                            outgoing.extend(state.resume());
                        }
                        _ => {}
                    }
                }
                Some(item) => encode(item, &mut state, &mut outgoing),
            },
            item = incoming(&mut line) => {
                let item = item.context("GPT-Live closed the session")??;
                events = handle(item, &mut state, Instant::now())?;
            }
            reserved = reserved_rx.recv() => match (reserved, &mut line) {
                (Some(Ok(made)), Line::Paused { reservation }) => *reservation = Some(Box::new(made)),
                (Some(Err(e)), Line::Paused { .. }) => tracing::warn!("could not reserve a GPT-Live connection: {e:#}"),
                _ => {}
            },
            _ = sleep_until_system(refresh) => {
                if let Line::Paused { reservation: Some(r) } = &mut line
                    && let Err(e) = r.refresh(&key, &settings).await
                {
                    tracing::warn!("the GPT-Live reservation lapsed: {e:#}");
                    line = Line::Paused { reservation: None };
                    if let Some(video) = &video {
                        reserve(&key, &settings, video, &reserved_tx);
                    }
                }
            }
            _ = sleep_until(deadline) => events = tick(&mut state, Instant::now()),
        }
        for event in events {
            if down.send(event).await.is_err() {
                return Ok(());
            }
        }
        if let Line::Live(link) = &line {
            for item in outgoing {
                link.outgoing.send(item).context("GPT-Live connection closed")?;
            }
        }
    }
}

/// How long a closing session gets to send its goodbye before hanging up.
const CLOSE_FLUSH: Duration = Duration::from_millis(150);

fn reserve(key: &str, settings: &Value, video: &rtc::Video, done: &Sender<anyhow::Result<rtc::Reservation>>) {
    let (key, settings, video, done) = (key.to_string(), settings.clone(), video.clone(), done.clone());
    tokio::spawn(async move {
        let _ = done.send(rtc::Reservation::make(&key, &settings, video).await).await;
    });
}

async fn incoming(line: &mut Line) -> Option<anyhow::Result<Incoming>> {
    match line {
        Line::Live(link) => link.incoming.recv().await,
        Line::Paused { .. } => std::future::pending().await,
    }
}

async fn sleep_until_system(at: Option<std::time::SystemTime>) {
    match at {
        Some(at) => tokio::time::sleep(at.duration_since(std::time::SystemTime::now()).unwrap_or_default()).await,
        None => std::future::pending().await,
    }
}

/// The audio-only transport: everything, audio included, as JSON events on one socket.
async fn websocket(key: &str, session: Value) -> anyhow::Result<Link> {
    let mut request = "wss://api.openai.com/v1/live/sessions".into_client_request()?;
    request.headers_mut().insert("Authorization", format!("Bearer {key}").parse()?);
    let (ws, _) = connect_async(request).await.context("connect to OpenAI GPT-Live")?;
    let (mut tx, mut rx) = ws.split();
    tx.send(ws_text(&json!({"type": "session.start", "session": session}))).await?;

    let (incoming_tx, incoming) = mpsc::channel(512);
    tokio::spawn(async move {
        loop {
            let item = match rx.next().await {
                None => Err(anyhow::anyhow!("GPT-Live closed the session")),
                Some(Err(e)) => Err(anyhow::anyhow!("GPT-Live connection failed: {e}")),
                Some(Ok(Message::Close(frame))) => Err(anyhow::anyhow!(
                    "GPT-Live closed the session: {}",
                    frame.map(|f| f.reason.to_string()).unwrap_or_default()
                )),
                Some(Ok(m)) => match ws_json(&m) {
                    Some(v) if v["type"] == "session.output_audio.delta" => {
                        Ok(Incoming::Audio(b64_to_pcm(v["delta"].as_str().unwrap_or_default())))
                    }
                    Some(v) => Ok(Incoming::Event(v)),
                    None => continue,
                },
            };
            let failed = item.is_err();
            if incoming_tx.send(item).await.is_err() || failed {
                return;
            }
        }
    });
    let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel::<Outgoing>();
    tokio::spawn(async move {
        while let Some(item) = outgoing_rx.recv().await {
            let message = match item {
                Outgoing::Event(event) => event,
                Outgoing::Audio(samples) => json!({"type": "session.input_audio.append", "audio": pcm_to_b64(&samples)}),
            };
            if tx.send(ws_text(&message)).await.is_err() {
                return;
            }
        }
    });
    Ok(Link { incoming, outgoing, _hangup: None })
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn encode(up: Up, state: &mut State, out: &mut Vec<Outgoing>) {
    match up {
        Up::Audio(samples) => out.push(Outgoing::Audio(samples)),
        // There is no text turn, so a typed request goes as context. Not as an
        // instruction: those stand for the rest of the session, and GPT-Live
        // goes on acting on every request ever typed.
        Up::Text(text) => {
            state.finish_reply();
            state.lines.push((Who::User, text.clone()));
            let typed = format!("The user just typed this instead of saying it. Handle it now, exactly as if they had said it: \"{text}\"");
            out.push(Outgoing::Event(state.append("session.thinking.append", None, &typed)));
        }
        Up::Note(text) => out.push(Outgoing::Event(state.append("session.instructions.append", None, &text))),
        Up::Backend(event) => out.push(Outgoing::Event(event)),
        // The backend model's own reply is what GPT-Live passes on, so only
        // progress and a failure the backend never saw are worth adding.
        Up::Report(report) if state.backend => {
            let (kind, content) = match report {
                Report::Progress(text) => ("session.thinking.append", format!("Progress on the task: {text}")),
                Report::Failed(error) => ("session.instructions.append", format!("The task failed: {error}. Tell the user briefly.")),
                Report::Finished(_) | Report::NeedsUser(_) => return,
            };
            out.push(Outgoing::Event(state.append(kind, None, &content)));
        }
        Up::Report(report) => {
            let delegation = state.delegation.clone();
            let (kind, content) = match report {
                Report::Progress(text) => ("session.thinking.append", format!("Progress on the task: {text}")),
                Report::Finished(summary) => ("session.commentary.append", format!("The task is done. {summary}")),
                Report::NeedsUser(question) => ("session.commentary.append", format!("To continue, the assistant needs the user to answer: {question}")),
                Report::Failed(error) => ("session.commentary.append", format!("The task failed: {error}")),
            };
            out.push(Outgoing::Event(state.append(kind, delegation.as_deref(), &content)));
        }
        // The worker has taken the delegation; this also stands in for the voice's own acknowledgement.
        Up::ToolResult { id, name, .. } if name == DO_TASK => {
            out.push(Outgoing::Event(state.append(
                "session.thinking.append",
                Some(&id),
                "Your assistant has started on this. Its progress will follow.",
            )));
        }
        Up::Context(text) => out.push(Outgoing::Event(state.append("session.thinking.append", None, &text))),
        // The screen goes as video, not frames; there are no tools of its own;
        // and the session decides what is played and whether the mic is sent.
        Up::Frame(_) | Up::ToolResult { .. } | Up::SpeakReplies(_) | Up::Listening(_) => {}
    }
}

fn handle(item: Incoming, state: &mut State, now: Instant) -> anyhow::Result<Vec<Down>> {
    let v = match item {
        Incoming::Audio(pcm) => return Ok(speech(pcm, state, now)),
        Incoming::Event(v) => v,
    };
    let s = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or_default().to_string();
    let mut events = Vec::new();
    match v["type"].as_str().unwrap_or_default() {
        "session.started" if !std::mem::replace(&mut state.ready, true) => {
            tracing::info!(session = %s("/session/id"), "GPT-Live session started");
            events.push(Down::Ready);
        }
        "session.output_transcript.delta" => {
            // The voice answering means what the user said is complete.
            events.extend(state.finish_utterance());
            state.saying.push_str(&s("/delta"));
            state.last_said = Some(now);
            state.in_turn = true;
            events.push(Down::Said(s("/delta")));
        }
        "session.input_transcript.delta" => {
            let new_utterance = state.hearing.is_empty();
            state.hearing.push_str(&s("/delta"));
            state.last_heard = Some(now);
            state.heard_until_ms = state.heard_until_ms.max(v["end_ms"].as_u64().unwrap_or(0));
            if new_utterance {
                state.finish_reply();
                state.spoke_since_output = true;
                state.in_turn = true;
                events.push(Down::UserSpeaking);
            }
            if state.pending.as_ref().is_some_and(|p| state.heard_until_ms >= p.offset_ms) {
                events.extend(state.delegate());
            }
        }
        "session.delegation.created" => {
            let id = s("/delegation/id");
            let offset_ms = v["offset_ms"].as_u64().unwrap_or(0);
            let target = s("/delegation/target");
            tracing::info!(%id, %target, "delegation created");
            if state.backend && target == "responses" {
                events.extend(state.finish_utterance());
                state.finish_reply();
                state.delegated_upto = state.lines.len();
                events.push(Down::Delegated);
            } else if target != "client" {
                tracing::warn!(%id, target = %s("/delegation/target"), "delegation not meant for this client");
            } else {
                state.pending = Some(Pending { id, offset_ms, deadline: now + TRANSCRIPT_WAIT });
                if state.heard_until_ms >= offset_ms {
                    events.extend(state.delegate());
                }
            }
        }
        "response.event" => events.push(Down::Backend(v["event"].clone())),
        // An error from a request to the backend can only reach it this way.
        "error" if state.backend => {
            tracing::warn!(error = %v["error"], "GPT-Live error");
            events.push(Down::Backend(v.clone()));
        }
        "session.paused" => tracing::info!("GPT-Live on standby"),
        "session.resumed" => tracing::info!("GPT-Live awake"),
        "session.usage.updated" => {
            tracing::debug!(seconds = %v["usage"]["seconds"], context = %v["context_window"]["usage_ratio"], "GPT-Live usage")
        }
        "session.closed" => anyhow::bail!("GPT-Live closed the session: {}", v.get("reason").unwrap_or(&v["session"]["reason"])),
        "error" => tracing::warn!(error = %v["error"], "GPT-Live error"),
        _ => {}
    }
    Ok(events)
}

/// The voice's audio: played while it speaks, and counted as speaking only when audible.
fn speech(pcm: Vec<i16>, state: &mut State, now: Instant) -> Vec<Down> {
    let audible = pcm.iter().any(|s| s.unsigned_abs() > AUDIBLE as u16);
    let mut events = Vec::new();
    if audible {
        if std::mem::take(&mut state.spoke_since_output) {
            events.push(Down::Interrupted);
        }
        state.last_audible = Some(now);
        state.last_said = Some(now);
        state.in_turn = true;
    }
    if state.last_audible.is_some_and(|t| now < t + PAUSE) {
        events.push(Down::Audio(pcm));
    }
    events
}

/// Whatever was waiting on silence or on the transcript.
fn tick(state: &mut State, now: Instant) -> Vec<Down> {
    let mut events = Vec::new();
    if state.pending.as_ref().is_some_and(|p| now >= p.deadline) {
        events.extend(state.delegate());
    }
    if state.last_heard.is_some_and(|t| now >= t + UTTERANCE_GAP) {
        events.extend(state.finish_utterance());
    }
    if state.in_turn && state.last_activity().is_some_and(|t| now >= t + TURN_GAP) {
        events.extend(state.finish_utterance());
        state.finish_reply();
        state.in_turn = false;
        events.push(Down::TurnComplete);
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(state: &mut State, text: &str, end_ms: u64, now: Instant) -> Vec<Down> {
        handle(Incoming::Event(json!({"type": "session.input_transcript.delta", "delta": text, "start_ms": 0, "end_ms": end_ms})), state, now).unwrap()
    }

    #[test]
    fn a_delegation_waits_for_its_words() {
        let mut state = State::default();
        let now = Instant::now();
        assert!(matches!(&heard(&mut state, "Open ", 400, now)[..], [Down::UserSpeaking]));
        let created = json!({"type": "session.delegation.created", "offset_ms": 900, "delegation": {"id": "d1", "type": "delegation", "target": "client"}});
        let early = handle(Incoming::Event(created), &mut state, now).unwrap();
        assert!(early.is_empty());
        let events = heard(&mut state, "my calendar.", 950, now);
        let [Down::Heard(said), Down::ToolCall { id, name, args }] = &events[..] else { panic!("{events:?}") };
        assert_eq!((said.as_str(), id.as_str(), name.as_str()), ("Open my calendar.", "d1", DO_TASK));
        assert_eq!(args["task"], "Open my calendar.");
        assert_eq!(args["context"], "User: Open my calendar.");
    }

    #[test]
    fn a_delegation_goes_ahead_without_a_transcript() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "Scroll down.", 300, now);
        let created = json!({"type": "session.delegation.created", "offset_ms": 5000, "delegation": {"id": "d1", "target": "client"}});
        handle(Incoming::Event(created), &mut state, now).unwrap();
        assert!(tick(&mut state, now).is_empty());
        let events = tick(&mut state, now + TRANSCRIPT_WAIT);
        assert!(events.iter().any(|e| matches!(e, Down::ToolCall { id, .. } if id == "d1")));
    }

    #[test]
    fn each_task_carries_only_the_new_request() {
        let mut state =
            State { lines: vec![(Who::User, "Open Mail.".into()), (Who::Parachute, "Opening Mail.".into())], ..State::default() };
        state.task();
        state.lines.push((Who::User, "Now archive it.".into()));
        let (task, context) = state.task();
        assert_eq!(task, "Now archive it.");
        assert!(context.starts_with("User: Open Mail.\nParachute: Opening Mail."));
        // The voice acknowledging mid-request does not cut the request short.
        state.lines.push((Who::User, "Go to Theo's channel and".into()));
        state.lines.push((Who::Parachute, "On it.".into()));
        state.lines.push((Who::User, "copy his latest four videos.".into()));
        assert_eq!(state.task().0, "Go to Theo's channel and copy his latest four videos.");
    }

    #[test]
    fn turns_end_on_silence() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "Hi there", 300, now);
        let reply = handle(Incoming::Audio(vec![0, 4000, -4000]), &mut state, now).unwrap();
        assert!(matches!(&reply[..], [Down::Interrupted, Down::Audio(_)]));
        let events = tick(&mut state, now + TURN_GAP);
        assert!(matches!(&events[..], [Down::Heard(t), Down::TurnComplete] if t == "Hi there"));
        assert!(state.next_deadline().is_none());
    }

    #[test]
    fn silence_is_neither_speech_nor_played() {
        let mut state = State::default();
        let now = Instant::now();
        assert!(speech(vec![0, 12, -40], &mut state, now).is_empty());
        assert!(matches!(&speech(vec![2000], &mut state, now)[..], [Down::Audio(_)]));
        assert!(matches!(&speech(vec![0], &mut state, now + PAUSE / 2)[..], [Down::Audio(_)]));
        assert!(speech(vec![0], &mut state, now + PAUSE).is_empty());
        assert!(!state.in_turn || state.last_said == Some(now));
    }

    #[test]
    fn reports_go_to_the_delegation() {
        let mut state = State { delegation: Some("d1".into()), ..State::default() };
        let mut out = Vec::new();
        encode(Up::Report(Report::Finished("Sent.".into())), &mut state, &mut out);
        encode(Up::Context("Pointer at 1,2.".into()), &mut state, &mut out);
        let [Outgoing::Event(report), Outgoing::Event(context)] = &out[..] else { panic!() };
        assert_eq!(report["type"], "session.commentary.append");
        assert_eq!(report["delegation_id"], "d1");
        assert_eq!(context["type"], "session.thinking.append");
        assert!(context["delegation_id"].is_null());
    }

    fn delegation(state: &mut State, id: &str, offset_ms: u64, now: Instant) -> Vec<Down> {
        let created = json!({"type": "session.delegation.created", "offset_ms": offset_ms, "delegation": {"id": id, "target": "client"}});
        handle(Incoming::Event(created), state, now).unwrap()
    }

    fn task_of(events: &[Down]) -> (&str, &Value) {
        match events.iter().find(|e| matches!(e, Down::ToolCall { .. })) {
            Some(Down::ToolCall { id, args, .. }) => (id.as_str(), args),
            _ => panic!("no delegation in {events:?}"),
        }
    }

    #[test]
    fn a_delegation_waits_for_its_words_no_longer_than_transcript_wait() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "Open ", 400, now);
        assert!(delegation(&mut state, "d1", 900, now).is_empty());
        assert!(state.next_deadline().is_some_and(|at| at <= now + TRANSCRIPT_WAIT));
        assert!(tick(&mut state, now + TRANSCRIPT_WAIT - Duration::from_millis(1)).is_empty());
        assert!(state.pending.is_some());

        let events = tick(&mut state, now + TRANSCRIPT_WAIT);
        let [Down::Heard(said), Down::ToolCall { id, name, args }] = &events[..] else { panic!("{events:?}") };
        assert_eq!((said.as_str(), id.as_str(), name.as_str()), ("Open", "d1", DO_TASK));
        // Without the rest of the transcript, it goes with what was heard.
        assert_eq!(args["task"], "Open");
        assert!(state.pending.is_none());
        assert_eq!(state.delegation.as_deref(), Some("d1"));
    }

    #[test]
    fn a_delegation_already_transcribed_goes_at_once() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "Mute the call.", 1200, now);
        let events = delegation(&mut state, "d1", 900, now);
        let [Down::Heard(said), Down::ToolCall { id, args, .. }] = &events[..] else { panic!("{events:?}") };
        assert_eq!((said.as_str(), id.as_str()), ("Mute the call.", "d1"));
        assert_eq!(args["task"], "Mute the call.");
    }

    #[test]
    fn a_delegation_for_another_target_is_ignored() {
        let mut state = State::default();
        let now = Instant::now();
        let created = json!({"type": "session.delegation.created", "offset_ms": 0, "delegation": {"id": "d1", "target": "server"}});
        assert!(handle(Incoming::Event(created), &mut state, now).unwrap().is_empty());
        assert!(state.pending.is_none());
        assert!(tick(&mut state, now + TRANSCRIPT_WAIT).is_empty());
    }

    #[test]
    fn each_delegation_carries_what_was_said_since_the_last() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "Open Mail.", 500, now);
        handle(Incoming::Event(json!({"type": "session.output_transcript.delta", "delta": "Opening Mail."})), &mut state, now).unwrap();
        let first = delegation(&mut state, "d1", 500, now);
        assert_eq!(task_of(&first).1["task"], "Open Mail.");

        heard(&mut state, "Archive the ", 1500, now);
        handle(Incoming::Event(json!({"type": "session.output_transcript.delta", "delta": "On it."})), &mut state, now).unwrap();
        heard(&mut state, "first message.", 2500, now);
        let events = delegation(&mut state, "d2", 2400, now);
        let (id, args) = task_of(&events);
        assert_eq!(id, "d2");
        assert_eq!(args["task"], "Archive the first message.");
        assert_eq!(
            args["context"],
            "User: Open Mail.\nParachute: Opening Mail.\nUser: Archive the\nParachute: On it.\nUser: first message."
        );
    }

    #[test]
    fn a_delegation_with_nothing_new_said_repeats_the_last_request() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "Scroll down.", 300, now);
        delegation(&mut state, "d1", 300, now);
        let again = delegation(&mut state, "d2", 300, now);
        assert_eq!(task_of(&again), ("d2", &json!({"task": "Scroll down.", "context": "User: Scroll down."})));
    }

    #[test]
    fn a_typed_request_joins_the_next_delegation() {
        let mut state = State::default();
        let mut out = Vec::new();
        encode(Up::Text("Rename it to Q3.".into()), &mut state, &mut out);
        let [Outgoing::Event(event)] = &out[..] else { panic!() };
        assert_eq!(event["type"], "session.thinking.append");
        assert!(event["content"].as_str().unwrap().contains("\"Rename it to Q3.\""));
        let events = delegation(&mut state, "d1", 0, Instant::now());
        assert_eq!(task_of(&events).1["task"], "Rename it to Q3.");
    }

    #[test]
    fn every_report_goes_to_the_current_delegation() {
        let mut state = State { delegation: Some("d7".into()), ..State::default() };
        let mut out = Vec::new();
        for report in [
            Report::Progress("Two left.".into()),
            Report::Finished("Sent.".into()),
            Report::NeedsUser("Which one?".into()),
            Report::Failed("no window".into()),
        ] {
            encode(Up::Report(report), &mut state, &mut out);
        }
        let sent: Vec<(&str, &str)> = out
            .iter()
            .map(|o| match o {
                Outgoing::Event(e) => {
                    assert_eq!(e["delegation_id"], "d7");
                    (e["type"].as_str().unwrap(), e["content"].as_str().unwrap())
                }
                Outgoing::Audio(_) => panic!(),
            })
            .collect();
        assert_eq!(
            sent,
            [
                ("session.thinking.append", "Progress on the task: Two left."),
                ("session.commentary.append", "The task is done. Sent."),
                ("session.commentary.append", "To continue, the assistant needs the user to answer: Which one?"),
                ("session.commentary.append", "The task failed: no window"),
            ]
        );
    }

    #[test]
    fn taking_a_delegation_is_acknowledged_to_it_and_other_inputs_send_nothing() {
        let mut state = State::default();
        let mut out = Vec::new();
        encode(Up::ToolResult { id: "d3".into(), name: DO_TASK.into(), result: json!({}) }, &mut state, &mut out);
        encode(Up::ToolResult { id: "c1".into(), name: "act".into(), result: json!({}) }, &mut state, &mut out);
        encode(Up::Frame(crate::capture::Frame { jpeg: vec![1], version: 1 }), &mut state, &mut out);
        encode(Up::SpeakReplies(false), &mut state, &mut out);
        encode(Up::Listening(false), &mut state, &mut out);
        let [Outgoing::Event(ack)] = &out[..] else { panic!() };
        assert_eq!(ack["type"], "session.thinking.append");
        assert_eq!(ack["delegation_id"], "d3");

        encode(Up::Note("The user stopped the task.".into()), &mut state, &mut out);
        encode(Up::Audio(vec![1, 2]), &mut state, &mut out);
        let [_, Outgoing::Event(note), Outgoing::Audio(samples)] = &out[..] else { panic!() };
        assert_eq!(note["type"], "session.instructions.append");
        assert!(note["delegation_id"].is_null());
        assert_eq!(samples, &[1, 2]);
    }

    #[test]
    fn appends_have_unique_ids_and_are_cut_to_the_limit() {
        let mut state = State::default();
        let mut out = Vec::new();
        encode(Up::Context("é".repeat(MAX_APPEND_CHARS + 50)), &mut state, &mut out);
        encode(Up::Context("short".into()), &mut state, &mut out);
        let [Outgoing::Event(long), Outgoing::Event(short)] = &out[..] else { panic!() };
        assert_eq!(long["content"].as_str().unwrap().chars().count(), MAX_APPEND_CHARS);
        assert_eq!((long["event_id"].as_str(), short["event_id"].as_str()), (Some("parachute_1"), Some("parachute_2")));
    }

    #[test]
    fn hanging_up_drops_what_was_half_heard() {
        let mut state = State::default();
        let now = Instant::now();
        assert!(matches!(&handle(Incoming::Event(json!({"type": "session.started"})), &mut state, now).unwrap()[..], [Down::Ready]));
        heard(&mut state, "Open my", 900, now);
        handle(Incoming::Event(json!({"type": "session.output_transcript.delta", "delta": "Sure, opening"})), &mut state, now).unwrap();
        heard(&mut state, "Never mind", 1500, now);
        state.pause();

        assert!(state.hearing.is_empty() && state.heard_until_ms == 0 && !state.in_turn);
        assert!(tick(&mut state, now + TURN_GAP).is_empty());
        // What the voice had said is kept; the unfinished words are not.
        assert_eq!(state.lines, [(Who::User, "Open my".to_string()), (Who::Parachute, "Sure, opening".to_string())]);
        // A new session is ready again and told the conversation so far.
        assert!(matches!(&handle(Incoming::Event(json!({"type": "session.started"})), &mut state, now).unwrap()[..], [Down::Ready]));
        let [Outgoing::Event(note)] = &state.resume()[..] else { panic!() };
        assert_eq!(note["type"], "session.instructions.append");
        assert!(note["content"].as_str().unwrap().ends_with("User: Open my\nParachute: Sure, opening"));
    }

    #[test]
    fn a_delegation_waiting_at_hang_up_goes_ahead_without_its_words() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "Open my", 400, now);
        delegation(&mut state, "d1", 2000, now);
        state.pause();
        let events = tick(&mut state, now + TRANSCRIPT_WAIT);
        let [Down::ToolCall { id, args, .. }] = &events[..] else { panic!("{events:?}") };
        assert_eq!(id, "d1");
        assert_eq!(args["task"], "");
    }

    #[test]
    fn resuming_a_session_with_no_history_sends_nothing() {
        assert!(State::default().resume().is_empty());
    }

    #[test]
    fn the_voice_answering_completes_what_the_user_said() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "What time ", 300, now);
        assert!(heard(&mut state, "is it?", 600, now).is_empty());
        let events = handle(Incoming::Event(json!({"type": "session.output_transcript.delta", "delta": "It's noon."})), &mut state, now).unwrap();
        assert!(matches!(&events[..], [Down::Heard(h), Down::Said(s)] if h == "What time is it?" && s == "It's noon."));
    }

    #[test]
    fn an_utterance_ends_after_a_gap_in_transcripts() {
        let mut state = State::default();
        let now = Instant::now();
        heard(&mut state, "Hello", 300, now);
        assert!(tick(&mut state, now + UTTERANCE_GAP - Duration::from_millis(1)).is_empty());
        assert!(matches!(&tick(&mut state, now + UTTERANCE_GAP)[..], [Down::Heard(t)] if t == "Hello"));
    }

    #[test]
    fn the_session_closing_is_an_error() {
        let closed = json!({"type": "session.closed", "reason": "idle"});
        let error = handle(Incoming::Event(closed), &mut State::default(), Instant::now()).unwrap_err();
        assert!(error.to_string().contains("idle"));
        for quiet in ["session.paused", "session.resumed", "session.usage.updated", "error", "something.new"] {
            assert!(handle(Incoming::Event(json!({"type": quiet})), &mut State::default(), Instant::now()).unwrap().is_empty());
        }
    }

    #[test]
    fn session_settings_depend_on_the_transport() {
        let config = SessionConfig {
            model: None,
            voice: None,
            instructions: "Hi.".into(),
            tools: Vec::new(),
            quiet_tools: &[],
            speak_replies: true,
            video: None,
            backend: None,
        };
        let socket = session(&config, DEFAULT_MODEL, false);
        assert_eq!(socket["delegation"], json!({"type": "client"}));
        assert_eq!(socket["audio"]["format"], json!({"type": "audio/pcm", "rate": 24000}));
        assert_eq!(socket["audio"]["output"]["voice"], super::super::openai::DEFAULT_VOICE);
        assert!(socket.get("wake_policy").is_none());

        let webrtc = session(&config, DEFAULT_MODEL, true);
        assert_eq!(webrtc["wake_policy"], json!({"type": "speech"}));
        assert_eq!(webrtc["idle_timeout_s"], IDLE_TIMEOUT_S);
        assert!(webrtc["audio"].get("format").is_none());

        let backend = json!({"model": "gpt-6.1-terra", "tools": []});
        let delegated = session(&SessionConfig { backend: Some(backend.clone()), ..config }, DEFAULT_MODEL, false);
        assert_eq!(delegated["delegation"], json!({"type": "responses", "responses": backend}));
    }

    fn backend_state() -> State {
        State { backend: true, ..State::default() }
    }

    #[test]
    fn a_backend_delegation_starts_at_once_and_its_events_pass_through() {
        let mut state = backend_state();
        let now = Instant::now();
        heard(&mut state, "Open Calculator", 500, now);
        let created = json!({"type": "session.delegation.created", "offset_ms": 900, "delegation": {"id": "d1", "target": "responses"}});
        let events = handle(Incoming::Event(created), &mut state, now).unwrap();
        assert!(matches!(&events[..], [Down::Heard(text), Down::Delegated] if text == "Open Calculator"), "{events:?}");
        assert!(state.pending.is_none(), "nothing waits for a transcript");

        let nested = json!({"type": "response.output_item.added", "item": {"type": "function_call"}});
        let events = handle(Incoming::Event(json!({"type": "response.event", "delegation_id": "d1", "event": nested})), &mut state, now).unwrap();
        assert!(matches!(&events[..], [Down::Backend(event)] if *event == nested));

        let error = json!({"type": "error", "error": {"code": "invalid_request_error"}});
        let events = handle(Incoming::Event(error.clone()), &mut state, now).unwrap();
        assert!(matches!(&events[..], [Down::Backend(event)] if *event == error));
    }

    #[test]
    fn without_a_backend_errors_are_only_logged_and_client_delegations_wait() {
        let mut state = State::default();
        let now = Instant::now();
        let error = json!({"type": "error", "error": {"code": "x"}});
        assert!(handle(Incoming::Event(error), &mut state, now).unwrap().is_empty());
        let created = json!({"type": "session.delegation.created", "offset_ms": 900, "delegation": {"id": "d1", "target": "responses"}});
        assert!(handle(Incoming::Event(created), &mut state, now).unwrap().is_empty(), "not meant for this client");
    }

    #[test]
    fn with_a_backend_its_reply_is_what_gpt_live_passes_on() {
        let mut state = backend_state();
        let mut out = Vec::new();
        encode(Up::Report(Report::Finished("Done.".into())), &mut state, &mut out);
        encode(Up::Report(Report::NeedsUser("Which one?".into())), &mut state, &mut out);
        assert!(out.is_empty(), "the backend's own reply says this");

        encode(Up::Report(Report::Progress("Two left.".into())), &mut state, &mut out);
        encode(Up::Report(Report::Failed("no window".into())), &mut state, &mut out);
        let request = json!({"type": "response.create"});
        encode(Up::Backend(request.clone()), &mut state, &mut out);
        let [Outgoing::Event(progress), Outgoing::Event(failed), Outgoing::Event(sent)] = &out[..] else { panic!() };
        assert_eq!((progress["type"].as_str(), progress["delegation_id"].is_null()), (Some("session.thinking.append"), true));
        assert_eq!(failed["type"], "session.instructions.append");
        assert!(failed["content"].as_str().unwrap().contains("no window"));
        assert_eq!(*sent, request);
    }
}
