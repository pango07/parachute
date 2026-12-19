//! Windows asks for no grant to see the screen, read controls through UI
//! Automation or watch the user's input. The microphone is the one switch,
//! in Settings → Privacy & security → Microphone.

use std::os::windows::process::CommandExt as _;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use super::Permission;

const MICROPHONE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

impl Permission {
    pub fn granted(self) -> bool {
        match self {
            Permission::Microphone => microphone_allowed(&[
                consent(HKEY_LOCAL_MACHINE, MICROPHONE),
                consent(HKEY_CURRENT_USER, MICROPHONE),
                consent(HKEY_CURRENT_USER, &format!(r"{MICROPHONE}\NonPackaged")),
            ]),
            Permission::Screen | Permission::Accessibility | Permission::Input => true,
        }
    }

    /// Windows has no prompt for a desktop app, so this opens the page with
    /// the switch instead.
    pub fn request(self) {
        if !self.granted() {
            self.open_settings();
        }
    }

    pub fn open_settings(self) {
        let page = match self {
            Permission::Microphone => "ms-settings:privacy-microphone",
            Permission::Screen | Permission::Accessibility | Permission::Input => "ms-settings:privacy",
        };
        open(page);
    }
}

/// Microphone access is on unless a switch on the way is off: for the whole
/// PC, for this user, or for desktop apps. A switch never touched is on.
fn microphone_allowed(switches: &[Option<String>]) -> bool {
    !switches.iter().flatten().any(|value| value.eq_ignore_ascii_case("Deny"))
}

/// The `Value` of a capability consent key: `Allow` or `Deny`.
fn consent(root: HKEY, key: &str) -> Option<String> {
    let mut buffer = [0u16; 32];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    let status = unsafe { RegGetValueW(root, &HSTRING::from(key), w!("Value"), RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size)) };
    if status.is_err() {
        return None;
    }
    let units = &buffer[..(size as usize / 2).min(buffer.len())];
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    Some(String::from_utf16_lossy(&units[..end]))
}

fn open(target: &str) {
    // The shell may hand a URL to a COM handler; this balances its own
    // initialization and leaves a thread that already has one alone.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let result = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
    // ShellExecuteW reports failure as a value of 32 or less.
    if result.0 as usize <= 32 {
        tracing::warn!("could not open {target} (error {})", result.0 as usize);
    }
}

/// The program this process runs from.
pub fn bundle() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok()
}

/// Starts a fresh copy of the program once this one has quit, and quits.
/// Returns false when the program cannot be found or started.
pub fn relaunch() -> bool {
    let Some(exe) = bundle() else { return false };
    // cmd waits about a second, so this copy is gone before the next starts.
    let spawned = std::process::Command::new("cmd.exe")
        .raw_arg(format!(r#"/D /C ping -n 2 127.0.0.1 >NUL & start "" "{}""#, exe.display()))
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn();
    if spawned.is_err() {
        return false;
    }
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_microphone_is_allowed_unless_a_switch_denies_it() {
        let allow = || Some("Allow".to_string());
        let deny = || Some("Deny".to_string());
        assert!(microphone_allowed(&[allow(), allow(), allow()]));
        assert!(microphone_allowed(&[None, None, None]));
        assert!(microphone_allowed(&[None, allow(), None]));
        assert!(!microphone_allowed(&[deny(), allow(), allow()]));
        assert!(!microphone_allowed(&[allow(), deny(), allow()]));
        assert!(!microphone_allowed(&[allow(), allow(), Some("deny".into())]));
    }

    #[test]
    fn only_the_microphone_can_be_missing() {
        for p in [Permission::Screen, Permission::Accessibility, Permission::Input] {
            assert!(p.granted(), "{p:?}");
        }
    }

    #[test]
    fn the_program_is_its_own_bundle() {
        assert_eq!(bundle(), std::env::current_exe().ok());
    }
}
