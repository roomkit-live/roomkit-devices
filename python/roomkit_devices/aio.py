"""asyncio access to a running capture."""

from __future__ import annotations

import asyncio
import contextlib
import threading
from collections.abc import AsyncIterator

from roomkit_devices._native import AppAudioCapture, AudioFrame

# How long a blocking read waits before the reader thread checks whether it should stop.
_POLL_S = 0.05


async def frames(capture: AppAudioCapture, *, max_queued: int = 100) -> AsyncIterator[AudioFrame]:
    """Yields the frames of a started ``capture`` until it stops.

    One thread does the blocking reads (the GIL is released while it waits) and hands each
    frame to the event loop. Leaving the loop early stops that thread, not the capture.
    """
    loop = asyncio.get_running_loop()
    # Keep a separate slot for EOF, so even the last buffered frame is delivered.
    queue: asyncio.Queue[AudioFrame | None] = asyncio.Queue()
    done = threading.Event()

    def deliver(item: AudioFrame | None) -> None:
        if item is not None and 0 < max_queued <= queue.qsize():
            # The consumer is behind: lose the oldest frame, as the capture itself would.
            queue.get_nowait()
        queue.put_nowait(item)

    def pump() -> None:
        try:
            while not done.is_set():
                frame = capture.read(_POLL_S)
                if frame is not None:
                    loop.call_soon_threadsafe(deliver, frame)
        except EOFError:
            pass
        finally:
            # The loop may be closed already when the consumer went away first.
            with contextlib.suppress(RuntimeError):
                loop.call_soon_threadsafe(deliver, None)

    thread = threading.Thread(target=pump, name="roomkit-devices-reader", daemon=True)
    thread.start()
    try:
        while (frame := await queue.get()) is not None:
            yield frame
    finally:
        done.set()
