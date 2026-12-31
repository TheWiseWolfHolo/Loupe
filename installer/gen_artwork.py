"""Generate high-DPI Achromatic Crystal artwork for the Loupe Inno Setup installer.

Outputs (300% resolution for crisp rendering on 100%-300% Windows DPI):
  - assets/wizard-side-light.png  (492 x 942)
  - assets/wizard-side-dark.png   (492 x 942)
  - assets/wizard-small-light.png (165 x 165)
  - assets/wizard-small-dark.png  (165 x 165)
"""

from __future__ import annotations

import os
import re
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = Path(__file__).resolve().parent.parent
INSTALLER_DIR = Path(__file__).resolve().parent
OUT_DIR = INSTALLER_DIR / "assets"
LOGO_PATH = ROOT / "assets" / "icons" / "logo-512.png"
CARGO_TOML = ROOT / "Cargo.toml"

USER_FONTS = Path(os.environ.get("LOCALAPPDATA", "")) / "Microsoft" / "Windows" / "Fonts"
SYS_FONTS = Path(r"C:\Windows\Fonts")

# Exact Loupe Achromatic Crystal tokens (matching src/theme/editorial.rs)
THEMES = {
    "light": {
        "surface": (235, 235, 238, 255),     # #EBEBEE mist panel
        "bg": (246, 246, 247, 255),          # #F6F6F7 porcelain gallery
        "border": (212, 212, 218, 255),      # #D4D4DA crisp hairline
        "divider": (220, 220, 225, 255),     # #DCDCE1
        "accent": (20, 20, 22, 255),         # #141416 obsidian
        "accent_text": (17, 17, 19, 255),    # #111113
        "text": (20, 20, 22, 255),           # #141416 obsidian ink
        "text_dim": (102, 102, 108, 255),    # #66666C neutral muted ink
        "grid": (20, 20, 22, 20),
        "bracket": (20, 20, 22, 115),
        "shadow": (17, 17, 19, 34),
        "pill_bg": (255, 255, 255, 255),
    },
    "dark": {
        "surface": (32, 32, 35, 255),        # #202023 smoked graphite
        "bg": (20, 20, 22, 255),             # #141416 obsidian
        "border": (60, 60, 66, 255),         # #3C3C42
        "divider": (52, 52, 58, 255),        # #34343A
        "accent": (244, 244, 246, 255),      # #F4F4F6 crystal white
        "accent_text": (255, 255, 255, 255), # #FFFFFF
        "text": (244, 244, 246, 255),        # #F4F4F6 snow ink
        "text_dim": (152, 152, 158, 255),    # #98989E titanium muted ink
        "grid": (255, 255, 255, 16),
        "bracket": (244, 244, 246, 120),
        "shadow": (0, 0, 0, 115),
        "pill_bg": (24, 24, 27, 255),
    },
}


def read_version() -> str:
    text = CARGO_TOML.read_text(encoding="utf-8")
    m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
    return m.group(1) if m else "0.22.0"


def load_font(candidates: list[Path], size: int) -> ImageFont.FreeTypeFont:
    for p in candidates:
        if p.exists():
            return ImageFont.truetype(str(p), size=size)
    return ImageFont.load_default()


