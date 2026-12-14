"""Send a moving turquoise ball to RoomKit Camera or preview it in a window."""

from __future__ import annotations

import argparse
import math
import sys
import time
from collections.abc import Iterator
from contextlib import closing

import numpy as np
from roomkit.video import VideoFrame

from roomkit_devices import DevicesError, VirtualCamera


def _position(angle: float) -> tuple[int, int]:
    """A figure eight stays recognizable even in a mirrored self-view."""
    return round(640 + 446 * math.sin(angle)), round(336 + 202 * math.sin(2 * angle))


def _demo_frames(seconds: int, fps: int) -> Iterator[VideoFrame]:
    # The idle macOS camera already shows color bars. Make the live feed distinct.
    background = np.empty((720, 1280, 3), dtype=np.uint8)
    background[:] = np.linspace([14, 40, 80], [5, 12, 32], 720)[:, None, :]
    for tick in range(120):
        x, y = _position(math.tau * tick / 120)
        background[y - 2 : y + 3, x - 2 : x + 3] = (73, 116, 162)
    background[640:648, 128:1152] = (37, 64, 99)

    # Shade the sphere once, then draw it over a fresh background each frame.
    dy, dx = np.mgrid[-64:65, -64:65] / 64
    r2 = dx**2 + dy**2
    inside = r2 <= 1
    light = (np.sqrt(1 - r2[inside]) - dx[inside] - dy[inside]) / math.sqrt(3)
    ball = np.clip([24, 191, 195] + light[:, None] * [96, 82, 48], 0, 255).astype(np.uint8)
    total = seconds * fps
    for i in range(total):
        pixels = background.copy()
        x, y = _position(math.tau * i / (6 * fps))
        pixels[y - 64 : y + 65, x - 64 : x + 65][inside] = ball
        pixels[640:648, 128 : 128 + (i + 1) * 1024 // total] = (84, 244, 216)
        yield VideoFrame(pixels.tobytes(), "raw_rgb24", 1280, 720, sequence=i)


class _PreviewClosedError(Exception):
    pass


class _Preview:
    """A standalone preview of the RGB test pattern."""

    def __init__(self, *, width: int, height: int) -> None:
        import tkinter as tk

        self._header = f"P6\n{width} {height}\n255\n".encode("ascii")
        self._window = tk.Tk()
        self._window.title("RoomKit Preview")
        self._window.protocol("WM_DELETE_WINDOW", self.close)
        self._closed = False
        self._image = tk.PhotoImage(master=self._window, width=width, height=height)
        tk.Label(self._window, image=self._image, borderwidth=0).pack()

    def send(self, frame: VideoFrame) -> None:
        self._image.configure(data=self._header + frame.data, format="PPM")
        self._window.update()
        if self._closed:
            raise _PreviewClosedError

    def close(self) -> None:
        if not self._closed:
            self._closed = True
            self._window.destroy()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    output = parser.add_mutually_exclusive_group()
    output.add_argument("--device", help="Virtual camera name or Linux device path")
    output.add_argument(
        "--preview", action="store_true", help="Show a local window without a driver"
    )
    parser.add_argument("--seconds", type=int, default=15)
    args = parser.parse_args()
    if args.seconds <= 0:
        parser.error("--seconds must be positive")

    width, height, fps = 1280, 720, 30
    camera = VirtualCamera(width=width, height=height, fps=fps, device=args.device)
    with closing(_Preview(width=width, height=height)) if args.preview else camera as sink:
        if args.preview:
            print("Share the RoomKit Preview window in your call.", flush=True)
        else:
            print(
                f"Sending a moving turquoise ball to {camera.device} for {args.seconds} s. "
                "If already selected in your call, no action is needed.",
                flush=True,
            )
        for frame in _demo_frames(args.seconds, fps):
            sink.send(frame)
            if args.preview:
                time.sleep(1 / fps)
            else:
                camera.sleep_until_next_frame()
    if not args.preview:
        print(f"Demo finished. Frames dropped by the writer: {camera.frames_dropped}.")


if __name__ == "__main__":
    try:
        main()
    except (_PreviewClosedError, KeyboardInterrupt):
        pass
    except DevicesError as exc:
        hint = (
            ""
            if "--preview" in sys.argv
            else "\nUse --preview for a window without a camera driver."
        )
        sys.exit(f"{exc}{hint}")
