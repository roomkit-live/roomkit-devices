#define INITGUID
#include "Adapter.h"

namespace roomkit {

// Device-specific pin names. Their localized values are in the INF.
static const GUID FeedName =
    {0x3d872479, 0x598e, 0x4857, {0xa9,0x71,0x4a,0x8d,0xaf,0x0d,0x16,0x33}};
static const GUID MicName =
    {0x8a96f025, 0xdc8e, 0x4f76, {0x9e,0x4d,0x17,0x17,0x5d,0x12,0xfb,0xe4}};

struct Filter {
    KSDATARANGE_AUDIO pcm{};
    KSDATARANGE analog{};
    PKSDATARANGE ranges[2]{};
    PCPIN_DESCRIPTOR pins[2]{};
    PCNODE_DESCRIPTOR converter{};
    PCCONNECTION_DESCRIPTOR connections[2]{};
    PCFILTER_DESCRIPTOR descriptor{};

    Filter(Side side, bool wave) {
        const bool capture = side == WaveBuffers::Microphone;
        analog.FormatSize = sizeof(analog);
        analog.MajorFormat = KSDATAFORMAT_TYPE_AUDIO;
        analog.SubFormat = KSDATAFORMAT_SUBTYPE_ANALOG;
        analog.Specifier = KSDATAFORMAT_SPECIFIER_NONE;
        pcm.DataRange.FormatSize = sizeof(pcm);
        pcm.DataRange.MajorFormat = KSDATAFORMAT_TYPE_AUDIO;
        pcm.DataRange.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;
        pcm.DataRange.Specifier = KSDATAFORMAT_SPECIFIER_WAVEFORMATEX;
        pcm.MaximumChannels = 1;
        pcm.MinimumBitsPerSample = pcm.MaximumBitsPerSample = 16;
        pcm.MinimumSampleFrequency = pcm.MaximumSampleFrequency = AudioBridge::Rate;

        // Every filter is wired input 0 -> output 1. The external pins
        // are the two ends of each wave/topology chain.
        for (ULONG i = 0; i < 2; ++i) {
            auto &pin = pins[i].KsPinDescriptor;
            const bool host = wave && i == (capture ? 1u : 0u);
            const bool terminal = !wave && i == (capture ? 0u : 1u);
            if (host) pins[i].MaxGlobalInstanceCount = pins[i].MaxFilterInstanceCount = 1;
            ranges[i] = host ? &pcm.DataRange : &analog;
            pin.DataRangesCount = 1;
            pin.DataRanges = &ranges[i];
            pin.DataFlow = i == 0 ? KSPIN_DATAFLOW_IN : KSPIN_DATAFLOW_OUT;
            pin.Communication = host ? KSPIN_COMMUNICATION_SINK : KSPIN_COMMUNICATION_NONE;
            pin.Category = &KSCATEGORY_AUDIO;
            if (terminal) {
                pin.Category = capture ? &KSNODETYPE_MICROPHONE : &KSNODETYPE_SPEAKER;
                pin.Name = capture ? &MicName : &FeedName;
            }
        }
        descriptor.PinSize = sizeof(PCPIN_DESCRIPTOR);
        descriptor.PinCount = RTL_NUMBER_OF(pins);
        descriptor.Pins = pins;
        descriptor.NodeSize = sizeof(PCNODE_DESCRIPTOR);
        descriptor.Connections = connections;
        if (wave) {
            converter.Type = capture ? &KSNODETYPE_ADC : &KSNODETYPE_DAC;
            descriptor.NodeCount = 1;
            descriptor.Nodes = &converter;
            connections[0] = {PCFILTER_NODE, 0, 0, 1};
            connections[1] = {0, 0, PCFILTER_NODE, 1};
            descriptor.ConnectionCount = 2;
        } else {
            connections[0] = {PCFILTER_NODE, 0, PCFILTER_NODE, 1};
            descriptor.ConnectionCount = 1;
        }
    }
};

template<class Derived, class Interface>
class Miniport : public Object<Derived, Interface> {
    Filter filter;
protected:
    Adapter *adapter;
    const Side side;
    Miniport(Adapter *shared, Side direction, bool wave)
        : filter(direction, wave), adapter(shared), side(direction) {
        adapter->AddRef();
    }
    ~Miniport() { adapter->Release(); }
public:
    STDMETHODIMP_(NTSTATUS) GetDescription(PPCFILTER_DESCRIPTOR *out) override {
        *out = &filter.descriptor;
        return STATUS_SUCCESS;
    }
    STDMETHODIMP_(NTSTATUS) DataRangeIntersection(ULONG, PKSDATARANGE, PKSDATARANGE,
                                                 ULONG, PVOID, PULONG) override {
        // Ask PortCls to intersect the fixed PCM range with the client format.
        return STATUS_NOT_IMPLEMENTED;
    }
};

class Topology final : public Miniport<Topology, IMiniportTopology> {
public:
    Topology(Adapter *shared, Side direction) : Miniport(shared, direction, false) {}
    bool supports(REFIID id) const {
        return IsEqualGUIDAligned(id, IID_IMiniport) || IsEqualGUIDAligned(id, IID_IMiniportTopology);
    }
    STDMETHODIMP_(NTSTATUS) Init(PUNKNOWN, PRESOURCELIST, PPORTTOPOLOGY) override {
        return STATUS_SUCCESS;
    }
};

class Wave final : public Miniport<Wave, IMiniportWaveRT> {
public:
    Wave(Adapter *shared, Side direction) : Miniport(shared, direction, true) {}
    bool supports(REFIID id) const {
        return IsEqualGUIDAligned(id, IID_IMiniport) || IsEqualGUIDAligned(id, IID_IMiniportWaveRT);
    }
    STDMETHODIMP_(NTSTATUS) Init(PUNKNOWN, PRESOURCELIST, PPORTWAVERT) override {
        return STATUS_SUCCESS;
    }
    STDMETHODIMP_(NTSTATUS) NewStream(PMINIPORTWAVERTSTREAM *out, PPORTWAVERTSTREAM port,
            ULONG pin, BOOLEAN capture, PKSDATAFORMAT format) override {
        *out = nullptr;
        if ((capture != FALSE) != (side == WaveBuffers::Microphone) ||
            pin != (capture ? 1u : 0u) || !port) return STATUS_INVALID_PARAMETER;
        if (!validFormat(format)) return STATUS_NO_MATCH;
        return createStream(adapter, side, port, out);
    }
    STDMETHODIMP_(NTSTATUS) GetDeviceDescription(PDEVICE_DESCRIPTION desc) override {
        *desc = {};
        desc->Version = DEVICE_DESCRIPTION_VERSION;
        desc->Master = TRUE;
        desc->ScatterGather = TRUE;
        desc->Dma32BitAddresses = TRUE;
        desc->InterfaceType = Internal;
        desc->MaximumLength = WaveBuffers::MaxFrames * sizeof(SHORT);
        return STATUS_SUCCESS;
    }
};

struct Startup {
    PDEVICE_OBJECT device;
    PIRP irp;
    PRESOURCELIST resources;
    Adapter *adapter;

