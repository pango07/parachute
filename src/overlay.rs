//! A transparent, click-through window over the primary display showing the
//! agent's cursor, a status pill and the agent's drawings. AppKit objects
//! live only on the main thread; `Overlay` is a cheap handle that dispatches
//! there.
//!
//! Drawings belong to the window that was in front when they were drawn:
//! they hide while it is not, follow it when it moves, and stay until the
//! agent clears them or the user dismisses one with the × that appears when
//! the pointer is over it. Only that × ever takes a click.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEvent, NSPanel, NSResponder,
    NSScreen, NSScreenSaverWindowLevel, NSView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGMutablePath, CGPath};
use objc2_foundation::{NSNumber, NSString};
use objc2_quartz_core::{
    CABasicAnimation, CACurrentMediaTime, CAKeyframeAnimation, CALayer, CAMediaTiming, CAShapeLayer, CATextLayer,
    CATransaction, kCAAlignmentCenter, kCAAlignmentLeft, kCAAnimationPaced, kCAFillModeBackwards, kCALineCapRound,
    kCALineJoinRound,
};

use crate::ax::{Rect, Window};
use crate::svg::Seg;

/// A point in global display points, top-left origin, as the rest of the
/// app measures them.
type Point = core_graphics::geometry::CGPoint;

const CURSOR_SIZE: f64 = 26.0;
const PILL_FONT: f64 = 15.0;
const PILL_HEIGHT: f64 = 32.0;

fn text_layer(font: f64, scale: f64, color: Retained<objc2_core_graphics::CGColor>) -> Retained<CATextLayer> {
    let text = CATextLayer::new();
    text.setFontSize(font);
    text.setContentsScale(scale);
    text.setForegroundColor(Some(&color));
    text.setAlignmentMode(unsafe { kCAAlignmentCenter });
    text
}

fn set_text(layer: &CATextLayer, text: &str) {
    unsafe { layer.setString(Some(&NSString::from_str(text))) };
}

/// Rough width of a single line of system-font text.
fn text_width(text: &str, font: f64) -> f64 {
    text.chars().count() as f64 * font * 0.58
}

/// Lays `text` out vertically centered inside a box of `size`.
fn center_text(text: &CATextLayer, font: f64, size: CGSize) {
    let line = font * 1.25;
    text.setFrame(CGRect::new(CGPoint::new(0.0, (size.height - line) / 2.0), CGSize::new(size.width, line)));
}

struct State {
    window: Retained<NSPanel>,
    cursor: Retained<CALayer>,
    pill: Retained<CALayer>,
    pill_text: Retained<CATextLayer>,
    /// Holds the drawings; moved and hidden with the window they belong to.
    board: Retained<CALayer>,
    drawings: Vec<Shown>,
    anchor: Option<Window>,
    /// The drawing whose × is under the pointer.
    hovered: Option<usize>,
    /// Where status goes instead of the pill, when something else shows it.
    status_sink: Option<Box<dyn Fn(Option<String>)>>,
    width: f64,
    height: f64,
    scale: f64,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn rgba(r: f64, g: f64, b: f64, a: f64) -> Retained<objc2_core_graphics::CGColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a).CGColor()
}

/// The brand's canopy yellow, #FFC23D: everything the agent does on screen.
fn canopy(alpha: f64) -> Retained<objc2_core_graphics::CGColor> {
    rgba(1.0, 0.761, 0.239, alpha)
}

/// The brand's navy, #1D2130.
fn navy(alpha: f64) -> Retained<objc2_core_graphics::CGColor> {
    rgba(0.114, 0.129, 0.188, alpha)
}

define_class!(
    /// Takes the click on a drawing's ×; the window lets every other click
    /// through.
    #[unsafe(super(NSView, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ParachuteOverlayView"]
    struct OverlayView;

    impl OverlayView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            with_state(dismiss_hovered);
        }
    }
);

/// Whether any drawing is up, so the trackers can idle otherwise.
static DRAWN: AtomicBool = AtomicBool::new(false);
/// How often the pointer is checked against the drawings' × buttons.
const POINTER_POLL: Duration = Duration::from_millis(60);
/// How often the drawings' window is checked for moves and focus.
const WINDOW_POLL: Duration = Duration::from_millis(200);

