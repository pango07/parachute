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
use objc2::rc::Retained;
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
/// A running engine whose mic has delivered nothing but zeros this long has stalled.
const MIC_STALL: Duration = Duration::from_secs(2);
/// A route change can move the default devices several times within a
/// second or two; let it settle before starting again.
const SETTLE: Duration = Duration::from_millis(400);
/// Restarts in place before giving up on the engine and building a new one.
const RESTARTS_IN_PLACE: u32 = 1;

/// Starts the engine on its own thread. Mic audio arrives on `mic` as mono
/// PCM16 at `mic_rate`.
///
/// macOS stops an AVAudioEngine whenever the audio hardware is reconfigured,
/// for instance when headphones connect or another app starts playing at a
/// different sample rate, and the mic then goes quiet. A watchdog notices the
/// engine stopping or the mic delivering only zeros and starts it again.
pub fn start(mic_rate: u32, mic: UnboundedSender<Vec<i16>>) -> anyhow::Result<Speaker> {
    let (commands, rx) = mpsc::channel::<Command>();
    let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<()>>();
    let levels = Arc::new(Levels::default());
    let sink = Sink { mic_rate, mic, heard: Arc::new(AtomicU64::new(0)), epoch: Instant::now(), levels: levels.clone() };
    std::thread::Builder::new()
        .name("audio".into())
        .spawn(move || {
            let mut current = match Engine::new(&sink) {
                Ok(e) => {
                    let _ = ready_tx.send(Ok(()));
                    Some(e)
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let mut restarts = 0;
            loop {
                let command = match rx.recv_timeout(WATCHDOG_INTERVAL) {
                    Ok(command) => command,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let running = current.as_ref().is_some_and(Engine::is_running);
                        let stalled = sink.since_heard() > MIC_STALL;
                        if running && !stalled {
                            restarts = 0;
                            continue;
                        }
                        tracing::warn!(running, stalled, restarts, "audio engine stopped capturing; restarting it");
                        std::thread::sleep(SETTLE);
                        restarts += 1;
                        current = match current.take() {
                            Some(engine) if restarts <= RESTARTS_IN_PLACE => {
                                if let Err(e) = engine.start(&sink) {
                                    tracing::warn!("could not restart audio in place: {e:#}");
                                }
                                Some(engine)
                            }
                            stale => {
                                if let Some(engine) = stale {
                                    engine.teardown();
                                }
                                restarts = 0;
                                Engine::new(&sink).inspect_err(|e| tracing::error!("could not rebuild audio: {e:#}")).ok()
                            }
                        };
                        continue;
                    }
                };
                let Some(Engine { player, format, .. }) = &current else { continue };
                match command {
                    Command::Play(samples) => unsafe {
                        let Some(buffer) = AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(
                            AVAudioPCMBuffer::alloc(),
                            format,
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
            if let Some(engine) = current {
                engine.teardown();
            }
        })
        .context("spawn audio thread")?;
    ready_rx.recv().context("audio thread exited")??;
    Ok(Speaker { commands, levels })
}

/// Where captured audio goes, whichever engine captures it.
struct Sink {
    mic_rate: u32,
    mic: UnboundedSender<Vec<i16>>,
    /// Milliseconds after `epoch` that the mic last delivered real audio.
    heard: Arc<AtomicU64>,
    epoch: Instant,
    levels: Arc<Levels>,
}

impl Sink {
    fn mark_heard(&self) {
        self.heard.store(self.epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn since_heard(&self) -> Duration {
        self.epoch.elapsed().saturating_sub(Duration::from_millis(self.heard.load(Ordering::Relaxed)))
    }
}

struct Engine {
    engine: Retained<AVAudioEngine>,
    player: Retained<AVAudioPlayerNode>,
    format: Retained<AVAudioFormat>,
}

impl Engine {
    fn new(sink: &Sink) -> anyhow::Result<Self> {
        let engine = unsafe {
            let engine = AVAudioEngine::new();
            engine
                .inputNode()
                .setVoiceProcessingEnabled_error(true)
                .map_err(|e| anyhow!("voice processing: {}", e.localizedDescription()))?;
            let player = AVAudioPlayerNode::new();
            engine.attachNode(&player);
            let format =
                AVAudioFormat::initStandardFormatWithSampleRate_channels(AVAudioFormat::alloc(), OUTPUT_RATE as f64, 1)
                    .context("output format")?;
            Self { engine, player, format }
        };
        engine.start(sink)?;
        Ok(engine)
    }

    fn is_running(&self) -> bool {
        unsafe { self.engine.isRunning() }
    }

    /// Wires the engine to the devices it is on now and starts it.
    ///
    /// Voice processing follows the default devices by itself, so after a
    /// route change the same engine is started again at the new formats. A
    /// second voice-processing engine in the process captures nothing but
    /// zeros, and turning voice processing off while it is still moving to
    /// the new devices can hang.
    fn start(&self, sink: &Sink) -> anyhow::Result<()> {
        unsafe {
            let Self { engine, player, format } = self;
            let input = engine.inputNode();
            let output = engine.outputNode();
            // Voice processing reconfigures the output unit. The mixer has to
            // be wired to it at the format it now runs at, read before the
            // mixer is touched (touching it wires it at a default format), or
            // the engine fails to start with -10875.
            let output_format = output.outputFormatForBus(0);
            anyhow::ensure!(output_format.sampleRate() > 0.0, "the output device has no format yet");
            let mixer = engine.mainMixerNode();
            engine.stop();
            input.removeTapOnBus(0);
            mixer.removeTapOnBus(0);

            sink.mark_heard();
            let input_format = input.outputFormatForBus(0);
            tracing::info!(rate = input_format.sampleRate(), channels = input_format.channelCount(), "microphone format");
            let resampler = Mutex::new(Resampler::new(input_format.sampleRate(), sink.mic_rate as f64));
            let (mic, heard, epoch, levels) = (sink.mic.clone(), sink.heard.clone(), sink.epoch, sink.levels.clone());
            let tap = RcBlock::new(move |buffer: NonNull<AVAudioPCMBuffer>, _: NonNull<AVAudioTime>| {
                let buffer = buffer.as_ref();
                let frames = buffer.frameLength() as usize;
                let data = buffer.floatChannelData();
                if data.is_null() || frames == 0 {
                    return;
                }
                let channel = std::slice::from_raw_parts((*data).as_ptr(), frames);
                // A device can stay connected and deliver only digital zeros,
                // which no real microphone does; that is not hearing.
                if channel.iter().any(|v| *v != 0.0) {
                    heard.store(epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
                Levels::note(&levels.mic, channel);
                let mut out = Vec::with_capacity(frames);
                resampler.lock().unwrap().process(channel, &mut out);
                let _ = mic.send(out);
            });
            input.installTapOnBus_bufferSize_format_block(0, 1024, None, RcBlock::as_ptr(&tap));

            engine.connect_to_format(player, &mixer, Some(format));
            engine.connect_to_format(&mixer, &output, Some(&output_format));
            // What is actually playing, for the notch; the model's audio
            // arrives faster than it plays.
            let levels = sink.levels.clone();
            let played = RcBlock::new(move |buffer: NonNull<AVAudioPCMBuffer>, _: NonNull<AVAudioTime>| {
                let buffer = buffer.as_ref();
                let data = buffer.floatChannelData();
                if !data.is_null() {
                    Levels::note(&levels.out, std::slice::from_raw_parts((*data).as_ptr(), buffer.frameLength() as usize));
                }
            });
            mixer.installTapOnBus_bufferSize_format_block(0, 1024, None, RcBlock::as_ptr(&played));
            engine.prepare();
            engine.startAndReturnError().map_err(|e| anyhow!("audio engine: {}", e.localizedDescription()))?;
            player.play();
            Ok(())
        }
    }

    /// Stops the engine and releases the devices it holds.
    fn teardown(self) {
        unsafe {
            self.engine.inputNode().removeTapOnBus(0);
            self.engine.mainMixerNode().removeTapOnBus(0);
            self.engine.stop();
            let _ = self.engine.inputNode().setVoiceProcessingEnabled_error(false);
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
