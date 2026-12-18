//! Stable numeric IDs for the controls on screen, so the model can name a
//! target in a token or two, and the changes since it last looked, so it
//! does not re-read the whole screen after every action.

use std::collections::HashMap;

use crate::ax::{Labelled, Rect};
use crate::capture::Geometry;
use crate::grid::GRID;

/// A grid move smaller than this is not reported.
const MOVE_THRESHOLD: i32 = 10;
const LABEL_CHARS: usize = 60;

#[derive(Clone)]
pub struct Element {
    pub id: u32,
    pub label: String,
    pub role: String,
    pub rect: Rect,
}

/// The same control keeps its ID while its app, role and name stay the
/// same; repeated names are told apart by their order on screen.
type Key = (String, String, String, usize);

/// Who reads the list. Each is sent the changes since it last looked.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Viewer {
    Voice,
    Worker,
}

/// What a viewer was last shown: ID to grid position, and the app.
#[derive(Default)]
struct Shown {
    at: HashMap<u32, (i32, i32)>,
    app: String,
}

#[derive(Default)]
pub struct Registry {
    ids: HashMap<Key, u32>,
    next: u32,
    app: String,
    current: Vec<Element>,
    shown: HashMap<Viewer, Shown>,
}

impl Registry {
    pub fn update(&mut self, app: &str, listed: Vec<Labelled>) {
        let mut seen: HashMap<(String, String), usize> = HashMap::new();
        self.current = listed
            .into_iter()
            .map(|l| {
                let ordinal = seen.entry((l.role.clone(), l.label.clone())).or_default();
                let key = (app.to_string(), l.role.clone(), l.label.clone(), *ordinal);
                *ordinal += 1;
                let next = &mut self.next;
                let id = *self.ids.entry(key).or_insert_with(|| {
                    *next += 1;
                    *next
                });
                Element { id, label: l.label, role: l.role, rect: l.rect }
            })
            .collect();
        self.app = app.to_string();
    }

    pub fn get(&self, id: u32) -> Option<&Element> {
        self.current.iter().find(|e| e.id == id)
    }

    /// The first `limit` controls, as the model should read them: the whole
    /// list when asked, after switching apps or when most of it changed;
    /// otherwise only what changed since it last looked.
    pub fn render(&mut self, viewer: Viewer, g: Geometry, limit: usize, full: bool) -> String {
        let shown = self.shown.entry(viewer).or_default();
        let listed: Vec<(&Element, (i32, i32))> = self.current.iter().take(limit).map(|e| (e, grid(e.rect, g))).collect();
        let now: HashMap<u32, (i32, i32)> = listed.iter().map(|(e, p)| (e.id, *p)).collect();

        let added: Vec<_> = listed.iter().filter(|(e, _)| !shown.at.contains_key(&e.id)).collect();
        let removed: Vec<u32> = {
            let mut r: Vec<u32> = shown.at.keys().filter(|id| !now.contains_key(id)).copied().collect();
            r.sort_unstable();
            r
        };
        let moved: Vec<_> = listed
            .iter()
            .filter(|(e, p)| {
                shown.at.get(&e.id).is_some_and(|q| (p.0 - q.0).abs() + (p.1 - q.1).abs() > MOVE_THRESHOLD)
            })
            .collect();

        let changes = added.len() + removed.len() + moved.len();
        let whole = full || shown.at.is_empty() || shown.app != self.app || changes * 2 > listed.len().max(1);
        let text = if whole {
            let mut out = format!("Controls in {} (id role \"label\" x,y):", self.app);
            for (e, p) in &listed {
                out.push('\n');
                out.push_str(&line(e, *p));
            }
            out
        } else if changes == 0 {
            "Controls unchanged.".to_string()
        } else {
            let mut out = format!("Controls changed in {}:", self.app);
            for (e, p) in &added {
                out.push_str("\n+");
                out.push_str(&line(e, *p));
            }
            if !removed.is_empty() {
                out.push_str("\n-");
                out.push_str(&removed.iter().map(u32::to_string).collect::<Vec<_>>().join(" -"));
            }
            for (e, p) in &moved {
                out.push_str(&format!("\n~{} {},{}", e.id, p.0, p.1));
            }
            out
        };
        shown.at = now;
        shown.app = self.app.clone();
        text
    }
}

