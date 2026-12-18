//! Parachute's presence: a Dock icon that opens the chat, the app and Edit
//! menus, and a menu bar item. The menu bar item alone is not enough: on a
//! full menu bar macOS hides the newest items behind the notch.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AllocAnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSEventModifierFlags, NSImage, NSMenu, NSMenuItem,
    NSScreen, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSData, NSString};


struct State {
    _item: Retained<NSStatusItem>,
    target: Retained<Target>,
    /// The Pause Listening items, retitled when listening changes.
    listening_items: Vec<Retained<NSMenuItem>>,
    listening: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ParachuteMenuTarget"]
    struct Target;

    impl Target {
        #[unsafe(method(openChat:))]
        fn open_chat(&self, _sender: Option<&AnyObject>) {
            crate::notch::summon();
        }

        #[unsafe(method(toggleListening:))]
        fn toggle_listening(&self, _sender: Option<&AnyObject>) {
            crate::notch::toggle_listening();
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            crate::setup::open_settings("general");
        }
    }

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSApplicationDelegate for Target {
        /// A click on the Dock icon.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            if !crate::setup::is_open() {
                crate::notch::summon();
            }
            true
        }
    }
);

fn item(mtm: MainThreadMarker, title: &str, action: Sel, key: &str, target: Option<&Target>) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    };
    if let Some(target) = target {
        unsafe { item.setTarget(Some(target)) };
    }
    item
}

fn listening_title(listening: bool) -> &'static str {
    if listening { "Pause Listening" } else { "Resume Listening" }
}

/// Appends Pause Listening, Settings… and Quit, which every Parachute menu
/// ends with. Returns the Pause Listening item.
fn add_common(mtm: MainThreadMarker, menu: &NSMenu, target: &Target, app: &NSApplication, listening: bool) -> Retained<NSMenuItem> {
    let pause = item(mtm, listening_title(listening), sel!(toggleListening:), " ", Some(target));
    pause.setKeyEquivalentModifierMask(NSEventModifierFlags::Control | NSEventModifierFlags::Shift);
    menu.addItem(&pause);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&item(mtm, "Settings…", sel!(openSettings:), ",", Some(target)));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let quit = item(mtm, "Quit Parachute", sel!(terminate:), "q", None);
    unsafe { quit.setTarget(Some(app)) };
    menu.addItem(&quit);
    pause
}

fn submenu(mtm: MainThreadMarker, title: &str, menu: &NSMenu) -> Retained<NSMenuItem> {
    let holder = NSMenuItem::new(mtm);
    menu.setTitle(&NSString::from_str(title));
    holder.setSubmenu(Some(menu));
    holder
}

/// The menus shown while Parachute is the active app. The Edit menu is what
/// routes ⌘C and ⌘V to a text field, such as the API key fields in setup.
fn main_menu(mtm: MainThreadMarker, target: &Target, app: &NSApplication) -> (Retained<NSMenu>, Retained<NSMenuItem>) {
    let app_menu = NSMenu::new(mtm);
    let pause = add_common(mtm, &app_menu, target, app, true);
    app_menu.insertItem_atIndex(&NSMenuItem::separatorItem(mtm), 4);
    app_menu.insertItem_atIndex(&item(mtm, "Hide Parachute", sel!(hide:), "h", None), 4);

    let edit = NSMenu::new(mtm);
    edit.addItem(&item(mtm, "Undo", sel!(undo:), "z", None));
    edit.addItem(&item(mtm, "Redo", sel!(redo:), "Z", None));
    edit.addItem(&NSMenuItem::separatorItem(mtm));
    for (title, action, key) in [("Cut", sel!(cut:), "x"), ("Copy", sel!(copy:), "c"), ("Paste", sel!(paste:), "v"), ("Select All", sel!(selectAll:), "a")] {
        edit.addItem(&item(mtm, title, action, key, None));
    }

    let bar = NSMenu::new(mtm);
    bar.addItem(&submenu(mtm, "Parachute", &app_menu));
    bar.addItem(&submenu(mtm, "Edit", &edit));
    (bar, pause)
}

/// Puts Parachute in the Dock and the menu bar. Must run on the main thread.
pub fn install(mtm: MainThreadMarker) {
    let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm), init] };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    let (bar, app_pause) = main_menu(mtm, &target, &app);
    app.setMainMenu(Some(&bar));

    let menu = NSMenu::new(mtm);
    let chat = item(mtm, "Open Parachute", sel!(openChat:), " ", Some(&target));
    chat.setKeyEquivalentModifierMask(NSEventModifierFlags::Control);
    menu.addItem(&chat);
    let status_pause = add_common(mtm, &menu, &target, &app, true);

    let status = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    if let Some(button) = status.button(mtm) {
        let data = NSData::with_bytes(include_bytes!("../brand/menubar.png"));
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            image.setSize(CGSize::new(18.0, 18.0));
            image.setTemplate(true);
            button.setImage(Some(&image));
        }
        button.setToolTip(Some(&NSString::from_str("Parachute")));
    }
    status.setMenu(Some(&menu));

    let listening_items = vec![app_pause, status_pause];
    STATE.with(|s| *s.borrow_mut() = Some(State { _item: status, target, listening_items, listening: true }));
}

/// Retitles Pause Listening. Callable from any thread.
pub fn listening_changed(listening: bool) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        STATE.with(|s| {
            if let Some(state) = s.borrow_mut().as_mut() {
                state.listening = listening;
                for item in &state.listening_items {
                    item.setTitle(&NSString::from_str(listening_title(listening)));
                }
            }
        })
    });
}

/// Shows Pause Listening, Settings… and Quit at `at`, in screen coordinates:
/// the notch's ⋯ button.
pub fn pop_up(at: CGPoint) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let Some((target, listening)) = STATE.with(|s| s.borrow().as_ref().map(|s| (s.target.clone(), s.listening))) else { return };
    let menu = NSMenu::new(mtm);
    add_common(mtm, &menu, &target, &NSApplication::sharedApplication(mtm), listening);
    // A menu reaching into the menu bar is scrolled, hiding its first items.
    let top = NSScreen::mainScreen(mtm).map(|s| s.visibleFrame()).map(|v| v.origin.y + v.size.height - 2.0);
    let at = CGPoint::new(at.x, top.map_or(at.y, |top| at.y.min(top)));
    menu.popUpMenuPositioningItem_atLocation_inView(None, at, None);
}
