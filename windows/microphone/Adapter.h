#pragma once
#include "WaveBuffers.h"
#include <portcls.h>

namespace roomkit {

using Side = WaveBuffers::Side;
constexpr ULONG PoolTag = 'ciMR';

// PortCls holds references to the miniports. Each stream holds a reference
// to the shared adapter independently of the filter that created it.
template<class Derived, class Interface>
class Object : public Interface {
    LONG references = 1;
public:
    static void *operator new(size_t size) noexcept {
        return ExAllocatePool2(POOL_FLAG_NON_PAGED, size, PoolTag);
    }
    static void operator delete(void *memory) noexcept {
        if (memory) ExFreePoolWithTag(memory, PoolTag);
    }
    STDMETHODIMP_(ULONG) AddRef() override { return InterlockedIncrement(&references); }
    STDMETHODIMP_(ULONG) Release() override {
        const auto count = InterlockedDecrement(&references);
        if (!count) delete static_cast<Derived *>(this);
        return count;
    }
    STDMETHODIMP_(NTSTATUS) QueryInterface(REFIID id, void **out) override {
        *out = nullptr;
        if (!IsEqualGUIDAligned(id, IID_IUnknown) && !static_cast<Derived *>(this)->supports(id))
            return STATUS_NOINTERFACE;
        *out = static_cast<Interface *>(this);
        AddRef();
        return STATUS_SUCCESS;
    }
};

class Guard final {
    KSPIN_LOCK &lock;
    KIRQL irql;
public:
    explicit Guard(KSPIN_LOCK &value) : lock(value) { KeAcquireSpinLock(&lock, &irql); }
    ~Guard() { KeReleaseSpinLock(&lock, irql); }
    Guard(const Guard &) = delete;
    Guard &operator=(const Guard &) = delete;
};

class Adapter final : public Object<Adapter, IUnknown> {
    PEX_TIMER timer = nullptr;
    static void tick(PEX_TIMER, PVOID context);
public:
    KSPIN_LOCK lock{};
    WaveBuffers buffers;
    PKEVENT events[2][2]{};
    bool supports(REFIID) const { return false; }
    bool init();
    ~Adapter();
    // Caller holds lock for the entire transfer and event delivery.
    void advance();
    void updateTimer(bool wasActive);
};

bool validFormat(PKSDATAFORMAT format);
NTSTATUS createStream(Adapter *adapter, Side side, PPORTWAVERTSTREAM port,
                      PMINIPORTWAVERTSTREAM *result);

} // namespace roomkit
