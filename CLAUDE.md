# roomkit-devices

Rust core + PyO3 binding giving a desktop AI assistant its devices: hear an application,
speak through a virtual microphone and lower other applications. Core Audio, PulseAudio
(including PipeWire-Pulse) and WASAPI share the same API. VirtualCamera publishes raw RoomKit frames
through Core Media I/O, Media Foundation or V4L2.

## Commands

```bash
uv sync                                         # builds the extension into .venv (maturin)
cargo test                                      # Rust tests
cargo clippy --all-targets -- -D warnings       # Rust lint
cargo fmt --check                               # Rust format
uv run pytest -q                                # Python tests
ROOMKIT_DEVICES_LIVE=1 uv run pytest -q         # + real audio (needs the permission, plays a tone)
uv run ruff check . && uv run ruff format --check .
uv run mypy python tests examples               # strict
scripts/driver.sh build|install|uninstall       # the audio driver (install: admin, restarts coreaudiod)
scripts/camera-macos.sh build                  # unsigned app and camera extension
scripts/camera-macos.sh test                   # in-process test, no system changes
cargo run --example mic_loopback                # RoomKit Microphone end to end (driver installed)
```

## Layout

- `macos/` — the native RoomKit Camera extension, host app and tests. The extension
  reads a BGRA sink and publishes the test card when idle. Keep all UUIDs stable.
- `windows/` — Media Foundation COM source. Run `windows/build.cmd` for an in-process test.
- `src/camera.rs` in the Rust core scales to BGRA and calls the OS writer. Linux and Windows
  use `camera_nv12.h` for NV12 conversion. Use one writer per camera.
- `crates/roomkit-devices` — the library, usable from Rust (luge-desktop) without Python.
  `capture.rs` / `microphone.rs` public APIs · `convert.rs` mix → resample (rubato `Fft`,
  fixed output) → frames, timestamps, `flush` · `queue.rs` bounded queue, drops the oldest ·
  `feed.rs` / `mix.rs` shared virtual microphone writer, renderer and relay ·
  `desktop/` capture, virtual microphone and ducking workers for Linux and Windows ·
  `linux/` PulseAudio streams · `windows/` WASAPI sessions and process trees ·
  `macos/` Core Audio: `processes.rs`, `tap.rs`, `permission.rs`, `microphone.rs` (the feed
  player), `hal.rs` (property access, device by UID, host clock, run-time symbol lookup).
- `crates/roomkit-audio-driver` — the macOS AudioServerPlugIn (cdylib; `Info.plist` names the
  factory `RoomKitAudioDriver_Create`). `model.rs` the objects and every property answer (pure,
  tested) · `driver.rs` the COM vtable, IO, factory · `clock.rs` zero timestamps ·
  `loopback.rs` the ring from the feed to the microphone. Bundled by `scripts/driver.sh`.
- `crates/roomkit-devices-py` — PyO3 0.29 (`Python::detach` releases the GIL), abi3-py312,
  module `roomkit_devices._native`.
- `python/roomkit_devices` — re-exports, `aio.frames()`, `_native.pyi` (keep it in step with
  the binding), `call.py` — `CallAudioBackend`, the RoomKit backend. It imports roomkit, so
  `__init__` never imports it; tests run it against fake devices (`tests/test_call.py`).
- `python/roomkit_devices/video.py` — native `VirtualCamera` output and an explicit legacy backend.
  Keep optional imports lazy. `ROOMKIT_CAMERA_LIVE=1` enables macOS and Windows readback tests.
  `ROOMKIT_DEVICES_TEST_CAMERA` selects a dedicated Linux loopback node.

## Rules

