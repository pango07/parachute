//! Windows.Graphics.Capture of the primary monitor through a Direct3D 11
//! device. Frames arrive at native resolution; a worker thread copies the
//! newest to a CPU staging texture and scales it to the stream's size, at
//! most `fps` times a second.
//!
//! Parachute's own windows (the overlay, the panel) stay out of frames
//! because whoever creates each one calls
//! `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` on it. Capture
//! does nothing for that itself.

use std::borrow::Cow;
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind,
    GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{E_POINTER, HMODULE, POINT, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface};

use super::{Geometry, Screen, Shared};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// One frame waiting for the worker, one being read, one free to arrive into.
const STREAM_BUFFERS: i32 = 3;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);

/// Puts every thread that has not joined an apartment into the process's
/// multithreaded one, so WinRT can be called from any of them.
pub(crate) fn ensure_winrt() -> anyhow::Result<()> {
    static MTA: OnceLock<Result<(), String>> = OnceLock::new();
    MTA.get_or_init(|| windows::core::init_mta().map_err(|e| e.to_string())).clone().map_err(|e| anyhow!("WinRT: {e}"))
}

/// A full-resolution, cursor-free capture of the display, for locating
/// targets precisely. Separate from the stream, which is scaled down for the
/// realtime model. Tightly packed BGRA.
pub struct Snapshot {
    bgra: Vec<u8>,
    width: usize,
    height: usize,
}

impl Snapshot {
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Tightly packed BGRA no larger than `max_edge` on either side, with
    /// its size: the pixels themselves when they already fit.
    pub(crate) fn fit(&self, max_edge: usize) -> (Cow<'_, [u8]>, usize, usize) {
        let (w, h) = fit_within(self.width, self.height, max_edge);
        if (w, h) == (self.width, self.height) {
            return (Cow::Borrowed(&self.bgra), w, h);
        }
        let mut out = Vec::new();
        resample(&self.bgra, self.width * 4, self.width, self.height, w, h, &mut out);
        (Cow::Owned(out), w, h)
    }
}

pub(super) struct Backend {
    gpu: Arc<Gpu>,
    mailbox: Arc<Mailbox<Direct3D11CaptureFrame>>,
    worker: Option<JoinHandle<()>>,
    _capture: Capture,
}

impl Screen {
    /// Streams the primary monitor, cursor included, scaled to `max_edge`
    /// pixels on its longer side and at most `fps` frames a second.
    pub fn start(max_edge: u32, fps: u32) -> anyhow::Result<Self> {
        ensure_winrt()?;
        let geometry = primary_geometry()?;
        let gpu = Arc::new(Gpu::new()?);
        let shared = Shared::new();
        let mailbox = Arc::new(Mailbox::default());
        let interval = Duration::from_secs(1) / fps.max(1);
        let capture = {
            let mailbox = mailbox.clone();
            Capture::start(&gpu, STREAM_BUFFERS, true, Some(interval), move |frame| {
                if let Some(old) = mailbox.put(frame) {
                    let _ = old.Close();
                }
            })?
        };
        if (capture.size.Width as f64, capture.size.Height as f64) != (geometry.width, geometry.height) {
            tracing::warn!(
                "the primary monitor is {}x{} but captures at {}x{}; is the process per-monitor DPI aware?",
                geometry.width,
                geometry.height,
                capture.size.Width,
                capture.size.Height
            );
        }
        let (width, height) = geometry.stream_size(max_edge);
        let worker = {
            let (gpu, mailbox, shared, pool) = (gpu.clone(), mailbox.clone(), shared.clone(), capture.pool.clone());
            let target = (width as usize, height as usize);
            let size = capture.size;
            std::thread::Builder::new()
                .name("screen-capture".into())
                .spawn(move || stream(&gpu, &pool, size, &mailbox, &shared, target, interval))
                .context("screen capture thread")?
        };
        Ok(Self { shared, backend: Backend { gpu, mailbox, worker: Some(worker), _capture: capture }, geometry })
    }

