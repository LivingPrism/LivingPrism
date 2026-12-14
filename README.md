<div align="center">

<img src="LivingPrism_Banner.png" alt="LivingPrism — 100% Open-Source Xbox Series X|S Compatibility Layer & Portable Native Rust Launcher" width="100%" />

<br />

[![Public Beta](https://img.shields.io/badge/Release-v1.0.0--beta.1_(Open_Source)-D8A84E?style=for-the-badge)](https://github.com/LivingPrism/LivingPrism/releases)
[![License](https://img.shields.io/badge/License-GPL--3.0--or--later-242736?style=for-the-badge)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join_LivingPrism-5865F2?style=for-the-badge&logo=discord&logoColor=white)](https://discord.gg/F67gXefeCt)
[![GTAHub Mirror](https://img.shields.io/badge/GTAHub-Official_Mirror-242736?style=for-the-badge)](https://git.gtahub.st/LivingPrism/LivingPrism)
[![Launcher](https://img.shields.io/badge/Launcher-Pure_Rust_v2.4.1-B38634?style=for-the-badge&logo=rust&logoColor=white)](launcher/)

<br />

**A 100% open-source (`GPL-3.0-or-later`) Xbox Series X|S compatibility layer (`LivingPrismEngine v5.4+`), portable single-file native Rust launcher (`LivingPrism v2.4.1`), and C++20 Arabic localization engine (`ArabicVice v0.5.0`) for Windows x64 — engineered for peak FPS, zero visual quality shortcuts, full AMD RDNA & NVIDIA RTX support, and verifiable security.**

</div>

---

## Open-Source Public Beta (`v1.0.0-beta.1`) — Live Now

We believe in **complete security & transparency** — **zero closed-source binaries, zero obfuscation/packers, zero paywalls, zero hidden telemetry.** Every component (`engine/`, `launcher/`, `arabic-vice/`) is published in full under `GPL-3.0-or-later` with a reproducible GitHub Actions build workflow (`.github/workflows/ci-release.yml`).

### Latest Release Integrity (`v1.0.0-beta.1` / Launcher `v2.4.1`)
- **Artifact:** `LivingPrism.exe` (`55,540,150` bytes / `52.97 MB`, self-extracting `LPBN01` clean-room bundle, `312` files)
- **SHA-256:** `67CB2AA833B4F19B5216BEF25531439D6B45ADF5459C8176B50BC8C35AF11ACB`
- **Windows Defender (`MpCmdRun -Scan -ScanType 3`):** `EXIT=0` (0 threats)
- **Bundled proprietary DLLs / game files:** **0** (official Agility SDK / FSR / DLSS / XeSS are fetched from official vendor endpoints on first setup, and AMDNR is imported cleanly from the user's own official download folder).

> ### Join the Open-Source Community
> - **Official Discord:** **[discord.gg/F67gXefeCt](https://discord.gg/F67gXefeCt)**
>   - Pick your GPU & Language in **Onboarding (`Channels & Roles`)** or **`#🎭・roles`**
>   - Grab releases & SHA-256 checksums in **`#📦・releases`**
>   - Share real FPS & raw frametime logs in **`#📈・benchmarks`** and report issues in **`#🐛・bug-reports`**
>   - Want early test-candidate pings & the **`💎 Early Tester`** role? Apply in **`#🧪・early-testers`**!
>
> **النسخة التجريبية المفتوحة (`Open-Source Public Beta v1.0.0-beta.1` — مفتوحة المصدر 100% `GPL-3.0`):** انضم لسيرفر الدسكورد الرسمي [discord.gg/F67gXefeCt](https://discord.gg/F67gXefeCt) لتحميل الإصدار العام ومشاركة نتائج كرت شاشتك (AMD أو NVIDIA) والانضمام لفريق المختبرين!

---

## Showcase (100% Real Unedited Captures — RX 9070 XT)

| Native Rust Launcher (`LivingPrism v2.4.1`) | Live 3D Gameplay (`1080p FSR 4.1.2 UQ`) |
| :---: | :---: |
| ![LivingPrism Launcher v2.4.1](screenshots/en_launcher_v241.png) | ![Live 3D Gameplay FSR 4.1.2 UQ](screenshots/en_bal_3d_uq_1.png) |

| Native In-Game `PERFORMANCE` Tab | Live `FSR 4.1.2 + FSR FG 4.0.2 (2x)` After 8/8 Live Resets |
| :---: | :---: |
| ![Native Performance Tab](screenshots/en_bal_menu_perf.png) | ![FSR FG 2x After 8 Live Switches](screenshots/en_fg2x_3d_after8.png) |

---

## Verified Raw Frametime Telemetry (`RX 9070 XT` · `Ryzen 7 9800X3D` · `1080p`)

All numbers below come directly from live unedited D3D12 engine logs (`play.log`, warm shader cache `6.3s` boot, `0` dropped pipelines, `0` VRS 2×2 or visual quality downgrades):

| Scenario | Upscaler / FG | Draws / Frame | Avg FPS / Frame Time | Frame Pacing (`p50` / `p95` / `p99`) | Stability |
| :--- | :--- | :---: | :---: | :---: | :---: |
| **Balanced Preset (Native 3D)** | FSR 4.1.2 Ultra Quality (`FG OFF`) | `5,761` | **`56.2 FPS`** (`17.8 ms`) | `17.7 ms` / `19.7 ms` / `21.1 ms` (`Δp50 1.0 ms`) | `0` errors · `0` dropped PSOs |
| **8× Live `upscaler_mode` Stress** | FSR 4.1.2 Native ↔ Perf + **FSR FG 4.0.2 (`2x`)** | `6,491` | **`44 FPS · 87 FG`** (`22.9 ms` base) | `25.7 ms` / `33.2 ms` / `38.2 ms` (Native 100%) | **8 / 8 consecutive live resets PASS** · `0` errors |
| **User-Installed AMDNR (`d3d12.dll`)** | FSR 4.1.2 + NeuralHub / Ray Reconstruction | `7,237–7,648` | **`41.4 – 48.2 FPS`** (`20.8 – 24.2 ms`) | Full RTGI + RR (`25 MB` RR pool, GPU `98–100%`) | `0` errors · `[Spoofing] Dxgi = false` |

*(We welcome independent multi-GPU benchmarks from RTX 20/30/40/50 and RX 6000/7000/9000/Handheld owners in `#📈・benchmarks` and on PortWatch / BuildWatch!)*

---

## Monorepo Layout & Building from Source

```text
LivingPrism/
├── engine/        # LivingPrismEngine v5.4+ (GPL-3.0-or-later fork of larp)
├── launcher/      # LivingPrism v2.4.1 single-file portable Rust launcher (original)
├── arabic-vice/   # ArabicVice v0.5.0 C++20 Arabic shaper & Scaleform injector (original)
├── screenshots/   # Unedited English live captures
└── .github/workflows/ci-release.yml
```

### Build Prerequisites (Windows x64)
- Rust stable (`rustup`), Visual Studio 2022/2026 Build Tools (C++20 + Windows 11 SDK with `dxc.exe`), CMake 3.20+.

```powershell
# 1. Build & test LivingPrism Launcher (86 tests, clippy -D warnings clean)
cd launcher
cargo test
cargo build --release

# 2. Build & test ArabicVice C++20 localization DLL
cd ..\arabic-vice
cmake -S . -B build -A x64
cmake --build build --config Release --parallel
.\build\Release\av_tests.exe

# 3. Build & test LivingPrismEngine v5.4+ (2,111+ workspace tests)
cd ..\engine
cargo test --workspace
cargo build --release -p larp
```

---

## Architecture & Engineering Highlights

| Pillar | What LivingPrism Delivers |
| :--- | :--- |
| **100% Open-Source & Clean-Room (`GPL-3.0-or-later`)** | Full auditable source for Engine, Launcher, and Arabic localization. Zero copyrighted game files, zero third-party proprietary DLL redistribution, clean Windows Defender verification (`EXIT=0`). |
| **Single-File Portable Rust Launcher (`LivingPrism v2.4.1`)** | Zero `.bat` scripts, zero terminal clutter. Automatic GPU/CPU detection, hardware-tailored presets (including `12 GiB` DXGI-budget `LARP_PACK_COPIES` threshold for AMD), official runtime downloader (Agility SDK / FSR / DLSS / XeSS), full recursive official **AMDNR** importer (`Mochi` / `lmxxf` / `NeuralHub` / `FSR-RR`), one-click Save Import, and clean Uninstall (always preserving user saves). |
| **Dual-Vendor D3D12 & DXIL Engine (`LivingPrismEngine v5.4+`)** | **109 dual-heap (`1M` + `2M`) replacement shaders** with NaN/OOB guards and `39 → 11` consolidated local `RayQuery` lifetimes, RDNA 4 Wave32 + AMD 32-bit `fract` & fast-FP paths, RDNA 2/3 strict-NaN-safe FP (`nsz arcp`) & glass/async-compute safeguards, **64-way striped write-watch + 4 KiB sub-page dirty tracking (`LARP_DIRTY_4K`)**, streamed-mip SRV clamping (`LARP_FILLED_LEVELS`), null-vtable child-entity crash guard (`LARP_CHILD_GUARD`), HDR10 PQ FSR Frame Generation, and DirectStorage direct cache-hit streaming. |
| **Upscaling, Frame Gen & Ray Reconstruction** | Full support for **FSR 4 / FSR 3 / DLSS / XeSS**, Frame Generation, and Ray Reconstruction pipelines (clean user-installed **AMDNR** compatibility, FSR-RR, and DLSS-RR) with zero silent quality downgrades. |
| **Native In-Game Settings & Arabic (`العربية`)** | Cleanly integrated Rockstar-native `DISPLAY` / `PERFORMANCE` / `GRAPHICS` tabs inside Settings, paired with complete **Arabic (`ArabicVice v0.5.0`)** and multilingual support. |

---

## Documentation & Policies

- **[CREDITS.md](CREDITS.md)** — Full open-source attribution (`larp`/`LarpCity`, `vodka`, `jaxe`, `MiniXS`/`Boxon`, `sott`, **AMDNR**, **OptiScaler**, AMD FidelityFX, NVIDIA Streamline/DLSS, DXC, Rust ecosystem)
- **[CONTRIBUTING.md](CONTRIBUTING.md)** — Bug reporting standards, `play.log` & frametime telemetry checklist, and contribution guidelines
- **[SECURITY.md](SECURITY.md)** — Reproducible build verification, security contact, and zero-piracy enforcement
- **[LICENSE](LICENSE)** — `GNU General Public License v3.0 or later`

---

## Legal Disclaimer & Zero-Piracy Policy

- **No Copyrighted Game Files:** LivingPrism contains **zero** copyrighted game files, dumps, encryption keys, ISOs, or saves. Users must supply their own legally obtained files.
- **No Proprietary Third-Party Redistribution:** Official third-party runtimes (Microsoft Agility SDK, AMD FidelityFX, NVIDIA DLSS, Intel XeSS) are downloaded directly from official vendor endpoints or imported by the user (e.g. official AMDNR).
- **Independent Project:** LivingPrism is an independent open-source compatibility & research project licensed under **[GPL-3.0-or-later](LICENSE)**. It is **not affiliated with, endorsed by, or sponsored by** Microsoft, Xbox, Rockstar Games, Take-Two Interactive, AMD, or NVIDIA. All trademarks belong to their respective owners.
- **Zero Piracy:** Any request for or sharing of pirated game files in issues, discussions, or Discord results in an immediate permanent ban.