/// Creates the overlay window. Must run on the main thread before `NSApp.run()`.
pub fn install(mtm: MainThreadMarker) -> Overlay {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let screens = NSScreen::screens(mtm);
    let screen = screens.firstObject().expect("a display");
    let frame = screen.frame();
    let scale = screen.backingScaleFactor();

    // A non-activating panel, so dismissing a drawing leaves the user's app
    // in front.
    let window = {
        NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setIgnoresMouseEvents(true);
    window.setHasShadow(false);
    window.setLevel(NSScreenSaverWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    let view: Retained<OverlayView> = unsafe { msg_send![OverlayView::alloc(mtm), initWithFrame: frame] };
    view.setWantsLayer(true);
    window.setContentView(Some(&view));
    let root = view.layer().expect("layer-backed view");

    let board = CALayer::new();
    board.setFrame(CGRect::new(CGPoint::ZERO, frame.size));
    root.addSublayer(&board);

    let cursor = CALayer::new();
    cursor.setBounds(CGRect::new(CGPoint::ZERO, CGSize::new(CURSOR_SIZE, CURSOR_SIZE)));
    cursor.setCornerRadius(CURSOR_SIZE / 2.0);
    cursor.setBorderWidth(3.0);
    cursor.setBorderColor(Some(&canopy(1.0)));
    cursor.setBackgroundColor(Some(&navy(0.35)));
    cursor.setHidden(true);
    root.addSublayer(&cursor);

    let pill = CALayer::new();
    pill.setBackgroundColor(Some(&navy(0.88)));
    pill.setCornerRadius(PILL_HEIGHT / 2.0);
    pill.setHidden(true);
    let pill_text = text_layer(PILL_FONT, scale, canopy(1.0));
    pill.addSublayer(&pill_text);
    root.addSublayer(&pill);

    window.orderFrontRegardless();

    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            window,
            cursor,
            pill,
            pill_text,
            board,
            drawings: Vec::new(),
            anchor: None,
            hovered: None,
            status_sink: None,
            width: frame.size.width,
            height: frame.size.height,
            scale,
        })
    });
    spawn_trackers();
    Overlay { _private: () }
}

fn spawn_trackers() {
    let every = |name: &str, interval: Duration, tick: fn()| {
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                loop {
                    std::thread::sleep(interval);
                    if DRAWN.load(Ordering::Relaxed) {
                        tick();
                    }
                }
            })
            .expect("spawn an overlay tracker");
    };
    every("overlay-pointer", POINTER_POLL, || DispatchQueue::main().exec_async(|| with_state(track_pointer)));
    every("overlay-window", WINDOW_POLL, || {
        let window = crate::ax::focused_window();
        DispatchQueue::main().exec_async(move || with_state(|s| follow(s, window)));
    });
}

pub fn run_app(mtm: MainThreadMarker) -> ! {
    NSApplication::sharedApplication(mtm).run();
    std::process::exit(0)
}

#[derive(Clone)]
pub struct Overlay {
    _private: (),
}

/// Where the agent's pointer is going, in global top-left points, so the
/// video the model watches can show it: the overlay itself is kept out of
/// the capture.
struct Motion {
    from: CGPoint,
    to: CGPoint,
    started: Instant,
    duration: Duration,
}

static AGENT_POINTER: std::sync::Mutex<Option<Motion>> = std::sync::Mutex::new(None);

fn move_pointer(to: CGPoint, duration: Duration) {
    let mut pointer = AGENT_POINTER.lock().unwrap();
    let from = pointer.as_ref().map_or(to, |m| m.at(Instant::now()));
    *pointer = Some(Motion { from, to, started: Instant::now(), duration });
}

impl Motion {
    fn at(&self, now: Instant) -> CGPoint {
        let t = if self.duration.is_zero() { 1.0 } else { (now - self.started).as_secs_f64() / self.duration.as_secs_f64() };
        let t = t.clamp(0.0, 1.0);
        CGPoint::new(self.from.x + (self.to.x - self.from.x) * t, self.from.y + (self.to.y - self.from.y) * t)
    }
}

/// The agent's pointer now, if it is showing, and its diameter in points.
pub fn agent_pointer() -> Option<(CGPoint, f64)> {
    AGENT_POINTER.lock().unwrap().as_ref().map(|m| (m.at(Instant::now()), CURSOR_SIZE))
}

fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            f(state);
        }
    })
}

fn on_main(f: impl FnOnce(&mut State) + Send + 'static) {
    DispatchQueue::main().exec_async(move || with_state(f));
}

