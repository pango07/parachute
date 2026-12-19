//! Windows accessibility, through UI Automation.
//!
//! Every UI Automation call runs on one thread of its own, in the
//! multithreaded apartment. Callers come from tokio's pools and from threads
//! that may already be single-threaded apartments; UIA in an MTA needs no
//! message pump and is the apartment Microsoft recommends for clients. The
//! thread is per-monitor DPI aware, so UIA takes and reports physical
//! virtual-screen pixels, as capture and input do. A call that does not
//! answer within `CALL_TIMEOUT` returns nothing rather than hold up its caller.
//!
//! Window and process lookups need no UIA and run on the caller's thread.

mod launch;

pub use launch::open_app;

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::core::{Interface, BOOL, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::System::Variant::{VariantClear, VariantToInt32ArrayAlloc, VARENUM, VARIANT, VT_BOOL, VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetForegroundWindow, GetPhysicalCursorPos, GetWindowRect, GetWindowThreadProcessId,
    InternalGetWindowText, IsIconic, IsWindowVisible,
};

use super::{
    add_control, clip, describe, describe_text, new_line, push_words, rank, role_filter, tally, Attention, FrontApp, Labelled, Match,
    Rect, Window, ACTIONABLE_ROLES, BLOCK_ROLES, BUDGET, CAPTION_DEPTH, CONTAINER_ROLES, MAX_NODES, READ_BUDGET, SELECTION_LIMIT,
    SETTLE,
};
use crate::geom::Point;

/// The longest a caller waits for the UIA thread.
const CALL_TIMEOUT: Duration = Duration::from_secs(8);
/// UIA's own limits on one cross-process call, so a hung app cannot hold the
/// thread for UIA's default of 20 seconds.
const CONNECTION_TIMEOUT_MS: u32 = 1000;
const TRANSACTION_TIMEOUT_MS: u32 = 2000;
/// How deep a walk goes below a window.
const MAX_DEPTH: usize = 64;
/// The window a Chromium page (Chrome, Edge, Electron, WebView2) renders into.
const RENDER_WIDGET_CLASS: &str = "Chrome_RenderWidgetHostHWND";
/// Top-level windows of apps that show web pages.
const WEB_WINDOW_CLASSES: &[&str] = &["Chrome_WidgetWin_", "MozillaWindowClass"];
/// UIA frameworks whose documents are web pages.
const WEB_FRAMEWORKS: &[&str] = &["Chrome", "Gecko"];
/// What has the foreground when no app window does: the desktop and taskbar.
const SHELL_CLASSES: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];
/// The frame Store apps are shown in; the app itself is a child window.
const STORE_FRAME_CLASS: &str = "ApplicationFrameWindow";

pub fn is_trusted(_prompt: bool) -> bool {
    // UI Automation needs no permission on Windows.
    true
}

/// UI Automation control types: their name, and the role each stands for in
/// the crate's macOS vocabulary.
const ROLES: &[(UIA_CONTROLTYPE_ID, &str, &str)] = &[
    (UIA_AppBarControlTypeId, "AppBar", "AXToolbar"),
    (UIA_ButtonControlTypeId, "Button", "AXButton"),
    (UIA_CalendarControlTypeId, "Calendar", "AXGroup"),
    (UIA_CheckBoxControlTypeId, "CheckBox", "AXCheckBox"),
    (UIA_ComboBoxControlTypeId, "ComboBox", "AXComboBox"),
    (UIA_CustomControlTypeId, "Custom", "AXGroup"),
    (UIA_DataGridControlTypeId, "DataGrid", "AXTable"),
    (UIA_DataItemControlTypeId, "DataItem", "AXRow"),
    (UIA_DocumentControlTypeId, "Document", "AXTextArea"),
    (UIA_EditControlTypeId, "Edit", "AXTextField"),
    (UIA_GroupControlTypeId, "Group", "AXGroup"),
    (UIA_HeaderControlTypeId, "Header", "AXGroup"),
    (UIA_HeaderItemControlTypeId, "HeaderItem", "AXButton"),
    (UIA_HyperlinkControlTypeId, "Hyperlink", "AXLink"),
    (UIA_ImageControlTypeId, "Image", "AXImage"),
    (UIA_ListControlTypeId, "List", "AXList"),
    (UIA_ListItemControlTypeId, "ListItem", "AXRow"),
    (UIA_MenuBarControlTypeId, "MenuBar", "AXMenuBar"),
    (UIA_MenuControlTypeId, "Menu", "AXMenu"),
    (UIA_MenuItemControlTypeId, "MenuItem", "AXMenuItem"),
    (UIA_PaneControlTypeId, "Pane", "AXGroup"),
    (UIA_ProgressBarControlTypeId, "ProgressBar", "AXProgressIndicator"),
    (UIA_RadioButtonControlTypeId, "RadioButton", "AXRadioButton"),
    (UIA_ScrollBarControlTypeId, "ScrollBar", "AXScrollBar"),
    (UIA_SemanticZoomControlTypeId, "SemanticZoom", "AXGroup"),
    (UIA_SeparatorControlTypeId, "Separator", "AXSplitter"),
    (UIA_SliderControlTypeId, "Slider", "AXSlider"),
    (UIA_SpinnerControlTypeId, "Spinner", "AXIncrementor"),
    (UIA_SplitButtonControlTypeId, "SplitButton", "AXMenuButton"),
    (UIA_StatusBarControlTypeId, "StatusBar", "AXGroup"),
    (UIA_TabControlTypeId, "Tab", "AXTabGroup"),
    (UIA_TabItemControlTypeId, "TabItem", "AXTab"),
    (UIA_TableControlTypeId, "Table", "AXTable"),
    (UIA_TextControlTypeId, "Text", "AXStaticText"),
    (UIA_ThumbControlTypeId, "Thumb", "AXValueIndicator"),
    (UIA_TitleBarControlTypeId, "TitleBar", "AXGroup"),
    (UIA_ToolBarControlTypeId, "ToolBar", "AXToolbar"),
    (UIA_ToolTipControlTypeId, "ToolTip", "AXHelpTag"),
    (UIA_TreeControlTypeId, "Tree", "AXOutline"),
    (UIA_TreeItemControlTypeId, "TreeItem", "AXRow"),
    (UIA_WindowControlTypeId, "Window", "AXWindow"),
];

