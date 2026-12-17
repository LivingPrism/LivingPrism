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
  LivingPrism-v1.0.0-win64/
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

- **Official Public Release (`v1.0.0` — Wave 1 Stability & Parity + Wave 2 Lossless Shader/GPU Breakthrough):**
  - **Lossless Shader Compiler & GPU Performance (`+8–12%` Free-Roam FPS):** Added true native SM 6.2 `half` ALU (`LARP_F16_MATH`, strict IEEE RNE, zero fast-math on `half`, default ON when `Native16BitShaderOpsSupported`), `BYTES_IN_HEAP` 4/8/12B sub-16B offsets (`#6846/#6847`), guarded-loop preheader LICM, `fold_bfi`, cross-type `rawBufferLoad` CSE, intra-block dead-store elision, `LARP_BARRIER_RAR_WAR=1`, scoped Enhanced Buffer Barriers (`has_grids()` fallback), vectorized RT BVH `TRIANGLES`/`DECODE`/`INSTANCES` shaders + singular/NaN instance mask-out + RDNA 4 `+2` PostBuild fence, off-thread `PlanePass` PSO prebuild (`Swizz@bb33cffb`), `R11G11B10_FLOAT` pool isolation (`Ravana@74e3ae83`), `#4237` `Constants::At` dedup, `#3072` `SlotTable::forget`, `#2839` watched shadow reuse, and `heaps::release_empty_spares()`.
  - **Zero-Hang Stability & Glass-Flat Frame Pacing:** Retired 7 broken ray-walking replacements (`0` GPU page faults), restored `sparse.rs` `DEFER_DEFAULT = Defer::Never` + 2-phase `ReleaseStamp`, added Frame-1 world-entry & post-loading reload indirect draw clamping (`0` TDRs), lock-free `StageListsCache` seqlock, `Host::sweep` 50 ms throttle + `LANDER_WAKE`, `queue.rs` 40 us spin, `frame.rs` 450 us hi-res spin, and Windows 2×/3×/4× MFG Midpoint Pacing (`LARP_FG_MIDFRAME=1`, `Vilocity` PR #48).
  - **NVIDIA RTX 50/40 Parity & Launcher v1.0.0:** Fixed RTX 50 `128x128` + `16x16` tiles (`LARP_UAV_FENCES` default OFF on NVIDIA, `LARP_NVIDIA_STRICT_FP` default ON, `eae3498e`/`b8f3f797` `RWBuffer<uint>`, `new_tiles_after_copies` ON for NVIDIA, `SYNC_ALIAS_WRITERS |= SYNC_RAYTRACING | SYNC_VERTEX_SHADING`), added one-shot `v1.0.0` launcher upgrade cleaner (`Preset K`, `sync_interval = 1`, `vrs_enabled = off`, `LARP_MAX_RESIDENT_MB = 400`, `#6808` DRS renamed-EXE fix, Arabic missing-pack warning), and verified `0/0/0` Microsoft D3D12 Debug Layer (`D3D12_SEV01_COUNT=0 ID538=0 ID1417=0`).
- **NVIDIA RTX 50 / RTX 40 Root-Cause Fixes, Cross-Vendor Frame-Pacing & ArabicVice v0.5.3 (`v1.0.0-beta.6`):**
  - **RTX 50 Series `128x128` Tile Corruption Root-Cause Fixes:** Fixed CFG `uav_fences` WAR hazards + non-LDS `flat_*`/SMEM classification (`lower.rs`), prevented NVIDIA-only `W34_BARRIERS` from deleting barriers ahead of UAV stores (`opt.rs`), clamped dynamic non-aligned `cbuffer_dwords` trailing rows with overflow-proof `row0 + ((comp + count - 1) >> 2)` (`lower.rs`), gated shared entry-block `allocateRayQuery` off on NVIDIA (`rayquery.rs`), retired all 10 remaining non-`USER_ZERO` graphics replacements on NVIDIA only (24 total, CI-guarded in `shader_sources.rs`; AMD keeps 100% active), fixed Wave32 2-wave shadow tile reductions & LDS sync (`07c93bfb`, `4e816e1e`, `559d9f01`), routed in-place `Upload::Written` buffer-object overwrites onto `GRAPHICS` in FIFO order (`Shadow::first_dispatched`), and added bounded settle-once before forced `ValueWait` pop at `Present` (`queue.rs`).
  - **RTX 40 Series `24 FPS` Lock Removal & VODKA v0.7.3 Perf Parity:** Scoped `LARP_FMA_SPLIT` strictly to `0xab5455fc6abb804f` by default on NVIDIA (restoring single-cycle `FFMA` across all ~93,000 shaders + O(1) `FxHashSet` `pinned_strict`), defaulted DLSS to **`Preset K`**, aligned NVIDIA `Balanced` to clean console-balanced tiers (`High` RT/GI/Reflections moved to `UltraRr`) with `sync_interval = 1` across all GPUs, decoupled host async compute from `subrender` (6–8 workers; ON by default on NVIDIA, OFF on AMD), enabled `LARP_ROOT_DENY_UNUSED` on NVIDIA, fixed `copy_zeros` BCn row bounds & scoped `zero_textures` sync, changed `sparse.rs` `DEFER_DEFAULT` to `Defer::After { frames: 4 }`, wired `LARP_MAX_RESIDENT_MB` with live LRU eviction + 16-frame quarantine (`make.rs`), hashed `D3D12Core.dll` into `blobs-windows-v2-*` (`blobs.rs`), and added non-blocking one-time UAC `2048 MiB` NVIDIA `nv-profile` setup in `LivingPrism.exe`.
  - **Cross-Vendor Microstutter & Frame-Pacing Overhaul (AMD + NVIDIA):** Upgraded swap chain to triple-buffered `BUFFERS = 3`, decoupled `present_turn` / `PRESENTING` from `graphics_turn` across blocking `Present()`, skipped `NvAPI_D3D_Sleep` under direct NGX `dlssfg` (`LARP_REFLEX_SLEEP`), reverted `list/thin.rs` to `PriorityMode::Normal` + `WORKER_QUANTUM = 4`, offloaded `ID3D12Heap` drops to background `larp-heap-release` (`256 MiB` cap), and converted `mips.rs` to `RwLock`.
  - **ArabicVice v0.5.3 (`3,833` unit tests):** Added whitespace-trim fallback in `TextPack::formatSubtitleMatch` for split `~sl:`/`~lr:`/`~rp~` chunks and preserved specific loaded table handles via verified `TableHandleAssign` (`+0x009B30D0`) in `applyFindEntryHitHandles`.
- **Wave 5 Performance, Stutter & Multi-Vendor Visual Fixes (`v1.0.0-beta.5`):**
  - **+15.7% Downtown FPS & tighter frame pacing (`-7.5 ms` p99):** Integrated 17 new lossless `Bad3r/larp` HLSL replacement shaders + 5 upgraded shaders (`usable=123, refused=0`, `331` compiled dual-heap DXILs), split/twin UAV barrier consolidation, BLAS/TLAS scratch reuse, `VODKA v0.7.3` (`PriorityMode::Demand`, off-lock `back_list()`, `16 MiB` detile scratch pool, `descriptor/stage.rs` eviction race fix), `subrender::default_workers()` scaling (`6–8` recording threads on desktop), `LARP_DISABLE_BG_WORK`, `LARP_DPI_AWARE`, and upstream `#6794` warm-manifest `RUNTIME_ONLY` env exemptions.
  - **NVIDIA 8 GB Distant-NPC Dark-Spot ("Chickenpox") & Shading Fixes:** Enabled `LARP_FMA_SPLIT` by default on NVIDIA (off on AMD) with `Module::pin_strict` preserved across CSE/hoisting (`opt.rs`), ported `Voidopcode/Vilocity@fb8666a9` live `t253` `listed_shift_bounded` fix for 8 GB descriptor-slot recycling, `VIctoryLarp2077@7a4397f7` sun-shadow rounding, and `GimzzyLarp 4.8` `cube_lod_gradients` + `point_1x` sampler accuracy.
  - **Windows 11 Arabic/Bilingual Swap-Chain Fix:** Fixed `title_window()` (`host.rs` + `lifecycle.rs`) so Windows 11's `50x50` `UAC_InputIndicatorOverlayWnd` can no longer hijack the D3D12 swap chain and letterbox/squash borderless `1920x1080` rendering.
  - **Rockstar-Style 3-Tab Landing Settings & Classic GTA V 3-Button Restart Modal:** Renamed Landing `"Player"` -> `"Play"` (`xuser.rs`), redesigned Landing `[Y] Settings` (`look.rs` / `menu.rs`) to match native `DISPLAY | PERFORMANCE | GRAPHICS` tabs (`Borderless` env-synced), and added a standalone **Restart Required** confirmation modal (**Restart Now / Restart Later / Discard Changes**) for both Landing Settings and in-game `Pause -> Settings`.
  - **ArabicVice v0.5.2 & Clean Arabic OFF Isolation:** Fixed `~lr:` speech-chunk splitting, `wrapByTable` multi-line visual-RTL ordering across all dialogue tables, and added full `CStreaming` GXT2 table dumping (`2,347` tables / `579k` rows, `3,723` unit tests). Toggling Arabic OFF in `LivingPrism.exe` disables `ArabicVice.dll` + `arabic_pack.bin` -> `.disabled` and boots 100% English with zero mixed text.
- **AMD + NVIDIA Visual & Compatibility Fixes (`v1.0.0-beta.4`):** Retired broken volumetric fog replacement `6697dff15287e544.compute` (fixing Nightclub white/pink 16x16 light blocks across all GPU vendors), fixed 4 local-shadow denoise `-O3` `WaveActiveBallot` flicker shaders, added GFX10 slab-major thick-3D volume mip-chain layout (`#3845`), 8–12 GB alias-pool texture zero-fill (`#6271`, zero overhead on 16+ GB GPUs), program-scoped RDNA 2 `LARP_HEAP_NONUNIFORM`, and pre-spoof AMD adapter ID / RDNA 4 state capture before `D3D12CreateDevice` so RDNA 2/4 optimizations and shader cache keys remain intact under user-installed OptiScaler/AMDNR DXGI spoofing.
- **Shader Compiler, GPU & Streaming Optimizations (`v1.0.0-beta.4`):** Per-barrier CFG `uav_fences` (with split-L0 WGP `s_buffer_load*` + `image_sample*`/`image_gather*` tracking), dynamic `cbuffer_dwords` + `is_aligned_16`, `dead_lds`, shared entry-block `allocateRayQuery` handles across CFG-disjoint sites, `TranslateVariant::MeshDepthOnly`, lock-free `buffer_held` bitset (`#6652`), pager `yield_now()` (`#6659`), off-lock `ID3D12Heap` drops (`ownedslab.rs`), 8,192-entry `Arc<Texture>` layout cache, DirectStorage `64/128 MiB` staging floor + 8-worker cap + sharded `LARP_TEXEVENT_THREADS` + `MAX_IDLE_ARENAS=4`, FSR alias-before-transition, AVX2 `MOVNTDQA` streaming mip uploads (`#6555`), and GPU-fenced `LARP_SWEEP_STALE_KEPT` (`#695`).
- **VRAM Trilogy & Async Residency (`~8.50 GB` VRAM on 16 GB dGPU, zero quality loss):** 5 size-segregated D3D12MA texture pools + `16,384`-entry allocation-info cache + TLSF narrow search + live GPU-copy texture compaction (`#5691`), `4 MiB` `CardTilesFixed` RT BVH heaps (`#5692`), Tier-2 reserved/tiled alias pool & prompt reset view clearing (`#5693`, auto-gated off on AMD/Wine), and `EnqueueMakeResident` async residency (`LARP_ASYNC_RESIDENT`) alongside 4-tier `SetResidencyPriority`.
- **Concurrent Deferred D3D12 Command-List Replay & Streaming (`LARP_DEFER_LISTS`):** 8-thread deferred command-list translation (`list/thin.rs` + `adapt.rs`) wired safely with all Frame Generators (`dlssfg::submitted_as`), GPU compute BC detiling (`detile_gpu.rs`), `128 MiB` `MIPS_READ_POOL`, `#3092/#5698` precreate/burst, `#5399` shared upload arenas + `refill.rs`, `768 MiB` DirectStorage zlib inflate cache (`inflate_cache.rs`), async APU/DSP audio + XMA `PacketCursor`, and hybrid E-core/priority scheduling (ported with attribution from `Project-Kovak`, `GPL-3.0-or-later`).
- **Crash-Safety Hardening & Building-Flicker Fixes:** Disabled `vrs_enabled` across all launcher presets and scoped `LARP_ALIAS_SHARE` strictly to `< 14 GB` / UMA (`recommender.rs`), hardened all 49 in-game settings so GPU-teardown options safely require restart instead of triggering live `0x887A0006` TDRs, fixed live `mvfg.rs` history UAF, added C SEH AMD shader-compiler crash guard (`seh_guard.c`), `LARP_SHED_DXIL` (`~658 MB` RAM freed after warmup), `LARP_PATCH_CLZERO`, and lossless `-O3` replacement shaders.
- **Multi-`RayQuery` replacement shader consolidation ([`engine/shaders/replace/`](engine/shaders/replace/), [`replace_shaders.rs`](engine/crates/larp-shader/tests/replace_shaders.rs)):** Consolidated 39 `static RayQuery<...>` globals down to 11 non-overlapping local `RayQuery` allocations across 8 compute replacement shaders (16 dual-heap `1M`/`2M` DXILs), validated with `dxil.dll`.
- **In-game 3-tab Settings UI & Landing `[Y] Settings` ([`engine/apps/larp/src/native_graphics.rs`](engine/apps/larp/src/native_graphics.rs)):** Hooked native in-game Settings menus split into `Display`, `Performance`, and `Graphics` tabs, plus replaced the Landing Screen `[Y]` Account Picker with direct `[Y] Settings` (`الإعدادات`) access to LivingPrism's standalone overlay.
- **Companion Rust portable launcher ([`launcher/`](launcher/)):** Pure-Rust Win32/Direct2D GUI for hardware preset generation, save import/backup, optional official runtime downloads, and `--check` diagnostics.
- **Optional Arabic localization module (`ArabicVice v0.5.3`, [`arabic-vice/`](arabic-vice/)):** Standalone C++20 contextual shaper, BiDi reorderer, Scaleform font glyph injector, `ArabicVice_WaitReady` race-free startup sync barrier (`engine/apps/larp/src/mods.rs`), `~sl:/~lr:/~rp~` speech-chunk subtitle exporter with trim-safe lookup, specific `TableHandleAssign` preservation, and `--wrap-by-table` visual-RTL dialogue wrapping (`3,833` unit tests; toggling Arabic OFF cleanly disables `ArabicVice.dll` & `arabic_pack.bin`).

---

## Captures (RX 9070 XT · Full-Screen 1920x1080 · English UI)

| Live 3D Downtown Gameplay (`1080p FSR 4.1.2 UQ`, Full 16:9) | Redesigned Landing `[Y] Settings` (`Display` Tab · `Borderless`) |
| :---: | :---: |
| ![Live 3D Downtown Gameplay](screenshots/en_beta5_3d_downtown_uq.png) | ![Landing Settings Display Tab](screenshots/en_beta5_landing_settings_display.png) |

| Classic 3-Button `Restart Required` Modal (`Discard Changes` verified) | Portable Rust Launcher |
| :---: | :---: |
| ![Restart Required Modal](screenshots/en_beta5_restart_modal.png) | ![LivingPrism Launcher](screenshots/en_launcher_v241.png) |

| In-Game Settings -> `Performance` Tab *(native menu)* | Live `FSR 4.1.2 + FSR FG 4.0.2 (2x)` |
| :---: | :---: |
| ![In-Game Performance Tab](screenshots/en_bal_menu_perf.png) | ![FSR FG 2x](screenshots/en_fg2x_3d_after8.png) |

---

## Single-Rig Baseline Measurements (`v1.0.0-beta.6` vs `v1.0.0-beta.5` vs `v1.0.0-beta.4`)

Tested on **AMD Radeon RX 9070 XT (16 GB) + Ryzen 7 9800X3D · Windows 11 · Full-Screen `1920x1080` Borderless · Series X Quality · RT ON · VRS OFF · `LARP_ALIAS_SHARE=0` · `rdna4=true` (`amd_wave32="safe"`)** (warm pipeline cache). Downtown Vice City (`NE 4th Ave`, `~984–1,001 MB` RT BVH, `~7,000–7,500` draws/frame) is substantially heavier than rural/suburban saves (`~542 MB` RT BVH, `63.7–67.1 FPS` in `beta.4`), so all builds were benchmarked head-to-head on the exact same Downtown save. Independent multi-GPU logs (RTX 20/30/40/50, RX 6000/7000, handheld APUs) are welcome in GitHub Issues.

| Test Run (Same Downtown `NE 4th Ave` Save) | Upscaler / FG / Flags | Draws / Frame | Measured FPS / Frame Time | VRAM & Frame Pacing |
| :--- | :--- | :---: | :---: | :--- |
| **`beta.4` Baseline (3D UQ, No FG)** | FSR 4.1.2 Ultra Quality (`FG OFF`, `DEFER_LISTS=1`, 8 workers) | `6,741–7,360` | **`40.6 – 46.7 FPS`** (`43.2` avg) | `9,545 MB` · `p50 21.1–23.4 ms` · `p99 28.4–32.5 ms` |
| **`beta.5` (3D UQ, No FG)** | FSR 4.1.2 Ultra Quality (`FG OFF`, `DEFER_LISTS=1`, 8 workers) | `6,984–7,361` | **`47.4 – 53.2 FPS`** (`50.0` avg) | `9,626 MB` · `p50 19.8–21.2 ms` · `p99 25.0–27.1 ms` |
| **`v1.0.0` (3D UQ, No FG — Default)** | FSR 4.1.2 Ultra Quality (`FG OFF`, `F16_MATH=1`, `BARRIER_RAR_WAR=1`, 8 workers) | `8,757–8,864` | **`53.0 – 53.1 FPS`** (`+8.6%` vs Wave-1 `48.9`) | `8,800 MB` · `p50 17.6–17.7 ms` · `0/0/0` D3D12 Debug |
| **`v1.0.0` (3D Quality / Balanced, No FG)** | FSR 4.1.2 Quality / Balanced (`FG OFF`, stock defaults) | `8,477–8,666` | **`54–55` Quality / `56.1–56.8` Balanced** (`+10–12%` vs Wave-1) | `8,500–8,900 MB` · Cold **`44.6s`** / Warm **`3.6–3.8s`** |
| **`v1.0.0` (3D Perf + FSR FG 2x)** | FSR 4.1.2 Performance + FSR FG 4.0.2 (`2x`, `LARP_FG_MIDFRAME=1`) | `8,296–8,384` | **`55.6 – 55.9` base (`~111 – 112 FPS` FG 2x)** | `8,600 MB` · `p50 17.5–17.6 ms` · `0` errors |
| **`beta.6` (3D UQ, No FG — Default)** | FSR 4.1.2 Ultra Quality (`FG OFF`, `BUFFERS=3`, `sync_interval=1`, 8 workers) | `7,005–7,205` | **`50.8 – 54.5 FPS`** (**`52.8` avg · `+5.6%` vs `beta.5` / `+22.2%` vs `beta.4`**) | `9,678–9,738 MB` · `p50 18.3–19.6 ms` · **`p99 22.7–23.5 ms` (`-3.5 ms`)** |
| **`beta.6` (3D Perf + FSR FG 2x)** | FSR 4.1.2 Performance + FSR FG 4.0.2 (`2x`, `BUFFERS=3`) | `7,151–7,515` | **`50.1 – 54.3` base (`~100 – 109 FPS` FG 2x)** | `9,554–9,562 MB` · `p50 18.4–19.6 ms` · **`p99 22.4–23.2 ms`** · `0` errors |
| **`beta.5` + OptiScaler + NeuralHub 0.9.0** | DLSS Ray Reconstruction (`DEFER_LISTS=1`, `rdna4=true` preserved) | `6,821–7,397` | **`39.8 – 45.2 FPS`** (`~43.8` steady avg) | `10,645–10,660 MB` (incl. NeuralHub) · `p50 21.8–24.9 ms` · `0` errors |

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

<!-- BuildWatch ownership verification -->
`buildcheck-ffe1350fda` `buildcheck-6ab7ff1c06`
