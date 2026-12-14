#!/usr/bin/env bash
# Build and validate the native Core Media I/O camera independently of Python.
set -euo pipefail

cd "$(dirname "$0")/.."
out="$PWD/target/camera"
project=macos/RoomKitDevices.xcodeproj
app="RoomKit Devices.app"
extension=com.roomkit.devices.camera
installed="/Applications/$app"
mkdir -p "$out"

build() {
  local kind=$1 derived="$out/$1"
  local -a options
  if [[ $kind == unsigned ]]; then
    options=(CODE_SIGNING_ALLOWED=NO)
  else
    options=(-allowProvisioningUpdates)
    if [[ ${2:-} == --register-device ]]; then
      options+=(-allowProvisioningDeviceRegistration)
    fi
    if [[ -n ${ROOMKIT_TEAM_ID:-} ]]; then
      options+=("DEVELOPMENT_TEAM=$ROOMKIT_TEAM_ID")
    fi
  fi
  xcodebuild -quiet -project "$project" -scheme RoomKitDevices -configuration Release \
    -destination "platform=macOS,arch=$(uname -m)" -derivedDataPath "$derived" "${options[@]}" build
  product="$derived/Build/Products/Release/$app"
  plugin="$product/Contents/Library/SystemExtensions/$extension.systemextension"
  test -x "$plugin/Contents/MacOS/$extension"
  test "$(plutil -extract CFBundleIdentifier raw "$plugin/Contents/Info.plist")" = "$extension"
  test "$(plutil -extract CFBundlePackageType raw "$plugin/Contents/Info.plist")" = SYSX
  echo "Built $product"
}

compile_check() {
  local name=$1
  shift
  xcrun swiftc -parse-as-library -target "$(uname -m)-apple-macos12.3" -warnings-as-errors \
    macos/CameraExtension/{Camera,Frames}.swift macos/Tests/PatternMotion.swift \
    "macos/Tests/$name.swift" "$@" -o "$out/$name"
}

compile_verifier() {
  compile_check VerifyCamera -Xlinker -sectcreate -Xlinker __TEXT -Xlinker __info_plist \
    -Xlinker macos/Tests/VerifyInfo.plist
}

case "${1:-}" in
  build)
    build unsigned
    echo "Unsigned build for validation only. Use install for a signed build."
    ;;
  test)
    compile_verifier
    compile_check CameraTests
    "$out/CameraTests" "$out/test-frame.png"
    echo "Frame from the camera stream: $out/test-frame.png"
    ;;
  project)
    open "$project"
    ;;
  install)
    if [[ $# -gt 2 || ( $# -eq 2 && $2 != --register-device ) ]]; then
      echo "Usage: $0 install [--register-device]" >&2
      exit 2
    fi
    build signed "${2:-}"
    codesign --verify --deep --strict "$product"
    team=$(codesign -dv "$product" 2>&1 | sed -n 's/^TeamIdentifier=//p')
    plugin_team=$(codesign -dv "$plugin" 2>&1 | sed -n 's/^TeamIdentifier=//p')
    service=$(plutil -extract CMIOExtension.CMIOExtensionMachServiceName raw "$plugin/Contents/Info.plist")
    if [[ -z $team || $team == 'not set' || $team != "$plugin_team" || $service != "$team.$extension" ]]; then
      echo "Check the Apple signing team and Mach service name for both targets." >&2
      exit 1
    fi
    if [[ -e "$installed" || -L "$installed" ]]; then
      if ! diff -qr "$product" "$installed" >/dev/null; then
        echo "A different app is already at $installed. Quit it and replace it in Finder, then open it." >&2
        open -R "$product"
        exit 1
      fi
    else
      ditto "$product" "$installed"
    fi
    echo "Choose Install in RoomKit Devices and approve the extension in System Settings."
    open "$installed"
    ;;
  uninstall)
    test -d "$installed" || { echo "No app at $installed" >&2; exit 1; }
    echo "Choose Remove in RoomKit Devices. Wait for confirmation before removing the app."
    open "$installed"
    ;;
  status|verify)
    systemextensionsctl list | grep -F "$extension" || true
    compile_verifier
    "$out/VerifyCamera" "--$1"
    ;;
  *)
    echo "Usage: $0 build|test|project|install|status|verify|uninstall" >&2
    exit 2
    ;;
esac
