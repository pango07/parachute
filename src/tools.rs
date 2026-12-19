use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use crate::geom::Point;
use serde_json::{Value, json};
use tokio::sync::{Mutex, OwnedMutexGuard, mpsc};
use tokio::task::JoinHandle;

use crate::ax::{self, Rect};
use crate::capture::Screen;
use crate::commands::{self, Splitter};
use crate::control::{Interruption, USER_IDLE_THRESHOLD};
use crate::elements::{Element, Registry, Viewer};
use crate::input::{ActionError, Button, Executor, KeyCombo};
use crate::locate::{self, Located, Locator, Method, Target};
use crate::overlay::{Color, Drawing, Hand, Mark, Overlay, STROKE};
use crate::svg;
use crate::notch::Notch;
use crate::safety::{self, Verdict};

pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

pub const ACT: &str = "act";
pub const LIST_CONTROLS: &str = "list_controls";
pub const DO_TASK: &str = "do_task";
pub const STOP_TASK: &str = "stop_task";
pub const IGNORE: &str = "ignore";
pub const PAUSE_LISTENING: &str = "pause_listening";

/// The act tool's help, in each system's words: the computer, a key, more
/// shortcuts and an app, each padded to keep the columns.
macro_rules! act_description {
    ($computer:literal, $key:literal, $shortcuts:literal, $app:literal) => {
        concat!("Operate the ", $computer, ", or draw on the screen to show the user something. Write one command per line. Each command runs the moment its line is written, in order; if one fails, the rest are skipped.
c 17         click element 17 from the controls list (dc 17 double-click, rc 17 right-click)
c \"Save\"     click by visible name, for something with no id
c 420,615    click a position on the latest frame (x, y from 0 to 1000), only when it is in neither
t Video Ideas    type into the focused field (quote the text if it contains ;)
k ", $key, "press a key or shortcut: return, escape, tab, down, ", $shortcuts, "
s down 5 @ 17    scroll at an element or x,y (default: the middle of the screen)
d 17 -> 420,615  drag
w 1.5        wait, for something to load
o ", $app, "open or switch to an app
u https://example.com    open a link
Drawing, to show the user something (never clicks; stays until cleared). A target is an id, \"name\", x,y or a box x1,y1,x2,y2. After it come style words: a color (yellow, blue, red, green, orange, purple, pink, white or #RRGGBB), thin or thick, filled, size N; then `: ` and a note or text:
box 17 : Export is here      outline a target, with a note
circle \"Total\" red         ring a target
arrow 17 : Click this        arrow pointing at a target (arrow 500,900 -> 17 sets the tail)
underline 230,410,610,430    underline text
highlight 230,410,610,430    highlighter pen over text
note 17 : Then pick PDF      a note beside a target
write 500,400 cursive : Sam      handwriting centered on a point (size N in points, default 72) or fitted into a box. Hands: cursive, script, brush, hand, marker, chalk, print
path 300,200,700,600 red : M10 80 C 30 10 70 10 90 80    any picture as SVG path data (M L H V C S Q T A Z), in any coordinates: it is scaled to fit the box, or a square around x,y (size N, default 260)
draw 100,100 140,160 200,90  freehand line through points on the frame
p 17         move your pointer to a target, without clicking
clear        erase all drawings
Prefix ! on anything that sends, posts, submits, purchases or deletes, e.g. !k return or !c 42.")
    };
}

/// The computer as the models are told about it.
#[cfg(target_os = "macos")]
macro_rules! computer {
    () => {
        "Mac"
    };
}
#[cfg(windows)]
macro_rules! computer {
    () => {
        "Windows PC"
    };
}

#[cfg(target_os = "macos")]
pub const ACT_DESCRIPTION: &str = act_description!("Mac", "cmd+t      ", "cmd+shift+n", "Safari     ");
#[cfg(windows)]
pub const ACT_DESCRIPTION: &str = act_description!("Windows PC", "ctrl+t     ", "ctrl+shift+n, win", "Edge       ");

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: DO_TASK,
            description: concat!("Hand a task to your assistant, who operates the ", computer!(), " until it is done and reports back. Use it for anything that takes more than a couple of obvious steps. Returns at once; progress and the result arrive later as messages. Starting a new task replaces the one in progress."),
            parameters: json!({"type": "object", "required": ["task"], "properties": {
                "task": {"type": "string", "description": "What the user wants, in full: every name, detail and preference they gave, and what to report back. For a follow-up, say how it relates to the previous task."},
            }}),
        },
        ToolSpec {
            name: IGNORE,
            description: "Let what you just heard pass without answering, because it was not meant for you: the user talking to someone else or on a call, other people in the room, a video, music or TV, or your own voice coming back. Call it instead of replying, and say nothing.",
            parameters: json!({"type": "object", "properties": {}}),
        },
        ToolSpec {
            name: PAUSE_LISTENING,
            description: "Stop listening until the user turns listening back on, when they ask you to pause, stop listening, mute or give them a moment (for instance to take a call). You will hear nothing while paused; typed messages still reach you.",
            parameters: json!({"type": "object", "properties": {}}),
        },
        ToolSpec {
            name: STOP_TASK,
            description: "Stop the task your assistant is working on.",
            parameters: json!({"type": "object", "properties": {}}),
        },
        ToolSpec {
            name: ACT,
            description: ACT_DESCRIPTION,
            parameters: json!({"type": "object", "required": [commands::FIELD], "properties": {
                commands::FIELD: {"type": "string", "description": "Commands, one per line"},
            }}),
        },
        ToolSpec {
            name: LIST_CONTROLS,
            description: "List every control on screen with its id. Results of act already include what changed, so call this only when you need the full list.",
            parameters: json!({"type": "object", "properties": {}}),
        },
    ]
}

