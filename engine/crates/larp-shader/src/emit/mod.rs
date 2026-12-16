//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A view
//!   table (CBV/SRV/UAV) is the byte offset of its list in
//!   `t<`[`SLOT_TABLES`]`>` times 8 (below); a sampler table is the byte
//!   offset of its first descriptor in its heap, the descriptor index times
//!   16 (the console's descriptor size). The code adds offsets in the
//!   console's units (32 bytes a view descriptor, 16 a sampler). The heap
//!   bases of dynamic resources are 0 and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`. The root signature needs
//!   `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//!   - A view descriptor loaded through a root parameter of type `Table` is
//!     the view at the heap slot the host wrote in dword (address / 32) of
//!     the raw buffer `t<`[`SLOT_TABLES`]`>` in [`ROOT_CBV_SPACE`] (listed
//!     in [`HostShader::root_srvs`]): the stage's lists of host view slots,
//!     one per view table.
//!   - A table's constant view is no descriptor of its own: the dword of
//!     its list says where its constants lie, in the raw view of the title
//!     memory the card reads in place ([`heap_view_slot`], by offset:
//!     [`CONSTANTS_IN_HEAP`]) or at the start of a raw view the host made
//!     for them, and the scalar loads of the console code read raw bytes
//!     there.
//!   - A sampler descriptor through a table, and any descriptor through the
//!     heap itself (root types `ResourceHeap`, `SamplerHeap`: an index the
//!     program computes), is at the index the console address gives: the
//!     host heaps keep the title's order for the title's own slots. A
//!     computed view index is clamped to [`view_title_limit`], the null
//!     slot that ends the title's slots in the host heap.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling: an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch**. The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.

mod alike;
mod bitcode;
/// Typed buffer accesses run on the host GPU (normalized codes, d16 data).
#[cfg(test)]
mod buffer_tests;
pub(crate) mod by_hash;
pub use by_hash::{classifier_uint_enabled, code_key, rules_for};
pub mod sites;
mod container;
mod counted;
mod f16native;
#[cfg(any(feature = "host", all(test, windows)))]
pub mod host;
mod interphigh;
mod lower;
mod made;
mod mesh_prune;
mod meshexact;
mod out_rows;
mod own_bits;
mod rect;
mod sampler;
mod shader;
mod threading;
mod uniform_rfl;
mod user_zero_verify;
pub mod validator;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use user_zero_verify::{UserZeroReport, verify_nvidia_user_zero_dxil};
pub use sampler::StaticSampler;

/// `LARP_CMP_SAMPLER_FIX` (on by default on an AMD host; `1` on any host,
/// `0` off): an immediate sampler a program compares with gets the
/// comparison reduction in place of its own (`(filter & !0x180) | 0x80`).
/// Off, the comparison bit is ORed in, which turns a minimum-reduction
/// (0x100) sampler into a maximum one (0x180). From VIctory Bogdy (ByBogdy/
/// victory-bogdy engine V2.1, on AMD since; GPL-3.0).
fn cmp_sampler_fix() -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        parse_cmp_sampler_fix(std::env::var("LARP_CMP_SAMPLER_FIX").ok().as_deref())
    });
    asked.unwrap_or_else(lower::host_is_amd)
}

fn parse_cmp_sampler_fix(value: Option<&str>) -> Option<bool> {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => Some(false),
        Some("1" | "on" | "true" | "yes") => Some(true),
        _ => None,
    }
}

/// A static sampler's filter with the comparison reduction (`fixed`: the
/// reduction it had cleared first).
fn comparison_filter(filter: u32, fixed: bool) -> u32 {
    if fixed { (filter & !0x180) | 0x80 } else { filter | 0x80 }
}

#[test]
fn comparison_filter_replaces_the_reduction_only_when_fixed() {
    assert!(crate::SWITCHES.contains(&"LARP_CMP_SAMPLER_FIX"));
    // Minimum reduction (0x100) of a linear filter (0x15).
    assert_eq!(comparison_filter(0x115, true), 0x95);
    assert_eq!(comparison_filter(0x115, false), 0x195);
    assert_eq!(comparison_filter(0x15, true), 0x95);
    assert_eq!(comparison_filter(0x15, false), 0x95);
    // Maximum (0x180) becomes comparison too.
    assert_eq!(comparison_filter(0x195, true), 0x95);
    assert_eq!(parse_cmp_sampler_fix(None), None);
    assert_eq!(parse_cmp_sampler_fix(Some(" 0 ")), Some(false));
    assert_eq!(parse_cmp_sampler_fix(Some("on")), Some(true));
}

pub use lower::{
    AmdWave32Mode, CoherentViewsMode, FMA_SPLIT_TARGET_HASH, FmaSplit, amd_wave32_cache_tag,
    amd_wave32_mode, bvh_fences_enabled, coherent_views_cache_tag, coherent_views_enabled,
    coherent_views_mode, coherent_written_too_enabled, compute_wave32_enabled, f16_math_enabled,
    fma_split_cache_tag, fma_split_enabled, fma_split_for_hash, fma_split_mode,
    heap_first_lane_enabled, host_float_bits, host_is_amd, host_is_amd_rdna2, host_is_amd_rdna4,
    host_is_rdna2, host_is_rdna4, host_max_wave, host_native_16bit, host_nvidia, host_uses_wave32,
    mesh_wave32_enabled, plain_ints_enabled, set_host_amd, set_host_amd_rdna2, set_host_amd_rdna4,
    set_host_max_wave, set_host_min_wave, set_host_native_16bit, set_host_nvidia, set_host_rdna2,
    set_host_rdna4, uav_fences_enabled, with_fp16_exports,
};
pub use mesh_prune::{
    MESH_OUTPUT_PRUNE, OutputPrune, inputs_unlinked, mesh_output_limit, mesh_output_prune,
    mesh_output_size, rows_differ, unread_outputs, with_pruned_outputs,
};
pub use out_rows::interp_rows;
pub use shader::{lds_negated_add_cas, pinned_wave, with_wave_unpinned};

/// Parses an explicit `LARP_RDNA_FLOAT` value (decimal or `0x`/`0X` hex), masked to known
/// [`rdna`] bits; returns `None` when unset or unparseable.
fn parse_rdna_float_override(value: Option<&str>) -> Option<u32> {
    value
        .and_then(|v| {
            let v = v.trim();
            match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => v.parse().ok(),
            }
        })
        .map(|n| n & (rdna::ALL | rdna::LEGACY_PLAIN | rdna::LEGACY_LIKELY_FINITE))
}

/// Parses `LARP_RDNA_FLOAT` (decimal or `0x`/`0X` hex), masked to known [`rdna`] bits;
/// defaults to [`rdna::EXACT`] when unset or unparseable.
#[cfg(test)]
fn parse_rdna_float(value: Option<&str>) -> u32 {
    parse_rdna_float_override(value).unwrap_or(rdna::EXACT)
}

/// Explicit `LARP_RDNA_FLOAT` bitmask when set and parseable; `None` when unset or unparseable.
pub(crate) fn rdna_float_override() -> Option<u32> {
    static MASK: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *MASK.get_or_init(|| {
        parse_rdna_float_override(std::env::var("LARP_RDNA_FLOAT").ok().as_deref())
    })
}

/// Which RDNA float forms are active on AMD hosts (`LARP_RDNA_FLOAT`, decimal or `0x` hex;
/// defaults to [`rdna::EXACT`]). Kept in the shader cache and warm manifest keys.
pub fn rdna_float() -> u32 {
    rdna_float_override().unwrap_or(rdna::EXACT)
}

/// Bitmask constants for `LARP_RDNA_FLOAT` ([`rdna_float`]).
pub mod rdna {
    /// Hardware `v_max_f32` / `v_min_f32` signed-zero ordering matches the console.
    pub const MAX_MIN: u32 = 1;
    /// Legacy product (`0 × anything = 0`) single-factor zero compare.
    pub const LEGACY_MUL: u32 = 2;
    /// `v_med3_f32` two-constant clamp fast path.
    pub const MED3: u32 = 4;
    /// Hardware `v_fract_f32` already stays strictly below `1.0`.
    pub const FRACT: u32 = 8;
    /// Default exact forms (`MAX_MIN | MED3 | FRACT`).
    pub const EXACT: u32 = MAX_MIN | MED3 | FRACT;
    /// Every standard form.
    pub const ALL: u32 = 15;
    /// Experimental, outside [`ALL`] (`LARP_RDNA_FLOAT=0x1f`): every legacy
    /// product (`0 × anything = 0`) is the plain one, with no test for a zero
    /// factor. Not exact: where a factor is 0 and the other infinite or NaN the
    /// product is NaN where the console's is 0, and -0 where it is +0. For
    /// measuring what the zero tests cost; a picture check decides the rest.
    pub const LEGACY_PLAIN: u32 = 16;
    /// Outside [`ALL`] (`LARP_RDNA_FLOAT=0x2d`, with [`EXACT`]): a legacy product is the
    /// plain one where neither factor may be an infinity or NaN by where it comes from
    /// (not a divide, `exp2`, `log2` or `rsqrt`, through negations, `fabs`, selects, phis
    /// and bitcasts, three steps deep: `bitcode::Module::may_be_non_finite`), and the
    /// program tests no float's class (`v_cmp_class`). As VIctory Bogdy's
    /// `FAST_MUL_LEGACY`, on by default there on RX 9000 cards. Not exact where a value the
    /// analysis takes as finite is an infinity or NaN (a read, an interpolant): the
    /// product is then NaN where the console's is 0, and -0 where it is +0.
    pub const LEGACY_LIKELY_FINITE: u32 = 32;
}

/// Whether `native` is a console wave64 compute program whose group is one console wave
/// (ported from VODKA 0.7.5, 926b76c).
pub(crate) fn one_console_wave(native: &NativeProgram) -> bool {
    native.wave64
        && matches!(
            native.io,
            crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64
        )
}

/// Whether one-wave compute programs with two or more returning LDS counter atomics run as lane
/// pairs on a 32-lane host (default ON; `LARP_LDS_PAIRS=0`/`off`/`false`/`no` disables).
/// The value is part of the translation, so the shader cache and warm manifest key on it.
pub fn lds_pairs() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LDS_PAIRS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| bool_switch_default_on(std::env::var_os("LARP_LDS_PAIRS").as_deref()))
}

/// Whether CFG-disjoint ray-query sites with identical static flags may reuse
/// a single entry-block `allocateRayQuery` handle.
///
/// Kept ON on AMD (and Intel) where sharing preserves per-site register budget;
/// gated OFF on NVIDIA where reusing an entry-allocated `RayQuery` handle
/// across divergent `TraceRayInline` sites is a known PTX/DXIL live-range
/// hazard on Blackwell.
pub fn share_rayquery_enabled() -> bool {
    !host_nvidia()
}
pub use meshexact::{MeshExact, mesh_exact, mesh_exact_setting, summary as mesh_exact_summary};
pub use f16native::{
    F16Native, f16_native, f16_native_live, f16_native_setting,
    program_lines as f16_native_programs, summary as f16_native_summary,
};
pub use interphigh::{
    InterpHigh, interp_high_half, interp_high_half_setting, summary as interp_high_half_summary,
};
pub use rect::rect_list_gs;
pub use shader::{
    BYTES_IN_HEAP, CONSTANTS_IN_HEAP, CONSTANTS_REACH, DirectPlan, DirectSource, MEMORY_FAULTS,
    MEMORY_PAGES, ROOT_CBV_SPACE, SAMPLER_SPACE, SHIFT_STRUCTURE, SLOT_FAULTS, SLOT_MEMORY,
    SLOT_SHIFTS, SLOT_STRIDE_CBV, SLOT_STRIDES, SLOT_STRIDES_COUNT, SLOT_TABLES, USER_DATA_SPACE,
    USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS, USER_ZERO,
    VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS, FIXED_DYNAMIC_SLOTS, direct_plan, heap_view_slot,
    null_cbv_slot, null_raw_srv_slot, null_raw_uav_slot, set_view_heap_limit,
    set_view_title_limit, view_heap_limit, view_title_limit,
};
pub use shader::{LOOP_REPORT_ENTRIES, loop_report_read, loop_report_slot};
pub use shader::heap_nonuniform_cache_key;

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `LARP_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`larp-gpu`'s does).
pub fn loop_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(std::env::var("LARP_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// Whether a lane stopped by the iteration limit ([`loop_limit`]) says so:
/// with the `diagnostics` feature and `LARP_LOOP_REPORT` set (not `0`),
/// the back edge that stops it stores the program's hash and the loop
/// header's console offset into the host's report buffer
/// ([`loop_report_slot`], `shader::Shader::report_loop`), and the host says
/// each loop once (`larp-gpu`'s `loopreport`). So one run names every
/// program whose loop ends at the limit and not by its own test: a
/// translation that does not end (a value two host waves do not share), or
/// a count read from data the host has not got. The store changes the
/// translation, so the switch is part of the shader cache's key
/// ([`crate::SWITCHES`]); a pixel program with it writes a view, which the
/// card may run without early depth tests.
pub fn loop_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("LARP_LOOP_REPORT").is_some_and(|v| v != "0")
    })
}

#[cfg(test)]
thread_local! {
    /// For tests on this thread: overrides `LARP_W32_BARRIER_OPT` without racing on env vars.
    pub(crate) static TEST_W32_BARRIER_OPT: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_OPT_SPLIT_EFFECTS`.
    pub(crate) static TEST_OPT_SPLIT_EFFECTS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_PROMOTE_RAW_ALIGN`.
    pub(crate) static TEST_PROMOTE_RAW_ALIGN: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_LICM_SRV_LOADS`.
    pub(crate) static TEST_LICM_SRV_LOADS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_COALESCE_STORES`.
    pub(crate) static TEST_COALESCE_STORES: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_SKIP_GATES`.
    pub(crate) static TEST_SKIP_GATES: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_UNIFORM_LOADS`.
    pub(crate) static TEST_UNIFORM_LOADS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides [`skip_heap_umin_clamp_enabled`].
    pub(crate) static TEST_SKIP_HEAP_UMIN_CLAMP: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_CFG_FLOW_OPT`.
    pub(crate) static TEST_CFG_FLOW_OPT: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_MESH_EARLY_OUTPUTS`.
    pub(crate) static TEST_MESH_EARLY_OUTPUTS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_LDS_PAIRS`.
    pub(crate) static TEST_LDS_PAIRS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

