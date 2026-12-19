//! The overlay on Windows: one layered, click-through, topmost window over
//! the whole virtual screen, kept out of screen captures. It is painted on
//! the CPU with tiny-skia into a premultiplied BGRA bitmap and handed to the
//! compositor with `UpdateLayeredWindowIndirect`, repainting only what
//! changed. Text is laid out by DirectWrite and rendered once by Direct2D
//! into its own small picture, which is then painted like any other.
//!
//! Coordinates are physical pixels of the virtual screen; sizes from the
//! macOS look, in points, are scaled by the DPI of the display they are on.

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use tiny_skia::{FillRule, FilterQuality, IntSize, LineCap, LineJoin, Paint, Path, PathBuilder, Pattern, Pixmap, SpreadMode, Transform};
use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{COLORREF, E_OUTOFMEMORY, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1DCRenderTarget,
    ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetThreadDpiAwarenessContext, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    HWND_TOPMOST, IDC_HAND, KillTimer, LoadCursorW, MA_NOACTIVATE, MSG, PostMessageW, RegisterClassExW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA, UPDATELAYEREDWINDOWINFO, USER_TIMER_MINIMUM, UpdateLayeredWindowIndirect,
    WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{HSTRING, w};

use super::geometry::{self, Area, Line, Painted, center, inflate, union, within};
use super::{
    AGENT_POINTER, CLOSE_SIZE, CURSOR_SIZE, Color, DEFAULT_TEXT_SIZE, DRAWN, Drawing, Hand, Mark, NOTE_FONT, NOTE_PAD, NOTE_WIDTH, Overlay,
    PILL_FONT, PILL_HEIGHT, Placement, PointerPoint, move_pointer, placement, same_window, spawn_trackers, wrap,
};
use crate::ax::{Rect, Window};
use crate::geom::Point;
use crate::svg::P;

/// Proof of being on the UI thread, which owns the overlay window and runs
/// the message loop. As AppKit's main thread is the one the process started
/// on, it is the first thread to ask; the token cannot leave it.
#[derive(Clone, Copy, Debug)]
pub struct MainThread(PhantomData<*const ()>);

static UI_THREAD: OnceLock<ThreadId> = OnceLock::new();

impl MainThread {
    pub fn new() -> Option<MainThread> {
        let here = std::thread::current().id();
        (*UI_THREAD.get_or_init(|| here) == here).then_some(MainThread(PhantomData))
    }
}

const NAVY: Color = Color(0.114, 0.129, 0.188);
const WHITE: Color = Color(1.0, 1.0, 1.0);
const UI_FONT: Font = Font { family: "Segoe UI", weight: DWRITE_FONT_WEIGHT_NORMAL };

/// Runs the jobs other threads queued for the window.
const WM_RUN: u32 = WM_APP + 1;
const FRAME_TIMER: usize = 1;
const CURSOR_ID: u64 = 1;
const PILL_ID: u64 = 2;
const FIRST_DRAWING_ID: u64 = 16;
/// How long a filled drawing takes to fill in once outlined, and a note to fade in.
const FILL_IN: f64 = 0.25;
const NOTE_IN: f64 = 0.2;
/// Text pictures larger than this are cut off, not refused.
const LARGEST_SPRITE: i32 = 8192;

type Job = Box<dyn FnOnce(&mut State) + Send>;

/// The window's handle, once there is one, for the threads that post to it.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
/// Whether a `WM_RUN` is already on its way, so a burst of calls posts once.
static POSTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub(super) struct State {
    hwnd: HWND,
    surface: Surface,
    /// None when DirectWrite isn't available: shapes still draw, text doesn't.
    text: Option<Text>,
    pill: Option<Pill>,
    /// Changes whenever the pill does, so it is repainted.
    pill_version: u64,
    drawings: Vec<Shown>,
    anchor: Option<Window>,
    /// How far the drawings have moved with their window.
    shift: P,
    board_hidden: bool,
    /// The drawing whose × is under the pointer.
    hovered: Option<usize>,
    /// Where status goes instead of the pill, when something else shows it.
    status_sink: Option<Box<dyn Fn(Option<String>)>>,
    pulse: Option<Instant>,
    trace: Option<Trace>,
    painted: Painted,
    ticking: bool,
    click_through: bool,
    next_id: u64,
    present_failed: bool,
}

/// Creates the overlay window over every display. Must run on the thread
/// that then calls `run_app`.
pub fn install(_mtm: MainThread) -> Overlay {
    match create() {
        Ok(state) => {
            WINDOW.store(state.hwnd.0 as isize, Ordering::Release);
            STATE.with(|s| *s.borrow_mut() = Some(state));
            spawn_trackers();
        }
        Err(e) => tracing::warn!("the overlay is unavailable: {e:#}"),
    }
    Overlay { _private: () }
}

/// Runs the message loop for every window on this thread until the app quits.
pub fn run_app(_mtm: MainThread) -> ! {
    let mut msg = MSG::default();
    loop {
        match unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 {
            0 => std::process::exit(0),
            -1 => {
                tracing::error!("the message loop failed: {}", windows::core::Error::from_thread());
                std::process::exit(1)
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }
}

fn create() -> anyhow::Result<State> {
    let aware = unsafe { AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if !aware.as_bool() {
        tracing::warn!("this thread isn't per-monitor DPI aware: drawings may land off what they mark");
    }
    let surface = Surface::new()?;
    let instance = unsafe { GetModuleHandleW(None) }.context("find our module")?;
    let class = w!("ParachuteOverlay");
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        // The window only takes the pointer while it is over a ×.
        hCursor: unsafe { LoadCursorW(None, IDC_HAND) }.unwrap_or_default(),
        lpszClassName: class,
        ..Default::default()
    };
    if unsafe { RegisterClassExW(&wc) } == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
        return Err(windows::core::Error::from_thread()).context("register the overlay's window class");
    }
    let (x, y) = surface.origin;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("Parachute overlay"),
            WS_POPUP,
            x,
            y,
            surface.dib.width,
            surface.dib.height,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .context("create the overlay window")?;
    // The model watches the screen; it must see the screen, not our marks on it.
    if let Err(e) = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } {
        tracing::warn!("couldn't keep the overlay out of screen captures, so the model will see it: {e}");
    }
    if let Err(e) = present(hwnd, &surface, None, true) {
        let _ = unsafe { DestroyWindow(hwnd) };
        return Err(e).context("show the overlay");
    }
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    let text = Text::new().map_err(|e| tracing::warn!("the overlay can't show text: {e:#}")).ok();
    Ok(State {
        hwnd,
        surface,
        text,
        pill: None,
        pill_version: 0,
        drawings: Vec::new(),
        anchor: None,
        shift: (0.0, 0.0),
        board_hidden: false,
        hovered: None,
        status_sink: None,
        pulse: None,
        trace: None,
        painted: Painted::new(),
        ticking: false,
        click_through: true,
        next_id: FIRST_DRAWING_ID,
        present_failed: false,
    })
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_RUN => run_jobs(),
        WM_TIMER if wparam.0 == FRAME_TIMER => with_state(frame),
        WM_LBUTTONDOWN => with_state(|s| {
            dismiss_hovered(s);
            frame(s);
        }),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_DISPLAYCHANGE => with_state(rebuild),
        // It spans every display; there is no one DPI to resize it for.
        WM_DPICHANGED => {}
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

/// Runs `f` with the state, unless it is already in use further up this
/// thread's stack: a system call made with it can send the window a message.
fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with(|cell| {
        if let Ok(mut state) = cell.try_borrow_mut()
            && let Some(s) = state.as_mut()
        {
            f(s)
        }
    })
}

fn run_jobs() {
    POSTED.store(false, Ordering::Release);
    let ran = STATE.with(|cell| {
        let Ok(mut state) = cell.try_borrow_mut() else { return false };
        let jobs = std::mem::take(&mut *JOBS.lock().unwrap());
        if let Some(s) = state.as_mut() {
            for job in jobs {
                job(s);
            }
            frame(s);
        }
        true
    });
    if !ran {
        post();
    }
}

fn post() {
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd == 0 || POSTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(e) = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_RUN, WPARAM(0), LPARAM(0)) } {
        POSTED.store(false, Ordering::Release);
        tracing::warn!("couldn't reach the overlay window: {e}");
    }
}

