# Contributing to LivingPrism

Thank you for your interest in contributing to **LivingPrism** (`GPL-3.0-or-later`)!

## Core Engineering Principle
Every change must uphold **zero FPS regression, zero visual quality regression, and zero functional regression** across:
- **AMD RDNA 2 / 3 / 3.5 Handhelds / RDNA 4**
- **NVIDIA RTX 20 / 30 / 40 / 50**
- **Upscaling & Ray Reconstruction:** FSR 4 / FSR 3 / DLSS / XeSS, Frame Generation, AMDNR, FSR-RR, DLSS-RR
- **Localization & UI:** Arabic (`ArabicVice`), English, and multilingual in-game Graphics UI

## How to Submit Effective Bug Reports
1. Join **[discord.gg/F67gXefeCt](https://discord.gg/F67gXefeCt)** (Closed Beta testers use `#🐛・bug-reports`) or open a GitHub Issue once public tracking opens.
2. Always include:
   - Exact **GPU & VRAM** + Driver version (Adrenalin / NVIDIA Game Ready)
   - **CPU**, RAM, and Windows version
   - **Launcher & Engine version** + active upscaler / FG / RR settings
   - Full `play.log` (and DRED output if a GPU device removal occurred)
   - Clear reproduction steps & screenshots

## Pull Requests (After Public Source Release)
- Keep commits focused and well-tested (`cargo test --workspace` must pass with 0 warnings).
- Root-cause fixes only — never mask or swallow runtime errors.
- Respect `GPL-3.0-or-later` and document all upstream credits in `CREDITS.md`.
- **Never commit** copyrighted game assets, dumps, encryption keys, saves, or proprietary third-party SDK DLLs.
