use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

/// Written into `EVENT_SOURCE_USER_DATA` on every event we synthesize, so the
/// takeover tap can tell the agent's input from the user's.
pub const SYNTHETIC_MARKER: i64 = 0x5550_4452;

/// How long after the user's last physical input the agent keeps its hands off.
pub const USER_IDLE_THRESHOLD: Duration = Duration::from_millis(1200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interruption {
    UserInput,
    Stopped,
}

impl Interruption {
    pub fn describe(self) -> &'static str {
        match self {
            Interruption::UserInput => "interrupted: the user took control of the mouse or keyboard",
            Interruption::Stopped => "stopped: the user pressed Escape twice to stop the task",
        }
    }
}

/// Shared between the takeover tap (writer) and the executor (reader).
pub struct Control {
    epoch: Instant,
    last_user_input_ms: AtomicU64,
    stop_generation: AtomicU64,
    pub stop_requested: Notify,
}

impl Control {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            last_user_input_ms: AtomicU64::new(0),
            stop_generation: AtomicU64::new(0),
            stop_requested: Notify::new(),
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64 + 1
    }

    pub fn note_user_input(&self) {
        self.last_user_input_ms.store(self.now_ms(), Ordering::Relaxed);
    }

    pub fn request_stop(&self) {
        self.stop_generation.fetch_add(1, Ordering::SeqCst);
        self.stop_requested.notify_waiters();
    }

    pub fn user_idle_for(&self) -> Duration {
        let last = self.last_user_input_ms.load(Ordering::Relaxed);
        Duration::from_millis(self.now_ms().saturating_sub(last))
    }

    /// Captures the moment an action starts; anything the user does after it
    /// interrupts that action.
    pub fn guard(&self) -> ActionGuard<'_> {
        ActionGuard {
            control: self,
            started_ms: self.now_ms(),
            generation: self.stop_generation.load(Ordering::SeqCst),
        }
    }
}

pub struct ActionGuard<'a> {
    control: &'a Control,
    started_ms: u64,
    generation: u64,
}

impl ActionGuard<'_> {
    pub fn check(&self) -> Result<(), Interruption> {
        if self.control.stop_generation.load(Ordering::SeqCst) != self.generation {
            return Err(Interruption::Stopped);
        }
        if self.control.last_user_input_ms.load(Ordering::Relaxed) > self.started_ms {
            return Err(Interruption::UserInput);
        }
        Ok(())
    }

    pub fn sleep(&self, duration: Duration) -> Result<(), Interruption> {
        let deadline = Instant::now() + duration;
        loop {
            self.check()?;
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(15)));
        }
    }
}
