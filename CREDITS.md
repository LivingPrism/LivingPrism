# Credits & Attribution

**LivingPrism** is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**.

## Upstream & Ported Open-Source Code (`GPL-3.0-or-later`)
- **`larp` (`larpcity/larp`)** — Upstream `GPL-3.0-or-later` Xbox Series X|S D3D12/DXIL compatibility layer. `engine/` is a direct fork of `larp`, and all upstream authors and license headers are preserved in `engine/`.
- **`Project-Kovak` (`wagnur/Project-Kovak`)** — Upstream `GPL-3.0-or-later` `larp` fork from which `v1.0.0-beta.3` ported lossless GPU/VRAM/CPU/streaming optimizations (adapted cleanly for LivingPrism's wide-heap, UMA, 4-tier residency, and frame-generation architecture), including:
  - **Wave 1 (Shaders, Stability & RAM):** Lossless `-O3` replacement shaders (`191ecaed`, `7c649c42`, `456f02b5`), C SEH shader compiler crash guard (`seh_guard.c` / `compiler_guard.rs`), `LARP_TILES_AFTER_COPIES`, `LARP_PLAIN_INTS`, `parachute_guard.rs`, `LARP_PATCH_CLZERO`, pre-cast `IUnknown` / `FastMap` (`#4234` / `#4404`), `LARP_SHED_DXIL` + `mimalloc` tuning, and in-world PSO worker capping.
  - **Wave 2 (VRAM & Residency):** 5 size-segregated D3D12MA texture pools + allocation-info cache + TLSF narrow search + live GPU-copy texture compaction (`#5691`), dedicated `4 MiB` `CardTilesFixed` RT BVH heaps (`#5692`), Tier-2 reserved/tiled alias pool & prompt reset view release (`#5693`), and async committed texture residency (`LARP_ASYNC_RESIDENT`).
  - **Wave 3 (CPU, Streaming & Audio):** Concurrent deferred D3D12 command-list translation (`list/thin.rs` + `adapt.rs`, `LARP_DEFER_LISTS`), GPU compute BC detiling (`detile_gpu.rs`), `128 MiB` `MIPS_READ_POOL`, precreate/burst texture preparation (`#3092` / `#5698`), shared upload arenas (`#5399`) + bounded heap refill (`refill.rs`), DirectStorage decoded zlib cache (`inflate_cache.rs`, `#820` / `#827`), XMA `PacketCursor` (`#3828`), async APU/DSP audio workers (`LARP_AUDIO_ASYNC`, `#3858`), hybrid E-core/priority placement, and compute-queue barrier validation fix (`#206`).

## External Tooling & Optional Third-Party Runtimes (Not Bundled)
None of the following proprietary binaries are committed to this repository or bundled in release archives:
- **Microsoft DirectX 12 Agility SDK & DirectXShaderCompiler (`DXC` / `dxil.dll`)** — Shader compilation, DXIL validation, and D3D12 runtime.
- **AMD FidelityFX SDK** — Optional FSR / Frame Generation libraries (user-initiated download from official vendor endpoints or manual placement in `bin/`).
- **NVIDIA Streamline / DLSS SDK** — Optional DLSS libraries (user-initiated download from official vendor endpoints or manual placement in `bin/`).
- **Intel XeSS SDK** — Optional XeSS libraries (user-initiated download from official Intel GitHub Releases or manual placement in `bin/`).
- **OptiScaler & AMDNR** — Independent external community projects supported as optional user-installed compatibility layers.
- **Rust, CMake, and MSVC / Windows SDK** — Build toolchains for `engine/`, `launcher/`, and `arabic-vice/`.

## Attribution Corrections
If any upstream file, license notice, or attribution is inaccurate or missing, please open a GitHub issue so we can correct it promptly.
