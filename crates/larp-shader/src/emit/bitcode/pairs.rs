//! Lane pairs: a module written for waves of 64 lanes, rewritten so that every thread carries
//! two of those lanes, for a host whose waves have 32.
//!
//! A console wave of 64 lanes then is one host wave: host lane `n` holds console lanes `n`
//! (the thread's first lane, "A") and `n + 32` (its second, "B"). Nothing has to cross from
//! one host wave to another, so the form needs no group barrier and no group memory for the
//! wave-wide values (a ballot is the first lanes' ballot with the second lanes' above it, a
//! reduction is the two reductions combined, a lane read picks the half). A thread group of
//! `g` console threads is declared with `g / 2` host threads.
//!
//! What the module must be: the program as the console runs it, every branch on a lane mask
//! taken by the whole wave ([`crate::structure::structure_wide`] with every such branch), so
//! that the only branches a single lane takes are the ones around a guarded instruction (a
//! store under EXEC). The rewrite then is mechanical:
//! - A value is *uniform* when every lane of the wave computes the same: constants, what is
//!   computed from uniform values alone, and the results of the wave's reductions. Everything
//!   else is *varying* and is computed twice, once per lane of the thread, as is every
//!   instruction with an effect (each lane stores for itself).
//! - A branch on a uniform condition stays: all 64 lanes go the same way. A branch on a
//!   varying condition must close a region with one way in and one join (the guarded
//!   instruction's `if`); the region is run twice in a row, once under each lane's condition,
//!   and the values joined after it are joined once per lane.
//! - The wave operations are the 64-lane wave's: see [`Pairing::wave_op`].
//!
//! Anything else (a wave operation inside a per-lane region, a lane ending the program inside
//! one, group memory, a barrier) is refused with its reason, and the program keeps its other
//! forms.

use std::collections::{HashMap, HashSet};

use super::{Attr, Bin, Inst, Module, Op, Rmw, Term, Ty, TypeDef, V, for_each_operand, map_operands, pred, successors};

type Why = &'static str;

// `dx.op` codes.
const BARRIER: i64 = 80;
const THREAD_ID: i64 = 93;
const THREAD_ID_IN_GROUP: i64 = 95;
const FLAT_THREAD_ID: i64 = 96;
const WAVE_IS_FIRST_LANE: i64 = 110;
const WAVE_LANE_INDEX: i64 = 111;
const WAVE_LANE_COUNT: i64 = 112;
const WAVE_ANY: i64 = 113;
const WAVE_ALL: i64 = 114;
const WAVE_ALL_EQUAL: i64 = 115;
const WAVE_BALLOT: i64 = 116;
const WAVE_READ_AT: i64 = 117;
const WAVE_READ_FIRST: i64 = 118;
const WAVE_ACTIVE_OP: i64 = 119;
const WAVE_ACTIVE_BIT: i64 = 120;
const WAVE_PREFIX_OP: i64 = 121;
const QUAD_READ_AT: i64 = 122;
const QUAD_OP: i64 = 123;
const WAVE_ALL_BIT_COUNT: i64 = 135;
const WAVE_PREFIX_BIT_COUNT: i64 = 136;

const NOT_KNOWN: Why = "lane pairs: a wave or thread operation the pairing does not know";
const IN_REGION: Why = "lane pairs: a wave operation inside a per-lane branch";
const LEAVES: Why = "lane pairs: a lane leaving the program inside a per-lane branch";
const ENTERED: Why = "lane pairs: a per-lane branch entered from elsewhere";
const JOINED: Why = "lane pairs: a per-lane branch joining other paths";
const LOOPS: Why = "lane pairs: a per-lane loop";
const MEMORY: Why = "lane pairs: thread-group memory";
const BALLOT_USE: Why = "lane pairs: a ballot read other than by its dwords";
const REDUCTION: Why = "lane pairs: a wave reduction the pairing does not combine";
const MALFORMED: Why = "lane pairs: the paired module is not well formed";

/// Immediate dominators of the graph `succ` from `root` (Cooper, Harvey and Kennedy;
/// `usize::MAX` for nodes not reached).
fn idoms(succ: &[Vec<usize>], root: usize) -> Vec<usize> {
    let n = succ.len();
    let mut seen = vec![false; n];
    let mut post = Vec::new();
    let mut stack = vec![(root, 0usize)];
    seen[root] = true;
    while let Some(top) = stack.last_mut() {
        let (b, k) = *top;
        top.1 += 1;
        match succ[b].get(k) {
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
        for &s in &succ[b] {
            preds[s].push(b);
        }
    }
    let mut idom = vec![usize::MAX; n];
    idom[root] = root;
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
    idom
}

struct Pairing<'m> {
    m: &'m mut Module,
    /// Per instruction of the module as it came: whether its value differs between lanes.
    var: Vec<bool>,
    /// Per block: the block whose per-lane branch opens the region holding it.
    head: Vec<Option<usize>>,
    /// Per such opening block: where its region joins.
    join: HashMap<usize, usize>,
    /// The joins.
    joins: HashSet<usize>,
    /// The two lanes' values of an instruction, where they are not the instruction itself.
    map: HashMap<u32, [V; 2]>,
    /// The ballots of the first and of the second lanes, by the 64-lane ballot.
    ballots: HashMap<u32, [V; 2]>,
    /// Phis whose operands are named when every block is done: (phi, lane).
    later: Vec<(u32, usize)>,
    /// The console lane and the console thread index of the thread's two lanes.
    lane: [V; 2],
    flat: [V; 2],
}

impl Module {
    /// The `dx.op` code of instruction `i`, if it is such a call.
    pub(super) fn dx_code(&self, i: u32) -> Option<i64> {
        match &self.insts[i as usize].op {
            Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => {
                args.first().and_then(|&a| self.int_value(a))
            }
            _ => None,
        }
    }

