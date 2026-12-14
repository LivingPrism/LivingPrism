# Credits & Attribution

**LivingPrism** is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**.

## Upstream & Ported Open-Source Code (`GPL-3.0-or-later`)
- **`larp` (`larpcity/larp`)** — Upstream `GPL-3.0-or-later` Xbox Series X|S D3D12/DXIL compatibility layer. `engine/` is a direct fork of `larp`, and all upstream authors and license headers are preserved in `engine/`. Additional upstream fixes integrated in `v1.0.0-beta.4`:
  - `5bbbfdb6` (`#6659`): Pager refusal `yield_now()` default (`LARP_REFUSAL_PARK`).
  - `7ad8040b` (`#6652`): Lock-free `buffer_held` bitset replacing `WAITING` mutex contention and `picks.slots` races.
  - `62785bee` (with `retrorehab/GimzzyLarp-RR@5966f3b0`): Four local-shadow denoise `-O3` `WaveActiveBallot` flicker fixes (`002e93a6cc2aa355`, `0e64f14fae060d04`, `96ccb14ef981fd85`, `dbdbf36298727135`).
- **`Project-Kovak` (`wagnur/Project-Kovak`)** — Upstream `GPL-3.0-or-later` `larp` fork from which `v1.0.0-beta.3` ported lossless GPU/VRAM/CPU/streaming optimizations (adapted cleanly for LivingPrism's wide-heap, UMA, 4-tier residency, and frame-generation architecture), including:
  - **Wave 1 (Shaders, Stability & RAM):** Lossless `-O3` replacement shaders (`191ecaed`, `7c649c42`, `456f02b5`), C SEH shader compiler crash guard (`seh_guard.c` / `compiler_guard.rs`), `LARP_TILES_AFTER_COPIES`, `LARP_PLAIN_INTS`, `parachute_guard.rs`, `LARP_PATCH_CLZERO`, pre-cast `IUnknown` / `FastMap` (`#4234` / `#4404`), `LARP_SHED_DXIL` + `mimalloc` tuning, and in-world PSO worker capping.
  - **Wave 2 (VRAM & Residency):** 5 size-segregated D3D12MA texture pools + allocation-info cache + TLSF narrow search + live GPU-copy texture compaction (`#5691`), dedicated `4 MiB` `CardTilesFixed` RT BVH heaps (`#5692`), Tier-2 reserved/tiled alias pool & prompt reset view release (`#5693`), and async committed texture residency (`LARP_ASYNC_RESIDENT`).
  - **Wave 3 (CPU, Streaming & Audio):** Concurrent deferred D3D12 command-list translation (`list/thin.rs` + `adapt.rs`, `LARP_DEFER_LISTS`), GPU compute BC detiling (`detile_gpu.rs`), `128 MiB` `MIPS_READ_POOL`, precreate/burst texture preparation (`#3092` / `#5698`), shared upload arenas (`#5399`) + bounded heap refill (`refill.rs`), DirectStorage decoded zlib cache (`inflate_cache.rs`, `#820` / `#827`), XMA `PacketCursor` (`#3828`), async APU/DSP audio workers (`LARP_AUDIO_ASYNC`, `#3858`), hybrid E-core/priority placement, and compute-queue barrier validation fix (`#206`).
- **`Bad3r/larp`** (`GPL-3.0-or-later`) — Shader compiler performance & soundness improvements ported in `v1.0.0-beta.4`:
  - `d53f67d9`: Per-barrier CFG `uav_fences` (hardened with `s_buffer_load*` and `image_sample*`/`image_gather*` read tracking for RDNA split-L0 WGP coherence).
  - `49e5bb34`: Dynamic CBV load batching (`cbuffer_dwords`) and `is_aligned_16` predicate elision (preserving `#433` NVIDIA `USER_ZERO` handling).
  - `97bcf338`: Dead write-only compute LDS elimination (`dead_lds`).
  - `f1960eab`: Shared entry-block `allocateRayQuery` handle across CFG-disjoint identical-flag ray-query sites.
  - `dbdb39de`: `TranslateVariant::MeshDepthOnly` stripping non-system vertex/primitive outputs on depth-only mesh pipelines without a pixel stage.
- **`VODKA` (`skuza-oss/vodka`) & `vodka-rdna` (`VGLALALA/vodka-rdna`)** (`GPL-3.0-or-later`) — Fixes ported in `v1.0.0-beta.4`:
  - `skuza-oss/vodka@a3afc7a9` (`#663` / `#675`): Retired broken volumetric fog shader `6697dff15287e544.compute` fixing Nightclub white/pink 16x16 light blocks across all GPU vendors.
  - `VGLALALA/vodka-rdna@098203d4` (`#78` Part A): Off-lock `ID3D12Heap` drop in `ownedslab.rs`.
  - `VGLALALA/vodka-rdna@ff63505b` (`#80`): DirectStorage `64/128 MiB` adaptive staging floor, 8-worker cap, sharded `LARP_TEXEVENT_THREADS`, and `MAX_IDLE_ARENAS = 4` staging VRAM guard.
  - `VGLALALA/vodka-rdna@20b03d55`: FSR dispatch alias resolution before `barriers::title_transition`.
- **`clancy-larp` (`ka1qux/clancy-larp`)** (`GPL-3.0-or-later`):
  - `d2050385`: Program-scoped `LARP_HEAP_NONUNIFORM` (`0x3e28ebd6128bd351` on AMD RDNA 2, excluding Navi 33 `0x73F0`), hardened to keep promoted `nonUniform=true` through `bitcode::opt` with isolated cache keys.
- **`MiniVI` (`Androtim/MiniVI`)** (`GPL-3.0-or-later`):
  - `2b6a2ae0` (`#6555`, credit `owsware`): AVX2 `MOVNTDQA` streaming write-combined mip upload (`tight_upload_avx2`) and `LARP_RT_DEFER_UNMAP=never` for live RT chunks.
  - `4265fff9` (`#695`): `LARP_SWEEP_STALE_KEPT` standing-slot VRAM sweep (hardened with 3-frame + `submitahead` + GPU fence `PendingSweepQueue` and `Views::forgotten` tracking).
- **`sousanamain/larp` (`c973e548`) & `PengVIn` (`7ae3cb1`)** (`GPL-3.0-or-later`):
  - Bounded 8,192-entry `Arc<texture::Texture>` console texture layout cache (`resource.rs`).
- **`larp-RT` (`zeldapkmn/larp-RT`)** (`GPL-3.0-or-later`):
  - `c40787ca` (`#3845`): GFX10 addrlib slab-major thick-3D volume mip-chain layout (`larp-formats/src/texture.rs`).
- **`VIctoryLarp2077` (`DeV2047real/VIctoryLarp2077`)** (`GPL-3.0-or-later`):
  - `af8e9407` (`#6271`): Alias-pool texture zero-fill on 8–12 GB GPUs (`barriers.rs`, `poolheap.rs`, `resource.rs`, hardened with `list.noted_barrier()` and `!list.is_compute()` guards; zero cost on 16+ GB GPUs).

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
