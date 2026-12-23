//! The sizing record: a small text file holding what one sizing decision was made from.
//!
//! After a capture, winshot saves every OCR line's boxes, its ink reading, whether its first
//! word is framed, and its words with the characters masked, so no readable text is stored.
//! A later `winshot replay` reads one back and recomputes the decision, optionally with the
//! box heights moved a pixel or two (see `jittered`). This module has its own types and uses
//! nothing from `calibrate.rs` or `frame.rs`.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// One OCR line as the sizing code saw it. `wr` is parallel to `words`, or empty when the
/// boxes didn't line up with the words.
#[derive(Clone, Debug, PartialEq)]
pub struct RecLine {
    pub h: f32,
    pub rect: (f32, f32, f32, f32),
    pub ink: Option<f32>,
    pub framed: bool,
    pub words: Vec<String>,
    pub wr: Vec<(f32, f32, f32, f32)>,
}

/// Everything one sizing decision was made from, and what it decided.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The header's format version. 1: Text ink readings were taken over every word.
    pub version: u32,
    /// The measured image's size in pixels.
    pub w: u32,
    pub h: u32,
    /// What the live run decided, free text on one line (the caller builds it).
    pub live: String,
    pub lines: Vec<RecLine>,
}

/// Replaces each character by a stand-in of the same sizing class, so the height rules give
/// the same answer on the masked word. The classes mirror `Shape::of`, `stretches_box` and
/// `text_box_ratio` in `calibrate.rs`; if those change, this table changes with them.
// ponytail: two different words can mask to the same string, so a replay's repeat counts
// can differ from the live run; the record carries the live decision so a mismatch shows.
pub fn mask(word: &str) -> String {
    word.chars().map(mask_char).collect()
}

fn mask_char(c: char) -> char {
    match c {
        'Q' | 'J' => 'Q',
        c if c.is_ascii_uppercase() => 'A',
        c if c.is_ascii_digit() => '9',
        'a' | 'c' | 'e' | 'm' | 'n' | 'o' | 'r' | 's' | 'u' | 'v' | 'w' | 'x' | 'z' => 'a',
        'g' | 'p' | 'q' | 'y' => 'g',
        'j' => 'j',
        c if c.is_ascii_lowercase() => 'b',
        c if c.is_whitespace() => '_',
        c if !c.is_ascii() && c.is_alphabetic() && c.is_uppercase() => 'É',
        c if !c.is_ascii() && c.is_alphabetic() => 'é',
        c if !c.is_ascii() && c.is_numeric() => '9',
        c => c,
    }
}

/// The version new records are written with.
pub const VERSION: u32 = 2;
const HEADER: &str = "winshot-record";

impl Record {
    /// Writes the record as text. Every word goes through `mask` here, so nothing unmasked
    /// can reach a file. An empty word is written as `_`.
    pub fn to_text(&self) -> String {
        let mut s = format!("{HEADER} {}\nframe {} {}\n", self.version, self.w, self.h);
        let live: String = self.live.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
        s += &format!("live {live}\n");
        for l in &self.lines {
            let aligned = l.wr.len() == l.words.len();
            let ink = l.ink.map_or("-".to_string(), |v| v.to_string());
            let (x, y, w, h) = l.rect;
            s += &format!(
                "L {} {x} {y} {w} {h} {ink} {} {} {}\n",
                l.h,
                l.framed as u8,
                aligned as u8,
                l.words.len()
            );
            for (i, word) in l.words.iter().enumerate() {
                let (x, y, w, h) = if aligned { l.wr[i] } else { (0.0, 0.0, 0.0, 0.0) };
                let m = if word.is_empty() { "_".to_string() } else { mask(word) };
                s += &format!("W {x} {y} {w} {h} {m}\n");
            }
        }
        s
    }

