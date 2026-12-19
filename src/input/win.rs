use std::sync::OnceLock;

use anyhow::{Context, bail};
use windows::Win32::Foundation::{HANDLE, HWND, POINT};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    TokenIntegrityLevel,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW, SendInput,
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7,
    VK_F8, VK_F9, VK_F10, VK_F11, VK_F12, VK_HOME, VK_INSERT,
    VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6,
    VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETWHEELSCROLLCHARS,
    SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW, WHEEL_DELTA, WindowFromPoint,
};
use windows::core::{Owned, PWSTR};

use super::{Button, KeyCombo};
use crate::control::SYNTHETIC_MARKER;
use crate::geom::Point;

/// Carried in `dwExtraInfo` so the takeover hook can tell our input from the user's.
const MARKER: usize = SYNTHETIC_MARKER as usize;

fn send(inputs: &[INPUT]) -> anyhow::Result<()> {
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        let e = windows::core::Error::from_thread();
        tracing::warn!(sent, of = inputs.len(), "SendInput: {e}");
        bail!("Windows refused the synthetic input ({e}); a UAC prompt or the lock screen may be up");
    }
    Ok(())
}

pub(super) fn cursor_position() -> anyhow::Result<Point> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.context("could not read the cursor")?;
    Ok(Point::new(p.x as f64, p.y as f64))
}

fn pixel(p: Point) -> POINT {
    POINT { x: p.x.round() as i32, y: p.y.round() as i32 }
}

/// The virtual screen's origin and size, in physical pixels.
fn desktop() -> anyhow::Result<(i32, i32, i32, i32)> {
    let metric = |m| unsafe { GetSystemMetrics(m) };
    let (width, height) = (metric(SM_CXVIRTUALSCREEN), metric(SM_CYVIRTUALSCREEN));
    if width <= 0 || height <= 0 {
        bail!("could not read the size of the virtual screen");
    }
    Ok((metric(SM_XVIRTUALSCREEN), metric(SM_YVIRTUALSCREEN), width, height))
}

/// Absolute input runs 0..=65535 across the virtual screen. Aiming at the
/// middle of the pixel lands on it whichever way Windows rounds.
fn normalize(v: f64, origin: i32, extent: i32) -> i32 {
    let offset = (v.round() - origin as f64).clamp(0.0, (extent - 1) as f64);
    (((offset + 0.5) * 65536.0 / extent as f64) as i32).clamp(0, 65535)
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: MARKER },
        },
    }
}

/// A mouse event that also puts the pointer at `at`.
fn mouse_at(at: Point, flags: MOUSE_EVENT_FLAGS) -> anyhow::Result<INPUT> {
    let (left, top, width, height) = desktop()?;
    let flags = flags | MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    Ok(mouse_input(flags, normalize(at.x, left, width), normalize(at.y, top, height), 0))
}

/// Windows holds the button itself, so a drag is the same move.
pub(super) fn move_pointer(to: Point, _dragging: bool) -> anyhow::Result<()> {
    send(&[mouse_at(to, MOUSE_EVENT_FLAGS(0))?])
}

/// Windows counts clicks into a double click itself, from their timing.
pub(super) fn mouse_button(at: Point, button: Button, down: bool, _click: Option<i64>) -> anyhow::Result<()> {
    if down {
        ensure_reachable(unsafe { WindowFromPoint(pixel(at)) })?;
    }
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let flags = button_flags(button, down, swapped);
    send(&[mouse_at(at, flags)?])
}

/// SendInput's buttons are physical ones, which a left-handed setup swaps.
fn button_flags(button: Button, down: bool, swapped: bool) -> MOUSE_EVENT_FLAGS {
    let physical_left = matches!(button, Button::Left) != swapped;
    match (physical_left, down) {
        (true, true) => MOUSEEVENTF_LEFTDOWN,
        (true, false) => MOUSEEVENTF_LEFTUP,
        (false, true) => MOUSEEVENTF_RIGHTDOWN,
        (false, false) => MOUSEEVENTF_RIGHTUP,
    }
}

