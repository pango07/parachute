//! ScreenCaptureKit, which scales frames to the stream's size itself and
//! leaves this process's own windows (the overlay) out of them.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use core_graphics::display::CGDisplay;
use screencapturekit::cv::CVPixelBufferLockFlags;
use screencapturekit::prelude::*;
use screencapturekit::screenshot_manager::SCScreenshotManager;

use super::{Geometry, Region, Screen, Shared};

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
        self.0.publish(guard.width(), guard.height(), guard.bytes_per_row(), dirty.as_deref(), |bgra| bgra.extend_from_slice(slice));
    }
}

/// A full-resolution, cursor-free capture of the display, for locating
/// targets precisely. Separate from the stream, which is scaled down for the
/// realtime model.
pub struct Snapshot {
    pub(crate) image: screencapturekit::CGImage,
}

impl Snapshot {
    pub fn width(&self) -> usize {
        self.image.width()
    }

    pub fn height(&self) -> usize {
        self.image.height()
    }
}

pub(super) struct Backend {
    stream: SCStream,
    filter: SCContentFilter,
    pixels: (u32, u32),
}

impl Screen {
    /// Streams the primary display scaled to `max_edge` pixels on its longer
    /// side, excluding this process's own windows (the overlay).
    pub fn start(max_edge: u32, fps: u32) -> anyhow::Result<Self> {
        let main_id = CGDisplay::main().id;
        let (content, own_app) = shareable_content_with_self()?;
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

        let (width, height) = geometry.stream_size(max_edge);
        let filter = match &own_app {
            Some(app) => SCContentFilter::create()
                .with_display(&display)
                .with_excluding_applications(&[app], &[])
                .build()?,
            None => SCContentFilter::create().with_display(&display).with_excluding_windows(&[]).build()?,
        };
        let config = SCStreamConfiguration::new()
            .with_width(width)
            .with_height(height)
            .with_pixel_format(PixelFormat::BGRA)
            .with_shows_cursor(true)
            .with_queue_depth(3)
            .with_minimum_frame_interval(&CMTime::new(1, fps as i32));

        let shared = Shared::new();
        let mut stream = SCStream::new(&filter, &config)?;
        stream.add_output_handler(Handler(shared.clone()), SCStreamOutputType::Screen)?;
        stream.start_capture().map_err(|e| anyhow!("screen capture: {e} (grant Screen Recording)"))?;
        // The display mode's pixel size is the Retina backing size; `pixels_wide`
        // reports points on scaled displays.
        let mode = CGDisplay::main().display_mode().context("display mode")?;
        let pixels = (mode.pixel_width() as u32, mode.pixel_height() as u32);
        Ok(Self { shared, backend: Backend { stream, filter, pixels }, geometry })
    }

    pub fn snapshot(&self) -> anyhow::Result<Snapshot> {
        let config = SCStreamConfiguration::new()
            .with_width(self.backend.pixels.0)
            .with_height(self.backend.pixels.1)
            .with_pixel_format(PixelFormat::BGRA)
            .with_shows_cursor(false);
        let image =
            SCScreenshotManager::capture_image(&self.backend.filter, &config).map_err(|e| anyhow!("snapshot: {e}"))?;
        Ok(Snapshot { image })
    }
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

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.stream.stop_capture();
    }
}
