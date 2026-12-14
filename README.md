# LivingPrism

An early, open-source (`GPL-3.0-or-later`) fork of **`larp`** (`engine/`) paired with a companion pure-Rust portable Windows launcher (`launcher/`) and an optional C++20 Arabic text-shaping / Scaleform font module (`arabic-vice/`).

- **Source & CI Releases (GitHub):** https://github.com/LivingPrism/LivingPrism
- **Mirror (GTAHub):** https://git.gtahub.st/LivingPrism/LivingPrism
- **Community Discord:** https://discord.gg/F67gXefeCt

> **Notice:** This is a new fork with a small initial community. Every release is compiled publicly on GitHub Actions (`.github/workflows/ci-release.yml`) and shipped as a **plain, inspectable `.zip` archive** with per-file `SHA256SUMS.txt` — no self-extracting `.exe` wrappers, no packers, and no obfuscation.

---

## Distribution & Security Model

- **Plain `.zip` portable archive (`LivingPrism-<tag>-win64.zip`):** Extract anywhere and inspect every file before running anything:
  ```text
  LivingPrism-v1.0.0-beta.2-win64/
  ├── LivingPrism.exe               # Optional portable Rust GUI launcher (~1.3 MB, no embedded SFX payload)
  ├── bin/
  │   ├── LivingPrismEngine.exe     # Direct fork of larp (can also be invoked directly from PowerShell)
  │   └── shader-replace/           # Compiled replacement DXILs built from engine/shaders/replace/
  ├── mods/
  │   ├── ArabicVice.dll            # Optional C++20 Arabic localization module
  │   └── ArabicVice/ArabicVice.ini
  ├── CREDITS.md
  └── LICENSE
  ```
- **Zero bundled proprietary DLLs or game files:** Official third-party SDK DLLs (Microsoft D3D12 Agility SDK, AMD FidelityFX, NVIDIA DLSS, Intel XeSS) are **not** included in the repository or release `.zip`.
- **Opt-in runtime setup:** Clicking **Setup Runtimes** in `LivingPrism.exe` downloads official public vendor packages directly from vendor URLs into `bin/` (source code in [`launcher/src/runtime_dl.rs`](launcher/src/runtime_dl.rs)). If you prefer zero network activity from the launcher, place the DLLs into `bin/` manually or run `bin\LivingPrismEngine.exe` directly.

---

## Concrete Changes vs. Upstream `larp`

- **Multi-`RayQuery` replacement shader consolidation ([`engine/shaders/replace/`](engine/shaders/replace/), [`replace_shaders.rs`](engine/crates/larp-shader/tests/replace_shaders.rs)):** Consolidated 39 `static RayQuery<...>` globals down to 11 non-overlapping local `RayQuery` allocations across 8 compute replacement shaders (16 dual-heap `1M`/`2M` DXILs), validated with `dxil.dll`.
- **Live `FSR FG 2x` upscaler-switch `0x887A0006` fix ([`launcher/src/recommender.rs`](launcher/src/recommender.rs)):** Restricted `LARP_PACK_COPIES=1` (`256 KiB` copy-heap slab packing) strictly to `< 14 GB` VRAM GPUs and UMA handhelds instead of forcing it on `16 GB+` discrete AMD GPUs, resolving `0x36000..0x37000 mod 0x40000` GPU faults during live `upscaler_mode` switches.
- **In-game 3-tab Settings UI & HUD ([`engine/apps/larp/src/native_graphics.rs`](engine/apps/larp/src/native_graphics.rs)):** Hooked native in-game Settings menus split into `Display`, `Performance`, and `Graphics` tabs, plus a lightweight in-engine FPS / FG / frametime HUD overlay.
- **Companion Rust portable launcher ([`launcher/`](launcher/)):** Pure-Rust Win32/Direct2D GUI for hardware preset generation, save import/backup, optional official runtime downloads, and `--check` diagnostics.
- **Optional Arabic localization module ([`arabic-vice/`](arabic-vice/)):** Standalone C++20 contextual shaper, BiDi reorderer, and Scaleform font glyph injector (can be toggled off cleanly via `Enabled = 0` in `mods/ArabicVice/ArabicVice.ini`).

---

## Captures (RX 9070 XT · 1920x1080 · English UI)

