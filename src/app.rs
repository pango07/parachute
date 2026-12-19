//! The app's main thread: proof of being on it, and getting work onto it from
//! any other thread. Windows and the notch, menu and setup state live there.
//!
//! `MainThread` is the token every window-making function takes, and
//! `on_main` is how other threads reach them.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;
