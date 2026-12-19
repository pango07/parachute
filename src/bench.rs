//! `parachute bench`: measures how accurately each locating method hits real
//! controls on the current screen. The answer key comes from the
//! accessibility tree of the frontmost app, so no labelling is needed.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::ax::{self, Labelled};
use crate::capture::{Region, Screen};
use crate::elements::Viewer;
use crate::grid::GRID;
use crate::locate::{self, Locator, Method, Target};
use crate::ocr::Ocr;

#[derive(Default)]
struct Tally {
    hits: usize,
    answered: usize,
    latencies: Vec<Duration>,
}

impl Tally {
    fn record(&mut self, hit: Option<bool>, took: Duration) {
        self.latencies.push(took);
        if let Some(hit) = hit {
            self.answered += 1;
            self.hits += hit as usize;
        }
    }

    fn row(&mut self, name: &str, cases: usize) {
        self.latencies.sort();
        let pct = |p: f64| self.latencies.get(((self.latencies.len() as f64 - 1.0) * p) as usize).map_or(0, |d| d.as_millis());
        eprintln!(
            "  {name:<44} {:>3}/{cases} hit  ({:>2} answered)   p50 {:>5} ms   p90 {:>5} ms",
            self.hits,
            self.answered,
            pct(0.5),
            pct(0.9)
        );
    }
}

/// Spread over the screen, unique labels only, visible and clickable size.
fn answer_key(screen: &Screen, n: usize) -> Vec<Labelled> {
    let g = screen.geometry;
    let all = ax::actionable_elements();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for e in &all {
        *counts.entry(e.label.to_lowercase()).or_default() += 1;
    }
    let mut keep: Vec<Labelled> = all
        .into_iter()
        .filter(|e| {
            g.contains(e.rect)
                && e.rect.width >= 8.0
                && e.rect.height >= 8.0
                && (1..=60).contains(&e.label.chars().count())
                && counts[&e.label.to_lowercase()] == 1
        })
        .collect();
    keep.sort_by(|a, b| (a.rect.y, a.rect.x).partial_cmp(&(b.rect.y, b.rect.x)).unwrap());
    let step = (keep.len() as f64 / n as f64).max(1.0);
    (0..n.min(keep.len())).map(|i| (i as f64 * step) as usize).map(|i| keep.swap_remove(i.min(keep.len() - 1))).collect()
}

/// A deterministic rough position near the true center, as a realtime model
/// would give: off by up to ±6% of the screen on each axis.
type MakeTarget = dyn Fn(usize, &Labelled) -> (Option<String>, String);

fn noisy_hint(case: usize, e: &Labelled, screen: &Screen) -> (f64, f64) {
    let g = screen.geometry;
    let wobble = |seed: usize| (((seed * 2654435761) % 1000) as f64 / 1000.0 - 0.5) * 0.12;
    let c = e.rect.center();
    let x = ((c.x - g.x) / g.width + wobble(case * 2 + 1)).clamp(0.0, 1.0) * GRID;
    let y = ((c.y - g.y) / g.height + wobble(case * 2 + 7)).clamp(0.0, 1.0) * GRID;
    (x, y)
}

pub fn run(cases: usize) -> anyhow::Result<()> {
    let screen = std::sync::Arc::new(Screen::start(1280, 4)?);
    let front = ax::frontmost_app().map(|a| a.name).unwrap_or_default();
    let key_cases = answer_key(&screen, cases);
    anyhow::ensure!(!key_cases.is_empty(), "no labelled controls found in {front}");
    let snapshot = screen.snapshot()?;
    let n = key_cases.len();
    eprintln!("Benchmarking {n} controls in {front} ({}×{} px snapshot)\n", snapshot.image.width(), snapshot.image.height());

    let hit = |e: &Labelled, r: Region| e.rect.contains(screen.geometry.rect(r).center(), 2.0);

    let mut tally = Tally::default();
    for e in &key_cases {
        let started = Instant::now();
        let top = ax::find(&e.label, None).into_iter().next();
        tally.record(top.map(|m| e.rect.contains(m.element.rect.center(), 2.0)), started.elapsed());
    }
    tally.row("accessibility lookup by label", n);

    let locator = Locator::new(screen.clone());
    let pipeline = |name: &str, make: &MakeTarget| {
        let mut tally = Tally::default();
        for (i, e) in key_cases.iter().enumerate() {
            let (text, description) = make(i, e);
            let target = Target { text: text.as_deref(), description: &description, role: None, hint: Some(noisy_hint(i, e, &screen)) };
            let started = Instant::now();
            let found = locator.locate(&target).ok().filter(|f| f.method != Method::Hint);
            tally.record(found.map(|f| e.rect.contains(f.rect.center(), 2.0)), started.elapsed());
        }
        tally.row(name, n);
    };
    eprintln!("  click pipeline, local methods only, rough position off by up to ±6%:");
    pipeline("  · exact label given", &|_, e| (Some(e.label.clone()), format!("the {}", role_word(&e.role))));
    pipeline("  · described by name, no label", &|_, e| (None, format!("the {} for {}", role_word(&e.role), e.label)));
    pipeline("  · position only", &|_, e| (None, format!("the {}", role_word(&e.role))));
    let mut hint_only = Tally::default();
    for (i, e) in key_cases.iter().enumerate() {
        let (x, y) = noisy_hint(i, e, &screen);
        hint_only.record(Some(e.rect.contains(screen.geometry.to_global(x, y), 2.0)), Duration::ZERO);
    }
    hint_only.row("  · raw rough position, no locator (baseline)", n);
    let started = Instant::now();
    let listed = model_view(&front, &screen);
    eprintln!(
        "  controls list as the model reads it: {} lines, {} bytes, {} ms\n",
        listed.lines().count(),
        listed.len(),
        started.elapsed().as_millis()
    );

    let started = Instant::now();
    let ocr = Ocr::recognize(&snapshot.image)?;
    let ocr_time = started.elapsed();
    let mut tally = Tally::default();
    for e in &key_cases {
        let found = ocr.find(&e.label).into_iter().find(|m| m.score >= 70);
        tally.record(found.map(|m| hit(e, m.region)), ocr_time);
    }
    tally.row("on-screen text (Vision OCR)", n);

    eprintln!("\n  A hit means the center of the returned box lies inside the control's real frame.");
    Ok(())
}

