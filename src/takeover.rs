use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes};
use core_graphics::event::{
    CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    CallbackResult, EventField,
};

use crate::control::{Control, SYNTHETIC_MARKER};
use crate::permissions::Permission;

const ESCAPE: i64 = 53;
const SPACE: i64 = 49;
const DOUBLE_ESCAPE_WINDOW_MS: u64 = 1000;

/// Watches the user's physical input. Any of it pauses the agent; Escape twice
/// within a second stops the task. Our own synthesized events carry
/// `SYNTHETIC_MARKER` and are ignored.
pub fn spawn(control: Arc<Control>) {
    if !Permission::Input.granted() {
        tracing::warn!(
            "Input Monitoring is not granted: Escape-to-stop needs it. Mouse takeover still works."
        );
    }
    std::thread::Builder::new()
        .name("takeover-tap".into())
        .spawn(move || {
            let last_escape = AtomicU64::new(0);
            let events = vec![
                CGEventType::MouseMoved,
                CGEventType::LeftMouseDown,
                CGEventType::RightMouseDown,
                CGEventType::OtherMouseDown,
                CGEventType::LeftMouseDragged,
                CGEventType::ScrollWheel,
                CGEventType::KeyDown,
            ];
            let tap = CGEventTap::new(
                CGEventTapLocation::Session,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::ListenOnly,
                events,
                move |_, kind, event| {
                    if event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA)
                        == SYNTHETIC_MARKER
                    {
                        return CallbackResult::Keep;
                    }
                    control.note_user_input();
                    if matches!(kind, CGEventType::KeyDown)
                        && event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) == ESCAPE
                    {
                        let now = control.now_ms();
                        let previous = last_escape.swap(now, Ordering::Relaxed);
                        if now - previous <= DOUBLE_ESCAPE_WINDOW_MS {
                            last_escape.store(0, Ordering::Relaxed);
                            control.request_stop();
                        }
                    }
                    CallbackResult::Keep
                },
            );
            match tap {
                Ok(tap) => run(tap),
                Err(()) => tracing::error!("could not install the input tap; grant Accessibility access"),
            }
        })
        .expect("spawn takeover thread");
}

/// Global shortcuts on the space bar, each a set of modifiers and what it
/// does. The key is kept from the app in front.
pub fn spawn_shortcuts(shortcuts: Vec<(CGEventFlags, Box<dyn Fn() + Send>)>) {
    std::thread::Builder::new()
        .name("shortcut-tap".into())
        .spawn(move || {
            let tap = CGEventTap::new(
                CGEventTapLocation::Session,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                vec![CGEventType::KeyDown],
                move |_, _, event| {
                    let space = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) == SPACE
                        && event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) == 0
                        && event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) != SYNTHETIC_MARKER;
                    if !space {
                        return CallbackResult::Keep;
                    }
                    let modifiers = event.get_flags()
                        & (CGEventFlags::CGEventFlagControl
                            | CGEventFlags::CGEventFlagCommand
                            | CGEventFlags::CGEventFlagAlternate
                            | CGEventFlags::CGEventFlagShift);
                    match shortcuts.iter().find(|(m, _)| *m == modifiers) {
                        Some((_, on_press)) => {
                            on_press();
                            CallbackResult::Drop
                        }
                        None => CallbackResult::Keep,
                    }
                },
            );
            match tap {
                Ok(tap) => run(tap),
                Err(()) => tracing::warn!("could not install the Control-Space shortcuts; grant Accessibility access"),
            }
        })
        .expect("spawn shortcut thread");
}

/// Runs an event tap on the current thread until the process ends.
fn run(tap: CGEventTap<'static>) {
    let source = tap.mach_port().create_runloop_source(0).expect("run loop source for an input tap");
    CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopCommonModes });
    tap.enable();
    CFRunLoop::run_current();
}
