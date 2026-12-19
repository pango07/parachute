//! The notch: Parachute's chat, a black shape that grows out of the top
//! centre of the screen. It is a compact pill while Parachute listens, shows a
//! line of what is happening while it works or speaks, and opens into the
//! conversation on hover, click or Control-Space.
//!
//! It is a web page in a borderless panel that does not take the front, so
//! using it leaves the app the agent works in at the front. The page sizes
//! itself and asks for the window to follow; the window stays anchored to the
//! top centre. Its window lives on the main thread and `Notch` is a handle
//! that sends work there.

use std::cell::RefCell;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::app::{self, MainThread};
use crate::web::Page;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as platform;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as platform;

/// Screens without a notch get one drawn this wide.
const DRAWN_NOTCH_WIDTH: f64 = 180.0;
/// The shape's width around the notch, while it is a compact pill.
const PILL_EXTRA: f64 = 104.0;
/// How often the pointer is checked against the notch, for hover.
const HOVER_POLL: Duration = Duration::from_millis(80);

/// What the user asked for in the notch.
#[derive(Debug)]
pub enum Action {
    Submit(String),
    SpeakReplies(bool),
    Listening(bool),
    ToggleListening,
    Stop,
    /// A setting the voice session depends on changed: start a new one.
    Restart,
}

struct State {
    panel: platform::Panel,
    page: Page,
    actions: UnboundedSender<Action>,
    hovered: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut state) => {
            if let Some(state) = state.as_mut() {
                f(state);
            }
        }
        Err(_) => tracing::warn!("the notch was busy; a change to it was dropped"),
    });
}

fn received(message: &Value) {
    let flag = || message["on"].as_bool().unwrap_or(true);
    let action = match message["t"].as_str().unwrap_or_default() {
        "ready" => return with_state(|s| s.page.opened()),
        "size" => {
            let (w, h) = (message["w"].as_f64().unwrap_or(0.0), message["h"].as_f64().unwrap_or(0.0));
            if w < 1.0 || h < 1.0 {
                return;
            }
            return with_state(|s| platform::resize(&mut s.panel, w, h));
        }
        "release" => return platform::release_focus(),
        "keyboard" => return with_state(|s| platform::take_keyboard(&mut s.panel)),
        "menu" => {
            let (x, y) = (message["x"].as_f64().unwrap_or(0.0), message["y"].as_f64().unwrap_or(0.0));
            return with_state(|s| {
                let at = platform::page_to_screen(&s.panel, x, y);
                // The menu tracks the mouse in a loop of its own; let this
                // message's handler return first.
                app::on_main(move || crate::menu::pop_up(at));
            });
        }
        "submit" => match message["text"].as_str().map(str::trim) {
            Some(text) if !text.is_empty() => Action::Submit(text.to_string()),
            _ => return,
        },
        "voice" => Action::SpeakReplies(flag()),
        "mic" => Action::Listening(flag()),
        "stop" => Action::Stop,
        "settings" => {
            let section = message["section"].as_str().unwrap_or("general").to_string();
            return app::on_main(move || crate::setup::open_settings(&section));
        }
        other => {
            tracing::warn!(kind = other, "unknown notch message");
            return;
        }
    };
    with_state(|s| {
        let _ = s.actions.send(action);
    });
}

fn send_action(action: Action) {
    app::on_main(move || {
        with_state(|s| {
            let _ = s.actions.send(action);
        })
    });
}

/// Pauses listening, or resumes it: the hotkey and the menus. Callable from
/// any thread.
pub fn toggle_listening() {
    send_action(Action::ToggleListening);
}

/// Starts the voice session again, with the settings as they are now.
pub fn restart_session() {
    send_action(Action::Restart);
}

/// Creates the notch on the main display. Must run on the main thread.
pub fn install(mt: MainThread) -> (Notch, UnboundedReceiver<Action>) {
    let (actions, inbox) = unbounded_channel();
    if let Some((panel, page)) = platform::create(mt) {
        STATE.with(|s| *s.borrow_mut() = Some(State { panel, page, actions, hovered: false }));
        let hover = std::thread::Builder::new().name("notch-hover".into()).spawn(|| {
            loop {
                std::thread::sleep(HOVER_POLL);
                app::on_main(track_hover);
            }
        });
        if let Err(e) = hover {
            tracing::warn!("the notch will not open on hover: {e}");
        }
    }
    (Notch { _private: () }, inbox)
}

/// The panel cannot see the pointer while it is not key, so it is told.
fn track_hover() {
    with_state(|s| {
        let inside = platform::pointer_inside(&s.panel);
        if inside != s.hovered {
            s.hovered = inside;
            s.page.send(&json!({"t": "hover", "on": inside}));
        }
    });
}

/// Opens the notch with the cursor in its request field, or puts it away.
/// Callable from any thread; does nothing before the notch is installed.
pub fn summon() {
    app::on_main(|| {
        with_state(|s| {
            platform::summon(&mut s.panel);
            s.page.send(&json!({"t": "summon"}));
        })
    });
}

/// Puts the open notch away, as Settings does when it opens.
pub fn collapse() {
    app::on_main(|| with_state(|s| s.page.send(&json!({"t": "collapse"}))));
}

/// A handle to the notch. One made with `default()` where no notch was
/// installed does nothing.
#[derive(Clone, Default)]
pub struct Notch {
    _private: (),
}

impl Notch {
    fn send(&self, message: Value) {
        app::on_main(move || with_state(|s| s.page.send(&message)));
    }

    /// connecting, listening, hearing, thinking or speaking.
    pub fn phase(&self, phase: &str) {
        self.send(json!({"t": "phase", "v": phase}));
    }

    /// Peak levels since the last call, from 0 to 1.
    pub fn levels(&self, mic: f32, out: f32) {
        self.send(json!({"t": "level", "mic": mic, "out": out}));
    }

    pub fn heard(&self, text: &str) {
        self.send(json!({"t": "heard", "text": text}));
    }

    pub fn said(&self, delta: &str) {
        self.send(json!({"t": "said", "text": delta}));
    }

    pub fn turn_ended(&self) {
        self.send(json!({"t": "turn"}));
    }

    pub fn task_started(&self, task: &str) {
        self.send(json!({"t": "task", "text": task}));
    }

    /// Something the agent did, in the user's words.
    pub fn step(&self, text: &str) {
        self.send(json!({"t": "step", "text": text}));
    }

    /// What the worker says about its progress.
    pub fn narrate(&self, text: &str) {
        self.send(json!({"t": "narrate", "text": text}));
    }

    /// done, needs_user, failed or stopped.
    pub fn task_ended(&self, status: &str, text: &str) {
        self.send(json!({"t": "task_end", "status": status, "text": text}));
    }

    /// What the agent is doing this moment: finding, clicking, a countdown
    /// before a risky action, or waiting while the user has control.
    pub fn activity(&self, text: Option<&str>) {
        self.send(json!({"t": "activity", "text": text}));
    }

    /// The session ended with `error` and Parachute is no longer listening.
    pub fn failed(&self, error: &str) {
        self.send(json!({"t": "failed", "text": error}));
    }

    pub fn settings(&self, speak_replies: bool, listening: bool) {
        self.send(json!({"t": "settings", "voice": speak_replies, "mic": listening}));
    }

    /// Which models this session talks to, for the panel to show.
    pub fn models(&self, voice: &str, worker: &str) {
        self.send(json!({"t": "models", "voice": voice, "worker": worker}));
    }

    /// What was heard was not meant for Parachute, and it let it pass.
    pub fn ignored(&self) {
        self.send(json!({"t": "ignored"}));
    }
}
