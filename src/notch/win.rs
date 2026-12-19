//! Windows: a borderless, topmost popup at the top centre of the primary
//! display's work area. Clicks on it leave the user's app in front; it takes
//! the keyboard only when asked to, for the request field, and hands it back
//! when the page releases it.

use serde_json::json;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmEnableBlurBehindWindow,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, CreateRectRgn, DeleteObject, GetStockObject, HBRUSH, HGDIOBJ, PtInRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
    IsWindow, MA_NOACTIVATE, SPI_SETWORKAREA, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_SETTINGCHANGE, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use super::{DRAWN_NOTCH_WIDTH, PILL_EXTRA, with_state};
use crate::app::{self, MainThread, WindowSpec};
use crate::geom::Point;
use crate::web::{Backdrop, Page};

/// The drawn notch's height, in the page's pixels: a title bar's.
const NOTCH_HEIGHT: f64 = 32.0;

pub(super) struct Panel {
    hwnd: HWND,
    /// The primary display's work area, in physical pixels.
    work: RECT,
    /// Physical pixels to a page pixel.
    scale: f64,
    /// The size the page asked for, kept to follow a change of scale.
    size: (f64, f64),
    /// What had the keyboard before the notch took it.
    previous: Option<HWND>,
}

/// The window's frame for a page `size` big: centred along the top of `work`.
fn frame(work: RECT, scale: f64, (w, h): (f64, f64)) -> RECT {
    let (w, h) = ((w * scale).round() as i32, (h * scale).round() as i32);
    let left = work.left + (work.right - work.left - w) / 2;
    RECT { left, top: work.top, right: left + w, bottom: work.top + h }
}

fn window_scale(hwnd: HWND) -> f64 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 1.0,
        dpi => f64::from(dpi) / 96.0,
    }
}

/// Creates the notch's window and page on the primary display and shows it.
pub(super) fn create(_: MainThread) -> Option<(Panel, Page)> {
    let (work, scale) = app::work_area(app::primary_monitor())?;
    let size = (DRAWN_NOTCH_WIDTH + PILL_EXTRA, NOTCH_HEIGHT);
    let spec = WindowSpec {
        class: w!("ParachuteNotch"),
        procedure: Some(panel_proc),
        background: HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0),
        ex_style: WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        style: WS_POPUP,
        title: w!("Parachute"),
        frame: frame(work, scale, size),
        parent: None,
    };
    let hwnd = spec.create().map_err(|e| tracing::warn!("could not create the notch: {e:#}")).ok()?;
    see_through(hwnd);
    app::exclude_from_capture(hwnd);
    let mut page = match Page::new(hwnd, include_str!("../ui/notch.html"), Backdrop::Clear, false, super::received) {
        Ok(page) => page,
        Err(e) => {
            tracing::warn!("could not show the notch: {e:#}");
            let _ = unsafe { DestroyWindow(hwnd) };
            return None;
        }
    };
    page.send(&json!({"t": "geometry", "notchWidth": DRAWN_NOTCH_WIDTH, "notchHeight": NOTCH_HEIGHT, "hasNotch": false}));
    let mut panel = Panel { hwnd, work, scale: window_scale(hwnd), size, previous: None };
    resize(&mut panel, size.0, size.1);
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    Some((panel, page))
}

/// Lets the window show through where the page draws nothing. A blur behind
/// an empty region makes DWM honour the window's alpha without blurring
/// anything, so its black background is clear.
fn see_through(hwnd: HWND) {
    unsafe {
        let region = CreateRectRgn(0, 0, -1, -1);
        let blur =
            DWM_BLURBEHIND { dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION, fEnable: true.into(), hRgnBlur: region, fTransitionOnMaximized: false.into() };
        if let Err(e) = DwmEnableBlurBehindWindow(hwnd, &blur) {
            tracing::warn!("the notch will have a black box around it: {e}");
        }
        let _ = DeleteObject(HGDIOBJ(region.0));
        // Windows 11 would round the corners the page draws square.
        let corners = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const corners).cast(), size_of_val(&corners) as u32);
    }
}

pub(super) fn resize(s: &mut Panel, w: f64, h: f64) {
    s.size = (w, h);
    let RECT { left, top, right, bottom } = frame(s.work, s.scale, s.size);
    if let Err(e) = unsafe { SetWindowPos(s.hwnd, Some(HWND_TOPMOST), left, top, right - left, bottom - top, SWP_NOACTIVATE) } {
        tracing::warn!("could not resize the notch: {e}");
    }
}

