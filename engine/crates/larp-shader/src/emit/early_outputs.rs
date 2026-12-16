// Copyright (C) 2026 the Kelvaroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

//! Mesh early outputs (`LARP_MESH_EARLY_OUTPUTS`, default ON): stores mesh
//! vertex and primitive output channels as soon as their values are computed
//! instead of keeping them live in VGPRs until the late console `exp` block.
//!
//! Strictly respects deferred `setMeshOutputCounts` (`mesh_alloc` and
//! `LARP_MESH_EXACT=1`) so no output store is ever placed before output
//! counts are set, and automatically retries with early outputs disabled via
//! [`Fallback`] if lowering fails for any reason.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use super::super::mesh_early_outputs;
use super::{Lower, NEEDS, OutStore, Stop, Why, unsupported};
use crate::emit::meshexact::MeshExact;
use crate::io::Target;
use crate::ir::{Program, Value};
use crate::resource::Site;

pub(super) const ENTRY: usize = usize::MAX;

#[derive(Debug, Clone, Copy)]
struct Made {
    export: usize,
    ch: u8,
    value: Value,
}

#[derive(Debug, Default)]
pub(super) struct EarlyOutputs {
    at: HashMap<(usize, usize), Vec<Made>>,
    pub(super) moved: HashMap<Site, u8>,
    waiting: Vec<(usize, usize)>,
    failed: Option<Why>,
}

