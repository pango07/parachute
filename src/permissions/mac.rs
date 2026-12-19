//! The macOS privacy permissions, in System Settings → Privacy & Security.

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_app_kit::NSWorkspace;
use objc2_avf_audio::{AVAudioApplication, AVAudioApplicationRecordPermission};
use objc2_foundation::{NSString, NSURL};

use super::Permission;

unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
}

impl Permission {
    pub fn granted(self) -> bool {
        match self {
            Permission::Screen => unsafe { CGPreflightScreenCaptureAccess() },
            Permission::Accessibility => crate::ax::is_trusted(false),
            Permission::Microphone => {
                let permission = unsafe { AVAudioApplication::sharedInstance().recordPermission() };
                permission == AVAudioApplicationRecordPermission::Granted
            }
            Permission::Input => unsafe { CGPreflightListenEventAccess() },
        }
    }

    /// Shows the system prompt where there is one. macOS only prompts once;
    /// after that the switch is in System Settings.
    pub fn request(self) {
        match self {
            Permission::Screen => {
                unsafe { CGRequestScreenCaptureAccess() };
            }
            Permission::Accessibility => {
                crate::ax::is_trusted(true);
            }
            Permission::Microphone => {
                let done = RcBlock::new(|_: Bool| {});
                unsafe { AVAudioApplication::requestRecordPermissionWithCompletionHandler(&done) };
            }
            Permission::Input => {
                unsafe { CGRequestListenEventAccess() };
            }
        }
    }

    pub fn open_settings(self) {
        let pane = match self {
            Permission::Screen => "Privacy_ScreenCapture",
            Permission::Accessibility => "Privacy_Accessibility",
            Permission::Microphone => "Privacy_Microphone",
            Permission::Input => "Privacy_ListenEvent",
        };
        let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }
}

/// The app bundle this process runs from, if it was launched from one.
pub fn bundle() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bundle = exe.parent()?.parent()?.parent()?;
    (bundle.extension()? == "app").then(|| bundle.to_path_buf())
}

/// Opens a fresh copy of the app once this one has quit. Screen Recording,
/// once allowed, only takes effect in a new process. Returns false when not
/// running from an app bundle, where there is nothing to reopen.
pub fn relaunch() -> bool {
    let Some(bundle) = bundle() else { return false };
    let spawned = std::process::Command::new("/bin/sh")
        .args(["-c", r#"sleep 0.8; /usr/bin/open "$0""#])
        .arg(bundle)
        .spawn();
    if spawned.is_err() {
        return false;
    }
    std::process::exit(0)
}
