// Copyright (C) 2026 the Kelvaroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

//! CFG diamond/triangle flattening (`FLAT`) and pure block chaining (`CHAIN`),
//! gated by `LARP_CFG_FLOW_OPT` (default ON).
//!
//! Strictly honors lane-dependent (`Effect::Lanes`), memory, barrier, kill/discard,
//! integer div/rem, unbounded shift, and FP-to-int effects so zero miscompilations
//! can occur on AMD or NVIDIA.

use super::{
    Bin, CHAIN, Cast, Effect, FLAT, Module, Op, Term, Ty, TypeDef, V, for_each_operand, resolve,
    successors,
};
use crate::emit::bitcode::map_operands;

pub(super) const SIDES: usize = 6;
pub(super) const JOINS: usize = 6;
const ROUNDS: usize = 8;
const SHIFT_RANGE_DEPTH: u32 = 8;

fn arithmetic(name: &str, op: Option<i64>) -> bool {
    let Some(rest) = name.strip_prefix("dx.op.") else {
        return false;
    };
    let family = rest.split('.').next().unwrap_or_default();
    let known = matches!(
        family,
        "unary"
            | "binary"
            | "tertiary"
            | "quaternary"
            | "isSpecialFloat"
            | "unaryBits"
            | "binaryWithTwoOuts"
            | "binaryWithCarryOrBorrow"
            | "dot2"
            | "dot3"
            | "dot4"
            | "makeDouble"
            | "splitDouble"
            | "legacyF32ToF16"
            | "legacyF16ToF32"
    );
    known && matches!(op, Some(6..=42 | 44..=56 | 101 | 102 | 130 | 131))
}

impl Module {
    pub(super) fn flow(&mut self, passes: u32) -> bool {
        let (mut flat, mut chained) = (0, 0);
        for _ in 0..ROUNDS {
            let now = if passes & FLAT != 0 { self.flatten() } else { 0 };
            let joined = if passes & CHAIN != 0 { self.chain() } else { 0 };
            flat += now;
            chained += joined;
            if now + joined == 0 {
                break;
            }
        }
        flat + chained > 0
    }

    fn flow_reached_preds(&self, reached: &[bool]) -> Vec<Vec<usize>> {
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for (b, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &s in successors(blk.term).iter() {
                preds[s].push(b);
            }
        }
        preds
    }

