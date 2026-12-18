//! The notch: Parachute's chat, a black shape that grows out of the top
//! centre of the screen. It is a compact pill while Parachute listens, shows a
//! line of what is happening while it works or speaks, and opens into the
//! conversation on hover, click or Control-Space.
//!
//! It is a web page in a borderless, non-activating panel, so using it leaves
//! the app the agent works in at the front. The page sizes itself and asks
//! for the window to follow; the window stays anchored to the top centre.
//! Its AppKit objects live on the main thread and `Notch` is a handle that
//! dispatches there.

use std::cell::RefCell;
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplicationActivationOptions, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSEvent, NSPanel,
    NSPopUpMenuWindowLevel, NSResponder, NSScreen, NSStatusBar, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::web::Page;

/// Screens without a notch get one drawn this wide, inside the menu bar.
const DRAWN_NOTCH_WIDTH: f64 = 180.0;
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
    panel: Retained<NSPanel>,
    page: Page,
    screen: CGRect,
    actions: UnboundedSender<Action>,
    hovered: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

define_class!(
    /// A borderless panel cannot take the keyboard unless it says it can,
    /// and the request field needs it.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ParachuteNotchPanel"]
    struct NotchPanel;

    impl NotchPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            f(state);
        }
    });
}

fn received(message: &Value) {
    let flag = || message["on"].as_bool().unwrap_or(true);
    let action = match message["t"].as_str().unwrap_or_default() {
        "ready" => return with_state(|s| s.page.opened()),
        "size" => {
            let (w, h) = (message["w"].as_f64().unwrap_or(0.0), message["h"].as_f64().unwrap_or(0.0));
            return with_state(|s| resize(s, w, h));
        }
        "release" => return release_focus(),
        "menu" => {
            let (x, y) = (message["x"].as_f64().unwrap_or(0.0), message["y"].as_f64().unwrap_or(0.0));
            return with_state(|s| {
                let frame = s.panel.frame();
                let at = CGPoint::new(frame.origin.x + x, frame.origin.y + frame.size.height - y);
                // The menu tracks the mouse in a loop of its own; let this
                // message's handler return first.
                DispatchQueue::main().exec_async(move || crate::menu::pop_up(at));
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
            return DispatchQueue::main().exec_async(move || crate::setup::open_settings(&section));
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
    DispatchQueue::main().exec_async(move || {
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

fn resize(s: &State, w: f64, h: f64) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    let origin = CGPoint::new(s.screen.origin.x + (s.screen.size.width - w) / 2.0, s.screen.origin.y + s.screen.size.height - h);
    s.panel.setFrame_display(CGRect::new(origin, CGSize::new(w, h)), true);
}

/// Hands the keyboard back to the app the agent works in. A non-activating
/// panel takes key focus without activating Parachute, so the agent's
/// keystrokes would otherwise land in the notch.
fn release_focus() {
    // Taking the panel off screen for a moment is what moves key status back
    // to the front app; activating that app again does not, as it is still
    // active.
    with_state(|s| {
        if s.panel.isKeyWindow() {
            s.panel.orderOut(None);
            s.panel.orderFrontRegardless();
        }
    });
    let workspace = NSWorkspace::sharedWorkspace();
    if let Some(front) = workspace.frontmostApplication()
        && front.processIdentifier() != std::process::id() as i32
    {
        front.activateWithOptions(NSApplicationActivationOptions::empty());
    }
}

/// The notch's width and height in points, and whether the screen has one.
fn notch_of(screen: &NSScreen) -> (f64, f64, bool) {
    let top = screen.safeAreaInsets().top;
    if top > 0.0 {
        let (left, right) = (screen.auxiliaryTopLeftArea(), screen.auxiliaryTopRightArea());
        return (screen.frame().size.width - left.size.width - right.size.width, top, true);
    }
    (DRAWN_NOTCH_WIDTH, NSStatusBar::systemStatusBar().thickness(), false)
}

/// Creates the notch on the main display. Must run on the main thread.
pub fn install(mtm: MainThreadMarker) -> (Notch, UnboundedReceiver<Action>) {
    let (actions, inbox) = unbounded_channel();
    let screens = NSScreen::screens(mtm);
    let screen = screens.firstObject().expect("a display");
    let (notch_width, notch_height, has_notch) = notch_of(&screen);
    let frame = screen.frame();
    let size = CGSize::new(notch_width + 104.0, notch_height);

    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<NotchPanel> = unsafe {
        msg_send![NotchPanel::alloc(mtm), initWithContentRect: CGRect::new(CGPoint::ZERO, size), styleMask: style,
            backing: NSBackingStoreType::Buffered, defer: false]
    };
    let panel = Retained::into_super(panel);
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setFloatingPanel(true);
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setHidesOnDeactivate(false);
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );

    let mut page = Page::new(mtm, CGRect::new(CGPoint::ZERO, size), include_str!("ui/notch.html"), received);
    page.view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    panel.setContentView(Some(&page.view));
    page.send(&json!({"t": "geometry", "notchWidth": notch_width, "notchHeight": notch_height, "hasNotch": has_notch}));

    let state = State { panel, page, screen: frame, actions, hovered: false };
    resize(&state, size.width, size.height);
    state.panel.orderFrontRegardless();
    STATE.with(|s| *s.borrow_mut() = Some(state));

    std::thread::Builder::new()
        .name("notch-hover".into())
        .spawn(|| {
            loop {
                std::thread::sleep(HOVER_POLL);
                DispatchQueue::main().exec_async(track_hover);
            }
        })
        .expect("spawn the notch hover thread");
    (Notch { _private: () }, inbox)
}

/// The panel cannot see the pointer while it is not key, so it is told.
fn track_hover() {
    with_state(|s| {
        let p = NSEvent::mouseLocation();
        let f = s.panel.frame();
        let inside =
            p.x >= f.origin.x && p.x <= f.origin.x + f.size.width && p.y >= f.origin.y && p.y <= f.origin.y + f.size.height;
        if inside != s.hovered {
            s.hovered = inside;
            s.page.send(&json!({"t": "hover", "on": inside}));
        }
    });
}

/// Opens the notch with the cursor in its request field, or puts it away.
/// Callable from any thread; does nothing before the notch is installed.
pub fn summon() {
    DispatchQueue::main().exec_async(|| {
        with_state(|s| {
            s.panel.makeKeyAndOrderFront(None);
            s.page.send(&json!({"t": "summon"}));
        })
    });
}

/// Puts the open notch away, as Settings does when it opens.
pub fn collapse() {
    DispatchQueue::main().exec_async(|| with_state(|s| s.page.send(&json!({"t": "collapse"}))));
}

/// A handle to the notch. One made with `default()` where no notch was
/// installed does nothing.
#[derive(Clone, Default)]
pub struct Notch {
    _private: (),
}

impl Notch {
    fn send(&self, message: Value) {
        DispatchQueue::main().exec_async(move || with_state(|s| s.page.send(&message)));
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
