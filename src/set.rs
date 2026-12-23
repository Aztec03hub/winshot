//! `winshot before` / `winshot after`: a named capture set, so an agent can capture, act, capture
//! again and read what changed. `before` writes the lossless frame, the Claude-sized tiles and
//! `set.toml` (the target and the cuts). `after` captures the SAME target and applies the SAME
//! cuts, so tile N of before is tile N of after, then compares the lossless crops with the diff
//! engine. Numbers come from the lossless pixels; the pictures are scaled to tile size.

use crate::capture::{self, Capturer, Display, Frame, Rect};
use crate::diff::{self, Mask, Region, Row};
use crate::encode::{decode_png, resize, Filter};
use crate::tile::{self, Cuts};
use anyhow::{anyhow, bail, ensure, Context, Result};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Args)]
#[group(id = "target", multiple = false)]
pub struct SetTarget {
    /// one monitor: index, name (DISPLAY1) or "primary" (the default: a set is one target, not every display)
    #[arg(long)]
    display: Option<String>,
    /// window whose title contains STR (case-insensitive), or an hwnd like 0x4114c
    #[arg(long)]
    window: Option<String>,
    /// top window of this process id
    #[arg(long)]
    pid: Option<u32>,
    /// top window of this executable (capcut or capcut.exe)
    #[arg(long)]
    exe: Option<String>,
    /// x,y,w,h in physical virtual-desktop pixels
    #[arg(long, value_parser = crate::parse_region, allow_hyphen_values = true)]
    region: Option<Rect>,
}

#[derive(Args)]
pub struct BeforeArgs {
    /// the set's name
    #[arg(long)]
    name: String,
    #[command(flatten)]
    target: SetTarget,
    /// the set folder (default %LOCALAPPDATA%\winshot\diffs\NAME)
    #[arg(long)]
    out: Option<PathBuf>,
    /// include the mouse cursor
    #[arg(long)]
    cursor: bool,
    /// wait this many milliseconds before capturing
    #[arg(long, default_value_t = 0)]
    delay: u64,
}

#[derive(Args)]
pub struct AfterArgs {
    /// the set's name
    #[arg(long)]
    name: String,
    /// the set folder (default %LOCALAPPDATA%\winshot\diffs\NAME)
    #[arg(long)]
    out: Option<PathBuf>,
    /// include the mouse cursor
    #[arg(long)]
    cursor: bool,
    /// wait this many milliseconds before capturing
    #[arg(long, default_value_t = 0)]
    delay: u64,
    /// also write sheet-<tile>.png (before | after | diff side by side) for each changed tile
    #[arg(long)]
    sheet: bool,
    /// per-pixel colour tolerance, the same value groundwork-ui and griffy use
    #[arg(long, default_value_t = 0.1, value_parser = diff::finite_number)]
    threshold: f64,
    /// treat a tile as unchanged when fewer than this percent of its pixels differ
    #[arg(long, default_value_t = 0.0, value_parser = diff::finite_number)]
    min_percent: f64,
    /// x,y,w,h in the tile, blanked on both sides before comparing (repeatable)
    #[arg(long = "mask", value_parser = diff::parse_mask)]
    masks: Vec<Mask>,
    /// exit 1 when anything changed (0 identical, 2 error)
    #[arg(long)]
    check: bool,
}

// ---------------------------------------------------------------------------------------------
// set.toml
// ---------------------------------------------------------------------------------------------

/// The target as it was resolved at `before` time: a window by hwnd, never by title.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Resolved {
    Display { name: String },
    Region { x: i32, y: i32, w: u32, h: u32 },
    Window { hwnd: String, title: String },
}

impl Resolved {
    fn describe(&self) -> String {
        match self {
            Resolved::Display { name } => format!("display {name}"),
            Resolved::Region { x, y, w, h } => format!("region {x},{y},{w},{h}"),
            Resolved::Window { hwnd, title } => format!("window {title:?} {hwnd}"),
        }
    }
}

/// One tile: where it comes from in the trimmed frame (rounded outward), and the cut that makes it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TileRec {
    n: u32,
    src_x: u32,
    src_y: u32,
    src_w: u32,
    src_h: u32,
    span_start: u32,
    span_end: u32,
    out_w: u32,
    out_h: u32,
    scale: f64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SetFile {
    name: String,
    frame_w: u32,
    frame_h: u32,
    trim_x: u32,
    trim_y: u32,
    trim_w: u32,
    trim_h: u32,
    text_scale: f64,
    scale: f64,
    long_edge: u32,
    tier: String,
    scaled_w: u32,
    scaled_h: u32,
    wide: bool,
    /// `before --cursor`, so `after` captures the same way. Older sets don't have it.
    #[serde(default)]
    cursor: bool,
    target: Resolved,
    #[serde(rename = "tile")]
    tiles: Vec<TileRec>,
}

impl SetFile {
    fn cuts(&self) -> Cuts {
        Cuts { scaled: (self.scaled_w, self.scaled_h), wide: self.wide, spans: self.tiles.iter().map(|t| (t.span_start, t.span_end)).collect() }
    }

    fn trim(&self) -> (u32, u32, u32, u32) {
        (self.trim_x, self.trim_y, self.trim_w, self.trim_h)
    }

    /// A hand-edited or damaged file must fail here, not panic later.
    fn validate(&self) -> Result<()> {
        ensure!(self.trim_w > 0 && self.trim_h > 0 && self.trim_x + self.trim_w <= self.frame_w && self.trim_y + self.trim_h <= self.frame_h, "set.toml: the trim rect is outside the frame");
        self.cuts().check()
    }
}

fn tier_name(t: tile::Tier) -> &'static str {
    match t {
        tile::Tier::High => "high",
        tile::Tier::Standard => "standard",
    }
}

fn make_set(name: &str, cursor: bool, target: Resolved, frame: &Frame, plan: &crate::ClaudePlan, shot: &crate::Shot) -> SetFile {
    let (tx, ty, tw, th) = plan.trim;
    let cuts = &plan.plan.cuts;
    let tiles = (0..cuts.spans.len())
        .map(|i| {
            let (src_x, src_y, src_w, src_h) = cuts.source_rect(tw, th, i);
            let (out_w, out_h) = cuts.tile_size(i);
            TileRec { n: i as u32 + 1, src_x, src_y, src_w, src_h, span_start: cuts.spans[i].0, span_end: cuts.spans[i].1, out_w, out_h, scale: plan.plan.scale }
        })
        .collect();
    SetFile {
        name: name.into(),
        frame_w: frame.w,
        frame_h: frame.h,
        trim_x: tx,
        trim_y: ty,
        trim_w: tw,
        trim_h: th,
        text_scale: plan.text_scale,
        scale: plan.plan.scale,
        long_edge: shot.long_edge,
        tier: tier_name(shot.tier).into(),
        scaled_w: cuts.scaled.0,
        scaled_h: cuts.scaled.1,
        wide: cuts.wide,
        cursor,
        target,
        tiles,
    }
}

