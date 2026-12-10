#![allow(dead_code)] // nothing calls `framed` yet; a later unit wires it and removes this line

//! Icon frame fingerprint (design section 3a): is a short word sitting inside a small
//! file-icon frame? Pure pixel work, no OCR.

use crate::capture::Frame;

/// Same as the ink measurement: below this contrast (0..255) there's no verdict.
const FRAME_CONTRAST_MIN: i32 = 24;
/// A pixel is ink when its difference from the background exceeds this fraction of the strongest.
const FRAME_INK: f32 = 0.3;
/// A row is a bar candidate when ink covers this much of the word's width.
const FRAME_ROW_COVER: f32 = 0.8;
/// Bar must be within this fraction of the word's height (measured: 6 and 5 px on an 11 px box).
const FRAME_MAX_GAP: f32 = 0.75;
/// Bar length / word width, low end (measured 24 / 27 = 0.89).
const FRAME_RUN_MIN: f32 = 0.7;
/// High end: a table rule or the underline of a row is far wider.
const FRAME_RUN_MAX: f32 = 1.6;
/// Each bar end must continue this many rows toward the word.
const FRAME_CORNER_ROWS: i32 = 2;

/// True when the word whose OCR box is `rect` (x, y, w, h in pixels of `f`) has a bar close
/// above it and a bar close below it, each about as wide as the word, with both ends of each
/// bar turning toward the word.
pub fn framed(f: &Frame, rect: (f32, f32, f32, f32)) -> bool {
    let (x, y, w, h) = rect;
    let fit = |v: f32, hi: u32| v.max(0.0).min(hi as f32) as i32;
    let (x0, y0) = (fit(x.floor(), f.w), fit(y.floor(), f.h));
    let (x1, y1) = (fit((x + w).ceil(), f.w), fit((y + h).ceil(), f.h));
    let (bw, bh) = (x1 - x0, y1 - y0);
    if bw < 3 || bh < 3 {
        return false;
    }
    // The box grown by its own height on every side, clamped to the frame.
    let (rx0, rx1) = ((x0 - bh).max(0), (x1 + bh).min(f.w as i32));
    let (ry0, ry1) = ((y0 - bh).max(0), (y1 + bh).min(f.h as i32));
    let rw = (rx1 - rx0) as usize;
    let px = |cx: i32, cy: i32, c: usize| f.rgb[(cy as usize * f.w as usize + cx as usize) * 3 + c];

    // Background: per channel median over the whole region.
    let mut bg = [0i32; 3];
    for (c, b) in bg.iter_mut().enumerate() {
        let mut v: Vec<u8> = (ry0..ry1)
            .flat_map(|cy| (rx0..rx1).map(move |cx| (cx, cy)))
            .map(|(cx, cy)| px(cx, cy, c))
            .collect();
        v.sort_unstable();
        *b = v[v.len() / 2] as i32;
    }
    let diffs: Vec<i32> = (ry0..ry1)
        .flat_map(|cy| (rx0..rx1).map(move |cx| (cx, cy)))
        .map(|(cx, cy)| (0..3).map(|c| (px(cx, cy, c) as i32 - bg[c]).abs()).max().unwrap())
        .collect();
    let dmax = *diffs.iter().max().unwrap();
    if dmax < FRAME_CONTRAST_MIN {
        return false;
    }
    let cut = FRAME_INK * dmax as f32;
    // Callers keep (cx, cy) inside the region.
    let ink = |cx: i32, cy: i32| diffs[(cy - ry0) as usize * rw + (cx - rx0) as usize] as f32 > cut;

    let bar = |above: bool| -> bool {
        let max_gap = (FRAME_MAX_GAP * bh as f32).ceil() as i32;
        for k in 1..=max_gap {
            let row = if above { y0 - k } else { y1 - 1 + k };
            if row < ry0 || row >= ry1 {
                return false;
            }
            let covered = (x0..x1).filter(|&cx| ink(cx, row)).count();
            if (covered as f32) / (bw as f32) < FRAME_ROW_COVER {
                continue;
            }
            // Nearest covered row is THE candidate; never look further out.
            let centre = x0 + bw / 2;
            let start = (x0..x1)
                .filter(|&cx| ink(cx, row))
                .min_by_key(|&cx| (cx - centre).abs())
                .unwrap();
            let (mut a, mut b) = (start, start);
            while a > rx0 && ink(a - 1, row) {
                a -= 1;
            }
            while b < rx1 - 1 && ink(b + 1, row) {
                b += 1;
            }
            if a == rx0 || b == rx1 - 1 {
                return false;
            }
            let len = (b - a + 1) as f32;
            if len < FRAME_RUN_MIN * bw as f32 || len > FRAME_RUN_MAX * bw as f32 {
                return false;
            }
            // Both ends must keep going toward the word, give or take one column.
            return [a, b].iter().all(|&e| {
                (1..=FRAME_CORNER_ROWS).all(|j| {
                    let r = if above { row + j } else { row - j };
                    r >= ry0 && r < ry1 && (e - 1..=e + 1).any(|cx| cx >= rx0 && cx < rx1 && ink(cx, r))
                })
            });
        }
        false
    };
    bar(true) && bar(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARK: [u8; 3] = [20, 20, 20];
    const LIGHT: [u8; 3] = [230, 230, 230];
    const RECT: (f32, f32, f32, f32) = (15.0, 14.0, 24.0, 11.0);

    fn blank(w: u32, h: u32, bg: [u8; 3]) -> Frame {
        Frame { w, h, rgb: bg.iter().copied().cycle().take((w * h * 3) as usize).collect() }
    }

    fn put(f: &mut Frame, cols: std::ops::RangeInclusive<u32>, row: u32, c: [u8; 3]) {
        for x in cols {
            let i = ((row * f.w + x) * 3) as usize;
            f.rgb[i..i + 3].copy_from_slice(&c);
        }
    }

    fn letters(f: &mut Frame, fg: [u8; 3]) {
        for r in 14..=24 {
            for cs in [15..=16, 22..=23, 30..=31, 34..=35] {
                put(f, cs, r, fg);
            }
        }
        for r in [14, 19, 24] {
            put(f, 15..=21, r, fg);
            put(f, 24..=31, r, fg);
        }
    }

    fn top(f: &mut Frame, fg: [u8; 3]) {
        put(f, 16..=37, 7, fg);
        put(f, 15..=38, 8, fg);
        for r in [9, 10] {
            put(f, 15..=16, r, fg);
            put(f, 37..=38, r, fg);
        }
    }

    fn bottom(f: &mut Frame, fg: [u8; 3]) {
        for r in [27, 28] {
            put(f, 15..=16, r, fg);
            put(f, 37..=38, r, fg);
        }
        put(f, 15..=38, 29, fg);
        put(f, 16..=37, 30, fg);
    }

    fn icon(bg: [u8; 3], fg: [u8; 3]) -> (Frame, (f32, f32, f32, f32)) {
        let mut f = blank(60, 44, bg);
        top(&mut f, fg);
        bottom(&mut f, fg);
        letters(&mut f, fg);
        (f, RECT)
    }

    #[test]
    fn light_icon_on_dark_is_framed() {
        let (f, r) = icon(DARK, LIGHT);
        assert!(framed(&f, r));
    }

    #[test]
    fn dark_icon_on_white_is_framed() {
        let (f, r) = icon([255; 3], [30; 3]);
        assert!(framed(&f, r));
    }

    #[test]
    fn letters_alone_are_not_framed() {
        let mut f = blank(60, 44, DARK);
        letters(&mut f, LIGHT);
        assert!(!framed(&f, RECT));
    }

    #[test]
    fn one_side_only_is_not_framed() {
        let mut f = blank(60, 44, DARK);
        top(&mut f, LIGHT);
        letters(&mut f, LIGHT);
        assert!(!framed(&f, RECT));
        let mut f = blank(60, 44, DARK);
        bottom(&mut f, LIGHT);
        letters(&mut f, LIGHT);
        assert!(!framed(&f, RECT));
    }

    #[test]
    fn bars_without_corners_are_not_framed() {
        let (mut f, r) = icon(DARK, LIGHT);
        for row in [9, 10, 27, 28] {
            put(&mut f, 15..=38, row, DARK);
        }
        assert!(!framed(&f, r));
    }

    #[test]
    fn bars_three_times_the_word_are_not_framed() {
        let mut f = blank(140, 44, DARK);
        for (row, cols) in [(8, 15..=86), (29, 15..=86)] {
            put(&mut f, cols, row, LIGHT);
        }
        for r in [9, 10, 27, 28] {
            put(&mut f, 15..=16, r, LIGHT);
            put(&mut f, 85..=86, r, LIGHT);
        }
        letters(&mut f, LIGHT);
        assert!(!framed(&f, RECT));
    }

    #[test]
    fn bars_just_over_the_run_limit_inside_the_region_are_not_framed() {
        // 40 columns against a 24 wide word: over 1.6 x 24 = 38.4, yet still inside the region.
        let mut f = blank(60, 44, DARK);
        for row in [8, 29] {
            put(&mut f, 7..=46, row, LIGHT);
        }
        for r in [9, 10, 27, 28] {
            put(&mut f, 7..=8, r, LIGHT);
            put(&mut f, 45..=46, r, LIGHT);
        }
        letters(&mut f, LIGHT);
        assert!(!framed(&f, RECT));
    }

    #[test]
    fn a_failed_nearest_bar_is_not_rescued_by_one_further_out() {
        // Nearest covered row (8) has no corners; row 6 would pass if we kept scanning.
        let mut f = blank(60, 44, DARK);
        bottom(&mut f, LIGHT);
        put(&mut f, 15..=38, 8, LIGHT);
        put(&mut f, 15..=38, 6, LIGHT);
        put(&mut f, 15..=16, 7, LIGHT);
        put(&mut f, 37..=38, 7, LIGHT);
        letters(&mut f, LIGHT);
        assert!(!framed(&f, RECT));
    }

    #[test]
    fn stacked_text_with_ends_turning_away_is_not_framed() {
        let mut f = blank(60, 44, DARK);
        put(&mut f, 15..=38, 8, LIGHT);
        for r in [6, 7] {
            put(&mut f, 15..=16, r, LIGHT);
            put(&mut f, 37..=38, r, LIGHT);
        }
        put(&mut f, 15..=38, 29, LIGHT);
        for r in [30, 31] {
            put(&mut f, 15..=16, r, LIGHT);
            put(&mut f, 37..=38, r, LIGHT);
        }
        letters(&mut f, LIGHT);
        assert!(!framed(&f, RECT));
    }

    #[test]
    fn frame_too_far_from_the_word_is_not_framed() {
        // Word box is 11 tall: gap limit is ceil(0.75 * 11) = 9 rows. Put the bars' inner rows 10 out.
        let mut f = blank(60, 60, DARK);
        let (ty, by) = (14 - 10, 24 + 10);
        put(&mut f, 15..=38, ty, LIGHT);
        put(&mut f, 15..=38, by, LIGHT);
        for j in 1..=2 {
            for e in [15..=16, 37..=38] {
                put(&mut f, e.clone(), ty - j, LIGHT);
                put(&mut f, e, by + j, LIGHT);
            }
        }
        // corners point away from the word here, so also draw them toward it for a fair test
        for j in 1..=2 {
            for e in [15..=16, 37..=38] {
                put(&mut f, e.clone(), ty + j, LIGHT);
                put(&mut f, e, by - j, LIGHT);
            }
        }
        letters(&mut f, LIGHT);
        assert!(!framed(&f, (15.0, 14.0, 24.0, 11.0)));
    }

    #[test]
    fn ink_below_contrast_minimum_is_not_framed() {
        let (f, r) = icon([100; 3], [110; 3]);
        assert!(!framed(&f, r));
    }

    #[test]
    fn frame_clipped_by_the_top_edge_and_stray_rects_do_not_panic() {
        // Same icon shifted up so the top bar would sit above row 0.
        let mut f = blank(60, 44, DARK);
        let shifted = |f: &mut Frame| {
            // box at y = 3: bottom part of the icon only, the top bar is off screen
            for r in 3..=13 {
                for cs in [15..=16, 22..=23, 30..=31, 34..=35] {
                    put(f, cs, r, LIGHT);
                }
            }
            for r in [16, 17] {
                put(f, 15..=16, r, LIGHT);
                put(f, 37..=38, r, LIGHT);
            }
            put(f, 15..=38, 18, LIGHT);
        };
        shifted(&mut f);
        assert!(!framed(&f, (15.0, 3.0, 24.0, 11.0)));
        assert!(!framed(&f, (500.0, 500.0, 24.0, 11.0)));
        assert!(!framed(&f, (-50.0, -50.0, 10.0, 10.0)));
    }

    #[test]
    fn thick_bars_with_one_pixel_stems_are_framed() {
        let mut f = blank(60, 44, DARK);
        for row in [7, 8] {
            put(&mut f, 15..=38, row, LIGHT);
        }
        for row in [9, 10] {
            put(&mut f, 15..=15, row, LIGHT);
            put(&mut f, 38..=38, row, LIGHT);
        }
        for row in [29, 30] {
            put(&mut f, 15..=38, row, LIGHT);
        }
        for row in [27, 28] {
            put(&mut f, 15..=15, row, LIGHT);
            put(&mut f, 38..=38, row, LIGHT);
        }
        letters(&mut f, LIGHT);
        assert!(framed(&f, RECT));
    }

    #[test]
    fn full_width_rules_are_not_framed() {
        let mut f = blank(60, 44, DARK);
        put(&mut f, 0..=59, 8, LIGHT);
        put(&mut f, 0..=59, 29, LIGHT);
        letters(&mut f, LIGHT);
        assert!(!framed(&f, RECT));
    }
}
