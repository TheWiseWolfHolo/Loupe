# Contributing to Loupe

Thank you for your interest in contributing to Loupe.

## Prerequisites

- **OS**: Windows 10/11 (x64)
- **Toolchain**: Rust stable (2024 edition) with the `x86_64-pc-windows-msvc` target and Visual Studio C++ Build Tools
- **Optional tools**:
  - `cargo-deny` (`cargo install cargo-deny`) for license and advisory audits
  - Python 3 + Pillow (`pip install pillow`) if editing installer artwork (`installer/gen_artwork.py`) or UI icons (`scripts/import-phosphor.py`)
  - Inno Setup 6 (`ISCC.exe`) if building the optional Windows installer (`installer/Build-Installer.ps1`)

## Local Development Workflow

```powershell
# Typecheck all targets (bin, tests, examples)
cargo check --all-targets

# Run the standard quality gate (fmt + clippy + headless tests + AGENTS.md budget)
pwsh -File scripts/check.ps1

# Check licenses and security advisories
cargo deny check

# Download offline OCR models (optional, required for live OCR testing)
pwsh -File scripts/install-models.ps1
```

## Coding & Architecture Guidelines

- Read [AGENTS.md](AGENTS.md), [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), and [docs/DECISIONS.md](docs/DECISIONS.md) before making cross-module changes.
- Preserve `// SPDX-License-Identifier: GPL-3.0-only` at the top of every Rust source file.
- Respect the performance and privacy budgets:
  - **0% idle CPU** (no polling threads or idle periodic timers).
  - **<= 6 MiB** static-CRT release executable (`cargo build --release`).
  - Keep DirectML strictly inside the `--ocr-worker` subprocess; main-process CPU-only ONNX Runtime is permitted strictly as a text-OCR fallback when the worker cannot complete a request (spawn/IPC failure, timeout, or failure cooldown), while MI-GAN never runs ONNX in the main process and falls back to classical inpainting.
  - Keep core features 100% local-first; any optional network call must be strictly opt-in and documented.
- Route all UI icons through `src/render/icon/` (`assets/icons/ui/README.md`) rather than hand-drawing ad-hoc paths.
- Keep new files under 500 lines (excluding unit tests). If modifying a file over 800 lines, split by responsibility where practical.
- If you add or update any Cargo dependency, run `pwsh -File scripts/gen-third-party.ps1` and verify `cargo deny check` passes with GPL-3.0-compatible licenses only.

## Visual QA for UI Changes

For changes affecting the settings panel, capture toolbar, OCR bar, history search, or pins, run the corresponding headless `*_visual_dump` test (for example `cargo test panel_visual_dump -- --ignored --nocapture`) and inspect both light and dark PNG outputs in `%TEMP%\loupe-visual-qa` before opening a pull request.

## Pull Request Checklist

- [ ] `cargo fmt --check` passes cleanly
- [ ] `cargo clippy --all-targets -- -D warnings` passes cleanly
- [ ] `cargo test -- --skip capture::tests::capture_screen_works --skip clipboard` passes cleanly
- [ ] `cargo check --examples` passes cleanly
- [ ] `cargo deny check` passes cleanly (if `Cargo.toml` / `Cargo.lock` changed)
- [ ] Backward compatibility with existing `config.toml` files is preserved
- [ ] Pull request describes what changed, why, and how it was verified

## License

By contributing to Loupe, you agree that your contributions will be licensed under **GPL-3.0-only** (see [LICENSE](LICENSE) and [NOTICE](NOTICE)).
