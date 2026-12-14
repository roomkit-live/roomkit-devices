// RoomKit Camera's in-process Media Foundation source. One fixed, progressive
// NV12 stream. The source reads a local pipe and never opens a physical device.
#include "../crates/roomkit-devices/src/windows/camera.h"
#include <atomic>
#include <mutex>
#include <memory>

using namespace Microsoft::WRL;
using Classic = RuntimeClassFlags<ClassicCom>;
#define CHECK(call)                                                                                     \
    do {                                                                                                \
        HRESULT result_ = (call);                                                                       \
        if (FAILED(result_)) return result_;                                                            \
    } while (0)

static std::atomic<long> objects{0};
struct Counted {
    Counted() { ++objects; }
    ~Counted() { --objects; }
};

// IMFMediaSource and IMFMediaStream have separate queues. Never hold the
// source mutex during GetEvent, which may block until shutdown.
template <class Interface, class... More>
struct Events : RuntimeClass<Classic, Interface, More...>, Counted {
    ComPtr<IMFMediaEventQueue> events;
    STDMETHODIMP BeginGetEvent(IMFAsyncCallback *cb, IUnknown *state) override {
        return events->BeginGetEvent(cb, state);
    }
    STDMETHODIMP EndGetEvent(IMFAsyncResult *r, IMFMediaEvent **out) override {
        return events->EndGetEvent(r, out);
    }
    STDMETHODIMP GetEvent(DWORD flags, IMFMediaEvent **out) override {
        return events->GetEvent(flags, out);
    }
    STDMETHODIMP QueueEvent(MediaEventType type, REFGUID ext, HRESULT status,
                            const PROPVARIANT *data) override {
        return events->QueueEventParamVar(type, ext, status, data);
    }
};

struct Feed {
    HANDLE pipe = INVALID_HANDLE_VALUE;
    ULONGLONG last = 0;
    uint8_t image[RK_BYTES];

    Feed() { clear(); }
    ~Feed() { close(); }
    void clear() {
        memset(image, 16, RK_WIDTH * RK_HEIGHT);
        memset(image + RK_WIDTH * RK_HEIGHT, 128, RK_BYTES / 3);
        last = 0;
    }
    void close() {
        if (pipe != INVALID_HANDLE_VALUE) CloseHandle(pipe);
        pipe = INVALID_HANDLE_VALUE;
        clear();
    }
    void read() {
        if (pipe == INVALID_HANDLE_VALUE) {
            pipe = CreateFileW(RK_PIPE, GENERIC_READ, 0, nullptr, OPEN_EXISTING,
                               SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
            if (pipe == INVALID_HANDLE_VALUE) return;
        }
        DWORD available = 0, size = 0;
        if (!PeekNamedPipe(pipe, nullptr, 0, nullptr, &available, nullptr)) {
            close();
            return;
        }
        if (available >= RK_BYTES) {
            if (!ReadFile(pipe, image, RK_BYTES, &size, nullptr) || size != RK_BYTES) {
                close();
                return;
            }
            last = GetTickCount64();
        } else if (last && GetTickCount64() - last >= 1000)
            clear();
    }
};

struct Stream final : Events<ChainInterfaces<IMFMediaStream2, IMFMediaStream, IMFMediaEventGenerator>> {
    std::mutex mutex;
    ComPtr<IMFMediaSource> source;
    ComPtr<IMFStreamDescriptor> descriptor;
    ComPtr<IMFMediaType> type;
    std::unique_ptr<Feed> feed;
    MF_STREAM_STATE state = MF_STREAM_STATE_STOPPED;
    LONGLONG next = 0;
    bool shutdown = false;

    HRESULT init() {
        CHECK(MFCreateEventQueue(&events));
        CHECK(MFCreateMediaType(&type));
        CHECK(type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
        CHECK(type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12));
        CHECK(MFSetAttributeSize(type.Get(), MF_MT_FRAME_SIZE, RK_WIDTH, RK_HEIGHT));
        CHECK(MFSetAttributeRatio(type.Get(), MF_MT_FRAME_RATE, 30, 1));
        CHECK(MFSetAttributeRatio(type.Get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1));
        CHECK(type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive));
        CHECK(type->SetUINT32(MF_MT_DEFAULT_STRIDE, RK_WIDTH));
        CHECK(type->SetUINT32(MF_MT_SAMPLE_SIZE, RK_BYTES));
        CHECK(type->SetUINT32(MF_MT_FIXED_SIZE_SAMPLES, TRUE));
        CHECK(type->SetUINT32(MF_MT_ALL_SAMPLES_INDEPENDENT, TRUE));
        CHECK(type->SetUINT32(MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601));
        IMFMediaType *types[] = {type.Get()};
        CHECK(MFCreateStreamDescriptor(0, 1, types, &descriptor));
        ComPtr<IMFMediaTypeHandler> handler;
        CHECK(descriptor->GetMediaTypeHandler(&handler));
        CHECK(handler->SetCurrentMediaType(type.Get()));
        CHECK(descriptor->SetGUID(MF_DEVICESTREAM_STREAM_CATEGORY, PINNAME_VIDEO_CAPTURE));
        CHECK(descriptor->SetUINT32(MF_DEVICESTREAM_STREAM_ID, 0));
        CHECK(descriptor->SetUINT32(MF_DEVICESTREAM_FRAMESERVER_SHARED, TRUE));
        CHECK(descriptor->SetUINT32(MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
                                    MFFrameSourceTypes_Color));
        return S_OK;
    }

