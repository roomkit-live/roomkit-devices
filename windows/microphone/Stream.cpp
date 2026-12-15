#include "Adapter.h"

namespace roomkit {

bool Adapter::init() {
    KeInitializeSpinLock(&lock);
    timer = ExAllocateTimer(tick, this, EX_TIMER_HIGH_RESOLUTION);
    return timer != nullptr;
}

Adapter::~Adapter() {
    // The timer can still be running after cancellation. Drain it before
    // freeing the adapter, without holding the callback's spin lock.
    if (timer) ExDeleteTimer(timer, TRUE, TRUE, nullptr);
}

void Adapter::tick(PEX_TIMER, PVOID context) {
    auto *adapter = static_cast<Adapter *>(context);
    Guard guard(adapter->lock);
    adapter->advance();
}

void Adapter::advance() {
    ULONGLONG counter;
    const auto frame = AudioBridge::frameAt(KeQueryInterruptTimePrecise(&counter));
    const auto mask = buffers.advance(frame);
    for (unsigned i = 0; i < RTL_NUMBER_OF(events); ++i) {
        if (mask & (1u << i)) {
            for (auto *event : events[i])
                if (event) KeSetEvent(event, IO_NO_INCREMENT, FALSE);
        }
    }
}

void Adapter::updateTimer(bool wasActive) {
    if (wasActive == buffers.active()) return;
    constexpr LONGLONG millisecond = 10000;
    if (buffers.active()) ExSetTimer(timer, -millisecond, millisecond, nullptr);
    else ExCancelTimer(timer, nullptr);
}

bool validFormat(PKSDATAFORMAT format) {
    if (!format || format->FormatSize < sizeof(KSDATAFORMAT) + sizeof(WAVEFORMATEX) ||
        !IsEqualGUIDAligned(format->MajorFormat, KSDATAFORMAT_TYPE_AUDIO) ||
        !IsEqualGUIDAligned(format->SubFormat, KSDATAFORMAT_SUBTYPE_PCM) ||
        !IsEqualGUIDAligned(format->Specifier, KSDATAFORMAT_SPECIFIER_WAVEFORMATEX))
        return false;
    auto *pcm = reinterpret_cast<WAVEFORMATEX *>(format + 1);
    const auto available = format->FormatSize - sizeof(KSDATAFORMAT) - sizeof(WAVEFORMATEX);
    if (pcm->nSamplesPerSec != AudioBridge::Rate || pcm->nChannels != 1 ||
        pcm->wBitsPerSample != 16 || pcm->nBlockAlign != sizeof(SHORT) ||
        pcm->nAvgBytesPerSec != AudioBridge::Rate * sizeof(SHORT) || pcm->cbSize > available)
        return false;
    if (pcm->wFormatTag == WAVE_FORMAT_PCM) return true;
    if (pcm->wFormatTag != WAVE_FORMAT_EXTENSIBLE ||
        pcm->cbSize < sizeof(WAVEFORMATEXTENSIBLE) - sizeof(WAVEFORMATEX)) return false;
    auto *ext = reinterpret_cast<WAVEFORMATEXTENSIBLE *>(pcm);
    return ext->Samples.wValidBitsPerSample == 16 &&
           IsEqualGUIDAligned(ext->SubFormat, KSDATAFORMAT_SUBTYPE_PCM);
}

class Stream final : public Object<Stream, IMiniportWaveRTStreamNotification> {
    Adapter *adapter;
    Side side;
    // PortCls owns this stream and supplies the allocator for its lifetime.
    // A reference back to the port stream would keep both objects alive.
    PPORTWAVERTSTREAM port;
    PMDL mdl = nullptr;
    SHORT *data = nullptr;