    /// Rewrites the module (one written for waves of 64 lanes, see the module notes) for
    /// host waves of 32 whose threads each run console lanes `n` and `n + 32`.
    ///
    /// `counter`: a dword of group memory (the array and the index) from which the host waves
    /// of a group take their console wave's number, with the mode of the group barrier that
    /// orders it; none for a group of one console wave. A GPU need not give a host wave
    /// consecutive thread indices, so the waves count themselves: every thread zeroes the
    /// dword, the group meets, each wave's first lane adds 64 and the wave takes what it
    /// found. In the entry block, which every thread runs.
    pub fn pair_lanes(&mut self, counter: Option<(V, u32, u32)>) -> Result<(), Why> {
        // (no group memory but the counter's)
        let own = counter.map(|c| c.0);
        if (0..self.globals.len()).any(|g| self.globals[g].init.is_none() && own != Some(V::Global(g as u32))) {
            return Err(MEMORY);
        }
        let (rpo, preds, _) = self.analyze();
        let n = self.blocks.len();
        let count = self.insts.len();
        // post-dominators: the reversed graph from an exit node behind every return
        let mut back: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for &b in &rpo {
            let s = successors(self.blocks[b].term);
            if s.is_empty() {
                back[n].push(b);
            }
            for &t in s.iter() {
                back[t].push(b);
            }
        }
        let ipdom = idoms(&back, n);

        // What varies between lanes, and the per-lane regions, to a fixpoint: a region's
        // values and the values joined behind it vary, which can make more branches per-lane.
        let mut var = vec![false; count];
        let mut head: Vec<Option<usize>> = vec![None; n];
        let mut join: HashMap<usize, usize> = HashMap::new();
        loop {
            let mut changed = false;
            // values
            loop {
                let mut more = false;
                let joins: HashSet<usize> = join.values().copied().collect();
                for &b in &rpo {
                    let regional = head[b].is_some();
                    let joined = joins.contains(&b);
                    for (k, &i) in self.blocks[b].phis.iter().chain(&self.blocks[b].body).enumerate() {
                        if var[i as usize] {
                            continue;
                        }
                        let is_var = |v: V| matches!(v, V::Inst(x) if var[x as usize]);
                        let inst = &self.insts[i as usize];
                        let v = regional
                            || joined && k < self.blocks[b].phis.len()
                            || match (self.dx_code(i), &inst.op) {
                                (Some(WAVE_LANE_INDEX | FLAT_THREAD_ID | WAVE_PREFIX_OP), _) => true,
                                (Some(WAVE_ANY | WAVE_ALL | WAVE_BALLOT | WAVE_READ_FIRST | WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT), _) => {
                                    false
                                }
                                (Some(WAVE_READ_AT), Op::Call(_, args)) => args.get(2).is_some_and(|&l| is_var(l)),
                                _ => {
                                    let mut any = self.effect(i);
                                    for_each_operand(&inst.op, |v| any |= is_var(v));
                                    any
                                }
                            };
                        if v {
                            var[i as usize] = true;
                            more = true;
                        }
                    }
                }
                changed |= more;
                if !more {
                    break;
                }
            }
            // regions, anew: outermost first (a region holds the per-lane branches inside it)
            let was = join.clone();
            head.fill(None);
            join.clear();
            let mut dfs_state = vec![0u8; n];
            for &h in &rpo {
                if head[h].is_some() {
                    continue;
                }
                let Some(Term::CondBr(c, t, f)) = self.blocks[h].term else { continue };
                if t == f || !matches!(c, V::Inst(x) if var[x as usize]) {
                    continue;
                }
                let j = ipdom[h];
                if j >= n {
                    return Err(LEAVES);
                }
                let mut region = Vec::new();
                let mut stack = vec![t, f];
                while let Some(x) = stack.pop() {
                    if x == j || head[x] == Some(h) {
                        continue;
                    }
                    if x == h {
                        return Err(LOOPS);
                    }
                    if head[x].is_some() {
                        return Err(ENTERED);
                    }
                    head[x] = Some(h);
                    region.push(x);
                    stack.extend(successors(self.blocks[x].term).iter().copied());
                }
                let inside = |p: usize| p == h || head[p] == Some(h);
                if region.iter().any(|&x| !preds[x].iter().all(|&p| inside(p))) {
                    return Err(ENTERED);
                }
                if !preds[j].iter().all(|&p| inside(p)) {
                    return Err(JOINED);
                }
                // Refuse any loop nested inside the per-lane region (a cycle among its
                // blocks), while keeping acyclic nested branches (diamonds).
                for &start in &region {
                    if dfs_state[start] != 0 {
                        continue;
                    }
                    let mut dfs = vec![(start, false)];
                    while let Some((u, leaving)) = dfs.pop() {
                        if leaving {
                            dfs_state[u] = 2;
                            continue;
                        }
                        if dfs_state[u] == 2 {
                            continue;
                        }
                        dfs_state[u] = 1;
                        dfs.push((u, true));
                        for &v in successors(self.blocks[u].term).iter() {
                            if head[v] != Some(h) {
                                continue;
                            }
                            if dfs_state[v] == 1 {
                                return Err(LOOPS);
                            }
                            if dfs_state[v] == 0 {
                                dfs.push((v, false));
                            }
                        }
                    }
                }
                join.insert(h, j);
            }
            if !changed && was == join {
                break;
            }
        }

        // what the rewrite cannot carry
        let mut ballots: HashSet<u32> = HashSet::new();
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let inst = &self.insts[i as usize];
                if matches!(inst.op, Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..)) {
                    return Err(MEMORY);
                }
                let Some(code) = self.dx_code(i) else { continue };
                // (whatever else asks which lanes run it)
                if let Op::Call(f, _) = &inst.op
                    && super::opt::effect(&self.funcs[*f as usize]) == super::opt::Effect::Lanes
                    && !matches!(code, WAVE_LANE_INDEX | WAVE_ANY | WAVE_ALL | WAVE_BALLOT..=WAVE_PREFIX_OP)
                {
                    return Err(NOT_KNOWN);
                }
                match code {
                    BARRIER => return Err(MEMORY),
                    THREAD_ID | THREAD_ID_IN_GROUP | WAVE_IS_FIRST_LANE | WAVE_LANE_COUNT | WAVE_ALL_EQUAL | QUAD_READ_AT
                    | QUAD_OP | WAVE_ALL_BIT_COUNT | WAVE_PREFIX_BIT_COUNT => return Err(NOT_KNOWN),
                    WAVE_ANY | WAVE_ALL | WAVE_BALLOT | WAVE_READ_AT | WAVE_READ_FIRST | WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT
                    | WAVE_PREFIX_OP
                        if head[b].is_some() =>
                    {
                        return Err(IN_REGION);
                    }
                    WAVE_BALLOT => {
                        ballots.insert(i);
                    }
                    WAVE_ACTIVE_OP | WAVE_PREFIX_OP => {
                        let Op::Call(_, args) = &inst.op else { unreachable!() };
                        let op = args.get(2).and_then(|&a| self.int_value(a));
                        let plain = matches!(
                            self.types[inst.ty.0 as usize],
                            TypeDef::Int(32) | TypeDef::Float | TypeDef::Double
                        );
                        let double = self.types[inst.ty.0 as usize] == TypeDef::Double;
                        let ok = match (code, op) {
                            (_, Some(0)) => plain,
                            (WAVE_ACTIVE_OP, Some(2 | 3)) => plain && !double,
                            _ => false,
                        };
                        if !ok {
                            return Err(REDUCTION);
                        }
                    }
                    WAVE_ACTIVE_BIT => {
                        let Op::Call(_, args) = &inst.op else { unreachable!() };
                        if !matches!(args.get(2).and_then(|&a| self.int_value(a)), Some(0..=2)) {
                            return Err(REDUCTION);
                        }
                    }
                    _ => {}
                }
            }
        }
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let inst = &self.insts[i as usize];
                let mut bad = false;
                for_each_operand(&inst.op, |v| {
                    bad |= matches!(v, V::Inst(x) if ballots.contains(&x)) && !matches!(inst.op, Op::Extract(_, 0 | 1));
                });
                if bad {
                    return Err(BALLOT_USE);
                }
            }
        }

        // The thread's two lanes and their console thread indices, at the top of the entry
        // block.
        let i32t = self.int(32);
        let mut pro: Vec<u32> = Vec::new();
        let lane_a = {
            let f = self.dx_func("waveGetLaneIndex", Attr::ReadOnly, i32t, &[]);
            let code = self.i32(WAVE_LANE_INDEX as u32);
            self.make(&mut pro, i32t, Op::Call(f, vec![code]))
        };
        let k32 = self.i32(32);
        let lane_b = self.make(&mut pro, i32t, Op::Bin(Bin::Add, lane_a, k32));
        let base = match counter {
            None => self.i32(0),
            Some((lds, slot, mode)) => {
                let TypeDef::Ptr(arr, space) = self.types[self.type_of(lds).0 as usize] else {
                    return Err(MEMORY);
                };
                let TypeDef::Array(_, elem) = self.types[arr.0 as usize] else {
                    return Err(MEMORY);
                };
                let pty = self.ptr_in(elem, space);
                let (zero, slot) = (self.i32(0), self.i32(slot));
                let void = self.void();
                let ptr = self.make(&mut pro, pty, Op::Gep(arr, lds, vec![zero, slot]));
                self.make(&mut pro, void, Op::Store(ptr, zero));
                let f = self.dx_func("barrier", Attr::NoDuplicate, void, &[i32t]);
                let (code, mode) = (self.i32(BARRIER as u32), self.i32(mode));
                self.make(&mut pro, void, Op::Call(f, vec![code, mode]));
                let first = {
                    let i1t = self.int(1);
                    self.make(&mut pro, i1t, Op::Cmp(pred::EQ, lane_a, zero))
                };
                let k64 = self.i32(64);
                let add = self.make(&mut pro, i32t, Op::Select(first, k64, zero));
                let ptr = self.make(&mut pro, pty, Op::Gep(arr, lds, vec![zero, slot]));
                let old = self.make(&mut pro, i32t, Op::AtomicRmw(Rmw::Add, ptr, add));
                let f = self.dx_func("waveReadLaneFirst.i32", Attr::NoUnwind, i32t, &[i32t]);
                let code = self.i32(WAVE_READ_FIRST as u32);
                self.make(&mut pro, i32t, Op::Call(f, vec![code, old]))
            }
        };
        let flat_a = self.make(&mut pro, i32t, Op::Bin(Bin::Add, base, lane_a));
        let flat_b = self.make(&mut pro, i32t, Op::Bin(Bin::Add, flat_a, k32));

        let joins = join.values().copied().collect();
        let mut p = Pairing {
            m: self,
            var,
            head,
            join,
            joins,
            map: HashMap::new(),
            ballots: HashMap::new(),
            later: Vec::new(),
            lane: [lane_a, lane_b],
            flat: [flat_a, flat_b],
        };
        // (every lane's own number and thread index, wherever they are asked for)
        for &b in &rpo {
            for &i in &p.m.blocks[b].body {
                match p.m.dx_code(i) {
                    Some(WAVE_LANE_INDEX) => {
                        p.map.insert(i, p.lane);
                    }
                    Some(FLAT_THREAD_ID) => {
                        p.map.insert(i, p.flat);
                    }
                    _ => {}
                }
            }
        }
        for &b in &rpo {
            if p.head[b].is_some() {
                continue; // with its region
            }
            p.block(b, if b == 0 { std::mem::take(&mut pro) } else { Vec::new() })?;
        }
        for (i, lane) in std::mem::take(&mut p.later) {
            let mut op = p.m.insts[i as usize].op.clone();
            map_operands(&mut op, |v| *v = p.at(*v, lane));
            p.m.insts[i as usize].op = op;
        }
        self.well_formed()
    }

    /// The declaration of `dx.op.<name>` returning `ret` for `params` after the code.
    fn dx_func(&mut self, name: &str, attr: Attr, ret: Ty, params: &[Ty]) -> u32 {
        let i32t = self.int(32);
        let mut all = vec![i32t];
        all.extend_from_slice(params);
        let fty = self.func_ty(ret, all);
        self.ptr(fty);
        let V::Func(f) = self.function(&format!("dx.op.{name}"), fty, Some(attr), false) else {
            unreachable!()
        };
        f
    }

    /// A new instruction at the end of `out`.
    fn make(&mut self, out: &mut Vec<u32>, ty: Ty, op: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        out.push(i);
        V::Inst(i)
    }

    /// Whether instruction `i` does something beyond giving its value (a store, an atomic, a
    /// call that writes): every lane then does it for itself.
    fn effect(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => super::opt::effect(&self.funcs[*f as usize]) == super::opt::Effect::Writes,
            _ => false,
        }
    }

    /// Whether every value read is defined where it is read (in a block dominating the
    /// reader, or its predecessor for a phi), every phi names each predecessor once, and every
    /// instruction stands in one block. The rewrite's own check: a module that fails it is
    /// not written.
    fn well_formed(&self) -> Result<(), Why> {
        let (rpo, preds, idom) = self.analyze();
        let mut place: Vec<Option<(usize, usize)>> = vec![None; self.insts.len()];
        for &b in &rpo {
            let blk = &self.blocks[b];
            for (k, &i) in blk.phis.iter().chain(&blk.body).enumerate() {
                if place[i as usize].replace((b, k)).is_some() {
                    return Err(MALFORMED);
                }
            }
        }
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        // `v` is there at the end of block `b`
        let at_end = |v: V, b: usize| match v {
            V::Inst(x) => place[x as usize].is_some_and(|(d, _)| dominates(d, b)),
            _ => true,
        };
        for &b in &rpo {
            let blk = &self.blocks[b];
            for (k, &i) in blk.phis.iter().chain(&blk.body).enumerate() {
                let inst = &self.insts[i as usize];
                if let Op::Phi(inc) = &inst.op {
                    if k >= blk.phis.len() {
                        return Err(MALFORMED);
                    }
                    let mut from: Vec<usize> = inc.iter().map(|x| x.1).collect();
                    let mut want = preds[b].clone();
                    from.sort_unstable();
                    want.sort_unstable();
                    want.dedup();
                    if from != want || !inc.iter().all(|&(v, q)| at_end(v, q) && self.type_of(v) == inst.ty) {
                        return Err(MALFORMED);
                    }
                    continue;
                }
                let mut ok = k >= blk.phis.len();
                for_each_operand(&inst.op, |v| {
                    ok &= match v {
                        V::Inst(x) => match place[x as usize] {
                            Some((d, at)) if d == b => at < k,
                            Some((d, _)) => dominates(d, b),
                            None => false,
                        },
                        _ => true,
                    };
                });
                if !ok {
                    return Err(MALFORMED);
                }
            }
            match blk.term {
                Some(Term::CondBr(c, ..)) if !at_end(c, b) => return Err(MALFORMED),
                None => return Err(MALFORMED),
                _ => {}
            }
        }
        Ok(())
    }
}

