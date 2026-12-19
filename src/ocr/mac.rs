//! Apple Vision.

use objc2::rc::Retained;
use objc2::{AnyThread, msg_send};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSArray, NSDictionary, NSError, NSRange, NSString, NSStringCompareOptions};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRectangleObservation, VNRequest,
    VNRequestTextRecognitionLevel,
};

use super::{Line, Ocr};
use crate::capture::{Region, Snapshot};

/// The line's recognized candidate, which can box any range of its text.
pub(super) type Detail = Retained<VNRecognizedText>;

/// Vision's normalized rects have a bottom-left origin.
fn to_region(r: CGRect) -> Region {
    Region {
        left: r.origin.x,
        top: 1.0 - (r.origin.y + r.size.height),
        right: r.origin.x + r.size.width,
        bottom: 1.0 - r.origin.y,
    }
}

impl Ocr {
    pub fn recognize(snapshot: &Snapshot) -> anyhow::Result<Self> {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setUsesLanguageCorrection(false);
        // SAFETY: the pointer is a live CGImageRef owned by the snapshot.
        let cg = unsafe { &*(snapshot.image.as_ptr() as *const objc2_core_graphics::CGImage) };
        let handler = unsafe {
            VNImageRequestHandler::initWithCGImage_options(VNImageRequestHandler::alloc(), cg, &NSDictionary::new())
        };
        let requests: Retained<NSArray<VNRequest>> = NSArray::from_retained_slice(&[Retained::into_super(
            Retained::into_super(request.clone()),
        )]);
        handler
            .performRequests_error(&requests)
            .map_err(|e| anyhow::anyhow!("text recognition: {}", e.localizedDescription()))?;
        let lines = request
            .results()
            .map(|results| {
                results
                    .iter()
                    .filter_map(|obs| {
                        let candidate = obs.topCandidates(1).firstObject()?;
                        let region = to_region(unsafe { obs.boundingBox() });
                        Some(Line { text: candidate.string().to_string(), region, detail: candidate })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self { lines })
    }
}

/// `boundingBoxForRange:error:` is not in the generated bindings.
pub(super) fn sub_region(line: &Line, query: &str) -> Option<Region> {
    let haystack = NSString::from_str(&line.text);
    let needle = NSString::from_str(query.trim());
    let range: NSRange = haystack.rangeOfString_options(&needle, NSStringCompareOptions::CaseInsensitiveSearch);
    if range.location >= isize::MAX as usize || range.length == 0 {
        return None;
    }
    let mut error: *mut NSError = std::ptr::null_mut();
    let observation: Option<Retained<VNRectangleObservation>> =
        unsafe { msg_send![&*line.detail, boundingBoxForRange: range, error: &mut error] };
    observation.map(|o| to_region(unsafe { o.boundingBox() }))
}
