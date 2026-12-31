# SPDX-License-Identifier: GPL-3.0-only
"""Pack Loupe's high-resolution master PNG icon into multi-size Windows ICO + logo-512.png.

Usage:
    python scripts/gen-app-icon.py [<source-png>]

Defaults to `assets/icons/logo-512.png` if no source path is passed.
Automatically trims excess transparent margin, centers with balanced 5% optical padding,
applies gentle per-size unsharp sharpening for 16..32px taskbar/tray clarity, and writes
all 8 PNG-in-ICO frames (16, 20, 24, 32, 48, 64, 128, 256) to `assets/icons/app.ico`.
"""
from __future__ import annotations

import io
import pathlib
import struct
import sys
from PIL import Image, ImageFilter

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "assets" / "icons"
SIZES = [16, 20, 24, 32, 48, 64, 128, 256]


def normalize_master(src: Image.Image, target: int = 1024, margin_ratio: float = 0.045) -> Image.Image:
    im = src.convert("RGBA")
    # Clean faint < 6/255 alpha fringe before bounding-box trim
    r, g, b, a = im.split()
    a_clean = a.point(lambda v: 0 if v < 6 else v)
    im = Image.merge("RGBA", (r, g, b, a_clean))
    bbox = im.getbbox()
    if bbox:
        im = im.crop(bbox)
    side = max(im.width, im.height)
    inner = max(1, int(round(target * (1.0 - margin_ratio * 2.0))))
    scale = inner / side
    nw = max(1, int(round(im.width * scale)))
    nh = max(1, int(round(im.height * scale)))
    resized = im.resize((nw, nh), Image.LANCZOS)
    canvas = Image.new("RGBA", (target, target), (0, 0, 0, 0))
    canvas.alpha_composite(resized, ((target - nw) // 2, (target - nh) // 2))
    return canvas


def encode_ico_frame(master: Image.Image, sz: int) -> bytes:
    frame = master.resize((sz, sz), Image.LANCZOS)
    if sz <= 24:
        frame = frame.filter(ImageFilter.UnsharpMask(radius=0.55, percent=135, threshold=2))
    elif sz <= 32:
        frame = frame.filter(ImageFilter.UnsharpMask(radius=0.65, percent=115, threshold=2))
    buf = io.BytesIO()
    frame.save(buf, format="PNG", optimize=True)
    return buf.getvalue()


def write_ico(master: Image.Image, dst: pathlib.Path) -> list[int]:
    blobs = [encode_ico_frame(master, sz) for sz in SIZES]
    head = struct.pack("<HHH", 0, 1, len(SIZES))
    offset = 6 + 16 * len(SIZES)
    entries = bytearray()
    for sz, blob in zip(SIZES, blobs):
        dim = 0 if sz == 256 else sz
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
    dst.write_bytes(head + bytes(entries) + b"".join(blobs))
    return [len(b) for b in blobs]


def main() -> None:
    src_path = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else (OUT / "logo-512.png")
    if not src_path.is_file():
        raise SystemExit(f"Source icon PNG not found: {src_path}")
    master = normalize_master(Image.open(src_path))
    OUT.mkdir(parents=True, exist_ok=True)
    master.resize((512, 512), Image.LANCZOS).save(OUT / "logo-512.png", optimize=True)
    sizes = write_ico(master, OUT / "app.ico")
    print(f"Packed app.ico ({len(sizes)} frames, {sum(sizes)} bytes) and logo-512.png from {src_path.name}")


if __name__ == "__main__":
    main()