    /// Reads text written by `to_text`. Errors name the 1-based line number.
    pub fn parse(s: &str) -> Result<Record> {
        let mut it = s.lines().enumerate().map(|(i, l)| (i + 1, l)).peekable();
        let end = s.lines().count() + 1;

        let expected = format!("expected header '{HEADER} 1' or '{HEADER} {VERSION}'");
        let Some((n, first)) = it.next() else { bail!("line 1: empty record, {expected}") };
        let version = match first.strip_prefix(HEADER) {
            Some(" 1") => 1,
            Some(" 2") => VERSION,
            _ => bail!("line {n}: {expected}, got '{first}'"),
        };
        let (n, l) = it.next().unwrap_or((end, ""));
        let f: Vec<&str> = l.split(' ').collect();
        if f.len() != 3 || f[0] != "frame" {
            bail!("line {n}: expected 'frame <w> <h>'");
        }
        let (w, h) = (num::<u32>(f[1], n)?, num::<u32>(f[2], n)?);
        let (n, l) = it.next().unwrap_or((end, ""));
        let live = match l {
            "live" => String::new(),
            _ => l.strip_prefix("live ").with_context(|| format!("line {n}: expected 'live <text>'"))?.to_string(),
        };

        let mut lines = Vec::new();
        while let Some((n, l)) = it.next() {
            let f: Vec<&str> = l.split(' ').collect();
            if f[0] != "L" {
                bail!("line {n}: unknown line tag '{}'", f[0]);
            }
            if f.len() != 10 {
                bail!("line {n}: 'L' needs 9 fields, got {}", f.len() - 1);
            }
            let ink = if f[6] == "-" { None } else { Some(num::<f32>(f[6], n)?) };
            let (framed, aligned) = (flag(f[7], n)?, flag(f[8], n)?);
            let count = num::<usize>(f[9], n)?;
            let mut line = RecLine {
                h: num(f[1], n)?,
                rect: (num(f[2], n)?, num(f[3], n)?, num(f[4], n)?, num(f[5], n)?),
                ink,
                framed,
                words: Vec::new(),
                wr: Vec::new(),
            };
            for _ in 0..count {
                let Some((n, l)) = it.next_if(|(_, l)| l.starts_with("W ")) else {
                    let at = it.peek().map_or(end, |(n, _)| *n);
                    bail!("line {at}: the 'L' on line {n} promises {count} 'W' lines, found {}", line.words.len());
                };
                let f: Vec<&str> = l.split(' ').collect();
                if f.len() != 6 {
                    bail!("line {n}: 'W' needs 5 fields, got {}", f.len() - 1);
                }
                line.wr.push((num(f[1], n)?, num(f[2], n)?, num(f[3], n)?, num(f[4], n)?));
                line.words.push(f[5].to_string());
            }
            if !aligned {
                line.wr.clear();
            }
            lines.push(line);
        }
        Ok(Record { version, w, h, live, lines })
    }

    /// The record with every box height moved by `d` pixels (line `h`, rect height and each
    /// word box height; never below 1.0). Ink readings and positions are untouched: OCR's box
    /// moves between captures, the pixels don't.
    pub fn jittered(&self, d: f32) -> Record {
        self.jitter_by(|_| d)
    }

    /// Like `jittered`, but lines at even index move by `+d` and odd index by `-d`.
    pub fn jittered_alternating(&self, d: f32) -> Record {
        self.jitter_by(|i| if i % 2 == 0 { d } else { -d })
    }

    fn jitter_by(&self, d: impl Fn(usize) -> f32) -> Record {
        let mut r = self.clone();
        for (i, l) in r.lines.iter_mut().enumerate() {
            let d = d(i);
            l.h = (l.h + d).max(1.0);            l.rect.3 = (l.rect.3 + d).max(1.0);
            for b in &mut l.wr {
                b.3 = (b.3 + d).max(1.0);
            }
        }
        r
    }
}

fn num<T: std::str::FromStr>(s: &str, line: usize) -> Result<T> {
    s.parse().map_err(|_| anyhow::anyhow!("line {line}: can't read '{s}' as a number"))
}

fn flag(s: &str, line: usize) -> Result<bool> {
    match s {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => bail!("line {line}: expected 0 or 1, got '{s}'"),
    }
}