impl Pairing<'_> {
    /// `v` in the thread's lane `lane` (0: the first, 1: the second).
    fn at(&self, v: V, lane: usize) -> V {
        match v {
            V::Inst(i) => self.map.get(&i).map_or(v, |x| x[lane]),
            _ => v,
        }
    }

    /// One block all 64 lanes run together, starting with `out`; and, when its branch is one
    /// each lane takes for itself, the region behind it.
    fn block(&mut self, b: usize, mut out: Vec<u32>) -> Result<(), Why> {
        if !self.joins.contains(&b) {
            // (a join's phis were made per lane with its region)
            let mut phis = Vec::new();
            for i in std::mem::take(&mut self.m.blocks[b].phis) {
                phis.push(i);
                self.later.push((i, 0));
                if self.var[i as usize] {
                    let inst = self.m.insts[i as usize].clone();
                    let V::Inst(second) = self.m.make(&mut phis, inst.ty, inst.op) else { unreachable!() };
                    self.later.push((second, 1));
                    self.map.insert(i, [V::Inst(i), V::Inst(second)]);
                }
            }
            self.m.blocks[b].phis = phis;
        }
        for i in std::mem::take(&mut self.m.blocks[b].body) {
            self.inst(i, &mut out)?;
        }
        self.m.blocks[b].body = out;
        if let Some(Term::CondBr(c, t, f)) = self.m.blocks[b].term {
            match self.join.get(&b).copied() {
                Some(j) => self.region(b, j, c, t, f),
                None => self.m.blocks[b].term = Some(Term::CondBr(self.at(c, 0), t, f)),
            }
        }
        Ok(())
    }

    /// The region between the per-lane branch closing `h` and its join `j`, twice: the
    /// blocks as they are for the first lane, joined in a new block that branches for the
    /// second lane into a copy of them, which joins in `j`.
    fn region(&mut self, h: usize, j: usize, c: V, t: usize, f: usize) {
        let region: Vec<usize> = (0..self.head.len()).filter(|&x| self.head[x] == Some(h)).collect();
        let own = |m: &Module, i: u32| matches!(m.dx_code(i), Some(WAVE_LANE_INDEX | FLAT_THREAD_ID));
        let first_join = self.m.new_block();
        // the second lane's copy, from the instructions as they came
        let copy: HashMap<usize, usize> = region.iter().map(|&x| (x, self.m.new_block())).collect();
        let mut local: HashMap<u32, V> = HashMap::new();
        for &x in &region {
            let cx = copy[&x];
            for i in self.m.blocks[x].phis.clone() {
                let inst = self.m.insts[i as usize].clone();
                let mut phis = std::mem::take(&mut self.m.blocks[cx].phis);
                local.insert(i, self.m.make(&mut phis, inst.ty, inst.op));
                self.m.blocks[cx].phis = phis;
            }
            for i in self.m.blocks[x].body.clone() {
                if own(self.m, i) {
                    continue;
                }
                let inst = self.m.insts[i as usize].clone();
                let mut body = std::mem::take(&mut self.m.blocks[cx].body);
                local.insert(i, self.m.make(&mut body, inst.ty, inst.op));
                self.m.blocks[cx].body = body;
            }
        }
        let second = |p: &Self, v: V| match v {
            V::Inst(i) => local.get(&i).copied().unwrap_or_else(|| p.at(v, 1)),
            _ => v,
        };
        let to_copy = |x: usize| copy.get(&x).copied().unwrap_or(x);
        for &x in &region {
            let cx = copy[&x];
            for i in self.m.blocks[cx].phis.iter().chain(&self.m.blocks[cx].body).copied().collect::<Vec<_>>() {
                let mut op = self.m.insts[i as usize].op.clone();
                map_operands(&mut op, |v| *v = second(self, *v));
                if let Op::Phi(inc) = &mut op {
                    for e in inc.iter_mut() {
                        e.1 = if e.1 == h { first_join } else { to_copy(e.1) };
                    }
                }
                self.m.insts[i as usize].op = op;
            }
            self.m.blocks[cx].term = match self.m.blocks[x].term {
                Some(Term::Br(a)) => Some(Term::Br(to_copy(a))),
                Some(Term::CondBr(k, a, e)) => Some(Term::CondBr(second(self, k), to_copy(a), to_copy(e))),
                other => other,
            };
        }
        // the first lane's: the region itself, joining in the new block
        let to_first = |x: usize| if x == j { first_join } else { x };
        for &x in &region {
            let body: Vec<u32> = self.m.blocks[x].body.iter().copied().filter(|&i| !own(self.m, i)).collect();
            for &i in self.m.blocks[x].phis.iter().chain(&body) {
                let mut op = self.m.insts[i as usize].op.clone();
                map_operands(&mut op, |v| *v = self.at(*v, 0));
                self.m.insts[i as usize].op = op;
            }
            self.m.blocks[x].body = body;
            self.m.blocks[x].term = match self.m.blocks[x].term {
                Some(Term::Br(a)) => Some(Term::Br(to_first(a))),
                Some(Term::CondBr(k, a, e)) => Some(Term::CondBr(self.at(k, 0), to_first(a), to_first(e))),
                other => other,
            };
        }
        self.m.blocks[h].term = Some(Term::CondBr(self.at(c, 0), to_first(t), to_first(f)));
        self.m.blocks[first_join].term = Some(Term::CondBr(self.at(c, 1), to_copy(t), to_copy(f)));
        // what the region joins, once per lane
        for i in self.m.blocks[j].phis.clone() {
            let inst = self.m.insts[i as usize].clone();
            let Op::Phi(inc) = inst.op else { unreachable!() };
            let a: Vec<(V, usize)> = inc.iter().map(|&(v, q)| (self.at(v, 0), q)).collect();
            let b: Vec<(V, usize)> =
                inc.iter().map(|&(v, q)| (second(self, v), if q == h { first_join } else { to_copy(q) })).collect();
            let mut phis = std::mem::take(&mut self.m.blocks[first_join].phis);
            let first = self.m.make(&mut phis, inst.ty, Op::Phi(a));
            self.m.blocks[first_join].phis = phis;
            self.m.insts[i as usize].op = Op::Phi(b);
            self.map.insert(i, [first, V::Inst(i)]);
        }
    }

    /// One instruction where all 64 lanes are: once if it is uniform and has no effect, else
    /// once per lane of the thread; a wave operation as the 64-lane wave's.
    fn inst(&mut self, i: u32, out: &mut Vec<u32>) -> Result<(), Why> {
        let inst = self.m.insts[i as usize].clone();
        let code = self.m.dx_code(i);
        if let (Some(WAVE_LANE_INDEX | FLAT_THREAD_ID), _) = (code, &inst.op) {
            return Ok(()); // named before (`map`)
        }
        if let Op::Extract(V::Inst(agg), k) = inst.op
            && let Some(&halves) = self.ballots.get(&agg)
        {
            // dword 0 is the first lanes' ballot, dword 1 the second lanes'
            self.m.insts[i as usize].op = Op::Extract(halves[k as usize], 0);
            out.push(i);
            return Ok(());
        }
        if let (Some(code @ WAVE_IS_FIRST_LANE..=WAVE_PREFIX_OP), Op::Call(f, args)) = (code, &inst.op) {
            return self.wave_op(i, code, *f, args, inst.ty, out);
        }
        let (mut a, mut b) = (inst.op.clone(), inst.op);
        map_operands(&mut a, |v| *v = self.at(*v, 0));
        map_operands(&mut b, |v| *v = self.at(*v, 1));
        let twice = self.m.effect(i) || {
            let mut differ = false;
            let mut second = Vec::new();
            for_each_operand(&b, |v| second.push(v));
            let mut k = 0;
            for_each_operand(&a, |v| {
                differ |= second[k] != v;
                k += 1;
            });
            differ
        };
        self.m.insts[i as usize].op = a;
        out.push(i);
        if twice {
            let second = self.m.make(out, inst.ty, b);
            self.map.insert(i, [V::Inst(i), second]);
        }
        Ok(())
    }

    /// A wave operation of the 64-lane wave, where all its lanes are (so all 32 host lanes
    /// are, each with both its lanes):
    /// - a ballot: the first lanes' ballot (dword 0) and the second lanes' (dword 1);
    /// - "some lane" / "every lane": of the thread's two lanes joined;
    /// - the first lane's value: host lane 0's first lane's;
    /// - the value at a lane: read in the half that holds the lane;
    /// - a reduction: the first lanes' and the second lanes' combined by its operation;
    /// - a prefix sum: the first lanes' prefix; for a second lane, all the first lanes'
    ///   total and the second lanes' prefix.
    fn wave_op(&mut self, i: u32, code: i64, f: u32, args: &[V], ty: Ty, out: &mut Vec<u32>) -> Result<(), Why> {
        let x = args.get(1).copied().ok_or(NOT_KNOWN)?;
        let (xa, xb) = (self.at(x, 0), self.at(x, 1));
        // the operation with another operand in place of `x`
        let with = |x: V| {
            let mut all = args.to_vec();
            all[1] = x;
            Op::Call(f, all)
        };
        match code {
            WAVE_BALLOT => {
                self.m.insts[i as usize].op = with(xa);
                out.push(i);
                let second = if xa == xb { V::Inst(i) } else { self.m.make(out, ty, with(xb)) };
                self.ballots.insert(i, [V::Inst(i), second]);
            }
            WAVE_ANY | WAVE_ALL => {
                let both = if xa == xb {
                    xa
                } else {
                    let i1t = self.m.int(1);
                    let join = if code == WAVE_ANY { Bin::Or } else { Bin::And };
                    self.m.make(out, i1t, Op::Bin(join, xa, xb))
                };
                self.m.insts[i as usize].op = with(both);
                out.push(i);
            }
            WAVE_READ_FIRST => {
                self.m.insts[i as usize].op = with(xa);
                out.push(i);
            }
            WAVE_READ_AT => {
                let lane = args.get(2).copied().ok_or(NOT_KNOWN)?;
                if xa == xb {
                    // every lane holds it
                    self.map.insert(i, [xa, xa]);
                    return Ok(());
                }
                let (i1t, i32t) = (self.m.int(1), self.m.int(32));
                let (zero, k31, k32) = (self.m.i32(0), self.m.i32(31), self.m.i32(32));
                let mut read = |p: &mut Self, lane: V| {
                    // GFX10 `v_readlane_b32` masks the lane index to 6 bits (`lane & 63`):
                    // `(lane & 63) & 31 == lane & 31`, and bit 5 selects the console half
                    // (`(lane & 32) == 0` -> lanes 0..31).
                    let within = p.m.make(out, i32t, Op::Bin(Bin::And, lane, k31));
                    let a = p.m.make(out, ty, Op::Call(f, vec![args[0], xa, within]));
                    let b = p.m.make(out, ty, Op::Call(f, vec![args[0], xb, within]));
                    let hi = p.m.make(out, i32t, Op::Bin(Bin::And, lane, k32));
                    let low = p.m.make(out, i1t, Op::Cmp(pred::EQ, hi, zero));
                    p.m.make(out, ty, Op::Select(low, a, b))
                };
                let (la, lb) = (self.at(lane, 0), self.at(lane, 1));
                let a = read(self, la);
                let b = if la == lb { a } else { read(self, lb) };
                self.map.insert(i, [a, b]);
            }
            WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT => {
                self.m.insts[i as usize].op = with(xa);
                out.push(i);
                let a = V::Inst(i);
                let b = if xa == xb { a } else { self.m.make(out, ty, with(xb)) };
                let op = args.get(2).and_then(|&k| self.m.int_value(k)).ok_or(REDUCTION)?;
                let both = match (code, op) {
                    (WAVE_ACTIVE_OP, 0) => self.m.make(out, ty, Op::Bin(Bin::Add, a, b)),
                    (WAVE_ACTIVE_OP, 2 | 3) => {
                        let float = self.m.types[ty.0 as usize] == TypeDef::Float;
                        let unsigned = args.get(3).and_then(|&k| self.m.int_value(k)) == Some(1);
                        // FMax 35, FMin 36, IMax 37, IMin 38, UMax 39, UMin 40
                        let binary = match (float, unsigned, op == 3) {
                            (true, _, true) => 35,
                            (true, _, false) => 36,
                            (false, false, true) => 37,
                            (false, false, false) => 38,
                            (false, true, true) => 39,
                            (false, true, false) => 40,
                        };
                        let g = self.m.dx_func(if float { "binary.f32" } else { "binary.i32" }, Attr::ReadNone, ty, &[ty, ty]);
                        let k = self.m.i32(binary);
                        self.m.make(out, ty, Op::Call(g, vec![k, a, b]))
                    }
                    (WAVE_ACTIVE_BIT, 0) => self.m.make(out, ty, Op::Bin(Bin::And, a, b)),
                    (WAVE_ACTIVE_BIT, 1) => self.m.make(out, ty, Op::Bin(Bin::Or, a, b)),
                    (WAVE_ACTIVE_BIT, 2) => self.m.make(out, ty, Op::Bin(Bin::Xor, a, b)),
                    _ => return Err(REDUCTION),
                };
                self.map.insert(i, [both, both]);
            }
            WAVE_PREFIX_OP => {
                self.m.insts[i as usize].op = with(xa);
                out.push(i);
                let sfx = match self.m.types[ty.0 as usize] {
                    TypeDef::Int(32) => "i32",
                    TypeDef::Float => "f32",
                    TypeDef::Double => "f64",
                    _ => return Err(REDUCTION),
                };
                let i8t = self.m.int(8);
                let g = self.m.dx_func(&format!("waveActiveOp.{sfx}"), Attr::NoUnwind, ty, &[ty, i8t, i8t]);
                let (k, sum) = (self.m.i32(WAVE_ACTIVE_OP as u32), self.m.i8(0));
                let float = matches!(self.m.types[ty.0 as usize], TypeDef::Float | TypeDef::Double);
                let sign = self.m.i8(u8::from(!float));
                let total = self.m.make(out, ty, Op::Call(g, vec![k, xa, sum, sign]));
                let below = self.m.make(out, ty, with(xb));
                let second = self.m.make(out, ty, Op::Bin(Bin::Add, total, below));
                self.map.insert(i, [V::Inst(i), second]);
            }
            _ => return Err(NOT_KNOWN),
        }
        Ok(())
    }
}