fn grid(r: Rect, g: Geometry) -> (i32, i32) {
    let c = r.center();
    (((c.x - g.x) / g.width * GRID).round() as i32, ((c.y - g.y) / g.height * GRID).round() as i32)
}

fn line(e: &Element, (x, y): (i32, i32)) -> String {
    let label: String = e.label.split_whitespace().collect::<Vec<_>>().join(" ").replace('"', "'").chars().take(LABEL_CHARS).collect();
    format!("{} {} \"{label}\" {x},{y}", e.id, short_role(&e.role))
}

pub fn short_role(role: &str) -> String {
    let role = role.trim_start_matches("AX").to_lowercase();
    match role.as_str() {
        // Listed only because they answer a click: how web pages build buttons.
        "statictext" | "group" | "image" | "genericelement" => "button",
        "textfield" | "textarea" | "searchfield" | "combobox" => "field",
        "popupbutton" | "menubutton" => "menu",
        "radiobutton" => "radio",
        "menuitem" => "item",
        "disclosuretriangle" => "toggle",
        other => other,
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> Geometry {
        Geometry { x: 0.0, y: 0.0, width: 1000.0, height: 1000.0 }
    }

    fn el(label: &str, x: f64) -> Labelled {
        Labelled { rect: Rect { x, y: 100.0, width: 10.0, height: 10.0 }, role: "AXButton".into(), label: label.into(), in_page: true }
    }

    #[test]
    fn keeps_ids_and_reports_only_changes() {
        let mut reg = Registry::default();
        let many: Vec<Labelled> = (0..8).map(|i| el(&format!("B{i}"), i as f64 * 100.0)).collect();
        reg.update("Safari", many);
        let first = reg.render(Viewer::Voice, geometry(), 80, false);
        assert!(first.starts_with("Controls in Safari"), "{first}");
        let id = reg.current[2].id;

        let mut next: Vec<Labelled> = (0..8).filter(|i| *i != 5).map(|i| el(&format!("B{i}"), i as f64 * 100.0)).collect();
        next.push(el("New", 950.0));
        reg.update("Safari", next);
        assert_eq!(reg.current[2].id, id);
        let diff = reg.render(Viewer::Voice, geometry(), 80, false);
        assert!(diff.starts_with("Controls changed"), "{diff}");
        assert!(diff.contains("+") && diff.contains("\"New\""), "{diff}");
        assert!(diff.contains(&format!("-{}", reg.ids[&("Safari".into(), "AXButton".into(), "B5".into(), 0)])), "{diff}");

        let same = reg.current.iter().map(|e| el(&e.label, e.rect.x)).collect();
        reg.update("Safari", same);
        assert_eq!(reg.render(Viewer::Voice, geometry(), 80, false), "Controls unchanged.");
        reg.update("Notes", vec![el("B0", 0.0)]);
        assert!(reg.render(Viewer::Voice, geometry(), 80, false).starts_with("Controls in Notes"));
    }

    #[test]
    fn each_viewer_gets_its_own_changes() {
        let mut reg = Registry::default();
        reg.update("Safari", vec![el("A", 0.0), el("B", 500.0)]);
        reg.render(Viewer::Voice, geometry(), 80, false);
        assert!(reg.render(Viewer::Worker, geometry(), 80, false).starts_with("Controls in Safari"));
        assert_eq!(reg.render(Viewer::Voice, geometry(), 80, false), "Controls unchanged.");
    }

    #[test]
    fn repeated_names_get_distinct_ids() {
        let mut reg = Registry::default();
        reg.update("Chrome", vec![el("More", 0.0), el("More", 500.0)]);
        assert_ne!(reg.current[0].id, reg.current[1].id);
    }
}
