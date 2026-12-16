//! A DXIL module and its LLVM 3.7 bitcode, written with unabbreviated
//! records only (the format DXIL fixes; codes from LLVM's `LLVMBitCodes.h`).
//!
//! Values are symbolic while the module is built ([`V`]) and numbered when
//! it is written: functions, then constants (all at module level), then the
//! instructions of `main` in block order.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

mod gates;
pub(super) mod lds_cas;
pub mod opt;
mod pairs;
pub(super) mod sig_ids;

/// Fast, deterministic non-cryptographic hasher (FxHash) for internal lookup
/// tables that are never iterated (so output ordering never depends on hashes).
#[derive(Default)]
pub(super) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    pub(super) fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes(bytes[..8].try_into().expect("8 bytes"));
            self.add(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes(bytes[..4].try_into().expect("4 bytes"));
            self.add(u64::from(w));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes(bytes[..2].try_into().expect("2 bytes"));
            self.add(u64::from(w));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add(i as u64);
    }
}

pub(super) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(super) type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Ty(u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeDef {
    Void,
    Int(u32),
    Half,
    Float,
    Double,
    /// Pointee and address space.
    Ptr(Ty, u32),
    Struct(Option<String>, Vec<Ty>),
    Array(u32, Ty),
    Func(Ty, Vec<Ty>),
}

/// A value: a global variable, a function, a module constant, or an
/// instruction result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum V {
    Global(u32),
    Func(u32),
    Const(u32),
    Inst(u32),
}

/// A global variable declaration (thread-group shared memory).
struct Global {
    name: String,
    ty: Ty,
    /// Its pointer type.
    ptr: Ty,
    space: u32,
    /// An internal constant with this initialiser (a constant table).
    init: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Const {
    Int(i64),
    Half(u16),
    Float(u32),
    Undef,
    Aggregate(Vec<u32>),
}

/// LLVM binary opcodes (the same codes serve the float forms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bin {
    Add = 0,
    Sub = 1,
    Mul = 2,
    UDiv = 3,
    SDiv = 4,
    URem = 5,
    Shl = 7,
    LShr = 8,
    AShr = 9,
    And = 10,
    Or = 11,
    Xor = 12,
}

/// `atomicrmw` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rmw {
    Xchg = 0,
    Add = 1,
    Sub = 2,
    And = 3,
    Or = 5,
    Xor = 6,
    Max = 7,
    Min = 8,
    UMax = 9,
    UMin = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cast {
    Trunc = 0,
    ZExt = 1,
    SExt = 2,
    FpToUi = 3,
    FpToSi = 4,
    UiToFp = 5,
    SiToFp = 6,
    FpTrunc = 7,
    FpExt = 8,
    Bitcast = 11,
}

/// Compare predicates: floats 0-15, integers 32-41.
pub(crate) mod pred {
    // FALSE and TRUE are not emitted: WARP removes its device on them (and
    // DXC folds them away), so constant compares lower as constants.
    #[allow(dead_code)]
    pub const FALSE: u8 = 0;
    pub const OEQ: u8 = 1;
    pub const OGT: u8 = 2;
    pub const OGE: u8 = 3;
    pub const OLT: u8 = 4;
    pub const OLE: u8 = 5;
    // Not emitted: the AMD D3D12 driver treats it as UNE, so `v_cmp_lg`
    // lowers as OLT | OGT instead.
    #[allow(dead_code)]
    pub const ONE: u8 = 6;
    pub const ORD: u8 = 7;
    pub const UNO: u8 = 8;
    pub const UEQ: u8 = 9;
    pub const UGT: u8 = 10;
    pub const UGE: u8 = 11;
    pub const ULT: u8 = 12;
    pub const ULE: u8 = 13;
    pub const UNE: u8 = 14;
    #[allow(dead_code)]
    pub const TRUE: u8 = 15;
    pub const EQ: u8 = 32;
    pub const NE: u8 = 33;
    pub const IUGT: u8 = 34;
    pub const IUGE: u8 = 35;
    pub const IULT: u8 = 36;
    pub const IULE: u8 = 37;
    pub const SGT: u8 = 38;
    pub const SGE: u8 = 39;
    pub const SLT: u8 = 40;
    pub const SLE: u8 = 41;
}

#[derive(Debug, Clone)]
enum Op {
    Bin(Bin, V, V),
    Cast(Cast, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    /// Filled in later: (value, block).
    Phi(Vec<(V, usize)>),
    /// `getelementptr` over the pointee type, from a pointer.
    Gep(Ty, V, Vec<V>),
    Load(V),
    /// Pointer, value.
    Store(V, V),
    AtomicRmw(Rmw, V, V),
    /// Pointer, expected, new; returns `{i32, i1}`.
    CmpXchg(V, V, V),
}

#[derive(Debug, Clone)]
struct Inst {
    ty: Ty,
    op: Op,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Term {
    Br(usize),
    CondBr(V, usize, usize),
    Ret,
}

#[derive(Debug, Clone, Default)]
struct Block {
    phis: Vec<u32>,
    body: Vec<u32>,
    term: Option<Term>,
}

/// Function attributes of a `dx.op` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attr {
    ReadNone = 1,
    NoUnwind = 2,
    ReadOnly = 3,
    /// Barriers.
    NoDuplicate = 4,
}

struct Func {
    name: String,
    ty: Ty,
    attr: Option<Attr>,
    body: bool,
}

/// A metadata node operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Md(u32);

enum MdDef {
    Str(String),
    Value(Ty, V),
    Node(Vec<Option<Md>>),
}

#[derive(Default)]
pub(crate) struct Module {
    types: Vec<TypeDef>,
    type_ids: FxHashMap<TypeDef, u32>,
    /// Cached primitive type ids, populated on first insertion so `types` order
    /// is unchanged while hot queries (`i32`, `bool`, `void`, `f32`) avoid hashing.
    ty_void: Option<Ty>,
    ty_i1: Option<Ty>,
    ty_i8: Option<Ty>,
    ty_i16: Option<Ty>,
    ty_i32: Option<Ty>,
    ty_half: Option<Ty>,
    ty_f32: Option<Ty>,
    consts: Vec<(Ty, Const)>,
    const_ids: FxHashMap<(Ty, Const), u32>,
    globals: Vec<Global>,
    funcs: Vec<Func>,
    func_ids: FxHashMap<String, u32>,
    insts: Vec<Inst>,
    blocks: Vec<Block>,
    mds: Vec<MdDef>,
    named: Vec<(String, Vec<Md>)>,
    fast_fp: bool,
    /// Output signature IDs whose arithmetic must stay strictly IEEE-exact
    /// (`SV_Position`, `SV_Depth*`, `SV_ClipDistance`, `SV_CullDistance`).
    strict_outputs: Vec<u32>,
    /// Individual instructions pinned strictly IEEE-exact (skipping `FMad`
    /// contraction and LLVM `fast` flags without pulling their backward cone
    /// into strict mode), used by `LARP_FMA_SPLIT`.
    pinned_strict: FxHashSet<u32>,
    /// Allows contracting single-use same-block non-strict `fmul + fadd` into
    /// `dx.op.tertiary.f32(FMad)` during optimisation (only when `fast_fp` is on).
    allow_fmad_contract: bool,
    /// Pixel blocks where the lowerer proved the quad executes together.
    whole_quad: HashSet<usize>,
    /// Preserves `dx.op.waveReadLaneFirst.i32` feeding `createHandleFromHeap`
    /// (directly or via `umin` clamp) in pixel shaders on Windows AMD (`#151`/`#636`).
    preserve_heap_first_lane: bool,
    /// Keeps the non-uniform mark of every `dx.op.createHandleFromHeap` where
    /// [`Module::optimise`] would clear it for a wave-uniform index (`fold_uniform_wave_reads`).
    /// Used on Windows AMD RDNA 2/3 (`larp-amd` #1077..#1092); left off on RDNA 4 so RX 9000
    /// keeps full uniform-handle scalarization performance.
    keep_non_uniform: bool,
    /// Explicit DXIL `[WaveSize(N)]` metadata declared for this shader (`None` if untagged).
    wave_size: Option<u32>,
    /// True when a compute shader's thread-group size is `< 32` or not a multiple of 32,
    /// so cooperative 32-lane wave scans (`iter_k += 32`) cannot assume all 32 lanes are active.
    partial_wave32_group: bool,
    /// True when the module emits SM 6.2 native 16-bit (`half` / `i16`) instructions,
    /// switching `target datalayout` to `i8:8-i16:16-...-f16:16`.
    native_low_precision: bool,
    /// `dx.op.legacyF16ToF32` instructions emitted for FP16 render-target export clamping
    /// (`LARP_FP16_EXPORT_CLAMP`) that `opt::widened_half_source` must never fold away.
    preserve_half_exports: FxHashSet<u32>,
}

/// How many instructions deep the f32 value-range analyses look
/// ([`Module::is_provably_finite_f32`] and its kin).
const RANGE_DEPTH: u32 = 6;
/// The least lower bound that makes a value non-zero: far above the least normal (~1.2e-38),
/// so the value never flushes.
const NONZERO_LO: f64 = 1e-30;
/// Arithmetic bounds give up above this, far below `f32::MAX` (~3.4e38), so a sum or a
/// product of two bounded values cannot round to infinity.
const MAX_ARITH_BOUND: f64 = 1e35;
/// Relative slack per step: `fadd` and `fmul` round correctly (2^-24), and D3D holds `fdiv`
/// (2.5 ulp), `sqrt`, `rsqrt`, `exp` and `log` to about 2^-21; 1e-6 is above all of them.
const ROUND_UP: f64 = 1.0 + 1e-6;
const ROUND_DOWN: f64 = 1.0 - 1e-6;
/// D3D bounds `sin` and `cos` to an absolute error of 0.0008 for inputs within ±100π only.
const TRIG_DOMAIN: f64 = 100.0 * std::f64::consts::PI;
const TRIG_BOUND: f64 = 1.001;
/// An absolute slack on `log2` (D3D bounds its absolute error near 1).
const LOG_PAD: f64 = 1e-3;
/// D3D bounds a division's error only for divisors of magnitude up to 2^126.
const DIV_MAX_DIVISOR: f64 = 8.507_059_173_023_462e37;

/// The least `f32` at least `m` (a bound on a finite `f32`'s size), and at most `f32::MAX`,
/// which bounds every finite `f32` anyway: never +Inf.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn f32_bound(m: f64) -> f32 {
    if m >= f64::from(f32::MAX) {
        return f32::MAX;
    }
    let r = m as f32;
    if f64::from(r) < m { r.next_up() } else { r }
}

impl Module {
    fn ty(&mut self, def: TypeDef) -> Ty {
        if let Some(&t) = self.type_ids.get(&def) {
            return Ty(t);
        }
        let t = Ty(self.types.len() as u32);
        match def {
            TypeDef::Void => self.ty_void = Some(t),
            TypeDef::Int(1) => self.ty_i1 = Some(t),
            TypeDef::Int(8) => self.ty_i8 = Some(t),
            TypeDef::Int(16) => self.ty_i16 = Some(t),
            TypeDef::Int(32) => self.ty_i32 = Some(t),
            TypeDef::Half => self.ty_half = Some(t),
            TypeDef::Float => self.ty_f32 = Some(t),
            _ => {}
        }
        self.types.push(def.clone());
        self.type_ids.insert(def, t.0);
        t
    }

