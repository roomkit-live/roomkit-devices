#!/usr/bin/env bash
# On a disposable Debian/Ubuntu worker, use a private PulseAudio server.
set -euo pipefail
cd "$(dirname "$0")/../.."
if [[ $EUID == 0 ]] || dpkg-query -W roomkit-devices >/dev/null 2>&1; then
  echo "Use a clean runner as a non-root user with sudo." >&2
  exit 1
fi
current=${1:?Pass the new .deb and optionally a previous .deb}
version=$(dpkg-deb -f "$current" Version)
work=$(mktemp -d)
export XDG_RUNTIME_DIR="$work"
export PULSE_RUNTIME_PATH="$work/pulse"
export PULSE_STATE_PATH="$work/state"
export PULSE_SERVER="unix:$PULSE_RUNTIME_PATH/native"
cleanup() {
  pactl exit >/dev/null 2>&1 || true
  rm -rf -- "$work"
}
trap cleanup EXIT
# Load only the socket and synthetic devices, even if the host has a sound card.
env -u PULSE_SERVER pulseaudio --start -n --load=module-native-protocol-unix --exit-idle-time=-1
pactl load-module module-null-sink sink_name=test_speakers rate=48000 norewinds=1
pactl load-module module-remap-source source_name=test_mic master=test_speakers.monitor
pactl set-default-sink test_speakers
pactl set-default-source test_mic
check_defaults() {
  [[ $(pactl get-default-sink) == test_speakers ]]
  [[ $(pactl get-default-source) == test_mic ]]
}
check_empty() {
  local modules
  modules=$(pactl list short modules)
  [[ $modules != *roomkit_* ]]
  check_defaults
}

# CI can use a lower-version fixture without fetching an old release.
previous=${2:-"$work/previous.deb"}
if [[ $# == 1 ]]; then
  dpkg-deb -R "$current" "$work/previous"
  sed -i 's/^Version: .*/Version: 0.5.0-1/' "$work/previous/DEBIAN/control"
  dpkg-deb --root-owner-group -b "$work/previous" "$previous"
fi
dpkg --compare-versions "$(dpkg-deb -f "$previous" Version)" lt "$version"
sudo dpkg -i "$previous"
roomkit-devices microphone install
before=$(pactl list short modules)
sudo dpkg -i "$current"
[[ $(dpkg-query -W -f='${Version}' roomkit-devices) == "$version" ]]
roomkit-devices microphone install
[[ $(pactl list short modules) == "$before" ]]
roomkit-devices status | grep -Fx 'RoomKit Microphone is available.'
roomkit-devices microphone uninstall
check_empty

# Installation and removal must both leave an unrelated sink alone.
foreign=$(pactl load-module module-null-sink sink_name=roomkit_feed)
if roomkit-devices microphone install; then exit 1; fi
roomkit-devices microphone uninstall
pactl unload-module "$foreign"
check_empty

# Fail the second load after the real sink has been created.
cat > "$work/pactl" <<'STUB'
#!/usr/bin/env bash
if [[ $1 == load-module && $2 == module-remap-source ]]; then exit 1; fi
exec /usr/bin/pactl "$@"
STUB
chmod +x "$work/pactl"
if PATH="$work:$PATH" roomkit-devices microphone install; then exit 1; fi
check_empty

for _ in {1..10}; do
  roomkit-devices microphone install >/dev/null
  check_defaults
  roomkit-devices microphone uninstall
  roomkit-devices microphone uninstall
  check_empty
done
sudo dpkg --purge roomkit-devices
[[ ! -e /usr/bin/roomkit-devices && ! -e /usr/lib/roomkit-devices ]]
echo "Debian upgrade, collision, rollback, ten microphone cycles and purge passed."
