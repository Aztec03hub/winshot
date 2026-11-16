# winshot guide

A map for a new session or agent. It adds only what the other docs lack (uninstall,
troubleshooting, caveats, verified vs assumed) and points to the rest. Run `winshot --help`
and `winshot <command> --help` for the exact option text.

| for | read |
|---|---|
| every option, with examples | `README.md` "CLI" and "The hotkey" |
| how an agent should take and read a shot | `skill/winshot/SKILL.md` (also installed to `~/.claude/skills/winshot/`) |
| measurements and why each choice was made | `docs/DESIGN.md` (sizing 5b-5d, hotkey 6b, open items 8) |
| state, refuted claims, what is untested | `HANDOFF.md` |

## What it does and does not do

- Does: captures the Windows desktop (Windows.Graphics.Capture) at true physical resolution
  per monitor, window, process, exe or region; sizes the result so Claude can read the smallest
  text and splits long images into tiles; `--raw` writes one lossless PNG for people; a global
  hotkey screenshots the focused display to a file and the clipboard.
- Does not: capture Linux GUIs, phones or Playwright pages; alter colours; write an OCR
  sidecar; collapse blank space (all ruled out by Phil); output JPEG; handle HDR (untested).
- Why Windows-native: WSL cannot reach the Windows compositor (README "Why this exists").

## Data flow

`winshot` (bash shim, `shim/winshot`) translates absolute WSL paths to Windows paths, runs
`%LOCALAPPDATA%\winshot\winshot.exe` through interop, and maps the printed
`<path> (WxH)` lines back to WSL paths. The exe: asserts PerMonitorV2 (manifest from
`build.rs`, checked in `src/capture.rs`), captures frames and refuses any not exactly
monitor-sized, then (default mode) OCRs, finds the smallest text per letter shape, picks a
scale, tiles if needed (`src/tile.rs`), and encodes PNG (`src/encode.rs`). The hotkey is a
resident process of the same exe (`src/hotkey.rs`).

## Everyday commands

```bash
winshot list displays                     # physical size, scale, position
winshot list windows --filter chrome      # hwnd, pid, exe, state, title
mkdir -p /tmp/winshot && winshot --window "Chrome" -v -o /tmp/winshot/chrome-$(date +%H%M%S).png
winshot --display primary -o /tmp/winshot/screen.png
winshot --raw --region 100,100,800,500 -o /tmp/winshot/zoom.png    # lossless zoom
winshot --from /tmp/page.png -o /tmp/winshot/page.png              # size a saved PNG
winshot hotkey --status                   # prints running / not running
winshot hotkey --log                      # log path and last 25 lines
```

Inspecting results: read EVERY printed path in order (tiles `-1of3`..., one file per monitor
`-DISPLAY1`). `-v` prints the size Claude will see, exact tokens (`ceil(w/28) x ceil(h/28)`),
and which text set the scale. Without `-o` the file lands in the current directory.

Tile splitting: the smallest text (per shape: lowercase 9 px, caps 7, digits 6, measured
for Claude) sets the scale. If fitting the long edge (default 2000, `--long-edge`) stays within
5% of that scale it stays one image, else the long axis is cut into balanced tiles in blank
rows. Multi-monitor captures split at monitor edges first. Thumbnail text can force an extra
tile (documented, accepted). `--text-scale S` skips measuring; `--max-detail` keeps images that
already fit at full size.

## Hotkey, log, files

- Default `ctrl+backtick`; files in `C:\Users\<you>\Pictures\winshot\` named
  `<date>_<time>_<ms>-<window title>.png`; clipboard gets image, path text and file list.
- Log: `%LOCALAPPDATA%\winshot\hotkey.log` (`winshot hotkey --log`), it starts over once past 256 KiB. It
  records errors, the RDP hook install/removal and counts of key events, never which keys.
- Calibration cache: `%LOCALAPPDATA%\winshot\calibration.toml` (`src/calibrate.rs:367`), used
  only by `--raw --scale auto`.
- Autostart is the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value written by
  `winshot hotkey --autostart on`; options are stored in that command line.

## Install, update, uninstall

Needs the Windows Rust toolchain (msvc) and VS Build Tools.

```bash
cd ~/claude_projects/winshot
./build.sh test         # unit tests (run on Windows)
./install.sh            # build; stops a running hotkey; copies exe, shim, skill; lists displays
winshot hotkey          # install.sh does not restart the hotkey; start it again
```

Update = run `install.sh` again. Uninstall (not scripted; verify each path first):

```bash
winshot hotkey --autostart off && winshot hotkey --stop
rm ~/.local/bin/winshot                      # exact names, no globs
rm -r ~/.claude/skills/winshot
# then delete C:\Users\<you>\AppData\Local\winshot (exe, log, calibration)
# and C:\Users\<you>\AppData\Local\winshot-build (build output); screenshots in Pictures\winshot are yours
```

Permissions: none beyond a normal user. It is not elevated, uses no service or scheduled task,
and writes only the paths above.

## Troubleshooting

| symptom | cause / action (messages from `skill/winshot/SKILL.md`) |
|---|---|
| `command not found: winshot` | run `./install.sh`, check `~/.local/bin` is on PATH |
| `no matching window` | `winshot list windows --filter <word>`, use the hwnd |
| entirely black frame | DRM video or GPU capture failure; try `--display` |
| `DPI virtualisation is active` | do not work around it; the manifest was not embedded |
| `cannot all go to --stdout` | several images; use `-o` |
| `cannot register ctrl+...` | another program owns the combination; pick `--key` |
| hotkey does nothing in a remote window | read `winshot hotkey --log`: is the hook installed, how many key events did it see? Elevated remote windows are not covered |
| `UtilAcceptVsock ... accept4 failed 110` | WSL to Windows interop timeout when the machine is loaded; retry |
| install.sh cannot overwrite the exe | the hotkey is running; install.sh stops it, or `winshot hotkey --stop` |

## Safety caveats

- Every hotkey press, and `scripts/check-hotkey.py`, overwrites the Windows clipboard. Warn the
  user before running that script; it was once run unannounced and replaced text they had copied.
- Screenshots show whatever is on screen; window titles go into file names and clipboard text.
- Do not start or stop the user's hotkey from an agent; `--status` is read-only.
- The hotkey takes its key from every program (`ctrl+backtick` is also Sublime and VS Code's
  console key). Alt/Win combos leak a lone modifier to a remote machine.
- `scripts/count-tokens.py` and `claude-legibility.py` need an API key; the key is deliberately
  not exported (HANDOFF.md). Never print it.
- The hook is a low-level keyboard hook, which antivirus may flag; it exists only while an RDP
  client is in front. No flag was ever observed.

## Verified vs assumed

Verified by measurement or live test (details in DESIGN and HANDOFF): physical-resolution capture
on a mixed-DPI rig; token counts against the API's `count_tokens`; Claude's legibility thresholds
for Consolas and Segoe UI; hotkey file and clipboard output with pixel comparison; the hotkey
live in `mstsc` (several presses and a hold, reported by Phil); burst presses.

Assumed or untested: HDR; Windows App, Citrix and VMware viewers (matched by exe name only);
full-screen remote windows; Claude Code's own image-paste key on the bitmap format; other fonts,
colour text and non-Latin scripts; whether the Run-key launch flashes a console window.
