#include "WaveBuffers.h"
#include <array>
#include <cassert>
#include <cstdio>

using roomkit::WaveBuffers;

void testWaveBuffers() {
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
