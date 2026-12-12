//! What every lane of a console wave holds alike, and where the whole wave stands together.
//!
//! A console wave64 compute program run as two host waves of 32 is exact only if the two
//! halves agree on everything the console has once per wave: its scalar registers, and the way
//! it goes at every branch it takes as one. The halves can only give each other values where
//! both stand (a group barrier must be reached by every thread), so the lowering has to know
//!
//! - which blocks every lane of the console wave runs together ([`Alike::all`]): no branch at
//!   which lanes may part lies between the entry and the block;
//! - which values are the same in every lane of the console wave ([`Alike::holds`]): a scalar
//!   made of such values, a VGPR written lane by lane from them, a load at such an address, a
//!   join of them where the lanes arrive together, a value the halves exchange. The compiler
//!   keeps wave-uniform data in VGPRs and fetches it with `v_readfirstlane`; of such a value
//!   each lane's own copy is the first lane's, and nothing needs exchanging.
//!
//! The two depend on each other (a branch on values alike in every lane is taken by the whole
//! wave; a join is alike only where the lanes arrive together), so they are found together as
//! the greatest fixed point: everything is taken to be alike and the wave to stay together,
//! and whatever a rule does not carry is struck until nothing changes. That is sound because
//! each rule only relies on what happened earlier in the wave's run: the first instruction to
//! make two lanes differ, or the first branch at which lanes part, would have to be one whose
//! rule holds, with everything before it alike.
//!
//! Scalars count too. Structurisation gives every lane its own copy of the scalar registers,
//! and trusts a branch on SCC to go one way for the whole wave. That is not so for a scalar
//! joined behind a branch lanes take differently, or carried out of a loop lanes leave at
//! different rounds, or taken from one host wave only (a wave OR that steers a loop over own
//! bits): a branch on such a scalar counts as one at which lanes may part, so no barrier is
//! put behind it.
//!
//! Only used for the programs `by_hash` names (`by_hash::ALIKE`).

use std::collections::{HashMap, HashSet};

use super::wave::{self, Shape};
use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, LaneExit, Structured};

/// A natural loop: its blocks, and its blocks that end in a branch with a way out.
struct Loop {
    header: usize,
    blocks: Vec<bool>,
    exits: Vec<usize>,
}

pub(super) struct Alike {
    /// Values (scalars, SCC, VGPR dwords) alike in every lane of the console wave where they
    /// are written.
    same: HashSet<Value>,
    /// Block writing each value (none: a program input).
    def: HashMap<Value, usize>,
    loops: Vec<Loop>,
    /// Per block: the loops it lies in.
    inside: Vec<Vec<usize>>,
    /// Per loop: every branch out of it is taken by the whole wave.
    left_together: Vec<bool>,
    /// Per block closed by a branch: the whole wave goes one way.
    pub together: Vec<bool>,
    /// Per branch block: the blocks only reached one way from it (its region).
    regions: Vec<(usize, Vec<bool>)>,
    /// Per block: every lane of the console wave that has not ended runs it together.
    pub all: Vec<bool>,
    /// Per block: every lane runs it together and the same number of times (`all && !own_loop_tests`),
    /// matching the blocks where `lower` may emit a group barrier / cross-half exchange.
    pub once: Vec<bool>,
}

impl Alike {
    /// Whether `v` is the same in every lane of the console wave that reads it in block `at`.
    pub(super) fn holds(&self, v: Value, at: usize) -> bool {
        self.same.contains(&v) && self.one_round(v, at)
    }

    /// Whether the lanes in block `at` all hold `v` from the same round of every loop around
    /// its writer: `at` is in the loop, or the wave leaves the loop together.
    fn one_round(&self, v: Value, at: usize) -> bool {
        match self.def.get(&v) {
            None => true,
            Some(&d) => self.inside[d].iter().all(|&l| self.loops[l].blocks[at] || self.left_together[l]),
        }
    }

    /// Divergent loop-test blocks: branches at which lanes may part (`!self.together[d]`)
    /// that are reached again from themselves and exit/rejoin, so lanes pass through `d` a
    /// different number of times.
    pub(super) fn own_loop_tests(&self, p: &Program, st: &Structured) -> Vec<bool> {
        super::lower::loop_test_blocks(
            p,
            st,
            &self.together,
            self.regions
                .iter()
                .filter(|(d, _)| !self.together[*d])
                .map(|(d, r)| (*d, r.as_slice())),
        )
    }