| Portable Rust Launcher | Live 3D Daytime Gameplay (`1080p FSR 4.1.2 + Ray Reconstruction`) |
| :---: | :---: |
| ![LivingPrism Launcher](screenshots/en_launcher_v241.png) | ![Live 3D Daytime Gameplay](screenshots/en_amdnr_3d_mochi.png) |

| In-Game Settings -> `Performance` Tab *(native menu, `50 FPS`, not OptiScaler)* | Live `FSR 4.1.2 + FSR FG 4.0.2 (2x)` After 8/8 Live Resets (`44 base / 87 FG`, GPU `100%`) |
| :---: | :---: |
| ![In-Game Performance Tab](screenshots/en_bal_menu_perf.png) | ![FSR FG 2x After 8 Live Switches](screenshots/en_fg2x_3d_after8.png) |

| In-Game Settings -> `Display` Tab (`54 FPS`, `18.4 ms`) | In-Game Settings -> `Graphics` Tab (`56 FPS`, `17.8 ms`, GPU `100%`) |
| :---: | :---: |
| ![In-Game Display Tab](screenshots/en_bal_menu_display.png) | ![In-Game Graphics Tab](screenshots/en_bal_menu_graphics.png) |

---

## Single-Rig Baseline Measurements

Tested on **AMD Radeon RX 9070 XT (16 GB) + Ryzen 7 9800X3D · Windows 11 · `1920x1080`** (warm pipeline cache). Independent multi-GPU logs (RTX 20/30/40/50, RX 6000/7000, handheld APUs) are welcome in GitHub Issues.

| Test Run | Upscaler / FG | Draws / Frame | Measured FPS / Frame Time | Frame Pacing / Notes |
| :--- | :--- | :---: | :---: | :--- |
| **Native 3D Balanced** | FSR 4.1.2 Ultra Quality (`FG OFF`) | `5,761` | `56.2 FPS` (`17.8 ms` avg) | `p50 17.7 ms` · `p95 19.7 ms` · `p99 21.1 ms` · `0` errors |
| **8x Live `upscaler_mode` Switch Stress** | FSR 4.1.2 Native + FSR FG 4.0.2 (`2x`) | `6,491` | `44.0 FPS` base (`22.7 ms`) · `87 FPS` FG | Steady-state on Native 100% after `8/8` consecutive live resets (`196.3s`, `0` GPU hangs) |
| **User-Installed OptiScaler + NeuralHub 0.9.0** | FSR 4.1.2 + Ray Reconstruction | `7,237–7,648` | `41.4 – 48.2 FPS` (`20.8 – 24.2 ms`) | `[Spoofing] Dxgi = false` · `0` errors |

---

## Building from Source (Windows x64)

Prerequisites: Rust (`rustup`, toolchain `1.98.1` for `engine/` & `launcher/`), Visual Studio 2022/2026 Build Tools (C++20 + Windows 11 SDK with `dxc.exe`), and CMake 3.20+.

```powershell
# 1. Build & test the portable Rust launcher
cd launcher
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release

# 2. Build & test the optional ArabicVice C++20 module
cd ..\arabic-vice
cmake -S . -B build -A x64
cmake --build build --config Release --parallel
.\build\Release\av_tests.exe

# 3. Build engine + replacement DXILs, then run workspace tests
cd ..\engine
cargo build --release -p larp
cargo test --workspace -- --skip gpu_hardware
```

---

## Repository Layout

```text
LivingPrism/
├── engine/        # GPL-3.0-or-later fork of larp
├── launcher/      # Pure-Rust Win32/Direct2D portable launcher
├── arabic-vice/   # Optional C++20 Arabic shaping & Scaleform font DLL
├── screenshots/   # Unedited English captures
└── .github/workflows/ci-release.yml
```

## Legal Disclaimer & Zero-Piracy Policy

- **No copyrighted game files:** This repository contains zero game binaries, assets, dumps, encryption keys, or saves. You must supply your own legitimately obtained files.
- **No proprietary SDK redistribution:** Third-party runtime DLLs remain the property of their respective owners and are never bundled here.
- **License:** [`GPL-3.0-or-later`](LICENSE). Upstream credits are documented in [`CREDITS.md`](CREDITS.md). Not affiliated with Microsoft, Rockstar Games, Take-Two Interactive, AMD, NVIDIA, or Intel.
