# LivingPrism Launcher

Companion pure-Rust Win32/Direct2D portable launcher for LivingPrism (`GPL-3.0-or-later`).

## Overview

- **Portable by default:** Runs directly beside `bin\LivingPrismEngine.exe` and `mods\` when extracted from the plain release `.zip` archive — no installer or self-extracting wrapper required.
- **Opt-in official runtime setup:** Does not bundle proprietary vendor DLLs. Clicking **Setup Runtimes** fetches official public packages (Microsoft D3D12 Agility SDK, AMD FidelityFX, NVIDIA DLSS, Intel XeSS) directly from vendor URLs (`src/runtime_dl.rs`), or users may place DLLs into `bin/` manually.
- **Hardware presets & diagnostics:** Generates per-GPU settings (`src/recommender.rs`), checks Windows GPU TDR & pagefile commit limits, prunes stale shader cache blobs safely, and keeps rolling save backups before launch/restore.
- **Bilingual UI:** Supports English (LTR) and Arabic (RTL).

## CLI Options

```powershell
LivingPrism.exe                                                 # Launch portable GUI
LivingPrism.exe --root <DIR> --tab play|graphics|mods|runtime   # Launch GUI on a specific tab
LivingPrism.exe --root <DIR> --check                            # Read-only hardware, TDR, pagefile & workspace check
LivingPrism.exe --root <DIR> --setup-runtimes [--all-upscalers] # Opt-in download of official vendor SDK DLLs
LivingPrism.exe --uninstall [--yes]                             # Clean uninstall for Managed installs (preserves saves)
```

## Building from Source

Requires Rust `1.98.1` (`x86_64-pc-windows-msvc`).

```powershell
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

## License & Credits

Licensed under **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)). See root [`CREDITS.md`](../CREDITS.md) for upstream attribution.
