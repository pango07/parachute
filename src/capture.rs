//! A persistent ScreenCaptureKit stream of the primary display. ScreenCaptureKit
//! only delivers a frame when something changed, so `version` doubles as
//! change detection. Frames are JPEG-encoded only when actually sent.
//!
//! Each frame also says which parts of the screen changed. `activity` counts
//! only frames that changed the part being worked in, so a video playing in
//! another window does not look like the app is still responding.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow};
use core_graphics::display::CGDisplay;
use core_graphics::geometry::CGPoint;
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use screencapturekit::cv::CVPixelBufferLockFlags;
use screencapturekit::prelude::*;
use screencapturekit::screenshot_manager::SCScreenshotManager;

use crate::ax::Rect;

use crate::grid::GRID;

#[derive(Default)]
struct Latest {
    bgra: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    version: u64,
    /// Frames that visibly changed something inside `focus`.
    activity: u64,
    focus: Option<Region>,
    focus_hash: u64,
}

impl Latest {
    /// A fingerprint of the pixels inside `focus`, sampled sparsely: enough
    /// to tell whether anything there visibly changed.
    fn hash_focus(&self) -> u64 {
        let Some(f) = self.focus else { return 0 };
        let (w, h) = (self.width as f64, self.height as f64);
        let x0 = (f.left.max(0.0) * w) as usize;
        let x1 = ((f.right.min(1.0) * w) as usize).min(self.width);
        let y0 = (f.top.max(0.0) * h) as usize;
        let y1 = ((f.bottom.min(1.0) * h) as usize).min(self.height);
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for y in (y0..y1).step_by(2) {
            let row = &self.bgra[y * self.stride..];
            for x in (x0..x1).step_by(3) {
                let px = u32::from_le_bytes([row[x * 4], row[x * 4 + 1], row[x * 4 + 2], 0]);
                hash = (hash ^ px as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        hash
    }
}

struct Shared {
    latest: Mutex<Latest>,
    changed: Condvar,
}

struct Handler(Arc<Shared>);

impl SCStreamOutputTrait for Handler {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        if !matches!(kind, SCStreamOutputType::Screen) {
            return;
        }
        let Some(pixels) = sample.pixel_buffer() else { return };
        let Ok(guard) = pixels.lock(CVPixelBufferLockFlags::READ_ONLY) else { return };
        let Some(slice) = (unsafe { guard.as_slice() }) else { return };
        let (w, h) = (guard.width() as f64, guard.height() as f64);
        let dirty: Option<Vec<Region>> = sample.dirty_rects().map(|rects| {
            rects
                .iter()
                .map(|r| Region {
                    left: r.origin.x / w,
                    top: r.origin.y / h,
                    right: (r.origin.x + r.size.width) / w,
                    bottom: (r.origin.y + r.size.height) / h,
                })
                .collect()
        });
        let mut latest = self.0.latest.lock().unwrap();
        // Damage rectangles are coarse (a window behind the focused one can
        // report damage under it), so they only rule frames out; a pixel
        // fingerprint decides.
        let may_touch_focus = match (&latest.focus, &dirty) {
            (Some(focus), Some(dirty)) => dirty.iter().any(|d| d.intersects(focus)),
            _ => true,
        };
        latest.bgra.clear();
        latest.bgra.extend_from_slice(slice);
        latest.width = guard.width();
        latest.height = guard.height();
        latest.stride = guard.bytes_per_row();
        latest.version += 1;
        if latest.focus.is_none() {
            latest.activity += 1;
        } else if may_touch_focus {
            let hash = latest.hash_focus();
            if hash != latest.focus_hash {
                latest.focus_hash = hash;
                latest.activity += 1;
            }
        }
        drop(latest);
        self.0.changed.notify_all();
    }
}

pub struct Frame {
    pub jpeg: Vec<u8>,
    pub version: u64,
}

/// Where the captured display sits in global coordinates, in points.
#[derive(Clone, Copy)]
pub struct Geometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Geometry {
    pub fn to_global(self, nx: f64, ny: f64) -> CGPoint {
        let nx = nx.clamp(0.0, GRID);
        let ny = ny.clamp(0.0, GRID);
        CGPoint::new(self.x + nx / GRID * self.width, self.y + ny / GRID * self.height)
    }

    /// A global point on the 0..1000 grid, as the model reads positions.
    pub fn to_grid(self, p: CGPoint) -> (f64, f64) {
        (((p.x - self.x) / self.width * GRID).round(), ((p.y - self.y) / self.height * GRID).round())
    }

    pub fn rect(self, r: Region) -> Rect {
        Rect {
            x: self.x + r.left * self.width,
            y: self.y + r.top * self.height,
            width: r.width() * self.width,
            height: r.height() * self.height,
        }
    }

    pub fn contains(self, r: Rect) -> bool {
        r.x >= self.x - 1.0
            && r.y >= self.y - 1.0
            && r.x + r.width <= self.x + self.width + 1.0
            && r.y + r.height <= self.y + self.height + 1.0
    }
}

/// A part of the display in fractions of its size, top-left origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Region {
    pub fn width(&self) -> f64 {
        self.right - self.left
    }

    pub fn height(&self) -> f64 {
        self.bottom - self.top
    }

    pub fn intersects(&self, other: &Region) -> bool {
        self.left < other.right && other.left < self.right && self.top < other.bottom && other.top < self.bottom
    }
}

/// A full-resolution, cursor-free capture of the display, for locating
/// targets precisely. Separate from the stream, which is scaled down for the
/// realtime model.
pub struct Snapshot {
    pub image: screencapturekit::CGImage,
}

pub struct Screen {
    shared: Arc<Shared>,
    stream: SCStream,
    filter: SCContentFilter,
    pixels: (u32, u32),
    pub geometry: Geometry,
}

impl Screen {
    /// Streams the primary display scaled to `max_edge` pixels on its longer
    /// side, excluding this process's own windows (the overlay).
    pub fn start(max_edge: u32, fps: u32) -> anyhow::Result<Self> {
        let main_id = CGDisplay::main().id;
        let (content, own_app) = Self::shareable_content_with_self()?;
        let display = content
            .displays()
            .into_iter()
            .find(|d| d.display_id() == main_id)
            .context("primary display not shareable")?;
        let frame = display.frame();
        let geometry = Geometry {
            x: frame.origin.x,
            y: frame.origin.y,
            width: frame.size.width,
            height: frame.size.height,
        };

        let scale = max_edge as f64 / geometry.width.max(geometry.height);
        let even = |v: f64| ((v * scale) as u32) & !1;
        let filter = match &own_app {
            Some(app) => SCContentFilter::create()
                .with_display(&display)
                .with_excluding_applications(&[app], &[])
                .build()?,
            None => SCContentFilter::create().with_display(&display).with_excluding_windows(&[]).build()?,
        };
        let config = SCStreamConfiguration::new()
            .with_width(even(geometry.width))
            .with_height(even(geometry.height))
            .with_pixel_format(PixelFormat::BGRA)
            .with_shows_cursor(true)
            .with_queue_depth(3)
            .with_minimum_frame_interval(&CMTime::new(1, fps as i32));

        let shared = Arc::new(Shared { latest: Mutex::new(Latest::default()), changed: Condvar::new() });
        let mut stream = SCStream::new(&filter, &config)?;
        stream.add_output_handler(Handler(shared.clone()), SCStreamOutputType::Screen)?;
        stream.start_capture().map_err(|e| anyhow!("screen capture: {e} (grant Screen Recording)"))?;
        // The display mode's pixel size is the Retina backing size; `pixels_wide`
        // reports points on scaled displays.
        let mode = CGDisplay::main().display_mode().context("display mode")?;
        let pixels = (mode.pixel_width() as u32, mode.pixel_height() as u32);
        Ok(Self { shared, stream, filter, pixels, geometry })
    }

