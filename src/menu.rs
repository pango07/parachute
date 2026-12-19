//! Parachute's presence outside the notch: on macOS a Dock icon, the app and
//! Edit menus and a menu bar item; on Windows a notification area icon. Both
//! offer the same menu, which the notch's ⋯ button also shows.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

fn listening_title(listening: bool) -> &'static str {
    if listening { "Pause Listening" } else { "Resume Listening" }
}
