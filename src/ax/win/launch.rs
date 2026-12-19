//! Opening an app by name: the Start Menu's shortcuts and the apps the shell
//! lists, Store apps included, matched the way a name is spoken or typed.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId, GetProcessId};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC,
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsIconic,
    SetForegroundWindow, ShowWindow, ASFW_ANY, GWL_EXSTYLE, GW_OWNER, SW_RESTORE, SW_SHOWNORMAL, WS_EX_TOOLWINDOW,
};

use super::{app_name, app_pid, process_path, top_windows, window_pid, window_title};

/// How long a launched app has to show a window.
const SHOW_WAIT: Duration = Duration::from_secs(6);
/// How long to wait for a new window before looking for one already open.
const NEW_WINDOW_WAIT: Duration = Duration::from_millis(1500);
/// How deep the Start Menu's folders are searched.
const SHORTCUT_DEPTH: usize = 4;

#[derive(Debug)]
struct App {
    name: String,
    /// What the shell opens: a shortcut's path, or `shell:AppsFolder\<id>`.
    target: String,
}

/// Opens the app whose name best matches `name` and brings it forward; the
/// name it was found by.
pub fn open_app(name: &str) -> anyhow::Result<String> {
    let query = name.trim().to_string();
    anyhow::ensure!(!query.is_empty(), "say which app to open");
    // The shell wants a single-threaded apartment, which the caller's thread
    // may not be, so it gets a thread of its own.
    std::thread::spawn(move || in_sta(|| launch(&query))).join().map_err(|_| anyhow!("opening {name} failed"))?
}

fn in_sta<T>(f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok()?;
    let out = f();
    unsafe { CoUninitialize() };
    out
}

fn launch(query: &str) -> anyhow::Result<String> {
    let apps = installed();
    let app = best(&apps, query).ok_or_else(|| anyhow!("Unable to find an application named '{query}'"))?;
    let before = app_windows();
    let pid = shell_execute(&app.target)?;
    bring_forward(app, pid, &before);
    Ok(app.name.clone())
}

fn installed() -> Vec<App> {
    let mut apps = Vec::new();
    for root in ["ProgramData", "AppData"].into_iter().filter_map(std::env::var_os) {
        shortcuts(&Path::new(&root).join(r"Microsoft\Windows\Start Menu\Programs"), 0, &mut apps);
    }
    if let Err(e) = apps_folder(&mut apps) {
        tracing::warn!("could not list the shell's apps: {e}");
    }
    apps.retain(|a| !a.name.to_lowercase().contains("uninstall"));
    apps
}

fn shortcuts(dir: &Path, depth: usize, out: &mut Vec<App>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for path in entries.flatten().map(|e| e.path()) {
        if path.is_dir() {
            if depth < SHORTCUT_DEPTH {
                shortcuts(&path, depth + 1, out);
            }
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && let Some(stem) = path.file_stem()
        {
            out.push(App { name: stem.to_string_lossy().into_owned(), target: path.to_string_lossy().into_owned() });
        }
    }
}

/// Everything in Start's app list, including Store apps that have no shortcut.
fn apps_folder(out: &mut Vec<App>) -> windows::core::Result<()> {
    let folder: IShellItem = unsafe { SHCreateItemFromParsingName(w!("shell:AppsFolder"), None) }?;
    let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems) }?;
    loop {
        let mut next = [None];
        let mut fetched = 0u32;
        unsafe { items.Next(&mut next, Some(&mut fetched)) }?;
        let [Some(item)] = next else { break };
        if fetched == 0 {
            break;
        }
        if let (Some(name), Some(id)) = (display_name(&item, SIGDN_NORMALDISPLAY), display_name(&item, SIGDN_PARENTRELATIVEPARSING)) {
            out.push(App { name, target: format!(r"shell:AppsFolder\{id}") });
        }
    }
    Ok(())
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    let raw = unsafe { item.GetDisplayName(kind) }.ok()?;
    let name = unsafe { raw.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(raw.0 as *const _)) };
    name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty())
}

/// How strongly a match counts: exact, a whole word, then a prefix. Looser
/// matches would open the wrong app.
fn tier(score: i32) -> Option<u8> {
    match score {
        100.. => Some(3),
        80.. => Some(2),
        70.. => Some(1),
        _ => None,
    }
}

/// The app `query` names: the strongest match, and among equals the shortest
/// name, which says least besides what was asked for.
fn best<'a>(apps: &'a [App], query: &str) -> Option<&'a App> {
    apps.iter()
        .filter_map(|a| Some((tier(crate::text_match::score(&a.name, query)?)?, a)))
        .min_by(|(ta, a), (tb, b)| tb.cmp(ta).then(a.name.chars().count().cmp(&b.name.chars().count())))
        .map(|(_, a)| a)
}

