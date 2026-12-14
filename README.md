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
  LivingPrism-v1.0.0-beta.3-win64/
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

- **VRAM Trilogy & Async Residency (`~8.45 GB` VRAM on 16 GB dGPU, zero quality loss):** 5 size-segregated D3D12MA texture pools + `16,384`-entry allocation-info cache + TLSF narrow search + live GPU-copy texture compaction (`#5691`), `4 MiB` `CardTilesFixed` RT BVH heaps (`#5692`), Tier-2 reserved/tiled alias pool & prompt reset view clearing (`#5693`, auto-gated off on AMD/Wine), and `EnqueueMakeResident` async residency (`LARP_ASYNC_RESIDENT`) alongside 4-tier `SetResidencyPriority`.
- **Concurrent Deferred D3D12 Command-List Replay & Streaming (`LARP_DEFER_LISTS`):** 8-thread deferred command-list translation (`list/thin.rs` + `adapt.rs`) wired safely with all Frame Generators (`dlssfg::submitted_as`), GPU compute BC detiling (`detile_gpu.rs`), `128 MiB` `MIPS_READ_POOL`, `#3092/#5698` precreate/burst, `#5399` shared upload arenas + `refill.rs`, `768 MiB` DirectStorage zlib inflate cache (`inflate_cache.rs`), async APU/DSP audio + XMA `PacketCursor`, and hybrid E-core/priority scheduling (ported with attribution from `Project-Kovak`, `GPL-3.0-or-later`).
- **Crash-Safety Hardening & Building-Flicker Fixes:** Disabled `vrs_enabled` across all launcher presets and scoped `LARP_ALIAS_SHARE` strictly to `< 14 GB` / UMA (`recommender.rs`), hardened all 49 in-game settings so GPU-teardown options safely require restart instead of triggering live `0x887A0006` TDRs, fixed live `mvfg.rs` history UAF, added C SEH AMD shader-compiler crash guard (`seh_guard.c`), `LARP_SHED_DXIL` (`~658 MB` RAM freed after warmup), `LARP_PATCH_CLZERO`, and 3 additional lossless `-O3` replacement shaders.
- **Multi-`RayQuery` replacement shader consolidation ([`engine/shaders/replace/`](engine/shaders/replace/), [`replace_shaders.rs`](engine/crates/larp-shader/tests/replace_shaders.rs)):** Consolidated 39 `static RayQuery<...>` globals down to 11 non-overlapping local `RayQuery` allocations across 8 compute replacement shaders (16 dual-heap `1M`/`2M` DXILs), validated with `dxil.dll`.
- **In-game 3-tab Settings UI & Landing `[Y] Settings` ([`engine/apps/larp/src/native_graphics.rs`](engine/apps/larp/src/native_graphics.rs)):** Hooked native in-game Settings menus split into `Display`, `Performance`, and `Graphics` tabs, plus replaced the Landing Screen `[Y]` Account Picker with direct `[Y] Settings` (`الإعدادات`) access to LivingPrism's standalone overlay.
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

## Single-Rig Baseline Measurements (`v1.0.0-beta.3`)

Tested on **AMD Radeon RX 9070 XT (16 GB) + Ryzen 7 9800X3D · Windows 11 · `1920x1080` · Series X Quality · RT ON · VRS OFF · `LARP_ALIAS_SHARE=0`** (warm pipeline cache, `658.7 MB` DXIL RAM shed after warmup). Independent multi-GPU logs (RTX 20/30/40/50, RX 6000/7000, handheld APUs) are welcome in GitHub Issues.

| Test Run | Upscaler / FG / Flags | Draws / Frame | Measured FPS / Frame Time | VRAM & Frame Pacing |
| :--- | :--- | :---: | :---: | :--- |
| **3D Default (`beta.3`)** | FSR 4.1.2 Ultra Quality (`FG OFF`, `DEFER_LISTS=1`, `ACE=0`) | `7,993–8,197` | `59.1 – 64.0 FPS` (`~61.7` avg) | `8,656 MB` (`8.45 GB`) · `p50 15.6–16.8 ms` · `0` errors |
| **3D Ultra Quality + Async Compute** | FSR 4.1.2 Ultra Quality (`FG OFF`, `DEFER_LISTS=1`, `ACE=1`) | `7,981–8,016` | `62.5 – 65.3 FPS` (`~64.0` avg) | `8,687 MB` (`8.48 GB`) · `p50 15.2–16.0 ms` · `p95 18.1–18.5 ms` · `0` errors |
| **3D Performance (No FG)** | FSR 4.1.2 Performance (`FG OFF`, `DEFER_LISTS=1`) | `8,095–8,373` | `62.0 – 67.6 FPS` | `8,114 MB` (`7.92 GB`) · `p50 14.8–16.2 ms` · `0` errors |
| **3D Performance + FSR FG 2x** | FSR 4.1.2 Performance + FSR FG 4.0.2 (`2x`, `DEFER_LISTS=1`, `ACE=1`) | `8,235–8,294` | `60.4 – 62.5` base (`~121–125 FPS` FG 2x) | `8,462 MB` (`8.26 GB`) · `p50 15.8–16.3 ms` · `0` errors |
| **User-Installed OptiScaler + NeuralHub 0.9.0** | DLSS Ray Reconstruction (`preset F`, `DEFER_LISTS=1`, `ACE=1`) | `8,051–8,244` | `49.1 – 49.4 FPS` (`20.1 ms` median) | `9,635 MB` (`9.41 GB` incl. NeuralHub) · `0.3 ms` frame delta · `0` errors |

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