pub(super) fn on_main(f: impl FnOnce(&mut State) + Send + 'static) {
    if WINDOW.load(Ordering::Acquire) == 0 {
        return;
    }
    JOBS.lock().unwrap().push(Box::new(f));
    post();
}

/// The agent's pointer at `at`, in pixels: points scaled for its display.
pub(super) fn pointer_diameter(at: PointerPoint) -> f64 {
    CURSOR_SIZE * scale_at((at.x, at.y))
}

impl Overlay {
    /// `x`, `y` are global pixels with a top-left origin.
    pub fn cursor_to(&self, x: f64, y: f64, duration: Duration) {
        move_pointer(Point::new(x, y), duration);
        on_main(|s| s.trace = None);
    }

    pub fn pulse(&self) {
        on_main(|s| s.pulse = Some(Instant::now()));
    }

    pub fn hide_cursor(&self) {
        *AGENT_POINTER.lock().unwrap() = None;
        on_main(|s| s.trace = None);
    }

    /// Sends status to `sink` from now on, rather than showing the pill.
    pub fn route_status(&self, sink: impl Fn(Option<String>) + Send + 'static) {
        on_main(move |s| {
            s.pill = None;
            s.status_sink = Some(Box::new(sink));
        });
    }

    pub fn status(&self, text: Option<String>) {
        on_main(move |s| {
            if let Some(sink) = &s.status_sink {
                return sink(text);
            }
            s.pill = text.and_then(|label| pill(s.text.as_ref(), label));
            s.pill_version += 1;
            raise(s);
        });
    }

    /// Draws on the screen over `anchor`, the window in front, in global
    /// pixels with a top-left origin. Drawings over another window are
    /// cleared first: they were about something no longer in front.
    pub fn draw(&self, drawing: Drawing, anchor: Option<Window>) {
        on_main(move |s| {
            if s.anchor.as_ref().is_some_and(|a| !anchor.as_ref().is_some_and(|b| same_window(a, b))) {
                clear(s);
            }
            if s.drawings.is_empty() {
                s.anchor = anchor;
                s.board_hidden = false;
                s.shift = (0.0, 0.0);
            }
            let (shown, pen) = build(s, &drawing);
            if let Some(pen) = pen {
                trace(s, pen, drawing.mark.duration());
            }
            s.drawings.push(shown);
            DRAWN.store(true, Ordering::Relaxed);
            raise(s);
        });
    }

    pub fn clear_drawings(&self) {
        on_main(clear);
    }
}

fn clear(s: &mut State) {
    s.drawings.clear();
    s.anchor = None;
    s.hovered = None;
    set_click_through(s, true);
    DRAWN.store(false, Ordering::Relaxed);
}

/// Keeps the overlay above windows that became topmost after it.
fn raise(s: &State) {
    if let Err(e) = unsafe { SetWindowPos(s.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) } {
        tracing::warn!("couldn't keep the overlay on top: {e}");
    }
}

