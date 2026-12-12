# Changelog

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
