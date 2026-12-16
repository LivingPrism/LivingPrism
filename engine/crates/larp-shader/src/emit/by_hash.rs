//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`]): a stretch of the program's GFX10 code is swapped for other
//!   GFX10 code before the program is decoded (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::patched_code`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds.
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], [`IDLE_LDS_READS`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`BOUNDED_SCALAR_READS`], [`ROUNDED_POINT_SAMPLES`], [`STRIPPED_GONE`]): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`], [`idle_lds_reads`],
//!   [`lowering`], [`stripped_gone`]: the lists' analyses are general, the lists say for which
//!   programs they are on). The key is the hash a program is known by ([`hash`]): the first 16 hex digits of the BLAKE3 of
//!   its container, which the saved shaders, the logs and the crash reports name it with.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

use crate::dxbc::{Container, FourCC};
use crate::ir::Reg;

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table.
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

const S_NOP: u32 = 0xBF80_0000;

/// The rules of [`CODE`] for a program's GFX10 code as stored, on this host, in the table's
/// order: a program may have several, each a stretch of its own.
fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    code_rules_for(code.len(), code_key(code))
}

fn code_rules_for(len: usize, fnv: u64) -> impl Iterator<Item = &'static Code> {
    CODE.iter()
        .filter(|r| r.every_host || super::host_uses_wave32())
        .filter(move |r| r.len == len && r.fnv == fnv)
}

/// `code` (a program's GFX10 code as stored) with what [`CODE`] replaces in that program on
/// this host.
pub(crate) fn replace_code(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    for rule in rules {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Shared memory required by replacement code on every host, keyed by the same
/// (length, FNV-1a) as [`CODE`]. The last field is the allocation in bytes.
const LDS_BYTES: &[(usize, u64, u32)] = include!("by_hash/lds_bytes.rs");

fn lds_rule(len: usize, fnv: u64) -> Option<u32> {
    LDS_BYTES.iter().find(|e| e.0 == len && e.1 == fnv).map(|e| e.2)
}

/// Only hash candidates. This runs once per lowering attempt, on the original code.
pub(super) fn lds_bytes(code: &[u8], cs: &crate::native::ComputeIo) -> u32 {
    if !LDS_BYTES.iter().any(|e| e.0 == code.len()) {
        return cs.lds_bytes();
    }
    lds_rule(code.len(), code_key(code)).unwrap_or_else(|| cs.lds_bytes())
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// `ds_swizzle_b32` gives 0 for a source lane outside EXEC, as the ISA has it (the
    /// instruction reads `thread_valid[j] ? data[j] : 0`), where every lane of the wave walks
    /// the code and EXEC is each lane's guard. Without the rule a swizzle reads whatever the
    /// source lane's register holds.
    pub swizzle_exec: bool,
    /// Keeps AMD pixel-shader `heap_handle` scalarization (`LARP_HEAP_FIRST_LANE` /
    /// `dx.op.waveReadLaneFirst.i32`) off for this program even when enabled globally
    /// on Windows AMD (#3834).
    pub no_heap_first_lane: bool,
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead (`Lower::live_edges`), so a
    /// value without a host form there stops nothing. The entry's comment says why no lane
    /// that comes that way reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c`.
pub(super) fn rules(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const {
            std::cell::Cell::new(Rules {
                swizzle_exec: false,
                no_heap_first_lane: false,
                unread: &[],
            })
        };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form. For a program whose wave is its unit of work (a tile, a probe):
    /// each half-wave on its own would compute half-tile results.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`lane_pairs` in the parent module). A host wave then is a whole console
    /// wave and gives the wave-wide values itself: no group barrier, no group memory but the
    /// dword the host waves count themselves with. The entry's comment names the wave-wide
    /// values and why each half-wave's own would be wrong.
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it. The
    /// per-lane branches around its wave-wide values are taken by the whole console wave
    /// (`widen` in the parent module, on the program with every skip left in), and the two
    /// host waves exchange those values through group memory. The entry's comment names the
    /// wave-wide values and why each half-wave's own would be wrong.
    ///
    /// Unlike [`Rule::WaveWide`] it is tried after the exact forms, with the resources
    /// (waterfall proofs) tracked on the per-lane form of the program and with the lowering's
    /// rules for console branches (`lower::with_console_branches`: lane loops kept whole in
    /// their regions, values made of scalars read without an exchange).
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form – and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no
    /// exchange. For a program whose wave is its unit of work: each half-wave on its own would
    /// compute half-wave results.
    ///
    /// Not `emit`'s own wave-wide form, which starts from the program with its skips left
    /// out: there a wave with no lane in EXEC walks into loops the console never enters with
    /// EXEC empty, and a loop left by a VCC test (`s_cbranch_vccz` back while no lane's compare
    /// holds) never ends, since no lane's compare can hold. It runs to the iteration limit
    /// with every group barrier inside it, which is what stood on the card in four runs
    /// (`ptfx_CS_lightAtlas_Sprite`, 0x3898..0x612c, entered with the skip at 0x377c gone).
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    /// Each host wave counts its own lanes and reserves its own slots with its own atomic add:
    /// no group barrier and no group memory but the dword the host waves count themselves with.
    /// For a program whose first form translates, with the two host waves exchanging lane masks
    /// and the reservation's base through group memory, and loses one host wave's slots on a
    /// host: the entry's comment says what was seen.
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Programs whose LDS reads stay inside the group's memory in the lanes outside EXEC
/// (`lower::with_idle_lds_reads`). Each of them runs on a host of 32-lane waves in a form that
/// leaves skips or early-outs out, so that every lane walks to the group barriers its LDS
/// accesses need; the lanes the console keeps out of a region then stand at its `ds_read`s
/// with whatever their address registers last held (the places of each program with its
/// entries).
// The same holds for every program that reads LDS under a guard; the rule is by hash only so
// that the other programs' translations stay as they are.
const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

/// Whether the program in `c` is one of [`IDLE_LDS_READS`].
pub(super) fn idle_lds_reads(c: &Container) -> bool {
    idle_lds_reads_of(hash(c))
}

fn idle_lds_reads_of(h: u64) -> bool {
    IDLE_LDS_READS.contains(&h)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`. A first-lane read of a value alike in every lane is then the
/// lane's own value (no exchange), and a branch on such values is one the wave takes
/// together (the two host waves can meet behind it).
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number): one host wave
/// holds all of them, and the halves meet before and after the region.
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`): the
/// count is the host view's size over the stride of the program's used-resource entry, as for
/// a view an instruction uses.
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is made
/// with each at the same place and coordinates, and each channel is taken from the sample of the
/// edge the wave came into the join by. The host has no sampler handle that control flow picks
/// (neither a phi nor a select of handles), so the program does not translate otherwise. What
/// the console code does, and the places of each program: with the entries.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`): between two of the console's `s_barrier`s, every LDS dword that
/// one lane writes and another lane reads is touched only by atomics, or by one lane alone. The
/// two host waves of a console wave then keep every order the program relies on without the
/// group barriers a console wave split in two otherwise gets before its LDS accesses
/// (`lower::lds_meetings`), and the wave-wide values are the allocation idiom's, whose
/// reservation may be an atomic add on a counter in LDS (`lower::wave_local`), shared by the
/// whole group as a buffer counter is by every group. These programs' local waves reserve no
/// exchange dwords. (The host waves' own count, `wave_base`, keeps its barrier in the prologue.)
///
/// The number is the LDS the program's own arrays take, in dwords (the console allocates in
/// 512-byte steps): the dword the host waves count themselves with (`wave_base`) goes after it,
/// inside the 32 KiB a host group may have. Every form of the program gets its LDS cut to that
/// number, so the program must not reach past it: say in the entry what bounds its addresses.
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered views are all rasterizer ordered on the console (its
/// primitive-ordered section, which waits for the earlier overlapping waves before it reads
/// and writes them): every UAV handle of the program is declared rasterizer ordered
/// (`Shader::heap_handle`). What in the console code shows which views the section orders:
/// with the entries.
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add. What the program adds and what
/// the driver refuses: with the entries.
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// Programs whose scalar buffer reads (`s_buffer_load_dword*`) of a table's SRV at an offset
/// the code computes must stop at the title's view (`Lower::smem`): each such entry is taken
/// as a slot alone (`HostShader::slot_views`), so the host binds a raw view with the title's
/// bounds and D3D12 gives zero past it, as the console's range check does. Elsewhere the
/// entry may be served from the whole-heap view (`BYTES_IN_HEAP`), which keeps the view's
/// start but not its end. What the program reads past its view: with the entries.
const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

/// Programs whose explicit-level point samples through immediate rounding samplers
/// (`SQ_IMG_SAMP_WORD0` truncation bit clear, point min/mag, point/none mip) shift their
/// normalized spatial coordinates by `+1/512` texel so edge coordinates (`n / w`) round
/// like the console instead of truncating to `n - 1` on non-power-of-two textures.
const ROUNDED_POINT_SAMPLES: &[u64] = include!("by_hash/rounded_point_samples.rs");

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// [`BOUNDED_SCALAR_READS`].
    pub bounded_scalar_reads: bool,
    /// [`ROUNDED_POINT_SAMPLES`].
    pub rounded_points: bool,
    /// Table view containing a scalar unsigned UAV: user-data index and table dword.
    pub uint_buffer: Option<(u8, u32)>,
}

/// The lowering details of the program in `c`.
pub(super) fn lowering(c: &Container) -> Lowering {
    #[cfg(test)]
    if let Some(l) = TEST_LOWERING.get() {
        return l;
    }
    lowering_of(hash(c))
}

#[cfg(test)]
thread_local! {
    /// What [`lowering`] gives every program on this thread instead ([`set_test_lowering`]).
    static TEST_LOWERING: std::cell::Cell<Option<Lowering>> = const { std::cell::Cell::new(None) };
}

/// Makes [`lowering`] give `l` for every program on this thread (`None`: its own again);
/// what it gave before.
#[cfg(test)]
pub(super) fn set_test_lowering(l: Option<Lowering>) -> Option<Lowering> {
    TEST_LOWERING.replace(l)
}

fn lowering_of(h: u64) -> Lowering {
    lowering_of_with_uint(h, classifier_uint_enabled())
}

fn lowering_of_with_uint(h: u64, uint_enabled: bool) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        bounded_scalar_reads: BOUNDED_SCALAR_READS.contains(&h),
        rounded_points: ROUNDED_POINT_SAMPLES.contains(&h),
        // The shadow and raster classifiers access packed tile flags through R32_UINT.
        // On for AMD hosts, off for others (`LARP_CLASSIFIER_UINT=1`/`=0` decides): with it
        // on the tiled shadows broke on the RTX 5060 (the scene lost most of its shadows),
        // while AMD builds need it on to render shaded areas and tiles cleanly
        // (larpcity/larp AMD build, iceboerg00/larp-amd 526e909, MiniXS).
        uint_buffer: (uint_enabled
            && matches!(h, 0x9991e29feaa26e3e | 0x67353810417f6c19 | 0x4e9b58cc637d9272))
            .then_some((4, 480)),
    }
}