// ---------------------------------------------------------------------------------------------
// The set folder
// ---------------------------------------------------------------------------------------------

fn set_dir(name: &str, out: &Option<PathBuf>) -> Result<PathBuf> {
    ensure!(!name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && !name.starts_with('.') && !name.ends_with('.'), "--name '{name}' must be 1-64 letters, digits, '_' or '-' (dots only inside)");
    // Windows device names (also with an extension) can't be folders.
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    ensure!(!device, "--name '{name}' is a Windows device name; pick another");
    Ok(match out {
        Some(d) => d.clone(),
        None => std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| ".".into()).join("winshot").join("diffs").join(name),
    })
}

/// "before.png" for one tile, "before-2of3.png" for several.
fn tile_file(prefix: &str, i: usize, k: usize) -> String {
    if k == 1 {
        format!("{prefix}.png")
    } else {
        format!("{prefix}-{}of{k}.png", i + 1)
    }
}

/// Holds `.winshot-lock` in a set folder, so two runs can't write one set at once. Dropping it removes it.
#[derive(Debug)]
struct Lock {
    path: PathBuf,
    token: String,
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Another run may have taken this lock over as stale; then it's theirs to remove.
        if std::fs::read_to_string(&self.path).is_ok_and(|t| t == self.token) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A lock stamped longer ago than this was left by a crashed run.
const STALE_LOCK: Duration = Duration::from_secs(60);

/// `delay` is the run's `--delay` in ms: the lock is stamped that far ahead, so the stale count
/// starts when the capture really happens (a time in the future reads as fresh).
fn lock(dir: &Path, name: &str, delay: u64) -> Result<Lock> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(".winshot-lock");
    let take = || std::fs::OpenOptions::new().write(true).create_new(true).open(&path);
    let mut got = take();
    if got.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) {
        // ponytail: two runs that find the same stale lock at once can both take it; that needs a
        // crash first. An OS file lock would close it.
        let stale = std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age >= STALE_LOCK));
        ensure!(stale, "set '{name}' is in use by another winshot run (lock {}); try again in a moment", path.display());
        std::fs::remove_file(&path).with_context(|| format!("removing the old lock {}", path.display()))?;
        got = take();
    }
    let token = format!("{} {}", std::process::id(), SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    let written = got.and_then(|mut f| {
        let done = f.write_all(token.as_bytes()).and_then(|()| {
            let now = SystemTime::now();
            f.set_modified(now.checked_add(Duration::from_millis(delay)).unwrap_or(now))
        });
        if done.is_err() {
            // The file is ours but has no guard yet; left behind, it would block the next run.
            drop(f);
            let _ = std::fs::remove_file(&path);
        }
        done
    });
    written.with_context(|| format!("creating the lock {}", path.display()))?;
    Ok(Lock { path, token })
}

/// Files a set writes (and nothing else is ever deleted from a set folder).
fn is_ours(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".png") else { return false };
    matches!(stem, "before" | "after" | "diff" | "sheet" | "full-before" | "full-after") || (["before-", "after-", "diff-", "sheet-"].iter().any(|p| stem.starts_with(p)) && diff::tile_key(stem).is_some())
}

fn is_before_side(name: &str) -> bool {
    name == "before.png" || name == "full-before.png" || name.starts_with("before-")
}

/// Remove an earlier run's pictures, so a stale diff can't be read as this run's.
fn clear_old(dir: &Path, keep_before: bool) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Ok(()) };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if is_ours(&name) && !(keep_before && is_before_side(&name)) {
            std::fs::remove_file(e.path()).with_context(|| format!("removing {}", e.path().display()))?;
        }
    }
    Ok(())
}

fn save(dir: &Path, name: &str, f: &Frame) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    diff::write_png(dir, name, f)
}

fn load_set(dir: &Path) -> Result<SetFile> {
    let p = dir.join("set.toml");
    let text = std::fs::read_to_string(&p).with_context(|| format!("no set in {} (run `winshot before --name ...` first)", dir.display()))?;
    let set: SetFile = toml::from_str(&text).with_context(|| format!("reading {}", p.display()))?;
    set.validate()?;
    Ok(set)
}

// ---------------------------------------------------------------------------------------------
// before
// ---------------------------------------------------------------------------------------------

/// Capture the target the arguments name; the second value is what `after` needs to find it again.
fn capture_new(a: &BeforeArgs, ds: &[Display]) -> Result<(crate::Job, Resolved)> {
    let t = &a.target;
    if a.delay > 0 {
        std::thread::sleep(Duration::from_millis(a.delay));
    }
    let mut cap = Capturer::new(a.cursor)?;
    if let Some(r) = t.region {
        let (frame, displays) = crate::capture_area(&mut cap, ds, r)?;
        return Ok((crate::Job { frame, displays, rect: r, label: "region".into(), suffix: None }, Resolved::Region { x: r.x, y: r.y, w: r.w, h: r.h }));
    }
    if t.window.is_some() || t.pid.is_some() || t.exe.is_some() {
        let mt = crate::Target { display: None, window: t.window.clone(), pid: t.pid, exe: t.exe.clone(), region: None, all: false, from: None };
        let (job, hwnd) = crate::capture_window(&mut cap, ds, &mt, false, true)?;
        let title = capture::windows()?.into_iter().find(|w| w.hwnd.0 as usize == hwnd).map(|w| w.title).unwrap_or_default();
        return Ok((job, Resolved::Window { hwnd: format!("{hwnd:#x}"), title }));
    }
    let d = crate::find_display(ds, t.display.as_deref().unwrap_or("primary"))?;
    let frame = crate::capture_display(&mut cap, d)?;
    Ok((crate::Job { frame, displays: vec![d.index], rect: d.rect, label: d.name.clone(), suffix: None }, Resolved::Display { name: d.name.clone() }))
}

