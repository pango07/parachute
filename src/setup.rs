//! Setup, shown on first run: API keys, tested before they are saved; the
//! system permissions; and how fast Parachute moves. Once Parachute runs, the
//! same window is Settings, which adds the models, their voices and the
//! user's own instructions.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::app::{self, MainThread};
use crate::input::Speed;
use crate::permissions::{self, Permission};
use crate::prefs;
use crate::secrets;
use crate::web::Page;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as platform;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as platform;
#[cfg(windows)]
pub use win::raise;

/// The window's content, in points or page pixels.
const SIZE: (f64, f64) = (940.0, 660.0);
const POLL: Duration = Duration::from_secs(1);
/// Where "Get a key" may lead.
const KEY_PAGE: &str = "https://platform.openai.com/api-keys";

type Finish = Box<dyn FnOnce()>;

struct State {
    window: platform::Window,
    page: Page,
    /// Whether an OpenAI key is saved.
    saved: bool,
    perms: Vec<bool>,
    on_finish: Option<Finish>,
    /// Cleared when the window closes, which stops the permission poll.
    open: Arc<AtomicBool>,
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
        Err(_) => tracing::warn!("setup was busy; a change to it was dropped"),
    });
}

/// Whether Parachute still needs something from setup before it can run.
pub fn needed() -> bool {
    !prefs::set_up()
        || secrets::stored_key().is_none()
        || !Permission::Screen.granted()
        || !Permission::Accessibility.granted()
}

/// Opens Settings at `section` while Parachute runs. Main thread only.
pub fn open_settings(section: &str) {
    let Some(mt) = MainThread::new() else { return };
    show(mt, None);
    let section = section.to_string();
    with_state(|s| s.page.send(&json!({"t": "section", "v": section})));
}

/// Shows setup. `on_finish` runs on the main thread when the user finishes;
/// pass `None` when Parachute is already running, which shows Settings.
pub fn show(mt: MainThread, on_finish: Option<Finish>) {
    crate::notch::collapse();
    let reopened = STATE.with(|s| s.borrow().is_some());
    if reopened {
        with_state(|s| {
            if on_finish.is_some() {
                s.on_finish = on_finish;
            }
            s.open.store(true, Ordering::Relaxed);
            s.saved = secrets::stored_key().is_some();
            platform::raise_window(mt, &s.window);
            push_status(s, Some("keys"));
        });
        poll_permissions();
        fetch_catalog();
        return;
    }

    let Some((window, page)) = platform::create(mt) else { return };
    let mut state = State {
        window,
        page,
        saved: secrets::stored_key().is_some(),
        perms: permission_states(),
        on_finish,
        open: Arc::new(AtomicBool::new(true)),
    };
    push_status(&mut state, None);
    STATE.with(|s| *s.borrow_mut() = Some(state));
    poll_permissions();
    fetch_catalog();
}

/// Every model setting as it stands, with the defaults that apply when one
/// is not set.
fn model_settings() -> Value {
    let text = |key: &str| prefs::text(key).unwrap_or_default();
    json!({
        "voiceModel": text(prefs::VOICE_MODEL),
        "voice": text(prefs::VOICE),
        "workerModel": text(prefs::WORKER_MODEL),
        "workerEffort": prefs::text(prefs::WORKER_EFFORT).unwrap_or_else(|| crate::worker::DEFAULT_EFFORT.into()),
        "workerTier": prefs::text(prefs::WORKER_TIER).unwrap_or_else(|| crate::worker::DEFAULT_TIER.into()),
        "instructions": text(prefs::INSTRUCTIONS),
        "videoFps": prefs::text(prefs::VIDEO_FPS).unwrap_or_else(|| prefs::DEFAULT_VIDEO_FPS.to_string()),
        "defaults": {
            "voiceModel": crate::provider::DEFAULT_MODEL,
            "voice": crate::provider::DEFAULT_VOICE,
            "workerModel": crate::worker::DEFAULT_MODEL,
        },
    })
}

/// Reads OpenAI's model list and hands it to the page.
fn fetch_catalog() {
    std::thread::spawn(|| {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        let mut catalog = runtime.block_on(crate::catalog::fetch());
        catalog["t"] = json!("catalog");
        app::on_main(move || with_state(|s| s.page.send(&catalog)));
    });
}

/// Saves a setting from the page. A running session restarts to use it.
fn save_setting(key: &str, value: &str) {
    if !prefs::is_text_setting(key) {
        return tracing::warn!(key, "not a setting");
    }
    prefs::set_text(key, value);
    tracing::info!(key, "setting changed");
    let mut running = false;
    with_state(|s| running = s.on_finish.is_none());
    if running {
        crate::notch::restart_session();
    }
}

