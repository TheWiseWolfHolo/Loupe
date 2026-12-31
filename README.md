<div align="center">

<img src="assets/icons/logo-512.png" alt="Loupe icon" width="96" height="96">

# Loupe

**Native Windows x64 screenshot, annotation, pinning, scrolling capture, screen recording, and offline OCR utility.**

English | [简体中文](README.zh-CN.md)

[![License: GPL-3.0-only](https://img.shields.io/badge/license-GPL--3.0--only-blue.svg)](LICENSE)
[![Platform: Windows x64](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)](#download--quick-start)
[![Rust 2024](https://img.shields.io/badge/rust-2024%20edition-orange.svg)](#build-from-source)

</div>

Loupe is written in Rust using `windows-rs`, `tiny-skia`, and DirectWrite. It ships as a single static-CRT executable (~5.3 MiB, `<= 6 MiB` budget) with zero external runtime dependencies, 0% idle CPU usage, no telemetry, and no account requirement. Core capture, annotation, privacy redaction, recording, and offline OCR run locally on your machine.

<div align="center">
<table>
  <tr>
    <td><img src="docs/images/settings-light.png" alt="Loupe Settings (Light)" width="420"></td>
    <td><img src="docs/images/settings-dark.png" alt="Loupe Settings (Dark)" width="420"></td>
  </tr>
  <tr>
    <td align="center">Settings Panel (Light, Achromatic Crystal)</td>
    <td align="center">Settings Panel (Dark, Achromatic Crystal)</td>
  </tr>
</table>
</div>

## Features

### Capture & Selection
- **Precision capture**: Region selection, window snapping, and UI Automation (UIA) control-level snapping (`Tab` toggles control snap; scroll wheel climbs the UIA tree). Includes a `13×13` pixel magnifier and live `HEX`/`RGB` color picker (`C` copies color, `Shift` switches format, `Alt+C` copies screen coordinates).
- **SDR & HDR displays**: GDI `BitBlt` for SDR monitors and DXGI Desktop Duplication (scRGB FP16 with per-display SDR white-level tone mapping) for HDR and mixed-monitor setups.
- **Flexible capture modes (`Q`)**: Rectangle, freehand lasso, polygon cutout, and `Ctrl+Click` multi-window transparent capture.
- **Global quick mouse capture**: Hold `Win` and drag anywhere on screen without opening the full overlay: left-drag pins to screen, middle-drag copies the image, right-drag copies OCR text (toggleable in Settings -> Tuning).
- **Series & repeat workflows**: Multi-copy from one frozen frame (`Ctrl+Enter`), vertical stitch series (`Ctrl+Shift+Enter`), exact pixel dimension entry (`Ctrl+G`), repeat previous rectangle (`Ctrl+R`), private single-shot (`Ctrl+Shift+P` skips history and disables cloud actions), and optional rounded-corner shadow beautify (`B`, `[` / `]`).
- **Screenshot history**: Keeps up to 20 full-screen captures locally for `,` / `.` browsing and full-text OCR search. Redactions (mosaic, blur, solid fill, smart erase) are baked into the base frame before storing to history.

### Annotation, 7 Erase/Blur Modes & 15-Category Offline Privacy Redaction
- **Vector annotation suite**: Rectangle, ellipse, line (straight/wavy/multi-vertex polyline), 5 arrow styles, freehand pen, rectangular & brush highlighter, numbered/check/cross badges (5 styles, 5 serial formats), spotlight glow, magnifier loupe, text (card background, outline, full CJK IME candidate positioning), eraser, and topmost watermark.
- **7 erase & blur modes (`M`)**: Pixel mosaic, diamond mosaic, hexagon mosaic, frosted glass, Gaussian blur, solid fill (supports automatic surrounding background color sampling), and smart erase (built-in dual-pyramid Telea FMM, or optional on-demand offline **MI-GAN** ONNX model ~27 MB in `--ocr-worker`).
- **15-category offline privacy redaction**: Pure-Rust local detector on top of offline OCR & QR detection covering phone numbers, emails, 18-digit ID numbers, bank cards, IPv4/IPv6/MAC addresses, local user paths, API keys/tokens/JWT/Bearer/query secrets, WeChat/QQ handles, currency amounts & order IDs, license plates, street addresses, QR codes, avatars, faces, and full-text redaction.

<div align="center">
  <img src="docs/images/toolbar-dark.png" alt="Loupe Floating Annotation Toolbar and Popovers" width="660">
</div>

### Desktop Pins
- **Pin anything**: Pin capture selections, clipboard images/text, File Explorer selected files/folders (`` Alt+` `` or optional HKCU Explorer context menu), animated GIF/WebP, or live updating windows (`Alt+W`).
- **Pin superpowers**: Mouse-centered zoom, opacity adjustment, thumbnail collapse (`R` / `M`), click-through (`Ctrl+T`), always-on-top toggle (`T`), lock (`L`), rotate/flip/grayscale/invert/brightness (`1`–`8`, `0` reset), in-place recapture & diff compare (`F5`), re-edit annotations (`Space`), paste-replace (`Ctrl+V`), hide self/others (`B`/`V`), shake-to-hide others, virtual desktop spanning, pin groups, and session restore on startup.
- **Specialized pins**: Tall pins get a floating right-edge scrollbar and viewport-sliced unbounded zoom; text pins re-typeset sharply at any zoom with direct text selection; file and folder cards open on double-click and support `Ctrl+Drag` drag-out to other applications.

### Scrolling Capture (Longshot), Native Recording & Step Recorder
- **Scrolling capture**: Manual or smooth auto-scroll (`G`), horizontal scrolling mode (`H`), reverse-scroll deduplication, live preview with 1:1 hover crop loupe (`Shift` for 1px fine tuning), auto-crop (`A`), margin trimming, and direct edit/OCR/pin/save.
- **Native screen recording**: Region capture to Windows Media Foundation **H.264 MP4**, **GIF**, or **animated WebP** with no external FFmpeg dependency. Supports 15 / 24 / 30 / 60 FPS, Quality / Balanced / Size presets, streaming disk writes (no fixed duration cap), WASAPI system audio loopback + microphone mixing with 0%–200% gain steppers, cursor & click ripple overlay, keystroke HUD, and post-recording trim & speed control.
- **Step recorder**: Captures click steps with cropped/full window frames and exports Markdown, PDF, or a stitched desktop pin.

### Offline OCR, Optional Cloud AI & Local CLI / MCP Server
- **Offline PP-OCRv5 & in-process QR/barcode**: Local PP-OCRv5 ONNX Runtime inference (`rapidocr-core`) runs in a short-lived `loupe.exe --ocr-worker` subprocess (DirectML GPU or CPU; exits after 60 s idle to reclaim 100% of GPU driver memory, with CPU-only in-process fallback if the worker is unavailable), while QR decoding (`rqrr`) and 1D barcode decoding (built-in pure Rust) run directly in-process. Drag-select text directly on the overlay or pins, copy as smart layout, raw lines, Markdown, or TSV table, and apply non-destructive highlight/wavy/underline/strikethrough text markup.
- **Optional cloud translation & OCR (disabled by default)**: Configure your own OpenAI Chat Completions, OpenAI Responses, Gemini, Claude, or Mistral OCR endpoint in Settings -> Model (or `config.toml`) for text translation, vision translate, cloud OCR, LaTeX / Word OMML formula recognition, and document-to-Markdown. Stored API keys are encrypted at rest with Windows **DPAPI** (`dpapi:v1:`) and stripped automatically on config export.
- **Local CLI & 10-tool MCP server**: Local-only IPC over named pipe `\\.\pipe\loupe-agent` (4 concurrent instances) and stdio MCP (`loupe mcp`, supporting protocol `2026-07-28` and `2025-11-25`).
  - CLI commands: `capture`, `ocr`, `windows`, `ui-tree`, `select`, `pin`, `steps start --wait`, `history`, `point`, `doctor`, `mcp`.
  - 10 MCP tools: `capture_screen`, `capture_window`, `list_windows`, `ocr_image`, `read_ui_tree`, `ask_user_to_select`, `pin_image`, `record_user_steps`, `search_history`, `point_at`.

<div align="center">
<table>
  <tr>
    <td><img src="docs/images/ocr-bar-dark.png" alt="Loupe OCR Action Bar" width="420"></td>
    <td><img src="docs/images/history-search-dark.png" alt="Loupe History Search" width="420"></td>
  </tr>
  <tr>
    <td align="center">Offline OCR Action Bar & Export Menu</td>
    <td align="center">Local Screenshot History Full-Text Search</td>
  </tr>
</table>
</div>

## Keyboard Shortcuts

### Global Hotkeys (Configurable in Settings -> Hotkeys)

| Shortcut | Action |
| --- | --- |
| `Ctrl+1` | Start screenshot capture |
| `Ctrl+2` | Pin clipboard image/text (or pin selection inside overlay) |
| `Ctrl+Shift+2` | Show / hide all pins |
| `Ctrl+3` | Restore most recently closed pin |
| `Alt+1` | Custom screenshot |
| `Alt+W` | Live window pin |
| `` Alt+` `` | Pin selected file or folder from File Explorer |
| `Ctrl+Alt+R` | Start screen recording |
| `Ctrl+Alt+T` | Toggle active window always-on-top |
| `Win + Left / Middle / Right Drag` | Global quick capture: Pin / Copy image / Copy OCR text |

### Capture Overlay

| Shortcut | Action |
| --- | --- |
| `Q` | Cycle capture mode (Rectangle / Lasso / Polygon / Multi-Window) |
| `F` / `Ctrl+A` | Select current monitor (`Ctrl+A` twice selects entire virtual desktop) |
| `R` / `Shift+R` | Select last region / cycle recent 20 regions |
| `Tab` | Toggle UIA control snap (before selection) / Rect <-> Ellipse / Line style / Polyline arrow |
| `W` `A` `S` `D` or Arrows | Move cursor 1px (before selection) |
| Arrows / `Ctrl+Arrows` / `Shift+Arrows` | Move selection 1px / Expand edge 1px / Shrink edge 1px |
| `C` / `Shift` / `Alt+C` | Copy magnifier color / Toggle HEX & RGB / Copy cursor coordinates |
| `1`–`9`, `0`, `V`, `E` | Rect (`1`), Ellipse (`2`), Line (`3`), Arrow (`4`), Freehand (`5`), Highlighter (`6`), Blur (`7`), Text (`8`), Number (`9`), Spotlight (`0`), Move (`V`), Eraser (`E`) |
| `M` | Cycle 7 blur/erase modes (when Blur tool or object is active) |
| `Z` / `X` / `Shift+B` | Increment / decrement badge serial number / cycle 5 badge styles |
| `Shift+W` / `Alt+W` | Toggle watermark / edit watermark text |
| `B` / `[` `]` | Toggle rounded-corner shadow beautify / decrease or increase corner radius |
| `G` / `P` / `` ` `` | Rule-of-thirds grid / Relative coordinates / Toggle captured cursor |
| `,` / `.` | Step backward / forward through local screenshot history |
| `Ctrl+Z` / `Ctrl+Y` (`Ctrl+Shift+Z`) / `Ctrl+Shift+Del` | Undo / Redo / Clear all annotations |
| `L` | Start scrolling capture (Longshot) |
| `O` / `Shift+C` | Run offline OCR on selection |
| `Shift+Q` / `Shift+E` | Quick OCR table (TSV) / structured document (Markdown) |
| `Enter` / `Ctrl+C` | Copy image and finish |
| `Ctrl+2` / `Ctrl+T` | Pin selection to desktop |
| `Ctrl+S` / `Ctrl+Shift+S` | Save As / Quick Save |
| `Ctrl+Shift+C` | Copy image as Markdown Base64 |
| `Ctrl+Shift+1` | Recapture current overlay (capture Loupe's own UI) |
| `Ctrl+Enter` / `Ctrl+Shift+Enter` / `Backspace` | Continuous multi-copy / Vertical stitch series / Undo last stitched piece |
| `Ctrl+G` | Enter exact selection pixel width and height |
| `Ctrl+R` | Repeat previous rectangular capture on the same window |
| `Ctrl+Shift+P` | Private single-shot (skip history and disable cloud actions) |
| `F5` | Refresh underlying screen capture while keeping selection & annotations |
| `Esc` / `Ctrl+W` | Cancel / close overlay |

### Pin Windows

| Shortcut | Action |
| --- | --- |
| `1` / `2` (or Numpad) | Rotate 90° clockwise / counter-clockwise |
| `3` / `4` (or Numpad) | Flip horizontal / vertical |
| `5` / `6` (or Numpad) | Toggle grayscale / invert colors |
| `7` / `8` (or Numpad) | Increase / decrease brightness |
| `0` (or Numpad) | Reset all transforms, effects, zoom, and opacity |
| `R` / `M` / Double-click | Collapse to thumbnail / expand |
| `H` | Toggle annotations visibility |
| `T` / `Ctrl+T` | Toggle always-on-top / click-through |
| `L` | Lock / unlock pin |
| `Y` | Toggle pin border & shadow |
| `B` / `V` | Hide current pin / hide all other pins |
| `P` | Pause / resume GIF or animated WebP |
| `F5` | In-place recapture & diff comparison |
| `Space` | Re-edit annotations on this pin |
| `O` (`Ctrl+O`) / `E` | Interactive OCR selection / toggle OCR overlay |
| `Shift+C` / `Shift+Q` / `Shift+E` / `Shift+D` | Copy OCR text / table TSV / doc Markdown / decode QR & barcode |
| `Alt+C` | Pick color under cursor |
| `Ctrl+C` / `Ctrl+V` | Copy image (or text/file path) / Paste-replace from clipboard |
| `Ctrl+S` / `Ctrl+Shift+S` | Save image / Quick Save |
| `=` (`+`) / `-` / Wheel | Zoom in / out (`Shift+Wheel` for 1% fine zoom) |
| `[` / `]` / `Ctrl+Wheel` | Decrease / increase opacity |
| `Tab` / `Shift+Tab` | Focus next / previous pin |
| `Esc` / `Ctrl+W` | Close pin (supports optional double-Esc confirmation) |
| `Shift+Esc` / `Ctrl+D` | Destroy pin permanently without history |

### Scrolling Capture (Longshot)

| Shortcut | Action |
| --- | --- |
| `G` | Toggle smooth auto-scroll |
| `H` | Toggle horizontal scrolling capture |
| `A` | Toggle auto-crop |
| `K` / `J` (`Shift+K` / `Shift+J`, `R`) | Crop top / bottom edge (hold `Shift` to undo, `R` resets crop) |
| `M` | Adjust capture region |
| `E` / `Shift+C` | Open in annotation editor / Run offline OCR |
| `Enter` / `Ctrl+2` (`Ctrl+T`) / `Ctrl+Shift+S` | Copy / Pin / Quick Save |
| `Esc` / `Ctrl+W` | Cancel |

## Download & Quick Start

1. Download the latest release from [GitHub Releases](https://github.com/TheWiseWolfHolo/Loupe/releases):
   - **`loupe-v<version>-x86_64-windows.exe`**: Standalone executable (no external VC++ runtime needed).
   - **`loupe-v<version>-x86_64-portable.zip`**: Portable package with `portable.flag` (stores config, history, pins, and models in `.\data\`), license files, and `scripts/install-models.ps1`.
2. **Windows SmartScreen note**: Loupe is built openly without a paid commercial Authenticode certificate. On first run, Windows SmartScreen may show *"Windows protected your PC"*. Verify the file hash against `SHA256SUMS.txt` (or build from source), then click **More info -> Run anyway**.
3. **Optional offline OCR & MI-GAN models**: Release archives intentionally do not bundle third-party model weights or Microsoft's proprietary `DirectML.dll`. Run the SHA-256 verified downloader when you want offline OCR or offline AI erase:

```powershell
# Download PP-OCRv5 models + ONNX Runtime + DirectML into %APPDATA%\loupe\models
pwsh -File scripts/install-models.ps1

# Also download optional MI-GAN offline AI erase model (~27 MB)
pwsh -File scripts/install-models.ps1 -WithInpaint

# Portable mode: target .\data\models beside loupe.exe
pwsh -File scripts/install-models.ps1 -ModelsDir .\data\models
```

4. **Portable mode**: Create an empty `portable.flag` file in the same directory as `loupe.exe`. Loupe will store `config.toml`, pins, history, and `models\` in `<exe_dir>\data\` instead of `%APPDATA%\loupe\`.

## Build from Source

Requires Windows 10/11 x64, Rust stable (2024 edition), and MSVC C++ Build Tools.

```powershell
# Build release binary (static MSVC CRT)
cargo build --release

# Run quality checks (fmt, clippy, headless unit tests)
pwsh -File scripts/check.ps1

# Audit crate licenses & security advisories
cargo deny check

# Install to %LOCALAPPDATA%\Programs\Loupe (per-user, no UAC)
pwsh -File scripts/install-local.ps1
```

### Dual-Signed Updates & Custom Release Channels

In-app update checks are **disabled by default** and target GitHub Releases (`latest.json`). Every update manifest must pass **both** Ed25519 and FIPS 204 ML-DSA-65 signature verification plus binary SHA-256 verification. Forks or custom distributions can override the manifest URL (standard HTTPS port 443) and embedded public keys at compile time using `LOUPE_UPDATE_MANIFEST_URL`, `LOUPE_UPDATE_ED25519_PUBKEY`, and `LOUPE_UPDATE_MLDSA65_PUBKEY`, and generate keys/manifests with `cargo run --example update-keygen -- --out <dir-outside-repo>` and `cargo run --example update-sign`.

## Documentation & Community

- [Architecture](docs/ARCHITECTURE.md): threading model, coordinate spaces, HDR capture, and IPC
- [Decisions](docs/DECISIONS.md): key engineering tradeoffs
- [Contributing](CONTRIBUTING.md): setup, coding conventions, and PR checklist
- [Security Policy](SECURITY.md): local-first security model and vulnerability reporting
- [Third-Party Notices](THIRD-PARTY.md): Rust crate licenses, Phosphor icons, and optional models/runtimes

## License & Attribution

Loupe is licensed under the **GNU General Public License v3.0 only (`GPL-3.0-only`)**. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Loupe originally started as a fork of [AirSnip (轻截)](https://github.com/bd-dxg/airsnip) (`GPL-3.0-only`) and is independently developed and maintained with its upstream AirSnip Git history preserved.
