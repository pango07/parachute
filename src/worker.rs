//! The worker: a reasoning model that carries out a task on screen until it
//! is done. The voice model hands it the task and relays what it reports. A
//! realtime voice model is tuned to hand the turn back to the user, so it
//! stops mid-task; the worker's only ways out of its loop are `done` and
//! `ask_user`.
//!
//! It talks to the Responses API over one persistent WebSocket ("WebSocket
//! mode"), opened before a task needs it. The connection keeps the last
//! response in memory, so each step sends only what is new; that halves the
//! time per step against a fresh HTTP request. `act` commands run while the
//! model is still writing the rest of the call.
//!
//! With GPT-Live it can instead be the model GPT-Live delegates to
//! ("Responses delegation"): the same loop, but requests go through the
//! voice session and the response starts the moment GPT-Live hands it a
//! request, with the conversation already in it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use anyhow::Context as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::capture::Screen;
use crate::elements::Viewer;
use crate::session::JPEG_QUALITY;
use crate::tools::{self, ACT, ActStream, LIST_CONTROLS, Toolbox};

pub const DEFAULT_MODEL: &str = "gpt-6.1-terra";
pub const DEFAULT_EFFORT: &str = "none";
pub const DEFAULT_TIER: &str = "priority";
const URL: &str = "https://api.openai.com/v1/responses";
const SOCKET_URL: &str = "wss://api.openai.com/v1/responses";
/// Connections last an hour; one this old is replaced before it is used.
const SOCKET_AGE: Duration = Duration::from_secs(50 * 60);
/// A first look taken while the user was still speaking is used if this fresh.
const PREFETCH_AGE: Duration = Duration::from_secs(8);
const MAX_STEPS: usize = 80;
/// Progress is spoken no more often than this.
const SAY_GAP: Duration = Duration::from_secs(8);
/// Past this much context a new task starts a fresh conversation.
const CONTEXT_RESET_TOKENS: u64 = 150_000;
/// Tries per request when the failure is the network's or the server's.
const ATTEMPTS: u32 = 3;
/// How long the backend may go without an event before a request counts as lost.
const BACKEND_SILENCE: Duration = Duration::from_secs(45);
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// The most page text handed over in one read, and the most searched.
const READ_LIMIT: usize = 15_000;
const SEARCH_LIMIT: usize = 400_000;
/// Characters of context on each side of a match, and how many matches.
const SNIPPET_RADIUS: usize = 300;
const SNIPPETS: usize = 8;

const READ: &str = "read";
const SAY: &str = "say";
const DONE: &str = "done";
const ASK_USER: &str = "ask_user";

/// What the worker tells whoever is talking to the user.
#[derive(Debug)]
pub enum Report {
    Progress(String),
    Finished(String),
    NeedsUser(String),
    Failed(String),
}

/// How the worker's model is asked to work, as chosen in Settings.
pub struct Setup {
    pub key: String,
    pub model: String,
    pub effort: String,
    pub tier: String,
    pub instructions: String,
}

/// GPT-Live's delegation backend, reached through the voice session: requests
/// go out as client events, and the response's events come back.
pub struct Backend {
    pub requests: mpsc::UnboundedSender<Value>,
    pub events: Mutex<mpsc::UnboundedReceiver<Value>>,
}

pub struct Worker {
    setup: Setup,
    backend: Option<Backend>,
    toolbox: Arc<Toolbox>,
    screen: Arc<Screen>,
    reports: mpsc::UnboundedSender<Report>,
    thread: Mutex<Thread>,
    running: std::sync::Mutex<Option<Running>>,
    /// The open connection, when no request is using it. A request takes it
    /// and puts it back only once its response is complete, so a task stopped
    /// mid-response closes its connection instead of leaving it mid-stream.
    socket: std::sync::Mutex<Option<Socket>>,
    prefetched: std::sync::Mutex<Option<JoinHandle<Look>>>,
}

type Stream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Socket {
    stream: Stream,
    opened: Instant,
    /// The response this connection keeps in memory, which only it can continue from.
    holds: Option<String>,
}

/// What the worker sees first: the controls, where the user is looking and
/// the app in front.
struct Look {
    taken: Instant,
    app: String,
    controls: String,
    attention: Option<String>,
}

struct Running {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

/// The conversation with the model, kept across tasks so a follow-up
/// ("now do the same for the next one") has context.
#[derive(Default)]
struct Thread {
    previous: Option<String>,
    /// Everything sent and received so far, so a new connection, which
    /// knows nothing of `previous`, can be given the conversation in full.
    items: Vec<Value>,
    /// Answers owed to `previous`'s calls, sent with the next request and
    /// replaced only once a new response exists. A call whose answer never
    /// came (the task was replaced) is answered as stopped, or the API
    /// rejects every later request.
    pending: Vec<Value>,
    context_tokens: u64,
}

/// A function call in the response being streamed.
struct Call {
    item_id: String,
    call_id: String,
    name: String,
    args: Value,
    act: Option<(Option<ActStream>, JoinHandle<Value>, u64)>,
}

/// Why a request failed, which decides what happens next.
enum Failure {
    /// The network, the server's own error or a rate limit: send it again.
    Transient(anyhow::Error),
    /// The request was refused, as a stored conversation is once it has
    /// expired or lost an answer: a new conversation can fix it.
    Rejected(anyhow::Error),
    Fatal(anyhow::Error),
}

impl Failure {
    fn from_error(error: &Value) -> fn(anyhow::Error) -> Self {
        let field = |key: &str| error[key].as_str().unwrap_or_default().to_string();
        let transient = ["server_error", "rate_limit_exceeded", "rate_limit_error"];
        if field("type") == "invalid_request_error" {
            Self::Rejected
        } else if transient.contains(&field("code").as_str()) || transient.contains(&field("type").as_str()) {
            Self::Transient
        } else {
            Self::Fatal
        }
    }

    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Transient(e) | Self::Rejected(e) | Self::Fatal(e) => e,
        }
    }
}