fn animated(duration: Duration, f: impl FnOnce()) {
    CATransaction::begin();
    if duration.is_zero() {
        CATransaction::setDisableActions(true);
    } else {
        CATransaction::setAnimationDuration(duration.as_secs_f64());
    }
    f();
    CATransaction::commit();
}

impl Overlay {
    /// `x`, `y` are global display points with a top-left origin.
    pub fn cursor_to(&self, x: f64, y: f64, duration: Duration) {
        move_pointer(CGPoint::new(x, y), duration);
        on_main(move |s| {
            let p = CGPoint::new(x, s.height - y);
            if s.cursor.isHidden() {
                animated(Duration::ZERO, || {
                    s.cursor.setPosition(p);
                    s.cursor.setHidden(false);
                });
            } else {
                animated(duration, || s.cursor.setPosition(p));
            }
        });
    }

    pub fn pulse(&self) {
        let size = |d: f64| CGRect::new(CGPoint::ZERO, CGSize::new(d, d));
        on_main(move |s| animated(Duration::from_millis(80), || s.cursor.setBounds(size(CURSOR_SIZE * 0.6))));
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            on_main(move |s| animated(Duration::from_millis(120), || s.cursor.setBounds(size(CURSOR_SIZE))));
        });
    }

    pub fn hide_cursor(&self) {
        *AGENT_POINTER.lock().unwrap() = None;
        on_main(|s| s.cursor.setHidden(true));
    }

    /// Sends status to `sink` from now on, rather than showing the pill.
    pub fn route_status(&self, sink: impl Fn(Option<String>) + Send + 'static) {
        on_main(move |s| {
            s.pill.setHidden(true);
            s.status_sink = Some(Box::new(sink));
        });
    }

    pub fn status(&self, text: Option<String>) {
        on_main(move |s| {
            if let Some(sink) = &s.status_sink {
                return sink(text);
            }
            let Some(text) = text else {
                s.pill.setHidden(true);
                return;
            };
            let size = CGSize::new((text_width(&text, PILL_FONT) + 36.0).min(s.width - 40.0), PILL_HEIGHT);
            animated(Duration::ZERO, || {
                s.pill.setFrame(CGRect::new(
                    CGPoint::new((s.width - size.width) / 2.0, s.height - size.height - 44.0),
                    size,
                ));
                center_text(&s.pill_text, PILL_FONT, size);
                set_text(&s.pill_text, &text);
                s.pill.setHidden(false);
            });
        });
    }

    /// Draws on the screen over `anchor`, the window in front, in global
    /// points with a top-left origin. Drawings over another window are
    /// cleared first: they were about something no longer in front.
    pub fn draw(&self, drawing: Drawing, anchor: Option<Window>) {
        on_main(move |s| {
            if s.anchor.as_ref().is_some_and(|a| !anchor.as_ref().is_some_and(|b| same_window(a, b))) {
                clear(s);
            }
            if s.drawings.is_empty() {
                s.anchor = anchor;
                s.board.setHidden(false);
                animated(Duration::ZERO, || s.board.setPosition(CGPoint::new(s.width / 2.0, s.height / 2.0)));
            }
            let (shown, pen) = render(s, &drawing);
            s.board.addSublayer(&shown.layer);
            if let Some(pen) = pen {
                trace(s, &pen, drawing.mark.duration().as_secs_f64());
            }
            s.drawings.push(shown);
            DRAWN.store(true, Ordering::Relaxed);
        });
    }

    pub fn clear_drawings(&self) {
        on_main(clear);
    }
}

fn clear(s: &mut State) {
    for d in s.drawings.drain(..) {
        d.layer.removeFromSuperlayer();
    }
    s.anchor = None;
    s.hovered = None;
    s.window.setIgnoresMouseEvents(true);
    DRAWN.store(false, Ordering::Relaxed);
}

/// The same window, wherever it is now: same app, title and size.
fn same_window(a: &Window, b: &Window) -> bool {
    a.pid == b.pid
        && a.title == b.title
        && (a.frame.width - b.frame.width).abs() < 2.0
        && (a.frame.height - b.frame.height).abs() < 2.0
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

    fn cg(self, alpha: f64) -> Retained<objc2_core_graphics::CGColor> {
        rgba(self.0, self.1, self.2, alpha)
    }
}

/// What to draw, in global points with a top-left origin.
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
    /// Handwriting, fitted inside the rectangle, or at `size` points centered
    /// on it.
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

