//! Windows: an icon in the notification area. A click on it opens the chat,
//! as the Dock icon does on macOS, and a right click shows the menu. Its
//! hidden window also hears a second launch of Parachute.

use std::cell::RefCell;
use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NIN_SELECT, NINF_KEY, NOTIFY_ICON_MESSAGE,
    NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DefWindowProcW, DestroyMenu, GetForegroundWindow, GetSystemMetrics, HICON, IsWindow, MF_SEPARATOR,
    MF_STRING, PostMessageW, RegisterWindowMessageW, SM_CXSMICON, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    WM_APP, WM_CONTEXTMENU, WM_NULL, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::listening_title;
use crate::app::{self, MainThread, WindowSpec};
use crate::geom::Point;

/// What the notification area tells the icon's window.
const ICON_EVENT: u32 = WM_APP + 10;
const ICON_ID: u32 = 1;
/// The icon chosen with the keyboard: Enter or Space.
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

const OPEN: usize = 1;
const LISTENING: usize = 2;
const SETTINGS: usize = 3;
const QUIT: usize = 4;

struct State {
    hwnd: HWND,
    icon: Option<HICON>,
    listening: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Sent to every window when Explorer starts again, which drops all icons.
fn taskbar_created() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

/// Puts Parachute in the notification area. Must run on the main thread.
pub fn install(_: MainThread) {
    let spec = WindowSpec {
        class: w!("ParachuteTray"),
        procedure: Some(tray_proc),
        ex_style: WS_EX_TOOLWINDOW,
        style: WS_POPUP,
        title: w!("Parachute"),
        ..Default::default()
    };
    let hwnd = match spec.create() {
        Ok(hwnd) => hwnd,
        Err(e) => return tracing::warn!("Parachute will have no icon in the notification area: {e:#}"),
    };
    taskbar_created();
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
    let state = State { hwnd, icon: app::app_icon(size), listening: true };
    notify(&state, NIM_ADD);
    STATE.with(|s| *s.borrow_mut() = Some(state));
}

fn notify(state: &State, action: NOTIFY_ICON_MESSAGE) {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: state.hwnd,
        uID: ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: ICON_EVENT,
        hIcon: state.icon.unwrap_or_default(),
        ..Default::default()
    };
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    for (to, from) in data.szTip.iter_mut().zip("Parachute".encode_utf16()) {
        *to = from;
    }
    if !unsafe { Shell_NotifyIconW(action, &data) }.as_bool() {
        return tracing::warn!(?action, "the notification area refused Parachute's icon");
    }
    // Version 4 reports clicks as NIN_SELECT and right clicks as WM_CONTEXTMENU.
    if action == NIM_ADD {
        let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
    }
}

/// A click on the icon, or Parachute launched again: Settings if it is
/// open, else the chat.
fn reopen() {
    if !crate::setup::raise() {
        crate::notch::summon();
    }
}

fn quit() -> ! {
    STATE.with(|s| {
        if let Some(state) = s.borrow().as_ref() {
            notify(state, NIM_DELETE);
        }
    });
    std::process::exit(0)
}

/// The menu's items, `None` for a separator. Every Parachute menu ends with
/// Pause Listening, Settings… and Quit.
fn entries(with_open: bool, listening: bool) -> Vec<Option<(usize, String)>> {
    let mut entries = Vec::new();
    if with_open {
        entries.push(Some((OPEN, "Open Parachute\tCtrl+Space".to_string())));
    }
    entries.push(Some((LISTENING, format!("{}\tCtrl+Shift+Space", listening_title(listening)))));
    entries.push(None);
    entries.push(Some((SETTINGS, "Settings…".to_string())));
    entries.push(None);
    entries.push(Some((QUIT, "Quit Parachute".to_string())));
    entries
}

/// Shows the menu with its top left at `x`, `y`, in physical screen pixels,
/// and does what was chosen.
fn show_menu(x: i32, y: i32, with_open: bool) {
    let Some((hwnd, listening)) = STATE.with(|s| s.borrow().as_ref().map(|s| (s.hwnd, s.listening))) else { return };
    let menu = match unsafe { CreatePopupMenu() } {
        Ok(menu) => menu,
        Err(e) => return tracing::warn!("could not make the menu: {e}"),
    };
    for entry in entries(with_open, listening) {
        let added = match entry {
            Some((id, title)) => unsafe { AppendMenuW(menu, MF_STRING, id, &HSTRING::from(title)) },
            None => unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) },
        };
        if let Err(e) = added {
            tracing::warn!("could not fill the menu: {e}");
        }
    }
    let previous = unsafe { GetForegroundWindow() };
    // A menu whose window is not in front stays open after a click elsewhere.
    app::activate(hwnd);
    let chosen = unsafe { TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, x, y, None, hwnd, None) }.0 as usize;
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
    match chosen {
        OPEN => crate::notch::summon(),
        SETTINGS => crate::setup::open_settings("general"),
        QUIT => quit(),
        _ => {
            if chosen == LISTENING {
                crate::notch::toggle_listening();
            }
            // Give the front back to the app the menu opened over.
            if previous != hwnd && unsafe { IsWindow(Some(previous)) }.as_bool() {
                app::activate(previous);
            }
        }
    }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == ICON_EVENT {
        match (lparam.0 & 0xffff) as u32 {
            NIN_SELECT | NIN_KEYSELECT => reopen(),
            // Version 4 puts where to show the menu in wParam.
            WM_CONTEXTMENU => show_menu(i32::from(wparam.0 as u16 as i16), i32::from((wparam.0 >> 16) as u16 as i16), true),
            _ => {}
        }
        return LRESULT(0);
    }
    if message == taskbar_created() {
        STATE.with(|s| {
            if let Some(state) = s.borrow().as_ref() {
                notify(state, NIM_ADD);
            }
        });
        return LRESULT(0);
    }
    if message == app::reopen_message() {
        reopen();
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Retitles Pause Listening. Callable from any thread.
pub fn listening_changed(listening: bool) {
    app::on_main(move || {
        STATE.with(|s| {
            if let Some(state) = s.borrow_mut().as_mut() {
                state.listening = listening;
            }
        })
    });
}

/// Shows Pause Listening, Settings… and Quit at `at`, in physical screen
/// pixels: the notch's ⋯ button.
pub fn pop_up(at: Point) {
    show_menu(at.x.round() as i32, at.y.round() as i32, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(entries: &[Option<(usize, String)>]) -> Vec<&str> {
        entries.iter().map(|e| e.as_ref().map_or("-", |(_, t)| t.as_str())).collect()
    }

    #[test]
    fn the_icon_menu_opens_the_chat_and_ends_like_every_menu() {
        assert_eq!(
            titles(&entries(true, true)),
            ["Open Parachute\tCtrl+Space", "Pause Listening\tCtrl+Shift+Space", "-", "Settings…", "-", "Quit Parachute"]
        );
    }

    #[test]
    fn the_notch_menu_offers_to_resume_while_paused() {
        let entries = entries(false, false);
        assert_eq!(titles(&entries), ["Resume Listening\tCtrl+Shift+Space", "-", "Settings…", "-", "Quit Parachute"]);
        assert_eq!(entries[0].as_ref().map(|(id, _)| *id), Some(LISTENING));
    }
}
