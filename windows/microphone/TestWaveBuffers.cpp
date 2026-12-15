#include "WaveBuffers.h"
#include <array>
#include <cassert>
#include <cstdio>

using roomkit::WaveBuffers;

// Advance the real stream engine across repeated call boundaries. No Windows
// audio devices, wall-clock sleeps or test signing are needed.
static void testRepeatedCalls() {
    constexpr auto feed = WaveBuffers::Feed;
    constexpr auto mic = WaveBuffers::Microphone;
    constexpr ULONG packet = roomkit::AudioBridge::Delay;
    std::array<SHORT, packet * 2> input{};
    std::array<SHORT, packet * 3> output{};
    WaveBuffers pair;
    ULONGLONG clock = (1ULL << 32) - 101;
    pair.advance(clock);
    for (unsigned call = 1; call <= 256; ++call) {
        input.fill(-1);
        output.fill(-1);
        assert(pair.bind(feed, input.data(), packet * 2, 2));
        assert(pair.bind(mic, output.data(), packet * 3, 1));
        pair.run(mic, true, false);
        pair.run(feed, true, false);
        for (ULONG block = 0; block < 32; ++block) {
            auto *src = input.data() + block % 2 * packet;
            auto *dst = output.data() + block % 3 * packet;
            for (ULONG i = 0; i < packet; ++i) {
                assert(src[i] == 0);
                src[i] = static_cast<SHORT>(call + block);
            }
            // Vary callback timing inside each 10 ms packet.
            assert(pair.advance(clock + (call * 17 + block * 13) % packet) == 0);
            clock += packet;
            assert(pair.advance(clock) == (block % 3 == 2 ? 3u : 1u));
            const auto expected = block == 0 || block == 16 ? 0 : static_cast<SHORT>(call + block - 1);
            for (ULONG i = 0; i < packet; ++i) assert(dst[i] == expected);
            if (block == 15) {
                input.fill(1234);
                // Simulate a long scheduling gap with both streams active.
                // Resume at a non-zero ring position without stale samples.
                clock += 6ULL * packet * 1000000;
                assert(pair.advance(clock) == 3);
                for (auto sample : input) assert(sample == 0);
                for (auto sample : output) assert(sample == 0);
            }
        }
        const auto first = call % 2 ? mic : feed;
        pair.unbind(first);
        clock += packet;
        pair.advance(clock);
        pair.unbind(first == mic ? feed : mic);
        assert(!pair.active());
        clock += packet;
        assert(pair.advance(clock) == 0);
    }
    std::puts("WaveBuffers OK: 256 calls, clock gaps and both teardown orders");
}

void testWaveBuffers() {
    testRepeatedCalls();
    constexpr auto feed = WaveBuffers::Feed;
    constexpr auto mic = WaveBuffers::Microphone;
    constexpr auto delay = roomkit::AudioBridge::Delay;
    std::array<SHORT, 960> input{};
    std::array<SHORT, 1440> output{};
    WaveBuffers pair;
    assert(!pair.bind(feed, nullptr, 960, 2));
    assert(!pair.bind(feed, input.data(), 0, 0));
    assert(!pair.bind(feed, input.data(), 959, 2));
    assert(!pair.bind(feed, input.data(), 960, 3));
    assert(!pair.bind(feed, input.data(), WaveBuffers::MaxFrames + 1, 1));
    assert(pair.bind(feed, input.data(), 960, 2));
    assert(!pair.bind(feed, input.data(), 960, 1));
    assert(pair.bind(mic, output.data(), 1440, 1));
    constexpr ULONGLONG epoch = 123456789;
    pair.advance(epoch);
    pair.run(feed, true, false);
    pair.run(mic, true, false);
    // Different buffer lengths, delayed wakeups and a precise wrap every third packet.
    for (ULONG block = 0; block < 1000; ++block) {
        const auto first = block * delay;
        for (ULONG i = 0; i < delay; ++i)
            input[(first + i) % input.size()] = static_cast<SHORT>(first + i + 1);
        assert(pair.advance(epoch + first + 37) == 0);
        assert(pair.advance(epoch + first + delay) == (block % 3 == 2 ? 3u : 1u));
        assert(pair.advance(epoch + first + delay) == 0);
        for (ULONG i = 0; i < delay; ++i) {
            assert(input[(first + i) % input.size()] == 0);
            const auto expected = block ? static_cast<SHORT>(first - delay + i + 1) : 0;
            assert(output[(first + i) % output.size()] == expected);
        }
        assert(pair.position(feed) == (first + delay) % input.size() * 2);
        assert(pair.position(mic) == (first + delay) % output.size() * 2);
    }
    const auto now = epoch + 1000 * delay;
    pair.run(feed, false, false);
    pair.advance(now + delay);
    assert(pair.position(feed) == 0);
    for (ULONG i = 0; i < delay; ++i) assert(output[delay + i] == 0);
    pair.run(feed, true, false);
    input.fill(123);
    pair.advance(now + 2 * delay);
    pair.run(mic, false, true);
    pair.run(mic, true, false);
    pair.advance(now + 3 * delay);
    for (auto sample : output) assert(sample == 0);
    input.fill(321);
    assert(pair.advance(now + 3 * delay + 480000000ULL) == 3);
    for (auto sample : input) assert(sample == 0);
    for (auto sample : output) assert(sample == 0);
    pair.unbind(feed);
    pair.unbind(mic);
    assert(!pair.active() && !pair.bound(feed) && !pair.bound(mic));
    assert(pair.bind(mic, output.data(), 1440, 0));
    pair.run(mic, true, false);
    assert(pair.advance(now + 3 * delay + 480001440ULL) == 0);
    for (auto sample : output) assert(sample == 0);
    std::puts("WaveBuffers OK: duplex, notifications, wrap, pause, reopen, sleep and silence");
}