    /// The branches (by block) at which lanes may part whose regions hold a block of `needs`,
    /// or `None` if one of them is not a branch on a lane mask (the wave's decision is then
    /// not one the halves can vote on).
    pub(super) fn branches_around(&self, p: &Program, st: &Structured, needs: &[usize]) -> Option<Vec<usize>> {
        let tests = self.own_loop_tests(p, st);
        let mut out = Vec::new();
        for (d, region) in &self.regions {
            if !self.together[*d]
                && needs
                    .iter()
                    .any(|&b| region.get(b).copied().unwrap_or(false) || b == *d && tests[*d])
            {
                // A branch on a scalar the lanes do not hold alike is not one the halves can
                // vote on. It may only be so because the wave does not stand together where
                // the scalar is made (a wave OR that steers the loop the branch closes): the
                // branches on lane masks are taken by the wave first, and it is looked at
                // again.
                if st.wave_any.get(*d).copied().flatten().is_some() {
                    out.push(*d);
                }
            }
        }
        Some(out)
    }
}

/// The analysis of `p` as `st` structures it. `own_reads`: `v_readfirstlane` results that are
/// the lane's own value by another rule (a waterfall loop's descriptor dwords), which differ
/// from lane to lane. `None` with an indirect exit.
pub(super) fn find(p: &Program, st: &Structured, own_reads: &[Value]) -> Option<Alike> {
    find_with(p, st, own_reads, false)
}

