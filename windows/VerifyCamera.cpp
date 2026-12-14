// In-process source check or read the installed RoomKit device only.
#include "../crates/roomkit-devices/src/windows/camera.h"
#include <mfreadwrite.h>
#include <cstdio>
using Microsoft::WRL::ComPtr;
#define CHECK(call)                                                                                     \
    do {                                                                                                \
        HRESULT result_ = (call);                                                                       \
        if (FAILED(result_)) {                                                                          \
            printf("%s failed: 0x%08lX\n", #call, result_);                                             \
            return result_;                                                                             \
        }                                                                                               \
    } while (0)

static HRESULT installed(IMFMediaSource **source) {
    ComPtr<IMFAttributes> attrs;
    CHECK(MFCreateAttributes(&attrs, 1));
    CHECK(attrs->SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                         MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID));
    IMFActivate **devices = nullptr;
    UINT32 count = 0;
    CHECK(MFEnumDeviceSources(attrs.Get(), &devices, &count));
    printf("Enumerated %u devices\n", count);
    HRESULT hr = MF_E_NOT_FOUND;
    for (UINT32 i = 0; i < count; ++i) {
        WCHAR name[256]{};
        if (SUCCEEDED(devices[i]->GetString(MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, name, 256, nullptr)) &&
            (wcscmp(name, L"RoomKit Camera") == 0 || wcsncmp(name, L"RoomKit Camera (", 16) == 0) &&
            !*source) {
            printf("Found %ls\n", name);
            hr = devices[i]->ActivateObject(IID_PPV_ARGS(source));
        }
        devices[i]->Release();
    }
    CoTaskMemFree(devices);
    return hr;
}

static HRESULT local(IMFMediaSource **source) {
    HMODULE dll = LoadLibraryExW(L"RoomKitCamera.dll", nullptr, LOAD_LIBRARY_SEARCH_APPLICATION_DIR);
    if (!dll) return HRESULT_FROM_WIN32(GetLastError());
    auto get = reinterpret_cast<decltype(&DllGetClassObject)>(GetProcAddress(dll, "DllGetClassObject"));
    if (!get) return E_FAIL;
    CLSID id{};
    CHECK(CLSIDFromString(RK_SOURCE, &id));
    ComPtr<IClassFactory> factory;
    CHECK(get(id, IID_PPV_ARGS(&factory)));
    ComPtr<IMFActivate> activate;
    CHECK(factory->CreateInstance(nullptr, IID_PPV_ARGS(&activate)));
    return activate->ActivateObject(IID_PPV_ARGS(source));
}

static HRESULT read(IMFMediaSource *source, bool live) {
    ComPtr<IMFSourceReader> reader;
    CHECK(MFCreateSourceReaderFromMediaSource(source, nullptr, &reader));
    ComPtr<IMFMediaType> type;
    CHECK(reader->GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, &type));
    UINT32 w = 0, h = 0;
    GUID format{};
    CHECK(type->GetGUID(MF_MT_SUBTYPE, &format));
    CHECK(MFGetAttributeSize(type.Get(), MF_MT_FRAME_SIZE, &w, &h));
    printf("Format %ux%u, fourcc %08lx\n", w, h, format.Data1);
    if (w != RK_WIDTH || h != RK_HEIGHT || format != MFVideoFormat_NV12) return MF_E_INVALIDMEDIATYPE;
    bool red = false;
    for (int i = 0; i < 180; ++i) {
        ComPtr<IMFSample> sample;
        DWORD flags = 0;
        CHECK(reader->ReadSample(MF_SOURCE_READER_FIRST_VIDEO_STREAM, 0, nullptr, &flags, nullptr,
                                 &sample));
        if (!sample) continue;
        ComPtr<IMFMediaBuffer> buffer;
        CHECK(sample->ConvertToContiguousBuffer(&buffer));
        BYTE *p = nullptr;
        DWORD n = 0;
        CHECK(buffer->Lock(&p, nullptr, &n));
        int y = -1, u = -1, v = -1;
        if (n >= RK_BYTES) {
            y = p[360 * 1280 + 640];
            u = p[720 * 1280 + 180 * 1280 + 640];
            v = p[720 * 1280 + 180 * 1280 + 641];
        }
        CHECK(buffer->Unlock());
        if (i % 30 == 0) printf("frame %d, YUV %d %d %d\n", i, y, u, v);
        if (!live && i >= 3 && y == 16 && u == 128 && v == 128) return S_OK;
        if (live && v > 225 && u < 100) red = true;
        if (red && u > 225 && v < 120) return S_OK;
    }
    return E_FAIL;
}

int main(int argc, char **argv) {
    bool live = argc == 2 && !strcmp(argv[1], "--live");
    CHECK(CoInitializeEx(nullptr, COINIT_MULTITHREADED));
    CHECK(MFStartup(MF_VERSION));
    ComPtr<IMFMediaSource> source;
    HRESULT hr = live ? installed(&source) : local(&source);
    if (SUCCEEDED(hr)) {
        hr = read(source.Get(), live);
        source->Shutdown();
        source.Reset();
    }
    MFShutdown();
    CoUninitialize();
    printf("Result: 0x%08lX\n", hr);
    return FAILED(hr) ? 1 : 0;
}
