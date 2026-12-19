use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use clap::ValueEnum;
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGKeyCode, CGMouseButton, EventField,
    ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;

use crate::control::{ActionGuard, Control, Interruption, SYNTHETIC_MARKER};
use crate::overlay::Overlay;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Speed {
    Deliberate,
    Balanced,
    Fast,
}

impl Speed {
    pub fn name(self) -> String {
        self.to_possible_value().expect("every speed has a name").get_name().to_string()
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::from_str(name, true).ok()
    }

    fn move_duration(self) -> Duration {
        Duration::from_millis(match self {
            Speed::Deliberate => 450,
            Speed::Balanced => 220,
            Speed::Fast => 90,
        })
    }

    /// Characters per synthesized key event, and the pause between events.
    fn typing(self) -> (usize, Duration) {
        match self {
            Speed::Deliberate => (1, Duration::from_millis(28)),
            Speed::Balanced => (4, Duration::from_millis(10)),
            Speed::Fast => (16, Duration::from_millis(2)),
        }
    }
}

#[derive(Debug)]
pub enum ActionError {
    Interrupted(Interruption),
    Failed(anyhow::Error),
}

impl From<Interruption> for ActionError {
    fn from(i: Interruption) -> Self {
        ActionError::Interrupted(i)
    }
}

impl From<anyhow::Error> for ActionError {
    fn from(e: anyhow::Error) -> Self {
        ActionError::Failed(e)
    }
}

pub type ActionResult = Result<(), ActionError>;

#[derive(Debug, Clone, Copy)]
pub enum Button {
    Left,
    Right,
}

#[derive(Clone)]
pub struct Executor {
    control: Arc<Control>,
    overlay: Overlay,
    speed: Speed,
}

impl Executor {
    pub fn new(control: Arc<Control>, overlay: Overlay, speed: Speed) -> Self {
        Self { control, overlay, speed }
    }

    pub fn control(&self) -> &Control {
        &self.control
    }

    fn source() -> anyhow::Result<CGEventSource> {
        CGEventSource::new(CGEventSourceStateID::HIDSystemState)
            .map_err(|_| anyhow!("could not create a CGEventSource"))
    }

