//! Windows: a Win32 message loop on the main thread, which `prepare` claims.
//! Other threads reach it by posting to a message-only window; the same
//! window runs work the main thread defers to its loop.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use anyhow::Context;
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HBRUSH, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, CreateIcon, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HICON, HWND_BROADCAST, HWND_MESSAGE, IDC_ARROW, LoadCursorW, MSG,
    PostMessageW, RegisterClassExW, RegisterWindowMessageW, SetForegroundWindow, SetWindowDisplayAffinity, TranslateMessage,
    WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSEXW, WNDPROC,
};
use windows::core::{PCWSTR, w};

/// Runs the boxed `Task` whose pointer is in wParam.
const RUN: u32 = WM_APP + 1;
/// Runs what the main thread deferred.
const LATER: u32 = WM_APP + 2;

type Task = Box<dyn FnOnce() + Send>;

static MAIN_THREAD: AtomicU32 = AtomicU32::new(0);
static DISPATCH: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static DEFERRED: RefCell<VecDeque<Box<dyn FnOnce()>>> = RefCell::default();
}

/// Proof of running on the main thread, the one that called `prepare`.
#[derive(Clone, Copy, Debug)]
pub struct MainThread {
    _not_send: PhantomData<*const ()>,
}

impl MainThread {
    pub fn new() -> Option<Self> {
        let main = MAIN_THREAD.load(Ordering::Acquire);
        (main != 0 && main == unsafe { GetCurrentThreadId() }).then_some(Self { _not_send: PhantomData })
    }
}

/// Makes the calling thread the UI thread. Must come before any window or
/// capture: per-monitor DPI awareness, so coordinates are physical pixels
/// everywhere; a single-threaded apartment, which WebView2 needs; and the
/// window other threads post work to.
pub fn prepare() -> anyhow::Result<()> {
    // Fails when a manifest has already chosen, which is fine if it chose this.
    if let Err(e) = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        tracing::warn!("could not make Parachute per-monitor DPI aware: {e}");
    }
    unsafe { OleInitialize(None) }.context("set up COM on the UI thread")?;
    MAIN_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
    let hwnd = WindowSpec { class: w!("ParachuteDispatch"), procedure: Some(dispatch_proc), parent: Some(HWND_MESSAGE), ..Default::default() }
        .create()
        .context("create the main thread's message window")?;
    DISPATCH.store(hwnd.0 as isize, Ordering::Release);
    Ok(())
}

fn dispatch_window() -> Option<HWND> {
    let hwnd = DISPATCH.load(Ordering::Acquire);
    (hwnd != 0).then_some(HWND(hwnd as *mut _))
}

/// Runs `f` on the main thread, after whatever is already queued there.
pub fn on_main(f: impl FnOnce() + Send + 'static) {
    let Some(hwnd) = dispatch_window() else { return tracing::warn!("work for the main thread came before it was ready") };
    let task: *mut Task = Box::into_raw(Box::new(Box::new(f)));
    if let Err(e) = unsafe { PostMessageW(Some(hwnd), RUN, WPARAM(task as usize), LPARAM(0)) } {
        drop(unsafe { Box::from_raw(task) });
        tracing::warn!("could not reach the main thread: {e}");
    }
}

/// Runs `f` from the main thread's loop rather than from inside the current
/// call, such as a WebView2 event, which must not run a nested message loop.
/// Main thread only.
pub fn later(f: impl FnOnce() + 'static) {
    DEFERRED.with(|queue| queue.borrow_mut().push_back(Box::new(f)));
    let Some(hwnd) = dispatch_window() else { return tracing::warn!("work for the main thread came before it was ready") };
    if let Err(e) = unsafe { PostMessageW(Some(hwnd), LATER, WPARAM(0), LPARAM(0)) } {
        tracing::warn!("could not defer work on the main thread: {e}");
    }
}

unsafe extern "system" fn dispatch_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        RUN => {
            let task = unsafe { Box::from_raw(wparam.0 as *mut Task) };
            task();
            LRESULT(0)
        }
        LATER => {
            while let Some(next) = DEFERRED.with(|queue| queue.borrow_mut().pop_front()) {
                next();
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Runs the main thread's message loop until the app quits, then exits.
pub fn run_loop(_: MainThread) -> ! {
    let mut message = MSG::default();
    loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => std::process::exit(message.wParam.0 as i32),
            -1 => {
                tracing::error!("the message loop failed: {}", windows::core::Error::from_thread());
                std::process::exit(1)
            }
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    }
}

/// A window class and the window to make with it. The class is registered
/// the first time.
#[derive(Default)]
pub struct WindowSpec {
    pub class: PCWSTR,
    pub procedure: WNDPROC,
    pub background: HBRUSH,
    pub ex_style: WINDOW_EX_STYLE,
    pub style: WINDOW_STYLE,
    pub title: PCWSTR,
    pub frame: RECT,
    pub parent: Option<HWND>,
}

impl WindowSpec {
    pub fn create(&self) -> anyhow::Result<HWND> {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: self.procedure,
            hInstance: instance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            hbrBackground: self.background,
            lpszClassName: self.class,
            ..Default::default()
        };
        if unsafe { RegisterClassExW(&class) } == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread()).context("register a window class");
        }
        let RECT { left, top, right, bottom } = self.frame;
        let hwnd = unsafe {
            CreateWindowExW(self.ex_style, self.class, self.title, self.style, left, top, right - left, bottom - top, self.parent, None, Some(instance), None)
        }?;
        Ok(hwnd)
    }
}