    pub fn snapshot(&self) -> anyhow::Result<Snapshot> {
        ensure_winrt()?;
        let (tx, rx) = mpsc::sync_channel(1);
        let capture = Capture::start(&self.backend.gpu, 1, false, None, move |frame| {
            let _ = tx.try_send(frame);
        })?;
        let frame = rx.recv_timeout(SNAPSHOT_TIMEOUT).map_err(|_| anyhow!("snapshot: no frame within {SNAPSHOT_TIMEOUT:?}"))?;
        let snapshot = self.backend.gpu.read(&frame, &mut None, |src, pitch, width, height| {
            let mut bgra = Vec::new();
            resample(src, pitch, width, height, width, height, &mut bgra);
            Snapshot { bgra, width, height }
        });
        let _ = frame.Close();
        drop(capture);
        snapshot.context("snapshot")
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if let Some(frame) = self.mailbox.stop() {
            let _ = frame.Close();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Turns the newest captured frame into the stream's next one, at most once
/// per `interval`, until the mailbox stops.
fn stream(
    gpu: &Gpu,
    pool: &Direct3D11CaptureFramePool,
    mut pool_size: SizeInt32,
    mailbox: &Mailbox<Direct3D11CaptureFrame>,
    shared: &Shared,
    (width, height): (usize, usize),
    interval: Duration,
) {
    let mut staging = None;
    let mut last: Option<Instant> = None;
    let mut failing = false;
    while let Some(frame) = mailbox.take(last.map(|t| t + interval)) {
        last = Some(Instant::now());
        let result = gpu.read(&frame, &mut staging, |src, pitch, w, h| {
            shared.publish(width, height, width * 4, None, |out| resample(src, pitch, w, h, width, height, out))
        });
        // A resolution change leaves frames the old size until the pool is remade.
        let content = frame.ContentSize().unwrap_or(pool_size);
        let _ = frame.Close();
        if content != pool_size {
            match gpu.winrt().and_then(|device| pool.Recreate(&device, FORMAT, STREAM_BUFFERS, content)) {
                Ok(()) => pool_size = content,
                Err(e) => tracing::warn!("screen capture: cannot resize to {}x{}: {e}", content.Width, content.Height),
            }
        }
        match result {
            Ok(()) => failing = false,
            Err(e) if !failing => {
                failing = true;
                tracing::warn!("screen capture frame: {e:#}");
            }
            Err(_) => {}
        }
    }
}

/// Holds the newest of a stream of items for one consumer, which may ask to
/// wait until a given time before taking it.
struct Mailbox<T> {
    pending: Mutex<Pending<T>>,
    arrived: Condvar,
}

struct Pending<T> {
    item: Option<T>,
    stopped: bool,
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self { pending: Mutex::new(Pending { item: None, stopped: false }), arrived: Condvar::new() }
    }
}

impl<T> Mailbox<T> {
    /// Leaves `item` for the consumer, handing back the one it replaces.
    fn put(&self, item: T) -> Option<T> {
        let old = self.pending.lock().unwrap().item.replace(item);
        self.arrived.notify_all();
        old
    }

    /// The newest item once one is there and `not_before` has passed; `None`
    /// once stopped.
    fn take(&self, not_before: Option<Instant>) -> Option<T> {
        let mut pending = self.arrived.wait_while(self.pending.lock().unwrap(), |p| p.item.is_none() && !p.stopped).unwrap();
        if let Some(wait) = not_before.map(|t| t.saturating_duration_since(Instant::now())) {
            pending = self.arrived.wait_timeout_while(pending, wait, |p| !p.stopped).unwrap().0;
        }
        if pending.stopped { None } else { pending.item.take() }
    }

    /// Wakes the consumer for good, handing back any item it never took.
    fn stop(&self) -> Option<T> {
        let mut pending = self.pending.lock().unwrap();
        pending.stopped = true;
        let left = pending.item.take();
        drop(pending);
        self.arrived.notify_all();
        left
    }
}

/// A running capture session of the primary monitor; ends when dropped.
struct Capture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
    size: SizeInt32,
}

impl Capture {
    /// Captures into a pool of `buffers` frames, handing each new one to
    /// `on_frame` on a system thread. `min_interval` asks the system not to
    /// produce frames faster, where it can.
    fn start(
        gpu: &Gpu,
        buffers: i32,
        cursor: bool,
        min_interval: Option<Duration>,
        on_frame: impl Fn(Direct3D11CaptureFrame) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            bail!("screen capture is not supported on this system (it needs Windows 10 version 1903 or later)");
        }
        let item = primary_item()?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&gpu.winrt()?, FORMAT, buffers, size)?;
        let handler = TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
            if let Some(pool) = pool.as_ref() {
                while let Ok(frame) = pool.TryGetNextFrame() {
                    on_frame(frame);
                }
            }
            Ok(())
        });
        let token = pool.FrameArrived(&handler)?;
        let session = pool.CreateCaptureSession(&item).context("screen capture session")?;
        let capture = Self { pool, session, token, size };
        if let Err(e) = capture.session.SetIsCursorCaptureEnabled(cursor) {
            tracing::warn!("screen capture cannot {} the cursor: {e}", if cursor { "show" } else { "hide" });
        }
        allow_borderless();
        if let Err(e) = capture.session.SetIsBorderRequired(false) {
            tracing::debug!("screen capture keeps its border: {e}");
        }
        if let Some(interval) = min_interval
            && let Ok(interval) = TimeSpan::try_from(interval)
            && let Err(e) = capture.session.SetMinUpdateInterval(interval)
        {
            tracing::debug!("screen capture has no minimum update interval: {e}");
        }
        capture.session.StartCapture().context("screen capture")?;
        Ok(capture)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Asks, once, for capture without the yellow border. Unpackaged apps are
