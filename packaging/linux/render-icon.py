#!/usr/bin/env python3
"""Render packaging/linux/maa4linux.png from the upstream MAA logo.

The upstream icon is `src/MaaWpfGui/newlogo.ico` in MaaAssistantArknights; its
256x256 frame is the source for our hicolor icon. This script exists so the
conversion is reproducible; the generated PNG is committed, so neither this
script nor Pillow is needed to build or install Maa4Linux.

Usage:
    python3 packaging/linux/render-icon.py /path/to/newlogo.ico

Requires Pillow (python3 -m pip install pillow).
"""

import sys
from pathlib import Path

from PIL import Image

SIZE = 256
OUTPUT = Path(__file__).with_name("maa4linux.png")


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2

    source = Path(sys.argv[1])
    with Image.open(source) as image:
        image.load()
        if image.size != (SIZE, SIZE):
            print(
                f"error: {source} is {image.size[0]}x{image.size[1]}, expected "
                f"{SIZE}x{SIZE} (is this newlogo.ico?)",
                file=sys.stderr,
            )
            return 1
        image.save(OUTPUT, format="PNG", optimize=True)

    print(f"wrote {OUTPUT}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
