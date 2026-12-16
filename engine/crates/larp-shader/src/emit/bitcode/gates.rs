//! Gates over work no lane takes (`LARP_SKIP_GATES`, bit 512 of `LARP_SHADER_OPT`).
//!
//! Ported from Ravana `ce50893`: a run of `Op::Select` instructions on one
//! condition whose chosen side is the only use of a pure side-effect-free cone
//! of work before them (explicit-LOD texture reads, buffer/cbuffer reads, and
//! ALU) moves into a dedicated block entered only when at least one lane in
//! the wave takes that side (`dx.op.waveAnyTrue`, opcode 113). The selects
//! stay inside the gated block so mixed waves keep exact per-lane selection,
//! and phis join the taken and skipped sides in the post-merge block.
//!
//! Strictly NON-PIXEL shaders only (`Shader::finish` skips `self.pixel`
//! unconditionally) so pixel helper lanes used by quad derivatives are never
//! skipped by `WaveActiveAnyTrue`.

use super::opt::Effect;
use super::{
    Attr, Bin, FxHashMap, FxHashSet, Inst, MdDef, Module, Op, Term, TypeDef, V, for_each_operand,
    successors,
};

/// The most selects on one condition a gate takes.
const MOST_SELECTS: usize = 16;

/// How many instructions before its selects a gate looks back through for
/// the work they take.
const MOST_LOOKED: usize = 192;

/// The most gates a program takes.
const MOST_GATES: usize = 16;

/// The most blocks a program may have for gates to be looked for in it.
const MOST_BLOCKS: usize = 2048;

/// The least weight of work a gate steps over.
const LEAST_WEIGHT: u32 = 24;

/// The least instructions of work that samples no texture a gate steps
/// over, unless it reads memory [`LEAST_READS`] times.
const LEAST_PLAIN: usize = 18;

/// The least reads of memory of work that samples no texture and is
/// shorter than [`LEAST_PLAIN`] a gate steps over.
const LEAST_READS: u32 = 3;

/// DXIL opcodes a gate may move, each with `(opcode, weight, what it reads)`:
/// explicit-LOD texture reads, buffer/cbuffer reads, and pure ALU.
/// Never includes implicit-LOD `Sample` (60), `SampleBias` (61), `SampleCmp` (64),
/// quad derivatives (83..=86), wave/quad ops, writes, atomics, or barriers.
const MOVABLE: [(i64, u32, Reads); 37] = [
    (62, 10, Reads::Texture),  // SampleLevel
    (63, 10, Reads::Texture),  // SampleGrad
    (65, 10, Reads::Texture),  // SampleCmpLevelZero
    (66, 10, Reads::Texture),  // TextureLoad
    (73, 10, Reads::Texture),  // TextureGather
    (74, 10, Reads::Texture),  // TextureGatherCmp
    (68, 4, Reads::Memory),    // BufferLoad
    (139, 4, Reads::Memory),   // RawBufferLoad
    (59, 2, Reads::Memory),    // CBufferLoadLegacy
    (46, 2, Reads::Nothing),   // FMad
    (47, 2, Reads::Nothing),   // Fma
    (12, 2, Reads::Nothing),   // Cos
    (13, 2, Reads::Nothing),   // Sin
    (21, 2, Reads::Nothing),   // Exp
    (23, 2, Reads::Nothing),   // Log
    (24, 2, Reads::Nothing),   // Sqrt
    (25, 2, Reads::Nothing),   // Rsqrt
    (6, 1, Reads::Nothing),    // FAbs
    (7, 1, Reads::Nothing),    // Saturate
    (8, 1, Reads::Nothing),    // IsNaN
    (9, 1, Reads::Nothing),    // IsInf
    (22, 1, Reads::Nothing),   // Frc
    (26, 1, Reads::Nothing),   // RoundNe
    (27, 1, Reads::Nothing),   // RoundNi
    (28, 1, Reads::Nothing),   // RoundPi
    (29, 1, Reads::Nothing),   // RoundZ
    (30, 1, Reads::Nothing),   // Bfrev
    (31, 1, Reads::Nothing),   // Countbits
    (32, 1, Reads::Nothing),   // FirstbitLo
    (33, 1, Reads::Nothing),   // FirstbitHi
    (34, 1, Reads::Nothing),   // FirstbitSHi
    (35, 1, Reads::Nothing),   // FMax
    (36, 1, Reads::Nothing),   // FMin
    (37, 1, Reads::Nothing),   // IMax
    (38, 1, Reads::Nothing),   // IMin
    (39, 1, Reads::Nothing),   // UMax
    (40, 1, Reads::Nothing),   // UMin
];

