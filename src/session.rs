use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::io::AsyncBufReadExt;
use tokio::sync::{Mutex, mpsc};

use crate::audio::{self, Speaker};
use crate::capture::Screen;
use crate::control::Control;
use crate::input::{Executor, Speed};
use crate::locate::Locator;
use crate::overlay::Overlay;
use crate::notch::{Action, Notch};
use crate::prefs;
use crate::provider::{self, Delegation, Down, FramePolicy, SessionConfig, Up, Video};
use serde_json::{Value, json};

use crate::elements::Viewer;
use crate::tools::{self, ACT, ActStream, DO_TASK, IGNORE, PAUSE_LISTENING, STOP_TASK, Toolbox};
use crate::worker::{self, Report, Worker};

pub const JPEG_QUALITY: u8 = 72;
/// Frames are captured this often so settling is detected promptly; only
/// changed frames are encoded and sent.
const CAPTURE_FPS: u32 = 15;
/// How often the notch's sound meter is updated.
const LEVELS_INTERVAL: Duration = Duration::from_millis(66);

pub struct Options {
    /// The OpenAI key, for the voice and the worker alike.
    pub key: String,
    pub model: Option<String>,
    pub voice: Option<String>,
    pub speed: Speed,
    pub max_edge: u32,
    pub worker_model: String,
    pub worker_effort: String,
    pub worker_tier: String,
    /// What the user asked, in Settings, for Parachute always to keep in mind.
    pub instructions: Option<String>,
    /// Screen video frames a second for a voice model that takes video; `None` sends none.
    pub video_fps: Option<u32>,
    /// Who carries out what GPT-Live delegates.
    pub delegation: Delegation,
    /// Silence goes up instead of the microphone, and replies are not played.
    pub mute: bool,
}

type Actions = Arc<Mutex<mpsc::UnboundedReceiver<Action>>>;

/// After a session has failed, waits for the user to change a setting.
pub fn wait_for_restart(actions: &Actions) {
    let mut actions = actions.blocking_lock();
    while let Some(action) = actions.blocking_recv() {
        if matches!(action, Action::Restart) {
            return;
        }
    }
}

