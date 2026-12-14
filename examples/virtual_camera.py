"""Send moving color bars to an installed virtual camera without opening a webcam."""

from __future__ import annotations

import argparse

import numpy as np
from roomkit.video import VideoFrame

from roomkit_devices.video import VirtualCamera


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", help="Virtual camera name or Linux device path")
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
    with VirtualCamera(width=width, height=height, fps=fps, device=args.device) as camera:
        print(f"Select {camera.device} in the call.", flush=True)
        for i in range(args.seconds * fps):
            pixels[:] = row
            x = i * 8 % width
            pixels[:, x : x + 8] = 255
            frame = VideoFrame(
                data=pixels.tobytes(), width=width, height=height, codec="raw_rgb24", sequence=i
            )
            camera.write(frame)
            camera.sleep_until_next_frame()


if __name__ == "__main__":
    main()