def make_side_image(mode: str, version: str) -> Image.Image:
    t = THEMES[mode]
    # Render at 2x target (984 x 1884) then Lanczos downsample to 492 x 942
    W, H = 984, 1884
    img = Image.new("RGBA", (W, H), t["surface"])
    draw = ImageDraw.Draw(img, "RGBA")

    # Subtle optical crop-grid lines in upper background
    grid_step = 96
    for x in range(grid_step, W, grid_step):
        draw.line([(x, 0), (x, 760)], fill=t["grid"], width=2)
    for y in range(grid_step, 760, grid_step):
        draw.line([(0, y), (W, y)], fill=t["grid"], width=2)

    # Soft fade-out mask for the grid towards lower half
    fade = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    fdraw = ImageDraw.Draw(fade)
    sr, sg, sb, _ = t["surface"]
    for y in range(420, 780):
        alpha = int(255 * (y - 420) / (780 - 420))
        fdraw.line([(0, y), (W, y)], fill=(sr, sg, sb, alpha))
    img = Image.alpha_composite(img, fade)
    draw = ImageDraw.Draw(img, "RGBA")

    # Optical viewfinder corner brackets framing the upper badge area
    bx0, by0, bx1, by1 = 212, 212, W - 212, 704
    arm = 42
    bw = 5
    draw.line([(bx0, by0 + arm), (bx0, by0), (bx0 + arm, by0)], fill=t["bracket"], width=bw)
    draw.line([(bx1 - arm, by0), (bx1, by0), (bx1, by0 + arm)], fill=t["bracket"], width=bw)
    draw.line([(bx0, by1 - arm), (bx0, by1), (bx0 + arm, by1)], fill=t["bracket"], width=bw)
    draw.line([(bx1 - arm, by1), (bx1, by1), (bx1, by1 - arm)], fill=t["bracket"], width=bw)

    # Center logo with gentle soft shadow
    logo_size = 336
    logo = Image.open(LOGO_PATH).convert("RGBA").resize((logo_size, logo_size), Image.Resampling.LANCZOS)
    lx = (W - logo_size) // 2
    ly = 290

    shadow_layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    sdraw = ImageDraw.Draw(shadow_layer)
    sdraw.rounded_rectangle(
        [lx + 4, ly + 18, lx + logo_size - 4, ly + logo_size + 18],
        radius=74,
        fill=t["shadow"],
    )
    shadow_layer = shadow_layer.filter(ImageFilter.GaussianBlur(radius=28))
    img = Image.alpha_composite(img, shadow_layer)
    img.alpha_composite(logo, (lx, ly))
    draw = ImageDraw.Draw(img, "RGBA")

    # System / open fonts only
    font_brand = load_font(
        [
            SYS_FONTS / "seguisb.ttf",
            SYS_FONTS / "SegUIVar.ttf",
            SYS_FONTS / "segoeui.ttf",
            SYS_FONTS / "msyhbd.ttc",
        ],
        size=114,
    )
    font_sub = load_font(
        [
            SYS_FONTS / "msyh.ttc",
            SYS_FONTS / "segoeui.ttf",
        ],
        size=40,
    )
    font_mono = load_font(
        [
            SYS_FONTS / "CascadiaMono.ttf",
            USER_FONTS / "CascadiaMono.ttf",
            SYS_FONTS / "consola.ttf",
        ],
        size=34,
    )
    font_item = load_font(
        [
            SYS_FONTS / "msyh.ttc",
            SYS_FONTS / "segoeui.ttf",
        ],
        size=36,
    )
    font_foot = load_font(
        [
            SYS_FONTS / "msyh.ttc",
            SYS_FONTS / "segoeui.ttf",
        ],
        size=30,
    )

    # Brand Title: Loupe
    brand_text = "Loupe"
    bbox = draw.textbbox((0, 0), brand_text, font=font_brand)
    tw = bbox[2] - bbox[0]
    draw.text(((W - tw) // 2, 796), brand_text, font=font_brand, fill=t["text"])

    # Tagline
    sub_text = "Windows 原生截图与离线识别"
    sbbox = draw.textbbox((0, 0), sub_text, font=font_sub)
    stw = sbbox[2] - sbbox[0]
    draw.text(((W - stw) // 2, 954), sub_text, font=font_sub, fill=t["text_dim"])

    # Version pill (true geometric center)
    pill_text = f"v{version} · x64"
    pbbox = draw.textbbox((0, 0), pill_text, font=font_mono)
    ptw = pbbox[2] - pbbox[0]
    pill_h = 74
    pad_x = 42
    px0 = (W - ptw) // 2 - pad_x
    py0 = 1046
    px1 = px0 + ptw + pad_x * 2
    py1 = py0 + pill_h
    draw.rounded_rectangle([px0, py0, px1, py1], radius=pill_h // 2, fill=t["pill_bg"], outline=t["border"], width=2)
    draw.text(((px0 + px1) // 2, (py0 + py1) // 2), pill_text, font=font_mono, fill=t["accent_text"], anchor="mm")

    # Thin horizontal optical divider
    draw.line([(136, 1210), (W - 136, 1210)], fill=t["divider"], width=2)

    # Three capability lines
    features = [
        "截图、贴图、标注与隐私打码",
        "长截图与原生 MP4 / GIF 录屏",
        "离线 OCR 与本机 CLI / MCP",
    ]
    fy = 1296
    for feat in features:
        dot_r = 7
        dot_x = 176
        dot_y = fy + 26
        draw.ellipse([dot_x - dot_r, dot_y - dot_r, dot_x + dot_r, dot_y + dot_r], fill=t["accent"])
        draw.text((dot_x + 30, fy), feat, font=font_item, fill=t["text_dim"])
        fy += 88

    # Quiet footer note
    foot_text = "GPL-3.0 开源  ·  本地优先运行"
    fbbox = draw.textbbox((0, 0), foot_text, font=font_foot)
    ftw = fbbox[2] - fbbox[0]
    draw.text(
        ((W - ftw) // 2, H - 118),
        foot_text,
        font=font_foot,
        fill=(t["text_dim"][0], t["text_dim"][1], t["text_dim"][2], 200),
    )

    # Crisp 2px right-edge divider (becomes 1px after 2x downsample)
    draw.line([(W - 1, 0), (W - 1, H)], fill=t["divider"], width=2)

    return img.resize((492, 942), Image.Resampling.LANCZOS).convert("RGB")


def make_small_image(mode: str) -> Image.Image:
    t = THEMES[mode]
    # 165 x 165 (300% of 55 x 55) on matching header bg for clean rendering
    S = 165
    canvas = Image.new("RGBA", (S, S), t["bg"])
    icon_sz = 128
    logo = Image.open(LOGO_PATH).convert("RGBA").resize((icon_sz, icon_sz), Image.Resampling.LANCZOS)
    off = (S - icon_sz) // 2
    canvas.alpha_composite(logo, (off, off))
    return canvas.convert("RGB")


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    version = read_version()
    for mode in ("light", "dark"):
        side = make_side_image(mode, version)
        side.save(OUT_DIR / f"wizard-side-{mode}.png", format="PNG", optimize=True)
        small = make_small_image(mode)
        small.save(OUT_DIR / f"wizard-small-{mode}.png", format="PNG", optimize=True)
    print(f"Generated installer artwork for Loupe v{version} in {OUT_DIR}")


if __name__ == "__main__":
    main()
