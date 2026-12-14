#include "AudioBridge.h"

namespace roomkit {

ULONGLONG AudioBridge::frameAt(ULONGLONG ticks100ns) noexcept {
    // The ratio 48000 / 10000000 reduces to 3 / 625. Split before multiplying.
    return ticks100ns / 625 * 3 + (ticks100ns % 625) * 3 / 625;
}

void AudioBridge::reset() noexcept {
    for (auto &sample : samples) sample = 0;
}

void AudioBridge::render(ULONGLONG first, const SHORT *pcm, ULONG frames) noexcept {
    for (ULONG i = 0; i < frames; ++i) {
        const auto t = first + i;
        const auto word = ((t + 1) << 16) | static_cast<USHORT>(pcm[i]);
        InterlockedExchange64(&samples[t % Capacity], static_cast<LONG64>(word));
    }
}

void AudioBridge::capture(ULONGLONG first, SHORT *pcm, ULONG frames) noexcept {
    for (ULONG i = 0; i < frames; ++i) {
        pcm[i] = 0;
        if (first + i < Delay) continue;
        const auto t = first + i - Delay;
        auto slot = &samples[t % Capacity];
        const auto word = InterlockedCompareExchange64(slot, 0, 0);
        if ((static_cast<ULONGLONG>(word) >> 16) != t + 1) continue;
        // A writer that lapped us since the load owns the next generation.
        // Never clear its sample or present the previous generation as audio.
        if (InterlockedCompareExchange64(slot, 0, word) == word) {
            pcm[i] = static_cast<SHORT>(word & 0xffff);
        }
    }
}

} // namespace roomkit