/// Like [`find`]; when `group_wide` is true, requires uniformity across all console waves of a
/// multi-wave thread group (wave-local reductions, ballots and first-lane/lane reads of
/// non-group-uniform values are not treated as alike).
pub(super) fn find_with(p: &Program, st: &Structured, own_reads: &[Value], group_wide: bool) -> Option<Alike> {
    let n = p.blocks.len();
    let regions = super::lower::branch_regions(st, true)?;
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; n];
    for (k, &b) in order.iter().enumerate() {
        index[b] = k;
    }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let dominates = |a: usize, mut b: usize| loop {
        if a == b {
            break true;
        }
        let d = idom.get(b).copied().unwrap_or(usize::MAX);
        if d == b || d == usize::MAX {
            break false;
        }
        b = d;
    };
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let reached = |b: usize| index[b] != usize::MAX;
    // ---- loops ----
    let mut loops: Vec<Loop> = Vec::new();
    for &h in &order {
        let mut work: Vec<usize> = p.blocks[h].preds.iter().copied().filter(|&q| reached(q) && dominates(h, q)).collect();
        if work.is_empty() {
            continue;
        }
        let mut blocks = vec![false; n];
        blocks[h] = true;
        while let Some(b) = work.pop() {
            if !blocks[b] {
                blocks[b] = true;
                work.extend(p.blocks[b].preds.iter().copied().filter(|&q| reached(q)));
            }
        }
        let exits = (0..n)
            .filter(|&b| blocks[b] && matches!(st.exits[b], LaneExit::Branch { .. }) && succ(b).iter().any(|&t| !blocks[t]))
            .collect();
        loops.push(Loop { header: h, blocks, exits });
    }
    let inside: Vec<Vec<usize>> = (0..n).map(|b| (0..loops.len()).filter(|&l| loops[l].blocks[b]).collect()).collect();
    // ---- the blocks between a join and its dominator ----
    // (from the dominator on without passing the join, and from which the join is reached
    // without passing the dominator: where the lanes arriving at the join may have parted)
    let between = |b: usize| -> Vec<usize> {
        let d = idom[b];
        if d == usize::MAX || d == b {
            return Vec::new();
        }
        let mut fwd = vec![false; n];
        let mut work = vec![d];
        while let Some(x) = work.pop() {
            if fwd[x] || x == b {
                continue;
            }
            fwd[x] = true;
            work.extend(succ(x));
        }
        let mut back = vec![false; n];
        let mut work: Vec<usize> = p.blocks[b].preds.clone();
        while let Some(x) = work.pop() {
            if back[x] || !reached(x) {
                continue;
            }
            back[x] = true;
            if x != d {
                work.extend(p.blocks[x].preds.iter().copied());
            }
        }
        (0..n).filter(|&x| fwd[x] && back[x]).collect()
    };
    let joins: HashMap<usize, Vec<usize>> =
        (0..n).filter(|&b| reached(b) && !p.blocks[b].phis.is_empty()).map(|b| (b, between(b))).collect();
    // ---- everything alike until a rule says otherwise ----
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let mut def: HashMap<Value, usize> = HashMap::new();
    let mut inst_def: HashMap<Value, (usize, usize)> = HashMap::new();
    let mut same: HashSet<Value> = HashSet::new();
    for &(reg, v) in &p.inputs {
        // (the wave's scalars on entry; not the lanes' thread ids)
        if matches!(reg, Reg::S(c) if c != EXEC && c != EXEC + 1) {
            same.insert(v);
        }
    }
    let sections: Vec<HashMap<usize, wave::Section>> = (0..n).map(|b| wave::sections(p, b)).collect();
    for (b, block) in p.blocks.iter().enumerate() {
        for phi in &block.phis {
            def.insert(phi.value, b);
            if reached(b) && !matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1) && !is_mask(phi.value) {
                same.insert(phi.value);
            }
        }
        for (i, inst) in block.insts.iter().enumerate() {
            for &(reg, w) in &inst.writes {
                def.insert(w, b);
                inst_def.insert(w, (b, i));
                // A lane mask is no number. One a compare wrote stands for the lanes' own bits
                // of the compare (`Atom::Lane`), alike when what it compares is.
                let compare = matches!(inst.fields, Fields::Valu(_)) && matches!(reg, Reg::S(_)) && is_mask(w);
                if reached(b) && (compare || !is_mask(w)) && !matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                    same.insert(w);
                }
            }
        }
    }
    let mut a = Alike {
        same,
        def,
        left_together: vec![true; loops.len()],
        loops,
        inside,
        together: vec![true; n],
        regions,
        all: vec![true; n],
        once: vec![true; n],
    };
    loop {
        // the branches the whole wave takes one way, and where it stands together
        let bool_alike = |a: &Alike, b: Bool, at: usize| {
            st.bools.support(b).iter().all(|atom| match *atom {
                Atom::Uniform(v) | Atom::Lane(v) => a.holds(v, at),
                _ => false,
            })
        };
        let together: Vec<bool> = (0..n)
            .map(|b| match st.exits[b] {
                LaneExit::Branch { when, .. } => {
                    (!group_wide && st.wide.contains(&b)) || bool_alike(&a, when, b)
                }
                _ => true,
            })
            .collect();
        a.together = together;
        a.left_together = a.loops.iter().map(|l| l.exits.iter().all(|&e| a.together[e])).collect();
        let mut all = vec![true; n];
        for (d, region) in &a.regions {
            if !a.together[*d] {
                for b in (0..n).filter(|&b| region[b]) {
                    all[b] = false;
                }
            }
        }
        a.all = all;
        let tests = a.own_loop_tests(p, st);
        a.once = a
            .all
            .iter()
            .enumerate()
            .map(|(b, &all_b)| all_b && !tests.get(b).copied().unwrap_or(false))
            .collect();
        let mut struck: Vec<Value> = Vec::new();
        for &b in &order {
            let block = &p.blocks[b];
            // joins: every lane arrives by the same edge, with a value alike on it
            if !block.phis.is_empty() {
                let lp = a.loops.iter().position(|l| l.header == b);
                let latches = block.preds.iter().filter(|&&q| reached(q) && dominates(b, q)).count();
                let (arrive, outer_ok) = match lp {
                    Some(l) => {
                        let lo = &a.loops[l];
                        let entries = block.preds.iter().filter(|&&q| reached(q)).count() - latches;
                        let inner = latches <= 1
                            || (0..n).all(|x| !lo.blocks[x] || a.together[x]);
                        let outer = entries <= 1 || joins[&b].iter().all(|&x| lo.blocks[x] || a.together[x]);
                        (inner && outer, outer)
                    }
                    None => {
                        let ok = joins[&b].iter().all(|&x| a.together[x]);
                        (ok, ok)
                    }
                };
                for phi in &block.phis {
                    if !a.same.contains(&phi.value) {
                        continue;
                    }
                    // Tail-duplicated identical scalar latches behind a divergent if: all
                    // reachable latch edges compute the exact same pure scalar expression.
                    let same_latches = lp.is_some()
                        && outer_ok
                        && latches > 1
                        && {
                            let mut latch_args = block
                                .preds
                                .iter()
                                .zip(&phi.args)
                                .filter(|&(&q, _)| reached(q) && dominates(b, q))
                                .map(|(_, &arg)| arg);
                            match latch_args.next() {
                                Some(first) => latch_args.all(|arg| {
                                    super::lower::same_scalar_expr(p, st, &inst_def, first, arg, 4)
                                }),
                                None => false,
                            }
                        };
                    let ok = (arrive || same_latches)
                        && block.preds.iter().zip(&phi.args).all(|(&q, &arg)| !reached(q) || a.holds(arg, q));
                    if !ok {
                        struck.push(phi.value);
                    }
                }
            }
            for (i, inst) in block.insts.iter().enumerate() {
                if !inst.writes.iter().any(|w| a.same.contains(&w.1)) {
                    continue;
                }
                // inside a whole-wave section: by what the simulation found the value to be
                if let Some((_, sec)) = sections[b].iter().find(|(s, sec)| i > **s && i < sec.end) {
                    for &(_, w) in &inst.writes {
                        let ok = match sec.shapes.get(&w) {
                            Some(&Shape::K(_)) => true,
                            Some(&Shape::Value(v)) => a.holds(v, b),
                            // a reduction over the wave: the halves exchange it where both stand once
                            Some(&Shape::Active(..) | &Shape::ActiveF64(..)) => !group_wide && a.once[b],
                            _ => false,
                        };
                        if !ok && a.same.contains(&w) {
                            struck.push(w);
                        }
                    }
                    continue;
                }
                let (numbers, bits) = rule(p, st, &a, b, i, inst, own_reads, group_wide, &bool_alike);
                for &(reg, w) in &inst.writes {
                    let compare = matches!(inst.fields, Fields::Valu(_)) && matches!(reg, Reg::S(_)) && is_mask(w);
                    let ok = if compare { bits } else { numbers };
                    if !ok && a.same.contains(&w) {
                        struck.push(w);
                    }
                }
            }
        }
        if struck.is_empty() {
            return Some(a);
        }
        for v in struck {
            a.same.remove(&v);
        }
    }
}

