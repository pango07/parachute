//! On-device text recognition with Apple Vision. Finds visible text and its
//! exact box, including a word inside a longer line.

use objc2::rc::Retained;
use objc2::{AnyThread, msg_send};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSArray, NSDictionary, NSError, NSRange, NSString, NSStringCompareOptions};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRectangleObservation, VNRequest,
    VNRequestTextRecognitionLevel,
};

use crate::capture::Region;
use crate::text_match;

struct Line {
    text: String,
    region: Region,
    candidate: Retained<VNRecognizedText>,
}

/// Recognized text of one snapshot. Holds Vision objects, so it stays on the
/// thread that made it.
pub struct Ocr {
    lines: Vec<Line>,
}

pub struct TextMatch {
    pub region: Region,
    pub score: i32,
    pub text: String,
}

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
    pub fn recognize(image: &screencapturekit::CGImage) -> anyhow::Result<Self> {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setUsesLanguageCorrection(false);
        // SAFETY: the pointer is a live CGImageRef owned by `image`.
        let cg = unsafe { &*(image.as_ptr() as *const objc2_core_graphics::CGImage) };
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
                        Some(Line { text: candidate.string().to_string(), region, candidate })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self { lines })
    }

    /// Every occurrence of `query`, best first, boxed tightly around the
    /// matching words rather than the whole line.
    pub fn find(&self, query: &str) -> Vec<TextMatch> {
        let mut out: Vec<TextMatch> = self
            .lines
            .iter()
            .filter_map(|line| {
                let score = text_match::score(&line.text, query)?;
                let region = if score == 100 { line.region } else { sub_region(line, query).unwrap_or(line.region) };
                Some(TextMatch { region, score, text: line.text.clone() })
            })
            .collect();
        out.sort_by_key(|m| std::cmp::Reverse(m.score));
        out
    }
}

/// `boundingBoxForRange:error:` is not in the generated bindings.
fn sub_region(line: &Line, query: &str) -> Option<Region> {
    let haystack = NSString::from_str(&line.text);
    let needle = NSString::from_str(query.trim());
    let range: NSRange = haystack.rangeOfString_options(&needle, NSStringCompareOptions::CaseInsensitiveSearch);
    if range.location >= isize::MAX as usize || range.length == 0 {
        return None;
    }
    let mut error: *mut NSError = std::ptr::null_mut();
    let observation: Option<Retained<VNRectangleObservation>> =
        unsafe { msg_send![&*line.candidate, boundingBoxForRange: range, error: &mut error] };
    observation.map(|o| to_region(unsafe { o.boundingBox() }))
}