/// DXIL opcodes a gate may move with minimal weight (`1`, `Reads::Nothing`):
/// double/half conversions, resource dimensions, and descriptor handles.
const LIGHT: [i64; 8] = [
    101, // MakeDouble
    102, // SplitDouble
    130, // LegacyF32ToF16
    131, // LegacyF16ToF32
    72,  // GetDimensions
    216, // AnnotateHandle
    217, // CreateHandleFromBinding
    218, // CreateHandleFromHeap
];

/// What an instruction a gate may move reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reads {
    Nothing,
    Texture,
    Memory,
}

/// A gate candidate: the block of its selects, `[start..end)` in `block.body`,
/// their shared condition, the side the work is taken on, the work in execution
/// order, and its total weight.
#[derive(Debug)]
struct Gate {
    block: usize,
    start: usize,
    end: usize,
    condition: V,
    taken: bool,
    work: Vec<u32>,
    weight: u32,
}

impl Module {
    /// Puts pure select-only cones behind `dx.op.waveAnyTrue` (opcode 113) gates
    /// in non-pixel modules: at most one gate (the heaviest) per reachable block,
    /// up to [`MOST_GATES`] gates total, in modules of [`MOST_BLOCKS`] blocks or
    /// fewer. Returns the number of gates created.
    pub(crate) fn gate(&mut self) -> usize {
        let orig_blocks = self.blocks.len();
        if orig_blocks == 0 || orig_blocks > MOST_BLOCKS {
            return 0;
        }
        let reached = self.reached();
        let effects = self.effects();
        let reads = self.gate_reads();
        let mut made = 0;
        for block in 0..orig_blocks {
            if made == MOST_GATES {
                break;
            }
            if !reached[block] || self.blocks[block].term.is_none() {
                continue;
            }
            if let Some(gate) = self.heaviest_gate(block, &effects, &reads) {
                self.split_gate(gate);
                made += 1;
            }
        }
        made
    }