struct Turn {
    id: String,
    calls: Vec<Call>,
    text: String,
    context_tokens: u64,
    /// What was sent and what came back, for `Thread::items`.
    sent: Vec<Value>,
    output: Vec<Value>,
}

impl Worker {
    pub fn new(
        setup: Setup,
        backend: Option<Backend>,
        toolbox: Arc<Toolbox>,
        screen: Arc<Screen>,
        reports: mpsc::UnboundedSender<Report>,
    ) -> Arc<Self> {
        let worker = Arc::new(Self {
            setup,
            backend,
            toolbox,
            screen,
            reports,
            thread: Mutex::default(),
            running: Default::default(),
            socket: Default::default(),
            prefetched: Default::default(),
        });
        worker.connect_ahead();
        worker
    }

    fn is_running(&self) -> bool {
        self.running.lock().unwrap().as_ref().is_some_and(|r| !r.handle.is_finished())
    }

    /// Opens a connection in the background if none is waiting, so a task
    /// does not wait for one.
    pub fn connect_ahead(self: &Arc<Self>) {
        if self.backend.is_some() || self.socket.lock().unwrap().as_ref().is_some_and(|s| s.opened.elapsed() < SOCKET_AGE) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            match connect(&this.setup.key).await {
                Ok(socket) => this.put_back(socket),
                Err(e) => tracing::debug!("worker connection not opened ahead: {e:#}"),
            }
        });
    }

    /// A connection that holds the conversation replaces one opened ahead;
    /// one opened ahead only fills an empty slot.
    fn put_back(&self, socket: Socket) {
        let mut slot = self.socket.lock().unwrap();
        if socket.holds.is_some() || slot.is_none() {
            *slot = Some(socket);
        }
    }

    /// Takes the first look while the user is still asking, so a task starts
    /// with it ready. Only when idle: a task in progress has its own view of
    /// what the screen holds.
    pub fn prefetch(self: &Arc<Self>) {
        if self.is_running() {
            return;
        }
        self.connect_ahead();
        let toolbox = self.toolbox.clone();
        let look = tokio::task::spawn_blocking(move || look(&toolbox));
        if let Some(old) = self.prefetched.lock().unwrap().replace(look) {
            old.abort();
        }
    }

    /// Starts `task`, replacing any task in progress; true if it replaced one.
    /// `conversation` is what was said leading up to it, when the voice does not phrase the task itself.
    pub async fn start(self: &Arc<Self>, task: String, conversation: Option<String>) -> bool {
        let replaced = self.stop().await;
        self.connect_ahead();
        self.toolbox.notch().task_started(&task);
        let brief = match conversation {
            Some(said) => format!("Task: {task}\n\nThe conversation so far, for context:\n{said}"),
            None => format!("Task: {task}"),
        };
        self.launch(brief);
        replaced
    }

    /// Takes over a response GPT-Live's backend has already begun. Must be
    /// awaited before that response's events are passed on, since it first
    /// discards whatever an earlier one left behind.
    pub async fn start_delegated(self: &Arc<Self>) {
        self.stop().await;
        let Some(backend) = &self.backend else { return };
        let mut events = backend.events.lock().await;
        while events.try_recv().is_ok() {}
        drop(events);
        *self.thread.lock().await = Thread::default();
        self.toolbox.notch().task_started("Working on it");
        self.launch("The screen as you begin:".to_string());
    }

    fn launch(self: &Arc<Self>, brief: String) {
        let stop = Arc::new(AtomicBool::new(false));
        let handle = tokio::spawn(self.clone().run(brief, stop.clone()));
        *self.running.lock().unwrap() = Some(Running { stop, handle });
    }

    /// Stops the task in progress; true if there was one.
    pub async fn stop(&self) -> bool {
        let Some(running) = self.running.lock().unwrap().take() else { return false };
        running.stop.store(true, Ordering::SeqCst);
        let finished = running.handle.is_finished();
        running.handle.abort();
        let _ = running.handle.await;
        if !finished {
            self.toolbox.notch().task_ended("stopped", "");
        }
        !finished
    }

    async fn run(self: Arc<Self>, task: String, stop: Arc<AtomicBool>) {
        let started = Instant::now();
        let report = match self.work(&task, &stop).await {
            Ok(report) => report,
            Err(e) => {
                tracing::warn!("worker failed: {e:#}");
                Report::Failed(format!("{e:#}"))
            }
        };
        self.toolbox.idle();
        tracing::info!(secs = started.elapsed().as_secs_f32(), ?report, "task ended");
        let (status, text) = match &report {
            Report::Finished(text) => ("done", text),
            Report::NeedsUser(text) => ("needs_user", text),
            Report::Failed(text) => ("failed", text),
            Report::Progress(text) => ("running", text),
        };
        self.toolbox.notch().task_ended(status, text);
        let _ = self.reports.send(report);
    }

    async fn work(&self, task: &str, stop: &Arc<AtomicBool>) -> anyhow::Result<Report> {
        let mut thread = self.thread.lock().await;
        let report = self.steps(&mut thread, task, stop).await?;
        tracing::info!("task carried out");
        if self.backend.is_some() {
            self.conclude(&mut thread, stop).await;
        }
        Ok(report)
    }

    /// A delegated response ends only once every call has its answer, so the
    /// last calls are answered and the backend writes the reply GPT-Live
    /// passes on. Nothing more is carried out: the task has ended.
    async fn conclude(&self, thread: &mut Thread, stop: &Arc<AtomicBool>) {
        stop.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            // With nothing left to answer the response is already over, and
            // asking for another makes GPT-Live delegate the request again.
            if thread.pending.is_empty() {
                return;
            }
            match self.respond(thread, &[], stop).await {
                Ok(turn) if !turn.calls.is_empty() => {
                    let over = "The task has ended; nothing more will be carried out. Reply to the user in one short sentence.";
                    thread.previous = Some(turn.id);
                    thread.pending = turn.calls.iter().map(|c| output(&c.call_id, over)).collect();
                    abandon(turn.calls).await;
                }
                Ok(_) => return,
                Err(failure) => {
                    tracing::warn!("the delegated reply did not finish: {:#}", failure.into_error());
                    return;
                }
            }
        }
    }

    async fn steps(&self, thread: &mut Thread, task: &str, stop: &Arc<AtomicBool>) -> anyhow::Result<Report> {
        if thread.context_tokens > CONTEXT_RESET_TOKENS {
            *thread = Thread::default();
        }
        let mut fresh = vec![self.first_look(task).await];
        let mut last_said = Instant::now();

        for step in 0..MAX_STEPS {
            let think = Instant::now();
            let turn = match self.respond(thread, &fresh, stop).await {
                Ok(turn) => turn,
                Err(Failure::Rejected(e)) if thread.previous.is_some() => {
                    tracing::warn!("the conversation was refused, starting a new one: {e:#}");
                    *thread = Thread::default();
                    if step > 0 {
                        fresh = vec![self.first_look(&format!("{task}\n\n{RESUMED}")).await];
                    }
                    self.respond(thread, &fresh, stop).await.map_err(Failure::into_error)?
                }
                Err(failure) => return Err(failure.into_error()),
            };
            tracing::info!(step, think_ms = think.elapsed().as_millis() as u64, calls = turn.calls.len(), "worker step");
            thread.previous = Some(turn.id);
            thread.context_tokens = turn.context_tokens;
            thread.items.extend(turn.sent);
            thread.items.extend(turn.output);
            thread.pending = turn.calls.iter().map(|c| output(&c.call_id, "Stopped: the user gave a new instruction.")).collect();

            if turn.calls.is_empty() {
                return Ok(Report::Finished(turn.text));
            }
            let mut outcome = None;
            let mut acted = false;
            for (i, call) in turn.calls.into_iter().enumerate() {
                let result = match call.name.as_str() {
                    ACT => {
                        acted = true;
                        self.finish_act(call.act).await
                    }
                    LIST_CONTROLS => self.toolbox.call(Viewer::Worker, LIST_CONTROLS, json!({})).await,
                    READ => {
                        let find = text_arg(&call.args, "find");
                        self.toolbox.notch().step(&match find.as_str() {
                            "" => "Read the page".to_string(),
                            find => format!("Searched the page for “{find}”"),
                        });
                        read(find).await.unwrap_or_else(|e| tools::failed(format!("{e:#}")))
                    }
                    SAY => {
                        let text = text_arg(&call.args, "text");
                        self.toolbox.notch().narrate(&text);
                        if last_said.elapsed() >= SAY_GAP && !text.is_empty() {
                            last_said = Instant::now();
                            let _ = self.reports.send(Report::Progress(text));
                        }
                        json!({"ok": true})
                    }
                    DONE => {
                        outcome = Some(Report::Finished(text_arg(&call.args, "summary")));
                        json!({"ok": true})
                    }
                    ASK_USER => {
                        outcome = Some(Report::NeedsUser(text_arg(&call.args, "question")));
                        json!({"ok": true, "note": "The user's answer will come as the next task."})
                    }
                    other => json!({"ok": false, "error": format!("unknown tool {other}")}),
                };
                thread.pending[i] = output(&call.call_id, &result.to_string());
            }
            if let Some(report) = outcome {
                return Ok(report);
            }
            fresh = Vec::new();
            if acted {
                fresh.push(self.screenshot_message("The screen now:").await);
            }
        }
        Ok(Report::NeedsUser(format!("I have taken {MAX_STEPS} steps without finishing. Should I keep going?")))
    }

    /// Waits for an act call's commands, lets the screen settle and adds
    /// what changed.
    async fn finish_act(&self, act: Option<(Option<ActStream>, JoinHandle<Value>, u64)>) -> Value {
        let Some((_, running, before)) = act else {
            return json!({"ok": false, "error": "act call was not started"});
        };
        let started = Instant::now();
        let mut result = running.await.unwrap_or_else(|e| json!({"ok": false, "error": format!("act panicked: {e}")}));
        let acted = started.elapsed();
        if !self.toolbox.settle(before).await {
            result["settled"] = json!(false);
        }
        let settled = started.elapsed();
        let toolbox = self.toolbox.clone();
        if let Ok(screen) = tokio::task::spawn_blocking(move || toolbox.observe(Viewer::Worker, false)).await {
            result["screen"] = screen.into();
        }
        tracing::debug!(
            act_wait_ms = acted.as_millis() as u64,
            settle_ms = (settled - acted).as_millis() as u64,
            observe_ms = (started.elapsed() - settled).as_millis() as u64,
            "act finished"
        );
        if let Some(app) = crate::ax::frontmost_app() {
            result["frontmost_app"] = json!(app.name);
        }
        result
    }

    async fn first_look(&self, task: &str) -> Value {
        let prefetched = self.prefetched.lock().unwrap().take();
        let mut seen = match prefetched {
            Some(handle) => handle.await.ok(),
            None => None,
        };
        let app = crate::ax::frontmost_app().map(|a| a.name).unwrap_or_default();
        if seen.as_ref().is_none_or(|l| l.taken.elapsed() > PREFETCH_AGE || l.app != app) {
            let toolbox = self.toolbox.clone();
            seen = tokio::task::spawn_blocking(move || look(&toolbox)).await.ok();
        }
        let Look { app, controls, attention, .. } =
            seen.unwrap_or(Look { taken: Instant::now(), app, controls: String::new(), attention: None });
        let attention = attention.map(|a| format!("\nWhere the user is looking: {a}")).unwrap_or_default();
        self.screenshot_message(&format!("{task}\n\nFrontmost app: {app}{attention}\n{controls}")).await
    }

    async fn screenshot_message(&self, text: &str) -> Value {
        let screen = self.screen.clone();
        let frame = tokio::task::spawn_blocking(move || screen.encode(JPEG_QUALITY)).await.ok().flatten();
        let mut content = vec![json!({"type": "input_text", "text": text})];
        if let Some(frame) = frame {
            content.push(json!({"type": "input_image", "detail": "high",
                "image_url": format!("data:image/jpeg;base64,{}", B64.encode(&frame.jpeg))}));
        }
        json!({"type": "message", "role": "user", "content": content})
    }

    /// The next model response: the answers `thread` owes, then `fresh`.
    /// A failure on the network's or the server's side is retried; if `act`
    /// commands ran before the reply was cut off, the model is told which
    /// and shown the screen again.
    async fn respond(&self, thread: &Thread, fresh: &[Value], stop: &Arc<AtomicBool>) -> Result<Turn, Failure> {
        let mut input: Vec<Value> = thread.pending.iter().chain(fresh).cloned().collect();
        let mut attempt = 1;
        loop {
            let mut calls = Vec::new();
            let attempted = match &self.backend {
                // GPT-Live starts the first response itself, as it delegates.
                Some(backend) => {
                    let request = thread.previous.is_some() || attempt > 1;
                    self.attempt_backend(backend, &input, request, &mut calls, stop).await
                }
                None => self.attempt(thread, &input, &mut calls, stop).await,
            };
            let failure = match attempted {
                Ok(turn) => return Ok(Turn { calls, sent: input, ..turn }),
                Err(failure) => failure,
            };
            let ran = abandon(calls).await;
            match failure {
                Failure::Transient(e) if attempt < ATTEMPTS => {
                    tracing::warn!(attempt, "worker request failed, retrying: {e:#}");
                    tokio::time::sleep(RETRY_AFTER * attempt).await;
                    if !ran.is_empty() {
                        let ran = ran.iter().map(Value::to_string).collect::<Vec<_>>().join(", ");
                        input.push(self.screenshot_message(&format!("{CUT_OFF} {ran}. The screen now:")).await);
                    }
                    attempt += 1;
                }
                failure => return Err(failure),
            }
        }
    }

    /// One request on the connection. `act` calls start executing as their
    /// commands arrive, and are left in `calls` whether or not it completes.
    /// The connection that holds `thread.previous` is sent only what is new;
    /// any other is sent the whole conversation.
    async fn attempt(
        &self,
        thread: &Thread,
        input: &[Value],
        calls: &mut Vec<Call>,
        stop: &Arc<AtomicBool>,
    ) -> Result<Turn, Failure> {
        let waiting = self.socket.lock().unwrap().take().filter(|s| s.opened.elapsed() < SOCKET_AGE);
        let mut socket = match waiting {
            Some(socket) => socket,
            None => connect(&self.setup.key).await.map_err(Failure::Transient)?,
        };
        let continues = thread.previous.is_some() && socket.holds == thread.previous;
        let input: Vec<Value> = if continues {
            input.to_vec()
        } else {
            if !thread.items.is_empty() {
                tracing::info!(items = thread.items.len(), "worker conversation resent on a new connection");
            }
            thread.items.iter().chain(input).cloned().collect()
        };
        let mut body = json!({
            "type": "response.create",
            "model": self.setup.model,
            "instructions": self.setup.instructions,
            "input": input,
            "tools": specs(),
            "tool_choice": "required",
            "parallel_tool_calls": true,
            "reasoning": {"effort": self.setup.effort},
            "service_tier": self.setup.tier,
            "truncation": "auto",
            // The connection holds the conversation; nothing is kept on OpenAI's side.
            "store": false,
        });
        if continues {
            body["previous_response_id"] = json!(thread.previous);
        }
        socket
            .stream
            .send(Message::text(body.to_string()))
            .await
            .map_err(|e| Failure::Transient(anyhow::Error::new(e).context("send to OpenAI")))?;
        while let Some(message) = socket.stream.next().await {
            let message = message.map_err(|e| Failure::Transient(anyhow::Error::new(e).context("read from OpenAI")))?;
            let event = match &message {
                Message::Text(text) => serde_json::from_str::<Value>(text).ok(),
                Message::Close(frame) => {
                    let reason = frame.as_ref().map(|f| f.reason.to_string()).unwrap_or_default();
                    return Err(Failure::Transient(anyhow::anyhow!("OpenAI closed the connection: {reason}")));
                }
                _ => None,
            };
            let Some(event) = event else { continue };
            if let Some(turn) = self.on_event(&event, calls, stop)? {
                socket.holds = Some(turn.id.clone());
                self.put_back(socket);
                return Ok(turn);
            }
        }
        Err(Failure::Transient(anyhow::anyhow!("the connection to OpenAI ended early")))
    }

    /// One request through GPT-Live: the new items, then, unless GPT-Live has
    /// already begun the response, a request for it.
    async fn attempt_backend(
        &self,
        backend: &Backend,
        input: &[Value],
        request: bool,
        calls: &mut Vec<Call>,
        stop: &Arc<AtomicBool>,
    ) -> Result<Turn, Failure> {
        let mut events = backend.events.lock().await;
        let send = |event: Value| backend.requests.send(event).map_err(|_| Failure::Fatal(anyhow::anyhow!("the voice session has ended")));
        for item in input {
            send(json!({"type": "response.item.create", "item": item}))?;
        }
        if request {
            send(json!({"type": "response.create"}))?;
        }
        loop {
            let event = tokio::time::timeout(BACKEND_SILENCE, events.recv())
                .await
                .map_err(|_| Failure::Transient(anyhow::anyhow!("GPT-Live's backend stopped answering")))?
                .ok_or_else(|| Failure::Fatal(anyhow::anyhow!("the voice session has ended")))?;
            if let Some(turn) = self.on_event(&event, calls, stop)? {
                return Ok(turn);
            }
        }
    }

    fn on_event(&self, v: &Value, calls: &mut Vec<Call>, stop: &Arc<AtomicBool>) -> Result<Option<Turn>, Failure> {
        let s = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or_default().to_string();
        match v["type"].as_str().unwrap_or_default() {
            "response.output_item.added" if s("/item/type") == "function_call" => {
                let name = s("/item/name");
                let act = (name == ACT).then(|| {
                    let before = self.screen.activity();
                    let stop = stop.clone();
                    let (stream, running) = self.toolbox.start_act(move || stop.load(Ordering::SeqCst));
                    (Some(stream), running, before)
                });
                calls.push(Call { item_id: s("/item/id"), call_id: s("/item/call_id"), name, args: json!({}), act });
            }
            "response.function_call_arguments.delta" => {
                if let Some(Call { act: Some((Some(stream), ..)), .. }) = calls.iter_mut().find(|c| c.item_id == s("/item_id")) {
                    stream.feed(&s("/delta"));
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(call) = calls.iter_mut().find(|c| c.item_id == s("/item_id")) {
                    call.args = serde_json::from_str(&s("/arguments")).unwrap_or(json!({}));
                    tracing::debug!(name = %call.name, args = %call.args, "worker call");
                    if let Some((stream, ..)) = &mut call.act
                        && let Some(stream) = stream.take()
                    {
                        stream.finish(&call.args);
                    }
                }
            }
            "response.completed" => {
                let r = &v["response"];
                let text = r["output"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| item["type"] == "message")
                    .flat_map(|item| item["content"].as_array().cloned().unwrap_or_default())
                    .filter_map(|c| c["text"].as_str().map(str::to_string))
                    .collect::<Vec<_>>()
                    .join(" ");
                let usage = &r["usage"];
                let context_tokens = usage["input_tokens"].as_u64().unwrap_or(0) + usage["output_tokens"].as_u64().unwrap_or(0);
                tracing::debug!(
                    input = usage["input_tokens"].as_u64(),
                    cached = usage.pointer("/input_tokens_details/cached_tokens").and_then(serde_json::Value::as_u64),
                    output = usage["output_tokens"].as_u64(),
                    "worker usage"
                );
                let output = r["output"].as_array().into_iter().flatten().filter_map(replayable).collect();
                return Ok(Some(Turn {
                    id: s("/response/id"),
                    calls: Vec::new(),
                    text,
                    context_tokens,
                    sent: Vec::new(),
                    output,
                }));
            }
            "response.failed" => {
                let error = &v["response"]["error"];
                return Err(Failure::from_error(error)(anyhow::anyhow!("the model stopped: {}", describe(error))));
            }
            "response.incomplete" => {
                return Err(Failure::Fatal(anyhow::anyhow!("the model stopped: {}", v["response"]["incomplete_details"])));
            }
            "error" => {
                let error = v.get("error").unwrap_or(v);
                return Err(Failure::from_error(error)(anyhow::anyhow!("OpenAI error: {}", describe(error))));
            }
            _ => {}
        }
        Ok(None)
    }
}

