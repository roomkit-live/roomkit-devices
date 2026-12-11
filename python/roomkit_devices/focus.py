"""Lower what other applications play during a RoomKit voice session.

``SystemDucking`` is RoomKit's ``DuckingProvider`` on this computer: give it to an
``AudioFocus`` (RFC §12.13), and a local voice transport built with that focus lowers every
other application while a session lasts::

    from roomkit.voice import AudioFocus
    from roomkit.voice.backends import LocalAudioBackend
    from roomkit_devices.focus import SystemDucking

    focus = AudioFocus(SystemDucking())
    backend = LocalAudioBackend(audio_focus=focus)

It lowers them through ``OutputDucker``: this process is never lowered (the assistant's voice),
what was lowered comes back when the process ends (macOS releases the tap), ``lower`` raises
``PermissionError`` before changing anything when macOS does not let this app hear the others,
and the lowered sound follows the default output. macOS 14.2 or later.

Needs ``roomkit`` (the ``focus`` extra).
"""

from __future__ import annotations

import asyncio
from collections.abc import Sequence

from roomkit.voice import DuckingProvider

from roomkit_devices._native import OutputDucker


class SystemDucking(DuckingProvider):
    """The other applications lowered through ``OutputDucker``, as an ``AudioFocus`` asks.

    ``exclude_bundle_ids`` / ``exclude_pids``: applications left as they are, beside this
    process, which is never lowered.
    """

    def __init__(
        self,
        *,
        exclude_bundle_ids: Sequence[str] = (),
        exclude_pids: Sequence[int] = (),
    ) -> None:
        self._exclude_bundle_ids = list(exclude_bundle_ids)
        self._exclude_pids = list(exclude_pids)
        self._ducker: OutputDucker | None = None

    @property
    def name(self) -> str:
        return "SystemDucking"

    @property
    def output_device(self) -> str | None:
        """The output the others play on while lowered."""
        return None if self._ducker is None else self._ducker.output_device

    async def lower(self, level_db: float, fade_ms: int) -> None:
        ducker = self._ducker
        if ducker is None or (ducker.level_db, ducker.fade_ms) != (level_db, fade_ms):
            # Its level and fade are set when it is built: another pair builds another,
            # once the one before let the others play directly again.
            if ducker is not None:
                await asyncio.to_thread(ducker.close)
            ducker = OutputDucker(
                level_db=level_db,
                fade_ms=fade_ms,
                exclude_bundle_ids=self._exclude_bundle_ids,
                exclude_pids=self._exclude_pids,
            )
            self._ducker = ducker
        await asyncio.to_thread(ducker.duck)

    async def restore(self, fade_ms: int) -> None:
        # Fades back over the fade it lowered with: an AudioFocus gives both the same.
        if self._ducker is not None:
            await asyncio.to_thread(self._ducker.restore)

    async def close(self) -> None:
        ducker, self._ducker = self._ducker, None
        if ducker is not None:
            await asyncio.to_thread(ducker.close)
