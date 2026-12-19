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
        let mut now: HashMap<u32, (i32, i32)> = listed.iter().map(|(e, p)| (e.id, *p)).collect();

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
        if !whole {
            // A move too small to report is not shown, so the next diff must
            // still be measured from where the viewer last saw the control.
            for (id, at) in now.iter_mut() {
                if let Some(seen) = shown.at.get(id)
                    && !moved.iter().any(|(e, _)| e.id == *id)
                {
                    *at = *seen;
                }
            }
        }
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

    fn labelled(role: &str, label: &str, x: f64, y: f64) -> Labelled {
        Labelled { rect: Rect { x, y, width: 10.0, height: 10.0 }, role: role.into(), label: label.into(), in_page: true }
    }

    fn ids(reg: &Registry) -> Vec<u32> {
        reg.current.iter().map(|e| e.id).collect()
    }

    fn row(n: usize) -> Vec<Labelled> {
        (0..n).map(|i| el(&format!("B{i}"), i as f64 * 100.0)).collect()
    }

    #[test]
    fn ids_follow_the_control_not_its_place_in_the_list() {
        let mut reg = Registry::default();
        reg.update("Safari", vec![el("Back", 0.0), el("Forward", 100.0), el("Reload", 200.0)]);
        let before: HashMap<String, u32> = reg.current.iter().map(|e| (e.label.clone(), e.id)).collect();
        reg.update("Safari", vec![el("Reload", 200.0), el("Back", 0.0), el("Forward", 100.0)]);
        for e in &reg.current {
            assert_eq!(before[&e.label], e.id, "{} changed id", e.label);
        }
    }

    #[test]
    fn ids_start_at_one_and_are_never_reused() {
        let mut reg = Registry::default();
        reg.update("Safari", vec![el("A", 0.0), el("B", 100.0)]);
        assert_eq!(ids(&reg), vec![1, 2]);
        reg.update("Safari", vec![el("A", 0.0)]);
        reg.update("Safari", vec![el("A", 0.0), el("C", 100.0)]);
        assert_eq!(ids(&reg), vec![1, 3], "a new control must not inherit a departed one's id");
        reg.update("Safari", vec![el("B", 100.0)]);
        assert_eq!(ids(&reg), vec![2], "a control that comes back keeps its old id");
    }

    #[test]
    fn ids_belong_to_one_app_and_survive_switching_away() {
        let mut reg = Registry::default();
        reg.update("Safari", vec![el("Share", 0.0)]);
        let safari = ids(&reg);
        reg.update("Notes", vec![el("Share", 0.0)]);
        assert_ne!(ids(&reg), safari, "the same name in another app is another control");
        reg.update("Safari", vec![el("Share", 0.0)]);
        assert_eq!(ids(&reg), safari);
    }

    #[test]
    fn role_is_part_of_a_controls_identity() {
        let mut reg = Registry::default();
        reg.update("Mail", vec![labelled("AXButton", "Reply", 0.0, 0.0), labelled("AXMenuItem", "Reply", 0.0, 50.0)]);
        assert_ne!(reg.current[0].id, reg.current[1].id);
    }

    #[test]
    fn repeated_names_are_numbered_by_order_on_screen() {
        let mut reg = Registry::default();
        reg.update("Chrome", vec![el("More", 0.0), el("More", 500.0), el("More", 900.0)]);
        let [first, second, _] = ids(&reg)[..] else { panic!() };
        // Repeats are told apart only by their order, so when the first goes,
        // the next one takes its place and its id.
        reg.update("Chrome", vec![el("More", 500.0), el("More", 900.0)]);
        assert_eq!(ids(&reg), vec![first, second]);
    }

    #[test]
    fn get_finds_only_controls_on_screen_now() {
        let mut reg = Registry::default();
        reg.update("Safari", vec![el("A", 0.0), el("B", 100.0)]);
        let b = reg.current[1].id;
        assert_eq!(reg.get(b).map(|e| e.label.as_str()), Some("B"));
        reg.update("Safari", vec![el("A", 0.0)]);
        assert!(reg.get(b).is_none());
        assert!(reg.get(999).is_none());
    }

    #[test]
    fn full_list_gives_id_short_role_label_and_grid_position() {
        let mut reg = Registry::default();
        reg.update(
            "Safari",
            vec![labelled("AXButton", "Back", 95.0, 45.0), labelled("AXTextField", "Address", 495.0, 995.0)],
        );
        let out = reg.render(Viewer::Voice, geometry(), 80, false);
        assert_eq!(out, "Controls in Safari (id role \"label\" x,y):\n1 button \"Back\" 100,50\n2 field \"Address\" 500,1000");
    }

    #[test]
    fn grid_positions_are_relative_to_the_captured_display() {
        // A display that is not at the origin and not square.
        let g = Geometry { x: -1920.0, y: 200.0, width: 1920.0, height: 1080.0 };
        let mut reg = Registry::default();
        reg.update("Finder", vec![labelled("AXButton", "Centre", -965.0, 735.0), labelled("AXButton", "Corner", -1925.0, 195.0)]);
        let out = reg.render(Viewer::Voice, g, 80, false);
        assert!(out.contains("1 button \"Centre\" 500,500"), "{out}");
        assert!(out.contains("2 button \"Corner\" 0,0"), "{out}");
    }

    #[test]
    fn labels_are_tidied_for_the_model() {
        let mut reg = Registry::default();
        let long = "x".repeat(LABEL_CHARS + 20);
        reg.update(
            "Safari",
            vec![el("  Say   \"hi\"\n\tthere ", 0.0), el(&long, 100.0), el("caf\u{e9} \u{1f600}", 200.0)],
        );
        let out = reg.render(Viewer::Voice, geometry(), 80, false);
        assert!(out.contains("1 button \"Say 'hi' there\" "), "{out}");
        assert!(out.contains(&format!("2 button \"{}\" ", "x".repeat(LABEL_CHARS))), "{out}");
        assert!(out.contains("3 button \"caf\u{e9} \u{1f600}\" "), "{out}");
    }

    #[test]
    fn roles_are_shortened_to_what_the_model_can_do_with_them() {
        for (role, short) in [
            ("AXButton", "button"),
            ("AXStaticText", "button"),
            ("AXGroup", "button"),
            ("AXImage", "button"),
            ("AXGenericElement", "button"),
            ("AXTextField", "field"),
            ("AXTextArea", "field"),
            ("AXSearchField", "field"),
            ("AXComboBox", "field"),
            ("AXPopUpButton", "menu"),
            ("AXMenuButton", "menu"),
            ("AXRadioButton", "radio"),
            ("AXMenuItem", "item"),
            ("AXDisclosureTriangle", "toggle"),
            ("AXCheckBox", "checkbox"),
            ("AXLink", "link"),
            ("AXTab", "tab"),
        ] {
            assert_eq!(short_role(role), short, "{role}");
        }
    }

    #[test]
    fn diff_lists_added_then_removed_then_moved() {
        let mut reg = Registry::default();
        reg.update("Safari", row(10));
        reg.render(Viewer::Voice, geometry(), 80, false);
        let gone = [reg.current[3].id, reg.current[7].id];
        let shifted = reg.current[1].id;

        let mut next = row(10);
        next.remove(7);
        next.remove(3);
        next[1].rect.y += 50.0;
        next.push(el("New", 950.0));
        reg.update("Safari", next);
        let new = reg.current.last().unwrap().id;
        let out = reg.render(Viewer::Voice, geometry(), 80, false);
        assert_eq!(
            out,
            format!("Controls changed in Safari:\n+{new} button \"New\" 955,105\n-{} -{}\n~{shifted} 105,155", gone[0], gone[1])
        );
    }

    #[test]
    fn small_moves_are_not_reported() {
        let shown_then = |dx: f64, dy: f64| {
            let mut reg = Registry::default();
            reg.update("Safari", row(4));
            reg.render(Viewer::Voice, geometry(), 80, false);
            let mut next = row(4);
            next[0].rect.x += dx;
            next[0].rect.y += dy;
            reg.update("Safari", next);
            reg.render(Viewer::Voice, geometry(), 80, false)
        };
        // Ten grid steps, counted across and down together, is not a move.
        assert_eq!(shown_then(6.0, 4.0), "Controls unchanged.");
        assert_eq!(shown_then(6.0, 5.0), "Controls changed in Safari:\n~1 11,110");
    }

    #[test]
    fn a_slow_drift_is_reported_once_it_adds_up() {
        let mut reg = Registry::default();
        reg.update("Safari", row(4));
        reg.render(Viewer::Voice, geometry(), 80, false);
        let mut seen = Vec::new();
        for step in 1..=3 {
            let mut next = row(4);
            next[0].rect.x += 6.0 * step as f64;
            reg.update("Safari", next);
            seen.push(reg.render(Viewer::Voice, geometry(), 80, false));
        }
        assert_eq!(seen[0], "Controls unchanged.");
        assert_eq!(seen[1], "Controls changed in Safari:\n~1 17,105");
        assert_eq!(seen[2], "Controls unchanged.", "measured from the reported 17, not the start");
    }

    #[test]
    fn a_diff_is_measured_against_what_was_last_shown_not_the_last_update() {
        let mut reg = Registry::default();
        reg.update("Safari", row(4));
        reg.render(Viewer::Voice, geometry(), 80, false);
        // Nudged twice by less than the threshold, without looking between.
        let mut step = row(4);
        step[0].rect.x += 7.0;
        reg.update("Safari", step);
        let mut step = row(4);
        step[0].rect.x += 14.0;
        reg.update("Safari", step);
        let id = reg.current[0].id;
        assert_eq!(reg.render(Viewer::Voice, geometry(), 80, false), format!("Controls changed in Safari:\n~{id} 19,105"));
    }

    #[test]
    fn whole_list_is_resent_when_more_than_half_changed() {
        let after_moving = |n: usize| {
            let mut reg = Registry::default();
            reg.update("Safari", row(10));
            reg.render(Viewer::Voice, geometry(), 80, false);
            let mut next = row(10);
            for l in next.iter_mut().take(n) {
                l.rect.y += 200.0;
            }
            reg.update("Safari", next);
            reg.render(Viewer::Voice, geometry(), 80, false)
        };
        let half = after_moving(5);
        assert!(half.starts_with("Controls changed in Safari:"), "{half}");
        assert_eq!(half.lines().count(), 6, "{half}");
        let most = after_moving(6);
        assert!(most.starts_with("Controls in Safari"), "{most}");
        assert_eq!(most.lines().count(), 11, "{most}");
    }

    #[test]
    fn full_is_sent_on_request_even_when_nothing_changed() {
        let mut reg = Registry::default();
        reg.update("Safari", row(3));
        reg.render(Viewer::Voice, geometry(), 80, false);
        reg.update("Safari", row(3));
        let out = reg.render(Viewer::Voice, geometry(), 80, true);
        assert!(out.starts_with("Controls in Safari"), "{out}");
        assert_eq!(out.lines().count(), 4);
        assert_eq!(reg.render(Viewer::Voice, geometry(), 80, false), "Controls unchanged.");
    }

    #[test]
    fn only_the_first_controls_up_to_the_limit_are_listed() {
        let mut reg = Registry::default();
        reg.update("Safari", row(6));
        let out = reg.render(Viewer::Voice, geometry(), 4, false);
        assert_eq!(out.lines().count(), 5, "{out}");
        assert!(!out.contains("\"B4\"") && !out.contains("\"B5\""), "{out}");
        // Controls past the limit were never shown, so they are not removed
        // when they go, nor added while still past it.
        reg.update("Safari", row(5));
        assert_eq!(reg.render(Viewer::Voice, geometry(), 4, false), "Controls unchanged.");
    }

    #[test]
    fn a_viewer_that_was_shown_nothing_gets_the_whole_list() {
        let mut reg = Registry::default();
        reg.update("Safari", vec![]);
        assert_eq!(reg.render(Viewer::Voice, geometry(), 80, false), "Controls in Safari (id role \"label\" x,y):");
        reg.update("Safari", row(2));
        assert!(reg.render(Viewer::Voice, geometry(), 80, false).starts_with("Controls in Safari"));
    }
}
