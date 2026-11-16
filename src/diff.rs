//! `winshot diff A B`: which pixels changed between two screenshots, as a table an agent can read
//! without opening an image, plus a grey-and-red picture of each changed tile.
//!
//! The pixel test is a port of pixelmatch 8.0.0 (the version griffy and groundwork-ui run), and the
//! region boxes are a port of griffy's compare.ts `cluster`, so the numbers match theirs.
//! Only opaque pixels are handled, because a `Frame` has no alpha channel.

use crate::capture::Frame;
use crate::encode::{decode_png, encode, Format};
use anyhow::{anyhow, bail, Context, Result};
use clap::Args;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Args, Clone)]
pub struct DiffArgs {
    /// before: a PNG, or a folder of tiles named like before-1of3.png
    pub a: PathBuf,
    /// after: a PNG, or a folder of tiles (paired with the first folder by their -NofM suffix)
    pub b: PathBuf,
    /// where the diff pictures go (default: the folder of the after image)
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// also write sheet-<name>.png (before | after | diff side by side) for each changed tile
    #[arg(long)]
    pub sheet: bool,
    /// per-pixel colour tolerance, the same value groundwork-ui and griffy use
    #[arg(long, default_value_t = 0.1, value_parser = finite_number)]
    pub threshold: f64,
    /// treat a tile as unchanged when fewer than this percent of its pixels differ
    #[arg(long, default_value_t = 0.0, value_parser = finite_number)]
    pub min_percent: f64,
    /// x,y,w,h in the tile, blanked on both sides before comparing (repeatable)
    #[arg(long = "mask", value_parser = parse_mask)]
    pub masks: Vec<Mask>,
    /// exit 1 when anything changed (0 identical, 2 error)
    #[arg(long)]
    pub check: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mask {
    // signed, so a rect can hang off the top or left edge: it is clipped to the tile, as in compare.ts
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

/// NaN would make every comparison false and report a changed tile as IDENTICAL.
pub(crate) fn finite_number(s: &str) -> Result<f64, String> {
    s.parse::<f64>().ok().filter(|n| n.is_finite()).ok_or_else(|| format!("'{s}' is not a number"))
}

pub(crate) fn parse_mask(s: &str) -> Result<Mask, String> {
    let n: Vec<i64> = s.split(',').map(|p| p.trim().parse().map_err(|_| format!("'{s}' is not x,y,w,h"))).collect::<Result<_, _>>()?;
    match n[..] {
        [x, y, w, h] => Ok(Mask { x, y, w, h }),
        _ => Err(format!("'{s}' is not x,y,w,h")),
    }
}

// ---------------------------------------------------------------------------------------------
// Pixel comparison (pixelmatch 8.0.0, opaque pixels only)
// ---------------------------------------------------------------------------------------------

const ALPHA: f64 = 0.3; // how much of the original shows through in the grey picture
const RED: [u8; 3] = [255, 0, 0];
const YELLOW: [u8; 3] = [255, 255, 0]; // anti-aliased pixels: drawn, not counted

pub struct Compared {
    pub count: usize,
    pub picture: Frame,
}

/// Count the pixels that differ by more than `threshold`, and draw them red on a faded grey copy of `a`.
pub fn compare(a: &Frame, b: &Frame, threshold: f64) -> Compared {
    pixelmatch(a, b, threshold, false)
}

fn pixelmatch(a: &Frame, b: &Frame, threshold: f64, include_aa: bool) -> Compared {
    let (w, h) = (a.w as usize, a.h as usize);
    let (pa, pb) = (pixels(a), pixels(b));
    let mut picture = Vec::with_capacity(w * h * 3);
    let mut count = 0;
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        let differs = pa[i] != pb[i] && color_changed(pa[i], pb[i], threshold);
        let drawn = if !differs {
            grey(pa[i])
        } else if !include_aa && (antialiased(&pa, x, y, w, h, &pb) || antialiased(&pb, x, y, w, h, &pa)) {
            YELLOW
        } else {
            count += 1;
            RED
        };
        picture.extend_from_slice(&drawn);
    }
    Compared { count, picture: Frame { w: a.w, h: a.h, rgb: picture } }
}

fn pixels(f: &Frame) -> Vec<[u8; 3]> {
    f.rgb.chunks_exact(3).map(|p| [p[0], p[1], p[2]]).collect()
}

/// Unchanged pixels: the original as grey, faded towards white.
fn grey(p: [u8; 3]) -> [u8; 3] {
    let luma = p[0] as f64 * 0.29889531 + p[1] as f64 * 0.58662247 + p[2] as f64 * 0.11448223;
    let v = (255.0 + (luma - 255.0) * ALPHA * 255.0 / 255.0) as u8;
    [v, v, v]
}

/// Brightness only (Rec.601 luma), used to find the direction of an anti-aliasing ramp.
fn brightness_delta(a: [u8; 3], b: [u8; 3]) -> f64 {
    let d = |i: usize| a[i] as f64 - b[i] as f64;
    d(0) * 0.29889531 + d(1) * 0.58662247 + d(2) * 0.11448223
}

/// Anti-aliased Pixel and Intensity Slope Detector (Vysniauskas 2009), as pixelmatch writes it.
/// `img` is the image holding pixel (x1,y1); `other` is the second image, for the sibling check.
fn antialiased(img: &[[u8; 3]], x1: usize, y1: usize, w: usize, h: usize, other: &[[u8; 3]]) -> bool {
    let (x0, y0) = (x1.saturating_sub(1), y1.saturating_sub(1));
    let (x2, y2) = ((x1 + 1).min(w - 1), (y1 + 1).min(h - 1));
    let center = img[y1 * w + x1];
    let mut zeroes = u32::from(x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2);
    let (mut min, mut max) = (0.0, 0.0);
    let (mut darkest, mut brightest) = ((0, 0), (0, 0));
    for x in x0..=x2 {
        for y in y0..=y2 {
            if x == x1 && y == y1 {
                continue;
            }
            let delta = brightness_delta(center, img[y * w + x]);
            if delta == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false; // more than 2 equal neighbours: a real edge, not anti-aliasing
                }
            } else if delta < min {
                min = delta;
                darkest = (x, y);
            } else if delta > max {
                max = delta;
                brightest = (x, y);
            }
        }
    }
    if min == 0.0 || max == 0.0 {
        return false; // no ramp: it needs both a darker and a brighter neighbour
    }
    let solid = |(x, y)| has_many_siblings(img, x, y, w, h) && has_many_siblings(other, x, y, w, h);
    solid(darkest) || solid(brightest)
}

