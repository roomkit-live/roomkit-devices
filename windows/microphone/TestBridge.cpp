#include "AudioBridge.h"
#include <array>
#include <cassert>
#include <cstdio>

using roomkit::AudioBridge;

void testWaveBuffers();
int main() {
    testWaveBuffers();
    AudioBridge bridge;
    bridge.reset();
    constexpr ULONG lag = AudioBridge::Delay;
    assert(AudioBridge::frameAt(100000) == lag);
    assert(AudioBridge::frameAt(10000000) == AudioBridge::Rate);
    assert(AudioBridge::frameAt(86400ULL * 10000000) == 86400ULL * AudioBridge::Rate);

    SHORT sample = -1;
    bridge.capture(0, &sample, 1);
    assert(sample == 0);
    bridge.capture(lag, &sample, 1);
    assert(sample == 0);

    // Cross the ring boundary, then consume the data in different block sizes.
    constexpr ULONGLONG start = AudioBridge::Capacity - 2;
    const std::array<SHORT, 6> src = {-32768, -1, 0, 1, 32767, -42};
    std::array<SHORT, 6> out{};
    bridge.render(start, src.data(), 4);
    bridge.render(start + 4, src.data() + 4, 2);
    bridge.capture(start + lag, out.data(), 3);
    bridge.capture(start + lag + 3, out.data() + 3, 3);
    assert(src == out);
    bridge.capture(start + lag, out.data(), 6);
    for (auto value : out) assert(value == 0);

    // Missing and overwritten positions yield silence without eating newer data.
    bridge.render(0, src.data(), 1);
    bridge.render(AudioBridge::Capacity, src.data() + 4, 1);
    bridge.capture(lag, &sample, 1);
    assert(sample == 0);
    bridge.capture(lag + AudioBridge::Capacity, &sample, 1);
    assert(sample == 32767);
    bridge.render(0, src.data(), 6);
    bridge.reset();
    bridge.capture(lag, out.data(), 6);
    for (auto value : out) assert(value == 0);

    // Ten seconds of 10 ms packets, including a producer pause every second.
    for (ULONG block = 0; block <= 1000; ++block) {
        const ULONGLONG first = static_cast<ULONGLONG>(block) * lag;
        std::array<SHORT, lag> packet{};
        if (block % 100 != 0) {
            packet.fill(static_cast<SHORT>(block));
            bridge.render(first, packet.data(), lag);
        }
        bridge.capture(first, packet.data(), lag);
        const SHORT expected = (block == 0 || (block - 1) % 100 == 0)
                                   ? 0 : static_cast<SHORT>(block - 1);
        for (auto value : packet) assert(value == expected);
    }
    std::puts("AudioBridge OK: 48 kHz mono PCM16, timing, gaps, wrap, overrun and reset");
}
