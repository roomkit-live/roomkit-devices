#include "WaveBuffers.h"

namespace roomkit {

bool WaveBuffers::bind(Side side, SHORT *buffer, ULONG frames, ULONG notifications) noexcept {
    if (bound(side) || !buffer || !frames || frames > MaxFrames || notifications > 2 ||
        (notifications && frames % notifications)) return false;
    for (ULONG i = 0; i < frames; ++i) buffer[i] = 0;
    ends[side] = {buffer, frames, notifications ? frames / notifications : 0, 0, false};
    return true;
}

void WaveBuffers::unbind(Side side) noexcept {
    run(side, false, true);
    ends[side] = {};
}

void WaveBuffers::run(Side side, bool activeNow, bool rewind) noexcept {
    auto &end = ends[side];
    if (!end.data) return;
    if (activeNow != end.running) {
        // Do not carry a previous client's delayed samples into a new call.
        bridge.reset();
        end.running = activeNow;
    }
    if (rewind) {
        end.offset = 0;
        for (ULONG i = 0; i < end.frames; ++i) end.data[i] = 0;
    }
}

ULONG WaveBuffers::advance(ULONGLONG frame) noexcept {
    if (frame <= last) return 0;
    auto cursor = last;
    last = frame;
    if (!active()) return 0;
    ULONG signal = 0;
    bool missed = false;
    for (unsigned i = Feed; i <= Microphone; ++i) {
        const auto &end = ends[i];
        if (!end.running) continue;
        const auto elapsed = frame - cursor;
        if (end.period && elapsed >= end.period - end.offset % end.period) signal |= 1u << i;
        if (elapsed > end.frames) missed = true;
    }

    if (missed) {
        // A delayed callback or sleep can cost many revolutions. Drop stale
        // data and catch up in bounded time, without replaying an old buffer.
        bridge.reset();
        for (auto &end : ends) {
            if (!end.running) continue;
            for (ULONG i = 0; i < end.frames; ++i) end.data[i] = 0;
            end.offset = static_cast<ULONG>((end.offset + (frame - cursor)) % end.frames);
        }
        return signal;
    }

    auto &feed = ends[Feed];
    auto &mic = ends[Microphone];
    while (cursor < frame) {
        auto count = static_cast<ULONG>(frame - cursor);
        if (count > AudioBridge::Delay) count = AudioBridge::Delay;
        if (feed.running && count > feed.frames - feed.offset) count = feed.frames - feed.offset;
        if (mic.running && count > mic.frames - mic.offset) count = mic.frames - mic.offset;
        if (feed.running) {
            auto *src = feed.data + feed.offset;
            if (mic.running) bridge.render(cursor, src, count);
            for (ULONG i = 0; i < count; ++i) src[i] = 0;
            feed.offset = (feed.offset + count) % feed.frames;
        }
        if (mic.running) {
            bridge.capture(cursor, mic.data + mic.offset, count);
            mic.offset = (mic.offset + count) % mic.frames;
        }
        cursor += count;
    }
    return signal;
}

} // namespace roomkit
