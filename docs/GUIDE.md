# winshot guide

Everyday commands, where files go, what the errors mean. Full option list: README.md.

## Everyday commands

```bash
winshot --window "Chrome" -o /tmp/winshot/chrome.png   # one app, sized for Claude
winshot list windows --filter chrome                   # find a window
winshot hotkey --autostart on                          # ctrl+backtick screenshots the focused display

winshot before --name save --window "Notepad"          # start a before/after set
winshot after --name save --check                      # exit 0 identical, 1 changed, 2 error
winshot diff a.png b.png --sheet                       # two existing PNGs, or two tile folders
```

Read the table `diff` and `after` print first. Open `diff-N.png` only for tiles marked CHANGED.

## Where files go

| what | where |
|---|---|
| winshot.exe | `%LOCALAPPDATA%\winshot` |
| shim | `~/.local/bin/winshot` |
| hotkey screenshots | `%USERPROFILE%\Pictures\winshot` |
| hotkey log | `%LOCALAPPDATA%\winshot\hotkey.log` |
| before/after sets | `%LOCALAPPDATA%\winshot\diffs\<name>\` (full-before.png, before-NofK.png, set.toml, after and diff pictures) |
| `diff A B` pictures | the folder of B, or `--out DIR` |

## Troubleshooting

| message | meaning and fix |
|---|---|
| `the window "..." (0x...) is gone (see `winshot list windows`); run `winshot before` again to start a new set` | the target window closed. Start a new set. |
| `the after frame is WxH but the before frame was WxH: the window was resized or moved to another display. The saved cuts no longer fit; run `winshot before --name N` again` | size changed since `before`. Rerun `before`. |
| `no set in DIR (run `winshot before --name ...` first)` | no set by that name. Run `before`. |
| `--name 'N' must be 1-64 letters, digits, '_' or '-' (dots only inside)` | pick a valid name. |
| `--name 'N' is a Windows device name; pick another` | e.g. CON or NUL. |
| `the image has transparent pixels; winshot diff only compares opaque screenshots` | use an opaque screenshot. |
| `tile N: sizes differ, A is WxH and B is WxH` | images must be the same size; nothing is padded. |
| `give two files or two folders, not one of each` | fix the arguments. |
| `no PNG tiles in A or B` | the folders hold no tiles to compare. |
| `the folders don't pair up:` | a tile exists on one side only; names pair by `-NofM`. |
| `'x' is not x,y,w,h` | bad `--mask`; a negative start needs `--mask=-5,0,3,3`. |

## Uninstall

1. `winshot hotkey --autostart off` and `winshot hotkey --stop`.
2. Delete `%LOCALAPPDATA%\winshot` (exe, hotkey log, `diffs\`) and `~/.local/bin/winshot`.
3. Optional: `%USERPROFILE%\Pictures\winshot` holds your saved screenshots.