    NTSTATUS allocate(ULONG count, ULONG bytes, PMDL *result, ULONG *size,
                      ULONG *offset, MEMORY_CACHING_TYPE *cache) {
        *result = nullptr;
        *size = *offset = 0;
        if (mdl) return STATUS_INVALID_DEVICE_STATE;
        if (!bytes || bytes > WaveBuffers::MaxFrames * sizeof(SHORT) ||
            bytes % sizeof(SHORT) || (count && bytes % (count * sizeof(SHORT))))
            return STATUS_INVALID_PARAMETER;

        PHYSICAL_ADDRESS high{};
        high.QuadPart = MAXLONGLONG;
        auto *pages = port->AllocatePagesForMdl(high, bytes);
        if (!pages) return STATUS_INSUFFICIENT_RESOURCES;
        if (MmGetMdlByteCount(pages) < bytes) {
            port->FreePagesFromMdl(pages);
            return STATUS_INSUFFICIENT_RESOURCES;
        }
        auto *mapped = static_cast<SHORT *>(port->MapAllocatedPages(pages, MmCached));
        if (!mapped) {
            port->FreePagesFromMdl(pages);
            return STATUS_INSUFFICIENT_RESOURCES;
        }
        bool bound;
        {
            Guard guard(adapter->lock);
            bound = adapter->buffers.bind(side, mapped, bytes / sizeof(SHORT), count);
        }
        if (!bound) {
            port->UnmapAllocatedPages(mapped, pages);
            port->FreePagesFromMdl(pages);
            return STATUS_DEVICE_BUSY;
        }
        *cache = MmCached;
        *size = bytes;
        *result = mdl = pages;
        data = mapped;
        return STATUS_SUCCESS;
    }

public:
    Stream(Adapter *shared, Side direction, PPORTWAVERTSTREAM owner)
        : adapter(shared), side(direction), port(owner) {
        adapter->AddRef();
    }
    ~Stream() {
        if (mdl) FreeAudioBuffer(mdl, 0);
        adapter->Release();
    }
    bool supports(REFIID id) const {
        return IsEqualGUIDAligned(id, IID_IMiniportWaveRTStream) ||
               IsEqualGUIDAligned(id, IID_IMiniportWaveRTStreamNotification);
    }
    STDMETHODIMP_(NTSTATUS) SetFormat(PKSDATAFORMAT format) override {
        return validFormat(format) ? STATUS_SUCCESS : STATUS_NO_MATCH;
    }
    STDMETHODIMP_(NTSTATUS) SetState(KSSTATE state) override {
        if (state < KSSTATE_STOP || state > KSSTATE_RUN) return STATUS_INVALID_PARAMETER;
        Guard guard(adapter->lock);
        auto &pair = adapter->buffers;
        if (state == KSSTATE_RUN && !pair.bound(side)) return STATUS_INVALID_DEVICE_STATE;
        adapter->advance();
        const auto active = pair.active();
        pair.run(side, state == KSSTATE_RUN, state == KSSTATE_STOP);
        adapter->updateTimer(active);
        return STATUS_SUCCESS;
    }
    STDMETHODIMP_(NTSTATUS) GetPosition(PKSAUDIO_POSITION position) override {
        Guard guard(adapter->lock);
        adapter->advance();
        const auto bytes = adapter->buffers.position(side);
        position->PlayOffset = position->WriteOffset = bytes;
        return STATUS_SUCCESS;
    }
    STDMETHODIMP_(NTSTATUS) AllocateAudioBuffer(ULONG bytes, PMDL *result, ULONG *size,
                                                ULONG *offset, MEMORY_CACHING_TYPE *cache) override {
        return allocate(0, bytes, result, size, offset, cache);
    }
    STDMETHODIMP_(NTSTATUS) AllocateBufferWithNotification(ULONG count, ULONG bytes, PMDL *result,
            ULONG *size, ULONG *offset, MEMORY_CACHING_TYPE *cache) override {
        if (count != 1 && count != 2) return STATUS_INVALID_PARAMETER;
        return allocate(count, bytes, result, size, offset, cache);
    }
    STDMETHODIMP_(void) FreeAudioBuffer(PMDL pages, ULONG) override {
        if (!mdl || pages != mdl) return;
        {
            Guard guard(adapter->lock);
            const bool active = adapter->buffers.active();
            adapter->buffers.unbind(side);
            adapter->updateTimer(active);
            for (auto &event : adapter->events[side]) event = nullptr;
        }
        port->UnmapAllocatedPages(data, mdl);
        port->FreePagesFromMdl(mdl);
        data = nullptr;
        mdl = nullptr;
    }
    STDMETHODIMP_(void) FreeBufferWithNotification(PMDL pages, ULONG bytes) override {
        FreeAudioBuffer(pages, bytes);
    }
    STDMETHODIMP_(NTSTATUS) RegisterNotificationEvent(PKEVENT event) override {
        Guard guard(adapter->lock);
        if (!event || !adapter->buffers.bound(side)) return STATUS_INVALID_PARAMETER;
        for (auto *existing : adapter->events[side])
            if (existing == event) return STATUS_INVALID_PARAMETER;
        for (auto &slot : adapter->events[side]) {
            if (!slot) {
                slot = event;
                return STATUS_SUCCESS;
            }
        }
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    STDMETHODIMP_(NTSTATUS) UnregisterNotificationEvent(PKEVENT event) override {
        Guard guard(adapter->lock);
        for (auto &slot : adapter->events[side]) {
            if (slot == event) {
                slot = nullptr;
                return STATUS_SUCCESS;
            }
        }
        return STATUS_NOT_FOUND;
    }
    STDMETHODIMP_(void) GetHWLatency(KSRTAUDIO_HWLATENCY *latency) override {
        // Both DMA buffers are directly accessible. The 10 ms offset is
        // between the two endpoints, not a hardware FIFO on the capture pin.
        *latency = {};
    }
    STDMETHODIMP_(NTSTATUS) GetPositionRegister(KSRTAUDIO_HWREGISTER *) override {
        return STATUS_NOT_SUPPORTED;
    }
    STDMETHODIMP_(NTSTATUS) GetClockRegister(KSRTAUDIO_HWREGISTER *) override {
        return STATUS_NOT_SUPPORTED;
    }
};

NTSTATUS createStream(Adapter *adapter, Side side, PPORTWAVERTSTREAM port,
                      PMINIPORTWAVERTSTREAM *result) {
    *result = new Stream(adapter, side, port);
    return *result ? STATUS_SUCCESS : STATUS_INSUFFICIENT_RESOURCES;
}

} // namespace roomkit