    template<class Mini>
    NTSTATUS registerPort(Side direction, PWSTR name, REFCLSID cls, PPORT *out) {
        auto status = PcNewPort(out, cls);
        if (!NT_SUCCESS(status)) return status;
        auto *miniport = new Mini(adapter, direction);
        if (!miniport) return STATUS_INSUFFICIENT_RESOURCES;
        status = (*out)->Init(device, irp, miniport, adapter, resources);
        miniport->Release();
        if (NT_SUCCESS(status)) status = PcRegisterSubdevice(device, name, *out);
        return status;
    }

    NTSTATUS connect(Side direction, PWSTR waveName, PWSTR topologyName) {
        PPORT wave = nullptr;
        PPORT topology = nullptr;
        auto status = registerPort<Topology>(direction, topologyName, CLSID_PortTopology, &topology);
        if (NT_SUCCESS(status))
            status = registerPort<Wave>(direction, waveName, CLSID_PortWaveRT, &wave);
        if (NT_SUCCESS(status)) {
            status = direction == WaveBuffers::Feed
                ? PcRegisterPhysicalConnection(device, wave, 1, topology, 0)
                : PcRegisterPhysicalConnection(device, topology, 1, wave, 0);
        }
        if (wave) wave->Release();
        if (topology) topology->Release();
        return status;
    }
};

static NTSTATUS start(PDEVICE_OBJECT device, PIRP irp, PRESOURCELIST resources) {
    auto *adapter = new Adapter;
    if (!adapter) return STATUS_INSUFFICIENT_RESOURCES;
    Startup ports{device, irp, resources, adapter};
    NTSTATUS status = STATUS_INSUFFICIENT_RESOURCES;
    if (adapter->init()) {
        static WCHAR feed[] = L"WaveFeed", feedTopology[] = L"TopologyFeed";
        static WCHAR mic[] = L"WaveMic", micTopology[] = L"TopologyMic";
        status = ports.connect(WaveBuffers::Feed, feed, feedTopology);
        if (NT_SUCCESS(status)) status = ports.connect(WaveBuffers::Microphone, mic, micTopology);
    }
    adapter->Release();
    return status;
}

static NTSTATUS addDevice(PDRIVER_OBJECT driver, PDEVICE_OBJECT physical) {
    return PcAddAdapterDevice(driver, physical, start, 4, 0);
}

} // namespace roomkit

extern "C" DRIVER_INITIALIZE DriverEntry;
extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driver, PUNICODE_STRING registry) {
    return PcInitializeAdapterDriver(driver, registry, roomkit::addDevice);
}