/// A handwriting style, each a font macOS ships with.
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

    fn font(self) -> &'static str {
        match self {
            Hand::Cursive => "SnellRoundhand-Bold",
            Hand::Script => "SavoyeLetPlain",
            Hand::Brush => "BrushScriptMT",
            Hand::Casual => "BradleyHandITCTT-Bold",
            Hand::Marker => "MarkerFelt-Wide",
            Hand::Chalk => "Chalkduster",
            Hand::Print => "AvenirNext-DemiBold",
        }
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

struct Shown {
    layer: Retained<CALayer>,
    close: Retained<CALayer>,
    /// Everything drawn, in board coordinates (bottom-left origin).
    bounds: CGRect,
}

pub const STROKE: f64 = 4.0;
const NOTE_FONT: f64 = 15.0;
const NOTE_WIDTH: f64 = 300.0;
const NOTE_PAD: f64 = 12.0;
const CLOSE_SIZE: f64 = 22.0;
const DRAW_IN: Duration = Duration::from_millis(350);
const DEFAULT_TEXT_SIZE: f64 = 64.0;

fn number(v: f64) -> Retained<NSNumber> {
    NSNumber::numberWithDouble(v)
}

/// Animates `key` of `layer` from 0 to 1 over `duration`, after `delay`.
fn grow(layer: &CALayer, key: &str, duration: f64, delay: f64) {
    let animation = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str(key)));
    unsafe {
        animation.setFromValue(Some(&number(0.0)));
        animation.setToValue(Some(&number(1.0)));
    }
    animation.setDuration(duration);
    if delay > 0.0 {
        animation.setBeginTime(CACurrentMediaTime() + delay);
        animation.setFillMode(unsafe { kCAFillModeBackwards });
    }
    layer.addAnimation_forKey(&animation, Some(&NSString::from_str(key)));
}

fn shadowed(layer: &CALayer) {
    layer.setShadowColor(Some(&navy(1.0)));
    layer.setShadowOpacity(0.35);
    layer.setShadowRadius(3.0);
    layer.setShadowOffset(CGSize::new(0.0, -1.0));
}

/// Handwriting: the text in a script font, revealed from left to right as
/// if written. Returns the layer and the line the pen follows.
fn handwriting(s: &State, text: &str, hand: Hand, target: CGRect, size: Option<f64>, color: Color, duration: f64) -> (Retained<CATextLayer>, objc2_core_foundation::CFRetained<CGMutablePath>) {
    let layer = text_layer(DEFAULT_TEXT_SIZE, s.scale, color.cg(1.0));
    let font = objc2_core_foundation::CFString::from_str(hand.font());
    unsafe { layer.setFont(Some(&font)) };
    layer.setAlignmentMode(unsafe { kCAAlignmentLeft });
    set_text(&layer, text);
    let natural = layer.preferredFrameSize();
    let font_size = match size {
        Some(size) => size,
        None => DEFAULT_TEXT_SIZE * (target.size.width / natural.width.max(1.0)).min(target.size.height / natural.height.max(1.0)),
    }
    .clamp(12.0, 600.0);
    let scale = font_size / DEFAULT_TEXT_SIZE;
    layer.setFontSize(font_size);
    // Script capitals reach beyond the measured box; leave them room.
    let pad = font_size * 0.3;
    let (w, h) = (natural.width * scale + 2.0 * pad, natural.height * scale);
    let center = CGPoint::new(target.origin.x + target.size.width / 2.0, target.origin.y + target.size.height / 2.0);
    let frame = CGRect::new(CGPoint::new(center.x - w / 2.0, center.y - h / 2.0), CGSize::new(w, h));
    layer.setFrame(frame);
    layer.setContentsRect(CGRect::new(CGPoint::ZERO, CGSize::new(1.0, 1.0)));
    shadowed(&layer);

    let reveal = CAShapeLayer::new();
    reveal.setFrame(CGRect::new(CGPoint::ZERO, frame.size));
    let line = CGMutablePath::new();
    unsafe {
        CGMutablePath::move_to_point(Some(&line), std::ptr::null(), 0.0, h / 2.0);
        CGMutablePath::add_line_to_point(Some(&line), std::ptr::null(), w, h / 2.0);
    }
    reveal.setPath(Some(&line));
    reveal.setLineWidth(h * 2.0);
    reveal.setStrokeColor(Some(&rgba(0.0, 0.0, 0.0, 1.0)));
    reveal.setFillColor(None);
    grow(&reveal, "strokeEnd", duration, 0.0);
    unsafe { layer.setMask(Some(&reveal)) };

    // The pen rides along the middle of the line, in board coordinates.
    let pen = CGMutablePath::new();
    unsafe {
        CGMutablePath::move_to_point(Some(&pen), std::ptr::null(), frame.origin.x + pad, center.y);
        CGMutablePath::add_line_to_point(Some(&pen), std::ptr::null(), frame.origin.x + w - pad, center.y);
    }
    (layer, pen)
}

