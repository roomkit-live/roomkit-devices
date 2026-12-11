"""CallAudioBackend, the RoomKit backend, against fake devices: no driver, no permission."""

from __future__ import annotations

import asyncio
import queue
import threading
import time
from collections.abc import AsyncIterator, Callable
from types import SimpleNamespace
from typing import Any

import numpy as np
import pytest

pytest.importorskip("roomkit")

from roomkit.voice.audio_frame import AudioFrame  # noqa: E402
from roomkit.voice.base import AudioChunk, VoiceCapability, VoiceSession  # noqa: E402
from roomkit.voice.capture.base import AudioCaptureSource  # noqa: E402

from roomkit_devices import DevicesError, call  # noqa: E402

RATE = 16000
FRAME = RATE * 20 // 1000  # samples per 20 ms frame


class FakeCapture:
    """The call application: frames the test hands it."""

    def __init__(self, **config: Any) -> None:
        self.config = config
        self.frames: queue.Queue[SimpleNamespace] = queue.Queue()
        self.stopped = False

    def start(self) -> None:
        pass

    def read(self, timeout: float | None = None) -> SimpleNamespace | None:
        if self.stopped and self.frames.empty():
            raise EOFError
        try:
            return self.frames.get(timeout=timeout)
        except queue.Empty:
            return None

    def stop(self) -> None:
        self.stopped = True

    def play(self, value: int) -> None:
        self.frames.put(
            SimpleNamespace(
                data=pcm(value),
                audio_source="application_output",
                timestamp_ns=time.monotonic_ns(),
            )
        )


class FakeMicrophone:
    """RoomKit Microphone, playing what is written in real time."""

    def __init__(self, *, buffer_ms: int, passthrough: bool | str) -> None:
        self.passthrough = passthrough
        self.writes: list[tuple[bytes, int, int]] = []
        self.flushes = 0
        self.clears = 0
        self.stopped = False
        self.write_delay = 0.0
        self.underruns = 0
        self._ends_at = 0.0
        self._lock = threading.Lock()

    def start(self) -> None:
        pass

    def write(self, data: bytes, sample_rate: int, channels: int = 1) -> None:
        time.sleep(self.write_delay)
        with self._lock:
            self.writes.append((data, sample_rate, channels))
            seconds = len(data) / 2 / channels / sample_rate
            self._ends_at = max(self._ends_at, time.monotonic()) + seconds

    def flush(self) -> None:
        self.flushes += 1

    def clear(self) -> None:
        with self._lock:
            self.clears += 1
            self._ends_at = 0.0

    def stop(self) -> None:
        self.stopped = True

    @property
    def queued_ms(self) -> float:
        with self._lock:
            return max(0.0, self._ends_at - time.monotonic()) * 1000


class FakeMonitor:
    """The person's output: what it was given to play."""

    fail: Exception | None = None

    def __init__(self, device: object, sample_rate: int) -> None:
        if FakeMonitor.fail is not None:
            raise FakeMonitor.fail
        self.device, self.sample_rate = device, sample_rate
        self.writes: list[bytes] = []
        self.clears = 0
        self.closed = False

    def write(self, data: bytes, sample_rate: int, channels: int) -> None:
        self.writes.append(data)

    def clear(self) -> None:
        self.clears += 1

    def close(self) -> None:
        self.closed = True


class FakeMicSource(AudioCaptureSource):
    """The person's microphone: frames the test dispatches."""

    def __init__(self) -> None:
        super().__init__(sample_rate=RATE, channels=1, sample_width=2, block_duration_ms=20)
        self.running = False

    def start(self) -> None:
        self.running = True

    def stop(self) -> None:
        self.running = False

    def speak(self, value: int) -> None:
        self._dispatch(AudioFrame(data=pcm(value), sample_rate=RATE))


def pcm(value: int, samples: int = FRAME) -> bytes:
    return np.full(samples, value, dtype=np.int16).tobytes()


async def until(condition: Callable[[], bool], timeout: float = 2.0) -> None:
    deadline = time.monotonic() + timeout
    while not condition():
        if time.monotonic() > deadline:
            raise AssertionError("timed out")
        await asyncio.sleep(0.005)