/// Whether instruction `i` of block `b` writes numbers alike in every lane of the console
/// wave, and (a compare, a carry) lane bits alike in every lane, given what is alike so far.
#[allow(clippy::too_many_arguments)]
fn rule(
    p: &Program,
    st: &Structured,
    a: &Alike,
    b: usize,
    i: usize,
    inst: &Inst,
    own_reads: &[Value],
    group_wide: bool,
    bool_alike: &dyn Fn(&Alike, Bool, usize) -> bool,
) -> (bool, bool) {
    let name = inst.name();
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
    // a lane mask as an operand: every lane's bit of it alike
    let mask_alike = |v: Value| {
        let lo = st.highs.get(&v).copied().unwrap_or(v);
        st.masks.get(&lo).is_some_and(|&m| bool_alike(a, m, b))
    };
    // every register the instruction reads as an operand (including vdst for accumulating ops
    // like `v_fmac_*` / `v_dot*c_*`, not EXEC, nor the old value of a full-overwrite VGPR)
    let operands = || {
        let regs = super::made::operands(p, inst);
        regs.into_iter().filter(|&r| !exec(r)).all(|reg| match inst.read(reg) {
            Some(x) if matches!(reg, Reg::S(_)) && is_mask(x) => mask_alike(x),
            Some(x) => a.holds(x, b),
            None => false,
        })
    };
    // partial writes (16-bit/8-bit VALU ops and d16 loads) preserve the untouched bits of vdst
    let old_dst_ok = || {
        !super::made::keeps_dst(inst)
            || inst
                .writes
                .iter()
                .filter(|w| matches!(w.0, Reg::V(_)))
                .all(|w| inst.read(w.0).is_none_or(|old| a.holds(old, b)))
    };
    // lanes outside EXEC keep the old value: alike only if every lane is outside or none is,
    // and the old value is alike too
    let guard = || match st.guards[b][i] {
        None => true,
        Some(g) => {
            bool_alike(a, g, b)
                && inst.writes.iter().filter(|w| matches!(w.0, Reg::V(_))).all(|w| inst.read(w.0).is_none_or(|old| a.holds(old, b)))
        }
    };
    match &inst.fields {
        Fields::Sop { .. } => {
            let masky = inst.writes.iter().any(|&(r, w)| matches!(r, Reg::S(_)) && (is_mask(w) || exec(r)));
            if masky {
                // SCC of a mask operation as data is "some lane of the wave has it": the halves
                // exchange it where both stand once
                (!group_wide && a.once[b], false)
            } else if super::lower::reads_mask_as_data(st, inst) {
                // a ballot: the halves exchange it where the mask is written, if both stand once
                let ok = inst.reads.iter().all(|&(reg, x)| {
                    if exec(reg) || is_mask(x) {
                        if group_wide {
                            !exec(reg) && mask_alike(x)
                        } else {
                            let lo = st.highs.get(&x).copied().unwrap_or(x);
                            a.def.get(&lo).is_none_or(|&d| a.once[d])
                        }
                    } else {
                        a.holds(x, b)
                    }
                });
                (ok, false)
            } else {
                (inst.reads.iter().all(|&(r, x)| !exec(r) && a.holds(x, b)), false)
            }
        }
        Fields::Smem { .. } => {
            if matches!(name, "s_memtime" | "s_memrealtime" | "s_get_waveid_in_workgroup") {
                (false, false)
            } else {
                (inst.reads.iter().all(|&(_, x)| a.holds(x, b)), false)
            }
        }
        Fields::Valu(v) => {
            match name {
                "v_readfirstlane_b32" => {
                    if inst.writes.iter().any(|w| own_reads.contains(&w.1)) {
                        return (false, false);
                    }
                    // of a value alike in every lane, the lane's own; else the halves
                    // exchange the first lane's where both stand once
                    let src = match v.src.first() {
                        Some(&Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)),
                        _ => None,
                    };
                    return (src.is_some_and(|x| a.holds(x, b)) || (!group_wide && a.once[b]), false);
                }
                // the lane that holds it gives it to both halves where both stand once
                "v_readlane_b32" => {
                    let src = match v.src.first() {
                        Some(&Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)),
                        _ => None,
                    };
                    return (src.is_some_and(|x| a.holds(x, b)) || (!group_wide && a.once[b]), false);
                }
                _ => {}
            }
            if v.dpp.is_some()
                || v.sdwa.is_some()
                || name.starts_with("v_mbcnt")
                || name.starts_with("v_cmpx")
                || name.contains("lane")
            {
                return (false, false);
            }
            // (EXEC or special wave-status constants named as a source)
            if v.src.iter().any(|o| {
                matches!(*o, Operand::Scalar { code, .. } if code == EXEC || code == EXEC + 1)
                    || matches!(*o, Operand::Const(251..=254))
            }) {
                return (false, false);
            }
            let ops = operands();
            (ops && guard() && old_dst_ok(), ops)
        }
        // a load at an address alike in every lane reads one value
        Fields::Buffer { lds: false, tfe: false, .. }
            if name.starts_with("buffer_load_") || name.starts_with("tbuffer_load_") =>
        {
            (operands() && guard() && old_dst_ok(), false)
        }
        Fields::Image { tfe: false, lwe: false, .. }
            if name.starts_with("image_load") || name.starts_with("image_sample") || name.starts_with("image_gather") =>
        {
            (operands() && guard() && old_dst_ok(), false)
        }
        Fields::Flat { lds: false, .. } if name.starts_with("global_load_") => {
            (operands() && guard() && old_dst_ok(), false)
        }
        Fields::Ds { gds: false, .. } if name.starts_with("ds_read") => {
            (a.once[b] && operands() && guard() && old_dst_ok(), false)
        }
        _ => (false, false),
    }
}