/// Lays out a drawing. Returns what to show and the path the pen follows
/// while it is drawn, if it is drawn with one.
fn render(s: &State, d: &Drawing) -> (Shown, Option<objc2_core_foundation::CFRetained<CGMutablePath>>) {
    let h = s.height;
    let flip = |p: Point| CGPoint::new(p.x, h - p.y);
    let flip_rect = |r: Rect| CGRect::new(CGPoint::new(r.x, h - r.y - r.height), CGSize::new(r.width, r.height));
    let inflate = |r: CGRect, by: f64| CGRect::new(CGPoint::new(r.origin.x - by, r.origin.y - by), CGSize::new(r.size.width + 2.0 * by, r.size.height + 2.0 * by));
    let duration = d.mark.duration().as_secs_f64();

    let path = CGMutablePath::new();
    let p = Some(&*path);
    let null = std::ptr::null();
    let mut tint = 0.0;
    let mut stroke = true;
    let mut traced = true;
    let layer = CALayer::new();
    layer.setFrame(CGRect::new(CGPoint::ZERO, CGSize::new(s.width, s.height)));
    let mut pen = None;
    // Where a note goes: beside the target, or at an arrow's tail.
    let (target, tail) = unsafe {
        match &d.mark {
            Mark::Box(r) => {
                let r = inflate(flip_rect(*r), 6.0);
                CGMutablePath::add_rounded_rect(p, null, r, 10.0_f64.min(r.size.height / 2.0), 10.0_f64.min(r.size.height / 2.0));
                tint = 0.12;
                (r, None)
            }
            Mark::Ellipse(r) => {
                let r = flip_rect(*r);
                let (w, h) = ((r.size.width * 1.25 + 24.0).max(44.0), (r.size.height * 1.35 + 24.0).max(44.0));
                let e = CGRect::new(CGPoint::new(r.origin.x + r.size.width / 2.0 - w / 2.0, r.origin.y + r.size.height / 2.0 - h / 2.0), CGSize::new(w, h));
                CGMutablePath::add_ellipse_in_rect(p, null, e);
                (e, None)
            }
            Mark::Underline(r) => {
                let r = flip_rect(*r);
                let y = r.origin.y - 4.0;
                CGMutablePath::move_to_point(p, null, r.origin.x, y);
                CGMutablePath::add_line_to_point(p, null, r.origin.x + r.size.width, y);
                (r, None)
            }
            Mark::Highlight(r) => {
                // A broad, translucent stroke through the middle, like a marker.
                let r = inflate(flip_rect(*r), 2.0);
                let y = r.origin.y + r.size.height / 2.0;
                CGMutablePath::move_to_point(p, null, r.origin.x, y);
                CGMutablePath::add_line_to_point(p, null, r.origin.x + r.size.width, y);
                (r, None)
            }
            Mark::Arrow(from, to) => {
                let (a, b) = (flip(*from), flip(*to));
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                // A slight bow reads as drawn by hand.
                let control = CGPoint::new((a.x + b.x) / 2.0 - dy * 0.15, (a.y + b.y) / 2.0 + dx * 0.15);
                CGMutablePath::move_to_point(p, null, a.x, a.y);
                CGMutablePath::add_quad_curve_to_point(p, null, control.x, control.y, b.x, b.y);
                let angle = (b.y - control.y).atan2(b.x - control.x);
                for side in [-1.0, 1.0] {
                    let wing = angle + std::f64::consts::PI - side * 0.5;
                    CGMutablePath::move_to_point(p, null, b.x, b.y);
                    CGMutablePath::add_line_to_point(p, null, b.x + 18.0 * wing.cos(), b.y + 18.0 * wing.sin());
                }
                traced = false;
                let bounds = CGRect::new(CGPoint::new(a.x.min(b.x), a.y.min(b.y)), CGSize::new(dx.abs().max(1.0), dy.abs().max(1.0)));
                let len = dx.hypot(dy).max(1.0);
                (bounds, Some((a, CGPoint::new(-dx / len, -dy / len))))
            }
            Mark::Curve(segs) => {
                let pt = |q: crate::svg::P| flip(Point::new(q.0, q.1));
                for seg in segs {
                    match *seg {
                        Seg::Move(q) => CGMutablePath::move_to_point(p, null, pt(q).x, pt(q).y),
                        Seg::Line(q) => CGMutablePath::add_line_to_point(p, null, pt(q).x, pt(q).y),
                        Seg::Cubic(a, b, c) => {
                            let (a, b, c) = (pt(a), pt(b), pt(c));
                            CGMutablePath::add_curve_to_point(p, null, a.x, a.y, b.x, b.y, c.x, c.y)
                        }
                        Seg::Close => CGMutablePath::close_subpath(p),
                    }
                }
                (CGPath::bounding_box(Some(&path)), None)
            }
            Mark::Text { text, hand, rect, size } => {
                let (words, line) = handwriting(s, text, *hand, flip_rect(*rect), *size, d.color, duration);
                let frame = words.frame();
                layer.addSublayer(&words);
                pen = Some(line);
                stroke = false;
                (frame, None)
            }
            Mark::Note(r) => {
                stroke = false;
                (flip_rect(*r), None)
            }
        }
    };

    let mut bounds = match d.mark {
        Mark::Note(_) => None,
        Mark::Text { .. } => Some(target),
        _ => Some(inflate(CGPath::bounding_box(Some(&path)), d.width)),
    };
    if stroke {
        let highlight = matches!(d.mark, Mark::Highlight(_));
        let shape = CAShapeLayer::new();
        shape.setFrame(layer.frame());
        shape.setPath(Some(&path));
        shape.setStrokeColor(Some(&d.color.cg(if highlight { 0.38 } else { 1.0 })));
        shape.setFillColor(Some(&d.color.cg(tint)));
        shape.setLineWidth(if highlight { target.size.height } else { d.width });
        shape.setLineCap(unsafe { if highlight { objc2_quartz_core::kCALineCapButt } else { kCALineCapRound } });
        shape.setLineJoin(unsafe { kCALineJoinRound });
        if !highlight {
            shadowed(&shape);
        }
        grow(&shape, "strokeEnd", duration, 0.0);
        if d.filled {
            let fill = CAShapeLayer::new();
            fill.setFrame(layer.frame());
            fill.setPath(Some(&path));
            fill.setFillColor(Some(&d.color.cg(0.9)));
            grow(&fill, "opacity", 0.25, duration);
            layer.addSublayer(&fill);
        }
        layer.addSublayer(&shape);
        if traced {
            pen = Some(CGMutablePath::new());
            unsafe { CGMutablePath::add_path(pen.as_deref(), null, Some(&path)) };
        }
    }
    if let Some(text) = d.note.as_deref().filter(|t| !t.trim().is_empty()) {
        let note = note(s, text.trim(), d.color, target, tail);
        bounds = Some(bounds.map_or(note.frame(), |b| union(b, note.frame())));
        layer.addSublayer(&note);
    }
    let bounds = bounds.unwrap_or(target);

    let close = close_button(s.scale);
    close.setPosition(CGPoint::new(bounds.origin.x, bounds.origin.y + bounds.size.height));
    close.setHidden(true);
    layer.addSublayer(&close);
    (Shown { layer, close, bounds }, pen)
}

