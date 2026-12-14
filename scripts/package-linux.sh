#!/usr/bin/env bash
# Build a Debian package without loading modules or touching a desktop session.
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."
version=$(awk -F'"' '/^version = / {print $2; exit}' pyproject.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
out=target/installers
mkdir -p "$out"
root=$(mktemp -d "$out/deb.XXXXXXXX")
trap 'rm -rf -- "$root"' EXIT
chmod 755 "$root"
install -d "$root/DEBIAN" "$root/usr/lib/roomkit-devices"
install -Dm755 packaging/linux/roomkit-devices "$root/usr/bin/roomkit-devices"
install -m755 scripts/{camera,microphone}-linux.sh "$root/usr/lib/roomkit-devices/"
install -Dm644 LICENSE "$root/usr/share/doc/roomkit-devices/copyright"
cat > "$root/DEBIAN/control" <<CONTROL
Package: roomkit-devices
Version: $version-1
Section: sound
Priority: optional
Architecture: all
Maintainer: Sylvain Boily <sylvainboilydroid@gmail.com>
Homepage: https://github.com/roomkit-live/roomkit-devices
Depends: kmod, pulseaudio-utils, sudo
Suggests: v4l2loopback-dkms
Description: RoomKit virtual camera and microphone setup tools
 Manage a dedicated v4l2loopback camera and a per-session microphone on
 PulseAudio or PipeWire-Pulse. Use roomkit-devices status to inspect them.
 Install a compatible kernel module and the RoomKit sender separately.
CONTROL
dpkg-deb --root-owner-group -Zxz --build "$root" "$out/roomkit-devices_${version}-1_all.deb"
