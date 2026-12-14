"""Stream RoomKit frames to a native camera without importing optional packages."""

from __future__ import annotations

import math
import time
from types import TracebackType
from typing import TYPE_CHECKING, Self

from roomkit_devices._native import CameraWriter, DevicesError

if TYPE_CHECKING:
    import pyvirtualcam as vc  # type: ignore[import-untyped]
    from roomkit.video import VideoFrame, VideoSession

_FORMATS = {
    "raw_rgb24": "RGB",
    "raw_bgr24": "BGR",
    "raw_yuv420p": "I420",
    "raw_nv12": "NV12",
}


class VirtualCamera:
    """Publish one stream of tightly packed RoomKit frames.

    The native writer fits the input inside a 1280 × 720 image. Use one
    producer at a time. Live transports supply their own timing. For generated
    frames, call sleep_until_next_frame() after each send().
    """

    def __init__(
        self,
        *,
        width: int,
        height: int,
        fps: float = 30,
        codec: str = "raw_rgb24",
        device: str | None = None,
        backend: str | None = None,
    ) -> None:
        if any(type(n) is not int or n <= 0 or n % 2 for n in (width, height)):
            raise ValueError("width and height must be positive even integers")
        if not math.isfinite(fps) or fps <= 0:
            raise ValueError("fps must be finite and positive")
        if codec not in _FORMATS:
            raise ValueError(f"expected a raw video format from {list(_FORMATS)}, got {codec!r}")
        self._width = width
        self._height = height
        self._fps = fps
        self._codec = codec
        self._device = device
        self._backend = backend
        self._native = backend in (None, "native")
        self._writer: CameraWriter | None = None
        self._legacy: vc.Camera | None = None
        self._rgb = codec in {"raw_rgb24", "raw_bgr24"}
        self._size = width * height * 3
        if not self._rgb:
            self._size //= 2
        self._deadline: float | None = None
        self.frames_dropped = 0

    @property
    def running(self) -> bool:
        return self._writer is not None or self._legacy is not None

    @property
    def device(self) -> str | None:
        """The device to choose in the call, or None while closed."""
        if self._writer is not None:
            return self._device or "RoomKit Camera"
        return None if self._legacy is None else str(self._legacy.device)

    def start(self) -> None:
        if self.running:
            raise DevicesError("virtual camera is already running")
        self._deadline = None
        self.frames_dropped = 0
        if self._native:
            self._writer = CameraWriter(self._width, self._height, self._codec, self._device)
            return
        try:
            import pyvirtualcam as vc

            self._legacy = vc.Camera(
                width=self._width,
                height=self._height,
                fps=self._fps,
                fmt=getattr(vc.PixelFormat, _FORMATS[self._codec]),
                device=self._device,
                backend=self._backend,
            )
        except ImportError as exc:
            raise DevicesError(
                "explicit third-party backends require the video-legacy extra"
            ) from exc
        except KeyError as exc:
            raise ValueError(f"unknown camera backend {self._backend!r}") from exc
        except RuntimeError as exc:
            raise DevicesError(f"could not open the virtual camera: {exc}") from exc

    def send(self, frame: VideoFrame) -> None:
        """Send immediately. A full queue drops the frame and increments frames_dropped."""
        writer, legacy = self._writer, self._legacy
        if writer is None and legacy is None:
            raise DevicesError("virtual camera is not running")
        if (frame.codec, frame.width, frame.height) != (self._codec, self._width, self._height):
            raise ValueError(
                f"expected {self._codec} {self._width}x{self._height}, "
                f"got {frame.codec} {frame.width}x{frame.height}"
            )
        if len(frame.data) != self._size:
            raise ValueError(f"expected {self._size} bytes, got {len(frame.data)}")
        start = time.monotonic()
        if writer is not None:
            if not writer.send(frame.data):
                self.frames_dropped += 1
        elif legacy is not None:
            import numpy as np

            pixels = np.frombuffer(frame.data, dtype=np.uint8)
            try:
                legacy.send(pixels.reshape(self._height, self._width, 3) if self._rgb else pixels)
            except RuntimeError as exc:
                raise DevicesError(f"virtual camera write failed: {exc}") from exc
        period = 1 / self._fps
        if self._deadline is None or start > self._deadline + period:
            self._deadline = start
        self._deadline += period

    write = send

    def on_video_received(self, session: VideoSession, frame: VideoFrame) -> None:
        """Callback for a single-source RoomKit video backend delivering raw frames."""
        if self.running:
            self.send(frame)

    def sleep_until_next_frame(self) -> None:
        """Block a synthetic producer until its next frame is due."""
        if not self.running:
            raise DevicesError("virtual camera is not running")
        if self._deadline is None:
            raise DevicesError("write a frame before waiting for the next one")
        delay = self._deadline - time.monotonic()
        if delay > 0:
            time.sleep(delay)

    def close(self) -> None:
        if self._writer is not None:
            self._writer.close()
            self._writer = None
        if self._legacy is not None:
            self._legacy.close()
            self._legacy = None

    def __enter__(self) -> Self:
        self.start()
        return self

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self.close()