/// Everything `before` writes, from a frame already in memory.
fn write_before(dir: &Path, set: &SetFile, frame: &Frame, tiles: &[Frame]) -> Result<String> {
    clear_old(dir, false)?;
    // The old set.toml goes first, so a failure half way can't leave it next to a new full-before.png.
    let _ = std::fs::remove_file(dir.join("set.toml"));
    save(dir, "full-before.png", frame)?;
    let k = tiles.len();
    let mut text = format!("set {}   {}   {}x{}   ({k} {}, tiles fixed by this capture)\n", set.name, set.target.describe(), frame.w, frame.h, if k == 1 { "tile" } else { "tiles" });
    for (i, t) in tiles.iter().enumerate() {
        let file = tile_file("before", i, k);
        save(dir, &file, t)?;
        text += &format!("  {file}   {}x{}\n", t.w, t.h);
    }
    let toml_path = dir.join("set.toml");
    std::fs::write(&toml_path, toml::to_string(set)?).with_context(|| format!("writing {}", toml_path.display()))?;
    text += &format!("saved in {}\n", dir.display());
    Ok(text)
}

fn before(a: &BeforeArgs) -> Result<String> {
    let dir = set_dir(&a.name, &a.out)?;
    let _lock = lock(&dir, &a.name, a.delay)?;
    let ds = capture::displays()?;
    let (job, target) = capture_new(a, &ds)?;
    let shot = <crate::Cli as clap::Parser>::parse_from(["winshot"]).shot;
    let plan = crate::claude_plan(&shot, &ds, &crate::calibrate::load(), &job)?;
    let set = make_set(&a.name, a.cursor, target, &job.frame, &plan, &shot);
    write_before(&dir, &set, &job.frame, &plan.plan.tiles)
}

// ---------------------------------------------------------------------------------------------
// after
// ---------------------------------------------------------------------------------------------

fn parse_hwnd(s: &str) -> Result<usize> {
    s.strip_prefix("0x").and_then(|h| usize::from_str_radix(h, 16).ok()).ok_or_else(|| anyhow!("set.toml: '{s}' is not an hwnd like 0x4114c"))
}

fn window_gone(hwnd: &str, title: &str) -> anyhow::Error {
    anyhow!("the window {title:?} ({hwnd}) is gone (see `winshot list windows`); run `winshot before` again to start a new set")
}

/// Capture the same target again. A window is found by its hwnd, never by title.
fn recapture(target: &Resolved, cursor: bool, delay: u64) -> Result<Frame> {
    let ds = capture::displays()?;
    // Look the window up before opening the capture device: a missing window fails fast.
    let window = match target {
        Resolved::Window { hwnd, title } => {
            let h = parse_hwnd(hwnd)?;
            Some(capture::windows()?.into_iter().find(|w| w.hwnd.0 as usize == h).ok_or_else(|| window_gone(hwnd, title))?)
        }
        _ => None,
    };
    if delay > 0 {
        std::thread::sleep(Duration::from_millis(delay));
    }
    let mut cap = Capturer::new(cursor)?;
    match (target, window) {
        (Resolved::Display { name }, _) => crate::capture_display(&mut cap, crate::find_display(&ds, name)?),
        (Resolved::Region { x, y, w, h }, _) => Ok(crate::capture_area(&mut cap, &ds, Rect { x: *x, y: *y, w: *w, h: *h })?.0),
        (Resolved::Window { .. }, Some(w)) => Ok(crate::capture_one_window(&mut cap, &ds, &w, false, true)?.frame),
        _ => bail!("set.toml: the target can't be captured again"),
    }
}

struct Opts {
    sheet: bool,
    threshold: f64,
    min_percent: f64,
    masks: Vec<Mask>,
}

fn same_size(what: &str, set: &SetFile, f: &Frame) -> Result<()> {
    ensure!(
        (f.w, f.h) == (set.frame_w, set.frame_h),
        "the {what} frame is {}x{} but the before frame was {}x{}: the window was resized or moved to another display. The saved cuts no longer fit; run `winshot before --name {}` again",
        f.w,
        f.h,
        set.frame_w,
        set.frame_h,
        set.name
    );
    Ok(())
}

