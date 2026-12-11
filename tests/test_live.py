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
                    assert frame.audio_source == "system_output"
                    levels.append(_rms(frame.data))
        finally:
            player.terminate()
            player.wait()
    assert max(levels) > 300, f"heard nothing: max rms {max(levels):.0f}"


def test_microphone_and_playing_app_have_independent_frames(tmp_path: Path) -> None:
    devices = rd.list_input_devices()
    if not devices:
        pytest.skip("needs a local microphone")
    device = next((d for d in devices if d.is_default), devices[0])
    tone = tmp_path / "call.wav"
    _tone(tone, seconds=5)
    with rd.AudioCapture.microphone(device_uid=device.uid) as mic:
        player = subprocess.Popen(["afplay", str(tone)])
        try:
            with rd.AudioCapture(pids=[player.pid]) as app:
                deadline = time.monotonic() + 3
                while time.monotonic() < deadline:
                    remote = app.read(timeout=0.25)
                    if remote is not None and _rms(remote.data) > 300:
                        break
                else:
                    pytest.fail("the application capture did not hear its test tone")
                assert remote.audio_source == "application_output"
                # Both streams carry host-clock timestamps across the same period.
                deadline = time.monotonic() + 1
                while time.monotonic() < deadline:
                    local = mic.read(timeout=0.25)
                    if (
                        local is not None
                        and local.timestamp_ns >= remote.timestamp_ns - 20_000_000
                    ):
                        break
                else:
                    pytest.fail("the microphone did not deliver a contemporaneous frame")
                assert local.audio_source == "local_microphone"
                assert local.audio_direction == remote.audio_direction == "inbound"
                assert abs(local.timestamp_ns - remote.timestamp_ns) < 200_000_000
        finally:
            player.terminate()
            player.wait()
        # Closing the application capture leaves the mic running.
        assert mic.read(timeout=0.5) is not None


def test_ducks_and_restores_the_other_applications() -> None:
    # What can be checked without ears: the tap and the replay open on the default output,
    # and let go. Whether it sounds right: examples/duck.py, with music playing.
    assert rd.audio_capture_permission() == "granted"
    ducker = rd.OutputDucker(fade_ms=100)
    ducker.duck()
    try:
        assert ducker.ducked
        assert ducker.output_device
        ducker.duck()  # idempotent
        time.sleep(0.3)
        assert ducker.error is None
    finally:
        started = time.monotonic()
        ducker.restore()
    assert not ducker.ducked
    assert time.monotonic() - started < 1.0
