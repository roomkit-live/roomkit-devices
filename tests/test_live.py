"""Exercise the active audio server. These tests play a quiet tone.

ROOMKIT_DEVICES_LIVE=1 uv run pytest tests/test_live.py -q
"""

from __future__ import annotations

import array
import json
import math
import os
import shutil
import subprocess
import sys
import time
import wave
from pathlib import Path

import pytest

import roomkit_devices as rd

_PLAYER = {
    "darwin": ["afplay"],
    "linux": ["paplay", "--latency-msec=30"],
    "win32": [
        # The Windows venv launcher spawns a child that owns the audio
        # session. Start the interpreter directly so Popen.pid owns it.
        getattr(sys, "_base_executable", sys.executable),
        "-c",
        "import sys, winsound; winsound.PlaySound(sys.argv[1], winsound.SND_FILENAME)",
    ],
}.get(sys.platform, [])

pytestmark = pytest.mark.skipif(
    os.environ.get("ROOMKIT_DEVICES_LIVE") != "1"
    or not _PLAYER
    or shutil.which(_PLAYER[0]) is None,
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
    if sys.platform == "darwin":
        assert rd.audio_capture_permission() == "granted"
    tone = tmp_path / "tone.wav"
    _tone(tone)
    # Start listening before the player exists.
    with rd.AppAudioCapture(system=True) as capture:
        player = subprocess.Popen([*_PLAYER, str(tone)])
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
        player = subprocess.Popen([*_PLAYER, str(tone)])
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
    if sys.platform == "darwin":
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


@pytest.mark.skipif(sys.platform not in {"linux", "win32"}, reason="uses per-process streams")
def test_filters_simultaneous_players_and_follows_their_exit(tmp_path: Path) -> None:
    tone, silence = tmp_path / "tone.wav", tmp_path / "silence.wav"
    _tone(tone, seconds=6)
    _tone(silence, seconds=6, hz=0)
    loud = subprocess.Popen([*_PLAYER, str(tone)])
    quiet = subprocess.Popen([*_PLAYER, str(silence)])
    try:
        with (
            rd.AudioCapture(pids=[loud.pid], channels=2) as selected,
            rd.AudioCapture(pids=[quiet.pid]) as other,
            rd.AudioCapture(system=True, exclude_pids=[loud.pid]) as system,
        ):
            deadline = time.monotonic() + 4
            while time.monotonic() < deadline:
                active = selected.read(0.5)
                silent = other.read(0.5)
                mixed = system.read(0.5)
                if active and silent and mixed and _rms(active.data) > 300:
                    assert active.channels == 2 and active.frames == 320
                    assert selected.matched_pids == [loud.pid]
                    assert other.matched_pids == [quiet.pid]
                    assert _rms(silent.data) < 2
                    assert loud.pid in system.matched_pids
                    # The excluded tone should be absent on an isolated test server.
                    if os.environ.get("ROOMKIT_DEVICES_ISOLATED") == "1":
                        assert _rms(mixed.data) < 2
                    break
            else:
                pytest.fail("did not hear the selected player")
            loud.terminate()
            loud.wait(timeout=3)
            deadline = time.monotonic() + 2
            while selected.matched_pids and time.monotonic() < deadline:
                time.sleep(0.02)
            assert selected.matched_pids == []
    finally:
        for player in (loud, quiet):
            player.terminate()
            player.wait(timeout=3)


@pytest.mark.skipif(sys.platform != "linux", reason="uses the PulseAudio cable")
def test_linux_virtual_microphone_carries_the_voice(tmp_path: Path) -> None:
    if not rd.virtual_microphone_installed() or shutil.which("parec") is None:
        pytest.skip("requires the RoomKit virtual microphone and parec")
    tone = tmp_path / "speech.wav"
    _tone(tone, seconds=0.6, rate=24000)
    with wave.open(str(tone), "rb") as source:
        voice = source.readframes(source.getnframes())
    recording = tmp_path / "heard.raw"
    with (
        rd.VirtualMicrophone(buffer_ms=100) as mic,
        recording.open("wb") as out,
        subprocess.Popen(
            [
                "parec",
                "--device=roomkit_microphone",
                "--raw",
                "--format=s16le",
                "--channels=1",
                "--rate=48000",
                "--latency-msec=20",
            ],
            stdout=out,
        ) as reader,
    ):
        try:
            deadline = time.monotonic() + 3
            while reader.pid not in {a.pid for a in rd.list_virtual_microphone_apps()}:
                assert reader.poll() is None and time.monotonic() < deadline
                time.sleep(0.02)
            mic.write(voice, 24000)
            mic.flush()
            time.sleep(0.35)
        finally:
            reader.terminate()
    assert _rms(recording.read_bytes()) > 300


@pytest.mark.skipif(
    sys.platform != "linux" or os.environ.get("ROOMKIT_DEVICES_ISOLATED") != "1",
    reason="changes stream volumes on an isolated PulseAudio server",
)
def test_linux_ducking_respects_exclusions_and_manual_volume(tmp_path: Path) -> None:
    def volume(pid: int, *, starting: bool = False) -> tuple[str, int]:
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            data = subprocess.check_output(["pactl", "--format=json", "list", "sink-inputs"])
            for stream in json.loads(data):
                if stream["properties"].get("application.process.id") == str(pid):
                    channel = next(iter(stream["volume"].values()))
                    value = int(channel["value"])
                    # PipeWire can publish a new stream before its initial
                    # volume is set. Only wait for this on the baseline read.
                    if starting and (stream["corked"] or value == 0):
                        continue
                    return str(stream["index"]), value
            time.sleep(0.02)
        pytest.fail(f"no playback stream for {pid}")

    tone = tmp_path / "tone.wav"
    _tone(tone, seconds=8)
    player = subprocess.Popen([*_PLAYER, str(tone)])
    excluded = subprocess.Popen([*_PLAYER, str(tone)])
    ducker = rd.OutputDucker(exclude_pids=[excluded.pid], fade_ms=50)
    try:
        index, original = volume(player.pid, starting=True)
        _, untouched = volume(excluded.pid, starting=True)
        ducker.duck()
        time.sleep(0.3)
        assert 0 < volume(player.pid)[1] < original
        assert volume(excluded.pid)[1] == untouched
        ducker.restore()
        assert volume(player.pid)[1] == pytest.approx(original, abs=1)
        ducker.duck()
        time.sleep(0.3)
        subprocess.run(["pactl", "set-sink-input-volume", index, "33%"], check=True)
        manual = volume(player.pid)[1]
        ducker.close()
        assert volume(player.pid)[1] == manual
        subprocess.run(["pactl", "set-sink-input-volume", index, str(original)], check=True)
    finally:
        ducker.close()
        for process in (player, excluded):
            process.terminate()
            process.wait(timeout=3)