    pub fn snapshot(&self) -> anyhow::Result<Snapshot> {
        let config = SCStreamConfiguration::new()
            .with_width(self.pixels.0)
            .with_height(self.pixels.1)
            .with_pixel_format(PixelFormat::BGRA)
            .with_shows_cursor(false);
        let image = SCScreenshotManager::capture_image(&self.filter, &config).map_err(|e| anyhow!("snapshot: {e}"))?;
        Ok(Snapshot { image })
    }

    /// The overlay window must be registered with the window server before we
    /// can exclude it; retry briefly while AppKit finishes launching.
    fn shareable_content_with_self() -> anyhow::Result<(SCShareableContent, Option<SCRunningApplication>)> {
        let pid = std::process::id() as i32;
        for _ in 0..20 {
            let content = SCShareableContent::get()?;
            if let Some(app) = content.applications().into_iter().find(|a| a.process_id() == pid) {
                return Ok((content, Some(app)));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        tracing::warn!("overlay not found in shareable content; it may appear in frames");
        Ok((SCShareableContent::get()?, None))
    }

    /// Hands the latest frame's BGRA pixels, width, height, row stride and
    /// version to `f`, without copying them, if a frame newer than `after` exists.
    pub fn with_newer_pixels<R>(&self, after: u64, f: impl FnOnce(&[u8], usize, usize, usize, u64) -> R) -> Option<R> {
        let latest = self.shared.latest.lock().unwrap();
        (latest.version > after && !latest.bgra.is_empty())
            .then(|| f(&latest.bgra, latest.width, latest.height, latest.stride, latest.version))
    }

    pub fn version(&self) -> u64 {
        self.shared.latest.lock().unwrap().version
    }

    /// Blocks until a frame newer than `after` arrives, or `timeout` passes.
    pub fn wait_newer(&self, after: u64, timeout: Duration) {
        let latest = self.shared.latest.lock().unwrap();
        let _ = self.shared.changed.wait_timeout_while(latest, timeout, |l| l.version <= after);
    }

    /// Frames so far that changed the focused part of the screen.
    pub fn activity(&self) -> u64 {
        self.shared.latest.lock().unwrap().activity
    }

    /// Limits `activity` to changes inside `rect` (global points), or counts
    /// every change when `None`.
    pub fn focus_on(&self, rect: Option<Rect>) {
        let g = self.geometry;
        let region = rect.map(|r| Region {
            left: (r.x - g.x) / g.width,
            top: (r.y - g.y) / g.height,
            right: (r.x + r.width - g.x) / g.width,
            bottom: (r.y + r.height - g.y) / g.height,
        });
        let mut latest = self.shared.latest.lock().unwrap();
        latest.focus = region;
        latest.focus_hash = latest.hash_focus();
    }

    fn wait_activity(&self, after: u64, timeout: Duration) -> u64 {
        let latest = self.shared.latest.lock().unwrap();
        let (latest, _) = self.shared.changed.wait_timeout_while(latest, timeout, |l| l.activity <= after).unwrap();
        latest.activity
    }

    /// Waits for the focused part of the screen to react to an action and
    /// then stop changing: up to `react` for the first change (`after` is
    /// `activity()` from before the action), then until nothing changes for
    /// `quiet`, never longer than `cap` overall. False if it was still
    /// changing at the cap.
    pub fn wait_settled(&self, after: u64, react: Duration, quiet: Duration, cap: Duration) -> bool {
        let started = std::time::Instant::now();
        let mut seen = self.wait_activity(after, react);
        if seen <= after {
            return true;
        }
        while started.elapsed() < cap {
            let now = self.wait_activity(seen, quiet.min(cap.saturating_sub(started.elapsed())));
            if now == seen {
                return true;
            }
            seen = now;
        }
        false
    }

    pub fn encode(&self, quality: u8) -> Option<Frame> {
        let latest = self.shared.latest.lock().unwrap();
        if latest.width == 0 {
            return None;
        }
        let mut rgb = Vec::with_capacity(latest.width * latest.height * 3);
        for row in latest.bgra.chunks(latest.stride).take(latest.height) {
            for px in row[..latest.width * 4].as_chunks::<4>().0 {
                rgb.extend_from_slice(&[px[2], px[1], px[0]]);
            }
        }
        let (width, height, version) = (latest.width as u32, latest.height as u32, latest.version);
        drop(latest);
        let mut jpeg = Vec::with_capacity(rgb.len() / 8);
        JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode(&rgb, width, height, ExtendedColorType::Rgb8)
            .ok()?;
        Some(Frame { jpeg, version })
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.stream.stop_capture();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_grid_to_display_points() {
        let g = Geometry { x: 0.0, y: 0.0, width: 1512.0, height: 982.0 };
        let p = g.to_global(500.0, 1000.0);
        assert_eq!((p.x, p.y), (756.0, 982.0));
        let clamped = g.to_global(-5.0, 2000.0);
        assert_eq!((clamped.x, clamped.y), (0.0, 982.0));
    }

    /// A display to the left of and below the primary, as a secondary one can be.
    fn offset() -> Geometry {
        Geometry { x: -1920.0, y: 120.0, width: 1920.0, height: 1080.0 }
    }

    #[test]
    fn grid_corners_land_on_the_displays_corners_wherever_it_is() {
        let g = offset();
        let p = g.to_global(0.0, 0.0);
        assert_eq!((p.x, p.y), (-1920.0, 120.0));
        let p = g.to_global(1000.0, 1000.0);
        assert_eq!((p.x, p.y), (0.0, 1200.0));
        let p = g.to_global(250.0, 500.0);
        assert_eq!((p.x, p.y), (-1440.0, 660.0));
    }

    #[test]
    fn grid_positions_are_clamped_onto_the_display() {
        let g = offset();
        let p = g.to_global(-1.0, 1001.0);
        assert_eq!((p.x, p.y), (-1920.0, 1200.0));
    }

    #[test]
    fn to_grid_reverses_to_global_to_the_nearest_step() {
        let g = Geometry { x: 0.0, y: 0.0, width: 1512.0, height: 982.0 };
        for (x, y) in [(0.0, 0.0), (123.0, 877.0), (500.0, 500.0), (1000.0, 1000.0)] {
            assert_eq!(g.to_grid(g.to_global(x, y)), (x, y));
        }
        let g = offset();
        assert_eq!(g.to_grid(CGPoint::new(-960.0, 660.0)), (500.0, 500.0));
        assert_eq!(g.to_grid(CGPoint::new(-959.0, 660.4)), (501.0, 500.0));
    }

    #[test]
    fn to_grid_is_not_clamped_for_points_off_the_display() {
        // Callers check `contains` first; a point off the display reads as
        // off the grid rather than pinned to its edge.
        let g = Geometry { x: 0.0, y: 0.0, width: 1000.0, height: 1000.0 };
        assert_eq!(g.to_grid(CGPoint::new(-100.0, 1500.0)), (-100.0, 1500.0));
    }

    #[test]
    fn regions_map_to_global_rects_on_the_display() {
        let g = offset();
        let r = g.rect(Region { left: 0.5, top: 0.25, right: 0.75, bottom: 0.5 });
        assert_eq!(r, Rect { x: -960.0, y: 390.0, width: 480.0, height: 270.0 });
    }

    #[test]
    fn contains_allows_a_point_of_slack_and_no_more() {
        let g = Geometry { x: 0.0, y: 0.0, width: 1000.0, height: 800.0 };
        assert!(g.contains(Rect { x: 0.0, y: 0.0, width: 1000.0, height: 800.0 }));
        assert!(g.contains(Rect { x: -1.0, y: -1.0, width: 1002.0, height: 802.0 }));
        assert!(!g.contains(Rect { x: -1.5, y: 10.0, width: 10.0, height: 10.0 }));
        assert!(!g.contains(Rect { x: 995.0, y: 10.0, width: 10.0, height: 10.0 }));
        assert!(!g.contains(Rect { x: 10.0, y: 795.0, width: 10.0, height: 10.0 }));
        // A control on another display is not on this one.
        assert!(!g.contains(Rect { x: -500.0, y: 100.0, width: 40.0, height: 20.0 }));
        assert!(offset().contains(Rect { x: -500.0, y: 300.0, width: 40.0, height: 20.0 }));
    }

    #[test]
    fn regions_that_only_touch_do_not_intersect() {
        let a = Region { left: 0.0, top: 0.0, right: 0.5, bottom: 0.5 };
        assert!(a.intersects(&Region { left: 0.4, top: 0.4, right: 0.6, bottom: 0.6 }));
        assert!(!a.intersects(&Region { left: 0.5, top: 0.0, right: 1.0, bottom: 0.5 }));
        assert!(!a.intersects(&Region { left: 0.0, top: 0.5, right: 0.5, bottom: 1.0 }));
        assert!(a.intersects(&Region { left: 0.1, top: 0.1, right: 0.2, bottom: 0.2 }), "a region inside another");
        assert_eq!((a.width(), a.height()), (0.5, 0.5));
    }

    /// An 8x8 BGRA frame with `pad` spare bytes at the end of each row.
    fn frame(pad: usize, focus: Option<Region>) -> Latest {
        let stride = 8 * 4 + pad;
        Latest { bgra: vec![0; stride * 8], width: 8, height: 8, stride, focus, ..Latest::default() }
    }

    fn set(l: &mut Latest, x: usize, y: usize, channel: usize, v: u8) {
        let i = y * l.stride + x * 4 + channel;
        l.bgra[i] = v;
    }

    const TOP_LEFT: Region = Region { left: 0.0, top: 0.0, right: 0.5, bottom: 0.5 };

    #[test]
    fn without_a_focus_the_fingerprint_is_constant() {
        let mut l = frame(0, None);
        let before = l.hash_focus();
        set(&mut l, 0, 0, 0, 255);
        assert_eq!(l.hash_focus(), before);
        assert_eq!(before, 0);
    }

    #[test]
    fn a_change_inside_the_focus_changes_the_fingerprint() {
        let mut l = frame(0, Some(TOP_LEFT));
        let before = l.hash_focus();
        for channel in 0..3 {
            let mut changed = frame(0, Some(TOP_LEFT));
            set(&mut changed, 0, 0, channel, 200);
            assert_ne!(changed.hash_focus(), before, "channel {channel}");
        }
        set(&mut l, 3, 2, 1, 9);
        assert_ne!(l.hash_focus(), before);
    }

    #[test]
    fn changes_outside_the_focus_or_in_alpha_are_ignored() {
        let mut l = frame(16, Some(TOP_LEFT));
        let before = l.hash_focus();
        set(&mut l, 6, 6, 0, 255);
        set(&mut l, 6, 0, 2, 255);
        set(&mut l, 0, 6, 1, 255);
        set(&mut l, 0, 0, 3, 255);
        // Row padding past the visible width is not part of the picture.
        l.bgra[l.stride - 1] = 255;
        assert_eq!(l.hash_focus(), before);
    }

    #[test]
    fn a_focus_reaching_off_the_display_is_cut_to_it() {
        let wide = Region { left: -0.5, top: -0.5, right: 1.5, bottom: 1.5 };
        let mut l = frame(0, Some(wide));
        let before = l.hash_focus();
        set(&mut l, 6, 6, 0, 255);
        assert_ne!(l.hash_focus(), before);

        // Wholly off it, or before any frame has arrived: nothing to read.
        let off = Region { left: 1.2, top: 0.0, right: 1.8, bottom: 1.0 };
        let mut l = frame(0, Some(off));
        let before = l.hash_focus();
        set(&mut l, 7, 0, 0, 255);
        assert_eq!(l.hash_focus(), before);
        let no_frame_yet = Latest { focus: Some(TOP_LEFT), ..Latest::default() };
        assert_eq!(no_frame_yet.hash_focus(), before);
    }
}