fn set_click_through(s: &mut State, through: bool) {
    if s.click_through == through {
        return;
    }
    let transparent = WS_EX_TRANSPARENT.0 as isize;
    let style = unsafe { GetWindowLongPtrW(s.hwnd, GWL_EXSTYLE) };
    let style = if through { style | transparent } else { style & !transparent };
    // The style is never zero: it is layered, at the least.
    if unsafe { SetWindowLongPtrW(s.hwnd, GWL_EXSTYLE, style) } == 0 {
        tracing::warn!("couldn't let the × take a click: {}", windows::core::Error::from_thread());
        return;
    }
    s.click_through = through;
}

/// Shows the × of the drawing under the pointer, and lets the window take
/// clicks only while the pointer is on that ×.
pub(super) fn track_pointer(s: &mut State) {
    let mut p = POINT::default();
    // Fails while another desktop, such as the lock screen, has the input.
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return;
    }
    let p = (p.x as f64 - s.shift.0, p.y as f64 - s.shift.1);
    let visible = !s.board_hidden;
    let mut on_close = None;
    for (i, d) in s.drawings.iter_mut().enumerate() {
        let near = visible && within(d.bounds, p, CLOSE_SIZE * d.scale);
        d.close_shown = near;
        if near && within(d.close(), p, 2.0) {
            on_close = Some(i);
        }
    }
    s.hovered = on_close;
    set_click_through(s, on_close.is_none());
}

fn dismiss_hovered(s: &mut State) {
    let Some(i) = s.hovered.take() else { return };
    if i < s.drawings.len() {
        s.drawings.remove(i);
    }
    tracing::info!("the user dismissed a drawing");
    if s.drawings.is_empty() {
        clear(s);
    } else {
        set_click_through(s, true);
    }
}

/// Keeps the drawings over their window: hidden while another one is in
/// front, moved with it.
pub(super) fn follow(s: &mut State, front: Option<Window>) {
    match placement(s.anchor.as_ref(), front.as_ref()) {
        Placement::Keep => {}
        Placement::Show(dx, dy) => {
            s.board_hidden = false;
            s.shift = (dx, dy);
        }
        Placement::Hide => s.board_hidden = true,
    }
}

/// The display changed: cover the new virtual screen and paint it all again.
fn rebuild(s: &mut State) {
    let surface = match Surface::new() {
        Ok(surface) => surface,
        Err(e) => return tracing::warn!("couldn't resize the overlay for the new displays: {e:#}"),
    };
    if let Err(e) = present(s.hwnd, &surface, None, true) {
        return tracing::warn!("couldn't move the overlay to the new displays: {e}");
    }
    s.surface = surface;
    s.painted.clear();
    s.pill = s.pill.take().and_then(|p| pill(s.text.as_ref(), p.label));
    frame(s);
}

// Painting.

/// A drawing as it is shown, in global pixels before it moves with its window.
struct Shown {
    id: u64,
    started: Instant,
    /// Seconds it takes to draw.
    duration: f64,
    color: Color,
    /// Pixels per point on its display.
    scale: f64,
    ink: Option<Ink>,
    words: Option<Words>,
    note: Option<Note>,
    /// Hovering near here shows the ×.
    bounds: Rect,
    /// Everything it paints, the × included.
    extent: Rect,
    close_shown: bool,
}

struct Ink {
    lines: Vec<Line>,
    width: f64,
    highlight: bool,
    /// How strongly the shape is tinted inside from the start.
    tint: f64,
    filled: bool,
}

struct Words {
    sprite: Sprite,
    shadow: Option<Sprite>,
    /// Where the text's own box starts.
    at: P,
}

struct Note {
    rect: Rect,
    text: Sprite,
    color: Color,
}

struct Pill {
    label: String,
    sprite: Sprite,
    rect: Rect,
    scale: f64,
}

/// Where the agent's pointer rides while it draws.
struct Trace {
    lines: Vec<Line>,
    started: Instant,
    duration: Duration,
}

impl Shown {
    /// Seconds since it started, while it is still animating in. Its note
    /// fades in sooner than anything draws.
    fn settling(&self, now: Instant) -> Option<f64> {
        let t = now.saturating_duration_since(self.started).as_secs_f64();
        let fill = if self.ink.as_ref().is_some_and(|i| i.filled) { FILL_IN } else { 0.0 };
        (t < self.duration + fill).then_some(t)
    }

    /// The ×, centered on the top-left corner of what it closes.
    fn close(&self) -> Rect {
        let r = CLOSE_SIZE * self.scale / 2.0;
        Rect { x: self.bounds.x - r, y: self.bounds.y - r, width: 2.0 * r, height: 2.0 * r }
    }
}