thread_local! {
    static EARLY_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `LARP_CFG_FLOW_OPT`: enables pure-ALU CFG diamond/triangle flattening and
/// single-predecessor pure block chaining (`bitcode::opt::FLOW`, default ON;
/// `0`/`off`/`false`/`no` disables).
pub fn cfg_flow_opt_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_CFG_FLOW_OPT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| bool_switch_default_on(std::env::var_os("LARP_CFG_FLOW_OPT").as_deref()))
}

/// `LARP_MESH_EARLY_OUTPUTS`: stores mesh vertex/primitive output channels
/// where their values are produced instead of keeping them live until the late
/// console export block (default ON; `0`/`off`/`false`/`no` disables).
pub fn mesh_early_outputs() -> bool {
    if EARLY_OFF.get() {
        return false;
    }
    #[cfg(test)]
    if let Some(on) = TEST_MESH_EARLY_OUTPUTS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        bool_switch_default_on(std::env::var_os("LARP_MESH_EARLY_OUTPUTS").as_deref())
    })
}

pub fn without_mesh_early_outputs<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            EARLY_OFF.set(self.0);
        }
    }
    let _restore = Restore(EARLY_OFF.replace(true));
    f()
}

pub fn take_mesh_early_tally() -> Option<[u32; 2]> {
    lower::take_early_tally()
}

/// Parses a boolean toggle that defaults to ON (`true`);
/// `0`/`off`/`false`/`no` (case and whitespace insensitive) disables it.
fn bool_switch_default_on(value: Option<&std::ffi::OsStr>) -> bool {
    !value.and_then(|v| v.to_str()).is_some_and(|s| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Parses `LARP_W32_BARRIER_OPT`: default ON (`true`) on NVIDIA Wave32 hosts;
/// `0`/`off`/`false`/`no` (case and whitespace insensitive) disables it.
fn w32_requested(value: Option<&std::ffi::OsStr>) -> bool {
    bool_switch_default_on(value)
}

/// `LARP_OPT_SPLIT_EFFECTS`: separates LDS (`addrspace(3)`) stores/atomics
/// (`WritesLds`) and texture stores (`WritesTex`) from global buffer UAV writes
/// (`WritesMem`), keeping `dx.op.barrier` as a full barrier across all domains.
/// Default ON; set `0`/`off`/`false`/`no` to revert to a single global write effect.
pub fn opt_split_effects_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_OPT_SPLIT_EFFECTS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        bool_switch_default_on(std::env::var_os("LARP_OPT_SPLIT_EFFECTS").as_deref())
    })
}

/// `LARP_PROMOTE_RAW_ALIGN`: promotes standalone and coalesced raw-buffer
/// `rawBufferLoad`/`rawBufferStore` alignment (`align=4 -> 8/16`) using
/// `known_align(addr, 12)` capped at natural vector width (`8` for v2, `16` for v3/v4).
/// Default ON; set `0`/`off`/`false`/`no` to disable.
pub fn promote_raw_align_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_PROMOTE_RAW_ALIGN.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        bool_switch_default_on(std::env::var_os("LARP_PROMOTE_RAW_ALIGN").as_deref())
    })
}

/// `LARP_LICM_SRV_LOADS`: hoists loop-invariant header-resident read-only SRV
/// `rawBufferLoad`s (including table-CBV loads) out of natural loops containing
/// zero global buffer writes and zero barriers, respecting `MAX_LOOP_LIVE_INS`.
/// Default ON; set `0`/`off`/`false`/`no` to disable.
pub fn licm_srv_loads_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LICM_SRV_LOADS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| bool_switch_default_on(std::env::var_os("LARP_LICM_SRV_LOADS").as_deref()))
}

/// `LARP_COALESCE_STORES`: vectorizes contiguous non-wrapping plain-UAV
/// `dx.op.rawBufferStore.{i32,f32}` sequences into single `mask=3/7/15` stores
/// with promoted alignment (`8`/`16`) when no intervening reads/writes/barriers exist.
/// Default ON; set `0`/`off`/`false`/`no` to disable.
pub fn coalesce_stores_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_COALESCE_STORES.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| bool_switch_default_on(std::env::var_os("LARP_COALESCE_STORES").as_deref()))
}

/// `LARP_SKIP_GATES`: gates pure select-only cones behind `WaveActiveAnyTrue`
/// branches in non-pixel shaders (`bitcode::opt::GATES`, bit 512 of `LARP_SHADER_OPT`).
/// Never runs on pixel shaders. Default ON; set `0`/`off`/`false`/`no` to disable.
pub fn skip_gates_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_SKIP_GATES.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| bool_switch_default_on(std::env::var_os("LARP_SKIP_GATES").as_deref()))
}

fn parse_uniform_loads_override(value: Option<&std::ffi::OsStr>) -> Option<bool> {
    match value
        .and_then(|v| v.to_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    }
}

/// `LARP_UNIFORM_LOADS`: post-optimisation scalarization wrapping wave-uniform
/// non-constant `dx.op.rawBufferLoad.{i32,f32}` byte offsets in deduplicated
/// `dx.op.waveReadLaneFirst.i32(118, off)` so AMD emits scalar SMEM loads.
///
/// Default OFF (opt-in via `LARP_UNIFORM_LOADS=1`): setting `SFI0::WAVE_OPS`
/// across ~2,000 shaders caused a 10x `amdxc64` cold-compile regression and an
/// `amdxc64.dll+0x5fe26b` compiler crash on RDNA 4. Set `1`/`on`/`true`/`yes`
/// to opt in, or `0`/`off`/`false`/`no` to force off.
pub fn uniform_loads_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_UNIFORM_LOADS.get() {
        return on;
    }
    static OVERRIDE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let ov = *OVERRIDE
        .get_or_init(|| parse_uniform_loads_override(std::env::var_os("LARP_UNIFORM_LOADS").as_deref()));
    ov.unwrap_or(false)
}

/// Reads the `LARP_W32_BARRIER_OPT` toggle (default ON unless `0`/`off`/`false`/`no`).
fn w32_barrier_opt_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_W32_BARRIER_OPT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| w32_requested(std::env::var_os("LARP_W32_BARRIER_OPT").as_deref()))
}

/// `LARP_W32_BARRIER_OPT` for a shader with declared DXIL wave size `wave_size`:
/// compiler-level Wave32 dead `barrier(9)` and redundant LDS synchronization elimination
/// (intra-block covered/RAR/dead-tail TGSM barriers in `bitcode::opt::W34_BARRIERS`,
/// same-constant full-word `ds_write` and identical returnless commutative atomic run
/// coalescing in `lds_left_out`, and hardened `lane_uniform` first-lane elision).
///
/// Active strictly on NVIDIA Wave32 hosts (`lower::host_nvidia() && host_uses_wave32()`)
/// when `wave_size` is untagged or `Some(32)`. Always OFF on AMD (including RDNA 4
/// explicit `[WaveSize(32)]`, where `amdxc64` can hang with `0x887A0006` under
/// deleted TGSM barriers / cooperative ballot rewrites) and Intel Arc / WARP, when
/// `LARP_W32_BARRIER_OPT=0/off/false/no`, or on a Wave64 host retrying one program
/// with Wave32 lowering.
pub fn w32_barrier_opt_for(wave_size: Option<u32>) -> bool {
    if lower::retrying_as_wave32() || !lower::host_nvidia() || !host_uses_wave32() {
        return false;
    }
    if matches!(wave_size, Some(w) if w != 32) {
        return false;
    }
    w32_barrier_opt_enabled()
}

/// Host-level `LARP_W32_BARRIER_OPT` flag for cache/manifest keying: true only on
/// NVIDIA Wave32 hosts when enabled and not retrying Wave32 lowering.
pub fn w32_barrier_opt() -> bool {
    w32_barrier_opt_for(None)
}

/// Whether this process runs under Wine (ntdll exports `wine_get_version`), as `larp-gpu`'s
/// `host::on_wine` tells: the default of the translator switches measured on Windows only.
fn on_wine() -> bool {
    static WINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WINE.get_or_init(|| {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
            // SAFETY: plain lookups in ntdll, always loaded.
            unsafe {
                let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
                !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
            }
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
}

/// Whether the NVIDIA/vkd3d-proton buffer-offset `umin` clamp can be skipped on
/// bounded descriptor-heap views (`createHandleFromHeap`), while strictly keeping
/// it on unbounded root descriptors (`createHandleFromBinding`) and `cbufferLoadLegacy`.
/// Active only on native Windows AMD (`host_is_amd() && !on_wine()`; upstream
/// `larpcity/larp#5509`).
pub fn skip_heap_umin_clamp_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_SKIP_HEAP_UMIN_CLAMP.get() {
        return on;
    }
    host_is_amd() && !on_wine()
}

/// A translator switch that is on by default on Windows and off under Wine (vkd3d-proton):
/// `1` turns it on, `0` off, anything else (or unset) leaves the default.
fn windows_switch(name: &str) -> bool {
    match std::env::var(name).ok().as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => !on_wine(),
    }
}

/// `LARP_LOOP_EXIT`: a loop whose back edge is a block of its own (a latch reached from one
/// branch whose other side leaves the loop) meets its iteration limit ([`loop_limit`]) in that
/// branch and leaves through the loop's own exit, as a loop whose branch goes straight back
/// already does, instead of returning from the program at the latch. That return inside each
/// loop made AMD's compiler keep the values of the whole program live through its loops
/// (CS_Gather_Classified_19: 256 VGPRs and spills, 144 without). A lane stopped by the limit
/// then goes on after the loop (a pixel lane is no longer discarded there). On by default on
/// Windows (measured on an RX 7900 XT), off under Wine (never measured under vkd3d-proton);
/// `0` / `1` say otherwise. Part of the translation: the shader cache keys on it
/// ([`crate::SWITCHES`], and its value as this host takes it). Ported from cool_fox 6becc5fc2.
pub fn loop_exit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| windows_switch("LARP_LOOP_EXIT"))
}

/// `LARP_JOIN_EDGES`: empty edge blocks are left out of the module
/// ([`bitcode::Module::skip_empty_edges`]), so that a loop whose exits all lead to one join
/// has one exit block, as DXC's code has, not one empty block per exit, which the AMD
/// compiler joined behind per-lane flags (CS 8cb27ccf 144 -> 72 VGPRs, 57724872 96 -> 45).
/// Exact: no instruction moves. On by default on Windows (measured on an RX 7900 XT), off
/// under Wine (never measured under vkd3d-proton); `0` / `1` say otherwise. Part of the
/// translation: the shader cache keys on it ([`crate::SWITCHES`], and its value as this host
/// takes it). Ported from cool_fox 1e316adbe.
pub fn join_edges() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| windows_switch("LARP_JOIN_EDGES"))
}

/// The clean-up passes that run over a translated program before it is
/// written (`bitcode::opt`): a set of that module's pass bits. Every pass
/// is exact, so the switch is for telling a translator fault from a
/// clean-up fault, and for measuring what the clean-up is worth.
/// `LARP_SHADER_OPT`:
/// - unset: every pass.
/// - `0`: none (the module as the lowering made it).
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 one read for one place of a buffer the program cannot change,
///   over the blocks above it.
///
/// Part of the translation: the shader cache keys on it (`larp-gpu`'s
/// does).
pub fn shader_opt() -> u32 {
    static PASSES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PASSES.get_or_init(|| {
        let mut bits = parse_shader_opt(std::env::var("LARP_SHADER_OPT").ok().as_deref());
        if !bool_switch_default_on(std::env::var_os("LARP_SKIP_GATES").as_deref()) {
            bits &= !bitcode::opt::GATES;
        }
        bits
    })
}