/// Follows the primary display's work area and scale after either changes.
fn follow_screen() {
    with_state(|s| {
        let Some((work, _)) = app::work_area(app::primary_monitor()) else { return };
        s.panel.work = work;
        s.panel.scale = window_scale(s.panel.hwnd);
        let (w, h) = s.panel.size;
        resize(&mut s.panel, w, h);
    });
}

/// A point in the page, from its top left, in screen coordinates.
pub(super) fn page_to_screen(s: &Panel, x: f64, y: f64) -> Point {
    let mut rect = RECT::default();
    if let Err(e) = unsafe { GetWindowRect(s.hwnd, &mut rect) } {
        tracing::warn!("could not find the notch on screen: {e}");
    }
    to_screen(rect, s.scale, x, y)
}

fn to_screen(window: RECT, scale: f64, x: f64, y: f64) -> Point {
    Point::new(f64::from(window.left) + x * scale, f64::from(window.top) + y * scale)
}

pub(super) fn pointer_inside(s: &Panel) -> bool {
    let (mut pointer, mut rect) = (POINT::default(), RECT::default());
    unsafe { GetCursorPos(&mut pointer).is_ok() && GetWindowRect(s.hwnd, &mut rect).is_ok() && PtInRect(&rect, pointer).as_bool() }
}

pub(super) fn summon(s: &mut Panel) {
    take_keyboard(s);
}

/// Brings the notch to the front with the keyboard, remembering what had it.
pub(super) fn take_keyboard(s: &mut Panel) {
    let front = unsafe { GetForegroundWindow() };
    if front != s.hwnd && !front.is_invalid() {
        s.previous = Some(front);
    }
    set_activatable(s.hwnd, true);
    app::activate(s.hwnd);
}

/// Hands the keyboard back to the window that had it, so the agent's
/// keystrokes do not land in the notch.
pub(super) fn release_focus() {
    with_state(|s| {
        set_activatable(s.panel.hwnd, false);
        let previous = s.panel.previous.take();
        if unsafe { GetForegroundWindow() } == s.panel.hwnd
            && let Some(previous) = previous
            && unsafe { IsWindow(Some(previous)) }.as_bool()
        {
            app::activate(previous);
        }
    });
}

fn activatable(hwnd: HWND) -> bool {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    (style & WS_EX_NOACTIVATE.0 as isize) == 0
}

fn set_activatable(hwnd: HWND, on: bool) {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let flag = WS_EX_NOACTIVATE.0 as isize;
    unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, if on { style & !flag } else { style | flag }) };
}

/// Touches no notch state: it runs inside calls the notch makes, such as a
/// resize, and defers what needs the state.
unsafe extern "system" fn panel_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE if !activatable(hwnd) => LRESULT(MA_NOACTIVATE as isize),
        WM_ACTIVATE if (wparam.0 & 0xffff) as u32 == WA_INACTIVE => {
            set_activatable(hwnd, false);
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        // Alt-F4 while typing a request would close the notch for good.
        WM_CLOSE => LRESULT(0),
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            app::on_main(follow_screen);
            LRESULT(0)
        }
        WM_SETTINGCHANGE if wparam.0 == SPI_SETWORKAREA.0 as usize => {
            app::on_main(follow_screen);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: RECT = RECT { left: -1920, top: 40, right: 0, bottom: 1080 };

    #[test]
    fn the_window_hangs_from_the_middle_of_the_top_of_the_work_area() {
        assert_eq!(frame(WORK, 1.0, (284.0, 32.0)), RECT { left: -1102, top: 40, right: -818, bottom: 72 });
    }

    #[test]
    fn the_window_grows_with_the_display_scale() {
        let RECT { left, top, right, bottom } = frame(WORK, 1.5, (284.0, 32.0));
        assert_eq!((right - left, bottom - top, top), (426, 48, 40));
        assert_eq!(left + (right - left) / 2, -960);
    }

    #[test]
    fn page_points_become_physical_screen_points() {
        let window = RECT { left: 100, top: 0, right: 600, bottom: 80 };
        assert_eq!(to_screen(window, 2.0, 30.0, 20.0), Point::new(160.0, 40.0));
    }
}
