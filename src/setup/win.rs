//! Windows: an ordinary resizable window with a dark title bar, the page
//! filling it. Closing it hides it, so Settings opens again as it was left.

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, MONITOR_DEFAULTTOPRIMARY, MonitorFromWindow};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GetForegroundWindow, ICON_BIG, ICON_SMALL, IsIconic, IsWindowVisible, MINMAXINFO, SM_CXICON,
    SM_CXSMICON, SW_HIDE, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE,
    WM_CLOSE, WM_DPICHANGED, WM_GETMINMAXINFO, WM_SETICON, WS_OVERLAPPEDWINDOW,
};
use windows::core::{BOOL, w};

use crate::app::{self, MainThread, WindowSpec};
use crate::web::{Backdrop, Page};

pub(super) use crate::web::open_url;

pub(super) type Window = HWND;

/// The page's own background, so the window never flashes white.
const BACKDROP: (u8, u8, u8) = (30, 28, 28);
/// The smallest the window may be made, in page pixels.
const MIN_SIZE: (f64, f64) = (640.0, 480.0);

/// The window's frame: `outer` big, or as much of it as fits, in the middle
/// of `work`.
fn centred(work: RECT, (w, h): (i32, i32)) -> RECT {
    let (w, h) = (w.min(work.right - work.left), h.min(work.bottom - work.top));
    let left = work.left + (work.right - work.left - w) / 2;
    let top = work.top + (work.bottom - work.top - h) / 2;
    RECT { left, top, right: left + w, bottom: top + h }
}

/// The window's outer size for a page `super::SIZE` big at `dpi`.
fn outer_size(dpi: u32) -> (i32, i32) {
    let scale = f64::from(dpi) / 96.0;
    let mut rect = RECT { left: 0, top: 0, right: (super::SIZE.0 * scale).round() as i32, bottom: (super::SIZE.1 * scale).round() as i32 };
    if let Err(e) = unsafe { AdjustWindowRectExForDpi(&mut rect, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE::default(), dpi) } {
        tracing::warn!("could not size setup's frame: {e}");
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// Creates the setup window and its page, on the display the user is
/// working in, and shows them in front.
pub(super) fn create(mt: MainThread) -> Option<(Window, Page)> {
    let monitor = unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) };
    let (work, scale) = app::work_area(monitor)?;
    let dpi = (scale * 96.0).round() as u32;
    let (r, g, b) = BACKDROP;
    let spec = WindowSpec {
        class: w!("ParachuteSetup"),
        procedure: Some(setup_proc),
        background: unsafe { CreateSolidBrush(COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16)) },
        style: WS_OVERLAPPEDWINDOW,
        title: w!("Set up Parachute"),
        frame: centred(work, outer_size(dpi)),
        ..Default::default()
    };
    let hwnd = spec.create().map_err(|e| tracing::warn!("could not create the setup window: {e:#}")).ok()?;
    let dark = BOOL::from(true);
    let _ = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), size_of::<BOOL>() as u32) };
    for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
        if let Some(icon) = app::app_icon(unsafe { GetSystemMetricsForDpi(metric, dpi) }.max(16) as u32) {
            unsafe { SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize))) };
        }
    }
    app::exclude_from_capture(hwnd);
    let page = match Page::new(hwnd, include_str!("../ui/setup.html"), Backdrop::Opaque(r, g, b), true, super::received) {
        Ok(page) => page,
        Err(e) => {
            tracing::warn!("could not show setup: {e:#}");
            let _ = unsafe { DestroyWindow(hwnd) };
            return None;
        }
    };
    raise_window(mt, &hwnd);
    Some((hwnd, page))
}

pub(super) fn raise_window(_: MainThread, window: &Window) {
    let _ = unsafe { ShowWindow(*window, if IsIconic(*window).as_bool() { SW_RESTORE } else { SW_SHOW }) };
    app::activate(*window);
}

pub(super) fn hide(window: &Window) {
    let _ = unsafe { ShowWindow(*window, SW_HIDE) };
}

pub(super) fn is_visible(window: &Window) -> bool {
    unsafe { IsWindowVisible(*window) }.as_bool()
}

/// Brings setup forward if it is open, or if it was closed before setup was
/// finished, which would otherwise leave nothing to show. Main thread only.
pub fn raise() -> bool {
    let Some(mt) = MainThread::new() else { return false };
    if super::is_open() {
        super::with_state(|s| raise_window(mt, &s.window));
        return true;
    }
    let unfinished = super::STATE.with(|s| s.borrow().as_ref().is_some_and(|s| s.on_finish.is_some()));
    if unfinished {
        super::show(mt, None);
    }
    unfinished
}

unsafe extern "system" fn setup_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_CLOSE => {
            hide(&hwnd);
            LRESULT(0)
        }
        // Moved to a display of another scale: take the size Windows suggests.
        WM_DPICHANGED => {
            let RECT { left, top, right, bottom } = unsafe { *(lparam.0 as *const RECT) };
            if let Err(e) = unsafe { SetWindowPos(hwnd, None, left, top, right - left, bottom - top, SWP_NOZORDER | SWP_NOACTIVATE) } {
                tracing::warn!("could not rescale setup: {e}");
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let scale = f64::from(unsafe { GetDpiForWindow(hwnd) }.max(96)) / 96.0;
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize = POINT { x: (MIN_SIZE.0 * scale) as i32, y: (MIN_SIZE.1 * scale) as i32 };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };

    #[test]
    fn the_window_sits_in_the_middle_of_the_work_area() {
        assert_eq!(centred(WORK, (960, 700)), RECT { left: 480, top: 170, right: 1440, bottom: 870 });
    }

    #[test]
    fn a_window_too_big_for_the_display_is_cut_to_fit() {
        let small = RECT { left: 1920, top: 0, right: 3286, bottom: 728 };
        assert_eq!(centred(small, (1200, 900)), RECT { left: 2003, top: 0, right: 3203, bottom: 728 });
    }

    #[test]
    fn the_frame_adds_to_the_page_and_scales_with_it() {
        let (w1, h1) = outer_size(96);
        let (w2, h2) = outer_size(192);
        assert!(w1 >= 940 && h1 > 660);
        assert!(w2 >= 1880 && h2 > 1320);
    }
}