    pub fn void(&mut self) -> Ty {
        if let Some(t) = self.ty_void {
            return t;
        }
        self.ty(TypeDef::Void)
    }
    pub fn int(&mut self, bits: u32) -> Ty {
        match bits {
            1 => {
                if let Some(t) = self.ty_i1 {
                    return t;
                }
            }
            8 => {
                if let Some(t) = self.ty_i8 {
                    return t;
                }
            }
            16 => {
                if let Some(t) = self.ty_i16 {
                    return t;
                }
            }
            32 => {
                if let Some(t) = self.ty_i32 {
                    return t;
                }
            }
            _ => {}
        }
        self.ty(TypeDef::Int(bits))
    }
    pub fn half(&mut self) -> Ty {
        if let Some(t) = self.ty_half {
            return t;
        }
        self.ty(TypeDef::Half)
    }
    pub fn float(&mut self) -> Ty {
        if let Some(t) = self.ty_f32 {
            return t;
        }
        self.ty(TypeDef::Float)
    }
    pub fn double(&mut self) -> Ty {
        self.ty(TypeDef::Double)
    }
    pub fn ptr(&mut self, to: Ty) -> Ty {
        self.ty(TypeDef::Ptr(to, 0))
    }
    pub fn ptr_in(&mut self, to: Ty, space: u32) -> Ty {
        self.ty(TypeDef::Ptr(to, space))
    }
    pub fn array(&mut self, n: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Array(n, of))
    }
    pub fn named_struct(&mut self, name: &str, fields: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Struct(Some(name.into()), fields))
    }
    pub fn func_ty(&mut self, ret: Ty, params: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Func(ret, params))
    }

    fn is_void(&self, t: Ty) -> bool {
        self.types[t.0 as usize] == TypeDef::Void
    }

    fn constant(&mut self, ty: Ty, c: Const) -> V {
        let key = (ty, c);
        if let Some(&i) = self.const_ids.get(&key) {
            return V::Const(i);
        }
        let i = self.consts.len() as u32;
        self.consts.push(key.clone());
        self.const_ids.insert(key, i);
        V::Const(i)
    }

    pub fn int_const(&mut self, ty: Ty, v: i64) -> V {
        self.constant(ty, Const::Int(v))
    }
    pub fn i32(&mut self, v: u32) -> V {
        let t = self.int(32);
        self.int_const(t, i64::from(v as i32))
    }
    pub fn i8(&mut self, v: u8) -> V {
        let t = self.int(8);
        self.int_const(t, i64::from(v as i8))
    }
    pub fn i16(&mut self, v: u16) -> V {
        let t = self.int(16);
        self.int_const(t, i64::from(v as i16))
    }
    pub fn bool(&mut self, v: bool) -> V {
        let t = self.int(1);
        self.int_const(t, -i64::from(v))
    }
    pub fn f16(&mut self, bits: u16) -> V {
        let t = self.half();
        self.constant(t, Const::Half(bits))
    }
    pub fn f32(&mut self, bits: u32) -> V {
        let t = self.float();
        self.constant(t, Const::Float(bits))
    }
    pub fn undef(&mut self, ty: Ty) -> V {
        self.constant(ty, Const::Undef)
    }
    /// A constant struct or array of constants.
    pub fn aggregate(&mut self, ty: Ty, fields: &[V]) -> V {
        let ids = fields
            .iter()
            .map(|f| match f {
                V::Const(i) => *i,
                _ => panic!("aggregate of a non-constant"),
            })
            .collect();
        self.constant(ty, Const::Aggregate(ids))
    }

    /// The value of an integer constant; `None` for anything else.
    pub fn int_value(&self, v: V) -> Option<i64> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Int(x) => Some(x),
                _ => None,
            },
            _ => None,
        }
    }

    /// Extracts the `u32` value of a 32-bit integer constant `v`.
    pub(crate) fn i32_k(&self, v: V) -> Option<u32> {
        match v {
            V::Const(i) => {
                let (ty, c) = &self.consts[i as usize];
                match (&self.types[ty.0 as usize], c) {
                    (TypeDef::Int(32), Const::Int(x)) => Some(*x as u32),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Returns true if `h` is an annotated descriptor-heap handle
    /// (`dx.op.annotateHandle(dx.op.createHandleFromHeap(...))`), as opposed to
    /// an unbounded root descriptor (`dx.op.createHandleFromBinding`).
    pub(crate) fn is_heap_handle(&self, h: V) -> bool {
        let V::Inst(a) = h else { return false };
        let Op::Call(af, aargs) = &self.insts[a as usize].op else {
            return false;
        };
        if self.funcs[*af as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Inst(c)) = aargs.get(1) else {
            return false;
        };
        let Op::Call(cf, _) = &self.insts[c as usize].op else {
            return false;
        };
        self.funcs[*cf as usize].name == "dx.op.createHandleFromHeap"
    }

    /// The raw 16-bit payload of an f16 constant; `None` for anything else.
    pub fn f16_bits_value(&self, v: V) -> Option<u16> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Half(bits) => Some(bits),
                _ => None,
            },
            _ => None,
        }
    }

    /// The value of an f32 constant; `None` for anything else.
    pub fn f32_value(&self, v: V) -> Option<f32> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Float(bits) => Some(f32::from_bits(bits)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether integer value `v` is provably a multiple of 16.
    pub fn is_aligned_16(&self, v: V) -> bool {
        fn const_u32(m: &Module, v: V, depth: u8) -> Option<u32> {
            if depth == 0 {
                return None;
            }
            if let Some(x) = m.int_value(v) {
                return Some(x as u32);
            }
            let V::Inst(i) = v else {
                return None;
            };
            match m.insts[i as usize].op {
                Op::Bin(Bin::And, a, b) => {
                    Some(const_u32(m, a, depth - 1)? & const_u32(m, b, depth - 1)?)
                }
                _ => None,
            }
        }
        fn check(m: &Module, v: V, depth: u8) -> bool {
            if depth == 0 {
                return false;
            }
            if let Some(x) = m.int_value(v) {
                return (x & 15) == 0;
            }
            let V::Inst(i) = v else {
                return false;
            };
            match m.insts[i as usize].op {
                Op::Bin(Bin::Shl, _, s) => {
                    const_u32(m, s, 4).is_some_and(|n| (4..32).contains(&n))
                }
                Op::Bin(Bin::Mul, a, b) | Op::Bin(Bin::And, a, b) => {
                    check(m, a, depth - 1) || check(m, b, depth - 1)
                }
                Op::Bin(Bin::Add | Bin::Sub | Bin::Or, a, b) => {
                    check(m, a, depth - 1) && check(m, b, depth - 1)
                }
                Op::Select(_, t, f) => check(m, t, depth - 1) && check(m, f, depth - 1),
                _ => false,
            }
        }
        check(self, v, 8)
    }

    /// The value of an f32 constant (unwrapping `bitcast` from `i32`); `None` for anything else.
    pub fn float_k(&self, mut v: V) -> Option<f32> {
        loop {
            match v {
                V::Const(i) => {
                    return match self.consts[i as usize].1 {
                        Const::Float(bits) => Some(f32::from_bits(bits)),
                        Const::Int(bits)
                            if matches!(self.types[self.consts[i as usize].0.0 as usize], TypeDef::Int(32)) =>
                        {
                            Some(f32::from_bits(bits as u32))
                        }
                        _ => None,
                    };
                }
                V::Inst(i) => match self.insts[i as usize].op {
                    Op::Cast(Cast::Bitcast, inner) => v = inner,
                    _ => return None,
                },
                _ => return None,
            }
        }
    }

    /// Sound upper bound on the unsigned 32-bit value of `v` (never
    /// underestimates; returns `u32::MAX` when unknown or `depth == 0`).
    pub fn known_u32_max(&self, v: V, depth: u32) -> u32 {
        let mut visiting = Vec::new();
        self.known_u32_max_inner(v, depth, &mut visiting)
    }

    fn known_u32_max_inner(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> u32 {
        if let Some((bits, k)) = self.int_k(v) {
            return if bits <= 32 { k as u32 } else { u32::MAX };
        }
        if depth == 0 {
            return u32::MAX;
        }
        let V::Inst(idx) = v else {
            return u32::MAX;
        };
        let TypeDef::Int(bits) = self.types[self.insts[idx as usize].ty.0 as usize] else {
            return u32::MAX;
        };
        if bits > 32 {
            return u32::MAX;
        }
        let type_max = if bits < 32 { (1u32 << bits) - 1 } else { u32::MAX };
        let next = depth - 1;
        let bound = match &self.insts[idx as usize].op {
            Op::Cast(Cast::ZExt, x) => match self.types[self.type_of(*x).0 as usize] {
                TypeDef::Int(b) if b < 32 => {
                    let bits_max = (1u32 << b) - 1;
                    self.known_u32_max_inner(*x, next, visiting).min(bits_max)
                }
                TypeDef::Int(32) => self.known_u32_max_inner(*x, next, visiting),
                _ => type_max,
            },
            Op::Cast(Cast::Trunc, x) => self.known_u32_max_inner(*x, next, visiting),
            Op::Bin(Bin::And, x, y) => self
                .known_u32_max_inner(*x, next, visiting)
                .min(self.known_u32_max_inner(*y, next, visiting)),
            Op::Bin(Bin::LShr, x, y) => match self.int_k(*y) {
                Some((_, s)) if s < u64::from(bits) => {
                    self.known_u32_max_inner(*x, next, visiting).min(type_max) >> (s as u32)
                }
                Some(_) => type_max,
                None => self.known_u32_max_inner(*x, next, visiting),
            },
            Op::Bin(Bin::Shl, x, y) => match self.int_k(*y) {
                Some((_, s)) if s < u64::from(bits) => {
                    let shifted = u64::from(self.known_u32_max_inner(*x, next, visiting)) << s;
                    if shifted <= u64::from(type_max) {
                        shifted as u32
                    } else {
                        type_max & !((1u32 << (s as u32)) - 1)
                    }
                }
                _ => type_max,
            },
            Op::Bin(Bin::Add, x, y) => {
                let sum = u64::from(self.known_u32_max_inner(*x, next, visiting))
                    + u64::from(self.known_u32_max_inner(*y, next, visiting));
                if sum <= u64::from(type_max) {
                    sum as u32
                } else {
                    type_max
                }
            }
            Op::Bin(Bin::Sub, x, y) => {
                if self.int_k(*y).is_some_and(|(_, k)| k == 0) {
                    self.known_u32_max_inner(*x, next, visiting)
                } else if self.int_k(*y).is_some_and(|(_, k)| k == 1)
                    && let V::Inst(sx) = *x
                    && let Op::Bin(Bin::Shl, one, w) = self.insts[sx as usize].op
                    && self.int_k(one).is_some_and(|(_, k)| k == 1)
                {
                    let mw = self.known_u32_max_inner(w, next, visiting);
                    if mw < bits {
                        (1u32 << mw) - 1
                    } else {
                        type_max
                    }
                } else {
                    type_max
                }
            }
            Op::Bin(Bin::Mul, x, y) => {
                let prod = u64::from(self.known_u32_max_inner(*x, next, visiting))
                    * u64::from(self.known_u32_max_inner(*y, next, visiting));
                if prod <= u64::from(type_max) {
                    prod as u32
                } else {
                    type_max
                }
            }
            Op::Bin(Bin::Or, x, y) => {
                let ma = self.known_u32_max_inner(*x, next, visiting);
                let mb = self.known_u32_max_inner(*y, next, visiting);
                if ma == 0 {
                    mb
                } else if mb == 0 {
                    ma
                } else {
                    u32::MAX >> (ma | mb).leading_zeros()
                }
            }
            Op::Bin(Bin::UDiv, x, y) => match self.int_k(*y) {
                Some((_, d)) if d > 0 && d <= u64::from(type_max) => {
                    self.known_u32_max_inner(*x, next, visiting) / (d as u32)
                }
                _ => type_max,
            },
            Op::Bin(Bin::URem, _, y) => match self.int_k(*y) {
                Some((_, d)) if d > 0 && d <= u64::from(type_max) => (d as u32) - 1,
                _ => type_max,
            },
            Op::Select(cond, x, y) => {
                if let Some((1, k)) = self.int_k(*cond) {
                    if k != 0 {
                        self.known_u32_max_inner(*x, next, visiting)
                    } else {
                        self.known_u32_max_inner(*y, next, visiting)
                    }
                } else if let V::Inst(ci) = *cond
                    && let Op::Cmp(p, ca, cb) = self.insts[ci as usize].op
                    && let Some((cb_bits, k)) = self.int_k(cb)
                    && cb_bits <= 32
                    && matches!(self.types[self.type_of(ca).0 as usize], TypeDef::Int(ab) if ab <= 32)
                    && self.known_u32_max_inner(ca, next, visiting) < k as u32
                {
                    match p {
                        pred::IUGE => self.known_u32_max_inner(*y, next, visiting),
                        pred::IULT => self.known_u32_max_inner(*x, next, visiting),
                        _ => self
                            .known_u32_max_inner(*x, next, visiting)
                            .max(self.known_u32_max_inner(*y, next, visiting)),
                    }
                } else {
                    self.known_u32_max_inner(*x, next, visiting)
                        .max(self.known_u32_max_inner(*y, next, visiting))
                }
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&idx) {
                    return type_max;
                }
                visiting.push(idx);
                let mut best = 0u32;
                for &(val, _) in inc {
                    best = best.max(self.known_u32_max_inner(val, next, visiting));
                    if best >= type_max {
                        break;
                    }
                }
                visiting.pop();
                best
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                if name == "dx.op.binary.i32" && args.len() == 3 {
                    match self.int_value(args[0]) {
                        // UMin (40): min of both bounds.
                        Some(40) => self
                            .known_u32_max_inner(args[1], next, visiting)
                            .min(self.known_u32_max_inner(args[2], next, visiting)),
                        // UMax (39): max of both bounds.
                        Some(39) => self
                            .known_u32_max_inner(args[1], next, visiting)
                            .max(self.known_u32_max_inner(args[2], next, visiting)),
                        _ => type_max,
                    }
                } else if name == "dx.op.tertiary.i32"
                    && args.len() == 4
                    && self.int_value(args[0]) == Some(52)
                {
                    // Ubfe (52): unsigned bitfield extract (width masked to 5 bits, 0..=31).
                    // Ibfe (51) is signed and can sign-extend negative values up to u32::MAX.
                    match self.int_k(args[1]) {
                        Some((_, w)) => {
                            let w = (w as u32) & 31;
                            (1u32 << w) - 1
                        }
                        None => type_max,
                    }
                } else if ((name == "dx.op.flattenedThreadIdInGroup.i32"
                    || name == "dx.op.flattenedThreadIdInGroup")
                    && args.first().and_then(|&a| self.int_value(a)) == Some(96))
                    || ((name == "dx.op.threadIdInGroup.i32" || name == "dx.op.threadIdInGroup")
                        && args.first().and_then(|&a| self.int_value(a)) == Some(95))
                {
                    1023
                } else if name == "dx.op.waveGetLaneIndex"
                    && args.first().and_then(|&a| self.int_value(a)) == Some(111)
                {
                    127
                } else if name == "dx.op.unaryBits.i32"
                    && args.len() == 2
                    && self.int_value(args[0]) == Some(31)
                {
                    // Countbits (31): popcount of a 32-bit integer is in 0..=32.
                    32
                } else {
                    type_max
                }
            }
            _ => type_max,
        };
        bound.min(type_max)
    }

    /// Provable power-of-2 byte alignment of an integer value `v`, capped at 16
    /// (returns one of `1, 2, 4, 8, 16`).
    ///
    /// Uses a monotone greatest-fixed-point worklist (`top = 16`, `meet = min`)
    /// over the local dependency cone up to `depth`, so loop induction `Op::Phi`
    /// nodes (e.g. `phi(base16, add(phi, 16))`) retain their true alignment
    /// instead of collapsing to `1`.
    pub(crate) fn known_align(&self, v: V, depth: u32) -> u32 {
        const MAX_NODES: usize = 256;
        let const_align = |k: u64| -> u32 {
            if k == 0 {
                16
            } else {
                1u32 << k.trailing_zeros().min(4)
            }
        };
        if let Some((_, k)) = self.int_k(v) {
            return const_align(k);
        }
        if depth == 0 {
            return 1;
        }
        let V::Inst(root_idx) = v else {
            return 1;
        };

        let push_children = |idx: u32, out: &mut Vec<u32>| match &self.insts[idx as usize].op {
            Op::Bin(Bin::Shl, x, _) => {
                if let V::Inst(c) = *x {
                    out.push(c);
                }
            }
            Op::Bin(Bin::And | Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Mul, x, y)
            | Op::Select(_, x, y) => {
                if let V::Inst(c) = *x {
                    out.push(c);
                }
                if let V::Inst(c) = *y {
                    out.push(c);
                }
            }
            Op::Cast(Cast::ZExt | Cast::SExt, x) => {
                if let V::Inst(c) = *x {
                    out.push(c);
                }
            }
            Op::Phi(inc) => {
                for &(val, _) in inc {
                    if let V::Inst(c) = val {
                        out.push(c);
                    }
                }
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                if name == "dx.op.binary.i32"
                    && args.len() == 3
                    && matches!(self.int_value(args[0]), Some(37..=40))
                {
                    if let V::Inst(c) = args[1] {
                        out.push(c);
                    }
                    if let V::Inst(c) = args[2] {
                        out.push(c);
                    }
                } else if name == "dx.op.tertiary.i32"
                    && args.len() == 4
                    && matches!(self.int_value(args[0]), Some(48 | 49))
                {
                    for &a in &args[1..4] {
                        if let V::Inst(c) = a {
                            out.push(c);
                        }
                    }
                }
            }
            _ => {}
        };

        let mut nodes: Vec<u32> = Vec::with_capacity(16);
        let mut dists: Vec<u32> = Vec::with_capacity(16);
        let mut node_pos: FxHashMap<u32, usize> = FxHashMap::default();
        nodes.push(root_idx);
        dists.push(0);
        node_pos.insert(root_idx, 0);

        let mut children_buf: Vec<u32> = Vec::with_capacity(8);
        let mut head = 0usize;
        while head < nodes.len() {
            let idx = nodes[head];
            let d = dists[head];
            head += 1;
            if d + 1 >= depth {
                continue;
            }
            children_buf.clear();
            push_children(idx, &mut children_buf);
            for &c in &children_buf {
                if node_pos.contains_key(&c) || nodes.len() >= MAX_NODES {
                    continue;
                }
                let pos = nodes.len();
                node_pos.insert(c, pos);
                nodes.push(c);
                dists.push(d + 1);
            }
        }

        let mut users: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
        for (pos, &idx) in nodes.iter().enumerate() {
            children_buf.clear();
            push_children(idx, &mut children_buf);
            for &c in &children_buf {
                if let Some(&cpos) = node_pos.get(&c) {
                    users[cpos].push(pos);
                }
            }
        }

        let mut align = vec![16u32; nodes.len()];
        let mut work: Vec<usize> = (0..nodes.len()).collect();
        let mut in_work = vec![true; nodes.len()];

        while let Some(pos) = work.pop() {
            in_work[pos] = false;
            let idx = nodes[pos];
            let val_of = |operand: V| -> u32 {
                if let Some((_, k)) = self.int_k(operand) {
                    return const_align(k);
                }
                if let V::Inst(c) = operand
                    && let Some(&cpos) = node_pos.get(&c)
                {
                    return align[cpos];
                }
                1
            };
            let new_val = match &self.insts[idx as usize].op {
                Op::Bin(Bin::Shl, x, y) => match self.int_k(*y) {
                    Some((_, s)) => (val_of(*x) << (s.min(4) as u32)).min(16),
                    None => val_of(*x),
                },
                Op::Bin(Bin::And, x, y) => val_of(*x).max(val_of(*y)),
                Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, x, y) => {
                    val_of(*x).min(val_of(*y))
                }
                Op::Bin(Bin::Mul, x, y) => val_of(*x).saturating_mul(val_of(*y)).min(16),
                Op::Select(_, x, y) => val_of(*x).min(val_of(*y)),
                Op::Cast(Cast::ZExt | Cast::SExt, x) => val_of(*x),
                Op::Phi(inc) => {
                    if inc.is_empty() || inc.iter().all(|&(val, _)| val == V::Inst(idx)) {
                        1
                    } else {
                        inc.iter().fold(16u32, |acc, &(val, _)| acc.min(val_of(val)))
                    }
                }
                Op::Call(f, args) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    if name == "dx.op.binary.i32"
                        && args.len() == 3
                        && matches!(self.int_value(args[0]), Some(37..=40))
                    {
                        val_of(args[1]).min(val_of(args[2]))
                    } else if name == "dx.op.tertiary.i32"
                        && args.len() == 4
                        && matches!(self.int_value(args[0]), Some(48 | 49))
                    {
                        val_of(args[1])
                            .saturating_mul(val_of(args[2]))
                            .min(16)
                            .min(val_of(args[3]))
                    } else {
                        1
                    }
                }
                _ => 1,
            };
            if new_val < align[pos] {
                align[pos] = new_val;
                for &u in &users[pos] {
                    if !in_work[u] {
                        in_work[u] = true;
                        work.push(u);
                    }
                }
            }
        }
        align[0]
    }

    // ---- f32 value ranges ----
    //
    // Sound facts about an `f32` value for every input, used by the bit-exact folds in
    // `opt.rs` and `lower.rs`. DXIL's default `fp32` denormal mode lets the host flush
    // denormals or keep them, so nothing here leans on either: a value proven non-zero is
    // never a denormal, and a positive lower bound below the least normal counts as 0.
    // Bounds on approximate operations (`fdiv`, `sqrt`, `rsqrt`, `exp`, `log`, `sin`, `cos`)
    // use the D3D precision rules, padded.

    /// Whether `v`, an `f32`, is never ±0, a denormal, ±Inf or NaN: a test `v == 0` is false
    /// whether denormals flush or not.
    pub fn is_provably_nonzero_finite_f32(&self, v: V) -> bool {
        self.nonzero_f32(v, 4)
    }

    /// Whether `v`, an `f32`, is never ±Inf or NaN.
    pub fn is_provably_finite_f32(&self, v: V) -> bool {
        self.f32_abs(v, RANGE_DEPTH, &mut Vec::new()).is_some()
    }

    /// Whether `v`, an `f32`, is never negative, -0, NaN or a denormal: +0, a positive
    /// normal, or +Inf. A test `v == 0` is then true exactly for +0, whether denormals flush
    /// or not.
    pub fn is_provably_nonneg_f32(&self, v: V) -> bool {
        self.nonneg_f32(v, RANGE_DEPTH)
    }

    /// An upper bound on `|v|` (rounded up to an `f32`, and at most `f32::MAX`, which bounds
    /// every finite `f32`) where `v`, an `f32`, is provably finite; `None` otherwise.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn max_abs_f32(&self, v: V) -> Option<f32> {
        Some(f32_bound(self.f32_abs(v, RANGE_DEPTH, &mut Vec::new())?))
    }

    /// A `dx.op` call's name, opcode and operands after the opcode.
    fn dx_call(&self, i: u32) -> Option<(&str, i64, &[V])> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        let (code, rest) = args.split_first()?;
        Some((
            self.funcs[*f as usize].name.as_str(),
            self.int_value(*code)?,
            rest,
        ))
    }

    /// The `f32` behind `inner`, the operand of a bitcast to `f32`: itself if it is one, or
    /// the `f32` an `i32` was bitcast from.
    fn float_source(&self, inner: V) -> Option<V> {
        if self.types[self.type_of(inner).0 as usize] == TypeDef::Float {
            return Some(inner);
        }
        if let V::Inst(j) = inner
            && let Op::Cast(Cast::Bitcast, f) = self.insts[j as usize].op
            && self.types[self.type_of(f).0 as usize] == TypeDef::Float
        {
            return Some(f);
        }
        None
    }

    /// The instruction behind `v` if it is an `f32` one, with the depth left below it.
    fn f32_inst(&self, v: V, depth: u32) -> Option<(u32, u32)> {
        let V::Inst(i) = v else { return None };
        let next = depth.checked_sub(1)?;
        (self.types[self.insts[i as usize].ty.0 as usize] == TypeDef::Float).then_some((i, next))
    }

    /// [`Module::is_provably_nonzero_finite_f32`]: a normal constant, a select of two, a
    /// negation (`±0 - x`, exact) or `fabs` of one, or else a finite value at least
    /// [`NONZERO_LO`].
    fn nonzero_f32(&self, v: V, depth: u32) -> bool {
        if self.float_k(v).is_some_and(f32::is_normal) {
            return true;
        }
        if let Some((i, next)) = self.f32_inst(v, depth) {
            match self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, inner) => {
                    if let Some(f) = self.float_source(inner) {
                        return self.nonzero_f32(f, next);
                    }
                }
                Op::Select(_, x, y) => {
                    return self.nonzero_f32(x, next) && self.nonzero_f32(y, next);
                }
                Op::Bin(Bin::Sub, a, b) if self.float_k(a).is_some_and(|k| k == 0.0) => {
                    return self.nonzero_f32(b, next);
                }
                Op::Call(..) => {
                    if let Some(("dx.op.unary.f32", 6, &[x])) = self.dx_call(i) {
                        return self.nonzero_f32(x, next);
                    }
                }
                _ => {}
            }
        }
        self.f32_lo(v, RANGE_DEPTH, &mut Vec::new())
            .is_some_and(|lo| lo >= NONZERO_LO)
            && self.f32_abs(v, RANGE_DEPTH, &mut Vec::new()).is_some()
    }

    fn nonneg_f32(&self, v: V, depth: u32) -> bool {
        if let Some(k) = self.float_k(v) {
            return !k.is_nan() && k.is_sign_positive() && !k.is_subnormal();
        }
        let Some((i, next)) = self.f32_inst(v, depth) else {
            return false;
        };
        let integer = |x: V| {
            matches!(x, V::Inst(j)
                if matches!(self.insts[j as usize].op, Op::Cast(Cast::UiToFp | Cast::SiToFp, _)))
        };
        match self.insts[i as usize].op {
            // An integer: +0 or at least 1.
            Op::Cast(Cast::UiToFp, _) => true,
            Op::Cast(Cast::Bitcast, inner) => self
                .float_source(inner)
                .is_some_and(|f| self.nonneg_f32(f, next)),
            Op::Select(_, x, y) => self.nonneg_f32(x, next) && self.nonneg_f32(y, next),
            // `fabs` clears the sign; of a value that is never a denormal or NaN.
            Op::Call(..) => matches!(
                self.dx_call(i),
                Some(("dx.op.unary.f32", 6, &[x]))
                    if integer(x) || self.nonneg_f32(x, next) || self.nonzero_f32(x, next)
            ),
            _ => false,
        }
    }

    /// A sound upper bound on `|v|` where `v`, an `f32`, is provably never ±Inf or NaN; at
    /// most [`MAX_ARITH_BOUND`] for arithmetic, so a sum or product of two bounded values
    /// cannot round to infinity. A loop's phi (met again in `visiting`) is not bounded.
    fn f32_abs(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| f64::from(k).abs());
        }
        let (idx, next) = self.f32_inst(v, depth)?;
        let bounded = |b: f64| (b.is_finite() && b <= MAX_ARITH_BOUND).then_some(b);
        match &self.insts[idx as usize].op {
            Op::Cast(Cast::UiToFp, x) => match self.types[self.type_of(*x).0 as usize] {
                // Rounding to f32 keeps the order, so the rounded bound bounds the rounded value.
                TypeDef::Int(32) => Some(f64::from(self.known_u32_max(*x, 4) as f32)),
                TypeDef::Int(b) if b < 32 => Some(f64::from(((1u64 << b) - 1) as f32)),
                TypeDef::Int(b) if b <= 64 => Some(u64::MAX as f64),
                _ => None,
            },
            Op::Cast(Cast::SiToFp, x) => match self.types[self.type_of(*x).0 as usize] {
                TypeDef::Int(b) if b <= 32 => Some(2f64.powi(31)),
                TypeDef::Int(b) if b <= 64 => Some(2f64.powi(63)),
                _ => None,
            },
            Op::Cast(Cast::Bitcast, inner) => {
                let f = self.float_source(*inner)?;
                self.f32_abs(f, next, visiting)
            }
            Op::Select(_, x, y) => {
                let mx = self.f32_abs(*x, next, visiting)?;
                Some(mx.max(self.f32_abs(*y, next, visiting)?))
            }
            Op::Bin(op @ (Bin::Add | Bin::Sub), a, b) => {
                if *op == Bin::Sub && self.float_k(*a).is_some_and(|k| k == 0.0) {
                    return self.f32_abs(*b, next, visiting);
                }
                let ma = self.f32_abs(*a, next, visiting)?;
                let mb = self.f32_abs(*b, next, visiting)?;
                bounded((ma + mb) * ROUND_UP)
            }
            Op::Bin(Bin::Mul, a, b) => {
                let ma = self.f32_abs(*a, next, visiting)?;
                let mb = self.f32_abs(*b, next, visiting)?;
                bounded(ma * mb * ROUND_UP)
            }
            // `fdiv` (the float form of SDiv's code).
            Op::Bin(Bin::SDiv, num, den) => {
                let mn = self.f32_abs(*num, next, visiting)?;
                let (lo, hi) = match self.float_k(*den) {
                    Some(k) => (f64::from(k).abs(), f64::from(k).abs()),
                    None => (
                        self.f32_lo(*den, next, &mut Vec::new())?,
                        self.f32_abs(*den, next, visiting)?,
                    ),
                };
                if lo < NONZERO_LO || hi > DIV_MAX_DIVISOR {
                    return None;
                }
                bounded(mn / lo * ROUND_UP)
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&idx) {
                    return None;
                }
                visiting.push(idx);
                let mut best = Some(0.0f64);
                for &(val, _) in inc {
                    best = best
                        .zip(self.f32_abs(val, next, visiting))
                        .map(|(b, m)| b.max(m));
                    if best.is_none() {
                        break;
                    }
                }
                visiting.pop();
                best
            }
            Op::Call(..) => {
                let (name, code, args) = self.dx_call(idx)?;
                match (name, code, args) {
                    // saturate: [0, 1], NaN gives 0.
                    ("dx.op.unary.f32", 7, _) => Some(1.0),
                    // fabs.
                    ("dx.op.unary.f32", 6, &[x]) => self.f32_abs(x, next, visiting),
                    // cos, sin.
                    ("dx.op.unary.f32", 12 | 13, &[x]) => {
                        (self.f32_abs(x, next, visiting)? <= TRIG_DOMAIN).then_some(TRIG_BOUND)
                    }
                    // frc: [0, 1) for a finite value.
                    ("dx.op.unary.f32", 22, &[x]) => self.f32_abs(x, next, visiting).map(|_| 1.0),
                    // exp (2^x): finite below 2^117 (and 2^-Inf is 0).
                    ("dx.op.unary.f32", 21, &[x]) => {
                        let hi = self.f32_hi(x, next, &mut Vec::new())?;
                        if hi > 116.0 {
                            return None;
                        }
                        bounded(2f64.powf(hi.max(-150.0)) * ROUND_UP)
                    }
                    // log (log2): finite for 0 < lo <= x <= ma.
                    ("dx.op.unary.f32", 23, &[x]) => {
                        let ma = self.f32_abs(x, next, visiting)?;
                        let lo = self.f32_lo(x, next, &mut Vec::new())?;
                        if lo < NONZERO_LO || ma < lo {
                            return None;
                        }
                        bounded((lo.log2().abs().max(ma.log2().abs()) + LOG_PAD) * ROUND_UP)
                    }
                    // sqrt: finite for 0 <= x <= ma (sqrt(-0) is -0).
                    ("dx.op.unary.f32", 24, &[x]) => {
                        let ma = self.f32_abs(x, next, visiting)?;
                        if self.f32_lo(x, next, &mut Vec::new())? < 0.0 {
                            return None;
                        }
                        bounded(ma.sqrt() * ROUND_UP)
                    }
                    // rsqrt: finite for x >= lo > 0 (rsqrt(+Inf) is +0).
                    ("dx.op.unary.f32", 25, &[x]) => {
                        let lo = self.f32_lo(x, next, &mut Vec::new())?;
                        if lo < NONZERO_LO {
                            return None;
                        }
                        bounded(ROUND_UP / lo.sqrt())
                    }
                    // round_ne, round_ni, round_pi, round_z: at most 1 further from 0.
                    ("dx.op.unary.f32", 26..=29, &[x]) => {
                        self.f32_abs(x, next, visiting).map(|m| m + 1.0)
                    }
                    // max, min: finite where both are, or where one is and the other is
                    // bounded on the side the finite one does not cap (NaN gives the other).
                    ("dx.op.binary.f32", 35 | 36, &[a, b]) => {
                        let fa = self.f32_abs(a, next, visiting);
                        let fb = self.f32_abs(b, next, visiting);
                        match (fa, fb) {
                            (Some(ma), Some(mb)) => Some(ma.max(mb)),
                            (None, Some(m)) => {
                                self.minmax_reach(code, a, next, visiting).map(|u| m.max(u))
                            }
                            (Some(m), None) => {
                                self.minmax_reach(code, b, next, visiting).map(|u| m.max(u))
                            }
                            (None, None) => None,
                        }
                    }
                    // mad: a * b + c.
                    ("dx.op.tertiary.f32", 46, &[a, b, c]) => {
                        let ma = self.f32_abs(a, next, visiting)?;
                        let mb = self.f32_abs(b, next, visiting)?;
                        let mc = self.f32_abs(c, next, visiting)?;
                        bounded((ma * mb + mc) * ROUND_UP)
                    }
                    // dot2, dot3, dot4.
                    ("dx.op.dot2.f32", 54, _)
                    | ("dx.op.dot3.f32", 55, _)
                    | ("dx.op.dot4.f32", 56, _) => {
                        let n = (code - 52) as usize;
                        if args.len() != 2 * n {
                            return None;
                        }
                        let mut sum = 0.0f64;
                        for k in 0..n {
                            let ma = self.f32_abs(args[k], next, visiting)?;
                            let mb = self.f32_abs(args[n + k], next, visiting)?;
                            sum += ma * mb;
                        }
                        bounded(sum * ROUND_UP)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// For `max(x, y)` (`code` 35) or `min(x, y)` (36) with `y` finite: how far `x` reaches
    /// on the side `y` does not cap (up for max, down for min), as a magnitude, if finite.
    fn minmax_reach(&self, code: i64, x: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        let other = if code == 35 { 36 } else { 35 };
        if let V::Inst(j) = x
            && let Some(next) = depth.checked_sub(1)
            && let Some(("dx.op.binary.f32", c, &[p, q])) = self.dx_call(j)
            && c == other
            && let Some(m) = self
                .f32_abs(p, next, visiting)
                .or_else(|| self.f32_abs(q, next, visiting))
        {
            return Some(m);
        }
        if code == 35 {
            self.f32_hi(x, depth, &mut Vec::new()).map(f64::abs)
        } else {
            self.f32_lo(x, depth, &mut Vec::new()).map(f64::abs)
        }
    }

    /// A sound lower bound on `v`, an `f32` that is provably never NaN or -Inf (+Inf is
    /// allowed). A positive bound below the least normal is 0: such a value can flush.
    fn f32_lo(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        let lo = self.f32_lo_form(v, depth, visiting)?;
        Some(if lo > 0.0 && lo < f64::from(f32::MIN_POSITIVE) {
            0.0
        } else {
            lo
        })
    }

    fn f32_lo_form(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| f64::from(k));
        }
        let (idx, next) = self.f32_inst(v, depth)?;
        let finite = |v: V| self.f32_abs(v, next, &mut Vec::new()).is_some();
        match &self.insts[idx as usize].op {
            Op::Cast(Cast::UiToFp, _) => Some(0.0),
            Op::Cast(Cast::Bitcast, inner) => {
                let f = self.float_source(*inner)?;
                self.f32_lo(f, next, visiting)
            }
            Op::Select(_, x, y) => {
                let lx = self.f32_lo(*x, next, visiting)?;
                Some(lx.min(self.f32_lo(*y, next, visiting)?))
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&idx) {
                    return None;
                }
                visiting.push(idx);
                let mut best = Some(f64::INFINITY);
                for &(val, _) in inc {
                    best = best
                        .zip(self.f32_lo(val, next, visiting))
                        .map(|(b, l)| b.min(l));
                    if best.is_none() {
                        break;
                    }
                }
                visiting.pop();
                best.filter(|b| b.is_finite())
            }
            Op::Bin(Bin::Add, a, b) => {
                let la = self.f32_lo(*a, next, visiting)?;
                let lb = self.f32_lo(*b, next, visiting)?;
                let raw = la + lb;
                let lo = if la >= 0.0 && lb >= 0.0 {
                    // a + b >= a and >= b, rounding keeping the order.
                    (raw * ROUND_DOWN).max(la.max(lb))
                } else if raw >= 0.0 {
                    raw * ROUND_DOWN
                } else {
                    raw * ROUND_UP
                };
                (lo.is_finite() && lo >= -MAX_ARITH_BOUND).then_some(lo)
            }
            Op::Bin(Bin::Sub, a, b) => {
                let la = self.f32_lo(*a, next, visiting)?;
                let mb = self.f32_abs(*b, next, &mut Vec::new())?;
                let raw = la - mb;
                let lo = if raw >= 0.0 {
                    raw * ROUND_DOWN
                } else {
                    raw * ROUND_UP
                };
                (lo.is_finite() && lo >= -MAX_ARITH_BOUND).then_some(lo)
            }
            Op::Bin(Bin::Mul, a, b) => {
                if a == b && finite(*a) {
                    return Some(0.0);
                }
                let la = self.f32_lo(*a, next, visiting)?;
                let lb = self.f32_lo(*b, next, visiting)?;
                if la < 0.0 || lb < 0.0 {
                    return None;
                }
                // +Inf × 0 is NaN: either both are at least a normal, or both are finite.
                if !(la >= NONZERO_LO && lb >= NONZERO_LO) && !(finite(*a) && finite(*b)) {
                    return None;
                }
                let prod = la * lb;
                Some(if prod < 1e-35 { 0.0 } else { prod * ROUND_DOWN })
            }
            Op::Call(..) => {
                let (name, code, args) = self.dx_call(idx)?;
                match (name, code, args) {
                    // saturate; frc and fabs of a finite value.
                    ("dx.op.unary.f32", 7, _) => Some(0.0),
                    ("dx.op.unary.f32", 6 | 22, &[x]) => finite(x).then_some(0.0),
                    // cos, sin.
                    ("dx.op.unary.f32", 12 | 13, &[x]) => {
                        (self.f32_abs(x, next, &mut Vec::new())? <= TRIG_DOMAIN)
                            .then_some(-TRIG_BOUND)
                    }
                    // sqrt of x >= 0.
                    ("dx.op.unary.f32", 24, &[x]) => {
                        let lo = self.f32_lo(x, next, visiting)?;
                        if lo >= NONZERO_LO {
                            Some(lo.sqrt() * ROUND_DOWN)
                        } else {
                            (lo >= 0.0).then_some(0.0)
                        }
                    }
                    // rsqrt of x >= lo > 0: at least 1 / sqrt(max), or +0 (of +Inf).
                    ("dx.op.unary.f32", 25, &[x]) => {
                        let lo = self.f32_lo(x, next, visiting)?;
                        if lo < NONZERO_LO {
                            return None;
                        }
                        Some(match self.f32_abs(x, next, &mut Vec::new()) {
                            Some(ma) => {
                                let lb = ROUND_DOWN / ma.max(lo).sqrt();
                                if lb < 1e-35 { 0.0 } else { lb }
                            }
                            None => 0.0,
                        })
                    }
                    // exp (2^x): at least 2^lo.
                    ("dx.op.unary.f32", 21, &[x]) => {
                        if let Some(lo) = self.f32_lo(x, next, visiting) {
                            Some(if lo >= -100.0 {
                                2f64.powf(lo.min(100.0)) * ROUND_DOWN
                            } else {
                                0.0
                            })
                        } else {
                            let ma = self.f32_abs(x, next, &mut Vec::new())?;
                            Some(if ma <= 100.0 {
                                2f64.powf(-ma) * ROUND_DOWN
                            } else {
                                0.0
                            })
                        }
                    }
                    // max: at least either bound (NaN gives the other).
                    ("dx.op.binary.f32", 35, &[a, b]) => {
                        match (
                            self.f32_lo(a, next, visiting),
                            self.f32_lo(b, next, visiting),
                        ) {
                            (Some(x), Some(y)) => Some(x.max(y)),
                            (x, y) => x.or(y),
                        }
                    }
                    // min: at least the lower of both bounds.
                    ("dx.op.binary.f32", 36, &[a, b]) => {
                        let la = self.f32_lo(a, next, visiting)?;
                        Some(la.min(self.f32_lo(b, next, visiting)?))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// A sound upper bound on `v`, an `f32` that is provably never NaN or +Inf (-Inf is
    /// allowed). A negative bound above minus the least normal is 0: such a value can flush.
    fn f32_hi(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        let hi = self.f32_hi_form(v, depth, visiting)?;
        Some(if hi < 0.0 && hi > -f64::from(f32::MIN_POSITIVE) {
            0.0
        } else {
            hi
        })
    }

    fn f32_hi_form(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> Option<f64> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| f64::from(k));
        }
        let (idx, next) = self.f32_inst(v, depth)?;
        let abs = |v: V| self.f32_abs(v, depth, &mut Vec::new());
        match &self.insts[idx as usize].op {
            Op::Cast(Cast::Bitcast, inner) => {
                let f = self.float_source(*inner)?;
                self.f32_hi(f, next, visiting)
            }
            Op::Select(_, x, y) => {
                let hx = self.f32_hi(*x, next, visiting)?;
                Some(hx.max(self.f32_hi(*y, next, visiting)?))
            }
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&idx) {
                    return None;
                }
                visiting.push(idx);
                let mut best = Some(f64::NEG_INFINITY);
                for &(val, _) in inc {
                    best = best
                        .zip(self.f32_hi(val, next, visiting))
                        .map(|(b, h)| b.max(h));
                    if best.is_none() {
                        break;
                    }
                }
                visiting.pop();
                best.filter(|b| b.is_finite())
            }
            Op::Bin(Bin::Add, a, b) => {
                let ha = self.f32_hi(*a, next, visiting)?;
                let hb = self.f32_hi(*b, next, visiting)?;
                let raw = ha + hb;
                let hi = if raw >= 0.0 {
                    raw * ROUND_UP
                } else {
                    raw * ROUND_DOWN
                };
                (hi.is_finite() && hi <= MAX_ARITH_BOUND).then_some(hi)
            }
            // A negation (`±0 - x`, exact).
            Op::Bin(Bin::Sub, a, b) if self.float_k(*a).is_some_and(|k| k == 0.0) => {
                self.f32_lo(*b, next, &mut Vec::new()).map(|lo| -lo)
            }
            Op::Call(..) => match self.dx_call(idx) {
                // saturate.
                Some(("dx.op.unary.f32", 7, _)) => Some(1.0),
                // min: at most either bound (NaN gives the other).
                Some(("dx.op.binary.f32", 36, &[a, b])) => {
                    match (
                        self.f32_hi(a, next, visiting),
                        self.f32_hi(b, next, visiting),
                    ) {
                        (Some(x), Some(y)) => Some(x.min(y)),
                        (x, y) => x.or(y),
                    }
                }
                // max: at most the higher of both bounds.
                Some(("dx.op.binary.f32", 35, &[a, b])) => {
                    let ha = self.f32_hi(a, next, visiting)?;
                    Some(ha.max(self.f32_hi(b, next, visiting)?))
                }
                _ => abs(v),
            },
            _ => abs(v),
        }
    }

    /// Enables fast-math algebraic folding in [`Module::optimise`].
    pub fn set_fast_fp(&mut self, on: bool) {
        self.fast_fp = on;
    }

    /// Marks output signature IDs whose backward dataflow cone must stay
    /// strictly IEEE-exact (no `FMad` contraction or `fast` flags when `fast_fp` is enabled).
    pub fn set_strict_outputs(&mut self, ids: Vec<u32>) {
        self.strict_outputs = ids;
    }

    /// Pins an individual instruction strictly IEEE-exact (skipping `FMad`
    /// contraction and LLVM `fast` flags) without pulling its backward cone
    /// into strict mode.
    pub fn pin_strict(&mut self, v: V) {
        if let V::Inst(idx) = v {
            self.pinned_strict.insert(idx);
        }
    }

    /// Enables safe non-strict `fmul + fadd -> FMad` contraction in
    /// [`Module::optimise`] (always skipping [`Self::strict_fp_insts`]).
    pub fn set_allow_fmad_contract(&mut self, on: bool) {
        self.allow_fmad_contract = on;
    }

    /// Keeps `dx.op.waveReadLaneFirst.i32` instructions feeding `createHandleFromHeap`
    /// intact during optimisation so Windows `amdxc64.dll` keeps pixel heap handles scalar.
    pub fn set_preserve_heap_first_lane(&mut self, on: bool) {
        self.preserve_heap_first_lane = on;
    }

    /// Keeps the non-uniform mark of every `dx.op.createHandleFromHeap` where
    /// [`Module::optimise`] would clear it for a wave-uniform index (`fold_uniform_wave_reads`).
    /// Enabled on Windows AMD RDNA 2/3 (`larp-amd` #1077..#1092); off on RDNA 4 / NVIDIA / Intel.
    pub fn set_keep_non_uniform(&mut self, on: bool) {
        self.keep_non_uniform = on;
    }

    pub(crate) fn set_wave_size(&mut self, wave_size: Option<u32>) {
        self.wave_size = wave_size;
    }

    pub(crate) fn set_partial_wave32_group(&mut self, partial: bool) {
        self.partial_wave32_group = partial;
    }

    pub(crate) fn set_native_low_precision(&mut self, on: bool) {
        self.native_low_precision = on;
    }

    /// For tests: returns the post-optimisation `nonUniform` boolean argument of
    /// every live `dx.op.createHandleFromHeap` call in the module.
    #[cfg(test)]
    pub(crate) fn heap_nonuniform_args(&self) -> Vec<bool> {
        let mut out = Vec::new();
        for blk in &self.blocks {
            for &id in &blk.body {
                if let Op::Call(f, args) = &self.insts[id as usize].op
                    && self
                        .funcs
                        .get(*f as usize)
                        .is_some_and(|func| func.name == "dx.op.createHandleFromHeap")
                    && let Some(&V::Const(c)) = args.get(3)
                    && let Some((_, Const::Int(v))) = self.consts.get(c as usize)
                {
                    out.push(*v != 0);
                }
            }
        }
        out
    }

    /// Whether `v` may hold a non-finite float (`±Inf` or `NaN`) from a direct
    /// non-finite-producing op (`fdiv`/`v_rcp_f32`, `log2`, `rsqrt`, `exp2`, or
    /// a non-finite constant), traced up to `depth` hops through selects, phis,
    /// bitcasts, negations, and `fabs`.
    pub(crate) fn may_be_non_finite(&self, v: V, depth: u32) -> bool {
        match v {
            V::Const(_) => self.f32_value(v).is_some_and(|x| !x.is_finite()),
            V::Inst(idx) => {
                let inst = &self.insts[idx as usize];
                match &inst.op {
                    Op::Bin(Bin::SDiv, _, _) => {
                        matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        if name == "dx.op.unary.f32" {
                            match args.first().and_then(|&op| self.int_value(op)) {
                                // 21 = Exp, 23 = Log, 25 = Rsqrt
                                Some(21 | 23 | 25) => true,
                                // 6 = FAbs
                                Some(6) if depth > 0 => {
                                    args.get(1).is_some_and(|&a| self.may_be_non_finite(a, depth - 1))
                                }
                                _ => false,
                            }
                        } else {
                            false
                        }
                    }
                    Op::Bin(Bin::Sub, a, b)
                        if depth > 0
                            && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && self.f32_value(*a) == Some(0.0) =>
                    {
                        self.may_be_non_finite(*b, depth - 1)
                    }
                    Op::Select(_, t, f) if depth > 0 => {
                        self.may_be_non_finite(*t, depth - 1)
                            || self.may_be_non_finite(*f, depth - 1)
                    }
                    Op::Phi(arms) if depth > 0 => {
                        arms.iter().any(|&(a, _)| self.may_be_non_finite(a, depth - 1))
                    }
                    Op::Cast(Cast::Bitcast, x) if depth > 0 => {
                        self.may_be_non_finite(*x, depth - 1)
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Whether `v` is an `f32` constant with value `>= +0.0` (never negative or `-0.0` or NaN).
    fn is_nonneg_f32_const(&self, v: V) -> bool {
        self.f32_value(v)
            .is_some_and(|k| k >= 0.0 && !k.is_sign_negative())
    }

    /// Whether `v` is provably non-negative even under 0.5-ULP FMA / fast-math, so
    /// feeding it to `Sqrt(24)` or `Rsqrt(25)` cannot turn a valid non-negative
    /// radicand negative (`NaN`). Subtractive forms like `1 - x*x - y*y` return `false`.
    fn is_nonneg_radicand(&self, v: V, depth: u32) -> bool {
        if self.is_nonneg_f32_const(v) {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let V::Inst(idx) = v else {
            return false;
        };
        let next = depth - 1;
        match &self.insts[idx as usize].op {
            Op::Cast(Cast::UiToFp, _) => true,
            Op::Bin(Bin::Mul, a, b) => {
                a == b || (self.is_nonneg_radicand(*a, next) && self.is_nonneg_radicand(*b, next))
            }
            Op::Bin(Bin::Add, a, b) => {
                self.is_nonneg_radicand(*a, next) && self.is_nonneg_radicand(*b, next)
            }
            Op::Select(_, t, f) => {
                self.is_nonneg_radicand(*t, next) && self.is_nonneg_radicand(*f, next)
            }
            Op::Call(_, _) => match self.dx_call(idx) {
                // FAbs(6), Saturate(7), Exp(21), Frc(22)
                Some(("dx.op.unary.f32", 6 | 7 | 21 | 22, _)) => true,
                // FMax(35): non-negative if either operand is `>= 0.0` or provably non-negative.
                Some(("dx.op.binary.f32", 35, &[a, b])) => {
                    self.is_nonneg_f32_const(a)
                        || self.is_nonneg_f32_const(b)
                        || self.is_nonneg_radicand(a, next)
                        || self.is_nonneg_radicand(b, next)
                }
                // FMin(36): non-negative if both operands are non-negative.
                Some(("dx.op.binary.f32", 36, &[a, b])) => {
                    self.is_nonneg_radicand(a, next) && self.is_nonneg_radicand(b, next)
                }
                // FMad(46, a, b, c): `a*b + c` is non-negative when `a == b` (or both >= 0) and `c >= 0`.
                Some(("dx.op.tertiary.f32", 46, &[a, b, c])) => {
                    (a == b
                        || (self.is_nonneg_radicand(a, next) && self.is_nonneg_radicand(b, next)))
                        && self.is_nonneg_radicand(c, next)
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Instructions whose f32 binary ops must stay strictly IEEE-exact.
    pub(super) fn strict_fp_insts(&self) -> Vec<bool> {
        let mut strict = vec![false; self.insts.len()];
        let mut full_work: Vec<u32> = Vec::new();
        let mut fp_seeds: Vec<V> = Vec::new();
        let mut direct_strict: Vec<u32> = Vec::new();
        let mark = |v: V, strict: &mut [bool], work: &mut Vec<u32>| {
            if let V::Inst(idx) = v
                && !strict[idx as usize]
            {
                strict[idx as usize] = true;
                work.push(idx);
            }
        };
        let mut has_stores = false;
        for blk in &self.blocks {
            for &i in &blk.body {
                let inst = &self.insts[i as usize];
                match &inst.op {
                    Op::Store(..) => has_stores = true,
                    Op::Bin(Bin::SDiv, _, b)
                        if matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && !self
                                .f32_value(*b)
                                .is_some_and(|y| y.is_normal() && (1.0f32 / y).is_normal()) =>
                    {
                        direct_strict.push(i);
                    }
                    Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, a, b)
                        if matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && (self.may_be_non_finite(*a, 2)
                                || self.may_be_non_finite(*b, 2)) =>
                    {
                        direct_strict.push(i);
                    }
                    Op::Cmp(p, a, b) if matches!(*p, pred::ORD | pred::UNO) => {
                        mark(*a, &mut strict, &mut full_work);
                        mark(*b, &mut strict, &mut full_work);
                    }
                    Op::Cast(Cast::FpToSi | Cast::FpToUi, x) => {
                        fp_seeds.push(*x);
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        if !self.strict_outputs.is_empty()
                            && (name.starts_with("dx.op.storeOutput.")
                                || name.starts_with("dx.op.storeVertexOutput."))
                            && let Some(&sig_v) = args.get(1)
                            && let Some(sig_id) = self.int_value(sig_v)
                            && u32::try_from(sig_id)
                                .ok()
                                .is_some_and(|id| self.strict_outputs.contains(&id))
                            && let Some(&val) = args.get(4)
                        {
                            mark(val, &mut strict, &mut full_work);
                        } else if name.starts_with("dx.op.isSpecialFloat.")
                            && let Some(&val) = args.get(1)
                        {
                            mark(val, &mut strict, &mut full_work);
                        } else if name == "dx.op.unary.f32"
                            && let Some(op) = args.first().and_then(|&op| self.int_value(op))
                            && let Some(&val) = args.get(1)
                        {
                            match op {
                                // `Sqrt`(24) / `Rsqrt`(25): skip when radicand is provably
                                // non-negative under 0.5-ULP FMA (`dot(v,v)`, `FMax(>=0)`,
                                // `Saturate`, `FAbs`, `UiToFp`, sums of squares). Subtractive
                                // forms (`1 - x*x - y*y`) stay strictly exact.
                                24 | 25 if !self.is_nonneg_radicand(val, 6) => {
                                    fp_seeds.push(val);
                                }
                                // Discontinuous / domain-sensitive float ops:
                                // `Frc`(22), `Log`(23), `Round_ne`/`ni`/`pi`/`z`(26..=29).
                                22 | 23 | 26..=29 => {
                                    fp_seeds.push(val);
                                }
                                _ => {}
                            }
                        } else if name == "dx.op.tertiary.f32"
                            && args
                                .first()
                                .and_then(|&op| self.int_value(op))
                                == Some(46)
                            && let Some(&V::Inst(c_idx)) = args.get(3)
                            && matches!(self.insts[c_idx as usize].op, Op::Bin(Bin::Mul, ..))
                        {
                            // Keep `Bin::Mul` feeding arg 3 of `dx.op.tertiary.f32(46)`
                            // strictly IEEE-exact so LLVM 3.7 `fast` (`0x1f`) reassociation
                            // never alters compensated 3-op FFMA UNORM unpacks (`p_lo`).
                            direct_strict.push(c_idx);
                        }
                    }
                    _ => {}
                }
            }
        }
        // Phase 1: Full-cone strictness (`SV_Position` / `SV_Depth` / `strict_outputs`,
        // `isSpecialFloat`, `fcmp ord|uno`), including conservative LDS propagation.
        let mut seeded_lds = false;
        while let Some(i) = full_work.pop() {
            if matches!(self.insts[i as usize].op, Op::Load(..)) && has_stores && !seeded_lds {
                seeded_lds = true;
                for blk in &self.blocks {
                    for &s in &blk.body {
                        if let Op::Store(_, val) = self.insts[s as usize].op {
                            mark(val, &mut strict, &mut full_work);
                        }
                    }
                }
            }
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(v, &mut strict, &mut full_work);
            });
        }
        // Phase 2: Float-dataflow-only strictness (`Sqrt`/`Rsqrt`/`Round`/`Log`/`Frc`/
        // `FpToSi`/`FpToUi`). Stops at `FMax(>=0)`, `Saturate`, `FAbs`, int-to-float casts,
        // load/extract results (never tainting load-address operands), and `Op::Load`
        // (never propagating into unrelated LDS `Op::Store`s across the shader).
        let mut fp_work: Vec<u32> = Vec::new();
        for v in fp_seeds {
            mark(v, &mut strict, &mut fp_work);
        }
        while let Some(i) = fp_work.pop() {
            let inst = &self.insts[i as usize];
            match &inst.op {
                Op::Bin(_, a, b)
                    if matches!(self.types[inst.ty.0 as usize], TypeDef::Float) =>
                {
                    mark(*a, &mut strict, &mut fp_work);
                    mark(*b, &mut strict, &mut fp_work);
                }
                Op::Bin(Bin::Xor, a, b) => {
                    if self.int_k(*b) == Some((32, 0x8000_0000)) {
                        mark(*a, &mut strict, &mut fp_work);
                    } else if self.int_k(*a) == Some((32, 0x8000_0000)) {
                        mark(*b, &mut strict, &mut fp_work);
                    }
                }
                Op::Cast(Cast::Bitcast, x) => {
                    mark(*x, &mut strict, &mut fp_work);
                }
                Op::Select(_, t, f) => {
                    mark(*t, &mut strict, &mut fp_work);
                    mark(*f, &mut strict, &mut fp_work);
                }
                Op::Phi(arms) => {
                    for &(v, _) in arms {
                        mark(v, &mut strict, &mut fp_work);
                    }
                }
                Op::Call(_, _) => match self.dx_call(i) {
                    // Stop at `FAbs(6)`, `Saturate(7)`, and `FMax(35)` clamped `>= 0.0`.
                    Some(("dx.op.unary.f32", 6 | 7, _)) => {}
                    Some(("dx.op.binary.f32", 35, &[a, b]))
                        if self.is_nonneg_f32_const(a) || self.is_nonneg_f32_const(b) => {}
                    Some(("dx.op.unary.f32", _, &[a])) => {
                        mark(a, &mut strict, &mut fp_work);
                    }
                    Some(("dx.op.binary.f32", 35 | 36, &[a, b])) => {
                        mark(a, &mut strict, &mut fp_work);
                        mark(b, &mut strict, &mut fp_work);
                    }
                    Some(("dx.op.tertiary.f32", 46, &[a, b, c])) => {
                        mark(a, &mut strict, &mut fp_work);
                        mark(b, &mut strict, &mut fp_work);
                        mark(c, &mut strict, &mut fp_work);
                    }
                    Some(("dx.op.dot2" | "dx.op.dot3" | "dx.op.dot4", _, rest)) => {
                        for &v in rest {
                            mark(v, &mut strict, &mut fp_work);
                        }
                    }
                    Some((name, _, rest))
                        if name.ends_with(".f32")
                            && (name.starts_with("dx.op.wave")
                                || name.starts_with("dx.op.quad")) =>
                    {
                        if let Some(&v) = rest.first() {
                            mark(v, &mut strict, &mut fp_work);
                        }
                    }
                    // Stop at all memory/texture/cbuffer/input loads, handle ops, and int casts.
                    _ => {}
                },
                // Stop at `SiToFp`/`UiToFp`, `Extract` (load tuples), `Load` (LDS), `Gep`, `Cmp`, etc.
                _ => {}
            }
        }
        for idx in direct_strict {
            strict[idx as usize] = true;
        }
        for &idx in &self.pinned_strict {
            if (idx as usize) < strict.len() {
                strict[idx as usize] = true;
                // Keep direct `Bin::Mul` operands of a pinned split add/sub
                // strict even if CSE merged the multiply with an earlier one,
                // so the driver cannot re-fuse `fmul fast + fadd` into FFMA.
                if let Op::Bin(Bin::Add | Bin::Sub, a, b) = self.insts[idx as usize].op {
                    for v in [a, b] {
                        if let V::Inst(m) = v
                            && (m as usize) < strict.len()
                            && matches!(self.insts[m as usize].op, Op::Bin(Bin::Mul, ..))
                        {
                            strict[m as usize] = true;
                        }
                    }
                }
            }
        }
        strict
    }

    #[allow(dead_code)]
    pub fn mark_whole_quad(&mut self, block: usize) {
        self.whole_quad.insert(block);
    }

    pub fn mark_preserve_half_export(&mut self, v: V) {
        if let V::Inst(i) = v {
            self.preserve_half_exports.insert(i);
        }
    }

    #[cfg(test)]
    pub(crate) fn call_count(&self, name: &str) -> usize {
        self.blocks
            .iter()
            .flat_map(|b| b.body.iter())
            .filter(|&&i| {
                matches!(
                    self.insts[i as usize].op,
                    Op::Call(f, _) if self.funcs.get(f as usize).is_some_and(|func| func.name == name)
                )
            })
            .count()
    }

    #[cfg(all(test, windows))]
    pub(super) fn typed_buffer_accesses(&self) -> impl Iterator<Item = (&str, [i64; 2], Option<i64>)> {
        self.insts.iter().filter_map(move |inst| {
            let Op::Call(func, args) = &inst.op else { return None };
            let name = self.funcs[*func as usize].name.as_str();
            let store = name.starts_with("dx.op.bufferStore.");
            if !store && !name.starts_with("dx.op.bufferLoad.") {
                return None;
            }
            let V::Inst(handle) = *args.get(1)? else { return None };
            let Op::Call(annotate, props) = &self.insts[handle as usize].op else { return None };
            if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *props.get(2)? else { return None };
            let Const::Aggregate(values) = &self.consts[props as usize].1 else { return None };
            let [kind, format] = values.as_slice() else { return None };
            let props = [self.int_value(V::Const(*kind))?, self.int_value(V::Const(*format))?];
            let mask = if store { self.int_value(*args.last()?) } else { None };
            Some((name, props, mask))
        })
    }

    /// Each `cbufferLoadLegacy` on `handle`, before any clean-up: its constant row, and the
    /// value added to that row if the row is `row + value` (`None` for a constant row).
    #[cfg(test)]
    pub(super) fn cbuffer_rows(&self, handle: V) -> Vec<(i64, Option<V>)> {
        self.insts.iter().filter_map(|inst| {
            let Op::Call(func, args) = &inst.op else { return None };
            if !self.funcs[*func as usize].name.starts_with("dx.op.cbufferLoadLegacy.") || args.get(1) != Some(&handle) {
                return None;
            }
            let row = *args.get(2)?;
            if let Some(r) = self.int_value(row) {
                return Some((r, None));
            }
            let V::Inst(i) = row else { return None };
            let Op::Bin(Bin::Add, a, b) = self.insts[i as usize].op else { return None };
            Some((self.int_value(a)?, Some(b)))
        }).collect()
    }

    /// Gives constant `old` the content of `new` (both stay valid).
    pub fn replace_const(&mut self, old: V, new: V) {
        if let (V::Const(o), V::Const(n)) = (old, new) {
            self.consts[o as usize] = self.consts[n as usize].clone();
        }
    }

    /// Looks up an already-declared `dx.op.<name>` function without allocating
    /// a `String` or parameter `Vec<Ty>` on hit, verifying its stored signature
    /// matches `(ret, [opcode_ty, args...])` so no type-table side effect is
    /// ever bypassed on a mismatch.
    pub(crate) fn existing_dx_op(
        &self,
        name: &str,
        ret: Ty,
        opcode_ty: Ty,
        args: &[V],
    ) -> Option<V> {
        let mut buf = [0u8; 64];
        let id = if 6 + name.len() <= buf.len() {
            buf[..6].copy_from_slice(b"dx.op.");
            buf[6..6 + name.len()].copy_from_slice(name.as_bytes());
            let key = std::str::from_utf8(&buf[..6 + name.len()]).ok()?;
            *self.func_ids.get(key)?
        } else {
            let full = format!("dx.op.{name}");
            *self.func_ids.get(&full)?
        };
        let fty = self.funcs[id as usize].ty;
        let TypeDef::Func(f_ret, ref f_params) = self.types[fty.0 as usize] else {
            return None;
        };
        if f_ret != ret || f_params.len() != 1 + args.len() || f_params[0] != opcode_ty {
            return None;
        }
        for (&p, &a) in f_params[1..].iter().zip(args) {
            if p != self.type_of(a) {
                return None;
            }
        }
        Some(V::Func(id))
    }

    /// A function declaration (or `main` with `body`), found by name.
    pub fn function(&mut self, name: &str, ty: Ty, attr: Option<Attr>, body: bool) -> V {
        if let Some(&i) = self.func_ids.get(name) {
            return V::Func(i);
        }
        let i = self.funcs.len() as u32;
        self.funcs.push(Func {
            name: name.into(),
            ty,
            attr,
            body,
        });
        self.func_ids.insert(name.into(), i);
        V::Func(i)
    }

    /// An external global of type `ty` in address space `space` (DXIL
    /// declares thread-group shared memory this way).
    pub fn global(&mut self, name: &str, ty: Ty, space: u32) -> V {
        let ptr = self.ptr_in(ty, space);
        self.globals.push(Global {
            name: name.into(),
            ty,
            ptr,
            space,
            init: None,
        });
        V::Global(self.globals.len() as u32 - 1)
    }

    /// An internal constant global initialised with the constant `init`.
    pub fn constant_global(&mut self, name: &str, init: V) -> V {
        let V::Const(i) = init else {
            panic!("a global initialised with a non-constant")
        };
        let ty = self.consts[i as usize].0;
        let g = self.global(name, ty, 0);
        if let V::Global(n) = g {
            self.globals[n as usize].init = Some(i);
        }
        g
    }

    pub fn new_block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }

    /// Blocks made so far.
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Instructions made so far (`LARP_F16_NATIVE`'s operation counts).
    pub fn inst_count(&self) -> usize {
        self.insts.len()
    }

    pub fn type_of(&self, v: V) -> Ty {
        match v {
            V::Global(i) => self.globals[i as usize].ptr,
            V::Const(i) => self.consts[i as usize].0,
            V::Inst(i) => self.insts[i as usize].ty,
            V::Func(i) => {
                let t = self.funcs[i as usize].ty;
                *self
                    .type_ids
                    .get(&TypeDef::Ptr(t, 0))
                    .map(|t| Ty(*t))
                    .as_ref()
                    .expect("function pointer type")
            }
        }
    }

    fn push(&mut self, block: usize, ty: Ty, op: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        // Terminators are kept apart, so a block can still grow at its end.
        self.blocks[block].body.push(i);
        V::Inst(i)
    }

    pub fn bin(&mut self, block: usize, op: Bin, a: V, b: V) -> V {
        let ty = self.type_of(a);
        self.push(block, ty, Op::Bin(op, a, b))
    }
    pub fn cast(&mut self, block: usize, op: Cast, v: V, to: Ty) -> V {
        self.push(block, to, Op::Cast(op, v))
    }
    pub fn cmp(&mut self, block: usize, pred: u8, a: V, b: V) -> V {
        let t = self.int(1);
        self.push(block, t, Op::Cmp(pred, a, b))
    }
    pub fn select(&mut self, block: usize, c: V, t: V, f: V) -> V {
        let ty = self.type_of(t);
        self.push(block, ty, Op::Select(c, t, f))
    }
    pub fn extract(&mut self, block: usize, agg: V, index: u32) -> V {
        let ty = match &self.types[self.type_of(agg).0 as usize] {
            TypeDef::Struct(_, f) => f[index as usize],
            TypeDef::Array(_, t) => *t,
            t => panic!("extractvalue from {t:?}"),
        };
        self.push(block, ty, Op::Extract(agg, index))
    }
    pub fn call(&mut self, block: usize, f: V, args: Vec<V>) -> V {
        let V::Func(i) = f else {
            panic!("call of a non-function")
        };
        let TypeDef::Func(ret, _) = self.types[self.funcs[i as usize].ty.0 as usize] else {
            unreachable!()
        };
        self.push(block, ret, Op::Call(i, args))
    }
    /// A phi at the top of `block`; incoming values come with [`Module::set_phi`].
    pub fn phi(&mut self, block: usize, ty: Ty) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty,
            op: Op::Phi(Vec::new()),
        });
        self.blocks[block].phis.push(i);
        V::Inst(i)
    }
    /// The address of element `index` of the array `ptr` points to.
    pub fn element(&mut self, block: usize, ptr: V, index: V) -> V {
        let TypeDef::Ptr(arr, space) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("element of a non-pointer")
        };
        let TypeDef::Array(_, elem) = self.types[arr.0 as usize] else {
            panic!("element of a non-array")
        };
        let ty = self.ptr_in(elem, space);
        let zero = self.i32(0);
        self.push(block, ty, Op::Gep(arr, ptr, vec![zero, index]))
    }
    pub fn load(&mut self, block: usize, ptr: V) -> V {
        let TypeDef::Ptr(ty, _) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("load from a non-pointer")
        };
        self.push(block, ty, Op::Load(ptr))
    }
    pub fn store(&mut self, block: usize, ptr: V, value: V) {
        let void = self.void();
        self.push(block, void, Op::Store(ptr, value));
    }
    pub fn atomic(&mut self, block: usize, op: Rmw, ptr: V, value: V) -> V {
        let ty = self.type_of(value);
        self.push(block, ty, Op::AtomicRmw(op, ptr, value))
    }
    /// The old value of a compare-exchange.
    pub fn cmpxchg(&mut self, block: usize, ptr: V, expected: V, new: V) -> V {
        let (i32t, i1) = (self.type_of(new), self.int(1));
        let pair = self.ty(TypeDef::Struct(None, vec![i32t, i1]));
        let r = self.push(block, pair, Op::CmpXchg(ptr, expected, new));
        self.extract(block, r, 0)
    }

    pub fn set_phi(&mut self, phi: V, incoming: Vec<(V, usize)>) {
        let V::Inst(i) = phi else { panic!() };
        self.insts[i as usize].op = Op::Phi(incoming);
    }
    pub fn terminate(&mut self, block: usize, t: Term) {
        self.blocks[block].term = Some(t);
    }

    /// Takes `block`'s terminator, so that it can end otherwise, and makes
    /// every phi that came from `block` come from `to` (the block that now
    /// leads where `block` led).
    pub(crate) fn reroute(&mut self, block: usize, to: usize) -> Option<Term> {
        for inst in &mut self.insts {
            if let Op::Phi(inc) = &mut inst.op {
                for (_, blk) in inc {
                    if *blk == block {
                        *blk = to;
                    }
                }
            }
        }
        self.blocks[block].term.take()
    }

    /// How `block` ends, once it does.
    pub fn term(&self, block: usize) -> Option<Term> {
        self.blocks[block].term
    }

    #[cfg(test)]
    pub(crate) fn atomic_add_const_count(&self, addend: u32) -> usize {
        self.insts
            .iter()
            .filter(|inst| {
                matches!(inst.op, Op::AtomicRmw(Rmw::Add, _, val) if self.i32_k(val) == Some(addend))
            })
            .count()
    }

    pub fn md_str(&mut self, s: &str) -> Md {
        self.mds.push(MdDef::Str(s.into()));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_value(&mut self, v: V) -> Md {
        let ty = self.type_of(v);
        self.mds.push(MdDef::Value(ty, v));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_node(&mut self, ops: Vec<Option<Md>>) -> Md {
        self.mds.push(MdDef::Node(ops));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn named_md(&mut self, name: &str, nodes: Vec<Md>) {
        self.named.push((name.into(), nodes));
    }

    /// The module as bitcode.
    /// Which instructions are written: every body instruction, the branch
    /// conditions, and whatever they read, transitively (a phi nothing reads
    /// is dropped). A worklist visits each instruction once, so a long chain
    /// of merges costs one pass, not one pass per merge.
    fn live(&self) -> Vec<bool> {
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
        for b in &self.blocks {
            for &i in &b.body {
                mark(&mut live, &mut work, V::Inst(i));
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        live
    }

    /// The blocks block `b` branches to.
    fn successors(&self, b: usize) -> Succs {
        successors(self.blocks[b].term)
    }

    /// `LARP_JOIN_EDGES` (on by default on Windows, `super::join_edges`): a block with no phi
    /// and no instruction that only jumps on (the lowering gives every forward edge into a
    /// join a block of its own, for what it computes on that edge, and most stay empty) is
    /// left out: the block before it goes straight on and the target's phis name that block.
    /// A loop whose exits all lead to one join then has one exit block, as DXC's code has, not
    /// one empty block per exit, which the AMD compiler joined behind per-lane flags. Not
    /// where the block before already reaches the target (its two sides would be one block
    /// with two values), nor for the entry. Exact: no instruction moves. A block left out
    /// keeps no way in, so [`Self::write`] (blocks reached from the entry) leaves it out.
    /// Ported from cool_fox 1e316adbe.
    pub fn skip_empty_edges(&mut self) {
        let n = self.blocks.len();
        let reached = {
            let mut seen = vec![false; n];
            let mut stack = Vec::new();
            if n > 0 {
                seen[0] = true;
                stack.push(0usize);
            }
            while let Some(b) = stack.pop() {
                for &s in self.successors(b).iter() {
                    if !seen[s] {
                        seen[s] = true;
                        stack.push(s);
                    }
                }
            }
            seen
        };
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for b in (0..n).filter(|&b| reached[b]) {
            for &s in self.successors(b).iter() {
                preds[s].push(b);
            }
        }
        for t in 1..n {
            if !reached[t] || !self.blocks[t].phis.is_empty() || !self.blocks[t].body.is_empty() {
                continue;
            }
            let Some(Term::Br(target)) = self.blocks[t].term else {
                continue;
            };
            let [p] = preds[t][..] else { continue };
            if target == t || p == t || self.successors(p).contains(&target) {
                continue;
            }
            let to = |x: usize| if x == t { target } else { x };
            self.blocks[p].term = match self.blocks[p].term {
                Some(Term::Br(x)) => Some(Term::Br(to(x))),
                Some(Term::CondBr(c, x, y)) => Some(Term::CondBr(c, to(x), to(y))),
                other => other,
            };
            for &id in &self.blocks[target].phis {
                if let Op::Phi(incoming) = &mut self.insts[id as usize].op {
                    for (_, from) in incoming.iter_mut() {
                        if *from == t {
                            *from = p;
                        }
                    }
                }
            }
            // (no way in: not written)
            preds[t].clear();
            if let Some(k) = preds[target].iter().position(|&q| q == t) {
                preds[target][k] = p;
            }
            self.blocks[t].term = Some(Term::Ret);
        }
    }

    /// Gives every loop one latch ([`Self::split_shared_latches`],
    /// [`Self::unify_latches`]) and changes nothing else: no value is
    /// rerouted or left undefined. dxil-spirv's structurizer (vkd3d-proton
    /// v3.1-83 and later) converts programs with several returns and loops
    /// of several exits as they are, but never finishes on a header with two
    /// back edges. Its legacy structurizer, in older vkd3d-proton builds, got
    /// loops leaving both to a return and to the code after them wrong, and
    /// the NVIDIA Linux driver crashed compiling what it made of them; the
    /// module is not reshaped for those builds.
    pub fn single_latches(&mut self) {
        let analysis = self.analyze();
        let split = self.split_shared_latches(&analysis.0, &analysis.2);
        if split {
            let analysis = self.analyze();
            self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
        } else {
            self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
        }
    }

    /// Moves active pixel-shader discard calls from eligible return blocks
    /// into one exit block. This keeps killed lanes participating in
    /// derivative/quad work until the shader has finished, avoiding an AMD
    /// RDNA 2 driver miscompile triggered by early discard-and-return exits.
    ///
    /// Blocks with observable side effects after a discard are left unchanged.
    /// Returns the number of discard calls moved.
    pub fn unify_pixel_discards(&mut self) -> usize {
        let Some(&discard_fn) = self.func_ids.get("dx.op.discard") else {
            return 0;
        };
        let (rpo, _, _) = self.analyze();
        let returns: Vec<usize> = rpo
            .into_iter()
            .filter(|&block| matches!(self.blocks[block].term, Some(Term::Ret)))
            .collect();
        if returns.len() < 2 {
            return 0;
        }

        struct Deferred {
            block: usize,
            always_true: bool,
            conditions: Vec<V>,
            discards: usize,
        }

        let mut plan = Vec::with_capacity(returns.len());
        let mut moved = 0usize;
        let mut active_moved = 0usize;

        for block in returns {
            let mut saw_active_discard = false;
            let mut blocked = false;
            let mut always_true = false;
            let mut conditions = Vec::new();
            let mut discards = 0usize;
            let mut active_discards = 0usize;

            for &id in &self.blocks[block].body {
                match &self.insts[id as usize].op {
                    Op::Call(function, args) if *function == discard_fn && args.len() >= 2 => {
                        discards += 1;
                        match self.int_value(args[1]) {
                            Some(0) => {}
                            Some(_) => {
                                saw_active_discard = true;
                                active_discards += 1;
                                always_true = true;
                            }
                            None => {
                                saw_active_discard = true;
                                active_discards += 1;
                                if !always_true && !conditions.contains(&args[1]) {
                                    conditions.push(args[1]);
                                }
                            }
                        }
                    }
                    op if saw_active_discard => {
                        let has_effect = match op {
                            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                            Op::Call(function, _) => {
                                let function = &self.funcs[*function as usize];
                                let name = function
                                    .name
                                    .strip_prefix("dx.op.")
                                    .unwrap_or(&function.name);
                                let lane_sensitive = name.starts_with("wave")
                                    || name.starts_with("quad")
                                    || name.starts_with("isHelperLane");
                                // Pixel outputs are suppressed by the unified discard at exit.
                                // Wave/quad operations remain blocked even when marked ReadNone:
                                // their result depends on which lanes are live.
                                !name.starts_with("storeOutput")
                                    && (lane_sensitive
                                        || {
                                            let eff = opt::effect(function);
                                            eff == opt::Effect::Lanes || eff.is_write()
                                        })
                            }
                            _ => false,
                        };
                        if has_effect {
                            blocked = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }

            if blocked {
                continue;
            }
            moved += discards;
            active_moved += active_discards;
            plan.push(Deferred {
                block,
                always_true,
                conditions,
                discards,
            });
        }

        if active_moved == 0 || plan.len() < 2 {
            return 0;
        }

        let exit = self.new_block();
        let i1 = self.int(1);
        let killed = self.phi(exit, i1);
        let mut incoming = Vec::with_capacity(plan.len());

        for deferred in plan {
            if deferred.discards > 0 {
                self.blocks[deferred.block].body.retain(|&id| {
                    !matches!(
                        &self.insts[id as usize].op,
                        Op::Call(function, _) if *function == discard_fn
                    )
                });
            }

            let condition = if deferred.always_true {
                self.bool(true)
            } else if deferred.conditions.is_empty() {
                self.bool(false)
            } else {
                let mut combined = deferred.conditions[0];
                for &condition in &deferred.conditions[1..] {
                    combined = self.bin(deferred.block, Bin::Or, combined, condition);
                }
                combined
            };
            incoming.push((condition, deferred.block));
            self.terminate(deferred.block, Term::Br(exit));
        }

        self.set_phi(killed, incoming);
        let opcode = self.i32(82);
        self.call(exit, V::Func(discard_fn), vec![opcode, killed]);
        self.terminate(exit, Term::Ret);
        moved
    }

    /// A block that branches back to two loop headers (the inner loop's,
    /// and the outer's: "continue the outer loop" from inside the inner one)
    /// gets a latch block of its own for the outer loop, so each loop has
    /// one. dxil-spirv's structurizer never finished on a compute program
    /// with such a block. Returns whether any latch was split.
    fn split_shared_latches(&mut self, rpo: &[usize], idom: &[usize]) -> bool {
        let mut changed = false;
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &u in rpo {
            let Some(Term::CondBr(c, t, f)) = self.blocks[u].term else { continue };
            if t == f || !dominates(t, u) || !dominates(f, u) {
                continue;
            }
            // The outer header dominates the inner one.
            let outer_is_t = dominates(t, f);
            let outer = if outer_is_t { t } else { f };
            let latch = self.new_block();
            self.terminate(latch, Term::Br(outer));
            for p in self.blocks[outer].phis.clone() {
                if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                    for x in inc.iter_mut().filter(|x| x.1 == u) {
                        x.1 = latch;
                    }
                }
            }
            self.blocks[u].term = Some(if outer_is_t {
                Term::CondBr(c, latch, f)
            } else {
                Term::CondBr(c, t, latch)
            });
            changed = true;
        }
        changed
    }

    /// A loop header reached by two or more back edges ("continue" from
    /// two places) gets one latch block they all go through, as DXC's loops
    /// have (LLVM's loop-simplify). dxil-spirv's structurizer never finished
    /// on compute programs with such a header (the title's
    /// irradiance cache shading).
    fn unify_latches(&mut self, rpo: &[usize], preds: &[Vec<usize>], idom: &[usize]) {
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &h in rpo {
            let mut back: Vec<usize> = preds[h].iter().copied().filter(|&u| dominates(h, u)).collect();
            back.sort_unstable();
            back.dedup();
            if back.len() < 2 {
                continue;
            }
            let latch = self.new_block();
            self.terminate(latch, Term::Br(h));
            for p in self.blocks[h].phis.clone() {
                let ty = self.insts[p as usize].ty;
                let Op::Phi(incoming) = self.insts[p as usize].op.clone() else { continue };
                let (round, mut kept): (Vec<_>, Vec<_>) = incoming.into_iter().partition(|x| back.contains(&x.1));
                let Some(&(first, _)) = round.first() else { continue };
                let v = if round.iter().all(|x| x.0 == first) {
                    first
                } else {
                    let q = self.phi(latch, ty);
                    self.set_phi(q, round);
                    q
                };
                kept.push((v, latch));
                self.set_phi(V::Inst(p), kept);
            }
            let to = |b: usize| if b == h { latch } else { b };
            for &u in &back {
                self.blocks[u].term = match self.blocks[u].term {
                    Some(Term::Br(t)) => Some(Term::Br(to(t))),
                    Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(c, to(t), to(f))),
                    other => other,
                };
            }
        }
    }

    /// Reverse postorder from the entry, predecessors, immediate dominators
    /// (Cooper, Harvey and Kennedy; `usize::MAX` for unreachable blocks).
    fn analyze(&self) -> (Vec<usize>, Vec<Vec<usize>>, Vec<usize>) {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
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
        let rpo = post;
        let mut order = vec![usize::MAX; n];
        for (i, &b) in rpo.iter().enumerate() {
            order[b] = i;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &rpo {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in rpo.iter().skip(1) {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    new = if new == usize::MAX {
                        p
                    } else {
                        let (mut x, mut y) = (p, new);
                        while x != y {
                            while order[x] > order[y] {
                                x = idom[x];
                            }
                            while order[y] > order[x] {
                                y = idom[y];
                            }
                        }
                        x
                    };
                }
                if new != idom[b] {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        (rpo, preds, idom)
    }

    pub fn write(&self) -> Vec<u8> {
        let est_words = self
            .insts
            .len()
            .saturating_mul(4)
            .saturating_add(self.consts.len().saturating_mul(2))
            .saturating_add(self.mds.len().saturating_mul(4))
            .saturating_add(256);
        let mut w = Writer::with_capacity(est_words);
        // Reusable scratch buffer for variable-length records across all blocks.
        let mut r: Vec<u64> = Vec::with_capacity(16);
        w.bytes(b"BC\xC0\xDE");
        w.enter(MODULE_BLOCK, 3);
        w.record(1, &[1]); // VERSION: relative value ids

        // Attribute groups 1-4 and one list per group.
        w.enter(PARAMATTR_GROUP_BLOCK, 3);
        for (id, kinds) in [
            (1, &[18u64, 20][..]),
            (2, &[18]),
            (3, &[18, 21]),
            (4, &[12, 18]),
        ] {
            r.clear();
            r.extend([id, 0xFFFF_FFFF]);
            for &k in kinds {
                r.extend([0, k]);
            }
            w.record(3, &r);
        }
        w.exit();
        w.enter(PARAMATTR_BLOCK, 3);
        for id in 1..=4 {
            w.record(2, &[id]);
        }
        w.exit();

        w.enter(TYPE_BLOCK, 4);
        w.record(1, &[self.types.len() as u64]);
        for t in &self.types {
            match t {
                TypeDef::Void => w.record(2, &[]),
                TypeDef::Half => w.record(10, &[]),
                TypeDef::Float => w.record(3, &[]),
                TypeDef::Double => w.record(4, &[]),
                TypeDef::Int(b) => w.record(7, &[u64::from(*b)]),
                TypeDef::Ptr(p, space) => w.record(8, &[u64::from(p.0), u64::from(*space)]),
                TypeDef::Array(n, e) => w.record(11, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Struct(name, fields) => {
                    r.clear();
                    r.push(0);
                    r.extend(fields.iter().map(|f| u64::from(f.0)));
                    match name {
                        Some(n) => {
                            w.record_bytes(19, &[], n.as_bytes());
                            w.record(20, &r);
                        }
                        None => w.record(18, &r),
                    }
                }
                TypeDef::Func(ret, params) => {
                    r.clear();
                    r.extend([0, u64::from(ret.0)]);
                    r.extend(params.iter().map(|p| u64::from(p.0)));
                    w.record(21, &r);
                }
            }
        }
        w.exit();

        w.record_bytes(2, &[], b"dxil-ms-dx");
        let datalayout: &[u8] = if self.native_low_precision {
            b"e-m:e-p:32:32-i1:32-i8:8-i16:16-i32:32-i64:64-f16:16-f32:32-f64:64-n8:16:32:64"
        } else {
            b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64"
        };
        w.record_bytes(3, &[], datalayout);
        let first_const = (self.globals.len() + self.funcs.len()) as u64;
        for g in &self.globals {
            // [type, address space << 2 | explicit type | constant, init id
            // + 1, linkage (external 0, internal 3), log2 alignment + 1,
            // section]
            let (constant, init, linkage) = match g.init {
                Some(i) => (1, first_const + u64::from(i) + 1, 3),
                None => (0, 0, 0),
            };
            w.record(
                7,
                &[
                    u64::from(g.ty.0),
                    u64::from(g.space) << 2 | 2 | constant,
                    init,
                    linkage,
                    3,
                    0,
                ],
            );
        }
        for f in &self.funcs {
            // [type, cc, isproto, linkage, paramattr, align, section,
            // visibility, gc, unnamed_addr, prologue, dllstorage, comdat, prefix]
            let attr = f.attr.map_or(0, |a| a as u64);
            w.record(
                8,
                &[
                    u64::from(f.ty.0),
                    0,
                    u64::from(!f.body),
                    0,
                    attr,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            );
        }

        // Value ids: globals, functions, constants, instructions.
        let globals = self.globals.len() as u32;
        let funcs = globals + self.funcs.len() as u32;
        let const_id = |i: u32| u64::from(funcs + i);
        w.enter(CONSTANTS_BLOCK, 4);
        let mut current = None;
        for (ty, c) in &self.consts {
            if current != Some(*ty) {
                w.record(1, &[u64::from(ty.0)]);
                current = Some(*ty);
            }
            match c {
                Const::Undef => w.record(3, &[]),
                Const::Int(v) => w.record(4, &[signed(*v)]),
                Const::Half(bits) => w.record(6, &[u64::from(*bits)]),
                Const::Float(bits) => w.record(6, &[u64::from(*bits)]),
                Const::Aggregate(ids) => {
                    r.clear();
                    r.extend(ids.iter().map(|&i| const_id(i)));
                    w.record(7, &r);
                }
            }
        }
        w.exit();

        // Phis nothing reads are left out (one register per phi makes many).
        let live = self.live();

        // Blocks are laid out in reverse postorder, so every block follows
        // its forward predecessors (drivers take a branch to an earlier
        // block for a loop's back edge).
        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; self.blocks.len()];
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
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in post.iter().enumerate() {
            pos[b] = n as u64;
        }
        // An empty latch (only a branch back to its loop header) is folded
        // into its one predecessor, so the exiting block is the latch as in
        // DXC's loops; the AMD driver hangs on divergent loops otherwise.
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for &b in &post {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut fold = vec![None; self.blocks.len()];
        for &b in &post {
            let blk = &self.blocks[b];
            if let (Some(Term::Br(h)), true, [p]) = (
                blk.term,
                blk.phis.is_empty() && blk.body.is_empty(),
                &preds[b][..],
            ) && pos[h] < pos[b]
                && !succs(*p).contains(&h)
                // Not into the latch of another loop: one block would close
                // two loops (see `split_shared_latches`).
                && !succs(*p).iter().any(|&s| s != b && pos[s] <= pos[*p])
            {
                fold[b] = Some((*p, h));
            }
        }
        let layout: Vec<usize> = post.into_iter().filter(|&b| fold[b].is_none()).collect();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in layout.iter().enumerate() {
            pos[b] = n as u64;
        }
        // Branch targets and phi blocks through folded latches.
        let target = |t: usize| fold[t].map_or(pos[t], |(_, h)| pos[h]);
        let from = |b: usize| fold[b].map_or(pos[b], |(p, _)| pos[p]);

        // Instruction value ids, in layout order.
        let base = funcs + self.consts.len() as u32;
        let mut ids = vec![u32::MAX; self.insts.len()];
        let mut next = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                if !self.is_void(self.insts[i as usize].ty) {
                    ids[i as usize] = next;
                    next += 1;
                }
            }
        }
        let abs = |v: V| -> u32 {
            match v {
                V::Global(i) => i,
                V::Func(i) => globals + i,
                V::Const(i) => funcs + i,
                V::Inst(i) => {
                    let id = ids[i as usize];
                    assert_ne!(id, u32::MAX, "use of a void value");
                    id
                }
            }
        };

        w.enter(METADATA_BLOCK, 3);
        for m in &self.mds {
            match m {
                MdDef::Str(s) => w.record_bytes(1, &[], s.as_bytes()),
                MdDef::Value(ty, v) => w.record(2, &[u64::from(ty.0), u64::from(abs(*v))]),
                MdDef::Node(ops) => {
                    r.clear();
                    r.extend(ops.iter().map(|o| o.map_or(0, |m| u64::from(m.0) + 1)));
                    w.record(3, &r);
                }
            }
        }
        for (name, nodes) in &self.named {
            w.record_bytes(4, &[], name.as_bytes());
            r.clear();
            r.extend(nodes.iter().map(|m| u64::from(m.0)));
            w.record(10, &r);
        }
        w.exit();
        // The metadata kinds an LLVM 3.7 module declares, as DXC writes them.
        w.enter(METADATA_BLOCK, 3);
        for (id, kind) in [
            "dbg",
            "tbaa",
            "prof",
            "fpmath",
            "range",
            "tbaa.struct",
            "invariant.load",
            "alias.scope",
            "noalias",
            "nontemporal",
            "llvm.mem.parallel_loop_access",
            "nonnull",
            "dereferenceable",
            "dereferenceable_or_null",
        ]
        .into_iter()
        .enumerate()
        {
            w.record_bytes(6, &[id as u64], kind.as_bytes());
        }
        w.exit();

        w.enter(VALUE_SYMTAB_BLOCK, 4);
        let names = self.globals.iter().map(|g| &g.name);
        for (i, name) in names.chain(self.funcs.iter().map(|f| &f.name)).enumerate() {
            w.record_bytes(1, &[i as u64], name.as_bytes());
        }
        w.exit();

        let strict_fp = if self.fast_fp {
            self.strict_fp_insts()
        } else {
            Vec::new()
        };

        w.enter(FUNCTION_BLOCK, 4);
        w.record(1, &[layout.len() as u64]);
        let mut inst_id = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                let inst = &self.insts[i as usize];
                let rel = |v: V| {
                    let a = abs(v);
                    assert!(a < inst_id, "forward reference outside a phi");
                    u64::from(inst_id - a)
                };
                match &inst.op {
                    Op::Bin(op, a, b) => {
                        // Emit LLVM 3.7 `fast` (`0x1f`) on non-strict f32 arithmetic on AMD RDNA 4
                        // so the backend can fuse FMA/VOPD while keeping `SV_Position` / `SV_Depth*`
                        // / clip / cull / barycentrics backward cones, `isSpecialFloat` /
                        // `ord` / `uno` inputs, `fdiv`, non-finite sources, and `fsub -0.0, x`
                        // sign-bit negations strictly IEEE-exact.
                        // On AMD RDNA 2/3 (`amd_strict_fp()`) and NVIDIA/non-AMD
                        // (`nvidia_strict_fp()`, default ON), omit `UnsafeAlgebra` (0x01, which
                        // LLVM 3.7's BitcodeReader expands to full `fast` 0x1f), `nnan` (0x02),
                        // and `ninf` (0x04), emitting only `0x18` (`nsz | arcp`) so `amdxc64` and
                        // `ptxas`/`nvwgf2umx` keep NaN/Inf guards intact.
                        // Even on AMD RDNA 4 (`0x1f`), emit `0x18` on non-constant `fsub` when an
                        // operand is `Bin::Mul` so `amdxc64` cannot re-contract what
                        // `contract_non_strict_fmad` intentionally kept exact.
                        let is_fneg = *op == Bin::Sub && self.f32_value(*a) == Some(0.0);
                        if self.fast_fp
                            && !strict_fp[i as usize]
                            && !is_fneg
                            && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && matches!(op, Bin::Add | Bin::Sub | Bin::Mul)
                        {
                            let is_mul_op = |v: V| {
                                matches!(
                                    v,
                                    V::Inst(id)
                                        if matches!(
                                            self.insts[id as usize].op,
                                            Op::Bin(Bin::Mul, ..)
                                        )
                                )
                            };
                            let is_nonconst_fsub_mul = *op == Bin::Sub
                                && ((is_mul_op(*a) && self.f32_value(*b).is_none())
                                    || matches!(
                                        *b,
                                        V::Inst(id)
                                            if matches!(
                                                self.insts[id as usize].op,
                                                Op::Bin(Bin::Mul, x, y)
                                                    if self.f32_value(*a).is_none()
                                                        || (self.f32_value(x).is_none()
                                                            && self.f32_value(y).is_none())
                                            )
                                    ));
                            let fmf = if super::safe_fast_fp() || is_nonconst_fsub_mul {
                                0x18u64
                            } else {
                                0x1fu64
                            };
                            w.record(2, &[rel(*a), rel(*b), *op as u64, fmf]);
                        } else {
                            w.record(2, &[rel(*a), rel(*b), *op as u64]);
                        }
                    }
                    Op::Cast(op, v) => w.record(3, &[rel(*v), u64::from(inst.ty.0), *op as u64]),
                    Op::Cmp(p, a, b) => w.record(28, &[rel(*a), rel(*b), u64::from(*p)]),
                    Op::Select(c, t, f) => w.record(29, &[rel(*t), rel(*f), rel(*c)]),
                    Op::Extract(a, idx) => w.record(26, &[rel(*a), u64::from(*idx)]),
                    Op::Call(f, args) => {
                        r.clear();
                        r.extend([0, 1 << 15, u64::from(self.funcs[*f as usize].ty.0)]);
                        r.push(rel(V::Func(*f)));
                        r.extend(args.iter().map(|&a| rel(a)));
                        w.record(34, &r);
                    }
                    Op::Phi(incoming) => {
                        r.clear();
                        r.push(u64::from(inst.ty.0));
                        for &(v, b) in incoming {
                            r.push(signed(i64::from(inst_id) - i64::from(abs(v))));
                            r.push(from(b));
                        }
                        w.record(16, &r);
                    }
                    Op::Gep(ty, p, idx) => {
                        r.clear();
                        r.extend([0, u64::from(ty.0), rel(*p)]);
                        r.extend(idx.iter().map(|&i| rel(i)));
                        w.record(43, &r);
                    }
                    // Alignment 4 (log2 + 1), not volatile.
                    Op::Load(p) => w.record(20, &[rel(*p), u64::from(inst.ty.0), 3, 0]),
                    Op::Store(p, v) => w.record(44, &[rel(*p), rel(*v), 3, 0]),
                    // Sequentially consistent, across threads.
                    Op::AtomicRmw(op, p, v) => {
                        w.record(38, &[rel(*p), rel(*v), *op as u64, 0, 6, 1])
                    }
                    Op::CmpXchg(p, c, n) => {
                        w.record(46, &[rel(*p), rel(*c), rel(*n), 0, 6, 1, 6, 0]);
                    }
                }
                if !self.is_void(inst.ty) {
                    inst_id += 1;
                }
            }
            match b.term.expect("unterminated block") {
                Term::Ret => w.record(10, &[]),
                Term::Br(t) => w.record(11, &[target(t)]),
                Term::CondBr(c, t, f) => {
                    let a = abs(c);
                    assert!(a < inst_id);
                    w.record(11, &[target(t), target(f), u64::from(inst_id - a)]);
                }
            }
        }
        w.exit();
        w.exit();
        w.finish()
    }
}

const MODULE_BLOCK: u64 = 8;
const PARAMATTR_BLOCK: u64 = 9;
const PARAMATTR_GROUP_BLOCK: u64 = 10;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const VALUE_SYMTAB_BLOCK: u64 = 14;
const METADATA_BLOCK: u64 = 15;
const TYPE_BLOCK: u64 = 17;

/// Calls `f` with every value `op` reads, in operand order.
fn for_each_operand(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(*a);
            f(*b);
            f(*c);
        }
        Op::Call(_, args) => args.iter().copied().for_each(f),
        Op::Phi(inc) => inc.iter().for_each(|x| f(x.0)),
        Op::Gep(_, p, idx) => {
            f(*p);
            idx.iter().copied().for_each(f);
        }
    }
}

fn map_operands(op: &mut Op, mut f: impl FnMut(&mut V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(a);
            f(b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(a);
            f(b);
            f(c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(f),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| f(&mut x.0)),
        Op::Gep(_, p, idx) => {
            f(p);
            idx.iter_mut().for_each(f);
        }
    }
}

/// A block's successors (at most two), without allocating.
struct Succs {
    to: [usize; 2],
    len: usize,
}

impl std::ops::Deref for Succs {
    type Target = [usize];
    fn deref(&self) -> &[usize] {
        &self.to[..self.len]
    }
}

fn successors(term: Option<Term>) -> Succs {
    match term {
        Some(Term::Br(t)) => Succs { to: [t, 0], len: 1 },
        Some(Term::CondBr(_, t, f)) => Succs { to: [t, f], len: 2 },
        _ => Succs { to: [0, 0], len: 0 },
    }
}

/// LLVM's signed VBR operand: magnitude shifted left, sign in bit 0.
fn signed(v: i64) -> u64 {
    if v >= 0 {
        (v as u64) << 1
    } else {
        (v.unsigned_abs() << 1) | 1
    }
}

/// The bitstream: little-endian 32-bit words filled from bit 0.
#[derive(Default)]
struct Writer {
    words: Vec<u32>,
    cur: u64,
    bits: u32,
    /// Per open block: abbreviation width, index of its length word.
    stack: Vec<(u32, usize)>,
}

impl Writer {
    fn with_capacity(words: usize) -> Self {
        Self {
            words: Vec::with_capacity(words),
            cur: 0,
            bits: 0,
            stack: Vec::with_capacity(4),
        }
    }

    #[inline]
    fn width(&self) -> u32 {
        self.stack.last().map_or(2, |b| b.0)
    }

    #[inline]
    fn emit(&mut self, v: u64, width: u32) {
        debug_assert!(width <= 32 && (width == 64 || v >> width == 0));
        self.cur |= v << self.bits;
        self.bits += width;
        if self.bits >= 32 {
            self.words.push(self.cur as u32);
            self.cur >>= 32;
            self.bits -= 32;
        }
    }

    #[inline]
    fn vbr(&mut self, mut v: u64, width: u32) {
        let hi = 1u64 << (width - 1);
        if v < hi {
            self.emit(v, width);
            return;
        }
        while v >= hi {
            self.emit((v & (hi - 1)) | hi, width);
            v >>= width - 1;
        }
        self.emit(v, width);
    }

    fn align(&mut self) {
        if self.bits > 0 {
            self.words.push(self.cur as u32);
            self.cur = 0;
            self.bits = 0;
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.emit(u64::from(x), 8);
        }
    }

    fn enter(&mut self, id: u64, width: u32) {
        self.emit(1, self.width()); // ENTER_SUBBLOCK
        self.vbr(id, 8);
        self.vbr(u64::from(width), 4);
        self.align();
        self.words.push(0);
        self.stack.push((width, self.words.len()));
    }

    fn exit(&mut self) {
        self.emit(0, self.width()); // END_BLOCK
        self.align();
        let (_, start) = self.stack.pop().expect("open block");
        self.words[start - 1] = (self.words.len() - start) as u32;
    }

    /// An unabbreviated record.
    fn record(&mut self, code: u64, ops: &[u64]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr(ops.len() as u64, 6);
        for &o in ops {
            self.vbr(o, 6);
        }
    }

    /// An unabbreviated record with `prefix` operands followed by raw bytes
    /// encoded as VBR6 operands (bit-exact with `chars()` without allocating).
    fn record_bytes(&mut self, code: u64, prefix: &[u64], bytes: &[u8]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr((prefix.len() + bytes.len()) as u64, 6);
        for &o in prefix {
            self.vbr(o, 6);
        }
        for &b in bytes {
            self.vbr(u64::from(b), 6);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for &w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_record_bytes_and_finish_match_reference() {
        let payloads: &[(&[u64], &[u8])] = &[
            (&[], b""),
            (&[], b"dxil-ms-dx"),
            (&[0], b"dbg"),
            (&[42, 999], b"dx.op.rawBufferLoad.i32"),
            (
                &[],
                b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
            ),
        ];
        for &(prefix, bytes) in payloads {
            let mut w_new = Writer::with_capacity(16);
            w_new.enter(MODULE_BLOCK, 3);
            w_new.record_bytes(6, prefix, bytes);
            w_new.exit();
            let got = w_new.finish();

            let mut w_ref = Writer::default();
            w_ref.enter(MODULE_BLOCK, 3);
            let mut ops = prefix.to_vec();
            ops.extend(bytes.iter().map(|&b| u64::from(b)));
            w_ref.record(6, &ops);
            w_ref.exit();
            w_ref.align();
            let expected: Vec<u8> = w_ref.words.iter().flat_map(|w| w.to_le_bytes()).collect();
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn primitive_type_cache_preserves_insertion_order_and_single_latches() {
        let mut m = Module::default();
        let f = m.float();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let i8t = m.int(8);
        let void = m.void();
        assert_eq!(m.types, vec![TypeDef::Float, TypeDef::Int(32), TypeDef::Int(1), TypeDef::Int(8), TypeDef::Void]);
        assert_eq!(m.float(), f);
        assert_eq!(m.int(32), i32t);
        assert_eq!(m.int(1), i1t);
        assert_eq!(m.int(8), i8t);
        assert_eq!(m.void(), void);

        // Nested loop with shared latch (triggers split_shared_latches + unify_latches).
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let _main = m.function("main", fty, None, true);
        let entry = m.new_block();
        let outer = m.new_block();
        let inner = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        let zero = m.i32(0);
        let one = m.i32(1);
        let p_outer = m.phi(outer, i32t);
        let p_inner = m.phi(inner, i32t);
        let next = m.bin(latch, Bin::Add, p_inner, one);
        let c1 = m.cmp(latch, pred::IULT, next, one);
        let c2 = m.cmp(outer, pred::EQ, p_outer, zero);
        m.terminate(entry, Term::Br(outer));
        m.terminate(outer, Term::CondBr(c2, inner, exit));
        m.terminate(inner, Term::Br(latch));
        m.terminate(latch, Term::CondBr(c1, inner, outer));
        m.terminate(exit, Term::Ret);
        m.set_phi(p_outer, vec![(zero, entry), (next, latch)]);
        m.set_phi(p_inner, vec![(p_outer, outer), (next, latch)]);

        m.single_latches();
        let bytes = m.write();
        assert!(bytes.starts_with(b"BC\xC0\xDE"));
    }
}

#[cfg(test)]
mod edge_block_tests {
    use super::*;

    #[test]
    fn empty_edge_blocks_are_left_out() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        let f = m.function("dx.op.synthetic", fty, Some(Attr::ReadNone), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let (b0, e1, b2, e2, j, e3, k) = (
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
        );
        let (zero, one) = (m.i32(0), m.i32(1));
        let c = m.cmp(b0, pred::EQ, zero, one);
        m.terminate(b0, Term::CondBr(c, e1, b2));
        m.terminate(e1, Term::Br(j));
        let x = m.call(b2, f, vec![zero, one]);
        m.terminate(b2, Term::Br(e2));
        m.terminate(e2, Term::Br(j));
        let p = m.phi(j, i32t);
        m.set_phi(p, vec![(zero, e1), (x, e2)]);
        // j also reaches k directly: its edge block on the other side stays
        m.terminate(j, Term::CondBr(c, e3, k));
        m.terminate(e3, Term::Br(k));
        let q = m.phi(k, i32t);
        m.set_phi(q, vec![(p, e3), (one, j)]);
        let _ = m.call(k, f, vec![q, p]);
        m.terminate(k, Term::Ret);
        m.skip_empty_edges();
        assert!(matches!(m.blocks[b0].term, Some(Term::CondBr(_, t, f)) if t == j && f == b2));
        assert!(matches!(m.blocks[b2].term, Some(Term::Br(t)) if t == j));
        let V::Inst(pi) = p else { unreachable!() };
        let Op::Phi(inc) = &m.insts[pi as usize].op else { panic!() };
        assert_eq!(inc.iter().map(|&(_, b)| b).collect::<Vec<_>>(), [b0, b2]);
        assert!(matches!(m.blocks[j].term, Some(Term::CondBr(_, t, f)) if t == e3 && f == k));
        assert!(matches!(m.blocks[e3].term, Some(Term::Br(t)) if t == k));
        let _ = m.write();
    }
}

#[cfg(test)]
mod pixel_discard_tests {
    use super::*;

    fn module_with_discard() -> (Module, V) {
        let mut module = Module::default();
        let void = module.void();
        let main_ty = module.func_ty(void, vec![]);
        let _ = module.ptr(main_ty);
        module.function("main", main_ty, None, true);

        let i32_ty = module.int(32);
        let i1_ty = module.int(1);
        let discard_ty = module.func_ty(void, vec![i32_ty, i1_ty]);
        let _ = module.ptr(discard_ty);
        let discard = module.function("dx.op.discard", discard_ty, Some(Attr::NoUnwind), false);
        (module, discard)
    }

    fn declare_void_fn(module: &mut Module, name: &str) -> V {
        let void = module.void();
        let ty = module.func_ty(void, vec![]);
        let _ = module.ptr(ty);
        module.function(name, ty, Some(Attr::NoUnwind), false)
    }

    fn reachable_returns(module: &Module) -> Vec<usize> {
        let (rpo, _, _) = module.analyze();
        rpo.into_iter()
            .filter(|&block| matches!(module.blocks[block].term, Some(Term::Ret)))
            .collect()
    }

    #[test]
    fn merges_multiple_returns_and_or_combines_discard_conditions() {
        let (mut module, discard) = module_with_discard();
        let store_output = declare_void_fn(&mut module, "dx.op.storeOutput.f32");
        let entry = module.new_block();
        let early = module.new_block();
        let middle = module.new_block();
        let normal = module.new_block();
        let opcode = module.i32(82);
        let zero = module.i32(0);
        let one = module.i32(1);
        let first = module.cmp(entry, pred::EQ, zero, one);
        let second = module.cmp(entry, pred::NE, zero, one);
        module.terminate(entry, Term::CondBr(first, early, middle));

        let always = module.bool(true);
        module.call(early, discard, vec![opcode, first]);
        module.call(early, discard, vec![opcode, always]);
        module.terminate(early, Term::Ret);

        let conditional = module.new_block();
        module.terminate(middle, Term::CondBr(second, conditional, normal));
        module.call(conditional, discard, vec![opcode, first]);
        module.call(conditional, discard, vec![opcode, first]);
        module.call(conditional, discard, vec![opcode, second]);
        module.call(conditional, store_output, vec![]);
        module.terminate(conditional, Term::Ret);
        let never = module.bool(false);
        module.call(normal, discard, vec![opcode, never]);
        module.call(normal, store_output, vec![]);
        module.terminate(normal, Term::Ret);

        assert_eq!(module.unify_pixel_discards(), 6);
        assert_eq!(module.blocks[normal].body.len(), 1);
        let returns = reachable_returns(&module);
        assert_eq!(returns.len(), 1);
        let exit = returns[0];
        assert_eq!(module.blocks[exit].phis.len(), 1);
        let phi = module.blocks[exit].phis[0];
        let Op::Phi(incoming) = &module.insts[phi as usize].op else {
            panic!("expected unified discard phi");
        };
        assert_eq!(incoming.len(), 3);
        let early_condition = incoming
            .iter()
            .find(|&&(_, block)| block == early)
            .unwrap()
            .0;
        assert_eq!(module.int_value(early_condition), Some(-1));
        let normal_condition = incoming
            .iter()
            .find(|&&(_, block)| block == normal)
            .unwrap()
            .0;
        assert_eq!(module.int_value(normal_condition), Some(0));
        let combined = incoming
            .iter()
            .find(|&&(_, block)| block == conditional)
            .unwrap()
            .0;
        let V::Inst(or_id) = combined else {
            panic!("expected combined OR condition");
        };
        assert!(matches!(
            module.insts[or_id as usize].op,
            Op::Bin(Bin::Or, left, right) if left == first && right == second
        ));
        assert_eq!(module.blocks[exit].body.len(), 1);
        assert!(!module.write().is_empty());
    }

    #[test]
    fn one_return_is_left_unchanged() {
        let (mut module, discard) = module_with_discard();
        let block = module.new_block();
        let opcode = module.i32(82);
        let always = module.bool(true);
        module.call(block, discard, vec![opcode, always]);
        module.terminate(block, Term::Ret);

        assert_eq!(module.unify_pixel_discards(), 0);
        assert_eq!(module.blocks.len(), 1);
        assert_eq!(module.blocks[block].body.len(), 1);
    }

    #[test]
    fn entry_only_discard_is_left_unchanged() {
        let (mut module, discard) = module_with_discard();
        let entry = module.new_block();
        let first_return = module.new_block();
        let second_return = module.new_block();
        let opcode = module.i32(82);
        let zero = module.i32(0);
        let condition = module.cmp(entry, pred::EQ, zero, zero);
        module.call(entry, discard, vec![opcode, condition]);
        module.terminate(entry, Term::CondBr(condition, first_return, second_return));
        module.terminate(first_return, Term::Ret);
        module.terminate(second_return, Term::Ret);

        assert_eq!(module.unify_pixel_discards(), 0);
        assert_eq!(module.blocks.len(), 3);
        assert_eq!(reachable_returns(&module).len(), 2);
    }

    #[test]
    fn blocks_with_memory_or_wave_effects_after_discard_are_not_rewritten() {
        let (mut module, discard) = module_with_discard();
        let buffer_store = declare_void_fn(&mut module, "dx.op.rawBufferStore.i32");
        let void = module.void();
        let wave_ty = module.func_ty(void, vec![]);
        let _ = module.ptr(wave_ty);
        let wave_op = module.function(
            "dx.op.waveActiveBallot",
            wave_ty,
            Some(Attr::ReadNone),
            false,
        );
        let entry = module.new_block();
        let buffer = module.new_block();
        let middle = module.new_block();
        let wave = module.new_block();
        let middle2 = module.new_block();
        let clean = module.new_block();
        let normal = module.new_block();
        let opcode = module.i32(82);
        let always = module.bool(true);
        let zero = module.i32(0);
        let condition = module.cmp(entry, pred::EQ, zero, zero);

        module.terminate(entry, Term::CondBr(condition, buffer, middle));
        module.call(buffer, discard, vec![opcode, always]);
        module.call(buffer, buffer_store, vec![]);
        module.terminate(buffer, Term::Ret);

        module.terminate(middle, Term::CondBr(condition, wave, middle2));
        module.call(wave, discard, vec![opcode, always]);
        module.call(wave, wave_op, vec![]);
        module.terminate(wave, Term::Ret);

        module.terminate(middle2, Term::CondBr(condition, clean, normal));
        module.call(clean, discard, vec![opcode, always]);
        module.terminate(clean, Term::Ret);
        module.terminate(normal, Term::Ret);

        assert_eq!(module.unify_pixel_discards(), 1);
        assert!(matches!(module.blocks[buffer].term, Some(Term::Ret)));
        assert_eq!(module.blocks[buffer].body.len(), 2);
        assert!(matches!(module.blocks[wave].term, Some(Term::Ret)));
        assert_eq!(module.blocks[wave].body.len(), 2);
        assert!(matches!(module.blocks[clean].term, Some(Term::Br(_))));
        assert!(matches!(module.blocks[normal].term, Some(Term::Br(_))));
        assert_eq!(reachable_returns(&module).len(), 3);
        assert!(!module.write().is_empty());
    }

    /// Decodes every `FUNC_CODE_INST_BINOP` (record code 2 inside `FUNCTION_BLOCK`) from
    /// an unabbreviated LLVM 3.7 bitcode stream produced by [`Module::write`], returning
    /// `(opcode, optional_fmf_flags)` for each binary instruction.
    fn decode_binop_fmf(bc: &[u8]) -> Vec<(u64, Option<u64>)> {
        assert!(bc.starts_with(b"BC\xc0\xde"), "invalid bitcode magic");
        let words: Vec<u32> = bc[4..]
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        struct Reader<'a> {
            words: &'a [u32],
            wi: usize,
            cur: u64,
            bits: u32,
        }
        impl<'a> Reader<'a> {
            fn read(&mut self, n: u32) -> u64 {
                while self.bits < n {
                    self.cur |= u64::from(self.words[self.wi]) << self.bits;
                    self.wi += 1;
                    self.bits += 32;
                }
                let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
                let out = self.cur & mask;
                self.cur >>= n;
                self.bits -= n;
                out
            }
            fn vbr(&mut self, width: u32) -> u64 {
                let hi = 1u64 << (width - 1);
                let mut val = 0u64;
                let mut shift = 0u32;
                loop {
                    let piece = self.read(width);
                    val |= (piece & (hi - 1)) << shift;
                    if piece & hi == 0 {
                        return val;
                    }
                    shift += width - 1;
                }
            }
            fn align32(&mut self) {
                self.cur = 0;
                self.bits = 0;
            }
            fn at_end(&self) -> bool {
                self.wi >= self.words.len() && self.bits == 0
            }
        }
        let mut r = Reader { words: &words, wi: 0, cur: 0, bits: 0 };
        let mut stack: Vec<(u64, u32)> = vec![(0, 2)]; // (block_id, abbrev_width)
        let mut out = Vec::new();
        while !r.at_end() && !stack.is_empty() {
            let &(block_id, width) = stack.last().unwrap();
            let abbrev = r.read(width);
            match abbrev {
                0 => {
                    // END_BLOCK
                    r.align32();
                    stack.pop();
                }
                1 => {
                    // ENTER_SUBBLOCK
                    let id = r.vbr(8);
                    let new_width = r.vbr(4) as u32;
                    r.align32();
                    let _block_words = r.read(32);
                    stack.push((id, new_width));
                }
                3 => {
                    // UNABBREV_RECORD
                    let code = r.vbr(6);
                    let nops = r.vbr(6) as usize;
                    let mut ops = Vec::with_capacity(nops);
                    for _ in 0..nops {
                        ops.push(r.vbr(6));
                    }
                    if block_id == FUNCTION_BLOCK && code == 2 {
                        let opcode = ops[2];
                        let fmf = ops.get(3).copied();
                        out.push((opcode, fmf));
                    }
                }
                other => panic!("unexpected abbrev id {other} in bitcode stream"),
            }
        }
        out
    }

    #[test]
    fn amd_strict_fp_emits_safe_fmf_on_rdna23_and_full_fast_on_rdna4() {
        let build_shader = || {
            let mut s = crate::emit::shader::Shader::new(false);
            s.threads = Some([1, 1, 1]);
            s.user_data = 1;
            let ud = s.user_data_handle();
            let (e, i32t, f32t) = (s.entry, s.t.i32, s.t.f32);
            let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![f32t; 4]);
            let (k0, k4) = (s.m.i32(0), s.m.i32(4));
            let cb = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, k0]);
            let fa = s.m.extract(e, cb, 0);
            let fb = s.m.extract(e, cb, 1);
            // Independent fmul and fadd (no FMad contraction) so both binops survive Shader::finish().
            let prod = s.m.bin(e, Bin::Mul, fa, fb);
            let sum = s.m.bin(e, Bin::Add, fa, fb);
            let uav = s.root_uav_handle(0);
            let undef_i = s.m.undef(i32t);
            let undef_f = s.m.undef(f32t);
            let mask3 = s.m.i8(3);
            s.op(
                e,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[uav, k0, undef_i, prod, sum, undef_f, undef_f, mask3, k4],
            );
            s.m.terminate(e, Term::Ret);
            s
        };
        let emit_under = |amd: bool,
                          rdna4: bool,
                          amd_fast_env: Option<bool>,
                          nv_strict_env: Option<bool>|
         -> (Vec<u8>, Vec<u8>) {
            let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(amd));
            let prev_r4 = crate::emit::lower::TEST_HOST_AMD_RDNA4.replace(Some(rdna4));
            let prev_env = crate::emit::TEST_AMD_FAST_FP.replace(Some(amd_fast_env));
            let prev_nv = crate::emit::TEST_NVIDIA_STRICT_FP.replace(Some(nv_strict_env));
            let prev_sel = crate::emit::TEST_SELECTIVE_FAST_FP.replace(Some(true));
            let container = build_shader().finish();
            crate::emit::TEST_SELECTIVE_FAST_FP.set(prev_sel);
            crate::emit::TEST_NVIDIA_STRICT_FP.set(prev_nv);
            crate::emit::TEST_AMD_FAST_FP.set(prev_env);
            crate::emit::lower::TEST_HOST_AMD_RDNA4.set(prev_r4);
            crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
            let parsed = crate::dxbc::Container::parse(&container).expect("valid DXBC container");
            let dxil_part = parsed.part(crate::dxbc::FourCC::DXIL).expect("DXIL part").data;
            // DXIL part header: 8-byte ProgramHeader + 16-byte BitcodeHeader
            // (magic 4, version 4, bitcode_offset @ 16..20 relative to +8, bitcode_size @ 20..24).
            let bc_offset = u32::from_le_bytes(dxil_part[16..20].try_into().unwrap()) as usize + 8;
            let bc_size = u32::from_le_bytes(dxil_part[20..24].try_into().unwrap()) as usize;
            let raw_bc = dxil_part[bc_offset..bc_offset + bc_size].to_vec();
            (raw_bc, container)
        };
        let (non_amd_bc, mut non_amd_dxil) = emit_under(false, false, None, None);
        let (non_amd_optout_bc, _) = emit_under(false, false, None, Some(false));
        let (rdna4_bc, mut rdna4_dxil) = emit_under(true, true, None, None);
        let (rdna23_bc, mut rdna23_dxil) = emit_under(true, false, None, None);
        let (rdna4_forced_strict_bc, _) = emit_under(true, true, Some(false), None);
        let (rdna23_forced_fast_bc, _) = emit_under(true, false, Some(true), None);

        let non_amd_ops = decode_binop_fmf(&non_amd_bc);
        let non_amd_optout_ops = decode_binop_fmf(&non_amd_optout_bc);
        let rdna4_ops = decode_binop_fmf(&rdna4_bc);
        let rdna23_ops = decode_binop_fmf(&rdna23_bc);
        assert_eq!(non_amd_ops.len(), 2, "expected fmul + fadd binops in finished DXIL");
        for &(op, fmf) in &non_amd_ops {
            assert_eq!(
                fmf,
                Some(0x18),
                "non-AMD (NVIDIA) default binop {op} MUST emit safe 0x18 (nsz | arcp), got {fmf:#x?}"
            );
        }
        for &(op, fmf) in &non_amd_optout_ops {
            assert_eq!(
                fmf,
                Some(0x1f),
                "non-AMD with LARP_NVIDIA_STRICT_FP=0 binop {op} must emit full fast 0x1f"
            );
        }
        for &(op, fmf) in &rdna4_ops {
            assert_eq!(fmf, Some(0x1f), "RDNA 4 binop {op} must emit full fast 0x1f");
        }
        for &(op, fmf) in &rdna23_ops {
            assert_eq!(
                fmf,
                Some(0x18),
                "RDNA 2/3 binop {op} MUST emit 0x18 (nsz | arcp, without UnsafeAlgebra/NoNaNs/NoInfs), got {fmf:#x?}"
            );
        }

        assert_eq!(non_amd_bc, rdna23_bc, "NVIDIA default safe FMF (0x18) must match RDNA 2/3");
        assert_eq!(rdna4_bc, non_amd_optout_bc, "RDNA 4 must emit full fast-math (0x1f)");
        assert_ne!(rdna23_bc, rdna4_bc, "RDNA 2/3 must not emit full fast (0x1f)");
        assert_eq!(rdna4_forced_strict_bc, rdna23_bc, "LARP_AMD_FAST_FP=0 forces safe FMF on RDNA 4");
        assert_eq!(rdna23_forced_fast_bc, rdna4_bc, "LARP_AMD_FAST_FP=1 forces full fast (0x1f) on RDNA 2/3");

        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut non_amd_dxil).expect("non-AMD safe-FMF DXIL validation failed");
            v.validate(&mut rdna4_dxil).expect("RDNA 4 DXIL validation failed");
            v.validate(&mut rdna23_dxil).expect("RDNA 2/3 safe-FMF DXIL validation failed");
            if let Some(dxc) = crate::emit::validator::Validator::default_path()
                .map(|p| p.with_file_name("dxc.exe"))
                .filter(|p| p.exists())
            {
                let tmp_root = std::env::var_os("CARGO_TARGET_DIR")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir);
                struct TempFileGuard(std::path::PathBuf);
                impl Drop for TempFileGuard {
                    fn drop(&mut self) {
                        let _ = std::fs::remove_file(&self.0);
                    }
                }
                let dump_ir = |tag: &str, bytes: &[u8]| -> String {
                    let path = tmp_root.join(format!("larp_fmf_check_{tag}_{}.dxil", std::process::id()));
                    let _cleanup = TempFileGuard(path.clone());
                    std::fs::write(&path, bytes).expect("write temp dxil");
                    let out = std::process::Command::new(&dxc)
                        .arg("-dumpbin")
                        .arg(&path)
                        .output()
                        .expect("run dxc -dumpbin");
                    assert!(out.status.success(), "dxc -dumpbin failed: {}", String::from_utf8_lossy(&out.stderr));
                    String::from_utf8_lossy(&out.stdout).into_owned()
                };
                let rdna23_ir = dump_ir("rdna23", &rdna23_dxil);
                let rdna4_ir = dump_ir("rdna4", &rdna4_dxil);
                let rdna23_ops_ir: Vec<&str> = rdna23_ir
                    .lines()
                    .filter(|l| l.contains("= fmul ") || l.contains("= fadd "))
                    .collect();
                assert_eq!(rdna23_ops_ir.len(), 2, "expected 2 float binops in dxc -dumpbin:\n{rdna23_ir}");
                for line in rdna23_ops_ir {
                    assert!(
                        line.contains("nsz arcp float")
                            && !line.contains(" fast ")
                            && !line.contains(" nnan ")
                            && !line.contains(" ninf "),
                        "RDNA 2/3 dxc -dumpbin must decode 0x18 as nsz arcp without fast/nnan/ninf: {line}"
                    );
                }
                let rdna4_ops_ir: Vec<&str> = rdna4_ir
                    .lines()
                    .filter(|l| l.contains("= fmul ") || l.contains("= fadd "))
                    .collect();
                assert_eq!(rdna4_ops_ir.len(), 2, "expected 2 float binops in dxc -dumpbin:\n{rdna4_ir}");
                for line in rdna4_ops_ir {
                    assert!(
                        line.contains(" fast float "),
                        "RDNA 4 dxc -dumpbin must decode 0x1f as fast: {line}"
                    );
                }
            }
        }
    }

    #[test]
    fn rdna4_nonconst_fsub_with_mul_emits_safe_0x18_fmf() {
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([1, 1, 1]);
        s.user_data = 1;
        let ud = s.user_data_handle();
        let (e, i32t, f32t) = (s.entry, s.t.i32, s.t.f32);
        let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![f32t; 4]);
        let (k0, k4, k16) = (s.m.i32(0), s.m.i32(4), s.m.i32(16));
        let cb = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, k0]);
        let a = s.m.extract(e, cb, 0);
        let b = s.m.extract(e, cb, 1);
        let c = s.m.extract(e, cb, 2);
        let one = s.m.f32(1.0f32.to_bits());

        // Non-constant fsub with Bin::Mul operands -> MUST emit 0x18 even on RDNA 4!
        let m1 = s.m.bin(e, Bin::Mul, a, b);
        let sub_lhs = s.m.bin(e, Bin::Sub, m1, c);
        let m2 = s.m.bin(e, Bin::Mul, b, c);
        let sub_rhs = s.m.bin(e, Bin::Sub, a, m2);
        let m3 = s.m.bin(e, Bin::Mul, a, c);
        let sub_one_mul = s.m.bin(e, Bin::Sub, one, m3);
        // Plain fsub without Mul operand & plain fadd -> stay 0x1f on RDNA 4!
        let plain_sub = s.m.bin(e, Bin::Sub, a, b);
        let plain_add = s.m.bin(e, Bin::Add, a, c);

        let uav = s.root_uav_handle(0);
        let undef_i = s.m.undef(i32t);
        let undef_f = s.m.undef(f32t);
        let m15 = s.m.i8(15);
        let m1 = s.m.i8(1);
        s.op(
            e,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k0, undef_i, sub_lhs, sub_rhs, sub_one_mul, plain_sub, m15, k4],
        );
        s.op(
            e,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, k16, undef_i, plain_add, undef_f, undef_f, undef_f, m1, k4],
        );
        s.m.terminate(e, Term::Ret);

        let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
        let prev_r4 = crate::emit::lower::TEST_HOST_AMD_RDNA4.replace(Some(true));
        let prev_env = crate::emit::TEST_AMD_FAST_FP.replace(Some(None));
        let prev_sel = crate::emit::TEST_SELECTIVE_FAST_FP.replace(Some(true));
        let mut container = s.finish();
        crate::emit::TEST_SELECTIVE_FAST_FP.set(prev_sel);
        crate::emit::TEST_AMD_FAST_FP.set(prev_env);
        crate::emit::lower::TEST_HOST_AMD_RDNA4.set(prev_r4);
        crate::emit::lower::TEST_HOST_AMD.set(prev_amd);

        let parsed = crate::dxbc::Container::parse(&container).expect("valid DXBC");
        let dxil_part = parsed.part(crate::dxbc::FourCC::DXIL).expect("DXIL part").data;
        let bc_offset = u32::from_le_bytes(dxil_part[16..20].try_into().unwrap()) as usize + 8;
        let bc_size = u32::from_le_bytes(dxil_part[20..24].try_into().unwrap()) as usize;
        let ops = decode_binop_fmf(&dxil_part[bc_offset..bc_offset + bc_size]);
        // Bin::Sub = 1, Bin::Mul = 2, Bin::Add = 0.
        let sub_fmfs: Vec<Option<u64>> = ops.iter().filter(|&&(op, _)| op == 1).map(|&(_, f)| f).collect();
        let add_fmfs: Vec<Option<u64>> = ops.iter().filter(|&&(op, _)| op == 0).map(|&(_, f)| f).collect();
        let mul_fmfs: Vec<Option<u64>> = ops.iter().filter(|&&(op, _)| op == 2).map(|&(_, f)| f).collect();
        assert_eq!(sub_fmfs, vec![Some(0x18), Some(0x18), Some(0x18), Some(0x1f)]);
        assert_eq!(add_fmfs, vec![Some(0x1f)]);
        assert_eq!(mul_fmfs, vec![Some(0x1f), Some(0x1f), Some(0x1f)]);

        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut container)
                .expect("RDNA 4 guarded fsub DXIL validation failed");
        }
    }

    #[test]
    fn strict_fp_insts_protects_sqrt_and_rsqrt_backward_cones() {
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.lds_dwords = 4;
        s.user_data = 1;
        let ud = s.user_data_handle();
        let (e, i32t, f32t) = (s.entry, s.t.i32, s.t.f32);
        let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![f32t; 4]);
        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let cb = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, k0]);
        let x = s.m.extract(e, cb, 0);
        let y = s.m.extract(e, cb, 1);
        let z = s.m.extract(e, cb, 2);
        let w = s.m.extract(e, cb, 3);
        let one = s.m.f32(1.0f32.to_bits());
        let zero_f = s.m.f32(0.0f32.to_bits());
        let scale = s.m.f32(255.0f32.to_bits());

        // 1. Subtractive quaternion W reconstruction feeding Sqrt(24): 1.0 - x*x - y*y -> STRICT!
        let xx = s.m.bin(e, Bin::Mul, x, x);
        let yy = s.m.bin(e, Bin::Mul, y, y);
        let rem1 = s.m.bin(e, Bin::Sub, one, xx);
        let rem2 = s.m.bin(e, Bin::Sub, rem1, yy);
        let _qw = s.op(e, "unary.f32", Attr::ReadNone, f32t, 24, &[rem2]);

        // 2. Non-provable radicand feeding Rsqrt(25): z*z + w (w may be negative) -> STRICT!
        let zz_strict = s.m.bin(e, Bin::Mul, z, z);
        let ambig_rad = s.m.bin(e, Bin::Add, zz_strict, w);
        let _inv_ambig = s.op(e, "unary.f32", Attr::ReadNone, f32t, 25, &[ambig_rad]);

        // 3. Provably non-negative radicands feeding Sqrt/Rsqrt -> MUST NOT be over-tainted!
        let ww = s.m.bin(e, Bin::Mul, w, w);
        let dot_nn = s.m.bin(e, Bin::Add, ww, ww);
        let _inv_len = s.op(e, "unary.f32", Attr::ReadNone, f32t, 25, &[dot_nn]);

        let clamped_sub = s.m.bin(e, Bin::Sub, w, z);
        let clamped_max = s.op(e, "binary.f32", Attr::ReadNone, f32t, 35, &[clamped_sub, zero_f]);
        let _sqrt_max = s.op(e, "unary.f32", Attr::ReadNone, f32t, 24, &[clamped_max]);

        let sat_arg = s.m.bin(e, Bin::Sub, z, w);
        let sat_v = s.op(e, "unary.f32", Attr::ReadNone, f32t, 7, &[sat_arg]);
        let _sqrt_sat = s.op(e, "unary.f32", Attr::ReadNone, f32t, 24, &[sat_v]);

        let abs_arg = s.m.bin(e, Bin::Sub, y, z);
        let abs_v = s.op(e, "unary.f32", Attr::ReadNone, f32t, 6, &[abs_arg]);
        let _sqrt_abs = s.op(e, "unary.f32", Attr::ReadNone, f32t, 24, &[abs_v]);

        let tid = s.op(e, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let u_f = s.m.cast(e, Cast::UiToFp, tid, f32t);
        let _sqrt_ui = s.op(e, "unary.f32", Attr::ReadNone, f32t, 24, &[u_f]);

        // 4. FpToUi(saturate(shade_mul) * 255.0): marks `* 255.0` strict, STOPS at `saturate`!
        let shade_mul = s.m.bin(e, Bin::Mul, y, w);
        let shade_sat = s.op(e, "unary.f32", Attr::ReadNone, f32t, 7, &[shade_mul]);
        let pack_mul = s.m.bin(e, Bin::Mul, shade_sat, scale);
        let _packed = s.m.cast(e, Cast::FpToUi, pack_mul, i32t);

        // 5. Log(23) / Frc(22) / Round(26) via LDS Op::Load MUST NOT taint unrelated LDS Op::Store!
        let lds = s.lds();
        let p0 = s.m.element(e, lds, k0);
        let p1 = s.m.element(e, lds, k1);
        let unrelated_mul = s.m.bin(e, Bin::Mul, x, z);
        let unrelated_bits = s.m.cast(e, Cast::Bitcast, unrelated_mul, i32t);
        s.m.store(e, p0, unrelated_bits);
        let loaded_i = s.m.load(e, p1);
        let loaded_f = s.m.cast(e, Cast::Bitcast, loaded_i, f32t);
        let lds_sub = s.m.bin(e, Bin::Sub, loaded_f, one);
        let _log_v = s.op(e, "unary.f32", Attr::ReadNone, f32t, 23, &[lds_sub]);

        // 6. Float-dataflow walk stops at rawBufferLoad (never taints load address arithmetic).
        let addr_f = s.m.bin(e, Bin::Add, x, w);
        let addr_i = s.m.cast(e, Cast::Bitcast, addr_f, i32t);
        let srv = s.root_srv_handle(0);
        let rload = s.raw_buffer_load_i32(e, srv, addr_i, 1, 4, true);
        let rval_i = s.m.extract(e, rload, 0);
        let rval = s.m.cast(e, Cast::Bitcast, rval_i, f32t);
        let frc_add = s.m.bin(e, Bin::Add, rval, one);
        let _frc_v = s.op(e, "unary.f32", Attr::ReadNone, f32t, 22, &[frc_add]);

        let strict = s.m.strict_fp_insts();
        let is_strict = |v: V| matches!(v, V::Inst(id) if strict[id as usize]);
        assert!(is_strict(xx), "x*x feeding subtractive Sqrt must be strict");
        assert!(is_strict(yy), "y*y feeding subtractive Sqrt must be strict");
        assert!(is_strict(rem1), "1 - x*x feeding Sqrt must be strict");
        assert!(is_strict(rem2), "(1 - x*x) - y*y feeding Sqrt must be strict");
        assert!(is_strict(zz_strict), "z*z feeding ambiguous Rsqrt(z*z + w) must be strict");
        assert!(is_strict(ambig_rad), "z*z + w feeding Rsqrt must be strict");

        assert!(!is_strict(ww), "w*w feeding non-negative Rsqrt(w*w + w*w) must NOT be strict");
        assert!(!is_strict(dot_nn), "w*w + w*w feeding Rsqrt must NOT be strict");
        assert!(!is_strict(clamped_sub), "FMax(>=0) radicand upstream must NOT be strict");
        assert!(!is_strict(sat_arg), "Saturate radicand upstream must NOT be strict");
        assert!(!is_strict(abs_arg), "FAbs radicand upstream must NOT be strict");

        assert!(is_strict(pack_mul), "mul directly feeding FpToUi must be strict");
        assert!(!is_strict(shade_mul), "shading mul behind Saturate must NOT be tainted by FpToUi");

        assert!(is_strict(lds_sub), "sub directly feeding Log(23) must be strict");
        assert!(
            !is_strict(unrelated_mul),
            "float-dataflow Log/Sqrt through Op::Load MUST NOT taint unrelated LDS Op::Store"
        );

        assert!(is_strict(frc_add), "add directly feeding Frc(22) must be strict");
        assert!(
            !is_strict(addr_f),
            "float-dataflow Frc(22) MUST NOT walk into rawBufferLoad address operands"
        );
    }

    #[test]
    fn known_align_handles_loop_phis_imad_zext_sext_imin_imax() {
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let entry = s.entry;
        let loop_b = s.m.new_block();
        let exit = s.m.new_block();
        let i16t = s.m.int(16);
        let i32t = s.t.i32;
        let (k0, k1, k2, k3, k4, k8, k16) = (
            s.m.i32(0),
            s.m.i32(1),
            s.m.i32(2),
            s.m.i32(3),
            s.m.i32(4),
            s.m.i32(8),
            s.m.i32(16),
        );
        let tid = s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let base16 = s.m.bin(entry, Bin::Shl, tid, k4);
        let base8 = s.m.bin(entry, Bin::Shl, tid, k3);
        let cond = s.m.cmp(entry, pred::NE, tid, k0);
        s.m.terminate(entry, Term::Br(loop_b));

        // 1. Loop induction phis with stride 16, 8, 4, 1.
        let p16 = s.m.phi(loop_b, i32t);
        let p8 = s.m.phi(loop_b, i32t);
        let p4 = s.m.phi(loop_b, i32t);
        let p1 = s.m.phi(loop_b, i32t);
        let n16 = s.m.bin(loop_b, Bin::Add, p16, k16);
        let n8 = s.m.bin(loop_b, Bin::Add, p8, k8);
        let n4 = s.m.bin(loop_b, Bin::Add, p4, k4);
        let n1 = s.m.bin(loop_b, Bin::Add, p1, k1);
        s.m.set_phi(p16, vec![(base16, entry), (n16, loop_b)]);
        s.m.set_phi(p8, vec![(base16, entry), (n8, loop_b)]);
        s.m.set_phi(p4, vec![(base16, entry), (n4, loop_b)]);
        s.m.set_phi(p1, vec![(base16, entry), (n1, loop_b)]);

        // 2. IMad(48) / UMad(49)
        let imad16 = s.op(loop_b, "tertiary.i32", Attr::ReadNone, i32t, 48, &[tid, k16, p16]);
        let umad8 = s.op(loop_b, "tertiary.i32", Attr::ReadNone, i32t, 49, &[tid, k8, p16]);
        let umad4 = s.op(loop_b, "tertiary.i32", Attr::ReadNone, i32t, 49, &[tid, k16, p4]);

        // 3. ZExt / SExt from i16
        let t16 = s.m.cast(loop_b, Cast::Trunc, tid, i16t);
        let k16_4 = s.m.int_const(i16t, 4);
        let k16_2 = s.m.int_const(i16t, 2);
        let sh16_4 = s.m.bin(loop_b, Bin::Shl, t16, k16_4);
        let sh16_2 = s.m.bin(loop_b, Bin::Shl, t16, k16_2);
        let zext16 = s.m.cast(loop_b, Cast::ZExt, sh16_4, i32t);
        let sext4 = s.m.cast(loop_b, Cast::SExt, sh16_2, i32t);

        // 4. IMax(37) / IMin(38)
        let imax16 = s.op(loop_b, "binary.i32", Attr::ReadNone, i32t, 37, &[p16, base16]);
        let imin8 = s.op(loop_b, "binary.i32", Attr::ReadNone, i32t, 38, &[p16, base8]);
        let _ = k2;
        s.m.terminate(loop_b, Term::CondBr(cond, loop_b, exit));
        s.m.terminate(exit, Term::Ret);

        assert_eq!(s.m.known_align(p16, 12), 16, "stride-16 loop phi must retain align=16");
        assert_eq!(s.m.known_align(p8, 12), 8, "stride-8 loop phi must retain align=8");
        assert_eq!(s.m.known_align(p4, 12), 4, "stride-4 loop phi must retain align=4");
        assert_eq!(s.m.known_align(p1, 12), 1, "stride-1 loop phi must degrade to align=1");
        assert_eq!(s.m.known_align(imad16, 12), 16, "IMad(tid, 16, align16) -> 16");
        assert_eq!(s.m.known_align(umad8, 12), 8, "UMad(tid, 8, align16) -> 8");
        assert_eq!(s.m.known_align(umad4, 12), 4, "UMad(tid, 16, align4) -> 4");
        assert_eq!(s.m.known_align(zext16, 12), 16, "ZExt(shl i16, 4) -> 16");
        assert_eq!(s.m.known_align(sext4, 12), 4, "SExt(shl i16, 2) -> 4");
        assert_eq!(s.m.known_align(imax16, 12), 16, "IMax(align16, align16) -> 16");
        assert_eq!(s.m.known_align(imin8, 12), 8, "IMin(align16, align8) -> 8");
    }
}
