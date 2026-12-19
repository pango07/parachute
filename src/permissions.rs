//! The privacy permissions Parachute needs: whether each is granted, asking
//! for it, and opening its page in the system's settings.

#[cfg(target_os = "macos")] mod mac;
#[cfg(target_os = "macos")] pub use mac::*;
#[cfg(windows)] mod win;
#[cfg(windows)] pub use win::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Seeing the screen.
    Screen,
    /// Clicking, typing and reading controls.
    Accessibility,
    Microphone,
    /// Noticing the user's own mouse and keys, so they can take over.
    Input,
}

impl Permission {
    pub const ALL: [Permission; 4] = [Permission::Screen, Permission::Accessibility, Permission::Microphone, Permission::Input];

    pub fn name(self) -> &'static str {
        match self {
            Permission::Screen => "screen",
            Permission::Accessibility => "accessibility",
            Permission::Microphone => "microphone",
            Permission::Input => "input",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }
}
