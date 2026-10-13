#!/usr/bin/env bash
# The RoomKit audio driver (macOS): "RoomKit Microphone" and its hidden feed.
#
#   scripts/driver.sh build       target/driver/RoomKit Audio.driver, signed for this Mac only
#   scripts/driver.sh install     build, then copy into /Library/Audio/Plug-Ins/HAL (admin)
#   scripts/driver.sh uninstall   remove it (admin)
#
# Installing or removing restarts the audio server (coreaudiod): every application's sound
# stops for a second. Admin rights come from sudo in a terminal, from the macOS password
# dialog otherwise.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NAME="RoomKit Audio"
BUNDLE="$ROOT/target/driver/$NAME.driver"
HAL="/Library/Audio/Plug-Ins/HAL"

build() {
  cargo build --release -p roomkit-audio-driver --manifest-path "$ROOT/Cargo.toml"
  rm -rf "$BUNDLE"
  mkdir -p "$BUNDLE/Contents/MacOS"
  cp "$ROOT/crates/roomkit-audio-driver/Info.plist" "$BUNDLE/Contents/Info.plist"
  cp "$ROOT/target/release/libroomkit_audio_driver.dylib" "$BUNDLE/Contents/MacOS/$NAME"
  codesign --force --sign - "$BUNDLE"
  echo "built $BUNDLE"
}

# Runs this script as root with the given subcommand.
as_root() {
  if [ "$(id -u)" -eq 0 ]; then
    "$0" "$@"
  elif [ -t 0 ]; then
    sudo "$0" "$@"
  else
    osascript \
      -e 'on run argv' \
      -e 'set command to ""' \
      -e 'repeat with arg in argv' \
      -e 'set command to command & quoted form of (arg as text) & " "' \
      -e 'end repeat' \
      -e 'do shell script command with administrator privileges' \
      -e 'end run' \
      "$ROOT/scripts/driver.sh" "$@"
  fi
}

restart_audio() {
  # launchd starts it again at once, and it loads the plug-ins it finds.
  killall coreaudiod 2>/dev/null || true
}

case "${1:-}" in
  build)
    build
    ;;
  install)
    build
    as_root _install
    echo "installed $HAL/$NAME.driver"
    ;;
  uninstall)
    as_root _uninstall
    echo "removed $HAL/$NAME.driver"
    ;;
  _install)
    rm -rf "$HAL/$NAME.driver"
    cp -R "$BUNDLE" "$HAL/"
    chown -R root:wheel "$HAL/$NAME.driver"
    restart_audio
    ;;
  _uninstall)
    rm -rf "$HAL/$NAME.driver"
    restart_audio
    ;;
  *)
    sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