#[cfg(test)]
impl Module {
    /// Interprets a paired wave32 compute module across all 32 host lanes (representing one
    /// 64-lane console wave) and returns every `dx.op.textureStore.*` write as
    /// `(x, y) -> [r_bits, g_bits, b_bits, a_bits]`.
    pub(crate) fn eval_wave32_texture_stores(&self) -> Result<std::collections::BTreeMap<(u32, u32), [u32; 4]>, String> {
        let n = self.blocks.len();
        let (rpo, _, _) = self.analyze();
        let mut back: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for &b in &rpo {
            let s = successors(self.blocks[b].term);
            if s.is_empty() {
                back[n].push(b);
            }
            for &t in s.iter() {
                back[t].push(b);
            }
        }
        let ipdom = idoms(&back, n);

        let mut vals: Vec<[u32; 32]> = vec![[0; 32]; self.insts.len()];
        let mut ballots: HashMap<u32, u32> = HashMap::new();
        let mut stores: std::collections::BTreeMap<(u32, u32), [u32; 4]> = std::collections::BTreeMap::new();

        let read_v = |v: V, vals: &[[u32; 32]]| -> Result<[u32; 32], String> {
            match v {
                V::Const(i) => {
                    let (ty, c) = &self.consts[i as usize];
                    let w = match c {
                        super::Const::Int(x) => {
                            if self.types[ty.0 as usize] == TypeDef::Int(1) {
                                u32::from(*x != 0)
                            } else {
                                *x as u32
                            }
                        }
                        super::Const::Float(bits) => *bits,
                        super::Const::Undef => 0,
                        super::Const::Aggregate(_) => 0,
                    };
                    Ok([w; 32])
                }
                V::Inst(id) => Ok(vals[id as usize]),
                V::Global(_) | V::Func(_) => Ok([0; 32]),
            }
        };

        // Reconvergence frame: (join_block, pending_branches: Vec<(target_block, mask, pred_block)>, arrived_mask)
        struct Frame {
            join: usize,
            pending: Vec<(usize, u32)>,
            arrived: u32,
        }
        let mut stack: Vec<Frame> = Vec::new();
        let mut cur = 0usize;
        let mut active: u32 = u32::MAX;
        let mut last_block = [0usize; 32];
        let mut steps = 0usize;

        loop {
            steps += 1;
            if steps > 10_000 {
                return Err("interpreter step limit exceeded".into());
            }
            let blk = &self.blocks[cur];
            // Evaluate phis simultaneously using `last_block` for each active lane.
            let mut phi_out: Vec<(u32, [u32; 32])> = Vec::with_capacity(blk.phis.len());
            for &id in &blk.phis {
                let Op::Phi(inc) = &self.insts[id as usize].op else {
                    return Err(format!("non-phi instruction {id} in phi list"));
                };
                let mut out = vals[id as usize];
                for lane in 0..32usize {
                    if (active >> lane) & 1 == 0 {
                        continue;
                    }
                    let pred_b = last_block[lane];
                    let &(v, _) = inc
                        .iter()
                        .find(|&&(_, b)| b == pred_b)
                        .ok_or_else(|| format!("phi {id} in block {cur} missing pred {pred_b}"))?;
                    out[lane] = read_v(v, &vals)?[lane];
                }
                phi_out.push((id, out));
            }
            for (id, out) in phi_out {
                vals[id as usize] = out;
            }

            for &id in &blk.body {
                let inst = &self.insts[id as usize];
                let mut out = vals[id as usize];
                match &inst.op {
                    Op::Bin(op, a, b) => {
                        let va = read_v(*a, &vals)?;
                        let vb = read_v(*b, &vals)?;
                        let is_i1 = self.types[inst.ty.0 as usize] == TypeDef::Int(1);
                        for lane in 0..32usize {
                            if (active >> lane) & 1 == 0 {
                                continue;
                            }
                            let (x, y) = (va[lane], vb[lane]);
                            let r = match op {
                                Bin::Add => x.wrapping_add(y),
                                Bin::Sub => x.wrapping_sub(y),
                                Bin::Mul => x.wrapping_mul(y),
                                Bin::UDiv => x.checked_div(y).unwrap_or(0),
                                Bin::SDiv => (x as i32).checked_div(y as i32).unwrap_or(0) as u32,
                                Bin::URem => x.checked_rem(y).unwrap_or(0),
                                Bin::Shl => x.wrapping_shl(y),
                                Bin::LShr => x.wrapping_shr(y),
                                Bin::AShr => (x as i32).wrapping_shr(y) as u32,
                                Bin::And => x & y,
                                Bin::Or => x | y,
                                Bin::Xor => x ^ y,
                            };
                            out[lane] = if is_i1 { r & 1 } else { r };
                        }
                    }
                    Op::Cmp(p, a, b) => {
                        let va = read_v(*a, &vals)?;
                        let vb = read_v(*b, &vals)?;
                        for lane in 0..32usize {
                            if (active >> lane) & 1 == 0 {
                                continue;
                            }
                            let (x, y) = (va[lane], vb[lane]);
                            let r = match *p {
                                pred::EQ => x == y,
                                pred::NE => x != y,
                                pred::IUGT => x > y,
                                pred::IUGE => x >= y,
                                pred::IULT => x < y,
                                pred::IULE => x <= y,
                                pred::SGT => (x as i32) > (y as i32),
                                pred::SGE => (x as i32) >= (y as i32),
                                pred::SLT => (x as i32) < (y as i32),
                                pred::SLE => (x as i32) <= (y as i32),
                                _ => return Err(format!("unsupported cmp predicate {p}")),
                            };
                            out[lane] = u32::from(r);
                        }
                    }
                    Op::Select(c, t, f) => {
                        let vc = read_v(*c, &vals)?;
                        let vt = read_v(*t, &vals)?;
                        let vf = read_v(*f, &vals)?;
                        for lane in 0..32usize {
                            if (active >> lane) & 1 == 0 {
                                continue;
                            }
                            out[lane] = if vc[lane] != 0 { vt[lane] } else { vf[lane] };
                        }
                    }
                    Op::Cast(cast, x) => {
                        let vx = read_v(*x, &vals)?;
                        let src_bits = match self.types[self.type_of(*x).0 as usize] {
                            TypeDef::Int(b) => b,
                            _ => 32,
                        };
                        let dst_bits = match self.types[inst.ty.0 as usize] {
                            TypeDef::Int(b) => b,
                            _ => 32,
                        };
                        for lane in 0..32usize {
                            if (active >> lane) & 1 == 0 {
                                continue;
                            }
                            out[lane] = match cast {
                                super::Cast::ZExt | super::Cast::Bitcast => vx[lane],
                                super::Cast::Trunc => {
                                    if dst_bits > 0 && dst_bits < 32 {
                                        vx[lane] & ((1u32 << dst_bits) - 1)
                                    } else {
                                        vx[lane]
                                    }
                                }
                                super::Cast::SExt => {
                                    let extended = if src_bits > 0 && src_bits < 32 {
                                        let shift = 32 - src_bits;
                                        (((vx[lane] << shift) as i32) >> shift) as u32
                                    } else {
                                        vx[lane]
                                    };
                                    if dst_bits > 0 && dst_bits < 32 {
                                        extended & ((1u32 << dst_bits) - 1)
                                    } else {
                                        extended
                                    }
                                }
                                _ => return Err(format!("unsupported cast {cast:?}")),
                            };
                        }
                    }
                    Op::Extract(V::Inst(agg), idx) => {
                        if let Some(&mask) = ballots.get(agg) {
                            let w = if *idx == 0 { mask } else { 0 };
                            out = [w; 32];
                        } else {
                            out = [0; 32];
                        }
                    }
                    Op::Extract(..) | Op::Gep(..) | Op::Load(..) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {
                        out = [0; 32];
                    }
                    Op::Call(f, args) => {
                        let fname = self.funcs[*f as usize].name.as_str();
                        let code = self.dx_code(id);
                        match code {
                            Some(WAVE_LANE_INDEX) => {
                                for (lane, slot) in out.iter_mut().enumerate() {
                                    *slot = lane as u32;
                                }
                            }
                            Some(WAVE_ANY) => {
                                let vc = read_v(args[1], &vals)?;
                                let any = (0..32usize).any(|l| (active >> l) & 1 != 0 && vc[l] != 0);
                                out = [u32::from(any); 32];
                            }
                            Some(WAVE_ALL) => {
                                let vc = read_v(args[1], &vals)?;
                                let all = (0..32usize).all(|l| (active >> l) & 1 == 0 || vc[l] != 0);
                                out = [u32::from(all); 32];
                            }
                            Some(WAVE_BALLOT) => {
                                let vc = read_v(args[1], &vals)?;
                                let mut mask = 0u32;
                                for lane in 0..32usize {
                                    if (active >> lane) & 1 != 0 && vc[lane] != 0 {
                                        mask |= 1u32 << lane;
                                    }
                                }
                                ballots.insert(id, mask);
                                out = [mask; 32];
                            }
                            Some(WAVE_READ_AT) => {
                                let vx = read_v(args[1], &vals)?;
                                let vl = read_v(args[2], &vals)?;
                                for lane in 0..32usize {
                                    if (active >> lane) & 1 == 0 {
                                        continue;
                                    }
                                    if vl[lane] >= 32 {
                                        return Err(format!(
                                            "WAVE_READ_AT out-of-range host lane {} by lane {lane}",
                                            vl[lane]
                                        ));
                                    }
                                    let src = vl[lane] as usize;
                                    if (active >> src) & 1 == 0 {
                                        return Err(format!(
                                            "WAVE_READ_AT from inactive host lane {src} by lane {lane} (active={active:#010x})"
                                        ));
                                    }
                                    out[lane] = vx[src];
                                }
                            }
                            Some(WAVE_READ_FIRST) => {
                                let vx = read_v(args[1], &vals)?;
                                let first = active.trailing_zeros() as usize;
                                out = [vx[first.min(31)]; 32];
                            }
                            Some(67) if fname.starts_with("dx.op.textureStore.") => {
                                let vx = read_v(args[2], &vals)?;
                                let vy = read_v(args[3], &vals)?;
                                let vr = read_v(args[5], &vals)?;
                                let vg = read_v(args[6], &vals)?;
                                let vb = read_v(args[7], &vals)?;
                                let va = read_v(args[8], &vals)?;
                                for lane in 0..32usize {
                                    if (active >> lane) & 1 != 0 {
                                        stores.insert((vx[lane], vy[lane]), [vr[lane], vg[lane], vb[lane], va[lane]]);
                                    }
                                }
                            }
                            _ => {
                                // Handles, barriers, descriptor loads: return 0.
                                out = [0; 32];
                            }
                        }
                    }
                    Op::Phi(_) => unreachable!(),
                }
                vals[id as usize] = out;
            }

            let term = blk.term.ok_or_else(|| format!("block {cur} missing terminator"))?;
            for lane in 0..32usize {
                if (active >> lane) & 1 != 0 {
                    last_block[lane] = cur;
                }
            }
            let next = match term {
                Term::Ret => {
                    if let Some(frame) = stack.last_mut()
                        && let Some((b, m)) = frame.pending.pop()
                    {
                        cur = b;
                        active = m;
                        continue;
                    }
                    break;
                }
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => {
                    let vc = read_v(c, &vals)?;
                    let mut t_mask = 0u32;
                    let mut f_mask = 0u32;
                    for lane in 0..32usize {
                        if (active >> lane) & 1 != 0 {
                            if vc[lane] != 0 {
                                t_mask |= 1u32 << lane;
                            } else {
                                f_mask |= 1u32 << lane;
                            }
                        }
                    }
                    if t_mask == 0 {
                        f
                    } else if f_mask == 0 {
                        t
                    } else {
                        let join = ipdom[cur];
                        let mut pending = Vec::new();
                        let mut arrived = 0u32;
                        if f == join {
                            arrived |= f_mask;
                        } else {
                            pending.push((f, f_mask));
                        }
                        if t == join {
                            arrived |= t_mask;
                            let (b, m) = pending.pop().ok_or("both targets equal join")?;
                            stack.push(Frame { join, pending, arrived });
                            cur = b;
                            active = m;
                            continue;
                        }
                        stack.push(Frame { join, pending, arrived });
                        active = t_mask;
                        t
                    }
                }
            };

            // Check if `next` hits a pending reconvergence join.
            if let Some(top) = stack.last_mut()
                && top.join == next
            {
                top.arrived |= active;
                if let Some((b, m)) = top.pending.pop() {
                    cur = b;
                    active = m;
                    continue;
                }
                let frame = stack.pop().unwrap();
                cur = frame.join;
                active = frame.arrived;
            } else {
                cur = next;
            }
        }
        Ok(stores)
    }

