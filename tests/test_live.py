"""Real audio through a real tap: needs the System Audio Recording permission and speakers.

ROOMKIT_DEVICES_LIVE=1 uv run pytest tests/test_live.py -q
"""

from __future__ import annotations

import array
import math
import os
import shutil
import subprocess
import time
import wave
from pathlib import Path

import pytest

import roomkit_devices as rd

pytestmark = pytest.mark.skipif(
    os.environ.get("ROOMKIT_DEVICES_LIVE") != "1" or shutil.which("afplay") is None,
    reason="set ROOMKIT_DEVICES_LIVE=1 (needs the permission, plays a quiet tone)",
)


def _tone(path: Path, seconds: float = 3.0, rate: int = 48000, hz: float = 440.0) -> None:
    count = int(rate * seconds)
    samples = array.array(
        "h", (int(3000 * math.sin(2 * math.pi * hz * i / rate)) for i in range(count))
    )
    with wave.open(str(path), "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(rate)
        out.writeframes(samples.tobytes())


def _rms(data: bytes) -> float:
    samples = array.array("h", data)
    return math.sqrt(sum(s * s for s in samples) / max(len(samples), 1))


def test_hears_a_process_that_starts_after_the_capture(tmp_path: Path) -> None:
    assert rd.audio_capture_permission() == "granted"
    tone = tmp_path / "tone.wav"
    _tone(tone)
    # Everything but this process: afplay does not exist yet when the tap is created.
    with rd.AppAudioCapture(system=True) as capture:
        player = subprocess.Popen(["afplay", str(tone)])
        try:
            levels = []
            deadline = time.monotonic() + 2.5
            while time.monotonic() < deadline:
                frame = capture.read(timeout=0.5)
                if frame is not None:
                    levels.append(_rms(frame.data))
        finally:
            player.terminate()
            player.wait()
    assert max(levels) > 300, f"heard nothing: max rms {max(levels):.0f}"
