"""Display the input levels of the local microphone and one application's playback."""

from __future__ import annotations

import argparse
import math
import time

import roomkit_devices as rd


def level(peak: int | None) -> str:
    if peak is None:
        return "no frames"
    if peak == 0:
        return "silence"
    return f"{20 * math.log10(peak / 32768):.1f} dBFS"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", help="application bundle ID, e.g. us.zoom.xos or com.google.Chrome")
    parser.add_argument("--device-uid", help="microphone UID (default: system input)")
    parser.add_argument("--seconds", type=float, default=20)
    args = parser.parse_args()
    if not math.isfinite(args.seconds) or args.seconds <= 0:
        parser.error("--seconds must be positive and finite")

    with (
        rd.AudioCapture.microphone(device_uid=args.device_uid) as mic,
        rd.AudioCapture(bundle_ids=[args.app]) as app,
    ):
        print(f"Peak input levels for {args.seconds:g} s. Application: {args.app}", flush=True)
        deadline = time.monotonic() + args.seconds
        while (remaining := deadline - time.monotonic()) > 0:
            time.sleep(min(0.2, remaining))
            peaks: dict[str, int] = {}
            for capture in (mic, app):
                while (frame := capture.read(timeout=0)) is not None:
                    peak = max(map(abs, memoryview(frame.data).cast("h")), default=0)
                    source = frame.audio_source
                    peaks[source] = max(peak, peaks.get(source, 0))
            print(
                f"local_microphone {level(peaks.get('local_microphone')):>11}    "
                f"application_output {level(peaks.get('application_output')):>11}",
                flush=True,
            )


if __name__ == "__main__":
    main()