pub(super) fn scroll_line(dx: i32, dy: i32) -> anyhow::Result<()> {
    ensure_reachable(unsafe { WindowFromPoint(pixel(cursor_position()?)) })?;
    let mut inputs = Vec::with_capacity(2);
    if dy != 0 {
        inputs.push(mouse_input(MOUSEEVENTF_WHEEL, 0, 0, dy * wheel_per_line(SPI_GETWHEELSCROLLLINES)));
    }
    if dx != 0 {
        // Positive is left here, and right to Windows.
        inputs.push(mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, -dx * wheel_per_line(SPI_GETWHEELSCROLLCHARS)));
    }
    send(&inputs)
}

/// The wheel delta that scrolls one line (or column), from how many one
/// notch scrolls in the user's settings.
fn wheel_per_line(setting: SYSTEM_PARAMETERS_INFO_ACTION) -> i32 {
    let mut lines: u32 = 3;
    let read = unsafe {
        SystemParametersInfoW(setting, 0, Some(&mut lines as *mut u32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    if let Err(e) = read {
        tracing::warn!("could not read the wheel scroll setting: {e}");
        lines = 3;
    }
    delta_per_line(lines)
}

fn delta_per_line(lines_per_notch: u32) -> i32 {
    match lines_per_notch {
        // Zero, or a page per notch.
        0 | u32::MAX => WHEEL_DELTA as i32,
        n => (WHEEL_DELTA / n).max(1) as i32,
    }
}

fn key_input(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: MARKER } },
    }
}

/// Each UTF-16 unit goes as its own key, surrogate pairs included; one
/// SendInput keeps the pair together.
fn unicode_inputs(utf16: &[u16]) -> Vec<INPUT> {
    utf16
        .iter()
        .flat_map(|&unit| {
            [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP].map(|flags| key_input(VIRTUAL_KEY(0), unit, flags))
        })
        .collect()
}

pub(super) fn type_utf16(utf16: &[u16]) -> anyhow::Result<()> {
    ensure_reachable(unsafe { GetForegroundWindow() })?;
    send(&unicode_inputs(utf16))
}

/// Presses the modifiers in order, then the key, and lets go in reverse. A
/// failure part way still lets go of whatever went down.
pub(super) fn press_combo(combo: &KeyCombo) -> anyhow::Result<()> {
    let (mut keys, key) = native(combo)?;
    keys.push(key);
    ensure_reachable(unsafe { GetForegroundWindow() })?;
    let mut result = Ok(());
    let mut pressed = 0;
    for &vk in &keys {
        result = key_event(vk, true);
        if result.is_err() {
            break;
        }
        pressed += 1;
    }
    for &vk in keys[..pressed].iter().rev() {
        let released = key_event(vk, false);
        if result.is_ok() {
            result = released;
        }
    }
    result
}

fn key_event(vk: VIRTUAL_KEY, down: bool) -> anyhow::Result<()> {
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if extended(vk) { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    send(&[key_input(vk, scan, flags)])?;
    std::thread::sleep(std::time::Duration::from_millis(6));
    Ok(())
}

/// Keys with extended scan codes. Without the flag, the arrows and the keys
/// above them read as the numeric keypad's.
fn extended(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE
            | VK_LWIN | VK_RWIN
    )
}

pub(super) fn native(combo: &KeyCombo) -> anyhow::Result<(Vec<VIRTUAL_KEY>, VIRTUAL_KEY)> {
    combo.resolve(modifier, key_code)
}

/// The macOS names the model may still write press their Windows
/// counterparts. As on macOS, `delete` is Backspace's canonical name and
/// `forwarddelete` the Delete key's, but Windows calls the Delete key "delete".
pub(super) fn platform_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "cmd" | "command" => "ctrl",
        "option" | "opt" => "alt",
        "meta" | "super" | "windows" => "win",
        "backspace" => "delete",
        "delete" | "del" => "forwarddelete",
        _ => return None,
    })
}