/// The prompt with the user's own instructions, if any, after it.
pub fn with_instructions(prompt: &str, instructions: Option<&str>) -> String {
    match instructions {
        Some(own) => format!("{prompt}\n\nThe user's own instructions, from Settings. Follow them unless they conflict with the rules above:\n{own}"),
        None => prompt.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Os {
    Mac,
    Windows,
}

const OS: Os = if cfg!(windows) { Os::Windows } else { Os::Mac };

/// What each `{{placeholder}}` in the prompts says on macOS and on Windows.
const OS_WORDING: [(&str, &str, &str); 2] = [
    ("{{computer}}", "Mac", "Windows PC"),
    ("{{keys}}", "", "- This is Windows, not a Mac. Shortcuts use ctrl, alt, shift and win (`k ctrl+l`, `k alt+tab`). To open an app `o App` cannot find, use the Start menu, not Spotlight: `k win`, type its name with `t`, then `k return`. Files and folders are in File Explorer (`k win+e`)."),
];

/// `prompt` in `os`'s words. A line holding only a placeholder that says
/// nothing there is left out.
fn for_os(prompt: &str, os: Os) -> String {
    prompt
        .split_inclusive('\n')
        .filter_map(|line| {
            let mut line = line.to_string();
            for (placeholder, mac, windows) in OS_WORDING {
                let text = if os == Os::Windows { windows } else { mac };
                if text.is_empty() && line.trim_end() == placeholder {
                    return None;
                }
                line = line.replace(placeholder, text);
            }
            Some(line)
        })
        .collect()
}

/// The worker model's instructions.
pub fn worker_prompt() -> String {
    for_os(include_str!("worker.md"), OS)
}

/// The voice model's instructions: GPT-Live delegates, and may or may not see the screen.
fn voice_prompt(live: bool, sees: bool) -> String {
    if !live {
        return for_os(include_str!("prompt.md"), OS);
    }
    let (sight, questions) = if sees {
        (
            "You see the user's screen as live video, so you know what they are looking at.",
            "Answer questions about what is on screen yourself when you can see the answer clearly. Delegate when it needs reading small or long text closely, scrolling, or another app or window.",
        )
    } else {
        (
            "You cannot see the screen.",
            "Delegate questions about what is on screen too; never guess at it.",
        )
    };
    for_os(&include_str!("live.md").replace("{{sight}}", sight).replace("{{questions}}", questions), OS)
}

/// Sends screen frames upstream: whenever the screen changes, at most as often
/// as the provider allows, and on demand after every action.
struct Frames {
    screen: Arc<Screen>,
    up: mpsc::Sender<Up>,
    policy: Option<FramePolicy>,
    last: Mutex<(Instant, u64)>,
}

impl Frames {
    async fn send(&self, last: &mut (Instant, u64)) {
        let screen = self.screen.clone();
        let Ok(Some(frame)) = tokio::task::spawn_blocking(move || screen.encode(JPEG_QUALITY)).await else {
            return;
        };
        *last = (Instant::now(), frame.version);
        let _ = self.up.send(Up::Frame(frame)).await;
    }

    async fn pump(self: Arc<Self>) {
        let Some(policy) = &self.policy else { return };
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut last = self.last.lock().await;
            let since = last.0.elapsed();
            let changed = self.screen.version() > last.1;
            let due = since >= policy.min_interval && (changed || policy.keepalive.is_some_and(|k| since >= k));
            if due {
                self.send(&mut last).await;
            }
        }
    }

    /// Makes sure the model has a frame showing the result before it hears
    /// the tool's outcome.
    async fn send_latest(&self) {
        let Some(policy) = &self.policy else { return };
        let mut last = self.last.lock().await;
        if self.screen.version() <= last.1 {
            return;
        }
        if policy.throttle_action_frames {
            tokio::time::sleep(policy.min_interval.saturating_sub(last.0.elapsed())).await;
        }
        self.send(&mut last).await;
    }
}

/// Runs one voice session. It returns when the user changes a setting it
/// depends on, so the next one can start with it.
pub async fn run(options: Options, overlay: Overlay, notch: Notch, notch_actions: Actions, control: Arc<Control>) -> anyhow::Result<()> {
    let restart = Arc::new(tokio::sync::Notify::new());
    let screen = Arc::new(tokio::task::spawn_blocking({
        let max_edge = options.max_edge;
        move || Screen::start(max_edge, CAPTURE_FPS)
    })
    .await??);

    let (up_tx, up_rx) = mpsc::channel::<Up>(512);
    let (down_tx, mut down_rx) = mpsc::channel::<Down>(512);
    let (mic_tx, mut mic_rx) = mpsc::unbounded_channel::<Vec<i16>>();
    let speaker: Speaker = audio::start(provider::MIC_RATE, mic_tx)?;
    let speak_replies = Arc::new(AtomicBool::new(prefs::speak_replies()));
    let settings = Settings { listening: Arc::new(AtomicBool::new(true)), speak_replies: speak_replies.clone(), up: up_tx.clone(), notch: notch.clone() };
    settings.publish();
    notch.phase("connecting");

    let model = options.model.clone().unwrap_or_else(|| provider::DEFAULT_MODEL.to_string());
    let live = provider::is_live(&model);
    let setup = worker::Setup {
        key: options.key.clone(),
        model: options.worker_model.clone(),
        effort: options.worker_effort.clone(),
        tier: options.worker_tier.clone(),
        instructions: with_instructions(&worker_prompt(), options.instructions.as_deref()),
    };
    let delegated = live && options.delegation == Delegation::Responses;
    tracing::info!(delegation = ?options.delegation, video = options.video_fps.is_some(), "voice session");
    let config = SessionConfig {
        model: Some(model.clone()),
        voice: options.voice.clone(),
        instructions: with_instructions(&voice_prompt(live, live && options.video_fps.is_some()), options.instructions.as_deref()),
        tools: tools::specs(),
        quiet_tools: &[IGNORE],
        speak_replies: speak_replies.load(Ordering::Relaxed),
        video: options.video_fps.filter(|_| live).map(|fps| Video { screen: screen.clone(), fps }),
        backend: delegated.then(|| worker::backend_settings(&setup)),
    };
    notch.models(&model, &options.worker_model);
    let voice_session = tokio::spawn(provider::run(options.key.clone(), config, up_rx, down_tx));

    // While paused, nothing from the mic leaves the Mac.
    let mic_up = up_tx.clone();
    let mic_on = settings.listening.clone();
    let mute = options.mute;
    tokio::spawn(async move {
        while let Some(mut samples) = mic_rx.recv().await {
            if mute {
                samples.fill(0);
            }
            if mic_on.load(Ordering::Relaxed) && mic_up.send(Up::Audio(samples)).await.is_err() {
                break;
            }
        }
    });

    let meter = (speaker.clone(), notch.clone(), settings.listening.clone());
    tokio::spawn(async move {
        let (speaker, notch, mic_on) = meter;
        let mut quiet = false;
        loop {
            tokio::time::sleep(LEVELS_INTERVAL).await;
            let (mic, out) = speaker.take_levels();
            let mic = if mic_on.load(Ordering::Relaxed) { mic } else { 0.0 };
            let silent = mic < 0.002 && out < 0.002;
            if !(silent && quiet) {
                notch.levels(mic, out);
            }
            quiet = silent;
        }
    });

    let frames = Arc::new(Frames {
        screen: screen.clone(),
        up: up_tx.clone(),
        policy: provider::frame_policy(&model),
        last: Mutex::new((Instant::now() - Duration::from_secs(60), 0)),
    });
    tokio::spawn(frames.clone().pump());

    let (typed_tx, mut typed_rx) = mpsc::unbounded_channel::<String>();
    let stdin_typed = typed_tx.clone();
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() && stdin_typed.send(line.trim().to_string()).is_err() {
                break;
            }
        }
    });
    let text_up = up_tx.clone();
    let typed_notch = notch.clone();
    tokio::spawn(async move {
        while let Some(text) = typed_rx.recv().await {
            typed_notch.heard(&text);
            typed_notch.phase("thinking");
            if text_up.send(Up::Text(text)).await.is_err() {
                break;
            }
        }
    });

    let executor = Executor::new(control.clone(), overlay.clone(), options.speed);
    let locator = Locator::new(screen.clone());
    let toolbox = Arc::new(Toolbox::new(executor, screen.clone(), locator, overlay.clone(), notch.clone()));

    let (report_tx, mut report_rx) = mpsc::unbounded_channel::<Report>();
    let (backend_events, backend) = if delegated {
        let (requests, mut outgoing) = mpsc::unbounded_channel::<Value>();
        let (events_tx, events) = mpsc::unbounded_channel::<Value>();
        let backend_up = up_tx.clone();
        tokio::spawn(async move {
            while let Some(request) = outgoing.recv().await {
                if backend_up.send(Up::Backend(request)).await.is_err() {
                    break;
                }
            }
        });
        (Some(events_tx), Some(worker::Backend { requests, events: Mutex::new(events) }))
    } else {
        (None, None)
    };
    let worker = Worker::new(
        setup,
        backend,
        toolbox.clone(),
        screen.clone(),
        report_tx,
    );
    let report_up = up_tx.clone();
    tokio::spawn(async move {
        while let Some(report) = report_rx.recv().await {
            if report_up.send(Up::Report(report)).await.is_err() {
                break;
            }
        }
    });

    let stop_up = up_tx.clone();
    let stop_control = control.clone();
    let stop_speaker = speaker.clone();
    let stop_overlay = overlay.clone();
    let stop_worker = worker.clone();
    tokio::spawn(async move {
        loop {
            stop_control.stop_requested.notified().await;
            stop_worker.stop().await;
            stop_speaker.flush();
            stop_overlay.status(Some("Stopped".into()));
            stop_overlay.hide_cursor();
            stop_overlay.clear_drawings();
            let note = "[The user pressed Escape twice to stop. Stop what you are doing and wait for their next request.]";
            let _ = stop_up.send(Up::Note(note.into())).await;
        }
    });

    let settings_up = up_tx.clone();
    let settings_speaker = speaker.clone();
    let settings_control = control.clone();
    let notch_settings = settings.clone();
    let restart_requested = restart.clone();
    tokio::spawn(async move {
        let settings = notch_settings;
        let mut notch_actions = notch_actions.lock().await;
        while let Some(action) = notch_actions.recv().await {
            match action {
                Action::Submit(text) => {
                    let _ = typed_tx.send(text);
                }
                Action::SpeakReplies(on) => {
                    settings.speak_replies.store(on, Ordering::Relaxed);
                    prefs::set_speak_replies(on);
                    if !on {
                        settings_speaker.flush();
                    }
                    let _ = settings_up.send(Up::SpeakReplies(on)).await;
                }
                Action::Listening(on) => settings.listen(on).await,
                Action::ToggleListening => settings.listen(!settings.is_listening()).await,
                Action::Stop => settings_control.request_stop(),
                Action::Restart => {
                    restart_requested.notify_one();
                    return;
                }
            }
            settings.publish();
        }
    });

    let calls = Calls {
        toolbox,
        frames,
        screen: screen.clone(),
        up: up_tx.clone(),
        last_result_at: Arc::new(std::sync::Mutex::new(None)),
    };

    overlay.status(Some("Connecting…".into()));

    let mut transcript = Transcript::default();
    // What the model was last told about the pointer and selection.
    let last_context: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    let mut streams: HashMap<String, ActStream> = HashMap::new();
    let mut replying = false;
    // From the moment someone speaks until the model answers or lets it
    // pass; a transcript can arrive after either.
    let mut awaiting_reply = false;
    loop {
        let event = tokio::select! {
            _ = restart.notified() => {
                worker.stop().await;
                overlay.clear_drawings();
                return Ok(());
            }
            event = down_rx.recv() => match event {
                Some(event) => event,
                None => break,
            },
        };
        match event {
            Down::Ready => {
                overlay.status(Some("Listening".into()));
                notch.phase("listening");
                eprintln!("Parachute is listening. Speak, or type a request and press Return. Esc twice stops a task; Ctrl-C quits.");
            }
            Down::Audio(pcm) => {
                if speak_replies.load(Ordering::Relaxed) && !options.mute {
                    speaker.play(&pcm);
                }
            }
            Down::UserSpeaking => {
                speaker.duck(true);
                worker.prefetch();
                let (toolbox, up, last) = (calls.toolbox.clone(), up_tx.clone(), last_context.clone());
                tokio::spawn(async move {
                    let Ok(Some(now)) = tokio::task::spawn_blocking(move || toolbox.attention()).await else { return };
                    if last.lock().unwrap().replace(now.clone()).as_ref() != Some(&now) {
                        let _ = up.send(Up::Context(format!("[As the user began speaking: {now}]"))).await;
                    }
                });
                awaiting_reply = true;
                notch.phase("hearing");
            }
            Down::Interrupted => speaker.flush(),
            Down::Heard(text) if text.trim().is_empty() => {}
            Down::Heard(text) => {
                transcript.write("you", &text);
                notch.heard(&text);
                if awaiting_reply {
                    notch.phase("thinking");
                }
            }
            Down::Said(text) => {
                transcript.write("parachute", &text);
                notch.said(&text);
                awaiting_reply = false;
                if !std::mem::replace(&mut replying, true) {
                    notch.phase("speaking");
                }
            }
            Down::TurnComplete => {
                speaker.duck(false);
                awaiting_reply = false;
                transcript.end();
                notch.turn_ended();
                replying = false;
                notch.phase("listening");
                // A reply cut off mid-call never completes it; run what arrived.
                streams.clear();
            }
            Down::Delegated => worker.start_delegated().await,
            Down::Backend(event) => {
                if let Some(events) = &backend_events {
                    let _ = events.send(event);
                }
            }
            Down::ToolCallStarted { id, name } if name == ACT => {
                streams.insert(id.clone(), calls.start_act(id));
            }
            Down::ToolCallStarted { .. } => {}
            Down::ToolArgs { id, delta } => {
                if let Some(stream) = streams.get_mut(&id) {
                    stream.feed(&delta);
                }
            }
            Down::ToolCall { id, name, args } => {
                tracing::debug!(%name, %args, "tool call");
                if name == ACT {
                    let stream = streams.remove(&id).unwrap_or_else(|| calls.start_act(id));
                    stream.finish(&args);
                    continue;
                }
                if name == IGNORE {
                    awaiting_reply = false;
                    tracing::info!("not meant for us; ignored");
                    speaker.duck(false);
                    notch.ignored();
                    notch.phase("listening");
                    let _ = up_tx.send(Up::ToolResult { id, name, result: json!({"ok": true}) }).await;
                    continue;
                }
                if name == PAUSE_LISTENING {
                    settings.listen(false).await;
                    settings.publish();
                    let result = json!({"ok": true, "note": "Listening is paused. Say at most a couple of words, such as \"Paused.\""});
                    let _ = up_tx.send(Up::ToolResult { id, name, result }).await;
                    continue;
                }
                if name == DO_TASK || name == STOP_TASK {
                    let worker = worker.clone();
                    let up = up_tx.clone();
                    tokio::spawn(async move {
                        let result = if name == DO_TASK {
                            let task = args.get("task").and_then(Value::as_str).unwrap_or_default().to_string();
                            let conversation = args.get("context").and_then(Value::as_str).map(str::to_string);
                            let replaced = worker.start(task, conversation).await;
                            json!({"ok": true, "started": true, "replaced_previous": replaced,
                                "note": "Your assistant is working on it. Say a few words at most; its progress and result will arrive as messages."})
                        } else {
                            json!({"ok": true, "stopped": worker.stop().await})
                        };
                        let _ = up.send(Up::ToolResult { id, name, result }).await;
                    });
                    continue;
                }
                let calls = calls.clone();
                tokio::spawn(async move {
                    let think_ms = calls.think_ms();
                    let started = Instant::now();
                    let before = calls.screen.activity();
                    let result = calls.toolbox.call(Viewer::Voice, &name, args).await;
                    calls.report(id, name, result, before, started, think_ms).await;
                });
            }
        }
    }
    voice_session.await?
}