async fn connect(key: &str) -> anyhow::Result<Socket> {
    let mut request = SOCKET_URL.into_client_request()?;
    request.headers_mut().insert("Authorization", format!("Bearer {key}").parse()?);
    let (stream, _) = tokio_tungstenite::connect_async(request).await.context("connect to OpenAI")?;
    Ok(Socket { stream, opened: Instant::now(), holds: None })
}

fn look(toolbox: &Toolbox) -> Look {
    let taken = Instant::now();
    let app = crate::ax::frontmost_app().map(|a| a.name).unwrap_or_default();
    Look { taken, app, controls: toolbox.observe(Viewer::Worker, true), attention: toolbox.attention() }
}

/// Checks that `model` answers with this `effort` and `tier`, so a choice
/// made in Settings is known to work before a task depends on it.
pub async fn check(key: &str, model: &str, effort: &str, tier: &str) -> anyhow::Result<()> {
    let body = json!({
        "model": model,
        "input": "Reply with the word OK.",
        "reasoning": {"effort": effort},
        "service_tier": tier,
        "max_output_tokens": 16,
        "store": false,
    });
    let response = reqwest::Client::new()
        .post(URL)
        .bearer_auth(key)
        .json(&body)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| anyhow::Error::new(e).context("reach OpenAI"))?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    anyhow::bail!("{}", message(&response.text().await.unwrap_or_default()))
}

