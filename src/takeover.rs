//! Watches the user's physical input. Any of it pauses the agent; Escape twice
//! within a second stops the task. Also the global shortcuts on the space bar.

use std::ops::BitOr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::control::Control;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

const DOUBLE_ESCAPE_WINDOW_MS: u64 = 1000;

/// The modifiers held with a shortcut. `META` is Command on macOS and the
/// Windows key on Windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const CTRL: Self = Self(1);
    pub const SHIFT: Self = Self(2);
    pub const ALT: Self = Self(4);
    pub const META: Self = Self(8);
}

impl BitOr for Modifiers {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// What the takeover watch does with each physical input it sees.
struct Watch {
    control: Arc<Control>,
    last_escape: AtomicU64,
}

impl Watch {
    fn new(control: Arc<Control>) -> Self {
        Self { control, last_escape: AtomicU64::new(0) }
    }

    fn noticed(&self, escape: bool) {
        self.control.note_user_input();
        if escape {
            let now = self.control.now_ms();
            let previous = self.last_escape.swap(now, Ordering::Relaxed);
            if now - previous <= DOUBLE_ESCAPE_WINDOW_MS {
                self.last_escape.store(0, Ordering::Relaxed);
                self.control.request_stop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_combine_and_compare_as_sets() {
        assert_eq!(Modifiers::CTRL | Modifiers::SHIFT, Modifiers::SHIFT | Modifiers::CTRL);
        assert_ne!(Modifiers::CTRL | Modifiers::SHIFT, Modifiers::CTRL);
        assert_eq!(Modifiers::default() | Modifiers::ALT, Modifiers::ALT);
        let all = [Modifiers::CTRL, Modifiers::SHIFT, Modifiers::ALT, Modifiers::META];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn any_input_is_noticed_and_two_quick_escapes_stop() {
        let control = Arc::new(Control::new());
        std::thread::sleep(std::time::Duration::from_millis(DOUBLE_ESCAPE_WINDOW_MS + 20));
        let watch = Watch::new(control.clone());
        let guard = || {
            let guard = control.guard();
            std::thread::sleep(std::time::Duration::from_millis(2));
            guard
        };
        let first = guard();
        watch.noticed(false);
        assert_eq!(first.check(), Err(crate::control::Interruption::UserInput));
        let guard = guard();
        watch.noticed(true);
        assert_eq!(guard.check(), Err(crate::control::Interruption::UserInput), "one escape only pauses");
        watch.noticed(true);
        assert_eq!(guard.check(), Err(crate::control::Interruption::Stopped));
    }
}
