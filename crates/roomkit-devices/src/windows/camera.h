#pragma once
#define NOMINMAX
#include <windows.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <wrl.h>
#include <ks.h>
#include <ksmedia.h>
#include <ksproxy.h>
#include "../camera_nv12.h"

// The frame server runs as Local Service in a different session. The writer
// exposes only outbound local video, with a bounded message pipe and no files.
constexpr wchar_t RK_PIPE[] = LR"(\\.\pipe\RoomKit.Camera.06de0b10-4b5a-4b5f-a70a-7ad34dca3b12)";
constexpr wchar_t RK_SOURCE[] = L"{06DE0B10-4B5A-4B5F-A70A-7AD34DCA3B12}";
