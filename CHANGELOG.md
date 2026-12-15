# Changelog

## 0.6.0

- Added system installers for the macOS camera and microphone, Windows 11 camera and Debian/Ubuntu setup tools. The Python and Rust senders remain separate.
- Added installer checks for upgrades, repair and removal on Windows, and for component selection and upgrade metadata on macOS.
- Linux microphone setup now refuses conflicting device names and removes its own feed if creating the microphone fails. The Debian tests cover upgrades with an active microphone and repeated setup and removal.
- Added a macOS `mic_loopback --virtual-only` check that leaves the physical microphone closed.
- Added a Windows 11 x64 WaveRT virtual microphone for development and testing. The unsigned Windows MSI installs only the camera. Use a separate virtual audio cable for calls.
- Windows detects the native RoomKit Audio pair even with localized endpoint names. Explicit cable settings take priority and VB-CABLE remains supported.
- Fixed gaps in Windows microphone playback when the audio worker wakes more than 10 ms apart. The native driver also keeps its endpoints out of the system defaults.

[GitHub release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.6.0) · [PyPI distributions](https://pypi.org/project/roomkit-devices/0.6.0/#files)

## 0.5.0

- Rust and Python now publish RoomKit video frames through a shared native virtual camera API. The output is 1280 × 720 with aspect-preserving scaling for RGB24, BGR24, I420 and NV12 inputs.
- RoomKit Camera on macOS uses a Core Media I/O extension and activation app. Version 0.2 adds an input stream and restores the moving test pattern when the producer leaves.
- Windows 11 x64 uses a Media Foundation source and a session camera. Linux uses a dedicated v4l2loopback device.
- The Python `video` extra uses the native driver by default. For explicit pyvirtualcam backends, install `video-legacy`.

[GitHub release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.5.0) · [PyPI distributions](https://pypi.org/project/roomkit-devices/0.5.0/#files)

## 0.4.0

- Linux and Windows support application, system and microphone capture, device and process discovery, and per-application ducking through the existing Rust and Python APIs.
- Linux uses PulseAudio or PipeWire-Pulse. `scripts/microphone-linux.sh` creates RoomKit Microphone for the current session.
- Windows uses WASAPI process loopback (build 20348+) and a separately installed virtual audio cable for microphone output.
- All three platforms share the virtual microphone queue, conversion, interruption handling and passthrough mixer.
- The macOS microphone driver from 0.1.0 remains compatible.

[GitHub release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.4.0) · [PyPI distributions](https://pypi.org/project/roomkit-devices/0.4.0/#files)

## 0.3.0

- `OutputDucker` lowers what other applications play while an assistant talks, and brings it back (macOS 14.2 or later).
- `roomkit_devices.focus.SystemDucking` is the ducking provider of RoomKit's audio focus: a local voice session lowers the other applications while it lasts. The `focus` extra brings roomkit 0.122.
- The RoomKit Microphone driver from 0.1.0 also works with this release.

[GitHub release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.3.0) · [PyPI distributions](https://pypi.org/project/roomkit-devices/0.3.0/#files)

## 0.2.0

- Microphone and application captures can run side by side. Each frame carries its source and a host-clock timestamp.
- RoomKit call integrations can use `connect_inputs` for separate voice sessions and `on_input_frame` to receive each stream before mixing.
- The Apple silicon wheel for CPython 3.12 and later and the source archive are available on PyPI. The RoomKit Microphone driver from 0.1.0 also works with this release.

[GitHub release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.2.0) · [PyPI distributions](https://pypi.org/project/roomkit-devices/0.2.0/#files)

## 0.1.0

- First Apple silicon release with application audio capture and the RoomKit Microphone driver.

[GitHub release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.1.0)
