//! Microphone and speaker. Each platform echo-cancels the model's own voice
//! out of the mic, so the user can talk over it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(windows)]
mod pcm;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

pub const OUTPUT_RATE: u32 = 24_000;

enum Command {
    Play(Vec<f32>),
    Flush,
    Duck(bool),
}

/// How loud speech stays while someone else talks over it.
const DUCKED_VOLUME: f32 = 0.25;

#[derive(Clone)]
pub struct Speaker {
    commands: mpsc::Sender<Command>,
    levels: Arc<Levels>,
}

/// The loudest the mic and the speaker have been since they were last read,
/// as the RMS of one buffer.
#[derive(Default)]
struct Levels {
    mic: AtomicU32,
    out: AtomicU32,
}

impl Levels {
    fn note(slot: &AtomicU32, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        slot.fetch_max(rms.to_bits(), Ordering::Relaxed);
    }

    fn take(slot: &AtomicU32) -> f32 {
        f32::from_bits(slot.swap(0, Ordering::Relaxed))
    }
}

impl Speaker {
    pub fn play(&self, pcm16: &[i16]) {
        let samples = pcm16.iter().map(|s| *s as f32 / 32768.0).collect();
        let _ = self.commands.send(Command::Play(samples));
    }

    /// Drops everything queued: used when the user barges in.
    pub fn flush(&self) {
        let _ = self.commands.send(Command::Flush);
    }

    /// Turns speech down while someone talks, or back up.
    pub fn duck(&self, on: bool) {
        let _ = self.commands.send(Command::Duck(on));
    }

    /// The loudest mic input and speaker output since the last call.
    pub fn take_levels(&self) -> (f32, f32) {
        (Levels::take(&self.levels.mic), Levels::take(&self.levels.out))
    }
}

/// Linear resampler that keeps its phase across calls.
pub struct Resampler {
    step: f64,
    position: f64,
    last: f32,
}

impl Resampler {
    pub fn new(from: f64, to: f64) -> Self {
        Self { step: from / to, position: 0.0, last: 0.0 }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<i16>) {
        let sample = |i: isize| if i < 0 { self.last } else { input[i as usize] };
        while self.position < input.len() as f64 {
            let i = self.position.floor() as isize;
            let frac = (self.position - i as f64) as f32;
            let a = sample(i - 1);
            let b = sample(i);
            let v = a + (b - a) * frac;
            out.push((v.clamp(-1.0, 1.0) * 32767.0) as i16);
            self.position += self.step;
        }
        self.position -= input.len() as f64;
        if let Some(l) = input.last() {
            self.last = *l;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_48k_to_16k_continuously() {
        let mut r = Resampler::new(48_000.0, 16_000.0);
        let mut out = Vec::new();
        for _ in 0..10 {
            r.process(&vec![0.5; 480], &mut out);
        }
        assert_eq!(out.len(), 1600);
        assert!(out[10..].iter().all(|s| (*s - 16383).abs() <= 1));
    }
}