@pytest.fixture
def devices(monkeypatch: pytest.MonkeyPatch) -> SimpleNamespace:
    made = SimpleNamespace(capture=None, microphone=None, monitor=None)

    def capture(**config: Any) -> FakeCapture:
        made.capture = fake = FakeCapture(**config)
        return fake

    def microphone(**config: Any) -> FakeMicrophone:
        made.microphone = fake = FakeMicrophone(**config)
        return fake

    def monitor(device: object, sample_rate: int) -> FakeMonitor:
        made.monitor = fake = FakeMonitor(device, sample_rate)
        return fake

    monkeypatch.setattr(call, "AppAudioCapture", capture)
    monkeypatch.setattr(call, "VirtualMicrophone", microphone)
    monkeypatch.setattr(call, "_Monitor", monitor)
    monkeypatch.setattr(FakeMonitor, "fail", None)
    return made


@pytest.fixture
def source() -> FakeMicSource:
    return FakeMicSource()


def backend(source: FakeMicSource, **options: Any) -> call.CallAudioBackend:
    return call.CallAudioBackend(
        app_bundle_ids=["us.zoom.xos"], mic_source=source, output_sample_rate=24000, **options
    )


async def listening(
    source: FakeMicSource, **options: Any
) -> tuple[call.CallAudioBackend, VoiceSession, list[AudioFrame]]:
    heard: list[AudioFrame] = []
    b = backend(source, **options)
    b.on_audio_received(lambda _session, frame: heard.append(frame))
    session = await b.connect("room", "local-user", "voice")
    await b.start_listening(session)
    return b, session, heard


def speech(*values: int, delay: float = 0.0) -> AsyncIterator[AudioChunk]:
    async def chunks() -> AsyncIterator[AudioChunk]:
        for value in values:
            if delay:
                await asyncio.sleep(delay)
            yield AudioChunk(data=pcm(value, 240), sample_rate=24000)  # 10 ms

    return chunks()


def test_hears_without_echo_and_can_be_interrupted(source: FakeMicSource) -> None:
    caps = backend(source).capabilities
    assert VoiceCapability.NATIVE_AEC in caps
    assert VoiceCapability.INTERRUPTION in caps
    assert backend(source).auto_connect is False


def test_needs_the_call_application(source: FakeMicSource) -> None:
    with pytest.raises(ValueError):
        call.CallAudioBackend(app_bundle_ids=[], mic_source=source)


