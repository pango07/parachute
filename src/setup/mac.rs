//! macOS: an NSWindow with a transparent title bar, the page filling it.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSScreen, NSView, NSWindow, NSWindowStyleMask,
    NSWindowTitleVisibility, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSString, NSURL};

use crate::web::Page;

pub(super) type Window = Retained<NSWindow>;

const SIZE: CGSize = CGSize { width: super::SIZE.0, height: super::SIZE.1 };
/// The strip along the top that drags the window; the page would take it.
const GRIP: f64 = 30.0;

/// Creates the setup window and its page, and shows them in front.
pub(super) fn create(mtm: MainThreadMarker) -> Option<(Window, Page)> {
    bring_forward(mtm);
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::FullSizeContentView;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            CGRect::new(CGPoint::ZERO, SIZE),
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Set up Parachute"));
    window.setTitlebarAppearsTransparent(true);
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    window.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(0.118, 0.11, 0.11, 1.0)));

    let bounds = CGRect::new(CGPoint::ZERO, SIZE);
    let root = NSView::initWithFrame(NSView::alloc(mtm), bounds);
    let page = Page::new(mtm, bounds, include_str!("../ui/setup.html"), super::received);
    page.view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    root.addSubview(&page.view);
    let grip = NSView::initWithFrame(NSView::alloc(mtm), CGRect::new(CGPoint::new(0.0, SIZE.height - GRIP), CGSize::new(SIZE.width, GRIP)));
    grip.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin);
    root.addSubview(&grip);
    window.setContentView(Some(&root));
    window.setMovableByWindowBackground(true);
    center(mtm, &window);
    window.makeKeyAndOrderFront(None);
    window.orderFrontRegardless();

    Some((window, page))
}

pub(super) fn raise_window(mtm: MainThreadMarker, window: &Window) {
    bring_forward(mtm);
    window.makeKeyAndOrderFront(None);
    window.orderFrontRegardless();
}

pub(super) fn hide(window: &Window) {
    window.orderOut(None);
}

pub(super) fn is_visible(window: &Window) -> bool {
    window.isVisible()
}

pub(super) fn open_url(url: &str) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// In the middle of the screen below the menu bar. AppKit's `center` sets
/// windows high, where the title bar can end up under the open notch.
fn center(mtm: MainThreadMarker, window: &NSWindow) {
    let Some(visible) = NSScreen::mainScreen(mtm).map(|s| s.visibleFrame()) else { return window.center() };
    let size = window.frame().size;
    let x = visible.origin.x + (visible.size.width - size.width) / 2.0;
    let y = visible.origin.y + ((visible.size.height - size.height) / 2.0).max(0.0);
    window.setFrameOrigin(CGPoint::new(x, y));
}

/// A menu bar app is never active on its own, and `activate` only asks; a
/// window shown without taking the front would open behind the user's.
fn bring_forward(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
}