/// Moves the agent's pointer along `pen` over `duration`, as if it drew.
/// `pen` is in board coordinates; the board may be shifted with its window.
fn trace(s: &State, pen: &CGPath, duration: f64) {
    let offset = s.board.position();
    let (dx, dy) = (offset.x - s.width / 2.0, offset.y - s.height / 2.0);
    let shifted = CGMutablePath::new();
    let shift = objc2_core_foundation::CGAffineTransform { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: dx, ty: dy };
    unsafe { CGMutablePath::add_path(Some(&shifted), &shift, Some(pen)) };
    let end = CGPath::current_point(Some(&shifted));
    let along = CAKeyframeAnimation::animationWithKeyPath(Some(&NSString::from_str("position")));
    along.setPath(Some(&shifted));
    along.setCalculationMode(unsafe { kCAAnimationPaced });
    along.setDuration(duration);
    animated(Duration::ZERO, || {
        s.cursor.setHidden(false);
        s.cursor.setPosition(end);
    });
    s.cursor.addAnimation_forKey(&along, Some(&NSString::from_str("trace")));
    move_pointer(CGPoint::new(end.x, s.height - end.y), Duration::from_secs_f64(duration));
}

fn union(a: CGRect, b: CGRect) -> CGRect {
    let (x0, y0) = (a.origin.x.min(b.origin.x), a.origin.y.min(b.origin.y));
    let x1 = (a.origin.x + a.size.width).max(b.origin.x + b.size.width);
    let y1 = (a.origin.y + a.size.height).max(b.origin.y + b.size.height);
    CGRect::new(CGPoint::new(x0, y0), CGSize::new(x1 - x0, y1 - y0))
}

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

