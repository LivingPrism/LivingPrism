# Contributing to LivingPrism

Thank you for your interest in contributing to **LivingPrism** (`GPL-3.0-or-later`).

## Engineering Standards
- No FPS regressions, no silent visual quality downgrades, and no regressions across AMD RDNA 2/3/3.5/4 and NVIDIA RTX 20/30/40/50.
- Root-cause fixes only — do not mask or swallow runtime errors.
- Keep `cargo test --workspace`, `cargo clippy --all-targets -- -D warnings` (in `launcher/`), and `av_tests.exe` passing.
- Respect `GPL-3.0-or-later` and credit only actual upstream code/sources in `CREDITS.md`.
- Never commit copyrighted game assets, dumps, encryption keys, saves, or proprietary third-party SDK DLLs.

## Bug Reports & Benchmarks
Open a [GitHub Issue](https://github.com/LivingPrism/LivingPrism/issues) (or post in `#🐛・bug-reports` / `#📈・benchmarks` on Discord) with:
- Exact GPU, VRAM, and driver version
- CPU, RAM, and Windows build
- Release tag or commit SHA + active upscaler / FG / RR settings
- Full `play.log` (and DRED output if a GPU device removal occurred)
- Reproduction steps
