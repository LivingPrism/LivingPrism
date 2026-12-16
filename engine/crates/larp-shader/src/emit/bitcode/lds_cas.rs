// Copyright (C) 2026 the Kelvaroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

//! Rewrites TGSM (`addrspace(3)`) `atomicrmw sub` and `atomicrmw add %p, (0 - %x)`
//! with non-constant `%x` into an equivalent `cmpxchg` loop (`LARP_LDS_NEGATED_ADD_CAS`).
//!
//! DXIL and AMD/NVIDIA shader compilers can reject or miscompile groupshared
//! `atomicrmw sub` / dynamically-negated `atomicrmw add`; lowering to a CAS loop
//! produces 100% standard, portable DXIL with identical atomic semantics.

use super::{Bin, Module, Op, Rmw, Term, TypeDef, V, map_operands, pred, successors};

fn taken_off(m: &Module, i: u32) -> Option<(V, V)> {
    let Op::AtomicRmw(op, p, v) = m.insts[i as usize].op else {
        return None;
    };
    let TypeDef::Ptr(_, 3) = m.types[m.type_of(p).0 as usize] else {
        return None;
    };
    let x = match op {
        Rmw::Sub => v,
        Rmw::Add => {
            let V::Inst(d) = v else {
                return None;
            };
            match m.insts[d as usize].op {
                Op::Bin(Bin::Sub, zero, x) if m.int_value(zero) == Some(0) => x,
                _ => return None,
            }
        }
        _ => return None,
    };
    (!matches!(x, V::Const(_))).then_some((p, x))
}

#[cfg(test)]
pub(crate) fn refused(m: &Module) -> usize {
    m.blocks
        .iter()
        .flat_map(|b| b.body.iter())
        .filter(|&&i| taken_off(m, i).is_some())
        .count()
}

pub(crate) fn run(m: &mut Module) -> u32 {
    let mut done = 0;
    let mut b = 0;
    while b < m.blocks.len() {
        let found = m.blocks[b]
            .body
            .iter()
            .enumerate()
            .find_map(|(at, &i)| Some((at, i, taken_off(m, i)?)));
        let Some((at, atomic, (p, x))) = found else {
            b += 1;
            continue;
        };
        let rest = m.new_block();
        let tail = m.blocks[b].body.split_off(at + 1);
        m.blocks[b].body.pop();
        m.blocks[rest].body = tail;
        m.blocks[rest].term = m.blocks[b].term.take();
        for &t in successors(m.blocks[rest].term).iter() {
            for &phi in &m.blocks[t].phis.clone() {
                if let Op::Phi(incoming) = &mut m.insts[phi as usize].op {
                    for e in incoming.iter_mut().filter(|e| e.1 == b) {
                        e.1 = rest;
                    }
                }
            }
        }
        let ty = m.insts[atomic as usize].ty;
        let first = m.load(b, p);
        let lp = m.new_block();
        m.terminate(b, Term::Br(lp));
        let old = m.phi(lp, ty);
        let new = m.bin(lp, Bin::Sub, old, x);
        let seen = m.cmpxchg(lp, p, old, new);
        let swapped = m.cmp(lp, pred::EQ, seen, old);
        m.set_phi(old, vec![(first, b), (seen, lp)]);
        m.terminate(lp, Term::CondBr(swapped, rest, lp));
        let gone = V::Inst(atomic);
        let ids: Vec<u32> = m
            .blocks
            .iter()
            .flat_map(|blk| blk.phis.iter().chain(blk.body.iter()).copied())
            .collect();
        for i in ids {
            map_operands(&mut m.insts[i as usize].op, |v| {
                if *v == gone {
                    *v = old;
                }
            });
        }
        for blk in &mut m.blocks {
            if let Some(Term::CondBr(c, t, f)) = blk.term
                && c == gone
            {
                blk.term = Some(Term::CondBr(old, t, f));
            }
        }
        done += 1;
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Attr;

    #[test]
    fn rewrites_dynamic_tgsm_sub_and_negated_add_to_cas_loop() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let arr = m.array(4, i32t);
        let lds = m.global("lds", arr, 3);
        let fty = m.func_ty(i32t, vec![i32t]);
        let read_fn = m.function("dx.op.threadId.i32", fty, Some(Attr::ReadNone), false);
        let b = m.new_block();
        let k0 = m.i32(0);
        let dyn_x = m.call(b, read_fn, vec![k0]);
        let ptr = m.element(b, lds, k0);
        let neg_x = m.bin(b, Bin::Sub, k0, dyn_x);
        let a1 = m.atomic(b, Rmw::Add, ptr, neg_x);
        let a2 = m.atomic(b, Rmw::Sub, ptr, dyn_x);
        let _sum = m.bin(b, Bin::Add, a1, a2);
        m.terminate(b, Term::Ret);

        assert_eq!(refused(&m), 2);
        assert_eq!(run(&mut m), 2);
        assert_eq!(refused(&m), 0);
        let cmpxchgs = m
            .blocks
            .iter()
            .flat_map(|blk| blk.body.iter())
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::CmpXchg(..)))
            .count();
        assert_eq!(cmpxchgs, 2);
    }

    #[test]
    fn leaves_constant_and_positive_tgsm_add_untouched() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let arr = m.array(4, i32t);
        let lds = m.global("lds", arr, 3);
        let fty = m.func_ty(i32t, vec![i32t]);
        let read_fn = m.function("dx.op.threadId.i32", fty, Some(Attr::ReadNone), false);
        let b = m.new_block();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let dyn_x = m.call(b, read_fn, vec![k0]);
        let ptr = m.element(b, lds, k0);
        let _const_sub = m.atomic(b, Rmw::Sub, ptr, k1);
        let _pos_add = m.atomic(b, Rmw::Add, ptr, dyn_x);
        m.terminate(b, Term::Ret);

        assert_eq!(refused(&m), 0);
        assert_eq!(run(&mut m), 0);
    }
}
