"""Join a call from this computer, as a RoomKit voice backend.

``CallAudioBackend`` serves both of RoomKit's voice modes (a ``VoiceChannel`` and a realtime
channel's transport):

- it hears what the call application plays (``AppAudioCapture``) and the local
  microphone, on separate VoiceChannel sessions with ``connect_inputs`` or as one mix;
- it speaks into RoomKit Microphone, where the person's own voice is relayed too
  (``VirtualMicrophone(passthrough=True)``), so the call hears them both;
- interrupted, it falls silent at once (``VirtualMicrophone.clear``).

The person hears the assistant too: its voice also plays on their output (``monitor``). In
headphones, the microphone never hears it: there is no echo of the assistant to cancel, and
the backend says so with ``NATIVE_AEC`` — no pipeline AEC, no half-duplex, no window after each
reply where speech is dropped. On speakers the microphone hears it, and the call's own audio:
wear headphones.

Needs ``roomkit`` with its ``local-audio`` extra (sounddevice, numpy).
"""

from __future__ import annotations

import asyncio
import logging
import threading
from collections import Counter
from collections.abc import AsyncIterator, Callable, Sequence
from dataclasses import replace
from typing import Any
from uuid import uuid4

import numpy as np
from roomkit.voice.audio_frame import AudioFrame
from roomkit.voice.backends.base import (
    AudioReceivedCallback,
    PlaybackErrors,
    SessionReadyCallback,
    TransportDisconnectCallback,
    VoiceBackend,
)
from roomkit.voice.base import (
    AudioChunk,
    BargeInCallback,
    VoiceCapability,
    VoiceSession,
    VoiceSessionState,
)
from roomkit.voice.capture.base import AudioCaptureSource, CaptureSubscription

from roomkit_devices._native import AppAudioCapture, DevicesError, VirtualMicrophone

logger = logging.getLogger("roomkit_devices.call")

# The microphone's samples a call frame may wait on: beyond, the oldest go. Room for the
# reader to fall behind (the GIL, a busy app) without losing a word of the person.
_MIC_BACKLOG_FRAMES = 25
# Every this many call frames (1 s), what the microphone kept beyond a frame of margin all
# along goes: the latency its clock drifting ahead, or a stall caught up, left behind.
_MIC_TRIM_FRAMES = 50
_READ_TIMEOUT_S = 0.1
_POLL_S = 0.02
_FLUSH = object()
# Backpressure a producer that gets this many chunks ahead of the playback worker.
_OUTBOX_CHUNKS = 64