/// `%LOCALAPPDATA%\winshot\records` (or `./winshot/records` when the variable is unset).
pub fn dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(|| PathBuf::from("."), PathBuf::from);
    base.join("winshot").join("records")
}

/// Writes `<dir>/<name>.txt` (temp file in the same folder, then rename, so a reader never
/// sees half a file), creating the folder, then deletes the oldest records beyond `keep`.
/// "Oldest" is by file name: names start with a sortable timestamp. Only files whose name
/// ends in `.txt` and starts with a digit (record names are timestamps) are counted or deleted. Returns the path written.
pub fn save(dir: &Path, name: &str, rec: &Record, keep: usize) -> Result<PathBuf> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("bad record name '{name}': use ASCII letters, digits, '-' and '_'");
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!("{name}.txt"));
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, rec.to_text()).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("renaming to {}", path.display()))?;

    let mut txt: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("listing {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "txt") && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit())))
        .collect();
    txt.sort();
    for old in txt.iter().take(txt.len().saturating_sub(keep)) {
        let _ = std::fs::remove_file(old); // next save tries again
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn line(h: f32, ink: Option<f32>, framed: bool, words: &[&str], aligned: bool) -> RecLine {
        let wr = if aligned { words.iter().map(|_| (1.5, 2.0, 30.25, h)).collect() } else { vec![] };
        RecLine { h, rect: (10.0, 20.0, 100.0, h), ink, framed, words: words.iter().map(|w| w.to_string()).collect(), wr }
    }

    fn sample() -> Record {
        Record {
            version: VERSION,
            w: 640,
            h: 480,
            live: "pick 17.5 from 3 lines".into(),
            lines: vec![
                line(17.5, Some(0.1), true, &["SECRET", "type"], true),
                line(12.0, None, false, &["jam", "(x);"], false),
            ],
        }
    }

    fn masked(mut r: Record) -> Record {
        for l in &mut r.lines {
            l.words = l.words.iter().map(|w| mask(w)).collect();
        }
        r
    }

    #[test]
    fn mask_classes() {
        for (i, o) in [("SQL", "AQA"), ("Jq9", "Qg9"), ("type", "bgga"), ("jam", "jaa"), ("É", "É"), ("é", "é"), ("a b", "a_b"), ("(x);", "(a);")] {
            assert_eq!(mask(i), o, "mask({i})");
        }
        assert_eq!(mask("ß"), "é");
        assert_eq!(mask("٣"), "9");
        assert_eq!(mask("a\tb\u{a0}c"), "a_b_a");
        let once = mask("Hello, World 2026 (jQuery) Éé");
        assert_eq!(mask(&once), once);
    }

    #[test]
    fn mask_leaks_nothing() {
        let out = mask("Hello, World 2026 (jQuery)");
        assert!(!out.chars().any(|c| "HeloWrd206uy".contains(c) && !"AQ9agjb".contains(c)), "{out}");
    }

    #[test]
    fn round_trip() {
        let r = sample();
        let back = Record::parse(&r.to_text()).unwrap();
        assert_eq!(back, masked(r.clone()));
        assert_eq!(back.lines[0].ink, Some(0.1));
        assert!(back.lines[1].wr.is_empty());
        assert!(Record::parse(&r.to_text().replace('\n', "\r\n")).is_ok());
    }

    #[test]
    fn to_text_never_holds_the_original_words() {
        assert!(!sample().to_text().contains("SECRET"));
    }

    #[test]
    fn both_header_versions_parse() {
        let v2 = sample().to_text();
        assert!(v2.starts_with("winshot-record 2\n"), "{v2}");
        assert_eq!(Record::parse(&v2).unwrap().version, 2);
        let v1 = v2.replace("winshot-record 2", "winshot-record 1");
        assert_eq!(Record::parse(&v1).unwrap().version, 1);
    }

    #[test]
    fn parse_errors_name_the_line() {
        let good = sample().to_text();
        let cases: Vec<(String, &str)> = vec![
            (good.replace("winshot-record 2", "winshot-record 3"), "line 1"),
            (good.replace("winshot-record 2", "oops"), "line 1"),
            (good.replace("frame 640 480\n", ""), "line 2"),
            (good.replace("live pick", "lime pick"), "line 3"),
            (good.replace("L 17.5", "X 17.5"), "line 4"),
            (good.replace("L 17.5", "L 17.5 9"), "line 4"),
            (good.replace("L 17.5 10", "L 17.5 ten"), "line 4"),
            (good.replace("W 1.5 2 30.25 17.5 AAAAAA", "W 1.5 2 30.25 AAAAAA"), "line 5"),
            (good.replace("L 17.5 10 20 100 17.5 0.1 1 1 2", "L 17.5 10 20 100 17.5 0.1 1 1 3"), "line 7"),
            (good.replace("L 17.5 10 20 100 17.5 0.1 1 1 2", "L 17.5 10 20 100 17.5 0.1 1 1 1"), "line 6"),
        ];
        for (text, want) in cases {
            let e = Record::parse(&text).unwrap_err().to_string();
            assert!(e.contains(want), "wanted '{want}' in '{e}' for:\n{text}");
        }
    }

    #[test]
    fn jitter_moves_heights_only() {
        let mut r = sample();
        r.lines[1].h = 2.5;
        r.lines[1].rect.3 = 2.5;
        let j = r.jittered(-2.0);
        assert_eq!(j.lines[1].h, 1.0);
        assert_eq!(j.lines[1].rect.3, 1.0);
        assert_eq!(j.lines[0].h, 15.5);
        assert_eq!(j.lines[0].wr[0], (1.5, 2.0, 30.25, 15.5));
        assert_eq!(j.lines[0].ink, r.lines[0].ink);
        assert_eq!(j.lines[0].rect.0, 10.0);
        assert_eq!(j.lines[0].rect.2, 100.0);

        let a = sample().jittered_alternating(1.0);
        assert_eq!(a.lines[0].h, 18.5);
        assert_eq!(a.lines[1].h, 11.0);
    }

    /// A test's own temp folder, removed when the test ends, passed or failed.
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = std::path::Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    // `std::fs` functions take `AsRef<Path>`, which deref coercion doesn't reach.
    impl AsRef<std::path::Path> for TempDir {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0); // the folder may never have been made
        }
    }

    fn fresh_dir() -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        // Process id, a per-test counter and the clock: a reused pid can't meet an old folder.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_nanos());
        TempDir(std::env::temp_dir().join(format!("winshot-record-test-{}-{}-{nanos}", std::process::id(), N.fetch_add(1, Ordering::SeqCst))))
    }

    #[test]
    fn save_writes_and_prunes_oldest() {
        let d = fresh_dir();
        let p = save(&d, "20260101-000000", &sample(), 3).unwrap();
        assert_eq!(Record::parse(&std::fs::read_to_string(&p).unwrap()).unwrap(), masked(sample()));
        std::fs::write(d.join("notes.log"), "keep me").unwrap();
        for n in ["20260101-000001", "20260101-000002", "20260101-000003", "20260101-000004"] {
            save(&d, n, &sample(), 3).unwrap();
        }
        let mut names: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["20260101-000002.txt", "20260101-000003.txt", "20260101-000004.txt", "notes.log"]);
    }

    #[test]
    fn pruning_leaves_other_txt_files_alone() {
        let d = fresh_dir();
        save(&d, "20260101-000000", &sample(), 1).unwrap();
        std::fs::write(d.join("notes.txt"), "keep me").unwrap();
        save(&d, "20260101-000001", &sample(), 1).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["20260101-000001.txt", "notes.txt"]);
    }

    #[test]
    fn save_rejects_bad_names() {
        let d = fresh_dir();
        for n in ["a/b", "", "a b", "a.b"] {
            assert!(save(&d, n, &sample(), 3).is_err(), "{n:?}");
        }
        assert!(!d.exists() || std::fs::read_dir(&d).unwrap().next().is_none());
    }
}
