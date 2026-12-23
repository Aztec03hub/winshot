//! Text legibility under downscaling, measured with the OCR engine built into
//! Windows (no extra dependency). Used by `winshot calibrate` (exhaustive search,
//! cached per display) and the default LLM mode (per image: shape-aware measurement).
//!
//! Screens mix text sizes, so nothing here scores the whole screen: an average lets
//! a minority size (a status bar, footnotes, a sidebar) vanish while the score stays
//! high. Every verdict is on the SMALLEST text size that carries real content.

use crate::capture::Frame;
use crate::encode::{resize, Filter};
use crate::tile;
use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::path::PathBuf;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

/// Accept a scale while OCR still reads this fraction of the smallest text's words
/// that it reads at ~identity. Relative, not absolute: Windows OCR re-reads only
/// 83-98% of words after an invisible x0.99 round trip, so an absolute 99.5% is
/// unreachable (DESIGN §5). The tuning knob: raise it for a stricter (larger) scale.
pub const RETAIN: f64 = 0.90;
const IDENTITY: f64 = 0.99;
const MIN_SCALE: f64 = 0.25;
/// Smallest text size worth protecting must hold this many letters/digits in total,
/// so an icon misread as "e" or a lone badge digit cannot pin the scale.
const MIN_CLASS_CHARS: usize = 24;
/// ...and this many at the size itself (within 10% of it), so a lone short label just
/// below a real group (a 3-letter tab title under 15 px labels) cannot pin it either.
const MIN_AT_SIZE_CHARS: usize = 12;
/// A one-word label of at most this many letters/digits, repeated on at least
/// `BADGE_REPEATS` lines, is icon art (see `repeated_badges`).
const BADGE_MAX_CHARS: usize = 4;
const BADGE_REPEATS: usize = 5;
/// ...and only while icon-sized: at most this fraction of the smallest remaining text,
/// and at most this multiple of its own legibility threshold (SQL: 0.58 and 1.09).
const BADGE_MAX_VS_TEXT: f64 = 0.6;
const BADGE_MAX_VS_SAFE: f64 = 1.2;
/// Glued badge + name (see `split_glued_badges`): same x within this many px, and the
/// badge word at most this fraction of the tallest other word (measured pairs 0.55-0.89).
const BADGE_X_TOL: f32 = 3.0;
const GLUE_MAX_RATIO: f32 = 0.9;
/// Two boxes are the same badge only when the taller is at most this multiple of the
/// shorter (measured badge boxes: 9 to 11 px for one glyph across OCR runs, ratio 1.22).
const BADGE_SAME_SIZE: f32 = 1.25;
/// OCR box / capital ink height for Caps whose only stretching mark is `_` (see `Shape::ocr_ratio`).
const UNDERSCORE_CAPS_RATIO: f64 = 1.2;
/// Lines within this height ratio count as one text size.
const CLASS_SPAN: f32 = 1.2;
/// What a text line is made of. Claude's legibility threshold and OCR's height error
/// both depend on it, so one threshold for every line either wastes tokens on caps and
/// digits or loses lowercase (DESIGN §5d).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// has lowercase letters (prose, code, Mixed Case)
    Text,
    /// letters, none lowercase (SMALL-CAPS LABELS, headings)
    Caps,
    /// no letters (line numbers, clocks, counters)
    Digits,
}

impl Shape {
    pub fn of(words: &[String]) -> Shape {
        let letters: Vec<char> = words.iter().flat_map(|w| w.chars()).filter(|c| c.is_alphabetic()).collect();
        if letters.is_empty() {
            Shape::Digits
        } else if letters.iter().any(|c| c.is_lowercase()) {
            Shape::Text
        } else {
            Shape::Caps
        }
    }

    /// Rendered line height (px) Claude still reads after downscaling. Measured on Claude
    /// itself (claude-opus-5-5, 2026-09-23, scripts/claude-legibility.py): random words in
    /// Consolas and Segoe UI, light and dark themes. The worst font and theme set each
    /// value: every cell measured at or above it held at least 95% of full size. Text is
    /// 9 because Segoe UI lowercase and Mixed Case on dark were borderline at 8 (90-93%)
    /// and 95-98% at 9; caps held 98-100% at 7 and digits 98-100% at 6 in both themes.
    /// (Windows OCR needs ~10 px, which is why OCR is the ruler here, not the judge.)
    pub fn safe_px(self) -> f64 {
        match self {
            Shape::Text => 9.0,
            Shape::Caps => 7.0,
            Shape::Digits => 6.0,
        }
    }

    /// OCR box height / the height this shape's threshold is measured in, for a line of
    /// `words`: the LARGEST value that could apply, so the real height estimated from the
    /// box errs small and the scale errs large.
    ///
    /// - Text: see `text_box_ratio`.
    /// - Caps: OCR boxes plain capitals at 0.79-0.90 of their rendered height (measured on
    ///   Consolas and Segoe UI renders, DESIGN §5d); 0.90 is used. A caps line with a
    ///   bracket, comma, slash or accented letter can be boxed well past cap height, so
    ///   it gets 1.45 (a full-height box over 0.72-high capitals, with margin).
    /// - Caps whose only stretching mark is an underscore (SOURCE_CODE, EVENT_TYPE): the
    ///   underscore sits ~2 rows under the baseline, so the box is 1.125-1.19 of the
    ///   capitals' ink height. Measured on the pixels of 5 such words in a 3840x2400
    ///   frame (box 18-19 px, capitals 15-16 rows: 18/16, 19/16 x4); 1.2 is used. Any
    ///   other stretching mark in the line (Q, J, brackets, commas, accents) keeps 1.45;
    ///   a parenthesised word measured box 25 over 17 rows = 1.47.
    /// - Digits: boxed at 0.96-1.00 of their height; 1.0 is used, 1.45 with such marks.
    pub fn ocr_ratio(self, words: &[String]) -> f64 {
        let stretched = words.iter().flat_map(|w| w.chars()).any(stretches_box);
        let others_stretch = words.iter().flat_map(|w| w.chars()).any(|c| c != '_' && stretches_box(c));
        match self {
            Shape::Text => text_box_ratio(words),
            Shape::Caps if others_stretch => 1.45,
            Shape::Caps if stretched => UNDERSCORE_CAPS_RATIO,
            Shape::Digits if stretched => 1.45,
            Shape::Caps | Shape::Digits => self.plain_ratio().unwrap_or(1.0),
        }
    }

    /// The OCR box ratio of a line with no stretching mark; None for Text, whose ratio
    /// depends on its letters (`text_box_ratio`).
    fn plain_ratio(self) -> Option<f64> {
        match self {
            Shape::Text => None,
            Shape::Caps => Some(0.90),
            Shape::Digits => Some(1.0),
        }
    }
}

/// Characters whose ink may reach both above and below the letters around them:
/// brackets, commas, slashes, j, and any non-ASCII letter (accents above, cedillas and
/// ogoneks below). Unknown marks count too, so every guess errs toward more resolution.
fn stretches_box(c: char) -> bool {
    const PLAIN: &str = "acemnorsuvwxz.:-=+~bdfhiklt!?&%#'\"*^`<>gpqy ";
    // Q's tail and (in some fonts) J drop below the baseline, so they stretch a box too.
    !((c.is_ascii_uppercase() && c != 'Q' && c != 'J') || c.is_ascii_digit() || PLAIN.contains(c))
}

/// OCR boxes a word from its highest to its lowest ink, so a lowercase line with no
/// descenders (g p q y) is boxed short of its full height, and one with no ascenders
/// either shorter still. Measured with Windows OCR on Consolas and Segoe UI, light and
/// dark, as box / (ascender top to descender bottom): ascenders-only 0.769-0.778,
/// descenders-only 0.744-0.778, x-height-only 0.513-0.556. The largest is used. Only
/// letters and marks that stay inside the x-height band count as x-height; anything that
/// might stretch a box (see `stretches_box`) makes the line full height.
fn text_box_ratio(words: &[String]) -> f64 {
    const X: &str = "acemnorsuvwxz.:-=+~ ";
    const DESC: &str = "gpqy";
    let (mut up, mut down) = (false, false);
    for c in words.iter().flat_map(|w| w.chars()) {
        if stretches_box(c) {
            return 1.0;
        } else if DESC.contains(c) {
            down = true;
        } else if !X.contains(c) {
            up = true; // ascenders, i and t, capitals, digits, quotes: above x-height
        }
    }
    match (up, down) {
        (true, true) => 1.0,
        (true, false) | (false, true) => 0.778,
        (false, false) => 0.556,
    }
}

/// One OCR'd text line: height in px (tallest word box) and its words.
#[derive(Clone)]
pub struct Line {
    pub h: f32,
    pub words: Vec<String>,
    /// Bounding box in the measured image's pixels: x, y, w, h.
    pub rect: (f32, f32, f32, f32),
    /// Each word's own box (x, y, w, h), parallel to `words`; empty in hand-built lines.
    pub wr: Vec<(f32, f32, f32, f32)>,
    /// Rows of the line's main body of ink (capital or digit height), measured on the pixels; None when not measured.
    /// For Text lines the reading is the band of dense rows of the all-lowercase words (about
    /// the x-height); `real` uses it to raise a full-height estimate, within a cap. `guessed`
    /// ignores it.
    pub ink: Option<f32>,
    /// The line's first word sits inside an icon frame (`frame::framed` on its box), so it's
    /// an icon's label, not text. Set after OCR; false in hand-built lines.
    pub framed: bool,
}

impl Line {
    /// A line from words and their boxes: tallest word height, union rect.
    fn from_words(words: Vec<String>, wr: Vec<(f32, f32, f32, f32)>) -> Line {
        let h = wr.iter().map(|r| r.3).fold(0.0, f32::max);
        let (x0, y0, x1, y1) = wr.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |a, r| (a.0.min(r.0), a.1.min(r.1), a.2.max(r.0 + r.2), a.3.max(r.1 + r.3)));
        Line { h, words, rect: (x0, y0, x1 - x0, y1 - y0), wr, ink: None, framed: false }
    }

    /// The line's estimated rendered height in its shape's threshold units: its box over
    /// the largest ratio that could apply, or, when the ink was measured on a stretched
    /// Caps/Digits line, the ink over the plain ratio, held between the worst-case box
    /// estimate and the box over the plain ratio (ink can't be taller than its box). The
    /// reading is never thrown away: a correct reading with a tight OCR box used to fall
    /// back to the worst case (measured 2026-12-10: ink 17, box 18 read 12.4 px, not 18.9).
    /// A lowercase line's reading over `TEXT_X_SHARE` can only raise the box estimate, up to
    /// box / `TEXT_RAISE_CAP`: OCR boxes often stop short of the full height the worst-case
    /// ratio assumes. It's ignored for x-height-only lines and when it's too tall for the box.
    pub fn real(&self) -> f64 {
        let (boxed, stretched_plain) = self.ink_floor();
        if Shape::of(&self.words) == Shape::Text {
            let h = self.h as f64;
            return match self.ink.map(f64::from) {
                Some(ink) if text_box_ratio(&self.words) > TEXT_X_SHARE && ink <= TEXT_INK_MAX_VS_BOX * h => {
                    (ink / TEXT_X_SHARE).clamp(boxed, (h / TEXT_RAISE_CAP).max(boxed))
                }
                _ => boxed,
            };
        }
        match (self.ink, stretched_plain) {
            (Some(ink), Some(plain)) => (ink as f64 / plain).clamp(boxed, self.h as f64 / plain),
            _ => boxed,
        }
    }

    /// The worst-case height (box over the largest ratio that could apply) and, for a Caps or
    /// Digits line with a stretched ratio, its plain ratio. `real` and `guessed` both read it,
    /// so the floor they compare an ink reading against can't drift apart.
    fn ink_floor(&self) -> (f64, Option<f64>) {
        let shape = Shape::of(&self.words);
        let ratio = shape.ocr_ratio(&self.words);
        (self.h as f64 / ratio, shape.plain_ratio().filter(|&plain| ratio > plain))
    }

    /// The line's height is a worst-case guess: a Caps or Digits line with a stretching mark
    /// that wasn't measured on the pixels, or whose ink reading is below the worst-case floor
    /// (ink over the plain ratio under box over the stretched ratio). Such a reading measured
    /// something else, like a glued icon's letters, and `real` can only lift it to the floor.
    pub fn guessed(&self) -> bool {
        let (boxed, stretched_plain) = self.ink_floor();
        stretched_plain.is_some_and(|plain| self.ink.is_none_or(|ink| (ink as f64 / plain) < boxed))
    }
}

