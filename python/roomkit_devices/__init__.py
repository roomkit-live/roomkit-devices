"""RoomKit audio devices for macOS, Linux and Windows.

Capture application, system and microphone audio, speak through a virtual microphone
and lower other applications while an assistant talks. The Rust core processes audio
outside Python's GIL.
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
