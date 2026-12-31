# SPDX-License-Identifier: GPL-3.0-only
"""Import official Phosphor Duotone icons (MIT) into assets/icons/ui/ as 24x24 dual-layer SVGs.

Usage:
    python scripts/import-phosphor.py [<path-to-@phosphor-icons/react/dist/defs>]

Reads the built-in `duotone` weight from `@phosphor-icons/react` (256x256 grid) and
scales every path command cleanly onto Loupe's 24x24 optical grid, emitting:
- `data-layer="tone"` (`opacity="0.2"`) for the translucent glass inner fill layer
- primary `fill="currentColor"` path for the crisp optical silhouette
"""
from __future__ import annotations

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent / "assets" / "icons" / "ui"
DEFAULT_DEFS = (
    pathlib.Path.home()
    / ".bun"
    / "install"
    / "cache"
    / "@phosphor-icons"
    / "react@2.1.10@@@1"
    / "dist"
    / "defs"
)

SCALE = 23.6 / 256.0
OFFSET = 0.2
ARITY = dict(m=2, l=2, h=1, v=1, c=6, s=4, q=4, t=2, a=7, z=0)
NUM = re.compile(r"[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?")

# Single source of truth: Loupe icon path -> official Phosphor Duotone icon name (MIT)
PHOSPHOR: dict[str, str] = {
    # 覆盖层工具栏第一行
    "toolbar/move": "Cursor",
    "toolbar/shapes": "Shapes",
    "toolbar/rect": "Square",
    "toolbar/arrow": "ArrowUpRight",
    "toolbar/text": "TextT",
    "toolbar/highlight": "Highlighter",
    "toolbar/blur": "Checkerboard",
    "toolbar/glow": "SunDim",
    "toolbar/loupe": "MagnifyingGlassPlus",
    "toolbar/number": "NumberCircleOne",
    "toolbar/line": "LineSegment",
    "toolbar/ellipse": "Circle",
    "toolbar/freehand": "PencilSimple",
    "toolbar/eraser": "Eraser",
    "toolbar/fill": "PaintBucket",
    "toolbar/undo": "ArrowArcLeft",
    "toolbar/redo": "ArrowArcRight",
    "toolbar/ocr": "Scan",
    "toolbar/pin": "PushPin",
    "toolbar/longshot": "ArrowsOutLineVertical",
    "toolbar/record": "VideoCamera",
    "toolbar/copy": "Copy",
    "toolbar/save": "FloppyDisk",
    "toolbar/quick_save": "DownloadSimple",
    "toolbar/bold": "TextB",
    "toolbar/italic": "TextItalic",
    "toolbar/minus": "Minus",
    "toolbar/plus": "Plus",
    # 模糊 / 马赛克第二行图标
    "toolbar/blur_mosaic": "GridFour",
    "toolbar/blur_diamond": "Diamond",
    "toolbar/blur_hexagon": "Hexagon",
    "toolbar/blur_frosted": "DropHalfBottom",
    "toolbar/blur_gaussian": "Drop",
    "toolbar/blur_solid": "SquareHalf",
    "toolbar/blur_inpaint": "MagicWand",
    "toolbar/blur_rect": "Selection",
    "toolbar/blur_brush": "PaintBrush",
    "toolbar/auto_privacy": "ShieldCheck",
    "toolbar/auto_avatar": "UserCircle",
    "toolbar/auto_all_text": "Article",
    "toolbar/auto_bg": "Eyedropper",
    # 文本第二行开关图标
    "toolbar/text_card": "Textbox",
    "toolbar/text_outline": "TextAa",
    "toolbar/watermark": "Stamp",
    # 溢出菜单与快捷视觉动作
    "toolbar/more": "DotsThreeOutline",
    "toolbar/stroke_weight": "SlidersHorizontal",
    "toolbar/translate": "Translate",
    "toolbar/table_ocr": "Table",
    "toolbar/latex": "Sigma",
    "toolbar/doc_md": "FileMd",
    "toolbar/beautify": "Sparkle",
    # 状态与主栏完成/取消
    "status/check": "Check",
    "status/cross": "X",
    # 设置面板
    "panel/delete": "Trash",
    "panel/general": "Sliders",
    "panel/toolbar": "AppWindow",
    "panel/hotkeys": "Keyboard",
    "panel/save": "FolderSimple",
    "panel/translate": "Translate",
    "panel/appearance": "Palette",
    "panel/about": "Info",
    # 托盘与贴图右键菜单
    "menu/capture": "FrameCorners",
    "menu/custom_area": "SelectionPlus",
    "menu/timer": "Timer",
    "menu/live_window": "Browsers",
    "menu/qr": "QrCode",
    "menu/eye": "Eye",
    "menu/eye_off": "EyeSlash",
    "menu/restore": "ClockCounterClockwise",
    "menu/mouse": "CursorClick",
    "menu/settings": "Gear",
    "menu/power": "Power",
    "menu/edit": "PencilLine",
    "menu/table": "Table",
    "menu/doc": "FileText",
    "menu/barcode": "Barcode",
    "menu/file": "File",
    "menu/code": "Code",
    "menu/crop": "Crop",
    "menu/thumb": "ArrowsInSimple",
    "menu/play": "Play",
    "menu/rotate_cw": "ArrowClockwise",
    "menu/rotate_ccw": "ArrowCounterClockwise",
    "menu/flip_h": "FlipHorizontal",
    "menu/flip_v": "FlipVertical",
    "menu/filter": "CircleHalf",
    "menu/reset": "ArrowUUpLeft",
    "menu/topmost": "ArrowLineUp",
    "menu/lock": "Lock",
    "menu/align_h": "AlignCenterHorizontal",
    "menu/align_v": "AlignCenterVertical",
    "menu/compare": "Columns",
    "menu/steps": "ListNumbers",
}