/// A note on a dark platter: below its target if there is room, otherwise
/// above; at an arrow's tail, just beyond it, the way the arrow points away.
fn note(s: &State, text: &str, color: Color, target: CGRect, tail: Option<(CGPoint, CGPoint)>) -> Retained<CALayer> {
    let lines = wrap(text, NOTE_FONT, NOTE_WIDTH);
    let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let line_height = NOTE_FONT * 1.3;
    let size = CGSize::new(
        (text_width(&"x".repeat(longest), NOTE_FONT) + 2.0 * NOTE_PAD).min(NOTE_WIDTH + 2.0 * NOTE_PAD),
        lines.len() as f64 * line_height + 2.0 * NOTE_PAD - 4.0,
    );
    let origin = match tail {
        Some((t, u)) => {
            let (ux, uy) = (u.x, u.y);
            // The point on the platter's edge facing the tail sits on the tail.
            let reach = |half: f64, u: f64| if u.abs() < 1e-6 { f64::MAX } else { half / u.abs() };
            let to_edge = reach(size.width / 2.0 + 6.0, ux).min(reach(size.height / 2.0 + 6.0, uy));
            CGPoint::new(t.x + ux * to_edge - size.width / 2.0, t.y + uy * to_edge - size.height / 2.0)
        }
        None if target.origin.y - size.height - 10.0 > 20.0 => CGPoint::new(target.origin.x, target.origin.y - size.height - 10.0),
        None => CGPoint::new(target.origin.x, target.origin.y + target.size.height + 10.0),
    };
    let origin = CGPoint::new(
        origin.x.clamp(8.0, (s.width - size.width - 8.0).max(8.0)),
        origin.y.clamp(8.0, (s.height - size.height - 8.0).max(8.0)),
    );
    let platter = CALayer::new();
    platter.setFrame(CGRect::new(origin, size));
    platter.setBackgroundColor(Some(&navy(0.94)));
    platter.setCornerRadius(10.0);
    platter.setBorderWidth(1.5);
    platter.setBorderColor(Some(&color.cg(1.0)));
    let words = text_layer(NOTE_FONT, s.scale, rgba(1.0, 1.0, 1.0, 0.96));
    words.setAlignmentMode(unsafe { kCAAlignmentLeft });
    words.setWrapped(true);
    words.setFrame(CGRect::new(CGPoint::new(NOTE_PAD, NOTE_PAD - 3.0), CGSize::new(size.width - 2.0 * NOTE_PAD + 2.0, size.height - 2.0 * NOTE_PAD + 4.0)));
    set_text(&words, &lines.join("\n"));
    platter.addSublayer(&words);
    let fade = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
    unsafe {
        fade.setFromValue(Some(&NSNumber::numberWithDouble(0.0)));
        fade.setToValue(Some(&NSNumber::numberWithDouble(1.0)));
    }
    objc2_quartz_core::CAMediaTiming::setDuration(&*fade, 0.2);
    platter.addAnimation_forKey(&fade, Some(&NSString::from_str("fade")));
    platter
}

fn close_button(scale: f64) -> Retained<CALayer> {
    let button = CALayer::new();
    button.setBounds(CGRect::new(CGPoint::ZERO, CGSize::new(CLOSE_SIZE, CLOSE_SIZE)));
    button.setCornerRadius(CLOSE_SIZE / 2.0);
    button.setBackgroundColor(Some(&navy(0.96)));
    button.setBorderWidth(1.0);
    button.setBorderColor(Some(&rgba(1.0, 1.0, 1.0, 0.5)));
    let x = text_layer(14.0, scale, rgba(1.0, 1.0, 1.0, 0.95));
    center_text(&x, 14.0, CGSize::new(CLOSE_SIZE, CLOSE_SIZE));
    set_text(&x, "×");
    button.addSublayer(&x);
    button
}