/// Pixels this far from the background (per channel, 0-255) at the strongest are text; below that the rect has no contrast.
const INK_CONTRAST_MIN: i32 = 24;
/// A pixel is ink when its difference from the background exceeds this fraction of the strongest difference.
const INK_PIXEL: f32 = 0.3;
/// A row is body ink when its ink count is at least this fraction of the median non-empty row.
/// The prototype gave identical results at 0.5, 0.6 and 0.7 and broke at 0.8; too high can only shorten the band, the safe direction.
const INK_BODY_ROW: f32 = 0.65;
/// A line needs at least this many letters/digits to be measured: a row profile of one or two glyphs is noise.
const INK_MIN_CHARS: usize = 6;

/// Rows in the tallest unbroken band of "body" ink inside `rect` (x, y, w, h) of `f`:
/// the capitals' or digits' own height, without the few-pixel rows that a comma, quote,
/// bracket, underscore, Q tail or accent adds above or below. None when it can't tell.
fn ink_height(f: &Frame, rect: (f32, f32, f32, f32)) -> Option<f32> {
    let (x, y, w, h) = rect;
    let x0 = (x.floor().max(0.0) as u32).min(f.w);
    let y0 = (y.floor().max(0.0) as u32).min(f.h);
    let x1 = ((x + w).ceil().max(0.0) as u32).min(f.w);
    let y1 = ((y + h).ceil().max(0.0) as u32).min(f.h);
    if x1 < x0 + 3 || y1 < y0 + 3 {
        return None;
    }
    let px = |cx: u32, cy: u32| {
        let i = (cy * f.w + cx) as usize * 3;
        [f.rgb[i] as i32, f.rgb[i + 1] as i32, f.rgb[i + 2] as i32]
    };
    let mut chan: [Vec<i32>; 3] = Default::default();
    for cy in y0..y1 {
        for cx in x0..x1 {
            for (c, v) in chan.iter_mut().zip(px(cx, cy)) {
                c.push(v);
            }
        }
    }
    let mut bg = [0i32; 3];
    for (b, c) in bg.iter_mut().zip(chan.iter_mut()) {
        c.sort_unstable();
        *b = c[c.len() / 2];
    }
    let diff = |cx: u32, cy: u32| px(cx, cy).iter().zip(bg).map(|(v, b)| (v - b).abs()).max().unwrap_or(0);
    let dmax = (y0..y1).flat_map(|cy| (x0..x1).map(move |cx| (cx, cy))).map(|(cx, cy)| diff(cx, cy)).max().unwrap_or(0);
    if dmax < INK_CONTRAST_MIN {
        return None;
    }
    let cut = INK_PIXEL * dmax as f32;
    // The widest stroke of a capital or digit is its bar, narrower than the letter, which is
    // narrower than the line is tall; a horizontal run of ink longer than the rect's height
    // is a highlight, fill, underline, border or gradient, and counts for nothing.
    let max_run = (y1 - y0) as usize;
    let rows: Vec<usize> = (y0..y1)
        .map(|cy| {
            let (mut total, mut run) = (0, 0);
            for cx in x0..=x1 {
                if cx < x1 && diff(cx, cy) as f32 > cut {
                    run += 1;
                } else {
                    if run <= max_run {
                        total += run;
                    }
                    run = 0;
                }
            }
            total
        })
        .collect();
    let mut nz: Vec<usize> = rows.iter().copied().filter(|&n| n > 0).collect();
    if nz.is_empty() {
        return None;
    }
    nz.sort_unstable();
    let m = nz[nz.len() / 2];
    let (mut best, mut run) = (0, 0);
    for &n in &rows {
        run = if n as f32 >= INK_BODY_ROW * m as f32 && n > 0 { run + 1 } else { 0 };
        best = best.max(run);
    }
    // No "the body covers every ink row" guard: this runs on single words, and a word with
    // no comma or bracket in it is exactly its capitals; fills and highlights are already
    // excluded by the run-width rule.
    (best >= 3).then_some(best as f32)
}

/// Whether a line is worth measuring on the pixels: Caps or Digits that today get a
/// stretched ratio (1.45 or 1.2) and hold at least `INK_MIN_CHARS` letters or digits.
fn needs_ink(words: &[String]) -> bool {
    let shape = Shape::of(words);
    let chars = words.iter().flat_map(|w| w.chars()).filter(|c| c.is_alphanumeric()).count();
    shape.plain_ratio().is_some_and(|plain| shape.ocr_ratio(words) > plain) && chars >= INK_MIN_CHARS
}

/// A word needs at least this many letters/digits to be measured on its own.
const INK_WORD_MIN_CHARS: usize = 3;

/// The ink height of a line: `ink_height` of each word's own box, then the LOWER median.
/// One word can hold a cursor, an icon or a mark that reads tall; the capitals are the
/// same in every word, so the lower median ignores a minority of tall readings and never
/// picks the tallest. None when the boxes don't match the words or no word is measurable.
fn line_ink(f: &Frame, words: &[String], wr: &[(f32, f32, f32, f32)]) -> Option<f32> {
    if wr.len() != words.len() {
        return None;
    }
    let mut got: Vec<f32> = words
        .iter()
        .zip(wr)
        .filter(|(w, _)| w.chars().filter(|c| c.is_alphanumeric()).count() >= INK_WORD_MIN_CHARS)
        .filter_map(|(_, r)| ink_height(f, *r))
        .collect();
    got.sort_by(f32::total_cmp);
    got.get(got.len().checked_sub(1)? / 2).copied()
}

/// `line_ink` over the words that `reads_as_x_height`.
fn text_line_ink(f: &Frame, words: &[String], wr: &[(f32, f32, f32, f32)]) -> Option<f32> {
    if wr.len() != words.len() {
        return None;
    }
    let (words, wr): (Vec<String>, Vec<_>) = words.iter().cloned().zip(wr.iter().copied()).filter(|(w, _)| reads_as_x_height(w)).unzip();
    line_ink(f, &words, &wr)
}

/// Whether a word's dense band of ink is its x-height: at least `INK_WORD_MIN_CHARS`
/// letters, all lowercase, no digit, and more than half of ALL its characters small letters
/// (a, e, n, o and the like), so brackets, commas and asterisks count against it. Tall
/// letters and descender letters each fill about 0.77 to 0.78 of the box, so a word made
/// mostly of either reads too tall: `full`, `all` and `build_lib` read the ascender height
/// (measured: `Edit (full)` 14 px tall was sized as 19.3 px), and `jpg`, `gpg` and `yyyy`
/// read x-height plus descender.
/// Replay also calls this on masked words (`record::mask`), which keep each letter's class
/// (a = small, b = tall, g = descender, A = capital, 9 = digit), so the answer is the same,
/// except for letters with no case (Chinese, Japanese, Arabic). Those mask to a lowercase
/// letter, so a version 1 replay can keep a reading for them that the live build wouldn't take.
pub(crate) fn reads_as_x_height(word: &str) -> bool {
    let letters = word.chars().filter(|c| c.is_alphabetic()).count();
    letters >= INK_WORD_MIN_CHARS
        && word.chars().all(|c| !c.is_numeric() && (!c.is_alphabetic() || c.is_lowercase()))
        && 2 * word.chars().filter(|&c| "acemnorsuvwxz".contains(c)).count() > word.chars().count()
}

/// `line_ink` of a line that `needs_ink`.
fn measured_ink(f: &Frame, words: &[String], wr: &[(f32, f32, f32, f32)]) -> Option<f32> {
    needs_ink(words).then(|| line_ink(f, words, wr)).flatten()
}

/// At most this many lowercase lines get a pixel reading: the ones with
/// the smallest boxes, since they're the ones that can set the scale. (All ~200 lines
/// cost about 125 ms on a 3840x2400 frame, measured 2026-12-10; 40 is about 25 ms.)
const TEXT_INK_LINES: usize = 40;

/// The largest share of a lowercase line's full height (ascender top to descender bottom)
/// that its x-height takes: 0.513 to 0.556 measured on Consolas and Segoe UI (`text_box_ratio`).
/// A reading divided by it is the smallest height the text can have.
const TEXT_X_SHARE: f64 = 0.556;
/// The box of a line missing its descenders (or its ascenders) over its full height, from
/// `text_box_ratio`: the most a full-height estimate may be raised by a reading (29%).
const TEXT_RAISE_CAP: f64 = 0.778;
/// A lowercase reading above this share of the box measured something taller than
/// x-height letters (a line that is mostly capitals read 17 in a 17 px box), and is ignored.
/// With `reads_as_x_height` choosing the words, a correct reading is at most 0.715 of a box
/// without descenders. 0.75 left no room for rounding (a 13 px box rejected 21% of correct
/// readings, and one blurred row rejected 6 of 7 sizes). Tall letters fill 0.769 to 0.778
/// of the box, and the word filter keeps them out.
const TEXT_INK_MAX_VS_BOX: f64 = 0.80;

/// Gives the `TEXT_INK_LINES` smallest-box full-height Text lines (at least `INK_MIN_CHARS`
/// letters or digits, no reading yet) an ink reading from the words that
/// `reads_as_x_height`; `real` reads it. A line with a smaller box ratio can't be raised,
/// and one with no such word can't be read, so neither takes one of the slots.
fn record_text_ink(f: &Frame, lines: &mut [Line]) {
    let mut idx: Vec<usize> = (0..lines.len())
        .filter(|&i| {
            let l = &lines[i];
            let chars = l.words.iter().flat_map(|w| w.chars()).filter(|c| c.is_alphanumeric()).count();
            !l.framed && l.ink.is_none() && Shape::of(&l.words) == Shape::Text && text_box_ratio(&l.words) > TEXT_RAISE_CAP && chars >= INK_MIN_CHARS
                && l.words.iter().any(|w| reads_as_x_height(w))
        })
        .collect();
    idx.sort_by(|&a, &b| lines[a].h.total_cmp(&lines[b].h)); // stable: ties keep OCR order
    for &i in idx.iter().take(TEXT_INK_LINES) {
        lines[i].ink = text_line_ink(f, &lines[i].words, &lines[i].wr);
    }
}

/// The smallest text size with real content.
pub struct SmallText {
    pub h: f32,
    pub words: Vec<String>,
    pub lines: usize,
    pub all_lines: usize,
}

pub struct Verdict {
    pub scale: f64,
    pub small: SmallText,
    /// The letter shape of the text that set the scale (`text_scale` only).
    pub shape: Option<Shape>,
    /// The scale if guessed lines counted at their plain height; Some only when that's lower
    /// than `scale`. The caller uses it when only guesses would force another image.
    pub relaxed: Option<f64>,
    pub floor: f64,              // smallest text's recall at x0.99: the engine's own noise ceiling
    pub steps: Vec<(f64, f64)>, // (scale, smallest text's recall)
    /// The raw OCR lines `scale_of` was given (framed words still in); empty for `calibrate`.
    pub lines: Vec<Line>,
}

fn engine() -> Result<OcrEngine> {
    Ok(OcrEngine::TryCreateFromUserProfileLanguages()?)
}

/// Recall of `small`'s words after a round trip through scale s. The candidate is
/// scaled back up to the reference size before OCR, so the engine always sees the
/// same geometry and only the glyph information the downscale destroyed varies.
fn recall(engine: &OcrEngine, f: &Frame, small: &SmallText, s: f64) -> Result<f64> {
    let back = resize(&tile::scaled(f, s, Filter::Lanczos3)?, f.w, f.h, Filter::Lanczos3)?;
    let seen: Vec<String> = ocr_lines(engine, &back)?.into_iter().flat_map(|l| l.words).collect();
    Ok(agreement(&seen.join(" "), &small.words.join(" ")))
}

fn measure(engine: &OcrEngine, f: &Frame) -> Result<Option<SmallText>> {
    let lines = ocr_lines(engine, f)?;
    Ok(smallest_text(&lines))
}