const RESUMED: &str = "(This task was already under way, but the earlier conversation was lost. Check the screen for what is already done before continuing.)";
const CUT_OFF: &str = "Your last reply was cut off by a connection error. These commands ran before it was:";

/// Lets the `act` calls of a reply that failed finish the commands they
/// were given, so the screen is still when the next attempt looks at it;
/// returns what they did.
async fn abandon(calls: Vec<Call>) -> Vec<Value> {
    let mut ran = Vec::new();
    for (stream, running, _) in calls.into_iter().filter_map(|c| c.act) {
        drop(stream);
        if let Ok(result) = running.await {
            ran.extend(result["done"].as_array().cloned().unwrap_or_default());
        }
    }
    ran
}

/// An API error's message, without the JSON around it.
fn describe(error: &Value) -> String {
    error["message"].as_str().map(str::to_string).unwrap_or_else(|| error.to_string())
}

fn message(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(v) if !v["error"].is_null() => describe(&v["error"]),
        _ => body.to_string(),
    }
}

/// The page's text, or with `find`, the passages that mention it.
async fn read(find: String) -> anyhow::Result<Value> {
    let limit = if find.is_empty() { READ_LIMIT } else { SEARCH_LIMIT };
    let Some((title, text, cut)) = tokio::task::spawn_blocking(move || crate::ax::read_text(limit)).await? else {
        return Ok(json!({"ok": false, "error": "no window to read"}));
    };
    if find.is_empty() {
        return Ok(json!({"ok": true, "title": title, "text": text, "truncated": cut}));
    }
    let found = snippets(&text, &find);
    Ok(json!({"ok": true, "title": title, "matches": found.len(), "passages": found}))
}