async def test_hears_the_call_and_the_person_mixed(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, heard = await listening(source)
    assert devices.capture.config["bundle_ids"] == ["us.zoom.xos"]
    assert devices.microphone.passthrough is True
    source.speak(1000)
    devices.capture.play(2000)
    await until(lambda: len(heard) == 1)
    assert np.all(np.frombuffer(heard[0].data, dtype=np.int16) == 3000)
    # The call alone when the person is silent.
    devices.capture.play(500)
    await until(lambda: len(heard) == 2)
    assert np.all(np.frombuffer(heard[1].data, dtype=np.int16) == 500)
    await b.disconnect(session)


async def test_mixing_clips_instead_of_wrapping(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, heard = await listening(source)
    source.speak(30000)
    devices.capture.play(30000)
    await until(lambda: len(heard) == 1)
    assert np.all(np.frombuffer(heard[0].data, dtype=np.int16) == 32767)
    await b.disconnect(session)


async def test_realtime_exposes_both_inputs_before_its_transport_mix(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b = backend(source)
    raw: list[AudioFrame] = []
    mixed: list[AudioFrame] = []
    b.on_input_frame(lambda _, frame: raw.append(frame))
    b.on_audio_received(lambda _, frame: mixed.append(frame))
    session = await b.connect("room", "user", "voice")
    await b.accept(session, None)
    try:
        devices.capture.play(500)
        await until(lambda: len(mixed) == 1)
        source.speak(1200)
        await until(lambda: len(raw) == 2)  # microphone runs even without a new app frame
        devices.capture.play(-1200)  # overlap cancels completely in the mix
        await until(lambda: len(mixed) == 2)
        assert [(f.metadata["audio_source"], f.data) for f in raw] == [
            ("application_output", pcm(500)),
            ("local_microphone", pcm(1200)),
            ("application_output", pcm(-1200)),
        ]
        assert all(f.metadata["audio_direction"] == "inbound" for f in raw)
        assert raw[0].metadata["app_bundle_ids"] == ["us.zoom.xos"]
        assert mixed[-1].data == pcm(0)
        assert mixed[-1].metadata["audio_source"] == "mixed"
        b.set_input_muted(session, True)
        source.speak(1000)
        devices.capture.play(2000)
        await until(lambda: len(mixed) == 3)
        assert [f.data for f in raw[3:]] == [pcm(0), pcm(2000)]
        b.set_input_gated(session, True)
        source.speak(300)
        b.set_input_gated(session, False)
        await asyncio.sleep(0)
        assert len(raw) == 5
        source.speak(400)  # already queued on the event loop when the observer leaves
        b.on_input_frame(None)
        devices.capture.play(100)
        await until(lambda: len(mixed) == 4)
        assert len(raw) == 5
    finally:
        await b.close()


async def test_split_inputs_keep_their_source_clock_mute_and_direction(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b = backend(source)
    heard: list[tuple[VoiceSession, AudioFrame]] = []
    b.on_audio_received(lambda session, frame: heard.append((session, frame)))
    mic, app = await b.connect_inputs(
        "room",
        "me",
        "voice",
        application_participant_id="meeting",
        metadata={"audio_source": "spoofed"},
    )
    assert mic.metadata["audio_source"] == "local_microphone"
    assert mic.metadata["audio_direction"] == "bidirectional"
    assert mic.metadata["audio_outputs"] == ["virtual_microphone", "local_monitor"]
    assert app.metadata["audio_source"] == "application_output"
    assert app.metadata["audio_direction"] == "inbound"
    assert app.metadata["audio_outputs"] == []
    assert app.metadata["app_bundle_ids"] == ["us.zoom.xos"]
    await b.start_listening(mic)

    devices.capture.play(4000)  # the colleague is the first person to speak
    await until(lambda: len(heard) == 1)
    assert heard[0][0] is app
    source.speak(1200)  # local capture also runs when the application produces no frames
    await until(lambda: len(heard) == 2)
    source.speak(900)
    devices.capture.play(2000)
    await until(lambda: len(heard) == 4)
    assert [f.data for s, f in heard if s is mic] == [pcm(1200), pcm(900)]
    assert [f.data for s, f in heard if s is app] == [pcm(4000), pcm(2000)]
    for s, frame in heard:
        assert frame.metadata["audio_source"] == s.metadata["audio_source"]
        assert frame.metadata["audio_direction"] == "inbound"

    b.set_input_muted(mic, True)
    source.speak(700)
    devices.capture.play(500)
    await until(lambda: len(heard) == 6)
    assert {s.id: f.data for s, f in heard[4:]} == {mic.id: pcm(0), app.id: pcm(500)}
    await b.send_audio(app, pcm(1))
    await b.send_audio(mic, pcm(2))
    assert [data for data, *_ in devices.microphone.writes] == [pcm(2)]
    await b.disconnect(app)
    assert devices.capture.stopped and devices.microphone.stopped
    assert b.list_sessions("room") == []
    assert mic.state == app.state == "ended"
    again = await b.connect("room", "user", "voice")
    assert again.metadata["audio_source"] == "mixed"
    await b.close()


async def test_muted_the_person_is_left_out_the_call_still_heard(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, heard = await listening(source)
    b.set_input_muted(session, True)
    source.speak(1000)
    devices.capture.play(100)
    await until(lambda: len(heard) == 1)
    assert np.all(np.frombuffer(heard[0].data, dtype=np.int16) == 100)
    b.set_input_muted(session, False)
    source.speak(1000)
    devices.capture.play(100)
    await until(lambda: len(heard) == 2)
    assert np.all(np.frombuffer(heard[1].data, dtype=np.int16) == 1100)
    await b.disconnect(session)


async def test_unmuting_discards_voice_buffered_before_and_during_mute(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, heard = await listening(source)
    source.speak(1000)
    b.set_input_muted(session, True)
    source.speak(2000)
    b.set_input_muted(session, False)
    source.speak(3000)
    devices.capture.play(100)
    await until(lambda: len(heard) == 1)
    assert heard[0].data == pcm(3100)
    await b.disconnect(session)


async def test_a_reply_returns_once_the_call_has_heard_it(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, _ = await listening(source)
    started = time.monotonic()
    await b.send_audio(session, speech(1, 2, 3, 4, 5))  # 50 ms
    assert time.monotonic() - started >= 0.045
    assert [w[0] for w in devices.microphone.writes] == [pcm(v, 240) for v in (1, 2, 3, 4, 5)]
    assert devices.microphone.writes[0][1:] == (24000, 1)
    assert devices.microphone.flushes == 1
    assert not b.is_playing(session)
    await b.disconnect(session)


async def test_raw_bytes_play_at_the_output_rate(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, _ = await listening(source)
    await b.send_audio(session, pcm(7, 240))
    assert devices.microphone.writes == [(pcm(7, 240), 24000, 1)]
    await b.disconnect(session)


async def test_an_interruption_silences_the_reply_at_once(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, _ = await listening(source)
    reply = asyncio.create_task(b.send_audio(session, speech(*range(1, 50), delay=0.01)))
    await until(lambda: len(devices.microphone.writes) >= 2)
    assert b.is_playing(session)
    assert await b.cancel_audio(session) is True
    await asyncio.wait_for(reply, 1)
    written = len(devices.microphone.writes)
    assert devices.microphone.clears >= 1
    assert not b.is_playing(session)
    await asyncio.sleep(0.05)
    assert len(devices.microphone.writes) == written  # nothing after the cut
    await b.disconnect(session)


async def test_a_tts_failure_reaches_the_caller(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, _ = await listening(source)

    async def failing() -> AsyncIterator[AudioChunk]:
        yield AudioChunk(data=pcm(1, 240), sample_rate=24000)
        raise RuntimeError("TTS went away")

    with pytest.raises(RuntimeError, match="TTS went away"):
        await b.send_audio(session, failing())
    assert not b.is_playing(session)
    await b.disconnect(session)


async def test_realtime_queues_in_order_and_an_interruption_drops_the_rest(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b = backend(source)
    session = await b.connect("room", "local-user", "voice")
    await b.accept(session, None)
    devices.microphone.write_delay = 0.03
    for value in range(1, 6):
        await b.send_audio(session, pcm(value, 240))  # returns at once
    assert b.is_playing(session)
    await until(lambda: len(devices.microphone.writes) >= 2)
    b.interrupt(session)
    await asyncio.sleep(0.15)
    values = [np.frombuffer(w[0], dtype=np.int16)[0] for w in devices.microphone.writes]
    assert values == sorted(values) and len(values) < 5
    assert devices.microphone.clears >= 1
    # The next response plays.
    await b.send_audio(session, pcm(9, 240))
    b.end_of_response(session)
    await until(lambda: devices.microphone.flushes >= 1)
    assert np.frombuffer(devices.microphone.writes[-1][0], dtype=np.int16)[0] == 9
    await b.disconnect(session)


async def test_disconnecting_closes_every_device(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, _ = await listening(source)
    assert source.running is False  # a shared source is the caller's to start
    await b.disconnect(session)
    assert devices.capture.stopped
    assert devices.microphone.stopped
    assert b.microphone is None
    assert b.get_session(session.id) is None


async def test_one_session_at_a_time(devices: SimpleNamespace, source: FakeMicSource) -> None:
    b, session, _ = await listening(source)
    other = await b.connect("room", "someone", "voice")
    with pytest.raises(RuntimeError):
        await b.start_listening(other)
    await b.disconnect(session)


@pytest.mark.parametrize("realtime", [False, True])
async def test_only_the_listening_session_controls_the_output(
    devices: SimpleNamespace, source: FakeMicSource, realtime: bool
) -> None:
    b = backend(source)
    active = await b.connect("room", "first", "voice")
    if realtime:
        await b.accept(active, None)
    else:
        await b.start_listening(active)
    other = await b.connect("other-room", "second", "voice")
    with pytest.raises(RuntimeError):
        await b.accept(other, None)
    with pytest.raises(RuntimeError):
        await b.send_audio(other, pcm(1))
    b.end_of_response(other)
    b.interrupt(other)
    assert not await b.cancel_audio(other)
    assert not b.is_playing(other)
    await b.disconnect(other)
    await b.send_audio(active, pcm(2) if realtime else speech(2))
    await until(lambda: len(devices.microphone.writes) == 1)
    assert devices.microphone.clears == devices.monitor.clears == 0
    assert devices.microphone.flushes == int(not realtime)
    await b.disconnect(active)


async def test_realtime_then_voicechannel_plays_the_next_sessions_stream(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b = backend(source)
    first = await b.connect("room", "person", "voice")
    await b.accept(first, None)
    await b.disconnect(first)
    second = await b.connect("room", "person", "voice")
    await b.start_listening(second)
    await b.send_audio(second, speech(8, 9))
    assert [data for data, _, _ in devices.microphone.writes] == [pcm(8, 240), pcm(9, 240)]
    assert devices.microphone.flushes == 1
    await b.disconnect(second)


async def test_cancel_during_device_open_closes_everything_before_reuse(
    devices: SimpleNamespace, source: FakeMicSource, monkeypatch: pytest.MonkeyPatch
) -> None:
    entered, release = threading.Event(), threading.Event()

    def slow_start(self: FakeMicrophone) -> None:
        entered.set()
        assert release.wait(3)

    monkeypatch.setattr(FakeMicrophone, "start", slow_start)
    b = backend(source)
    first = await b.connect("room", "person", "voice")
    opening = asyncio.create_task(b.accept(first, None))
    assert await asyncio.to_thread(entered.wait, 2)
    opening.cancel()
    closing = asyncio.create_task(b.disconnect(first))
    await asyncio.sleep(0)
    assert not closing.done()
    release.set()
    with pytest.raises(asyncio.CancelledError):
        await opening
    await closing
    assert devices.capture.stopped and devices.microphone.stopped and devices.monitor.closed
    assert b.microphone is None
    second = await b.connect("room", "person", "voice")
    await b.start_listening(second)
    await b.send_audio(second, speech(7))
    assert len(devices.microphone.writes) == 1
    await b.disconnect(second)


async def test_realtime_output_recovers_after_one_write_fails(
    devices: SimpleNamespace,
    source: FakeMicSource,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    b = backend(source)
    session = await b.connect("room", "person", "voice")
    await b.accept(session, None)
    write = devices.microphone.write

    def fail_once(data: bytes, sample_rate: int, channels: int) -> None:
        if data == pcm(1):
            raise DevicesError("interrupted device")
        write(data, sample_rate, channels)

    monkeypatch.setattr(devices.microphone, "write", fail_once)
    await b.send_audio(session, pcm(1))
    await b.send_audio(session, pcm(2))
    b.end_of_response(session)
    await until(lambda: devices.microphone.flushes == 1)
    assert "interrupted device" in caplog.text
    assert devices.microphone.writes == [(pcm(2), 24000, 1)]
    await b.disconnect(session)


async def test_interrupt_wakes_a_producer_waiting_for_outbox_space(
    devices: SimpleNamespace, source: FakeMicSource, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(call, "_OUTBOX_CHUNKS", 1)
    entered, release = threading.Event(), threading.Event()
    b = backend(source)
    session = await b.connect("room", "person", "voice")
    await b.accept(session, None)
    write = devices.microphone.write

    def slow_write(data: bytes, sample_rate: int, channels: int) -> None:
        entered.set()
        assert release.wait(3)
        write(data, sample_rate, channels)

    monkeypatch.setattr(devices.microphone, "write", slow_write)
    await b.send_audio(session, pcm(1))
    assert await asyncio.to_thread(entered.wait, 2)
    assert b.is_playing(session)
    await b.send_audio(session, pcm(2))
    waiting = asyncio.create_task(b.send_audio(session, pcm(3)))
    await asyncio.sleep(0)
    assert not waiting.done()
    b.interrupt(session)
    await asyncio.wait_for(waiting, 1)
    release.set()
    await b.send_audio(session, pcm(4))
    b.end_of_response(session)
    await until(lambda: devices.microphone.flushes == 1)
    assert [data for data, _, _ in devices.microphone.writes] == [pcm(1), pcm(4)]
    await b.disconnect(session)


async def test_a_reply_with_gaps_is_reported(
    devices: SimpleNamespace, source: FakeMicSource, caplog: pytest.LogCaptureFixture
) -> None:
    b, session, _ = await listening(source)

    async def slow() -> AsyncIterator[AudioChunk]:
        yield AudioChunk(data=pcm(1, 240), sample_rate=24000)
        devices.microphone.underruns += 2  # the TTS fell behind: the call heard silence
        yield AudioChunk(data=pcm(2, 240), sample_rate=24000)

    await b.send_audio(session, slow())
    assert "ran dry 2 time(s)" in caplog.text
    caplog.clear()
    await b.send_audio(session, speech(1, 2))
    assert "ran dry" not in caplog.text
    await b.disconnect(session)


async def test_the_person_hears_what_the_call_hears(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, _ = await listening(source)
    assert devices.monitor.device is True and devices.monitor.sample_rate == 24000
    await b.send_audio(session, speech(1, 2, 3))
    assert devices.monitor.writes == [w[0] for w in devices.microphone.writes]
    reply = asyncio.create_task(b.send_audio(session, speech(*range(1, 50), delay=0.01)))
    await until(lambda: len(devices.monitor.writes) >= 5)
    await b.cancel_audio(session)
    await asyncio.wait_for(reply, 1)
    assert devices.monitor.clears >= 1  # silent here too
    await b.disconnect(session)
    assert devices.monitor.closed


async def test_without_a_monitor_only_the_call_hears(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    b, session, _ = await listening(source, monitor=False)
    await b.send_audio(session, speech(1))
    assert devices.monitor is None and len(devices.microphone.writes) == 1
    await b.disconnect(session)


async def test_an_output_that_cannot_open_leaves_the_call_hearing(
    devices: SimpleNamespace, source: FakeMicSource
) -> None:
    FakeMonitor.fail = RuntimeError("no such device")
    b, session, _ = await listening(source, monitor=7)
    await b.send_audio(session, speech(1))
    assert len(devices.microphone.writes) == 1
    await b.disconnect(session)


def test_the_monitor_plays_what_it_is_given_then_silence() -> None:
    monitor = call._Monitor.__new__(call._Monitor)  # no output opened
    monitor._rate, monitor._pending, monitor._lock = 24000, bytearray(), threading.Lock()
    monitor.write(pcm(100, 480), 48000, 1)  # 10 ms at 48 kHz: 240 samples here
    assert monitor.queued_ms == pytest.approx(10)
    monitor.write(np.full(480, 50, dtype=np.int16).tobytes(), 24000, 2)  # stereo, mixed down
    out = bytearray(1000 * 2)
    monitor._play(out, 1000, None, None)
    played = np.frombuffer(bytes(out), dtype=np.int16)
    assert np.all(played[:240] == 100) and np.all(played[240:480] == 50)
    assert np.all(played[480:] == 0) and monitor.queued_ms == 0
    monitor.write(pcm(1), 24000, 1)
    monitor.clear()
    assert monitor.queued_ms == 0


async def test_a_reader_behind_loses_no_word_of_the_person(
    devices: SimpleNamespace, source: FakeMicSource, caplog: pytest.LogCaptureFixture
) -> None:
    b, session, heard = await listening(source)
    for value in range(1, 11):  # 200 ms of voice while the reader is held up
        source.speak(value)
    for _ in range(10):
        devices.capture.play(0)
    await until(lambda: len(heard) == 10)
    voice = [int(np.frombuffer(f.data, dtype=np.int16)[0]) for f in heard]
    assert voice == list(range(1, 11))
    with caplog.at_level("INFO", logger="roomkit_devices.call"):
        await b.disconnect(session)
    assert "dropped" not in caplog.text  # nothing lost, nothing to report


async def test_latency_left_behind_is_trimmed_once_a_second(
    devices: SimpleNamespace, source: FakeMicSource, caplog: pytest.LogCaptureFixture
) -> None:
    b, session, heard = await listening(source)
    for _ in range(6):  # 120 ms queued ahead: a stall caught up, or a faster clock
        source.speak(1)
    for _ in range(call._MIC_TRIM_FRAMES):
        source.speak(1)
        devices.capture.play(0)
        await until(lambda: len(heard) > 0)
        heard.clear()
    with b._mic_lock:
        queued = len(b._mic_pending) // b._frame_bytes
    assert queued == 1  # the margin a late reader needs, no more
    with caplog.at_level("INFO", logger="roomkit_devices.call"):
        await b.disconnect(session)
    assert "100 ms of latency trimmed" in caplog.text
