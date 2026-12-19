// Launched from Explorer, a console program would open a console window.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod app;
mod audio;
mod bench;
mod catalog;
mod ax;
mod capture;
mod commands;
mod control;
mod doctor;
mod elements;
mod geom;
mod grid;
mod input;
mod locate;
mod menu;
mod notch;
mod ocr;
mod overlay;
mod permissions;
mod prefs;
mod provider;
mod safety;
mod secrets;
mod session;
mod setup;
mod svg;
mod takeover;
mod text_match;
mod tools;
mod web;
mod worker;

use std::io::IsTerminal;
use std::sync::Arc;

use clap::{Parser, Subcommand};
#[cfg(target_os = "macos")]
use core_graphics::event::CGEventFlags;

use crate::app::MainThread;
use crate::control::Control;
use crate::input::Speed;

/// Realtime voice computer use for macOS and Windows.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    overrides: Overrides,
}

/// Choices given on the command line or in the environment. Each wins over
/// what was chosen in Settings, which wins over the default.
#[derive(clap::Args, Clone)]
struct Overrides {
    /// The voice model, instead of the one chosen in Settings.
    #[arg(long, env = "PARACHUTE_MODEL")]
    model: Option<String>,

    /// The voice, instead of the one chosen in Settings.
    #[arg(long, env = "PARACHUTE_VOICE")]
    voice: Option<String>,

    /// How fast the pointer moves and text is typed. Defaults to the choice
    /// made in setup.
    #[arg(long, value_enum)]
    speed: Option<Speed>,

    /// Longest edge, in pixels, of the frames sent to the model.
    #[arg(long, default_value_t = 1280)]
    max_edge: u32,

    /// OpenAI model that carries out multi-step tasks for the voice model.
    #[arg(long, env = "PARACHUTE_WORKER_MODEL")]
    worker_model: Option<String>,

    /// How hard the worker model thinks before each step.
    #[arg(long, env = "PARACHUTE_WORKER_EFFORT")]
    worker_effort: Option<String>,

    /// OpenAI processing tier for the worker: `priority` is faster and costs more.
    #[arg(long, env = "PARACHUTE_WORKER_TIER")]
    worker_tier: Option<String>,

    /// Frames a second of screen video, 1 to 15, or `off`, for a voice model
    /// that takes video (GPT-Live). Off, it connects without video.
    #[arg(long, env = "PARACHUTE_VIDEO_FPS")]
    video_fps: Option<String>,

    /// Who carries out what GPT-Live delegates: `client`, Parachute's own
    /// worker (the default), or `responses`, the same model run by GPT-Live.
    #[arg(long, env = "PARACHUTE_DELEGATION")]
    delegation: Option<String>,

    /// Send silence instead of the microphone and play no replies, as a
    /// benchmark does so the room cannot change its results.
    #[arg(long)]
    mute: bool,
}

impl Overrides {
    fn chosen(&self, given: &Option<String>, key: &str, default: &str) -> String {
        given.clone().or_else(|| prefs::text(key)).unwrap_or_else(|| default.to_string())
    }

    /// The worker's model, effort and processing tier.
    fn worker(&self) -> (String, String, String) {
        (
            self.chosen(&self.worker_model, prefs::WORKER_MODEL, worker::DEFAULT_MODEL),
            self.chosen(&self.worker_effort, prefs::WORKER_EFFORT, worker::DEFAULT_EFFORT),
            self.chosen(&self.worker_tier, prefs::WORKER_TIER, worker::DEFAULT_TIER),
        )
    }