/// Passages of `text` around each mention of `find`: the whole phrase if it
/// occurs, otherwise any of its longer words.
fn snippets(text: &str, find: &str) -> Vec<String> {
    // Lowercasing can change byte lengths, so each byte of `lower` records
    // where its character starts in `text`.
    let mut lower = String::with_capacity(text.len());
    let mut origin = Vec::with_capacity(text.len() + 1);
    for (at, c) in text.char_indices() {
        lower.extend(c.to_lowercase());
        origin.resize(lower.len(), at);
    }
    origin.push(text.len());

    let phrase = find.to_lowercase();
    let mut needles = vec![phrase.clone()];
    if !lower.contains(&phrase) {
        needles = phrase.split_whitespace().filter(|w| w.chars().count() >= 4).map(str::to_string).collect();
    }
    let mut found: Vec<(usize, usize)> = needles
        .iter()
        .flat_map(|needle| lower.match_indices(needle.as_str()).map(|(at, n)| (origin[at], origin[at + n.len()])))
        .map(|(at, end)| {
            let start = floor_char(text, at.saturating_sub(SNIPPET_RADIUS));
            (start, floor_char(text, (end + SNIPPET_RADIUS).min(text.len())))
        })
        .collect();
    found.sort_unstable();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (start, end) in found {
        match spans.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => spans.push((start, end)),
        }
    }
    spans.into_iter().take(SNIPPETS).map(|(s, e)| format!("…{}…", text[s..e].trim())).collect()
}

