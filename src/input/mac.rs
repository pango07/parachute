use std::time::Duration;

use anyhow::anyhow;
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGKeyCode, CGMouseButton, EventField,
    ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;

use super::{Button, KeyCombo};
use crate::control::SYNTHETIC_MARKER;

fn source() -> anyhow::Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| anyhow!("could not create a CGEventSource"))
}

fn post(event: &CGEvent) {
    event.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, SYNTHETIC_MARKER);
    event.post(CGEventTapLocation::HID);
}

pub(super) fn cursor_position() -> anyhow::Result<CGPoint> {
    let event = CGEvent::new(source()?).map_err(|_| anyhow!("could not read the cursor"))?;
    Ok(event.location())
}

fn mouse(kind: CGEventType, at: CGPoint, button: CGMouseButton) -> anyhow::Result<CGEvent> {
    CGEvent::new_mouse_event(source()?, kind, at, button)
        .map_err(|_| anyhow!("could not create a mouse event"))
}

pub(super) fn move_pointer(to: CGPoint, dragging: bool) -> anyhow::Result<()> {
    let kind = if dragging { CGEventType::LeftMouseDragged } else { CGEventType::MouseMoved };
    post(&mouse(kind, to, CGMouseButton::Left)?);
    Ok(())
}

/// `click` is the click count within a run of clicks, which the event carries.
pub(super) fn mouse_button(at: CGPoint, button: Button, down: bool, click: Option<i64>) -> anyhow::Result<()> {
    let (kind, cg_button) = match (button, down) {
        (Button::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
        (Button::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
        (Button::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
        (Button::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
    };
    let event = mouse(kind, at, cg_button)?;
    if let Some(n) = click {
        event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, n);
    }
    post(&event);
    Ok(())
}

pub(super) fn scroll_line(dx: i32, dy: i32) -> anyhow::Result<()> {
    let event = CGEvent::new_scroll_event(source()?, ScrollEventUnit::LINE, 2, dy, dx, 0)
        .map_err(|_| anyhow!("could not create a scroll event"))?;
    post(&event);
    Ok(())
}

pub(super) fn type_utf16(utf16: &[u16]) -> anyhow::Result<()> {
    for down in [true, false] {
        let event = CGEvent::new_keyboard_event(source()?, 0, down)
            .map_err(|_| anyhow!("could not create a key event"))?;
        event.set_string_from_utf16_unchecked(utf16);
        post(&event);
    }
    Ok(())
}

pub(super) fn press_combo(combo: &KeyCombo) -> anyhow::Result<()> {
    let (modifiers, key_code) = native(combo)?;
    let mut flags = CGEventFlags::empty();
    for (code, flag) in &modifiers {
        flags |= *flag;
        key(*code, true, flags)?;
    }
    key(key_code, true, flags)?;
    key(key_code, false, flags)?;
    for (code, flag) in modifiers.iter().rev() {
        flags.remove(*flag);
        key(*code, false, flags)?;
    }
    Ok(())
}

fn key(code: CGKeyCode, down: bool, flags: CGEventFlags) -> anyhow::Result<()> {
    let event = CGEvent::new_keyboard_event(source()?, code, down)
        .map_err(|_| anyhow!("could not create a key event"))?;
    event.set_flags(flags);
    post(&event);
    std::thread::sleep(Duration::from_millis(6));
    Ok(())
}

type Modifier = (CGKeyCode, CGEventFlags);

pub(super) fn native(combo: &KeyCombo) -> anyhow::Result<(Vec<Modifier>, CGKeyCode)> {
    combo.resolve(modifier, key_code)
}

pub(super) fn platform_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "command" | "meta" | "super" => "cmd",
        "option" | "opt" => "alt",
        "backspace" => "delete",
        "del" => "forwarddelete",
        _ => return None,
    })
}

fn modifier(name: &str) -> Option<Modifier> {
    Some(match name {
        "cmd" => (55, CGEventFlags::CGEventFlagCommand),
        "shift" => (56, CGEventFlags::CGEventFlagShift),
        "alt" => (58, CGEventFlags::CGEventFlagAlternate),
        "ctrl" => (59, CGEventFlags::CGEventFlagControl),
        _ => return None,
    })
}