    /// Everything a voice session needs, as chosen right now.
    fn session_options(&self) -> anyhow::Result<session::Options> {
        let (worker_model, worker_effort, worker_tier) = self.worker();
        Ok(session::Options {
            key: secrets::api_key()?,
            model: self.model.clone().or_else(|| prefs::text(prefs::VOICE_MODEL)),
            voice: self.voice.clone().or_else(|| prefs::text(prefs::VOICE)),
            speed: self.speed.or_else(prefs::speed).unwrap_or(Speed::Fast),
            max_edge: self.max_edge,
            worker_model,
            worker_effort,
            worker_tier,
            instructions: prefs::text(prefs::INSTRUCTIONS),
            video_fps: prefs::video_fps(self.video_fps.clone().or_else(|| prefs::text(prefs::VIDEO_FPS)).as_deref()),
            mute: self.mute,
            delegation: provider::Delegation::from_name(&self.chosen(&self.delegation, prefs::DELEGATION, "client")).unwrap_or_default(),
        })
    }
}

#[derive(Subcommand)]
enum Command {
    /// Save the OpenAI API key to the login Keychain.
    Auth,
    /// Check permissions, screen capture, microphone and the overlay.
    Doctor,
    /// Measure how accurately each locating method hits controls on screen.
    Bench {
        /// How many controls to test.
        #[arg(long, default_value_t = 15)]
        cases: usize,
    },
    /// Run act commands against the frontmost app without a model, printing
    /// each result and how long it took.
    Act {
        /// Commands, one per line or separated by `;`.
        commands: String,
        /// Seconds to wait first, to bring the app to the front.
        #[arg(long, default_value_t = 0)]
        delay: u64,
    },
    /// Carry out one task with the worker model alone, without voice.
    Task {
        task: String,
        /// Seconds to wait first, to bring the app to the front.
        #[arg(long, default_value_t = 0)]
        delay: u64,
    },
    /// Show what Parachute can see in the frontmost app: its accessibility tree,
    /// its controls, and what lies under a piece of on-screen text.
    Inspect {
        /// Seconds to wait first, to bring the app to the front.
        #[arg(long, default_value_t = 0)]
        delay: u64,
        /// On-screen text to find and hit-test.
        #[arg(long)]
        text: Option<String>,
    },
}

/// Logs to the terminal when there is one; launched from Finder or the Start
/// menu, to parachute.log in `app::log_dir()`.
fn init_logging() {
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "parachute=info".into());
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    if std::io::stderr().is_terminal() {
        builder.with_writer(std::io::stderr).init();
        return;
    }
    let dir = app::log_dir();
    let file = std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::OpenOptions::new().create(true).append(true).open(dir.join("parachute.log")));
    match file {
        Ok(file) => builder.with_ansi(false).with_writer(std::sync::Mutex::new(file)).init(),
        Err(_) => builder.with_writer(std::io::stderr).init(),
    }
}

fn main() {
    #[cfg(windows)]
    app::attach_console();
    init_logging();
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("install the TLS crypto provider");
    if let Err(e) = run(Cli::parse()) {
        exit_with(e);
    }
}

/// Errors go through the logger so they reach the log file when launched
/// from Finder or the Start menu, where there is no terminal.
fn exit_with(error: anyhow::Error) -> ! {
    tracing::error!("{error:#}");
    std::process::exit(1)
}

fn main_thread() -> anyhow::Result<MainThread> {
    MainThread::new().ok_or_else(|| anyhow::anyhow!("Parachute must start on the main thread"))
}

