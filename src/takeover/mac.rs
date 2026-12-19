use std::sync::Arc;

use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes};
use core_graphics::event::{
    CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    CallbackResult, EventField,
};

use super::{Modifiers, Watch};
use crate::control::{Control, SYNTHETIC_MARKER};
use crate::permissions::Permission;

const ESCAPE: i64 = 53;
const SPACE: i64 = 49;

/// Watches the user's physical input. Our own synthesized events carry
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
            let watch = Watch::new(control);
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
                    watch.noticed(
                        matches!(kind, CGEventType::KeyDown)
                            && event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) == ESCAPE,
                    );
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
pub fn spawn_shortcuts(shortcuts: Vec<(impl Into<Modifiers>, Box<dyn Fn() + Send>)>) {
    let shortcuts: Vec<(Modifiers, _)> = shortcuts.into_iter().map(|(m, f)| (m.into(), f)).collect();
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
                    let modifiers = Modifiers::from(event.get_flags());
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

impl From<CGEventFlags> for Modifiers {
    fn from(flags: CGEventFlags) -> Self {
        [
            (CGEventFlags::CGEventFlagControl, Modifiers::CTRL),
            (CGEventFlags::CGEventFlagCommand, Modifiers::META),
            (CGEventFlags::CGEventFlagAlternate, Modifiers::ALT),
            (CGEventFlags::CGEventFlagShift, Modifiers::SHIFT),
        ]
        .into_iter()
        .filter(|(flag, _)| flags.contains(*flag))
        .fold(Modifiers::default(), |held, (_, m)| held | m)
    }
}

/// Runs an event tap on the current thread until the process ends.
fn run(tap: CGEventTap<'static>) {
    let source = tap.mach_port().create_runloop_source(0).expect("run loop source for an input tap");
    CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopCommonModes });
    tap.enable();
    CFRunLoop::run_current();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_four_modifiers_count() {
        let held = Modifiers::from;
        let caps = CGEventFlags::CGEventFlagAlphaShift | CGEventFlags::CGEventFlagNumericPad;
        assert_eq!(held(CGEventFlags::CGEventFlagControl | caps), Modifiers::CTRL);
        assert_eq!(held(CGEventFlags::CGEventFlagControl | CGEventFlags::CGEventFlagShift), Modifiers::CTRL | Modifiers::SHIFT);
        assert_eq!(held(CGEventFlags::CGEventFlagCommand), Modifiers::META);
        assert_eq!(held(CGEventFlags::CGEventFlagAlternate), Modifiers::ALT);
        assert_eq!(held(CGEventFlags::empty()), Modifiers::default());
    }
}
