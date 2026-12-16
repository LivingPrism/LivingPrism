# Credits & Attribution

**LivingPrism** is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**.

## Upstream & Ported Open-Source Code (`GPL-3.0-or-later`)
- **`larp` (`larpcity/larp`)** — Upstream `GPL-3.0-or-later` Xbox Series X|S D3D12/DXIL compatibility layer. `engine/` is a direct fork of `larp`, and all upstream authors and license headers are preserved in `engine/`. Additional upstream fixes integrated in `v1.0.0-beta.4`, `v1.0.0-beta.5`, and `v1.0.0-beta.8`:
  - `5bbbfdb6` (`#6659`): Pager refusal `yield_now()` default (`LARP_REFUSAL_PARK`).
  - `7ad8040b` (`#6652`): Lock-free `buffer_held` bitset replacing `WAITING` mutex contention and `picks.slots` races.
  - `62785bee` (with `retrorehab/GimzzyLarp-RR@5966f3b0`): Four local-shadow denoise `-O3` `WaveActiveBallot` flicker fixes (`002e93a6cc2aa355`, `0e64f14fae060d04`, `96ccb14ef981fd85`, `dbdbf36298727135`).
  - `729379e1` (`#6794`): Warm-manifest `RUNTIME_ONLY` env exemptions so display/overlay/input toggles keep warm PSO caches.
  - `v1.0.0-beta.8` (`#2259`, `#4404`, `#4774`, `#5409`, `#5502`, `#6124`, `#6364`, `#6433`, `#6531`, `#6555`, `#6845`, `#6865`): Wave-batched mip copy barriers (`#4404`), opt-in `LARP_KEEP_SRV_LAYOUT` DCC/HTILE preservation (`#5502`), `AnisoFilterWithPointMipSupported` & sampler sanitization (`#6531`), `GlobalMemoryStatusEx` commit query and `world_load_reads_commit` cap guard eliminating 4.1 ms/call `K32GetPerformanceInfo` stalls (`#6845`, `8f9c7e96`, credit `gamingwithhomie` / Sergey Aksenov), 8 GB discrete stream-budget headroom (`min(budget, dedicated) - 4 GiB`, floor `2400 MiB`) and removing the `pool_milli >= 900` thinning hold (`#6865`, `3bd1b4b3`, credit `Dr.Jumbled`), thin-list / submit-ahead / HLE synchronization, and streaming upload optimizations.
  - `v1.0.0` (`#2839`, `#3072`, `#3641`, `#4237`, `#6164`, `#6808`, `#6846`, `#6847`, `d4a104da`, `Swizz@bb33cffb`, `Ravana@74e3ae83`, `bonemeld/El1xr#78/#142`, `Voidopcode/Vilocity` PR #48, `larp-amd#209`): Native SM 6.2 `half` ALU (`LARP_F16_MATH`), `BYTES_IN_HEAP` 4/8/12B sub-16B offsets, guarded-loop LICM / `fold_bfi` / cross-type `rawBufferLoad` CSE / dead-store elision, `LARP_BARRIER_RAR_WAR=1`, scoped Enhanced Buffer Barriers, vectorized RT BVH shaders + RDNA 4 PostBuild fence, off-thread `PlanePass` PSO prebuild, `R11G11B10_FLOAT` pool isolation, Frame-1 & reload indirect draw clamping, Windows 2×/3×/4× MFG Midpoint Pacing (`LARP_FG_MIDFRAME=1`), RTX 50 `eae3`/`b8f3` `RWBuffer<uint>` + `LARP_NVIDIA_STRICT_FP`, and opt-in `LARP_GUARD_HEAP_SLOTS` / `LARP_KEEP_SRV_LAYOUT` / `LARP_UNIFORM_LOADS` / `LARP_ROBDD_COFACTOR`.
- **`Project-Kovak` (`wagnur/Project-Kovak`)** — Upstream `GPL-3.0-or-later` `larp` fork from which `v1.0.0-beta.3` ported lossless GPU/VRAM/CPU/streaming optimizations (adapted cleanly for LivingPrism's wide-heap, UMA, 4-tier residency, and frame-generation architecture), including:
  - **Wave 1 (Shaders, Stability & RAM):** Lossless `-O3` replacement shaders (`191ecaed`, `7c649c42`, `456f02b5`), C SEH shader compiler crash guard (`seh_guard.c` / `compiler_guard.rs`), `LARP_TILES_AFTER_COPIES`, `LARP_PLAIN_INTS`, `parachute_guard.rs`, `LARP_PATCH_CLZERO`, pre-cast `IUnknown` / `FastMap` (`#4234` / `#4404`), `LARP_SHED_DXIL` + `mimalloc` tuning, and in-world PSO worker capping.
  - **Wave 2 (VRAM & Residency):** 5 size-segregated D3D12MA texture pools + allocation-info cache + TLSF narrow search + live GPU-copy texture compaction (`#5691`), dedicated `4 MiB` `CardTilesFixed` RT BVH heaps (`#5692`), Tier-2 reserved/tiled alias pool & prompt reset view release (`#5693`), and async committed texture residency (`LARP_ASYNC_RESIDENT`).
  - **Wave 3 (CPU, Streaming & Audio):** Concurrent deferred D3D12 command-list translation (`list/thin.rs` + `adapt.rs`, `LARP_DEFER_LISTS`), GPU compute BC detiling (`detile_gpu.rs`), `128 MiB` `MIPS_READ_POOL`, precreate/burst texture preparation (`#3092` / `#5698`), shared upload arenas (`#5399`) + bounded heap refill (`refill.rs`), DirectStorage decoded zlib cache (`inflate_cache.rs`, `#820` / `#827`), XMA `PacketCursor` (`#3828`), async APU/DSP audio workers (`LARP_AUDIO_ASYNC`, `#3858`), hybrid E-core/priority placement, and compute-queue barrier validation fix (`#206`).
- **`Bad3r/larp`** (`GPL-3.0-or-later`) — Shader compiler, HLSL replacement, and GPU/RT/barrier optimizations ported in `v1.0.0-beta.4` / `v1.0.0-beta.5`:
  - `d53f67d9`, `49e5bb34`, `97bcf338`, `f1960eab`, `dbdb39de`: Per-barrier CFG `uav_fences`, dynamic `cbuffer_dwords` + `is_aligned_16`, `dead_lds`, shared `allocateRayQuery` handles, and `TranslateVariant::MeshDepthOnly`.
  - `f417eadf` & Wave 5 lossless HLSL replacements: 17 new replacement shaders (deferred lighting, foliage mesh/gbuffer, alpha-cutout depth, ray-traced shadow/reflection passes), upgraded SSR wave32 (`f417eadf`), and `trace_shadow_rays` / `prop_foliage_gbuffer` optimizations (validated with `dxil.dll`).
  - Wave 5 GPU/RT/barrier wins: Split/twin UAV barrier consolidation, BLAS/TLAS scratch reuse, indirect dispatch batching, and zero-overhead frame-pacing cleanup.
- **`VODKA` (`skuza-oss/vodka`) & `vodka-rdna` (`VGLALALA/vodka-rdna`)** (`GPL-3.0-or-later`) — Fixes ported in `v1.0.0-beta.4`, `v1.0.0-beta.5`, and `v1.0.0-beta.8`:
  - `skuza-oss/vodka@a3afc7a9` (`#663` / `#675`): Retired broken volumetric fog shader `6697dff15287e544.compute` fixing Nightclub white/pink 16x16 light blocks across all GPU vendors.
  - `skuza-oss/vodka` `v0.7.3`: `PriorityMode::Demand`, off-lock `back_list()` flushing, 16 MiB detile scratch pool, and `descriptor/stage.rs` eviction race fix.
  - `VGLALALA/vodka-rdna@098203d4`, `ff63505b`, `20b03d55`: Off-lock `ID3D12Heap` drop (`ownedslab.rs`), DirectStorage `64/128 MiB` adaptive staging floor + sharded `LARP_TEXEVENT_THREADS` + `MAX_IDLE_ARENAS = 4`, and FSR dispatch alias resolution.
  - `v1.0.0-beta.8` (`098203d4`, `5b8061e7`, `7e11294`, `4d323f0`): Additional GPU/memory/scheduling refinements ported and hardened for LivingPrism.
- **`Voidopcode/Vilocity` (`fb8666a9`)** (`GPL-3.0-or-later`):
  - Live `t253` `listed_shift_bounded` fix resolving stale `t252` descriptor shifts under 8 GB VRAM slot recycling (fixes distant NPC dark-spot / "chickenpox" corruption on 8 GB GPUs).
- **`Golden Hour`** (`GPL-3.0-or-later`):
  - `LARP_FMA_SPLIT` (NVIDIA default ON / AMD default OFF) and `Module::pin_strict` preserving `pinned_strict` across CSE/hoisting (`opt.rs`) to eliminate NVIDIA FMA-contraction shading artifacts.
- **`GimzzyLarp-RR` (`retrorehab/GimzzyLarp-RR`, `4.8`)** (`GPL-3.0-or-later`):
  - `cube_lod_gradients` shader lowering and `point_1x` sampler accuracy fix.
- **`clancy-larp` (`ka1qux/clancy-larp`)** (`GPL-3.0-or-later`):
  - `d2050385`: Program-scoped `LARP_HEAP_NONUNIFORM` (`0x3e28ebd6128bd351` on AMD RDNA 2, excluding Navi 33 `0x73F0`), hardened to keep promoted `nonUniform=true` through `bitcode::opt` with isolated cache keys.
- **`MiniVI` (`Androtim/MiniVI`)** (`GPL-3.0-or-later`):
  - `2b6a2ae0` (`#6555`, credit `owsware`): AVX2 `MOVNTDQA` streaming write-combined mip upload (`tight_upload_avx2`) and `LARP_RT_DEFER_UNMAP=never` for live RT chunks.
  - `4265fff9` (`#695`): `LARP_SWEEP_STALE_KEPT` standing-slot VRAM sweep (hardened with 3-frame + `submitahead` + GPU fence `PendingSweepQueue` and `Views::forgotten` tracking).
  - `4ff2fa3e`: Wave 5 shader/compiler precision refinement.
- **`VIctoryLarp2077` (`DeV2047real/VIctoryLarp2077`)** (`GPL-3.0-or-later`):
  - `af8e9407` (`#6271`): Alias-pool texture zero-fill on 8–12 GB GPUs (`barriers.rs`, `poolheap.rs`, `resource.rs`, hardened with `list.noted_barrier()` and `!list.is_compute()` guards; zero cost on 16+ GB GPUs).
  - `7a4397f7`: Sun-shadow rounding accuracy fix eliminating distant shadow speckling.
- **`Native-Runtime-AMD` (`BosequiousBohai/Native-Runtime-AMD@2cdb36a6`) & `ScaryMerge` (`sheazywi/ScaryMerge@762cd27c`)** (`GPL-3.0-or-later`):
  - `LARP_DISABLE_BG_WORK` pacing option and `LARP_DPI_AWARE` high-DPI windowing support.
- **`sousanamain/larp` (`c973e548`, `v1.3.2-rc.6`) & `PengVIn` (`7ae3cb1`)** (`GPL-3.0-or-later`):
  - Bounded 8,192-entry `Arc<texture::Texture>` console texture layout cache (`resource.rs`).
  - `v1.0.2`: Official AMD FidelityFX FSR 3.1/4.0 driver-assisted SwapChain Proxy (`LARP_FSR_FG_PROXY`, `LARP_FSR_FG_SWAPCHAIN_VERSION`, `LARP_FSR_FG_UI`, `LARP_ANTILAG2_FG`), `LARP_MESH_WAVE32`, `LARP_D16_BIAS`, `LARP_CMP_SAMPLER_FIX`, `#5515`/`#5516`/`#5519`/`#3908`/`#5509` shader compiler wins, PR `#25` CPU hotpath (`InlineWords`, `RwLock` heap picks/loose, TLS-batched `heapfeed`, lock-free `titleviews::shown`, 32 MiB staging arenas), `#6604` clearable alias-pool UAVs, and `#6855`/`#6856`/`#6858`/`#6885`/`#6324` stability fixes.
- **`larp-more-better` (`larp-more-better/larp-more-better`, `v0.6.0`)** (`GPL-3.0-or-later`, integrated in `v1.0.2`):
  - Bounded async residency (`D3D12_RESIDENCY_FLAG_DENY_OVERBUDGET` + `PAGING_BACKOFF` + bounded waits in `residency.rs`), directional sun-shadow `any_live` HLSL fix (`eae3498e6553afa8`/`b8f3f7979d6bbc50`), GI-Ultra water reflection flicker fix (`9a33a94e28209a2f`), Aftermath OOB LDS TDR fixes (`34992f2b65a789a5`/`67353810417f6c19`), `LARP_CARD_CLOCK=0` default, audio/DSP priority-inversion fix, Intel hybrid CPU placement guard, pure-AMD Streamline guard, and HDR10 swapchain metadata (`IDXGISwapChain4::SetHDRMetaData`).
- **`larp-RT` (`zeldapkmn/larp-RT`)** (`GPL-3.0-or-later`):
  - `c40787ca` (`#3845`): GFX10 addrlib slab-major thick-3D volume mip-chain layout (`larp-formats/src/texture.rs`).
- **`larp-amd` (`iceboerg00/larp-amd`, `amd-4.7`) & `SousaTrashBin/larp`** (`GPL-3.0-or-later`, integrated in `v1.0.0-beta.8`):
  - `6827d49` & `a46b0a1`: Opt-in `LARP_SECONDARY_BIAS` secondary sampler LOD bias (`words[12]`) and `LARP_ANISOTROPY` minimum anisotropy floor.
- **`Ravana` (`iamsandakelum/ravana`)** (`GPL-3.0-or-later`, integrated in `v1.0.0-beta.8`):
  - `ce50893`, `40cb5d7`, `9606f6d8`, `f8b8c145`: Secondary sampler LOD bias / anisotropy sharp-roads support, mip-drain budget tuning, whole-levels-stay policy, and `LARP_READBACKS_WHOLE` split-submission readback deferral (hardened with per-run ownership isolation).
- **`VIBox`** (`GPL-3.0-or-later`, integrated in `v1.0.0-beta.8`):
  - `b493b51d`: Frame-pacing / scheduling refinements adapted for LivingPrism.
- **`VictoryX`** (`GPL-3.0-or-later`, integrated in `v1.0.0-beta.8`):
  - `#132`, `#151`, `#152`, `#154`: GPU barrier, scheduling, and runtime stability fixes adapted for LivingPrism.
- **`Kelvaroq` contributors (`0.3.1-test.46`)** (`GPL-3.0-or-later`):
  - Shader compiler & GPU pipeline wins: Mesh Early Outputs, CFG Diamond Flattening, Mesh Output Pruning, Root Constant Priority, FP16 Export Clamping, `sousa_rdna_float` / `larprtx_helper_wave` / `clancy_dd24ff46` / `vilocity_lds_pairs` shader passes, `ScatterQueue` GPU compute scatter, `poolheap` left-edge + shaker compaction & `OwnPolicy::History`, parallel RT BVH build overlap & trace preference, Reflex sleep deadlock breaker, `LARP_POOL_ROOM` worker pool cap, `WaitOnAddress` fence waits, and `sun_leaf_alpha` alpha-tested RT sun shadows (`20x RTShadowTrace32` compute shaders) + `victory_34fb_bloom` GI rainbow-bloom fix + RT specular lattice fix.
  - Runtime, memory, scheduler & launcher hardening: Low-4GiB Reservation, Watchdog Guards, Off-Submit Retirement & Lock-Free Prep, EcoQoS/Pro-Audio Hygiene, PDH GPU Load telemetry, Launcher NVIDIA `DXCache` Safe Rotation Guard, `26 GiB + VRAM` virtual-memory preflight advisory, and Kelvaroq/XSEmu save auto-discovery.
- **`XEL` (`Prime1997-xel`)** (`GPL-3.0-or-later`):
  - NVIDIA `DISABLE_BACKGROUND_WORK` deadlock fix and `OwnPolicy::History` / `LARP_ASYNC_COMPUTE` vendor tuning cross-reference.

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
