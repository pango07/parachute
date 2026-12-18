//! Accessibility: finding a control by its label, reading the focused element
//! and the frontmost app. Pixels from the video feed are the primary signal;
//! this is the precise fallback when the model knows what it wants by name.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use core_foundation::base::{CFGetTypeID, CFHash, CFRelease, CFRetain, CFType, CFTypeID, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};
use core_foundation::array::{CFArray, CFArrayRef};
use core_graphics::geometry::{CGPoint, CGSize};

type AXUIElementRef = *const c_void;
type AXError = i32;
const AX_VALUE_CGPOINT: u32 = 1;
const AX_VALUE_CGSIZE: u32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: *mut CFTypeRef) -> AXError;
    fn AXUIElementSetAttributeValue(el: AXUIElementRef, attr: CFStringRef, value: CFTypeRef) -> AXError;
    fn AXUIElementSetMessagingTimeout(el: AXUIElementRef, seconds: f32) -> AXError;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementCopyElementAtPosition(app: AXUIElementRef, x: f32, y: f32, element: *mut AXUIElementRef) -> AXError;
    fn AXUIElementCopyActionNames(el: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

pub fn is_trusted(prompt: bool) -> bool {
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::from(prompt))]);
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) }
}

struct Element(AXUIElementRef);

// AX elements are CF objects; the API may be called from any thread.
unsafe impl Send for Element {}

impl Drop for Element {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

impl Element {
    fn system_wide() -> Self {
        Element(unsafe { AXUIElementCreateSystemWide() })
    }

    fn application(pid: i32) -> Self {
        let el = Element(unsafe { AXUIElementCreateApplication(pid) });
        unsafe { AXUIElementSetMessagingTimeout(el.0, 0.25) };
        el
    }

    fn raw(&self, name: &str) -> Option<CFType> {
        let attr = CFString::new(name);
        let mut value: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(self.0, attr.as_concrete_TypeRef(), &mut value) };
        (err == 0 && !value.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn string(&self, name: &str) -> Option<String> {
        self.raw(name)?.downcast::<CFString>().map(|s| s.to_string()).filter(|s| !s.is_empty())
    }

    fn element(&self, name: &str) -> Option<Element> {
        let value = self.raw(name)?;
        if value.type_of() != unsafe { AXUIElementGetTypeID() } {
            return None;
        }
        let ptr = value.as_CFTypeRef();
        unsafe { CFRetain(ptr) };
        Some(Element(ptr))
    }

    fn children(&self, name: &str) -> Vec<Element> {
        let Some(value) = self.raw(name) else { return Vec::new() };
        let Some(array) = value.downcast::<CFArray>() else { return Vec::new() };
        let array: CFArray<CFType> = unsafe { CFArray::wrap_under_get_rule(array.as_concrete_TypeRef() as CFArrayRef) };
        let element_type = unsafe { AXUIElementGetTypeID() };
        array
            .iter()
            .filter(|item| unsafe { CFGetTypeID(item.as_CFTypeRef()) } == element_type)
            .map(|item| {
                let ptr = item.as_CFTypeRef();
                unsafe { CFRetain(ptr) };
                Element(ptr)
            })
            .collect()
    }

    fn ax_value<T: Default>(&self, name: &str, kind: u32) -> Option<T> {
        let value = self.raw(name)?;
        let mut out = T::default();
        let ok = unsafe { AXValueGetValue(value.as_CFTypeRef(), kind, &mut out as *mut T as *mut c_void) };
        ok.then_some(out)
    }

    fn frame(&self) -> Option<(CGPoint, CGSize)> {
        #[derive(Default)]
        #[repr(C)]
        struct P(f64, f64);
        let p: P = self.ax_value("AXPosition", AX_VALUE_CGPOINT)?;
        let s: P = self.ax_value("AXSize", AX_VALUE_CGSIZE)?;
        (s.0 > 1.0 && s.1 > 1.0).then(|| (CGPoint::new(p.0, p.1), CGSize::new(s.0, s.1)))
    }

    fn actions(&self) -> Vec<String> {
        let mut names: CFArrayRef = std::ptr::null();
        if unsafe { AXUIElementCopyActionNames(self.0, &mut names) } != 0 || names.is_null() {
            return Vec::new();
        }
        let names: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(names) };
        names.iter().map(|n| n.to_string()).collect()
    }

    fn bool(&self, name: &str) -> bool {
        self.raw(name).and_then(|v| v.downcast::<CFBoolean>()).is_some_and(bool::from)
    }

