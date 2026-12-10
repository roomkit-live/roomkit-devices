# roomkit-devices

Desktop devices for an AI assistant on your own computer: **hear** what an application
plays, **speak** through a virtual microphone and **show** through a virtual camera. Any
video-call app (Zoom, Meet, Teams…) can then pick "RoomKit" as its microphone and camera.

One Rust core with a Python binding, so an assistant does not have to stitch together a
virtual audio driver, a capture library and a camera plugin. Real-time audio stays in Rust
threads, outside Python's GIL. macOS first.

| | macOS | Linux | Windows |
|---|---|---|---|
| Hear an application | ✅ Core Audio process tap (14.2+) | — | — |
| Virtual microphone | ✅ RoomKit audio driver (AudioServerPlugIn) | planned: PipeWire source | planned: driver |
| Virtual camera | planned: CoreMediaIO Camera Extension | planned: v4l2loopback | planned: `MFCreateVirtualCamera` |

## Install

On an Apple silicon Mac with Python 3.12 or later, install the prebuilt wheel. Capturing
an application's sound requires macOS 14.2 or later.

```bash
python -m pip install 'roomkit-devices @ https://github.com/roomkit-live/roomkit-devices/releases/download/v0.1.0/roomkit_devices-0.1.0-cp312-abi3-macosx_11_0_arm64.whl'
```

RoomKit Microphone also needs the system audio driver. Download the **Source code** archive
from the [v0.1.0 release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.1.0)
and follow [Installing the driver](#installing-the-driver).

## Hear an application

```python
import roomkit_devices as rd

for app in rd.list_audio_apps():
    print(app.pid, app.bundle_id, app.name, app.is_playing)

with rd.AppAudioCapture(bundle_ids=["us.zoom.xos"]) as capture:  # 16 kHz mono, 20 ms
    while (frame := capture.read(timeout=1.0)) is not None:
        handle(frame.data, frame.timestamp_ns)  # s16le bytes, time.monotonic_ns() clock
```

`async for frame in rd.frames(capture)` gives the same frames to asyncio.

- A bundle ID takes the app's helpers along: `com.google.Chrome` also captures
  `com.google.Chrome.helper`, where a Meet call plays.
- Processes that start playing after the capture began join it: start listening before
  joining the call.
- `AppAudioCapture(system=True)` captures everything except `exclude_bundle_ids` /
  `exclude_pids` — and always except this process, so an assistant never hears its own voice
  through it.
- The tapped app still plays through your speakers or headphones (the tap is unmuted).
- No microphone is opened: the tap's aggregate device has no sub-device, so a Bluetooth
  headset never drops to its call profile.

### Permission

macOS asks for **System Audio Recording** the first time. Without it, a tap delivers
**silence, not an error** — check `rd.audio_capture_permission()` (`"granted"`, `"denied"`,
`"not_determined"`, `"unknown"`).

The permission belongs to the app *responsible* for the process: from a terminal, the
terminal. Most terminals do not declare `NSAudioCaptureUsageDescription`, so macOS cannot ask:
add the terminal by hand in System Settings → Privacy & Security → Screen & System Audio
Recording, then quit and reopen it. Either list on that page works: **System Audio Recording
Only**, or the list above it, which also allows screen recording. An app bundle declares the
usage string in its `Info.plist`.

## Speak through RoomKit Microphone

The RoomKit audio driver adds **RoomKit Microphone** to the computer: pick it as the microphone
in Zoom, Meet or QuickTime, and they hear what the assistant plays into it.

```python
with rd.VirtualMicrophone() as mic:  # 48 kHz mono inside; any rate in
    for chunk in tts_stream():  # s16le bytes, as a TTS produces them
        mic.write(chunk, sample_rate=24000)  # waits while 1 s is queued: speaking speed
    mic.flush()  # the end of the utterance
    ...
    mic.clear()  # interrupted: silent at once
```

- `write` converts any rate and channel count, and waits while `buffer_ms` (1 s) of audio is
  queued — a voice generated faster than real time goes out at the speed it is spoken.
- `clear()` drops what is queued, and a `write` waiting for room returns at once.
- With nothing queued, the microphone is silent; nothing a past run left behind comes out.
- `rd.virtual_microphone_installed()` says whether the driver is there; without it, `start()`
  raises `NotInstalledError`.
- `rd.list_virtual_microphone_apps()` lists the processes recording from RoomKit Microphone:
  the calls it speaks into (for a web call, the browser's audio helper, its `app_bundle_id`
  the browser). The call to hear is found there, never picked.
- `rd.virtual_microphone_name()` is the microphone's name as the system shows it, read from the
  device (`None` without the driver): match device lists against it, never a copy of the name
  — an app hides it from its own microphones, where it would hear itself.

### Your voice too: passthrough

A computer is one participant in a call. Picking RoomKit Microphone in the call replaces your
microphone, so relay it: `VirtualMicrophone(passthrough=True)` mixes the default input (or
`passthrough=<uid>`, from `rd.list_input_devices()`) with the assistant's voice.

- Your voice arrives about 40 ms later than through the real microphone: 30 ms kept queued
  against the two devices' different clocks (a frame is skipped or repeated now and then to
  follow them), plus a buffer each side.
- `mic.passthrough_muted = True` silences you, not the assistant — a call's own mute button
  silences both.