class CallAudioBackend(VoiceBackend):
    """Hears a call application and the person, speaks into RoomKit Microphone.

    Args:
        app_bundle_ids: The call application to hear (``us.zoom.xos``, ``com.google.Chrome``…).
        input_sample_rate: Rate of the frames the channel receives.
        output_sample_rate: Rate of the raw bytes ``send_audio`` gets (a realtime provider's).
        block_duration_ms: Duration of each frame the channel receives.
        input_device: The person's microphone, as sounddevice names it (``None``: default).
        mic_source: A capture source already open on that microphone at ``input_sample_rate``,
            to share it rather than open the device again.
        passthrough: Relays the person's microphone into RoomKit Microphone: ``True`` (the
            default input), an input device's UID, or ``False`` — for a host that keeps its
            own relay open between sessions (a ``VirtualMicrophone(passthrough=True)``):
            RoomKit Microphone carries the sum of everything played into it.
        buffer_ms: How far the assistant's voice may be queued ahead of the call — what an
            interruption drops.
        monitor: Plays the assistant's voice on the person's output too, so they hear what
            the call hears: ``True`` (the default output), an output device as sounddevice
            names it, or ``False``.
    """

    def __init__(
        self,
        *,
        app_bundle_ids: Sequence[str],
        input_sample_rate: int = 16000,
        output_sample_rate: int = 24000,
        block_duration_ms: int = 20,
        input_device: int | str | None = None,
        mic_source: AudioCaptureSource | None = None,
        passthrough: bool | str = True,
        buffer_ms: int = 200,
        monitor: bool | int | str = True,
    ) -> None:
        if not app_bundle_ids:
            raise ValueError("name the call application to hear (app_bundle_ids)")
        if mic_source is not None and mic_source.sample_rate != input_sample_rate:
            raise ValueError(
                f"the microphone source runs at {mic_source.sample_rate} Hz, "
                f"the channel at {input_sample_rate} Hz"
            )
        self._app_bundle_ids = list(app_bundle_ids)
        self._input_rate = input_sample_rate
        self._output_rate = output_sample_rate
        self._block_ms = block_duration_ms
        self._input_device = input_device
        self._shared_mic = mic_source
        self._passthrough = passthrough
        self._buffer_ms = buffer_ms
        self._monitor_device = monitor

        self._sessions: dict[str, VoiceSession] = {}
        # A VoiceChannel binds both inputs before capture starts. Only the first plays replies.
        self._inputs: tuple[VoiceSession, VoiceSession] | None = None
        self._audio_callback: AudioReceivedCallback | None = None
        self._input_frame_callback: AudioReceivedCallback | None = None
        self._ready_callbacks: list[SessionReadyCallback] = []
        self._disconnect_callbacks: list[TransportDisconnectCallback] = []
        self._loop: asyncio.AbstractEventLoop | None = None
        self._lifecycle = asyncio.Lock()
        self._realtime_sessions: set[str] = set()
        self._muted: set[str] = set()
        self._gated: set[str] = set()

        # Hearing: one session at a time, the computer's.
        self._listening: VoiceSession | None = None
        self._capture: AppAudioCapture | None = None
        self._mic: AudioCaptureSource | None = None
        self._owns_mic = False
        self._mic_subscription: CaptureSubscription | None = None
        self._mic_pending = bytearray()
        self._mic_lock = threading.Lock()
        self._mic_low = 0  # the least the microphone kept since the last trim
        self._mic_frames = 0
        self._mic_lost = Counter[str]()  # bytes dropped and trimmed, frames without it
        self._reader: threading.Thread | None = None
        self._stop = threading.Event()

        # Speaking.
        self._microphone: VirtualMicrophone | None = None
        self._monitor: _Monitor | None = None
        self._generation = 0
        self._playing: set[str] = set()
        self._playback_tasks: dict[str, asyncio.Task[None]] = {}
        self._outbox: asyncio.Queue[tuple[int, object]] | None = None
        self._outbox_room = asyncio.Event()
        self._needs_flush = False
        self._writing_generation: int | None = None
        self._pump: asyncio.Task[None] | None = None

    # -- What the channel needs to know ---------------------------------------------------

    @property
    def name(self) -> str:
        return "Call"

    @property
    def capabilities(self) -> VoiceCapability:
        # The voice never reaches this backend's input: echo-free by construction.
        return VoiceCapability.INTERRUPTION | VoiceCapability.NATIVE_AEC

    @property
    def microphone(self) -> VirtualMicrophone | None:
        """RoomKit Microphone while a session listens: its passthrough mute, its counters."""
        return self._microphone

    # -- Sessions -------------------------------------------------------------------------

    def _mixed_route(self) -> dict[str, Any]:
        outputs = ["virtual_microphone"]
        if self._monitor_device is not False:
            outputs.append("local_monitor")
        return {
            "audio_source": "mixed",
            "audio_direction": "bidirectional",
            "audio_outputs": outputs,
            "app_bundle_ids": list(self._app_bundle_ids),
        }

    async def connect(
        self,
        room_id: str,
        participant_id: str,
        channel_id: str,
        *,
        metadata: dict[str, Any] | None = None,
    ) -> VoiceSession:
        session = VoiceSession(
            id=uuid4().hex,
            room_id=room_id,
            participant_id=participant_id,
            channel_id=channel_id,
            state=VoiceSessionState.ACTIVE,
            metadata={
                "input_sample_rate": self._input_rate,
                "output_sample_rate": self._output_rate,
                "backend": "call",
                **(metadata or {}),
                **self._mixed_route(),
            },
        )
        self._sessions[session.id] = session
        return session

    async def connect_inputs(
        self,
        room_id: str,
        participant_id: str,
        channel_id: str,
        *,
        application_participant_id: str,
        metadata: dict[str, Any] | None = None,
    ) -> tuple[VoiceSession, VoiceSession]:
        """Connect the microphone and application output as distinct RoomKit participants.

        Bind both sessions to the VoiceChannel, then start listening on the microphone
        session. Only it plays replies. Stopping or disconnecting either affects the pair.
        Directions are relative to RoomKit. The application session is inbound only.
        """
        async with self._lifecycle:
            if self._inputs is not None or self._listening is not None:
                raise RuntimeError("a call backend hears one call at a time")
            if participant_id == application_participant_id:
                raise ValueError("the two inputs require distinct participant IDs")
            mic = await self.connect(room_id, participant_id, channel_id, metadata=metadata)
            app = await self.connect(room_id, application_participant_id, channel_id)
            mic.metadata.update(audio_source="local_microphone", input_device=self._input_device)
            mic.metadata["application_session_id"] = app.id
            del mic.metadata["app_bundle_ids"]
            app.metadata.update(
                audio_source="application_output", audio_direction="inbound", audio_outputs=[]
            )
            self._inputs = mic, app
            return self._inputs

    async def accept(self, session: VoiceSession, connection: Any) -> None:
        """A realtime channel's session: hear and speak at once."""
        async with self._lifecycle:
            if self._inputs is not None:
                raise RuntimeError("realtime takes one mixed input")
            session.metadata.update(self._mixed_route())
            await self._start(session, realtime=True)

    async def start_listening(self, session: VoiceSession) -> None:
        """Opens the call's audio, the person's microphone and RoomKit Microphone."""
        async with self._lifecycle:
            if self._inputs is not None:
                mic, app = self._inputs
                if session is not mic and session is not app:
                    raise RuntimeError("a call backend hears one call at a time")
                session = mic
            await self._start(session, realtime=session.id in self._realtime_sessions)

    async def _start(self, session: VoiceSession, *, realtime: bool) -> None:
        if session.state == VoiceSessionState.ENDED:
            raise RuntimeError("the voice session has ended")
        if self._listening is not None:
            if self._listening.id == session.id and realtime == (self._outbox is not None):
                return
            raise RuntimeError("a call backend hears one session at a time")
        self._loop = asyncio.get_running_loop()
        self._listening = session
        try:
            await _device_io(lambda: self._open_devices(session))
            self._stop.clear()
            self._reader = threading.Thread(
                target=self._read_call, args=(session,), name="roomkit-devices-call", daemon=True
            )
            self._reader.start()
            if realtime:
                self._outbox = asyncio.Queue()
                self._pump = asyncio.create_task(self._pump_outbox())
                self._realtime_sessions.add(session.id)
            self._sessions[session.id] = session
        except BaseException:
            await self._stop_devices(session)
            raise
        logger.info(
            "Call audio: hearing %s and the microphone, speaking into RoomKit Microphone",
            ", ".join(self._app_bundle_ids),
        )
        for callback in self._ready_callbacks:
            callback(session)
            if self._inputs is not None:
                callback(self._inputs[1])

    def _open_devices(self, session: VoiceSession) -> None:
        capture = AppAudioCapture(
            bundle_ids=self._app_bundle_ids,
            sample_rate=self._input_rate,
            channels=1,
            frame_ms=self._block_ms,
        )
        capture.start()
        self._capture = capture
        mic = self._shared_mic
        if mic is None:
            from roomkit.voice.capture.local import LocalMicSource

            mic = LocalMicSource(
                input_device=self._input_device,
                sample_rate=self._input_rate,
                block_duration_ms=self._block_ms,
                backlog_seconds=1,
            )
            mic.start()
            self._owns_mic = True
        self._mic = mic
        microphone = VirtualMicrophone(buffer_ms=self._buffer_ms, passthrough=self._passthrough)
        microphone.start()
        self._microphone = microphone
        if self._monitor_device is not False:
            try:
                self._monitor = _Monitor(self._monitor_device, self._output_rate)
            except Exception:
                # The call comes first: it still hears the assistant.
                logger.warning("The assistant's voice cannot play here too", exc_info=True)
        # A shared source can replay synchronously. Open the output before admitting speech.
        self._mic_subscription = mic.subscribe(
            lambda frame: self._on_mic_frame(capture, session, frame),
            since=(
                session.metadata.get("capture_since")
                if self._inputs is not None and self._shared_mic is not None
                else None
            ),
            name="call-backend",
        )

    async def stop_listening(self, session: VoiceSession) -> None:
        async with self._lifecycle:
            if self._inputs is not None and session is self._inputs[1]:
                session = self._inputs[0]
            await self._stop_devices(session)

    async def _stop_devices(self, session: VoiceSession) -> None:
        if self._listening is None or self._listening.id != session.id:
            return
        # A callback already in flight on the shared mic must not refill the next session's mix.
        with self._mic_lock:
            self._listening = None
        self._cut()
        self._playing.discard(session.id)
        task = self._playback_tasks.pop(session.id, None)
        if task is not None:
            task.cancel()
        if self._pump is not None:
            self._pump.cancel()
            self._pump = None
        self._outbox = None
        self._stop.set()
        reader, self._reader = self._reader, None
        await _device_io(lambda: self._close_devices(reader))

    def _close_devices(self, reader: threading.Thread | None) -> None:
        if self._capture is not None:
            self._capture.stop()  # the reader's read() ends
        if reader is not None and reader.ident is not None:
            reader.join()
        self._capture = None
        if self._mic_subscription is not None:
            self._mic_subscription.unsubscribe()
            self._mic_subscription = None
        if self._mic is not None and self._owns_mic:
            self._mic.stop()
        self._mic, self._owns_mic = None, False
        with self._mic_lock:
            self._mic_pending.clear()
            lost, self._mic_lost = self._mic_lost, Counter()
            self._mic_low, self._mic_frames = 0, 0
        if lost:
            ms_per_byte = 1000 / (self._input_rate * 2)
            logger.info(
                "The person's voice in the mix: %d ms dropped (the reader fell behind), "
                "%d ms of latency trimmed, %d frames without it",
                lost["dropped"] * ms_per_byte,
                lost["trimmed"] * ms_per_byte,
                lost["gaps"],
            )
        if self._microphone is not None:
            self._microphone.stop()
            self._microphone = None
        if self._monitor is not None:
            self._monitor.close()
            self._monitor = None

    async def disconnect(self, session: VoiceSession) -> None:
        async with self._lifecycle:
            await self._disconnect(session)

    async def _disconnect(self, session: VoiceSession) -> None:
        members: tuple[VoiceSession, ...] = (session,)
        if self._inputs is not None and any(session is member for member in self._inputs):
            members = self._inputs
        try:
            await self._stop_devices(members[0])
        finally:
            if members is self._inputs:
                self._inputs = None
            for member in members:
                member.state = VoiceSessionState.ENDED
                self._sessions.pop(member.id, None)
                self._playing.discard(member.id)
                self._realtime_sessions.discard(member.id)
                with self._mic_lock:
                    self._muted.discard(member.id)
                self._gated.discard(member.id)

    async def close(self) -> None:
        async with self._lifecycle:
            for session in list(self._sessions.values()):
                await self._disconnect(session)

    def get_session(self, session_id: str) -> VoiceSession | None:
        return self._sessions.get(session_id)

    def list_sessions(self, room_id: str) -> list[VoiceSession]:
        return [s for s in self._sessions.values() if s.room_id == room_id]

    # -- Hearing --------------------------------------------------------------------------

    def _on_mic_frame(
        self, capture: AppAudioCapture, session: VoiceSession, frame: AudioFrame
    ) -> None:
        """Deliver the microphone at its own pace and, when requested, feed the transport mix."""
        with self._mic_lock:
            if self._listening is not session or self._capture is not capture:
                return
            muted = session.id in self._muted
            if self._inputs is not None or self._input_frame_callback is not None:
                self._deliver_input(session, frame, "local_microphone", muted=muted)
            if self._inputs is not None or muted:
                return
            self._mic_pending.extend(frame.data)
            excess = len(self._mic_pending) - _MIC_BACKLOG_FRAMES * self._frame_bytes
            if excess > 0:
                del self._mic_pending[:excess]
                self._mic_lost["dropped"] += excess

    @property
    def _frame_bytes(self) -> int:
        return self._input_rate * self._block_ms // 1000 * 2

    def _take_mic(self, size: int) -> np.ndarray | None:
        with self._mic_lock:
            if not self._mic_pending:
                self._mic_lost["gaps"] += 1
                return None
            taken = bytes(self._mic_pending[:size])
            del self._mic_pending[:size]
            self._trim_mic(size)
        samples = np.frombuffer(taken, dtype=np.int16)
        if len(taken) < size:
            samples = np.pad(samples, (0, (size - len(taken)) // 2))
        return samples

    def _trim_mic(self, size: int) -> None:
        """Under the lock, after each frame taken: once a second, what stayed queued beyond
        a frame of margin the whole second goes — never the margin a late reader needs."""
        left = len(self._mic_pending)
        self._mic_low = left if self._mic_frames == 0 else min(self._mic_low, left)
        self._mic_frames += 1
        if self._mic_frames < _MIC_TRIM_FRAMES:
            return
        excess = self._mic_low - size
        if excess > 0:
            del self._mic_pending[:excess]
            self._mic_lost["trimmed"] += excess
        self._mic_frames = 0

    def _read_call(self, session: VoiceSession) -> None:
        """The call's frames set the pace: each gets the microphone's samples of the moment."""
        capture = self._capture
        while capture is not None and not self._stop.is_set():
            try:
                frame = capture.read(_READ_TIMEOUT_S)
            except EOFError:
                return
            except DevicesError:
                logger.exception("The call's audio stopped")
                return
            if frame is None:
                continue
            data = frame.data
            if self._inputs is not None or self._input_frame_callback is not None:
                app = self._inputs[1] if self._inputs is not None else session
                self._deliver_input(
                    app,
                    AudioFrame(
                        data=data,
                        sample_rate=self._input_rate,
                        metadata={
                            "timestamp_ns": frame.timestamp_ns,
                            "app_bundle_ids": list(self._app_bundle_ids),
                        },
                    ),
                    frame.audio_source,
                    muted=self._inputs is not None and app.id in self._muted,
                )
            if self._inputs is not None:
                continue
            mic = self._take_mic(len(data))
            if mic is not None and session.id not in self._muted:
                call = np.frombuffer(data, dtype=np.int16)
                mixed = call.astype(np.int32) + mic.astype(np.int32)
                data = np.clip(mixed, -32768, 32767).astype(np.int16).tobytes()
            self._dispatch_frame(
                session,
                AudioFrame(
                    data=data,
                    sample_rate=self._input_rate,
                    metadata={"audio_source": "mixed", "audio_direction": "inbound"},
                ),
            )

    def _deliver_input(
        self, session: VoiceSession, frame: AudioFrame, source: str, *, muted: bool
    ) -> None:
        metadata = {**frame.metadata, "audio_source": source, "audio_direction": "inbound"}
        data = bytes(len(frame.data)) if muted else frame.data
        if self._input_frame_callback is not None:
            self._dispatch_frame(
                session,
                replace(frame, data=data, metadata=metadata.copy()),
                input_observer=True,
            )
        if self._inputs is not None:
            self._dispatch_frame(session, replace(frame, data=data, metadata=metadata))

    def _dispatch_frame(
        self, session: VoiceSession, frame: AudioFrame, *, input_observer: bool = False
    ) -> None:
        callback = self._input_frame_callback if input_observer else self._audio_callback
        loop = self._loop
        if callback is None or loop is None or session.id in self._gated:
            return
        capture = self._capture

        def deliver() -> None:
            registered = self._input_frame_callback if input_observer else self._audio_callback
            if (
                self._listening is not None
                and self._capture is capture
                and registered is callback
                and session.id not in self._gated
            ):
                callback(session, frame)

        loop.call_soon_threadsafe(deliver)

    def on_input_frame(self, callback: AudioReceivedCallback | None) -> None:
        """Receive each inbound source before mixing, on the session event loop.

        Available with connect_inputs, connect and realtime accept. The frame's metadata
        identifies its capture path. Mutes and input gates apply. Pass None to unsubscribe.
        """
        self._input_frame_callback = callback

    def on_audio_received(self, callback: AudioReceivedCallback) -> None:
        self._audio_callback = callback

    def on_session_ready(self, callback: SessionReadyCallback) -> None:
        self._ready_callbacks.append(callback)

    def on_barge_in(self, callback: BargeInCallback) -> None:
        """Barge-in comes from the channel's pipeline or the provider: nothing to detect here."""

    def on_client_disconnected(self, callback: TransportDisconnectCallback) -> None:
        self._disconnect_callbacks.append(callback)

    def set_input_muted(self, session: VoiceSession, muted: bool) -> None:
        """Mutes the person for the assistant, which still hears the call. The call still
        hears them: that is the passthrough's mute (``microphone.passthrough_muted``)."""
        with self._mic_lock:
            if muted:
                self._muted.add(session.id)
                if self._listening is not None and self._listening.id == session.id:
                    self._mic_pending.clear()
                    self._mic_low = self._mic_frames = 0
            else:
                self._muted.discard(session.id)

    def set_input_gated(self, session: VoiceSession, gated: bool) -> None:
        (self._gated.add if gated else self._gated.discard)(session.id)

    # -- Speaking -------------------------------------------------------------------------

    def _active(self, session: VoiceSession) -> bool:
        return (
            self._reader is not None
            and self._listening is not None
            and self._listening.id == session.id
        )

    async def send_audio(
        self,
        session: VoiceSession,
        audio: bytes | AsyncIterator[AudioChunk],
    ) -> None:
        """Realtime queues audio, waiting only for queue space. VoiceChannel waits for playback."""
        if self._inputs is not None and session is self._inputs[1]:
            # VoiceChannel fans replies out to its bound sessions. This input has no sink.
            return
        if not self._active(session):
            raise RuntimeError("only the listening session can send audio to this call")
        outbox = self._outbox
        if outbox is not None:
            if isinstance(audio, bytes) and audio:
                generation = self._generation
                while outbox.qsize() >= _OUTBOX_CHUNKS:
                    self._outbox_room.clear()
                    await self._outbox_room.wait()
                    if generation != self._generation:
                        return
                outbox.put_nowait((generation, audio))
                self._needs_flush = True
                self._playing.add(session.id)
            return
        chunks = _one_chunk(audio, self._output_rate) if isinstance(audio, bytes) else audio
        self._playing.add(session.id)
        try:
            with PlaybackErrors(logger, "Error speaking for session %s", session.id) as play:
                await self._play(session, play.watch(chunks))
        finally:
            self._playing.discard(session.id)

    async def _play(self, session: VoiceSession, chunks: AsyncIterator[AudioChunk]) -> None:
        microphone = self._require_microphone()
        generation = self._generation
        underruns = microphone.underruns

        async def run() -> None:
            async for chunk in chunks:
                if generation != self._generation:
                    return
                if chunk.data:
                    await asyncio.to_thread(
                        self._write, generation, chunk.data, chunk.sample_rate, chunk.channels
                    )
            await asyncio.to_thread(microphone.flush)
            while generation == self._generation and microphone.queued_ms > 0:
                await asyncio.sleep(_POLL_S)

        task = asyncio.create_task(run())
        self._playback_tasks[session.id] = task
        try:
            await asyncio.wait({task})
        finally:
            if self._playback_tasks.get(session.id) is task:
                del self._playback_tasks[session.id]
            if not task.done():  # the caller itself was cancelled
                task.cancel()
                if generation == self._generation:
                    self._cut()
        starved = microphone.underruns - underruns
        if starved:
            # The call heard gaps: the voice came slower than it is spoken.
            logger.warning("RoomKit Microphone ran dry %d time(s) during the reply", starved)
        if not task.cancelled():
            task.result()  # the stream's failure, for PlaybackErrors

    async def _pump_outbox(self) -> None:
        """Realtime: the provider's audio, in order, at the pace the call takes it."""
        outbox, microphone = self._outbox, self._require_microphone()
        assert outbox is not None
        while True:
            generation, item = await outbox.get()
            self._outbox_room.set()
            if generation != self._generation:
                continue
            self._writing_generation = generation
            try:
                if item is _FLUSH:
                    await asyncio.to_thread(microphone.flush)
                elif isinstance(item, bytes):
                    await asyncio.to_thread(self._write, generation, item, self._output_rate, 1)
            except Exception:
                logger.exception("Call audio output failed for this chunk")
            finally:
                if self._writing_generation == generation:
                    self._writing_generation = None

    def _write(self, generation: int, data: bytes, sample_rate: int, channels: int) -> None:
        """On a worker thread: blocks while the queue ahead of the call is full."""
        microphone = self._microphone
        if microphone is None or generation != self._generation:
            return
        microphone.write(data, sample_rate, channels)
        # Once the call has room for it: the person hears it as early as the call can.
        monitor = self._monitor
        if monitor is not None and generation == self._generation:
            monitor.write(data, sample_rate, channels)

    def _require_microphone(self) -> VirtualMicrophone:
        if self._microphone is None:
            raise RuntimeError("the call backend speaks only while a session listens")
        return self._microphone

    def _cut(self) -> None:
        """Drops what is queued, here and in RoomKit Microphone: silent at once."""
        self._generation += 1
        self._needs_flush = False
        self._outbox_room.set()
        if self._outbox is not None:
            while not self._outbox.empty():
                self._outbox.get_nowait()
        if self._microphone is not None:
            self._microphone.clear()
        if self._monitor is not None:
            self._monitor.clear()

    def end_of_response(self, session: VoiceSession) -> None:
        if self._active(session) and self._outbox is not None and self._needs_flush:
            self._outbox.put_nowait((self._generation, _FLUSH))
            self._needs_flush = False

    def interrupt(self, session: VoiceSession) -> None:
        if not self._active(session):
            return
        self._playing.discard(session.id)
        self._cut()
        task = self._playback_tasks.pop(session.id, None)
        if task is not None:
            task.cancel()

    async def cancel_audio(self, session: VoiceSession) -> bool:
        was_playing = self.is_playing(session)
        self.interrupt(session)
        return was_playing

    def is_playing(self, session: VoiceSession) -> bool:
        if not self._active(session):
            return False
        if self._outbox is None:
            return session.id in self._playing
        microphone = self._microphone
        playing = (
            not self._outbox.empty()
            or self._writing_generation == self._generation
            or (microphone is not None and microphone.queued_ms > 0)
        )
        if not playing:
            self._playing.discard(session.id)
        return playing and session.id in self._playing


async def _device_io(operation: Callable[[], None]) -> None:
    """Keep the lifecycle lock until the device thread has finished, even on cancellation."""
    worker = asyncio.create_task(asyncio.to_thread(operation))
    cancelled = None
    while not worker.done():
        try:
            await asyncio.shield(worker)
        except asyncio.CancelledError as exc:
            cancelled = exc
    worker.result()
    if cancelled is not None:
        raise cancelled


def _one_chunk(audio: bytes, sample_rate: int) -> AsyncIterator[AudioChunk]:
    async def chunks() -> AsyncIterator[AudioChunk]:
        yield AudioChunk(data=audio, sample_rate=sample_rate)

    return chunks()


__all__ = ["CallAudioBackend"]


class _Monitor:
    """The assistant's voice on the person's output too: queued as it is written, played by
    the output's own callback, silence when nothing is queued."""

    def __init__(self, device: bool | int | str, sample_rate: int) -> None:
        import sounddevice as sd  # type: ignore[import-untyped]

        self._rate = sample_rate
        self._pending = bytearray()
        self._lock = threading.Lock()
        self._stream = sd.RawOutputStream(
            samplerate=sample_rate,
            channels=1,
            dtype="int16",
            device=None if device is True else device,
            callback=self._play,
        )
        self._stream.start()

    def _play(self, out: Any, frames: int, time: Any, status: Any) -> None:
        size = len(out)
        with self._lock:
            n = min(size, len(self._pending))
            out[:n] = self._pending[:n]
            del self._pending[:n]
        if n < size:
            out[n:] = bytes(size - n)

    def write(self, data: bytes, sample_rate: int, channels: int) -> None:
        samples = np.frombuffer(data, dtype=np.int16)
        if channels > 1:
            samples = samples.reshape(-1, channels).mean(axis=1).astype(np.int16)
        if sample_rate != self._rate and len(samples):
            count = round(len(samples) * self._rate / sample_rate)
            positions = np.linspace(0, len(samples) - 1, count)
            samples = np.interp(positions, np.arange(len(samples)), samples).astype(np.int16)
        with self._lock:
            self._pending.extend(samples.tobytes())

    @property
    def queued_ms(self) -> float:
        with self._lock:
            return len(self._pending) / 2 / self._rate * 1000

    def clear(self) -> None:
        with self._lock:
            self._pending.clear()

    def close(self) -> None:
        self.clear()
        self._stream.stop()
        self._stream.close()
