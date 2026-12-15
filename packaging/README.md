# System installers

These packages install the devices used by [the RoomKit sender](../README.md#install).
Download the packages and `SHA256SUMS` from the [0.6.0 release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.6.0).
Install the Python wheel separately. If you build from the repository root,
outputs go to `target/installers/` and use the Python package version.

| Package | Installed components |
| --- | --- |
| `RoomKit-Devices-0.6.0-macos-arm64.pkg` | Signed and notarized camera activation app and/or audio driver |
| `RoomKit-Camera-0.6.0-win-x64.msi` | Camera source only, unsigned |
| `roomkit-devices_0.6.0-1_all.deb` | Setup commands for both devices |

## macOS on Apple silicon

Open the package, choose **RoomKit Camera** and/or **RoomKit Microphone**, and
close applications using the devices before continuing.

- For the microphone, restart the Mac to load the audio driver.
- For the camera, open **RoomKit Devices** in Applications, choose **Install**
  or **Update** and approve the extension in System Settings. Keep the app
  open until it reports **Enabled**.

To remove the camera, use **Remove** in RoomKit Devices and wait for confirmation
before moving the app to the Trash. Remove the microphone with
`scripts/driver.sh uninstall` from the source tree. This restarts Core Audio.

### Build and sign

Use Xcode, Python 3, Rust and the arm64 Rust target. The app and extension use the
[existing camera signing setup](../README.md#macos-123-or-later). The package
is restricted to Apple silicon because of the audio driver.

```bash
rustup target add aarch64-apple-darwin
scripts/package-macos.sh check       # exercise the payloads, then discard the package
export ROOMKIT_TEAM_ID=YOURTEAMID
scripts/package-macos.sh local       # only for the Mac provisioned for development
```

Keep the local package private. It contains development provisioning data,
a development-signed camera and an ad hoc audio driver. The installer itself
is unsigned. For distribution, put both **Developer ID Application** and
**Developer ID Installer** identities and their private keys in the keychain.
Run `scripts/package-macos.sh sign` to test both signatures locally. The
`-unnotarized.pkg` it produces is for inspection only. Configure notarization
interactively once and keep credentials out of the repo.

```bash
xcrun notarytool store-credentials roomkit-notary
scripts/package-macos.sh release
```

Set `ROOMKIT_NOTARY_PROFILE` to use another keychain profile. Release mode
allows Xcode to update provisioning profiles, exports the Developer ID app,
signs the audio driver and package, submits the package to Apple and checks
the stapled ticket and Gatekeeper assessment before saving the output.
See [Apple's signing guidance](https://developer.apple.com/documentation/security/resolving-common-notarization-issues).

Every build checks the two upgrade receipts, versions, bundle destinations
and payloads. On Apple silicon it also previews all three component selections
in Installer without changing the Mac. With the microphone installed, run
`cargo run --release --example mic_loopback -- --virtual-only` to verify
tone playback, silence and interruption. Quit apps using RoomKit Microphone
first. Omitting the flag also tests passthrough from your physical microphone.

## Windows 11 x64

The 0.6.0 MSI is unsigned. Check the download against the release checksum.
Close apps using the camera. If you previously registered it with
`scripts/camera-windows.ps1`, use that script's `uninstall` action first.
Run the MSI as an administrator. Start a sender and select **RoomKit Camera**.
Use **Settings → Apps → Installed apps → RoomKit Camera** to repair or remove
the camera. The MSI installs the Media Foundation source. Use a
[virtual cable](../README.md#windows-cable) for microphone output.
The [native microphone driver](../windows/microphone/README.md) is a
separate development build.

Build on Windows with Visual Studio C++ Build Tools and a Windows 11 SDK.
The helper downloads WiX 3.14.1 into the workspace and verifies its SHA-256.
Alternatively set `WIX_BIN` to the directory containing candle.exe and light.exe.

```powershell
.\packaging\windows\Get-Wix.ps1
.\scripts\package-windows.cmd
```

For Authenticode signing use a developer shell with `signtool.exe` on PATH
and set `ROOMKIT_SIGN_THUMBPRINT` to the signing certificate thumbprint.
The script signs and verifies both the DLL and MSI. Without that variable
it builds an unsigned test package. On a disposable Windows runner, CI installs
a lower-version fixture, upgrades it, rejects a downgrade, repairs a missing
DLL, replaces a same-version rebuild and tests clean installation and removal.
WiX reports ICE61 because we explicitly allow replacing an earlier build of
the same three-part version.

## Debian and Ubuntu

Download the DEB or build with `scripts/package-linux.sh` on Debian or Ubuntu. The architecture-independent
package installs the command and the two shell helpers. Use a kernel with a
compatible v4l2loopback module. Some kernels already ship it. Otherwise install
`v4l2loopback-dkms` and the matching kernel headers first.

```bash
# From the directory containing the downloaded package
sudo apt install ./roomkit-devices_0.6.0-1_all.deb
roomkit-devices camera install
roomkit-devices microphone install
roomkit-devices status
```

Run the helpers as the logged-in desktop user. Only loading or unloading a
kernel module needs sudo. The camera lasts until reboot, and the microphone
lasts until the PulseAudio or PipeWire-Pulse session ends. Start the sender
before opening the camera list. Close the sender and all camera readers
before removing the devices.

```bash
roomkit-devices microphone uninstall
roomkit-devices camera uninstall
sudo apt remove roomkit-devices
```

The package does not edit boot settings or change default devices. It leaves
pre-existing loopbacks alone. The helpers refuse to unload a shared module.
Microphone setup refuses to take over names used by unrelated devices.

On a clean, disposable runner with PulseAudio and sudo, run
`packaging/linux/test-installer.sh NEW.deb OLD.deb` to test the upgrade,
rollback after a failed microphone setup, collisions, repeated installation
and removal, and package purge. Without an older package, the script builds
a lower-version fixture. It creates an isolated audio server with synthetic
inputs and outputs.