/// Whether the mic reaches the model, and whether replies are spoken.
/// Paused, nothing from the mic is sent at all, so nothing is transcribed.
#[derive(Clone)]
struct Settings {
    listening: Arc<AtomicBool>,
    speak_replies: Arc<AtomicBool>,
    up: mpsc::Sender<Up>,
    notch: Notch,
}

impl Settings {
    fn is_listening(&self) -> bool {
        self.listening.load(Ordering::Relaxed)
    }

    async fn listen(&self, on: bool) {
        if self.listening.swap(on, Ordering::Relaxed) == on {
            return;
        }
        tracing::info!(on, "listening");
        let _ = self.up.send(Up::Listening(on)).await;
    }

    /// Shows the current settings in the notch and the menus.
    fn publish(&self) {
        self.notch.settings(self.speak_replies.load(Ordering::Relaxed), self.is_listening());
        crate::menu::listening_changed(self.is_listening());
    }
}

/// Everything a tool call needs to run and report back.
#[derive(Clone)]
struct Calls {
    toolbox: Arc<Toolbox>,
    frames: Arc<Frames>,
    screen: Arc<Screen>,
    up: mpsc::Sender<Up>,
    last_result_at: Arc<std::sync::Mutex<Option<Instant>>>,
}

impl Calls {
    /// Time since our last result: how long the model took to decide.
    fn think_ms(&self) -> Option<u64> {
        self.last_result_at.lock().unwrap().take().map(|t| t.elapsed().as_millis() as u64)
    }