/// Whether the classifiers' packed tile flags are typed R32_UINT
/// (`LARP_CLASSIFIER_UINT`, `1` on, `0`/`off`/`false`/`no` off): unset, on for an AMD host
/// (read at each call, after the host device says its vendor), see [`lowering_of`].
pub fn classifier_uint_enabled() -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        std::env::var("LARP_CLASSIFIER_UINT").ok().map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    });
    asked.unwrap_or_else(super::lower::host_is_amd)
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            bounded_scalar_reads: false,
            rounded_points: false,
            uint_buffer: None,
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`, alone or under
/// the wave-wide branches) keep each `s_cbranch_execz` they leave out as a mark, and keep a wave
/// that has no lane left there from what the console does not run behind it (`ir::gone_on`,
/// `lower::Lower::gone`): at an early-out it ends; behind a skip it loads and stores nothing and
/// leaves every loop at its next test. What in the console code asks for it: with the entries.
///
/// Keyed by hash so that no other program reaches the code: CS_ClusterLightsWorldSpace
/// (d3e5b737ea7cc150), whose APPROXIMATE local-waves form also leaves early-outs out, chose
/// another form with it and stays as it was.
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Whether the program in `c` is one of [`STRIPPED_GONE`].
pub(super) fn stripped_gone(c: &Container) -> bool {
    stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
}

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The rule for the program in `c`, if it has one.
pub(super) fn rule(c: &Container) -> Option<Rule> {
    rule_of(hash(c))
}

fn rule_of(h: u64) -> Option<Rule> {
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

fn scoped_digest(cell: &'static std::sync::OnceLock<[u8; 32]>, text: &'static str) -> &'static [u8; 32] {
    cell.get_or_init(|| *blake3::hash(text.as_bytes()).as_bytes())
}

fn scoped_rayquery_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_RAYQUERY)
}

fn scoped_alike_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_ALIKE)
}

fn scoped_own_bits_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_OWN_BITS)
}

fn scoped_sites_plan_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_SITES_PLAN)
}

fn scoped_pairs_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_PAIRS)
}

fn scoped_intersect_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_INTERSECT)
}

fn scoped_perm_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_PERM)
}

fn scoped_counted_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_COUNTED)
}

fn scoped_uniform_rfl_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, crate::SCOPED_UNIFORM_RFL)
}

pub(super) fn tag13_gate(program: &crate::native::NativeProgram, host_wave32: bool) -> bool {
    host_wave32
        && program.wave64
        && matches!(
            program.io,
            crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() > 32
        )
}

/// The rules by hash and optional subsystem sources that apply to `container`,
/// as one digest (tags 1–7 for rules/tables, and tags 11–18 for scoped
/// subsystems: `rayquery.rs` + `sites/plan.rs` for `sites`, `alike.rs` for
/// `ALIKE`, `own_bits.rs` for wave64 CS > 32 threads on wave32 hosts,
/// `bitcode/pairs.rs` for `Rule::LanePairs` on wave64 CS targeting wave32,
/// `intersect.rs` for BVH ops, `lower/perm.rs` for `v_perm_b32`/`v_movrel*`,
/// `counted.rs` for backward branches, and `uniform_rfl.rs` for compute shaders
/// (Wave32 and Wave64) with `v_readfirstlane_b32`); [`NO_RULES`] when none applies.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let h = hash(&c);
    let program = super::translated_program(&c).ok();
    let r = rules(&c);
    let may_retry_wave32 = super::lower::host_runs_wave64() && !super::host_uses_wave32();
    host_rules_digest(h, program.as_ref(), r, may_retry_wave32)
}

/// [`rules_digest`] on this host. `may_retry_wave32`: the host's widest waves are 64 lanes
/// and it runs waves of 32 too (AMD RDNA), so `translate` may translate a program once more
/// with the forms for 32 lanes (`lower::with_forced_wave32`). The rules and scoped sources
/// that retry runs through (the 32-lane CODE rules, `own_bits.rs`, `bitcode/pairs.rs`) are
/// then in the digest as well, or an edit to them alone would serve the retried programs a
/// translation made before it. The digest is the host's own wherever the two agree.
fn host_rules_digest(
    h: u64,
    program: Option<&crate::native::NativeProgram>,
    r: Rules,
    may_retry_wave32: bool,
) -> [u8; 32] {
    let digest = |host_wave32: bool| {
        rules_digest(
            h,
            program,
            r,
            host_wave32,
            #[cfg(test)]
            None,
        )
    };
    let own = digest(super::host_uses_wave32());
    if !may_retry_wave32 {
        return own;
    }
    let forced = super::lower::with_forced_wave32(|| digest(true));
    if forced == own {
        return own;
    }
    let mut both = blake3::Hasher::new();
    both.update(&own);
    both.update(&forced);
    *both.finalize().as_bytes()
}

fn rules_digest(
    h: u64,
    program: Option<&crate::native::NativeProgram>,
    r: Rules,
    host_wave32: bool,
    #[cfg(test)] tags: Option<&mut Vec<u64>>,
) -> [u8; 32] {
    rules_digest_with_scoped(
        h,
        program,
        r,
        host_wave32,
        scoped_rayquery_digest(),
        scoped_sites_plan_digest(),
        scoped_alike_digest(),
        scoped_own_bits_digest(),
        scoped_pairs_digest(),
        scoped_intersect_digest(),
        scoped_perm_digest(),
        scoped_counted_digest(),
        scoped_uniform_rfl_digest(),
        #[cfg(test)]
        tags,
    )
}

#[allow(clippy::too_many_arguments)]
fn rules_digest_with_scoped(
    h: u64,
    program: Option<&crate::native::NativeProgram>,
    r: Rules,
    host_wave32: bool,
    scoped_rayquery: &[u8; 32],
    scoped_sites_plan: &[u8; 32],
    scoped_alike: &[u8; 32],
    scoped_own_bits: &[u8; 32],
    scoped_pairs: &[u8; 32],
    scoped_intersect: &[u8; 32],
    scoped_perm: &[u8; 32],
    scoped_counted: &[u8; 32],
    scoped_uniform_rfl: &[u8; 32],
    #[cfg(test)] mut tags: Option<&mut Vec<u64>>,
) -> [u8; 32] {
    let mut f = Feed(blake3::Hasher::new());
    let mut any = false;
    macro_rules! push_tag {
        ($tag:expr) => {{
            f.u64($tag);
            #[cfg(test)]
            if let Some(log) = tags.as_deref_mut() {
                log.push($tag);
            }
        }};
    }
    // Hash the stored code once for both the replacements ([`CODE`]) and their LDS allocation ([`LDS_BYTES`]).
    if let Some(p) = program {
        let (len, fnv) = (p.code.len(), code_key(&p.code));
        if feed_code(&mut f, len, fnv) {
            #[cfg(test)]
            if let Some(log) = tags.as_deref_mut() {
                for _ in code_rules_for(len, fnv) {
                    log.push(1);
                }
                if lds_rule(len, fnv).is_some() {
                    log.push(10);
                }
            }
            any = true;
        }
    }
    // [`TABLE`], by the code's key
    if r != Rules::default() {
        let Rules {
            swizzle_exec,
            no_heap_first_lane,
            unread,
        } = r;
        push_tag!(2);
        f.bool(swizzle_exec);
        f.bool(no_heap_first_lane);
        f.list(unread, |f, u| {
            let Unread { join, from, regs } = u;
            f.usize(*join);
            f.usize(*from);
            f.list(regs, |f, &r| f.reg(r));
        });
        any = true;
    }
    // [`WHOLE`]
    if let Some(rule) = rule_of(h) {
        push_tag!(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists
    let l = lowering_of(h);
    if l != Lowering::default() {
        let Lowering {
            alike, halves, batch, counted, chosen_samplers, own_barriers, ordered_views, exchanged_adds,
            bounded_scalar_reads, rounded_points, uint_buffer,
        } = l;
        push_tag!(4);
        for on in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(on);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        if let Some((user_data, dword)) = uint_buffer {
            f.u64(8);
            f.u64(u64::from(user_data));
            f.u32(dword);
        }
        // Only when on, so that the digest of every program the list does not name stays
        // as it was.
        if bounded_scalar_reads {
            f.u64(9);
        }
        if rounded_points {
            f.u64(10);
        }
        any = true;
    }
    if idle_lds_reads_of(h) {
        push_tag!(5);
        any = true;
    }
    if stripped_gone_of(h) {
        push_tag!(6);
        any = true;
    }
    // (tag 7 + tag 11 for scoped `emit/rayquery.rs` and `emit/sites/plan.rs`)
    let has_site = super::sites::feed(h, &mut f);
    if has_site {
        #[cfg(test)]
        if let Some(log) = tags.as_deref_mut() {
            log.push(7);
        }
        push_tag!(11);
        f.bytes(scoped_rayquery);
        f.bytes(scoped_sites_plan);
        any = true;
    }
    if l.alike {
        push_tag!(12);
        f.bytes(scoped_alike);
        any = true;
    }
    if program.is_some_and(|p| tag13_gate(p, host_wave32)) {
        push_tag!(13);
        f.bytes(scoped_own_bits);
        any = true;
    }
    let features = program.map_or(crate::gfx10::CodeFeatures::ALL, |p| {
        crate::gfx10::scan_features(&p.patched_code())
    });
    if host_wave32
        && program.is_none_or(|p| p.stage == crate::native::HwStage::Cs && p.wave64)
        && (rule_of(h) == Some(Rule::LanePairs)
            || (program.is_none_or(super::one_console_wave) && features.lds_counter_pairs))
    {
        push_tag!(14);
        f.bytes(scoped_pairs);
        any = true;
    }
    if features.bvh {
        push_tag!(15);
        f.bytes(scoped_intersect);
        any = true;
    }
    if features.perm_or_indexed_vgpr {
        push_tag!(16);
        f.bytes(scoped_perm);
        any = true;
    }
    if features.backward_branch || has_site {
        push_tag!(17);
        f.bytes(scoped_counted);
        any = true;
    }
    if features.readfirstlane
        && program.is_none_or(|p| p.stage == crate::native::HwStage::Cs)
    {
        push_tag!(18);
        f.bytes(scoped_uniform_rfl);
        any = true;
    }
    if any { *f.0.finalize().as_bytes() } else { NO_RULES }
}

fn feed_code(f: &mut Feed, len: usize, fnv: u64) -> bool {
    let mut any = false;
    for rule in code_rules_for(len, fnv) {
        let Code { len, fnv, from, to, words, every_host } = rule;
        f.u64(1);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*from);
        f.usize(*to);
        f.list(words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    // [`LDS_BYTES`], by the same code
    if let Some(bytes) = lds_rule(len, fnv) {
        f.u64(10);
        f.u32(bytes);
        any = true;
    }
    any
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }

    pub(super) fn bytes(&mut self, v: &[u8]) {
        self.usize(v.len());
        self.0.update(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each program once per table: of a hash [`TABLE`], [`WHOLE`] or [`OWN_BARRIERS`] names
    /// twice only the first entry would be read, and a list that names one twice holds a copy
    /// meant for another program. ([`CODE`] may hold several stretches of one program's code.)
    /// The tables are grouped by program family, not sorted; lookups and [`rules_for`] do not
    /// depend on the order.
    #[test]
    fn rounded_point_samples_reach_the_lowering() {
        assert!(!ROUNDED_POINT_SAMPLES.is_empty());
        for &h in ROUNDED_POINT_SAMPLES {
            assert!(lowering_of(h).rounded_points, "{h:016x}");
        }
        assert!(!lowering_of(0).rounded_points);
    }

    /// Only the three shadow/raster classifiers take `uint_buffer`, and only when
    /// `classifier_uint_enabled` is on (AMD default or `LARP_CLASSIFIER_UINT=1`).
    #[test]
    fn classifier_uint_gates_only_the_three_classifiers() {
        const CLASSIFIERS: [u64; 3] = [
            0x9991e29feaa26e3e,
            0x67353810417f6c19,
            0x4e9b58cc637d9272,
        ];
        for h in CLASSIFIERS {
            assert_eq!(lowering_of_with_uint(h, false).uint_buffer, None, "{h:016x} off");
            assert_eq!(
                lowering_of_with_uint(h, true).uint_buffer,
                Some((4, 480)),
                "{h:016x} on"
            );
        }
        assert_eq!(lowering_of_with_uint(0x9991e29feaa26e3f, true).uint_buffer, None);
        assert_eq!(lowering_of_with_uint(0x9991e29feaa26e3f, false).uint_buffer, None);
        assert!(
            crate::SWITCHES.contains(&"LARP_CLASSIFIER_UINT"),
            "LARP_CLASSIFIER_UINT must be in SWITCHES so cache keys stay isolated"
        );
    }

    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 14] = [
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("BOUNDED_SCALAR_READS", BOUNDED_SCALAR_READS.to_vec()),
            ("ROUNDED_POINT_SAMPLES", ROUNDED_POINT_SAMPLES.to_vec()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    #[test]
    fn scoped_and_core_sources_are_disjoint_and_unparsed_rules_stay_empty() {
        let core = crate::sources();
        let scoped = crate::scoped_sources();
        let aux = crate::aux_sources();
        assert!(!core.is_empty());
        assert_eq!(scoped.len(), 9);
        assert_eq!(aux.len(), 6);
        for s in scoped {
            assert!(!core.contains(s), "scoped source leaked into core sources");
            assert!(!aux.contains(s), "scoped source overlapped aux sources");
        }
        for s in aux {
            assert!(!core.contains(s), "aux source leaked into core sources");
        }
        assert_eq!(rules_for(b"not-a-dxbc"), NO_RULES);
    }

    fn cs_program(wave64: bool, threads: [u32; 3]) -> crate::native::NativeProgram {
        crate::native::NativeProgram {
            stage: crate::native::HwStage::Cs,
            wave64,
            vgprs: 0,
            layout: Vec::new(),
            used: Vec::new(),
            io: crate::native::StageIo::Cs(crate::native::ComputeIo { rsrc2: 0, threads }),
            code: 0xBF81_0000u32.to_le_bytes().to_vec(),
        }
    }

    /// On a host of 64-lane waves that may retry a program with the forms for 32 lanes
    /// (AMD RDNA), the scoped sources that retry runs (`own_bits.rs` for a wave64 CS of
    /// more than 32 threads) reach the program's digest; without the retry, as before.
    #[test]
    fn retry_with_wave32_forms_keys_what_the_retry_runs() {
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0002;
        let p = cs_program(true, [64, 1, 1]);
        let own = host_rules_digest(UNLISTED, Some(&p), Rules::default(), false);
        assert_eq!(own, NO_RULES, "a wave64 host alone runs no 32-lane forms for it");
        let retried = host_rules_digest(UNLISTED, Some(&p), Rules::default(), true);
        assert_ne!(retried, own, "the retry runs own_bits.rs, which must reach the key");
        let forced = rules_digest(UNLISTED, Some(&p), Rules::default(), true, None);
        assert_ne!(retried, forced, "both forms are keyed, not only the retry's");
        // A program the 32-lane forms treat the same keeps its digest.
        let small = cs_program(true, [32, 1, 1]);
        assert_eq!(
            host_rules_digest(UNLISTED, Some(&small), Rules::default(), true),
            host_rules_digest(UNLISTED, Some(&small), Rules::default(), false)
        );
    }

    #[test]
    fn tag13_gate_respects_wave64_cs_threads_and_host() {
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0001;
        assert_eq!(rule_of(UNLISTED), None);
        for threads in [[64, 1, 1], [8, 8, 1], [128, 1, 1]] {
            let p = cs_program(true, threads);
            let mut tags = Vec::new();
            let d = rules_digest(UNLISTED, Some(&p), Rules::default(), true, Some(&mut tags));
            assert!(tags.contains(&13), "threads {threads:?} on wave32 host must emit tag 13");
            assert_ne!(d, NO_RULES);

            tags.clear();
            let d_off = rules_digest(UNLISTED, Some(&p), Rules::default(), false, Some(&mut tags));
            assert!(!tags.contains(&13), "wave64 host must not emit tag 13");
            assert_eq!(d_off, NO_RULES);
        }

        let small = cs_program(true, [32, 1, 1]);
        let mut tags = Vec::new();
        let d_small = rules_digest(UNLISTED, Some(&small), Rules::default(), true, Some(&mut tags));
        assert!(!tags.contains(&13));
        assert_eq!(d_small, NO_RULES);

        let w32 = cs_program(false, [64, 1, 1]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&w32), Rules::default(), true, Some(&mut tags));
        assert!(!tags.contains(&13));

        for stage in [crate::native::HwStage::Ps, crate::native::HwStage::Vs] {
            let mut gfx = cs_program(true, [64, 1, 1]);
            gfx.stage = stage;
            gfx.io = crate::native::StageIo::None;
            tags.clear();
            let _ = rules_digest(UNLISTED, Some(&gfx), Rules::default(), true, Some(&mut tags));
            assert!(!tags.contains(&13), "{stage:?} must not emit tag 13");
        }
    }

    #[test]
    fn tag13_includes_local_waves() {
        // `0x1aa247ed3653b616` has `Rule::LocalWaves` which falls back to `own_bits::find`.
        const H: u64 = 0x1aa247ed3653b616;
        assert_eq!(rule_of(H), Some(Rule::LocalWaves));
        let p = cs_program(true, [128, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(H, Some(&p), Rules::default(), true, Some(&mut tags));
        assert!(tags.contains(&3));
        assert!(tags.contains(&13), "LocalWaves fallback must keep tag 13");
    }

    #[test]
    fn tag12_iff_alike() {
        let p = cs_program(true, [32, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(ALIKE[0], Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&4));
        assert!(tags.contains(&12), "ALIKE entry must emit tag 12: {tags:?}");

        tags.clear();
        let _ = rules_digest(0xDEAD_BEEF_CAFE_0002, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&12));
    }

    #[test]
    fn tag11_iff_sites() {
        let h_site = super::super::sites::first_table_hash();
        let p = cs_program(false, [64, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(h_site, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(
            tags.contains(&7) && tags.contains(&11) && tags.contains(&17),
            "sites entry must emit tags 7, 11, and 17: {tags:?}"
        );

        tags.clear();
        let _ = rules_digest(0xDEAD_BEEF_CAFE_0003, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&7) && !tags.contains(&11) && !tags.contains(&17));
    }

    #[test]
    fn tags_14_to_17_gate_by_rule_and_code_features() {
        let to_bytes = |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|w| w.to_le_bytes()).collect() };
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0004;

        // Tag 14: Rule::LanePairs OR one-wave wave64 CS with >=2 returning LDS counter atomics on wave32 host.
        let h_pairs = WHOLE
            .iter()
            .find(|(_, r)| *r == Rule::LanePairs)
            .expect("LanePairs rule entry")
            .0;
        let cs64 = cs_program(true, [64, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(h_pairs, Some(&cs64), Rules::default(), true, Some(&mut tags));
        assert!(tags.contains(&14), "LanePairs wave64 CS on wave32 must emit tag 14: {tags:?}");
        tags.clear();
        let _ = rules_digest(h_pairs, Some(&cs64), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&14), "wave64 host must not emit tag 14: {tags:?}");

        let mut p_lds_pairs = cs_program(true, [64, 1, 1]);
        p_lds_pairs.code = to_bytes(&[
            0xD800_0000 | (0x20 << 18),
            0,
            0xD800_0000 | (0x21 << 18),
            0,
            0xBF81_0000,
        ]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_lds_pairs), Rules::default(), true, Some(&mut tags));
        assert!(tags.contains(&14), "one-wave wave64 CS with >=2 ds_*_rtn_u32 on wave32 must emit tag 14: {tags:?}");
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_lds_pairs), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&14), "wave64 host must not emit tag 14 for LDS counter CS: {tags:?}");
        let mut p_lds_two_waves = cs_program(true, [128, 1, 1]);
        p_lds_two_waves.code = p_lds_pairs.code.clone();
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_lds_two_waves), Rules::default(), true, Some(&mut tags));
        assert!(!tags.contains(&14), "two-wave CS must not emit tag 14 for LDS counter pairs: {tags:?}");

        // Tag 15: BVH opcode (`image_bvh64_intersect_ray`: MIMG op 0xE7 => bit 7 in bit 0).
        let mut p_bvh = cs_program(false, [64, 1, 1]);
        p_bvh.code = to_bytes(&[0xF000_0000 | (0x67u32 << 18) | 1, 0x0000_0000, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_bvh), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&15) && !tags.contains(&16) && !tags.contains(&17), "{tags:?}");

        // Tag 16: v_perm_b32 / v_movrel*.
        let mut p_perm = cs_program(false, [64, 1, 1]);
        p_perm.code = to_bytes(&[0xD400_0000 | (0x344 << 16), 0x0402_0000, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_perm), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&16) && !tags.contains(&15) && !tags.contains(&17), "{tags:?}");

        // Tag 17: backward branch.
        let mut p_loop = cs_program(false, [64, 1, 1]);
        p_loop.code = to_bytes(&[0x0600_0200, 0xBF82_FFFE, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_loop), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&17) && !tags.contains(&15) && !tags.contains(&16), "{tags:?}");

        // Tag 18: v_readfirstlane_b32 on compute shaders (both wave32 and wave64 CS, not PS).
        let mut p_rfl64 = cs_program(true, [64, 1, 1]);
        p_rfl64.code = to_bytes(&[0x7E00_0000 | (4 << 17) | (0x02 << 9) | 256, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_rfl64), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&18) && !tags.contains(&15) && !tags.contains(&16) && !tags.contains(&17), "{tags:?}");
        let mut p_rfl32 = cs_program(false, [64, 1, 1]);
        p_rfl32.code = p_rfl64.code.clone();
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_rfl32), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&18), "wave32 CS must also emit tag 18: {tags:?}");
        let mut p_rfl_ps = cs_program(false, [64, 1, 1]);
        p_rfl_ps.stage = crate::native::HwStage::Ps;
        p_rfl_ps.code = p_rfl64.code.clone();
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_rfl_ps), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&18), "PS must not emit tag 18: {tags:?}");

        // None program fails closed on code feature tags (15..=18).
        tags.clear();
        let _ = rules_digest(UNLISTED, None, Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&15) && tags.contains(&16) && tags.contains(&17) && tags.contains(&18), "{tags:?}");
    }

    #[test]
    fn flipping_each_scoped_digest_changes_only_matching_programs() {
        let to_bytes = |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|w| w.to_le_bytes()).collect() };
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0011;
        let h_site = super::super::sites::first_table_hash();
        let h_alike = ALIKE[0];
        let h_pairs = WHOLE.iter().find(|(_, r)| *r == Rule::LanePairs).unwrap().0;

        let p_plain = cs_program(false, [64, 1, 1]);
        let p_own_off = cs_program(true, [32, 1, 1]);
        let p_own_on = cs_program(true, [64, 1, 1]);
        let p_pairs = {
            let mut p = cs_program(true, [32, 1, 1]);
            p.code = vec![0x00, 0x00, 0x81, 0xBF]; // s_endpgm
            p
        };
        let mut p_bvh = cs_program(false, [64, 1, 1]);
        p_bvh.code = to_bytes(&[0xF000_0000 | (0x67u32 << 18) | 1, 0x0000_0000, 0xBF81_0000]);
        let mut p_perm = cs_program(false, [64, 1, 1]);
        p_perm.code = to_bytes(&[0xD400_0000 | (0x344 << 16), 0x0402_0000, 0xBF81_0000]);
        let mut p_loop = cs_program(false, [64, 1, 1]);
        p_loop.code = to_bytes(&[0x0600_0200, 0xBF82_FFFE, 0xBF81_0000]);
        let mut p_rfl = cs_program(true, [32, 1, 1]);
        p_rfl.code = to_bytes(&[0x7E00_0000 | (4 << 17) | (0x02 << 9) | 256, 0xBF81_0000]);

        let base: [[u8; 32]; 9] = std::array::from_fn(|i| [0x10 + i as u8; 32]);
        let eval = |d: &[[u8; 32]; 9]| -> Vec<[u8; 32]> {
            vec![
                rules_digest_with_scoped(h_site, Some(&p_plain), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
                rules_digest_with_scoped(h_alike, Some(&p_own_off), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_own_on), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
                rules_digest_with_scoped(h_pairs, Some(&p_pairs), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_bvh), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_perm), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_loop), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_rfl), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_plain), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], &d[8], None),
            ]
        };

        let ref_out = eval(&base);
        // Expected changed indices when each scoped module digest flips:
        // 0:rayquery -> [0], 1:sites/plan -> [0], 2:alike -> [1], 3:own_bits -> [2],
        // 4:pairs -> [3], 5:intersect -> [4], 6:perm -> [5], 7:counted -> [0, 6],
        // 8:uniform_rfl -> [7]
        let expected: [&[usize]; 9] = [&[0], &[0], &[1], &[2], &[3], &[4], &[5], &[0, 6], &[7]];
        for (slot, want_changed) in expected.iter().enumerate() {
            let mut mutated = base;
            mutated[slot][0] ^= 1;
            let got = eval(&mutated);
            for (idx, (g, r)) in got.iter().zip(ref_out.iter()).enumerate() {
                assert_eq!(
                    g != r,
                    want_changed.contains(&idx),
                    "slot {slot} flip mismatched at program index {idx}"
                );
            }
        }
    }

    /// #3683's three-bucket flip test, kept beside #3875's nine-bucket one (merge of
    /// both): the other six scoped digests are held fixed.
    #[test]
    fn flipping_rayquery_alike_own_bits_changes_only_matching_programs() {
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0010;
        let h_site = super::super::sites::first_table_hash();
        let h_alike = ALIKE[0];
        let p_w32 = cs_program(false, [64, 1, 1]);
        let p_own_off = cs_program(true, [32, 1, 1]);
        let p_own_on = cs_program(true, [64, 1, 1]);

        let d_rq0 = [0x11u8; 32];
        let d_al0 = [0x22u8; 32];
        let d_ob0 = [0x33u8; 32];
        let flip = |mut d: [u8; 32]| {
            d[0] ^= 1;
            d
        };
        let compute = |h, p: &crate::native::NativeProgram, hw32, rq: &[u8; 32], al: &[u8; 32], ob: &[u8; 32]| {
            let k = [0x44u8; 32];
            rules_digest_with_scoped(h, Some(p), Rules::default(), hw32, rq, &k, al, ob, &k, &k, &k, &k, &k, None)
        };
        let baseline = [
            compute(h_site, &p_w32, true, &d_rq0, &d_al0, &d_ob0),
            compute(h_alike, &p_own_off, true, &d_rq0, &d_al0, &d_ob0),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &d_al0, &d_ob0),
            compute(UNLISTED, &p_w32, true, &d_rq0, &d_al0, &d_ob0),
        ];

        let after_rq = [
            compute(h_site, &p_w32, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(h_alike, &p_own_off, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(UNLISTED, &p_own_on, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(UNLISTED, &p_w32, true, &flip(d_rq0), &d_al0, &d_ob0),
        ];
        assert_ne!(after_rq[0], baseline[0]);
        assert_eq!(after_rq[1..], baseline[1..]);

        let after_al = [
            compute(h_site, &p_w32, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(h_alike, &p_own_off, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(UNLISTED, &p_w32, true, &d_rq0, &flip(d_al0), &d_ob0),
        ];
        assert_ne!(after_al[1], baseline[1]);
        assert_eq!(after_al[0], baseline[0]);
        assert_eq!(after_al[2..], baseline[2..]);

        let after_ob = [
            compute(h_site, &p_w32, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(h_alike, &p_own_off, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(UNLISTED, &p_w32, true, &d_rq0, &d_al0, &flip(d_ob0)),
        ];
        assert_ne!(after_ob[2], baseline[2]);
        assert_eq!(after_ob[..2], baseline[..2]);
        assert_eq!(after_ob[3], baseline[3]);

        let w64_base = compute(UNLISTED, &p_own_on, false, &d_rq0, &d_al0, &d_ob0);
        let w64_flip = compute(UNLISTED, &p_own_on, false, &d_rq0, &d_al0, &flip(d_ob0));
        assert_eq!(w64_flip, w64_base);
    }

    #[test]
    fn digest_injective_over_tables() {
        let mut all_hashes: Vec<u64> = WHOLE
            .iter()
            .map(|e| e.0)
            .chain(OWN_BARRIERS.iter().map(|e| e.0))
            .chain(IDLE_LDS_READS.iter().copied())
            .chain(ALIKE.iter().copied())
            .chain(HALF_WAVE_LDS.iter().copied())
            .chain(BATCHED_LANE_READS.iter().copied())
            .chain(COUNTED_VIEWS.iter().copied())
            .chain(CHOSEN_SAMPLERS.iter().copied())
            .chain(ORDERED_VIEWS.iter().copied())
            .chain(EXCHANGED_ADDS.iter().copied())
            .chain(ROUNDED_POINT_SAMPLES.iter().copied())
            .chain(STRIPPED_GONE.iter().copied())
            .chain([0x9991e29feaa26e3e, 0x67353810417f6c19, 0x4e9b58cc637d9272])
            .chain(super::super::sites::table_hashes())
            .collect();
        all_hashes.sort_unstable();
        all_hashes.dedup();

        let site_digest = |h: u64| -> Option<[u8; 32]> {
            let mut f = Feed(blake3::Hasher::new());
            super::super::sites::feed(h, &mut f).then(|| *f.0.finalize().as_bytes())
        };
        let mut rows: Vec<(u64, [u8; 32])> = all_hashes
            .into_iter()
            .map(|h| (h, rules_digest(h, None, Rules::default(), false, None)))
            .collect();
        for i in 0..rows.len() {
            for j in (i + 1)..rows.len() {
                let (h1, d1) = rows[i];
                let (h2, d2) = rows[j];
                let eq_vals = rule_of(h1) == rule_of(h2)
                    && lowering_of(h1) == lowering_of(h2)
                    && idle_lds_reads_of(h1) == idle_lds_reads_of(h2)
                    && stripped_gone_of(h1) == stripped_gone_of(h2)
                    && site_digest(h1) == site_digest(h2);
                assert_eq!(d1 == d2, eq_vals, "digest equality mismatch for {h1:#018x} vs {h2:#018x}");
            }
        }
        rows.clear();
    }

    /// The decoration blur's two programs, and no other, read their table's SRV with bounds.
    #[test]
    fn bounded_scalar_reads_name_the_decoration_blur_only() {
        for h in [0xfd67_a8f1_ed9d_bd52, 0x99c7_7b68_6a2d_332c] {
            let on = Lowering { bounded_scalar_reads: true, ..Lowering::default() };
            assert_eq!(lowering_of(h), on, "{h:016x}");
        }
        assert!(!lowering_of(0xfd67_a8f1_ed9d_bd53).bounded_scalar_reads);
        assert_eq!(BOUNDED_SCALAR_READS.len(), 2);
    }
}

#[cfg(test)]
mod tiled_shadow_tests {
    use super::stripped_gone_of;

    /// The nine tiled shadow programs this test names: a stripped form of any of them keeps its
    /// marks. On a 32-lane host three (`d7db57731ada919b`, `b4b0427232707598`,
    /// `abd7a22106898c66`) take lane pairs first (`Rule::LanePairs` in `WHOLE`), so for them a
    /// stripped form, and the whole stall guard in it, runs only if lane pairs refuse the
    /// program.
    const SHADOWS: [u64; 9] = [
        0xd7db57731ada919b,
        0xb4b0427232707598,
        0xabd7a22106898c66,
        0xf133e35efed2a48a,
        0x20b78ee12ecdb57d,
        0xce79e9eba7ae0348,
        0xfa0bd10a35bfef3c,
        0x922e1d0ee1e19a85,
        0xbe6ce5d849d51127,
    ];

    #[test]
    fn every_shadow_program_is_stripped_gone() {
        for h in SHADOWS {
            assert!(stripped_gone_of(h), "{h:#018x}");
        }
    }
}

/// Ultra GI reflection rules, adapted from MarkPorohnja's VODKA #902 tests.
/// Exercise the same compiled tables as lowering and cache lookup, without game files.
#[cfg(test)]
mod reflection_tests {
    use super::{Feed, LDS_BYTES, code_rules_for, feed_code, lds_bytes, lds_rule};
    use crate::native::ComputeIo;

    const OPAQUE: u64 = 0x425f_4f8e_ab8c_7578; // 71883e40620a567a
    const ALPHA: u64 = 0x4a91_3b36_d8c4_f41d; // 34992f2b65a789a5
    const STD: u64 = 0x5760_82ff_a6c8_171c; // 63381c3250b287fa
    const FULL: u64 = 0x0af3_8db4_05c5_9ec3; // ff6fdf23ce0b9048

    fn length(fnv: u64) -> usize {
        match fnv {
            OPAQUE => 8512,
            ALPHA => 9728,
            STD => 5504,
            FULL => 14336,
            _ => unreachable!(),
        }
    }

    #[test]
    fn reflection_rules_match_only_the_stored_code_and_key_their_lds() {
        let header = ComputeIo {
            rsrc2: 3 << 15,
            threads: [8, 8, 1],
        };
        for &(len, fnv, bytes) in LDS_BYTES {
            assert!(code_rules_for(len, fnv).any(|r| r.every_host));
            assert!(bytes != 0 && bytes.is_multiple_of(512) && bytes <= 32 * 1024);
            assert_eq!(
                LDS_BYTES
                    .iter()
                    .filter(|e| (e.0, e.1) == (len, fnv))
                    .count(),
                1
            );
        }
        for (fnv, count, allocation) in [
            (OPAQUE, 10, Some(4608)),
            (ALPHA, 15, Some(4608)),
            (STD, 10, None),
            (FULL, 10, None),
        ] {
            let len = length(fnv);
            assert_eq!(lds_rule(len, fnv), allocation);
            let mut occupied = vec![false; len];
            let mut expected = Feed(blake3::Hasher::new());
            assert_eq!(code_rules_for(len, fnv).count(), count);
            // The head and the loop have unused words padded with s_nop. Every
            // other replacement must fit exactly, without erasing the next instruction.
            for r in code_rules_for(len, fnv) {
                assert!(r.every_host);
                assert_eq!((r.from % 4, r.to % 4), (0, 0));
                let padding = match (fnv, r.from) {
                    (STD | FULL, 0) => 3,
                    (STD | FULL, 0x64) => 10,
                    _ => 0,
                };
                assert_eq!(r.to, r.from + 4 * (r.words.len() + padding));
                assert!(!occupied[r.from..r.to].contains(&true));
                occupied[r.from..r.to].fill(true);
                for v in [
                    1,
                    len as u64,
                    fnv,
                    r.from as u64,
                    r.to as u64,
                    r.words.len() as u64,
                ] {
                    expected.u64(v);
                }
                for &word in r.words {
                    expected.u32(word);
                }
                expected.bool(true);
            }
            if let Some(bytes) = allocation {
                expected.u64(10);
                expected.u32(bytes);
            }
            let mut actual = Feed(blake3::Hasher::new());
            assert!(feed_code(&mut actual, len, fnv));
            assert_eq!(actual.0.finalize(), expected.0.finalize());
            for (n, hash) in [(len + 4, fnv), (len, fnv ^ 1)] {
                let mut empty = Feed(blake3::Hasher::new());
                assert!(!feed_code(&mut empty, n, hash));
                assert_eq!(empty.0.finalize(), blake3::hash(&[]));
            }
            let mut unrelated = vec![0; len];
            assert_eq!(lds_bytes(&unrelated, &header), 1536);
            super::replace_code(&mut unrelated);
            assert_eq!(unrelated, vec![0; len]);
        }
    }

    fn resolve_words(fnv: u64) -> Vec<u32> {
        code_rules_for(length(fnv), fnv)
            .flat_map(|r| r.words.iter().copied())
            .collect()
    }

    #[test]
    fn the_cache_has_sixteen_entries_a_column() {
        for (fnv, at) in [
            (
                OPAQUE,
                &[
                    0x2a8, 0x3a8, 0x478, 0x668, 0x7e8, 0x868, 0x938, 0xa08, 0xad8, 0xba4,
                ][..],
            ),
            (
                ALPHA,
                &[
                    0x2d0, 0x39c, 0x470, 0x8c8, 0xa48, 0xab0, 0xb6c, 0xbd0, 0xc98, 0xd00, 0xdd8,
                    0x1008, 0x1020, 0x12b8, 0x12d0,
                ][..],
            ),
        ] {
            assert!(
                code_rules_for(length(fnv), fnv)
                    .map(|r| r.from)
                    .eq(at.iter().copied())
            );
        }
        assert_eq!(
            text(&resolve_words(OPAQUE)),
            [
                "v_and_b32 v11, 15, v7",
                "v_lshrrev_b32 v12, 4, v7",
                "v_lshl_add_u32 v11, v11, 4, v12",
                "ds_write_b32 v19, v12 offset:3332",
                "v_cmpx_le_u32 exec, lit(0x00000080), v7",
                "v_lshl_add_u32 v6, v12, 4, v11",
                "v_add_lshl_u32 v39, s12, v12, 4",
                "ds_read_b32 v43, v43 offset:3332",
                "ds_read_b32 v43, v43 offset:3332",
                "ds_read_b32 v43, v43 offset:3332",
                "ds_read_b32 v43, v43 offset:3332",
                "ds_read_b32 v42, v42 offset:3332",
            ]
        );
        assert_eq!(
            text(&resolve_words(ALPHA)),
            [
                "v_and_b32 v14, 15, v6",
                "v_lshrrev_b32 v15, 4, v6",
                "v_lshl_add_u32 v14, v14, 4, v15",
                "ds_write_b32 v21, v15 offset:3332",
                "v_cmpx_le_u32 exec, lit(0x00000080), v6",
                "v_lshl_add_u32 v9, v7, 4, v8",
                "v_add_lshl_u32 v27, v27, v7, 4",
                "ds_read_b32 v30, v30 offset:3332",
                "v_lshl_add_u32 v30, v27, 4, v8",
                "ds_read_b32 v30, v30 offset:3332",
                "v_add_lshl_u32 v28, v28, v7, 4",
                "ds_read_b32 v30, v30 offset:3332",
                "v_lshlrev_b32 v26, 4, v23",
                "v_lshlrev_b32 v25, 4, v24",
                "v_lshlrev_b32 v31, 4, v31",
                "ds_read_b32 v27, v27 offset:3332",
                "v_lshlrev_b32 v31, 4, v31",
                "ds_read_b32 v27, v27 offset:3332",
            ]
        );
    }

    #[test]
    fn the_cache_fits_its_lds() {
        for fnv in [OPAQUE, ALPHA] {
            let offsets: Vec<u32> = text(&resolve_words(fnv))
                .iter()
                .filter(|t| t.starts_with("ds_"))
                .map(|t| t.rsplit("offset:").next().unwrap().parse().unwrap())
                .collect();
            let positions = offsets[0];
            assert_eq!(
                offsets.len(),
                6,
                "{fnv}: one store and five reads of a position"
            );
            assert!(
                offsets.iter().all(|&o| o == positions),
                "{fnv}: {offsets:?}"
            );
            assert!(
                positions.is_multiple_of(4) && positions >= 260 + 12 * 256,
                "{fnv}: positions at {positions}"
            );
            assert!(
                positions + 4 * 256 <= lds_rule(length(fnv), fnv).unwrap(),
                "{fnv}: {} bytes of LDS",
                lds_rule(length(fnv), fnv).unwrap()
            );
        }
    }

    fn of_the_stores(words: &[u32]) -> bool {
        text(words).iter().any(|t| t.contains("s90"))
    }

    fn rule_words(fnv: u64) -> Vec<u32> {
        code_rules_for(length(fnv), fnv)
            .filter(|r| of_the_stores(r.words))
            .flat_map(|r| r.words.iter().copied())
            .collect()
    }

    fn tile_rules(fnv: u64) -> Vec<(usize, Vec<String>)> {
        code_rules_for(length(fnv), fnv)
            .filter(|r| !of_the_stores(r.words))
            .map(|r| (r.from, text_at(r.from, r.words)))
            .collect()
    }

    fn text(words: &[u32]) -> Vec<String> {
        text_at(0, words)
    }

    fn text_at(at: usize, words: &[u32]) -> Vec<String> {
        const S_NOP: u32 = 0xBF80_0000;
        let own = |w: u32| matches!(w >> 16, 0xBF81 | 0xBF82 | 0xBF84 | 0xBF85);
        let plain: Vec<u32> = words
            .iter()
            .map(|&w| if own(w) { S_NOP } else { w })
            .collect();
        let mut bytes: Vec<u8> = plain.iter().flat_map(|w| w.to_le_bytes()).collect();
        bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
        let insts = crate::gfx10::decode(&bytes).unwrap();
        let mut out: Vec<String> = insts[..insts.len() - 1]
            .iter()
            .map(|i| i.text(true))
            .collect();
        if words.iter().any(|&w| own(w)) {
            assert_eq!(
                out.len(),
                words.len(),
                "a branch among instructions of two words"
            );
            for (k, &w) in words.iter().enumerate().filter(|(_, w)| own(**w)) {
                let to = (at + 4 * k + 4).wrapping_add_signed(4 * isize::from(w as u16 as i16));
                out[k] = match w >> 16 {
                    0xBF81 => "s_endpgm".to_owned(),
                    0xBF82 => format!("s_branch {to:#x}"),
                    0xBF84 => format!("s_cbranch_scc0 {to:#x}"),
                    _ => format!("s_cbranch_scc1 {to:#x}"),
                };
            }
        }
        out
    }

    fn coordinates(rule: &[String], s: u32, v0: u32, v1: u32) -> Vec<(String, u32)> {
        let value = |op: &str| match op {
            "v0" => v0,
            "v1" => v1,
            "s90" => s,
            _ => panic!("operand {op}"),
        };
        rule.iter()
            .filter(|t| !t.starts_with("s_sub_i32"))
            .map(|t| {
                let (name, ops) = t.split_once(' ').unwrap();
                let ops: Vec<&str> = ops.split(", ").collect();
                let r = match name {
                    "v_lshl_or_b32" => (value(ops[1]) << value(ops[2])) | value(ops[3]),
                    "v_lshlrev_b32" => value(ops[2]) << value(ops[1]),
                    _ => panic!("instruction {t}"),
                };
                (ops[0].to_owned(), r)
            })
            .collect()
    }

    #[test]
    fn the_stores_shift_by_s90() {
        for (fnv, at) in [
            (STD, [0xcc, 0x13dc, 0x1410, 0x145c, 0x14a4]),
            (FULL, [0xcc, 0x366c, 0x36a0, 0x36ec, 0x3734]),
        ] {
            assert!(
                code_rules_for(length(fnv), fnv)
                    .filter(|r| of_the_stores(r.words))
                    .map(|r| r.from)
                    .eq(at)
            );
        }
        assert_eq!(
            text(&rule_words(STD)),
            [
                "s_sub_i32 s90, 2, s6",
                "v_lshl_or_b32 v8, v1, s90, s90",
                "v_lshlrev_b32 v7, s90, v0",
                "v_lshl_or_b32 v3, v1, s90, s90",
                "v_lshl_or_b32 v2, v0, s90, s90",
                "v_lshlrev_b32 v3, s90, v1",
                "v_lshl_or_b32 v2, v0, s90, s90",
                "v_lshlrev_b32 v3, s90, v1",
                "v_lshlrev_b32 v2, s90, v0",
            ]
        );
        assert_eq!(
            text(&rule_words(FULL)),
            [
                "s_sub_i32 s90, 2, s6",
                "v_lshl_or_b32 v12, v1, s90, s90",
                "v_lshlrev_b32 v11, s90, v0",
                "v_lshl_or_b32 v3, v1, s90, s90",
                "v_lshl_or_b32 v2, v0, s90, s90",
                "v_lshlrev_b32 v3, s90, v1",
                "v_lshl_or_b32 v2, v0, s90, s90",
                "v_lshlrev_b32 v3, s90, v1",
                "v_lshlrev_b32 v2, s90, v0",
            ]
        );
    }

    #[test]
    fn a_texel_is_stored_at_its_pixels() {
        for fnv in [STD, FULL] {
            let rule = text(&rule_words(fnv));
            for (x, y) in [(0, 0), (1, 0), (257, 129), (1327, 551), (2655, 1103)] {
                let pairs = |s| -> Vec<(u32, u32)> {
                    let c = coordinates(&rule, s, x, y);
                    assert_eq!(c.len(), 8, "{fnv}: four stores' coordinates");
                    c.chunks(2)
                        .map(|p| {
                            assert!(
                                ["v8", "v12", "v3"].contains(&p[0].0.as_str()),
                                "{fnv}: y in {p:?}"
                            );
                            assert!(
                                ["v7", "v11", "v2"].contains(&p[1].0.as_str()),
                                "{fnv}: x in {p:?}"
                            );
                            (p[1].1, p[0].1)
                        })
                        .collect()
                };
                assert_eq!(
                    pairs(1),
                    [
                        (2 * x, 2 * y + 1),
                        (2 * x + 1, 2 * y + 1),
                        (2 * x + 1, 2 * y),
                        (2 * x, 2 * y)
                    ],
                    "{fnv}: half resolution"
                );
                assert_eq!(pairs(0), [(x, y); 4], "{fnv}: full resolution");
            }
        }
    }

    #[test]
    fn a_group_is_a_tile_and_four_passes() {
        for (fnv, table, early, last) in [(STD, 64, 0x29c, 0x14dc), (FULL, 76, 0x2a8, 0x376c)] {
            let rules = tile_rules(fnv);
            let at: Vec<usize> = rules.iter().map(|r| r.0).collect();
            assert_eq!(at, [0x0, 0x64, 0xf0, early, last], "{fnv}");
            assert_eq!(
                rules[0].1,
                [
                    format!("s_mov_b32 s{table}, s5").as_str(),
                    "s_mov_b32 s5, 0",
                    format!("s_mov_b32 s{}, 0", table + 1).as_str(),
                    "s_mov_b32 s96, s4",
                    "s_mov_b64 s[94:95], exec",
                    "s_mov_b32 s92, s10",
                    "s_mov_b32 s91, 0",
                ],
                "{fnv}"
            );
            assert_eq!(
                rules[1].1,
                [
                    "s_mul_i32 s93, s6, s6",
                    "s_mov_b32 s9, s92",
                    "s_branch 0xc0",
                    "s_add_i32 s91, s91, 1",
                    "s_cmp_lt_u32 s91, s93",
                    "s_cbranch_scc0 0x94",
                    "s_mov_b64 exec, s[94:95]",
                    "v_and_b32 v0, 7, v0",
                    "v_and_b32 v1, 7, v1",
                    "s_mov_b32 s4, s96",
                    "s_mov_b32 s5, 0",
                    "s_branch 0x28",
                    "s_endpgm",
                ],
                "{fnv}"
            );
            assert_eq!(rules[1].0 + 4 * 12, 0x94, "{fnv}");
            assert_eq!(rules[1].0 + 4 * 3, 0x70, "{fnv}");
            assert_eq!(
                rules[2].1,
                [
                    "s_mov_b32 s0, s91",
                    "s_add_i32 s6, s6, -1",
                    "s_lshl_b32 s3, s3, s6",
                    "s_lshl_b32 s2, s2, s6"
                ],
                "{fnv}"
            );
            assert_eq!(rules[3].1, ["s_branch 0x70"], "{fnv}");
            assert_eq!(rules[4].1, ["s_branch 0x70"], "{fnv}");
        }
    }

    #[derive(Default)]
    struct Lane {
        r: std::collections::HashMap<String, u32>,
        scc: bool,
    }

    impl Lane {
        fn get(&self, op: &str) -> u32 {
            match op.parse::<i64>() {
                Ok(n) => n as u32,
                Err(_) => *self
                    .r
                    .get(op)
                    .unwrap_or_else(|| panic!("{op} read before it is written")),
            }
        }

        fn run(&mut self, text: &str) {
            let (name, ops) = text.split_once(' ').unwrap();
            let ops: Vec<&str> = ops.split(", ").collect();
            if name == "s_mov_b64" {
                return;
            }
            let (a, b) = (
                ops.get(1).map(|o| self.get(o)),
                ops.get(2).map(|o| self.get(o)),
            );
            let value = match name {
                "s_mov_b32" => a.unwrap(),
                "s_mul_i32" => a.unwrap().wrapping_mul(b.unwrap()),
                "s_add_i32" | "v_add_nc_u32" => a.unwrap().wrapping_add(b.unwrap()),
                "s_lshl_b32" => a.unwrap() << b.unwrap(),
                "s_and_b32" | "v_and_b32" => a.unwrap() & b.unwrap(),
                "v_lshlrev_b32" => b.unwrap() << a.unwrap(),
                "v_lshrrev_b32" => b.unwrap() >> a.unwrap(),
                "s_cmp_lt_u32" => {
                    self.scc = self.get(ops[0]) < a.unwrap();
                    return;
                }
                _ => panic!("instruction {text}"),
            };
            self.r.insert(ops[0].to_owned(), value);
        }
    }

    #[test]
    fn a_group_filters_its_tile() {
        let title = text(&[
            0xD516_0003,
            0x0000_0103,
            0x8701_0600,
            0x8F01_8301,
            0x3406_0683,
            0x8101_0301,
            0x4A00_0001,
            0x4A06_0602,
            0x4A02_0303,
        ]);
        assert_eq!(
            title,
            [
                "v_lshrrev_b32 v3, v3, s0",
                "s_and_b32 s1, s0, s6",
                "s_lshl_b32 s1, s1, 3",
                "v_lshlrev_b32 v3, 3, v3",
                "s_add_i32 s1, s1, s3",
                "v_add_nc_u32 v0, s1, v0",
                "v_add_nc_u32 v3, s2, v3",
                "v_add_nc_u32 v1, v3, v1",
            ]
        );
        for fnv in [STD, FULL] {
            let rules = tile_rules(fnv);
            let (head, tile, corner) = (&rules[0].1, &rules[1].1, &rules[2].1);
            for (s6, group, (x, y)) in [
                (1u32, 7u32, (40u32, 16u32)),
                (2, 7, (40, 16)),
                (2, 0, (0, 0)),
                (2, 11_453, (1320, 544)),
            ] {
                let mut texels = Vec::new();
                for thread in 0..64u32 {
                    let mut lane = Lane::default();
                    for (reg, value) in [
                        ("s4", 0x1000),
                        ("s5", 0x2000),
                        ("s10", group),
                        ("v0", thread & 7),
                        ("v1", thread >> 3),
                    ] {
                        lane.r.insert(reg.to_owned(), value);
                    }
                    head.iter().for_each(|t| lane.run(t));
                    let mut passes = 0;
                    loop {
                        lane.r.insert("s6".to_owned(), s6);
                        lane.run(&tile[0]);
                        lane.run(&tile[1]);
                        assert_eq!(tile[2], "s_branch 0xc0");
                        assert_eq!(
                            lane.get("s9"),
                            group,
                            "{fnv}: the list's entry is the group's"
                        );
                        for (reg, value) in [("s3", x), ("s2", y), ("v3", s6 - 1)] {
                            lane.r.insert(reg.to_owned(), value);
                        }
                        corner.iter().chain(&title).for_each(|t| lane.run(t));
                        texels.push((lane.get("v0"), lane.get("v1")));
                        passes += 1;
                        assert!(passes <= 4, "filter did not terminate");
                        for reg in ["s4", "s5", "s10"] {
                            lane.r.insert(reg.to_owned(), 0xDEAD_BEEF);
                        }
                        lane.run(&tile[3]);
                        lane.run(&tile[4]);
                        assert_eq!(tile[5], "s_cbranch_scc0 0x94");
                        if !lane.scc {
                            assert_eq!(tile[12], "s_endpgm");
                            break;
                        }
                        tile[6..11].iter().for_each(|t| lane.run(t));
                        assert_eq!(tile[11], "s_branch 0x28");
                        assert_eq!(
                            (lane.get("v0"), lane.get("v1")),
                            (thread & 7, thread >> 3),
                            "{fnv}: the thread again"
                        );
                        assert_eq!(
                            (lane.get("s4"), lane.get("s5")),
                            (0x1000, 0),
                            "{fnv}: the head's"
                        );
                    }
                    assert_eq!(passes, s6 * s6, "{fnv}: passes");
                }
                let side = 8 * s6;
                let (x0, y0) = (x << (s6 - 1), y << (s6 - 1));
                let mut want: Vec<(u32, u32)> = (0..side)
                    .flat_map(|j| (0..side).map(move |i| (x0 + i, y0 + j)))
                    .collect();
                want.sort_unstable();
                texels.sort_unstable();
                assert_eq!(
                    texels, want,
                    "{fnv}: s6 {s6}, group {group}, corner ({x}, {y})"
                );
            }
        }
    }
}
