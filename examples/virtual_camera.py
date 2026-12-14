"""Show moving color bars in a window or send them to an installed virtual camera."""

from __future__ import annotations

import argparse
import sys
import time
from contextlib import closing

import numpy as np
from roomkit.video import VideoFrame

from roomkit_devices import DevicesError, VirtualCamera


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
    colors = np.array(
        [
            [235, 235, 235],
            [235, 235, 16],
            [16, 235, 235],
            [16, 235, 16],
            [235, 16, 235],
            [235, 16, 16],
            [16, 16, 235],
            [16, 16, 16],
        ],
        dtype=np.uint8,
    )
    row = colors.repeat(width // len(colors), axis=0)
    pixels = np.empty((height, width, 3), dtype=np.uint8)
    camera = VirtualCamera(width=width, height=height, fps=fps, device=args.device)
    with closing(_Preview(width=width, height=height)) if args.preview else camera as sink:
        if args.preview:
            print("Share the RoomKit Preview window in your call.", flush=True)
        else:
            print(f"Select {camera.device} in the call.", flush=True)
        for i in range(args.seconds * fps):
            pixels[:] = row
            x = i * 8 % width
            pixels[:, x : x + 8] = 255
            frame = VideoFrame(
                data=pixels.tobytes(), width=width, height=height, codec="raw_rgb24", sequence=i
            )
            sink.send(frame)
            if args.preview:
                time.sleep(1 / fps)
            else:
                camera.sleep_until_next_frame()


if __name__ == "__main__":
    try:
        main()
    except _PreviewClosedError:
        pass
    except DevicesError as exc:
        hint = (
            ""
            if "--preview" in sys.argv
            else "\nUse --preview for a window without a camera driver."
        )
        sys.exit(f"{exc}{hint}")