/// What tells apart control types that cover more than one macOS role.
#[derive(Clone, Copy, Default)]
struct RoleHints {
    /// Part of a web page.
    web: bool,
    /// Takes typed text.
    editable: bool,
    /// Can be selected or invoked, rather than only holding content.
    selectable: bool,
}

fn role_of(control_type: UIA_CONTROLTYPE_ID, hints: RoleHints) -> &'static str {
    if control_type == UIA_DocumentControlTypeId && hints.web {
        return "AXWebArea";
    }
    if control_type == UIA_ComboBoxControlTypeId && !hints.editable {
        return "AXPopUpButton";
    }
    // A web page's `<li>`, as opposed to a file or an option in a list.
    if control_type == UIA_ListItemControlTypeId && !hints.selectable {
        return "AXGroup";
    }
    ROLES.iter().find(|r| r.0 == control_type).map_or("AXUnknown", |r| r.2)
}

fn type_name(control_type: UIA_CONTROLTYPE_ID) -> &'static str {
    ROLES.iter().find(|r| r.0 == control_type).map_or("Unknown", |r| r.1)
}

/// Read for every element in one round trip with it.
const PROPERTIES: &[UIA_PROPERTY_ID] = &[
    UIA_RuntimeIdPropertyId,
    UIA_ControlTypePropertyId,
    UIA_NamePropertyId,
    UIA_FullDescriptionPropertyId,
    UIA_ValueValuePropertyId,
    UIA_ValueIsReadOnlyPropertyId,
    UIA_HelpTextPropertyId,
    UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_FrameworkIdPropertyId,
    UIA_ProcessIdPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_IsInvokePatternAvailablePropertyId,
    UIA_IsTogglePatternAvailablePropertyId,
    UIA_IsSelectionItemPatternAvailablePropertyId,
    UIA_IsExpandCollapsePatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId,
    UIA_IsTextPatternAvailablePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
];

/// A VARIANT that frees what it holds.
struct Var(VARIANT);

impl Drop for Var {
    fn drop(&mut self) {
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}

impl Var {
    fn vt(&self) -> VARENUM {
        unsafe { self.0.Anonymous.Anonymous.vt }
    }

    fn string(&self) -> String {
        if self.vt() != VT_BSTR {
            return String::new();
        }
        String::from_utf16_lossy(unsafe { &self.0.Anonymous.Anonymous.Anonymous.bstrVal })
    }

    fn bool(&self) -> bool {
        self.vt() == VT_BOOL && unsafe { self.0.Anonymous.Anonymous.Anonymous.boolVal }.0 != 0
    }

    fn i32(&self) -> Option<i32> {
        (self.vt() == VT_I4).then(|| unsafe { self.0.Anonymous.Anonymous.Anonymous.lVal })
    }

    fn of_i32(value: i32) -> Self {
        let mut v = VARIANT::default();
        unsafe {
            (*v.Anonymous.Anonymous).vt = VT_I4;
            (*v.Anonymous.Anonymous).Anonymous.lVal = value;
        }
        Var(v)
    }

    fn of_bool(value: bool) -> Self {
        let mut v = VARIANT::default();
        unsafe {
            (*v.Anonymous.Anonymous).vt = VT_BOOL;
            (*v.Anonymous.Anonymous).Anonymous.boolVal.0 = if value { -1 } else { 0 };
        }
        Var(v)
    }
}

/// Which actions an element offers, by the patterns it supports.
#[derive(Clone, Copy, Default)]
struct Patterns {
    invoke: bool,
    toggle: bool,
    select: bool,
    expand: bool,
    value: bool,
    text: bool,
}

impl Patterns {
    /// Clicking it does something: what macOS calls answering `AXPress`.
    fn press(self) -> bool {
        self.invoke || self.toggle
    }

    fn names(self) -> Vec<&'static str> {
        [
            (self.invoke, "Invoke"),
            (self.toggle, "Toggle"),
            (self.select, "SelectionItem"),
            (self.expand, "ExpandCollapse"),
            (self.value, "Value"),
            (self.text, "Text"),
        ]
        .into_iter()
        .filter_map(|(has, name)| has.then_some(name))
        .collect()
    }
}

/// An element and everything cached with it. It never leaves the UIA thread.
#[derive(Clone)]
struct El {
    ui: IUIAutomationElement,
    role: &'static str,
    kind: &'static str,
    name: String,
    description: String,
    value: String,
    help: String,
    automation_id: String,
    rect: Option<Rect>,
    patterns: Patterns,
    collapsed: bool,
    password: bool,
    pid: u32,
    /// The runtime ID, hashed: the same element reached twice has the same one.
    id: Option<u64>,
}

