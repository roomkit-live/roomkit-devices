"""The Python surface, including lifecycle checks on native audio streams."""

from __future__ import annotations

import asyncio
import os
import sys
import threading
import time
from unittest.mock import Mock

import pytest

import roomkit_devices as rd

# Even an absent app opens a real Core Audio tap. On hosted Macs the permission
# preflight can report a grant while starting the tap still blocks.
needs_process_tap = pytest.mark.skipif(
    sys.platform == "darwin"
    and bool(os.environ.get("CI"))
    and (
        os.environ.get("ROOMKIT_DEVICES_LIVE") != "1" or rd.audio_capture_permission() != "granted"
    ),
    reason="macOS CI needs ROOMKIT_DEVICES_LIVE=1 and audio capture permission for process taps",
)


def test_lists_audio_processes() -> None:
    apps = rd.list_audio_apps()
    assert isinstance(apps, list)
    for app in apps:
        assert app.pid > 0
        assert app.app_pid > 0
        assert app.bundle_id is None or app.bundle_id
        assert isinstance(app.is_playing, bool)


def test_reports_the_permission() -> None:
    assert rd.audio_capture_permission() in {"granted", "denied", "not_determined", "unknown"}


@pytest.mark.parametrize(
    "kwargs",
    [
        {},  # nothing to capture
        {"bundle_ids": ["us.zoom.xos"], "channels": 3},
        {"bundle_ids": ["us.zoom.xos"], "frame_ms": 0},
        {"bundle_ids": ["us.zoom.xos"], "buffer_ms": 5},
        {"bundle_ids": ["us.zoom.xos"], "sample_rate": 100},
        {"system": True, "bundle_ids": ["us.zoom.xos"]},
        {"exclude_pids": [1]},
    ],
)
def test_refuses_impossible_configs(kwargs: dict[str, object]) -> None:
    with pytest.raises(ValueError):
        rd.AppAudioCapture(**kwargs)  # type: ignore[arg-type]


def test_read_before_start_is_an_error() -> None:
    capture = rd.AppAudioCapture(bundle_ids=["us.zoom.xos"])
    assert not capture.running
    with pytest.raises(rd.DevicesError):
        capture.read(0)
    capture.stop()  # harmless


def test_microphone_capture_validates_its_format_and_device() -> None:
    with pytest.raises(ValueError):
        rd.AudioCapture.microphone(channels=0)
    capture = rd.AudioCapture.microphone(device_uid="invalid.roomkit.absent")
    with pytest.raises(ValueError, match="no input device"):
        capture.start()
    assert not capture.running


@needs_process_tap
def test_runs_and_stops_on_an_absent_app() -> None:
    # An app that is not running: the capture starts, delivers silence on its own clock, and
    # stops cleanly. (Without the permission, every capture is this one.)
    capture = rd.AppAudioCapture(bundle_ids=["invalid.roomkit.absent"], frame_ms=10)
    with capture:
        assert capture.running
        assert capture.matched_pids == []
        rate, channels = capture.source_format
        assert rate > 0 and channels == 1
        frame = capture.read(timeout=2.0)
    assert not capture.running
    if frame is not None:  # some systems only clock a tap that has a process
        assert frame.audio_source == "application_output"
        assert frame.audio_direction == "inbound"
        assert frame.sample_rate == 16000
        assert frame.channels == 1
        assert frame.frames == 160
        assert len(frame.data) == 320
        assert frame.data == bytes(320)
        assert abs(frame.timestamp_ns - time.monotonic_ns()) < 5_000_000_000
    with pytest.raises(EOFError):
        while capture.read(timeout=0.1) is not None:
            pass


@needs_process_tap
def test_restarts_after_stop() -> None:
    capture = rd.AppAudioCapture(bundle_ids=["invalid.roomkit.absent"])
    capture.start()
    with pytest.raises(rd.DevicesError):
        capture.start()
    capture.stop()
    capture.start()
    assert capture.running
    capture.stop()


@needs_process_tap
async def test_async_frames_end_with_the_capture() -> None:
    capture = rd.AppAudioCapture(bundle_ids=["invalid.roomkit.absent"])
    capture.start()
    received = 0
    async with asyncio.timeout(5):
        async for _frame in rd.frames(capture):
            received += 1
            if received == 3:
                capture.stop()  # the frames already captured still come out, then the end
    assert received >= 3


async def test_full_async_queue_delivers_the_last_frame_then_eof() -> None:
    first, last = Mock(spec=rd.AudioFrame), Mock(spec=rd.AudioFrame)
    resume, eof = threading.Event(), threading.Event()
    reader_threads: list[threading.Thread] = []
    remaining = iter([first, last])

    def read(timeout: float) -> rd.AudioFrame:
        frame = next(remaining, None)
        if frame is None:
            reader_threads.append(threading.current_thread())
            eof.set()
            raise EOFError
        if frame is last:
            assert resume.wait(2)
        return frame

    capture = Mock(spec=rd.AppAudioCapture)
    capture.read.side_effect = read
    stream = rd.frames(capture, max_queued=1)
    async with asyncio.timeout(3):
        assert await anext(stream) is first
        resume.set()
        assert await asyncio.to_thread(eof.wait, 2)
        # The EOF callback must have been scheduled while the final frame is still queued.
        await asyncio.to_thread(reader_threads[0].join)
        assert await anext(stream) is last
        with pytest.raises(StopAsyncIteration):
            await anext(stream)


@pytest.mark.parametrize("kwargs", [{"level_db": 1.0}, {"level_db": -61.0}, {"fade_ms": 5001}])
def test_ducker_refuses_impossible_configs(kwargs: dict[str, object]) -> None:
    with pytest.raises(ValueError):
        rd.OutputDucker(**kwargs)  # type: ignore[arg-type]


def test_ducker_opens_nothing_until_it_ducks() -> None:
    ducker = rd.OutputDucker(level_db=-20.0, fade_ms=100, exclude_bundle_ids=["us.zoom.xos"])
    assert (ducker.level_db, ducker.fade_ms) == (-20.0, 100)
    assert not ducker.ducked
    assert ducker.output_device is None
    assert ducker.error is None
    assert ducker.underflows == 0
    ducker.restore()  # harmless
    ducker.close()
    assert not ducker.ducked
