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

- **IN PROGRESS 2026-12-10: a new design for the false two-image splits (Phil asked for it; no
  code until he approves the design, then self-contained work units for parallel Sonnet
  implementers, Opus reviewers).** Phil, 2026-12-10: "Still getting double images when we
  shouldn't... think hard about a robust and reliable means to fix this once and for all... a
  deterministic and fast check to see if something is text or an icon... most of the small SQL
  text also has surrounding lines above and below it... a kind of fingerprint... I want you to
  make the design. I'll go over it and review it and if I approve it then you make
  self-encapsulated work units that can be run in parallel by implementers."
  What the hotkey log showed for 2026-12-10 (3 of 5 presses split), two separate causes:
  1. `Line::real()` distrusts an ink reading within 10% of the box and falls back to the
     WORST-case box / 1.45. A capitals line with box 18 and ink 17 (true 18.9 px) reads 12.4 px;
     two to four such lines force x0.597 and two images. The box jitters 18 to 21 px between
     captures of the same screen, so it flips at random. (Plan 3 of 2026-12-08 introduced the
     distrust; before it the reading was capped at the bound.)
  2. The icon badge rule drops a badge only when it's at most 0.6 of the smallest OTHER text.
     Cause 1 makes other text read 12.4 px, 0.6 x 12.4 = 7.4 < the badge's 7.6, so the badges
     stay and set x0.923. Badge detection must not depend on other lines' estimates.
  Process failure to fix in the design: every earlier fix was checked on ONE capture that was
  then deleted (client data), so there's no regression corpus and no test of OCR jitter.
  Design direction (being written to `docs/DESIGN-icons-and-ink.md`, shown to Phil as
  `http://msi-wsl.tail6c27f6.ts.net:8162/docs/DESIGN-icons-and-ink.md`, with an ask):
  a pixel fingerprint that says "this short word sits inside an icon frame" per OCR word
  (replacing repetition counts and the 0.6 rule); ink height as the primary measure for every
  capitals/digit word with no pessimistic cliff; committed masked fixtures plus a local-only
  capture corpus with jitter replay as the acceptance test.
  **Phil approved all four parts (ASK-1557, option A, 2026-12-10 9:35 AM).** The design is
  `docs/DESIGN-icons-and-ink.md` (commit 3b70a1e). Plans (git-ignored):
  `target/split-plans/00-common.md`, `u1-frame.md` (new `src/frame.rs`, `framed()`),
  `u2-heights.md` (`Line::real()` clamp, `Line.framed`, `drop_framed`, `guessed`,
  `Verdict.relaxed`), `u3-record.md` (new `src/record.rs`: masked record, parse, jitter, save).
  BUILT and merged on local main, NOT installed, NOT pushed: U1-U4 (4421cf6, 02b6389), review 1
  fixes (edf40a9: a framed icon's ink no longer stays on the rest of its line), review 2
  fixes (6a6b318: below-floor ink counts as a guess, badge size test uses plain neighbours,
  relaxed scale drops repeated badges first, lowercase ink recorded but unused,
  `replay --jitter` prints a margin), review 3 fixes (0c7ee4e: lowercase ink only for the 40
  smallest-box lines). Review 4 (fresh Opus, on 0c7ee4e) was CLEAN: nothing at Medium or
  above. 155 tests pass (run by the lead). Plans, worklogs and reviews:
  `target/split-plans/` (git-ignored). Phil was told on 2026-12-10 it's ready to install.
  STATE 2026-12-21: Phil installed twice on 2026-12-10 (12:02 and after 3bb28c2, the
  zero-warnings fix); the reinstall restart worked both times with `--no-flash --no-sound`.
  Local main 3bb28c2 is 17 commits ahead of origin, NOT pushed (new push ask needed after
  records look right). Phil's presses on the Snowflake file tree were never reported back:
  read `winshot hotkey --log` and the records first. On 2026-12-21 Organizer v1 relayed
  that Phil wants this session to help cx-study (Codex) with PartnerU screenshot
  integration; rule given: don't touch the live browser or the screenshot hotkey.
  PartnerU Capture (cx-study, 2026-12-21): its WSL native host calls a PRIVATE winshot build
  with `--window 0xHWND --raw --stdout --no-restore`, once per settled lesson view, and saves
  cropped images under `C:\Users\plafayette\Downloads\PartnerU-Study\Pages`. Private build:
  source `/home/plafayette/claude_projects/winshot-partneru-build` (git archive of 3bb28c2 +
  the flag), exe in `winshot-build\target-partneru` (sha256 2d3a844b...), cx-study's own
  copy at `C:\Users\plafayette\AppData\Local\PartnerUCapture\winshot-partneru.exe`. KEEP
  both folders until the installed winshot has the flag and cx-study has validated it.
  ASK-2155 ruled A by Phil (2026-12-21 2:45 PM): the flag goes into winshot proper. Built
  from `target/split-plans/u8-no-restore.md`, merged on local main as 799e4d6 (158 tests,
  0 warnings, run by the lead). Fresh Opus review dispatched, report expected at
  `target/no-restore-review1.md` in its worktree. NEXT: fix any Medium+, re-review; when
  clean tell Phil to run `./install.sh`, then message cx-study (fleetlink msg --to
  "cx-study") that the installed CLI supports `--no-restore` so it can retire the private
  copy. The minimized path has never been run on a real window by anyone.
  DONE 2026-12-21: review of 799e4d6 clean (Lows only, in `target/split-plans/
  no-restore-review1.md`); Phil installed it; cx-study validated the installed exe through its
  native bridge, retired its private copy, and ran a real minimized fixture (exit 3, no
  stdout, window stayed minimized; its script:
  `/home/plafayette/claude_projects/organizer/cx-study/partneru-capture/tests/windows_minimized.py`).
  The private source copy and every extra build folder (`target-partneru`, `target-dev`,
  `target-icons`, `target-review`, `target-u1..u4`) are deleted; only `winshot-build\target`
  remains. Ignore the KEEP and NEXT lines above about the private build. Phil's rule from
  today: no mutation rounds on small winshot changes (memory
  `feedback_winshot_small_changes_no_mutation_rounds`). Measured: tests after a one-file
  change take 69 s in release (68 s compile) and 54 s in debug (51 s running tests).
  2026-12-21 evening: replayed all 200 saved records (2026-12-14 to 12-21): replay matched
  live on all 200; 186 one image, 14 two (6 of 6 on the 3440x1440 ultrawide at 100%, likely
  correct; 8 of 160 on the laptop, four at x0.562, one px from fitting: probably lowercase
  on the OCR box, cause NOT confirmed); framed fired in 62 records; margins: 1 px 20, 2 px
  54, 3 px 48, 4 px 19, over 4 px 59. Output saved in `target/split-plans/replay-200.txt`.
  Next sizing work: design a pixel measurement for lowercase from the recorded readings.
  Phil, 2026-12-21: subagents go through `sonnet-low-lean` (builders) and `opus-medium-lean`
  (reviewers), no `model` on the call (memory `feedback_lean_agents_by_definition_no_model_override`).
  DESKTOP RUNNER (2026-12-22): Phil asked for a "care package" so the desktop PC can build
  winshot. Sent: `/mnt/c/Users/plafayette/OneDrive/fleetlink-desktop/runner-winshot/`
  (`setup-note.md`, `install-toolchain.ps1`: Rust 1.95.0 for Windows + VC.Tools.x86.x64 +
  Windows11SDK.26100, then a hello-world proof). Message #1082b0 `[runner-setup]
  project=winshot` went to "Desktop PC Organizer". RUNNER READY 2026-12-22: the installer
  ran clean there (Rust 1.95.0, no admin prompt needed), first job PASS at 3525370: 104
  passed, 137 s on a clean clone. Send jobs as
  `fleetlink msg --to "Desktop PC Organizer" --receipt 5 --message "[test-job] repo=winshot commit=<40 hex> cmd=1"`
  (cmd 1 = unit tests, limit 1200 s; cmd 2 = release build, 900 s; never add --mode). Jobs
  can only name commits on a remote branch (origin/main is 3525370), so it's of no use for
  current work until local main is pushed. Local heavy runs go through `fleetjob` (see
  `.claude/TRAPS.md`). Procedure: `/home/plafayette/claude_projects/fleetlink/docs/desktop-runners.md`.
  No agents or background tasks are running.
  PUSHED 2026-12-22 (ASK-2245 ruled A): origin/main = 9470ce8. Three agent worklogs under
  `target/` were stripped from the 23 commits before the push, so older hashes in this file
  (799e4d6, 6a6b318, ...) no longer exist under those names. The desktop ran cmd 1 on
  9470ce8: PASS, 158 passed, 102 s. Phil, 2026-12-22: "Keep working... you can always be
  writing designs or implementation plans... Don't stop working until it's all finished."
  CURRENT WORK: the lowercase height measurement (20 of 200 presses within 1 px of
  flipping). Step 1 is analysing the 200 records' lowercase ink readings against their boxes
  (script and output in git-ignored `target/lower/`), then a design doc for Phil
  (`docs/DESIGN-lowercase-ink.md`, shown at :8162, with an ask), then units.
  DONE so far: analysis (`target/lower/analyse.py`, `effect.py`: lowercase binds 154 of 161
  laptop presses; 82 one-image presses within 1.6 px of the limit, 12 with the new rule;
  splits 8 -> 6, the 6 have real 10 to 16 px text). Design committed
  (`docs/DESIGN-lowercase-ink.md`, dfe89f4, NOT pushed) and ASK-2261 filed (open, P2).
  Plan `target/split-plans/u9-lowercase-ink.md`; a `sonnet-low-lean` implementer is running
  on branch `u9-lowercase-ink` (build folder `target-u9`; delete it afterwards). NEXT when it
  reports: merge to local main ONLY IF ASK-2261 is ruled A (else keep the branch), run the
  suite via `fleetjob here --workers 8 --label "winshot tests" -- ./build.sh test`, build a
  local exe (not installed) and run `winshot replay --jitter` over all records
  (`C:\Users\plafayette\AppData\Local\winshot\records`), compare with
  `target/split-plans/replay-200.txt`, then one `opus-medium-lean` review (no model on the
  call), then tell Phil it's ready to install. Old records hold readings taken over all
  words; new ones will hold all-lowercase-word readings.
  OTHER WORK LEFT (Phil: "don't stop until it's all finished"): Lows from the reviews not
  yet fixed (no-restore: re-check IsIconic when a capture fails so the race exits 3; a test
  that fails if capture_one_window ignores the flag; GUIDE wording; `--jitter` moves boxes
  but not ink; `relaxed_how` count overstates; frame shapes `framed()` misses: rounded
  corners, folded-corner icon); the 6 ultrawide presses that all split (check they're
  correct); IDEA-326 (inconclusive, needs a live capture with Phil); HANDOFF.md says 104
  tests in its older sections and has stale hashes: rewrite it in place.
  (The next line is out of date: it IS pushed.)
  STILL OPEN: local main is ahead of origin and NOT pushed (needs a push ask); Phil's hotkey
  presses on the Snowflake file tree were never checked against the records.
  ORIGINAL NEXT: Phil runs `./install.sh` (the hotkey should restart itself with his Holster
  options this time: first real test of that) and press the hotkey on the Snowflake file
  tree. Then read `winshot hotkey --log` and run
  `winshot replay --jitter` over `%LOCALAPPDATA%\winshot\records\*.txt` (list the files, no
  glob through the shell into rm). Check in a record that the SQL icon lines have framed = 1
  (7th field of their `L` line): the fingerprint has only been proven on drawn frames. After
  a day of records: design a pixel measurement for lowercase from the recorded ink (margin
  today is 1.0 to 1.6 px of box movement on 18 px text), and file a new push ask (15+ local
  commits; ASK-1557 approved the design only). Delete build folders `target-u1`, `target-u2`,
  `target-u3`, `target-u4`, `target-review`, `target-icons` under
  `C:\Users\plafayette\AppData\Local\winshot-build` when done.
  The 09:30 client capture and its dump are deleted; `target/vdi-probe/` is empty.

- **Agent-cursor frame workflow, end to end.** `diff` on two saved frames is proven
  (`frame-962` vs `frame-963`: 20.52% in 9 regions). `before`/`after` against a live window is
  proven by tests and one smoke run, but no agent has run the full capture, click, capture, read
  loop yet. video-studio is expected to be first; fix anything it finds.
- **Known low gaps from review round 7, deliberately left:** if `after` fails on a size change,
  the previous after/diff pictures stay in the set folder; two simultaneous runs on one set
  folder can race (no lock); stale pictures from an earlier run with a different tile count
  survive; tiles can overlap where no blank row allows a clean cut, so one changed pixel can
  count in two tiles; `--cursor` isn't stored in `set.toml`.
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
lever. One `--cursor` capture over WezTerm showed no cursor, unexplained. The legibility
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
./build.sh test                        # 104 unit tests (diff parity, before/after, hotkey, sizing)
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