/// Lays out a drawing. Returns it and the path the pen follows while it is
/// drawn, if it is drawn with one.
fn build(s: &mut State, d: &Drawing) -> (Shown, Option<Vec<Line>>) {
    let scale = scale_at(geometry::focus(&d.mark));
    let outline = geometry::outline(&d.mark, scale);
    let lines = geometry::flatten(&outline.segs);
    let mut target = outline.target;
    let mut pen = (outline.traced && !lines.is_empty()).then(|| lines.clone());
    let (mut bounds, mut extent) = (None, None);
    let mut ink = None;
    if let Some(drawn) = geometry::bbox(&lines) {
        let highlight = matches!(d.mark, Mark::Highlight(_));
        let width = if highlight { target.height } else { d.width * scale };
        bounds = Some(inflate(drawn, d.width * scale));
        // Room for the shadow too.
        extent = Some(inflate(drawn, width / 2.0 + 3.0 * scale));
        let tint = if matches!(d.mark, Mark::Box(_)) { 0.12 } else { 0.0 };
        ink = Some(Ink { lines, width, highlight, tint, filled: d.filled });
    }
    let mut words = None;
    if let Mark::Text { text, hand, rect, size } = &d.mark {
        match handwriting(s.text.as_ref(), text, *hand, *rect, *size, d.color, scale) {
            Ok(w) => {
                target = w.frame;
                bounds = Some(w.frame);
                extent = Some(w.extent);
                pen = Some(w.pen);
                words = Some(w.words);
            }
            Err(e) => tracing::warn!("couldn't write {text:?}: {e:#}"),
        }
    }
    let note = d.note.as_deref().map(str::trim).filter(|t| !t.is_empty()).and_then(|text| {
        note(s.text.as_ref(), text, d.color, target, outline.tail, scale).map_err(|e| tracing::warn!("couldn't show the note {text:?}: {e:#}")).ok()
    });
    if let Some(n) = &note {
        bounds = Some(bounds.map_or(n.rect, |b| union(b, n.rect)));
        extent = Some(extent.map_or(n.rect, |e| union(e, n.rect)));
    }
    let bounds = bounds.unwrap_or(target);
    let id = s.next_id;
    s.next_id += 1;
    let mut shown = Shown {
        id,
        started: Instant::now(),
        duration: d.mark.duration().as_secs_f64(),
        color: d.color,
        scale,
        ink,
        words,
        note,
        bounds,
        extent: extent.unwrap_or(bounds),
        close_shown: false,
    };
    shown.extent = union(shown.extent, inflate(shown.close(), 2.0));
    (shown, pen)
}

/// Handwriting, laid out: the text and its shadow, the text's own box, all
/// it paints, and the line the pen follows across it.
struct Written {
    words: Words,
    frame: Rect,
    extent: Rect,
    pen: Vec<Line>,
}

/// The text in a handwriting font, fitted inside `target`, or at `size`
/// points centered on it.
fn handwriting(text: Option<&Text>, words: &str, hand: Hand, target: Rect, size: Option<f64>, color: Color, scale: f64) -> anyhow::Result<Written> {
    let text = text.context("there is no text renderer")?;
    let font = Font { family: hand.font(), weight: hand.weight() };
    let (_, natural) = text.layout(words, &font, DEFAULT_TEXT_SIZE)?;
    let font_size = match size {
        Some(size) => size * scale,
        None => DEFAULT_TEXT_SIZE * (target.width / natural.0.max(1.0)).min(target.height / natural.1.max(1.0)),
    }
    .clamp(12.0 * scale, 600.0 * scale);
    // Script capitals reach beyond the measured box; leave them room.
    let room = (font_size * 0.3, font_size * 0.15);
    let sprite = text.sprite(words, &font, font_size, color, 1.0, room)?;
    let shadow = text.sprite(words, &font, font_size, NAVY, 1.0, room).ok();
    let (w, h) = sprite.size;
    let (cx, cy) = center(target);
    let frame = Rect { x: cx - w / 2.0, y: cy - h / 2.0, width: w, height: h };
    let extent = Rect {
        x: frame.x - room.0,
        y: frame.y - room.1,
        width: sprite.pixmap.width() as f64,
        height: sprite.pixmap.height() as f64 + scale,
    };
    let pen = vec![Line { points: vec![(frame.x, cy), (frame.x + w, cy)], closed: false }];
    Ok(Written { words: Words { sprite, shadow, at: (frame.x, frame.y) }, frame, extent, pen })
}

/// A note on a dark platter beside its target, on the display it is on.
fn note(text: Option<&Text>, words: &str, color: Color, target: Rect, tail: Option<(P, P)>, scale: f64) -> anyhow::Result<Note> {
    let text = text.context("there is no text renderer")?;
    let lines = wrap(words, NOTE_FONT, NOTE_WIDTH).join("\n");
    let sprite = text.sprite(&lines, &UI_FONT, NOTE_FONT * scale, WHITE, 0.96, (2.0, 2.0))?;
    let pad = NOTE_PAD * scale;
    let size = (sprite.size.0 + 2.0 * pad, sprite.size.1 + 1.6 * pad);
    let area = monitor_rect(monitor_at(center(target))).unwrap_or_else(virtual_rect);
    let origin = geometry::note_origin(size, target, tail, area, scale);
    Ok(Note { rect: Rect { x: origin.0, y: origin.1, width: size.0, height: size.1 }, text: sprite, color })
}

/// The status pill, centered at the top of the primary display.
fn pill(text: Option<&Text>, label: String) -> Option<Pill> {
    let primary = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    let screen = monitor_rect(primary).unwrap_or_else(virtual_rect);
    let scale = dpi_scale(primary);
    let sprite = text?.sprite(&label, &UI_FONT, PILL_FONT * scale, Color::CANOPY, 1.0, (1.0, 1.0)).map_err(|e| tracing::warn!("couldn't show the status {label:?}: {e:#}")).ok()?;
    let width = (sprite.size.0 + 36.0 * scale).min(screen.width - 40.0 * scale);
    let rect = Rect { x: screen.x + (screen.width - width) / 2.0, y: screen.y + 44.0 * scale, width, height: PILL_HEIGHT * scale };
    Some(Pill { label, sprite, rect, scale })
}