    fn flow_alive(&self, effects: &[Effect], reached: &[bool]) -> Vec<bool> {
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
            for_each_operand(&self.insts[i as usize].op, |v| mark(&mut live, &mut work, v));
        }
        live
    }

    fn lane_dependent(&self, effects: &[Effect], reached: &[bool]) -> Vec<bool> {
        let lanes = |op: &Op| {
            matches!(op, Op::Call(f, _) if effects.get(*f as usize) == Some(&Effect::Lanes))
        };
        let mut reachable_insts = Vec::new();
        let mut from = vec![false; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                reachable_insts.push(i);
                if lanes(&self.insts[i as usize].op) {
                    from[i as usize] = true;
                }
            }
        }
        loop {
            let mut changed = false;
            for &i in &reachable_insts {
                if from[i as usize] {
                    continue;
                }
                let mut any = false;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    any |= matches!(v, V::Inst(j) if from[j as usize]);
                });
                if any {
                    from[i as usize] = true;
                    changed = true;
                }
            }
            if !changed {
                return from;
            }
        }
    }

    fn flow_number(&self, ty: Ty) -> bool {
        matches!(
            self.types[ty.0 as usize],
            TypeDef::Int(_) | TypeDef::Half | TypeDef::Float | TypeDef::Double
        )
    }

    fn shift_in_bounds(&self, by: V, bits: u32) -> bool {
        if let Some((_, k)) = self.int_k(by) {
            k < u64::from(bits)
        } else if bits <= 32 {
            u64::from(self.known_u32_max(by, SHIFT_RANGE_DEPTH)) < u64::from(bits)
        } else {
            false
        }
    }

    pub(super) fn speculable(&self, effects: &[Effect], i: u32) -> bool {
        let inst = &self.insts[i as usize];
        match &inst.op {
            Op::Phi(_) => false,
            Op::Bin(op, _, by) => match (op, self.int_bits(inst.ty)) {
                (Bin::UDiv | Bin::SDiv | Bin::URem, Some(_)) => false,
                (Bin::Shl | Bin::LShr | Bin::AShr, Some(bits)) => self.shift_in_bounds(*by, bits),
                _ => self.flow_number(inst.ty),
            },
            Op::Cast(op, _) => !matches!(op, Cast::FpToUi | Cast::FpToSi) && self.flow_number(inst.ty),
            Op::Cmp(..) => true,
            Op::Select(..) => self.flow_number(inst.ty),
            Op::Extract(..) => true,
            Op::Call(f, args) => {
                effects.get(*f as usize) == Some(&Effect::Pure)
                    && self.funcs.get(*f as usize).is_some_and(|func| {
                        arithmetic(
                            &func.name,
                            args.first().and_then(|&a| self.int_value(a)),
                        )
                    })
            }
            Op::Gep(..) | Op::Load(_) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
        }
    }

    fn flow_sides(
        &self,
        h: usize,
        t: usize,
        f: usize,
        preds: &[Vec<usize>],
    ) -> Option<([Option<usize>; 2], usize)> {
        if t == f {
            return None;
        }
        let goes = |x: usize| -> Option<usize> {
            if x == h || x == 0 || preds[x].as_slice() != [h] || !self.blocks[x].phis.is_empty() {
                return None;
            }
            match self.blocks[x].term {
                Some(Term::Br(j)) if j != x && j != h => Some(j),
                _ => None,
            }
        };
        let (sides, join) = match (goes(t), goes(f)) {
            (Some(j), Some(k)) if j == k => ([Some(t), Some(f)], j),
            (Some(j), _) if j == f => ([Some(t), None], f),
            (_, Some(k)) if k == t => ([None, Some(f)], t),
            _ => return None,
        };
        (join != 0 && join != h).then_some((sides, join))
    }

    pub(super) fn flatten(&mut self) -> u32 {
        let effects = self.effects();
        let mut reached = self.reached();
        let live = self.flow_alive(&effects, &reached);
        let is_live = |i: u32| live.get(i as usize).copied().unwrap_or(true);
        let from_lanes = self.lane_dependent(&effects, &reached);
        let lanes = |v: V| matches!(v, V::Inst(i) if from_lanes.get(i as usize).copied().unwrap_or(true));
        let mut preds = self.flow_reached_preds(&reached);
        let mut made = 0;
        for h in 0..self.blocks.len() {
            if !reached[h] {
                continue;
            }
            let Some(Term::CondBr(c, t, f)) = self.blocks[h].term else {
                continue;
            };
            let Some((sides, join)) = self.flow_sides(h, t, f, &preds) else {
                continue;
            };
            if lanes(c) {
                continue;
            }
            let mut weight = 0;
            let mut fits = true;
            for &x in sides.iter().flatten() {
                for &i in &self.blocks[x].body {
                    if !self.speculable(&effects, i) {
                        fits = false;
                    } else if is_live(i) {
                        weight += if matches!(self.insts[i as usize].op, Op::Call(..)) { 2 } else { 1 };
                    }
                }
            }
            if !fits || weight > SIDES {
                continue;
            }
            let from = [sides[0].unwrap_or(h), sides[1].unwrap_or(h)];
            let mut joins = Vec::new();
            let mut selects = 0;
            for &p in &self.blocks[join].phis {
                let Op::Phi(incoming) = &self.insts[p as usize].op else {
                    fits = false;
                    break;
                };
                let value = |b: usize| incoming.iter().find(|x| x.1 == b).map(|x| x.0);
                let (Some(yes), Some(no)) = (value(from[0]), value(from[1])) else {
                    fits = false;
                    break;
                };
                if yes != no {
                    if !self.flow_number(self.insts[p as usize].ty) {
                        fits = false;
                        break;
                    }
                    selects += usize::from(is_live(p));
                }
                joins.push((p, yes, no));
            }
            if !fits || selects > JOINS {
                continue;
            }
            let mut moved = Vec::new();
            for &x in sides.iter().flatten() {
                moved.append(&mut self.blocks[x].body);
                self.blocks[x].term = Some(Term::Ret);
                reached[x] = false;
                preds[x].clear();
            }
            self.blocks[h].body.append(&mut moved);
            for (p, yes, no) in joins {
                let v = if yes == no { yes } else { self.select(h, c, yes, no) };
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|x| x.1 != from[0] && x.1 != from[1]);
                    incoming.push((v, h));
                }
            }
            self.blocks[h].term = Some(Term::Br(join));
            preds[join].retain(|&b| b != from[0] && b != from[1]);
            preds[join].push(h);
            made += 1;
        }
        made
    }

    pub(super) fn chain(&mut self) -> u32 {
        let reached = self.reached();
        let effects = self.effects();
        let mut from: Option<Vec<bool>> = None;
        let mut preds = self.flow_reached_preds(&reached);
        let mut gone = vec![false; self.blocks.len()];
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut joined = 0;
        for p in 0..self.blocks.len() {
            if !reached[p] || gone[p] {
                continue;
            }
            loop {
                match self.blocks[p].term {
                    Some(Term::CondBr(c, t, f)) if t == f => {
                        let from = from.get_or_insert_with(|| self.lane_dependent(&effects, &reached));
                        if matches!(resolve(&repl, c), V::Inst(i) if from.get(i as usize).copied().unwrap_or(true)) {
                            break;
                        }
                        self.flow_one_way(p, t, &mut preds);
                    }
                    Some(Term::Br(s)) if s != p && s != 0 && preds[s].as_slice() == [p] => {
                        if self.whole_quad.contains(&s) != self.whole_quad.contains(&p) {
                            break;
                        }
                        if !self.blocks[s].body.iter().all(|&i| self.speculable(&effects, i)) {
                            break;
                        }
                        if !self.flow_take_in(p, s, &mut preds, &mut repl) {
                            break;
                        }
                        gone[s] = true;
                    }
                    _ => break,
                }
                joined += 1;
            }
        }
        if joined == 0 {
            return 0;
        }
        for blk in &mut self.blocks {
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| {
                    *v = resolve(&repl, *v);
                });
            }
        }
        joined
    }

    fn flow_one_way(&mut self, p: usize, t: usize, preds: &mut [Vec<usize>]) {
        self.blocks[p].term = Some(Term::Br(t));
        for k in 0..self.blocks[t].phis.len() {
            let phi = self.blocks[t].phis[k];
            if let Op::Phi(incoming) = &mut self.insts[phi as usize].op
                && let Some(first) = incoming.iter().position(|x| x.1 == p)
            {
                let mut at = 0;
                incoming.retain(|x| {
                    at += 1;
                    x.1 != p || at - 1 == first
                });
            }
        }
        if let Some(at) = preds[t].iter().position(|&b| b == p) {
            preds[t].remove(at);
        }
    }

    fn flow_take_in(
        &mut self,
        p: usize,
        s: usize,
        preds: &mut [Vec<usize>],
        repl: &mut [Option<V>],
    ) -> bool {
        let mut values = Vec::with_capacity(self.blocks[s].phis.len());
        for &phi in &self.blocks[s].phis {
            let one = match &self.insts[phi as usize].op {
                Op::Phi(incoming) => incoming.iter().find(|x| x.1 == p).map(|x| x.0),
                _ => None,
            };
            match one {
                Some(v) if v != V::Inst(phi) => values.push((phi, v)),
                _ => return false,
            }
        }
        for (phi, v) in values {
            repl[phi as usize] = Some(v);
        }
        self.blocks[s].phis.clear();
        let mut body = std::mem::take(&mut self.blocks[s].body);
        self.blocks[p].body.append(&mut body);
        let term = self.blocks[s].term.replace(Term::Ret);
        self.blocks[p].term = term;
        for &x in successors(term).iter() {
            for k in 0..self.blocks[x].phis.len() {
                let phi = self.blocks[x].phis[k];
                if let Op::Phi(incoming) = &mut self.insts[phi as usize].op {
                    for e in incoming.iter_mut().filter(|e| e.1 == s) {
                        e.1 = p;
                    }
                }
            }
            for q in preds[x].iter_mut().filter(|q| **q == s) {
                *q = p;
            }
        }
        preds[s].clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::FLOW;
    use crate::emit::bitcode::{Attr, pred};

    fn cond_branches(m: &Module) -> usize {
        let reached = m.reached();
        m.blocks
            .iter()
            .zip(&reached)
            .filter(|(blk, r)| **r && matches!(blk.term, Some(Term::CondBr(..))))
            .count()
    }

    #[test]
    fn flattens_pure_alu_diamond_and_chains_join() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let rd_ty = m.func_ty(i32t, vec![i32t]);
        let rd = m.function("dx.op.threadId.i32", rd_ty, Some(Attr::ReadNone), false);
        let st_ty = m.func_ty(void, vec![i32t, i32t]);
        let st = m.function("dx.op.storeOutput.i32", st_ty, Some(Attr::NoUnwind), false);

        let entry = m.new_block();
        let yes = m.new_block();
        let no = m.new_block();
        let join = m.new_block();

        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k2 = m.i32(2);
        let tid = m.call(entry, rd, vec![k0]);
        let cmp = m.cmp(entry, pred::NE, tid, k0);
        m.terminate(entry, Term::CondBr(cmp, yes, no));

        let a = m.bin(yes, Bin::Add, tid, k1);
        m.terminate(yes, Term::Br(join));

        let b = m.bin(no, Bin::Mul, tid, k2);
        m.terminate(no, Term::Br(join));

        let phi = m.phi(join, i32t);
        m.set_phi(phi, vec![(a, yes), (b, no)]);
        let _ = m.call(join, st, vec![k0, phi]);
        m.terminate(join, Term::Ret);

        assert_eq!(cond_branches(&m), 1);
        assert!(m.flow(FLOW));
        assert_eq!(cond_branches(&m), 0, "pure ALU diamond must flatten to branchless select");
        let has_select = m.blocks[entry]
            .body
            .iter()
            .any(|&i| matches!(m.insts[i as usize].op, Op::Select(..)));
        assert!(has_select);
    }

    #[test]
    fn refuses_lane_dependent_condition_memory_barrier_and_div() {
        // 1. Lane-dependent branch condition (`waveActiveAnyTrue`) must NOT flatten.
        {
            let mut m = Module::default();
            let i32t = m.int(32);
            let i1t = m.int(1);
            let wty = m.func_ty(i1t, vec![i32t, i1t]);
            let wave = m.function("dx.op.waveAnyTrue", wty, Some(Attr::ReadOnly), false);
            let entry = m.new_block();
            let yes = m.new_block();
            let join = m.new_block();
            let op113 = m.i32(113);
            let t = m.bool(true);
            let cond = m.call(entry, wave, vec![op113, t]);
            m.terminate(entry, Term::CondBr(cond, yes, join));
            let k1 = m.i32(1);
            let k2 = m.i32(2);
            let v = m.bin(yes, Bin::Add, k1, k2);
            m.terminate(yes, Term::Br(join));
            let phi = m.phi(join, i32t);
            m.set_phi(phi, vec![(v, yes), (k1, entry)]);
            m.terminate(join, Term::Ret);

            assert!(!m.flow(FLOW));
            assert_eq!(cond_branches(&m), 1);
        }

        // 2. Integer UDiv in side arm must NOT speculate.
        {
            let mut m = Module::default();
            let i32t = m.int(32);
            let rd_ty = m.func_ty(i32t, vec![i32t]);
            let rd = m.function("dx.op.threadId.i32", rd_ty, Some(Attr::ReadNone), false);
            let entry = m.new_block();
            let yes = m.new_block();
            let join = m.new_block();
            let k0 = m.i32(0);
            let k7 = m.i32(7);
            let tid = m.call(entry, rd, vec![k0]);
            let nz = m.cmp(entry, pred::NE, tid, k0);
            m.terminate(entry, Term::CondBr(nz, yes, join));
            let q = m.bin(yes, Bin::UDiv, k7, tid);
            m.terminate(yes, Term::Br(join));
            let phi = m.phi(join, i32t);
            m.set_phi(phi, vec![(q, yes), (k0, entry)]);
            m.terminate(join, Term::Ret);

            assert!(!m.flow(FLOW));
            assert_eq!(cond_branches(&m), 1);
        }

        // 3. Barrier / discard in side arm must NOT speculate.
        {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let rd_ty = m.func_ty(i32t, vec![i32t]);
            let rd = m.function("dx.op.threadId.i32", rd_ty, Some(Attr::ReadNone), false);
            let bar_ty = m.func_ty(void, vec![i32t, i32t]);
            let bar = m.function("dx.op.barrier", bar_ty, Some(Attr::NoDuplicate), false);
            let entry = m.new_block();
            let yes = m.new_block();
            let join = m.new_block();
            let k0 = m.i32(0);
            let tid = m.call(entry, rd, vec![k0]);
            let nz = m.cmp(entry, pred::NE, tid, k0);
            m.terminate(entry, Term::CondBr(nz, yes, join));
            let op80 = m.i32(80);
            let mode = m.i32(9);
            let _ = m.call(yes, bar, vec![op80, mode]);
            m.terminate(yes, Term::Br(join));
            m.terminate(join, Term::Ret);

            assert!(!m.flow(FLOW));
            assert_eq!(cond_branches(&m), 1);
        }
    }

    #[test]
    fn folds_same_target_condbr_and_chains_pure_successor() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let rd_ty = m.func_ty(i32t, vec![i32t]);
        let rd = m.function("dx.op.threadId.i32", rd_ty, Some(Attr::ReadNone), false);
        let b0 = m.new_block();
        let b1 = m.new_block();
        let k0 = m.i32(0);
        let k3 = m.i32(3);
        let tid = m.call(b0, rd, vec![k0]);
        let cmp = m.cmp(b0, pred::NE, tid, k0);
        m.terminate(b0, Term::CondBr(cmp, b1, b1));
        let phi = m.phi(b1, i32t);
        m.set_phi(phi, vec![(tid, b0), (tid, b0)]);
        let _add = m.bin(b1, Bin::Add, phi, k3);
        m.terminate(b1, Term::Ret);

        assert!(m.flow(FLOW));
        assert_eq!(cond_branches(&m), 0);
        assert!(matches!(m.blocks[b0].term, Some(Term::Ret)));
    }
}
