#pragma once
// Shared by the render and capture miniports. The adapter must allocate one
// aligned instance in nonpaged memory. There is one writer and one reader.
#ifdef _KERNEL_MODE
#include <ntddk.h>
#else
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#endif

namespace roomkit {

struct alignas(8) AudioBridge final {
    static constexpr ULONG Rate = 48000;
    static constexpr ULONG Delay = Rate / 100; // 10 ms between render and capture
    static constexpr ULONG Capacity = 4096;

    // Both streams use the same epoch. Convert absolute time once, then advance
    // each stream by the number of frames transferred, independent of timer jitter.
    static ULONGLONG frameAt(ULONGLONG ticks100ns) noexcept;

    // Call before first use and on a timeline change, with both streams stopped.
    void reset() noexcept;

    // The first frame is an absolute sample position. Buffers contain mono
    // signed PCM16. Split a wrapping WaveRT DMA buffer into contiguous spans.
    void render(ULONGLONG first, const SHORT *pcm, ULONG frames) noexcept;
    void capture(ULONGLONG first, SHORT *pcm, ULONG frames) noexcept;

private:
    // One atomic word per frame stores position + 1 and the 16 bits of PCM.
    // Zero marks an empty slot. A 48-bit position lasts over 180 years at 48 kHz.
    volatile LONG64 samples[Capacity];
};
static_assert(sizeof(AudioBridge) == AudioBridge::Capacity * sizeof(LONG64));

} // namespace roomkit
