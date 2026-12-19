//! Windows needs no grant to see the screen or read controls; the
//! microphone's privacy switch is the one that can be off.

use crate::permissions::Permission;

pub const NO_AUDIO: &str = "check Settings → Privacy & security → Microphone, and the input device in Settings → System → Sound";

pub fn permission() -> (&'static str, anyhow::Result<String>) {
    ("microphone access", match Permission::Microphone.granted() {
        true => Ok("allowed for desktop apps".into()),
        false => Err(anyhow::anyhow!("blocked: turn on Microphone access and Let desktop apps access your microphone in Settings → Privacy & security → Microphone")),
    })
}