#[cfg(test)]
thread_local! {
    /// For tests on this thread: overrides [`selective_fast_fp_enabled`] without racing on env vars.
    pub(super) static TEST_SELECTIVE_FAST_FP: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_AMD_FAST_FP` without racing on env vars.
    pub(super) static TEST_AMD_FAST_FP: std::cell::Cell<Option<Option<bool>>> =
        const { std::cell::Cell::new(None) };
    /// For tests on this thread: overrides `LARP_NVIDIA_STRICT_FP` without racing on env vars.
    pub(super) static TEST_NVIDIA_STRICT_FP: std::cell::Cell<Option<Option<bool>>> =
        const { std::cell::Cell::new(None) };
}

/// Whether the PCI device id `device` of an AMD (`0x1002`) adapter is an RDNA 2 card (RX 6000,
/// discrete), by the ranges Linux's `amdgpu` lists for its chips: Navi 21 (`0x73A0`-`0x73BF`),
/// Navi 22 (`0x73C0`-`0x73DF`), Navi 23 (`0x73E0`-`0x73FF`) and Navi 24 (`0x7420`-`0x743F`).
/// The RX 7600M XT (`0x73F0`, Navi 33) is an RDNA 3 exception inside the Navi 23 range.
/// The RDNA 2 graphics of APUs (Van Gogh, Rembrandt, Raphael, Mendocino) are not counted.
pub fn rdna2_device(device: u32) -> bool {
    device != 0x73F0 && matches!(device, 0x73A0..=0x73FF | 0x7420..=0x743F)
}

/// Whether the PCI device id `device` of an AMD (`0x1002`) adapter is an RDNA 4 card (RX 9000,
/// discrete): Navi 48 (RX 9070 XT, 9070, 9070 GRE: `0x7550`-`0x755F`) and Navi 44 (RX 9060 XT,
/// 9060: `0x7590`-`0x759F`), as Linux's `amdgpu` lists them.
pub fn rdna4_device(device: u32) -> bool {
    matches!(device, 0x7550..=0x755F | 0x7590..=0x759F)
}

/// `LARP_AMD_FAST_FP` as read: `Some(true)` for `1`, `Some(false)` for `0`, `None` unset or
/// anything else (the host's default).
fn read_amd_fast_fp(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

/// [`amd_strict_fp`] of a host (`is_amd`, `rdna4`: an RX 9000 card) and `LARP_AMD_FAST_FP`
/// as read (`keep_fast`): safe `0x18` fast-math (`nsz | arcp`, without `UnsafeAlgebra`/`nnan`/`ninf`)
/// on AMD RDNA 2/3, full `0x1f` fast-math on RDNA 4 and non-AMD unless the switch overrides.
fn strict_fp_for(is_amd: bool, rdna4: bool, keep_fast: Option<bool>) -> bool {
    is_amd && !keep_fast.unwrap_or(rdna4)
}

/// Whether an AMD host uses NaN/Inf-safe fast float math (`0x18` = `nsz | arcp`, omitting
/// `UnsafeAlgebra`/`nnan`/`ninf`, instead of full `0x1f`) in [`bitcode::Module::write`].
///
/// With `nnan`/`ninf` (`0x02 | 0x04`), `amdxc64.dll` optimized away NaN/Inf guards and turned
/// `0 * Inf` into NaN, producing solid black patches in shaded areas on RX 6000 and RX 7000
/// cards (RDNA 2/3, vodka-rdna #22, #23, #38).
///
/// RX 9000 cards (RDNA 4, `host_is_amd_rdna4() == true`) keep full `0x1f` fast float math by
/// default: RDNA 4 keeps maximum FPS and avoids the strict-form `Gather_Classified_0` world-entry
/// hang (#65) and sky-edge dark squares (#58).
/// `LARP_AMD_FAST_FP=1` forces full `0x1f` fast math on any AMD card; `LARP_AMD_FAST_FP=0` forces
/// safe `0x18` (`nsz | arcp`) fast math on any AMD card, RDNA 4 included. Non-AMD GPUs always return `false`.
pub fn amd_strict_fp() -> bool {
    #[cfg(test)]
    let asked = match TEST_AMD_FAST_FP.get() {
        Some(v) => v,
        None => {
            static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
            *ASKED.get_or_init(|| read_amd_fast_fp(std::env::var("LARP_AMD_FAST_FP").ok().as_deref()))
        }
    };
    #[cfg(not(test))]
    let asked = {
        static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
        *ASKED.get_or_init(|| read_amd_fast_fp(std::env::var("LARP_AMD_FAST_FP").ok().as_deref()))
    };
    strict_fp_for(lower::host_is_amd(), lower::host_is_amd_rdna4(), asked)
}

/// `LARP_NVIDIA_STRICT_FP` as read: `Some(true)` for `1`/`on`/`true`/`yes`,
/// `Some(false)` for `0`/`off`/`false`/`no`, `None` unset or anything else (host default).
fn read_nvidia_strict_fp(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    }
}

/// [`nvidia_strict_fp`] of a host (`is_amd`) and `LARP_NVIDIA_STRICT_FP` as read:
/// default ON on non-AMD hosts (`!is_amd`), OFF on AMD hosts (which use [`amd_strict_fp`]).
fn nvidia_strict_fp_for(is_amd: bool, override_val: Option<bool>) -> bool {
    !is_amd && override_val.unwrap_or(true)
}

/// Whether a non-AMD (NVIDIA / Intel / WARP) host uses NaN/Inf-safe fast float math
/// (`0x18` = `nsz | arcp`, omitting `UnsafeAlgebra`/`nnan`/`ninf`, instead of full `0x1f`)
/// in [`bitcode::Module::write`].
///
/// Default ON on non-AMD hosts (`LARP_NVIDIA_STRICT_FP` unset or `1`): prevents
/// `ptxas`/`nvwgf2umx` from stripping NaN guards (distant NPC dark spots on RTX 4060
/// and Blackwell `610.88` miscompiles). Set `LARP_NVIDIA_STRICT_FP=0` to opt out.
/// Always returns `false` on AMD hosts (which are controlled by [`amd_strict_fp`]).
pub fn nvidia_strict_fp() -> bool {
    #[cfg(test)]
    let asked = match TEST_NVIDIA_STRICT_FP.get() {
        Some(v) => v,
        None => {
            static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
            *ASKED.get_or_init(|| {
                read_nvidia_strict_fp(std::env::var("LARP_NVIDIA_STRICT_FP").ok().as_deref())
            })
        }
    };
    #[cfg(not(test))]
    let asked = {
        static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
        *ASKED.get_or_init(|| {
            read_nvidia_strict_fp(std::env::var("LARP_NVIDIA_STRICT_FP").ok().as_deref())
        })
    };
    nvidia_strict_fp_for(lower::host_is_amd(), asked)
}

/// Whether [`bitcode::Module::write`] emits safe `0x18` (`nsz | arcp`, without
/// `UnsafeAlgebra`/`nnan`/`ninf`) for fast float arithmetic on this host.
pub(super) fn safe_fast_fp() -> bool {
    amd_strict_fp() || nvidia_strict_fp()
}

pub(super) fn parse_selective_fast_fp(value: Option<&str>) -> bool {
    !matches!(
        value.map(str::trim),
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
    )
}

/// Whether selective fast-math (`LARP_SELECTIVE_FAST_FP`) is enabled:
/// geometry/depth/clip/cull/barycentrics outputs (`SV_Position`, `SV_ClipDistance`,
/// `SV_CullDistance`, `SV_Depth*`, `SV_Barycentrics`) plus `isSpecialFloat` /
/// `fcmp ord|uno` / `fdiv` / non-finite backward cones stay strictly IEEE-exact,
/// while shading & compute arithmetic gains `FMad` contraction, `Saturate` folding,
/// LLVM `fast` flags, and 1-op `dx.op.legacyF32ToF16`.
///
/// Defaults to `true` (ON); set `LARP_SELECTIVE_FAST_FP=0` / `off` / `false`
/// to revert to strict-everywhere.
pub fn selective_fast_fp_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_SELECTIVE_FAST_FP.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        parse_selective_fast_fp(std::env::var("LARP_SELECTIVE_FAST_FP").ok().as_deref())
    })
}

/// Stable cache/manifest tag for [`selective_fast_fp_enabled`]: `"selective"` when
/// enabled, `"0"` when disabled.
pub fn selective_fast_fp_cache_tag() -> &'static str {
    if selective_fast_fp_enabled() {
        "selective"
    } else {
        "0"
    }
}

/// Whether pixel-shader discard calls are deferred to a unified exit block.
/// This is an opt-in workaround for an AMD RDNA 2 DXIL compiler miscompile;
/// it leaves translations unchanged unless LARP_DEFER_DISCARDS=1.
pub fn defer_pixel_discards() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LARP_DEFER_DISCARDS").is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on"
            )
        })
    })
}

/// `LARP_SHADER_OPT`'s value; every pass when it is unset or
/// unreadable.
fn parse_shader_opt(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    parsed.map_or(bitcode::opt::ALL, |n| n & bitcode::opt::ALL)
}

/// `LARP_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    match parsed {
        Some(n) if n > 0 => n,
        _ => lower::LOOP_LIMIT,
    }
}

/// The digest D3D12 checks in a DXBC container's header (bytes 4..20): the
/// hash of the container's bytes from 20 on, as translations carry it
/// (`container::hash`). For containers made elsewhere (shader replacement).
pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    /// Table descriptors (root parameter, dword in the table), in order,
    /// whose buffer the shader moves sixteen bits a channel through as
    /// unsigned integers, through an unsigned handle: every access through
    /// the place is a d16
    /// typed access (`buffer_load_format_d16_*`, `buffer_store_format_d16_*`)
    /// or a format load whose result the code reads only as halves, and the
    /// program picks nothing from that table at run time. On the console
    /// those 16 bits move as they are through a 16-bit integer view (the
    /// title's `R16G16B16A16_UINT` and `R16_UINT` buffers) and a 16-bit
    /// float one alike; an unsigned view carries them unchanged, and the
    /// host shows a 16-bit float or signed buffer view at these places as
    /// the unsigned format of the same layout.
    pub half_views: Vec<(u8, u32)>,
    /// The accesses lowered so, for the log.
    pub half_accesses: u32,
    /// A console wave64 compute program run as two host waves of 32 that meet at a group
    /// barrier around its LDS accesses (`lower::Lower::split_lds`): the meetings made, and
    /// those left out where no LDS write can lie since the halves last met
    /// (`lower::lds_left_out`). Zero for every other program.
    pub lds_meetings: [u32; 2],
    /// The tables' constant views the program reads, each one it loads from
    /// a fixed place in a table ([`SLOT_TABLES`]): root parameter, dword of
    /// the view in its table, the end of the bytes it reads there at
    /// offsets fixed in its code, and the number of its reads at offsets
    /// the code computes. For the host's diagnostics: the reads past a
    /// view's size.
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    /// The table entries (root parameter, entry) whose dword the program
    /// takes as a view's heap slot alone: it reads the view's descriptor as
    /// numbers (its size), reads or writes the view through a handle that
    /// is no raw shader view's, or (for the programs
    /// `by_hash::BOUNDED_SCALAR_READS` names) needs its bounds for a scalar
    /// buffer read at an offset the code computes. With
    /// [`EVERY_ENTRY`] for the entry: any entry of the table (it reaches
    /// the table for such a use at a place its code does not fix). At
    /// every other entry the host may name a buffer view's bytes where they
    /// lie in place of a view ([`BYTES_IN_HEAP`]): the program makes only
    /// raw handles of it, which take the dword either way, or none.
    pub slot_views: Vec<(u8, u32)>,
}

/// The entry of [`HostShader::slot_views`] that stands for every entry of
/// its table.
pub const EVERY_ENTRY: u32 = u32::MAX;

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer (the console's user-data index).
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// Variant requested of [`translate_variant`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslateVariant {
    Normal,
    QuadMasked,
    MeshDepthOnly,
}

thread_local! {
    /// Whether mesh translation strips non-system vertex/primitive attributes
    /// for depth-only / shadow-only pipelines with no pixel shader.
    static MESH_DEPTH_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn with_mesh_depth_only<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            MESH_DEPTH_ONLY.set(self.0);
        }
    }
    let _reset = Reset(MESH_DEPTH_ONLY.replace(true));
    f()
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    translate_variant(container, TranslateVariant::Normal)
}

/// Translates `container` for the requested [`TranslateVariant`].
pub fn translate_variant(
    container: &[u8],
    variant: TranslateVariant,
) -> Result<HostShader, ShaderError> {
    let run = || {
        let first = translate_for_host(container);
        // A host whose widest waves are 64 lanes (AMD RDNA) runs waves of 32 too: a program
        // that does not translate for 64 lanes is translated once more with the forms for 32
        // lanes, the ones tested on NVIDIA. Every program that translates stays as it was.
        if matches!(first, Err(ShaderError::Unsupported { .. }))
            && lower::host_runs_wave64()
            && !host_uses_wave32()
            && let Ok(shader) = lower::with_forced_wave32(|| translate_for_host(container))
        {
            return Ok(shader);
        }
        first
    };
    match variant {
        TranslateVariant::Normal => run(),
        TranslateVariant::QuadMasked => lower::with_quad_mask(run),
        TranslateVariant::MeshDepthOnly => with_mesh_depth_only(run),
    }
}

/// [`translate`] with the forms of the host's wave size (or those [`lower::with_forced_wave32`]
/// asks for).
fn translate_for_host(container: &[u8]) -> Result<HostShader, ShaderError> {
    let _zone = larp_tracy::zone!("shader: translate");
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    // Host ray queries in place of listed structure walks ([`sites`]); as before if that
    // form does not translate.
    if let Some(q) = sites::substituted(&c, &native, &p) {
        match translate_built(&c, &native, &q) {
            Ok(shader) => return Ok(shader),
            Err(e) => sites::note(by_hash::hash(&c), &format!("translated with its walks: {e}")),
        }
    }
    translate_built(&c, &native, &p)
}

/// Translates `container` for a compute PSO wave-pin retry (`LARP_WAVE_PIN_RETRY`):
/// when `unpinned` is true, drops the redundant `[WaveSize(N)]` declaration on a
/// host whose waves are strictly size `N`; when `unpinned` is false, re-translates
/// using exact 32-lane wave forms on a host supporting 32-lane waves.
pub fn translate_wave_retry(container: &[u8], unpinned: bool) -> Result<HostShader, ShaderError> {
    if unpinned {
        shader::with_wave_unpinned(|| translate(container))
    } else {
        lower::with_forced_wave32(|| translate_for_host(container))
    }
}

/// [`translate`] of a mesh program's container for a depth-only pipeline with
/// no pixel shader: keeps only rasterizer-consumed system outputs (`SV_Position`,
/// `SV_ClipDistance`, `SV_CullDistance`, `SV_RenderTargetArrayIndex`,
/// `SV_ViewportArrayIndex`) so dead attribute math and loads are eliminated.
pub fn translate_mesh_depth_only(container: &[u8]) -> Result<HostShader, ShaderError> {
    translate_variant(container, TranslateVariant::MeshDepthOnly)
}

/// [`translate`] of a pixel program's container, as the variant that takes the
/// quad sample mask: the program begins by killing every pixel whose bit of the
/// [`USER_QUAD_MASK`] dword is clear, and is depth-tested after it runs
/// (`lower::with_quad_mask`). Programs of other stages translate as by [`translate`].
pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    translate_variant(container, TranslateVariant::QuadMasked)
}

/// The pixel stage of the quad mask variant of a pipeline that has none (depth or
/// stencil only): it reads the position the first stage writes (`first`, its
/// translation's container, at the same row of its signature), kills the pixels
/// whose bit of the [`USER_QUAD_MASK`] dword is clear and writes no target.
pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(first)?;
    let outputs = match c.part(FourCC::OSG1) {
        Some(part) => signature(part.data)?,
        None => Vec::new(),
    };
    let mut position = outputs
        .into_iter()
        .find(|e| e.kind == 3)
        .ok_or(ShaderError::Malformed("a first stage that writes no position"))?;
    position.interp = 4;
    position.usage = 0;
    let mut s = shader::Shader::new(true);
    s.inputs = vec![position];
    let b = s.entry;
    let h = s.user_data_handle();
    s.user_data = 1;
    let row = s.m.i32(0);
    let r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
    let mask = s.m.extract(b, r, 0);
    s.kill_by_quad_mask(b, 0, mask);
    s.m.terminate(b, bitcode::Term::Ret);
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil: s.finish(),
        user_data: vec![UserData { index: 0, slot: 0, root: RootType::Other(USER_QUAD_MASK), dword: 0 }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        lds_meetings: [0; 2],
    })
}