    /// How many times each instruction's value is read across all blocks' phis,
    /// bodies, terminators, and module metadata.
    fn gate_reads(&self) -> Vec<u32> {
        let mut reads = vec![0_u32; self.insts.len()];
        let mut count = |value: V| {
            if let V::Inst(at) = value
                && let Some(slot) = reads.get_mut(at as usize)
            {
                *slot = slot.saturating_add(1);
            }
        };
        for blk in &self.blocks {
            for &at in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[at as usize].op, &mut count);
            }
            if let Some(Term::CondBr(condition, ..)) = blk.term {
                count(condition);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                count(v);
            }
        }
        reads
    }

    /// Whether the select `at` produces a scalar value a DXIL phi may join.
    fn gate_joinable(&self, at: u32) -> bool {
        matches!(
            self.types[self.insts[at as usize].ty.0 as usize],
            TypeDef::Int(_) | TypeDef::Half | TypeDef::Float | TypeDef::Double
        )
    }

    /// The heaviest gate among runs of selects on one condition in `block`.
    fn heaviest_gate(&self, block: usize, effects: &[Effect], reads: &[u32]) -> Option<Gate> {
        let body = &self.blocks[block].body;
        let mut best: Option<Gate> = None;
        let mut start = 0;
        while start < body.len() {
            let Op::Select(condition @ V::Inst(_), ..) = self.insts[body[start] as usize].op else {
                start += 1;
                continue;
            };
            let mut end = start + 1;
            while end < body.len()
                && end - start < MOST_SELECTS
                && matches!(
                    self.insts[body[end] as usize].op,
                    Op::Select(other, ..) if other == condition
                )
            {
                end += 1;
            }
            if body[start..end].iter().all(|&at| self.gate_joinable(at)) {
                for taken in [true, false] {
                    let Some((work, weight)) =
                        self.gate_work(block, (start, end), taken, effects, reads)
                    else {
                        continue;
                    };
                    if best.as_ref().is_none_or(|gate| weight > gate.weight) {
                        best = Some(Gate {
                            block,
                            start,
                            end,
                            condition,
                            taken,
                            work,
                            weight,
                        });
                    }
                }
            }
            start = end;
        }
        best
    }

    /// Weight and read classification of instruction `at` if a gate may move it;
    /// `None` for writes, barriers, lane/wave ops, LDS/pointer loads, GEPs,
    /// phis, derivatives, and implicit-LOD samples.
    fn gate_movable(&self, at: u32, effects: &[Effect]) -> Option<(u32, Reads)> {
        let eff = self.class(effects, at);
        if eff.is_write() || eff == Effect::Lanes {
            return None;
        }
        match &self.insts[at as usize].op {
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, ..) => Some((2, Reads::Nothing)),
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..) => {
                Some((1, Reads::Nothing))
            }
            Op::Call(f, arguments) => {
                if !self.funcs[*f as usize].name.starts_with("dx.op.") {
                    return None;
                }
                let code = self.int_value(*arguments.first()?)?;
                if LIGHT.contains(&code) {
                    return Some((1, Reads::Nothing));
                }
                MOVABLE
                    .iter()
                    .find(|&&(operation, ..)| operation == code)
                    .map(|&(_, weight, reads)| (weight, reads))
            }
            _ => None,
        }
    }

    /// Backward pure cone feeding side `taken` of `body[start..end]` with zero
    /// outside uses and zero intervening unmovable instructions.
    fn gate_work(
        &self,
        block: usize,
        (start, end): (usize, usize),
        taken: bool,
        effects: &[Effect],
        reads: &[u32],
    ) -> Option<(Vec<u32>, u32)> {
        let body = &self.blocks[block].body;
        let run = &body[start..end];
        let mut wanted: FxHashMap<u32, u32> = FxHashMap::default();
        for &at in run {
            let Op::Select(_, if_true, if_false) = self.insts[at as usize].op else {
                return None;
            };
            let within = |value: V| matches!(value, V::Inst(read) if run.contains(&read));
            if within(if_true) || within(if_false) {
                return None;
            }
            if let V::Inst(chosen) = if taken { if_true } else { if_false } {
                *wanted.entry(chosen).or_default() += 1;
            }
        }
        let mut work = Vec::new();
        let (mut weight, mut textures, mut memory) = (0_u32, 0_u32, 0_u32);
        for &at in body[..start].iter().rev().take(MOST_LOOKED) {
            let Some((cost, read)) = self.gate_movable(at, effects) else {
                break;
            };
            if !wanted
                .get(&at)
                .is_some_and(|&w| reads.get(at as usize).copied() == Some(w))
            {
                continue;
            }
            work.push(at);
            weight = weight.saturating_add(cost);
            textures += u32::from(read == Reads::Texture);
            memory += u32::from(read != Reads::Nothing);
            for_each_operand(&self.insts[at as usize].op, |value| {
                if let V::Inst(read) = value {
                    *wanted.entry(read).or_default() += 1;
                }
            });
        }
        let worth = weight >= LEAST_WEIGHT
            && (textures > 0 || memory >= LEAST_READS || work.len() >= LEAST_PLAIN);
        worth.then(|| {
            work.reverse();
            (work, weight)
        })
    }

    /// Splits `gate.block` into `here -> (inside, after)`, `inside -> after`,
    /// moving `gate.work` and inner selects into `inside`, rewriting `selects`
    /// into `after.phis`, and updating successor phis from `here` to `after`.
    fn split_gate(&mut self, gate: Gate) {
        let here = gate.block;
        let inside = self.new_block();
        let after = self.new_block();
        let mut body = std::mem::take(&mut self.blocks[here].body);
        let later = body.split_off(gate.end);
        let selects = body.split_off(gate.start);
        let moved: FxHashSet<u32> = gate.work.iter().copied().collect();
        body.retain(|at| !moved.contains(at));
        self.blocks[here].body = body;
        self.blocks[inside].body = gate.work;

        let terminator = self.blocks[here].term.take();
        let mut succs: Vec<usize> = successors(terminator).iter().copied().collect();
        succs.sort_unstable();
        succs.dedup();
        for succ in succs {
            let phis: Vec<u32> = self.blocks[succ].phis.clone();
            for at in phis {
                if let Op::Phi(incoming) = &mut self.insts[at as usize].op {
                    for (_, from) in incoming.iter_mut().filter(|(_, from)| *from == here) {
                        *from = after;
                    }
                }
            }
        }
        self.blocks[after].term = terminator;

        let side = if gate.taken {
            gate.condition
        } else {
            let truth = self.bool(true);
            self.bin(here, Bin::Xor, gate.condition, truth)
        };
        let i1t = self.int(1);
        let any = self.emit_dx_op(here, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[side]);
        self.terminate(here, Term::CondBr(any, inside, after));

        for &at in &selects {
            let Inst { ty, op } = self.insts[at as usize].clone();
            let Op::Select(condition, if_true, if_false) = op else {
                continue;
            };
            let chosen = self.push(inside, ty, Op::Select(condition, if_true, if_false));
            let skipped = if gate.taken { if_false } else { if_true };
            self.insts[at as usize].op = Op::Phi(vec![(chosen, inside), (skipped, here)]);
        }
        self.terminate(inside, Term::Br(after));
        self.blocks[after].phis = selects;
        self.blocks[after].body = later;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Cast, pred};
    use crate::emit::shader::Shader;

    const STEPS: usize = 18;

    fn shared_module() -> (Module, usize, V) {
        let mut m = Module::default();
        let i32t = m.int(32);
        let arr = m.array(16, i32t);
        let lds = m.global("lds", arr, 3);
        let entry = m.new_block();
        (m, entry, lds)
    }

    fn read_lds_f32(m: &mut Module, block: usize, lds: V, at: u32) -> V {
        let idx = m.i32(at);
        let ptr = m.element(block, lds, idx);
        let word = m.load(block, ptr);
        let f32t = m.float();
        m.cast(block, Cast::Bitcast, word, f32t)
    }

    fn write_lds(m: &mut Module, block: usize, lds: V, at: u32, value: V) {
        let idx = m.i32(at);
        let ptr = m.element(block, lds, idx);
        let i32t = m.int(32);
        let bits = if m.type_of(value) == i32t {
            value
        } else {
            m.cast(block, Cast::Bitcast, value, i32t)
        };
        m.store(block, ptr, bits);
    }

    fn fused(
        m: &mut Module,
        block: usize,
        start: V,
        steps: usize,
        mut between: impl FnMut(&mut Module, usize, V),
    ) -> V {
        let f32t = m.float();
        let half = m.f32(0.5_f32.to_bits());
        let mut value = start;
        for step in 0..steps {
            value = m.emit_dx_op(block, "tertiary.f32", Attr::ReadNone, f32t, 46, &[value, half, start]);
            between(m, step, value);
        }
        value
    }

    fn lds_condition(m: &mut Module, block: usize, lds: V) -> V {
        let idx = m.i32(0);
        let ptr = m.element(block, lds, idx);
        let word = m.load(block, ptr);
        let seven = m.i32(7);
        m.cmp(block, pred::IULT, word, seven)
    }

    fn calls_in(m: &Module, block: usize) -> Vec<i64> {
        m.blocks[block]
            .body
            .iter()
            .filter_map(|&at| match &m.insts[at as usize].op {
                Op::Call(_, args) => args.first().and_then(|&v| m.int_value(v)),
                _ => None,
            })
            .collect()
    }

    fn selected(taken: bool, between: impl FnMut(&mut Module, usize, V)) -> (Module, usize, V) {
        let (mut m, entry, lds) = shared_module();
        let start = read_lds_f32(&mut m, entry, lds, 1);
        let cond = lds_condition(&mut m, entry, lds);
        let work = fused(&mut m, entry, start, STEPS, between);
        let zero = m.f32(0);
        let choice = if taken {
            m.select(entry, cond, work, zero)
        } else {
            m.select(entry, cond, zero, work)
        };
        write_lds(&mut m, entry, lds, 2, choice);
        m.terminate(entry, Term::Ret);
        (m, entry, cond)
    }

    #[test]
    fn a_cone_moves_behind_a_vote() {
        let (mut m, entry, cond) = selected(true, |_, _, _| {});
        let orig_blocks = m.blocks.len();
        assert_eq!(m.gate(), 1);
        assert_eq!(m.blocks.len(), orig_blocks + 2);
        let (inside, after) = (orig_blocks, orig_blocks + 1);
        let Some(Term::CondBr(any, if_true, if_false)) = m.blocks[entry].term else {
            panic!("entry block does not branch");
        };
        assert_eq!((if_true, if_false), (inside, after));
        let V::Inst(any_id) = any else {
            panic!("branch condition is not an instruction");
        };
        let Op::Call(_, args) = &m.insts[any_id as usize].op else {
            panic!("branch condition is not a call");
        };
        assert_eq!(m.int_value(args[0]), Some(113));
        assert_eq!(args[1], cond);
        assert_eq!(calls_in(&m, inside).len(), STEPS);
        let last = *m.blocks[inside].body.last().unwrap();
        assert!(matches!(m.insts[last as usize].op, Op::Select(c, ..) if c == cond));
        assert_eq!(m.blocks[after].phis.len(), 1);
        let first_phi = m.blocks[after].phis[0];
        let Op::Phi(incoming) = &m.insts[first_phi as usize].op else {
            panic!("after block does not start with a phi");
        };
        assert_eq!(incoming[0], (V::Inst(last), inside));
        assert_eq!(incoming[1].1, entry);
        assert!(calls_in(&m, entry).contains(&113));
    }

    #[test]
    fn the_other_side_votes_on_the_condition_turned_over() {
        let (mut m, entry, cond) = selected(false, |_, _, _| {});
        assert_eq!(m.gate(), 1);
        let turned = m.blocks[entry].body.iter().any(|&at| {
            matches!(m.insts[at as usize].op, Op::Bin(Bin::Xor, c, _) if c == cond)
        });
        assert!(turned);
    }

    #[test]
    fn writes_barriers_reads_waves_and_derivatives_stop_the_cone() {
        let stoppers: [fn(&mut Module, usize, V); 5] = [
            |m, block, value| write_lds(m, block, V::Global(0), 3, value),
            |m, block, _| {
                let voidt = m.void();
                let mode = m.i32(9);
                m.emit_dx_op(block, "barrier", Attr::NoDuplicate, voidt, 80, &[mode]);
            },
            |m, block, _| {
                let _ = read_lds_f32(m, block, V::Global(0), 4);
            },
            |m, block, value| {
                let f32t = m.float();
                m.emit_dx_op(
                    block,
                    "waveReadLaneFirst.f32",
                    Attr::NoUnwind,
                    f32t,
                    118,
                    &[value],
                );
            },
            |m, block, value| {
                let f32t = m.float();
                // Implicit-LOD sample (opcode 60) or quad derivative (opcode 83) MUST stop the cone.
                m.emit_dx_op(block, "unary.f32", Attr::ReadNone, f32t, 83, &[value]);
            },
        ];
        for (index, stop) in stoppers.into_iter().enumerate() {
            let (mut m, ..) = selected(true, |m, step, value| {
                if step == STEPS / 2 {
                    stop(m, 0, value);
                }
            });
            assert_eq!(m.gate(), 0, "stopper {index} must prevent gating");
        }
    }

    #[test]
    fn work_read_elsewhere_stays() {
        let mut kept = None;
        let (mut m, entry, _) = selected(true, |_, step, value| {
            if step == STEPS / 3 {
                kept = Some(value);
            }
        });
        let kept = kept.unwrap();
        let last = m.blocks[entry].term.take();
        write_lds(&mut m, entry, V::Global(0), 5, kept);
        m.blocks[entry].term = last;
        assert_eq!(m.gate(), 0);
    }

    #[test]
    fn a_gate_in_a_loop_moves_the_edge_back() {
        let (mut m, entry, lds) = shared_module();
        let looping = m.new_block();
        let done = m.new_block();
        m.terminate(entry, Term::Br(looping));
        let i32t = m.int(32);
        let round = m.phi(looping, i32t);
        let zero = m.i32(0);
        let start = read_lds_f32(&mut m, looping, lds, 1);
        let cond = lds_condition(&mut m, looping, lds);
        let work = fused(&mut m, looping, start, STEPS, |_, _, _| {});
        let nothing = m.f32(0);
        let choice = m.select(looping, cond, work, nothing);
        write_lds(&mut m, looping, lds, 2, choice);
        let one = m.i32(1);
        let next = m.bin(looping, Bin::Add, round, one);
        m.set_phi(round, vec![(zero, entry), (next, looping)]);
        let four = m.i32(4);
        let again = m.cmp(looping, pred::IULT, next, four);
        m.terminate(looping, Term::CondBr(again, looping, done));
        m.terminate(done, Term::Ret);
        let blocks = m.blocks.len();
        assert_eq!(m.gate(), 1);
        let after = blocks + 1;
        let V::Inst(round_id) = round else {
            panic!("round is not an instruction");
        };
        let Op::Phi(incoming) = &m.insts[round_id as usize].op else {
            panic!("round is not a phi");
        };
        assert_eq!(incoming.as_slice(), [(zero, entry), (next, after)]);
        assert_eq!(calls_in(&m, blocks).len(), STEPS);
    }

    #[test]
    fn compute_shader_with_skip_gate_validates_with_dxil_and_pixel_shader_never_gates() {
        let build_compute = |enable_gates: bool| -> Vec<u8> {
            let prev = crate::emit::TEST_SKIP_GATES.replace(Some(enable_gates));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let uav = s.root_uav_handle(0);
            let k0 = s.m.i32(0);
            let k1 = s.m.i32(1);
            let k2 = s.m.i32(2);
            let k3 = s.m.i32(3);
            let k4 = s.m.i32(4);
            let k64 = s.m.i32(64);
            let k2048 = s.m.i32(2048);
            let undef = s.m.undef(s.t.i32);
            let mask1 = s.m.i8(1);
            let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
            let first = s.raw_buffer_load_i32(b, uav, k0, 1, 4, true);
            let threshold = s.m.extract(b, first, 0);
            let below = s.m.cmp(b, pred::IULT, tid, threshold);
            let place = s.m.bin(b, Bin::Shl, tid, k2);
            let from = s.m.bin(b, Bin::Add, place, k64);
            let read = s.raw_buffer_load_i32(b, uav, from, 1, 4, true);
            let mut val = s.m.extract(b, read, 0);
            for _ in 0..STEPS {
                let tripled = s.m.bin(b, Bin::Mul, val, k3);
                val = s.m.bin(b, Bin::Add, tripled, k1);
            }
            let chosen = s.m.select(b, below, val, k0);
            let to = s.m.bin(b, Bin::Add, place, k2048);
            let voidt = s.t.void;
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                voidt,
                140,
                &[uav, to, undef, chosen, undef, undef, undef, mask1, k4],
            );
            s.m.terminate(b, Term::Ret);
            let dxil = s.finish();
            crate::emit::TEST_SKIP_GATES.set(prev);
            dxil
        };

        let mut gated = build_compute(true);
        let mut plain = build_compute(false);
        assert_ne!(
            gated, plain,
            "compute shader with heavy select-only cone must emit a WaveActiveAnyTrue gate when LARP_SKIP_GATES is ON"
        );

        #[cfg(windows)]
        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut gated)
                .expect("gated compute shader DXIL must pass dxil.dll validation");
            v.validate(&mut plain)
                .expect("ungated compute shader DXIL must pass dxil.dll validation");
        }

        // Pixel shaders MUST NEVER run skip gates even when LARP_SKIP_GATES is ON!
        let build_pixel = |enable_gates: bool| -> Vec<u8> {
            let prev = crate::emit::TEST_SKIP_GATES.replace(Some(enable_gates));
            let mut s = Shader::new(true);
            s.outputs = vec![crate::emit::container::SigElement {
                name: "SV_Target".to_owned(),
                index: 0,
                kind: 16,
                comp: 9,
                interp: 0,
                row: Some(0),
                col: 0,
                cols: 1,
                usage: 1,
                half: false,
            }];
            let b = s.entry;
            let srv = s.root_srv_handle(0);
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let k8 = s.m.i32(8);
            let r0 = s.raw_buffer_load_i32(b, srv, k0, 1, 4, true);
            let w0 = s.m.extract(b, r0, 0);
            let cond = s.m.cmp(b, pred::IULT, w0, k8);
            let r1 = s.raw_buffer_load_i32(b, srv, k4, 1, 4, true);
            let start_i = s.m.extract(b, r1, 0);
            let start = s.m.cast(b, Cast::Bitcast, start_i, s.t.f32);
            let half = s.m.f32(0.5_f32.to_bits());
            let mut val = start;
            for _ in 0..STEPS {
                val = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[val, half, start]);
            }
            let zero_f = s.m.f32(0);
            let chosen = s.m.select(b, cond, val, zero_f);
            let voidt = s.t.void;
            let c0 = s.m.i8(0);
            s.op(b, "storeOutput.f32", Attr::NoUnwind, voidt, 5, &[k0, k0, c0, chosen]);
            s.m.terminate(b, Term::Ret);
            let dxil = s.finish();
            crate::emit::TEST_SKIP_GATES.set(prev);
            dxil
        };

        let mut ps_on = build_pixel(true);
        let ps_off = build_pixel(false);
        assert_eq!(
            ps_on, ps_off,
            "pixel shader MUST NEVER run WaveActiveAnyTrue skip gates (protects quad helper lanes)"
        );
        #[cfg(windows)]
        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut ps_on)
                .expect("pixel shader DXIL must pass dxil.dll validation");
        }
    }
}