/// allowed without a prompt; Windows 10 has no such request and keeps it.
fn allow_borderless() {
    static ASKED: OnceLock<()> = OnceLock::new();
    ASKED.get_or_init(|| {
        if let Err(e) = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless).and_then(|op| op.join()) {
            tracing::debug!("borderless capture unavailable: {e}");
        }
    });
}

/// The primary monitor always has its top-left corner at the origin.
fn primary_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

fn primary_item() -> anyhow::Result<GraphicsCaptureItem> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    unsafe { interop.CreateForMonitor(primary_monitor()) }.context("capture item for the primary monitor")
}

fn primary_geometry() -> anyhow::Result<Geometry> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(primary_monitor(), &mut info) }.as_bool() {
        bail!("primary monitor: {}", windows::core::Error::from_thread());
    }
    Ok(geometry_of(info.rcMonitor))
}

fn geometry_of(r: RECT) -> Geometry {
    Geometry { x: r.left as f64, y: r.top as f64, width: (r.right - r.left) as f64, height: (r.bottom - r.top) as f64 }
}

struct Gpu {
    device: ID3D11Device,
    /// The immediate context is not thread-safe; the stream's worker and
    /// snapshots share it.
    context: Mutex<ID3D11DeviceContext>,
}

impl Gpu {
    fn new() -> anyhow::Result<Self> {
        let (device, context) = create_device(D3D_DRIVER_TYPE_HARDWARE)
            .or_else(|e| {
                tracing::warn!("no hardware Direct3D 11 device ({e}); capturing through WARP");
                create_device(D3D_DRIVER_TYPE_WARP)
            })
            .context("Direct3D 11 device")?;
        Ok(Self { device, context: Mutex::new(context) })
    }

    /// The device as frame pools take it. Made when needed, as it cannot
    /// cross threads.
    fn winrt(&self) -> windows::core::Result<IDirect3DDevice> {
        let dxgi: IDXGIDevice = self.device.cast()?;
        unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?.cast()
    }

    /// Copies `frame` to the CPU through `staging`, which is kept between
    /// calls and remade when the size changes, and hands `read` its BGRA
    /// rows, row pitch in bytes, width and height.
    fn read<R>(
        &self,
        frame: &Direct3D11CaptureFrame,
        staging: &mut Option<ID3D11Texture2D>,
        read: impl FnOnce(&[u8], usize, usize, usize) -> R,
    ) -> anyhow::Result<R> {
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface() }?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let content = frame.ContentSize()?;
        let width = (content.Width.max(0) as u32).min(desc.Width) as usize;
        let height = (content.Height.max(0) as u32).min(desc.Height) as usize;
        if width == 0 || height == 0 {
            bail!("empty frame");
        }
        let fits = staging.as_ref().is_some_and(|s| {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { s.GetDesc(&mut d) };
            (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format)
        });
        if !fits {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                MipLevels: 1,
                ArraySize: 1,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            *staging = None;
            unsafe { self.device.CreateTexture2D(&staging_desc, None, Some(&raw mut *staging)) }.context("staging texture")?;
        }
        let staging = staging.as_ref().context("staging texture")?;
        let context = self.context.lock().unwrap();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            context.CopyResource(staging, &texture);
            context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .context("map staging texture")?;
        let pitch = mapped.RowPitch as usize;
        let out = (!mapped.pData.is_null() && pitch >= width * 4).then(|| {
            // SAFETY: a mapped 2D subresource holds `RowPitch` bytes for each of its rows until unmapped.
            read(unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, pitch * height) }, pitch, width, height)
        });
        unsafe { context.Unmap(staging, 0) };
        out.context("staging texture mapped without its pixels")
    }
}

fn create_device(kind: D3D_DRIVER_TYPE) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }?;
    device.zip(context).ok_or_else(|| windows::core::Error::from_hresult(E_POINTER))
}

/// The largest size with the same shape as `width`×`height` that is no more
/// than `max_edge` on either side.
fn fit_within(width: usize, height: usize, max_edge: usize) -> (usize, usize) {
    if width <= max_edge && height <= max_edge {
        return (width, height);
    }
    let scale = max_edge as f64 / width.max(height) as f64;
    let side = |v: usize| ((v as f64 * scale) as usize).clamp(1, max_edge);
    (side(width), side(height))
}