/// The program of `c` that [`translate`] translates: its vertex, pixel, compute or mesh
/// program.
fn translated_program(c: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })
}

/// Whether [`translate`] of `container` can differ between builds with and without the
/// `diagnostics` feature: in a diagnostics build, for a program with a site with a candidate body
/// in [`sites`]' table, which such a build counts ([`sites::counted`], for no other program).
/// The translation reads the feature nowhere else but in [`loop_limit`], whose value is a setting
/// of its own. The shader cache keys on it.
pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted() && Container::parse(container).is_ok_and(|c| sites::has_bodies(by_hash::hash(&c)))
}

/// What `LARP_NO_LIVE_QUADS` says of the pixel programs whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]): which of them are translated with those lanes
/// leaving at the kill instead ([`structure::without_live_quads`]).
///
/// On AMD cards under Windows (RX 6800 XT, RX 6950 XT, RX 6600 and RX 9070 XT in the reports;
/// driver 32.0.21045.29003) a pixel program in the first form removed the device seconds
/// into the world (0x887A0006, a page fault at an address inside no allocation): its kill
/// reads the live bit of the four lanes of the quad (`isHelperLane`, four `QuadReadLaneAt`),
/// and the lanes of a quad without a live lane leave there (`discard`, `ret`). Several
/// programs of that form each did it alone, and with every one in the other form the world
/// ran on (#353: Dyll-Dot found the form and wrote the switch; #430: 88 minutes on the
/// RX 6950 XT). Why the driver faults on it is not known.
///
/// The other form is the one a program falls back to when the first does not translate:
/// a killed lane is no quad partner past the kill, so derivatives at the edge of an
/// alpha-tested surface can differ.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NoLiveQuads {
    /// Not set, or not readable: every such program on an AMD host under Windows, none on another
    /// (nor under Wine, [`live_quads_host`]).
    ByHost,
    /// `0`, `off`, `none`, `false`, `no`.
    None,
    /// `1`, `on`, `all`, `true`, `yes`, also as one entry of a list (`all,<hash>`).
    All,
    /// A list of program hashes (16 hex digits each, `0x` before them allowed, by commas), in order.
    Named(Vec<u64>),
}

/// The words for every program and for none, as `LARP_NO_LIVE_QUADS` takes them (case aside).
const NO_LIVE_QUADS_ALL: [&str; 5] = ["1", "on", "all", "true", "yes"];
const NO_LIVE_QUADS_NONE: [&str; 5] = ["0", "off", "none", "false", "no"];

#[cfg(test)]
fn parse_no_live_quads(value: Option<&str>) -> NoLiveQuads {
    read_no_live_quads(value).0
}

/// [`NoLiveQuads`] of a `LARP_NO_LIVE_QUADS` value, and the entries of a list that are no
/// program hash and no word for every program, as written (for the log, [`no_live_quads_unread`]).
fn read_no_live_quads(value: Option<&str>) -> (NoLiveQuads, Vec<String>) {
    let v = value.map(str::trim).unwrap_or_default();
    let word = v.to_ascii_lowercase();
    if word.is_empty() {
        return (NoLiveQuads::ByHost, Vec::new());
    }
    if NO_LIVE_QUADS_NONE.contains(&word.as_str()) {
        return (NoLiveQuads::None, Vec::new());
    }
    if NO_LIVE_QUADS_ALL.contains(&word.as_str()) {
        return (NoLiveQuads::All, Vec::new());
    }
    let hash = |h: &str| {
        let digits = h.strip_prefix("0x").or_else(|| h.strip_prefix("0X")).unwrap_or(h);
        (digits.len() == 16).then(|| u64::from_str_radix(digits, 16).ok()).flatten()
    };
    let (mut named, mut unread, mut all) = (Vec::new(), Vec::new(), false);
    for entry in v.split(',').map(str::trim).filter(|h| !h.is_empty()) {
        if NO_LIVE_QUADS_ALL.contains(&entry.to_ascii_lowercase().as_str()) {
            all = true;
        } else if let Some(h) = hash(entry) {
            named.push(h);
        } else {
            unread.push(entry.to_owned());
        }
    }
    let asked = if all {
        // Every program: the hashes beside it name some of them.
        NoLiveQuads::All
    } else if named.is_empty() || !unread.is_empty() {
        // An entry that is no hash: as not set, so an AMD host keeps its default.
        NoLiveQuads::ByHost
    } else {
        named.sort_unstable();
        named.dedup();
        NoLiveQuads::Named(named)
    };
    (asked, unread)
}

impl NoLiveQuads {
    /// Whether the pixel program `hash` is translated with its killed lanes leaving at the kill.
    fn takes(&self, host_amd: bool, hash: u64) -> bool {
        match self {
            NoLiveQuads::ByHost => host_amd,
            NoLiveQuads::None => false,
            NoLiveQuads::All => true,
            NoLiveQuads::Named(named) => named.binary_search(&hash).is_ok(),
        }
    }

    /// What the translation cache keys: nothing when no program is taken, so the keys of
    /// the hosts and runs it changes nothing for stay as they were.
    fn key(&self, host_amd: bool) -> Option<String> {
        match self {
            NoLiveQuads::ByHost => host_amd.then(|| "all".to_owned()),
            NoLiveQuads::None => None,
            NoLiveQuads::All => Some("all".to_owned()),
            NoLiveQuads::Named(named) => {
                Some(named.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(","))
            }
        }
    }
}

fn no_live_quads_read() -> &'static (NoLiveQuads, Vec<String>) {
    static ASKED: std::sync::OnceLock<(NoLiveQuads, Vec<String>)> = std::sync::OnceLock::new();
    ASKED.get_or_init(|| read_no_live_quads(std::env::var("LARP_NO_LIVE_QUADS").ok().as_deref()))
}

fn no_live_quads() -> &'static NoLiveQuads {
    &no_live_quads_read().0
}

/// The entries of `LARP_NO_LIVE_QUADS` that were not read (no program hash, no word for every
/// program), as written: for the log, which this crate does not write.
pub fn no_live_quads_unread() -> &'static [String] {
    &no_live_quads_read().1
}

/// `LARP_NO_LIVE_QUADS` as it comes out on this host ([`NoLiveQuads`]), for the translation
/// cache's key and the log: `all`, a list of hashes, or nothing. The host's vendor is read
/// at each call (`set_host_amd`, when the host device is made), not kept.
pub fn no_live_quads_key() -> Option<String> {
    no_live_quads().key(live_quads_host())
}

/// The host [`NoLiveQuads::ByHost`] takes programs on: an AMD card under Windows only. The
/// device losses it avoids were AMD's Windows driver's (`amdxc64`); under Wine the programs go
/// to vkd3d-proton and RADV/ACO, which run the first form, and the other form there gives the
/// quad partners of killed lanes undefined derivatives (rainbow glass and lamps on an RX 9070 XT
/// under Proton). As `LARP_LOOP_EXIT` and `LARP_JOIN_EDGES`, measured on Windows only.
fn live_quads_host() -> bool {
    lower::host_is_amd() && !on_wine()
}

/// [`translate`] with every pixel program's killed lanes leaving at the kill, whatever
/// `LARP_NO_LIVE_QUADS` says: the form [`NoLiveQuads`] picks, for tools and tests.
pub fn translate_leaving_at_kills(container: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    FELL_BACK.with(|f| f.set(None));
    structure::without_live_quads(|| translate_structured(&c, &native, &p))
}

/// [`translate`] of the program built. A pixel program whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]) and does not translate so is translated with them
/// leaving at the kill ([`structure::without_live_quads`]), as before they went on; so is
/// one `LARP_NO_LIVE_QUADS` takes ([`NoLiveQuads`]), without the first form being tried.
fn translate_built(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        // Whole-quad mode is a pixel program's: no other stage has a kill that goes on.
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    if no_live_quads().takes(live_quads_host(), by_hash::hash(c)) && !structure::live_quad_sources(p).is_empty() {
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    match translate_structured(c, native, p) {
        Err(e) if !structure::live_quad_sources(p).is_empty() => {
            FELL_BACK.with(|f| f.set(Some(e)));
            structure::without_live_quads(|| translate_structured(c, native, p))
        }
        r => r,
    }
}

thread_local! {
    /// Why the last [`translate_built`] on this thread left its killed lanes leaving at the
    /// kill, if it did ([`live_quads_fell_back`]).
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

/// Whether the last translation on this thread fell back to killed lanes leaving at the kill,
/// with the error of the attempt that had them go on; taken once.
pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

/// The kills of the last emission on this thread ([`emit`]) whose branch a lane takes by its
/// quad ([`structure::live_quad_sources`]): those where a quad with no live lane leaves, and
/// those where every lane goes on (the kill sits where a quad's lanes may be apart).
pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

/// The kills of `container`'s pixel program whose killed lanes go on with their quad
/// ([`structure::live_quad_sources`]): mask operations whose result an `s_wqm` reads and whose
/// SCC a branch reads. Zero for any other program, and for one that does not build.
pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Ok(native) = translated_program(&c) else { return 0 };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = crate::spill::build(&native) else { return 0 };
    let sources = structure::live_quad_sources(&p);
    let read: std::collections::HashSet<_> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name().starts_with("s_cbranch_scc"))
        .filter_map(|i| i.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.write(ir::Reg::Scc).is_some_and(|s| read.contains(&s)))
        .filter(|i| i.writes.iter().any(|&(r, v)| matches!(r, ir::Reg::S(_)) && sources.contains(&v)))
        .count()
}

/// The instructions of `container`'s program that read other lanes as the console's lanes:
/// [pixel reads within a quad, compute samples with implicit derivatives, `ds_bpermute_b32` in a
/// compute wave of 64] ([`lower::lane_reads`]). Zeros for a program that does not build.
pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else { return [0; 3] };
    let Ok(native) = translated_program(&c) else { return [0; 3] };
    let Ok(p) = crate::spill::build(&native) else { return [0; 3] };
    lower::lane_reads(&p, native.stage, native.wave64)
}

