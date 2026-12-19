//! Choices the user makes in Parachute: kept in its user defaults on macOS,
//! and in a JSON file under %APPDATA% on Windows.

#[cfg(target_os = "macos")] mod mac;
#[cfg(target_os = "macos")] use mac as platform;
#[cfg(windows)] mod win;
#[cfg(windows)] use win as platform;

use crate::input::Speed;

const SPEAK_REPLIES: &str = "speakReplies";
const SPEED: &str = "speed";
const SET_UP: &str = "setUp";

fn flag(key: &str, unset: bool) -> bool {
    platform::flag(key).unwrap_or(unset)
}

/// Whether replies are spoken aloud, as the user last left it.
pub fn speak_replies() -> bool {
    flag(SPEAK_REPLIES, true)
}

pub fn set_speak_replies(on: bool) {
    platform::set_flag(SPEAK_REPLIES, on);
}

/// Whether the user has been through setup once.
pub fn set_up() -> bool {
    flag(SET_UP, false)
}

pub fn set_set_up(done: bool) {
    platform::set_flag(SET_UP, done);
}

pub fn speed() -> Option<Speed> {
    Speed::from_name(&platform::string(SPEED)?)
}

pub fn set_speed(speed: Speed) {
    platform::set_string(SPEED, &speed.name());
}

/// Settings stored as text, set from the Settings window. Each one that
/// changes how the voice session runs needs the session restarted.
pub const WORKER_MODEL: &str = "workerModel";
pub const WORKER_EFFORT: &str = "workerEffort";
pub const WORKER_TIER: &str = "workerTier";
pub const INSTRUCTIONS: &str = "customInstructions";
/// Frames a second of screen video for a model that takes video, or `off`.
pub const VIDEO_FPS: &str = "videoFps";
pub const DEFAULT_VIDEO_FPS: u32 = 10;
/// Who carries out what GPT-Live delegates: `client` or `responses`.
pub const DELEGATION: &str = "delegation";

/// Screen video frames a second, from `value`; `None` when video is off.
pub fn video_fps(value: Option<&str>) -> Option<u32> {
    let Some(value) = value.map(str::trim) else {
        return Some(DEFAULT_VIDEO_FPS);
    };
    if value.eq_ignore_ascii_case("off") {
        return None;
    }
    match value.parse::<u32>() {
        Ok(0) => None,
        Ok(n) => Some(n.min(15)),
        Err(_) => Some(DEFAULT_VIDEO_FPS),
    }
}

pub const VOICE_MODEL: &str = "voiceModel.openai";
pub const VOICE: &str = "voice.openai";

/// Every text setting the Settings window may change.
pub fn is_text_setting(key: &str) -> bool {
    [VOICE_MODEL, VOICE, WORKER_MODEL, WORKER_EFFORT, WORKER_TIER, INSTRUCTIONS, VIDEO_FPS].contains(&key)
}

pub fn text(key: &str) -> Option<String> {
    platform::string(key).filter(|v| !v.trim().is_empty())
}

/// Saves `value`, or forgets the setting when it is empty, so the default
/// applies again.
pub fn set_text(key: &str, value: &str) {
    if value.trim().is_empty() {
        platform::remove(key);
    } else {
        platform::set_string(key, value.trim());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_is_on_at_the_default_rate_unless_set() {
        assert_eq!(video_fps(None), Some(DEFAULT_VIDEO_FPS));
        assert_eq!(DEFAULT_VIDEO_FPS, 10);
    }

    #[test]
    fn video_can_be_turned_off() {
        assert_eq!(video_fps(Some("off")), None);
        assert_eq!(video_fps(Some("0")), None);
        assert_eq!(video_fps(Some(" off ")), None);
        assert_eq!(video_fps(Some("Off")), None);
        assert_eq!(video_fps(Some("OFF")), None);
        assert_eq!(video_fps(Some("00")), None);
    }

    #[test]
    fn video_rate_is_kept_between_one_and_fifteen() {
        assert_eq!(video_fps(Some("5")), Some(5));
        assert_eq!(video_fps(Some(" 2\n")), Some(2));
        assert_eq!(video_fps(Some("15")), Some(15));
        assert_eq!(video_fps(Some("60")), Some(15));
    }

    #[test]
    fn an_unreadable_video_rate_falls_back_to_the_default() {
        for value in ["", "fast", "-3", "2.5"] {
            assert_eq!(video_fps(Some(value)), Some(DEFAULT_VIDEO_FPS), "{value:?}");
        }
    }

    #[test]
    fn only_the_settings_window_settings_can_be_changed_from_it() {
        for key in [VOICE_MODEL, VOICE, WORKER_MODEL, WORKER_EFFORT, WORKER_TIER, INSTRUCTIONS, VIDEO_FPS] {
            assert!(is_text_setting(key), "{key}");
        }
        for key in [SPEAK_REPLIES, SPEED, SET_UP, "", "openaiKey", "voiceModel"] {
            assert!(!is_text_setting(key), "{key}");
        }
    }
}