/// Moves the agent's pointer along `pen` as if it drew it.
fn trace(s: &mut State, pen: Vec<Line>, duration: Duration) {
    let (dx, dy) = s.shift;
    let lines: Vec<Line> = pen.into_iter().map(|l| Line { points: l.points.iter().map(|p| (p.0 + dx, p.1 + dy)).collect(), closed: l.closed }).collect();
    let Some(&end) = lines.last().and_then(|l| l.points.last()) else { return };
    move_pointer(Point::new(end.0, end.1), duration);
    s.trace = Some(Trace { lines, started: Instant::now(), duration });
}

enum Kind {
    Drawing(usize),
    Cursor { at: P, diameter: f64, scale: f64 },
    Pill,
}

/// Something painted, where, and a stamp that changes whenever its look does.
struct Piece {
    id: u64,
    area: Area,
    stamp: u64,
    kind: Kind,
}

fn stamp(parts: &[u64]) -> u64 {
    let mut h = DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

/// Everything to paint now, bottom first.
fn scene(s: &State, now: Instant) -> Vec<Piece> {
    let (origin, size) = (s.surface.origin, (s.surface.dib.width, s.surface.dib.height));
    let mut pieces = Vec::new();
    let mut add = |id: u64, extent: Rect, stamp: u64, kind: Kind| {
        // A pixel more for antialiasing and rounding.
        if let Some(area) = Area::of(inflate(extent, 2.0), origin, size) {
            pieces.push(Piece { id, area, stamp, kind });
        }
    };
    if !s.board_hidden {
        for (i, d) in s.drawings.iter().enumerate() {
            let moved = Rect { x: d.extent.x + s.shift.0, y: d.extent.y + s.shift.1, ..d.extent };
            let look = [d.settling(now).unwrap_or(-1.0).to_bits(), s.shift.0.to_bits(), s.shift.1.to_bits(), d.close_shown as u64];
            add(d.id, moved, stamp(&look), Kind::Drawing(i));
        }
    }
    if let Some((at, diameter, scale)) = cursor(s, now) {
        let r = diameter / 2.0;
        let look = [at.0.to_bits(), at.1.to_bits(), diameter.to_bits()];
        add(CURSOR_ID, Rect { x: at.0 - r, y: at.1 - r, width: diameter, height: diameter }, stamp(&look), Kind::Cursor { at, diameter, scale });
    }
    if let Some(p) = &s.pill {
        add(PILL_ID, p.rect, s.pill_version, Kind::Pill);
    }
    pieces
}

/// Where the agent's pointer is drawn now, its diameter, and its display's scale.
fn cursor(s: &State, now: Instant) -> Option<(P, f64, f64)> {
    let along = AGENT_POINTER.lock().unwrap().as_ref().map(|m| m.at(now))?;
    let traced = s.trace.as_ref().and_then(|t| {
        let f = now.saturating_duration_since(t.started).as_secs_f64() / t.duration.as_secs_f64().max(1e-3);
        if f < 1.0 { geometry::pen(&t.lines, f) } else { None }
    });
    let at = traced.unwrap_or((along.x, along.y));
    let pulse = s.pulse.map_or(1.0, |p| geometry::pulse_scale(now.saturating_duration_since(p)));
    let scale = scale_at(at);
    Some((at, CURSOR_SIZE * scale * pulse, scale))
}

fn animating(s: &State, now: Instant) -> bool {
    let running = |since: Instant, length: Duration| now.saturating_duration_since(since) < length;
    AGENT_POINTER.lock().unwrap().as_ref().is_some_and(|m| running(m.started, m.duration))
        || s.pulse.is_some_and(|p| running(p, geometry::PULSE))
        || s.trace.as_ref().is_some_and(|t| running(t.started, t.duration))
        || (!s.board_hidden && s.drawings.iter().any(|d| d.settling(now).is_some()))
}

/// Repaints what changed since the last frame, and keeps frames coming
/// while anything moves.
fn frame(s: &mut State) {
    let now = Instant::now();
    let pieces = scene(s, now);
    let painted: Painted = pieces.iter().map(|p| (p.id, (p.area, p.stamp))).collect();
    for area in geometry::repaint(&s.painted, &painted) {
        paint(s, &pieces, area, now);
    }
    s.painted = painted;
    let animating = animating(s, now);
    if animating && !s.ticking {
        if unsafe { SetTimer(Some(s.hwnd), FRAME_TIMER, USER_TIMER_MINIMUM, None) } == 0 {
            tracing::warn!("couldn't animate the overlay: {}", windows::core::Error::from_thread());
        } else {
            s.ticking = true;
        }
    } else if !animating && s.ticking {
        let _ = unsafe { KillTimer(Some(s.hwnd), FRAME_TIMER) };
        s.ticking = false;
    }
}

fn paint(s: &mut State, pieces: &[Piece], area: Area, now: Instant) {
    let Some(mut pixmap) = Pixmap::new(area.width() as u32, area.height() as u32) else { return };
    let (left, top) = ((s.surface.origin.0 + area.left) as f64, (s.surface.origin.1 + area.top) as f64);
    let place = |shift: P| Transform::from_translate((shift.0 - left) as f32, (shift.1 - top) as f32);
    for piece in pieces.iter().filter(|p| p.area.meets(&area)) {
        match piece.kind {
            Kind::Drawing(i) => paint_drawing(&mut pixmap, &s.drawings[i], now, place(s.shift)),
            Kind::Cursor { at, diameter, scale } => paint_cursor(&mut pixmap, at, diameter, scale, place((0.0, 0.0))),
            Kind::Pill => {
                if let Some(p) = &s.pill {
                    paint_pill(&mut pixmap, p, place((0.0, 0.0)));
                }
            }
        }
    }
    s.surface.put(area, &pixmap);
    match present(s.hwnd, &s.surface, Some(area), false) {
        Ok(()) => s.present_failed = false,
        Err(e) if !s.present_failed => {
            tracing::warn!("couldn't update the overlay: {e}");
            s.present_failed = true;
        }
        Err(_) => {}
    }
}

/// A paint for the surface, which holds BGRA: red and blue trade places.
fn brush(c: Color, alpha: f64) -> Paint<'static> {
    let f = |v: f64| v.clamp(0.0, 1.0) as f32;
    let mut paint = Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba(f(c.2), f(c.1), f(c.0), f(alpha)).unwrap_or(tiny_skia::Color::TRANSPARENT));
    paint
}

