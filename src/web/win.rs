//! Windows: pages in WebView2, filling the window they are made in. They post
//! with `chrome.webview.postMessage`; messages are handled from the main
//! thread's loop rather than inside WebView2's event.

use std::num::NonZeroIsize;
use std::rc::Rc;

use anyhow::anyhow;
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use serde_json::Value;
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONERROR, MB_YESNO, MessageBoxW, SW_SHOWNORMAL};
use windows::core::{HSTRING, PCWSTR, w};
use wry::{WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

use super::{Outbox, assemble, parse};

/// Where to get the WebView2 Runtime, for a machine without it.
const RUNTIME_PAGE: &str = "https://developer.microsoft.com/microsoft-edge/webview2/#download-section";

/// What shows behind a page where it draws nothing.
pub enum Backdrop {
    /// The window's own pixels: transparent, for the notch.
    Clear,
    Opaque(u8, u8, u8),
}

/// The window a page fills, as wry asks for it.
struct Parent(HWND);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.0.0 as isize).ok_or(HandleError::Unavailable)?;
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(hwnd))) })
    }
}

/// A page and the messages waiting for it to load.
pub struct Page {
    view: WebView,
    outbox: Outbox,
}

impl Page {
    /// A web view filling `parent` and following its size, showing `html`,
    /// which calls `on_message` with every message it posts. Main thread only.
    pub fn new(parent: HWND, html: &str, backdrop: Backdrop, focused: bool, on_message: impl Fn(&Value) + 'static) -> anyhow::Result<Self> {
        let on_message: Rc<dyn Fn(&Value)> = Rc::new(on_message);
        // Next to the executable, the default, may not be writable.
        let data = crate::app::data_dir().join("WebView2");
        if let Err(e) = std::fs::create_dir_all(&data) {
            tracing::warn!("could not make WebView2's folder: {e}");
        }
        let mut context = WebContext::new(Some(data));
        let builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_html(assemble(html))
            .with_devtools(cfg!(debug_assertions))
            .with_focused(focused)
            // Reload would wipe the page's state; copy and paste still work.
            .with_browser_accelerator_keys(false)
            .with_ipc_handler(move |request| {
                if let Some(message) = parse(request.body()) {
                    let on_message = on_message.clone();
                    crate::app::later(move || on_message(&message));
                }
            });
        let builder = match backdrop {
            Backdrop::Clear => builder.with_transparent(true),
            Backdrop::Opaque(r, g, b) => builder.with_background_color((r, g, b, 255)),
        };
        let view = builder.build(&Parent(parent)).map_err(|e| anyhow!("create a WebView2 page: {e}"))?;
        Ok(Self { view, outbox: Outbox::default() })
    }

    /// Delivers `message` now, or once the page is ready. Level updates are
    /// only worth anything live, so they are never held.
    pub fn send(&mut self, message: &Value) {
        if let Some(script) = self.outbox.send(message) {
            self.evaluate(&script);
        }
    }

    /// The page has loaded; deliver what it missed.
    pub fn opened(&mut self) {
        for script in self.outbox.opened() {
            self.evaluate(&script);
        }
    }

    fn evaluate(&self, script: &str) {
        if let Err(e) = self.view.evaluate_script(script) {
            tracing::warn!("could not message a page: {e}");
        }
    }
}

/// Whether the WebView2 Runtime is installed, read where Microsoft says to
/// look: per machine, either registry view, or per user. A runtime named in
/// the environment is taken on trust.
fn runtime_installed() -> bool {
    if std::env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER").is_some() {
        return true;
    }
    const CLIENT: &str = "Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
    let places: [(HKEY, String); 3] = [
        (HKEY_LOCAL_MACHINE, format!("SOFTWARE\\WOW6432Node\\{CLIENT}")),
        (HKEY_LOCAL_MACHINE, format!("SOFTWARE\\{CLIENT}")),
        (HKEY_CURRENT_USER, format!("Software\\{CLIENT}")),
    ];
    places.iter().any(|(root, key)| registry_text(*root, key, "pv").is_some_and(|v| runtime_version_present(&v)))
}

/// A version Microsoft's updater writes once the runtime is in place.
fn runtime_version_present(version: &str) -> bool {
    !version.is_empty() && version != "0.0.0.0"
}

fn registry_text(root: HKEY, key: &str, value: &str) -> Option<String> {
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut buffer = [0u16; 64];
    let mut size = size_of_val(&buffer) as u32;
    let status = unsafe { RegGetValueW(root, &key, &value, RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut size)) };
    (status == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buffer[..(size as usize / 2).saturating_sub(1)]))
}

/// Stops here, with a message saying what to install, when the WebView2
/// Runtime that Parachute's windows need is missing.
pub fn ensure_runtime() -> anyhow::Result<()> {
    if runtime_installed() {
        return Ok(());
    }
    let text = HSTRING::from(format!(
        "Parachute needs the Microsoft Edge WebView2 Runtime, which isn't installed on this PC.\n\n\
         Get the Evergreen Bootstrapper from {RUNTIME_PAGE}, run it, then open Parachute again.\n\n\
         Open the download page now?"
    ));
    let answer = unsafe { MessageBoxW(None, &text, w!("Parachute"), MB_YESNO | MB_ICONERROR) };
    if answer == IDYES {
        open_url(RUNTIME_PAGE);
    }
    Err(anyhow!("the WebView2 Runtime is not installed; get it from {RUNTIME_PAGE}"))
}

/// Opens `url` in the default browser.
pub fn open_url(url: &str) {
    let result = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    // Anything above 32 is success.
    if result.0 as usize <= 32 {
        tracing::warn!(url, code = result.0 as usize, "could not open a link");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placeholder_version_is_not_an_installed_runtime() {
        assert!(runtime_version_present("131.0.2903.70"));
        assert!(!runtime_version_present(""));
        assert!(!runtime_version_present("0.0.0.0"));
    }

    #[test]
    fn a_missing_registry_value_reads_as_none() {
        assert_eq!(registry_text(HKEY_CURRENT_USER, "Software\\Parachute\\No Such Key", "pv"), None);
    }
}
