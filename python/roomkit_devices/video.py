"""Send raw RoomKit video frames to an installed virtual camera (the video extra)."""

from __future__ import annotations

import math
from types import TracebackType
from typing import Self

import numpy as np
import pyvirtualcam as vc  # type: ignore[import-untyped]
from roomkit.video import VideoFrame

from roomkit_devices._native import DevicesError

_FORMATS = {
    "raw_rgb24": vc.PixelFormat.RGB,
    "raw_bgr24": vc.PixelFormat.BGR,
    "raw_yuv420p": vc.PixelFormat.I420,
    "raw_nv12": vc.PixelFormat.NV12,
}


class VirtualCamera:
    """Write one fixed format of RoomKit VideoFrame to a virtual camera.

    Use on one thread. Each write sends immediately, without queuing or
    interpreting timestamps. Live producers supply their own timing. For
    generated video, call sleep_until_next_frame() after each write.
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
        self._camera: vc.Camera | None = None
        self._rgb = codec in {"raw_rgb24", "raw_bgr24"}
        self._size = width * height * 3
        if not self._rgb:
            self._size //= 2

    @property
    def running(self) -> bool:
        return self._camera is not None

    @property
    def device(self) -> str | None:
        """The device to choose in the call, or None while closed."""
        return None if self._camera is None else str(self._camera.device)

    def start(self) -> None:
        if self.running:
            raise DevicesError("virtual camera is already running")
        try:
            self._camera = vc.Camera(
                width=self._width,
                height=self._height,
                fps=self._fps,
                fmt=_FORMATS[self._codec],
                device=self._device,
                backend=self._backend,
            )
        except KeyError as exc:
            raise ValueError(f"unknown camera backend {self._backend!r}") from exc
        except RuntimeError as exc:
            raise DevicesError(f"could not open the virtual camera: {exc}") from exc

    def _active(self) -> vc.Camera:
        if self._camera is None:
            raise DevicesError("virtual camera is not running")
        return self._camera

    def write(self, frame: VideoFrame) -> None:
        """Send tightly packed pixels in the configured channel or plane order."""
        camera = self._active()
        if (frame.codec, frame.width, frame.height) != (self._codec, self._width, self._height):
            raise ValueError(
                f"expected {self._codec} {self._width}x{self._height}, "
                f"got {frame.codec} {frame.width}x{frame.height}"
            )
        if len(frame.data) != self._size:
            raise ValueError(f"expected {self._size} bytes, got {len(frame.data)}")
        pixels = np.frombuffer(frame.data, dtype=np.uint8)
        try:
            camera.send(pixels.reshape(self._height, self._width, 3) if self._rgb else pixels)
        except RuntimeError as exc:
            raise DevicesError(f"virtual camera write failed: {exc}") from exc

    def sleep_until_next_frame(self) -> None:
        """Block the producer until its next frame is due."""
        camera = self._active()
        if not camera.frames_sent:
            raise DevicesError("write a frame before waiting for the next one")
        camera.sleep_until_next_frame()

    def close(self) -> None:
        camera, self._camera = self._camera, None
        if camera is not None:
            camera.close()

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
