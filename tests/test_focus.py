"""SystemDucking as RoomKit's ducking provider, over a stand-in for the system's ducker."""

from __future__ import annotations

from typing import Any

import pytest

pytest.importorskip("roomkit.voice.focus")

from roomkit.voice import AudioFocus, AudioFocusConfig  # noqa: E402

from roomkit_devices import focus as focus_module  # noqa: E402
from roomkit_devices.focus import SystemDucking  # noqa: E402


class _Ducker:
    """Records what SystemDucking asks of the system's ducker."""

    built: list[_Ducker] = []

    def __init__(self, *, level_db: float, fade_ms: int, **exclusions: Any) -> None:
        self.level_db = level_db
        self.fade_ms = fade_ms
        self.exclusions = exclusions
        self.calls: list[str] = []
        self.output_device = "Speakers"
        self.refuse: BaseException | None = None
        _Ducker.built.append(self)

    def duck(self) -> None:
        if self.refuse is not None:
            raise self.refuse
        self.calls.append("duck")

    def restore(self) -> None:
        self.calls.append("restore")

    def close(self) -> None:
        self.calls.append("close")


@pytest.fixture(autouse=True)
def _stand_in(monkeypatch: pytest.MonkeyPatch) -> None:
    _Ducker.built = []
    monkeypatch.setattr(focus_module, "OutputDucker", _Ducker)


async def test_a_session_lowers_the_others_then_brings_them_back() -> None:
    provider = SystemDucking(exclude_bundle_ids=["com.example.call"])
    focus = AudioFocus(provider, AudioFocusConfig(level_db=-20.0, fade_ms=150))
    assert await focus.request("session")
    await focus.abandon("session")
    (ducker,) = _Ducker.built
    assert (ducker.level_db, ducker.fade_ms) == (-20.0, 150)
    assert ducker.exclusions == {"exclude_bundle_ids": ["com.example.call"], "exclude_pids": []}
    assert ducker.calls == ["duck", "restore"]
    assert provider.output_device == "Speakers"


async def test_the_same_level_reuses_its_ducker_and_another_builds_one() -> None:
    provider = SystemDucking()
    await provider.lower(-15.0, 300)
    await provider.restore(300)
    await provider.lower(-15.0, 300)
    await provider.lower(-25.0, 300)
    first, second = _Ducker.built
    assert first.calls == ["duck", "restore", "duck", "close"]
    assert second.calls == ["duck"]


async def test_a_refusal_fails_no_session(monkeypatch: pytest.MonkeyPatch) -> None:
    provider = SystemDucking()
    focus = AudioFocus(provider)

    def refused(*, level_db: float, fade_ms: int, **_: Any) -> _Ducker:
        ducker = _Ducker(level_db=level_db, fade_ms=fade_ms)
        ducker.refuse = PermissionError("audio capture not granted")
        return ducker

    monkeypatch.setattr(focus_module, "OutputDucker", refused)
    assert not await focus.request("session")
    assert focus.error == "audio capture not granted"


async def test_close_lets_them_play_directly_again() -> None:
    provider = SystemDucking()
    focus = AudioFocus(provider)
    await focus.request("session")
    await focus.close()
    (ducker,) = _Ducker.built
    assert ducker.calls == ["duck", "restore", "close"]
    assert provider.output_device is None