    fn set_bool(&self, name: &str, value: bool) {
        let attr = CFString::new(name);
        let value = CFBoolean::from(value);
        unsafe { AXUIElementSetAttributeValue(self.0, attr.as_concrete_TypeRef(), value.as_CFTypeRef()) };
    }

    /// Stable identity for the underlying UI element. Each attribute read
    /// returns a fresh CF object, and freed ones get their addresses reused,
    /// so pointers cannot be used to detect revisits.
    fn identity(&self) -> u64 {
        unsafe { CFHash(self.0) as u64 }
    }
}

pub struct FrontApp {
    pub pid: i32,
    pub name: String,
    pub bundle: String,
}

pub fn frontmost_app() -> Option<FrontApp> {
    let app = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let name = app.localizedName().map(|n| n.to_string()).unwrap_or_default();
    let bundle = app.bundleIdentifier().map(|b| b.to_string()).unwrap_or_default();
    Some(FrontApp { pid: app.processIdentifier(), name, bundle })
}

/// Browsers that build a page's accessibility tree only for a screen reader.
/// Electron apps answer `AXManualAccessibility`; these ignore it and wait
/// for `AXEnhancedUserInterface`, which other apps would take as a cue to
/// slow their window animations, so it is set only here.
const SCREEN_READER_BROWSERS: &[&str] = &[
    "com.google.Chrome", "com.google.Chrome.beta", "com.google.Chrome.dev", "com.google.Chrome.canary",
    "org.chromium.Chromium", "com.brave.Browser", "com.microsoft.edgemac", "company.thebrowser.Browser",
    "com.vivaldi.Vivaldi", "com.operasoftware.Opera", "org.mozilla.firefox", "app.zen-browser.zen",
];

/// The frontmost app, asked to expose its whole tree, web content included.
fn exposed(front: &FrontApp) -> Element {
    let app = Element::application(front.pid);
    app.set_bool("AXManualAccessibility", true);
    if SCREEN_READER_BROWSERS.contains(&front.bundle.as_str()) {
        app.set_bool("AXEnhancedUserInterface", true);
    }
    app
}

/// A window as seen at one moment.
#[derive(Clone, Debug)]
pub struct Window {
    pub pid: i32,
    pub title: String,
    pub frame: Rect,
}

/// The frontmost app's focused window.
pub fn focused_window() -> Option<Window> {
    let front = frontmost_app()?;
    let window = Element::application(front.pid).element("AXFocusedWindow")?;
    let (origin, size) = window.frame()?;
    Some(Window {
        pid: front.pid,
        title: window.string("AXTitle").unwrap_or_default(),
        frame: Rect { x: origin.x, y: origin.y, width: size.width, height: size.height },
    })
}

/// The frontmost app's focused window, in global points.
pub fn focused_window_frame() -> Option<Rect> {
    focused_window().map(|w| w.frame)
}

pub fn focused_is_secure_field() -> bool {
    let Some(focused) = Element::system_wide().element("AXFocusedUIElement") else {
        return false;
    };
    let role = focused.string("AXRole").unwrap_or_default();
    let subrole = focused.string("AXSubrole").unwrap_or_default();
    role == "AXSecureTextField" || subrole == "AXSecureTextField"
}

/// The chain of elements under `p`, deepest first: what a click there lands on.
pub fn chain_at(p: CGPoint) -> Vec<String> {
    let Some(front) = frontmost_app() else { return Vec::new() };
    let app = Element::application(front.pid);
    let mut raw: AXUIElementRef = std::ptr::null();
    if unsafe { AXUIElementCopyElementAtPosition(app.0, p.x as f32, p.y as f32, &mut raw) } != 0 || raw.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut el = Some(Element(raw));
    while let Some(e) = el.take() {
        let role = e.string("AXRole").unwrap_or_default();
        let subrole = e.string("AXSubrole").unwrap_or_default();
        let label = LABEL_ATTRIBUTES.iter().find_map(|a| e.string(a)).unwrap_or_default();
        let frame = e.frame().map(|(o, s)| format!("{:.0},{:.0} {:.0}×{:.0}", o.x, o.y, s.width, s.height)).unwrap_or_default();
        out.push(format!("{role} {subrole} {label:?} [{}] {frame}", e.actions().join(",")));
        if role == "AXWindow" || out.len() > 30 {
            break;
        }
        el = e.element("AXParent");
    }
    out
}

/// How much of the frontmost app's tree a walk reaches, by role.
pub fn walk_stats() -> (usize, Duration, Vec<(String, usize)>) {
    let started = Instant::now();
    let mut roles = std::collections::HashMap::<String, usize>::new();
    let nodes = walk();
    for n in &nodes {
        *roles.entry(n.role.clone()).or_default() += 1;
    }
    let mut roles: Vec<_> = roles.into_iter().collect();
    roles.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    (nodes.len(), started.elapsed(), roles)
}

/// A rectangle in global display points, top-left origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn center(&self) -> CGPoint {
        CGPoint::new(self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn contains(&self, p: CGPoint, slack: f64) -> bool {
        p.x >= self.x - slack
            && p.x <= self.x + self.width + slack
            && p.y >= self.y - slack
            && p.y <= self.y + self.height + slack
    }
}

pub struct Labelled {
    pub rect: Rect,
    pub role: String,
    pub label: String,
    pub in_page: bool,
}

pub struct Match {
    pub element: Labelled,
    pub score: i32,
    /// Clicking it does something; otherwise it is only text.
    pub actionable: bool,
}

const LABEL_ATTRIBUTES: &[&str] = &["AXTitle", "AXDescription", "AXValue", "AXPlaceholderValue", "AXHelp", "AXIdentifier"];
pub const ACTIONABLE_ROLES: &[&str] = &[
    "AXButton", "AXLink", "AXMenuItem", "AXMenuBarItem", "AXTextField", "AXTextArea", "AXCheckBox",
    "AXRadioButton", "AXTab", "AXPopUpButton", "AXComboBox", "AXSearchField", "AXCell", "AXRow",
    "AXDisclosureTriangle", "AXMenuButton",
];
const MAX_NODES: usize = 5000;
const BUDGET: Duration = Duration::from_millis(700);
/// How long to wait for a page that is still building its tree.
const SETTLE: Duration = Duration::from_millis(1500);
/// Containers too broad to be a click target, even when labelled.
const CONTAINER_ROLES: &[&str] = &["AXWebArea", "AXScrollArea", "AXList", "AXTable", "AXOutline", "AXSplitGroup"];
/// The largest web element, in points, still treated as one control.
const MAX_PAGE_CONTROL: (f64, f64) = (600.0, 300.0);

struct Node {
    el: Element,
    role: String,
    /// Inside a web page rather than the browser or app around it.
    in_page: bool,
}

static ENABLED: Mutex<Option<HashSet<i32>>> = Mutex::new(None);

/// Every element of the frontmost app's windows and menu bar, focused window
/// first. Chromium and Electron build their tree only once asked, and pages
/// build theirs after loading, so an empty page is waited for briefly.
fn walk() -> Vec<Node> {
    let Some(front) = frontmost_app() else { return Vec::new() };
    let app = exposed(&front);
    let first_time = ENABLED.lock().unwrap().get_or_insert_default().insert(front.pid);
    if first_time {
        std::thread::sleep(Duration::from_millis(400));
    }
    let started = Instant::now();
    loop {
        let (nodes, settled) = walk_once(&app);
        tracing::debug!(visited = nodes.len(), settled, elapsed_ms = started.elapsed().as_millis() as u64, "ax walk");
        if settled || started.elapsed() > SETTLE {
            return nodes;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// One bounded pass; `false` if the focused window's page has no content yet.
fn walk_once(app: &Element) -> (Vec<Node>, bool) {
    let focused = app.element("AXFocusedWindow");
    // Browsers expose the whole document; parts of the page scrolled out of
    // the window are skipped, or they use up the time budget.
    let visible = focused.as_ref().and_then(Element::frame);
    let page = focused.as_ref().and_then(|w| page_in(app, w));
    let settled = page.as_ref().is_none_or(|p| !p.children("AXChildren").is_empty());
    let mut roots = Vec::new();
    roots.extend(page.map(|p| (p, true)));
    roots.extend(focused.map(|w| (w, false)));
    roots.extend(app.children("AXWindows").into_iter().map(|w| (w, false)));
    roots.extend(app.element("AXMenuBar").map(|m| (m, false)));

    let started = Instant::now();
    let mut seen = HashSet::new();
    let mut nodes = Vec::new();
    'roots: for root in roots {
        let mut queue = VecDeque::from([(root, true)]);
        while let Some(((el, in_page), is_root)) = queue.pop_front() {
            if nodes.len() >= MAX_NODES || started.elapsed() > BUDGET {
                break 'roots;
            }
            if !seen.insert(el.identity()) {
                continue;
            }
            // Chromium gives no frame to content far outside the viewport.
            if in_page
                && !is_root
                && let Some(window) = visible
                && el.frame().is_none_or(|frame| !overlaps(window, frame))
            {
                continue;
            }
            let role = el.string("AXRole").unwrap_or_default();
            // A closed menu's items are not on screen; skip the hundreds of them.
            let children = if role == "AXMenuBarItem" && !el.bool("AXSelected") { Vec::new() } else { el.children("AXChildren") };
            let in_page = in_page || role == "AXWebArea";
            queue.extend(children.into_iter().map(|c| ((c, in_page), false)));
            nodes.push(Node { el, role, in_page });
        }
    }
    (nodes, settled)
}

fn overlaps((a, a_size): (CGPoint, CGSize), (b, b_size): (CGPoint, CGSize)) -> bool {
    a.x < b.x + b_size.width && b.x < a.x + a_size.width && a.y < b.y + b_size.height && b.y < a.y + a_size.height
}

const READ_BUDGET: Duration = Duration::from_millis(2500);
/// Roles that start a new line when reading text out.
const BLOCK_ROLES: &[&str] = &["AXHeading", "AXParagraph", "AXRow", "AXCell", "AXListItem", "AXGroup", "AXButton", "AXLink"];

/// The text of the frontmost app's page (or focused window when it shows
/// no web page), in reading order, including what is scrolled out of view:
/// the app's title and up to `limit` characters, and whether it was cut short.
pub fn read_text(limit: usize) -> Option<(String, String, bool)> {
    let front = frontmost_app()?;
    let app = exposed(&front);
    let window = app.element("AXFocusedWindow")?;
    let title = window.string("AXTitle").unwrap_or(front.name);
    let root = page_in(&app, &window).unwrap_or(window);

    let started = Instant::now();
    let mut text = String::new();
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    let mut cut = false;
    while let Some(el) = stack.pop() {
        if text.len() >= limit || started.elapsed() > READ_BUDGET {
            cut = true;
            break;
        }
        if !seen.insert(el.identity()) {
            continue;
        }
        let role = el.string("AXRole").unwrap_or_default();
        if BLOCK_ROLES.contains(&role.as_str()) && !text.ends_with('\n') && !text.is_empty() {
            text.push('\n');
        }
        let own = match role.as_str() {
            "AXStaticText" => el.string("AXValue"),
            "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" => el.string("AXValue").map(|v| format!("[{v}]")),
            "AXImage" => el.string("AXDescription").map(|d| format!("[image: {d}]")),
            _ => None,
        };
        if let Some(own) = own.map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty()) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push(' ');
            }
            text.push_str(&own);
        }
        if role != "AXStaticText" {
            let mut children = el.children("AXChildren");
            children.reverse();
            stack.extend(children);
        }
    }
    tracing::debug!(chars = text.len(), ms = started.elapsed().as_millis() as u64, cut, "read text");
    let text: String = text.chars().take(limit).collect();
    Some((title, text, cut))
}

