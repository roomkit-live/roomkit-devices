// Windows 11 virtual camera owner. All COM work stays on an MTA thread.
#include "camera.h"
#include <mfvirtualcamera.h>
#include <sddl.h>
#include <new>
#include <cstring>
#include <process.h>

using Microsoft::WRL::ComPtr;
struct Camera {
    HANDLE pipe = INVALID_HANDLE_VALUE;
    HANDLE ready = nullptr, stop = nullptr, worker = nullptr;
    HRESULT result = E_FAIL;
    bool connected = false;
    uint8_t image[RK_BYTES];

    ~Camera() {
        if (worker) {
            SetEvent(stop);
            WaitForSingleObject(worker, INFINITE);
            CloseHandle(worker);
        }
        if (pipe != INVALID_HANDLE_VALUE) CloseHandle(pipe);
        if (ready) CloseHandle(ready);
        if (stop) CloseHandle(stop);
    }
};

static unsigned __stdcall run(void *arg) {
    auto c = static_cast<Camera *>(arg);
    HRESULT com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    HRESULT mf = FAILED(com) ? com : MFStartup(MF_VERSION);
    HMODULE lib = LoadLibraryExW(L"mfsensorgroup.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    auto create = lib ? reinterpret_cast<decltype(&MFCreateVirtualCamera)>(
                            GetProcAddress(lib, "MFCreateVirtualCamera"))
                      : nullptr;
    ComPtr<IMFVirtualCamera> camera;
    HRESULT hr = mf;
    if (SUCCEEDED(hr)) {
        hr = create ? create(MFVirtualCameraType_SoftwareCameraSource, MFVirtualCameraLifetime_Session,
                             MFVirtualCameraAccess_CurrentUser, L"RoomKit Camera", RK_SOURCE, nullptr, 0,
                             &camera)
                    : HRESULT_FROM_WIN32(ERROR_NOT_SUPPORTED);
    }
    if (SUCCEEDED(hr)) hr = camera->Start(nullptr);
    c->result = hr;
    SetEvent(c->ready);
    if (SUCCEEDED(hr)) {
        WaitForSingleObject(c->stop, INFINITE);
        camera->Stop();
    }
    if (camera) camera->Shutdown();
    camera.Reset();
    if (lib) FreeLibrary(lib);
    if (SUCCEEDED(mf)) MFShutdown();
    if (SUCCEEDED(com)) CoUninitialize();
    return 0;
}

extern "C" int rk_camera_open(const char *name, Camera **out) {
    if (*name && strcmp(name, "RoomKit Camera")) return -1;
    // Restrict the receiving side to the frame service, SYSTEM and the owner.
    PSECURITY_DESCRIPTOR sd = nullptr;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(L"D:P(A;;GR;;;LS)(A;;GR;;;SY)(A;;GA;;;OW)",
                                                              SDDL_REVISION_1, &sd, nullptr))
        return HRESULT_FROM_WIN32(GetLastError());
    SECURITY_ATTRIBUTES sa = {sizeof(sa), sd, FALSE};
    auto c = new (std::nothrow) Camera;
    if (!c) {
        LocalFree(sd);
        return E_OUTOFMEMORY;
    }
    c->pipe = CreateNamedPipeW(RK_PIPE, PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                               PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT |
                                   PIPE_REJECT_REMOTE_CLIENTS,
                               1, RK_BYTES, 0, 0, &sa);
    DWORD error = GetLastError();
    LocalFree(sd);
    if (c->pipe == INVALID_HANDLE_VALUE) {
        delete c;
        return HRESULT_FROM_WIN32(error);
    }
    c->ready = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    c->stop = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (c->ready && c->stop)
        c->worker = reinterpret_cast<HANDLE>(_beginthreadex(nullptr, 0, run, c, 0, nullptr));
    if (!c->worker) {
        delete c;
        return E_FAIL;
    }
    WaitForSingleObject(c->ready, INFINITE);
    HRESULT hr = c->result;
    if (FAILED(hr)) {
        delete c;
        return hr == REGDB_E_CLASSNOTREG ? -1 : hr;
    }
    *out = c;
    return 0;
}

extern "C" int rk_camera_write(Camera *c, const uint8_t *pixels) {
    if (!c->connected) {
        if (!ConnectNamedPipe(c->pipe, nullptr)) {
            DWORD error = GetLastError();
            if (error == ERROR_PIPE_LISTENING) return 1;
            if (error == ERROR_NO_DATA) {
                DisconnectNamedPipe(c->pipe);
                return 1;
            }
            if (error != ERROR_PIPE_CONNECTED) return HRESULT_FROM_WIN32(error);
        }
        c->connected = true;
    }
    rk_nv12(pixels, c->image);
    DWORD sent = 0;
    if (WriteFile(c->pipe, c->image, RK_BYTES, &sent, nullptr)) return sent == RK_BYTES ? 0 : 1;
    DWORD error = GetLastError();
    if (error != ERROR_NO_DATA && error != ERROR_BROKEN_PIPE && error != ERROR_PIPE_NOT_CONNECTED)
        return HRESULT_FROM_WIN32(error);
    DisconnectNamedPipe(c->pipe);
    c->connected = false;
    return 1;
}

extern "C" void rk_camera_close(Camera *c) { delete c; }
