"""Read back NV12 colors on an explicitly designated Linux loopback camera."""

from __future__ import annotations

import os
import sys
import time
from pathlib import Path

import pytest
from roomkit.video import VideoFrame

from roomkit_devices import VirtualCamera

_DEVICE = os.environ.get("ROOMKIT_DEVICES_TEST_CAMERA", "")
pytestmark = pytest.mark.skipif(
    sys.platform != "linux" or not _DEVICE,
    reason="set ROOMKIT_DEVICES_TEST_CAMERA to a dedicated v4l2loopback device",
)

_WIDTH, _HEIGHT = 320, 240
_PIXELS = _WIDTH * _HEIGHT
_OUTPUT = 1280 * 720


def _color(codec: str, *, red: bool) -> tuple[VideoFrame, tuple[int, int, int]]:
    rgb = bytes([255, 0, 0] if red else [0, 0, 255])
    y, u, v = (82, 90, 240) if red else (41, 240, 110)
    luma = bytes([y]) * _PIXELS
    data = {
        "raw_rgb24": rgb * _PIXELS,
        "raw_bgr24": rgb[::-1] * _PIXELS,
        "raw_yuv420p": luma + bytes([u]) * (_PIXELS // 4) + bytes([v]) * (_PIXELS // 4),
        "raw_nv12": luma + bytes([u, v]) * (_PIXELS // 4),
    }[codec]
    return VideoFrame(data, codec, _WIDTH, _HEIGHT), (y, u, v)


@pytest.mark.parametrize("codec", ["raw_rgb24", "raw_bgr24", "raw_yuv420p", "raw_nv12"])
def test_linux_camera_delivers_changing_colors(codec: str) -> None:
    path = Path(_DEVICE).resolve(strict=True)
    virtual = Path("/sys/devices/virtual/video4linux")
    assert path.parent == Path("/dev") and (virtual / path.name).is_dir()
    device = (
        None
        if (virtual / path.name / "name").read_text().strip() == "RoomKit Camera"
        else str(path)
    )
    with VirtualCamera(width=_WIDTH, height=_HEIGHT, device=device, codec=codec) as cam:
        cam.send(_color(codec, red=True)[0])
        reader = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        try:
            for red in (True, False):
                frame, expected = _color(codec, red=red)
                deadline = time.monotonic() + 3
                while time.monotonic() < deadline:
                    cam.send(frame)
                    cam.sleep_until_next_frame()
                    try:
                        data = os.read(reader, _OUTPUT * 3 // 2)
                    except BlockingIOError:
                        continue
                    if len(data) != _OUTPUT * 3 // 2:
                        continue
                    # The 4:3 input has black margins in a 16:9 camera.
                    assert data[0] == 16
                    chroma = _OUTPUT + 180 * 1280 + 640
                    actual = data[360 * 1280 + 640], data[chroma], data[chroma + 1]
                    if all(abs(a - b) <= 2 for a, b in zip(actual, expected, strict=True)):
                        break
                else:
                    pytest.fail(f"missing {'red' if red else 'blue'} frame from {path}")
        finally:
            os.close(reader)
