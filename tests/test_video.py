"""Exercise pyvirtualcam with a memory backend. No camera or image permissions needed."""

from __future__ import annotations

from typing import Any

import numpy as np
import pytest
import pyvirtualcam as vc  # type: ignore[import-untyped]
from roomkit.video import VideoFrame

from roomkit_devices import DevicesError
from roomkit_devices.video import VirtualCamera


class MemoryDevice:
    def __init__(self, **options: Any) -> None:
        self.options = options
        self.frames: list[bytes] = []
        self.closes = 0

    def device(self) -> str:
        return self.options["device"] or "Test Camera"

    def send(self, pixels: np.ndarray[Any, np.dtype[np.uint8]]) -> None:
        assert pixels.flags.c_contiguous
        assert not self.closes
        self.frames.append(pixels.tobytes())

    def close(self) -> None:
        self.closes += 1


@pytest.fixture
def opened(monkeypatch: pytest.MonkeyPatch) -> list[MemoryDevice]:
    devices: list[MemoryDevice] = []

    def open_device(**options: Any) -> MemoryDevice:
        if options["device"] == "busy":
            raise RuntimeError("device already in use")
        devices.append(MemoryDevice(**options))
        return devices[-1]

    monkeypatch.setitem(vc.camera.BACKENDS, "memory", open_device)
    return devices


@pytest.mark.parametrize(
    ("codec", "fourcc", "size"),
    [
        ("raw_rgb24", b"raw ", 24),
        ("raw_bgr24", b"24BG", 24),
        ("raw_yuv420p", b"I420", 12),
        ("raw_nv12", b"NV12", 12),
    ],
)
def test_raw_frame_layout(
    opened: list[MemoryDevice], codec: str, fourcc: bytes, size: int
) -> None:
    camera = VirtualCamera(
        width=4, height=2, codec=codec, fps=29.97, device="Call", backend="memory"
    )
    assert not opened and not camera.running and camera.device is None
    with camera:
        assert camera.running and camera.device == "Call"
        (device,) = opened
        assert device.options == {
            "width": 4,
            "height": 2,
            "fps": 29.97,
            "fourcc": int.from_bytes(fourcc, "little"),
            "device": "Call",
        }
        for start in range(2):
            frame = VideoFrame(bytes(range(start, start + size)), codec, 4, 2)
            camera.write(frame)
        assert device.frames == [bytes(range(size)), bytes(range(1, size + 1))]
    camera.close()
    assert not camera.running and camera.device is None
    assert device.closes == 1


@pytest.mark.parametrize(
    "kwargs",
    [
        {"width": 0},
        {"width": 3},
        {"height": -2},
        {"height": 1},
        {"fps": 0},
        {"fps": float("nan")},
        {"fps": float("inf")},
        {"codec": "h264"},
    ],
)
def test_invalid_configuration(kwargs: dict[str, Any]) -> None:
    with pytest.raises(ValueError):
        VirtualCamera(**{"width": 4, "height": 2, **kwargs})


def test_mismatched_frames_never_reach_the_device(opened: list[MemoryDevice]) -> None:
    with VirtualCamera(width=4, height=2, backend="memory") as camera:
        for bad in [
            VideoFrame(bytes(24), "h264", 4, 2),
            VideoFrame(bytes(24), "raw_bgr24", 4, 2),
            VideoFrame(bytes(24), "raw_rgb24", 2, 4),
            VideoFrame(bytes(23), "raw_rgb24", 4, 2),
            VideoFrame(bytes(25), "raw_rgb24", 4, 2),
        ]:
            with pytest.raises(ValueError):
                camera.write(bad)
        assert opened[0].frames == []


def test_lifecycle_and_pacing(opened: list[MemoryDevice]) -> None:
    camera = VirtualCamera(width=4, height=2, backend="memory")
    frame = VideoFrame(bytes(24), "raw_rgb24", 4, 2)
    with pytest.raises(DevicesError, match="not running"):
        camera.write(frame)
    with pytest.raises(DevicesError, match="already running"), camera:
        camera.start()
    assert not camera.running and opened[0].closes == 1
    with camera:
        with pytest.raises(DevicesError, match="write a frame"):
            camera.sleep_until_next_frame()
        camera.write(frame)
        camera.sleep_until_next_frame()
    assert len(opened) == 2 and opened[1].closes == 1


def test_unavailable_device(opened: list[MemoryDevice]) -> None:
    camera = VirtualCamera(width=4, height=2, backend="memory", device="busy")
    with pytest.raises(DevicesError, match="already in use"):
        camera.start()
    assert not camera.running and not opened