fn key_code(name: &str) -> Option<CGKeyCode> {
    const LETTERS: &[(char, CGKeyCode)] = &[
        ('a', 0), ('s', 1), ('d', 2), ('f', 3), ('h', 4), ('g', 5), ('z', 6), ('x', 7), ('c', 8),
        ('v', 9), ('b', 11), ('q', 12), ('w', 13), ('e', 14), ('r', 15), ('y', 16), ('t', 17),
        ('1', 18), ('2', 19), ('3', 20), ('4', 21), ('6', 22), ('5', 23), ('=', 24), ('9', 25),
        ('7', 26), ('-', 27), ('8', 28), ('0', 29), (']', 30), ('o', 31), ('u', 32), ('[', 33),
        ('i', 34), ('p', 35), ('l', 37), ('j', 38), ('\'', 39), ('k', 40), (';', 41), ('\\', 42),
        (',', 43), ('/', 44), ('n', 45), ('m', 46), ('.', 47), ('`', 50),
    ];
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return LETTERS.iter().find(|(l, _)| *l == c).map(|(_, code)| *code);
    }
    Some(match name {
        "return" => 36,
        "tab" => 48,
        "space" => 49,
        "delete" => 51,
        "escape" => 53,
        "forwarddelete" => 117,
        "home" => 115,
        "end" => 119,
        "pageup" => 116,
        "pagedown" => 121,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        "f1" => 122, "f2" => 120, "f3" => 99, "f4" => 118, "f5" => 96, "f6" => 97,
        "f7" => 98, "f8" => 100, "f9" => 101, "f10" => 109, "f11" => 103, "f12" => 111,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A combo as parsed, with the codes it presses here.
    struct Parsed {
        modifiers: Vec<Modifier>,
        key: CGKeyCode,
        names: Vec<String>,
    }

    impl Parsed {
        fn has(&self, name: &str) -> bool {
            self.names.iter().any(|n| n == name)
        }
    }

    fn parse(spec: &str) -> anyhow::Result<Parsed> {
        let combo = KeyCombo::parse(spec)?;
        let (modifiers, key) = native(&combo)?;
        Ok(Parsed { modifiers, key, names: combo.names })
    }

    #[test]
    fn parses_combos() {
        let combo = parse("Cmd+Shift+T").unwrap();
        assert_eq!(combo.key, 17);
        assert_eq!(combo.modifiers.len(), 2);
        assert!(combo.has("cmd"));
        assert_eq!(parse("return").unwrap().key, 36);
        assert!(parse("cmd+bogus").is_err());
        assert!(parse("hyper+a").is_err());
    }

    fn key(spec: &str) -> CGKeyCode {
        parse(spec).unwrap_or_else(|e| panic!("`{spec}`: {e:#}")).key
    }

    fn flags(spec: &str) -> Vec<CGEventFlags> {
        parse(spec).unwrap().modifiers.into_iter().map(|(_, f)| f).collect()
    }

    #[test]
    fn named_keys_map_to_mac_virtual_key_codes() {
        let expected: &[(&str, CGKeyCode)] = &[
            ("return", 36), ("enter", 36), ("tab", 48), ("space", 49), ("delete", 51), ("backspace", 51),
            ("escape", 53), ("esc", 53), ("forwarddelete", 117), ("del", 117), ("home", 115), ("end", 119),
            ("pageup", 116), ("pagedown", 121), ("left", 123), ("right", 124), ("down", 125), ("up", 126),
            ("f1", 122), ("f2", 120), ("f3", 99), ("f4", 118), ("f5", 96), ("f6", 97),
            ("f7", 98), ("f8", 100), ("f9", 101), ("f10", 109), ("f11", 103), ("f12", 111),
        ];
        for &(name, code) in expected {
            assert_eq!(key(name), code, "{name}");
        }
    }

    #[test]
    fn characters_map_to_ansi_key_codes() {
        let expected: &[(&str, CGKeyCode)] = &[
            ("a", 0), ("s", 1), ("d", 2), ("f", 3), ("h", 4), ("g", 5), ("z", 6), ("x", 7), ("c", 8),
            ("v", 9), ("b", 11), ("q", 12), ("w", 13), ("e", 14), ("r", 15), ("y", 16), ("t", 17),
            ("o", 31), ("u", 32), ("i", 34), ("p", 35), ("l", 37), ("j", 38), ("k", 40), ("n", 45), ("m", 46),
            ("1", 18), ("2", 19), ("3", 20), ("4", 21), ("5", 23), ("6", 22), ("7", 26), ("8", 28), ("9", 25), ("0", 29),
            ("=", 24), ("-", 27), ("]", 30), ("[", 33), ("'", 39), (";", 41), ("\\", 42), (",", 43), ("/", 44),
            (".", 47), ("`", 50),
        ];
        for &(name, code) in expected {
            assert_eq!(key(name), code, "{name}");
        }
        let mut codes: Vec<CGKeyCode> = expected.iter().map(|&(_, c)| c).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), expected.len(), "two characters share a key code");
    }

    #[test]
    fn keys_and_modifiers_ignore_case_and_spaces() {
        assert_eq!(key("T"), 17);
        assert_eq!(key("RETURN"), 36);
        assert_eq!(key(" cmd + shift + t "), 17);
        assert_eq!(flags("CMD+Shift+t"), vec![CGEventFlags::CGEventFlagCommand, CGEventFlags::CGEventFlagShift]);
    }

    #[test]
    fn modifier_aliases_press_the_same_key() {
        let cmd = (55, CGEventFlags::CGEventFlagCommand);
        let alt = (58, CGEventFlags::CGEventFlagAlternate);
        let ctrl = (59, CGEventFlags::CGEventFlagControl);
        let shift = (56, CGEventFlags::CGEventFlagShift);
        for (alias, expected) in [
            ("cmd", cmd), ("command", cmd), ("meta", cmd), ("super", cmd),
            ("alt", alt), ("option", alt), ("opt", alt),
            ("ctrl", ctrl), ("control", ctrl),
            ("shift", shift),
        ] {
            let combo = parse(&format!("{alias}+a")).unwrap();
            assert_eq!(combo.modifiers.len(), 1, "{alias}");
            assert_eq!(combo.modifiers[0].0, expected.0, "{alias}");
            assert_eq!(combo.modifiers[0].1, expected.1, "{alias}");
            assert_eq!(combo.key, 0, "{alias}");
        }
    }

    #[test]
    fn modifiers_are_pressed_in_the_order_written() {
        assert_eq!(
            flags("ctrl+alt+shift+cmd+k"),
            vec![
                CGEventFlags::CGEventFlagControl,
                CGEventFlags::CGEventFlagAlternate,
                CGEventFlags::CGEventFlagShift,
                CGEventFlags::CGEventFlagCommand,
            ]
        );
        assert!(flags("return").is_empty());
    }

    #[test]
    fn names_are_kept_lowercased_for_rules_to_read() {
        let combo = parse("Cmd+Shift+Delete").unwrap();
        assert_eq!(combo.names, vec!["cmd", "shift", "delete"]);
        assert!(combo.has("delete") && combo.has("shift"));
        assert!(!combo.has("Cmd") && !combo.has("return"));
    }

    #[test]
    fn aliases_are_named_canonically() {
        let combo = parse("Command+Option+Control+Backspace").unwrap();
        assert_eq!(combo.names, vec!["cmd", "alt", "ctrl", "delete"]);
        assert_eq!(parse("meta+enter").unwrap().names, vec!["cmd", "return"]);
        assert_eq!(parse("super+esc").unwrap().names, vec!["cmd", "escape"]);
        assert_eq!(parse("opt+del").unwrap().names, vec!["alt", "forwarddelete"]);
    }

    #[test]
    fn a_plus_key_cannot_be_written() {
        assert!(parse("+").is_err());
        assert_eq!(key("shift+="), 24);
    }
}