/// After an action: how long to wait for the screen to react, how long it
/// must then stay unchanged to count as settled, and the most to wait.
const REACT: Duration = Duration::from_millis(300);
const QUIET: Duration = Duration::from_millis(150);
const SETTLE_CAP: Duration = Duration::from_millis(800);
/// Between commands: how long to wait for the UI to react, how long it must
/// stay unchanged, and the most to wait.
const STEP_SETTLE: (Duration, Duration, Duration) =
    (Duration::from_millis(150), Duration::from_millis(80), Duration::from_millis(800));
const CONFIRM_SECONDS: u32 = 3;
/// Commands that leave the mouse and keyboard alone: no waiting for the user
/// to let go, no safety check, and no settling afterwards.
const PASSIVE: &[&str] = &["wait", "draw", "point", "clear"];
/// How long an arrow is when the model gives only what it points at.
const ARROW_LENGTH: f64 = 130.0;
/// What a drawing around a bare point encloses, in points.
const POINT_TARGET: (f64, f64) = (64.0, 44.0);
/// Handwriting at a point, and a picture at a point, in points.
const DEFAULT_WRITE_SIZE: f64 = 72.0;
const DEFAULT_PICTURE_SIZE: f64 = 260.0;
const CONTROLS_LISTED: usize = 80;
const TAKEOVER_PATIENCE: Duration = Duration::from_secs(20);

pub struct Toolbox {
    executor: Executor,
    screen: Arc<Screen>,
    locator: Locator,
    overlay: Overlay,
    notch: Notch,
    serial: Arc<Mutex<()>>,
    elements: std::sync::Mutex<Registry>,
}

fn ok(did: String) -> Value {
    json!({"ok": true, "did": did})
}

pub fn failed(error: impl std::fmt::Display) -> Value {
    json!({"ok": false, "error": error.to_string()})
}

/// An arrow's tail and tip for pointing at `target`: from `tail` if given,
/// otherwise from the side facing the middle of the screen, where there is
/// usually room. The tip stops just short of the target.
fn arrow(target: Rect, tail: Option<Point>, g: crate::capture::Geometry) -> (Point, Point) {
    let c = target.center();
    let middle = g.to_global(500.0, 500.0);
    let from = tail.unwrap_or(middle);
    let (dx, dy) = (from.x - c.x, from.y - c.y);
    let len = dx.hypot(dy);
    let (ux, uy) = if len < 1.0 { (-std::f64::consts::FRAC_1_SQRT_2, std::f64::consts::FRAC_1_SQRT_2) } else { (dx / len, dy / len) };
    let reach = |half: f64, u: f64| if u.abs() < 1e-6 { f64::MAX } else { (half + 8.0) / u.abs() };
    let edge = reach(target.width / 2.0, ux).min(reach(target.height / 2.0, uy));
    let tip = Point::new(c.x + ux * edge, c.y + uy * edge);
    let tail = tail.unwrap_or(Point::new(tip.x + ux * ARROW_LENGTH, tip.y + uy * ARROW_LENGTH));
    (tail, tip)
}

impl Toolbox {
    pub fn new(executor: Executor, screen: Arc<Screen>, locator: Locator, overlay: Overlay, notch: Notch) -> Self {
        Self { executor, screen, locator, overlay, notch, serial: Arc::new(Mutex::new(())), elements: Default::default() }
    }

    pub fn notch(&self) -> &Notch {
        &self.notch
    }

    /// Exclusive use of the mouse and keyboard: the agent has one pair of hands.
    pub async fn hands(&self) -> OwnedMutexGuard<()> {
        self.serial.clone().lock_owned().await
    }

    /// Runs a non-streaming tool call to completion.
    pub async fn call(self: &Arc<Self>, viewer: Viewer, name: &str, args: Value) -> Value {
        if name == LIST_CONTROLS {
            let this = self.clone();
            return tokio::task::spawn_blocking(move || json!({"ok": true, "screen": this.observe(viewer, true)}))
                .await
                .unwrap_or_else(|e| failed(format!("tool panicked: {e}")));
        }
        let _hands = self.hands().await;
        let this = self.clone();
        let name = name.to_string();
        let result = tokio::task::spawn_blocking(move || this.run(&name, &args)).await;
        self.idle();
        result.unwrap_or_else(|e| failed(format!("tool panicked: {e}")))
    }