/// True when the pixel has 3 or more equal neighbours.
fn has_many_siblings(img: &[[u8; 3]], x1: usize, y1: usize, w: usize, h: usize) -> bool {
    let (x0, y0) = (x1.saturating_sub(1), y1.saturating_sub(1));
    let (x2, y2) = ((x1 + 1).min(w - 1), (y1 + 1).min(h - 1));
    let val = img[y1 * w + x1];
    let mut equal = u32::from(x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2);
    for x in x0..=x2 {
        for y in y0..=y2 {
            if !(x == x1 && y == y1) && img[y * w + x] == val {
                equal += 1;
            }
        }
    }
    equal > 2
}

// Colour distance in OKLab with the HyAB metric (|dL| + sqrt(da^2 + db^2)), exactly as pixelmatch 8.

struct Tables {
    linear: [f64; 256],
    cbrt: Vec<f64>,
}

const CBRT_N: usize = 4096;
const CBRT_EXACT: usize = 8;
const TOE_K1: f64 = 0.206;
const TOE_K2: f64 = 0.03;
const TOE_K3: f64 = (1.0 + TOE_K1) / (1.0 + TOE_K2);

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut linear = [0.0; 256];
        for (i, l) in linear.iter_mut().enumerate() {
            let c = i as f64 / 255.0;
            *l = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        }
        let cbrt = (0..=CBRT_N + 1).map(|i| (i as f64 / CBRT_N as f64).cbrt()).collect();
        Tables { linear, cbrt }
    })
}

/// Cube root through pixelmatch's lookup table (it is an approximation, and we match it on purpose).
fn cbrt_lut(x: f64) -> f64 {
    let t = x * CBRT_N as f64;
    let i = t as usize;
    if i < CBRT_EXACT {
        return x.cbrt();
    }
    let c = &tables().cbrt;
    c[i] + (c[i + 1] - c[i]) * (t - i as f64)
}

