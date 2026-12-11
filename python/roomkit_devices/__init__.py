"""Desktop devices for an AI assistant.

Hear what an application plays (a video call, without the music or the notifications), speak
through RoomKit Microphone, a virtual input the call can pick, lower what other applications play
while the assistant talks (``roomkit_devices.focus``), and — coming next — show through a
virtual camera. One Rust core for every OS; macOS first.
"""

from roomkit_devices._native import (
    AppAudioCapture,
    AudioApp,
    AudioCapture,
    AudioFrame,
    DevicesError,
    InputDevice,
    NotInstalledError,
    OutputDucker,
    UnsupportedError,
    VirtualMicrophone,
    __version__,
    audio_capture_permission,
    list_audio_apps,
    list_input_devices,
    list_virtual_microphone_apps,
    virtual_microphone_installed,
    virtual_microphone_name,
)
from roomkit_devices.aio import frames

__all__ = [
    "AppAudioCapture",
    "AudioApp",
    "AudioCapture",
    "AudioFrame",
    "DevicesError",
    "InputDevice",
    "NotInstalledError",
    "OutputDucker",
    "UnsupportedError",
    "VirtualMicrophone",
    "__version__",
    "audio_capture_permission",
    "frames",
    "list_audio_apps",
    "list_input_devices",
    "list_virtual_microphone_apps",
    "virtual_microphone_installed",
    "virtual_microphone_name",
]
