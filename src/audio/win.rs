//! Microphone and speaker through WASAPI in shared mode, on the default
//! communications devices and in the Communications category, so the
//! endpoint's echo canceller, where it has one, takes the model's voice out of
//! the mic. Where it has none the mic is shut while the model speaks.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use tokio::sync::mpsc::UnboundedSender;
use windows::Media::Capture::MediaCategory;
use windows::Media::Effects::{AudioEffectType, AudioEffectsManager};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_FAILED};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMOPTIONS_NONE, AUDIO_EFFECT,
    AUDIO_EFFECT_STATE_ON, AudioCategory_Communications, AudioClientProperties, DEVINTERFACE_AUDIO_CAPTURE, EDataFlow,
    IAcousticEchoCancellationControl, IAudioCaptureClient, IAudioClient2, IAudioEffectsManager, IAudioRenderClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eCommunications, eRender,
};
use windows::Win32::Media::KernelStreaming::{AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION, KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ};
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForMultipleObjects};
use windows::core::{HSTRING, PCWSTR, w};

use super::pcm::{self, Layout, Sample};
use super::{Command, DUCKED_VOLUME, Levels, OUTPUT_RATE, Resampler, Speaker};

/// How often the audio thread looks for a dead stream or a new default device.
const WATCHDOG_INTERVAL: Duration = Duration::from_millis(500);
/// A capture stream that has delivered no packets this long has stalled.
const MIC_STALL: Duration = Duration::from_secs(2);
/// A device change can move the defaults several times within a second or
/// two; let it settle before opening again.
const SETTLE: Duration = Duration::from_millis(400);
/// How long to wait between attempts while no devices can be opened.
const RETRY: Duration = Duration::from_secs(1);
/// The render buffer, which is also the most a duck can lag.
const RENDER_BUFFER: Duration = Duration::from_millis(40);
const CAPTURE_BUFFER: Duration = Duration::from_millis(100);
/// In half duplex, how long the mic stays shut after our speech has played,
/// for the room's echo to die away.
const ECHO_TAIL: Duration = Duration::from_millis(300);