fn path(lines: &[Line]) -> Option<Path> {
    let mut b = PathBuilder::new();
    for line in lines {
        let [first, rest @ ..] = line.points.as_slice() else { continue };
        b.move_to(first.0 as f32, first.1 as f32);
        for p in rest {
            b.line_to(p.0 as f32, p.1 as f32);
        }
        if line.closed {
            b.close();
        }
    }
    b.finish()
}

fn fill(pixmap: &mut Pixmap, path: &Path, color: Color, alpha: f64, at: Transform) {
    pixmap.fill_path(path, &brush(color, alpha), FillRule::Winding, at, None);
}

fn stroke(pixmap: &mut Pixmap, path: &Path, color: Color, alpha: f64, width: f64, cap: LineCap, at: Transform) {
    let pen = tiny_skia::Stroke { width: width as f32, line_cap: cap, line_join: LineJoin::Round, ..Default::default() };
    pixmap.stroke_path(path, &brush(color, alpha), &pen, at, None);
}

fn circle(c: P, r: f64) -> Option<Path> {
    PathBuilder::from_circle(c.0 as f32, c.1 as f32, r.max(0.5) as f32)
}

fn rounded(r: Rect, radius: f64) -> Option<Path> {
    path(&geometry::flatten(&geometry::rounded_rect(r, radius)))
}

/// Paints `sprite` with its text's box at `at`, only the first `reveal` of it
/// from the left, as if being written.
fn paint_sprite(pixmap: &mut Pixmap, sprite: &Sprite, at: P, reveal: f64, opacity: f64, place: Transform) {
    let origin = ((at.0 - sprite.inset.0).round() as f32, (at.1 - sprite.inset.1).round() as f32);
    let width = sprite.pixmap.width() as f32 * reveal.clamp(0.0, 1.0) as f32;
    let Some(rect) = tiny_skia::Rect::from_xywh(origin.0, origin.1, width, sprite.pixmap.height() as f32) else { return };
    let shader = Pattern::new(sprite.pixmap.as_ref(), SpreadMode::Pad, FilterQuality::Nearest, opacity as f32, Transform::from_translate(origin.0, origin.1));
    pixmap.fill_rect(rect, &Paint { shader, anti_alias: false, ..Paint::default() }, place, None);
}

fn paint_cursor(pixmap: &mut Pixmap, at: P, diameter: f64, scale: f64, place: Transform) {
    let r = diameter / 2.0;
    let border = 3.0 * scale;
    if let Some(disc) = circle(at, r) {
        fill(pixmap, &disc, NAVY, 0.35, place);
    }
    if let Some(ring) = circle(at, r - border / 2.0) {
        stroke(pixmap, &ring, Color::CANOPY, 1.0, border, LineCap::Butt, place);
    }
}

fn paint_pill(pixmap: &mut Pixmap, p: &Pill, place: Transform) {
    if let Some(platter) = rounded(p.rect, p.rect.height / 2.0) {
        fill(pixmap, &platter, NAVY, 0.88, place);
    }
    let room = p.rect.width - 36.0 * p.scale;
    let at = (p.rect.x + 18.0 * p.scale + (room - p.sprite.size.0).max(0.0) / 2.0, p.rect.y + (p.rect.height - p.sprite.size.1) / 2.0);
    let reveal = (room + p.sprite.inset.0) / p.sprite.pixmap.width() as f64;
    paint_sprite(pixmap, &p.sprite, at, reveal, 1.0, place);
}

fn paint_drawing(pixmap: &mut Pixmap, d: &Shown, now: Instant, place: Transform) {
    let t = now.saturating_duration_since(d.started).as_secs_f64();
    let progress = (t / d.duration).clamp(0.0, 1.0);
    let s = d.scale;
    if let Some(ink) = &d.ink {
        if let Some(whole) = path(&ink.lines) {
            if ink.filled && t > d.duration {
                fill(pixmap, &whole, d.color, 0.9 * ((t - d.duration) / FILL_IN).min(1.0), place);
            }
            if ink.tint > 0.0 {
                fill(pixmap, &whole, d.color, ink.tint, place);
            }
        }
        if progress > 0.0
            && let Some(drawn) = path(&geometry::partial(&ink.lines, progress))
        {
            if ink.highlight {
                stroke(pixmap, &drawn, d.color, 0.38, ink.width, LineCap::Butt, place);
            } else {
                stroke(pixmap, &drawn, NAVY, 0.3, ink.width + 2.0 * s, LineCap::Round, place.pre_translate(0.0, s as f32));
                stroke(pixmap, &drawn, d.color, 1.0, ink.width, LineCap::Round, place);
            }
        }
    }
    if let Some(w) = &d.words {
        if let Some(shadow) = &w.shadow {
            paint_sprite(pixmap, shadow, (w.at.0, w.at.1 + s), progress, 0.35, place);
        }
        paint_sprite(pixmap, &w.sprite, w.at, progress, 1.0, place);
    }
    if let Some(n) = &d.note {
        let fade = (t / NOTE_IN).min(1.0);
        if let Some(platter) = rounded(n.rect, 10.0 * s) {
            fill(pixmap, &platter, NAVY, 0.94 * fade, place);
            stroke(pixmap, &platter, n.color, fade, 1.5 * s, LineCap::Round, place);
        }
        let pad = NOTE_PAD * s;
        paint_sprite(pixmap, &n.text, (n.rect.x + pad, n.rect.y + 0.8 * pad), 1.0, fade, place);
    }
    if d.close_shown {
        let close = d.close();
        let c = center(close);
        let r = close.width / 2.0;
        if let Some(disc) = circle(c, r) {
            fill(pixmap, &disc, NAVY, 0.96, place);
        }
        if let Some(ring) = circle(c, r - 0.5 * s) {
            stroke(pixmap, &ring, WHITE, 0.5, s, LineCap::Butt, place);
        }
        let arm = 4.0 * s;
        let mut cross = PathBuilder::new();
        cross.move_to((c.0 - arm) as f32, (c.1 - arm) as f32);
        cross.line_to((c.0 + arm) as f32, (c.1 + arm) as f32);
        cross.move_to((c.0 + arm) as f32, (c.1 - arm) as f32);
        cross.line_to((c.0 - arm) as f32, (c.1 + arm) as f32);
        if let Some(cross) = cross.finish() {
            stroke(pixmap, &cross, WHITE, 0.95, 1.6 * s, LineCap::Round, place);
        }
    }
}