impl El {
    fn read(ui: IUIAutomationElement) -> El {
        let get = |p| Var(unsafe { ui.GetCachedPropertyValue(p) }.unwrap_or_default());
        let text = |p| get(p).string().trim().to_string();
        let flag = |p| get(p).bool();
        let patterns = Patterns {
            invoke: flag(UIA_IsInvokePatternAvailablePropertyId),
            toggle: flag(UIA_IsTogglePatternAvailablePropertyId),
            select: flag(UIA_IsSelectionItemPatternAvailablePropertyId),
            expand: flag(UIA_IsExpandCollapsePatternAvailablePropertyId),
            value: flag(UIA_IsValuePatternAvailablePropertyId),
            text: flag(UIA_IsTextPatternAvailablePropertyId),
        };
        let control_type = get(UIA_ControlTypePropertyId).i32().map(UIA_CONTROLTYPE_ID).unwrap_or_default();
        let hints = RoleHints {
            web: WEB_FRAMEWORKS.contains(&text(UIA_FrameworkIdPropertyId).as_str()),
            editable: patterns.value && !flag(UIA_ValueIsReadOnlyPropertyId),
            selectable: patterns.select || patterns.invoke,
        };
        let rect = unsafe { ui.CachedBoundingRectangle() }.ok().and_then(rect_from);
        let collapsed = get(UIA_ExpandCollapseExpandCollapseStatePropertyId).i32() == Some(ExpandCollapseState_Collapsed.0);
        let id = runtime_id(&get(UIA_RuntimeIdPropertyId));
        let password = flag(UIA_IsPasswordPropertyId);
        El {
            role: role_of(control_type, hints),
            kind: type_name(control_type),
            name: text(UIA_NamePropertyId),
            description: text(UIA_FullDescriptionPropertyId),
            // Some apps answer a password field's value; it is never a label.
            value: if password { String::new() } else { text(UIA_ValueValuePropertyId) },
            help: text(UIA_HelpTextPropertyId),
            automation_id: text(UIA_AutomationIdPropertyId),
            rect,
            patterns,
            collapsed,
            password,
            pid: get(UIA_ProcessIdPropertyId).i32().unwrap_or_default() as u32,
            id,
            ui,
        }
    }

    /// Its own names, most telling first, as macOS reads title, description,
    /// value, placeholder, help and identifier.
    fn own_labels(&self) -> Vec<String> {
        [&self.name, &self.description, &self.value, &self.help, &self.automation_id]
            .into_iter()
            .filter(|l| !l.is_empty())
            .cloned()
            .collect()
    }
}

fn rect_from(r: RECT) -> Option<Rect> {
    let (width, height) = ((r.right - r.left) as f64, (r.bottom - r.top) as f64);
    (width > 1.0 && height > 1.0).then_some(Rect { x: r.left as f64, y: r.top as f64, width, height })
}

fn runtime_id(v: &Var) -> Option<u64> {
    let mut ids: *mut i32 = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe { VariantToInt32ArrayAlloc(&v.0, &mut ids, &mut count) }.ok()?;
    if ids.is_null() {
        return None;
    }
    let mut hasher = DefaultHasher::new();
    unsafe { std::slice::from_raw_parts(ids, count as usize) }.hash(&mut hasher);
    unsafe { CoTaskMemFree(Some(ids as *const _)) };
    (count > 0).then(|| hasher.finish())
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

/// The UIA client, owned by its thread.
struct Uia {
    automation: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    /// The same, plus the element's children in the control view. Unlike
    /// `FindAll`, which filters the raw children, this lifts the children of
    /// raw-only containers up, as browsers' generic `<div>`s often are.
    children: IUIAutomationCacheRequest,
    walker: IUIAutomationTreeWalker,
    /// A document that is on screen: a web page, or an editor's text.
    document: IUIAutomationCondition,
    own_pid: u32,
}

impl Uia {
    fn new() -> windows::core::Result<Self> {
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
            .or_else(|_| unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) })?;
        if let Ok(timeouts) = automation.cast::<IUIAutomation2>() {
            unsafe {
                let _ = timeouts.SetConnectionTimeout(CONNECTION_TIMEOUT_MS);
                let _ = timeouts.SetTransactionTimeout(TRANSACTION_TIMEOUT_MS);
            }
        }
        let cache = unsafe { automation.CreateCacheRequest() }?;
        for &property in PROPERTIES {
            // Properties newer than this Windows are left out, not fatal.
            if let Err(e) = unsafe { cache.AddProperty(property) } {
                tracing::warn!(property = property.0, "UI Automation cannot cache a property: {e}");
            }
        }
        let control_view = unsafe { automation.ControlViewCondition() }?;
        let children = unsafe { cache.Clone() }?;
        unsafe {
            children.SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0))?;
            children.SetTreeFilter(&control_view)?;
        }
        let walker = unsafe { automation.ControlViewWalker() }?;
        let is_document = unsafe { automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &Var::of_i32(UIA_DocumentControlTypeId.0).0) }?;
        let on_screen = unsafe { automation.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &Var::of_bool(false).0) }?;
        let document = unsafe { automation.CreateAndCondition(&is_document, &on_screen) }?;
        Ok(Uia { automation, cache, children, walker, document, own_pid: unsafe { GetCurrentProcessId() } })
    }

    fn window(&self, hwnd: HWND) -> Option<El> {
        unsafe { self.automation.ElementFromHandleBuildCache(hwnd, &self.cache) }.ok().map(El::read)
    }

    /// The element at `p`, unless it is one of this app's own windows: the
    /// overlay is drawn over what the user means.
    fn at(&self, p: Point) -> Option<El> {
        let pt = POINT { x: p.x.round() as i32, y: p.y.round() as i32 };
        let el = unsafe { self.automation.ElementFromPointBuildCache(pt, &self.cache) }.ok().map(El::read)?;
        (el.pid != self.own_pid).then_some(el)
    }

    fn focused(&self) -> Option<El> {
        unsafe { self.automation.GetFocusedElementBuildCache(&self.cache) }.ok().map(El::read)
    }

    fn children(&self, el: &El) -> Vec<El> {
        let found = unsafe { el.ui.BuildUpdatedCache(&self.children) }.and_then(|e| unsafe { e.GetCachedChildren() });
        let Ok(found) = found else { return Vec::new() };
        let count = unsafe { found.Length() }.unwrap_or(0);
        (0..count)
            .filter_map(|i| unsafe { found.GetElement(i) }.ok())
            .map(|child| {
                let mut child = El::read(child);
                if el.role == "AXMenuBar" && child.role == "AXMenuItem" {
                    child.role = "AXMenuBarItem";
                }
                child
            })
            .collect()
    }

    fn parent(&self, el: &El) -> Option<El> {
        unsafe { self.walker.GetParentElementBuildCache(&el.ui, &self.cache) }.ok().map(El::read)
    }

    /// The first document shown in `window`. Chromium and Gecko expose only
    /// the selected tab's page, so this is the page in view.
    fn document_in(&self, window: &El) -> Option<El> {
        unsafe { window.ui.FindFirstBuildCache(TreeScope_Descendants, &self.document, &self.cache) }.ok().map(El::read)
    }

    fn page_in(&self, window: &El) -> Option<El> {
        self.document_in(window).filter(|d| d.role == "AXWebArea")
    }
}