    /// Starts an `act` call and reports its result when its commands are done.
    fn start_act(&self, id: String) -> ActStream {
        let think_ms = self.think_ms();
        let started = Instant::now();
        let before = self.screen.activity();
        let (stream, running) = self.toolbox.start_act(|| false);
        let calls = self.clone();
        tokio::spawn(async move {
            let result = running.await.unwrap_or_else(|e| json!({"ok": false, "error": format!("act panicked: {e}")}));
            calls.report(id, ACT.to_string(), result, before, started, think_ms).await;
        });
        stream
    }

    /// Lets the screen settle, then sends the model a fresh frame and the
    /// result with what changed on screen.
    async fn report(&self, id: String, name: String, mut result: Value, before: u64, started: Instant, think_ms: Option<u64>) {
        let acted = started.elapsed();
        let settled_in_time = self.toolbox.settle(before).await;
        let settled = started.elapsed();
        // Read the controls while the frame is encoded and sent.
        let observing = (name != tools::LIST_CONTROLS).then(|| {
            let toolbox = self.toolbox.clone();
            tokio::task::spawn_blocking(move || toolbox.observe(Viewer::Voice, false))
        });
        self.frames.send_latest().await;
        if let Some(observing) = observing
            && let Ok(screen) = observing.await
        {
            result["screen"] = screen.into();
        }
        if !settled_in_time {
            result["settled"] = json!(false);
        }
        if let Some(app) = crate::ax::frontmost_app() {
            result["frontmost_app"] = json!(app.name);
        }
        tracing::info!(
            tool = %name,
            think_ms,
            act_ms = acted.as_millis() as u64,
            settle_ms = (settled - acted).as_millis() as u64,
            report_ms = (started.elapsed() - settled).as_millis() as u64,
            "step"
        );
        let _ = self.up.send(Up::ToolResult { id, name, result }).await;
        *self.last_result_at.lock().unwrap() = Some(Instant::now());
    }
}