fn role_word(role: &str) -> String {
    match role {
        "AXButton" | "AXMenuButton" | "AXPopUpButton" => "button".into(),
        "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" => "text field".into(),
        "AXMenuBarItem" => "menu bar item".into(),
        "AXMenuItem" => "menu item".into(),
        "AXCheckBox" => "checkbox".into(),
        "AXRadioButton" => "radio button".into(),
        other => other.trim_start_matches("AX").to_lowercase(),
    }
}

pub fn inspect(delay: u64, text: Option<&str>) -> anyhow::Result<()> {
    std::thread::sleep(Duration::from_secs(delay));
    let app = ax::frontmost_app().map(|a| a.name).unwrap_or_default();
    let (total, elapsed, roles) = ax::walk_stats();
    eprintln!("{app}: walked {total} elements in {} ms", elapsed.as_millis());
    eprintln!("  roles: {}", roles.iter().take(14).map(|(r, n)| format!("{r} {n}")).collect::<Vec<_>>().join(", "));
    let screen = std::sync::Arc::new(Screen::start(1280, 4)?);
    for line in model_view(&app, &screen).lines() {
        eprintln!("  {line}");
    }
    if let Some(text) = text {
        let ocr = Ocr::recognize(&screen.snapshot()?.image)?;
        for m in ocr.find(text).into_iter().take(3) {
            let center = screen.geometry.rect(m.region).center();
            eprintln!("  text {:?} (score {}) at {:.0},{:.0}; under it:", m.text, m.score, center.x, center.y);
            for line in ax::chain_at(center) {
                eprintln!("    {line}");
            }
        }
    }
    Ok(())
}

/// The controls list exactly as the model first receives it.
fn model_view(app: &str, screen: &Screen) -> String {
    let mut registry = crate::elements::Registry::default();
    registry.update(app, locate::controls(screen));
    registry.render(Viewer::Voice, screen.geometry, 80, true)
}

pub fn act(overlay: crate::overlay::Overlay, control: std::sync::Arc<crate::control::Control>, commands: &str, delay: u64) -> anyhow::Result<()> {
    std::thread::sleep(Duration::from_secs(delay));
    let screen = std::sync::Arc::new(Screen::start(1280, 15)?);
    let executor = crate::input::Executor::new(control, overlay.clone(), crate::input::Speed::Fast);
    let toolbox = crate::tools::Toolbox::new(executor, screen.clone(), Locator::new(screen), overlay, Default::default());
    eprintln!("{}", toolbox.observe(Viewer::Voice, true));
    for command in crate::commands::Splitter::default().finish(commands) {
        let started = Instant::now();
        let result = toolbox.run_command(&command);
        eprintln!("{command:<24} {:>5} ms  {result}", started.elapsed().as_millis());
    }
    eprintln!("{}", toolbox.observe(Viewer::Voice, false));
    Ok(())
}

/// Runs one task through the worker, without the voice model, printing what
/// it reports.
pub fn task(
    overlay: crate::overlay::Overlay,
    control: std::sync::Arc<crate::control::Control>,
    key: String,
    model: String,
    effort: String,
    tier: String,
    task: &str,
) -> anyhow::Result<()> {
    use crate::worker::{Report, Worker};
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let screen = std::sync::Arc::new(Screen::start(1280, 15)?);
        let executor = crate::input::Executor::new(control, overlay.clone(), crate::input::Speed::Fast);
        let toolbox = std::sync::Arc::new(crate::tools::Toolbox::new(executor, screen.clone(), Locator::new(screen.clone()), overlay, Default::default()));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let instructions = crate::session::with_instructions(include_str!("worker.md"), crate::prefs::text(crate::prefs::INSTRUCTIONS).as_deref());
        let setup = crate::worker::Setup { key, model, effort, tier, instructions };
        let worker = Worker::new(setup, None, toolbox, screen, tx);
        let started = Instant::now();
        worker.start(task.to_string(), None).await;
        while let Some(report) = rx.recv().await {
            eprintln!("[{:>5.1}s] {report:?}", started.elapsed().as_secs_f32());
            if !matches!(report, Report::Progress(_)) {
                break;
            }
        }
        Ok(())
    })
}