// Displays.

fn virtual_rect() -> Rect {
    let (x, y, w, h) = unsafe {
        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    };
    Rect { x: x as f64, y: y as f64, width: w as f64, height: h as f64 }
}

fn monitor_at(p: P) -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: p.0.round() as i32, y: p.1.round() as i32 }, MONITOR_DEFAULTTONEAREST) }
}

fn monitor_rect(monitor: HMONITOR) -> Option<Rect> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    let r = info.rcMonitor;
    Some(Rect { x: r.left as f64, y: r.top as f64, width: (r.right - r.left) as f64, height: (r.bottom - r.top) as f64 })
}

/// Pixels per point on `monitor`; one if it can't be told.
fn dpi_scale(monitor: HMONITOR) -> f64 {
    let (mut x, mut y) = (0, 0);
    match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } {
        Ok(()) if x > 0 => x as f64 / 96.0,
        _ => 1.0,
    }
}

fn scale_at(p: P) -> f64 {
    dpi_scale(monitor_at(p))
}

// Bitmaps.

/// A top-down 32-bit DIB selected into its own memory DC.
struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Dib {
    fn new(width: i32, height: i32) -> anyhow::Result<Dib> {
        anyhow::ensure!(width > 0 && height > 0, "a {width}×{height} bitmap");
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(windows::core::Error::from_thread()).context("create a memory DC");
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => bitmap,
                made => {
                    if let Ok(bitmap) = made {
                        let _ = DeleteObject(bitmap.into());
                    }
                    let _ = DeleteDC(dc);
                    return Err(windows::core::Error::from(E_OUTOFMEMORY)).with_context(|| format!("create a {width}×{height} bitmap"));
                }
            };
            let previous = SelectObject(dc, bitmap.into());
            Ok(Dib { dc, bitmap, previous, bits: bits.cast(), width, height })
        }
    }

    fn pixels(&mut self) -> &mut [u8] {
        // The section is width × height BGRA pixels, alive as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// What the window shows, covering the virtual screen from `origin`.
struct Surface {
    dib: Dib,
    origin: (i32, i32),
}

impl Surface {
    fn new() -> anyhow::Result<Surface> {
        let r = virtual_rect();
        let dib = Dib::new(r.width as i32, r.height as i32).context("cover the screen")?;
        Ok(Surface { dib, origin: (r.x as i32, r.y as i32) })
    }

    /// Copies `pixmap` over the pixels of `area`.
    fn put(&mut self, area: Area, pixmap: &Pixmap) {
        let stride = self.dib.width as usize * 4;
        let (row, left) = (area.width() as usize * 4, area.left as usize * 4);
        let pixels = self.dib.pixels();
        for (y, src) in pixmap.data().chunks_exact(row).enumerate() {
            let at = (area.top as usize + y) * stride + left;
            pixels[at..at + row].copy_from_slice(src);
        }
    }
}

/// Hands the surface to the compositor: all of it, or only `dirty`.
/// `place` also moves and sizes the window to cover it.
fn present(hwnd: HWND, surface: &Surface, dirty: Option<Area>, place: bool) -> windows::core::Result<()> {
    let size = SIZE { cx: surface.dib.width, cy: surface.dib.height };
    let origin = POINT { x: surface.origin.0, y: surface.origin.1 };
    let source = POINT::default();
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    let dirty = dirty.map(|a| RECT { left: a.left, top: a.top, right: a.right, bottom: a.bottom });
    let info = UPDATELAYEREDWINDOWINFO {
        cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
        hdcDst: HDC::default(),
        pptDst: if place { &origin } else { std::ptr::null() },
        psize: &size,
        hdcSrc: surface.dib.dc,
        pptSrc: &source,
        crKey: COLORREF(0),
        pblend: &blend,
        dwFlags: ULW_ALPHA,
        prcDirty: dirty.as_ref().map_or(std::ptr::null(), |r| r),
    };
    unsafe { UpdateLayeredWindowIndirect(hwnd, &info) }.ok()
}

// Text.

struct Font {
    family: &'static str,
    weight: DWRITE_FONT_WEIGHT,
}

impl Hand {
    /// A font Windows ships with.
    pub(super) fn font(self) -> &'static str {
        match self {
            Hand::Cursive => "Segoe Script",
            Hand::Script => "Gabriola",
            Hand::Brush => "MV Boli",
            Hand::Casual => "Segoe Print",
            Hand::Marker => "Ink Free",
            Hand::Chalk => "Comic Sans MS",
            Hand::Print => "Segoe UI",
        }
    }

    fn weight(self) -> DWRITE_FONT_WEIGHT {
        match self {
            Hand::Cursive => DWRITE_FONT_WEIGHT_BOLD,
            Hand::Print => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            _ => DWRITE_FONT_WEIGHT_NORMAL,
        }
    }
}