/// Shows the × of the drawing under the pointer, and lets the window take
/// clicks only while the pointer is on that ×.
fn track_pointer(s: &mut State) {
    let p = NSEvent::mouseLocation();
    let frame = s.window.frame();
    let offset = s.board.position();
    let (bx, by) = (offset.x - s.width / 2.0, offset.y - s.height / 2.0);
    let p = CGPoint::new(p.x - frame.origin.x - bx, p.y - frame.origin.y - by);
    let visible = !s.board.isHidden();
    let over = |r: CGRect, slack: f64| {
        p.x >= r.origin.x - slack && p.x <= r.origin.x + r.size.width + slack && p.y >= r.origin.y - slack && p.y <= r.origin.y + r.size.height + slack
    };
    let mut on_close = None;
    animated(Duration::ZERO, || {
        for (i, d) in s.drawings.iter().enumerate() {
            let near = visible && over(d.bounds, CLOSE_SIZE);
            d.close.setHidden(!near);
            if near && over(d.close.frame(), 2.0) {
                on_close = Some(i);
            }
        }
    });
    s.hovered = on_close;
    s.window.setIgnoresMouseEvents(on_close.is_none());
}

fn dismiss_hovered(s: &mut State) {
    let Some(i) = s.hovered.take() else { return };
    if i < s.drawings.len() {
        s.drawings.remove(i).layer.removeFromSuperlayer();
    }
    tracing::info!("the user dismissed a drawing");
    if s.drawings.is_empty() {
        clear(s);
    } else {
        s.window.setIgnoresMouseEvents(true);
    }
}

/// Keeps the drawings over their window: hidden while another one is in
/// front, moved with it.
fn follow(s: &mut State, front: Option<Window>) {
    let Some(anchor) = &s.anchor else { return };
    let own = front.as_ref().is_some_and(|f| f.pid == std::process::id() as i32);
    if own {
        return;
    }
    match front.filter(|f| same_window(anchor, f)) {
        Some(f) => {
            let (dx, dy) = (f.frame.x - anchor.frame.x, f.frame.y - anchor.frame.y);
            animated(Duration::ZERO, || {
                s.board.setHidden(false);
                s.board.setPosition(CGPoint::new(s.width / 2.0 + dx, s.height / 2.0 - dy));
            });
        }
        None => animated(Duration::ZERO, || s.board.setHidden(true)),
    }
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

    #[test]
    fn text_width_counts_characters_not_bytes() {
        assert_eq!(text_width("", 15.0), 0.0);
        assert_eq!(text_width("café", 10.0), text_width("cafe", 10.0));
        assert!((text_width("abcd", 10.0) - 23.2).abs() < 1e-9);
    }

    #[test]
    fn union_covers_both_rects() {
        let a = CGRect::new(CGPoint::new(10.0, 20.0), CGSize::new(30.0, 40.0));
        let b = CGRect::new(CGPoint::new(-5.0, 50.0), CGSize::new(10.0, 100.0));
        let u = union(a, b);
        assert_eq!((u.origin.x, u.origin.y, u.size.width, u.size.height), (-5.0, 20.0, 45.0, 130.0));
        let inner = CGRect::new(CGPoint::new(15.0, 25.0), CGSize::new(1.0, 1.0));
        assert_eq!(union(a, inner), a);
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
    fn the_pointer_glides_from_where_it_was_and_stops_at_its_target() {
        let start = Instant::now();
        let m = Motion { from: CGPoint::new(0.0, 0.0), to: CGPoint::new(100.0, 50.0), started: start, duration: Duration::from_millis(200) };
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
        move_pointer(CGPoint::new(10.0, 20.0), Duration::ZERO);
        let (at, size) = agent_pointer().unwrap();
        assert_eq!((at.x, at.y, size), (10.0, 20.0, CURSOR_SIZE));
        // A new move starts from where the last one got to.
        move_pointer(CGPoint::new(500.0, 500.0), Duration::from_secs(3600));
        let (at, _) = agent_pointer().unwrap();
        assert!((at.x - 10.0).abs() < 1.0 && (at.y - 20.0).abs() < 1.0, "{at:?}");
    }
}
