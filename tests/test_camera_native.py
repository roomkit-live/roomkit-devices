"""Native RoomKit frame callback and opt-in system camera checks."""

from __future__ import annotations

import os
import subprocess
import sys
import time
from pathlib import Path

import pytest
from roomkit.video import MockVideoBackend, VideoFrame

import roomkit_devices.video as video
from roomkit_devices import DevicesError, VirtualCamera


async def test_roomkit_frame_callback(monkeypatch: pytest.MonkeyPatch) -> None:
    sent: list[bytes] = []

    class Writer:
        def __init__(self, width: int, height: int, codec: str, device: str | None) -> None:
            assert (width, height, codec, device) == (4, 2, "raw_rgb24", None)

        def send(self, data: bytes) -> bool:
            sent.append(data)
            return len(sent) == 1

        def close(self) -> None:
            pass

    monkeypatch.setattr(video, "CameraWriter", Writer)
    backend = MockVideoBackend()
    session = await backend.connect("room", "caller", "video")
    frame = VideoFrame(bytes(range(24)), "raw_rgb24", 4, 2)
    with VirtualCamera(width=4, height=2) as camera:
        backend.on_video_received(camera.on_video_received)
        assert camera.device == "RoomKit Camera"
        with pytest.raises(ValueError):
            camera.send(VideoFrame(b"", "raw_rgb24", 4, 2))
        await backend.simulate_video_received(session, frame)
        camera.write(frame)
        assert camera.frames_dropped == 1
    await backend.simulate_video_received(session, frame)
    await backend.close()
    assert sent == [frame.data, frame.data]
    with pytest.raises(DevicesError):
        camera.send(frame)


@pytest.mark.skipif(
    sys.platform not in {"darwin", "win32"} or os.environ.get("ROOMKIT_CAMERA_LIVE") != "1",
    reason="needs the installed RoomKit extension and the native verifier",
)
async def test_installed_camera() -> None:
    root = Path(__file__).resolve().parents[1] / "target" / "camera"
    command = (
        [str(root / "VerifyCamera"), "--verify", "--feed"]
        if sys.platform == "darwin"
        else [str(root / "VerifyCamera.exe"), "--live"]
    )
    backend = MockVideoBackend()
    session = await backend.connect("room", "caller", "video")
    frames = [
        VideoFrame(color * (640 * 360), "raw_rgb24", 640, 360)
        for color in (b"\xff\0\0", b"\0\0\xff")
    ]
    with VirtualCamera(width=640, height=360) as camera:
        backend.on_video_received(camera.on_video_received)
        with pytest.raises(DevicesError, match="writer"):
            VirtualCamera(width=640, height=360).start()
        reader = subprocess.Popen(command)
        try:
            start = time.monotonic()
            while reader.poll() is None and time.monotonic() - start < 12:
                color = int((time.monotonic() - start) * 2) % 2
                await backend.simulate_video_received(session, frames[color])
                camera.sleep_until_next_frame()
            assert reader.wait(timeout=1) == 0
        finally:
            if reader.poll() is None:
                reader.kill()
                reader.wait()
    await backend.close()
    if sys.platform == "darwin":
        subprocess.run([str(root / "VerifyCamera"), "--verify"], check=True, timeout=10)