/// Box-filters a `sw`×`sh` BGRA image whose rows are `pitch` bytes apart
/// into a tightly packed `dw`×`dh` one appended to `out`. Each pixel is the
/// average of the source pixels it covers, at least one.
fn resample(src: &[u8], pitch: usize, sw: usize, sh: usize, dw: usize, dh: usize, out: &mut Vec<u8>) {
    out.reserve(dw * dh * 4);
    if (sw, sh) == (dw, dh) {
        for row in src.chunks(pitch).take(sh) {
            out.extend_from_slice(&row[..sw * 4]);
        }
        return;
    }
    let spans = |s: usize, d: usize| -> Vec<(usize, usize)> {
        (0..d)
            .map(|i| {
                let start = i * s / d;
                (start, ((i + 1) * s / d).max(start + 1))
            })
            .collect()
    };
    let (columns, rows) = (spans(sw, dw), spans(sh, dh));
    for &(y0, y1) in &rows {
        for &(x0, x1) in &columns {
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                for px in src[y * pitch + x0 * 4..y * pitch + x1 * 4].as_chunks::<4>().0 {
                    for (s, &v) in sum.iter_mut().zip(px) {
                        *s += v as u32;
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            out.extend(sum.map(|s| ((s + n / 2) / n) as u8));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_size_copies_rows_without_their_padding() {
        let src = [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0];
        let mut out = Vec::new();
        resample(&src, 10, 2, 2, 2, 2, &mut out);
        assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    }

    #[test]
    fn shrinking_averages_the_pixels_each_one_covers() {
        // 4x2 with a pitch of 20 bytes, halved to 2x1.
        let mut src = vec![0u8; 40];
        for (x, y, v) in [(0, 0, 10), (1, 0, 20), (0, 1, 30), (1, 1, 40), (2, 0, 200), (3, 0, 200), (2, 1, 200), (3, 1, 201)] {
            src[y * 20 + x * 4..y * 20 + x * 4 + 4].copy_from_slice(&[v, v, v, 255]);
        }
        let mut out = Vec::new();
        resample(&src, 20, 4, 2, 2, 1, &mut out);
        assert_eq!(out, [25, 25, 25, 255, 200, 200, 200, 255]);
    }

    #[test]
    fn uneven_shrinking_covers_every_source_pixel_once() {
        let (sw, sh, dw, dh) = (7, 5, 3, 2);
        let src = vec![100u8; sw * sh * 4];
        let mut out = Vec::new();
        resample(&src, sw * 4, sw, sh, dw, dh, &mut out);
        assert_eq!(out.len(), dw * dh * 4);
        assert!(out.iter().all(|&v| v == 100));
    }

    #[test]
    fn growing_repeats_pixels() {
        let src = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut out = Vec::new();
        resample(&src, 8, 2, 1, 4, 1, &mut out);
        assert_eq!(out, [1, 2, 3, 4, 1, 2, 3, 4, 5, 6, 7, 8, 5, 6, 7, 8]);
    }

    #[test]
    fn fitting_keeps_the_shape_and_leaves_small_images_alone() {
        assert_eq!(fit_within(3840, 2160, 10_000), (3840, 2160));
        assert_eq!(fit_within(5120, 1440, 2600), (2600, 731));
        assert_eq!(fit_within(1440, 5120, 2600), (731, 2600));
        assert_eq!(fit_within(10_000, 1, 100), (100, 1));
    }

    #[test]
    fn monitor_rects_become_geometry() {
        let g = geometry_of(RECT { left: -1920, top: 120, right: 0, bottom: 1200 });
        assert_eq!((g.x, g.y, g.width, g.height), (-1920.0, 120.0, 1920.0, 1080.0));
    }

    #[test]
    fn the_mailbox_keeps_only_the_newest_item() {
        let mailbox = Mailbox::default();
        assert_eq!(mailbox.put(1), None);
        assert_eq!(mailbox.put(2), Some(1));
        assert_eq!(mailbox.take(None), Some(2));
        mailbox.put(3);
        assert_eq!(mailbox.stop(), Some(3));
        assert_eq!(mailbox.take(None), None, "stopped");
    }

    #[test]
    fn the_mailbox_waits_out_the_interval_and_then_hands_over_the_newest() {
        let mailbox = Arc::new(Mailbox::default());
        mailbox.put(1);
        let started = Instant::now();
        let later = {
            let mailbox = mailbox.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                mailbox.put(2)
            })
        };
        assert_eq!(mailbox.take(Some(started + Duration::from_millis(80))), Some(2));
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert_eq!(later.join().unwrap(), Some(1));
    }

    #[test]
    fn stopping_wakes_a_waiting_consumer() {
        let mailbox = Arc::new(Mailbox::<u8>::default());
        let consumer = {
            let mailbox = mailbox.clone();
            std::thread::spawn(move || mailbox.take(None))
        };
        std::thread::sleep(Duration::from_millis(20));
        mailbox.stop();
        assert_eq!(consumer.join().unwrap(), None);
    }
}