/// The web page shown in `window`, if any. Chromium does not link a freshly
/// loaded page under its window until something hit-tests it, so find it by
/// asking what lies at the window's center and climbing to the page.
fn page_in(app: &Element, window: &Element) -> Option<Element> {
    let (origin, size) = window.frame()?;
    let (x, y) = (origin.x + size.width / 2.0, origin.y + size.height / 2.0);
    let mut raw: AXUIElementRef = std::ptr::null();
    if unsafe { AXUIElementCopyElementAtPosition(app.0, x as f32, y as f32, &mut raw) } != 0 || raw.is_null() {
        return None;
    }
    let mut el = Element(raw);
    for _ in 0..64 {
        match el.string("AXRole").as_deref() {
            Some("AXWebArea") => return Some(el),
            Some("AXWindow") | None => return None,
            _ => el = el.element("AXParent")?,
        }
    }
    None
}

/// Whether clicking the element does something: a control by role, or
/// anything that answers the press action, which is how browsers expose a
/// `<div>` with a click handler. Static text is never one by role alone, so
/// a paragraph that repeats a button's name is not taken for the button.
fn actionable(el: &Element, role: &str) -> bool {
    if ACTIONABLE_ROLES.contains(&role) {
        return true;
    }
    !CONTAINER_ROLES.contains(&role) && role != "AXWindow" && el.actions().iter().any(|a| a == "AXPress")
}

