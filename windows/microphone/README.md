# Native Windows microphone prototype

The goal for 0.6.0 is to let RoomKit send audio into a Windows call without
a third-party cable. The adapter will expose a playback endpoint called
**RoomKit Microphone Feed** and a recording endpoint called **RoomKit Microphone**.
The existing WASAPI sender writes to the feed. A conferencing app records
from the microphone.

This directory contains the audio buffer and tests. It builds a static
library. It does not install an audio device. For current calls follow the
[Windows cable setup](../../README.md#windows-cable).

## Build on Windows x64

Use Visual Studio C++ Build Tools and a Windows 11 SDK. From the repository
root run the following commands in PowerShell.

```powershell
.\windows\microphone\Get-Wdk.ps1
.\windows\microphone\build.cmd
```

The helper verifies and unpacks Microsoft's Windows Driver Kit (WDK)
NuGet package in `target\wdk`. To use existing headers instead, skip the
download and set `WDK_ROOT` to the directory containing `Include` and
`WDK_VERSION` to the matching SDK version. The build runs synthetic tests,
then compiles the same code with MSVC's `/kernel` option and creates
`target\microphone\RoomKitAudioBridge.lib`. To run only the user-mode tests
use `build.cmd test`. Neither build touches the audio endpoints.

## Driver integration

- Allocate one aligned bridge in nonpaged memory per adapter. Reset it before
  use and on timeline changes, with both streams stopped. One render stream
  feeds one capture stream. Shared-mode clients mix in the audio engine.
- Use one monotonic epoch for both streams. Convert 100 ns ticks to absolute
  48 kHz frame positions with `frameAt`. Advance by the number of frames
  transferred. Split wrapping DMA buffers into two contiguous spans.
- The initial format is mono signed PCM16. Each capture frame consumes the
  render frame 480 samples earlier, a 10 ms offset. Missing, overwritten or
  already consumed slots produce silence. The transport has no locks, heap
  allocations or floating-point operations in the transfer path.

## Remaining work

1. Implement the PortCls adapter, WaveRT and topology miniports, endpoint
   descriptors, timer notifications and stream lifecycle. Microsoft's
   [SysVAD sample](https://learn.microsoft.com/en-us/samples/microsoft/windows-driver-samples/sysvad-virtual-audio-device-driver-sample/)
   describes this architecture.
2. Build the driver and INF, then test the pair on an isolated machine.
   Check for stale samples after close, restart and sleep. Verify audio in
   both WASAPI and a browser call, including cases with no active writer.
3. Complete [Windows driver signing](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs)
   and test install, upgrade and removal. Keep existing cable configurations
   working. The camera MSI currently contains only the camera.