    fn post(event: &CGEvent) {
        event.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, SYNTHETIC_MARKER);
        event.post(CGEventTapLocation::HID);
    }

    pub fn cursor() -> anyhow::Result<CGPoint> {
        let event = CGEvent::new(Self::source()?).map_err(|_| anyhow!("could not read the cursor"))?;
        Ok(event.location())
    }

    fn mouse(kind: CGEventType, at: CGPoint, button: CGMouseButton) -> anyhow::Result<CGEvent> {
        CGEvent::new_mouse_event(Self::source()?, kind, at, button)
            .map_err(|_| anyhow!("could not create a mouse event"))
    }

    /// Glides the real cursor to `to` with an ease-in-out curve, the overlay
    /// ring animating alongside it.
    pub fn move_to(&self, guard: &ActionGuard, to: CGPoint, dragging: bool) -> ActionResult {
        let from = Self::cursor()?;
        let duration = self.speed.move_duration();
        self.overlay.cursor_to(to.x, to.y, duration);
        let steps = (duration.as_millis() / 8).max(1) as usize;
        let kind = if dragging { CGEventType::LeftMouseDragged } else { CGEventType::MouseMoved };
        for i in 1..=steps {
            guard.check()?;
            let t = i as f64 / steps as f64;
            let eased = t * t * (3.0 - 2.0 * t);
            let p = CGPoint::new(from.x + (to.x - from.x) * eased, from.y + (to.y - from.y) * eased);
            Self::post(&Self::mouse(kind, p, CGMouseButton::Left)?);
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(())
    }

    pub fn click(&self, guard: &ActionGuard, at: CGPoint, button: Button, count: u8) -> ActionResult {
        self.move_to(guard, at, false)?;
        guard.check()?;
        let (down, up, cg_button) = match button {
            Button::Left => (CGEventType::LeftMouseDown, CGEventType::LeftMouseUp, CGMouseButton::Left),
            Button::Right => (CGEventType::RightMouseDown, CGEventType::RightMouseUp, CGMouseButton::Right),
        };
        self.overlay.pulse();
        for n in 1..=count.max(1) as i64 {
            for kind in [down, up] {
                let event = Self::mouse(kind, at, cg_button)?;
                event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, n);
                Self::post(&event);
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        Ok(())
    }

    pub fn drag(&self, guard: &ActionGuard, from: CGPoint, to: CGPoint) -> ActionResult {
        self.move_to(guard, from, false)?;
        Self::post(&Self::mouse(CGEventType::LeftMouseDown, from, CGMouseButton::Left)?);
        let moved = self.move_to(guard, to, true);
        Self::post(&Self::mouse(CGEventType::LeftMouseUp, to, CGMouseButton::Left)?);
        moved
    }

    pub fn scroll(&self, guard: &ActionGuard, at: CGPoint, dx: i32, dy: i32) -> ActionResult {
        self.move_to(guard, at, false)?;
        let steps = dx.abs().max(dy.abs()).max(1);
        for _ in 0..steps {
            guard.check()?;
            let event = CGEvent::new_scroll_event(
                Self::source()?,
                ScrollEventUnit::LINE,
                2,
                dy.signum(),
                dx.signum(),
                0,
            )
            .map_err(|_| anyhow!("could not create a scroll event"))?;
            Self::post(&event);
            std::thread::sleep(Duration::from_millis(16));
        }
        Ok(())
    }

    pub fn type_text(&self, guard: &ActionGuard, text: &str) -> ActionResult {
        let (chunk, pause) = self.speed.typing();
        let return_key = KeyCombo::parse("return")?;
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                self.press(guard, &return_key)?;
            }
            let chars: Vec<char> = line.chars().collect();
            for piece in chars.chunks(chunk) {
                guard.check()?;
                let utf16: Vec<u16> = piece.iter().collect::<String>().encode_utf16().collect();
                for down in [true, false] {
                    let event = CGEvent::new_keyboard_event(Self::source()?, 0, down)
                        .map_err(|_| anyhow!("could not create a key event"))?;
                    event.set_string_from_utf16_unchecked(&utf16);
                    Self::post(&event);
                }
                std::thread::sleep(pause);
            }
        }
        Ok(())
    }

    pub fn press(&self, guard: &ActionGuard, combo: &KeyCombo) -> ActionResult {
        guard.check()?;
        let mut flags = CGEventFlags::empty();
        for (code, flag) in &combo.modifiers {
            flags |= *flag;
            self.key(*code, true, flags)?;
        }
        self.key(combo.key, true, flags)?;
        self.key(combo.key, false, flags)?;
        for (code, flag) in combo.modifiers.iter().rev() {
            flags.remove(*flag);
            self.key(*code, false, flags)?;
        }
        Ok(())
    }

    fn key(&self, code: CGKeyCode, down: bool, flags: CGEventFlags) -> anyhow::Result<()> {
        let event = CGEvent::new_keyboard_event(Self::source()?, code, down)
            .map_err(|_| anyhow!("could not create a key event"))?;
        event.set_flags(flags);
        Self::post(&event);
        std::thread::sleep(Duration::from_millis(6));
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct KeyCombo {
    pub modifiers: Vec<(CGKeyCode, CGEventFlags)>,
    pub key: CGKeyCode,
    pub names: Vec<String>,
}

impl KeyCombo {
    /// Parses combos like `cmd+shift+t`, `return`, `ctrl+a`.
    pub fn parse(spec: &str) -> anyhow::Result<Self> {
        let names: Vec<String> = spec
            .split('+')
            .map(|p| p.trim().to_lowercase())
            .filter(|p| !p.is_empty())
            .map(|p| canonical(&p).map_or(p, str::to_string))
            .collect();
        let Some((last, mods)) = names.split_last() else {
            bail!("empty key combo");
        };
        let modifiers = mods
            .iter()
            .map(|m| modifier(m).with_context(|| format!("unknown modifier `{m}`")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let key = key_code(last).with_context(|| format!("unknown key `{last}`"))?;
        Ok(Self { modifiers, key, names })
    }

    /// Whether the combo holds `name`, which must be a canonical name.
    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }
}

/// The one name each aliased key goes by, so rules match every spelling.
fn canonical(name: &str) -> Option<&'static str> {
    Some(match name {
        "command" | "meta" | "super" => "cmd",
        "option" | "opt" => "alt",
        "control" => "ctrl",
        "enter" => "return",
        "backspace" => "delete",
        "esc" => "escape",
        "del" => "forwarddelete",
        _ => return None,
    })
}

fn modifier(name: &str) -> Option<(CGKeyCode, CGEventFlags)> {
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

    #[test]
    fn parses_combos() {
        let combo = KeyCombo::parse("Cmd+Shift+T").unwrap();
        assert_eq!(combo.key, 17);
        assert_eq!(combo.modifiers.len(), 2);
        assert!(combo.has("cmd"));
        assert_eq!(KeyCombo::parse("return").unwrap().key, 36);
        assert!(KeyCombo::parse("cmd+bogus").is_err());
        assert!(KeyCombo::parse("hyper+a").is_err());
    }

    fn key(spec: &str) -> CGKeyCode {
        KeyCombo::parse(spec).unwrap_or_else(|e| panic!("`{spec}`: {e:#}")).key
    }

    fn flags(spec: &str) -> Vec<CGEventFlags> {
        KeyCombo::parse(spec).unwrap().modifiers.into_iter().map(|(_, f)| f).collect()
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
            let combo = KeyCombo::parse(&format!("{alias}+a")).unwrap();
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
        let combo = KeyCombo::parse("Cmd+Shift+Delete").unwrap();
        assert_eq!(combo.names, vec!["cmd", "shift", "delete"]);
        assert!(combo.has("delete") && combo.has("shift"));
        assert!(!combo.has("Cmd") && !combo.has("return"));
    }

    #[test]
    fn aliases_are_named_canonically() {
        let combo = KeyCombo::parse("Command+Option+Control+Backspace").unwrap();
        assert_eq!(combo.names, vec!["cmd", "alt", "ctrl", "delete"]);
        assert_eq!(KeyCombo::parse("meta+enter").unwrap().names, vec!["cmd", "return"]);
        assert_eq!(KeyCombo::parse("super+esc").unwrap().names, vec!["cmd", "escape"]);
        assert_eq!(KeyCombo::parse("opt+del").unwrap().names, vec!["alt", "forwarddelete"]);
    }

    #[test]
    fn malformed_combos_are_refused() {
        for spec in ["", "   ", "+", "++", "cmd+", "cmd+shift", "a+b", "cmd+ab", "enterr", "f13", "cmd+bogus"] {
            assert!(KeyCombo::parse(spec).is_err(), "{spec:?}");
        }
        let e = KeyCombo::parse("cmd+bogus").unwrap_err().to_string();
        assert!(e.contains("`bogus`"), "{e}");
        let e = KeyCombo::parse("hyper+a").unwrap_err().to_string();
        assert!(e.contains("`hyper`"), "{e}");
    }

    #[test]
    fn a_plus_key_cannot_be_written() {
        assert!(KeyCombo::parse("+").is_err());
        assert_eq!(key("shift+="), 24);
    }

    #[test]
    fn speeds_round_trip_through_their_names() {
        for speed in [Speed::Deliberate, Speed::Balanced, Speed::Fast] {
            let name = speed.name();
            assert!(matches!((Speed::from_name(&name), speed), (Some(Speed::Deliberate), Speed::Deliberate) | (Some(Speed::Balanced), Speed::Balanced) | (Some(Speed::Fast), Speed::Fast)), "{name}");
        }
        assert_eq!(Speed::Balanced.name(), "balanced");
        assert!(matches!(Speed::from_name("FAST"), Some(Speed::Fast)));
        assert!(Speed::from_name("ludicrous").is_none());
    }

    #[test]
    fn faster_speeds_move_and_type_faster() {
        let speeds = [Speed::Deliberate, Speed::Balanced, Speed::Fast];
        for pair in speeds.windows(2) {
            let (slow, fast) = (pair[0], pair[1]);
            assert!(fast.move_duration() < slow.move_duration(), "{slow:?} vs {fast:?}");
            let ((slow_chunk, slow_pause), (fast_chunk, fast_pause)) = (slow.typing(), fast.typing());
            assert!(fast_chunk > slow_chunk && fast_pause < slow_pause, "{slow:?} vs {fast:?}");
        }
        assert_eq!(Speed::Deliberate.typing().0, 1);
    }
}