type Job = Box<dyn FnOnce(&Uia) + Send>;

static JOBS: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();

/// Runs `f` on the UIA thread, started on first use. `None` when UIA is
/// unavailable or did not answer in time.
fn with_uia<R: Send + 'static>(f: impl FnOnce(&Uia) -> R + Send + 'static) -> Option<R> {
    let jobs = JOBS.get_or_init(start).as_ref()?;
    let (tx, rx) = mpsc::sync_channel(1);
    jobs.send(Box::new(move |uia: &Uia| {
        let _ = tx.send(f(uia));
    }))
    .ok()?;
    match rx.recv_timeout(CALL_TIMEOUT) {
        Ok(r) => Some(r),
        Err(e) => {
            tracing::warn!("UI Automation did not answer: {e}");
            None
        }
    }
}

fn start() -> Option<mpsc::Sender<Job>> {
    let (jobs, queue) = mpsc::channel::<Job>();
    let (ready, started) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new().name("uia".into()).spawn(move || {
        if unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.0.is_null() {
            tracing::warn!("UI Automation thread is not per-monitor DPI aware; its coordinates may be scaled");
        }
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            tracing::warn!("COM did not start for UI Automation: {e}");
            let _ = ready.send(false);
            return;
        }
        let uia = match Uia::new() {
            Ok(uia) => uia,
            Err(e) => {
                tracing::warn!("UI Automation is unavailable: {e}");
                let _ = ready.send(false);
                return;
            }
        };
        let _ = ready.send(true);
        for job in queue {
            if std::panic::catch_unwind(AssertUnwindSafe(|| job(&uia))).is_err() {
                tracing::warn!("a UI Automation call panicked");
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("could not start the UI Automation thread: {e}");
        return None;
    }
    started.recv().ok()?.then_some(jobs)
}

fn foreground() -> Option<HWND> {
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.is_invalid()).then_some(hwnd)
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// The process whose content `hwnd` shows: for a Store app, the app inside
/// the frame rather than the frame's host.
fn app_pid(hwnd: HWND) -> u32 {
    let pid = window_pid(hwnd);
    if class_name(hwnd) != STORE_FRAME_CLASS {
        return pid;
    }
    child_windows(hwnd).into_iter().map(window_pid).find(|&p| p != pid && p != 0).unwrap_or(pid)
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn window_title(hwnd: HWND) -> String {
    // Unlike GetWindowText, never sends a message, so a hung window cannot block it.
    let mut buf = [0u16; 512];
    let len = unsafe { InternalGetWindowText(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len])
}

unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
    unsafe { (*(out.0 as *mut Vec<HWND>)).push(hwnd) };
    true.into()
}

fn child_windows(hwnd: HWND) -> Vec<HWND> {
    let mut out: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumChildWindows(Some(hwnd), Some(collect), LPARAM(&mut out as *mut Vec<HWND> as isize)) };
    out
}

/// Top-level windows shown on this desktop, minimised ones included, front to back.
fn top_windows() -> Vec<HWND> {
    let mut out: Vec<HWND> = Vec::new();
    if let Err(e) = unsafe { EnumWindows(Some(collect), LPARAM(&mut out as *mut Vec<HWND> as isize)) } {
        tracing::warn!("could not list windows: {e}");
    }
    out.retain(|&w| unsafe { IsWindowVisible(w) }.as_bool() && !cloaked(w));
    out
}

/// Hidden by the shell though nominally visible: another virtual desktop, or a suspended Store app.
fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    let got = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut value as *mut u32 as *mut _, size_of::<u32>() as u32) };
    got.is_ok() && value != 0
}

/// Whether the window shows web content, whose tree is built only on demand.
fn hosts_web(hwnd: HWND) -> bool {
    let class = class_name(hwnd);
    WEB_WINDOW_CLASSES.iter().any(|c| class.starts_with(c)) || child_windows(hwnd).into_iter().any(|w| class_name(w) == RENDER_WIDGET_CLASS)
}

/// The window's frame as drawn, without the invisible resize border, in physical pixels.
fn window_frame(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    let drawn = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut _, size_of::<RECT>() as u32) };
    if drawn.is_err() {
        unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    }
    rect_from(r)
}

fn process_path(pid: u32) -> Option<PathBuf> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let got = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    let _ = unsafe { CloseHandle(process) };
    got.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

static NAMES: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