/// Text rendered once into its own premultiplied BGRA picture.
struct Sprite {
    pixmap: Pixmap,
    /// Where the text's box starts within the picture.
    inset: P,
    /// The text's box, without the room around it.
    size: P,
}

struct Text {
    dwrite: IDWriteFactory,
    target: ID2D1DCRenderTarget,
}

impl Text {
    fn new() -> anyhow::Result<Text> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).context("start Direct2D")?;
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                // On the CPU, so there is no device to lose.
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                // One device-independent pixel to a pixel.
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let target = d2d.CreateDCRenderTarget(&properties).context("make a Direct2D target")?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).context("start DirectWrite")?;
            Ok(Text { dwrite, target })
        }
    }

    /// `text` on one line per `\n`, at `size` pixels, and how big it is.
    fn layout(&self, text: &str, font: &Font, size: f64) -> anyhow::Result<(IDWriteTextLayout, P)> {
        unsafe {
            let format = self
                .dwrite
                .CreateTextFormat(&HSTRING::from(font.family), None, font.weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size as f32, w!("en-us"))
                .with_context(|| format!("use the font {}", font.family))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let wide: Vec<u16> = text.encode_utf16().collect();
            let layout = self.dwrite.CreateTextLayout(&wide, &format, 100_000.0, 100_000.0).context("lay out text")?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok((layout, (metrics.width as f64, metrics.height as f64)))
        }
    }

    /// Renders `text` with `room` around it on every side.
    fn sprite(&self, text: &str, font: &Font, size: f64, color: Color, alpha: f64, room: P) -> anyhow::Result<Sprite> {
        let (layout, measured) = self.layout(text, font, size)?;
        let side = |v: f64| (v.ceil() as i32).clamp(1, LARGEST_SPRITE);
        let (width, height) = (side(measured.0 + 2.0 * room.0), side(measured.1 + 2.0 * room.1));
        let mut dib = Dib::new(width, height)?;
        unsafe {
            self.target.BindDC(dib.dc, &RECT { left: 0, top: 0, right: width, bottom: height }).context("bind Direct2D to a bitmap")?;
            self.target.BeginDraw();
            self.target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let color = D2D1_COLOR_F { r: color.0 as f32, g: color.1 as f32, b: color.2 as f32, a: alpha as f32 };
            let ink = self.target.CreateSolidColorBrush(&color, None);
            if let Ok(ink) = &ink {
                self.target.DrawTextLayout(Vector2 { x: room.0 as f32, y: room.1 as f32 }, &layout, ink, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            // Every BeginDraw needs its EndDraw, brush or not.
            let ended = self.target.EndDraw(None, None);
            ink.context("make a text brush")?;
            ended.context("render text")?;
            let _ = GdiFlush();
        }
        let size = IntSize::from_wh(width as u32, height as u32).context("size a text picture")?;
        let pixmap = Pixmap::from_vec(dib.pixels().to_vec(), size).context("hold a text picture")?;
        Ok(Sprite { pixmap, inset: room, size: measured })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_lands_on_the_surface_as_bgra() {
        let mut pixmap = Pixmap::new(1, 1).unwrap();
        let all = tiny_skia::Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap();
        pixmap.fill_rect(all, &brush(Color(1.0, 0.0, 0.0), 1.0), Transform::identity(), None);
        assert_eq!(pixmap.data(), [0, 0, 255, 255]);
    }

    #[test]
    fn a_painted_area_is_copied_into_its_place_on_the_surface() {
        let mut surface = Surface { dib: Dib::new(4, 3).unwrap(), origin: (-10, 5) };
        let mut pixmap = Pixmap::new(2, 2).unwrap();
        pixmap.fill(tiny_skia::Color::WHITE);
        surface.put(Area { left: 1, top: 1, right: 3, bottom: 3 }, &pixmap);
        let lit: Vec<usize> = surface.dib.pixels().chunks(4).enumerate().filter(|(_, p)| p[3] == 255).map(|(i, _)| i).collect();
        assert_eq!(lit, [5, 6, 9, 10]);
    }

    #[test]
    fn text_renders_premultiplied_with_room_around_it() {
        let text = Text::new().unwrap();
        let sprite = text.sprite("Hi", &UI_FONT, 30.0, WHITE, 1.0, (2.0, 2.0)).unwrap();
        assert!(sprite.size.0 > 10.0 && sprite.size.1 > 20.0, "{:?}", sprite.size);
        assert_eq!((sprite.pixmap.width(), sprite.pixmap.height()), ((sprite.size.0 + 4.0).ceil() as u32, (sprite.size.1 + 4.0).ceil() as u32));
        let pixels: Vec<&[u8]> = sprite.pixmap.data().chunks(4).collect();
        assert!(pixels.iter().any(|p| p[3] > 200), "some text is drawn");
        assert!(pixels.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]), "premultiplied");
        assert_eq!(pixels[0], [0, 0, 0, 0]);
    }
}