fn modifier(name: &str) -> Option<VIRTUAL_KEY> {
    Some(match name {
        "ctrl" => VK_CONTROL,
        "alt" => VK_MENU,
        "shift" => VK_SHIFT,
        "win" => VK_LWIN,
        _ => return None,
    })
}

/// Virtual keys as on a US layout, which is what shortcuts are named by.
fn key_code(name: &str) -> Option<VIRTUAL_KEY> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(match c {
            'a'..='z' => VIRTUAL_KEY(c.to_ascii_uppercase() as u16),
            '0'..='9' => VIRTUAL_KEY(c as u16),
            ';' => VK_OEM_1,
            '=' => VK_OEM_PLUS,
            ',' => VK_OEM_COMMA,
            '-' => VK_OEM_MINUS,
            '.' => VK_OEM_PERIOD,
            '/' => VK_OEM_2,
            '`' => VK_OEM_3,
            '[' => VK_OEM_4,
            '\\' => VK_OEM_5,
            ']' => VK_OEM_6,
            '\'' => VK_OEM_7,
            _ => return None,
        });
    }
    Some(match name {
        "return" => VK_RETURN,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "delete" => VK_BACK,
        "escape" => VK_ESCAPE,
        "forwarddelete" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "down" => VK_DOWN,
        "up" => VK_UP,
        "f1" => VK_F1, "f2" => VK_F2, "f3" => VK_F3, "f4" => VK_F4, "f5" => VK_F5, "f6" => VK_F6,
        "f7" => VK_F7, "f8" => VK_F8, "f9" => VK_F9, "f10" => VK_F10, "f11" => VK_F11, "f12" => VK_F12,
        _ => return None,
    })
}

/// Windows keeps input from reaching the windows of a process with a higher
/// integrity level than ours (UIPI), such as an app run as administrator,
/// and says nothing when it drops it.
fn ensure_reachable(window: HWND) -> anyhow::Result<()> {
    if window.is_invalid() {
        return Ok(());
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid == 0 {
        return Ok(());
    }
    match elevated_above_us(pid) {
        Ok(None) => Ok(()),
        Ok(Some(app)) => bail!(
            "{app} is running as administrator, and Windows blocks input to it from apps that aren't. Ask the user to do this step themselves, or to run Parachute as administrator."
        ),
        Err(e) => {
            tracing::warn!(pid, "could not read the integrity level of the window's process: {e}");
            Ok(())
        }
    }
}

/// The process's name if it runs at a higher integrity level than we do.
fn elevated_above_us(pid: u32) -> windows::core::Result<Option<String>> {
    static OURS: OnceLock<Option<u32>> = OnceLock::new();
    let ours = *OURS.get_or_init(|| {
        integrity(unsafe { GetCurrentProcess() })
            .inspect_err(|e| tracing::warn!("could not read our own integrity level: {e}"))
            .ok()
    });
    let Some(ours) = ours else { return Ok(None) };
    let process = unsafe { Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?) };
    if integrity(*process)? <= ours {
        return Ok(None);
    }
    Ok(Some(image_name(*process).unwrap_or_else(|| "The app in front".into())))
}

fn integrity(process: HANDLE) -> windows::core::Result<u32> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token)? };
    let token = unsafe { Owned::new(token) };
    let mut size = 0;
    // The first call only asks for the size, and fails for want of room.
    let _ = unsafe { GetTokenInformation(*token, TokenIntegrityLevel, None, 0, &mut size) };
    if (size as usize) < size_of::<TOKEN_MANDATORY_LABEL>() {
        return Err(windows::core::Error::from_thread());
    }
    let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
    unsafe { GetTokenInformation(*token, TokenIntegrityLevel, Some(buffer.as_mut_ptr().cast()), size, &mut size)? };
    let label = unsafe { &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() };
    let sid = label.Label.Sid;
    let count = unsafe { GetSidSubAuthorityCount(sid) };
    if count.is_null() || unsafe { *count } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    let level = unsafe { GetSidSubAuthority(sid, (*count - 1) as u32) };
    if level.is_null() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(unsafe { *level })
}

