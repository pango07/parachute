//! Setup, shown on first run: API keys, tested before they are saved; the
//! macOS permissions; and how fast Parachute moves. Once Parachute runs, the
//! same window is Settings, which adds the models, their voices and the
//! user's own instructions.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSScreen, NSView, NSWindow, NSWindowStyleMask,
    NSWindowTitleVisibility, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSString, NSURL};
use serde_json::{Value, json};

use crate::input::Speed;
use crate::permissions::{self, Permission};
use crate::prefs;
use crate::secrets;
use crate::web::Page;

const SIZE: CGSize = CGSize { width: 940.0, height: 660.0 };
/// The strip along the top that drags the window; the page would take it.
const GRIP: f64 = 30.0;
const POLL: Duration = Duration::from_secs(1);
/// Where "Get a key" may lead.
const KEY_PAGE: &str = "https://platform.openai.com/api-keys";

type Finish = Box<dyn FnOnce()>;

struct State {
    window: Retained<NSWindow>,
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
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            f(state);
        }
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
    let Some(mtm) = MainThreadMarker::new() else { return };
    show(mtm, None);
    let section = section.to_string();
    with_state(|s| s.page.send(&json!({"t": "section", "v": section})));
}

/// Shows setup. `on_finish` runs on the main thread when the user finishes;
/// pass `None` when Parachute is already running, which shows Settings.
pub fn show(mtm: MainThreadMarker, on_finish: Option<Finish>) {
    crate::notch::collapse();
    bring_forward(mtm);
    let reopened = STATE.with(|s| s.borrow().is_some());
    if reopened {
        with_state(|s| {
            if on_finish.is_some() {
                s.on_finish = on_finish;
            }
            s.open.store(true, Ordering::Relaxed);
            s.saved = secrets::stored_key().is_some();
            s.window.makeKeyAndOrderFront(None);
            s.window.orderFrontRegardless();
            push_status(s, Some("keys"));
        });
        poll_permissions();
        fetch_catalog();
        return;
    }

    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::FullSizeContentView;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            CGRect::new(CGPoint::ZERO, SIZE),
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Set up Parachute"));
    window.setTitlebarAppearsTransparent(true);
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    window.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(0.118, 0.11, 0.11, 1.0)));

    let bounds = CGRect::new(CGPoint::ZERO, SIZE);
    let root = NSView::initWithFrame(NSView::alloc(mtm), bounds);
    let page = Page::new(mtm, bounds, include_str!("ui/setup.html"), received);
    page.view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    root.addSubview(&page.view);
    let grip = NSView::initWithFrame(NSView::alloc(mtm), CGRect::new(CGPoint::new(0.0, SIZE.height - GRIP), CGSize::new(SIZE.width, GRIP)));
    grip.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin);
    root.addSubview(&grip);
    window.setContentView(Some(&root));
    window.setMovableByWindowBackground(true);
    center(mtm, &window);
    window.makeKeyAndOrderFront(None);
    window.orderFrontRegardless();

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
        DispatchQueue::main().exec_async(move || with_state(|s| s.page.send(&catalog)));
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
        DispatchQueue::main().exec_async(move || with_state(|s| s.page.send(&message)));
    });
}

/// A menu bar app is never active on its own, and `activate` only asks; a
/// window shown without taking the front would open behind the user's.
/// Whether the setup window is on screen.
pub fn is_open() -> bool {
    STATE.with(|s| s.borrow().as_ref().is_some_and(|s| s.open.load(Ordering::Relaxed)))
}

/// In the middle of the screen below the menu bar. AppKit's `center` sets
/// windows high, where the title bar can end up under the open notch.
fn center(mtm: MainThreadMarker, window: &NSWindow) {
    let Some(visible) = NSScreen::mainScreen(mtm).map(|s| s.visibleFrame()) else { return window.center() };
    let size = window.frame().size;
    let x = visible.origin.x + (visible.size.width - size.width) / 2.0;
    let y = visible.origin.y + ((visible.size.height - size.height) / 2.0).max(0.0);
    window.setFrameOrigin(CGPoint::new(x, y));
}

fn bring_forward(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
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

/// Watches for permissions granted in System Settings while setup is open.
fn poll_permissions() {
    let Some(open) = STATE.with(|s| s.borrow().as_ref().map(|s| s.open.clone())) else { return };
    std::thread::spawn(move || {
        while open.load(Ordering::Relaxed) {
            std::thread::sleep(POLL);
            DispatchQueue::main().exec_async(|| {
                with_state(|s| {
                    if !s.window.isVisible() {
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
            if url == KEY_PAGE
                && let Some(url) = NSURL::URLWithString(&NSString::from_str(&url))
            {
                NSWorkspace::sharedWorkspace().openURL(&url);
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
        DispatchQueue::main().exec_async(move || {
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
        s.window.orderOut(None);
        start = s.on_finish.take();
    });
    if let Some(start) = start {
        start();
    }
}