/// How deep under a control to look for the text that names it.
const CAPTION_DEPTH: usize = 3;

/// An element's own labels; for a control without one, the text inside it,
/// which is where web and Electron apps put it.
fn labels(el: &Element, control: bool) -> Vec<String> {
    let own: Vec<String> = LABEL_ATTRIBUTES.iter().filter_map(|a| el.string(a)).collect();
    if !own.is_empty() || !control {
        return own;
    }
    let mut texts = Vec::new();
    caption(el, CAPTION_DEPTH, &mut texts);
    texts
}

fn caption(el: &Element, depth: usize, out: &mut Vec<String>) {
    for child in el.children("AXChildren").iter().take(6) {
        if out.len() >= 4 {
            return;
        }
        match child.string("AXRole").as_deref() {
            Some("AXStaticText") => out.extend(child.string("AXValue").or_else(|| child.string("AXTitle"))),
            Some("AXImage") => out.extend(child.string("AXDescription")),
            _ if depth > 1 => caption(child, depth - 1, out),
            _ => {}
        }
    }
}

fn labelled_as(el: &Element, role: &str, control: bool, in_page: bool) -> Option<Labelled> {
    let label = labels(el, control).into_iter().find(|l| !l.trim().is_empty())?;
    let (origin, size) = el.frame()?;
    Some(Labelled {
        rect: Rect { x: origin.x, y: origin.y, width: size.width, height: size.height },
        role: role.to_string(),
        label: label.trim().to_string(),
        in_page,
    })
}