    pub fn idle(&self) {
        self.overlay.status(Some("Listening".into()));
    }

    /// Starts an `act` call. Its commands run one after another as they
    /// arrive, while the model is still writing the rest; after a failure,
    /// or once `stopped` says so, the remainder is skipped.
    pub fn start_act(self: &Arc<Self>, stopped: impl Fn() -> bool + Send + 'static) -> (ActStream, JoinHandle<Value>) {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let this = self.clone();
        let running = tokio::spawn(async move {
            let hands = this.hands().await;
            let (mut done, mut failure, mut skipped) = (Vec::new(), None, 0);
            while let Some(command) = rx.recv().await {
                if failure.is_some() || stopped() {
                    skipped += 1;
                    continue;
                }
                let toolbox = this.clone();
                let line = command.clone();
                let result = tokio::task::spawn_blocking(move || toolbox.run_command(&line))
                    .await
                    .unwrap_or_else(|e| failed(format!("command panicked: {e}")));
                if result["ok"] == true {
                    done.push(result["did"].clone());
                } else {
                    failure = Some(json!({"command": command, "result": result}));
                }
            }
            drop(hands);
            this.idle();
            let mut result = json!({"ok": failure.is_none(), "done": done});
            if let Some(f) = failure {
                result["failed"] = f;
            }
            if skipped > 0 {
                result["skipped"] = json!(skipped);
            }
            result
        });
        (ActStream { raw: String::new(), split: Splitter::default(), tx }, running)
    }

    /// Lets the UI react to an action and stop changing; false if it was
    /// still changing when we stopped waiting. `before` is `activity()` from
    /// before the action.
    pub async fn settle(&self, before: u64) -> bool {
        let screen = self.screen.clone();
        tokio::task::spawn_blocking(move || screen.wait_settled(before, REACT, QUIET, SETTLE_CAP))
            .await
            .unwrap_or(true)
    }

    /// Runs one line of the `act` tool. After anything but typing, waits
    /// briefly for the UI to respond so the next command meets the new state.
    pub fn run_command(&self, command: &str) -> Value {
        let (action, args) = match commands::parse(command) {
            Ok(parsed) => parsed,
            Err(e) => return failed(format!("{e:#}")),
        };
        let started = std::time::Instant::now();
        self.screen.focus_on(ax::focused_window_frame());
        let before = self.screen.activity();
        let result = self.run(action, &args);
        let acted = started.elapsed();
        if result["ok"] == true && action != "type_text" && !PASSIVE.contains(&action) {
            let (react, quiet, cap) = STEP_SETTLE;
            self.screen.wait_settled(before, react, quiet, cap);
        }
        tracing::debug!(command, act_ms = acted.as_millis() as u64, settle_ms = (started.elapsed() - acted).as_millis() as u64, "command");
        result
    }

