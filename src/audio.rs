//! Microphone and speaker through one AVAudioEngine with Voice Processing
//! enabled, so the model's own voice is echo-cancelled out of the mic and the
//! user can talk over it.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use block2::RcBlock;
use objc2::AnyThread;
use objc2_avf_audio::{AVAudioEngine, AVAudioFormat, AVAudioMixing, AVAudioPCMBuffer, AVAudioPlayerNode, AVAudioTime};
use tokio::sync::mpsc::UnboundedSender;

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

/// How often the audio thread checks that the engine is still capturing.
const WATCHDOG_INTERVAL: Duration = Duration::from_millis(500);
/// A running engine whose mic tap has been silent this long has stalled.
const MIC_STALL: Duration = Duration::from_secs(2);

/// Starts the engine on its own thread. Mic audio arrives on `mic` as mono
/// PCM16 at `mic_rate`.
///
/// macOS stops an AVAudioEngine whenever the audio hardware is reconfigured,
/// for instance when another app starts playing at a different sample rate,
/// and the mic tap then simply goes quiet. A watchdog rebuilds the engine
/// when it has stopped or its tap has stalled.
pub fn start(mic_rate: u32, mic: UnboundedSender<Vec<i16>>) -> anyhow::Result<Speaker> {
    let (commands, rx) = mpsc::channel::<Command>();
    let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<()>>();
    let levels = Arc::new(Levels::default());
    let engine_levels = levels.clone();
    std::thread::Builder::new()
        .name("audio".into())
        .spawn(move || {
            let epoch = Instant::now();
            let heard = Arc::new(AtomicU64::new(0));
            let since_heard = |heard: &AtomicU64| epoch.elapsed().saturating_sub(Duration::from_millis(heard.load(Ordering::Relaxed)));
            let build = || {
                heard.store(epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                setup(mic_rate, mic.clone(), heard.clone(), epoch, engine_levels.clone())
            };
            let (mut engine, mut player, mut format) = match build() {
                Ok(e) => {
                    let _ = ready_tx.send(Ok(()));
                    e
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            loop {
                let command = match rx.recv_timeout(WATCHDOG_INTERVAL) {
                    Ok(command) => command,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let running = unsafe { engine.isRunning() };
                        let stalled = since_heard(&heard) > MIC_STALL;
                        if running && !stalled {
                            continue;
                        }
                        tracing::warn!(running, stalled, "audio engine stopped capturing; restarting it");
                        unsafe { engine.stop() };
                        match build() {
                            Ok(rebuilt) => (engine, player, format) = rebuilt,
                            Err(e) => tracing::error!("could not restart audio: {e:#}"),
                        }
                        continue;
                    }
                };
                match command {
                    Command::Play(samples) => unsafe {
                        let Some(buffer) = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(
                            AVAudioPCMBuffer::alloc(),
                            &format,
                            samples.len() as u32,
                        ) else {
                            continue;
                        };
                        let channel = (*buffer.floatChannelData()).as_ptr();
                        std::ptr::copy_nonoverlapping(samples.as_ptr(), channel, samples.len());
                        buffer.setFrameLength(samples.len() as u32);
                        player.scheduleBuffer_completionHandler(&buffer, std::ptr::null_mut());
                        if !player.isPlaying() {
                            player.play();
                        }
                    },
                    Command::Flush => unsafe {
                        player.stop();
                        player.play();
                        player.setVolume(1.0);
                    },
                    Command::Duck(on) => unsafe { player.setVolume(if on { DUCKED_VOLUME } else { 1.0 }) },
                }
            }
            unsafe { engine.stop() };
        })
        .context("spawn audio thread")?;
    ready_rx.recv().context("audio thread exited")??;
    Ok(Speaker { commands, levels })
}

type Engine = (
    objc2::rc::Retained<AVAudioEngine>,
    objc2::rc::Retained<AVAudioPlayerNode>,
    objc2::rc::Retained<AVAudioFormat>,
);

fn setup(
    mic_rate: u32,
    mic: UnboundedSender<Vec<i16>>,
    heard: Arc<AtomicU64>,
    epoch: Instant,
    levels: Arc<Levels>,
) -> anyhow::Result<Engine> {
    unsafe {
        let engine = AVAudioEngine::new();
        let input = engine.inputNode();
        let output = engine.outputNode();
        input
            .setVoiceProcessingEnabled_error(true)
            .map_err(|e| anyhow!("voice processing: {}", e.localizedDescription()))?;
        // Voice processing reconfigures the output unit. Its format has to be
        // read now, before anything is connected, and wired explicitly to the
        // mixer, or the engine fails to start with -10875.
        let output_format = output.inputFormatForBus(0);

        let input_format = input.outputFormatForBus(0);
        let resampler = Mutex::new(Resampler::new(input_format.sampleRate(), mic_rate as f64));
        let mic_levels = levels.clone();
        let tap = RcBlock::new(move |buffer: NonNull<AVAudioPCMBuffer>, _: NonNull<AVAudioTime>| {
            heard.store(epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
            let buffer = buffer.as_ref();
            let frames = buffer.frameLength() as usize;
            let data = buffer.floatChannelData();
            if data.is_null() || frames == 0 {
                return;
            }
            let channel = std::slice::from_raw_parts((*data).as_ptr(), frames);
            Levels::note(&mic_levels.mic, channel);
            let mut out = Vec::with_capacity(frames);
            resampler.lock().unwrap().process(channel, &mut out);
            let _ = mic.send(out);
        });
        input.installTapOnBus_bufferSize_format_block(0, 1024, None, RcBlock::as_ptr(&tap));

        let player = AVAudioPlayerNode::new();
        engine.attachNode(&player);
        let format = AVAudioFormat::initStandardFormatWithSampleRate_channels(
            AVAudioFormat::alloc(),
            OUTPUT_RATE as f64,
            1,
        )
        .context("output format")?;
        let mixer = engine.mainMixerNode();
        engine.connect_to_format(&player, &mixer, Some(&format));
        engine.connect_to_format(&mixer, &output, Some(&output_format));
        // What is actually playing, for the notch; the model's audio arrives
        // faster than it plays.
        let played = RcBlock::new(move |buffer: NonNull<AVAudioPCMBuffer>, _: NonNull<AVAudioTime>| {
            let buffer = buffer.as_ref();
            let data = buffer.floatChannelData();
            if !data.is_null() {
                Levels::note(&levels.out, std::slice::from_raw_parts((*data).as_ptr(), buffer.frameLength() as usize));
            }
        });
        mixer.installTapOnBus_bufferSize_format_block(0, 1024, None, RcBlock::as_ptr(&played));
        engine.prepare();
        engine
            .startAndReturnError()
            .map_err(|e| anyhow!("audio engine: {}", e.localizedDescription()))?;
        player.play();
        Ok((engine, player, format))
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