/// Tries the worker model as now chosen and tells the page how it went.
fn check_worker() {
    std::thread::spawn(|| {
        let Some(key) = secrets::stored_key() else { return };
        let text = |k: &str, d: &str| prefs::text(k).unwrap_or_else(|| d.to_string());
        let (model, effort, tier) = (
            text(prefs::WORKER_MODEL, crate::worker::DEFAULT_MODEL),
            text(prefs::WORKER_EFFORT, crate::worker::DEFAULT_EFFORT),
            text(prefs::WORKER_TIER, crate::worker::DEFAULT_TIER),
        );
        let outcome = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|r| r.block_on(crate::worker::check(&key, &model, &effort, &tier)));
        let message = match outcome {
            Ok(()) => json!({"t": "checked", "ok": true, "model": model}),
            Err(e) => json!({"t": "checked", "ok": false, "model": model, "error": format!("{e:#}")}),
        };
        app::on_main(move || with_state(|s| s.page.send(&message)));
    });
}

/// Whether the setup window is on screen.
pub fn is_open() -> bool {
    STATE.with(|s| s.borrow().as_ref().is_some_and(|s| s.open.load(Ordering::Relaxed)))
}

fn permission_states() -> Vec<bool> {
    Permission::ALL.iter().map(|p| p.granted()).collect()
}

fn push_status(s: &mut State, start: Option<&str>) {
    let keys = json!({"openai": {"saved": s.saved, "required": true}});
    let perms: serde_json::Map<String, Value> =
        Permission::ALL.iter().zip(&s.perms).map(|(p, &granted)| (p.name().to_string(), json!(granted))).collect();
    let speed = prefs::speed().unwrap_or(Speed::Fast).name();
    let start = start.or_else(|| prefs::set_up().then_some("keys"));
    s.page.send(&json!({
        "t": "status",
        "keys": keys,
        "perms": perms,
        "running": s.on_finish.is_none(),
        "speed": speed,
        "settings": model_settings(),
        "bundled": permissions::bundle().is_some(),
        "start": start,
    }));
}

/// Watches for permissions granted in the system's settings while setup is open.
fn poll_permissions() {
    let Some(open) = STATE.with(|s| s.borrow().as_ref().map(|s| s.open.clone())) else { return };
    std::thread::spawn(move || {
        while open.load(Ordering::Relaxed) {
            std::thread::sleep(POLL);
            app::on_main(|| {
                with_state(|s| {
                    if !platform::is_visible(&s.window) {
                        s.open.store(false, Ordering::Relaxed);
                        return;
                    }
                    let now = permission_states();
                    if now != s.perms {
                        s.perms = now;
                        push_status(s, None);
                    }
                })
            });
        }
    });
}

fn received(message: &Value) {
    let text = |key: &str| message[key].as_str().unwrap_or_default().to_string();
    match message["t"].as_str().unwrap_or_default() {
        "ready" => with_state(|s| s.page.opened()),
        "test" => test(text("key")),
        "allow" => {
            if let Some(p) = Permission::from_name(&text("name")) {
                p.request();
            }
        }
        "settings" => {
            if let Some(p) = Permission::from_name(&text("name")) {
                p.open_settings();
            }
        }
        "relaunch" => {
            permissions::relaunch();
        }
        "speed" => {
            if let Some(speed) = Speed::from_name(&text("v")) {
                prefs::set_speed(speed);
            }
        }
        "open" => {
            let url = text("url");
            if url == KEY_PAGE {
                platform::open_url(&url);
            }
        }
        "pref" => save_setting(&text("key"), &text("value")),
        "check_worker" => check_worker(),
        "finish" => finish(),
        other => tracing::warn!(kind = other, "unknown setup message"),
    }
}

/// Checks a key with OpenAI, then saves it. An empty `key` checks the one
/// already saved.
fn test(key: String) {
    std::thread::spawn(move || {
        let fresh = !key.trim().is_empty();
        let key = if fresh { Some(key.trim().to_string()) } else { secrets::stored_key() };
        let outcome = match key {
            None => Err(anyhow::anyhow!("No key saved yet.")),
            Some(key) => tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|runtime| runtime.block_on(secrets::test_key(&key)))
                .and_then(|()| if fresh { secrets::store(&key) } else { Ok(()) }),
        };
        let message = match outcome {
            Ok(()) => json!({"t": "key", "provider": "openai", "ok": true, "saved": fresh}),
            Err(e) => json!({"t": "key", "provider": "openai", "ok": false, "error": format!("{e:#}")}),
        };
        app::on_main(move || {
            with_state(|s| {
                if message["ok"] == true {
                    s.saved = true;
                }
                s.page.send(&message);
            })
        });
    });
}

fn finish() {
    prefs::set_set_up(true);
    let mut start = None;
    with_state(|s| {
        s.open.store(false, Ordering::Relaxed);
        platform::hide(&s.window);
        start = s.on_finish.take();
    });
    if let Some(start) = start {
        start();
    }
}