- The real-time thread (Core Audio's IOProc) only copies into `rtrb` rings: no allocation,
  no lock, no logging, no system call (`host_time_now` is `mach_absolute_time`, fine).
  Conversion and retargeting happen on the worker thread.
- Teardown order in `tap.rs`'s `Running::drop` is load-bearing: stop + destroy the IOProc
  (nothing runs on freed state) → remove the listener → join the worker (it uses the tap) →
  destroy aggregate and tap → free the IOProc state.
- The tap's aggregate device has **no sub-device**: adding the output device would open its
  microphone too (a Bluetooth headset drops to its call profile). The IOProc still takes the
  tap's buffers from the end of the list, should one ever be added.
- Private APIs (`TCCAccessPreflight`, `responsibility_get_pid_responsible_for_pid`) are looked
  up at run time through `hal::lookup`: their absence degrades (`Permission::Unknown`, a process
  answering for itself), never fails to load.
- Timestamps are host-clock nanoseconds (`time.monotonic_ns()` in Python), so captures from
  different devices line up for AEC. Re-anchored on every IOProc call.
- The driver runs inside macOS's audio server. Nothing may unwind out of it (property calls go
  through `guard`), and the IO entry points (`get_zero_time_stamp`, `do_io_operation`…) take
  no lock and allocate nothing — `start_io`/`stop_io` may lock, they are not on the IO thread.
- The microphone and its feed share one clock (same anchor, same `ClockDomain`, `Raw` clock
  algorithm): `loopback.rs` indexes by frame time, so the feed writes frame `t` ahead of `t`
  and the microphone reads it after. Never give the devices separate clocks.
- The device UIDs live in the driver's `model.rs` **and** the library's `macos/microphone.rs`
  (the library does not link the driver): change both.
- The passthrough (`macos/passthrough.rs`): the real microphone's IOProc → ring → worker
  (convert to the feed's format) → ring → `MicMix`, called from the feed's IOProc after the
  voice. The two devices have different clocks: `MicMix` keeps `TARGET_MS` queued and skips or
  repeats one frame per callback when the smoothed fill strays. `Devices` drops the feed's
  IOProc before the relay (the feed's state owns the mix). Never relay RoomKit's own devices.
- `hal::IoProc` owns an IOProc and its state (stop → destroy → free); use it for new device
  callbacks rather than another hand-written teardown.
- `VirtualMicrophone::clear` drops only what was written before it (`discard_until`, counted
  in samples): a new utterance written right after a clear still plays. `write` takes the
  state lock only to push, never while waiting for room, so `clear` and `close` get through.

## Gotchas

- No permission = **silence, not an error**. The permission belongs to the *responsible* app:
  from a terminal, the terminal — which usually lacks `NSAudioCaptureUsageDescription`, so macOS
  never asks. Grant it by hand in System Settings, then restart the terminal. Either list
  grants a tap: "System Audio Recording Only" (`kTCCServiceAudioCapture`) or "Screen & System
  Audio Recording" (`kTCCServiceScreenCapture`) — the second leaves the audio service "not
  determined", so `permission.rs` reads both. Check a permission change with sound, not just
  the preflight.
- An app's audio often plays in another process: Chrome's helper, `com.apple.WebKit.GPU` for
  Safari and Tauri/WebKit apps. Selection matches a process's own bundle ID **or** its
  responsible app's (`ProcessRef::app_bundle_id`); keep both when touching `select()`.
- A process only appears in Core Audio's list once it opens audio: the process-list listener
  retargets the tap (`kAudioTapPropertyDescription`) as processes come and go.
- `uv sync` rebuilds the extension on `.rs` changes through `[tool.uv] cache-keys`.
- The feed is hidden (`kAudioDevicePropertyIsHidden`): no device list shows it, but
  `kAudioHardwarePropertyTranslateUIDToDevice` finds it (`hal::device_by_uid`).
- A driver change only takes effect once installed again (`scripts/driver.sh install`), which
  restarts coreaudiod. Before installing, the driver's own tests call its vtable in-process.
- Installing is a persistent system change: Claude Code's auto mode refuses to run
  `scripts/driver.sh install` itself — the user runs it (`! scripts/driver.sh install`).