/// Opens `target` as the shell would on a double-click; the new process,
/// when the shell says which it is.
fn shell_execute(target: &str) -> anyhow::Result<Option<u32>> {
    let file = HSTRING::from(target);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // Lets the app take the foreground, when this process holds it to give.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| anyhow!("could not open {target}: {}", e.message()))?;
    if info.hProcess.is_invalid() {
        return Ok(None);
    }
    let pid = unsafe { GetProcessId(info.hProcess) };
    let _ = unsafe { CloseHandle(info.hProcess) };
    Ok((pid != 0).then_some(pid))
}

/// Windows that stand for an app: shown, unowned, not tool palettes, titled.
fn app_windows() -> Vec<HWND> {
    let own = std::process::id();
    top_windows()
        .into_iter()
        .filter(|&w| unsafe { GetWindow(w, GW_OWNER) }.map_or(true, |owner| owner.is_invalid()))
        .filter(|&w| unsafe { GetWindowLongW(w, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0 == 0)
        .filter(|&w| window_pid(w) != own && !window_title(w).is_empty())
        .collect()
}

/// Whether `hwnd` is a window of the app called `name`.
fn named(hwnd: HWND, name: &str) -> bool {
    let name = name.to_lowercase();
    let by_exe = process_path(app_pid(hwnd)).is_some_and(|exe| app_name(&exe).to_lowercase() == name);
    by_exe || window_title(hwnd).to_lowercase().ends_with(&name)
}

/// Waits for the app's window and brings it in front: the launched process's
/// own, else one that was not there before (the app was already running, or
/// is a Store app the shell started), else one already open under its name.
fn bring_forward(app: &App, pid: Option<u32>, before: &[HWND]) {
    let started = Instant::now();
    loop {
        let windows = app_windows();
        let launched = windows
            .iter()
            .find(|&&w| pid.is_some_and(|p| window_pid(w) == p))
            .or_else(|| windows.iter().find(|w| !before.contains(w)))
            .or_else(|| (started.elapsed() > NEW_WINDOW_WAIT).then(|| windows.iter().find(|&&w| named(w, &app.name))).flatten());
        if let Some(&w) = launched {
            activate(w, &app.name);
            return;
        }
        if started.elapsed() > SHOW_WAIT {
            tracing::warn!(app = app.name, "opened, but no window of it appeared to bring forward");
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Windows gives the foreground only to a process that holds it, or that
/// received the last input. Failing that, sharing the foreground thread's
/// input state lets this thread hand it over.
fn activate(hwnd: HWND, name: &str) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        if GetForegroundWindow() == hwnd || SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        let front = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let me = GetCurrentThreadId();
        if front != 0 && front != me && AttachThreadInput(me, front, true).as_bool() {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(me, front, false);
        }
        if GetForegroundWindow() != hwnd {
            tracing::warn!(app = name, "Windows kept the app behind the window in front");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps(names: &[&str]) -> Vec<App> {
        names.iter().map(|n| App { name: n.to_string(), target: format!("{n}.lnk") }).collect()
    }

    fn pick(names: &[&str], query: &str) -> Option<String> {
        best(&apps(names), query).map(|a| a.name.clone())
    }

    #[test]
    fn an_exact_name_wins() {
        assert_eq!(pick(&["WordPad", "Word"], "word").as_deref(), Some("Word"));
        assert_eq!(pick(&["Notepad++", "Notepad"], "Notepad").as_deref(), Some("Notepad"));
    }

    #[test]
    fn a_word_of_the_name_picks_the_shortest_name_holding_it() {
        assert_eq!(pick(&["Chrome Remote Desktop", "Google Chrome"], "chrome").as_deref(), Some("Google Chrome"));
        assert_eq!(pick(&["Microsoft Edge Dev", "Microsoft Edge"], "edge").as_deref(), Some("Microsoft Edge"));
        assert_eq!(pick(&["Visual Studio Code"], "code").as_deref(), Some("Visual Studio Code"));
    }

    #[test]
    fn a_prefix_is_enough_but_a_fragment_is_not() {
        assert_eq!(pick(&["Calculator"], "calc").as_deref(), Some("Calculator"));
        assert_eq!(pick(&["Word"], "ord"), None);
        assert_eq!(pick(&["Calculator"], "spotify"), None);
        assert_eq!(pick(&[], "anything"), None);
    }

    #[test]
    fn a_whole_word_beats_a_prefix() {
        assert_eq!(pick(&["Outlookish", "Microsoft Outlook"], "outlook").as_deref(), Some("Microsoft Outlook"));
    }

    #[test]
    fn match_strength_tiers() {
        assert_eq!(tier(100), Some(3));
        assert_eq!(tier(85), Some(2));
        assert_eq!(tier(80), Some(2));
        assert_eq!(tier(70), Some(1));
        assert_eq!(tier(50), None);
    }
}
