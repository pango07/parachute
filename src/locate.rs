//! Turns "what to click" into "where": the realtime model describes the
//! target and gives a rough position; this finds the exact box. Cheapest and
//! most exact first: accessibility, then on-screen text, then the model's
//! own position.

use std::sync::Arc;

use anyhow::bail;
use core_graphics::geometry::CGPoint;

use crate::ax::{self, Rect};
use crate::capture::Screen;
use crate::ocr::Ocr;
use crate::text_match;

/// Label matches below this (substring-only) are too loose to act on.
const STRONG_MATCH: i32 = 70;
/// A label match farther than this from the model's rough position, as a
/// fraction of the screen diagonal, is probably a different element.
const MAX_HINT_DISTANCE: f64 = 0.25;
/// How far from the rough position, as a fraction of the screen diagonal, a
/// control may be to be snapped to by its name alone.
const SNAP_RADIUS: f64 = 0.1;

pub struct Target<'a> {
    pub text: Option<&'a str>,
    pub description: &'a str,
    pub role: Option<&'a str>,
    /// Rough position on the 0..1000 grid, from the realtime model.
    pub hint: Option<(f64, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Element,
    Accessibility,
    Snapped,
    Text,
    Hint,
}

impl Method {
    pub fn describe(self) -> &'static str {
        match self {
            Method::Element => "by id",
            Method::Accessibility => "found by accessibility",
            Method::Snapped => "matched by name to a control at that position",
            Method::Text => "found by on-screen text",
            Method::Hint => "not found precisely; used your approximate position",
        }
    }
}

pub struct Located {
    pub rect: Rect,
    pub method: Method,
    pub label: String,
}

pub struct Locator {
    screen: Arc<Screen>,
}

struct Candidate {
    rect: Rect,
    score: i32,
    label: String,
    /// Clicking it does something, as opposed to text that only repeats a
    /// control's name.
    actionable: bool,
}

impl Locator {
    pub fn new(screen: Arc<Screen>) -> Self {
        Self { screen }
    }

    pub fn locate(&self, target: &Target) -> anyhow::Result<Located> {
        let found = self.find(target)?;
        Ok(match found.method {
            Method::Element | Method::Accessibility | Method::Snapped => found,
            _ => onto_control(found),
        })
    }

    fn find(&self, target: &Target) -> anyhow::Result<Located> {
        let g = self.screen.geometry;
        let hint = target.hint.map(|(x, y)| g.to_global(x, y));
        let diagonal = g.width.hypot(g.height);

        if let Some(text) = target.text {
            let candidates = ax::find(text, target.role)
                .into_iter()
                .filter(|m| g.contains(m.element.rect))
                .map(|m| Candidate { rect: m.element.rect, score: m.score, label: m.element.label, actionable: m.actionable })
                .collect();
            if let Some(c) = choose(candidates, hint, diagonal) {
                return Ok(Located { rect: c.rect, method: Method::Accessibility, label: c.label });
            }
        }

        if let Some(h) = hint
            && let Some(found) = snap(target, h, diagonal)
        {
            return Ok(found);
        }

        if let Some(text) = target.text {
            let snapshot = self.screen.snapshot()?;
            let ocr = Ocr::recognize(&snapshot.image)?;
            let candidates = ocr
                .find(text)
                .into_iter()
                .map(|m| {
                    let rect = g.rect(m.region);
                    Candidate { rect, score: m.score, label: m.text, actionable: ax::control_at(rect.center()).is_some() }
                })
                .collect();
            if let Some(c) = choose(candidates, hint, diagonal) {
                return Ok(Located { rect: c.rect, method: Method::Text, label: c.label });
            }
        }

        match hint {
            Some(p) => Ok(Located {
                rect: Rect { x: p.x, y: p.y, width: 0.0, height: 0.0 },
                method: Method::Hint,
                label: target.description.to_string(),
            }),
            None => bail!("could not find {} on screen", target.description),
        }
    }
}

/// The control near `hint` whose name best matches what the model asked for;
/// failing a name match, the smallest control the hint falls inside.
fn snap(target: &Target, hint: CGPoint, diagonal: f64) -> Option<Located> {
    let wanted = format!("{} {}", target.text.unwrap_or_default(), target.description);
    let near: Vec<_> = ax::controls()
        .into_iter()
        .filter(|e| distance(e.rect.center(), hint) <= SNAP_RADIUS * diagonal || e.rect.contains(hint, 0.0))
        .collect();
    let by_name = near
        .iter()
        .map(|e| (text_match::overlap(&e.label, &wanted), e))
        .filter(|(n, _)| *n > 0)
        .max_by(|(na, a), (nb, b)| {
            na.cmp(nb).then(distance(b.rect.center(), hint).total_cmp(&distance(a.rect.center(), hint)))
        })
        .map(|(_, e)| e);
    let under = || {
        near.iter()
            .filter(|e| e.rect.contains(hint, 0.0))
            .min_by(|a, b| (a.rect.width * a.rect.height).total_cmp(&(b.rect.width * b.rect.height)))
    };
    let e = by_name.or_else(under)?;
    Some(Located { rect: e.rect, method: Method::Snapped, label: e.label.clone() })
}

/// A point found by pixels usually lands on a caption or icon; aim at the
/// control it belongs to instead, and report that control's name.
fn onto_control(found: Located) -> Located {
    let center = found.rect.center();
    match ax::control_at(center) {
        Some(c) if c.rect.contains(center, 0.0) => Located { rect: c.rect, method: found.method, label: c.label },
        _ => found,
    }
}

