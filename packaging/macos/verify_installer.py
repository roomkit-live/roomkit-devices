"""Check the product archive and preview Installer choices without installing anything."""

from __future__ import annotations

import platform
import plistlib
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

# Receipt IDs and bundle paths must survive upgrades.
COMPONENTS = {
    "camera": ("Camera.pkg", "com.roomkit.devices", "Applications/RoomKit Devices.app"),
    "audio": (
        "Audio.pkg",
        "com.roomkit.devices.audio-driver",
        "Library/Audio/Plug-Ins/HAL/RoomKit Audio.driver",
    ),
}


def verify_components(root: Path, version: str) -> None:
    product = ET.parse(root / "Distribution")
    for choice, (filename, bundle, path) in COMPONENTS.items():
        receipt = f"com.roomkit.devices.pkg.{choice}"
        info = ET.parse(root / filename / "PackageInfo").getroot()
        ref = product.find(f"./pkg-ref[@id='{receipt}'][@version='{version}']")
        if (
            info.get("identifier") != receipt
            or info.get("version") != version
            or info.get("relocatable") != "false"
            or info.get("install-location") != "/"
            or info.find(f"./bundle[@id='{bundle}'][@path='./{path}']") is None
            or info.find(f"./upgrade-bundle/bundle[@id='{bundle}']") is None
            or ref is None
            or ref.text != f"#{filename}"
            or product.find(f"./choice[@id='{choice}']/pkg-ref[@id='{receipt}']") is None
        ):
            raise SystemExit(f"Invalid {choice} package or upgrade metadata")
    print(f"Verified camera and microphone receipts, destinations and versions ({version}).")


def preview_choices(pkg: Path, work: Path) -> None:
    # The Intel CI runner cross-compiles the Apple silicon package.
    if platform.machine() != "arm64":
        return
    changes = work / "choices.plist"
    for omit in (None, "audio", "camera"):
        request = []
        if omit:
            request.append(
                {"choiceIdentifier": omit, "choiceAttribute": "selected", "attributeSetting": 0}
            )
        changes.write_bytes(plistlib.dumps(request))
        result = subprocess.check_output(
            [
                "/usr/sbin/installer",
                "-pkg",
                str(pkg),
                "-target",
                "/",
                "-showChoicesAfterApplyingChangesXML",
                str(changes),
            ]
        )
        selected = {
            entry["choiceIdentifier"]
            for entry in plistlib.loads(result)
            if entry["choiceAttribute"] == "selected" and entry["attributeSetting"]
        }
        if selected != set(COMPONENTS).difference([omit]):
            raise SystemExit(f"Unexpected installation choices when omitting {omit}: {selected}")
    print("Verified both components together, camera alone and microphone alone.")


if __name__ == "__main__":
    archive = Path(sys.argv[1])
    verify_components(archive.parent / "inspect", sys.argv[2])
    preview_choices(archive, archive.parent)