fn floor_char(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// An output item as it can be sent back in a later request's input. With
/// nothing stored on OpenAI's side, ids refer to nothing, and reasoning
/// cannot be replayed without its encrypted content.
fn replayable(item: &Value) -> Option<Value> {
    match item["type"].as_str()? {
        "function_call" => Some(json!({"type": "function_call", "call_id": item["call_id"], "name": item["name"], "arguments": item["arguments"]})),
        "message" => {
            let content: Vec<Value> = item["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["text"].as_str())
                .map(|text| json!({"type": "output_text", "text": text}))
                .collect();
            Some(json!({"type": "message", "role": "assistant", "content": content}))
        }
        _ => None,
    }
}

fn output(call_id: &str, text: &str) -> Value {
    json!({"type": "function_call_output", "call_id": call_id, "output": text})
}

fn text_arg(args: &Value, key: &str) -> String {
    args.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_string()
}

/// What GPT-Live is told to run as its delegation backend: this worker's
/// model, instructions and tools. Answers end with a reply GPT-Live passes
/// on, so the tools are optional there.
pub fn backend_settings(setup: &Setup) -> Value {
    json!({
        "model": setup.model,
        "instructions": setup.instructions,
        "tools": specs(),
        "tool_choice": "auto",
        "parallel_tool_calls": true,
        "reasoning": {"effort": setup.effort},
        "service_tier": setup.tier,
    })
}

fn specs() -> Vec<Value> {
    let function = |name: &str, description: &str, parameters: Value| {
        json!({"type": "function", "name": name, "description": description, "parameters": parameters})
    };
    let text = |key: &str, description: &str| {
        json!({"type": "object", "required": [key], "properties": {key: {"type": "string", "description": description}}})
    };
    vec![
        function(ACT, tools::ACT_DESCRIPTION, json!({"type": "object", "required": [crate::commands::FIELD], "properties": {
            crate::commands::FIELD: {"type": "string", "description": "Commands, one per line"},
        }})),
        function(LIST_CONTROLS, "List every control on screen with its id.", json!({"type": "object", "properties": {}})),
        function(READ, "Read the text of the page or window in front, including the parts scrolled out of view. Use it to find information instead of scrolling and looking. With find, returns only the passages that mention it, from anywhere on a long page.", json!({"type": "object", "properties": {
            "find": {"type": "string", "description": "A word or phrase to look for"},
        }})),
        function(SAY, "Tell the user, in a few words, how a long task is going. Does not end the task.", text("text", "What to say")),
        function(DONE, "The task is complete and you have checked the result on screen.", text("summary", "The outcome, spoken to the user")),
        function(ASK_USER, "Stop and ask the user, when you cannot continue without them.", text("question", "The question, spoken to the user")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_passages_around_matches() {
        let text = format!("{}The tower has 1,665 steps to the top.{}", "a".repeat(1000), "b".repeat(1000));
        let found = snippets(&text, "steps");
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("1,665 steps"));
        assert!(found[0].len() < 700);
        assert_eq!(snippets(&text, "how many steps").len(), 1);
        assert!(snippets(&text, "elevator").is_empty());
    }

    #[test]
    fn replays_calls_and_messages_without_ids() {
        let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "act", "arguments": "{}", "status": "completed"});
        assert_eq!(replayable(&call), Some(json!({"type": "function_call", "call_id": "call_1", "name": "act", "arguments": "{}"})));
        let said = json!({"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": "Done.", "annotations": []}]});
        assert_eq!(replayable(&said), Some(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]})));
        assert_eq!(replayable(&json!({"type": "reasoning", "id": "rs_1", "summary": []})), None);
    }

    #[test]
    fn sorts_failures_by_what_fixes_them() {
        let kind = |error: Value| match Failure::from_error(&error)(anyhow::anyhow!("")) {
            Failure::Transient(_) => "transient",
            Failure::Rejected(_) => "rejected",
            Failure::Fatal(_) => "fatal",
        };
        assert_eq!(kind(json!({"type": "invalid_request_error", "code": "validation_error"})), "rejected");
        assert_eq!(kind(json!({"code": "server_error", "message": "x"})), "transient");
        assert_eq!(kind(json!({"type": "rate_limit_exceeded"})), "transient");
        assert_eq!(kind(json!({"type": "insufficient_quota"})), "fatal");
        assert_eq!(message(r#"{"error":{"message":"No tool output found."}}"#), "No tool output found.");
        assert_eq!(message("bad gateway"), "bad gateway");
    }

    #[test]
    fn replays_every_text_part_of_a_message_and_nothing_else() {
        let said = json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "content": [
            {"type": "output_text", "text": "First."},
            {"type": "refusal", "refusal": "No."},
            {"type": "output_text", "text": "Second."},
        ]});
        assert_eq!(
            replayable(&said),
            Some(json!({"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "First."}, {"type": "output_text", "text": "Second."},
            ]}))
        );
        assert_eq!(replayable(&json!({"type": "message"})), Some(json!({"type": "message", "role": "assistant", "content": []})));
    }

    #[test]
    fn replays_only_calls_and_messages() {
        for item in [
            json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": null}),
            json!({"type": "web_search_call", "id": "ws_1"}),
            json!({"type": "function_call_output", "call_id": "c1", "output": "{}"}),
            json!({"id": "x"}),
            json!("message"),
        ] {
            assert_eq!(replayable(&item), None, "{item}");
        }
        // A call is replayed with exactly the fields the API needs back.
        let call = replayable(&json!({"type": "function_call", "call_id": "c1", "name": "done", "arguments": "{\"summary\":\"ok\"}"})).unwrap();
        let mut keys: Vec<&str> = call.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["arguments", "call_id", "name", "type"]);
    }

    fn passage_at(at: usize, word: &str) -> String {
        format!("{}{word}", "x".repeat(at))
    }

    #[test]
    fn nearby_matches_share_one_passage_and_distant_ones_do_not() {
        let near = format!("needle{}needle{}", "a".repeat(400), "b".repeat(1000));
        let found = snippets(&near, "needle");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].matches("needle").count(), 2);

        let far = format!("needle{}needle", "a".repeat(2000));
        assert_eq!(snippets(&far, "needle").len(), 2);
    }

    #[test]
    fn passages_are_capped_and_earliest_first() {
        let text: String = (0..SNIPPETS + 5).map(|i| format!("{}match{i:02}", "-".repeat(1000))).collect();
        let found = snippets(&text, "MATCH");
        assert_eq!(found.len(), SNIPPETS);
        assert!(found[0].contains("match00"));
        assert!(found[SNIPPETS - 1].contains(&format!("match{:02}", SNIPPETS - 1)));
    }

    #[test]
    fn passages_reach_radius_characters_either_side_and_are_marked_as_excerpts() {
        let text = format!("{}needle{}", "a".repeat(1000), "b".repeat(1000));
        let found = snippets(&text, "needle");
        assert_eq!(found, [format!("…{}needle{}…", "a".repeat(SNIPPET_RADIUS), "b".repeat(SNIPPET_RADIUS))]);
    }

    #[test]
    fn a_phrase_that_occurs_is_matched_whole() {
        let text = format!("{}{}", passage_at(0, "red apple"), passage_at(2000, "apple"));
        let found = snippets(&text, "Red Apple");
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("red apple"));
    }

    #[test]
    fn a_phrase_that_does_not_occur_falls_back_to_its_longer_words() {
        let text = format!("{}{}", passage_at(0, "green "), passage_at(2000, "apple"));
        assert_eq!(snippets(&text, "green apple pie").len(), 2);
        // Words under four characters are too common to search for alone.
        assert!(snippets("the cat sat on a mat", "the big cat").is_empty());
        // Length is counted in characters, not bytes.
        let text = format!("été{}café", "x".repeat(2000));
        let found = snippets(&text, "été café crème");
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("café"));
    }

    #[test]
    fn matching_ignores_case_in_any_script() {
        let found = snippets(&format!("{}ÄPFEL{}", "a".repeat(50), "b".repeat(50)), "äpfel");
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("ÄPFEL"));
    }

    #[test]
    fn passage_edges_never_split_a_character() {
        // "€" is three bytes, so the radius lands inside one on both sides.
        let text = format!("{}abneedlea{}", "€".repeat(200), "€".repeat(200));
        let found = snippets(&text, "needle");
        assert_eq!(found.len(), 1);
        assert!(found[0].starts_with("…€") && found[0].ends_with("€…"));
        assert!(found[0].contains("abneedlea"));
    }

    #[test]
    fn text_whose_lowercase_changes_length_is_still_searched() {
        // "İ" lowercases to two characters, shifting every later position.
        let text = format!("İstanbul {}needle{}", "a".repeat(1000), "b".repeat(1000));
        assert_eq!(snippets(&text, "needle"), [format!("…{}needle{}…", "a".repeat(SNIPPET_RADIUS), "b".repeat(SNIPPET_RADIUS))]);
        assert!(snippets("İSTANBUL", "İstanbul")[0].contains("İSTANBUL"));
    }

    #[test]
    fn passages_of_different_words_that_overlap_are_merged() {
        let text = format!("{}apple{}green{}apple{}", "x".repeat(1000), "y".repeat(20), "z".repeat(3000), "w".repeat(1000));
        let found = snippets(&text, "green apple pie");
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("apple") && found[0].contains("green"));
    }

    #[test]
    fn an_error_body_without_an_error_is_shown_as_it_came() {
        assert_eq!(message(r#"{"error": {"message": "Slow down."}}"#), "Slow down.");
        assert_eq!(message(r#"{"detail": "gateway"}"#), r#"{"detail": "gateway"}"#);
        assert_eq!(message("upstream timed out"), "upstream timed out");
    }

    #[test]
    fn invalid_requests_are_rejected_whatever_their_code() {
        let kind = |error: Value| match Failure::from_error(&error)(anyhow::anyhow!("")) {
            Failure::Transient(_) => "transient",
            Failure::Rejected(_) => "rejected",
            Failure::Fatal(_) => "fatal",
        };
        assert_eq!(kind(json!({"type": "invalid_request_error", "code": "server_error"})), "rejected");
        assert_eq!(kind(json!({"type": "invalid_request_error", "code": "previous_response_not_found"})), "rejected");
        assert_eq!(kind(json!({"type": "server_error"})), "transient");
        assert_eq!(kind(json!({"code": "rate_limit_exceeded", "type": "requests"})), "transient");
        assert_eq!(kind(json!({"type": "rate_limit_error"})), "transient");
        assert_eq!(kind(json!({"code": "insufficient_quota", "type": "insufficient_quota"})), "fatal");
        assert_eq!(kind(json!({})), "fatal");
        assert_eq!(kind(Value::Null), "fatal");
        assert_eq!(kind(json!("server_error")), "fatal");
    }

    #[test]
    fn describes_an_error_by_its_message_or_else_in_full() {
        assert_eq!(describe(&json!({"message": "Too long.", "code": "x"})), "Too long.");
        assert_eq!(describe(&json!({"code": "x"})), r#"{"code":"x"}"#);
        assert_eq!(Failure::Fatal(anyhow::anyhow!("boom")).into_error().to_string(), "boom");
    }

    #[test]
    fn gpt_live_runs_the_worker_model_with_its_tools_optional() {
        let setup = Setup { key: String::new(), model: "m".into(), effort: "none".into(), tier: "priority".into(), instructions: "Work.".into() };
        let settings = backend_settings(&setup);
        assert_eq!(settings["model"], "m");
        assert_eq!(settings["instructions"], "Work.");
        assert_eq!(settings["tool_choice"], "auto", "the reply after the last call is what GPT-Live passes on");
        assert_eq!(settings["reasoning"], json!({"effort": "none"}));
        assert_eq!(settings["service_tier"], "priority");
        assert_eq!(settings["tools"], json!(specs()));
        assert!(settings.get("store").is_none() && settings.get("input").is_none());
    }

    #[test]
    fn the_worker_tools_keep_their_names_and_required_arguments() {
        let specs = specs();
        let shape: Vec<(&str, Vec<&str>, Vec<&str>)> = specs
            .iter()
            .map(|s| {
                assert_eq!(s["type"], "function");
                assert!(!s["description"].as_str().unwrap().is_empty());
                assert_eq!(s["parameters"]["type"], "object");
                let required = s["parameters"]["required"].as_array().map(|r| r.iter().map(|k| k.as_str().unwrap()).collect()).unwrap_or_default();
                let properties = s["parameters"]["properties"].as_object().unwrap();
                for property in properties.values() {
                    assert_eq!(property["type"], "string");
                }
                (s["name"].as_str().unwrap(), required, properties.keys().map(String::as_str).collect())
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("act", vec!["commands"], vec!["commands"]),
                ("list_controls", vec![], vec![]),
                ("read", vec![], vec!["find"]),
                ("say", vec!["text"], vec!["text"]),
                ("done", vec!["summary"], vec!["summary"]),
                ("ask_user", vec!["question"], vec!["question"]),
            ]
        );
        assert_eq!(specs[0]["description"], tools::ACT_DESCRIPTION);
    }

    #[test]
    fn text_arguments_are_trimmed_and_default_to_empty() {
        let args = json!({"summary": "  Sent it.\n", "count": 3});
        assert_eq!(text_arg(&args, "summary"), "Sent it.");
        assert_eq!(text_arg(&args, "count"), "");
        assert_eq!(text_arg(&args, "missing"), "");
        assert_eq!(text_arg(&json!("summary"), "summary"), "");
    }

    #[test]
    fn a_call_is_answered_with_its_output() {
        assert_eq!(output("c1", "{\"ok\":true}"), json!({"type": "function_call_output", "call_id": "c1", "output": "{\"ok\":true}"}));
    }
}