/// `winshot calibrate`: exhaustive binary search on the smallest text's recall.
pub fn calibrate(f: &Frame) -> Result<Verdict> {
    let engine = engine()?;
    let Some(small) = measure(&engine, f)? else {
        bail!("not enough text found; calibrate on a text-dense screen (a terminal or an editor)");
    };
    let mut steps = Vec::new();
    let mut ok = |s: f64, floor: f64| -> Result<bool> {
        let r = recall(&engine, f, &small, s)?;
        steps.push((s, r));
        Ok(r >= floor * RETAIN)
    };
    let floor = recall(&engine, f, &small, IDENTITY)?;
    if floor < 0.5 {
        bail!("OCR re-reads only {:.0}% of the smallest text even at x{IDENTITY}; too unreliable to calibrate on", floor * 100.0);
    }
    // Assumes readability is roughly monotone in scale (it is, to within OCR noise,
    // on the captures in DESIGN §5).
    let (mut lo, mut hi) = (MIN_SCALE, IDENTITY);
    if ok(lo, floor)? {
        hi = lo;
    } else {
        for _ in 0..5 {
            let mid = (lo + hi) / 2.0;
            if ok(mid, floor)? {
                hi = mid;
            } else {
                lo = mid;
            }
        }
    }
    Ok(Verdict { scale: hi, small, shape: None, relaxed: None, floor, steps, lines: vec![] })
}

/// Every OCR line of `f`, for `--dump-text` (analysis): height, shape, position, words.
pub fn dump(f: &Frame) -> Result<()> {
    let engine = engine()?;
    let raw = ocr_lines_raw(&engine, f)?;
    println!("## {} framed icon word(s) dropped", raw.iter().filter(|l| l.framed).count());
    let raw = drop_framed(raw);
    let lines = split_glued_badges(raw.clone());
    let split: Vec<&Line> = raw.iter().filter(|r| !lines.iter().any(|l| l.rect == r.rect && l.words == r.words)).collect();
    println!("## {} OCR lines, {} after splitting {} glued badge lines:", raw.len(), lines.len(), split.len());
    for r in &split {
        println!("##   split: {}", r.words.join(" "));
    }
    for l in &lines {
        let (x, y, w, h) = l.rect;
        let shape = Shape::of(&l.words);
        let ink = l.ink.map(|i| format!(" [ink {i}]")).unwrap_or_default();
        println!("{:>5.1} {:>5.1} {:<6} {:>5.0},{:<5.0} {:>5.0}x{:<4.0} {}{}", l.h, l.real(), format!("{:?}", shape), x, y, w, h, l.words.join(" "), ink);
        if l.wr.len() > 1 {
            println!("      word heights: {}", l.words.iter().zip(&l.wr).map(|(t, r)| format!("{t}={:.0}", r.3)).collect::<Vec<_>>().join(" "));
        }
    }
    let groups = shape_groups(&lines);
    let bind = groups.iter().map(|g| g.0).fold(0.0, f64::max);
    for (need, small, shape) in &groups {
        println!(
            "## group {:?}: smallest real {:.1} px ({} lines, e.g. \"{}\"), threshold {} px, needs x{:.3}{}",
            shape,
            small.h,
            small.lines,
            small.words.iter().take(6).cloned().collect::<Vec<_>>().join(" "),
            shape.safe_px(),
            need,
            if *need == bind { "  <- sets the scale" } else { "" }
        );
    }
    Ok(())
}

/// The default mode's text-safe scale for THIS image. Lines are grouped by letter shape;
/// in each group the smallest text size with real content needs the scale that puts
/// its (estimated rendered) height at that shape's threshold, and the most demanding
/// group wins. OCR measures the text at full resolution; it does not judge the result,
/// because it is stricter than Claude. None when there is too little text to measure:
/// the caller falls back to calibrated or 1/DPI.
pub fn text_scale(f: &Frame) -> Result<Option<Verdict>> {
    let engine = engine()?;
    Ok(scale_of(ocr_lines_raw(&engine, f)?))
}

/// The text-safe scale from raw OCR lines (as `ocr_lines_raw` returns them, framed words
/// still in): drops framed icon words, splits glued badges, then the most demanding shape
/// group. Pure: `text_scale` and `winshot replay` both end here.
pub fn scale_of(raw: Vec<Line>) -> Option<Verdict> {
    let lines = split_glued_badges(drop_framed(raw.clone()));
    let cap = |s: f64| if s >= IDENTITY { 1.0 } else { s };
    // Repeated badges go first, judged at their worst-case height: `without_guesses` would
    // count an unmeasured icon at its plain height, too big to pass for an icon (review 2, M-1).
    let relaxed = shape_scale(&without_guesses(&repeated_badges(&lines))).map(|r| cap(r.0));
    shape_scale(&lines).map(|(s, small, shape)| {
        let scale = cap(s);
        Verdict { scale, small, shape: Some(shape), relaxed: relaxed.filter(|&r| r < scale), floor: 1.0, steps: vec![], lines: raw }
    })
}

/// `lines` with every guessed line counted at its plain height (box / plain ratio): what the
/// scale would be if no guess were allowed to demand more resolution.
fn without_guesses(lines: &[Line]) -> Vec<Line> {
    lines.iter().map(|l| if l.guessed() { Line { ink: Some(l.h), ..l.clone() } } else { l.clone() }).collect()
}

/// The scale each letter-shape group needs, and the most demanding group.
/// `SmallText::h` is the estimated REAL line height (in the shape's threshold units):
/// every line's OCR box is converted first, from its own letters, and only then grouped,
/// so a short x-height-only label cannot make taller text around it look bigger.
pub fn shape_scale(lines: &[Line]) -> Option<(f64, SmallText, Shape)> {
    shape_groups(lines).into_iter().fold(None, |best, (need, small, shape)| match best {
        Some((b, _, _)) if b >= need => best,
        _ => Some((need, small, shape)),
    })
}

/// The lines that are not repeated glyph badges. A badge is a line of ONE word of at most
/// 4 characters (every character counts) whose exact text appears on at least 5 lines (OCR reads the tiny
/// "SQL" inside a file-type icon once per row of a file tree, and a tab bar), AND that is
/// icon-sized: its real height is at most `BADGE_MAX_VS_TEXT` of the smallest remaining
/// text and at most `BADGE_MAX_VS_SAFE` of its own legibility threshold. Without the size
/// test a real table column ("VIEW", "null", "OK" on every row) would be dropped, and a
/// small-font status column could then be shrunk unreadable. Measured case: a 3840x2400
/// Snowflake page had 30 "SQL" lines (7.6 px real, next text 13.1 px) that forced 2 tiles.
/// The count pools every line where the word stands alone or is the FIRST word of a longer
/// line (OCR glues, drops or splits the same badge differently from one capture to the
/// next), but only occurrences whose own box height matches the lone line's (the taller
/// at most `BADGE_SAME_SIZE` of the shorter): a badge is one glyph at one size, while a
/// short ordinary word ("or", "ID") sits under `GLUE_MAX_RATIO` of its neighbours too. A
/// first word must also pass that 0.9 test. Mid-line occurrences never count: a small tag
/// shown as a pill inside rows is real text. Only lone one-word lines are ever dropped.
/// The size test measures against the other text at its plain height (`without_guesses`):
/// a worst-case guess for that text made the icons look like text (2026-12-10: 7.6 px icons
/// against a guessed 12.4 px neighbour, over 0.6 of it).
/// Distinct short words (row numbers 1..27) and any multi-word line always count. (The
/// all-characters length here is stricter than `split_glued_badges`, which must see
/// through punctuation OCR glues onto a badge; a punctuated word is never dropped.)
pub fn repeated_badges(lines: &[Line]) -> Vec<Line> {
    let short_word = |w: &str| w.chars().count() <= BADGE_MAX_CHARS;
    let short = |l: &Line| l.words.len() == 1 && short_word(&l.words[0]);
    // word -> box height of each line where it stands alone or is the smaller first word.
    let mut occ: std::collections::HashMap<&str, Vec<f32>> = std::collections::HashMap::new();
    for l in lines {
        if short(l) {
            occ.entry(&l.words[0]).or_default().push(l.h);
        } else if l.words.len() > 1 && l.wr.len() == l.words.len() && short_word(&l.words[0]) {
            let tallest_rest = l.wr.iter().skip(1).map(|r| r.3).fold(0.0, f32::max);
            if l.wr[0].3 <= tallest_rest * GLUE_MAX_RATIO {
                occ.entry(&l.words[0]).or_default().push(l.wr[0].3);
            }
        }
    }
    let repeated = |l: &Line| {
        let h = l.h;
        short(l) && occ[l.words[0].as_str()].iter().filter(|&&o| o.max(h) <= o.min(h) * BADGE_SAME_SIZE).count() >= BADGE_REPEATS
    };
    let rest: Vec<Line> = lines.iter().filter(|l| !repeated(l)).cloned().collect();
    let Some(next) = raw_groups(&without_guesses(&rest)).iter().map(|g| g.1.h as f64).reduce(f64::min) else { return lines.to_vec() };
    let icon_sized = |l: &Line| {
        let shape = Shape::of(&l.words);
        let real = l.real();
        // `next` went through f32 in `SmallText::h`, so allow 0.1% for rounding at the edge.
        real <= next * BADGE_MAX_VS_TEXT * 1.001 && real <= shape.safe_px() * BADGE_MAX_VS_SAFE
    };
    lines.iter().filter(|l| !(repeated(l) && icon_sized(l))).cloned().collect()
}

/// Every letter-shape group that has real text: the scale it needs, its smallest text
/// (real height), and the shape. `shape_scale` takes the most demanding.
pub fn shape_groups(lines: &[Line]) -> Vec<(f64, SmallText, Shape)> {
    let all = lines.len();
    let mut out = raw_groups(&repeated_badges(lines));
    for g in &mut out {
        g.1.all_lines = all;
    }
    out
}

fn raw_groups(lines: &[Line]) -> Vec<(f64, SmallText, Shape)> {
    let mut out = Vec::new();
    for shape in [Shape::Text, Shape::Caps, Shape::Digits] {
        let group: Vec<Line> = lines
            .iter()
            .filter(|l| Shape::of(&l.words) == shape)
            .map(|l| Line { h: l.real() as f32, ..l.clone() })
            .collect();
        let Some(small) = smallest_text(&group) else { continue };
        let need = (shape.safe_px() / small.h as f64).clamp(MIN_SCALE, 1.0);
        out.push((need, small, shape));
    }
    out
}

/// The smallest line height h whose lines within [h, 1.2h] hold enough characters
/// to be real text, with those lines' words.
pub fn smallest_text(lines: &[Line]) -> Option<SmallText> {
    let mut hs: Vec<f32> = lines.iter().map(|l| l.h).collect();
    hs.sort_by(f32::total_cmp);
    let chars = |ls: &[&Line]| -> usize { ls.iter().flat_map(|l| &l.words).map(|w| w.chars().filter(|c| c.is_alphanumeric()).count()).sum() };
    hs.into_iter().find_map(|h| {
        let at_size: Vec<&Line> = lines.iter().filter(|l| l.h >= h && l.h <= h * 1.1).collect();
        if chars(&at_size) < MIN_AT_SIZE_CHARS {
            return None;
        }
        let class: Vec<&Line> = lines.iter().filter(|l| l.h >= h && l.h <= h * CLASS_SPAN).collect();
        let words: Vec<String> = class.iter().flat_map(|l| l.words.iter().cloned()).collect();
        let chars: usize = words.iter().map(|w| w.chars().filter(|c| c.is_alphanumeric()).count()).sum();
        (chars >= MIN_CLASS_CHARS).then_some(SmallText { h, words, lines: class.len(), all_lines: lines.len() })
    })
}

/// OCR, in bands cut at blank rows/columns when the image exceeds the engine's
/// maximum dimension (tall pages), so no band boundary truncates a line's height.
pub fn ocr_lines(engine: &OcrEngine, f: &Frame) -> Result<Vec<Line>> {
    Ok(split_glued_badges(drop_framed(ocr_lines_raw(engine, f)?)))
}

