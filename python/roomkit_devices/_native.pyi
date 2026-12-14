from collections.abc import Sequence
from types import TracebackType
from typing import Literal, Self

__version__: str

class DevicesError(RuntimeError): ...
class UnsupportedError(DevicesError): ...
class NotInstalledError(DevicesError): ...

class AudioFrame:
    """A block of interleaved signed 16-bit PCM (``s16le``)."""

    @property
    def audio_source(
        self,
    ) -> Literal["local_microphone", "application_output", "system_output"]: ...
    @property
    def audio_direction(self) -> Literal["inbound"]: ...
    @property
    def data(self) -> bytes: ...
    @property
    def sample_rate(self) -> int: ...
    @property
    def channels(self) -> int: ...
    @property
    def sample_width(self) -> int: ...
    @property
    def timestamp_ns(self) -> int:
        """When the first sample was heard, on the clock of ``time.monotonic_ns()``."""
    @property
    def frames(self) -> int: ...
    @property
    def duration_ms(self) -> float: ...

class AudioApp:
    """A process that has opened an audio device."""

    @property
    def pid(self) -> int: ...
    @property
    def bundle_id(self) -> str | None: ...
    @property
    def name(self) -> str: ...
    @property
    def app_pid(self) -> int:
        """The app this process works for (Chrome for its helper); its own pid otherwise."""
    @property
    def app_bundle_id(self) -> str | None:
        """That app's bundle ID, when it is another process."""
    @property
    def is_playing(self) -> bool: ...
    @property
    def is_recording(self) -> bool: ...

class AudioCapture:
    """Live capture of what applications play, as fixed-size frames.

    Use identifiers from ``list_audio_apps()``. On Linux these are application IDs or binary
    names. Windows uses executable names and captures process trees.
    On macOS ``bundle_ids`` take the processes working for the app along — its helpers
    (``com.google.Chrome.helper``), the WebKit process that plays for Safari or a Tauri app —
    and processes that start playing later join the capture.
    ``system=True`` captures everything except ``exclude_*`` — and always except this process.
    """

    def __init__(
        self,
        *,
        bundle_ids: list[str] | None = None,
        pids: list[int] | None = None,
        system: bool = False,
        exclude_bundle_ids: list[str] | None = None,
        exclude_pids: list[int] | None = None,
        sample_rate: int = 16000,
        channels: int = 1,
        frame_ms: int = 20,
        buffer_ms: int = 2000,
    ) -> None: ...
    @staticmethod
    def microphone(
        *,
        device_uid: str | None = None,
        sample_rate: int = 16000,
        channels: int = 1,
        frame_ms: int = 20,
        buffer_ms: int = 2000,
    ) -> AudioCapture: ...
    def start(self) -> None: ...
    def read(self, timeout: float | None = None) -> AudioFrame | None: ...
    def stop(self) -> None: ...
    @property
    def running(self) -> bool: ...
    @property
    def sample_rate(self) -> int: ...
    @property
    def channels(self) -> int: ...
    @property
    def frame_ms(self) -> int: ...
    @property
    def source_format(self) -> tuple[int, int]: ...
    @property
    def matched_pids(self) -> list[int]: ...
    @property
    def dropped_frames(self) -> int: ...
    @property
    def overruns(self) -> int: ...
    def __enter__(self) -> Self: ...
    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: TracebackType | None,
    ) -> Literal[False]: ...

AppAudioCapture = AudioCapture

class InputDevice:
    """An input device a passthrough can relay."""

    @property
    def uid(self) -> str: ...
    @property
    def name(self) -> str: ...
    @property
    def channels(self) -> int: ...
    @property
    def sample_rate(self) -> int: ...
    @property
    def is_default(self) -> bool: ...

class VirtualMicrophone:
    """Plays audio into RoomKit Microphone, the virtual input a video call can pick.

    ``write`` waits while ``buffer_ms`` of audio is queued, so a voice generated faster than
    real time goes out at speaking speed; ``clear`` drops what is queued (barge-in).
    ``passthrough=True`` relays your real microphone (the default input) beside the assistant,
    an ``InputDevice.uid`` relays that device: the call hears you both.
    """

    def __init__(
        self, *, buffer_ms: int = 1000, passthrough: bool | str | None = None
    ) -> None: ...
    def start(self) -> None:
        """Raises ``NotInstalledError`` when the driver or virtual cable is missing."""
    def write(self, data: bytes, sample_rate: int, channels: int = 1) -> None:
        """Queues ``s16le`` audio at any rate; returns early when ``clear()`` drops it."""
    def flush(self) -> None:
        """Queues what is held back of the last writes (up to 10 ms): an utterance's end."""
    def clear(self) -> None: ...
    def stop(self) -> None: ...
    @property
    def running(self) -> bool: ...
    @property
    def buffer_ms(self) -> int: ...
    @property
    def passthrough_device(self) -> str | None:
        """The relayed microphone's name."""
    @property
    def passthrough_muted(self) -> bool:
        """Silences the relayed microphone — you, not the assistant."""
    @passthrough_muted.setter
    def passthrough_muted(self, muted: bool) -> None: ...
    @property
    def passthrough_underflows(self) -> int: ...
    @property
    def queued_ms(self) -> float: ...
    @property
    def underruns(self) -> int: ...
    @property
    def device_format(self) -> tuple[int, int]: ...
    def __enter__(self) -> Self: ...
    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: TracebackType | None,
    ) -> Literal[False]: ...

class OutputDucker:
    """Lowers what other applications play while an assistant talks, and brings it back.

    The fade uses a muted process tap on macOS, stream volumes on Linux and session
    volumes on Windows. Always restore or close the ducker. This process is never lowered.
    """

    def __init__(
        self,
        *,
        level_db: float = -15.0,
        fade_ms: int = 300,
        exclude_bundle_ids: Sequence[str] = (),
        exclude_pids: Sequence[int] = (),
    ) -> None: ...
    def duck(self) -> None:
        """Raises ``PermissionError`` before lowering anything when macOS does not let this app
        hear other applications, ``UnsupportedError`` before macOS 14.2."""
    def restore(self) -> None:
        """Returns once the level is back (the fade's length)."""
    def close(self) -> None:
        """Lets them play directly again at once, without a fade."""
    @property
    def ducked(self) -> bool: ...
    @property
    def output_device(self) -> str | None:
        """The current default output. Linux and Windows preserve per-application routing."""
    @property
    def error(self) -> str | None:
        """Why lowering stopped by itself (no output left), if it did."""
    @property
    def underflows(self) -> int: ...
    @property
    def level_db(self) -> float: ...
    @property
    def fade_ms(self) -> int: ...
    def __enter__(self) -> Self: ...
    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: TracebackType | None,
    ) -> Literal[False]: ...

def virtual_microphone_installed() -> bool: ...
def virtual_microphone_name() -> str | None: ...
def list_input_devices() -> list[InputDevice]: ...
def list_audio_apps() -> list[AudioApp]: ...
def list_virtual_microphone_apps() -> list[AudioApp]: ...
def audio_capture_permission() -> Literal["granted", "denied", "not_determined", "unknown"]: ...

class CameraWriter:
    def __init__(self, width: int, height: int, codec: str, device: str | None = None) -> None: ...
    def send(self, data: bytes) -> bool: ...
    def close(self) -> None: ...
