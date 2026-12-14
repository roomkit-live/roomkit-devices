#pragma once
#include "AudioBridge.h"

namespace roomkit {

// Serialized by the adapter. Both endpoints advance from the same timestamp,
// even when only one client polls its position.
class WaveBuffers final {
public:
    enum Side : unsigned { Feed, Microphone };
    static constexpr ULONG MaxFrames = AudioBridge::Rate / 10;

    bool bind(Side side, SHORT *buffer, ULONG frames, ULONG notifications) noexcept;
    void unbind(Side side) noexcept;
    void run(Side side, bool active, bool rewind) noexcept;
    bool active() const noexcept { return ends[Feed].running || ends[Microphone].running; }
    bool bound(Side side) const noexcept { return ends[side].data != nullptr; }
    ULONG position(Side side) const noexcept { return ends[side].offset * sizeof(SHORT); }

    // Returns one bit per endpoint that crossed a notification boundary.
    ULONG advance(ULONGLONG frame) noexcept;

private:
    struct Endpoint {
        SHORT *data;
        ULONG frames;
        ULONG period;
        ULONG offset;
        bool running;
    };
    Endpoint ends[2]{};
    ULONGLONG last = 0;
    AudioBridge bridge;
};

} // namespace roomkit