def fmt(val: float) -> str:
    s = f"{val:.4f}".rstrip("0").rstrip(".")
    return "0" if s in ("", "-0") else s


def scale_path_d(d: str, k: float, offset: float = 0.0) -> str:
    """Scale a 256x256 SVG path `d` string by `k` (with optional centering `offset`), emitting explicit commands."""
    out: list[str] = []
    i = 0
    cmd: str | None = None
    first_move = True
    n_len = len(d)
    while i < n_len:
        ch = d[i]
        if ch.isspace() or ch == ",":
            i += 1
            continue
        if ch.isalpha():
            cmd = ch
            out.append(ch)
            i += 1
            if ch.lower() == "z":
                cmd = None
            continue
        if cmd is None:
            raise ValueError(f"number without command at {i}: {d}")
        low = cmd.lower()
        is_abs = cmd.isupper() or (first_move and low == "m")
        first_move = False
        arity = ARITY[low]
        for idx in range(arity):
            while i < n_len and (d[i].isspace() or d[i] == ","):
                i += 1
            if low == "a" and idx in (3, 4):
                # large-arc-flag and sweep-flag are single 0/1 digits (not scaled)
                out.append(d[i])
                i += 1
                continue
            m = NUM.match(d, i)
            if not m:
                raise ValueError(f"bad number at {i}: {d}")
            val = float(m.group())
            if low == "a" and idx == 2:
                # x-axis-rotation in degrees (not scaled)
                out.append(fmt(val))
            elif low == "a" and idx in (0, 1):
                # rx, ry radii (scaled, never shifted)
                out.append(fmt(val * k))
            else:
                shift = offset if is_abs else 0.0
                out.append(fmt(val * k + shift))
            i = m.end()
        if cmd == "M":
            cmd = "L"
        elif cmd == "m":
            cmd = "l"
        j = i
        while j < n_len and (d[j].isspace() or d[j] == ","):
            j += 1
        if j < n_len and not d[j].isalpha():
            out.append(cmd)
    return " ".join(out)


def extract_duotone_paths(js_src: str) -> list[tuple[str, float | None]]:
    """Extract `(d, opacity)` pairs from the `duotone` entry of a Phosphor `.es.js` file."""
    m = re.search(r'\[\s*"duotone"\s*,(.*?)\n\s*\]', js_src, re.DOTALL)
    if not m:
        raise ValueError("duotone entry not found")
    block = m.group(1)
    paths: list[tuple[str, float | None]] = []
    for obj in re.findall(r'createElement\("path",\s*\{([^}]*)\}\)', block):
        dm = re.search(r'd:\s*"([^"]+)"', obj)
        if not dm:
            continue
        om = re.search(r'opacity:\s*"([^"]+)"', obj)
        op = float(om.group(1)) if om else None
        paths.append((dm.group(1), op))
    if not paths:
        raise ValueError("no paths found in duotone block")
    return paths


def build_svg(paths: list[tuple[str, float | None]]) -> str:
    lines = ['<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">']
    for d, op in paths:
        sd = scale_path_d(d, SCALE, OFFSET)
        if op is not None and op < 0.99:
            lines.append(
                f'  <path fill="currentColor" opacity="{fmt(op)}" data-layer="tone" d="{sd}"/>'
            )
        else:
            lines.append(f'  <path fill="currentColor" d="{sd}"/>')
    lines.append("</svg>\n")
    return "\n".join(lines)


def main() -> None:
    defs_dir = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_DEFS
    if not defs_dir.is_dir():
        raise SystemExit(f"Phosphor defs directory not found: {defs_dir}")
    for rel, ph_name in PHOSPHOR.items():
        src = defs_dir / f"{ph_name}.es.js"
        if not src.is_file():
            raise SystemExit(f"Missing Phosphor icon {ph_name} for {rel}: {src}")
        paths = extract_duotone_paths(src.read_text(encoding="utf-8"))
        dst = ROOT / f"{rel}.svg"
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_text(build_svg(paths), encoding="utf-8", newline="\n")
    print(f"Imported {len(PHOSPHOR)} official Phosphor Duotone (MIT) icons cleanly.")


if __name__ == "__main__":
    main()
