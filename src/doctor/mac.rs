//! The macOS permission without which nothing works.

pub const NO_AUDIO: &str = "grant Microphone";

pub fn permission() -> (&'static str, anyhow::Result<String>) {
    ("accessibility", match crate::ax::is_trusted(false) {
        true => Ok("granted".into()),
        false => Err(anyhow::anyhow!("not granted (System Settings → Privacy & Security → Accessibility)")),
    })
}
