#!/usr/bin/env bash
# Build locally for a provisioned Mac, or distribute via Developer ID and notarization.
set -euo pipefail
cd "$(dirname "$0")/.."
case ${1:-} in
  check|local|sign|release) mode=$1 ;;
  *) echo "Usage: $0 check|local|sign|release" >&2; exit 2 ;;
esac
if [[ $mode != check ]]; then
  : "${ROOMKIT_TEAM_ID:?Set ROOMKIT_TEAM_ID to your Apple Developer team ID}"
  [[ $ROOMKIT_TEAM_ID =~ ^[A-Z0-9]{10}$ ]]
fi
version=$(awk -F'"' '/^version = / {print $2; exit}' pyproject.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
out="$PWD/target/installers"
mkdir -p "$out"
work=$(mktemp -d "$out/mac.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
archive="$work/RoomKitDevices.xcarchive"
app='RoomKit Devices.app'
driver='RoomKit Audio.driver'
name="RoomKit-Devices-$version-macos-arm64"
options=()
sign=()
signed=false
if [[ $mode == release || $mode == sign ]]; then
  signed=true
  profile=${ROOMKIT_NOTARY_PROFILE:-roomkit-notary}
  identities=$(security find-identity -v -p basic)
  for kind in Application Installer; do
    identity=$(grep -F "Developer ID $kind:" <<<"$identities" | grep -F "($ROOMKIT_TEAM_ID)" |
      awk 'NR==1 {print $2}' || true)
    if [[ ! $identity =~ ^[0-9A-Fa-f]{40}$ ]]; then
      echo "Missing Developer ID $kind signing identity for this team." >&2
      exit 1
    fi
    if [[ $kind == Application ]]; then application=$identity; else installer=$identity; fi
  done
  if [[ $mode == release ]]; then
    xcrun notarytool history --keychain-profile "$profile" >/dev/null
  else
    name="$name-unnotarized"
  fi
  options=(-allowProvisioningUpdates)
  sign=(--sign "$installer" --timestamp)
else
  name="$name-local"
fi

if [[ $mode == check ]]; then
  scripts/camera-macos.sh build
  source_app="$PWD/target/camera/unsigned/Build/Products/Release/$app"
else
  xcodebuild -quiet -project macos/RoomKitDevices.xcodeproj -scheme RoomKitDevices \
    -configuration Release -destination 'generic/platform=macOS' \
    -derivedDataPath "$PWD/target/camera/archive" -archivePath "$archive" \
    ${options[@]+"${options[@]}"} DEVELOPMENT_TEAM="$ROOMKIT_TEAM_ID" archive
  source_app="$archive/Products/Applications/$app"
fi
if "$signed"; then
  xcodebuild -quiet -exportArchive -archivePath "$archive" -exportPath "$work/export" \
    -exportOptionsPlist packaging/macos/ExportOptions.plist -allowProvisioningUpdates
  source_app="$work/export/$app"
fi
micdir="Library/Audio/Plug-Ins/HAL"
mkdir -p "$work/camera/Applications" "$work/audio/$micdir" "$work/packages"
ditto "$source_app" "$work/camera/Applications/$app"
camera="$work/camera/Applications/$app"
plugin="$camera/Contents/Library/SystemExtensions/com.roomkit.devices.camera.systemextension"
cargo build --release --locked --target aarch64-apple-darwin -p roomkit-audio-driver
audio="$work/audio/$micdir/$driver"
mkdir -p "$audio/Contents/MacOS"
cp crates/roomkit-audio-driver/Info.plist "$audio/Contents/"
cp target/aarch64-apple-darwin/release/libroomkit_audio_driver.dylib "$audio/Contents/MacOS/RoomKit Audio"
if "$signed"; then
  codesign --force --options runtime --timestamp --sign "$application" "$audio"
else
  codesign --force --sign - "$audio"
fi
if [[ $mode != check ]]; then
  test -s "$camera/Contents/embedded.provisionprofile"
  for item in "$plugin" "$camera" "$audio"; do
    codesign --verify --deep --strict "$item"
    if [[ $item == "$audio" && $mode == local ]]; then continue; fi
    info=$(codesign -dv --verbose=4 "$item" 2>&1)
    grep -Fxq "TeamIdentifier=$ROOMKIT_TEAM_ID" <<<"$info"
    if "$signed"; then
      grep -q '^Authority=Developer ID Application:' <<<"$info"
    fi
  done
fi

# Always use the system installation paths, even when Xcode has other copies.
component() {
  local id=$1 file=$2
  local plist="$work/$id.plist"
  pkgbuild --analyze --root "$work/$id" "$plist"
  plutil -replace 0.BundleIsRelocatable -bool NO "$plist"
  pkgbuild --root "$work/$id" --component-plist "$plist" --ownership recommended \
    --identifier "com.roomkit.devices.pkg.$id" --version "$version" --install-location / \
    "$work/packages/$file.pkg"
}
component camera Camera
component audio Audio
pkg="$work/$name.pkg"
productbuild --distribution packaging/macos/Distribution.xml --resources packaging/macos \
  --package-path "$work/packages" ${sign[@]+"${sign[@]}"} "$pkg"
pkgutil --expand-full "$pkg" "$work/inspect"
python3 packaging/macos/verify_installer.py "$pkg" "$version"
packed_app="$work/inspect/Camera.pkg/Payload/Applications/$app"
packed_audio="$work/inspect/Audio.pkg/Payload/$micdir/$driver"
cmp "$camera/Contents/MacOS/RoomKit Devices" "$packed_app/Contents/MacOS/RoomKit Devices"
cmp "$audio/Contents/MacOS/RoomKit Audio" "$packed_audio/Contents/MacOS/RoomKit Audio"
test -x "$packed_app/Contents/Library/SystemExtensions/com.roomkit.devices.camera.systemextension/Contents/MacOS/com.roomkit.devices.camera"
if [[ $mode == check ]]; then
  echo "Verified both installer payloads. Discarding unsigned test package."
  exit 0
fi
if "$signed"; then
  pkgutil --check-signature "$pkg"
  codesign --verify --deep --strict "$packed_app"
  codesign --verify --strict "$packed_audio"
fi
if [[ $mode == release ]]; then
  xcrun notarytool submit "$pkg" --keychain-profile "$profile" --wait
  xcrun stapler staple "$pkg"
  xcrun stapler validate "$pkg"
  spctl --assess --type install --verbose "$pkg"
elif [[ $mode == sign ]]; then
  echo "Signed test package only. Not notarized. Do not distribute."
else
  echo "Development package for this provisioned Mac only. Do not distribute."
fi
mv "$pkg" "$out/"
echo "Built $out/$name.pkg"
