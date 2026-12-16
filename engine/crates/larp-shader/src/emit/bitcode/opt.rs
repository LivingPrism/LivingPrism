//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Float algebra and
//! contraction require fast math. The other transformations are exact.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, and identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value) give their operand.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a register read as a float again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the opposite
//!   comparison). The lowering branches on a lane's condition and then
//!   guards each instruction behind the branch with the same condition.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which). Adjacent raw dword reads can share one masked load
//!   when their byte addresses are provably consecutive.
//! - [`FIXED`]: a read of a buffer the program cannot change gives the
//!   result of the same read in a block above it (one every path to it has
//!   run), as a value without an effect does: in a program that stores to
//!   no buffer, every buffer read; in any program, the reads of the host's
//!   own tables (the lists of view slots, the views' shifts and strides).
//!   The handles and bounds made from a slot so read are then one value
//!   for [`REUSE`]. Draw-invariant table reads and heap handles can also
//!   come from a common dominator outside the loop. A program can hold a
//!   writable view of memory its read-only views lie in (one of the whole
//!   graphics heap, where its constants are).
//! - [`INT_RANGE`]: redundant unsigned address clamps and masks are removed
//!   using integer bounds, and chains of integer casts collapse to one cast.
//! - [`IDIOMS`]: native bitfield and floating-point idioms, including
//!   keeping float bits in their original type through register joins.
//! - [`GUARDS`]: an ALU result used only on one side of a select does not
//!   need to preserve its inputs for lanes on the other side.
//! - [`WIDE`]: contiguous raw SRV loads within a write-free region coalesce
//!   into wide vector loads (up to 4 dwords), and 176-byte interval scan loops
//!   rewrite into Wave32 cooperative ballot scans.
//! - [`DOM_LOADS`]: raw SRV loads are reused across dominated blocks while
//!   every path between them preserves memory.
//!
//! Which passes run is `emit::shader_opt()` (`LARP_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use super::{
    Attr, Bin, Cast, Const, Func, FxHashMap, FxHasher, Inst, MdDef, Module, Op, Term, Ty, TypeDef,
    V, for_each_operand, pred, successors,
};
use crate::emit::shader::{
    CONSTANTS_REACH, ROOT_CBV_SPACE, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_STRIDES_COUNT,
    SLOT_TABLES, USER_DATA_SPACE,
};

mod flow;

/// Dead-code elimination.
pub const DEAD: u32 = 1;

/// Which zero tests a `legacy_mul` select needs ([`Module::legacy_mul_guard`]).
enum LegacyGuard {
    /// Every test it has.
    Keep,
    /// None: the select is the product.
    Product,
    /// Only this one (a test of one factor).
    Only(V),
}
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// Reuse and coalesce reads within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// Reuse immutable reads and place draw-invariant descriptor computations.
pub const FIXED: u32 = 64;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// Intra-block Wave32 dead / redundant `dx.op.barrier` elimination
/// (`LARP_W32_BARRIER_OPT`, NVIDIA Wave32 only): drops covered adjacent barriers,
/// read-after-read TGSM-only `barrier(9)` between LDS loads, and dead trailing
/// TGSM-only `barrier(9)` before `Term::Ret`.
/// Not a public `LARP_SHADER_OPT` bit: only the host-gated switch may add it.
pub const W34_BARRIERS: u32 = 1 << 22;
/// Unsigned address bounds and integer cast chains.
pub const INT_RANGE: u32 = 128;
/// Gate pure select-only cones behind `WaveActiveAnyTrue` branches in
/// non-pixel shaders (`emit/bitcode/gates.rs`, `LARP_SKIP_GATES`).
/// Run by `Shader::finish` (which knows shader stage), never on pixel shaders.
pub const GATES: u32 = 512;
/// Native bitfield, float classification, register join, lane and quad idioms.
pub const IDIOMS: u32 = 1024;
/// Eliminate redundant per-lane register selects by tracing guarded uses.
pub const GUARDS: u32 = 2048;
/// Coalesce contiguous raw SRV loads within a block/memory region and
/// rewrite cooperative interval scans.
pub const WIDE: u32 = 4096;
/// Reuse read-only SRV buffer/texture loads across blocks dominated by the
/// original load, while every path preserves the corresponding memory domain.
pub const DOM_LOADS: u32 = 8192;
/// Pure-ALU small diamond/triangle if-conversion (`<= 6` ops & `<= 6` phis -> branchless `select`).
pub const FLAT: u32 = 1 << 14;
/// Identical-target branch folding (`CondBr(c, t, t)`) and single-predecessor pure block chaining.
pub const CHAIN: u32 = 1 << 15;
/// CFG diamond flattening & block chaining (`LARP_CFG_FLOW_OPT`, default ON).
pub const FLOW: u32 = FLAT | CHAIN;
/// The passes over the module.
pub const MODULE: u32 =
    DEAD | FOLD | REUSE | FACTS | LOADS | FIXED | INT_RANGE | IDIOMS | GUARDS | WIDE | DOM_LOADS;
/// Every pass.
pub const ALL: u32 = MODULE | FIRST | GATES;

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A rasterizer ordered view.
    pub rovs: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
    /// SM 6.2 native 16-bit (`half` or `i16`) surviving result or operand.
    pub native_16bit: bool,
}

/// What makes two instructions without an effect the same value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Bin(u8, V, V),
    Cast(u8, Ty, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    Gep(Ty, V, Vec<V>),
    Load(V),
}

const EMPTY_SLOT: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoistCallKind {
    Never,
    UnaryCheck,
    HeapHandle,
    UniformWaveFirstLane,
    HeaderOnlyFree,
    HeaderOnly,
    PureAlu,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallDemandKind {
    Propagates,
    UnaryCheck,
    LaneLocal,
    CrossLane,
}

#[inline]
fn dom_lca(idom: &[usize], depth: &[usize], mut a: usize, mut b: usize) -> usize {
    if a == usize::MAX {
        return b;
    }
    if b == usize::MAX || a == b {
        return a;
    }
    if a == 0 || b == 0 {
        return 0;
    }
    while depth[a] > depth[b] {
        a = idom[a];
    }
    while depth[b] > depth[a] {
        b = idom[b];
    }
    while a != b {
        a = idom[a];
        b = idom[b];
    }
    a
}

#[inline]
fn record_dom(use_dom: &mut [usize], idom: &[usize], depth: &[usize], operand: V, blk: usize) {
    if let V::Inst(i) = operand {
        let cur = use_dom[i as usize];
        use_dom[i as usize] = dom_lca(idom, depth, cur, blk);
    }
}

/// Conservative cap on distinct non-free live-in SSA values crossing into a
/// natural loop after LICM. Hoisting instructions whose net live-in delta is
/// `<= 0` (or zero-VGPR metadata like bitcasts/handles) is always permitted;
/// instructions that would push a loop above this live-in threshold stay inside
/// the loop to protect wave occupancy and avoid VGPR spills on AMD & NVIDIA.
const MAX_LOOP_LIVE_INS: usize = 24;

/// Result of looking up (and inserting on miss) an instruction in [`InstSet`].
#[derive(Debug)]
enum Lookup {
    /// Identical earlier instruction already present in the set.
    Hit(V),
    /// Newly inserted with this hash (pass `(hash, inst_idx)` to [`InstSet::remove`]).
    Inserted(u64),
    /// Instruction kind is not value-numbered (Phi, Store, AtomicRmw, CmpXchg).
    Unkeyable,
}

/// Read-only view of a [`Module`]'s tables needed for zero-allocation value-numbering
/// hashing and equality in [`InstSet`], matching [`Module::key_of`].
struct KeyCtx<'a> {
    insts: &'a [Inst],
    types: &'a [TypeDef],
    funcs: &'a [Func],
    consts: &'a [(Ty, Const)],
    fast_fp: bool,
}

impl KeyCtx<'_> {
    #[inline]
    fn bin_commutes(&self, op: Bin, ty: Ty) -> bool {
        matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
            && (matches!(self.types[ty.0 as usize], TypeDef::Int(_))
                || (self.fast_fp && matches!(self.types[ty.0 as usize], TypeDef::Float)))
    }

    #[inline]
    fn call_commutes(&self, f: u32, args: &[V]) -> bool {
        if args.len() < 3 {
            return false;
        }
        let opcode = match args[0] {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Int(x) => Some(x),
                _ => None,
            },
            _ => None,
        };
        let name = self.funcs[f as usize].name.as_str();
        matches!(
            (name, args.len(), opcode),
            ("dx.op.binary.i32", 3, Some(37..=40)) | ("dx.op.tertiary.i32", 4, Some(48 | 49))
        ) || (self.fast_fp
            && matches!(
                (name, args.len(), opcode),
                ("dx.op.binary.f32", 3, Some(35 | 36)) | ("dx.op.tertiary.f32", 4, Some(46))
            ))
    }
}

/// Open-addressed hash set of instruction indices (`u32`) keyed by structural
/// value-numbering equality over `insts` and `types`, with backward-shift
/// deletion (zero tombstones, zero `Key`/`Vec<V>` heap allocations).
#[derive(Default)]
struct InstSet {
    slots: Vec<(u64, u32)>,
    len: usize,
}

#[inline]
fn inst_key_hash(ctx: &KeyCtx<'_>, i: u32) -> Option<u64> {
    let inst = &ctx.insts[i as usize];
    let mut h = FxHasher::default();
    match &inst.op {
        Op::Bin(op, a, b) => {
            let commutes = ctx.bin_commutes(*op, inst.ty);
            let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
            h.add(0);
            h.add(u64::from(*op as u8));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Cast(op, v) => {
            h.add(1);
            h.add(u64::from(*op as u8));
            h.add(u64::from(inst.ty.0));
            v.hash(&mut h);
        }
        Op::Cmp(p, a, b) => {
            h.add(2);
            h.add(u64::from(*p));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Select(c, t, f) => {
            h.add(3);
            c.hash(&mut h);
            t.hash(&mut h);
            f.hash(&mut h);
        }
        Op::Extract(a, n) => {
            h.add(4);
            a.hash(&mut h);
            h.add(u64::from(*n));
        }
        Op::Call(f, args) => {
            h.add(5);
            h.add(u64::from(*f));
            h.add(args.len() as u64);
            if ctx.call_commutes(*f, args) && args[2] < args[1] {
                args[0].hash(&mut h);
                args[2].hash(&mut h);
                args[1].hash(&mut h);
                for a in &args[3..] {
                    a.hash(&mut h);
                }
            } else {
                for a in args {
                    a.hash(&mut h);
                }
            }
        }
        Op::Gep(ty, p, idx) => {
            h.add(6);
            h.add(u64::from(ty.0));
            p.hash(&mut h);
            h.add(idx.len() as u64);
            for x in idx {
                x.hash(&mut h);
            }
        }
        Op::Load(p) => {
            h.add(7);
            p.hash(&mut h);
        }
        _ => return None,
    }
    Some(h.finish())
}

#[inline]
fn inst_key_eq(ctx: &KeyCtx<'_>, a_idx: u32, b_idx: u32) -> bool {
    let ia = &ctx.insts[a_idx as usize];
    let ib = &ctx.insts[b_idx as usize];
    match (&ia.op, &ib.op) {
        (Op::Bin(op1, x1, y1), Op::Bin(op2, x2, y2)) => {
            if op1 != op2 {
                return false;
            }
            let c1 = ctx.bin_commutes(*op1, ia.ty);
            let c2 = ctx.bin_commutes(*op2, ib.ty);
            let (x1, y1) = if c1 && y1 < x1 { (*y1, *x1) } else { (*x1, *y1) };
            let (x2, y2) = if c2 && y2 < x2 { (*y2, *x2) } else { (*x2, *y2) };
            x1 == x2 && y1 == y2
        }
        (Op::Cast(op1, v1), Op::Cast(op2, v2)) => op1 == op2 && ia.ty == ib.ty && v1 == v2,
        (Op::Cmp(p1, x1, y1), Op::Cmp(p2, x2, y2)) => p1 == p2 && x1 == x2 && y1 == y2,
        (Op::Select(c1, t1, f1), Op::Select(c2, t2, f2)) => c1 == c2 && t1 == t2 && f1 == f2,
        (Op::Extract(x1, n1), Op::Extract(x2, n2)) => x1 == x2 && n1 == n2,
        (Op::Call(f1, args1), Op::Call(f2, args2)) => {
            if f1 != f2 || args1.len() != args2.len() {
                return false;
            }
            if ctx.call_commutes(*f1, args1) {
                let (a1, b1) = if args1[2] < args1[1] {
                    (args1[2], args1[1])
                } else {
                    (args1[1], args1[2])
                };
                let (a2, b2) = if args2[2] < args2[1] {
                    (args2[2], args2[1])
                } else {
                    (args2[1], args2[2])
                };
                args1[0] == args2[0] && a1 == a2 && b1 == b2 && args1[3..] == args2[3..]
            } else {
                args1 == args2
            }
        }
        (Op::Gep(ty1, p1, idx1), Op::Gep(ty2, p2, idx2)) => {
            ty1 == ty2 && p1 == p2 && idx1 == idx2
        }
        (Op::Load(p1), Op::Load(p2)) => p1 == p2,
        _ => false,
    }
}

impl InstSet {
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(16);
        let mask = new_cap - 1;
        let mut next = vec![(0u64, EMPTY_SLOT); new_cap];
        for &(h, cur) in &self.slots {
            if cur == EMPTY_SLOT {
                continue;
            }
            let mut idx = (h as usize) & mask;
            while next[idx].1 != EMPTY_SLOT {
                idx = (idx + 1) & mask;
            }
            next[idx] = (h, cur);
        }
        self.slots = next;
    }

    fn get_or_insert(&mut self, ctx: &KeyCtx<'_>, i: u32) -> Lookup {
        let Some(hash) = inst_key_hash(ctx, i) else {
            return Lookup::Unkeyable;
        };
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let mut idx = (hash as usize) & mask;
            loop {
                let (h, cur) = self.slots[idx];
                if cur == EMPTY_SLOT {
                    if (self.len + 1) * 10 < self.slots.len() * 7 {
                        self.slots[idx] = (hash, i);
                        self.len += 1;
                        return Lookup::Inserted(hash);
                    }
                    break;
                }
                if h == hash && inst_key_eq(ctx, cur, i) {
                    return Lookup::Hit(V::Inst(cur));
                }
                idx = (idx + 1) & mask;
            }
        }
        self.grow();
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        while self.slots[idx].1 != EMPTY_SLOT {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = (hash, i);
        self.len += 1;
        Lookup::Inserted(hash)
    }

    fn remove(&mut self, hash: u64, i: u32) {
        if self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let cur = self.slots[idx].1;
            debug_assert_ne!(cur, EMPTY_SLOT, "InstSet::remove of absent entry");
            if cur == EMPTY_SLOT {
                return;
            }
            if cur == i {
                break;
            }
            idx = (idx + 1) & mask;
        }
        let mut hole = idx;
        let mut next = (hole + 1) & mask;
        loop {
            let (h, cur) = self.slots[next];
            if cur == EMPTY_SLOT {
                break;
            }
            let ideal = (h as usize) & mask;
            let dist_hole = hole.wrapping_sub(ideal) & mask;
            let dist_next = next.wrapping_sub(ideal) & mask;
            if dist_hole < dist_next {
                self.slots[hole] = (h, cur);
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.slots[hole] = (0, EMPTY_SLOT);
        self.len -= 1;
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill((0, EMPTY_SLOT));
            self.len = 0;
        }
    }
}

/// Precomputed per-function flags for [`Module::merge`]'s [`FIXED`] pass so
/// instruction loops compare integer IDs instead of matching `dx.op.` strings.
struct FixedFuncs {
    buf_load: Vec<bool>,
    annotate: Option<u32>,
    binding: Option<u32>,
}

/// Memory domain of an `Effect::Reads` instruction for separated invalidation
/// under [`crate::emit::opt_split_effects_enabled`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadDomain {
    /// Global buffer reads (`rawBufferLoad`, `bufferLoad`).
    Buffer,
    /// Texture reads (`textureLoad`, `sample*`, `textureGather*`).
    Texture,
    /// Thread-group shared memory (`addrspace(3)` LDS `Op::Load`).
    Lds,
    /// Unknown or cross-domain memory reads (invalidated on any write).
    Other,
}

/// Per-function classification for cross-block [`DOM_LOADS`] CSE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DomLoadKind {
    None,
    RawBufferLoad,
    BufferLoad,
    TextureLoad,
    SampleLevel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawLoadTy {
    None,
    I32,
    F32,
    Other,
}

/// Per-module function metadata and reusable scratch buffers shared across
/// rounds of [`Module::merge`] inside [`Module::optimise`], eliminating
/// repeated `dx.op.` string lookups and per-round heap reallocations.
struct MergeCache {
    create_handle_from_heap_fn: Option<u32>,
    annotate_fn: Option<u32>,
    wave_rlf_i32_fn: Option<u32>,
    raw_buf_load_ty: Vec<RawLoadTy>,
    dom_load_kind: Vec<DomLoadKind>,
    read_domain: Vec<ReadDomain>,
    is_buf_store_fn: Vec<bool>,
    is_tex_store_fn: Vec<bool>,
    has_raw_load: bool,
    has_dom_buf_load: bool,
    has_dom_tex_load: bool,
    has_buf_store_fn: bool,
    has_tex_store_fn: bool,
    fixed_funcs: FixedFuncs,
    index_kinds: Vec<u8>,
    buf_region_entry: Vec<usize>,
    buf_region_exit: Vec<usize>,
    tex_region_entry: Vec<usize>,
    tex_region_exit: Vec<usize>,
    raw_load_unsafe_narrow: Vec<bool>,
    repl: Vec<Option<V>>,
    cross_raw: Vec<Option<(u32, bool)>>,
    known_dom_loads: FxHashMap<(usize, u32, Vec<V>), V>,
    dom_loads_undo: Vec<(usize, u32, Vec<V>)>,
    known_dom_raw: FxHashMap<(usize, u32, V, V, V), (u8, u32, bool)>,
    dom_raw_undo: Vec<((usize, u32, V, V, V), Option<(u8, u32, bool)>)>,
    known_raw: FxHashMap<(u32, V, V, V), (u8, u32, bool)>,
    known_raw_undo: Vec<((u32, V, V, V), Option<(u8, u32, bool)>)>,
    read_raw: FxHashMap<(u32, V, V, V), (u8, u32, bool)>,
    joins: FxHashMap<Vec<(usize, V)>, V>,
}

impl MergeCache {
    fn new(m: &Module) -> Self {
        let mut cache = Self {
            create_handle_from_heap_fn: None,
            annotate_fn: None,
            wave_rlf_i32_fn: None,
            raw_buf_load_ty: Vec::with_capacity(m.funcs.len()),
            dom_load_kind: Vec::with_capacity(m.funcs.len()),
            read_domain: Vec::with_capacity(m.funcs.len()),
            is_buf_store_fn: Vec::with_capacity(m.funcs.len()),
            is_tex_store_fn: Vec::with_capacity(m.funcs.len()),
            has_raw_load: false,
            has_dom_buf_load: false,
            has_dom_tex_load: false,
            has_buf_store_fn: false,
            has_tex_store_fn: false,
            fixed_funcs: FixedFuncs {
                buf_load: Vec::with_capacity(m.funcs.len()),
                annotate: None,
                binding: None,
            },
            index_kinds: Vec::new(),
            buf_region_entry: Vec::new(),
            buf_region_exit: Vec::new(),
            tex_region_entry: Vec::new(),
            tex_region_exit: Vec::new(),
            raw_load_unsafe_narrow: Vec::new(),
            repl: Vec::new(),
            cross_raw: Vec::new(),
            known_dom_loads: FxHashMap::default(),
            dom_loads_undo: Vec::new(),
            known_dom_raw: FxHashMap::default(),
            dom_raw_undo: Vec::new(),
            known_raw: FxHashMap::default(),
            known_raw_undo: Vec::new(),
            read_raw: FxHashMap::default(),
            joins: FxHashMap::default(),
        };
        cache.sync_funcs(m);
        cache
    }

    fn sync_funcs(&mut self, m: &Module) {
        let start = self.raw_buf_load_ty.len();
        if start == m.funcs.len() {
            return;
        }
        let mut has_dom_buf_fn = self
            .dom_load_kind
            .iter()
            .any(|&k| matches!(k, DomLoadKind::RawBufferLoad | DomLoadKind::BufferLoad));
        let mut has_dom_tex_fn = self
            .dom_load_kind
            .iter()
            .any(|&k| matches!(k, DomLoadKind::TextureLoad | DomLoadKind::SampleLevel));
        for (idx, f) in m.funcs.iter().enumerate().skip(start) {
            let name = f.name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            let raw_ty = match name {
                "dx.op.rawBufferLoad.i32" => RawLoadTy::I32,
                "dx.op.rawBufferLoad.f32" => RawLoadTy::F32,
                _ if short.starts_with("rawBufferLoad.") => RawLoadTy::Other,
                _ => RawLoadTy::None,
            };
            let is_raw = raw_ty != RawLoadTy::None;
            let is_buf = short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad");
            let dom_kind = if name.starts_with("dx.op.rawBufferLoad.") {
                DomLoadKind::RawBufferLoad
            } else if name.starts_with("dx.op.bufferLoad.") {
                DomLoadKind::BufferLoad
            } else if name.starts_with("dx.op.textureLoad.") {
                DomLoadKind::TextureLoad
            } else if name.starts_with("dx.op.sampleLevel.") {
                DomLoadKind::SampleLevel
            } else {
                DomLoadKind::None
            };
            let domain = if short.starts_with("rawBufferLoad.") || short.starts_with("bufferLoad.")
            {
                ReadDomain::Buffer
            } else if short.starts_with("textureLoad.")
                || short.starts_with("sample")
                || short.starts_with("textureGather")
            {
                ReadDomain::Texture
            } else {
                ReadDomain::Other
            };
            let is_store = short.starts_with("bufferStore")
                || short.starts_with("rawBufferStore")
                || short.starts_with("atomic");
            let is_tex_store = short.starts_with("textureStore");
            self.has_raw_load |= is_raw;
            has_dom_buf_fn |= matches!(
                dom_kind,
                DomLoadKind::RawBufferLoad | DomLoadKind::BufferLoad
            );
            has_dom_tex_fn |= matches!(
                dom_kind,
                DomLoadKind::TextureLoad | DomLoadKind::SampleLevel
            );
            self.has_buf_store_fn |= is_store;
            self.has_tex_store_fn |= is_tex_store;
            self.raw_buf_load_ty.push(raw_ty);
            self.dom_load_kind.push(dom_kind);
            self.read_domain.push(domain);
            self.fixed_funcs.buf_load.push(is_buf);
            self.is_buf_store_fn.push(is_store);
            self.is_tex_store_fn.push(is_tex_store);
            if name == "dx.op.createHandleFromHeap" {
                self.create_handle_from_heap_fn = Some(idx as u32);
            } else if name == "dx.op.annotateHandle" {
                self.annotate_fn = Some(idx as u32);
                self.fixed_funcs.annotate = Some(idx as u32);
            } else if name == "dx.op.createHandleFromBinding" {
                self.fixed_funcs.binding = Some(idx as u32);
            } else if name == "dx.op.waveReadLaneFirst.i32" {
                self.wave_rlf_i32_fn = Some(idx as u32);
            }
        }
        self.has_dom_buf_load = self.annotate_fn.is_some() && has_dom_buf_fn;
        self.has_dom_tex_load = self.annotate_fn.is_some() && has_dom_tex_fn;
    }
}

/// Whether a constant `i32` payload can safely be retyped to `f32` without quieting
/// a signaling NaN bit pattern (or failing on a non-`Int`/non-`Undef` constant).
fn is_safe_float_bit_const(c: &Const) -> bool {
    match *c {
        Const::Int(bits) => {
            let b32 = bits as u32;
            !((b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0)
        }
        Const::Undef => true,
        _ => false,
    }
}

/// Whether a constant `i16` payload can safely be retyped to `half` without
/// quieting a signaling NaN bit pattern.
fn is_safe_half_bit_const(b16: u16) -> bool {
    !((b16 & 0x7E00) == 0x7C00 && (b16 & 0x01FF) != 0)
}

/// Precomputed per-function category for [`Module::usage`].
#[derive(Clone, Copy)]
enum UsageCall {
    Other,
    Wave,
    Heap,
    Annotate,
    Atomic64,
    TypedLoad,
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.
struct Tree {
    order: Vec<usize>,
    children: Vec<Vec<usize>>,
    /// Per block: the reached blocks that branch to it, once per edge.
    preds: Vec<Vec<usize>>,
    idom: Vec<usize>,
    depth: Vec<usize>,
}

impl Tree {
    fn common(&self, mut a: usize, mut b: usize) -> usize {
        while a != b {
            if self.depth[a] >= self.depth[b] {
                a = self.idom[a];
            } else {
                b = self.idom[b];
            }
        }
        a
    }

    /// The block dominating a natural loop from outside, for each member
    /// of that loop. If loops nest, use the outermost one.
    fn loop_preheaders(&self) -> Vec<Option<usize>> {
        let mut headers = vec![None::<usize>; self.preds.len()];
        let mut seen = vec![usize::MAX; self.preds.len()];
        for &header in &self.order[1..] {
            let mut stack = Vec::new();
            for &tail in &self.preds[header] {
                if self.common(header, tail) == header {
                    stack.push(tail);
                }
            }
            if stack.is_empty() {
                continue;
            }
            stack.push(header);
            while let Some(b) = stack.pop() {
                if seen[b] == header {
                    continue;
                }
                seen[b] = header;
                if headers[b].is_none_or(|old| self.depth[header] < self.depth[old]) {
                    headers[b] = Some(header);
                }
                if b != header {
                    stack.extend(&self.preds[b]);
                }
            }
        }
        headers
            .into_iter()
            .map(|h| h.map(|h| self.idom[h]))
            .collect()
    }
}

struct RawRead {
    inst: u32,
    func: u32,
    handle: V,
    align: V,
    terms: Vec<V>,
    offset: u32,
    width: u32,
}

struct RawStore {
    pos: usize,
    inst: u32,
    func: u32,
    is_float: bool,
    handle: V,
    addr: V,
    terms: Vec<V>,
    base_const: u32,
    offset: u32,
    width: u32,
    vals: [V; 4],
    orig_align: u32,
}

/// A value number for a draw-invariant expression.
struct DescriptorValue {
    inst: u32,
    common: usize,
    move_to: Option<usize>,
    across_blocks: bool,
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

type FxHashSet<K> = std::collections::HashSet<K, std::hash::BuildHasherDefault<FxHasher>>;

/// What holds in the block being walked: values that are a known bit there
/// (direct-indexed by instruction ID: `0 = unknown, 1 = false, 2 = true`), and
/// comparisons (by their operands) with a known outcome, backed by flat undo
/// stacks to avoid per-block heap allocations during the dominator-tree walk.
struct Facts {
    bits: Vec<u8>,
    bits_undo: Vec<u32>,
    compares: FxHashMap<(u8, V, V), bool>,
    compares_undo: Vec<(u8, V, V)>,
    or_pairs: FxHashSet<(V, V)>,
    or_pairs_undo: Vec<(V, V)>,
}

impl Facts {
    fn new(num_insts: usize) -> Self {
        Self {
            bits: vec![0; num_insts],
            bits_undo: Vec::new(),
            compares: FxHashMap::default(),
            compares_undo: Vec::new(),
            or_pairs: FxHashSet::default(),
            or_pairs_undo: Vec::new(),
        }
    }

    fn pair_key(a: V, b: V) -> (V, V) {
        if a <= b { (a, b) } else { (b, a) }
    }

    fn record_or_pair(&mut self, a: V, b: V) {
        if a == b {
            return;
        }
        let key = Self::pair_key(a, b);
        if self.or_pairs.insert(key) {
            self.or_pairs_undo.push(key);
        }
    }

    fn has_or_pair(&self, a: V, b: V) -> bool {
        self.or_pairs.contains(&Self::pair_key(a, b))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Demand {
    #[default]
    Unused,
    When(V, bool),
    Always,
}

impl Demand {
    fn record(self, demands: &mut [Self], operand: V) {
        if let V::Inst(i) = operand {
            let previous = &mut demands[i as usize];
            if *previous == Self::Unused {
                *previous = self;
            } else if *previous != self && self != Self::Unused {
                *previous = Self::Always;
            }
        }
    }
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

/// `x` of `bits` bits as a signed number.
fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

/// What `v` stands for after the replacements so far.
fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// What a call or instruction does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer, texture, and LDS reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Writes to thread-group shared memory (`addrspace(3)` LDS:
    /// `Op::Store`, `Op::AtomicRmw`, `Op::CmpXchg`): invalidates LDS reads,
    /// not global buffer SRV or texture reads.
    WritesLds,
    /// Writes to texture UAVs (`dx.op.textureStore*`): invalidates texture
    /// reads, not global buffer SRV or LDS reads.
    WritesTex,
    /// Global buffer UAV writes, UAV atomics, outputs, discards, or unknown
    /// side effects: always kept; invalidates buffer and texture reads.
    WritesMem,
    /// Full synchronization barrier (`dx.op.barrier` / `Attr::NoDuplicate`):
    /// invalidates ALL memory regions (LDS, texture, and global buffer).
    Barrier,
}

impl Effect {
    /// Whether this instruction has a side effect and must never be DCE'd.
    #[inline]
    pub(super) fn is_write(self) -> bool {
        matches!(
            self,
            Self::WritesLds | Self::WritesTex | Self::WritesMem | Self::Barrier
        )
    }

    /// Whether this effect invalidates global buffer reads (`rawBufferLoad`/`bufferLoad`).
    #[inline]
    pub(super) fn writes_buf(self, split_effects: bool) -> bool {
        if split_effects {
            matches!(self, Self::WritesMem | Self::Barrier)
        } else {
            self.is_write()
        }
    }

    /// Whether this effect invalidates texture reads (`textureLoad`/`sample*`/`textureGather*`).
    #[inline]
    pub(super) fn writes_tex(self, split_effects: bool) -> bool {
        if split_effects {
            matches!(self, Self::WritesTex | Self::WritesMem | Self::Barrier)
        } else {
            self.is_write()
        }
    }

    /// Whether this effect invalidates LDS (`addrspace(3)`) reads.
    #[inline]
    pub(super) fn writes_lds(self, split_effects: bool) -> bool {
        if split_effects {
            matches!(self, Self::WritesLds | Self::Barrier)
        } else {
            self.is_write()
        }
    }
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer or resize a resource.
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy") || name.starts_with("getDimensions") =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        Some(Attr::NoDuplicate) => Effect::Barrier,
        _ if name == "barrier" => Effect::Barrier,
        _ if name.starts_with("textureStore") => Effect::WritesTex,
        _ => Effect::WritesMem,
    }
}

/// Root address space of a pointer operand traced through `Op::Gep` chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PtrRoot {
    /// Initialized constant table global (immutable).
    ConstGlobal,
    /// Thread-group shared memory global (`space == 3`, LDS/TGSM).
    SharedGlobal,
    /// Any other pointer (conservative).
    Unknown,
}

/// Intra-block `dx.op.barrier(mode)` state machine for [`W34_BARRIERS`]:
/// 1. Adjacent covered barrier: `B1(m1) -> [Effect::Pure*] -> B2(m2)` with
///    `(m2 & m1) == m2` drops `B2`.
/// 2. After a covering group+TGSM anchor, a second group+TGSM sync between
///    LDS reads is redundant before another covering sync or return. At return
///    the second sync may also precede pure shader-stage output sinks (never
///    UAV/buffer/texture stores, which can interact across waves).
/// 3. Without an anchor, a group sync (mode 1 or 9) is dead only if no
///    potentially mutable memory access or output follows it before return.
#[derive(Default)]
struct BarrierState {
    adj: Option<u64>,
    rar: RarState,
    dead_tail: Option<usize>,
}

#[derive(Default, Clone, Copy)]
enum RarState {
    #[default]
    None,
    AfterAnchor {
        anchor_mode: u64,
        saw_lds_load: bool,
    },
    AfterMid {
        anchor_mode: u64,
        mid_mode: u64,
        mid_pos: usize,
        saw_lds_load: bool,
    },
    TailBeforeRet {
        mid_pos: usize,
    },
}

impl BarrierState {
    fn reset(&mut self) {
        self.adj = None;
        self.rar = RarState::None;
        self.dead_tail = None;
    }

    fn is_group_tgsm_only(mode: u64) -> bool {
        (mode & 1) != 0 && (mode & !(1 | 8)) == 0
    }

    fn on_load(&mut self, root: PtrRoot) {
        self.adj = None;
        match root {
            PtrRoot::ConstGlobal => {}
            PtrRoot::SharedGlobal => {
                self.dead_tail = None;
                match &mut self.rar {
                    RarState::AfterAnchor { saw_lds_load, .. }
                    | RarState::AfterMid { saw_lds_load, .. } => *saw_lds_load = true,
                    RarState::TailBeforeRet { .. } | RarState::None => {}
                }
            }
            PtrRoot::Unknown => self.reset(),
        }
    }

    fn on_non_lds_sink_store(&mut self) {
        self.adj = None;
        // SyncThreadGroup can order this store against a different wave's
        // access even in a predecessor block. Only an anchor can cover that.
        self.dead_tail = None;
        self.rar = match self.rar {
            RarState::AfterMid { mid_mode, mid_pos, .. }
                if Self::is_group_tgsm_only(mid_mode) =>
            {
                RarState::TailBeforeRet { mid_pos }
            }
            RarState::TailBeforeRet { mid_pos } => RarState::TailBeforeRet { mid_pos },
            _ => RarState::None,
        };
    }
}

impl Module {
    /// Native Windows AMD (`skip_heap_umin_clamp_enabled`, upstream `larpcity/larp#5509`):
    /// bounded descriptor-heap buffer views (`createHandleFromHeap`) enforce hardware V#
    /// `num_records`, so the software `umin(..., 0x7fff_ffc0 / 0x07ff_ffff)` offset clamp
    /// emitted by `Shader::op_inner` is redundant on heap handles. Unbounded root
    /// descriptors (`createHandleFromBinding`) and `cbufferLoadLegacy` always keep their
    /// clamp. Peeling one clamp level before optimisation also lets `WIDE` / `LOADS`
    /// coalesce adjacent heap reads/stores cleanly, while `DEAD` drops the unused `umin`.
    fn strip_heap_umin_clamps(&mut self) {
        let mut rewrites: Vec<(usize, usize, V)> = Vec::new();
        for (idx, inst) in self.insts.iter().enumerate() {
            let Op::Call(f, args) = &inst.op else {
                continue;
            };
            if !self.funcs[*f as usize].name.starts_with("dx.op.") {
                continue;
            }
            let Some((32, opcode)) = args.first().and_then(|&v| self.int_k(v)) else {
                continue;
            };
            let (at, limit) = match opcode {
                139 | 140 | 79 => (2usize, 0x7fff_ffc0u64),
                68 | 69 => (2usize, 0x07ff_ffffu64),
                78 => (3usize, 0x7fff_ffc0u64),
                _ => continue,
            };
            let Some(&handle) = args.get(1) else {
                continue;
            };
            if !self.is_heap_handle(handle) {
                continue;
            }
            let Some(&coord) = args.get(at) else {
                continue;
            };
            if let Some(op) = self.op_of(coord)
                && let Some((inner, k)) = self.umin_limit(op)
                && k == limit
            {
                rewrites.push((idx, at, inner));
            }
        }
        for (idx, at, inner) in rewrites {
            if let Op::Call(_, args) = &mut self.insts[idx].op {
                args[at] = inner;
            }
        }
    }

    /// A repeated count test after a search for a record: `count == 0`
    /// skips the search with "not found" (-1), the join asks whether the
    /// record is -1, and the side that found one tests `count == 0` again.
    /// A record other than -1 proves the search ran, so that second test is
    /// known; folded, as AMD's RDNA 3 compiler took the wrong way at it and
    /// the skinning program dd24ff46af3ae6ee stored nothing (`Shader::finish`,
    /// which names it). Only that branch changes: the skip's edge into the
    /// join stays. Whether a branch was folded.
    pub(crate) fn fold_repeated_count_test(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let dominates = |a: usize, mut b: usize| loop {
            if b == a {
                return true;
            }
            if b == 0 || b == usize::MAX {
                return false;
            }
            b = tree.idom[b];
        };
        let common = |a: usize, b: usize| {
            let mut x = a;
            loop {
                if dominates(x, b) {
                    return x;
                }
                if x == 0 || x == usize::MAX {
                    return 0;
                }
                x = tree.idom[x];
            }
        };
        // `(other, is_equal)` where `test` compares `other` with `k` (32 bits).
        let compare = |m: &Self, test: V, k: u32| {
            let V::Inst(i) = test else { return None };
            let Op::Cmp(p, a, b) = m.insts[i as usize].op else {
                return None;
            };
            if !matches!(p, pred::EQ | pred::NE) {
                return None;
            }
            let k = Some((32, u64::from(k)));
            if m.int_k(a) == k {
                Some((b, p == pred::EQ))
            } else if m.int_k(b) == k {
                Some((a, p == pred::EQ))
            } else {
                None
            }
        };
        let missing = |m: &Self, v: V| m.int_k(v) == Some((32, u64::from(u32::MAX)));
        for &join in &tree.order {
            let Some(Term::CondBr(test, yes, no)) = self.blocks[join].term else {
                continue;
            };
            let Some((V::Inst(phi), equal)) = compare(self, test, u32::MAX) else {
                continue;
            };
            let found = if equal { no } else { yes };
            if yes == no
                || found == 0
                || tree.preds[found][..] != [join]
                || !self.blocks[join].phis.contains(&phi)
            {
                continue;
            }
            let Op::Phi(incoming) = &self.insts[phi as usize].op else {
                continue;
            };
            let preds = &tree.preds[join];
            if !incoming.iter().any(|&(v, _)| missing(self, v))
                || incoming.len() != preds.len()
                || incoming.iter().any(|&(_, from)| !preds.contains(&from))
                || preds
                    .iter()
                    .any(|p| !incoming.iter().any(|(_, from)| from == p))
            {
                continue;
            }
            // Every incoming edge that may give a record lies on the side of
            // one count test that searched: found among its dominators.
            let Some(mut arm) = incoming
                .iter()
                .filter_map(|&(v, from)| (!missing(self, v)).then_some(from))
                .reduce(|a, b| common(a, b))
            else {
                continue;
            };
            while arm != 0 && arm != usize::MAX {
                if let [first] = tree.preds[arm][..]
                    && dominates(first, join)
                    && !dominates(arm, join)
                    && let Some(Term::CondBr(c, t, f)) = self.blocks[first].term
                    && t != f
                    && let Some((V::Inst(_), empty)) = compare(self, c, 0)
                    && arm == (if empty { f } else { t })
                    && let Some((again, t2, f2)) = tree.order.iter().find_map(|&b| match self.blocks[b].term {
                        Some(Term::CondBr(test, t2, f2))
                            if test == c && t2 != f2 && dominates(found, b) =>
                        {
                            Some((b, t2, f2))
                        }
                        _ => None,
                    })
                {
                    let known = self.bool(!empty);
                    self.blocks[again].term = Some(Term::CondBr(known, t2, f2));
                    return true;
                }
                arm = tree.idom[arm];
            }
        }
        false
    }

    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one).
    pub(crate) fn optimise(&mut self, passes: u32) {
        if passes & (FOLD | INT_RANGE) != 0 && crate::emit::skip_heap_umin_clamp_enabled() {
            self.strip_heap_umin_clamps();
        }
        let module_passes = MODULE | W34_BARRIERS;
        let mut merge_cache =
            (passes & (module_passes & !DEAD & !WIDE | GUARDS | REUSE | FIXED) != 0)
                .then(|| MergeCache::new(self));
        if passes & (module_passes & !DEAD & !WIDE) != 0 {
            let cache = merge_cache.as_mut().expect("merge_cache built");
            // Values merged in one round can make two joins the same in
            // the next (a loop's registers that only go round), and a
            // branch that goes one way leaves blocks with one way in.
            for _ in 0..6 {
                let mut changed = self.merge(passes, cache);
                if passes & FOLD != 0 {
                    changed |= self.factor_select_i1();
                    changed |= self.simplify_select_trees();
                    changed |= self.narrow_guarded_selects();
                    changed |= self.prune();
                    changed |= self.branch_on_plain_conditions();
                    let reached = if passes & DEAD != 0 {
                        let effects = self.effects();
                        Some(self.drop_dead_insts(&effects))
                    } else {
                        None
                    };
                    changed |= self.simplify_cfg(reached);
                }
                if passes & WIDE != 0 {
                    changed |= self.coalesce_raw_loads();
                }
                if passes & IDIOMS != 0 {
                    changed |= self.retype_float_phis();
                }
                if passes & REUSE != 0 {
                    changed |= self.hoist_loop_invariant();
                    changed |= self.hoist_heap_handles();
                }
                if passes & FOLD != 0 {
                    changed |= self.fold_uniform_wave_reads();
                    changed |= self.collapse_invariant_wave_waterfalls();
                }
                if passes & (FOLD | WIDE) == (FOLD | WIDE) {
                    changed |= self.rewrite_interval_scan_loops();
                }
                if !changed {
                    break;
                }
            }
        } else if passes & WIDE != 0 {
            self.coalesce_raw_loads();
        }
        if passes & (GUARDS | DEAD) == (GUARDS | DEAD) && !self.blocks.is_empty() {
            self.drop_dead();
            let effects = self.effects();
            if self.remove_guarded_selects(&effects) {
                let cache = merge_cache.as_mut().expect("merge_cache built");
                self.merge(passes, cache);
            }
        }
        if passes & FIXED != 0 && !self.blocks.is_empty() {
            self.place_descriptors();
        }
        if passes & (FIXED | FOLD | DEAD) == (FIXED | FOLD | DEAD) && !self.blocks.is_empty() {
            self.fold_simple_diamonds();
        }
        if passes & (IDIOMS | DEAD) == (IDIOMS | DEAD) {
            self.retype_float_joins();
            if !self.whole_quad.is_empty() {
                self.fold_quad_derivatives();
            }
        }
        if passes & FLOW != 0 && !self.blocks.is_empty() && self.flow(passes) {
            if let Some(cache) = merge_cache.as_mut() {
                for _ in 0..4 {
                    let mut changed = self.merge(passes, cache);
                    if passes & FOLD != 0 {
                        changed |= self.factor_select_i1();
                        changed |= self.simplify_select_trees();
                        changed |= self.narrow_guarded_selects();
                        changed |= self.prune();
                        changed |= self.branch_on_plain_conditions();
                        let reached = if passes & DEAD != 0 {
                            let effects = self.effects();
                            Some(self.drop_dead_insts(&effects))
                        } else {
                            None
                        };
                        changed |= self.simplify_cfg(reached);
                    }
                    if !changed {
                        break;
                    }
                }
            }
            if passes & (IDIOMS | DEAD) == (IDIOMS | DEAD) {
                self.retype_float_joins();
            }
        }
        if self.fast_fp
            && self.allow_fmad_contract
            && passes & (FOLD | DEAD) == (FOLD | DEAD)
        {
            self.contract_non_strict_fmad();
        }
        if passes & (FOLD | DEAD) == (FOLD | DEAD) {
            self.merge_linear_blocks();
        }
        if passes & (LOADS | DEAD) == (LOADS | DEAD) {
            self.elim_dead_stores();
        }
        if passes & LOADS != 0 {
            self.coalesce_raw_reads();
            if crate::emit::coalesce_stores_enabled() {
                self.coalesce_raw_stores();
            }
        }
        if passes & GUARDS != 0 && passes & (REUSE | FIXED) != 0 {
            // Retyping and widening can expose matches after the first walk.
            let cache = merge_cache.as_mut().expect("merge_cache built");
            self.merge(passes & (REUSE | FIXED), cache);
        }
        if passes & (LOADS | DEAD) == (LOADS | DEAD) {
            self.narrow_raw_loads();
        }
        if passes & (LOADS | WIDE) != 0 && crate::emit::promote_raw_align_enabled() {
            self.promote_raw_buffer_alignment();
        }
        if passes & IDIOMS != 0 {
            self.fold_bfi();
        }
        if passes & DEAD != 0 {
            self.drop_dead();
            self.dedup_barriers();
        } else if passes & (FOLD | INT_RANGE | FIXED | LOADS | IDIOMS | WIDE | DOM_LOADS) != 0 {
            // Folding can remove the last call to an intrinsic. Its unused
            // declaration is invalid even when instruction DCE is disabled.
            self.drop_unused_functions();
        }
    }

    /// Returns the constant fence bitmask of a `dx.op.barrier` (opcode 80) call.
    fn barrier_mode(&self, inst_idx: u32) -> Option<u32> {
        let Op::Call(f, args) = &self.insts[inst_idx as usize].op else {
            return None;
        };
        if self.funcs[*f as usize].name == "dx.op.barrier"
            && args.len() == 2
            && self.int_k(args[0]) == Some((32, 80))
            && let Some((_, bits)) = self.int_k(args[1])
        {
            return Some(bits as u32);
        }
        None
    }

    /// [`DEAD`]: drops provably redundant back-to-back `dx.op.barrier` calls
    /// within a reachable block when no memory read, write, atomic, or dynamic
    /// barrier stands between them and one barrier's fence bitmask subsumes
    /// the other.
    fn dedup_barriers(&mut self) {
        if self.blocks.is_empty()
            || !self.funcs.iter().any(|f| f.name == "dx.op.barrier")
        {
            return;
        }
        let effects = self.effects();
        let reached = self.reached();
        for b in 0..self.blocks.len() {
            if !reached[b] || self.blocks[b].body.len() < 2 {
                continue;
            }
            let mut body = std::mem::take(&mut self.blocks[b].body);
            let mut keep = vec![true; body.len()];
            let mut last: Option<(usize, u32)> = None;
            let mut changed = false;
            for (pos, &inst_idx) in body.iter().enumerate() {
                if let Some(mode) = self.barrier_mode(inst_idx) {
                    if let Some((prev_pos, prev_mode)) = last {
                        if (prev_mode & mode) == mode {
                            keep[pos] = false;
                            changed = true;
                        } else if (prev_mode & mode) == prev_mode {
                            keep[prev_pos] = false;
                            last = Some((pos, mode));
                            changed = true;
                        } else {
                            last = Some((pos, mode));
                        }
                    } else {
                        last = Some((pos, mode));
                    }
                } else {
                    let sync_break = match &self.insts[inst_idx as usize].op {
                        Op::Load(..) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                        Op::Call(f, _) => {
                            let c = self.class(&effects, inst_idx);
                            self.funcs[*f as usize].name == "dx.op.barrier"
                                || c == Effect::Reads
                                || c.is_write()
                        }
                        _ => false,
                    };
                    if sync_break {
                        last = None;
                    }
                }
            }
            if changed {
                let mut k = 0;
                body.retain(|_| {
                    let r = keep[k];
                    k += 1;
                    r
                });
            }
            self.blocks[b].body = body;
        }
    }

    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    /// Checks whether a dominating branch fact (`bc == side`) implies `cond == holds`.
    fn branch_fact_implies(&self, bc: V, side: bool, cond: V) -> Option<bool> {
        if bc == cond {
            return Some(side);
        }
        if self.bool_not(bc) == Some(cond) || self.bool_not(cond) == Some(bc) {
            return Some(!side);
        }
        let V::Inst(bi) = bc else { return None };
        match self.insts[bi as usize].op {
            Op::Bin(Bin::And, a, b) if side => {
                if a == cond || b == cond {
                    Some(true)
                } else if self.bool_not(a) == Some(cond) || self.bool_not(b) == Some(cond) {
                    Some(false)
                } else {
                    None
                }
            }
            Op::Bin(Bin::Or, a, b) if !side => {
                if a == cond || b == cond {
                    Some(false)
                } else if self.bool_not(a) == Some(cond) || self.bool_not(b) == Some(cond) {
                    Some(true)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// [`GUARDS`]: eliminates redundant `select(c, t, f)` instructions whose
    /// live consumers only observe the result in lanes where `c` is already
    /// known — either via an enclosing `select(c, ...)` (propagated through
    /// pure, non-trapping, lane-local ALU chains) or because every live
    /// consumer lies inside a dominator subtree guarded by a dominating
    /// single-predecessor `CondBr` implying `c`.
    ///
    /// Strictly conservative (preserves div-by-zero guards and Vodka #222
    /// helper-lane safety):
    /// - Never propagates guard demand through integer `UDiv`/`SDiv`/`URem`.
    /// - Never narrows dominating-branch visibility through cross-lane ops
    ///   (`Effect::Lanes`, derivatives `dx.op.unary` 83..=86, or implicit-LOD
    ///   texture sampling) so wave/quad helper lanes remain untouched.
    /// - Multi-predecessor joins and non-dominating/divergent branches yield an
    ///   LCA above the guard branch and keep the `select` intact.
    fn remove_guarded_selects(&mut self, effects: &[Effect]) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        // Fast early-out: skip allocations when no reachable `Select` exists.
        let has_select = tree.order.iter().any(|&b| {
            self.blocks[b]
                .body
                .iter()
                .any(|&i| matches!(self.insts[i as usize].op, Op::Select(..)))
        });
        if !has_select {
            return false;
        }
        let call_kinds: Vec<CallDemandKind> = self
            .funcs
            .iter()
            .enumerate()
            .map(|(fi, f)| {
                if effects[fi] == Effect::Lanes {
                    return CallDemandKind::CrossLane;
                }
                let Some(name) = f.name.strip_prefix("dx.op.") else {
                    return CallDemandKind::CrossLane;
                };
                let family = name.split('.').next().unwrap_or("");
                match family {
                    "unary" => CallDemandKind::UnaryCheck,
                    "binary"
                    | "tertiary"
                    | "quaternary"
                    | "unaryBits"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16"
                    | "dot2"
                    | "dot3"
                    | "dot4" => CallDemandKind::Propagates,
                    "cbufferLoadLegacy"
                    | "getDimensions"
                    | "createHandleFromHeap"
                    | "createHandleFromBinding"
                    | "createHandle"
                    | "annotateHandle"
                    | "rawBufferLoad"
                    | "rawBufferStore"
                    | "bufferLoad"
                    | "bufferStore"
                    | "textureLoad"
                    | "textureStore"
                    | "sampleLevel"
                    | "sampleGrad"
                    | "sampleCmpLevelZero"
                    | "atomicBinOp"
                    | "atomicCompareExchange"
                    | "storeOutput"
                    | "discard"
                    | "checkAccessFullyMapped"
                    | "threadId"
                    | "groupId"
                    | "threadIdInGroup"
                    | "flattenedThreadIdInGroup"
                    | "loadInput"
                    | "emitIndices"
                    | "storeVertexOutput"
                    | "storePrimitiveOutput"
                    | "tempRegLoad"
                    | "tempRegStore" => CallDemandKind::LaneLocal,
                    _ => CallDemandKind::CrossLane,
                }
            })
            .collect();

        let n_blocks = self.blocks.len();
        let n_insts = self.insts.len();
        let mut demands = vec![Demand::Unused; n_insts];
        let mut use_dom = vec![usize::MAX; n_insts];
        let mut repl = vec![None; n_insts];

        // Seed terminators, phis (which can reference back-edge values), and metadata.
        for &b in &tree.order {
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                Demand::Always.record(&mut demands, c);
                record_dom(&mut use_dom, &tree.idom, &tree.depth, c, b);
            }
            for &p in &self.blocks[b].phis {
                if let Op::Phi(incoming) = &self.insts[p as usize].op {
                    for &(v, pred_b) in incoming {
                        Demand::Always.record(&mut demands, v);
                        let dom_b = if pred_b < n_blocks && tree.idom[pred_b] != usize::MAX {
                            pred_b
                        } else {
                            0
                        };
                        record_dom(&mut use_dom, &tree.idom, &tree.depth, v, dom_b);
                    }
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                Demand::Always.record(&mut demands, v);
                record_dom(&mut use_dom, &tree.idom, &tree.depth, v, 0);
            }
        }

        let mut changed = false;
        for &b in tree.order.iter().rev() {
            for &i in self.blocks[b].body.iter().rev() {
                let demand = demands[i as usize];
                let u_dom = use_dom[i as usize];
                if demand == Demand::Unused && !self.has_effect(effects, i) {
                    continue;
                }
                let inst = &self.insts[i as usize];
                if let Op::Select(c, t, f) = inst.op {
                    let eff_dom = if u_dom != usize::MAX { u_dom } else { b };
                    // 1. Check select-guard demand (same or negated guard).
                    let mut known = match demand {
                        Demand::When(guard, holds) if guard == c => Some(holds),
                        Demand::When(guard, holds)
                            if self.bool_not(guard) == Some(c)
                                || self.bool_not(c) == Some(guard) =>
                        {
                            Some(!holds)
                        }
                        _ => None,
                    };
                    // 2. Check dominating single-predecessor CondBr facts at `eff_dom`.
                    if known.is_none() && eff_dom != 0 {
                        let mut cur = eff_dom;
                        while cur != 0 {
                            if let [p] = tree.preds[cur][..]
                                && let Some(Term::CondBr(bc, bt, bf)) = self.blocks[p].term
                                && bt != bf
                                && let Some(holds) = self.branch_fact_implies(bc, cur == bt, c)
                            {
                                known = Some(holds);
                                break;
                            }
                            let parent = tree.idom[cur];
                            if parent == cur || parent >= n_blocks {
                                break;
                            }
                            cur = parent;
                        }
                    }
                    if let Some(holds) = known {
                        let chosen = if holds { t } else { f };
                        demand.record(&mut demands, chosen);
                        record_dom(&mut use_dom, &tree.idom, &tree.depth, chosen, eff_dom);
                        repl[i as usize] = Some(chosen);
                        changed = true;
                    } else {
                        demand.record(&mut demands, c);
                        record_dom(&mut use_dom, &tree.idom, &tree.depth, c, eff_dom);
                        Demand::When(c, true).record(&mut demands, t);
                        record_dom(&mut use_dom, &tree.idom, &tree.depth, t, eff_dom);
                        Demand::When(c, false).record(&mut demands, f);
                        record_dom(&mut use_dom, &tree.idom, &tree.depth, f, eff_dom);
                    }
                } else {
                    let eff_dom = if u_dom != usize::MAX { u_dom } else { b };
                    let (op_demand, op_dom) = match &inst.op {
                        Op::Bin(bop, ..)
                            if matches!(bop, Bin::UDiv | Bin::SDiv | Bin::URem)
                                && self.int_bits(inst.ty).is_some() =>
                        {
                            (Demand::Always, b)
                        }
                        Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) => {
                            (demand, eff_dom)
                        }
                        Op::Call(f, args) => match call_kinds[*f as usize] {
                            CallDemandKind::Propagates => (demand, eff_dom),
                            CallDemandKind::UnaryCheck => {
                                let ok = args
                                    .first()
                                    .and_then(|&v| self.int_k(v))
                                    .is_some_and(|(_, code)| matches!(code, 6..=29));
                                if ok {
                                    (demand, eff_dom)
                                } else {
                                    (Demand::Always, 0)
                                }
                            }
                            CallDemandKind::LaneLocal => (Demand::Always, b),
                            CallDemandKind::CrossLane => (Demand::Always, 0),
                        },
                        Op::Load(..)
                        | Op::Store(..)
                        | Op::AtomicRmw(..)
                        | Op::CmpXchg(..)
                        | Op::Gep(..) => (Demand::Always, b),
                        Op::Select(..) | Op::Phi(_) => unreachable!(),
                    };
                    for_each_operand(&inst.op, |v| {
                        op_demand.record(&mut demands, v);
                        record_dom(&mut use_dom, &tree.idom, &tree.depth, v, op_dom);
                    });
                }
            }
        }
        if changed {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.rewrite_values(&repl);
        }
        changed
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        let mut depth = vec![0; n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
            depth[b] = depth[idom[b]] + 1;
        }
        Tree {
            order,
            children,
            preds,
            idom,
            depth,
        }
    }

    fn bool_not(&self, v: V) -> Option<V> {
        let V::Inst(xi) = v else { return None };
        let Op::Bin(Bin::Xor, x, y) = self.insts[xi as usize].op else {
            return None;
        };
        if self.int_k(y) == Some((1, 1)) {
            Some(x)
        } else if self.int_k(x) == Some((1, 1)) {
            Some(y)
        } else {
            None
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, v: V, holds: bool, facts: &mut Facts, depth: u32) {
        let V::Inst(i) = v else { return };
        if facts.bits[i as usize] != 0 {
            return;
        }
        facts.bits[i as usize] = if holds { 2 } else { 1 };
        facts.bits_undo.push(i);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, a, b) if holds => {
                self.learn(a, true, facts, depth - 1);
                self.learn(b, true, facts, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) => {
                if holds {
                    facts.record_or_pair(a, b);
                } else {
                    self.learn(a, false, facts, depth - 1);
                    self.learn(b, false, facts, depth - 1);
                }
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(x, holds != (k != 0), facts, depth - 1);
            }
            Op::Select(c, t, f) if self.int_bits(self.insts[i as usize].ty) == Some(1) => {
                let kt = self.int_k(t).map(|k| k.1);
                let kf = self.int_k(f).map(|k| k.1);
                if holds {
                    if kt == Some(0) {
                        self.learn(c, false, facts, depth - 1);
                        self.learn(f, true, facts, depth - 1);
                    } else if kf == Some(0) {
                        self.learn(c, true, facts, depth - 1);
                        self.learn(t, true, facts, depth - 1);
                    } else if kt == Some(1) {
                        facts.record_or_pair(c, f);
                    }
                } else if kt == Some(1) {
                    self.learn(c, false, facts, depth - 1);
                    self.learn(f, false, facts, depth - 1);
                } else if kf == Some(1) {
                    self.learn(c, true, facts, depth - 1);
                    self.learn(t, false, facts, depth - 1);
                } else if kt == Some(0)
                    && let Some(nf) = self.bool_not(f)
                {
                    facts.record_or_pair(c, nf);
                }
            }
            // The opposite comparison of the same operands.
            Op::Cmp(p, a, b) => {
                let key = (opposite(p), a, b);
                if let std::collections::hash_map::Entry::Vacant(e) = facts.compares.entry(key) {
                    e.insert(!holds);
                    facts.compares_undo.push(key);
                }
            }
            _ => {}
        }
    }

    /// Simplifies boolean/select expressions implied by dominated [`Facts`].
    fn fold_with_facts(&self, facts: &Facts, i: u32, yes: V) -> Option<V> {
        if facts.or_pairs.is_empty() {
            return None;
        }
        match self.insts[i as usize].op {
            Op::Bin(Bin::Or, a, b) if facts.has_or_pair(a, b) => Some(yes),
            Op::Select(c, t, f) => {
                let V::Inst(fi) = f else { return None };
                match self.insts[fi as usize].op {
                    Op::Bin(Bin::And, p, q)
                        if (p == t && facts.has_or_pair(c, q))
                            || (q == t && facts.has_or_pair(c, p)) =>
                    {
                        Some(t)
                    }
                    Op::Select(c2, t2, _) if t2 == t && facts.has_or_pair(c, c2) => Some(t),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    /// An integer constant's width and value (the bits of that width).
    pub(crate) fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    /// For a float that is a number and not an infinity whatever the program
    /// reads: a power of two its magnitude does not pass.
    pub(crate) fn bounded(&self, v: V, depth: u32) -> Option<f32> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| k.abs().max(1e-30).log2().ceil());
        }
        let V::Inst(i) = v else { return None };
        let depth = depth.checked_sub(1)?;
        let of = |v: V| self.bounded(v, depth);
        // (A power that overflows, or might with rounding, is no bound.)
        let held = |b: f32| (b < 126.0).then_some(b);
        match &self.insts[i as usize].op {
            Op::Cast(Cast::UiToFp | Cast::SiToFp, _) => Some(32.0),
            Op::Cast(Cast::Bitcast, x) => match *x {
                V::Inst(j) => match self.insts[j as usize].op {
                    Op::Cast(Cast::Bitcast, y) if self.type_of(y) == self.type_of(v) => of(y),
                    _ => None,
                },
                _ => None,
            },
            Op::Bin(Bin::Mul, a, b) => held(of(*a)? + of(*b)?),
            Op::Bin(Bin::Add | Bin::Sub, a, b) => held(of(*a)?.max(of(*b)?) + 1.0),
            Op::Select(_, a, b) => Some(of(*a)?.max(of(*b)?)),
            Op::Phi(incoming) if !incoming.is_empty() && incoming.len() <= 4 => {
                let mut max = f32::NEG_INFINITY;
                for &(x, _) in incoming {
                    max = max.max(of(x)?);
                }
                Some(max)
            }
            Op::Call(_, args) => {
                let (_, code) = self.int_k(*args.first()?)?;
                match (code, &args[1..]) {
                    // Saturated, a fraction, a cosine or sine (of a number).
                    (7, [_]) => Some(0.0),
                    (6, [x]) => of(*x),
                    (22 | 12 | 13, [x]) => of(*x).map(|_| 0.0),
                    (26..=29, [x]) => held(of(*x)? + 1.0),
                    // Of two numbers; or one of them the other way round: the
                    // minimum (36) of a constant and a maximum of another.
                    (35 | 36, [a, b]) => match (of(*a), of(*b)) {
                        (Some(x), Some(y)) => Some(x.max(y)),
                        _ => {
                            let other = if code == 35 { 36 } else { 35 };
                            let (inner, k) = if self.float_k(*b).is_some() { (*a, *b) } else { (*b, *a) };
                            let k = self.float_k(k).and_then(|_| of(k))?;
                            let V::Inst(j) = inner else { return None };
                            let Op::Call(_, inner) = &self.insts[j as usize].op else { return None };
                            let (_, code) = self.int_k(*inner.first()?)?;
                            let low = inner[1..].iter().find(|x| self.float_k(**x).is_some())?;
                            (code == other).then_some(())?;
                            Some(k.max(of(*low)?))
                        }
                    },
                    (46, [a, b, c]) => held((of(*a)? + of(*b)?).max(of(*c)?) + 1.0),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn match_mbcnt_clamped_32(&self, v: V) -> Option<V> {
        let V::Inst(idx) = v else {
            return None;
        };
        match &self.insts[idx as usize].op {
            Op::Select(cond, t, f) => {
                let V::Inst(ci) = *cond else { return None };
                let Op::Cmp(p, x, k) = self.insts[ci as usize].op else {
                    return None;
                };
                if self.int_k(k) != Some((32, 32)) {
                    return None;
                }
                match p {
                    pred::IUGE if self.int_k(*t) == Some((32, 32)) && *f == x => Some(x),
                    pred::IULT if self.int_k(*f) == Some((32, 32)) && *t == x => Some(x),
                    _ => None,
                }
            }
            Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.binary.i32" => {
                let [op_v, a, b] = args.as_slice() else {
                    return None;
                };
                if self.int_k(*op_v) != Some((32, 40)) {
                    return None;
                }
                if self.int_k(*b) == Some((32, 32)) {
                    Some(*a)
                } else if self.int_k(*a) == Some((32, 32)) {
                    Some(*b)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn match_mbcnt_excess_32(&self, v: V) -> Option<V> {
        let V::Inst(idx) = v else {
            return None;
        };
        let Op::Select(cond, t, f) = self.insts[idx as usize].op else {
            return None;
        };
        let V::Inst(ci) = cond else { return None };
        let Op::Cmp(p, x, k) = self.insts[ci as usize].op else {
            return None;
        };
        if self.int_k(k) != Some((32, 32)) {
            return None;
        }
        let is_sub_32 = |sub_v: V| -> bool {
            let V::Inst(si) = sub_v else { return false };
            matches!(
                self.insts[si as usize].op,
                Op::Bin(Bin::Sub, a, b) if a == x && self.int_k(b) == Some((32, 32))
            )
        };
        match p {
            pred::IULT if self.int_k(t) == Some((32, 0)) && is_sub_32(f) => Some(x),
            pred::IUGE if self.int_k(f) == Some((32, 0)) && is_sub_32(t) => Some(x),
            _ => None,
        }
    }

    fn u32_upper_bound(&self, v: V, depth: u32) -> u32 {
        if let Some((32, k)) = self.int_k(v) {
            return k as u32;
        }
        if depth == 0 {
            return u32::MAX;
        }
        let V::Inst(idx) = v else {
            return u32::MAX;
        };
        match &self.insts[idx as usize].op {
            Op::Bin(Bin::And, a, b) => {
                self.u32_upper_bound(*a, depth - 1)
                    .min(self.u32_upper_bound(*b, depth - 1))
            }
            Op::Bin(Bin::LShr, a, b) => {
                if let Some((32, sh)) = self.int_k(*b)
                    && sh < 32
                {
                    self.u32_upper_bound(*a, depth - 1) >> sh
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::Add, a, b) => self
                .u32_upper_bound(*a, depth - 1)
                .saturating_add(self.u32_upper_bound(*b, depth - 1)),
            Op::Cast(Cast::ZExt, x) => {
                if let Some(from_bits) = self.int_bits(self.type_of(*x))
                    && from_bits < 32
                {
                    let src_max = ((1u64 << from_bits) - 1) as u32;
                    self.u32_upper_bound(*x, depth - 1).min(src_max)
                } else {
                    u32::MAX
                }
            }
            Op::Select(_cond, t, f) => {
                if let Some(x) = self.match_mbcnt_excess_32(v) {
                    let ub = self.u32_upper_bound(x, depth - 1);
                    if ub < u32::MAX {
                        return ub.saturating_sub(32);
                    }
                }
                self.u32_upper_bound(*t, depth - 1)
                    .max(self.u32_upper_bound(*f, depth - 1))
            }
            Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.binary.i32" => {
                if let [op_v, a, b] = args.as_slice()
                    && self.int_k(*op_v) == Some((32, 40))
                {
                    self.u32_upper_bound(*a, depth - 1)
                        .min(self.u32_upper_bound(*b, depth - 1))
                } else {
                    u32::MAX
                }
            }
            Op::Call(f, _) if self.funcs[*f as usize].name == "dx.op.waveGetLaneIndex" => {
                let mw = crate::emit::lower::host_max_wave();
                if mw > 0 && mw <= 64 {
                    mw - 1
                } else {
                    u32::MAX
                }
            }
            _ => u32::MAX,
        }
    }

    fn split_add_sub_k(&self, bits: u32, v: V) -> Option<(V, u64)> {
        let V::Inst(id) = v else { return None };
        match self.insts[id as usize].op {
            Op::Bin(Bin::Add, a, b) => {
                if let Some((b_bits, kb)) = self.int_k(b)
                    && b_bits == bits
                {
                    Some((a, kb))
                } else if let Some((a_bits, ka)) = self.int_k(a)
                    && a_bits == bits
                {
                    Some((b, ka))
                } else {
                    None
                }
            }
            Op::Bin(Bin::Sub, a, b) => {
                if let Some((b_bits, kb)) = self.int_k(b)
                    && b_bits == bits
                {
                    Some((a, kb.wrapping_neg()))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn low_zero_bits(&self, v: V) -> u32 {
        if let Some((32, k)) = self.int_k(v) {
            return (k as u32).trailing_zeros();
        }
        let V::Inst(id) = v else {
            return 0;
        };
        match &self.insts[id as usize].op {
            Op::Bin(Bin::Shl, _, s) => self.int_k(*s).map_or(0, |(_, k)| k.min(32) as u32),
            Op::Bin(Bin::Mul | Bin::And, a, b) => {
                let za = self.int_k(*a).map_or(0, |(_, k)| (k as u32).trailing_zeros());
                let zb = self.int_k(*b).map_or(0, |(_, k)| (k as u32).trailing_zeros());
                za.max(zb)
            }
            _ => 0,
        }
    }

    fn is_wave_uniform_handle_index(&self, def_block: &[usize], block: usize, v: V) -> bool {
        if self.int_k(v).is_some() {
            return true;
        }
        let V::Inst(i) = v else {
            return false;
        };
        let Op::Call(f, _) = &self.insts[i as usize].op else {
            return false;
        };
        self.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32"
            && def_block.get(i as usize).copied() == Some(block)
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    fn fold_bitcast(&mut self, v: V, to: Ty) -> Option<V> {
        let from = self.type_of(v);
        if from == to {
            return Some(v);
        }
        if let Some(&Op::Cast(Cast::Bitcast, x)) = self.op_of(v)
            && self.type_of(x) == to
        {
            return Some(x);
        }
        let V::Const(c) = v else { return None };
        match self.consts[c as usize].1 {
            Const::Int(bits)
                if self.types[to.0 as usize] == TypeDef::Float
                    && self.int_bits(from) == Some(32)
                    && is_safe_float_bit_const(&self.consts[c as usize].1) =>
            {
                Some(self.f32(bits as u32))
            }
            Const::Float(bits) if self.int_bits(to) == Some(32) => {
                Some(self.int_const(to, i64::from(bits as i32)))
            }
            Const::Int(bits)
                if self.types[to.0 as usize] == TypeDef::Half
                    && self.int_bits(from) == Some(16)
                    && is_safe_half_bit_const(bits as u16) =>
            {
                Some(self.f16(bits as u16))
            }
            Const::Half(bits) if self.int_bits(to) == Some(16) => Some(self.i16(bits)),
            _ => None,
        }
    }

    fn negated_float(&self, v: V) -> Option<V> {
        let &Op::Bin(Bin::Sub, zero, x) = self.op_of(v)? else {
            return None;
        };
        (self.f32_value(zero) == Some(0.0)).then_some(x)
    }

    fn binary_i32_operands(&self, op: &Op, opcode: i64) -> Option<(V, V)> {
        let Op::Call(f, args) = op else { return None };
        let [code, a, b] = args[..] else {
            return None;
        };
        (self.int_value(code) == Some(opcode) && self.funcs[*f as usize].name == "dx.op.binary.i32")
            .then_some((a, b))
    }

    /// The unsigned input and limit of a DXIL UMin with at least one constant operand.
    fn umin_limit(&self, op: &Op) -> Option<(V, u64)> {
        let (a, b) = self.binary_i32_operands(op, 40)?;
        self.int_k(b)
            .map(|(_, limit)| (a, limit))
            .or_else(|| self.int_k(a).map(|(_, limit)| (b, limit)))
    }

    fn and_mask(&self, v: V, k: u32) -> Option<V> {
        let &Op::Bin(Bin::And, a, b) = self.op_of(v)? else {
            return None;
        };
        [(a, b), (b, a)]
            .into_iter()
            .find_map(|(a, b)| (self.int_k(b) == Some((32, k.into()))).then_some(a))
    }

    fn unary_arg(&self, v: V, name: &str, opcode: i64) -> Option<V> {
        let &[code, x] = self.call_args(v, name)? else {
            return None;
        };
        (self.int_value(code) == Some(opcode)).then_some(x)
    }

    fn rounded_half_source(&self, v: V) -> Option<V> {
        self.unary_arg(v, "dx.op.legacyF32ToF16", 130)
    }

    /// The widening conversion consumes only the low half of its operand.
    fn widened_half_source(&self, bits: V) -> Option<V> {
        let bits = self.and_mask(bits, 0xffff).unwrap_or(bits);
        if let Some(&Op::Bin(Bin::LShr, packed, shift)) = self.op_of(bits)
            && self.int_value(shift) == Some(16)
        {
            let high = |v| match self.op_of(v) {
                Some(&Op::Bin(Bin::Shl, x, n)) if self.int_value(n) == Some(16) => {
                    self.rounded_half_source(x)
                }
                _ => None,
            };
            return match self.op_of(packed) {
                Some(&Op::Bin(Bin::Or, a, b)) => [(a, b), (b, a)].into_iter().find_map(|(a, b)| {
                    (self.unsigned_max(b, 32, 6) <= 0xffff)
                        .then(|| high(a))
                        .flatten()
                }),
                _ => high(packed),
            };
        }
        if let Some(&Op::Bin(Bin::Or, a, b)) = self.op_of(bits) {
            return [(a, b), (b, a)].into_iter().find_map(|(a, b)| {
                self.rounded_half_source(a)
                    .filter(|_| self.low_bits_zero(b, 16, 6))
            });
        }
        self.rounded_half_source(bits)
    }

    fn low_ones_width(&self, v: V) -> Option<V> {
        let &Op::Bin(Bin::Sub, shifted, one) = self.op_of(v)? else {
            return None;
        };
        let &Op::Bin(Bin::Shl, base, n) = self.op_of(shifted)? else {
            return None;
        };
        (self.int_k(one) == Some((32, 1)) && base == one).then_some(n)
    }

    /// The comparison of an unsigned value against 32, with the true side
    /// taken at 32 and above.
    fn at_least_32(&self, test: V) -> Option<V> {
        match *self.op_of(test)? {
            Op::Cmp(pred::IUGE, x, n) | Op::Cmp(pred::IULE, n, x)
                if self.int_k(n) == Some((32, 32)) =>
            {
                Some(x)
            }
            Op::Cmp(pred::IUGT, x, n) | Op::Cmp(pred::IULT, n, x)
                if self.int_k(n) == Some((32, 31)) =>
            {
                Some(x)
            }
            _ => None,
        }
    }

    fn countbits_clamp(&self, bits: V) -> Option<V> {
        let &Op::Select(test, full, partial) = self.op_of(bits)? else {
            return None;
        };
        let x = self.at_least_32(test)?;
        let n = self.low_ones_width(partial)?;
        if self.int_k(full) != Some((32, u32::MAX.into())) {
            return None;
        }
        if self.and_mask(n, 31) == Some(x) || (n == x && self.unsigned_max(x, 32, 6) <= 31) {
            return Some(x);
        }
        // Reuse may have narrowed (x & 63) & 31 to x & 31.
        let base = self.and_mask(x, 63)?;
        (self.and_mask(n, 31) == Some(base)).then_some(x)
    }

    fn lane_count_pair(&self, a: V, b: V) -> Option<V> {
        for (low, high) in [(a, b), (b, a)] {
            let candidate = |low, high| {
                let y = self.match_mbcnt_clamped_32(high)?;
                let &Op::Select(test, zero, sub) = self.op_of(y)? else {
                    return None;
                };
                let &Op::Bin(Bin::Sub, x, n) = self.op_of(sub)? else {
                    return None;
                };
                let clamped = self.match_mbcnt_clamped_32(low) == Some(x);
                if !clamped && !(low == x && self.unsigned_max(x, 32, 6) <= 32) {
                    return None;
                }
                let low_half = match *self.op_of(test)? {
                    Op::Cmp(pred::IULT, v, k) | Op::Cmp(pred::IUGT, k, v) => {
                        v == x && self.int_k(k) == Some((32, 32))
                    }
                    Op::Cmp(pred::IULE, v, k) | Op::Cmp(pred::IUGE, k, v) => {
                        v == x && self.int_k(k) == Some((32, 31))
                    }
                    _ => false,
                };
                (low_half && self.int_k(n) == Some((32, 32)) && self.int_k(zero) == Some((32, 0)))
                    .then_some(x)
            };
            if let Some(x) = candidate(low, high) {
                return Some(x);
            }
        }
        None
    }

    fn replace_with_umin(&mut self, i: u32, x: V, limit: u32, changed: &mut bool) -> Option<V> {
        if self.unsigned_max(x, 32, 8) <= u64::from(limit) {
            return Some(x);
        }
        let ty = self.int(32);
        let ty = self.func_ty(ty, vec![ty; 3]);
        let V::Func(f) = self.function("dx.op.binary.i32", ty, Some(Attr::ReadNone), false) else {
            unreachable!()
        };
        let code = self.i32(40);
        let k = self.i32(limit);
        self.insts[i as usize].op = Op::Call(f, vec![code, x, k]);
        *changed = true;
        None
    }

    /// Recognise the two-instruction forms of a narrow bitfield extract.
    /// Keep the operation in the same block and preserve its i32 result.
    fn bitfield_extract(&mut self, i: u32) -> Option<(u32, u32, V, V)> {
        if self.int_bits(self.insts[i as usize].ty) != Some(32) {
            return None;
        }
        let shift = |v| match self.int_k(v) {
            Some((32, n @ 0..=31)) => Some(n as u32),
            _ => None,
        };
        match self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) => {
                let (x, bits) = self
                    .int_k(b)
                    .map(|bits| (a, bits))
                    .or_else(|| self.int_k(a).map(|bits| (b, bits)))?;
                let (32, bits) = bits else { return None };
                let width = bits.trailing_ones();
                if !(1..=31).contains(&width) || mask(width) != bits {
                    return None;
                }
                let &Op::Bin(Bin::LShr, value, offset) = self.op_of(x)? else {
                    return None;
                };
                // Unlike a plain shift, Ubfe takes its offset modulo 32.
                (self.unsigned_max(offset, 32, 6) <= 31).then_some((52, width, offset, value))
            }
            Op::Bin(right @ (Bin::LShr | Bin::AShr), x, r) => {
                let &Op::Bin(Bin::Shl, value, l) = self.op_of(x)? else {
                    return None;
                };
                let (l, r) = (shift(l)?, shift(r)?);
                if l == 0 || r < l {
                    return None;
                }
                let opcode = if right == Bin::AShr { 51 } else { 52 };
                Some((opcode, 32 - r, self.i32(r - l), value))
            }
            _ => None,
        }
    }

    fn fold_idiom(
        &mut self,
        i: u32,
        uniform: &[bool],
        keep_first_lane: &[bool],
        fast_fp: bool,
        changed: &mut bool,
    ) -> Option<V> {
        if let Some((opcode, width, offset, value)) = self.bitfield_extract(i) {
            let ty = self.int(32);
            let sig = self.func_ty(ty, vec![ty; 4]);
            let V::Func(f) = self.function("dx.op.tertiary.i32", sig, Some(Attr::ReadNone), false)
            else {
                unreachable!()
            };
            let code = self.i32(opcode);
            let width = self.i32(width);
            self.insts[i as usize].op = Op::Call(f, vec![code, width, offset, value]);
            *changed = true;
            return None;
        }
        if let Op::Bin(Bin::Add, a, b) = self.insts[i as usize].op
            && let Some(x) = self.lane_count_pair(a, b)
        {
            return self.replace_with_umin(i, x, 64, changed);
        }
        let v = V::Inst(i);
        if fast_fp
            && !self.preserve_half_exports.contains(&i)
            && let Some(bits) = self.unary_arg(v, "dx.op.legacyF16ToF32", 131)
        {
            return self.widened_half_source(bits);
        }
        if let Some(bits) = self.unary_arg(v, "dx.op.unaryBits.i32", 31) {
            if let Some((32, bits)) = self.int_k(bits) {
                return Some(self.i32(bits.count_ones()));
            }
            if let Some(x) = self.countbits_clamp(bits) {
                return self.replace_with_umin(i, x, 32, changed);
            }
            let n = self.low_ones_width(bits)?;
            return (self.unsigned_max(n, 32, 6) <= 31).then_some(n);
        }
        let x = (!keep_first_lane.get(i as usize).copied().unwrap_or(false))
            .then(|| self.unary_arg(v, "dx.op.waveReadLaneFirst.i32", 118))
            .flatten()
            .or_else(|| {
                let &[opcode, x, _] = self.call_args(v, "dx.op.waveReadLaneAt.i32")? else {
                    return None;
                };
                (self.int_value(opcode) == Some(117)).then_some(x)
            })?;
        // Every legal source lane has the same value. The DXIL result is
        // undefined on inactive sources and helpers. In particular, replacing
        // both reads of a uniform value in the ballot + helper fallback lets the
        // selects collapse and leaves any independent ballot users intact.
        self.uniform_value(x, uniform).then_some(x)
    }

    fn quad_float_read(&self, v: V, reads: &HashSet<V>) -> Option<(V, u64)> {
        let &Op::Cast(Cast::Bitcast, read) = self.op_of(v)? else {
            return None;
        };
        if !reads.contains(&read) {
            return None;
        }
        let &[code, x, lane] = self.call_args(read, "dx.op.quadReadLaneAt.i32")? else {
            return None;
        };
        let (32, lane) = self.int_k(lane)? else {
            return None;
        };
        (self.int_value(code) == Some(122)).then_some((x, lane))
    }

    fn quad_difference(&self, i: u32, reads: &HashSet<V>) -> Option<(V, u32, u32)> {
        let inst = &self.insts[i as usize];
        let Op::Bin(Bin::Sub, a, b) = inst.op else {
            return None;
        };
        if self.types[inst.ty.0 as usize] != TypeDef::Float {
            return None;
        }
        let (x, a) = self.quad_float_read(a, reads)?;
        let (y, b) = self.quad_float_read(b, reads)?;
        if x != y {
            return None;
        }
        let opcode = match (a, b) {
            (1, 0) | (3, 2) => 85,
            (2, 0) | (3, 1) => 86,
            _ => return None,
        };
        Some((x, opcode, b as u32))
    }

    fn fold_quad_derivatives(&mut self) {
        for block in 0..self.blocks.len() {
            if !self.whole_quad.contains(&block) {
                continue;
            }
            let mut reads = HashSet::new();
            let mut floats = HashMap::new();
            for i in std::mem::take(&mut self.blocks[block].body) {
                if let Some((x, opcode, lane)) = self.quad_difference(i, &reads) {
                    let (float, i32t) = (self.float(), self.int(32));
                    let input = *floats.entry(x).or_insert_with(|| {
                        if let Some(&Op::Cast(Cast::Bitcast, f)) = self.op_of(x)
                            && self.type_of(f) == float
                        {
                            f
                        } else {
                            self.cast(block, Cast::Bitcast, x, float)
                        }
                    });
                    // DXIL coarse derivatives may choose either row or column.
                    // Compute the fine difference, then take it from the named pair.
                    let ty = self.func_ty(float, vec![i32t, float]);
                    let f = self.function("dx.op.unary.f32", ty, Some(Attr::ReadNone), false);
                    let code = self.i32(opcode);
                    let fine = self.call(block, f, vec![code, input]);
                    let ty = self.func_ty(float, vec![i32t, float, i32t]);
                    let V::Func(f) =
                        self.function("dx.op.quadReadLaneAt.f32", ty, Some(Attr::NoUnwind), false)
                    else {
                        unreachable!()
                    };
                    let code = self.i32(122);
                    let lane = self.i32(lane);
                    self.insts[i as usize].op = Op::Call(f, vec![code, fine, lane]);
                } else if let Op::Call(f, _) = self.insts[i as usize].op {
                    match self.funcs[f as usize].name.as_str() {
                        "dx.op.quadReadLaneAt.i32" => {
                            reads.insert(V::Inst(i));
                        }
                        "dx.op.discard" => reads.clear(),
                        _ => {}
                    }
                }
                self.blocks[block].body.push(i);
            }
        }
    }

    /// VGPRs carry float bits through chains of selects and phis, including
    /// back edges. Retype a connected set of joins together when all of its
    /// inputs are float bits and its only external uses cast back to float.
    fn retype_float_joins(&mut self) {
        let (float, i32t) = (self.float(), self.int(32));
        let instructions = || {
            self.blocks
                .iter()
                .flat_map(|b| b.phis.iter().chain(&b.body).copied())
        };
        let joins: Vec<_> = instructions()
            .filter(|&i| {
                let inst = &self.insts[i as usize];
                inst.ty == i32t && matches!(inst.op, Op::Phi(_) | Op::Select(..))
            })
            .collect();
        if joins.is_empty() {
            return;
        }
        let mut index = vec![None; self.insts.len()];
        for (n, &i) in joins.iter().enumerate() {
            index[i as usize] = Some(n);
        }
        let join_index = |v: V| match v {
            V::Inst(i) => index[i as usize],
            _ => None,
        };
        let mut neighbors = vec![Vec::new(); joins.len()];
        let mut blocked = vec![false; joins.len()];
        for (n, &i) in joins.iter().enumerate() {
            let mut input = |v| {
                if let Some(m) = join_index(v) {
                    if n != m {
                        neighbors[n].push(m);
                        neighbors[m].push(n);
                    }
                } else if !matches!(v, V::Const(c) if is_safe_float_bit_const(&self.consts[c as usize].1))
                    && !matches!(self.op_of(v), Some(&Op::Cast(Cast::Bitcast, f))
                        if self.type_of(f) == float)
                {
                    blocked[n] = true;
                }
            };
            match &self.insts[i as usize].op {
                Op::Phi(incoming) => incoming.iter().for_each(|&(v, _)| input(v)),
                &Op::Select(_, a, b) => {
                    input(a);
                    input(b);
                }
                _ => unreachable!(),
            }
        }
        let mut casts = Vec::new();
        let mut block_use = |v| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
        };
        for i in instructions() {
            let inst = &self.insts[i as usize];
            if let Op::Cast(Cast::Bitcast, v) = inst.op
                && inst.ty == float
                && let Some(n) = join_index(v)
            {
                casts.push((i, n));
            } else if index[i as usize].is_none() {
                for_each_operand(&inst.op, &mut block_use);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                block_use(v);
            }
        }
        let mut seen = vec![false; joins.len()];
        let mut convert = vec![false; joins.len()];
        let mut repl = vec![None; self.insts.len()];
        for (cast, n) in casts {
            if !seen[n] {
                let mut component = vec![n];
                seen[n] = true;
                let mut cursor = 0;
                while let Some(&m) = component.get(cursor) {
                    cursor += 1;
                    for &next in &neighbors[m] {
                        if !seen[next] {
                            seen[next] = true;
                            component.push(next);
                        }
                    }
                }
                if component.iter().all(|&m| !blocked[m]) {
                    for m in component {
                        convert[m] = true;
                    }
                }
            }
            if convert[n] {
                repl[cast as usize] = Some(V::Inst(joins[n]));
            }
        }
        for (n, &i) in joins.iter().enumerate() {
            if !convert[n] {
                continue;
            }
            let mut op = self.insts[i as usize].op.clone();
            let mut input = |v: V| {
                if join_index(v).is_some() {
                    v
                } else if self.undef_value(v) {
                    self.undef(float)
                } else {
                    self.fold_bitcast(v, float).expect("proved float bits")
                }
            };
            match &mut op {
                Op::Phi(incoming) => incoming.iter_mut().for_each(|(v, _)| *v = input(*v)),
                Op::Select(_, a, b) => {
                    *a = input(*a);
                    *b = input(*b);
                }
                _ => unreachable!(),
            }
            self.insts[i as usize] = super::Inst { ty: float, op };
        }
        self.rewrite_values(&repl);
    }

    /// A conservative bound for integer address expressions. Stop at unknown
    /// producers and at arithmetic that could wrap at the operand's width.
    fn unsigned_max(&self, v: V, bits: u32, depth: u32) -> u64 {
        if let Some((_, k)) = self.int_k(v) {
            return k;
        }
        let full = mask(bits);
        let V::Inst(i) = v else { return full };
        if depth == 0 {
            return full;
        }
        let bound = |x| self.unsigned_max(x, bits, depth - 1);
        let constant = |x| self.int_k(x).map(|(_, k)| k);
        let op = &self.insts[i as usize].op;
        match *op {
            Op::Bin(Bin::And, a, b) => {
                let a = bound(a);
                if a == 0 { 0 } else { a.min(bound(b)) }
            }
            Op::Bin(Bin::Or | Bin::Xor, a, b) => {
                // The numeric maximum is not itself a mask of possible bits.
                let possible = |x| {
                    constant(x).unwrap_or_else(|| {
                        u64::MAX.checked_shr(bound(x).leading_zeros()).unwrap_or(0)
                    })
                };
                let a = possible(a);
                if a == full { full } else { a | possible(b) }
            }
            Op::Bin(Bin::Add, a, b) => bound(a).saturating_add(bound(b)).min(full),
            Op::Bin(Bin::Mul, a, b) => bound(a).saturating_mul(bound(b)).min(full),
            Op::Bin(Bin::LShr | Bin::Shl, a, b) => {
                let Some(n) = constant(b).filter(|&n| n < u64::from(bits)) else {
                    return full;
                };
                let max = bound(a);
                if matches!(op, Op::Bin(Bin::LShr, ..)) {
                    max >> n
                } else if max <= full >> n {
                    max << n
                } else {
                    full & (full << n)
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                let from = self.int_bits(self.type_of(x)).expect("integer extension");
                self.unsigned_max(x, from, depth - 1)
            }
            Op::Select(c, a, b) => {
                let a_max = if bits == 32 && self.is_heap_view_offset(c, a) {
                    CONSTANTS_REACH
                } else {
                    bound(a)
                };
                if a_max == full {
                    full
                } else {
                    a_max.max(bound(b))
                }
            }
            Op::Phi(ref incoming) if !incoming.is_empty() => {
                // A cycle reaches the depth limit and contributes the full
                // range, unless a mask or clamp on the back edge bounds it.
                let mut max = 0;
                for &(x, _) in incoming {
                    max = max.max(bound(x));
                    if max == full {
                        break;
                    }
                }
                max
            }
            Op::Extract(..) | Op::Cast(Cast::Bitcast, _)
                if self.int_bits(self.type_of(v)) == Some(32)
                    && self.host_table_dword(v) == Some(SLOT_SHIFTS) =>
            {
                12
            }
            Op::Call(f, ref args) => {
                let name = self.funcs[f as usize].name.as_str();
                if name == "dx.op.legacyF32ToF16"
                    && args.first().and_then(|&op| self.int_value(op)) == Some(130)
                {
                    0xFFFF
                } else if name == "dx.op.tertiary.i32"
                    && args.len() == 4
                    && self.int_value(args[0]) == Some(52)
                    && let Some((_, w)) = self.int_k(args[1])
                {
                    let w = (w as u32) & 31;
                    (1u64 << w) - 1
                } else if name == "dx.op.tertiary.i32"
                    && let &[opcode, a, b, c] = args.as_slice()
                    && self.int_value(opcode) == Some(49)
                {
                    bound(a)
                        .saturating_mul(bound(b))
                        .saturating_add(bound(c))
                        .min(full)
                } else if let Some((a, b)) = self.binary_i32_operands(op, 40) {
                    bound(a).min(bound(b))
                } else if let Some((a, b)) = self.binary_i32_operands(op, 39) {
                    bound(a).max(bound(b))
                } else {
                    full
                }
            }
            _ => full,
        }
    }

    fn add_cannot_wrap(&self, a: V, b: V, bits: u32, depth: u32) -> bool {
        self.unsigned_max(a, bits, depth)
            .checked_add(self.unsigned_max(b, bits, depth))
            .is_some_and(|max| max <= mask(bits))
    }

    fn low_bits_zero(&self, v: V, count: u32, depth: u32) -> bool {
        if count == 0 {
            return true;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k.trailing_zeros() >= count;
        }
        if depth == 0 {
            return false;
        }
        let aligned = |x| self.low_bits_zero(x, count, depth - 1);
        match self.op_of(v) {
            Some(&Op::Bin(Bin::Shl, x, s)) => self.int_k(s).is_some_and(|(bits, s)| {
                s < u64::from(bits)
                    && self.low_bits_zero(x, count.saturating_sub(s as u32), depth - 1)
            }),
            Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, a, b))
            | Some(&Op::Select(_, a, b)) => aligned(a) && aligned(b),
            Some(&Op::Bin(Bin::And, a, b)) => aligned(a) || aligned(b),
            _ => false,
        }
    }

    /// The sum in UMax(sum, term) is already at least term if it cannot wrap.
    fn nonwrapping_max_sum(&self, op: &Op) -> Option<V> {
        let (a, b) = self.binary_i32_operands(op, 39)?;
        for (sum, term) in [(a, b), (b, a)] {
            if let Some(&Op::Bin(Bin::Add, x, y)) = self.op_of(sum)
                && (term == x || term == y)
                && self.add_cannot_wrap(x, y, 32, 8)
            {
                return Some(sum);
            }
        }
        None
    }

    /// Folds integer address operations and composes casts without changing width or signedness.
    fn simplify_integer(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let inst = &self.insts[i as usize];
        match inst.op {
            Op::Cmp(pred::IULT, sum, base) => {
                let &Op::Bin(Bin::Add, a, b) = self.op_of(sum)? else {
                    return None;
                };
                let bits = self.int_bits(self.type_of(sum))?;
                if (base == a || base == b) && self.add_cannot_wrap(a, b, bits, 8) {
                    return Some(self.bool(false));
                }
                None
            }
            Op::Call(..) => {
                if let Some(sum) = self.nonwrapping_max_sum(&inst.op) {
                    return Some(sum);
                }
                let (x, limit) = self.umin_limit(&inst.op)?;
                if self.unsigned_max(x, 32, 6) <= limit
                    || u64::from(self.known_u32_max(x, 12)) <= limit
                {
                    return Some(x);
                }
                if self.int_k(x).is_some() {
                    return Some(self.k(inst.ty, 32, limit));
                }
                // If the outer clamp is tighter, apply it directly to the input.
                if let V::Inst(inner) = x
                    && let Some((input, _)) = self.umin_limit(&self.insts[inner as usize].op)
                    && let Op::Call(_, args) = &mut self.insts[i as usize].op
                {
                    for arg in &mut args[1..] {
                        if *arg == x {
                            *arg = input;
                        }
                    }
                    *changed = true;
                }
                None
            }
            Op::Bin(Bin::And, a, b) => {
                let (x, bits, k) = self
                    .int_k(b)
                    .map(|(w, k)| (a, w, k))
                    .or_else(|| self.int_k(a).map(|(w, k)| (b, w, k)))?;
                let max = self.unsigned_max(x, bits, 6);
                let possible = u64::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
                let cleared = possible & !k;
                let count = u64::BITS - cleared.leading_zeros();
                self.low_bits_zero(x, count, 4).then_some(x)
            }
            Op::Cast(outer @ (Cast::Trunc | Cast::ZExt | Cast::SExt), V::Inst(inner)) => {
                let Op::Cast(extension @ (Cast::ZExt | Cast::SExt), x) =
                    self.insts[inner as usize].op
                else {
                    return None;
                };
                let cast = match outer {
                    Cast::Trunc => {
                        let to = self.int_bits(inst.ty)?;
                        let from = self.int_bits(self.type_of(x))?;
                        match to.cmp(&from) {
                            std::cmp::Ordering::Less => Cast::Trunc,
                            std::cmp::Ordering::Equal => return Some(x),
                            std::cmp::Ordering::Greater => extension,
                        }
                    }
                    Cast::SExt => extension,
                    Cast::ZExt if extension == Cast::ZExt => Cast::ZExt,
                    _ => return None,
                };
                self.insts[i as usize].op = Op::Cast(cast, x);
                *changed = true;
                None
            }
            _ => None,
        }
    }

    /// The value `fcmp a, b` compares with ±0.0, where the other operand is that constant.
    fn zero_tested(&self, a: V, b: V) -> Option<V> {
        if self.float_k(b).is_some_and(|k| k == 0.0) {
            Some(a)
        } else if self.float_k(a).is_some_and(|k| k == 0.0) {
            Some(b)
        } else {
            None
        }
    }

    /// The zero tests `legacy_mul` (`emit::lower`) needs, for its `select(c, +0.0, x * y)`
    /// with `c` either `x == 0 || y == 0` or (one test folded away) a test of `x` or `y`.
    /// Each case is exact for every input whether the compare and multiply flush denormals:
    /// - A tested factor that is provably non-zero finite normal: its test is false.
    /// - Both factors provably non-negative and finite (no -0 or denormals): +0 × y is +0.
    fn legacy_mul_guard(&self, c: V, x: V, y: V, fast_fp: bool) -> LegacyGuard {
        let tested = |v: V| {
            let V::Inst(ci) = v else { return None };
            let Op::Cmp(pred::OEQ, p, q) = self.insts[ci as usize].op else {
                return None;
            };
            self.zero_tested(p, q)
        };
        let normal = |v: V| self.is_provably_nonzero_finite_f32(v);
        let safe_pair = |a: V, b: V| {
            self.is_provably_finite_f32(a)
                && self.is_provably_finite_f32(b)
                && (fast_fp || (self.is_provably_nonneg_f32(a) && self.is_provably_nonneg_f32(b)))
        };
        if let Some(z) = tested(c)
            && (z == x || z == y)
        {
            if normal(z) || safe_pair(x, y) {
                return LegacyGuard::Product;
            }
            return LegacyGuard::Keep;
        }
        if let V::Inst(oi) = c
            && let Op::Bin(Bin::Or, c1, c2) = self.insts[oi as usize].op
            && let (Some(z1), Some(z2)) = (tested(c1), tested(c2))
            && ((z1 == x && z2 == y) || (z1 == y && z2 == x))
        {
            let (n1, n2) = (normal(z1), normal(z2));
            return if (n1 && n2) || safe_pair(x, y) {
                LegacyGuard::Product
            } else if n1 {
                LegacyGuard::Only(c2)
            } else if n2 {
                LegacyGuard::Only(c1)
            } else {
                LegacyGuard::Keep
            };
        }
        LegacyGuard::Keep
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    fn simplify(
        &mut self,
        block: usize,
        i: u32,
        def_block: &[usize],
        keep_nu: &[bool],
        fast_fp: bool,
        changed: &mut bool,
    ) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op, mut a, b) => {
                if fast_fp && matches!(self.types[ty.0 as usize], TypeDef::Float) {
                    let fa = self.f32_value(a).filter(|x| x.is_finite());
                    let fb = self.f32_value(b).filter(|x| x.is_finite());
                    if let (Some(x), Some(y)) = (fa, fb) {
                        let r = match op {
                            Bin::Add => Some(x + y),
                            Bin::Sub => Some(x - y),
                            Bin::Mul => Some(x * y),
                            Bin::SDiv if y != 0.0 => Some(x / y),
                            _ => None,
                        };
                        if let Some(r) = r.filter(|r| r.is_finite()) {
                            return Some(self.f32(r.to_bits()));
                        }
                    }
                    match (op, fa, fb) {
                        (Bin::Add, _, Some(0.0)) => return Some(a),
                        (Bin::Add, Some(0.0), _) => return Some(b),
                        (Bin::Sub, Some(0.0), _) => return self.negated_float(b),
                        (Bin::Sub, _, Some(0.0)) => return Some(a),
                        (Bin::Sub, _, _) if a == b => return Some(self.f32(0)),
                        (Bin::Mul, _, Some(1.0)) => return Some(a),
                        (Bin::Mul, Some(1.0), _) => return Some(b),
                        (Bin::Mul, _, Some(0.0)) => return Some(self.f32(0)),
                        (Bin::Mul, Some(0.0), _) => return Some(self.f32(0)),
                        (Bin::Mul, None, Some(y)) => {
                            if let Some(na) = self.negated_float(a) {
                                let neg_y = self.f32((-y).to_bits());
                                self.insts[i as usize].op = Op::Bin(Bin::Mul, na, neg_y);
                                *changed = true;
                                return None;
                            }
                            return None;
                        }
                        (Bin::Mul, Some(x), None) => {
                            if let Some(nb) = self.negated_float(b) {
                                let neg_x = self.f32((-x).to_bits());
                                self.insts[i as usize].op = Op::Bin(Bin::Mul, neg_x, nb);
                                *changed = true;
                                return None;
                            }
                            return None;
                        }
                        (Bin::SDiv, _, Some(1.0)) => return Some(a),
                        (Bin::SDiv, None, Some(y)) if y.is_normal() => {
                            let inv = 1.0f32 / y;
                            if inv.is_normal() {
                                let inv_v = self.f32(inv.to_bits());
                                self.insts[i as usize].op = Op::Bin(Bin::Mul, a, inv_v);
                                *changed = true;
                            }
                            return None;
                        }
                        _ => return None,
                    }
                }
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => return Some(a),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => return Some(b),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => return Some(a),
                    (Bin::Mul, Some(1), _) => return Some(b),
                    (Bin::Mul | Bin::And, _, Some(0)) => return Some(b),
                    (Bin::Mul | Bin::And, Some(0), _) => return Some(a),
                    (Bin::And, _, Some(m)) if m == all => return Some(a),
                    (Bin::And, Some(m), _) if m == all => return Some(b),
                    (Bin::And, _, Some(m)) | (Bin::And, Some(m), _) if bits == 32 => {
                        let (inner, kv) = if kb.is_some() { (a, b) } else { (b, a) };
                        let m32 = m as u32;
                        if let V::Inst(li) = inner
                            && let Op::Bin(Bin::LShr, sv, lshr_kv) = self.insts[li as usize].op
                            && let Some((32, k_sh)) = self.int_k(lshr_kv)
                            && k_sh > 0
                            && k_sh < 32
                            && let V::Inst(si) = sv
                            && let Op::Bin(Bin::Shl, x, shl_kv) = self.insts[si as usize].op
                            && self.int_k(shl_kv) == Some((32, k_sh))
                            && (m32 >> (32 - k_sh)) == 0
                        {
                            self.insts[i as usize].op = Op::Bin(Bin::And, x, kv);
                            *changed = true;
                            return None;
                        }
                        if m32 < u32::MAX && (m32 + 1).is_power_of_two() {
                            let k_bits = (m32 + 1).trailing_zeros();
                            // `and(Ubfe(w, off, x), (1 << k) - 1)` -> `Ubfe(k, off, x)` when `k < w`,
                            // or `inner` when `k >= w`.
                            if let Some(&[op_v, w_v, off_v, val_v]) =
                                self.call_args(inner, "dx.op.tertiary.i32")
                                && self.int_value(op_v) == Some(52)
                                && let Some(w) = self.int_value(w_v)
                                && (1..32).contains(&w)
                            {
                                let w32 = w as u32;
                                if k_bits >= w32 {
                                    return Some(inner);
                                }
                                if let V::Inst(ui) = inner
                                    && let Op::Call(uf, _) = self.insts[ui as usize].op
                                {
                                    let kw = self.i32(k_bits);
                                    self.insts[i as usize].op =
                                        Op::Call(uf, vec![op_v, kw, off_v, val_v]);
                                    *changed = true;
                                    return None;
                                }
                            }
                            if self.u32_upper_bound(inner, 4) <= m32 {
                                return Some(inner);
                            }
                            if let V::Inst(ai) = inner
                                && let Op::Bin(Bin::Add | Bin::Or, x, y) = self.insts[ai as usize].op
                            {
                                let p_bits = (m32 + 1).trailing_zeros();
                                let rem = if self.low_zero_bits(x) >= p_bits {
                                    Some(y)
                                } else if self.low_zero_bits(y) >= p_bits {
                                    Some(x)
                                } else {
                                    None
                                };
                                if let Some(other) = rem {
                                    if self.u32_upper_bound(other, 4) <= m32 {
                                        return Some(other);
                                    }
                                    self.insts[i as usize].op = Op::Bin(Bin::And, other, kv);
                                    *changed = true;
                                    return None;
                                }
                            }
                        }
                    }
                    (Bin::Mul, _, Some(kb))
                        if bits == 32 && kb > 1 && (kb as u32).is_power_of_two() =>
                    {
                        let shift = self.k(ty, 32, u64::from((kb as u32).trailing_zeros()));
                        self.insts[i as usize].op = Op::Bin(Bin::Shl, a, shift);
                        *changed = true;
                        return None;
                    }
                    (Bin::Mul, Some(ka), _)
                        if bits == 32 && ka > 1 && (ka as u32).is_power_of_two() =>
                    {
                        let shift = self.k(ty, 32, u64::from((ka as u32).trailing_zeros()));
                        self.insts[i as usize].op = Op::Bin(Bin::Shl, b, shift);
                        *changed = true;
                        return None;
                    }
                    (Bin::UDiv, _, Some(kb))
                        if bits == 32 && kb > 1 && (kb as u32).is_power_of_two() =>
                    {
                        let shift = self.k(ty, 32, u64::from((kb as u32).trailing_zeros()));
                        self.insts[i as usize].op = Op::Bin(Bin::LShr, a, shift);
                        *changed = true;
                        return None;
                    }
                    (Bin::URem, _, Some(kb))
                        if bits == 32 && kb != 0 && (kb as u32).is_power_of_two() =>
                    {
                        let m = self.k(ty, 32, kb - 1);
                        self.insts[i as usize].op = Op::Bin(Bin::And, a, m);
                        *changed = true;
                        return None;
                    }
                    (Bin::Or, _, Some(m)) if m == all => return Some(b),
                    (Bin::Or, Some(m), _) if m == all => return Some(a),
                    (Bin::And | Bin::Or, _, _) if a == b => return Some(a),
                    (Bin::And | Bin::Or, _, _) => {
                        if bits == 1
                            && (self.bool_not(a) == Some(b) || self.bool_not(b) == Some(a))
                        {
                            return Some(self.bool(op == Bin::Or));
                        }
                        // Idempotent absorption: `a & (a & b) -> a & b`, `a | (a | b) -> a | b`.
                        if let Some(&Op::Bin(op2, x, y)) = self.op_of(a)
                            && op2 == op
                            && (x == b || y == b)
                        {
                            return Some(a);
                        }
                        if let Some(&Op::Bin(op2, x, y)) = self.op_of(b)
                            && op2 == op
                            && (x == a || y == a)
                        {
                            return Some(b);
                        }
                    }
                    (Bin::Sub | Bin::Xor, _, _) if a == b => return Some(self.k(ty, bits, 0)),
                    (Bin::Add, None, None) => {
                        if let (Some(x1), Some(x2)) =
                            (self.match_mbcnt_clamped_32(a), self.match_mbcnt_excess_32(b))
                            && x1 == x2
                        {
                            return Some(x1);
                        }
                        if let (Some(x1), Some(x2)) =
                            (self.match_mbcnt_clamped_32(b), self.match_mbcnt_excess_32(a))
                            && x1 == x2
                        {
                            return Some(x1);
                        }
                        let countbits_zero_select = |v: V| -> Option<(u32, V, V, bool, V)> {
                            let V::Inst(ci) = v else { return None };
                            let Op::Call(f, args) = &self.insts[ci as usize].op else {
                                return None;
                            };
                            if self.funcs[*f as usize].name != "dx.op.unaryBits.i32" {
                                return None;
                            }
                            let [op_v, sel_v] = args.as_slice() else {
                                return None;
                            };
                            if self.int_k(*op_v) != Some((32, 31)) {
                                return None;
                            }
                            let V::Inst(si) = *sel_v else { return None };
                            let Op::Select(c, t, f_arm) = self.insts[si as usize].op else {
                                return None;
                            };
                            if self.int_k(t) == Some((32, 0)) {
                                Some((*f, *op_v, c, false, f_arm))
                            } else if self.int_k(f_arm) == Some((32, 0)) {
                                Some((*f, *op_v, c, true, t))
                            } else {
                                None
                            }
                        };
                        if let (
                            Some((f, op_v, ca, xa_on_true, xa)),
                            Some((_, _, cb, xb_on_true, xb)),
                        ) = (countbits_zero_select(a), countbits_zero_select(b))
                            && ca == cb
                            && xa == xb
                            && xa_on_true != xb_on_true
                        {
                            self.insts[i as usize].op = Op::Call(f, vec![op_v, xa]);
                            *changed = true;
                            return None;
                        }
                    }
                    _ => {}
                }
                if op == Bin::LShr
                    && bits == 32
                    && let Some(kb) = kb.filter(|&n| n > 0 && n < 32)
                    && let Some(&Op::Bin(Bin::Or, x, y)) = self.op_of(a)
                {
                    let low_cap = (1u32 << (kb as u32)) - 1;
                    let stripped = if self.u32_upper_bound(x, 4) <= low_cap {
                        Some(y)
                    } else if self.u32_upper_bound(y, 4) <= low_cap {
                        Some(x)
                    } else {
                        None
                    };
                    if let Some(other) = stripped {
                        self.insts[i as usize].op = Op::Bin(Bin::LShr, other, b);
                        *changed = true;
                        a = other;
                    }
                }
                if op == Bin::LShr
                    && let Some(kb) = kb.filter(|&n| n < u64::from(bits))
                    && let Some(&Op::Bin(Bin::Shl, x, left)) = self.op_of(a)
                    && let Some((w, ka)) = self.int_k(left)
                    && w == bits
                {
                    if bits == 32
                        && ka > 0
                        && ka <= kb
                        && self.u32_upper_bound(x, 4) <= (u32::MAX >> (ka as u32))
                    {
                        if ka == kb {
                            return Some(x);
                        }
                        let diff = self.k(ty, 32, kb - ka);
                        self.insts[i as usize].op = Op::Bin(Bin::LShr, x, diff);
                        *changed = true;
                        return None;
                    }
                    if ka == kb {
                        let low = self.k(ty, bits, all >> kb);
                        self.insts[i as usize].op = Op::Bin(Bin::And, x, low);
                        *changed = true;
                        return None;
                    }
                }
                if op == Bin::Add
                    && let Some((inner_v, k2)) = match (ka, kb) {
                        (None, Some(k)) => Some((a, k)),
                        (Some(k), None) => Some((b, k)),
                        _ => None,
                    }
                    && let Some((x, k_inner)) = self.split_add_sub_k(bits, inner_v)
                {
                    let net = k_inner.wrapping_add(k2) & all;
                    if net == 0 {
                        return Some(x);
                    }
                    let kv = self.k(ty, bits, net);
                    self.insts[i as usize].op = Op::Bin(Bin::Add, x, kv);
                    *changed = true;
                    return None;
                }
                if op == Bin::Sub
                    && let Some(k2) = kb
                    && let Some((x, k_inner)) = self.split_add_sub_k(bits, a)
                {
                    let net = k_inner.wrapping_sub(k2) & all;
                    if net == 0 {
                        return Some(x);
                    }
                    let kv = self.k(ty, bits, net);
                    self.insts[i as usize].op = Op::Bin(Bin::Add, x, kv);
                    *changed = true;
                    return None;
                }
                // Reassociate constant pairs: `(x op k1) op k2 -> x op (k1 op k2)`.
                if matches!(op, Bin::And | Bin::Or | Bin::Xor) {
                    let (inner_v, k2) = match (ka, kb) {
                        (None, Some(k)) => (a, k),
                        (Some(k), None) => (b, k),
                        _ => return None,
                    };
                    if let V::Inst(j) = inner_v
                        && let Op::Bin(op2, x, y) = self.insts[j as usize].op
                        && op2 == op
                    {
                        let pair = match (self.int_k(x), self.int_k(y)) {
                            (None, Some((_, k1))) => Some((x, k1)),
                            (Some((_, k1)), None) => Some((y, k1)),
                            _ => None,
                        };
                        if let Some((base, k1)) = pair {
                            let combined = match op {
                                Bin::And => k1 & k2,
                                Bin::Or => k1 | k2,
                                Bin::Xor => k1 ^ k2,
                                _ => unreachable!(),
                            };
                            if matches!(op, Bin::Or | Bin::Xor) && combined == 0 {
                                return Some(base);
                            }
                            if op == Bin::And && combined == all {
                                return Some(base);
                            }
                            if op == Bin::And && combined == 0 {
                                return Some(self.k(ty, bits, 0));
                            }
                            let kc = self.k(ty, bits, combined);
                            self.insts[i as usize].op = Op::Bin(op, base, kc);
                            *changed = true;
                        }
                    }
                }
                None
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                if let (V::Const(x), V::Const(y)) = (a, b)
                    && let (Const::Float(x), Const::Float(y)) =
                        (&self.consts[x as usize].1, &self.consts[y as usize].1)
                {
                    let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                    let unordered = x.is_nan() || y.is_nan();
                    // Bits 0-2 of a predicate: equal, greater, less; bit 3:
                    // or unordered.
                    let holds = if unordered {
                        p & 8 != 0
                    } else {
                        (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                    };
                    return Some(self.bool(holds));
                }
                // `x == ±0` is false where `x` is never ±0, a denormal, ±Inf or NaN: no
                // denormal mode makes such an `x` equal zero.
                if p == pred::OEQ
                    && let Some(x) = self.zero_tested(a, b)
                    && self.is_provably_nonzero_finite_f32(x)
                {
                    return Some(self.bool(false));
                }
                None
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bits: u32| {
                    let (sx, sy) = (signed(bits, x), signed(bits, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                    return Some(self.bool(holds(x, y, bits)));
                }
                if a == b {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                if let Some((32, kb)) = self.int_k(b) {
                    let ub = self.u32_upper_bound(a, 4);
                    if ub < kb as u32 {
                        return match p {
                            pred::IULT | pred::IULE | pred::NE => Some(self.bool(true)),
                            pred::IUGE | pred::IUGT | pred::EQ => Some(self.bool(false)),
                            _ => None,
                        };
                    }
                }
                // A bit widened and tested again is the bit.
                if p == pred::NE
                    && self.int_k(b).is_some_and(|k| k.1 == 0)
                    && let V::Inst(z) = a
                    && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                if matches!(p, pred::EQ | pred::NE) {
                    for (cand, other) in [(a, b), (b, a)] {
                        if self.int_k(other) == Some((32, 0))
                            && let V::Inst(ci) = cand
                            && let Op::Call(f, args) = &self.insts[ci as usize].op
                            && self.funcs[*f as usize].name == "dx.op.unaryBits.i32"
                            && let [op_v, x] = args.as_slice()
                            && self.int_k(*op_v) == Some((32, 31))
                        {
                            self.insts[i as usize].op = Op::Cmp(p, *x, other);
                            *changed = true;
                            return None;
                        }
                        if self.int_k(other) == Some((32, 0))
                            && let V::Inst(ci) = cand
                            && let Op::Call(f, args) = &self.insts[ci as usize].op
                            && self.funcs[*f as usize].name == "dx.op.binary.i32"
                            && let [op_v, x, k_v] = args.as_slice()
                            && self.int_k(*op_v) == Some((32, 40))
                            && (self.int_k(*k_v).is_some_and(|(kb, kv)| kb == 32 && kv != 0)
                                || self.int_k(*x).is_some_and(|(kb, kv)| kb == 32 && kv != 0))
                        {
                            let val = if self.int_k(*k_v).is_some_and(|(kb, kv)| kb == 32 && kv != 0)
                            {
                                *x
                            } else {
                                *k_v
                            };
                            self.insts[i as usize].op = Op::Cmp(p, val, other);
                            *changed = true;
                            return None;
                        }
                        if let Some((bits_k, k)) = self.int_k(other)
                            && let V::Inst(si) = cand
                            && let Op::Select(c, t, f) = self.insts[si as usize].op
                            && let (Some((bits_t, kt)), Some((bits_f, kf))) =
                                (self.int_k(t), self.int_k(f))
                            && bits_t == bits_k
                            && bits_f == bits_k
                            && self.int_bits(self.type_of(c)) == Some(1)
                        {
                            if k == kt && k != kf {
                                if p == pred::EQ {
                                    return Some(c);
                                }
                                let bt = self.bool(true);
                                self.insts[i as usize].op = Op::Bin(Bin::Xor, c, bt);
                                *changed = true;
                                return None;
                            }
                            if k == kf && k != kt {
                                if p == pred::NE {
                                    return Some(c);
                                }
                                let bt = self.bool(true);
                                self.insts[i as usize].op = Op::Bin(Bin::Xor, c, bt);
                                *changed = true;
                                return None;
                            }
                            if k != kt && k != kf {
                                return Some(self.bool(p == pred::NE));
                            }
                        }
                    }
                }
                None
            }
            Op::Select(mut c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                let mut inner = false;
                // `select (xor c, true), t, f` -> `select c, f, t`.
                while let V::Inst(ci) = c
                    && let Op::Bin(Bin::Xor, x, y) = self.insts[ci as usize].op
                {
                    let next = match (self.int_k(x), self.int_k(y)) {
                        (None, Some((1, 1))) => Some(x),
                        (Some((1, 1)), None) => Some(y),
                        _ => None,
                    };
                    let Some(orig_c) = next else { break };
                    c = orig_c;
                    std::mem::swap(&mut t, &mut f);
                    inner = true;
                }
                // Under the same condition an inner select is one of its
                // operands (two guarded writes of one register in a row).
                while let V::Inst(x) = t
                    && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(x) = f
                    && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(32)
                    && let V::Inst(ci) = c
                    && let Op::Cmp(p, x, kv) = self.insts[ci as usize].op
                    && let Some((32, k)) = self.int_k(kv)
                {
                    let is_umin_k = match p {
                        pred::IUGE | pred::IUGT => t == kv && f == x,
                        pred::IULT | pred::IULE => t == x && f == kv,
                        _ => false,
                    };
                    if is_umin_k && u64::from(self.u32_upper_bound(x, 4)) <= k {
                        return Some(x);
                    }
                }
                if self.int_bits(ty) == Some(1) && self.int_bits(self.type_of(c)) == Some(1) {
                    let kt = self.int_k(t).map(|k| k.1);
                    let kf = self.int_k(f).map(|k| k.1);
                    match (kt, kf) {
                        (Some(1), Some(0)) => return Some(c),
                        (Some(0), Some(1)) => {
                            let one = self.bool(true);
                            self.insts[i as usize].op = Op::Bin(Bin::Xor, c, one);
                            *changed = true;
                            return None;
                        }
                        (_, Some(0)) => {
                            self.insts[i as usize].op = Op::Bin(Bin::And, c, t);
                            *changed = true;
                            return None;
                        }
                        (Some(1), _) => {
                            self.insts[i as usize].op = Op::Bin(Bin::Or, c, f);
                            *changed = true;
                            return None;
                        }
                        _ => {}
                    }
                }
                // `legacy_mul`'s `select(c, +0.0, x * y)`, without the zero tests that cannot
                // change its value.
                if self.types[ty.0 as usize] == TypeDef::Float
                    && self.float_k(t).is_some_and(|k| k.to_bits() == 0)
                    && let V::Inst(m_id) = f
                    && self.insts[m_id as usize].ty == ty
                    && let Op::Bin(Bin::Mul, ma, mb) = self.insts[m_id as usize].op
                {
                    match self.legacy_mul_guard(c, ma, mb, fast_fp) {
                        LegacyGuard::Product => return Some(f),
                        LegacyGuard::Only(z) => {
                            c = z;
                            inner = true;
                        }
                        LegacyGuard::Keep => {}
                    }
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            Op::Cast(op, x) => {
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if let Some(v) = self.fold_bitcast(x, ty) {
                            return Some(v);
                        }
                        // Retype the select only when both casts cancel or
                        // fold to constants, so this introduces no new casts.
                        if let Some(&Op::Select(c, a, b)) = self.op_of(x)
                            && let Some(a) = self.fold_bitcast(a, ty)
                            && let Some(b) = self.fold_bitcast(b, ty)
                        {
                            self.insts[i as usize].op = Op::Select(c, a, b);
                            *changed = true;
                        }
                        None
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        // Widened and narrowed again, or masking/merging high bits before truncating.
                        if op == Cast::Trunc {
                            if let Some((Cast::ZExt | Cast::SExt, z)) = through
                                && self.type_of(z) == ty
                            {
                                return Some(z);
                            }
                            if to < 32
                                && self.int_bits(self.type_of(x)) == Some(32)
                                && let V::Inst(xi) = x
                            {
                                let all_to = mask(to);
                                match self.insts[xi as usize].op {
                                    Op::Bin(Bin::And, a, b) => {
                                        if self.int_k(b).is_some_and(|(_, k)| (k & all_to) == all_to)
                                        {
                                            self.insts[i as usize].op = Op::Cast(Cast::Trunc, a);
                                            *changed = true;
                                            return None;
                                        }
                                        if self.int_k(a).is_some_and(|(_, k)| (k & all_to) == all_to)
                                        {
                                            self.insts[i as usize].op = Op::Cast(Cast::Trunc, b);
                                            *changed = true;
                                            return None;
                                        }
                                    }
                                    Op::Bin(Bin::Or, a, b) => {
                                        if self.low_zero_bits(a) >= to {
                                            self.insts[i as usize].op = Op::Cast(Cast::Trunc, b);
                                            *changed = true;
                                            return None;
                                        }
                                        if self.low_zero_bits(b) >= to {
                                            self.insts[i as usize].op = Op::Cast(Cast::Trunc, a);
                                            *changed = true;
                                            return None;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        None
                    }
                    _ => None,
                }
            }
            Op::Extract(V::Inst(agg), idx) => {
                if let Op::Call(f, _) = &self.insts[agg as usize].op
                    && self.funcs[*f as usize].name == "dx.op.waveActiveBallot"
                {
                    let mw = crate::emit::lower::host_max_wave();
                    if (mw > 0 && mw <= 32 && idx >= 1) || (mw > 0 && mw <= 64 && idx >= 2) {
                        return Some(self.k(ty, 32, 0));
                    }
                }
                None
            }
            Op::Call(f, ref args) => {
                let name = self.funcs[f as usize].name.as_str();
                if name == "dx.op.unaryBits.i32"
                    && let [op_v, x] = args.as_slice()
                    && let Some((32, op_code @ (31 | 32))) = self.int_k(*op_v)
                {
                    if let Some((32, kx)) = self.int_k(*x) {
                        let res = match op_code {
                            31 => u64::from((kx as u32).count_ones()),
                            32 => {
                                let k32 = kx as u32;
                                if k32 == 0 {
                                    u64::from(u32::MAX)
                                } else {
                                    u64::from(k32.trailing_zeros())
                                }
                            }
                            _ => unreachable!(),
                        };
                        return Some(self.k(ty, 32, res));
                    }
                    if op_code == 31 {
                        let extract_low_mask_shift = |val: V| -> Option<V> {
                            let V::Inst(sub_i) = val else { return None };
                            let Op::Bin(Bin::Sub, shl_v, one_v) = self.insts[sub_i as usize].op
                            else {
                                return None;
                            };
                            if self.int_k(one_v) != Some((32, 1)) {
                                return None;
                            }
                            let V::Inst(shl_i) = shl_v else { return None };
                            let Op::Bin(Bin::Shl, one2_v, sh_v) = self.insts[shl_i as usize].op
                            else {
                                return None;
                            };
                            (self.int_k(one2_v) == Some((32, 1))).then_some(sh_v)
                        };
                        if let Some(sh_v) = extract_low_mask_shift(*x) {
                            if let V::Inst(sh_i) = sh_v
                                && let Op::Bin(Bin::And, _, m31) = self.insts[sh_i as usize].op
                                && self.int_k(m31) == Some((32, 31))
                            {
                                return Some(sh_v);
                            }
                            if self.u32_upper_bound(sh_v, 4) < 32 {
                                return Some(sh_v);
                            }
                        }
                        if let V::Inst(sel_i) = *x
                            && let Op::Select(cond, t, f_arm) = self.insts[sel_i as usize].op
                            && let V::Inst(cmp_i) = cond
                            && let Op::Cmp(p, below, k32) = self.insts[cmp_i as usize].op
                            && self.int_k(k32) == Some((32, 32))
                        {
                            let matches_low_mask = |val: V| -> bool {
                                let Some(sh_v) = extract_low_mask_shift(val) else {
                                    return false;
                                };
                                if sh_v == below {
                                    return true;
                                }
                                let V::Inst(and_i) = sh_v else { return false };
                                matches!(
                                    self.insts[and_i as usize].op,
                                    Op::Bin(Bin::And, b2, m31) if b2 == below && self.int_k(m31) == Some((32, 31))
                                )
                            };
                            let rewrite_select = if p == pred::IUGE
                                && self.int_k(t) == Some((32, 0xffff_ffff))
                                && matches_low_mask(f_arm)
                            {
                                Some(Op::Select(cond, k32, below))
                            } else if p == pred::IULT
                                && self.int_k(f_arm) == Some((32, 0xffff_ffff))
                                && matches_low_mask(t)
                            {
                                Some(Op::Select(cond, below, k32))
                            } else {
                                None
                            };
                            if let Some(op) = rewrite_select {
                                self.insts[i as usize].op = op;
                                *changed = true;
                                return None;
                            }
                        }
                    }
                }
                if name == "dx.op.unary.i32"
                    && let [op_v, x] = args.as_slice()
                    && self.int_k(*op_v) == Some((32, 30))
                    && let Some((32, kx)) = self.int_k(*x)
                {
                    return Some(self.k(ty, 32, u64::from((kx as u32).reverse_bits())));
                }
                if name == "dx.op.createHandleFromHeap"
                    && !keep_nu.get(i as usize).copied().unwrap_or(false)
                    && let Some(&idx) = args.get(1)
                    && let Some(&nu) = args.get(3)
                    && self.int_k(nu) == Some((1, 1))
                    && self.is_wave_uniform_handle_index(def_block, block, idx)
                {
                    let f_false = self.bool(false);
                    if let Op::Call(_, ref mut mut_args) = self.insts[i as usize].op {
                        mut_args[3] = f_false;
                        *changed = true;
                    }
                    return None;
                }
                if name == "dx.op.binary.i32"
                    && let &[opcode, a, b] = args.as_slice()
                    && self.int_bits(ty) == Some(32)
                {
                    let opcode = self.int_value(opcode)?;
                    if !matches!(opcode, 37..=40) {
                        return None;
                    }
                    if a == b {
                        return Some(a);
                    }
                    for (val, k) in [(a, b), (b, a)] {
                        if let Some((_, kv)) = self.int_k(k) {
                            match (opcode, kv as u32) {
                                (39, 0) | (40, u32::MAX) => return Some(val),
                                (39, u32::MAX) | (40, 0) => return Some(k),
                                (37, 0x8000_0000) | (38, 0x7FFF_FFFF) => return Some(val),
                                (37, 0x7FFF_FFFF) | (38, 0x8000_0000) => return Some(k),
                                _ => {}
                            }
                        }
                    }
                    let ((_, x), (_, y)) = (self.int_k(a)?, self.int_k(b)?);
                    let keep_a = match opcode {
                        37 => (x as i32) >= (y as i32),
                        38 => (x as i32) <= (y as i32),
                        39 => x >= y,
                        _ => x <= y,
                    };
                    return Some(if keep_a { a } else { b });
                }
                if name == "dx.op.tertiary.i32"
                    && let &[opcode, a, b, c] = args.as_slice()
                    && self.int_bits(ty) == Some(32)
                {
                    let opcode = self.int_value(opcode)?;
                    if matches!(opcode, 48 | 49) {
                        let (ka, kb, kc) =
                            (self.int_value(a), self.int_value(b), self.int_value(c));
                        self.insts[i as usize].op = match (ka, kb, kc) {
                            (Some(x), Some(y), Some(z)) => {
                                return Some(self.i32(
                                    (x as u32).wrapping_mul(y as u32).wrapping_add(z as u32),
                                ));
                            }
                            (Some(0), _, _) | (_, Some(0), _) => return Some(c),
                            (Some(1), _, _) => Op::Bin(Bin::Add, b, c),
                            (_, Some(1), _) => Op::Bin(Bin::Add, a, c),
                            (_, _, Some(0)) => Op::Bin(Bin::Mul, a, b),
                            _ => return None,
                        };
                        *changed = true;
                        return None;
                    }
                    // Ubfe(width, offset, value): constant-fold or collapse Ubfe(w, off, x << off) -> x & mask.
                    if opcode == 52
                        && let (Some(w), Some(off)) = (self.int_value(a), self.int_value(b))
                        && w < 32
                        && off < 32
                    {
                        let (w, off) = (w as u32, off as u32);
                        if w == 0 {
                            return Some(self.i32(0));
                        }
                        if let Some(val) = self.int_value(c) {
                            let v = val as u32;
                            let res = if w + off < 32 {
                                (v << (32 - w - off)) >> (32 - w)
                            } else {
                                v >> off
                            };
                            return Some(self.i32(res));
                        }
                        if off > 0
                            && let V::Inst(ci) = c
                            && let Op::Bin(Bin::Shl, x, sk) = self.insts[ci as usize].op
                            && self.int_k(sk) == Some((32, u64::from(off)))
                        {
                            let eff_w = w.min(32 - off);
                            let m = self.i32((1u32 << eff_w) - 1);
                            self.insts[i as usize].op = Op::Bin(Bin::And, x, m);
                            *changed = true;
                            return None;
                        }
                    }
                }
                if name == "dx.op.binary.f32"
                    && let [op_v, a, b] = args.as_slice()
                    && let Some((32, op_code @ (35 | 36))) = self.int_k(*op_v)
                {
                    let (a, b) = (*a, *b);
                    if let (Some(ka), Some(kb)) = (self.float_k(a), self.float_k(b))
                        && ka.is_finite()
                        && kb.is_finite()
                        && (fast_fp
                            || !(ka == 0.0 && kb == 0.0 && ka.to_bits() != kb.to_bits()))
                    {
                        let res = if op_code == 35 { ka.max(kb) } else { ka.min(kb) };
                        return Some(self.f32(res.to_bits()));
                    }
                    if a == b && (fast_fp || self.bounded(a, 4).is_some()) {
                        return Some(a);
                    }
                    if fast_fp {
                        for (v, k) in [(a, b), (b, a)] {
                            if let Some(k) = self.f32_value(k)
                                && (if op_code == 35 { k <= 0.0 } else { k >= 1.0 })
                                && self.is_unit_interval(v, 3)
                            {
                                return Some(v);
                            }
                        }
                        let other_code = if op_code == 35 { 36 } else { 35 };
                        let bin_f32 = |v: V, want: u64| -> Option<(V, V)> {
                            let V::Inst(vi) = v else { return None };
                            let Op::Call(vf, vargs) = &self.insts[vi as usize].op else {
                                return None;
                            };
                            if self.funcs[*vf as usize].name == "dx.op.binary.f32"
                                && let [vop, va, vb] = vargs.as_slice()
                                && self.int_k(*vop) == Some((32, want))
                            {
                                Some((*va, *vb))
                            } else {
                                None
                            }
                        };
                        // `FMin(FMax(x, k1), k2)` / `FMax(FMin(x, k1), k2)`:
                        // - If `k1 == 0.0, k2 == 1.0` (or `1.0, 0.0`): fold to `Saturate(x)`!
                        // - If `FMin(FMax(x, k1), k2)` with `k2 <= k1`: always `k2`!
                        // - If `FMax(FMin(x, k1), k2)` with `k2 >= k1`: always `k2`!
                        for (inner_v, outer_k_v) in [(a, b), (b, a)] {
                            if let Some(k2) = self.float_k(outer_k_v)
                                && k2.is_finite()
                                && let Some((ia, ib)) = bin_f32(inner_v, other_code)
                            {
                                for (x, inner_k_v) in [(ia, ib), (ib, ia)] {
                                    if let Some(k1) = self.float_k(inner_k_v)
                                        && k1.is_finite()
                                    {
                                        if (op_code == 36 && k1 == 0.0 && k2 == 1.0)
                                            || (op_code == 35 && k1 == 1.0 && k2 == 0.0)
                                        {
                                            let f32t = self.float();
                                            let i32t = self.int(32);
                                            let sig = self.func_ty(f32t, vec![i32t, f32t]);
                                            let V::Func(uf) = self.function(
                                                "dx.op.unary.f32",
                                                sig,
                                                Some(Attr::ReadNone),
                                                false,
                                            ) else {
                                                unreachable!()
                                            };
                                            let k7 = self.i32(7);
                                            self.insts[i as usize].op = Op::Call(uf, vec![k7, x]);
                                            *changed = true;
                                            return None;
                                        }
                                        if (op_code == 36 && k2.total_cmp(&k1).is_le())
                                            || (op_code == 35 && k2.total_cmp(&k1).is_ge())
                                        {
                                            return Some(self.f32(k2.to_bits()));
                                        }
                                    }
                                }
                            }
                        }
                        // GCN `v_med3_f32(x, lo, hi)` with constant bounds `lo <= hi`:
                        // `FMax(FMin(x, lo), FMin(FMax(x, lo), hi))` -> `FMin(FMax(x, lo), hi)`
                        // and dual `FMin(FMax(x, hi), FMax(FMin(x, hi), lo))` -> `FMax(FMin(x, hi), lo)`.
                        for (clamp_side, inner_side) in [(b, a), (a, b)] {
                            if let Some((ca, cb)) = bin_f32(clamp_side, other_code)
                                && let Some((pa, pb)) = bin_f32(inner_side, other_code)
                            {
                                for (mx_v, k2_v) in [(ca, cb), (cb, ca)] {
                                    if let Some(k2) = self.float_k(k2_v)
                                        && k2.is_finite()
                                        && let Some((ma, mb)) = bin_f32(mx_v, op_code)
                                    {
                                        for (x1, k1_v) in [(ma, mb), (mb, ma)] {
                                            if let Some(k1) = self.float_k(k1_v)
                                                && k1.is_finite()
                                                && ((op_code == 35 && k1 <= k2)
                                                    || (op_code == 36 && k1 >= k2))
                                            {
                                                let matches_p = (pa == x1
                                                    && self.float_k(pb) == Some(k1))
                                                    || (pb == x1 && self.float_k(pa) == Some(k1));
                                                if matches_p {
                                                    return Some(clamp_side);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        // Also catch the post-saturate form of `v_med3_f32(x, 0.0, 1.0)`:
                        // `FMax(FMin(x, k), Saturate(x))` with `k <= 0.0` -> `Saturate(x)`
                        // `FMin(FMax(x, k), Saturate(x))` with `k >= 1.0` -> `Saturate(x)`
                        for (sat_side, inner_side) in [(b, a), (a, b)] {
                            if let V::Inst(si) = sat_side
                                && let Op::Call(sf, sargs) = &self.insts[si as usize].op
                                && self.funcs[*sf as usize].name == "dx.op.unary.f32"
                                && let [sop, sx] = sargs.as_slice()
                                && self.int_k(*sop) == Some((32, 7))
                                && let Some((pa, pb)) = bin_f32(inner_side, other_code)
                            {
                                let matches_bound = [(pa, pb), (pb, pa)].into_iter().any(|(px, pk)| {
                                    px == *sx
                                        && self.float_k(pk).is_some_and(|k| {
                                            k.is_finite() && ((op_code == 35 && k <= 0.0) || (op_code == 36 && k >= 1.0))
                                        })
                                });
                                if matches_bound {
                                    return Some(sat_side);
                                }
                            }
                        }
                    }
                    let same_op = |v: V| -> Option<(V, V)> {
                        let V::Inst(vi) = v else { return None };
                        let Op::Call(vf, vargs) = &self.insts[vi as usize].op else {
                            return None;
                        };
                        if self.funcs[*vf as usize].name == "dx.op.binary.f32"
                            && let [vop, va, vb] = vargs.as_slice()
                            && self.int_k(*vop) == Some((32, op_code))
                        {
                            Some((*va, *vb))
                        } else {
                            None
                        }
                    };
                    if let Some((ia, ib)) = same_op(a)
                        && (ia == b || ib == b)
                    {
                        return Some(a);
                    }
                    if let Some((ia, ib)) = same_op(b)
                        && (ia == a || ib == a)
                    {
                        return Some(b);
                    }
                    for (nested, outer_k_v) in [(a, b), (b, a)] {
                        if let Some(k2) = self.float_k(outer_k_v)
                            && k2.is_finite()
                            && let Some((ia, ib)) = same_op(nested)
                        {
                            for (inner_x, inner_k_v) in [(ia, ib), (ib, ia)] {
                                if let Some(k1) = self.float_k(inner_k_v)
                                    && k1.is_finite()
                                    && (fast_fp
                                        || !(k1 == 0.0
                                            && k2 == 0.0
                                            && k1.to_bits() != k2.to_bits()))
                                {
                                    let merged_k =
                                        if op_code == 35 { k1.max(k2) } else { k1.min(k2) };
                                    let kv = self.f32(merged_k.to_bits());
                                    if let Op::Call(_, ref mut mut_args) =
                                        self.insts[i as usize].op
                                    {
                                        mut_args[1] = inner_x;
                                        mut_args[2] = kv;
                                        *changed = true;
                                    }
                                    return None;
                                }
                            }
                        }
                    }
                    return None;
                }
                if name == "dx.op.tertiary.f32"
                    && let &[opcode, a, b, c] = args.as_slice()
                    && self.int_k(opcode) == Some((32, 46))
                {
                    if fast_fp {
                        let fa = self.f32_value(a).filter(|x| x.is_finite());
                        let fb = self.f32_value(b).filter(|x| x.is_finite());
                        let fc = self.f32_value(c).filter(|x| x.is_finite());
                        if let (Some(x), Some(y), Some(z)) = (fa, fb, fc) {
                            let r = x.mul_add(y, z);
                            if r.is_finite() {
                                return Some(self.f32(r.to_bits()));
                            }
                        }
                        if fa == Some(0.0) || fb == Some(0.0) {
                            return Some(c);
                        }
                        if fa == Some(1.0) {
                            self.insts[i as usize].op = Op::Bin(Bin::Add, b, c);
                            *changed = true;
                            return None;
                        }
                        if fb == Some(1.0) {
                            self.insts[i as usize].op = Op::Bin(Bin::Add, a, c);
                            *changed = true;
                            return None;
                        }
                        if fc == Some(0.0) {
                            self.insts[i as usize].op = Op::Bin(Bin::Mul, a, b);
                            *changed = true;
                            return None;
                        }
                        // Fold sign negations into constants or cancel double negation:
                        // `FMad(-a, -b, c) -> FMad(a, b, c)`
                        // `FMad(-a, k, c) -> FMad(a, -k, c)`
                        if let (Some(na), Some(nb)) = (self.negated_float(a), self.negated_float(b))
                        {
                            if let Op::Call(_, ref mut mut_args) = self.insts[i as usize].op {
                                mut_args[1] = na;
                                mut_args[2] = nb;
                                *changed = true;
                            }
                            return None;
                        }
                        if let (Some(na), Some(kb)) = (self.negated_float(a), fb) {
                            let neg_k = self.f32((-kb).to_bits());
                            if let Op::Call(_, ref mut mut_args) = self.insts[i as usize].op {
                                mut_args[1] = na;
                                mut_args[2] = neg_k;
                                *changed = true;
                            }
                            return None;
                        }
                        if let (Some(ka), Some(nb)) = (fa, self.negated_float(b)) {
                            let neg_k = self.f32((-ka).to_bits());
                            if let Op::Call(_, ref mut mut_args) = self.insts[i as usize].op {
                                mut_args[1] = neg_k;
                                mut_args[2] = nb;
                                *changed = true;
                            }
                            return None;
                        }
                    } else if let (Some(ka), Some(kb), Some(kc)) =
                        (self.float_k(a), self.float_k(b), self.float_k(c))
                        && ka.is_finite()
                        && kb.is_finite()
                        && kc.is_finite()
                    {
                        let res = ka.mul_add(kb, kc);
                        if res != 0.0
                            || ((ka.is_sign_negative() ^ kb.is_sign_negative())
                                == kc.is_sign_negative())
                        {
                            return Some(self.f32(res.to_bits()));
                        }
                    }
                    return None;
                }
                if fast_fp
                    && name == "dx.op.unary.f32"
                    && let &[opcode, a] = args.as_slice()
                {
                    let op = self.int_value(opcode);
                    if op == Some(7) {
                        if let Some(x) = self.f32_value(a).filter(|v| v.is_finite()) {
                            return Some(self.f32(x.clamp(0.0, 1.0).to_bits()));
                        }
                        if self.unary_float_arg(a, 7).is_some() {
                            return Some(a);
                        }
                        if let Some(&[inner_op, x, y]) = self.call_args(a, "dx.op.binary.f32")
                            && self.int_value(inner_op) == Some(35)
                        {
                            for (v, lower) in [(x, y), (y, x)] {
                                if self.f32_value(lower).is_some_and(|k| k <= 0.0) {
                                    self.insts[i as usize].op = Op::Call(f, vec![opcode, v]);
                                    *changed = true;
                                    break;
                                }
                            }
                        }
                    } else if op == Some(6) {
                        if let Some(x) = self.f32_value(a).filter(|v| v.is_finite()) {
                            return Some(self.f32(x.abs().to_bits()));
                        }
                        if self.unary_float_arg(a, 6).is_some() {
                            return Some(a);
                        }
                        if let Some(v) = self.negated_float(a) {
                            self.insts[i as usize].op = Op::Call(f, vec![opcode, v]);
                            *changed = true;
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn unary_float_arg(&self, v: V, opcode: i64) -> Option<V> {
        let &[code, x] = self.call_args(v, "dx.op.unary.f32")? else {
            return None;
        };
        (self.int_value(code) == Some(opcode)).then_some(x)
    }

    /// True if `v` is provably in `[0.0, 1.0]` (saturate, unit constant, select/phi of unit values).
    fn is_unit_interval(&self, v: V, depth: u32) -> bool {
        if let Some(k) = self.f32_value(v) {
            return (0.0..=1.0).contains(&k);
        }
        if self.unary_float_arg(v, 7).is_some() {
            return true;
        }
        if depth == 0 {
            return false;
        }
        match self.op_of(v) {
            Some(&Op::Select(_, a, b)) => {
                self.is_unit_interval(a, depth - 1) && self.is_unit_interval(b, depth - 1)
            }
            Some(Op::Phi(inc)) if !inc.is_empty() && inc.len() <= 4 => {
                inc.iter().all(|&(x, _)| self.is_unit_interval(x, depth - 1))
            }
            _ => false,
        }
    }

    /// True if pointer `ptr` resides in DXIL thread-group shared memory (`addrspace(3)` / LDS).
    #[inline]
    fn is_lds_ptr(&self, ptr: V) -> bool {
        matches!(self.types[self.type_of(ptr).0 as usize], TypeDef::Ptr(_, 3))
    }

    /// What kind of instruction `i` is for merging.
    pub(super) fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                // A constant table reads the same whatever is stored.
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() => Effect::Pure,
                    _ => Effect::Reads,
                }
            }
            Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => {
                if self.is_lds_ptr(*p) {
                    Effect::WritesLds
                } else {
                    Effect::WritesMem
                }
            }
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, _) => {
                if self.is_host_table_read(i) {
                    Effect::Pure
                } else {
                    effects
                        .get(*f as usize)
                        .copied()
                        .unwrap_or_else(|| effect(&self.funcs[*f as usize]))
                }
            }
        }
    }

    /// Whether the program holds a store to a buffer or an atomic (texture
    /// stores change no buffer).
    fn stores_to_buffers(&self, is_store: &[bool], has_store_fn: bool) -> bool {
        if !has_store_fn {
            return false;
        }
        self.blocks.iter().flat_map(|blk| &blk.body).any(|&i| {
            matches!(
                self.insts[i as usize].op,
                Op::Call(f, _) if is_store.get(f as usize).copied().unwrap_or(false)
            )
        })
    }

    /// True if `i` is `dx.op.waveReadLaneFirst.i32(118, arg)` whose `arg` is
    /// provably wave-uniform (`uni` from [`Self::wave_uniform_set`]).
    ///
    /// When `arg` is wave-uniform, `waveReadLaneFirst.i32` returns the same
    /// value regardless of active lane mask or intervening memory writes, while
    /// still forcing SGPR scalarization in front of `createHandleFromHeap`
    /// (`preserve_heap_first_lane`, `#151`/`#636`).
    fn is_uniform_wave_rlf_i32(&self, i: u32, uni: &[bool]) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        if self.funcs[*f as usize].name != "dx.op.waveReadLaneFirst.i32"
            || args.len() != 2
            || self.int_k(args[0]) != Some((32, 118))
        {
            return false;
        }
        match args[1] {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(u) => uni.get(u as usize).copied().unwrap_or(false),
        }
    }

    /// Extracts `((group, handle, index, element_offset), mask, is_f32)` for a
    /// `dx.op.rawBufferLoad.*` (opcode 139) with a constant non-zero component
    /// mask (`1..=15`) for wider-mask & cross-type (`.i32` <-> `.f32`) CSE
    /// (`known_raw` / `read_raw`). `.i32` and `.f32` share `group = 0`.
    fn raw_buf_load_info(
        &self,
        i: u32,
        raw_buf_load_ty: &[RawLoadTy],
    ) -> Option<((u32, V, V, V), u8, bool)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        let raw_ty = raw_buf_load_ty.get(*f as usize).copied().unwrap_or(RawLoadTy::None);
        if raw_ty == RawLoadTy::None || args.len() != 6 {
            return None;
        }
        if self.int_k(args[0]) != Some((32, 139)) {
            return None;
        }
        let (_, m) = self.int_k(args[4])?;
        let m = m as u8;
        if m == 0 || m > 15 {
            return None;
        }
        let (group, is_f32) = match raw_ty {
            RawLoadTy::I32 => (0u32, false),
            RawLoadTy::F32 => (0u32, true),
            RawLoadTy::Other => (*f + 1, false),
            RawLoadTy::None => unreachable!(),
        };
        Some(((group, args[1], args[2], args[3]), m, is_f32))
    }

    /// Extracts word 0 of `dx.op.annotateHandle`'s `ResourceProperties` for `handle`.
    fn handle_props_word0(&self, handle: V, annotate_fn: Option<u32>) -> Option<u32> {
        let V::Inst(h) = handle else {
            return None;
        };
        let Op::Call(annotate, a) = &self.insts[h as usize].op else {
            return None;
        };
        if let Some(expected) = annotate_fn {
            if *annotate != expected {
                return None;
            }
        } else if self
            .funcs
            .get(*annotate as usize)
            .is_none_or(|func| func.name != "dx.op.annotateHandle")
        {
            return None;
        }
        let V::Const(props) = *a.get(2)? else {
            return None;
        };
        let Const::Aggregate(words) = &self.consts[props as usize].1 else {
            return None;
        };
        let (32, w0) = self.int_k(V::Const(*words.first()?))? else {
            return None;
        };
        Some(w0 as u32)
    }

    /// True if `handle` is an annotated read-only buffer SRV (Typed=10, Raw=11,
    /// Structured=12) with zero UAV/ROV/coherent flags.
    fn is_readonly_buffer_srv_handle(&self, handle: V, annotate_fn: Option<u32>) -> bool {
        self.handle_props_word0(handle, annotate_fn)
            .is_some_and(|w0| (w0 & !0xFF) == 0 && matches!(w0, 10..=12))
    }

    /// True if `handle` is an annotated read-only texture SRV (kinds 1..=9)
    /// with zero UAV/ROV/coherent flags.
    fn is_readonly_texture_srv_handle(&self, handle: V, annotate_fn: Option<u32>) -> bool {
        self.handle_props_word0(handle, annotate_fn)
            .is_some_and(|w0| (w0 & !0xFF) == 0 && matches!(w0, 1..=9))
    }

    /// True if `handle` is an annotated plain RawBuffer UAV (`kind == 11`,
    /// UAV `0x1000` set, neither ROV `0x2000` nor globallycoherent `0x4000` set).
    fn is_plain_raw_uav_handle(&self, handle: V) -> bool {
        self.handle_props_word0(handle, None).is_some_and(|w0| {
            (w0 & 0xFF) == 11 && (w0 & 0x1000) != 0 && (w0 & (0x2000 | 0x4000)) == 0
        })
    }

    /// Classifies a read-only `dx.op.rawBufferLoad.*` (opcode 139) for
    /// cross-block [`DOM_LOADS`] CSE with normalized alignment (`align` omitted),
    /// wider-mask subsumption, and `.i32` <-> `.f32` cross-type CSE.
    fn raw_srv_dom_info(
        &self,
        i: u32,
        raw_buf_load_ty: &[RawLoadTy],
        annotate_fn: u32,
    ) -> Option<((u32, V, V, V), u8, bool)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        let raw_ty = raw_buf_load_ty.get(*f as usize).copied().unwrap_or(RawLoadTy::None);
        if raw_ty == RawLoadTy::None || args.len() != 6 || self.int_k(args[0]) != Some((32, 139)) {
            return None;
        }
        if self.handle_props_word0(args[1], Some(annotate_fn)) != Some(11) {
            return None;
        }
        let (_, m) = self.int_k(args[4])?;
        let m = m as u8;
        if m == 0 || m > 15 {
            return None;
        }
        let (group, is_f32) = match raw_ty {
            RawLoadTy::I32 => (0u32, false),
            RawLoadTy::F32 => (0u32, true),
            RawLoadTy::Other => (*f + 1, false),
            RawLoadTy::None => unreachable!(),
        };
        Some(((group, args[1], args[2], args[3]), m, is_f32))
    }

    /// Classifies a read-only `bufferLoad`, `textureLoad`, or explicit-LOD
    /// `sampleLevel` (never implicit-LOD `sample`/`sampleBias`/`sampleCmp`)
    /// for cross-block [`DOM_LOADS`] CSE, returning `(is_texture, func, key_args)`.
    fn other_dom_load_key(
        &self,
        i: u32,
        dom_kind: &[DomLoadKind],
        annotate_fn: u32,
        allow_buf: bool,
        allow_tex: bool,
    ) -> Option<(bool, u32, Vec<V>)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        match dom_kind.get(*f as usize).copied()? {
            DomLoadKind::RawBufferLoad if allow_buf => {
                // Full 6-arg DXIL rawBufferLoad is handled by `raw_srv_dom_info`
                // (normalized align + wider-mask subsumption); shorter synthetic
                // calls fall back to exact argument matching here.
                if args.len() < 2
                    || args.len() >= 6
                    || self.int_k(args[0]) != Some((32, 139))
                {
                    return None;
                }
                if self.handle_props_word0(args[1], Some(annotate_fn)) != Some(11) {
                    return None;
                }
                Some((false, *f, args[1..].to_vec()))
            }
            DomLoadKind::BufferLoad if allow_buf => {
                if args.len() != 4 || self.int_k(args[0]) != Some((32, 68)) {
                    return None;
                }
                if !self.is_readonly_buffer_srv_handle(args[1], Some(annotate_fn)) {
                    return None;
                }
                Some((false, *f, args[1..].to_vec()))
            }
            DomLoadKind::TextureLoad if allow_tex => {
                if args.len() < 2 || self.int_k(args[0]) != Some((32, 66)) {
                    return None;
                }
                if !self.is_readonly_texture_srv_handle(args[1], Some(annotate_fn)) {
                    return None;
                }
                Some((true, *f, args[1..].to_vec()))
            }
            DomLoadKind::SampleLevel if allow_tex => {
                if args.len() < 3 || self.int_k(args[0]) != Some((32, 62)) {
                    return None;
                }
                if !self.is_readonly_texture_srv_handle(args[1], Some(annotate_fn)) {
                    return None;
                }
                Some((true, *f, args[1..].to_vec()))
            }
            _ => None,
        }
    }

    fn call_args(&self, v: V, name: &str) -> Option<&[V]> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        self.funcs
            .get(*f as usize)
            .is_some_and(|func| func.name == name)
            .then_some(&args[..])
    }

    /// First register, last register, space and class of an annotated
    /// bound handle. A singleton with its literal index cannot alias a
    /// different binding.
    fn singleton_binding(&self, handle: V) -> Option<(u64, u64, u64)> {
        let [_, bound, _] = self.call_args(handle, "dx.op.annotateHandle")? else {
            return None;
        };
        let [_, V::Const(bind), index, nonuniform] =
            self.call_args(*bound, "dx.op.createHandleFromBinding")?
        else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[*bind as usize].1 else {
            return None;
        };
        let reg = |i: usize| self.int_k(V::Const(fields[i])).map(|(_, k)| k);
        if fields.len() != 4
            || self.int_k(*nonuniform) != Some((1, 0))
            || reg(0)? != reg(1)?
            || self.int_k(*index)?.1 != reg(0)?
        {
            return None;
        }
        Some((reg(0)?, reg(2)?, reg(3)?))
    }

    fn host_table_slot(&self, handle: V) -> Option<u8> {
        let (reg, space, class) = self.singleton_binding(handle)?;
        let reg = u8::try_from(reg).ok()?;
        (matches!(reg, SLOT_TABLES | SLOT_SHIFTS | SLOT_MEMORY | SLOT_STRIDES)
            && space == u64::from(ROOT_CBV_SPACE)
            && class == 0)
            .then_some(reg)
    }

    /// For a raw-buffer SRV `dx.op.rawBufferLoad.*` (`ResourceProperties` kind
    /// `11`), returns `(func, args, source_handle)` from `annotateHandle`.
    fn raw_srv_load(&self, i: u32) -> Option<(u32, &[V], V)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        if self
            .funcs
            .get(*f as usize)
            .is_none_or(|func| !func.name.starts_with("dx.op.rawBufferLoad."))
        {
            return None;
        }
        let V::Inst(handle) = *args.get(1)? else {
            return None;
        };
        let Op::Call(annotate, a) = &self.insts[handle as usize].op else {
            return None;
        };
        if self
            .funcs
            .get(*annotate as usize)
            .is_none_or(|func| func.name != "dx.op.annotateHandle")
        {
            return None;
        }
        let V::Const(props) = *a.get(2)? else {
            return None;
        };
        let Const::Aggregate(words) = &self.consts[props as usize].1 else {
            return None;
        };
        // RawBuffer SRV, no UAV/coherent/ROV flags.
        let src = *a.get(1)?;
        (self.int_k(V::Const(*words.first()?)) == Some((32, 11)))
            .then_some((*f, args.as_slice(), src))
    }

    /// Host-populated read-only root SRV tables (`SLOT_TABLES`, `SLOT_SHIFTS`,
    /// `SLOT_MEMORY`, `SLOT_STRIDES`) in [`ROOT_CBV_SPACE`] are never
    /// written or aliased by shaders, so reads from them are pure.
    fn is_host_table_read(&self, i: u32) -> bool {
        let Some((_, _, V::Inst(create))) = self.raw_srv_load(i) else {
            return false;
        };
        let Op::Call(f, args) = &self.insts[create as usize].op else {
            return false;
        };
        if self.funcs[*f as usize].name != "dx.op.createHandleFromBinding" {
            return false;
        }
        let Some(V::Const(bind)) = args.get(1) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[*bind as usize].1 else {
            return false;
        };
        let [lower, upper, space, kind] = fields.as_slice() else {
            return false;
        };
        let Some((32, slot)) = self.int_k(V::Const(*lower)) else {
            return false;
        };
        let Ok(slot_u8) = u8::try_from(slot) else {
            return false;
        };
        self.int_k(V::Const(*upper)) == Some((32, slot))
            && self.int_k(V::Const(*space)) == Some((32, u64::from(ROOT_CBV_SPACE)))
            && self.int_k(V::Const(*kind)) == Some((8, 0))
            && matches!(
                slot_u8,
                SLOT_TABLES | SLOT_SHIFTS | SLOT_MEMORY | SLOT_STRIDES
            )
    }

    // A block inherits its predecessors' last memory definition only when
    // they all agree. An unvisited back edge starts a new region at the
    // header. A write in the matching memory domain (or any barrier) on a
    // branch cuts reuse through the join. Block and instruction IDs use
    // disjoint ranges.
    fn fill_memory_regions(
        &self,
        tree: &Tree,
        effects: &[Effect],
        split_effects: bool,
        buf_entry: &mut Vec<usize>,
        buf_exit: &mut Vec<usize>,
        tex_entry: &mut Vec<usize>,
        tex_exit: &mut Vec<usize>,
    ) {
        let n = self.blocks.len();
        buf_entry.clear();
        buf_entry.extend(0..n);
        buf_exit.clear();
        buf_exit.resize(n, usize::MAX);
        tex_entry.clear();
        tex_entry.extend(0..n);
        tex_exit.clear();
        tex_exit.resize(n, usize::MAX);
        for &b in &tree.order {
            if let Some((&first_p, rest)) = tree.preds[b].split_first() {
                let br = buf_exit[first_p];
                if br != usize::MAX && rest.iter().all(|&p| buf_exit[p] == br) {
                    buf_entry[b] = br;
                }
                let tr = tex_exit[first_p];
                if tr != usize::MAX && rest.iter().all(|&p| tex_exit[p] == tr) {
                    tex_entry[b] = tr;
                }
            }
            let mut last_buf = buf_entry[b];
            let mut last_tex = tex_entry[b];
            for &i in &self.blocks[b].body {
                let c = self.class(effects, i);
                if c.writes_buf(split_effects) {
                    last_buf = n + i as usize;
                }
                if c.writes_tex(split_effects) {
                    last_tex = n + i as usize;
                }
            }
            buf_exit[b] = last_buf;
            tex_exit[b] = last_tex;
        }
    }

    fn op_of(&self, v: V) -> Option<&Op> {
        let V::Inst(i) = v else { return None };
        Some(&self.insts[i as usize].op)
    }

    /// The two host tables store dwords, which lowering may read as float
    /// bits. Check the component was enabled and is not the load status.
    fn host_table_dword(&self, mut v: V) -> Option<u8> {
        if let Some(&Op::Cast(Cast::Bitcast, bits)) = self.op_of(v) {
            v = bits;
        }
        let &Op::Extract(load, lane @ 0..=3) = self.op_of(v)? else {
            return None;
        };
        let [_, handle, _, unused, mask, _] = self
            .call_args(load, "dx.op.rawBufferLoad.f32")
            .or_else(|| self.call_args(load, "dx.op.rawBufferLoad.i32"))?
        else {
            return None;
        };
        if !self.undef_value(*unused) || self.int_k(*mask)?.1 & (1 << lane) == 0 {
            return None;
        }
        self.host_table_slot(*handle)
    }

    /// `lower::in_heap` decodes a tagged table entry as either `entry << 4`
    /// (legacy 16B form) or `(entry << 4) | ((entry >> 26) & 12)` (`heap_word_offset`,
    /// 4/8/12B sub-16B form `#6846/#6847`). The host only sets the tag for bytes
    /// inside its heap view, which is capped at `CONSTANTS_REACH`.
    fn is_heap_view_offset(&self, condition: V, offset: V) -> bool {
        let word = match self.op_of(condition) {
            Some(&Op::Cmp(pred::SLT, word, zero)) if self.int_k(zero) == Some((32, 0)) => word,
            Some(&Op::Cmp(pred::NE, tag, zero)) if self.int_k(zero) == Some((32, 0)) => {
                let Some(&Op::Bin(Bin::LShr, word, top)) = self.op_of(tag) else {
                    return false;
                };
                if self.int_k(top) != Some((32, 31)) {
                    return false;
                }
                word
            }
            _ => return false,
        };
        let is_shl4 = |v: V| {
            matches!(self.op_of(v), Some(&Op::Bin(Bin::Shl, e, k)) if e == word && self.int_k(k) == Some((32, 4)))
        };
        let is_rem4 = |v: V| match self.op_of(v) {
            Some(&Op::Bin(Bin::And, a, b)) => [(a, b), (b, a)].into_iter().any(|(s, m)| {
                self.int_k(m) == Some((32, 12))
                    && matches!(self.op_of(s), Some(&Op::Bin(Bin::LShr, e, k)) if e == word && self.int_k(k) == Some((32, 26)))
            }),
            _ => false,
        };
        let matched = is_shl4(offset)
            || matches!(
                self.op_of(offset),
                Some(&Op::Bin(Bin::Or, a, b)) if (is_shl4(a) && is_rem4(b)) || (is_shl4(b) && is_rem4(a))
            );
        matched && self.is_table_entry(word, 4)
    }

    fn is_table_entry(&self, v: V, depth: u32) -> bool {
        if self.host_table_dword(v) == Some(SLOT_TABLES)
            || self
                .int_k(v)
                .is_some_and(|(bits, value)| bits == 32 && value >> 31 == 0)
        {
            return true;
        }
        if depth == 0 {
            return false;
        }
        match self.op_of(v) {
            Some(&Op::Select(_, a, b)) => {
                self.is_table_entry(a, depth - 1) && self.is_table_entry(b, depth - 1)
            }
            Some(Op::Phi(incoming)) => {
                !incoming.is_empty()
                    && incoming
                        .iter()
                        .all(|&(x, _)| self.is_table_entry(x, depth - 1))
            }
            _ => false,
        }
    }

    fn userdata_row(&self, v: V) -> bool {
        matches!(self.call_args(v, "dx.op.cbufferLoadLegacy.i32"), Some([_, h, row])
            if self.singleton_binding(*h) == Some((0, u64::from(USER_DATA_SPACE), 2))
                && self.int_k(*row).is_some())
    }

    /// A literal slot of a table whose start the host supplied in b0.
    /// The host populates these slots for the draw, including slots used
    /// only on one side of a branch. Arbitrary computed indices can rely
    /// on an in-bounds check in the original control flow.
    fn fixed_table_offset(&self, mut at: V) -> bool {
        if let Some((input, limit)) = self.op_of(at).and_then(|op| self.umin_limit(op))
            && self.unsigned_max(input, 32, 6) <= limit
        {
            at = input;
        }
        // Lowering commonly emits `((userdata >> 5) << 2) + 4 * entry` (addition after shift)
        // as well as `((userdata + 32 * entry) >> 5) << 2`.
        if let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(at) {
            at = if let Some((32, k)) = self.int_k(a)
                && k % 4 == 0
                && k < 0x10_0000
            {
                b
            } else if let Some((32, k)) = self.int_k(b)
                && k % 4 == 0
                && k < 0x10_0000
            {
                a
            } else {
                return false;
            };
        }
        let Some(&Op::Bin(Bin::Shl, index, two)) = self.op_of(at) else {
            return false;
        };
        let Some(&Op::Bin(Bin::LShr, mut byte, five)) = self.op_of(index) else {
            return false;
        };
        if self.int_k(two) != Some((32, 2)) || self.int_k(five) != Some((32, 5)) {
            return false;
        }
        if let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(byte) {
            byte = if self.int_k(a).is_some() {
                b
            } else if self.int_k(b).is_some() {
                a
            } else {
                return false;
            };
        }
        matches!(self.op_of(byte), Some(&Op::Extract(row, _)) if self.userdata_row(row))
    }

    fn undef_value(&self, v: V) -> bool {
        matches!(v, V::Const(i) if self.consts[i as usize].1 == Const::Undef)
    }

    /// [`FIXED`]: whether `i` reads a buffer the program cannot change:
    /// any buffer read where the program stores to none (`every`), else a
    /// read of one of the host's own tables, which no view of the title's
    /// lies in.
    fn fixed_read(&self, i: u32, every: bool, ff: &FixedFuncs) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        if !ff.buf_load.get(*f as usize).copied().unwrap_or(false) {
            return false;
        }
        if every {
            return true;
        }
        let call = |v: V, expected_fn: Option<u32>| -> Option<&[V]> {
            let target = expected_fn?;
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (*f == target).then_some(&args[..])
        };
        let binding = || -> Option<bool> {
            let [_, bound, _] = call(*args.get(1)?, ff.annotate)? else {
                return None;
            };
            let [_, V::Const(bind), index, nonuniform] = call(*bound, ff.binding)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[*bind as usize].1 else {
                return None;
            };
            let reg = |k: usize| self.int_k(V::Const(fields[k])).map(|(_, v)| v);
            if fields.len() != 4
                || self.int_k(*nonuniform) != Some((1, 0))
                || reg(0)? != reg(1)?
                || self.int_k(*index)?.1 != reg(0)?
            {
                return None;
            }
            let r = u8::try_from(reg(0)?).ok()?;
            Some(
                matches!(r, SLOT_TABLES | SLOT_SHIFTS | SLOT_MEMORY | SLOT_STRIDES)
                    && reg(2)? == u64::from(ROOT_CBV_SPACE)
                    && reg(3)? == 0,
            )
        };
        binding().unwrap_or(false)
    }

    fn uniform_value(&self, v: V, uniform: &[bool]) -> bool {
        match v {
            V::Const(c) => self.consts[c as usize].1 != Const::Undef,
            V::Inst(i) => uniform[i as usize],
            _ => false,
        }
    }

    /// Track values that agree even when lanes arrive by different paths.
    /// A join of distinct values, an input, or a lane-dependent call is unknown.
    fn uniform_inst(&self, i: u32, uniform: &[bool], read_only: bool, ff: &FixedFuncs) -> bool {
        let same = |v| self.uniform_value(v, uniform);
        match &self.insts[i as usize].op {
            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => same(*a) && same(*b),
            Op::Cast(_, a) | Op::Extract(a, _) => same(*a),
            Op::Select(c, a, b) => same(*c) && same(*a) && same(*b),
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize]
                    .name
                    .strip_prefix("dx.op.")
                    .unwrap_or("");
                match name.split_once('.').map_or(name, |(class, _)| class) {
                    "unary" => {
                        // Derivatives depend on neighbouring lanes even with readnone.
                        args.first()
                            .and_then(|&code| self.int_value(code))
                            .is_some_and(|code| matches!(code, 6..=7 | 12..=29))
                            && args.iter().copied().all(same)
                    }
                    "binary"
                    | "tertiary"
                    | "quaternary"
                    | "unaryBits"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16"
                    | "groupId"
                    | "createHandleFromBinding"
                    | "createHandleFromHeap"
                    | "annotateHandle"
                    | "cbufferLoadLegacy" => args.iter().copied().all(same),
                    "waveReadLaneFirst" => {
                        args.first().is_some_and(|&op| self.int_k(op) == Some((32, 118)))
                            && args.get(1).is_some_and(|&x| same(x))
                    }
                    "rawBufferLoad" | "bufferLoad" if self.fixed_read(i, read_only, ff) => {
                        // Raw loads have an unused element offset, represented by undef.
                        args.iter().enumerate().all(|(n, &v)| same(v)
                            || (n == 3 && name.starts_with("rawBufferLoad.")
                                && matches!(v, V::Const(c) if self.consts[c as usize].1 == Const::Undef)))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn key_of(&self, inst: &super::Inst, fast_fp: bool) -> Option<Key> {
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                // Integer sums, products and bit operations whichever way
                // round; float ones commute when fast_fp is enabled.
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && (self.int_bits(inst.ty).is_some()
                        || (fast_fp && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)));
                let (a, b) = if commutes && b < a {
                    (*b, *a)
                } else {
                    (*a, *b)
                };
                Key::Bin(*op as u8, a, b)
            }
            Op::Cast(op, v) => Key::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => Key::Cmp(*p, *a, *b),
            Op::Select(c, t, f) => Key::Select(*c, *t, *f),
            Op::Extract(a, n) => Key::Extract(*a, *n),
            Op::Call(f, args) => {
                let mut key_args = args.clone();
                let name = self.funcs[*f as usize].name.as_str();
                let opcode = key_args.first().and_then(|&v| self.int_value(v));
                let commutes = matches!(
                    (name, key_args.len(), opcode),
                    ("dx.op.binary.i32", 3, Some(37..=40))
                        | ("dx.op.tertiary.i32", 4, Some(48 | 49))
                ) || (fast_fp
                    && matches!(
                        (name, key_args.len(), opcode),
                        ("dx.op.binary.f32", 3, Some(35 | 36))
                            | ("dx.op.tertiary.f32", 4, Some(46))
                    ));
                if commutes && key_args[2] < key_args[1] {
                    key_args.swap(1, 2);
                }
                Key::Call(*f, key_args)
            }
            Op::Gep(ty, p, idx) => Key::Gep(*ty, *p, idx.clone()),
            Op::Load(p) => Key::Load(*p),
            _ => return None,
        })
    }

    /// Whether this instruction can be used in a speculative, draw-invariant
    /// computation once its operands are proved invariant. The result marks
    /// instructions worth moving on their own and the unused raw coordinate.
    fn descriptor_op(&self, i: u32) -> Option<(bool, Option<V>)> {
        let inst = &self.insts[i as usize];
        let helper = Some((false, None));
        let target = Some((true, None));
        match &inst.op {
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::And | Bin::Or | Bin::Xor, ..)
                if self.int_bits(inst.ty).is_some() =>
            {
                helper
            }
            Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, amount)
                if self
                    .int_k(*amount)
                    .is_some_and(|(bits, k)| k < u64::from(bits)) =>
            {
                helper
            }
            Op::Cast(Cast::Bitcast | Cast::Trunc | Cast::ZExt | Cast::SExt, _)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..) => helper,
            Op::Call(f, args) => match (self.funcs[*f as usize].name.as_str(), &args[..]) {
                (
                    "dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32",
                    [_, h, at, unused, load_mask, _],
                ) if self.undef_value(*unused) && at != unused => {
                    let slot = self.host_table_slot(*h)?;
                    let safe = if slot == SLOT_TABLES {
                        matches!(self.int_k(*load_mask), Some((8, 1 | 3 | 7 | 15)))
                            && self.fixed_table_offset(*at)
                    } else {
                        // The full stride/shift SRV is allocated once. The
                        // translator clamps the heap index to that range.
                        let lanes = self.int_k(*load_mask)?.1.count_ones();
                        lanes > 0
                            && self.unsigned_max(*at, 32, 8)
                                <= 4 * u64::from(SLOT_STRIDES_COUNT - lanes)
                    };
                    safe.then_some((true, Some(*unused)))
                }
                ("dx.op.cbufferLoadLegacy.i32", _) if self.userdata_row(V::Inst(i)) => helper,
                ("dx.op.createHandleFromBinding", [_, _, index, uniform])
                    if self.int_k(*index).is_some() && self.int_k(*uniform) == Some((1, 0)) =>
                {
                    helper
                }
                ("dx.op.binary.i32", [opcode, _, _])
                    if matches!(self.int_k(*opcode), Some((32, 37..=40))) =>
                {
                    helper
                }
                ("dx.op.waveReadLaneFirst.i32", [opcode, _])
                    if self.int_k(*opcode) == Some((32, 118)) =>
                {
                    helper
                }
                ("dx.op.createHandleFromHeap", [_, _, _, uniform])
                    if self.int_k(*uniform) == Some((1, 0)) =>
                {
                    target
                }
                ("dx.op.annotateHandle", [_, handle, _]) => Some((
                    self.call_args(*handle, "dx.op.createHandleFromHeap")
                        .is_some(),
                    None,
                )),
                _ => None,
            },
            _ => None,
        }
    }

    /// Value-number host table and uniform heap-handle expressions across
    /// the whole function. Only constants and previously proved operands
    /// participate, so a loop phi, a lane read or a program buffer read
    /// stops motion through every expression depending on it.
    fn place_descriptors(&mut self) {
        let tree = self.dominator_tree();
        let preheader = tree.loop_preheaders();
        let outside_loops = |mut b: usize| {
            while let Some(p) = preheader[b] {
                b = p;
            }
            b
        };
        let mut keys = HashMap::new();
        let mut values = Vec::<DescriptorValue>::new();
        let mut numbers = vec![None::<usize>; self.insts.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                let Some((target, unused)) = self.descriptor_op(i) else {
                    continue;
                };
                let mut canonical = self.insts[i as usize].clone();
                let mut invariant = true;
                map_operands(&mut canonical.op, |v| match v {
                    V::Const(_) if !self.undef_value(v) || Some(v) == unused => v,
                    V::Inst(j) if numbers[j as usize].is_some() => {
                        V::Inst(values[numbers[j as usize].unwrap()].inst)
                    }
                    _ => {
                        invariant = false;
                        v
                    }
                });
                if !invariant {
                    continue;
                }
                let key = self.key_of(&canonical, false).expect("descriptor expression key");
                let n = *keys.entry(key).or_insert_with(|| {
                    let n = values.len();
                    values.push(DescriptorValue {
                        inst: i,
                        common: b,
                        move_to: None,
                        across_blocks: false,
                    });
                    n
                });
                numbers[i as usize] = Some(n);
                let value = &mut values[n];
                value.across_blocks |= b != value.common;
                value.common = tree.common(b, value.common);
                if target && (value.across_blocks || preheader[b].is_some()) {
                    value.move_to = Some(value.common);
                }
            }
        }

        // Visit users before their operands. Each operand must dominate
        // both its original occurrences and the new place of its user.
        for n in (0..values.len()).rev() {
            let value = &values[n];
            if value.move_to.is_none() {
                continue;
            }
            let i = value.inst;
            let at = outside_loops(value.common);
            values[n].move_to = Some(at);
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(i) = v {
                    let operand = &mut values[numbers[i as usize].expect("invariant operand")];
                    operand.common = tree.common(operand.common, at);
                    operand.move_to = Some(operand.common);
                }
            });
        }
        if values.iter().all(|v| v.move_to.is_none()) {
            return;
        }

        // Emit moved expressions in dependency order before the old body.
        // Phis stay at block entry. Every operand can now use its canonical
        // instruction, including uses from sibling blocks and on phi edges.
        let mut prefix = vec![Vec::new(); self.blocks.len()];
        let mut repl = vec![None; self.insts.len()];
        for value in &values {
            if let Some(b) = value.move_to {
                prefix[b].push(value.inst);
            }
        }
        for &b in &tree.order {
            let mut body = std::mem::take(&mut prefix[b]);
            for i in self.blocks[b].body.drain(..) {
                if let Some(n) = numbers[i as usize]
                    && values[n].move_to.is_some()
                {
                    if values[n].inst != i {
                        repl[i as usize] = Some(V::Inst(values[n].inst));
                    }
                } else {
                    body.push(i);
                }
            }
            self.blocks[b].body = body;
        }
        self.rewrite_values(&repl);
    }

    /// Split an address into shared dynamic terms and a literal displacement.
    /// Only flatten an addition after proving it cannot wrap, and an OR
    /// after proving its literal sets only bits that are zero in the base.
    fn split_byte_address(&self, at: V, depth: u32, terms: &mut Vec<V>, offset: &mut u32) {
        if let Some((32, k)) = self.int_k(at) {
            *offset += k as u32;
            return;
        }
        if depth != 0
            && let Some(op) = self.op_of(at)
        {
            let next = depth - 1;
            if let Some((x, limit)) = self.umin_limit(op)
                && self.unsigned_max(x, 32, 8) <= limit
            {
                return self.split_byte_address(x, next, terms, offset);
            }
            if let Some(sum) = self.nonwrapping_max_sum(op) {
                return self.split_byte_address(sum, next, terms, offset);
            }
            if let Op::Select(c, _, sum) = *op
                && let Some(&Op::Cmp(pred::IULT, checked_sum, base)) = self.op_of(c)
                && sum == checked_sum
                && let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(sum)
                && (base == a || base == b)
                && self.add_cannot_wrap(a, b, 32, 8)
            {
                return self.split_byte_address(sum, next, terms, offset);
            }
            if let Op::Bin(Bin::Add, a, b) = *op {
                let non_wrapping = self.add_cannot_wrap(a, b, 32, 8)
                    || self
                        .int_k(b)
                        .is_some_and(|(bits, k)| bits == 32 && (k as u32) < self.known_align(a, 12))
                    || self
                        .int_k(a)
                        .is_some_and(|(bits, k)| bits == 32 && (k as u32) < self.known_align(b, 12));
                if non_wrapping {
                    self.split_byte_address(a, next, terms, offset);
                    return self.split_byte_address(b, next, terms, offset);
                }
            }
            if let Op::Bin(Bin::Or, a, b) = *op {
                for (base, literal) in [(a, b), (b, a)] {
                    if let Some((32, k)) = self.int_k(literal)
                        && (self.low_bits_zero(base, u64::BITS - k.leading_zeros(), 6)
                            || (k as u32) < self.known_align(base, 12))
                    {
                        *offset += k as u32;
                        return self.split_byte_address(base, next, terms, offset);
                    }
                }
            }
        }
        terms.push(at);
    }

    fn raw_read_args(&self, v: V) -> Option<(u32, &[V], u32)> {
        let Op::Call(f, args) = self.op_of(v)? else {
            return None;
        };
        if !matches!(
            self.funcs[*f as usize].name.as_str(),
            "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
        ) {
            return None;
        }
        let [_, _, at, element, mask, align] = args[..] else {
            return None;
        };
        // Raw, byte-addressed loads. Structured accesses have different
        // bounds, including the stride of the individual record.
        if !self.undef_value(element)
            || self.undef_value(at)
            || !self
                .int_k(align)
                .is_some_and(|(bits, k)| bits == 32 && k >= 4)
        {
            return None;
        }
        let width = match self.int_k(mask) {
            Some((8, 1)) => 1,
            Some((8, 3)) => 2,
            Some((8, 7)) => 3,
            Some((8, 15)) => 4,
            _ => return None,
        };
        Some((*f, args, width))
    }

    fn raw_read(&self, i: u32) -> Option<RawRead> {
        let (func, args, width) = self.raw_read_args(V::Inst(i))?;
        if width == 4 {
            return None;
        }
        let [_, handle, at, _, _, align] = args[..] else {
            unreachable!()
        };
        let mut terms = Vec::new();
        let mut offset = 0;
        self.split_byte_address(at, 6, &mut terms, &mut offset);
        terms.sort_unstable();
        if terms.is_empty() && offset % 4 != 0 {
            return None;
        }
        Some(RawRead {
            inst: i,
            func,
            handle,
            align,
            terms,
            offset,
            width,
        })
    }

    /// Keep the original value extracts in place with new lane numbers.
    /// Status belongs to the whole vector access, so any status or other
    /// aggregate use prevents merging that call.
    fn coalesce_raw_reads(&mut self) {
        let effects = self.effects();
        let mut unmergeable = vec![false; self.insts.len()];
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                let op = &self.insts[i as usize].op;
                if let Op::Extract(v, lane @ 0..=3) = *op
                    && self
                        .raw_read_args(v)
                        .is_some_and(|(_, _, width)| lane < width)
                {
                    continue;
                }
                for_each_operand(op, |v| {
                    if let V::Inst(i) = v {
                        unmergeable[i as usize] = true;
                    }
                });
            }
        }
        let mut lanes = vec![None; self.insts.len()];
        let mut pending = Vec::<RawRead>::with_capacity(4);
        let mut width = 0;
        for b in 0..self.blocks.len() {
            for n in 0..self.blocks[b].body.len() {
                let i = self.blocks[b].body[n];
                if let Some(read) = self.raw_read(i) {
                    if pending.first().is_some_and(|first| {
                        first.func != read.func
                            || first.handle != read.handle
                            || first.terms != read.terms
                            || first.offset.checked_add(4 * width) != Some(read.offset)
                            || read.width + width > 4
                    }) || unmergeable[i as usize]
                    {
                        self.widen_raw_reads(&mut pending, &mut lanes);
                        width = 0;
                    }
                    if !unmergeable[i as usize] {
                        width += read.width;
                        pending.push(read);
                        if width == 4 {
                            self.widen_raw_reads(&mut pending, &mut lanes);
                            width = 0;
                        }
                    }
                } else if self
                    .class(&effects, i)
                    .writes_buf(crate::emit::opt_split_effects_enabled())
                {
                    // Even an SRV may alias a writable buffer view. Stop at
                    // global buffer writes and barriers (LDS and texture stores
                    // do not alias raw buffers when split effects are enabled).
                    self.widen_raw_reads(&mut pending, &mut lanes);
                    width = 0;
                }
            }
            self.widen_raw_reads(&mut pending, &mut lanes);
            width = 0;
        }
        if lanes.iter().all(Option::is_none) {
            return;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| lanes[i as usize].is_none());
            for &i in &blk.body {
                if let Op::Extract(V::Inst(r), lane) = &mut self.insts[i as usize].op
                    && let Some((first, component)) = lanes[*r as usize]
                {
                    *r = first;
                    *lane += component;
                }
            }
        }
    }

    fn widen_raw_reads(&mut self, pending: &mut Vec<RawRead>, lanes: &mut [Option<(u32, u32)>]) {
        if let [first, later @ ..] = pending.as_slice()
            && !later.is_empty()
        {
            let first_align = self
                .int_k(first.align)
                .map_or(4u32, |(_, k)| k as u32);
            let mut width = first.width;
            for read in later {
                lanes[read.inst as usize] = Some((first.inst, width));
                width += read.width;
            }
            let mask = self.i8((1 << width) - 1);
            // Strictly clamp 3-dword (`mask=7`, 12B `float3`) loads to `align=4`
            // so RDNA 4 `buffer_load_dwordx3` 16B-align quirks can never trigger;
            // otherwise preserve `first`'s proven base alignment (e.g. 16B at
            // offset 0 when merging offset 0/4/8/12) to unlock 128-bit SMEM/VMEM.
            let new_align = if width == 3 { 4 } else { first_align };
            let align_v = (new_align != first_align).then(|| self.i32(new_align));
            let Op::Call(_, args) = &mut self.insts[first.inst as usize].op else {
                unreachable!()
            };
            args[4] = mask;
            if let Some(av) = align_v {
                args[5] = av;
            }
        }
        pending.clear();
    }

    /// Parses a plain non-coherent, non-ROV raw-buffer `dx.op.rawBufferStore.{i32,f32}`
    /// (`mask` in `{1, 3, 7}`) with a provably non-wrapping byte offset for
    /// [`Self::coalesce_raw_stores`].
    fn raw_store(&self, pos: usize, i: u32) -> Option<RawStore> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        let is_float = match self.funcs[*f as usize].name.as_str() {
            "dx.op.rawBufferStore.i32" => false,
            "dx.op.rawBufferStore.f32" => true,
            _ => return None,
        };
        let [op, handle, addr, elem_off, v0, v1, v2, v3, mask_v, align_v] = args.as_slice() else {
            return None;
        };
        if self.int_k(*op) != Some((32, 140))
            || !self.undef_value(*elem_off)
            || self.undef_value(*addr)
            || !self.is_plain_raw_uav_handle(*handle)
        {
            return None;
        }
        let width = match self.int_k(*mask_v) {
            Some((8, 1)) => 1,
            Some((8, 3)) => 2,
            Some((8, 7)) => 3,
            _ => return None,
        };
        let Some((32, orig_align)) = self.int_k(*align_v) else {
            return None;
        };
        if !matches!(orig_align, 4 | 8 | 16) {
            return None;
        }
        // Never coalesce across a `umin(inner, 0x7fff_ffc0)` 2 GiB clamp:
        // stripping the clamp would let a coalesced v2/v3/v4 store advance
        // clamped addresses 4-12 bytes past `0x7fff_ffc0` when `inner >= 0x7fff_ffc0`.
        if self
            .op_of(*addr)
            .and_then(|op| self.umin_limit(op))
            .is_some_and(|(_, limit)| limit == 0x7fff_ffc0)
        {
            return None;
        }
        let inner = *addr;
        let mut terms = Vec::new();
        let mut offset = 0u32;
        let mut base_const = 0u32;
        self.split_byte_address(inner, 6, &mut terms, &mut offset);
        // When `FOLD` folds `((base_aligned + k_hi) + k_lo)` into `Add(base_aligned, k)`
        // where `base_aligned` has alignment `A in {8, 16}`, `base_aligned + (k & !(A-1))`
        // preserves alignment `A` even modulo 2^32, so adding `k_lo = k & (A-1) < A`
        // mathematically cannot wrap u32. Split into `(base_aligned, base_const=k_hi)` + `k_lo`.
        if terms.len() == 1
            && offset == 0
            && let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(terms[0])
        {
            for (dyn_base, k_val) in [(a, b), (b, a)] {
                if let Some((32, k)) = self.int_k(k_val) {
                    let align = self.known_align(dyn_base, 12);
                    if align >= 8 {
                        let k32 = k as u32;
                        let k_lo = k32 & (align - 1);
                        let k_hi = k32 & !(align - 1);
                        terms.clear();
                        terms.push(dyn_base);
                        base_const = k_hi;
                        offset = k_lo;
                        break;
                    }
                }
            }
        }
        terms.sort_unstable();
        if (terms.is_empty() && offset % 4 != 0) || (!terms.is_empty() && offset >= 0x1000_0000) {
            return None;
        }
        Some(RawStore {
            pos,
            inst: i,
            func: *f,
            is_float,
            handle: *handle,
            addr: *addr,
            terms,
            base_const,
            offset,
            width,
            vals: [*v0, *v1, *v2, *v3],
            orig_align: orig_align as u32,
        })
    }

    fn flush_pending_stores(&mut self, pending: &mut Vec<RawStore>, removed: &mut [bool]) {
        if pending.len() < 2 {
            pending.clear();
            return;
        }
        pending.sort_by_key(|s| (s.offset, s.pos));
        let mut i = 0;
        while i < pending.len() {
            let prov = self.known_align(pending[i].addr, 12);
            let max_bytes = if prov >= 16 {
                16u32
            } else if prov >= 8 {
                8u32
            } else {
                // Never coalesce across non-8B-aligned addresses (e.g. stride 12/28/44
                // skinned vertex buffers or `SLOT_SHIFTS`-biased raw UAVs), so D3D12
                // partial-OOB all-or-nothing vector store drops can never discard
                // boundary vertices.
                i += 1;
                continue;
            };
            let run_start = pending[i].offset;
            let Some(mut cur_end) = run_start.checked_add(4 * pending[i].width) else {
                i += 1;
                continue;
            };
            let mut j = i + 1;
            while j < pending.len() && cur_end - run_start < max_bytes {
                if pending[j].offset == cur_end
                    && let Some(new_end) = pending[j].offset.checked_add(4 * pending[j].width)
                    && new_end - run_start <= max_bytes
                {
                    cur_end = new_end;
                    j += 1;
                } else {
                    break;
                }
            }
            if j - i >= 2 {
                let total_dwords = (cur_end - run_start) / 4;
                let min_s = &pending[i];
                let min_addr = min_s.addr;
                let min_orig_align = min_s.orig_align;
                let is_float = min_s.is_float;
                let last_idx = (i..j).max_by_key(|&idx| pending[idx].pos).unwrap();
                let last_inst = pending[last_idx].inst;
                let elem_ty = if is_float { self.float() } else { self.int(32) };
                let elem_undef = self.undef(elem_ty);
                let mut vals = [elem_undef; 4];
                for idx in i..j {
                    let s = &pending[idx];
                    let lane_base = ((s.offset - run_start) / 4) as usize;
                    for k in 0..(s.width as usize) {
                        vals[lane_base + k] = s.vals[k];
                    }
                    if idx != last_idx {
                        removed[s.pos] = true;
                    }
                }
                let mask_v = self.i8(((1u32 << total_dwords) - 1) as u8);
                // NEVER promote 3-dword (`mask=7`, 12-byte `float3`) stores above
                // `align=4`: prevents RDNA 4 `buffer_store_dwordx3` 16B-align quirks
                // on character vertex/skinning buffers.
                let new_align = if total_dwords == 3 {
                    4
                } else {
                    let natural_cap = if total_dwords == 2 { 8 } else { 16 };
                    let raw_align = prov.min(natural_cap).max(min_orig_align);
                    if raw_align >= 16 {
                        16
                    } else if raw_align >= 8 {
                        8
                    } else {
                        4
                    }
                };
                let align_v = self.i32(new_align);
                if let Op::Call(_, args) = &mut self.insts[last_inst as usize].op {
                    args[2] = min_addr;
                    args[4] = vals[0];
                    args[5] = vals[1];
                    args[6] = vals[2];
                    args[7] = vals[3];
                    args[8] = mask_v;
                    args[9] = align_v;
                }
                i = j;
            } else {
                i += 1;
            }
        }
        pending.clear();
    }

    /// Coalesces consecutive non-overlapping, provably contiguous non-wrapping
    /// `dx.op.rawBufferStore.{i32,f32}` calls to the same plain non-coherent raw
    /// UAV handle within the same basic block (with zero intervening reads,
    /// writes, lane ops, or barriers) into a single `mask = 3 / 7 / 15` store
    /// emitted at the last store's position with promoted alignment (`8`/`16`).
    fn coalesce_raw_stores(&mut self) {
        if self.blocks.is_empty()
            || !self.funcs.iter().any(|f| {
                matches!(
                    f.name.as_str(),
                    "dx.op.rawBufferStore.i32" | "dx.op.rawBufferStore.f32"
                )
            })
        {
            return;
        }
        let effects = self.effects();
        let reached = self.reached();
        let mut pending: Vec<RawStore> = Vec::with_capacity(4);
        for b in 0..self.blocks.len() {
            if !reached[b] || self.blocks[b].body.len() < 2 {
                continue;
            }
            let body_len = self.blocks[b].body.len();
            let mut removed = vec![false; body_len];
            pending.clear();
            for pos in 0..body_len {
                let id = self.blocks[b].body[pos];
                if let Some(store) = self.raw_store(pos, id) {
                    let s_end = store.offset.saturating_add(4 * store.width);
                    let compatible = pending.first().is_none_or(|first| {
                        first.func == store.func
                            && first.handle == store.handle
                            && first.base_const == store.base_const
                            && first.terms == store.terms
                            && pending.iter().all(|prev| {
                                let p_end = prev.offset.saturating_add(4 * prev.width);
                                s_end <= prev.offset || store.offset >= p_end
                            })
                    });
                    if !compatible {
                        self.flush_pending_stores(&mut pending, &mut removed);
                    }
                    pending.push(store);
                } else if self.class(&effects, id) != Effect::Pure {
                    self.flush_pending_stores(&mut pending, &mut removed);
                }
            }
            self.flush_pending_stores(&mut pending, &mut removed);
            if removed.iter().any(|&r| r) {
                let mut pos = 0usize;
                self.blocks[b].body.retain(|_| {
                    let keep = !removed[pos];
                    pos += 1;
                    keep
                });
            }
        }
    }

    /// Promotes `align` (`4 -> 8/16`) on ALL standalone and coalesced raw-buffer
    /// `dx.op.rawBufferLoad.{i32,f32}` and `dx.op.rawBufferStore.{i32,f32}`
    /// instructions using `known_align(addr, 12)` capped at natural vector width
    /// (`4` for 1 or 3 dwords, `8` for 2 dwords, `16` for 4 dwords).
    /// 3-dword (`mask=7`, 12-byte `float3`) ops stay strictly capped at `align=4`
    /// to avoid RDNA 4 `buffer_load/store_dwordx3` 16B-align quirks.
    fn promote_raw_buffer_alignment(&mut self) {
        if self.blocks.is_empty()
            || !self.funcs.iter().any(|f| {
                matches!(
                    f.name.as_str(),
                    "dx.op.rawBufferLoad.i32"
                        | "dx.op.rawBufferLoad.f32"
                        | "dx.op.rawBufferStore.i32"
                        | "dx.op.rawBufferStore.f32"
                )
            })
        {
            return;
        }
        let reached = self.reached();
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            let body_len = self.blocks[b].body.len();
            for pos in 0..body_len {
                let id = self.blocks[b].body[pos];
                let (addr, elem_off, mask_v, align_v, align_idx) = match &self.insts[id as usize].op
                {
                    Op::Call(f, args) => match self.funcs[*f as usize].name.as_str() {
                        "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
                            if args.len() == 6 && self.int_k(args[0]) == Some((32, 139)) =>
                        {
                            (args[2], args[3], args[4], args[5], 5usize)
                        }
                        "dx.op.rawBufferStore.i32" | "dx.op.rawBufferStore.f32"
                            if args.len() == 10 && self.int_k(args[0]) == Some((32, 140)) =>
                        {
                            (args[2], args[3], args[8], args[9], 9usize)
                        }
                        _ => continue,
                    },
                    _ => continue,
                };
                if !self.undef_value(elem_off) || self.undef_value(addr) {
                    continue;
                }
                let natural_cap = match self.int_k(mask_v) {
                    Some((8, 1 | 7)) => 4u32,
                    Some((8, 3)) => 8u32,
                    Some((8, 15)) => 16u32,
                    _ => continue,
                };
                let Some((32, orig_align)) = self.int_k(align_v) else {
                    continue;
                };
                if !matches!(orig_align, 4 | 8 | 16) {
                    continue;
                }
                let orig = orig_align as u32;
                let prov = self.known_align(addr, 12);
                let raw = if orig > natural_cap {
                    natural_cap
                } else {
                    prov.min(natural_cap).max(orig)
                };
                let new_align = if raw >= 16 {
                    16
                } else if raw >= 8 {
                    8
                } else {
                    4
                };
                if new_align != orig {
                    let new_align_v = self.i32(new_align);
                    if let Op::Call(_, args) = &mut self.insts[id as usize].op {
                        args[align_idx] = new_align_v;
                    }
                }
            }
        }
    }

    /// [`LOADS` + `DEAD`]: intra-block dead store elision via backward scan.
    ///
    /// Eliminates an earlier plain non-coherent `dx.op.rawBufferStore.{i32,f32}`
    /// whose entire component mask is overwritten by subsequent plain store(s)
    /// to the exact same `(handle, byte_offset, elem_offset)` in the same block,
    /// and an earlier LDS (`addrspace(3)`) `Op::Store(ptr, _)` overwritten by
    /// a subsequent store to the exact same SSA pointer `ptr`.
    ///
    /// Strictly clears BOTH `written_raw` and `written_lds` on `dx.op.discard`
    /// (opcode 82) and `Effect::Barrier`, clears `written_raw` on buffer reads,
    /// atomics, and non-plain/coherent/ROV writes, and clears `written_lds` on
    /// LDS loads, atomics, and non-LDS pointer writes.
    fn elim_dead_stores(&mut self) {
        if self.blocks.is_empty() {
            return;
        }
        let effects = self.effects();
        let reached = self.reached();
        let mut written_raw: FxHashMap<(V, V, V), u8> = FxHashMap::default();
        let mut written_lds: FxHashSet<V> = FxHashSet::default();
        for b in 0..self.blocks.len() {
            if !reached[b] || self.blocks[b].body.len() < 2 {
                continue;
            }
            let body_len = self.blocks[b].body.len();
            let mut removed = vec![false; body_len];
            let mut any_removed = false;
            written_raw.clear();
            written_lds.clear();
            for pos in (0..body_len).rev() {
                let id = self.blocks[b].body[pos];
                match &self.insts[id as usize].op {
                    Op::Store(ptr, _) => {
                        let ptr = *ptr;
                        if self.is_lds_ptr(ptr) {
                            if written_lds.contains(&ptr) {
                                removed[pos] = true;
                                any_removed = true;
                            } else {
                                written_lds.insert(ptr);
                            }
                        } else {
                            written_lds.clear();
                            written_raw.clear();
                        }
                    }
                    Op::Load(ptr) => {
                        let ptr = *ptr;
                        if self.class(&effects, id) != Effect::Pure {
                            written_lds.clear();
                            if !self.is_lds_ptr(ptr) {
                                written_raw.clear();
                            }
                        }
                    }
                    Op::AtomicRmw(_, ptr, _) | Op::CmpXchg(ptr, _, _) => {
                        let ptr = *ptr;
                        written_lds.clear();
                        if !self.is_lds_ptr(ptr) {
                            written_raw.clear();
                        }
                    }
                    Op::Call(f, args) => {
                        let f = *f;
                        let name = self.funcs[f as usize].name.as_str();
                        let cls = effects[f as usize];
                        if name == "dx.op.discard" || cls == Effect::Barrier {
                            written_raw.clear();
                            written_lds.clear();
                        } else if cls == Effect::Pure || cls == Effect::Lanes {
                            // No memory side effects or reads.
                        } else if cls == Effect::Reads {
                            let short = name.strip_prefix("dx.op.").unwrap_or(name);
                            if short.starts_with("textureLoad.")
                                || short.starts_with("sample")
                                || short.starts_with("textureGather")
                            {
                                // Texture SRV reads cannot alias raw UAVs or LDS.
                            } else if !name.starts_with("dx.op.") {
                                written_raw.clear();
                                written_lds.clear();
                            } else {
                                written_raw.clear();
                            }
                        } else {
                            let is_plain_raw = matches!(
                                name,
                                "dx.op.rawBufferStore.i32" | "dx.op.rawBufferStore.f32"
                            ) && args.len() == 10
                                && self.int_k(args[0]) == Some((32, 140))
                                && !self.undef_value(args[2])
                                && self.is_plain_raw_uav_handle(args[1]);
                            if is_plain_raw
                                && let Some((_, m)) = self.int_k(args[8])
                                && (1..=15).contains(&m)
                            {
                                let cur_mask = m as u8;
                                let key = (args[1], args[2], args[3]);
                                let covered = written_raw.get(&key).copied().unwrap_or(0);
                                if (covered & cur_mask) == cur_mask {
                                    removed[pos] = true;
                                    any_removed = true;
                                } else {
                                    *written_raw.entry(key).or_default() |= cur_mask;
                                }
                            } else if name.starts_with("dx.op.") && cls != Effect::WritesLds {
                                written_raw.clear();
                            } else {
                                written_raw.clear();
                                written_lds.clear();
                            }
                        }
                    }
                    _ => {}
                }
            }
            if any_removed {
                let mut pos = 0usize;
                self.blocks[b].body.retain(|_| {
                    let keep = !removed[pos];
                    pos += 1;
                    keep
                });
            }
        }
    }

    /// Late [`IDIOMS`] peephole: folds contiguous non-trivial 32-bit bitfield
    /// insertions `(base & ~M) | ((src << off) & M)` into native
    /// `dx.op.quaternary.i32(53, width, offset, src, base)` (`Bfi`).
    ///
    /// Runs AFTER `promote_raw_buffer_alignment()` (so raw `And`/`Or`/`Shl`
    /// address alignment facts are preserved for load/store passes) and BEFORE
    /// `drop_dead()`. Matches all 4 shapes:
    /// 1. `off == 0`: `And(src, M)`
    /// 2. `off > 0`: `And(Shl(src, off), M)`
    /// 3. `off > 0`: `Shl(And(src, lo), off)`
    /// 4. `off > 0 && off + w == 32`: `Shl(src, off)`
    fn fold_bfi(&mut self) {
        if self.blocks.is_empty() {
            return;
        }
        let reached = self.reached();
        let i32t = self.int(32);
        let mut bfi_decl: Option<(u32, V)> = None;

        let match_bfi = |m: &Module, base_part: V, field_part: V| -> Option<(u32, u32, V, V)> {
            let V::Inst(bi) = base_part else {
                return None;
            };
            let Op::Bin(Bin::And, ba, bb) = m.insts[bi as usize].op else {
                return None;
            };
            let (base, keep) = if let Some((32, k)) = m.int_k(bb) {
                (ba, k as u32)
            } else if let Some((32, k)) = m.int_k(ba) {
                (bb, k as u32)
            } else {
                return None;
            };
            let mask = !keep;
            if mask == 0 || mask == u32::MAX {
                return None;
            }
            let off = mask.trailing_zeros();
            let w = (mask >> off).trailing_ones();
            if w == 0 || w >= 32 {
                return None;
            }
            let lo = (1u32 << w) - 1;
            if (mask >> off) != lo {
                return None;
            }
            let V::Inst(fi) = field_part else {
                return None;
            };
            let src = match m.insts[fi as usize].op {
                Op::Bin(Bin::And, fa, fb) => {
                    let inner = if m.int_k(fb) == Some((32, u64::from(mask))) {
                        fa
                    } else if m.int_k(fa) == Some((32, u64::from(mask))) {
                        fb
                    } else {
                        return None;
                    };
                    if off == 0 {
                        // Shape 1: (base & ~M) | (src & M)
                        inner
                    } else {
                        // Shape 2: (base & ~M) | ((src << off) & M)
                        let V::Inst(si) = inner else {
                            return None;
                        };
                        let Op::Bin(Bin::Shl, s, sh) = m.insts[si as usize].op else {
                            return None;
                        };
                        if m.int_k(sh) != Some((32, u64::from(off))) {
                            return None;
                        }
                        s
                    }
                }
                Op::Bin(Bin::Shl, inner, sh) if off > 0 => {
                    if m.int_k(sh) != Some((32, u64::from(off))) {
                        return None;
                    }
                    if let V::Inst(ai) = inner
                        && let Op::Bin(Bin::And, sa, sb) = m.insts[ai as usize].op
                    {
                        if m.int_k(sb) == Some((32, u64::from(lo))) {
                            // Shape 3: (base & ~M) | ((src & lo) << off)
                            sa
                        } else if m.int_k(sa) == Some((32, u64::from(lo))) {
                            sb
                        } else if off + w == 32 {
                            // Shape 4: (base & ~M) | (src << off) with off + w == 32
                            inner
                        } else {
                            return None;
                        }
                    } else if off + w == 32 {
                        // Shape 4: (base & ~M) | (src << off) with off + w == 32
                        inner
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
            Some((w, off, src, base))
        };

        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            let body_len = self.blocks[b].body.len();
            for pos in 0..body_len {
                let id = self.blocks[b].body[pos];
                if self.types[self.insts[id as usize].ty.0 as usize] != TypeDef::Int(32) {
                    continue;
                }
                let Op::Bin(Bin::Or, lhs, rhs) = self.insts[id as usize].op else {
                    continue;
                };
                let Some((w, off, src, base)) =
                    match_bfi(self, lhs, rhs).or_else(|| match_bfi(self, rhs, lhs))
                else {
                    continue;
                };
                let (bfi_fn, k53) = *bfi_decl.get_or_insert_with(|| {
                    let sig = self.func_ty(i32t, vec![i32t, i32t, i32t, i32t, i32t]);
                    self.ptr(sig);
                    let V::Func(f) = self.function(
                        "dx.op.quaternary.i32",
                        sig,
                        Some(Attr::ReadNone),
                        false,
                    ) else {
                        unreachable!()
                    };
                    (f, self.i32(53))
                });
                let kw = self.i32(w);
                let koff = self.i32(off);
                self.insts[id as usize].op = Op::Call(bfi_fn, vec![k53, kw, koff, src, base]);
            }
        }
    }

    /// Post-optimisation scalarization (`LARP_UNIFORM_LOADS`): wraps wave-uniform
    /// non-constant `i32` byte offsets of `dx.op.rawBufferLoad.{i32,f32}` in
    /// dominator-deduplicated `dx.op.waveReadLaneFirst.i32(118, off)` calls so
    /// AMD's backend lowers uniform buffer loads to scalar `s_buffer_load`.
    ///
    /// Declares `dx.op.waveReadLaneFirst.i32` lazily only when at least one
    /// offset is actually wrapped, since `drop_unused_functions()` already ran.
    pub(crate) fn scalarize_uniform_loads(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let is_raw_load_fn: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                matches!(
                    f.name.as_str(),
                    "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
                )
            })
            .collect();
        if !is_raw_load_fn.iter().any(|&b| b) {
            return false;
        }
        let uni = self.wave_uniform_set();
        let tree = self.dominator_tree();
        let mut rlf_fn: Option<u32> = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.waveReadLaneFirst.i32")
            .map(|i| i as u32);
        let mut k118: Option<V> = None;
        let i32t = self.int(32);

        let mut dom_rlf: FxHashMap<V, V> = FxHashMap::default();
        let mut undo: Vec<(V, Option<V>)> = Vec::new();
        let mut changed = false;

        enum Step {
            Enter(usize),
            Leave(usize),
        }
        let mut stack = vec![Step::Enter(0)];
        while let Some(step) = stack.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(mark) => {
                    for (k, prev) in undo.drain(mark..).rev() {
                        match prev {
                            Some(v) => {
                                dom_rlf.insert(k, v);
                            }
                            None => {
                                dom_rlf.remove(&k);
                            }
                        }
                    }
                    continue;
                }
            };
            let mark = undo.len();
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len());
            for id in old_body {
                let rlf_arg = match &self.insts[id as usize].op {
                    Op::Call(f, args)
                        if Some(*f) == rlf_fn
                            && args.len() == 2
                            && self.int_k(args[0]) == Some((32, 118)) =>
                    {
                        Some(args[1])
                    }
                    _ => None,
                };
                if let Some(arg) = rlf_arg {
                    if !dom_rlf.contains_key(&arg) {
                        let prev = dom_rlf.insert(arg, V::Inst(id));
                        undo.push((arg, prev));
                    }
                    new_body.push(id);
                    continue;
                }
                let wrap_off = match &self.insts[id as usize].op {
                    Op::Call(f, args)
                        if is_raw_load_fn.get(*f as usize).copied().unwrap_or(false)
                            && args.len() == 6
                            && self.int_k(args[0]) == Some((32, 139)) =>
                    {
                        match args[2] {
                            V::Inst(u)
                                if self.types[self.insts[u as usize].ty.0 as usize]
                                    == TypeDef::Int(32)
                                    && uni.get(u as usize).copied().unwrap_or(false) =>
                            {
                                let already_rlf = matches!(
                                    &self.insts[u as usize].op,
                                    Op::Call(cf, cargs)
                                        if Some(*cf) == rlf_fn
                                            && cargs.len() == 2
                                            && self.int_k(cargs[0]) == Some((32, 118))
                                );
                                (!already_rlf).then_some(V::Inst(u))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(off) = wrap_off {
                    let wrapped = if let Some(&w) = dom_rlf.get(&off) {
                        w
                    } else {
                        let fn_id = *rlf_fn.get_or_insert_with(|| {
                            let sig = self.func_ty(i32t, vec![i32t, i32t]);
                            self.ptr(sig);
                            let V::Func(f) = self.function(
                                "dx.op.waveReadLaneFirst.i32",
                                sig,
                                Some(Attr::NoUnwind),
                                false,
                            ) else {
                                unreachable!()
                            };
                            f
                        });
                        let op_118 = *k118.get_or_insert_with(|| self.i32(118));
                        let rlf_id = self.insts.len() as u32;
                        self.insts.push(Inst {
                            ty: i32t,
                            op: Op::Call(fn_id, vec![op_118, off]),
                        });
                        new_body.push(rlf_id);
                        let prev = dom_rlf.insert(off, V::Inst(rlf_id));
                        undo.push((off, prev));
                        V::Inst(rlf_id)
                    };
                    if let Op::Call(_, args) = &mut self.insts[id as usize].op {
                        args[2] = wrapped;
                    }
                    changed = true;
                }
                new_body.push(id);
            }
            self.blocks[b].body = new_body;
            stack.push(Step::Leave(mark));
            for &child in tree.children[b].iter().rev() {
                stack.push(Step::Enter(child));
            }
        }
        changed
    }

    /// Per instruction: how the handles `createHandleFromHeap` makes with it as their index
    /// take it (`1` = uniform, `2` = non-uniform, `0` = none).
    ///
    /// Early-outs with `kinds.clear()` when no `createHandleFromHeap` exists or
    /// every heap handle shares one uniformity kind. Keeps a `getDimensions`
    /// non-uniform handle's index separate from a uniform load handle's index in
    /// [`Self::merge`] so AMD's `amdxc64` does not crash (`+0x861b9f`, read `0x8`,
    /// LarpCity `#1723`).
    fn fill_heap_index_kinds(&self, order: &[usize], heap_fn: Option<u32>, kinds: &mut Vec<u8>) {
        const UNIFORM_INDEX: u8 = 1;
        const NON_UNIFORM_INDEX: u8 = 2;
        kinds.clear();
        let Some(heap_fn) = heap_fn else {
            return;
        };
        kinds.resize(self.insts.len(), 0);
        let mut seen = 0u8;
        for &b in order {
            for &id in &self.blocks[b].body {
                let Some(inst) = self.insts.get(id as usize) else {
                    continue;
                };
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                if *f != heap_fn {
                    continue;
                }
                let (Some(&V::Inst(index)), Some(&flag)) = (args.get(1), args.get(3)) else {
                    continue;
                };
                if let Some(slot) = kinds.get_mut(index as usize) {
                    let bit = match self.int_k(flag) {
                        Some((_, 0)) => UNIFORM_INDEX,
                        _ => NON_UNIFORM_INDEX,
                    };
                    *slot |= bit;
                    seen |= bit;
                }
            }
        }
        if seen != (UNIFORM_INDEX | NON_UNIFORM_INDEX) {
            kinds.clear();
        }
    }

    /// Traces a pointer operand through `Op::Gep` chains (bounded depth) to
    /// identify its underlying global address space.
    fn ptr_root(&self, mut ptr: V) -> PtrRoot {
        for _ in 0..16 {
            match ptr {
                V::Inst(g) => match &self.insts[g as usize].op {
                    Op::Gep(_, base, _) => ptr = *base,
                    _ => return PtrRoot::Unknown,
                },
                V::Global(g) => {
                    let global = &self.globals[g as usize];
                    if global.init.is_some() {
                        return PtrRoot::ConstGlobal;
                    }
                    if global.space == 3 {
                        return PtrRoot::SharedGlobal;
                    }
                    return PtrRoot::Unknown;
                }
                _ => return PtrRoot::Unknown,
            }
        }
        PtrRoot::Unknown
    }

    /// Constant `mode` argument of a `dx.op.barrier(80, mode)` call.
    fn call_barrier_mode(&self, f: u32, args: &[V]) -> Option<u64> {
        if self.funcs[f as usize].name != "dx.op.barrier" {
            return None;
        }
        if args.first().and_then(|&op| self.int_k(op)).map(|k| k.1) != Some(80) {
            return None;
        }
        args.get(1).and_then(|&m| self.int_k(m)).map(|k| k.1)
    }

    /// A pure shader-stage output sink (`storeOutput`, `storeVertexOutput`,
    /// `storePrimitiveOutput`, `emitIndices`, `emitStream`) that cannot alias
    /// LDS or any cross-wave UAV/buffer/texture resource.
    ///
    /// UAV resource stores (`bufferStore`, `rawBufferStore`, `textureStore`) and
    /// atomics are intentionally excluded so `W34_BARRIERS` never deletes a
    /// barrier protecting cross-wave UAV writes (e.g. 128x128 tiles on NVIDIA).
    fn is_non_lds_sink_store(&self, f: u32) -> bool {
        let name = self.funcs[f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        name.starts_with("storeOutput")
            || name.starts_with("storeVertexOutput")
            || name.starts_with("storePrimitiveOutput")
            || name == "emitIndices"
            || name == "emitStream"
    }

    #[cfg(test)]
    pub(crate) fn barrier_modes(&self) -> Vec<u64> {
        let mut modes = Vec::new();
        for blk in &self.blocks {
            for &i in &blk.body {
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && let Some(mode) = self.call_barrier_mode(*f, args)
                {
                    modes.push(mode);
                }
            }
        }
        modes
    }

    #[cfg(test)]
    pub(crate) fn block_barrier_modes(&self, block: usize) -> Vec<u64> {
        let mut modes = Vec::new();
        for &i in &self.blocks[block].body {
            if let Op::Call(f, args) = &self.insts[i as usize].op
                && let Some(mode) = self.call_barrier_mode(*f, args)
            {
                modes.push(mode);
            }
        }
        modes
    }

    /// One walk over the dominator tree. Returns whether anything changed.
    fn merge(&mut self, passes: u32, cache: &mut MergeCache) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        cache.sync_funcs(self);
        let mut effects = self.effects();
        let tree = self.dominator_tree();
        self.fill_heap_index_kinds(
            &tree.order,
            cache.create_handle_from_heap_fn,
            &mut cache.index_kinds,
        );
        let keep_nu = (passes & FOLD != 0).then(|| self.get_dimensions_handles());
        let def_block = (passes & FOLD != 0).then(|| {
            let mut db = vec![usize::MAX; self.insts.len()];
            for (blk_idx, blk) in self.blocks.iter().enumerate() {
                for &id in blk.phis.iter().chain(&blk.body) {
                    db[id as usize] = blk_idx;
                }
            }
            db
        });
        let keep_first_lane = (passes & IDIOMS != 0).then(|| self.heap_first_lane_reads());
        let strict_fp = self.fast_fp.then(|| self.strict_fp_insts());
        let wave_uni = (passes & REUSE != 0
            && (self.preserve_heap_first_lane || passes & IDIOMS != 0))
            .then_some(cache.wave_rlf_i32_fn)
            .flatten()
            .and_then(|rlf_fn| {
                let mut rlf_count = 0usize;
                for &b in &tree.order {
                    for &id in &self.blocks[b].body {
                        if matches!(self.insts[id as usize].op, Op::Call(f, _) if f == rlf_fn) {
                            rlf_count += 1;
                            if rlf_count >= 2 {
                                return Some(self.wave_uniform_set());
                            }
                        }
                    }
                }
                None
            });
        let kinds_apart = |kinds: &[u8], i: u32, first: V| {
            if kinds.is_empty() {
                return false;
            }
            let V::Inst(f) = first else { return false };
            let (a, b) = (kinds[i as usize], kinds[f as usize]);
            a != 0 && b != 0 && a != b
        };
        let split_effects = crate::emit::opt_split_effects_enabled();
        let immutable_reads = passes & (FIXED | IDIOMS | W34_BARRIERS) != 0
            && !self.stores_to_buffers(&cache.is_buf_store_fn, cache.has_buf_store_fn);
        let barrier_immutable_reads = passes & W34_BARRIERS != 0
            && immutable_reads
            && !self.stores_to_buffers(&cache.is_tex_store_fn, cache.has_tex_store_fn);
        let fixed = (passes & FIXED != 0).then_some(immutable_reads);
        let fixed_every = fixed == Some(true);
        let do_dom_buf = passes & DOM_LOADS != 0
            && cache.has_dom_buf_load
            && !fixed_every
            && (tree.order.len() > 1 || passes & LOADS == 0);
        let do_dom_tex = passes & DOM_LOADS != 0
            && cache.has_dom_tex_load
            && (tree.order.len() > 1 || passes & LOADS == 0);
        let do_dom_loads = do_dom_buf || do_dom_tex;
        if do_dom_loads {
            self.fill_memory_regions(
                &tree,
                &effects,
                split_effects,
                &mut cache.buf_region_entry,
                &mut cache.buf_region_exit,
                &mut cache.tex_region_entry,
                &mut cache.tex_region_exit,
            );
        }
        let annotate_fn = cache.annotate_fn.unwrap_or(u32::MAX);
        let has_raw_load = cache.has_raw_load;
        // A narrower `rawBufferLoad` may reuse an earlier wider-mask load only
        // when it has no `extractvalue(..., 4)` (residency/OOB status) or
        // non-extract use, because OOB status can differ across widths.
        cache.raw_load_unsafe_narrow.clear();
        if has_raw_load && passes & (FIXED | LOADS | DOM_LOADS) != 0 {
            cache.raw_load_unsafe_narrow.resize(self.insts.len(), false);
            for blk in &self.blocks {
                for &u in blk.phis.iter().chain(&blk.body) {
                    match &self.insts[u as usize].op {
                        Op::Extract(V::Inst(src), lane) => {
                            if *lane >= 4 {
                                cache.raw_load_unsafe_narrow[*src as usize] = true;
                            }
                        }
                        op => {
                            for_each_operand(op, |v| {
                                if let V::Inst(src) = v {
                                    cache.raw_load_unsafe_narrow[src as usize] = true;
                                }
                            });
                        }
                    }
                }
                if let Some(Term::CondBr(V::Inst(src), ..)) = blk.term {
                    cache.raw_load_unsafe_narrow[src as usize] = true;
                }
            }
        }
        cache.repl.clear();
        cache.repl.resize(self.insts.len(), None);
        cache.cross_raw.clear();
        cache.cross_raw.resize(self.insts.len(), None);
        let mut has_cross_raw = false;
        let mut uniform = (passes & IDIOMS != 0).then(|| vec![false; self.insts.len()]);
        let mut changed = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if cache.repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&cache.repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one) {
                            cache.repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far).
        let mut known = InstSet::default();
        let mut known_undo: Vec<(u64, u32)> = Vec::new();
        cache.known_dom_loads.clear();
        cache.dom_loads_undo.clear();
        cache.known_dom_raw.clear();
        cache.dom_raw_undo.clear();
        cache.known_raw.clear();
        cache.known_raw_undo.clear();
        // Intra-block reads separated by memory domain so LDS / texture writes
        // do not wipe global buffer SRV CSE (while barriers wipe all domains).
        let mut read_buf = InstSet::default();
        let mut read_tex = InstSet::default();
        let mut read_lds = InstSet::default();
        let mut read_other = InstSet::default();
        cache.read_raw.clear();
        let mut facts = Facts::new(self.insts.len());
        cache.joins.clear();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(usize, usize, usize, usize, usize, usize, usize),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(
                    known_mark,
                    dom_mark,
                    dom_raw_mark,
                    raw_mark,
                    bits_mark,
                    cmp_mark,
                    or_mark,
                ) => {
                    for (hash, idx) in known_undo.drain(known_mark..) {
                        known.remove(hash, idx);
                    }
                    for k in cache.dom_loads_undo.drain(dom_mark..) {
                        cache.known_dom_loads.remove(&k);
                    }
                    for (key, prev) in cache.dom_raw_undo.drain(dom_raw_mark..).rev() {
                        match prev {
                            Some(val) => {
                                cache.known_dom_raw.insert(key, val);
                            }
                            None => {
                                cache.known_dom_raw.remove(&key);
                            }
                        }
                    }
                    for (key, prev) in cache.known_raw_undo.drain(raw_mark..).rev() {
                        match prev {
                            Some(val) => {
                                cache.known_raw.insert(key, val);
                            }
                            None => {
                                cache.known_raw.remove(&key);
                            }
                        }
                    }
                    for idx in facts.bits_undo.drain(bits_mark..) {
                        facts.bits[idx as usize] = 0;
                    }
                    for k in facts.compares_undo.drain(cmp_mark..) {
                        facts.compares.remove(&k);
                    }
                    for pair in facts.or_pairs_undo.drain(or_mark..) {
                        facts.or_pairs.remove(&pair);
                    }
                    continue;
                }
            };
            let known_mark = known_undo.len();
            let dom_mark = cache.dom_loads_undo.len();
            let dom_raw_mark = cache.dom_raw_undo.len();
            let raw_mark = cache.known_raw_undo.len();
            let bits_mark = facts.bits_undo.len();
            let cmp_mark = facts.compares_undo.len();
            let or_mark = facts.or_pairs_undo.len();
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(resolve(&cache.repl, c), b == t, &mut facts, 8);
            }
            let has_bits = !facts.bits_undo.is_empty();
            let known_bit = |facts_bits: &[u8], v: V| match v {
                V::Inst(idx) => match facts_bits[idx as usize] {
                    2 => yes,
                    1 => no,
                    _ => v,
                },
                _ => v,
            };
            let mut buf_region = if do_dom_loads { cache.buf_region_entry[b] } else { 0 };
            let mut tex_region = if do_dom_loads { cache.tex_region_entry[b] } else { 0 };
            let track_dom_here = do_dom_loads && (!tree.children[b].is_empty() || passes & LOADS == 0);
            read_buf.clear();
            read_tex.clear();
            read_lds.clear();
            read_other.clear();
            cache.read_raw.clear();
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                cache.joins.clear();
                for &p in &self.blocks[b].phis {
                    if cache.repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut key: Vec<(usize, V)> = Vec::with_capacity(incoming.len() + 1);
                    for &(v, from) in incoming {
                        key.push((from, resolve(&cache.repl, v)));
                    }
                    key.sort_unstable();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match cache.joins.get(&key) {
                        Some(&first) if !kinds_apart(&cache.index_kinds, p, first) => {
                            if let V::Inst(f) = first && !cache.index_kinds.is_empty() {
                                cache.index_kinds[f as usize] |= cache.index_kinds[p as usize];
                            }
                            cache.repl[p as usize] = Some(first);
                            changed = true;
                        }
                        Some(_) => {}
                        None => {
                            cache.joins.insert(key, V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            let mut barriers = BarrierState::default();
            let mut dropped_kept = false;
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&cache.repl, v);
                    if !has_bits {
                        return v;
                    }
                    let bit = known_bit(&facts.bits, v);
                    changed |= bit != v;
                    bit
                });
                if !facts.compares.is_empty()
                    && let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&(p, x, y))
                {
                    cache.repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                let inst_fast = self.fast_fp
                    && !strict_fp
                        .as_deref()
                        .is_some_and(|s| s.get(i as usize).copied().unwrap_or(false));
                if passes & FOLD != 0
                    && let Some(v) = self.simplify(
                        b,
                        i,
                        def_block.as_deref().unwrap_or(&[]),
                        keep_nu.as_deref().unwrap_or(&[]),
                        inst_fast,
                        &mut changed,
                    )
                {
                    cache.repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if passes & FACTS != 0
                    && let Some(v) = self.fold_with_facts(&facts, i, yes)
                {
                    cache.repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if passes & INT_RANGE != 0
                    && let Some(v) = self.simplify_integer(i, &mut changed)
                {
                    cache.repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if let Some(uniform) = &mut uniform {
                    if let Some(v) = self.fold_idiom(
                        i,
                        uniform,
                        keep_first_lane.as_deref().unwrap_or(&[]),
                        inst_fast,
                        &mut changed,
                    ) {
                        cache.repl[i as usize] = Some(v);
                        changed = true;
                        continue;
                    }
                    if self.funcs.len() != cache.raw_buf_load_ty.len() {
                        cache.sync_funcs(self);
                        effects = self.effects();
                    }
                    uniform[i as usize] =
                        self.uniform_inst(i, uniform, immutable_reads, &cache.fixed_funcs);
                }
                if self.funcs.len() != cache.raw_buf_load_ty.len() {
                    cache.sync_funcs(self);
                    effects = self.effects();
                }
                let class = self.class(&effects, i);
                // Both reuse and synchronization need proof about the memory,
                // not the view: an SRV can overlap a writable heap view. For
                // `W34_BARRIERS`, also exclude `textureStore` from the
                // write-free assumption so heap `rawBufferLoad`s cannot bypass
                // barriers protecting texture stores (while immutable host
                // tables remain fixed reads).
                let is_fixed_read = class == Effect::Reads
                    && (passes & FIXED != 0)
                    && self.fixed_read(i, immutable_reads, &cache.fixed_funcs);
                let is_barrier_fixed_read = class == Effect::Reads
                    && (passes & W34_BARRIERS != 0)
                    && self.fixed_read(i, barrier_immutable_reads, &cache.fixed_funcs);
                let unchanging = match class {
                    Effect::Pure => {
                        (passes & REUSE != 0) || (fixed.is_some() && self.is_host_table_read(i))
                    }
                    Effect::Reads => fixed.is_some() && is_fixed_read,
                    Effect::Lanes => {
                        passes & REUSE != 0
                            && wave_uni
                                .as_deref()
                                .is_some_and(|u| self.is_uniform_wave_rlf_i32(i, u))
                    }
                    _ => false,
                };
                let raw_info = if has_raw_load
                    && passes & (FIXED | LOADS) != 0
                    && class == Effect::Reads
                {
                    self.raw_buf_load_info(i, &cache.raw_buf_load_ty)
                } else {
                    None
                };
                if unchanging {
                    if let Some((rkey, cur_mask, cur_is_f32)) = raw_info
                        && let Some(&(prev_mask, prev_id, prev_is_f32)) = cache.known_raw.get(&rkey)
                        && (prev_mask & cur_mask) == cur_mask
                    {
                        if prev_is_f32 == cur_is_f32
                            && (prev_mask == cur_mask || !cache.raw_load_unsafe_narrow[i as usize])
                        {
                            cache.repl[i as usize] = Some(V::Inst(prev_id));
                            changed = true;
                            continue;
                        }
                        if prev_is_f32 != cur_is_f32
                            && !cache.raw_load_unsafe_narrow[i as usize]
                            && !kinds_apart(&cache.index_kinds, i, V::Inst(prev_id))
                        {
                            if !cache.index_kinds.is_empty() {
                                cache.index_kinds[prev_id as usize] |= cache.index_kinds[i as usize];
                            }
                            cache.cross_raw[i as usize] = Some((prev_id, cur_is_f32));
                            has_cross_raw = true;
                            changed = true;
                            continue;
                        }
                    }
                    let ctx = KeyCtx {
                        insts: &self.insts,
                        types: &self.types,
                        funcs: &self.funcs,
                        consts: &self.consts,
                        fast_fp: inst_fast,
                    };
                    match known.get_or_insert(&ctx, i) {
                        Lookup::Hit(first) if !kinds_apart(&cache.index_kinds, i, first) => {
                            if let V::Inst(f) = first {
                                if !cache.index_kinds.is_empty() {
                                    cache.index_kinds[f as usize] |= cache.index_kinds[i as usize];
                                }
                                if self.pinned_strict.contains(&i) {
                                    self.pinned_strict.insert(f);
                                }
                            }
                            cache.repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                        Lookup::Hit(_) => {}
                        Lookup::Inserted(hash) => known_undo.push((hash, i)),
                        Lookup::Unkeyable => {}
                    }
                    if let Some((rkey, cur_mask, cur_is_f32)) = raw_info {
                        let prev = cache.known_raw.get(&rkey).copied();
                        if prev.is_none_or(|(pm, _, _)| cur_mask.count_ones() > pm.count_ones()) {
                            cache.known_raw.insert(rkey, (cur_mask, i, cur_is_f32));
                            cache.known_raw_undo.push((rkey, prev));
                        }
                    }
                } else {
                    let dom_raw_info = if do_dom_buf
                        && class == Effect::Reads
                        && (!cache.known_dom_raw.is_empty() || track_dom_here)
                    {
                        self.raw_srv_dom_info(i, &cache.raw_buf_load_ty, annotate_fn)
                            .map(|((g, h, idx, off), m, is_f32)| {
                                ((buf_region, g, h, idx, off), m, is_f32)
                            })
                    } else {
                        None
                    };
                    if let Some((rkey, cur_mask, cur_is_f32)) = dom_raw_info
                        && let Some(&(prev_mask, prev_id, prev_is_f32)) =
                            cache.known_dom_raw.get(&rkey)
                        && (prev_mask & cur_mask) == cur_mask
                        && !kinds_apart(&cache.index_kinds, i, V::Inst(prev_id))
                    {
                        if prev_is_f32 == cur_is_f32
                            && (prev_mask == cur_mask || !cache.raw_load_unsafe_narrow[i as usize])
                        {
                            if !cache.index_kinds.is_empty() {
                                cache.index_kinds[prev_id as usize] |= cache.index_kinds[i as usize];
                            }
                            cache.repl[i as usize] = Some(V::Inst(prev_id));
                            changed = true;
                            continue;
                        }
                        if prev_is_f32 != cur_is_f32 && !cache.raw_load_unsafe_narrow[i as usize] {
                            if !cache.index_kinds.is_empty() {
                                cache.index_kinds[prev_id as usize] |= cache.index_kinds[i as usize];
                            }
                            cache.cross_raw[i as usize] = Some((prev_id, cur_is_f32));
                            has_cross_raw = true;
                            changed = true;
                            continue;
                        }
                    }
                    let dom_other_key = if do_dom_loads
                        && dom_raw_info.is_none()
                        && class == Effect::Reads
                        && (!cache.known_dom_loads.is_empty() || track_dom_here)
                    {
                        self.other_dom_load_key(
                            i,
                            &cache.dom_load_kind,
                            annotate_fn,
                            do_dom_buf,
                            do_dom_tex,
                        )
                        .map(|(is_tex, f, key_args)| {
                            (if is_tex { tex_region } else { buf_region }, f, key_args)
                        })
                    } else {
                        None
                    };
                    if let Some(ref key) = dom_other_key
                        && let Some(&first) = cache.known_dom_loads.get(key)
                        && !kinds_apart(&cache.index_kinds, i, first)
                    {
                        if let V::Inst(f) = first && !cache.index_kinds.is_empty() {
                            cache.index_kinds[f as usize] |= cache.index_kinds[i as usize];
                        }
                        cache.repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                    // Reads of memory, and wave operations (the same lanes run
                    // the whole block): the block's own earlier one.
                    if passes & LOADS != 0 && matches!(class, Effect::Reads | Effect::Lanes) {
                        if let Some((rkey, cur_mask, cur_is_f32)) = raw_info
                            && let Some(&(prev_mask, prev_id, prev_is_f32)) =
                                cache.read_raw.get(&rkey)
                            && (prev_mask & cur_mask) == cur_mask
                        {
                            if prev_is_f32 == cur_is_f32
                                && (prev_mask == cur_mask
                                    || !cache.raw_load_unsafe_narrow[i as usize])
                            {
                                cache.repl[i as usize] = Some(V::Inst(prev_id));
                                changed = true;
                                continue;
                            }
                            if prev_is_f32 != cur_is_f32
                                && !cache.raw_load_unsafe_narrow[i as usize]
                                && !kinds_apart(&cache.index_kinds, i, V::Inst(prev_id))
                            {
                                if !cache.index_kinds.is_empty() {
                                    cache.index_kinds[prev_id as usize] |=
                                        cache.index_kinds[i as usize];
                                }
                                cache.cross_raw[i as usize] = Some((prev_id, cur_is_f32));
                                has_cross_raw = true;
                                changed = true;
                                continue;
                            }
                        }
                        let domain = if class == Effect::Lanes {
                            ReadDomain::Other
                        } else {
                            match &self.insts[i as usize].op {
                                Op::Load(p) if self.is_lds_ptr(*p) => ReadDomain::Lds,
                                Op::Call(f, _) => cache.read_domain[*f as usize],
                                _ => ReadDomain::Other,
                            }
                        };
                        let read_set = match domain {
                            ReadDomain::Buffer => &mut read_buf,
                            ReadDomain::Texture => &mut read_tex,
                            ReadDomain::Lds => &mut read_lds,
                            ReadDomain::Other => &mut read_other,
                        };
                        let ctx = KeyCtx {
                            insts: &self.insts,
                            types: &self.types,
                            funcs: &self.funcs,
                            consts: &self.consts,
                            fast_fp: inst_fast,
                        };
                        if let Lookup::Hit(first) = read_set.get_or_insert(&ctx, i)
                            && !kinds_apart(&cache.index_kinds, i, first)
                        {
                            if let V::Inst(f) = first && !cache.index_kinds.is_empty() {
                                cache.index_kinds[f as usize] |= cache.index_kinds[i as usize];
                            }
                            cache.repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                        if let Some((rkey, cur_mask, cur_is_f32)) = raw_info {
                            let prev = cache.read_raw.get(&rkey).copied();
                            if prev.is_none_or(|(pm, _, _)| cur_mask.count_ones() > pm.count_ones())
                            {
                                cache.read_raw.insert(rkey, (cur_mask, i, cur_is_f32));
                            }
                        }
                    }
                    if track_dom_here {
                        if let Some((rkey, cur_mask, cur_is_f32)) = dom_raw_info {
                            let prev = cache.known_dom_raw.get(&rkey).copied();
                            if prev.is_none_or(|(pm, pid, _)| {
                                cur_mask.count_ones() > pm.count_ones()
                                    && !kinds_apart(&cache.index_kinds, i, V::Inst(pid))
                            }) {
                                cache.known_dom_raw.insert(rkey, (cur_mask, i, cur_is_f32));
                                cache.dom_raw_undo.push((rkey, prev));
                            }
                        } else if let Some(key) = dom_other_key
                            && let std::collections::hash_map::Entry::Vacant(slot) =
                                cache.known_dom_loads.entry(key.clone())
                        {
                            // Insert only when vacant so a child block kept apart by
                            // `kinds_apart` never overwrites a dominator's entry (which
                            // `dom_loads_undo` would then delete on leave for siblings).
                            slot.insert(V::Inst(i));
                            cache.dom_loads_undo.push(key);
                        }
                    }
                }
                if passes & W34_BARRIERS != 0 {
                    match &self.insts[i as usize].op {
                        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {
                            barriers.reset();
                        }
                        Op::Load(ptr) => {
                            let root = self.ptr_root(*ptr);
                            barriers.on_load(root);
                        }
                        Op::Call(f, args) => {
                            let f = *f;
                            if self.funcs[f as usize].name == "dx.op.barrier" {
                                if let Some(mode) = self.call_barrier_mode(f, args) {
                                    // 1. Adjacent covered barrier: drop B2 if prev covers all its bits.
                                    if let Some(prev) = barriers.adj
                                        && (mode & prev) == mode
                                    {
                                        changed = true;
                                        continue;
                                    }
                                    // 2. RAR TGSM-only middle barrier bounded on the right by a covering group+TGSM barrier.
                                    if let RarState::AfterMid {
                                        anchor_mode,
                                        mid_mode,
                                        mid_pos,
                                        saw_lds_load: true,
                                    } = barriers.rar
                                        && (mode & 9) == 9
                                        && BarrierState::is_group_tgsm_only(mid_mode)
                                        && (mid_mode & anchor_mode) == mid_mode
                                        && (mid_mode & mode) == mid_mode
                                    {
                                        kept[mid_pos] = u32::MAX;
                                        dropped_kept = true;
                                        changed = true;
                                    }
                                    let pos = kept.len();
                                    barriers.adj = Some(mode);
                                    barriers.dead_tail =
                                        BarrierState::is_group_tgsm_only(mode).then_some(pos);
                                    barriers.rar = if (mode & 9) == 9 {
                                        match barriers.rar {
                                            RarState::AfterAnchor {
                                                anchor_mode,
                                                saw_lds_load: true,
                                            } if BarrierState::is_group_tgsm_only(mode)
                                                && (mode & anchor_mode) == mode =>
                                            {
                                                RarState::AfterMid {
                                                    anchor_mode,
                                                    mid_mode: mode,
                                                    mid_pos: pos,
                                                    saw_lds_load: false,
                                                }
                                            }
                                            _ => RarState::AfterAnchor {
                                                anchor_mode: mode,
                                                saw_lds_load: false,
                                            },
                                        }
                                    } else {
                                        RarState::None
                                    };
                                } else {
                                    barriers.reset();
                                }
                            } else {
                                match class {
                                    Effect::Pure => {}
                                    Effect::Reads if !is_barrier_fixed_read => barriers.reset(),
                                    Effect::Reads | Effect::Lanes => barriers.adj = None,
                                    e if e.is_write() => {
                                        if self.is_non_lds_sink_store(f) {
                                            barriers.on_non_lds_sink_store();
                                        } else {
                                            barriers.reset();
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if class.is_write() {
                    if class.writes_buf(split_effects) {
                        buf_region = self.blocks.len() + i as usize;
                        read_buf.clear();
                        cache.read_raw.clear();
                    }
                    if class.writes_tex(split_effects) {
                        tex_region = self.blocks.len() + i as usize;
                        read_tex.clear();
                    }
                    if class.writes_lds(split_effects) {
                        read_lds.clear();
                    }
                    read_other.clear();
                }
                kept.push(i);
            }
            if passes & W34_BARRIERS != 0 && matches!(self.blocks[b].term, Some(Term::Ret)) {
                if let RarState::AfterMid {
                    mid_mode,
                    mid_pos,
                    saw_lds_load: true,
                    ..
                } = barriers.rar
                    && BarrierState::is_group_tgsm_only(mid_mode)
                {
                    kept[mid_pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                } else if let RarState::TailBeforeRet { mid_pos } = barriers.rar {
                    kept[mid_pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                }
                if barrier_immutable_reads
                    && let Some(pos) = barriers.dead_tail
                    && kept[pos] != u32::MAX
                {
                    kept[pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                }
            }
            if dropped_kept {
                kept.retain(|&x| x != u32::MAX);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = resolve(&cache.repl, c);
                let c = if has_bits { known_bit(&facts.bits, c) } else { c };
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(
                known_mark,
                dom_mark,
                dom_raw_mark,
                raw_mark,
                bits_mark,
                cmp_mark,
                or_mark,
            ));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        self.rewrite_values(&cache.repl);
        if has_cross_raw {
            let i32t = self.int(32);
            let f32t = self.float();
            for b in 0..self.blocks.len() {
                let has_any = self.blocks[b].body.iter().any(|&u| {
                    matches!(
                        self.insts[u as usize].op,
                        Op::Extract(V::Inst(src), _)
                            if cache.cross_raw.get(src as usize).copied().flatten().is_some()
                    )
                });
                if !has_any {
                    continue;
                }
                let old_body = std::mem::take(&mut self.blocks[b].body);
                let mut new_body = Vec::with_capacity(old_body.len() + 4);
                for u in old_body {
                    if let Op::Extract(V::Inst(src), lane) = self.insts[u as usize].op
                        && let Some((prev_id, target_is_f32)) =
                            cache.cross_raw.get(src as usize).copied().flatten()
                    {
                        let prev_elem_ty = if target_is_f32 { i32t } else { f32t };
                        let ext_id = self.insts.len() as u32;
                        self.insts.push(Inst {
                            ty: prev_elem_ty,
                            op: Op::Extract(V::Inst(prev_id), lane),
                        });
                        self.insts[u as usize].op = Op::Cast(Cast::Bitcast, V::Inst(ext_id));
                        new_body.push(ext_id);
                    }
                    new_body.push(u);
                }
                self.blocks[b].body = new_body;
            }
        }
        true
    }

    fn rewrite_values(&mut self, repl: &[Option<V>]) {
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(repl, v));
            }
        }
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    fn prune(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[b].term = Some(Term::Br(taken));
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    /// A branch on the negation of a condition goes on the condition, its two
    /// ways exchanged: `br (xor c, true), a, b` is `br c, b, a`. One
    /// instruction less where nothing else reads the negation.
    ///
    /// Also required for AMD's compiler (`amdxc64.dll`, RX 7800 XT): the shadow
    /// tile classifier (`9991e29feaa26e3e`) branched on `xor (icmp ne 0, phi), true`
    /// and lost direct sunlight without plain conditions (`iceboerg00/larp-amd` 5414ec2).
    fn branch_on_plain_conditions(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(mut c, mut t, mut f)) = self.blocks[b].term else {
                continue;
            };
            if t == f {
                continue;
            }
            let mut plain = false;
            while let Some(x) = self.bool_not(c) {
                c = x;
                std::mem::swap(&mut t, &mut f);
                plain = true;
            }
            if plain {
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
                changed = true;
            }
        }
        changed
    }

    /// Folds small two-arm diamonds whose memory ops were hoisted out by
    /// `place_descriptors` (such as `in_heap` view-shift diamonds leaving
    /// only `extractvalue` or `slt(entry, 0)` joins) into branchless `select`s
    /// (OceanDrive 73a5cfdb78).
    fn fold_simple_diamonds(&mut self) {
        for _ in 0..8 {
            if self.blocks.len() < 3 {
                break;
            }
            let reached = self.reached();
            let mut incoming_edges = vec![0usize; self.blocks.len()];
            for (b, block) in self.blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &to in successors(block.term).iter() {
                    incoming_edges[to] += 1;
                }
            }
            let mut touched = vec![false; self.blocks.len()];
            let mut repl = vec![None; self.insts.len()];
            let mut changed = false;

            for entry in 0..self.blocks.len() {
                if !reached[entry] || touched[entry] {
                    continue;
                }
                let Some(Term::CondBr(cond, t, f)) = self.blocks[entry].term else {
                    continue;
                };
                if t == f {
                    continue;
                }
                let is_arm = |b: usize, m: usize, incoming: &[usize], touched: &[bool]| {
                    b != 0
                        && b != entry
                        && b != m
                        && !touched[b]
                        && incoming[b] == 1
                        && self.blocks[b].phis.is_empty()
                        && matches!(self.blocks[b].term, Some(Term::Br(x)) if x == m)
                };

                let Some(Term::Br(m)) = self.blocks[t].term else {
                    continue;
                };
                if m == 0
                    || m == entry
                    || touched[m]
                    || !is_arm(t, m, &incoming_edges, &touched)
                    || !is_arm(f, m, &incoming_edges, &touched)
                {
                    continue;
                }

                let pure_inst = |i: u32| {
                    matches!(
                        &self.insts[i as usize].op,
                        Op::Extract(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..)
                    ) || matches!(
                        &self.insts[i as usize].op,
                        Op::Bin(op, ..)
                            if !matches!(op, Bin::SDiv | Bin::UDiv | Bin::URem)
                    )
                };
                let tb = &self.blocks[t].body;
                let fb = &self.blocks[f].body;
                if tb.len() + fb.len() > 4
                    || !tb.iter().all(|&i| pure_inst(i))
                    || !fb.iter().all(|&i| pure_inst(i))
                {
                    continue;
                }
                let has_extract = tb
                    .iter()
                    .chain(fb.iter())
                    .any(|&i| matches!(self.insts[i as usize].op, Op::Extract(..)));
                let is_in_heap_cmp = matches!(
                    self.op_of(cond),
                    Some(&Op::Cmp(pred::SLT, _, zero)) if self.int_k(zero) == Some((32, 0))
                );
                if !has_extract && !is_in_heap_cmp {
                    continue;
                }

                let mut phi_pairs = Vec::with_capacity(self.blocks[m].phis.len());
                let mut phis_ok = true;
                for &p in &self.blocks[m].phis {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        phis_ok = false;
                        break;
                    };
                    let vt = incoming.iter().rfind(|&&(_, from)| from == t).map(|&(v, _)| v);
                    let vf = incoming.iter().rfind(|&&(_, from)| from == f).map(|&(v, _)| v);
                    let (Some(vt), Some(vf)) = (vt, vf) else {
                        phis_ok = false;
                        break;
                    };
                    let ty = self.insts[p as usize].ty;
                    let select_legal = matches!(
                        self.types[ty.0 as usize],
                        TypeDef::Int(_) | TypeDef::Half | TypeDef::Float | TypeDef::Double
                    );
                    if vt != vf && !select_legal {
                        phis_ok = false;
                        break;
                    }
                    phi_pairs.push((p, vt, vf));
                }
                if !phis_ok {
                    continue;
                }

                let arm_t = std::mem::take(&mut self.blocks[t]);
                self.blocks[entry].body.extend(arm_t.body);
                let arm_f = std::mem::take(&mut self.blocks[f]);
                self.blocks[entry].body.extend(arm_f.body);
                touched[t] = true;
                touched[f] = true;

                let mut remaining_phis = Vec::new();
                for (p, vt, vf) in phi_pairs {
                    let sel = if vt == vf { vt } else { self.select(entry, cond, vt, vf) };
                    let Op::Phi(incoming) = &mut self.insts[p as usize].op else {
                        unreachable!()
                    };
                    incoming.retain(|&(_, from)| reached[from] && from != t && from != f);
                    if incoming.is_empty() {
                        repl[p as usize] = Some(sel);
                    } else {
                        incoming.push((sel, entry));
                        remaining_phis.push(p);
                    }
                }
                self.blocks[m].phis = remaining_phis;
                self.blocks[entry].term = Some(Term::Br(m));
                incoming_edges[m] = incoming_edges[m].saturating_sub(1);
                touched[entry] = true;
                touched[m] = true;
                changed = true;
            }

            if !changed {
                break;
            }
            if repl.iter().any(Option::is_some) {
                repl.resize(self.insts.len(), None);
                self.rewrite_values(&repl);
            }
        }
    }

    /// A block reached solely by an unconditional branch can continue in
    /// its predecessor. Calls stay in order and every outgoing phi still
    /// gets the same value on the renamed edge.
    fn merge_linear_blocks(&mut self) {
        if self.blocks.len() < 2 {
            return;
        }
        let reached = self.reached();
        let mut incoming_edges = vec![0; self.blocks.len()];
        for block in &self.blocks {
            for &to in successors(block.term).iter() {
                incoming_edges[to] += 1;
            }
        }
        let mut repl = vec![None; self.insts.len()];
        for b in (0..self.blocks.len()).filter(|&b| reached[b]) {
            while let Some(Term::Br(to)) = self.blocks[b].term {
                if to == 0 || to == b || incoming_edges[to] != 1 {
                    break;
                }
                let next = std::mem::take(&mut self.blocks[to]);
                for i in next.phis {
                    let Op::Phi(incoming) = &self.insts[i as usize].op else {
                        unreachable!()
                    };
                    let &[(value, from)] = incoming.as_slice() else {
                        unreachable!("one incoming edge")
                    };
                    debug_assert_eq!(from, b);
                    repl[i as usize] = Some(value);
                }
                self.blocks[b].body.extend(next.body);
                self.blocks[b].term = next.term;
                for &succ in successors(next.term).iter() {
                    for &i in &self.blocks[succ].phis {
                        let Op::Phi(incoming) = &mut self.insts[i as usize].op else {
                            unreachable!()
                        };
                        for (_, from) in incoming {
                            if *from == to {
                                *from = b;
                            }
                        }
                    }
                }
            }
        }
        if repl.iter().any(Option::is_some) {
            self.rewrite_values(&repl);
        }
    }

    /// Whether instruction `i` must stay whatever reads it.
    fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize].is_write(),
            _ => false,
        }
    }

    /// Simplifies the CFG in place by folding identical-target conditional
    /// branches (`CondBr(_, t, t)` -> `Br(t)`), threading empty phi-free
    /// trampolines into phi-free targets, and coalescing single-predecessor
    /// unconditional chains (`a: Br(b)` into `a`) (`larpcity/larp#3758`).
    fn simplify_cfg(&mut self, reached: Option<Vec<bool>>) -> bool {
        let n = self.blocks.len();
        if n <= 1 {
            return false;
        }
        let mut reached = reached.unwrap_or_else(|| self.reached());
        let mut pred_count = vec![0usize; n];
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            for &s in successors(self.blocks[b].term).iter() {
                pred_count[s] += 1;
            }
        }
        let resolve_opt = |repl: &[Option<V>], v: V| -> V {
            if repl.is_empty() { v } else { resolve(repl, v) }
        };
        let mut repl: Vec<Option<V>> = Vec::new();
        let mut phi_marks = vec![0u32; self.insts.len()];
        let mut phi_gen = 0u32;
        let mut any_changed = false;
        let mut any_phi_replaced = false;

        loop {
            let mut round = false;

            // 1. Fold `CondBr(_, t, t)` -> `Br(t)` when every phi in `t`
            // agrees on a single incoming value for `b`.
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else {
                    continue;
                };
                if t != f {
                    continue;
                }
                let mut can_fold = true;
                for &p in &self.blocks[t].phis {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        can_fold = false;
                        break;
                    };
                    let mut vals = incoming
                        .iter()
                        .filter(|&&(_, from)| from == b)
                        .map(|&(v, _)| resolve_opt(&repl, v));
                    if let Some(first) = vals.next()
                        && !vals.all(|v| v == first)
                    {
                        can_fold = false;
                        break;
                    }
                }
                if !can_fold {
                    continue;
                }
                for &p in &self.blocks[t].phis {
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        let mut kept_one = false;
                        incoming.retain(|&(_, from)| {
                            if from == b {
                                if kept_one {
                                    return false;
                                }
                                kept_one = true;
                            }
                            true
                        });
                    }
                }
                self.blocks[b].term = Some(Term::Br(t));
                pred_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            // 2. Coalesce single-predecessor unconditional fallthrough `a -> b`.
            for a in 0..n {
                if !reached[a] {
                    continue;
                }
                while let Some(Term::Br(b)) = self.blocks[a].term {
                    if b == 0 || b == a || pred_count[b] != 1 {
                        break;
                    }
                    let mut phi_vals: Vec<(u32, V)> = Vec::new();
                    let mut ok = true;
                    if !self.blocks[b].phis.is_empty() {
                        phi_gen += 1;
                        for &pid in &self.blocks[b].phis {
                            phi_marks[pid as usize] = phi_gen;
                        }
                    }
                    for &p in &self.blocks[b].phis {
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            ok = false;
                            break;
                        };
                        let mut from_a = incoming
                            .iter()
                            .filter(|&&(_, from)| from == a)
                            .map(|&(v, _)| resolve_opt(&repl, v));
                        let Some(first) = from_a.next() else {
                            ok = false;
                            break;
                        };
                        if !from_a.all(|v| v == first) {
                            ok = false;
                            break;
                        }
                        if let V::Inst(id) = first
                            && phi_marks[id as usize] == phi_gen
                        {
                            ok = false;
                            break;
                        }
                        phi_vals.push((p, first));
                    }
                    if !ok {
                        break;
                    }
                    if !phi_vals.is_empty() && repl.is_empty() {
                        repl.resize(self.insts.len(), None);
                    }
                    for (p, v) in phi_vals {
                        repl[p as usize] = Some(v);
                        any_phi_replaced = true;
                    }
                    let b_body = std::mem::take(&mut self.blocks[b].body);
                    let b_term = self.blocks[b].term.take();
                    self.blocks[b].phis.clear();
                    self.blocks[a].body.extend(b_body);
                    self.blocks[a].term = b_term;
                    reached[b] = false;
                    pred_count[b] = 0;

                    let succs = successors(b_term);
                    for (idx, &s) in succs.iter().enumerate() {
                        if succs[..idx].contains(&s) {
                            continue;
                        }
                        for &q in &self.blocks[s].phis {
                            if let Op::Phi(incoming) = &mut self.insts[q as usize].op {
                                for (_, from) in incoming.iter_mut() {
                                    if *from == b {
                                        *from = a;
                                    }
                                }
                            }
                        }
                    }
                    round = true;
                    any_changed = true;
                }
            }

            // 3. Thread jumps through empty phi-free trampolines.
            let mut thread_next = vec![None; n];
            for e in 1..n {
                if reached[e]
                    && self.blocks[e].phis.is_empty()
                    && self.blocks[e].body.is_empty()
                    && let Some(Term::Br(t)) = self.blocks[e].term
                    && t != 0
                    && t != e
                    && self.blocks[t].phis.is_empty()
                {
                    thread_next[e] = Some(t);
                }
            }
            let mut state = vec![0u8; n];
            state[0] = 2;
            let mut dest: Vec<usize> = (0..n).collect();
            let mut stack: Vec<usize> = Vec::new();
            for start in 1..n {
                if state[start] != 0 || thread_next[start].is_none() {
                    state[start] = 2;
                    continue;
                }
                stack.clear();
                let mut cur = start;
                let final_dest = loop {
                    if state[cur] == 2 {
                        break dest[cur];
                    }
                    if state[cur] == 1 {
                        let cyc_start =
                            stack.iter().position(|&b| b == cur).expect("cycle node on stack");
                        let rep = stack[cyc_start..]
                            .iter()
                            .copied()
                            .min_by_key(|&b| (pred_count[b] <= 1, b))
                            .expect("non-empty cycle");
                        if let Some(old_next) = thread_next[rep].take() {
                            self.blocks[rep].term = Some(Term::Br(rep));
                            pred_count[old_next] -= 1;
                            pred_count[rep] += 1;
                            round = true;
                            any_changed = true;
                        }
                        break rep;
                    }
                    if let Some(nxt) = thread_next[cur] {
                        state[cur] = 1;
                        stack.push(cur);
                        cur = nxt;
                    } else {
                        state[cur] = 2;
                        dest[cur] = cur;
                        break cur;
                    }
                };
                for b in stack.drain(..) {
                    state[b] = 2;
                    dest[b] = final_dest;
                }
            }

            let can_single_thread = |arm: usize, target: usize, pred_count: &[usize]| -> bool {
                if arm == target || !reached[target] || pred_count[target] != 1 {
                    return false;
                }
                let mut cur = arm;
                let mut steps = 0usize;
                while cur != target {
                    if pred_count[cur] != 1 || steps >= n {
                        return false;
                    }
                    let Some(nxt) = thread_next[cur] else {
                        return false;
                    };
                    cur = nxt;
                    steps += 1;
                }
                true
            };

            for p in 0..n {
                if !reached[p] || thread_next[p].is_some() {
                    continue;
                }
                match self.blocks[p].term {
                    Some(Term::Br(dst)) => {
                        let ta = dest[dst];
                        if ta != dst {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[dst] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        }
                    }
                    Some(Term::CondBr(c, a, b)) => {
                        let (ta, tb) = (dest[a], dest[b]);
                        if ta == tb && self.blocks[ta].phis.is_empty() {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[a] -= 1;
                            pred_count[b] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        } else if ta != tb {
                            let mut na = a;
                            let mut nb = b;
                            let mut term_changed = false;
                            if a != ta && can_single_thread(a, ta, &pred_count) {
                                na = ta;
                                pred_count[a] -= 1;
                                pred_count[ta] += 1;
                                term_changed = true;
                            }
                            if b != tb && can_single_thread(b, tb, &pred_count) {
                                nb = tb;
                                pred_count[b] -= 1;
                                pred_count[tb] += 1;
                                term_changed = true;
                            }
                            if term_changed {
                                self.blocks[p].term = Some(Term::CondBr(c, na, nb));
                                round = true;
                                any_changed = true;
                            }
                        }
                    }
                    _ => {}
                }
            }

            let reap_dead_trampolines = |blocks: &mut [super::Block],
                                         reached: &mut [bool],
                                         pred_count: &mut [usize],
                                         thread_next: &[Option<usize>],
                                         round: &mut bool,
                                         any_changed: &mut bool| {
                let mut dead_q = Vec::new();
                for e in 1..n {
                    if reached[e] && pred_count[e] == 0 && thread_next[e].is_some() {
                        dead_q.push(e);
                    }
                }
                let mut qi = 0;
                while qi < dead_q.len() {
                    let e = dead_q[qi];
                    qi += 1;
                    if !reached[e] {
                        continue;
                    }
                    if let Some(Term::Br(nxt)) = blocks[e].term {
                        reached[e] = false;
                        blocks[e].term = None;
                        pred_count[nxt] -= 1;
                        if reached[nxt] && pred_count[nxt] == 0 && thread_next[nxt].is_some() {
                            dead_q.push(nxt);
                        }
                        *round = true;
                        *any_changed = true;
                    }
                }
            };

            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            for e in 1..n {
                if !reached[e] || thread_next[e].is_none() {
                    continue;
                }
                if let Some(Term::Br(dst)) = self.blocks[e].term {
                    let ta = dest[dst];
                    if ta != dst {
                        self.blocks[e].term = Some(Term::Br(ta));
                        pred_count[dst] -= 1;
                        pred_count[ta] += 1;
                        round = true;
                        any_changed = true;
                    }
                }
            }

            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            if !round {
                break;
            }
        }

        if any_phi_replaced {
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                    self.blocks[b].term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for (b, blk) in blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
                }
            }
        }

        any_changed
    }

    /// [`DEAD`]: keeps the instructions with an effect, the branch
    /// conditions, and what they read, transitively; the rest leave their
    /// blocks. Blocks no branch reaches are emptied (they are not written).
    fn drop_dead(&mut self) {
        let effects = self.effects();
        self.drop_dead_insts(&effects);
        self.drop_unused_functions();
        self.drop_unused_tables();
    }

    fn drop_dead_insts(&mut self, effects: &[Effect]) -> Vec<bool> {
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
        reached
    }

    /// Merges contiguous non-overlapping raw-buffer SRV `rawBufferLoad` calls in
    /// the same block and memory region (up to 4 dwords, `mask = 1/3/7`) into a
    /// single wide load placed at the earliest load in the run.
    fn coalesce_raw_loads(&mut self) -> bool {
        let mut repl_extract: FxHashMap<(u32, u32), (V, u32)> = FxHashMap::default();
        let mut only_extract_uses = vec![true; self.insts.len()];
        for blk in &self.blocks {
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(id) = v {
                        only_extract_uses[id as usize] = false;
                    }
                });
            }
            for &id in &blk.body {
                if matches!(self.insts[id as usize].op, Op::Extract(V::Inst(_), 0..=3)) {
                    continue;
                }
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v {
                        only_extract_uses[src as usize] = false;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(id), _, _)) = blk.term {
                only_extract_uses[id as usize] = false;
            }
        }
        let effects = self.effects();
        let i32_ty = self.int(32);
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut def_pos = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
            for (pos, &id) in blk.body.iter().enumerate() {
                def_block[id as usize] = b;
                def_pos[id as usize] = pos;
            }
        }
        let is_before = |v: V, b: usize, pos: usize| -> bool {
            let V::Inst(id) = v else {
                return true;
            };
            (id as usize) < def_block.len()
                && (def_block[id as usize] != b || def_pos[id as usize] < pos)
        };

        #[derive(Clone)]
        struct Candidate {
            pos: usize,
            inst: u32,
            handle: V,
            terms: Vec<V>,
            base_const: u32,
            clamped_2gb: bool,
            off: u32,
            width: u32,
            orig_align: u32,
            addr: V,
        }

        let split_effects = crate::emit::opt_split_effects_enabled();
        let mut any_changed = false;
        let num_blocks = self.blocks.len();
        for b in 0..num_blocks {
            let body_len = self.blocks[b].body.len();
            let mut region_id = 0usize;
            let mut by_key: BTreeMap<(usize, V, Vec<V>, u32, bool, u32), Vec<Candidate>> =
                BTreeMap::new();
            for pos in 0..body_len {
                let id = self.blocks[b].body[pos];
                if self.class(&effects, id).writes_buf(split_effects) {
                    region_id += 1;
                    continue;
                }
                let Some((f, args, _)) = self.raw_srv_load(id) else {
                    continue;
                };
                if !only_extract_uses[id as usize] {
                    continue;
                }
                let [_, handle, index, elem_off, mask_v, align_v] = args else {
                    continue;
                };
                if !matches!(
                    elem_off,
                    V::Const(c) if matches!(self.consts[*c as usize].1, Const::Undef)
                ) {
                    continue;
                }
                let Some((32, orig_align)) = self.int_k(*align_v) else {
                    continue;
                };
                if !matches!(orig_align, 4 | 8 | 16) {
                    continue;
                }
                let Some((8, mask_bits)) = self.int_k(*mask_v) else {
                    continue;
                };
                let width = match mask_bits {
                    1 => 1,
                    3 => 2,
                    7 => 3,
                    _ => continue,
                };
                let Some((terms, base_const, off, clamped_2gb)) =
                    self.raw_load_terms_offset(*index)
                else {
                    continue;
                };
                if !terms.is_empty() && off >= 0x1000_0000 {
                    continue;
                }
                by_key
                    .entry((region_id, *handle, terms.clone(), base_const, clamped_2gb, f))
                    .or_default()
                    .push(Candidate {
                        pos,
                        inst: id,
                        handle: *handle,
                        terms,
                        base_const,
                        clamped_2gb,
                        off,
                        width,
                        orig_align: orig_align as u32,
                        addr: *index,
                    });
            }
            if by_key.is_empty() {
                continue;
            }
            let mut removed = vec![false; body_len];
            let mut insertions: Vec<(usize, u32)> = Vec::new();
            for (_, mut cands) in by_key {
                if cands.len() < 2 {
                    continue;
                }
                cands.sort_by_key(|c| (c.off, c.pos));
                let mut i = 0;
                while i < cands.len() {
                    let run_start = cands[i].off;
                    let start_align = self.known_align(cands[i].addr, 12);
                    let mut run = vec![cands[i].clone()];
                    let mut cur_end = run_start.saturating_add(4 * cands[i].width);
                    let mut has_gap = false;
                    let mut j = i + 1;
                    while j < cands.len() && cur_end - run_start < 16 {
                        if let Some(new_end) = cands[j].off.checked_add(4 * cands[j].width)
                            && new_end - run_start <= 16
                            && (cands[j].off == cur_end
                                || (cands[j].off == cur_end + 4
                                    && new_end - run_start <= start_align))
                        {
                            if cands[j].off == cur_end + 4 {
                                has_gap = true;
                            }
                            cur_end = new_end;
                            run.push(cands[j].clone());
                            j += 1;
                        } else if cands[j].off < cur_end {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    let total_dwords = (cur_end - run_start) / 4;
                    i = if run.len() >= 2 { j } else { i + 1 };
                    if run.len() < 2 {
                        continue;
                    }
                    let first_pos = run.iter().map(|c| c.pos).min().unwrap();
                    let min_cand = &run[0];
                    if !is_before(min_cand.handle, b, first_pos) {
                        continue;
                    }
                    if !min_cand
                        .terms
                        .iter()
                        .all(|&t| is_before(t, b, first_pos))
                    {
                        continue;
                    }
                    let wide_mask = self.i8(((1u32 << total_dwords) - 1) as u8);
                    let ins_mark = insertions.len();
                    let wide_addr = if is_before(min_cand.addr, b, first_pos) {
                        min_cand.addr
                    } else if !min_cand.terms.is_empty() {
                        let mut acc = min_cand.terms[0];
                        for &t in &min_cand.terms[1..] {
                            let add_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Bin(Bin::Add, acc, t),
                            });
                            insertions.push((first_pos, add_id));
                            acc = V::Inst(add_id);
                        }
                        let total_off = min_cand.base_const.wrapping_add(min_cand.off);
                        if total_off != 0 {
                            let off_c = self.i32(total_off);
                            let add_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Bin(Bin::Add, acc, off_c),
                            });
                            insertions.push((first_pos, add_id));
                            acc = V::Inst(add_id);
                        }
                        if min_cand.clamped_2gb {
                            let sig = self.func_ty(i32_ty, vec![i32_ty; 3]);
                            let V::Func(bin_f) = self.function(
                                "dx.op.binary.i32",
                                sig,
                                Some(Attr::ReadNone),
                                false,
                            ) else {
                                unreachable!()
                            };
                            let k40 = self.i32(40);
                            let k_limit = self.i32(0x7fff_ffc0);
                            let umin_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Call(bin_f, vec![k40, acc, k_limit]),
                            });
                            insertions.push((first_pos, umin_id));
                            acc = V::Inst(umin_id);
                        }
                        acc
                    } else {
                        continue;
                    };
                    let wide_align = self.known_align(wide_addr, 12);
                    if has_gap && cur_end - run_start > wide_align {
                        insertions.truncate(ins_mark);
                        continue;
                    }

                    let new_align = if total_dwords == 3 {
                        4
                    } else {
                        let natural_cap = match total_dwords {
                            2 => 8u32,
                            4 => 16u32,
                            _ => 4u32,
                        };
                        let prov_align = wide_align
                            .min(natural_cap)
                            .max(min_cand.orig_align.min(natural_cap));
                        if prov_align >= 16 {
                            16
                        } else if prov_align >= 8 {
                            8
                        } else {
                            4
                        }
                    };
                    let new_align_v = self.i32(new_align);
                    if let Op::Call(_, ref mut args) = self.insts[min_cand.inst as usize].op {
                        args[2] = wide_addr;
                        args[4] = wide_mask;
                        args[5] = new_align_v;
                    }
                    if min_cand.pos != first_pos {
                        removed[min_cand.pos] = true;
                        insertions.push((first_pos, min_cand.inst));
                    }
                    let wide_v = V::Inst(min_cand.inst);
                    for c in &run {
                        let lane_base = (c.off - run_start) / 4;
                        if c.inst != min_cand.inst {
                            removed[c.pos] = true;
                        }
                        for k in 0..c.width {
                            let dst_lane = lane_base + k;
                            if !(c.inst == min_cand.inst && dst_lane == k) {
                                repl_extract.insert((c.inst, k), (wide_v, dst_lane));
                            }
                        }
                    }
                    any_changed = true;
                }
            }
            if !removed.iter().any(|&r| r) && insertions.is_empty() {
                continue;
            }
            insertions.sort_by_key(|&(pos, _)| pos);
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len() + insertions.len());
            let mut ins_it = insertions.into_iter().peekable();
            for (pos, id) in old_body.into_iter().enumerate() {
                while let Some(&(ins_pos, ins_id)) = ins_it.peek()
                    && ins_pos == pos
                {
                    new_body.push(ins_id);
                    ins_it.next();
                }
                if !removed[pos] {
                    new_body.push(id);
                }
            }
            for (_, ins_id) in ins_it {
                new_body.push(ins_id);
            }
            self.blocks[b].body = new_body;
        }
        if !repl_extract.is_empty() {
            for inst in &mut self.insts {
                if let Op::Extract(V::Inst(src), k) = inst.op
                    && let Some(&(new_v, new_k)) = repl_extract.get(&(src, k))
                {
                    inst.op = Op::Extract(new_v, new_k);
                }
            }
        }
        any_changed
    }

    fn raw_load_terms_offset(&self, v: V) -> Option<(Vec<V>, u32, u32, bool)> {
        // Peel the top-level 2 GiB Blackwell raw-buffer OOB clamp (`0x7fff_ffc0`,
        // 64 KiB past `CONSTANTS_REACH = 0x7fff_0000`) when the inner address is
        // split solely via provably non-wrapping additions/ORs.
        let (addr, clamped_2gb) = if let Some(op) = self.op_of(v)
            && let Some((inner, 0x7fff_ffc0)) = self.umin_limit(op)
        {
            (inner, true)
        } else {
            (v, false)
        };
        let mut terms = Vec::new();
        let mut offset = 0u32;
        let mut base_const = 0u32;
        self.split_byte_address(addr, 6, &mut terms, &mut offset);
        // When `FOLD` folds `((base_aligned + k_hi) + k_lo)` into `Add(base_aligned, k)`
        // where `base_aligned` has alignment `A in {8, 16}`, `base_aligned + (k & !(A-1))`
        // preserves alignment `A` even modulo 2^32, so adding `k_lo = k & (A-1) < A`
        // mathematically cannot wrap u32. Split into `(base_aligned, base_const=k_hi)` + `k_lo`.
        if terms.len() == 1
            && offset == 0
            && let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(terms[0])
        {
            for (dyn_base, k_val) in [(a, b), (b, a)] {
                if let Some((32, k)) = self.int_k(k_val) {
                    let align = self.known_align(dyn_base, 12);
                    if align >= 8 {
                        let k32 = k as u32;
                        let k_lo = k32 & (align - 1);
                        let k_hi = k32 & !(align - 1);
                        terms.clear();
                        terms.push(dyn_base);
                        base_const = k_hi;
                        offset = k_lo;
                        break;
                    }
                }
            }
        }
        terms.sort_unstable();
        Some((terms, base_const, offset, clamped_2gb))
    }

    /// Rewrites single-use `select i1 (c, a, and(a, b))` into `and(a, or(c, b))`
    /// and `select i1 (c, or(a, b), a)` into `or(a, and(c, b))` in place (2 -> 2
    /// ops, zero new allocations) when the inner `and`/`or` is in the same block
    /// and `c` dominates it, unlocking `FACTS` `learn(And/Or)` and CSE.
    fn factor_select_i1(&mut self) -> bool {
        let n_insts = self.insts.len();
        if self.blocks.is_empty() || n_insts == 0 {
            return false;
        }
        let reached = self.reached();
        let mut use_count = vec![0u32; n_insts];
        for blk in &self.blocks {
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v {
                        use_count[src as usize] = use_count[src as usize].saturating_add(1);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                use_count[c as usize] = use_count[c as usize].saturating_add(1);
            }
        }
        let mut def_block = vec![usize::MAX; n_insts];
        let mut def_pos = vec![0usize; n_insts];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &p in &blk.phis {
                def_block[p as usize] = b;
                def_pos[p as usize] = 0;
            }
            for (k, &id) in blk.body.iter().enumerate() {
                def_block[id as usize] = b;
                def_pos[id as usize] = k + 1;
            }
        }

        let mut mutated = vec![false; n_insts];
        let mut changed = false;

        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            let body_len = self.blocks[b].body.len();
            for idx in 0..body_len {
                let id = self.blocks[b].body[idx];
                let ty = self.insts[id as usize].ty;
                if mutated[id as usize] || self.int_bits(ty) != Some(1) {
                    continue;
                }
                let Op::Select(c, t, f) = self.insts[id as usize].op else {
                    continue;
                };
                if self.undef_value(c)
                    || self.int_k(c).is_some()
                    || self.undef_value(t)
                    || self.undef_value(f)
                {
                    continue;
                }
                let c_doms_u = |u: u32| -> bool {
                    match c {
                        V::Inst(cid) => {
                            let cb = def_block[cid as usize];
                            if cb == usize::MAX {
                                false
                            } else if cb == b {
                                def_pos[cid as usize] < def_pos[u as usize]
                            } else {
                                true
                            }
                        }
                        _ => true,
                    }
                };

                // Pattern 1: `select(c, a, u)` where single-use `u = and(a, b)` ->
                // `u = or(c, b)`, `id = and(a, u)`.
                if let V::Inst(u) = f
                    && u != id
                    && use_count[u as usize] == 1
                    && !mutated[u as usize]
                    && def_block[u as usize] == b
                    && self.insts[u as usize].ty == ty
                    && c_doms_u(u)
                    && let Op::Bin(Bin::And, x, y) = self.insts[u as usize].op
                {
                    let other = if x == t {
                        Some(y)
                    } else if y == t {
                        Some(x)
                    } else {
                        None
                    };
                    if let Some(other) = other
                        && !self.undef_value(other)
                    {
                        self.insts[u as usize].op = Op::Bin(Bin::Or, c, other);
                        self.insts[id as usize].op = Op::Bin(Bin::And, t, V::Inst(u));
                        mutated[u as usize] = true;
                        mutated[id as usize] = true;
                        changed = true;
                        continue;
                    }
                }

                // Pattern 2: `select(c, u, a)` where single-use `u = or(a, b)` ->
                // `u = and(c, b)`, `id = or(a, u)`.
                if let V::Inst(u) = t
                    && u != id
                    && use_count[u as usize] == 1
                    && !mutated[u as usize]
                    && def_block[u as usize] == b
                    && self.insts[u as usize].ty == ty
                    && c_doms_u(u)
                    && let Op::Bin(Bin::Or, x, y) = self.insts[u as usize].op
                {
                    let other = if x == f {
                        Some(y)
                    } else if y == f {
                        Some(x)
                    } else {
                        None
                    };
                    if let Some(other) = other
                        && !self.undef_value(other)
                    {
                        self.insts[u as usize].op = Op::Bin(Bin::And, c, other);
                        self.insts[id as usize].op = Op::Bin(Bin::Or, f, V::Inst(u));
                        mutated[u as usize] = true;
                        mutated[id as usize] = true;
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// Retypes `i32` PHI nodes whose only incoming edges and non-PHI uses are
    /// `bitcast f32 <-> i32` (or non-sNaN constant float bit patterns / peer
    /// candidates) directly to `f32`, eliminating loop-edge bitcasts inside the
    /// optimization loop so subsequent iterations fold float arithmetic.
    fn retype_float_phis(&mut self) -> bool {
        let Some(i32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Int(32))
            .map(|i| Ty(i as u32))
        else {
            return false;
        };
        let Some(f32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Float)
            .map(|i| Ty(i as u32))
        else {
            return false;
        };

        let n_insts = self.insts.len();
        let mut is_cand = vec![false; n_insts];
        let mut init_cands: Vec<u32> = Vec::new();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if self.insts[p as usize].ty == i32t
                    && matches!(&self.insts[p as usize].op, Op::Phi(inc) if !inc.is_empty())
                {
                    is_cand[p as usize] = true;
                    init_cands.push(p);
                }
            }
        }
        if init_cands.is_empty() {
            return false;
        }

        let mut non_phi_users: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut phi_consumers: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut phi_inputs: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if let Op::Phi(inc) = &self.insts[p as usize].op {
                    for &(v, _) in inc {
                        if let V::Inst(src) = v
                            && is_cand[src as usize]
                        {
                            phi_consumers.entry(src).or_default().push(p);
                            if is_cand[p as usize] {
                                phi_inputs.entry(p).or_default().push(src);
                            }
                        }
                    }
                }
            }
            for &id in &blk.body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v
                        && is_cand[src as usize]
                    {
                        non_phi_users.entry(src).or_default().push(id);
                    }
                });
            }
        }

        let is_bitcast_f32_to_i32 = |m: &Self, v: V| -> Option<V> {
            let V::Inst(src) = v else { return None };
            match m.insts[src as usize].op {
                Op::Cast(Cast::Bitcast, f_val) if m.type_of(f_val) == f32t => Some(f_val),
                _ => None,
            }
        };
        let is_bitcast_i32_to_f32 = |m: &Self, uid: u32, pid: u32| -> bool {
            matches!(
                m.insts[uid as usize].op,
                Op::Cast(Cast::Bitcast, V::Inst(src)) if src == pid && m.insts[uid as usize].ty == f32t
            )
        };

        for &p in &init_cands {
            let ok = non_phi_users
                .get(&p)
                .is_none_or(|us| us.iter().all(|&u| is_bitcast_i32_to_f32(self, u, p)));
            if !ok {
                is_cand[p as usize] = false;
            }
        }
        // Reject any candidate referenced by metadata.
        for md in &self.mds {
            if let MdDef::Value(_, V::Inst(src)) = *md
                && (src as usize) < n_insts
            {
                is_cand[src as usize] = false;
            }
        }

        let prune = |m: &Self, is_cand: &mut [bool]| {
            let mut work = std::collections::VecDeque::new();
            let mut in_q = vec![false; n_insts];
            for &p in &init_cands {
                if is_cand[p as usize] {
                    work.push_back(p);
                    in_q[p as usize] = true;
                }
            }
            while let Some(p) = work.pop_front() {
                in_q[p as usize] = false;
                if !is_cand[p as usize] {
                    continue;
                }
                let consumers_ok = phi_consumers
                    .get(&p)
                    .is_none_or(|qs| qs.iter().all(|&q| is_cand[q as usize]));
                let inputs_ok = consumers_ok
                    && match &m.insts[p as usize].op {
                        Op::Phi(inc) => inc.iter().all(|&(v, _)| match v {
                            V::Inst(src) => {
                                is_cand[src as usize] || is_bitcast_f32_to_i32(m, v).is_some()
                            }
                            V::Const(c) => is_safe_float_bit_const(&m.consts[c as usize].1),
                            _ => false,
                        }),
                        _ => false,
                    };
                if !inputs_ok {
                    is_cand[p as usize] = false;
                    for &q in phi_consumers.get(&p).into_iter().flatten() {
                        if is_cand[q as usize] && !in_q[q as usize] {
                            in_q[q as usize] = true;
                            work.push_back(q);
                        }
                    }
                    for &src in phi_inputs.get(&p).into_iter().flatten() {
                        if is_cand[src as usize] && !in_q[src as usize] {
                            in_q[src as usize] = true;
                            work.push_back(src);
                        }
                    }
                }
            }
        };
        prune(self, &mut is_cand);

        let mut reaches_bitcast = vec![false; n_insts];
        let mut rq = std::collections::VecDeque::new();
        for &p in &init_cands {
            if is_cand[p as usize] && !non_phi_users.get(&p).is_none_or(Vec::is_empty) {
                reaches_bitcast[p as usize] = true;
                rq.push_back(p);
            }
        }
        while let Some(q) = rq.pop_front() {
            for &src in phi_inputs.get(&q).into_iter().flatten() {
                if is_cand[src as usize] && !reaches_bitcast[src as usize] {
                    reaches_bitcast[src as usize] = true;
                    rq.push_back(src);
                }
            }
        }
        for &p in &init_cands {
            is_cand[p as usize] &= reaches_bitcast[p as usize];
        }
        prune(self, &mut is_cand);

        let mut cand_list: Vec<u32> = init_cands
            .iter()
            .copied()
            .filter(|&p| is_cand[p as usize])
            .collect();
        if cand_list.is_empty() {
            return false;
        }
        cand_list.sort_unstable();

        let mut repl: Vec<Option<V>> = vec![None; n_insts];
        for &p in &cand_list {
            if let Some(users) = non_phi_users.get(&p) {
                for &u in users {
                    repl[u as usize] = Some(V::Inst(p));
                }
            }
        }
        let mut new_phis: Vec<(u32, Vec<(V, usize)>)> = Vec::with_capacity(cand_list.len());
        for &p in &cand_list {
            let Op::Phi(inc) = self.insts[p as usize].op.clone() else {
                continue;
            };
            let mut next_inc = Vec::with_capacity(inc.len());
            for (v, pred_blk) in inc {
                let mapped = match v {
                    V::Inst(src) if is_cand[src as usize] => V::Inst(src),
                    V::Inst(src) => match self.insts[src as usize].op {
                        Op::Cast(Cast::Bitcast, f_val) => resolve(&repl, f_val),
                        _ => unreachable!(),
                    },
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bits) => self.f32(bits as u32),
                        Const::Undef => self.undef(f32t),
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                next_inc.push((mapped, pred_blk));
            }
            new_phis.push((p, next_inc));
        }
        for (p, next_inc) in new_phis {
            self.insts[p as usize].ty = f32t;
            self.insts[p as usize].op = Op::Phi(next_inc);
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&id| repl[id as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// Collapses nested `select` chains and factors common outer `select`/`and`/`or`
    /// operations out of `select` arms so duplicated per-lane guard trees shrink
    /// exponentially and expose CSE opportunities in `merge()`.
    fn simplify_select_trees(&mut self) -> bool {
        let mut any_changed = false;
        let i1_ty = self.int(1);
        for _ in 0..4 {
            let reached = self.reached();
            let mut uses = vec![0u32; self.insts.len()];
            for (b, blk) in self.blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &id in blk.phis.iter().chain(&blk.body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            uses[u as usize] += 1;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                    uses[u as usize] += 1;
                }
            }
            let mut round_changed = false;
            let num_blocks = self.blocks.len();
            for b in 0..num_blocks {
                if !reached[b] || self.blocks[b].body.is_empty() {
                    continue;
                }
                let old_body = std::mem::take(&mut self.blocks[b].body);
                let mut new_body = Vec::with_capacity(old_body.len());
                for i in old_body {
                    let ty = self.insts[i as usize].ty;
                    if let Op::Select(c, t, f) = self.insts[i as usize].op {
                        // 1. `select(c1, select(c2, a, b), b)` -> `select(c1 & c2, a, b)`
                        if let V::Inst(ti) = t
                            && uses[ti as usize] == 1
                            && let Op::Select(c2, a, b_arm) = self.insts[ti as usize].op
                            && b_arm == f
                        {
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::And, c, c2),
                            });
                            uses.push(1);
                            uses[ti as usize] = 0;
                            self.insts[i as usize].op = Op::Select(V::Inst(m_id), a, f);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 2. `select(c1, a, select(c2, a, b))` -> `select(c1 | c2, a, b)`
                        if let V::Inst(fi) = f
                            && uses[fi as usize] == 1
                            && let Op::Select(c2, a, b_arm) = self.insts[fi as usize].op
                            && a == t
                        {
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::Or, c, c2),
                            });
                            uses.push(1);
                            uses[fi as usize] = 0;
                            self.insts[i as usize].op = Op::Select(V::Inst(m_id), t, b_arm);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 3. `select(c1, or(c2, x), x)` (i1) -> `or(c1 & c2, x)`
                        if ty == i1_ty
                            && let V::Inst(ti) = t
                            && uses[ti as usize] == 1
                            && let Op::Bin(Bin::Or, oa, ob) = self.insts[ti as usize].op
                            && (oa == f || ob == f)
                        {
                            let c2 = if oa == f { ob } else { oa };
                            let m_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i1_ty,
                                op: Op::Bin(Bin::And, c, c2),
                            });
                            uses.push(1);
                            uses[ti as usize] = 0;
                            self.insts[i as usize].op = Op::Bin(Bin::Or, V::Inst(m_id), f);
                            new_body.push(m_id);
                            new_body.push(i);
                            round_changed = true;
                            continue;
                        }
                        // 4. Factor identical outer select/and/or out of both arms when at least
                        //    one arm is single-use (net instruction count <= 0 and exposes CSE):
                        //    `select(c, op(k, a), op(k, b))` -> `op(k, select(c, a, b))`
                        if let (V::Inst(ti), V::Inst(fi)) = (t, f)
                            && ti != fi
                            && (uses[ti as usize] == 1 || uses[fi as usize] == 1)
                        {
                            let factored = match (
                                self.insts[ti as usize].op.clone(),
                                self.insts[fi as usize].op.clone(),
                            ) {
                                (Op::Select(d1, a1, b1), Op::Select(d2, a2, b2)) if d1 == d2 => {
                                    if a1 == a2 {
                                        Some((Op::Select(c, b1, b2), true, d1, a1))
                                    } else if b1 == b2 {
                                        Some((Op::Select(c, a1, a2), false, d1, b1))
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            if let Some((inner_op, shared_true, d1, k)) = factored {
                                let s_id = self.insts.len() as u32;
                                self.insts.push(Inst { ty, op: inner_op });
                                uses.push(1);
                                uses[ti as usize] = uses[ti as usize].saturating_sub(1);
                                uses[fi as usize] = uses[fi as usize].saturating_sub(1);
                                self.insts[i as usize].op = if shared_true {
                                    Op::Select(d1, k, V::Inst(s_id))
                                } else {
                                    Op::Select(d1, V::Inst(s_id), k)
                                };
                                new_body.push(s_id);
                                new_body.push(i);
                                round_changed = true;
                                continue;
                            }
                            if self.int_bits(ty).is_some()
                                && let (Op::Bin(bop1, a1, b1), Op::Bin(bop2, a2, b2)) = (
                                    self.insts[ti as usize].op.clone(),
                                    self.insts[fi as usize].op.clone(),
                                )
                                && bop1 == bop2
                                && matches!(bop1, Bin::And | Bin::Or)
                            {
                                let shared = if a1 == a2 {
                                    Some((a1, b1, b2))
                                } else if a1 == b2 {
                                    Some((a1, b1, a2))
                                } else if b1 == a2 {
                                    Some((b1, a1, b2))
                                } else if b1 == b2 {
                                    Some((b1, a1, a2))
                                } else {
                                    None
                                };
                                if let Some((k, o1, o2)) = shared {
                                    let s_id = self.insts.len() as u32;
                                    self.insts.push(Inst {
                                        ty,
                                        op: Op::Select(c, o1, o2),
                                    });
                                    uses.push(1);
                                    uses[ti as usize] = uses[ti as usize].saturating_sub(1);
                                    uses[fi as usize] = uses[fi as usize].saturating_sub(1);
                                    self.insts[i as usize].op = Op::Bin(bop1, k, V::Inst(s_id));
                                    new_body.push(s_id);
                                    new_body.push(i);
                                    round_changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                    new_body.push(i);
                }
                self.blocks[b].body = new_body;
            }
            if !round_changed {
                break;
            }
            any_changed = true;
        }
        any_changed
    }

    /// Contracts single-use, same-block `fmul` + `fadd` and finite-constant
    /// `fmul` + `fsub` into `dx.op.tertiary.f32(FMad)` ONLY for instructions
    /// outside [`Module::strict_fp_insts`], preserving 100% bit-exact
    /// `SV_Position` / `SV_Depth` invariance, `Sqrt`/`Rsqrt` backward cones,
    /// and non-constant `fsub` precision in compute skinning shaders.
    fn contract_non_strict_fmad(&mut self) {
        let strict_fp = self.strict_fp_insts();
        let reached = self.reached();
        let mut uses = vec![0u32; self.insts.len()];
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
            for &id in &blk.body {
                def_block[id as usize] = b;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                uses[u as usize] += 1;
            }
        }
        let mut fmad_decl_f32: Option<(u32, V)> = None;
        let mut fmad_decl_f16: Option<(u32, V)> = None;
        let f32t = self.float();
        let num_blocks = self.blocks.len();
        for b in 0..num_blocks {
            if !reached[b] {
                continue;
            }
            let body_len = self.blocks[b].body.len();
            for pos in 0..body_len {
                let i = self.blocks[b].body[pos];
                if strict_fp[i as usize] {
                    continue;
                }
                let is_half = match self.types[self.insts[i as usize].ty.0 as usize] {
                    TypeDef::Float => false,
                    TypeDef::Half => true,
                    _ => continue,
                };
                let f16_is_finite = |bits: u16| (bits & 0x7c00) != 0x7c00;
                let f16_is_nan = |bits: u16| (bits & 0x7c00) == 0x7c00 && (bits & 0x03ff) != 0;
                let bad_sub_const = |m: &Self, v: V| {
                    m.undef_value(v)
                        || if is_half {
                            m.f16_bits_value(v).is_some_and(|bits| !f16_is_finite(bits))
                        } else {
                            m.f32_value(v).is_some_and(|x| !x.is_finite())
                        }
                };
                let is_nan_const = |m: &Self, v: V| {
                    if is_half {
                        m.f16_bits_value(v).is_some_and(f16_is_nan)
                    } else {
                        m.f32_value(v).is_some_and(f32::is_nan)
                    }
                };
                let single_mul = |m: &Self, v: V| -> Option<(V, V)> {
                    let V::Inst(mi) = v else { return None };
                    if (mi as usize) >= uses.len()
                        || uses[mi as usize] != 1
                        || def_block[mi as usize] != b
                        || strict_fp[mi as usize]
                    {
                        return None;
                    }
                    match m.insts[mi as usize].op {
                        Op::Bin(Bin::Mul, x, y) => Some((x, y)),
                        _ => None,
                    }
                };
                let fmad_operands = match self.insts[i as usize].op {
                    Op::Bin(Bin::Add, a, b_op) => {
                        if let Some((x, y)) = single_mul(self, a)
                            && !is_nan_const(self, x)
                            && !is_nan_const(self, y)
                            && !is_nan_const(self, b_op)
                        {
                            Some((x, y, b_op))
                        } else if let Some((x, y)) = single_mul(self, b_op)
                            && !is_nan_const(self, x)
                            && !is_nan_const(self, y)
                            && !is_nan_const(self, a)
                        {
                            Some((x, y, a))
                        } else {
                            None
                        }
                    }
                    Op::Bin(Bin::Sub, a, b_op) => {
                        // Restrict `fsub` contraction to finite-constant operands only
                        // (beta.7 behavior): non-constant `fsub(a, fmul(x, y))` /
                        // `fsub(fmul(x, y), b)` in compute skinning shaders (where
                        // `strict_outputs` is empty) must keep exact IEEE rounding.
                        let neg_finite = |m: &mut Self, v: V| -> Option<V> {
                            if is_half {
                                m.f16_bits_value(v)
                                    .filter(|&bits| f16_is_finite(bits))
                                    .map(|bits| m.f16(bits ^ 0x8000))
                            } else {
                                m.f32_value(v)
                                    .filter(|x| x.is_finite())
                                    .map(|x| m.f32((-x).to_bits()))
                            }
                        };
                        if let Some((x, y)) = single_mul(self, a)
                            && !bad_sub_const(self, x)
                            && !bad_sub_const(self, y)
                            && let Some(neg_b) = neg_finite(self, b_op)
                        {
                            Some((x, y, neg_b))
                        } else if let Some((x, y)) = single_mul(self, b_op)
                            && !bad_sub_const(self, a)
                            && !bad_sub_const(self, x)
                            && !bad_sub_const(self, y)
                        {
                            if let Some(neg_x) = neg_finite(self, x) {
                                Some((neg_x, y, a))
                            } else {
                                neg_finite(self, y).map(|neg_y| (x, neg_y, a))
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some((x, y, z)) = fmad_operands {
                    let (fmad_fn, k46) = if is_half {
                        *fmad_decl_f16.get_or_insert_with(|| {
                            let i32t = self.int(32);
                            let f16t = self.half();
                            let sig = self.func_ty(f16t, vec![i32t, f16t, f16t, f16t]);
                            let V::Func(f) =
                                self.function("dx.op.tertiary.f16", sig, Some(Attr::ReadNone), false)
                            else {
                                unreachable!()
                            };
                            (f, self.i32(46))
                        })
                    } else {
                        *fmad_decl_f32.get_or_insert_with(|| {
                            let i32t = self.int(32);
                            let sig = self.func_ty(f32t, vec![i32t, f32t, f32t, f32t]);
                            let V::Func(f) =
                                self.function("dx.op.tertiary.f32", sig, Some(Attr::ReadNone), false)
                            else {
                                unreachable!()
                            };
                            (f, self.i32(46))
                        })
                    };
                    self.insts[i as usize].op = Op::Call(fmad_fn, vec![k46, x, y, z]);
                }
            }
        }
    }

    /// Trims unused trailing components from wide
    /// `dx.op.rawBufferLoad.{f32,i32}` calls (`mask` in `{3, 7, 15}`), reducing
    /// VGPR return-tuple pressure and L1 memory bandwidth.
    ///
    /// Unused leading components stay: a load is never moved forward to its
    /// first used component. `LuminanceMinMaxDownsampleInitCS`
    /// (`5e436c09d90ed218`) reads its luminance floor as the third float of a
    /// three-float load at +64 of its constants; read as one float at +72 the
    /// floor came back wrong on RTX 50 cards (drivers 610.x), and the
    /// auto-exposure ran away to white in 21:9 cutscenes, where the black
    /// bars leave the floor as the only lower bound (PR #142 by @nuntax).
    fn narrow_raw_loads(&mut self) {
        let reached = self.reached();
        // Bitmask of extracted lanes 0..=3; `0xFF` means a non-extract or status (lane 4) use.
        let mut used_lanes = vec![0u8; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(src) = v {
                        used_lanes[src as usize] = 0xFF;
                    }
                });
            }
            for &id in &blk.body {
                if let Op::Extract(V::Inst(src), lane) = self.insts[id as usize].op {
                    if lane <= 3 {
                        if used_lanes[src as usize] != 0xFF {
                            used_lanes[src as usize] |= 1u8 << lane;
                        }
                    } else {
                        used_lanes[src as usize] = 0xFF;
                    }
                    continue;
                }
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v {
                        used_lanes[src as usize] = 0xFF;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(src), _, _)) = blk.term {
                used_lanes[src as usize] = 0xFF;
            }
        }
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            for pos in 0..self.blocks[b].body.len() {
                let id = self.blocks[b].body[pos];
                let lanes = used_lanes[id as usize];
                if lanes == 0 || lanes == 0xFF {
                    continue;
                }
                let Some((_, _, orig_w)) = self.raw_read_args(V::Inst(id)) else {
                    continue;
                };
                let max_lane = 31 - u32::from(lanes).leading_zeros();
                let new_w = max_lane + 1;
                if new_w < orig_w {
                    let new_mask = self.i8(((1u32 << new_w) - 1) as u8);
                    // Strictly clamp narrowed 3-dword (`mask=7`, 12B `float3`) loads to
                    // `align=4` so a narrowed `mask=15, align=16` load never emits
                    // `mask=7, align=16` (RDNA 4 `buffer_load_dwordx3` quirk).
                    let align4 = (new_w == 3).then(|| self.i32(4));
                    if let Op::Call(_, ref mut mut_args) = self.insts[id as usize].op {
                        mut_args[4] = new_mask;
                        if let Some(a4) = align4 {
                            mut_args[5] = a4;
                        }
                    }
                }
            }
        }
    }

    fn dominates(idom: &[usize], a: usize, mut b: usize) -> bool {
        loop {
            if b == a {
                return true;
            }
            let p = idom[b];
            if p == b || p == usize::MAX {
                return false;
            }
            b = p;
        }
    }

    /// True if `idx` can execute in the loop preheader without altering faults or
    /// wave/quad semantics (`in_header`: block unconditionally executes whenever
    /// the loop header runs; `loop_buf_write_free`: entire loop body has zero
    /// global buffer writes and zero barriers, enabling read-only SRV
    /// `rawBufferLoad` hoisting under `LARP_LICM_SRV_LOADS`).
    fn is_hoistable_pure(
        &self,
        effects: &[Effect],
        call_kinds: &[HoistCallKind],
        wave_uni: Option<&[bool]>,
        idx: u32,
        in_header: bool,
        loop_buf_write_free: bool,
    ) -> bool {
        let class = self.class(effects, idx);
        if class == Effect::Lanes {
            return wave_uni.is_some_and(|uni| self.is_uniform_wave_rlf_i32(idx, uni));
        }
        if class == Effect::Reads {
            return loop_buf_write_free
                && in_header
                && self.raw_srv_load(idx).is_some_and(|(_, args, _)| {
                    args.first().and_then(|&v| self.int_k(v)) == Some((32, 139))
                });
        }
        if class != Effect::Pure {
            return false;
        }
        let inst = &self.insts[idx as usize];
        match &inst.op {
            // Never hoist memory loads, stores, atomics, or phis.
            Op::Load(..) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) | Op::Phi(_) => {
                false
            }
            // Integer division/remainder can trap on zero divisor (or INT_MIN / -1);
            // hoist only when the divisor is a provably safe constant.
            Op::Bin(op, _, rhs)
                if matches!(op, Bin::UDiv | Bin::SDiv | Bin::URem)
                    && self.int_bits(inst.ty).is_some() =>
            {
                self.int_k(*rhs)
                    .is_some_and(|(bits, k)| k != 0 && (*op != Bin::SDiv || k != mask(bits)))
            }
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => true,
            Op::Call(f, args) => {
                if self.is_host_table_read(idx) {
                    return in_header;
                }
                match call_kinds[*f as usize] {
                    HoistCallKind::Never | HoistCallKind::UniformWaveFirstLane => false,
                    HoistCallKind::PureAlu => true,
                    // Explicitly exclude `dx.op.unary.f32` quad derivatives (opcodes 83..=86).
                    HoistCallKind::UnaryCheck => args
                        .first()
                        .and_then(|&v| self.int_k(v))
                        .is_some_and(|(_, code)| matches!(code, 6..=29)),
                    HoistCallKind::HeapHandle => {
                        // Never hoist non-uniform or dynamically-flagged heap handles.
                        let provably_uniform =
                            args.get(3).and_then(|&v| self.int_k(v)) == Some((1, 0));
                        provably_uniform
                            && (in_header || args.get(1).is_some_and(|&v| self.int_k(v).is_some()))
                    }
                    HoistCallKind::HeaderOnlyFree | HoistCallKind::HeaderOnly => in_header,
                }
            }
        }
    }

    fn is_free_for_vgpr_budget(&self, call_kinds: &[HoistCallKind], idx: u32) -> bool {
        match &self.insts[idx as usize].op {
            Op::Cast(Cast::Bitcast, _) => true,
            Op::Call(f, _) => matches!(
                call_kinds[*f as usize],
                HoistCallKind::HeapHandle
                    | HoistCallKind::HeaderOnlyFree
                    | HoistCallKind::UniformWaveFirstLane
            ),
            _ => false,
        }
    }

    /// [`REUSE`]: conservatively hoists pure, non-trapping, loop-invariant
    /// instructions (handles, annotations, cbuffer/immutable-table loads,
    /// invariant address/ALU chains) out of reducible natural loops into their
    /// single unconditional preheader, with a live-in VGPR-pressure cap
    /// ([`MAX_LOOP_LIVE_INS`]).
    ///
    /// Safety guarantees:
    /// - Only `Effect::Pure`, non-trapping ops (never memory loads/stores outside
    ///   immutable host tables, `Effect::Lanes` wave/quad ops, quad derivatives
    ///   `dx.op.unary.f32` opcodes `83..=86`, barriers, unknown-divisor integer
    ///   divisions, or non-uniform heap handles).
    /// - Only blocks dominating every back-edge latch of the loop (never
    ///   hoists speculatively out of divergent branches inside the loop body).
    /// - Requires a reducible natural loop with a single dedicated `Term::Br`
    ///   preheader dominating the header.
    /// - Enforces [`MAX_LOOP_LIVE_INS`] on distinct non-free SSA values live-in
    ///   to the loop (while always permitting net-delta `<= 0` chains and
    ///   zero-VGPR bitcasts/uniform handles), keeping the pass 100% idempotent.
    fn hoist_loop_invariant(&mut self) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let effects = self.effects();
        let is_valid_preheader = |blocks: &[super::Block], p: usize, h: usize| -> Option<bool> {
            match blocks[p].term {
                Some(Term::Br(t)) if t == h => Some(false),
                Some(Term::CondBr(_, t, f)) if (t == h) != (f == h) => Some(true),
                _ => None,
            }
        };

        let call_kinds: Vec<HoistCallKind> = self
            .funcs
            .iter()
            .enumerate()
            .map(|(fi, f)| {
                if effects[fi] == Effect::Lanes && f.name == "dx.op.waveReadLaneFirst.i32" {
                    return HoistCallKind::UniformWaveFirstLane;
                }
                if effects[fi] != Effect::Pure {
                    return HoistCallKind::Never;
                }
                let Some(name) = f.name.strip_prefix("dx.op.") else {
                    return HoistCallKind::Never;
                };
                let family = name.split('.').next().unwrap_or("");
                match family {
                    "unary" => HoistCallKind::UnaryCheck,
                    "createHandleFromHeap" => HoistCallKind::HeapHandle,
                    "createHandleFromBinding" | "createHandle" | "annotateHandle" => {
                        HoistCallKind::HeaderOnlyFree
                    }
                    "cbufferLoadLegacy" | "getDimensions" => HoistCallKind::HeaderOnly,
                    "binary"
                    | "tertiary"
                    | "quaternary"
                    | "unaryBits"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16"
                    | "dot2"
                    | "dot3"
                    | "dot4"
                    | "threadId"
                    | "groupId"
                    | "threadIdInGroup"
                    | "flattenedThreadIdInGroup"
                    | "loadInput" => HoistCallKind::PureAlu,
                    _ => HoistCallKind::Never,
                }
            })
            .collect();

        let n_insts = self.insts.len();
        let mut wave_uni: Option<Vec<bool>> = None;
        let mut wave_uni_checked = false;
        let licm_srv_loads = crate::emit::licm_srv_loads_enabled();
        let split_effects = crate::emit::opt_split_effects_enabled();
        let mut any_changed = false;
        let mut op_counts: Vec<(u32, u32)> = Vec::new();
        let mut cfg_rebuilds = 0usize;

        'rebuild: loop {
            let n = self.blocks.len();
            let tree = self.dominator_tree();
            let mut rpo_num = vec![usize::MAX; n];
            for (pos, &b) in tree.order.iter().enumerate() {
                rpo_num[b] = pos;
            }
            let mut headers: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
            for &h in &tree.order {
                let h_pos = rpo_num[h];
                for &p in &tree.preds[h] {
                    if rpo_num[p] >= h_pos && Self::dominates(&tree.idom, h, p) {
                        headers.entry(h).or_default().push(p);
                    }
                }
            }
            if headers.is_empty() {
                return any_changed;
            }

            if !wave_uni_checked {
                wave_uni_checked = true;
                wave_uni = self
                    .funcs
                    .iter()
                    .position(|f| f.name == "dx.op.waveReadLaneFirst.i32")
                    .and_then(|rlf_fn| {
                        // Only compute `wave_uniform_set()` when at least one preheadered
                        // or guarded natural loop body contains a `waveReadLaneFirst.i32` call.
                        let mut in_any_loop = vec![false; n];
                        let mut seen_gen = vec![0u32; n];
                        let mut lgen = 0u32;
                        let mut work = Vec::new();
                        for (&h, tails) in &headers {
                            let preheader = tree.idom[h];
                            if preheader == h
                                || preheader >= n
                                || is_valid_preheader(&self.blocks, preheader, h).is_none()
                            {
                                continue;
                            }
                            lgen += 1;
                            seen_gen[h] = lgen;
                            in_any_loop[h] = true;
                            for &t in tails {
                                if seen_gen[t] != lgen {
                                    seen_gen[t] = lgen;
                                    in_any_loop[t] = true;
                                    work.push(t);
                                }
                            }
                            while let Some(b) = work.pop() {
                                for &p in &tree.preds[b] {
                                    if p < n
                                        && Self::dominates(&tree.idom, h, p)
                                        && seen_gen[p] != lgen
                                    {
                                        seen_gen[p] = lgen;
                                        in_any_loop[p] = true;
                                        work.push(p);
                                    }
                                }
                            }
                        }
                        let has_rlf = tree.order.iter().any(|&b| {
                            in_any_loop[b]
                                && self.blocks[b].body.iter().any(|&id| {
                                    matches!(
                                        self.insts[id as usize].op,
                                        Op::Call(f, _) if f as usize == rlf_fn
                                    )
                                })
                        });
                        has_rlf.then(|| self.wave_uniform_set())
                    });
            }

            let mut def_block = vec![usize::MAX; n_insts];
            let mut total_uses = vec![0u32; n_insts];
            for &b in &tree.order {
                let blk = &self.blocks[b];
                for &p in &blk.phis {
                    def_block[p as usize] = b;
                }
                for &id in &blk.body {
                    def_block[id as usize] = b;
                }
                for &id in blk.phis.iter().chain(&blk.body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(d) = v {
                            total_uses[d as usize] = total_uses[d as usize].saturating_add(1);
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                    total_uses[c as usize] = total_uses[c as usize].saturating_add(1);
                }
            }
            for md in &self.mds {
                if let MdDef::Value(_, V::Inst(d)) = *md {
                    total_uses[d as usize] = total_uses[d as usize].saturating_add(1);
                }
            }

            for _ in 0..8 {
                let mut round_changed = false;
                // Innermost headers come latest in reverse postorder so outer loops
                // inherit invariants hoisted out of inner loops.
                for &h in tree.order.iter().rev() {
                    let Some(tails) = headers.get(&h) else {
                        continue;
                    };
                    let preheader = tree.idom[h];
                    let Some(guarded) = (preheader != h && preheader < n)
                        .then(|| is_valid_preheader(&self.blocks, preheader, h))
                        .flatten()
                    else {
                        continue;
                    };
                    let mut in_loop = vec![false; n];
                    in_loop[h] = true;
                    let mut work = Vec::new();
                    for &t in tails {
                        if !in_loop[t] {
                            in_loop[t] = true;
                            work.push(t);
                        }
                    }
                    let mut reducible = true;
                    while let Some(b) = work.pop() {
                        for &p in &tree.preds[b] {
                            if p >= n || !Self::dominates(&tree.idom, h, p) {
                                reducible = false;
                                break;
                            }
                            if !in_loop[p] {
                                in_loop[p] = true;
                                work.push(p);
                            }
                        }
                        if !reducible {
                            break;
                        }
                    }
                    if !reducible
                        || in_loop[preheader]
                        || !tree.preds[h].iter().all(|&p| in_loop[p] || p == preheader)
                    {
                        continue;
                    }
                    let loop_blocks: Vec<usize> = tree
                        .order
                        .iter()
                        .copied()
                        .filter(|&b| in_loop[b])
                        .collect();
                    let loop_buf_write_free = licm_srv_loads
                        && loop_blocks.iter().all(|&b| {
                            self.blocks[b].body.iter().all(|&id| {
                                let c = self.class(&effects, id);
                                c != Effect::Barrier && !c.writes_buf(split_effects)
                            })
                        });

                    // Measure live-in SSA values crossing from outside the loop into
                    // `in_loop` and internal use counts so the hoist budget tracks
                    // real register pressure across the loop.
                    let mut ext_use_count: FxHashMap<u32, u32> = FxHashMap::default();
                    let mut in_loop_uses: FxHashMap<u32, u32> = FxHashMap::default();
                    for &b in &loop_blocks {
                        let blk = &self.blocks[b];
                        let mut count_v = |v: V| {
                            if let V::Inst(d) = v {
                                let db = def_block[d as usize];
                                if db < n {
                                    if in_loop[db] {
                                        *in_loop_uses.entry(d).or_default() += 1;
                                    } else {
                                        *ext_use_count.entry(d).or_default() += 1;
                                    }
                                }
                            }
                        };
                        for &id in blk.phis.iter().chain(&blk.body) {
                            for_each_operand(&self.insts[id as usize].op, &mut count_v);
                        }
                        if let Some(Term::CondBr(c, ..)) = blk.term {
                            count_v(c);
                        }
                    }
                    // Mesa/ACO separate register-file budgets: wave-uniform values live in
                    // SGPRs (106/wave on RDNA 2/3/4, cap 48) and never compete with the
                    // VGPR occupancy budget (24 on Wave64, 32 on RDNA 4 Wave32).
                    const MAX_LOOP_SGPR_LIVE_INS: usize = 48;
                    let max_vgpr_live_ins = if self.wave_size == Some(32)
                        && crate::emit::lower::host_is_amd_rdna4()
                    {
                        32
                    } else {
                        MAX_LOOP_LIVE_INS
                    };
                    let is_sgpr_val = |d: u32| -> bool {
                        wave_uni
                            .as_deref()
                            .is_some_and(|u| (d as usize) < u.len() && u[d as usize])
                    };
                    let mut vgpr_live_ins = ext_use_count
                        .keys()
                        .filter(|&&d| !self.is_free_for_vgpr_budget(&call_kinds, d) && !is_sgpr_val(d))
                        .count();
                    let mut sgpr_live_ins = ext_use_count
                        .keys()
                        .filter(|&&d| !self.is_free_for_vgpr_budget(&call_kinds, d) && is_sgpr_val(d))
                        .count();

                    let mut hoisted = Vec::new();
                    for &b in &loop_blocks {
                        let in_header = b == h;
                        // Never speculatively hoist out of divergent branches inside the loop.
                        let always_in_iter = in_header
                            || tails.iter().all(|&t| Self::dominates(&tree.idom, b, t));
                        if !always_in_iter || self.blocks[b].body.is_empty() {
                            continue;
                        }
                        let body = std::mem::take(&mut self.blocks[b].body);
                        let mut keep = Vec::with_capacity(body.len());
                        for id in body {
                            if total_uses[id as usize] == 0
                                || !self.is_hoistable_pure(
                                    &effects,
                                    &call_kinds,
                                    wave_uni.as_deref(),
                                    id,
                                    in_header,
                                    loop_buf_write_free,
                                )
                            {
                                keep.push(id);
                                continue;
                            }
                            let mut outside = true;
                            op_counts.clear();
                            for_each_operand(&self.insts[id as usize].op, |v| {
                                if let V::Inst(d) = v {
                                    let db = def_block[d as usize];
                                    if db >= n || in_loop[db] {
                                        outside = false;
                                    } else if let Some(entry) =
                                        op_counts.iter_mut().find(|(k, _)| *k == d)
                                    {
                                        entry.1 += 1;
                                    } else {
                                        op_counts.push((d, 1));
                                    }
                                }
                            });
                            if !outside {
                                keep.push(id);
                                continue;
                            }
                            let free_id = self.is_free_for_vgpr_budget(&call_kinds, id);
                            let id_sgpr = is_sgpr_val(id);
                            let rem_in_loop = in_loop_uses.get(&id).copied().unwrap_or(0);
                            let added_vgpr = usize::from(!free_id && !id_sgpr && rem_in_loop > 0);
                            let added_sgpr = usize::from(!free_id && id_sgpr && rem_in_loop > 0);
                            let freed_vgpr = op_counts
                                .iter()
                                .filter(|&&(d, occ)| {
                                    !self.is_free_for_vgpr_budget(&call_kinds, d)
                                        && !is_sgpr_val(d)
                                        && ext_use_count.get(&d).copied().unwrap_or(0) == occ
                                })
                                .count();
                            let freed_sgpr = op_counts
                                .iter()
                                .filter(|&&(d, occ)| {
                                    !self.is_free_for_vgpr_budget(&call_kinds, d)
                                        && is_sgpr_val(d)
                                        && ext_use_count.get(&d).copied().unwrap_or(0) == occ
                                })
                                .count();
                            if (added_vgpr > freed_vgpr && vgpr_live_ins + added_vgpr - freed_vgpr > max_vgpr_live_ins)
                                || (added_sgpr > freed_sgpr && sgpr_live_ins + added_sgpr - freed_sgpr > MAX_LOOP_SGPR_LIVE_INS)
                            {
                                keep.push(id);
                                continue;
                            }
                            for &(d, occ) in &op_counts {
                                if let Some(cnt) = ext_use_count.get_mut(&d) {
                                    *cnt = cnt.saturating_sub(occ);
                                    if *cnt == 0 {
                                        ext_use_count.remove(&d);
                                        if !self.is_free_for_vgpr_budget(&call_kinds, d) {
                                            if is_sgpr_val(d) {
                                                sgpr_live_ins = sgpr_live_ins.saturating_sub(1);
                                            } else {
                                                vgpr_live_ins = vgpr_live_ins.saturating_sub(1);
                                            }
                                        }
                                    }
                                }
                            }
                            in_loop_uses.remove(&id);
                            if rem_in_loop > 0 {
                                ext_use_count.insert(id, rem_in_loop);
                                if !free_id {
                                    if id_sgpr {
                                        sgpr_live_ins += 1;
                                    } else {
                                        vgpr_live_ins += 1;
                                    }
                                }
                            }
                            def_block[id as usize] = preheader;
                            hoisted.push(id);
                            round_changed = true;
                            any_changed = true;
                        }
                        self.blocks[b].body = keep;
                    }
                    if !hoisted.is_empty() {
                        if !guarded {
                            self.blocks[preheader].body.extend(hoisted);
                        } else {
                            // Lazily split the `preheader -> h` guard edge only when
                            // at least one invariant actually hoists out of the loop.
                            let ph = self.new_block();
                            self.blocks[ph].body = hoisted;
                            self.blocks[ph].term = Some(Term::Br(h));
                            if self.whole_quad.contains(&h) {
                                self.whole_quad.insert(ph);
                            }
                            if let Some(Term::CondBr(c, t, f)) = self.blocks[preheader].term {
                                let (nt, nf) = if t == h { (ph, f) } else { (t, ph) };
                                self.blocks[preheader].term = Some(Term::CondBr(c, nt, nf));
                            }
                            for &p in &self.blocks[h].phis {
                                if let Op::Phi(args) = &mut self.insts[p as usize].op {
                                    for (_, blk) in args.iter_mut() {
                                        if *blk == preheader {
                                            *blk = ph;
                                        }
                                    }
                                }
                            }
                            cfg_rebuilds += 1;
                            if cfg_rebuilds < 64 {
                                continue 'rebuild;
                            }
                            return any_changed;
                        }
                    }
                }
                if !round_changed {
                    break;
                }
            }
            break;
        }
        any_changed
    }

    fn narrow_guarded_selects(&mut self) -> bool {
        let reached = self.reached();
        let mut uses = vec![0u32; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                uses[u as usize] += 1;
            }
        }
        let is_safe_passthrough = |id: u32, insts: &[Inst], funcs: &[Func]| -> bool {
            let eff = match &insts[id as usize].op {
                Op::Call(f, _) => effect(&funcs[*f as usize]),
                _ => Effect::Pure,
            };
            if eff != Effect::Pure {
                return false;
            }
            matches!(
                insts[id as usize].op,
                Op::Bin(b, ..) if !matches!(b, Bin::SDiv | Bin::UDiv | Bin::URem)
            ) || matches!(
                insts[id as usize].op,
                Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..)
            )
        };
        let mut dead_q = Vec::new();
        let drop_dead_uses = |dead_q: &mut Vec<u32>,
                              uses: &mut [u32],
                              insts: &[Inst],
                              funcs: &[Func]| {
            while let Some(d) = dead_q.pop() {
                let is_pure = match &insts[d as usize].op {
                    Op::Call(f, _) => effect(&funcs[*f as usize]) == Effect::Pure,
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
                    _ => true,
                };
                if !is_pure {
                    continue;
                }
                for_each_operand(&insts[d as usize].op, |v| {
                    if let V::Inst(op) = v
                        && uses[op as usize] > 0
                    {
                        uses[op as usize] -= 1;
                        if uses[op as usize] == 0 {
                            dead_q.push(op);
                        }
                    }
                });
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in blk.phis.iter().chain(&blk.body) {
                if uses[id as usize] == 0 {
                    dead_q.push(id);
                }
            }
        }
        drop_dead_uses(&mut dead_q, &mut uses, &self.insts, &self.funcs);

        let mut changed = false;
        let block_count = self.blocks.len();
        for b in (0..block_count).rev() {
            if !reached[b] {
                continue;
            }
            for idx in (0..self.blocks[b].body.len()).rev() {
                let s_id = self.blocks[b].body[idx];
                if uses[s_id as usize] == 0 {
                    continue;
                }
                let Op::Select(cond, t, f) = self.insts[s_id as usize].op else {
                    continue;
                };
                let mut stack = vec![(t, true), (f, false)];
                let mut seen = HashSet::new();
                while let Some((val, want)) = stack.pop() {
                    let V::Inst(u) = val else {
                        continue;
                    };
                    if uses[u as usize] != 1
                        || !seen.insert(u)
                        || !is_safe_passthrough(u, &self.insts, &self.funcs)
                    {
                        continue;
                    }
                    let mut op = self.insts[u as usize].op.clone();
                    let mut local_changed = false;
                    let mut next = Vec::new();
                    map_operands(&mut op, |v| {
                        if let V::Inst(s2) = v
                            && let Op::Select(c2, t2, f2) = self.insts[s2 as usize].op
                            && c2 == cond
                        {
                            let chosen = if want { t2 } else { f2 };
                            if chosen != v {
                                if uses[s2 as usize] > 0 {
                                    uses[s2 as usize] -= 1;
                                    if uses[s2 as usize] == 0 {
                                        dead_q.push(s2);
                                    }
                                }
                                if let V::Inst(cn) = chosen {
                                    uses[cn as usize] += 1;
                                }
                                drop_dead_uses(&mut dead_q, &mut uses, &self.insts, &self.funcs);
                                local_changed = true;
                                next.push(chosen);
                                return chosen;
                            }
                        }
                        next.push(v);
                        v
                    });
                    if local_changed {
                        self.insts[u as usize].op = op;
                        changed = true;
                    }
                    for nv in next {
                        stack.push((nv, want));
                    }
                }
            }
        }
        changed
    }

    pub(super) fn emit_dx_op(
        &mut self,
        block: usize,
        suffix: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        let i32t = self.int(32);
        let mut params = Vec::with_capacity(args.len() + 1);
        params.push(i32t);
        for &a in args {
            params.push(self.type_of(a));
        }
        let fty = self.func_ty(ret, params);
        self.ptr(fty);
        let fn_v = self.function(&format!("dx.op.{suffix}"), fty, Some(attr), false);
        let mut call_args = Vec::with_capacity(args.len() + 1);
        call_args.push(self.i32(opcode));
        call_args.extend_from_slice(args);
        self.call(block, fn_v, call_args)
    }

    /// Computes which SSA values are guaranteed wave-uniform across all active lanes.
    fn wave_uniform_set(&self) -> Vec<bool> {
        #[derive(Clone, Copy)]
        enum FnUniKind {
            Never,
            Always,
            CbufferLoadLegacy,
            CreateHandleFromHeap,
            AnnotateHandle,
            WaveReadLaneAt,
            RawBufferLoad,
            BufferLoad,
            Unary,
            AllArgsFrom1,
        }

        let n_insts = self.insts.len();
        let mut uni = vec![false; n_insts];
        if n_insts == 0 {
            return uni;
        }
        let n_blocks = self.blocks.len();
        let tree = (!self.blocks.is_empty()).then(|| self.dominator_tree());
        let mut def_block = vec![usize::MAX; n_insts];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &id in blk.phis.iter().chain(&blk.body) {
                def_block[id as usize] = b;
            }
        }

        let fn_uni_kind: Vec<FnUniKind> = self
            .funcs
            .iter()
            .map(|func| {
                let name = func.name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                if short.starts_with("groupId.")
                    || short.starts_with("waveReadLaneFirst.")
                    || short.starts_with("waveActiveAllEqual.")
                    || short.starts_with("waveActiveOp.")
                    || short.starts_with("waveActiveBit.")
                    || short == "waveAnyTrue"
                    || short == "waveAllTrue"
                    || short == "waveActiveBallot"
                    || short == "createHandleFromBinding"
                {
                    FnUniKind::Always
                } else if short.starts_with("cbufferLoadLegacy.") {
                    FnUniKind::CbufferLoadLegacy
                } else if short == "createHandleFromHeap" {
                    FnUniKind::CreateHandleFromHeap
                } else if short == "annotateHandle" {
                    FnUniKind::AnnotateHandle
                } else if short.starts_with("waveReadLaneAt.") {
                    FnUniKind::WaveReadLaneAt
                } else if short.starts_with("rawBufferLoad.") {
                    FnUniKind::RawBufferLoad
                } else if short.starts_with("bufferLoad.") {
                    FnUniKind::BufferLoad
                } else if short.starts_with("unary.") {
                    FnUniKind::Unary
                } else if short.starts_with("unaryBits.")
                    || short.starts_with("binary.")
                    || short.starts_with("tertiary.")
                    || short.starts_with("quaternary.")
                    || short.starts_with("isSpecialFloat.")
                    || short.starts_with("dot")
                    || short == "legacyF16ToF32"
                    || short == "legacyF32ToF16"
                    || short == "getDimensions"
                {
                    FnUniKind::AllArgsFrom1
                } else {
                    FnUniKind::Never
                }
            })
            .collect();

        // Natural loops: any value defined inside a loop with a divergent exit
        // or divergent backedge that escapes to a block outside that loop is
        // temporally divergent across lanes (even `waveReadLaneFirst`) and must
        // be removed from `uni` inside the monotone fixed point.
        struct LoopEscape {
            escaping_defs: Vec<u32>,
        }
        let mut loops: Vec<LoopEscape> = Vec::new();
        let mut cond_loops: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
        if let Some(ref tree) = tree {
            let mut backedges: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
            for &b in &tree.order {
                for &s in successors(self.blocks[b].term).iter() {
                    if s < n_blocks
                        && tree.idom[s] != usize::MAX
                        && Self::dominates(&tree.idom, s, b)
                    {
                        backedges.entry(s).or_default().push(b);
                    }
                }
            }
            if !backedges.is_empty() {
                // Single O(I) pass recording every cross-block use indexed by def_block.
                let mut cross_uses: Vec<Vec<(u32, usize)>> = vec![Vec::new(); n_blocks];
                for (u, blk) in self.blocks.iter().enumerate() {
                    let mut note = |v: V| {
                        if let V::Inst(id) = v {
                            let db = def_block[id as usize];
                            if db < n_blocks && db != u {
                                cross_uses[db].push((id, u));
                            }
                        }
                    };
                    for &id in blk.phis.iter().chain(&blk.body) {
                        for_each_operand(&self.insts[id as usize].op, &mut note);
                    }
                    if let Some(Term::CondBr(c, _, _)) = blk.term {
                        note(c);
                    }
                }
                let mut body_gen = vec![0u32; n_blocks];
                let mut in_conds_gen = vec![0u32; n_blocks];
                let mut reaches_gen = vec![0u32; n_blocks];
                let mut avoids_gen = vec![0u32; n_blocks];
                let mut seen_esc_gen = vec![0u32; n_insts];
                let mut loop_gen = 0u32;
                let mut ra_gen = 0u32;
                let mut body_blocks = Vec::new();
                let mut stack = Vec::new();
                let mut exit_or_latch = Vec::new();
                let mut branch_conds: Vec<u32> = Vec::new();

                for (header, tails) in backedges {
                    loop_gen += 1;
                    body_blocks.clear();
                    stack.clear();
                    body_gen[header] = loop_gen;
                    body_blocks.push(header);
                    for tail in tails {
                        if body_gen[tail] != loop_gen {
                            body_gen[tail] = loop_gen;
                            body_blocks.push(tail);
                            stack.push(tail);
                        }
                    }
                    while let Some(x) = stack.pop() {
                        for &p in &tree.preds[x] {
                            if body_gen[p] != loop_gen {
                                body_gen[p] = loop_gen;
                                body_blocks.push(p);
                                stack.push(p);
                            }
                        }
                    }
                    exit_or_latch.clear();
                    for &u in &body_blocks {
                        if successors(self.blocks[u].term)
                            .iter()
                            .any(|&s| s >= n_blocks || body_gen[s] != loop_gen || s == header)
                        {
                            exit_or_latch.push(u);
                        }
                    }
                    branch_conds.clear();
                    for &u in &exit_or_latch {
                        in_conds_gen[u] = loop_gen;
                        if let Some(Term::CondBr(V::Inst(ci), _, _)) = self.blocks[u].term {
                            branch_conds.push(ci);
                        }
                    }
                    // Any branch inside the loop whose two arms can respectively reach
                    // and avoid an exit/latch block `u` controls whether a lane hits `u`
                    // on this iteration (e.g. multi-exit loops with uniform exit guards).
                    // When `exit_or_latch.len() <= 1`, `avoids_u` is provably empty.
                    if exit_or_latch.len() > 16 {
                        for &x in &body_blocks {
                            if in_conds_gen[x] != loop_gen
                                && let Some(Term::CondBr(V::Inst(ci), _, _)) = self.blocks[x].term
                            {
                                in_conds_gen[x] = loop_gen;
                                branch_conds.push(ci);
                            }
                        }
                    } else if exit_or_latch.len() > 1 {
                        for &u in &exit_or_latch {
                            ra_gen += 1;
                            reaches_gen[u] = ra_gen;
                            stack.clear();
                            stack.push(u);
                            while let Some(x) = stack.pop() {
                                if x == header {
                                    continue;
                                }
                                for &p in &tree.preds[x] {
                                    if p < n_blocks
                                        && body_gen[p] == loop_gen
                                        && reaches_gen[p] != ra_gen
                                    {
                                        reaches_gen[p] = ra_gen;
                                        stack.push(p);
                                    }
                                }
                            }
                            stack.clear();
                            for &w in &exit_or_latch {
                                if w != u && avoids_gen[w] != ra_gen {
                                    avoids_gen[w] = ra_gen;
                                    stack.push(w);
                                }
                            }
                            while let Some(x) = stack.pop() {
                                if x == header {
                                    continue;
                                }
                                for &p in &tree.preds[x] {
                                    if p < n_blocks
                                        && body_gen[p] == loop_gen
                                        && p != u
                                        && avoids_gen[p] != ra_gen
                                    {
                                        avoids_gen[p] = ra_gen;
                                        stack.push(p);
                                    }
                                }
                            }
                            for &x in &body_blocks {
                                if in_conds_gen[x] != loop_gen
                                    && let Some(Term::CondBr(c, t, f)) = self.blocks[x].term
                                {
                                    let ru = |s: usize| s < n_blocks && reaches_gen[s] == ra_gen;
                                    let au = |s: usize| s < n_blocks && avoids_gen[s] == ra_gen;
                                    if (ru(t) || ru(f)) && (au(t) || au(f)) {
                                        in_conds_gen[x] = loop_gen;
                                        if let V::Inst(ci) = c {
                                            branch_conds.push(ci);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if branch_conds.is_empty() {
                        continue;
                    }
                    let mut escaping_defs = Vec::new();
                    for &db in &body_blocks {
                        for &(id, use_blk) in &cross_uses[db] {
                            if body_gen[use_blk] != loop_gen
                                && seen_esc_gen[id as usize] != loop_gen
                            {
                                seen_esc_gen[id as usize] = loop_gen;
                                escaping_defs.push(id);
                            }
                        }
                    }
                    if !escaping_defs.is_empty() {
                        branch_conds.sort_unstable();
                        branch_conds.dedup();
                        let lp_idx = loops.len();
                        for &ci in &branch_conds {
                            cond_loops.entry(ci).or_default().push(lp_idx);
                        }
                        loops.push(LoopEscape { escaping_defs });
                    }
                }
            }
        }

        // Precompute static CFG control-dependence per unique `(phi_block, pred)`
        // pair once using reused generation-stamped arrays and linear reverse-BFS.
        let mut phi_edge_map: FxHashMap<(usize, usize), Option<usize>> = FxHashMap::default();
        let mut edge_phis: Vec<Vec<u32>> = Vec::new();
        let mut cond_edges: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
        let mut visited_gen: Vec<u32> = Vec::new();
        let mut escape_gen: Vec<u32> = Vec::new();
        let mut rgen = 0u32;
        let mut region: Vec<usize> = Vec::new();
        let mut dfs_stack: Vec<usize> = Vec::new();
        let mut esc_stack: Vec<usize> = Vec::new();
        let mut edge_conds_tmp: Vec<u32> = Vec::new();
        let mut phi_edges_tmp: Vec<usize> = Vec::new();

        // Compact singly-linked adjacency pool for reverse data dependencies.
        let mut user_head = vec![u32::MAX; n_insts];
        let mut user_edges: Vec<(u32, u32)> = Vec::with_capacity(n_insts * 2);
        let mut add_user = |dep_on: V, dependent: u32| {
            if let V::Inst(src) = dep_on {
                let next = user_head[src as usize];
                user_head[src as usize] = user_edges.len() as u32;
                user_edges.push((dependent, next));
            }
        };

        for id in 0..n_insts as u32 {
            if def_block[id as usize] == usize::MAX {
                continue;
            }
            match &self.insts[id as usize].op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
                    uni[id as usize] = true;
                    add_user(*a, id);
                    add_user(*b, id);
                }
                Op::Cast(_, v) | Op::Extract(v, _) => {
                    uni[id as usize] = true;
                    add_user(*v, id);
                }
                Op::Select(c, t, f) => {
                    uni[id as usize] = true;
                    add_user(*t, id);
                    add_user(*f, id);
                    if self.wave_rlf_arg(*t) != Some(*f) && self.wave_rlf_arg(*f) != Some(*t) {
                        add_user(*c, id);
                    }
                }
                Op::Phi(incoming) => {
                    let Some(ref tree) = tree else {
                        continue;
                    };
                    let b = def_block[id as usize];
                    if b == usize::MAX || b == 0 || tree.idom[b] == usize::MAX {
                        continue;
                    }
                    if visited_gen.is_empty() {
                        visited_gen.resize(n_blocks, 0);
                        escape_gen.resize(n_blocks, 0);
                    }
                    let mut valid = true;
                    phi_edges_tmp.clear();
                    for &(_, pred) in incoming {
                        let edge_opt = if let Some(&cached) = phi_edge_map.get(&(b, pred)) {
                            cached
                        } else {
                            let computed = if pred >= n_blocks || tree.idom[pred] == usize::MAX {
                                None
                            } else {
                                let stop = if Self::dominates(&tree.idom, b, pred) {
                                    b
                                } else {
                                    tree.idom[b]
                                };
                                rgen += 1;
                                region.clear();
                                dfs_stack.clear();
                                dfs_stack.push(pred);
                                visited_gen[pred] = rgen;
                                region.push(pred);
                                let mut hit_entry = false;
                                while let Some(x) = dfs_stack.pop() {
                                    if x == stop {
                                        continue;
                                    }
                                    if x == 0 {
                                        hit_entry = true;
                                        break;
                                    }
                                    for &p in &tree.preds[x] {
                                        if visited_gen[p] != rgen {
                                            visited_gen[p] = rgen;
                                            region.push(p);
                                            dfs_stack.push(p);
                                        }
                                    }
                                }
                                if hit_entry {
                                    None
                                } else {
                                    // Linear O(|region| + |edges|) reverse-BFS for `can_escape`:
                                    // seed every `u in region \ {pred, stop}` with a direct
                                    // escaping successor, then propagate backward via `tree.preds`.
                                    esc_stack.clear();
                                    for &u in &region {
                                        if u == pred || u == stop {
                                            continue;
                                        }
                                        let escapes =
                                            successors(self.blocks[u].term).iter().any(|&s| {
                                                s >= n_blocks
                                                    || visited_gen[s] != rgen
                                                    || (stop == b && s == stop)
                                            });
                                        if escapes {
                                            escape_gen[u] = rgen;
                                            esc_stack.push(u);
                                        }
                                    }
                                    while let Some(y) = esc_stack.pop() {
                                        for &p in &tree.preds[y] {
                                            if p < n_blocks
                                                && visited_gen[p] == rgen
                                                && p != pred
                                                && p != stop
                                                && escape_gen[p] != rgen
                                            {
                                                escape_gen[p] = rgen;
                                                esc_stack.push(p);
                                            }
                                        }
                                    }
                                    edge_conds_tmp.clear();
                                    for &x in &region {
                                        let Some(Term::CondBr(V::Inst(ci), t, f)) =
                                            self.blocks[x].term
                                        else {
                                            continue;
                                        };
                                        let needed = x == pred
                                            || x == stop
                                            || t >= n_blocks
                                            || f >= n_blocks
                                            || visited_gen[t] != rgen
                                            || visited_gen[f] != rgen
                                            || (stop == b && (t == stop || f == stop))
                                            || escape_gen[t] == rgen
                                            || escape_gen[f] == rgen;
                                        if needed {
                                            edge_conds_tmp.push(ci);
                                        }
                                    }
                                    let edge_id = edge_phis.len();
                                    edge_phis.push(Vec::new());
                                    if !edge_conds_tmp.is_empty() {
                                        edge_conds_tmp.sort_unstable();
                                        edge_conds_tmp.dedup();
                                        for &ci in &edge_conds_tmp {
                                            cond_edges.entry(ci).or_default().push(edge_id);
                                        }
                                    }
                                    Some(edge_id)
                                }
                            };
                            phi_edge_map.insert((b, pred), computed);
                            computed
                        };
                        if let Some(edge_id) = edge_opt {
                            phi_edges_tmp.push(edge_id);
                        } else {
                            valid = false;
                            break;
                        }
                    }
                    if valid {
                        uni[id as usize] = true;
                        for &(v, _) in incoming {
                            add_user(v, id);
                        }
                        phi_edges_tmp.sort_unstable();
                        phi_edges_tmp.dedup();
                        for &edge_id in &phi_edges_tmp {
                            edge_phis[edge_id].push(id);
                        }
                    }
                }
                Op::Call(f, args) => {
                    let Some(&kind) = fn_uni_kind.get(*f as usize) else {
                        continue;
                    };
                    match kind {
                        FnUniKind::Never => {}
                        FnUniKind::Always => {
                            uni[id as usize] = true;
                        }
                        FnUniKind::CbufferLoadLegacy => {
                            if let (Some(&h), Some(&row)) = (args.get(1), args.get(2)) {
                                uni[id as usize] = true;
                                add_user(h, id);
                                add_user(row, id);
                            }
                        }
                        FnUniKind::CreateHandleFromHeap => {
                            if args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0))) {
                                uni[id as usize] = true;
                            } else if let Some(&idx) = args.get(1) {
                                uni[id as usize] = true;
                                add_user(idx, id);
                            }
                        }
                        FnUniKind::AnnotateHandle => {
                            if let Some(&h) = args.get(1) {
                                uni[id as usize] = true;
                                add_user(h, id);
                            }
                        }
                        FnUniKind::WaveReadLaneAt => {
                            if let Some(&lane) = args.get(2) {
                                uni[id as usize] = true;
                                add_user(lane, id);
                            }
                        }
                        FnUniKind::RawBufferLoad => {
                            if self.raw_srv_load(id).is_some()
                                && let (Some(&h), Some(&idx)) = (args.get(1), args.get(2))
                            {
                                uni[id as usize] = true;
                                add_user(h, id);
                                add_user(idx, id);
                                if let Some(&off) = args.get(3) {
                                    add_user(off, id);
                                }
                            }
                        }
                        FnUniKind::BufferLoad => {
                            if args.first().and_then(|&op| self.int_k(op)) == Some((32, 68))
                                && let (Some(&h), Some(&idx)) = (args.get(1), args.get(2))
                                && self.is_readonly_buffer_srv_handle(h, None)
                            {
                                uni[id as usize] = true;
                                add_user(h, id);
                                add_user(idx, id);
                                if let Some(&off) = args.get(3) {
                                    add_user(off, id);
                                }
                            }
                        }
                        FnUniKind::Unary => {
                            // Exclude quad derivatives (opcodes 83..=86) which depend on neighbor lanes.
                            if args
                                .first()
                                .and_then(|&code| self.int_value(code))
                                .is_some_and(|code| matches!(code, 6..=29))
                            {
                                uni[id as usize] = true;
                                for &a in args.iter().skip(1) {
                                    add_user(a, id);
                                }
                            }
                        }
                        FnUniKind::AllArgsFrom1 => {
                            uni[id as usize] = true;
                            for &a in args.iter().skip(1) {
                                add_user(a, id);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Linear O(I + E) monotone shrinking worklist: each instruction flips
        // `true -> false`, each Phi edge breaks, and each loop fires at most once.
        let mut edge_broken = vec![false; edge_phis.len()];
        let mut loop_fired = vec![false; loops.len()];
        let mut worklist: Vec<u32> = Vec::new();
        for id in 0..n_insts {
            if !uni[id] && user_head[id] != u32::MAX {
                worklist.push(id as u32);
            }
        }
        for &ci in cond_edges.keys() {
            if !uni[ci as usize] && user_head[ci as usize] == u32::MAX {
                worklist.push(ci);
            }
        }
        for &ci in cond_loops.keys() {
            if !uni[ci as usize]
                && user_head[ci as usize] == u32::MAX
                && !cond_edges.contains_key(&ci)
            {
                worklist.push(ci);
            }
        }
        while let Some(dropped) = worklist.pop() {
            let mut e = user_head[dropped as usize];
            while e != u32::MAX {
                let (dep, next) = user_edges[e as usize];
                if uni[dep as usize] {
                    uni[dep as usize] = false;
                    worklist.push(dep);
                }
                e = next;
            }
            if let Some(edges) = cond_edges.get(&dropped) {
                for &edge_id in edges {
                    if !edge_broken[edge_id] {
                        edge_broken[edge_id] = true;
                        for &phi_id in &edge_phis[edge_id] {
                            if uni[phi_id as usize] {
                                uni[phi_id as usize] = false;
                                worklist.push(phi_id);
                            }
                        }
                    }
                }
            }
            if let Some(lps) = cond_loops.get(&dropped) {
                for &lp_idx in lps {
                    if !loop_fired[lp_idx] {
                        loop_fired[lp_idx] = true;
                        for &esc_id in &loops[lp_idx].escaping_defs {
                            if uni[esc_id as usize] {
                                uni[esc_id as usize] = false;
                                worklist.push(esc_id);
                            }
                        }
                    }
                }
            }
        }
        uni
    }

    /// Eliminates `dx.op.waveReadLaneFirst.*(v)` when `v` is provably wave-uniform,
    /// and clears `nonUniformIndex` on `dx.op.createHandleFromHeap` when its index is
    /// provably wave-uniform.
    /// Marks handles that feed `dx.op.getDimensions` (directly or through
    /// `dx.op.annotateHandle` chains) so `nonUniformIndex = true` is preserved
    /// and AMD `amdxc64.dll+0x861b9f` crashes are avoided.
    fn get_dimensions_handles(&self) -> Vec<bool> {
        if !self.funcs.iter().any(|f| f.name == "dx.op.getDimensions") {
            return Vec::new();
        }
        let mut keep_nu = vec![false; self.insts.len()];
        for blk in &self.blocks {
            for &id in &blk.body {
                let Some(inst) = self.insts.get(id as usize) else { continue };
                if let Op::Call(f, args) = &inst.op
                    && self.funcs.get(*f as usize).is_some_and(|func| func.name == "dx.op.getDimensions")
                    && let Some(&V::Inst(mut h)) = args.get(1)
                {
                    while let Some(slot) = keep_nu.get_mut(h as usize) {
                        if *slot {
                            break;
                        }
                        *slot = true;
                        if let Some(h_inst) = self.insts.get(h as usize)
                            && let Op::Call(af, aargs) = &h_inst.op
                            && self.funcs.get(*af as usize).is_some_and(|func| func.name == "dx.op.annotateHandle")
                            && let Some(&V::Inst(inner)) = aargs.get(1)
                        {
                            h = inner;
                        } else {
                            break;
                        }
                    }
                }
            }
        }
        keep_nu
    }

    /// When `self.preserve_heap_first_lane` is enabled (pixel shaders on Windows AMD),
    /// marks every `dx.op.waveReadLaneFirst.i32` referenced as `createHandleFromHeap`
    /// arg 1 directly or through a `dx.op.binary.i32` opcode 40 (`umin`) clamp so the
    /// scalarization stays intact (`0x887A0006`, `#151`/`#636`).
    fn heap_first_lane_reads(&self) -> Vec<bool> {
        if !self.preserve_heap_first_lane
            || !self
                .funcs
                .iter()
                .any(|f| f.name == "dx.op.createHandleFromHeap")
            || !self
                .funcs
                .iter()
                .any(|f| f.name == "dx.op.waveReadLaneFirst.i32")
        {
            return Vec::new();
        }
        let mut keep = vec![false; self.insts.len()];
        let mut mark_if_first_lane = |v: V| {
            let V::Inst(id) = v else { return };
            let Some(inst) = self.insts.get(id as usize) else { return };
            if let Op::Call(f, args) = &inst.op
                && self.funcs.get(*f as usize).is_some_and(|func| func.name == "dx.op.waveReadLaneFirst.i32")
                && args.first().is_some_and(|&op| self.int_k(op) == Some((32, 118)))
            {
                keep[id as usize] = true;
            }
        };
        for blk in &self.blocks {
            for &id in &blk.body {
                let Some(inst) = self.insts.get(id as usize) else { continue };
                let Op::Call(f, args) = &inst.op else { continue };
                if self.funcs.get(*f as usize).is_none_or(|func| func.name != "dx.op.createHandleFromHeap") {
                    continue;
                }
                let Some(&idx) = args.get(1) else { continue };
                mark_if_first_lane(idx);
                if let V::Inst(idx_id) = idx
                    && let Some(idx_inst) = self.insts.get(idx_id as usize)
                    && let Op::Call(bf, bargs) = &idx_inst.op
                    && self.funcs.get(*bf as usize).is_some_and(|func| func.name == "dx.op.binary.i32")
                    && bargs.first().is_some_and(|&op| self.int_k(op) == Some((32, 40)))
                {
                    if let Some(&lhs) = bargs.get(1) {
                        mark_if_first_lane(lhs);
                    }
                    if let Some(&rhs) = bargs.get(2) {
                        mark_if_first_lane(rhs);
                    }
                }
            }
        }
        keep
    }

    fn fold_uniform_wave_reads(&mut self) -> bool {
        let mut has_rlf_fn = false;
        let mut has_heap_fn = false;
        for f in &self.funcs {
            if f.name.starts_with("dx.op.waveReadLaneFirst.") {
                has_rlf_fn = true;
            } else if f.name == "dx.op.createHandleFromHeap" {
                has_heap_fn = true;
            }
        }
        if !has_rlf_fn && !has_heap_fn {
            return false;
        }
        let keep_first_lane = if has_rlf_fn {
            self.heap_first_lane_reads()
        } else {
            Vec::new()
        };
        let keep_nu = if has_heap_fn {
            self.get_dimensions_handles()
        } else {
            Vec::new()
        };
        let mut rlf_cands: Vec<(usize, V)> = Vec::new();
        let mut nu_cands: Vec<(usize, V)> = Vec::new();
        let mut need_wave_uni = false;
        for blk in &self.blocks {
            for &inst_id in &blk.body {
                let id = inst_id as usize;
                if let Op::Call(f, args) = &self.insts[id].op
                    && let Some(func) = self.funcs.get(*f as usize)
                {
                    let name = func.name.as_str();
                    if has_rlf_fn
                        && name.starts_with("dx.op.waveReadLaneFirst.")
                        && !keep_first_lane.get(id).copied().unwrap_or(false)
                        && args
                            .first()
                            .is_some_and(|&op| self.int_k(op) == Some((32, 118)))
                        && let Some(&arg) = args.get(1)
                    {
                        need_wave_uni |= matches!(arg, V::Inst(_));
                        rlf_cands.push((id, arg));
                    } else if has_heap_fn
                        && name == "dx.op.createHandleFromHeap"
                        && !self.keep_non_uniform
                        && !keep_nu.get(id).copied().unwrap_or(false)
                        && let Some(&idx) = args.get(1)
                        && let Some(&nu) = args.get(3)
                        && self.int_k(nu) == Some((1, 1))
                    {
                        need_wave_uni |= matches!(idx, V::Inst(_));
                        nu_cands.push((id, idx));
                    }
                }
            }
        }
        if rlf_cands.is_empty() && nu_cands.is_empty() {
            return false;
        }
        let uni = need_wave_uni.then(|| self.wave_uniform_set());
        let is_u = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(u) => uni.as_deref().is_some_and(|uni| uni[u as usize]),
        };
        let mut repl: Vec<Option<V>> = Vec::new();
        let mut clear_nu: Vec<usize> = Vec::new();
        let mut any_repl = false;
        for (id, arg) in rlf_cands {
            if is_u(arg) {
                if repl.is_empty() {
                    repl.resize(self.insts.len(), None);
                }
                repl[id] = Some(arg);
                any_repl = true;
            }
        }
        for (id, idx) in nu_cands {
            if is_u(idx) {
                clear_nu.push(id);
            }
        }
        if !any_repl && clear_nu.is_empty() {
            return false;
        }
        if !clear_nu.is_empty() {
            let f_false = self.bool(false);
            for id in clear_nu {
                if let Op::Call(_, ref mut args) = self.insts[id].op {
                    args[3] = f_false;
                }
            }
        }
        if any_repl {
            for inst in &mut self.insts {
                map_operands(&mut inst.op, |v| resolve(&repl, v));
            }
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
        }
        true
    }

    fn wave_rlf_arg(&self, v: V) -> Option<V> {
        let V::Inst(id) = v else { return None };
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        if self
            .funcs
            .get(*f as usize)
            .is_some_and(|func| func.name.starts_with("dx.op.waveReadLaneFirst."))
            && args
                .first()
                .is_some_and(|&op| self.int_k(op) == Some((32, 118)))
        {
            args.get(1).copied()
        } else {
            None
        }
    }

    /// Checks that `rlf_v`, after replacing `dx.op.waveReadLaneFirst(118, arg)`
    /// calls inside `hdr` with `arg`, is structurally equal to loop-invariant `inv_v`.
    fn strip_rlf_eq(&self, in_hdr: &[bool], rlf_v: V, inv_v: V, depth: u8) -> bool {
        if depth > 16 {
            return false;
        }
        if let Some(arg) = self.wave_rlf_arg(rlf_v) {
            return self.strip_rlf_eq(in_hdr, arg, inv_v, depth + 1);
        }
        if let V::Inst(ri) = rlf_v
            && let Op::Select(_, t, f) = &self.insts[ri as usize].op
            && (self.wave_rlf_arg(*t) == Some(*f) || self.wave_rlf_arg(*f) == Some(*t))
        {
            let inner = if self.wave_rlf_arg(*t) == Some(*f) {
                *f
            } else {
                *t
            };
            return self.strip_rlf_eq(in_hdr, inner, inv_v, depth + 1);
        }
        if let (Some(ka), Some(kb)) = (self.int_k(rlf_v), self.int_k(inv_v)) {
            return ka == kb;
        }
        if let V::Inst(ri) = rlf_v
            && !in_hdr[ri as usize]
        {
            return rlf_v == inv_v;
        }
        let (V::Inst(ri), V::Inst(ii)) = (rlf_v, inv_v) else {
            return rlf_v == inv_v;
        };
        if in_hdr[ii as usize] {
            return false;
        }
        match (&self.insts[ri as usize].op, &self.insts[ii as usize].op) {
            (Op::Cast(ca, xa), Op::Cast(cb, xb)) => {
                ca == cb && self.strip_rlf_eq(in_hdr, *xa, *xb, depth + 1)
            }
            (Op::Extract(xa, ia), Op::Extract(xb, ib)) => {
                ia == ib && self.strip_rlf_eq(in_hdr, *xa, *xb, depth + 1)
            }
            (Op::Bin(oa, la, ra), Op::Bin(ob, lb, rb)) if oa == ob => {
                let direct = self.strip_rlf_eq(in_hdr, *la, *lb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ra, *rb, depth + 1);
                if direct {
                    return true;
                }
                matches!(oa, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.strip_rlf_eq(in_hdr, *la, *rb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ra, *lb, depth + 1)
            }
            (Op::Cmp(pa, la, ra), Op::Cmp(pb, lb, rb)) if pa == pb => {
                let direct = self.strip_rlf_eq(in_hdr, *la, *lb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ra, *rb, depth + 1);
                if direct {
                    return true;
                }
                matches!(
                    *pa,
                    pred::EQ | pred::NE | pred::OEQ | pred::ONE | pred::UEQ | pred::UNE
                ) && self.strip_rlf_eq(in_hdr, *la, *rb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ra, *lb, depth + 1)
            }
            (Op::Select(ca, ta, fa), Op::Select(cb, tb, fb)) => {
                self.strip_rlf_eq(in_hdr, *ca, *cb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ta, *tb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *fa, *fb, depth + 1)
            }
            _ => false,
        }
    }

    fn flatten_bool_and(&self, v: V, out: &mut Vec<V>, depth: u8) {
        if depth < 16
            && let V::Inst(id) = v
            && let Op::Bin(Bin::And, a, b) = self.insts[id as usize].op
        {
            self.flatten_bool_and(a, out, depth + 1);
            self.flatten_bool_and(b, out, depth + 1);
            return;
        }
        out.push(v);
    }

    fn collect_negated_conjuncts(&self, v: V, out: &mut Vec<V>, depth: u8) -> bool {
        if depth > 16 {
            return false;
        }
        let V::Inst(id) = v else { return false };
        match self.insts[id as usize].op {
            Op::Bin(Bin::Xor, a, b) => {
                if self.int_k(b) == Some((1, 1)) {
                    self.flatten_bool_and(a, out, 0);
                    true
                } else if self.int_k(a) == Some((1, 1)) {
                    self.flatten_bool_and(b, out, 0);
                    true
                } else {
                    false
                }
            }
            Op::Select(cond, t, f) if self.int_k(f) == Some((1, 1)) => {
                self.flatten_bool_and(cond, out, 0);
                self.collect_negated_conjuncts(t, out, depth + 1)
            }
            Op::Select(cond, t, f) if self.int_k(t) == Some((1, 1)) => {
                let V::Inst(cid) = cond else { return false };
                let Op::Bin(Bin::Xor, a, b) = self.insts[cid as usize].op else {
                    return false;
                };
                if self.int_k(b) == Some((1, 1)) {
                    self.flatten_bool_and(a, out, 0);
                } else if self.int_k(a) == Some((1, 1)) {
                    self.flatten_bool_and(b, out, 0);
                } else {
                    return false;
                }
                self.collect_negated_conjuncts(f, out, depth + 1)
            }
            Op::Bin(Bin::Or, a, b) => {
                self.collect_negated_conjuncts(a, out, depth + 1)
                    && self.collect_negated_conjuncts(b, out, depth + 1)
            }
            _ => false,
        }
    }

    /// [`FOLD`]: collapses single-block `dx.op.waveReadLaneFirst` waterfall
    /// self-loops whose match payload is loop-invariant (pure ALU / reads) and
    /// whose match condition compares `waveReadLaneFirst`-scalarized tuple words
    /// against the lane's own pre-loop tuple over `>= 64` iterations.
    fn collapse_invariant_wave_waterfalls(&mut self) -> bool {
        let n_blocks = self.blocks.len();
        if n_blocks < 3 {
            return false;
        }
        let effects = self.effects();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &s in successors(blk.term).iter() {
                preds[s].push(b);
            }
        }
        let mut uses = vec![0u32; self.insts.len()];
        for blk in &self.blocks {
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = blk.term {
                uses[c as usize] += 1;
            }
        }

        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any = false;

        for hdr in 1..n_blocks {
            if preds[hdr].len() != 2 {
                continue;
            }
            let pre = if preds[hdr][0] == hdr && preds[hdr][1] != hdr {
                preds[hdr][1]
            } else if preds[hdr][1] == hdr && preds[hdr][0] != hdr {
                preds[hdr][0]
            } else {
                continue;
            };
            if !matches!(self.blocks[pre].term, Some(Term::Br(t)) if t == hdr) {
                continue;
            }
            let Some(Term::CondBr(cond_v, t_blk, f_blk)) = self.blocks[hdr].term else {
                continue;
            };
            let (cont_on_true, exit_b) = if t_blk == hdr && f_blk != hdr {
                (true, f_blk)
            } else if f_blk == hdr && t_blk != hdr {
                (false, t_blk)
            } else {
                continue;
            };
            if self.blocks[hdr].phis.is_empty() {
                continue;
            }

            // Ensure no writes or unsupported wave/quad ops inside `hdr`.
            let effects_ok = self.blocks[hdr].body.iter().all(|&id| {
                match self.class(&effects, id) {
                    Effect::Pure | Effect::Reads => true,
                    Effect::Lanes => self.wave_rlf_arg(V::Inst(id)).is_some(),
                    e if e.is_write() => false,
                    _ => false,
                }
            });
            if !effects_ok {
                continue;
            }

            let mut in_hdr = vec![false; self.insts.len()];
            for &id in self.blocks[hdr].phis.iter().chain(&self.blocks[hdr].body) {
                in_hdr[id as usize] = true;
            }

            let two_arm = |phi_id: u32| -> Option<(V, V)> {
                let Op::Phi(inc) = &self.insts[phi_id as usize].op else {
                    return None;
                };
                if inc.len() != 2 {
                    return None;
                }
                if inc[0].1 == pre && inc[1].1 == hdr {
                    Some((inc[0].0, inc[1].0))
                } else if inc[1].1 == pre && inc[0].1 == hdr {
                    Some((inc[1].0, inc[0].0))
                } else {
                    None
                }
            };

            let mut counter: Option<(u32, u32, u32)> = None;
            let mut acc_phis: Vec<(u32, u32)> = Vec::new();
            let mut match_cond: Option<V> = None;
            let mut phis_ok = true;
            for &phi_id in &self.blocks[hdr].phis {
                let Some((pre_v, back_v)) = two_arm(phi_id) else {
                    phis_ok = false;
                    break;
                };
                if let Some((w, 0)) = self.int_k(pre_v)
                    && let V::Inst(next_id) = back_v
                    && in_hdr[next_id as usize]
                    && let Op::Bin(Bin::Add, a, b) = self.insts[next_id as usize].op
                    && ((a == V::Inst(phi_id) && self.int_k(b) == Some((w, 1)))
                        || (b == V::Inst(phi_id) && self.int_k(a) == Some((w, 1))))
                {
                    if counter.is_some() {
                        phis_ok = false;
                        break;
                    }
                    counter = Some((phi_id, w, next_id));
                    continue;
                }
                let V::Inst(upd_id) = back_v else {
                    phis_ok = false;
                    break;
                };
                let Op::Select(sel_c, _, sel_f) = self.insts[upd_id as usize].op else {
                    phis_ok = false;
                    break;
                };
                if !in_hdr[upd_id as usize] || sel_f != V::Inst(phi_id) {
                    phis_ok = false;
                    break;
                }
                match match_cond {
                    None => match_cond = Some(sel_c),
                    Some(prev_c) if prev_c == sel_c => {}
                    Some(_) => {
                        phis_ok = false;
                        break;
                    }
                }
                acc_phis.push((phi_id, upd_id));
            }
            if !phis_ok {
                continue;
            }
            let Some((i_phi, cnt_w, i_next)) = counter else {
                continue;
            };
            if acc_phis.is_empty() != match_cond.is_none() {
                continue;
            }

            let V::Inst(cond_id) = cond_v else {
                continue;
            };
            let is_bound = |v: V| -> bool {
                let V::Inst(id) = v else { return false };
                let Op::Cmp(p, x, y) = self.insts[id as usize].op else {
                    return false;
                };
                let next_v = V::Inst(i_next);
                if cont_on_true {
                    match (p, x == next_v, y == next_v) {
                        (pred::IULT, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= 64)
                        }
                        (pred::IULE, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= 63)
                        }
                        (pred::IUGT, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= 64)
                        }
                        (pred::IUGE, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= 63)
                        }
                        _ => false,
                    }
                } else {
                    match (p, x == next_v, y == next_v) {
                        (pred::IUGE, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= 64)
                        }
                        (pred::IUGT, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= 63)
                        }
                        (pred::IULE, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= 64)
                        }
                        (pred::IULT, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= 63)
                        }
                        _ => false,
                    }
                }
            };
            let mut conjs = Vec::new();
            let mut branch_ok = false;
            match self.insts[cond_id as usize].op {
                Op::Bin(Bin::And, ca, cb) if cont_on_true => {
                    let no_match = if is_bound(cb) {
                        Some(ca)
                    } else if is_bound(ca) {
                        Some(cb)
                    } else {
                        None
                    };
                    if let (Some(no_match), Some(mc)) = (no_match, match_cond) {
                        self.flatten_bool_and(mc, &mut conjs, 0);
                        let mut neg_conjs = Vec::new();
                        if self.collect_negated_conjuncts(no_match, &mut neg_conjs, 0)
                            && conjs.len() == neg_conjs.len()
                            && conjs.iter().all(|c| neg_conjs.contains(c))
                            && neg_conjs.iter().all(|c| conjs.contains(c))
                        {
                            branch_ok = true;
                        }
                    }
                }
                Op::Bin(Bin::Or, ca, cb) if !cont_on_true => {
                    let pos_match = if is_bound(cb) {
                        Some(ca)
                    } else if is_bound(ca) {
                        Some(cb)
                    } else {
                        None
                    };
                    if let Some(pm) = pos_match {
                        self.flatten_bool_and(pm, &mut conjs, 0);
                        if let Some(mc) = match_cond {
                            let mut mc_conjs = Vec::new();
                            self.flatten_bool_and(mc, &mut mc_conjs, 0);
                            branch_ok = conjs.len() == mc_conjs.len()
                                && conjs.iter().all(|c| mc_conjs.contains(c))
                                && mc_conjs.iter().all(|c| conjs.contains(c));
                        } else {
                            branch_ok = !conjs.is_empty();
                        }
                    }
                }
                _ => {}
            }
            if !branch_ok {
                continue;
            }

            let conjuncts_ok = conjs.iter().all(|&c| {
                let V::Inst(cid) = c else { return false };
                let Op::Cmp(pred::EQ, lhs, rhs) = self.insts[cid as usize].op else {
                    return false;
                };
                let inv_lhs = !matches!(lhs, V::Inst(i) if in_hdr[i as usize]);
                let inv_rhs = !matches!(rhs, V::Inst(i) if in_hdr[i as usize]);
                (inv_rhs && self.strip_rlf_eq(&in_hdr, lhs, rhs, 0))
                    || (inv_lhs && self.strip_rlf_eq(&in_hdr, rhs, lhs, 0))
            });
            if !conjuncts_ok {
                continue;
            }

            if uses[i_phi as usize] != 1
                || acc_phis.iter().any(|&(acc, _)| uses[acc as usize] != 1)
            {
                continue;
            }

            let mut is_upd = vec![false; self.insts.len()];
            let mut roots = Vec::new();
            for &(_, upd_id) in &acc_phis {
                is_upd[upd_id as usize] = true;
                let Op::Select(_, val_m, _) = self.insts[upd_id as usize].op else {
                    unreachable!();
                };
                roots.push(val_m);
            }
            let mut ext_uses = vec![0u32; self.insts.len()];
            for &id in self.blocks[hdr].phis.iter().chain(&self.blocks[hdr].body) {
                ext_uses[id as usize] = uses[id as usize];
            }
            for &id in self.blocks[hdr].phis.iter().chain(&self.blocks[hdr].body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v
                        && in_hdr[u as usize]
                    {
                        ext_uses[u as usize] -= 1;
                    }
                });
            }
            if let Term::CondBr(V::Inst(c), _, _) = self.blocks[hdr].term.unwrap()
                && in_hdr[c as usize]
            {
                ext_uses[c as usize] -= 1;
            }
            if ext_uses[i_phi as usize] != 0
                || ext_uses[i_next as usize] != 0
                || acc_phis
                    .iter()
                    .any(|&(acc, _)| ext_uses[acc as usize] != 0)
            {
                continue;
            }
            for &id in &self.blocks[hdr].body {
                if !is_upd[id as usize] && ext_uses[id as usize] > 0 {
                    roots.push(V::Inst(id));
                }
            }

            let mut hoist_mark = vec![false; self.insts.len()];
            let mut stack = roots;
            let mut payload_ok = true;
            while let Some(v) = stack.pop() {
                let V::Inst(id) = v else { continue };
                if !in_hdr[id as usize] || hoist_mark[id as usize] {
                    continue;
                }
                if matches!(self.insts[id as usize].op, Op::Phi(..))
                    || is_upd[id as usize]
                    || {
                        let c = self.class(&effects, id);
                        c == Effect::Lanes || c.is_write()
                    }
                {
                    payload_ok = false;
                    break;
                }
                hoist_mark[id as usize] = true;
                for_each_operand(&self.insts[id as usize].op, |op| stack.push(op));
            }
            if !payload_ok {
                continue;
            }

            let hoisted: Vec<u32> = self.blocks[hdr]
                .body
                .iter()
                .copied()
                .filter(|&id| hoist_mark[id as usize])
                .collect();
            self.blocks[pre].body.extend(hoisted);
            for &(_, upd_id) in &acc_phis {
                let Op::Select(_, val_m, _) = self.insts[upd_id as usize].op else {
                    unreachable!();
                };
                repl[upd_id as usize] = Some(val_m);
            }

            self.blocks[pre].term = Some(Term::Br(exit_b));
            for &phi_id in &self.blocks[exit_b].phis {
                if let Op::Phi(inc) = &mut self.insts[phi_id as usize].op {
                    for (_, b) in inc.iter_mut() {
                        if *b == hdr {
                            *b = pre;
                        }
                    }
                }
            }
            self.blocks[hdr].phis.clear();
            self.blocks[hdr].body.clear();
            self.blocks[hdr].term = Some(Term::Ret);
            preds[hdr].clear();
            preds[exit_b].retain(|&p| p != hdr);
            preds[exit_b].push(pre);
            any = true;
        }

        if !any {
            return false;
        }
        for inst in &mut self.insts {
            map_operands(&mut inst.op, |v| resolve(&repl, v));
        }
        for blk in &mut self.blocks {
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        true
    }

    /// Rewrites linear 176-byte interval scan loops (`[start, start + len)`
    /// covering `tid`) into a 32-lane wave-cooperative scan.
    fn rewrite_interval_scan_loops(&mut self) -> bool {
        // Cooperative 32-lane ballot scan assumes 32 active lanes per wave (`iter_k += 32`,
        // `extract(ballot, 0)`). Active strictly on NVIDIA Wave32 hosts (`host_nvidia() &&
        // host_uses_wave32() && self.wave_size != Some(64)`) with full 32-lane thread
        // groups (`!self.partial_wave32_group`). Dual-wave AMD (including RDNA 4) and
        // Intel Arc / WARP stay skipped to prevent `amdxc64` 0x887A0006 hangs and SIMD16
        // record skipping.
        let guaranteed_wave32 = !self.partial_wave32_group
            && crate::emit::lower::host_nvidia()
            && crate::emit::lower::host_uses_wave32()
            && self.wave_size != Some(64);
        if !guaranteed_wave32 {
            return false;
        }
        if self.blocks.len() < 5
            || !self
                .funcs
                .iter()
                .any(|f| f.name.starts_with("dx.op.rawBufferLoad."))
        {
            return false;
        }
        let uni = self.wave_uniform_set();
        let effects = self.effects();
        let is_u = |v: V| match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(i) => uni[i as usize],
        };
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let mut uses = vec![0u32; self.insts.len()];
        for blk in &self.blocks {
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = blk.term {
                uses[c as usize] += 1;
            }
        }

        let match_add_one = |insts: &[Inst], v: V| -> Option<u32> {
            let V::Inst(id) = v else { return None };
            let Op::Bin(Bin::Add, a, b) = insts[id as usize].op else {
                return None;
            };
            if self.int_k(b) == Some((32, 1))
                && let V::Inst(p) = a
            {
                Some(p)
            } else if self.int_k(a) == Some((32, 1))
                && let V::Inst(p) = b
            {
                Some(p)
            } else {
                None
            }
        };

        let match_exit_cmp = |insts: &[Inst], v: V| -> Option<(u32, V)> {
            let V::Inst(id) = v else { return None };
            let Op::Cmp(pred, a, b) = insts[id as usize].op else {
                return None;
            };
            match pred {
                pred::IUGE => Some((match_add_one(insts, a)?, b)),
                pred::IULE => Some((match_add_one(insts, b)?, a)),
                _ => None,
            }
        };

        let match_bound_cmp = |insts: &[Inst], v: V| -> Option<(bool, V, V)> {
            let V::Inst(id) = v else { return None };
            let Op::Cmp(pred, a, b) = insts[id as usize].op else {
                return None;
            };
            match pred {
                pred::IULE => Some((true, a, b)),
                pred::IUGE => Some((true, b, a)),
                pred::IUGT => Some((false, a, b)),
                pred::IULT => Some((false, b, a)),
                _ => None,
            }
        };

        struct Match {
            pre_blk: usize,
            hdr: usize,
            latch_blk: usize,
            found_blk: usize,
            miss_blk: usize,
            join_blk: usize,
            res_phi: u32,
            handle: V,
            base: V,
            count: V,
            cap: Option<u32>,
            tid: V,
            clamped: bool,
        }

        let mut matches = Vec::new();
        for hdr in 0..n {
            if tree.preds.get(hdr).is_none_or(|p| p.len() != 2) {
                continue;
            }
            let Some(Term::CondBr(V::Inst(hit_id), found_blk, latch_blk)) = self.blocks[hdr].term
            else {
                continue;
            };
            if found_blk >= n
                || latch_blk >= n
                || found_blk == hdr
                || latch_blk == hdr
                || found_blk == latch_blk
                || tree.preds[latch_blk] != [hdr]
                || tree.preds[found_blk] != [hdr]
            {
                continue;
            }
            let Some(Term::CondBr(V::Inst(exit_id), miss_blk, back)) =
                self.blocks[latch_blk].term
            else {
                continue;
            };
            if back != hdr || miss_blk >= n || tree.preds[miss_blk] != [latch_blk] {
                continue;
            }
            if !self.blocks[found_blk].body.is_empty()
                || !self.blocks[miss_blk].body.is_empty()
                || !self.blocks[found_blk].phis.is_empty()
                || !self.blocks[miss_blk].phis.is_empty()
            {
                continue;
            }
            let (Some(Term::Br(j1)), Some(Term::Br(j2))) =
                (self.blocks[found_blk].term, self.blocks[miss_blk].term)
            else {
                continue;
            };
            if j1 != j2
                || j1 >= n
                || (tree.preds[j1] != [found_blk, miss_blk]
                    && tree.preds[j1] != [miss_blk, found_blk])
            {
                continue;
            }
            let join_blk = j1;
            if self.blocks[join_blk].phis.len() != 1 {
                continue;
            }
            if [hdr, latch_blk].iter().any(|&b| {
                self.blocks[b]
                    .body
                    .iter()
                    .any(|&i| self.class(&effects, i).is_write())
            }) {
                continue;
            }
            let res_phi = self.blocks[join_blk].phis[0];
            let Op::Phi(ref join_inc) = self.insts[res_phi as usize].op else {
                continue;
            };
            let mut found_v = None;
            let mut miss_is_neg1 = false;
            for &(v, b) in join_inc {
                if b == found_blk {
                    found_v = Some(v);
                } else if b == miss_blk {
                    miss_is_neg1 = self.int_k(v) == Some((32, 0xffff_ffff));
                }
            }
            let Some(V::Inst(match_id)) = found_v else {
                continue;
            };
            if !miss_is_neg1 {
                continue;
            }
            let pre_blk = if tree.preds[hdr][0] == latch_blk {
                tree.preds[hdr][1]
            } else {
                tree.preds[hdr][0]
            };
            if !matches!(self.blocks[pre_blk].term, Some(Term::Br(b)) if b == hdr) {
                continue;
            }

            let Op::Bin(Bin::Add, ma, mb) = self.insts[match_id as usize].op else {
                continue;
            };
            let is_zero_inc_phi = |p: u32| -> bool {
                if !self.blocks[hdr].phis.contains(&p) {
                    return false;
                }
                let Op::Phi(ref inc) = self.insts[p as usize].op else {
                    return false;
                };
                let mut z = false;
                let mut s = false;
                for &(v, b) in inc {
                    if b == pre_blk && self.int_k(v) == Some((32, 0)) {
                        z = true;
                    } else if b == latch_blk && match_add_one(&self.insts, v) == Some(p) {
                        s = true;
                    }
                }
                z && s
            };
            let (idx_phi, base) = if let V::Inst(pa) = ma
                && is_zero_inc_phi(pa)
            {
                (pa, mb)
            } else if let V::Inst(pb) = mb
                && is_zero_inc_phi(pb)
            {
                (pb, ma)
            } else {
                continue;
            };

            let mut exit_terms = Vec::new();
            match &self.insts[exit_id as usize].op {
                Op::Bin(Bin::Or, ea, eb) => {
                    if let Some(t) = match_exit_cmp(&self.insts, *ea) {
                        exit_terms.push(t);
                    }
                    if let Some(t) = match_exit_cmp(&self.insts, *eb) {
                        exit_terms.push(t);
                    }
                }
                _ => {
                    if let Some(t) = match_exit_cmp(&self.insts, V::Inst(exit_id)) {
                        exit_terms.push(t);
                    }
                }
            }
            let Some(&(_, count)) = exit_terms
                .iter()
                .find(|&&(p, lim)| p == idx_phi && self.int_k(lim).is_none())
            else {
                continue;
            };
            let cap = if exit_terms.len() == 2 {
                let other = exit_terms
                    .iter()
                    .find(|&&(p, lim)| is_zero_inc_phi(p) && self.int_k(lim).is_some());
                let Some(&(_, lim)) = other else { continue };
                let Some((32, cap_v)) = self.int_k(lim) else {
                    continue;
                };
                Some(cap_v as u32)
            } else if exit_terms.len() == 1 {
                None
            } else {
                continue;
            };

            let Op::Bin(Bin::And, hc1, hc2) = self.insts[hit_id as usize].op else {
                continue;
            };
            let Some((b1_le, v1, tid1)) = match_bound_cmp(&self.insts, hc1) else {
                continue;
            };
            let Some((b2_le, v2, tid2)) = match_bound_cmp(&self.insts, hc2) else {
                continue;
            };
            if tid1 != tid2 || b1_le == b2_le {
                continue;
            }
            let tid = tid1;
            let (start_v, end_v) = if b1_le { (v1, v2) } else { (v2, v1) };
            let (V::Inst(start_cast), V::Inst(end_add)) = (start_v, end_v) else {
                continue;
            };
            let Op::Bin(Bin::Add, ea, eb) = self.insts[end_add as usize].op else {
                continue;
            };
            let len_v = if ea == start_v {
                eb
            } else if eb == start_v {
                ea
            } else {
                continue;
            };
            let V::Inst(len_cast) = len_v else { continue };
            let (Op::Cast(Cast::Bitcast, f_start), Op::Cast(Cast::Bitcast, f_len)) = (
                self.insts[start_cast as usize].op.clone(),
                self.insts[len_cast as usize].op.clone(),
            ) else {
                continue;
            };
            let (V::Inst(ex0), V::Inst(ex1)) = (f_start, f_len) else {
                continue;
            };
            let (Op::Extract(raw0, 0), Op::Extract(raw1, 1)) = (
                self.insts[ex0 as usize].op.clone(),
                self.insts[ex1 as usize].op.clone(),
            ) else {
                continue;
            };
            if raw0 != raw1 {
                continue;
            }
            let V::Inst(raw_id) = raw0 else { continue };
            let Op::Call(raw_f, ref raw_args) = self.insts[raw_id as usize].op else {
                continue;
            };
            if !self.funcs[raw_f as usize]
                .name
                .starts_with("dx.op.rawBufferLoad.")
                || raw_args.len() < 6
                || self.int_k(raw_args[4]) != Some((8, 3))
            {
                continue;
            }
            let handle = raw_args[1];
            let (byte_off, clamped) = match raw_args[2] {
                V::Inst(cid) => match &self.insts[cid as usize].op {
                    Op::Call(cf, cargs)
                        if self.funcs[*cf as usize].name == "dx.op.binary.i32"
                            && cargs.len() == 3
                            && self.int_k(cargs[0]) == Some((32, 40)) =>
                    {
                        if self.int_k(cargs[2]) == Some((32, 0x7fff_ffc0)) {
                            (cargs[1], true)
                        } else if self.int_k(cargs[1]) == Some((32, 0x7fff_ffc0)) {
                            (cargs[2], true)
                        } else {
                            (raw_args[2], false)
                        }
                    }
                    _ => (raw_args[2], false),
                },
                _ => (raw_args[2], false),
            };
            let V::Inst(off_add) = byte_off else {
                continue;
            };
            let Op::Bin(Bin::Add, oa, ob) = self.insts[off_add as usize].op else {
                continue;
            };
            let mul_v = if self.int_k(ob) == Some((32, 64)) {
                oa
            } else if self.int_k(oa) == Some((32, 64)) {
                ob
            } else {
                continue;
            };
            let V::Inst(mul_id) = mul_v else { continue };
            let Op::Bin(Bin::Mul, ma2, mb2) = self.insts[mul_id as usize].op else {
                continue;
            };
            let mul_ok = (ma2 == V::Inst(match_id) && self.int_k(mb2) == Some((32, 176)))
                || (mb2 == V::Inst(match_id) && self.int_k(ma2) == Some((32, 176)));
            if !mul_ok {
                continue;
            }

            if !is_u(handle) || !is_u(base) || !is_u(count) {
                continue;
            }
            let pre_uniform = {
                let mut ok = pre_blk == 0 || tree.idom[pre_blk] != usize::MAX;
                if ok && pre_blk != 0 {
                    let mut visited = vec![false; n];
                    let mut region = Vec::new();
                    let mut stack = vec![pre_blk];
                    visited[pre_blk] = true;
                    region.push(pre_blk);
                    while let Some(x) = stack.pop() {
                        if x == 0 {
                            continue;
                        }
                        for &p in &tree.preds[x] {
                            if !visited[p] {
                                visited[p] = true;
                                region.push(p);
                                stack.push(p);
                            }
                        }
                    }
                    if !visited[0] {
                        ok = false;
                    } else {
                        let mut can_escape = vec![false; n];
                        let mut changed_esc = true;
                        while changed_esc {
                            changed_esc = false;
                            for &u in &region {
                                if u == pre_blk || can_escape[u] {
                                    continue;
                                }
                                let escapes = successors(self.blocks[u].term).iter().any(|&s| {
                                    !visited[s] || (s != pre_blk && can_escape[s])
                                });
                                if escapes {
                                    can_escape[u] = true;
                                    changed_esc = true;
                                }
                            }
                        }
                        for &x in &region {
                            if x == pre_blk {
                                continue;
                            }
                            if let Some(Term::CondBr(c, t, f)) = self.blocks[x].term
                                && !is_u(c)
                                && (!visited[t] || !visited[f] || can_escape[t] || can_escape[f])
                            {
                                ok = false;
                                break;
                            }
                        }
                    }
                }
                ok
            };
            if !pre_uniform {
                continue;
            }
            let in_loop = |v: V| -> bool {
                let V::Inst(i) = v else { return false };
                self.blocks[hdr].phis.contains(&i)
                    || self.blocks[hdr].body.contains(&i)
                    || self.blocks[latch_blk].body.contains(&i)
            };
            if in_loop(handle) || in_loop(base) || in_loop(count) || in_loop(tid) {
                continue;
            }
            let mut internal_uses = vec![0u32; self.insts.len()];
            for b in [hdr, latch_blk] {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            internal_uses[u as usize] += 1;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(c), _, _)) = self.blocks[b].term {
                    internal_uses[c as usize] += 1;
                }
            }
            let mut leaks = false;
            for b in [hdr, latch_blk] {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    let allowed_extra = u32::from(id == match_id);
                    if uses[id as usize] > internal_uses[id as usize] + allowed_extra {
                        leaks = true;
                        break;
                    }
                }
                if leaks {
                    break;
                }
            }
            if leaks {
                continue;
            }
            matches.push(Match {
                pre_blk,
                hdr,
                latch_blk,
                found_blk,
                miss_blk,
                join_blk,
                res_phi,
                handle,
                base,
                count,
                cap,
                tid,
                clamped,
            });
        }

        if matches.is_empty() {
            return false;
        }

        let i32t = self.int(32);
        let i1t = self.int(1);
        let i8t = self.int(8);
        let fouri32 = self.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let f32t = self.float();
        let ret_load_ty = self.named_struct(
            "dx.types.ResRet.f32",
            vec![f32t, f32t, f32t, f32t, i32t],
        );

        for m in matches {
            let k0 = self.i32(0);
            let k1 = self.i32(1);
            let k32 = self.i32(32);
            let k64 = self.i32(64);
            let k176 = self.i32(176);
            let kneg1 = self.i32((-1i32) as u32);
            let u32_undef = self.undef(i32t);
            let mask3 = self.i8(3);
            let align4 = self.i32(4);

            let eff_limit = if let Some(cap_v) = m.cap {
                let kcap = self.i32(cap_v);
                self.emit_dx_op(m.pre_blk, "binary.i32", Attr::ReadNone, i32t, 40, &[m.count, kcap])
            } else {
                m.count
            };
            let has_items = self.cmp(m.pre_blk, pred::NE, eff_limit, k0);
            let lane = self.emit_dx_op(m.pre_blk, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
            let op_min = self.k(i8t, 8, 2);
            let op_max = self.k(i8t, 8, 3);
            let op_unsigned = self.k(i8t, 8, 1);
            let lo_tid = self.emit_dx_op(
                m.pre_blk,
                "waveActiveOp.i32",
                Attr::NoUnwind,
                i32t,
                119,
                &[m.tid, op_min, op_unsigned],
            );
            let hi_tid = self.emit_dx_op(
                m.pre_blk,
                "waveActiveOp.i32",
                Attr::NoUnwind,
                i32t,
                119,
                &[m.tid, op_max, op_unsigned],
            );

            let coop_hdr = self.new_block();
            let coop_inner = self.new_block();
            let coop_inner_latch = self.new_block();
            let coop_next = self.new_block();
            let coop_exit = self.new_block();

            self.terminate(m.pre_blk, Term::CondBr(has_items, coop_hdr, m.join_blk));

            let iter_k = self.phi(coop_hdr, i32t);
            let cur_match = self.phi(coop_hdr, i32t);
            let my_i = self.bin(coop_hdr, Bin::Add, iter_k, lane);
            let in_range = self.cmp(coop_hdr, pred::IULT, my_i, eff_limit);
            let safe_i = self.select(coop_hdr, in_range, my_i, k0);
            let safe_idx = self.bin(coop_hdr, Bin::Add, safe_i, m.base);
            let scaled = self.bin(coop_hdr, Bin::Mul, safe_idx, k176);
            let addr = self.bin(coop_hdr, Bin::Add, scaled, k64);
            let addr = if m.clamped {
                let limit = self.i32(0x7fff_ffc0);
                self.emit_dx_op(coop_hdr, "binary.i32", Attr::ReadNone, i32t, 40, &[addr, limit])
            } else {
                addr
            };
            let raw = self.emit_dx_op(
                coop_hdr,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                ret_load_ty,
                139,
                &[m.handle, addr, u32_undef, mask3, align4],
            );
            let f_s = self.extract(coop_hdr, raw, 0);
            let start = self.cast(coop_hdr, Cast::Bitcast, f_s, i32t);
            let f_l = self.extract(coop_hdr, raw, 1);
            let len = self.cast(coop_hdr, Cast::Bitcast, f_l, i32t);
            let end = self.bin(coop_hdr, Bin::Add, start, len);
            let hit_lo = self.cmp(coop_hdr, pred::IULE, start, hi_tid);
            let hit_hi = self.cmp(coop_hdr, pred::IUGT, end, lo_tid);
            let hit_nonempty = self.cmp(coop_hdr, pred::NE, len, k0);
            let hit_both = self.bin(coop_hdr, Bin::And, hit_lo, hit_hi);
            let hit_ne_both = self.bin(coop_hdr, Bin::And, hit_nonempty, hit_both);
            let hit_wave = self.bin(coop_hdr, Bin::And, in_range, hit_ne_both);
            let ballot = self.emit_dx_op(
                coop_hdr,
                "waveActiveBallot",
                Attr::NoUnwind,
                fouri32,
                116,
                &[hit_wave],
            );
            let init_mask = self.extract(coop_hdr, ballot, 0);
            let any_hit = self.cmp(coop_hdr, pred::NE, init_mask, k0);
            self.terminate(coop_hdr, Term::CondBr(any_hit, coop_inner, coop_next));

            let cur_mask = self.phi(coop_inner, i32t);
            let in_match = self.phi(coop_inner, i32t);
            let b = self.emit_dx_op(coop_inner, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[cur_mask]);
            let s = self.emit_dx_op(
                coop_inner,
                "waveReadLaneAt.i32",
                Attr::NoUnwind,
                i32t,
                117,
                &[start, b],
            );
            let e = self.emit_dx_op(
                coop_inner,
                "waveReadLaneAt.i32",
                Attr::NoUnwind,
                i32t,
                117,
                &[end, b],
            );
            let unmatched = self.cmp(coop_inner, pred::EQ, in_match, kneg1);
            let ge_s = self.cmp(coop_inner, pred::IULE, s, m.tid);
            let lt_e = self.cmp(coop_inner, pred::IUGT, e, m.tid);
            let in_span = self.bin(coop_inner, Bin::And, ge_s, lt_e);
            let hit_me = self.bin(coop_inner, Bin::And, unmatched, in_span);
            let base_k = self.bin(coop_inner, Bin::Add, iter_k, m.base);
            let cand_idx = self.bin(coop_inner, Bin::Add, base_k, b);
            let upd_match = self.select(coop_inner, hit_me, cand_idx, in_match);
            let bit = self.bin(coop_inner, Bin::Shl, k1, b);
            let rem_mask = self.bin(coop_inner, Bin::Xor, cur_mask, bit);
            self.terminate(coop_inner, Term::Br(coop_inner_latch));

            let have_bits = self.cmp(coop_inner_latch, pred::NE, rem_mask, k0);
            let still_need = self.cmp(coop_inner_latch, pred::EQ, upd_match, kneg1);
            let any_need = self.emit_dx_op(
                coop_inner_latch,
                "waveAnyTrue",
                Attr::NoUnwind,
                i1t,
                113,
                &[still_need],
            );
            let keep_inner = self.bin(coop_inner_latch, Bin::And, have_bits, any_need);
            self.terminate(coop_inner_latch, Term::CondBr(keep_inner, coop_inner, coop_next));

            let next_match_outer = self.phi(coop_next, i32t);
            let next_k = self.bin(coop_next, Bin::Add, iter_k, k32);
            let more_items = self.cmp(coop_next, pred::IULT, next_k, eff_limit);
            let outer_need = self.cmp(coop_next, pred::EQ, next_match_outer, kneg1);
            let outer_any_need = self.emit_dx_op(
                coop_next,
                "waveAnyTrue",
                Attr::NoUnwind,
                i1t,
                113,
                &[outer_need],
            );
            let keep_outer = self.bin(coop_next, Bin::And, more_items, outer_any_need);
            self.terminate(coop_next, Term::CondBr(keep_outer, coop_hdr, coop_exit));

            self.terminate(coop_exit, Term::Br(m.join_blk));

            self.set_phi(iter_k, vec![(k0, m.pre_blk), (next_k, coop_next)]);
            self.set_phi(
                cur_match,
                vec![(kneg1, m.pre_blk), (next_match_outer, coop_next)],
            );
            self.set_phi(
                cur_mask,
                vec![(init_mask, coop_hdr), (rem_mask, coop_inner_latch)],
            );
            self.set_phi(
                in_match,
                vec![(cur_match, coop_hdr), (upd_match, coop_inner_latch)],
            );
            self.set_phi(
                next_match_outer,
                vec![(cur_match, coop_hdr), (upd_match, coop_inner_latch)],
            );
            self.set_phi(
                V::Inst(m.res_phi),
                vec![(next_match_outer, coop_exit), (kneg1, m.pre_blk)],
            );
            for old in [m.hdr, m.latch_blk, m.found_blk, m.miss_blk] {
                self.blocks[old].term = Some(Term::Ret);
                self.blocks[old].phis.clear();
                self.blocks[old].body.clear();
            }
        }
        true
    }

    /// [`REUSE`]: hoists duplicate pure `createHandleFromHeap` / `annotateHandle`
    /// chains across sibling branches to their lowest common dominator when all
    /// operands already dominate that block, then lets `merge()` deduplicate them.
    fn hoist_heap_handles(&mut self) -> bool {
        if self.blocks.len() < 3 {
            return false;
        }
        let mut heap_fn: Option<u32> = None;
        let mut annotate_fn: Option<u32> = None;
        for (i, f) in self.funcs.iter().enumerate() {
            if f.name == "dx.op.createHandleFromHeap" {
                heap_fn = Some(i as u32);
            } else if f.name == "dx.op.annotateHandle" {
                annotate_fn = Some(i as u32);
            }
        }
        let Some(heap_fn) = heap_fn else {
            return false;
        };
        let mut needed = vec![false; self.insts.len()];
        let mut work = Vec::new();
        let mut first_non_entry: Option<usize> = None;
        let mut two_non_entry = false;
        for (b, blk) in self.blocks.iter().enumerate() {
            for &id in &blk.body {
                if let Op::Call(f, args) = &self.insts[id as usize].op
                    && *f == heap_fn
                    && args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0)))
                    && !needed[id as usize]
                {
                    needed[id as usize] = true;
                    work.push(id);
                    if b != 0 && !two_non_entry {
                        match first_non_entry {
                            None => first_non_entry = Some(b),
                            Some(first) if first != b => two_non_entry = true,
                            _ => {}
                        }
                    }
                }
            }
        }
        if work.is_empty() {
            return false;
        }
        if !two_non_entry && let Some(ann_fn) = annotate_fn {
            for (b, blk) in self.blocks.iter().enumerate() {
                if b == 0 {
                    continue;
                }
                for &id in &blk.body {
                    if let Op::Call(f, args) = &self.insts[id as usize].op
                        && *f == ann_fn
                        && let Some(&V::Inst(h)) = args.get(1)
                        && needed[h as usize]
                    {
                        match first_non_entry {
                            None => first_non_entry = Some(b),
                            Some(first) if first != b => {
                                two_non_entry = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                if two_non_entry {
                    break;
                }
            }
        }
        if !two_non_entry {
            return false;
        }
        let effects = self.effects();
        let wave_uni = self.wave_uniform_set();
        let is_pure_handle_op = |id: u32| -> bool {
            let class = self.class(&effects, id);
            if class == Effect::Lanes {
                return self.is_uniform_wave_rlf_i32(id, &wave_uni);
            }
            if class != Effect::Pure {
                return false;
            }
            let inst = &self.insts[id as usize];
            match &inst.op {
                // Integer division/remainder can trap on zero divisor (or INT_MIN / -1);
                // hoist only when the divisor is a provably safe constant.
                Op::Bin(op, _, rhs)
                    if matches!(op, Bin::UDiv | Bin::SDiv | Bin::URem)
                        && self.int_bits(inst.ty).is_some() =>
                {
                    self.int_k(*rhs)
                        .is_some_and(|(bits, k)| k != 0 && (*op != Bin::SDiv || k != mask(bits)))
                }
                Op::Bin(..) | Op::Cmp(..) | Op::Select(..) | Op::Cast(..) => true,
                Op::Call(f, args) => {
                    let f = &self.funcs[*f as usize];
                    if f.attr != Some(Attr::ReadNone) {
                        return false;
                    }
                    if f.name.starts_with("dx.op.unary.") {
                        return args
                            .first()
                            .and_then(|&v| self.int_k(v))
                            .is_some_and(|(_, code)| matches!(code, 6..=29));
                    }
                    f.name != "dx.op.createHandleFromHeap"
                        || args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0)))
                }
                _ => false,
            }
        };
        while let Some(id) = work.pop() {
            for_each_operand(&self.insts[id as usize].op, |v| {
                if let V::Inst(u) = v
                    && !needed[u as usize]
                    && is_pure_handle_op(u)
                {
                    needed[u as usize] = true;
                    work.push(u);
                }
            });
        }
        for blk in &self.blocks {
            for &id in &blk.body {
                if let Op::Call(f, args) = &self.insts[id as usize].op
                    && self.funcs[*f as usize].name == "dx.op.annotateHandle"
                    && let Some(&V::Inst(h)) = args.get(1)
                    && needed[h as usize]
                {
                    needed[id as usize] = true;
                }
            }
        }

        let mut any_changed = false;
        for _ in 0..8 {
            let tree = self.dominator_tree();
            if tree.order.len() < 3 {
                break;
            }
            let n = self.blocks.len();
            let mut depth = vec![0usize; n];
            for &b in tree.order.iter().skip(1) {
                depth[b] = depth[tree.idom[b]] + 1;
            }
            let lca_of = |mut a: usize, mut b: usize| -> usize {
                while depth[a] > depth[b] {
                    a = tree.idom[a];
                }
                while depth[b] > depth[a] {
                    b = tree.idom[b];
                }
                while a != b {
                    a = tree.idom[a];
                    b = tree.idom[b];
                }
                a
            };

            let mut def_block = vec![usize::MAX; self.insts.len()];
            for &b in &tree.order {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    def_block[id as usize] = b;
                }
            }

            let strict_fp = self.fast_fp.then(|| self.strict_fp_insts());
            let mut index_by_key: FxHashMap<Key, usize> = FxHashMap::default();
            let mut groups: Vec<Vec<(usize, u32)>> = Vec::new();
            for &b in &tree.order {
                if b == 0 {
                    continue;
                }
                for &id in &self.blocks[b].body {
                    if !needed[id as usize] {
                        continue;
                    }
                    let inst_fast = self.fast_fp
                        && !strict_fp
                            .as_deref()
                            .is_some_and(|s| s.get(id as usize).copied().unwrap_or(false));
                    let Some(key) = self.key_of(&self.insts[id as usize], inst_fast) else {
                        continue;
                    };
                    if let Some(&gi) = index_by_key.get(&key) {
                        groups[gi].push((b, id));
                    } else {
                        index_by_key.insert(key, groups.len());
                        groups.push(vec![(b, id)]);
                    }
                }
            }

            let mut move_out = vec![false; self.insts.len()];
            let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
            let mut hoist_to: Vec<Vec<u32>> = vec![Vec::new(); n];
            let mut round_changed = false;

            for occs in groups {
                if occs.len() < 2 {
                    continue;
                }
                let first_b = occs[0].0;
                if occs.iter().all(|&(b, _)| b == first_b) {
                    continue;
                }
                let lca = occs.iter().skip(1).fold(first_b, |acc, &(b, _)| lca_of(acc, b));
                if occs.iter().any(|&(b, _)| b == lca) {
                    continue;
                }
                let rep = occs[0].1;
                // Never hoist `createHandleFromHeap(..., nonUniform=false)` above a
                // divergent branch unless its index is provably wave-uniform at `lca`.
                if let Op::Call(f, args) = &self.insts[rep as usize].op
                    && self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                    && !args.get(1).is_some_and(|&idx| match idx {
                        V::Inst(id) => wave_uni[id as usize],
                        _ => true,
                    })
                {
                    continue;
                }
                let mut ready = true;
                for_each_operand(&self.insts[rep as usize].op, |v| {
                    if let V::Inst(op) = v {
                        let db = def_block[op as usize];
                        if db == usize::MAX || !Self::dominates(&tree.idom, db, lca) {
                            ready = false;
                        }
                    }
                });
                if !ready {
                    continue;
                }
                move_out[rep as usize] = true;
                hoist_to[lca].push(rep);
                for &(_, other) in &occs[1..] {
                    if self.pinned_strict.contains(&other) {
                        self.pinned_strict.insert(rep);
                    }
                    repl[other as usize] = Some(V::Inst(rep));
                }
                round_changed = true;
            }

            if !round_changed {
                break;
            }
            any_changed = true;
            for &b in &tree.order {
                self.blocks[b]
                    .body
                    .retain(|&id| !move_out[id as usize] && repl[id as usize].is_none());
                if !hoist_to[b].is_empty() {
                    self.blocks[b].body.extend(hoist_to[b].iter().copied());
                }
            }
            for blk in &mut self.blocks {
                for &id in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut self.insts[id as usize].op, |v| resolve(&repl, v));
                }
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
        }
        any_changed
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        let wide = |ty: Ty| self.types[ty.0 as usize] == TypeDef::Int(64);
        let is_16bit = |ty: Ty| {
            matches!(
                self.types[ty.0 as usize],
                TypeDef::Half | TypeDef::Int(16)
            )
        };
        let mut call_kind = Vec::with_capacity(self.funcs.len());
        let mut annotate_id = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let full = f.name.as_str();
            if full == "dx.op.annotateHandle" {
                annotate_id = Some(idx as u32);
            }
            let name = full.strip_prefix("dx.op.").unwrap_or(full);
            let kind = if name.starts_with("wave") || name.starts_with("quad") {
                UsageCall::Wave
            } else if name == "createHandleFromHeap" {
                UsageCall::Heap
            } else if name == "annotateHandle" {
                UsageCall::Annotate
            } else if name.starts_with("atomic") && name.ends_with(".i64") {
                UsageCall::Atomic64
            } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                UsageCall::TypedLoad
            } else {
                UsageCall::Other
            };
            call_kind.push(kind);
        }
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let target = annotate_id?;
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if *f != target {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                u.int64 |= wide(inst.ty);
                u.native_16bit |= is_16bit(inst.ty);
                for_each_operand(&inst.op, |v| {
                    let vty = self.type_of(v);
                    u.int64 |= wide(vty);
                    u.native_16bit |= is_16bit(vty);
                });
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                match call_kind[*f as usize] {
                    UsageCall::Wave => u.wave_ops = true,
                    UsageCall::Heap => match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    },
                    UsageCall::Annotate => {
                        u.rovs |= annotation(V::Inst(i))
                            .is_some_and(|(kind, _)| kind & 0x2000 != 0);
                    }
                    UsageCall::Atomic64 => u.atomic64 = true,
                    UsageCall::TypedLoad => {
                        u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                            |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                        );
                    }
                    UsageCall::Other => {}
                }
            }
        }
        u
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        let renumber = |v: V| match v {
            V::Global(g) if used[g as usize] => V::Global(new[g as usize]),
            v => v,
        };
        for inst in &mut self.insts {
            map_operands(&mut inst.op, renumber);
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        // Instructions that left their block keep a stale number: nothing
        // reads them again; only remap calls still live in blocks so a later
        // drop pass never indexes past the shortened `used` vector.
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = &mut self.insts[i as usize].op {
                    *f = new[*f as usize];
                }
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;

    fn instruction(m: &Module, v: V) -> &Op {
        let V::Inst(i) = v else {
            panic!("expected an instruction")
        };
        &m.insts[i as usize].op
    }

    fn calls(m: &Module, b: usize, name: &str) -> Vec<V> {
        m.blocks[b]
            .body
            .iter()
            .copied()
            .map(V::Inst)
            .filter(|&v| m.call_args(v, name).is_some())
            .collect()
    }

    #[test]
    fn guarded_selects_fold_through_shared_arithmetic_in_either_arm() {
        for holds in [true, false] {
            let mut m = Module::default();
            let (entry, left, right) = (m.new_block(), m.new_block(), m.new_block());
            let i32t = m.int(32);
            let ptr = m.global("varying", i32t, 3);
            let x = m.load(entry, ptr);
            let zero = m.i32(0);
            let one = m.i32(1);
            let two = m.i32(2);
            let guard = m.cmp(entry, pred::NE, x, zero);
            let choose_path = m.cmp(entry, pred::IUGT, x, two);
            let inner = m.select(entry, guard, x, one);
            let sum = m.bin(entry, Bin::Add, inner, two);
            m.terminate(entry, Term::CondBr(choose_path, left, right));
            let mut results = Vec::new();
            for (b, op) in [(left, Bin::Mul), (right, Bin::Sub)] {
                let v = m.bin(b, op, sum, x);
                let (yes, no) = if holds { (v, x) } else { (x, v) };
                let result = m.select(b, guard, yes, no);
                m.store(b, ptr, result);
                m.terminate(b, Term::Ret);
                results.push(result);
            }
            let values = [0, 1, 2, 3, 0x8000_0000, u32::MAX];
            let evaluate = |m: &Module| {
                values.map(|x| {
                    results
                        .iter()
                        .map(|&v| eval_integer(m, v, x))
                        .collect::<Vec<_>>()
                })
            };
            let expected = evaluate(&m);
            m.optimise(GUARDS | DEAD);

            let chosen = if holds { x } else { one };
            assert!(matches!(instruction(&m, sum), Op::Bin(Bin::Add, v, _) if *v == chosen));
            assert!(matches!(inner, V::Inst(i) if !m.blocks[entry].body.contains(&i)));
            assert_eq!(evaluate(&m), expected);
        }
    }

    #[test]
    fn guarded_selects_preserve_different_demands_effects_and_loop_edges() {
        for consumer in 0..6 {
            let mut s = Shader::new(false);
            let entry = s.entry;
            let ptr = s.m.global("varying", s.t.i32, 3);
            let x = s.m.load(entry, ptr);
            let zero = s.m.i32(0);
            let one = s.m.i32(1);
            let guard = s.m.cmp(entry, pred::NE, x, zero);
            let other_guard = s.m.cmp(entry, pred::SGT, x, one);
            let inner = s.m.select(entry, guard, x, one);
            let sum = s.m.bin(entry, Bin::Add, inner, one);
            let result = s.m.select(entry, guard, sum, x);
            s.m.store(entry, ptr, result);
            let end = match consumer {
                0 => {
                    let result = s.m.select(entry, guard, x, sum);
                    s.m.store(entry, ptr, result);
                    entry
                }
                1 => {
                    let result = s.m.select(entry, other_guard, sum, x);
                    s.m.store(entry, ptr, result);
                    entry
                }
                2 => {
                    s.m.store(entry, ptr, sum);
                    entry
                }
                3 => {
                    let lane = s.op(
                        entry,
                        "waveReadLaneAt.i32",
                        Attr::NoUnwind,
                        s.t.i32,
                        117,
                        &[sum, zero],
                    );
                    let result = s.m.select(entry, guard, lane, x);
                    s.m.store(entry, ptr, result);
                    entry
                }
                4 => {
                    let float = s.m.cast(entry, Cast::Bitcast, sum, s.t.f32);
                    let deriv = s.op(entry, "unary.f32", Attr::ReadNone, s.t.f32, 83, &[float]);
                    let bits = s.m.cast(entry, Cast::Bitcast, deriv, s.t.i32);
                    let result = s.m.select(entry, guard, bits, x);
                    s.m.store(entry, ptr, result);
                    entry
                }
                _ => {
                    let (header, exit) = (s.m.new_block(), s.m.new_block());
                    s.m.terminate(entry, Term::Br(header));
                    let p = s.m.phi(header, s.t.i32);
                    let next = s.m.select(header, guard, sum, p);
                    s.m.set_phi(p, vec![(sum, entry), (next, header)]);
                    s.m.terminate(header, Term::CondBr(other_guard, header, exit));
                    s.m.store(exit, ptr, p);
                    exit
                }
            };
            s.m.terminate(end, Term::Ret);
            s.m.optimise(GUARDS | DEAD);
            assert!(matches!(instruction(&s.m, sum), Op::Bin(Bin::Add, v, _) if *v == inner));
            assert!(matches!(inner, V::Inst(i) if s.m.blocks[entry].body.contains(&i)));
        }
    }

    // Evaluate the small integer graphs emitted by the classification and
    // lane-count tests. A load represents the varying input value.
    fn eval_integer(m: &Module, v: V, input: u32) -> u32 {
        if let Some((_, k)) = m.int_k(v) {
            return k as u32;
        }
        let eval = |v| eval_integer(m, v, input);
        match instruction(m, v) {
            Op::Load(_) => input,
            &Op::Cast(Cast::Bitcast, x) => eval(x),
            &Op::Bin(op, a, b) => {
                let (a, b) = (eval(a), eval(b));
                match op {
                    Bin::Add => a.wrapping_add(b),
                    Bin::Sub => a.wrapping_sub(b),
                    Bin::Mul => a.wrapping_mul(b),
                    Bin::And => a & b,
                    Bin::Or => a | b,
                    Bin::Xor => a ^ b,
                    Bin::LShr => a >> b,
                    Bin::AShr => ((a as i32) >> b) as u32,
                    Bin::Shl => a << b,
                    _ => panic!("unexpected binary operation {op:?}"),
                }
            }
            &Op::Cmp(p, a, b) => {
                let (a, b) = (eval(a), eval(b));
                u32::from(match p {
                    pred::EQ => a == b,
                    pred::NE => a != b,
                    pred::IUGE => a >= b,
                    pred::IULT => a < b,
                    _ => panic!("unexpected comparison {p}"),
                })
            }
            &Op::Select(c, a, b) => eval(if eval(c) != 0 { a } else { b }),
            Op::Call(_, args) => match eval(args[0]) {
                code @ 8..=11 => {
                    let f = f32::from_bits(eval(args[1]));
                    u32::from(match code {
                        8 => f.is_nan(),
                        9 => f.is_infinite(),
                        10 => f.is_finite(),
                        11 => f.is_normal(),
                        _ => unreachable!(),
                    })
                }
                31 => eval(args[1]).count_ones(),
                40 => eval(args[1]).min(eval(args[2])),
                op @ (51 | 52) => {
                    let offset = eval(args[2]) & 31;
                    let width = (eval(args[1]) & 31).min(32 - offset);
                    if width == 0 {
                        0
                    } else {
                        let mask = (1u32 << width) - 1;
                        let field = (eval(args[3]) >> offset) & mask;
                        if op == 51 && field >> (width - 1) != 0 {
                            field | !mask
                        } else {
                            field
                        }
                    }
                }
                code => panic!("unexpected DXIL opcode {code}"),
            },
            op => panic!("unexpected instruction {op:?}"),
        }
    }

    #[test]
    fn f16_round_trip_folds_only_the_widening_use_and_only_with_fast_fp() {
        for fast in [false, true] {
            let mut s = Shader::new(false);
            s.m.set_fast_fp(fast);
            let b = s.entry;
            let float = s.m.global("f", s.t.f32, 3);
            let bits = s.m.global("i", s.t.i32, 3);
            let x = s.m.load(b, float);
            let old = s.m.load(b, bits);
            let half = s.op(b, "legacyF32ToF16", Attr::ReadNone, s.t.i32, 130, &[x]);
            let lo = s.m.i32(0xffff);
            let hi = s.m.i32(0xffff_0000);
            let shift = s.m.i32(16);
            let old_hi = s.m.bin(b, Bin::And, old, hi);
            let packed_lo = s.m.bin(b, Bin::Or, old_hi, half);
            let mask_lo = s.m.bin(b, Bin::And, packed_lo, lo);
            let old_lo = s.m.bin(b, Bin::And, lo, old);
            let new_hi = s.m.bin(b, Bin::Shl, half, shift);
            let packed_hi = s.m.bin(b, Bin::Or, new_hi, old_lo);
            let high = s.m.bin(b, Bin::LShr, packed_hi, shift);
            let unsafe_mix = s.m.bin(b, Bin::Or, old, half);
            let wrong_shift = s.m.i32(15);
            let wrong_high = s.m.bin(b, Bin::LShr, packed_hi, wrong_shift);
            for h in [half, packed_lo, mask_lo, high, unsafe_mix, wrong_high] {
                let widened = s.op(b, "legacyF16ToF32", Attr::ReadNone, s.t.f32, 131, &[h]);
                s.m.store(b, float, widened);
            }
            s.m.store(b, bits, packed_hi);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(FOLD | DEAD | INT_RANGE | IDIOMS);
            let kept = calls(&s.m, b, "dx.op.legacyF16ToF32");
            assert_eq!(kept.len(), if fast { 2 } else { 6 });
            let stored: Vec<_> = s.m.blocks[b]
                .body
                .iter()
                .filter_map(|&i| match s.m.insts[i as usize].op {
                    Op::Store(_, v) => Some(v),
                    _ => None,
                })
                .collect();
            assert_eq!(
                stored.iter().filter(|&&v| v == x).count(),
                if fast { 4 } else { 0 }
            );
            assert_eq!(stored.last(), Some(&packed_hi));
            assert_eq!(calls(&s.m, b, "dx.op.legacyF32ToF16"), [half]);
        }
    }

    fn count_low_ones(s: &mut Shader, b: usize, x: V, saturate: bool) -> V {
        let n31 = s.m.i32(31);
        let shift = s.m.bin(b, Bin::And, x, n31);
        let one = s.m.i32(1);
        let shifted = s.m.bin(b, Bin::Shl, one, shift);
        let mut bits = s.m.bin(b, Bin::Sub, shifted, one);
        if saturate {
            let n32 = s.m.i32(32);
            let full = s.m.i32(u32::MAX);
            let test = s.m.cmp(b, pred::IUGE, x, n32);
            bits = s.m.select(b, test, full, bits);
        }
        s.op(b, "unaryBits.i32", Attr::ReadNone, s.t.i32, 31, &[bits])
    }

    #[test]
    fn countbits_lane_masks_fold_at_every_boundary() {
        for bound in [31, 63, 64, u32::MAX] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let ptr = s.m.global("x", s.t.i32, 3);
            let input = s.m.load(b, ptr);
            let x = if bound == u32::MAX {
                input
            } else {
                let max = s.m.i32(bound);
                s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[input, max])
            };
            let zero = s.m.i32(0);
            let n32 = s.m.i32(32);
            let sub = s.m.bin(b, Bin::Sub, x, n32);
            let test = s.m.cmp(b, pred::IULT, x, n32);
            let y = s.m.select(b, test, zero, sub);
            let low = count_low_ones(&mut s, b, x, true);
            let high = count_low_ones(&mut s, b, y, true);
            let unsaturated = count_low_ones(&mut s, b, input, false);
            let sum = s.m.bin(b, Bin::Add, high, low);
            s.m.store(b, ptr, low);
            s.m.store(b, ptr, unsaturated);
            s.m.store(b, ptr, sum);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(FOLD | DEAD | INT_RANGE | IDIOMS);
            let stored: Vec<_> = s.m.blocks[b]
                .body
                .iter()
                .filter_map(|&i| match s.m.insts[i as usize].op {
                    Op::Store(_, v) => Some(v),
                    _ => None,
                })
                .collect();
            assert!(calls(&s.m, b, "dx.op.unaryBits.i32").is_empty());
            if bound <= 64 {
                assert_eq!(stored[2], x);
            } else {
                assert_eq!(s.m.umin_limit(instruction(&s.m, stored[2])), Some((x, 64)));
            }
            for n in [0, 1, 30, 31, 32, 33, 62, 63, 64, 65, u32::MAX] {
                assert_eq!(eval_integer(&s.m, stored[0], n), n.min(bound).min(32));
                assert_eq!(eval_integer(&s.m, stored[1], n), n & 31);
                assert_eq!(eval_integer(&s.m, stored[2], n), n.min(bound).min(64));
            }
        }
    }

    #[test]
    fn uniform_lane_reads_drop_with_their_ballot_and_helper_fallback() {
        let mut s = Shader::new(true);
        let b = s.entry;
        let i32t = s.t.i32;
        let i1t = s.t.i1;
        let zero = s.m.i32(0);
        let yes = s.m.bool(true);
        let ptr = s.m.global("out", i32t, 3);
        let handle = s.user_data_handle();
        let cb_ty = s.m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let cb = s.op(
            b,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cb_ty,
            59,
            &[handle, zero],
        );
        let x = s.m.extract(b, cb, 1);
        let handle = s.root_srv_handle(0);
        let loaded = raw(&mut s, b, handle, x, false);
        let loaded = s.m.extract(b, loaded, 0);
        let varied = s.op(b, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let four = s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let ballot = s.op(b, "waveActiveBallot", Attr::NoUnwind, four, 116, &[yes]);
        let lo = s.m.extract(b, ballot, 0);
        let hi = s.m.extract(b, ballot, 1);
        let flo = s.op(b, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[lo]);
        let fhi = s.op(b, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[hi]);
        let n32 = s.m.i32(32);
        let fhi = s.m.bin(b, Bin::Add, fhi, n32);
        let in_lo = s.m.cmp(b, pred::NE, lo, zero);
        let in_hi = s.m.cmp(b, pred::NE, hi, zero);
        let any = s.m.bin(b, Bin::Or, in_lo, in_hi);
        let lane = s.m.select(b, in_lo, flo, fhi);
        let lane = s.m.select(b, any, lane, varied);
        let helper = s.op(b, "isHelperLane.i1", Attr::ReadOnly, i1t, 221, &[]);
        for input in [loaded, varied] {
            let first = s.op(
                b,
                "waveReadLaneFirst.i32",
                Attr::NoUnwind,
                i32t,
                118,
                &[input],
            );
            let at = s.op(
                b,
                "waveReadLaneAt.i32",
                Attr::NoUnwind,
                i32t,
                117,
                &[input, lane],
            );
            let picked = s.m.select(b, any, at, first);
            let guarded = s.m.select(b, helper, input, picked);
            s.m.store(b, ptr, guarded);
        }
        s.m.terminate(b, Term::Ret);
        s.m.optimise(FOLD | DEAD | IDIOMS);
        for (name, opcode) in [
            ("dx.op.waveReadLaneFirst.i32", 118),
            ("dx.op.waveReadLaneAt.i32", 117),
        ] {
            let kept = calls(&s.m, b, name);
            assert_eq!(kept.len(), 1);
            let args = s.m.call_args(kept[0], name).unwrap();
            assert_eq!((s.m.int_value(args[0]), args[1]), (Some(opcode), varied));
        }
        assert_eq!(calls(&s.m, b, "dx.op.waveActiveBallot"), [ballot]);
        assert!(
            s.m.blocks[b]
                .body
                .iter()
                .any(|&i| { matches!(s.m.insts[i as usize].op, Op::Store(_, v) if v == loaded) })
        );
    }

    #[test]
    fn group_id_broadcast_folds_but_a_potentially_mutable_buffer_does_not() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let i32t = s.t.i32;
        let ptr = s.m.global("out", i32t, 3);
        let zero = s.m.i32(0);
        let group = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        let n128 = s.m.i32(128);
        let x = s.m.bin(b, Bin::Mul, group, n128);
        let broadcast = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[x]);
        s.m.store(b, ptr, broadcast);
        let handle = s.root_uav_handle(0);
        let loaded = raw(&mut s, b, handle, x, false);
        let loaded = s.m.extract(b, loaded, 0);
        let broadcast = s.op(
            b,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[loaded],
        );
        s.m.store(b, ptr, broadcast);
        let one = s.m.i8(1);
        let four = s.m.i32(4);
        let undef = s.m.undef(i32t);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[handle, x, undef, zero, undef, undef, undef, one, four],
        );
        s.m.terminate(b, Term::Ret);
        s.m.optimise(FOLD | DEAD | IDIOMS);
        assert_eq!(calls(&s.m, b, "dx.op.waveReadLaneFirst.i32"), [broadcast]);
        assert!(
            s.m.blocks[b]
                .body
                .iter()
                .any(|&i| { matches!(s.m.insts[i as usize].op, Op::Store(_, v) if v == x) })
        );
    }

    #[test]
    fn quad_differences_keep_the_exact_pair_and_require_a_whole_pixel_quad() {
        for (pixel, whole, split) in [
            (true, true, false),
            (false, false, false),
            (true, false, false),
            (true, true, true),
        ] {
            let mut s = Shader::new(pixel);
            let b = s.entry;
            let p = s.m.global("out", s.t.f32, 3);
            let f = s.m.load(b, p);
            let x = s.m.cast(b, Cast::Bitcast, f, s.t.i32);
            let lanes = std::array::from_fn::<_, 4, _>(|lane| {
                let lane = s.m.i32(lane as u32);
                let r = s.op(
                    b,
                    "quadReadLaneAt.i32",
                    Attr::NoUnwind,
                    s.t.i32,
                    122,
                    &[x, lane],
                );
                s.m.cast(b, Cast::Bitcast, r, s.t.f32)
            });
            let body = if split {
                let next = s.m.new_block();
                s.m.terminate(b, Term::Br(next));
                next
            } else {
                b
            };
            if whole {
                s.m.mark_whole_quad(b);
                s.m.mark_whole_quad(body);
            }
            let pairs = [(1, 0, 85), (2, 0, 86), (3, 2, 85), (3, 1, 86), (0, 1, 0)];
            for (a, z, _) in pairs {
                let difference = s.m.bin(body, Bin::Sub, lanes[a], lanes[z]);
                s.m.store(body, p, difference);
            }
            s.m.terminate(body, Term::Ret);
            s.m.optimise(FOLD | DEAD | IDIOMS);
            let broadcast = calls(&s.m, body, "dx.op.quadReadLaneAt.f32");
            if !whole || split {
                assert!(broadcast.is_empty());
                continue;
            }
            assert_eq!(broadcast.len(), 4);
            for (&broadcast, (_, lane, der)) in broadcast.iter().zip(pairs) {
                let &[opcode, fine, pair_lane] =
                    s.m.call_args(broadcast, "dx.op.quadReadLaneAt.f32")
                        .unwrap()
                else {
                    panic!("expected quad read");
                };
                assert_eq!(s.m.int_value(opcode), Some(122));
                assert_eq!(s.m.int_value(pair_lane), Some(lane as i64));
                let &[opcode, input] = s.m.call_args(fine, "dx.op.unary.f32").unwrap() else {
                    panic!("expected derivative");
                };
                assert_eq!(s.m.int_value(opcode), Some(der));
                assert_eq!(input, f);
            }
        }
    }

    #[test]
    fn float_phi_removes_round_trip_bitcasts_and_preserves_integer_consumers() {
        for integer_use in [false, true] {
            let mut m = Module::default();
            let (float, i32t) = (m.float(), m.int(32));
            let entry = m.new_block();
            let above = m.new_block();
            let below = m.new_block();
            let join = m.new_block();
            let floats = m.global("floats", float, 3);
            let ints = m.global("ints", i32t, 3);
            let selector = m.load(entry, ints);
            let zero = m.i32(0);
            let selector = m.cmp(entry, pred::NE, selector, zero);
            m.terminate(entry, Term::CondBr(selector, above, below));
            let f = m.load(above, floats);
            let cast = m.cast(above, Cast::Bitcast, f, i32t);
            let nan = m.i32(0xffc0_0001);
            m.terminate(above, Term::Br(join));
            m.terminate(below, Term::Br(join));
            let p = m.phi(join, i32t);
            m.set_phi(p, vec![(cast, above), (nan, below)]);
            let widened = m.cast(join, Cast::Bitcast, p, float);
            m.store(join, floats, widened);
            if integer_use {
                m.store(join, ints, p);
            }
            m.terminate(join, Term::Ret);
            m.optimise(DEAD | IDIOMS);
            let Op::Phi(incoming) = instruction(&m, p) else {
                unreachable!()
            };
            if integer_use {
                assert_eq!(m.type_of(p), i32t);
                assert_eq!(incoming, &[(cast, above), (nan, below)]);
                assert!(m.blocks[above].body.iter().any(|&i| V::Inst(i) == cast));
                assert!(m.blocks[join].body.iter().any(|&i| V::Inst(i) == widened));
            } else {
                assert_eq!(m.type_of(p), float);
                assert_eq!(incoming[0], (f, above));
                assert_eq!(
                    m.f32_value(incoming[1].0).map(f32::to_bits),
                    Some(0xffc0_0001)
                );
                assert!(!m.blocks[above].body.iter().any(|&i| V::Inst(i) == cast));
                assert!(
                    matches!(m.insts[m.blocks[join].body[0] as usize].op, Op::Store(_, v) if v == p)
                );
            }
        }
    }

    #[test]
    fn float_join_cycles_preserve_exact_bits_and_propagate_integer_uses() {
        for integer_use in [false, true] {
            let mut m = Module::default();
            let (f32t, i32t) = (m.float(), m.int(32));
            let (entry, header, latch, exit) =
                (m.new_block(), m.new_block(), m.new_block(), m.new_block());
            let floats = m.global("floats", f32t, 3);
            let ints = m.global("ints", i32t, 3);
            let undef = m.undef(i32t);
            let neg_zero = m.i32(0x8000_0000);
            let zero = m.i32(0);
            let f = m.load(entry, floats);
            let bits = m.cast(entry, Cast::Bitcast, f, i32t);
            m.terminate(entry, Term::Br(header));
            let p = m.phi(header, i32t);
            let v = m.load(header, ints);
            let c = m.cmp(header, pred::NE, v, zero);
            m.terminate(header, Term::CondBr(c, latch, exit));
            let s = m.select(latch, c, p, neg_zero);
            let next = m.select(latch, c, s, undef);
            m.set_phi(p, vec![(bits, entry), (next, latch)]);
            if integer_use {
                m.store(latch, ints, s);
            }
            m.terminate(latch, Term::Br(header));
            let narrowed = m.cast(exit, Cast::Bitcast, p, f32t);
            m.store(exit, floats, narrowed);
            let store = V::Inst(*m.blocks[exit].body.last().unwrap());
            m.terminate(exit, Term::Ret);

            m.optimise(DEAD | IDIOMS);

            let expected = if integer_use { i32t } else { f32t };
            for joined in [p, s, next] {
                assert_eq!(m.type_of(joined), expected);
            }
            let Op::Phi(incoming) = instruction(&m, p) else {
                unreachable!()
            };
            let Op::Select(_, _, sign) = *instruction(&m, s) else {
                unreachable!()
            };
            let Op::Select(_, _, missing) = *instruction(&m, next) else {
                unreachable!()
            };
            assert_eq!(incoming[1], (next, latch));
            assert!(m.undef_value(missing));
            assert_eq!(m.type_of(missing), expected);
            if integer_use {
                assert_eq!(incoming[0], (bits, entry));
                assert_eq!(sign, neg_zero);
                assert!(matches!(instruction(&m, store), Op::Store(_, v) if *v == narrowed));
            } else {
                assert_eq!(incoming[0], (f, entry));
                assert_eq!(m.f32_value(sign).unwrap().to_bits(), 0x8000_0000);
                assert!(matches!(instruction(&m, store), Op::Store(_, v) if *v == p));
            }
        }
    }

    #[test]
    fn linear_block_merging_preserves_store_order_and_loop_phi_edges() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let (entry, preheader, header, latch, exit) = (
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
        );
        let ptr = m.global("memory", i32t, 3);
        let one = m.i32(1);
        let three = m.i32(3);
        let input = m.load(entry, ptr);
        m.store(entry, ptr, one);
        let first = V::Inst(*m.blocks[entry].body.last().unwrap());
        m.terminate(entry, Term::Br(preheader));
        let seed = m.phi(preheader, i32t);
        m.set_phi(seed, vec![(input, entry)]);
        m.store(preheader, ptr, seed);
        let second = V::Inst(*m.blocks[preheader].body.last().unwrap());
        m.terminate(preheader, Term::Br(header));
        let p = m.phi(header, i32t);
        let c = m.cmp(header, pred::NE, p, three);
        m.terminate(header, Term::CondBr(c, latch, exit));
        let next = m.bin(latch, Bin::Add, p, one);
        m.set_phi(p, vec![(seed, preheader), (next, latch)]);
        m.terminate(latch, Term::Br(header));
        m.terminate(exit, Term::Ret);

        m.merge_linear_blocks();

        assert_eq!(m.reached(), [true, false, true, true, true]);
        assert_eq!(
            m.blocks[entry]
                .body
                .iter()
                .copied()
                .map(V::Inst)
                .collect::<Vec<_>>(),
            [input, first, second]
        );
        assert!(matches!(instruction(&m, second), Op::Store(_, v) if *v == input));
        assert!(
            matches!(instruction(&m, p), Op::Phi(incoming) if incoming == &[(input, entry), (next, latch)])
        );
        assert!(matches!(m.blocks[entry].term, Some(Term::Br(to)) if to == header));
        assert!(
            matches!(m.blocks[header].term, Some(Term::CondBr(_, a, b)) if (a, b) == (latch, exit))
        );
    }

    #[test]
    fn bitfield_extract_folds_signed_unsigned_and_bounded_dynamic_offsets() {
        let mut m = Module::default();
        let b = m.new_block();
        let i32t = m.int(32);
        let ptr = m.global("input", i32t, 3);
        let v = m.load(b, ptr);
        let mask31 = m.i32(31);
        let offset = m.bin(b, Bin::And, v, mask31);
        let shifted = m.bin(b, Bin::LShr, v, offset);
        let noncontiguous = m.i32(0x1d);
        let mut cases = vec![(m.bin(b, Bin::And, shifted, noncontiguous), false)];
        for width in 1..=31 {
            let mask = m.i32((1u32 << width) - 1);
            cases.push((m.bin(b, Bin::And, mask, shifted), true));
        }
        let unbounded = m.bin(b, Bin::LShr, v, v);
        let rejected = m.bin(b, Bin::And, unbounded, mask31);
        for l in 1..=31 {
            let sh = m.i32(l);
            let left = m.bin(b, Bin::Shl, v, sh);
            for r in [l - 1, l, 31] {
                let sh = m.i32(r);
                for op in [Bin::AShr, Bin::LShr] {
                    cases.push((m.bin(b, op, left, sh), r >= l));
                }
            }
        }
        m.terminate(b, Term::Ret);
        let inputs = [
            0,
            1,
            0xfedc_ba98,
            0x8000_0000,
            0x7fff_ffff,
            0xffff_ffff,
            0x8000_0001,
        ];
        let expected: Vec<_> = cases
            .iter()
            .map(|&(v, _)| inputs.map(|x| eval_integer(&m, v, x)))
            .collect();

        m.optimise(IDIOMS);

        for ((v, folded), expected) in cases.into_iter().zip(expected) {
            assert_eq!(m.call_args(v, "dx.op.tertiary.i32").is_some(), folded);
            assert_eq!(inputs.map(|x| eval_integer(&m, v, x)), expected);
        }
        assert!(matches!(instruction(&m, rejected), Op::Bin(Bin::And, ..)));
    }

    fn raw(s: &mut Shader, b: usize, handle: V, address: V, float: bool) -> V {
        let unused = s.m.undef(s.t.i32);
        let one = s.m.i8(1);
        let four = s.m.i32(4);
        let (name, ret) = if float {
            ("rawBufferLoad.f32", s.t.res_ret)
        } else {
            (
                "rawBufferLoad.i32",
                s.m.ty(TypeDef::Struct(
                    Some("dx.types.ResRet.i32".into()),
                    vec![s.t.i32; 5],
                )),
            )
        };
        s.op(
            b,
            name,
            Attr::ReadOnly,
            ret,
            139,
            &[handle, address, unused, one, four],
        )
    }

    #[test]
    fn hoists_shared_table_reads_and_uniform_heap_handles_out_of_a_loop() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let preheader = s.m.new_block();
        let header = s.m.new_block();
        let left = s.m.new_block();
        let right = s.m.new_block();
        let latch = s.m.new_block();
        let exit = s.m.new_block();
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let two = s.m.i32(2);
        let five = s.m.i32(5);
        let offset = s.m.i32(64);
        let last = s.m.i32(SLOT_STRIDES_COUNT - 1);
        let udata = s.user_data_handle();
        let table = s.root_srv_handle(SLOT_TABLES);
        let shifts = s.root_srv_handle(SLOT_SHIFTS);
        let i = s.m.phi(header, s.t.i32);
        let condition = s.m.cmp(header, pred::IULT, i, two);
        let next = s.m.bin(latch, Bin::Add, i, one);
        s.m.set_phi(i, vec![(zero, preheader), (next, latch)]);
        s.m.terminate(entry, Term::Br(preheader));
        s.m.terminate(preheader, Term::Br(header));
        s.m.terminate(header, Term::CondBr(condition, left, right));
        s.m.terminate(left, Term::Br(latch));
        s.m.terminate(right, Term::Br(latch));
        let repeat = s.m.cmp(latch, pred::IULT, next, five);
        s.m.terminate(latch, Term::CondBr(repeat, header, exit));
        s.m.terminate(exit, Term::Ret);

        let mut reads = Vec::new();
        for b in [left, right] {
            let row = s.op(
                b,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                s.t.cbuf_ret,
                59,
                &[udata, zero],
            );
            let base = s.m.extract(b, row, 1);
            let at = s.m.bin(b, Bin::Add, base, offset);
            let slot = s.m.bin(b, Bin::LShr, at, five);
            let address = s.m.bin(b, Bin::Shl, slot, two);
            let slot = raw(&mut s, b, table, address, true);
            let word = s.m.extract(b, slot, 0);
            let index = s.m.cast(b, Cast::Bitcast, word, s.t.i32);
            let clamped = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[index, last]);
            let shift_address = s.m.bin(b, Bin::Shl, clamped, two);
            let shift = raw(&mut s, b, shifts, shift_address, true);
            let shift = s.m.extract(b, shift, 0);
            let shift = s.m.cast(b, Cast::Bitcast, shift, s.t.i32);
            let handle = s.heap_handle(b, index, false, false, (11, 0));
            reads.push(raw(&mut s, b, handle, shift, true));
            let varying = s.m.bin(b, Bin::Add, address, i);
            raw(&mut s, b, table, varying, true);
            s.heap_handle(b, i, false, false, (11, 0));
            s.heap_handle(b, index, false, true, (11, 0));
        }

        s.m.optimise(FIXED);

        let m = &s.m;
        assert_eq!(calls(m, preheader, "dx.op.cbufferLoadLegacy.i32").len(), 1);
        assert_eq!(calls(m, preheader, "dx.op.rawBufferLoad.f32").len(), 2);
        let heaps = calls(m, preheader, "dx.op.createHandleFromHeap");
        assert_eq!(heaps.len(), 1);
        let annotations = calls(m, preheader, "dx.op.annotateHandle");
        let annotations: Vec<_> = annotations
            .into_iter()
            .filter(|&a| m.call_args(a, "dx.op.annotateHandle").unwrap()[1] == heaps[0])
            .collect();
        assert_eq!(annotations.len(), 1);
        let first_read = m.call_args(reads[0], "dx.op.rawBufferLoad.f32").unwrap();
        let second_read = m.call_args(reads[1], "dx.op.rawBufferLoad.f32").unwrap();
        assert_eq!(first_read[1], annotations[0]);
        assert_eq!(second_read[1], annotations[0]);
        let shift_load = |args: &[V]| {
            let (address, _) = m.umin_limit(instruction(m, args[2])).unwrap();
            let Op::Cast(Cast::Bitcast, shift) = *instruction(m, address) else {
                panic!("expected a bitcast from the shift table");
            };
            let Op::Extract(load, 0) = *instruction(m, shift) else {
                panic!("expected the shift table's first component");
            };
            load
        };
        assert_eq!(shift_load(first_read), shift_load(second_read));
        for b in [left, right] {
            assert_eq!(calls(m, b, "dx.op.rawBufferLoad.f32").len(), 2);
            assert_eq!(calls(m, b, "dx.op.createHandleFromHeap").len(), 2);
        }
    }

    #[test]
    fn coalesces_two_three_and_four_raw_dwords_with_original_extracts() {
        for float in [false, true] {
            for width in 2..=4 {
                let mut s = Shader::new(false);
                let b = s.entry;
                let handle = s.root_srv_handle(3);
                let ptr = s.m.global("offset", s.t.i32, 3);
                let at = s.m.load(b, ptr);
                let bound = s.m.i32(0xfffc);
                let base = s.m.bin(b, Bin::And, at, bound);
                let mut reads = Vec::new();
                let mut extracts = Vec::new();
                for n in 0..width {
                    let delta = s.m.i32(4 * n);
                    let at = if n == 0 {
                        base
                    } else {
                        s.m.bin(b, Bin::Add, base, delta)
                    };
                    let read = raw(&mut s, b, handle, at, float);
                    reads.push(read);
                    extracts.push(s.m.extract(b, read, 0));
                }
                s.m.terminate(b, Term::Ret);

                s.m.optimise(LOADS);

                let name = if float {
                    "dx.op.rawBufferLoad.f32"
                } else {
                    "dx.op.rawBufferLoad.i32"
                };
                assert_eq!(calls(&s.m, b, name), [reads[0]]);
                let mask = s.m.call_args(reads[0], name).unwrap()[4];
                assert_eq!(s.m.int_k(mask), Some((8, (1 << width) - 1)));
                for (n, v) in extracts.into_iter().enumerate() {
                    assert!(matches!(instruction(&s.m, v), Op::Extract(r, lane)
                        if *r == reads[0] && *lane == n as u32));
                }
            }
        }
    }

    #[test]
    fn raw_widening_accepts_or_offsets_only_when_they_cannot_overlap() {
        for aligned in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let handle = s.root_srv_handle(3);
            let ptr = s.m.global("offset", s.t.i32, 3);
            let at = s.m.load(b, ptr);
            let bound = s.m.i32(if aligned { 0xfff0 } else { 0xfff8 });
            let base = s.m.bin(b, Bin::And, at, bound);
            let four = s.m.i32(4);
            let eight = s.m.i32(8);
            let twelve = s.m.i32(12);
            let b4 = s.m.bin(b, Bin::Add, base, four);
            let b8 = s.m.bin(b, Bin::Or, eight, base);
            let b12 = s.m.bin(b, Bin::Or, base, twelve);
            let first = raw(&mut s, b, handle, base, false);
            let second = raw(&mut s, b, handle, b4, false);
            let third = raw(&mut s, b, handle, b8, false);
            let fourth = raw(&mut s, b, handle, b12, false);
            let value = s.m.extract(b, fourth, 0);
            s.m.terminate(b, Term::Ret);

            s.m.optimise(LOADS);

            let name = "dx.op.rawBufferLoad.i32";
            let (remaining, mask, read, lane) = if aligned {
                (vec![first], 15, first, 3)
            } else {
                (vec![first, third, fourth], 3, fourth, 0)
            };
            assert!(!remaining.contains(&second));
            assert_eq!(calls(&s.m, b, name), remaining);
            assert_eq!(
                s.m.int_k(s.m.call_args(first, name).unwrap()[4]),
                Some((8, mask))
            );
            assert!(
                matches!(instruction(&s.m, value), Op::Extract(r, n) if (*r, *n) == (read, lane))
            );
        }
    }

    #[test]
    fn raw_widening_can_continue_through_a_linear_edge_until_a_barrier() {
        for barrier in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let next = s.m.new_block();
            let handle = s.root_srv_handle(3);
            let zero = s.m.i32(0);
            let four = s.m.i32(4);
            let first = raw(&mut s, b, handle, zero, false);
            s.m.terminate(b, Term::Br(next));
            if barrier {
                s.op(next, "barrier", Attr::NoDuplicate, s.t.void, 80, &[four]);
            }
            let second = raw(&mut s, next, handle, four, false);
            let a = s.m.extract(next, first, 0);
            let z = s.m.extract(next, second, 0);
            let sum = s.m.bin(next, Bin::Add, a, z);
            let ptr = s.m.global("output", s.t.i32, 3);
            s.m.store(next, ptr, sum);
            s.m.terminate(next, Term::Ret);

            s.m.optimise(FOLD | DEAD | LOADS);

            assert!(!s.m.reached()[next]);
            let expected = if barrier { vec![first, second] } else { vec![first] };
            assert_eq!(calls(&s.m, b, "dx.op.rawBufferLoad.i32"), expected);
            let component = if barrier { (second, 0) } else { (first, 1) };
            assert!(matches!(instruction(&s.m, z), Op::Extract(r, n) if (*r, *n) == component));
        }
    }

    #[test]
    fn joins_adjacent_masked_reads_and_offsets_each_extract() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let handle = s.root_srv_handle(3);
        let zero = s.m.i32(0);
        let eight = s.m.i32(8);
        let mask2 = s.m.i8(3);
        let reads = [
            raw(&mut s, b, handle, zero, false),
            raw(&mut s, b, handle, eight, false),
        ];
        let mut extracts = Vec::new();
        for read in reads {
            let V::Inst(i) = read else { unreachable!() };
            let Op::Call(_, args) = &mut s.m.insts[i as usize].op else {
                unreachable!()
            };
            args[4] = mask2;
            extracts.push(s.m.extract(b, read, 0));
            extracts.push(s.m.extract(b, read, 1));
        }
        s.m.terminate(b, Term::Ret);

        s.m.optimise(LOADS);

        let name = "dx.op.rawBufferLoad.i32";
        assert_eq!(calls(&s.m, b, name), [reads[0]]);
        assert_eq!(
            s.m.int_k(s.m.call_args(reads[0], name).unwrap()[4]),
            Some((8, 15))
        );
        for (lane, v) in extracts.into_iter().enumerate() {
            assert!(matches!(instruction(&s.m, v), Op::Extract(r, n)
                if *r == reads[0] && *n == lane as u32));
        }
    }

    #[test]
    fn late_reuse_requires_a_dominating_immutable_load() {
        for (dominating, immutable, enabled) in [
            (true, true, true),
            (true, true, false),
            (true, false, true),
            (false, true, true),
        ] {
            let mut s = Shader::new(false);
            let entry = s.entry;
            let left = s.m.new_block();
            let right = s.m.new_block();
            let first_block = if dominating { entry } else { left };
            let handle = s.root_srv_handle(if immutable { SLOT_TABLES } else { 3 });
            let ptr = s.m.global("varying", s.t.i32, 3);
            let i = s.m.load(entry, ptr);
            let bound = s.m.i32(252);
            let at = s.m.bin(entry, Bin::And, i, bound);
            let four = s.m.i32(4);
            let next = s.m.bin(entry, Bin::Add, at, four);
            let zero = s.m.i32(0);
            let cond = s.m.cmp(entry, pred::NE, i, zero);
            let first = raw(&mut s, first_block, handle, at, false);
            let mask2 = s.m.i8(3);
            let V::Inst(first_id) = first else { unreachable!() };
            let Op::Call(_, args) = &mut s.m.insts[first_id as usize].op else {
                unreachable!()
            };
            args[4] = mask2;
            let value = s.m.extract(first_block, first, 0);
            // The table stays immutable even with a store through an
            // arbitrary UAV. An ordinary raw resource may alias it.
            let uav = s.root_uav_handle(3);
            let mask1 = s.m.i8(1);
            let undef = s.m.undef(s.t.i32);
            s.op(
                first_block,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[uav, at, undef, value, undef, undef, undef, mask1, four],
            );
            s.m.terminate(entry, Term::CondBr(cond, left, right));
            s.m.terminate(left, Term::Ret);
            let a = raw(&mut s, right, handle, at, false);
            let b = raw(&mut s, right, handle, next, false);
            let x = s.m.extract(right, a, 0);
            let y = s.m.extract(right, b, 0);
            s.m.store(right, ptr, x);
            s.m.store(right, ptr, y);
            s.m.terminate(right, Term::Ret);

            let extra = if enabled { GUARDS } else { 0 };
            s.m.optimise(DEAD | FIXED | LOADS | REUSE | extra);

            let name = "dx.op.rawBufferLoad.i32";
            assert_eq!(calls(&s.m, first_block, name), [first]);
            if dominating && immutable && enabled {
                assert!(calls(&s.m, right, name).is_empty());
                assert!(matches!(instruction(&s.m, y), Op::Extract(r, 1) if *r == first));
            } else {
                assert_eq!(calls(&s.m, right, name), [a]);
                assert!(matches!(instruction(&s.m, y), Op::Extract(r, 1) if *r == a));
            }
        }
    }

    #[test]
    fn raw_coalescing_respects_stores_atomics_barriers_and_status() {
        for hazard in 0..5 {
            let mut s = Shader::new(false);
            let b = s.entry;
            let index = s.m.i32(0);
            let four = s.m.i32(4);
            let undef = s.m.undef(s.t.i32);
            let mask1 = s.m.i8(1);
            let handle = s.heap_handle(b, index, false, false, (11 | 0x1000, 0));
            let first = raw(&mut s, b, handle, index, true);
            s.m.extract(b, first, 0);
            match hazard {
                0 => {
                    let voidt = s.t.void;
                    s.op(
                        b,
                        "rawBufferStore.i32",
                        Attr::NoUnwind,
                        voidt,
                        140,
                        &[handle, index, undef, four, undef, undef, undef, mask1, four],
                    );
                }
                1 => {
                    let i32t = s.t.i32;
                    let op_add = s.m.i32(0);
                    s.op(
                        b,
                        "atomicBinOp.i32",
                        Attr::NoUnwind,
                        i32t,
                        78,
                        &[handle, op_add, index, undef, undef, four],
                    );
                }
                2 => {
                    s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[four]);
                }
                3 => {
                    s.m.extract(b, first, 4);
                }
                _ => {
                    s.m.extract(b, first, 1);
                }
            }
            let second = raw(&mut s, b, handle, four, true);
            s.m.extract(b, second, 0);
            s.m.terminate(b, Term::Ret);

            s.m.optimise(LOADS);

            assert_eq!(calls(&s.m, b, "dx.op.rawBufferLoad.f32"), [first, second]);
        }
    }

    #[test]
    fn raw_coalescing_does_not_assume_wrapping_or_saturating_adds_are_affine() {
        for bound in [u32::MAX - 3, 0x7fff_fffc] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let handle = s.root_srv_handle(3);
            let ptr = s.m.global("offset", s.t.i32, 3);
            let at = s.m.load(b, ptr);
            let bound = s.m.i32(bound);
            let base = s.m.bin(b, Bin::And, at, bound);
            let four = s.m.i32(4);
            let address = s.m.bin(b, Bin::Add, base, four);
            let a = raw(&mut s, b, handle, base, true);
            let c = raw(&mut s, b, handle, address, true);
            s.m.terminate(b, Term::Ret);

            s.m.optimise(LOADS);

            assert_eq!(calls(&s.m, b, "dx.op.rawBufferLoad.f32"), [a, c]);
        }
    }

    #[test]
    fn coalesces_guarded_offsets_from_tagged_heap_entries_and_view_shifts() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let table = s.root_srv_handle(SLOT_TABLES);
        let shifts = s.root_srv_handle(SLOT_SHIFTS);
        let zero = s.m.i32(0);
        let two = s.m.i32(2);
        let four = s.m.i32(4);
        let top = s.m.i32(31);
        let last = s.m.i32(SLOT_STRIDES_COUNT - 1);
        let read = raw(&mut s, b, table, zero, true);
        let word = s.m.extract(b, read, 0);
        let word = s.m.cast(b, Cast::Bitcast, word, s.t.i32);
        let tag = s.m.bin(b, Bin::LShr, word, top);
        let in_heap = s.m.cmp(b, pred::NE, tag, zero);
        let heap_offset = s.m.bin(b, Bin::Shl, word, four);
        let index = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[word, last]);
        let address = s.m.bin(b, Bin::Shl, index, two);
        let shift = raw(&mut s, b, shifts, address, true);
        let bias = s.m.extract(b, shift, 0);
        let bias = s.m.cast(b, Cast::Bitcast, bias, s.t.i32);
        let base = s.m.select(b, in_heap, heap_offset, bias);
        let handle = s.heap_handle(b, word, false, false, (11, 0));
        let ptr = s.m.global("offset", s.t.i32, 3);
        let dynamic = s.m.load(b, ptr);
        let mask = s.m.i32(0x7ffc);
        let dynamic = s.m.bin(b, Bin::And, dynamic, mask);
        let mut loads = Vec::new();
        for k in [4, 8, 12, 16] {
            let delta = s.m.i32(k);
            let off = s.m.bin(b, Bin::Add, dynamic, delta);
            let sum = if k == 8 {
                s.m.bin(b, Bin::Add, off, base)
            } else {
                s.m.bin(b, Bin::Add, base, off)
            };
            let wrapped = s.m.cmp(b, pred::IULT, sum, base);
            let guarded = s.m.select(b, wrapped, off, sum);
            let load = raw(&mut s, b, handle, guarded, true);
            loads.push(load);
            s.m.extract(b, load, 0);
        }
        s.m.terminate(b, Term::Ret);

        s.m.optimise(LOADS);

        let name = "dx.op.rawBufferLoad.f32";
        assert_eq!(calls(&s.m, b, name), [read, shift, loads[0]]);
        assert_eq!(
            s.m.int_k(s.m.call_args(loads[0], name).unwrap()[4]),
            Some((8, 15))
        );
    }

    #[test]
    fn proves_overflow_guards_with_bounded_phi_and_variable_arithmetic() {
        let mut m = Module::default();
        let entry = m.new_block();
        let left = m.new_block();
        let right = m.new_block();
        let join = m.new_block();
        let ty = m.int(32);
        let ptr = m.global("offsets", ty, 3);
        let x = m.load(entry, ptr);
        let y = m.load(entry, ptr);
        let limit = m.i32(15);
        let zero = m.i32(0);
        let flag = m.i32(32);
        let cond = m.cmp(entry, pred::NE, x, zero);
        m.terminate(entry, Term::CondBr(cond, left, right));
        let small = m.bin(left, Bin::And, x, limit);
        let bounded_or = m.bin(left, Bin::Or, small, flag);
        let other = m.bin(right, Bin::And, y, limit);
        m.terminate(left, Term::Br(join));
        m.terminate(right, Term::Br(join));
        let phi = m.phi(join, ty);
        m.set_phi(phi, vec![(bounded_or, left), (other, right)]);
        let ambiguous = m.phi(join, ty);
        m.set_phi(ambiguous, vec![(bounded_or, left), (y, right)]);
        let bound = m.bin(join, Bin::And, y, limit);
        let product = m.bin(join, Bin::Mul, phi, bound);
        let safe = m.bin(join, Bin::Add, product, phi);
        let unsafe_sum = m.bin(join, Bin::Add, ambiguous, bound);
        let high = m.i32(u32::MAX - 15);
        let at_limit = m.bin(join, Bin::Add, high, bound);
        let false_value = m.bool(false);
        for (sum, base, expected) in [
            (safe, phi, Some(false_value)),
            (safe, product, Some(false_value)),
            (safe, bound, None),
            (unsafe_sum, bound, None),
            (at_limit, bound, Some(false_value)),
        ] {
            let V::Inst(compare) = m.cmp(join, pred::IULT, sum, base) else {
                unreachable!()
            };
            assert_eq!(m.simplify_integer(compare, &mut false), expected);
        }
    }

    #[test]
    fn preserves_overflow_fallback_only_when_it_can_change_the_address() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let ptr = s.m.global("offset", s.t.i32, 3);
        let x = s.m.load(b, ptr);
        let mask = s.m.i32(255);
        let clipped = s.m.bin(b, Bin::And, x, mask);
        let bias = s.m.i32(12);
        let checked = s.m.bin(b, Bin::Add, clipped, bias);
        let unchecked = s.m.bin(b, Bin::Add, x, bias);
        let safe = s.op(
            b,
            "binary.i32",
            Attr::ReadNone,
            s.t.i32,
            39,
            &[clipped, checked],
        );
        let unsafe_addr = s.op(
            b,
            "binary.i32",
            Attr::ReadNone,
            s.t.i32,
            39,
            &[x, unchecked],
        );
        s.m.store(b, ptr, safe);
        s.m.store(b, ptr, unsafe_addr);
        s.m.terminate(b, Term::Ret);

        s.m.optimise(INT_RANGE | DEAD);

        let stores: Vec<_> = s.m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match s.m.insts[i as usize].op {
                Op::Store(_, v) => Some(v),
                _ => None,
            })
            .collect();
        assert_eq!(stores, [checked, unsafe_addr]);
    }

    #[test]
    fn removes_alignment_masks_only_from_aligned_offsets() {
        let mut m = Module::default();
        let b = m.new_block();
        let ty = m.int(32);
        let ptr = m.global("address", ty, 3);
        let x = m.load(b, ptr);
        let four = m.i32(4);
        let twelve = m.i32(12);
        let mask = m.i32(!3);
        let base = m.bin(b, Bin::Shl, x, four);
        let aligned = m.bin(b, Bin::Add, base, twelve);
        let unknown = m.bin(b, Bin::Add, x, twelve);
        let a = m.bin(b, Bin::And, aligned, mask);
        let u = m.bin(b, Bin::And, unknown, mask);
        m.store(b, ptr, a);
        m.store(b, ptr, u);
        m.terminate(b, Term::Ret);

        m.optimise(INT_RANGE | DEAD);

        assert_eq!(m.blocks[b].body.len(), 7);
        assert!(
            m.blocks[b]
                .body
                .iter()
                .any(|&i| { matches!(m.insts[i as usize].op, Op::Store(_, v) if v == aligned) })
        );
        assert!(matches!(instruction(&m, u), Op::Bin(Bin::And, v, _) if *v == unknown));
    }

    #[test]
    fn removes_descriptor_clamps_and_masks_that_cannot_change_the_address() {
        let mut m = Module::default();
        let b = m.new_block();
        let t = m.int(32);
        let f_ty = m.func_ty(t, vec![t; 3]);
        let umin = m.function("dx.op.binary.i32", f_ty, Some(Attr::ReadNone), false);
        let ptr = m.global("address", t, 3);
        let x = m.load(b, ptr);
        let opcode = m.i32(40);
        let tight = m.i32(606_782);
        let loose = m.i32(999_999);
        let five = m.i32(5);
        let two = m.i32(2);
        let max_byte = m.i32(2_147_483_584);
        let index = m.bin(b, Bin::LShr, x, five);
        let byte = m.bin(b, Bin::Shl, index, two);
        let redundant_byte_clamp = m.call(b, umin, vec![opcode, byte, max_byte]);
        let loose_clamp = m.call(b, umin, vec![opcode, index, loose]);
        let tight_clamp = m.call(b, umin, vec![opcode, tight, loose_clamp]);
        let redundant_slot_clamp = m.call(b, umin, vec![opcode, tight_clamp, loose]);
        let bounded = m.bin(b, Bin::Shl, redundant_slot_clamp, two);
        let all_possible_bits = m.i32(0x3f_ffff);
        let redundant_mask = m.bin(b, Bin::And, bounded, all_possible_bits);
        m.store(b, ptr, redundant_byte_clamp);
        m.store(b, ptr, redundant_mask);
        m.terminate(b, Term::Ret);

        m.optimise(INT_RANGE | DEAD);

        assert!(
            matches!(instruction(&m, tight_clamp), Op::Call(_, args) if args == &[opcode, tight, index])
        );
        assert!(matches!(instruction(&m, bounded), Op::Bin(Bin::Shl, v, _) if *v == tight_clamp));
        let stores: Vec<_> = m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match m.insts[i as usize].op {
                Op::Store(_, v) => Some(v),
                _ => None,
            })
            .collect();
        assert_eq!(stores, [byte, bounded]);
        assert_eq!(m.blocks[b].body.len(), 7);
    }

    #[test]
    fn keeps_bounds_that_can_change_a_value_and_handles_wrapping_arithmetic() {
        let mut m = Module::default();
        let b = m.new_block();
        let t = m.int(32);
        let f_ty = m.func_ty(t, vec![t; 3]);
        let binary = m.function("dx.op.binary.i32", f_ty, Some(Attr::ReadNone), false);
        let ptr = m.global("address", t, 3);
        let x = m.load(b, ptr);
        let umin = m.i32(40);
        let umax = m.i32(39);
        let limit = m.i32(255);
        let mask_with_hole = m.i32(253);
        let upper = m.i32(1 << 31);
        let two = m.i32(2);
        let addend = m.i32(u32::MAX - 127);
        let clipped = m.bin(b, Bin::And, x, limit);
        let wrapping = m.bin(b, Bin::Add, clipped, addend);
        let clamp = m.call(b, binary, vec![umin, wrapping, limit]);
        let product = m.bin(b, Bin::Mul, clipped, upper);
        let product_clamp = m.call(b, binary, vec![umin, product, limit]);
        let unbounded = m.call(b, binary, vec![umax, clipped, upper]);
        let max_clamp = m.call(b, binary, vec![umin, unbounded, limit]);
        let mask = m.bin(b, Bin::And, clipped, mask_with_hole);
        let nonwrapping = m.bin(b, Bin::Mul, clipped, two);
        let exact_limit = m.i32(510);
        let redundant = m.call(b, binary, vec![umin, nonwrapping, exact_limit]);
        let constant_min = m.call(b, binary, vec![umin, exact_limit, limit]);

        for v in [clamp, product_clamp, max_clamp, mask] {
            let V::Inst(i) = v else { unreachable!() };
            let mut changed = false;
            assert_eq!(m.simplify_integer(i, &mut changed), None);
            assert!(!changed);
        }
        for (v, expected) in [(redundant, nonwrapping), (constant_min, limit)] {
            let V::Inst(i) = v else { unreachable!() };
            let mut changed = false;
            assert_eq!(m.simplify_integer(i, &mut changed), Some(expected));
            assert!(!changed);
        }
    }

    #[test]
    fn drops_unused_intrinsic_declaration_with_integer_folding_alone() {
        let mut m = Module::default();
        let b = m.new_block();
        let t = m.int(32);
        let ty = m.func_ty(t, vec![t; 3]);
        let umin = m.function("dx.op.binary.i32", ty, Some(Attr::ReadNone), false);
        let opcode = m.i32(40);
        let zero = m.i32(0);
        let one = m.i32(1);
        m.call(b, umin, vec![opcode, one, zero]);
        m.terminate(b, Term::Ret);

        m.optimise(INT_RANGE);

        assert!(m.blocks[b].body.is_empty());
        assert!(m.funcs.is_empty());
    }

    #[test]
    fn composes_integer_casts_without_changing_sign_bits() {
        let mut m = Module::default();
        let b = m.new_block();
        let t8 = m.int(8);
        let t16 = m.int(16);
        let t32 = m.int(32);
        let t64 = m.int(64);
        let ptr = m.global("word", t16, 3);
        let x = m.load(b, ptr);
        let zext = m.cast(b, Cast::ZExt, x, t32);
        let sext = m.cast(b, Cast::SExt, x, t32);
        let tests = [
            (m.cast(b, Cast::SExt, zext, t64), Cast::ZExt, x),
            (m.cast(b, Cast::ZExt, zext, t64), Cast::ZExt, x),
            (m.cast(b, Cast::SExt, sext, t64), Cast::SExt, x),
            (m.cast(b, Cast::ZExt, sext, t64), Cast::ZExt, sext),
            (m.cast(b, Cast::Trunc, sext, t8), Cast::Trunc, x),
        ];
        let wide = m.cast(b, Cast::SExt, x, t64);
        let narrower = m.cast(b, Cast::Trunc, wide, t32);
        let original = m.cast(b, Cast::Trunc, wide, t16);
        m.store(b, ptr, original);
        m.terminate(b, Term::Ret);

        m.optimise(INT_RANGE);

        for (result, cast, operand) in tests.into_iter().chain([(narrower, Cast::SExt, x)]) {
            assert!(
                matches!(instruction(&m, result), Op::Cast(c, v) if *c == cast && *v == operand)
            );
        }
        let last = *m.blocks[b].body.last().unwrap();
        assert!(matches!(m.insts[last as usize].op, Op::Store(_, v) if v == x));
    }

    #[test]
    fn fast_fp_folds_identities_fmad_and_legacy_f16_mask() {
        let mut m = Module::default();
        m.set_fast_fp(true);
        let b = m.new_block();
        let f32t = m.float();
        let i32t = m.int(32);
        let ptr_f = m.global("x", f32t, 3);
        let x = m.load(b, ptr_f);
        let zero = m.f32(0.0f32.to_bits());
        let one = m.f32(1.0f32.to_bits());
        let two = m.f32(2.0f32.to_bits());
        let four = m.f32(4.0f32.to_bits());

        // Identities & constant folding
        let add0 = m.bin(b, Bin::Add, x, zero);
        let mul1 = m.bin(b, Bin::Mul, add0, one);
        let div4 = m.bin(b, Bin::SDiv, mul1, four);
        let kfold = m.bin(b, Bin::Mul, two, four);
        // FMad(x, 1.0, kfold) -> Add(x, 8.0)
        let fmad_ty = m.func_ty(f32t, vec![i32t, f32t, f32t, f32t]);
        let fmad_fn = m.function("dx.op.tertiary.f32", fmad_ty, Some(Attr::ReadNone), false);
        let op46 = m.i32(46);
        let fmad_id = m.call(b, fmad_fn, vec![op46, div4, one, kfold]);
        // legacyF32ToF16(f) & 0xFFFF -> legacyF32ToF16(f)
        let f16_ty = m.func_ty(i32t, vec![i32t, f32t]);
        let f16_fn = m.function("dx.op.legacyF32ToF16", f16_ty, Some(Attr::ReadNone), false);
        let op130 = m.i32(130);
        let h = m.call(b, f16_fn, vec![op130, fmad_id]);
        let mask16 = m.i32(0xFFFF);
        let masked = m.bin(b, Bin::And, h, mask16);
        let ptr_i = m.global("out", i32t, 3);
        m.store(b, ptr_f, div4);
        m.store(b, ptr_i, masked);
        m.terminate(b, Term::Ret);

        m.optimise(DEAD | FOLD | REUSE | INT_RANGE);

        // div4 became Mul(x, 0.25), fmad_id became Add(div4, 8.0), masked became h
        assert!(matches!(
            instruction(&m, div4),
            Op::Bin(Bin::Mul, a, c) if *a == x && m.f32_value(*c) == Some(0.25)
        ));
        assert!(matches!(
            instruction(&m, fmad_id),
            Op::Bin(Bin::Add, a, c) if *a == div4 && m.f32_value(*c) == Some(8.0)
        ));
        let last = *m.blocks[b].body.last().unwrap();
        assert!(matches!(m.insts[last as usize].op, Op::Store(_, v) if v == h));
        assert!(m.funcs.iter().all(|f| f.name != "dx.op.tertiary.f32"));
    }

    #[test]
    fn retypes_selects_without_fast_math_or_changing_constant_bits() {
        let mut m = Module::default();
        let b = m.new_block();
        let f32t = m.float();
        let i32t = m.int(32);
        let fptr = m.global("floats", f32t, 3);
        let iptr = m.global("ints", i32t, 3);
        let x = m.load(b, fptr);
        let y = m.load(b, fptr);
        let z = m.load(b, iptr);
        let zero = m.i32(0);
        let cond = m.cmp(b, pred::NE, z, zero);
        let xi = m.cast(b, Cast::Bitcast, x, i32t);
        let yi = m.cast(b, Cast::Bitcast, y, i32t);
        let zf = m.cast(b, Cast::Bitcast, z, f32t);
        let both_bits = m.select(b, cond, xi, yi);
        let both = m.cast(b, Cast::Bitcast, both_bits, f32t);
        let signed_zero = m.i32(0x8000_0000);
        let mixed_bits = m.select(b, cond, signed_zero, yi);
        let mixed = m.cast(b, Cast::Bitcast, mixed_bits, f32t);
        let payload = m.f32(0x7fc0_1234);
        let floats = m.select(b, cond, zf, payload);
        let reversed = m.cast(b, Cast::Bitcast, floats, i32t);
        m.store(b, fptr, both);
        m.store(b, fptr, mixed);
        m.store(b, iptr, reversed);
        m.terminate(b, Term::Ret);

        m.optimise(FOLD | DEAD);

        assert!(
            matches!(instruction(&m, both), Op::Select(c, a, b) if (*c, *a, *b) == (cond, x, y))
        );
        assert!(matches!(instruction(&m, mixed), Op::Select(c, a, b)
            if *c == cond && *b == y && m.f32_value(*a).unwrap().to_bits() == 0x8000_0000));
        assert!(matches!(instruction(&m, reversed), Op::Select(c, a, b)
            if *c == cond && *a == z && m.int_k(*b) == Some((32, 0x7fc0_1234))));
        assert!(
            m.blocks[b]
                .body
                .iter()
                .all(|&i| !matches!(m.insts[i as usize].op, Op::Cast(..)))
        );
    }

    #[test]
    fn fast_float_peep_holes_keep_strict_operations_and_nontrivial_clamps() {
        for fast in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            s.m.set_fast_fp(fast);
            let ty = s.t.f32;
            let ptr = s.m.global("values", ty, 3);
            let x = s.m.load(b, ptr);
            let zero = s.m.f32(0);
            let negative_zero = s.m.f32(0x8000_0000);
            let negative = s.m.f32((-2f32).to_bits());
            let half = s.m.f32(0.5f32.to_bits());
            let one = s.m.f32(1f32.to_bits());
            let two = s.m.f32(2f32.to_bits());
            let neg = s.m.bin(b, Bin::Sub, negative_zero, x);
            let twice = s.m.bin(b, Bin::Sub, zero, neg);
            let abs = s.op(b, "unary.f32", Attr::ReadNone, ty, 6, &[neg]);
            let abs2 = s.op(b, "unary.f32", Attr::ReadNone, ty, 6, &[abs]);
            let lower = s.op(b, "binary.f32", Attr::ReadNone, ty, 35, &[zero, x]);
            let sat = s.op(b, "unary.f32", Attr::ReadNone, ty, 7, &[lower]);
            let max_zero = s.op(b, "binary.f32", Attr::ReadNone, ty, 35, &[sat, zero]);
            let max_negative = s.op(b, "binary.f32", Attr::ReadNone, ty, 35, &[negative, sat]);
            let min_one = s.op(b, "binary.f32", Attr::ReadNone, ty, 36, &[sat, one]);
            let min_two = s.op(b, "binary.f32", Attr::ReadNone, ty, 36, &[two, sat]);
            let min_half = s.op(b, "binary.f32", Attr::ReadNone, ty, 36, &[sat, half]);
            let original = [
                twice,
                abs2,
                max_zero,
                max_negative,
                min_one,
                min_two,
                min_half,
            ];
            for v in original {
                s.m.store(b, ptr, v);
            }
            s.m.terminate(b, Term::Ret);

            s.m.optimise(FOLD | DEAD);

            let stores: Vec<_> = s.m.blocks[b]
                .body
                .iter()
                .filter_map(|&i| match s.m.insts[i as usize].op {
                    Op::Store(_, v) => Some(v),
                    _ => None,
                })
                .collect();
            if fast {
                assert_eq!(stores, [x, abs, sat, sat, sat, sat, min_half]);
                assert_eq!(s.m.unary_float_arg(abs, 6), Some(x));
                assert_eq!(s.m.unary_float_arg(sat, 7), Some(x));
            } else {
                assert_eq!(stores, original);
                assert_eq!(s.m.unary_float_arg(abs, 6), Some(neg));
                assert_eq!(s.m.unary_float_arg(sat, 7), Some(lower));
            }
        }
    }

    #[test]
    fn fast_fp_preserves_unfused_mul_add_for_depth_invariance() {
        for fast in [false, true] {
            let mut m = Module::default();
            let b = m.new_block();
            let next = m.new_block();
            m.set_fast_fp(fast);
            let ty = m.float();
            let ptr = m.global("args", ty, 3);
            let [x, y, z] = std::array::from_fn(|_| m.load(b, ptr));
            let single = m.bin(b, Bin::Mul, x, y);
            let shared = m.bin(b, Bin::Mul, y, z);
            let across = m.bin(b, Bin::Mul, z, x);
            let sum = m.bin(b, Bin::Add, z, single);
            let shared_sum = m.bin(b, Bin::Add, x, shared);
            m.store(b, ptr, sum);
            m.store(b, ptr, shared_sum);
            m.store(b, ptr, shared);
            m.terminate(b, Term::Br(next));
            let across_sum = m.bin(next, Bin::Add, across, y);
            m.store(next, ptr, across_sum);
            m.terminate(next, Term::Ret);

            m.optimise(FOLD | DEAD);

            // Never contract `fmul` + `fadd` into `FMad`, even under `fast_fp`, so
            // single-use depth pre-pass products match multi-use G-buffer products bit-for-bit.
            for v in [sum, shared_sum, across_sum] {
                assert!(matches!(instruction(&m, v), Op::Bin(Bin::Add, ..)));
            }
            assert!(m.funcs.iter().all(|f| f.name != "dx.op.tertiary.f32"));
        }
    }

    #[test]
    fn inst_set_backward_shift_matches_hashmap_across_stress_ops() {
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        enum RefKey {
            Bin(u8, V, V),
            Cast(u8, Ty, V),
            Cmp(u8, V, V),
            Select(V, V, V),
            Extract(V, u32),
            Call(u32, Vec<V>),
            Gep(Ty, V, Vec<V>),
            Load(V),
        }

        let types = vec![TypeDef::Int(32), TypeDef::Float, TypeDef::Int(1)];
        let (i32t, f32t, i1t) = (Ty(0), Ty(1), Ty(2));
        let funcs = vec![
            Func { name: "dx.op.unary.i32".into(), ty: i32t, attr: None, body: false },
            Func { name: "dx.op.other.i32".into(), ty: i32t, attr: None, body: false },
            Func { name: "dx.op.helper.i32".into(), ty: i32t, attr: None, body: false },
        ];
        let consts = vec![(i32t, Const::Int(0)); 6];

        let ref_key = |insts: &[Inst], i: u32| -> Option<RefKey> {
            let inst = &insts[i as usize];
            Some(match &inst.op {
                Op::Bin(op, a, b) => {
                    let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                        && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
                    let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
                    RefKey::Bin(*op as u8, a, b)
                }
                Op::Cast(op, v) => RefKey::Cast(*op as u8, inst.ty, *v),
                Op::Cmp(p, a, b) => RefKey::Cmp(*p, *a, *b),
                Op::Select(c, t, f) => RefKey::Select(*c, *t, *f),
                Op::Extract(a, n) => RefKey::Extract(*a, *n),
                Op::Call(f, args) => RefKey::Call(*f, args.clone()),
                Op::Gep(ty, p, idx) => RefKey::Gep(*ty, *p, idx.clone()),
                Op::Load(p) => RefKey::Load(*p),
                _ => return None,
            })
        };

        let mut insts = Vec::new();
        let vals = [V::Const(0), V::Const(1), V::Const(2), V::Const(3), V::Const(4), V::Const(5)];
        for round in 0..3 {
            for &a in &vals {
                for &b in &vals {
                    let (x, y) = if round == 1 { (b, a) } else { (a, b) };
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Add, x, y) });
                    insts.push(Inst { ty: f32t, op: Op::Bin(Bin::Add, x, y) });
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Sub, x, y) });
                }
            }
            for k in 0..16u32 {
                insts.push(Inst { ty: f32t, op: Op::Cast(Cast::Bitcast, vals[(k % 6) as usize]) });
                insts.push(Inst { ty: i1t, op: Op::Cmp(pred::EQ, vals[(k % 6) as usize], vals[((k + 1) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Select(vals[0], vals[(k % 6) as usize], vals[((k + 2) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Extract(vals[(k % 6) as usize], k % 4) });
                insts.push(Inst { ty: i32t, op: Op::Call(k % 3, vec![vals[0], vals[(k % 6) as usize], vals[((k + 3) % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Gep(i32t, V::Global(0), vec![vals[0], vals[(k % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Load(vals[(k % 6) as usize]) });
            }
            insts.push(Inst { ty: i32t, op: Op::Phi(vec![(vals[0], 0)]) });
            insts.push(Inst { ty: i32t, op: Op::Store(vals[0], vals[1]) });
        }

        let ctx = KeyCtx {
            insts: &insts,
            types: &types,
            funcs: &funcs,
            consts: &consts,
            fast_fp: false,
        };
        let mut set = InstSet::default();
        let mut ref_map: HashMap<RefKey, V> = HashMap::new();
        let mut active: Vec<(u64, u32, RefKey)> = Vec::new();
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for step in 0..2_000 {
            let action = next() % 10;
            if action == 0 && !active.is_empty() && step % 37 == 0 {
                set.clear();
                ref_map.clear();
                active.clear();
                assert_eq!(set.len, 0);
            } else if action < 4 && !active.is_empty() {
                let pos = (next() as usize) % active.len();
                let (hash, idx, key) = active.swap_remove(pos);
                set.remove(hash, idx);
                let removed = ref_map.remove(&key);
                assert_eq!(removed, Some(V::Inst(idx)));
                assert_eq!(set.len, ref_map.len());
            } else {
                let idx = (next() as usize % insts.len()) as u32;
                let rk = ref_key(&insts, idx);
                match (set.get_or_insert(&ctx, idx), rk) {
                    (Lookup::Unkeyable, None) => {}
                    (Lookup::Hit(got), Some(key)) => {
                        assert_eq!(ref_map.get(&key).copied(), Some(got));
                    }
                    (Lookup::Inserted(hash), Some(key)) => {
                        assert!(ref_map.insert(key.clone(), V::Inst(idx)).is_none());
                        active.push((hash, idx, key));
                    }
                    other => panic!("InstSet/HashMap divergence at step {step}: {other:?}"),
                }
                assert_eq!(set.len, ref_map.len());
            }
        }
        while let Some((hash, idx, key)) = active.pop() {
            set.remove(hash, idx);
            assert_eq!(ref_map.remove(&key), Some(V::Inst(idx)));
        }
        assert_eq!(set.len, 0);
        assert!(ref_map.is_empty());
    }

    #[test]
    #[ignore]
    fn validate_audit_shaders() {
        let dir =
            std::env::var("LARP_AUDIT_DIR").unwrap_or_else(|_| r"F:\Temp\shader-audit".into());
        let out_dir = std::env::var("LARP_AUDIT_OUT").ok();
        if let Ok(wave) = std::env::var("LARP_AUDIT_MAX_WAVE") {
            crate::emit::set_host_max_wave(wave.parse().expect("valid adapter wave size"));
        }
        let val_path = crate::emit::validator::Validator::default_path();
        let mut validator =
            crate::emit::validator::Validator::load(val_path.as_deref()).expect("load dxil.dll");
        let mut count = 0usize;
        for entry in std::fs::read_dir(&dir).expect("read audit dir") {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("cdxil") {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let mut host = crate::emit::translate(&bytes)
                .unwrap_or_else(|e| panic!("translate {:?}: {e}", path));
            validator
                .validate(&mut host.dxil)
                .unwrap_or_else(|e| panic!("validate {:?}: {e}", path));
            if let Some(ref out) = out_dir {
                std::fs::create_dir_all(out).unwrap();
                let stem = path.file_stem().unwrap().to_string_lossy();
                std::fs::write(format!("{out}/{stem}.dxil"), &host.dxil).unwrap();
            }
            println!(
                "OK {:?} ({} bytes DXIL)",
                path.file_name().unwrap(),
                host.dxil.len()
            );
            count += 1;
        }
        assert!(count > 0, "no .cdxil files found in {dir}");
        println!("Validated {count} real GTA 6 shaders with dxil.dll!");
    }
}

#[cfg(test)]
mod pr3145_tests {
    use super::*;

    /// `main` with one block and a function of each kind of effect.
    struct Kit {
        m: Module,
        b: usize,
        pure: V,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let pure = m.function("dx.op.binary.i32", fty, Some(Attr::ReadNone), false);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            pure,
            reads,
            writes,
        }
    }

    fn body(m: &Module, b: usize) -> usize {
        m.blocks[b].body.len()
    }

    #[test]
    fn unread_results_without_effect_are_dropped() {
        let Kit {
            mut m,
            b,
            pure,
            reads,
            writes,
        } = kit();
        let (one, two) = (m.i32(1), m.i32(2));
        let used = m.call(b, reads, vec![one, two]);
        let dead = m.call(b, reads, vec![two, one]);
        let chain = m.bin(b, Bin::Add, dead, one);
        let _unread = m.call(b, pure, vec![chain, two]);
        // A store's result is unread and stays, with what it reads.
        let kept = m.bin(b, Bin::Add, used, two);
        m.call(b, writes, vec![kept, one]);
        m.terminate(b, Term::Ret);
        m.optimise(DEAD);
        assert_eq!(body(&m, b), 3, "the load, the add and the store");
        m.write();
    }

    #[test]
    fn branch_conditions_and_phi_cycles() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let (zero, one) = (m.i32(0), m.i32(1));
        let (head, exit) = (m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        // A counter that decides the branch, and a register that only
        // feeds itself round the loop.
        let count = m.phi(head, i32t);
        let idle = m.phi(head, i32t);
        let next = m.bin(head, Bin::Add, count, one);
        let idle_next = m.call(head, reads, vec![idle, one]);
        let more = m.cmp(head, pred::IULT, next, one);
        m.terminate(head, Term::CondBr(more, head, exit));
        m.set_phi(count, vec![(zero, b), (next, head)]);
        m.set_phi(idle, vec![(zero, b), (idle_next, head)]);
        m.call(exit, writes, vec![zero, one]);
        m.terminate(exit, Term::Ret);
        m.optimise(DEAD);
        assert_eq!(m.blocks[head].phis.len(), 1, "the counter");
        assert_eq!(body(&m, head), 2, "the step and the test");
        assert_eq!(body(&m, exit), 1);
        m.write();
    }

    #[test]
    fn wave_operations_have_no_effect_of_their_own() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let first = k.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let barrier =
            k.m.function("dx.op.barrier", fty, Some(Attr::NoDuplicate), false);
        let one = k.m.i32(1);
        k.m.call(k.b, first, vec![one, one]);
        k.m.call(k.b, barrier, vec![one, one]);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(DEAD);
        assert_eq!(body(&k.m, k.b), 1, "the barrier");
        // The declarations nothing calls any more are gone, and the call
        // that stayed names its function by the new number.
        let names: Vec<&str> = k.m.funcs.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["main", "dx.op.barrier"]);
        let Op::Call(f, _) = k.m.insts[k.m.blocks[k.b].body[0] as usize].op else {
            panic!("a call");
        };
        assert_eq!(k.m.funcs[f as usize].name, "dx.op.barrier");
        k.m.write();
    }

    /// The operands of each store left in block `b`.
    fn stores(m: &Module, b: usize) -> Vec<Vec<V>> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(g, args) if m.funcs[*g as usize].name.contains("Store") => {
                    Some(args.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn constants_and_identities_fold() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
            ..
        } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let (zero, one, all) = (m.i32(0), m.i32(1), m.i32(u32::MAX));
        let x = m.call(b, reads, vec![one, one]);
        // x + 0, -1 & x, x >> 0, x * 1, x | x: all x.
        let a = m.bin(b, Bin::Add, x, zero);
        let a = m.bin(b, Bin::And, all, a);
        let a = m.bin(b, Bin::LShr, a, zero);
        let a = m.bin(b, Bin::Mul, a, one);
        let a = m.bin(b, Bin::Or, a, a);
        // There and back.
        let f = m.cast(b, Cast::Bitcast, a, f32t);
        let a = m.cast(b, Cast::Bitcast, f, i32t);
        // Constants: (262168 >> 16) & 127 = 4, 7 & 31 = 7, -8 >>s 1 = -4.
        let k = m.i32(262168);
        let sixteen = m.i32(16);
        let k = m.bin(b, Bin::LShr, k, sixteen);
        let k127 = m.i32(127);
        let k = m.bin(b, Bin::And, k, k127);
        let minus8 = m.i32(-8i32 as u32);
        let s = m.bin(b, Bin::AShr, minus8, one);
        // A shift by the width is left alone.
        let k32 = m.i32(32);
        let wide = m.bin(b, Bin::Shl, one, k32);
        // A select between a value and itself, and on a constant.
        let c = m.cmp(b, pred::IULT, zero, one);
        let sel = m.select(b, c, a, wide);
        let same = m.select(b, c, sel, sel);
        m.call(b, writes, vec![same, k]);
        m.call(b, writes, vec![s, wide]);
        m.terminate(b, Term::Ret);
        m.optimise(FOLD | DEAD);
        assert_eq!(body(&m, b), 4, "the read, the wide shift and two stores");
        let four = m.i32(4);
        let minus4 = m.i32(-4i32 as u32);
        let stores = stores(&m, b);
        assert_eq!(stores, [vec![x, four], vec![minus4, wide]]);
        m.write();
    }

    #[test]
    fn float_arithmetic_is_not_folded() {
        let Kit {
            mut m, b, writes, ..
        } = kit();
        let f32t = m.float();
        let fty = m.func_ty(f32t, vec![f32t, f32t]);
        let input = m.function("dx.op.loadInput.f32", fty, Some(Attr::ReadNone), false);
        let (zero, one, two) = (m.f32(0), m.f32(1.0f32.to_bits()), m.f32(2.0f32.to_bits()));
        let x = m.call(b, input, vec![zero, zero]);
        let y = m.call(b, input, vec![one, one]);
        let a = m.bin(b, Bin::Add, x, zero);
        let p = m.bin(b, Bin::Mul, a, one);
        // The same sum the other way round is another instruction.
        let xy = m.bin(b, Bin::Add, x, y);
        let yx = m.bin(b, Bin::Add, y, x);
        // Constants compare here: 1 < 2, and nothing equals a NaN.
        let nan = m.f32(f32::NAN.to_bits());
        let lt = m.cmp(b, pred::OLT, one, two);
        let eq = m.cmp(b, pred::OEQ, nan, nan);
        let une = m.cmp(b, pred::UNE, nan, one);
        let sel = m.select(b, lt, xy, yx);
        let sel = m.select(b, eq, p, sel);
        let sel = m.select(b, une, sel, p);
        m.call(b, writes, vec![sel, p]);
        m.terminate(b, Term::Ret);
        m.optimise(ALL);
        // Two inputs, x + 0.0, * 1.0, x + y and the store: y + x and the
        // selects are gone.
        assert_eq!(body(&m, b), 6);
        assert_eq!(stores(&m, b), [[xy, p]]);
        m.write();
    }

    /// entry: `c = x < y`, branch to `then` or `other`, which join.
    struct Diamond {
        k: Kit,
        x: V,
        y: V,
        c: V,
        then: usize,
        other: usize,
        join: usize,
    }

    fn diamond() -> Diamond {
        let mut k = kit();
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![one, one]);
        let y = k.m.call(k.b, k.reads, vec![two, two]);
        let c = k.m.cmp(k.b, pred::IULT, x, y);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, then, other));
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));
        k.m.terminate(join, Term::Ret);
        Diamond {
            k,
            x,
            y,
            c,
            then,
            other,
            join,
        }
    }

    #[test]
    fn a_value_is_reused_below_its_block_and_not_beside_it() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    pure,
                    writes,
                    ..
                },
            x,
            y,
            then,
            other,
            join,
            ..
        } = diamond();
        // The entry's value again in a branch; a branch's value again in
        // the other branch and in the join (neither is on every path).
        let top = m.call(b, pure, vec![x, y]);
        m.call(b, writes, vec![top, top]);
        let again = m.call(then, pure, vec![x, y]);
        let side = m.bin(then, Bin::Add, y, x);
        m.call(then, writes, vec![again, side]);
        let beside = m.bin(other, Bin::Add, x, y);
        m.call(other, writes, vec![beside, beside]);
        let after = m.bin(join, Bin::Add, x, y);
        m.call(join, writes, vec![after, after]);
        m.optimise(REUSE);
        assert_eq!(stores(&m, then), [[top, side]]);
        assert_eq!(body(&m, then), 2);
        assert_eq!(body(&m, other), 2);
        assert_eq!(body(&m, join), 2);
        m.write();
    }

    #[test]
    fn a_branch_taken_says_what_its_condition_is() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            c,
            then,
            other,
            join,
        } = diamond();
        let three = m.i32(3);
        let d = m.call(b, reads, vec![three, three]);
        let d = m.cmp(b, pred::NE, d, three);
        let both = m.bin(b, Bin::And, c, d);
        // Behind the branch: the condition again (a guard), its opposite
        // comparison, and a guarded write.
        let guard = m.bin(then, Bin::And, c, d);
        let old = m.select(then, guard, x, y);
        let not = m.cmp(then, pred::IUGE, x, y);
        let new = m.select(then, not, y, old);
        m.call(then, writes, vec![new, new]);
        let kept = m.select(other, c, x, y);
        m.call(other, writes, vec![kept, kept]);
        // After the join nothing is known.
        let open = m.select(join, c, x, y);
        m.call(join, writes, vec![open, open]);
        m.optimise(FOLD | FACTS);
        // then: select(d, x, y) and the store; other: y is stored.
        assert_eq!(body(&m, then), 2);
        let V::Inst(sel) = stores(&m, then)[0][0] else {
            panic!()
        };
        assert!(matches!(m.insts[sel as usize].op, Op::Select(g, a, z) if (g, a, z) == (d, x, y)));
        assert_eq!(stores(&m, other), [[y, y]]);
        assert_eq!(body(&m, join), 2);
        let _ = both;
        m.write();

        // Both terms of an `and` that held hold behind it.
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            c,
            ..
        } = diamond();
        let three = m.i32(3);
        let d = m.call(b, reads, vec![three, three]);
        let d = m.cmp(b, pred::NE, d, three);
        let both = m.bin(b, Bin::And, c, d);
        let (inner, out) = (m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(both, inner, out));
        let a = m.select(inner, c, x, y);
        let z = m.select(inner, d, a, y);
        m.call(inner, writes, vec![z, z]);
        m.terminate(inner, Term::Br(out));
        // Where the `and` did not hold either term may.
        let w = m.select(out, d, x, y);
        m.call(out, writes, vec![w, w]);
        m.terminate(out, Term::Ret);
        m.optimise(FOLD | FACTS);
        assert_eq!(stores(&m, inner), [[x, x]]);
        assert_eq!(body(&m, out), 2);
        m.write();
    }

    #[test]
    fn a_branch_on_a_constant_goes_one_way() {
        let Diamond {
            k: Kit {
                mut m, b, writes, ..
            },
            x,
            y,
            c,
            then,
            other,
            join,
        } = diamond();
        let i32t = m.int(32);
        // Behind the branch the same test again: its other side is never
        // run, and the join behind it has one value.
        let (deep, never, meet) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(then, Term::CondBr(c, deep, never));
        m.terminate(deep, Term::Br(meet));
        m.call(never, writes, vec![y, y]);
        m.terminate(never, Term::Br(meet));
        let p = m.phi(meet, i32t);
        m.set_phi(p, vec![(x, deep), (y, never)]);
        m.call(meet, writes, vec![p, p]);
        m.terminate(meet, Term::Br(join));
        let q = m.phi(join, i32t);
        m.set_phi(q, vec![(p, meet), (y, other)]);
        m.call(join, writes, vec![q, q]);
        m.optimise(ALL);
        // `then -> deep -> meet` collapses into `then` after `never` is pruned and
        // `simplify_cfg` coalesces the single-predecessor chain straight to `join`.
        assert!(matches!(m.blocks[then].term, Some(Term::Br(t)) if t == join));
        assert_eq!(stores(&m, then), [[x, x]]);
        assert!(m.blocks[meet].phis.is_empty());
        assert_eq!(body(&m, never), 0, "emptied: nothing reaches it");
        let Op::Phi(incoming) = &m.insts[m.blocks[join].phis[0] as usize].op else {
            panic!()
        };
        assert_eq!(incoming, &vec![(x, then), (y, other)]);
        let _ = b;
        m.write();
    }

    #[test]
    fn a_read_is_reused_within_its_block_until_a_store() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            then,
            ..
        } = diamond();
        let i32t = m.int(32);
        // The entry reads (1, 1) for x: again in the entry it is x; in the
        // next block it is read again.
        let one = m.i32(1);
        let again = m.call(b, reads, vec![one, one]);
        m.call(b, writes, vec![again, y]);
        let after = m.call(b, reads, vec![one, one]);
        let twice = m.call(b, reads, vec![one, one]);
        let sum = m.bin(b, Bin::Add, after, twice);
        m.call(b, writes, vec![sum, sum]);
        let below = m.call(then, reads, vec![one, one]);
        m.call(then, writes, vec![below, below]);
        // A constant buffer cannot change: one load for the function.
        let cfty = m.func_ty(i32t, vec![i32t, i32t]);
        let cb = m.function(
            "dx.op.cbufferLoadLegacy.i32",
            cfty,
            Some(Attr::ReadOnly),
            false,
        );
        let top = m.call(b, cb, vec![one, one]);
        m.call(b, writes, vec![top, top]);
        let under = m.call(then, cb, vec![one, one]);
        m.call(then, writes, vec![under, under]);
        m.optimise(REUSE | LOADS);
        let stores = stores(&m, b);
        assert_eq!(stores[0], [x, y], "the second read is the first");
        let V::Inst(sum) = stores[1][0] else { panic!() };
        assert!(
            matches!(m.insts[sum as usize].op, Op::Bin(Bin::Add, a, z) if a == after && z == after),
            "read again after the store, once"
        );
        assert_eq!(stores[2], [top, top]);
        assert_eq!(
            self::stores(&m, then),
            [vec![below, below], vec![top, top]]
        );
        m.write();
    }

    #[test]
    fn raw_srv_reuse_requires_dominance_and_an_unbroken_memory_region() {
        for (uav, write, back_edge, different_offset, same) in [
            (false, false, false, false, true),
            (false, true, false, false, false),
            (false, false, true, false, false),
            (true, false, false, false, false),
            (false, false, false, true, false),
        ] {
            let Diamond {
                k: Kit {
                    mut m, b, writes, ..
                },
                then,
                other,
                join,
                x,
                y,
                c,
            } = diamond();
            let i32t = m.int(32);
            let props = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let ty = m.func_ty(i32t, vec![i32t, i32t, props]);
            let annotate = m.function("dx.op.annotateHandle", ty, Some(Attr::ReadNone), false);
            let ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            let load = m.function("dx.op.rawBufferLoad.i32", ty, Some(Attr::ReadOnly), false);
            let (op, zero) = (m.i32(216), m.i32(0));
            let kind = m.i32(if uav { 0x100b } else { 11 });
            let desc = m.aggregate(props, &[kind, zero]);
            let h = m.call(b, annotate, vec![op, x, desc]);
            let op = m.i32(139);
            let first = m.call(b, load, vec![op, h, x]);
            if write {
                m.call(other, writes, vec![x, y]);
            }
            if back_edge {
                let tail = m.new_block();
                m.terminate(join, Term::CondBr(c, then, tail));
                m.terminate(tail, Term::Ret);
                // The next iteration observes this store before reaching join.
                m.call(then, writes, vec![y, x]);
            }
            let second = m.call(
                join,
                load,
                vec![op, h, if different_offset { y } else { x }],
            );
            m.call(join, writes, vec![first, second]);
            m.optimise(DOM_LOADS);
            assert_eq!(
                stores(&m, join),
                [vec![first, if same { first } else { second }]]
            );
        }
    }

    #[test]
    fn host_table_raw_srv_reads_are_reused_across_writes_and_back_edges() {
        for (slot, space, kind, expected_pure) in [
            (u32::from(SLOT_STRIDES), ROOT_CBV_SPACE, 0i8, true),
            (u32::from(SLOT_SHIFTS), ROOT_CBV_SPACE, 0i8, true),
            (u32::from(SLOT_TABLES), ROOT_CBV_SPACE, 0i8, true),
            (u32::from(SLOT_MEMORY), ROOT_CBV_SPACE, 0i8, true),
            // SLOT_FAULTS shares slot 253 with SLOT_SHIFTS, but is a UAV (kind 2), not an SRV.
            (u32::from(SLOT_SHIFTS), ROOT_CBV_SPACE, 2i8, false),
            (u32::from(SLOT_STRIDES), 0, 0i8, false),
            (10, ROOT_CBV_SPACE, 0i8, false),
        ] {
            let Diamond {
                k: Kit {
                    mut m, b, writes, ..
                },
                then,
                join,
                x,
                y,
                c,
                ..
            } = diamond();
            let i8t = m.int(8);
            let i1t = m.int(1);
            let i32t = m.int(32);
            let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
            let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let create_ty = m.func_ty(i32t, vec![i32t, bind_ty, i32t, i1t]);
            let create = m.function(
                "dx.op.createHandleFromBinding",
                create_ty,
                Some(Attr::ReadNone),
                false,
            );
            let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
            let annotate = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
            let load_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            let load = m.function("dx.op.rawBufferLoad.i32", load_ty, Some(Attr::ReadOnly), false);

            let slot_c = m.i32(slot);
            let space_c = m.i32(space);
            let srv_kind = m.i8(kind as u8);
            let bind = m.aggregate(bind_ty, &[slot_c, slot_c, space_c, srv_kind]);
            let zero = m.i32(0);
            let eleven = m.i32(11);
            let props = m.aggregate(props_ty, &[eleven, zero]);
            let op_create = m.i32(217);
            let op_ann = m.i32(216);
            let op_load = m.i32(139);
            let non_unif = m.bool(false);

            let raw_h = m.call(b, create, vec![op_create, bind, slot_c, non_unif]);
            let h = m.call(b, annotate, vec![op_ann, raw_h, props]);
            let first = m.call(b, load, vec![op_load, h, x]);
            let tail = m.new_block();
            m.terminate(join, Term::CondBr(c, then, tail));
            m.terminate(tail, Term::Ret);
            m.call(then, writes, vec![y, x]);
            let second = m.call(join, load, vec![op_load, h, x]);
            m.call(join, writes, vec![first, second]);
            m.optimise(REUSE);
            assert_eq!(
                stores(&m, join),
                [vec![first, if expected_pure { first } else { second }]]
            );
        }
    }

    #[test]
    fn contiguous_scalar_raw_srv_loads_coalesce_unless_separated_by_write() {
        let Diamond {
            k: Kit {
                mut m, b, writes, ..
            },
            x,
            y,
            ..
        } = diamond();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ret_ty = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let create_ty = m.func_ty(i32t, vec![i32t, bind_ty, i32t, i1t]);
        let create = m.function(
            "dx.op.createHandleFromBinding",
            create_ty,
            Some(Attr::ReadNone),
            false,
        );
        let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
        let annotate = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(ret_ty, vec![i32t, i32t, i32t, i32t, i8t, i32t]);
        let load = m.function("dx.op.rawBufferLoad.f32", load_ty, Some(Attr::ReadOnly), false);

        let zero = m.i32(0);
        let srv_kind = m.i8(0);
        let bind = m.aggregate(bind_ty, &[zero, zero, zero, srv_kind]);
        let eleven = m.i32(11);
        let props = m.aggregate(props_ty, &[eleven, zero]);
        let op_create = m.i32(217);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let undef = m.undef(i32t);
        let mask1 = m.i8(1);
        let align4 = m.i32(4);
        let non_unif = m.bool(false);
        let raw_h = m.call(b, create, vec![op_create, bind, zero, non_unif]);
        let h = m.call(b, annotate, vec![op_ann, raw_h, props]);

        // Out-of-order provably-aligned base offsets (`(x<<4) + 12/0/8/4`) coalesce to one mask=15 load.
        let k4_sh = m.i32(4);
        let x16 = m.bin(b, Bin::Shl, x, k4_sh);
        let y16 = m.bin(b, Bin::Shl, y, k4_sh);
        let o12 = m.i32(12);
        let o8 = m.i32(8);
        let o4 = m.i32(4);
        let a12 = m.bin(b, Bin::Add, x16, o12);
        let l12 = m.call(b, load, vec![op_load, h, a12, undef, mask1, align4]);
        let l0 = m.call(b, load, vec![op_load, h, x16, undef, mask1, align4]);
        let a8 = m.bin(b, Bin::Add, x16, o8);
        let l8 = m.call(b, load, vec![op_load, h, a8, undef, mask1, align4]);
        let a4 = m.bin(b, Bin::Add, x16, o4);
        let l4 = m.call(b, load, vec![op_load, h, a4, undef, mask1, align4]);
        let e12 = m.extract(b, l12, 0);
        let e0 = m.extract(b, l0, 0);
        let e8 = m.extract(b, l8, 0);
        let e4 = m.extract(b, l4, 0);
        let v12 = m.cast(b, Cast::Bitcast, e12, i32t);
        let v0 = m.cast(b, Cast::Bitcast, e0, i32t);
        let v8 = m.cast(b, Cast::Bitcast, e8, i32t);
        let v4 = m.cast(b, Cast::Bitcast, e4, i32t);
        m.call(b, writes, vec![v0, v4]);
        m.call(b, writes, vec![v8, v12]);

        // Constant offsets separated by a write stay two separate loads.
        let c0 = m.i32(64);
        let c4 = m.i32(68);
        let lc0 = m.call(b, load, vec![op_load, h, c0, undef, mask1, align4]);
        m.call(b, writes, vec![x, y]);
        let lc4 = m.call(b, load, vec![op_load, h, c4, undef, mask1, align4]);
        let ec0 = m.extract(b, lc0, 0);
        let ec4 = m.extract(b, lc4, 0);
        let vc0 = m.cast(b, Cast::Bitcast, ec0, i32t);
        let vc4 = m.cast(b, Cast::Bitcast, ec4, i32t);
        m.call(b, writes, vec![vc0, vc4]);

        // 16B-aligned loads separated by a 1-dword gap (`(y<<4) + 16`, `+ 24`) merge into mask=7 (lanes 0 and 2).
        let o16 = m.i32(16);
        let o24 = m.i32(24);
        let g16 = m.bin(b, Bin::Add, y16, o16);
        let g24 = m.bin(b, Bin::Add, y16, o24);
        let lg16 = m.call(b, load, vec![op_load, h, g16, undef, mask1, align4]);
        let lg24 = m.call(b, load, vec![op_load, h, g24, undef, mask1, align4]);
        let eg16 = m.extract(b, lg16, 0);
        let eg24 = m.extract(b, lg24, 0);
        let vg16 = m.cast(b, Cast::Bitcast, eg16, i32t);
        let vg24 = m.cast(b, Cast::Bitcast, eg24, i32t);
        m.call(b, writes, vec![vg16, vg24]);

        m.optimise(WIDE | DEAD | FOLD | REUSE);

        let raw_loads: Vec<_> = m.blocks[b]
            .body
            .iter()
            .filter_map(|&id| match &m.insts[id as usize].op {
                Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.rawBufferLoad.f32" => {
                    Some((args[2], m.int_k(args[4]).unwrap().1))
                }
                _ => None,
            })
            .collect();
        assert_eq!(raw_loads, vec![(x16, 15), (c0, 1), (c4, 1), (g16, 7)]);
        let lanes: Vec<_> = m.blocks[b]
            .body
            .iter()
            .filter_map(|&id| match m.insts[id as usize].op {
                Op::Extract(V::Inst(_), lane) => Some(lane),
                _ => None,
            })
            .collect();
        assert_eq!(lanes, vec![3, 0, 2, 1, 0, 0, 0, 2]);
    }

    #[test]
    fn binary_umin_and_const_heap_handle_fold() {
        let Kit { mut m, b, writes, .. } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let bin_fn = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        let heap_fn = m.function(
            "dx.op.createHandleFromHeap",
            heap_ty,
            Some(Attr::ReadNone),
            false,
        );
        let op_bin = m.i32(40); // UMin
        let c75 = m.i32(75);
        let c2047 = m.i32(2047);
        let clamped = m.call(b, bin_fn, vec![op_bin, c75, c2047]);
        let op_heap = m.i32(218);
        let f_false = m.bool(false);
        let f_true = m.bool(true);
        let h = m.call(b, heap_fn, vec![op_heap, clamped, f_false, f_true]);
        m.call(b, writes, vec![h, clamped]);
        m.terminate(b, Term::Ret);
        m.optimise(FOLD | DEAD);

        let heap_args = m.blocks[b]
            .body
            .iter()
            .find_map(|&id| match &m.insts[id as usize].op {
                Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.createHandleFromHeap" => {
                    Some(args.clone())
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(m.int_k(heap_args[1]), Some((32, 75)));
        assert_eq!(m.int_k(heap_args[3]), Some((1, 0)));
    }

    #[test]
    fn loop_invariant_handles_and_host_table_reads_hoist_to_preheader() {
        let Kit { mut m, b: pre, writes, .. } = kit();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let create_ty = m.func_ty(i32t, vec![i32t, bind_ty, i32t, i1t]);
        let create = m.function(
            "dx.op.createHandleFromBinding",
            create_ty,
            Some(Attr::ReadNone),
            false,
        );
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        let create_heap = m.function(
            "dx.op.createHandleFromHeap",
            heap_ty,
            Some(Attr::ReadNone),
            false,
        );
        let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
        let annotate = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let load = m.function("dx.op.rawBufferLoad.i32", load_ty, Some(Attr::ReadOnly), false);

        let slot_c = m.i32(u32::from(SLOT_MEMORY));
        let space_c = m.i32(ROOT_CBV_SPACE);
        let srv_kind = m.i8(0);
        let bind = m.aggregate(bind_ty, &[slot_c, slot_c, space_c, srv_kind]);
        let zero = m.i32(0);
        let one = m.i32(1);
        let limit = m.i32(4);
        let eleven = m.i32(11);
        let props = m.aggregate(props_ty, &[eleven, zero]);
        let op_create = m.i32(217);
        let op_heap = m.i32(218);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let f_false = m.bool(false);
        let f_true = m.bool(true);

        let hdr = m.new_block();
        let exit = m.new_block();
        let gid_ty = m.func_ty(i32t, vec![i32t]);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let idx = m.call(pre, gid_fn, vec![zero]);
        m.terminate(pre, Term::Br(hdr));

        let iv = m.phi(hdr, i32t);
        let raw_tbl = m.call(hdr, create, vec![op_create, bind, slot_c, f_false]);
        let tbl = m.call(hdr, annotate, vec![op_ann, raw_tbl, props]);
        let inv_read = m.call(hdr, load, vec![op_load, tbl, idx]);
        let var_read = m.call(hdr, load, vec![op_load, tbl, iv]);
        let raw_heap = m.call(hdr, create_heap, vec![op_heap, inv_read, f_false, f_false]);
        let h_heap = m.call(hdr, annotate, vec![op_ann, raw_heap, props]);
        m.call(hdr, writes, vec![h_heap, var_read]);
        // Non-uniform heap handle with variant index must stay in the loop.
        let raw_nu = m.call(hdr, create_heap, vec![op_heap, idx, f_false, f_true]);
        m.call(hdr, writes, vec![raw_nu, var_read]);
        let next_iv = m.bin(hdr, Bin::Add, iv, one);
        m.set_phi(iv, vec![(zero, pre), (next_iv, hdr)]);
        let cond = m.cmp(hdr, pred::IULT, next_iv, limit);
        m.terminate(hdr, Term::CondBr(cond, hdr, exit));
        m.terminate(exit, Term::Ret);

        m.optimise(REUSE);

        let pre_calls: Vec<&str> = m.blocks[pre]
            .body
            .iter()
            .filter_map(|&id| match &m.insts[id as usize].op {
                Op::Call(f, _) => Some(m.funcs[*f as usize].name.as_str()),
                _ => None,
            })
            .collect();
        assert!(pre_calls.contains(&"dx.op.createHandleFromBinding"));
        assert!(pre_calls.contains(&"dx.op.rawBufferLoad.i32"));
        assert!(pre_calls.contains(&"dx.op.createHandleFromHeap"));
        assert_eq!(
            pre_calls.iter().filter(|&&n| n == "dx.op.annotateHandle").count(),
            2
        );
        // Only the variant table read and non-uniform handle call remain in hdr.
        let hdr_loads = m.blocks[hdr]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.rawBufferLoad.i32"))
            .count();
        assert_eq!(hdr_loads, 1);
    }

    #[test]
    fn a_join_of_one_value_and_two_equal_joins() {
        let Diamond {
            k: Kit { mut m, writes, .. },
            x,
            y,
            then,
            other,
            join,
            ..
        } = diamond();
        let i32t = m.int(32);
        let one = m.phi(join, i32t);
        m.set_phi(one, vec![(x, then), (x, other)]);
        let p = m.phi(join, i32t);
        m.set_phi(p, vec![(x, then), (y, other)]);
        let q = m.phi(join, i32t);
        m.set_phi(q, vec![(y, other), (x, then)]);
        m.call(join, writes, vec![one, p]);
        let sum = m.bin(join, Bin::Add, p, q);
        m.call(join, writes, vec![sum, q]);
        m.optimise(FOLD | REUSE);
        assert_eq!(
            m.blocks[join].phis,
            [match p {
                V::Inst(i) => i,
                _ => unreachable!(),
            }]
        );
        let stores = stores(&m, join);
        assert_eq!(stores[0], [x, p]);
        assert_eq!(stores[1][1], p);
        m.write();
    }

    // ---- the passes against an interpreter, on random programs ----

    /// Runs `m` on `inputs`: the stores it makes, in order (and how it
    /// ended). Reads a value before its definition ran: a panic.
    fn run(m: &Module, inputs: &[u32]) -> Vec<(String, Vec<u64>)> {
        let mut vals: Vec<Option<u64>> = vec![None; m.insts.len()];
        let mut memory = [0u64; 16];
        let mut trace = Vec::new();
        let eval = |vals: &[Option<u64>], v: V| -> u64 {
            match v {
                V::Inst(i) => vals[i as usize].expect("a value defined before its use"),
                V::Const(c) => {
                    match (&m.consts[c as usize].1, m.int_bits(m.consts[c as usize].0)) {
                        (Const::Int(x), Some(bits)) => *x as u64 & mask(bits),
                        (Const::Half(bits), _) => u64::from(*bits),
                        (Const::Float(bits), _) => u64::from(*bits),
                        _ => 0,
                    }
                }
                _ => panic!("a global or function as a value"),
            }
        };
        let (mut b, mut from) = (0usize, usize::MAX);
        for _ in 0..4000 {
            let blk = &m.blocks[b];
            // Joins take their values together, before any is assigned.
            let joined: Vec<(u32, u64)> = blk
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(incoming) = &m.insts[p as usize].op else {
                        panic!("a join")
                    };
                    let v = incoming
                        .iter()
                        .find(|x| x.1 == from)
                        .expect("a value for the edge taken");
                    (p, eval(&vals, v.0))
                })
                .collect();
            for (p, x) in joined {
                vals[p as usize] = Some(x);
            }
            for &i in &blk.body {
                let inst = &m.insts[i as usize];
                let bits = m.int_bits(inst.ty);
                let float = |x: u64| f32::from_bits(x as u32);
                let r = match &inst.op {
                    Op::Bin(op, x, y) => {
                        let (x, y) = (eval(&vals, *x), eval(&vals, *y));
                        match bits {
                            Some(bits) => {
                                let r = match op {
                                    Bin::Add => x.wrapping_add(y),
                                    Bin::Sub => x.wrapping_sub(y),
                                    Bin::Mul => x.wrapping_mul(y),
                                    Bin::And => x & y,
                                    Bin::Or => x | y,
                                    Bin::Xor => x ^ y,
                                    Bin::Shl => x << y,
                                    Bin::LShr => x >> y,
                                    Bin::AShr => (signed(bits, x) >> y) as u64,
                                    _ => panic!("no divisions here"),
                                };
                                r & mask(bits)
                            }
                            None => {
                                let (x, y) = (float(x), float(y));
                                let r = match op {
                                    Bin::Add => x + y,
                                    Bin::Sub => x - y,
                                    _ => x * y,
                                };
                                u64::from(r.to_bits())
                            }
                        }
                    }
                    Op::Cmp(p, x, y) => {
                        let wide = m.int_bits(m.type_of(*x));
                        let (x, y) = (eval(&vals, *x), eval(&vals, *y));
                        let holds = match wide {
                            Some(bits) => {
                                let (sx, sy) = (signed(bits, x), signed(bits, y));
                                match *p {
                                    pred::EQ => x == y,
                                    pred::NE => x != y,
                                    pred::IUGT => x > y,
                                    pred::IUGE => x >= y,
                                    pred::IULT => x < y,
                                    pred::IULE => x <= y,
                                    pred::SGT => sx > sy,
                                    pred::SGE => sx >= sy,
                                    pred::SLT => sx < sy,
                                    _ => sx <= sy,
                                }
                            }
                            None => {
                                let (x, y) = (float(x), float(y));
                                if x.is_nan() || y.is_nan() {
                                    p & 8 != 0
                                } else {
                                    (p & 1 != 0 && x == y)
                                        || (p & 2 != 0 && x > y)
                                        || (p & 4 != 0 && x < y)
                                }
                            }
                        };
                        u64::from(holds)
                    }
                    Op::Select(c, t, f) => {
                        if eval(&vals, *c) != 0 {
                            eval(&vals, *t)
                        } else {
                            eval(&vals, *f)
                        }
                    }
                    Op::Cast(op, x) => {
                        let from_bits = m.int_bits(m.type_of(*x));
                        let x = eval(&vals, *x);
                        match (op, from_bits, bits) {
                            (Cast::Bitcast, _, _) => x,
                            (Cast::ZExt, _, _) => x,
                            (Cast::SExt, Some(f), Some(t)) => signed(f, x) as u64 & mask(t),
                            (Cast::Trunc, _, Some(t)) => x & mask(t),
                            _ => panic!("a cast the generator does not make"),
                        }
                    }
                    Op::Call(f, args) => {
                        let a: Vec<u64> = args.iter().map(|&v| eval(&vals, v)).collect();
                        let name = m.funcs[*f as usize].name.as_str();
                        match name {
                            "dx.op.loadInput.i32" => {
                                u64::from(inputs[(a[0] ^ a[1]) as usize % inputs.len()])
                            }
                            "dx.op.unaryBits.i32" if a[0] == 31 => {
                                u64::from((a[1] as u32).count_ones())
                            }
                            "dx.op.tertiary.i32" if matches!(a[0], 51 | 52) => {
                                let width = (a[1] as u32) & 31;
                                let offset = (a[2] as u32) & 31;
                                let val = a[3] as u32;
                                let res = if width == 0 {
                                    0
                                } else if width + offset < 32 {
                                    let shl = val << (32 - width - offset);
                                    if a[0] == 51 {
                                        ((shl as i32) >> (32 - width)) as u32
                                    } else {
                                        shl >> (32 - width)
                                    }
                                } else if a[0] == 51 {
                                    ((val as i32) >> offset) as u32
                                } else {
                                    val >> offset
                                };
                                u64::from(res)
                            }
                            "dx.op.quaternary.i32" if a[0] == 53 => {
                                let width = (a[1] as u32) & 31;
                                let offset = (a[2] as u32) & 31;
                                let src = a[3] as u32;
                                let base = a[4] as u32;
                                let bitmask =
                                    ((1u32 << width).wrapping_sub(1)).wrapping_shl(offset);
                                u64::from((src.wrapping_shl(offset) & bitmask) | (base & !bitmask))
                            }
                            "dx.op.binary.i32" => a[0].min(a[1]),
                            "dx.op.cbufferLoadLegacy.i32" => u64::from(
                                inputs[a[0] as usize % inputs.len()].rotate_left(a[1] as u32 & 31),
                            ),
                            "dx.op.bufferLoad.i32" => memory[(a[0] ^ a[1]) as usize % 16],
                            "dx.op.waveReadLaneFirst.i32" => a[0] ^ a[1],
                            _ => {
                                memory[a[0] as usize % 16] = a[1];
                                trace.push((name.to_owned(), a));
                                0
                            }
                        }
                    }
                    _ => panic!("an instruction the generator does not make"),
                };
                vals[i as usize] = Some(r);
            }
            from = b;
            b = match blk.term.expect("a terminator") {
                Term::Ret => {
                    trace.push(("ret".into(), Vec::new()));
                    return trace;
                }
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => {
                    if eval(&vals, c) != 0 {
                        t
                    } else {
                        f
                    }
                }
            };
        }
        trace.push(("still running".into(), Vec::new()));
        trace
    }

    /// A random structured program over a few registers, as the lowering
    /// makes them: every register joined at every join, conditions tested
    /// again behind their branch, values computed again.
    struct Gen {
        k: Kit,
        rng: u64,
        regs: Vec<V>,
        conds: Vec<V>,
        cur: usize,
        input: V,
        table: V,
        wave: V,
        /// The operands of the block's last read (to read the place again,
        /// and to store to it).
        last: Option<(V, V)>,
    }

    impl Gen {
        fn next(&mut self, n: u64) -> u64 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            (self.rng >> 11) % n
        }

        fn reg(&mut self) -> V {
            let n = self.next(self.regs.len() as u64) as usize;
            self.regs[n]
        }

        /// A register or a small constant.
        fn value(&mut self) -> V {
            match self.next(4) {
                0 => {
                    let k = [0u32, 1, 2, 31, u32::MAX, 0x8000_0000, 7][self.next(7) as usize];
                    self.k.m.i32(k)
                }
                _ => self.reg(),
            }
        }

        fn cond(&mut self) -> V {
            let c = self.cur;
            let made = match self.next(6) {
                0 if !self.conds.is_empty() => {
                    let n = self.next(self.conds.len() as u64) as usize;
                    return self.conds[n];
                }
                1 if self.conds.len() > 1 => {
                    let (a, b) = (
                        self.next(self.conds.len() as u64),
                        self.next(self.conds.len() as u64),
                    );
                    let op = [Bin::And, Bin::Or, Bin::Xor][self.next(3) as usize];
                    self.k
                        .m
                        .bin(c, op, self.conds[a as usize], self.conds[b as usize])
                }
                2 if !self.conds.is_empty() => {
                    let n = self.next(self.conds.len() as u64) as usize;
                    let t = self.k.m.bool(true);
                    self.k.m.bin(c, Bin::Xor, self.conds[n], t)
                }
                _ => {
                    let p = pred::EQ + self.next(10) as u8;
                    let (x, y) = (self.reg(), self.value());
                    self.k.m.cmp(c, p, x, y)
                }
            };
            self.conds.push(made);
            made
        }

        fn statement(&mut self) {
            let c = self.cur;
            let d = self.next(self.regs.len() as u64) as usize;
            let i32t = self.k.m.int(32);
            let f32t = self.k.m.float();
            let r = match self.next(14) {
                0..=3 => {
                    let op = [Bin::Add, Bin::Sub, Bin::Mul, Bin::And, Bin::Or, Bin::Xor]
                        [self.next(6) as usize];
                    let (x, y) = (self.value(), self.value());
                    self.k.m.bin(c, op, x, y)
                }
                4 => {
                    let op = [Bin::Shl, Bin::LShr, Bin::AShr][self.next(3) as usize];
                    let x = self.value();
                    let by = self.next(32) as u32;
                    let by = self.k.m.i32(by);
                    self.k.m.bin(c, op, x, by)
                }
                5 | 6 => {
                    // A guarded write: the old value where the guard fails.
                    let g = self.cond();
                    let x = self.value();
                    self.k.m.select(self.cur, g, x, self.regs[d])
                }
                7 => {
                    let (x, y) = (self.value(), self.value());
                    let f = [self.k.pure, self.input, self.table, self.wave][self.next(4) as usize];
                    self.k.m.call(c, f, vec![x, y])
                }
                8 | 9 => {
                    let again = self.next(2) == 0;
                    let (x, y) = match self.last {
                        Some(last) if again => last,
                        _ => (self.value(), self.value()),
                    };
                    self.last = Some((x, y));
                    self.k.m.call(c, self.k.reads, vec![x, y])
                }
                10 => {
                    // A store, half the time to the place read last.
                    let (mut x, y) = (self.value(), self.value());
                    let there = self.next(2) == 0;
                    if let Some((a, b)) = self.last
                        && there
                    {
                        x = self.k.m.bin(c, Bin::Xor, a, b);
                    }
                    self.k.m.call(c, self.k.writes, vec![x, y]);
                    return;
                }
                11 => {
                    // Float arithmetic, read back as bits.
                    let (x, y) = (self.value(), self.value());
                    let (x, y) = (
                        self.k.m.cast(c, Cast::Bitcast, x, f32t),
                        self.k.m.cast(c, Cast::Bitcast, y, f32t),
                    );
                    let op = [Bin::Add, Bin::Sub, Bin::Mul][self.next(3) as usize];
                    let f = self.k.m.bin(c, op, x, y);
                    if self.next(2) == 0 {
                        let p = self.next(16) as u8;
                        let t = self.k.m.cmp(c, p, f, y);
                        self.conds.push(t);
                    }
                    self.k.m.cast(c, Cast::Bitcast, f, i32t)
                }
                12 => {
                    let g = self.cond();
                    self.k.m.cast(self.cur, Cast::ZExt, g, i32t)
                }
                _ => {
                    let x = self.value();
                    let f = self.k.m.cast(c, Cast::Bitcast, x, f32t);
                    self.k.m.cast(c, Cast::Bitcast, f, i32t)
                }
            };
            self.regs[d] = r;
        }

        fn code(&mut self, depth: u32) {
            for _ in 0..1 + self.next(6) {
                match self.next(8) {
                    0 | 1 if depth > 0 => self.branch(depth - 1),
                    2 if depth > 0 => self.repeat(depth - 1),
                    _ => self.statement(),
                }
            }
        }

        /// if / else, every register joined.
        fn branch(&mut self, depth: u32) {
            let c = self.cond();
            let i32t = self.k.m.int(32);
            let (then, other, join) = (
                self.k.m.new_block(),
                self.k.m.new_block(),
                self.k.m.new_block(),
            );
            self.k.m.terminate(self.cur, Term::CondBr(c, then, other));
            let (before, known) = (self.regs.clone(), self.conds.len());
            self.cur = then;
            self.last = None;
            self.code(depth);
            let (then_regs, then_end) = (std::mem::replace(&mut self.regs, before), self.cur);
            self.k.m.terminate(then_end, Term::Br(join));
            self.conds.truncate(known);
            self.cur = other;
            self.last = None;
            if self.next(3) != 0 {
                self.code(depth);
            }
            let other_end = self.cur;
            self.k.m.terminate(other_end, Term::Br(join));
            self.conds.truncate(known);
            for (r, &t) in then_regs.iter().enumerate() {
                let p = self.k.m.phi(join, i32t);
                self.k
                    .m
                    .set_phi(p, vec![(t, then_end), (self.regs[r], other_end)]);
                self.regs[r] = p;
            }
            self.cur = join;
            self.last = None;
        }

        /// A loop that runs at most a few times, every register joined at
        /// its head.
        fn repeat(&mut self, depth: u32) {
            let i32t = self.k.m.int(32);
            let (head, exit) = (self.k.m.new_block(), self.k.m.new_block());
            let before = self.cur;
            self.k.m.terminate(before, Term::Br(head));
            let entering = self.regs.clone();
            let joins: Vec<V> = (0..self.regs.len())
                .map(|_| self.k.m.phi(head, i32t))
                .collect();
            let count = self.k.m.phi(head, i32t);
            self.regs = joins.clone();
            let known = self.conds.len();
            self.cur = head;
            self.last = None;
            self.code(depth);
            let one = self.k.m.i32(1);
            let next = self.k.m.bin(self.cur, Bin::Add, count, one);
            let limit = 1 + self.next(3) as u32;
            let limit = self.k.m.i32(limit);
            let mut more = self.k.m.cmp(self.cur, pred::IULT, next, limit);
            if self.next(2) == 0 {
                let c = self.cond();
                more = self.k.m.bin(self.cur, Bin::And, more, c);
            }
            let latch = self.cur;
            self.k.m.terminate(latch, Term::CondBr(more, head, exit));
            for (r, &p) in joins.iter().enumerate() {
                self.k
                    .m
                    .set_phi(p, vec![(entering[r], before), (self.regs[r], latch)]);
            }
            let zero = self.k.m.i32(0);
            self.k.m.set_phi(count, vec![(zero, before), (next, latch)]);
            self.conds.truncate(known);
            self.cur = exit;
            self.last = None;
        }
    }

    fn random_program(seed: u64) -> Module {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let input =
            k.m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let table = k.m.function(
            "dx.op.cbufferLoadLegacy.i32",
            fty,
            Some(Attr::ReadOnly),
            false,
        );
        let wave = k.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let b = k.b;
        let mut g = Gen {
            k,
            rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            regs: Vec::new(),
            conds: Vec::new(),
            cur: b,
            input,
            table,
            wave,
            last: None,
        };
        for r in 0..5 {
            let (x, y) = (g.k.m.i32(r), g.k.m.i32(r * 3));
            let v = g.k.m.call(b, input, vec![x, y]);
            g.regs.push(v);
        }
        g.code(3);
        g.code(2);
        // Every register is read at the end.
        for r in 0..g.regs.len() {
            let at = g.k.m.i32(r as u32);
            g.k.m.call(g.cur, g.k.writes, vec![at, g.regs[r]]);
        }
        g.k.m.terminate(g.cur, Term::Ret);
        g.k.m
    }

    #[test]
    fn redundant_barriers_collapse_unless_separated_by_memory_ops() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let void = k.m.void();
        let fty = k.m.func_ty(void, vec![i32t, i32t]);
        k.m.ptr(fty);
        let barrier = k
            .m
            .function("dx.op.barrier", fty, Some(Attr::NoDuplicate), false);
        let op80 = k.m.i32(80);
        let m9 = k.m.i32(9);
        let m1 = k.m.i32(1);
        let zero = k.m.i32(0);
        k.m.call(k.b, barrier, vec![op80, m1]);
        k.m.call(k.b, barrier, vec![op80, m9]);
        k.m.call(k.b, barrier, vec![op80, m9]);
        k.m.call(k.b, k.writes, vec![zero, zero]);
        k.m.call(k.b, barrier, vec![op80, m9]);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(DEAD);
        let barriers: Vec<u32> = k.m.blocks[k.b]
            .body
            .iter()
            .filter_map(|&idx| k.m.barrier_mode(idx))
            .collect();
        assert_eq!(barriers, vec![9, 9]);
        k.m.write();
    }

    #[test]
    fn every_pass_leaves_what_random_programs_store() {
        let mut removed = 0;
        for seed in 1..=400u64 {
            let plain = random_program(seed);
            let inputs: Vec<Vec<u32>> = (0..6u32)
                .map(|n| {
                    (0..7u32)
                        .map(|i| match n {
                            0 => 0,
                            1 => i,
                            2 => u32::MAX - i,
                            _ => {
                                (seed as u32 ^ n)
                                    .wrapping_mul(0x9E37_79B9)
                                    .rotate_left(i * 5)
                                    ^ (i << 28)
                            }
                        })
                        .collect()
                })
                .collect();
            let expected: Vec<_> = inputs.iter().map(|i| run(&plain, i)).collect();
            let written: usize = plain
                .blocks
                .iter()
                .map(|b| b.body.len() + b.phis.len())
                .sum();
            for passes in [
                DEAD,
                FOLD,
                REUSE,
                FACTS,
                LOADS,
                FIXED,
                DOM_LOADS,
                WIDE,
                FOLD | FACTS,
                FOLD | REUSE | DEAD,
                ALL,
            ] {
                let mut m = random_program(seed);
                m.optimise(passes);
                for (i, want) in inputs.iter().zip(&expected) {
                    assert_eq!(&run(&m, i), want, "seed {seed}, passes {passes}");
                }
                if passes == ALL {
                    let left: usize = m.blocks.iter().map(|b| b.body.len() + b.phis.len()).sum();
                    removed += written - left;
                }
                m.write();
            }
        }
        // The programs are of the wasteful kind: the passes find work.
        assert!(removed > 4000, "{removed} instructions removed");
    }

    #[test]
    fn countbits_mask_lt_pair_folds_to_console_lane() {
        let Kit {
            mut m,
            b: entry,
            pure: _,
            reads: _,
            writes,
        } = kit();
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        let load_input = m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let unary_bits = m.function("dx.op.unaryBits.i32", fty, Some(Attr::ReadNone), false);
        let k63 = m.i32(63);
        let k32 = m.i32(32);
        let k31 = m.i32(31);
        let k1 = m.i32(1);
        let k0 = m.i32(0);
        let km1 = m.i32(u32::MAX);
        let k_cb = m.i32(31);

        let tid = m.call(entry, load_input, vec![k0, k0]);
        let cl = m.bin(entry, Bin::And, tid, k63);
        // Low half mask < cl
        let sh_lo = m.bin(entry, Bin::And, cl, k31);
        let s1_lo = m.bin(entry, Bin::Shl, k1, sh_lo);
        let sub_lo = m.bin(entry, Bin::Sub, s1_lo, k1);
        let uge_lo = m.cmp(entry, pred::IUGE, cl, k32);
        let sel_lo = m.select(entry, uge_lo, km1, sub_lo);
        let cnt_lo = m.call(entry, unary_bits, vec![k_cb, sel_lo]);
        // High half mask < cl
        let ult_cl = m.cmp(entry, pred::IULT, cl, k32);
        let cl_m32 = m.bin(entry, Bin::Sub, cl, k32);
        let below_hi = m.select(entry, ult_cl, k0, cl_m32);
        let sh_hi = m.bin(entry, Bin::And, below_hi, k31);
        let s1_hi = m.bin(entry, Bin::Shl, k1, sh_hi);
        let sub_hi = m.bin(entry, Bin::Sub, s1_hi, k1);
        let uge_hi = m.cmp(entry, pred::IUGE, below_hi, k32);
        let sel_hi = m.select(entry, uge_hi, km1, sub_hi);
        let cnt_hi = m.call(entry, unary_bits, vec![k_cb, sel_hi]);
        let total = m.bin(entry, Bin::Add, cnt_hi, cnt_lo);
        m.call(entry, writes, vec![total, k0]);
        m.terminate(entry, Term::Ret);

        let expected: Vec<_> = [0u32, 1, 17, 31, 32, 45, 63, 64, 127]
            .into_iter()
            .map(|x| run(&m, &[x])[0].1[0])
            .collect();
        m.optimise(ALL);
        let kept: Vec<_> = m.blocks[entry]
            .body
            .iter()
            .filter_map(|&id| match &m.insts[id as usize].op {
                Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.unaryBits.i32" => Some(id),
                _ => None,
            })
            .collect();
        assert!(kept.is_empty(), "expected Countbits pair to fold away: {kept:?}");
        for (x, want) in [0u32, 1, 17, 31, 32, 45, 63, 64, 127].into_iter().zip(expected) {
            assert_eq!(want, (x & 63) as u64);
            assert_eq!(run(&m, &[x])[0].1[0], want);
        }
    }

    #[test]
    fn shared_sibling_heap_handles_hoist_to_lca() {
        let Diamond {
            k: Kit {
                mut m,
                b: entry,
                pure: _,
                reads: _,
                writes,
            },
            x: _,
            y: _,
            c: _,
            then: left,
            other: right,
            join: _,
        } = diamond();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let group_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let group_id = m.function("dx.op.groupId.i32", group_ty, Some(Attr::ReadNone), false);
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let bin_i32 = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
        let ann = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
        let (k11, k0, k94, k448, k5, k40, k999999, k218, k216) = (
            m.i32(11),
            m.i32(0),
            m.i32(94),
            m.i32(448),
            m.i32(5),
            m.i32(40),
            m.i32(999999),
            m.i32(218),
            m.i32(216),
        );
        let base = m.call(entry, group_id, vec![k94, k0]);
        let f_false = m.bool(false);
        let props = m.aggregate(props_ty, &[k11, k0]);

        for b in [left, right] {
            let sum = m.bin(b, Bin::Add, base, k448);
            let idx = m.bin(b, Bin::LShr, sum, k5);
            let clamped = m.call(b, bin_i32, vec![k40, idx, k999999]);
            let h = m.call(b, heap, vec![k218, clamped, f_false, f_false]);
            let ah = m.call(b, ann, vec![k216, h, props]);
            let bk = m.i32(b as u32);
            m.call(b, writes, vec![ah, bk]);
        }

        m.optimise(ALL);
        let count_in = |blk: usize, op_name: &str| {
            m.blocks[blk]
                .body
                .iter()
                .filter(|&&id| match &m.insts[id as usize].op {
                    Op::Call(f, _) => m.funcs[*f as usize].name == op_name,
                    _ => false,
                })
                .count()
        };
        assert_eq!(count_in(entry, "dx.op.createHandleFromHeap"), 1);
        assert_eq!(count_in(entry, "dx.op.annotateHandle"), 1);
        assert_eq!(count_in(left, "dx.op.createHandleFromHeap"), 0);
        assert_eq!(count_in(right, "dx.op.createHandleFromHeap"), 0);
    }

    #[test]
    fn bitcast_select_and_guarded_select_chains_collapse() {
        let Kit {
            mut m,
            b: entry,
            pure: _,
            reads,
            writes,
        } = kit();
        let f32t = m.float();
        let i32t = m.int(32);
        let zero_i = m.i32(0);
        let one_i = m.i32(1);
        let half_f = m.f32(0.5f32.to_bits());
        let scale_f = m.f32(2.0f32.to_bits());

        let raw_a = m.call(entry, reads, vec![zero_i, zero_i]);
        let raw_b = m.call(entry, reads, vec![one_i, one_i]);
        let cond = m.cmp(entry, pred::NE, raw_a, zero_i);
        let a_f = m.cast(entry, Cast::Bitcast, raw_a, f32t);
        let sel1_i = m.select(entry, cond, raw_a, zero_i);
        let sel1_f = m.cast(entry, Cast::Bitcast, sel1_i, f32t);
        let sum_f = m.bin(entry, Bin::Add, sel1_f, half_f);
        let sum_i = m.cast(entry, Cast::Bitcast, sum_f, i32t);
        let sel2_i = m.select(entry, cond, sum_i, raw_b);
        let sel2_f = m.cast(entry, Cast::Bitcast, sel2_i, f32t);
        let prod_f = m.bin(entry, Bin::Mul, scale_f, sel2_f);
        let prod_i = m.cast(entry, Cast::Bitcast, prod_f, i32t);
        let final_i = m.select(entry, cond, prod_i, zero_i);
        let _ = a_f;
        m.call(entry, writes, vec![final_i, zero_i]);
        m.terminate(entry, Term::Ret);

        let expected: Vec<_> = [(0u32, 7u32), (1065353216, 99)]
            .into_iter()
            .map(|(a, b)| run(&m, &[a, b])[0].1[0])
            .collect();
        m.optimise(ALL);
        let selects = m.blocks[entry]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects, 1, "expected intermediate guarded selects to collapse");
        for ((a, b), want) in [(0u32, 7u32), (1065353216, 99)].into_iter().zip(expected) {
            assert_eq!(run(&m, &[a, b])[0].1[0], want);
        }
    }

    #[test]
    fn uniform_wave_read_lane_first_folds() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let main = m.function("main", fty, None, true);
        let entry = m.new_block();
        let k0 = m.i32(0);
        let k5 = m.i32(5);
        let gid = m.emit_dx_op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let scaled = m.bin(entry, Bin::Shl, gid, k5);
        let rd = m.emit_dx_op(
            entry,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[scaled],
        );
        let (_, _, writes, _) = {
            let _ = main;
            let write_ty = m.func_ty(void, vec![i32t, i32t]);
            m.ptr(write_ty);
            let wf = m.function("test.write", write_ty, Some(Attr::NoUnwind), false);
            ((), (), wf, ())
        };
        m.call(entry, writes, vec![rd, k0]);
        m.terminate(entry, Term::Ret);
        m.optimise(ALL);
        assert!(
            !m.blocks[entry].body.iter().any(|&id| {
                matches!(&m.insts[id as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32")
            }),
            "uniform waveReadLaneFirst should fold away"
        );
    }

    fn build_176b_interval_scan_module() -> Module {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4 = m.i32(4);
        let k5 = m.i32(5);
        let k64 = m.i32(64);
        let k176 = m.i32(176);
        let k4096 = m.i32(4096);
        let kneg1 = m.i32((-1i32) as u32);
        let bfalse = m.bool(false);
        let undef32 = m.undef(i32t);
        let k3_i8 = m.k(i8t, 8, 3);
        let res_ty = m.named_struct(
            "dx.types.ResRet.f32",
            vec![f32t, f32t, f32t, f32t, i32t],
        );
        let handle = m.emit_dx_op(
            entry,
            "createHandleFromHeap",
            Attr::ReadOnly,
            i32t,
            218,
            &[k0, k0, bfalse, bfalse],
        );
        let gid = m.emit_dx_op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let lid = m.emit_dx_op(entry, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[k0]);
        let gbase = m.bin(entry, Bin::Shl, gid, k5);
        let tid = m.bin(entry, Bin::Add, gbase, lid);
        let base = k4;
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let cbuf = m.emit_dx_op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cbuf_ty,
            59,
            &[handle, k0],
        );
        let count = m.extract(entry, cbuf, 0);
        let pre = m.new_block();
        let hdr = m.new_block();
        let latch = m.new_block();
        let found = m.new_block();
        let miss = m.new_block();
        let join = m.new_block();

        m.terminate(entry, Term::Br(pre));
        m.terminate(pre, Term::Br(hdr));

        let k_phi = m.phi(hdr, i32t);
        let i_phi = m.phi(hdr, i32t);
        let idx = m.bin(hdr, Bin::Add, i_phi, base);
        let off_mul = m.bin(hdr, Bin::Mul, idx, k176);
        let byte_off = m.bin(hdr, Bin::Add, off_mul, k64);
        let raw = m.emit_dx_op(
            hdr,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res_ty,
            139,
            &[handle, byte_off, undef32, k3_i8, k4],
        );
        let fs = m.extract(hdr, raw, 0);
        let start = m.cast(hdr, Cast::Bitcast, fs, i32t);
        let fl = m.extract(hdr, raw, 1);
        let len = m.cast(hdr, Cast::Bitcast, fl, i32t);
        let end = m.bin(hdr, Bin::Add, start, len);
        let c1 = m.cmp(hdr, pred::IULE, start, tid);
        let c2 = m.cmp(hdr, pred::IUGT, end, tid);
        let hit = m.bin(hdr, Bin::And, c1, c2);
        m.terminate(hdr, Term::CondBr(hit, found, latch));

        let next_i = m.bin(latch, Bin::Add, i_phi, k1);
        let dc = m.cmp(latch, pred::IUGE, next_i, count);
        let next_k = m.bin(latch, Bin::Add, k_phi, k1);
        let dl = m.cmp(latch, pred::IUGE, next_k, k4096);
        let exit = m.bin(latch, Bin::Or, dc, dl);
        m.terminate(latch, Term::CondBr(exit, miss, hdr));

        m.terminate(found, Term::Br(join));
        m.terminate(miss, Term::Br(join));
        let res = m.phi(join, i32t);
        m.set_phi(k_phi, vec![(k0, pre), (next_k, latch)]);
        m.set_phi(i_phi, vec![(k0, pre), (next_i, latch)]);
        m.set_phi(res, vec![(idx, found), (kneg1, miss)]);
        m.call(join, writes, vec![res, k0]);
        m.terminate(join, Term::Ret);
        m
    }

    #[test]
    fn wave32_cooperative_interval_scan_rewrites_176b_lookup() {
        let prev_wave32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(true));
        let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(false));
        let prev_nv = crate::emit::lower::TEST_HOST_NVIDIA.replace(Some(true));
        let mut m = build_176b_interval_scan_module();
        m.optimise(ALL);
        crate::emit::lower::TEST_HOST_NVIDIA.set(prev_nv);
        crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
        crate::emit::lower::TEST_HOST_WAVE32.set(prev_wave32);
        assert!(
            m.funcs.iter().any(|f| f.name == "dx.op.waveActiveBallot"),
            "expected cooperative interval scan rewrite to introduce waveActiveBallot on NVIDIA Wave32"
        );
    }

    #[test]
    fn interval_scan_rewrite_is_skipped_on_wave64() {
        let prev_wave32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
        let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(false));
        assert_eq!(crate::emit::lower::host_max_wave(), 64);
        assert!(!crate::emit::lower::host_uses_wave32());
        let mut m = build_176b_interval_scan_module();
        let rewrote = m.rewrite_interval_scan_loops();
        m.optimise(ALL);
        crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
        crate::emit::lower::TEST_HOST_WAVE32.set(prev_wave32);
        assert!(!rewrote, "rewrite_interval_scan_loops must not trigger on wave64 hosts");
        assert!(
            !m.funcs.iter().any(|f| f.name == "dx.op.waveActiveBallot"),
            "wave64 host must not receive wave32 cooperative ballot scan rewrite"
        );
    }

    #[test]
    fn interval_scan_rewrite_is_skipped_on_amd_without_explicit_wave32_and_unlocked_with_wave32() {
        let prev_wave32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(true));
        let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
        assert!(crate::emit::lower::host_uses_wave32());
        assert!(crate::emit::lower::host_is_amd());

        // Untagged (`wave_size == None`) on AMD must stay skipped even if host_uses_wave32() is true.
        let mut m = build_176b_interval_scan_module();
        let rewrote = m.rewrite_interval_scan_loops();
        m.optimise(ALL);
        assert!(!rewrote, "rewrite_interval_scan_loops must skip AMD hosts without guaranteed WaveSize(32)");
        assert!(
            !m.funcs.iter().any(|f| f.name == "dx.op.waveActiveBallot"),
            "AMD host must not receive untagged wave32 cooperative ballot scan rewrite"
        );

        // Explicit WaveSize(64) on AMD must also stay skipped.
        crate::emit::lower::TEST_HOST_WAVE32.set(Some(false));
        let mut m64 = build_176b_interval_scan_module();
        m64.set_wave_size(Some(64));
        assert!(!m64.rewrite_interval_scan_loops());

        // Explicit WaveSize(32) on AMD stays skipped to keep amdxc64 free of 0x887A0006 hangs.
        let mut m32 = build_176b_interval_scan_module();
        m32.set_wave_size(Some(32));
        assert!(
            !m32.rewrite_interval_scan_loops(),
            "rewrite_interval_scan_loops must stay NVIDIA-only and skip AMD even with WaveSize(32)"
        );

        // Partial thread group (< 32 or non-multiple of 32) must stay skipped even on NVIDIA Wave32.
        let prev_nv_partial = crate::emit::lower::TEST_HOST_NVIDIA.replace(Some(true));
        crate::emit::lower::TEST_HOST_AMD.set(Some(false));
        crate::emit::lower::TEST_HOST_WAVE32.set(Some(true));
        let mut m_partial = build_176b_interval_scan_module();
        m_partial.set_wave_size(Some(32));
        m_partial.set_partial_wave32_group(true);
        assert!(
            !m_partial.rewrite_interval_scan_loops(),
            "partial thread groups must not use 32-lane stride cooperative scan"
        );
        crate::emit::lower::TEST_HOST_NVIDIA.set(prev_nv_partial);

        // Intel Arc / WARP (`host_uses_wave32=true`, `host_amd=false`, `host_nvidia=false`):
        // untagged shaders may run at SIMD16/SIMD8/SIMD4 and MUST stay skipped.
        let prev_nv = crate::emit::lower::TEST_HOST_NVIDIA.replace(Some(false));
        crate::emit::lower::TEST_HOST_AMD.set(Some(false));
        crate::emit::lower::TEST_HOST_WAVE32.set(Some(true));
        let mut m_intel = build_176b_interval_scan_module();
        assert!(
            !m_intel.rewrite_interval_scan_loops(),
            "untagged shaders on Intel Arc / WARP must not assume 32-lane wave stride"
        );
        crate::emit::lower::TEST_HOST_NVIDIA.set(prev_nv);

        crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
        crate::emit::lower::TEST_HOST_WAVE32.set(prev_wave32);
    }

    #[test]
    fn invariant_wave_waterfall_loop_collapses() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let i64t = m.int(64);
        let f32t = m.float();
        let bfalse = m.bool(false);
        let btrue = m.bool(true);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k32 = m.k(i64t, 64, 32);
        let k256 = m.i32(256);
        let h_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let res_ty = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let coord = m.emit_dx_op(entry, "loadInput.f32", Attr::ReadNone, f32t, 4, &[k0, k0]);
        let d0 = m.emit_dx_op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k1, k0]);
        let d1 = m.emit_dx_op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k1, k1]);
        let d2 = m.emit_dx_op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k1]);
        let d3 = m.emit_dx_op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0]);
        let srv = m.emit_dx_op(
            entry,
            "createHandleFromHeap",
            Attr::ReadOnly,
            h_ty,
            218,
            &[k0, k0, bfalse, bfalse],
        );
        let smp = m.emit_dx_op(
            entry,
            "createHandleFromHeap",
            Attr::ReadOnly,
            h_ty,
            218,
            &[k1, btrue, bfalse, bfalse],
        );
        let z0 = m.cast(entry, Cast::ZExt, d0, i64t);
        let z1 = m.cast(entry, Cast::ZExt, d1, i64t);
        let s1 = m.bin(entry, Bin::Shl, z1, k32);
        let p0 = m.bin(entry, Bin::Or, z0, s1);
        let z2 = m.cast(entry, Cast::ZExt, d2, i64t);
        let z3 = m.cast(entry, Cast::ZExt, d3, i64t);
        let s3 = m.bin(entry, Bin::Shl, z3, k32);
        let p1 = m.bin(entry, Bin::Or, z2, s3);

        let hdr = m.new_block();
        let exit = m.new_block();
        m.terminate(entry, Term::Br(hdr));

        let i_phi = m.phi(hdr, i32t);
        let acc0 = m.phi(hdr, i32t);
        let acc1 = m.phi(hdr, i32t);
        let r0 = m.emit_dx_op(hdr, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[d0]);
        let r1 = m.emit_dx_op(hdr, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[d1]);
        let r2 = m.emit_dx_op(hdr, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[d2]);
        let r3 = m.emit_dx_op(hdr, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[d3]);
        let rz0 = m.cast(hdr, Cast::ZExt, r0, i64t);
        let rz1 = m.cast(hdr, Cast::ZExt, r1, i64t);
        let rs1 = m.bin(hdr, Bin::Shl, rz1, k32);
        let rp0 = m.bin(hdr, Bin::Or, rz0, rs1);
        let eq0 = m.cmp(hdr, pred::EQ, rp0, p0);
        let rz2 = m.cast(hdr, Cast::ZExt, r2, i64t);
        let rz3 = m.cast(hdr, Cast::ZExt, r3, i64t);
        let rs3 = m.bin(hdr, Bin::Shl, rz3, k32);
        let rp1 = m.bin(hdr, Bin::Or, rz2, rs3);
        let eq1 = m.cmp(hdr, pred::EQ, rp1, p1);
        let mcond = m.bin(hdr, Bin::And, eq0, eq1);
        let samp = m.emit_dx_op(
            hdr,
            "sampleLevel.f32",
            Attr::ReadOnly,
            res_ty,
            62,
            &[srv, smp, coord, coord, coord, coord, k0, k0, k0, coord],
        );
        let ex0 = m.extract(hdr, samp, 0);
        let ex1 = m.extract(hdr, samp, 1);
        let b0 = m.cast(hdr, Cast::Bitcast, ex0, i32t);
        let b1 = m.cast(hdr, Cast::Bitcast, ex1, i32t);
        let upd0 = m.select(hdr, mcond, b0, acc0);
        let upd1 = m.select(hdr, mcond, b1, acc1);
        let neg1 = m.bin(hdr, Bin::Xor, eq1, btrue);
        let nomatch = m.select(hdr, eq0, neg1, btrue);
        let i_next = m.bin(hdr, Bin::Add, i_phi, k1);
        let bound = m.cmp(hdr, pred::IULT, i_next, k256);
        let cont = m.bin(hdr, Bin::And, nomatch, bound);
        m.terminate(hdr, Term::CondBr(cont, hdr, exit));
        m.set_phi(i_phi, vec![(k0, entry), (i_next, hdr)]);
        m.set_phi(acc0, vec![(k0, entry), (upd0, hdr)]);
        m.set_phi(acc1, vec![(k1, entry), (upd1, hdr)]);

        let sum = m.bin(exit, Bin::Add, upd0, upd1);
        let _w = m.call(exit, writes, vec![sum, k0]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);
        let reached = m.reached();
        assert!(!reached[hdr], "waterfall loop header should be bypassed");
        let has_rlf = (0..m.blocks.len())
            .filter(|&b| reached[b])
            .flat_map(|b| m.blocks[b].body.iter().copied())
            .any(|id| m.wave_rlf_arg(V::Inst(id)).is_some());
        assert!(!has_rlf, "collapsed waterfall should leave no waveReadLaneFirst");
    }

    #[test]
    fn empty_wave_waterfall_spinloop_collapses() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4096 = m.i32(4096);
        let idx = m.emit_dx_op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0]);
        let hdr = m.new_block();
        let exit = m.new_block();
        m.terminate(entry, Term::Br(hdr));

        let i_phi = m.phi(hdr, i32t);
        let rlf = m.emit_dx_op(hdr, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[idx]);
        let eq = m.cmp(hdr, pred::EQ, rlf, idx);
        let i_next = m.bin(hdr, Bin::Add, i_phi, k1);
        let bound = m.cmp(hdr, pred::IUGE, i_next, k4096);
        let exit_cond = m.bin(hdr, Bin::Or, eq, bound);
        m.terminate(hdr, Term::CondBr(exit_cond, exit, hdr));
        m.set_phi(i_phi, vec![(k0, entry), (i_next, hdr)]);

        let _w = m.call(exit, writes, vec![idx, k0]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);
        let reached = m.reached();
        assert!(!reached[hdr], "empty waterfall spinloop should collapse");
    }

    #[test]
    fn folds_add_sub_shift_mask_bfrev_float_ops_and_uniform_heap_nu() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let f32t = m.float();
        let h_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let r_ty = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4 = m.i32(4);
        let k8 = m.i32(8);
        let k16 = m.i32(16);
        let k255 = m.i32(255);
        let k65535 = m.i32(65535);
        let k17336 = m.i32(17336);
        let bfalse = m.bool(false);
        let btrue = m.bool(true);

        let tid = m.emit_dx_op(
            entry,
            "threadId.i32",
            Attr::ReadNone,
            i32t,
            93,
            &[k0],
        );
        // (tid + 17336) - 17336 -> tid
        let add_k = m.bin(entry, Bin::Add, tid, k17336);
        let cancel_k = m.bin(entry, Bin::Sub, add_k, k17336);
        // zext(tid < 10) + (tid & 255) <= 256 -> ((x << 16) >> 16) -> x
        let cmp = m.cmp(entry, pred::IULT, cancel_k, k8);
        let z = m.cast(entry, Cast::ZExt, cmp, i32t);
        let lo = m.bin(entry, Bin::And, cancel_k, k255);
        let sum_bounded = m.bin(entry, Bin::Add, z, lo);
        let shl16 = m.bin(entry, Bin::Shl, sum_bounded, k16);
        let lshr16 = m.bin(entry, Bin::LShr, shl16, k16);
        // ((tid << 16) >> 16) & 65535 -> tid & 65535
        let shl_u = m.bin(entry, Bin::Shl, tid, k16);
        let lshr_u = m.bin(entry, Bin::LShr, shl_u, k16);
        let masked = m.bin(entry, Bin::And, lshr_u, k65535);
        // Bfrev(1) -> 0x80000000
        let bfrev = m.emit_dx_op(entry, "unary.i32", Attr::ReadNone, i32t, 30, &[k1]);

        // FMax / FMin / FMad
        let f1 = m.f32(1.0f32.to_bits());
        let f2 = m.f32(2.0f32.to_bits());
        let f3 = m.f32(3.0f32.to_bits());
        let fmax_const = m.emit_dx_op(entry, "binary.f32", Attr::ReadNone, f32t, 35, &[f1, f2]);
        let fmad_const =
            m.emit_dx_op(entry, "tertiary.f32", Attr::ReadNone, f32t, 46, &[f2, f3, fmax_const]);
        let f_in = m.cast(entry, Cast::SiToFp, tid, f32t);
        let fmax1 = m.emit_dx_op(entry, "binary.f32", Attr::ReadNone, f32t, 35, &[f_in, f1]);
        let fmax2 = m.emit_dx_op(entry, "binary.f32", Attr::ReadNone, f32t, 35, &[fmax1, f2]);
        let fmin1 = m.emit_dx_op(entry, "binary.f32", Attr::ReadNone, f32t, 36, &[fmax2, fmad_const]);
        let fmin2 = m.emit_dx_op(entry, "binary.f32", Attr::ReadNone, f32t, 36, &[fmin1, fmad_const]);
        let f_bits = m.cast(entry, Cast::Bitcast, fmin2, i32t);

        // Uniform heap handle with nonUniformIndex = true -> cleared to false
        let cbuf_h = m.emit_dx_op(
            entry,
            "createHandleFromHeap",
            Attr::ReadNone,
            h_ty,
            218,
            &[k0, bfalse, bfalse],
        );
        let cb_load = m.emit_dx_op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cbuf_ty,
            59,
            &[cbuf_h, k0],
        );
        let cb_w = m.extract(entry, cb_load, 0);
        let cb_idx = m.bin(entry, Bin::Add, cb_w, k4);
        let nu_h = m.emit_dx_op(
            entry,
            "createHandleFromHeap",
            Attr::ReadNone,
            h_ty,
            218,
            &[cb_idx, bfalse, btrue],
        );
        let ann = m.emit_dx_op(
            entry,
            "annotateHandle",
            Attr::ReadNone,
            h_ty,
            216,
            &[nu_h, k0],
        );
        let mask1 = m.i8(1);
        let buf = m.emit_dx_op(
            entry,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            r_ty,
            139,
            &[ann, lshr16, k0, mask1, k4],
        );
        let bw = m.extract(entry, buf, 0);

        let a1 = m.bin(entry, Bin::Add, bw, masked);
        let a2 = m.bin(entry, Bin::Add, a1, bfrev);
        let a3 = m.bin(entry, Bin::Add, a2, f_bits);
        let _w = m.call(entry, writes, vec![a3, k0]);
        m.terminate(entry, Term::Ret);
        let _ = i1t;

        m.optimise(ALL);

        let mut heap_calls = 0usize;
        let mut heap_nu_true = 0usize;
        let mut shl_count = 0usize;
        let mut lshr_count = 0usize;
        let mut bfrev_count = 0usize;
        let mut fmax_count = 0usize;
        let mut fmin_count = 0usize;
        let mut fmad_count = 0usize;
        let mut has_80000000 = false;
        let mut has_17336 = false;
        for &id in &m.blocks[entry].body {
            match &m.insts[id as usize].op {
                Op::Bin(Bin::Shl, _, _) => shl_count += 1,
                Op::Bin(Bin::LShr, _, _) => lshr_count += 1,
                Op::Bin(Bin::Add, _, k) | Op::Bin(Bin::Sub, _, k) => {
                    if m.int_k(*k) == Some((32, 0x8000_0000)) {
                        has_80000000 = true;
                    }
                    if m.int_k(*k) == Some((32, 17336)) {
                        has_17336 = true;
                    }
                }
                Op::Call(f, args) => match m.funcs[*f as usize].name.as_str() {
                    "dx.op.createHandleFromHeap" => {
                        heap_calls += 1;
                        if args.get(3).is_some_and(|&nu| m.int_k(nu) == Some((1, 1))) {
                            heap_nu_true += 1;
                        }
                    }
                    "dx.op.unary.i32" => bfrev_count += 1,
                    "dx.op.binary.f32" => {
                        if m.int_k(args[0]) == Some((32, 35)) {
                            fmax_count += 1;
                        } else if m.int_k(args[0]) == Some((32, 36)) {
                            fmin_count += 1;
                        }
                    }
                    "dx.op.tertiary.f32" => fmad_count += 1,
                    _ => {}
                },
                _ => {}
            }
        }
        assert!(!has_17336, "17336 add/sub pair should cancel");
        assert_eq!(shl_count, 0, "both shl(16) should fold away");
        assert_eq!(lshr_count, 0, "both lshr(16) should fold away");
        assert_eq!(bfrev_count, 0, "Bfrev(1) should constant fold");
        assert!(has_80000000, "folded Bfrev(1) constant 0x80000000 should be used");
        assert_eq!(fmax_count, 1, "nested FMax should collapse to one");
        assert_eq!(fmin_count, 1, "redundant FMin should collapse to one");
        assert_eq!(fmad_count, 0, "constant FMad should fold");
        assert!(heap_calls >= 1);
        assert_eq!(heap_nu_true, 0, "wave-uniform heap handle should clear nonUniformIndex");
    }

    #[test]
    fn folds_urem_pow2_add_low_mask_umin_cmp0_and_bool_selects() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let k0 = m.i32(0);
        let kneg1 = m.k(i32t, 32, u64::from(u32::MAX));
        let kneg32 = m.k(i32t, 32, u64::from((-32i32) as u32));
        let k32 = m.i32(32);
        let k4096 = m.i32(4096);
        let bfalse = m.bool(false);
        let btrue = m.bool(true);

        let tid = m.emit_dx_op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let lane = m.emit_dx_op(entry, "waveGetLaneIndex", Attr::ReadNone, i32t, 111, &[]);
        // ((tid & -32) + (lane & 31)) % 32 -> (lane & 31)
        let aligned = m.bin(entry, Bin::And, tid, kneg32);
        let k31 = m.k(i32t, 32, 31);
        let lane_bound = m.bin(entry, Bin::And, lane, k31);
        let sum = m.bin(entry, Bin::Add, aligned, lane_bound);
        let urem = m.bin(entry, Bin::URem, sum, k32);

        // cmp ne (UMin(tid, 4096)), 0 inside known != 0 branch -> folds
        let not_zero = m.cmp(entry, pred::EQ, tid, k0);
        let nz_blk = m.new_block();
        let join = m.new_block();
        m.terminate(entry, Term::CondBr(not_zero, join, nz_blk));

        let umin_z = m.emit_dx_op(nz_blk, "binary.i32", Attr::ReadNone, i32t, 40, &[tid, k4096]);
        let cmp_umin = m.cmp(nz_blk, pred::NE, umin_z, k0);
        // select(c, -1, 0) == -1 -> c, plus select(c, false, true), select(c, true, x), select(c, x, false)
        let extra_c = m.cmp(nz_blk, pred::IULT, tid, k32);
        let neg_or_zero = m.select(nz_blk, cmp_umin, kneg1, k0);
        let is_neg = m.cmp(nz_blk, pred::EQ, neg_or_zero, kneg1);
        let inv = m.select(nz_blk, is_neg, bfalse, btrue);
        let or_x = m.select(nz_blk, inv, btrue, extra_c);
        let and_x = m.select(nz_blk, or_x, extra_c, bfalse);
        let sel_z = m.cast(nz_blk, Cast::ZExt, and_x, i32t);
        m.terminate(nz_blk, Term::Br(join));

        let phi_b = m.phi(join, i1t);
        m.set_phi(phi_b, vec![(btrue, entry), (and_x, nz_blk)]);
        let phi_res = m.phi(join, i32t);
        m.set_phi(phi_res, vec![(k0, entry), (sel_z, nz_blk)]);
        let out = m.bin(join, Bin::Add, urem, phi_res);
        let _w = m.call(join, writes, vec![out, k0]);
        m.terminate(join, Term::Ret);

        m.optimise(ALL);

        let reached = m.reached();
        for (bi, blk) in m.blocks.iter().enumerate() {
            if !reached[bi] {
                continue;
            }
            for &id in &blk.body {
                assert!(
                    !matches!(m.insts[id as usize].op, Op::Bin(Bin::URem, _, _)),
                    "URem pow2 should lower to And"
                );
                if matches!(m.insts[id as usize].op, Op::Select(..)) {
                    panic!("i1 selects and cmp_umin select should all simplify away");
                }
            }
        }
    }

    #[test]
    fn folds_pow2_udiv_xor_select_unary_bits_and_wave32_ballot() {
        let before = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(true));
        let result = std::panic::catch_unwind(|| {
            let Kit {
                mut m,
                b: entry,
                writes,
                ..
            } = kit();
            let i32t = m.int(32);
            let four = m.named_struct("dx.types.fouri32", vec![i32t; 4]);
            let k0 = m.i32(0);
            let k1 = m.i32(1);
            let k8 = m.i32(8);
            let k32 = m.i32(32);
            let k_dead = m.k(i32t, 32, 0x0000_00F0);
            let btrue = m.bool(true);
            let bfalse = m.bool(false);

            let tid = m.emit_dx_op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
            let tid2 = m.emit_dx_op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k1]);
            let lane = m.emit_dx_op(entry, "waveGetLaneIndex", Attr::ReadNone, i32t, 111, &[]);
            let lane_uge_32 = m.cmp(entry, pred::IUGE, lane, k32);
            let div8 = m.bin(entry, Bin::UDiv, tid, k8);

            let ballot = m.emit_dx_op(entry, "waveActiveBallot", Attr::NoUnwind, four, 116, &[btrue]);
            let hi = m.extract(entry, ballot, 1);
            let lo = m.extract(entry, ballot, 0);
            let c = m.cmp(entry, pred::IULT, tid, k32);
            let s0 = m.select(entry, c, k0, lo);
            let s1 = m.select(entry, c, lo, k0);
            let cb0 = m.emit_dx_op(entry, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[s0]);
            let cb1 = m.emit_dx_op(entry, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[s1]);
            let sum_cb = m.bin(entry, Bin::Add, cb0, cb1);
            let any_set = m.cmp(entry, pred::NE, sum_cb, k0);

            let c_neg = m.bin(entry, Bin::Xor, c, btrue);
            let c2 = m.cmp(entry, pred::IULT, tid2, k32);
            let sel_not = m.select(entry, c_neg, bfalse, c2);
            let sel_not_neg = m.bin(entry, Bin::Xor, sel_not, btrue);
            let taut = m.bin(entry, Bin::Or, sel_not, sel_not_neg);

            let fbl0 = m.emit_dx_op(entry, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[k0]);
            let fbl4 = m.emit_dx_op(entry, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[k_dead]);

            let sel_not_i = m.cast(entry, Cast::ZExt, sel_not, i32t);
            let any_set_i = m.cast(entry, Cast::ZExt, any_set, i32t);
            let lane_guard_i = m.select(entry, lane_uge_32, k32, k8);
            let taut_i = m.select(entry, taut, k1, hi);

            let _w0 = m.call(entry, writes, vec![div8, hi]);
            let _w1 = m.call(entry, writes, vec![any_set_i, sel_not_i]);
            let _w2 = m.call(entry, writes, vec![lane_guard_i, taut_i]);
            let _w3 = m.call(entry, writes, vec![fbl0, fbl4]);
            m.terminate(entry, Term::Ret);

            m.optimise(ALL);

            let mut saw_lshr = false;
            let body = &m.blocks[entry].body;
            for &id in body {
                let op = &m.insts[id as usize].op;
                if let Op::Bin(Bin::LShr, _, sh) = op
                    && m.int_k(*sh) == Some((32, 3))
                {
                    saw_lshr = true;
                }
                assert!(!matches!(op, Op::Bin(Bin::UDiv, _, _)), "pow2 UDiv should lower to LShr");
                assert!(!matches!(op, Op::Extract(_, 1)), "Wave32 ballot extract 1 should fold to 0");
                if let Op::Call(f, args) = op
                    && m.funcs[*f as usize].name == "dx.op.unaryBits.i32"
                {
                    panic!("all unaryBits (countbits + const FirstbitLo) should fold or be eliminated, found {:?}", args);
                }
                assert!(!matches!(op, Op::Select(..)), "inverted/constant i1 select and lane_uge_32 select should fold");
            }
            assert!(saw_lshr, "div8 should become lshr by 3");
        });
        crate::emit::lower::TEST_HOST_WAVE32.set(before);
        result.unwrap();
    }

    #[test]
    fn wave_uniform_tracks_srv_loads_and_uniform_phis_and_rejects_divergent_phis() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let h_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let r_ty = m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let i8t = m.int(8);
        let k8_0 = m.i8(0);
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k11 = m.i32(11);
        let u_undef = m.undef(i32t);
        let mask1 = m.i8(1);
        let k4 = m.i32(4);
        let k32 = m.i32(32);
        let bfalse = m.bool(false);
        let btrue = m.bool(true);
        let props = m.aggregate(props_ty, &[k11, k0]);
        let bind = m.aggregate(bind_ty, &[k0, k0, k0, k8_0]);

        let gid = m.emit_dx_op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let tid = m.emit_dx_op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let srv_b = m.emit_dx_op(entry, "createHandleFromBinding", Attr::ReadNone, h_ty, 217, &[bind, k0, bfalse]);
        let srv_h = m.emit_dx_op(entry, "annotateHandle", Attr::ReadNone, h_ty, 216, &[srv_b, props]);

        // Uniform diamond: uniform groupId branch + uniform SRV rawBufferLoad -> Phi -> uniform heap index.
        let uni_c = m.cmp(entry, pred::NE, gid, k0);
        let u_left = m.new_block();
        let u_right = m.new_block();
        let u_join = m.new_block();
        m.terminate(entry, Term::CondBr(uni_c, u_left, u_right));

        let off_l = m.bin(u_left, Bin::Shl, gid, k4);
        let load_l = m.emit_dx_op(u_left, "rawBufferLoad.i32", Attr::ReadOnly, r_ty, 139, &[srv_h, off_l, u_undef, mask1, k4]);
        let val_l = m.extract(u_left, load_l, 0);
        m.terminate(u_left, Term::Br(u_join));

        let load_r = m.emit_dx_op(u_right, "rawBufferLoad.i32", Attr::ReadOnly, r_ty, 139, &[srv_h, k32, u_undef, mask1, k4]);
        let val_r = m.extract(u_right, load_r, 0);
        m.terminate(u_right, Term::Br(u_join));

        let phi_u = m.phi(u_join, i32t);
        m.set_phi(phi_u, vec![(val_l, u_left), (val_r, u_right)]);
        let nu_cleared = m.emit_dx_op(u_join, "createHandleFromHeap", Attr::ReadNone, h_ty, 218, &[phi_u, bfalse, btrue]);
        let ann_u = m.emit_dx_op(u_join, "annotateHandle", Attr::ReadNone, h_ty, 216, &[nu_cleared, props]);
        let use_u = m.emit_dx_op(u_join, "rawBufferLoad.i32", Attr::ReadOnly, r_ty, 139, &[ann_u, k0, u_undef, mask1, k4]);
        let use_u0 = m.extract(u_join, use_u, 0);

        // Divergent diamond: divergent threadId branch joining constant inputs -> Phi must stay non-uniform.
        let div_c = m.cmp(u_join, pred::NE, tid, k0);
        let d_left = m.new_block();
        let d_right = m.new_block();
        let d_join = m.new_block();
        m.terminate(u_join, Term::CondBr(div_c, d_left, d_right));
        m.terminate(d_left, Term::Br(d_join));
        m.terminate(d_right, Term::Br(d_join));

        let phi_d = m.phi(d_join, i32t);
        m.set_phi(phi_d, vec![(k0, d_left), (k1, d_right)]);
        let nu_kept = m.emit_dx_op(d_join, "createHandleFromHeap", Attr::ReadNone, h_ty, 218, &[phi_d, bfalse, btrue]);
        let ann_d = m.emit_dx_op(d_join, "annotateHandle", Attr::ReadNone, h_ty, 216, &[nu_kept, props]);
        let use_d = m.emit_dx_op(d_join, "rawBufferLoad.i32", Attr::ReadOnly, r_ty, 139, &[ann_d, k0, u_undef, mask1, k4]);
        let use_d0 = m.extract(d_join, use_d, 0);
        let _w = m.call(d_join, writes, vec![use_u0, use_d0]);
        m.terminate(d_join, Term::Ret);

        m.optimise(ALL);

        let heap_nu_flag = |b_idx: usize| -> Option<bool> {
            m.blocks[b_idx].body.iter().find_map(|&id| {
                if let Op::Call(f, args) = &m.insts[id as usize].op
                    && m.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                    && let Some(&nu) = args.get(3)
                    && let Some((1, v)) = m.int_k(nu)
                {
                    return Some(v != 0);
                }
                None
            })
        };
        assert_eq!(heap_nu_flag(u_join), Some(false), "uniform SRV + uniform Phi should clear nonUniformIndex");
        assert_eq!(heap_nu_flag(d_join), Some(true), "divergent diamond Phi must keep nonUniformIndex=true");
    }

    #[test]
    fn wave_uniform_and_rlf_fold_collapse_helper_lane_select() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k8 = m.i32(8);

        let lp = m.new_block();
        let exit = m.new_block();
        m.terminate(entry, Term::Br(lp));

        let idx = m.phi(lp, i32t);
        let rlf = m.emit_dx_op(lp, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[idx]);
        let helper = m.emit_dx_op(lp, "isHelperLane.i1", Attr::ReadNone, i1t, 221, &[]);
        let sel = m.select(lp, helper, idx, rlf);
        let next = m.bin(lp, Bin::Add, sel, k1);
        m.set_phi(idx, vec![(k0, entry), (next, lp)]);
        let done = m.cmp(lp, pred::IULT, next, k8);
        m.terminate(lp, Term::CondBr(done, lp, exit));

        let _w = m.call(exit, writes, vec![next, k0]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);

        for b in [entry, lp, exit] {
            for &id in &m.blocks[b].body {
                if let Op::Call(f, _) = &m.insts[id as usize].op {
                    let name = &m.funcs[*f as usize].name;
                    assert!(
                        !name.starts_with("dx.op.waveReadLaneFirst"),
                        "uniform helper-lane RLF select should fold away, found {name}"
                    );
                    assert_ne!(name, "dx.op.isHelperLane.i1", "isHelperLane guard should fold away");
                }
            }
        }
    }

    #[test]
    fn select_facts_and_or_pairs_collapse_exec_chains() {
        let Kit {
            mut m,
            b: entry,
            reads,
            writes,
            ..
        } = kit();
        let kt = m.bool(true);
        let kf = m.bool(false);
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k2 = m.i32(2);

        let guard = m.call(entry, reads, vec![k0, k1]);
        let a = m.cmp(entry, pred::NE, guard, k0);
        let b = m.cmp(entry, pred::NE, guard, k1);
        let not_b = m.bin(entry, Bin::Xor, b, kt);
        // !a || !b == false on false branch => both `a` and `b` hold.
        let exit_cond = m.select(entry, a, not_b, kt);
        let body = m.new_block();
        let early = m.new_block();
        m.terminate(entry, Term::CondBr(exit_cond, early, body));
        m.terminate(early, Term::Ret);

        let g2 = m.call(body, reads, vec![k1, k0]);
        let p = m.cmp(body, pred::EQ, g2, k0);
        let q = m.cmp(body, pred::EQ, g2, k1);
        let not_q = m.bin(body, Bin::Xor, q, kt);
        // !p && !q == false on false branch => `p || q` holds.
        let pair_cond = m.select(body, p, kf, not_q);
        let inner = m.new_block();
        m.terminate(body, Term::CondBr(pair_cond, early, inner));

        let x = m.call(inner, reads, vec![k2, k0]);
        let flag = m.cmp(inner, pred::EQ, x, k2);
        let and_inner = m.bin(inner, Bin::And, q, flag);
        let sel_or = m.select(inner, p, flag, and_inner);
        let exec_and = m.bin(inner, Bin::And, b, sel_or);
        let exec_final = m.bin(inner, Bin::And, a, exec_and);
        let out = m.select(inner, exec_final, x, k0);
        let _w = m.call(inner, writes, vec![out, k0]);
        m.terminate(inner, Term::Ret);

        m.optimise(ALL);

        let writes_arg = m.blocks[inner]
            .body
            .iter()
            .rev()
            .find_map(|&id| match &m.insts[id as usize].op {
                Op::Call(_, args) => Some(args[0]),
                _ => None,
            })
            .unwrap();
        let V::Inst(si) = writes_arg else { panic!("expected select") };
        assert!(
            matches!(m.insts[si as usize].op, Op::Select(c, t, f) if c == flag && t == x && f == k0),
            "expected select and or-pair chain to collapse directly to `flag`"
        );
    }

    #[test]
    fn reconvergent_divergent_branch_in_loop_preserves_uniform_counter_phi() {
        let Kit {
            mut m,
            b: entry,
            reads,
            writes,
            ..
        } = kit();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let k0 = m.i32(0);
        let k1 = m.i32(1);

        let start = m.emit_dx_op(entry, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[k0]);
        let limit = m.emit_dx_op(entry, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[k1]);
        let hdr = m.new_block();
        let body = m.new_block();
        let arm_t = m.new_block();
        let arm_f = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        m.terminate(entry, Term::Br(hdr));

        let idx = m.phi(hdr, i32t);
        let rlf = m.emit_dx_op(hdr, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[idx]);
        let helper = m.emit_dx_op(hdr, "isHelperLane.i1", Attr::ReadNone, i1t, 221, &[]);
        let uni_idx = m.select(hdr, helper, idx, rlf);
        let next = m.bin(hdr, Bin::Add, uni_idx, k1);
        let more = m.cmp(hdr, pred::IULT, uni_idx, limit);
        m.terminate(hdr, Term::CondBr(more, body, exit));

        // Divergent if/else diamond inside loop that reconverges cleanly at `latch`.
        let lane_val = m.call(body, reads, vec![uni_idx, k0]);
        let div_cond = m.cmp(body, pred::EQ, lane_val, k0);
        m.terminate(body, Term::CondBr(div_cond, arm_t, arm_f));
        let _wt = m.call(arm_t, writes, vec![uni_idx, k0]);
        m.terminate(arm_t, Term::Br(latch));
        let _wf = m.call(arm_f, writes, vec![uni_idx, k1]);
        m.terminate(arm_f, Term::Br(latch));
        m.terminate(latch, Term::Br(hdr));

        m.set_phi(idx, vec![(start, entry), (next, latch)]);
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);

        for b in [entry, hdr, body, arm_t, arm_f, latch, exit] {
            for &id in &m.blocks[b].body {
                if let Op::Call(f, _) = &m.insts[id as usize].op {
                    let name = &m.funcs[*f as usize].name;
                    assert!(
                        !name.starts_with("dx.op.waveReadLaneFirst"),
                        "uniform loop counter Phi with reconvergent inner branch should fold {name}"
                    );
                }
            }
        }
    }

    #[test]
    fn divergent_cbuffer_load_keeps_wave_read_lane_first() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let h_ty = m.named_struct("dx.types.Handle", vec![i32t]);
        let k0 = m.i32(0);
        let bfalse = m.bool(false);

        let tid = m.emit_dx_op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let h = m.emit_dx_op(entry, "createHandleFromHeap", Attr::ReadNone, h_ty, 218, &[k0, bfalse, bfalse]);
        let cb = m.emit_dx_op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, cbuf_ty, 59, &[h, tid]);
        let w0 = m.extract(entry, cb, 0);
        let rlf = m.emit_dx_op(entry, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[w0]);
        let _w = m.call(entry, writes, vec![rlf, k0]);
        m.terminate(entry, Term::Ret);

        m.optimise(ALL);
        let has_rlf = m.blocks[entry]
            .body
            .iter()
            .any(|&id| m.wave_rlf_arg(V::Inst(id)).is_some());
        assert!(has_rlf, "divergent cbufferLoadLegacy row must not fold waveReadLaneFirst");
    }

    #[test]
    fn fixed_reuses_reads_across_blocks_only_without_buffer_stores() {
        for has_store in [false, true] {
            let Diamond {
                k: Kit { mut m, b, reads, writes, .. },
                x,
                y,
                other,
                join,
                ..
            } = diamond();
            let i32t = m.int(32);
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let store_out = m.function("dx.op.storeOutput.i32", fty, Some(Attr::NoUnwind), false);
            let first = m.call(b, reads, vec![x, y]);
            if has_store {
                m.call(other, writes, vec![x, y]);
            }
            let second = m.call(join, reads, vec![x, y]);
            m.call(join, store_out, vec![first, second]);
            m.optimise(FIXED);
            let out_args = m.blocks[join]
                .body
                .iter()
                .find_map(|&i| match &m.insts[i as usize].op {
                    Op::Call(g, args) if m.funcs[*g as usize].name == "dx.op.storeOutput.i32" => {
                        Some(args.clone())
                    }
                    _ => None,
                })
                .unwrap();
            assert_eq!(out_args, vec![first, if has_store { second } else { first }]);
        }
    }

    #[test]
    fn divergent_guarded_interval_scan_is_not_rewritten() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4 = m.i32(4);
        let k5 = m.i32(5);
        let k64 = m.i32(64);
        let k176 = m.i32(176);
        let kneg1 = m.i32((-1i32) as u32);
        let bfalse = m.bool(false);
        let undef32 = m.undef(i32t);
        let k3_i8 = m.k(i8t, 8, 3);
        let res_ty = m.named_struct(
            "dx.types.ResRet.f32",
            vec![f32t, f32t, f32t, f32t, i32t],
        );
        let handle = m.emit_dx_op(
            entry,
            "createHandleFromHeap",
            Attr::ReadOnly,
            i32t,
            218,
            &[k0, k0, bfalse, bfalse],
        );
        let gid = m.emit_dx_op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let lid = m.emit_dx_op(entry, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[k0]);
        let gbase = m.bin(entry, Bin::Shl, gid, k5);
        let tid = m.bin(entry, Bin::Add, gbase, lid);
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let cbuf = m.emit_dx_op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cbuf_ty,
            59,
            &[handle, k0],
        );
        let count = m.extract(entry, cbuf, 0);
        let div_guard = m.cmp(entry, pred::NE, lid, k0);
        let pre = m.new_block();
        let hdr = m.new_block();
        let latch = m.new_block();
        let found = m.new_block();
        let miss = m.new_block();
        let join = m.new_block();
        let outer_exit = m.new_block();

        m.terminate(entry, Term::CondBr(div_guard, pre, outer_exit));
        m.terminate(pre, Term::Br(hdr));

        let i_phi = m.phi(hdr, i32t);
        let idx = m.bin(hdr, Bin::Add, i_phi, k4);
        let off_mul = m.bin(hdr, Bin::Mul, idx, k176);
        let byte_off = m.bin(hdr, Bin::Add, off_mul, k64);
        let raw = m.emit_dx_op(
            hdr,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res_ty,
            139,
            &[handle, byte_off, undef32, k3_i8, k4],
        );
        let fs = m.extract(hdr, raw, 0);
        let start = m.cast(hdr, Cast::Bitcast, fs, i32t);
        let fl = m.extract(hdr, raw, 1);
        let len = m.cast(hdr, Cast::Bitcast, fl, i32t);
        let end = m.bin(hdr, Bin::Add, start, len);
        let c1 = m.cmp(hdr, pred::IULE, start, tid);
        let c2 = m.cmp(hdr, pred::IUGT, end, tid);
        let hit = m.bin(hdr, Bin::And, c1, c2);
        m.terminate(hdr, Term::CondBr(hit, found, latch));

        let next_i = m.bin(latch, Bin::Add, i_phi, k1);
        let dc = m.cmp(latch, pred::IUGE, next_i, count);
        m.terminate(latch, Term::CondBr(dc, miss, hdr));

        m.terminate(found, Term::Br(join));
        m.terminate(miss, Term::Br(join));
        let res = m.phi(join, i32t);
        m.set_phi(i_phi, vec![(k0, pre), (next_i, latch)]);
        m.set_phi(res, vec![(idx, found), (kneg1, miss)]);
        m.call(join, writes, vec![res, k0]);
        m.terminate(join, Term::Br(outer_exit));
        m.terminate(outer_exit, Term::Ret);

        m.optimise(ALL);
        assert!(
            !m.funcs.iter().any(|f| f.name == "dx.op.waveActiveBallot"),
            "divergent-guarded interval scan must not be rewritten to waveActiveBallot"
        );
    }

    fn build_random_module(seed: u64) -> Module {
        let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ptr_i8 = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);

        let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(f_bind_ty);
        let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);

        let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(f_ann_ty);
        let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);

        let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);

        let f_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

        let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(f_bin_ty);
        let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::ReadOnly), false);

        // Unused function + unused constant table to exercise DEAD cleanup.
        let f_dead_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(f_dead_ty);
        let _f_dead = m.function("dx.op.unusedHelper", f_dead_ty, Some(Attr::ReadNone), false);
        let arr_ty = m.array(4, i32t);
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let c3 = m.i32(3);
        let tbl_init = m.aggregate(arr_ty, &[c0, c1, c2, c3]);
        let live_tbl = m.constant_global("live_tbl", tbl_init);
        let _dead_tbl = m.constant_global("dead_tbl", tbl_init);
        let lds = m.global("lds", arr_ty, 3);

        let b_entry = m.new_block();
        let b_then = m.new_block();
        let b_else = m.new_block();
        let b_join = m.new_block();
        let b_loop = m.new_block();
        let b_exit = m.new_block();

        let slot = m.i32(u32::from(SLOT_TABLES));
        let space = m.i32(ROOT_CBV_SPACE);
        let srv_cls = m.i8(0);
        let uav_cls = m.i8(1);
        let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
        let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
        let c11 = m.i32(11);
        let c16 = m.i32(16);
        let op_bind = m.i32(217);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let op_bin = m.i32(40);
        let op_wave = m.i32(118);
        let b_false = m.bool(false);
        let props = m.aggregate(props_ty, &[c11, c0]);
        let h_raw = m.call(b_entry, f_bind, vec![op_bind, bind_srv, slot, b_false]);
        let h_srv = m.call(b_entry, f_ann, vec![op_ann, h_raw, props]);
        let h_uav_raw = m.call(b_entry, f_bind, vec![op_bind, bind_uav, c1, b_false]);
        let h_uav = m.call(b_entry, f_ann, vec![op_ann, h_uav_raw, props]);

        let undef = m.undef(i32t);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let mut pool: Vec<V> = vec![c0, c1, c2, c3];

        // Entry: fixed loads, ALU, branch facts (And / Cmp).
        for k in 0..8 {
            let off = m.i32(((next() % 4) as u32) * 4);
            let r = m.call(b_entry, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
            let v = m.extract(b_entry, r, (k % 4) as u32);
            pool.push(v);
        }
        let cmp_a = m.cmp(b_entry, pred::IULT, pool[4], pool[5]);
        let cmp_b = m.cmp(b_entry, pred::NE, pool[6], c0);
        let cond = m.bin(b_entry, Bin::And, cmp_a, cmp_b);
        m.terminate(b_entry, Term::CondBr(cond, b_then, b_else));

        // Both branches emit redundant ALU, opposite compares, selects, casts, GEPs, loads, waves.
        let mut branch_out = [c0; 2];
        for (bi, &blk) in [b_then, b_else].iter().enumerate() {
            let mut local = pool.clone();
            for _ in 0..24 {
                let a = local[next() as usize % local.len()];
                let b = local[next() as usize % local.len()];
                let v = match next() % 8 {
                    0 => m.bin(blk, Bin::Add, a, b),
                    1 => m.bin(blk, Bin::Xor, a, b),
                    2 => m.bin(blk, Bin::And, a, b),
                    3 => {
                        let f = m.cast(blk, Cast::Bitcast, a, f32t);
                        m.cast(blk, Cast::Bitcast, f, i32t)
                    }
                    4 => {
                        let c = m.cmp(blk, pred::IUGE, pool[4], pool[5]);
                        m.select(blk, c, a, b)
                    }
                    5 => {
                        let off = m.i32(((next() % 4) as u32) * 4);
                        let r = m.call(blk, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
                        m.extract(blk, r, 0)
                    }
                    6 => m.call(blk, f_bin, vec![op_bin, a, b]),
                    _ => {
                        let p = m.element(blk, live_tbl, c1);
                        m.load(blk, p)
                    }
                };
                local.push(v);
            }
            let last_v = *local.last().unwrap();
            let w1 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let w2 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let sum = m.bin(blk, Bin::Add, w1, w2);
            if bi == 0 && seed.is_multiple_of(2) {
                let p = m.element(blk, lds, c0);
                m.store(blk, p, sum);
            }
            branch_out[bi] = sum;
            m.terminate(blk, Term::Br(b_join));
        }

        // Duplicate phis in join block -> REUSE deduplicates them.
        let p1 = m.phi(b_join, i32t);
        let p2 = m.phi(b_join, i32t);
        m.set_phi(p1, vec![(branch_out[0], b_then), (branch_out[1], b_else)]);
        m.set_phi(p2, vec![(branch_out[1], b_else), (branch_out[0], b_then)]);
        let joined = m.bin(b_join, Bin::Add, p1, p2);
        // Constant branch on some seeds to exercise prune().
        if seed.is_multiple_of(3) {
            let always = m.bool(true);
            m.terminate(b_join, Term::CondBr(always, b_loop, b_exit));
        } else {
            m.terminate(b_join, Term::Br(b_loop));
        }

        // Loop with induction phi + invariant table read.
        let l_phi = m.phi(b_loop, i32t);
        let inv_r = m.call(b_loop, f_load, vec![op_load, h_srv, c0, undef, mask15, four]);
        let inv_v = m.extract(b_loop, inv_r, 0);
        let l_next = m.bin(b_loop, Bin::Add, l_phi, inv_v);
        let l_cmp = m.cmp(b_loop, pred::IULT, l_next, c16);
        m.set_phi(l_phi, vec![(joined, b_join), (l_next, b_loop)]);
        m.terminate(b_loop, Term::CondBr(l_cmp, b_loop, b_exit));

        let exit_phi = m.phi(b_exit, i32t);
        if seed.is_multiple_of(3) {
            m.set_phi(exit_phi, vec![(joined, b_join), (l_next, b_loop)]);
        } else {
            m.set_phi(exit_phi, vec![(l_next, b_loop)]);
        }
        m.call(
            b_exit,
            f_store,
            vec![op_store, h_uav, c0, undef, exit_phi, exit_phi, exit_phi, exit_phi, mask15, four],
        );
        m.terminate(b_exit, Term::Ret);
        m
    }

    #[test]
    fn optimise_usage_and_write_are_deterministic_across_random_modules() {
        for seed in 0..50u64 {
            let mut m1 = build_random_module(seed);
            let mut m2 = build_random_module(seed);
            m1.optimise(ALL);
            m2.optimise(ALL);
            assert_eq!(m1.usage(), m2.usage());
            m1.single_latches();
            m2.single_latches();
            let b1 = m1.write();
            let b2 = m2.write();
            assert_eq!(b1, b2, "non-deterministic output on seed {seed}");
            assert!(b1.starts_with(b"BC\xC0\xDE"));
            // Unused helper function & unused constant table must be dropped.
            assert!(!m1.funcs.iter().any(|f| f.name == "dx.op.unusedHelper"));
            assert!(!m1.globals.iter().any(|g| g.name == "dead_tbl"));
        }
    }

    #[test]
    #[ignore = "release microbenchmark"]
    fn benchmark_bitcode_opt_and_write() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1) Print combined digest of 50 seeded modules (for cross-branch bit-exact checks).
        let mut digest = blake3::Hasher::new();
        for seed in 0..50u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let u = m.usage();
            m.single_latches();
            let bytes = m.write();
            digest.update(&[
                u8::from(u.wave_ops),
                u8::from(u.int64),
                u8::from(u.typed_uav_loads),
                u8::from(u.heap_views),
                u8::from(u.heap_samplers),
                u8::from(u.atomic64),
            ]);
            digest.update(&(bytes.len() as u64).to_le_bytes());
            digest.update(&bytes);
        }
        println!("50-module blake3={}", digest.finalize().to_hex());

        // 2) Benchmark building + optimising + writing 2,000 complex modules.
        let t0 = Instant::now();
        let mut total_bytes = 0usize;
        for seed in 0..2_000u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let _ = black_box(m.usage());
            m.single_latches();
            total_bytes += black_box(m.write()).len();
        }
        let elapsed_mod = t0.elapsed();

        // 3) Benchmark large single-shader lowering + opt + write (200 shaders Г— 400 loop steps).
        let mut big_digest = blake3::Hasher::new();
        let t1 = Instant::now();
        let mut big_bytes = 0usize;
        for k in 0..200u32 {
            let mut s = crate::emit::shader::Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let h_srv = s.root_srv_handle(0);
            let h_uav = s.root_uav_handle(1);
            let undef = s.m.undef(s.t.i32);
            let mask = s.m.i8(15);
            let four = s.m.i32(4);
            let mut acc = s.m.i32(k);
            for step in 0..400u32 {
                let off = s.m.i32((step % 32) * 4);
                let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[h_srv, off, undef, mask, four]);
                let v0 = s.m.extract(b, r, 0);
                let v1 = s.m.extract(b, r, 1);
                let m0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let m1 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let sum = s.m.bin(b, Bin::Add, m0, m1);
                acc = s.m.bin(b, Bin::Xor, acc, sum);
            }
            let out_off = s.m.i32(0);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[h_uav, out_off, undef, acc, acc, acc, acc, mask, four]);
            s.m.terminate(b, Term::Ret);
            let dxil = black_box(s.finish());
            if k < 4 {
                big_digest.update(&dxil);
            }
            big_bytes += dxil.len();
        }
        let elapsed_big = t1.elapsed();
        println!("large-shader blake3={}", big_digest.finalize().to_hex());

        println!(
            "2000 complex modules (build+opt+usage+write): {:.2}ms ({total_bytes} bytes)",
            elapsed_mod.as_secs_f64() * 1e3
        );
        println!(
            "200 large shaders (Shader::op+opt+write+md5): {:.2}ms ({big_bytes} bytes)",
            elapsed_big.as_secs_f64() * 1e3
        );
    }

    #[test]
    fn folds_binary_i32_identities_pow2_mul_and_ubfe_of_shl() {
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let h_srv = s.root_srv_handle(0);
        let h_uav = s.root_uav_handle(1);
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let m15 = s.m.i8(15);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let k24 = s.m.i32(24);
        let k128 = s.m.i32(128);
        let kmask = s.m.i32(0xFFFC);
        let kmax = s.m.i32(u32::MAX);
        let kimin = s.m.i32(0x8000_0000);
        let kimax = s.m.i32(0x7FFF_FFFF);

        let res_i32 = s.m.named_struct("dx.types.ResRet.i32", vec![s.t.i32; 5]);
        // Load a dynamic base x bounded below MAX_BYTE so Shader::op's MAX_BYTE clamp folds too.
        let r_in = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_i32, 139, &[h_srv, k0, undef, m1, k4]);
        let raw_x = s.m.extract(b, r_in, 0);
        let x = s.m.bin(b, Bin::And, raw_x, kmask);
        let umax0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 39, &[k0, x]);
        let umin_max = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[umax0, kmax]);
        let imax_min = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 37, &[umin_max, kimin]);
        let imin_max = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 38, &[imax_min, kimax]);
        // Two adjacent loads at imin_max (= x) and x + 4 should coalesce via WIDE!
        let l0 = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_i32, 139, &[h_srv, imin_max, undef, m1, k4]);
        let x4 = s.m.bin(b, Bin::Add, x, k4);
        let l1 = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_i32, 139, &[h_srv, x4, undef, m1, k4]);
        let v0 = s.m.extract(b, l0, 0);
        let v1 = s.m.extract(b, l1, 0);

        // mul(v0, 128) -> shl(v0, 7)
        let prod = s.m.bin(b, Bin::Mul, v0, k128);

        // Ubfe(4, 24, v1 << 24) -> v1 & 15
        let sh = s.m.bin(b, Bin::Shl, v1, k24);
        let ubfe = s.op(b, "tertiary.i32", Attr::ReadNone, s.t.i32, 52, &[k4, k24, sh]);

        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[h_uav, k0, undef, prod, ubfe, v0, v1, m15, k4]);
        s.m.terminate(b, Term::Ret);

        s.m.optimise(ALL);

        let body = &s.m.blocks[b].body;
        let has_binary_i32 = body.iter().any(|&id| matches!(&s.m.insts[id as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.binary.i32"));
        let has_mul = body.iter().any(|&id| matches!(s.m.insts[id as usize].op, Op::Bin(Bin::Mul, _, _)));
        let has_ubfe = body.iter().any(|&id| matches!(&s.m.insts[id as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.tertiary.i32"));
        let raw_loads = body.iter().filter(|&&id| matches!(&s.m.insts[id as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.rawBufferLoad.i32")).count();

        assert!(!has_binary_i32, "all binary.i32 identity clamps should fold away");
        assert!(!has_mul, "power-of-two mul should strength-reduce to shl");
        assert!(!has_ubfe, "Ubfe(4, 24, x << 24) should fold to x & 15");
        assert_eq!(raw_loads, 2, "initial load + coalesced 2-dword load at x");
    }

    #[test]
    fn selective_fast_fp_preserves_sv_position_and_contracts_shading() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let f32t = s.t.f32;
        let i32t = s.t.i32;
        let i8t = s.m.int(8);
        let ptr = s.m.global("in", f32t, 3);
        let [a, x, c] = std::array::from_fn(|_| s.m.load(b, ptr));

        // SV_Position (sigId 0) computation: must stay strictly unfused and strict IEEE!
        let pos_mul = s.m.bin(b, Bin::Mul, a, x);
        let pos_add = s.m.bin(b, Bin::Add, pos_mul, c);

        // TEXCOORD0 (sigId 1) shading computation: safe to contract to FMad and mark `fast`!
        let tex_mul = s.m.bin(b, Bin::Mul, x, c);
        let tex_add = s.m.bin(b, Bin::Add, tex_mul, a);

        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let c0 = s.m.int_const(i8t, 0);
        let void = s.t.void;
        s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[k0, k0, c0, pos_add]);
        s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[k1, k0, c0, tex_add]);
        s.m.terminate(b, Term::Ret);

        s.m.set_fast_fp(true);
        s.m.set_strict_outputs(vec![0]);
        s.m.set_allow_fmad_contract(true);
        s.m.optimise(FOLD | DEAD);

        // SV_Position backward slice must remain strict and unfused.
        let strict = s.m.strict_fp_insts();
        let V::Inst(pm) = pos_mul else { unreachable!() };
        let V::Inst(pa) = pos_add else { unreachable!() };
        let V::Inst(ta) = tex_add else { unreachable!() };
        assert!(strict[pm as usize], "SV_Position fmul must be strict");
        assert!(strict[pa as usize], "SV_Position fadd must be strict");
        assert!(matches!(s.m.insts[pa as usize].op, Op::Bin(Bin::Add, ..)));

        // Non-position TEXCOORD0 must contract to FMad and not be marked strict.
        assert!(!strict[ta as usize], "TEXCOORD0 must not be strict");
        assert!(matches!(
            &s.m.insts[ta as usize].op,
            Op::Call(f, args) if s.m.funcs[*f as usize].name == "dx.op.tertiary.f32"
                && s.m.int_value(args[0]) == Some(46)
        ));
        let _ = i32t;
    }

    #[test]
    fn post_shift_fixed_table_offset_hoists_duplicate_t252_loads() {
        let mut s = crate::emit::shader::Shader::new(false);
        let entry = s.entry;
        let left = s.m.new_block();
        let right = s.m.new_block();
        let join = s.m.new_block();

        let i32t = s.t.i32;
        let ud_h = s.user_data_handle();
        let k0 = s.m.i32(0);
        let k2 = s.m.i32(2);
        let k4 = s.m.i32(4);
        let k5 = s.m.i32(5);
        let k20 = s.m.i32(20);
        let m1 = s.m.i8(1);
        let undef = s.m.undef(i32t);
        let cbuf = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[ud_h, k0]);
        let tbl_base = s.m.extract(entry, cbuf, 0);
        let cond = s.m.cmp(entry, pred::NE, tbl_base, k0);
        let t252 = s.root_srv_handle(SLOT_TABLES);
        s.m.terminate(entry, Term::CondBr(cond, left, right));

        let emit_t252_load = |s: &mut crate::emit::shader::Shader, blk: usize| -> V {
            let shr = s.m.bin(blk, Bin::LShr, tbl_base, k5);
            let shl = s.m.bin(blk, Bin::Shl, shr, k2);
            let off = s.m.bin(blk, Bin::Add, shl, k20);
            let ld = s.op(blk, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[t252, off, undef, m1, k4]);
            s.m.extract(blk, ld, 0)
        };
        let v_left = emit_t252_load(&mut s, left);
        s.m.terminate(left, Term::Br(join));
        let v_right = emit_t252_load(&mut s, right);
        s.m.terminate(right, Term::Br(join));

        let phi = s.m.phi(join, i32t);
        s.m.set_phi(phi, vec![(v_left, left), (v_right, right)]);
        let ptr = s.m.global("out", i32t, 3);
        s.m.store(join, ptr, phi);
        s.m.terminate(join, Term::Ret);

        s.m.optimise(ALL);

        let total_t252: usize = s
            .m
            .blocks
            .iter()
            .flat_map(|blk| blk.body.iter())
            .filter(|&&id| matches!(&s.m.insts[id as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.rawBufferLoad.i32"))
            .count();
        assert_eq!(total_t252, 1, "duplicate post-shift t252 loads must hoist and deduplicate to 1");
    }

    #[test]
    fn narrow_guarded_selects_skips_dead_select_sharing_operand_with_live_arm() {
        // Regression test for red smoke / explosions in 6a17862db2c70793:
        // When `outer = select(cond, mid, fallback)` narrows `mid = select(cond, op(v), v)`
        // away (`uses[mid] -> 0`), `drop_dead_uses` drops `uses[v]` from 2 to 1 (its only
        // remaining use is inside the live TRUE arm `op(v)`). Visiting the now-dead `mid`
        // used to see `uses[v] == 1` on `mid`'s false arm and mutate `v = bitcast(sel1)`
        // to the false arm of `sel1`, silently corrupting the live true arm.
        let Kit {
            mut m,
            b: entry,
            pure: _,
            reads,
            writes,
        } = kit();
        let f32t = m.float();
        let i32t = m.int(32);
        let zero_i = m.i32(0);
        let one_i = m.i32(1);
        let two_i = m.i32(2);
        let add_f = m.f32(1.5f32.to_bits());

        let cond_src = m.call(entry, reads, vec![zero_i, zero_i]);
        let new_val = m.call(entry, reads, vec![one_i, one_i]);
        let old_val = m.call(entry, reads, vec![two_i, two_i]);
        let cond = m.cmp(entry, pred::NE, cond_src, zero_i);

        let sel1_i = m.select(entry, cond, new_val, old_val);
        let v_f = m.cast(entry, Cast::Bitcast, sel1_i, f32t);
        let updated_f = m.bin(entry, Bin::Add, v_f, add_f);
        let mid_f = m.select(entry, cond, updated_f, v_f);
        let mid_i = m.cast(entry, Cast::Bitcast, mid_f, i32t);
        let outer_i = m.select(entry, cond, mid_i, zero_i);
        m.call(entry, writes, vec![outer_i, zero_i]);
        m.terminate(entry, Term::Ret);

        let cases = [
            [0u32, 2.0f32.to_bits(), 100.0f32.to_bits()],
            [1u32, 2.0f32.to_bits(), 100.0f32.to_bits()],
            [1u32, 0.25f32.to_bits(), 50.0f32.to_bits()],
        ];
        let expected: Vec<_> = cases.iter().map(|c| run(&m, c)[0].1[0]).collect();

        m.optimise(DEAD | FOLD | REUSE);

        for (case, want) in cases.iter().zip(expected) {
            assert_eq!(
                run(&m, case)[0].1[0],
                want,
                "dead inner select must not rewrite shared bitcast operand to false arm"
            );
        }
    }

    #[test]
    fn select_trees_collapse_and_factor_common_guards() {
        let mut m = Module::default();
        let b = m.new_block();
        let i1t = m.int(1);
        let ptr = m.global("in", i1t, 3);
        let [c1, c2, c3, d, x, y] = std::array::from_fn(|_| m.load(b, ptr));
        let fls = m.bool(false);

        // Two branches with duplicated 2-step `select(c2, select(c1, false, v), v)` guards
        let a1 = m.select(b, c1, fls, x);
        let a2 = m.select(b, c2, a1, x);
        let a3 = m.select(b, c3, a2, x);
        let b1 = m.select(b, c1, fls, y);
        let b2 = m.select(b, c2, b1, y);
        let b3 = m.select(b, c3, b2, y);
        let out = m.select(b, d, a3, b3);
        m.store(b, ptr, out);
        m.terminate(b, Term::Ret);

        m.optimise(DEAD | FOLD | REUSE);

        let select_count = m.blocks[b]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Select(..)))
            .count();
        // Original had 7 selects; collapsing + factoring leaves only 2 selects:
        // `select(c3 & c2 & c1, false, select(d, x, y))`!
        assert_eq!(select_count, 2, "7 nested duplicated selects should collapse to 2");
    }

    #[test]
    fn raw_load_mask_narrows_trailing_lanes_and_keeps_leading_ones() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(3);
        let undef = s.m.undef(s.t.i32);
        let k4 = s.m.i32(4);
        let k32 = s.m.i32(32);
        let k64 = s.m.i32(64);
        let m15 = s.m.i8(15);

        // Load 1: mask=15 at 32, only lane 0 extracted -> narrows to mask=1 at 32.
        let l0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k32, undef, m15, k4]);
        let e0 = s.m.extract(b, l0, 0);

        // Load 2: mask=15 at 64, only lane 2 extracted -> mask=7, still at 64 and still lane 2:
        // the load is not moved forward to 72.
        let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, k64, undef, m15, k4]);
        let e1 = s.m.extract(b, l1, 2);

        let ptr0 = s.m.global("out0", s.t.f32, 3);
        let ptr1 = s.m.global("out1", s.t.f32, 3);
        s.m.store(b, ptr0, e0);
        s.m.store(b, ptr1, e1);
        s.m.terminate(b, Term::Ret);

        s.m.optimise(DEAD | FOLD | LOADS);

        let args0 = s.m.call_args(l0, "dx.op.rawBufferLoad.f32").unwrap();
        assert_eq!(s.m.int_k(args0[4]), Some((8, 1)));
        let args1 = s.m.call_args(l1, "dx.op.rawBufferLoad.f32").unwrap();
        assert_eq!(s.m.int_k(args1[2]), Some((32, 64)));
        assert_eq!(s.m.int_k(args1[4]), Some((8, 7)));
        assert!(matches!(s.m.op_of(e1), Some(Op::Extract(src, 2)) if *src == l1));
    }

    #[test]
    fn folds_and_of_ubfe_and_med3_constant_clamp() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let ptr_i = s.m.global("in_i", s.t.i32, 3);
        let ptr_f = s.m.global("in_f", s.t.f32, 3);
        let iv = s.m.load(b, ptr_i);
        let fv = s.m.load(b, ptr_f);

        // and(Ubfe(16, 8, iv), 255) -> Ubfe(8, 8, iv)
        let k16 = s.m.i32(16);
        let k8 = s.m.i32(8);
        let k255 = s.m.i32(255);
        let ubfe = s.op(b, "tertiary.i32", Attr::ReadNone, s.t.i32, 52, &[k16, k8, iv]);
        let masked = s.m.bin(b, Bin::And, ubfe, k255);

        // med3(fv, 0.0, 1.0) = FMax(FMin(fv, 0.0), FMin(FMax(fv, 0.0), 1.0)) -> Saturate(fv)
        let f0 = s.m.f32(0.0f32.to_bits());
        let f1 = s.m.f32(1.0f32.to_bits());
        let mn0 = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 36, &[fv, f0]);
        let mx0 = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 35, &[fv, f0]);
        let mn1 = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 36, &[mx0, f1]);
        let med = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 35, &[mn0, mn1]);

        s.m.store(b, ptr_i, masked);
        s.m.store(b, ptr_f, med);
        s.m.terminate(b, Term::Ret);

        s.m.set_fast_fp(true);
        s.m.optimise(DEAD | FOLD | REUSE);

        assert!(matches!(
            s.m.call_args(masked, "dx.op.tertiary.i32"),
            Some([op, w, off, val]) if s.m.int_value(*op) == Some(52)
                && s.m.int_value(*w) == Some(8)
                && s.m.int_value(*off) == Some(8)
                && *val == iv
        ));
        let has_binary_f32 = s.m.blocks[b]
            .body
            .iter()
            .any(|&id| matches!(&s.m.insts[id as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.binary.f32"));
        let has_sat = s.m.blocks[b]
            .body
            .iter()
            .any(|&id| matches!(&s.m.insts[id as usize].op, Op::Call(f, args) if s.m.funcs[*f as usize].name == "dx.op.unary.f32" && s.m.int_value(args[0]) == Some(7)));
        assert!(!has_binary_f32, "med3(x, 0.0, 1.0) should collapse all FMin/FMax calls");
        assert!(has_sat, "med3(x, 0.0, 1.0) should fold to Saturate(x)");
    }

    #[test]
    fn fold_preserves_nonuniform_on_get_dimensions_handles() {
        for passes in [FOLD, MODULE] {
            let mut s = crate::emit::shader::Shader::new(false);
            let b = s.entry;
            let h_ud = s.user_data_handle();
            let row0 = s.m.i32(0);
            let cb = s.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[h_ud, row0]);
            let idx_direct = s.m.extract(b, cb, 0);
            let idx_annot = s.m.extract(b, cb, 1);
            let idx_other = s.m.extract(b, cb, 2);
            let sampler_false = s.m.bool(false);
            let nu_true = s.m.bool(true);
            let h_direct = s.op(
                b,
                "createHandleFromHeap",
                Attr::ReadNone,
                s.t.handle,
                218,
                &[idx_direct, sampler_false, nu_true],
            );
            let h_annot_raw = s.op(
                b,
                "createHandleFromHeap",
                Attr::ReadNone,
                s.t.handle,
                218,
                &[idx_annot, sampler_false, nu_true],
            );
            let h_annot = s.annotate(b, h_annot_raw, 2, 0x409);
            let h_other = s.op(
                b,
                "createHandleFromHeap",
                Attr::ReadNone,
                s.t.handle,
                218,
                &[idx_other, sampler_false, nu_true],
            );
            let dims_ty = s.m.named_struct("dx.types.Dimensions", vec![s.t.i32; 4]);
            let mip = s.m.i32(0);
            let d1 = s.op(b, "getDimensions", Attr::ReadOnly, dims_ty, 72, &[h_direct, mip]);
            let d2 = s.op(b, "getDimensions", Attr::ReadOnly, dims_ty, 72, &[h_annot, mip]);
            let undef = s.m.undef(s.t.i32);
            let ld = s.op(b, "bufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 68, &[h_other, mip, undef]);
            let x1 = s.m.extract(b, d1, 0);
            let x2 = s.m.extract(b, d2, 0);
            let x3 = s.m.extract(b, ld, 0);
            let x3i = s.m.cast(b, Cast::Bitcast, x3, s.t.i32);
            let sum = s.m.bin(b, Bin::Add, x1, x2);
            let sum = s.m.bin(b, Bin::Add, sum, x3i);
            let g = s.m.global("sink", s.t.i32, 3);
            s.m.store(b, g, sum);
            s.m.terminate(b, Term::Ret);

            s.m.optimise(passes);

            let nu_of = |h: V| {
                let V::Inst(id) = h else { panic!("expected inst") };
                let Op::Call(_, ref args) = s.m.insts[id as usize].op else { panic!("expected call") };
                s.m.int_k(args[3])
            };
            assert_eq!(nu_of(h_direct), Some((1, 1)), "direct getDimensions handle must keep nonUniformIndex (passes={passes:#x})");
            assert_eq!(nu_of(h_annot_raw), Some((1, 1)), "annotated getDimensions handle must keep nonUniformIndex (passes={passes:#x})");
            assert_eq!(nu_of(h_other), Some((1, 0)), "non-getDimensions uniform handle should clear nonUniformIndex (passes={passes:#x})");
        }
    }

    #[test]
    fn fold_uniform_wave_reads_preserves_heap_first_lane_when_enabled() {
        for preserve in [true, false] {
            for full_opt in [false, true] {
                let mut s = crate::emit::shader::Shader::new(true);
                let b = s.entry;
                let h_ud = s.user_data_handle();
                let row0 = s.m.i32(0);
                let cb = s.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[h_ud, row0]);
                let idx_direct = s.m.extract(b, cb, 0);
                let idx_clamped = s.m.extract(b, cb, 1);
                let idx_plain = s.m.extract(b, cb, 2);
                let rlf_direct = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, s.t.i32, 118, &[idx_direct]);
                let rlf_clamped = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, s.t.i32, 118, &[idx_clamped]);
                let rlf_plain = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, s.t.i32, 118, &[idx_plain]);
                let limit = s.m.i32(65535);
                let clamped = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[rlf_clamped, limit]);
                let f_false = s.m.bool(false);
                let h1 = s.op(b, "createHandleFromHeap", Attr::ReadNone, s.t.handle, 218, &[rlf_direct, f_false, f_false]);
                let h2 = s.op(b, "createHandleFromHeap", Attr::ReadNone, s.t.handle, 218, &[clamped, f_false, f_false]);
                let z = s.m.i32(0);
                let undef = s.m.undef(s.t.i32);
                let l1 = s.op(b, "bufferLoad.i32", Attr::ReadOnly, s.t.cbuf_ret, 68, &[h1, z, undef]);
                let l2 = s.op(b, "bufferLoad.i32", Attr::ReadOnly, s.t.cbuf_ret, 68, &[h2, z, undef]);
                let v1 = s.m.extract(b, l1, 0);
                let v2 = s.m.extract(b, l2, 0);
                let sum = s.m.bin(b, Bin::Add, v1, v2);
                let sum = s.m.bin(b, Bin::Add, sum, rlf_plain);
                let g = s.m.global("sink", s.t.i32, 3);
                s.m.store(b, g, sum);
                s.m.terminate(b, Term::Ret);

                s.m.set_preserve_heap_first_lane(preserve);
                if full_opt {
                    s.m.optimise(MODULE);
                } else {
                    s.m.fold_uniform_wave_reads();
                }

                let arg1_of = |v: V| {
                    let V::Inst(id) = v else { panic!("expected inst") };
                    let Op::Call(_, ref args) = s.m.insts[id as usize].op else { panic!("expected call") };
                    args[1]
                };
                if preserve {
                    assert_eq!(arg1_of(h1), rlf_direct, "direct heap waveReadLaneFirst must stay (full_opt={full_opt})");
                    assert_eq!(arg1_of(clamped), rlf_clamped, "umin-clamped heap waveReadLaneFirst must stay (full_opt={full_opt})");
                } else {
                    assert_eq!(arg1_of(h1), idx_direct, "direct heap waveReadLaneFirst should fold when unpreserved (full_opt={full_opt})");
                    assert_eq!(arg1_of(clamped), idx_clamped, "umin-clamped heap waveReadLaneFirst should fold when unpreserved (full_opt={full_opt})");
                }
                let V::Inst(sum_id) = sum else { panic!("expected inst") };
                let Op::Bin(Bin::Add, _, plain_rhs) = s.m.insts[sum_id as usize].op else { panic!("expected add") };
                assert_eq!(plain_rhs, idx_plain, "non-heap uniform waveReadLaneFirst should fold (preserve={preserve}, full_opt={full_opt})");
            }
        }
    }

    #[test]
    fn wave5_switches_and_exact_only_shader_opt_default() {
        assert!(!crate::emit::lower::coherent_written_too_for(false, None));
        assert!(crate::emit::lower::coherent_written_too_for(true, None));
        assert!(crate::emit::lower::coherent_written_too_for(false, Some("1")));
        assert!(!crate::emit::lower::coherent_written_too_for(true, Some("0")));
        assert!(!crate::emit::lower::coherent_written_too_for(false, Some("invalid")));
        assert!(crate::emit::lower::coherent_written_too_for(true, Some("invalid")));

        assert_eq!(crate::emit::lower::resolve_host_float_bits(0b111, true), 0b111);
        assert_eq!(crate::emit::lower::resolve_host_float_bits(0b111, false), 0);
        assert_eq!(crate::emit::lower::resolve_host_float_bits(0xFF, true), 0b111);

        assert_eq!(GATES, 512);
        assert_eq!(ALL, 0x3EFF);
        assert_eq!(ALL, 16127);
        assert_eq!(crate::emit::parse_shader_opt(None), 0x3EFF);
        assert_eq!(crate::emit::parse_shader_opt(Some("0xFFFF")), 0x3EFF);
        assert_eq!(crate::emit::parse_shader_opt(Some("0x3CFF")), 0x3CFF);
        assert_eq!(ALL & 0x0100, 0, "FAST_MUL_LEGACY must remain off");
        assert_eq!(ALL & GATES, GATES, "GATES (bit 512) must be on by default");
    }

    #[test]
    fn licm_blocks_quad_derivatives_divergent_branches_and_caps_vgpr_live_ins() {
        // 1. Positive pure invariants + uniform heap handle hoist; quad derivatives
        //    (`dx.op.unary.f32` opcodes 83..=86), non-uniform handles, unknown-divisor
        //    integer divisions, memory reads, wave ops, and divergent branches stay in loop.
        {
            let mut k = kit();
            let i1t = k.m.int(1);
            let i32t = k.m.int(32);
            let f32t = k.m.float();
            let unary_ty = k.m.func_ty(f32t, vec![i32t, f32t]);
            let unary_f = k.m.function("dx.op.unary.f32", unary_ty, Some(Attr::ReadNone), false);
            let wave_ty = k.m.func_ty(i32t, vec![i32t, i32t]);
            let wave_fn = k.m.function("dx.op.waveReadLaneFirst.i32", wave_ty, Some(Attr::NoUnwind), false);
            let heap_ty = k.m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
            let heap_fn = k.m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
            let voidt = k.m.void();
            let use_h_ty = k.m.func_ty(voidt, vec![i32t, i32t]);
            let use_h = k.m.function("dx.op.rawBufferStore.i32", use_h_ty, Some(Attr::NoUnwind), false);

            let (z0, z1, z2, z3, z16, z77) = (
                k.m.i32(0),
                k.m.i32(1),
                k.m.i32(2),
                k.m.i32(3),
                k.m.i32(16),
                k.m.i32(77),
            );
            let [op83, op84, op85, op86] = [83, 84, 85, 86].map(|n| k.m.i32(n));
            let op218 = k.m.i32(218);
            let f_false = k.m.bool(false);
            let f_true = k.m.bool(true);

            let base = k.m.call(k.b, k.reads, vec![z0, z0]);
            let n_lim = k.m.call(k.b, k.reads, vec![z0, z1]);
            let unk_div = k.m.call(k.b, k.reads, vec![z0, z2]);
            let base_f = k.m.cast(k.b, Cast::Bitcast, base, f32t);

            let header = k.m.new_block();
            let body = k.m.new_block();
            let div_then = k.m.new_block();
            let div_else = k.m.new_block();
            let latch = k.m.new_block();
            let exit = k.m.new_block();
            k.m.terminate(k.b, Term::Br(header));

            let phi_i = k.m.phi(header, i32t);
            let phi_acc = k.m.phi(header, i32t);
            let h_uniform = k.m.call(header, heap_fn, vec![op218, base, f_false, f_false]);
            let h_nonuniform = k.m.call(header, heap_fn, vec![op218, base, f_false, f_true]);
            k.m.call(header, use_h, vec![h_uniform, h_nonuniform]);
            let keep_going = k.m.cmp(header, pred::IULT, phi_i, n_lim);
            k.m.terminate(header, Term::CondBr(keep_going, body, exit));

            let inv1 = k.m.bin(body, Bin::Add, base, z16);
            let inv2 = k.m.bin(body, Bin::Mul, inv1, z3);
            let mem_read = k.m.call(body, k.reads, vec![z1, base]);
            let wave_op = k.m.call(body, wave_fn, vec![z3, base]);
            // All four DXIL quad derivatives (`83..=86`, Attr::ReadNone / Effect::Pure) MUST NOT hoist!
            let d83 = k.m.call(body, unary_f, vec![op83, base_f]);
            let d84 = k.m.call(body, unary_f, vec![op84, base_f]);
            let d85 = k.m.call(body, unary_f, vec![op85, base_f]);
            let d86 = k.m.call(body, unary_f, vec![op86, base_f]);
            let d83_i = k.m.cast(body, Cast::Bitcast, d83, i32t);
            let d84_i = k.m.cast(body, Cast::Bitcast, d84, i32t);
            let d85_i = k.m.cast(body, Cast::Bitcast, d85, i32t);
            let d86_i = k.m.cast(body, Cast::Bitcast, d86, i32t);
            let bad_div = k.m.bin(body, Bin::UDiv, base, unk_div);
            let s0 = k.m.bin(body, Bin::Add, inv2, mem_read);
            let s1 = k.m.bin(body, Bin::Add, s0, wave_op);
            let s2 = k.m.bin(body, Bin::Add, s1, d83_i);
            let s3 = k.m.bin(body, Bin::Add, s2, d84_i);
            let s4 = k.m.bin(body, Bin::Add, s3, d85_i);
            let s5 = k.m.bin(body, Bin::Add, s4, d86_i);
            let s6 = k.m.bin(body, Bin::Add, s5, bad_div);
            let lane_cond = k.m.cmp(body, pred::NE, phi_i, z0);
            k.m.terminate(body, Term::CondBr(lane_cond, div_then, div_else));

            let div_inv = k.m.bin(div_then, Bin::Add, base, z77);
            let then_acc = k.m.bin(div_then, Bin::Add, s6, div_inv);
            k.m.terminate(div_then, Term::Br(latch));
            k.m.terminate(div_else, Term::Br(latch));

            let phi_step = k.m.phi(latch, i32t);
            k.m.set_phi(phi_step, vec![(then_acc, div_then), (s6, div_else)]);
            let next_i = k.m.bin(latch, Bin::Add, phi_i, z1);
            let next_acc = k.m.bin(latch, Bin::Add, phi_acc, phi_step);
            k.m.terminate(latch, Term::Br(header));
            k.m.set_phi(phi_i, vec![(z0, k.b), (next_i, latch)]);
            k.m.set_phi(phi_acc, vec![(z0, k.b), (next_acc, latch)]);

            k.m.call(exit, k.writes, vec![phi_acc, z0]);
            k.m.terminate(exit, Term::Ret);

            assert!(k.m.hoist_loop_invariant());

            let in_block = |m: &Module, b: usize, v: V| -> bool {
                let V::Inst(id) = v else { return false };
                m.blocks[b].body.contains(&id)
            };
            assert!(in_block(&k.m, k.b, inv1), "pure loop-body invariant inv1 must hoist");
            assert!(in_block(&k.m, k.b, inv2), "pure invariant chain inv2 must hoist");
            assert!(in_block(&k.m, k.b, h_uniform), "uniform heap handle must hoist");
            assert!(in_block(&k.m, header, h_nonuniform), "non-uniform heap handle must stay");
            assert!(in_block(&k.m, body, mem_read), "memory read must stay");
            assert!(in_block(&k.m, body, wave_op), "wave op must stay");
            for (op, d) in [(83, d83), (84, d84), (85, d85), (86, d86)] {
                assert!(in_block(&k.m, body, d), "quad derivative (unary {op}) must stay in loop");
            }
            assert!(in_block(&k.m, body, bad_div), "unknown-divisor UDiv must stay");
            assert!(in_block(&k.m, div_then, div_inv), "divergent loop-body invariant must stay");
            k.m.write();
        }

        // 2. Conservative VGPR live-in budget cap (`MAX_LOOP_LIVE_INS = 24`) + idempotence.
        {
            let mut k = kit();
            let i32t = k.m.int(32);
            let (z0, z1) = (k.m.i32(0), k.m.i32(1));
            let base = k.m.call(k.b, k.reads, vec![z0, z0]);
            let n_lim = k.m.call(k.b, k.reads, vec![z0, z1]);
            let header = k.m.new_block();
            let exit = k.m.new_block();
            k.m.terminate(k.b, Term::Br(header));

            let phi_i = k.m.phi(header, i32t);
            let phi_acc = k.m.phi(header, i32t);
            let mut acc = phi_acc;
            let mut invs = Vec::new();
            for c in 1..=32u32 {
                let kc = k.m.i32(c * 7 + 3);
                let inv = k.m.bin(header, Bin::Xor, base, kc);
                invs.push(inv);
                acc = k.m.bin(header, Bin::Add, acc, inv);
            }
            let next_i = k.m.bin(header, Bin::Add, phi_i, z1);
            let cond = k.m.cmp(header, pred::IULT, next_i, n_lim);
            k.m.terminate(header, Term::CondBr(cond, header, exit));
            k.m.set_phi(phi_i, vec![(z0, k.b), (next_i, header)]);
            k.m.set_phi(phi_acc, vec![(z0, k.b), (acc, header)]);
            k.m.call(exit, k.writes, vec![acc, z0]);
            k.m.terminate(exit, Term::Ret);

            k.m.optimise(ALL);
            let hoisted_count = invs
                .iter()
                .filter(|&&v| matches!(v, V::Inst(id) if k.m.blocks[k.b].body.contains(&id)))
                .count();
            assert!(
                hoisted_count > 0 && hoisted_count <= MAX_LOOP_LIVE_INS,
                "LICM live-in budget must hoist some invariants while capping at <= {MAX_LOOP_LIVE_INS} (got {hoisted_count})"
            );
            assert!(
                hoisted_count < invs.len(),
                "32 independent invariants must hit the VGPR live-in budget cap"
            );

            let bc1 = k.m.write();
            k.m.optimise(ALL);
            let bc2 = k.m.write();
            assert_eq!(bc1, bc2, "LICM with live-in budget must be idempotent");
        }
    }

    #[test]
    fn dedup_barriers_checks_opcode_80_and_skips_unreachable_blocks() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let dead = s.m.new_block();
        let i32t = s.t.i32;
        let voidt = s.t.void;
        let bar_ty = s.m.func_ty(voidt, vec![i32t, i32t]);
        let bar = s.m.function("dx.op.barrier", bar_ty, Some(Attr::NoUnwind), false);
        let op80 = s.m.i32(80);
        let op_wrong = s.m.i32(99);
        let mode_all = s.m.i32(3);
        let mode_grp = s.m.i32(1);

        // Reachable block: opcode-80 barrier(3) subsumes barrier(1), while wrong-opcode call is ignored.
        s.m.call(b, bar, vec![op80, mode_all]);
        s.m.call(b, bar, vec![op80, mode_grp]);
        s.m.call(b, bar, vec![op_wrong, mode_grp]);
        s.m.terminate(b, Term::Ret);

        // Unreachable block: dedup_barriers must skip it cleanly.
        s.m.call(dead, bar, vec![op80, mode_all]);
        s.m.call(dead, bar, vec![op80, mode_grp]);
        s.m.terminate(dead, Term::Ret);

        s.m.dedup_barriers();
        assert_eq!(s.m.blocks[b].body.len(), 2, "reachable redundant opcode-80 barrier must collapse, wrong opcode kept");
        assert_eq!(s.m.blocks[dead].body.len(), 2, "unreachable block must be skipped by dedup_barriers");
    }

    #[test]
    fn known_u32_max_bounds_ubfe_only_and_never_ibfe() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let i1t = s.t.i1;
        let i8t = s.m.int(8);
        let i32t = s.t.i32;

        let read_ty = s.m.func_ty(i32t, vec![i32t, i32t]);
        s.m.ptr(read_ty);
        let reads = s.m.function("dx.op.testRead.i32", read_ty, Some(Attr::ReadOnly), false);
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k2 = s.m.i32(2);
        let k4 = s.m.i32(4);
        let k5 = s.m.i32(5);
        let k6 = s.m.i32(6);
        let k10 = s.m.i32(10);
        let k24 = s.m.i32(24);
        let k25 = s.m.i32(25);
        let k32 = s.m.i32(32);
        let k38 = s.m.i32(38);
        let x = s.m.call(b, reads, vec![k0, k0]);
        let y = s.m.call(b, reads, vec![k0, k1]);

        let bt = s.m.bool(true);
        let v_i8_k = s.m.i8(255);
        let cond = s.m.cmp(b, pred::NE, x, k0);
        let v_zext_i1 = s.m.cast(b, Cast::ZExt, cond, i32t);
        let v_trunc_i8 = s.m.cast(b, Cast::Trunc, x, i8t);
        let v_zext_i8 = s.m.cast(b, Cast::ZExt, v_trunc_i8, i32t);

        let v_flat = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let v_tid = s.op(b, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[k0]);
        let v_lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, i32t, 111, &[]);
        let v_cnt = s.op(b, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[x]);
        let v_fblo = s.op(b, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[x]);
        let v_umax = s.op(b, "binary.i32", Attr::ReadNone, i32t, 39, &[v_lane, v_cnt]);
        let v_umin = s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[x, k4]);
        let v_umin_y = s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[y, k4]);
        let v_or44 = s.m.bin(b, Bin::Or, v_umin, v_umin_y);
        let v_lshr_dyn = s.m.bin(b, Bin::LShr, v_lane, x);
        let v_mul_ok = s.m.bin(b, Bin::Mul, v_flat, k4);
        let v_mul_ovf = s.m.bin(b, Bin::Mul, x, k4);
        let v_urem = s.m.bin(b, Bin::URem, x, k5);
        let v_udiv = s.m.bin(b, Bin::UDiv, v_flat, k2);
        let v_add_ok = s.m.bin(b, Bin::Add, v_lane, v_cnt);

        // Critical soundness lock (commit 6b22fac): Ubfe (52) is bounded by (1 << (w & 31)) - 1;
        // Ibfe (51) is signed and MUST return u32::MAX because negative bitfields sign-extend!
        let ubfe6 = s.op(b, "tertiary.i32", Attr::ReadNone, i32t, 52, &[k6, k4, x]);
        let ubfe0 = s.op(b, "tertiary.i32", Attr::ReadNone, i32t, 52, &[k0, k4, x]);
        let ubfe32 = s.op(b, "tertiary.i32", Attr::ReadNone, i32t, 52, &[k32, k4, x]);
        let ubfe38 = s.op(b, "tertiary.i32", Attr::ReadNone, i32t, 52, &[k38, k4, x]);
        let ibfe6 = s.op(b, "tertiary.i32", Attr::ReadNone, i32t, 51, &[k6, k4, x]);
        let shl24 = s.m.bin(b, Bin::Shl, x, k24);
        let shl_lshr = s.m.bin(b, Bin::LShr, shl24, k24);

        assert_eq!(s.m.known_u32_max(bt, 8), 1);
        assert_eq!(s.m.known_u32_max(v_i8_k, 8), 255);
        assert_eq!(s.m.known_u32_max(v_zext_i1, 8), 1);
        assert_eq!(s.m.known_u32_max(v_zext_i8, 8), 255);
        assert_eq!(s.m.known_u32_max(v_flat, 8), 1023);
        assert_eq!(s.m.known_u32_max(v_tid, 8), 1023);
        assert_eq!(s.m.known_u32_max(v_lane, 8), 127);
        assert_eq!(s.m.known_u32_max(v_cnt, 8), 32);
        assert_eq!(s.m.known_u32_max(v_fblo, 8), u32::MAX);
        assert_eq!(s.m.known_u32_max(v_umax, 8), 127);
        assert_eq!(s.m.known_u32_max(v_umin, 8), 4);
        // Critical soundness check: max(a)=4, max(b)=4 -> a|b can be 3|4 = 7, NOT 4!
        assert_eq!(s.m.known_u32_max(v_or44, 8), 7);
        assert_eq!(s.m.known_u32_max(v_lshr_dyn, 8), 127);
        assert_eq!(s.m.known_u32_max(v_mul_ok, 8), 1023 * 4);
        assert_eq!(s.m.known_u32_max(v_mul_ovf, 8), u32::MAX);
        assert_eq!(s.m.known_u32_max(v_urem, 8), 4);
        assert_eq!(s.m.known_u32_max(v_udiv, 8), 1023 / 2);
        assert_eq!(s.m.known_u32_max(v_add_ok, 8), 159);
        assert_eq!(s.m.known_u32_max(v_flat, 0), u32::MAX);
        assert_eq!(s.m.known_u32_max(ubfe6, 12), 63);
        assert_eq!(s.m.known_u32_max(ubfe0, 12), 0);
        assert_eq!(s.m.known_u32_max(ubfe32, 12), 0);
        assert_eq!(s.m.known_u32_max(ubfe38, 12), 63);
        assert_eq!(s.m.known_u32_max(ibfe6, 12), u32::MAX);
        assert_eq!(s.m.known_u32_max(shl_lshr, 12), 255);

        // Acyclic vs cyclic integer PHI in known_u32_max.
        let b_a = s.m.new_block();
        let b_b = s.m.new_block();
        let b_j = s.m.new_block();
        let b_lp = s.m.new_block();
        let _ = i1t;
        s.m.terminate(b, Term::CondBr(cond, b_a, b_b));
        s.m.terminate(b_a, Term::Br(b_j));
        s.m.terminate(b_b, Term::Br(b_j));
        let iphi_acyc = s.m.phi(b_j, i32t);
        s.m.set_phi(iphi_acyc, vec![(k10, b_a), (k25, b_b)]);
        s.m.terminate(b_j, Term::Br(b_lp));
        let iphi_cyc = s.m.phi(b_lp, i32t);
        let iphi_next = s.m.bin(b_lp, Bin::Add, iphi_cyc, k1);
        s.m.set_phi(iphi_cyc, vec![(k0, b_j), (iphi_next, b_lp)]);
        s.m.terminate(b_lp, Term::Ret);
        assert_eq!(s.m.known_u32_max(iphi_acyc, 12), 25);
        assert_eq!(s.m.known_u32_max(iphi_cyc, 12), u32::MAX);
    }

    #[test]
    fn raw_buffer_load_i32_elides_clamp_only_when_proven_in_bounds() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(0);
        let flat = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);

        let before_proven = s.m.blocks[b].body.len();
        let r_proven = s.raw_buffer_load_i32(b, h, flat, 1, 4, true);
        let proven_insts = &s.m.blocks[b].body[before_proven..];
        assert_eq!(
            proven_insts.len(),
            1,
            "proven_in_bounds=true must emit only rawBufferLoad.i32 without UMin clamp"
        );
        let proven_args = s.m.call_args(r_proven, "dx.op.rawBufferLoad.i32").unwrap();
        assert_eq!(proven_args[2], flat);

        let before_unproven = s.m.blocks[b].body.len();
        let r_unproven = s.raw_buffer_load_i32(b, h, flat, 1, 4, false);
        let unproven_insts = &s.m.blocks[b].body[before_unproven..];
        assert_eq!(
            unproven_insts.len(),
            2,
            "proven_in_bounds=false must emit UMin(0x7fff_ffc0) clamp before rawBufferLoad.i32"
        );
        let unproven_args = s.m.call_args(r_unproven, "dx.op.rawBufferLoad.i32").unwrap();
        assert_ne!(unproven_args[2], flat);
        assert_eq!(
            s.m.op_of(unproven_args[2]).and_then(|op| s.m.umin_limit(op)),
            Some((flat, 0x7fff_ffc0))
        );
    }

    #[test]
    fn f32_finiteness_nonneg_and_post_fold_legacy_mul() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k255) = (k.m.i32(0), k.m.i32(1), k.m.i32(255));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k0, k1]);

        let unary_f32_ty = k.m.func_ty(f32t, vec![i32t, f32t]);
        k.m.ptr(unary_f32_ty);
        let unary_f32 = k.m.function("dx.op.unary.f32", unary_f32_ty, Some(Attr::ReadNone), false);
        let bin_f32_ty = k.m.func_ty(f32t, vec![i32t, f32t, f32t]);
        k.m.ptr(bin_f32_ty);
        let bin_f32 = k.m.function("dx.op.binary.f32", bin_f32_ty, Some(Attr::ReadNone), false);
        let dot3_ty = k.m.func_ty(f32t, vec![i32t, f32t, f32t, f32t, f32t, f32t, f32t]);
        k.m.ptr(dot3_ty);
        let dot3_fn = k.m.function("dx.op.dot3.f32", dot3_ty, Some(Attr::ReadNone), false);
        let res_ret_f32 = k.m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let scmp_ty = k.m.func_ty(res_ret_f32, vec![i32t, f32t]);
        k.m.ptr(scmp_ty);
        let scmp_fn =
            k.m.function("dx.op.sampleCmpLevelZero.f32", scmp_ty, Some(Attr::ReadOnly), false);

        let f0 = k.m.f32(0.0f32.to_bits());
        let feps = k.m.f32(1e-6f32.to_bits());
        let f1 = k.m.f32(1.0f32.to_bits());
        let f10 = k.m.f32(10.0f32.to_bits());
        let f_unk = k.m.cast(k.b, Cast::Bitcast, x, f32t);
        let f_unk2 = k.m.cast(k.b, Cast::Bitcast, y, f32t);
        let (op7, op21, op23, op24, op25, op35, op36, op55, op65) = (
            k.m.i32(7),
            k.m.i32(21),
            k.m.i32(23),
            k.m.i32(24),
            k.m.i32(25),
            k.m.i32(35),
            k.m.i32(36),
            k.m.i32(55),
            k.m.i32(65),
        );

        let f_sat = k.m.call(k.b, unary_f32, vec![op7, f_unk]);
        let f_fmax_eps = k.m.call(k.b, bin_f32, vec![op35, f_unk, feps]);
        let f_fmax_zero = k.m.call(k.b, bin_f32, vec![op35, f_unk, f0]);
        let f_clamp_pos = k.m.call(k.b, bin_f32, vec![op36, f_fmax_eps, f1]);
        let f_rsqrt_ok = k.m.call(k.b, unary_f32, vec![op25, f_fmax_eps]);
        let f_rsqrt_bad = k.m.call(k.b, unary_f32, vec![op25, f_fmax_zero]);
        let f_div_ok = k.m.bin(k.b, Bin::SDiv, f_sat, f_clamp_pos);
        let f_div_unbounded = k.m.bin(k.b, Bin::SDiv, f_sat, f_fmax_eps);
        let f_sqrt_ok = k.m.call(k.b, unary_f32, vec![op24, f_clamp_pos]);
        let f_sqrt_bad = k.m.call(k.b, unary_f32, vec![op24, f_unk]);
        let f_fmin10 = k.m.call(k.b, bin_f32, vec![op36, f_unk, f10]);
        let f_exp_ok = k.m.call(k.b, unary_f32, vec![op21, f_fmin10]);
        let f_exp_bad = k.m.call(k.b, unary_f32, vec![op21, f_unk]);
        let f_log_ok = k.m.call(k.b, unary_f32, vec![op23, f_clamp_pos]);
        let f_dot3 = k.m.call(k.b, dot3_fn, vec![op55, f_sat, f_sat, f_sat, f1, f1, f1]);
        let scmp_ret = k.m.call(k.b, scmp_fn, vec![op65, f_unk2]);
        let f_scmp = k.m.extract(k.b, scmp_ret, 0);
        let f_one_plus_sat = k.m.bin(k.b, Bin::Add, f1, f_sat);
        let u8_v = k.m.bin(k.b, Bin::And, x, k255);
        let f_ui_tight = k.m.cast(k.b, Cast::UiToFp, u8_v, f32t);

        let op6 = k.m.i32(6);
        let f_fabs_unk = k.m.call(k.b, unary_f32, vec![op6, f_unk]);
        let f_fabs_nz = k.m.call(k.b, unary_f32, vec![op6, f_clamp_pos]);
        assert!(k.m.is_provably_finite_f32(f_rsqrt_ok));
        assert!(!k.m.is_provably_finite_f32(f_rsqrt_bad));
        assert!(k.m.is_provably_finite_f32(f_div_ok));
        assert!(!k.m.is_provably_finite_f32(f_div_unbounded));
        assert!(k.m.is_provably_finite_f32(f_sqrt_ok));
        assert!(!k.m.is_provably_finite_f32(f_sqrt_bad));
        assert!(k.m.is_provably_finite_f32(f_exp_ok));
        assert!(!k.m.is_provably_finite_f32(f_exp_bad));
        assert!(k.m.is_provably_finite_f32(f_log_ok));
        assert!(k.m.is_provably_finite_f32(f_dot3));
        assert!(!k.m.is_provably_finite_f32(f_scmp), "sampleCmp lanes are not trusted");
        assert!(k.m.is_provably_nonneg_f32(f_ui_tight));
        assert!(!k.m.is_provably_nonneg_f32(f_fabs_unk), "fabs(unk) can be denormal or NaN");
        assert!(k.m.is_provably_nonneg_f32(f_fabs_nz));
        assert!(!k.m.is_provably_nonneg_f32(f_sat), "saturate(-0.0) may keep -0.0 sign bit");
        assert_eq!(k.m.max_abs_f32(f_ui_tight), Some(255.0));
        assert!(k.m.is_provably_nonzero_finite_f32(f_clamp_pos));
        assert!(k.m.is_provably_nonzero_finite_f32(f_one_plus_sat));
        assert!(!k.m.is_provably_nonzero_finite_f32(f_fmax_eps));

        // Post-opt legacy_mul folding with host_float_bits=0 (strict IEEE -0.0 preservation):
        // - half-finite (clamp(fa, 1e-6, 1.0) * fb): nonzero-finite LHS -> folds away!
        // - full nonneg-finite (UiToFp(u8) * UiToFp(u8)): both finite & nonneg -> folds away!
        // - signed-finite (-sat * sampleCmp): could produce -0.0 -> MUST keep select!
        let prev_fb = crate::emit::lower::set_test_host_float_bits(Some(0));
        let m_half = k.m.bin(k.b, Bin::Mul, f_clamp_pos, f_unk2);
        let c_half = k.m.cmp(k.b, pred::OEQ, f_clamp_pos, f0);
        let sel_half = k.m.select(k.b, c_half, f0, m_half);

        let m_full = k.m.bin(k.b, Bin::Mul, f_ui_tight, f_ui_tight);
        let c_a = k.m.cmp(k.b, pred::OEQ, f_ui_tight, f0);
        let c_b = k.m.cmp(k.b, pred::OEQ, f_ui_tight, f0);
        let c_or = k.m.bin(k.b, Bin::Or, c_a, c_b);
        let sel_full = k.m.select(k.b, c_or, f0, m_full);

        // Signed-finite * signed-finite (`-sat * sampleCmp` could produce -0.0): MUST keep select!
        let neg_zero = k.m.f32(0x8000_0000);
        let neg_sat = k.m.bin(k.b, Bin::Sub, neg_zero, f_sat);
        let m_signed = k.m.bin(k.b, Bin::Mul, neg_sat, f_scmp);
        let cs_a = k.m.cmp(k.b, pred::OEQ, neg_sat, f0);
        let cs_b = k.m.cmp(k.b, pred::OEQ, f_scmp, f0);
        let cs_or = k.m.bin(k.b, Bin::Or, cs_a, cs_b);
        let sel_signed = k.m.select(k.b, cs_or, f0, m_signed);

        let out0 = k.m.cast(k.b, Cast::Bitcast, sel_half, i32t);
        let out1 = k.m.cast(k.b, Cast::Bitcast, sel_full, i32t);
        let out2 = k.m.cast(k.b, Cast::Bitcast, sel_signed, i32t);
        k.m.call(k.b, k.writes, vec![out0, out1]);
        k.m.call(k.b, k.writes, vec![out2, k0]);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(ALL);
        crate::emit::lower::set_test_host_float_bits(prev_fb);

        let selects = k.m.blocks[k.b]
            .body
            .iter()
            .filter(|&&id| matches!(k.m.insts[id as usize].op, Op::Select(..)))
            .count();
        assert_eq!(
            selects, 1,
            "sel_half and sel_full must fold away while signed sel_signed stays (selects={selects})"
        );
    }

    #[test]
    fn retype_float_phis_retypes_loop_and_rejects_signaling_nans() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, one_f) = (k.m.i32(0), k.m.i32(1), k.m.f32(1.0f32.to_bits()));
        let (k_psnan, k_nsnan, k_msnan, k_qnan, k_inf) = (
            k.m.i32(0x7f80_0001),
            k.m.i32(0xff80_0001),
            k.m.i32(0x7fbf_ffff),
            k.m.i32(0xffc0_0001),
            k.m.i32(0x7f80_0000),
        );
        let sel = k.m.call(k.b, k.reads, vec![k0, k0]);
        let c1 = k.m.cmp(k.b, pred::EQ, sel, k0);
        let (b1, b2, head, exit) = (k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c1, b1, b2));
        k.m.terminate(b1, Term::Br(head));
        k.m.terminate(b2, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.set_phi(idx, vec![(k0, b1), (k0, b2), (next_idx, head)]);

        let make_loop_phi = |m: &mut Module, init_a: V, init_b: V| {
            let p = m.phi(head, i32t);
            let pf = m.cast(head, Cast::Bitcast, p, f32t);
            let next_f = m.bin(head, Bin::Add, pf, one_f);
            let next_i = m.cast(head, Cast::Bitcast, next_f, i32t);
            m.set_phi(p, vec![(init_a, b1), (init_b, b2), (next_i, head)]);
            (p, m.cast(exit, Cast::Bitcast, p, f32t))
        };
        let (p_psnan, o_psnan) = make_loop_phi(&mut k.m, k_psnan, k_inf);
        let (p_nsnan, o_nsnan) = make_loop_phi(&mut k.m, k_nsnan, k_inf);
        let (p_msnan, o_msnan) = make_loop_phi(&mut k.m, k_msnan, k_inf);
        let (p_qnan, o_qnan) = make_loop_phi(&mut k.m, k_qnan, k_inf);
        k.m.terminate(head, Term::CondBr(more, head, exit));

        let s0 = k.m.bin(exit, Bin::Add, o_psnan, o_nsnan);
        let s1 = k.m.bin(exit, Bin::Add, o_msnan, o_qnan);
        let sum = k.m.bin(exit, Bin::Add, s0, s1);
        let out = k.m.cast(exit, Cast::FpToUi, sum, i32t);
        k.m.call(exit, k.writes, vec![k0, out]);
        k.m.terminate(exit, Term::Ret);

        assert!(k.m.retype_float_phis());
        let ty_of = |v: V| match v {
            V::Inst(id) => k.m.insts[id as usize].ty,
            _ => unreachable!(),
        };
        assert_eq!(ty_of(p_psnan), i32t, "+sNaN phi must remain i32");
        assert_eq!(ty_of(p_nsnan), i32t, "-sNaN phi must remain i32");
        assert_eq!(ty_of(p_msnan), i32t, "max-payload sNaN phi must remain i32");
        assert_eq!(ty_of(p_qnan), f32t, "qNaN/Inf phi should retype to f32");
        assert!(!k.m.retype_float_phis(), "retype_float_phis must be idempotent");
        k.m.write();
    }

    #[test]
    fn factor_select_i1_rewrites_single_use_and_guards_multi_use() {
        let mut k = kit();
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let v0 = k.m.call(k.b, k.reads, vec![k0, k0]);
        let v1 = k.m.call(k.b, k.reads, vec![k0, k1]);
        let v2 = k.m.call(k.b, k.reads, vec![k0, k2]);
        let c = k.m.cmp(k.b, pred::NE, v0, k0);
        let a = k.m.cmp(k.b, pred::NE, v1, k0);
        let b = k.m.cmp(k.b, pred::NE, v2, k0);

        // Single-use Pattern 1: select(c, a, and(a, b)) -> and(a, or(c, b))
        let inner_and = k.m.bin(k.b, Bin::And, a, b);
        let sel1 = k.m.select(k.b, c, a, inner_and);
        // Single-use Pattern 2: select(c, or(a, b), a) -> or(a, and(c, b))
        let inner_or = k.m.bin(k.b, Bin::Or, a, b);
        let sel2 = k.m.select(k.b, c, inner_or, a);
        // Multi-use inner_and must NOT be rewritten
        let shared_and = k.m.bin(k.b, Bin::And, a, b);
        let sel3 = k.m.select(k.b, c, a, shared_and);

        let i32t = k.m.int(32);
        let z1 = k.m.cast(k.b, Cast::ZExt, sel1, i32t);
        let z2 = k.m.cast(k.b, Cast::ZExt, sel2, i32t);
        let z3 = k.m.cast(k.b, Cast::ZExt, sel3, i32t);
        let z4 = k.m.cast(k.b, Cast::ZExt, shared_and, i32t);
        k.m.call(k.b, k.writes, vec![z1, z2]);
        k.m.call(k.b, k.writes, vec![z3, z4]);
        k.m.terminate(k.b, Term::Ret);

        assert!(k.m.factor_select_i1());
        let V::Inst(s1) = sel1 else { unreachable!() };
        let V::Inst(s2) = sel2 else { unreachable!() };
        let V::Inst(s3) = sel3 else { unreachable!() };
        assert!(matches!(k.m.insts[s1 as usize].op, Op::Bin(Bin::And, x, _) if x == a));
        assert!(matches!(k.m.insts[s2 as usize].op, Op::Bin(Bin::Or, x, _) if x == a));
        assert!(matches!(k.m.insts[s3 as usize].op, Op::Select(..)));
    }

    #[test]
    fn coalesce_raw_loads_rejects_unaligned_byte_deltas() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(0);
        let base_raw = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
        // Make `base` 8-byte aligned so both `base + 6` and `base | 6` decompose to delta 6.
        let k3 = s.m.i32(3);
        let base = s.m.bin(b, Bin::Shl, base_raw, k3);
        let k6 = s.m.i32(6);
        let off_add6 = s.m.bin(b, Bin::Add, base, k6);
        let off_or6 = s.m.bin(b, Bin::Or, base, k6);
        let l0 = s.raw_buffer_load_i32(b, h, base, 1, 4, true);
        let l_add6 = s.raw_buffer_load_i32(b, h, off_add6, 1, 4, true);
        let l_or6 = s.raw_buffer_load_i32(b, h, off_or6, 1, 4, true);
        let e0 = s.m.extract(b, l0, 0);
        let e1 = s.m.extract(b, l_add6, 0);
        let e2 = s.m.extract(b, l_or6, 0);
        let sum01 = s.m.bin(b, Bin::Add, e0, e1);
        let sum = s.m.bin(b, Bin::Add, sum01, e2);
        let out_h = s.root_uav_handle(0);
        let k0 = s.m.i32(0);
        let undef = s.m.undef(s.t.i32);
        let mask1 = s.m.i8(1);
        let align4 = s.m.i32(4);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[out_h, k0, undef, sum, undef, undef, undef, mask1, align4],
        );
        s.m.terminate(b, Term::Ret);

        let before_loads = s.m.blocks[b]
            .body
            .iter()
            .filter(|&&id| s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.i32").is_some())
            .count();
        assert_eq!(before_loads, 3);
        assert!(
            !s.m.coalesce_raw_loads(),
            "non-4-byte-aligned deltas (0 vs +6 / |6) must NEVER coalesce into a truncated wide load"
        );
        for &id in &s.m.blocks[b].body {
            if let Some(args) = s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.i32") {
                assert_eq!(s.m.int_k(args[4]), Some((8, 1)));
            }
        }
    }

    #[test]
    fn uniform_heap_first_lane_cse_collapses_handles_and_loads_while_preserving_rlf() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        s.m.set_preserve_heap_first_lane(true);
        let entry = s.entry;
        let then_b = s.m.new_block();
        let else_b = s.m.new_block();
        let join = s.m.new_block();
        let loop_pre = s.m.new_block();
        let loop_hdr = s.m.new_block();
        let exit = s.m.new_block();

        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k4 = s.m.i32(4);
        let limit = s.m.i32(1024);
        let false_v = s.m.bool(false);
        let cbv = s.root_cbv_handle(0);
        let cb_ret = s.op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            s.t.cbuf_ret,
            59,
            &[cbv, k0],
        );
        let uni_idx = s.m.extract(entry, cb_ret, 0);
        let div_v = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let cond = s.m.cmp(entry, pred::NE, div_v, k0);

        let emit_load = |s: &mut Shader, blk: usize, idx: V| -> V {
            let rlf = s.op(blk, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[idx]);
            let clamped = s.op(blk, "binary.i32", Attr::ReadNone, i32t, 40, &[rlf, limit]);
            let raw_h = s.op(
                blk,
                "createHandleFromHeap",
                Attr::ReadNone,
                s.t.handle,
                218,
                &[clamped, false_v, false_v],
            );
            let p_words = [s.m.i32(11), s.m.i32(0)];
            let props = s.m.aggregate(s.t.props, &p_words);
            let ann = s.op(blk, "annotateHandle", Attr::ReadNone, s.t.handle, 216, &[raw_h, props]);
            let load = s.raw_buffer_load_i32(blk, ann, k0, 1, 4, true);
            s.m.extract(blk, load, 0)
        };

        // Dominating uniform handle + load in entry, plus an intervening UAV store (`Effect::Writes`).
        let v_entry = emit_load(&mut s, entry, uni_idx);
        let uav = s.root_uav_handle(0);
        let undef = s.m.undef(i32t);
        let m1 = s.m.i8(1);
        s.op(
            entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k4, undef, v_entry, undef, undef, undef, m1, k4],
        );
        // Same uniform handle after Effect::Writes in entry!
        let v_after_store = emit_load(&mut s, entry, uni_idx);
        s.m.terminate(entry, Term::CondBr(cond, then_b, else_b));

        // Duplicate uniform handles in sibling branches (`then_b` & `else_b`) using a second uniform idx.
        let uni_idx2 = s.m.extract(entry, cb_ret, 1);
        let v_then = emit_load(&mut s, then_b, uni_idx2);
        s.m.terminate(then_b, Term::Br(join));
        let v_else = emit_load(&mut s, else_b, uni_idx2);
        s.m.terminate(else_b, Term::Br(join));
        let v_branch = s.m.phi(join, i32t);
        s.m.set_phi(v_branch, vec![(v_then, then_b), (v_else, else_b)]);
        s.m.terminate(join, Term::Br(loop_pre));

        // Loop with a third uniform handle inside the header (must hoist to preheader).
        let uni_idx3 = s.m.extract(entry, cb_ret, 2);
        s.m.terminate(loop_pre, Term::Br(loop_hdr));
        let it = s.m.phi(loop_hdr, i32t);
        let v_loop = emit_load(&mut s, loop_hdr, uni_idx3);
        let next_it = s.m.bin(loop_hdr, Bin::Add, it, k1);
        let more = s.m.cmp(loop_hdr, pred::IULT, next_it, k4);
        s.m.set_phi(it, vec![(k0, loop_pre), (next_it, loop_hdr)]);
        s.m.terminate(loop_hdr, Term::CondBr(more, loop_hdr, exit));

        let s0 = s.m.bin(exit, Bin::Add, v_entry, v_after_store);
        let s1 = s.m.bin(exit, Bin::Add, v_branch, v_loop);
        let total = s.m.bin(exit, Bin::Add, s0, s1);
        s.op(
            exit,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k0, undef, total, undef, undef, undef, m1, k4],
        );
        s.m.terminate(exit, Term::Ret);

        s.m.optimise(ALL);

        let count_calls = |m: &Module, name: &str| -> usize {
            m.blocks
                .iter()
                .flat_map(|blk| &blk.body)
                .filter(|&&id| m.call_args(V::Inst(id), name).is_some())
                .count()
        };
        // 3 distinct uniform indices (uni_idx, uni_idx2, uni_idx3):
        // - uni_idx was used twice (before & after store) -> collapsed to 1 handle & 1 rlf!
        // - uni_idx2 was duplicated across sibling branches -> hoisted & collapsed to 1 handle & 1 rlf!
        // - uni_idx3 was inside loop_hdr -> hoisted out of loop_hdr!
        // - EVERY createHandleFromHeap STILL has waveReadLaneFirst.i32 preserved!
        assert_eq!(count_calls(&s.m, "dx.op.createHandleFromHeap"), 3);
        assert_eq!(count_calls(&s.m, "dx.op.waveReadLaneFirst.i32"), 3);
        // Loop header must have NO createHandleFromHeap or waveReadLaneFirst left in it.
        assert!(
            s.m.blocks[loop_hdr]
                .body
                .iter()
                .all(|&id| s.m.call_args(V::Inst(id), "dx.op.createHandleFromHeap").is_none()
                    && s.m.call_args(V::Inst(id), "dx.op.waveReadLaneFirst.i32").is_none()),
            "uniform waveReadLaneFirst + heap handle must hoist out of loop header"
        );
        // Every remaining createHandleFromHeap must still trace its index through waveReadLaneFirst.
        for blk in &s.m.blocks {
            for &id in &blk.body {
                if let Some(args) = s.m.call_args(V::Inst(id), "dx.op.createHandleFromHeap") {
                    let clamped = args[1];
                    let umin_args = s
                        .m
                        .call_args(clamped, "dx.op.binary.i32")
                        .expect("clamped umin arg");
                    assert!(
                        s.m.call_args(umin_args[1], "dx.op.waveReadLaneFirst.i32").is_some(),
                        "waveReadLaneFirst must remain intact in front of createHandleFromHeap"
                    );
                }
            }
        }
    }

    #[test]
    fn divergent_wave_read_lane_first_is_never_hoisted_or_csed_across_branches_or_writes() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        s.m.set_preserve_heap_first_lane(true);
        let entry = s.entry;
        let then_b = s.m.new_block();
        let else_b = s.m.new_block();
        let join = s.m.new_block();
        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let limit = s.m.i32(1024);
        let false_v = s.m.bool(false);
        let div = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let cond = s.m.cmp(entry, pred::NE, div, k0);
        let uav = s.root_uav_handle(0);
        let undef = s.m.undef(i32t);
        let m1 = s.m.i8(1);

        let emit_div = |s: &mut Shader, blk: usize| -> V {
            let rlf = s.op(blk, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[div]);
            let clamped = s.op(blk, "binary.i32", Attr::ReadNone, i32t, 40, &[rlf, limit]);
            let raw_h = s.op(
                blk,
                "createHandleFromHeap",
                Attr::ReadNone,
                s.t.handle,
                218,
                &[clamped, false_v, false_v],
            );
            let p_words = [s.m.i32(11), s.m.i32(0)];
            let props = s.m.aggregate(s.t.props, &p_words);
            let ann = s.op(blk, "annotateHandle", Attr::ReadNone, s.t.handle, 216, &[raw_h, props]);
            let load = s.raw_buffer_load_i32(blk, ann, k0, 1, 4, true);
            s.m.extract(blk, load, 0)
        };

        // Entry before & after store, plus both arms of a divergent branch.
        let a0 = emit_div(&mut s, entry);
        s.op(
            entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k4, undef, a0, undef, undef, undef, m1, k4],
        );
        let a1 = emit_div(&mut s, entry);
        s.m.terminate(entry, Term::CondBr(cond, then_b, else_b));
        let t_val = emit_div(&mut s, then_b);
        s.m.terminate(then_b, Term::Br(join));
        let e_val = emit_div(&mut s, else_b);
        s.m.terminate(else_b, Term::Br(join));
        let p = s.m.phi(join, i32t);
        s.m.set_phi(p, vec![(t_val, then_b), (e_val, else_b)]);
        let sum = s.m.bin(join, Bin::Add, a1, p);
        s.op(
            join,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k0, undef, sum, undef, undef, undef, m1, k4],
        );
        s.m.terminate(join, Term::Ret);

        s.m.optimise(ALL);

        let count_in = |blk: usize| -> usize {
            s.m.blocks[blk]
                .body
                .iter()
                .filter(|&&id| s.m.call_args(V::Inst(id), "dx.op.waveReadLaneFirst.i32").is_some())
                .count()
        };
        assert_eq!(count_in(entry), 2, "divergent waveReadLaneFirst must NOT CSE across Effect::Writes");
        assert_eq!(count_in(then_b), 1, "divergent waveReadLaneFirst in then_b must stay in then_b");
        assert_eq!(count_in(else_b), 1, "divergent waveReadLaneFirst in else_b must stay in else_b");
    }

    #[test]
    fn raw_load_wider_mask_subsumption_respects_status_extract_safety() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);

        // Wide load (mask 15) followed by a narrow safe load (mask 3, no status extract)
        // and a narrow unsafe load (mask 1, extracts lane 4 residency/OOB status).
        let wide = s.raw_buffer_load_i32(b, h, k0, 15, 4, true);
        let narrow_safe = s.raw_buffer_load_i32(b, h, k0, 3, 4, true);
        let narrow_status = s.raw_buffer_load_i32(b, h, k0, 1, 4, true);
        let w0 = s.m.extract(b, wide, 2);
        let n1 = s.m.extract(b, narrow_safe, 1);
        let st = s.m.extract(b, narrow_status, 4);
        let sum0 = s.m.bin(b, Bin::Add, w0, n1);
        let sum = s.m.bin(b, Bin::Add, sum0, st);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k0, undef, sum, undef, undef, undef, m1, k4],
        );
        s.m.terminate(b, Term::Ret);

        s.m.optimise(LOADS | DEAD);

        let loads: Vec<u32> = s.m.blocks[b]
            .body
            .iter()
            .copied()
            .filter(|&id| s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.i32").is_some())
            .collect();
        assert_eq!(
            loads.len(),
            2,
            "narrow_safe must reuse wide load while narrow_status (extract lane 4) must stay separate"
        );
    }

    #[test]
    fn branch_fact_implies_folds_lane_local_select_and_preserves_cross_lane_sample() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        let entry = s.entry;
        let then_b = s.m.new_block();
        let else_b = s.m.new_block();
        let i32t = s.t.i32;
        let f32t = s.t.f32;
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k4 = s.m.i32(4);
        let x = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let y = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k1, k0, k0, k0]);
        let c1 = s.m.cmp(entry, pred::NE, x, k0);
        let c2 = s.m.cmp(entry, pred::NE, y, k0);
        let both = s.m.bin(entry, Bin::And, c1, c2);
        let sel_local = s.m.select(entry, c1, x, k1);
        let sel_cross = s.m.select(entry, c1, x, k4);
        s.m.terminate(entry, Term::CondBr(both, then_b, else_b));

        let uav = s.root_uav_handle(0);
        let undef = s.m.undef(i32t);
        let m1 = s.m.i8(1);
        // Lane-local consumer inside `then_b` where `both == true` implies `c1 == true`.
        let local_sum = s.m.bin(then_b, Bin::Add, sel_local, k1);
        s.op(
            then_b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k0, undef, local_sum, undef, undef, undef, m1, k4],
        );
        // Cross-lane consumer (implicit-LOD derivative) in `then_b`: must NOT fold `sel_cross`!
        let cross_f = s.m.cast(then_b, Cast::Bitcast, sel_cross, f32t);
        let deriv = s.op(then_b, "unary.f32", Attr::ReadNone, f32t, 83, &[cross_f]);
        let deriv_i = s.m.cast(then_b, Cast::Bitcast, deriv, i32t);
        s.op(
            then_b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k4, undef, deriv_i, undef, undef, undef, m1, k4],
        );
        s.m.terminate(then_b, Term::Ret);
        s.m.terminate(else_b, Term::Ret);

        s.m.optimise(GUARDS | DEAD);

        assert!(matches!(sel_local, V::Inst(id) if !s.m.blocks[entry].body.contains(&id)));
        assert!(matches!(sel_cross, V::Inst(id) if s.m.blocks[entry].body.contains(&id)));
    }

    #[test]
    fn wave_uniform_set_rejects_divergent_loop_escapes_and_quad_derivatives() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        let entry = s.entry;
        let loop_h = s.m.new_block();
        let exit_b = s.m.new_block();
        let i32t = s.t.i32;
        let f32t = s.t.f32;
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let lane_v = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let uni_c = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let uni_f = s.m.cast(entry, Cast::SiToFp, uni_c, f32t);
        // Quad derivative on a uniform input still depends on neighbor lanes -> NOT uniform.
        let deriv = s.op(entry, "unary.f32", Attr::ReadNone, f32t, 83, &[uni_f]);
        // Genuine uniform `waveReadLaneFirst` outside divergent loops -> uniform.
        let rfl_outer = s.op(entry, "waveReadLaneFirst.i32", Attr::ReadNone, i32t, 118, &[uni_c]);
        s.m.terminate(entry, Term::Br(loop_h));

        // Divergent loop: exits on `lane_v != 0`, defines `rfl_loop = waveReadLaneFirst(lane_v)`.
        let rfl_loop = s.op(loop_h, "waveReadLaneFirst.i32", Attr::ReadNone, i32t, 118, &[lane_v]);
        let cond = s.m.cmp(loop_h, pred::NE, lane_v, k0);
        s.m.terminate(loop_h, Term::CondBr(cond, exit_b, loop_h));

        // Post-loop use of `rfl_loop` as a heap handle index with `nonUniform=true`.
        let false_v = s.m.bool(false);
        let true_v = s.m.bool(true);
        let h_escape = s.op(
            exit_b,
            "createHandleFromHeap",
            Attr::ReadNone,
            s.t.handle,
            218,
            &[rfl_loop, false_v, true_v],
        );
        let uav = s.root_uav_handle(0);
        let undef = s.m.undef(i32t);
        let m1 = s.m.i8(1);
        let d_bits = s.m.cast(exit_b, Cast::Bitcast, deriv, i32t);
        let sum = s.m.bin(exit_b, Bin::Add, rfl_outer, d_bits);
        s.op(
            exit_b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k0, undef, sum, undef, undef, undef, m1, k4],
        );
        let _ = s.raw_buffer_load_i32(exit_b, h_escape, k0, 1, 4, true);
        s.m.terminate(exit_b, Term::Ret);

        let uni = s.m.wave_uniform_set();
        assert!(matches!(rfl_outer, V::Inst(id) if uni[id as usize]), "outer uniform rfl stays uniform");
        assert!(matches!(deriv, V::Inst(id) if !uni[id as usize]), "quad derivative 83 must NOT be uniform");
        assert!(
            matches!(rfl_loop, V::Inst(id) if !uni[id as usize]),
            "waveReadLaneFirst escaping a divergent loop must NOT be uniform"
        );

        // `FOLD` must NOT clear `nonUniform=true` on cross-block `rfl_loop` handle.
        s.m.optimise(FOLD | IDIOMS);
        if let V::Inst(hid) = h_escape
            && let Op::Call(_, args) = &s.m.insts[hid as usize].op
        {
            assert_eq!(
                s.m.int_k(args[3]),
                Some((1, 1)),
                "cross-block divergent-loop waveReadLaneFirst must keep nonUniform=true"
            );
        } else {
            panic!("expected h_escape to remain createHandleFromHeap");
        }
    }

    #[test]
    fn wave_uniform_set_rejects_multi_exit_loop_with_divergent_routing_and_uniform_exits() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        let entry = s.entry;
        let b1_header = s.m.new_block();
        let b2_early = s.m.new_block();
        let b3_latch = s.m.new_block();
        let b4_exit = s.m.new_block();
        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let false_v = s.m.bool(false);
        let true_v = s.m.bool(true);

        let lane_v = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let div_c = s.m.cmp(entry, pred::NE, lane_v, k0);
        let g0 = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let g1 = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k1]);
        let u1 = s.m.cmp(entry, pred::NE, g0, k0);
        let u2 = s.m.cmp(entry, pred::NE, g1, k0);
        s.m.terminate(entry, Term::Br(b1_header));

        // 1 (header): %rfl = waveReadLaneFirst(118, %lane_v); CondBr(%div_c, 2, 3)
        let rfl = s.op(b1_header, "waveReadLaneFirst.i32", Attr::ReadNone, i32t, 118, &[lane_v]);
        s.m.terminate(b1_header, Term::CondBr(div_c, b2_early, b3_latch));
        // 2: CondBr(%u1, 4, 3) — uniform exit guard, reachable only on the true arm of %div_c
        s.m.terminate(b2_early, Term::CondBr(u1, b4_exit, b3_latch));
        // 3: CondBr(%u2, 4, 1) — uniform exit/latch guard
        s.m.terminate(b3_latch, Term::CondBr(u2, b4_exit, b1_header));
        // 4: post-loop heap handle using escaped %rfl with nonUniform=true
        let h_escape = s.op(
            b4_exit,
            "createHandleFromHeap",
            Attr::ReadNone,
            s.t.handle,
            218,
            &[rfl, false_v, true_v],
        );
        let _ = s.raw_buffer_load_i32(b4_exit, h_escape, k0, 1, 4, true);
        s.m.terminate(b4_exit, Term::Ret);

        let uni = s.m.wave_uniform_set();
        assert!(
            matches!(rfl, V::Inst(id) if !uni[id as usize]),
            "rfl escaping multi-exit loop with divergent routing between uniform exits must NOT be uniform"
        );

        s.m.optimise(FOLD | IDIOMS);
        if let V::Inst(hid) = h_escape
            && let Op::Call(_, args) = &s.m.insts[hid as usize].op
        {
            assert_eq!(
                s.m.int_k(args[3]),
                Some((1, 1)),
                "escaped multi-exit loop handle must keep nonUniform=true"
            );
        } else {
            panic!("expected h_escape to remain createHandleFromHeap");
        }
    }

    #[test]
    fn hoist_heap_handles_blocks_non_uniform_index_and_trapping_div_above_divergent_branch() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        let entry = s.entry;
        let then_b = s.m.new_block();
        let else_b = s.m.new_block();
        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let false_v = s.m.bool(false);
        let div_idx = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let cond = s.m.cmp(entry, pred::NE, div_idx, k0);
        s.m.terminate(entry, Term::CondBr(cond, then_b, else_b));

        // Duplicate `createHandleFromHeap(div_idx, ..., nonUniform=false)` on both sides of
        // a divergent branch (e.g., uniform inside each branch, NOT uniform at `entry`).
        let h_then = s.op(
            then_b,
            "createHandleFromHeap",
            Attr::ReadNone,
            s.t.handle,
            218,
            &[div_idx, false_v, false_v],
        );
        let h_else = s.op(
            else_b,
            "createHandleFromHeap",
            Attr::ReadNone,
            s.t.handle,
            218,
            &[div_idx, false_v, false_v],
        );
        let _ = s.raw_buffer_load_i32(then_b, h_then, k0, 1, 4, true);
        let _ = s.raw_buffer_load_i32(else_b, h_else, k0, 1, 4, true);
        s.m.terminate(then_b, Term::Ret);
        s.m.terminate(else_b, Term::Ret);

        let hoisted = s.m.hoist_heap_handles();
        assert!(!hoisted, "non-wave-uniform handle index must NOT hoist above divergent branch");
    }

    #[test]
    fn fmad_constant_fold_uses_fma_and_strict_fp_protects_p_lo_mul() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        s.m.fast_fp = true;
        let b = s.entry;
        let f32t = s.t.f32;
        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);

        // 1) Constant FMad fold must match exact `x.mul_add(y, z)` (not double-rounded `x * y + z`).
        // 1.0000001 * 1.0000001 - 1.0000002 differs between `mul_add` and `x * y + z`!
        let a_f = f32::from_bits(0x3f80_0001); // 1 + 2^-23
        let c_f = -f32::from_bits(0x3f80_0002); // -(1 + 2^-22)
        assert_ne!(a_f.mul_add(a_f, c_f).to_bits(), (a_f * a_f + c_f).to_bits());
        let va = s.m.f32(a_f.to_bits());
        let vc = s.m.f32(c_f.to_bits());
        let folded_fma = s.op(b, "tertiary.f32", Attr::ReadNone, f32t, 46, &[va, va, vc]);

        // 2) `p_lo = fmul(x, c_lo)` feeding arg 3 of `FMad(46)` must be marked strict in `strict_fp_insts()`.
        let raw_i = s.op(b, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let x = s.m.cast(b, Cast::UiToFp, raw_i, f32t);
        let c_hi = s.m.f32((1.0f32 / 255.0).to_bits());
        let c_lo = s.m.f32((f32::from_bits(0x3380_8081)).to_bits());
        let p_lo = s.m.bin(b, Bin::Mul, x, c_lo);
        let unpacked = s.op(b, "tertiary.f32", Attr::ReadNone, f32t, 46, &[x, c_hi, p_lo]);
        let sum = s.m.bin(b, Bin::Add, folded_fma, unpacked);
        let bits = s.m.cast(b, Cast::Bitcast, sum, i32t);
        let uav = s.root_uav_handle(0);
        let undef = s.m.undef(i32t);
        let m1 = s.m.i8(1);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, undef, bits, undef, undef, undef, m1, k4]);
        s.m.terminate(b, Term::Ret);

        let strict = s.m.strict_fp_insts();
        assert!(
            matches!(p_lo, V::Inst(id) if strict[id as usize]),
            "Bin::Mul feeding arg 3 of FMad(46) must be strict (no 0x1f fast flag)"
        );

        s.m.optimise(FOLD | DEAD);
        let expected = s.m.f32(a_f.mul_add(a_f, c_f).to_bits());
        let saw_exact = s.m.blocks[b].body.iter().any(|&id| {
            matches!(s.m.insts[id as usize].op, Op::Bin(Bin::Add, lhs, rhs) if lhs == expected || rhs == expected)
        });
        assert!(saw_exact, "constant FMad fold must use exact f32::mul_add");
    }

    #[test]
    fn wave_uniform_linear_phi_escape_reverse_bfs_multi_phi_and_cross_uses() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        let entry = s.entry;
        let mid0 = s.m.new_block();
        let mid1 = s.m.new_block();
        let mid2 = s.m.new_block();
        let pred_b = s.m.new_block();
        let side = s.m.new_block();
        let join = s.m.new_block();
        let u_then = s.m.new_block();
        let u_else = s.m.new_block();
        let u_join = s.m.new_block();
        let lp_hdr = s.m.new_block();
        let lp_after = s.m.new_block();
        let lp_far = s.m.new_block();
        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k2 = s.m.i32(2);

        let lane_v = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let g0 = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let div_c = s.m.cmp(entry, pred::NE, lane_v, k0);
        let uni_c = s.m.cmp(entry, pred::NE, g0, k0);
        // entry -> CondBr(uni_c, mid0, side);
        // mid0  -> CondBr(div_c, mid1, pred_b);
        // mid1  -> Br(mid2);  (inside region, does NOT directly escape!)
        // mid2  -> CondBr(uni_c, side, pred_b);  (directly escapes to `side`)
        // pred_b -> join; side -> join.
        // Reverse-BFS must seed `mid2`, propagate backwards `mid2 -> mid1`,
        // so `mid0`'s CondBr(div_c, mid1, pred_b) sees `escape_gen[mid1] == rgen`
        // and disqualifies BOTH Phis in `join`!
        s.m.terminate(entry, Term::CondBr(uni_c, mid0, side));
        s.m.terminate(mid0, Term::CondBr(div_c, mid1, pred_b));
        s.m.terminate(mid1, Term::Br(mid2));
        s.m.terminate(mid2, Term::CondBr(uni_c, side, pred_b));
        s.m.terminate(pred_b, Term::Br(join));
        s.m.terminate(side, Term::Br(join));

        let phi1 = s.m.phi(join, i32t);
        s.m.set_phi(phi1, vec![(k1, pred_b), (k2, side)]);
        let phi2 = s.m.phi(join, i32t);
        s.m.set_phi(phi2, vec![(g0, pred_b), (k0, side)]);
        // Uniform diamond after join -> `u_phi` must remain uniform!
        s.m.terminate(join, Term::CondBr(uni_c, u_then, u_else));
        s.m.terminate(u_then, Term::Br(u_join));
        s.m.terminate(u_else, Term::Br(u_join));
        let u_phi = s.m.phi(u_join, i32t);
        s.m.set_phi(u_phi, vec![(k1, u_then), (k2, u_else)]);
        s.m.terminate(u_join, Term::Br(lp_hdr));

        // Divergent-exit loop whose `rfl` is used 2 blocks later (`lp_far`) via `cross_uses`.
        let rfl_lp = s.op(lp_hdr, "waveReadLaneFirst.i32", Attr::ReadNone, i32t, 118, &[lane_v]);
        s.m.terminate(lp_hdr, Term::CondBr(div_c, lp_hdr, lp_after));
        s.m.terminate(lp_after, Term::Br(lp_far));
        let sum_far = s.m.bin(lp_far, Bin::Add, rfl_lp, u_phi);
        let _ = s.m.bin(lp_far, Bin::Add, sum_far, phi1);
        let _ = s.m.bin(lp_far, Bin::Add, sum_far, phi2);
        s.m.terminate(lp_far, Term::Ret);

        let uni = s.m.wave_uniform_set();
        assert!(
            matches!(phi1, V::Inst(id) if !uni[id as usize]),
            "phi1 must be non-uniform via 2-hop reverse-BFS can_escape mid2 -> mid1"
        );
        assert!(
            matches!(phi2, V::Inst(id) if !uni[id as usize]),
            "second phi sharing cached (join, pred_b) edge must also be non-uniform"
        );
        assert!(
            matches!(u_phi, V::Inst(id) if uni[id as usize]),
            "uniform diamond phi must remain wave-uniform"
        );
        assert!(
            matches!(rfl_lp, V::Inst(id) if !uni[id as usize]),
            "rfl defined in divergent loop and used in lp_far must be caught by cross_uses"
        );
        assert!(
            matches!(sum_far, V::Inst(id) if !uni[id as usize]),
            "downstream consumer of escaped rfl must also become non-uniform"
        );
    }

    #[test]
    fn hoist_heap_handles_hoists_sibling_annotates_on_entry_handle_and_skips_single_block() {
        use crate::emit::shader::Shader;
        // Case A: handle is in entry block `0`, identical `annotateHandle` in sibling branches `1` & `2`.
        let mut s = Shader::new(true);
        let entry = s.entry;
        let then_b = s.m.new_block();
        let else_b = s.m.new_block();
        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let false_v = s.m.bool(false);
        let g0 = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let cond = s.m.cmp(entry, pred::NE, g0, k0);
        let h0 = s.op(
            entry,
            "createHandleFromHeap",
            Attr::ReadNone,
            s.t.handle,
            218,
            &[g0, false_v, false_v],
        );
        s.m.terminate(entry, Term::CondBr(cond, then_b, else_b));

        let p_words = [s.m.i32(11), s.m.i32(0)];
        let props = s.m.aggregate(s.t.props, &p_words);
        let a_then = s.op(then_b, "annotateHandle", Attr::ReadNone, s.t.handle, 216, &[h0, props]);
        let a_else = s.op(else_b, "annotateHandle", Attr::ReadNone, s.t.handle, 216, &[h0, props]);
        let _ = s.raw_buffer_load_i32(then_b, a_then, k0, 1, 4, true);
        let _ = s.raw_buffer_load_i32(else_b, a_else, k0, 1, 4, true);
        s.m.terminate(then_b, Term::Ret);
        s.m.terminate(else_b, Term::Ret);

        assert!(
            s.m.hoist_heap_handles(),
            "sibling annotateHandle calls on entry-block handle must still hoist"
        );
        let entry_annotates = s.m.blocks[entry]
            .body
            .iter()
            .filter(|&&id| matches!(&s.m.insts[id as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.annotateHandle"))
            .count();
        assert_eq!(entry_annotates, 1, "one annotateHandle must be hoisted into entry");
        // Second call has 0 non-entry handles/annotates -> early-out returns false.
        assert!(!s.m.hoist_heap_handles());
    }

    #[test]
    fn wave_uniform_and_rlf_fold_ignore_detached_calls_after_drop_unused_functions() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        let b = s.entry;
        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let g0 = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let cond = s.m.cmp(b, pred::NE, g0, k0);
        // Dead call to an extra intrinsic whose function declaration gets dropped
        // by `drop_unused_functions()`, leaving a stale `Func` index in `self.insts`.
        let dead_call = s.op(b, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let dead_sel = s.m.select(b, cond, dead_call, g0);
        let _ = dead_sel;
        // Live uniform `waveReadLaneFirst` feeding a store so the live function stays.
        let rlf = s.op(b, "waveReadLaneFirst.i32", Attr::ReadNone, i32t, 118, &[g0]);
        let uav = s.root_uav_handle(0);
        let undef = s.m.undef(i32t);
        let m1 = s.m.i8(1);
        let k4 = s.m.i32(4);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, k0, undef, rlf, undef, undef, undef, m1, k4]);
        s.m.terminate(b, Term::Ret);

        let effects = s.m.effects();
        s.m.drop_dead_insts(&effects);
        // Must not panic on detached `dead_call` / `dead_sel` referencing shrunk `self.funcs`.
        let uni = s.m.wave_uniform_set();
        assert!(matches!(g0, V::Inst(id) if uni[id as usize]));
        assert!(matches!(dead_call, V::Inst(id) if !uni[id as usize]));
        assert!(s.m.fold_uniform_wave_reads());
        // After DCE removes the now-dead `rlf`, a second `fold_uniform_wave_reads` must return false.
        let effects = s.m.effects();
        s.m.drop_dead_insts(&effects);
        assert!(!s.m.fold_uniform_wave_reads());
    }

    #[test]
    fn hoist_loop_invariant_nested_preheadered_loops_hoists_outer_wave_rlf() {
        use crate::emit::shader::Shader;
        let mut s = Shader::new(true);
        let entry = s.entry;
        let outer_hdr = s.m.new_block();
        let outer_mid = s.m.new_block();
        let inner_hdr = s.m.new_block();
        let outer_latch = s.m.new_block();
        let exit = s.m.new_block();
        let i32t = s.t.i32;
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let m1 = s.m.i8(1);
        let undef = s.m.undef(i32t);

        let g0 = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let lane = s.op(entry, "loadInput.i32", Attr::ReadNone, i32t, 4, &[k0, k0, k0, k0]);
        let cond = s.m.cmp(entry, pred::NE, lane, k0);
        let uav = s.root_uav_handle(0);
        // entry -> outer_hdr -> outer_mid (holds waveReadLaneFirst + preheader of inner_hdr)
        //       -> inner_hdr (self-loop) -> outer_latch (back to outer_hdr) -> exit.
        // Regardless of FxHashMap loop-visit order (`inner_hdr` before `outer_hdr`),
        // per-loop `seen_gen` must walk through `inner_hdr` to find `outer_mid`.
        s.m.terminate(entry, Term::Br(outer_hdr));
        s.m.terminate(outer_hdr, Term::Br(outer_mid));
        let rlf = s.op(outer_mid, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[g0]);
        s.m.terminate(outer_mid, Term::Br(inner_hdr));
        s.op(
            inner_hdr,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k0, undef, rlf, undef, undef, undef, m1, k4],
        );
        s.m.terminate(inner_hdr, Term::CondBr(cond, inner_hdr, outer_latch));
        s.m.terminate(outer_latch, Term::CondBr(cond, outer_hdr, exit));
        s.m.terminate(exit, Term::Ret);

        assert!(
            s.m.hoist_loop_invariant(),
            "outer-loop uniform waveReadLaneFirst before inner loop must hoist"
        );
        let V::Inst(rlf_id) = rlf else {
            panic!("expected V::Inst for rlf");
        };
        assert!(
            s.m.blocks[entry].body.contains(&rlf_id),
            "uniform waveReadLaneFirst in outer_mid must hoist to outer preheader `entry`"
        );
        assert!(
            !s.m.blocks[outer_mid].body.contains(&rlf_id),
            "hoisted waveReadLaneFirst must be removed from outer_mid"
        );
    }

    #[test]
    fn branch_on_negated_condition_swaps_targets() {
        let Diamond {
            k: Kit { mut m, b, writes, .. },
            x,
            y,
            c,
            then,
            other,
            ..
        } = diamond();
        m.call(then, writes, vec![x, x]);
        m.call(other, writes, vec![y, y]);
        let i1t = m.int(1);
        let one = m.int_const(i1t, 1);

        // Single negation: br (xor c, true), then, other -> br c, other, then.
        let not_c = m.bin(b, Bin::Xor, c, one);
        m.blocks[b].term = Some(Term::CondBr(not_c, then, other));
        assert!(m.branch_on_plain_conditions());
        assert!(matches!(
            m.blocks[b].term,
            Some(Term::CondBr(cond, t, f)) if cond == c && t == other && f == then
        ));
        assert!(!m.branch_on_plain_conditions());

        // Stacked negation: br (xor (xor c, true), true), then, other -> br c, then, other.
        let not_not_c = m.bin(b, Bin::Xor, one, not_c);
        m.blocks[b].term = Some(Term::CondBr(not_not_c, then, other));
        assert!(m.branch_on_plain_conditions());
        assert!(matches!(
            m.blocks[b].term,
            Some(Term::CondBr(cond, t, f)) if cond == c && t == then && f == other
        ));

        // Identical targets (t == f) are skipped.
        m.blocks[b].term = Some(Term::CondBr(not_c, then, then));
        assert!(!m.branch_on_plain_conditions());
        assert!(matches!(
            m.blocks[b].term,
            Some(Term::CondBr(cond, t, f)) if cond == not_c && t == then && f == then
        ));

        // End-to-end under FOLD | DEAD: branch uses plain `c` with swapped targets.
        m.blocks[b].term = Some(Term::CondBr(not_c, then, other));
        m.optimise(FOLD | DEAD);
        assert!(matches!(
            m.blocks[b].term,
            Some(Term::CondBr(cond, t, f)) if cond == c && t == other && f == then
        ));
        m.write();
    }

    #[test]
    fn keep_non_uniform_preserves_create_handle_from_heap_flag() {
        use crate::emit::shader::Shader;
        for keep in [false, true] {
            let mut s = Shader::new(false);
            s.m.set_keep_non_uniform(keep);
            let b = s.entry;
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let m1 = s.m.i8(1);
            let undef = s.m.undef(s.t.i32);
            let g0 = s.op(b, "groupId.i32", Attr::ReadNone, s.t.i32, 94, &[k0]);
            let h = s.heap_handle(b, g0, false, true, (11 | 0x1000, 0));
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[h, k0, undef, g0, undef, undef, undef, m1, k4],
            );
            s.m.terminate(b, Term::Ret);
            s.m.optimise(FOLD | DEAD);
            let mut nu_flag = None;
            for &id in &s.m.blocks[b].body {
                if let Some(args) = s.m.call_args(V::Inst(id), "dx.op.createHandleFromHeap") {
                    nu_flag = s.m.int_k(args[3]).map(|(_, v)| v != 0);
                }
            }
            assert_eq!(
                nu_flag,
                Some(keep),
                "keep_non_uniform={keep} must preserve nonUniform iff true"
            );
        }
    }
}

#[cfg(test)]
mod barrier_opt_tests {
    use super::*;
    use crate::emit::shader::Shader;

    fn emit_barrier(s: &mut Shader, b: usize, mode: u32) {
        let m = s.m.i32(mode);
        let void = s.t.void;
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[m]);
    }

    fn store_word(s: &mut Shader, b: usize, uav: V, value: V) {
        let zero = s.m.i32(0);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, zero, undef, value, undef, undef, undef, mask, align],
        );
    }

    #[test]
    fn w32_barrier_opt_is_separate_from_public_shader_opt() {
        let modes = |passes| {
            let mut s = Shader::new(false);
            s.lds_dwords = 4;
            let b = s.entry;
            let lds = s.lds();
            let zero = s.m.i32(0);
            let one = s.m.i32(1);
            let p0 = s.m.element(b, lds, zero);
            let p1 = s.m.element(b, lds, one);
            let uav = s.root_uav_handle(0);
            emit_barrier(&mut s, b, 11);
            let a = s.m.load(b, p0);
            emit_barrier(&mut s, b, 9);
            let c = s.m.load(b, p1);
            emit_barrier(&mut s, b, 11);
            let sum = s.m.bin(b, Bin::Add, a, c);
            store_word(&mut s, b, uav, sum);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(passes);
            s.m.barrier_modes()
        };
        assert_eq!(modes(ALL), [11, 9, 11]);
        assert_eq!(modes(W34_BARRIERS), [11, 11]);
        assert_eq!(modes(ALL | W34_BARRIERS), [11, 11]);
        assert_eq!(ALL & W34_BARRIERS, 0);
        assert_eq!(crate::emit::parse_shader_opt(Some("0xffffffff")), ALL);
    }

    #[test]
    fn adj_covered_barrier_dropped_and_stronger_kept() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let a = s.m.i32(3);
        let c = s.m.i32(5);
        emit_barrier(&mut s, b, 11);
        let _sum = s.m.bin(b, Bin::Add, a, c);
        emit_barrier(&mut s, b, 9);
        emit_barrier(&mut s, b, 15);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(W34_BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![11, 15]);
    }

    #[test]
    fn rar_lds_middle_barrier_dropped_and_intervening_store_kept() {
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let b = s.entry;
        let lds = s.lds();
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let p0 = s.m.element(b, lds, zero);
        let p1 = s.m.element(b, lds, one);
        s.m.store(b, p0, one);
        emit_barrier(&mut s, b, 9);
        let x = s.m.load(b, p0);
        emit_barrier(&mut s, b, 9);
        let y = s.m.load(b, p1);
        let sum = s.m.bin(b, Bin::Add, x, y);
        emit_barrier(&mut s, b, 9);
        s.m.store(b, p0, sum);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(W34_BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![9, 9]);

        let mut neg = Shader::new(false);
        neg.lds_dwords = 4;
        let b = neg.entry;
        let lds = neg.lds();
        let zero = neg.m.i32(0);
        let one = neg.m.i32(1);
        let p0 = neg.m.element(b, lds, zero);
        let p1 = neg.m.element(b, lds, one);
        emit_barrier(&mut neg, b, 9);
        let x = neg.m.load(b, p0);
        neg.m.store(b, p1, x);
        emit_barrier(&mut neg, b, 9);
        let _y = neg.m.load(b, p1);
        neg.m.terminate(b, Term::Ret);
        neg.m.optimise(W34_BARRIERS);
        assert_eq!(neg.m.barrier_modes(), vec![9, 9]);
    }

    #[test]
    fn dead_trailing_tgsm_barrier_dropped_while_uav_and_fence_only_kept() {
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let b = s.entry;
        let lds = s.lds();
        let zero = s.m.i32(0);
        let c0 = s.m.i8(0);
        let p0 = s.m.element(b, lds, zero);
        s.m.store(b, p0, zero);
        emit_barrier(&mut s, b, 9);
        let v = s.m.load(b, p0);
        emit_barrier(&mut s, b, 9);
        s.op(b, "storeOutput.i32", Attr::NoUnwind, s.t.void, 5, &[zero, zero, c0, v]);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(W34_BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![9]);

        let mut bare_tail = Shader::new(false);
        bare_tail.lds_dwords = 4;
        let b = bare_tail.entry;
        let lds = bare_tail.lds();
        let zero = bare_tail.m.i32(0);
        let p0 = bare_tail.m.element(b, lds, zero);
        bare_tail.m.store(b, p0, zero);
        emit_barrier(&mut bare_tail, b, 9);
        let _v = bare_tail.m.load(b, p0);
        emit_barrier(&mut bare_tail, b, 9);
        bare_tail.m.terminate(b, Term::Ret);
        bare_tail.m.optimise(W34_BARRIERS);
        assert_eq!(bare_tail.m.barrier_modes(), vec![9]);

        let mut uav_b = Shader::new(false);
        let b = uav_b.entry;
        emit_barrier(&mut uav_b, b, 11);
        uav_b.m.terminate(b, Term::Ret);
        uav_b.m.optimise(W34_BARRIERS);
        assert_eq!(uav_b.m.barrier_modes(), vec![11]);

        let mut fence_only = Shader::new(false);
        let b = fence_only.entry;
        emit_barrier(&mut fence_only, b, 8);
        fence_only.m.terminate(b, Term::Ret);
        fence_only.m.optimise(W34_BARRIERS);
        assert_eq!(fence_only.m.barrier_modes(), vec![8]);
    }

    #[test]
    fn group_sync_orders_uav_stores_and_aliasing_srv_reads() {
        for mode in [1, 9] {
            for split in [false, true] {
                let mut s = Shader::new(false);
                let entry = s.entry;
                let uav = s.root_uav_handle(0);
                let zero = s.m.i32(0);
                let read = s.raw_buffer_load_i32(entry, uav, zero, 1, 4, true);
                let word = s.m.extract(entry, read, 0);
                let b = if split {
                    let next = s.m.new_block();
                    s.m.terminate(entry, Term::Br(next));
                    next
                } else {
                    entry
                };
                emit_barrier(&mut s, b, mode);
                let one = s.m.i32(1);
                let updated = s.m.bin(b, Bin::Add, word, one);
                store_word(&mut s, b, uav, updated);
                s.m.terminate(b, Term::Ret);
                s.m.optimise(W34_BARRIERS);
                assert_eq!(s.m.barrier_modes(), [u64::from(mode)], "split={split}");
            }
        }

        for fixed in [true, false] {
            let mut s = Shader::new(false);
            s.lds_dwords = 2;
            let b = s.entry;
            let zero = s.m.i32(0);
            let one = s.m.i32(1);
            let lds = s.lds();
            let p = s.m.element(b, lds, zero);
            let q = s.m.element(b, lds, one);
            let srv = if fixed {
                s.root_srv_handle(SLOT_TABLES)
            } else {
                s.heap_handle(b, zero, false, false, (11, 0))
            };
            let uav = s.root_uav_handle(0);
            emit_barrier(&mut s, b, 9);
            let x = s.m.load(b, p);
            let raw = s.raw_buffer_load_i32(b, srv, zero, 1, 4, true);
            let word = s.m.extract(b, raw, 0);
            emit_barrier(&mut s, b, 9);
            let y = s.m.load(b, q);
            emit_barrier(&mut s, b, 9);
            let sum = s.m.bin(b, Bin::Add, x, y);
            let value = s.m.bin(b, Bin::Add, sum, word);
            store_word(&mut s, b, uav, value);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(W34_BARRIERS);
            // Bounded RAR middle barrier drops only for immutable host-table reads;
            // the final barrier before `rawBufferStore` is always preserved.
            let expected = if fixed { vec![9, 9] } else { vec![9, 9, 9] };
            assert_eq!(s.m.barrier_modes(), expected, "fixed={fixed}");
        }
    }

    #[test]
    fn mixed_barrier_modes_across_loop_backedge_preserve_fences() {
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let entry = s.entry;
        let header = s.m.new_block();
        let latch = s.m.new_block();
        let exit = s.m.new_block();

        let lds = s.lds();
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let four = s.m.i32(4);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let void = s.t.void;
        let i32t = s.t.i32;

        let p0 = s.m.element(entry, lds, zero);
        let p1 = s.m.element(entry, lds, one);
        let uav = s.root_uav_handle(0);
        let limit = s.op(entry, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[zero]);
        s.m.store(entry, p0, zero);
        emit_barrier(&mut s, entry, 15);
        s.m.terminate(entry, Term::Br(header));

        let iter = s.m.phi(header, i32t);
        emit_barrier(&mut s, header, 11);
        let x = s.m.load(header, p0);
        emit_barrier(&mut s, header, 11);
        let y = s.m.load(header, p1);
        emit_barrier(&mut s, header, 9);
        let z = s.m.load(header, p0);
        emit_barrier(&mut s, header, 13);
        let cond = s.m.cmp(header, pred::IULT, iter, limit);
        s.m.terminate(header, Term::CondBr(cond, latch, exit));

        let xy = s.m.bin(latch, Bin::Add, x, y);
        let sum = s.m.bin(latch, Bin::Add, xy, z);
        s.op(latch, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, sum, undef, undef, undef, mask, align]);
        emit_barrier(&mut s, latch, 4);
        s.m.store(latch, p0, sum);
        emit_barrier(&mut s, latch, 11);
        let a = s.m.load(latch, p0);
        emit_barrier(&mut s, latch, 9);
        let b_val = s.m.load(latch, p1);
        let out2 = s.m.bin(latch, Bin::Add, a, b_val);
        s.op(latch, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, four, undef, out2, undef, undef, undef, mask, align]);
        let next = s.m.bin(latch, Bin::Add, iter, one);
        s.m.terminate(latch, Term::Br(header));
        s.m.set_phi(iter, vec![(zero, entry), (next, latch)]);

        let out = s.m.bin(exit, Bin::Add, x, y);
        s.op(exit, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, out, undef, undef, undef, mask, align]);
        emit_barrier(&mut s, exit, 11);
        emit_barrier(&mut s, exit, 13);
        emit_barrier(&mut s, exit, 9);
        s.m.terminate(exit, Term::Ret);

        s.m.optimise(ALL | W34_BARRIERS);
        assert_eq!(s.m.block_barrier_modes(entry), vec![15]);
        assert_eq!(s.m.block_barrier_modes(header), vec![11, 11, 13]);
        assert_eq!(s.m.block_barrier_modes(latch), vec![4, 11, 9]);
        assert_eq!(s.m.block_barrier_modes(exit), vec![11, 13]);
    }

    #[test]
    fn raw_buffer_load_with_texture_store_preserves_barrier() {
        for fixed in [true, false] {
            let mut s = Shader::new(false);
            s.lds_dwords = 2;
            let b = s.entry;
            let zero = s.m.i32(0);
            let one = s.m.i32(1);
            let undef_i = s.m.undef(s.t.i32);
            let mask = s.m.i8(1);
            let lds = s.lds();
            let p = s.m.element(b, lds, zero);
            let q = s.m.element(b, lds, one);
            let srv = if fixed {
                s.root_srv_handle(SLOT_TABLES)
            } else {
                s.heap_handle(b, zero, false, false, (11, 0))
            };
            let tex_uav = s.heap_handle(b, one, true, false, (2, 1));
            emit_barrier(&mut s, b, 9);
            let x = s.m.load(b, p);
            let raw = s.raw_buffer_load_i32(b, srv, zero, 1, 4, true);
            let word = s.m.extract(b, raw, 0);
            emit_barrier(&mut s, b, 9);
            let y = s.m.load(b, q);
            let sum = s.m.bin(b, Bin::Add, x, y);
            let value = s.m.bin(b, Bin::Add, sum, word);
            s.op(
                b,
                "textureStore.i32",
                Attr::NoUnwind,
                s.t.void,
                67,
                &[tex_uav, zero, zero, undef_i, value, undef_i, undef_i, undef_i, mask],
            );
            s.m.terminate(b, Term::Ret);
            s.m.optimise(W34_BARRIERS);
            assert_eq!(
                s.m.barrier_modes(),
                vec![9, 9],
                "fixed={fixed}: barrier preceding textureStore MUST NEVER be dropped"
            );
        }
    }

    #[test]
    fn w34_barriers_never_deletes_barrier_before_uav_stores() {
        for kind in ["textureStore", "bufferStore", "rawBufferStore", "atomicBinOp"] {
            let mut s = Shader::new(false);
            s.lds_dwords = 4;
            let b = s.entry;
            let lds = s.lds();
            let zero = s.m.i32(0);
            let one = s.m.i32(1);
            let undef_i = s.m.undef(s.t.i32);
            let mask = s.m.i8(1);
            let p0 = s.m.element(b, lds, zero);
            s.m.store(b, p0, one);
            emit_barrier(&mut s, b, 9);
            let v = s.m.load(b, p0);
            emit_barrier(&mut s, b, 9);
            match kind {
                "textureStore" => {
                    let h = s.heap_handle(b, one, true, false, (2, 1));
                    s.op(
                        b,
                        "textureStore.i32",
                        Attr::NoUnwind,
                        s.t.void,
                        67,
                        &[h, zero, zero, undef_i, v, undef_i, undef_i, undef_i, mask],
                    );
                }
                "bufferStore" => {
                    let h = s.heap_handle(b, one, true, false, (10, 0x405));
                    s.op(
                        b,
                        "bufferStore.i32",
                        Attr::NoUnwind,
                        s.t.void,
                        69,
                        &[h, zero, undef_i, v, undef_i, undef_i, undef_i, mask],
                    );
                }
                "rawBufferStore" => {
                    let h = s.root_uav_handle(0);
                    store_word(&mut s, b, h, v);
                }
                "atomicBinOp" => {
                    let h = s.root_uav_handle(0);
                    let _ = s.op(
                        b,
                        "atomicBinOp.i32",
                        Attr::NoUnwind,
                        s.t.i32,
                        78,
                        &[h, zero, zero, undef_i, undef_i, v],
                    );
                }
                _ => unreachable!(),
            }
            s.m.terminate(b, Term::Ret);
            s.m.optimise(W34_BARRIERS);
            assert_eq!(
                s.m.barrier_modes(),
                vec![9, 9],
                "W34_BARRIERS must never delete barrier before {kind}"
            );
        }
    }

    #[test]
    fn w34_barriers_never_deletes_dead_tail_in_uav_writing_shader() {
        for kind in ["rawBufferStore", "bufferStore", "textureStore", "atomicBinOp"] {
            for same_block in [true, false] {
                let mut s = Shader::new(false);
                s.lds_dwords = 4;
                let entry = s.entry;
                let zero = s.m.i32(0);
                let one = s.m.i32(1);
                let undef_i = s.m.undef(s.t.i32);
                let mask = s.m.i8(1);
                match kind {
                    "rawBufferStore" => {
                        let h = s.root_uav_handle(0);
                        store_word(&mut s, entry, h, one);
                    }
                    "bufferStore" => {
                        let h = s.heap_handle(entry, one, true, false, (10, 0x405));
                        s.op(
                            entry,
                            "bufferStore.i32",
                            Attr::NoUnwind,
                            s.t.void,
                            69,
                            &[h, zero, undef_i, one, undef_i, undef_i, undef_i, mask],
                        );
                    }
                    "textureStore" => {
                        let h = s.heap_handle(entry, one, true, false, (2, 1));
                        s.op(
                            entry,
                            "textureStore.i32",
                            Attr::NoUnwind,
                            s.t.void,
                            67,
                            &[h, zero, zero, undef_i, one, undef_i, undef_i, undef_i, mask],
                        );
                    }
                    "atomicBinOp" => {
                        let h = s.root_uav_handle(0);
                        let _ = s.op(
                            entry,
                            "atomicBinOp.i32",
                            Attr::NoUnwind,
                            s.t.i32,
                            78,
                            &[h, zero, zero, undef_i, undef_i, one],
                        );
                    }
                    _ => unreachable!(),
                }
                let tail = if same_block {
                    entry
                } else {
                    let b2 = s.m.new_block();
                    s.m.terminate(entry, Term::Br(b2));
                    b2
                };
                emit_barrier(&mut s, tail, 9);
                s.m.terminate(tail, Term::Ret);
                s.m.optimise(W34_BARRIERS);
                assert_eq!(
                    s.m.barrier_modes(),
                    vec![9],
                    "W34_BARRIERS must NEVER delete trailing dead_tail barrier in a shader containing {kind} (same_block={same_block})"
                );
            }
        }
    }
}

#[cfg(test)]
mod finite_tests {
    //! The f32 value-range analyses and the bit-exact `legacy_mul` / `fcmp oeq x, 0`
    //! folds they allow, keeping only cases exact for every input across every denormal mode.
    use super::*;

    struct F {
        m: Module,
        b: usize,
        f32t: Ty,
        i32t: Ty,
        unknowns: u32,
    }

    fn fkit() -> F {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let (f32t, i32t) = (m.float(), m.int(32));
        F {
            m,
            b,
            f32t,
            i32t,
            unknowns: 0,
        }
    }

    impl F {
        fn op(&mut self, b: usize, name: &str, attr: Attr, ret: Ty, code: u32, args: &[V]) -> V {
            let mut params = vec![self.i32t];
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            let f = self
                .m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false);
            let mut call = vec![self.m.i32(code)];
            call.extend_from_slice(args);
            self.m.call(b, f, call)
        }

        fn unk_i32(&mut self) -> V {
            let n = self.unknowns;
            self.unknowns += 1;
            let comp = self.m.i32(n % 3);
            let (name, code) = if n < 3 {
                ("threadId.i32", 93)
            } else {
                ("groupId.i32", 94)
            };
            let (b, i32t) = (self.b, self.i32t);
            self.op(b, name, Attr::ReadNone, i32t, code, &[comp])
        }

        fn unk_f32(&mut self) -> V {
            let x = self.unk_i32();
            self.m.cast(self.b, Cast::Bitcast, x, self.f32t)
        }

        fn k(&mut self, x: f32) -> V {
            self.m.f32(x.to_bits())
        }

        fn unary(&mut self, code: u32, x: V) -> V {
            let (b, f32t) = (self.b, self.f32t);
            self.op(b, "unary.f32", Attr::ReadNone, f32t, code, &[x])
        }

        fn binary(&mut self, code: u32, x: V, y: V) -> V {
            let (b, f32t) = (self.b, self.f32t);
            self.op(b, "binary.f32", Attr::ReadNone, f32t, code, &[x, y])
        }

        fn clamp(&mut self, x: V, lo: f32, hi: f32) -> V {
            let (lo, hi) = (self.k(lo), self.k(hi));
            let l = self.binary(35, x, lo);
            self.binary(36, l, hi)
        }

        fn sample_cmp(&mut self, lane: u32) -> V {
            let (f32t, i32t) = (self.f32t, self.i32t);
            let ret = self
                .m
                .named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
            let x = self.unk_f32();
            let b = self.b;
            let r = self.op(b, "sampleCmpLevelZero.f32", Attr::ReadOnly, ret, 65, &[x]);
            self.m.extract(b, r, lane)
        }

        fn legacy_mul_in(&mut self, b: usize, x: V, y: V) -> V {
            let m = self.m.bin(b, Bin::Mul, x, y);
            let zero = self.k(0.0);
            let xz = self.m.cmp(b, pred::OEQ, x, zero);
            let yz = self.m.cmp(b, pred::OEQ, y, zero);
            let z = self.m.bin(b, Bin::Or, xz, yz);
            self.m.select(b, z, zero, m)
        }

        fn legacy_mul(&mut self, x: V, y: V) -> V {
            self.legacy_mul_in(self.b, x, y)
        }

        fn keep_in(&mut self, b: usize, v: V) {
            let v = if self.m.type_of(v) == self.f32t {
                self.m.cast(b, Cast::Bitcast, v, self.i32t)
            } else if self.m.type_of(v) != self.i32t {
                self.m.cast(b, Cast::ZExt, v, self.i32t)
            } else {
                v
            };
            let z = self.m.i32(0);
            let void = self.m.void();
            self.op(b, "bufferStore.i32", Attr::NoUnwind, void, 69, &[z, v]);
        }

        fn keep(&mut self, v: V) {
            self.keep_in(self.b, v);
        }

        fn finish(&mut self) {
            self.m.terminate(self.b, Term::Ret);
            self.m.optimise(ALL);
            self.m.write();
        }

        fn shape(&self, b: usize) -> (usize, usize, usize) {
            let (mut sel, mut oeq, mut mul) = (0, 0, 0);
            for &i in &self.m.blocks[b].body {
                let inst = &self.m.insts[i as usize];
                let float = self.m.types[inst.ty.0 as usize] == TypeDef::Float;
                match inst.op {
                    Op::Select(_, t, _)
                        if float && self.m.float_k(t).is_some_and(|k| k.to_bits() == 0) =>
                    {
                        sel += 1
                    }
                    Op::Cmp(pred::OEQ, ..) => oeq += 1,
                    Op::Bin(Bin::Mul, ..) if float => mul += 1,
                    _ => {}
                }
            }
            (sel, oeq, mul)
        }

        fn tested(&self, b: usize) -> Option<V> {
            let mut it =
                self.m.blocks[b]
                    .body
                    .iter()
                    .filter_map(|&i| match self.m.insts[i as usize].op {
                        Op::Cmp(pred::OEQ, x, _) => Some(x),
                        _ => None,
                    });
            let x = it.next()?;
            it.next().is_none().then_some(x)
        }
    }

    #[test]
    fn finite_analyses_bound_values() {
        let mut k = fkit();
        let (b, f32t) = (k.b, k.f32t);
        let (f0, fm0, f1, f1_5, fn2) = (k.k(0.0), k.k(-0.0), k.k(1.0), k.k(1.5), k.k(-2.0));
        let f_sub = k.m.f32(1);
        let (f_huge, feps, f10) = (k.k(1.0e20), k.k(1e-6), k.k(10.0));
        let (f_inf, f_nan) = (k.k(f32::INFINITY), k.k(f32::NAN));
        let f_unk = k.unk_f32();
        let x = k.unk_i32();
        let y = k.unk_i32();
        let zero_i = k.m.i32(0);
        let cond = k.m.cmp(b, pred::NE, x, zero_i);

        let nz_sel_ok = k.m.select(b, cond, f1_5, fn2);
        let nz_sel_bad = k.m.select(b, cond, f1_5, f0);
        let nz_neg = k.m.bin(b, Bin::Sub, f0, f1_5);
        let nz_fabs = k.unary(6, fn2);
        let nz_fabs_zero = k.unary(6, f0);
        assert!(k.m.is_provably_nonzero_finite_f32(f1_5));
        assert!(!k.m.is_provably_nonzero_finite_f32(f0));
        assert!(!k.m.is_provably_nonzero_finite_f32(f_sub), "a denormal flushes to zero");
        assert!(!k.m.is_provably_nonzero_finite_f32(f_inf));
        assert!(!k.m.is_provably_nonzero_finite_f32(f_nan));
        assert!(k.m.is_provably_nonzero_finite_f32(nz_sel_ok));
        assert!(!k.m.is_provably_nonzero_finite_f32(nz_sel_bad));
        assert!(k.m.is_provably_nonzero_finite_f32(nz_neg));
        assert!(k.m.is_provably_nonzero_finite_f32(nz_fabs));
        assert!(!k.m.is_provably_nonzero_finite_f32(nz_fabs_zero));

        let f_ui = k.m.cast(b, Cast::UiToFp, x, f32t);
        let f_si = k.m.cast(b, Cast::SiToFp, x, f32t);
        let f_sat = k.unary(7, f_unk);
        let f_sin_ok = k.unary(13, f_sat);
        let f_sin_bad = k.unary(13, f_unk);
        let f_add = k.m.bin(b, Bin::Add, f_sat, f1_5);
        let f_mul_ok = k.m.bin(b, Bin::Mul, f_sat, fn2);
        let f_mul_ovf = k.m.bin(b, Bin::Mul, f_huge, f_huge);
        let f_mad_ok = k.op(b, "tertiary.f32", Attr::ReadNone, f32t, 46, &[f_sat, fn2, f1_5]);
        let f_clamp = k.clamp(f_unk, 0.0, 1.0);
        let f_clamp_pos = k.clamp(f_unk, 1e-6, 1.0);
        let f_fmax_eps = k.binary(35, f_unk, feps);
        let f_fmax_zero = k.binary(35, f_unk, f0);
        let f_rsqrt_ok = k.unary(25, f_fmax_eps);
        let f_rsqrt_bad = k.unary(25, f_fmax_zero);
        let f_div_ok = k.m.bin(b, Bin::SDiv, f_sat, f_clamp_pos);
        let f_div_unbounded = k.m.bin(b, Bin::SDiv, f_sat, f_fmax_eps);
        let f_sqrt_ok = k.unary(24, f_clamp_pos);
        let f_sqrt_bad = k.unary(24, f_unk);
        let f_fmin10 = k.binary(36, f_unk, f10);
        let f_exp_ok = k.unary(21, f_fmin10);
        let f_exp_bad = k.unary(21, f_unk);
        let f_log_ok = k.unary(23, f_clamp_pos);
        let f_dot3 = k.op(
            b,
            "dot3.f32",
            Attr::ReadNone,
            f32t,
            55,
            &[f_sat, f_sat, f_sat, f1, f1, f1],
        );
        let f_scmp = k.sample_cmp(1);
        let k255 = k.m.i32(255);
        let u8_v = k.m.bin(b, Bin::And, x, k255);
        let f_ui_tight = k.m.cast(b, Cast::UiToFp, u8_v, f32t);
        let f_one_plus_sat = k.m.bin(b, Bin::Add, f1, f_sat);

        let (b_l, b_r, b_j, b_loop) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(b, Term::CondBr(cond, b_l, b_r));
        k.m.terminate(b_l, Term::Br(b_j));
        k.m.terminate(b_r, Term::Br(b_j));
        let phi_acyc = k.m.phi(b_j, f32t);
        k.m.set_phi(phi_acyc, vec![(f_sat, b_l), (f1_5, b_r)]);
        k.m.terminate(b_j, Term::Br(b_loop));
        let phi_cyc = k.m.phi(b_loop, f32t);
        let cyc_next = k.m.bin(b_loop, Bin::Add, phi_cyc, f1);
        k.m.set_phi(phi_cyc, vec![(f0, b_j), (cyc_next, b_loop)]);
        k.m.terminate(b_loop, Term::Ret);

        let fin = |k: &F, v: V| k.m.is_provably_finite_f32(v);
        assert!(fin(&k, f_ui) && fin(&k, f_si));
        assert!(fin(&k, f_sat));
        assert!(fin(&k, f_sin_ok));
        assert!(!fin(&k, f_sin_bad));
        assert!(fin(&k, f_add));
        assert!(fin(&k, f_mul_ok));
        assert!(!fin(&k, f_mul_ovf), "1e20 * 1e20 exceeds the finite bound");
        assert!(fin(&k, f_mad_ok));
        assert!(fin(&k, f_clamp));
        assert!(fin(&k, phi_acyc), "an acyclic phi of finite values is finite");
        assert!(!fin(&k, phi_cyc), "a loop phi is not trusted");
        assert!(fin(&k, f_rsqrt_ok));
        assert!(!fin(&k, f_rsqrt_bad), "rsqrt(+0) is +Inf");
        assert!(fin(&k, f_div_ok));
        assert!(
            !fin(&k, f_div_unbounded),
            "D3D bounds a division's error only for divisors up to 2^126"
        );
        assert!(fin(&k, f_sqrt_ok));
        assert!(!fin(&k, f_sqrt_bad));
        assert!(fin(&k, f_exp_ok));
        assert!(!fin(&k, f_exp_bad));
        assert!(fin(&k, f_log_ok));
        assert!(fin(&k, f_dot3));
        assert!(!fin(&k, f_scmp), "sampleCmp's lanes are not trusted");
        assert!(!fin(&k, f_inf) && !fin(&k, f_nan) && !fin(&k, f_unk));
        assert_eq!(k.m.max_abs_f32(f_ui_tight), Some(255.0));
        assert_eq!(k.m.max_abs_f32(f_sat), Some(1.0));
        assert_eq!(k.m.max_abs_f32(f_unk), None);
        let f_max = k.k(f32::MAX);
        let f_round_max = k.unary(26, f_max);
        assert!(fin(&k, f_round_max));
        assert_eq!(k.m.max_abs_f32(f_round_max), Some(f32::MAX));
        use crate::emit::bitcode::f32_bound;
        assert_eq!(f32_bound(1e39), f32::MAX);
        assert_eq!(f32_bound(f64::from(f32::MAX) * (1.0 + 1e-9)), f32::MAX);
        assert_eq!(f32_bound(255.0), 255.0);
        assert_eq!(f32_bound(0.1), 0.1f32, "0.1f32 is just above 0.1");
        assert_eq!(f32_bound(1.0 + 1e-12), 1.0f32.next_up(), "rounded up, not to nearest");
        assert!(k.m.is_provably_nonzero_finite_f32(f_clamp_pos));
        assert!(k.m.is_provably_nonzero_finite_f32(f_one_plus_sat));
        assert!(!k.m.is_provably_nonzero_finite_f32(f_fmax_eps), "unbounded fmax(x, eps) can be +Inf");

        let f_fabs_unk = k.unary(6, f_unk);
        let nn = |k: &F, v: V| k.m.is_provably_nonneg_f32(v);
        assert!(nn(&k, f_ui) && nn(&k, f_ui_tight) && nn(&k, f0) && nn(&k, f1_5));
        assert!(nn(&k, nz_fabs));
        assert!(!nn(&k, fm0), "-0 has the sign bit");
        assert!(!nn(&k, fn2) && !nn(&k, f_si) && !nn(&k, f_nan));
        assert!(!nn(&k, f_sub), "a denormal is +0 to one instruction and not to another");
        assert!(!nn(&k, f_fabs_unk), "fabs of any bits can be a denormal");
        assert!(!nn(&k, f_sat), "saturate(-0) may be -0");

        let _ = y;
    }

    #[test]
    fn finite_lower_bounds_ignore_denormals() {
        let mut k = fkit();
        let x = k.unk_f32();
        let c = k.clamp(x, f32::from_bits(0x0000_1000), 1.0);
        let big = k.k(1e20);
        let scaled = k.m.bin(k.b, Bin::Mul, c, big);
        assert!(k.m.is_provably_finite_f32(scaled));
        assert!(!k.m.is_provably_nonzero_finite_f32(scaled));
        let zero = k.k(0.0);
        let t = k.m.cmp(k.b, pred::OEQ, scaled, zero);
        k.keep(t);
        k.finish();
        assert_eq!(k.shape(k.b).1, 1, "fcmp oeq on a value that can flush to zero stays");
    }

    #[test]
    fn finite_fcmp_oeq_zero_folds_for_nonzero_normal_values() {
        let mut k = fkit();
        let x = k.unk_f32();
        let c = k.clamp(x, 1e-6, 1.0);
        let zero = k.k(0.0);
        let mzero = k.k(-0.0);
        let t1 = k.m.cmp(k.b, pred::OEQ, c, zero);
        let t2 = k.m.cmp(k.b, pred::OEQ, mzero, c);
        k.keep(t1);
        k.keep(t2);
        k.finish();
        assert_eq!(k.shape(k.b).1, 0, "clamp(x, 1e-6, 1) is never ±0");
    }

    #[test]
    fn finite_fcmp_oeq_zero_stays_for_untrusted_values() {
        let mut k = fkit();
        let s = k.sample_cmp(1);
        let one = k.k(1.0);
        let v = k.m.bin(k.b, Bin::Add, one, s);
        let zero = k.k(0.0);
        let t = k.m.cmp(k.b, pred::OEQ, v, zero);
        k.keep(t);
        k.finish();
        assert_eq!(k.shape(k.b).1, 1);

        let mut k = fkit();
        let entry = k.b;
        let (lp, exit) = (k.m.new_block(), k.m.new_block());
        k.m.terminate(entry, Term::Br(lp));
        let f32t = k.f32t;
        let phi = k.m.phi(lp, f32t);
        let half = k.k(0.5);
        let next = k.m.bin(lp, Bin::Mul, phi, half);
        let one = k.k(1.0);
        k.m.set_phi(phi, vec![(one, entry), (next, lp)]);
        let tiny = k.k(1e-3);
        let more = k.m.cmp(lp, pred::OGT, next, tiny);
        k.m.terminate(lp, Term::CondBr(more, lp, exit));
        let zero = k.k(0.0);
        let t = k.m.cmp(exit, pred::OEQ, phi, zero);
        k.keep_in(exit, t);
        k.m.terminate(exit, Term::Ret);
        k.m.optimise(ALL);
        k.m.write();
        assert_eq!(k.shape(exit).1, 1, "a loop phi is not trusted");
    }

    #[test]
    fn finite_legacy_mul_folds_exact_cases() {
        let mut k = fkit();
        let x = k.unk_f32();
        let y = k.unk_f32();
        let nz = k.clamp(x, 1e-6, 1.0);
        let m = k.m.bin(k.b, Bin::Mul, nz, y);
        let zero = k.k(0.0);
        let z = k.m.cmp(k.b, pred::OEQ, nz, zero);
        let r = k.m.select(k.b, z, zero, m);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (0, 0, 1), "half form, non-zero factor");

        let mut k = fkit();
        let (x, y) = (k.unk_f32(), k.unk_f32());
        let a = k.clamp(x, 1e-6, 1.0);
        let pos = k.clamp(y, 0.5, 4.0);
        let zero = k.k(0.0);
        let bb = k.m.bin(k.b, Bin::Sub, zero, pos);
        let r = k.legacy_mul(a, bb);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (0, 0, 1), "full form, both non-zero");

        let mut k = fkit();
        let (x, y) = (k.unk_f32(), k.unk_f32());
        let a = k.clamp(x, 1e-6, 1.0);
        let r = k.legacy_mul(a, y);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (1, 1, 1), "full form, one non-zero factor");
        assert_eq!(k.tested(k.b), Some(y));

        let mut k = fkit();
        let x = k.unk_f32();
        let a = k.clamp(x, 1e-6, 1.0);
        let nan = k.k(f32::NAN);
        let r = k.legacy_mul(nan, a);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (0, 0, 1), "NaN × non-zero");

        let mut k = fkit();
        let (x, y) = (k.unk_i32(), k.unk_i32());
        let mask = k.m.i32(255);
        let xm = k.m.bin(k.b, Bin::And, x, mask);
        let a = k.m.cast(k.b, Cast::UiToFp, xm, k.f32t);
        let bb = k.m.cast(k.b, Cast::UiToFp, y, k.f32t);
        let r = k.legacy_mul(a, bb);
        k.keep(r);
        k.finish();
        assert_eq!(k.shape(k.b), (0, 0, 1), "non-negative finite factors");
    }

    #[test]
    fn finite_legacy_mul_keeps_guard_when_not_exact() {
        let cases: [(&str, fn(&mut F) -> (V, V)); 6] = [
            ("+0 x negative", |k| {
                let (x, y) = (k.unk_i32(), k.unk_i32());
                let a = k.m.cast(k.b, Cast::UiToFp, x, k.f32t);
                let b = k.m.cast(k.b, Cast::SiToFp, y, k.f32t);
                (a, b)
            }),
            ("finite x finite", |k| {
                let (x, y) = (k.unk_f32(), k.unk_f32());
                (k.clamp(x, -1.0, 1.0), k.clamp(y, -1.0, 1.0))
            }),
            ("fabs x unsigned", |k| {
                let (x, y) = (k.unk_f32(), k.unk_i32());
                let a = k.unary(6, x);
                let b = k.m.cast(k.b, Cast::UiToFp, y, k.f32t);
                (a, b)
            }),
            ("inf x unsigned", |k| {
                let y = k.unk_i32();
                let b = k.m.cast(k.b, Cast::UiToFp, y, k.f32t);
                (k.k(f32::INFINITY), b)
            }),
            ("1 + sampleCmp", |k| {
                let s = k.sample_cmp(2);
                let one = k.k(1.0);
                let a = k.m.bin(k.b, Bin::Add, one, s);
                let y = k.unk_f32();
                (a, y)
            }),
            ("denormal x unsigned", |k| {
                let (x, y) = (k.unk_i32(), k.unk_i32());
                let zero = k.m.i32(0);
                let pick = k.m.cmp(k.b, pred::NE, x, zero);
                let (d, one) = (k.m.f32(0x0000_0010), k.k(1.0));
                let a = k.m.select(k.b, pick, d, one);
                let b = k.m.cast(k.b, Cast::UiToFp, y, k.f32t);
                (a, b)
            }),
        ];
        for (name, make) in cases {
            let mut k = fkit();
            let (a, b) = make(&mut k);
            let r = k.legacy_mul(a, b);
            k.keep(r);
            k.finish();
            let (sel, oeq, mul) = k.shape(k.b);
            assert_eq!((sel, mul), (1, 1), "{name}: the guard must stay");
            let consts = [a, b].iter().filter(|v| matches!(v, V::Const(_))).count();
            assert!(
                [a, b]
                    .iter()
                    .all(|&v| k.m.float_k(v).is_none_or(|c| !c.is_subnormal())),
                "{name}: a denormal constant would lean on the constant-compare fold"
            );
            assert_eq!(oeq, 2 - consts, "{name}: both tests must stay");
        }
    }

    #[test]
    fn finite_folds_are_bit_exact_over_special_values() {
        #[derive(Clone, Copy, Debug)]
        struct Mode {
            cmp_ftz: bool,
            mul_ftz: bool,
        }
        fn flush(x: f32) -> f32 {
            if x.is_subnormal() {
                0.0f32.copysign(x)
            } else {
                x
            }
        }
        fn is_zero(m: Mode, x: f32) -> bool {
            (if m.cmp_ftz { flush(x) } else { x }) == 0.0
        }
        fn fmul(m: Mode, a: f32, b: f32) -> f32 {
            if m.mul_ftz {
                flush(flush(a) * flush(b))
            } else {
                a * b
            }
        }
        fn legacy(m: Mode, a: f32, b: f32) -> f32 {
            if is_zero(m, a) || is_zero(m, b) {
                0.0
            } else {
                fmul(m, a, b)
            }
        }
        fn half(m: Mode, z: f32, a: f32, b: f32) -> f32 {
            if is_zero(m, z) { 0.0 } else { fmul(m, a, b) }
        }
        let same = |x: f32, y: f32| x.to_bits() == y.to_bits();

        let values: Vec<f32> = [
            0x0000_0000u32,
            0x8000_0000,
            0x0000_0001,
            0x8000_0001,
            0x007f_ffff,
            0x807f_ffff,
            0x0080_0000,
            0x8080_0000,
            0x3f80_0000,
            0xbf80_0000,
            0x3fc0_0000,
            0xc000_0000,
            0x358637bd,
            0x437f_0000,
            0x60ad_78ec,
            0xe0ad_78ec,
            0x7f7f_ffff,
            0xff7f_ffff,
            0x7f80_0000,
            0xff80_0000,
            0x7fc0_0000,
            0x7fc0_1234,
            0xffc0_0001,
            0x7f80_0001,
        ]
        .iter()
        .map(|&b| f32::from_bits(b))
        .collect();
        let modes = [(false, false), (true, true), (true, false), (false, true)]
            .map(|(cmp_ftz, mul_ftz)| Mode { cmp_ftz, mul_ftz });

        let mut m = Module::default();
        let nzf = |x: f32| x.is_normal();
        let nonneg = |x: f32| !x.is_nan() && x.is_sign_positive() && !x.is_subnormal();
        for &x in &values {
            let v = m.f32(x.to_bits());
            assert_eq!(m.is_provably_nonzero_finite_f32(v), nzf(x), "{x:e}");
            assert_eq!(m.is_provably_finite_f32(v), x.is_finite(), "{x:e}");
            assert_eq!(m.is_provably_nonneg_f32(v), nonneg(x), "{x:e}");
        }
        let nnf = |x: f32| nonneg(x) && x.is_finite();

        let (mut checked, mut sign_of_zero, mut host_fast, mut loose_nonneg) =
            (0, false, false, false);
        for &mode in &modes {
            for &a in &values {
                if nzf(a) {
                    assert!(!is_zero(mode, a), "{mode:?} {a:e}");
                }
                for &b in &values {
                    let (l, p) = (legacy(mode, a, b), fmul(mode, a, b));
                    if (nzf(a) && nzf(b)) || (nnf(a) && nnf(b)) {
                        assert!(same(l, p), "{mode:?} {a:e} × {b:e}: {l:e} vs {p:e}");
                        assert!(same(half(mode, a, a, b), p), "{mode:?} half {a:e} × {b:e}");
                        checked += 1;
                    }
                    if nzf(a) {
                        assert!(same(l, half(mode, b, a, b)), "{mode:?} {a:e} × {b:e}");
                        assert!(same(half(mode, a, a, b), p), "{mode:?} half {a:e} × {b:e}");
                        checked += 1;
                    }
                    if !same(l, p) {
                        sign_of_zero |=
                            a == 0.0 && a.is_sign_positive() && b < 0.0 && !mode.cmp_ftz;
                        host_fast |= a.is_finite() && b.is_finite();
                        let loose = |x: f32| !x.is_nan() && x.is_sign_positive() && x.is_finite();
                        loose_nonneg |= loose(a) && loose(b);
                    }
                }
            }
        }
        assert!(checked > 100);
        assert!(sign_of_zero, "+0 × negative is -0, legacy_mul gives +0");
        assert!(host_fast, "finite × finite is not exact");
        assert!(
            loose_nonneg,
            "a denormal factor is not exact when only the compare flushes"
        );
    }
}

#[cfg(test)]
mod retype_tests {
    //! [`Module::retype_float_phis`] edge-case tests: cyclic integer phis, swapped header
    //! phis, duplicate predecessor entries, integer consumers, and all float/sNaN bit patterns.
    use super::*;

    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            reads,
            writes,
        }
    }

    fn incoming(m: &Module, phi: V) -> Vec<(V, usize)> {
        let V::Inst(id) = phi else { unreachable!() };
        let Op::Phi(inc) = &m.insts[id as usize].op else {
            panic!("not a phi")
        };
        inc.clone()
    }

    fn joins_typed(m: &Module) {
        for blk in &m.blocks {
            for &p in &blk.phis {
                let ty = m.insts[p as usize].ty;
                for (v, _) in incoming(m, V::Inst(p)) {
                    assert_eq!(m.type_of(v), ty, "phi {p} incoming {v:?}");
                }
            }
        }
    }

    fn diamond(k: &mut Kit, second: impl FnOnce(&mut Kit, usize) -> V) -> (V, V, usize) {
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let k0 = k.m.i32(0);
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let fa = k.m.cast(k.b, Cast::SiToFp, r, f32t);
        let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
        let c = k.m.cmp(k.b, pred::NE, r, k0);
        let (b1, b2, j) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, b1, b2));
        k.m.terminate(b1, Term::Br(j));
        let other = second(k, b2);
        k.m.terminate(b2, Term::Br(j));
        let p = k.m.phi(j, i32t);
        k.m.set_phi(p, vec![(ba, b1), (other, b2)]);
        let pf = k.m.cast(j, Cast::Bitcast, p, f32t);
        (p, pf, j)
    }

    fn float_bits_of_read(k: &mut Kit, b: usize) -> V {
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let k1 = k.m.i32(1);
        let r = k.m.call(b, k.reads, vec![k1, k1]);
        let f = k.m.cast(b, Cast::UiToFp, r, f32t);
        k.m.cast(b, Cast::Bitcast, f, i32t)
    }

    fn bitcasts(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Cast(Cast::Bitcast, _)))
            .count()
    }

    #[test]
    fn retype_float_phis_prunes_candidates_feeding_unretyped_cyclic_i32_phi() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_f = k.m.cast(k.b, Cast::Bitcast, init_bits, f32t);
        let init_i = k.m.cast(k.b, Cast::Bitcast, init_f, i32t);

        let loop1 = k.m.new_block();
        let loop2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(loop1));

        let idx = k.m.phi(loop1, i32t);
        let p = k.m.phi(loop1, i32t);
        let s = k.m.phi(loop1, i32t);
        let p_f = k.m.cast(loop1, Cast::Bitcast, p, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let p_next_f = k.m.bin(loop1, Bin::Add, p_f, one_f);
        let p_next_i = k.m.cast(loop1, Cast::Bitcast, p_next_f, i32t);
        let next_idx = k.m.bin(loop1, Bin::Add, idx, k1);
        let more1 = k.m.cmp(loop1, pred::IULT, next_idx, k1);
        k.m.terminate(loop1, Term::CondBr(more1, loop1, loop2));
        k.m.set_phi(idx, vec![(k0, k.b), (next_idx, loop1)]);
        k.m.set_phi(p, vec![(init_i, k.b), (p_next_i, loop1)]);
        k.m.set_phi(s, vec![(init_i, k.b), (p, loop1)]);

        let q = k.m.phi(loop2, i32t);
        let more2 = k.m.cmp(loop2, pred::IULT, init_bits, k1);
        k.m.set_phi(q, vec![(p, loop1), (q, loop2)]);
        k.m.terminate(loop2, Term::CondBr(more2, loop2, exit));

        let p_out = k.m.cast(exit, Cast::Bitcast, p, f32t);
        let s_out = k.m.cast(exit, Cast::Bitcast, s, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, p_out, s_out);
        let sum_i = k.m.cast(exit, Cast::FpToSi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(!k.m.retype_float_phis());
        for phi_v in [p, s, q] {
            let V::Inst(id) = phi_v else { unreachable!() };
            assert_eq!(k.m.insts[id as usize].ty, i32t, "PHI {id} must stay i32");
        }
        joins_typed(&k.m);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_swapped_header_phis() {
        let mut results: Vec<[bool; 2]> = Vec::new();
        for p_first in [true, false] {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let ra = k.m.call(k.b, k.reads, vec![k0, k0]);
            let rb = k.m.call(k.b, k.reads, vec![k0, k1]);
            let fa = k.m.cast(k.b, Cast::SiToFp, ra, f32t);
            let fb = k.m.cast(k.b, Cast::SiToFp, rb, f32t);
            let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
            let bb = k.m.cast(k.b, Cast::Bitcast, fb, i32t);
            let l = k.m.new_block();
            let exit = k.m.new_block();
            k.m.terminate(k.b, Term::Br(l));

            let (p, q) = if p_first {
                (k.m.phi(l, i32t), k.m.phi(l, i32t))
            } else {
                let q = k.m.phi(l, i32t);
                let p = k.m.phi(l, i32t);
                (p, q)
            };
            k.m.set_phi(p, vec![(ba, k.b), (q, l)]);
            k.m.set_phi(q, vec![(bb, k.b), (p, l)]);
            let pf = k.m.cast(l, Cast::Bitcast, p, f32t);
            let qf = k.m.cast(l, Cast::Bitcast, q, f32t);
            let cnt = k.m.call(l, k.reads, vec![k1, k0]);
            let cont = k.m.cmp(l, pred::NE, cnt, k0);
            k.m.terminate(l, Term::CondBr(cont, l, exit));
            let sum = k.m.bin(exit, Bin::Add, pf, qf);
            let sum_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
            k.m.call(exit, k.writes, vec![k0, sum_i]);
            k.m.terminate(exit, Term::Ret);

            assert!(k.m.retype_float_phis());
            for phi in [p, q] {
                assert_eq!(k.m.type_of(phi), f32t);
            }
            joins_typed(&k.m);
            k.m.write();
            results.push([k.m.type_of(p) == f32t, k.m.type_of(q) == f32t]);
        }
        assert_eq!(results[0], [true, true]);
        assert_eq!(results[0], results[1]);
    }

    #[test]
    fn retype_float_phis_duplicate_pred_entries_stay_identical() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k_const, k_undef) = (k.m.i32(0), k.m.i32(0x3f80_0000), k.m.undef(i32t));
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::NE, r, k0);
        let h = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, h, h));

        let p_const = k.m.phi(h, i32t);
        let p_undef = k.m.phi(h, i32t);
        k.m.set_phi(p_const, vec![(k_const, k.b), (k_const, k.b)]);
        k.m.set_phi(p_undef, vec![(k_undef, k.b), (k_undef, k.b)]);
        let f1 = k.m.cast(h, Cast::Bitcast, p_const, f32t);
        let f2 = k.m.cast(h, Cast::Bitcast, p_undef, f32t);
        let sum = k.m.bin(h, Bin::Add, f1, f2);
        let sum_i = k.m.cast(h, Cast::Bitcast, sum, i32t);
        k.m.call(h, k.writes, vec![k0, sum_i]);
        k.m.terminate(h, Term::Ret);

        assert!(k.m.retype_float_phis());
        for phi in [p_const, p_undef] {
            assert_eq!(k.m.type_of(phi), f32t);
            let inc = incoming(&k.m, phi);
            assert_eq!(inc.len(), 2);
            assert_eq!(inc[0], inc[1], "duplicate pred entries must stay identical V");
        }
        joins_typed(&k.m);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_leaves_a_phi_with_an_integer_use() {
        for use_kind in 0..4 {
            let mut k = kit();
            let i32t = k.m.int(32);
            let (p, pf, j) = diamond(&mut k, float_bits_of_read);
            let (k0, k_abs) = (k.m.i32(0), k.m.i32(0x7fff_ffff));
            let int_read = match use_kind {
                0 => k.m.bin(j, Bin::And, p, k_abs),
                1 => k.m.bin(j, Bin::Shl, p, k0),
                2 => {
                    let c = k.m.cmp(j, pred::EQ, p, k0);
                    k.m.select(j, c, k0, k_abs)
                }
                _ => p,
            };
            let fi = k.m.cast(j, Cast::FpToSi, pf, i32t);
            k.m.call(j, k.writes, vec![int_read, fi]);
            k.m.terminate(j, Term::Ret);
            let before = bitcasts(&k.m);
            let inc_before = incoming(&k.m, p);

            assert!(!k.m.retype_float_phis(), "use {use_kind}");
            assert_eq!(k.m.type_of(p), i32t, "use {use_kind}");
            assert_eq!(incoming(&k.m, p), inc_before, "use {use_kind}");
            assert_eq!(bitcasts(&k.m), before, "use {use_kind}");
            joins_typed(&k.m);
            k.m.write();
        }
    }

    #[test]
    fn retype_float_phis_leaves_a_phi_with_a_non_bitcast_integer_incoming() {
        for kind in 0..2 {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (p, pf, j) = diamond(&mut k, |k, b2| {
                let k1 = k.m.i32(1);
                let r = k.m.call(b2, k.reads, vec![k1, k1]);
                if kind == 0 {
                    r
                } else {
                    let f = k.m.cast(b2, Cast::UiToFp, r, f32t);
                    k.m.cast(b2, Cast::FpToSi, f, i32t)
                }
            });
            let k0 = k.m.i32(0);
            let fi = k.m.cast(j, Cast::FpToSi, pf, i32t);
            k.m.call(j, k.writes, vec![k0, fi]);
            k.m.terminate(j, Term::Ret);
            let inc_before = incoming(&k.m, p);

            assert!(!k.m.retype_float_phis(), "kind {kind}");
            assert_eq!(k.m.type_of(p), i32t, "kind {kind}");
            assert_eq!(incoming(&k.m, p), inc_before, "kind {kind}");
            joins_typed(&k.m);
            k.m.write();
        }
    }

    #[test]
    fn retype_float_phis_treats_a_cycle_of_joins_as_one() {
        for case in 0..3 {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let ra = k.m.call(k.b, k.reads, vec![k0, k0]);
            let rb = k.m.call(k.b, k.reads, vec![k0, k1]);
            let fa = k.m.cast(k.b, Cast::SiToFp, ra, f32t);
            let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
            let q_entry = if case == 2 {
                rb
            } else {
                let fb = k.m.cast(k.b, Cast::SiToFp, rb, f32t);
                k.m.cast(k.b, Cast::Bitcast, fb, i32t)
            };
            let l = k.m.new_block();
            let exit = k.m.new_block();
            k.m.terminate(k.b, Term::Br(l));
            let p = k.m.phi(l, i32t);
            let q = k.m.phi(l, i32t);
            k.m.set_phi(p, vec![(ba, k.b), (q, l)]);
            k.m.set_phi(q, vec![(q_entry, k.b), (p, l)]);
            let pf = k.m.cast(l, Cast::Bitcast, p, f32t);
            let cnt = k.m.call(l, k.reads, vec![k1, k0]);
            let cont = k.m.cmp(l, pred::NE, cnt, k0);
            k.m.terminate(l, Term::CondBr(cont, l, exit));
            let q_read = if case == 1 {
                k.m.bin(exit, Bin::LShr, q, k1)
            } else {
                let qf = k.m.cast(exit, Cast::Bitcast, q, f32t);
                k.m.cast(exit, Cast::FpToSi, qf, i32t)
            };
            let pi = k.m.cast(exit, Cast::FpToSi, pf, i32t);
            k.m.call(exit, k.writes, vec![pi, q_read]);
            k.m.terminate(exit, Term::Ret);

            let changed = k.m.retype_float_phis();
            let want = if case == 0 { f32t } else { i32t };
            assert_eq!(changed, case == 0, "case {case}");
            assert_eq!(k.m.type_of(p), want, "case {case}");
            assert_eq!(k.m.type_of(q), want, "case {case}");
            joins_typed(&k.m);
            k.m.write();
        }
    }

    #[test]
    fn retype_float_phis_leaves_a_join_feeding_a_join_with_an_integer_use() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (p, pf, j) = diamond(&mut k, float_bits_of_read);
        let k0 = k.m.i32(0);
        let r = k.m.call(j, k.reads, vec![k0, k0]);
        let c = k.m.cmp(j, pred::NE, r, k0);
        let (j2, j3) = (k.m.new_block(), k.m.new_block());
        k.m.terminate(j, Term::CondBr(c, j2, j3));
        k.m.terminate(j2, Term::Br(j3));
        let q = k.m.phi(j3, i32t);
        let kq = k.m.i32(0x3f80_0000);
        k.m.set_phi(q, vec![(p, j), (kq, j2)]);
        let fi = k.m.cast(j3, Cast::FpToSi, pf, i32t);
        let qx = k.m.bin(j3, Bin::Xor, q, r);
        k.m.call(j3, k.writes, vec![qx, fi]);
        k.m.terminate(j3, Term::Ret);

        assert!(!k.m.retype_float_phis());
        assert_eq!(k.m.type_of(p), i32t);
        assert_eq!(k.m.type_of(q), i32t);
        joins_typed(&k.m);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_keeps_the_bits_of_every_constant() {
        let kept = [
            0x0000_0000u32,
            0x8000_0000,
            0x0000_0001,
            0x8000_0001,
            0x007f_ffff,
            0x807f_ffff,
            0x0080_0000,
            0x8080_0000,
            0x3f80_0000,
            0xbf80_0000,
            0x7f7f_ffff,
            0xff7f_ffff,
            0x7f80_0000,
            0xff80_0000,
            0x7fc0_0000,
            0x7fc0_0001,
            0x7fc0_1234,
            0x7fff_ffff,
            0xffc0_0000,
            0xffc0_0001,
            0xffff_ffff,
        ];
        let signalling = [0x7f80_0001u32, 0x7fbf_ffff, 0xff80_0001, 0xffbf_ffff];
        for bits in kept.into_iter().chain(signalling) {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let kc = k.m.i32(bits);
            let (p, pf, j) = diamond(&mut k, |_, _| kc);
            let k0 = k.m.i32(0);
            let back = k.m.cast(j, Cast::Bitcast, pf, i32t);
            k.m.call(j, k.writes, vec![k0, back]);
            k.m.terminate(j, Term::Ret);

            let quiet = kept.contains(&bits);
            assert_eq!(k.m.retype_float_phis(), quiet, "{bits:#010x}");
            joins_typed(&k.m);
            let consts: Vec<(Ty, Const)> = incoming(&k.m, p)
                .iter()
                .filter_map(|&(v, _)| match v {
                    V::Const(c) => Some(k.m.consts[c as usize].clone()),
                    _ => None,
                })
                .collect();
            if quiet {
                assert_eq!(k.m.type_of(p), f32t, "{bits:#010x}");
                assert_eq!(consts, vec![(f32t, Const::Float(bits))], "{bits:#010x}");
            } else {
                assert_eq!(k.m.type_of(p), i32t, "{bits:#010x}");
                assert_eq!(
                    consts,
                    vec![(i32t, Const::Int(i64::from(bits as i32)))],
                    "{bits:#010x}"
                );
            }
            k.m.write();
        }
    }

    #[test]
    fn optimise_all_preserves_snan_i32_in_phis_and_selects() {
        let signalling = [0x7f80_0001u32, 0x7fbf_ffff, 0xff80_0001, 0xffbf_ffff];
        let quiet_and_finite = [0x7fc0_1234u32, 0x7f80_0000, 0x8000_0000, 0x3f80_0000];
        for bits in signalling.into_iter().chain(quiet_and_finite) {
            let is_snan = signalling.contains(&bits);

            // 1. Phi carrying float-bitcast + constant, run through full Module::optimise(ALL).
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let kc = k.m.i32(bits);
            let (p, pf, j) = diamond(&mut k, |_, _| kc);
            let k0 = k.m.i32(0);
            let k1 = k.m.i32(1);
            // Force a float consumer (fadd with a read float) so the float bitcast isn't folded away.
            let rx = k.m.call(j, k.reads, vec![k1, k0]);
            let fx = k.m.cast(j, Cast::Bitcast, rx, f32t);
            let sum = k.m.bin(j, Bin::Add, pf, fx);
            let out = k.m.cast(j, Cast::Bitcast, sum, i32t);
            k.m.call(j, k.writes, vec![k0, out]);
            k.m.terminate(j, Term::Ret);
            k.m.optimise(ALL);
            let phi_ty = k.m.type_of(p);
            if is_snan {
                assert_eq!(phi_ty, i32t, "optimise(ALL) MUST keep sNaN Phi as i32 for {bits:#010x}");
            } else {
                assert_eq!(phi_ty, f32t, "optimise(ALL) should retype non-sNaN Phi to f32 for {bits:#010x}");
            }
            joins_typed(&k.m);
            k.m.write();

            // 2. Select carrying float-bitcast + constant, run through full Module::optimise(ALL).
            let mut ks = kit();
            let kb = ks.b;
            let (i32t, f32t) = (ks.m.int(32), ks.m.float());
            let (z, one) = (ks.m.i32(0), ks.m.i32(1));
            let cond_v = ks.m.call(kb, ks.reads, vec![z, z]);
            let cond = ks.m.cmp(kb, pred::NE, cond_v, z);
            let f_in = float_bits_of_read(&mut ks, kb);
            let kc = ks.m.i32(bits);
            let sel = ks.m.select(kb, cond, f_in, kc);
            let sel_f = ks.m.cast(kb, Cast::Bitcast, sel, f32t);
            let rx = ks.m.call(kb, ks.reads, vec![one, z]);
            let fx = ks.m.cast(kb, Cast::Bitcast, rx, f32t);
            let sum = ks.m.bin(kb, Bin::Add, sel_f, fx);
            let out = ks.m.cast(kb, Cast::Bitcast, sum, i32t);
            ks.m.call(kb, ks.writes, vec![z, out]);
            ks.m.terminate(kb, Term::Ret);
            ks.m.optimise(ALL);
            let live_select_tys: Vec<Ty> = ks.m.blocks[kb]
                .body
                .iter()
                .filter(|&&id| matches!(ks.m.insts[id as usize].op, Op::Select(..)))
                .map(|&id| ks.m.insts[id as usize].ty)
                .collect();
            assert_eq!(live_select_tys.len(), 1, "expected 1 live Select for {bits:#010x}");
            if is_snan {
                assert_eq!(
                    live_select_tys[0], i32t,
                    "optimise(ALL) MUST keep sNaN Select as i32 for {bits:#010x}"
                );
            } else {
                assert_eq!(
                    live_select_tys[0], f32t,
                    "optimise(ALL) should retype non-sNaN Select to f32 for {bits:#010x}"
                );
            }
            joins_typed(&ks.m);
            ks.m.write();

            // 3. Loop-carried Phi + Select cycle exercising retype_float_joins directly under ALL.
            let mut kl = kit();
            let entry = kl.b;
            let (i32t, f32t) = (kl.m.int(32), kl.m.float());
            let (z, one) = (kl.m.i32(0), kl.m.i32(1));
            let f_init = float_bits_of_read(&mut kl, entry);
            let header = kl.m.new_block();
            let latch = kl.m.new_block();
            let exit = kl.m.new_block();
            kl.m.terminate(entry, Term::Br(header));
            let lp = kl.m.phi(header, i32t);
            let cv = kl.m.call(header, kl.reads, vec![one, z]);
            let cond = kl.m.cmp(header, pred::NE, cv, z);
            kl.m.terminate(header, Term::CondBr(cond, latch, exit));
            let cv2 = kl.m.call(latch, kl.reads, vec![z, one]);
            let cond2 = kl.m.cmp(latch, pred::NE, cv2, z);
            let kc = kl.m.i32(bits);
            let lsel = kl.m.select(latch, cond2, lp, kc);
            kl.m.terminate(latch, Term::Br(header));
            kl.m.set_phi(lp, vec![(f_init, entry), (lsel, latch)]);
            let lp_f = kl.m.cast(exit, Cast::Bitcast, lp, f32t);
            let rx = kl.m.call(exit, kl.reads, vec![one, one]);
            let fx = kl.m.cast(exit, Cast::Bitcast, rx, f32t);
            let sum = kl.m.bin(exit, Bin::Add, lp_f, fx);
            let out = kl.m.cast(exit, Cast::Bitcast, sum, i32t);
            kl.m.call(exit, kl.writes, vec![z, out]);
            kl.m.terminate(exit, Term::Ret);
            kl.m.optimise(ALL);
            if is_snan {
                assert_eq!(
                    kl.m.type_of(lp),
                    i32t,
                    "optimise(ALL) MUST keep sNaN Phi+Select cycle as i32 for {bits:#010x}"
                );
                assert_eq!(
                    kl.m.type_of(lsel),
                    i32t,
                    "optimise(ALL) MUST keep sNaN loop Select as i32 for {bits:#010x}"
                );
            } else {
                assert_eq!(
                    kl.m.type_of(lp),
                    f32t,
                    "optimise(ALL) should retype non-sNaN Phi+Select cycle to f32 for {bits:#010x}"
                );
                assert_eq!(
                    kl.m.type_of(lsel),
                    f32t,
                    "optimise(ALL) should retype non-sNaN loop Select to f32 for {bits:#010x}"
                );
            }
            joins_typed(&kl.m);
            kl.m.write();
        }
    }
}

#[cfg(test)]
mod beta8_compiler_tests {
    use super::*;
    use crate::emit::shader::Shader;

    #[cfg(windows)]
    fn validate_dxil(dxil: &mut [u8], label: &str) {
        let path = crate::emit::validator::Validator::default_path();
        let mut v = crate::emit::validator::Validator::load(path.as_deref())
            .expect("dxil.dll must be available on Windows SDK host");
        v.validate(dxil)
            .unwrap_or_else(|e| panic!("dxil.dll validation failed for {label}: {e}"));
    }

    #[cfg(not(windows))]
    fn validate_dxil(_dxil: &mut [u8], _label: &str) {}

    fn count_calls(m: &Module, block: usize, name: &str) -> usize {
        m.blocks[block]
            .body
            .iter()
            .filter(|&&id| {
                matches!(
                    m.insts[id as usize].op,
                    Op::Call(f, _) if m.funcs[f as usize].name == name
                )
            })
            .count()
    }

    fn call_insts(m: &Module, block: usize, name: &str) -> Vec<u32> {
        m.blocks[block]
            .body
            .iter()
            .copied()
            .filter(|&id| {
                matches!(
                    m.insts[id as usize].op,
                    Op::Call(f, _) if m.funcs[f as usize].name == name
                )
            })
            .collect()
    }

    /// Deliverable 1: Separating `WritesLds` (`addrspace(3)`) and `WritesTex`
    /// (`textureStore`) from `WritesMem` / `Barrier` keeps global buffer SRV CSE,
    /// `DOM_LOADS`, and `v2`/`v4` coalescing alive across LDS & texture stores,
    /// while LDS loads invalidate on `WritesLds`, texture loads invalidate on
    /// `WritesTex`, and `dx.op.barrier` invalidates ALL domains.
    #[test]
    fn split_effects_isolates_lds_tex_and_buf_domains_and_barriers_invalidate_all() {
        // 1. Buffer SRV CSE + coalescing across LDS store/atomic & textureStore,
        //    vs disabled under LARP_OPT_SPLIT_EFFECTS=0, vs invalidated by barrier.
        for (split_on, barrier) in [(true, false), (false, false), (true, true)] {
            let prev = crate::emit::TEST_OPT_SPLIT_EFFECTS.replace(Some(split_on));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            s.lds_dwords = 16;
            let b = s.entry;
            let lds = s.lds();
            let srv = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let k0 = s.m.i32(0);
            let k1 = s.m.i32(1);
            let k4 = s.m.i32(4);
            let k8 = s.m.i32(8);
            let k9 = s.m.i32(9);
            let undef = s.m.undef(s.t.i32);
            let mask1 = s.m.i8(1);
            let mask15 = s.m.i8(15);

            // Heap 2D RWTexture2D<float4> (kind=2 | UAV=0x1000, comp=f32x4).
            let tex_uav = s.heap_handle(b, k0, false, false, (2 | 0x1000, 0x0409));

            // Read 0 at +0, LDS store, Read 1 at +0 (CSE candidate), textureStore, Read 2 at +4 (coalesce candidate).
            let r0 = s.raw_buffer_load_i32(b, srv, k0, 1, 4, true);
            let v0 = s.m.extract(b, r0, 0);
            let lds_p0 = s.m.element(b, lds, k0);
            s.m.store(b, lds_p0, v0);
            let lds_load_before = s.m.load(b, lds_p0);
            s.m.store(b, lds_p0, k1);
            let lds_load_after = s.m.load(b, lds_p0);

            if barrier {
                let voidt = s.t.void;
                s.op(b, "barrier", Attr::NoDuplicate, voidt, 80, &[k9]);
            }

            let r1 = s.raw_buffer_load_i32(b, srv, k0, 1, 4, true);
            let v1 = s.m.extract(b, r1, 0);
            let vf = s.m.cast(b, Cast::Bitcast, v1, s.t.f32);
            let voidt = s.t.void;
            s.op(
                b,
                "textureStore.f32",
                Attr::NoUnwind,
                voidt,
                67,
                &[tex_uav, k0, k0, undef, vf, vf, vf, vf, mask15],
            );

            let r2 = s.raw_buffer_load_i32(b, srv, k4, 1, 4, true);
            let v2 = s.m.extract(b, r2, 0);

            let sum0 = s.m.bin(b, Bin::Add, v0, v1);
            let sum1 = s.m.bin(b, Bin::Add, sum0, v2);
            let sum2 = s.m.bin(b, Bin::Add, sum1, lds_load_before);
            let sum3 = s.m.bin(b, Bin::Add, sum2, lds_load_after);
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, k8, undef, sum3, undef, undef, undef, mask1, k4],
            );
            s.m.terminate(b, Term::Ret);

            s.m.optimise(DEAD | FOLD | REUSE | LOADS | WIDE);

            // LDS loads separated by an LDS store MUST NEVER CSE (always 2 Op::Load).
            let lds_loads = s.m.blocks[b]
                .body
                .iter()
                .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Load(..)))
                .count();
            assert_eq!(lds_loads, 2, "LDS load MUST invalidate across LDS store");

            let raw_loads = count_calls(&s.m, b, "dx.op.rawBufferLoad.i32");
            let expected_loads = match (split_on, barrier) {
                (true, false) => 1, // r0 & r1 CSE, then coalesce with r2 across LDS + textureStore
                (true, true) => 2,  // barrier splits r0 from r1; r1 & r2 still coalesce across textureStore
                (false, _) => 3,    // split_effects OFF: LDS + textureStore block both CSE and coalescing
            };
            assert_eq!(
                raw_loads, expected_loads,
                "split_effects={split_on}, barrier={barrier}: expected {expected_loads} rawBufferLoads, got {raw_loads}"
            );

            let mut dxil = s.finish();
            crate::emit::TEST_OPT_SPLIT_EFFECTS.set(prev);
            validate_dxil(&mut dxil, "split_effects_compute");
        }

        // 2. Texture reads MUST invalidate across textureStore (WritesTex),
        //    while staying alive across LDS writes (WritesLds).
        {
            let prev = crate::emit::TEST_OPT_SPLIT_EFFECTS.replace(Some(true));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            s.lds_dwords = 8;
            let b = s.entry;
            let lds = s.lds();
            let uav = s.root_uav_handle(0);
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let undef = s.m.undef(s.t.i32);
            let mask1 = s.m.i8(1);
            let mask15 = s.m.i8(15);
            let tex_srv = s.heap_handle(b, k0, false, false, (2, 0x0409));
            let tex_uav = s.heap_handle(b, k4, false, false, (2 | 0x1000, 0x0409));

            let t0 = s.op(
                b,
                "textureLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                66,
                &[tex_srv, k0, k0, k0, undef, undef, undef, undef],
            );
            let x0 = s.m.extract(b, t0, 0);
            let lds_p = s.m.element(b, lds, k0);
            s.m.store(b, lds_p, k4);
            let t1 = s.op(
                b,
                "textureLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                66,
                &[tex_srv, k0, k0, k0, undef, undef, undef, undef],
            );
            let x1 = s.m.extract(b, t1, 0);
            let voidt = s.t.void;
            s.op(
                b,
                "textureStore.f32",
                Attr::NoUnwind,
                voidt,
                67,
                &[tex_uav, k0, k0, undef, x1, x1, x1, x1, mask15],
            );
            let t2 = s.op(
                b,
                "textureLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                66,
                &[tex_srv, k0, k0, k0, undef, undef, undef, undef],
            );
            let x2 = s.m.extract(b, t2, 0);
            let sum = s.m.bin(b, Bin::Add, x0, x1);
            let sum = s.m.bin(b, Bin::Add, sum, x2);
            let bits = s.m.cast(b, Cast::Bitcast, sum, s.t.i32);
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, k0, undef, bits, undef, undef, undef, mask1, k4],
            );
            s.m.terminate(b, Term::Ret);

            s.m.optimise(DEAD | FOLD | REUSE | LOADS);
            assert_eq!(
                count_calls(&s.m, b, "dx.op.textureLoad.f32"),
                2,
                "t0 & t1 must CSE across LDS store, while t2 after textureStore must remain separate"
            );
            let mut dxil = s.finish();
            crate::emit::TEST_OPT_SPLIT_EFFECTS.set(prev);
            validate_dxil(&mut dxil, "split_effects_tex_invalidation");
        }
    }

    /// Deliverable 2: Standalone `rawBufferLoad` / `rawBufferStore` alignment
    /// promotion (`align=4 -> 8/16`, capped at natural vector width, skipping
    /// StructuredBuffers and honoring `LARP_PROMOTE_RAW_ALIGN=0`), validated
    /// by `dxil.dll`.
    #[test]
    fn standalone_raw_buffer_alignment_promotion_upgrades_4_to_8_and_16_and_validates_with_dxil() {
        for enable in [true, false] {
            let prev = crate::emit::TEST_PROMOTE_RAW_ALIGN.replace(Some(enable));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let srv = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let k0 = s.m.i32(0);
            let k2 = s.m.i32(2);
            let k4 = s.m.i32(4);
            let k8 = s.m.i32(8);
            let undef = s.m.undef(s.t.i32);
            let m1 = s.m.i8(1);
            let m3 = s.m.i8(3);
            let m7 = s.m.i8(7);
            let m15 = s.m.i8(15);

            let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
            let off16 = s.m.bin(b, Bin::Shl, tid, k4); // align 16
            let off8 = s.m.bin(b, Bin::Add, off16, k8); // align 8
            let off4 = s.m.bin(b, Bin::Shl, tid, k2); // align 4

            // 1. Standalone mask=15 at align-16 (clamped by Shader::op 2 GiB clamp) -> align=16
            let ld_v4_16 = s.raw_buffer_load_i32(b, srv, off16, 15, 4, false);
            let a0 = s.m.extract(b, ld_v4_16, 0);
            let a1 = s.m.extract(b, ld_v4_16, 1);
            let a2 = s.m.extract(b, ld_v4_16, 2);
            let a3 = s.m.extract(b, ld_v4_16, 3);

            // 2. Standalone mask=3 at align-16 -> capped at natural width align=8
            let ld_v2_16 = s.raw_buffer_load_i32(b, srv, off16, 3, 4, true);
            let b0 = s.m.extract(b, ld_v2_16, 0);
            let b1 = s.m.extract(b, ld_v2_16, 1);

            // 3. Standalone mask=7 (12-byte float3) at const 0 -> strictly capped at align=4
            let ld_v3_0 = s.raw_buffer_load_i32(b, srv, k0, 7, 4, true);
            let c0 = s.m.extract(b, ld_v3_0, 0);
            let c1 = s.m.extract(b, ld_v3_0, 1);
            let c2 = s.m.extract(b, ld_v3_0, 2);

            // 4. Standalone mask=1 at const 16 (distinct from off16 so it stays standalone) -> natural cap 4 (stays 4)
            let k16 = s.m.i32(16);
            let ld_v1_16 = s.raw_buffer_load_i32(b, srv, k16, 1, 4, true);
            let d0 = s.m.extract(b, ld_v1_16, 0);

            // 5. Standalone mask=15 at align-4 -> stays 4
            let ld_v4_4 = s.raw_buffer_load_i32(b, srv, off4, 15, 4, true);
            let e0 = s.m.extract(b, ld_v4_4, 0);
            let e1 = s.m.extract(b, ld_v4_4, 1);
            let e2 = s.m.extract(b, ld_v4_4, 2);
            let e3 = s.m.extract(b, ld_v4_4, 3);

            // 6. StructuredBuffer (elem_off != undef, kind=12, stride=16): MUST stay align=4!
            let struct_srv = s.heap_handle(b, k0, false, false, (12, 16));
            let ld_struct = s.op(
                b,
                "rawBufferLoad.i32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[struct_srv, off16, k0, m15, k4],
            );
            let st0 = s.m.extract(b, ld_struct, 0);
            let st1 = s.m.extract(b, ld_struct, 1);
            let st2 = s.m.extract(b, ld_struct, 2);
            let st3 = s.m.extract(b, ld_struct, 3);

            let s0 = s.m.bin(b, Bin::Add, a0, b0);
            let s1 = s.m.bin(b, Bin::Add, a1, b1);
            let s2 = s.m.bin(b, Bin::Add, a2, c2);
            let s3 = s.m.bin(b, Bin::Add, a3, d0);
            let t0 = s.m.bin(b, Bin::Add, s0, c0);
            let t1 = s.m.bin(b, Bin::Add, s1, c1);
            let t2 = s.m.bin(b, Bin::Add, s2, e0);
            let t3 = s.m.bin(b, Bin::Add, s3, e1);
            let u0 = s.m.bin(b, Bin::Add, t2, e2);
            let u1 = s.m.bin(b, Bin::Add, t3, e3);
            let t0 = s.m.bin(b, Bin::Add, t0, st0);
            let t1 = s.m.bin(b, Bin::Add, t1, st1);
            let u0 = s.m.bin(b, Bin::Add, u0, st2);
            let u1 = s.m.bin(b, Bin::Add, u1, st3);

            let voidt = s.t.void;
            // Standalone stores: v4@16 -> 16, v2@8 -> 8, v3@16 -> 4 (strictly capped), v1@16 -> 4, v4@4 -> 4
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, off16, undef, t0, t1, u0, u1, m15, k4],
            );
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, off8, undef, t0, t1, undef, undef, m3, k4],
            );
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, off16, undef, t0, t1, u0, undef, m7, k4],
            );
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, off16, undef, t0, undef, undef, undef, m1, k4],
            );
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, off4, undef, t0, t1, u0, u1, m15, k4],
            );
            s.m.terminate(b, Term::Ret);

            s.m.optimise(DEAD | FOLD | LOADS | WIDE);

            let align_of = |m: &Module, id: u32, idx: usize| -> u64 {
                let Op::Call(_, args) = &m.insts[id as usize].op else {
                    panic!("expected call");
                };
                m.int_k(args[idx]).unwrap().1
            };

            let load_aligns: Vec<(u64, u64)> = call_insts(&s.m, b, "dx.op.rawBufferLoad.i32")
                .into_iter()
                .map(|id| (align_of(&s.m, id, 4), align_of(&s.m, id, 5)))
                .collect();
            let store_aligns: Vec<(u64, u64)> = call_insts(&s.m, b, "dx.op.rawBufferStore.i32")
                .into_iter()
                .map(|id| (align_of(&s.m, id, 8), align_of(&s.m, id, 9)))
                .collect();

            if enable {
                // Loads: v4@16->16, v2@16->8, v3@0->4 (mask=7 strictly capped), v1@16->4, v4@4->4, structured@off16->4
                assert_eq!(
                    load_aligns,
                    vec![(15, 16), (3, 8), (7, 4), (1, 4), (15, 4), (15, 4)]
                );
                // Stores: v4@16->16, v2@8->8, v3@16->4 (mask=7 strictly capped), v1@16->4, v4@4->4
                assert_eq!(
                    store_aligns,
                    vec![(15, 16), (3, 8), (7, 4), (1, 4), (15, 4)]
                );
            } else {
                assert!(
                    store_aligns.iter().all(|&(_, a)| a == 4),
                    "LARP_PROMOTE_RAW_ALIGN=0 must keep store aligns at 4: {store_aligns:?}"
                );
            }

            let mut dxil = s.finish();
            crate::emit::TEST_PROMOTE_RAW_ALIGN.set(prev);
            validate_dxil(&mut dxil, "standalone_raw_buffer_alignment_promotion");
        }
    }

    /// Deliverable 3: Write-free loop LICM hoists header-resident read-only SRV
    /// `rawBufferLoad`s (even across `WritesLds` / `WritesTex`), blocks loops with
    /// `WritesMem` / `Barrier` / non-header speculative loads / UAV handles, and
    /// respects `MAX_LOOP_LIVE_INS` and `LARP_LICM_SRV_LOADS=0`.
    #[test]
    fn licm_hoists_header_srv_raw_loads_only_when_strictly_safe_and_validates_with_dxil() {
        #[derive(Clone, Copy)]
        enum Case {
            SafeWithLds,
            DisabledByEnv,
            HasBufWrite,
            HasBarrier,
            InBranchNotHeader,
            UavHandle,
        }

        for case in [
            Case::SafeWithLds,
            Case::DisabledByEnv,
            Case::HasBufWrite,
            Case::HasBarrier,
            Case::InBranchNotHeader,
            Case::UavHandle,
        ] {
            let prev = crate::emit::TEST_LICM_SRV_LOADS
                .replace(Some(!matches!(case, Case::DisabledByEnv)));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            s.lds_dwords = 8;
            let entry = s.entry;
            let header = s.m.new_block();
            let body = s.m.new_block();
            let exit = s.m.new_block();

            let srv = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let lds = matches!(case, Case::SafeWithLds).then(|| {
                s.lds_dwords = 8;
                s.lds()
            });
            let k0 = s.m.i32(0);
            let k1 = s.m.i32(1);
            let k4 = s.m.i32(4);
            let k8 = s.m.i32(8);
            let k9 = s.m.i32(9);
            let undef = s.m.undef(s.t.i32);
            let mask1 = s.m.i8(1);
            let tid = s.op(entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
            let lim = s.m.bin(entry, Bin::Add, tid, k8);
            let off = s.m.bin(entry, Bin::Shl, tid, k4);
            s.m.terminate(entry, Term::Br(header));

            let phi_i = s.m.phi(header, s.t.i32);
            let phi_acc = s.m.phi(header, s.t.i32);
            let load_handle = if matches!(case, Case::UavHandle) {
                uav
            } else {
                srv
            };
            let hdr_load = if matches!(case, Case::InBranchNotHeader) {
                None
            } else {
                Some(s.raw_buffer_load_i32(header, load_handle, off, 1, 4, true))
            };
            let keep = s.m.cmp(header, pred::IULT, phi_i, lim);
            s.m.terminate(header, Term::CondBr(keep, body, exit));

            let load_v = match hdr_load {
                Some(r) => s.m.extract(body, r, 0),
                None => {
                    let r = s.raw_buffer_load_i32(body, load_handle, off, 1, 4, true);
                    s.m.extract(body, r, 0)
                }
            };
            let voidt = s.t.void;
            match case {
                Case::SafeWithLds => {
                    let p = s.m.element(body, lds.unwrap(), k0);
                    s.m.store(body, p, load_v);
                }
                Case::HasBufWrite => {
                    s.op(
                        body,
                        "rawBufferStore.i32",
                        Attr::NoUnwind,
                        voidt,
                        140,
                        &[uav, k4, undef, load_v, undef, undef, undef, mask1, k4],
                    );
                }
                Case::HasBarrier => {
                    s.op(body, "barrier", Attr::NoDuplicate, voidt, 80, &[k9]);
                }
                _ => {}
            }
            let next_i = s.m.bin(body, Bin::Add, phi_i, k1);
            let next_acc = s.m.bin(body, Bin::Add, phi_acc, load_v);
            s.m.terminate(body, Term::Br(header));
            s.m.set_phi(phi_i, vec![(k0, entry), (next_i, body)]);
            s.m.set_phi(phi_acc, vec![(k0, entry), (next_acc, body)]);

            s.op(
                exit,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, k0, undef, phi_acc, undef, undef, undef, mask1, k4],
            );
            s.m.terminate(exit, Term::Ret);

            s.m.hoist_loop_invariant();

            let hoisted_in_entry = count_calls(&s.m, entry, "dx.op.rawBufferLoad.i32");
            let in_loop = count_calls(&s.m, header, "dx.op.rawBufferLoad.i32")
                + count_calls(&s.m, body, "dx.op.rawBufferLoad.i32");
            if matches!(case, Case::SafeWithLds) {
                assert_eq!(
                    (hoisted_in_entry, in_loop),
                    (1, 0),
                    "header SRV load in buffer-write-free, barrier-free loop must hoist to preheader"
                );
            } else {
                assert_eq!(
                    (hoisted_in_entry, in_loop),
                    (0, 1),
                    "unsafe/disabled LICM case must NOT hoist SRV load"
                );
            }

            let mut dxil = s.finish();
            crate::emit::TEST_LICM_SRV_LOADS.set(prev);
            validate_dxil(&mut dxil, "licm_srv_loads");
        }

        // VGPR live-in cap (`MAX_LOOP_LIVE_INS = 24`) on 28 distinct header SRV loads:
        {
            let prev = crate::emit::TEST_LICM_SRV_LOADS.replace(Some(true));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let entry = s.entry;
            let header = s.m.new_block();
            let exit = s.m.new_block();
            let srv = s.root_srv_handle(0);
            let uav = s.root_uav_handle(0);
            let k0 = s.m.i32(0);
            let k1 = s.m.i32(1);
            let k4 = s.m.i32(4);
            let k8 = s.m.i32(8);
            let undef = s.m.undef(s.t.i32);
            let mask1 = s.m.i8(1);
            let tid = s.op(entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
            let lim = s.m.bin(entry, Bin::Add, tid, k8);
            s.m.terminate(entry, Term::Br(header));
            let phi_i = s.m.phi(header, s.t.i32);
            let phi_acc = s.m.phi(header, s.t.i32);
            let mut acc = phi_acc;
            for idx in 0..28u32 {
                let off = s.m.i32(idx * 16);
                let ld = s.raw_buffer_load_i32(header, srv, off, 1, 4, true);
                let v = s.m.extract(header, ld, 0);
                acc = s.m.bin(header, Bin::Add, acc, v);
            }
            let next_i = s.m.bin(header, Bin::Add, phi_i, k1);
            let keep = s.m.cmp(header, pred::IULT, next_i, lim);
            s.m.terminate(header, Term::CondBr(keep, header, exit));
            s.m.set_phi(phi_i, vec![(k0, entry), (next_i, header)]);
            s.m.set_phi(phi_acc, vec![(k0, entry), (acc, header)]);
            let voidt = s.t.void;
            s.op(
                exit,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, k0, undef, acc, undef, undef, undef, mask1, k4],
            );
            s.m.terminate(exit, Term::Ret);
            s.m.hoist_loop_invariant();
            let hoisted = count_calls(&s.m, entry, "dx.op.rawBufferLoad.i32");
            let stayed = count_calls(&s.m, header, "dx.op.rawBufferLoad.i32");
            assert!(
                hoisted > 0 && hoisted <= MAX_LOOP_LIVE_INS && stayed > 0,
                "SRV LICM must cap hoisted loads to <= {MAX_LOOP_LIVE_INS} (hoisted={hoisted}, stayed={stayed})"
            );
            let mut dxil = s.finish();
            crate::emit::TEST_LICM_SRV_LOADS.set(prev);
            validate_dxil(&mut dxil, "licm_srv_loads_vgpr_cap");
        }
    }

    /// Deliverable 4: Contiguous `rawBufferStore.i32` vectorization (`v2`/`v3`/`v4`)
    /// with promoted alignment, `undef` unused lanes, hazard preservation (reads,
    /// barriers, `globallycoherent`, gaps, wrapping offsets), `LARP_COALESCE_STORES=0`,
    /// and real `dxil.dll` validation.
    #[test]
    fn coalesce_raw_stores_vectorizes_contiguous_plain_uav_and_validates_with_dxil() {
        // 1. Positive: v4 (align 16), v2 (align 8), v3 (align 16) with intervening pure ALU.
        for enable in [true, false] {
            let prev = crate::emit::TEST_COALESCE_STORES.replace(Some(enable));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let uav = s.root_uav_handle(0);
            let k0 = s.m.i32(0);
            let k3 = s.m.i32(3);
            let k4 = s.m.i32(4);
            let k8 = s.m.i32(8);
            let k12 = s.m.i32(12);
            let k64 = s.m.i32(64);
            let k128 = s.m.i32(128);
            let undef = s.m.undef(s.t.i32);
            let m1 = s.m.i8(1);
            let voidt = s.t.void;

            let tid_raw = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
            let k_mask = s.m.i32(0xFFFF);
            let tid = s.m.bin(b, Bin::And, tid_raw, k_mask);
            // Group A: 4 consecutive scalar stores at ((tid & 0xFFFF) << 4) + 0/4/8/12
            // (provably < 2 GiB so FOLD eliminates UMin(0x7fff_ffc0) cleanly).
            let base16 = s.m.bin(b, Bin::Shl, tid, k4);
            let a0 = s.m.bin(b, Bin::Add, base16, k0);
            let a4 = s.m.bin(b, Bin::Add, base16, k4);
            let a8 = s.m.bin(b, Bin::Add, base16, k8);
            let a12 = s.m.bin(b, Bin::Add, base16, k12);
            let v0 = s.m.bin(b, Bin::Add, tid, k4);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, a0, undef, v0, undef, undef, undef, m1, k4]);
            let v1 = s.m.bin(b, Bin::Add, v0, k4);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, a4, undef, v1, undef, undef, undef, m1, k4]);
            let v2 = s.m.bin(b, Bin::Add, v1, k4);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, a8, undef, v2, undef, undef, undef, m1, k4]);
            let v3 = s.m.bin(b, Bin::Add, v2, k4);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, a12, undef, v3, undef, undef, undef, m1, k4]);

            // Group B: 2 consecutive scalar stores at (tid << 3) + 0/4 -> mask=3, align=8.
            let base8 = s.m.bin(b, Bin::Shl, tid, k3);
            let b0 = s.m.bin(b, Bin::Add, base8, k64);
            let b4 = s.m.bin(b, Bin::Add, b0, k4);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, b0, undef, v0, undef, undef, undef, m1, k4]);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, b4, undef, v1, undef, undef, undef, m1, k4]);

            // Group C: 3 consecutive scalar stores at const 128/132/136 -> mask=7, strictly align=4.
            let c132 = s.m.i32(132);
            let c136 = s.m.i32(136);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, k128, undef, v0, undef, undef, undef, m1, k4]);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, c132, undef, v1, undef, undef, undef, m1, k4]);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, c136, undef, v2, undef, undef, undef, m1, k4]);

            s.m.terminate(b, Term::Ret);
            s.m.optimise(DEAD | FOLD | INT_RANGE | LOADS);

            let stores = call_insts(&s.m, b, "dx.op.rawBufferStore.i32");
            if enable {
                assert_eq!(stores.len(), 3, "9 scalar stores (4+2+3) must coalesce into 3 vector stores");
                let info: Vec<(u64, u64, bool, bool)> = stores
                    .iter()
                    .map(|&id| {
                        let Op::Call(_, args) = &s.m.insts[id as usize].op else {
                            unreachable!();
                        };
                        (
                            s.m.int_k(args[8]).unwrap().1,
                            s.m.int_k(args[9]).unwrap().1,
                            s.m.undef_value(args[6]),
                            s.m.undef_value(args[7]),
                        )
                    })
                    .collect();
                assert_eq!(
                    info,
                    vec![
                        (15, 16, false, false),
                        (3, 8, true, true),
                        (7, 4, false, true),
                    ]
                );
            } else {
                assert_eq!(stores.len(), 9, "LARP_COALESCE_STORES=0 must keep all 9 scalar stores");
            }

            let mut dxil = s.finish();
            crate::emit::TEST_COALESCE_STORES.set(prev);
            validate_dxil(&mut dxil, "coalesce_raw_stores_positive");
        }

        // 2. Negative hazards: intervening load, barrier, globallycoherent UAV, gap (+0/+8),
        //    wrapping offset, cross-alignment wrap boundary (`(tid << 3) + 68` vs `+ 72`),
        //    and 2 GiB clamped addresses (`umin(addr, 0x7fff_ffc0)`).
        for hazard in 0..7 {
            let prev = crate::emit::TEST_COALESCE_STORES.replace(Some(true));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let coherent = hazard == 2;
            let k0 = s.m.i32(0);
            let uav = s.heap_handle(
                b,
                k0,
                false,
                false,
                (11 | 0x1000 | if coherent { 0x4000 } else { 0 }, 0),
            );
            let k3 = s.m.i32(3);
            let k4 = s.m.i32(4);
            let k8 = s.m.i32(8);
            let k9 = s.m.i32(9);
            let undef = s.m.undef(s.t.i32);
            let m1 = s.m.i8(1);
            let voidt = s.t.void;

            let (off0, off1) = match hazard {
                3 => (k0, k8), // gap at +4 -> NEVER coalesce
                4 => {
                    // Arbitrary non-aligned dynamic address -> `base + 4` may wrap u32::MAX!
                    let r = s.raw_buffer_load_i32(b, uav, k0, 1, 4, true);
                    let dyn_base = s.m.extract(b, r, 0);
                    let dyn_next = s.m.bin(b, Bin::Add, dyn_base, k4);
                    (dyn_base, dyn_next)
                }
                5 => {
                    // `(tid << 3) + 68` and `(tid << 3) + 72` cross an 8-byte alignment boundary
                    // (0xFFFF_FFFC + 4 can wrap to 0) -> MUST NOT coalesce!
                    let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
                    let base8 = s.m.bin(b, Bin::Shl, tid, k3);
                    let k68 = s.m.i32(68);
                    let k72 = s.m.i32(72);
                    (s.m.bin(b, Bin::Add, base8, k68), s.m.bin(b, Bin::Add, base8, k72))
                }
                6 => {
                    // `umin((tid << 4) + 0, 0x7fff_ffc0)` and `umin((tid << 4) + 4, 0x7fff_ffc0)`:
                    // coalescing would advance clamped stores past `0x7fff_ffc0` by 4-12 bytes!
                    let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
                    let base16 = s.m.bin(b, Bin::Shl, tid, k4);
                    let k_limit = s.m.i32(0x7fff_ffc0);
                    let raw0 = s.m.bin(b, Bin::Add, base16, k0);
                    let raw4 = s.m.bin(b, Bin::Add, base16, k4);
                    let c0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[raw0, k_limit]);
                    let c4 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[raw4, k_limit]);
                    (c0, c4)
                }
                _ => (k0, k4),
            };
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, off0, undef, k4, undef, undef, undef, m1, k4]);
            match hazard {
                0 => {
                    let r = s.raw_buffer_load_i32(b, uav, k0, 1, 4, true);
                    let _ = s.m.extract(b, r, 0);
                }
                1 => {
                    s.op(b, "barrier", Attr::NoDuplicate, voidt, 80, &[k9]);
                }
                _ => {}
            }
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, off1, undef, k8, undef, undef, undef, m1, k4]);
            s.m.terminate(b, Term::Ret);
            if hazard == 6 {
                s.m.optimise(DEAD | FOLD | INT_RANGE | LOADS);
            } else {
                s.m.optimise(LOADS);
            }
            assert_eq!(
                count_calls(&s.m, b, "dx.op.rawBufferStore.i32"),
                2,
                "hazard {hazard} must prevent store coalescing"
            );
            crate::emit::TEST_COALESCE_STORES.set(prev);
        }

        // 3. Non-16B-aligned character vertex/skinning strides (`12`, `28`, `24`):
        //    - Stride 12 and 28 (`known_align == 4`) MUST stay 3 scalar stores (zero partial-OOB drop).
        //    - Stride 24 (`known_align == 8`) MUST cap at `v2@8 + v1@4` and NEVER emit `mask=7`.
        for stride in [12u32, 28, 24] {
            let prev = crate::emit::TEST_COALESCE_STORES.replace(Some(true));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let uav = s.root_uav_handle(0);
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let k8 = s.m.i32(8);
            let k_stride = s.m.i32(stride);
            let k_mask = s.m.i32(0xFFFF);
            let undef = s.m.undef(s.t.i32);
            let m1 = s.m.i8(1);
            let voidt = s.t.void;
            let tid_raw = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
            let tid = s.m.bin(b, Bin::And, tid_raw, k_mask);
            let base = s.m.bin(b, Bin::Mul, tid, k_stride);
            let p4 = s.m.bin(b, Bin::Add, base, k4);
            let p8 = s.m.bin(b, Bin::Add, base, k8);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, base, undef, tid, undef, undef, undef, m1, k4]);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, p4, undef, tid, undef, undef, undef, m1, k4]);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, p8, undef, tid, undef, undef, undef, m1, k4]);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(DEAD | FOLD | INT_RANGE | LOADS);
            let info: Vec<(u64, u64)> = call_insts(&s.m, b, "dx.op.rawBufferStore.i32")
                .into_iter()
                .map(|id| {
                    let Op::Call(_, args) = &s.m.insts[id as usize].op else { unreachable!() };
                    (s.m.int_k(args[8]).unwrap().1, s.m.int_k(args[9]).unwrap().1)
                })
                .collect();
            if stride == 24 {
                assert_eq!(info, vec![(3, 8), (1, 4)], "stride 24 must split to v2@8 + v1@4, never mask=7");
            } else {
                assert_eq!(info, vec![(1, 4), (1, 4), (1, 4)], "stride {stride} must stay 3 scalar stores");
            }
            crate::emit::TEST_COALESCE_STORES.set(prev);
        }
    }

    /// Deliverable 5A: Upgraded `DOM_LOADS` normalizes `align`, subsumes wider
    /// masks (respecting lane-4 status safety), and CSEs read-only `bufferLoad`,
    /// `textureLoad`, and explicit-LOD `sampleLevel` (never implicit-LOD `sample`),
    /// properly invalidated by `WritesTex` / `WritesMem` / `Barrier`.
    #[test]
    fn dom_loads_normalizes_align_subsumes_wider_masks_and_handles_buffer_tex_sample_level() {
        let prev = crate::emit::TEST_OPT_SPLIT_EFFECTS.replace(Some(true));
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let entry = s.entry;
        let child = s.m.new_block();
        let after_tex_write = s.m.new_block();

        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k4 = s.m.i32(4);
        let f0 = s.m.f32(0);
        let undef_i = s.m.undef(s.t.i32);
        let undef_f = s.m.undef(s.t.f32);
        let m1 = s.m.i8(1);
        let m15 = s.m.i8(15);

        let typed_srv = s.heap_handle(entry, k0, false, false, (10, 0x0409)); // TypedBuffer SRV
        let tex_srv = s.heap_handle(entry, k1, false, false, (2, 0x0409)); // Texture2D SRV
        let tex_uav = s.heap_handle(entry, k4, false, false, (2 | 0x1000, 0x0409)); // RWTexture2D
        let samp = s.heap_handle(entry, k0, true, false, (14, 0));

        // Dominating loads in entry:
        // - rawBufferLoad mask=15 align=16
        // - bufferLoad (68) on typed SRV
        // - textureLoad (66) on Texture2D SRV
        // - sampleLevel (62) on Texture2D SRV
        // - sample (60, implicit LOD) MUST NEVER CSE via DOM_LOADS
        let raw_dom = s.raw_buffer_load_i32(entry, srv, k0, 15, 16, true);
        let buf_dom = s.op(entry, "bufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 68, &[typed_srv, k0, undef_i]);
        let tex_dom = s.op(entry, "textureLoad.f32", Attr::ReadOnly, s.t.res_ret, 66, &[tex_srv, k0, k0, k0, undef_i, undef_i, undef_i, undef_i]);
        let sl_dom = s.op(entry, "sampleLevel.f32", Attr::ReadOnly, s.t.res_ret, 62, &[tex_srv, samp, f0, f0, undef_f, undef_f, undef_i, undef_i, undef_i, f0]);
        let smp_dom = s.op(entry, "sample.f32", Attr::ReadOnly, s.t.res_ret, 60, &[tex_srv, samp, f0, f0, undef_f, undef_f, undef_i, undef_i, undef_i, undef_f]);
        let cond_v = s.m.extract(entry, raw_dom, 0);
        let cond = s.m.cmp(entry, pred::NE, cond_v, k0);
        s.m.terminate(entry, Term::CondBr(cond, child, after_tex_write));

        // Dominated `child` block (no writes between entry and child):
        // - rawBufferLoad mask=3 align=4 (subsumed by raw_dom mask=15 align=16!)
        // - rawBufferLoad mask=1 align=4 WITH lane-4 status extract (MUST NOT be subsumed!)
        // - duplicate bufferLoad / textureLoad / sampleLevel -> ALL reused!
        // - duplicate implicit-LOD sample -> MUST NOT be reused!
        let raw_sub = s.raw_buffer_load_i32(child, srv, k0, 3, 4, true);
        let raw_status = s.raw_buffer_load_i32(child, srv, k0, 1, 4, true);
        let buf_dup = s.op(child, "bufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 68, &[typed_srv, k0, undef_i]);
        let tex_dup = s.op(child, "textureLoad.f32", Attr::ReadOnly, s.t.res_ret, 66, &[tex_srv, k0, k0, k0, undef_i, undef_i, undef_i, undef_i]);
        let sl_dup = s.op(child, "sampleLevel.f32", Attr::ReadOnly, s.t.res_ret, 62, &[tex_srv, samp, f0, f0, undef_f, undef_f, undef_i, undef_i, undef_i, f0]);
        let smp_dup = s.op(child, "sample.f32", Attr::ReadOnly, s.t.res_ret, 60, &[tex_srv, samp, f0, f0, undef_f, undef_f, undef_i, undef_i, undef_i, undef_f]);

        let e_raw_sub = s.m.extract(child, raw_sub, 1);
        let e_status = s.m.extract(child, raw_status, 4);
        let e_buf = s.m.extract(child, buf_dup, 0);
        let e_tex = s.m.extract(child, tex_dup, 0);
        let e_sl = s.m.extract(child, sl_dup, 0);
        let e_smp = s.m.extract(child, smp_dup, 0);
        let voidt = s.t.void;
        s.op(child, "textureStore.f32", Attr::NoUnwind, voidt, 67, &[tex_uav, k0, k0, undef_i, e_tex, e_sl, e_buf, e_smp, m15]);
        let sink = s.m.bin(child, Bin::Add, e_raw_sub, e_status);
        s.op(child, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, k0, undef_i, sink, undef_i, undef_i, undef_i, m1, k4]);
        s.m.terminate(child, Term::Br(after_tex_write));

        // Join `after_tex_write`: child had a textureStore + rawBufferStore, so
        // BOTH buffer and texture regions diverge at join (must NOT reuse from entry).
        let tex_after = s.op(after_tex_write, "textureLoad.f32", Attr::ReadOnly, s.t.res_ret, 66, &[tex_srv, k0, k0, k0, undef_i, undef_i, undef_i, undef_i]);
        let r_after = s.m.extract(after_tex_write, tex_after, 0);
        let r_dom_b = s.m.extract(after_tex_write, buf_dom, 0);
        let r_dom_t = s.m.extract(after_tex_write, tex_dom, 0);
        let r_dom_sl = s.m.extract(after_tex_write, sl_dom, 0);
        let r_dom_smp = s.m.extract(after_tex_write, smp_dom, 0);
        let fsum = s.m.bin(after_tex_write, Bin::Add, r_after, r_dom_b);
        let fsum = s.m.bin(after_tex_write, Bin::Add, fsum, r_dom_t);
        let fsum = s.m.bin(after_tex_write, Bin::Add, fsum, r_dom_sl);
        let fsum = s.m.bin(after_tex_write, Bin::Add, fsum, r_dom_smp);
        let ibits = s.m.cast(after_tex_write, Cast::Bitcast, fsum, s.t.i32);
        s.op(after_tex_write, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, k4, undef_i, ibits, undef_i, undef_i, undef_i, m1, k4]);
        s.m.terminate(after_tex_write, Term::Ret);

        s.m.optimise(DEAD | FOLD | REUSE | DOM_LOADS);

        // In `child`: raw_sub, buf_dup, tex_dup, sl_dup ALL eliminated by DOM_LOADS;
        // raw_status (status lane 4) and smp_dup (implicit LOD) MUST stay!
        assert_eq!(count_calls(&s.m, child, "dx.op.rawBufferLoad.i32"), 1, "only status-reading rawBufferLoad stays");
        assert_eq!(count_calls(&s.m, child, "dx.op.bufferLoad.f32"), 0, "dominated bufferLoad must CSE");
        assert_eq!(count_calls(&s.m, child, "dx.op.textureLoad.f32"), 0, "dominated textureLoad must CSE");
        assert_eq!(count_calls(&s.m, child, "dx.op.sampleLevel.f32"), 0, "dominated sampleLevel must CSE");
        assert_eq!(count_calls(&s.m, child, "dx.op.sample.f32"), 1, "implicit-LOD sample MUST NOT CSE via DOM_LOADS");
        assert_eq!(count_calls(&s.m, after_tex_write, "dx.op.textureLoad.f32"), 1, "textureLoad after textureStore branch must stay");

        // Validate a pure compute DOM_LOADS shader (rawBufferLoad + bufferLoad + textureLoad + sampleLevel) with dxil.dll.
        let mut s2 = Shader::new(false);
        s2.threads = Some([64, 1, 1]);
        let e2 = s2.entry;
        let c2 = s2.m.new_block();
        let j2 = s2.m.new_block();
        let srv2 = s2.root_srv_handle(0);
        let uav2 = s2.root_uav_handle(0);
        let z0 = s2.m.i32(0);
        let z1 = s2.m.i32(1);
        let z4 = s2.m.i32(4);
        let fz = s2.m.f32(0);
        let ui = s2.m.undef(s2.t.i32);
        let uf = s2.m.undef(s2.t.f32);
        let bm1 = s2.m.i8(1);
        let tsrv2 = s2.heap_handle(e2, z0, false, false, (10, 0x0409));
        let tex2 = s2.heap_handle(e2, z1, false, false, (2, 0x0409));
        let smp2 = s2.heap_handle(e2, z0, true, false, (14, 0));
        let rd2 = s2.raw_buffer_load_i32(e2, srv2, z0, 15, 16, true);
        let bd2 = s2.op(e2, "bufferLoad.f32", Attr::ReadOnly, s2.t.res_ret, 68, &[tsrv2, z0, ui]);
        let td2 = s2.op(e2, "textureLoad.f32", Attr::ReadOnly, s2.t.res_ret, 66, &[tex2, z0, z0, z0, ui, ui, ui, ui]);
        let sd2 = s2.op(e2, "sampleLevel.f32", Attr::ReadOnly, s2.t.res_ret, 62, &[tex2, smp2, fz, fz, uf, uf, ui, ui, ui, fz]);
        let rd2_0 = s2.m.extract(e2, rd2, 0);
        let cnd2 = s2.m.cmp(e2, pred::NE, rd2_0, z0);
        s2.m.terminate(e2, Term::CondBr(cnd2, c2, j2));
        let rd2_sub = s2.raw_buffer_load_i32(c2, srv2, z0, 3, 4, true);
        let bd2_dup = s2.op(c2, "bufferLoad.f32", Attr::ReadOnly, s2.t.res_ret, 68, &[tsrv2, z0, ui]);
        let td2_dup = s2.op(c2, "textureLoad.f32", Attr::ReadOnly, s2.t.res_ret, 66, &[tex2, z0, z0, z0, ui, ui, ui, ui]);
        let sd2_dup = s2.op(c2, "sampleLevel.f32", Attr::ReadOnly, s2.t.res_ret, 62, &[tex2, smp2, fz, fz, uf, uf, ui, ui, ui, fz]);
        let eb = s2.m.extract(c2, bd2_dup, 0);
        let et = s2.m.extract(c2, td2_dup, 0);
        let es = s2.m.extract(c2, sd2_dup, 0);
        let er = s2.m.extract(c2, rd2_sub, 1);
        let acc2 = s2.m.bin(c2, Bin::Add, eb, et);
        let acc2 = s2.m.bin(c2, Bin::Add, acc2, es);
        let acc2_i = s2.m.cast(c2, Cast::Bitcast, acc2, s2.t.i32);
        let acc2 = s2.m.bin(c2, Bin::Add, acc2_i, er);
        let vt2 = s2.t.void;
        s2.op(c2, "rawBufferStore.i32", Attr::NoUnwind, vt2, 140, &[uav2, z0, ui, acc2, ui, ui, ui, bm1, z4]);
        s2.m.terminate(c2, Term::Br(j2));
        let jb = s2.m.extract(j2, bd2, 0);
        let jt = s2.m.extract(j2, td2, 0);
        let js = s2.m.extract(j2, sd2, 0);
        let base2 = s2.m.bin(j2, Bin::Add, jb, jt);
        let base2 = s2.m.bin(j2, Bin::Add, base2, js);
        let base2_i = s2.m.cast(j2, Cast::Bitcast, base2, s2.t.i32);
        s2.op(j2, "rawBufferStore.i32", Attr::NoUnwind, vt2, 140, &[uav2, z4, ui, base2_i, ui, ui, ui, bm1, z4]);
        s2.m.terminate(j2, Term::Ret);
        let mut dxil2 = s2.finish();
        validate_dxil(&mut dxil2, "dom_loads_upgraded_compute");

        crate::emit::TEST_OPT_SPLIT_EFFECTS.set(prev);
    }

    /// `contract_non_strict_fmad` contracts non-strict `fadd` and finite-constant
    /// `fsub` into `FMad`, while keeping non-constant `fsub`, `Sqrt`/`Rsqrt`
    /// backward cones, pinned-strict instructions, and NaN constants exact.
    #[test]
    fn contract_non_strict_fmad_preserves_non_constant_fsub_and_sqrt_cones_and_validates_with_dxil() {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let k16 = s.m.i32(16);
        let undef = s.m.undef(s.t.i32);
        let m15 = s.m.i8(15);
        let r = s.raw_buffer_load_i32(b, srv, k0, 15, 16, true);
        let r0 = s.m.extract(b, r, 0);
        let r1 = s.m.extract(b, r, 1);
        let r2 = s.m.extract(b, r, 2);
        let a = s.m.cast(b, Cast::Bitcast, r0, s.t.f32);
        let bv = s.m.cast(b, Cast::Bitcast, r1, s.t.f32);
        let c = s.m.cast(b, Cast::Bitcast, r2, s.t.f32);
        let f_one = s.m.f32(1.0f32.to_bits());
        let f_half = s.m.f32(1.5f32.to_bits());
        let f_two = s.m.f32(2.0f32.to_bits());

        // 1. Safe non-strict fadd(fmul(a, b), c) -> MUST contract to FMad(a, b, c)
        let m_add = s.m.bin(b, Bin::Mul, a, bv);
        let add_ok = s.m.bin(b, Bin::Add, m_add, c);

        // 2. Safe finite-constant fsub(fmul(a, b), 1.5) & fsub(a, fmul(2.0, c)) -> MUST contract
        let m_csub1 = s.m.bin(b, Bin::Mul, a, bv);
        let csub1 = s.m.bin(b, Bin::Sub, m_csub1, f_half);
        let m_csub2 = s.m.bin(b, Bin::Mul, f_two, c);
        let csub2 = s.m.bin(b, Bin::Sub, a, m_csub2);

        // 3. Non-constant fsub(fmul(a, b), c) & fsub(a, fmul(b, c)) -> MUST NOT contract (beta.7 safety!)
        let m_ab = s.m.bin(b, Bin::Mul, a, bv);
        let sub1 = s.m.bin(b, Bin::Sub, m_ab, c);
        let m_bc = s.m.bin(b, Bin::Mul, bv, c);
        let sub2 = s.m.bin(b, Bin::Sub, a, m_bc);

        // 4. Quaternion Sqrt(24) & normalization Rsqrt(25) cones -> MUST NOT contract!
        let m_aa = s.m.bin(b, Bin::Mul, a, a);
        let sqrt_rad = s.m.bin(b, Bin::Sub, f_one, m_aa);
        let q_w = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 24, &[sqrt_rad]);
        let m_bb = s.m.bin(b, Bin::Mul, bv, bv);
        let rsqrt_rad = s.m.bin(b, Bin::Add, m_bb, c);
        let inv_n = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 25, &[rsqrt_rad]);

        // 5. Pinned strict & NaN constant -> MUST NOT contract!
        let m_ac = s.m.bin(b, Bin::Mul, a, c);
        let sub_strict = s.m.bin(b, Bin::Sub, m_ac, f_half);
        s.m.pin_strict(sub_strict);
        let nan = s.m.f32(0x7fc0_0000);
        let m_nan = s.m.bin(b, Bin::Mul, a, bv);
        let sub_nan = s.m.bin(b, Bin::Sub, m_nan, nan);

        let o0 = s.m.cast(b, Cast::Bitcast, add_ok, s.t.i32);
        let o1 = s.m.cast(b, Cast::Bitcast, csub1, s.t.i32);
        let o2 = s.m.cast(b, Cast::Bitcast, csub2, s.t.i32);
        let o3 = s.m.cast(b, Cast::Bitcast, sub1, s.t.i32);
        let o4 = s.m.cast(b, Cast::Bitcast, sub2, s.t.i32);
        let o5 = s.m.cast(b, Cast::Bitcast, q_w, s.t.i32);
        let o6 = s.m.cast(b, Cast::Bitcast, inv_n, s.t.i32);
        let mix = s.m.bin(b, Bin::Add, sub_strict, sub_nan);
        let o7 = s.m.cast(b, Cast::Bitcast, mix, s.t.i32);
        let voidt = s.t.void;
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, k0, undef, o0, o1, o2, o3, m15, k4],
        );
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, k16, undef, o4, o5, o6, o7, m15, k4],
        );
        s.m.terminate(b, Term::Ret);

        s.m.set_fast_fp(true);
        s.m.set_allow_fmad_contract(true);
        s.m.contract_non_strict_fmad();
        s.m.drop_dead();

        let is_fmad = |m: &Module, v: V| {
            matches!(m.op_of(v), Some(Op::Call(f, args)) if m.funcs[*f as usize].name == "dx.op.tertiary.f32" && m.int_k(args[0]) == Some((32, 46)))
        };
        assert!(is_fmad(&s.m, add_ok), "non-strict fadd(fmul(a, b), c) must contract to FMad");
        assert!(is_fmad(&s.m, csub1), "finite-const fsub(fmul(a, b), 1.5) must contract to FMad");
        assert!(is_fmad(&s.m, csub2), "finite-const fsub(a, fmul(2.0, c)) must contract to FMad");
        assert!(
            matches!(s.m.op_of(sub1), Some(Op::Bin(Bin::Sub, ..))),
            "non-constant fsub(fmul(a, b), c) must NOT contract"
        );
        assert!(
            matches!(s.m.op_of(sub2), Some(Op::Bin(Bin::Sub, ..))),
            "non-constant fsub(a, fmul(b, c)) must NOT contract"
        );
        assert!(
            matches!(s.m.op_of(sqrt_rad), Some(Op::Bin(Bin::Sub, ..))),
            "Sqrt(24) backward cone must NOT contract"
        );
        assert!(
            matches!(s.m.op_of(rsqrt_rad), Some(Op::Bin(Bin::Add, ..))),
            "Rsqrt(25) backward cone must NOT contract"
        );
        assert!(
            matches!(s.m.op_of(sub_strict), Some(Op::Bin(Bin::Sub, ..))),
            "pinned_strict fsub must NOT contract"
        );
        assert!(
            matches!(s.m.op_of(sub_nan), Some(Op::Bin(Bin::Sub, ..))),
            "NaN fsub must NOT contract"
        );

        let mut dxil = s.finish();
        validate_dxil(&mut dxil, "contract_non_strict_fmad_safe_fsub_and_sqrt");
    }

    /// Deliverable 5C: `wave_uniform_set` propagates uniformity through
    /// `legacyF16ToF32`, `legacyF32ToF16`, `getDimensions`, and uniform-handle+index
    /// read-only `bufferLoad` (while keeping divergent-index and UAV `bufferLoad` non-uniform).
    #[test]
    fn wave_uniform_set_propagates_legacy_f16_get_dimensions_and_readonly_buffer_load() {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let undef = s.m.undef(s.t.i32);

        let gid = s.op(b, "groupId.i32", Attr::ReadNone, s.t.i32, 94, &[k0]);
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);

        let h_srv = s.heap_handle(b, gid, false, false, (10, 0x0409)); // uniform TypedBuffer SRV
        let h_uav = s.heap_handle(b, gid, false, false, (10 | 0x1000, 0x0409)); // uniform TypedBuffer UAV

        let f32_uni = s.op(b, "legacyF16ToF32", Attr::ReadNone, s.t.f32, 131, &[gid]);
        let f16_uni = s.op(b, "legacyF32ToF16", Attr::ReadNone, s.t.i32, 130, &[f32_uni]);
        let f32_div = s.op(b, "legacyF16ToF32", Attr::ReadNone, s.t.f32, 131, &[tid]);

        let dims_ty = s.m.named_struct("dx.types.Dimensions", vec![s.t.i32; 4]);
        let dims_uni = s.op(b, "getDimensions", Attr::ReadOnly, dims_ty, 72, &[h_srv, undef]);
        let dims_div = s.op(b, "getDimensions", Attr::ReadOnly, dims_ty, 72, &[h_srv, tid]);

        let bl_uni = s.op(b, "bufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 68, &[h_srv, gid, undef]);
        let bl_div_idx = s.op(b, "bufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 68, &[h_srv, tid, undef]);
        let bl_uav = s.op(b, "bufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 68, &[h_uav, gid, undef]);

        let _ = (k1, f16_uni, f32_div, dims_uni, dims_div, bl_uni, bl_div_idx, bl_uav);
        s.m.terminate(b, Term::Ret);

        let uni = s.m.wave_uniform_set();
        let is_uni = |v: V| matches!(v, V::Inst(id) if uni[id as usize]);
        assert!(is_uni(f32_uni), "legacyF16ToF32 of uniform must be wave-uniform");
        assert!(is_uni(f16_uni), "legacyF32ToF16 of uniform must be wave-uniform");
        assert!(!is_uni(f32_div), "legacyF16ToF32 of divergent tid must NOT be wave-uniform");
        assert!(is_uni(dims_uni), "getDimensions of uniform handle + undef mip must be wave-uniform");
        assert!(!is_uni(dims_div), "getDimensions with divergent mip must NOT be wave-uniform");
        assert!(is_uni(bl_uni), "read-only bufferLoad with uniform handle & index must be wave-uniform");
        assert!(!is_uni(bl_div_idx), "bufferLoad with divergent index must NOT be wave-uniform");
        assert!(!is_uni(bl_uav), "UAV bufferLoad must NOT be wave-uniform");
    }

    /// Deliverable 7: All Beta 8 compiler env vars are registered in
    /// `crate::SWITCHES` (preventing stale cache hits across A/B runs),
    /// `emit/bitcode/gates.rs` is in `crate::sources()`, and HARD RED LINES
    /// remain strictly enforced (`W34_BARRIERS` off on AMD, `GATES == 512`).
    #[test]
    fn beta8_switches_registered_in_cache_key_and_red_lines_intact() {
        for sw in [
            "LARP_COALESCE_STORES",
            "LARP_LICM_SRV_LOADS",
            "LARP_OPT_SPLIT_EFFECTS",
            "LARP_PROMOTE_RAW_ALIGN",
            "LARP_SKIP_GATES",
        ] {
            assert!(
                crate::SWITCHES.contains(&sw),
                "{sw} MUST be registered in larp_shader::SWITCHES for shader cache A/B isolation"
            );
        }
        assert_eq!(GATES, 512);
        assert_eq!(ALL, 0x3EFF);
        assert_eq!(ALL & W34_BARRIERS, 0, "W34_BARRIERS must NEVER enter public ALL");
        assert_eq!(MODULE & GATES, 0, "GATES must stay outside stage-blind MODULE");
        assert!(
            crate::sources().contains(&include_str!("gates.rs")),
            "emit/bitcode/gates.rs must be registered in larp_shader::sources()"
        );
    }

    #[test]
    fn mask7_alignment_strictly_clamped_across_narrow_widen_and_promote() {
        // 1. narrow_raw_loads: mask=15, align=16 with only lanes 0..=2 used -> mask=7, align=4!
        // 2. widen_raw_reads (coalesce_raw_reads): mask=3 align=8 + mask=1 align=8 -> mask=7, align=4!
        // 3. promote_raw_buffer_alignment: pre-existing mask=7, align=16 load & store -> clamped to align=4!
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let (k0, k8, k16, k32, k48, k64) = (
            s.m.i32(0),
            s.m.i32(8),
            s.m.i32(16),
            s.m.i32(32),
            s.m.i32(48),
            s.m.i32(64),
        );
        let undef = s.m.undef(s.t.i32);
        let m7 = s.m.i8(7);
        let a16 = s.m.i32(16);

        // (1) Narrowed from mask=15, align=16 -> mask=7, align=4.
        let ld_narrow = s.raw_buffer_load_i32(b, srv, k0, 15, 16, true);
        let n0 = s.m.extract(b, ld_narrow, 0);
        let n1 = s.m.extract(b, ld_narrow, 1);
        let n2 = s.m.extract(b, ld_narrow, 2);

        // (2) Widened from mask=3 align=8 (@32) + mask=1 align=8 (@40) -> mask=7, align=4.
        let k40 = s.m.i32(40);
        let ld_w0 = s.raw_buffer_load_i32(b, srv, k32, 3, 8, true);
        let ld_w1 = s.raw_buffer_load_i32(b, srv, k40, 1, 8, true);
        let w0 = s.m.extract(b, ld_w0, 0);
        let w1 = s.m.extract(b, ld_w0, 1);
        let w2 = s.m.extract(b, ld_w1, 0);

        // (3) Pre-existing mask=7, align=16 load (@64) -> clamped to align=4 by promote_raw_buffer_alignment.
        let ld_pre7 = s.raw_buffer_load_i32(b, srv, k64, 7, 16, true);
        let p0 = s.m.extract(b, ld_pre7, 0);
        let p1 = s.m.extract(b, ld_pre7, 1);
        let p2 = s.m.extract(b, ld_pre7, 2);

        let sum0 = s.m.bin(b, Bin::Add, n0, w0);
        let sum1 = s.m.bin(b, Bin::Add, n1, w1);
        let sum2 = s.m.bin(b, Bin::Add, n2, w2);
        let out0 = s.m.bin(b, Bin::Add, sum0, p0);
        let out1 = s.m.bin(b, Bin::Add, sum1, p1);
        let out2 = s.m.bin(b, Bin::Add, sum2, p2);
        // Pre-existing mask=7, align=16 store -> clamped to align=4 by promote_raw_buffer_alignment.
        let voidt = s.t.void;
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, k48, undef, out0, out1, out2, undef, m7, a16],
        );
        let _ = (k8, k16);
        s.m.terminate(b, Term::Ret);

        let prev = crate::emit::TEST_PROMOTE_RAW_ALIGN.replace(Some(true));
        s.m.coalesce_raw_reads();
        s.m.narrow_raw_loads();
        // Verify narrow_raw_loads & widen_raw_reads clamped mask=7 BEFORE promote_raw_buffer_alignment runs!
        let mut pre_promote_loads = Vec::new();
        for &id in &s.m.blocks[b].body {
            if let Some(args) = s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.i32") {
                pre_promote_loads.push((s.m.int_k(args[4]).unwrap().1, s.m.int_k(args[5]).unwrap().1));
            }
        }
        assert_eq!(
            pre_promote_loads,
            vec![(7, 4), (7, 4), (7, 16)],
            "narrow_raw_loads & widen_raw_reads must clamp mask=7 align to 4 immediately"
        );

        s.m.promote_raw_buffer_alignment();
        let mut post_loads = Vec::new();
        let mut post_stores = Vec::new();
        for &id in &s.m.blocks[b].body {
            if let Some(args) = s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.i32") {
                post_loads.push((s.m.int_k(args[4]).unwrap().1, s.m.int_k(args[5]).unwrap().1));
            } else if let Some(args) = s.m.call_args(V::Inst(id), "dx.op.rawBufferStore.i32") {
                post_stores.push((s.m.int_k(args[8]).unwrap().1, s.m.int_k(args[9]).unwrap().1));
            }
        }
        assert_eq!(
            post_loads,
            vec![(7, 4), (7, 4), (7, 4)],
            "promote_raw_buffer_alignment must clamp pre-existing mask=7 align=16 down to 4"
        );
        assert_eq!(
            post_stores,
            vec![(7, 4)],
            "promote_raw_buffer_alignment must clamp pre-existing mask=7 store align=16 down to 4"
        );

        let mut dxil = s.finish();
        crate::emit::TEST_PROMOTE_RAW_ALIGN.set(prev);
        validate_dxil(&mut dxil, "mask7_alignment_strictly_clamped");
    }

    #[test]
    fn coalesce_raw_loads_enforces_wrap_split_and_gap_alignment() {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let (k0, k2, k3, k4, k8, k64, k68, k72) = (
            s.m.i32(0),
            s.m.i32(2),
            s.m.i32(3),
            s.m.i32(4),
            s.m.i32(8),
            s.m.i32(64),
            s.m.i32(68),
            s.m.i32(72),
        );
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
        let mask16 = s.m.i32(0xFFFF);
        let tid_lo = s.m.bin(b, Bin::And, tid, mask16);

        // 1. Unproven arbitrary `Add(dyn, 0)` + `Add(dyn, 4)` -> MUST NOT coalesce (u32 wrap risk).
        let dyn_next = s.m.bin(b, Bin::Add, tid, k4);
        let lu0 = s.raw_buffer_load_i32(b, srv, tid, 1, 4, true);
        let lu1 = s.raw_buffer_load_i32(b, srv, dyn_next, 1, 4, true);
        let eu0 = s.m.extract(b, lu0, 0);
        let eu1 = s.m.extract(b, lu1, 0);

        // 2. Cross-alignment `(tid << 3) + 68` and `+ 72` -> MUST NOT coalesce (wrap boundary).
        let base8 = s.m.bin(b, Bin::Shl, tid, k3);
        let b8_68 = s.m.bin(b, Bin::Add, base8, k68);
        let b8_72 = s.m.bin(b, Bin::Add, base8, k72);
        let lc0 = s.raw_buffer_load_i32(b, srv, b8_68, 1, 4, true);
        let lc1 = s.raw_buffer_load_i32(b, srv, b8_72, 1, 4, true);
        let ec0 = s.m.extract(b, lc0, 0);
        let ec1 = s.m.extract(b, lc1, 0);

        // 3. Same-alignment folded `(tid << 4) + 68` (first!) and `+ 64` (second!) ->
        //    MUST coalesce via (k_hi=64, k_lo=0/4) AND rebuild wide_addr with offset +64 (NOT +0!).
        let base16 = s.m.bin(b, Bin::Shl, tid, k4);
        let b16_68 = s.m.bin(b, Bin::Add, base16, k68);
        let lf1 = s.raw_buffer_load_i32(b, srv, b16_68, 1, 4, true);
        let b16_64 = s.m.bin(b, Bin::Add, base16, k64);
        let lf0 = s.raw_buffer_load_i32(b, srv, b16_64, 1, 4, true);
        let ef1 = s.m.extract(b, lf1, 0);
        let ef0 = s.m.extract(b, lf0, 0);

        // 4. 4-byte gap at align=4 (`((tid & 0xFFFF) << 2) + 0` and `+ 8`): `new_end - run_start = 12 > 4`
        //    -> MUST NOT bridge the 4-byte gap!
        let base4 = s.m.bin(b, Bin::Shl, tid_lo, k2);
        let b4_8 = s.m.bin(b, Bin::Add, base4, k8);
        let lg0 = s.raw_buffer_load_i32(b, srv, base4, 1, 4, true);
        let lg1 = s.raw_buffer_load_i32(b, srv, b4_8, 1, 4, true);
        let eg0 = s.m.extract(b, lg0, 0);
        let eg1 = s.m.extract(b, lg1, 0);

        let mut acc = s.m.bin(b, Bin::Add, eu0, eu1);
        for v in [ec0, ec1, ef0, ef1, eg0, eg1] {
            acc = s.m.bin(b, Bin::Add, acc, v);
        }
        let voidt = s.t.void;
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, k0, undef, acc, undef, undef, undef, m1, k4],
        );
        s.m.terminate(b, Term::Ret);

        assert!(s.m.coalesce_raw_loads(), "aligned folded +68/+64 pair must coalesce");

        let loads: Vec<(V, u64, u64)> = s.m.blocks[b]
            .body
            .iter()
            .filter_map(|&id| {
                let args = s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.i32")?;
                Some((args[2], s.m.int_k(args[4]).unwrap().1, s.m.int_k(args[5]).unwrap().1))
            })
            .collect();
        // Expect 7 loads total: 2 unaligned + 2 cross-8B + 1 coalesced (mask=3, align=8) + 2 align-4 gap.
        assert_eq!(loads.len(), 7, "only the same-16B folded pair may coalesce: {loads:?}");
        assert_eq!(loads[0].1, 1);
        assert_eq!(loads[1].1, 1);
        assert_eq!(loads[2].1, 1);
        assert_eq!(loads[3].1, 1);
        assert_eq!(loads[4].1, 3, "folded (tid<<4)+64/+68 must coalesce to mask=3");
        assert_eq!(loads[4].2, 8, "folded (tid<<4)+64/+68 mask=3 must promote to align=8");
        // Verify rebuilt wide_addr of loads[4] actually adds k64 (`base16 + 64`), NOT raw `base16`!
        let rebuilt_ok = matches!(
            s.m.op_of(loads[4].0),
            Some(&Op::Bin(Bin::Add, a, bv))
                if (a == base16 && s.m.int_k(bv) == Some((32, 64)))
                    || (bv == base16 && s.m.int_k(a) == Some((32, 64)))
        );
        assert!(
            rebuilt_ok,
            "out-of-order folded wide_addr must preserve base_const=64, got {:?}",
            s.m.op_of(loads[4].0)
        );
        assert_eq!(loads[5].1, 1, "align-4 +0/+8 gap MUST NOT bridge");
        assert_eq!(loads[6].1, 1, "align-4 +0/+8 gap MUST NOT bridge");

        let mut dxil = s.finish();
        validate_dxil(&mut dxil, "coalesce_raw_loads_wrap_and_gap_safety");
    }

    #[test]
    fn wave2a_guarded_loop_licm_lazy_preheader_and_dxil_validate() {
        // Case 1: Guarded loop (`CondBr(c, h, exit)`) with loop-invariant pure ALU
        // inside `h` -> lazily allocates a preheader `ph`, hoists the invariant,
        // rewrites `guard -> ph` and `h`'s phi incoming block, and validates with dxil.dll.
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let guard = s.entry;
        let h = s.m.new_block();
        let exit = s.m.new_block();
        let uav = s.root_uav_handle_with(0, false);
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k4 = s.m.i32(4);
        let k7 = s.m.i32(7);
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let tid = s.op(guard, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
        let enter = s.m.cmp(guard, pred::IUGT, tid, k0);
        s.m.terminate(guard, Term::CondBr(enter, h, exit));

        let idx = s.m.phi(h, s.t.i32);
        let acc = s.m.phi(h, s.t.i32);
        // Loop-invariant computation depending only on `tid` defined in `guard`.
        let inv = s.m.bin(h, Bin::Mul, tid, k7);
        let acc_next = s.m.bin(h, Bin::Add, acc, inv);
        let idx_next = s.m.bin(h, Bin::Add, idx, k1);
        let cont = s.m.cmp(h, pred::IULT, idx_next, tid);
        s.m.set_phi(idx, vec![(k0, guard), (idx_next, h)]);
        s.m.set_phi(acc, vec![(k0, guard), (acc_next, h)]);
        s.m.terminate(h, Term::CondBr(cont, h, exit));

        let out_phi = s.m.phi(exit, s.t.i32);
        s.m.set_phi(out_phi, vec![(k0, guard), (acc_next, h)]);
        let voidt = s.t.void;
        s.op(
            exit,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, k0, undef, out_phi, undef, undef, undef, m1, k4],
        );
        s.m.terminate(exit, Term::Ret);

        let blocks_before = s.m.blocks.len();
        assert!(s.m.hoist_loop_invariant(), "guarded loop invariant must hoist");
        assert_eq!(
            s.m.blocks.len(),
            blocks_before + 1,
            "must lazily create exactly one preheader block"
        );
        let ph = blocks_before;
        assert!(
            matches!(s.m.blocks[guard].term, Some(Term::CondBr(_, t, f)) if t == ph && f == exit),
            "guard must branch to new preheader"
        );
        assert!(s.m.blocks[ph].body.contains(&match inv { V::Inst(id) => id, _ => unreachable!() }));
        assert!(!s.m.blocks[h].body.contains(&match inv { V::Inst(id) => id, _ => unreachable!() }));
        let mut dxil = s.finish();
        validate_dxil(&mut dxil, "wave2a_guarded_loop_licm_hoisted");

        // Case 2: Guarded loop with ZERO loop-invariant instructions -> MUST NOT create preheader.
        let mut s2 = Shader::new(false);
        s2.threads = Some([64, 1, 1]);
        let g2 = s2.entry;
        let h2 = s2.m.new_block();
        let e2 = s2.m.new_block();
        let uav2 = s2.root_uav_handle_with(0, false);
        let k0 = s2.m.i32(0);
        let k1 = s2.m.i32(1);
        let k4 = s2.m.i32(4);
        let undef = s2.m.undef(s2.t.i32);
        let m1 = s2.m.i8(1);
        let tid = s2.op(g2, "threadId.i32", Attr::ReadNone, s2.t.i32, 93, &[k0]);
        let enter = s2.m.cmp(g2, pred::IUGT, tid, k0);
        s2.m.terminate(g2, Term::CondBr(enter, h2, e2));

        let idx = s2.m.phi(h2, s2.t.i32);
        let idx_next = s2.m.bin(h2, Bin::Add, idx, k1);
        let cont = s2.m.cmp(h2, pred::IULT, idx_next, tid);
        s2.m.set_phi(idx, vec![(k0, g2), (idx_next, h2)]);
        s2.m.terminate(h2, Term::CondBr(cont, h2, e2));

        let out_phi = s2.m.phi(e2, s2.t.i32);
        s2.m.set_phi(out_phi, vec![(k0, g2), (idx_next, h2)]);
        let voidt = s2.t.void;
        s2.op(
            e2,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav2, k0, undef, out_phi, undef, undef, undef, m1, k4],
        );
        s2.m.terminate(e2, Term::Ret);

        let before2 = s2.m.blocks.len();
        assert!(!s2.m.hoist_loop_invariant(), "no invariants to hoist");
        assert_eq!(s2.m.blocks.len(), before2, "lazy preheader must NOT be created when empty");
        let mut dxil2 = s2.finish();
        validate_dxil(&mut dxil2, "wave2a_guarded_loop_licm_empty");
    }

    #[test]
    fn wave2a_fold_bfi_all_four_shapes_late_align_and_dxil_validate() {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle_with(1, false);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let k8 = s.m.i32(8);
        let k12 = s.m.i32(12);
        let k24 = s.m.i32(24);
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
        // Aligned 16-byte address: promote_raw_buffer_alignment must run BEFORE fold_bfi.
        let addr = s.m.bin(b, Bin::Shl, tid, k4);
        let ld = s.raw_buffer_load_i32(b, srv, addr, 15, 4, true);
        let base = s.m.extract(b, ld, 0);
        let src = s.m.extract(b, ld, 1);
        let extra = s.m.extract(b, ld, 3);

        // Shape 1: off == 0: (base & ~0xFF) | (src & 0xFF)
        let k_not_ff = s.m.i32(!0xFFu32);
        let k_ff = s.m.i32(0xFF);
        let b1 = s.m.bin(b, Bin::And, base, k_not_ff);
        let f1 = s.m.bin(b, Bin::And, src, k_ff);
        let r1 = s.m.bin(b, Bin::Or, b1, f1);

        // Shape 2: (base & ~0xFF00) | ((src << 8) & 0xFF00)
        let k_not_ff00 = s.m.i32(!0xFF00u32);
        let k_ff00 = s.m.i32(0xFF00);
        let b2 = s.m.bin(b, Bin::And, base, k_not_ff00);
        let s2 = s.m.bin(b, Bin::Shl, src, k8);
        let f2 = s.m.bin(b, Bin::And, s2, k_ff00);
        let r2 = s.m.bin(b, Bin::Or, b2, f2);

        // Shape 3: (base & ~0xF000) | ((src & 0xF) << 12)
        let k_not_f000 = s.m.i32(!0xF000u32);
        let k_f = s.m.i32(0xF);
        let b3 = s.m.bin(b, Bin::And, base, k_not_f000);
        let m3 = s.m.bin(b, Bin::And, src, k_f);
        let f3 = s.m.bin(b, Bin::Shl, m3, k12);
        let r3 = s.m.bin(b, Bin::Or, b3, f3);

        // Shape 4: off + w == 32: (base & 0x00FF_FFFF) | (src << 24)
        let k_lo24 = s.m.i32(0x00FF_FFFF);
        let b4 = s.m.bin(b, Bin::And, base, k_lo24);
        let f4 = s.m.bin(b, Bin::Shl, src, k24);
        let r4 = s.m.bin(b, Bin::Or, b4, f4);
        let r4 = s.m.bin(b, Bin::Xor, r4, extra);

        let voidt = s.t.void;
        let m15 = s.m.i8(15);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, addr, undef, r1, r2, r3, r4, m15, k4],
        );
        s.m.terminate(b, Term::Ret);

        s.m.optimise(DEAD | FOLD | LOADS | IDIOMS);
        let bfi_calls: Vec<(u64, u64)> = s.m.blocks[b]
            .body
            .iter()
            .filter_map(|&id| {
                let args = s.m.call_args(V::Inst(id), "dx.op.quaternary.i32")?;
                assert_eq!(s.m.int_k(args[0]), Some((32, 53)));
                Some((s.m.int_k(args[1])?.1, s.m.int_k(args[2])?.1))
            })
            .collect();
        assert_eq!(
            bfi_calls,
            vec![(8, 0), (8, 8), (4, 12), (8, 24)],
            "all 4 Bfi shapes must fold to dx.op.quaternary.i32(53, w, off, src, base)"
        );
        // Confirm promote_raw_buffer_alignment still promoted the mask=15 load/store to align=16.
        let ld_align = s.m.blocks[b]
            .body
            .iter()
            .find_map(|&id| {
                let args = s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.i32")?;
                Some(s.m.int_k(args[5]).unwrap().1)
            })
            .unwrap();
        assert_eq!(ld_align, 16, "late Bfi must not interfere with align=16 promotion");
        let _ = m1;

        let mut dxil = s.finish();
        validate_dxil(&mut dxil, "wave2a_fold_bfi_all_four_shapes");
    }

    #[test]
    fn wave2a_cross_type_raw_buffer_load_cse_and_dxil_validate() {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle_with(1, false);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let k16 = s.m.i32(16);
        let k64 = s.m.i32(64);
        let undef = s.m.undef(s.t.i32);
        let m15 = s.m.i8(15);
        let m3 = s.m.i8(3);
        let m1 = s.m.i8(1);

        // Pair 1 (i32 -> f32): wide i32 load at 0 subsumes narrow f32 load at 0.
        let li0 = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[srv, k0, undef, m15, k4]);
        let ei0 = s.m.extract(b, li0, 0);
        let lf0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, k0, undef, m3, k4]);
        let ef0 = s.m.extract(b, lf0, 1);
        let ef0_i = s.m.cast(b, Cast::Bitcast, ef0, s.t.i32);

        // Pair 2 (f32 -> i32): wide f32 load at 16 subsumes narrow i32 load at 16.
        let lf1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, k16, undef, m15, k4]);
        let ef1 = s.m.extract(b, lf1, 0);
        let ef1_i = s.m.cast(b, Cast::Bitcast, ef1, s.t.i32);
        let li1 = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[srv, k16, undef, m1, k4]);
        let ei1 = s.m.extract(b, li1, 0);

        // Pair 3 (unsafe residency lane 4): MUST NOT cross-type CSE when lane 4 is extracted.
        let li2 = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[srv, k64, undef, m15, k4]);
        let ei2 = s.m.extract(b, li2, 0);
        let lf2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, k64, undef, m1, k4]);
        let ef2 = s.m.extract(b, lf2, 0);
        let status2 = s.m.extract(b, lf2, 4);
        let ef2_i = s.m.cast(b, Cast::Bitcast, ef2, s.t.i32);

        let mut acc = s.m.bin(b, Bin::Add, ei0, ef0_i);
        for v in [ef1_i, ei1, ei2, ef2_i, status2] {
            acc = s.m.bin(b, Bin::Add, acc, v);
        }
        let voidt = s.t.void;
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            voidt,
            140,
            &[uav, k0, undef, acc, undef, undef, undef, m1, k4],
        );
        s.m.terminate(b, Term::Ret);

        s.m.optimise(DEAD | FOLD | REUSE | LOADS | FIXED | DOM_LOADS);

        let i32_loads = s.m.blocks[b]
            .body
            .iter()
            .filter(|&&id| s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.i32").is_some())
            .count();
        let f32_loads = s.m.blocks[b]
            .body
            .iter()
            .filter(|&&id| s.m.call_args(V::Inst(id), "dx.op.rawBufferLoad.f32").is_some())
            .count();
        // Expect: li0 kept (lf0 CSE'd), lf1 kept (li1 CSE'd), both li2 & lf2 kept (lane 4 status).
        assert_eq!(i32_loads, 2, "li1 must be cross-type CSE'd into lf1");
        assert_eq!(f32_loads, 2, "lf0 must be cross-type CSE'd into li0 while lf2 stays");

        let mut dxil = s.finish();
        validate_dxil(&mut dxil, "wave2a_cross_type_raw_buffer_load_cse");
    }

    #[test]
    fn wave2a_elim_dead_stores_raw_lds_discard_barrier_and_dxil_validate() {
        // 1. Compute shader: dead raw UAV store + dead LDS store eliminated,
        //    while barrier, read, and coherent UAV stores are strictly preserved.
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let plain_uav = s.root_uav_handle_with(0, false);
        let coh_uav = s.root_uav_handle_with(1, true);
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k2 = s.m.i32(2);
        let k3 = s.m.i32(3);
        let k4 = s.m.i32(4);
        let k16 = s.m.i32(16);
        let k32 = s.m.i32(32);
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let m3 = s.m.i8(3);
        let voidt = s.t.void;

        // Dead raw UAV store (mask 1 overwritten by mask 3 at same addr 0) -> ELIMINATED.
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[plain_uav, k0, undef, k1, undef, undef, undef, m1, k4]);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[plain_uav, k0, undef, k2, k3, undef, undef, m3, k4]);

        // Dead LDS store (same SSA pointer) -> ELIMINATED.
        let lds = s.m.global("g_lds", s.t.i32, 3);
        s.m.store(b, lds, k1);
        s.m.store(b, lds, k2);

        // Barrier separates stores -> BOTH KEPT.
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[plain_uav, k16, undef, k1, undef, undef, undef, m1, k4]);
        let bar_mode = s.m.i32(9);
        s.op(b, "barrier", Attr::NoDuplicate, voidt, 80, &[bar_mode]);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[plain_uav, k16, undef, k2, undef, undef, undef, m1, k4]);

        // Read separates stores -> BOTH KEPT.
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[plain_uav, k32, undef, k1, undef, undef, undef, m1, k4]);
        let rd = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[plain_uav, k32, undef, m1, k4]);
        let rdv = s.m.extract(b, rd, 0);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[plain_uav, k32, undef, rdv, undef, undef, undef, m1, k4]);

        // Globally coherent UAV stores -> BOTH KEPT.
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[coh_uav, k0, undef, k1, undef, undef, undef, m1, k4]);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[coh_uav, k0, undef, k2, undef, undef, undef, m1, k4]);
        s.m.terminate(b, Term::Ret);

        let prev_cs = crate::emit::TEST_COALESCE_STORES.replace(Some(false));
        s.m.optimise(DEAD | FOLD | REUSE | LOADS);
        crate::emit::TEST_COALESCE_STORES.set(prev_cs);
        let raw_stores = s.m.blocks[b]
            .body
            .iter()
            .filter(|&&id| s.m.call_args(V::Inst(id), "dx.op.rawBufferStore.i32").is_some())
            .count();
        let lds_stores = s.m.blocks[b]
            .body
            .iter()
            .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Store(..)))
            .count();
        assert_eq!(raw_stores, 7, "1 dead plain store removed, 7 preserved (incl barrier/read/coherent)");
        assert_eq!(lds_stores, 1, "1 dead LDS store removed, 1 preserved");

        let mut dxil = s.finish();
        validate_dxil(&mut dxil, "wave2a_elim_dead_stores_cs");

        // 2. Pixel shader with `dx.op.discard` (op 82) between two stores to same addr -> BOTH KEPT.
        let mut ps = Shader::new(true);
        let pb = ps.entry;
        let puav = ps.root_uav_handle_with(0, false);
        let k0 = ps.m.i32(0);
        let k1 = ps.m.i32(1);
        let k2 = ps.m.i32(2);
        let k4 = ps.m.i32(4);
        let undef = ps.m.undef(ps.t.i32);
        let m1 = ps.m.i8(1);
        let voidt = ps.t.void;
        let cond_ld = ps.op(pb, "rawBufferLoad.i32", Attr::ReadOnly, ps.t.res_ret_i32, 139, &[puav, k4, undef, m1, k4]);
        let cond_v = ps.m.extract(pb, cond_ld, 0);
        let disc = ps.m.cmp(pb, pred::EQ, cond_v, k0);
        ps.op(pb, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[puav, k0, undef, k1, undef, undef, undef, m1, k4]);
        ps.op(pb, "discard", Attr::NoUnwind, voidt, 82, &[disc]);
        ps.op(pb, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[puav, k0, undef, k2, undef, undef, undef, m1, k4]);
        ps.m.terminate(pb, Term::Ret);

        let prev_cs2 = crate::emit::TEST_COALESCE_STORES.replace(Some(false));
        ps.m.optimise(DEAD | FOLD | REUSE | LOADS);
        crate::emit::TEST_COALESCE_STORES.set(prev_cs2);
        assert_eq!(
            ps.m.blocks[pb]
                .body
                .iter()
                .filter(|&&id| ps.m.call_args(V::Inst(id), "dx.op.rawBufferStore.i32").is_some())
                .count(),
            2,
            "dx.op.discard MUST block dead store elision across it"
        );
        let mut ps_dxil = ps.finish();
        validate_dxil(&mut ps_dxil, "wave2a_elim_dead_stores_ps_discard");
    }

    #[test]
    fn wave2a_uniform_loads_scalarize_and_dxil_validate() {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle_with(1, false);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let k16 = s.m.i32(16);
        let k64 = s.m.i32(64);
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let gid = s.op(b, "groupId.i32", Attr::ReadNone, s.t.i32, 94, &[k0]);
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
        let uni_off = s.m.bin(b, Bin::Shl, gid, k4);
        let div_off = s.m.bin(b, Bin::Shl, tid, k4);
        // Two loads using the SAME wave-uniform non-constant offset `uni_off` (in entry and child block).
        let child = s.m.new_block();
        let l_uni1 = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[srv, uni_off, undef, m1, k4]);
        let l_const = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[srv, k64, undef, m1, k4]);
        let l_div = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[srv, div_off, undef, m1, k4]);
        let e1 = s.m.extract(b, l_uni1, 0);
        let e2 = s.m.extract(b, l_const, 0);
        let e3 = s.m.extract(b, l_div, 0);
        s.m.terminate(b, Term::Br(child));

        let l_uni2 = s.op(child, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, uni_off, undef, m1, k4]);
        let e4 = s.m.extract(child, l_uni2, 0);
        let e4_i = s.m.cast(child, Cast::Bitcast, e4, s.t.i32);
        let sum1 = s.m.bin(child, Bin::Add, e1, e2);
        let sum2 = s.m.bin(child, Bin::Add, e3, e4_i);
        let total = s.m.bin(child, Bin::Add, sum1, sum2);
        let voidt = s.t.void;
        s.op(child, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, k0, undef, total, undef, undef, undef, m1, k4]);
        s.m.terminate(child, Term::Ret);
        let _ = k16;

        let prev = crate::emit::TEST_UNIFORM_LOADS.replace(Some(true));
        let mut dxil = s.finish();
        crate::emit::TEST_UNIFORM_LOADS.set(prev);

        // Verify SFI0 WaveOps bit (0x4000) is set and passes real dxil.dll validation.
        let container = crate::dxbc::Container::parse(&dxil).expect("dxbc parse");
        let sfi0 = container.part(crate::dxbc::FourCC(*b"SFI0")).expect("SFI0 part");
        let features = u64::from_le_bytes(sfi0.data[..8].try_into().unwrap());
        assert_ne!(features & 0x4000, 0, "SFI0 WaveOps bit must be set after scalarize_uniform_loads");
        validate_dxil(&mut dxil, "wave2a_uniform_loads_scalarize");

        // Also test direct deduplication on `Module::scalarize_uniform_loads` (exactly 1 call across blocks).
        let mut s2 = Shader::new(false);
        s2.threads = Some([64, 1, 1]);
        let b2 = s2.entry;
        let srv2 = s2.root_srv_handle(0);
        let uav2 = s2.root_uav_handle_with(1, false);
        let k0 = s2.m.i32(0);
        let k4 = s2.m.i32(4);
        let k64 = s2.m.i32(64);
        let undef = s2.m.undef(s2.t.i32);
        let m1 = s2.m.i8(1);
        let gid = s2.op(b2, "groupId.i32", Attr::ReadNone, s2.t.i32, 94, &[k0]);
        let tid = s2.op(b2, "threadId.i32", Attr::ReadNone, s2.t.i32, 93, &[k0]);
        let uni_off = s2.m.bin(b2, Bin::Shl, gid, k4);
        let div_off = s2.m.bin(b2, Bin::Shl, tid, k4);
        let child2 = s2.m.new_block();
        let l1 = s2.op(b2, "rawBufferLoad.i32", Attr::ReadOnly, s2.t.res_ret_i32, 139, &[srv2, uni_off, undef, m1, k4]);
        let l2 = s2.op(b2, "rawBufferLoad.i32", Attr::ReadOnly, s2.t.res_ret_i32, 139, &[srv2, k64, undef, m1, k4]);
        let l3 = s2.op(b2, "rawBufferLoad.i32", Attr::ReadOnly, s2.t.res_ret_i32, 139, &[srv2, div_off, undef, m1, k4]);
        let e1 = s2.m.extract(b2, l1, 0);
        let e2 = s2.m.extract(b2, l2, 0);
        let e3 = s2.m.extract(b2, l3, 0);
        s2.m.terminate(b2, Term::Br(child2));
        let l4 = s2.op(child2, "rawBufferLoad.f32", Attr::ReadOnly, s2.t.res_ret, 139, &[srv2, uni_off, undef, m1, k4]);
        let e4 = s2.m.extract(child2, l4, 0);
        let e4_i = s2.m.cast(child2, Cast::Bitcast, e4, s2.t.i32);
        let sum1 = s2.m.bin(child2, Bin::Add, e1, e2);
        let sum2 = s2.m.bin(child2, Bin::Add, e3, e4_i);
        let total = s2.m.bin(child2, Bin::Add, sum1, sum2);
        let voidt = s2.t.void;
        s2.op(child2, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav2, k0, undef, total, undef, undef, undef, m1, k4]);
        s2.m.terminate(child2, Term::Ret);
        s2.m.optimise(DEAD | FOLD | REUSE);
        assert!(s2.m.scalarize_uniform_loads());
        let rlf_count = s2.m.blocks[b2]
            .body
            .iter()
            .chain(&s2.m.blocks[child2].body)
            .filter(|&&id| s2.m.call_args(V::Inst(id), "dx.op.waveReadLaneFirst.i32").is_some())
            .count();
        assert_eq!(rlf_count, 1, "wave-uniform offset must be wrapped once and deduplicated across dominated blocks");
        assert_eq!(s2.m.call_args(l2, "dx.op.rawBufferLoad.i32").unwrap()[2], k64, "constant offset stays unwrapped");
        let l3_off = s2.m.call_args(l3, "dx.op.rawBufferLoad.i32").unwrap()[2];
        assert!(
            s2.m.call_args(l3_off, "dx.op.waveReadLaneFirst.i32").is_none(),
            "divergent offset stays unwrapped"
        );
    }

    #[test]
    fn wave2a_bytes_in_heap_offset_known_align_is_4_not_16() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let k26 = s.m.i32(26);
        let k12 = s.m.i32(12);
        let entry = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
        let base = s.m.bin(b, Bin::Shl, entry, k4);
        let hi = s.m.bin(b, Bin::LShr, entry, k26);
        let rem = s.m.bin(b, Bin::And, hi, k12);
        let off = s.m.bin(b, Bin::Or, base, rem);
        assert_eq!(s.m.known_align(off, 12), 4, "BYTES_IN_HEAP offset must evaluate to align=4");
        assert!(!s.m.is_aligned_16(off), "BYTES_IN_HEAP offset must NEVER claim 16B alignment");
        // Verify bit-exact decoding across all four sub-16B 4-byte steps in bits 28..=29.
        for step in 0u32..4 {
            let enc = (step << 28) | 0x123u32;
            let decoded = (enc << 4) | ((enc >> 26) & 12);
            assert_eq!(decoded, (0x123u32 << 4) + step * 4);
        }
    }

    #[test]
    fn wave2a_sm62_native_f16_bitcode_sfi0_dce_and_dxil_validate() {
        fn read_sfi0(dxil: &[u8]) -> u64 {
            let container = crate::dxbc::Container::parse(dxil).expect("dxbc parse");
            let sfi0 = container.part(crate::dxbc::FourCC(*b"SFI0")).expect("SFI0 part");
            u64::from_le_bytes(sfi0.data[..8].try_into().unwrap())
        }

        // Subtest A: Live SM 6.2 native `half` shader with fast_fp=true:
        // - exercises Add/Sub/Mul/FpTrunc/FpExt/Bitcast/unary.f16/binary.f16/tertiary.f16/Cmp/Select
        // - verifies zero fast-math flags on half ops
        // - verifies SFI0 bit 18 (0x4_0000) is SET
        // - validates with REAL dxil.dll!
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle_with(1, false);
        let k0 = s.m.i32(0);
        let k4 = s.m.i32(4);
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let m3 = s.m.i8(3);
        let ht = s.m.half();
        let i16t = s.m.int(16);
        let ld = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, k0, undef, m3, k4]);
        let f0 = s.m.extract(b, ld, 0);
        let f1 = s.m.extract(b, ld, 1);
        let h0 = s.m.cast(b, Cast::FpTrunc, f0, ht);
        let h1 = s.m.cast(b, Cast::FpTrunc, f1, ht);
        let h_half = s.m.f16(0x3800); // 0.5h
        let sum = s.m.bin(b, Bin::Add, h0, h1);
        let diff = s.m.bin(b, Bin::Sub, sum, h_half);
        let prod = s.m.bin(b, Bin::Mul, diff, h0);
        let abs_h = s.op(b, "unary.f16", Attr::ReadNone, ht, 6, &[prod]);
        let sat_h = s.op(b, "unary.f16", Attr::ReadNone, ht, 7, &[abs_h]);
        let rne_h = s.op(b, "unary.f16", Attr::ReadNone, ht, 26, &[sat_h]);
        let max_h = s.op(b, "binary.f16", Attr::ReadNone, ht, 35, &[rne_h, h1]);
        let fma_h = s.op(b, "tertiary.f16", Attr::ReadNone, ht, 46, &[max_h, h0, h_half]);
        let gt = s.m.cmp(b, pred::OGT, fma_h, h_half);
        let sel = s.m.select(b, gt, fma_h, h1);
        // Pack/unpack through i16 + i32 and also FpExt back to f32.
        let as_i16 = s.m.cast(b, Cast::Bitcast, sel, i16t);
        let as_i32 = s.m.cast(b, Cast::ZExt, as_i16, s.t.i32);
        let back_f32 = s.m.cast(b, Cast::FpExt, sel, s.t.f32);
        let back_i32 = s.m.cast(b, Cast::Bitcast, back_f32, s.t.i32);
        let out_v = s.m.bin(b, Bin::Xor, as_i32, back_i32);
        let voidt = s.t.void;
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav, k0, undef, out_v, undef, undef, undef, m1, k4]);
        s.m.terminate(b, Term::Ret);

        let mut dxil = s.finish();
        assert_ne!(read_sfi0(&dxil) & 0x4_0000, 0, "live SM 6.2 half shader MUST set SFI0 bit 18");
        validate_dxil(&mut dxil, "wave2a_sm62_native_f16_live");

        // Subtest B: 100% DCE'd `half` + `i16` ops -> SFI0 bit 18 MUST be CLEAR,
        // legacy datalayout restored, and STILL valid with REAL dxil.dll!
        let mut s_dce = Shader::new(false);
        s_dce.threads = Some([64, 1, 1]);
        let bd = s_dce.entry;
        let uav_d = s_dce.root_uav_handle_with(0, false);
        let k0 = s_dce.m.i32(0);
        let k4 = s_dce.m.i32(4);
        let undef = s_dce.m.undef(s_dce.t.i32);
        let m1 = s_dce.m.i8(1);
        let tid = s_dce.op(bd, "threadId.i32", Attr::ReadNone, s_dce.t.i32, 93, &[k0]);
        let ht = s_dce.m.half();
        let i16t = s_dce.m.int(16);
        let dead_t16 = s_dce.m.cast(bd, Cast::Trunc, tid, i16t);
        let dead_h = s_dce.m.cast(bd, Cast::Bitcast, dead_t16, ht);
        let dead_k = s_dce.m.f16(0x3C00);
        let _dead_sum = s_dce.m.bin(bd, Bin::Add, dead_h, dead_k);
        let voidt = s_dce.t.void;
        s_dce.op(bd, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav_d, k0, undef, tid, undef, undef, undef, m1, k4]);
        s_dce.m.terminate(bd, Term::Ret);

        let mut dxil_dce = s_dce.finish();
        assert_eq!(
            read_sfi0(&dxil_dce) & 0x4_0000,
            0,
            "100% DCE'd half shader MUST clear SFI0 bit 18"
        );
        validate_dxil(&mut dxil_dce, "wave2a_sm62_native_f16_dced");

        // Subtest C: Pack/unpack 16-bit FOLD roundtrip collapse for BOTH low & high halves!
        let mut s_rt = Shader::new(false);
        s_rt.threads = Some([64, 1, 1]);
        let br = s_rt.entry;
        let srv_r = s_rt.root_srv_handle(0);
        let uav_r = s_rt.root_uav_handle_with(1, false);
        let k0 = s_rt.m.i32(0);
        let k4 = s_rt.m.i32(4);
        let k16 = s_rt.m.i32(16);
        let k_lo = s_rt.m.i32(0xFFFF);
        let k_hi = s_rt.m.i32(0xFFFF_0000);
        let undef = s_rt.m.undef(s_rt.t.i32);
        let m1 = s_rt.m.i8(1);
        let m3 = s_rt.m.i8(3);
        let ht = s_rt.m.half();
        let i16t = s_rt.m.int(16);
        let ld = s_rt.op(br, "rawBufferLoad.f32", Attr::ReadOnly, s_rt.t.res_ret, 139, &[srv_r, k0, undef, m3, k4]);
        let f0 = s_rt.m.extract(br, ld, 0);
        let f1 = s_rt.m.extract(br, ld, 1);
        let f2 = s_rt.m.extract(br, ld, 2);
        let old = s_rt.m.cast(br, Cast::Bitcast, f2, s_rt.t.i32);
        let ha = s_rt.m.cast(br, Cast::FpTrunc, f0, ht);
        let hb = s_rt.m.cast(br, Cast::FpTrunc, f1, ht);
        // Pack ha into low half, hb into high half of 32-bit VGPR, then unpack both back to half!
        let ha_i16 = s_rt.m.cast(br, Cast::Bitcast, ha, i16t);
        let ha_i32 = s_rt.m.cast(br, Cast::ZExt, ha_i16, s_rt.t.i32);
        let old_hi = s_rt.m.bin(br, Bin::And, old, k_hi);
        let packed_lo = s_rt.m.bin(br, Bin::Or, old_hi, ha_i32);
        let unp_lo_m = s_rt.m.bin(br, Bin::And, packed_lo, k_lo);
        let unp_lo_16 = s_rt.m.cast(br, Cast::Trunc, unp_lo_m, i16t);
        let unp_lo_h = s_rt.m.cast(br, Cast::Bitcast, unp_lo_16, ht);

        let hb_i16 = s_rt.m.cast(br, Cast::Bitcast, hb, i16t);
        let hb_i32 = s_rt.m.cast(br, Cast::ZExt, hb_i16, s_rt.t.i32);
        let old_lo = s_rt.m.bin(br, Bin::And, old, k_lo);
        let hb_shl = s_rt.m.bin(br, Bin::Shl, hb_i32, k16);
        let packed_hi = s_rt.m.bin(br, Bin::Or, old_lo, hb_shl);
        let unp_hi_s = s_rt.m.bin(br, Bin::LShr, packed_hi, k16);
        let unp_hi_m = s_rt.m.bin(br, Bin::And, unp_hi_s, k_lo);
        let unp_hi_16 = s_rt.m.cast(br, Cast::Trunc, unp_hi_m, i16t);
        let unp_hi_h = s_rt.m.cast(br, Cast::Bitcast, unp_hi_16, ht);

        let sum = s_rt.m.bin(br, Bin::Add, unp_lo_h, unp_hi_h);
        let sum_f = s_rt.m.cast(br, Cast::FpExt, sum, s_rt.t.f32);
        let sum_i = s_rt.m.cast(br, Cast::Bitcast, sum_f, s_rt.t.i32);
        let voidt = s_rt.t.void;
        s_rt.op(br, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[uav_r, k0, undef, sum_i, undef, undef, undef, m1, k4]);
        s_rt.m.terminate(br, Term::Ret);

        s_rt.m.optimise(DEAD | FOLD | REUSE | IDIOMS);
        let add_operands = s_rt.m.blocks[br]
            .body
            .iter()
            .find_map(|&id| match s_rt.m.insts[id as usize].op {
                Op::Bin(Bin::Add, a, b) => Some((a, b)),
                _ => None,
            })
            .expect("half add present");
        assert_eq!(
            add_operands,
            (ha, hb),
            "both low-half and high-half pack/unpack roundtrips must collapse completely"
        );
        let trunc_zext_count = s_rt.m.blocks[br]
            .body
            .iter()
            .filter(|&&id| matches!(s_rt.m.insts[id as usize].op, Op::Cast(Cast::Trunc | Cast::ZExt, _)))
            .count();
        assert_eq!(trunc_zext_count, 0, "zero Trunc/ZExt pack/unpack overhead remaining");
        let mut dxil_rt = s_rt.finish();
        validate_dxil(&mut dxil_rt, "wave2a_sm62_native_f16_roundtrip_collapsed");
    }

    #[test]
    fn amd_native_strips_redundant_heap_umin_clamp_but_preserves_root_and_non_amd() {
        let run = |skip_heap_clamp: bool| {
            struct Guard(Option<bool>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    crate::emit::TEST_SKIP_HEAP_UMIN_CLAMP.set(self.0);
                }
            }
            let _g = Guard(crate::emit::TEST_SKIP_HEAP_UMIN_CLAMP.replace(Some(skip_heap_clamp)));

            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let k0 = s.m.i32(0);
            let k1 = s.m.i32(1);
            let k4 = s.m.i32(4);
            let undef = s.m.undef(s.t.i32);
            let m1 = s.m.i8(1);
            let f_false = s.m.bool(false);
            let i32t = s.t.i32;
            let voidt = s.t.void;

            let off = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
            let heap_raw = s.op(b, "createHandleFromHeap", Attr::ReadNone, s.t.handle, 218, &[k0, f_false, f_false]);
            let heap_srv = s.annotate(b, heap_raw, 11, 0);
            let heap_uav_raw = s.op(b, "createHandleFromHeap", Attr::ReadNone, s.t.handle, 218, &[k1, f_false, f_false]);
            let heap_uav = s.annotate(b, heap_uav_raw, 11 | 0x1000, 0);
            let root_srv = s.root_srv_handle(0);
            let root_uav = s.root_uav_handle_with(1, false);

            assert!(s.m.is_heap_handle(heap_srv));
            assert!(s.m.is_heap_handle(heap_uav));
            assert!(!s.m.is_heap_handle(root_srv));
            assert!(!s.m.is_heap_handle(root_uav));

            let h_ld = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[heap_srv, off, undef, m1, k4]);
            let h_val = s.m.extract(b, h_ld, 0);
            let r_ld = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 139, &[root_srv, off, undef, m1, k4]);
            let r_val = s.m.extract(b, r_ld, 0);
            let sum = s.m.bin(b, Bin::Add, h_val, r_val);
            let h_atom = s.op(b, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[heap_uav, k0, off, undef, undef, sum]);
            let h_buf = s.op(b, "bufferLoad.i32", Attr::ReadOnly, s.t.res_ret_i32, 68, &[heap_srv, off, undef]);
            let h_bval = s.m.extract(b, h_buf, 0);
            let out_val = s.m.bin(b, Bin::Xor, h_atom, h_bval);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[heap_uav, off, undef, out_val, undef, undef, undef, m1, k4]);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[root_uav, off, undef, out_val, undef, undef, undef, m1, k4]);
            s.m.terminate(b, Term::Ret);

            s.m.optimise(DEAD | FOLD | INT_RANGE);

            let umin_count = s.m.blocks[b]
                .body
                .iter()
                .filter(|&&id| s.m.umin_limit(&s.m.insts[id as usize].op).is_some())
                .count();
            let heap_ld_off = s.m.call_args(h_ld, "dx.op.rawBufferLoad.i32").unwrap()[2];
            let root_ld_off = s.m.call_args(r_ld, "dx.op.rawBufferLoad.i32").unwrap()[2];
            let heap_atom_off = s.m.call_args(h_atom, "dx.op.atomicBinOp.i32").unwrap()[3];
            let heap_buf_off = s.m.call_args(h_buf, "dx.op.bufferLoad.i32").unwrap()[2];
            (
                umin_count,
                heap_ld_off == off,
                root_ld_off == off,
                heap_atom_off == off,
                heap_buf_off == off,
            )
        };

        // Native Windows AMD: heap ops drop redundant umin, root descriptors keep it.
        let (amd_umins, amd_heap_raw, amd_root_raw, amd_heap_atom, amd_heap_buf) = run(true);
        assert!(amd_heap_raw, "native AMD must strip heap rawBufferLoad umin");
        assert!(amd_heap_atom, "native AMD must strip heap atomicBinOp umin");
        assert!(amd_heap_buf, "native AMD must strip heap bufferLoad umin");
        assert!(!amd_root_raw, "root descriptors must ALWAYS keep umin clamp");
        assert_eq!(amd_umins, 2, "only the 2 root descriptor ops keep umin");

        // NVIDIA / Wine: all ops keep umin clamp.
        let (nv_umins, nv_heap_raw, nv_root_raw, nv_heap_atom, nv_heap_buf) = run(false);
        assert!(!nv_heap_raw, "non-AMD / Wine must keep heap rawBufferLoad umin");
        assert!(!nv_heap_atom, "non-AMD / Wine must keep heap atomicBinOp umin");
        assert!(!nv_heap_buf, "non-AMD / Wine must keep heap bufferLoad umin");
        assert!(!nv_root_raw, "non-AMD / Wine must keep root descriptor umin");
        assert_eq!(nv_umins, 6, "all 6 buffer ops keep umin on non-AMD / Wine");
    }
}

#[cfg(test)]
mod repeated_count_test_tests {
    use super::*;

    /// The record searches' shape: `count == 0` skips the first search with
    /// -1, the join asks whether the record is -1, and the side that found
    /// one tests `count == 0` again (`same`) or another value.
    fn searches(same: bool) -> (Module, usize) {
        let mut m = Module::default();
        let i32t = m.int(32);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let tid = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let [entry, skip, search, join, body, skip2, work, exit] = [(); 8].map(|_| m.new_block());
        let (op, zero, one, seven, none) = (m.i32(93), m.i32(0), m.i32(1), m.i32(7), m.i32(u32::MAX));
        let count = m.call(entry, tid, vec![op, zero]);
        let empty = m.cmp(entry, pred::EQ, count, zero);
        m.terminate(entry, Term::CondBr(empty, skip, search));
        m.terminate(skip, Term::Br(join));
        let found = m.bin(search, Bin::Add, count, one);
        m.terminate(search, Term::Br(join));
        let record = m.phi(join, i32t);
        m.set_phi(record, vec![(none, skip), (found, search)]);
        let some = m.cmp(join, pred::NE, none, record);
        m.terminate(join, Term::CondBr(some, body, exit));
        let again = if same { empty } else { m.cmp(body, pred::EQ, count, seven) };
        m.terminate(body, Term::CondBr(again, skip2, work));
        m.terminate(skip2, Term::Br(exit));
        m.terminate(work, Term::Br(exit));
        m.terminate(exit, Term::Ret);
        (m, body)
    }

    #[test]
    fn a_count_test_repeated_after_a_found_record_is_known() {
        let (mut m, body) = searches(true);
        assert!(m.fold_repeated_count_test());
        // Found a record: the count was not 0, so the second test is false.
        let Some(Term::CondBr(c, ..)) = m.blocks[body].term else { panic!("a branch") };
        assert_eq!(m.int_k(c), Some((1, 0)));
        assert!(!m.fold_repeated_count_test());
        // Another test there is left as it is.
        let (mut m, _) = searches(false);
        assert!(!m.fold_repeated_count_test());
    }
}
