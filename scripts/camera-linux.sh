#!/usr/bin/env bash
# Load a single dedicated loopback without replacing an existing module.
set -euo pipefail
case "${1:-}" in
  install)
    if grep -qx 'RoomKit Camera' /sys/devices/virtual/video4linux/video*/name 2>/dev/null; then
      echo "RoomKit Camera is already loaded."
    elif [[ -d /sys/module/v4l2loopback ]]; then
      echo "v4l2loopback is already loaded. Specify an existing loopback with --device or add a dedicated node with v4l2loopback-ctl." >&2
      exit 1
    else
      sudo modprobe v4l2loopback devices=1 'card_label=RoomKit Camera' exclusive_caps=1
    fi
    ;;
  uninstall)
    shopt -s nullglob
    names=(/sys/devices/virtual/video4linux/video*/name)
    if [[ ${#names[@]} != 1 ]] || ! grep -qx 'RoomKit Camera' "${names[0]}"; then
      echo "Refusing to unload a shared or unrelated module." >&2
      exit 1
    fi
    sudo modprobe -r v4l2loopback
    ;;
  *) echo "Usage: $0 install|uninstall" >&2; exit 2 ;;
esac
