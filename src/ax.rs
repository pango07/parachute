//! Accessibility: finding a control by its label, reading the focused element
//! and the frontmost app. Pixels from the video feed are the primary signal;
//! this is the precise fallback when the model knows what it wants by name.
//!
//! Roles use the macOS vocabulary (`AXButton`, `AXTextField`, ...) on every
//! platform: shared code and the model's text are written in it, and Windows
//! maps UI Automation control types onto it.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::time::Duration;

use crate::geom::Point;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

pub struct FrontApp {
    pub pid: i32,
    pub name: String,
    /// The bundle identifier on macOS; the executable's file name on Windows.
    pub bundle: String,
}

/// A window as seen at one moment.
#[derive(Clone, Debug)]
pub struct Window {
    pub pid: i32,
    pub title: String,
    pub frame: Rect,
}

/// A rectangle in global display coordinates, top-left origin: points on
/// macOS, physical virtual-screen pixels on Windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn center(&self) -> Point {
        Point::new(self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn contains(&self, p: Point, slack: f64) -> bool {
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

/// Where the user's attention probably is when they speak: what is under the
/// pointer, which element has the keyboard, and any selected text. Each is a
/// short description, with the role first.
pub struct Attention {
    pub pointer: Point,
    pub under_pointer: Option<String>,
    pub focused: Option<String>,
    pub selection: Option<String>,
}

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
const READ_BUDGET: Duration = Duration::from_millis(2500);
/// Roles that start a new line when reading text out.
const BLOCK_ROLES: &[&str] = &["AXHeading", "AXParagraph", "AXRow", "AXCell", "AXListItem", "AXGroup", "AXButton", "AXLink"];
/// How deep under a control to look for the text that names it.
const CAPTION_DEPTH: usize = 3;
const SELECTION_LIMIT: usize = 400;

/// How many elements a walk reached of each role, most common first.
fn tally<'a>(roles: impl Iterator<Item = &'a str>) -> Vec<(String, usize)> {
    let mut counts = HashMap::<String, usize>::new();
    for role in roles {
        *counts.entry(role.to_string()).or_default() += 1;
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by_key(|(_, n)| Reverse(*n));
    counts
}

/// Whether a role is the one a search was narrowed to, if any, compared
/// without case or the `AX` prefix.
fn role_filter(role: Option<&str>) -> impl Fn(&str) -> bool {
    let wanted = role.map(|r| r.trim().to_lowercase().trim_start_matches("ax").to_string());
    move |role| wanted.as_deref().is_none_or(|f| role.to_lowercase().trim_start_matches("ax") == f)
}

/// Controls before text, then the best match first.
fn rank(matches: &mut [Match]) {
    matches.sort_by_key(|m| (Reverse(m.actionable), Reverse(m.score)));
}

/// Lists `l` among the controls, unless it is too large to be one control or
/// sits inside an outer one of the same name.
fn add_control(out: &mut Vec<Labelled>, l: Labelled) {
    if l.in_page && (l.rect.width > MAX_PAGE_CONTROL.0 || l.rect.height > MAX_PAGE_CONTROL.1) {
        return;
    }
    // A tile and the button inside it often share a name; keep the outer one.
    if out.iter().any(|o| o.label == l.label && o.rect.contains(l.rect.center(), 0.0)) {
        return;
    }
    out.push(l);
}

/// Starts a new line of text read out, unless one was just started.
fn new_line(text: &mut String) {
    if !text.ends_with('\n') && !text.is_empty() {
        text.push('\n');
    }
}

/// Adds an element's own text to what is read out, its whitespace collapsed.
fn push_words(text: &mut String, own: &str) {
    let own = own.split_whitespace().collect::<Vec<_>>().join(" ");
    if own.is_empty() {
        return;
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push(' ');
    }
    text.push_str(&own);
}

/// A control as the user's attention is described: short role and name.
fn describe(role: &str, label: &str) -> String {
    format!("{} \"{}\"", crate::elements::short_role(role), label.trim())
}

/// Something under the pointer that is not a control: its role and text.
fn describe_text(role: &str, label: &str) -> String {
    format!("{} \"{}\"", role.trim_start_matches("AX").to_lowercase(), clip(label, 120))
}

fn clip(s: &str, limit: usize) -> String {
    match s.char_indices().nth(limit) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labelled(label: &str, x: f64, width: f64, in_page: bool) -> Labelled {
        Labelled { rect: Rect { x, y: 0.0, width, height: 20.0 }, role: "AXButton".into(), label: label.into(), in_page }
    }

    #[test]
    fn roles_are_tallied_most_common_first() {
        let t = tally(["AXButton", "AXLink", "AXButton"].into_iter());
        assert_eq!(t[0], ("AXButton".to_string(), 2));
        assert_eq!(t[1], ("AXLink".to_string(), 1));
    }

    #[test]
    fn a_role_filter_ignores_case_and_the_prefix() {
        let f = role_filter(Some(" button "));
        assert!(f("AXButton"));
        assert!(!f("AXLink"));
        assert!(role_filter(Some("AXLink"))("AXLink"));
        assert!(role_filter(None)("AXAnything"));
    }

    #[test]
    fn controls_rank_before_text_then_by_score() {
        let m = |score, actionable| Match { element: labelled("x", 0.0, 10.0, false), score, actionable };
        let mut all = vec![m(100, false), m(70, true), m(90, true)];
        rank(&mut all);
        assert_eq!(all.iter().map(|m| (m.score, m.actionable)).collect::<Vec<_>>(), vec![(90, true), (70, true), (100, false)]);
    }

    #[test]
    fn oversized_page_elements_and_inner_namesakes_are_not_controls() {
        let mut out = Vec::new();
        add_control(&mut out, labelled("Tile", 0.0, 200.0, true));
        add_control(&mut out, labelled("Tile", 50.0, 20.0, true));
        add_control(&mut out, labelled("Banner", 0.0, MAX_PAGE_CONTROL.0 + 1.0, true));
        add_control(&mut out, labelled("Toolbar", 0.0, MAX_PAGE_CONTROL.0 + 1.0, false));
        assert_eq!(out.iter().map(|l| l.label.as_str()).collect::<Vec<_>>(), vec!["Tile", "Toolbar"]);
    }

    #[test]
    fn text_is_read_out_in_words_and_lines() {
        let mut text = String::new();
        new_line(&mut text);
        push_words(&mut text, "  Hello\n  world ");
        push_words(&mut text, "again");
        new_line(&mut text);
        new_line(&mut text);
        push_words(&mut text, "   ");
        push_words(&mut text, "Next");
        assert_eq!(text, "Hello world again\nNext");
    }

    #[test]
    fn descriptions_are_short_and_clipped() {
        assert_eq!(describe("AXTextField", " Search "), "field \"Search\"");
        assert_eq!(describe_text("AXStaticText", &"a".repeat(130)), format!("statictext \"{}…\"", "a".repeat(120)));
        assert_eq!(clip("café", 3), "caf…");
        assert_eq!(clip("café", 4), "café");
    }
}