    STDMETHODIMP GetMediaSource(IMFMediaSource **out) override {
        std::lock_guard guard(mutex);
        return source ? source.CopyTo(out) : MF_E_SHUTDOWN;
    }
    STDMETHODIMP GetStreamDescriptor(IMFStreamDescriptor **out) override {
        return descriptor.CopyTo(out);
    }
    STDMETHODIMP SetStreamState(MF_STREAM_STATE value) override {
        std::lock_guard guard(mutex);
        if (shutdown) return MF_E_SHUTDOWN;
        if (value == MF_STREAM_STATE_PAUSED) return MF_E_INVALID_STATE_TRANSITION;
        if (value == MF_STREAM_STATE_RUNNING && !feed) {
            feed.reset(new (std::nothrow) Feed);
            if (!feed) return E_OUTOFMEMORY;
        }
        if (value == MF_STREAM_STATE_STOPPED) feed.reset();
        next = 0;
        state = value;
        return S_OK;
    }
    STDMETHODIMP GetStreamState(MF_STREAM_STATE *out) override {
        if (!out) return E_POINTER;
        std::lock_guard guard(mutex);
        *out = state;
        return shutdown ? MF_E_SHUTDOWN : S_OK;
    }
    STDMETHODIMP RequestSample(IUnknown *token) override {
        std::lock_guard guard(mutex);
        if (shutdown) return MF_E_SHUTDOWN;
        if (!feed || state != MF_STREAM_STATE_RUNNING) return MF_E_INVALIDREQUEST;
        constexpr LONGLONG period = 10000000 / 30;
        LONGLONG now = MFGetSystemTime();
        if (next && next > now) Sleep(static_cast<DWORD>((next - now + 9999) / 10000));
        now = MFGetSystemTime();
        if (!next || now > next + period) next = now;
        feed->read();
        ComPtr<IMFSample> sample;
        ComPtr<IMFMediaBuffer> buffer;
        CHECK(MFCreateSample(&sample));
        CHECK(MFCreateMemoryBuffer(RK_BYTES, &buffer));
        BYTE *bytes = nullptr;
        CHECK(buffer->Lock(&bytes, nullptr, nullptr));
        memcpy(bytes, feed->image, RK_BYTES);
        CHECK(buffer->Unlock());
        CHECK(buffer->SetCurrentLength(RK_BYTES));
        CHECK(sample->AddBuffer(buffer.Get()));
        if (token) CHECK(sample->SetUnknown(MFSampleExtension_Token, token));
        CHECK(sample->SetSampleTime(next));
        CHECK(sample->SetSampleDuration(period));
        next += period;
        return events->QueueEventParamUnk(MEMediaSample, GUID_NULL, S_OK, sample.Get());
    }

    void close() {
        std::lock_guard guard(mutex);
        shutdown = true;
        source.Reset();
        feed.reset();
        events->Shutdown();
    }
};