- RoomKit Microphone can never relay itself (it refuses when it is the default input).
- RoomKit Microphone carries the sum of everything played into it: an app can keep a relay
  open (`VirtualMicrophone(passthrough=True)`, nothing written) so the call hears you between
  sessions, and open another `VirtualMicrophone` for the assistant's voice.
- If the assistant also plays on your speakers, your microphone hears it and the call gets it
  twice: wear headphones, or keep the assistant's voice off the speakers.

### Installing the driver

Open Terminal in the extracted source directory. Building the driver requires Rust with Cargo
and the Xcode Command Line Tools.

```bash
scripts/driver.sh install     # builds, then copies to /Library/Audio/Plug-Ins/HAL (admin)
scripts/driver.sh uninstall
```

Both restart the audio server (`coreaudiod`): every application's sound stops for a second.
The driver publishes two devices on one clock: the microphone, and a hidden output —
"RoomKit Microphone Feed" — that the library plays into and the microphone plays back. Hidden,
the feed stays out of every device list. The local build is signed for this Mac only
(ad hoc); a release needs a Developer ID signature and notarization.

## Join a call with RoomKit

`roomkit_devices.call.CallAudioBackend` is a RoomKit `VoiceBackend` for both voice modes (a
`VoiceChannel`, a realtime channel's transport). Install the wheel with its `call` extra
to include `roomkit[local-audio]`.

```bash
python -m pip install 'roomkit-devices[call] @ https://github.com/roomkit-live/roomkit-devices/releases/download/v0.1.0/roomkit_devices-0.1.0-cp312-abi3-macosx_11_0_arm64.whl'
```

```python
from roomkit_devices.call import CallAudioBackend

backend = CallAudioBackend(app_bundle_ids=["us.zoom.xos"], output_sample_rate=24000)
```

- The assistant hears the call application (the other participants) and the person's
  microphone, mixed; it speaks into RoomKit Microphone, the person's voice relayed
  (`passthrough=False` when the host keeps its own relay open).
- `set_input_muted` mutes the person for the assistant, which still hears the call; the call
  still hears them too (`backend.microphone.passthrough_muted` mutes them there).
- An interruption (`cancel_audio`, `interrupt`) silences it at once. In a VoiceChannel,
  `send_audio` returns once the call has heard the reply. In realtime it queues each chunk,
  waiting for space if the playback worker is already 64 chunks behind.
- The person hears it too: its voice also plays on their output (`monitor=True`, an output
  device, or `False`), cut with the call's on an interruption.
- In headphones the microphone never hears it: the backend reports `NATIVE_AEC` — no
  pipeline AEC, no half-duplex, no window after each reply where speech is dropped. On
  speakers the microphone hears it and the call's own audio: wear headphones.

## Development

```bash
uv sync                                      # builds the extension (maturin) into .venv
cargo test                                   # Rust tests
uv run pytest -q                             # Python tests
uv run ruff check . && uv run mypy python    # lint, types
cargo run --example levels -- us.zoom.xos    # live levels of an app (or a pid)
uv run python examples/record_app.py --help  # record an app to a WAV file
cargo run --example mic_loopback             # RoomKit Microphone end to end (driver installed)
uv run python examples/speak.py --tone 3     # play into RoomKit Microphone
uv run python examples/speak.py --passthrough --seconds 60   # + relay your microphone
```

`uv sync` rebuilds the extension whenever a `.rs` file changes (`[tool.uv] cache-keys`).
Tests that need the permission and real audio run with `ROOMKIT_DEVICES_LIVE=1`; the
microphone's run when the driver is installed.

## Layout

```
crates/roomkit-devices/      the Rust library (usable from Rust directly: luge-desktop)
  src/capture.rs             public capture API, target selection
  src/microphone.rs          public virtual microphone API
  src/convert.rs             mixing, resampling (rubato), framing, timestamps
  src/queue.rs               bounded frame queue (drops the oldest)
  src/macos/                 Core Audio: process list, tap + aggregate + IOProc, permission,
                             the feed player
crates/roomkit-audio-driver/ the macOS audio driver (AudioServerPlugIn, a cdylib) + Info.plist
crates/roomkit-devices-py/   PyO3 binding → roomkit_devices._native
python/roomkit_devices/      the Python package (re-exports, asyncio helper, stubs,
                             call.py: the RoomKit backend)
scripts/driver.sh            build, install, uninstall the driver
```

## Next

1. **Virtual camera (macOS)** — a CoreMediaIO Camera Extension fed through its sink stream,
   activated by a small signed helper app ("RoomKit Devices.app") that also installs the
   audio driver. Needs an Apple Developer ID.
2. Linux (PipeWire, v4l2loopback), then Windows.

## Known gaps

- The microphone runs at 48 kHz mono only; the HAL converts for apps that ask otherwise.
- The passthrough keeps the input device it opened with: switching the default input (AirPods
  connecting) is not followed yet, nor is a rate change of that device. A microphone
  delivering bursts longer than ~30 ms (some Bluetooth headsets) runs dry now and then
  (`passthrough_underflows`); the cushion could adapt to the bursts it sees.
- No playback timestamps yet: an AEC that wants the assistant's voice as its reference
  would need when each written sample reaches the microphone.
- The driver is built for Apple silicon (arm64) only; an Intel build is a second target.
- The tap's format is read once: switching the output device to another rate during a
  capture is not followed yet (listen to `kAudioTapPropertyFormat`, rebuild the converter).
- Process names come from `proc_name`, which macOS refuses for other users' processes (some
  system daemons list with an empty name).

## License

MIT — see [LICENSE](LICENSE).