/// The message a second launch sends the running app, to bring it forward.
pub fn reopen_message() -> u32 {
    static REOPEN: OnceLock<u32> = OnceLock::new();
    *REOPEN.get_or_init(|| unsafe { RegisterWindowMessageW(w!("Parachute.Reopen")) })
}

/// Claims the app for this process. When Parachute is already running, asks
/// that one to come forward instead and returns false.
pub fn single_instance() -> bool {
    // Never closed: the claim lasts as long as the process.
    match unsafe { CreateMutexW(None, false, w!("Local\\Parachute.App")) } {
        Ok(_) if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS => true,
        Ok(_) => {
            // This process has the user's click, so it can lend the foreground.
            let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
            if let Err(e) = unsafe { PostMessageW(Some(HWND_BROADCAST), reopen_message(), WPARAM(0), LPARAM(0)) } {
                tracing::warn!("could not reach the running Parachute: {e}");
            }
            false
        }
        Err(e) => {
            tracing::warn!("could not check for another Parachute: {e}");
            true
        }
    }
}

/// Writes to the terminal Parachute was started from, if any. A program
/// built for the Windows subsystem gets no console of its own.
pub fn attach_console() {
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Brings `hwnd` to the front with the keyboard. Windows lets only the
/// process the user is working in take the foreground; joining its input for
/// a moment lends Parachute that right.
pub fn activate(hwnd: HWND) {
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        let ours = GetCurrentThreadId();
        let theirs = GetWindowThreadProcessId(GetForegroundWindow(), None);
        if theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool() {
            let _ = BringWindowToTop(hwnd);
            let raised = SetForegroundWindow(hwnd).as_bool();
            let _ = AttachThreadInput(ours, theirs, false);
            if raised {
                return;
            }
        }
    }
    tracing::warn!("Windows kept another window in front");
}

/// Keeps `hwnd` out of every screen capture, the model's included.
pub fn exclude_from_capture(hwnd: HWND) {
    if let Err(e) = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } {
        tracing::warn!("a Parachute window will show in screen captures: {e}");
    }
}

pub fn primary_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

/// The part of `monitor` not taken by the taskbar, in physical pixels, and
/// its scale: 1 at 96 DPI.
pub fn work_area(monitor: HMONITOR) -> Option<(RECT, f64)> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        tracing::warn!("could not read a display's bounds");
        return None;
    }
    let (mut x, mut y) = (0, 0);
    let scale = match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } {
        Ok(()) if x > 0 => f64::from(x) / 96.0,
        _ => 1.0,
    };
    Some((info.rcWork, scale))
}

/// Parachute's icon, `size` pixels square.
pub fn app_icon(size: u32) -> Option<HICON> {
    let image = image::load_from_memory_with_format(include_bytes!("../../brand/icon-512.png"), image::ImageFormat::Png)
        .map_err(|e| tracing::warn!("could not read the app icon: {e}"))
        .ok()?;
    let rgba = image::imageops::resize(&image.into_rgba8(), size, size, image::imageops::FilterType::Lanczos3);
    // The alpha channel decides; the mask only has to be the right size.
    let mask = vec![0u8; size.div_ceil(16) as usize * 2 * size as usize];
    let side = size as i32;
    unsafe { CreateIcon(None, side, side, 1, 32, mask.as_ptr(), bgra(rgba.as_raw()).as_ptr()) }
        .map_err(|e| tracing::warn!("could not make the app icon: {e}"))
        .ok()
}

/// RGBA pixels in the order Windows bitmaps keep them.
fn bgra(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [b, g, r, a]).collect()
}

fn local_data() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Parachute")
}

/// Where the log goes when there is no terminal: %LOCALAPPDATA%\Parachute\Logs.
pub fn log_dir() -> PathBuf {
    local_data().join("Logs")
}

/// Where Parachute keeps what it may write: %LOCALAPPDATA%\Parachute.
pub fn data_dir() -> PathBuf {
    local_data()
}

/// Opens a URL, a settings page or a file with the app the shell picks for it.
pub fn open(target: &str) -> anyhow::Result<()> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    // The shell may hand a URL to a COM handler; this balances its own
    // initialization and leaves a thread that already has one alone.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let result = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
    // ShellExecuteW reports failure as a value of 32 or less.
    anyhow::ensure!(result.0 as usize > 32, "could not open {target} (error {})", result.0 as usize);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_swap_red_and_blue_and_keep_alpha() {
        assert_eq!(bgra(&[1, 2, 3, 4, 5, 6, 7, 8]), [3, 2, 1, 4, 7, 6, 5, 8]);
    }

    #[test]
    fn the_icon_is_made_at_the_size_asked() {
        let icon = app_icon(32).expect("an icon");
        unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon) }.expect("destroy the icon");
    }

    #[test]
    fn files_go_under_local_app_data() {
        assert!(log_dir().ends_with("Parachute\\Logs"));
        assert!(data_dir().ends_with("Parachute"));
    }

    #[test]
    fn only_the_thread_that_prepared_is_the_main_thread() {
        MAIN_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        assert!(MainThread::new().is_some());
        assert!(std::thread::spawn(|| MainThread::new().is_none()).join().unwrap());
    }
}
