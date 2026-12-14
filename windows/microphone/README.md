# Native Windows microphone prototype

This Windows 11 x64 PortCls driver targets two WaveRT endpoints for 0.6.0.
RoomKit sends audio to the **RoomKit Microphone Feed** playback device. A
call records from **RoomKit Microphone**. Both endpoints share one clock.

The build produces an **unsigned development package**. The stream engine
has passed synthetic tests and the package has passed WDK checks. Loading
the driver and recording from it in a call still require validation on an
isolated test system. Keep using the [Windows cable](../../README.md#windows-cable)
for current calls. The camera MSI does not install audio components.

## Build and validate

Use Visual Studio C++ Build Tools and a Windows 11 SDK. From the repository
root run the following commands in PowerShell.

```powershell
.\windows\microphone\Get-Wdk.ps1
.\windows\microphone\build.cmd
```

The helper verifies and unpacks Microsoft's Windows Driver Kit (WDK)
NuGet package in `target\wdk`. To use an existing WDK instead, skip the
download and set `WDK_ROOT` to its root and `WDK_VERSION` to the matching
SDK version. The build runs the stream tests, compiles the driver with
MSVC's `/kernel` option, checks the INF using InfVerif, validates the
driver APIs with ApiValidator and generates an unsigned catalog with
Inf2Cat. The output in `target\microphone\package` contains
`RoomKitAudio.sys`, `RoomKitAudio.inf` and `RoomKitAudio.cat`. Changing
the INF or driver requires regenerating the catalog.

Run `windows\microphone\build.cmd test` for just the user-mode tests.
Neither command registers a device or changes Windows security settings.

## Audio path

- `Driver.cpp` registers a WaveRT filter and a topology filter for each
  direction. The reference strings and terminal pin GUIDs correspond to
  the interfaces and names in `RoomKitAudio.inf`. The hardware ID is
  `ROOT\RoomKitAudio`. Each side exposes one host stream to the audio engine.
- `Stream.cpp` manages the PortCls page mappings, state transitions and
  notifications. One timer serves both endpoints while either is running.
  The timer and position queries advance both streams under the same lock.
  Buffer removal detaches the mapping under that lock before releasing pages.
- `WaveBuffers.cpp` advances the two cyclic buffers by absolute frame
  position. It handles different buffer sizes, packet boundaries and missed
  callbacks. A long stall clears stale samples in bounded time.
- `AudioBridge.cpp` transfers 48 kHz mono PCM16 with a 480-frame offset
  (10 ms). A missing, overwritten or already consumed sample yields silence.
  Both sides reset the delay line when a stream enters or leaves RUN.

## Next validation on an isolated Windows test machine

1. Use a development package signed for the test environment. Take a
   snapshot before creating the root device. Verify both endpoint names,
   data flow directions, format negotiation and unchanged default devices.
2. Build the standalone probe on the build host with
   `cargo build --locked --release -p roomkit-devices --example mic_loopback`.
   Copy `target\release\examples\mic_loopback.exe` to the test machine
   and run it in the desktop session with no other writers using the feed.
   It selects the RoomKit endpoints explicitly, writes 700 Hz and 1300 Hz
   through `VirtualMicrophone`, and measures the capture endpoint through
   WASAPI. Each pass checks initial silence, tone duration and silence
   after closing the writer. The second pass reopens both streams.
   Audio stays in memory. The probe refuses missing or ambiguous devices.
3. After a passing probe, check sleep and resume. Set `ROOMKIT_FEED_NAME`
   and `ROOMKIT_MICROPHONE_NAME` to the exact names printed by the probe
   in a shell on the test machine. Run `python examples/speak.py --tone 3`
   while monitoring **RoomKit Microphone** in the browser call.
4. Check upgrade and removal. Complete the
   [Microsoft driver signing process](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs)
   before distributing the driver. Keep explicit cable configurations working.
