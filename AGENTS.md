# Loupe Contributor & Agent Guide

Loupe is a native Windows x64 screenshot, annotation, pinning, scrolling capture, screen recording, step recorder, and offline OCR utility built with Rust 2024, `windows-rs` 0.62, `tiny-skia` CPU rendering, and DirectWrite text rasterization. It ships as a single static-CRT executable under **GPL-3.0-only**.

## Module Map

| Path | Responsibility |
|---|---|
| `src/app/` | Hidden message window, tray icon, global hotkeys, autostart, shell menu, history search, lifecycle |
| `src/capture/` | SDR (GDI `BitBlt`) and HDR (DXGI Desktop Duplication + tone mapping) screen/region capture |
| `src/overlay/` | Capture overlay, selection, window/UIA control snapping, irregular/multi-window capture, annotation interaction |
| `src/editor/`, `src/render/` | Vector annotation objects, undo/redo, hit testing, CPU rasterization, liquid-glass UI primitives, Phosphor duotone icon registry |
| `src/pin/` | Main-thread image, text, file-card, animated, and live window pins, plus session persistence |
| `src/longshot/`, `src/record/`, `src/steps/` | Scrolling stitch capture, native Media Foundation MP4 / GIF / animated WebP recording & trim, step recorder |
| `src/ocr/`, `src/output/` | Offline PP-OCRv5 & MI-GAN (`--ocr-worker` subprocess), 15-category offline privacy redaction, clipboard/image/PDF export |
| `src/translate/` | Optional user-configured AI translation, vision translate, cloud OCR, formula/document recognition (disabled by default) |
| `src/agent/` | Local CLI, stdio MCP server (10 tools), and named-pipe IPC (`\\.\pipe\loupe-agent`) |
| `src/settings/`, `src/theme/` | TOML config (`%APPDATA%\loupe\config.toml` or portable `<exe_dir>\data\`), DPAPI key encryption, custom-drawn settings panel, themes & DPI |
| `src/update/`, `src/diagnose/` | Dual-signed (Ed25519 + ML-DSA-65) update manifest verification, atomic self-updater, local diagnostics |

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for threading, coordinate systems, and IPC design, and [docs/DECISIONS.md](docs/DECISIONS.md) for architectural tradeoffs.

## Common Commands

Run from the repository root in PowerShell:

| Purpose | Command |
|---|---|
| Fast typecheck | `cargo check --all-targets` |
| Full quality check | `pwsh -File scripts/check.ps1` |
| License & advisory audit | `cargo deny check` |
| Release build | `cargo build --release` |
| Debug run (interactive desktop) | `cargo run` |
| Install to per-user directory | `pwsh -File scripts/install-local.ps1` |
| Download & verify offline OCR models | `pwsh -File scripts/install-models.ps1` (add `-WithInpaint` for MI-GAN) |
| Idle CPU & working set probe | `pwsh -File scripts/perf.ps1 -Seconds 10` |
| Hotkey-to-overlay latency probe | `pwsh -File scripts/perf-capture.ps1 -Exe .\target\debug\loupe.exe` |
| Refresh third-party notices | `pwsh -File scripts/gen-third-party.ps1` |
| Offscreen UI visual QA dumps (`%TEMP%\loupe-visual-qa`) | `cargo test <test_name> -- --ignored --nocapture` (e.g., `panel_visual_dump`, `toolbar_visual_dump`, `ocr_bar_visual_dump`; avoid matching `ocr_live_e2e_and_visual_dump` unless OCR models are installed) |
| Regenerate UI icons | `python scripts/import-phosphor.py` |
| Build Inno Setup installer | `pwsh -File installer/Build-Installer.ps1` |

Standard user install path is `%LOCALAPPDATA%\Programs\Loupe` and data directory is `%APPDATA%\loupe` (or `<exe_dir>\data` when `portable.flag` sits beside `loupe.exe`). Some setups use a custom configured install or data directory; never read, mutate, or overwrite any live installation or data directory during development or tests unless explicitly authorized. Configuration lives in `config.toml`; optional offline OCR models and runtime DLLs live in `models\`.

## Performance Budgets

- **Idle CPU**: 0%. Block waiting on Windows messages; forbid polling threads and periodic idle timers. One-shot timers must cancel on fire.
- **Capture latency**: <= 150 ms from hotkey to first overlay frame at 1080p. Always defer OCR worker warm-up until after the first overlay frame paints.
- **Release binary size**: <= 6 MiB (`target/release/loupe.exe`, static MSVC CRT).
- **Idle working set**: target <= 25 MiB private working set after the OCR subprocess exits (60 s idle timeout).
- **Subprocess isolation**: Never load DirectML in the main process. Offline text OCR and MI-GAN run in `loupe.exe --ocr-worker` so GPU driver memory is reclaimed completely on worker exit. CPU-only ONNX Runtime in the main process is used strictly as a text-OCR fallback when the worker cannot complete a request (spawn/IPC failure, request timeout, or failure cooldown—not on cancellation, shutdown, missing models, or explicit worker recognition errors). MI-GAN never runs ONNX in the main process and falls back to the fast classical inpaint algorithm when the worker or runtime is unavailable.
- **Interaction**: target 60 FPS using local caches and dirty-rect updates; static windows do not repaint.

## Engineering Conventions

- Keep new source files under 500 lines (excluding tests); split files exceeding 800 lines by responsibility when modifying them. Preserve `// SPDX-License-Identifier: GPL-3.0-only` at the top of every Rust source file.
- Maintain backward compatibility when loading older `config.toml` files. When changing UI layouts, ensure rendering, hit-testing, and keyboard navigation share one layout source of truth.
- Route all UI iconography through `src/render/icon/` (`assets/icons/ui/README.md`) rather than hand-drawing ad-hoc paths. Use `overlay::barkit` for overlay status strips and `settings/panel/segmented.rs` for mutually exclusive settings rows.
- Keep dependencies lean (prefer enabling `windows` crate features over adding crates). Run `pwsh -File scripts/gen-third-party.ps1` and `cargo deny check` whenever `Cargo.lock` changes.
- Keep `AGENTS.md` under 16,384 bytes (enforced by `scripts/check.ps1`).

## Hard Boundaries

- **Local-first privacy**: Capture, OCR, privacy redaction, local CLI/MCP (`src/agent/`), and diagnostics remain strictly local. Optional network features (update check and `src/translate/` cloud AI) are disabled by default and only contact user-configured or explicit endpoints when triggered.
- **Manifest & CRT**: Keep `asInvoker` and Per-Monitor V2 DPI awareness in `app.manifest` and `app.dev.manifest`. Keep static MSVC CRT (`+crt-static`) in release builds.
- **Signing keys**: Never commit, log, or embed update signing private keys (`LOUPE_UPDATE_ED25519_KEY`, `LOUPE_UPDATE_MLDSA65_KEY`).