/// The diff picture at tile size. Box averaging alone lets a 1-2 px change fade into the grey, and
/// that change is the whole point of the picture, so every changed (pure red) pixel is also painted
/// solid red at the tile rect `Cuts::crop_to_tile` gives it: the picture then agrees with the
/// region boxes by construction (both round outward and clamp the same way).
fn shrink_picture(pic: &Frame, cuts: &Cuts, (fw, fh): (u32, u32), i: usize) -> Result<Frame> {
    let (ow, oh) = cuts.tile_size(i);
    let mut out = resize(pic, ow, oh, Filter::Box)?;
    // One tile span per source column and row: (start, end).
    let xs: Vec<(usize, usize)> = (0..pic.w as usize).map(|x| cuts.crop_to_tile(fw, fh, i, (x, 0, 1, 1))).map(|r| (r.0, r.0 + r.2)).collect();
    let ys: Vec<(usize, usize)> = (0..pic.h as usize).map(|y| cuts.crop_to_tile(fw, fh, i, (0, y, 1, 1))).map(|r| (r.1, r.1 + r.3)).collect();
    for (y, &(y0, y1)) in ys.iter().enumerate() {
        for (x, &(x0, x1)) in xs.iter().enumerate() {
            if pic.rgb[(y * pic.w as usize + x) * 3..][..3] == [255, 0, 0] {
                for oy in y0..y1 {
                    for ox in x0..x1 {
                        out.rgb[(oy * ow as usize + ox) * 3..][..3].copy_from_slice(&[255, 0, 0]);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// The slow half of `after`, with both frames in memory: cut, write, compare the lossless crops.
fn compare_after(dir: &Path, set: &SetFile, before: &Frame, after: &Frame, o: &Opts) -> Result<diff::Report> {
    // Before the size checks: a run that fails must not leave the last run's pictures behind.
    clear_old(dir, true)?;
    same_size("before", set, before)?;
    same_size("after", set, after)?;
    let (tx, ty, tw, th) = set.trim();
    let cuts = set.cuts();
    let k = cuts.spans.len();
    let (trim_before, trim_after) = (before.crop(tx, ty, tw, th), after.crop(tx, ty, tw, th));
    let (tiles_before, tiles_after) = (tile::apply_cuts(&trim_before, &cuts, Filter::Lanczos3)?, tile::apply_cuts(&trim_after, &cuts, Filter::Lanczos3)?);
    save(dir, "full-after.png", after)?;
    let mut rows = Vec::new();
    for i in 0..k {
        let after_file = tile_file("after", i, k);
        save(dir, &after_file, &tiles_after[i])?;
        let (sx, sy, sw, sh) = cuts.source_rect(tw, th, i);
        let (mut a, mut b) = (before.crop(tx + sx, ty + sy, sw, sh), after.crop(tx + sx, ty + sy, sw, sh));
        for m in &o.masks {
            let (x, y, w, h) = cuts.tile_to_crop(tw, th, i, (m.x, m.y, m.w, m.h));
            let m = Mask { x, y, w, h };
            diff::blank(&mut a, &m);
            diff::blank(&mut b, &m);
        }
        let mut c = diff::compare(&a, &b, o.threshold);
        // Rows (columns when wide) the tile before this one also holds are counted there, not here.
        // They're taken out after comparing: painted before, the paint would read as content to the
        // anti-aliasing test and could drop a 1 px line right after the strip.
        let mut shared = 0;
        if i > 0 {
            let (px, py, pw, ph) = cuts.source_rect(tw, th, i - 1);
            let (w, h) = if set.wide { ((px + pw).saturating_sub(sx).min(sw), sh) } else { (sw, (py + ph).saturating_sub(sy).min(sh)) };
            shared = w * h;
            // Comparing the strip with itself draws it the way unchanged pixels look.
            let strip = a.crop(0, 0, w, h);
            let plain = diff::compare(&strip, &strip, o.threshold).picture;
            for y in 0..h as usize {
                let row = &mut c.picture.rgb[y * sw as usize * 3..][..w as usize * 3];
                c.count -= row.chunks_exact(3).filter(|p| *p == [255, 0, 0]).count();
                row.copy_from_slice(&plain.rgb[y * w as usize * 3..][..w as usize * 3]);
            }
        }
        let percent = c.count as f64 / (a.w as f64 * a.h as f64 - shared as f64).max(1.0) * 100.0;
        let changed = c.count > 0 && percent >= o.min_percent;
        let mut row = Row { tile: format!("{}of{k}", i + 1), before: tile_file("before", i, k), after: after_file, percent, regions: vec![], changed, pictures: vec![] };
        if changed {
            row.regions = diff::regions(&c.picture)
                .into_iter()
                .map(|r| {
                    let (x, y, w, h) = cuts.crop_to_tile(tw, th, i, (r.x, r.y, r.w, r.h));
                    Region { x, y, w, h, pixels: r.pixels }
                })
                .collect();
            let picture = shrink_picture(&c.picture, &cuts, (tw, th), i)?;
            row.pictures.push(tile_file("diff", i, k));
            save(dir, &row.pictures[0], &picture)?;
            if o.sheet {
                let name = tile_file("sheet", i, k);
                save(dir, &name, &diff::sheet(&tiles_before[i], &tiles_after[i], &picture))?;
                row.pictures.push(name);
            }
        }
        rows.push(row);
    }
    Ok(diff::Report { text: diff::render(&rows, true, dir), changed: rows.iter().any(|r| r.changed) })
}

fn after(a: &AfterArgs) -> Result<diff::Report> {
    let dir = set_dir(&a.name, &a.out)?;
    // A mistyped name or --out must not leave a folder behind, and taking the lock creates one.
    if !dir.join("set.toml").exists() {
        load_set(&dir)?;
    }
    let _lock = lock(&dir, &a.name, a.delay)?;
    let set = load_set(&dir)?;
    // Before anything that can fail (window gone, capture error).
    clear_old(&dir, true)?;
    let full_before = dir.join("full-before.png");
    let before = decode_png(&std::fs::read(&full_before).with_context(|| format!("reading {}", full_before.display()))?)?;
    let frame = recapture(&set.target, set.cursor || a.cursor, a.delay)?;
    let opts = Opts { sheet: a.sheet, threshold: a.threshold, min_percent: a.min_percent, masks: a.masks.clone() };
    compare_after(&dir, &set, &before, &frame, &opts)
}

// ---------------------------------------------------------------------------------------------
// Entry points: exit codes like `diff`
// ---------------------------------------------------------------------------------------------

pub fn before_main(a: BeforeArgs) -> i32 {
    match before(&a) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err(e) => {
            eprintln!("winshot: {e:#}");
            2
        }
    }
}

/// 0 identical (or changed without --check), 1 changed with --check, 2 any error.
fn finish(r: Result<diff::Report>, check: bool) -> i32 {
    match r {
        Ok(report) => {
            print!("{}", report.text);
            i32::from(check && report.changed)
        }
        Err(e) => {
            eprintln!("winshot: {e:#}");
            2
        }
    }
}

pub fn after_main(a: AfterArgs) -> i32 {
    finish(after(&a), a.check)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("winshot-set-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// w x h page with a noisy 20-row "text line" every 32 rows, like tile.rs's tests.
    fn page(w: u32, h: u32) -> Frame {
        let mut f = Frame::black(w, h);
        for y in (0..h).filter(|y| y % 32 < 20) {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                let v = if (x * 7 + y * 3) % 5 < 2 { 230 } else { 20 };
                f.rgb[i..i + 3].copy_from_slice(&[v, v, v]);
            }
        }
        f
    }

    fn paint(f: &mut Frame, (x, y, w, h): (u32, u32, u32, u32), rgb: [u8; 3]) {
        for yy in y..y + h {
            for xx in x..x + w {
                let i = ((yy * f.w + xx) * 3) as usize;
                f.rgb[i..i + 3].copy_from_slice(&rgb);
            }
        }
    }

    /// The trim, plan and set `before` would make, with the text scale given so no OCR runs.
    fn plan_and_set(frame: &Frame, text_scale: f64) -> (crate::ClaudePlan, SetFile) {
        let mut shot = <crate::Cli as clap::Parser>::parse_from(["winshot"]).shot;
        shot.text_scale = Some(text_scale);
        let job = crate::Job { frame: frame.clone(), displays: vec![], rect: Rect { x: 0, y: 0, w: 0, h: 0 }, label: "test".into(), suffix: None };
        let plan = crate::claude_plan(&shot, &[], &Default::default(), &job).unwrap();
        let set = make_set("t", false, Resolved::Region { x: 0, y: 0, w: frame.w, h: frame.h }, frame, &plan, &shot);
        (plan, set)
    }

    fn opts() -> Opts {
        Opts { sheet: false, threshold: 0.1, min_percent: 0.0, masks: vec![] }
    }

    /// 1. set.toml survives a trip through its own text, for every kind of target.
    #[test]
    fn set_toml_round_trips() {
        let (_, mut set) = plan_and_set(&page(300, 3000), 1.0);
        for target in [
            Resolved::Window { hwnd: "0x4114c".into(), title: "Da\"Vinci\" Resolve".into() },
            Resolved::Display { name: "DISPLAY1".into() },
            Resolved::Region { x: -400, y: 2000, w: 1200, h: 500 },
        ] {
            set.target = target;
            set.cursor = !set.cursor;
            let text = toml::to_string(&set).unwrap();
            let back: SetFile = toml::from_str(&text).unwrap();
            assert_eq!(back, set, "{text}");
            back.validate().unwrap();
        }
        assert!(set.tiles.len() > 1, "the page is long enough to be tiled");
    }

    /// 2. Saved cuts reproduce the plan's tiles exactly, and cut a different frame of the same size in the same rows.
    #[test]
    fn saved_cuts_give_the_saved_sizes_and_the_same_rows() {
        for (w, h) in [(300, 3000), (3000, 300)] {
            let frame = page(w, h);
            let (plan, set) = plan_and_set(&frame, 1.0);
            let (tx, ty, tw, th) = set.trim();
            let trimmed = frame.crop(tx, ty, tw, th);
            let again = tile::apply_cuts(&trimmed, &set.cuts(), Filter::Lanczos3).unwrap();
            assert!(again.len() > 1);
            for (i, (t, p)) in again.iter().zip(&plan.plan.tiles).enumerate() {
                assert_eq!((t.w, t.h), (set.tiles[i].out_w, set.tiles[i].out_h), "tile {i} size");
                assert_eq!((t.w, t.h, &t.rgb), (p.w, p.h, &p.rgb), "tile {i} differs from the plan's");
            }
            // A different content, same size: a re-measuring plan would move the cuts; the saved ones can't.
            let mut other = frame.clone();
            paint(&mut other, (tx + 5, ty + 5, 40, 40), [255, 0, 0]);
            let other_tiles = tile::apply_cuts(&other.crop(tx, ty, tw, th), &set.cuts(), Filter::Lanczos3).unwrap();
            let sizes = |v: &[Frame]| v.iter().map(|t| (t.w, t.h)).collect::<Vec<_>>();
            assert_eq!(sizes(&other_tiles), sizes(&again));
        }
    }

    /// 3. Frame size changes, a missing set and a gone window all end in exit 2 with a plain message.
    #[test]
    fn errors_are_plain_and_exit_2() {
        let d = scratch("errors");
        let frame = page(300, 1000);
        let (plan, set) = plan_and_set(&frame, 1.0);
        write_before(&d, &set, &frame, &plan.plan.tiles).unwrap();

        let e = compare_after(&d, &set, &frame, &page(300, 999), &opts()).unwrap_err().to_string();
        assert!(e.contains("300x999") && e.contains("300x1000") && e.contains("winshot before --name t"), "{e}");
        assert_eq!(finish(compare_after(&d, &set, &frame, &page(300, 999), &opts()), true), 2);

        let missing = scratch("nothing-here");
        let args = |out: &Path| AfterArgs { name: "t".into(), out: Some(out.into()), cursor: false, delay: 0, sheet: false, threshold: 0.1, min_percent: 0.0, masks: vec![], check: true };
        assert_eq!(after_main(args(&missing)), 2);
        assert!(load_set(&missing).unwrap_err().to_string().contains("no set in"));

        let ghost = SetFile { target: Resolved::Window { hwnd: "0x1".into(), title: "Ghost".into() }, ..set.clone() };
        std::fs::write(d.join("set.toml"), toml::to_string(&ghost).unwrap()).unwrap();
        let e = after(&args(&d)).unwrap_err().to_string();
        assert!(e.contains("Ghost") && e.contains("is gone"), "{e}");
        assert_eq!(after_main(args(&d)), 2);

        assert!(set_dir("../x", &None).is_err() && set_dir("", &None).is_err() && set_dir("ok-1.a_b", &None).is_ok());
        for bad in ["a b", "a/b", "a\\b", ".hidden", "x.", "CON", "nul.txt", "com1", "LPT9", &"n".repeat(65)] {
            assert!(set_dir(bad, &None).is_err(), "{bad} should be refused");
        }
        assert!(set_dir("console", &None).is_ok() && set_dir("com10", &None).is_ok());

        // A hand-damaged set.toml (a missing field, nonsense) is a plain error, never a panic.
        let text = toml::to_string(&set).unwrap();
        for broken in [text.replace("frame_w", "frame_x"), "tile = 3".to_string(), String::new()] {
            std::fs::write(d.join("set.toml"), broken).unwrap();
            let e = load_set(&d).unwrap_err();
            assert!(format!("{e:#}").contains("set.toml"), "{e:#}");
            assert_eq!(after_main(args(&d)), 2);
        }

        // Re-running `before` removes the old set's pictures and set.toml, however many tiles it had.
        std::fs::write(d.join("diff-1of3.png"), b"x").unwrap();
        std::fs::write(d.join("after-2of3.png"), b"x").unwrap();
        std::fs::write(d.join("notes.png"), b"keep").unwrap();
        write_before(&d, &set, &frame, &plan.plan.tiles).unwrap();
        assert!(!d.join("diff-1of3.png").exists() && !d.join("after-2of3.png").exists() && d.join("notes.png").exists());
    }

    /// 4. One changed block: exact changed %, the region in tile coordinates, and a red picture.
    #[test]
    fn one_changed_block_is_found_and_drawn_red() {
        let d = scratch("block");
        let before = Frame { w: 200, h: 100, rgb: vec![255; 200 * 100 * 3] };
        let (plan, set) = plan_and_set(&before, 1.0);
        assert_eq!(plan.plan.tiles.len(), 1);
        write_before(&d, &set, &before, &plan.plan.tiles).unwrap();
        assert!(d.join("before.png").exists() && d.join("full-before.png").exists() && d.join("set.toml").exists());
        let mut after = before.clone();
        paint(&mut after, (40, 20, 20, 10), [0, 0, 0]);
        let r = compare_after(&d, &set, &before, &after, &Opts { sheet: true, ..opts() }).unwrap();
        assert!(r.changed);
        assert!(r.text.contains("1of1") && r.text.contains("1.00%") && r.text.contains("CHANGED in 1 of 1 tiles. Read: diff.png, sheet.png\n"), "{}", r.text);
        // 20x10 at (40,20): 16 px cells x 2..3, y 1 -> (32,16,32,16), when the trim is the whole frame.
        assert_eq!((set.trim_w, set.trim_h), (200, 100), "a plain white page is not trimmed");
        assert!(r.text.contains("1: (32,16,32,16)"), "{}", r.text);
        let pic = decode_png(&std::fs::read(d.join("diff.png")).unwrap()).unwrap();
        assert_eq!((pic.w, pic.h), (200, 100));
        let px = |x: usize, y: usize| pic.rgb[(y * 200 + x) * 3..][..3].to_vec();
        assert_eq!(px(50, 25), vec![255, 0, 0], "the changed block is red");
        assert_ne!(px(5, 5), vec![255, 0, 0]);
        assert!(d.join("after.png").exists() && d.join("full-after.png").exists() && d.join("sheet.png").exists());

        // The same frames again: identical, and the old diff picture is gone.
        let r = compare_after(&d, &set, &before, &before, &opts()).unwrap();
        assert!(!r.changed && r.text.ends_with("IDENTICAL\n"), "{}", r.text);
        assert!(!d.join("diff.png").exists() && !d.join("sheet.png").exists(), "a stale diff must not outlive a clean run");
        assert!(d.join("before.png").exists(), "the before set stays");
    }

    /// The region comes out in the coordinates of the shrunk tile, rounded outward.
    #[test]
    fn regions_map_through_the_tile_scale() {
        let cuts = Cuts { scaled: (100, 50), wide: false, spans: vec![(0, 50)] };
        // The frame is 200x100, so the tile is at half scale: a crop box (30,10,64,20) -> (15,5)..(47,15).
        assert_eq!(cuts.crop_to_tile(200, 100, 0, (30, 10, 64, 20)), (15, 5, 32, 10));
        assert_eq!(cuts.crop_to_tile(200, 100, 0, (31, 11, 1, 1)), (15, 5, 1, 1), "rounded outward");
        assert_eq!(cuts.crop_to_tile(200, 100, 0, (190, 90, 40, 40)), (95, 45, 5, 5), "clamped to the tile");
        assert_eq!(cuts.tile_to_crop(200, 100, 0, (15, 5, 32, 10)), (30, 10, 64, 20));
    }

    /// 5. K > 1: tile N pairs with tile N, and a change lands in the one tile that holds it.
    #[test]
    fn tiles_pair_one_to_one() {
        let d = scratch("pairs");
        let before = page(300, 3000);
        let (plan, set) = plan_and_set(&before, 1.0);
        let k = plan.plan.tiles.len();
        assert!(k >= 2, "{k} tiles");
        write_before(&d, &set, &before, &plan.plan.tiles).unwrap();
        // Change a block inside the last tile's own rows (past every earlier tile's source).
        let last = set.tiles.last().unwrap();
        let (tx, ty, _, _) = set.trim();
        let (bx, by) = (tx + 30, ty + last.src_y + last.src_h - 60);
        let mut after = before.clone();
        paint(&mut after, (bx, by, 24, 12), [255, 0, 0]);
        let r = compare_after(&d, &set, &before, &after, &Opts { sheet: true, ..opts() }).unwrap();
        let rows: Vec<&str> = r.text.lines().collect();
        for i in 0..k {
            assert!(rows[1 + i].starts_with(&format!("{}of{k}", i + 1)), "{}", r.text);
            assert!(rows[1 + i].contains(&format!("before-{}of{k}.png", i + 1)) && rows[1 + i].contains(&format!("after-{}of{k}.png", i + 1)), "{}", r.text);
            assert!(d.join(format!("before-{}of{k}.png", i + 1)).exists() && d.join(format!("after-{}of{k}.png", i + 1)).exists());
            let changed = !rows[1 + i].ends_with("none");
            // The block is past every earlier tile's source rows, so only the last tile may show it.
            assert_eq!(changed, i + 1 == k, "only the last tile holds the change: {}", r.text);
            assert_eq!(d.join(format!("diff-{}of{k}.png", i + 1)).exists(), changed);
        }
        assert!(r.text.contains(&format!("sheet-{k}of{k}.png")), "{}", r.text);
        let (ow, oh) = (set.tiles[k - 1].out_w, set.tiles[k - 1].out_h);
        let pic = decode_png(&std::fs::read(d.join(format!("diff-{k}of{k}.png"))).unwrap()).unwrap();
        assert_eq!((pic.w, pic.h), (ow, oh), "the diff picture is tile-sized");
        let sheet = decode_png(&std::fs::read(d.join(format!("sheet-{k}of{k}.png"))).unwrap()).unwrap();
        assert_eq!((sheet.w, sheet.h), (ow * 3 + 16, oh));
    }

    /// The key purpose: a 6x6 change on a 4K frame must still be solid red in a shrunk tile, inside the region box.
    #[test]
    fn a_tiny_change_on_a_4k_frame_stays_red_in_the_tile() {
        let d = scratch("tiny");
        let before = Frame { w: 3840, h: 2160, rgb: vec![255; 3840 * 2160 * 3] };
        let (plan, set) = plan_and_set(&before, 0.3);
        let (ow, oh) = (set.tiles[0].out_w, set.tiles[0].out_h);
        assert!(ow < 3840 / 2, "the tile is shrunk well past 2x: {ow}x{oh}");
        write_before(&d, &set, &before, &plan.plan.tiles).unwrap();
        for block in [6u32, 1] {
            let mut after = before.clone();
            paint(&mut after, (1801, 1001, block, block), [0, 0, 0]);
            let r = compare_after(&d, &set, &before, &after, &opts()).unwrap();
            let pic = decode_png(&std::fs::read(d.join(tile_file("diff", 0, set.tiles.len()))).unwrap()).unwrap();
            let red: Vec<(u32, u32)> = (0..pic.h).flat_map(|y| (0..pic.w).map(move |x| (x, y))).filter(|&(x, y)| pic.rgb[((y * pic.w + x) * 3) as usize..][..3] == [255, 0, 0]).collect();
            assert!(!red.is_empty(), "{block}px change faded out of the picture");
            // The region box in the report covers every red pixel.
            let line = r.text.lines().nth(1).unwrap();
            let nums: Vec<u32> = line.rsplit_once('(').unwrap().1.trim_end_matches(')').split(',').map(|n| n.trim().parse().unwrap()).collect();
            let (bx, by, bw, bh) = (nums[0], nums[1], nums[2], nums[3]);
            assert!(red.iter().all(|&(x, y)| x >= bx && x < bx + bw && y >= by && y < by + bh), "{line} vs {red:?}");
        }
    }

    /// Odd sizes and K > 1: every red pixel of a tile's picture lies inside that tile's region boxes.
    #[test]
    fn red_pixels_sit_inside_the_region_boxes_on_every_tile() {
        let d = scratch("odd");
        let before = page(301, 2999);
        let (plan, set) = plan_and_set(&before, 1.0);
        let k = set.tiles.len();
        assert!(k >= 2, "{k} tiles");
        write_before(&d, &set, &before, &plan.plan.tiles).unwrap();
        let mut after = before.clone();
        for (x, y) in [(3, 3), (150, 1000), (297, 1500), (100, 2990), (300, 2998)] {
            paint(&mut after, (x, y, 1, 1), [255, 0, 0]);
        }
        let r = compare_after(&d, &set, &before, &after, &opts()).unwrap();
        for (i, line) in r.text.lines().skip(1).take(k).enumerate() {
            if line.ends_with("none") {
                continue;
            }
            let boxes: Vec<Vec<u32>> = line.rsplit_once(": ").unwrap().1.split(' ').map(|b| b.trim_matches(|c| c == '(' || c == ')').split(',').map(|n| n.parse().unwrap()).collect()).collect();
            let pic = decode_png(&std::fs::read(d.join(tile_file("diff", i, k))).unwrap()).unwrap();
            for y in 0..pic.h {
                for x in 0..pic.w {
                    if pic.rgb[((y * pic.w + x) * 3) as usize..][..3] == [255, 0, 0] {
                        assert!(boxes.iter().any(|b| x >= b[0] && x < b[0] + b[2] && y >= b[1] && y < b[1] + b[3]), "tile {i}: red ({x},{y}) outside {boxes:?}");
                    }
                }
            }
        }
    }

    /// A run that fails on the size must not leave the last run's pictures to be read as its own.
    #[test]
    fn a_failed_after_leaves_no_stale_pictures() {
        let d = scratch("stale");
        let frame = page(300, 1000);
        let (plan, set) = plan_and_set(&frame, 1.0);
        write_before(&d, &set, &frame, &plan.plan.tiles).unwrap();
        let old = ["after.png", "diff.png", "sheet.png", "full-after.png"];
        for f in old {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        let e = compare_after(&d, &set, &frame, &page(300, 999), &opts()).unwrap_err().to_string();
        assert!(e.contains("300x999"), "{e}");
        for f in old {
            assert!(!d.join(f).exists(), "{f} is left over");
        }
        for f in ["before.png", "full-before.png", "set.toml"] {
            assert!(d.join(f).exists(), "{f} is gone");
        }
    }

    #[test]
    fn a_good_after_drops_an_older_tile_count() {
        let d = scratch("tile-count");
        let frame = page(300, 1000);
        let (plan, set) = plan_and_set(&frame, 1.0);
        assert_eq!(plan.plan.tiles.len(), 1);
        write_before(&d, &set, &frame, &plan.plan.tiles).unwrap();
        for f in ["after-1of3.png", "diff-2of3.png"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        compare_after(&d, &set, &frame, &frame, &opts()).unwrap();
        assert!(!d.join("after-1of3.png").exists() && !d.join("diff-2of3.png").exists());
    }

    #[test]
    fn a_set_without_a_cursor_field_loads_as_false() {
        let (_, set) = plan_and_set(&page(300, 1000), 1.0);
        let text = toml::to_string(&set).unwrap();
        let old = text.replace("cursor = false\n", "");
        assert_ne!(old, text);
        assert!(!toml::from_str::<SetFile>(&old).unwrap().cursor);
    }

    #[test]
    fn a_second_run_waits_for_the_first() {
        let d = scratch("lock");
        let first = lock(&d, "t", 0).unwrap();
        let e = lock(&d, "t", 0).unwrap_err().to_string();
        assert!(e.starts_with("set 't' is in use by another winshot run (lock ") && e.ends_with("); try again in a moment"), "{e}");
        clear_old(&d, false).unwrap();
        assert!(d.join(".winshot-lock").exists(), "clearing a set leaves its lock");
        drop(first);
        lock(&d, "t", 0).unwrap();
    }

    #[test]
    fn a_crashed_runs_lock_is_taken_over() {
        let d = scratch("old-lock");
        let f = std::fs::File::create(d.join(".winshot-lock")).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(300)).unwrap();
        drop(f);
        let guard = lock(&d, "t", 0).unwrap();
        assert!(lock(&d, "t", 0).is_err(), "the new lock is fresh");
        drop(guard);
        assert!(!d.join(".winshot-lock").exists());
    }

    /// A white 200x100 set cut into two tiles that share source rows 40..60, or columns 80..120 when `wide`.
    fn overlapping(tag: &str, wide: bool) -> (PathBuf, SetFile, Frame) {
        let d = scratch(tag);
        let before = Frame { w: 200, h: 100, rgb: vec![255; 200 * 100 * 3] };
        let (plan, mut set) = plan_and_set(&before, 1.0);
        write_before(&d, &set, &before, &plan.plan.tiles).unwrap();
        set.wide = wide;
        let spans = if wide { [(0, 120), (80, 200)] } else { [(0, 60), (40, 100)] };
        set.tiles = spans.iter().map(|&(a, b)| TileRec { span_start: a, span_end: b, ..set.tiles[0].clone() }).collect();
        set.validate().unwrap();
        (d, set, before)
    }

    /// The report's two tile rows after painting one black 10x10 block at (x, y).
    fn two_rows((d, set, before): &(PathBuf, SetFile, Frame), x: u32, y: u32) -> (String, String) {
        let mut after = before.clone();
        paint(&mut after, (x, y, 10, 10), [0, 0, 0]);
        let r = compare_after(d, set, before, &after, &opts()).unwrap();
        let mut rows = r.text.lines().skip(1).map(String::from);
        (rows.next().unwrap(), rows.next().unwrap())
    }

    #[test]
    fn a_change_in_the_overlap_counts_in_the_upper_tile_only() {
        let s = overlapping("overlap", false);
        let (upper, lower) = two_rows(&s, 40, 45);
        assert!(upper.contains("0.83%") && !upper.ends_with("none"), "{upper}");
        assert!(lower.contains("0.00%") && lower.ends_with("none"), "{lower}");
    }

    #[test]
    fn a_change_below_the_overlap_is_still_found() {
        let s = overlapping("below", false);
        let (upper, lower) = two_rows(&s, 40, 75);
        assert!(upper.ends_with("none"), "{upper}");
        // 100 of the 40 rows x 200 px that are the lower tile's own.
        assert!(lower.contains("1.25%") && !lower.ends_with("none"), "{lower}");
    }

    #[test]
    fn side_by_side_overlap_counts_in_the_left_tile_only() {
        let s = overlapping("overlap-wide", true);
        let (left, right) = two_rows(&s, 95, 40);
        assert!(left.contains("0.83%") && !left.ends_with("none"), "{left}");
        assert!(right.contains("0.00%") && right.ends_with("none"), "{right}");
    }

    /// The strip must not be painted before comparing: the paint reads as content, so the
    /// anti-aliasing test dropped a 1 px line right after it.
    #[test]
    fn a_thin_line_right_after_the_overlap_is_counted() {
        for (tag, wide, line, percent) in [("line-row", false, (0, 60, 200, 1), "2.50%"), ("line-col", true, (120, 0, 1, 100), "1.25%")] {
            let (d, set, before) = overlapping(tag, wide);
            let mut after = before.clone();
            paint(&mut after, line, [200, 200, 200]);
            let r = compare_after(&d, &set, &before, &after, &opts()).unwrap();
            let later = r.text.lines().nth(2).unwrap();
            assert!(later.contains(percent) && !later.ends_with("none"), "{tag}: {}", r.text);
        }
    }

    /// A change inside the strip isn't red in the later tile's picture, and the strip still shows
    /// what's there (not a flat painted band).
    #[test]
    fn the_later_picture_shows_the_strip_as_unchanged() {
        let (d, set, mut before) = overlapping("strip-picture", false);
        paint(&mut before, (100, 45, 10, 10), [0, 0, 0]);
        write_before(&d, &set, &before, &tile::apply_cuts(&before, &set.cuts(), Filter::Lanczos3).unwrap()).unwrap();
        let mut after = before.clone();
        paint(&mut after, (40, 45, 10, 10), [0, 0, 0]);
        paint(&mut after, (40, 75, 10, 10), [0, 0, 0]);
        compare_after(&d, &set, &before, &after, &opts()).unwrap();
        let pic = decode_png(&std::fs::read(d.join("diff-2of2.png")).unwrap()).unwrap();
        let px = |x: u32, y: u32| pic.rgb[((y * pic.w + x) * 3) as usize..][..3].to_vec();
        assert_eq!(px(45, 80 - 40), [255, 0, 0]);
        assert_eq!(px(45, 50 - 40), [255, 255, 255], "a change counted in the tile before isn't red here");
        assert!(px(105, 50 - 40)[0] < 200, "the strip still shows its content");
    }

    /// Three tiles that share rows 30..40 and 60..70: a block at each seam is counted once.
    #[test]
    fn three_tiles_count_each_seam_once() {
        let (d, mut set, before) = overlapping("three", false);
        set.tiles = [(0, 40), (30, 70), (60, 100)].iter().map(|&(a, b)| TileRec { span_start: a, span_end: b, ..set.tiles[0].clone() }).collect();
        set.validate().unwrap();
        let mut after = before.clone();
        paint(&mut after, (40, 30, 10, 10), [0, 0, 0]);
        paint(&mut after, (40, 60, 10, 10), [0, 0, 0]);
        let r = compare_after(&d, &set, &before, &after, &opts()).unwrap();
        let rows: Vec<&str> = r.text.lines().skip(1).collect();
        assert!(rows[0].contains("1.25%") && rows[1].contains("1.67%") && rows[2].ends_with("none"), "{}", r.text);
    }

    #[test]
    fn a_long_delay_keeps_its_lock() {
        let d = scratch("delay");
        let (plan, set) = plan_and_set(&page(300, 1000), 1.0);
        write_before(&d, &set, &page(300, 1000), &plan.plan.tiles).unwrap();
        let _first = lock(&d, "t", 300_000).unwrap();
        let stamp = std::fs::metadata(d.join(".winshot-lock")).unwrap().modified().unwrap();
        assert!(stamp > SystemTime::now() + Duration::from_secs(290), "the 60 s count starts at the capture");
        let e = lock(&d, "t", 0).unwrap_err().to_string();
        assert!(e.contains("in use by another winshot run"), "{e}");
        let a = AfterArgs { name: "t".into(), out: Some(d.clone()), cursor: false, delay: 0, sheet: false, threshold: 0.1, min_percent: 0.0, masks: vec![], check: true };
        assert!(after(&a).unwrap_err().to_string().contains("in use"));
        assert_eq!(after_main(a), 2);
    }

    #[test]
    fn a_mistyped_after_leaves_no_folder() {
        let d = scratch("typo").join("nothing");
        let a = AfterArgs { name: "t".into(), out: Some(d.clone()), cursor: false, delay: 0, sheet: false, threshold: 0.1, min_percent: 0.0, masks: vec![], check: false };
        let e = after(&a).unwrap_err().to_string();
        assert!(e.starts_with("no set in "), "{e}");
        assert!(!d.exists(), "after must not create the set folder");
    }

    /// `after` clears its old pictures before anything that can fail, here a window that's gone.
    #[test]
    fn after_clears_old_pictures_before_the_capture() {
        let d = scratch("early-clear");
        let frame = page(300, 1000);
        let (plan, set) = plan_and_set(&frame, 1.0);
        write_before(&d, &set, &frame, &plan.plan.tiles).unwrap();
        let ghost = SetFile { target: Resolved::Window { hwnd: "0x1".into(), title: "Ghost".into() }, ..set };
        std::fs::write(d.join("set.toml"), toml::to_string(&ghost).unwrap()).unwrap();
        for f in ["after.png", "diff.png"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        let a = AfterArgs { name: "t".into(), out: Some(d.clone()), cursor: false, delay: 0, sheet: false, threshold: 0.1, min_percent: 0.0, masks: vec![], check: false };
        let e = after(&a).unwrap_err().to_string();
        assert!(e.contains("is gone"), "{e}");
        assert!(!d.join("after.png").exists() && !d.join("diff.png").exists(), "old pictures are left over");
        assert!(d.join("full-before.png").exists());
    }

    #[test]
    fn a_taken_over_lock_is_left_alone() {
        let d = scratch("taken-over");
        let first = lock(&d, "t", 0).unwrap();
        std::fs::write(d.join(".winshot-lock"), "another run").unwrap();
        drop(first);
        assert!(d.join(".winshot-lock").exists(), "a run must not remove a lock it doesn't own");
    }

    #[test]
    fn a_mask_hides_the_change_it_covers() {
        let d = scratch("mask");
        let before = Frame { w: 200, h: 100, rgb: vec![255; 200 * 100 * 3] };
        let (plan, set) = plan_and_set(&before, 1.0);
        write_before(&d, &set, &before, &plan.plan.tiles).unwrap();
        let mut after = before.clone();
        paint(&mut after, (40, 20, 20, 10), [0, 0, 0]);
        let masked = Opts { masks: vec![Mask { x: 30, y: 10, w: 50, h: 30 }], ..opts() };
        assert!(!compare_after(&d, &set, &before, &after, &masked).unwrap().changed);
    }

    #[test]
    fn damaged_cuts_are_an_error_not_a_panic() {
        let (_, mut set) = plan_and_set(&page(300, 3000), 1.0);
        set.tiles[0].span_end = 999_999;
        assert!(set.validate().is_err());
        set.tiles.clear();
        assert!(set.validate().is_err());
    }
}