fn labelled(node: &Node) -> Option<Labelled> {
    labelled_as(&node.el, &node.role, ACTIONABLE_ROLES.contains(&node.role.as_str()), node.in_page)
}

/// The control `el` belongs to: itself, or the nearest ancestor that is one,
/// short of a container. Its name falls back to `fallback` when it has none.
fn control_from(el: Element, fallback: Option<&str>, in_page: bool) -> Option<Labelled> {
    let mut el = el;
    for _ in 0..6 {
        let role = el.string("AXRole").unwrap_or_default();
        if CONTAINER_ROLES.contains(&role.as_str()) || role == "AXWindow" {
            return None;
        }
        if actionable(&el, &role) {
            return labelled_as(&el, &role, true, in_page).or_else(|| {
                let (origin, size) = el.frame()?;
                Some(Labelled {
                    rect: Rect { x: origin.x, y: origin.y, width: size.width, height: size.height },
                    label: fallback.map_or_else(|| role.trim_start_matches("AX").to_string(), str::to_string),
                    role,
                    in_page,
                })
            });
        }
        el = el.element("AXParent")?;
    }
    None
}

/// Every element in the frontmost app whose label matches `query`, best
/// first. Text inside a control stands for that control.
pub fn find(query: &str, role: Option<&str>) -> Vec<Match> {
    let query = query.trim().to_lowercase();
    let role_filter = role.map(|r| r.trim().to_lowercase().trim_start_matches("ax").to_string());
    let mut matches: Vec<Match> = walk()
        .into_iter()
        .filter(|n| role_filter.as_deref().is_none_or(|f| n.role.to_lowercase().trim_start_matches("ax") == f))
        .filter_map(|n| {
            let control = actionable(&n.el, &n.role);
            let names = labels(&n.el, control);
            let (score, text) = names
                .iter()
                .filter_map(|t| Some((crate::text_match::score(t, &query)?, t)))
                .max_by_key(|(score, _)| *score)?;
            let text = text.clone();
            let own = labelled_as(&n.el, &n.role, control, n.in_page);
            let element = match control {
                true => own?,
                false => match control_from(n.el, Some(&text), n.in_page) {
                    Some(c) => return Some(Match { element: c, score, actionable: true }),
                    None => own?,
                },
            };
            Some(Match { element, score, actionable: control })
        })
        .collect();
    matches.sort_by_key(|m| (std::cmp::Reverse(m.actionable), std::cmp::Reverse(m.score)));
    matches
}

/// Labelled elements of standard control roles: the benchmark's answer key.
pub fn actionable_elements() -> Vec<Labelled> {
    walk().iter().filter(|n| ACTIONABLE_ROLES.contains(&n.role.as_str())).filter_map(labelled).collect()
}