/// What the user calls the app: its executable's description, else its file name.
fn app_name(exe: &Path) -> String {
    if let Some(name) = NAMES.lock().unwrap_or_else(PoisonError::into_inner).get(exe) {
        return name.clone();
    }
    let stem = || exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = file_description(exe).unwrap_or_else(stem);
    NAMES.lock().unwrap_or_else(PoisonError::into_inner).insert(exe.to_path_buf(), name.clone());
    name
}

fn file_description(exe: &Path) -> Option<String> {
    let path = HSTRING::from(exe);
    let size = unsafe { GetFileVersionInfoSizeW(&path, None) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()) }.ok()?;
    let query = |key: &str| -> Option<(*const u16, usize)> {
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        let found = unsafe { VerQueryValueW(data.as_ptr().cast(), &HSTRING::from(key), &mut ptr, &mut len) };
        (found.as_bool() && !ptr.is_null() && len > 0).then_some((ptr as *const u16, len as usize))
    };
    let mut languages = vec![(0x0409u16, 0x04b0u16)];
    if let Some((ptr, len)) = query(r"\VarFileInfo\Translation") {
        let pairs = unsafe { std::slice::from_raw_parts(ptr, len / 2) };
        languages.splice(0..0, pairs.as_chunks::<2>().0.iter().map(|&[language, codepage]| (language, codepage)));
    }
    languages.into_iter().find_map(|(language, codepage)| {
        let (ptr, len) = query(&format!(r"\StringFileInfo\{language:04x}{codepage:04x}\FileDescription"))?;
        let chars = unsafe { std::slice::from_raw_parts(ptr, len) };
        let text = String::from_utf16_lossy(chars).trim_end_matches('\0').trim().to_string();
        (!text.is_empty()).then_some(text)
    })
}

pub fn frontmost_app() -> Option<FrontApp> {
    let hwnd = foreground()?;
    let pid = app_pid(hwnd);
    let exe = process_path(pid);
    let name = exe.as_deref().map(app_name).filter(|n| !n.is_empty()).unwrap_or_else(|| window_title(hwnd));
    let bundle = exe.as_deref().and_then(Path::file_name).map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    Some(FrontApp { pid: pid as i32, name, bundle })
}

/// The foreground window; none when the desktop or taskbar has the foreground.
pub fn focused_window() -> Option<Window> {
    let hwnd = foreground()?;
    if unsafe { IsIconic(hwnd) }.as_bool() || SHELL_CLASSES.contains(&class_name(hwnd).as_str()) {
        return None;
    }
    Some(Window { pid: app_pid(hwnd) as i32, title: window_title(hwnd), frame: window_frame(hwnd)? })
}

/// The foreground window, in physical virtual-screen pixels.
pub fn focused_window_frame() -> Option<Rect> {
    focused_window().map(|w| w.frame)
}

pub fn focused_is_secure_field() -> bool {
    with_uia(|u| u.focused().is_some_and(|f| f.password)).unwrap_or(false)
}

/// The chain of elements under `p`, deepest first: what a click there lands on.
pub fn chain_at(p: Point) -> Vec<String> {
    with_uia(move |u| {
        let mut out = Vec::new();
        let mut el = u.at(p);
        while let Some(e) = el.take() {
            let label = e.own_labels().into_iter().next().unwrap_or_default();
            let frame = e.rect.map(|r| format!("{:.0},{:.0} {:.0}×{:.0}", r.x, r.y, r.width, r.height)).unwrap_or_default();
            out.push(format!("{} {} {label:?} [{}] {frame}", e.role, e.kind, e.patterns.names().join(",")));
            if e.role == "AXWindow" || out.len() > 30 {
                break;
            }
            el = u.parent(&e);
        }
        out
    })
    .unwrap_or_default()
}

/// How much of the frontmost app's tree a walk reaches, by role.
pub fn walk_stats() -> (usize, Duration, Vec<(String, usize)>) {
    let started = Instant::now();
    let roles = with_uia(|u| walk(u).iter().map(|n| n.el.role).collect::<Vec<_>>()).unwrap_or_default();
    (roles.len(), started.elapsed(), tally(roles.into_iter()))
}

struct Node {
    el: El,
    /// Inside a web page rather than the browser or app around it.
    in_page: bool,
}

static ENABLED: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(Default::default);

