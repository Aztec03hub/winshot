#!/usr/bin/env bash
# Build winshot.exe, install it on the Windows side, and put the WSL shim on PATH.
#   ./install.sh [BIN_DIR]     default BIN_DIR: ~/.local/bin
set -euo pipefail
cd "$(dirname "$0")"
BIN="${1:-$HOME/.local/bin}"
./build.sh
LOCALAPPDATA_WIN=$(cd /mnt/c && cmd.exe /c 'echo %LOCALAPPDATA%' | tr -d '\r')
DEST=$(wslpath -u "$LOCALAPPDATA_WIN")/winshot
BUILT=$(wslpath -u "${WINSHOT_TARGET_DIR:-$LOCALAPPDATA_WIN\\winshot-build\\target}")/release/winshot.exe
# The exe lives on NTFS: launching it from \\wsl.localhost would add startup cost.
mkdir -p "$DEST" "$BIN"
# A running hotkey keeps winshot.exe locked; stop it, copy, and start it again.
HOTKEY_WAS_RUNNING=
RESUME_TRIED=
hotkey_note() {
  [[ -n "$HOTKEY_WAS_RUNNING" ]] || return 0
  if [[ -n "$RESUME_TRIED" ]]; then
    echo "the hotkey was stopped to update winshot.exe and could not be restarted with its old options; start it again the way you started it (from the app that manages it, such as Holster, or winshot hotkey with your options)"
  else
    echo "the hotkey was stopped to update winshot.exe and the update failed before it could be restarted; start it again the way you started it (from the app that manages it, such as Holster, or winshot hotkey with your options)"
  fi
}
trap hotkey_note EXIT # also when a later step fails, so the user is never left with it silently off
if [[ -x "$DEST/winshot.exe" ]] && [[ "$("$DEST/winshot.exe" hotkey --status 2>/dev/null | tr -d '\r')" == running ]]; then
  # waits until the process is gone and has released the exe
  if ! "$DEST/winshot.exe" hotkey --stop >/dev/null; then
    if [[ "$("$DEST/winshot.exe" hotkey --status 2>/dev/null | tr -d '\r')" == running ]]; then
      echo "the hotkey could not be stopped, so winshot.exe was not updated; the hotkey is still running as it was"
    else
      echo "the hotkey could not be stopped cleanly and is no longer running, and winshot.exe was not updated; start it again the way you started it (from the app that manages it, such as Holster, or winshot hotkey with your options)"
    fi
    exit 1
  fi
  HOTKEY_WAS_RUNNING=1
fi
cp "$BUILT" "$DEST/winshot.exe"
if [[ -n "$HOTKEY_WAS_RUNNING" ]] && RESUME_TRIED=1 && "$DEST/winshot.exe" hotkey --resume; then
  echo "the hotkey was restarted with the options it had"
  HOTKEY_WAS_RUNNING=
fi
if [[ -e "$BIN/winshot" ]] && ! grep -q 'WSL front-end for winshot.exe' "$BIN/winshot"; then
  cp "$BIN/winshot" "$BIN/winshot.v0.bak"
  echo "backed up the previous $BIN/winshot to $BIN/winshot.v0.bak"
fi
sed "s|@WINSHOT_EXE@|$DEST/winshot.exe|" shim/winshot > "$BIN/winshot"
chmod 755 "$BIN/winshot"
# The Claude Code skill that teaches agents to use it (personal skills: every project).
SKILLS="${WINSHOT_SKILLS_DIR:-$HOME/.claude/skills}"
mkdir -p "$SKILLS/winshot"
cp skill/winshot/SKILL.md "$SKILLS/winshot/SKILL.md"
echo "installed the winshot skill to $SKILLS/winshot"
echo "installed $DEST/winshot.exe and $BIN/winshot"
"$BIN/winshot" list displays