/// The labelled controls on screen, the page's own first: a browser's tabs,
/// bookmarks and extensions would otherwise crowd them out.
pub fn controls(screen: &Screen) -> Vec<ax::Labelled> {
    let g = screen.geometry;
    let mut all: Vec<_> = ax::controls().into_iter().filter(|e| g.contains(e.rect)).collect();
    all.sort_by(|a, b| {
        b.in_page.cmp(&a.in_page).then(a.rect.y.total_cmp(&b.rect.y)).then(a.rect.x.total_cmp(&b.rect.x))
    });
    all
}

fn distance(a: CGPoint, b: CGPoint) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// The best-scoring candidate that can be clicked, and only failing that
/// plain text; among equals, the one nearest the hint. With a hint,
/// candidates far from it are rejected so a same-named control elsewhere on
/// screen is not clicked by mistake.
fn choose(mut candidates: Vec<Candidate>, hint: Option<CGPoint>, diagonal: f64) -> Option<Candidate> {
    candidates.retain(|c| c.score >= STRONG_MATCH);
    if let Some(h) = hint {
        candidates.retain(|c| distance(c.rect.center(), h) <= MAX_HINT_DISTANCE * diagonal);
    }
    if candidates.iter().any(|c| c.actionable) {
        candidates.retain(|c| c.actionable);
    }
    let top = candidates.iter().map(|c| c.score).max()?;
    candidates.retain(|c| c.score == top);
    match hint {
        Some(h) => candidates
            .into_iter()
            .min_by(|a, b| distance(a.rect.center(), h).total_cmp(&distance(b.rect.center(), h))),
        None => candidates.into_iter().next(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(x: f64, score: i32) -> Candidate {
        Candidate { rect: Rect { x, y: 0.0, width: 10.0, height: 10.0 }, score, label: String::new(), actionable: true }
    }

    #[test]
    fn prefers_a_control_to_text_that_repeats_its_name() {
        let text = Candidate { actionable: false, ..cand(0.0, 100) };
        let button = cand(300.0, 85);
        let picked = choose(vec![text, button], Some(CGPoint::new(10.0, 5.0)), 2000.0).unwrap();
        assert_eq!(picked.rect.x, 300.0);
        let only_text = Candidate { actionable: false, ..cand(0.0, 100) };
        assert!(choose(vec![only_text], None, 2000.0).is_some());
    }

    #[test]
    fn prefers_score_then_nearness_to_hint() {
        let picked = choose(vec![cand(0.0, 100), cand(500.0, 100), cand(480.0, 70)], Some(CGPoint::new(490.0, 5.0)), 2000.0);
        assert_eq!(picked.unwrap().rect.x, 500.0);
        let far = choose(vec![cand(0.0, 100)], Some(CGPoint::new(1900.0, 5.0)), 2000.0);
        assert!(far.is_none());
        assert!(choose(vec![cand(0.0, 50)], None, 2000.0).is_none());
    }

    #[test]
    fn a_strong_match_is_seventy_or_more() {
        assert!(choose(vec![cand(0.0, STRONG_MATCH)], None, 2000.0).is_some());
        assert!(choose(vec![cand(0.0, STRONG_MATCH - 1)], None, 2000.0).is_none());
        assert!(choose(vec![], None, 2000.0).is_none());
    }

    #[test]
    fn without_a_hint_the_first_of_the_best_is_taken() {
        let picked = choose(vec![cand(0.0, 80), cand(100.0, 95), cand(200.0, 95)], None, 2000.0).unwrap();
        assert_eq!(picked.rect.x, 100.0);
    }

    #[test]
    fn the_hint_radius_is_a_quarter_of_the_diagonal() {
        // Candidate centres sit at y = 5; a hint at (5, 5) measures straight across.
        let hint = Some(CGPoint::new(5.0, 5.0));
        let reach = MAX_HINT_DISTANCE * 2000.0;
        assert!(choose(vec![cand(reach, 100)], hint, 2000.0).is_some());
        assert!(choose(vec![cand(reach + 1.0, 100)], hint, 2000.0).is_none());
    }

    #[test]
    fn a_control_far_from_the_hint_loses_to_text_near_it() {
        // Being near what the model pointed at comes before being clickable.
        let far_button = cand(1500.0, 100);
        let near_text = Candidate { actionable: false, ..cand(20.0, 80) };
        let picked = choose(vec![far_button, near_text], Some(CGPoint::new(10.0, 5.0)), 2000.0).unwrap();
        assert_eq!(picked.rect.x, 20.0);
        assert!(!picked.actionable);
    }

    #[test]
    fn a_weaker_control_beats_stronger_text_but_not_a_stronger_control() {
        let text = Candidate { actionable: false, ..cand(0.0, 100) };
        let picked = choose(vec![text, cand(100.0, 75), cand(200.0, 90)], None, 2000.0).unwrap();
        assert_eq!(picked.rect.x, 200.0);
    }

    #[test]
    fn the_chosen_candidate_keeps_its_label() {
        let named = Candidate { label: "Save".into(), ..cand(0.0, 100) };
        assert_eq!(choose(vec![named], None, 2000.0).unwrap().label, "Save");
    }

    #[test]
    fn every_method_says_how_the_target_was_found() {
        let all = [Method::Element, Method::Accessibility, Method::Snapped, Method::Text, Method::Hint];
        let said: std::collections::HashSet<_> = all.iter().map(|m| m.describe()).collect();
        assert_eq!(said.len(), all.len());
        // The model must be told when the click went only where it guessed.
        assert!(Method::Hint.describe().contains("approximate"));
    }

    #[test]
    fn distance_is_euclidean() {
        assert_eq!(distance(CGPoint::new(0.0, 0.0), CGPoint::new(3.0, 4.0)), 5.0);
    }
}
