//! macOS: a borderless, non-activating NSPanel over the notch.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplicationActivationOptions, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSEvent, NSPanel,
    NSPopUpMenuWindowLevel, NSResponder, NSScreen, NSStatusBar, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use serde_json::json;

use super::{DRAWN_NOTCH_WIDTH, PILL_EXTRA, with_state};
use crate::geom::Point;
use crate::web::Page;

pub(super) struct Panel {
    panel: Retained<NSPanel>,
    screen: CGRect,
}

define_class!(
    /// A borderless panel cannot take the keyboard unless it says it can,
    /// and the request field needs it.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ParachuteNotchPanel"]
    struct NotchPanel;

    impl NotchPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

pub(super) fn resize(s: &mut Panel, w: f64, h: f64) {
    let origin = CGPoint::new(s.screen.origin.x + (s.screen.size.width - w) / 2.0, s.screen.origin.y + s.screen.size.height - h);
    s.panel.setFrame_display(CGRect::new(origin, CGSize::new(w, h)), true);
}

/// A point in the page, from its top left, in screen coordinates.
pub(super) fn page_to_screen(s: &Panel, x: f64, y: f64) -> Point {
    let frame = s.panel.frame();
    Point::new(frame.origin.x + x, frame.origin.y + frame.size.height - y)
}

/// AppKit makes the panel key itself when the request field is clicked.
pub(super) fn take_keyboard(_: &mut Panel) {}

/// Hands the keyboard back to the app the agent works in. A non-activating
/// panel takes key focus without activating Parachute, so the agent's
/// keystrokes would otherwise land in the notch.
pub(super) fn release_focus() {
    // Taking the panel off screen for a moment is what moves key status back
    // to the front app; activating that app again does not, as it is still
    // active.
    with_state(|s| {
        if s.panel.panel.isKeyWindow() {
            s.panel.panel.orderOut(None);
            s.panel.panel.orderFrontRegardless();
        }
    });
    let workspace = NSWorkspace::sharedWorkspace();
    if let Some(front) = workspace.frontmostApplication()
        && front.processIdentifier() != std::process::id() as i32
    {
        front.activateWithOptions(NSApplicationActivationOptions::empty());
    }
}

/// The notch's width and height in points, and whether the screen has one.
fn notch_of(screen: &NSScreen) -> (f64, f64, bool) {
    let top = screen.safeAreaInsets().top;
    if top > 0.0 {
        let (left, right) = (screen.auxiliaryTopLeftArea(), screen.auxiliaryTopRightArea());
        return (screen.frame().size.width - left.size.width - right.size.width, top, true);
    }
    (DRAWN_NOTCH_WIDTH, NSStatusBar::systemStatusBar().thickness(), false)
}

/// Creates the notch's panel and page on the main display and shows it.
pub(super) fn create(mtm: MainThreadMarker) -> Option<(Panel, Page)> {
    let screens = NSScreen::screens(mtm);
    let screen = screens.firstObject().expect("a display");
    let (notch_width, notch_height, has_notch) = notch_of(&screen);
    let frame = screen.frame();
    let size = CGSize::new(notch_width + PILL_EXTRA, notch_height);

    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<NotchPanel> = unsafe {
        msg_send![NotchPanel::alloc(mtm), initWithContentRect: CGRect::new(CGPoint::ZERO, size), styleMask: style,
            backing: NSBackingStoreType::Buffered, defer: false]
    };
    let panel = Retained::into_super(panel);
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setFloatingPanel(true);
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setHidesOnDeactivate(false);
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );

    let mut page = Page::new(mtm, CGRect::new(CGPoint::ZERO, size), include_str!("../ui/notch.html"), super::received);
    page.view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    panel.setContentView(Some(&page.view));
    page.send(&json!({"t": "geometry", "notchWidth": notch_width, "notchHeight": notch_height, "hasNotch": has_notch}));

    let mut panel = Panel { panel, screen: frame };
    resize(&mut panel, size.width, size.height);
    panel.panel.orderFrontRegardless();
    Some((panel, page))
}

pub(super) fn pointer_inside(s: &Panel) -> bool {
    let p = NSEvent::mouseLocation();
    let f = s.panel.frame();
    p.x >= f.origin.x && p.x <= f.origin.x + f.size.width && p.y >= f.origin.y && p.y <= f.origin.y + f.size.height
}

pub(super) fn summon(s: &mut Panel) {
    s.panel.makeKeyAndOrderFront(None);
}
