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

/// Opens a URL or a file with the app the system picks for it.
pub fn open(target: &str) -> anyhow::Result<()> {
    let out = std::process::Command::new("/usr/bin/open").arg(target).output()?;
    anyhow::ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}
