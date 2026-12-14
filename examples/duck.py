"""Lower what other applications play, then bring it back: try it with music playing.

The music goes down over the fade, stays down, comes back. This process is never
lowered, so a voice it played would stay at its level. On macOS this needs the System Audio
Recording permission. Grant it in System Settings and restart the terminal.

uv run python examples/duck.py                 # -15 dB for 5 s
uv run python examples/duck.py --level -25 --seconds 10 --fade 500
uv run python examples/duck.py --cycles 3      # down and up three times
"""

from __future__ import annotations

import argparse
import sys
import time

import roomkit_devices as rd


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--level", type=float, default=-15.0, help="dB below (default -15)")
    parser.add_argument("--seconds", type=float, default=5.0, help="how long lowered")
    parser.add_argument("--fade", type=int, default=300, help="fade in ms (default 300)")
    parser.add_argument("--cycles", type=int, default=1, help="down and up, this many times")
    args = parser.parse_args()

    permission = rd.audio_capture_permission()
    if sys.platform == "darwin" and permission != "granted":
        print(f"System audio recording permission: {permission}", file=sys.stderr)
    ducker = rd.OutputDucker(level_db=args.level, fade_ms=args.fade)
    for cycle in range(args.cycles):
        try:
            ducker.duck()
        except PermissionError as e:
            print(e, file=sys.stderr)
            return 1
        print(f"[{cycle + 1}] lowered {args.level} dB on {ducker.output_device}")
        end = time.monotonic() + args.seconds
        while time.monotonic() < end and ducker.ducked:
            time.sleep(0.1)
        if ducker.error:
            print(f"stopped by itself: {ducker.error}", file=sys.stderr)
        started = time.monotonic()
        ducker.restore()
        took = (time.monotonic() - started) * 1000
        print(f"[{cycle + 1}] restored in {took:.0f} ms, underflows {ducker.underflows}")
        if cycle + 1 < args.cycles:
            time.sleep(2)
    return 0


if __name__ == "__main__":
    sys.exit(main())