fn ocr_lines_raw(engine: &OcrEngine, f: &Frame) -> Result<Vec<Line>> {
    let max = OcrEngine::MaxImageDimension()?;
    if f.w <= max && f.h <= max {
        return ocr_band(engine, f);
    }
    let wide = f.w > f.h;
    let g = if wide { tile::transpose(f) } else { f.clone() };
    let mut out = Vec::new();
    for (a, b) in tile::spans(&g, max).0 {
        let band = g.crop(0, a, g.w, b - a);
        let (ox, oy) = if wide { (a as f32, 0.0) } else { (0.0, a as f32) };
        out.extend(ocr_band(engine, &if wide { tile::transpose(&band) } else { band })?.into_iter().map(|mut l| {
            l.rect.0 += ox;
            l.rect.1 += oy;
            for r in &mut l.wr {
                r.0 += ox;
                r.1 += oy;
            }
            l
        }));
    }
    Ok(out)
}

/// Lines without their framed icon words: a one-word framed line is dropped, and a longer
/// line loses its first word (the rest keeps its own boxes; the line's ink reading is passed
/// through because `ocr_band` already measured it on the rest alone).
fn drop_framed(lines: Vec<Line>) -> Vec<Line> {
    lines
        .into_iter()
        .filter_map(|l| {
            if !l.framed {
                Some(l)
            } else if l.words.len() <= 1 {
                None
            } else if l.wr.len() == l.words.len() {
                Some(Line { ink: l.ink, ..Line::from_words(l.words[1..].to_vec(), l.wr[1..].to_vec()) })
            } else {
                // Boxes aren't aligned with the words: drop the word, keep the rest as it is.
                Some(Line { words: l.words[1..].to_vec(), framed: false, ..l })
            }
        })
        .collect()
}

/// Windows OCR sometimes glues an icon's tiny badge ("SQL" in a file-type icon) to the
/// first letters of the file name beside it into ONE line, whose height is then the
/// badge's and whose letters are misjudged. Word heights alone cannot find the seam:
/// ordinary prose has neighbouring words at 0.57-0.90 of each other (x-height-only "no"
/// beside "customer,"), and the glued pairs measured 0.79-0.89. What does mark a badge is
/// repetition: the same short word at the same x (+-`BADGE_X_TOL`) on at least
/// `BADGE_REPEATS` lines, counting both lines where it stands alone and lines where it
/// starts a longer line (OCR reads some rows of one column glued and some alone). A glued
/// line is split only when its word is also visibly smaller than the rest of its line (at
/// most `GLUE_MAX_RATIO` of the tallest other word). Such a word becomes its own one-word
/// line, and the rest keeps its own height and rect; `repeated_badges` then judges it.
fn split_glued_badges(lines: Vec<Line>) -> Vec<Line> {
    // Counts letters and digits only (unlike `repeated_badges`, which counts every
    // character): the split must see through punctuation OCR glues onto a badge.
    let short = |t: &str| t.chars().filter(|c| c.is_alphanumeric()).count() <= BADGE_MAX_CHARS;
    let aligned = |l: &Line| l.wr.len() == l.words.len();
    // (word, x) of a line that starts with a short word, whether or not more words follow.
    let lead = |l: &Line| (!l.words.is_empty() && aligned(l) && short(&l.words[0])).then(|| (l.words[0].clone(), l.wr[0].0));
    let leads: Vec<Option<(String, f32)>> = lines.iter().map(lead).collect();
    let is_column = |t: &str, x: f32| leads.iter().flatten().filter(|(t2, x2)| t2 == t && (x2 - x).abs() <= BADGE_X_TOL).count() >= BADGE_REPEATS;
    let mut out = Vec::with_capacity(lines.len());
    for (l, lead) in lines.into_iter().zip(leads.iter().cloned()) {
        let tallest_rest = l.wr.iter().skip(1).map(|r| r.3).fold(0.0, f32::max);
        match lead {
            Some((t, x)) if l.words.len() > 1 && is_column(&t, x) && l.wr[0].3 <= tallest_rest * GLUE_MAX_RATIO => {
                out.push(Line::from_words(l.words[..1].to_vec(), l.wr[..1].to_vec()));
                out.push(Line::from_words(l.words[1..].to_vec(), l.wr[1..].to_vec()));
            }
            _ => out.push(l),
        }
    }
    out
}

/// The ink reading of a line as it will be sized. A framed first word is an icon's label and
/// `drop_framed` removes it, so its short reading mustn't set the lower median of the words
/// that stay: when the line is framed (and the boxes match the words) only the rest is measured.
fn line_ink_without_icon(f: &Frame, words: &[String], wr: &[(f32, f32, f32, f32)], framed: bool) -> Option<f32> {
    if framed && words.len() > 1 && wr.len() == words.len() {
        measured_ink(f, &words[1..], &wr[1..])
    } else {
        measured_ink(f, words, wr)
    }
}

fn ocr_band(engine: &OcrEngine, f: &Frame) -> Result<Vec<Line>> {
    let max = OcrEngine::MaxImageDimension()?;
    // ponytail: the short edge beyond the OCR limit is ignored; only a > 10000 px wide AND tall image hits it.
    let f = if f.w > max || f.h > max { &f.crop(0, 0, f.w.min(max), f.h.min(max)) } else { f };
    let bgra: Vec<u8> = f.rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    let dw = DataWriter::new()?;
    dw.WriteBytes(&bgra)?;
    let bmp = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&dw.DetachBuffer()?, BitmapPixelFormat::Bgra8, f.w as i32, f.h as i32, BitmapAlphaMode::Ignore)?;
    let mut out = Vec::new();
    for line in engine.RecognizeAsync(&bmp)?.join()?.Lines()? {
        let (mut h, mut words, mut wr) = (0f32, Vec::new(), Vec::new());
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for w in line.Words()? {
            let r = w.BoundingRect()?;
            h = h.max(r.Height);
            (x0, y0, x1, y1) = (x0.min(r.X), y0.min(r.Y), x1.max(r.X + r.Width), y1.max(r.Y + r.Height));
            words.push(w.Text()?.to_string());
            wr.push((r.X, r.Y, r.Width, r.Height));
        }
        if !words.is_empty() {
            let rect = (x0, y0, x1 - x0, y1 - y0);
            let framed = icon_candidate(&words[0]) && crate::frame::framed(f, wr[0]);
            let ink = line_ink_without_icon(f, &words, &wr, framed);
            out.push(Line { h, words, rect, wr, ink, framed });
        }
    }
    record_text_ink(f, &mut out);
    Ok(out)
}

/// A word short enough to be an icon's label: 1 to `BADGE_MAX_CHARS` letters or digits
/// (other characters don't count, so "SQL:" still qualifies).
fn icon_candidate(word: &str) -> bool {
    (1..=BADGE_MAX_CHARS).contains(&word.chars().filter(|c| c.is_alphanumeric()).count())
}

impl From<&Line> for crate::record::RecLine {
    fn from(l: &Line) -> Self {
        crate::record::RecLine { h: l.h, rect: l.rect, ink: l.ink, framed: l.framed, words: l.words.clone(), wr: l.wr.clone() }
    }
}

impl From<&crate::record::RecLine> for Line {
    fn from(l: &crate::record::RecLine) -> Self {
        Line { h: l.h, words: l.words.clone(), rect: l.rect, wr: l.wr.clone(), ink: l.ink, framed: l.framed }
    }
}

/// Fraction of the reference's words the candidate read back exactly, as a
/// multiset (order-insensitive). Not whole-string edit distance: a small rescale
/// makes the OCR engine re-segment and re-order lines and columns, and edit
/// distance then scores reading order instead of legibility (measured, DESIGN §5).
pub fn agreement(candidate: &str, reference: &str) -> f64 {
    let mut want: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for w in reference.split_whitespace() {
        *want.entry(w).or_default() += 1;
    }
    let total: usize = want.values().sum();
    if total == 0 {
        return 1.0;
    }
    let mut hit = 0;
    for w in candidate.split_whitespace() {
        if let Some(n) = want.get_mut(w).filter(|n| **n > 0) {
            *n -= 1;
            hit += 1;
        }
    }
    hit as f64 / total as f64
}

fn cache_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| ".".into());
    base.join("winshot").join("calibration.toml")
}

/// Per-display safe scale, keyed by display name (DISPLAY1, ...).
pub fn load() -> BTreeMap<String, f64> {
    std::fs::read_to_string(cache_path()).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
}