/// [`translate_built`] of one structurisation.
fn translate_structured(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let st = structure::structure(p);
    let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(p, native)?;
    let st = st?;
    emit(c, native, p, &st, &io, &res)
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let _zone = larp_tracy::zone!("shader: emit");
    // `LARP_F16_NATIVE` (report or 1): the narrowings of the form that stands, counted once.
    f16native::begin();
    // `LARP_INTERP_HIGH_HALF=report`: count f16 interpolations once without per-compile overhead in Live mode.
    if interphigh::interp_high_half() == interphigh::InterpHigh::Report {
        interphigh::scan(by_hash::hash(c), native.stage, p);
    }
    let r = ir::with_gone(by_hash::stripped_gone(c), || {
        match emit_forms(c, native, p, st, io, res) {
            // A descriptor only measured: once more with eight-dword loads taken for 2D
            // images ([`lower::with_measured_descriptors`]).
            Err(ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {
                lower::with_measured_descriptors(|| emit_forms(c, native, p, st, io, res))
            }
            r => r,
        }
    });
    if f16native::f16_native() == f16native::F16Native::Report
        && let Ok(shader) = &r
    {
        f16native::settle(by_hash::hash(c), native.stage, &shader.dxil);
    }
    r
}

/// [`emit`]: the forms tried.
fn emit_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    lower::take_live_quads();
    // the rules of this one program, for every form of it tried below
    let _rules = by_hash::enter(by_hash::rules(c));
    let _hash = by_hash::enter_hash(by_hash::hash(c));
    // and its lowering details by its own hash ([`by_hash::Lowering`])
    let _lowering = by_hash::enter_lowering(by_hash::lowering(c));
    // A program named in [`by_hash`]: each host wave as a wave of its own, where its wave-wide
    // values are the allocation idiom's ([`lower::wave_local`]), before the form that has the
    // two host waves exchange them.
    if by_hash::rule(c) == Some(by_hash::Rule::LocalWaves)
        && native.stage == HwStage::Cs
        && native.wave64
        && host_uses_wave32()
        && lower::wave_local(p, st).is_ok()
    {
        let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
        if matches!(&local, Ok((_, wave)) if *wave != Some(64)) {
            return local.map(|(shader, _)| shader);
        }
    }
    // Ported from VODKA 0.7.5 (926b76c, `split_lds_atomics`): a console wave64 compute program
    // whose group is one console wave and which does two or more returning LDS counter atomics
    // (`ds_add_rtn_u32`, `ds_sub_rtn_u32`). Split into two 32-lane host waves, the halves race
    // at each atomic on their own, so the counters can be handed out in different orders than
    // on the console (CS_Visibility 369cbe906ea72764 assigns emitter sort-key prefixes and
    // sorted-buffer base offsets that way: particles drawn with another emitter's texture, and
    // blinking). Run the console wave whole instead, two console lanes to a host thread. Unlike
    // VODKA, a program the pairing refuses keeps its other forms (as before this change).
    // `LARP_LDS_PAIRS=0` turns it off ([`lds_pairs`]).
    if native.stage == HwStage::Cs
        && host_uses_wave32()
        && lds_pairs()
        && one_console_wave(native)
        && p.blocks
            .iter()
            .flat_map(|blk| &blk.insts)
            .filter(|inst| matches!(inst.name(), "ds_add_rtn_u32" | "ds_sub_rtn_u32"))
            .count()
            >= 2
    {
        let paired = lane_pairs(c, native, p);
        let ok = matches!(&paired, Ok((_, wave)) if *wave != Some(64));
        if ok {
            return paired.map(|(shader, _)| shader);
        }
    }
    let original = emit_program(c, native, p, st, io, res);
    // A console wave64 compute program on a host that runs the console's waves (64 lanes,
    // AMD) refused where not every lane runs: once more without its early-outs, then
    // without its skips, as the 32-lane forms below do. Only for programs that do not
    // translate otherwise; every other program's translation stays as it was.
    if !host_uses_wave32()
        && native.stage == HwStage::Cs
        && native.wave64
        && matches!(&original, Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what))
    {
        for form in [ir::without_early_outs(p), ir::without_skips(p, false), ir::without_skips(p, true)] {
            let Some(p) = form else { continue };
            let Ok(st) = structure::structure(&p) else { continue };
            let Ok(io) = io::raise(&p, native) else { continue };
            let Ok(res) = resource::track(&p, &native.layout, native.stage, Some(&st)) else { continue };
            let again = emit_program(c, native, &p, &st, &io, &res);
            if again.is_ok() {
                return again.map(|(shader, _)| shader);
            }
        }
    }
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    if stuck && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        let done = |r: &Result<(HostShader, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        // A program named in [`by_hash`]: as the console runs it, two console lanes to a
        // host thread ([`lane_pairs`]).
        if by_hash::rule(c) == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(c, native, p);
            if done(&paired) {
                return paired.map(|(shader, _)| shader);
            }
        }
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs. Where the
        // wave operations are the allocation idiom ([`lower::wave_local`])
        // that is exact. Other programs are taken the same way last of all,
        // each half-wave giving its own results (approximate: a tile-wide
        // result becomes two half-tile ones).
        let idiom = |p: &ir::Program, st: &structure::Structured| match lower::wave_local(p, st) {
            Ok(()) => true,
            Err(_) => false,
        };
        // The program in two other forms: without its early-outs, and
        // without any branch that only skips code no lane is left for.
        let form = |p: Option<ir::Program>| {
            p.and_then(|p| {
                let st = structure::structure(&p).ok()?;
                let io = io::raise(&p, native).ok()?;
                let res = resource::track(&p, &native.layout, native.stage, Some(&st)).ok()?;
                Some((p, st, io, res))
            })
        };
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), and the two host
        // waves exchange there.
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWide) {
            let again = widen(c, native, p, false, Some((st, io, res)));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), the two host waves
        // exchange there, and first-lane reads of values made of scalars need no exchange
        // ([`lower::with_made`]).
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWideMade) {
            let again = lower::with_made(|| widen(c, native, p, false, Some((st, io, res))));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        let forms = [form(ir::without_early_outs(p)), form(ir::without_skips(p, false))];
        for (p, st, io, res) in forms.iter().flatten() {
            let again = emit_program(c, native, p, st, io, res);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // The form with every skip left out that the code after it cannot see
        // ([`ir::without_skips`]): made where it is first tried (below), taken again last.
        let mut deep = None;
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms that cost group barriers.
                // Every skip left out that the code after it cannot see
                // ([`ir::without_skips`], `deep`): most of the body is then code every
                // lane runs, where the two host waves can exchange.
                let deep = deep.get_or_insert_with(|| form(ir::without_skips(p, true)));
                if let Some((p, st, io, res)) = &*deep {
                    let again = emit_program(c, native, p, st, io, res);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
                // A program named in [`by_hash`]: as the console runs it. The branches around
                // its wave-wide values are taken by the whole console wave ([`widen`], on the
                // program as it is: no skip is left out, so a wave with no lane left for a
                // region stays out of it as on the console), and the two host waves exchange
                // those values there.
                if by_hash::rule(c) == Some(by_hash::Rule::ConsoleBranches) {
                    let again = lower::with_console_branches(|| widen(c, native, p, true, None));
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
            }
            if exact_only {
                continue;
            }
            // The program as it is before its other forms: a host wave on
            // its own may leave at an early-out as the console's wave does,
            // so nothing is gained by leaving the early-outs out, and
            // without them the lanes and groups the console drops after a
            // few loads walk every loop on whatever their records hold
            // (CS_Prop_BatchCull and CS_Tree_BatchCull: counts and offsets
            // read from the heap, in loops nested three deep).
            if idiom(p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
            for f in &forms {
                if let Some((p, st, io, res)) = f
                    && idiom(p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
        }
        if !exact_only {
            // Last: every mask and lane read per host wave.
            for (p, st, io, res) in forms.iter().flatten() {
                let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
            let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
            if done(&local) {
                return local.map(|(shader, _)| shader);
            }
        }
        // Last of all: the per-lane branches around the places still stopped taken as the
        // console takes them, by the whole wave at once ([`widen`]), at two group barriers per
        // such branch, for a program every other form left at 64 lanes. It comes after every
        // other form because it puts group barriers inside branches and loops, and four runs
        // lost the card in a submission of two programs that had just moved to it
        // (`ptfx_CS_lightAtlas_Sprite` and `_Trail`); those programs are taken by an earlier
        // form and never get here. A program left at 64 lanes is refused by a host of 32-lane
        // waves (its pipeline fails, E_INVALIDARG on an RTX 5070), so it never runs either
        // way. On an RTX 5070 this brings `CS_Tiling_Generate_Opaque` and `CS_Visibility` to
        // 32 lanes.
        let deep = deep.get_or_insert_with(|| form(ir::without_skips(p, true)));
        let bases = [
            deep.as_ref().map(|f| &f.0),
            forms[1].as_ref().map(|f| &f.0),
            forms[0].as_ref().map(|f| &f.0),
            Some(p),
        ];
        if let Some(base) = bases.into_iter().flatten().next() {
            let first = std::ptr::eq(base, p).then_some((st, io, res));
            let again = widen(c, native, base, false, first);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // Still at 64 lanes: the host refuses the pipeline (E_INVALIDARG) and the program
        // never runs. Once more without the cautious half of the stall guard of
        // `ir::without_skips` (a skip kept in front of any region that reads lanes and has a
        // loop; one in front of a loop that provably never ends for an empty wave stays): with
        // it CS_CalcRasterClassificationListCounts (eae3498e6553afa8) and its two variants
        // (67353810417f6c19, 4e9b58cc637d9272) keep the skip in front of the thread-0 prefix sum
        // over the group's waves (0xfb8 in eae3...), whose two loops are bounded by scalar
        // counters and end on any wave, and an RTX 4070 refused all three.
        if matches!(&original, Ok((_, Some(64)))) {
            if ir::stall_guard_off() {
                ir::note_still_wide();
            } else {
                let (again, wide) =
                    ir::without_stall_guard(|| emit_forms(c, native, p, st, io, res));
                if again.is_ok() && !wide {
                    return again;
                }
            }
        }
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs), or a scalar descriptor joined there (`lower::Lower::split_join`): right
    // once the wave takes that skip together ([`widen`]; the lowering has named the skipped
    // blocks).
    let original = match original {
        Err(ShaderError::Unsupported { what, .. })
            if native.stage == HwStage::Cs && what == lower::LANE_MASK =>
        {
            let initial_needs = lower::take_needs();
            let initial_wide = if initial_needs.is_empty() {
                Vec::new()
            } else {
                lower::branches_around_of(p, st, res, &initial_needs).unwrap_or_default()
            };
            let again = widen_with(c, native, p, false, initial_wide, Some((st, io, res)));
            match again {
                Ok(_) => again,
                // (a descriptor joined after a per-lane skip: each lane's own, non-uniform,
                // rather than no translation)
                Err(_) => lower::with_split_joins(|| emit_program(c, native, p, st, io, res)),
            }
        }
        other => other,
    };
    let original = original.map(|(shader, _)| shader);
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return original;
    }
    let edges = threading::constant_edges(p, st);
    if edges.is_empty() {
        return original;
    }
    let p = ir::thread_edges(p, &edges)?;
    let st = structure::structure(&p)?;
    let io = io::raise(&p, native)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    match emit_program(c, native, &p, &st, &io, &res) {
        // (a descriptor joined after a per-lane skip, as above: each lane's own rather than
        // no translation)
        Err(ShaderError::Unsupported { what, .. }) if what == lower::LANE_MASK => {
            lower::with_split_joins(|| emit_program(c, native, &p, &st, &io, &res))
        }
        r => r,
    }
    .map(|(shader, _)| shader)
}

#[cfg(test)]
thread_local! {
    /// How many branches the last [`widen`] on this thread took wave-wide, for tests.
    pub(super) static WIDENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Only where a thread group is one console
/// wave: with several, the waves of a group would decide differently and a barrier inside
/// such a branch would wait for threads that never come.
///
/// `per_lane_resources`: the resources are tracked on the per-lane form of the program
/// instead of the widened one. A waterfall loop is proven on what a lane knows where it
/// enters the loop ([`resource::track`]); inside a widened branch a lane knows nothing of
/// its own EXEC bit, the proof fails, and the loop's first-lane read would be exchanged
/// between the host waves inside a loop each lane leaves on its own. The loop is the same
/// console code either way: a lane in EXEC is served on the pass that reads its own value,
/// and a lane outside EXEC (which the per-lane form does not bring there) has every
/// instruction of the loop masked off and leaves after one pass.
fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
    first: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    widen_with(c, native, p, per_lane_resources, Vec::new(), first)
}

/// [`widen`], with the branches of `initial_wide` wide from the first round on. `first`: the
/// caller's structure, IO and resources of `p` (`structure(p)`, no branch wide), taken for the
/// first round when it has none wide rather than made again.
fn widen_with(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
    initial_wide: Vec<usize>,
    first: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        crate::native::StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => {}
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => {}
        _ => return Err(NOT),
    }
    let mut wide: std::collections::HashSet<usize> = initial_wide.into_iter().collect();
    let per_lane = if per_lane_resources {
        let st = structure::structure(p)?;
        Some(resource::track(p, &native.layout, native.stage, Some(&st))?)
    } else {
        None
    };
    // (a first round with no branch wide is `structure(p)`: the caller's, when it has it)
    let mut first = first.filter(|_| !per_lane_resources && wide.is_empty());
    loop {
        let (made_st, made_io, tracked);
        let (st, io, res) = match first.take() {
            Some(f) => f,
            None => {
                made_st = structure::structure_wide(p, &wide)?;
                made_io = io::raise(p, native)?;
                let res = match &per_lane {
                    Some(res) => res,
                    None => {
                        tracked = resource::track(p, &native.layout, native.stage, Some(&made_st))?;
                        &tracked
                    }
                };
                (&made_st, &made_io, res)
            }
        };
        lower::take_needs();
        let r = emit_program(c, native, p, st, io, res);
        let needs = lower::take_needs();
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK && !needs.is_empty())
            || matches!(&r, Ok((_, Some(64)))) && !needs.is_empty();
        if !stuck {
            // The console-wave form ([`lower::with_made`]) gives every thread the console
            // wave's scalars only if none written where some lanes run is read where the
            // others run too (a thread that skipped the writer would hold another value):
            // refused otherwise.
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(p, st);
                if escapes.is_none_or(|e| !e.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            #[cfg(test)]
            WIDENED.set(wide.len());
            return r;
        }
        let more: Vec<usize> = lower::branches_around_of(p, st, res, &needs)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            #[cfg(test)]
            WIDENED.set(wide.len());
            return r;
        }
        wide.extend(more);
    }
}

/// The bits of a corner's vertex index in a mesh primitive export. The hardware's export
/// gives each corner ten bits: a 9-bit index and above it the corner's edge flag (bits 9,
/// 19 and 29), which is no part of the index. `LARP_MESH_EDGE_FLAGS=1` reads it so;
/// without it all ten bits are taken as the index, and a primitive with an edge flag set
/// names a vertex past the declared count and is culled.
fn corner_index_mask() -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("LARP_MESH_EDGE_FLAGS").is_some_and(|v| v == "1")) {
        0x1FF
    } else {
        0x3FF
    }
}

/// A console wave64 compute program for a host of 32-lane waves, exact and without a group
/// barrier in its body: the program as the console runs it, each host thread running two
/// console lanes.
///
/// Every branch on a lane mask is taken by the whole wave ([`structure::structure_wide`]
/// with all of them), so the lanes of a wave stay together from the first instruction to the
/// last as on the console, EXEC is a guard on each vector instruction, and a scalar register
/// holds the wave's one value. Lowered as for a host of 64-lane waves, that is the console's
/// program lane for lane. [`lower::with_lane_pairs`] then gives each host thread lanes `n` and
/// `n + 32` of a console wave: a host wave of 32 holds all 64, and a ballot, a reduction, a
/// first-lane read is the console wave's without anything crossing between host waves.
///
/// For a thread group of whole console waves that uses no group memory (the console waves of
/// a group then share nothing; each is a host wave of the group's `threads / 2` host
/// threads).
fn lane_pairs(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<(HostShader, Option<u32>), ShaderError> {
    let per_lane = structure::structure(p)?;
    let wide: std::collections::HashSet<usize> =
        (0..p.blocks.len()).filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some()).collect();
    let st = structure::structure_wide(p, &wide)?;
    let io = io::raise(p, native)?;
    let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
    lower::take_needs();
    let r = lower::with_lane_pairs(|| emit_program(c, native, p, &st, &io, &res));
    lower::take_needs();
    r
}

/// Strips non-system vertex and primitive outputs for depth-only / shadow-only
/// mesh pipelines with no pixel shader, keeping only rasterizer-consumed system
/// values (`SV_Position`, `SV_ClipDistance`, `SV_CullDistance` on vertices;
/// `SV_RenderTargetArrayIndex`, `SV_ViewportArrayIndex` on primitives).
pub(crate) fn strip_mesh_non_system_outputs(
    outputs: &mut Vec<container::SigElement>,
    prims: &mut Vec<container::SigElement>,
) {
    outputs.retain(|e| matches!(e.kind, 3 | 6 | 7));
    prims.retain(|e| matches!(e.kind, 4 | 5));
}

