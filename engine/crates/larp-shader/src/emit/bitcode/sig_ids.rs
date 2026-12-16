// Copyright (C) 2026 the Kelvaroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

//! Renumbers DXIL signature element IDs on input loads and output/primitive
//! stores when unused signature elements are pruned (`emit/mesh_prune.rs`).

use super::{Module, Op};

/// `storeOutput` (5), `storeVertexOutput` (171).
pub(crate) const OUTPUT_STORES: [i64; 2] = [5, 171];
/// `storePrimitiveOutput` (172).
pub(crate) const PRIMITIVE_STORES: [i64; 1] = [172];
/// `loadInput` (4), `evalSnapped` (87), `evalSampleIndex` (88), `evalCentroid` (89), `attributeAtVertex` (137).
pub(crate) const INPUT_READS: [i64; 5] = [4, 87, 88, 89, 137];

pub(crate) fn renumber(
    m: &mut Module,
    opcodes: &[i64],
    map: &[Option<u32>],
    stores: bool,
) -> Result<u32, &'static str> {
    let mut gone = Vec::new();
    for b in 0..m.blocks.len() {
        for at in 0..m.blocks[b].body.len() {
            let i = m.blocks[b].body[at];
            let Op::Call(f, args) = &m.insts[i as usize].op else {
                continue;
            };
            if !m.funcs[*f as usize].name.starts_with("dx.op.") || args.len() < 2 {
                continue;
            }
            if !m.int_value(args[0]).is_some_and(|op| opcodes.contains(&op)) {
                continue;
            }
            let id = m.int_value(args[1]).ok_or("a signature id that is no constant")?;
            match usize::try_from(id).ok().and_then(|id| map.get(id)) {
                Some(Some(new)) => {
                    if i64::from(*new) != id {
                        let c = m.i32(*new);
                        if let Op::Call(_, args) = &mut m.insts[i as usize].op {
                            args[1] = c;
                        }
                    }
                }
                Some(None) if stores => gone.push(i),
                Some(None) => return Err("a read of an input left out"),
                None => return Err("a signature id past the signature"),
            }
        }
    }
    if !gone.is_empty() {
        for blk in &mut m.blocks {
            blk.body.retain(|i| !gone.contains(i));
        }
    }
    Ok(gone.len() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Attr, Term};

    #[test]
    fn renumber_drops_pruned_stores_and_remaps_remaining_ids() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let st_ty = m.func_ty(void, vec![i32t, i32t, i32t, i8t, f32t, i32t]);
        let st_fn = m.function("dx.op.storeVertexOutput.f32", st_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let (op, zero, col, val, vtx) = (m.i32(171), m.i32(0), m.i8(0), m.f32(1.0f32.to_bits()), m.i32(0));
        let id0 = m.i32(0);
        let id1 = m.i32(1);
        let id2 = m.i32(2);
        let s0 = m.call(b, st_fn, vec![op, id0, zero, col, val, vtx]);
        let _s1 = m.call(b, st_fn, vec![op, id1, zero, col, val, vtx]);
        let s2 = m.call(b, st_fn, vec![op, id2, zero, col, val, vtx]);
        m.terminate(b, Term::Ret);

        let dropped = renumber(&mut m, &OUTPUT_STORES, &[Some(0), None, Some(1)], true).unwrap();
        assert_eq!(dropped, 1);
        assert_eq!(m.blocks[b].body.len(), 2);
        let (super::super::V::Inst(i0), super::super::V::Inst(i2)) = (s0, s2) else {
            panic!()
        };
        assert_eq!(m.blocks[b].body, [i0, i2]);
        let Op::Call(_, args2) = &m.insts[i2 as usize].op else {
            panic!()
        };
        assert_eq!(m.int_value(args2[1]), Some(1));
    }

    #[test]
    fn renumber_rejects_read_of_pruned_input() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let ld_ty = m.func_ty(f32t, vec![i32t, i32t, i32t, i8t, i32t]);
        let ld_fn = m.function("dx.op.loadInput.f32", ld_ty, Some(Attr::ReadNone), false);
        let b = m.new_block();
        let (op, id1, zero, col, undef) = (m.i32(4), m.i32(1), m.i32(0), m.i8(0), m.undef(i32t));
        let _ = m.call(b, ld_fn, vec![op, id1, zero, col, undef]);
        m.terminate(b, Term::Ret);

        let err = renumber(&mut m, &INPUT_READS, &[Some(0), None], false).unwrap_err();
        assert_eq!(err, "a read of an input left out");
    }
}