/// Opens the default communications microphone and speaker on a thread of
/// their own. Mic audio arrives on `mic` as mono PCM16 at `mic_rate`.
///
/// When a device goes away, stalls, or stops being the default, both streams
/// are reopened on whatever is default then.
pub fn start(mic_rate: u32, mic: UnboundedSender<Vec<i16>>) -> anyhow::Result<Speaker> {
    let (commands, rx) = mpsc::channel::<Command>();
    let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<()>>();
    let levels = Arc::new(Levels::default());
    let sink = Sink { mic_rate, mic, levels: levels.clone() };
    std::thread::Builder::new()
        .name("audio".into())
        .spawn(move || {
            let _com = match Com::init() {
                Ok(com) => com,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let _priority = Priority::raise();
            match Devices::open(&sink) {
                Ok(devices) => {
                    let _ = ready_tx.send(Ok(()));
                    run(devices, &sink, &rx);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .context("spawn audio thread")?;
    ready_rx.recv().context("audio thread exited")??;
    Ok(Speaker { commands, levels })
}

/// Pumps the streams until every `Speaker` is dropped, reopening them
/// whenever they fail.
fn run(devices: Devices, sink: &Sink, rx: &Receiver<Command>) {
    let mut gain = 1.0;
    let mut current = Some(devices);
    let mut failing = false;
    loop {
        match current.take() {
            Some(mut devices) => {
                match devices.pump(sink, rx, &mut gain) {
                    Ok(Pump::Quit) => return,
                    Ok(Pump::Reopen(why)) => tracing::warn!("{why}; reopening audio"),
                    Err(e) => tracing::warn!("audio stream failed, reopening it: {e:#}"),
                }
                drop(devices);
                std::thread::sleep(SETTLE);
            }
            None => {
                let deadline = Instant::now() + RETRY;
                loop {
                    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(command) => gain = gain_after(&command, gain),
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        }
        match Devices::open(sink) {
            Ok(devices) => {
                failing = false;
                current = Some(devices);
            }
            Err(e) if failing => tracing::debug!("audio still unavailable: {e:#}"),
            Err(e) => {
                tracing::warn!("could not reopen audio, retrying every {RETRY:?}: {e:#}");
                failing = true;
            }
        }
    }
}

/// The speech volume after `command`; a flush also undoes a duck, as on macOS.
fn gain_after(command: &Command, gain: f32) -> f32 {
    match command {
        Command::Play(_) => gain,
        Command::Flush | Command::Duck(false) => 1.0,
        Command::Duck(true) => DUCKED_VOLUME,
    }
}

/// Whether the mic is shut at `now` so the model does not hear itself.
fn mic_shut(echo: Echo, audible_until: Instant, now: Instant) -> bool {
    echo == Echo::HalfDuplex && now < audible_until + ECHO_TAIL
}

fn duration_of(frames: usize, rate: u32) -> Duration {
    Duration::from_secs_f64(frames as f64 / rate as f64)
}

/// Where captured audio goes, whichever devices capture it.
struct Sink {
    mic_rate: u32,
    mic: UnboundedSender<Vec<i16>>,
    levels: Arc<Levels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Echo {
    /// The system cancels our speech out of the mic.
    Cancelled,
    /// Nothing does, so the mic is shut while we speak.
    HalfDuplex,
}

enum Pump {
    Quit,
    Reopen(String),
}

struct Devices {
    enumerator: IMMDeviceEnumerator,
    mic: Mic,
    speaker: Render,
    echo: Echo,
}

impl Devices {
    fn open(sink: &Sink) -> anyhow::Result<Self> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.context("audio device enumerator")?;
        let speaker = Render::open(&enumerator).context("speaker")?;
        let mic = Mic::open(&enumerator, sink.mic_rate)
            .context("microphone (Settings → Privacy & security → Microphone must allow desktop apps)")?;
        let echo = echo_cancellation(&mic.endpoint, &speaker.endpoint);
        unsafe {
            mic.endpoint.client.Start().context("start the microphone")?;
            speaker.endpoint.client.Start().context("start the speaker")?;
        }
        tracing::info!(microphone = %mic.endpoint, speaker = %speaker.endpoint, ?echo, "audio devices");
        if echo == Echo::HalfDuplex {
            tracing::warn!(
                "no system echo cancellation on {}; the mic is muted while Parachute speaks (half duplex), so the user cannot interrupt by voice",
                mic.endpoint.name
            );
        }
        Ok(Self { enumerator, mic, speaker, echo })
    }

    /// Moves audio until the last `Speaker` is dropped or the streams need
    /// reopening.
    fn pump(&mut self, sink: &Sink, rx: &Receiver<Command>, gain: &mut f32) -> anyhow::Result<Pump> {
        let events = [self.mic.endpoint.event.0, self.speaker.endpoint.event.0];
        let mut checked = Instant::now();
        loop {
            loop {
                match rx.try_recv() {
                    Ok(command) => {
                        *gain = gain_after(&command, *gain);
                        match command {
                            Command::Play(samples) => self.speaker.queue(&samples),
                            Command::Flush => self.speaker.flush()?,
                            Command::Duck(_) => {}
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(Pump::Quit),
                }
            }
            // Either event, or neither within the interval: serve both
            // streams every time so neither can starve the other.
            if unsafe { WaitForMultipleObjects(&events, false, WATCHDOG_INTERVAL.as_millis() as u32) } == WAIT_FAILED {
                return Err(windows::core::Error::from_thread()).context("wait for audio");
            }
            self.speaker.write(*gain, &sink.levels).context("speaker")?;
            let shut = mic_shut(self.echo, self.speaker.audible_until, Instant::now());
            self.mic.read(sink, shut).context("microphone")?;
            if checked.elapsed() >= WATCHDOG_INTERVAL {
                checked = Instant::now();
                if let Some(why) = self.moved()? {
                    return Ok(Pump::Reopen(why));
                }
            }
        }
    }

    /// Why the streams need reopening, if they do.
    fn moved(&self) -> anyhow::Result<Option<String>> {
        if self.mic.delivered.elapsed() > MIC_STALL {
            return Ok(Some("the microphone stopped delivering audio".into()));
        }
        // Fails once the speaker has gone, which nothing else would notice
        // while there is nothing to play.
        unsafe { self.speaker.endpoint.client.GetCurrentPadding() }.context("speaker")?;
        for (endpoint, flow, what) in [(&self.mic.endpoint, eCapture, "microphone"), (&self.speaker.endpoint, eRender, "speaker")] {
            let default = unsafe { self.enumerator.GetDefaultAudioEndpoint(flow, eCommunications) }
                .with_context(|| format!("no default {what}"))?;
            if device_id(&default)? != endpoint.id {
                return Ok(Some(format!("the default {what} changed")));
            }
        }
        Ok(None)
    }
}

/// A shared-mode, event-driven stream on the default communications device
/// for one direction.
struct Endpoint {
    client: IAudioClient2,
    event: Event,
    layout: Layout,
    rate: u32,
    /// The size of the stream's buffer.
    frames: u32,
    id: String,
    name: String,
}

impl Endpoint {
    fn open(enumerator: &IMMDeviceEnumerator, flow: EDataFlow, buffer: Duration) -> anyhow::Result<Self> {
        unsafe {
            let device = enumerator.GetDefaultAudioEndpoint(flow, eCommunications).context("no default device")?;
            let id = device_id(&device)?;
            let name = friendly_name(&device);
            let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None).context("activate")?;
            let properties = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                bIsOffload: false.into(),
                eCategory: AudioCategory_Communications,
                Options: AUDCLNT_STREAMOPTIONS_NONE,
            };
            client.SetClientProperties(&properties).context("communications category")?;
            let mix = CoMem(client.GetMixFormat().context("mix format")?);
            let (layout, rate) = wave_format(mix.0)?;
            let hundred_ns = (buffer.as_nanos() / 100) as i64;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, hundred_ns, 0, mix.0, None)
                .with_context(|| format!("initialise {name}"))?;
            let event = Event::new()?;
            client.SetEventHandle(event.0)?;
            let frames = client.GetBufferSize()?;
            Ok(Self { client, event, layout, rate, frames, id, name })
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} ({} Hz, {} × {:?})", self.name, self.rate, self.layout.channels, self.layout.sample)
    }
}

/// The stream's services are declared before `endpoint` so they are released
/// before it stops the stream and closes its event.
struct Mic {
    client: IAudioCaptureClient,
    endpoint: Endpoint,
    resampler: Resampler,
    mono: Vec<f32>,
    /// When the stream last delivered a packet.
    delivered: Instant,
}

impl Mic {
    fn open(enumerator: &IMMDeviceEnumerator, mic_rate: u32) -> anyhow::Result<Self> {
        let endpoint = Endpoint::open(enumerator, eCapture, CAPTURE_BUFFER)?;
        let client = unsafe { endpoint.client.GetService::<IAudioCaptureClient>() }?;
        let resampler = Resampler::new(endpoint.rate as f64, mic_rate as f64);
        Ok(Self { endpoint, client, resampler, mono: Vec::new(), delivered: Instant::now() })
    }

    /// Sends every packet waiting, as silence while `shut`.
    fn read(&mut self, sink: &Sink, shut: bool) -> windows::core::Result<()> {
        let layout = self.endpoint.layout;
        while unsafe { self.client.GetNextPacketSize()? } > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            unsafe { self.client.GetBuffer(&mut data, &mut frames, &mut flags, None, None)? };
            self.mono.clear();
            if shut || data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                self.mono.resize(frames as usize, 0.0);
            } else {
                let bytes = unsafe { std::slice::from_raw_parts(data, frames as usize * layout.frame_bytes()) };
                pcm::downmix(bytes, layout, &mut self.mono);
            }
            unsafe { self.client.ReleaseBuffer(frames)? };
            if frames == 0 {
                break;
            }
            self.delivered = Instant::now();
            Levels::note(&sink.levels.mic, &self.mono);
            let mut out = Vec::with_capacity(self.mono.len() * sink.mic_rate as usize / self.endpoint.rate as usize + 1);
            self.resampler.process(&self.mono, &mut out);
            let _ = sink.mic.send(out);
        }
        Ok(())
    }
}

struct Render {
    client: IAudioRenderClient,
    endpoint: Endpoint,
    resampler: Resampler,
    /// Speech not yet handed to the device, at its rate.
    queue: VecDeque<i16>,
    scratch: Vec<f32>,
    /// When the speech handed to the device so far will have played.
    audible_until: Instant,
}

impl Render {
    fn open(enumerator: &IMMDeviceEnumerator) -> anyhow::Result<Self> {
        let endpoint = Endpoint::open(enumerator, eRender, RENDER_BUFFER)?;
        let client = unsafe { endpoint.client.GetService::<IAudioRenderClient>() }?;
        let resampler = Resampler::new(OUTPUT_RATE as f64, endpoint.rate as f64);
        Ok(Self { endpoint, client, resampler, queue: VecDeque::new(), scratch: Vec::new(), audible_until: Instant::now() })
    }

    fn queue(&mut self, samples: &[f32]) {
        let mut out = Vec::with_capacity(samples.len() * self.endpoint.rate as usize / OUTPUT_RATE as usize + 1);
        self.resampler.process(samples, &mut out);
        self.queue.extend(out);
    }

    /// Drops the queue and whatever the device has buffered but not played.
    fn flush(&mut self) -> windows::core::Result<()> {
        self.queue.clear();
        self.resampler = Resampler::new(OUTPUT_RATE as f64, self.endpoint.rate as f64);
        unsafe {
            self.endpoint.client.Stop()?;
            self.endpoint.client.Reset()?;
            self.endpoint.client.Start()?;
        }
        self.audible_until = self.audible_until.min(Instant::now());
        Ok(())
    }

    /// Hands the device as much of the queue as its buffer has room for.
    fn write(&mut self, gain: f32, levels: &Levels) -> windows::core::Result<()> {
        if self.queue.is_empty() {
            return Ok(());
        }
        let padding = unsafe { self.endpoint.client.GetCurrentPadding()? };
        let frames = (self.endpoint.frames.saturating_sub(padding) as usize).min(self.queue.len());
        if frames == 0 {
            return Ok(());
        }
        self.scratch.clear();
        self.scratch.extend(self.queue.drain(..frames).map(|s| s as f32 / 32768.0 * gain));
        let layout = self.endpoint.layout;
        unsafe {
            let buffer = self.client.GetBuffer(frames as u32)?;
            pcm::interleave(&self.scratch, layout, std::slice::from_raw_parts_mut(buffer, frames * layout.frame_bytes()));
            self.client.ReleaseBuffer(frames as u32, 0)?;
        }
        Levels::note(&levels.out, &self.scratch);
        self.audible_until = Instant::now() + duration_of(padding as usize + frames, self.endpoint.rate);
        Ok(())
    }
}

/// Whether the system cancels our speech out of the mic, pointing its
/// canceller at our speaker where Windows lets us choose.
fn echo_cancellation(mic: &Endpoint, speaker: &Endpoint) -> Echo {
    // Windows 11 22H2 and later: the interface exists only on a stream whose
    // echo canceller takes a reference endpoint.
    if let Ok(control) = unsafe { mic.client.GetService::<IAcousticEchoCancellationControl>() } {
        match unsafe { control.SetEchoCancellationRenderEndpoint(&HSTRING::from(&speaker.id)) } {
            Ok(()) => tracing::info!("echo cancellation on {} references {}", mic.name, speaker.name),
            Err(e) => tracing::warn!("echo cancellation keeps its default reference, not {}: {e}", speaker.name),
        }
        return Echo::Cancelled;
    }
    match stream_aec(&mic.client).unwrap_or_else(|| device_aec(&mic.id)) {
        Ok(true) => Echo::Cancelled,
        Ok(false) => Echo::HalfDuplex,
        Err(e) => {
            tracing::warn!("could not list the effects on {}: {e}", mic.name);
            Echo::HalfDuplex
        }
    }
}

/// Whether the capture stream's effects include echo cancellation, switching
/// it on if it is off and can be. `None` before Windows 11.
fn stream_aec(client: &IAudioClient2) -> Option<windows::core::Result<bool>> {
    let manager = unsafe { client.GetService::<IAudioEffectsManager>() }.ok()?;
    let listed = || unsafe {
        let (mut effects, mut count) = (std::ptr::null_mut::<AUDIO_EFFECT>(), 0u32);
        manager.GetAudioEffects(&mut effects, &mut count)?;
        let effects = CoMem(effects);
        let effects = if effects.0.is_null() { &[][..] } else { std::slice::from_raw_parts(effects.0, count as usize) };
        let Some(aec) = effects.iter().find(|e| e.id == AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION) else {
            return Ok(false);
        };
        if aec.state == AUDIO_EFFECT_STATE_ON {
            return Ok(true);
        }
        if !aec.canSetState.as_bool() {
            tracing::warn!("echo cancellation is switched off on this microphone and cannot be switched on");
            return Ok(false);
        }
        manager.SetAudioEffectState(aec.id, AUDIO_EFFECT_STATE_ON)?;
        tracing::info!("switched on the microphone's echo cancellation");
        Ok(true)
    };
    Some(listed())
}

/// Whether the device's communications effects include echo cancellation, as
/// Windows 10 reports them.
fn device_aec(id: &str) -> windows::core::Result<bool> {
    let interface = HSTRING::from(format!(r"\\?\SWD#MMDEVAPI#{id}#{{{DEVINTERFACE_AUDIO_CAPTURE:?}}}"));
    let manager = AudioEffectsManager::CreateAudioCaptureEffectsManager(&interface, MediaCategory::Communications)?;
    for effect in manager.GetAudioCaptureEffects()? {
        if effect.AudioEffectType()? == AudioEffectType::AcousticEchoCancellation {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The sample layout and rate of an endpoint's mix format.
unsafe fn wave_format(wave: *const WAVEFORMATEX) -> anyhow::Result<(Layout, u32)> {
    let format = unsafe { wave.read_unaligned() };
    let tag = format.wFormatTag as u32;
    let subformat =
        (tag == WAVE_FORMAT_EXTENSIBLE && format.cbSize >= 22).then(|| unsafe { wave.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() }.SubFormat);
    let float = tag == WAVE_FORMAT_IEEE_FLOAT || subformat == Some(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
    let integer = tag == WAVE_FORMAT_PCM || subformat == Some(KSDATAFORMAT_SUBTYPE_PCM);
    let (bits, channels, rate, align) = (format.wBitsPerSample, format.nChannels as usize, format.nSamplesPerSec, format.nBlockAlign as usize);
    let sample = if float || integer { Sample::from_wave(float, bits) } else { None };
    match sample.map(|sample| Layout { sample, channels }) {
        Some(layout) if channels > 0 && rate > 0 && layout.frame_bytes() == align => Ok((layout, rate)),
        _ => bail!("unsupported mix format: tag {tag:#x}, {bits}-bit, {channels} channels, {rate} Hz"),
    }
}

fn device_id(device: &IMMDevice) -> anyhow::Result<String> {
    unsafe {
        let id = device.GetId()?;
        let _free = CoMem(id.0);
        Ok(id.to_string()?)
    }
}

fn friendly_name(device: &IMMDevice) -> String {
    unsafe { device.OpenPropertyStore(STGM_READ).and_then(|store| store.GetValue(&PKEY_Device_FriendlyName)) }
        .map(|name| name.to_string())
        .unwrap_or_else(|_| "an unnamed device".into())
}

/// Memory the system allocated for us with `CoTaskMemAlloc`.
struct CoMem<T>(*mut T);

impl<T> Drop for CoMem<T> {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
    }
}

struct Event(HANDLE);

impl Event {
    fn new() -> windows::core::Result<Self> {
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map(Self)
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// COM for the life of the audio thread.
struct Com;

impl Com {
    fn init() -> anyhow::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().context("initialise COM on the audio thread")?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

/// Registers the thread with MMCSS, so that screen capture and OCR cannot
/// starve it into glitches.
struct Priority(Option<HANDLE>);

impl Priority {
    fn raise() -> Self {
        let mut task = 0;
        match unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) } {
            Ok(handle) => Self(Some(handle)),
            Err(e) => {
                tracing::warn!("audio thread runs at normal priority: {e}");
                Self(None)
            }
        }
    }
}

impl Drop for Priority {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ducks_and_restores_on_flush() {
        let ducked = gain_after(&Command::Duck(true), 1.0);
        assert_eq!(ducked, DUCKED_VOLUME);
        assert_eq!(gain_after(&Command::Play(vec![0.0]), ducked), ducked);
        assert_eq!(gain_after(&Command::Flush, ducked), 1.0);
        assert_eq!(gain_after(&Command::Duck(false), ducked), 1.0);
    }

    #[test]
    fn half_duplex_shuts_the_mic_until_the_echo_dies() {
        let now = Instant::now();
        let playing = now + Duration::from_millis(50);
        assert!(mic_shut(Echo::HalfDuplex, playing, now));
        assert!(mic_shut(Echo::HalfDuplex, now, now + ECHO_TAIL / 2));
        assert!(!mic_shut(Echo::HalfDuplex, now, now + ECHO_TAIL));
        assert!(!mic_shut(Echo::Cancelled, playing, now));
    }

    #[test]
    fn measures_buffered_frames() {
        assert_eq!(duration_of(480, 48_000), Duration::from_millis(10));
    }
}
