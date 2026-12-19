use std::cell::{Cell, OnceCell};
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, HOOKPROC, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSG,
    MSLLHOOKSTRUCT, SetWindowsHookExW, WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOWS_HOOK_ID, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
};

use super::{Modifiers, Watch};
use crate::control::{Control, SYNTHETIC_MARKER};

// Low-level hooks are called on the thread that installed them, with no
// context of their own, so each hook thread keeps its state here.
thread_local! {
    static WATCH: OnceCell<Watch> = const { OnceCell::new() };
    static SHORTCUTS: OnceCell<Shortcuts> = const { OnceCell::new() };
}

type Action = Box<dyn Fn() + Send>;

struct Shortcuts {
    modifiers: Vec<Modifiers>,
    fire: Sender<usize>,
    space_down: Cell<bool>,
}

/// Watches the user's physical input. Our own input is injected and carries
/// `SYNTHETIC_MARKER`, and is ignored; input other software injects counts as
/// the user's, as a remote-control session is.
pub fn spawn(control: Arc<Control>) {
    spawn_thread("takeover-hook", move || {
        WATCH.with(|w| {
            w.get_or_init(|| Watch::new(control));
        });
        run(&[(WH_MOUSE_LL, Some(watch_mouse)), (WH_KEYBOARD_LL, Some(watch_keys))], "the takeover hooks");
    });
}

/// Global shortcuts on the space bar, each a set of modifiers and what it
/// does. The key is kept from the app in front.
pub fn spawn_shortcuts(shortcuts: Vec<(impl Into<Modifiers>, Box<dyn Fn() + Send>)>) {
    let (modifiers, actions): (Vec<Modifiers>, Vec<Action>) =
        shortcuts.into_iter().map(|(m, f)| (m.into(), f)).unzip();
    let (fire, fired) = mpsc::channel::<usize>();
    // Windows silently removes a low-level hook that keeps it waiting, so
    // the shortcuts run on a thread of their own.
    spawn_thread("shortcuts", move || {
        for i in fired {
            actions[i]();
        }
    });
    spawn_thread("shortcut-hook", move || {
        SHORTCUTS.with(|s| {
            s.get_or_init(|| Shortcuts { modifiers, fire, space_down: Cell::new(false) });
        });
        run(&[(WH_KEYBOARD_LL, Some(shortcut_keys))], "the Control-Space shortcuts");
    });
}

fn spawn_thread(name: &str, body: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(body) {
        tracing::error!("could not start the {name} thread: {e}");
    }
}

/// Installs low-level hooks on the current thread and pumps its messages,
/// which is where Windows calls them, until the process ends.
fn run(hooks: &[(WINDOWS_HOOK_ID, HOOKPROC)], what: &str) {
    let module = unsafe { GetModuleHandleW(None) }
        .inspect_err(|e| tracing::warn!("no module handle for {what}: {e}"))
        .ok()
        .map(HINSTANCE::from);
    let mut installed = 0;
    for &(id, hook) in hooks {
        match unsafe { SetWindowsHookExW(id, hook, module, 0) } {
            Ok(_) => installed += 1,
            Err(e) => tracing::error!("could not install {what} ({id:?}): {e}"),
        }
    }
    if installed == 0 {
        return;
    }
    let mut msg = MSG::default();
    loop {
        match unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 {
            0 => return,
            -1 => {
                tracing::warn!("the message loop for {what} failed: {}", windows::core::Error::from_thread());
                return;
            }
            _ => {}
        }
    }
}

fn ours(injected: bool, extra: usize) -> bool {
    injected && extra == SYNTHETIC_MARKER as usize
}

fn is_user_mouse(message: u32) -> bool {
    matches!(
        message,
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
    )
}

fn key_down(message: u32) -> Option<bool> {
    match message {
        WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
        WM_KEYUP | WM_SYSKEYUP => Some(false),
        _ => None,
    }
}