struct Source final : Events<ChainInterfaces<IMFMediaSourceEx, IMFMediaSource, IMFMediaEventGenerator>,
                             IMFGetService, IKsControl, IMFSampleAllocatorControl> {
    std::mutex mutex;
    ComPtr<Stream> stream;
    ComPtr<IMFAttributes> attrs;
    ComPtr<IMFPresentationDescriptor> presentation;
    bool announced = false;

    HRESULT init(IMFAttributes *config) {
        CHECK(MFCreateEventQueue(&events));
        CHECK(MFCreateAttributes(&attrs, 8));
        CHECK(config->CopyAllItems(attrs.Get()));
        CHECK(attrs->SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                             MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID));
        CHECK(attrs->SetUINT32(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_HW_SOURCE, FALSE));
        stream = Make<Stream>();
        if (!stream) return E_OUTOFMEMORY;
        CHECK(stream->init());
        IMFStreamDescriptor *streams[] = {stream->descriptor.Get()};
        CHECK(MFCreatePresentationDescriptor(1, streams, &presentation));
        return presentation->SelectStream(0);
    }
    STDMETHODIMP GetCharacteristics(DWORD *out) override {
        if (!out) return E_POINTER;
        *out = MFMEDIASOURCE_IS_LIVE;
        return S_OK;
    }
    STDMETHODIMP CreatePresentationDescriptor(IMFPresentationDescriptor **out) override {
        return presentation->Clone(out);
    }
    STDMETHODIMP Start(IMFPresentationDescriptor *pd, const GUID *format,
                       const PROPVARIANT *pos) override {
        if (!pd || !pos) return E_INVALIDARG;
        if (format && *format != GUID_NULL) return MF_E_UNSUPPORTED_TIME_FORMAT;
        std::lock_guard guard(mutex);
        if (!stream) return MF_E_SHUTDOWN;
        BOOL selected = FALSE;
        ComPtr<IMFStreamDescriptor> desc;
        CHECK(pd->GetStreamDescriptorByIndex(0, &selected, &desc));
        if (!selected) return MF_E_INVALIDREQUEST;
        {
            std::lock_guard lock(stream->mutex);
            stream->source = this;
        }
        CHECK(stream->SetStreamState(MF_STREAM_STATE_RUNNING));
        CHECK(events->QueueEventParamUnk(announced ? MEUpdatedStream : MENewStream, GUID_NULL, S_OK,
                                         static_cast<IMFMediaStream *>(stream.Get())));
        announced = true;
        CHECK(stream->QueueEvent(MEStreamStarted, GUID_NULL, S_OK, pos));
        return QueueEvent(MESourceStarted, GUID_NULL, S_OK, pos);
    }
    STDMETHODIMP Stop() override {
        std::lock_guard guard(mutex);
        if (!stream) return MF_E_SHUTDOWN;
        CHECK(stream->SetStreamState(MF_STREAM_STATE_STOPPED));
        CHECK(stream->QueueEvent(MEStreamStopped, GUID_NULL, S_OK, nullptr));
        return QueueEvent(MESourceStopped, GUID_NULL, S_OK, nullptr);
    }
    STDMETHODIMP Pause() override { return MF_E_INVALID_STATE_TRANSITION; }
    STDMETHODIMP Shutdown() override {
        std::lock_guard guard(mutex);
        if (stream) stream->close();
        stream.Reset();
        return events->Shutdown();
    }
    STDMETHODIMP GetSourceAttributes(IMFAttributes **out) override { return attrs.CopyTo(out); }
    STDMETHODIMP GetStreamAttributes(DWORD id, IMFAttributes **out) override {
        std::lock_guard guard(mutex);
        if (!stream) return MF_E_SHUTDOWN;
        return id ? MF_E_INVALIDSTREAMNUMBER : stream->descriptor.CopyTo(out);
    }
    STDMETHODIMP SetD3DManager(IUnknown *) override { return E_NOTIMPL; }
    STDMETHODIMP GetService(REFGUID, REFIID, void **out) override {
        if (out) *out = nullptr;
        return MF_E_UNSUPPORTED_SERVICE;
    }
    STDMETHODIMP KsProperty(PKSPROPERTY, ULONG, LPVOID, ULONG, ULONG *) override {
        return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
    }
    STDMETHODIMP KsMethod(PKSMETHOD, ULONG, LPVOID, ULONG, ULONG *) override {
        return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
    }
    STDMETHODIMP KsEvent(PKSEVENT, ULONG, LPVOID, ULONG, ULONG *) override {
        return HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND);
    }
    STDMETHODIMP SetDefaultAllocator(DWORD, IUnknown *) override { return E_NOTIMPL; }
    STDMETHODIMP GetAllocatorUsage(DWORD id, DWORD *input, MFSampleAllocatorUsage *usage) override {
        if (!input || !usage) return E_POINTER;
        if (id) return MF_E_INVALIDSTREAMNUMBER;
        *input = 0;
        *usage = MFSampleAllocatorUsage_UsesCustomAllocator;
        return S_OK;
    }
};

