# Security Policy

## Local-First Security Architecture

Loupe is designed as a local-first Windows desktop utility:

- **Zero telemetry and zero accounts**: Capture, annotation, pinning, privacy redaction, scrolling capture, recording, step recording, offline PP-OCRv5 recognition, and local CLI/MCP (`\\.\pipe\loupe-agent`) stay strictly on the local machine.
- **Opt-in networking only**:
  - Update checks are disabled by default (`auto_check_update = false`). When enabled or manually triggered, `latest.json` is verified against **two** embedded public keys (**Ed25519** and **FIPS 204 ML-DSA-65**) and the downloaded binary is verified by SHA-256 before atomic replacement.
  - Optional AI translation and cloud OCR (`src/translate/`) are disabled until explicitly configured by the user and only transmit text or cropped selections when explicitly invoked.
- **Local credential storage**: API keys saved in `config.toml` are encrypted at rest with Windows DPAPI (`CryptProtectData` bound to the current Windows user, `dpapi:v1:` prefix) and stripped automatically on config export.
- **Least privilege**: Loupe runs as `asInvoker` (no UAC elevation required). DirectML GPU inference runs strictly inside the short-lived `--ocr-worker` subprocess; for text OCR only, Loupe falls back to CPU-only ONNX Runtime in the main process when the worker cannot complete a request (spawn/IPC failure, timeout, or failure cooldown—not on cancellation, app exit, missing models, or explicit worker recognition errors). MI-GAN inpainting never loads ONNX Runtime in the main process and falls back to the fast classical inpaint algorithm when the worker or runtime is unavailable.

## Supported Versions

Security fixes are applied to the latest minor release on the `main` branch.

| Version | Supported |
|---|---|
| `0.22.x` (latest) | Yes |
| `< 0.22.0` | No |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities (such as update verification bypasses, named-pipe privilege escalation, credential leakage, or arbitrary code execution).

Instead, report vulnerabilities privately through **GitHub Security Advisories**:

- https://github.com/TheWiseWolfHolo/Loupe/security/advisories/new

Include as much of the following as practical:

1. Loupe version and Windows build (`Settings -> About -> Copy Diagnostic Info`).
2. Clear reproduction steps or proof-of-concept input.
3. Impact assessment and suggested remediation, if known.

We will acknowledge receipt within 7 days and coordinate a fix and disclosure timeline once reproduced.
