"""The Python surface: types, validation and lifecycle — no permission or sound needed."""

from __future__ import annotations

import asyncio
import time

import pytest

import roomkit_devices as rd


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
        assert frame.sample_rate == 16000
        assert frame.channels == 1
        assert frame.frames == 160
        assert len(frame.data) == 320
        assert frame.data == bytes(320)
        assert abs(frame.timestamp_ns - time.monotonic_ns()) < 5_000_000_000
    with pytest.raises(EOFError):
        while capture.read(timeout=0.1) is not None:
            pass


def test_restarts_after_stop() -> None:
    capture = rd.AppAudioCapture(bundle_ids=["invalid.roomkit.absent"])
    capture.start()
    with pytest.raises(rd.DevicesError):
        capture.start()
    capture.stop()
    capture.start()
    assert capture.running
    capture.stop()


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