/// What can be clicked, by name: controls by role, and whatever answers the
/// press action. Text that does nothing when clicked is left out; the model
/// reads it on the screenshot. Menu bar items are left out too; the model
/// opens menus with keys or by name.
pub fn controls() -> Vec<Labelled> {
    let mut out: Vec<Labelled> = Vec::new();
    for node in walk() {
        let role = node.role.as_str();
        if role == "AXMenuBarItem" || !actionable(&node.el, role) {
            continue;
        }
        let Some(l) = labelled_as(&node.el, role, true, node.in_page) else { continue };
        if l.in_page && (l.rect.width > MAX_PAGE_CONTROL.0 || l.rect.height > MAX_PAGE_CONTROL.1) {
            continue;
        }
        // A tile and the button inside it often share a name; keep the outer one.
        if out.iter().any(|o| o.label == l.label && o.rect.contains(l.rect.center(), 0.0)) {
            continue;
        }
        out.push(l);
    }
    out
}

/// Whether the element at `p`, or one of its near ancestors, still carries
/// `label`: a single hit-test that tells a remembered position is current.
pub fn label_at(p: CGPoint, label: &str) -> bool {
    let mut raw: AXUIElementRef = std::ptr::null();
    let system = Element::system_wide();
    if unsafe { AXUIElementCopyElementAtPosition(system.0, p.x as f32, p.y as f32, &mut raw) } != 0 || raw.is_null() {
        return false;
    }
    let mut el = Some(Element(raw));
    for _ in 0..5 {
        let Some(e) = el.take() else { return false };
        let role = e.string("AXRole").unwrap_or_default();
        if labels(&e, actionable(&e, &role)).iter().any(|l| l.trim() == label) {
            return true;
        }
        el = e.element("AXParent");
    }
    false
}

/// The control a click at `p` lands on: the nearest element at or above the
/// deepest one there that is a control by role or by its press action.
pub fn control_at(p: CGPoint) -> Option<Labelled> {
    let mut raw: AXUIElementRef = std::ptr::null();
    let system = Element::system_wide();
    if unsafe { AXUIElementCopyElementAtPosition(system.0, p.x as f32, p.y as f32, &mut raw) } != 0 || raw.is_null() {
        return None;
    }
    control_from(Element(raw), None, false)
}

/// Where the user's attention probably is when they speak: what is under the
/// pointer, which element has the keyboard, and any selected text. Each is a
/// short description, with the role first.
pub struct Attention {
    pub pointer: CGPoint,
    pub under_pointer: Option<String>,
    pub focused: Option<String>,
    pub selection: Option<String>,
}

const SELECTION_LIMIT: usize = 400;

pub fn attention() -> Option<Attention> {
    let pointer = core_graphics::event::CGEvent::new(
        core_graphics::event_source::CGEventSource::new(core_graphics::event_source::CGEventSourceStateID::HIDSystemState).ok()?,
    )
    .ok()?
    .location();
    let describe = |role: &str, label: &str| format!("{} \"{}\"", crate::elements::short_role(role), label.trim());
    let under_pointer = control_at(pointer).map(|c| describe(&c.role, &c.label)).or_else(|| {
        let mut raw: AXUIElementRef = std::ptr::null();
        let system = Element::system_wide();
        let found = unsafe { AXUIElementCopyElementAtPosition(system.0, pointer.x as f32, pointer.y as f32, &mut raw) };
        if found != 0 || raw.is_null() {
            return None;
        }
        let e = Element(raw);
        let role = e.string("AXRole").unwrap_or_default();
        let label = labels(&e, false).into_iter().next()?;
        Some(format!("{} \"{}\"", role.trim_start_matches("AX").to_lowercase(), clip(&label, 120)))
    });
    let front = frontmost_app()?;
    let focused = exposed(&front).element("AXFocusedUIElement");
    let selection = focused.as_ref().and_then(|f| f.string("AXSelectedText")).map(|s| clip(s.trim(), SELECTION_LIMIT)).filter(|s| !s.is_empty());
    let focused = focused.and_then(|f| {
        let role = f.string("AXRole").unwrap_or_default();
        // A web page has the keyboard whenever nothing in it does: not news.
        if matches!(role.as_str(), "AXWebArea" | "AXWindow" | "AXApplication") {
            return None;
        }
        let label = labels(&f, true).into_iter().next().unwrap_or_default();
        Some(describe(&role, &clip(&label, 80)))
    });
    Some(Attention { pointer, under_pointer, focused, selection })
}

fn clip(s: &str, limit: usize) -> String {
    match s.char_indices().nth(limit) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s.to_string(),
    }
}
