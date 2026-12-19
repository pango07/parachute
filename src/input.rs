use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::ValueEnum;

use crate::control::{ActionGuard, Control, Interruption};
use crate::geom::Point;
use crate::overlay::Overlay;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win::*;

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

    pub fn cursor() -> anyhow::Result<Point> {
        cursor_position()
    }

    /// Glides the real cursor to `to` with an ease-in-out curve, the overlay
    /// ring animating alongside it.
    pub fn move_to(&self, guard: &ActionGuard, to: Point, dragging: bool) -> ActionResult {
        let from = Self::cursor()?;
        let duration = self.speed.move_duration();
        self.overlay.cursor_to(to.x, to.y, duration);
        let steps = (duration.as_millis() / 8).max(1) as usize;
        for i in 1..=steps {
            guard.check()?;
            let t = i as f64 / steps as f64;
            let eased = t * t * (3.0 - 2.0 * t);
            let p = Point::new(from.x + (to.x - from.x) * eased, from.y + (to.y - from.y) * eased);
            move_pointer(p, dragging)?;
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(())
    }

    pub fn click(&self, guard: &ActionGuard, at: Point, button: Button, count: u8) -> ActionResult {
        self.move_to(guard, at, false)?;
        guard.check()?;
        self.overlay.pulse();
        for n in 1..=count.max(1) as i64 {
            for down in [true, false] {
                mouse_button(at, button, down, Some(n))?;
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        Ok(())
    }

    pub fn drag(&self, guard: &ActionGuard, from: Point, to: Point) -> ActionResult {
        self.move_to(guard, from, false)?;
        mouse_button(from, Button::Left, true, None)?;
        let moved = self.move_to(guard, to, true);
        mouse_button(to, Button::Left, false, None)?;
        moved
    }

    /// Scrolls one line per step, `dx`/`dy` positive meaning left/up.
    pub fn scroll(&self, guard: &ActionGuard, at: Point, dx: i32, dy: i32) -> ActionResult {
        self.move_to(guard, at, false)?;
        let steps = dx.abs().max(dy.abs()).max(1);
        for _ in 0..steps {
            guard.check()?;
            scroll_line(dx.signum(), dy.signum())?;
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
                type_utf16(&utf16)?;
                std::thread::sleep(pause);
            }
        }
        Ok(())
    }

    pub fn press(&self, guard: &ActionGuard, combo: &KeyCombo) -> ActionResult {
        guard.check()?;
        press_combo(combo)?;
        Ok(())
    }
}

/// A key combo by canonical names, modifiers first. Which names exist, and
/// which keys they press, is up to the platform.
#[derive(Debug, Clone)]
pub struct KeyCombo {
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
        let combo = Self { names };
        native(&combo)?;
        Ok(combo)
    }

    /// Whether the combo holds `name`, which must be a canonical name.
    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    /// The platform's codes for the modifiers, in the order written, and the key.
    fn resolve<M, K>(&self, modifier: fn(&str) -> Option<M>, key: fn(&str) -> Option<K>) -> anyhow::Result<(Vec<M>, K)> {
        let Some((last, mods)) = self.names.split_last() else {
            bail!("empty key combo");
        };
        let modifiers = mods
            .iter()
            .map(|m| modifier(m).with_context(|| format!("unknown modifier `{m}`")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let key = key(last).with_context(|| format!("unknown key `{last}`"))?;
        Ok((modifiers, key))
    }
}

/// The one name each aliased key goes by, so rules match every spelling.
fn canonical(name: &str) -> Option<&'static str> {
    platform_alias(name).or(match name {
        "control" => Some("ctrl"),
        "enter" => Some("return"),
        "esc" => Some("escape"),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_aliases_are_named_canonically() {
        assert_eq!(KeyCombo::parse("control+enter").unwrap().names, vec!["ctrl", "return"]);
        assert_eq!(KeyCombo::parse("shift+esc").unwrap().names, vec!["shift", "escape"]);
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
