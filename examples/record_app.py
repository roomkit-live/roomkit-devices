"""Record what an application plays to a WAV file.

uv run python examples/record_app.py us.zoom.xos call.wav --seconds 30
uv run python examples/record_app.py --list
"""

from __future__ import annotations

import argparse
import sys
import time
import wave

import roomkit_devices as rd


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("app", nargs="?", help="bundle ID or pid; omit for everything else")
    parser.add_argument("output", nargs="?", default="capture.wav")
    parser.add_argument("--seconds", type=float, default=10.0)
    parser.add_argument("--rate", type=int, default=16000)
    parser.add_argument("--list", action="store_true", help="list the audio processes")
    args = parser.parse_args()

    if args.list:
        for app in sorted(rd.list_audio_apps(), key=lambda a: not a.is_playing):
            mark = "♪" if app.is_playing else " "
            owner = f"  ← {app.app_bundle_id}" if app.app_bundle_id else ""
            print(f"{mark} {app.pid:>6}  {app.bundle_id or '-':<45} {app.name}{owner}")
        return 0

    permission = rd.audio_capture_permission()
    if sys.platform == "darwin" and permission != "granted":
        print(f"System audio recording permission: {permission} — the file may be silent.")

    if args.app is None:
        capture = rd.AppAudioCapture(system=True, sample_rate=args.rate)
    elif args.app.isdigit():
        capture = rd.AppAudioCapture(pids=[int(args.app)], sample_rate=args.rate)
    else:
        capture = rd.AppAudioCapture(bundle_ids=[args.app], sample_rate=args.rate)

    with capture, wave.open(args.output, "wb") as out:
        out.setnchannels(capture.channels)
        out.setsampwidth(2)
        out.setframerate(capture.sample_rate)
        print(f"recording {capture.matched_pids} from {capture.source_format} for {args.seconds}s")
        deadline = time.monotonic() + args.seconds
        while time.monotonic() < deadline:
            frame = capture.read(timeout=0.5)
            if frame is not None:
                out.writeframes(frame.data)
    print(f"wrote {args.output} (dropped {capture.dropped_frames}, overruns {capture.overruns})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