fn notice(escape: bool) {
    WATCH.with(|w| {
        if let Some(w) = w.get() {
            w.noticed(escape);
        }
    });
}

unsafe extern "system" fn watch_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && is_user_mouse(wparam.0 as u32) {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if !ours(info.flags & LLMHF_INJECTED != 0, info.dwExtraInfo) {
            notice(false);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn watch_keys(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && key_down(wparam.0 as u32) == Some(true) {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if !ours(info.flags.contains(LLKHF_INJECTED), info.dwExtraInfo) {
            notice(info.vkCode == VK_ESCAPE.0 as u32);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn shortcut_keys(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && let Some(down) = key_down(wparam.0 as u32)
    {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.vkCode == VK_SPACE.0 as u32
            && !ours(info.flags.contains(LLKHF_INJECTED), info.dwExtraInfo)
            && SHORTCUTS.with(|s| s.get().is_some_and(|s| s.pressed(down)))
        {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

impl Shortcuts {
    /// Whether a press of the space bar is a shortcut, which it fires. Held
    /// keys repeat their key-down, and only the first counts.
    fn pressed(&self, down: bool) -> bool {
        if !fresh_press(&self.space_down, down) {
            return false;
        }
        let held = held();
        let Some(i) = self.modifiers.iter().position(|m| *m == held) else {
            return false;
        };
        if let Err(e) = self.fire.send(i) {
            tracing::warn!("the shortcut thread is gone: {e}");
        }
        true
    }
}

fn fresh_press(space_down: &Cell<bool>, down: bool) -> bool {
    let was_down = space_down.replace(down);
    down && !was_down
}

fn held() -> Modifiers {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } < 0;
    [
        (VK_CONTROL, Modifiers::CTRL),
        (VK_SHIFT, Modifiers::SHIFT),
        (VK_MENU, Modifiers::ALT),
        (VK_LWIN, Modifiers::META),
        (VK_RWIN, Modifiers::META),
    ]
    .into_iter()
    .filter(|&(vk, _)| down(vk))
    .fold(Modifiers::default(), |held, (_, m)| held | m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_marked_injections_are_ours() {
        let marker = SYNTHETIC_MARKER as usize;
        assert!(ours(true, marker));
        assert!(!ours(true, 0), "another program's injected input is the user's");
        assert!(!ours(false, marker), "hardware input is the user's whatever it carries");
        assert!(!ours(false, 0));
    }

    #[test]
    fn moves_presses_and_wheels_count_as_the_user() {
        for m in [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_RBUTTONDOWN, WM_MBUTTONDOWN, WM_XBUTTONDOWN, WM_MOUSEWHEEL, WM_MOUSEHWHEEL] {
            assert!(is_user_mouse(m), "{m:#x}");
        }
        for m in [WM_LBUTTONDOWN + 1, WM_RBUTTONDOWN + 1, WM_KEYDOWN] {
            assert!(!is_user_mouse(m), "{m:#x}");
        }
    }

    #[test]
    fn key_messages_read_as_down_or_up() {
        assert_eq!(key_down(WM_KEYDOWN), Some(true));
        assert_eq!(key_down(WM_SYSKEYDOWN), Some(true));
        assert_eq!(key_down(WM_KEYUP), Some(false));
        assert_eq!(key_down(WM_SYSKEYUP), Some(false));
        assert_eq!(key_down(WM_MOUSEMOVE), None);
    }

    #[test]
    fn a_held_space_fires_once() {
        let space = Cell::new(false);
        assert!(fresh_press(&space, true));
        assert!(!fresh_press(&space, true), "auto-repeat");
        assert!(!fresh_press(&space, true), "auto-repeat");
        assert!(!fresh_press(&space, false));
        assert!(fresh_press(&space, true));
        assert!(!fresh_press(&space, false));
        assert!(!fresh_press(&space, false), "a stray key-up");
        assert!(fresh_press(&space, true));
    }
}
