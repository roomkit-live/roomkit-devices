#!/usr/bin/env bash
# Provision the virtual cable in this user's PulseAudio or PipeWire-Pulse
# session. No root, service restart or change to the default devices.
set -euo pipefail
export LC_ALL=C

modules=$(pactl list short modules)
find_feed() {
  awk '$2 == "module-null-sink" && /[[:space:]]sink_name=roomkit_feed([[:space:]]|$)/ {print $1}' <<<"$modules"
}
find_mic() {
  awk '$2 == "module-remap-source" && /[[:space:]]source_name=roomkit_microphone([[:space:]]|$)/ && /[[:space:]]master=roomkit_feed.monitor([[:space:]]|$)/ {print $1}' <<<"$modules"
}
feed=$(find_feed)
mic=$(find_mic)

case "${1:-}" in
  install)
    if [[ -n $feed && -n $mic ]]; then
      echo "RoomKit Microphone is already installed for this session."
      exit 0
    fi
    if [[ -n $feed || -n $mic ]]; then
      echo "Incomplete RoomKit cable. Run $0 uninstall before installing again." >&2
      exit 1
    fi
    default_sink=$(pactl get-default-sink)
    default_source=$(pactl get-default-source)
    # On native PulseAudio the idle null sink otherwise buffers up to 2 s.
    options=()
    if [[ $(pactl info) != *PipeWire* ]]; then
      options+=(norewinds=1)
    fi
    feed=$(pactl load-module module-null-sink sink_name=roomkit_feed \
      "sink_properties='device.description=\"RoomKit Microphone Feed\"'" \
      rate=48000 channels=1 channel_map=mono "${options[@]}")
    trap 'if [[ -n $mic ]]; then pactl unload-module "$mic"; fi; pactl unload-module "$feed"' ERR
    mic=$(pactl load-module module-remap-source master=roomkit_feed.monitor \
      source_name=roomkit_microphone "source_properties='device.description=\"RoomKit Microphone\"'" \
      rate=48000 channels=1 channel_map=mono master_channel_map=mono)
    # A policy module may auto-select a new device. Leave existing physical
    # defaults alone on desktops where this happens.
    if [[ $(pactl get-default-sink) == roomkit_feed && $default_sink != auto_null ]]; then
      pactl set-default-sink "$default_sink"
    fi
    if [[ $(pactl get-default-source) == roomkit_microphone && $default_source != *.monitor ]]; then
      pactl set-default-source "$default_source"
    fi
    trap - ERR
    echo "Select RoomKit Microphone in the call. Keep your usual speakers and microphone as defaults."
    ;;
  uninstall)
    if [[ -n $mic ]]; then pactl unload-module "$mic"; fi
    if [[ -n $feed ]]; then pactl unload-module "$feed"; fi
    ;;
  *)
    echo "Usage: $0 install|uninstall" >&2
    exit 2
    ;;
esac
