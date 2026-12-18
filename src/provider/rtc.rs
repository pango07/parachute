//! GPT-Live over WebRTC, the way Skydive talks to its model: one peer
//! connection carrying the microphone as Opus, the screen as H.264 video
//! encoded by VideoToolbox, the voice's reply as Opus, and the session's
//! events on a data channel. Signaling is one HTTP request: the offer goes to
//! `/v1/live/sessions` and the answer comes back.
//!
//! Like Skydive, it uses LiveKit's libwebrtc with WARP: SPED (DTLS inside
//! the ICE handshake), SNAP (SCTP without its own handshake) and a data
//! channel negotiated in advance, so the session starts in fewer round trips.
//!
//! Like Skydive's reservation, a connection can also be prepared before it is
//! wanted (Instant Connect): the offer goes to `/v1/live/connections` and the
//! answer is kept, unapplied, until the user wants to talk; applying it starts
//! the session without another request.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use futures_util::StreamExt;
use libwebrtc::audio_source::native::NativeAudioSource;
use libwebrtc::audio_source::AudioSourceOptions;
use libwebrtc::audio_stream::native::NativeAudioStream;
use libwebrtc::data_channel::{DataChannel, DataChannelInit, DataChannelState};
use libwebrtc::media_stream_track::MediaStreamTrack;
use libwebrtc::native::yuv_helper;
use libwebrtc::peer_connection::{IceGatheringState, OfferOptions, PeerConnection, PeerConnectionState};
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::peer_connection_factory::{ContinualGatheringPolicy, PeerConnectionFactory, RtcConfiguration};
use libwebrtc::prelude::{AudioFrame, VideoBuffer, VideoResolution, VideoRotation};
use libwebrtc::rtp_parameters::{DegradationPreference, RtpEncodingParameters};
use libwebrtc::rtp_sender::VideoEncoderBackend;
use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};
use libwebrtc::session_description::{SdpType, SessionDescription};
use libwebrtc::video_frame::{I420Buffer, VideoFrame};
use libwebrtc::video_source::native::NativeVideoSource;
use libwebrtc::MediaType;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use super::live::{Incoming, Link, Outgoing};
use crate::capture::Screen;

/// Audio both ways is 24 kHz mono PCM at this boundary; libwebrtc resamples for Opus.
const RATE: u32 = 24_000;
const SAMPLES_PER_10MS: usize = RATE as usize / 100;
/// The data channel's id, agreed in the request instead of in-band.
const EVENTS_CHANNEL: i32 = 4;
const GATHER_TIMEOUT: Duration = Duration::from_secs(2);
/// An unchanged screen is sent again this often, so a lost or requested
/// keyframe never leaves the model looking at a stale picture.
const STILL_REPEAT: Duration = Duration::from_secs(1);
const MAX_VIDEO_BITRATE: u64 = 4_000_000;

/// An Instant Connect ticket is refreshed once it has less than this left.
const TICKET_MARGIN: Duration = Duration::from_secs(10 * 60);
const SESSIONS_URL: &str = "https://api.openai.com/v1/live/sessions";
const CONNECTIONS_URL: &str = "https://api.openai.com/v1/live/connections";

#[derive(Clone)]
pub struct Video {
    pub screen: Arc<Screen>,
    pub fps: u32,
}

/// The peer connection and what it owns. The streams hold it too, so
/// hanging up is explicit: see `Hangup`.
struct Call {
    pc: PeerConnection,
    _factory: PeerConnectionFactory,
    _channel: DataChannel,
}

/// Hangs up when the link holding it is dropped.
pub struct Hangup(Arc<Call>);

impl Drop for Hangup {
    fn drop(&mut self) {
        self.0.pc.close();
    }
}

/// A peer connection with its offer made, not yet answered.
struct Peer {
    pc: PeerConnection,
    factory: PeerConnectionFactory,
    channel: DataChannel,
    opened: Arc<Notify>,
    mic: NativeAudioSource,
    screen_source: NativeVideoSource,
    video: Video,
    incoming: mpsc::Receiver<anyhow::Result<Incoming>>,
    offer: String,
}

/// A session prepared ahead with Instant Connect.
pub struct Reservation {
    peer: Peer,
    id: String,
    expires_at: u64,
    answer: String,
}

