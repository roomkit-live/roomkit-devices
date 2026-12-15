# roomkit-devices

RoomKit Devices gives Rust and Python applications access to desktop audio and virtual
cameras on macOS, Linux and Windows. Send RoomKit video to a call, capture the call and
the local microphone separately, record system audio, speak through a virtual microphone
or lower other apps while an assistant talks.
The Rust core processes audio outside Python's GIL.

| | macOS | Linux | Windows |
|---|---|---|---|
| Application and system output | Core Audio process tap (14.2+) | PulseAudio / PipeWire-Pulse stream monitors | WASAPI process loopback (build 20348+) |
| Local microphone | Core Audio | PulseAudio / PipeWire-Pulse | WASAPI |
| Virtual microphone and passthrough | RoomKit AudioServerPlugIn | RoomKit source and feed | [Virtual cable](#windows-cable) · [native driver in development](#native-windows-microphone) |
| Lower other apps | Muted process tap (14.2+) | Stream volumes | Session volumes |
| [RoomKit Camera](#send-roomkit-video-to-a-virtual-camera) | Core Media I/O extension (12.3+) | v4l2loopback | Media Foundation, Windows 11 x64 |

## Install

Use Python 3.12 or later. Prebuilt wheels are available for Apple silicon Macs,
64-bit Windows (x86-64) and x86-64 Linux with glibc 2.28 or later.

```bash
python -m pip install 'roomkit-devices==0.6.0'
# Optional RoomKit integrations
python -m pip install 'roomkit-devices[call,focus]==0.6.0'
# RoomKit video frames and the virtual camera example
python -m pip install 'roomkit-devices[video]==0.6.0'
```

- **Linux** needs PulseAudio or PipeWire with its PulseAudio service. Install
  `pulseaudio-utils` on Debian or Ubuntu for the examples and virtual microphone helper.
- **Windows** needs build 20348 or later for application and system capture.
- **macOS** needs version 14.2 or later for application and system capture and ducking.

Application and system capture work without a virtual microphone. For virtual
devices, install the Python or Rust sender and choose a system package below.

| System | Download | Setup |
|---|---|---|
| macOS 12.3+ on Apple silicon | [Signed and notarized PKG](https://github.com/roomkit-live/roomkit-devices/releases/download/v0.6.0/RoomKit-Devices-0.6.0-macos-arm64.pkg) | Choose the camera, microphone or both. Open RoomKit Devices to enable the camera. Restart for the microphone. |
| Windows 11 x64 | [Camera MSI (unsigned)](https://github.com/roomkit-live/roomkit-devices/releases/download/v0.6.0/RoomKit-Camera-0.6.0-win-x64.msi) | Installs the camera only. Use a [virtual cable](#windows-cable) for the microphone. |
| Debian and Ubuntu | [Setup tools (DEB)](https://github.com/roomkit-live/roomkit-devices/releases/download/v0.6.0/roomkit-devices_0.6.0-1_all.deb) | Run `roomkit-devices microphone install` or `roomkit-devices camera install`. The camera needs v4l2loopback. |

See the [installer guide](https://github.com/roomkit-live/roomkit-devices/blob/v0.6.0/packaging/README.md)
for upgrades and removal. [SHA256SUMS](https://github.com/roomkit-live/roomkit-devices/releases/download/v0.6.0/SHA256SUMS)
covers the installers and Python packages.

### Build from source

Download the **Source code** archive from the
[v0.6.0 release](https://github.com/roomkit-live/roomkit-devices/releases/tag/v0.6.0)
for the scripts, examples and native driver sources. To build this checkout, use a Rust toolchain
supporting edition 2024. On Debian or Ubuntu install `libpulse-dev pkg-config`. Windows
builds use the MSVC Rust toolchain and the Visual Studio C++ build tools.

```bash
python -m pip install .
python examples/record_app.py --list
```

## Hear an application

```python
import roomkit_devices as rd

for app in rd.list_audio_apps():
    print(app.pid, app.bundle_id, app.name, app.is_playing)

pid = int(input("PID of the application to capture: "))
with rd.AppAudioCapture(pids=[pid]) as capture:  # 16 kHz mono, 20 ms
    frame = capture.read(timeout=1.0)
    if frame is not None:
        print(frame.frames, frame.sample_rate, frame.timestamp_ns)
```

`async for frame in rd.frames(capture)` gives the same frames to asyncio.

Use `bundle_ids` with the values from `list_audio_apps()`. You can also select current
processes directly with `pids=[...]`. The same identifiers work for exclusions and ducking.

- Linux uses the PulseAudio application ID, falling back to the process binary name.
  Each playback stream is [monitored individually](https://www.freedesktop.org/software/pulseaudio/doxygen/stream_8h.html).
  Streams without an identifiable PID and the virtual microphone feed are skipped.
- Windows uses executable names, such as `chrome.exe`, matched case-insensitively.
  [WASAPI process loopback](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/)
  requires Windows build 20348 or later. It captures descendants too. A parent whose tree
  contains this process or an excluded process is skipped to protect the exclusion.
- On macOS a bundle ID takes the app's helpers along: `com.google.Chrome` also captures
  `com.google.Chrome.helper`, where a Meet call plays.
- Processes that start playing after the capture began join it: start listening before
  joining the call.
- `AppAudioCapture(system=True)` includes other applications by default and applies
  `exclude_bundle_ids` and `exclude_pids`. The current process is always excluded.
- The app still plays through your speakers or headphones. Capturing playback opens no microphone.
- Linux and Windows refresh the playback list about every 150 ms. Very short sounds and
  the beginning of a new stream can be missed. System capture mixes the identifiable
  playback streams that pass the filters. It never falls back to an unfiltered device mix.
  Both backends request 48 kHz from the server and timestamp frames on a monotonic timeline,
  with silence for gaps. Timestamps estimate the time of the audio and can include device latency.

### Read the local microphone and the meeting separately

Open one capture per input. The Rust core attaches the origin and a host-clock timestamp
to each PCM frame. Both streams can carry audio at the same time. This API works without
RoomKit, speech recognition, or the virtual microphone driver.

```python
import roomkit_devices as rd

pid = int(input("PID of the call application: "))
with rd.AudioCapture.microphone() as mic, rd.AudioCapture(pids=[pid]) as meeting:
    # Each capture has its own queue. Poll either one or use rd.frames() in separate tasks.
    for capture in (mic, meeting):
        frame = capture.read(timeout=0.5)
        if frame is not None:
            print(frame.audio_source, frame.audio_direction, frame.timestamp_ns)
```

The two sources are `local_microphone` and `application_output`. Both are `inbound` to the
consumer. Use `microphone(device_uid=...)` to select an input from `rd.list_input_devices()`.
The app stream contains everything the selected app plays. For Meet in Chrome that includes
other audible Chrome tabs. A microphone also captures sound that reaches it from speakers.
macOS controls access to the microphone and to system audio separately.

To see both levels during a call, run `python examples/call_levels.py APP_ID` with the
identifier from `list_audio_apps()`, such as `us.zoom.xos` on macOS or `chrome.exe` on Windows.
The example displays levels and discards the audio.

### Permission

Linux and Windows report `"unknown"` for the macOS permission preflight. Device and
server errors surface when opening or reading the capture. On Windows allow microphone
access for desktop apps to use a local input.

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

Select the input named by `rd.virtual_microphone_name()` in Zoom, Meet or Teams.
It carries the audio the assistant writes to the virtual microphone. Leave the system's
default input and output set to your usual devices.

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
- `rd.virtual_microphone_installed()` checks for the virtual microphone and its feed.
  If the driver or cable is missing, `start()` raises `NotInstalledError`.
- `rd.list_virtual_microphone_apps()` lists other processes recording from the virtual
  microphone. For a web call, the recording process can be a browser helper.
- `rd.virtual_microphone_name()` returns the input name shown by the system or `None`
  when unavailable. Use it to hide the virtual input from your app's microphone picker.

### Your voice too: passthrough

A computer is one participant in a call. Picking RoomKit Microphone in the call replaces your
microphone, so relay it: `VirtualMicrophone(passthrough=True)` mixes the default input (or
`passthrough=<uid>`, from `rd.list_input_devices()`) with the assistant's voice.

- The relay keeps about 30 ms queued to compensate for clock drift. The two devices and
  the audio server add their own latency.
- `mic.passthrough_muted = True` silences you, not the assistant — a call's own mute button
  silences both.
- RoomKit Microphone can never relay itself (it refuses when it is the default input).
- RoomKit Microphone carries the sum of everything played into it: an app can keep a relay
  open (`VirtualMicrophone(passthrough=True)`, nothing written) so the call hears you between
  sessions, and open another `VirtualMicrophone` for the assistant's voice.
- If the assistant also plays on your speakers, your microphone hears it and the call gets it
  twice: wear headphones, or keep the assistant's voice off the speakers.

### Linux source

With the DEB installed, run `roomkit-devices microphone install` as the desktop
user. From a source checkout, use the script below. The helper loads a null sink named `roomkit_feed` and a
[remapped source](https://docs.pipewire.org/page_pulse_module_remap_source.html)
named `roomkit_microphone` in the current audio server. Re-run after a server restart.

```bash
scripts/microphone-linux.sh install
python examples/speak.py --tone 3
```

Choose **RoomKit Microphone** as the call input. The feed is visible as an output.
Keep other apps off that output since the call hears everything sent to it.
Run `roomkit-devices microphone uninstall` or `scripts/microphone-linux.sh uninstall` to remove both devices.

### Windows cable

For calls on Windows, install a dedicated virtual audio cable. The default names
match [VB-CABLE](https://vb-audio.com/Cable/). RoomKit plays to
`CABLE Input (VB-Audio Virtual Cable)` and the call records from
`CABLE Output (VB-Audio Virtual Cable)`. For another cable or renamed endpoints,
set both exact Windows friendly names before starting the app.

```powershell
$env:ROOMKIT_FEED_NAME = "RoomKit Microphone Feed"
$env:ROOMKIT_MICROPHONE_NAME = "RoomKit Microphone"
python examples/speak.py --tone 3
```

Replace both example names with the actual names of your cable. The feed
is the playback end and the microphone is the recording end. RoomKit checks
both endpoints and never falls back to the default speakers.

### Native Windows microphone

The [Windows 11 x64 WaveRT prototype](https://github.com/roomkit-live/roomkit-devices/blob/v0.6.0/windows/microphone/README.md)
is available as source code for testing. On a test PC, the driver passed a two-tone WASAPI
loopback test and Google Meet in Chrome showed the level of a synthesized
voice. The build produces an unsigned package. Microsoft signing and a
public installer are pending. The Windows camera MSI installs only the camera.

With the test driver installed, select **RoomKit Microphone
(RoomKit Audio)** in the call. RoomKit finds both devices by their adapter
name, even when Windows translates the playback name. The driver keeps both
devices out of the system defaults. Anything an app explicitly plays to the
RoomKit output reaches the microphone.

Setting either cable variable above takes priority over auto-detection.
An omitted name keeps its VB-CABLE default. With neither variable set,
RoomKit looks for the complete native pair first, then the VB-CABLE pair.

### Installing the driver

On Apple silicon, open the [macOS package](#install), choose **RoomKit Microphone**
and restart the Mac. To build from source instead, open Terminal in the extracted
source directory. You need Rust with Cargo and the Xcode Command Line Tools.

```bash
scripts/driver.sh install     # builds, then copies to /Library/Audio/Plug-Ins/HAL (admin)
scripts/driver.sh uninstall
```

Both restart the audio server (`coreaudiod`): every application's sound stops for a second.
The driver publishes two devices on one clock: the microphone, and a hidden output —
"RoomKit Microphone Feed" — that the library plays into and the microphone plays back. Hidden,
the feed stays out of every device list. The local build is signed for this Mac only.

## Join a call with RoomKit

`roomkit_devices.call.CallAudioBackend` is a RoomKit `VoiceBackend` for both voice modes (a
`VoiceChannel`, a realtime channel's transport). Install the `call` extra
to include `roomkit[local-audio]`.

```bash
python -m pip install '.[call]'  # from this checkout on any platform
```

```python
from roomkit_devices.call import CallAudioBackend

app_id = input("Application ID from list_audio_apps(): ")
backend = CallAudioBackend(app_bundle_ids=[app_id], output_sample_rate=24000)
```

In a VoiceChannel, bind each input to its own RoomKit participant to keep its origin
through transcription, including when both people speak at once.

```python
mic, call = await backend.connect_inputs(
    room_id, "local-user", voice.channel_id, application_participant_id="call-audio"
)
voice.bind_session(mic, room_id, binding)
voice.bind_session(call, room_id, binding)
await backend.start_listening(mic)
```

Inbound frames carry `audio_source` (`local_microphone` or `application_output`)
and `audio_direction="inbound"`. The application's session metadata includes the
captured bundle IDs. Its session is input-only. The microphone session's `audio_outputs`
lists the configured playback destinations, the virtual microphone and optionally the local
monitor. Replies play once. Both inputs share the device
lifecycle. The single-input `connect` and realtime `accept` paths deliver `mixed` audio.
With either transport, an application can also subscribe to the two inputs before that mix.
`backend.on_input_frame(callback)` receives `(session, frame)` on the event loop.
Read `frame.metadata["audio_source"]` on each frame, including during overlap.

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

## Lower the other applications during a session

`roomkit_devices.focus.SystemDucking` is RoomKit's `DuckingProvider` (RFC §12.13). Give it to
an `AudioFocus`: a local transport built with that focus lowers every other application while a
session lasts, and brings them back when it ends. Install the `focus` extra.

```bash
python -m pip install '.[focus]'  # from this checkout on any platform
```

```python
from roomkit.voice import AudioFocus, AudioFocusConfig
from roomkit.voice.backends import LocalAudioBackend
from roomkit_devices.focus import SystemDucking

focus = AudioFocus(SystemDucking(), AudioFocusConfig(level_db=-15.0, fade_ms=300))
backend = LocalAudioBackend(audio_focus=focus)
```

On Linux and Windows `OutputDucker` adjusts individual stream or session volumes.
Use the context manager or call `restore()` or `close()` on shutdown. RoomKit preserves
manual volume changes it observes. A force-killed process or an audio server disconnect
can leave volumes lowered. The reported output is the current default, while sessions
keep their original routing.

On macOS 14.2 or later `OutputDucker` needs the System Audio Recording permission.
Every other application is taken off the speakers by a muted process tap and
played again lower on the default output, followed when it changes. This process, the
assistant's voice, is never lowered; macOS releases the tap when the process ends, so nothing
stays lowered after a crash. Without the permission, `lower` raises `PermissionError` before
changing anything, and the session goes on at the others' own level (`focus.error` says why).
Leave the focus out of a session that joins a call: lowering the others would lower the call.

## Send RoomKit video to a virtual camera

RoomKit Camera publishes a 1280 × 720 stream at 30 fps without OBS. The native
sender accepts RGB24, BGR24, I420 and NV12 frames and preserves the aspect ratio.

1. Install `roomkit-devices[video]==0.6.0` and extract the
   [v0.6.0 source archive](https://github.com/roomkit-live/roomkit-devices/archive/refs/tags/v0.6.0.zip) for the examples.
2. Use the [system package](#install) or follow the source build instructions for
   [macOS](#macos-123-or-later), [Windows](#windows-11-x64) or [Linux](#linux).
3. [Start the example](#run-a-producer), then select **RoomKit Camera** in your video app.

### macOS 12.3 or later

With the PKG installed, open **RoomKit Devices** and follow step 3 below.
Building from source requires Xcode and an Apple Developer team with the System Extension capability.
The signed **RoomKit Devices.app** activates the Core Media I/O extension.
Use extension 0.2 or later for external frames. Version 0.1 only shows a test card.

To build and test without registering anything, run the following commands.

```bash
scripts/camera-macos.sh build
scripts/camera-macos.sh test
open target/camera/test-frame.png
```

1. Run `scripts/camera-macos.sh project` and select the same team in **Signing
   & Capabilities** for both `RoomKitDevices` and `RoomKitCamera`. Keep automatic
   signing enabled. Alternatively, set `ROOMKIT_TEAM_ID` in the shell.
2. Run `scripts/camera-macos.sh install`. It requests Xcode provisioning updates,
   verifies both signatures and copies the host into `/Applications`. If Xcode
   reports an unregistered Mac, `install --register-device` also registers the Mac
   with your team. It counts toward the [annual device limit](https://developer.apple.com/help/account/devices/devices-overview/).
   For an update, quit the existing host and replace it with the new app shown in Finder.
3. Open RoomKit Devices, click **Install** or **Update**, and allow the camera
   under **System Settings → General → Login Items & Extensions** when prompted.
   Keep the window open until it shows **Enabled**. You can then quit the app.
4. With no writer running, `scripts/camera-macos.sh verify` checks that the moving
   test card reaches AVFoundation. The verifier requests camera permission and
   opens only the RoomKit device by its stable ID. Use `status` for discovery alone.

The source publishes at 30 fps. It returns to the test pattern on disconnect or
after one second without new input. To remove the extension, run
`scripts/camera-macos.sh uninstall`, click **Remove** and wait for confirmation
before moving the app to the Trash. This leaves the audio driver alone.
See Apple's [camera extension guide](https://developer.apple.com/documentation/coremediaio/creating-a-camera-extension-with-core-media-i-o).

### Windows 11 x64

Close camera apps and run the [camera MSI](#install) as an administrator.
If you previously registered the camera with the script, uninstall that
copy first. To build from source instead, use Visual Studio C++ Build Tools
and a Windows 11 SDK.

```powershell
.\windows\build.cmd
# Then in an elevated 64-bit PowerShell
.\scripts\camera-windows.ps1 install
```

Installation copies the DLL under Program Files and registers its COM class.
Run the Python or Rust writer as your usual user. Windows publishes a
[session camera](https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nf-mfvirtualcamera-mfcreatevirtualcamera)
while the writer is open and may append a localized suffix to the name.
The source receives NV12 frames over a local pipe. It shows black while waiting
for frames. After closing readers and writers, remove an MSI installation via
**Settings → Apps → Installed apps**. For a manual installation, run
`./scripts/camera-windows.ps1 uninstall` as administrator.

### Linux

Install the [v4l2loopback](https://github.com/v4l2loopback/v4l2loopback) module
for the running kernel, then run `roomkit-devices camera install` with the DEB
installed or `scripts/camera-linux.sh install` from source. It uses
`sudo modprobe` to create **RoomKit Camera** until reboot. A writer needs
read/write access to its video node. With exclusive capabilities, open the
writer before the browser enumerates cameras. To unload the dedicated module,
close all users of the device and run `roomkit-devices camera uninstall` or
`scripts/camera-linux.sh uninstall`.

If the module is already in use, pass a dedicated loopback path such as
`device="/dev/video42"`. The default selects the node named **RoomKit Camera**.
The writer checks sysfs and the V4L2 driver before configuring NV12 output.

### Run a producer

Run the example from the source directory with the `video` extra installed.

```bash
python examples/virtual_camera.py --seconds 120
# Window-only preview using Tk
python examples/virtual_camera.py --preview --seconds 120
```

In a development checkout, use `uv run --extra video python examples/virtual_camera.py --seconds 120`.

The example sends a moving turquoise ball on a dark blue background, with a
progress bar along the bottom. It never opens a physical webcam. If your call
already uses **RoomKit Camera**, keep it selected. The script starts streaming
immediately and does not wait for input. On macOS the color bars and RoomKit
footer return when the script stops. A video app may mirror its own preview.

To check the camera in Chrome, start the producer, open the Google Meet
preview and select **RoomKit Camera**. The ball should trace a figure eight.
If the camera is missing, reload the page while the producer is running.
On Linux and Windows, a second app may fail to open the camera while the
first app is using it. Close the first preview or capture tool, leave the
producer running and retry in the second app.

```python
from collections.abc import Iterable
from roomkit.video import VideoFrame
from roomkit_devices import VirtualCamera


def send_frames(frames: Iterable[VideoFrame]) -> None:
    with VirtualCamera(width=1280, height=720, fps=30) as camera:
        for frame in frames:
            camera.send(frame)
            camera.sleep_until_next_frame()
```

For a single live RoomKit video source, keep the camera context open for the
duration of the session and register `backend.on_video_received(camera.on_video_received)`.
If the transport already has a receiver and supports taps, use
`backend.add_video_tap(camera.on_video_received)` instead. Filter multi-session
streams by session ID before passing frames to the camera. Live input supplies
its own timing. The `fps` parameter controls the synthetic producer's sleep.

The writer accepts tightly packed `raw_rgb24`, `raw_bgr24`, `raw_yuv420p` (I420)
or `raw_nv12` frames. YUV uses limited-range BT.601. Keep input dimensions even
and fixed. Decode compressed video upstream. Rust scales to fit 1280 × 720
with black margins. The writer permits one producer at a time. The Python
`frames_dropped` counter includes writes skipped on backpressure or when the
Windows frame server has no connected reader. `write` remains an alias for `send`.

```rust
use roomkit_devices::{PixelFormat, Result, VirtualCamera};

fn publish(frames: impl Iterator<Item = Vec<u8>>) -> Result<()> {
    let mut camera = VirtualCamera::open(1280, 720, PixelFormat::Rgb24, None)?;
    for rgb in frames {
        let _accepted = camera.send(&rgb)?;
    }
    Ok(())
}
```

The native path needs neither OBS nor pyvirtualcam. For existing third-party
devices, install the optional `video-legacy` extra and pass an explicit
pyvirtualcam backend such as `backend="obs"`.

## Development

```bash
uv sync                                      # builds the extension (maturin) into .venv
cargo test                                   # Rust tests
uv run pytest -q                             # Python tests
uv run ruff check . && uv run mypy python    # lint, types
cargo run --example levels -- us.zoom.xos    # live levels of an app (or a pid)
uv run python examples/record_app.py --help  # record an app to a WAV file
cargo run --example mic_loopback -- --virtual-only  # macOS, synthetic audio only
cargo run --example mic_loopback             # macOS also tests the real mic, Windows uses tones
uv run python examples/speak.py --tone 3     # play into RoomKit Microphone
uv run python examples/speak.py --passthrough --seconds 60   # + relay your microphone
```

`uv sync` rebuilds the extension when Rust, C or C++ source files change (`[tool.uv] cache-keys`).
Set `ROOMKIT_DEVICES_LIVE=1` for tests that play a tone via `afplay`, `paplay` or
`winsound`. On macOS CI, the three process tap lifecycle tests also need this
flag and prior audio capture permission. To exercise them on an authorized Mac
without playing a tone, run `ROOMKIT_DEVICES_LIVE=1 uv run pytest tests/test_api.py`.
Virtual microphone tests run when the cable or driver is installed.
Use `ROOMKIT_DEVICES_ISOLATED=1` only with a dedicated Linux test server. It enables
extra assertions about silence and changes test stream volumes.
Video tests use in-memory devices by default. After building the verifier on macOS
or Windows and installing the camera, set `ROOMKIT_CAMERA_LIVE=1` and run
`uv run --extra video pytest tests/test_camera_native.py -q` to check delivery
of red and blue frames through the OS. To check color and frame changes through
an idle Linux loopback camera, run
`ROOMKIT_DEVICES_TEST_CAMERA=/dev/video42 uv run pytest tests/test_video_live.py -q`
with that device's path. The test writes synthetic frames and reads them back.

## Layout

```
crates/roomkit-devices/      the Rust library (usable from Rust directly: luge-desktop)
  src/camera.rs              public camera API, pixel conversion and resizing
  src/capture.rs             public capture API, target selection
  src/microphone.rs          public virtual microphone API
  src/convert.rs             mixing, resampling (rubato), framing, timestamps
  src/queue.rs               bounded frame queue (drops the oldest)
  src/feed.rs, src/mix.rs    shared virtual microphone queue, renderer and relay
  src/macos/                 Core Audio process taps and driver I/O
  src/desktop/               Linux and Windows capture, feed and ducking workers
  src/linux/                 PulseAudio and PipeWire-Pulse streams
  src/windows/               WASAPI endpoints, sessions and process trees
crates/roomkit-audio-driver/ the macOS audio driver (AudioServerPlugIn, a cdylib) + Info.plist
crates/roomkit-devices-py/   PyO3 binding → roomkit_devices._native
python/roomkit_devices/      Python package, asyncio helper and stubs
  call.py                    the RoomKit call audio backend
  focus.py                   the RoomKit ducking provider
  video.py                   RoomKit VideoFrame and video backend adapter
macos/                       Swift camera extension, activation app and native tests
windows/                     Media Foundation source and native verifier
windows/microphone/          Windows WaveRT microphone prototype and WDK tests
scripts/camera-macos.sh      build, activate and check the native camera
scripts/camera-windows.ps1   register or remove the Windows camera component
scripts/camera-linux.sh      load and unload a dedicated loopback
scripts/driver.sh            build, install, uninstall the macOS driver
scripts/microphone-linux.sh  install and remove the Linux virtual microphone
```

## Known gaps

- The virtual microphone feed runs at 48 kHz mono. The OS converts to the endpoint format.
- The passthrough keeps the input device it opened with: switching the default input (AirPods
  connecting) is not followed yet, nor is a rate change of that device. A microphone
  delivering bursts longer than ~30 ms (some Bluetooth headsets) runs dry now and then
  (`passthrough_underflows`); the cushion could adapt to the bursts it sees.
- No playback timestamps yet: an AEC that wants the assistant's voice as its reference
  would need when each written sample reaches the microphone.
- The macOS audio driver is built for Apple silicon (arm64) only.
- The tap's format is read once: switching the output device to another rate during a
  capture is not followed yet (listen to `kAudioTapPropertyFormat`, rebuild the converter).
- Process names come from `proc_name`, which macOS refuses for other users' processes (some
  system daemons list with an empty name).

## License

MIT — see [LICENSE](LICENSE).
