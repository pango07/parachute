//! macOS: AppKit's main thread, reached through the main dispatch queue.

use std::path::PathBuf;

use dispatch2::DispatchQueue;

pub use objc2::MainThreadMarker as MainThread;

/// Runs `f` on the main thread, after whatever is already queued there.
pub fn on_main(f: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(f);
}

/// Where the log goes when there is no terminal: ~/Library/Logs/Parachute.
pub fn log_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Library/Logs/Parachute")
}