/// Connects now: one request, then the session starts.
pub async fn connect(key: &str, session: Value, video: Video) -> anyhow::Result<Link> {
    let started = Instant::now();
    let peer = prepare(video).await?;
    let reply = post(key, SESSIONS_URL, &json!({"session": session, "transport": transport(&peer.offer)})).await?;
    tracing::info!(session = %reply["session"]["id"], ms = started.elapsed().as_millis() as u64, "GPT-Live answered over WebRTC");
    peer.start(answer_sdp(&reply)?).await
}

impl Reservation {
    /// Prepares a session to start later, with `session` as its settings.
    pub async fn make(key: &str, session: &Value, video: Video) -> anyhow::Result<Self> {
        let peer = prepare(video).await?;
        let reply = post(key, CONNECTIONS_URL, &json!({"session": session, "transport": transport(&peer.offer)})).await?;
        let mut reservation = Self { peer, id: String::new(), expires_at: 0, answer: String::new() };
        reservation.take_ticket(&reply)?;
        tracing::info!(ticket = %reservation.id, "GPT-Live connection reserved");
        Ok(reservation)
    }

    /// When the ticket wants refreshing.
    pub fn refresh_at(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_secs(self.expires_at) - TICKET_MARGIN
    }

    /// Extends the ticket, or takes the replacement the server issues instead.
    pub async fn refresh(&mut self, key: &str, session: &Value) -> anyhow::Result<()> {
        let url = format!("{CONNECTIONS_URL}/{}", self.id);
        let reply = post(key, &url, &json!({"session": session, "transport": transport(&self.peer.offer)})).await?;
        self.take_ticket(&reply)
    }

    fn take_ticket(&mut self, reply: &Value) -> anyhow::Result<()> {
        self.id = reply["id"].as_str().context("GPT-Live's ticket has no id")?.to_string();
        self.expires_at = reply["expires_at"].as_u64().context("GPT-Live's ticket has no expiry")?;
        self.answer = answer_sdp(reply)?;
        Ok(())
    }

    /// Starts the session: applying the answer activates the ticket.
    pub async fn start(self) -> anyhow::Result<Link> {
        let started = Instant::now();
        let link = self.peer.start(self.answer).await;
        tracing::info!(ms = started.elapsed().as_millis() as u64, "GPT-Live started from the reservation");
        link
    }
}

fn transport(offer: &str) -> Value {
    json!({"type": "webrtc", "sdp": offer, "dcid": EVENTS_CHANNEL})
}

fn answer_sdp(reply: &Value) -> anyhow::Result<String> {
    reply["transport"]["sdp"].as_str().map(str::to_string).context("GPT-Live's answer has no SDP")
}

async fn post(key: &str, url: &str, body: &Value) -> anyhow::Result<Value> {
    let response = reqwest::Client::new().post(url).bearer_auth(key).json(body).send().await.context("reach GPT-Live")?;
    let status = response.status();
    let reply: Value = response.json().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!("GPT-Live refused the session ({status}): {}", reply["error"]["message"].as_str().unwrap_or("no reason given"));
    }
    Ok(reply)
}

