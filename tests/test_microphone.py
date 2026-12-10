"""RoomKit Microphone, through the Python API.

The tests that play need the driver (`scripts/driver.sh install`); without it, the one that
checks the refusal runs instead.
"""

from __future__ import annotations

import os
import subprocess
import sys
import threading
import time

import pytest

import roomkit_devices as rd

installed = rd.virtual_microphone_installed()
needs_driver = pytest.mark.skipif(not installed, reason="RoomKit audio driver not installed")


def silence(ms: int, rate: int = 16000) -> bytes:
    return b"\x00\x00" * (rate * ms // 1000)


@pytest.mark.parametrize("buffer_ms", [0, 5, 20_000])
def test_rejects_a_buffer_out_of_range(buffer_ms: int) -> None:
    with pytest.raises(ValueError):
        rd.VirtualMicrophone(buffer_ms=buffer_ms)


def test_writing_before_start_is_an_error() -> None:
    with pytest.raises(rd.DevicesError):
        rd.VirtualMicrophone().write(silence(20), 16000)


@pytest.mark.skipif(installed, reason="the driver is installed")
def test_refuses_to_start_without_the_driver() -> None:
    with pytest.raises(rd.NotInstalledError):
        rd.VirtualMicrophone().start()


@needs_driver
def test_queues_and_plays_at_speaking_speed() -> None:
    with rd.VirtualMicrophone(buffer_ms=200) as mic:
        assert mic.device_format == (48000, 1)
        started = time.monotonic()
        for _ in range(25):  # 500 ms of audio, 300 ms more than the buffer holds
            mic.write(silence(20), 16000)
        mic.flush()
        assert time.monotonic() - started > 0.2  # write waited for room
        assert 0 < mic.queued_ms <= 260
        time.sleep(mic.queued_ms / 1000 + 0.1)
        assert mic.queued_ms == 0


@needs_driver
def test_clear_drops_what_is_queued_and_frees_a_waiting_write() -> None:
    with rd.VirtualMicrophone(buffer_ms=100) as mic:
        done = threading.Event()

        def speak() -> None:
            mic.write(silence(2000), 16000)  # far more than the buffer: waits
            done.set()

        writer = threading.Thread(target=speak)
        writer.start()
        time.sleep(0.2)
        assert not done.is_set()
        mic.clear()
        assert done.wait(1)
        writer.join()
        time.sleep(0.05)  # the device drops the queue on its next cycle
        assert mic.queued_ms == 0


@needs_driver
def test_rejects_partial_samples_and_frames() -> None:
    with rd.VirtualMicrophone() as mic:
        with pytest.raises(ValueError):
            mic.write(b"\x00\x00\x00", 16000)
        with pytest.raises(ValueError):
            mic.write(b"\x00\x00" * 3, 16000, channels=2)
        with pytest.raises(ValueError):
            mic.write(silence(20), 4000)


@needs_driver
def test_a_stopped_microphone_refuses_writes() -> None:
    mic = rd.VirtualMicrophone()
    mic.start()
    mic.stop()
    assert not mic.running
    with pytest.raises(EOFError):
        mic.write(silence(20), 16000)
    mic.stop()  # idempotent


@pytest.mark.parametrize("passthrough", [123, 1.5])
def test_passthrough_is_a_flag_or_a_uid(passthrough: object) -> None:
    with pytest.raises(ValueError):
        rd.VirtualMicrophone(passthrough=passthrough)  # type: ignore[arg-type]


def test_input_devices_leave_roomkit_out() -> None:
    devices = rd.list_input_devices()
    assert all("roomkit" not in d.uid.lower() for d in devices)
    assert sum(d.is_default for d in devices) <= 1


@needs_driver
def test_an_unknown_input_is_refused() -> None:
    with pytest.raises(ValueError):
        rd.VirtualMicrophone(passthrough="no.such.device").start()


@needs_driver
@pytest.mark.skipif(
    not any(d.is_default for d in rd.list_input_devices()), reason="no default input"
)
def test_relays_the_default_input_and_mutes_it_alone() -> None:
    with rd.VirtualMicrophone(passthrough=True) as mic:
        default = next(d for d in rd.list_input_devices() if d.is_default)
        assert mic.passthrough_device == default.name
        assert not mic.passthrough_muted
        mic.passthrough_muted = True
        assert mic.passthrough_muted
        mic.write(silence(100), 16000)  # the assistant still speaks
        mic.flush()


@needs_driver
def test_without_passthrough_there_is_no_relay() -> None:
    with rd.VirtualMicrophone() as mic:
        assert mic.passthrough_device is None


@pytest.mark.skipif(installed, reason="the driver is installed")
def test_without_the_driver_no_app_can_record_from_it() -> None:
    assert rd.virtual_microphone_name() is None
    with pytest.raises(rd.NotInstalledError):
        rd.list_virtual_microphone_apps()


@needs_driver
def test_its_name_is_read_from_the_device() -> None:
    assert rd.virtual_microphone_name() == "RoomKit Microphone"  # the driver's (model.rs)


# Another process records from RoomKit Microphone, as a call does; this one is never listed.
_RECORDER = """
import sys
import sounddevice as sd
with sd.InputStream(device=sys.argv[1], channels=1, samplerate=48000):
    print("recording", flush=True)
    sys.stdin.read()
"""


@needs_driver
def test_lists_the_apps_recording_from_it() -> None:
    name = rd.virtual_microphone_name()
    assert name
    recorder = subprocess.Popen(
        [sys.executable, "-c", _RECORDER, name],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    )
    sd = pytest.importorskip("sounddevice")
    try:
        assert recorder.stdout is not None and recorder.stdout.readline() == "recording\n"
        own = sd.InputStream(device=name, channels=1, samplerate=48000)
        with own:
            pids = {app.pid for app in rd.list_virtual_microphone_apps()}
        assert recorder.pid in pids
        assert os.getpid() not in pids  # this process is no call
    finally:
        recorder.communicate("", timeout=10)
    time.sleep(0.2)
    assert recorder.pid not in {app.pid for app in rd.list_virtual_microphone_apps()}