    /// Inspects the outer write guard around a `v_writelane_b32` writing `written_const`.
    /// Returns `(has_outer_select, has_direct_wave_any, has_unreduced_lane_dep)`.
    pub(crate) fn writelane_guard_summary(&self, written_const: u32) -> Option<(bool, bool, bool)> {
        let want = i64::from(written_const as i32);
        let inner_id = (0..self.insts.len() as u32).find(|&id| {
            matches!(self.insts[id as usize].op, Op::Select(V::Inst(c), t, _)
                if self.int_value(t) == Some(want)
                    && matches!(self.insts[c as usize].op, Op::Cmp(pred::EQ, ..)))
        })?;
        let outer = (0..self.insts.len() as u32).find_map(|id| match self.insts[id as usize].op {
            Op::Select(cond, t, _) if t == V::Inst(inner_id) => Some(cond),
            _ => None,
        });
        let Some(cond) = outer else {
            return Some((false, false, false));
        };
        // Check if `cond` directly contains a `WAVE_ANY` (top-level or direct AND operand).
        let mut direct_wave_any = false;
        let mut and_work = vec![cond];
        while let Some(v) = and_work.pop() {
            let V::Inst(id) = v else { continue };
            if self.dx_code(id) == Some(WAVE_ANY) {
                direct_wave_any = true;
            } else if let Op::Bin(Bin::And, a, b) = self.insts[id as usize].op {
                and_work.push(a);
                and_work.push(b);
            }
        }
        // Check if `cond` depends on any lane/thread id without crossing a wave reduction or LDS load.
        let mut unreduced_lane_dep = false;
        let mut seen = HashSet::new();
        let mut work = vec![cond];
        while let Some(v) = work.pop() {
            let V::Inst(id) = v else { continue };
            if !seen.insert(id) {
                continue;
            }
            if matches!(
                self.dx_code(id),
                Some(WAVE_ANY | WAVE_ALL | WAVE_BALLOT | WAVE_ACTIVE_OP | WAVE_ACTIVE_BIT | WAVE_READ_FIRST)
            ) || matches!(self.insts[id as usize].op, Op::Load(_))
            {
                continue;
            }
            if matches!(
                self.dx_code(id),
                Some(WAVE_LANE_INDEX | FLAT_THREAD_ID | THREAD_ID_IN_GROUP | THREAD_ID)
            ) {
                unreduced_lane_dep = true;
                break;
            }
            for_each_operand(&self.insts[id as usize].op, |op| work.push(op));
        }
        Some((true, direct_wave_any, unreduced_lane_dep))
    }

