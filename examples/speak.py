"""Play a WAV file (or a tone) into RoomKit Microphone, with your own voice relayed or not.

Pick "RoomKit Microphone" as the microphone in QuickTime, Zoom or Meet, then:

uv run python examples/speak.py voice.wav
uv run python examples/speak.py --tone 3
uv run python examples/speak.py --passthrough             # your voice, until Ctrl-C
uv run python examples/speak.py --passthrough --seconds 60
uv run python examples/speak.py --passthrough voice.wav   # both: you and the "assistant"
uv run python examples/speak.py --inputs                  # the microphones it can relay
"""

from __future__ import annotations

import argparse
import math
import struct
import sys
import time
import wave

import roomkit_devices as rd

CHUNK_MS = 20


def tone(seconds: float, rate: int = 24000) -> bytes:
    samples = (
        int(0.3 * 32767 * math.sin(2 * math.pi * 440 * i / rate))
        for i in range(int(rate * seconds))
    )
    return b"".join(struct.pack("<h", s) for s in samples)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("wav", nargs="?", help="16-bit PCM WAV file")
    parser.add_argument("--tone", type=float, metavar="SECONDS", help="play a 440 Hz tone")
    parser.add_argument(
        "--passthrough",
        nargs="?",
        const=True,
        metavar="UID",
        help="relay your microphone too (the default input, or this UID); runs until Ctrl-C",
    )
    parser.add_argument(
        "--seconds", type=float, help="with --passthrough: stop after this long, not on Ctrl-C"
    )
    parser.add_argument("--inputs", action="store_true", help="list the microphones to relay")
    args = parser.parse_args()

    if args.inputs:
        for device in rd.list_input_devices():
            mark = "*" if device.is_default else " "
            print(f"{mark} {device.name:<35} {device.sample_rate:>6} Hz  {device.uid}")
        return 0
    if not rd.virtual_microphone_installed():
        setup = {
            "darwin": "scripts/driver.sh install",
            "linux": "scripts/microphone-linux.sh install",
            "win32": "configure a virtual audio cable (see README)",
        }
        print(
            f"Virtual microphone unavailable. Run or check {setup.get(sys.platform, 'README')}",
            file=sys.stderr,
        )
        return 1
    data, rate, channels = b"", 24000, 1
    if args.tone:
        data = tone(args.tone)
    elif args.wav:
        with wave.open(args.wav, "rb") as wav:
            if wav.getsampwidth() != 2:
                print("only 16-bit PCM WAV files", file=sys.stderr)
                return 1
            data = wav.readframes(wav.getnframes())
            rate, channels = wav.getframerate(), wav.getnchannels()
    elif not args.passthrough:
        parser.print_usage(sys.stderr)
        return 2

    with rd.VirtualMicrophone(passthrough=args.passthrough) as mic:
        if mic.passthrough_device:
            print(f"relaying {mic.passthrough_device} into RoomKit Microphone")
        if data:
            print(f"playing into RoomKit Microphone ({mic.device_format[0]} Hz)…")
            chunk = rate * channels * 2 * CHUNK_MS // 1000
            for start in range(0, len(data), chunk):
                mic.write(data[start : start + chunk], rate, channels)
            mic.flush()
            time.sleep(mic.queued_ms / 1000 + 0.1)
            print(f"done ({mic.underruns} underruns)")
        if args.passthrough:
            print("Ctrl-C to stop" if args.seconds is None else f"for {args.seconds:g} s")
            end = time.monotonic() + (args.seconds if args.seconds is not None else math.inf)
            try:
                while time.monotonic() < end:
                    time.sleep(min(1.0, max(0.0, end - time.monotonic())))
            except KeyboardInterrupt:
                print()
            print(f"stopped ({mic.passthrough_underflows} late microphone buffers)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
