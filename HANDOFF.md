# Handoff

For the next session on this repo. Read [`README.md`](README.md) and
[`docs/DESIGN.md`](docs/DESIGN.md) in full first. DESIGN holds every measurement; this file
holds the state and the context you cannot infer from the code.

## What this is

winshot captures Phil's (`Aztec03hub`) Windows desktop from WSL **for LLMs to read**, not
for people: the default output is sized so Claude can read every word, and `--raw` is the
lossless, human-facing original (Phil's call, 2026-09-23). `winshot.exe` (Rust, WGC) plus a
bash shim replace the v0 in `legacy/`. **It is built, installed on
the target machine, and working**: `~/.local/bin/winshot` is the shim, the exe is at
`%LOCALAPPDATA%\winshot\winshot.exe`, and the old v0 shim is at `~/.local/bin/winshot.v0.bak`.

## Context you cannot inherit

**The v0 bug, and why it cannot come back.** v0 was DPI-unaware, so Windows silently
handed it logical pixels: 2.08x fewer pixels than physical on this rig, with no error.
winshot declares PMv2 in the manifest and then asserts it at startup, cross-checks every
monitor rect against its display mode, and refuses any monitor frame that is not exactly
physical size. The worst case is now a loud error. `legacy/winshot.ps1` is also fixed
(a `SetProcessDpiAwarenessContext(-4)` call before Windows.Forms loads).

**The earlier handoff's hardware table was wrong. Do not reuse it.** It listed DISPLAY5
as 3072x1728 at 200% and the virtual desktop as 6912x4338. Those were logical x2, not
measurements. Measured with both winshot and an independent DPI-aware PowerShell query:

| display | physical | logical | scaling | position (physical) |
|---|---|---|---|---|
| DISPLAY1 (primary) | 3840x2400 | 1920x1200 | 200% | 0,0 |
| DISPLAY5 | 1920x1080 | 1536x864 | 125% | -1920,1631 |
| virtual desktop | 5760x2711 | 3456x2169 | | -1920,0 |

So this rig **is** mixed-DPI, the hard case, and it is handled. The regression oracle is
"winshot gives 2.083x v0's pixel count here", **not 4x**. Displays get re-plugged; run
`winshot list displays` rather than trusting any table, including this one.

**Several original design claims were measured and refuted**; DESIGN now says so in place:
- "<256 colours is common": 0 of 8 real captures qualify. The palette path stays (it costs
  ~1 ms) but the size win comes from zlib "balanced".
- "WebP lossless is 25-35% smaller": it was larger on 5 of 8 captures.
- "Encode dominates the budget": WGC capture dominates (~150-250 ms); encode is ~100 ms at 15.6 Mpx.
- "~5x faster than v0": 1.5x faster than a *correct* v0 (413-443 ms vs 641-671 ms).
- "OCR agreement >= 99.5%": unreachable with Windows OCR; calibration uses word recall
  relative to OCR's own noise floor, scored on the **smallest text size only** (DESIGN §5).
  Windows OCR needs ~10 px; **Claude itself** reads lowercase at 9 px, caps at 7 and digits
  at 6, in light and dark themes (measured, DESIGN §5d), so the default mode uses those
  per-shape thresholds with OCR as the ruler, not the judge.

## State of each original build step

| step | state |
|---|---|
| DPI-aware `list displays` | done, triple-checked (see above) |
| full-desktop capture | done, mixed-DPI composite verified |
| `list windows`, `--window` / `--pid` / `--exe` | done; also `--window 0xHWND`, blank helper windows skipped, minimized restored |
| `--display`, `--region`, `--all` | done; negative coordinates work |
| encoder benchmark | done (`--bench-encode`, hidden); `png` balanced chosen |
| palette path | done, round-trip unit-tested; prior measured and refuted |
| resize | done; Lanczos3, area averaging automatically for exact 1/2, 1/4 |
| `calibrate` | done, via built-in Windows OCR; **no feature flag needed** |
| flash + shutter | done, fired after capture; `winshot fx` previews both, `scripts/check-fx.py` verifies them |
| WSL shim + install | done (`shim/winshot`, `install.sh`) |
| LLM-sized output, **now the default** (`--raw` for lossless) | done: smallest text sets the scale, balanced tiles cut between lines, per-monitor split, `--from` for saved PNGs |
| downscale-not-smaller warning | done: a `--scale`/`--fit` result no smaller than full resolution warns |
| exact token counts | done: `ceil(w/28) x ceil(h/28)` and the API's resize rule, unit-tested against the docs; `-v` prints them |
| token savings | done: token-cap-aware tiles, margin trim, patch alignment, lean default (`--max-detail` opts out) |
| `winshot hotkey` (global key: focused display -> file + clipboard) | done 2026-10-09 (DESIGN 6b): detached daemon, autostart, prune, `--log`, `scripts/check-hotkey.py`, eight review rounds fixed; works in a live `mstsc` window via a short-lived keyboard hook on its own thread (the client's own hook otherwise swallows the key); each quick press gets its own frame, saving runs on a bounded worker; **the final pushed version was tried live by Phil in his RDP session (several presses and a hold) and worked as expected**; other remote clients untested; a reinstall restarts a running hotkey with the options it had (`hotkey-last.txt`, `hotkey --resume`; unverified live until the next install) |
| API confirmation | **done 2026-09-23**: `count_tokens` matched winshot on every image (patches + 3); Claude legibility measured (estimated $0.40; usage not logged) |

| `winshot diff`, `before`, `after` (prove what a click changed) | done 2026-11-16, ASK-1020 ruled A, pushed as `d0dfc6d` (ASK-1042): pixelmatch 8.0.0 port with the compare.ts 16 px clustering, parity-tested against node on committed fixtures; `before`/`after` keep one target and one set of tile cuts in `%LOCALAPPDATA%\winshot\diffs\<name>\set.toml`; seven fresh review rounds; docs in README, `skill/winshot/SKILL.md`, `docs/GUIDE.md`, DESIGN 6c |
| hotkey autostart | on since 2026-11-15 (`winshot hotkey --autostart on`, HKCU Run key `winshot-hotkey`); `--autostart off` reverses it |
| false splits on icon badges | fixed 2026-11-30 (DESIGN 5), all in `src/calibrate.rs`: a tiny badge inside a file icon, repeated on 5 or more rows, no longer sets the scale (`repeated_badges`); a badge OCR glued to the start of a file name is split off first (`split_glued_badges`); capitals whose only stretching mark is an underscore use box ratio 1.2, measured, not 1.45. A 3840x2400 remote-desktop screen that came out as 2 images (7,577 to 8,646 tokens) is now 1 image at x0.521, 3,243 tokens. Hidden `--dump-text` prints what set the scale. 2026-12-08: the badge count now pools a lone badge with the same badge read as the first word of other rows (same size, within 1.25x), after a screen split when OCR read the tree badges inconsistently; mid-line occurrences deliberately don't count (a legend of small tags is real text). Every hotkey press now logs what set its scale (`winshot hotkey --log`), so read the log before capturing again. Capitals and digit lines with a comma, bracket or similar mark are now measured on the pixels (`ink_height`, DESIGN 5d) because the 1.45 guess put real lines on the one-image edge; a reinstall restarts a stopped hotkey with the options it had (`hotkey-last.txt`, DESIGN 6b). The 1.2 ratio comes from 5 words in one font: measure a smaller size and Consolas if a caps line ever reads badly |

The old stage-by-stage walkthrough of the default mode was a claude.ai Artifact. It no longer
exists, and Phil's rule is that every page he views is a local tailnet link, never an Artifact.
The diff mockups are served by `winshot-view.service` (`studio serve`, port 8161, serves
`docs/mockups` only), at `http://msi-wsl.tail6c27f6.ts.net:8161/diff/cli.html` (always the
`msi-wsl` hostname, never the raw tailnet IP).

## Not done, deliberately

- `PrintWindow` fallback: no WGC failure observed; the black-frame warning would expose one.
- Edge-density glyph-height signal: superseded by OCR calibration.
- Palette sorted by frequency: first-seen order; no measured effect.
- No calibration is cached on this machine yet. Run `winshot calibrate --display 1` with a
  terminal filling the display; `--scale auto` uses DPI-derived values until then.

## Open work (nothing else is pending; check here before asking)

- **Sizing: the false two-image splits (2026-12-10 design, BUILT, installed, pushed).**
  Design `docs/DESIGN-icons-and-ink.md` (ASK-1557 A): `frame::framed` icon fingerprint,
  `Line::real()` keeps the ink reading with no fallback cliff, a guessed height never forces
  a split (`Verdict.relaxed`), a masked record per hotkey press in
  `%LOCALAPPDATA%\winshot\records` (200 kept), `winshot replay <files> [--jitter]`. Four
  Opus review rounds, last clean. `--no-restore` (ASK-2155 A) is in too; cx-study validated
  it on a real minimized window (exit 3) and uses the installed exe. origin/main = 9470ce8
  (pushed 2026-12-22, ASK-2245 A). Three agent worklogs were stripped from the commits
  before that push, so hashes quoted in old plans and reviews under `target/split-plans/`
  no longer exist.
- **What the 200 records say (2026-12-14 to 12-22; scripts in git-ignored `target/lower/`).**
  Replay matches the live result on all 200. Laptop (3840 wide, 161 presses): lowercase sets
  the scale in 154; 8 split; 82 one-image presses sit within 1.6 px of splitting. Ultrawide
  (3440x1440 at 100%, 6 presses): all 6 are two images at x0.9 to x1.0, and that's correct:
  the text there is 9 to 13 px lowercase, so it can't shrink, and the frame is too big for
  one image at full size. 1920x1080 (33 presses): all one image. `framed` fired on 306
  lines in 70 records: 303 are the same 3-capital 11 px icon word (the SQL file icon), 3
  are other short words at 21 to 22 px (harmless: too big to set a scale).
- **INSTALLED and PUSHED 2026-12-22 (ASK-2275 A): origin/main = abdd60e.** Phil installed
  at about 8:00 PM and pressed three times: 1920x1080 x0.900, laptop x0.450 (flips at -4),
  remote desktop with the SQL file tree x0.429 (margin over 4 px); all one image, all
  legible, replay matches live. The desktop ran the suite on abdd60e by the bundle route:
  167 passed. NEXT: after a day of presses, replay the version 2 records
  (`target/lower/check.sh` shows how) and report margins and any split to Phil.
- **Lowercase sized from its pixels
  (ASK-2261, Phil ruled A 2026-12-22).** Design `docs/DESIGN-lowercase-ink.md`. Local main
  holds U9 to U13: the rule, the `--no-restore` and replay review leftovers, and two rounds
  of review fixes. Rule as built: a full-height lowercase line gets a reading from its words
  that are all lowercase, have no digit, at least 3 letters and more than half their
  characters in `acemnorsuvwxz` (`reads_as_x_height`); ignored over 0.80 of the box; height
  = reading / 0.556 between the box estimate and box / 0.778. Three changes from what Phil
  approved, all from review: cut-off 0.80 (was 0.75), the word filter, descender letters
  excluded. Phil was told each time. Records are now version 2; version 1 records replay
  with readings from non-qualifying lines dropped.
  Reviews (`target/split-plans/lowercase-review1..3.md`, fresh Opus each): 3 Mediums, then
  1 Medium, then CLEAN (Lows only). 167 tests pass, release build clean (lead's run).
  Replay of 200 records, installed exe vs new (`target/lower/check.sh` does suite, build
  and replay; outputs beside it): two images 14 -> 13, one px from flipping 21 -> 10, two
  px 52 -> 15.
- **BUILT, reviewed, NOT installed, NOT pushed (2026-12-22 evening): the five before/after
  gaps** (Phil asked for them): failed `after` leaves no stale pictures, `.winshot-lock`
  with an ownership token and a delay-aware stale time, a tile overlap counted in the
  earlier tile only, `--cursor` stored in `set.toml`, `after` on a missing set creates
  nothing. Plans `target/split-plans/u14-set-gaps.md`, `u15-set-gaps-lows.md`; review
  `set-gaps-review1.md` (Opus: Lows only, fixed in U15, no second review per the
  small-change rule). Local main 495158b + handoff: 182 tests pass on the desktop
  (`fleetjob run winshot 1 --on desktop`), release build clean, live before/after on the
  taskbar clock with the new exe found the minute change. A push ask is open (see
  `ask list`). The live loop WITH A CLICK (agent-cursor) is still not run: it drives
  Phil's desktop and needs his go.
- **Lows left on purpose:** `framed()` misses rounded-corner and folded-corner frames (none
  in the records); the late-minimize wiring has no test (needs a real window); IDEA-326
  needs a live capture with Phil.
- **How work runs here.** The lead writes exact plans in `target/split-plans/` (rules file
  `00-common.md`); builders are `Agent(subagent_type="sonnet-low-lean")`, reviewers
  `opus-medium-lean`, no `model` on the call, own worktree, background. Every laptop build
  or test goes through `fleetjob` (`.claude/TRAPS.md`). The desktop PC also runs the suite:
  `fleetlink msg --to "Desktop PC Organizer" --receipt 5 --message "[test-job] repo=winshot commit=<40 hex> cmd=1"`
  (cmd 1 unit tests, cmd 2 release build; the commit must be on the remote; never add
  `--mode`; procedure `/home/plafayette/claude_projects/fleetlink/docs/desktop-runners.md`;
  the care package that set it up is in
  `/mnt/c/Users/plafayette/OneDrive/fleetlink-desktop/runner-winshot/`). Pushes need Phil's
  ruling each time (public repo). Client captures never leave git-ignored `target/` and are
  deleted after use; `target/vdi-probe/` is empty. Phil, 2026-12-22: "Keep working... you
  can always be writing designs or implementation plans... Don't stop working until it's
  all finished."

- **Agent-cursor frame workflow, end to end.** `diff` on two saved frames is proven
  (`frame-962` vs `frame-963`: 20.52% in 9 regions). `before`/`after` against a live window is
  proven by tests and one smoke run, but no agent has run the full capture, click, capture, read
  loop yet. video-studio is expected to be first; fix anything it finds.
- **Known low gaps from review round 7:** all five fixed (2026-12-22: stale pictures after a
  failed `after` or a tile-count change, no lock, double counting in tile overlaps, `--cursor`
  not stored).
- **Markdown for Phil** goes as a rendered tailnet link. `winshot-docs.service` (`studio serve`,
  port 8162) serves the repo folder, so `HANDOFF.md` is
  `http://msi-wsl.tail6c27f6.ts.net:8162/HANDOFF.md` and the docs are under `/docs/`. Open the
  link first to confirm it renders. `winshot-view` (8161) still serves only `docs/mockups`.

## Open (DESIGN §8)

HDR is untested (no HDR panel here). The hotkey worked inside a live `mstsc` window (DESIGN 6b: a
keyboard hook exists only while a remote-desktop client has focus; re-try it live after any change
to the `rdp` module); the Windows App / Windows 365,
Citrix and VMware clients are matched by executable name and untested, as is full-screen mode.
Claude Code's own image-paste key on the
bitmap clipboard format is untested (the pasted path is the tested route). Capturing the monitors concurrently is the next speed
lever. The `--cursor` capture over WezTerm with no cursor is explained (2026-12-22): WezTerm hides the pointer while typing, so there was none to capture. The legibility
thresholds cover Consolas and Segoe UI, light and dark; other fonts, colour text and non-Latin
scripts are unmeasured (CJK is classed as Caps, probably too lenient). The next token lever,
if wanted, is sharp insets (DESIGN §8); colour changes, OCR sidecars and layout-distorting
savings are ruled out by Phil.

The API key is `ANTHROPIC_API_KEY` in `~/.bashrc`, deliberately **not exported** (an exported
key can switch Claude Code itself to API billing). Pass it per process:
`ANTHROPIC_API_KEY=$(bash -ic 'printf %s "$ANTHROPIC_API_KEY"') python3 scripts/...`. The
older `ZNTHROPIC_API_KEY` line is a revoked key (401).

## Verify

```bash
./build.sh test                        # 158 unit tests (diff parity, before/after, hotkey, sizing)
python3 scripts/check-legibility.py    # OCR sweep, mixed sizes, tall page
python3 scripts/check-fx.py            # flash on screen and not in the shot; sound plays (you will see and hear it)
python3 scripts/check-hotkey.py        # hotkey press -> files + clipboard (pixels compared); stop your own hotkey first (`winshot hotkey --stop`); --inject sends real keys
winshot -v                             # must print physical == display mode for every display
```

## Phil's working preferences

- Wants it fast and genuinely useful, not a demo. Do not oversell the language: the win is
  architectural, and now also measured as more modest than first claimed.
- Prefers measured claims over confident ones. Label estimates as estimates.
- No em-dashes in anything written for this repo; hyphens are fine.
- Read every project markdown file in full before working.
- Repo is public under `Aztec03hub`.