/// The translated program, and the wave size it requires of the host.
fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    // Interpolation as the console container's PSV0 declares it, falling back
    // to DXC's defaults when no PSV0 is present; pixel inputs that are read
    // also get the mode their barycentrics say.
    let psv_modes = c
        .part(FourCC::PSV0)
        .and_then(|p| psv_interps(p.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|m| {
            let key = match e.row {
                Some(r) => (true, r, e.col, 0),
                None => (false, 0, 0, e.kind),
            };
            m.get(&key).copied().filter(|&mode| mode != 0)
        });
        e.interp = from_psv.unwrap_or(match (e.kind, e.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    if native.stage == HwStage::Ms && MESH_DEPTH_ONLY.get() {
        strip_mesh_non_system_outputs(&mut outputs, &mut prims);
    }
    for e in &mut prims {
        e.interp = 1;
    }
    if !pixel && out_rows::interp_rows() {
        out_rows::one_mode_per_row(&mut outputs);
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    let parts = lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let mut l = lower::with_idle_lds_reads(by_hash::idle_lds_reads(c), || lower::lower(&parts))?;
    f16native::attempt(&l.dxil, std::mem::take(&mut l.f16_sites));
    let wave_size = l.wave_size;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: l
            .samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| {
                let mut s = StaticSampler::from_words(w);
                if l.cmp_samplers >> n & 1 != 0 {
                    // Comparison replaces the reduction: a minimum (0x100)
                    // sampler must not become a maximum one (0x180).
                    s.filter = comparison_filter(s.filter, cmp_sampler_fix());
                }
                s
            })
            .collect(),
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        root_indexed_views: res.root_indexed_views.clone(),
        half_views: l.half_views,
        half_accesses: l.half_accesses,
        lds_meetings: l.lds_meetings,
        constant_reads: l.constant_reads,
        slot_views: l.slot_views,
    };
    Ok((shader, wave_size))
}

/// Per-element interpolation modes from a console container's `PSV0` part,
/// keyed by `(allocated, row, col, unallocated_kind)`.
fn psv_interps(
    d: &[u8],
    inputs: bool,
) -> Option<std::collections::HashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let info_sz = u32_at(d, 0).ok()? as usize;
    if info_sz < 36 || 4 + info_sz > d.len() {
        return None;
    }
    let in_el = usize::from(*d.get(4 + 28)?);
    let out_el = usize::from(*d.get(4 + 29)?);
    let mut pos = 4 + info_sz;
    let res_cnt = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if res_cnt > 0 {
        let res_sz = u32_at(d, pos).ok()? as usize;
        pos = pos.checked_add(4)?.checked_add(res_cnt.checked_mul(res_sz)?)?;
    }
    let str_len = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(str_len)?;
    let idx_cnt = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(idx_cnt.checked_mul(4)?)?;
    if pos >= d.len() {
        return Some(std::collections::HashMap::new());
    }
    let el_sz = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if el_sz < 14 {
        return None;
    }
    let (start, count) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let end = start.checked_add(count)?;
    if pos.checked_add(end.checked_mul(el_sz)?)? > d.len() {
        return None;
    }
    let mut out = std::collections::HashMap::with_capacity(count);
    for k in start..end {
        let e = &d[pos + k * el_sz..pos + (k + 1) * el_sz];
        let alloc = e[10] >> 6 & 1 != 0;
        let key = if alloc {
            (true, u32::from(e[9]), (e[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, e[11])
        };
        out.insert(key, e[13]);
    }
    Some(out)
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod no_live_quads_tests {
    use super::{NoLiveQuads, parse_no_live_quads, read_no_live_quads};

    const A: u64 = 0xc10e_7d95_d826_6d2a;
    const B: u64 = 0x43fc_2af1_f709_20f1;

    #[test]
    fn unset_takes_every_program_on_an_amd_host_and_none_on_another() {
        // Includes all 5 pixel shaders reported for AMD `0x887A0006` world-entry hangs
        // (`vodka-rdna` v1.3.3 `AMD_UNSAFE_KILLS_GO_ON`).
        const AMD_UNSAFE: [u64; 5] = [
            0x35df_f737_5942_8365,
            0x43fc_2af1_f709_20f1,
            0x59b1_ba49_4f18_c894,
            0xb375_6505_5f2f_7d3b,
            0xc10e_7d95_d826_6d2a,
        ];
        for unset in [None, Some(""), Some("  ")] {
            let asked = parse_no_live_quads(unset);
            assert_eq!(asked, NoLiveQuads::ByHost);
            assert!(asked.takes(true, A));
            assert!(!asked.takes(false, A));
            for &h in &AMD_UNSAFE {
                assert!(asked.takes(true, h), "{h:016x} must exit at kill on AMD");
                assert!(!asked.takes(false, h), "{h:016x} stays live-quads on non-AMD");
            }
        }
    }

    #[test]
    fn off_takes_none_and_all_takes_every_program_whatever_the_host() {
        for off in ["0", "off", "none", " OFF ", "false", "No"] {
            let asked = parse_no_live_quads(Some(off));
            assert_eq!(asked, NoLiveQuads::None, "{off:?}");
            assert!(!asked.takes(true, A) && !asked.takes(false, A));
        }
        for all in ["1", "on", "all", "All", "true", " YES "] {
            let asked = parse_no_live_quads(Some(all));
            assert_eq!(asked, NoLiveQuads::All, "{all:?}");
            assert!(asked.takes(true, A) && asked.takes(false, A));
        }
    }

    #[test]
    fn a_list_takes_the_programs_it_names_only_on_any_host() {
        let asked = parse_no_live_quads(Some(" C10E7D95D8266D2A , 43fc2af1f70920f1,c10e7d95d8266d2a,"));
        assert_eq!(asked, NoLiveQuads::Named(vec![B, A]));
        for amd in [false, true] {
            assert!(asked.takes(amd, A) && asked.takes(amd, B));
            assert!(!asked.takes(amd, A + 1));
        }
    }

    #[test]
    fn a_value_that_is_no_list_of_hashes_is_as_unset() {
        for bad in ["maybe", "c10e7d95", "c10e7d95d8266d2a,xyz", "c10e7d95d8266d2a;43fc2af1f70920f1", ",", "0,c10e7d95d8266d2a"] {
            assert_eq!(parse_no_live_quads(Some(bad)), NoLiveQuads::ByHost, "{bad:?}");
        }
    }

    #[test]
    fn hashes_may_be_written_with_0x() {
        let asked = parse_no_live_quads(Some("0xc10e7d95d8266d2a, 0X43FC2AF1F70920F1"));
        assert_eq!(asked, NoLiveQuads::Named(vec![B, A]));
        assert_eq!(parse_no_live_quads(Some("0XC10E7D95D8266D2A")), NoLiveQuads::Named(vec![A]));
        // Still 16 digits after the prefix.
        assert_eq!(parse_no_live_quads(Some("0xc10e7d95")), NoLiveQuads::ByHost);
        assert_eq!(parse_no_live_quads(Some("0x0c10e7d95d8266d2a")), NoLiveQuads::ByHost);
    }

    #[test]
    fn all_in_a_list_takes_every_program() {
        for all in ["all,c10e7d95d8266d2a", "c10e7d95d8266d2a, ALL", "yes,0x43fc2af1f70920f1", "all,xyz"] {
            let asked = parse_no_live_quads(Some(all));
            assert_eq!(asked, NoLiveQuads::All, "{all:?}");
            assert!(asked.takes(false, A) && asked.takes(true, B));
        }
    }

    #[test]
    fn the_entries_not_read_are_named_as_written() {
        let read = |value: &str| read_no_live_quads(Some(value)).1;
        assert_eq!(read("c10e7d95d8266d2a, XYZ ,c10e7d95"), ["XYZ", "c10e7d95"]);
        assert_eq!(read("all,Junk"), ["Junk"]);
        assert_eq!(read("0,c10e7d95d8266d2a"), ["0"]);
        // A word, a list of hashes or nothing leaves nothing unread.
        for read_all in ["", "0", "true", "all,c10e7d95d8266d2a", "0xc10e7d95d8266d2a,", ","] {
            assert!(read(read_all).is_empty(), "{read_all:?}");
        }
        assert!(read_no_live_quads(None).1.is_empty());
    }

    /// The cache's key holds the switch only where it takes a program, and one spelling of
    /// each choice: a host or run it changes nothing for keeps the translations it has, and
    /// one it changes something for is never served the other form's.
    #[test]
    fn the_cache_key_differs_exactly_where_the_translations_do() {
        let key = |value: Option<&str>, amd: bool| parse_no_live_quads(value).key(amd);
        // As before the switch: another vendor's host with it unset or off, an AMD host with it off.
        assert_eq!(key(None, false), None);
        assert_eq!(key(Some("0"), false), None);
        assert_eq!(key(Some("0"), true), None);
        // An AMD host's default is `all`, and is keyed as `all` asked for is.
        assert_eq!(key(None, true).as_deref(), Some("all"));
        assert_eq!(key(Some("ALL"), false), key(None, true));
        assert_eq!(key(Some("1"), true), key(None, true));
        assert_eq!(key(Some("yes"), false), key(None, true));
        assert_eq!(key(Some("all,c10e7d95d8266d2a"), false), key(None, true));
        // A list is keyed by its programs, however it is written.
        let list = key(Some("c10e7d95d8266d2a,43fc2af1f70920f1"), true);
        assert_eq!(list.as_deref(), Some("43fc2af1f70920f1,c10e7d95d8266d2a"));
        assert_eq!(key(Some(" 43FC2AF1F70920F1 ,c10e7d95d8266d2a, 43fc2af1f70920f1"), false), list);
        assert_eq!(key(Some("0x43fc2af1f70920f1,0XC10E7D95D8266D2A"), false), list);
        assert_ne!(list, key(Some("all"), true));
        assert_ne!(key(Some("c10e7d95d8266d2a"), true), list);
        // What is keyed takes programs, and what is not keyed takes none.
        for value in [None, Some("0"), Some("all"), Some("c10e7d95d8266d2a"), Some("junk")] {
            for amd in [false, true] {
                let asked = parse_no_live_quads(value);
                let takes_some = asked.takes(amd, A) || asked.takes(amd, B);
                assert_eq!(asked.key(amd).is_some(), takes_some, "{value:?} amd={amd}");
            }
        }
    }

    /// RX 6000 cards (RDNA 2) by their device ids, excluding RX 7600M XT (`0x73F0`, Navi 33)
    /// and cards outside the discrete Navi 21/22/23/24 ranges.
    #[test]
    fn rdna2_cards_are_told_by_device_id() {
        for rdna2 in [0x73A5, 0x73BF, 0x73AB, 0x73DF, 0x73FF, 0x73EF, 0x743F, 0x7422, 0x73A0, 0x7420] {
            assert!(super::rdna2_device(rdna2), "{rdna2:#06x}");
        }
        // RX 5700 XT (RDNA 1), 7900 XTX, 7800 XT, 7600, 7600M XT (RDNA 3), 9070 XT (RDNA 4),
        // Raphael's graphics; the ids just outside the ranges.
        for other in [0x731F, 0x744C, 0x747E, 0x7480, 0x73F0, 0x7550, 0x164E, 0x739F, 0x7400, 0x741F, 0x7440] {
            assert!(!super::rdna2_device(other), "{other:#06x}");
        }
    }

    /// RX 9000 cards by their device ids, and the cards beside them that are not.
    #[test]
    fn rdna4_cards_are_told_by_device_id() {
        for rdna4 in [0x7550, 0x7551, 0x7590, 0x755F, 0x759F] {
            assert!(super::rdna4_device(rdna4), "{rdna4:#06x}");
        }
        for other in [0x73BF, 0x73FF, 0x744C, 0x7480, 0x164E, 0x754F, 0x7560, 0x758F, 0x75A0] {
            assert!(!super::rdna4_device(other), "{other:#06x}");
        }
    }

    /// Safe AMD FP (`0x19`) is active by default on AMD RDNA 2/3, off on RDNA 4 (keeping
    /// full `0x1f` fast math for max RX 9000 FPS and zero `Gather_Classified_0` hang), and
    /// `LARP_AMD_FAST_FP` overrides either way; non-AMD GPUs never take it.
    #[test]
    fn strict_fp_is_off_by_default_on_rdna4_only() {
        use super::{read_amd_fast_fp, strict_fp_for};
        assert!(strict_fp_for(true, false, None));
        assert!(!strict_fp_for(true, true, None));
        assert!(!strict_fp_for(true, false, Some(true)));
        assert!(strict_fp_for(true, true, Some(false)));
        assert!(!strict_fp_for(false, false, Some(false)));
        assert!(!strict_fp_for(false, true, None));
        assert_eq!(read_amd_fast_fp(Some(" 1 ")), Some(true));
        assert_eq!(read_amd_fast_fp(Some("0")), Some(false));
        assert_eq!(read_amd_fast_fp(Some("yes")), None);
        assert_eq!(read_amd_fast_fp(None), None);
    }

    /// Safe NVIDIA FP (`0x18` = `nsz | arcp`) is active by default on non-AMD hosts,
    /// registered in `crate::SWITCHES`, overrideable via `LARP_NVIDIA_STRICT_FP=0`/`1`,
    /// and always false on AMD (which is governed by `amd_strict_fp`).
    #[test]
    fn nvidia_strict_fp_defaults_on_non_amd_and_is_in_switches() {
        use super::{nvidia_strict_fp_for, read_nvidia_strict_fp};
        assert!(crate::SWITCHES.contains(&"LARP_NVIDIA_STRICT_FP"));
        assert!(crate::SWITCHES.contains(&"LARP_UAV_FENCES"));
        assert!(nvidia_strict_fp_for(false, None));
        assert!(nvidia_strict_fp_for(false, Some(true)));
        assert!(!nvidia_strict_fp_for(false, Some(false)));
        assert!(!nvidia_strict_fp_for(true, None));
        assert!(!nvidia_strict_fp_for(true, Some(true)));
        assert!(!nvidia_strict_fp_for(true, Some(false)));
        assert_eq!(read_nvidia_strict_fp(Some(" 1 ")), Some(true));
        assert_eq!(read_nvidia_strict_fp(Some("on")), Some(true));
        assert_eq!(read_nvidia_strict_fp(Some("0")), Some(false));
        assert_eq!(read_nvidia_strict_fp(Some("OFF")), Some(false));
        assert_eq!(read_nvidia_strict_fp(Some("false")), Some(false));
        assert_eq!(read_nvidia_strict_fp(Some("maybe")), None);
        assert_eq!(read_nvidia_strict_fp(None), None);
    }

    #[test]
    fn w32_barrier_opt_unlocks_wave32_and_explicit_amd_wave32_while_keeping_wave64_off() {
        use super::{TEST_W32_BARRIER_OPT, lower, w32_barrier_opt, w32_barrier_opt_for, w32_requested};
        assert!(w32_requested(None));
        assert!(w32_requested(Some("".as_ref())));
        assert!(w32_requested(Some("1".as_ref())));
        assert!(w32_requested(Some("on".as_ref())));
        assert!(w32_requested(Some("TRUE".as_ref())));
        assert!(w32_requested(Some(" yes ".as_ref())));
        assert!(!w32_requested(Some("0".as_ref())));
        assert!(!w32_requested(Some("off".as_ref())));
        assert!(!w32_requested(Some("FALSE".as_ref())));
        assert!(!w32_requested(Some(" no ".as_ref())));

        struct Reset(Option<bool>, Option<bool>, Option<bool>, Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_W32_BARRIER_OPT.set(self.0);
                lower::TEST_HOST_WAVE32.set(self.1);
                lower::TEST_HOST_NVIDIA.set(self.2);
                lower::TEST_HOST_AMD.set(self.3);
            }
        }
        let _guard = Reset(
            TEST_W32_BARRIER_OPT.get(),
            lower::TEST_HOST_WAVE32.get(),
            lower::TEST_HOST_NVIDIA.get(),
            lower::TEST_HOST_AMD.get(),
        );

        // NVIDIA Wave32 honors true/false for untagged and WaveSize(32).
        lower::TEST_HOST_NVIDIA.set(Some(true));
        lower::TEST_HOST_AMD.set(Some(false));
        lower::TEST_HOST_WAVE32.set(Some(true));
        TEST_W32_BARRIER_OPT.set(Some(true));
        assert!(w32_barrier_opt());
        assert!(w32_barrier_opt_for(None));
        assert!(w32_barrier_opt_for(Some(32)));
        assert!(!w32_barrier_opt_for(Some(64)));
        TEST_W32_BARRIER_OPT.set(Some(false));
        assert!(!w32_barrier_opt());
        assert!(!w32_barrier_opt_for(None));
        assert!(!w32_barrier_opt_for(Some(32)));

        // AMD hosts (including RDNA 4 explicit WaveSize(32)) stay strictly OFF so
        // `amdxc64` DXIL remains bit-exact untouched and free of 0x887A0006 hangs.
        lower::TEST_HOST_NVIDIA.set(Some(false));
        lower::TEST_HOST_AMD.set(Some(true));
        lower::TEST_HOST_WAVE32.set(Some(false));
        TEST_W32_BARRIER_OPT.set(Some(true));
        assert!(!w32_barrier_opt());
        assert!(!w32_barrier_opt_for(Some(32)));
        assert!(!w32_barrier_opt_for(None));
        assert!(!w32_barrier_opt_for(Some(64)));
        lower::TEST_HOST_WAVE32.set(Some(true));
        assert!(!w32_barrier_opt());
        assert!(!w32_barrier_opt_for(Some(32)));
        assert!(!w32_barrier_opt_for(None));

        // Non-NVIDIA Wave32 hosts (Intel Arc / WARP) stay strictly OFF.
        lower::TEST_HOST_NVIDIA.set(Some(false));
        lower::TEST_HOST_AMD.set(Some(false));
        lower::TEST_HOST_WAVE32.set(Some(true));
        TEST_W32_BARRIER_OPT.set(Some(true));
        assert!(!w32_barrier_opt());
        assert!(!w32_barrier_opt_for(None));
        assert!(!w32_barrier_opt_for(Some(32)));
        assert!(!w32_barrier_opt_for(Some(64)));

        // Forced Wave32 retry path must stay OFF on every vendor.
        lower::TEST_HOST_NVIDIA.set(Some(true));
        lower::TEST_HOST_AMD.set(Some(false));
        lower::TEST_HOST_WAVE32.set(None);
        TEST_W32_BARRIER_OPT.set(Some(true));
        lower::with_forced_wave32(|| {
            assert!(super::host_uses_wave32());
            assert!(!w32_barrier_opt());
            assert!(!w32_barrier_opt_for(Some(32)));
            assert!(!w32_barrier_opt_for(None));
        });
    }

    #[test]
    fn mesh_depth_only_keeps_system_rasterizer_outputs_only() {
        let sig = |kind: u8, name: &str| super::container::SigElement {
            name: name.to_owned(),
            index: 0,
            kind,
            comp: 9,
            cols: 4,
            col: 0,
            row: None,
            interp: 0,
            usage: 0,
            half: false,
        };
        let mut outputs = vec![
            sig(0, "TEXCOORD"),
            sig(3, "SV_Position"),
            sig(6, "SV_ClipDistance"),
            sig(7, "SV_CullDistance"),
        ];
        let mut prims = vec![
            sig(0, "TEXCOORD"),
            sig(4, "SV_RenderTargetArrayIndex"),
            sig(5, "SV_ViewportArrayIndex"),
        ];
        super::strip_mesh_non_system_outputs(&mut outputs, &mut prims);
        let out_kinds: Vec<u8> = outputs.into_iter().map(|e| e.kind).collect();
        let prim_kinds: Vec<u8> = prims.into_iter().map(|e| e.kind).collect();
        assert_eq!(out_kinds, vec![3, 6, 7]);
        assert_eq!(prim_kinds, vec![4, 5]);
    }

    /// Builds a minimal synthetic console mesh DXBC container with:
    /// - `OSG1`: row 0 `SV_Position` (f32x4), row 1 `TEXCOORD0` (f32x4),
    ///   row 2 `SV_ClipDistance0` (f32x1, placed past the stripped `TEXCOORD` row).
    /// - `PSG1`: row 0 `TEXCOORD1` (f32x4).
    /// - GFX10 Wave32 code exporting `pos0`, `param0` (vertex `TEXCOORD0`),
    ///   `pos1` (`SV_ClipDistance0`), `param1` (primitive `TEXCOORD1`), and `prim`.
    fn synthetic_mesh_container() -> Vec<u8> {
        fn write_u16(bytes: &mut [u8], at: usize, value: u16) {
            bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        fn write_u32(bytes: &mut [u8], at: usize, value: u32) {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn write_u64(bytes: &mut [u8], at: usize, value: u64) {
            bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        let exp = |target: u32, en: u32, done: bool, regs: [u8; 4]| -> [u32; 2] {
            let w0 = 0xF800_0000 | (u32::from(done) << 11) | (target << 4) | (en & 0xF);
            let w1 = u32::from(regs[0])
                | (u32::from(regs[1]) << 8)
                | (u32::from(regs[2]) << 16)
                | (u32::from(regs[3]) << 24);
            [w0, w1]
        };

        let mut code: Vec<u32> = vec![
            0xBEFC_03FF, // s_mov_b32 m0, 0x0000_1003 (3 verts | 1 prim << 12)
            0x0000_1003,
            0xBF90_0009, // s_sendmsg sendmsg(MSG_GS_ALLOC_REQ)
            0x7E00_02F2, // v_mov_b32 v0, 1.0
            0x7E02_02F4, // v_mov_b32 v1, 2.0
            0x7E04_02F0, // v_mov_b32 v2, 0.5
            0x7E06_02FF, // v_mov_b32 v3, 0x0020_0400 (triangle indices 0, 1, 2)
            0x0020_0400,
        ];
        code.extend(exp(12, 0xF, false, [0, 1, 2, 0])); // exp pos0 (SV_Position)
        code.extend(exp(32, 0xF, false, [1, 2, 0, 1])); // exp param0 (vertex TEXCOORD0, row 1)
        code.extend(exp(13, 0x1, false, [2, 0, 0, 0])); // exp pos1 (SV_ClipDistance0, row 2)
        code.extend(exp(33, 0xF, false, [0, 1, 2, 0])); // exp param1 (primitive TEXCOORD1, PSG1 row 0)
        code.extend(exp(20, 0x1, true, [3, 0, 0, 0])); // exp prim done (emitIndices)
        code.push(0xBF81_0000); // s_endpgm

        const MESH_RECORD: usize = 0x68;
        const STAGE_DATA: usize = MESH_RECORD + 0x54;
        const CODE: usize = STAGE_DATA + 0x45C;
        let mut payload = vec![0u8; CODE];
        write_u64(&mut payload, 0, 6);
        for slot in [0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x60] {
            write_u64(&mut payload, slot, 0xDEAD_BEEF_DEAD_BEEF);
        }
        write_u64(&mut payload, 0x48, MESH_RECORD as u64);
        write_u64(&mut payload, MESH_RECORD, CODE as u64);
        write_u64(&mut payload, MESH_RECORD + 8, (code.len() * 4) as u64);
        write_u32(&mut payload, MESH_RECORD + 0x14, 1 << 5); // Wave32
        write_u32(&mut payload, MESH_RECORD + 0x4C, 0); // lds_bytes
        write_u32(&mut payload, MESH_RECORD + 0x50, 8); // vgprs
        // Two VS/MS output entries (6 bytes each) at STAGE_DATA + 0xC8, count at +0x188:
        // [usage(6=Generic), row, param(bit7=prim), row, slot, flags]
        payload[STAGE_DATA + 0xC8..STAGE_DATA + 0xCE].copy_from_slice(&[6, 1, 0, 1, 0, 0]);
        payload[STAGE_DATA + 0xCE..STAGE_DATA + 0xD4].copy_from_slice(&[6, 0, 0x81, 0, 0, 0]);
        write_u32(&mut payload, STAGE_DATA + 0x188, 2);
        write_u32(&mut payload, STAGE_DATA + 0x194, 1); // PA_CL_VS_OUT_CNTL: clip distance 0
        // MS_INFO at STAGE_DATA + 0x448: threads=32, max_vertices=3, max_primitives=1, topology=2 (triangles)
        write_u16(&mut payload, STAGE_DATA + 0x448, 32);
        write_u16(&mut payload, STAGE_DATA + 0x44A, 3);
        write_u16(&mut payload, STAGE_DATA + 0x44C, 1);
        payload[STAGE_DATA + 0x44F] = 2;
        payload.extend(code.iter().flat_map(|w| w.to_le_bytes()));

        let mut fssm = b"FSSM".to_vec();
        fssm.extend(0x101u32.to_le_bytes());
        fssm.extend((payload.len() as u64).to_le_bytes());
        fssm.extend(payload);
        let mut compressed = vec![0u8; zlib_rs::compress_bound(fssm.len())];
        let (packed, status) = zlib_rs::compress_slice(&mut compressed, &fssm, Default::default());
        assert_eq!(status, zlib_rs::ReturnCode::Ok);

        // DXIL part: 24-byte program header + 24-byte XDAT index + XBCH native blob.
        let mut dxil_part = vec![0u8; 48];
        write_u32(&mut dxil_part, 0, 0xD0066); // Mesh SM 6.6
        dxil_part[8..12].copy_from_slice(b"DXIL");
        write_u32(&mut dxil_part, 12, 0x106);
        dxil_part[24..28].copy_from_slice(b"XDAT");
        write_u32(&mut dxil_part, 28, 1);
        write_u32(&mut dxil_part, 32, 0x24);
        write_u32(&mut dxil_part, 36, 0x0d); // Native program blob
        write_u32(&mut dxil_part, 40, 48);
        write_u32(&mut dxil_part, 44, (24 + packed.len()) as u32);
        dxil_part.extend(b"XBCH");
        dxil_part.extend(3u32.to_le_bytes());
        dxil_part.extend((packed.len() as u64).to_le_bytes());
        dxil_part.extend((fssm.len() as u64).to_le_bytes());
        dxil_part.extend_from_slice(packed);
        dxil_part.resize(dxil_part.len().next_multiple_of(4), 0);
        let dwords = (dxil_part.len() / 4) as u32;
        write_u32(&mut dxil_part, 4, dwords);

        let sig = |name: &str, index: u32, kind: u8, row: u32, cols: u8| {
            super::container::SigElement {
                name: name.to_owned(),
                index,
                kind,
                comp: 9,
                interp: 0,
                row: Some(row),
                col: 0,
                cols,
                usage: (1u8 << cols) - 1,
                half: false,
            }
        };
        let osg1 = super::container::signature(
            &[
                sig("SV_Position", 0, 3, 0, 4),
                sig("TEXCOORD", 0, 0, 1, 4),
                sig("SV_ClipDistance", 0, 6, 2, 1),
            ],
            false,
        );
        let psg1 = super::container::signature(&[sig("TEXCOORD", 1, 0, 0, 4)], false);
        super::container::build(&[(b"DXIL", &dxil_part), (b"OSG1", &osg1), (b"PSG1", &psg1)])
    }

    #[test]
    fn mesh_depth_only_end_to_end_strips_non_system_outputs_and_validates() {
        let input = synthetic_mesh_container();
        let (normal_res, normal_ops) = super::shader::recording(|| super::translate(&input));
        let mut normal = normal_res.expect("normal mesh translation should succeed");
        let (depth_res, depth_ops) =
            super::shader::recording(|| super::translate_mesh_depth_only(&input));
        let mut depth = depth_res.expect("depth-only mesh translation should succeed");
        let variant = super::translate_variant(&input, super::TranslateVariant::MeshDepthOnly)
            .expect("translate_variant(MeshDepthOnly) should succeed");
        assert_eq!(depth.dxil, variant.dxil);

        let count_op = |ops: &[String], needle: &str| {
            ops.iter().filter(|op| op.as_str() == needle).count()
        };
        // Normal (color pass invariance): SV_Position (4) + TEXCOORD0 (4) + SV_ClipDistance0 (1) = 9,
        // primitive TEXCOORD1 = 4, emitIndices >= 1.
        assert_eq!(
            count_op(&normal_ops, "storeVertexOutput.f32"),
            9,
            "normal mesh should emit all 9 vertex output scalars: {normal_ops:?}"
        );
        assert_eq!(
            count_op(&normal_ops, "storePrimitiveOutput.f32"),
            4,
            "normal mesh should emit all 4 primitive output scalars: {normal_ops:?}"
        );
        assert!(
            count_op(&normal_ops, "emitIndices") >= 1,
            "normal mesh should emit indices: {normal_ops:?}"
        );

        // MeshDepthOnly: stripped TEXCOORD vertex (4) & primitive (4) calls are eliminated,
        // while SV_Position (4) + SV_ClipDistance0 (1) = 5 and emitIndices remain intact.
        assert_eq!(
            count_op(&depth_ops, "storeVertexOutput.f32"),
            5,
            "depth-only mesh must keep only SV_Position(4) + SV_ClipDistance(1): {depth_ops:?}"
        );
        assert_eq!(
            count_op(&depth_ops, "storePrimitiveOutput.f32"),
            0,
            "depth-only mesh must eliminate non-system storePrimitiveOutput: {depth_ops:?}"
        );
        assert!(
            count_op(&depth_ops, "emitIndices") >= 1,
            "depth-only mesh must keep emitIndices: {depth_ops:?}"
        );

        // Verify emitted signature parts for both normal and depth-only containers.
        let sig_kinds = |dxil: &[u8], fourcc: crate::FourCC| -> Vec<u8> {
            let parsed = crate::Container::parse(dxil).expect("emitted DXBC container");
            parsed
                .part(fourcc)
                .map(|p| {
                    super::signature(p.data)
                        .expect("valid signature part")
                        .into_iter()
                        .map(|e| e.kind)
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(sig_kinds(&normal.dxil, crate::FourCC::OSG1), vec![3, 0, 6]);
        assert_eq!(sig_kinds(&normal.dxil, crate::FourCC::PSG1), vec![0]);
        assert_eq!(sig_kinds(&depth.dxil, crate::FourCC::OSG1), vec![3, 6]);
        assert!(sig_kinds(&depth.dxil, crate::FourCC::PSG1).is_empty());

        // Validate BOTH outputs with dxil.dll when available.
        if let Ok(mut v) = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut normal.dxil)
                .expect("normal mesh DXIL must pass dxil.dll validation");
            v.validate(&mut depth.dxil)
                .expect("depth-only mesh DXIL must pass dxil.dll validation");
        }
    }

    #[test]
    fn wave2a_uniform_loads_decision_table() {
        use std::ffi::OsStr;

        for on in ["1", "on", "ON", "true", "True", "yes", "  1  "] {
            assert_eq!(
                super::parse_uniform_loads_override(Some(OsStr::new(on))),
                Some(true),
                "expected Some(true) for {on:?}"
            );
        }
        for off in ["0", "off", "OFF", "false", "False", "no", " 0 "] {
            assert_eq!(
                super::parse_uniform_loads_override(Some(OsStr::new(off))),
                Some(false),
                "expected Some(false) for {off:?}"
            );
        }
        for unset in [None, Some(OsStr::new("")), Some(OsStr::new("auto")), Some(OsStr::new("2"))] {
            assert_eq!(
                super::parse_uniform_loads_override(unset),
                None,
                "expected None for {unset:?}"
            );
        }
        // Thread-local test override takes precedence.
        let prev = super::TEST_UNIFORM_LOADS.replace(Some(true));
        assert!(super::uniform_loads_enabled());
        super::TEST_UNIFORM_LOADS.set(Some(false));
        assert!(!super::uniform_loads_enabled());
        super::TEST_UNIFORM_LOADS.set(prev);
    }

    #[test]
    fn mesh_early_outputs_moves_channels_and_falls_back_cleanly() {
        let input = synthetic_mesh_container();
        let (early_res, early_ops) = super::shader::recording(|| super::translate(&input));
        let mut early = early_res.expect("mesh translation with early outputs should succeed");
        let early_tally = super::take_mesh_early_tally();
        assert!(
            early_tally.is_some_and(|[moved, exported]| moved > 0 && exported >= moved),
            "expected early outputs to move at least one channel, got {early_tally:?}"
        );

        let (off_res, off_ops) =
            super::shader::recording(|| super::without_mesh_early_outputs(|| super::translate(&input)));
        let mut off = off_res.expect("mesh translation without early outputs should succeed");
        assert!(super::take_mesh_early_tally().is_none());

        let count_op = |ops: &[String], needle: &str| {
            ops.iter().filter(|op| op.as_str() == needle).count()
        };
        assert_eq!(count_op(&early_ops, "storeVertexOutput.f32"), 9);
        assert_eq!(count_op(&early_ops, "storePrimitiveOutput.f32"), 4);
        assert_eq!(count_op(&off_ops, "storeVertexOutput.f32"), 9);
        assert_eq!(count_op(&off_ops, "storePrimitiveOutput.f32"), 4);

        // Forced early-output error must trigger Fallback and still produce valid DXIL.
        struct ResetForce(bool);
        impl Drop for ResetForce {
            fn drop(&mut self) {
                super::lower::TEST_FORCE_EARLY_FAIL.set(self.0);
            }
        }
        let _reset = ResetForce(super::lower::TEST_FORCE_EARLY_FAIL.replace(true));
        let mut fallback = super::translate(&input)
            .expect("mesh translation must fall back cleanly when early outputs fail");
        let fb_tally = super::take_mesh_early_tally();
        assert!(
            fb_tally.is_some_and(|[moved, exported]| moved == 0 && exported > 0),
            "fallback tally should report 0 moved, got {fb_tally:?}"
        );
        assert_eq!(fallback.dxil, off.dxil, "fallback DXIL should match early-outputs-off DXIL");

        if let Ok(mut v) = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut early.dxil)
                .expect("early-outputs mesh DXIL must pass dxil.dll validation");
            v.validate(&mut off.dxil)
                .expect("late-outputs mesh DXIL must pass dxil.dll validation");
            v.validate(&mut fallback.dxil)
                .expect("fallback mesh DXIL must pass dxil.dll validation");
        }
    }

    #[test]
    fn mesh_output_prune_end_to_end_strips_unread_and_validates() {
        let input = synthetic_mesh_container();
        let mut normal = super::translate(&input).expect("normal mesh translation should succeed");
        let prune = std::sync::Arc::new(super::OutputPrune::of([
            ("TEXCOORD".to_owned(), 0),
            ("TEXCOORD".to_owned(), 1),
        ]));
        let mut pruned = super::with_pruned_outputs(prune, || super::translate(&input))
            .expect("pruned mesh translation should succeed");

        let sig_kinds = |dxil: &[u8], fourcc: crate::FourCC| -> Vec<u8> {
            let parsed = crate::Container::parse(dxil).expect("emitted DXBC container");
            parsed
                .part(fourcc)
                .map(|p| {
                    super::signature(p.data)
                        .expect("valid signature part")
                        .into_iter()
                        .map(|e| e.kind)
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(sig_kinds(&normal.dxil, crate::FourCC::OSG1), vec![3, 0, 6]);
        assert_eq!(sig_kinds(&normal.dxil, crate::FourCC::PSG1), vec![0]);
        assert_eq!(sig_kinds(&pruned.dxil, crate::FourCC::OSG1), vec![3, 6]);
        assert!(sig_kinds(&pruned.dxil, crate::FourCC::PSG1).is_empty());

        let before = super::mesh_output_size(&normal.dxil).expect("normal mesh size");
        let after = super::mesh_output_size(&pruned.dxil).expect("pruned mesh size");
        assert!(
            after < before,
            "pruned mesh output size ({after}) must be smaller than unpruned ({before})"
        );

        // `dxil.dll` strictly verifies that pruned storeVertexOutput/storePrimitiveOutput
        // calls were removed and remaining signature IDs (SV_ClipDistance: 2 -> 1) match.
        if let Ok(mut v) = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut normal.dxil)
                .expect("normal mesh DXIL must validate");
            v.validate(&mut pruned.dxil)
                .expect("pruned mesh DXIL must validate");
        }
    }

    #[test]
    fn fp16_export_clamp_preserved_through_fast_fp_opt() {
        let mut s = super::shader::Shader::new(true);
        let b = s.entry;
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let zero8 = s.m.i8(0);
        let undef = s.m.undef(s.t.i32);
        let x = s.op(
            b,
            "loadInput.f32",
            super::bitcode::Attr::ReadNone,
            s.t.f32,
            4,
            &[zero, zero, zero8, undef],
        );

        // Marked FP16 export round-trip must survive fast_fp optimisation.
        let h_keep = s.op(
            b,
            "legacyF32ToF16",
            super::bitcode::Attr::ReadNone,
            s.t.i32,
            130,
            &[x],
        );
        let f_keep = s.op(
            b,
            "legacyF16ToF32",
            super::bitcode::Attr::ReadNone,
            s.t.f32,
            131,
            &[h_keep],
        );
        s.m.mark_preserve_half_export(f_keep);

        // Unmarked round-trip folds back to `x` under fast_fp.
        let h_fold = s.op(
            b,
            "legacyF32ToF16",
            super::bitcode::Attr::ReadNone,
            s.t.i32,
            130,
            &[x],
        );
        let f_fold = s.op(
            b,
            "legacyF16ToF32",
            super::bitcode::Attr::ReadNone,
            s.t.f32,
            131,
            &[h_fold],
        );

        s.op(
            b,
            "storeOutput.f32",
            super::bitcode::Attr::NoUnwind,
            s.t.void,
            5,
            &[zero, zero, zero8, f_keep],
        );
        s.op(
            b,
            "storeOutput.f32",
            super::bitcode::Attr::NoUnwind,
            s.t.void,
            5,
            &[one, zero, zero8, f_fold],
        );
        s.m.terminate(b, super::bitcode::Term::Ret);
        s.m.set_fast_fp(true);
        s.m.optimise(super::bitcode::opt::MODULE | super::bitcode::opt::FLOW);

        assert_eq!(
            s.m.call_count("dx.op.legacyF32ToF16"),
            1,
            "marked FP16 export clamp must survive fast_fp while unmarked folds"
        );
        assert_eq!(
            s.m.call_count("dx.op.legacyF16ToF32"),
            1,
            "marked FP16 export clamp must survive fast_fp while unmarked folds"
        );
    }

    #[test]
    fn wave_unpinned_strips_wavesize_and_pinned_wave_reads_it() {
        let build = || {
            let mut s = super::shader::Shader::new(false);
            s.threads = Some([64, 1, 1]);
            s.wave_size = Some(64);
            let b = s.entry;
            s.m.terminate(b, super::bitcode::Term::Ret);
            s.finish()
        };
        let pinned = build();
        assert_eq!(super::pinned_wave(&pinned), Some(64));

        let unpinned = super::with_wave_unpinned(build);
        assert_eq!(super::pinned_wave(&unpinned), None);
    }

    #[test]
    fn interp_rows_harmonizes_unread_inputs_without_touching_read() {
        let mut s = super::shader::Shader::new(true);
        s.inputs = vec![
            super::container::SigElement {
                name: "TEXCOORD".to_owned(),
                index: 0,
                kind: 0,
                comp: 9,
                interp: 2, // linear
                row: Some(0),
                col: 0,
                cols: 2,
                usage: 0x3, // read
                half: false,
            },
            super::container::SigElement {
                name: "TEXCOORD".to_owned(),
                index: 1,
                kind: 0,
                comp: 9,
                interp: 4, // linear noperspective (unread)
                row: Some(0),
                col: 2,
                cols: 2,
                usage: 0, // unread
                half: false,
            },
        ];
        s.one_mode_per_row();
        assert_eq!(s.inputs[0].interp, 2);
        assert_eq!(s.inputs[1].interp, 2);
    }

    #[test]
    fn kelvaroq_ported_switches_registered_and_default_on() {
        for sw in [
            "LARP_CFG_FLOW_OPT",
            "LARP_INTERP_ROWS",
            "LARP_LDS_NEGATED_ADD_CAS",
            "LARP_MESH_EARLY_OUTPUTS",
            "LARP_MESH_OUTPUT_PRUNE",
        ] {
            assert!(
                crate::SWITCHES.contains(&sw),
                "missing switch {sw} from larp_shader::SWITCHES"
            );
        }
        assert!(super::bool_switch_default_on(None));
        assert!(super::bool_switch_default_on(Some(std::ffi::OsStr::new(""))));
        assert!(super::bool_switch_default_on(Some(std::ffi::OsStr::new("1"))));
        assert!(super::bool_switch_default_on(Some(std::ffi::OsStr::new("on"))));
        assert!(!super::bool_switch_default_on(Some(std::ffi::OsStr::new("0"))));
        assert!(!super::bool_switch_default_on(Some(std::ffi::OsStr::new("off"))));
        assert!(!super::bool_switch_default_on(Some(std::ffi::OsStr::new("FALSE"))));
        assert!(!super::bool_switch_default_on(Some(std::ffi::OsStr::new("no"))));
    }

    #[test]
    fn rdna_float_and_lds_pairs_switches_parse_and_register() {
        assert!(crate::SWITCHES.contains(&"LARP_RDNA_FLOAT"));
        assert!(crate::SWITCHES.contains(&"LARP_LDS_PAIRS"));
        assert_eq!(super::parse_rdna_float(None), super::rdna::EXACT);
        assert_eq!(super::parse_rdna_float(Some("invalid")), super::rdna::EXACT);
        assert_eq!(
            super::parse_rdna_float(Some("0x2d")),
            super::rdna::EXACT | super::rdna::LEGACY_LIKELY_FINITE
        );
        assert_eq!(super::parse_rdna_float(Some("0X2D")), 0x2d);
        assert_eq!(
            super::parse_rdna_float(Some("0x1f")),
            super::rdna::ALL | super::rdna::LEGACY_PLAIN
        );
        assert_eq!(super::parse_rdna_float(Some("45")), 0x2d);
        assert_eq!(super::parse_rdna_float(Some("0")), 0);
        // Unknown high bits above LEGACY_LIKELY_FINITE are masked off.
        assert_eq!(super::parse_rdna_float(Some("0xff")), 0x3f);
        assert_eq!(super::parse_rdna_float_override(None), None);
        assert_eq!(super::parse_rdna_float_override(Some("invalid")), None);
        assert_eq!(super::parse_rdna_float_override(Some("0")), Some(0));
        assert_eq!(super::parse_rdna_float_override(Some("0x2d")), Some(0x2d));
    }
}