thread_local! {
    static TAKEN: Cell<bool> = const { Cell::new(false) };
    static OFF: Cell<bool> = const { Cell::new(false) };
    static TALLY: Cell<Option<[u32; 2]>> = const { Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_EARLY_FIRST: Cell<bool> = const { Cell::new(false) };
    pub(crate) static TEST_FORCE_EARLY_FAIL: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn take_tally() -> Option<[u32; 2]> {
    TALLY.take()
}

fn reached_after(p: &Program, b: usize) -> Vec<bool> {
    let mut seen = vec![false; p.blocks.len()];
    let mut work: Vec<usize> = p.blocks[b].exit.successors().into_iter().collect();
    while let Some(x) = work.pop() {
        if !std::mem::replace(&mut seen[x], true) {
            work.extend(p.blocks[x].exit.successors());
        }
    }
    seen
}

/// Blocks reachable from entry block 0 without passing through `avoid`.
fn reached_without(p: &Program, avoid: usize) -> Vec<bool> {
    let mut seen = vec![false; p.blocks.len()];
    if p.blocks.is_empty() || avoid == 0 {
        return seen;
    }
    seen[0] = true;
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        for x in p.blocks[b].exit.successors() {
            if x != avoid && !std::mem::replace(&mut seen[x], true) {
                work.push(x);
            }
        }
    }
    seen
}

impl Lower<'_> {
    /// Computes which `(block, inst)` sites are strictly after `setMeshOutputCounts`.
    fn mesh_store_gate(&self) -> Option<(usize, Option<usize>, Vec<bool>)> {
        let p = self.x.p;
        if let Some(alloc) = &self.mesh_alloc {
            let (ab, ai) = alloc.alloc_at;
            return Some((ab, ai, reached_without(p, ab)));
        }
        if self.mesh_mode == MeshExact::Live
            && let Some(mp) = self.mesh_plan
        {
            return Some((mp.block, None, reached_without(p, mp.block)));
        }
        None
    }

    fn store_after_counts(
        gate: &Option<(usize, Option<usize>, Vec<bool>)>,
        (b, i): (usize, usize),
    ) -> bool {
        let Some((ab, ai, without_ab)) = gate else {
            return true;
        };
        if i == ENTRY {
            return false;
        }
        if b == *ab {
            // `emit_mesh_alloc` runs right before `inst(ab, ai)`; `early_after(ab, i)` runs after `inst(ab, i)`.
            ai.is_some_and(|alloc_i| i >= alloc_i)
        } else {
            // Strictly dominated by `ab` (not reachable from entry 0 avoiding `ab`).
            !without_ab.get(b).copied().unwrap_or(true)
        }
    }

    pub(super) fn plan_early_outputs(&self) -> EarlyOutputs {
        TAKEN.set(false);
        if self.s.mesh.is_none()
            || OFF.get()
            || !mesh_early_outputs()
            || self.mesh_mode == MeshExact::Verify
        {
            return EarlyOutputs::default();
        }
        let x = self.x;
        let (p, exports) = (x.p, &x.io.exports);
        let gate = self.mesh_store_gate();
        let mut stores: Vec<Option<Vec<OutStore>>> = Vec::with_capacity(exports.len());
        let mut writers: HashMap<(bool, usize, u8), u32> = HashMap::new();
        for e in exports {
            if self.block[e.site.0].is_none() || e.target == Target::Primitive {
                stores.push(None);
                continue;
            }
            if e.compressed {
                return EarlyOutputs::default();
            }
            let Ok(list) = self.export_stores(e) else {
                return EarlyOutputs::default();
            };
            let primitive = matches!(e.target, Target::PrimitiveParam { .. });
            for s in &list {
                *writers.entry((primitive, s.id, s.col)).or_default() += 1;
            }
            stores.push(Some(list));
        }
        let mut made: HashMap<Value, (usize, usize)> = HashMap::new();
        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                for &(_, w) in &inst.writes {
                    made.insert(w, (b, i));
                }
            }
        }
        let entry: HashSet<Value> = p.inputs.iter().map(|i| i.1).collect();
        let mut plan = EarlyOutputs::default();
        let mut tally = [0u32; 2];
        for (k, e) in exports.iter().enumerate() {
            let Some(list) = &stores[k] else { continue };
            if !matches!(
                e.target,
                Target::Param { .. } | Target::Position(_) | Target::PrimitiveParam { .. }
            ) {
                continue;
            }
            let primitive = matches!(e.target, Target::PrimitiveParam { .. });
            let (eb, ei) = e.site;
            let later = reached_after(p, eb);
            let after = |&(b, i): &(usize, usize)| i != ENTRY && (later[b] || (b == eb && i > ei));
            for ch in 0..4u8 {
                let Some(v) = e.values[usize::from(ch)] else {
                    continue;
                };
                tally[1] += 1;
                let mut places = list.iter().filter(|s| s.ch == ch).peekable();
                if places.peek().is_none()
                    || places.any(|s| writers[&(primitive, s.id, s.col)] != 1)
                {
                    continue;
                }
                let Some(makings) = self.early_makings(v, &made, &entry) else {
                    continue;
                };
                #[cfg(test)]
                let makings = self.first_making_only(makings);
                if makings.is_empty()
                    || makings.iter().any(|(at, _)| {
                        after(at) || self.in_section(*at) || !Self::store_after_counts(&gate, *at)
                    })
                {
                    continue;
                }
                for (at, value) in makings {
                    plan.at
                        .entry(at)
                        .or_default()
                        .push(Made { export: k, ch, value });
                }
                *plan.moved.entry(e.site).or_default() |= 1 << ch;
                tally[0] += 1;
            }
        }
        TALLY.set(Some(tally));
        if tally[0] > 0 {
            TAKEN.set(true);
        }
        plan
    }

    fn early_makings(
        &self,
        v: Value,
        made: &HashMap<Value, (usize, usize)>,
        entry: &HashSet<Value>,
    ) -> Option<Vec<((usize, usize), Value)>> {
        let p = self.x.p;
        let (mut work, mut seen, mut out) = (vec![v], HashSet::new(), Vec::new());
        while let Some(x) = work.pop() {
            if !seen.insert(x) {
                continue;
            }
            if let Some(&(b, k)) = self.phi_at.get(&x) {
                work.extend(p.blocks[b].phis[k].args.iter().copied());
            } else if let Some(&at) = made.get(&x) {
                out.push((at, x));
            } else if entry.contains(&x) {
                out.push(((0, ENTRY), x));
            } else {
                return None;
            }
        }
        Some(out)
    }

    #[cfg(test)]
    fn first_making_only(&self, makings: Vec<((usize, usize), Value)>) -> Vec<((usize, usize), Value)> {
        if !TEST_EARLY_FIRST.get() {
            return makings;
        }
        let first = makings
            .iter()
            .min_by_key(|((b, i), _)| (self.rpo[*b], i.wrapping_add(1)));
        first.into_iter().copied().collect()
    }

    fn in_section(&self, (b, i): (usize, usize)) -> bool {
        i != ENTRY
            && self
                .sections
                .get(&b)
                .is_some_and(|of| of.iter().any(|(&start, s)| start < i && i < s.end))
    }

    pub(super) fn early_after(&mut self, b: usize, i: usize) -> Result<(), Stop> {
        if self.early.at.is_empty() {
            return Ok(());
        }
        self.early_check()?;
        if !self.early.at.contains_key(&(b, i)) {
            return Ok(());
        }
        if self.span.is_some() {
            self.early.waiting.push((b, i));
            return Ok(());
        }
        self.early_stores_at((b, i)).map_err(|why| unsupported(0, why))
    }

    pub(super) fn early_flush(&mut self) {
        for at in std::mem::take(&mut self.early.waiting) {
            if let Err(why) = self.early_stores_at(at) {
                self.early.failed.get_or_insert(why);
            }
        }
    }

    pub(super) fn early_check(&mut self) -> Result<(), Stop> {
        match self.early.failed.take() {
            Some(why) => Err(unsupported(0, why)),
            None => Ok(()),
        }
    }

    fn early_stores_at(&mut self, at: (usize, usize)) -> Result<(), Why> {
        #[cfg(test)]
        if TEST_FORCE_EARLY_FAIL.get() {
            return Err("forced early output test failure");
        }
        let Some(list) = self.early.at.get(&at) else {
            return Ok(());
        };
        let mut list = list.clone();
        list.sort_by_key(|m| (m.export, m.ch));
        let x = self.x;
        let mut k = 0;
        while k < list.len() {
            let export = list[k].export;
            let end = k + list[k..].iter().take_while(|m| m.export == export).count();
            let e = &x.io.exports[export];
            let made = &list[k..end];
            let stores: Vec<OutStore> = self
                .export_stores(e)?
                .into_iter()
                .filter_map(|s| {
                    made.iter()
                        .find(|m| m.ch == s.ch)
                        .map(|m| OutStore { value: m.value, ..s })
                })
                .collect();
            let primitive = matches!(e.target, Target::PrimitiveParam { .. });
            self.store_outputs(&stores, primitive, None, false)?;
            k = end;
        }
        Ok(())
    }
}

pub(super) struct Fallback {
    needs: Option<Vec<usize>>,
    off: bool,
}

impl Fallback {
    pub(super) fn new(mesh: bool) -> Self {
        let armed = mesh && !OFF.get() && mesh_early_outputs();
        let needs = armed.then(|| NEEDS.with_borrow(Vec::clone));
        Fallback { needs, off: false }
    }

    pub(super) fn attempt(&self) {
        TAKEN.set(false);
    }

    pub(super) fn again(&mut self) -> bool {
        if !TAKEN.take() {
            return false;
        }
        let Some(needs) = self.needs.take() else {
            return false;
        };
        NEEDS.set(needs);
        if let Some([_, exported]) = TALLY.get() {
            TALLY.set(Some([0, exported]));
        }
        OFF.set(true);
        self.off = true;
        true
    }
}

impl Drop for Fallback {
    fn drop(&mut self) {
        if self.off {
            OFF.set(false);
        }
    }
}
