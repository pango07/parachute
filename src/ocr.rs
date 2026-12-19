//! On-device text recognition: Apple Vision on macOS, Windows.Media.Ocr on
//! Windows. Finds visible text and its exact box, including a word inside a
//! longer line.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win::*;

use crate::capture::Region;
use crate::text_match;

struct Line {
    text: String,
    region: Region,
    /// What the platform needs to box part of the line.
    detail: Detail,
}

/// Recognized text of one snapshot. On macOS it holds Vision objects, so it
/// stays on the thread that made it.
pub struct Ocr {
    lines: Vec<Line>,
}

pub struct TextMatch {
    pub region: Region,
    pub score: i32,
    pub text: String,
}

impl Ocr {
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