/// Every element of the foreground app's windows, the page in view first.
/// Chromium and Gecko build their tree only once a client asks, and pages
/// build theirs after loading, so an empty page is waited for briefly.
fn walk(u: &Uia) -> Vec<Node> {
    let Some(hwnd) = foreground() else { return Vec::new() };
    let web = hosts_web(hwnd);
    let first_time = ENABLED.lock().unwrap_or_else(PoisonError::into_inner).insert(app_pid(hwnd));
    if first_time && web {
        let _ = u.window(hwnd);
        std::thread::sleep(Duration::from_millis(400));
    }
    let started = Instant::now();
    loop {
        let (nodes, settled) = walk_once(u, hwnd, web);
        tracing::debug!(visited = nodes.len(), settled, elapsed_ms = started.elapsed().as_millis() as u64, "uia walk");
        if settled || started.elapsed() > SETTLE {
            return nodes;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// The app's other windows: dialogs, palettes and open menus.
fn other_windows(hwnd: HWND) -> Vec<HWND> {
    let pid = window_pid(hwnd);
    // Every Store app shares the frame host's process; their frames are not one app.
    let framed = class_name(hwnd) == STORE_FRAME_CLASS;
    top_windows()
        .into_iter()
        .filter(|&w| w != hwnd && window_pid(w) == pid && !unsafe { IsIconic(w) }.as_bool())
        .filter(|&w| !(framed && class_name(w) == STORE_FRAME_CLASS))
        .collect()
}

/// One bounded pass; `false` if a web app's page has no content yet.
fn walk_once(u: &Uia, hwnd: HWND, web: bool) -> (Vec<Node>, bool) {
    let Some(window) = u.window(hwnd) else { return (Vec::new(), true) };
    // Pages hold the whole document; parts scrolled out of the window are
    // skipped, or they use up the time budget.
    let visible = window.rect;
    let page = if web { u.page_in(&window) } else { None };
    let settled = !web || page.as_ref().is_some_and(|p| !u.children(p).is_empty());
    let mut roots = Vec::new();
    roots.extend(page.map(|p| (p, true)));
    roots.push((window, false));
    roots.extend(other_windows(hwnd).into_iter().filter_map(|w| u.window(w)).map(|w| (w, false)));

    let started = Instant::now();
    let mut seen = HashSet::new();
    let mut nodes = Vec::new();
    'roots: for root in roots {
        let mut queue = VecDeque::from([(root, 0)]);
        while let Some(((el, in_page), depth)) = queue.pop_front() {
            if nodes.len() >= MAX_NODES || started.elapsed() > BUDGET {
                break 'roots;
            }
            if let Some(id) = el.id
                && !seen.insert(id)
            {
                continue;
            }
            if in_page
                && depth > 0
                && let Some(window) = visible
                && el.rect.is_none_or(|r| !overlaps(window, r))
            {
                continue;
            }
            // Each child list is a round trip: text has none worth having, a
            // closed menu's items are not on screen.
            let leaf = depth >= MAX_DEPTH || el.role == "AXStaticText" || (el.role == "AXMenuBarItem" && el.collapsed);
            let in_page = in_page || el.role == "AXWebArea";
            if !leaf {
                queue.extend(u.children(&el).into_iter().map(|c| ((c, in_page), depth + 1)));
            }
            nodes.push(Node { el, in_page });
        }
    }
    (nodes, settled)
}

/// The text of the foreground window's page or document (or the window
/// itself when it shows neither), in reading order, including what is
/// scrolled out of view: the title and up to `limit` characters, and whether
/// it was cut short.
pub fn read_text(limit: usize) -> Option<(String, String, bool)> {
    with_uia(move |u| read_text_in(u, limit)).flatten()
}

fn read_text_in(u: &Uia, limit: usize) -> Option<(String, String, bool)> {
    let hwnd = foreground()?;
    let window = u.window(hwnd)?;
    let title = Some(window.name.clone()).filter(|t| !t.is_empty()).or_else(|| frontmost_app().map(|a| a.name)).unwrap_or_default();
    let started = Instant::now();
    let root = u.document_in(&window).unwrap_or(window);
    if let Some((text, cut)) = document_text(&root, limit) {
        tracing::debug!(chars = text.len(), ms = started.elapsed().as_millis() as u64, cut, "read text pattern");
        return Some((title, text, cut));
    }

    let mut text = String::new();
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    let mut cut = false;
    while let Some(el) = stack.pop() {
        if text.len() >= limit || started.elapsed() > READ_BUDGET {
            cut = true;
            break;
        }
        if let Some(id) = el.id
            && !seen.insert(id)
        {
            continue;
        }
        if BLOCK_ROLES.contains(&el.role) {
            new_line(&mut text);
        }
        let own = match el.role {
            "AXStaticText" => Some(el.name.clone()),
            "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" => Some(&el.value).filter(|v| !v.is_empty()).map(|v| format!("[{v}]")),
            "AXImage" => Some(&el.name).filter(|d| !d.is_empty()).map(|d| format!("[image: {d}]")),
            _ => None,
        };
        if let Some(own) = own {
            push_words(&mut text, &own);
        }
        if el.role != "AXStaticText" {
            let mut children = u.children(&el);
            children.reverse();
            stack.extend(children);
        }
    }
    tracing::debug!(chars = text.len(), ms = started.elapsed().as_millis() as u64, cut, "read text");
    let text: String = text.chars().take(limit).collect();
    Some((title, text, cut))
}

/// A document's whole text through its text pattern, which browsers and
/// editors answer in one call; `None` when it has none to give.
fn document_text(el: &El, limit: usize) -> Option<(String, bool)> {
    if !el.patterns.text {
        return None;
    }
    let pattern: IUIAutomationTextPattern = unsafe { el.ui.GetCurrentPatternAs(UIA_TextPatternId) }.ok()?;
    let range = unsafe { pattern.DocumentRange() }.ok()?;
    // Tidying shrinks the text, so ask for more than will be kept.
    let asked = limit.saturating_mul(2).saturating_add(1).min(i32::MAX as usize);
    let raw = String::from_utf16_lossy(&unsafe { range.GetText(asked as i32) }.ok()?);
    let text = tidy(&raw);
    if text.is_empty() {
        return None;
    }
    let cut = raw.encode_utf16().count() >= asked || text.chars().count() > limit;
    Some((text.chars().take(limit).collect(), cut))
}

/// Text as read out: each line's whitespace collapsed, blank lines and
/// embedded-object placeholders dropped.
fn tidy(raw: &str) -> String {
    raw.replace('\u{fffc}', " ")
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The selected text in `el`, if it holds text.
fn selected_text(el: &El) -> Option<String> {
    if !el.patterns.text {
        return None;
    }
    let pattern: IUIAutomationTextPattern = unsafe { el.ui.GetCurrentPatternAs(UIA_TextPatternId) }.ok()?;
    let ranges = unsafe { pattern.GetSelection() }.ok()?;
    if unsafe { ranges.Length() }.ok()? < 1 {
        return None;
    }
    let first = unsafe { ranges.GetElement(0) }.ok()?;
    Some(String::from_utf16_lossy(&unsafe { first.GetText(SELECTION_LIMIT as i32 + 1) }.ok()?))
}

/// Whether clicking the element does something: a control by role, or
/// anything that can be invoked or toggled, which is how browsers expose a
/// `<div>` with a click handler.
fn actionable(el: &El) -> bool {
    if ACTIONABLE_ROLES.contains(&el.role) {
        return true;
    }
    !CONTAINER_ROLES.contains(&el.role) && el.role != "AXWindow" && el.patterns.press()
}

/// An element's own labels; for a control without one, the text inside it.
fn labels(u: &Uia, el: &El, control: bool) -> Vec<String> {
    let own = el.own_labels();
    if !own.is_empty() || !control {
        return own;
    }
    let mut texts = Vec::new();
    caption(u, el, CAPTION_DEPTH, &mut texts);
    texts
}

fn caption(u: &Uia, el: &El, depth: usize, out: &mut Vec<String>) {
    for child in u.children(el).iter().take(6) {
        if out.len() >= 4 {
            return;
        }
        match child.role {
            "AXStaticText" | "AXImage" => out.extend(Some(child.name.clone()).filter(|n| !n.is_empty())),
            _ if depth > 1 => caption(u, child, depth - 1, out),
            _ => {}
        }
    }
}

fn labelled_as(u: &Uia, el: &El, control: bool, in_page: bool) -> Option<Labelled> {
    let label = labels(u, el, control).into_iter().find(|l| !l.trim().is_empty())?;
    Some(Labelled { rect: el.rect?, role: el.role.to_string(), label: label.trim().to_string(), in_page })
}

fn labelled(u: &Uia, node: &Node) -> Option<Labelled> {
    labelled_as(u, &node.el, ACTIONABLE_ROLES.contains(&node.el.role), node.in_page)
}

/// The control `el` belongs to: itself, or the nearest ancestor that is one,
/// short of a container. Its name falls back to `fallback` when it has none.
fn control_from(u: &Uia, el: El, fallback: Option<&str>, in_page: bool) -> Option<Labelled> {
    let mut el = el;
    for _ in 0..6 {
        if CONTAINER_ROLES.contains(&el.role) || el.role == "AXWindow" {
            return None;
        }
        if actionable(&el) {
            return labelled_as(u, &el, true, in_page).or_else(|| {
                Some(Labelled {
                    rect: el.rect?,
                    label: fallback.map_or_else(|| el.role.trim_start_matches("AX").to_string(), str::to_string),
                    role: el.role.to_string(),
                    in_page,
                })
            });
        }
        el = u.parent(&el)?;
    }
    None
}

/// Every element in the foreground app whose label matches `query`, best
/// first. Text inside a control stands for that control.
pub fn find(query: &str, role: Option<&str>) -> Vec<Match> {
    let query = query.trim().to_lowercase();
    let role = role.map(str::to_string);
    with_uia(move |u| {
        let wanted = role_filter(role.as_deref());
        let mut matches: Vec<Match> = walk(u)
            .into_iter()
            .filter(|n| wanted(n.el.role))
            .filter_map(|n| {
                let control = actionable(&n.el);
                let names = labels(u, &n.el, control);
                let (score, text) =
                    names.iter().filter_map(|t| Some((crate::text_match::score(t, &query)?, t))).max_by_key(|(score, _)| *score)?;
                let text = text.clone();
                let own = labelled_as(u, &n.el, control, n.in_page);
                let element = match control {
                    true => own?,
                    false => match control_from(u, n.el, Some(&text), n.in_page) {
                        Some(c) => return Some(Match { element: c, score, actionable: true }),
                        None => own?,
                    },
                };
                Some(Match { element, score, actionable: control })
            })
            .collect();
        rank(&mut matches);
        matches
    })
    .unwrap_or_default()
}

/// Labelled elements of standard control roles: the benchmark's answer key.
pub fn actionable_elements() -> Vec<Labelled> {
    with_uia(|u| walk(u).iter().filter(|n| ACTIONABLE_ROLES.contains(&n.el.role)).filter_map(|n| labelled(u, n)).collect())
        .unwrap_or_default()
}

/// What can be clicked, by name: controls by role, and whatever can be
/// invoked or toggled. Text that does nothing when clicked is left out; the
/// model reads it on the screenshot. Menu bar items are left out too; the
/// model opens menus with keys or by name.
pub fn controls() -> Vec<Labelled> {
    with_uia(|u| {
        let mut out: Vec<Labelled> = Vec::new();
        for node in walk(u) {
            if node.el.role == "AXMenuBarItem" || !actionable(&node.el) {
                continue;
            }
            let Some(l) = labelled_as(u, &node.el, true, node.in_page) else { continue };
            add_control(&mut out, l);
        }
        out
    })
    .unwrap_or_default()
}

/// Whether the element at `p`, or one of its near ancestors, still carries
/// `label`: a single hit-test that tells a remembered position is current.
pub fn label_at(p: Point, label: &str) -> bool {
    let label = label.to_string();
    with_uia(move |u| {
        let mut el = u.at(p);
        for _ in 0..5 {
            let Some(e) = el.take() else { return false };
            if labels(u, &e, actionable(&e)).iter().any(|l| l.trim() == label) {
                return true;
            }
            el = u.parent(&e);
        }
        false
    })
    .unwrap_or(false)
}

/// The control a click at `p` lands on: the nearest element at or above the
/// deepest one there that is a control by role or by its patterns.
pub fn control_at(p: Point) -> Option<Labelled> {
    with_uia(move |u| control_from(u, u.at(p)?, None, false)).flatten()
}

pub fn attention() -> Option<Attention> {
    let mut pt = POINT::default();
    unsafe { GetPhysicalCursorPos(&mut pt) }.ok()?;
    let pointer = Point::new(pt.x as f64, pt.y as f64);
    frontmost_app()?;
    with_uia(move |u| {
        let hit = u.at(pointer);
        let under_pointer = hit.clone().and_then(|e| control_from(u, e, None, false)).map(|c| describe(&c.role, &c.label)).or_else(|| {
            let e = hit?;
            let label = labels(u, &e, false).into_iter().next()?;
            Some(describe_text(e.role, &label))
        });
        let focused = u.focused().filter(|f| f.pid != u.own_pid);
        let selection = focused.as_ref().and_then(selected_text).map(|s| clip(s.trim(), SELECTION_LIMIT)).filter(|s| !s.is_empty());
        let focused = focused.and_then(|f| {
            // A web page has the keyboard whenever nothing in it does: not news.
            if matches!(f.role, "AXWebArea" | "AXWindow" | "AXApplication") {
                return None;
            }
            let label = labels(u, &f, true).into_iter().next().unwrap_or_default();
            Some(describe(f.role, &clip(&label, 80)))
        });
        Attention { pointer, under_pointer, focused, selection }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_type_has_one_role() {
        let mut seen = HashSet::new();
        for (control_type, name, role) in ROLES {
            assert!(seen.insert(control_type.0), "{name} is listed twice");
            assert!(role.starts_with("AX"), "{name} maps to {role}");
            assert_eq!(type_name(*control_type), *name);
        }
        assert_eq!(ROLES.len(), 41, "a UIA control type is missing");
    }

    #[test]
    fn control_types_map_onto_the_macos_vocabulary() {
        let plain = RoleHints::default();
        for (control_type, role) in [
            (UIA_ButtonControlTypeId, "AXButton"),
            (UIA_HyperlinkControlTypeId, "AXLink"),
            (UIA_EditControlTypeId, "AXTextField"),
            (UIA_MenuItemControlTypeId, "AXMenuItem"),
            (UIA_CheckBoxControlTypeId, "AXCheckBox"),
            (UIA_TabItemControlTypeId, "AXTab"),
            (UIA_TextControlTypeId, "AXStaticText"),
            (UIA_WindowControlTypeId, "AXWindow"),
            (UIA_SplitButtonControlTypeId, "AXMenuButton"),
            (UIA_TreeItemControlTypeId, "AXRow"),
        ] {
            assert_eq!(role_of(control_type, plain), role);
        }
        assert_eq!(role_of(UIA_CONTROLTYPE_ID(1), plain), "AXUnknown");
    }

    #[test]
    fn roles_that_depend_on_more_than_the_control_type() {
        let web = RoleHints { web: true, ..Default::default() };
        assert_eq!(role_of(UIA_DocumentControlTypeId, web), "AXWebArea");
        assert_eq!(role_of(UIA_DocumentControlTypeId, RoleHints::default()), "AXTextArea");
        assert_eq!(role_of(UIA_ComboBoxControlTypeId, RoleHints::default()), "AXPopUpButton");
        assert_eq!(role_of(UIA_ComboBoxControlTypeId, RoleHints { editable: true, ..Default::default() }), "AXComboBox");
        assert_eq!(role_of(UIA_ListItemControlTypeId, RoleHints::default()), "AXGroup");
        assert_eq!(role_of(UIA_ListItemControlTypeId, RoleHints { selectable: true, ..Default::default() }), "AXRow");
    }

    #[test]
    fn mapped_roles_shorten_to_what_the_model_can_do() {
        let short = |t, hints| crate::elements::short_role(role_of(t, hints));
        assert_eq!(short(UIA_EditControlTypeId, RoleHints::default()), "field");
        assert_eq!(short(UIA_ComboBoxControlTypeId, RoleHints::default()), "menu");
        assert_eq!(short(UIA_HyperlinkControlTypeId, RoleHints::default()), "link");
    }

    #[test]
    fn rects_are_physical_pixels_and_empty_ones_are_none() {
        let r = rect_from(RECT { left: -1920, top: 100, right: -1820, bottom: 140 }).unwrap();
        assert_eq!(r, Rect { x: -1920.0, y: 100.0, width: 100.0, height: 40.0 });
        assert!(rect_from(RECT::default()).is_none());
        assert!(rect_from(RECT { left: 5, top: 5, right: 6, bottom: 50 }).is_none());
    }

    #[test]
    fn overlap_needs_a_shared_area() {
        let a = Rect { x: 0.0, y: 0.0, width: 100.0, height: 100.0 };
        assert!(overlaps(a, Rect { x: 50.0, y: 50.0, width: 100.0, height: 100.0 }));
        assert!(!overlaps(a, Rect { x: 100.0, y: 0.0, width: 10.0, height: 10.0 }));
        assert!(!overlaps(a, Rect { x: 0.0, y: -20.0, width: 10.0, height: 20.0 }));
    }

    #[test]
    fn variants_hold_what_they_were_given() {
        assert_eq!(Var::of_i32(50030).i32(), Some(50030));
        assert!(Var::of_bool(true).bool());
        assert!(!Var::of_bool(false).bool());
        assert_eq!(Var::of_i32(1).string(), "");
        assert!(Var(VARIANT::default()).i32().is_none());
    }

    #[test]
    fn invoking_or_toggling_counts_as_a_press() {
        assert!(Patterns { invoke: true, ..Default::default() }.press());
        assert!(Patterns { toggle: true, ..Default::default() }.press());
        assert!(!Patterns { select: true, expand: true, value: true, text: true, ..Default::default() }.press());
        assert_eq!(Patterns { invoke: true, text: true, ..Default::default() }.names(), vec!["Invoke", "Text"]);
    }

    #[test]
    fn text_is_tidied_line_by_line() {
        assert_eq!(tidy("  Title \r\n\r\n\tBody   text\u{fffc}here \n \n"), "Title\nBody text here");
        assert_eq!(tidy(" \n\t"), "");
    }
}