fn run(cli: Cli) -> anyhow::Result<()> {
    #[cfg(windows)]
    app::prepare()?;
    match cli.command {
        Some(Command::Auth) => return secrets::store_from_stdin(),
        Some(Command::Doctor) => {
            let mtm = main_thread()?;
            let overlay = overlay::install(mtm);
            let control = Arc::new(Control::new());
            takeover::spawn(control.clone());
            std::thread::spawn(move || {
                let mut healthy = doctor::run(overlay.clone());
                healthy &= doctor::report("pointer takeover", doctor::self_input_check(control, overlay));
                std::process::exit(if healthy { 0 } else { 1 })
            });
            overlay::run_app(mtm)
        }
        Some(Command::Bench { cases }) => return bench::run(cases),
        Some(Command::Act { commands, delay }) => {
            let mtm = main_thread()?;
            let overlay = overlay::install(mtm);
            let control = Arc::new(Control::new());
            takeover::spawn(control.clone());
            std::thread::spawn(move || {
                let code = match bench::act(overlay, control, &commands, delay) {
                    Ok(()) => 0,
                    Err(e) => {
                        tracing::error!("{e:#}");
                        1
                    }
                };
                std::process::exit(code)
            });
            overlay::run_app(mtm)
        }
        Some(Command::Task { task, delay }) => {
            let key = secrets::api_key()?;
            let mtm = main_thread()?;
            let overlay = overlay::install(mtm);
            let control = Arc::new(Control::new());
            takeover::spawn(control.clone());
            let (model, effort, tier) = cli.overrides.worker();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(delay));
                let code = match bench::task(overlay, control, key, model, effort, tier, &task) {
                    Ok(()) => 0,
                    Err(e) => {
                        tracing::error!("{e:#}");
                        1
                    }
                };
                std::process::exit(code)
            });
            overlay::run_app(mtm)
        }
        Some(Command::Inspect { delay, text }) => return bench::inspect(delay, text.as_deref()),
        None => {}
    }

    #[cfg(windows)]
    {
        if !app::single_instance() {
            return Ok(());
        }
        web::ensure_runtime()?;
    }
    let mtm = main_thread()?;
    let overlay = overlay::install(mtm);
    menu::install(mtm);
    let launch: Box<dyn FnOnce()> = Box::new(move || {
        if let Err(e) = start(cli, overlay, mtm) {
            exit_with(e);
        }
    });
    if setup::needed() {
        setup::show(mtm, Some(launch));
    } else {
        launch();
    }
    overlay::run_app(mtm)
}

/// Shows the notch and runs voice sessions, one after another: a session
/// ends when a setting it depends on changes, and the next one starts with
/// the new choice. Runs on the main thread.
fn start(cli: Cli, overlay: overlay::Overlay, mtm: MainThread) -> anyhow::Result<()> {
    let (notch, notch_actions) = notch::install(mtm);
    let status = notch.clone();
    overlay.route_status(move |text| status.activity(text.as_deref()));
    let control = Arc::new(Control::new());
    takeover::spawn(control.clone());
    let (control_space, control_shift_space) = shortcut_modifiers();
    takeover::spawn_shortcuts(vec![
        (control_space, Box::new(notch::summon)),
        (control_shift_space, Box::new(notch::toggle_listening)),
    ]);

    let overrides = cli.overrides;
    let actions = Arc::new(tokio::sync::Mutex::new(notch_actions));
    std::thread::Builder::new().name("session".into()).spawn(move || {
        loop {
            let outcome = overrides.session_options().and_then(|options| {
                let runtime = tokio::runtime::Runtime::new()?;
                let ended = runtime.block_on(session::run(options, overlay.clone(), notch.clone(), actions.clone(), control.clone()));
                // Ends everything the session started, its audio and capture included.
                runtime.shutdown_timeout(std::time::Duration::from_millis(500));
                ended
            });
            match outcome {
                Ok(()) => tracing::info!("starting a new voice session"),
                // The app stays open after a failure, so the user sees why and
                // can fix it in Settings, which starts a session again.
                Err(e) => {
                    tracing::error!("{e:#}");
                    notch.failed(&format!("{e:#}"));
                    session::wait_for_restart(&actions);
                }
            }
        }
    })?;
    Ok(())
}

/// The modifiers of Control-Space, which opens the chat, and of
/// Control-Shift-Space, which pauses listening.
#[cfg(target_os = "macos")]
fn shortcut_modifiers() -> (CGEventFlags, CGEventFlags) {
    (CGEventFlags::CGEventFlagControl, CGEventFlags::CGEventFlagControl | CGEventFlags::CGEventFlagShift)
}

#[cfg(windows)]
fn shortcut_modifiers() -> (takeover::Modifiers, takeover::Modifiers) {
    (takeover::Modifiers::CONTROL, takeover::Modifiers::CONTROL | takeover::Modifiers::SHIFT)
}