/// The peer connection with its microphone, screen and events channel, and
/// an offer with every candidate already in it.
async fn prepare(video: Video) -> anyhow::Result<Peer> {
    let factory = PeerConnectionFactory::with_options(false, true);
    let mut config = RtcConfiguration::default();
    config.enable_sctp_snap = true;
    config.continual_gathering_policy = ContinualGatheringPolicy::GatherOnce;
    let pc = factory.create_peer_connection(config).map_err(|e| anyhow!("create the peer connection: {e:?}"))?;

    let (incoming_tx, incoming) = mpsc::channel::<anyhow::Result<Incoming>>(512);

    let channel = pc
        .create_data_channel("oai-events", DataChannelInit { negotiated: true, id: EVENTS_CHANNEL, ordered: true, ..Default::default() })
        .map_err(|e| anyhow!("create the events channel: {e:?}"))?;
    let opened = Arc::new(Notify::new());
    {
        let (opened, channel_for_state) = (opened.clone(), channel.clone());
        channel.on_state_change(Some(Box::new(move |state| {
            tracing::debug!(?state, "events channel");
            if state == DataChannelState::Open || channel_for_state.state() == DataChannelState::Open {
                opened.notify_one();
            }
        })));
        let tx = incoming_tx.clone();
        channel.on_message(Some(Box::new(move |buffer| match serde_json::from_slice::<Value>(buffer.data) {
            Ok(event) => {
                let _ = tx.try_send(Ok(Incoming::Event(event)));
            }
            Err(e) => tracing::warn!(error = %e, "unreadable event from GPT-Live"),
        })));
    }

    // Echo is already cancelled by Voice Processing before audio gets here.
    let mic = NativeAudioSource::new(
        AudioSourceOptions { echo_cancellation: false, noise_suppression: false, auto_gain_control: false },
        RATE,
        1,
        0,
    );
    let mic_track = factory.create_audio_track("microphone", mic.clone());
    pc.add_track(MediaStreamTrack::Audio(mic_track), &["parachute"]).map_err(|e| anyhow!("add the microphone: {e:?}"))?;

    let (width, height) = video.screen.with_newer_pixels(0, |_, w, h, _, _| (w as u32, h as u32)).context("no screen frame yet")?;
    let screen_source = NativeVideoSource::new(VideoResolution { width, height }, true);
    let screen_track = factory.create_video_track("screen", screen_source.clone());
    let transceiver = pc
        .add_transceiver(
            MediaStreamTrack::Video(screen_track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["parachute".into()],
                send_encodings: vec![RtpEncodingParameters {
                    max_framerate: Some(video.fps as f64),
                    max_bitrate: Some(MAX_VIDEO_BITRATE),
                    ..Default::default()
                }],
            },
        )
        .map_err(|e| anyhow!("add the screen: {e:?}"))?;
    let h264: Vec<_> = factory
        .get_rtp_sender_capabilities(MediaType::Video)
        .codecs
        .into_iter()
        .filter(|c| c.mime_type.eq_ignore_ascii_case("video/H264"))
        .collect();
    anyhow::ensure!(!h264.is_empty(), "this libwebrtc cannot send H.264");
    transceiver.set_codec_preferences(h264).map_err(|e| anyhow!("prefer H.264: {e:?}"))?;
    let sender = transceiver.sender();
    sender.set_video_encoder_backend(VideoEncoderBackend::VideoToolbox);
    // Text must stay legible: drop frames rather than resolution.
    let mut parameters = sender.parameters();
    parameters.set_degradation_preference(DegradationPreference::MaintainResolution);
    if let Err(e) = sender.set_parameters(parameters) {
        tracing::warn!(error = ?e, "could not prefer resolution over frame rate");
    }

    {
        let tx = incoming_tx.clone();
        // libwebrtc calls back on its own threads, outside the runtime.
        let runtime = tokio::runtime::Handle::current();
        pc.on_track(Some(Box::new(move |event| {
            let MediaStreamTrack::Audio(track) = event.track else { return };
            let tx = tx.clone();
            runtime.spawn(async move {
                let mut stream = NativeAudioStream::new(track, RATE as i32, 1);
                while let Some(frame) = stream.next().await {
                    if tx.send(Ok(Incoming::Audio(frame.data.into_owned()))).await.is_err() {
                        break;
                    }
                }
            });
        })));
        let tx = incoming_tx.clone();
        pc.on_connection_state_change(Some(Box::new(move |state| {
            tracing::info!(?state, "GPT-Live connection");
            if matches!(state, PeerConnectionState::Failed | PeerConnectionState::Closed) {
                let _ = tx.try_send(Err(anyhow!("the GPT-Live connection {}", format!("{state:?}").to_lowercase())));
            }
        })));
    }

    let candidates = Arc::new(std::sync::Mutex::new(Vec::new()));
    let gathered = Arc::new(Notify::new());
    {
        let candidates = candidates.clone();
        pc.on_ice_candidate(Some(Box::new(move |c| candidates.lock().unwrap().push((c.sdp_mline_index(), c.candidate())))));
        let gathered = gathered.clone();
        pc.on_ice_gathering_state_change(Some(Box::new(move |state| {
            if state == IceGatheringState::Complete {
                gathered.notify_one();
            }
        })));
    }

    let offer = pc
        .create_offer(OfferOptions { offer_to_receive_audio: Some(true), offer_to_receive_video: Some(false), ..Default::default() })
        .await
        .map_err(|e| anyhow!("create the offer: {e:?}"))?;
    let offer_text = offer.to_string();
    pc.set_local_description(offer).await.map_err(|e| anyhow!("set the offer: {e:?}"))?;
    if pc.ice_gathering_state() != IceGatheringState::Complete
        && tokio::time::timeout(GATHER_TIMEOUT, gathered.notified()).await.is_err()
    {
        tracing::warn!("ICE still gathering; sending the candidates found so far");
    }
    let offer = with_candidates(&offer_text, &candidates.lock().unwrap());
    tracing::debug!(width, height, fps = video.fps, "WebRTC offer ready");
    Ok(Peer { pc, factory, channel, opened, mic, screen_source, video, incoming, offer })
}