    /// Returns whether the module contains a `Select` whose condition depends on a `QUAD_OP` or
    /// `QUAD_READ_AT` over a `ZExt` of an `i1` guard (pixel-shader DPP `bound_ctrl:0` EXEC check).
    pub(crate) fn has_quad_exec_select(&self) -> bool {
        let is_quad_exec_cmp = |id: u32| -> bool {
            let Op::Cmp(pred::NE, a, b) = self.insts[id as usize].op else {
                return false;
            };
            let src = if self.int_value(b) == Some(0) {
                a
            } else if self.int_value(a) == Some(0) {
                b
            } else {
                return false;
            };
            let V::Inst(q) = src else { return false };
            if !matches!(self.dx_code(q), Some(QUAD_OP | QUAD_READ_AT)) {
                return false;
            }
            let Op::Call(_, args) = &self.insts[q as usize].op else {
                return false;
            };
            matches!(
                args.get(1),
                Some(&V::Inst(z)) if matches!(self.insts[z as usize].op, Op::Cast(super::Cast::ZExt, g)
                    if self.types[self.type_of(g).0 as usize] == TypeDef::Int(1))
            )
        };
        let depends_on_quad_exec = |root: V| -> bool {
            let mut work = vec![root];
            let mut seen = HashSet::new();
            while let Some(v) = work.pop() {
                let V::Inst(id) = v else { continue };
                if !seen.insert(id) {
                    continue;
                }
                if is_quad_exec_cmp(id) {
                    return true;
                }
                if let Op::Bin(Bin::And, a, b) = self.insts[id as usize].op {
                    work.push(a);
                    work.push(b);
                }
            }
            false
        };
        self.insts.iter().any(|inst| match inst.op {
            Op::Select(cond, _, _) => depends_on_quad_exec(cond),
            _ => false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::Const;
    use super::*;
    use crate::emit::shader::Shader;
    use crate::emit::validator::Validator;

    fn validate_dxil(dxil: &[u8]) {
        let loaded = match Validator::default_path() {
            Some(path) => Validator::load(Some(&path)),
            None => Validator::load(None),
        };
        match loaded {
            Ok(mut validator) => {
                let mut container = dxil.to_vec();
                validator
                    .validate(&mut container)
                    .unwrap_or_else(|e| panic!("DXIL validation failed: {e}"));
            }
            Err(why) => {
                if std::env::var_os("CI").is_some() {
                    panic!("DXIL validation cannot be skipped in CI: dxil.dll unavailable ({why})");
                }
                eprintln!("WARNING: DXIL validation skipped (dxil.dll unavailable: {why})");
            }
        }
    }

    fn eval_u32(m: &Module, v: V, cbuf0: u32, host_lane: u32) -> Option<u32> {
        match v {
            V::Const(i) => match m.consts[i as usize] {
                (ty, Const::Int(x)) => {
                    if m.types[ty.0 as usize] == TypeDef::Int(1) {
                        Some((x as u32) & 1)
                    } else {
                        Some(x as u32)
                    }
                }
                (_, Const::Float(bits)) => Some(bits),
                _ => None,
            },
            V::Inst(id) => match &m.insts[id as usize].op {
                Op::Bin(op, a, b) => {
                    let x = eval_u32(m, *a, cbuf0, host_lane)?;
                    let y = eval_u32(m, *b, cbuf0, host_lane)?;
                    Some(match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x.wrapping_shl(y),
                        Bin::LShr => x.wrapping_shr(y),
                        _ => return None,
                    })
                }
                Op::Cmp(p, a, b) => {
                    let x = eval_u32(m, *a, cbuf0, host_lane)?;
                    let y = eval_u32(m, *b, cbuf0, host_lane)?;
                    let holds = match *p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IULT => x < y,
                        pred::IUGE => x >= y,
                        _ => return None,
                    };
                    Some(u32::from(holds))
                }
                Op::Select(c, t, f) => {
                    if eval_u32(m, *c, cbuf0, host_lane)? != 0 {
                        eval_u32(m, *t, cbuf0, host_lane)
                    } else {
                        eval_u32(m, *f, cbuf0, host_lane)
                    }
                }
                Op::Extract(V::Inst(src), 0) => {
                    if let Op::Call(f, _) = &m.insts[*src as usize].op
                        && m.funcs[*f as usize].name == "dx.op.cbufferLoadLegacy.i32"
                    {
                        Some(cbuf0)
                    } else {
                        None
                    }
                }
                Op::Call(f, args) => match m.funcs[*f as usize].name.as_str() {
                    "dx.op.waveGetLaneIndex" => Some(host_lane),
                    "dx.op.waveReadLaneAt.i32" => {
                        let target_host_lane = eval_u32(m, *args.get(2)?, cbuf0, host_lane)?;
                        assert!(
                            target_host_lane < 32,
                            "host wave32 waveReadLaneAt index out of range: {target_host_lane}"
                        );
                        eval_u32(m, *args.get(1)?, cbuf0, target_host_lane)
                    }
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }
    }

    #[test]
    fn wave_read_at_masks_lane_index_to_six_bits() {
        let mut s = Shader::new(false);
        s.threads = Some([8, 8, 1]);
        s.wave_size = Some(64);
        s.user_data = 1;
        let entry = s.entry;
        let i32t = s.t.i32;
        let void = s.t.void;

        let cbv = s.user_data_handle();
        let uav = s.root_uav_handle(0);
        let zero = s.m.i32(0);
        let row = s.op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            s.t.cbuf_ret,
            59,
            &[cbv, zero],
        );
        let lane_in = s.m.extract(entry, row, 0);
        let me = s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let k100 = s.m.i32(100);
        let val = s.m.bin(entry, Bin::Add, me, k100);

        // Uniform dynamic lane index (la == lb).
        let uniform_read = s.op(
            entry,
            "waveReadLaneAt.i32",
            Attr::NoUnwind,
            i32t,
            117,
            &[val, lane_in],
        );
        // Varying lane index (la != lb): console lane + lane_in.
        let varying_lane = s.m.bin(entry, Bin::Add, me, lane_in);
        let varying_read = s.op(
            entry,
            "waveReadLaneAt.i32",
            Attr::NoUnwind,
            i32t,
            117,
            &[val, varying_lane],
        );

        let k8 = s.m.i32(8);
        let addr = s.m.bin(entry, Bin::Mul, me, k8);
        let iu = s.m.undef(i32t);
        let mask = s.m.i8(3);
        let align = s.m.i32(4);
        s.op(
            entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[uav, addr, iu, uniform_read, varying_read, iu, iu, mask, align],
        );
        s.m.terminate(entry, Term::Ret);

        s.pair_lanes(9).expect("pair_lanes must succeed");

        let stores: Vec<(V, V)> = s
            .m
            .insts
            .iter()
            .filter_map(|inst| {
                let Op::Call(f, args) = &inst.op else {
                    return None;
                };
                if s.m.funcs[*f as usize].name == "dx.op.rawBufferStore.i32" {
                    Some((args[4], args[5]))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(stores.len(), 2, "expected paired stores for lanes A and B");

        for lane in [0u32, 5, 31, 32, 37, 63, 64, 69, 95, 96, 101, 127, 0xFFFF_FFC0, u32::MAX] {
            let expected_uniform = 100 + (lane & 63);
            for (half, &(u_val, v_val)) in stores.iter().enumerate() {
                let got_u = eval_u32(&s.m, u_val, lane, 3)
                    .expect("uniform waveReadLaneAt result must evaluate");
                assert_eq!(
                    got_u, expected_uniform,
                    "uniform waveReadLaneAt(lane={lane:#x}, half={half}) must mask to 6 bits"
                );
                let console_lane = (half as u32) * 32 + 3;
                let expected_varying = 100 + (console_lane.wrapping_add(lane) & 63);
                let got_v = eval_u32(&s.m, v_val, lane, 3)
                    .expect("varying waveReadLaneAt result must evaluate");
                assert_eq!(
                    got_v, expected_varying,
                    "varying waveReadLaneAt(lane={lane:#x}, console_lane={console_lane}) must mask to 6 bits"
                );
            }
        }

        let dxil = s.finish();
        validate_dxil(&dxil);
    }

    #[test]
    fn pair_lanes_refuses_loop_nested_inside_per_lane_region() {
        // Outer per-lane branch on `me < 16` containing a self-loop (`loop_hdr -> loop_hdr`)
        // before joining at `join`.
        let mut s = Shader::new(false);
        s.threads = Some([8, 8, 1]);
        s.wave_size = Some(64);
        let entry = s.entry;
        let loop_hdr = s.m.new_block();
        let join = s.m.new_block();
        let i32t = s.t.i32;
        let void = s.t.void;

        let uav = s.root_uav_handle(0);
        let me = s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let k4 = s.m.i32(4);
        let k16 = s.m.i32(16);
        let enter = s.m.cmp(entry, pred::IULT, me, k16);
        s.m.terminate(entry, Term::CondBr(enter, loop_hdr, join));

        let k = s.m.phi(loop_hdr, i32t);
        let k_next = s.m.bin(loop_hdr, Bin::Add, k, one);
        let again = s.m.cmp(loop_hdr, pred::IULT, k_next, k4);
        s.m.terminate(loop_hdr, Term::CondBr(again, loop_hdr, join));
        s.m.set_phi(k, vec![(zero, entry), (k_next, loop_hdr)]);

        let res = s.m.phi(join, i32t);
        s.m.set_phi(res, vec![(zero, entry), (k_next, loop_hdr)]);
        let addr = s.m.bin(join, Bin::Mul, me, k4);
        let iu = s.m.undef(i32t);
        let mask = s.m.i8(1);
        s.op(
            join,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[uav, addr, iu, res, iu, iu, iu, mask, k4],
        );
        s.m.terminate(join, Term::Ret);

        assert_eq!(
            s.pair_lanes(9),
            Err(LOOPS),
            "nested self-loop inside a per-lane region must be refused as a per-lane loop"
        );

        // Two-block nested loop inside a per-lane region: entry -> hdr -> body -> hdr, body -> join.
        let mut s2 = Shader::new(false);
        s2.threads = Some([8, 8, 1]);
        s2.wave_size = Some(64);
        let entry = s2.entry;
        let hdr = s2.m.new_block();
        let body = s2.m.new_block();
        let join = s2.m.new_block();
        let i32t = s2.t.i32;
        let void = s2.t.void;

        let uav = s2.root_uav_handle(0);
        let me = s2.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let zero = s2.m.i32(0);
        let one = s2.m.i32(1);
        let k4 = s2.m.i32(4);
        let k16 = s2.m.i32(16);
        let enter = s2.m.cmp(entry, pred::IULT, me, k16);
        s2.m.terminate(entry, Term::CondBr(enter, hdr, join));

        let k = s2.m.phi(hdr, i32t);
        s2.m.terminate(hdr, Term::Br(body));

        let k_next = s2.m.bin(body, Bin::Add, k, one);
        let again = s2.m.cmp(body, pred::IULT, k_next, k4);
        s2.m.terminate(body, Term::CondBr(again, hdr, join));
        s2.m.set_phi(k, vec![(zero, entry), (k_next, body)]);

        let res = s2.m.phi(join, i32t);
        s2.m.set_phi(res, vec![(zero, entry), (k_next, body)]);
        let addr = s2.m.bin(join, Bin::Mul, me, k4);
        let iu = s2.m.undef(i32t);
        let mask = s2.m.i8(1);
        s2.op(
            join,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[uav, addr, iu, res, iu, iu, iu, mask, k4],
        );
        s2.m.terminate(join, Term::Ret);

        assert_eq!(
            s2.pair_lanes(9),
            Err(LOOPS),
            "multi-block loop nested inside a per-lane region must be refused as a per-lane loop"
        );
    }

    #[test]
    fn pair_lanes_allows_acyclic_nested_branch_inside_per_lane_region() {
        // Acyclic diamond nested inside a per-lane region must still be accepted and validate.
        let mut s = Shader::new(false);
        s.threads = Some([8, 8, 1]);
        s.wave_size = Some(64);
        let entry = s.entry;
        let inner = s.m.new_block();
        let left = s.m.new_block();
        let right = s.m.new_block();
        let inner_join = s.m.new_block();
        let join = s.m.new_block();
        let i32t = s.t.i32;
        let void = s.t.void;

        let uav = s.root_uav_handle(0);
        let me = s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let two = s.m.i32(2);
        let k4 = s.m.i32(4);
        let k8 = s.m.i32(8);
        let k16 = s.m.i32(16);
        let enter = s.m.cmp(entry, pred::IULT, me, k16);
        s.m.terminate(entry, Term::CondBr(enter, inner, join));

        let sub = s.m.cmp(inner, pred::IULT, me, k8);
        s.m.terminate(inner, Term::CondBr(sub, left, right));
        s.m.terminate(left, Term::Br(inner_join));
        s.m.terminate(right, Term::Br(inner_join));

        let inner_val = s.m.phi(inner_join, i32t);
        s.m.set_phi(inner_val, vec![(one, left), (two, right)]);
        s.m.terminate(inner_join, Term::Br(join));

        let res = s.m.phi(join, i32t);
        s.m.set_phi(res, vec![(zero, entry), (inner_val, inner_join)]);
        let addr = s.m.bin(join, Bin::Mul, me, k4);
        let iu = s.m.undef(i32t);
        let mask = s.m.i8(1);
        s.op(
            join,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[uav, addr, iu, res, iu, iu, iu, mask, k4],
        );
        s.m.terminate(join, Term::Ret);

        s.pair_lanes(9)
            .expect("acyclic nested branch inside per-lane region must remain accepted");
        let dxil = s.finish();
        validate_dxil(&dxil);
    }

    #[test]
    fn pair_lanes_refuses_zero_thread_group_and_uses_float_sign_flag_for_prefix_op() {
        let mut zero_group = Shader::new(false);
        zero_group.threads = Some([0, 1, 1]);
        zero_group.wave_size = Some(64);
        zero_group.m.terminate(zero_group.entry, Term::Ret);
        assert!(
            zero_group.pair_lanes(9).is_err(),
            "zero-thread compute group must be refused by pair_lanes"
        );

        let mut s = Shader::new(false);
        s.threads = Some([8, 8, 1]);
        s.wave_size = Some(64);
        let entry = s.entry;
        let i32t = s.t.i32;
        let f32t = s.t.f32;
        let void = s.t.void;
        let uav = s.root_uav_handle(0);
        let me = s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let mf = s.m.cast(entry, super::super::Cast::Bitcast, me, f32t);
        let (k0, k1) = (s.m.i8(0), s.m.i8(1));
        // `lower.rs` emits wavePrefixOp.f32 with sign=1 (`k1`), and waveActiveOp.f32 with sign=0 (`u8::from(!float)`).
        let pref = s.op(
            entry,
            "wavePrefixOp.f32",
            Attr::NoUnwind,
            f32t,
            121,
            &[mf, k0, k1],
        );
        let pref_i = s.m.cast(entry, super::super::Cast::Bitcast, pref, i32t);
        let k4 = s.m.i32(4);
        let addr = s.m.bin(entry, Bin::Mul, me, k4);
        let iu = s.m.undef(i32t);
        let mask = s.m.i8(1);
        s.op(
            entry,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[uav, addr, iu, pref_i, iu, iu, iu, mask, k4],
        );
        s.m.terminate(entry, Term::Ret);

        s.pair_lanes(9).expect("pair_lanes must accept float prefix sum");
        let active_signs: Vec<Option<i64>> = s
            .m
            .insts
            .iter()
            .filter_map(|inst| {
                let Op::Call(f, args) = &inst.op else {
                    return None;
                };
                if s.m.funcs[*f as usize].name == "dx.op.waveActiveOp.f32" {
                    Some(args.get(3).and_then(|&a| s.m.int_value(a)))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            active_signs,
            vec![Some(0)],
            "waveActiveOp.f32 must pass unsigned=0 to match lower.rs"
        );
        let dxil = s.finish();
        validate_dxil(&dxil);
    }
}
