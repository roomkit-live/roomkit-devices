"""Read back colors on an explicitly designated Linux loopback camera."""

from __future__ import annotations

import os
import sys
import time
from pathlib import Path

import numpy as np
import pytest
from roomkit.video import VideoFrame

from roomkit_devices.video import VirtualCamera

_DEVICE = os.environ.get("ROOMKIT_DEVICES_TEST_CAMERA", "")
pytestmark = pytest.mark.skipif(
    sys.platform != "linux" or not _DEVICE,
    reason="set ROOMKIT_DEVICES_TEST_CAMERA to a dedicated v4l2loopback device",
)

_WIDTH, _HEIGHT = 320, 240
_PIXELS = _WIDTH * _HEIGHT


def _color(codec: str, *, red: bool) -> tuple[VideoFrame, bytes]:
    rgb = bytes([255, 0, 0] if red else [0, 0, 255])
    y, u, v = (82, 90, 240) if red else (41, 240, 110)
    luma = bytes([y]) * _PIXELS
    i420 = luma + bytes([u]) * (_PIXELS // 4) + bytes([v]) * (_PIXELS // 4)
    nv12 = luma + bytes([u, v]) * (_PIXELS // 4)
    data = {
        "raw_rgb24": rgb * _PIXELS,
        "raw_bgr24": rgb[::-1] * _PIXELS,
        "raw_yuv420p": i420,
        "raw_nv12": nv12,
    }[codec]
    # pyvirtualcam converts RGB and BGR to I420 for v4l2loopback.
    return VideoFrame(data, codec, _WIDTH, _HEIGHT), nv12 if codec == "raw_nv12" else i420


@pytest.mark.parametrize("codec", ["raw_rgb24", "raw_bgr24", "raw_yuv420p", "raw_nv12"])
def test_linux_camera_delivers_changing_colors(codec: str) -> None:
    path = Path(_DEVICE).resolve(strict=True)
    # Refuse physical webcams, even if the test variable points to one.
    virtual = Path("/sys/devices/virtual/video4linux")
    assert path.parent == Path("/dev") and (virtual / path.name).is_dir()
    with VirtualCamera(width=_WIDTH, height=_HEIGHT, device=str(path), codec=codec) as cam:
        cam.write(_color(codec, red=True)[0])
        reader = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        try:
            for red in (True, False):
                frame, expected = _color(codec, red=red)
                deadline = time.monotonic() + 2
                while time.monotonic() < deadline:
                    cam.write(frame)
                    cam.sleep_until_next_frame()
                    try:
                        data = os.read(reader, _PIXELS * 4)
                    except BlockingIOError:
                        continue
                    if len(data) == len(expected) and np.allclose(
                        np.frombuffer(data, dtype=np.uint8),
                        np.frombuffer(expected, dtype=np.uint8),
                        atol=2,
                    ):
                        break
                else:
                    pytest.fail(f"missing {'red' if red else 'blue'} frame from {path}")
        finally:
            os.close(reader)
