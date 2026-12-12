//! Shared 3-level uniformity and convergence analysis for `larp-shader`.
//!
//! Computes, per SSA [`Value`], a sound element of the 3-element chain
//! `GroupUniform < WaveUniform < PerLane` (unknown = `PerLane`), together with
//! per-block convergence (`once_wave`, `once_group`, `once_barrier`), loop
//! trip-count uniformity (`Stay`), temporal loop-exit divergence, and
//! hash-consed value numbering (`VnTable`).

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use super::own_bits::OwnBits;
use super::sites::Synthetic;
use super::wave::{self, Shape};
use crate::gfx10::{Fields, NULL, Operand, Valu};
use crate::io::{Input, Io};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, VCC, Value};
use crate::native::{NativeProgram, ResourceType, RootType, StageIo, UsedResource};
use crate::resource::{Address, CODE, MEMORY, Resources, Role, Site, Source};
use crate::structure::{Atom, Bool, LaneExit, Structured};

/// Three-level uniformity lattice ordered by increasing divergence.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Class {
    /// Every lane of every console wave in the thread group holds the exact same bits.
    GroupUniform = 0,
    /// Every lane (all 64 lanes across both 32-lane host halves) of a console wave
    /// holds the exact same bits; different waves in a multi-wave group may differ.
    WaveUniform = 1,
    /// Lanes within the same console wave may hold different bits (also default/unknown).
    PerLane = 2,
}

/// Reason an [`ExchangePlan`] failed consistency verification.
pub(super) type Why = &'static str;

/// Optional contextual inputs for [`Uniformity::analyze`].
#[derive(Default, Clone, Copy)]
pub(super) struct Context<'a> {
    pub io: Option<&'a Io>,
    pub threads: Option<[u32; 3]>,
    pub native: Option<&'a NativeProgram>,
    pub res: Option<&'a Resources>,
    pub own_bits: Option<&'a OwnBits>,
    pub local: bool,
}

/// Site key in an [`ExchangePlan`] identifying one wave-wide operation or block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SiteKey {
    /// `v_readfirstlane_b32` at `(block, inst)`.
    ReadFirstLane(usize, usize),
    /// `v_readlane_b32` at `(block, inst)`.
    ReadLane(usize, usize),
    /// Low dword `lo` of a tracked lane mask read as data (`mask_dword`).
    Ballot(Value),
    /// Mask-SOP `scc` output in `st.scc_some`.
    SccWaveTest(Value),
    /// Whole-wave section output (`Shape::Active` with `op != Op::AddH`, `Shape::ActiveF64`).
    WaveReduction(Value),
    /// Whole-wave 16-bit float sum output (`Shape::Active(Op::AddH)`).
    HalfSum(Value),
    /// `st.wide` branch block with `st.wave_any[b].is_some()`.
    WideBranch(usize),
    /// Block where `ds_read*` sees barrier-synchronised LDS across the console wave.
    DsReadBlock(usize),
}

/// How lowering achieves wave-wide agreement for a [`SiteKey`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SiteMode {
    /// Absent / no wave-wide guarantee.
    None,
    /// One host wave holds the console wave (no LDS halves exchange).
    OneHostWave,
    /// Two host halves exchange and synchronise through LDS plus a group barrier.
    HalvesExchange,
}

/// Explicit lowering plan driving [`Uniformity::analyze`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ExchangePlan {
    pub console_wave: u32,
    pub host_wave: u32,
    pub group: u32,
    pub local: bool,
    pub wave_size: Option<u32>,
    pub console_lanes: bool,
    pub split_lds: bool,
    pub exchange_slot: Option<u32>,
    pub halves_slot: Option<u32>,
    pub batch_slots: Option<(u32, u32)>,
    pub gone_slot: Option<u32>,
    pub lds_dwords: u32,
    pub sites: HashMap<SiteKey, SiteMode>,
}

impl ExchangePlan {
    /// Empty plan: no wave-wide sites, `split_lds = false`, no reserved slots.
    pub(super) fn empty(console_wave: u32, host_wave: u32, group: u32, local: bool) -> Self {
        Self {
            console_wave,
            host_wave,
            group,
            local,
            wave_size: None,
            console_lanes: false,
            split_lds: false,
            exchange_slot: None,
            halves_slot: None,
            batch_slots: None,
            gone_slot: None,
            lds_dwords: 0,
            sites: HashMap::new(),
        }
    }

    /// Mode for `key` (`SiteMode::None` when absent).
    pub(super) fn mode(&self, key: SiteKey) -> SiteMode {
        self.sites.get(&key).copied().unwrap_or(SiteMode::None)
    }

    /// Whether `key` has a wave-wide guarantee (`OneHostWave` or `HalvesExchange`).
    pub(super) fn is_wave_wide(&self, key: SiteKey) -> bool {
        self.mode(key) != SiteMode::None
    }

    /// Whether `key` performs a two-half LDS + group-barrier exchange.
    pub(super) fn is_halves_exchange(&self, key: SiteKey) -> bool {
        self.mode(key) == SiteMode::HalvesExchange
    }

    /// Whether the thread group fits in one console wave (`group > 0 && group <= console_wave`).
    pub(super) fn single_console_wave(&self) -> bool {
        self.group > 0 && self.group <= self.console_wave
    }

    /// Whether the thread group fits in one host wave (`group > 0 && group <= host_wave`).
    pub(super) fn one_host_wave(&self) -> bool {
        self.group > 0 && self.group <= self.host_wave
    }

    /// Whether each console wave is split across two host waves
    /// (`console_wave > host_wave && !one_host_wave()`).
    pub(super) fn split_wave(&self) -> bool {
        self.console_wave > self.host_wave && !self.one_host_wave()
    }

    /// Verifies that every active site in `self` is consistent with the converged
    /// [`Uniformity`] analysis `u`.
    pub(super) fn verify_against(&self, u: &Uniformity) -> Result<(), Why> {
        if self.console_wave != u.console_wave {
            return Err("exchange plan console_wave disagrees with analysis");
        }
        if self.group != u.group {
            return Err("exchange plan group size disagrees with analysis");
        }
        if self.local != u.local {
            return Err("exchange plan local mode disagrees with analysis");
        }
        for (&key, &mode) in &self.sites {
            if mode == SiteMode::None {
                continue;
            }
            if self.local {
                return Err("exchange plan has a wave-wide site in local mode");
            }
            if mode == SiteMode::OneHostWave && self.split_wave() {
                return Err("exchange plan uses OneHostWave under split_wave");
            }
            if mode == SiteMode::HalvesExchange && (!self.split_wave() || self.group == 0) {
                return Err("exchange plan uses HalvesExchange without a split console wave");
            }
            match key {
                SiteKey::ReadFirstLane(b, i) => {
                    if !u.readfirstlane_sites.contains(&(b, i)) {
                        return Err("ReadFirstLane site is not a reachable v_readfirstlane_b32");
                    }
                    if mode == SiteMode::HalvesExchange && !u.once_barrier(b) {
                        return Err("ReadFirstLane halves exchange site is not once_barrier");
                    }
                }
                SiteKey::ReadLane(b, i) => {
                    let Some(&c_lane) = u.readlane_lane_class.get(&(b, i)) else {
                        return Err("ReadLane site is not a reachable v_readlane_b32");
                    };
                    if c_lane > Class::WaveUniform {
                        return Err("ReadLane site has a per-lane lane index");
                    }
                    if mode == SiteMode::HalvesExchange && !u.once_barrier(b) {
                        return Err("ReadLane halves exchange site is not once_barrier");
                    }
                }
                SiteKey::Ballot(lo) => {
                    if !u.ballot_masks.contains(&lo) {
                        return Err("Ballot site is not a tracked mask low dword");
                    }
                    let def_b = u
                        .def_block
                        .get(lo.0 as usize)
                        .copied()
                        .flatten()
                        .unwrap_or(0);
                    if mode == SiteMode::HalvesExchange && !u.once_barrier(def_b) {
                        return Err("Ballot halves exchange site is not once_barrier");
                    }
                    if mode == SiteMode::OneHostWave
                        && !u.active_ballot_masks.contains(&lo)
                        && !u.once_wave(def_b)
                    {
                        return Err("Ballot site outside active lanes is not once_wave");
                    }
                }
                SiteKey::SccWaveTest(w) => {
                    if !u.scc_some_vals.contains(&w) {
                        return Err("SccWaveTest site is not in st.scc_some");
                    }
                    let Some(def_b) = u.def_block.get(w.0 as usize).copied().flatten() else {
                        return Err("SccWaveTest value has no defining block");
                    };
                    if mode == SiteMode::HalvesExchange && !u.once_barrier(def_b) {
                        return Err("SccWaveTest halves exchange site is not once_barrier");
                    }
                }
                SiteKey::WaveReduction(w) => {
                    if !u.wave_reduction_vals.contains(&w) {
                        return Err("WaveReduction site is not a whole-wave reduction output");
                    }
                    let Some(def_b) = u.def_block.get(w.0 as usize).copied().flatten() else {
                        return Err("WaveReduction value has no defining block");
                    };
                    if mode == SiteMode::HalvesExchange && !u.once_barrier(def_b) {
                        return Err("WaveReduction halves exchange site is not once_barrier");
                    }
                }
                SiteKey::HalfSum(w) => {
                    if self.console_wave != 64
                        || self.group == 0
                        || !self.group.is_multiple_of(64)
                    {
                        return Err("HalfSum site requires wave64 and a group multiple of 64");
                    }
                    if !u.half_sum_vals.contains(&w) {
                        return Err("HalfSum site is not a Shape::Active(Op::AddH) output");
                    }
                    let Some(def_b) = u.def_block.get(w.0 as usize).copied().flatten() else {
                        return Err("HalfSum value has no defining block");
                    };
                    if mode == SiteMode::HalvesExchange && !u.once_barrier(def_b) {
                        return Err("HalfSum halves exchange site is not once_barrier");
                    }
                    if mode == SiteMode::OneHostWave && !u.once_wave(def_b) {
                        return Err("HalfSum site is not once_wave");
                    }
                }
                SiteKey::WideBranch(b) => {
                    if self.console_wave > self.host_wave && self.one_host_wave() {
                        return Err("WideBranch site is not valid on a split host with one host wave");
                    }
                    if !u.valid_wide_branches.contains(&b) {
                        return Err("WideBranch site is not a st.wide branch with wave_any");
                    }
                    if mode == SiteMode::HalvesExchange && !u.once_barrier(b) {
                        return Err("WideBranch halves exchange site is not once_barrier");
                    }
                }
                SiteKey::DsReadBlock(b) => {
                    if b >= u.once_wave.len() {
                        return Err("DsReadBlock index is out of range");
                    }
                    if mode == SiteMode::HalvesExchange && !self.split_lds {
                        return Err("DsReadBlock halves exchange site requires split_lds");
                    }
                    if !u.once_barrier(b) {
                        return Err("DsReadBlock site is not once_barrier");
                    }
                }
            }
        }
        Ok(())
    }
}

/// Canonical value number assigned by [`VnTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Vn(pub u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum VnKey {
    Leaf(Value),
    /// Exact 32-bit constant materialized in a register (`s_mov_b32`, `s_movk_i32`,
    /// `s_mov_b64` halves, modifier-free unguarded `v_mov_b32`).
    Const(u32),
    /// Direct `Operand::Const(c)` passed to an op, kept distinct from `Literal` and register
    /// `Const` because 64-bit integer, f16, and f64 ops decode inline constants differently.
    InlineConst(u8),
    /// Direct `Operand::Literal(x)` passed to an op.
    Literal(u32),
    /// Direct `Operand::Scalar { code: NULL, dwords }` passed to an op.
    Null(u8),
    Op {
        name: &'static str,
        out_idx: u8,
        imm: Option<u16>,
        mods: u32,
        fp_epoch: u32,
        args: Vec<Vn>,
    },
}

/// Hash-consed value numbering table for pure deterministic expressions.
#[derive(Debug, Default)]
pub(super) struct VnTable {
    intern: HashMap<VnKey, Vn>,
    val_vn: Vec<Option<Vn>>,
    pure_cmp: Vec<bool>,
}

impl VnTable {
    fn new(max_val: usize) -> Self {
        Self {
            intern: HashMap::new(),
            val_vn: vec![None; max_val],
            pure_cmp: vec![false; max_val],
        }
    }

    fn intern(&mut self, key: VnKey) -> Vn {
        if let Some(&vn) = self.intern.get(&key) {
            return vn;
        }
        let vn = Vn(self.intern.len() as u32);
        self.intern.insert(key, vn);
        vn
    }

    fn set(&mut self, v: Value, vn: Vn) {
        if let Some(slot) = self.val_vn.get_mut(v.0 as usize) {
            *slot = Some(vn);
        }
    }

    fn set_leaf(&mut self, v: Value) -> Vn {
        let vn = self.intern(VnKey::Leaf(v));
        self.set(v, vn);
        vn
    }

    pub(super) fn of(&self, v: Value) -> Option<Vn> {
        self.val_vn.get(v.0 as usize).copied().flatten()
    }

    fn is_pure_cmp(&self, v: Value) -> bool {
        self.pure_cmp.get(v.0 as usize).copied().unwrap_or(false)
    }
}

#[derive(Debug)]
struct NaturalLoop {
    header: usize,
    blocks: Vec<bool>,
    /// Blocks in the loop sorted in RPO order.
    block_list: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stay {
    Unset,
    Always,
    Never,
    When(Vn, bool),
    UniformOnly,
    Mixed,
}

impl Stay {
    fn rank(self) -> u8 {
        match self {
            Stay::Unset => 0,
            Stay::Always | Stay::Never => 1,
            Stay::When(_, _) => 2,
            Stay::UniformOnly => 3,
            Stay::Mixed => 4,
        }
    }
}

/// Result of [`Uniformity::analyze`].
#[derive(Debug)]
pub(super) struct Uniformity {
    console_wave: u32,
    group: u32,
    local: bool,
    val_class: Vec<Class>,
    def_block: Vec<Option<usize>>,
    loops: Vec<NaturalLoop>,
    loops_of: Vec<Vec<usize>>,
    loop_uniform_wave: Vec<bool>,
    loop_uniform_group: Vec<bool>,
    loop_div_causes_wave: Vec<Vec<usize>>,
    loop_exit_div: Vec<Class>,
    branch_div: Vec<Class>,
    regions: Vec<Option<Vec<bool>>>,
    once_wave: Vec<bool>,
    once_group: Vec<bool>,
    bool_support: HashMap<Bool, Vec<Atom>>,
    vn: VnTable,
    readfirstlane_sites: HashSet<(usize, usize)>,
    readlane_lane_class: HashMap<(usize, usize), Class>,
    ballot_masks: HashSet<Value>,
    active_ballot_masks: HashSet<Value>,
    scc_some_vals: HashSet<Value>,
    wave_reduction_vals: HashSet<Value>,
    half_sum_vals: HashSet<Value>,
    valid_wide_branches: HashSet<usize>,
}

impl Uniformity {
    /// Analyzes `p` as structured by `st` for a thread group of `group` threads under
    /// the explicit lowering [`ExchangePlan`] `plan`.
    /// Returns `None` if any block has an indirect exit (`Exit::Indirect` / `LaneExit::Indirect`)
    /// or if the CFG is irreducible.
    pub(super) fn analyze(
        p: &Program,
        st: &Structured,
        group: u32,
        ctx: &Context<'_>,
        plan: &ExchangePlan,
    ) -> Option<Self> {
        let console_wave = if p.wave64 { 64 } else { 32 };
        assert_eq!(
            console_wave, plan.console_wave,
            "ExchangePlan::console_wave ({}) must match p.wave64 ({console_wave})",
            plan.console_wave
        );

        let n = p.blocks.len();
        if st.exits.len() != n {
            return None;
        }
        if st.exits.iter().any(|e| matches!(e, LaneExit::Indirect))
            || p.blocks.iter().any(|b| matches!(b.exit, Exit::Indirect))
        {
            return None;
        }

        // ---- 1. Value indexing and definition blocks ----
        let max_val = max_value_id(p);
        let mut def_block = vec![None; max_val];
        let mut high_of = vec![None; max_val];
        for (&hi, &lo) in &st.highs {
            if let Some(slot) = high_of.get_mut(lo.0 as usize) {
                *slot = Some(hi);
            }
        }
        for (b, block) in p.blocks.iter().enumerate() {
            for phi in &block.phis {
                if let Some(slot) = def_block.get_mut(phi.value.0 as usize) {
                    *slot = Some(b);
                }
            }
            for inst in &block.insts {
                for &(_, w) in &inst.writes {
                    if let Some(slot) = def_block.get_mut(w.0 as usize) {
                        *slot = Some(b);
                    }
                }
            }
        }

        // ---- 2. RPO, dominators, post-dominators with virtual EXIT, regions ----
        let order = crate::ir::reverse_postorder(&p.blocks);
        let mut rpo_index = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            rpo_index[b] = k;
        }
        if crate::ir::irreducible_edge(&p.blocks, &order, &rpo_index).is_some() {
            return None;
        }
        let reached = |b: usize| b < n && rpo_index[b] != usize::MAX;
        let idom = crate::ir::idoms(&p.blocks, &order, &rpo_index);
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

        let exit_node = n;
        let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        let mut rpreds: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for (b, e) in st.exits.iter().enumerate() {
            match *e {
                LaneExit::Jump(t) => {
                    succ[b].push(t);
                    rpreds[t].push(b);
                }
                LaneExit::Branch { taken, not_taken, .. } => {
                    succ[b].push(taken);
                    rpreds[taken].push(b);
                    if not_taken != taken {
                        succ[b].push(not_taken);
                        rpreds[not_taken].push(b);
                    }
                }
                LaneExit::End => {
                    succ[b].push(exit_node);
                    rpreds[exit_node].push(b);
                }
                LaneExit::Indirect => return None,
            }
        }

        // Reverse reachability from virtual EXIT so infinite loops never create false post-doms.
        let mut can_reach_exit = vec![false; n + 1];
        let mut work = vec![exit_node];
        can_reach_exit[exit_node] = true;
        while let Some(x) = work.pop() {
            for &q in &rpreds[x] {
                if !can_reach_exit[q] {
                    can_reach_exit[q] = true;
                    work.push(q);
                }
            }
        }

        let words = (n + 1).div_ceil(64);
        let mut full = vec![u64::MAX; words];
        let rem = (n + 1) % 64;
        if rem != 0 {
            full[words - 1] = (1u64 << rem) - 1;
        }
        let singleton = |b: usize| {
            let mut v = vec![0u64; words];
            v[b / 64] |= 1u64 << (b % 64);
            v
        };
        let mut pdom: Vec<Vec<u64>> = (0..=n)
            .map(|b| {
                if b == exit_node || !can_reach_exit[b] {
                    singleton(b)
                } else {
                    full.clone()
                }
            })
            .collect();
        let mut pdom_changed = true;
        while pdom_changed {
            pdom_changed = false;
            for b in (0..n).rev() {
                if !can_reach_exit[b] {
                    continue;
                }
                let mut v = full.clone();
                for &t in &succ[b] {
                    for w in 0..words {
                        v[w] &= pdom[t][w];
                    }
                }
                v[b / 64] |= 1u64 << (b % 64);
                if v != pdom[b] {
                    pdom[b] = v;
                    pdom_changed = true;
                }
            }
        }
        let pdom_has = |d: usize, x: usize| (pdom[d][x / 64] >> (x % 64)) & 1 != 0;

        // Precompute branch region R(d) once per reachable branch block d.
        let mut regions: Vec<Option<Vec<bool>>> = vec![None; n];
        for &d in &order {
            if !matches!(st.exits[d], LaneExit::Branch { .. }) {
                continue;
            }
            let mut seen = vec![false; n];
            let mut stack = Vec::new();
            for &t in &succ[d] {
                if t < n && t != d && !pdom_has(d, t) {
                    stack.push(t);
                }
            }
            while let Some(b) = stack.pop() {
                if seen[b] {
                    continue;
                }
                seen[b] = true;
                for &t in &succ[b] {
                    if t < n && t != d && !pdom_has(d, t) {
                        stack.push(t);
                    }
                }
            }
            regions[d] = Some(seen);
        }

        // ---- 3. Natural loops ----
        let mut loops: Vec<NaturalLoop> = Vec::new();
        let mut header_loop = vec![None; n];
        for &h in &order {
            let mut lwork: Vec<usize> = p.blocks[h]
                .preds
                .iter()
                .copied()
                .filter(|&q| reached(q) && dominates(h, q))
                .collect();
            if lwork.is_empty() {
                continue;
            }
            let mut blocks = vec![false; n];
            blocks[h] = true;
            while let Some(b) = lwork.pop() {
                if !blocks[b] {
                    blocks[b] = true;
                    lwork.extend(p.blocks[b].preds.iter().copied().filter(|&q| reached(q)));
                }
            }
            let block_list: Vec<usize> = order.iter().copied().filter(|&b| blocks[b]).collect();
            let l_idx = loops.len();
            header_loop[h] = Some(l_idx);
            loops.push(NaturalLoop {
                header: h,
                blocks,
                block_list,
            });
        }
        let loops_of: Vec<Vec<usize>> = (0..n)
            .map(|b| (0..loops.len()).filter(|&l| loops[l].blocks[b]).collect())
            .collect();

        // ---- 4. Controlling branches for phis (phi_ctrl) ----
        // A phi at `b` is controlled by branch `d` iff distinct predecessors of `b` in
        // `cand_idxs` are reachable from different successors of `d` along edges in
        // `allowed ∪ {d}` without passing through `b` (do NOT skip when `b ∈ R(d)`, because
        // a side exit such as `s_endpgm` prevents `b` from post-dominating `d`).
        let controlled_preds = |d: usize,
                                b: usize,
                                preds: &[usize],
                                cand_idxs: &[usize],
                                allowed: &[bool]|
         -> Option<Vec<usize>> {
            let LaneExit::Branch {
                taken, not_taken, ..
            } = st.exits[d]
            else {
                return None;
            };
            if taken == not_taken {
                return None;
            }
            let arm_preds = |start: usize| -> Vec<usize> {
                if start == b {
                    return cand_idxs
                        .iter()
                        .copied()
                        .filter(|&k| preds[k] == d)
                        .collect();
                }
                if start >= n || start == d || !allowed[start] {
                    return Vec::new();
                }
                let mut vis = vec![false; n];
                let mut stack = vec![start];
                while let Some(x) = stack.pop() {
                    if vis[x] {
                        continue;
                    }
                    vis[x] = true;
                    for &t in &succ[x] {
                        if t < n && t != b && t != d && allowed[t] && !vis[t] {
                            stack.push(t);
                        }
                    }
                }
                cand_idxs
                    .iter()
                    .copied()
                    .filter(|&k| vis[preds[k]])
                    .collect()
            };
            let r_t = arm_preds(taken);
            if r_t.is_empty() {
                return None;
            }
            let r_f = arm_preds(not_taken);
            if r_f.is_empty() {
                return None;
            }
            let idxs: Vec<usize> = cand_idxs
                .iter()
                .copied()
                .filter(|k| r_t.contains(k) || r_f.contains(k))
                .collect();
            (idxs.len() > 1).then_some(idxs)
        };

        let mut phi_ctrl: Vec<Vec<(usize, Vec<usize>)>> = vec![Vec::new(); n];
        for &b in &order {
            if p.blocks[b].phis.is_empty() {
                continue;
            }
            let preds = &p.blocks[b].preds;
            if let Some(l_idx) = header_loop[b] {
                let lo = &loops[l_idx];
                let entry_idxs: Vec<usize> = (0..preds.len())
                    .filter(|&k| reached(preds[k]) && !dominates(b, preds[k]))
                    .collect();
                let latch_idxs: Vec<usize> = (0..preds.len())
                    .filter(|&k| reached(preds[k]) && dominates(b, preds[k]))
                    .collect();
                if entry_idxs.len() > 1 {
                    for &d in &order {
                        if lo.blocks[d] {
                            continue;
                        }
                        let Some(reg) = regions[d].as_ref() else { continue };
                        if let Some(idxs) = controlled_preds(d, b, preds, &entry_idxs, reg) {
                            phi_ctrl[b].push((d, idxs));
                        }
                    }
                }
                if latch_idxs.len() > 1 {
                    for &d in &lo.block_list {
                        if let Some(idxs) = controlled_preds(d, b, preds, &latch_idxs, &lo.blocks) {
                            phi_ctrl[b].push((d, idxs));
                        }
                    }
                }
            } else {
                let reach_idxs: Vec<usize> = (0..preds.len()).filter(|&k| reached(preds[k])).collect();
                if reach_idxs.len() > 1 {
                    for &d in &order {
                        let Some(reg) = regions[d].as_ref() else { continue };
                        if let Some(idxs) = controlled_preds(d, b, preds, &reach_idxs, reg) {
                            phi_ctrl[b].push((d, idxs));
                        }
                    }
                }
            }
        }

        // ---- 5. Whole-wave sections, Bool support cache, resource helpers ----
        let sections: Vec<HashMap<usize, wave::Section>> =
            (0..n).map(|b| wave::sections(p, b)).collect();
        let mut bool_support: HashMap<Bool, Vec<Atom>> = HashMap::new();
        let mut cache_bool = |b: Bool| {
            bool_support.entry(b).or_insert_with(|| st.bools.support(b));
        };
        for e in &st.exits {
            if let LaneExit::Branch { when, .. } = *e {
                cache_bool(when);
            }
        }
        for guards_b in &st.guards {
            for &g in guards_b {
                if let Some(gb) = g {
                    cache_bool(gb);
                }
            }
        }
        for &m in st.masks.values() {
            cache_bool(m);
        }
        for incoming in st.phi_masks.values() {
            for &m in incoming {
                cache_bool(m);
            }
        }
        for &m in st.scc_some.values() {
            cache_bool(m);
        }

        let desc_map: HashMap<Site, &Source> = ctx
            .res
            .map(|r| {
                r.descriptors
                    .iter()
                    .filter(|d| d.role == Role::Resource)
                    .map(|d| (d.site, &d.source))
                    .collect()
            })
            .unwrap_or_default();
        let scalar_addr: HashMap<Site, Address> = ctx
            .res
            .map(|r| r.scalar.iter().copied().collect())
            .unwrap_or_default();
        let own_reads: HashSet<Value> = ctx
            .res
            .map(|r| r.waterfall.reads.iter().copied().collect())
            .unwrap_or_default();
        let own_totals: HashSet<Value> = ctx
            .own_bits
            .map(|o| o.totals.clone())
            .unwrap_or_default();
        let own_alike: HashSet<Value> = ctx
            .own_bits
            .map(|o| o.alike.clone())
            .unwrap_or_default();

        // ---- 6. Single-pass RPO hash-consed GVN (VnTable) + cond_vn ----
        let vn = build_vn_table(p, st, &order, &rpo_index, &loops, &header_loop, &sections, max_val);
        let cond_vn: Vec<Option<(Vn, bool)>> = (0..n)
            .map(|b| {
                // A widened branch (`st.wide`) evaluates waveAnyTrue/waveAllTrue over the
                // active lanes reaching `b`, which differs across divergent arms even when
                // the per-lane predicate has the same VN.
                if st.wide.contains(&b) {
                    return None;
                }
                match st.exits[b] {
                    LaneExit::Branch { when, .. } => match st.bools.node(when) {
                        Some((Atom::Uniform(v), Bool::FALSE, Bool::TRUE)) => {
                            vn.of(v).map(|id| (id, false))
                        }
                        Some((Atom::Uniform(v), Bool::TRUE, Bool::FALSE)) => {
                            vn.of(v).map(|id| (id, true))
                        }
                        Some((Atom::Lane(v), Bool::FALSE, Bool::TRUE)) if vn.is_pure_cmp(v) => {
                            vn.of(v).map(|id| (id, false))
                        }
                        Some((Atom::Lane(v), Bool::TRUE, Bool::FALSE)) if vn.is_pure_cmp(v) => {
                            vn.of(v).map(|id| (id, true))
                        }
                        _ => None,
                    },
                    _ => None,
                }
            })
            .collect();

        // ---- 7. Initialize lattice state ----
        let mut val_class = vec![Class::PerLane; max_val];
        for &b in &order {
            for phi in &p.blocks[b].phis {
                val_class[phi.value.0 as usize] = Class::GroupUniform;
            }
            for inst in &p.blocks[b].insts {
                for &(_, w) in &inst.writes {
                    val_class[w.0 as usize] = Class::GroupUniform;
                }
            }
        }
        seed_entry_inputs(p, ctx, &mut val_class);

        let mut u = Uniformity {
            console_wave,
            group,
            local: ctx.local,
            val_class,
            def_block,
            loops,
            loops_of,
            loop_uniform_wave: Vec::new(),
            loop_uniform_group: Vec::new(),
            loop_div_causes_wave: Vec::new(),
            loop_exit_div: Vec::new(),
            branch_div: vec![Class::GroupUniform; n],
            regions,
            once_wave: (0..n).map(&reached).collect(),
            once_group: (0..n).map(&reached).collect(),
            bool_support,
            vn,
            readfirstlane_sites: HashSet::new(),
            readlane_lane_class: HashMap::new(),
            ballot_masks: HashSet::new(),
            active_ballot_masks: HashSet::new(),
            scc_some_vals: HashSet::new(),
            wave_reduction_vals: HashSet::new(),
            half_sum_vals: HashSet::new(),
            valid_wide_branches: HashSet::new(),
        };
        let n_loops = u.loops.len();
        u.loop_uniform_wave = vec![true; n_loops];
        u.loop_uniform_group = vec![true; n_loops];
        u.loop_div_causes_wave = vec![Vec::new(); n_loops];
        u.loop_exit_div = vec![Class::GroupUniform; n_loops];

        // ---- 8. Monotone fixed-point iteration ----
        let mut first_round = true;
        loop {
            let mut branch_changed = false;
            for &d in &order {
                let new_div = match st.exits[d] {
                    LaneExit::Branch {
                        when,
                        taken,
                        not_taken,
                    } => {
                        if taken == not_taken {
                            Class::GroupUniform
                        } else if plan.is_wave_wide(SiteKey::WideBranch(d)) {
                            u.bool_class_cached(when, d).min(Class::WaveUniform)
                        } else {
                            u.bool_class_cached(when, d)
                        }
                    }
                    _ => Class::GroupUniform,
                };
                if new_div > u.branch_div[d] {
                    u.branch_div[d] = new_div;
                    branch_changed = true;
                }
            }

            if first_round || branch_changed {
                first_round = false;
                for l_idx in 0..u.loops.len() {
                    let (uw, causes_w) = compute_loop_uniform(
                        &u.loops[l_idx],
                        st,
                        &succ,
                        &u.branch_div,
                        &cond_vn,
                        Class::WaveUniform,
                    );
                    let (ug, _) = compute_loop_uniform(
                        &u.loops[l_idx],
                        st,
                        &succ,
                        &u.branch_div,
                        &cond_vn,
                        Class::GroupUniform,
                    );
                    u.loop_uniform_wave[l_idx] &= uw;
                    u.loop_uniform_group[l_idx] &= ug;
                    if !u.loop_uniform_wave[l_idx] {
                        for c in causes_w {
                            if !u.loop_div_causes_wave[l_idx].contains(&c) {
                                u.loop_div_causes_wave[l_idx].push(c);
                            }
                        }
                    }
                    let exit_div = if !u.loop_uniform_wave[l_idx] {
                        Class::PerLane
                    } else if !u.loop_uniform_group[l_idx] {
                        Class::WaveUniform
                    } else {
                        Class::GroupUniform
                    };
                    if exit_div > u.loop_exit_div[l_idx] {
                        u.loop_exit_div[l_idx] = exit_div;
                    }
                }
                for b in 0..n {
                    if !reached(b) {
                        u.once_wave[b] = false;
                        u.once_group[b] = false;
                        continue;
                    }
                    let mut ow = u.loops_of[b].iter().all(|&l| u.loop_uniform_wave[l]);
                    let mut og = u.loops_of[b].iter().all(|&l| u.loop_uniform_group[l]);
                    for &d in &order {
                        if let Some(reg) = u.regions[d].as_ref()
                            && reg[b]
                        {
                            if u.branch_div[d] > Class::WaveUniform {
                                ow = false;
                            }
                            if u.branch_div[d] > Class::GroupUniform {
                                og = false;
                            }
                        }
                    }
                    u.once_wave[b] &= ow;
                    u.once_group[b] &= og;
                }
            }

            let mut changed = branch_changed;

            // Helper to raise val_class[w] and mirror paired high dword if tracked.
            let raise = |val_class: &mut [Class], w: Value, new_c: Class, changed: &mut bool| {
                let idx = w.0 as usize;
                if let Some(slot) = val_class.get_mut(idx)
                    && new_c > *slot
                {
                    *slot = new_c;
                    *changed = true;
                }
                if let Some(Some(hi)) = high_of.get(idx)
                    && let Some(slot) = val_class.get_mut(hi.0 as usize)
                    && new_c > *slot
                {
                    *slot = new_c;
                    *changed = true;
                }
            };

            for &b in &order {
                let block = &p.blocks[b];
                // ---- Phis ----
                for phi in &block.phis {
                    if u.val_class[phi.value.0 as usize] == Class::PerLane {
                        continue;
                    }
                    let new_c = eval_phi(&u, plan, st, block, b, phi, &phi_ctrl[b], &reached);
                    raise(&mut u.val_class, phi.value, new_c, &mut changed);
                }

                // ---- Instructions ----
                for (i, inst) in block.insts.iter().enumerate() {
                    if inst.writes.is_empty()
                        || inst
                            .writes
                            .iter()
                            .all(|&(_, w)| u.val_class[w.0 as usize] == Class::PerLane)
                    {
                        continue;
                    }

                    // Whole-wave section body (start < i < sec.end)
                    if let Some((_, sec)) =
                        sections[b].iter().find(|&(&s, sec)| i > s && i < sec.end)
                    {
                        for &(_, w) in &inst.writes {
                            let new_c = match sec.shapes.get(&w) {
                                Some(&Shape::K(_)) => Class::GroupUniform,
                                Some(&Shape::Value(v)) => u.use_class(v, b),
                                Some(&Shape::Active(op, ..)) => {
                                    let key = if op == wave::Op::AddH {
                                        SiteKey::HalfSum(w)
                                    } else {
                                        SiteKey::WaveReduction(w)
                                    };
                                    if (own_totals.contains(&w) && !u.once_barrier(b))
                                        || !plan.is_wave_wide(key)
                                    {
                                        Class::PerLane
                                    } else {
                                        Class::WaveUniform
                                    }
                                }
                                Some(&Shape::ActiveF64(..)) => {
                                    if (own_totals.contains(&w) && !u.once_barrier(b))
                                        || !plan.is_wave_wide(SiteKey::WaveReduction(w))
                                    {
                                        Class::PerLane
                                    } else {
                                        Class::WaveUniform
                                    }
                                }
                                _ => Class::PerLane,
                            };
                            raise(&mut u.val_class, w, new_c, &mut changed);
                        }
                        continue;
                    }

                    let env = TransferEnv {
                        p,
                        st,
                        ctx,
                        plan,
                        desc_map: &desc_map,
                        scalar_addr: &scalar_addr,
                        own_reads: &own_reads,
                        own_alike: &own_alike,
                    };
                    let updates = eval_inst(&u, &env, b, i, inst);
                    for (w, new_c) in updates {
                        raise(&mut u.val_class, w, new_c, &mut changed);
                    }
                }
            }

            if !changed {
                break;
            }
        }

        // ---- 9. Record site metadata for ExchangePlan::verify_against ----
        u.ballot_masks = st.masks.keys().copied().collect();
        u.active_ballot_masks = st.active.clone();
        u.scc_some_vals = st.scc_some.keys().copied().collect();
        for &d in &order {
            if matches!(
                st.exits[d],
                LaneExit::Branch {
                    taken, not_taken, ..
                } if taken != not_taken
            ) && st.wide.contains(&d)
                && st.wave_any.get(d).copied().flatten().is_some()
            {
                u.valid_wide_branches.insert(d);
            }
            for sec in sections[d].values() {
                for (&w, shape) in &sec.shapes {
                    match shape {
                        Shape::Active(wave::Op::AddH, ..) => {
                            u.half_sum_vals.insert(w);
                        }
                        Shape::Active(..) | Shape::ActiveF64(..) => {
                            u.wave_reduction_vals.insert(w);
                        }
                        _ => {}
                    }
                }
            }
            for (i, inst) in p.blocks[d].insts.iter().enumerate() {
                match inst.name() {
                    "v_readfirstlane_b32" => {
                        u.readfirstlane_sites.insert((d, i));
                    }
                    "v_readlane_b32" => {
                        let c_lane = match &inst.fields {
                            Fields::Valu(v)
                                if !has_special_const_src(&v.src)
                                    && !has_exec_src(&v.src)
                                    && v.dpp.is_none()
                                    && v.sdwa.is_none() =>
                            {
                                v.src.get(1).map_or(Class::PerLane, |op| {
                                    operand_data_class(&u, plan, st, inst, op, d)
                                })
                            }
                            _ => Class::PerLane,
                        };
                        u.readlane_lane_class.insert((d, i), c_lane);
                    }
                    _ => {}
                }
            }
        }

        Some(u)
    }

    /// Class of SSA value `v` when read in block `at`, including temporal divergence
    /// from any natural loop containing `def_block(v)` that `at` is outside of.
    pub(super) fn use_class(&self, v: Value, at: usize) -> Class {
        let Some(&base) = self.val_class.get(v.0 as usize) else {
            return Class::PerLane;
        };
        if base == Class::PerLane {
            return Class::PerLane;
        }
        let Some(def_b) = self.def_block.get(v.0 as usize).copied().flatten() else {
            return base;
        };
        let mut c = base;
        for &l in &self.loops_of[def_b] {
            if !self.loops[l].blocks.get(at).copied().unwrap_or(false) {
                c = c.max(self.loop_exit_div[l]);
            }
        }
        c
    }

    /// Lane-index uniformity class recorded for a reachable `v_readlane_b32` at `(b, i)`.
    pub(super) fn readlane_lane_class(&self, b: usize, i: usize) -> Option<Class> {
        self.readlane_lane_class.get(&(b, i)).copied()
    }

    /// Temporal loop-exit divergence alone for value `v` read at block `at`.
    fn temporal_div(&self, v: Value, at: usize) -> Class {
        let Some(def_b) = self.def_block.get(v.0 as usize).copied().flatten() else {
            return Class::GroupUniform;
        };
        let mut c = Class::GroupUniform;
        for &l in &self.loops_of[def_b] {
            if !self.loops[l].blocks.get(at).copied().unwrap_or(false) {
                c = c.max(self.loop_exit_div[l]);
            }
        }
        c
    }

    /// Per-lane boolean uniformity of BDD `b` evaluated at block `at`.
    pub(super) fn bool_class(&self, st: &Structured, b: Bool, at: usize) -> Class {
        if b == Bool::TRUE || b == Bool::FALSE {
            return Class::GroupUniform;
        }
        if let Some(atoms) = self.bool_support.get(&b) {
            return self.atoms_class(atoms, at);
        }
        let atoms = st.bools.support(b);
        self.atoms_class(&atoms, at)
    }

    fn bool_class_cached(&self, b: Bool, at: usize) -> Class {
        if b == Bool::TRUE || b == Bool::FALSE {
            return Class::GroupUniform;
        }
        match self.bool_support.get(&b) {
            Some(atoms) => self.atoms_class(atoms, at),
            None => Class::PerLane,
        }
    }

    fn atoms_class(&self, atoms: &[Atom], at: usize) -> Class {
        let mut c = Class::GroupUniform;
        for &atom in atoms {
            let ac = match atom {
                Atom::Uniform(v) | Atom::Lane(v) | Atom::Phi(v) => self.use_class(v, at),
                Atom::Quad(_) | Atom::QuadLive(_) | Atom::Opaque(_, _) | Atom::Constant(_) => {
                    Class::PerLane
                }
            };
            c = c.max(ac);
            if c == Class::PerLane {
                break;
            }
        }
        c
    }

    /// Whether every lane of a console wave executes block `b` together the exact same
    /// number of times.
    pub(super) fn once_wave(&self, b: usize) -> bool {
        self.once_wave.get(b).copied().unwrap_or(false)
    }

    /// Whether every thread of every console wave in the group executes block `b`
    /// together the exact same number of times.
    pub(super) fn once_group(&self, b: usize) -> bool {
        self.once_group.get(b).copied().unwrap_or(false)
    }

    /// Whether the thread group fits in one console wave (`group > 0 && group <= console_wave`).
    pub(super) fn single_console_wave(&self) -> bool {
        self.group > 0 && self.group <= self.console_wave
    }

    /// Whether every thread required for a group barrier executes block `b` together:
    /// `once_wave` when the group fits in one console wave (`group > 0 && group <= console_wave`),
    /// `once_group` otherwise (including unknown `group == 0`).
    pub(super) fn once_barrier(&self, b: usize) -> bool {
        if self.single_console_wave() {
            self.once_wave(b)
        } else {
            self.once_group(b)
        }
    }

    /// `PerLane` branches (by block) whose region contains a block of `needs`, or that
    /// cause a loop containing a block of `needs` to have `!loop_uniform_wave[L]`.
    /// Returns `None` if blocking branches exist and none can be widened (`wave_any` is `None`).
    pub(super) fn branches_around(&self, st: &Structured, needs: &[usize]) -> Option<Vec<usize>> {
        let mut widenable = Vec::new();
        let mut has_unwidenable = false;
        let mut seen = HashSet::new();

        for (d, reg_opt) in self.regions.iter().enumerate() {
            if self.branch_div[d] != Class::PerLane {
                continue;
            }
            let in_region = reg_opt
                .as_ref()
                .is_some_and(|reg| needs.iter().any(|&b| reg.get(b).copied().unwrap_or(false)));
            let in_div_loop = self.loops_of[d].iter().any(|&l| {
                !self.loop_uniform_wave[l]
                    && self.loop_div_causes_wave[l].contains(&d)
                    && needs
                        .iter()
                        .any(|&b| self.loops[l].blocks.get(b).copied().unwrap_or(false))
            });
            if !(in_region || in_div_loop) || !seen.insert(d) {
                continue;
            }
            if st.wave_any.get(d).copied().flatten().is_some() {
                widenable.push(d);
            } else {
                has_unwidenable = true;
            }
        }
        if widenable.is_empty() && has_unwidenable {
            return None;
        }
        widenable.sort_unstable();
        Some(widenable)
    }

    pub(super) fn vn(&self) -> &VnTable {
        &self.vn
    }
}

/// Whether `(lo, hi)` is a valid tracked lane-mask pair in `st`.
///
/// In wave64, both halves must match an exact pair in `st` (checking `st.mask_bits`);
/// overwriting the high half with `s_mov_b32` breaks the pair and returns `false`.
pub(super) fn is_mask_pair(st: &Structured, wave64: bool, lo: Value, hi: Option<Value>) -> bool {
    if wave64 {
        hi.is_some_and(|h| st.mask_bits(lo, Some(h)).is_some())
    } else {
        st.mask_bits(lo, None).is_some()
    }
}

/// Whether `name` writes a 16-bit or 8-bit partial result into its VGPR destination
/// and keeps the untouched bits.
pub(super) fn partial_write(name: &str) -> bool {
    if name.starts_with("v_pk_") || name.starts_with("v_cvt_pk") || name == "v_pack_b32_f16" {
        return false;
    }
    if name.contains("mixlo") || name.contains("mixhi") {
        return true;
    }
    name.split('_')
        .find(|t| {
            t.len() > 1
                && t[1..].chars().all(|c| c.is_ascii_digit())
                && matches!(&t[..1], "f" | "i" | "u" | "b")
        })
        .is_some_and(|t| t.ends_with("16") || t.ends_with('8'))
}

/// Whether `name` implicitly accumulates into its VGPR destination (`v_fmac_*`,
/// `v_mac_*`, `v_pk_fmac_*`, `v_dot*c_*`).
pub(super) fn accumulates_dst(name: &str) -> bool {
    name.contains("mac_") || (name.starts_with("v_dot") && name.contains("c_"))
}

/// Whether `inst` preserves untouched bits or registers of its VGPR destination(s)
/// even when unguarded.
pub(super) fn keeps_dst(inst: &Inst) -> bool {
    let name = inst.name();
    match &inst.fields {
        Fields::Valu(v) => {
            matches!(
                name,
                "v_movreld_b32"
                    | "v_movrelsd_b32"
                    | "v_movrelsd_2_b32"
                    | "v_swaprel_b32"
                    | "v_writelane_b32"
            ) || accumulates_dst(name)
                || (matches!(v.dst, Some(Operand::Vector { .. })) && partial_write(name))
                || v.dpp.is_some()
                || v.sdwa.is_some()
        }
        Fields::Ds { .. } | Fields::Buffer { .. } | Fields::Flat { .. } => name.contains("_d16"),
        Fields::Image { d16, .. } => *d16 || name.contains("_d16"),
        _ => false,
    }
}

/// Registers `inst` reads as operands ([`crate::ir::operand_reads`]), plus every
/// written VGPR dword when [`keeps_dst`] holds (M0-indexed `v_movrel*`/`v_swaprel`,
/// 16/8-bit partial writes, `_d16` loads, `v_fmac`/`v_dot*c` accumulators).
pub(super) fn operands(p: &Program, inst: &Inst) -> Vec<Reg> {
    let mut regs = crate::ir::operand_reads(p, inst);
    if keeps_dst(inst) {
        for &(r, _) in &inst.writes {
            if matches!(r, Reg::V(_)) && !regs.contains(&r) {
                regs.push(r);
            }
        }
    }
    regs
}

// ---- Internal helpers ----

fn is_exec_reg(r: Reg) -> bool {
    matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1)
}

fn is_mask_value(st: &Structured, v: Value) -> bool {
    st.masks.contains_key(&v) || st.highs.contains_key(&v)
}

fn max_value_id(p: &Program) -> usize {
    let mut max_v: Option<u32> = None;
    let mut bump = |v: Value| {
        max_v = Some(max_v.map_or(v.0, |m| m.max(v.0)));
    };
    for &(_, v) in &p.inputs {
        bump(v);
    }
    for block in &p.blocks {
        for phi in &block.phis {
            bump(phi.value);
            for &a in &phi.args {
                bump(a);
            }
        }
        for inst in &block.insts {
            for &(_, r) in &inst.reads {
                bump(r);
            }
            for &(_, w) in &inst.writes {
                bump(w);
            }
        }
    }
    max_v.map_or(0, |m| m as usize + 1)
}

fn seed_entry_inputs(p: &Program, ctx: &Context<'_>, val_class: &mut [Class]) {
    let io_map: HashMap<Value, Input> = ctx
        .io
        .map(|io| io.inputs.iter().copied().collect())
        .unwrap_or_default();
    let param_vals: HashSet<Value> = ctx
        .res
        .map(|r| r.params.iter().map(|&(v, _, _)| v).collect())
        .unwrap_or_default();
    let cs_info = ctx.native.and_then(|nat| match nat.io {
        StageIo::Cs(cs) => Some(cs),
        _ => None,
    });

    for &(reg, v) in &p.inputs {
        let c = if let Some(&inp) = io_map.get(&v) {
            match inp {
                Input::GroupId(_) | Input::MeshGroup => Class::GroupUniform,
                Input::GroupInfo | Input::MergedWaveInfo => Class::WaveUniform,
                Input::ThreadIdInGroup(axis) => {
                    let threads = ctx.threads.or_else(|| cs_info.map(|cs| cs.threads));
                    if threads.is_some_and(|t| t.get(usize::from(axis)).copied() == Some(1)) {
                        Class::GroupUniform
                    } else {
                        Class::PerLane
                    }
                }
                _ => Class::PerLane,
            }
        } else if is_exec_reg(reg) || param_vals.contains(&v) {
            Class::GroupUniform
        } else if let Reg::S(code) = reg {
            if let Some(cs) = cs_info {
                // Only user-data SGPRs (< user_sgprs) are dispatch-wide GroupUniform;
                // enabled GroupId/GroupInfo are handled via io_map above, and the scratch
                // wave offset SGPR (when rsrc2 bit 0 is set) is per-wave/private (PerLane).
                if code < cs.user_sgprs() && code < VCC {
                    Class::GroupUniform
                } else {
                    Class::PerLane
                }
            } else {
                // Without `ComputeIo`, `io.initialized_sgprs` includes the per-wave scratch
                // offset SGPR when rsrc2 bit 0 is set, so unmapped SGPRs stay PerLane.
                Class::PerLane
            }
        } else {
            Class::PerLane
        };
        if let Some(slot) = val_class.get_mut(v.0 as usize) {
            *slot = c;
        }
    }
}

/// Role B: reading a lane mask dword `v` as integer data at block `at`.
/// Never produces `GroupUniform`.
fn mask_data_class(
    u: &Uniformity,
    plan: &ExchangePlan,
    st: &Structured,
    v: Value,
    at: usize,
) -> Class {
    let lo = st.highs.get(&v).copied().unwrap_or(v);
    if !st.masks.contains_key(&lo) {
        return Class::PerLane;
    }
    let base = if plan.is_wave_wide(SiteKey::Ballot(lo)) {
        Class::WaveUniform
    } else {
        Class::PerLane
    };
    base.max(u.temporal_div(lo, at))
}

#[allow(clippy::too_many_arguments)]
fn eval_phi(
    u: &Uniformity,
    plan: &ExchangePlan,
    st: &Structured,
    block: &crate::ir::Block,
    b: usize,
    phi: &crate::ir::Phi,
    ctrl: &[(usize, Vec<usize>)],
    reached: &dyn Fn(usize) -> bool,
) -> Class {
    // High dword of a tracked mask mirrors its low dword.
    if let Some(&lo) = st.highs.get(&phi.value) {
        return u.val_class.get(lo.0 as usize).copied().unwrap_or(Class::PerLane);
    }

    // Tracked mask low dword (Role A).
    if let Some(&mask_bool) = st.masks.get(&phi.value) {
        if let Some(incoming) = st.phi_masks.get(&phi.value) {
            let mut c = Class::GroupUniform;
            for (k, &m) in incoming.iter().enumerate() {
                if block.preds.get(k).is_some_and(|&q| reached(q)) {
                    c = c.max(u.bool_class_cached(m, b));
                }
            }
            for (d, edge_idxs) in ctrl {
                let mut iter = edge_idxs.iter().filter_map(|&k| incoming.get(k).copied());
                if let Some(first) = iter.next()
                    && iter.any(|m| m != first)
                {
                    c = c.max(u.branch_div[*d]);
                }
            }
            return c;
        }
        return u.bool_class_cached(mask_bool, b);
    }

    // Untracked EXEC phi is unsafe.
    if is_exec_reg(phi.reg) {
        return Class::PerLane;
    }

    // Plain (non-mask) phi: detect mixing mask values with plain scalars.
    let mut any_mask = false;
    let mut any_non_mask = false;
    for (k, &arg) in phi.args.iter().enumerate() {
        if !block.preds.get(k).is_some_and(|&q| reached(q)) {
            continue;
        }
        if is_mask_value(st, arg) {
            any_mask = true;
        } else {
            any_non_mask = true;
        }
    }
    if any_mask && any_non_mask {
        // Mixing a lane mask with a plain scalar is unsafe for mask-only reasoning.
        return Class::PerLane;
    }

    let mut c = Class::GroupUniform;
    for (k, &arg) in phi.args.iter().enumerate() {
        if !block.preds.get(k).is_some_and(|&q| reached(q)) {
            continue;
        }
        if any_mask {
            c = c.max(mask_data_class(u, plan, st, arg, b));
        } else {
            c = c.max(u.use_class(arg, b));
        }
    }
    for (d, edge_idxs) in ctrl {
        let mut iter = edge_idxs.iter().filter_map(|&k| phi.args.get(k).copied());
        if let Some(first) = iter.next() {
            let first_vn = u.vn.of(first);
            let same = iter.all(|a| first_vn.is_some() && u.vn.of(a) == first_vn);
            if !same {
                c = c.max(u.branch_div[*d]);
            }
        }
    }
    c
}

struct TransferEnv<'a> {
    p: &'a Program,
    st: &'a Structured,
    ctx: &'a Context<'a>,
    plan: &'a ExchangePlan,
    desc_map: &'a HashMap<Site, &'a Source>,
    scalar_addr: &'a HashMap<Site, Address>,
    own_reads: &'a HashSet<Value>,
    own_alike: &'a HashSet<Value>,
}

fn is_readonly_kind(kind: ResourceType) -> bool {
    matches!(kind, ResourceType::Srv | ResourceType::Cbv)
}

impl<'a> TransferEnv<'a> {
    fn used_kind_src(&self, src: &Source) -> Option<&'a UsedResource> {
        let native = self.ctx.native?;
        match src {
            Source::Phi { args, .. } | Source::Select { args, .. } | Source::Lanes { args, .. } => {
                // Only treat a joined descriptor as read-only if every arm is proven
                // read-only (`Srv` / `Cbv`); any non-RO arm (e.g. `Uav`, `Other`) or
                // unknown arm prevents proving read-only.
                let mut first_ro: Option<&'a UsedResource> = None;
                let mut any_unknown = false;
                for a in args {
                    match self.used_kind_src(a) {
                        Some(u) if !is_readonly_kind(u.kind) => return Some(u),
                        Some(u) => {
                            if first_ro.is_none() {
                                first_ro = Some(u);
                            }
                        }
                        None => any_unknown = true,
                    }
                }
                if any_unknown { None } else { first_ro }
            }
            Source::LanePhi { args, .. } => {
                let mut first_ro: Option<&'a UsedResource> = None;
                let mut any_unknown = false;
                for a in args.iter().flatten() {
                    match self.used_kind_src(a) {
                        Some(u) if !is_readonly_kind(u.kind) => return Some(u),
                        Some(u) => {
                            if first_ro.is_none() {
                                first_ro = Some(u);
                            }
                        }
                        None => any_unknown = true,
                    }
                }
                if any_unknown { None } else { first_ro }
            }
            Source::Built { address, .. } => {
                let rp = native.layout.get(address.param)?;
                native
                    .used
                    .iter()
                    .find(|u| u.root == RootType::Descriptor && u.user_data == rp.user_data)
            }
            Source::Loaded { load, first } | Source::Fetched { load, first } => {
                let a = self.scalar_addr.get(load)?;
                let rp = native.layout.get(a.param)?;
                if rp.root != RootType::Table {
                    return None;
                }
                if a.dynamic.is_some()
                    && let Some(non_ro) = native.used.iter().find(|u| {
                        u.root == RootType::Table
                            && u.user_data == rp.user_data
                            && !is_readonly_kind(u.kind)
                    })
                {
                    return Some(non_ro);
                }
                let dword = (a.offset / 4) + u32::from(*first);
                native
                    .used
                    .iter()
                    .filter(|u| {
                        u.root == RootType::Table
                            && u.user_data == rp.user_data
                            && u.table_offset_dwords <= dword
                    })
                    .max_by_key(|u| u.table_offset_dwords)
            }
            Source::Constant(_) => None,
        }
    }

    fn used_kind_site(&self, site: Site) -> Option<&'a UsedResource> {
        if let Some(&src) = self.desc_map.get(&site) {
            return self.used_kind_src(src);
        }
        let native = self.ctx.native?;
        let a = self.scalar_addr.get(&site)?;
        let rp = native.layout.get(a.param)?;
        if rp.root == RootType::Descriptor {
            return native
                .used
                .iter()
                .find(|u| u.root == RootType::Descriptor && u.user_data == rp.user_data);
        }
        None
    }

    fn touches_memory_uav(&self, site: Site) -> bool {
        if self
            .scalar_addr
            .get(&site)
            .is_some_and(|a| a.param == MEMORY)
        {
            return true;
        }
        self.desc_map.get(&site).is_some_and(|src| {
            src.leaves()
                .iter()
                .any(|leaf| matches!(leaf, Source::Built { address, .. } if address.param == MEMORY))
        })
    }

    /// Whether an SMEM load (`s_load_dword*` or `s_buffer_load_dword*`) is proven read-only.
    /// Absent `ctx.native` or `ctx.res`, `glc`, `MEMORY`, or any unproved resource kind
    /// returns `false` (conservative `PerLane`).
    fn smem_load_readonly(&self, site: Site, name: &str, glc: bool) -> bool {
        if glc || self.touches_memory_uav(site) {
            return false;
        }
        let (Some(native), Some(_)) = (self.ctx.native, self.ctx.res) else {
            return false;
        };
        if name.starts_with("s_buffer_load_dword") {
            return self
                .used_kind_site(site)
                .is_some_and(|u| is_readonly_kind(u.kind));
        }
        let Some(a) = self.scalar_addr.get(&site) else {
            return false;
        };
        if a.param == CODE {
            return true;
        }
        let Some(rp) = native.layout.get(a.param) else {
            return false;
        };
        match rp.root {
            RootType::Table
            | RootType::ResourceHeap
            | RootType::SamplerHeap
            | RootType::Constants
            | RootType::ImmediateSampler => true,
            RootType::Descriptor => self
                .used_kind_site(site)
                .is_some_and(|u| is_readonly_kind(u.kind)),
            RootType::Other(_) => false,
        }
    }

    /// Whether a descriptor-backed Buffer/Image load is proven read-only (`Srv` or `Cbv`).
    /// Absent `ctx.native` or `ctx.res`, `glc`, `MEMORY`, or any unknown/UAV resource kind
    /// returns `false` (conservative `PerLane`).
    fn descriptor_load_readonly(&self, site: Site, glc: bool) -> bool {
        if glc || self.touches_memory_uav(site) {
            return false;
        }
        if self.ctx.native.is_none() || self.ctx.res.is_none() {
            return false;
        }
        self.used_kind_site(site)
            .is_some_and(|u| is_readonly_kind(u.kind))
    }

    fn global_load_readonly(&self, site: Site, glc: bool) -> bool {
        if glc || self.ctx.native.is_none() || self.ctx.res.is_none() {
            return false;
        }
        let Some(addr) = self.scalar_addr.get(&site) else {
            return false;
        };
        if addr.param == CODE {
            return true;
        }
        if addr.param == MEMORY {
            return false;
        }
        self.used_kind_site(site)
            .is_some_and(|u| is_readonly_kind(u.kind))
    }
}

fn has_special_const_op(op: &Operand) -> bool {
    matches!(*op, Operand::Const(c) if crate::resource::inline(c).is_none())
}

fn has_exec_op(op: &Operand) -> bool {
    match *op {
        Operand::Scalar { code, dwords } if code != NULL => {
            (0..dwords).any(|k| is_exec_reg(Reg::S(code.wrapping_add(k))))
        }
        _ => false,
    }
}

fn has_special_const_src(srcs: &[Operand]) -> bool {
    srcs.iter().any(has_special_const_op)
}

fn has_exec_src(srcs: &[Operand]) -> bool {
    srcs.iter().any(has_exec_op)
}

fn pair_mask_bool(st: &Structured, wave64: bool, inst: &Inst, code: u8, write: bool) -> Option<Bool> {
    let get = |r: Reg| if write { inst.write(r) } else { inst.read(r) };
    let lo = get(Reg::S(code))?;
    if wave64 {
        let hi = get(Reg::S(code + 1))?;
        st.mask_bits(lo, Some(hi))
    } else {
        st.mask_bits(lo, None)
    }
}

fn read_data_class(
    u: &Uniformity,
    plan: &ExchangePlan,
    st: &Structured,
    reg: Reg,
    v: Value,
    at: usize,
) -> Class {
    if is_exec_reg(reg) || is_mask_value(st, v) {
        mask_data_class(u, plan, st, v, at)
    } else {
        u.use_class(v, at)
    }
}

fn operand_data_class(
    u: &Uniformity,
    plan: &ExchangePlan,
    st: &Structured,
    inst: &Inst,
    op: &Operand,
    at: usize,
) -> Class {
    match *op {
        Operand::Scalar { code: NULL, .. } | Operand::Literal(_) => Class::GroupUniform,
        Operand::Const(c) => {
            if crate::resource::inline(c).is_some() {
                Class::GroupUniform
            } else {
                Class::PerLane
            }
        }
        Operand::Scalar { code, dwords } => {
            let mut c = Class::GroupUniform;
            for k in 0..dwords {
                let r = Reg::S(code + k);
                let rc = inst
                    .read(r)
                    .map_or(Class::PerLane, |v| read_data_class(u, plan, st, r, v, at));
                c = c.max(rc);
            }
            c
        }
        Operand::Vector { reg, dwords } => {
            let mut c = Class::GroupUniform;
            for k in 0..dwords {
                let rc = inst
                    .read(Reg::V(reg + k))
                    .map_or(Class::PerLane, |v| u.use_class(v, at));
                c = c.max(rc);
            }
            c
        }
        Operand::Attr { .. } => Class::PerLane,
    }
}

fn eval_inst(
    u: &Uniformity,
    env: &TransferEnv<'_>,
    b: usize,
    i: usize,
    inst: &Inst,
) -> Vec<(Value, Class)> {
    let all_per_lane = || {
        inst.writes
            .iter()
            .map(|&(_, w)| (w, Class::PerLane))
            .collect::<Vec<_>>()
    };

    if Synthetic::of(&inst.machine).is_some() {
        return all_per_lane();
    }

    let name = inst.name();
    let st = env.st;
    let p = env.p;

    let guard_eff = |r: u8| -> Class {
        match st.guards[b][i] {
            None => Class::GroupUniform,
            Some(g) => {
                let old_c = inst
                    .read(Reg::V(r))
                    .map_or(Class::PerLane, |v| u.use_class(v, b));
                u.bool_class_cached(g, b).max(old_c)
            }
        }
    };
    let old_v = |r: u8| -> Class {
        inst.read(Reg::V(r))
            .map_or(Class::PerLane, |v| u.use_class(v, b))
    };
    let ops_class = || -> Class {
        let regs = crate::ir::operand_reads(p, inst);
        let mut c = Class::GroupUniform;
        for &(r, v) in &inst.reads {
            if is_exec_reg(r) || !regs.contains(&r) {
                continue;
            }
            c = c.max(read_data_class(u, env.plan, st, r, v, b));
        }
        c
    };

    match &inst.fields {
        Fields::Sop { dst, src, .. } => {
            if has_special_const_src(src) {
                return all_per_lane();
            }
            if name == "s_getpc_b64" {
                return inst
                    .writes
                    .iter()
                    .map(|&(_, w)| (w, Class::GroupUniform))
                    .collect();
            }
            if name == "s_getreg_b32"
                || name.starts_with("s_setreg_")
                || matches!(name, "s_version" | "s_swappc_b64" | "s_setpc_b64")
            {
                return all_per_lane();
            }

            // Mask-producing SOP (writes EXEC or a tracked mask pair).
            let writes_exec = inst.writes.iter().any(|&(r, _)| is_exec_reg(r));
            let dst_mask = match dst {
                Some(Operand::Scalar { code, .. }) if *code != NULL => {
                    pair_mask_bool(st, p.wave64, inst, *code, true).map(|m| (*code, m))
                }
                _ => None,
            };
            if writes_exec || dst_mask.is_some() {
                let exec_c = if writes_exec {
                    pair_mask_bool(st, p.wave64, inst, EXEC, true)
                        .map_or(Class::PerLane, |m| u.bool_class_cached(m, b))
                } else {
                    Class::PerLane
                };
                let dst_c = dst_mask.map_or(Class::PerLane, |(_, m)| u.bool_class_cached(m, b));
                return inst
                    .writes
                    .iter()
                    .map(|&(r, w)| {
                        let c = if is_exec_reg(r) {
                            exec_c
                        } else if r == Reg::Scc {
                            if env.plan.is_wave_wide(SiteKey::SccWaveTest(w)) {
                                Class::WaveUniform
                            } else {
                                Class::PerLane
                            }
                        } else if let Some((dc, _)) = dst_mask
                            && matches!(r, Reg::S(rc) if rc == dc || (p.wave64 && rc == dc + 1))
                        {
                            dst_c
                        } else {
                            Class::PerLane
                        };
                        (w, c)
                    })
                    .collect();
            }

            // Non-mask s_mov_b64: preserve per-dword precision.
            if name == "s_mov_b64"
                && let (Some(&Operand::Scalar { code: dcode, dwords: 2 }), Some(s0)) =
                    (dst.as_ref(), src.first())
                && dcode != NULL
            {
                let (c_lo, c_hi) = match *s0 {
                    Operand::Scalar { code: scode, dwords: 2 } if scode != NULL => (
                        inst.read(Reg::S(scode)).map_or(Class::PerLane, |v| {
                            read_data_class(u, env.plan, st, Reg::S(scode), v, b)
                        }),
                        inst.read(Reg::S(scode + 1)).map_or(Class::PerLane, |v| {
                            read_data_class(u, env.plan, st, Reg::S(scode + 1), v, b)
                        }),
                    ),
                    Operand::Scalar { code: NULL, .. } | Operand::Literal(_) => {
                        (Class::GroupUniform, Class::GroupUniform)
                    }
                    Operand::Const(k) if crate::resource::inline(k).is_some() => {
                        (Class::GroupUniform, Class::GroupUniform)
                    }
                    _ => (Class::PerLane, Class::PerLane),
                };
                return inst
                    .writes
                    .iter()
                    .map(|&(r, w)| {
                        let c = if r == Reg::S(dcode) {
                            c_lo
                        } else if r == Reg::S(dcode + 1) {
                            c_hi
                        } else {
                            c_lo.max(c_hi)
                        };
                        (w, c)
                    })
                    .collect();
            }

            // Plain SALU.
            let mut c = Class::GroupUniform;
            for &(r, v) in &inst.reads {
                c = c.max(read_data_class(u, env.plan, st, r, v, b));
            }
            inst.writes.iter().map(|&(_, w)| (w, c)).collect()
        }

        Fields::Sopp { .. } | Fields::Exp { .. } => Vec::new(),

        Fields::Smem {
            base,
            soffset,
            cache,
            ..
        } => match name {
            "s_memtime" | "s_memrealtime" => all_per_lane(),
            "s_get_waveid_in_workgroup" => inst
                .writes
                .iter()
                .map(|&(_, w)| (w, Class::WaveUniform))
                .collect(),
            _ if name.starts_with("s_scratch_load_") => all_per_lane(),
            _ if name.starts_with("s_load_dword") || name.starts_with("s_buffer_load_dword") => {
                if has_exec_op(base)
                    || has_exec_op(soffset)
                    || has_special_const_op(soffset)
                    || !env.smem_load_readonly((b, i), name, cache.glc)
                {
                    return all_per_lane();
                }
                let mut c = Class::GroupUniform;
                for &(r, v) in &inst.reads {
                    c = c.max(read_data_class(u, env.plan, st, r, v, b));
                }
                inst.writes.iter().map(|&(_, w)| (w, c)).collect()
            }
            _ => all_per_lane(),
        },

        Fields::Valu(v) => eval_valu(u, env, b, i, inst, v, &guard_eff, &old_v, &ops_class),

        Fields::Vintrp { .. } => all_per_lane(),

        Fields::Ds { gds, .. } => {
            if *gds
                || matches!(
                    name,
                    "ds_swizzle_b32"
                        | "ds_permute_b32"
                        | "ds_bpermute_b32"
                        | "ds_append"
                        | "ds_consume"
                        | "ds_ordered_count"
                )
                || name.contains("_rtn")
                || name.contains("addtid")
            {
                return all_per_lane();
            }
            if name.starts_with("ds_read") {
                let ds_synced = match env.plan.mode(SiteKey::DsReadBlock(b)) {
                    SiteMode::None => false,
                    SiteMode::OneHostWave => true,
                    SiteMode::HalvesExchange => env.plan.split_lds,
                };
                if !ds_synced {
                    return all_per_lane();
                }
                let ops = ops_class();
                let d16 = name.contains("_d16");
                let once_group = u.once_group(b);
                return inst
                    .writes
                    .iter()
                    .map(|&(r, w)| {
                        let c = match r {
                            Reg::V(vr) => {
                                let d = ops
                                    .max(if d16 { old_v(vr) } else { Class::GroupUniform })
                                    .max(guard_eff(vr));
                                if once_group {
                                    d
                                } else {
                                    d.max(Class::WaveUniform)
                                }
                            }
                            _ => Class::PerLane,
                        };
                        (w, c)
                    })
                    .collect();
            }
            all_per_lane()
        }

        Fields::Buffer {
            rsrc,
            soffset,
            lds,
            tfe,
            cache,
            ..
        } => {
            if name.contains("_atomic_")
                || *lds
                || *tfe
                || has_special_const_op(soffset)
                || has_exec_op(soffset)
                || has_exec_op(rsrc)
            {
                return all_per_lane();
            }
            if name.starts_with("buffer_load_") || name.starts_with("tbuffer_load_") {
                if !env.descriptor_load_readonly((b, i), cache.glc) {
                    return all_per_lane();
                }
                let ops = ops_class();
                let d16 = name.contains("_d16");
                return inst
                    .writes
                    .iter()
                    .map(|&(r, w)| {
                        let c = match r {
                            Reg::V(vr) => ops
                                .max(if d16 { old_v(vr) } else { Class::GroupUniform })
                                .max(guard_eff(vr)),
                            _ => Class::PerLane,
                        };
                        (w, c)
                    })
                    .collect();
            }
            all_per_lane()
        }

        Fields::Image {
            rsrc,
            sampler,
            d16,
            tfe,
            lwe,
            cache,
            ..
        } => {
            if name.contains("_atomic_")
                || *tfe
                || *lwe
                || has_exec_op(rsrc)
                || sampler.as_ref().is_some_and(has_exec_op)
            {
                return all_per_lane();
            }
            let is_load_like = name.starts_with("image_load")
                || name.starts_with("image_sample")
                || name.starts_with("image_gather")
                || matches!(name, "image_get_resinfo" | "image_get_lod")
                || name.starts_with("image_msaa_load")
                || name.starts_with("image_bvh");
            if !is_load_like || !env.descriptor_load_readonly((b, i), cache.glc) {
                return all_per_lane();
            }
            let ops = ops_class();
            let keeps_half = *d16 || name.contains("_d16");
            let implicit_deriv = name == "image_get_lod"
                || (name.starts_with("image_sample")
                    && !name
                        .split('_')
                        .any(|tok| matches!(tok, "l" | "lz" | "d" | "cd")));
            inst.writes
                .iter()
                .map(|&(r, w)| {
                    let c = match r {
                        Reg::V(vr) => {
                            let d = ops
                                .max(if keeps_half {
                                    old_v(vr)
                                } else {
                                    Class::GroupUniform
                                })
                                .max(guard_eff(vr));
                            if implicit_deriv {
                                if !u.once_wave(b) {
                                    Class::PerLane
                                } else if !u.once_group(b) {
                                    d.max(Class::WaveUniform)
                                } else {
                                    d
                                }
                            } else {
                                d
                            }
                        }
                        _ => Class::PerLane,
                    };
                    (w, c)
                })
                .collect()
        }

        Fields::Flat {
            saddr, lds, cache, ..
        } => {
            if name.contains("_atomic_")
                || *lds
                || name.starts_with("scratch_")
                || name.starts_with("flat_")
                || name.contains("addtid")
                || saddr
                    .as_ref()
                    .is_some_and(|op| has_exec_op(op) || has_special_const_op(op))
            {
                return all_per_lane();
            }
            if name.starts_with("global_load_") {
                if !env.global_load_readonly((b, i), cache.glc) {
                    return all_per_lane();
                }
                let ops = ops_class();
                let d16 = name.contains("_d16");
                return inst
                    .writes
                    .iter()
                    .map(|&(r, w)| {
                        let c = match r {
                            Reg::V(vr) => ops
                                .max(if d16 { old_v(vr) } else { Class::GroupUniform })
                                .max(guard_eff(vr)),
                            _ => Class::PerLane,
                        };
                        (w, c)
                    })
                    .collect();
            }
            all_per_lane()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_valu(
    u: &Uniformity,
    env: &TransferEnv<'_>,
    b: usize,
    i: usize,
    inst: &Inst,
    v: &Valu,
    guard_eff: &dyn Fn(u8) -> Class,
    old_v: &dyn Fn(u8) -> Class,
    ops_class: &dyn Fn() -> Class,
) -> Vec<(Value, Class)> {
    let all_per_lane = || {
        inst.writes
            .iter()
            .map(|&(_, w)| (w, Class::PerLane))
            .collect::<Vec<_>>()
    };
    let name = inst.name();
    let st = env.st;
    let p = env.p;

    if has_special_const_src(&v.src) || has_exec_src(&v.src) {
        return all_per_lane();
    }
    if v.dpp.is_some()
        || v.sdwa.is_some()
        || name.starts_with("v_mbcnt")
        || name.starts_with("v_interp_")
        || matches!(
            name,
            "v_writelane_b32" | "v_permlane16_b32" | "v_permlanex16_b32"
        )
    {
        return all_per_lane();
    }

    match name {
        "v_readfirstlane_b32" => {
            let dst = inst.writes.first().map(|w| w.1);
            let Some(w) = dst else { return Vec::new() };
            if env.own_reads.contains(&w) {
                return vec![(w, Class::PerLane)];
            }
            if let Some(&Operand::Vector { reg, .. }) = v.src.first()
                && let Some(sv) = inst.read(Reg::V(reg))
                && env.own_alike.contains(&sv)
            {
                return vec![(w, Class::PerLane)];
            }
            let c_src = v
                .src
                .first()
                .map_or(Class::PerLane, |op| operand_data_class(u, env.plan, st, inst, op, b));
            let c = if c_src <= Class::WaveUniform {
                c_src
            } else if env.plan.is_wave_wide(SiteKey::ReadFirstLane(b, i)) {
                Class::WaveUniform
            } else {
                c_src
            };
            return vec![(w, c)];
        }
        "v_readlane_b32" => {
            let Some(&(_, w)) = inst.writes.first() else {
                return Vec::new();
            };
            let c_src = v
                .src
                .first()
                .map_or(Class::PerLane, |op| operand_data_class(u, env.plan, st, inst, op, b));
            let c_lane = v
                .src
                .get(1)
                .map_or(Class::PerLane, |op| operand_data_class(u, env.plan, st, inst, op, b));
            let c = if c_lane == Class::PerLane {
                Class::PerLane
            } else if c_src <= Class::WaveUniform {
                c_src.max(c_lane)
            } else if env.plan.is_wave_wide(SiteKey::ReadLane(b, i)) {
                Class::WaveUniform
            } else {
                Class::PerLane
            };
            return vec![(w, c)];
        }
        "v_movrels_b32" => {
            let ops = ops_class();
            return inst
                .writes
                .iter()
                .map(|&(r, w)| {
                    let c = match r {
                        Reg::V(vr) => ops.max(guard_eff(vr)),
                        _ => Class::PerLane,
                    };
                    (w, c)
                })
                .collect();
        }
        "v_movreld_b32" | "v_movrelsd_b32" | "v_movrelsd_2_b32" | "v_swaprel_b32" => {
            let ops = ops_class();
            return inst
                .writes
                .iter()
                .map(|&(r, w)| {
                    let c = match r {
                        Reg::V(vr) => ops.max(old_v(vr)).max(guard_eff(vr)),
                        _ => Class::PerLane,
                    };
                    (w, c)
                })
                .collect();
        }
        "v_swap_b32" => {
            let (Some(&Operand::Vector { reg: sreg, .. }), Some(Operand::Vector { reg: dreg, .. })) =
                (v.src.first(), v.dst)
            else {
                return all_per_lane();
            };
            let src_c = old_v(sreg);
            let dst_c = old_v(dreg);
            return inst
                .writes
                .iter()
                .map(|&(r, w)| {
                    let c = if r == Reg::V(dreg) {
                        src_c.max(guard_eff(dreg))
                    } else if r == Reg::V(sreg) {
                        dst_c.max(guard_eff(sreg))
                    } else {
                        Class::PerLane
                    };
                    (w, c)
                })
                .collect();
        }
        "v_cndmask_b32" => {
            let c0 = v
                .src
                .first()
                .map_or(Class::PerLane, |op| operand_data_class(u, env.plan, st, inst, op, b));
            let c1 = v
                .src
                .get(1)
                .map_or(Class::PerLane, |op| operand_data_class(u, env.plan, st, inst, op, b));
            let cond_div = match v.src.get(2) {
                Some(&Operand::Scalar { code, .. }) if code != NULL => {
                    pair_mask_bool(st, p.wave64, inst, code, false)
                        .map_or(Class::PerLane, |m| u.bool_class_cached(m, b))
                }
                _ => Class::PerLane,
            };
            let base = c0.max(c1).max(cond_div);
            return inst
                .writes
                .iter()
                .map(|&(r, w)| {
                    let c = match r {
                        Reg::V(vr) => base.max(guard_eff(vr)),
                        _ => Class::PerLane,
                    };
                    (w, c)
                })
                .collect();
        }
        _ => {}
    }

    let exec_in_class = || {
        pair_mask_bool(st, p.wave64, inst, EXEC, false)
            .map_or(Class::PerLane, |m| u.bool_class_cached(m, b))
    };

    // v_cmpx_* writes EXEC (masked by incoming EXEC: dst = incoming_exec & cmp).
    if name.starts_with("v_cmpx") {
        let ops = ops_class();
        let c = if pair_mask_bool(st, p.wave64, inst, EXEC, true).is_some() {
            ops.max(exec_in_class())
        } else {
            Class::PerLane
        };
        return inst.writes.iter().map(|&(_, w)| (w, c)).collect();
    }

    // v_cmp_* writes a lane-mask scalar pair (masked by incoming EXEC: dst = incoming_exec & cmp).
    if name.starts_with("v_cmp") {
        let ops = ops_class();
        let tracked = match v.dst {
            Some(Operand::Scalar { code, .. }) if code != NULL => {
                pair_mask_bool(st, p.wave64, inst, code, true).is_some()
            }
            _ => false,
        };
        let c = if tracked {
            ops.max(exec_in_class())
        } else {
            Class::PerLane
        };
        return inst.writes.iter().map(|&(_, w)| (w, c)).collect();
    }

    // Carry ops (VOP3B / _co_ / _co_ci_ / v_div_fmas_*).
    let is_co_ci = name.contains("_co_ci_");
    let is_div_fmas = matches!(name, "v_div_fmas_f32" | "v_div_fmas_f64");
    if v.carry.is_some() || is_co_ci || is_div_fmas {
        let cin_div = if is_co_ci {
            match v.src.get(2) {
                Some(&Operand::Scalar { code, .. }) if code != NULL => {
                    pair_mask_bool(st, p.wave64, inst, code, false)
                        .map_or(Class::PerLane, |m| u.bool_class_cached(m, b))
                }
                _ => Class::PerLane,
            }
        } else if is_div_fmas {
            pair_mask_bool(st, p.wave64, inst, VCC, false)
                .map_or(Class::PerLane, |m| u.bool_class_cached(m, b))
        } else {
            Class::GroupUniform
        };
        let data_srcs = if is_co_ci {
            &v.src[..v.src.len().min(2)]
        } else {
            &v.src[..]
        };
        let mut ops_non_mask = Class::GroupUniform;
        for op in data_srcs {
            ops_non_mask = ops_non_mask.max(operand_data_class(u, env.plan, st, inst, op, b));
        }
        let combined = ops_non_mask.max(cin_div);
        let carry_tracked = match v.carry {
            Some(Operand::Scalar { code, .. }) if code != NULL => {
                pair_mask_bool(st, p.wave64, inst, code, true).is_some()
            }
            _ => false,
        };
        let carry_c = if carry_tracked {
            combined.max(exec_in_class())
        } else {
            Class::PerLane
        };
        let keeps = keeps_dst(inst);
        return inst
            .writes
            .iter()
            .map(|&(r, w)| {
                let c = match r {
                    Reg::V(vr) => combined
                        .max(if keeps { old_v(vr) } else { Class::GroupUniform })
                        .max(guard_eff(vr)),
                    Reg::S(_) => carry_c,
                    _ => Class::PerLane,
                };
                (w, c)
            })
            .collect();
    }

    // Accumulators, partial 16/8-bit writes, and plain VALU.
    let ops = ops_class();
    let keeps = keeps_dst(inst);
    inst.writes
        .iter()
        .map(|&(r, w)| {
            let c = match r {
                Reg::V(vr) => ops
                    .max(if keeps { old_v(vr) } else { Class::GroupUniform })
                    .max(guard_eff(vr)),
                _ => Class::PerLane,
            };
            (w, c)
        })
        .collect()
}

/// Computes `loop_uniform[scope][L]` using the backward `Stay` fixpoint (Section 3.2),
/// together with the divergent branches in `L` that introduced `Stay::Mixed`.
fn compute_loop_uniform(
    lo: &NaturalLoop,
    st: &Structured,
    succ: &[Vec<usize>],
    branch_div: &[Class],
    cond_vn: &[Option<(Vn, bool)>],
    scope: Class,
) -> (bool, Vec<usize>) {
    let n = st.exits.len();
    let h = lo.header;
    let mut stay = vec![Stay::Unset; n];

    // Identify blocks in L that cannot reach h or exit L (infinite inner loops) -> Never.
    let mut can_finish = vec![false; n];
    let mut rwork = Vec::new();
    for &b in &lo.block_list {
        let direct = match st.exits[b] {
            LaneExit::End => true,
            LaneExit::Jump(t) => t == h || t >= n || !lo.blocks[t],
            LaneExit::Branch { taken, not_taken, .. } => {
                taken == h
                    || not_taken == h
                    || taken >= n
                    || not_taken >= n
                    || !lo.blocks[taken]
                    || !lo.blocks[not_taken]
            }
            LaneExit::Indirect => true,
        };
        if direct {
            can_finish[b] = true;
            rwork.push(b);
        }
    }
    let mut in_preds: HashMap<usize, Vec<usize>> = HashMap::new();
    for &b in &lo.block_list {
        for &t in &succ[b] {
            if t < n && t != h && lo.blocks[t] {
                in_preds.entry(t).or_default().push(b);
            }
        }
    }
    while let Some(x) = rwork.pop() {
        if let Some(ps) = in_preds.get(&x) {
            for &q in ps {
                if !can_finish[q] {
                    can_finish[q] = true;
                    rwork.push(q);
                }
            }
        }
    }
    for &b in &lo.block_list {
        if !can_finish[b] {
            stay[b] = Stay::Never;
        }
    }

    let max_iters = 4 * lo.block_list.len() + 4;
    let mut converged = false;
    for _ in 0..max_iters {
        let mut changed = false;
        for &b in lo.block_list.iter().rev() {
            if !can_finish[b] {
                continue;
            }
            let edge_stay = |t: usize| -> Stay {
                if t == h {
                    Stay::Always
                } else if t >= n || !lo.blocks[t] {
                    Stay::Never
                } else {
                    stay[t]
                }
            };
            let new_s = match st.exits[b] {
                LaneExit::End | LaneExit::Indirect => Stay::Never,
                LaneExit::Jump(t) => edge_stay(t),
                LaneExit::Branch {
                    taken, not_taken, ..
                } => {
                    let st_t = edge_stay(taken);
                    let st_f = edge_stay(not_taken);
                    if branch_div[b] <= scope {
                        if st_t == Stay::Mixed || st_f == Stay::Mixed {
                            Stay::Mixed
                        } else if st_t == st_f {
                            st_t
                        } else if st_t == Stay::Unset {
                            st_f
                        } else if st_f == Stay::Unset {
                            st_t
                        } else if st_t == Stay::Always && st_f == Stay::Never {
                            cond_vn[b].map_or(Stay::UniformOnly, |(vn, flip)| Stay::When(vn, !flip))
                        } else if st_t == Stay::Never && st_f == Stay::Always {
                            cond_vn[b].map_or(Stay::UniformOnly, |(vn, flip)| Stay::When(vn, flip))
                        } else {
                            Stay::UniformOnly
                        }
                    } else if st_t == Stay::Unset {
                        st_f
                    } else if st_f == Stay::Unset
                        || (st_t == st_f
                            && matches!(st_t, Stay::Always | Stay::Never | Stay::When(_, _)))
                    {
                        st_t
                    } else {
                        Stay::Mixed
                    }
                }
            };
            let next = advance_stay(stay[b], new_s, branch_div[b] <= scope);
            if next != stay[b] {
                stay[b] = next;
                changed = true;
            }
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        let causes: Vec<usize> = lo
            .block_list
            .iter()
            .copied()
            .filter(|&b| branch_div[b] > scope)
            .collect();
        return (false, causes);
    }
    let uniform = stay[h] != Stay::Mixed && stay[h] != Stay::Unset;
    if uniform {
        return (true, Vec::new());
    }
    let mut causes = Vec::new();
    for &b in &lo.block_list {
        if branch_div[b] <= scope {
            continue;
        }
        let LaneExit::Branch { taken, not_taken, .. } = st.exits[b] else {
            continue;
        };
        let edge_stay = |t: usize| -> Stay {
            if t == h {
                Stay::Always
            } else if t >= n || !lo.blocks[t] {
                Stay::Never
            } else {
                stay[t]
            }
        };
        let st_t = edge_stay(taken);
        let st_f = edge_stay(not_taken);
        let same_clean = st_t == st_f && matches!(st_t, Stay::Always | Stay::Never | Stay::When(_, _));
        if !same_clean {
            causes.push(b);
        }
    }
    (false, causes)
}

/// Advances `cur` toward `new_s` while guaranteeing strict rank progress and never
/// downgrading `Stay::Mixed`.
fn advance_stay(cur: Stay, new_s: Stay, uniform_branch: bool) -> Stay {
    if cur == Stay::Mixed || new_s == cur {
        return cur;
    }
    if new_s == Stay::Mixed {
        return Stay::Mixed;
    }
    if new_s.rank() < cur.rank() || (new_s.rank() == cur.rank() && cur != Stay::Unset) {
        if uniform_branch && cur != Stay::UniformOnly {
            Stay::UniformOnly
        } else {
            Stay::Mixed
        }
    } else {
        new_s
    }
}

// ---- Single-pass RPO hash-consed GVN (Section 3.4) ----

fn is_fp_mode_change(inst: &Inst) -> bool {
    let name = inst.name();
    matches!(name, "s_round_mode" | "s_denorm_mode") || name.starts_with("s_setreg_")
}

fn is_pure_int_valu(name: &str) -> bool {
    const INT_SUFFIXES: [&str; 9] = [
        "_u32", "_i32", "_b32", "_u64", "_i64", "_b64", "_u16", "_i16", "_b16",
    ];
    !name.contains("_f32")
        && !name.contains("_f16")
        && !name.contains("_f64")
        && !name.contains("_cvt_")
        && !name.contains("fmac")
        && !name.contains("fma")
        && INT_SUFFIXES.iter().any(|s| name.ends_with(s))
}

fn is_commutative_salu(name: &str) -> bool {
    matches!(
        name,
        "s_add_u32"
            | "s_add_i32"
            | "s_addc_u32"
            | "s_mul_i32"
            | "s_mul_hi_u32"
            | "s_mul_hi_i32"
            | "s_min_i32"
            | "s_min_u32"
            | "s_max_i32"
            | "s_max_u32"
            | "s_and_b32"
            | "s_and_b64"
            | "s_or_b32"
            | "s_or_b64"
            | "s_xor_b32"
            | "s_xor_b64"
            | "s_nand_b32"
            | "s_nand_b64"
            | "s_nor_b32"
            | "s_nor_b64"
            | "s_xnor_b32"
            | "s_xnor_b64"
            | "s_cmp_eq_i32"
            | "s_cmp_eq_u32"
            | "s_cmp_eq_u64"
            | "s_cmp_lg_i32"
            | "s_cmp_lg_u32"
            | "s_cmp_lg_u64"
    )
}

fn is_commutative_valu(name: &str) -> bool {
    matches!(
        name,
        "v_add_nc_u32"
            | "v_add_co_u32"
            | "v_add_co_ci_u32"
            | "v_add_f32"
            | "v_mul_f32"
            | "v_mul_legacy_f32"
            | "v_mul_i32_i24"
            | "v_mul_hi_i32_i24"
            | "v_mul_u32_u24"
            | "v_mul_hi_u32_u24"
            | "v_mul_lo_u32"
            | "v_mul_hi_u32"
            | "v_mul_hi_i32"
            | "v_min_f32"
            | "v_max_f32"
            | "v_min_i32"
            | "v_max_i32"
            | "v_min_u32"
            | "v_max_u32"
            | "v_and_b32"
            | "v_or_b32"
            | "v_xor_b32"
            | "v_cmp_eq_u32"
            | "v_cmp_eq_i32"
            | "v_cmp_eq_f32"
            | "v_cmp_ne_u32"
            | "v_cmp_ne_i32"
            | "v_cmp_lg_f32"
    )
}

fn pack_valu_mods(v: &Valu) -> u32 {
    u32::from(v.neg)
        | (u32::from(v.abs) << 4)
        | (u32::from(v.neg_hi) << 8)
        | (u32::from(v.opsel) << 12)
        | (u32::from(v.opsel_hi) << 16)
        | (u32::from(v.clamp) << 20)
        | (u32::from(v.omod) << 21)
}

#[allow(clippy::too_many_arguments)]
fn build_vn_table(
    p: &Program,
    st: &Structured,
    order: &[usize],
    rpo_index: &[usize],
    loops: &[NaturalLoop],
    header_loop: &[Option<usize>],
    sections: &[HashMap<usize, wave::Section>],
    max_val: usize,
) -> VnTable {
    let n = p.blocks.len();
    let mut vn = VnTable::new(max_val);

    // Entry inputs are always distinct Leaves.
    for &(_, v) in &p.inputs {
        vn.set_leaf(v);
    }

    // Track FP mode epochs only when mode-changing instructions exist.
    let has_mode_change = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .any(is_fp_mode_change);
    let loop_has_mode_change: Vec<bool> = loops
        .iter()
        .map(|lo| {
            lo.block_list
                .iter()
                .any(|&b| p.blocks[b].insts.iter().any(is_fp_mode_change))
        })
        .collect();
    let mut exit_epoch: Vec<Option<u32>> = vec![None; n];
    let mut next_epoch: u32 = 1;

    for &b in order {
        let block = &p.blocks[b];
        let mut cur_epoch: u32 = if !has_mode_change {
            0
        } else if header_loop[b].is_some_and(|l| loop_has_mode_change[l]) {
            let e = next_epoch;
            next_epoch += 1;
            e
        } else {
            let mut pred_epochs = block
                .preds
                .iter()
                .filter(|&&q| rpo_index[q] != usize::MAX)
                .map(|&q| exit_epoch[q]);
            match pred_epochs.next() {
                None => 0,
                Some(Some(first)) if pred_epochs.all(|pe| pe == Some(first)) => first,
                _ => {
                    let e = next_epoch;
                    next_epoch += 1;
                    e
                }
            }
        };

        // Phis: collapse only when all reachable non-self arguments already share one VN.
        for phi in &block.phis {
            if is_mask_value(st, phi.value) || is_exec_reg(phi.reg) {
                vn.set_leaf(phi.value);
                continue;
            }
            let mut common: Option<Vn> = None;
            let mut congruent = true;
            let mut any_non_self = false;
            for (k, &arg) in phi.args.iter().enumerate() {
                let q = block.preds[k];
                if rpo_index[q] == usize::MAX || arg == phi.value {
                    continue;
                }
                any_non_self = true;
                match vn.of(arg) {
                    Some(av) => match common {
                        None => common = Some(av),
                        Some(prev) if prev == av => {}
                        Some(_) => {
                            congruent = false;
                            break;
                        }
                    },
                    None => {
                        congruent = false;
                        break;
                    }
                }
            }
            if congruent && any_non_self && let Some(c) = common {
                vn.set(phi.value, c);
            } else {
                vn.set_leaf(phi.value);
            }
        }

        // Instructions
        for (i, inst) in block.insts.iter().enumerate() {
            if has_mode_change && is_fp_mode_change(inst) {
                cur_epoch = next_epoch;
                next_epoch += 1;
            }
            if inst.writes.is_empty() {
                continue;
            }
            let mark_all_leaf = |vn: &mut VnTable| {
                for &(_, w) in &inst.writes {
                    vn.set_leaf(w);
                }
            };
            if Synthetic::of(&inst.machine).is_some()
                || sections[b].iter().any(|(s, sec)| i > *s && i < sec.end)
            {
                mark_all_leaf(&mut vn);
                continue;
            }

            let name = inst.name();
            match &inst.fields {
                Fields::Sop { dst, src, imm } => {
                    let writes_exec = inst.writes.iter().any(|&(r, _)| is_exec_reg(r));
                    let writes_mask = inst.writes.iter().any(|&(_, w)| is_mask_value(st, w));
                    if matches!(
                        name,
                        "s_getpc_b64" | "s_getreg_b32" | "s_version" | "s_swappc_b64" | "s_setpc_b64"
                    ) || name.starts_with("s_setreg_")
                        || writes_exec
                        || writes_mask
                        || has_special_const_src(src)
                        || has_exec_src(src)
                    {
                        mark_all_leaf(&mut vn);
                        continue;
                    }

                    if name == "s_movk_i32"
                        && let Some(k) = *imm
                        && let Some(&(_, w)) = inst.writes.first()
                    {
                        let bits = i32::from(k as i16) as u32;
                        let id = vn.intern(VnKey::Const(bits));
                        vn.set(w, id);
                        continue;
                    }

                    if name == "s_mov_b32"
                        && let Some(s0) = src.first()
                        && let Some(sv) = operand_vn_single(&mut vn, st, inst, s0)
                        && let Some(&(_, w)) = inst.writes.first()
                    {
                        vn.set(w, sv);
                        continue;
                    }

                    if name == "s_mov_b64"
                        && let (Some(&Operand::Scalar { code: dcode, dwords: 2 }), Some(s0)) =
                            (dst.as_ref(), src.first())
                        && dcode != NULL
                        && let Some((v_lo, v_hi)) = operand_vn_pair(&mut vn, st, inst, s0)
                    {
                        for &(r, w) in &inst.writes {
                            if r == Reg::S(dcode) {
                                vn.set(w, v_lo);
                            } else if r == Reg::S(dcode + 1) {
                                vn.set(w, v_hi);
                            } else {
                                vn.set_leaf(w);
                            }
                        }
                        continue;
                    }

                    // Pure SALU: collect operand VNs in deterministic order.
                    let mut args = Vec::new();
                    let mut ok = true;
                    for op in src {
                        if !push_operand_vns(&mut vn, st, inst, op, &mut args) {
                            ok = false;
                            break;
                        }
                    }
                    // Implicit old destination reads for RMW SALU.
                    if ok
                        && (name.starts_with("s_bitset")
                            || name.starts_with("s_cmov")
                            || matches!(name, "s_addk_i32" | "s_mulk_i32"))
                        && let Some(d) = dst
                        && !push_operand_vns(&mut vn, st, inst, d, &mut args)
                    {
                        ok = false;
                    }
                    // Implicit SCC read.
                    if ok
                        && (matches!(name, "s_addc_u32" | "s_subb_u32" | "s_cmovk_i32")
                            || name.starts_with("s_cselect_")
                            || name.starts_with("s_cmov_"))
                    {
                        match inst.read(Reg::Scc).and_then(|v| vn.of(v)) {
                            Some(sv) => args.push(sv),
                            None => ok = false,
                        }
                    }
                    if !ok {
                        mark_all_leaf(&mut vn);
                        continue;
                    }
                    if is_commutative_salu(name) && args.len() >= 2 {
                        let pair_len = if name.ends_with("_b64") || name.ends_with("_u64") {
                            2
                        } else {
                            1
                        };
                        if pair_len == 1 && args[0] > args[1] {
                            args.swap(0, 1);
                        } else if pair_len == 2
                            && args.len() >= 4
                            && (args[0], args[1]) > (args[2], args[3])
                        {
                            args.swap(0, 2);
                            args.swap(1, 3);
                        }
                    }
                    let mut s_idx: u8 = 0;
                    for &(r, w) in &inst.writes {
                        let out_idx = if r == Reg::Scc {
                            255
                        } else {
                            let idx = s_idx;
                            s_idx = s_idx.saturating_add(1);
                            idx
                        };
                        let id = vn.intern(VnKey::Op {
                            name,
                            out_idx,
                            imm: *imm,
                            mods: 0,
                            fp_epoch: 0,
                            args: args.clone(),
                        });
                        vn.set(w, id);
                    }
                }

                Fields::Valu(v) => {
                    if st.guards[b][i].is_some()
                        || v.dpp.is_some()
                        || v.sdwa.is_some()
                        || has_special_const_src(&v.src)
                        || has_exec_src(&v.src)
                        || name.starts_with("v_cmpx")
                        || name.starts_with("v_mbcnt")
                        || name.starts_with("v_interp_")
                        || matches!(
                            name,
                            "v_readfirstlane_b32"
                                | "v_readlane_b32"
                                | "v_writelane_b32"
                                | "v_permlane16_b32"
                                | "v_permlanex16_b32"
                                | "v_movrels_b32"
                                | "v_movreld_b32"
                                | "v_movrelsd_b32"
                                | "v_movrelsd_2_b32"
                                | "v_swaprel_b32"
                                | "v_swap_b32"
                                | "v_cndmask_b32"
                                | "v_div_fmas_f32"
                                | "v_div_fmas_f64"
                        )
                        || name.contains("_co_ci_")
                        || (matches!(v.dst, Some(Operand::Vector { .. })) && partial_write(name))
                    {
                        mark_all_leaf(&mut vn);
                        continue;
                    }

                    let mods = pack_valu_mods(v);
                    if name == "v_mov_b32"
                        && mods == 0
                        && let Some(s0) = v.src.first()
                        && let Some(sv) = operand_vn_single(&mut vn, st, inst, s0)
                        && let Some(&(_, w)) = inst.writes.first()
                    {
                        vn.set(w, sv);
                        continue;
                    }

                    let is_cmp = name.starts_with("v_cmp");
                    if is_cmp {
                        let tracked = match v.dst {
                            Some(Operand::Scalar { code, .. }) if code != NULL => {
                                pair_mask_bool(st, p.wave64, inst, code, true).is_some()
                            }
                            _ => false,
                        };
                        if !tracked {
                            mark_all_leaf(&mut vn);
                            continue;
                        }
                    }

                    let mut args = Vec::new();
                    let mut ok = true;
                    for op in &v.src {
                        if !push_operand_vns(&mut vn, st, inst, op, &mut args) {
                            ok = false;
                            break;
                        }
                    }
                    if ok && accumulates_dst(name) {
                        for &(r, _) in &inst.writes {
                            if let Reg::V(_) = r {
                                match inst.read(r).and_then(|old| vn.of(old)) {
                                    Some(ov) => args.push(ov),
                                    None => {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if !ok {
                        mark_all_leaf(&mut vn);
                        continue;
                    }
                    if mods == 0 && is_commutative_valu(name) && args.len() == 2 && args[0] > args[1]
                    {
                        args.swap(0, 1);
                    }
                    let fp_epoch = if v.omod == 0
                        && !v.clamp
                        && v.abs == 0
                        && v.neg == 0
                        && is_pure_int_valu(name)
                    {
                        0
                    } else {
                        cur_epoch
                    };
                    let mut v_idx: u8 = 0;
                    let mut s_idx: u8 = 0;
                    for &(r, w) in &inst.writes {
                        let (out_idx, is_first_cmp_word) = match r {
                            Reg::V(_) => {
                                let idx = v_idx;
                                v_idx = v_idx.saturating_add(1);
                                (idx, false)
                            }
                            _ => {
                                let idx = s_idx;
                                s_idx = s_idx.saturating_add(1);
                                (128u8.saturating_add(idx), is_cmp && idx == 0)
                            }
                        };
                        let id = vn.intern(VnKey::Op {
                            name,
                            out_idx,
                            imm: None,
                            mods,
                            fp_epoch,
                            args: args.clone(),
                        });
                        vn.set(w, id);
                        if is_first_cmp_word
                            && let Some(slot) = vn.pure_cmp.get_mut(w.0 as usize)
                        {
                            *slot = true;
                        }
                    }
                }

                // Memory loads, atomics, VINTRP, DS, Buffer, Image, Flat, Exp: never merged.
                _ => mark_all_leaf(&mut vn),
            }
        }
        exit_epoch[b] = Some(cur_epoch);
    }

    vn
}

fn operand_vn_single(vn: &mut VnTable, st: &Structured, inst: &Inst, op: &Operand) -> Option<Vn> {
    match *op {
        Operand::Scalar { code: NULL, .. } => Some(vn.intern(VnKey::Const(0))),
        Operand::Literal(x) => Some(vn.intern(VnKey::Const(x))),
        Operand::Const(c) => crate::resource::inline(c).map(|bits| vn.intern(VnKey::Const(bits))),
        Operand::Scalar { code, dwords: 1 } => {
            if code == EXEC || code == EXEC + 1 {
                return None;
            }
            let val = inst.read(Reg::S(code))?;
            if is_mask_value(st, val) {
                return None;
            }
            vn.of(val)
        }
        Operand::Vector { reg, dwords: 1 } => inst.read(Reg::V(reg)).and_then(|val| vn.of(val)),
        _ => None,
    }
}

fn operand_vn_pair(
    vn: &mut VnTable,
    st: &Structured,
    inst: &Inst,
    op: &Operand,
) -> Option<(Vn, Vn)> {
    match *op {
        Operand::Scalar { code: NULL, .. } => {
            let z = vn.intern(VnKey::Const(0));
            Some((z, z))
        }
        Operand::Literal(x) => {
            let lo = vn.intern(VnKey::Const(x));
            let hi = vn.intern(VnKey::Const(0));
            Some((lo, hi))
        }
        Operand::Const(c @ 128..=208) => {
            let v = if c <= 192 {
                i64::from(c) - 128
            } else {
                192 - i64::from(c)
            } as u64;
            let lo = vn.intern(VnKey::Const(v as u32));
            let hi = vn.intern(VnKey::Const((v >> 32) as u32));
            Some((lo, hi))
        }
        Operand::Scalar { code, dwords: 2 } => {
            if code == EXEC || code + 1 == EXEC || code == EXEC + 1 {
                return None;
            }
            let vlo = inst.read(Reg::S(code))?;
            let vhi = inst.read(Reg::S(code + 1))?;
            if is_mask_value(st, vlo) || is_mask_value(st, vhi) {
                return None;
            }
            Some((vn.of(vlo)?, vn.of(vhi)?))
        }
        _ => None,
    }
}

fn push_operand_vns(
    vn: &mut VnTable,
    st: &Structured,
    inst: &Inst,
    op: &Operand,
    out: &mut Vec<Vn>,
) -> bool {
    match *op {
        Operand::Scalar { code: NULL, dwords } => {
            out.push(vn.intern(VnKey::Null(dwords)));
            true
        }
        Operand::Literal(x) => {
            out.push(vn.intern(VnKey::Literal(x)));
            true
        }
        Operand::Const(c) => match crate::resource::inline(c) {
            Some(_) => {
                out.push(vn.intern(VnKey::InlineConst(c)));
                true
            }
            None => false, // Const(251..=254) never folded
        },
        Operand::Scalar { code, dwords } => {
            for k in 0..dwords {
                let r = Reg::S(code + k);
                if is_exec_reg(r) {
                    return false;
                }
                let Some(val) = inst.read(r) else {
                    return false;
                };
                if is_mask_value(st, val) {
                    return false;
                }
                let Some(id) = vn.of(val) else {
                    return false;
                };
                out.push(id);
            }
            true
        }
        Operand::Vector { reg, dwords } => {
            for k in 0..dwords {
                let Some(val) = inst.read(Reg::V(reg + k)) else {
                    return false;
                };
                let Some(id) = vn.of(val) else {
                    return false;
                };
                out.push(id);
            }
            true
        }
        Operand::Attr { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::M0;
    use crate::native::{ComputeIo, HwStage, ResourceType, RootParam, RootType, StageIo, UsedResource};
    use std::time::Instant;

    // ---- Synthetic GFX10 assembler helpers ----

    struct Asm {
        code: Vec<u8>,
        patches: Vec<(usize, String)>,
        labels: HashMap<String, usize>,
    }

    impl Asm {
        fn new() -> Self {
            Self {
                code: Vec::new(),
                patches: Vec::new(),
                labels: HashMap::new(),
            }
        }

        fn push32(&mut self, w: u32) {
            self.code.extend_from_slice(&w.to_le_bytes());
        }

        fn push64(&mut self, w0: u32, w1: u32) {
            self.push32(w0);
            self.push32(w1);
        }

        fn label(&mut self, name: &str) {
            self.labels.insert(name.to_string(), self.code.len());
        }

        fn finish(mut self) -> Vec<u8> {
            for (at, target) in self.patches {
                let dest = self.labels[&target];
                let next = at + 4;
                let delta_dwords = (dest as isize - next as isize) / 4;
                let imm = (delta_dwords as i16) as u16;
                let mut w = u32::from_le_bytes(self.code[at..at + 4].try_into().unwrap());
                w = (w & !0xFFFF) | u32::from(imm);
                self.code[at..at + 4].copy_from_slice(&w.to_le_bytes());
            }
            self.code
        }

        // SOP1: 101111101 | sdst[22:16] | op[15:8] | ssrc0[7:0]
        fn sop1(&mut self, op: u32, sdst: u8, ssrc0: u8) {
            self.push32((0x17D_u32 << 23) | (u32::from(sdst) << 16) | (op << 8) | u32::from(ssrc0));
        }

        fn sop1_lit(&mut self, op: u32, sdst: u8, lit: u32) {
            self.sop1(op, sdst, 0xFF);
            self.push32(lit);
        }

        // SOP2: 10 | op[29:23] | sdst[22:16] | ssrc1[15:8] | ssrc0[7:0]
        fn sop2(&mut self, op: u32, sdst: u8, ssrc0: u8, ssrc1: u8) {
            self.push32(
                (0b10_u32 << 30)
                    | (op << 23)
                    | (u32::from(sdst) << 16)
                    | (u32::from(ssrc1) << 8)
                    | u32::from(ssrc0),
            );
        }

        fn sop2_lit(&mut self, op: u32, sdst: u8, ssrc0: u8, lit: u32) {
            self.sop2(op, sdst, ssrc0, 0xFF);
            self.push32(lit);
        }

        // SOPC: 101111110 | op[22:16] | ssrc1[15:8] | ssrc0[7:0]
        fn sopc(&mut self, op: u32, ssrc0: u8, ssrc1: u8) {
            self.push32((0x17E_u32 << 23) | (op << 16) | (u32::from(ssrc1) << 8) | u32::from(ssrc0));
        }

        fn sopc_lit(&mut self, op: u32, ssrc0: u8, lit: u32) {
            self.sopc(op, ssrc0, 0xFF);
            self.push32(lit);
        }

        // SOPP: 101111111 | op[22:16] | simm16[15:0]
        fn sopp(&mut self, op: u32, imm: u16) {
            self.push32((0x17F_u32 << 23) | (op << 16) | u32::from(imm));
        }

        fn branch_op(&mut self, op: u32, target: &str) {
            let at = self.code.len();
            self.sopp(op, 0);
            self.patches.push((at, target.to_string()));
        }

        fn s_mov_b32(&mut self, sdst: u8, ssrc0: u8) {
            self.sop1(0x003, sdst, ssrc0);
        }

        fn s_mov_b32_lit(&mut self, sdst: u8, lit: u32) {
            self.sop1_lit(0x003, sdst, lit);
        }

        fn s_mov_b64(&mut self, sdst: u8, ssrc0: u8) {
            self.sop1(0x004, sdst, ssrc0);
        }

        fn s_not_b64(&mut self, sdst: u8, ssrc0: u8) {
            self.sop1(0x008, sdst, ssrc0);
        }

        fn s_add_u32(&mut self, sdst: u8, ssrc0: u8, ssrc1: u8) {
            self.sop2(0x000, sdst, ssrc0, ssrc1);
        }

        fn s_and_b32(&mut self, sdst: u8, ssrc0: u8, ssrc1: u8) {
            self.sop2(0x00E, sdst, ssrc0, ssrc1);
        }

        fn s_and_b64(&mut self, sdst: u8, ssrc0: u8, ssrc1: u8) {
            self.sop2(0x00F, sdst, ssrc0, ssrc1);
        }

        fn s_lshl_b64(&mut self, sdst: u8, ssrc0: u8, ssrc1: u8) {
            self.sop2(0x01F, sdst, ssrc0, ssrc1);
        }

        fn s_or_saveexec_b64(&mut self, sdst: u8, ssrc0: u8) {
            self.sop1(0x025, sdst, ssrc0);
        }

        fn s_and_saveexec_b64(&mut self, sdst: u8, ssrc0: u8) {
            self.sop1(0x024, sdst, ssrc0);
        }

        fn s_and_b64_lit(&mut self, sdst: u8, ssrc0: u8, lit: u32) {
            self.sop2_lit(0x00F, sdst, ssrc0, lit);
        }

        fn s_bcnt1_i32_b64(&mut self, sdst: u8, ssrc0: u8) {
            self.sop1(0x010, sdst, ssrc0);
        }

        fn s_getpc_b64(&mut self, sdst: u8) {
            self.sop1(0x01F, sdst, 0);
        }

        fn s_setpc_b64(&mut self, ssrc0: u8) {
            self.sop1(0x020, 0, ssrc0);
        }

        fn s_cmp_eq_u32(&mut self, ssrc0: u8, ssrc1: u8) {
            self.sopc(0x006, ssrc0, ssrc1);
        }

        fn s_cmp_eq_u32_lit(&mut self, ssrc0: u8, lit: u32) {
            self.sopc_lit(0x006, ssrc0, lit);
        }

        fn s_cmp_lt_u32(&mut self, ssrc0: u8, ssrc1: u8) {
            self.sopc(0x00A, ssrc0, ssrc1);
        }

        fn s_cmp_eq_u64(&mut self, ssrc0: u8, ssrc1: u8) {
            self.sopc(0x012, ssrc0, ssrc1);
        }

        fn s_cmp_eq_u64_lit(&mut self, ssrc0: u8, lit: u32) {
            self.sopc_lit(0x012, ssrc0, lit);
        }

        fn s_endpgm(&mut self) {
            self.sopp(0x001, 0);
        }

        fn s_branch(&mut self, target: &str) {
            self.branch_op(0x002, target);
        }

        fn s_cbranch_scc0(&mut self, target: &str) {
            self.branch_op(0x004, target);
        }

        fn s_cbranch_scc1(&mut self, target: &str) {
            self.branch_op(0x005, target);
        }

        fn s_cbranch_vccz(&mut self, target: &str) {
            self.branch_op(0x006, target);
        }

        fn s_cbranch_vccnz(&mut self, target: &str) {
            self.branch_op(0x007, target);
        }

        fn s_cbranch_execz(&mut self, target: &str) {
            self.branch_op(0x008, target);
        }

        fn s_round_mode(&mut self, mode: u16) {
            self.sopp(0x024, mode);
        }

        // SMEM: w0 = 0x3D<<26 | op<<18 | glc<<16 | sdata<<6 | (sbase>>1)
        fn smem(&mut self, op: u32, sdata: u8, sbase: u8, offset: u32, glc: bool) {
            let w0 = (0x3D_u32 << 26)
                | (op << 18)
                | (u32::from(glc) << 16)
                | (u32::from(sdata) << 6)
                | u32::from(sbase >> 1);
            let w1 = (u32::from(NULL) << 25) | (offset & 0x001F_FFFF);
            self.push64(w0, w1);
        }

        fn s_load_dword(&mut self, sdata: u8, sbase: u8, offset: u32) {
            self.smem(0x000, sdata, sbase, offset, false);
        }

        fn s_load_dwordx4(&mut self, sdata: u8, sbase: u8, offset: u32) {
            self.smem(0x002, sdata, sbase, offset, false);
        }

        fn s_load_dwordx8(&mut self, sdata: u8, sbase: u8, offset: u32) {
            self.smem(0x003, sdata, sbase, offset, false);
        }

        fn s_buffer_load_dword(&mut self, sdata: u8, sbase: u8, offset: u32, glc: bool) {
            self.smem(0x008, sdata, sbase, offset, glc);
        }

        fn s_buffer_load_dword_soffset(&mut self, sdata: u8, sbase: u8, soffset: u8) {
            let w0 = (0x3D_u32 << 26)
                | (0x008_u32 << 18)
                | (u32::from(sdata) << 6)
                | u32::from(sbase >> 1);
            let w1 = u32::from(soffset & 0x7F) << 25;
            self.push64(w0, w1);
        }

        fn s_memtime(&mut self, sdata: u8) {
            self.smem(0x024, sdata, 0, 0, false);
        }

        fn s_get_waveid_in_workgroup(&mut self, sdata: u8) {
            self.smem(0x02A, sdata, 0, 0, false);
        }

        // VOP1: 0x3F<<25 | vdst<<17 | op<<9 | src0[8:0]
        fn vop1(&mut self, op: u32, vdst: u8, src0: u16) {
            self.push32((0x3F_u32 << 25) | (u32::from(vdst) << 17) | (op << 9) | u32::from(src0 & 0x1FF));
        }

        fn v_mov_b32(&mut self, vdst: u8, src0: u16) {
            self.vop1(0x001, vdst, src0);
        }

        fn v_mov_b32_dpp(
            &mut self,
            vdst: u8,
            vsrc0: u8,
            ctrl: u16,
            row_mask: u8,
            bank_mask: u8,
            bound_ctrl: bool,
        ) {
            self.vop1(0x001, vdst, 0xFA);
            let ext = u32::from(vsrc0)
                | (u32::from(ctrl & 0x1FF) << 8)
                | (u32::from(bound_ctrl) << 19)
                | (u32::from(bank_mask & 0xF) << 24)
                | (u32::from(row_mask & 0xF) << 28);
            self.push32(ext);
        }

        fn v_readfirstlane_b32(&mut self, sdst: u8, vsrc0: u8) {
            self.vop1(0x002, sdst, 256 + u16::from(vsrc0));
        }

        fn v_readfirstlane_b32_src(&mut self, sdst: u8, src0: u16) {
            self.vop1(0x002, sdst, src0);
        }

        fn v_cvt_f16_f32(&mut self, vdst: u8, src0: u16) {
            self.vop1(0x00A, vdst, src0);
        }

        fn v_cvt_f32_f16(&mut self, vdst: u8, src0: u16) {
            self.vop1(0x00B, vdst, src0);
        }

        fn v_movreld_b32(&mut self, vdst: u8, src0: u16) {
            self.vop1(0x042, vdst, src0);
        }

        fn v_movrelsd_b32(&mut self, vdst: u8, vsrc0: u8) {
            self.vop1(0x044, vdst, 256 + u16::from(vsrc0));
        }

        fn v_movrelsd_2_b32(&mut self, vdst: u8, vsrc0: u8) {
            self.vop1(0x048, vdst, 256 + u16::from(vsrc0));
        }

        fn v_sat_pk_u8_i16(&mut self, vdst: u8, src0: u16) {
            self.vop1(0x062, vdst, src0);
        }

        fn v_swaprel_b32(&mut self, vdst: u8, vsrc0: u8) {
            self.vop1(0x068, vdst, 256 + u16::from(vsrc0));
        }

        // VOP2: op<<25 | vdst<<17 | vsrc1<<9 | src0[8:0]
        fn vop2(&mut self, op: u32, vdst: u8, src0: u16, vsrc1: u8) {
            self.push32(
                (op << 25)
                    | (u32::from(vdst) << 17)
                    | (u32::from(vsrc1) << 9)
                    | u32::from(src0 & 0x1FF),
            );
        }

        fn v_dot2c_f32_f16(&mut self, vdst: u8, src0: u16, vsrc1: u8) {
            self.vop2(0x002, vdst, src0, vsrc1);
        }

        fn v_add_f32(&mut self, vdst: u8, src0: u16, vsrc1: u8) {
            self.vop2(0x003, vdst, src0, vsrc1);
        }

        fn v_dot4c_i32_i8(&mut self, vdst: u8, src0: u16, vsrc1: u8) {
            self.vop2(0x00D, vdst, src0, vsrc1);
        }

        fn v_and_b32(&mut self, vdst: u8, src0: u16, vsrc1: u8) {
            self.vop2(0x01B, vdst, src0, vsrc1);
        }

        fn v_add_nc_u32(&mut self, vdst: u8, src0: u16, vsrc1: u8) {
            self.vop2(0x025, vdst, src0, vsrc1);
        }

        fn v_add_nc_u32_dpp(&mut self, vdst: u8, vsrc0: u8, vsrc1: u8, ctrl: u16) {
            self.vop2(0x025, vdst, 0xFA, vsrc1);
            let ext = u32::from(vsrc0)
                | (u32::from(ctrl & 0x1FF) << 8)
                | (0xF_u32 << 24)
                | (0xF_u32 << 28);
            self.push32(ext);
        }

        fn v_fmac_f32(&mut self, vdst: u8, src0: u16, vsrc1: u8) {
            self.vop2(0x02B, vdst, src0, vsrc1);
        }

        fn v_add_f16(&mut self, vdst: u8, src0: u16, vsrc1: u8) {
            self.vop2(0x032, vdst, src0, vsrc1);
        }

        fn v_add_f16_dpp(&mut self, vdst: u8, vsrc0: u8, vsrc1: u8, ctrl: u16) {
            self.vop2(0x032, vdst, 0xFA, vsrc1);
            let ext = u32::from(vsrc0)
                | (u32::from(ctrl & 0x1FF) << 8)
                | (0xF_u32 << 24)
                | (0xF_u32 << 28);
            self.push32(ext);
        }

        fn v_pk_fmac_f16(&mut self, vdst: u8, src0: u16, vsrc1: u8) {
            self.vop2(0x03C, vdst, src0, vsrc1);
        }

        // VOPC: 0x3E<<25 | op<<17 | vsrc1<<9 | src0[8:0]
        fn vopc(&mut self, op: u32, src0: u16, vsrc1: u8) {
            self.push32((0x3E_u32 << 25) | (op << 17) | (u32::from(vsrc1) << 9) | u32::from(src0 & 0x1FF));
        }

        fn v_cmp_lt_u32_vcc(&mut self, src0: u16, vsrc1: u8) {
            self.vopc(0x0C1, src0, vsrc1);
        }

        fn v_cmp_eq_u32_vcc(&mut self, src0: u16, vsrc1: u8) {
            self.vopc(0x0C2, src0, vsrc1);
        }

        fn v_cmp_ne_u32_vcc(&mut self, src0: u16, vsrc1: u8) {
            self.vopc(0x0C5, src0, vsrc1);
        }

        fn v_cmpx_eq_u32(&mut self, src0: u16, vsrc1: u8) {
            self.vopc(0x0D2, src0, vsrc1);
        }

        // VOP3: w0 = 0x35<<26 | op<<16 | vdst; w1 = src0 | src1<<9 | src2<<18
        fn vop3(&mut self, op: u32, dst: u8, src0: u16, src1: u16, src2: u16) {
            let w0 = (0x35_u32 << 26) | ((op & 0x3FF) << 16) | u32::from(dst);
            let w1 = u32::from(src0 & 0x1FF)
                | (u32::from(src1 & 0x1FF) << 9)
                | (u32::from(src2 & 0x1FF) << 18);
            self.push64(w0, w1);
        }

        fn v_cmp_eq_u32_vop3(&mut self, sdst: u8, src0: u16, src1: u16) {
            self.vop3(0x0C2, sdst, src0, src1, 0);
        }

        fn v_cndmask_b32_vop3(&mut self, vdst: u8, src0: u16, src1: u16, ssrc2: u8) {
            self.vop3(0x101, vdst, src0, src1, u16::from(ssrc2));
        }

        fn v_readlane_b32(&mut self, sdst: u8, vsrc0: u8, ssrc1: u16) {
            self.vop3(0x360, sdst, 256 + u16::from(vsrc0), ssrc1, 0);
        }

        fn v_readlane_b32_src(&mut self, sdst: u8, src0: u16, ssrc1: u16) {
            self.vop3(0x360, sdst, src0, ssrc1, 0);
        }

        fn v_permlanex16_b32(&mut self, vdst: u8, vsrc0: u8, ssrc1: u16, ssrc2: u16) {
            self.vop3(0x378, vdst, 256 + u16::from(vsrc0), ssrc1, ssrc2);
        }

        fn v_add_f64(&mut self, vdst: u8, src0: u16, src1: u16) {
            self.vop3(0x164, vdst, src0, src1, 0);
        }

        fn v_mov_b32_vop3(&mut self, vdst: u8, src0: u16, clamp: bool, omod: u8) {
            let w0 = (0x35_u32 << 26)
                | (0x181_u32 << 16)
                | (u32::from(clamp) << 15)
                | u32::from(vdst);
            let w1 = (u32::from(omod & 3) << 27) | u32::from(src0 & 0x1FF);
            self.push64(w0, w1);
        }

        // VOP3P: w0 = 0x33<<26 | op<<16 | vdst; w1 = src0 | src1<<9 | src2<<18
        fn vop3p(&mut self, op: u32, vdst: u8, src0: u16, src1: u16, src2: u16) {
            let w0 = (0x33_u32 << 26) | ((op & 0x7F) << 16) | u32::from(vdst);
            let w1 = u32::from(src0 & 0x1FF)
                | (u32::from(src1 & 0x1FF) << 9)
                | (u32::from(src2 & 0x1FF) << 18);
            self.push64(w0, w1);
        }

        fn v_pk_add_f16(&mut self, vdst: u8, src0: u16, src1: u16) {
            self.vop3p(0x00F, vdst, src0, src1, 0);
        }

        fn v_pk_add_f16_lit(&mut self, vdst: u8, src0: u16, lit: u32) {
            self.vop3p(0x00F, vdst, src0, 0xFF, 0);
            self.push32(lit);
        }

        fn v_fma_mixlo_f16(&mut self, vdst: u8, src0: u16, src1: u16, src2: u16) {
            self.vop3p(0x021, vdst, src0, src1, src2);
        }

        // DS: w0 = 0x36<<26 | op<<18; w1 = vdst<<24 | vaddr
        fn ds_read(&mut self, op: u32, vdst: u8, vaddr: u8) {
            let w0 = (0x36_u32 << 26) | (op << 18);
            let w1 = (u32::from(vdst) << 24) | u32::from(vaddr);
            self.push64(w0, w1);
        }

        fn ds_read_b32(&mut self, vdst: u8, vaddr: u8) {
            self.ds_read(0x036, vdst, vaddr);
        }

        fn ds_read_u16_d16(&mut self, vdst: u8, vaddr: u8) {
            self.ds_read(0x0A6, vdst, vaddr);
        }

        // MUBUF: w0 = 0x38<<26 | (op&0x7F)<<18 | glc<<14; w1 = soffset<<24 | (srsrc>>2)<<16 | vdata<<8 | vaddr
        fn mubuf(&mut self, op: u32, vdata: u8, vaddr: u8, srsrc: u8, soffset: u8, glc: bool) {
            let w0 = (0x38_u32 << 26)
                | ((op & 0x7F) << 18)
                | (((op >> 7) & 1) << 25)
                | (u32::from(glc) << 14);
            let w1 = (u32::from(soffset) << 24)
                | (u32::from(srsrc >> 2) << 16)
                | (u32::from(vdata) << 8)
                | u32::from(vaddr);
            self.push64(w0, w1);
        }

        fn buffer_load_dword(&mut self, vdata: u8, srsrc: u8, glc: bool) {
            self.mubuf(0x00C, vdata, 0, srsrc, 128, glc);
        }

        fn buffer_load_short_d16(&mut self, vdata: u8, srsrc: u8) {
            self.mubuf(0x024, vdata, 0, srsrc, 128, false);
        }

        fn buffer_store_dword(&mut self, vdata: u8, srsrc: u8) {
            self.mubuf(0x01C, vdata, 0, srsrc, 128, false);
        }

        // MIMG image_load (op 0x000), dim=1 (2D), dmask=1
        fn image_load(&mut self, vdata: u8, vaddr: u8, srsrc: u8, d16: bool) {
            let w0 = (0x3C_u32 << 26) | (0x1 << 8) | (1 << 3);
            let w1 = u32::from(vaddr)
                | (u32::from(vdata) << 8)
                | (u32::from(srsrc >> 2) << 16)
                | (u32::from(d16) << 31);
            self.push64(w0, w1);
        }
    }

    const K0: u16 = 128; // inline 0
    const K1: u16 = 129; // inline 1
    const K2: u16 = 130; // inline 2
    const K4: u16 = 132; // inline 4
    const K7: u16 = 135; // inline 7
    const K8: u16 = 136; // inline 8
    const K42: u16 = 170; // inline 42
    const K_NEG1: u8 = 193; // inline -1
    const K_F1: u16 = 242; // inline 1.0f

    struct Built {
        native: NativeProgram,
        p: Program,
        st: Structured,
        io: Io,
        res: Resources,
    }

    fn build_cs(
        threads: [u32; 3],
        rsrc2: u32,
        vgprs: u16,
        layout: Vec<RootParam>,
        used: Vec<UsedResource>,
        code: Vec<u8>,
    ) -> Built {
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs,
            layout,
            used,
            io: StageIo::Cs(ComputeIo { rsrc2, threads }),
            code,
        };
        let p = crate::spill::build(&native).expect("ir build");
        let st = crate::structure::structure(&p).expect("structure");
        let io = crate::io::raise(&p, &native).expect("io raise");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource track");
        Built { native, p, st, io, res }
    }

    fn build_simple_cs(threads: [u32; 3], user_sgprs: u8, code: Vec<u8>) -> Built {
        let rsrc2 = u32::from(user_sgprs) << 1;
        build_cs(threads, rsrc2, 32, Vec::new(), Vec::new(), code)
    }

    fn analyze_with_plan(b: &Built, plan: &ExchangePlan) -> Uniformity {
        let StageIo::Cs(cs) = b.native.io else { unreachable!() };
        let group = cs.threads.iter().product::<u32>();
        let ctx = Context {
            io: Some(&b.io),
            threads: Some(cs.threads),
            native: Some(&b.native),
            res: Some(&b.res),
            own_bits: None,
            local: plan.local,
        };
        Uniformity::analyze(&b.p, &b.st, group, &ctx, plan)
            .expect("Uniformity::analyze must succeed")
    }

    fn analyze_built(b: &Built) -> Uniformity {
        let StageIo::Cs(cs) = b.native.io else { unreachable!() };
        let group = cs.threads.iter().product::<u32>();
        let console_wave = if b.p.wave64 { 64 } else { 32 };
        let plan = ExchangePlan::empty(console_wave, 32, group, false);
        let u = analyze_with_plan(b, &plan);
        assert!(plan.verify_against(&u).is_ok());
        u
    }

    fn find_inst(p: &Program, name: &str) -> (usize, usize) {
        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                if inst.name() == name {
                    return (b, i);
                }
            }
        }
        panic!("instruction {name} not found");
    }

    fn find_all_insts(p: &Program, name: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                if inst.name() == name {
                    out.push((b, i));
                }
            }
        }
        out
    }

    fn find_phi(p: &Program, block: usize, reg: Reg) -> Value {
        p.blocks[block]
            .phis
            .iter()
            .find(|phi| phi.reg == reg)
            .unwrap_or_else(|| panic!("phi for {reg:?} in block {block} not found"))
            .value
    }

    // ---- T1: near-32 KiB LDS + per-lane v_readfirstlane_b32 v0 (group=128) ----
    #[test]
    fn t1_near_32k_lds_per_lane_readfirstlane() {
        let mut a = Asm::new();
        a.v_readfirstlane_b32(4, 0); // s4 = readfirstlane(v0)
        a.s_endpgm();
        // 63 * 512 = 32256 bytes LDS (near 32 KiB)
        let rsrc2 = (2 << 1) | (63 << 15);
        let b = build_cs([128, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
        let (blk, idx) = find_inst(&b.p, "v_readfirstlane_b32");
        let mut plan = ExchangePlan::empty(64, 32, 128, false);
        plan.sites
            .insert(SiteKey::ReadFirstLane(blk, idx), SiteMode::HalvesExchange);
        let u = analyze_with_plan(&b, &plan);
        assert!(plan.verify_against(&u).is_ok());
        let v0 = b.p.blocks[blk].insts[idx].read(Reg::V(0)).unwrap();
        let s4 = b.p.blocks[blk].insts[idx].write(Reg::S(4)).unwrap();
        assert_eq!(u.use_class(v0, blk), Class::PerLane);
        assert!(u.once_group(blk));
        assert!(u.once_barrier(blk));
        assert_eq!(u.use_class(s4, blk), Class::WaveUniform);
    }

    // ---- T2: multi-wave LDS in divergent block + per-lane v_readfirstlane_b32 ----
    #[test]
    fn t2_multi_wave_divergent_lds_and_readfirstlane() {
        let mut a = Asm::new();
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccz("skip");
        a.v_mov_b32(2, K0);
        a.ds_read_b32(3, 2);
        a.v_readfirstlane_b32(4, 0);
        a.label("skip");
        a.s_endpgm();
        let rsrc2 = (2 << 1) | (1 << 15); // 512 bytes LDS
        let b = build_cs([128, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
        let u = analyze_built(&b);
        let (blk, ds_i) = find_inst(&b.p, "ds_read_b32");
        let (_, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let ds_dst = b.p.blocks[blk].insts[ds_i].write(Reg::V(3)).unwrap();
        let rfl_dst = b.p.blocks[blk].insts[rfl_i].write(Reg::S(4)).unwrap();
        assert!(!u.once_wave(blk));
        assert!(!u.once_group(blk));
        assert!(!u.once_barrier(blk));
        assert_eq!(u.use_class(ds_dst, blk), Class::PerLane);
        assert_eq!(u.use_class(rfl_dst, blk), Class::PerLane);
    }

    // ---- T3: loop header + divergent early s_endpgm inside loop ----
    #[test]
    fn t3_divergent_early_endpgm_in_loop_makes_header_not_once() {
        for group in [64u32, 128] {
            let mut a = Asm::new();
            a.s_mov_b32(3, K0 as u8); // preheader so entry block 0 has no preds
            a.label("H");
            a.v_readfirstlane_b32(4, 0);
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("early_end");
            a.s_branch("H");
            a.label("early_end");
            a.s_endpgm();
            let b = build_simple_cs([group, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (h, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let s4 = b.p.blocks[h].insts[rfl_i].write(Reg::S(4)).unwrap();
            assert!(!u.once_wave(h), "group={group}: once_wave[H] must be false");
            assert!(!u.once_group(h), "group={group}: once_group[H] must be false");
            assert!(!u.once_barrier(h), "group={group}: once_barrier[H] must be false");
            assert_eq!(u.use_class(s4, h), Class::PerLane);
        }
    }

    // ---- T4: uniform VGPR loop stays GroupUniform & once_group ----
    #[test]
    fn t4_uniform_vgpr_loop_stays_group_uniform_and_once() {
        for group in [64u32, 128] {
            let mut a = Asm::new();
            a.v_mov_b32(1, K0);
            a.v_mov_b32(2, K0);
            a.label("H");
            a.ds_read_b32(3, 2);
            a.v_add_nc_u32(1, K1, 1);
            a.v_cmp_lt_u32_vcc(K8, 1);
            a.s_cbranch_vccnz("H");
            a.s_endpgm();
            let rsrc2 = (2 << 1) | (1 << 15);
            let b = build_cs([group, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
            let (h, ds_i) = find_inst(&b.p, "ds_read_b32");
            let mut plan = ExchangePlan::empty(64, 32, group, false);
            plan.split_lds = true;
            plan.sites
                .insert(SiteKey::DsReadBlock(h), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(plan.verify_against(&u).is_ok());
            let v1_phi = find_phi(&b.p, h, Reg::V(1));
            let ds_dst = b.p.blocks[h].insts[ds_i].write(Reg::V(3)).unwrap();
            assert_eq!(u.use_class(v1_phi, h), Class::GroupUniform);
            assert!(u.once_wave(h));
            assert!(u.once_group(h));
            assert!(u.once_barrier(h));
            assert_eq!(u.use_class(ds_dst, h), Class::GroupUniform);
        }
    }

    // ---- T5: tail-duplicated identical scalar latch behind divergent if ----
    #[test]
    fn t5_tail_duplicated_uniform_latch_matches_via_gvn() {
        for group in [64u32, 128] {
            let mut a = Asm::new();
            a.s_mov_b32(2, K0 as u8);
            a.label("H");
            a.v_readfirstlane_b32(4, 0);
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("arm2");
            // arm 1
            a.s_add_u32(2, 2, K1 as u8);
            a.s_cmp_lt_u32(2, K8 as u8);
            a.s_cbranch_scc1("H");
            a.s_branch("exit");
            // arm 2 (identical latch)
            a.label("arm2");
            a.s_add_u32(2, 2, K1 as u8);
            a.s_cmp_lt_u32(2, K8 as u8);
            a.s_cbranch_scc1("H");
            a.label("exit");
            a.s_endpgm();
            let b = build_simple_cs([group, 1, 1], 2, a.finish());
            let (h, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let mut plan = ExchangePlan::empty(64, 32, group, false);
            plan.sites
                .insert(SiteKey::ReadFirstLane(h, rfl_i), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(plan.verify_against(&u).is_ok());
            let s2_phi = find_phi(&b.p, h, Reg::S(2));
            let adds = find_all_insts(&b.p, "s_add_u32");
            assert_eq!(adds.len(), 2);
            let add0 = b.p.blocks[adds[0].0].insts[adds[0].1].write(Reg::S(2)).unwrap();
            let add1 = b.p.blocks[adds[1].0].insts[adds[1].1].write(Reg::S(2)).unwrap();
            assert_eq!(u.vn().of(add0), u.vn().of(add1), "tail-duplicated adds must share VN");
            assert_eq!(u.use_class(s2_phi, h), Class::GroupUniform);
            assert!(u.once_wave(h));
            assert!(u.once_group(h));
            assert!(u.once_barrier(h));
            let s4 = b.p.blocks[h].insts[rfl_i].write(Reg::S(4)).unwrap();
            assert_eq!(u.use_class(s4, h), Class::WaveUniform);
        }
    }

    // ---- T6: partial 16/8-bit writes, _d16 loads, accumulators preserve PerLane ----
    #[test]
    fn t6_partial_writes_d16_loads_and_accumulators_preserve_per_lane() {
        // (a) 16-bit & 8-bit partial VALU writes into v containing PerLane v0
        for case in 0..4 {
            let mut a = Asm::new();
            a.v_mov_b32(2, 256); // v2 = v0 (PerLane)
            a.v_mov_b32(3, K1); // v3 = 1 (GroupUniform)
            let target_op = match case {
                0 => {
                    a.v_add_f16(2, K1, 3);
                    "v_add_f16"
                }
                1 => {
                    a.v_cvt_f16_f32(2, K_F1);
                    "v_cvt_f16_f32"
                }
                2 => {
                    a.v_fma_mixlo_f16(2, K_F1, K_F1, K_F1);
                    "v_fma_mixlo_f16"
                }
                _ => {
                    a.v_sat_pk_u8_i16(2, K1);
                    "v_sat_pk_u8_i16"
                }
            };
            a.v_readfirstlane_b32(4, 2);
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, target_op);
            assert!(keeps_dst(&b.p.blocks[blk].insts[idx]), "{target_op} must set keeps_dst");
            assert!(
                operands(&b.p, &b.p.blocks[blk].insts[idx]).contains(&Reg::V(2)),
                "{target_op} operands must include old dst v2"
            );
            let v2 = b.p.blocks[blk].insts[idx].write(Reg::V(2)).unwrap();
            assert_eq!(u.use_class(v2, blk), Class::PerLane, "{target_op} must preserve PerLane");
        }

        // (b) _d16 loads (buffer_load_short_d16, ds_read_u16_d16, image_load d16)
        {
            let mut a = Asm::new();
            a.v_mov_b32(2, 256); // v2 = v0 (PerLane)
            a.v_mov_b32(3, K0); // uniform LDS addr
            a.ds_read_u16_d16(2, 3);
            a.s_endpgm();
            let rsrc2 = (2 << 1) | (1 << 15);
            let b = build_cs([64, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
            let (blk, idx) = find_inst(&b.p, "ds_read_u16_d16");
            let mut plan = ExchangePlan::empty(64, 32, 64, false);
            plan.split_lds = true;
            plan.sites
                .insert(SiteKey::DsReadBlock(blk), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(plan.verify_against(&u).is_ok());
            assert!(keeps_dst(&b.p.blocks[blk].insts[idx]));
            let v2 = b.p.blocks[blk].insts[idx].write(Reg::V(2)).unwrap();
            assert_eq!(u.use_class(v2, blk), Class::PerLane);
        }
        {
            let mut a = Asm::new();
            a.s_mov_b32_lit(1, 0);
            a.s_load_dwordx4(8, 0, 0); // SRV descriptor in s[8:11]
            a.v_mov_b32(2, 256); // v2 = v0 (PerLane)
            a.buffer_load_short_d16(2, 8);
            a.s_endpgm();
            let layout = vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }];
            let used = vec![UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }];
            let b = build_cs([64, 1, 1], 2 << 1, 16, layout, used, a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, "buffer_load_short_d16");
            assert!(keeps_dst(&b.p.blocks[blk].insts[idx]));
            let v2 = b.p.blocks[blk].insts[idx].write(Reg::V(2)).unwrap();
            assert_eq!(u.use_class(v2, blk), Class::PerLane);
        }
        {
            let mut a = Asm::new();
            a.s_mov_b32_lit(1, 0);
            a.s_load_dwordx8(8, 0, 0);
            a.v_mov_b32(2, 256); // v2 = v0 (PerLane)
            a.v_mov_b32(4, K0);
            a.v_mov_b32(5, K0);
            a.image_load(2, 4, 8, true);
            a.s_endpgm();
            let layout = vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }];
            let used = vec![UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            }];
            let b = build_cs([64, 1, 1], 2 << 1, 16, layout, used, a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, "image_load");
            assert!(keeps_dst(&b.p.blocks[blk].insts[idx]));
            let v2 = b.p.blocks[blk].insts[idx].write(Reg::V(2)).unwrap();
            assert_eq!(u.use_class(v2, blk), Class::PerLane);
        }

        // (c) Accumulators writing into v2 = v0 (PerLane) with uniform sources
        for case in 0..4 {
            let mut a = Asm::new();
            a.v_mov_b32(2, 256); // v2 = v0 (PerLane)
            a.v_mov_b32(3, K_F1); // uniform
            let target_op = match case {
                0 => {
                    a.v_fmac_f32(2, K_F1, 3);
                    "v_fmac_f32"
                }
                1 => {
                    a.v_dot2c_f32_f16(2, K1, 3);
                    "v_dot2c_f32_f16"
                }
                2 => {
                    a.v_dot4c_i32_i8(2, K1, 3);
                    "v_dot4c_i32_i8"
                }
                _ => {
                    a.v_pk_fmac_f16(2, K1, 3);
                    "v_pk_fmac_f16"
                }
            };
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, target_op);
            assert!(keeps_dst(&b.p.blocks[blk].insts[idx]), "{target_op} must set keeps_dst");
            let v2 = b.p.blocks[blk].insts[idx].write(Reg::V(2)).unwrap();
            assert_eq!(u.use_class(v2, blk), Class::PerLane, "{target_op} must keep PerLane");
        }

        // Positive control: full 32-bit overwrites with uniform inputs become GroupUniform
        {
            let mut a = Asm::new();
            a.v_mov_b32(2, 256);
            a.v_pk_add_f16(2, K1, K1);
            a.v_mov_b32(4, 256);
            a.v_cvt_f32_f16(4, K1);
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (b1, i1) = find_inst(&b.p, "v_pk_add_f16");
            let (b2, i2) = find_inst(&b.p, "v_cvt_f32_f16");
            assert!(!keeps_dst(&b.p.blocks[b1].insts[i1]));
            assert!(!keeps_dst(&b.p.blocks[b2].insts[i2]));
            assert_eq!(u.use_class(b.p.blocks[b1].insts[i1].write(Reg::V(2)).unwrap(), b1), Class::GroupUniform);
            assert_eq!(u.use_class(b.p.blocks[b2].insts[i2].write(Reg::V(4)).unwrap(), b2), Class::GroupUniform);
        }
    }

    // ---- T7: ballot / v_readfirstlane in divergent loop header (once_wave=false) ----
    #[test]
    fn t7_divergent_loop_header_ballot_and_readfirstlane_not_once() {
        let mut a = Asm::new();
        a.v_mov_b32(1, K0);
        a.label("H");
        a.v_cmp_eq_u32_vop3(8, K0, 256); // s[8:9] = (0 == v0), defined in H
        a.s_bcnt1_i32_b64(4, 8);
        a.v_readfirstlane_b32(5, 0);
        a.v_add_nc_u32(1, K1, 1);
        a.v_cmp_lt_u32_vcc(256 + 1, 0); // v1 < v0 (per-lane trip count)
        a.s_cbranch_vccnz("H");
        a.s_endpgm();
        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (h, bcnt_i) = find_inst(&b.p, "s_bcnt1_i32_b64");
        let (_, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let s4 = b.p.blocks[h].insts[bcnt_i].write(Reg::S(4)).unwrap();
        let s5 = b.p.blocks[h].insts[rfl_i].write(Reg::S(5)).unwrap();
        assert!(!u.once_wave(h));
        assert!(!u.once_barrier(h));
        assert_eq!(u.use_class(s4, h), Class::PerLane);
        assert_eq!(u.use_class(s5, h), Class::PerLane);
        assert_eq!(u.branches_around(&b.st, &[h]), Some(vec![h]));
    }

    // ---- T8: tail-duplicated s_getpc_b64 latch at different PCs must NOT merge ----
    #[test]
    fn t8_tail_duplicated_getpc_latch_does_not_merge() {
        for group in [64u32, 128] {
            let mut a = Asm::new();
            a.s_mov_b32(3, K0 as u8); // preheader so entry block 0 has no preds
            a.label("H");
            a.v_readfirstlane_b32(6, 0);
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("arm2");
            // arm 1
            a.s_getpc_b64(2);
            a.s_cmp_eq_u32_lit(2, 0x100);
            a.s_cbranch_scc1("H");
            a.s_branch("exit");
            // arm 2 (different PC!)
            a.label("arm2");
            a.s_getpc_b64(2);
            a.s_cmp_eq_u32_lit(2, 0x100);
            a.s_cbranch_scc1("H");
            a.label("exit");
            a.s_endpgm();
            let b = build_simple_cs([group, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (h, _) = find_inst(&b.p, "v_readfirstlane_b32");
            let pcs = find_all_insts(&b.p, "s_getpc_b64");
            assert_eq!(pcs.len(), 2);
            let pc0 = b.p.blocks[pcs[0].0].insts[pcs[0].1].write(Reg::S(2)).unwrap();
            let pc1 = b.p.blocks[pcs[1].0].insts[pcs[1].1].write(Reg::S(2)).unwrap();
            assert_ne!(u.vn().of(pc0), u.vn().of(pc1), "s_getpc_b64 must never merge in GVN");
            assert!(!u.once_wave(h));
            assert!(!u.once_group(h));
            assert!(!u.once_barrier(h));
        }
    }

    // ---- T9: Operand::Const(251..=254) never folded as equal constants ----
    #[test]
    fn t9_special_const_251_to_254_never_folded() {
        for special in 251u8..=254 {
            let mut a = Asm::new();
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("arm2");
            // arm 1
            a.s_cmp_eq_u32(0, K0 as u8);
            a.s_mov_b32(4, special);
            a.s_branch("join");
            // arm 2
            a.label("arm2");
            a.s_cmp_eq_u32(0, K1 as u8);
            a.s_mov_b32(4, special);
            a.label("join");
            a.s_add_u32(5, 4, K1 as u8);
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let movs = find_all_insts(&b.p, "s_mov_b32");
            assert_eq!(movs.len(), 2);
            let m0 = b.p.blocks[movs[0].0].insts[movs[0].1].write(Reg::S(4)).unwrap();
            let m1 = b.p.blocks[movs[1].0].insts[movs[1].1].write(Reg::S(4)).unwrap();
            assert_ne!(u.vn().of(m0), u.vn().of(m1), "Const({special}) must not merge in GVN");
            assert_eq!(u.use_class(m0, movs[0].0), Class::PerLane, "Const({special}) must be PerLane");
            let (join_b, _) = find_inst(&b.p, "s_add_u32");
            let phi_s4 = find_phi(&b.p, join_b, Reg::S(4));
            assert_eq!(u.use_class(phi_s4, join_b), Class::PerLane);
        }
    }

    // ---- T10: M0-indexed v_movreld/movrelsd/movrelsd_2/swaprel keep old dst & PerLane M0 ----
    #[test]
    fn t10_m0_indexed_movrel_and_swaprel_keep_old_dst_and_taint_on_per_lane_m0() {
        for case in 0..4 {
            let mut a = Asm::new();
            a.v_mov_b32(4, K0); // GroupUniform
            a.v_mov_b32(5, 256); // v5 = v0 (PerLane)
            a.v_mov_b32(6, K42); // GroupUniform source
            a.v_mov_b32(7, K42); // GroupUniform (prevents uninit v7 from tainting v[6..8])
            a.s_mov_b32(M0, K0 as u8); // uniform M0 = 0
            let op = match case {
                0 => {
                    a.v_movreld_b32(4, K42);
                    "v_movreld_b32"
                }
                1 => {
                    a.v_movrelsd_b32(4, 6);
                    "v_movrelsd_b32"
                }
                2 => {
                    a.v_movrelsd_2_b32(4, 6);
                    "v_movrelsd_2_b32"
                }
                _ => {
                    a.v_swaprel_b32(4, 6);
                    "v_swaprel_b32"
                }
            };
            a.v_readfirstlane_b32(2, 5);
            a.s_endpgm();
            let b = build_cs([64, 1, 1], 2 << 1, 8, Vec::new(), Vec::new(), a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, op);
            assert!(keeps_dst(&b.p.blocks[blk].insts[idx]), "{op} must set keeps_dst");
            if case < 3 {
                let v4_after = b.p.blocks[blk].insts[idx].write(Reg::V(4)).unwrap();
                assert_eq!(
                    u.use_class(v4_after, blk),
                    Class::GroupUniform,
                    "{op} must keep uniform v4 GroupUniform (non-vacuous test)"
                );
            }
            let v5_after = b.p.blocks[blk].insts[idx].write(Reg::V(5)).unwrap();
            assert_eq!(u.use_class(v5_after, blk), Class::PerLane, "{op} must keep old PerLane v5");
        }

        // PerLane M0 taints v4..vgprs even when v4..vgprs were GroupUniform
        {
            let mut a = Asm::new();
            a.v_mov_b32(4, K0);
            a.v_mov_b32(5, K0);
            // entry M0 is uninitialized -> PerLane
            a.v_movreld_b32(4, K42);
            a.s_endpgm();
            let b = build_cs([64, 1, 1], 2 << 1, 6, Vec::new(), Vec::new(), a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, "v_movreld_b32");
            let v4_after = b.p.blocks[blk].insts[idx].write(Reg::V(4)).unwrap();
            let v5_after = b.p.blocks[blk].insts[idx].write(Reg::V(5)).unwrap();
            assert_eq!(u.use_class(v4_after, blk), Class::PerLane);
            assert_eq!(u.use_class(v5_after, blk), Class::PerLane);
        }
    }

    // ---- T11: v_cmpx produces PerLane EXEC -> guarded v_mov preserves PerLane v2 ----
    #[test]
    fn t11_v_cmpx_exec_guard_preserves_per_lane_old_dst() {
        let mut a = Asm::new();
        a.v_mov_b32(2, 256); // v2 = v0 (PerLane)
        a.v_cmpx_eq_u32(K0, 0); // exec &= (v0 == 0)
        a.v_mov_b32(2, K7); // guarded by PerLane EXEC!
        a.s_mov_b64(EXEC, K_NEG1);
        a.v_readfirstlane_b32(4, 2);
        a.s_endpgm();
        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (blk, cmpx_i) = find_inst(&b.p, "v_cmpx_eq_u32");
        let exec_lo = b.p.blocks[blk].insts[cmpx_i].write(Reg::S(EXEC)).unwrap();
        assert_eq!(u.use_class(exec_lo, blk), Class::PerLane);
        let (_, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let v2 = b.p.blocks[blk].insts[rfl_i].read(Reg::V(2)).unwrap();
        assert_eq!(u.use_class(v2, blk), Class::PerLane);
    }

    // ---- T12: temporal divergence of loop-carried counter read after divergent loop ----
    #[test]
    fn t12_divergent_loop_counter_temporal_divergence_at_exit() {
        let mut a = Asm::new();
        a.v_mov_b32(1, K0);
        a.label("H");
        a.v_add_nc_u32(1, K1, 1);
        a.v_cmp_lt_u32_vcc(256 + 1, 0); // v1 < v0 (divergent)
        a.s_cbranch_vccnz("H");
        // exit block E
        a.v_readfirstlane_b32(4, 1);
        a.s_endpgm();
        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (h, add_i) = find_inst(&b.p, "v_add_nc_u32");
        let (e, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        assert_ne!(h, e);
        let v1_next = b.p.blocks[h].insts[add_i].write(Reg::V(1)).unwrap();
        let v1_at_e = b.p.blocks[e].insts[rfl_i].read(Reg::V(1)).unwrap();
        assert_eq!(v1_next, v1_at_e);
        assert_eq!(u.use_class(v1_next, h), Class::GroupUniform);
        assert_eq!(u.use_class(v1_at_e, e), Class::PerLane);
    }

    // ---- T13: DPP16 row_shr / partial row_mask produces PerLane even on uniform src ----
    #[test]
    fn t13_dpp_produces_per_lane_on_uniform_src() {
        for (ctrl, row_mask, bound_ctrl) in [(0x111u16, 0xFu8, true), (0x000u16, 0x5u8, false)] {
            let mut a = Asm::new();
            a.v_mov_b32(1, K42);
            a.v_mov_b32(2, K0);
            a.v_mov_b32_dpp(2, 1, ctrl, row_mask, 0xF, bound_ctrl);
            a.v_readfirstlane_b32(4, 2);
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (blk, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let v2 = b.p.blocks[blk].insts[rfl_i].read(Reg::V(2)).unwrap();
            assert_eq!(u.use_class(v2, blk), Class::PerLane);
        }
    }

    // ---- T14: unexchanged v_readfirstlane inside !once branch stays PerLane after join ----
    #[test]
    fn t14_readfirstlane_inside_divergent_branch_is_per_lane_at_join() {
        for group in [64u32, 128] {
            let mut a = Asm::new();
            a.v_mov_b32(3, K0);
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccz("join");
            // divergent arm (!once)
            a.v_readfirstlane_b32(4, 0);
            a.v_mov_b32(3, 4); // v3 = s4
            a.label("join");
            a.v_readfirstlane_b32(5, 3);
            a.s_endpgm();
            let b = build_simple_cs([group, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let rfls = find_all_insts(&b.p, "v_readfirstlane_b32");
            assert_eq!(rfls.len(), 2);
            let (arm_b, rfl0) = rfls[0];
            let (join_b, rfl1) = rfls[1];
            let s4 = b.p.blocks[arm_b].insts[rfl0].write(Reg::S(4)).unwrap();
            let v3_join = b.p.blocks[join_b].insts[rfl1].read(Reg::V(3)).unwrap();
            assert!(!u.once_wave(arm_b));
            assert!(u.once_barrier(join_b));
            assert_eq!(u.use_class(s4, arm_b), Class::PerLane);
            assert_eq!(u.use_class(v3_join, join_b), Class::PerLane);
        }
    }

    // ---- T15: divergent if computing identical pure v_add_nc_u32 in both arms -> GroupUniform ----
    #[test]
    fn t15_divergent_join_of_identical_pure_ops_stays_group_uniform() {
        for group in [64u32, 128] {
            let mut a = Asm::new();
            a.v_mov_b32(4, K1); // uniform 1
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("arm2");
            // arm 1
            a.v_add_nc_u32(3, 0, 4); // s0 + v4
            a.s_branch("join");
            // arm 2
            a.label("arm2");
            a.v_add_nc_u32(3, 0, 4); // s0 + v4
            a.label("join");
            a.v_readfirstlane_b32(5, 3);
            a.s_endpgm();
            let b = build_simple_cs([group, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let adds = find_all_insts(&b.p, "v_add_nc_u32");
            assert_eq!(adds.len(), 2);
            let v3_a = b.p.blocks[adds[0].0].insts[adds[0].1].write(Reg::V(3)).unwrap();
            let v3_b = b.p.blocks[adds[1].0].insts[adds[1].1].write(Reg::V(3)).unwrap();
            assert_eq!(u.vn().of(v3_a), u.vn().of(v3_b));
            let (join_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let v3_phi = b.p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();
            let s5 = b.p.blocks[join_b].insts[rfl_i].write(Reg::S(5)).unwrap();
            assert_eq!(u.use_class(v3_phi, join_b), Class::GroupUniform);
            assert_eq!(u.use_class(s5, join_b), Class::GroupUniform);
        }
    }

    // ---- T16: v_readlane_b32 with PerLane lane index -> PerLane ----
    #[test]
    fn t16_readlane_per_lane_index_is_per_lane() {
        let mut a = Asm::new();
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        a.s_mov_b32(4, K0 as u8);
        a.s_branch("join");
        a.label("arm2");
        a.s_mov_b32(4, K1 as u8);
        a.label("join");
        a.v_readlane_b32(5, 0, 4); // s5 = readlane(v0, s4_per_lane)
        a.v_readlane_b32(6, 0, K0); // positive control: uniform lane 0 -> WaveUniform
        a.s_endpgm();
        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let rls = find_all_insts(&b.p, "v_readlane_b32");
        assert_eq!(rls.len(), 2);
        let (join_b, rl0) = rls[0];
        let mut plan = ExchangePlan::empty(64, 32, 64, false);
        plan.sites
            .insert(SiteKey::ReadLane(rls[1].0, rls[1].1), SiteMode::HalvesExchange);
        let u = analyze_with_plan(&b, &plan);
        assert!(plan.verify_against(&u).is_ok());
        let s_idx = b.p.blocks[join_b].insts[rl0].read(Reg::S(4)).unwrap();
        let s_out = b.p.blocks[join_b].insts[rl0].write(Reg::S(5)).unwrap();
        let s_uni = b.p.blocks[join_b].insts[rls[1].1].write(Reg::S(6)).unwrap();
        assert_eq!(u.use_class(s_idx, join_b), Class::PerLane);
        assert_eq!(u.use_class(s_out, join_b), Class::PerLane);
        assert_eq!(u.use_class(s_uni, join_b), Class::WaveUniform);
    }

    // ---- T17: group=128 once_group=true inside CBV branch, tgid.x branch, const scalar loop ----
    #[test]
    fn t17_multi_wave_group_uniform_control_keeps_once_group() {
        // (a) s_buffer_load_dword CBV branch
        {
            let mut a = Asm::new();
            a.s_mov_b32_lit(1, 0);
            a.s_load_dwordx4(8, 0, 0); // CBV desc in s[8:11]
            a.s_buffer_load_dword(4, 8, 0, false);
            a.s_cmp_eq_u32(4, K0 as u8);
            a.s_cbranch_scc0("skip");
            a.v_mov_b32(2, K7); // site
            a.label("skip");
            a.s_endpgm();
            let layout = vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }];
            let used = vec![UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }];
            let b = build_cs([128, 1, 1], 2 << 1, 16, layout, used, a.finish());
            let u = analyze_built(&b);
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(u.once_group(site));
            assert!(u.once_barrier(site));
        }

        // (b) tgid.x == 0 branch (GroupId(0) in s2 when user_sgprs=2, bit 7 set)
        {
            let mut a = Asm::new();
            a.s_cmp_eq_u32(2, K0 as u8);
            a.s_cbranch_scc0("skip");
            a.v_mov_b32(2, K7);
            a.label("skip");
            a.s_endpgm();
            let rsrc2 = (2 << 1) | (1 << 7); // 2 user SGPRs + tgid_x_en in s2
            let b = build_cs([128, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
            let u = analyze_built(&b);
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(u.once_group(site));
            assert!(u.once_barrier(site));
        }

        // (c) constant-count scalar loop s4 < 4
        {
            let mut a = Asm::new();
            a.s_mov_b32(4, K0 as u8);
            a.label("H");
            a.v_mov_b32(2, K7);
            a.s_add_u32(4, 4, K1 as u8);
            a.s_cmp_lt_u32(4, K4 as u8);
            a.s_cbranch_scc1("H");
            a.s_endpgm();
            let b = build_simple_cs([128, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(u.once_group(site));
            assert!(u.once_barrier(site));
        }
    }

    // ---- T18: group=128 once_group=false behind WaveUniform/PerLane branches (a..f) ----
    #[test]
    fn t18_multi_wave_non_group_uniform_branches_clear_once_group() {
        // (a) VCC / scc_some branch
        {
            let mut a = Asm::new();
            a.v_cmp_ne_u32_vcc(K0, 0);
            a.s_and_b64(4, EXEC, 106); // s[4:5] = exec & vcc; sets scc_some
            a.s_cbranch_scc0("skip");
            a.v_mov_b32(2, K7);
            a.label("skip");
            a.s_endpgm();
            let b = build_simple_cs([128, 1, 1], 2, a.finish());
            let (and_b, and_i) = find_inst(&b.p, "s_and_b64");
            let scc = b.p.blocks[and_b].insts[and_i].write(Reg::Scc).unwrap();
            let mut plan = ExchangePlan::empty(64, 32, 128, false);
            plan.sites
                .insert(SiteKey::SccWaveTest(scc), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(plan.verify_against(&u).is_ok());
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(!u.once_group(site), "T18(a): scc_some branch must clear once_group");
            assert!(!u.once_barrier(site));
        }

        // (b) exchanged v_readfirstlane_b32 v0
        {
            let mut a = Asm::new();
            a.v_readfirstlane_b32(4, 0);
            a.s_cmp_eq_u32(4, K0 as u8);
            a.s_cbranch_scc0("skip");
            a.v_mov_b32(2, K7);
            a.label("skip");
            a.s_endpgm();
            let b = build_simple_cs([128, 1, 1], 2, a.finish());
            let (rfl_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let mut plan = ExchangePlan::empty(64, 32, 128, false);
            plan.sites
                .insert(SiteKey::ReadFirstLane(rfl_b, rfl_i), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(plan.verify_against(&u).is_ok());
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(u.once_wave(site), "T18(b): readfirstlane is WaveUniform");
            assert!(!u.once_group(site), "T18(b): readfirstlane must clear once_group");
            assert!(!u.once_barrier(site));
        }

        // (c) exchanged v_readlane_b32 v1, 0 (v1 has a vector op so ir::unspill keeps it as a VGPR)
        {
            let mut a = Asm::new();
            a.v_add_nc_u32(1, K1, 0);
            a.v_readlane_b32(4, 1, K0);
            a.s_cmp_eq_u32(4, K0 as u8);
            a.s_cbranch_scc0("skip");
            a.v_mov_b32(2, K7);
            a.label("skip");
            a.s_endpgm();
            let b = build_simple_cs([128, 1, 1], 2, a.finish());
            let (rl_b, rl_i) = find_inst(&b.p, "v_readlane_b32");
            let mut plan = ExchangePlan::empty(64, 32, 128, false);
            plan.sites
                .insert(SiteKey::ReadLane(rl_b, rl_i), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(plan.verify_against(&u).is_ok());
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(u.once_wave(site));
            assert!(!u.once_group(site), "T18(c): readlane must clear once_group");
            assert!(!u.once_barrier(site));
        }

        // (d) ballot s_bcnt1_i32_b64
        {
            let mut a = Asm::new();
            a.s_bcnt1_i32_b64(4, EXEC);
            a.s_cmp_eq_u32(4, K0 as u8);
            a.s_cbranch_scc0("skip");
            a.v_mov_b32(2, K7);
            a.label("skip");
            a.s_endpgm();
            let b = build_simple_cs([128, 1, 1], 2, a.finish());
            let (bc_b, bc_i) = find_inst(&b.p, "s_bcnt1_i32_b64");
            let exec_lo = b.p.blocks[bc_b].insts[bc_i].read(Reg::S(EXEC)).unwrap();
            let mut plan = ExchangePlan::empty(64, 32, 128, false);
            plan.sites
                .insert(SiteKey::Ballot(exec_lo), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(plan.verify_against(&u).is_ok());
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(u.once_wave(site));
            assert!(!u.once_group(site), "T18(d): ballot must clear once_group");
            assert!(!u.once_barrier(site));
        }

        // (e) s_get_waveid_in_workgroup
        {
            let mut a = Asm::new();
            a.s_get_waveid_in_workgroup(4);
            a.s_cmp_eq_u32(4, K0 as u8);
            a.s_cbranch_scc0("skip");
            a.v_mov_b32(2, K7);
            a.label("skip");
            a.s_endpgm();
            let b = build_simple_cs([128, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(u.once_wave(site));
            assert!(!u.once_group(site), "T18(e): waveid must clear once_group");
            assert!(!u.once_barrier(site));
        }

        // (f) s_memtime
        {
            let mut a = Asm::new();
            a.s_memtime(4);
            a.s_cmp_eq_u32(4, K0 as u8);
            a.s_cbranch_scc0("skip");
            a.v_mov_b32(2, K7);
            a.label("skip");
            a.s_endpgm();
            let b = build_simple_cs([128, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (site, _) = find_inst(&b.p, "v_mov_b32");
            assert!(!u.once_wave(site), "T18(f): s_memtime is PerLane");
            assert!(!u.once_group(site), "T18(f): s_memtime must clear once_group");
            assert!(!u.once_barrier(site));
        }
    }

    // ---- Extra E1: Exit::Indirect returns None ----
    #[test]
    fn e1_indirect_exit_returns_none() {
        let mut a = Asm::new();
        a.s_setpc_b64(0);
        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let ctx = Context {
            io: Some(&b.io),
            threads: Some([64, 1, 1]),
            native: Some(&b.native),
            res: Some(&b.res),
            own_bits: None,
            local: false,
        };
        let plan = ExchangePlan::empty(64, 32, 64, false);
        assert!(Uniformity::analyze(&b.p, &b.st, 64, &ctx, &plan).is_none());
    }

    // ---- Extra E2: v_cmp pair s[8:9] with s_mov_b32 s9 overwritten is NOT a lane-mask pair ----
    #[test]
    fn e2_mask_pair_overwritten_high_half_is_not_mask_pair() {
        // Case A: used in v_cndmask_b32 after s9 overwritten
        {
            let mut a = Asm::new();
            a.v_mov_b32(1, K1);
            a.v_cmp_eq_u32_vop3(8, 0, 0); // s[8:9] = (s0 == s0), uniform compare
            a.s_mov_b32(9, 0); // overwrite s9!
            a.v_cndmask_b32_vop3(2, K1, K7, 8); // reads corrupted s[8:9]
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (blk, cnd_i) = find_inst(&b.p, "v_cndmask_b32");
            let cnd = &b.p.blocks[blk].insts[cnd_i];
            let lo = cnd.read(Reg::S(8)).unwrap();
            let hi = cnd.read(Reg::S(9)).unwrap();
            assert!(!is_mask_pair(&b.st, true, lo, Some(hi)));
            let v2 = cnd.write(Reg::V(2)).unwrap();
            assert_eq!(u.use_class(v2, blk), Class::PerLane);
        }

        // Case B: NOT used in v_cndmask/structure, copied via s_mov_b64 after s9 overwritten
        {
            let mut a = Asm::new();
            a.v_cmp_eq_u32_vop3(8, 0, 0); // s[8:9] = (s0 == s0)
            a.s_mov_b32(9, 0); // overwrite s9!
            a.s_mov_b64(10, 8); // reads (lo_from_vcmp, hi_from_smov)
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let (blk, mov_i) = find_inst(&b.p, "s_mov_b64");
            let mov = &b.p.blocks[blk].insts[mov_i];
            let lo = mov.read(Reg::S(8)).unwrap();
            let hi = mov.read(Reg::S(9)).unwrap();
            assert!(!is_mask_pair(&b.st, true, lo, Some(hi)));
            let mut plan = ExchangePlan::empty(64, 32, 64, false);
            plan.sites
                .insert(SiteKey::Ballot(lo), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(plan.verify_against(&u).is_ok());
            let s10 = mov.write(Reg::S(10)).unwrap();
            assert_ne!(u.use_class(s10, blk), Class::GroupUniform);
        }
    }

    // ---- Extra E3: Phi mixing a mask with a plain 64-bit scalar is PerLane ----
    #[test]
    fn e3_phi_mixing_mask_with_plain_64bit_scalar_is_per_lane() {
        // Case A: joined s[8:9] used in v_cndmask_b32 (tracked in st.phi_masks with Atom::Opaque)
        {
            let mut a = Asm::new();
            a.s_cmp_eq_u32(0, K0 as u8);
            a.s_cbranch_scc0("plain_arm");
            a.v_cmp_eq_u32_vop3(8, 0, 0); // lane mask
            a.s_branch("join");
            a.label("plain_arm");
            a.s_mov_b64(8, 0); // plain 64-bit scalar s[0:1]
            a.label("join");
            a.v_cndmask_b32_vop3(2, K1, K7, 8);
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (join_b, cnd_i) = find_inst(&b.p, "v_cndmask_b32");
            let phi_lo = find_phi(&b.p, join_b, Reg::S(8));
            let phi_hi = find_phi(&b.p, join_b, Reg::S(9));
            let v2 = b.p.blocks[join_b].insts[cnd_i].write(Reg::V(2)).unwrap();
            assert_eq!(u.use_class(phi_lo, join_b), Class::PerLane);
            assert_eq!(u.use_class(phi_hi, join_b), Class::PerLane);
            assert_eq!(u.use_class(v2, join_b), Class::PerLane);
        }

        // Case B: joined s[8:9] NOT used as mask in structure.rs (only read by s_add_u32)
        {
            let mut a = Asm::new();
            a.s_cmp_eq_u32(0, K0 as u8);
            a.s_cbranch_scc0("plain_arm");
            a.v_cmp_eq_u32_vop3(8, 0, 0); // lane mask
            a.s_branch("join");
            a.label("plain_arm");
            a.s_mov_b64(8, 0); // plain 64-bit scalar s[0:1]
            a.label("join");
            a.s_add_u32(10, 8, K1 as u8);
            a.s_add_u32(11, 9, K1 as u8);
            a.s_endpgm();
            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let adds = find_all_insts(&b.p, "s_add_u32");
            let join_b = adds[0].0;
            let phi_lo = find_phi(&b.p, join_b, Reg::S(8));
            let phi_hi = find_phi(&b.p, join_b, Reg::S(9));
            assert_eq!(u.use_class(phi_lo, join_b), Class::PerLane);
            assert_eq!(u.use_class(phi_hi, join_b), Class::PerLane);
        }
    }

    // ---- Extra E4: 30-loop chain monotonicity & fast termination ----
    #[test]
    fn e4_thirty_loop_chain_terminates_quickly() {
        let mut a = Asm::new();
        a.s_mov_b32(4, K0 as u8);
        a.v_mov_b32(2, K0);
        for k in 0..30 {
            let lbl = format!("L{k}");
            a.label(&lbl);
            a.s_add_u32(4, 4, K1 as u8);
            a.v_add_nc_u32(2, K1, 2);
            if k < 29 {
                a.s_cmp_lt_u32(4, K4 as u8);
                a.s_cbranch_scc1(&lbl);
            } else {
                // Final loop is divergent to exercise cross-loop propagation
                a.v_cmp_lt_u32_vcc(256 + 2, 0);
                a.s_cbranch_vccnz(&lbl);
            }
        }
        a.v_readfirstlane_b32(5, 2);
        a.s_endpgm();
        let b = build_simple_cs([128, 1, 1], 2, a.finish());
        let start = Instant::now();
        let u = analyze_built(&b);
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_millis() < 500,
            "30-loop chain must finish quickly, took {elapsed:?}"
        );
        let (exit_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let v2_after = b.p.blocks[exit_b].insts[rfl_i].read(Reg::V(2)).unwrap();
        assert_eq!(u.use_class(v2_after, exit_b), Class::PerLane);
        assert!(u.once_group(0));
        assert!(u.once_group(exit_b));
    }

    // ---- Extra E5: FP mode epoch in GVN ----
    #[test]
    fn e5_fp_mode_epoch_prevents_gvn_merge_across_round_mode() {
        let mut a = Asm::new();
        a.v_mov_b32(4, K_F1);
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        a.v_add_f32(3, 0, 4);
        a.s_branch("join");
        a.label("arm2");
        a.s_round_mode(1);
        a.v_add_f32(3, 0, 4);
        a.label("join");
        a.v_readfirstlane_b32(5, 3);
        a.s_endpgm();
        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let adds = find_all_insts(&b.p, "v_add_f32");
        assert_eq!(adds.len(), 2);
        let v3_a = b.p.blocks[adds[0].0].insts[adds[0].1].write(Reg::V(3)).unwrap();
        let v3_b = b.p.blocks[adds[1].0].insts[adds[1].1].write(Reg::V(3)).unwrap();
        assert_ne!(u.vn().of(v3_a), u.vn().of(v3_b), "s_round_mode must split FP GVN epoch");
        let (join_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let v3_phi = b.p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();
        assert_eq!(u.use_class(v3_phi, join_b), Class::PerLane);
    }

    // ---- Extra E6: SMEM / Buffer UAV and GLC rules ----
    #[test]
    fn e6_uav_and_glc_loads_are_per_lane_while_srv_is_group_uniform() {
        let mut a = Asm::new();
        a.s_mov_b32_lit(1, 0);
        a.s_mov_b32_lit(3, 0);
        a.s_load_dwordx4(8, 0, 0); // SRV in s[8:11]
        a.s_load_dwordx4(12, 2, 0); // UAV in s[12:15]
        a.s_buffer_load_dword(16, 8, 0, false); // SRV non-glc -> GroupUniform
        a.s_buffer_load_dword(17, 8, 0, true); // SRV glc -> PerLane
        a.s_buffer_load_dword(18, 12, 0, false); // UAV non-glc -> PerLane
        a.buffer_load_dword(2, 8, false); // SRV non-glc -> GroupUniform
        a.buffer_load_dword(3, 12, false); // UAV non-glc -> PerLane
        a.s_endpgm();
        let layout = vec![
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 2,
                slot: 1,
            },
        ];
        let used = vec![
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            },
            UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 2,
                slot: 1,
            },
        ];
        let b = build_cs([64, 1, 1], 4 << 1, 16, layout, used, a.finish());
        let u = analyze_built(&b);
        let sbufs = find_all_insts(&b.p, "s_buffer_load_dword");
        assert_eq!(sbufs.len(), 3);
        assert_eq!(u.use_class(b.p.blocks[0].insts[sbufs[0].1].write(Reg::S(16)).unwrap(), 0), Class::GroupUniform);
        assert_eq!(u.use_class(b.p.blocks[0].insts[sbufs[1].1].write(Reg::S(17)).unwrap(), 0), Class::PerLane);
        assert_eq!(u.use_class(b.p.blocks[0].insts[sbufs[2].1].write(Reg::S(18)).unwrap(), 0), Class::PerLane);
        let vbufs = find_all_insts(&b.p, "buffer_load_dword");
        assert_eq!(vbufs.len(), 2);
        assert_eq!(u.use_class(b.p.blocks[0].insts[vbufs[0].1].write(Reg::V(2)).unwrap(), 0), Class::GroupUniform);
        assert_eq!(u.use_class(b.p.blocks[0].insts[vbufs[1].1].write(Reg::V(3)).unwrap(), 0), Class::PerLane);
    }

    // ---- Extra E7: branches_around returns None for unwidenable PerLane scalar branch ----
    #[test]
    fn e7_branches_around_unwidenable_scalar_branch_returns_none() {
        let mut a = Asm::new();
        a.s_memtime(4);
        a.s_cmp_eq_u32(4, K0 as u8);
        a.s_cbranch_scc0("skip");
        a.v_readfirstlane_b32(6, 0);
        a.label("skip");
        a.s_endpgm();
        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (site, _) = find_inst(&b.p, "v_readfirstlane_b32");
        assert!(!u.once_wave(site));
        assert_eq!(u.branches_around(&b.st, &[site]), None);
    }

    // ---- Extra E8: BLAKE3 DXIL byte-identity proof against dev/fps 824db8a (w32 & w64) ----
    #[test]
    fn e8_shadow_lowering_dxil_blake3_matches_dev_fps_824db8a() {
        use super::super::container::SigElement;
        use super::super::lower::{Parts, lower};

        const LINEAR_CMP_SAMPLER: [u32; 4] = [0x0000_3092, 0x00c0_0000, 0x1850_0000, 0];

        let push_s_mov_lit = |code: &mut Vec<u8>, sdst: u8, lit: u32| {
            let w0 = (0x17D_u32 << 23) | (u32::from(sdst) << 16) | (0x003 << 8) | 0xFF;
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&lit.to_le_bytes());
        };
        let push_s_load_dwordx8 = |code: &mut Vec<u8>, sdst: u8, sbase: u8, offset: u32| {
            let w0 = (0x3D_u32 << 26)
                | (0x003 << 18)
                | (u32::from(sdst) << 6)
                | u32::from(sbase >> 1);
            let w1 = (0x7D_u32 << 25) | (offset & 0x001F_FFFF);
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&w1.to_le_bytes());
        };
        let push_v_mov_lit = |code: &mut Vec<u8>, vdst: u8, lit: u32| {
            let w0 = (0x3F_u32 << 25) | (u32::from(vdst) << 17) | (0x001 << 9) | 0xFF;
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&lit.to_le_bytes());
        };
        let push_mimg = |code: &mut Vec<u8>,
                         opcode: u16,
                         vdata: u8,
                         vaddr: u8,
                         srsrc: u8,
                         ssamp: u8,
                         dmask: u8,
                         dim: u8,
                         a16: bool| {
            let w0 = (0x3C_u32 << 26)
                | (u32::from(opcode & 0x7F) << 18)
                | (u32::from(dmask & 0xF) << 8)
                | (u32::from(dim & 7) << 3)
                | u32::from((opcode >> 7) & 1);
            let w1 = u32::from(vaddr)
                | (u32::from(vdata) << 8)
                | (u32::from(srsrc >> 2) << 16)
                | (u32::from(ssamp >> 2) << 21)
                | (u32::from(a16) << 30);
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&w1.to_le_bytes());
        };
        let push_exp_mrt0 = |code: &mut Vec<u8>, v0: u8, v1: u8, v2: u8, v3: u8| {
            let w0 = (0x3E_u32 << 26) | (1 << 11) | 0xF;
            let w1 = u32::from(v0)
                | (u32::from(v1) << 8)
                | (u32::from(v2) << 16)
                | (u32::from(v3) << 24);
            code.extend_from_slice(&w0.to_le_bytes());
            code.extend_from_slice(&w1.to_le_bytes());
        };
        let push_s_endpgm = |code: &mut Vec<u8>| {
            let w0 = (0x17F_u32 << 23) | (1 << 16);
            code.extend_from_slice(&w0.to_le_bytes());
        };

        let lower_case = |stage: HwStage, wave64: bool, body: &dyn Fn(&mut Vec<u8>)| -> String {
            let mut code = Vec::new();
            push_s_mov_lit(&mut code, 1, 0);
            push_s_load_dwordx8(&mut code, 8, 0, 0);
            for (i, &w) in LINEAR_CMP_SAMPLER.iter().enumerate() {
                push_s_mov_lit(&mut code, 16 + i as u8, w);
            }
            body(&mut code);
            push_s_endpgm(&mut code);

            let (io_stage, outputs, mut layout, mut used) = match stage {
                HwStage::Ps => (
                    StageIo::Ps {
                        inputs: Vec::new(),
                        input_addr: 0,
                        db_shader_control: 0,
                        patches: Vec::new(),
                    },
                    vec![SigElement {
                        name: "SV_Target".into(),
                        index: 0,
                        kind: 16,
                        comp: 9,
                        interp: 0,
                        row: Some(0),
                        col: 0,
                        cols: 4,
                        usage: 0,
                        half: false,
                    }],
                    Vec::new(),
                    Vec::new(),
                ),
                HwStage::Cs => (
                    StageIo::Cs(ComputeIo {
                        rsrc2: (3 << 1),
                        threads: [8, 8, 1],
                    }),
                    Vec::new(),
                    vec![RootParam {
                        root: RootType::Table,
                        table_offset_dwords: 0,
                        sgprs: 1,
                        base_register: 0,
                        user_data: 2,
                        slot: 1,
                    }],
                    vec![UsedResource {
                        kind: ResourceType::Uav,
                        root: RootType::Table,
                        table_offset_dwords: 0,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 8,
                        user_data: 2,
                        slot: 1,
                    }],
                ),
                _ => unreachable!(),
            };
            layout.insert(
                0,
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
            );
            used.insert(
                0,
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 8,
                    user_data: 0,
                    slot: 0,
                },
            );
            let native = NativeProgram {
                stage,
                wave64,
                vgprs: 32,
                layout,
                used,
                io: io_stage,
                code,
            };
            let p = crate::spill::build(&native).expect("ir build");
            let st = crate::structure::structure(&p).expect("structure");
            let io = crate::io::raise(&p, &native).expect("io raise");
            let res =
                crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
            let parts = Parts {
                native: &native,
                p: &p,
                st: &st,
                io: &io,
                res: &res,
                inputs: Vec::new(),
                outputs,
                prims: Vec::new(),
                mesh_stride: 0,
            };
            let lowered = lower(&parts).expect("lower");
            blake3::hash(&lowered.dxil).to_hex().to_string()
        };

        let off_1_neg1 = 1u32 | ((0x3Fu32) << 8);
        let off_2_neg3 = 2u32 | (((-3i32 as u32) & 0x3F) << 8);
        let packed_uv = 0x3400u32 | (0x3A00u32 << 16);

        type Case<'a> = (&'a str, HwStage, &'a str, &'a str, Box<dyn Fn(&mut Vec<u8>) + 'a>);
        let cases: Vec<Case<'_>> = vec![
            (
                "ps_gather4_c_lz",
                HwStage::Ps,
                "ec3482cf1287ab575f82b819b3a3940a18004f68cda85c19623f183f8620be4f",
                "ec3482cf1287ab575f82b819b3a3940a18004f68cda85c19623f183f8620be4f",
                Box::new(|code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
            ),
            (
                "ps_gather4_c_lz_o",
                HwStage::Ps,
                "7e73d0741442fcea50afa676dba6ad35af577f3fb50c2eb8622b16e27c88bda0",
                "7e73d0741442fcea50afa676dba6ad35af577f3fb50c2eb8622b16e27c88bda0",
                Box::new(move |code| {
                    push_v_mov_lit(code, 0, off_1_neg1);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x05f, 10, 0, 8, 16, 0x4, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
            ),
            (
                "ps_gather4_c_lz_2d_array",
                HwStage::Ps,
                "5dcd6741dc776c595d1950f11d5fa34ce75e94b3e329b9f96db88bb070eca67e",
                "5dcd6741dc776c595d1950f11d5fa34ce75e94b3e329b9f96db88bb070eca67e",
                Box::new(|code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 1.0f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 5, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
            ),
            (
                "ps_gather4_c_lz_cube",
                HwStage::Ps,
                "93f260c53c743df0325bcd523b5089ee8ab57d766bbcfdd30c15d711c0104cd6",
                "93f260c53c743df0325bcd523b5089ee8ab57d766bbcfdd30c15d711c0104cd6",
                Box::new(|code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 1.5f32.to_bits());
                    push_v_mov_lit(code, 2, 1.5f32.to_bits());
                    push_v_mov_lit(code, 3, 0.0f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 3, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
            ),
            (
                "cs_gather4_c_lz_o_dyn",
                HwStage::Cs,
                "dbe9314fade20d57eac5766415caa3f5c6abc8686fbfb55568e3f56f267fd1a4",
                "dbe9314fade20d57eac5766415caa3f5c6abc8686fbfb55568e3f56f267fd1a4",
                Box::new(|code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x05f, 10, 0, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                }),
            ),
            (
                "ps_sample_c_lz_o",
                HwStage::Ps,
                "8426b2e0b9c29d8a6a8123550fc01971e301ef498a3640406583d137d4abb324",
                "8426b2e0b9c29d8a6a8123550fc01971e301ef498a3640406583d137d4abb324",
                Box::new(move |code| {
                    push_v_mov_lit(code, 0, off_1_neg1);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x03f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
            ),
            (
                "ps_sample_c_cl_o",
                HwStage::Ps,
                "2e6c464f84ccaa3b5cfa6c0e748c338e5df439c0de1b073b9bd8795006af160d",
                "2e6c464f84ccaa3b5cfa6c0e748c338e5df439c0de1b073b9bd8795006af160d",
                Box::new(move |code| {
                    push_v_mov_lit(code, 0, off_1_neg1);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 4, 1.25f32.to_bits());
                    push_mimg(code, 0x039, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
            ),
            (
                "ps_sample_c_lz_o_wide",
                HwStage::Ps,
                "655d8c12132a67c14403173264fbd2674efeace307bcb917fefdc122bd5095d8",
                "655d8c12132a67c14403173264fbd2674efeace307bcb917fefdc122bd5095d8",
                Box::new(|code| {
                    push_v_mov_lit(code, 0, 12u32);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x03f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
            ),
            (
                "ps_sample_c_o",
                HwStage::Ps,
                "3ab88bb1db40ed44efa04fe3ac738787c5f82b1dc6537d143cd61582716e27e0",
                "3ab88bb1db40ed44efa04fe3ac738787c5f82b1dc6537d143cd61582716e27e0",
                Box::new(move |code| {
                    push_v_mov_lit(code, 0, off_2_neg3);
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_mimg(code, 0x038, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
            ),
            (
                "ps_sample_c_l_o",
                HwStage::Ps,
                "ac58ed593d3b7ddaf39ca387f1c7e8f07e4b5345363d8fb91a5995dba70cf217",
                "ac58ed593d3b7ddaf39ca387f1c7e8f07e4b5345363d8fb91a5995dba70cf217",
                Box::new(move |code| {
                    push_v_mov_lit(code, 0, off_2_neg3);
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_v_mov_lit(code, 4, 2.0f32.to_bits());
                    push_mimg(code, 0x03c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
            ),
            (
                "ps_sample_c_l_o_wide",
                HwStage::Ps,
                "9fa003b186be9fc86deb151564d838c2984c5c4c6309e8d67c29e7bc9a60fb4e",
                "9fa003b186be9fc86deb151564d838c2984c5c4c6309e8d67c29e7bc9a60fb4e",
                Box::new(|code| {
                    push_v_mov_lit(code, 0, 12u32);
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_v_mov_lit(code, 4, 2.0f32.to_bits());
                    push_mimg(code, 0x03c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
            ),
            (
                "cs_sample_c_and_gather4_c",
                HwStage::Cs,
                "1141eff376c09ef4d79cb398af3a78f1aae5963f9e3918207a857f6058e69fe5",
                "1141eff376c09ef4d79cb398af3a78f1aae5963f9e3918207a857f6058e69fe5",
                Box::new(|code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 4, 0.0f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x028, 10, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x02c, 11, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x048, 12, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                    push_mimg(code, 0x008, 12, 20, 20, 0, 0xF, 1, false);
                }),
            ),
            (
                "ps_gather4_c_l",
                HwStage::Ps,
                "81fdcb56031fbf4499b6442389f0f0accc47c1f5eb93d061d3e47c28bf4b91eb",
                "81fdcb56031fbf4499b6442389f0f0accc47c1f5eb93d061d3e47c28bf4b91eb",
                Box::new(|code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 1.0f32.to_bits());
                    push_mimg(code, 0x04c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
            ),
            (
                "ps_sample_c_lz_dmask2",
                HwStage::Ps,
                "61c555001652aff94ba2e3f72a1c58bc86248bd95ac6a6b69ea9358fc03aa468",
                "61c555001652aff94ba2e3f72a1c58bc86248bd95ac6a6b69ea9358fc03aa468",
                Box::new(|code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_mimg(code, 0x02f, 10, 0, 8, 16, 0x2, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
            ),
            (
                "ps_sample_c_lz_a16_multi",
                HwStage::Ps,
                "acea7022570a81eb22995d850048a7cd0e6385fddbf68be38892d6cd378bc81b",
                "acea7022570a81eb22995d850048a7cd0e6385fddbf68be38892d6cd378bc81b",
                Box::new(move |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, packed_uv);
                    push_mimg(code, 0x02f, 10, 0, 8, 16, 0x3, 1, true);
                    push_exp_mrt0(code, 10, 11, 10, 11);
                }),
            ),
            (
                "cs_sample_cl_o",
                HwStage::Cs,
                "5650603dd9ea6b14d92e16bf8851f59c326b4f0f431491026508079f207373c1",
                "fea55c5c6d5139759938f18db805d8a66d596fff8849fc177e4ba488ad27f8af",
                Box::new(move |code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 0, off_1_neg1);
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 0.5f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x031, 10, 0, 8, 16, 0xF, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                }),
            ),
        ];

        for (name, stage, exp_w32, exp_w64, body) in &cases {
            let got_w32 = lower_case(*stage, false, body.as_ref());
            let got_w64 = lower_case(*stage, true, body.as_ref());
            assert_eq!(got_w32, *exp_w32, "{name} w32 DXIL digest diverged from dev/fps 824db8a");
            assert_eq!(got_w64, *exp_w64, "{name} w64 DXIL digest diverged from dev/fps 824db8a");
        }
    }

    // ---- Round-1 Review Breaker Tests ----

    #[test]
    fn review_break_1_phi_ctrl_skips_branch_when_join_in_region() {
        let mut a = Asm::new();
        // B0: divergent branch on v0 & 1 -> arm1 | arm2
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        // arm1: side-exit s_endpgm on v0 & 2, else v3 = 1 -> join
        a.v_and_b32(2, K2, 0);
        a.v_cmp_ne_u32_vcc(K0, 2);
        a.s_cbranch_vccnz("early_end");
        a.v_mov_b32(3, K1);
        a.s_branch("join");
        a.label("early_end");
        a.s_endpgm();
        // arm2: v3 = 7 -> join
        a.label("arm2");
        a.v_mov_b32(3, K7);
        // join: v_readfirstlane_b32 s4, v3
        a.label("join");
        a.v_readfirstlane_b32(4, 3);
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (join_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let v3 = b.p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();
        assert_eq!(
            u.use_class(v3, join_b),
            Class::PerLane,
            "v3 joined from distinct arms of divergent B0 must be PerLane even when join is in R(B0)"
        );
    }

    #[test]
    fn review_break_1b_phi_ctrl_loop_header_entry_when_header_in_region() {
        let mut a = Asm::new();
        // B0: divergent branch on v0 & 1 -> arm1 | arm2
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        // arm1: side-exit s_endpgm on v0 & 2, else v3 = 1 -> H
        a.v_and_b32(2, K2, 0);
        a.v_cmp_ne_u32_vcc(K0, 2);
        a.s_cbranch_vccnz("early_end");
        a.v_mov_b32(3, K1);
        a.s_branch("H");
        a.label("early_end");
        a.s_endpgm();
        // arm2: v3 = 7 -> H
        a.label("arm2");
        a.v_mov_b32(3, K7);
        // Loop header H: counter s5 = 0..4, reads v3
        a.label("H");
        a.v_readfirstlane_b32(4, 3);
        a.s_add_u32(5, 5, K1 as u8);
        a.s_cmp_lt_u32(5, K4 as u8);
        a.s_cbranch_scc1("H");
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (h, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let v3 = b.p.blocks[h].insts[rfl_i].read(Reg::V(3)).unwrap();
        assert_eq!(
            u.use_class(v3, h),
            Class::PerLane,
            "loop-header entry phi for v3 must be PerLane even when H is in R(B0)"
        );
    }

    #[test]
    fn review_break_2a_gvn_collides_64bit_const_neg1_and_literal_u32max_in_loop() {
        let mut a = Asm::new();
        a.s_mov_b32(3, K0 as u8); // preheader
        a.label("H");
        a.v_readfirstlane_b32(6, 0);
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        // arm 1: s_cmp_eq_u64 s[0:1], -1 (sign-extended to u64::MAX)
        a.s_cmp_eq_u64(0, K_NEG1);
        a.s_cbranch_scc1("H");
        a.s_branch("exit");
        // arm 2: s_cmp_eq_u64 s[0:1], 0xFFFF_FFFF (zero-extended to 0x0000_0000_FFFF_FFFF)
        a.label("arm2");
        a.s_cmp_eq_u64_lit(0, 0xFFFF_FFFF);
        a.s_cbranch_scc1("H");
        a.label("exit");
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (h, _) = find_inst(&b.p, "v_readfirstlane_b32");
        assert!(
            !u.once_wave(h),
            "s_cmp_eq_u64 with Const(-1) and Literal(0xFFFF_FFFF) must not merge in GVN"
        );
    }

    #[test]
    fn review_break_2b_gvn_collides_64bit_and_const_neg1_and_literal_u32max() {
        let mut a = Asm::new();
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        // arm 1: s_and_b64 s[4:5], s[0:1], -1 -> s5 = s1 & 0xFFFF_FFFF = s1
        a.s_and_b64(4, 0, K_NEG1);
        a.s_branch("join");
        // arm 2: s_and_b64 s[4:5], s[0:1], 0xFFFF_FFFF -> s5 = s1 & 0 = 0
        a.label("arm2");
        a.s_and_b64_lit(4, 0, 0xFFFF_FFFF);
        a.label("join");
        a.s_add_u32(6, 5, K1 as u8);
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (join_b, add_i) = find_inst(&b.p, "s_add_u32");
        let s5 = b.p.blocks[join_b].insts[add_i].read(Reg::S(5)).unwrap();
        assert_eq!(
            u.use_class(s5, join_b),
            Class::PerLane,
            "s5 from s_and_b64(-1) vs s_and_b64(0xFFFF_FFFF) must be PerLane"
        );
    }

    #[test]
    fn review_break_2c_gvn_collides_f16_inline_const_and_literal() {
        let mut a = Asm::new();
        a.v_mov_b32(4, K0);
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        // arm 1: v_pk_add_f16 v3, v4, 1.0 (Const(242) -> 0x3C00 f16)
        a.v_pk_add_f16(3, 256 + 4, K_F1);
        a.s_branch("join");
        // arm 2: v_pk_add_f16 v3, v4, Literal(0x3F80_0000) (low 16 bits = 0x0000 f16!)
        a.label("arm2");
        a.v_pk_add_f16_lit(3, 256 + 4, 1.0f32.to_bits());
        a.label("join");
        a.v_readfirstlane_b32(5, 3);
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let (join_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let v3 = b.p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();
        assert_eq!(
            u.use_class(v3, join_b),
            Class::PerLane,
            "v_pk_add_f16 with inline f16 Const(242) vs Literal(0x3F80_0000) must not merge"
        );
    }

    #[test]
    fn review_break_3a_wide_branch_in_local_mode_is_per_lane() {
        let mut a = Asm::new();
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        a.v_mov_b32(3, K1);
        a.s_branch("join");
        a.label("arm2");
        a.v_mov_b32(3, K7);
        a.label("join");
        a.v_readfirstlane_b32(4, 3);
        a.s_endpgm();

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1,
                threads: [64, 1, 1],
            }),
            code: a.finish(),
        };
        let p = crate::spill::build(&native).expect("ir build");
        let wide: HashSet<usize> = [0usize].into_iter().collect();
        let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
        assert!(st.wide.contains(&0));
        let io = crate::io::raise(&p, &native).expect("io raise");
        let res =
            crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
        let ctx = Context {
            io: Some(&io),
            threads: Some([64, 1, 1]),
            native: Some(&native),
            res: Some(&res),
            own_bits: None,
            local: true,
        };
        let plan = ExchangePlan::empty(64, 32, 64, true);
        let u = Uniformity::analyze(&p, &st, 64, &ctx, &plan).expect("analyze");
        assert!(plan.verify_against(&u).is_ok());
        let (join_b, rfl_i) = find_inst(&p, "v_readfirstlane_b32");
        let v3 = p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();
        assert_eq!(
            u.use_class(v3, join_b),
            Class::PerLane,
            "st.wide branch in local=true mode does not exchange halves and must be PerLane"
        );
        let movs = find_all_insts(&p, "v_mov_b32");
        assert!(
            !u.once_wave(movs[0].0),
            "arm inside st.wide branch must not be once_wave when local=true"
        );
    }

    #[test]
    fn review_break_3b_wide_per_lane_tail_duplicated_latch_falsely_merges_in_stay() {
        let mut a = Asm::new();
        a.s_mov_b32(3, K0 as u8); // preheader
        a.label("H");
        a.v_readfirstlane_b32(6, 0);
        // Divergent split: even lanes -> arm1, odd lanes -> arm2
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        // arm1 (even lanes): widened per-lane latch on (v0 == 0) -> true for lane 0
        a.v_cmp_eq_u32_vcc(K0, 0);
        a.s_cbranch_vccnz("H");
        a.s_branch("exit");
        // arm2 (odd lanes): identical widened per-lane latch on (v0 == 0) -> false for all odd lanes
        a.label("arm2");
        a.v_cmp_eq_u32_vcc(K0, 0);
        a.s_cbranch_vccnz("H");
        a.label("exit");
        a.s_endpgm();

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1,
                threads: [64, 1, 1],
            }),
            code: a.finish(),
        };
        let p = crate::spill::build(&native).expect("ir build");
        let cmps = find_all_insts(&p, "v_cmp_eq_u32");
        assert_eq!(cmps.len(), 2);
        let wide: HashSet<usize> = [cmps[0].0, cmps[1].0].into_iter().collect();
        let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
        let io = crate::io::raise(&p, &native).expect("io raise");
        let res =
            crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
        let ctx = Context {
            io: Some(&io),
            threads: Some([64, 1, 1]),
            native: Some(&native),
            res: Some(&res),
            own_bits: None,
            local: false,
        };
        let plan = ExchangePlan::empty(64, 32, 64, false);
        let u = Uniformity::analyze(&p, &st, 64, &ctx, &plan).expect("analyze");
        assert!(plan.verify_against(&u).is_ok());
        let (h, _) = find_inst(&p, "v_readfirstlane_b32");
        assert!(
            !u.once_wave(h),
            "tail-duplicated widened per-lane latches evaluate waveAnyTrue on disjoint active sets and must not merge in Stay"
        );
    }

    #[test]
    fn review_break_4a_smem_load_from_writable_memory_classified_group_uniform() {
        let mut a = Asm::new();
        // s[0:1] are user-data SGPRs (not in root layout -> resource::track marks address MEMORY)
        a.s_load_dword(4, 0, 0);
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let (blk, idx) = find_inst(&b.p, "s_load_dword");
        assert!(
            b.res
                .scalar
                .iter()
                .any(|&(site, addr)| site == (blk, idx) && addr.param == MEMORY),
            "test setup must record s_load_dword with param == MEMORY"
        );
        let u = analyze_built(&b);
        let s4 = b.p.blocks[blk].insts[idx].write(Reg::S(4)).unwrap();
        assert_eq!(
            u.use_class(s4, blk),
            Class::PerLane,
            "s_load_dword from writable MEMORY UAV must be PerLane"
        );
    }

    #[test]
    fn review_break_4b_phi_descriptor_mixing_srv_and_unknown_bypasses_uav_guard() {
        let mut a = Asm::new();
        a.s_mov_b32_lit(1, 0);
        a.s_mov_b32_lit(3, 0);
        a.s_mov_b32_lit(5, 0);
        // Write to UAV so has_uav_writes == true
        a.s_load_dwordx4(12, 4, 0); // UAV descriptor in s[12:15]
        a.v_mov_b32(1, K0);
        a.buffer_store_dword(1, 12);
        // Uniform branch choosing between SRV table descriptor (arm 1) and ResourceHeap descriptor (arm 2, unknown kind)
        a.s_cmp_eq_u32(6, K0 as u8);
        a.s_cbranch_scc0("heap_arm");
        a.s_load_dwordx4(8, 0, 0); // SRV table
        a.s_branch("join");
        a.label("heap_arm");
        a.s_load_dwordx4(8, 2, 0); // ResourceHeap (used_kind == None)
        a.label("join");
        a.buffer_load_dword(2, 8, false);
        a.s_endpgm();

        let layout = vec![
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::ResourceHeap,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 2,
                slot: 1,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 2,
            },
        ];
        let used = vec![
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            },
            UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 2,
            },
        ];
        let b = build_cs([64, 1, 1], 7 << 1, 16, layout, used, a.finish());
        let (blk, idx) = find_inst(&b.p, "buffer_load_dword");
        assert!(
            b.res
                .descriptors
                .iter()
                .any(|d| d.site == (blk, idx) && matches!(d.source, Source::Phi { .. })),
            "test setup must produce a Source::Phi descriptor at buffer_load_dword"
        );
        let u = analyze_built(&b);
        let v2 = b.p.blocks[blk].insts[idx].write(Reg::V(2)).unwrap();
        assert_eq!(
            u.use_class(v2, blk),
            Class::PerLane,
            "Source::Phi mixing SRV and unknown arm must be PerLane when has_uav_writes is true"
        );
    }

    #[test]
    fn review_break_5_scratch_sgpr_seeded_group_uniform_when_native_none() {
        let mut a = Asm::new();
        // user_sgprs = 2 (s0, s1), rsrc2 bit 0 = 1 -> s2 is per-wave scratch offset SGPR
        a.s_add_u32(4, 2, K1 as u8);
        a.s_endpgm();

        let rsrc2 = (2 << 1) | 1; // scratch enabled: initialized_sgprs() == 3
        let b = build_cs([64, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
        assert_eq!(b.io.initialized_sgprs, Some(3));
        let ctx = Context {
            io: Some(&b.io),
            threads: Some([64, 1, 1]),
            native: None,
            res: Some(&b.res),
            own_bits: None,
            local: false,
        };
        let plan = ExchangePlan::empty(64, 32, 64, false);
        let u = Uniformity::analyze(&b.p, &b.st, 64, &ctx, &plan).expect("analyze");
        assert!(plan.verify_against(&u).is_ok());
        let (blk, idx) = find_inst(&b.p, "s_add_u32");
        let s2 = b.p.blocks[blk].insts[idx].read(Reg::S(2)).unwrap();
        let s4 = b.p.blocks[blk].insts[idx].write(Reg::S(4)).unwrap();
        assert_eq!(
            u.use_class(s2, blk),
            Class::PerLane,
            "scratch wave-offset SGPR must be PerLane when ctx.native is None"
        );
        assert_eq!(u.use_class(s4, blk), Class::PerLane);
    }

    #[test]
    fn review_break_6_movrel_and_swaprel_all_uniform_stays_group_uniform() {
        for case in 0..4 {
            let mut a = Asm::new();
            a.v_mov_b32(4, K0);
            a.v_mov_b32(5, K1);
            a.v_mov_b32(6, K42);
            a.v_mov_b32(7, K7);
            a.s_mov_b32(M0, K0 as u8);
            let op = match case {
                0 => {
                    a.v_movreld_b32(4, K42);
                    "v_movreld_b32"
                }
                1 => {
                    a.v_movrelsd_b32(4, 6);
                    "v_movrelsd_b32"
                }
                2 => {
                    a.v_movrelsd_2_b32(4, 6);
                    "v_movrelsd_2_b32"
                }
                _ => {
                    a.v_swaprel_b32(4, 6);
                    "v_swaprel_b32"
                }
            };
            a.s_endpgm();
            let b = build_cs([64, 1, 1], 2 << 1, 8, Vec::new(), Vec::new(), a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, op);
            for vr in 4u8..8 {
                let v_after = b.p.blocks[blk].insts[idx].write(Reg::V(vr)).unwrap();
                assert_eq!(
                    u.use_class(v_after, blk),
                    Class::GroupUniform,
                    "{op} with all-uniform v4..v7 and uniform M0 must stay GroupUniform for v{vr}"
                );
            }
        }
    }

    #[test]
    fn review_break_7a_irreducible_cfg_returns_none() {
        // Start from a 4-block structured program and rewire B1 <-> B2 into a 2-entry irreducible loop.
        let mut a = Asm::new();
        a.s_cmp_eq_u32(0, K0 as u8);
        a.s_cbranch_scc0("b2");
        a.label("b1");
        a.s_branch("b3");
        a.label("b2");
        a.s_branch("b3");
        a.label("b3");
        a.s_endpgm();

        let mut b = build_simple_cs([64, 1, 1], 2, a.finish());
        assert_eq!(b.p.blocks.len(), 4);
        b.p.blocks[1].exit = Exit::Branch {
            taken: 2,
            not_taken: 3,
        };
        b.p.blocks[2].exit = Exit::Branch {
            taken: 1,
            not_taken: 3,
        };
        b.p.blocks[1].preds = vec![0, 2];
        b.p.blocks[2].preds = vec![0, 1];
        b.st.exits[1] = LaneExit::Branch {
            when: Bool::TRUE,
            taken: 2,
            not_taken: 3,
        };
        b.st.exits[2] = LaneExit::Branch {
            when: Bool::TRUE,
            taken: 1,
            not_taken: 3,
        };
        let ctx = Context::default();
        let plan = ExchangePlan::empty(64, 32, 64, false);
        assert!(
            Uniformity::analyze(&b.p, &b.st, 64, &ctx, &plan).is_none(),
            "irreducible CFG must return None from Uniformity::analyze"
        );
    }

    #[test]
    fn review_break_7b_stay_never_downgrades_mixed() {
        assert_eq!(advance_stay(Stay::Mixed, Stay::UniformOnly, true), Stay::Mixed);
        assert_eq!(advance_stay(Stay::Mixed, Stay::Always, true), Stay::Mixed);
        assert_eq!(advance_stay(Stay::Mixed, Stay::Never, false), Stay::Mixed);
        assert_eq!(
            advance_stay(Stay::UniformOnly, Stay::Always, true),
            Stay::Mixed,
            "rank fallback from UniformOnly must advance to Mixed"
        );
    }

    #[test]
    fn review_f1_readfirstlane_scalar_src_preserves_per_lane() {
        // Per-lane SGPR s6 (1 in half 0, 2 in half 1) fed into v_readfirstlane_b32 s7, s6
        // (Operand::Scalar src0, NOT a VGPR): lowering does not exchange scalar src0, so
        // s7 must keep s6's PerLane class and branching on s7 must set once_barrier = false.
        let mut a = Asm::new();
        a.v_mov_b32(3, 160); // v3 = 32
        a.v_cmp_lt_u32_vcc(256, 3); // vcc = (v0 < 32)
        a.s_cbranch_vccz("arm2");
        a.s_mov_b32(6, K1 as u8);
        a.s_branch("join");
        a.label("arm2");
        a.s_mov_b32(6, 130); // s6 = 2
        a.label("join");
        a.v_readfirstlane_b32_src(7, 6); // scalar src0 = s6 (PerLane)
        a.v_readfirstlane_b32_src(8, K42); // inline const src0 -> GroupUniform
        a.v_readfirstlane_b32_src(9, 0); // uniform SGPR s0 -> GroupUniform
        a.s_cmp_eq_u32(7, K1 as u8);
        a.s_cbranch_scc0("skip");
        a.v_readlane_b32(10, 0, K0);
        a.label("skip");
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 4, a.finish());
        let u = analyze_built(&b);
        let rfls = find_all_insts(&b.p, "v_readfirstlane_b32");
        assert_eq!(rfls.len(), 3);
        let (join_b, idx_s7) = rfls[0];
        let s7 = b.p.blocks[join_b].insts[idx_s7].write(Reg::S(7)).unwrap();
        let s8 = b.p.blocks[rfls[1].0].insts[rfls[1].1].write(Reg::S(8)).unwrap();
        let s9 = b.p.blocks[rfls[2].0].insts[rfls[2].1].write(Reg::S(9)).unwrap();
        let (bar_b, _) = find_inst(&b.p, "v_readlane_b32");
        assert_eq!(
            u.use_class(s7, join_b),
            Class::PerLane,
            "v_readfirstlane_b32 of PerLane SGPR must stay PerLane"
        );
        assert!(
            !u.once_barrier(bar_b),
            "branch on v_readfirstlane_b32(PerLane SGPR) must mark inner block !once_barrier"
        );
        assert_eq!(u.use_class(s8, rfls[1].0), Class::GroupUniform);
        assert_eq!(u.use_class(s9, rfls[2].0), Class::GroupUniform);
    }

    // ---- Round-2 Review Regression Tests ----

    #[test]
    fn review_r2_1_ds_read_in_once_wave_not_once_barrier_is_per_lane() {
        // Group 128 (> 64): inside a WaveUniform branch (s_get_waveid_in_workgroup == 0),
        // once_wave is true but once_group / once_barrier is false. Lowering cannot insert
        // a group_sync barrier between the two 32-lane host halves, so ds_read_b32 must be PerLane.
        let mut a = Asm::new();
        a.s_get_waveid_in_workgroup(4);
        a.s_cmp_eq_u32(4, K0 as u8);
        a.s_cbranch_scc0("skip");
        a.v_mov_b32(2, K0);
        a.ds_read_b32(3, 2);
        a.label("skip");
        a.s_endpgm();

        let rsrc2 = (2 << 1) | (1 << 15);
        let b = build_cs([128, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
        let u = analyze_built(&b);
        let (blk, ds_i) = find_inst(&b.p, "ds_read_b32");
        let v3 = b.p.blocks[blk].insts[ds_i].write(Reg::V(3)).unwrap();
        assert!(u.once_wave(blk), "WaveUniform branch keeps once_wave true");
        assert!(!u.once_group(blk), "WaveUniform branch clears once_group");
        assert!(!u.once_barrier(blk), "group=128 requires once_group for once_barrier");
        assert_eq!(
            u.use_class(v3, blk),
            Class::PerLane,
            "ds_read* in once_wave && !once_barrier block cannot synchronize halves and must be PerLane"
        );
    }

    #[test]
    fn review_r2_2_buffer_load_special_and_exec_soffset() {
        // Read-only SRV buffer_load_dword with special/EXEC soffset codes:
        // 126 (EXEC_LO), 251 (vccz), 252 (execz), 253 (scc), 254 (lds_direct).
        // Seed uniform VCC, SCC, and M0 beforehand so only explicit special/EXEC
        // handling forces PerLane.
        for soffset in [EXEC, 251u8, 252, 253, 254] {
            let mut a = Asm::new();
            a.s_mov_b32_lit(1, 0);
            a.s_load_dwordx4(8, 0, 0); // SRV descriptor in s[8:11]
            a.s_cmp_eq_u32(0, 0); // GroupUniform SCC
            a.s_mov_b32(M0, K0 as u8); // GroupUniform M0
            a.v_mov_b32(4, K0);
            a.v_cmp_eq_u32_vcc(K0, 4); // GroupUniform VCC
            a.mubuf(0x00C, 2, 0, 8, soffset, false); // buffer_load_dword v2, off, s[8:11], soffset
            a.s_endpgm();

            let layout = vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }];
            let used = vec![UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }];
            let b = build_cs([64, 1, 1], 2 << 1, 16, layout, used, a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, "buffer_load_dword");
            let v2 = b.p.blocks[blk].insts[idx].write(Reg::V(2)).unwrap();
            assert_eq!(
                u.use_class(v2, blk),
                Class::PerLane,
                "buffer_load_dword with soffset={soffset} must be PerLane"
            );
        }
    }

    #[test]
    fn review_r2_3_uav_loads_without_native_or_res_classified_group_uniform() {
        // Shader with UAV loads (s_buffer_load_dword, buffer_load_dword, image_load) and NO
        // stores/atomics. Missing ctx.native or ctx.res means the resource kind is unknown,
        // so every load whose kind is not proven read-only must be PerLane.
        let mut a = Asm::new();
        a.s_mov_b32_lit(1, 0);
        a.s_load_dwordx4(8, 0, 0); // UAV buffer descriptor in s[8:11]
        a.s_load_dwordx8(12, 0, 16); // UAV image descriptor in s[12:19]
        a.s_buffer_load_dword(20, 8, 0, false);
        a.buffer_load_dword(2, 8, false);
        a.v_mov_b32(4, K0);
        a.v_mov_b32(5, K0);
        a.image_load(3, 4, 12, false);
        a.s_endpgm();

        let layout = vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }];
        let used = vec![
            UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            },
            UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 4,
                lower_bound: 1,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            },
        ];
        let b = build_cs([64, 1, 1], 2 << 1, 16, layout, used, a.finish());
        let (sb_b, sb_i) = find_inst(&b.p, "s_buffer_load_dword");
        let (vb_b, vb_i) = find_inst(&b.p, "buffer_load_dword");
        let (im_b, im_i) = find_inst(&b.p, "image_load");
        let s20 = b.p.blocks[sb_b].insts[sb_i].write(Reg::S(20)).unwrap();
        let v2 = b.p.blocks[vb_b].insts[vb_i].write(Reg::V(2)).unwrap();
        let v3 = b.p.blocks[im_b].insts[im_i].write(Reg::V(3)).unwrap();

        let cases = [
            (
                "native=None,res=Some",
                Context {
                    io: Some(&b.io),
                    threads: Some([64, 1, 1]),
                    native: None,
                    res: Some(&b.res),
                    own_bits: None,
                    local: false,
                },
            ),
            (
                "native=Some,res=None",
                Context {
                    io: Some(&b.io),
                    threads: Some([64, 1, 1]),
                    native: Some(&b.native),
                    res: None,
                    own_bits: None,
                    local: false,
                },
            ),
            ("default", Context::default()),
        ];

        let plan = ExchangePlan::empty(64, 32, 64, false);
        for (label, ctx) in cases {
            let u = Uniformity::analyze(&b.p, &b.st, 64, &ctx, &plan).expect("analyze");
            assert_eq!(
                u.use_class(s20, sb_b),
                Class::PerLane,
                "{label}: s_buffer_load_dword without full context must be PerLane"
            );
            assert_eq!(
                u.use_class(v2, vb_b),
                Class::PerLane,
                "{label}: buffer_load_dword without full context must be PerLane"
            );
            assert_eq!(
                u.use_class(v3, im_b),
                Class::PerLane,
                "{label}: image_load without full context must be PerLane"
            );
        }
    }

    #[test]
    fn review_r2_4_wide_branch_without_once_barrier_is_not_clamped() {
        // Case A: group=128, inner st.wide branch inside a WaveUniform branch (once_wave=true,
        // once_barrier=false). Lowering's wave_wide cannot exchange halves here, so the inner
        // wide branch must NOT clamp to WaveUniform.
        {
            let mut a = Asm::new();
            a.s_get_waveid_in_workgroup(4);
            a.s_cmp_eq_u32(4, K0 as u8);
            a.s_cbranch_scc0("outer_skip");
            // inner branch (marked st.wide)
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("arm2");
            a.v_mov_b32(3, K1);
            a.s_branch("inner_join");
            a.label("arm2");
            a.v_mov_b32(3, K7);
            a.label("inner_join");
            a.v_readfirstlane_b32(5, 3);
            a.label("outer_skip");
            a.s_endpgm();

            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: true,
                vgprs: 16,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2 << 1,
                    threads: [128, 1, 1],
                }),
                code: a.finish(),
            };
            let p = crate::spill::build(&native).expect("ir build");
            let (inner_d, _) = find_inst(&p, "v_cmp_ne_u32");
            let wide: HashSet<usize> = [inner_d].into_iter().collect();
            let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
            assert!(st.wide.contains(&inner_d));
            let io = crate::io::raise(&p, &native).expect("io raise");
            let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))
                .expect("track");
            let ctx = Context {
                io: Some(&io),
                threads: Some([128, 1, 1]),
                native: Some(&native),
                res: Some(&res),
                own_bits: None,
                local: false,
            };
            let plan = ExchangePlan::empty(64, 32, 128, false);
            let u = Uniformity::analyze(&p, &st, 128, &ctx, &plan).expect("analyze");
            assert!(plan.verify_against(&u).is_ok());
            let (join_b, rfl_i) = find_inst(&p, "v_readfirstlane_b32");
            let v3 = p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();
            assert!(!u.once_barrier(inner_d));
            assert_eq!(
                u.use_class(v3, join_b),
                Class::PerLane,
                "group=128: st.wide inside WaveUniform branch (!once_barrier) must not clamp to WaveUniform"
            );
        }

        // Case B: group=64, inner st.wide branch inside a PerLane branch (!once_barrier).
        {
            let mut a = Asm::new();
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("outer_skip");
            // inner branch (marked st.wide)
            a.v_and_b32(2, K2, 0);
            a.v_cmp_ne_u32_vcc(K0, 2);
            a.s_cbranch_vccnz("arm2");
            a.v_mov_b32(3, K1);
            a.s_branch("inner_join");
            a.label("arm2");
            a.v_mov_b32(3, K7);
            a.label("inner_join");
            a.v_readfirstlane_b32(5, 3);
            a.label("outer_skip");
            a.s_endpgm();

            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: true,
                vgprs: 16,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2 << 1,
                    threads: [64, 1, 1],
                }),
                code: a.finish(),
            };
            let p = crate::spill::build(&native).expect("ir build");
            let cmps = find_all_insts(&p, "v_cmp_ne_u32");
            assert_eq!(cmps.len(), 2);
            let inner_d = cmps[1].0;
            let wide: HashSet<usize> = [inner_d].into_iter().collect();
            let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
            assert!(st.wide.contains(&inner_d));
            let io = crate::io::raise(&p, &native).expect("io raise");
            let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))
                .expect("track");
            let ctx = Context {
                io: Some(&io),
                threads: Some([64, 1, 1]),
                native: Some(&native),
                res: Some(&res),
                own_bits: None,
                local: false,
            };
            let plan = ExchangePlan::empty(64, 32, 64, false);
            let u = Uniformity::analyze(&p, &st, 64, &ctx, &plan).expect("analyze");
            assert!(plan.verify_against(&u).is_ok());
            let (join_b, rfl_i) = find_inst(&p, "v_readfirstlane_b32");
            let v3 = p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();
            assert!(!u.once_barrier(inner_d));
            assert_eq!(
                u.use_class(v3, join_b),
                Class::PerLane,
                "group=64: st.wide inside PerLane branch (!once_barrier) must not clamp to WaveUniform"
            );
        }
    }

    #[test]
    fn review_r2_5_v_mov_b32_omod_merges_across_s_round_mode() {
        for (label, clamp, omod) in [("omod=1 (mul:2)", false, 1u8), ("clamp=true", true, 0u8)] {
            let mut a = Asm::new();
            a.v_mov_b32(2, K_F1);
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("arm2");
            // arm 1: default rounding mode
            a.v_mov_b32_vop3(3, 256 + 2, clamp, omod);
            a.s_branch("join");
            // arm 2: changed rounding mode
            a.label("arm2");
            a.s_round_mode(3);
            a.v_mov_b32_vop3(3, 256 + 2, clamp, omod);
            a.label("join");
            a.v_readfirstlane_b32(4, 3);
            a.s_endpgm();

            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let u = analyze_built(&b);
            let (join_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let v3 = b.p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();
            assert_eq!(
                u.use_class(v3, join_b),
                Class::PerLane,
                "v_mov_b32 ({label}) must key on FP mode epoch and not merge across s_round_mode"
            );
        }
    }

    #[test]
    fn review_r2_6_second_v_cmpx_use_class_reports_group_uniform() {
        let mut a = Asm::new();
        a.v_mov_b32(1, K0); // GroupUniform
        a.v_cmpx_eq_u32(K0, 0); // first v_cmpx: EXEC becomes PerLane (v0 is ThreadIdInGroup)
        a.v_cmpx_eq_u32(K0, 1); // second v_cmpx: uniform operands under PerLane EXEC!
        a.v_cmp_eq_u32_vcc(K0, 1); // v_cmp: uniform operands under PerLane EXEC!
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let u = analyze_built(&b);
        let cmpxs = find_all_insts(&b.p, "v_cmpx_eq_u32");
        assert_eq!(cmpxs.len(), 2);
        let (b2, i2) = cmpxs[1];
        let exec2 = b.p.blocks[b2].insts[i2].write(Reg::S(EXEC)).unwrap();
        assert_eq!(
            u.use_class(exec2, b2),
            Class::PerLane,
            "second v_cmpx under PerLane EXEC must report PerLane via use_class"
        );
        let (cb, ci) = find_inst(&b.p, "v_cmp_eq_u32");
        let vcc_w = b.p.blocks[cb].insts[ci].write(Reg::S(VCC)).unwrap();
        assert_eq!(
            u.use_class(vcc_w, cb),
            Class::PerLane,
            "v_cmp under PerLane EXEC must report PerLane via use_class"
        );
    }

    #[test]
    fn review_r2_2b_smem_exec_soffset_is_per_lane() {
        for soffset in [EXEC, EXEC + 1] {
            let mut a = Asm::new();
            a.s_mov_b32_lit(1, 0);
            a.s_load_dwordx4(8, 0, 0); // SRV descriptor in s[8:11]
            a.s_buffer_load_dword_soffset(16, 8, soffset);
            a.s_endpgm();

            let layout = vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }];
            let used = vec![UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }];
            let b = build_cs([64, 1, 1], 2 << 1, 16, layout, used, a.finish());
            let u = analyze_built(&b);
            let (blk, idx) = find_inst(&b.p, "s_buffer_load_dword");
            let s16 = b.p.blocks[blk].insts[idx].write(Reg::S(16)).unwrap();
            assert_eq!(
                u.use_class(s16, blk),
                Class::PerLane,
                "s_buffer_load_dword with EXEC soffset={soffset} must be PerLane"
            );
        }
    }

    #[test]
    fn review_r2_storage_false_blocks_exchange_upgrade() {
        // PR #75 round-1 HIGH-2: when TGSM budget or !lds_ok leaves an empty ExchangePlan,
        // no group > 32 site may upgrade PerLane -> WaveUniform.
        let mut a = Asm::new();
        a.v_add_nc_u32(1, K1, 0);
        a.v_readfirstlane_b32(4, 0);
        a.v_readlane_b32(5, 1, K0);
        a.s_bcnt1_i32_b64(6, EXEC);
        a.v_cmp_ne_u32_vcc(K0, 0);
        a.s_and_b64(8, EXEC, VCC);
        a.v_mov_b32(2, K0);
        a.ds_read_b32(3, 2);
        a.s_endpgm();

        let rsrc2 = (2 << 1) | (1 << 15);
        let b = build_cs([128, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
        let ctx = Context {
            io: Some(&b.io),
            threads: Some([128, 1, 1]),
            native: Some(&b.native),
            res: Some(&b.res),
            own_bits: None,
            local: false,
        };
        let plan = ExchangePlan::empty(64, 32, 128, false);
        let u = Uniformity::analyze(&b.p, &b.st, 128, &ctx, &plan).expect("analyze");
        assert!(plan.verify_against(&u).is_ok());
        let (rfl_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
        let (rl_b, rl_i) = find_inst(&b.p, "v_readlane_b32");
        let (bc_b, bc_i) = find_inst(&b.p, "s_bcnt1_i32_b64");
        let (and_b, and_i) = find_inst(&b.p, "s_and_b64");
        let (ds_b, ds_i) = find_inst(&b.p, "ds_read_b32");

        assert!(u.once_barrier(0));
        assert!(!plan.is_halves_exchange(SiteKey::ReadFirstLane(rfl_b, rfl_i)));
        assert_eq!(
            u.use_class(b.p.blocks[rfl_b].insts[rfl_i].write(Reg::S(4)).unwrap(), rfl_b),
            Class::PerLane
        );
        assert_eq!(
            u.use_class(b.p.blocks[rl_b].insts[rl_i].write(Reg::S(5)).unwrap(), rl_b),
            Class::PerLane
        );
        assert_eq!(
            u.use_class(b.p.blocks[bc_b].insts[bc_i].write(Reg::S(6)).unwrap(), bc_b),
            Class::PerLane
        );
        assert_eq!(
            u.use_class(b.p.blocks[and_b].insts[and_i].write(Reg::Scc).unwrap(), and_b),
            Class::PerLane
        );
        assert_eq!(
            u.use_class(b.p.blocks[ds_b].insts[ds_i].write(Reg::V(3)).unwrap(), ds_b),
            Class::PerLane
        );
    }

    #[test]
    fn review_r2_small_group_32_needs_no_halves_exchange() {
        // PR #75 round-1 LOW: a group <= 32 fits in one 32-lane host wave (one_host_wave == true).
        // is_halves_exchange returns false (never forces a halves exchange), mode returns
        // OneHostWave, and per-lane v_readfirstlane_b32 yields WaveUniform without exchange slots.
        let mut a = Asm::new();
        a.v_readfirstlane_b32(4, 0);
        a.s_endpgm();

        let b = build_simple_cs([32, 1, 1], 2, a.finish());
        let (blk, idx) = find_inst(&b.p, "v_readfirstlane_b32");
        let ctx = Context {
            io: Some(&b.io),
            threads: Some([32, 1, 1]),
            native: Some(&b.native),
            res: Some(&b.res),
            own_bits: None,
            local: false,
        };
        let mut plan = ExchangePlan::empty(64, 32, 32, false);
        plan.sites
            .insert(SiteKey::ReadFirstLane(blk, idx), SiteMode::OneHostWave);
        let u = Uniformity::analyze(&b.p, &b.st, 32, &ctx, &plan).expect("analyze");
        assert!(plan.verify_against(&u).is_ok());
        let s4 = b.p.blocks[blk].insts[idx].write(Reg::S(4)).unwrap();
        assert!(plan.one_host_wave());
        assert!(!plan.split_wave());
        assert_eq!(
            plan.mode(SiteKey::ReadFirstLane(blk, idx)),
            SiteMode::OneHostWave
        );
        assert!(
            !plan.is_halves_exchange(SiteKey::ReadFirstLane(blk, idx)),
            "group <= 32 must not request a halves exchange"
        );
        assert_eq!(
            u.use_class(s4, blk),
            Class::WaveUniform,
            "one-host-wave group <= 32 readfirstlane(v0) is WaveUniform without exchange storage"
        );
    }

    #[test]
    fn exchange_capability_matrix() {
        // Plan-lookup matrix enumerating all 8 SiteKey kinds across:
        //   (group: 32/64/96/128/256) x (once_barrier: true/false)
        //   x (local: false/true) x (storage: true/false)
        // Builds the explicit ExchangePlan lowering would construct for each row and pins
        // plan.mode / plan.is_wave_wide / plan.is_halves_exchange, plan.verify_against(&u),
        // and the analyzed Uniformity class on real assembled shaders for every kind.
        let groups = [32u32, 64, 96, 128, 256];
        let bools = [false, true];

        let plan_mode_for = |local: bool,
                             group: u32,
                             once_barrier: bool,
                             storage: bool,
                             kind: &str|
         -> SiteMode {
            if local || group == 0 {
                return SiteMode::None;
            }
            match kind {
                "HalfSum" => {
                    if group.is_multiple_of(64) && storage && once_barrier {
                        SiteMode::HalvesExchange
                    } else {
                        SiteMode::None
                    }
                }
                "WideBranch" => {
                    if group > 32 && storage && once_barrier {
                        SiteMode::HalvesExchange
                    } else {
                        SiteMode::None
                    }
                }
                "DsReadBlock" => {
                    if !once_barrier {
                        SiteMode::None
                    } else if group <= 32 {
                        SiteMode::OneHostWave
                    } else if storage {
                        SiteMode::HalvesExchange
                    } else {
                        SiteMode::None
                    }
                }
                _ => {
                    if group <= 32 {
                        SiteMode::OneHostWave
                    } else if storage && once_barrier {
                        SiteMode::HalvesExchange
                    } else {
                        SiteMode::None
                    }
                }
            }
        };

        // 1. Real assembled shaders covering ReadFirstLane(Vector/Scalar/Const),
        //    ReadLane(Vector/Scalar/Const), Ballot, SccWaveTest, DsReadBlock.
        for &group in &groups {
            for &want_once_barrier in &bools {
                let mut a = Asm::new();
                // Create PerLane SGPR s6 (1 in arm1, 2 in arm2)
                a.v_and_b32(1, K1, 0);
                a.v_cmp_ne_u32_vcc(K0, 1);
                a.s_cbranch_vccnz("s6_arm2");
                a.s_mov_b32(6, K1 as u8);
                a.s_branch("s6_join");
                a.label("s6_arm2");
                a.s_mov_b32(6, K2 as u8);
                a.label("s6_join");
                // v5 = v0 + 1 (PerLane VGPR kept as VGPR by unspill)
                a.v_add_nc_u32(5, K1, 0);
                a.v_mov_b32(2, K0); // uniform LDS addr
                if !want_once_barrier {
                    a.v_and_b32(4, K2, 0);
                    a.v_cmp_ne_u32_vcc(K0, 4);
                    a.s_cbranch_vccz("skip");
                }
                // Target site instructions (all in the same block `site_b`):
                a.v_readfirstlane_b32_src(10, 256); // Vector v0 (PerLane)
                a.v_readfirstlane_b32_src(11, 6); // Scalar s6 (PerLane; omitted by lowering)
                a.v_readfirstlane_b32_src(12, K42); // Const 42 (GroupUniform; omitted by lowering)
                a.v_readlane_b32_src(13, 256 + 5, K0); // Vector v5 (PerLane), lane 0
                a.v_readlane_b32_src(14, 6, K0); // Scalar s6 (PerLane; omitted from this plan; lowering may include ReadLane(Scalar))
                a.v_readlane_b32_src(15, K42, K0); // Const 42 (GroupUniform; omitted by lowering)
                a.v_cmp_ne_u32_vcc(K0, 0);
                a.s_and_b64(18, EXEC, VCC); // SccWaveTest (SCC written) + mask defined in site_b
                a.s_bcnt1_i32_b64(16, 18); // Ballot (reads mask s[18:19] defined in site_b)
                a.ds_read_b32(7, 2); // DsRead (uniform addr v2)
                if !want_once_barrier {
                    a.label("skip");
                }
                a.s_endpgm();

                let rsrc2 = (2 << 1) | (1 << 15); // 512B LDS
                let b = build_cs([group, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
                let rfls = find_all_insts(&b.p, "v_readfirstlane_b32");
                let rls = find_all_insts(&b.p, "v_readlane_b32");
                let (bc_b, bc_i) = find_inst(&b.p, "s_bcnt1_i32_b64");
                let (and_b, and_i) = find_inst(&b.p, "s_and_b64");
                let (ds_b, ds_i) = find_inst(&b.p, "ds_read_b32");
                assert_eq!(rfls.len(), 3);
                assert_eq!(rls.len(), 3);
                let site_b = ds_b;
                assert_eq!(rfls[0].0, site_b);
                assert_eq!(rls[0].0, site_b);
                assert_eq!(bc_b, site_b);
                assert_eq!(and_b, site_b);

                let mask_lo = b.p.blocks[bc_b].insts[bc_i].read(Reg::S(18)).unwrap();
                let scc = b.p.blocks[and_b].insts[and_i].write(Reg::Scc).unwrap();
                assert!(b.st.scc_some.contains_key(&scc));

                for &local in &bools {
                    for &storage in &bools {
                        let mut plan = ExchangePlan::empty(64, 32, group, local);
                        let m_rfl = plan_mode_for(local, group, want_once_barrier, storage, "ReadFirstLane");
                        let m_rl = plan_mode_for(local, group, want_once_barrier, storage, "ReadLane");
                        let m_bal = plan_mode_for(local, group, want_once_barrier, storage, "Ballot");
                        let m_scc = plan_mode_for(local, group, want_once_barrier, storage, "SccWaveTest");
                        let m_ds = plan_mode_for(local, group, want_once_barrier, storage, "DsReadBlock");
                        if m_rfl != SiteMode::None {
                            plan.sites.insert(SiteKey::ReadFirstLane(site_b, rfls[0].1), m_rfl);
                        }
                        if m_rl != SiteMode::None {
                            plan.sites.insert(SiteKey::ReadLane(site_b, rls[0].1), m_rl);
                        }
                        if m_bal != SiteMode::None {
                            plan.sites.insert(SiteKey::Ballot(mask_lo), m_bal);
                        }
                        if m_scc != SiteMode::None {
                            plan.sites.insert(SiteKey::SccWaveTest(scc), m_scc);
                        }
                        if m_ds != SiteMode::None {
                            plan.split_lds = m_ds == SiteMode::HalvesExchange;
                            plan.sites.insert(SiteKey::DsReadBlock(site_b), m_ds);
                        }

                        let ctx = Context {
                            io: Some(&b.io),
                            threads: Some([group, 1, 1]),
                            native: Some(&b.native),
                            res: Some(&b.res),
                            own_bits: None,
                            local,
                        };
                        let u = Uniformity::analyze(&b.p, &b.st, group, &ctx, &plan).expect("analyze");
                        assert!(
                            plan.verify_against(&u).is_ok(),
                            "plan must verify for group={group} local={local} once={want_once_barrier} storage={storage}"
                        );
                        assert_eq!(u.once_barrier(site_b), want_once_barrier);
                        assert_eq!(plan.one_host_wave(), group <= 32);
                        assert_eq!(plan.split_wave(), group > 32);

                        // ReadFirstLane: vector in plan, scalar & const omitted
                        assert_eq!(plan.mode(SiteKey::ReadFirstLane(site_b, rfls[0].1)), m_rfl);
                        assert_eq!(
                            plan.is_halves_exchange(SiteKey::ReadFirstLane(site_b, rfls[0].1)),
                            m_rfl == SiteMode::HalvesExchange
                        );
                        assert_eq!(plan.mode(SiteKey::ReadFirstLane(site_b, rfls[1].1)), SiteMode::None);
                        assert_eq!(plan.mode(SiteKey::ReadFirstLane(site_b, rfls[2].1)), SiteMode::None);
                        let d_rfl_vec = b.p.blocks[site_b].insts[rfls[0].1].writes[0].1;
                        let d_rfl_scl = b.p.blocks[site_b].insts[rfls[1].1].writes[0].1;
                        let d_rfl_cst = b.p.blocks[site_b].insts[rfls[2].1].writes[0].1;
                        assert_eq!(
                            u.use_class(d_rfl_vec, site_b),
                            if m_rfl != SiteMode::None { Class::WaveUniform } else { Class::PerLane }
                        );
                        assert_eq!(u.use_class(d_rfl_scl, site_b), Class::PerLane);
                        assert_eq!(u.use_class(d_rfl_cst, site_b), Class::GroupUniform);

                        // ReadLane: vector in plan, scalar & const omitted
                        assert_eq!(plan.mode(SiteKey::ReadLane(site_b, rls[0].1)), m_rl);
                        assert_eq!(
                            plan.is_halves_exchange(SiteKey::ReadLane(site_b, rls[0].1)),
                            m_rl == SiteMode::HalvesExchange
                        );
                        assert_eq!(plan.mode(SiteKey::ReadLane(site_b, rls[1].1)), SiteMode::None);
                        assert_eq!(plan.mode(SiteKey::ReadLane(site_b, rls[2].1)), SiteMode::None);
                        let d_rl_vec = b.p.blocks[site_b].insts[rls[0].1].writes[0].1;
                        let d_rl_scl = b.p.blocks[site_b].insts[rls[1].1].writes[0].1;
                        let d_rl_cst = b.p.blocks[site_b].insts[rls[2].1].writes[0].1;
                        assert_eq!(
                            u.use_class(d_rl_vec, site_b),
                            if m_rl != SiteMode::None { Class::WaveUniform } else { Class::PerLane }
                        );
                        assert_eq!(u.use_class(d_rl_scl, site_b), Class::PerLane);
                        assert_eq!(u.use_class(d_rl_cst, site_b), Class::GroupUniform);

                        // Ballot
                        assert_eq!(plan.mode(SiteKey::Ballot(mask_lo)), m_bal);
                        assert_eq!(
                            plan.is_halves_exchange(SiteKey::Ballot(mask_lo)),
                            m_bal == SiteMode::HalvesExchange
                        );
                        let s16 = b.p.blocks[bc_b].insts[bc_i].write(Reg::S(16)).unwrap();
                        assert_eq!(
                            u.use_class(s16, site_b),
                            if m_bal != SiteMode::None { Class::WaveUniform } else { Class::PerLane }
                        );

                        // SccWaveTest
                        assert_eq!(plan.mode(SiteKey::SccWaveTest(scc)), m_scc);
                        assert_eq!(
                            plan.is_halves_exchange(SiteKey::SccWaveTest(scc)),
                            m_scc == SiteMode::HalvesExchange
                        );
                        assert_eq!(
                            u.use_class(scc, site_b),
                            if m_scc != SiteMode::None { Class::WaveUniform } else { Class::PerLane }
                        );

                        // DsReadBlock
                        assert_eq!(plan.mode(SiteKey::DsReadBlock(site_b)), m_ds);
                        assert_eq!(
                            plan.is_halves_exchange(SiteKey::DsReadBlock(site_b)),
                            m_ds == SiteMode::HalvesExchange
                        );
                        let v7 = b.p.blocks[ds_b].insts[ds_i].write(Reg::V(7)).unwrap();
                        let exp_ds = if m_ds == SiteMode::None {
                            Class::PerLane
                        } else if u.once_group(site_b) {
                            Class::GroupUniform
                        } else {
                            Class::WaveUniform
                        };
                        assert_eq!(u.use_class(v7, site_b), exp_ds);
                    }
                }
            }
        }

        // 2. Real assembled shaders covering WaveReduction and HalfSum across all
        //    (group, local, once_barrier, storage).
        for &group in &groups {
            for &want_once_barrier in &bools {
                let mut a = Asm::new();
                if !want_once_barrier {
                    a.v_and_b32(4, K2, 0);
                    a.v_cmp_ne_u32_vcc(K0, 4);
                    a.s_cbranch_vccz("skip");
                }
                // Whole-wave WaveReduction (Op::AddU)
                a.s_or_saveexec_b64(2, K_NEG1);
                a.v_cndmask_b32_vop3(1, K0, 256, 2);
                a.v_add_nc_u32_dpp(1, 1, 1, 0x161);
                a.v_add_nc_u32_dpp(1, 1, 1, 0x162);
                a.v_add_nc_u32_dpp(1, 1, 1, 0x164);
                a.v_add_nc_u32_dpp(1, 1, 1, 0x168);
                a.v_permlanex16_b32(2, 1, K0, K0);
                a.v_add_nc_u32(1, 256 + 2, 1);
                a.v_readlane_b32(4, 1, K0);
                a.v_readlane_b32(5, 1, K0 + 32);
                a.v_mov_b32(2, 5);
                a.v_add_nc_u32(6, 4, 2);
                a.s_mov_b64(EXEC, 2);
                // Whole-wave HalfSum (Op::AddH)
                a.s_or_saveexec_b64(2, K_NEG1);
                a.v_cndmask_b32_vop3(1, K0, 256, 2);
                a.v_add_f16_dpp(1, 1, 1, 0x161);
                a.v_add_f16_dpp(1, 1, 1, 0x162);
                a.v_add_f16_dpp(1, 1, 1, 0x164);
                a.v_add_f16_dpp(1, 1, 1, 0x168);
                a.v_permlanex16_b32(2, 1, K0, K0);
                a.v_add_f16(1, 256 + 2, 1);
                a.v_readlane_b32(4, 1, K0);
                a.v_readlane_b32(5, 1, K0 + 32);
                a.v_mov_b32(2, 5);
                a.v_add_f16(3, 4, 2);
                a.s_mov_b64(EXEC, 2);
                if !want_once_barrier {
                    a.label("skip");
                }
                a.s_endpgm();

                let b = build_simple_cs([group, 1, 1], 2, a.finish());
                let (sec_b, _) = find_inst(&b.p, "v_add_f16");
                let secs = wave::sections(&b.p, sec_b);
                let mut w_red = None;
                let mut w_half = None;
                for sec in secs.values() {
                    for (&w, sh) in &sec.shapes {
                        match sh {
                            Shape::Active(wave::Op::AddU, ..) => w_red = Some(w),
                            Shape::Active(wave::Op::AddH, ..) => w_half = Some(w),
                            _ => {}
                        }
                    }
                }
                let w_red = w_red.expect("WaveReduction AddU output");
                let w_half = w_half.expect("HalfSum AddH output");

                for &local in &bools {
                    for &storage in &bools {
                        let m_red = plan_mode_for(local, group, want_once_barrier, storage, "WaveReduction");
                        let m_half = plan_mode_for(local, group, want_once_barrier, storage, "HalfSum");
                        let mut plan = ExchangePlan::empty(64, 32, group, local);
                        if m_red != SiteMode::None {
                            plan.sites.insert(SiteKey::WaveReduction(w_red), m_red);
                        }
                        if m_half != SiteMode::None {
                            plan.sites.insert(SiteKey::HalfSum(w_half), m_half);
                        }
                        let ctx = Context {
                            io: Some(&b.io),
                            threads: Some([group, 1, 1]),
                            native: Some(&b.native),
                            res: Some(&b.res),
                            own_bits: None,
                            local,
                        };
                        let u = Uniformity::analyze(&b.p, &b.st, group, &ctx, &plan).expect("analyze");
                        assert!(plan.verify_against(&u).is_ok());
                        assert_eq!(u.once_barrier(sec_b), want_once_barrier);
                        assert_eq!(plan.mode(SiteKey::WaveReduction(w_red)), m_red);
                        assert_eq!(
                            u.use_class(w_red, sec_b),
                            if m_red != SiteMode::None { Class::WaveUniform } else { Class::PerLane }
                        );
                        assert_eq!(plan.mode(SiteKey::HalfSum(w_half)), m_half);
                        assert_eq!(
                            u.use_class(w_half, sec_b),
                            if m_half != SiteMode::None { Class::WaveUniform } else { Class::PerLane }
                        );
                    }
                }
            }
        }

        // 3. Real assembled shaders covering WideBranch across all (group, local, once_barrier, storage)
        for &group in &groups {
            for &want_once_barrier in &bools {
                let mut a = Asm::new();
                if !want_once_barrier {
                    a.v_and_b32(4, K2, 0);
                    a.v_cmp_ne_u32_vcc(K0, 4);
                    a.s_cbranch_vccz("outer_skip");
                }
                a.v_and_b32(1, K1, 0);
                a.v_cmp_ne_u32_vcc(K0, 1);
                a.s_cbranch_vccnz("arm2");
                a.v_mov_b32(3, K1);
                a.s_branch("join");
                a.label("arm2");
                a.v_mov_b32(3, K7);
                a.label("join");
                a.v_readfirstlane_b32(5, 3);
                if !want_once_barrier {
                    a.label("outer_skip");
                }
                a.s_endpgm();

                let native = NativeProgram {
                    stage: HwStage::Cs,
                    wave64: true,
                    vgprs: 16,
                    layout: Vec::new(),
                    used: Vec::new(),
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 2 << 1,
                        threads: [group, 1, 1],
                    }),
                    code: a.finish(),
                };
                let p = crate::spill::build(&native).expect("ir build");
                let cmps = find_all_insts(&p, "v_cmp_ne_u32");
                let wide_d = cmps.last().unwrap().0;
                let wide: HashSet<usize> = [wide_d].into_iter().collect();
                let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
                assert!(st.wide.contains(&wide_d));
                let io = crate::io::raise(&p, &native).expect("io raise");
                let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))
                    .expect("track");
                let (join_b, rfl_i) = find_inst(&p, "v_readfirstlane_b32");
                let v3 = p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();

                for &local in &bools {
                    for &storage in &bools {
                        let m_wb = plan_mode_for(local, group, want_once_barrier, storage, "WideBranch");
                        let mut plan = ExchangePlan::empty(64, 32, group, local);
                        if m_wb != SiteMode::None {
                            plan.sites.insert(SiteKey::WideBranch(wide_d), m_wb);
                        }
                        let ctx = Context {
                            io: Some(&io),
                            threads: Some([group, 1, 1]),
                            native: Some(&native),
                            res: Some(&res),
                            own_bits: None,
                            local,
                        };
                        let u = Uniformity::analyze(&p, &st, group, &ctx, &plan).expect("analyze");
                        assert!(plan.verify_against(&u).is_ok());
                        assert_eq!(u.once_barrier(wide_d), want_once_barrier);
                        assert_eq!(plan.mode(SiteKey::WideBranch(wide_d)), m_wb);
                        assert_eq!(
                            plan.is_halves_exchange(SiteKey::WideBranch(wide_d)),
                            m_wb == SiteMode::HalvesExchange
                        );
                        let exp_v3 = if m_wb != SiteMode::None {
                            Class::WaveUniform
                        } else {
                            Class::PerLane
                        };
                        assert_eq!(
                            u.use_class(v3, join_b),
                            exp_v3,
                            "WideBranch | group={group} local={local} once={want_once_barrier} storage={storage}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn review_r3_1_exec_hi_sop_non_scc_some_upgrades_per_lane_scc_to_wave_uniform() {
        // Round-3 HIGH-1: Fields::Sop writing EXEC+1 (e.g. `s_add_u32 exec_hi, s4_per_lane, 1`
        // or `s_and_b32 exec_hi, s4_per_lane, 1`) is NOT added to `st.scc_some` by structure.rs
        // and lowers without an exchange. Its Reg::Scc must NOT be upgraded to WaveUniform via
        // SccWaveTest, otherwise `once_barrier` stays true behind a PerLane `s_cbranch_scc0`.
        for variant in ["s_add_u32", "s_and_b32", "s_lshl_b64"] {
            let mut a = Asm::new();
            // Produce PerLane SGPR s4 (1 on even lanes, 2 on odd lanes) and s5 = 0
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("s4_arm2");
            a.s_mov_b32(4, K1 as u8);
            a.s_branch("s4_join");
            a.label("s4_arm2");
            a.s_mov_b32(4, K2 as u8);
            a.label("s4_join");
            a.s_mov_b32(5, K0 as u8);
            // Non-scc_some SOP writing exec_hi (EXEC + 1) or EXEC (non-mask shift) and SCC
            match variant {
                "s_add_u32" => a.s_add_u32(EXEC + 1, 4, K1 as u8),
                "s_and_b32" => a.s_and_b32(EXEC + 1, 4, K1 as u8),
                "s_lshl_b64" => a.s_lshl_b64(EXEC, 4, K1 as u8),
                _ => unreachable!(),
            }
            a.s_cbranch_scc0("skip");
            a.v_readfirstlane_b32(5, 0);
            a.label("skip");
            a.s_endpgm();

            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let (sop_b, sop_i) = find_inst(&b.p, variant);
            let scc = b.p.blocks[sop_b].insts[sop_i]
                .write(Reg::Scc)
                .expect("SOP writes SCC");
            assert!(
                !b.st.scc_some.contains_key(&scc),
                "{variant} exec_hi must not be in st.scc_some"
            );
            let (body_b, _) = find_inst(&b.p, "v_readfirstlane_b32");

            let ctx = Context {
                io: Some(&b.io),
                threads: Some([64, 1, 1]),
                native: Some(&b.native),
                res: Some(&b.res),
                own_bits: None,
                local: false,
            };
            let plan = ExchangePlan::empty(64, 32, 64, false);
            let u = Uniformity::analyze(&b.p, &b.st, 64, &ctx, &plan).expect("analyze");
            assert!(plan.verify_against(&u).is_ok());
            assert_eq!(
                u.use_class(scc, sop_b),
                Class::PerLane,
                "{variant} exec_hi SCC (not in st.scc_some) must stay PerLane"
            );
            assert!(
                !u.once_barrier(body_b),
                "{variant} exec_hi: body behind PerLane s_cbranch_scc0 must have once_barrier == false"
            );
            let mut bad_plan = plan.clone();
            bad_plan
                .sites
                .insert(SiteKey::SccWaveTest(scc), SiteMode::HalvesExchange);
            assert!(
                bad_plan.verify_against(&u).is_err(),
                "{variant} exec_hi: verify_against must reject SccWaveTest not in st.scc_some"
            );
        }
    }

    #[test]
    fn review_r3_2a_st_wide_scalar_branch_without_wave_any_clamps_to_wave_uniform() {
        // Round-3 MED-2a: structure_wide copies `wide` verbatim (including scalar branches where
        // `st.wave_any[d]` is None), while lowering's `wave_wide` refuses "a wave-wide branch on
        // a scalar condition". `branch_div[d]` must NOT clamp to WaveUniform when wave_any[d] is None.
        let mut a = Asm::new();
        // Produce PerLane SGPR s4
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("s4_arm2");
        a.s_mov_b32(4, K1 as u8);
        a.s_branch("s4_join");
        a.label("s4_arm2");
        a.s_mov_b32(4, K2 as u8);
        a.label("s4_join");
        // Scalar compare + scalar branch (no wave_any)
        a.s_cmp_eq_u32(4, K1 as u8);
        a.s_cbranch_scc0("skip");
        a.v_readfirstlane_b32(5, 0);
        a.label("skip");
        a.s_endpgm();

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1,
                threads: [64, 1, 1],
            }),
            code: a.finish(),
        };
        let p = crate::spill::build(&native).expect("ir build");
        let (cmp_b, _) = find_inst(&p, "s_cmp_eq_u32");
        let wide: HashSet<usize> = [cmp_b].into_iter().collect();
        let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
        assert!(st.wide.contains(&cmp_b));
        assert!(
            st.wave_any[cmp_b].is_none(),
            "scalar s_cbranch_scc0 must have wave_any == None"
        );
        let io = crate::io::raise(&p, &native).expect("io raise");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("track");
        let (body_b, _) = find_inst(&p, "v_readfirstlane_b32");

        let ctx = Context {
            io: Some(&io),
            threads: Some([64, 1, 1]),
            native: Some(&native),
            res: Some(&res),
            own_bits: None,
            local: false,
        };
        let plan = ExchangePlan::empty(64, 32, 64, false);
        let u = Uniformity::analyze(&p, &st, 64, &ctx, &plan).expect("analyze");
        assert!(plan.verify_against(&u).is_ok());
        assert!(
            !u.once_barrier(body_b),
            "scalar branch in st.wide with wave_any == None must NOT clamp to WaveUniform"
        );
        let mut bad_plan = plan.clone();
        bad_plan
            .sites
            .insert(SiteKey::WideBranch(cmp_b), SiteMode::HalvesExchange);
        assert!(
            bad_plan.verify_against(&u).is_err(),
            "verify_against must reject WideBranch on scalar branch without wave_any"
        );
    }

    #[test]
    fn review_r3_2b_wide_branch_group_32_diverges_from_lower_wave_wide() {
        // Round-3 MED-2b: lowering's `wave_wide` (lower.rs:5377) refuses when `exchange.1` is true
        // (group <= 32). WideBranch must be absent (SiteMode::None) for group <= 32, and must not
        // clamp branch_div to WaveUniform.
        let mut a = Asm::new();
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccnz("arm2");
        a.v_mov_b32(3, K1);
        a.s_branch("join");
        a.label("arm2");
        a.v_mov_b32(3, K7);
        a.label("join");
        a.v_readfirstlane_b32(5, 3);
        a.s_endpgm();

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1,
                threads: [32, 1, 1],
            }),
            code: a.finish(),
        };
        let p = crate::spill::build(&native).expect("ir build");
        let (wide_d, _) = find_inst(&p, "v_cmp_ne_u32");
        let wide: HashSet<usize> = [wide_d].into_iter().collect();
        let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
        assert!(st.wide.contains(&wide_d));
        assert!(st.wave_any[wide_d].is_some());
        let io = crate::io::raise(&p, &native).expect("io raise");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("track");
        let (join_b, rfl_i) = find_inst(&p, "v_readfirstlane_b32");
        let v3 = p.blocks[join_b].insts[rfl_i].read(Reg::V(3)).unwrap();

        let ctx = Context {
            io: Some(&io),
            threads: Some([32, 1, 1]),
            native: Some(&native),
            res: Some(&res),
            own_bits: None,
            local: false,
        };
        let plan = ExchangePlan::empty(64, 32, 32, false);
        let u = Uniformity::analyze(&p, &st, 32, &ctx, &plan).expect("analyze");
        assert!(plan.verify_against(&u).is_ok());
        assert!(plan.one_host_wave());
        assert_eq!(
            plan.mode(SiteKey::WideBranch(wide_d)),
            SiteMode::None,
            "WideBranch must be absent for group=32"
        );
        assert!(!plan.is_wave_wide(SiteKey::WideBranch(wide_d)));
        assert!(!plan.is_halves_exchange(SiteKey::WideBranch(wide_d)));
        assert_eq!(
            u.use_class(v3, join_b),
            Class::PerLane,
            "WideBranch at group=32 must not clamp branch_div"
        );
        let mut bad_plan = plan.clone();
        bad_plan
            .sites
            .insert(SiteKey::WideBranch(wide_d), SiteMode::OneHostWave);
        assert!(
            bad_plan.verify_against(&u).is_err(),
            "verify_against must reject WideBranch on one host wave"
        );
    }

    #[test]
    fn review_r3_4_half_sum_non_multiple_of_64_is_per_lane() {
        // Round-3 LOW-4: Shape::Active(Op::AddH) (`half_sum`) refuses whenever group % 64 != 0
        // (e.g. group 32 and group 96). Analysis yields PerLane (SiteMode::None) for
        // non-64-aligned groups, and WaveUniform (SiteMode::HalvesExchange) for 64-aligned groups
        // when the plan admits HalfSum.
        let mut a = Asm::new();
        a.s_or_saveexec_b64(2, K_NEG1);
        a.v_cndmask_b32_vop3(1, K0, 256, 2); // v1 = saved ? v0 : 0
        // Balanced binary tree of v_add_f16 across lanes 0..63
        a.v_add_f16_dpp(1, 1, 1, 0x161); // l ^ 1
        a.v_add_f16_dpp(1, 1, 1, 0x162); // l ^ 2
        a.v_add_f16_dpp(1, 1, 1, 0x164); // l ^ 4
        a.v_add_f16_dpp(1, 1, 1, 0x168); // l ^ 8
        a.v_permlanex16_b32(2, 1, K0, K0); // swap 16-lane rows in each 32-lane half
        a.v_add_f16(1, 256 + 2, 1); // 32-lane half sums
        a.v_readlane_b32(4, 1, K0); // lower half sum (lanes 0..31)
        a.v_readlane_b32(5, 1, K0 + 32); // upper half sum (lanes 32..63)
        a.v_mov_b32(2, 5);
        a.v_add_f16(3, 4, 2); // full 64-lane AddH sum in v3
        a.s_mov_b64(EXEC, 2);
        a.s_endpgm();
        let code = a.finish();

        for (group, expect_uniform) in [(32u32, false), (96, false), (64, true), (128, true)] {
            let b = build_simple_cs([group, 1, 1], 2, code.clone());
            let secs = wave::sections(&b.p, 0);
            let sec = secs.values().next().expect("whole-wave section");
            let (&w_sum, shape) = sec
                .shapes
                .iter()
                .find(|&(_, sh)| matches!(sh, Shape::Active(wave::Op::AddH, ..)))
                .expect("section must produce Shape::Active(Op::AddH)");
            assert!(matches!(shape, Shape::Active(wave::Op::AddH, ..)));

            let ctx = Context {
                io: Some(&b.io),
                threads: Some([group, 1, 1]),
                native: Some(&b.native),
                res: Some(&b.res),
                own_bits: None,
                local: false,
            };
            let mut plan = ExchangePlan::empty(64, 32, group, false);
            if expect_uniform {
                plan.sites
                    .insert(SiteKey::HalfSum(w_sum), SiteMode::HalvesExchange);
            }
            let u = Uniformity::analyze(&b.p, &b.st, group, &ctx, &plan).expect("analyze");
            assert!(plan.verify_against(&u).is_ok());
            let exp_c = if expect_uniform {
                Class::WaveUniform
            } else {
                Class::PerLane
            };
            let exp_mode = if expect_uniform {
                SiteMode::HalvesExchange
            } else {
                SiteMode::None
            };
            assert_eq!(
                plan.mode(SiteKey::HalfSum(w_sum)),
                exp_mode,
                "HalfSum mode for group={group} must be {exp_mode:?}"
            );
            assert_eq!(
                plan.is_halves_exchange(SiteKey::HalfSum(w_sum)),
                expect_uniform,
                "HalfSum is_halves_exchange for group={group}"
            );
            assert_eq!(
                u.use_class(w_sum, 0),
                exp_c,
                "Shape::Active(Op::AddH) for group={group} must be {exp_c:?}"
            );
            if !expect_uniform {
                let mut bad_plan = plan.clone();
                let bad_mode = if plan.split_wave() {
                    SiteMode::HalvesExchange
                } else {
                    SiteMode::OneHostWave
                };
                bad_plan.sites.insert(SiteKey::HalfSum(w_sum), bad_mode);
                assert!(
                    bad_plan.verify_against(&u).is_err(),
                    "verify_against must reject HalfSum for group={group}"
                );
            }
        }
    }

    // ---- ExchangePlan Spec Sec. 9 Item 1 Tests ----

    struct All8Sites {
        native: NativeProgram,
        p: Program,
        st: Structured,
        io: Io,
        res: Resources,
        rfl: (usize, usize, Value),
        rl: (usize, usize, Value),
        ballot: (usize, Value, Value),
        scc: (usize, Value),
        ds: (usize, Value),
        wave_red: (usize, Value),
        half_sum: (usize, Value),
        wide_branch: (usize, usize, Value),
    }

    fn build_all_8_sites_shader(group: u32) -> All8Sites {
        let mut a = Asm::new();
        // 1. ReadFirstLane (v0 -> s10)
        a.v_readfirstlane_b32(10, 0);
        // 2. ReadLane (v5 = v0 + 1, lane K0 -> s11)
        a.v_add_nc_u32(5, K1, 0);
        a.v_readlane_b32(11, 5, K0);
        // 3. SccWaveTest + 4. Ballot (s[18:19] = exec & vcc -> scc_some + s_bcnt1 -> s12)
        a.v_cmp_ne_u32_vcc(K0, 0);
        a.s_and_b64(18, EXEC, VCC);
        a.s_bcnt1_i32_b64(12, 18);
        // 5. DsReadBlock (uniform addr v14 -> v15)
        a.v_mov_b32(14, K0);
        a.ds_read_b32(15, 14);
        // 6. WaveReduction (Shape::Active(Op::AddU) -> v6)
        a.s_or_saveexec_b64(2, K_NEG1);
        a.v_cndmask_b32_vop3(1, K0, 256, 2);
        a.v_add_nc_u32_dpp(1, 1, 1, 0x161);
        a.v_add_nc_u32_dpp(1, 1, 1, 0x162);
        a.v_add_nc_u32_dpp(1, 1, 1, 0x164);
        a.v_add_nc_u32_dpp(1, 1, 1, 0x168);
        a.v_permlanex16_b32(2, 1, K0, K0);
        a.v_add_nc_u32(1, 256 + 2, 1);
        a.v_readlane_b32(4, 1, K0);
        a.v_readlane_b32(5, 1, K0 + 32);
        a.v_mov_b32(2, 5);
        a.v_add_nc_u32(6, 4, 2);
        a.s_mov_b64(EXEC, 2);
        // 7. HalfSum (Shape::Active(Op::AddH) -> v3)
        a.s_or_saveexec_b64(2, K_NEG1);
        a.v_cndmask_b32_vop3(1, K0, 256, 2);
        a.v_add_f16_dpp(1, 1, 1, 0x161);
        a.v_add_f16_dpp(1, 1, 1, 0x162);
        a.v_add_f16_dpp(1, 1, 1, 0x164);
        a.v_add_f16_dpp(1, 1, 1, 0x168);
        a.v_permlanex16_b32(2, 1, K0, K0);
        a.v_add_f16(1, 256 + 2, 1);
        a.v_readlane_b32(4, 1, K0);
        a.v_readlane_b32(5, 1, K0 + 32);
        a.v_mov_b32(2, 5);
        a.v_add_f16(3, 4, 2);
        a.s_mov_b64(EXEC, 2);
        // 8. WideBranch (st.wide branch at end of block 0 -> v9 phi at join)
        a.v_and_b32(8, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 8);
        a.s_cbranch_vccnz("arm2");
        a.v_mov_b32(9, K1);
        a.s_branch("join");
        a.label("arm2");
        a.v_mov_b32(9, K7);
        a.label("join");
        a.v_add_nc_u32(13, K0, 9);
        a.s_endpgm();

        let rsrc2 = (2 << 1) | (1 << 15);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 32,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2,
                threads: [group, 1, 1],
            }),
            code: a.finish(),
        };
        let p = crate::spill::build(&native).expect("ir build");
        let wide: HashSet<usize> = [0usize].into_iter().collect();
        let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
        assert!(st.wide.contains(&0));
        assert!(st.wave_any[0].is_some());
        let io = crate::io::raise(&p, &native).expect("io raise");
        let res =
            crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");

        let (rfl_b, rfl_i) = find_inst(&p, "v_readfirstlane_b32");
        let rfl_w = p.blocks[rfl_b].insts[rfl_i].write(Reg::S(10)).unwrap();
        let rls = find_all_insts(&p, "v_readlane_b32");
        let (rl_b, rl_i) = rls[0];
        let rl_w = p.blocks[rl_b].insts[rl_i].write(Reg::S(11)).unwrap();
        let (and_b, and_i) = find_inst(&p, "s_and_b64");
        let scc_w = p.blocks[and_b].insts[and_i].write(Reg::Scc).unwrap();
        assert!(st.scc_some.contains_key(&scc_w));
        let (bc_b, bc_i) = find_inst(&p, "s_bcnt1_i32_b64");
        let mask_lo = p.blocks[bc_b].insts[bc_i].read(Reg::S(18)).unwrap();
        let bc_w = p.blocks[bc_b].insts[bc_i].write(Reg::S(12)).unwrap();
        let (ds_b, ds_i) = find_inst(&p, "ds_read_b32");
        let ds_w = p.blocks[ds_b].insts[ds_i].write(Reg::V(15)).unwrap();

        let secs = wave::sections(&p, 0);
        let mut w_red = None;
        let mut w_half = None;
        for sec in secs.values() {
            for (&w, sh) in &sec.shapes {
                match sh {
                    Shape::Active(wave::Op::AddU, ..) => w_red = Some(w),
                    Shape::Active(wave::Op::AddH, ..) => w_half = Some(w),
                    _ => {}
                }
            }
        }
        let w_red = w_red.expect("WaveReduction output");
        let w_half = w_half.expect("HalfSum output");

        let adds = find_all_insts(&p, "v_add_nc_u32");
        let (join_b, join_add_i) = *adds.last().unwrap();
        let v9_phi = p.blocks[join_b].insts[join_add_i].read(Reg::V(9)).unwrap();

        All8Sites {
            native,
            p,
            st,
            io,
            res,
            rfl: (rfl_b, rfl_i, rfl_w),
            rl: (rl_b, rl_i, rl_w),
            ballot: (bc_b, mask_lo, bc_w),
            scc: (and_b, scc_w),
            ds: (ds_b, ds_w),
            wave_red: (0, w_red),
            half_sum: (0, w_half),
            wide_branch: (0, join_b, v9_phi),
        }
    }

    impl All8Sites {
        fn analyze(&self, group: u32, plan: &ExchangePlan) -> Uniformity {
            let ctx = Context {
                io: Some(&self.io),
                threads: Some([group, 1, 1]),
                native: Some(&self.native),
                res: Some(&self.res),
                own_bits: None,
                local: plan.local,
            };
            Uniformity::analyze(&self.p, &self.st, group, &ctx, plan).expect("analyze")
        }

        fn entries(&self) -> [(&'static str, SiteKey, Value, usize, Class); 8] {
            [
                (
                    "ReadFirstLane",
                    SiteKey::ReadFirstLane(self.rfl.0, self.rfl.1),
                    self.rfl.2,
                    self.rfl.0,
                    Class::WaveUniform,
                ),
                (
                    "ReadLane",
                    SiteKey::ReadLane(self.rl.0, self.rl.1),
                    self.rl.2,
                    self.rl.0,
                    Class::WaveUniform,
                ),
                (
                    "Ballot",
                    SiteKey::Ballot(self.ballot.1),
                    self.ballot.2,
                    self.ballot.0,
                    Class::WaveUniform,
                ),
                (
                    "SccWaveTest",
                    SiteKey::SccWaveTest(self.scc.1),
                    self.scc.1,
                    self.scc.0,
                    Class::WaveUniform,
                ),
                (
                    "WaveReduction",
                    SiteKey::WaveReduction(self.wave_red.1),
                    self.wave_red.1,
                    self.wave_red.0,
                    Class::WaveUniform,
                ),
                (
                    "HalfSum",
                    SiteKey::HalfSum(self.half_sum.1),
                    self.half_sum.1,
                    self.half_sum.0,
                    Class::WaveUniform,
                ),
                (
                    "WideBranch",
                    SiteKey::WideBranch(self.wide_branch.0),
                    self.wide_branch.2,
                    self.wide_branch.1,
                    Class::WaveUniform,
                ),
                (
                    "DsReadBlock",
                    SiteKey::DsReadBlock(self.ds.0),
                    self.ds.1,
                    self.ds.0,
                    Class::GroupUniform,
                ),
            ]
        }
    }

    #[test]
    fn plan_empty_gives_no_wave_wide_upgrades_under_split_wave() {
        for group in [64u32, 128] {
            let s = build_all_8_sites_shader(group);
            let plan = ExchangePlan::empty(64, 32, group, false);
            assert!(plan.split_wave());
            assert!(!plan.one_host_wave());
            let u = s.analyze(group, &plan);
            assert!(plan.verify_against(&u).is_ok());
            assert!(u.once_barrier(0));
            for (label, key, val, blk, _) in s.entries() {
                assert_eq!(plan.mode(key), SiteMode::None);
                assert!(!plan.is_wave_wide(key));
                assert!(!plan.is_halves_exchange(key));
                assert_eq!(
                    u.use_class(val, blk),
                    Class::PerLane,
                    "empty plan under split_wave (group={group}) must not upgrade {label}"
                );
            }
        }
    }

    #[test]
    fn plan_adding_one_key_upgrades_only_that_site_all_8_kinds() {
        // Under split_wave (group=64, 128): adding any single SiteKey with HalvesExchange
        // upgrades only that site and leaves all other 7 sites PerLane.
        for group in [64u32, 128] {
            let s = build_all_8_sites_shader(group);
            let entries = s.entries();
            for (k, &(label_k, key_k, val_k, blk_k, exp_k)) in entries.iter().enumerate() {
                let mut plan = ExchangePlan::empty(64, 32, group, false);
                if matches!(key_k, SiteKey::DsReadBlock(_)) {
                    plan.split_lds = true;
                }
                plan.sites.insert(key_k, SiteMode::HalvesExchange);
                let u = s.analyze(group, &plan);
                assert!(
                    plan.verify_against(&u).is_ok(),
                    "single-key plan for {label_k} (group={group}) must verify"
                );
                assert_eq!(
                    u.use_class(val_k, blk_k),
                    exp_k,
                    "adding {label_k} (group={group}) must upgrade its own site to {exp_k:?}"
                );
                for (j, &(label_j, _, val_j, blk_j, _)) in entries.iter().enumerate() {
                    if j != k {
                        assert_eq!(
                            u.use_class(val_j, blk_j),
                            Class::PerLane,
                            "adding {label_k} (group={group}) must not upgrade unrelated site {label_j}"
                        );
                    }
                }
            }
        }

        // Under OneHostWave (group=32): each of the 6 one-host-wave kinds upgrades only itself.
        {
            let s = build_all_8_sites_shader(32);
            let entries = s.entries();
            for (k, &(label_k, key_k, val_k, blk_k, exp_k)) in entries.iter().enumerate() {
                if matches!(key_k, SiteKey::HalfSum(_) | SiteKey::WideBranch(_)) {
                    continue;
                }
                let mut plan = ExchangePlan::empty(64, 32, 32, false);
                plan.sites.insert(key_k, SiteMode::OneHostWave);
                let u = s.analyze(32, &plan);
                assert!(
                    plan.verify_against(&u).is_ok(),
                    "OneHostWave single-key plan for {label_k} must verify"
                );
                assert_eq!(u.use_class(val_k, blk_k), exp_k);
                for (j, &(label_j, _, val_j, blk_j, _)) in entries.iter().enumerate() {
                    if j != k {
                        assert_eq!(
                            u.use_class(val_j, blk_j),
                            Class::PerLane,
                            "OneHostWave {label_k} must not upgrade {label_j}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn once_barrier_wave32_uses_single_console_wave() {
        let mut a = Asm::new();
        // WaveUniform branch -> wave_b (once_wave = true, once_group = false)
        a.s_get_waveid_in_workgroup(4);
        a.s_cmp_eq_u32(4, K0 as u8);
        a.s_cbranch_scc0("after_wave");
        a.v_mov_b32(2, K7); // wave_b
        a.label("after_wave");
        // PerLane branch -> lane_b (once_wave = false, once_group = false)
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_cbranch_vccz("after_lane");
        a.v_mov_b32(3, K42); // lane_b
        a.label("after_lane");
        a.s_endpgm();
        let code = a.finish();

        // p.wave64 == false (console_wave = 32):
        //   group=32 -> once_wave (true in wave_b)
        //   group=64 -> once_group (false in wave_b; two console waves!)
        //   group=0  -> once_group (false in wave_b; unknown group size)
        for (group, expect_single, expect_wave_b_barrier) in [
            (32u32, true, true),
            (64u32, false, false),
            (0u32, false, false),
        ] {
            let threads = if group == 0 { [64, 1, 1] } else { [group, 1, 1] };
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 16,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2 << 1,
                    threads,
                }),
                code: code.clone(),
            };
            let p = crate::spill::build(&native).expect("ir build");
            assert!(!p.wave64);
            let st = crate::structure::structure(&p).expect("structure");
            let io = crate::io::raise(&p, &native).expect("io raise");
            let res =
                crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
            let movs = find_all_insts(&p, "v_mov_b32");
            assert_eq!(movs.len(), 2);
            let wave_b = movs[0].0;
            let lane_b = movs[1].0;

            let plan = ExchangePlan::empty(32, 32, group, false);
            assert_eq!(plan.single_console_wave(), expect_single);
            assert!(!plan.split_wave());
            let ctx = Context {
                io: Some(&io),
                threads: if group == 0 { None } else { Some(threads) },
                native: Some(&native),
                res: Some(&res),
                own_bits: None,
                local: false,
            };
            let u = Uniformity::analyze(&p, &st, group, &ctx, &plan).expect("analyze");
            assert!(plan.verify_against(&u).is_ok());
            assert_eq!(u.single_console_wave(), expect_single);
            assert!(u.once_wave(0));
            assert!(u.once_group(0));
            assert!(u.once_barrier(0));
            assert!(u.once_wave(wave_b));
            assert!(!u.once_group(wave_b));
            assert_eq!(
                u.once_barrier(wave_b),
                expect_wave_b_barrier,
                "wave32 group={group}: once_barrier(wave_b) must be {expect_wave_b_barrier}"
            );
            assert!(!u.once_wave(lane_b));
            assert!(!u.once_group(lane_b));
            assert!(!u.once_barrier(lane_b));
        }

        // Cross-check p.wave64 == true with group=0 (unknown -> once_group) vs group=64 (once_wave)
        for (group, expect_single, expect_wave_b_barrier) in [
            (64u32, true, true),
            (128u32, false, false),
            (0u32, false, false),
        ] {
            let threads = if group == 0 { [64, 1, 1] } else { [group, 1, 1] };
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: true,
                vgprs: 16,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2 << 1,
                    threads,
                }),
                code: code.clone(),
            };
            let p = crate::spill::build(&native).expect("ir build");
            let st = crate::structure::structure(&p).expect("structure");
            let io = crate::io::raise(&p, &native).expect("io raise");
            let res =
                crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
            let movs = find_all_insts(&p, "v_mov_b32");
            let wave_b = movs[0].0;
            let plan = ExchangePlan::empty(64, 32, group, false);
            let ctx = Context {
                io: Some(&io),
                threads: if group == 0 { None } else { Some(threads) },
                native: Some(&native),
                res: Some(&res),
                own_bits: None,
                local: false,
            };
            let u = Uniformity::analyze(&p, &st, group, &ctx, &plan).expect("analyze");
            assert_eq!(u.single_console_wave(), expect_single);
            assert_eq!(
                u.once_barrier(wave_b),
                expect_wave_b_barrier,
                "wave64 group={group}: once_barrier(wave_b) must be {expect_wave_b_barrier}"
            );
        }
    }

    fn assert_plan_monotone(
        label: &str,
        p_a: &ExchangePlan,
        u_a: &Uniformity,
        p_b: &ExchangePlan,
        u_b: &Uniformity,
    ) {
        // Verify P_a ⊑ P_b
        assert!(!p_a.split_lds || p_b.split_lds, "{label}: P_a.split_lds requires P_b.split_lds");
        for (&k, &m) in &p_a.sites {
            if m != SiteMode::None {
                assert!(p_b.is_wave_wide(k), "{label}: P_a site {k:?} must be wave-wide in P_b");
            }
        }
        assert_eq!(u_a.val_class.len(), u_b.val_class.len());
        for (v, (&ca, &cb)) in u_a.val_class.iter().zip(&u_b.val_class).enumerate() {
            assert!(
                cb <= ca,
                "{label}: val_class[{v}] regressed from {ca:?} to {cb:?}"
            );
        }
        for (d, (&da, &db)) in u_a.branch_div.iter().zip(&u_b.branch_div).enumerate() {
            assert!(
                db <= da,
                "{label}: branch_div[{d}] regressed from {da:?} to {db:?}"
            );
        }
        for (l, (&la, &lb)) in u_a.loop_exit_div.iter().zip(&u_b.loop_exit_div).enumerate() {
            assert!(
                lb <= la,
                "{label}: loop_exit_div[{l}] regressed from {la:?} to {lb:?}"
            );
        }
        for b in 0..u_a.once_wave.len() {
            assert!(
                u_b.once_wave(b) >= u_a.once_wave(b),
                "{label}: once_wave[{b}] regressed from true to false"
            );
            assert!(
                u_b.once_group(b) >= u_a.once_group(b),
                "{label}: once_group[{b}] regressed from true to false"
            );
            assert!(
                u_b.once_barrier(b) >= u_a.once_barrier(b),
                "{label}: once_barrier[{b}] regressed from true to false"
            );
        }
    }

    #[test]
    fn plan_monotonicity_across_structured_programs() {
        // Program 1: all 8 site kinds under group=64 and group=128, growing chain P_0 ⊑ ... ⊑ P_8.
        for group in [64u32, 128] {
            let s = build_all_8_sites_shader(group);
            let entries = s.entries();
            let mut chain: Vec<(ExchangePlan, Uniformity)> = Vec::new();
            let mut cur = ExchangePlan::empty(64, 32, group, false);
            let u0 = s.analyze(group, &cur);
            assert!(cur.verify_against(&u0).is_ok());
            chain.push((cur.clone(), u0));
            for &(_, key, _, _, _) in &entries {
                if matches!(key, SiteKey::DsReadBlock(_)) {
                    cur.split_lds = true;
                }
                cur.sites.insert(key, SiteMode::HalvesExchange);
                let uk = s.analyze(group, &cur);
                assert!(cur.verify_against(&uk).is_ok());
                chain.push((cur.clone(), uk));
            }
            for i in 0..chain.len() {
                for j in (i + 1)..chain.len() {
                    assert_plan_monotone(
                        &format!("prog1(group={group}, P_{i}<=P_{j})"),
                        &chain[i].0,
                        &chain[i].1,
                        &chain[j].0,
                        &chain[j].1,
                    );
                }
            }
            // Non-vacuous check: P_8 strictly improves val_class over P_0 on all 8 sites.
            let (_, ref u_first) = chain[0];
            let (_, ref u_last) = *chain.last().unwrap();
            for (label, _, val, blk, exp) in entries {
                assert_eq!(u_first.use_class(val, blk), Class::PerLane);
                assert_eq!(u_last.use_class(val, blk), exp, "P_8 must upgrade {label}");
            }
        }

        // Program 2: multi-stage chain (v_readfirstlane -> branch -> v_readlane -> branch -> ds_read)
        // where upgrading earlier sites unlocks once_barrier in downstream blocks.
        {
            let mut a = Asm::new();
            a.v_add_nc_u32(5, K1, 0); // PerLane VGPR v5
            a.v_mov_b32(2, K0); // uniform LDS addr
            a.v_readfirstlane_b32(4, 0);
            a.s_cmp_eq_u32(4, K0 as u8);
            a.s_cbranch_scc0("done");
            // stage 1 block
            a.v_readlane_b32(6, 5, K0);
            a.s_cmp_eq_u32(6, K1 as u8);
            a.s_cbranch_scc0("done");
            // stage 2 block
            a.ds_read_b32(3, 2);
            a.label("done");
            a.s_endpgm();

            let rsrc2 = (2 << 1) | (1 << 15);
            let b = build_cs([64, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
            let (rfl_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let (rl_b, rl_i) = find_inst(&b.p, "v_readlane_b32");
            let (ds_b, ds_i) = find_inst(&b.p, "ds_read_b32");
            let ds_v3 = b.p.blocks[ds_b].insts[ds_i].write(Reg::V(3)).unwrap();

            let p0 = ExchangePlan::empty(64, 32, 64, false);
            let u0 = analyze_with_plan(&b, &p0);
            assert!(p0.verify_against(&u0).is_ok());
            assert!(!u0.once_barrier(rl_b));
            assert!(!u0.once_barrier(ds_b));

            let mut p1 = p0.clone();
            p1.sites
                .insert(SiteKey::ReadFirstLane(rfl_b, rfl_i), SiteMode::HalvesExchange);
            let u1 = analyze_with_plan(&b, &p1);
            assert!(p1.verify_against(&u1).is_ok());
            assert!(u1.once_barrier(rl_b), "P_1 unlocks once_barrier at stage 1");
            assert!(!u1.once_barrier(ds_b));

            let mut p2 = p1.clone();
            p2.sites
                .insert(SiteKey::ReadLane(rl_b, rl_i), SiteMode::HalvesExchange);
            let u2 = analyze_with_plan(&b, &p2);
            assert!(p2.verify_against(&u2).is_ok());
            assert!(u2.once_barrier(ds_b), "P_2 unlocks once_barrier at stage 2");
            assert_eq!(u2.use_class(ds_v3, ds_b), Class::PerLane);

            let mut p3 = p2.clone();
            p3.split_lds = true;
            p3.sites
                .insert(SiteKey::DsReadBlock(ds_b), SiteMode::HalvesExchange);
            let u3 = analyze_with_plan(&b, &p3);
            assert!(p3.verify_against(&u3).is_ok());
            assert_eq!(u3.use_class(ds_v3, ds_b), Class::WaveUniform);

            let steps = [(&p0, &u0), (&p1, &u1), (&p2, &u2), (&p3, &u3)];
            for i in 0..steps.len() {
                for j in (i + 1)..steps.len() {
                    assert_plan_monotone(
                        &format!("prog2(P_{i}<=P_{j})"),
                        steps[i].0,
                        steps[i].1,
                        steps[j].0,
                        steps[j].1,
                    );
                }
            }
        }

        // Program 3: ds_read -> v_readfirstlane loop (latching / diamond monotonicity).
        for group in [64u32, 128] {
            let mut a = Asm::new();
            a.s_mov_b32(4, K0 as u8);
            a.v_mov_b32(2, K0);
            a.label("H");
            a.ds_read_b32(3, 2);
            a.v_readfirstlane_b32(5, 3);
            a.s_add_u32(4, 4, K1 as u8);
            a.s_cmp_lt_u32(4, K4 as u8);
            a.s_cbranch_scc1("H");
            a.s_endpgm();

            let rsrc2 = (2 << 1) | (1 << 15);
            let b = build_cs([group, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
            let (h, ds_i) = find_inst(&b.p, "ds_read_b32");
            let (_, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let s5 = b.p.blocks[h].insts[rfl_i].write(Reg::S(5)).unwrap();
            let v3 = b.p.blocks[h].insts[ds_i].write(Reg::V(3)).unwrap();

            let p0 = ExchangePlan::empty(64, 32, group, false);
            let mut p_rfl = p0.clone();
            p_rfl
                .sites
                .insert(SiteKey::ReadFirstLane(h, rfl_i), SiteMode::HalvesExchange);
            let mut p_ds = p0.clone();
            p_ds.split_lds = true;
            p_ds.sites
                .insert(SiteKey::DsReadBlock(h), SiteMode::HalvesExchange);
            let mut p_both = p_rfl.clone();
            p_both.split_lds = true;
            p_both
                .sites
                .insert(SiteKey::DsReadBlock(h), SiteMode::HalvesExchange);

            let u0 = analyze_with_plan(&b, &p0);
            let u_rfl = analyze_with_plan(&b, &p_rfl);
            let u_ds = analyze_with_plan(&b, &p_ds);
            let u_both = analyze_with_plan(&b, &p_both);
            assert!(p0.verify_against(&u0).is_ok());
            assert!(p_rfl.verify_against(&u_rfl).is_ok());
            assert!(p_ds.verify_against(&u_ds).is_ok());
            assert!(p_both.verify_against(&u_both).is_ok());

            assert_plan_monotone("prog3(p0<=p_rfl)", &p0, &u0, &p_rfl, &u_rfl);
            assert_plan_monotone("prog3(p0<=p_ds)", &p0, &u0, &p_ds, &u_ds);
            assert_plan_monotone("prog3(p_rfl<=p_both)", &p_rfl, &u_rfl, &p_both, &u_both);
            assert_plan_monotone("prog3(p_ds<=p_both)", &p_ds, &u_ds, &p_both, &u_both);
            assert_eq!(u0.use_class(s5, h), Class::PerLane);
            assert_eq!(u_rfl.use_class(s5, h), Class::WaveUniform);
            assert_eq!(u_both.use_class(v3, h), Class::GroupUniform);
            assert_eq!(u_both.use_class(s5, h), Class::GroupUniform);
        }

        // Program 4: loop with widened latch (WideBranch lowers loop_exit_div and unlocks once_wave).
        {
            let mut a = Asm::new();
            a.v_mov_b32(1, K0);
            a.label("H");
            a.v_add_nc_u32(1, K1, 1);
            a.v_cmp_lt_u32_vcc(256 + 1, 0);
            a.s_cbranch_vccnz("H");
            a.v_readfirstlane_b32(4, 1);
            a.s_endpgm();

            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: true,
                vgprs: 16,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2 << 1,
                    threads: [64, 1, 1],
                }),
                code: a.finish(),
            };
            let p = crate::spill::build(&native).expect("ir build");
            let (h, _) = find_inst(&p, "v_add_nc_u32");
            let (exit_b, rfl_i) = find_inst(&p, "v_readfirstlane_b32");
            let v1_at_exit = p.blocks[exit_b].insts[rfl_i].read(Reg::V(1)).unwrap();
            let wide: HashSet<usize> = [h].into_iter().collect();
            let st = crate::structure::structure_wide(&p, &wide).expect("structure_wide");
            let io = crate::io::raise(&p, &native).expect("io raise");
            let res =
                crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
            let ctx = Context {
                io: Some(&io),
                threads: Some([64, 1, 1]),
                native: Some(&native),
                res: Some(&res),
                own_bits: None,
                local: false,
            };

            let p0 = ExchangePlan::empty(64, 32, 64, false);
            let mut p1 = p0.clone();
            p1.sites.insert(SiteKey::WideBranch(h), SiteMode::HalvesExchange);
            let u0 = Uniformity::analyze(&p, &st, 64, &ctx, &p0).expect("u0");
            let u1 = Uniformity::analyze(&p, &st, 64, &ctx, &p1).expect("u1");
            assert!(p0.verify_against(&u0).is_ok());
            assert!(p1.verify_against(&u1).is_ok());
            assert_plan_monotone("prog4(p0<=p1)", &p0, &u0, &p1, &u1);
            assert!(!u0.once_barrier(h));
            assert!(u1.once_barrier(h));
            assert_eq!(u0.use_class(v1_at_exit, exit_b), Class::PerLane);
            assert_eq!(u1.use_class(v1_at_exit, exit_b), Class::WaveUniform);
        }
    }

    #[test]
    fn plan_verify_against_rejects_inconsistent_plans() {
        // 1. Geometry mismatches (console_wave, group, local) and local-mode wave-wide sites.
        {
            let s = build_all_8_sites_shader(64);
            let p_ok = ExchangePlan::empty(64, 32, 64, false);
            let u = s.analyze(64, &p_ok);
            assert!(p_ok.verify_against(&u).is_ok());

            // Explicit SiteMode::None entry is harmless and accepted.
            let mut p_explicit_none = p_ok.clone();
            p_explicit_none
                .sites
                .insert(SiteKey::ReadFirstLane(s.rfl.0, s.rfl.1), SiteMode::None);
            assert!(p_explicit_none.verify_against(&u).is_ok());

            // Mismatched console_wave / group / local.
            let mut p_cw = p_ok.clone();
            p_cw.console_wave = 32;
            assert!(p_cw.verify_against(&u).is_err());

            let mut p_grp = p_ok.clone();
            p_grp.group = 128;
            assert!(p_grp.verify_against(&u).is_err());

            let mut p_loc = p_ok.clone();
            p_loc.local = true;
            assert!(p_loc.verify_against(&u).is_err());

            // Wave-wide site when local == true.
            let p_local_empty = ExchangePlan::empty(64, 32, 64, true);
            let u_local = s.analyze(64, &p_local_empty);
            assert!(p_local_empty.verify_against(&u_local).is_ok());
            let mut p_local_bad = p_local_empty.clone();
            p_local_bad
                .sites
                .insert(SiteKey::ReadFirstLane(s.rfl.0, s.rfl.1), SiteMode::HalvesExchange);
            assert!(p_local_bad.verify_against(&u_local).is_err());

            // OneHostWave under split_wave.
            let mut p_ohw_split = p_ok.clone();
            p_ohw_split
                .sites
                .insert(SiteKey::ReadFirstLane(s.rfl.0, s.rfl.1), SiteMode::OneHostWave);
            assert!(p_ohw_split.verify_against(&u).is_err());

            // Unknown / wrong-kind / out-of-range site targets.
            let mut p_bad_rfl = p_ok.clone();
            p_bad_rfl
                .sites
                .insert(SiteKey::ReadFirstLane(0, 999), SiteMode::HalvesExchange);
            assert!(p_bad_rfl.verify_against(&u).is_err());

            let mut p_bad_rl = p_ok.clone();
            p_bad_rl
                .sites
                .insert(SiteKey::ReadLane(0, 999), SiteMode::HalvesExchange);
            assert!(p_bad_rl.verify_against(&u).is_err());

            let mut p_bad_bal = p_ok.clone();
            p_bad_bal
                .sites
                .insert(SiteKey::Ballot(s.rfl.2), SiteMode::HalvesExchange);
            assert!(p_bad_bal.verify_against(&u).is_err());

            let mut p_bad_red = p_ok.clone();
            p_bad_red
                .sites
                .insert(SiteKey::WaveReduction(s.half_sum.1), SiteMode::HalvesExchange);
            assert!(p_bad_red.verify_against(&u).is_err());

            let mut p_bad_half = p_ok.clone();
            p_bad_half
                .sites
                .insert(SiteKey::HalfSum(s.wave_red.1), SiteMode::HalvesExchange);
            assert!(p_bad_half.verify_against(&u).is_err());

            let mut p_bad_ds = p_ok.clone();
            p_bad_ds
                .sites
                .insert(SiteKey::DsReadBlock(999), SiteMode::HalvesExchange);
            assert!(p_bad_ds.verify_against(&u).is_err());
        }

        // 2. HalvesExchange without split_wave (group=32, group=0, and wave32 group=64),
        //    plus WideBranch on one host wave and HalfSum on wave32 / non-64-aligned group.
        {
            let s32 = build_all_8_sites_shader(32);
            let p32 = ExchangePlan::empty(64, 32, 32, false);
            let u32 = s32.analyze(32, &p32);
            assert!(p32.verify_against(&u32).is_ok());

            let mut p_he_on_32 = p32.clone();
            p_he_on_32
                .sites
                .insert(SiteKey::ReadFirstLane(s32.rfl.0, s32.rfl.1), SiteMode::HalvesExchange);
            assert!(p_he_on_32.verify_against(&u32).is_err());

            let mut p_wb_on_32 = p32.clone();
            p_wb_on_32
                .sites
                .insert(SiteKey::WideBranch(s32.wide_branch.0), SiteMode::OneHostWave);
            assert!(p_wb_on_32.verify_against(&u32).is_err());

            let mut p_hs_on_32 = p32.clone();
            p_hs_on_32
                .sites
                .insert(SiteKey::HalfSum(s32.half_sum.1), SiteMode::OneHostWave);
            assert!(p_hs_on_32.verify_against(&u32).is_err());

            // group=0 with HalvesExchange
            let p0 = ExchangePlan::empty(64, 32, 0, false);
            let u0 = s32.analyze(0, &p0);
            let mut p0_bad = p0.clone();
            p0_bad
                .sites
                .insert(SiteKey::ReadFirstLane(s32.rfl.0, s32.rfl.1), SiteMode::HalvesExchange);
            assert!(p0_bad.verify_against(&u0).is_err());
            let mut p0_hs = p0.clone();
            p0_hs
                .sites
                .insert(SiteKey::HalfSum(s32.half_sum.1), SiteMode::HalvesExchange);
            assert!(p0_hs.verify_against(&u0).is_err());

            // p.wave64 == false (console_wave=32, group=64): HalfSum and HalvesExchange rejected.
            let mut a = Asm::new();
            a.v_readfirstlane_b32(4, 0);
            a.s_endpgm();
            let native_w32 = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 16,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2 << 1,
                    threads: [64, 1, 1],
                }),
                code: a.finish(),
            };
            let pw32 = crate::spill::build(&native_w32).expect("ir");
            let stw32 = crate::structure::structure(&pw32).expect("st");
            let iow32 = crate::io::raise(&pw32, &native_w32).expect("io");
            let resw32 = crate::resource::track(&pw32, &native_w32.layout, native_w32.stage, Some(&stw32))
                .expect("res");
            let ctx_w32 = Context {
                io: Some(&iow32),
                threads: Some([64, 1, 1]),
                native: Some(&native_w32),
                res: Some(&resw32),
                own_bits: None,
                local: false,
            };
            let plan_w32 = ExchangePlan::empty(32, 32, 64, false);
            let uw32 = Uniformity::analyze(&pw32, &stw32, 64, &ctx_w32, &plan_w32).expect("uw32");
            assert!(plan_w32.verify_against(&uw32).is_ok());

            let mut p_w32_hs = plan_w32.clone();
            p_w32_hs
                .sites
                .insert(SiteKey::HalfSum(Value(0)), SiteMode::OneHostWave);
            assert!(p_w32_hs.verify_against(&uw32).is_err());

            let (rfl_b, rfl_i) = find_inst(&pw32, "v_readfirstlane_b32");
            let mut p_w32_he = plan_w32.clone();
            p_w32_he
                .sites
                .insert(SiteKey::ReadFirstLane(rfl_b, rfl_i), SiteMode::HalvesExchange);
            assert!(p_w32_he.verify_against(&uw32).is_err());
        }

        // 3. ReadLane with PerLane lane index is rejected.
        {
            let mut a = Asm::new();
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("arm2");
            a.s_mov_b32(4, K0 as u8);
            a.s_branch("join");
            a.label("arm2");
            a.s_mov_b32(4, K1 as u8);
            a.label("join");
            a.v_readlane_b32(5, 0, 4); // PerLane lane index s4
            a.s_endpgm();

            let b = build_simple_cs([64, 1, 1], 2, a.finish());
            let (rl_b, rl_i) = find_inst(&b.p, "v_readlane_b32");
            let mut plan = ExchangePlan::empty(64, 32, 64, false);
            plan.sites
                .insert(SiteKey::ReadLane(rl_b, rl_i), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(
                plan.verify_against(&u).is_err(),
                "verify_against must reject ReadLane with PerLane lane index"
            );
        }

        // 4. Every HalvesExchange site in a !once_barrier block is rejected (and DsReadBlock
        //    in a !once_barrier block is rejected even under OneHostWave).
        {
            let mut a = Asm::new();
            // Outer PerLane branch so inner_b has !once_barrier
            a.v_and_b32(11, K2, 0);
            a.v_cmp_ne_u32_vcc(K0, 11);
            a.s_cbranch_vccz("outer_skip");
            // inner_b: all 8 site kinds
            a.v_readfirstlane_b32(10, 0);
            a.v_add_nc_u32(5, K1, 0);
            a.v_readlane_b32(11, 5, K0);
            a.v_cmp_ne_u32_vcc(K0, 0);
            a.s_and_b64(18, EXEC, VCC);
            a.s_bcnt1_i32_b64(12, 18);
            a.v_mov_b32(14, K0);
            a.ds_read_b32(15, 14);
            // WaveReduction
            a.s_or_saveexec_b64(2, K_NEG1);
            a.v_cndmask_b32_vop3(1, K0, 256, 2);
            a.v_add_nc_u32_dpp(1, 1, 1, 0x161);
            a.v_add_nc_u32_dpp(1, 1, 1, 0x162);
            a.v_add_nc_u32_dpp(1, 1, 1, 0x164);
            a.v_add_nc_u32_dpp(1, 1, 1, 0x168);
            a.v_permlanex16_b32(2, 1, K0, K0);
            a.v_add_nc_u32(1, 256 + 2, 1);
            a.v_readlane_b32(4, 1, K0);
            a.v_readlane_b32(5, 1, K0 + 32);
            a.v_mov_b32(2, 5);
            a.v_add_nc_u32(6, 4, 2);
            a.s_mov_b64(EXEC, 2);
            // HalfSum
            a.s_or_saveexec_b64(2, K_NEG1);
            a.v_cndmask_b32_vop3(1, K0, 256, 2);
            a.v_add_f16_dpp(1, 1, 1, 0x161);
            a.v_add_f16_dpp(1, 1, 1, 0x162);
            a.v_add_f16_dpp(1, 1, 1, 0x164);
            a.v_add_f16_dpp(1, 1, 1, 0x168);
            a.v_permlanex16_b32(2, 1, K0, K0);
            a.v_add_f16(1, 256 + 2, 1);
            a.v_readlane_b32(4, 1, K0);
            a.v_readlane_b32(5, 1, K0 + 32);
            a.v_mov_b32(2, 5);
            a.v_add_f16(3, 4, 2);
            a.s_mov_b64(EXEC, 2);
            // Inner st.wide branch
            a.v_and_b32(8, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 8);
            a.s_cbranch_vccnz("arm2");
            a.v_mov_b32(9, K1);
            a.s_branch("inner_join");
            a.label("arm2");
            a.v_mov_b32(9, K7);
            a.label("inner_join");
            a.v_add_nc_u32(13, K0, 9);
            a.label("outer_skip");
            a.s_endpgm();
            let code = a.finish();

            let rsrc2 = (2 << 1) | (1 << 15);
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: true,
                vgprs: 32,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2,
                    threads: [64, 1, 1],
                }),
                code: code.clone(),
            };
            let p = crate::spill::build(&native).expect("ir");
            let (inner_b, rfl_i) = find_inst(&p, "v_readfirstlane_b32");
            let wide: HashSet<usize> = [inner_b].into_iter().collect();
            let st = crate::structure::structure_wide(&p, &wide).expect("st");
            let io = crate::io::raise(&p, &native).expect("io");
            let res =
                crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("res");
            let ctx = Context {
                io: Some(&io),
                threads: Some([64, 1, 1]),
                native: Some(&native),
                res: Some(&res),
                own_bits: None,
                local: false,
            };

            let rls = find_all_insts(&p, "v_readlane_b32");
            let (rl_b, rl_i) = rls[0];
            let (and_b, and_i) = find_inst(&p, "s_and_b64");
            let scc_w = p.blocks[and_b].insts[and_i].write(Reg::Scc).unwrap();
            let (bc_b, bc_i) = find_inst(&p, "s_bcnt1_i32_b64");
            let mask_lo = p.blocks[bc_b].insts[bc_i].read(Reg::S(18)).unwrap();
            let secs = wave::sections(&p, inner_b);
            let mut w_red = None;
            let mut w_half = None;
            for sec in secs.values() {
                for (&w, sh) in &sec.shapes {
                    match sh {
                        Shape::Active(wave::Op::AddU, ..) => w_red = Some(w),
                        Shape::Active(wave::Op::AddH, ..) => w_half = Some(w),
                        _ => {}
                    }
                }
            }

            let bad_keys = [
                SiteKey::ReadFirstLane(inner_b, rfl_i),
                SiteKey::ReadLane(rl_b, rl_i),
                SiteKey::Ballot(mask_lo),
                SiteKey::SccWaveTest(scc_w),
                SiteKey::WaveReduction(w_red.unwrap()),
                SiteKey::HalfSum(w_half.unwrap()),
                SiteKey::WideBranch(inner_b),
                SiteKey::DsReadBlock(inner_b),
            ];
            let base = ExchangePlan::empty(64, 32, 64, false);
            let u_base = Uniformity::analyze(&p, &st, 64, &ctx, &base).expect("u_base");
            assert!(!u_base.once_barrier(inner_b));
            for key in bad_keys {
                let mut bad = base.clone();
                bad.sites.insert(key, SiteMode::HalvesExchange);
                let u_bad = Uniformity::analyze(&p, &st, 64, &ctx, &bad).expect("u_bad");
                assert!(
                    bad.verify_against(&u_bad).is_err(),
                    "verify_against must reject HalvesExchange {key:?} in !once_barrier block"
                );
            }

            // DsReadBlock in !once_barrier block is also rejected under OneHostWave (group=32).
            let native32 = NativeProgram {
                stage: HwStage::Cs,
                wave64: true,
                vgprs: 32,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2,
                    threads: [32, 1, 1],
                }),
                code,
            };
            let p32 = crate::spill::build(&native32).expect("ir32");
            let st32 = crate::structure::structure(&p32).expect("st32");
            let io32 = crate::io::raise(&p32, &native32).expect("io32");
            let res32 = crate::resource::track(&p32, &native32.layout, native32.stage, Some(&st32))
                .expect("res32");
            let ctx32 = Context {
                io: Some(&io32),
                threads: Some([32, 1, 1]),
                native: Some(&native32),
                res: Some(&res32),
                own_bits: None,
                local: false,
            };
            let mut bad_ds32 = ExchangePlan::empty(64, 32, 32, false);
            bad_ds32
                .sites
                .insert(SiteKey::DsReadBlock(inner_b), SiteMode::OneHostWave);
            let u32 = Uniformity::analyze(&p32, &st32, 32, &ctx32, &bad_ds32).expect("u32");
            assert!(!u32.once_barrier(inner_b));
            assert!(
                bad_ds32.verify_against(&u32).is_err(),
                "verify_against must reject OneHostWave DsReadBlock in !once_barrier block"
            );
        }
    }

    #[test]
    fn m1_ds_read_halves_exchange_requires_split_lds() {
        let mut a = Asm::new();
        a.v_mov_b32(2, K0);
        a.ds_read_b32(3, 2);
        a.s_endpgm();
        let rsrc2 = (2 << 1) | (1 << 15);
        let b = build_cs([128, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
        let (ds_b, ds_i) = find_inst(&b.p, "ds_read_b32");
        let v3 = b.p.blocks[ds_b].insts[ds_i].write(Reg::V(3)).unwrap();

        let mut plan = ExchangePlan::empty(64, 32, 128, false);
        // split_lds remains false while DsReadBlock is set to HalvesExchange.
        plan.sites
            .insert(SiteKey::DsReadBlock(ds_b), SiteMode::HalvesExchange);
        let u = analyze_with_plan(&b, &plan);
        assert_eq!(
            u.use_class(v3, ds_b),
            Class::PerLane,
            "analyze must not upgrade ds_read via HalvesExchange when split_lds is false"
        );
        assert!(
            plan.verify_against(&u).is_err(),
            "verify_against must reject DsReadBlock(HalvesExchange) when split_lds is false"
        );

        // With split_lds == true, both analyze and verify_against accept it.
        plan.split_lds = true;
        let u_ok = analyze_with_plan(&b, &plan);
        assert!(plan.verify_against(&u_ok).is_ok());
        assert_eq!(u_ok.use_class(v3, ds_b), Class::GroupUniform);
    }

    #[test]
    fn m2_wide_branch_one_host_wave_native_vs_split_host() {
        let make_wide_shader = |wave64: bool, group: u32| {
            let mut a = Asm::new();
            a.v_and_b32(1, K1, 0);
            a.v_cmp_ne_u32_vcc(K0, 1);
            a.s_cbranch_vccnz("arm2");
            a.v_mov_b32(2, K1);
            a.s_branch("join");
            a.label("arm2");
            a.v_mov_b32(2, K7);
            a.label("join");
            a.v_add_nc_u32(3, K0, 2);
            a.s_endpgm();

            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64,
                vgprs: 16,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2 << 1,
                    threads: [group, 1, 1],
                }),
                code: a.finish(),
            };
            let p = crate::spill::build(&native).expect("ir");
            let wide: HashSet<usize> = [0].into_iter().collect();
            let st = crate::structure::structure_wide(&p, &wide).expect("st");
            let io = crate::io::raise(&p, &native).expect("io");
            let res =
                crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("res");
            let (join_b, add_i) = find_inst(&p, "v_add_nc_u32");
            let v3 = p.blocks[join_b].insts[add_i].write(Reg::V(3)).unwrap();
            (native, p, st, io, res, join_b, v3)
        };

        // Native hosts (console_wave <= host_wave): OneHostWave WideBranch is valid.
        for (wave64, cw, hw, group) in [
            (true, 64u32, 64u32, 64u32),
            (true, 64, 64, 32),
            (true, 64, 64, 128),
            (false, 32, 32, 32),
            (false, 32, 32, 64),
            (false, 32, 64, 32),
        ] {
            let (native, p, st, io, res, join_b, v3) = make_wide_shader(wave64, group);
            let ctx = Context {
                io: Some(&io),
                threads: Some([group, 1, 1]),
                native: Some(&native),
                res: Some(&res),
                own_bits: None,
                local: false,
            };
            let mut plan = ExchangePlan::empty(cw, hw, group, false);
            plan.sites.insert(SiteKey::WideBranch(0), SiteMode::OneHostWave);
            let u = Uniformity::analyze(&p, &st, group, &ctx, &plan).expect("analyze");
            assert!(
                plan.verify_against(&u).is_ok(),
                "native WideBranch(OneHostWave) cw={cw} hw={hw} group={group} must be accepted"
            );
            assert_eq!(u.use_class(v3, join_b), Class::WaveUniform);
        }

        // Split host with one host wave (cw=64, hw=32, group<=32): lowering refuses wave_wide.
        for group in [16u32, 32] {
            let (native, p, st, io, res, _, _) = make_wide_shader(true, group);
            let ctx = Context {
                io: Some(&io),
                threads: Some([group, 1, 1]),
                native: Some(&native),
                res: Some(&res),
                own_bits: None,
                local: false,
            };
            let mut plan = ExchangePlan::empty(64, 32, group, false);
            plan.sites.insert(SiteKey::WideBranch(0), SiteMode::OneHostWave);
            let u = Uniformity::analyze(&p, &st, group, &ctx, &plan).expect("analyze");
            assert!(
                plan.verify_against(&u).is_err(),
                "split-host one_host_wave WideBranch(OneHostWave) cw=64 hw=32 group={group} must be rejected"
            );
        }
    }

    #[test]
    fn l4_half_sum_one_host_wave_requires_once_wave() {
        // 1. HalfSum inside a PerLane (!once_wave) branch must be rejected under OneHostWave.
        {
            let mut a = Asm::new();
            a.v_and_b32(11, K2, 0);
            a.v_cmp_ne_u32_vcc(K0, 11);
            a.s_cbranch_vccz("skip");
            a.s_or_saveexec_b64(2, K_NEG1);
            a.v_cndmask_b32_vop3(1, K0, 256, 2);
            a.v_add_f16_dpp(1, 1, 1, 0x161);
            a.v_add_f16_dpp(1, 1, 1, 0x162);
            a.v_add_f16_dpp(1, 1, 1, 0x164);
            a.v_add_f16_dpp(1, 1, 1, 0x168);
            a.v_permlanex16_b32(2, 1, K0, K0);
            a.v_add_f16(1, 256 + 2, 1);
            a.v_readlane_b32(4, 1, K0);
            a.v_readlane_b32(5, 1, K0 + 32);
            a.v_mov_b32(2, 5);
            a.v_add_f16(3, 4, 2);
            a.s_mov_b64(EXEC, 2);
            a.label("skip");
            a.s_endpgm();
            let code = a.finish();

            for group in [64u32, 128] {
                let b = build_simple_cs([group, 1, 1], 2, code.clone());
                let (hs_b, _) = find_inst(&b.p, "s_or_saveexec_b64");
                let secs = wave::sections(&b.p, hs_b);
                let w_half = secs
                    .values()
                    .flat_map(|s| s.shapes.iter())
                    .find_map(|(&w, sh)| matches!(sh, Shape::Active(wave::Op::AddH, ..)).then_some(w))
                    .expect("HalfSum output");

                let mut plan = ExchangePlan::empty(64, 64, group, false);
                plan.sites.insert(SiteKey::HalfSum(w_half), SiteMode::OneHostWave);
                let u = analyze_with_plan(&b, &plan);
                assert!(!u.once_wave(hs_b));
                assert!(
                    plan.verify_against(&u).is_err(),
                    "verify_against must reject HalfSum(OneHostWave) in !once_wave block (group={group})"
                );
            }
        }

        // 2. HalfSum inside a WaveUniform-branch block (once_wave == true, once_group == false for group=128)
        //    is accepted under native wave64 OneHostWave (no group barrier, only intra-wave butterfly).
        {
            let mut a = Asm::new();
            a.v_readfirstlane_b32(6, 0);
            a.s_cmp_eq_u32(6, K0 as u8);
            a.s_cbranch_scc0("skip");
            a.s_or_saveexec_b64(2, K_NEG1);
            a.v_cndmask_b32_vop3(1, K0, 256, 2);
            a.v_add_f16_dpp(1, 1, 1, 0x161);
            a.v_add_f16_dpp(1, 1, 1, 0x162);
            a.v_add_f16_dpp(1, 1, 1, 0x164);
            a.v_add_f16_dpp(1, 1, 1, 0x168);
            a.v_permlanex16_b32(2, 1, K0, K0);
            a.v_add_f16(1, 256 + 2, 1);
            a.v_readlane_b32(4, 1, K0);
            a.v_readlane_b32(5, 1, K0 + 32);
            a.v_mov_b32(2, 5);
            a.v_add_f16(3, 4, 2);
            a.s_mov_b64(EXEC, 2);
            a.label("skip");
            a.s_endpgm();

            let b = build_simple_cs([128, 1, 1], 2, a.finish());
            let (rfl_b, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let (hs_b, _) = find_inst(&b.p, "s_or_saveexec_b64");
            let secs = wave::sections(&b.p, hs_b);
            let w_half = secs
                .values()
                .flat_map(|s| s.shapes.iter())
                .find_map(|(&w, sh)| matches!(sh, Shape::Active(wave::Op::AddH, ..)).then_some(w))
                .expect("HalfSum output");

            let mut plan = ExchangePlan::empty(64, 64, 128, false);
            plan.sites
                .insert(SiteKey::ReadFirstLane(rfl_b, rfl_i), SiteMode::OneHostWave);
            plan.sites.insert(SiteKey::HalfSum(w_half), SiteMode::OneHostWave);
            let u = analyze_with_plan(&b, &plan);
            assert!(u.once_wave(hs_b));
            assert!(!u.once_group(hs_b));
            assert!(
                plan.verify_against(&u).is_ok(),
                "native wave64 HalfSum(OneHostWave) needs once_wave, not once_group"
            );
        }
    }

    #[test]
    fn l4_ballot_one_host_wave_inactive_mask_requires_once_wave() {
        let mut a = Asm::new();
        // Divergent PerLane EXEC-narrowed branch so inner block has !once_wave and EXEC = VCC.
        a.v_and_b32(1, K1, 0);
        a.v_cmp_ne_u32_vcc(K0, 1);
        a.s_and_saveexec_b64(2, VCC);
        a.s_cbranch_execz("skip");
        // Active mask (in st.active): v_cmp ANDed with EXEC.
        a.v_cmp_ne_u32_vcc(K0, 0);
        a.s_and_b64(18, EXEC, VCC);
        a.s_bcnt1_i32_b64(16, 18);
        // Complement mask (NOT in st.active): may have bits set for inactive lanes.
        a.s_not_b64(20, VCC);
        a.s_bcnt1_i32_b64(17, 20);
        a.label("skip");
        a.s_mov_b64(EXEC, 2);
        a.s_endpgm();
        let code = a.finish();

        for (cw, hw, group) in [(64u32, 32u32, 32u32), (64, 64, 64)] {
            let b = build_simple_cs([group, 1, 1], 2, code.clone());
            let bcnts = find_all_insts(&b.p, "s_bcnt1_i32_b64");
            assert_eq!(bcnts.len(), 2);
            let inner_b = bcnts[0].0;
            let active_lo = b.p.blocks[bcnts[0].0].insts[bcnts[0].1]
                .read(Reg::S(18))
                .unwrap();
            let inactive_lo = b.p.blocks[bcnts[1].0].insts[bcnts[1].1]
                .read(Reg::S(20))
                .unwrap();
            assert!(b.st.active.contains(&active_lo));
            assert!(!b.st.active.contains(&inactive_lo));

            // Active mask in !once_wave block is allowed under OneHostWave.
            let mut p_ok = ExchangePlan::empty(cw, hw, group, false);
            p_ok.sites
                .insert(SiteKey::Ballot(active_lo), SiteMode::OneHostWave);
            let u_ok = analyze_with_plan(&b, &p_ok);
            assert!(!u_ok.once_wave(inner_b));
            assert!(
                p_ok.verify_against(&u_ok).is_ok(),
                "active Ballot(OneHostWave) in !once_wave block must be accepted (cw={cw} hw={hw} group={group})"
            );

            // Inactive mask (!st.active) in !once_wave block is refused by lower.rs (MASK_ELSEWHERE).
            let mut p_bad = ExchangePlan::empty(cw, hw, group, false);
            p_bad
                .sites
                .insert(SiteKey::Ballot(inactive_lo), SiteMode::OneHostWave);
            let u_bad = analyze_with_plan(&b, &p_bad);
            assert!(!u_bad.once_wave(inner_b));
            assert!(
                p_bad.verify_against(&u_bad).is_err(),
                "inactive Ballot(OneHostWave) in !once_wave block must be rejected (cw={cw} hw={hw} group={group})"
            );
        }
    }

    #[test]
    fn m3_bootstrap_plans_sound_accepted_and_unemitted_rejected() {
        // 1. Loop-body ReadFirstLane(HalvesExchange):
        //    - group=64 (single_console_wave): u0.!once_barrier(h), u1.once_barrier(h), ACCEPTED (Lemma 3).
        //    - group=128 (multi-wave): WaveUniform cannot justify once_group -> REJECTED.
        {
            let mut a = Asm::new();
            a.s_mov_b32(4, K0 as u8);
            a.label("H");
            a.v_readfirstlane_b32(5, 0);
            a.s_add_u32(4, 4, K1 as u8);
            a.s_cmp_lt_u32(4, 5);
            a.s_cbranch_scc1("H");
            a.s_endpgm();
            let code = a.finish();

            let b64 = build_simple_cs([64, 1, 1], 2, code.clone());
            let (h, rfl_i) = find_inst(&b64.p, "v_readfirstlane_b32");
            let p0 = ExchangePlan::empty(64, 32, 64, false);
            let u0 = analyze_with_plan(&b64, &p0);
            assert!(!u0.once_barrier(h));

            let mut p1 = p0.clone();
            p1.sites
                .insert(SiteKey::ReadFirstLane(h, rfl_i), SiteMode::HalvesExchange);
            let u1 = analyze_with_plan(&b64, &p1);
            assert!(u1.once_barrier(h));
            assert!(
                p1.verify_against(&u1).is_ok(),
                "group=64 loop-body ReadFirstLane bootstrap is sound (Lemma 3)"
            );

            // Same loop under group=128 must be REJECTED (WaveUniform != GroupUniform).
            let b128 = build_simple_cs([128, 1, 1], 2, code);
            let (h128, rfl_i128) = find_inst(&b128.p, "v_readfirstlane_b32");
            let mut p128 = ExchangePlan::empty(64, 32, 128, false);
            p128.sites
                .insert(SiteKey::ReadFirstLane(h128, rfl_i128), SiteMode::HalvesExchange);
            let u128 = analyze_with_plan(&b128, &p128);
            assert!(!u128.once_barrier(h128));
            assert!(
                p128.verify_against(&u128).is_err(),
                "group=128 loop-body ReadFirstLane bootstrap cannot justify once_group"
            );
        }

        // 2. Loop-header DsReadBlock(HalvesExchange) under group=128:
        //    - split_lds=true: lowering emits group barriers -> u1.once_barrier(h) & ACCEPTED (Lemma 3).
        //    - split_lds=false: lowering does NOT emit barrier -> !u1.once_barrier(h) & REJECTED.
        {
            let mut a = Asm::new();
            a.v_mov_b32(2, K0);
            a.label("H");
            a.ds_read_b32(3, 2);
            a.v_cmp_ne_u32_vcc(K0, 3);
            a.s_cbranch_vccnz("H");
            a.s_endpgm();
            let rsrc2 = (2 << 1) | (1 << 15);
            let b = build_cs([128, 1, 1], rsrc2, 16, Vec::new(), Vec::new(), a.finish());
            let (h, _) = find_inst(&b.p, "ds_read_b32");

            let p0 = ExchangePlan::empty(64, 32, 128, false);
            let u0 = analyze_with_plan(&b, &p0);
            assert!(!u0.once_barrier(h));

            // Emitted barrier (split_lds = true): sound bootstrap.
            let mut p_emit = p0.clone();
            p_emit.split_lds = true;
            p_emit
                .sites
                .insert(SiteKey::DsReadBlock(h), SiteMode::HalvesExchange);
            let u_emit = analyze_with_plan(&b, &p_emit);
            assert!(u_emit.once_barrier(h));
            assert!(
                p_emit.verify_against(&u_emit).is_ok(),
                "group=128 loop-header DsReadBlock(split_lds=true) bootstrap is sound (Lemma 3)"
            );

            // Unemitted barrier (split_lds = false): must NOT bootstrap and must be REJECTED.
            let mut p_no_emit = p0.clone();
            p_no_emit
                .sites
                .insert(SiteKey::DsReadBlock(h), SiteMode::HalvesExchange);
            let u_no_emit = analyze_with_plan(&b, &p_no_emit);
            assert!(!u_no_emit.once_barrier(h));
            assert!(
                p_no_emit.verify_against(&u_no_emit).is_err(),
                "group=128 loop-header DsReadBlock(split_lds=false) is not emitted and must be rejected"
            );
        }

        // 3. Unemitted ReadFirstLane bootstrap on waterfall read (own_reads):
        //    lowering returns lane's own value (no exchange), so analyze keeps PerLane and
        //    verify_against rejects the bootstrap plan.
        {
            let mut a = Asm::new();
            a.s_mov_b32(4, K0 as u8);
            a.label("H");
            a.v_readfirstlane_b32(5, 0);
            a.s_add_u32(4, 4, K1 as u8);
            a.s_cmp_lt_u32(4, 5);
            a.s_cbranch_scc1("H");
            a.s_endpgm();
            let mut b = build_simple_cs([64, 1, 1], 2, a.finish());
            let (h, rfl_i) = find_inst(&b.p, "v_readfirstlane_b32");
            let w_rfl = b.p.blocks[h].insts[rfl_i].writes[0].1;
            b.res.waterfall.reads.push(w_rfl);

            let mut plan = ExchangePlan::empty(64, 32, 64, false);
            plan.sites
                .insert(SiteKey::ReadFirstLane(h, rfl_i), SiteMode::HalvesExchange);
            let u = analyze_with_plan(&b, &plan);
            assert!(!u.once_barrier(h));
            assert!(
                plan.verify_against(&u).is_err(),
                "waterfall ReadFirstLane is not exchanged by lowering and must not bootstrap"
            );
        }

        // 4. Loop-header WideBranch(HalvesExchange) under group=128 must be REJECTED,
        //    and WideBranch(OneHostWave) under cw=64 hw=32 group=32 must be REJECTED.
        {
            let mut a = Asm::new();
            a.v_mov_b32(1, K0);
            a.label("H");
            a.v_add_nc_u32(1, K1, 1);
            a.v_cmp_lt_u32_vcc(256 + 1, 0);
            a.s_cbranch_vccnz("H");
            a.s_endpgm();
            let code = a.finish();

            for (group, mode) in [(128u32, SiteMode::HalvesExchange), (32, SiteMode::OneHostWave)] {
                let native = NativeProgram {
                    stage: HwStage::Cs,
                    wave64: true,
                    vgprs: 16,
                    layout: Vec::new(),
                    used: Vec::new(),
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 2 << 1,
                        threads: [group, 1, 1],
                    }),
                    code: code.clone(),
                };
                let p = crate::spill::build(&native).expect("ir");
                let (h, _) = find_inst(&p, "v_add_nc_u32");
                let wide: HashSet<usize> = [h].into_iter().collect();
                let st = crate::structure::structure_wide(&p, &wide).expect("st");
                let io = crate::io::raise(&p, &native).expect("io");
                let res =
                    crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("res");
                let ctx = Context {
                    io: Some(&io),
                    threads: Some([group, 1, 1]),
                    native: Some(&native),
                    res: Some(&res),
                    own_bits: None,
                    local: false,
                };
                let mut plan = ExchangePlan::empty(64, 32, group, false);
                plan.sites.insert(SiteKey::WideBranch(h), mode);
                let u = Uniformity::analyze(&p, &st, group, &ctx, &plan).expect("analyze");
                assert!(
                    plan.verify_against(&u).is_err(),
                    "loop-header WideBranch({mode:?}) for cw=64 hw=32 group={group} must be rejected"
                );
            }
        }
    }

    #[test]
    fn nit_active_f64_keys_lo_and_hi_independently() {
        let mut a = Asm::new();
        // Per-lane f64 pair in (v0, v1) where v0=tid and v1=tid+1.
        a.v_add_nc_u32(1, K1, 0);
        a.s_or_saveexec_b64(2, K_NEG1);
        a.v_cndmask_b32_vop3(2, K0, 256, 2); // lo masked
        a.v_cndmask_b32_vop3(3, K0, 256 + 1, 2); // hi masked
        for ctrl in [0x161u16, 0x162, 0x164, 0x168] {
            a.v_mov_b32_dpp(4, 2, ctrl, 0xF, 0xF, false);
            a.v_mov_b32_dpp(5, 3, ctrl, 0xF, 0xF, false);
            a.v_add_f64(2, 256 + 2, 256 + 4);
        }
        a.v_permlanex16_b32(4, 2, K0, K0);
        a.v_permlanex16_b32(5, 3, K0, K0);
        a.v_add_f64(2, 256 + 2, 256 + 4);
        a.v_readlane_b32(4, 2, K0);
        a.v_readlane_b32(5, 3, K0);
        a.v_readlane_b32(6, 2, K0 + 32);
        a.v_readlane_b32(7, 3, K0 + 32);
        a.v_mov_b32(4, 6);
        a.v_mov_b32(5, 7);
        // Single instruction writing both dst_lo (v6) and dst_hi (v7) as Shape::ActiveF64.
        a.v_add_f64(6, 4, 256 + 4);
        a.s_mov_b64(EXEC, 2);
        a.s_endpgm();

        let b = build_simple_cs([64, 1, 1], 2, a.finish());
        let (sec_b, _) = find_inst(&b.p, "s_or_saveexec_b64");
        let secs = wave::sections(&b.p, sec_b);
        let mut w_lo = None;
        let mut w_hi = None;
        for sec in secs.values() {
            for (&w, sh) in &sec.shapes {
                if let Shape::ActiveF64(_, _, _, high) = *sh {
                    if high {
                        w_hi = Some(w);
                    } else {
                        w_lo = Some(w);
                    }
                }
            }
        }
        let w_lo = w_lo.expect("ActiveF64 lo output");
        let w_hi = w_hi.expect("ActiveF64 hi output");
        assert_ne!(w_lo, w_hi);

        // 1. Empty plan: both lo and hi stay PerLane.
        let p0 = ExchangePlan::empty(64, 32, 64, false);
        let u0 = analyze_with_plan(&b, &p0);
        assert!(p0.verify_against(&u0).is_ok());
        assert_eq!(u0.use_class(w_lo, sec_b), Class::PerLane);
        assert_eq!(u0.use_class(w_hi, sec_b), Class::PerLane);

        // 2. Only lo in plan: upgrades lo alone, hi stays PerLane.
        let mut p_lo = p0.clone();
        p_lo.sites
            .insert(SiteKey::WaveReduction(w_lo), SiteMode::HalvesExchange);
        let u_lo = analyze_with_plan(&b, &p_lo);
        assert!(p_lo.verify_against(&u_lo).is_ok());
        assert_eq!(u_lo.use_class(w_lo, sec_b), Class::WaveUniform);
        assert_eq!(u_lo.use_class(w_hi, sec_b), Class::PerLane);

        // 3. Only hi in plan: upgrades hi alone, lo stays PerLane.
        let mut p_hi = p0.clone();
        p_hi.sites
            .insert(SiteKey::WaveReduction(w_hi), SiteMode::HalvesExchange);
        let u_hi = analyze_with_plan(&b, &p_hi);
        assert!(p_hi.verify_against(&u_hi).is_ok());
        assert_eq!(u_hi.use_class(w_lo, sec_b), Class::PerLane);
        assert_eq!(u_hi.use_class(w_hi, sec_b), Class::WaveUniform);

        // 4. Both in plan: both upgrade to WaveUniform.
        let mut p_both = p_lo.clone();
        p_both
            .sites
            .insert(SiteKey::WaveReduction(w_hi), SiteMode::HalvesExchange);
        let u_both = analyze_with_plan(&b, &p_both);
        assert!(p_both.verify_against(&u_both).is_ok());
        assert_eq!(u_both.use_class(w_lo, sec_b), Class::WaveUniform);
        assert_eq!(u_both.use_class(w_hi, sec_b), Class::WaveUniform);
    }
}