    /// What the user is pointing at, typing into and has selected, for the
    /// model to tell what "this" or "that" means.
    pub fn attention(&self) -> Option<String> {
        let a = ax::attention()?;
        let g = self.screen.geometry;
        let mut parts = Vec::new();
        if g.contains(Rect { x: a.pointer.x, y: a.pointer.y, width: 0.0, height: 0.0 }) {
            let (x, y) = g.to_grid(a.pointer);
            parts.push(match a.under_pointer {
                Some(what) => format!("Pointer at {x:.0},{y:.0}, over {what}."),
                None => format!("Pointer at {x:.0},{y:.0}."),
            });
        }
        if let Some(focused) = a.focused {
            parts.push(format!("Typing goes to {focused}."));
        }
        if let Some(selection) = a.selection {
            parts.push(format!("Selected text: \"{selection}\""));
        }
        if let Some(app) = ax::frontmost_app() {
            parts.push(format!("Front app: {}.", app.name));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// The controls on screen as the model should read them: what changed
    /// since it last looked, or everything when `full`.
    pub fn observe(&self, viewer: Viewer, full: bool) -> String {
        self.refresh();
        self.elements.lock().unwrap().render(viewer, self.screen.geometry, CONTROLS_LISTED, full)
    }

    fn refresh(&self) {
        let listed = locate::controls(&self.screen);
        let app = ax::frontmost_app().map(|a| a.name).unwrap_or_default();
        self.elements.lock().unwrap().update(&app, listed);
    }

    /// Element `id` where it is now. A single hit-test confirms a remembered
    /// position; only if that fails is the screen read again.
    fn element(&self, id: u32) -> anyhow::Result<Element> {
        let cached = self.elements.lock().unwrap().get(id).cloned();
        if let Some(e) = cached
            && ax::label_at(e.rect.center(), &e.label)
        {
            return Ok(e);
        }
        self.refresh();
        self.elements
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .with_context(|| format!("element {id} is not on screen any more; use the latest controls"))
    }

    /// The element an action names: by id, by name, or near a position.
    fn find(&self, args: &Value, prefix: &str) -> anyhow::Result<Located> {
        let key = |k: &str| format!("{prefix}{k}");
        if let Some(id) = args.get(key("id")).and_then(Value::as_u64) {
            let e = self.element(id as u32)?;
            return Ok(Located { rect: e.rect, method: Method::Element, label: format!("{id} {}", e.label) });
        }
        let s = |k: &str| args.get(key(k)).and_then(Value::as_str).filter(|v| !v.trim().is_empty());
        let num = |k: &str| args.get(key(k)).and_then(Value::as_f64);
        let description = s("description").or(s("text")).context("say what to act on: an element id, a name or x,y")?;
        self.overlay.status(Some(format!("Finding {description}")));
        let target = Target { text: s("text"), description, role: None, hint: num("x").zip(num("y")) };
        let started = std::time::Instant::now();
        let found = self.locator.locate(&target)?;
        tracing::info!(method = ?found.method, ms = started.elapsed().as_millis() as u64, label = %found.label, "located");
        Ok(found)
    }

    /// A point to scroll or drag at: an element's center, or a raw position.
    fn point(&self, args: &Value, prefix: &str) -> anyhow::Result<Option<Point>> {
        let num = |k: &str| args.get(format!("{prefix}{k}")).and_then(Value::as_f64);
        if let Some((x, y)) = num("x").zip(num("y")) {
            return Ok(Some(self.screen.geometry.to_global(x, y)));
        }
        let named = ["id", "text", "description"].iter().any(|k| args.get(format!("{prefix}{k}")).is_some());
        Ok(if named { Some(self.find(args, prefix)?.rect.center()) } else { None })
    }

    fn run(&self, name: &str, args: &Value) -> Value {
        if PASSIVE.contains(&name) {
            return self.passive(name, args).unwrap_or_else(|e| failed(format!("{e:#}")));
        }
        let started = std::time::Instant::now();
        if let Err(v) = self.wait_for_user() {
            return v;
        }
        tracing::debug!(waited_for_user_ms = started.elapsed().as_millis() as u64, "user idle");
        // Safety rules read a click's name; an id carries none.
        let mut args = args.clone();
        if name == "click"
            && let Some(id) = args.get("id").and_then(Value::as_u64)
            && let Ok(e) = self.element(id as u32)
        {
            args["text"] = json!(e.label);
        }
        let front = ax::frontmost_app();
        let ctx = safety::Context {
            front_app: front.as_ref().map(|f| f.name.as_str()).unwrap_or(""),
            secure_field_focused: name == "type_text" && ax::focused_is_secure_field(),
        };
        match safety::assess(name, &args, &ctx) {
            Verdict::Allow => {}
            Verdict::Block(reason) => return json!({"ok": false, "blocked": reason}),
            Verdict::Confirm(reason) => {
                if let Err(i) = self.countdown(&reason) {
                    return json!({"ok": false, "cancelled": format!("{reason}: the user {}", match i {
                        Interruption::UserInput => "cancelled it by taking control",
                        Interruption::Stopped => "stopped the task",
                    })});
                }
            }
        }
        match self.act(name, &args) {
            Ok(did) => {
                tracing::info!(tool = name, %did);
                if let Some(step) = step_text(name, &args) {
                    self.notch.step(&step);
                }
                ok(did)
            }
            Err(ActionError::Interrupted(i)) => json!({"ok": false, "interrupted": i.describe()}),
            Err(ActionError::Failed(e)) => failed(format!("{e:#}")),
        }
    }

    fn wait_for_user(&self) -> Result<(), Value> {
        let control = self.executor.control();
        let started = std::time::Instant::now();
        let mut announced = false;
        while control.user_idle_for() < USER_IDLE_THRESHOLD {
            if !announced {
                self.overlay.status(Some("Paused — you have control".into()));
                announced = true;
            }
            if started.elapsed() > TAKEOVER_PATIENCE {
                return Err(json!({"ok": false, "interrupted": "the user is using the mouse or keyboard; wait for them to finish or ask what they want"}));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn countdown(&self, reason: &str) -> Result<(), Interruption> {
        let guard = self.executor.control().guard();
        for left in (1..=CONFIRM_SECONDS).rev() {
            self.overlay.status(Some(format!("{reason} in {left}… move the mouse or press Esc to cancel")));
            guard.sleep(Duration::from_secs(1))?;
        }
        Ok(())
    }

    fn passive(&self, name: &str, args: &Value) -> anyhow::Result<Value> {
        Ok(match name {
            "draw" => self.draw(args)?,
            "point" => {
                let found = self.find(args, "")?;
                let c = found.rect.center();
                self.overlay.cursor_to(c.x, c.y, Duration::from_millis(250));
                ok(format!("pointed at {}", found.label))
            }
            "clear" => {
                self.overlay.clear_drawings();
                ok("cleared the drawings".into())
            }
            _ => {
                let secs = args.get("seconds").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.1, 10.0);
                std::thread::sleep(Duration::from_secs_f64(secs));
                ok(format!("waited {secs:.1}s"))
            }
        })
    }

    /// Draws over the screen: a shape around, under, beside or pointing at a
    /// target, handwriting, a picture from SVG path data, or a freehand line.
    /// Returns once it is drawn, so drawings appear one after another.
    fn draw(&self, args: &Value) -> anyhow::Result<Value> {
        let g = self.screen.geometry;
        let shape = args["shape"].as_str().unwrap_or("box");
        let color = args["color"].as_str().and_then(Color::parse).unwrap_or(Color::CANOPY);
        let size = args["size"].as_f64().filter(|s| *s > 0.0);
        let grid = |v: &Value| Some(g.to_global(v.get(0)?.as_f64()?, v.get(1)?.as_f64()?));
        let (mark, what) = match shape {
            "draw" => {
                let points: Vec<(f64, f64)> =
                    args["points"].as_array().into_iter().flatten().filter_map(grid).map(|p| (p.x, p.y)).collect();
                anyhow::ensure!(points.len() >= 2, "draw needs at least two x,y points");
                (Mark::Curve(svg::through(&points)), "a line".to_string())
            }
            "write" => {
                let text = args["text_to_write"].as_str().unwrap_or_default().trim().to_string();
                anyhow::ensure!(!text.is_empty(), "say what to write after the `:`");
                let hand = args["hand"].as_str().and_then(Hand::parse).unwrap_or(Hand::Cursive);
                let (rect, _, point) = self.drawing_target(args)?;
                // At a point, text is written at a size; in a box, to fit it.
                let size = if point { Some(size.unwrap_or(DEFAULT_WRITE_SIZE)) } else { size };
                (Mark::Text { text: text.clone(), hand, rect, size }, format!("“{text}”"))
            }
            "path" => {
                let d = args["d"].as_str().unwrap_or_default();
                let segs = svg::parse(d)?;
                let (rect, what, point) = self.drawing_target(args)?;
                let rect = if point {
                    let side = size.unwrap_or(DEFAULT_PICTURE_SIZE);
                    let c = rect.center();
                    Rect { x: c.x - side / 2.0, y: c.y - side / 2.0, width: side, height: side }
                } else {
                    rect
                };
                (Mark::Curve(svg::fit(&segs, rect.x, rect.y, rect.width, rect.height)), format!("a picture at {what}"))
            }
            _ => {
                let (target, what, _) = self.drawing_target(args)?;
                let mark = match shape {
                    "circle" => Mark::Ellipse(target),
                    "underline" => Mark::Underline(target),
                    "highlight" => Mark::Highlight(target),
                    "note" => Mark::Note(target),
                    "arrow" => {
                        let tail = args.get("from_x").and_then(Value::as_f64).zip(args.get("from_y").and_then(Value::as_f64));
                        let (from, to) = arrow(target, tail.map(|(x, y)| g.to_global(x, y)), g);
                        Mark::Arrow(from, to)
                    }
                    _ => Mark::Box(target),
                };
                (mark, what)
            }
        };
        let width = match args["weight"].as_str() {
            Some("thin") => STROKE / 2.0,
            Some("thick" | "bold") => STROKE * 2.0,
            _ => STROKE,
        };
        let duration = mark.duration();
        let drawing = Drawing {
            note: args["note"].as_str().map(str::to_string),
            width,
            filled: args["filled"] == true,
            ..Drawing::new(mark, color)
        };
        self.overlay.draw(drawing, ax::focused_window());
        std::thread::sleep(duration);
        let verb = if shape == "write" { "wrote" } else { "drew" };
        Ok(ok(match shape {
            "write" | "path" | "draw" => format!("{verb} {what}"),
            _ => format!("drew {shape} at {what}"),
        }))
    }

    /// What a drawing is about, in global points: a box given as corners, a
    /// control found by id or name, or a bare point (true), which with no
    /// target at all is the middle of the screen.
    fn drawing_target(&self, args: &Value) -> anyhow::Result<(Rect, String, bool)> {
        let g = self.screen.geometry;
        if let Some(c) = args["rect"].as_array().filter(|c| c.len() == 4) {
            let n = |i: usize| c[i].as_f64().unwrap_or(0.0);
            let (a, b) = (g.to_global(n(0).min(n(2)), n(1).min(n(3))), g.to_global(n(0).max(n(2)), n(1).max(n(3))));
            let rect = Rect { x: a.x, y: a.y, width: b.x - a.x, height: b.y - a.y };
            return Ok((rect, "the box".into(), false));
        }
        if args.get("id").is_some() || args.get("text").is_some() {
            let found = self.find(args, "")?;
            return Ok((found.rect, found.label, false));
        }
        let x = args["x"].as_f64().unwrap_or(500.0);
        let y = args["y"].as_f64().unwrap_or(500.0);
        let p = g.to_global(x, y);
        let (w, h) = POINT_TARGET;
        Ok((Rect { x: p.x - w / 2.0, y: p.y - h / 2.0, width: w, height: h }, format!("{x:.0},{y:.0}"), true))
    }

    fn act(&self, name: &str, args: &Value) -> Result<String, ActionError> {
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default();
        let g = self.screen.geometry;
        let guard = self.executor.control().guard();
        let exec = &self.executor;
        let status = |text: String| self.overlay.status(Some(text));

        match name {
            "click" => {
                let found = self.find(args, "")?;
                let button = if s("button") == "right" { Button::Right } else { Button::Left };
                let clicks = args.get("clicks").and_then(Value::as_u64).unwrap_or(1).clamp(1, 3) as u8;
                status(format!("Clicking {}", found.label));
                exec.click(&guard, found.rect.center(), button, clicks)?;
                Ok(format!("clicked {} ({})", found.label, found.method.describe()))
            }
            "type_text" => {
                let text = s("text");
                status("Typing".into());
                exec.type_text(&guard, text)?;
                Ok(format!("typed {} characters", text.chars().count()))
            }
            "press_keys" => {
                let keys = s("keys");
                status(format!("Pressing {keys}"));
                exec.press(&guard, &KeyCombo::parse(keys)?)?;
                Ok(format!("pressed {keys}"))
            }
            "scroll" => {
                let amount = args.get("amount").and_then(Value::as_i64).unwrap_or(5).clamp(1, 25) as i32;
                let (dx, dy) = match s("direction") {
                    "up" => (0, amount),
                    "down" => (0, -amount),
                    "left" => (amount, 0),
                    _ => (-amount, 0),
                };
                let at = self.point(args, "")?.unwrap_or_else(|| g.to_global(500.0, 500.0));
                status(format!("Scrolling {}", s("direction")));
                exec.scroll(&guard, at, dx, dy)?;
                Ok(format!("scrolled {} {amount}", s("direction")))
            }
            "drag" => {
                let from = self.point(args, "from_")?.context("say where the drag starts")?;
                let to = self.point(args, "to_")?.context("say where the drag ends")?;
                status("Dragging".into());
                exec.drag(&guard, from, to)?;
                Ok("dragged".into())
            }
            "open_app" => {
                let app = s("name");
                status(format!("Opening {app}"));
                let opened = ax::open_app(app)?;
                Ok(format!("opened {opened}"))
            }
            "open_url" => {
                let url = s("url");
                status("Opening link".into());
                crate::app::open(url)?;
                Ok(format!("opened {url}"))
            }
            other => Err(anyhow::anyhow!("unknown action `{other}`").into()),
        }
    }
}

/// An action as the notch shows it: what was done, never what was typed.
fn step_text(name: &str, args: &Value) -> Option<String> {
    let s = |k: &str| args.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
    Some(match name {
        "click" => match s("text").or(s("description")) {
            Some(target) => format!("Clicked {target}"),
            None => "Clicked".into(),
        },
        "type_text" => format!("Typed {} characters", s("text").map_or(0, |t| t.chars().count())),
        "press_keys" => format!("Pressed {}", s("keys")?),
        "scroll" => format!("Scrolled {}", s("direction").unwrap_or("down")),
        "drag" => "Dragged".into(),
        "open_app" => format!("Opened {}", s("name")?),
        "open_url" => {
            let url = s("url")?;
            let authority = url.split("://").nth(1).unwrap_or(url).split(['/', '?', '#']).next().unwrap_or(url);
            let host = authority.rsplit('@').next().unwrap_or(authority);
            format!("Opened {}", host.trim_start_matches("www."))
        }
        _ => return None,
    })
}

/// The arguments of an `act` call as they stream in, cut into commands.
pub struct ActStream {
    raw: String,
    split: Splitter,
    tx: mpsc::UnboundedSender<String>,
}

impl ActStream {
    pub fn feed(&mut self, delta: &str) {
        self.raw.push_str(delta);
        for command in self.split.push(&commands::field_prefix(&self.raw)) {
            let _ = self.tx.send(command);
        }
    }

    pub fn finish(mut self, args: &Value) {
        let text = args.get(commands::FIELD).and_then(Value::as_str).unwrap_or_default();
        for command in self.split.finish(text) {
            let _ = self.tx.send(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_say_what_was_done_but_not_what_was_typed() {
        assert_eq!(step_text("click", &json!({"id": 4, "text": "Directions"})).unwrap(), "Clicked Directions");
        assert_eq!(step_text("type_text", &json!({"text": "hunter2"})).unwrap(), "Typed 7 characters");
        assert_eq!(step_text("open_url", &json!({"url": "https://www.google.com/maps?q=x"})).unwrap(), "Opened google.com");
        assert_eq!(step_text("press_keys", &json!({"keys": "cmd+l"})).unwrap(), "Pressed cmd+l");
        assert!(step_text("wait", &json!({})).is_none());
    }

    #[test]
    fn arrows_point_in_from_the_middle_and_stop_short() {
        let g = crate::capture::Geometry { x: 0.0, y: 0.0, width: 1000.0, height: 1000.0 };
        let target = Rect { x: 900.0, y: 100.0, width: 40.0, height: 20.0 };
        let (tail, tip) = arrow(target, None, g);
        assert!(tail.x < tip.x && tail.y > tip.y, "{tail:?} -> {tip:?}");
        assert!(!target.contains(tip, 0.0) && target.contains(tip, 9.0), "{tip:?}");
        let (tail, _) = arrow(target, Some(Point::new(10.0, 10.0)), g);
        assert_eq!((tail.x, tail.y), (10.0, 10.0));
    }

    #[test]
    fn the_notch_never_shows_typed_text() {
        let secret = "correct horse battery staple";
        let step = step_text("type_text", &json!({"text": secret})).unwrap();
        assert_eq!(step, "Typed 28 characters");
        assert!(!step.contains("horse"), "{step}");
        // Characters, not bytes.
        assert_eq!(step_text("type_text", &json!({"text": "café 😀"})).unwrap(), "Typed 6 characters");
        assert_eq!(step_text("type_text", &json!({})).unwrap(), "Typed 0 characters");
    }

    #[test]
    fn the_notch_shows_only_a_links_host() {
        for (url, shown) in [
            ("https://www.google.com/search?q=private+thing", "Opened google.com"),
            ("http://example.com", "Opened example.com"),
            ("https://docs.rs#top", "Opened docs.rs"),
            ("https://news.ycombinator.com/item?id=1", "Opened news.ycombinator.com"),
            ("example.org/path/to/page", "Opened example.org"),
            ("https://alice:hunter2@www.example.com/x", "Opened example.com"),
            ("https://token@example.com", "Opened example.com"),
        ] {
            assert_eq!(step_text("open_url", &json!({"url": url})).unwrap(), shown, "{url}");
        }
    }

    #[test]
    fn steps_name_what_was_clicked_or_opened_when_known() {
        assert_eq!(step_text("click", &json!({"description": "the blue button"})).unwrap(), "Clicked the blue button");
        assert_eq!(step_text("click", &json!({"text": "Save", "description": "save"})).unwrap(), "Clicked Save");
        assert_eq!(step_text("click", &json!({"x": 10, "y": 20})).unwrap(), "Clicked");
        assert_eq!(step_text("click", &json!({"text": ""})).unwrap(), "Clicked");
        assert_eq!(step_text("scroll", &json!({"direction": "up"})).unwrap(), "Scrolled up");
        assert_eq!(step_text("scroll", &json!({})).unwrap(), "Scrolled down");
        assert_eq!(step_text("drag", &json!({"from_id": 1, "to_x": 5, "to_y": 5})).unwrap(), "Dragged");
        assert_eq!(step_text("open_app", &json!({"name": "Safari"})).unwrap(), "Opened Safari");
    }

    #[test]
    fn steps_without_their_subject_are_not_shown() {
        assert!(step_text("press_keys", &json!({})).is_none());
        assert!(step_text("open_app", &json!({"name": ""})).is_none());
        assert!(step_text("open_url", &json!({})).is_none());
        for passive in PASSIVE {
            assert!(step_text(passive, &json!({"text": "x"})).is_none(), "{passive}");
        }
        assert!(step_text("unknown", &json!({})).is_none());
    }

    #[test]
    fn passive_commands_are_drawing_pointing_clearing_and_waiting() {
        let mut passive = PASSIVE.to_vec();
        passive.sort_unstable();
        assert_eq!(passive, ["clear", "draw", "point", "wait"]);
        // Typing is not passive: it is safety-checked like any other input.
        assert!(!PASSIVE.contains(&"type_text"));
    }

    fn square() -> crate::capture::Geometry {
        crate::capture::Geometry { x: 0.0, y: 0.0, width: 1000.0, height: 1000.0 }
    }

    #[test]
    fn an_arrow_from_the_middle_has_a_fixed_length_and_stops_eight_points_short() {
        // Left of the middle, level with it: the arrow comes in from the right.
        let target = Rect { x: 100.0, y: 490.0, width: 40.0, height: 20.0 };
        let (tail, tip) = arrow(target, None, square());
        assert_eq!((tip.x, tip.y), (148.0, 500.0));
        assert_eq!((tail.x, tail.y), (148.0 + ARROW_LENGTH, 500.0));
    }

    #[test]
    fn an_arrow_aims_from_its_tail() {
        let target = Rect { x: 480.0, y: 480.0, width: 40.0, height: 40.0 };
        let (tail, tip) = arrow(target, Some(Point::new(500.0, 900.0)), square());
        assert_eq!((tail.x, tail.y), (500.0, 900.0));
        assert_eq!((tip.x, tip.y), (500.0, 528.0));
    }

    #[test]
    fn an_arrow_at_the_middle_still_points_from_outside() {
        let target = Rect { x: 480.0, y: 490.0, width: 40.0, height: 20.0 };
        let (tail, tip) = arrow(target, None, square());
        assert!(!target.contains(tip, 0.0), "{tip:?}");
        assert!(tail.x < tip.x && tail.y > tip.y, "from below left: {tail:?} -> {tip:?}");
        assert!(((tail.x - tip.x).hypot(tail.y - tip.y) - ARROW_LENGTH).abs() < 1e-9);
    }

    #[test]
    fn an_arrow_finds_the_middle_of_the_display_it_is_on() {
        let g = crate::capture::Geometry { x: 1000.0, y: 0.0, width: 1000.0, height: 1000.0 };
        // Above the second display's middle: the arrow comes up from below.
        let target = Rect { x: 1480.0, y: 100.0, width: 40.0, height: 40.0 };
        let (tail, tip) = arrow(target, None, g);
        assert_eq!((tip.x, tip.y), (1500.0, 148.0));
        assert_eq!((tail.x, tail.y), (1500.0, 148.0 + ARROW_LENGTH));
    }

    fn stream() -> (ActStream, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (ActStream { raw: String::new(), split: Splitter::default(), tx }, rx)
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn a_command_is_sent_only_once_its_line_is_complete() {
        let (mut s, mut rx) = stream();
        s.feed("{\"comm");
        s.feed("ands\": \"c 1");
        assert!(drain(&mut rx).is_empty());
        s.feed("7\\nt Vid");
        assert_eq!(drain(&mut rx), ["c 17"]);
        s.feed("eo Ideas\\nk ret");
        assert_eq!(drain(&mut rx), ["t Video Ideas"]);
        s.feed("urn\"}");
        assert!(drain(&mut rx).is_empty(), "the last line waits for the end of the call");
        s.finish(&json!({"commands": "c 17\nt Video Ideas\nk return"}));
        assert_eq!(drain(&mut rx), ["k return"]);
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected)), "finishing closes the stream");
    }

    #[test]
    fn an_escape_cut_in_two_waits_for_its_second_half() {
        let (mut s, mut rx) = stream();
        s.feed("{\"commands\":\"c 1\\");
        assert!(drain(&mut rx).is_empty());
        s.feed("nc 2\\u00");
        assert_eq!(drain(&mut rx), ["c 1"]);
        s.feed("3bc 3;");
        assert_eq!(drain(&mut rx), ["c 2", "c 3"]);
    }

    #[test]
    fn a_semicolon_inside_quotes_does_not_end_a_command() {
        let (mut s, mut rx) = stream();
        s.feed(r#"{"commands":"t \"a;b\"; k return\n"}"#);
        assert_eq!(drain(&mut rx), ["t \"a;b\"", "k return"]);
        s.finish(&json!({"commands": "t \"a;b\"; k return\n"}));
        assert!(drain(&mut rx).is_empty(), "nothing is sent twice");
    }

    #[test]
    fn finish_alone_sends_every_command_in_order() {
        // Some providers deliver the arguments only when the call is done.
        let (s, mut rx) = stream();
        s.finish(&json!({"commands": "o Safari\n\n  u https://example.com ;w 1\n"}));
        assert_eq!(drain(&mut rx), ["o Safari", "u https://example.com", "w 1"]);
    }

    #[test]
    fn finish_without_commands_sends_nothing() {
        let (s, mut rx) = stream();
        s.finish(&json!({}));
        assert!(drain(&mut rx).is_empty());
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected)));
    }

    #[test]
    fn feeding_after_the_runner_has_gone_does_not_panic() {
        let (mut s, rx) = stream();
        drop(rx);
        s.feed("{\"commands\":\"c 1\\nc 2\\n");
        s.finish(&json!({"commands": "c 1\nc 2\nc 3"}));
    }

    #[test]
    fn every_tool_has_an_object_schema_and_act_requires_its_commands() {
        let specs = specs();
        let names: Vec<_> = specs.iter().map(|s| s.name).collect();
        assert_eq!(names, [DO_TASK, IGNORE, PAUSE_LISTENING, STOP_TASK, ACT, LIST_CONTROLS]);
        for s in &specs {
            assert_eq!(s.parameters["type"], "object", "{}", s.name);
            assert!(!s.description.is_empty(), "{}", s.name);
        }
        let act = specs.iter().find(|s| s.name == ACT).unwrap();
        assert_eq!(act.parameters["required"], json!([commands::FIELD]));
        assert_eq!(act.parameters["properties"][commands::FIELD]["type"], "string");
        assert_eq!(specs.iter().find(|s| s.name == DO_TASK).unwrap().parameters["required"], json!(["task"]));
    }

    #[test]
    fn results_say_whether_they_succeeded() {
        assert_eq!(ok("clicked Save".into()), json!({"ok": true, "did": "clicked Save"}));
        assert_eq!(failed(anyhow::anyhow!("no such element")), json!({"ok": false, "error": "no such element"}));
    }

    #[test]
    fn settling_after_a_command_is_quicker_than_after_a_tool_call() {
        let (react, quiet, cap) = STEP_SETTLE;
        assert!(react <= REACT && quiet <= QUIET);
        assert!(react < cap && quiet < cap && REACT < SETTLE_CAP && QUIET < SETTLE_CAP);
    }
}
