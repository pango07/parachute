//! `parachute doctor`: exercises every local subsystem without a model, so a
//! missing permission or broken capture shows up before a session does.

#[cfg(target_os = "macos")] mod mac;
#[cfg(target_os = "macos")] use mac as platform;
#[cfg(windows)] mod win;
#[cfg(windows)] use win as platform;

use std::time::Duration;

use crate::overlay::Overlay;
use crate::{audio, ax, capture::Screen};

pub fn report(name: &str, result: anyhow::Result<String>) -> bool {
    match result {
        Ok(detail) => {
            eprintln!("  ok    {name}: {detail}");
            true
        }
        Err(e) => {
            eprintln!("  FAIL  {name}: {e:#}");
            false
        }
    }
}

pub fn run(overlay: Overlay) -> bool {
    eprintln!("Parachute doctor");
    // Shown first so the captured frame below proves the overlay is excluded.
    overlay.status(Some("Parachute doctor".into()));
    overlay.draw(
        crate::overlay::Drawing {
            note: Some("overlay check".into()),
            ..crate::overlay::Drawing::new(
                crate::overlay::Mark::Box(crate::ax::Rect { x: 60.0, y: 120.0, width: 260.0, height: 80.0 }),
                crate::overlay::Color::CANOPY,
            )
        },
        None,
    );
    std::thread::sleep(Duration::from_millis(500));
    let mut healthy = true;

    let (permission, granted) = platform::permission();
    healthy &= report(permission, granted);

    healthy &= report("screen capture", (|| {
        let screen = Screen::start(1280, 4)?;
        screen.wait_newer(0, Duration::from_secs(3));
        let frame = screen.encode(72).ok_or_else(|| anyhow::anyhow!("no frame within 3s"))?;
        let path = std::env::temp_dir().join("parachute-doctor.jpg");
        std::fs::write(&path, &frame.jpeg)?;
        let g = screen.geometry;
        Ok(format!("{}×{} pt display, {} KB frame saved to {}", g.width, g.height, frame.jpeg.len() / 1024, path.display()))
    })());

    healthy &= report("microphone", (|| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _speaker = audio::start(16_000, tx)?;
        std::thread::sleep(Duration::from_secs(2));
        let mut samples = Vec::new();
        while let Ok(chunk) = rx.try_recv() {
            samples.extend(chunk);
        }
        anyhow::ensure!(!samples.is_empty(), "no audio captured ({})", platform::NO_AUDIO);
        let rms = (samples.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt();
        Ok(format!("{:.1}s captured at 16 kHz with echo cancellation, RMS level {rms:.0}", samples.len() as f64 / 16_000.0))
    })());

    healthy &= report("frontmost app", ax::frontmost_app()
        .map(|a| format!("{} (pid {})", a.name, a.pid))
        .ok_or_else(|| anyhow::anyhow!("unavailable")));

    healthy &= report("accessibility tree", (|| {
        let front = ax::frontmost_app().ok_or_else(|| anyhow::anyhow!("no frontmost app"))?;
        let started = std::time::Instant::now();
        let found = ax::find(&front.name, None).into_iter().next();
        Ok(match found {
            Some(m) => format!("found {} “{}” in {} ms", m.element.role, m.element.label, started.elapsed().as_millis()),
            None => format!("searched {} in {} ms, no element named after the app", front.name, started.elapsed().as_millis()),
        })
    })());

    eprintln!("  info  overlay: a status pill and a labelled box are on screen; neither should appear in the saved frame");
    std::thread::sleep(Duration::from_secs(2));
    healthy
}

/// Moves the pointer 40pt and back, and confirms the takeover tap ignores
/// our own synthesized events while still timing the user's.
pub fn self_input_check(control: std::sync::Arc<crate::control::Control>, overlay: Overlay) -> anyhow::Result<String> {
    use crate::input::{Executor, Speed};
    std::thread::sleep(Duration::from_millis(1500));
    let exec = Executor::new(control.clone(), overlay, Speed::Fast);
    let start = Executor::cursor()?;
    let guard = control.guard();
    let there = crate::geom::Point::new(start.x + 40.0, start.y);
    exec.move_to(&guard, there, false).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    exec.move_to(&guard, start, false).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    std::thread::sleep(Duration::from_millis(200));
    guard.check().map_err(|i| anyhow::anyhow!("our own movement was mistaken for the user: {i:?}"))?;
    Ok(format!("synthetic moves ignored; user idle for {} ms", control.user_idle_for().as_millis()))
}