pub fn store(display: &str, scale: f64) -> Result<PathBuf> {
    let mut all = load();
    all.insert(display.to_string(), scale);
    let p = cache_path();
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(&p, toml::to_string(&all)?)?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agreement_is_order_insensitive_word_recall() {
        assert_eq!(agreement("world\nhello", "hello  world"), 1.0);
        assert_eq!(agreement("a b c x", "a b c d"), 0.75);
        assert_eq!(agreement("a a", "a a a a"), 0.5); // multiset, not set
        assert_eq!(agreement("", "abcd"), 0.0);
    }

    fn line(h: f32, text: &str) -> Line {
        Line { h, words: text.split(' ').map(String::from).collect(), rect: (0.0, 0.0, 0.0, 0.0), wr: vec![], ink: None, framed: false }
    }

    #[test]
    fn smallest_text_is_the_minority_size_not_the_average() {
        let mut lines: Vec<Line> = (0..40).map(|_| line(30.0, "body text of the document here")).collect();
        lines.push(line(12.0, "status: 3 errors, 14 warnings, branch main"));
        let s = smallest_text(&lines).unwrap();
        assert_eq!(s.h, 12.0, "one small status line among 40 body lines still sets the floor");
        assert_eq!(s.lines, 1);
    }

    #[test]
    fn stray_specks_do_not_pin_the_scale() {
        let mut lines: Vec<Line> = (0..10).map(|_| line(30.0, "body text of the document here")).collect();
        lines.push(line(6.0, "e")); // an icon misread as a letter
        lines.push(line(7.0, "3")); // a badge digit
        assert_eq!(smallest_text(&lines).unwrap().h, 30.0);
    }

    #[test]
    fn shape_classifies_lines() {
        let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(Shape::of(&w("INSERTIONS DELETIONS MOVED")), Shape::Caps);
        assert_eq!(Shape::of(&w("+35 INSERTIONS")), Shape::Caps);
        assert_eq!(Shape::of(&w("54 55 56 4:10")), Shape::Digits);
        assert_eq!(Shape::of(&w("return this.get(key)")), Shape::Text);
        assert_eq!(Shape::of(&w("Save As PDF")), Shape::Text);
    }

    #[test]
    fn caps_labels_need_less_scale_than_lowercase_of_the_same_box_height() {
        // 13 px caps labels (OCR boxes caps at cap height) and 22 px lowercase body text.
        let mut lines = vec![line(13.0, "INSERTIONS DELETIONS MODIFIED MOVED ADDED")];
        lines.extend((0..10).map(|_| line(22.0, "const rule = line.split(the) other, words")));
        let (s, small, shape) = shape_scale(&lines).unwrap();
        // caps: 13 px box / 0.90 = 14.4 px real, 7 / 14.4 = 0.485; text: 9 / 22 = 0.409.
        assert_eq!(shape, Shape::Caps);
        assert!((small.h - 13.0 / 0.9).abs() < 1e-3, "{}", small.h);
        assert!((s - 7.0 * 0.9 / 13.0).abs() < 1e-6, "{s}");
        // The same 13 px as lowercase needs 9/13 = 0.692.
        // Lowercase with ascenders but no descenders: boxed at 0.778 of its real height.
        let lower: Vec<Line> = (0..3).map(|_| line(13.0, "insertions deletions modified moved added")).collect();
        let (s2, _, shape2) = shape_scale(&lower).unwrap();
        assert_eq!(shape2, Shape::Text);
        assert!((s2 - 9.0 * 0.778 / 13.0).abs() < 1e-6, "{s2}");
    }

    #[test]
    fn letter_class_sets_the_box_ratio() {
        let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(text_box_ratio(&w("height gauge")), 1.0);
        assert_eq!(text_box_ratio(&w("added removed")), 0.778);
        assert_eq!(text_box_ratio(&w("mono excess")), 0.556);
        assert_eq!(text_box_ratio(&w("move on, now")), 1.0, "a comma may reach below the baseline");
        assert_eq!(text_box_ratio(&w("return")), 0.778, "t reaches above x-height");
        assert_eq!(text_box_ratio(&w("name = \"raw\"")), 0.778, "quotes reach above x-height");
        assert_eq!(text_box_ratio(&w("join main")), 1.0, "j drops below the baseline");
        assert_eq!(text_box_ratio(&w("façade")), 1.0, "a cedilla drops below");
        assert_eq!(Shape::Caps.ocr_ratio(&w("FILES (3), QUEUED")), 1.45);
        assert_eq!(Shape::Caps.ocr_ratio(&w("FILES SAVED")), 0.90);
        assert_eq!(Shape::Caps.ocr_ratio(&w("FILES QUEUED")), 1.45, "Q's tail drops below the baseline");
        assert_eq!(Shape::Caps.ocr_ratio(&w("JOBS")), 1.45, "J drops below the baseline in some fonts");
        assert_eq!(text_box_ratio(&w("Quit added")), 1.0);
        assert_eq!(Shape::Digits.ocr_ratio(&w("1,234")), 1.45);
        assert_eq!(Shape::Caps.ocr_ratio(&w("A EVENT_TYPE")), 1.2, "an underscore alone sits only ~2 rows under the baseline");
        assert_eq!(Shape::Caps.ocr_ratio(&w("SOURCE_CODE")), 1.2);
        assert_eq!(Shape::Caps.ocr_ratio(&w("EVENT_DATETIME)")), 1.45, "a bracket keeps 1.45");
        assert_eq!(Shape::Caps.ocr_ratio(&w("QUEUED_ITEMS")), 1.45, "Q plus underscore is 1.45");
        assert_eq!(Shape::Caps.ocr_ratio(&w("JOB_ID")), 1.45);
        assert_eq!(Shape::Caps.ocr_ratio(&w("LOAN, EVENT_TYPE")), 1.45, "a comma plus underscore is 1.45");
    }

    #[test]
    fn short_x_height_labels_do_not_hide_taller_text() {
        // Review scenario: 12 px boxes of x-height-only words (real ~21.6 px) next to
        // 14 px full-height lines. The 14 px lines are the real smallest text.
        let mut lines: Vec<Line> = (0..3).map(|_| line(12.0, "someone ran over some rows")).collect();
        lines.extend((0..10).map(|_| line(14.0, "height gauge filtering")));
        let (s, small, shape) = shape_scale(&lines).unwrap();
        assert_eq!(shape, Shape::Text);
        assert!((small.h - 14.0).abs() < 1e-3, "{}", small.h);
        assert!((s - 9.0 / 14.0).abs() < 1e-6, "{s}");
    }

    #[test]
    fn a_lone_short_label_does_not_pin_its_group() {
        // A 3-letter tab title at 13 px just below a real group of 15 px labels.
        let lines = vec![line(13.0, "DEV"), line(15.0, "INSERTIONS DELETIONS MODIFIED MOVED")];
        let (_, small, shape) = shape_scale(&lines).unwrap();
        assert_eq!(shape, Shape::Caps);
        assert!((small.h - 15.0 / 0.9).abs() < 1e-3);
        // With real content at 13 px, 13 px sets it.
        let lines = vec![line(13.0, "STATUS READY BRANCH MAIN"), line(15.0, "INSERTIONS DELETIONS MODIFIED MOVED")];
        assert!((shape_scale(&lines).unwrap().1.h - 13.0 / 0.9).abs() < 1e-3);
    }

    #[test]
    fn repeated_icon_badges_do_not_set_the_scale() {
        let mut lines: Vec<Line> = (0..30).map(|_| line(11.0, "SQL")).collect();
        lines.extend((0..10).map(|_| line(19.0, "BASE TABLE OBJECT_TYPE")));
        let (_, small, _) = shape_scale(&lines).unwrap();
        assert!((small.h - 19.0 / 1.45).abs() < 1e-3, "{}", small.h);
        assert_eq!(small.all_lines, 40);
        // Four copies is under the threshold: they still count.
        let mut few: Vec<Line> = (0..4).map(|_| line(11.0, "SQL")).collect();
        few.extend((0..4).map(|_| line(11.0, "SQL FILE")));
        few.push(line(19.0, "BASE TABLE OBJECT_TYPE"));
        assert!((shape_scale(&few).unwrap().1.h - 11.0 / 1.45).abs() < 1e-3); // Q stretches the box
    }

    #[test]
    fn distinct_short_numbers_and_repeated_phrases_still_count() {
        let mut nums: Vec<Line> = (1..28).map(|n| line(10.0, &n.to_string())).collect();
        nums.push(line(30.0, "body text of the document here"));
        assert_eq!(shape_scale(&nums).unwrap().1.h, 10.0);
        // A repeated multi-word small line is real text.
        let mut rep: Vec<Line> = (0..8).map(|_| line(11.0, "SQL FILE TYPE")).collect();
        rep.push(line(30.0, "body text of the document here"));
        assert_eq!(repeated_badges(&rep).len(), 9);
    }

    #[test]
    fn a_repeated_status_column_is_real_text_not_a_badge() {
        // A small-font column ("VIEW" on 20 rows, 11 px box = 12.2 real, Caps) beside 30 px
        // body text is the page's smallest text: it must set the scale, not be dropped.
        let mut lines: Vec<Line> = (0..20).map(|_| line(11.0, "VIEW")).collect();
        lines.extend((0..10).map(|_| line(30.0, "body text of the document here")));
        let (s, small, _) = shape_scale(&lines).unwrap();
        assert!((small.h - 11.0 / 0.9).abs() < 1e-3, "{}", small.h);
        assert!((s - 7.0 * 0.9 / 11.0).abs() < 1e-6, "{s}");
        // Same for a lowercase column, and badges that are the only text are kept.
        let mut nulls: Vec<Line> = (0..20).map(|_| line(12.0, "null")).collect();
        nulls.extend((0..10).map(|_| line(30.0, "body text of the document here")));
        assert!(shape_scale(&nulls).unwrap().1.h < 20.0);
        let only: Vec<Line> = (0..20).map(|_| line(8.0, "SQL")).collect();
        assert_eq!(repeated_badges(&only).len(), 20, "nothing else to read: keep them");
    }

    #[test]
    fn badge_rule_ignores_line_order_and_handles_two_words_and_the_size_edge() {
        let body = || (0..10).map(|_| line(19.0, "BASE TABLE OBJECT_TYPE"));
        let mut lines: Vec<Line> = (0..30).map(|_| line(11.0, "SQL")).collect();
        lines.extend((0..6).map(|_| line(11.0, "SQM")));
        lines.extend(body());
        let a = repeated_badges(&lines).len();
        lines.reverse();
        assert_eq!(a, 10, "two badge words, both icon-sized, both dropped");
        assert_eq!(repeated_badges(&lines).len(), a, "order must not matter");
        // The 0.6 edge: same shape, badge exactly 0.6 of the other text is still a badge.
        let mut edge: Vec<Line> = (0..5).map(|_| line(6.0, "SQL")).collect();
        edge.extend((0..10).map(|_| line(10.0, "BASE TABLE OBJECT_TYPE")));
        assert_eq!(repeated_badges(&edge).len(), 10, "exactly 0.6 counts as icon-sized");
        // Case variants and trailing punctuation are different words, so they do not pool.
        let mut mixed: Vec<Line> = (0..3).map(|_| line(11.0, "SQL")).collect();
        mixed.extend((0..3).map(|_| line(11.0, "sql")));
        mixed.extend((0..10).map(|_| line(19.0, "BASE TABLE OBJECT_TYPE")));
        assert_eq!(repeated_badges(&mixed).len(), 16);
    }

    /// A line from (word, height) pairs laid out left to right from `x`, 11 px apart.
    fn boxed(y: f32, x: f32, words: &[(&str, f32)]) -> Line {
        let mut x = x;
        let (t, wr): (Vec<String>, Vec<_>) = words
            .iter()
            .map(|(w, h)| {
                let r = (x, y, 8.0 * w.len() as f32, *h);
                x += r.2 + 11.0;
                (w.to_string(), r)
            })
            .unzip();
        Line::from_words(t, wr)
    }

    #[test]
    fn a_glued_badge_column_splits_and_the_badge_is_dropped() {
        // 8 rows of an icon badge "SQL" (11 px box) glued to "ao" (14 px), then real names.
        let mut lines: Vec<Line> = (0..8).map(|i| boxed(100.0 + 48.0 * i as f32, 225.0, &[("SQL", 11.0), ("ao", 14.0)])).collect();
        lines.extend((0..8).map(|i| boxed(600.0 + 48.0 * i as f32, 300.0, &[("file-0x_name-here", 23.0)])));
        let split = split_glued_badges(lines);
        assert_eq!(split.len(), 24, "8 glued lines became 16, the 8 names stay");
        assert!(split.iter().any(|l| l.words == ["SQL"] && l.h == 11.0));
        assert!(split.iter().any(|l| l.words == ["ao"] && l.h == 14.0 && l.rect.0 == 260.0));
        // The badge rule now sees 8 one-word "SQL" lines; icon-sized (11/1.45 = 7.6 px real).
        let kept = repeated_badges(&split);
        assert!(!kept.iter().any(|l| l.words == ["SQL"]));
        assert_eq!(kept.len(), 16);
    }

    #[test]
    fn ordinary_prose_with_mixed_word_heights_is_not_split() {
        // x-height-only "no" (13) beside "customer," (23): 0.57, far below the badge pairs.
        let firsts = ["no", "by", "or", "an", "of", "to", "as", "id", "is", "in"];
        let lines: Vec<Line> = firsts.iter().enumerate().map(|(i, w)| boxed(100.0 + 30.0 * i as f32, 40.0, &[(w, 13.0), ("customer,", 23.0), ("id", 19.0), ("only:", 23.0)])).collect();
        assert_eq!(split_glued_badges(lines).len(), 10, "10 different short first words at one x: prose, not a badge column");
    }

    #[test]
    fn small_words_alone_and_one_off_glue_are_untouched() {
        // A one-off "A EVENT_TYPE" (no repetition) and a line of only small words stay whole.
        let lines = vec![boxed(10.0, 1603.0, &[("A", 16.0), ("EVENT_TYPE", 18.0)]), boxed(50.0, 20.0, &[("a", 9.0), ("b", 9.0), ("c", 9.0)])];
        assert_eq!(split_glued_badges(lines).len(), 2);
        // Equal-height repeated first words (a real status column) do not split either.
        let col: Vec<Line> = (0..8).map(|i| boxed(10.0 * i as f32, 20.0, &[("OK", 14.0), ("loaded", 14.0)])).collect();
        assert_eq!(split_glued_badges(col).len(), 8);
    }

    #[test]
    fn a_repeated_table_lead_word_that_is_real_text_is_split_but_never_dropped() {
        // "No 12 items", "OK done", "Mr Smith", "ID 1234": same word, same x, 5 rows each,
        // lead slightly smaller than the rest. It may split, but the badge rule must keep it
        // (real text size), and the remainder keeps the full line height.
        for (lead, rest) in [("No", &[("12", 19.0), ("items", 20.0)][..]), ("OK", &[("done", 20.0)][..]), ("Mr", &[("Smith", 20.0)][..]), ("ID", &[("1234", 20.0)][..])] {
            let rows: Vec<Line> = (0..6).map(|i| boxed(30.0 * i as f32, 40.0, &[&[(lead, 17.0)][..], rest].concat())).collect();
            let split = split_glued_badges(rows.clone());
            assert!(split.len() == 6 || split.len() == 12, "{lead}");
            assert!(split.iter().filter(|l| l.words[0] != lead).all(|l| l.h == 20.0), "remainder keeps the line height: {lead}");
            assert_eq!(repeated_badges(&split).len(), split.len(), "nothing real is dropped: {lead}");
        }
    }

    #[test]
    fn split_needs_five_rows_within_three_px_and_ignores_order_and_mid_line_words() {
        let glued = |i: usize, x: f32| boxed(30.0 * i as f32, x, &[("SQL", 11.0), ("ao", 14.0)]);
        let n = |xs: &[f32]| split_glued_badges(xs.iter().enumerate().map(|(i, &x)| glued(i, x)).collect()).len();
        assert_eq!(n(&[225.0, 226.0, 227.0, 228.0, 225.0]), 10, "5 rows within 3 px split");
        assert_eq!(n(&[225.0, 226.0, 227.0, 228.0]), 4, "4 rows do not");
        assert_eq!(n(&[225.0, 225.0, 225.0, 225.0, 229.0]), 5, "a fifth row 4 px away does not count (all stay whole)");
        let mut rows: Vec<Line> = (0..5).map(|i| glued(i, 225.0)).collect();
        rows.push(boxed(500.0, 100.0, &[("name", 20.0), ("SQL", 11.0), ("ev", 20.0)]));
        let a = split_glued_badges(rows.clone());
        rows.reverse();
        assert_eq!(a.len(), 11, "the mid-line SQL stays inside its line");
        assert_eq!(split_glued_badges(rows).len(), a.len());
    }

    /// A tab-bar style lone badge plus ordinary body text, for the pooled-count tests.
    fn tab_badge_and_body(extra: Vec<Line>) -> Vec<Line> {
        let mut lines = vec![boxed(10.0, 900.0, &[("SQL", 11.0)])];
        lines.extend(extra);
        lines.extend((0..8).map(|i| boxed(600.0 + 48.0 * i as f32, 300.0, &[("file-0x_name-here", 23.0)])));
        lines
    }

    fn glued_rows(n: usize) -> Vec<Line> {
        (0..n).map(|i| boxed(100.0 + 48.0 * i as f32, 225.0, &[("SQL", 11.0), ("ao", 14.0)])).collect()
    }

    fn has_lone_sql(lines: &[Line]) -> bool {
        lines.iter().any(|l| l.words == ["SQL"])
    }

    #[test]
    fn a_lone_tab_badge_is_pooled_with_four_glued_tree_rows() {
        // One lone badge elsewhere plus 4 glued rows: neither rule alone reaches 5.
        let lines = tab_badge_and_body(glued_rows(4));
        assert_eq!(split_glued_badges(lines.clone()).len(), lines.len(), "4 glued rows alone do not split");
        let kept = repeated_badges(&lines);
        assert!(!has_lone_sql(&kept), "the lone badge is dropped");
        assert_eq!(kept.len(), lines.len() - 1, "only the lone badge goes");
    }

    #[test]
    fn lone_lines_at_the_column_x_count_toward_the_glue_split() {
        // 3 glued rows + 2 lone badges at the same x = 5 in the column: the glued rows split.
        let mut lines = glued_rows(3);
        lines.extend((0..2).map(|i| boxed(400.0 + 48.0 * i as f32, 225.0, &[("SQL", 11.0)])));
        assert_eq!(split_glued_badges(lines).len(), 8, "3 glued became 6, 2 lone stay");
    }

    #[test]
    fn mid_line_occurrences_do_not_pool() {
        let tabs = (0..4).map(|i| boxed(10.0 + 40.0 * i as f32, 100.0, &[("name-one.sql", 20.0), ("SQL", 11.0), ("name-two.sql", 20.0)])).collect();
        let lines = tab_badge_and_body(tabs);
        assert_eq!(repeated_badges(&lines).len(), lines.len());
    }

    #[test]
    fn a_legend_of_small_tags_is_kept_when_the_tags_are_also_mid_line_pills() {
        let tags = ["BUG", "TASK", "EPIC", "DONE", "TODO", "WIP", "HOLD", "SPEC"];
        let mut lines: Vec<Line> = tags.iter().enumerate().map(|(i, t)| boxed(10.0 + 20.0 * i as f32, 900.0, &[(t, 7.0)])).collect();
        for (k, t) in tags.iter().enumerate() {
            lines.extend((0..4).map(|i| boxed(200.0 + 200.0 * k as f32 + 40.0 * i as f32, 100.0, &[("row-name", 22.0), (t, 7.0), ("row-more", 22.0)])));
        }
        lines.extend(body_lines());
        assert_eq!(repeated_badges(&lines).len(), lines.len());
    }

    #[test]
    fn a_first_word_as_tall_as_its_row_does_not_pool() {
        let mut lines = vec![boxed(10.0, 900.0, &[("SQL", 11.0)])];
        lines.extend((0..4).map(|i| boxed(60.0 + 40.0 * i as f32, 100.0, &[("SQL", 11.0), ("ab", 12.0)])));
        lines.extend(body_lines());
        assert_eq!(repeated_badges(&lines).len(), lines.len());
    }

    #[test]
    fn a_word_on_only_four_lines_in_total_is_kept() {
        let lines = tab_badge_and_body(glued_rows(3));
        assert_eq!(repeated_badges(&lines).len(), lines.len());
        let tabs = (0..3).map(|i| boxed(10.0 + 40.0 * i as f32, 100.0, &[("a-name.sql", 20.0), ("SQL", 11.0), ("b-name.sql", 20.0)])).collect();
        let lines = tab_badge_and_body(tabs);
        assert_eq!(repeated_badges(&lines).len(), lines.len());
    }

    #[test]
    fn a_pooled_short_word_at_normal_text_height_is_still_real_text() {
        // "OK" at body height on 1 lone line + 5 mid-line rows: pooled count is 6, but the
        // lone one is not icon-sized, so it stays.
        let mut lines = vec![boxed(10.0, 900.0, &[("OK", 21.0)])];
        lines.extend((0..5).map(|i| boxed(60.0 + 40.0 * i as f32, 100.0, &[("OK", 17.0), ("row-name", 22.0), ("row-more", 22.0)])));
        assert_eq!(repeated_badges(&lines).len(), lines.len());
    }

    #[test]
    fn a_different_case_variant_does_not_pool() {
        let tabs = (0..4).map(|i| boxed(10.0 + 40.0 * i as f32, 100.0, &[("sql", 11.0), ("name-one.sql", 20.0), ("name-two.sql", 20.0)])).collect();
        let lines = tab_badge_and_body(tabs);
        assert_eq!(repeated_badges(&lines).len(), lines.len(), "lowercase sql lines are another word");
    }

    #[test]
    fn a_common_word_at_text_height_mid_line_does_not_pool() {
        // The false-drop guard: "ID" at the same height as its neighbours is real text, so
        // 5 such lines plus one tiny lone "ID" do not reach the count.
        let mut lines = vec![boxed(10.0, 900.0, &[("ID", 11.0)])];
        lines.extend((0..5).map(|i| boxed(60.0 + 40.0 * i as f32, 100.0, &[("ID", 21.0), ("row-name", 22.0), ("row-more", 22.0)])));
        lines.extend((0..8).map(|i| boxed(600.0 + 48.0 * i as f32, 300.0, &[("file-0x_name-here", 23.0)])));
        assert_eq!(repeated_badges(&lines).len(), lines.len());
    }

    fn body_lines() -> Vec<Line> {
        (0..8).map(|i| boxed(600.0 + 48.0 * i as f32, 300.0, &[("file-0x_name-here", 23.0)])).collect()
    }

    #[test]
    fn a_tiny_lone_word_is_kept_when_its_mid_line_twins_are_text_sized() {
        let mut lines = vec![boxed(10.0, 900.0, &[("or", 5.0)])];
        lines.extend((0..5).map(|i| boxed(60.0 + 40.0 * i as f32, 100.0, &[("or", 13.0), ("row-name", 22.0), ("row-more", 22.0)])));
        lines.extend(body_lines());
        assert_eq!(repeated_badges(&lines).len(), lines.len());
        let mut caps = vec![boxed(10.0, 900.0, &[("ID", 7.0)])];
        caps.extend((0..5).map(|i| boxed(60.0 + 40.0 * i as f32, 100.0, &[("ID", 16.0), ("query_type", 21.0)])));
        caps.extend(body_lines());
        assert_eq!(repeated_badges(&caps).len(), caps.len());
    }

    #[test]
    fn a_badge_within_a_quarter_of_its_twins_still_pools() {
        let mut lines = vec![boxed(10.0, 900.0, &[("SQL", 9.0)])];
        lines.extend(glued_rows(4));
        lines.extend(body_lines());
        let kept = repeated_badges(&lines);
        assert!(!has_lone_sql(&kept));
        assert_eq!(kept.len(), lines.len() - 1);
    }

    #[test]
    fn a_first_word_counts_once_however_often_the_line_repeats_it() {
        let mut lines = vec![boxed(10.0, 900.0, &[("SQL", 11.0)])];
        lines.extend((0..2).map(|i| boxed(60.0 + 40.0 * i as f32, 100.0, &[("SQL", 11.0), ("name-one.sql", 20.0), ("SQL", 11.0), ("name-two.sql", 20.0)])));
        lines.extend(body_lines());
        assert_eq!(repeated_badges(&lines).len(), lines.len(), "3 lines in all, under 5");
    }

    /// A frame of `bg` with `fg` rectangles (x, y, w, h).
    fn glyph_frame(w: u32, h: u32, bg: [u8; 3], fg: [u8; 3], rects: &[(u32, u32, u32, u32)]) -> Frame {
        let mut rgb: Vec<u8> = (0..w * h).flat_map(|_| bg).collect();
        for &(rx, ry, rw, rh) in rects {
            for y in ry..(ry + rh).min(h) {
                for x in rx..(rx + rw).min(w) {
                    let i = (y * w + x) as usize * 3;
                    rgb[i..i + 3].copy_from_slice(&fg);
                }
            }
        }
        Frame { w, h, rgb }
    }

    /// 8 letters (two 3 px stems and a top bar) on rows 4..20, a comma hanging to row 24
    /// and a bracket from row 0.
    fn letters(extra: &[(u32, u32, u32, u32)]) -> Vec<(u32, u32, u32, u32)> {
        let mut r = vec![(100, 0, 2, 24), (110, 20, 2, 4)];
        for i in 0..8 {
            let x = 4 + 14 * i;
            r.extend([(x, 4, 3, 16), (x + 7, 4, 3, 16), (x, 4, 10, 1)]);
        }
        r.extend_from_slice(extra);
        r
    }

    #[test]
    fn ink_height_is_the_capitals_not_the_commas_and_brackets() {
        let whole = (0.0, 0.0, 120.0, 40.0);
        let f = glyph_frame(120, 40, [255; 3], [20; 3], &letters(&[]));
        assert_eq!(ink_height(&f, whole), Some(16.0));
        // An underscore two rows under the baseline, between letters.
        let f = glyph_frame(120, 40, [255; 3], [20; 3], &letters(&[(14, 22, 10, 2)]));
        assert_eq!(ink_height(&f, whole), Some(16.0));
        // Light on dark gives the same.
        let f = glyph_frame(120, 40, [20; 3], [255; 3], &letters(&[(14, 22, 10, 2)]));
        assert_eq!(ink_height(&f, whole), Some(16.0));
    }

    #[test]
    fn ink_height_refuses_a_highlight_a_fill_and_an_inverted_word() {
        // Letters 16 rows tall (rows 4..20) in a 24 row rect, with a comma below.
        let base = || letters(&[]);
        let whole = (0.0, 0.0, 120.0, 24.0);
        let with = |extra: (u32, u32, u32, u32), fg: [u8; 3]| {
            let mut f = glyph_frame(120, 24, [255; 3], [20; 3], &base());
            let g = glyph_frame(120, 24, [255; 3], fg, &[extra]);
            for y in extra.1..extra.1 + extra.3 {
                for x in extra.0..extra.0 + extra.2 {
                    let i = (y * 120 + x) as usize * 3;
                    f.rgb[i..i + 3].copy_from_slice(&g.rgb[i..i + 3]);
                }
            }
            f
        };
        assert_eq!(ink_height(&with((0, 0, 40, 24), [255, 230, 0]), whole), None, "highlight over a third of the width (thick letters: the colour shifts the median background)");
        assert_eq!(ink_height(&with((0, 0, 72, 24), [60, 120, 255]), whole), None, "fill band over 60% of the width");
        // Inverted word: a dark block with its letters knocked out in the background colour.
        let mut inv = with((28, 0, 44, 24), [20, 20, 20]);
        for (x, y, w, h) in [(32, 4, 3, 16), (39, 4, 3, 16), (32, 4, 10, 1), (46, 4, 3, 16), (53, 4, 3, 16), (46, 4, 10, 1), (60, 4, 3, 16), (67, 4, 3, 16), (60, 4, 10, 1)] {
            for yy in y..y + h {
                for xx in x..x + w {
                    let i = (yy * 120 + xx) as usize * 3;
                    inv.rgb[i..i + 3].copy_from_slice(&[255; 3]);
                }
            }
        }
        assert_eq!(ink_height(&inv, whole), Some(16.0), "an inverted word, full height");
    }

    /// Thin capitals (2 px stems, 14 apart, rows 4..20) and a comma to row 24, in a 24 row rect.
    fn thin_letters() -> Vec<(u32, u32, u32, u32)> {
        let mut r = vec![(110, 20, 2, 4)];
        r.extend((0..8).map(|i| (4 + 14 * i, 4, 2, 16)));
        r
    }

    #[test]
    fn wide_ink_is_not_a_letter() {
        let whole = (0.0, 0.0, 120.0, 24.0);
        // Review 2: a highlight over ~40% of the width, rows 2..22, behind the letters.
        let mut r = vec![(0, 2, 48, 20)];
        r.extend(thin_letters());
        let mut f = glyph_frame(120, 24, [255; 3], [20; 3], &r);
        for y in 2..22 {
            for x in 0..48 {
                let i = (y * 120 + x) as usize * 3;
                if f.rgb[i] == 255 {
                    f.rgb[i..i + 3].copy_from_slice(&[255, 230, 0]);
                }
            }
        }
        // Only the highlight's runs are wider than the rect is tall; the letters on it join its run.
        assert_eq!(ink_height(&f, whole), Some(16.0), "highlight band");
        // A full-width 2 px underline touching the baseline.
        let mut r = thin_letters();
        r.push((0, 20, 120, 2));
        assert_eq!(ink_height(&glyph_frame(120, 24, [255; 3], [20; 3], &r), whole), Some(16.0), "underline");
        // A vertical gradient (4 levels per row) behind the letters.
        let mut g = glyph_frame(120, 24, [255; 3], [20; 3], &thin_letters());
        for y in 0..24u32 {
            for x in 0..120u32 {
                let i = (y * 120 + x) as usize * 3;
                if g.rgb[i] == 255 {
                    g.rgb[i..i + 3].copy_from_slice(&[(255 - 4 * y) as u8; 3]);
                }
            }
        }
        assert!(ink_height(&g, whole).is_none_or(|h| h <= 16.0), "gradient: {:?}", ink_height(&g, whole));
    }

    #[test]
    fn measured_ink_skips_short_words() {
        let f = glyph_frame(120, 24, [255; 3], [20; 3], &thin_letters());
        let rect = (0.0, 0.0, 120.0, 24.0);
        assert_eq!(ink_height(&f, rect), Some(16.0));
        let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(measured_ink(&f, &w("A,B"), &[rect]), None);
        assert_eq!(measured_ink(&f, &w("ORDER_TOTAL,"), &[rect]), Some(16.0));
    }

    /// Three words of five 1 px capitals, 16 rows tall, 50 px apart, a comma after the last,
    /// plus extra rectangles; returns the frame and the three word boxes.
    fn three_words(extra: &[(u32, u32, u32, u32)], first_shift: u32) -> (Frame, Vec<(f32, f32, f32, f32)>) {
        let mut r = vec![(140, 20, 2, 4)];
        for k in 0..3u32 {
            let shift = if k == 0 { first_shift } else { 0 };
            r.extend((0..5).map(|j| (50 * k + shift + 4 + 6 * j, 4, 1, 16)));
        }
        r.extend_from_slice(extra);
        let wr = (0..3).map(|k| (50.0 * k as f32, 0.0, 50.0, 24.0)).collect();
        (glyph_frame(150, 24, [255; 3], [20; 3], &r), wr)
    }

    fn words3() -> Vec<String> {
        ["ORDER", "TOTAL", "SHIPS,"].map(String::from).to_vec()
    }

    #[test]
    fn a_cursor_or_an_icon_in_one_word_is_outvoted() {
        // A block cursor 10 px wide, 20 px tall, beside the middle word's letters.
        let (f, wr) = three_words(&[(50 + 34, 2, 10, 20)], 0);
        assert_eq!(ink_height(&f, wr[1]), Some(20.0), "the cursor word alone reads tall");
        assert_eq!(line_ink(&f, &words3(), &wr), Some(16.0));
        // A checkbox outline 18 px square inside the first word's rect, before its letters.
        let boxed = [(0, 3, 18, 1), (0, 20, 18, 1), (0, 3, 1, 18), (17, 3, 1, 18)];
        let (f, wr) = three_words(&boxed, 20);
        assert_eq!(ink_height(&f, wr[0]), Some(18.0), "the checkbox word alone reads tall");
        assert_eq!(line_ink(&f, &words3(), &wr), Some(16.0));
        // The known limit: a one-word line has no other word to outvote the cursor.
        let (f, wr) = three_words(&[(50 + 34, 2, 10, 20)], 0);
        assert_eq!(line_ink(&f, &words3()[1..2], &wr[1..2]), Some(20.0));
    }

    #[test]
    fn line_ink_takes_the_lower_median_of_the_words_that_can_be_measured() {
        // Words 40 px wide: a bar of rows `h` tall per word, so each word reads h.
        let build = |hs: &[u32]| {
            let mut r = vec![];
            for (k, &h) in hs.iter().enumerate() {
                let x = 40 * k as u32;
                r.extend((0..5).map(|j| (x + 4 + 6 * j, 4, 1, h)));
            }
            let wr: Vec<_> = (0..hs.len()).map(|k| (40.0 * k as f32, 0.0, 40.0, 30.0)).collect();
            (glyph_frame(40 * hs.len() as u32, 30, [255; 3], [20; 3], &r), wr)
        };
        let w = |n: usize| vec!["ABC".to_string(); n];
        let (f, wr) = build(&[16, 18]);
        assert_eq!(line_ink(&f, &w(2), &wr), Some(16.0));
        let (f, wr) = build(&[16, 18, 16, 18]);
        assert_eq!(line_ink(&f, &w(4), &wr), Some(16.0));
        // A 1-letter word that would read 25 is skipped.
        let (f, wr) = build(&[16, 25]);
        let words = vec!["ABC".to_string(), "A".to_string()];
        assert_eq!(line_ink(&f, &words, &wr), Some(16.0));
        assert_eq!(line_ink(&f, &w(1), &wr), None, "mismatched lengths");
        assert_eq!(line_ink(&f, &["A".to_string(), "B".to_string()], &wr), None, "nothing measurable");
    }

    #[test]
    fn a_framed_icon_word_doesnt_lend_its_reading_to_the_rest() {
        // A short low word "SQL" (8 rows) in a box, then a long Caps name with a bracket (16 rows).
        let mut r: Vec<(u32, u32, u32, u32)> = (0..3).map(|j| (4 + 6 * j, 8, 1, 8)).collect();
        r.extend((0..8).map(|j| (60 + 4 + 6 * j, 4, 1, 16)));
        let f = glyph_frame(130, 24, [255; 3], [20; 3], &r);
        let wr = vec![(0.0, 0.0, 40.0, 24.0), (60.0, 0.0, 70.0, 24.0)];
        let w = words(&["SQL", "ORDER_ITEMS(V1)"]);
        assert_eq!(line_ink_without_icon(&f, &w, &wr, false), Some(8.0), "unframed: the lower median");
        assert_eq!(line_ink_without_icon(&f, &w, &wr, true), Some(16.0), "framed: the rest only");
    }

    #[test]
    fn a_plain_word_reads_its_own_height() {
        let (f, wr) = three_words(&[], 0);
        assert_eq!(ink_height(&f, wr[0]), Some(16.0));
    }

    #[test]
    fn ink_height_is_none_without_contrast_or_rows() {
        let flat = glyph_frame(120, 40, [200; 3], [200; 3], &[]);
        assert_eq!(ink_height(&flat, (0.0, 0.0, 120.0, 40.0)), None);
        let f = glyph_frame(120, 40, [255; 3], [20; 3], &letters(&[]));
        assert_eq!(ink_height(&f, (0.0, 4.0, 120.0, 2.0)), None);
    }

    #[test]
    fn real_uses_the_ink_for_stretched_lines_only_and_clamps_it() {
        let mut l = line(21.0, "ORDER_TOTAL, SHIP_DATE");
        assert!((l.real() - 21.0 / 1.45).abs() < 1e-9, "no ink: today's estimate");
        l.ink = Some(17.0);
        assert!((l.real() - 17.0 / 0.9).abs() < 1e-9);
        l.ink = Some(40.0);
        assert!((l.real() - 21.0 / 0.9).abs() < 1e-9, "garbage high is capped at box / plain");
        l.ink = Some(20.0);
        assert!((l.real() - 20.0 / 0.9).abs() < 1e-9, "a reading near the box is kept, not distrusted");
        let mut c = line(20.0, "ORDER_TOTAL, SHIP_DATE");
        c.ink = Some(18.0);
        assert!((c.real() - 20.0).abs() < 1e-9, "min(20.0, 20.2)");
        l.ink = Some(5.0);
        assert!((l.real() - 21.0 / 1.45).abs() < 1e-9, "garbage low clamps to today's estimate");
        let mut plain = line(18.0, "PLAIN CAPS");
        plain.ink = Some(10.0);
        assert!((plain.real() - 18.0 / 0.9).abs() < 1e-9, "plain caps ignore the ink");
        let mut text = line(20.0, "some text, here");
        text.ink = Some(10.0);
        assert_eq!(text.real(), 20.0 / text_box_ratio(&text.words));
    }

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    fn with_ink(w: &[&str], h: f32, ink: Option<f32>) -> Line {
        Line { words: words(w), h, ink, ..line(h, "X") }
    }

    #[test]
    fn a_tight_box_keeps_the_ink_reading() {
        let w = ["'ALPHA_BETA", "GAMMA'", ";"];
        for h in [18.0, 21.0] {
            assert!((with_ink(&w, h, Some(17.0)).real() - 17.0 / 0.90).abs() < 1e-9, "h {h}");
        }
    }

    #[test]
    fn an_ink_reading_is_held_inside_the_box_and_the_guess() {
        let w = ["'ALPHA_BETA", "GAMMA'", ";"];
        assert!((with_ink(&w, 18.0, Some(30.0)).real() - 18.0 / 0.90).abs() < 1e-9);
        assert!((with_ink(&w, 18.0, Some(5.0)).real() - 18.0 / 1.45).abs() < 1e-9);
        assert!((with_ink(&["12/31/2026", "10:15"], 20.0, Some(17.0)).real() - 17.0).abs() < 1e-9, "digits");
    }

    fn framed_line(w: &[&str], aligned: bool) -> Line {
        let wr = (0..w.len()).map(|i| (10.0 * i as f32, 5.0, 8.0, 6.0 + 3.0 * i as f32)).collect();
        let mut l = Line::from_words(words(w), wr);
        if !aligned {
            l.wr.clear();
        }
        l.ink = Some(7.0);
        l.framed = true;
        l
    }

    #[test]
    fn drop_framed_removes_icon_words_only() {
        assert!(drop_framed(vec![framed_line(&["SQL"], true)]).is_empty());
        let out = drop_framed(vec![framed_line(&["SQL", "orders", "table"], true)]);
        assert_eq!(out.len(), 1);
        let l = &out[0];
        assert_eq!(l.words, words(&["orders", "table"]));
        assert_eq!(l.h, 12.0, "tallest remaining word");
        assert_eq!(l.rect, (10.0, 5.0, 18.0, 12.0), "union of the rest");
        assert_eq!(l.ink, Some(7.0));
        assert!(!l.framed);
        let plain = line(14.0, "SQL orders");
        let out = drop_framed(vec![plain]);
        assert_eq!(out[0].words, words(&["SQL", "orders"]));
        let out = drop_framed(vec![framed_line(&["SQL", "orders"], false)]);
        assert_eq!(out[0].words, words(&["orders"]));
        assert!(out[0].wr.is_empty() && !out[0].framed && out[0].ink == Some(7.0));
    }

    #[test]
    fn guessed_marks_unmeasured_stretched_lines() {
        assert!(with_ink(&["(ABC)"], 14.0, None).guessed());
        assert!(!with_ink(&["(ABC)"], 14.0, Some(12.0)).guessed());
        assert!(!with_ink(&["ABC"], 14.0, None).guessed());
        assert!(!with_ink(&["(abc)"], 14.0, None).guessed());
    }

    #[test]
    fn a_reading_below_the_floor_is_a_guess() {
        // Box 18 over 1.45 is 12.4 px; ink 8 over 0.9 is 8.9 px, below it: it measured something else.
        let w = ["ORDER_ITEMS(V1)"];
        assert!(with_ink(&w, 18.0, Some(8.0)).guessed());
        assert!(!with_ink(&w, 18.0, Some(17.0)).guessed());
        assert!((with_ink(&w, 18.0, Some(8.0)).real() - 18.0 / 1.45).abs() < 1e-9, "real() is the floor");
    }

    #[test]
    fn a_text_lines_ink_raises_a_full_height_estimate_within_a_cap() {
        let full: &[&str] = &["select", "name", "from", "orders_x"];
        let real = |w: &[&str], h: f32, ink: Option<f32>| with_ink(w, h, ink).real();
        for (h, ink, want) in [
            (16.0, Some(11.0), 11.0 / 0.556),
            (16.0, Some(12.0), 16.0 / 0.778),
            (16.0, Some(13.0), 16.0),
            (15.0, Some(12.0), 15.0 / 0.778),
            (23.0, Some(13.0), 13.0 / 0.556),
            (23.0, Some(9.0), 23.0),
            (17.0, Some(17.0), 17.0),
            (16.0, None, 16.0),
        ] {
            let got = real(full, h, ink);
            assert!((got - want).abs() < 1e-9, "h {h} ink {ink:?}: {got} != {want}");
        }
        assert!((real(&["some", "more", "rows"], 9.0, Some(9.0)) - 9.0 / 0.556).abs() < 1e-9, "x-height only");
        assert!((real(&["little", "bit"], 14.0, Some(10.0)) - 14.0 / 0.778).abs() < 1e-9, "ascenders only");
        for ink in [None, Some(9.0), Some(11.0)] {
            assert!(!with_ink(full, 16.0, ink).guessed(), "{ink:?}");
        }
    }

    #[test]
    fn text_line_ink_measures_all_lowercase_words_only() {
        // Words 1 and 2 hold 9-row stems, word 3 holds 16-row stems.
        let r: Vec<_> = (0..3u32).flat_map(|w| (0..8).map(move |i| (120 * w + 4 + 14 * i, 4, 2, if w == 2 { 16 } else { 9 }))).collect();
        let f = glyph_frame(360, 24, [255; 3], [20; 3], &r);
        let wr: Vec<_> = (0..3).map(|w| (120.0 * w as f32, 0.0, 120.0, 24.0)).collect();
        assert_eq!(text_line_ink(&f, &words(&["source", "beta,", "Mixed9"]), &wr), Some(9.0));
        assert_eq!(text_line_ink(&f, &words(&["Mixed9"]), &wr[2..]), None);
        assert_eq!(text_line_ink(&f, &words(&["source", "beta"]), &wr), None);
        assert_eq!(text_line_ink(&f, &words(&["full", "Mixed9"]), &wr[..2]), None, "mostly tall letters");
    }

    #[test]
    fn reads_as_x_height_needs_mostly_small_letters() {
        for w in ["select", "orders", "name,", "some"] {
            assert!(reads_as_x_height(w), "{w}");
        }
        for w in ["full", "all", "build_lib", "Mixed", "abc9", "ab", "bit", "jpg", "yyyy", "gpg", "app", "logging", "happy", "[x,y,z]", "**some**"] {
            assert!(!reads_as_x_height(w), "{w}");
        }
    }

    #[test]
    fn reads_as_x_height_answers_the_same_on_a_masked_word() {
        for w in ["select", "orders", "name,", "full", "all", "build_lib", "jumpy", "Mixed", "abc9", "ab", "bit", "éléphant"] {
            assert_eq!(reads_as_x_height(&crate::record::mask(w)), reads_as_x_height(w), "{w}");
        }
    }

    #[test]
    fn a_text_reading_eases_the_scale() {
        let need = |ink: Option<f32>| {
            let mut lines: Vec<Line> = (0..40).map(|_| line(30.0, "body text of the document here")).collect();
            lines.extend((0..6).map(|_| Line { ink, ..line(16.0, "note: see orders_x (new)") }));
            shape_scale(&lines).unwrap().0
        };
        assert!((need(None) - 0.5625).abs() < 0.005, "{}", need(None));
        assert!((need(Some(11.0)) - 0.455).abs() < 0.005, "{}", need(Some(11.0)));
    }

    #[test]
    fn measured_ink_leaves_lowercase_to_record_text_ink() {
        let f = glyph_frame(120, 24, [255; 3], [20; 3], &thin_letters());
        let rect = (0.0, 0.0, 120.0, 24.0);
        assert_eq!(measured_ink(&f, &words(&["ordertotal"]), &[rect]), None);
    }

    #[test]
    fn record_text_ink_reads_the_forty_smallest_lowercase_lines() {
        // thin_letters' 120 px, then two 120 px words of 16-row stems.
        let mut r = thin_letters();
        r.extend((1..3u32).flat_map(|w| (0..8).map(move |i| (120 * w + 4 + 14 * i, 4, 2, 16))));
        let f = glyph_frame(360, 24, [255; 3], [20; 3], &r);
        let rect = (0.0, 0.0, 120.0, 24.0);
        let tall = |x: f32| (x, 0.0, 120.0, 24.0);
        let small = ink_height(&f, rect);
        // 50 full-height lowercase lines with distinct heights 10..59, in a scrambled order.
        let mut lines: Vec<Line> = (0..50u32)
            .map(|i| Line { wr: vec![rect], ..line(10.0 + ((i * 7) % 50) as f32, "order_total") })
            .collect();
        // The smallest one also holds two mixed-case words that draw taller: not measured.
        lines[0] = Line { wr: vec![rect, tall(120.0), tall(240.0)], ..line(10.0, "order_total Mixed Other") };
        lines.push(Line { wr: vec![rect], ..line(5.0, "ORDER_TOTAL,") }); // Caps: left alone
        lines.push(Line { wr: vec![rect], ..line(5.0, "a_bc") }); // under INK_MIN_CHARS
        lines.push(Line { wr: vec![rect], framed: true, ..line(5.0, "order_total") }); // framed
        lines.push(Line { wr: vec![rect], ..line(5.0, "ordertotal") }); // can't be raised
        lines.push(Line { wr: vec![rect, tall(120.0)], ..line(5.0, "Total_x (ABC)") }); // no word to measure
        record_text_ink(&f, &mut lines);
        assert_eq!(lines[0].ink, small, "the lowercase word alone");
        let mut read: Vec<f32> = lines[..50].iter().filter(|l| l.ink.is_some()).map(|l| l.h).collect();
        read.sort_by(f32::total_cmp);
        assert_eq!(read, (10..50).map(|h| h as f32).collect::<Vec<_>>(), "the 40 smallest by h");
        assert!(lines[..50].iter().filter(|l| l.ink.is_some()).all(|l| (3.0..=24.0).contains(&l.ink.unwrap())));
        assert!(lines[50..].iter().all(|l| l.ink.is_none()));
    }

    #[test]
    fn a_small_status_column_is_not_dropped_as_badges() {
        // "N/A" at 14 px is 9.7 px real, over 7 x 1.2 = 8.4: a real small column, kept.
        let mut lines: Vec<Line> = (0..8).map(|_| line(14.0, "N/A")).collect();
        lines.extend((0..20).map(|_| line(30.0, "body text of the document here")));
        assert_eq!(repeated_badges(&lines).iter().filter(|l| l.words[0] == "N/A").count(), 8);
    }

    #[test]
    fn guessed_lines_set_the_scale_only_until_relaxed() {
        let mut lines: Vec<Line> = (0..40).map(|_| line(30.0, "body text of the document here")).collect();
        lines.extend((0..8).map(|_| line(14.0, "(ABC)")));
        let (need, ..) = shape_scale(&lines).unwrap();
        let (relaxed, ..) = shape_scale(&without_guesses(&lines)).unwrap();
        assert!((need - 7.0 / (14.0 / 1.45)).abs() < 0.01, "{need}");
        assert!((relaxed - 0.45).abs() < 0.01, "{relaxed}");
        assert!(relaxed < need);
        let measured: Vec<Line> = (0..3).map(|_| with_ink(&["(ABC)"], 14.0, Some(12.0))).collect();
        let same = without_guesses(&measured);
        assert!(same.iter().all(|l| l.ink == Some(12.0)));
    }

    #[test]
    fn needs_ink_is_for_long_stretched_caps_and_digits() {
        let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(needs_ink(&w("ORDER_TOTAL,")));
        assert!(!needs_ink(&w("SQL")), "3 characters");
        assert!(!needs_ink(&w("PLAIN CAPS")), "not stretched");
        assert!(!needs_ink(&w("some lowercase line, here")));
        assert!(needs_ink(&w("12/08/2026")));
    }

    #[test]
    fn measured_ink_keeps_a_caps_screen_to_one_image() {
        let build = |ink: Option<f32>| {
            let mut lines: Vec<Line> = (0..18).map(|_| line(11.0, "SQL")).collect();
            lines.extend((0..3).map(|_| Line { ink, ..line(18.0, "'ORDER_TOTAL',") }));
            lines.extend((0..18).map(|_| line(20.0, "const file_name = line.split(here)")));
            lines
        };
        let (s, small, _) = shape_scale(&build(Some(16.0))).unwrap();
        assert!(s <= 0.548, "{s}");
        assert!(small.words.iter().all(|w| w != "SQL"), "the badges are dropped");
        let (s, small, _) = shape_scale(&build(None)).unwrap();
        assert!(s > 0.548, "an unmeasured bracketed line still binds the strict scale: {s}");
        // Review 2: the badges are judged against the other text at its plain height, so the
        // guessed line no longer makes them look like text.
        assert!(small.words.iter().all(|w| w != "SQL"), "the badges are dropped");
    }

    #[test]
    fn no_text_gives_none() {
        assert!(smallest_text(&[line(9.0, "ok")]).is_none());
    }

    #[test]
    fn icon_candidate_is_a_short_label() {
        for (w, want) in [("SQL", true), ("SQL:", true), ("ORDERS", false), ("...", false), ("", false)] {
            assert_eq!(icon_candidate(w), want, "{w:?}");
        }
    }

    #[test]
    fn a_line_converts_to_a_record_line_and_back() {
        let l = Line { h: 12.5, words: vec!["AB".into(), "cd".into()], rect: (1.0, 2.0, 3.0, 4.0), wr: vec![(1.0, 2.0, 1.5, 4.0), (2.5, 2.0, 1.5, 3.5)], ink: Some(9.0), framed: true };
        let r = crate::record::RecLine::from(&l);
        assert_eq!((r.h, r.rect, r.ink, r.framed, &r.words, &r.wr), (l.h, l.rect, l.ink, l.framed, &l.words, &l.wr));
        let back = Line::from(&r);
        assert_eq!((back.h, back.rect, back.ink, back.framed, back.words, back.wr), (l.h, l.rect, l.ink, l.framed, l.words, l.wr));
    }

    #[test]
    fn scale_of_drops_framed_icon_words_and_keeps_the_raw_lines() {
        // Six different 4-letter labels at 8 px (none repeats, so the badge rule can't drop
        // them) above 30 px text: only the frame test keeps them from pinning the scale.
        let mut raw: Vec<Line> = ["ABCD", "EFGH", "IKLN", "MOPT", "RSTU", "VWXY"].iter().map(|w| Line { framed: true, ..line(8.0, w) }).collect();
        raw.extend((0..10).map(|_| line(30.0, "body text of the document here")));
        let v = scale_of(raw.clone()).unwrap();
        assert!((v.scale - 9.0 / 30.0).abs() < 1e-6, "{}", v.scale);
        assert_eq!(v.lines.len(), raw.len());
        assert!(v.lines.iter().any(|l| l.framed), "the raw lines come back with their frame flags");
        let unframed: Vec<Line> = raw.into_iter().map(|l| Line { framed: false, ..l }).collect();
        let v = scale_of(unframed).unwrap();
        assert!(v.scale > 0.5, "{} {:?} {}", v.scale, v.shape, v.small.h);
    }
}
