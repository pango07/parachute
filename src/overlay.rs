//! A transparent, click-through window over the screen showing the agent's
//! cursor, a status pill and the agent's drawings. The window lives on the
//! main thread; `Overlay` is a cheap handle that dispatches there.
//!
//! Drawings belong to the window that was in front when they were drawn:
//! they hide while it is not, follow it when it moves, and stay until the
//! agent clears them or the user dismisses one with the × that appears when
//! the pointer is over it. Only that × ever takes a click.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::ax::{Rect, Window};
use crate::geom::Point;
use crate::svg::Seg;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;
#[cfg(any(windows, test))]
mod geometry;

const CURSOR_SIZE: f64 = 26.0;
const PILL_FONT: f64 = 15.0;
const PILL_HEIGHT: f64 = 32.0;

/// Whether any drawing is up, so the trackers can idle otherwise.
static DRAWN: AtomicBool = AtomicBool::new(false);
/// How often the pointer is checked against the drawings' × buttons.
const POINTER_POLL: Duration = Duration::from_millis(60);
/// How often the drawings' window is checked for moves and focus.
const WINDOW_POLL: Duration = Duration::from_millis(200);

fn spawn_trackers() {
    let every = |name: &str, interval: Duration, tick: fn()| {
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
            loop {
                std::thread::sleep(interval);
                if DRAWN.load(Ordering::Relaxed) {
                    tick();
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("couldn't start the {name} tracker: {e}");
        }
    };
    every("overlay-pointer", POINTER_POLL, || on_main(track_pointer));
    every("overlay-window", WINDOW_POLL, || {
        let window = crate::ax::focused_window();
        on_main(move |s| follow(s, window));
    });
}

#[derive(Clone)]
pub struct Overlay {
    _private: (),
}

/// What the agent's pointer is reported in. On macOS it stays the type the
/// video code already compares.
#[cfg(target_os = "macos")]
type PointerPoint = objc2_core_foundation::CGPoint;
#[cfg(not(target_os = "macos"))]
type PointerPoint = Point;

/// Where the agent's pointer is going, in global top-left coordinates, so
/// the video the model watches can show it: the overlay itself is kept out
/// of the capture.
struct Motion {
    from: PointerPoint,
    to: PointerPoint,
    started: Instant,
    duration: Duration,
}

static AGENT_POINTER: std::sync::Mutex<Option<Motion>> = std::sync::Mutex::new(None);

fn move_pointer(to: PointerPoint, duration: Duration) {
    let mut pointer = AGENT_POINTER.lock().unwrap();
    let from = pointer.as_ref().map_or(to, |m| m.at(Instant::now()));
    *pointer = Some(Motion { from, to, started: Instant::now(), duration });
}

impl Motion {
    fn at(&self, now: Instant) -> PointerPoint {
        let t = if self.duration.is_zero() { 1.0 } else { (now - self.started).as_secs_f64() / self.duration.as_secs_f64() };
        let t = t.clamp(0.0, 1.0);
        PointerPoint::new(self.from.x + (self.to.x - self.from.x) * t, self.from.y + (self.to.y - self.from.y) * t)
    }
}

/// The agent's pointer now, if it is showing, and its diameter in the same
/// units as its position.
pub fn agent_pointer() -> Option<(PointerPoint, f64)> {
    AGENT_POINTER.lock().unwrap().as_ref().map(|m| {
        let at = m.at(Instant::now());
        (at, pointer_diameter(at))
    })
}

/// The same window, wherever it is now: same app, title and size.
fn same_window(a: &Window, b: &Window) -> bool {
    a.pid == b.pid
        && a.title == b.title
        && (a.frame.width - b.frame.width).abs() < 2.0
        && (a.frame.height - b.frame.height).abs() < 2.0
}

/// Where the drawings go, given the window now in front.
#[derive(Debug, PartialEq)]
enum Placement {
    /// As they are: nothing to follow, or one of our own windows is in front.
    Keep,
    /// Shown, shifted with their window by this much from where they were drawn.
    Show(f64, f64),
    Hide,
}

fn placement(anchor: Option<&Window>, front: Option<&Window>) -> Placement {
    let Some(anchor) = anchor else { return Placement::Keep };
    if front.is_some_and(|f| f.pid == std::process::id() as i32) {
        return Placement::Keep;
    }
    match front.filter(|f| same_window(anchor, f)) {
        Some(f) => Placement::Show(f.frame.x - anchor.frame.x, f.frame.y - anchor.frame.y),
        None => Placement::Hide,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color(pub f64, pub f64, pub f64);

impl Color {
    pub const CANOPY: Color = Color(1.0, 0.761, 0.239);

    /// A name the model may use, or `#RRGGBB`.
    pub fn parse(s: &str) -> Option<Color> {
        let hex = |h: &str| u8::from_str_radix(h, 16).ok().map(|v| v as f64 / 255.0);
        Some(match s.to_lowercase().as_str() {
            "yellow" | "canopy" => Color::CANOPY,
            "blue" | "sky" => Color(0.431, 0.776, 1.0),
            "red" => Color(1.0, 0.341, 0.341),
            "green" => Color(0.298, 0.851, 0.502),
            "orange" => Color(1.0, 0.584, 0.2),
            "purple" => Color(0.725, 0.541, 1.0),
            "pink" => Color(1.0, 0.475, 0.776),
            "white" => Color(1.0, 1.0, 1.0),
            h if h.len() == 7 && h.starts_with('#') && h[1..].bytes().all(|b| b.is_ascii_hexdigit()) => {
                Color(hex(&h[1..3])?, hex(&h[3..5])?, hex(&h[5..7])?)
            }
            _ => return None,
        })
    }
}

/// What to draw, in global coordinates with a top-left origin.
#[derive(Clone, Debug)]
pub enum Mark {
    Box(Rect),
    Ellipse(Rect),
    /// From the tail to the tip.
    Arrow(Point, Point),
    Underline(Rect),
    /// A highlighter pen over this rectangle.
    Highlight(Rect),
    /// Freehand lines and pictures.
    Curve(Vec<Seg>),
    /// Handwriting, fitted inside the rectangle, or at `size` centered on it.
    Text { text: String, hand: Hand, rect: Rect, size: Option<f64> },
    /// Only the note, beside this rectangle.
    Note(Rect),
}

/// How fast the pen moves along a curve, in points a second.
const PEN_SPEED: f64 = 900.0;
const WRITE_PER_CHAR: f64 = 0.11;
const LONGEST_STROKE: f64 = 4.0;

impl Mark {
    /// How long it takes to draw, start to finish.
    pub fn duration(&self) -> Duration {
        let secs = match self {
            Mark::Curve(segs) => crate::svg::length(segs) / PEN_SPEED,
            Mark::Text { text, .. } => text.chars().count() as f64 * WRITE_PER_CHAR,
            Mark::Note(_) => 0.2,
            _ => DRAW_IN.as_secs_f64(),
        };
        Duration::from_secs_f64(secs.clamp(DRAW_IN.as_secs_f64(), LONGEST_STROKE))
    }
}

/// A handwriting style, each a font the system ships with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hand {
    Cursive,
    Script,
    Brush,
    Casual,
    Marker,
    Chalk,
    Print,
}

impl Hand {
    pub fn parse(s: &str) -> Option<Hand> {
        Some(match s.to_lowercase().as_str() {
            "cursive" => Hand::Cursive,
            "script" | "fancy" | "elegant" => Hand::Script,
            "brush" => Hand::Brush,
            "hand" | "handwriting" | "handwritten" | "casual" => Hand::Casual,
            "marker" => Hand::Marker,
            "chalk" => Hand::Chalk,
            "print" | "plain" => Hand::Print,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Drawing {
    pub mark: Mark,
    pub color: Color,
    pub note: Option<String>,
    /// Line width in points.
    pub width: f64,
    /// Filled in once its outline is drawn.
    pub filled: bool,
}

impl Drawing {
    pub fn new(mark: Mark, color: Color) -> Self {
        Drawing { mark, color, note: None, width: STROKE, filled: false }
    }
}

pub const STROKE: f64 = 4.0;
const NOTE_FONT: f64 = 15.0;
const NOTE_WIDTH: f64 = 300.0;
const NOTE_PAD: f64 = 12.0;
const CLOSE_SIZE: f64 = 22.0;
const DRAW_IN: Duration = Duration::from_millis(350);
const DEFAULT_TEXT_SIZE: f64 = 64.0;

/// Splits `text` into lines that fit `width` at `font`.
fn wrap(text: &str, font: f64, width: f64) -> Vec<String> {
    let per_line = ((width / (font * 0.55)) as usize).max(8);
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= per_line => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_are_named_or_hex() {
        assert_eq!(Color::parse("yellow"), Some(Color::CANOPY));
        assert_eq!(Color::parse("Canopy"), Some(Color::CANOPY));
        assert_eq!(Color::parse("BLUE"), Color::parse("sky"));
        for name in ["red", "green", "orange", "purple", "pink", "white"] {
            assert!(Color::parse(name).is_some(), "{name}");
        }
        assert_eq!(Color::parse("#FF0000"), Some(Color(1.0, 0.0, 0.0)));
        assert_eq!(Color::parse("#00ff80"), Some(Color(0.0, 1.0, 128.0 / 255.0)));
    }

    #[test]
    fn anything_else_is_not_a_color() {
        for word in ["", "black", "#fff", "#ff00000", "ff0000", "#gg0000", "#12345z", "#1é234", "#+f+f+f", "thick", "Export"] {
            assert_eq!(Color::parse(word), None, "{word}");
        }
    }

    #[test]
    fn hands_have_aliases_in_any_case() {
        assert_eq!(Hand::parse("Cursive"), Some(Hand::Cursive));
        for (word, hand) in [
            ("script", Hand::Script),
            ("fancy", Hand::Script),
            ("elegant", Hand::Script),
            ("brush", Hand::Brush),
            ("hand", Hand::Casual),
            ("handwriting", Hand::Casual),
            ("HANDWRITTEN", Hand::Casual),
            ("casual", Hand::Casual),
            ("marker", Hand::Marker),
            ("chalk", Hand::Chalk),
            ("print", Hand::Print),
            ("plain", Hand::Print),
        ] {
            assert_eq!(Hand::parse(word), Some(hand), "{word}");
        }
        assert_eq!(Hand::parse("comic"), None);
    }

    #[test]
    fn every_hand_has_its_own_font() {
        let hands = [Hand::Cursive, Hand::Script, Hand::Brush, Hand::Casual, Hand::Marker, Hand::Chalk, Hand::Print];
        let fonts: std::collections::HashSet<_> = hands.iter().map(|h| h.font()).collect();
        assert_eq!(fonts.len(), hands.len());
    }

    fn rect() -> Rect {
        Rect { x: 0.0, y: 0.0, width: 100.0, height: 40.0 }
    }

    #[test]
    fn shapes_draw_in_a_fixed_time() {
        for mark in [Mark::Box(rect()), Mark::Ellipse(rect()), Mark::Underline(rect()), Mark::Highlight(rect())] {
            assert_eq!(mark.duration(), DRAW_IN, "{mark:?}");
        }
        assert_eq!(Mark::Arrow(Point::new(0.0, 0.0), Point::new(500.0, 500.0)).duration(), DRAW_IN);
        // A note is quicker in principle, but nothing draws faster than DRAW_IN.
        assert_eq!(Mark::Note(rect()).duration(), DRAW_IN);
    }

    #[test]
    fn writing_takes_longer_the_more_there_is_up_to_a_limit() {
        let text = |t: &str| Mark::Text { text: t.into(), hand: Hand::Cursive, rect: rect(), size: None };
        assert_eq!(text("Hi").duration(), DRAW_IN);
        assert_eq!(text("Sam Rivera").duration(), Duration::from_secs_f64(1.1));
        assert_eq!(text(&"x".repeat(200)).duration(), Duration::from_secs_f64(LONGEST_STROKE));
    }

    #[test]
    fn curves_draw_at_pen_speed_up_to_a_limit() {
        let line = |len: f64| Mark::Curve(vec![crate::svg::Seg::Move((0.0, 0.0)), crate::svg::Seg::Line((len, 0.0))]);
        assert_eq!(line(1800.0).duration(), Duration::from_secs(2));
        assert_eq!(line(10.0).duration(), DRAW_IN);
        assert_eq!(line(100_000.0).duration(), Duration::from_secs_f64(LONGEST_STROKE));
        assert_eq!(Mark::Curve(vec![]).duration(), DRAW_IN);
    }

    #[test]
    fn a_drawing_starts_with_the_usual_stroke_unfilled_and_without_a_note() {
        let d = Drawing::new(Mark::Box(rect()), Color::CANOPY);
        assert_eq!((d.width, d.filled, d.note), (STROKE, false, None));
    }

    #[test]
    fn notes_wrap_at_word_boundaries() {
        // 300 points of 15-point text fits 36 characters a line.
        let text = "Click Export, then choose PDF from the list that appears below the menu";
        let lines = wrap(text, NOTE_FONT, NOTE_WIDTH);
        assert_eq!(lines, ["Click Export, then choose PDF from", "the list that appears below the menu"]);
        assert!(lines.iter().all(|l| l.chars().count() <= 36));
    }

    #[test]
    fn wrapping_keeps_long_words_whole_and_drops_extra_space() {
        assert_eq!(wrap("  a   b \n c ", 15.0, 300.0), ["a b c"]);
        assert_eq!(wrap("", 15.0, 300.0), Vec::<String>::new());
        let long = "x".repeat(50);
        assert_eq!(wrap(&format!("go {long} now"), 15.0, 300.0), ["go".to_string(), long, "now".to_string()]);
        // However narrow, a line holds at least eight characters.
        assert_eq!(wrap("abc defg hij", 15.0, 1.0), ["abc defg", "hij"]);
    }

    fn window(pid: i32, title: &str, x: f64, w: f64) -> Window {
        Window { pid, title: title.into(), frame: Rect { x, y: 0.0, width: w, height: 600.0 } }
    }

    #[test]
    fn a_window_is_the_same_wherever_it_moves_but_not_if_resized() {
        let a = window(1, "Doc", 0.0, 800.0);
        assert!(same_window(&a, &window(1, "Doc", 400.0, 801.5)));
        assert!(!same_window(&a, &window(1, "Doc", 0.0, 802.0)));
        assert!(!same_window(&a, &window(1, "Other", 0.0, 800.0)));
        assert!(!same_window(&a, &window(2, "Doc", 0.0, 800.0)));
    }

    #[test]
    fn drawings_follow_their_window_and_hide_behind_others() {
        let anchor = window(1, "Doc", 100.0, 800.0);
        let moved = Window { frame: Rect { x: 150.0, y: 30.0, ..anchor.frame }, ..anchor.clone() };
        assert_eq!(placement(Some(&anchor), Some(&moved)), Placement::Show(50.0, 30.0));
        assert_eq!(placement(Some(&anchor), Some(&window(2, "Mail", 100.0, 800.0))), Placement::Hide);
        assert_eq!(placement(Some(&anchor), None), Placement::Hide);
        assert_eq!(placement(None, Some(&moved)), Placement::Keep);
        let ours = window(std::process::id() as i32, "Parachute", 0.0, 300.0);
        assert_eq!(placement(Some(&anchor), Some(&ours)), Placement::Keep);
    }

    #[test]
    fn the_pointer_glides_from_where_it_was_and_stops_at_its_target() {
        let start = Instant::now();
        let m = Motion { from: PointerPoint::new(0.0, 0.0), to: PointerPoint::new(100.0, 50.0), started: start, duration: Duration::from_millis(200) };
        let at = m.at(start + Duration::from_millis(100));
        assert_eq!((at.x, at.y), (50.0, 25.0));
        let at = m.at(start + Duration::from_secs(5));
        assert_eq!((at.x, at.y), (100.0, 50.0));
        let at = m.at(start);
        assert_eq!((at.x, at.y), (0.0, 0.0));
        let jump = Motion { duration: Duration::ZERO, ..m };
        let at = jump.at(start);
        assert_eq!((at.x, at.y), (100.0, 50.0));
    }

    #[test]
    fn the_agents_pointer_is_reported_for_the_video() {
        // The only test that touches the shared pointer.
        move_pointer(PointerPoint::new(10.0, 20.0), Duration::ZERO);
        let (at, size) = agent_pointer().unwrap();
        assert_eq!((at.x, at.y, size), (10.0, 20.0, pointer_diameter(at)));
        assert!(size >= CURSOR_SIZE);
        // A new move starts from where the last one got to.
        move_pointer(PointerPoint::new(500.0, 500.0), Duration::from_secs(3600));
        let (at, _) = agent_pointer().unwrap();
        assert!((at.x - 10.0).abs() < 1.0 && (at.y - 20.0).abs() < 1.0, "{at:?}");
    }
}
