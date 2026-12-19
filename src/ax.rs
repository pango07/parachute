//! Accessibility: finding a control by its label, reading the focused element
//! and the frontmost app.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