fn image_name(process: HANDLE) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len) }.ok()?;
    let path = String::from_utf16_lossy(&buffer[..len as usize]);
    path.rsplit('\\').next().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(spec: &str) -> (Vec<VIRTUAL_KEY>, VIRTUAL_KEY) {
        native(&KeyCombo::parse(spec).unwrap_or_else(|e| panic!("`{spec}`: {e:#}"))).unwrap()
    }

    fn key(spec: &str) -> VIRTUAL_KEY {
        keys(spec).1
    }

    #[test]
    fn named_keys_map_to_virtual_keys() {
        let expected = [
            ("return", VK_RETURN), ("enter", VK_RETURN), ("tab", VK_TAB), ("space", VK_SPACE),
            ("backspace", VK_BACK), ("delete", VK_DELETE), ("del", VK_DELETE), ("forwarddelete", VK_DELETE),
            ("escape", VK_ESCAPE), ("esc", VK_ESCAPE), ("home", VK_HOME), ("end", VK_END),
            ("pageup", VK_PRIOR), ("pagedown", VK_NEXT), ("left", VK_LEFT), ("right", VK_RIGHT),
            ("down", VK_DOWN), ("up", VK_UP), ("f1", VK_F1), ("f5", VK_F5), ("f12", VK_F12),
        ];
        for (name, vk) in expected {
            assert_eq!(key(name), vk, "{name}");
        }
        for name in ["f0", "f01", "f13", "fx"] {
            assert!(KeyCombo::parse(name).is_err(), "{name}");
        }
    }

    #[test]
    fn characters_map_to_us_virtual_keys() {
        assert_eq!(key("a"), VIRTUAL_KEY(0x41));
        assert_eq!(key("Z"), VIRTUAL_KEY(0x5A));
        assert_eq!(key("0"), VIRTUAL_KEY(0x30));
        assert_eq!(key("9"), VIRTUAL_KEY(0x39));
        let punctuation = [
            (";", VK_OEM_1), ("=", VK_OEM_PLUS), (",", VK_OEM_COMMA), ("-", VK_OEM_MINUS), (".", VK_OEM_PERIOD),
            ("/", VK_OEM_2), ("`", VK_OEM_3), ("[", VK_OEM_4), ("\\", VK_OEM_5), ("]", VK_OEM_6), ("'", VK_OEM_7),
        ];
        for (name, vk) in punctuation {
            assert_eq!(key(name), vk, "{name}");
        }
        let mut codes: Vec<u16> = "abcdefghijklmnopqrstuvwxyz0123456789;=,-./`[\\]'".chars().map(|c| key(&c.to_string()).0).collect();
        let count = codes.len();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), count, "two characters share a virtual key");
    }

    #[test]
    fn mac_modifier_names_press_their_windows_counterparts() {
        for (alias, vk) in [
            ("ctrl", VK_CONTROL), ("control", VK_CONTROL), ("cmd", VK_CONTROL), ("command", VK_CONTROL),
            ("alt", VK_MENU), ("opt", VK_MENU), ("option", VK_MENU),
            ("win", VK_LWIN), ("windows", VK_LWIN), ("meta", VK_LWIN), ("super", VK_LWIN),
            ("shift", VK_SHIFT),
        ] {
            assert_eq!(keys(&format!("{alias}+a")), (vec![vk], VIRTUAL_KEY(0x41)), "{alias}");
        }
        assert_eq!(keys("ctrl+alt+shift+win+k").0, vec![VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN]);
    }

    #[test]
    fn names_are_canonical_for_rules_to_read() {
        assert_eq!(KeyCombo::parse("Cmd+Shift+Delete").unwrap().names, vec!["ctrl", "shift", "forwarddelete"]);
        assert_eq!(KeyCombo::parse("ctrl+backspace").unwrap().names, vec!["ctrl", "delete"]);
        assert_eq!(KeyCombo::parse("Super+Enter").unwrap().names, vec!["win", "return"]);
        assert_eq!(KeyCombo::parse("Option+Esc").unwrap().names, vec!["alt", "escape"]);
    }

    #[test]
    fn keys_off_the_main_block_are_extended() {
        for vk in [VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN, VK_HOME, VK_END, VK_PRIOR, VK_NEXT, VK_DELETE, VK_LWIN] {
            assert!(extended(vk), "{vk:?}");
        }
        for vk in [VK_RETURN, VK_BACK, VK_TAB, VK_SPACE, VK_CONTROL, VK_SHIFT, VK_MENU, VIRTUAL_KEY(0x41)] {
            assert!(!extended(vk), "{vk:?}");
        }
    }

    #[test]
    fn absolute_coordinates_land_on_the_pixel_under_either_rounding() {
        for (origin, extent) in [(0, 1920), (-2560, 6400), (0, 3840), (-1080, 1080), (0, 2)] {
            for offset in [0, 1, extent / 2, extent - 1] {
                let n = normalize((origin + offset) as f64, origin, extent);
                assert!((0..=65535).contains(&n));
                assert_eq!((n as i64 * extent as i64) >> 16, offset as i64, "{origin} {extent} {offset}");
                assert_eq!((n as f64 * (extent - 1) as f64 / 65535.0).round() as i32, offset, "{origin} {extent} {offset}");
            }
        }
        assert_eq!(normalize(-99999.0, 0, 1920), normalize(0.0, 0, 1920));
        assert_eq!(normalize(99999.0, 0, 1920), normalize(1919.0, 0, 1920));
        assert_eq!(normalize(100.4, 0, 1920), normalize(100.0, 0, 1920));
    }

    #[test]
    fn one_line_follows_the_wheel_setting() {
        assert_eq!(delta_per_line(3), 40);
        assert_eq!(delta_per_line(1), 120);
        assert_eq!(delta_per_line(0), 120);
        assert_eq!(delta_per_line(u32::MAX), 120);
        assert_eq!(delta_per_line(500), 1);
    }

    #[test]
    fn text_goes_as_unicode_key_pairs_keeping_surrogates_together() {
        let utf16: Vec<u16> = "a😀".encode_utf16().collect();
        assert_eq!(utf16.len(), 3);
        let inputs = unicode_inputs(&utf16);
        assert_eq!(inputs.len(), 6);
        for (i, input) in inputs.iter().enumerate() {
            assert_eq!(input.r#type, INPUT_KEYBOARD);
            let ki = unsafe { input.Anonymous.ki };
            assert_eq!(ki.wVk, VIRTUAL_KEY(0));
            assert_eq!(ki.wScan, utf16[i / 2]);
            assert!(ki.dwFlags.contains(KEYEVENTF_UNICODE));
            assert_eq!(ki.dwFlags.contains(KEYEVENTF_KEYUP), i % 2 == 1);
            assert_eq!(ki.dwExtraInfo, MARKER);
        }
    }

    #[test]
    fn the_buttons_swap_for_left_handers() {
        assert_eq!(button_flags(Button::Left, true, false), MOUSEEVENTF_LEFTDOWN);
        assert_eq!(button_flags(Button::Left, false, false), MOUSEEVENTF_LEFTUP);
        assert_eq!(button_flags(Button::Right, true, false), MOUSEEVENTF_RIGHTDOWN);
        assert_eq!(button_flags(Button::Right, false, false), MOUSEEVENTF_RIGHTUP);
        assert_eq!(button_flags(Button::Left, true, true), MOUSEEVENTF_RIGHTDOWN);
        assert_eq!(button_flags(Button::Left, false, true), MOUSEEVENTF_RIGHTUP);
        assert_eq!(button_flags(Button::Right, true, true), MOUSEEVENTF_LEFTDOWN);
        assert_eq!(button_flags(Button::Right, false, true), MOUSEEVENTF_LEFTUP);
    }
}
