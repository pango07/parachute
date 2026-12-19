//! Windows.Media.Ocr in the languages of the user's profile. It boxes whole
//! words, so a match inside a line is boxed by the words it touches.

use anyhow::{Context, anyhow};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrLine};
use windows::Storage::Streams::DataWriter;

use super::{Line, Ocr};
use crate::capture::{Region, Snapshot, ensure_winrt};

/// Each word's place in the line's text, in characters, and its box.
pub(super) type Detail = Vec<Word>;

pub(super) struct Word {
    start: usize,
    end: usize,
    region: Region,
}

impl Ocr {
    pub fn recognize(snapshot: &Snapshot) -> anyhow::Result<Self> {
        ensure_winrt()?;
        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
            anyhow!("text recognition: none of the user's languages has Windows OCR; add one under Settings > Time & language > Language")
        })?;
        let (bgra, width, height) = snapshot.fit(OcrEngine::MaxImageDimension()? as usize);
        let writer = DataWriter::new()?;
        writer.WriteBytes(&bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&writer.DetachBuffer()?, BitmapPixelFormat::Bgra8, width as i32, height as i32)?;
        let result = engine.RecognizeAsync(&bitmap)?.join().context("text recognition")?;
        let mut lines = Vec::new();
        for line in result.Lines()? {
            match read_line(&line, width as f64, height as f64) {
                Ok(Some(line)) => lines.push(line),
                Ok(None) => {}
                Err(e) => tracing::warn!("text recognition skipped a line: {e}"),
            }
        }
        Ok(Self { lines })
    }
}

/// A line boxed around its words, which are boxed in pixels of the
/// `width`×`height` image; `None` if it has no words.
fn read_line(line: &OcrLine, width: f64, height: f64) -> windows::core::Result<Option<Line>> {
    let text = line.Text()?.to_string_lossy();
    let mut words = Vec::new();
    let mut regions = Vec::new();
    for word in line.Words()? {
        let r = word.BoundingRect()?;
        words.push(word.Text()?.to_string_lossy());
        regions.push(Region {
            left: r.X as f64 / width,
            top: r.Y as f64 / height,
            right: (r.X + r.Width) as f64 / width,
            bottom: (r.Y + r.Height) as f64 / height,
        });
    }
    let Some(region) = regions.iter().copied().reduce(union) else { return Ok(None) };
    let detail = word_spans(&text, &words)
        .into_iter()
        .zip(regions)
        .filter_map(|(span, region)| span.map(|(start, end)| Word { start, end, region }))
        .collect();
    Ok(Some(Line { text, region, detail }))
}

/// The box around the words that `query` overlaps in the line.
pub(super) fn sub_region(line: &Line, query: &str) -> Option<Region> {
    let (start, end) = find_ignoring_case(&line.text, query.trim())?;
    line.detail.iter().filter(|w| w.start < end && start < w.end).map(|w| w.region).reduce(union)
}

fn union(a: Region, b: Region) -> Region {
    Region { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }
}

/// Lowercase one character to one character, so character positions match
/// between the folded text and the original.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Where `needle` first occurs in `haystack` ignoring case, in characters.
fn find_ignoring_case(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    let haystack: Vec<char> = haystack.chars().map(fold).collect();
    let needle: Vec<char> = needle.chars().map(fold).collect();
    if needle.is_empty() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle.as_slice()).map(|i| (i, i + needle.len()))
}

/// Each word's character span in `text`, found in order; `None` for a word
/// the text does not contain where expected.
fn word_spans(text: &str, words: &[String]) -> Vec<Option<(usize, usize)>> {
    let text: Vec<char> = text.chars().collect();
    let mut from = 0;
    words
        .iter()
        .map(|word| {
            let word: Vec<char> = word.chars().collect();
            if word.is_empty() || from > text.len() {
                return None;
            }
            let start = from + text[from..].windows(word.len()).position(|w| w == word.as_slice())?;
            from = start + word.len();
            Some((start, from))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(left: f64, right: f64) -> Region {
        Region { left, top: 0.1, right, bottom: 0.2 }
    }

    fn line(text: &str, words: &[(&str, Region)]) -> Line {
        let names: Vec<String> = words.iter().map(|(w, _)| w.to_string()).collect();
        let detail = word_spans(text, &names)
            .into_iter()
            .zip(words)
            .filter_map(|(span, (_, region))| span.map(|(start, end)| Word { start, end, region: *region }))
            .collect();
        Line { text: text.into(), region: region(0.0, 1.0), detail }
    }

    #[test]
    fn words_are_found_in_order_even_when_repeated() {
        let words = ["Save", "and", "Save", "As"].map(String::from);
        assert_eq!(word_spans("Save and Save As", &words), [Some((0, 4)), Some((5, 8)), Some((9, 13)), Some((14, 16))]);
    }

    #[test]
    fn unspaced_scripts_and_missing_words_are_handled() {
        let words = ["東京", "都", "x"].map(String::from);
        assert_eq!(word_spans("東京都", &words), [Some((0, 2)), Some((2, 3)), None]);
    }

    #[test]
    fn finding_ignores_case_and_counts_characters() {
        assert_eq!(find_ignoring_case("Größe ändern", "ÄNDERN"), Some((6, 12)));
        assert_eq!(find_ignoring_case("Open", ""), None);
        assert_eq!(find_ignoring_case("Open", "close"), None);
    }

    #[test]
    fn a_match_is_boxed_by_the_words_it_touches() {
        let l = line("Save As Copy", &[("Save", region(0.0, 0.2)), ("As", region(0.25, 0.3)), ("Copy", region(0.35, 0.5))]);
        assert_eq!(sub_region(&l, " as copy "), Some(region(0.25, 0.5)));
        assert_eq!(sub_region(&l, "ave"), Some(region(0.0, 0.2)), "part of a word boxes the word");
        assert_eq!(sub_region(&l, "Paste"), None);
    }
}