/// Cube-rooted LMS values and the toe-corrected lightness of one opaque pixel.
fn oklab_lms(p: [u8; 3]) -> (f64, f64, f64, f64) {
    let lin = &tables().linear;
    let (r, g, b) = (lin[p[0] as usize], lin[p[1] as usize], lin[p[2] as usize]);
    let l = cbrt_lut(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    let m = cbrt_lut(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    let s = cbrt_lut(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    let lightness = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let x = TOE_K3 * lightness - TOE_K1;
    let toe = 0.5 * (x + (x * x + 4.0 * TOE_K2 * TOE_K3 * lightness).sqrt());
    (l, m, s, toe)
}

/// True when the two colours are further apart than `max_delta`.
fn color_changed(p: [u8; 3], q: [u8; 3], max_delta: f64) -> bool {
    let (l1, m1, s1, lr1) = oklab_lms(p);
    let (l2, m2, s2, lr2) = oklab_lms(q);
    let rest = max_delta - (lr1 - lr2).abs();
    if rest < 0.0 {
        return true;
    }
    let (dl, dm, ds) = (l1 - l2, m1 - m2, s1 - s2);
    let da = 1.9779984951 * dl - 2.4285922050 * dm + 0.4505937099 * ds;
    let db = 0.0259040371 * dl + 0.7827717662 * dm - 0.8086757660 * ds;
    da * da + db * db > rest * rest
}

// ---------------------------------------------------------------------------------------------
// Regions (griffy compare.ts `cluster`)
// ---------------------------------------------------------------------------------------------

const CELL: usize = 16;

#[derive(Debug, PartialEq)]
pub struct Region {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub pixels: usize,
}

/// Count red pixels per 16 px cell, join cells within 2 cells of each other, and box each group.
/// Biggest group first.
pub fn regions(picture: &Frame) -> Vec<Region> {
    let (w, h) = (picture.w as usize, picture.h as usize);
    let (cw, ch) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let mut count = vec![0usize; cw * ch];
    for (i, p) in picture.rgb.chunks_exact(3).enumerate() {
        if p == RED {
            count[(i / w / CELL) * cw + (i % w) / CELL] += 1;
        }
    }
    let mut seen = vec![false; cw * ch];
    let mut boxes = Vec::new();
    for start in 0..count.len() {
        if count[start] > 0 && !seen[start] {
            boxes.push(box_around_group(start, &count, &mut seen, (cw, ch), (w, h)));
        }
    }
    boxes.sort_by(|a, b| b.pixels.cmp(&a.pixels)); // stable, like JS sort
    boxes
}

fn box_around_group(start: usize, count: &[usize], seen: &mut [bool], (cw, ch): (usize, usize), (w, h): (usize, usize)) -> Region {
    let (mut x0, mut y0, mut x1, mut y1, mut pixels) = (cw, ch, 0, 0, 0);
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(c) = stack.pop() {
        let (cx, cy) = (c % cw, c / cw);
        pixels += count[c];
        (x0, x1, y0, y1) = (x0.min(cx), x1.max(cx), y0.min(cy), y1.max(cy));
        for ny in cy.saturating_sub(2)..=(cy + 2).min(ch - 1) {
            for nx in cx.saturating_sub(2)..=(cx + 2).min(cw - 1) {
                let n = ny * cw + nx;
                if count[n] > 0 && !seen[n] {
                    seen[n] = true;
                    stack.push(n);
                }
            }
        }
    }
    Region { x: x0 * CELL, y: y0 * CELL, w: w.min((x1 + 1) * CELL) - x0 * CELL, h: h.min((y1 + 1) * CELL) - y0 * CELL, pixels }
}

// ---------------------------------------------------------------------------------------------
// Pairing the inputs
// ---------------------------------------------------------------------------------------------

struct Pair {
    tile: String,   // "2of3", or "1of1" for two plain files
    name: String,   // what goes after "diff-" and "sheet-" in the output file names
    a: PathBuf,
    b: PathBuf,
}

/// "before-2of3" -> Some("2of3")
pub(crate) fn tile_key(stem: &str) -> Option<(u32, u32)> {
    let (n, m) = stem.rsplit_once('-')?.1.split_once("of")?;
    Some((n.parse().ok()?, m.parse().ok()?))
}

fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The PNGs of a tile folder by tile number. Earlier diff and sheet pictures are skipped, so the
/// default output folder (the after folder) can be reused.
fn tiles_in(dir: &Path) -> Result<BTreeMap<(u32, u32), PathBuf>> {
    let mut pngs: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")))
        .filter(|p| !(file_name(p).starts_with("diff-") || file_name(p).starts_with("sheet-")))
        .collect();
    pngs.sort();
    if let [only] = &pngs[..] {
        if tile_key(&stem(only)).is_none() {
            return Ok(BTreeMap::from([((1, 1), only.clone())]));
        }
    }
    let mut tiles = BTreeMap::new();
    for p in pngs {
        let key = tile_key(&stem(&p)).ok_or_else(|| anyhow!("{}: no -NofM suffix, so it can't be paired", p.display()))?;
        if let Some(prev) = tiles.insert(key, p.clone()) {
            bail!("{} and {} are both tile {}of{}", prev.display(), p.display(), key.0, key.1);
        }
    }
    Ok(tiles)
}

fn pair_folders(a: &Path, b: &Path) -> Result<Vec<Pair>> {
    let (ta, tb) = (tiles_in(a)?, tiles_in(b)?);
    if ta.is_empty() && tb.is_empty() {
        bail!("no PNG tiles in {} or {}", a.display(), b.display());
    }
    let mut problems = Vec::new();
    for (key, p) in &ta {
        if !tb.contains_key(key) {
            problems.push(format!("tile {}of{} is only in the before folder ({})", key.0, key.1, file_name(p)));
        }
    }
    for (key, p) in &tb {
        if !ta.contains_key(key) {
            problems.push(format!("tile {}of{} is only in the after folder ({})", key.0, key.1, file_name(p)));
        }
    }
    if !problems.is_empty() {
        bail!("the folders don't pair up:\n  {}", problems.join("\n  "));
    }
    Ok(ta
        .into_iter()
        .map(|(key, pa)| {
            let tile = format!("{}of{}", key.0, key.1);
            Pair { name: tile.clone(), tile, a: pa, b: tb[&key].clone() }
        })
        .collect())
}

fn pair_inputs(a: &Path, b: &Path) -> Result<Vec<Pair>> {
    match (a.is_dir(), b.is_dir()) {
        (true, true) => pair_folders(a, b),
        (false, false) => Ok(vec![Pair { tile: "1of1".into(), name: format!("{}-{}", stem(a), stem(b)), a: a.into(), b: b.into() }]),
        _ => bail!("give two files or two folders, not one of each"),
    }
}

// ---------------------------------------------------------------------------------------------
// Running a diff
// ---------------------------------------------------------------------------------------------

pub(crate) struct Row {
    pub tile: String,
    pub before: String,
    pub after: String,
    pub percent: f64,
    pub regions: Vec<Region>,
    pub changed: bool,
    pub pictures: Vec<String>, // file names written for this tile
}

#[derive(Debug)]
pub struct Report {
    pub text: String,
    pub changed: bool,
}

fn load(p: &Path) -> Result<Frame> {
    let bytes = std::fs::read(p).with_context(|| p.display().to_string())?;
    refuse_transparency(&bytes).with_context(|| format!("decoding {}", p.display()))?;
    decode_png(&bytes).with_context(|| format!("decoding {}", p.display()))
}

/// A `Frame` has no alpha, so a see-through pixel would silently be compared by its hidden colour.
/// Fully opaque PNGs that merely carry an alpha channel (pngjs writes those) are fine.
fn refuse_transparency(bytes: &[u8]) -> Result<()> {
    let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info()?;
    let (color, has_trns) = (r.info().color_type, r.info().trns.is_some());
    if !has_trns && !matches!(color, png::ColorType::Rgba | png::ColorType::GrayscaleAlpha) {
        return Ok(()); // the common case: a plain RGB screenshot, nothing more to read
    }
    let (iw, ih) = (r.info().width as u64, r.info().height as u64);
    if iw * ih > crate::encode::MAX_PIXELS {
        return Ok(()); // decode_png reports the size error
    }
    let mut buf = vec![0; r.output_buffer_size().unwrap_or(0)];
    let info = r.next_frame(&mut buf)?;
    let alpha_at = match info.color_type {
        png::ColorType::Rgba => 3,
        png::ColorType::GrayscaleAlpha => 1,
        _ => return Ok(()),
    };
    let step = info.color_type.samples();
    if buf[..info.buffer_size()].chunks_exact(step).any(|px| px[alpha_at] != 255) {
        bail!("the image has transparent pixels; winshot diff only compares opaque screenshots");
    }
    Ok(())
}

/// Fill the rect with one solid colour (clipped to the tile; a rect outside it or with no size does nothing).
pub(crate) fn blank(f: &mut Frame, m: &Mask) {
    let clip = |start: i64, len: i64, size: u32| start.clamp(0, size as i64) as usize..start.saturating_add(len).clamp(0, size as i64) as usize;
    for y in clip(m.y, m.h, f.h) {
        for x in clip(m.x, m.w, f.w) {
            let i = (y * f.w as usize + x) * 3;
            f.rgb[i..i + 3].copy_from_slice(&[0, 255, 0]);
        }
    }
}

const GAP: u32 = 8;

/// before | after | diff, side by side with a gap.
pub(crate) fn sheet(before: &Frame, after: &Frame, diff: &Frame) -> Frame {
    let (w, h) = (before.w, before.h);
    let mut rgb = vec![40u8; (w as usize * 3 + GAP as usize * 2) * h as usize * 3]; // usize: u32 would overflow near the pixel cap
    let row = (w * 3 + GAP * 2) as usize * 3;
    for (n, f) in [before, after, diff].into_iter().enumerate() {
        for y in 0..h as usize {
            let at = y * row + n * (w + GAP) as usize * 3;
            rgb[at..at + w as usize * 3].copy_from_slice(&f.rgb[y * w as usize * 3..(y + 1) * w as usize * 3]);
        }
    }
    Frame { w: w * 3 + GAP * 2, h, rgb }
}

pub(crate) fn write_png(dir: &Path, name: &str, f: &Frame) -> Result<()> {
    let path = dir.join(name);
    std::fs::write(&path, encode(f, Format::Png)?.bytes).with_context(|| format!("writing {}", path.display()))
}

fn diff_pair(pair: &Pair, args: &DiffArgs, out: &Path) -> Result<Row> {
    let (mut a, mut b) = (load(&pair.a)?, load(&pair.b)?);
    if (a.w, a.h) != (b.w, b.h) {
        bail!("tile {}: sizes differ, {} is {}x{} and {} is {}x{}", pair.tile, pair.a.display(), a.w, a.h, pair.b.display(), b.w, b.h);
    }
    for m in &args.masks {
        blank(&mut a, m);
        blank(&mut b, m);
    }
    let c = compare(&a, &b, args.threshold);
    let percent = c.count as f64 / (a.w as f64 * a.h as f64) * 100.0;
    let changed = c.count > 0 && percent >= args.min_percent;
    let mut row = Row {
        tile: pair.tile.clone(),
        before: file_name(&pair.a),
        after: file_name(&pair.b),
        percent,
        regions: if changed { regions(&c.picture) } else { vec![] },
        changed,
        pictures: vec![],
    };
    let (diff_name, sheet_name) = (format!("diff-{}.png", pair.name), format!("sheet-{}.png", pair.name));
    // An earlier run's pictures for this tile must not outlive it: an agent listing the folder would read them as current.
    for stale in [&diff_name, &sheet_name] {
        if !(changed && (stale == &diff_name || args.sheet)) {
            match std::fs::remove_file(out.join(stale)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e).with_context(|| format!("removing old {}", out.join(stale).display())),
                _ => {}
            }
        }
    }
    if changed {
        std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
        write_png(out, &diff_name, &c.picture)?;
        row.pictures.push(diff_name);
        if args.sheet {
            write_png(out, &sheet_name, &sheet(&a, &b, &c.picture))?;
            row.pictures.push(sheet_name);
        }
    }
    Ok(row)
}

fn regions_text(r: &[Region]) -> String {
    if r.is_empty() {
        return "none".into();
    }
    let boxes: Vec<String> = r.iter().map(|r| format!("({},{},{},{})", r.x, r.y, r.w, r.h)).collect();
    format!("{}: {}", r.len(), boxes.join(" "))
}

pub(crate) fn render(rows: &[Row], folders: bool, out: &Path) -> String {
    let cells: Vec<[String; 5]> = std::iter::once(["tile", "before", "after", "changed", if folders { "regions (x,y,w,h in the tile)" } else { "regions (x,y,w,h)" }].map(String::from))
        .chain(rows.iter().map(|r| [r.tile.clone(), r.before.clone(), r.after.clone(), format!("{:.2}%", r.percent), regions_text(&r.regions)]))
        .collect();
    let width = |c: usize| cells.iter().map(|r| r[c].chars().count()).max().unwrap_or(0) + 3;
    let mut text = String::new();
    for r in &cells {
        text += &format!("{:<w0$}{:<w1$}{:<w2$}{:<w3$}{}\n", r[0], r[1], r[2], r[3], r[4], w0 = width(0), w1 = width(1), w2 = width(2), w3 = width(3));
    }
    let changed: Vec<&Row> = rows.iter().filter(|r| r.changed).collect();
    text += "\n";
    if changed.is_empty() {
        text += "IDENTICAL\n";
    } else {
        let read: Vec<&str> = changed.iter().flat_map(|r| r.pictures.iter().map(String::as_str)).collect();
        let of = if folders { format!(" in {} of {} tiles", changed.len(), rows.len()) } else { String::new() };
        text += &format!("CHANGED{of}. Read: {}\ndiffs in {}\n", read.join(", "), out.display());
    }
    text
}

pub fn run(args: &DiffArgs) -> Result<Report> {
    let pairs = pair_inputs(&args.a, &args.b)?;
    let folders = args.a.is_dir();
    let out = args.out.clone().unwrap_or_else(|| {
        let after_dir = if folders { args.b.clone() } else { args.b.parent().map(Path::to_path_buf).unwrap_or_default() };
        if after_dir.as_os_str().is_empty() { PathBuf::from(".") } else { after_dir }
    });
    let rows = pairs.iter().map(|p| diff_pair(p, args, &out)).collect::<Result<Vec<_>>>()?;
    let shown = std::path::absolute(&out).unwrap_or(out); // absolute, so an agent in another cwd can still open the pictures
    Ok(Report { text: render(&rows, folders, &shown), changed: rows.iter().any(|r| r.changed) })
}

/// Runs the command and returns its exit code: 0, or 1 with --check when something changed, or 2 on an error.
pub fn main(args: DiffArgs) -> i32 {
    match run(&args) {
        Ok(report) => {
            print!("{}", report.text);
            i32::from(args.check && report.changed)
        }
        Err(e) => {
            eprintln!("winshot: {e:#}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &[u8] = include_bytes!("../tests/fixtures/diff/a.png");
    const B: &[u8] = include_bytes!("../tests/fixtures/diff/b.png");
    const EXPECTED: &[u8] = include_bytes!("../tests/fixtures/diff/expected-diff.png");
    const PLAIN: &[u8] = include_bytes!("../tests/fixtures/diff/plain.png");
    const BLOCK: &[u8] = include_bytes!("../tests/fixtures/diff/block.png");
    const NOISE_A: &[u8] = include_bytes!("../tests/fixtures/diff/noise-a.png");
    const NOISE_B: &[u8] = include_bytes!("../tests/fixtures/diff/noise-b.png");
    const NOISE_EXPECTED: &[u8] = include_bytes!("../tests/fixtures/diff/noise-expected.png");
    const RANDOM_A: &[u8] = include_bytes!("../tests/fixtures/diff/random-a.png");
    const RANDOM_B: &[u8] = include_bytes!("../tests/fixtures/diff/random-b.png");
    const RANDOM_EXPECTED: &[u8] = include_bytes!("../tests/fixtures/diff/random-expected.png");

    fn frame(png: &[u8]) -> Frame {
        decode_png(png).unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("winshot-diff-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(dir: &Path, name: &str, png: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, png).unwrap();
        p
    }

    fn args(a: &Path, b: &Path) -> DiffArgs {
        DiffArgs { a: a.into(), b: b.into(), out: None, sheet: false, threshold: 0.1, min_percent: 0.0, masks: vec![], check: false }
    }

    /// 1. Counts and the picture equal what node's pixelmatch 8.0.0 gave on the same files
    ///    (scripts/make-diff-fixtures.mjs prints them: 202 at 0.1, 202 at 0.02, 239 with includeAA, block 200).
    #[test]
    fn matches_pixelmatch_on_node() {
        let (a, b) = (frame(A), frame(B));
        let c = compare(&a, &b, 0.1);
        assert_eq!(c.count, 202);
        assert_eq!(c.picture.rgb, frame(EXPECTED).rgb, "diff picture differs from pixelmatch's");
        assert_eq!(compare(&a, &b, 0.02).count, 202);
        assert_eq!(pixelmatch(&a, &b, 0.1, true).count, 239, "includeAA: anti-aliased pixels must be counted");
        assert_eq!(compare(&frame(PLAIN), &frame(BLOCK), 0.1).count, 200);
    }

    /// The 70x50 pair has changes on every corner and edge, so the image-edge branches of the
    /// anti-aliasing test run, and 70x50 is no multiple of 16, so the boxes are clipped.
    /// Oracle (scripts/make-diff-fixtures.mjs): counts 407 / 407 / 425, one box (0,0,70,50) of 407 pixels.
    #[test]
    fn matches_pixelmatch_on_a_noisy_image_with_changes_on_every_edge() {
        let (a, b) = (frame(NOISE_A), frame(NOISE_B));
        let c = compare(&a, &b, 0.1);
        assert_eq!(c.count, 407);
        assert_eq!(c.picture.rgb, frame(NOISE_EXPECTED).rgb, "diff picture differs from pixelmatch's");
        assert_eq!(compare(&a, &b, 0.03).count, 407);
        assert_eq!(pixelmatch(&a, &b, 0.1, true).count, 425, "includeAA: anti-aliased pixels must be counted");
        assert_eq!(regions(&c.picture), vec![Region { x: 0, y: 0, w: 70, h: 50, pixels: 407 }]);
    }

    /// A seeded random 33x29 pair (scripts/make-random-diff-fixture.mjs): odd size, shifted edges and
    /// scattered nudges. Node's pixelmatch 8.0.0 gave 144 at 0.1, 189 at 0, 12 at 0.5, 361 with includeAA;
    /// compare.ts cluster saw red pixels in all 6 cells (38 35 10 / 24 24 13), so one box over the whole tile.
    #[test]
    fn matches_pixelmatch_on_a_random_odd_sized_pair() {
        let (a, b) = (frame(RANDOM_A), frame(RANDOM_B));
        let c = compare(&a, &b, 0.1);
        assert_eq!(c.count, 144);
        assert_eq!(c.picture.rgb, frame(RANDOM_EXPECTED).rgb, "diff picture differs from pixelmatch's");
        assert_eq!(compare(&a, &b, 0.0).count, 189);
        assert_eq!(compare(&a, &b, 0.5).count, 12);
        assert_eq!(pixelmatch(&a, &b, 0.1, true).count, 361);
        assert_eq!(regions(&c.picture), vec![Region { x: 0, y: 0, w: 33, h: 29, pixels: 144 }]);
    }

    /// 2. Changed pixels are exactly red; the rest are grey and lighter than the source.
    #[test]
    fn picture_is_red_on_grey() {
        let (a, b) = (frame(A), frame(B));
        let pic = compare(&a, &b, 0.1).picture;
        let (mut red, mut yellow) = (0, 0);
        for (p, src) in pic.rgb.chunks_exact(3).zip(a.rgb.chunks_exact(3)) {
            if p == RED {
                red += 1;
            } else if p == YELLOW {
                yellow += 1; // anti-aliased, drawn but not counted
            } else {
                let luma = src[0] as f64 * 0.29889531 + src[1] as f64 * 0.58662247 + src[2] as f64 * 0.11448223;
                assert!(p[0] == p[1] && p[1] == p[2], "unchanged pixel is not grey: {p:?}");
                assert!(p[0] as f64 >= luma.floor(), "grey {} is darker than the source luma {luma}", p[0]);
            }
        }
        assert_eq!(red, 202);
        assert!(yellow > 0);
    }

    /// 3. Folders pair by -NofM; a missing tile and a size mismatch are errors (exit 2).
    #[test]
    fn folders_pair_by_tile_number() {
        let d = scratch("pair");
        let (before, after) = (d.join("before"), d.join("after"));
        std::fs::create_dir_all(&before).unwrap();
        std::fs::create_dir_all(&after).unwrap();
        put(&before, "before-1of2.png", A);
        put(&before, "before-2of2.png", PLAIN);
        put(&after, "after-2of2.png", BLOCK);
        put(&after, "after-1of2.png", A);
        let r = run(&args(&before, &after)).unwrap();
        assert!(r.changed);
        let rows: Vec<&str> = r.text.lines().collect();
        assert!(rows[1].starts_with("1of2") && rows[1].contains("0.00%") && rows[1].ends_with("none"), "{}", r.text);
        assert!(rows[2].starts_with("2of2") && rows[2].contains("3.33%") && rows[2].ends_with("1: (16,0,32,16)"), "{}", r.text);
        assert!(r.text.contains("CHANGED in 1 of 2 tiles. Read: diff-2of2.png\n"), "{}", r.text);
        assert!(after.join("diff-2of2.png").exists() && !after.join("diff-1of2.png").exists());

        std::fs::remove_file(after.join("after-2of2.png")).unwrap();
        let e = run(&args(&before, &after)).unwrap_err().to_string();
        assert!(e.contains("2of2") && e.contains("only in the before folder"), "{e}");
        assert_eq!(main(args(&before, &after)), 2);

        put(&after, "after-2of2.png", A); // 64x48 against the 100x60 before tile
        let e = run(&args(&before, &after)).unwrap_err().to_string();
        assert!(e.contains("100x60") && e.contains("64x48"), "{e}");
        assert_eq!(main(args(&before, &after)), 2);
    }

    #[test]
    fn a_lone_png_in_each_folder_is_tile_1of1() {
        let d = scratch("lone");
        let (before, after) = (d.join("b"), d.join("a"));
        std::fs::create_dir_all(&before).unwrap();
        std::fs::create_dir_all(&after).unwrap();
        put(&before, "shot.png", A);
        put(&after, "other.png", A);
        let r = run(&args(&before, &after)).unwrap();
        assert!(!r.changed && r.text.contains("1of1") && r.text.ends_with("IDENTICAL\n"), "{}", r.text);
    }

    /// 4. A 20x10 block at (20,5) in 100x60: cells x 1..2, y 0, so the box is (16,0,32,16) with 200 pixels.
    #[test]
    fn block_becomes_a_16px_cell_box() {
        let pic = compare(&frame(PLAIN), &frame(BLOCK), 0.1).picture;
        assert_eq!(regions(&pic), vec![Region { x: 16, y: 0, w: 32, h: 16, pixels: 200 }]);
    }

    #[test]
    fn cells_two_apart_join_and_far_ones_do_not() {
        let mut f = Frame { w: 160, h: 16, rgb: vec![0; 160 * 16 * 3] };
        for x in [0usize, 48, 150] {
            f.rgb[x * 3..x * 3 + 3].copy_from_slice(&RED); // cells 0, 3, 9
        }
        let r = regions(&f);
        // cells 0 and 3 are 3 apart: separate. Cell 9 is the last column, clipped to the width.
        assert_eq!(r.iter().map(|r| (r.x, r.w)).collect::<Vec<_>>(), vec![(0, 16), (48, 16), (144, 16)]);
        f.rgb[32 * 3..32 * 3 + 3].copy_from_slice(&RED); // cell 2 bridges cells 0 and 3
        assert_eq!(regions(&f)[0], Region { x: 0, y: 0, w: 64, h: 16, pixels: 3 });
    }

    /// 5. --mask hides a change, --min-percent hides a small one, --check sets the exit code.
    #[test]
    fn mask_min_percent_and_check() {
        let d = scratch("opts");
        let (p, k) = (put(&d, "plain.png", PLAIN), put(&d, "block.png", BLOCK));
        let mut a = args(&p, &k);
        a.out = Some(d.join("out"));
        let r = run(&a).unwrap();
        assert!(r.changed && r.text.contains("3.33%") && r.text.contains("CHANGED. Read: diff-plain-block.png"), "{}", r.text);
        assert!(d.join("out/diff-plain-block.png").exists());
        assert_eq!(main(a.clone()), 0, "no --check: exit 0 even when changed");
        a.check = true;
        assert_eq!(main(a.clone()), 1);

        let mut masked = a.clone();
        masked.masks = vec![Mask { x: 10, y: 0, w: 40, h: 20 }];
        let r = run(&masked).unwrap();
        assert!(!r.changed && r.text.contains("0.00%") && r.text.ends_with("IDENTICAL\n"), "{}", r.text);
        assert_eq!(main(masked), 0);

        let mut small = a.clone();
        small.min_percent = 5.0;
        small.out = Some(d.join("out2"));
        let r = run(&small).unwrap();
        assert!(!r.changed && r.text.contains("3.33%") && r.text.ends_with("IDENTICAL\n"), "{}", r.text);
        assert!(!d.join("out2").exists(), "a tile below --min-percent writes no picture");
        assert_eq!(main(small), 0);

        assert_eq!(main(args(&p, &d.join("missing.png"))), 2);
    }

    #[test]
    fn sheet_is_before_after_diff_with_a_gap() {
        let d = scratch("sheet");
        let (p, k) = (put(&d, "plain.png", PLAIN), put(&d, "block.png", BLOCK));
        let mut a = args(&p, &k);
        a.sheet = true;
        let r = run(&a).unwrap();
        assert!(r.text.contains("Read: diff-plain-block.png, sheet-plain-block.png"), "{}", r.text);
        let s = frame(&std::fs::read(d.join("sheet-plain-block.png")).unwrap());
        assert_eq!((s.w, s.h), (100 * 3 + 16, 60));
        let at = |x: usize, y: usize| s.rgb[(y * s.w as usize + x) * 3..][..3].to_vec();
        assert_eq!(at(25, 10), vec![255, 255, 255]); // before: the block is not there yet
        assert_eq!(at(108 + 25, 10), vec![0, 0, 0]); // after
        assert_eq!(at(216 + 25, 10), RED.to_vec()); // diff
        assert_eq!(at(104, 10), vec![40, 40, 40]); // the gap
    }

    #[test]
    fn mask_outside_the_tile_negative_or_empty_changes_nothing_it_should_not() {
        let mut f = Frame { w: 4, h: 3, rgb: vec![9; 4 * 3 * 3] };
        let green = |f: &Frame| f.rgb.chunks_exact(3).filter(|p| *p == [0, 255, 0]).count();
        for m in [(4, 0, 5, 5), (0, 3, 5, 5), (9, 9, 1, 1), (0, 0, 0, 5), (0, 0, 5, 0), (-9, -9, 5, 5), (1, 1, -2, 2)] {
            blank(&mut f, &Mask { x: m.0, y: m.1, w: m.2, h: m.3 });
            assert_eq!(green(&f), 0, "mask {m:?} must not touch the tile");
        }
        blank(&mut f, &Mask { x: -1, y: -1, w: 3, h: 3 }); // hangs off the top left: clipped to 2x2
        assert_eq!(green(&f), 4);
        blank(&mut f, &Mask { x: 3, y: 2, w: 100, h: 100 }); // hangs off the bottom right: the last pixel
        assert_eq!(green(&f), 5);
    }

    /// Writes a PNG with the png crate in any colour type and depth.
    fn png_of(w: u32, h: u32, color: png::ColorType, depth: png::BitDepth, data: &[u8], palette: Option<(&[u8], &[u8])>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(color);
        e.set_depth(depth);
        if let Some((pal, trns)) = palette {
            e.set_palette(pal.to_vec());
            if !trns.is_empty() {
                e.set_trns(trns.to_vec());
            }
        }
        e.write_header().unwrap().write_image_data(data).unwrap();
        out
    }

    /// 1x1 images, 16-bit, palette and alpha PNGs: all decode to the same RGB, and see-through pixels are an error.
    #[test]
    fn unusual_png_kinds_diff_correctly_or_are_refused() {
        use png::{BitDepth::*, ColorType::*};
        let d = scratch("kinds");
        let one = |name: &str, png: Vec<u8>| put(&d, name, &png);
        let rgb = one("rgb.png", png_of(1, 1, Rgb, Eight, &[200, 100, 50], None));
        let rgba = one("rgba.png", png_of(1, 1, Rgba, Eight, &[200, 100, 50, 255], None));
        let deep = one("deep.png", png_of(1, 1, Rgb, Sixteen, &[200, 7, 100, 7, 50, 7], None));
        let pal = one("pal.png", png_of(1, 1, Indexed, Eight, &[0], Some((&[200, 100, 50], &[]))));
        let ga = one("ga.png", png_of(1, 1, GrayscaleAlpha, Eight, &[90, 255], None));
        for other in [&rgba, &deep, &pal] {
            let r = run(&args(&rgb, other)).unwrap();
            assert!(!r.changed && r.text.ends_with("IDENTICAL\n"), "{}", r.text);
        }
        let gray = one("gray.png", png_of(1, 1, Grayscale, Eight, &[90], None));
        assert!(!run(&args(&gray, &ga)).unwrap().changed);
        assert!(run(&args(&rgb, &gray)).unwrap().changed, "1x1 images compare and cluster");

        let clear = one("clear.png", png_of(1, 1, Rgba, Eight, &[200, 100, 50, 0], None));
        let ga_clear = one("ga-clear.png", png_of(1, 1, GrayscaleAlpha, Eight, &[90, 10], None));
        let pal_clear = one("pal-clear.png", png_of(1, 1, Indexed, Eight, &[0], Some((&[200, 100, 50], &[0]))));
        for bad in [&clear, &ga_clear, &pal_clear] {
            let e = run(&args(&rgb, bad)).unwrap_err();
            assert!(format!("{e:#}").contains("transparent"), "{e:#}");
            assert_eq!(main(args(&rgb, bad)), 2);
        }
    }

    #[test]
    fn empty_folders_are_an_error_not_an_identical_result() {
        let d = scratch("empty");
        let (before, after) = (d.join("b"), d.join("a"));
        std::fs::create_dir_all(&before).unwrap();
        std::fs::create_dir_all(&after).unwrap();
        let e = run(&args(&before, &after)).unwrap_err().to_string();
        assert!(e.contains("no PNG tiles"), "{e}");
        assert_eq!(main(DiffArgs { check: true, ..args(&before, &after) }), 2);
    }

    #[test]
    fn threshold_and_min_percent_must_be_finite_numbers() {
        assert_eq!(finite_number("0.25"), Ok(0.25));
        assert!(finite_number("nan").is_err() && finite_number("inf").is_err() && finite_number("x").is_err());
    }

    #[test]
    fn mask_text_must_be_four_numbers() {
        assert_eq!(parse_mask("1,2,3,4"), Ok(Mask { x: 1, y: 2, w: 3, h: 4 }));
        assert!(parse_mask("1,2,3").is_err() && parse_mask("a,b,c,d").is_err());
    }

    /// What winshot itself writes (encode.rs: palette PNG when <= 256 colours, no tRNS, else RGB) must load.
    #[test]
    fn pngs_written_by_winshots_own_encoder_load_with_and_without_a_palette() {
        let d = scratch("own");
        let few = Frame { w: 3, h: 2, rgb: [[1, 2, 3], [4, 5, 6], [1, 2, 3], [9, 9, 9], [1, 2, 3], [4, 5, 6]].concat() };
        let many = Frame { w: 17, h: 16, rgb: (0..17 * 16).flat_map(|i| [i as u8, (i / 256) as u8, 7]).collect() };
        for (name, f, palette) in [("few.png", &few, true), ("many.png", &many, false)] {
            let e = encode(f, Format::Png).unwrap();
            assert_eq!(e.palette.is_some(), palette, "{name}: wrong encoder path");
            let p = put(&d, name, &e.bytes);
            assert_eq!(load(&p).unwrap().rgb, f.rgb, "{name}");
        }
        // an indexed PNG whose tRNS says "all opaque" is also fine
        let opaque = png_of(1, 1, png::ColorType::Indexed, png::BitDepth::Eight, &[0], Some((&[1, 2, 3], &[255])));
        assert_eq!(load(&put(&d, "opaque-trns.png", &opaque)).unwrap().rgb, vec![1, 2, 3]);
    }

    /// Same join rule as compare.ts: cells 1 apart diagonally and 2 apart join, 3 apart do not.
    #[test]
    fn diagonal_cells_one_and_two_apart_join_three_apart_do_not() {
        let at = |cells: &[(usize, usize)]| {
            let mut rgb = vec![255u8; 80 * 80 * 3];
            for &(cx, cy) in cells {
                rgb[((cy * 16) * 80 + cx * 16) * 3..][..3].copy_from_slice(&RED);
            }
            regions(&Frame { w: 80, h: 80, rgb })
        };
        assert_eq!(at(&[(0, 0), (1, 1)]).len(), 1);
        assert_eq!(at(&[(0, 0), (2, 2)]).len(), 1);
        assert_eq!(at(&[(0, 0), (3, 3)]).len(), 2);
        assert_eq!(at(&[(0, 0), (3, 0)]).len(), 2);
    }

    /// A rerun must not leave an earlier run's pictures behind for a tile that is now identical (or has no sheet now).
    #[test]
    fn a_rerun_removes_the_old_pictures_of_tiles_that_no_longer_differ() {
        let d = scratch("stale");
        let (p, k) = (put(&d, "plain.png", PLAIN), put(&d, "block.png", BLOCK));
        let mut a = args(&p, &k);
        a.sheet = true;
        run(&a).unwrap();
        assert!(d.join("diff-plain-block.png").exists() && d.join("sheet-plain-block.png").exists());
        a.sheet = false;
        run(&a).unwrap();
        assert!(d.join("diff-plain-block.png").exists() && !d.join("sheet-plain-block.png").exists(), "old sheet must go");
        let same = put(&d, "plain2.png", PLAIN);
        std::fs::write(d.join("diff-plain-plain2.png"), b"old").unwrap();
        let r = run(&args(&p, &same)).unwrap();
        assert!(r.text.ends_with("IDENTICAL\n") && !d.join("diff-plain-plain2.png").exists(), "old diff must go");
    }

    /// Cleanup only touches this pair's own two picture names: the inputs (which sit in the output folder) and other pictures stay.
    #[test]
    fn cleanup_leaves_inputs_and_other_pairs_pictures_alone() {
        let d = scratch("keep");
        let (p, same) = (put(&d, "plain.png", PLAIN), put(&d, "plain2.png", PLAIN));
        let other = put(&d, "diff-other-pair.png", b"someone else's");
        let sheet_other = put(&d, "sheet-plain-plain3.png", b"someone else's");
        run(&args(&p, &same)).unwrap();
        assert!(p.exists() && same.exists() && other.exists() && sheet_other.exists());
    }
}