impl Peer {
    /// Applies the answer and starts sending.
    async fn start(self, answer: String) -> anyhow::Result<Link> {
        let Self { pc, factory, channel, opened, mic, screen_source, video, incoming, .. } = self;
        let answer = SessionDescription::parse(&answer, SdpType::Answer).map_err(|e| anyhow!("unreadable answer: {e:?}"))?;
        pc.set_remote_description(answer).await.map_err(|e| anyhow!("set the answer: {e:?}"))?;
        let call = Arc::new(Call { pc, _factory: factory, _channel: channel.clone() });
        let (outgoing, outgoing_rx) = mpsc::unbounded_channel::<Outgoing>();
        tokio::spawn(send_outgoing(outgoing_rx, channel, opened, mic, call.clone()));
        tokio::spawn(send_screen(video, screen_source, call.clone()));
        Ok(Link { incoming, outgoing, _hangup: Some(Hangup(call)) })
    }
}

/// The offer with the gathered candidates written into their media sections,
/// so nothing needs to trickle.
fn with_candidates(sdp: &str, candidates: &[(i32, String)]) -> String {
    let mut out = String::new();
    let mut section: i32 = -1;
    let close = |out: &mut String, section: i32| {
        if section < 0 {
            return;
        }
        for (_, c) in candidates.iter().filter(|(m, _)| *m == section) {
            out.push_str(&format!("a={c}\r\n"));
        }
        out.push_str("a=end-of-candidates\r\n");
    };
    for line in sdp.lines() {
        if line.starts_with("m=") {
            close(&mut out, section);
            section += 1;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    close(&mut out, section);
    out
}

/// Events go on the data channel once it opens; microphone audio goes to the
/// track in the 10 ms frames libwebrtc takes directly.
async fn send_outgoing(
    mut outgoing: mpsc::UnboundedReceiver<Outgoing>,
    channel: DataChannel,
    opened: Arc<Notify>,
    mic: NativeAudioSource,
    _call: Arc<Call>,
) {
    let mut pending: Vec<i16> = Vec::new();
    let mut queued: Vec<Value> = Vec::new();
    loop {
        let open = channel.state() == DataChannelState::Open;
        if open {
            for event in queued.drain(..) {
                send_event(&channel, &event);
            }
        }
        let item = tokio::select! {
            item = outgoing.recv() => item,
            _ = opened.notified(), if !open => continue,
        };
        match item {
            None => return,
            Some(Outgoing::Event(event)) if open => send_event(&channel, &event),
            Some(Outgoing::Event(event)) => queued.push(event),
            Some(Outgoing::Audio(samples)) => {
                pending.extend_from_slice(&samples);
                let whole = pending.len() / SAMPLES_PER_10MS * SAMPLES_PER_10MS;
                for chunk in pending[..whole].chunks(SAMPLES_PER_10MS) {
                    let frame = AudioFrame {
                        data: Cow::Borrowed(chunk),
                        sample_rate: RATE,
                        num_channels: 1,
                        samples_per_channel: SAMPLES_PER_10MS as u32,
                    };
                    if let Err(e) = mic.capture_frame(&frame).await {
                        tracing::warn!(error = ?e, "microphone frame dropped");
                    }
                }
                pending.drain(..whole);
            }
        }
    }
}

fn send_event(channel: &DataChannel, event: &Value) {
    if let Err(e) = channel.send(event.to_string().as_bytes(), false) {
        tracing::warn!(error = ?e, kind = %event["type"], "could not send an event to GPT-Live");
    }
}

/// Feeds the screen to the video track: each new frame as it arrives, at most
/// `fps` a second, and the last one again while nothing changes. The agent's
/// pointer is drawn into the video, as the overlay that shows it on screen is
/// kept out of the capture: the model sees where it is pointing.
async fn send_screen(video: Video, source: NativeVideoSource, call: Arc<Call>) {
    let interval = Duration::from_secs_f64(1.0 / video.fps.max(1) as f64);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let g = video.screen.geometry;
    let mut last_version = 0;
    let mut last_pointer = None;
    let mut last_sent = Instant::now();
    loop {
        ticker.tick().await;
        if matches!(call.pc.connection_state(), PeerConnectionState::Closed | PeerConnectionState::Failed) {
            return;
        }
        let pointer = crate::overlay::agent_pointer();
        let changed = video.screen.version() > last_version || pointer != last_pointer;
        if !changed && last_sent.elapsed() < STILL_REPEAT {
            continue;
        }
        let frame = video.screen.with_newer_pixels(0, |bgra, w, h, stride, version| {
            let mut buffer = I420Buffer::new(w as u32, h as u32);
            let (sy, su, sv) = buffer.strides();
            let (y, u, v) = buffer.data_mut();
            // ScreenCaptureKit's BGRA is libyuv's little-endian ARGB.
            yuv_helper::argb_to_i420(bgra, stride as u32, y, sy, u, su, v, sv, w as i32, h as i32);
            if let Some((at, diameter)) = pointer {
                let scale = w as f64 / g.width;
                let center = ((at.x - g.x) * scale, (at.y - g.y) * scale);
                draw_pointer(&mut buffer, center, diameter / 2.0 * scale, scale);
            }
            (buffer, version)
        });
        let Some((buffer, version)) = frame else { continue };
        last_version = version;
        last_pointer = pointer;
        source.capture_frame(&VideoFrame { rotation: VideoRotation::VideoRotation0, timestamp_us: 0, frame_metadata: None, buffer });
        last_sent = Instant::now();
    }
}

/// The agent's pointer as the overlay draws it: a canopy-yellow ring around a
/// dark centre. `center` and `radius` are in pixels.
fn draw_pointer(buffer: &mut I420Buffer, center: (f64, f64), radius: f64, scale: f64) {
    // Canopy #ffc23d and the overlay's navy, in BT.601 limited range.
    const RING: (u8, u8, u8) = (182, 53, 165);
    const MIDDLE: (u8, u8, u8) = (37, 136, 127);
    let (width, height) = (buffer.width() as i64, buffer.height() as i64);
    let (sy, su, sv) = buffer.strides();
    let (sy, su, sv) = (sy as i64, su as i64, sv as i64);
    let (y, u, v) = buffer.data_mut();
    let ring = (3.0 * scale).max(2.0);
    let reach = radius + 1.0;
    let (cx, cy) = center;
    let (x0, x1) = (((cx - reach).floor() as i64).max(0), ((cx + reach).ceil() as i64).min(width - 1));
    let (y0, y1) = (((cy - reach).floor() as i64).max(0), ((cy + reach).ceil() as i64).min(height - 1));
    for py in y0..=y1 {
        for px in x0..=x1 {
            let d = (px as f64 + 0.5 - cx).hypot(py as f64 + 0.5 - cy);
            let color = if d > radius {
                continue;
            } else if d > radius - ring {
                RING
            } else if d < radius * 0.3 {
                MIDDLE
            } else {
                continue;
            };
            y[(py * sy + px) as usize] = color.0;
            if px % 2 == 0 && py % 2 == 0 {
                let chroma = (py / 2) * su + px / 2;
                u[chroma as usize] = color.1;
                v[((py / 2) * sv + px / 2) as usize] = color.2;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_is_drawn_where_it_is() {
        let mut buffer = I420Buffer::new(64, 64);
        let (y, ..) = buffer.data_mut();
        y.fill(16);
        draw_pointer(&mut buffer, (32.0, 32.0), 10.0, 1.0);
        let (sy, ..) = buffer.strides();
        let (y, ..) = buffer.data();
        let at = |x: usize, row: usize| y[row * sy as usize + x];
        assert_eq!(at(32, 23), 182, "the ring");
        assert_eq!(at(32, 32), 37, "the centre");
        assert_eq!(at(32, 28), 16, "clear between them");
        assert_eq!(at(5, 5), 16, "nothing far away");
        draw_pointer(&mut buffer, (-50.0, 900.0), 10.0, 1.0);
    }

    #[test]
    fn candidates_go_into_their_sections() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:1\r\n";
        let out = with_candidates(sdp, &[(0, "candidate:1 1 udp 1 10.0.0.2 5000 typ host".into())]);
        assert_eq!(
            out,
            "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=candidate:1 1 udp 1 10.0.0.2 5000 typ host\r\n\
             a=end-of-candidates\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:1\r\na=end-of-candidates\r\n"
        );
    }
}