// The frame server puts the virtual device metadata on this activation
// object before constructing its source. Keep the complete attribute store.
struct Activate final : RuntimeClass<Classic, ChainInterfaces<IMFActivate, IMFAttributes>>, Counted {
    ComPtr<IMFAttributes> attrs;
    STDMETHODIMP ActivateObject(REFIID iid, void **out) override {
        if (!out) return E_POINTER;
        *out = nullptr;
        auto source = Make<Source>();
        if (!source) return E_OUTOFMEMORY;
        CHECK(source->init(attrs.Get()));
        return source.CopyTo(iid, out);
    }
    STDMETHODIMP ShutdownObject() override { return E_NOTIMPL; }
    STDMETHODIMP DetachObject() override { return E_NOTIMPL; }

#define FORWARD(method, args, params)                                                                   \
    STDMETHODIMP method args override { return attrs->method params; }
    FORWARD(GetItem, (REFGUID k, PROPVARIANT *p), (k, p))
    FORWARD(GetItemType, (REFGUID k, MF_ATTRIBUTE_TYPE *t), (k, t))
    FORWARD(CompareItem, (REFGUID k, REFPROPVARIANT p, BOOL *r), (k, p, r))
    FORWARD(Compare, (IMFAttributes * a, MF_ATTRIBUTES_MATCH_TYPE t, BOOL *r), (a, t, r))
    FORWARD(GetUINT32, (REFGUID k, UINT32 *p), (k, p))
    FORWARD(GetUINT64, (REFGUID k, UINT64 *p), (k, p))
    FORWARD(GetDouble, (REFGUID k, double *p), (k, p))
    FORWARD(GetGUID, (REFGUID k, GUID *p), (k, p))
    FORWARD(GetStringLength, (REFGUID k, UINT32 *n), (k, n))
    FORWARD(GetString, (REFGUID k, LPWSTR p, UINT32 n, UINT32 *s), (k, p, n, s))
    FORWARD(GetAllocatedString, (REFGUID k, LPWSTR *p, UINT32 *s), (k, p, s))
    FORWARD(GetBlobSize, (REFGUID k, UINT32 *s), (k, s))
    FORWARD(GetBlob, (REFGUID k, UINT8 *p, UINT32 n, UINT32 *s), (k, p, n, s))
    FORWARD(GetAllocatedBlob, (REFGUID k, UINT8 **p, UINT32 *s), (k, p, s))
    FORWARD(GetUnknown, (REFGUID k, REFIID i, void **p), (k, i, p))
    FORWARD(SetItem, (REFGUID k, REFPROPVARIANT v), (k, v))
    FORWARD(DeleteItem, (REFGUID k), (k))
    FORWARD(DeleteAllItems, (), ())
    FORWARD(SetUINT32, (REFGUID k, UINT32 v), (k, v))
    FORWARD(SetUINT64, (REFGUID k, UINT64 v), (k, v))
    FORWARD(SetDouble, (REFGUID k, double v), (k, v))
    FORWARD(SetGUID, (REFGUID k, REFGUID v), (k, v))
    FORWARD(SetString, (REFGUID k, LPCWSTR v), (k, v))
    FORWARD(SetBlob, (REFGUID k, const UINT8 *p, UINT32 n), (k, p, n))
    FORWARD(SetUnknown, (REFGUID k, IUnknown *p), (k, p))
    FORWARD(LockStore, (), ())
    FORWARD(UnlockStore, (), ())
    FORWARD(GetCount, (UINT32 * p), (p))
    FORWARD(GetItemByIndex, (UINT32 n, GUID *k, PROPVARIANT *p), (n, k, p))
    FORWARD(CopyAllItems, (IMFAttributes * a), (a))
#undef FORWARD
};

struct Factory final : RuntimeClass<Classic, IClassFactory>, Counted {
    STDMETHODIMP CreateInstance(IUnknown *outer, REFIID iid, void **out) override {
        if (!out) return E_POINTER;
        *out = nullptr;
        if (outer) return CLASS_E_NOAGGREGATION;
        auto act = Make<Activate>();
        if (!act) return E_OUTOFMEMORY;
        CHECK(MFCreateAttributes(&act->attrs, 8));
        if (iid == __uuidof(IMFMediaSource) || iid == __uuidof(IMFMediaSourceEx))
            return act->ActivateObject(iid, out);
        return act.CopyTo(iid, out);
    }
    STDMETHODIMP LockServer(BOOL lock) override {
        objects += lock ? 1 : -1;
        return S_OK;
    }
};

STDAPI DllGetClassObject(REFCLSID clsid, REFIID iid, void **out) {
    CLSID source{};
    CHECK(CLSIDFromString(RK_SOURCE, &source));
    if (clsid != source) return CLASS_E_CLASSNOTAVAILABLE;
    auto factory = Make<Factory>();
    return factory ? factory.CopyTo(iid, out) : E_OUTOFMEMORY;
}

STDAPI DllCanUnloadNow() { return objects.load() == 0 ? S_OK : S_FALSE; }