/// Streams transcript fragments to the terminal, one line per speaker turn.
#[derive(Default)]
struct Transcript {
    speaker: Option<&'static str>,
}

impl Transcript {
    fn write(&mut self, who: &'static str, fragment: &str) {
        if self.speaker != Some(who) {
            self.end();
            eprint!("{who}: {}", fragment.trim_start());
            self.speaker = Some(who);
        } else {
            eprint!("{fragment}");
        }
        let _ = std::io::stderr().flush();
    }

    fn end(&mut self) {
        if self.speaker.take().is_some() {
            eprintln!();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_users_instructions_come_after_the_prompt() {
        assert_eq!(with_instructions("Be brief.", None), "Be brief.");
        let both = with_instructions("Be brief.", Some("Call me Sam."));
        assert!(both.starts_with("Be brief.\n\n"), "{both}");
        assert!(both.ends_with("\nCall me Sam."), "{both}");
        assert!(both.contains("unless they conflict with the rules above"), "{both}");
    }

    #[test]
    fn the_realtime_prompt_is_used_as_written_for_a_model_that_is_not_live() {
        assert_eq!(voice_prompt(false, true), for_os(include_str!("prompt.md"), OS));
        assert_eq!(voice_prompt(false, false), for_os(include_str!("prompt.md"), OS));
    }

    const PROMPTS: [(&str, &str); 3] = [("worker", include_str!("worker.md")), ("live", include_str!("live.md")), ("realtime", include_str!("prompt.md"))];

    /// The macOS prompts as they were before they learned about Windows. A
    /// change to a prompt's macOS wording changes its copy here too.
    #[test]
    fn the_macos_prompts_are_word_for_word_what_they_were() {
        let before = [include_str!("../tests/macos-prompts/worker.md"), include_str!("../tests/macos-prompts/live.md"), include_str!("../tests/macos-prompts/prompt.md")];
        for ((name, prompt), before) in PROMPTS.into_iter().zip(before) {
            assert_eq!(for_os(prompt, Os::Mac), before, "{name} prompt");
        }
    }

    #[test]
    fn the_windows_prompts_speak_of_windows() {
        for (name, prompt) in PROMPTS {
            let windows = for_os(prompt, Os::Windows);
            assert!(windows.contains("Windows PC"), "{name} prompt");
            assert!(!windows.contains("user's Mac") && !windows.contains("the Mac "), "{name} prompt");
            assert!(!windows.contains("{{computer}}") && !windows.contains("{{keys}}"), "{name} prompt");
        }
        for prompt in [include_str!("worker.md"), include_str!("prompt.md")] {
            let windows = for_os(prompt, Os::Windows);
            assert!(windows.contains("Start menu") && windows.contains("File Explorer") && windows.contains("`k win`"), "{windows}");
            assert!(windows.lines().any(|line| line.starts_with("- This is Windows") && line.ends_with("(`k win+e`).")), "the key tips are a list item of their own");
        }
    }

    #[test]
    fn an_empty_placeholder_line_is_left_out_and_the_rest_kept() {
        assert_eq!(for_os("a\n{{keys}}\nb {{computer}}\n", Os::Mac), "a\nb Mac\n");
        assert_eq!(for_os("a\n{{keys}}\nb", Os::Windows).lines().count(), 3);
        assert_eq!(for_os("no newline at the end", Os::Windows), "no newline at the end");
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_build_sends_the_windows_prompts() {
        assert_eq!(OS, Os::Windows);
        assert!(worker_prompt().contains("Windows PC"));
        assert!(voice_prompt(true, true).contains("Windows PC"));
        assert!(voice_prompt(false, false).contains("Start menu"));
    }

    #[test]
    fn the_live_prompt_says_whether_the_model_sees_the_screen() {
        let sees = voice_prompt(true, true);
        let blind = voice_prompt(true, false);
        assert!(sees.contains("You see the user's screen as live video"), "{sees}");
        assert!(sees.contains("Answer questions about what is on screen yourself"), "{sees}");
        assert!(blind.contains("You cannot see the screen."), "{blind}");
        assert!(blind.contains("never guess at it"), "{blind}");
        assert!(!blind.contains("live video"), "{blind}");
    }

    #[test]
    fn no_prompt_is_sent_with_a_placeholder_left_in() {
        for (name, prompt) in [
            ("live, seeing", voice_prompt(true, true)),
            ("live, blind", voice_prompt(true, false)),
            ("realtime", voice_prompt(false, false)),
            ("worker", worker_prompt()),
        ] {
            assert!(!prompt.contains("{{") && !prompt.contains("}}"), "{name} prompt has a placeholder");
            assert!(!prompt.trim().is_empty(), "{name} prompt is empty");
        }
    }
}
