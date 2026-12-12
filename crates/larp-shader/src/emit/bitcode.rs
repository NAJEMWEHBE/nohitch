//! A DXIL module and its LLVM 3.7 bitcode, written with unabbreviated
//! records only (the format DXIL fixes; codes from LLVM's `LLVMBitCodes.h`).
//!
//! Values are symbolic while the module is built ([`V`]) and numbered when
//! it is written: functions, then constants (all at module level), then the
//! instructions of `main` in block order.

use std::collections::HashMap;

pub mod opt;
mod pairs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Ty(u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeDef {
    Void,
    Int(u32),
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
#[cfg_attr(test, derive(Clone))]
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
    Float(u32),
    Undef,
    Aggregate(Vec<u32>),
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CodeTableSources {
    pub geps: usize,
    /// Code-table index depends on `dx.op.waveReadLaneFirst.*` without passing through an LDS load.
    pub direct_wave_read_first: bool,
    /// Code-table index depends on a thread-id intrinsic without passing through `waveReadLaneFirst` or LDS.
    pub direct_thread_id: bool,
    /// Code-table index depends on `dx.op.waveActiveBallot` without passing through an LDS load.
    pub direct_ballot: bool,
    /// Code-table index depends on `dx.op.waveReadLaneAt.*` without passing through an LDS load.
    pub direct_read_lane: bool,
    /// Code-table index passes through a load from LDS (addrspace 3).
    pub from_lds: bool,
}

/// Simplified operand view for test assertions on emitted `dx.op.*` calls.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum CallArg {
    Int(i64),
    Float(f32),
    Undef,
    Dynamic,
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

#[cfg_attr(test, derive(Clone))]
struct Func {
    name: String,
    ty: Ty,
    attr: Option<Attr>,
    body: bool,
}

/// A metadata node operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Md(u32);

#[cfg_attr(test, derive(Clone))]
enum MdDef {
    Str(String),
    Value(Ty, V),
    Node(Vec<Option<Md>>),
}

#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
pub(crate) struct Module {
    types: Vec<TypeDef>,
    type_ids: HashMap<TypeDef, u32>,
    consts: Vec<(Ty, Const)>,
    const_ids: HashMap<(Ty, Const), u32>,
    globals: Vec<Global>,
    funcs: Vec<Func>,
    func_ids: HashMap<String, u32>,
    insts: Vec<Inst>,
    blocks: Vec<Block>,
    mds: Vec<MdDef>,
    named: Vec<(String, Vec<Md>)>,
}

impl Module {
    fn ty(&mut self, def: TypeDef) -> Ty {
        if let Some(&t) = self.type_ids.get(&def) {
            return Ty(t);
        }
        let t = self.types.len() as u32;
        self.types.push(def.clone());
        self.type_ids.insert(def, t);
        Ty(t)
    }

    pub fn void(&mut self) -> Ty {
        self.ty(TypeDef::Void)
    }
    pub fn int(&mut self, bits: u32) -> Ty {
        self.ty(TypeDef::Int(bits))
    }
    pub fn float(&mut self) -> Ty {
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
        if let Some(&i) = self.const_ids.get(&(ty, c.clone())) {
            return V::Const(i);
        }
        let i = self.consts.len() as u32;
        self.consts.push((ty, c.clone()));
        self.const_ids.insert((ty, c), i);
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
    pub fn bool(&mut self, v: bool) -> V {
        let t = self.int(1);
        self.int_const(t, -i64::from(v))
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

    /// Gives constant `old` the content of `new` (both stay valid).
    pub fn replace_const(&mut self, old: V, new: V) {
        if let (V::Const(o), V::Const(n)) = (old, new) {
            self.consts[o as usize] = self.consts[n as usize].clone();
        }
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

    /// How `block` ends, once it does.
    pub fn term(&self, block: usize) -> Option<Term> {
        self.blocks[block].term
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
        self.split_shared_latches();
        self.unify_latches();
    }

    /// A block that branches back to two loop headers (the inner loop's,
    /// and the outer's: "continue the outer loop" from inside the inner one)
    /// gets a latch block of its own for the outer loop, so each loop has
    /// one. dxil-spirv's structurizer never finished on a compute program
    /// with such a block.
    fn split_shared_latches(&mut self) {
        let (rpo, _, idom) = self.analyze();
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for u in rpo {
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
        }
    }

    /// A loop header reached by two or more back edges ("continue" from
    /// two places) gets one latch block they all go through, as DXC's loops
    /// have (LLVM's loop-simplify). dxil-spirv's structurizer never finished
    /// on compute programs with such a header (the title's
    /// irradiance cache shading).
    fn unify_latches(&mut self) {
        let (rpo, preds, idom) = self.analyze();
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &h in &rpo {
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

    #[cfg(test)]
    pub(crate) fn extracts_of_func(&self, func_name: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for inst in &self.insts {
            if let Op::Extract(V::Inst(src), idx) = inst.op
                && let Op::Call(f, _) = &self.insts[src as usize].op
                && self.funcs[*f as usize].name == func_name
            {
                out.push(idx);
            }
        }
        out
    }

    #[cfg(test)]
    fn resolve_call_arg(&self, v: V) -> CallArg {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Int(x) => CallArg::Int(x),
                Const::Float(bits) => CallArg::Float(f32::from_bits(bits)),
                Const::Undef => CallArg::Undef,
                Const::Aggregate(_) => CallArg::Dynamic,
            },
            V::Inst(id) => {
                let inst = &self.insts[id as usize];
                if let Op::Cast(Cast::Bitcast, inner) = inst.op
                    && self.types[inst.ty.0 as usize] == TypeDef::Float
                    && let Some(bits) = self.int_value(inner)
                {
                    CallArg::Float(f32::from_bits(bits as u32))
                } else {
                    CallArg::Dynamic
                }
            }
            _ => CallArg::Dynamic,
        }
    }

    #[cfg(test)]
    pub(crate) fn all_calls(&self) -> Vec<(String, Vec<CallArg>)> {
        let mut out = Vec::new();
        for inst in &self.insts {
            if let Op::Call(f, args) = &inst.op {
                let name = self.funcs[*f as usize].name.clone();
                let resolved = args.iter().map(|&a| self.resolve_call_arg(a)).collect();
                out.push((name, resolved));
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn eval_u32_with_wave(&self, v: V, wave_base: u32, host_lane: u32) -> Option<u32> {
        match v {
            V::Const(i) => {
                let (ty, c) = &self.consts[i as usize];
                match c {
                    Const::Int(x) if self.types[ty.0 as usize] == TypeDef::Int(1) => {
                        Some(u32::from(*x != 0))
                    }
                    Const::Int(x) => Some(*x as u32),
                    _ => None,
                }
            }
            V::Inst(id) => match &self.insts[id as usize].op {
                Op::Bin(op, a, b) => {
                    let a = self.eval_u32_with_wave(*a, wave_base, host_lane)?;
                    let b = self.eval_u32_with_wave(*b, wave_base, host_lane)?;
                    Some(match op {
                        Bin::Add => a.wrapping_add(b),
                        Bin::Sub => a.wrapping_sub(b),
                        Bin::Mul => a.wrapping_mul(b),
                        Bin::UDiv => a.checked_div(b)?,
                        Bin::URem => a.checked_rem(b)?,
                        Bin::Shl => a.wrapping_shl(b),
                        Bin::LShr => a.wrapping_shr(b),
                        Bin::AShr => (a as i32).wrapping_shr(b) as u32,
                        Bin::And => a & b,
                        Bin::Or => a | b,
                        Bin::Xor => a ^ b,
                        Bin::SDiv => return None,
                    })
                }
                Op::Cmp(p, a, b) => {
                    let a = self.eval_u32_with_wave(*a, wave_base, host_lane)?;
                    let b = self.eval_u32_with_wave(*b, wave_base, host_lane)?;
                    let r = match *p {
                        pred::EQ => a == b,
                        pred::NE => a != b,
                        pred::IUGT => a > b,
                        pred::IUGE => a >= b,
                        pred::IULT => a < b,
                        pred::IULE => a <= b,
                        pred::SGT => (a as i32) > (b as i32),
                        pred::SGE => (a as i32) >= (b as i32),
                        pred::SLT => (a as i32) < (b as i32),
                        pred::SLE => (a as i32) <= (b as i32),
                        _ => return None,
                    };
                    Some(u32::from(r))
                }
                Op::Select(c, t, f) => {
                    let c = self.eval_u32_with_wave(*c, wave_base, host_lane)?;
                    self.eval_u32_with_wave(if c != 0 { *t } else { *f }, wave_base, host_lane)
                }
                Op::Cast(Cast::ZExt | Cast::Trunc, x) => {
                    self.eval_u32_with_wave(*x, wave_base, host_lane)
                }
                Op::Call(f, args) => match self.funcs[*f as usize].name.as_str() {
                    "dx.op.waveGetLaneIndex" => Some(host_lane),
                    "dx.op.waveReadLaneFirst.i32" => match args.get(1) {
                        Some(&V::Inst(src))
                            if matches!(self.insts[src as usize].op, Op::AtomicRmw(Rmw::Add, _, _)) =>
                        {
                            Some(wave_base)
                        }
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn select_conds_for_false_const(&self, false_val: u32) -> Vec<V> {
        let target = i64::from(false_val as i32);
        self.insts
            .iter()
            .filter_map(|inst| match inst.op {
                Op::Select(c, _, f) if self.int_value(f) == Some(target) => Some(c),
                _ => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn wave_read_lane_at_zero_guarded(&self) -> Vec<bool> {
        self.insts
            .iter()
            .enumerate()
            .filter_map(|(id, inst)| match &inst.op {
                Op::Call(f, args)
                    if self.funcs[*f as usize].name == "dx.op.waveReadLaneAt.i32" =>
                {
                    let call_val = V::Inst(id as u32);
                    let guarded = match args.get(1) {
                        Some(&V::Inst(src)) => match self.insts[src as usize].op {
                            Op::Select(cond, _, z) if self.int_value(z) == Some(0) => {
                                // Verify the select condition is the same (uninverted) guard
                                // used for the destination write of this call's result, so
                                // `select(!g, x, 0)` fails.
                                self.insts.iter().any(|use_inst| {
                                    matches!(
                                        use_inst.op,
                                        Op::Select(write_cond, t, _)
                                            if t == call_val && write_cond == cond
                                    )
                                })
                            }
                            _ => false,
                        },
                        _ => false,
                    };
                    Some(guarded)
                }
                _ => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn has_wave_base_atomic(&self) -> bool {
        self.insts.iter().any(|inst| {
            matches!(
                &inst.op,
                Op::Call(f, args)
                    if self.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32"
                        && matches!(
                            args.get(1),
                            Some(&V::Inst(src)) if matches!(self.insts[src as usize].op, Op::AtomicRmw(Rmw::Add, _, _))
                        )
            )
        })
    }

    /// Evaluates the emitted DPP write-enable predicate across all 64 console lanes
    /// for a host wave width of 32 (split wave: `wave_base` = 0 or 32) or 64 (native).
    /// Returns a 64-bit mask of enabled console lanes, plus whether the `row_mask` shift
    /// operand traced back to `wave_base` (console lane) vs bare `waveGetLaneIndex`.
    #[cfg(test)]
    pub(crate) fn dpp_enable_eval(&self, host_wave_width: u32) -> Option<(u64, bool)> {
        // Locate `on = icmp ne (and (and (lshr rm, ri), (lshr bm, bi)), 1), 0`.
        let mut on_id = None;
        let mut ri_val = None;
        for (id, inst) in self.insts.iter().enumerate() {
            let Op::Cmp(pred::NE, V::Inst(both1_id), z) = inst.op else {
                continue;
            };
            if self.int_value(z) != Some(0) {
                continue;
            }
            let Op::Bin(Bin::And, V::Inst(both_id), one) = self.insts[both1_id as usize].op else {
                continue;
            };
            if self.int_value(one) != Some(1) {
                continue;
            }
            let Op::Bin(Bin::And, V::Inst(rb_id), V::Inst(bb_id)) = self.insts[both_id as usize].op else {
                continue;
            };
            let Op::Bin(Bin::LShr, rm, ri) = self.insts[rb_id as usize].op else {
                continue;
            };
            let Op::Bin(Bin::LShr, bm, _bi) = self.insts[bb_id as usize].op else {
                continue;
            };
            if self.int_value(rm).is_some() && self.int_value(bm).is_some() {
                on_id = Some(id as u32);
                ri_val = Some(ri);
                break;
            }
        }
        let on_v = V::Inst(on_id?);
        // If `bound_ctrl == false` combined `inside` with `on` via `and(inside, on)`,
        // evaluate that combined enable predicate instead.
        let mut enable_v = on_v;
        for (id, inst) in self.insts.iter().enumerate() {
            if let Op::Bin(Bin::And, a, b) = inst.op
                && (a == on_v || b == on_v)
            {
                enable_v = V::Inst(id as u32);
                break;
            }
        }
        let is_wave_base = |v: V| -> bool {
            let V::Inst(id) = v else { return false };
            let Op::Call(f, args) = &self.insts[id as usize].op else {
                return false;
            };
            if self.funcs[*f as usize].name != "dx.op.waveReadLaneFirst.i32" {
                return false;
            }
            matches!(
                args.get(1),
                Some(&V::Inst(a)) if matches!(self.insts[a as usize].op, Op::AtomicRmw(Rmw::Add, _, _))
            )
        };
        let mut ri_uses_wave_base = false;
        let mut stack = vec![ri_val?];
        let mut seen = std::collections::HashSet::new();
        while let Some(v) = stack.pop() {
            if !seen.insert(v) {
                continue;
            }
            if is_wave_base(v) {
                ri_uses_wave_base = true;
                break;
            }
            if let V::Inst(id) = v {
                match self.insts[id as usize].op {
                    Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
                        stack.push(a);
                        stack.push(b);
                    }
                    Op::Cast(_, a) => stack.push(a),
                    Op::Select(c, t, f) => {
                        stack.push(c);
                        stack.push(t);
                        stack.push(f);
                    }
                    _ => {}
                }
            }
        }
        let eval = |root: V, wave_base: u32, host_lane: u32| -> Option<u32> {
            fn go(m: &Module, v: V, wave_base: u32, host_lane: u32) -> Option<u32> {
                match v {
                    V::Const(i) => match m.consts[i as usize].1 {
                        Const::Int(x) => Some(x as u32),
                        _ => None,
                    },
                    V::Inst(id) => match &m.insts[id as usize].op {
                        Op::Call(f, args) => match m.funcs[*f as usize].name.as_str() {
                            "dx.op.waveGetLaneIndex" => Some(host_lane),
                            "dx.op.waveReadLaneFirst.i32"
                                if matches!(
                                    args.get(1),
                                    Some(&V::Inst(a)) if matches!(m.insts[a as usize].op, Op::AtomicRmw(Rmw::Add, _, _))
                                ) =>
                            {
                                Some(wave_base)
                            }
                            _ => None,
                        },
                        Op::Bin(op, a, b) => {
                            let (x, y) = (go(m, *a, wave_base, host_lane)?, go(m, *b, wave_base, host_lane)?);
                            Some(match op {
                                Bin::Add => x.wrapping_add(y),
                                Bin::Sub => x.wrapping_sub(y),
                                Bin::Mul => x.wrapping_mul(y),
                                Bin::LShr => x.wrapping_shr(y),
                                Bin::Shl => x.wrapping_shl(y),
                                Bin::And => x & y,
                                Bin::Or => x | y,
                                Bin::Xor => x ^ y,
                                _ => return None,
                            })
                        }
                        Op::Cmp(p, a, b) => {
                            let (x, y) = (go(m, *a, wave_base, host_lane)?, go(m, *b, wave_base, host_lane)?);
                            let r = match *p {
                                pred::EQ => x == y,
                                pred::NE => x != y,
                                pred::IULT => x < y,
                                pred::IUGE => x >= y,
                                pred::IUGT => x > y,
                                pred::IULE => x <= y,
                                _ => return None,
                            };
                            Some(u32::from(r))
                        }
                        Op::Select(c, t, f) => {
                            if go(m, *c, wave_base, host_lane)? != 0 {
                                go(m, *t, wave_base, host_lane)
                            } else {
                                go(m, *f, wave_base, host_lane)
                            }
                        }
                        _ => None,
                    },
                    _ => None,
                }
            }
            go(self, root, wave_base, host_lane)
        };
        let mut mask = 0u64;
        for console_lane in 0..64u32 {
            let (wave_base, host_lane) = if host_wave_width == 32 {
                ((console_lane / 32) * 32, console_lane % 32)
            } else {
                (0, console_lane)
            };
            if eval(enable_v, wave_base, host_lane)? != 0 {
                mask |= 1u64 << console_lane;
            }
        }
        Some((mask, ri_uses_wave_base))
    }

    #[cfg(test)]
    pub(crate) fn ret_count(&self) -> usize {
        self.blocks.iter().filter(|b| matches!(b.term, Some(Term::Ret))).count()
    }

    #[cfg(test)]
    pub(crate) fn code_table_sources(&self) -> CodeTableSources {
        let mut out = CodeTableSources::default();
        let code_gid = self
            .globals
            .iter()
            .position(|g| g.name == "code")
            .map(|i| i as u32);
        let Some(code_gid) = code_gid else {
            return out;
        };

        let is_lds_ptr = |v: V| -> bool {
            let mut cur = v;
            let mut steps = 0;
            while steps < 16 {
                steps += 1;
                match cur {
                    V::Global(g) => return self.globals[g as usize].space == 3,
                    V::Inst(id) => match &self.insts[id as usize].op {
                        Op::Gep(_, base, _) => cur = *base,
                        Op::Cast(_, inner) => cur = *inner,
                        _ => return false,
                    },
                    _ => return false,
                }
            }
            false
        };

        let mut stack = Vec::new();
        for inst in &self.insts {
            if let Op::Gep(_, V::Global(gid), idxs) = &inst.op
                && *gid == code_gid
            {
                out.geps += 1;
                if let Some(&idx) = idxs.last() {
                    stack.push(idx);
                }
            }
        }
        let mut visited = std::collections::HashSet::new();
        while let Some(v) = stack.pop() {
            let V::Inst(id) = v else { continue };
            if !visited.insert(id) {
                continue;
            }
            match &self.insts[id as usize].op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
                    stack.push(*a);
                    stack.push(*b);
                }
                Op::Cast(_, a) | Op::Extract(a, _) => {
                    stack.push(*a);
                }
                Op::Select(c, a, b) => {
                    stack.push(*c);
                    stack.push(*a);
                    stack.push(*b);
                }
                Op::Phi(args) => {
                    for &(a, _) in args {
                        stack.push(a);
                    }
                }
                Op::Gep(_, base, idxs) => {
                    stack.push(*base);
                    for &idx in idxs {
                        stack.push(idx);
                    }
                }
                Op::Load(ptr) => {
                    if is_lds_ptr(*ptr) {
                        out.from_lds = true;
                    } else {
                        stack.push(*ptr);
                    }
                }
                Op::Call(f, args) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    if name.starts_with("dx.op.waveReadLaneFirst.") {
                        out.direct_wave_read_first = true;
                    } else if name == "dx.op.waveActiveBallot" {
                        out.direct_ballot = true;
                    } else if name.starts_with("dx.op.waveReadLaneAt.") {
                        out.direct_read_lane = true;
                    } else if name.starts_with("dx.op.threadIdInGroup.")
                        || name.starts_with("dx.op.flattenedThreadIdInGroup.")
                        || name.starts_with("dx.op.threadId.")
                        || name == "dx.op.waveGetLaneIndex"
                    {
                        out.direct_thread_id = true;
                    } else {
                        for &a in args {
                            stack.push(a);
                        }
                    }
                }
                Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {}
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn code_table_const_indices(&self) -> Vec<Option<u32>> {
        let Some(code_gid) = self
            .globals
            .iter()
            .position(|g| g.name == "code")
            .map(|i| i as u32)
        else {
            return Vec::new();
        };

        fn eval(m: &Module, v: V, depth: u8) -> Option<u32> {
            if depth == 0 {
                return None;
            }
            match v {
                V::Const(cid) => match m.consts.get(cid as usize)? {
                    (_, Const::Int(x)) => Some(*x as u32),
                    _ => None,
                },
                V::Inst(id) => match &m.insts.get(id as usize)?.op {
                    Op::Bin(op, a, b) => {
                        let (x, y) = (eval(m, *a, depth - 1)?, eval(m, *b, depth - 1)?);
                        match op {
                            Bin::Add => Some(x.wrapping_add(y)),
                            Bin::Sub => Some(x.wrapping_sub(y)),
                            Bin::Mul => Some(x.wrapping_mul(y)),
                            Bin::Shl => Some(x.wrapping_shl(y & 31)),
                            Bin::LShr => Some(x.wrapping_shr(y & 31)),
                            Bin::And => Some(x & y),
                            Bin::Or => Some(x | y),
                            Bin::Xor => Some(x ^ y),
                            _ => None,
                        }
                    }
                    Op::Cmp(p, a, b) => {
                        let (x, y) = (eval(m, *a, depth - 1)?, eval(m, *b, depth - 1)?);
                        match *p {
                            pred::EQ => Some(u32::from(x == y)),
                            pred::NE => Some(u32::from(x != y)),
                            pred::IUGT => Some(u32::from(x > y)),
                            pred::IUGE => Some(u32::from(x >= y)),
                            pred::IULT => Some(u32::from(x < y)),
                            pred::IULE => Some(u32::from(x <= y)),
                            _ => None,
                        }
                    }
                    Op::Select(cond, a, b) => {
                        if let Some(c) = eval(m, *cond, depth - 1) {
                            eval(m, if c != 0 { *a } else { *b }, depth - 1)
                        } else {
                            let va = eval(m, *a, depth - 1)?;
                            let vb = eval(m, *b, depth - 1)?;
                            (va == vb).then_some(va)
                        }
                    }
                    Op::Call(f, args)
                        if m.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32" =>
                    {
                        eval(m, *args.get(1)?, depth - 1)
                    }
                    _ => None,
                },
                _ => None,
            }
        }

        let mut out = Vec::new();
        for inst in &self.insts {
            if let Op::Gep(_, V::Global(gid), idxs) = &inst.op
                && *gid == code_gid
            {
                out.push(idxs.last().and_then(|&idx| eval(self, idx, 32)));
            }
        }
        out
    }

    pub fn write(&self) -> Vec<u8> {
        let mut w = Writer::default();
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
            let mut r = vec![id, 0xFFFF_FFFF];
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
                TypeDef::Float => w.record(3, &[]),
                TypeDef::Double => w.record(4, &[]),
                TypeDef::Int(b) => w.record(7, &[u64::from(*b)]),
                TypeDef::Ptr(p, space) => w.record(8, &[u64::from(p.0), u64::from(*space)]),
                TypeDef::Array(n, e) => w.record(11, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Struct(name, fields) => {
                    let mut r = vec![0];
                    r.extend(fields.iter().map(|f| u64::from(f.0)));
                    match name {
                        Some(n) => {
                            w.record(19, &chars(n));
                            w.record(20, &r);
                        }
                        None => w.record(18, &r),
                    }
                }
                TypeDef::Func(ret, params) => {
                    let mut r = vec![0, u64::from(ret.0)];
                    r.extend(params.iter().map(|p| u64::from(p.0)));
                    w.record(21, &r);
                }
            }
        }
        w.exit();

        w.record(2, &chars("dxil-ms-dx"));
        w.record(
            3,
            &chars(
                "e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
            ),
        );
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
                Const::Float(bits) => w.record(6, &[u64::from(*bits)]),
                Const::Aggregate(ids) => {
                    let r: Vec<u64> = ids.iter().map(|&i| const_id(i)).collect();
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
                MdDef::Str(s) => w.record(1, &chars(s)),
                MdDef::Value(ty, v) => w.record(2, &[u64::from(ty.0), u64::from(abs(*v))]),
                MdDef::Node(ops) => {
                    let r: Vec<u64> = ops
                        .iter()
                        .map(|o| o.map_or(0, |m| u64::from(m.0) + 1))
                        .collect();
                    w.record(3, &r);
                }
            }
        }
        for (name, nodes) in &self.named {
            w.record(4, &chars(name));
            let r: Vec<u64> = nodes.iter().map(|m| u64::from(m.0)).collect();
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
            let mut r = vec![id as u64];
            r.extend(chars(kind));
            w.record(6, &r);
        }
        w.exit();

        w.enter(VALUE_SYMTAB_BLOCK, 4);
        let names = self.globals.iter().map(|g| &g.name);
        for (i, name) in names.chain(self.funcs.iter().map(|f| &f.name)).enumerate() {
            let mut r = vec![i as u64];
            r.extend(chars(name));
            w.record(1, &r);
        }
        w.exit();

        w.enter(FUNCTION_BLOCK, 4);
        w.record(1, &[layout.len() as u64]);
        let mut inst_id = base;
        // The operands of variable-length records, reused across them.
        let mut r: Vec<u64> = Vec::new();
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                let inst = &self.insts[i as usize];
                let rel = |v: V| {
                    let a = abs(v);
                    assert!(a < inst_id, "forward reference outside a phi");
                    u64::from(inst_id - a)
                };
                match &inst.op {
                    Op::Bin(op, a, b) => w.record(2, &[rel(*a), rel(*b), *op as u64]),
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

fn chars(s: &str) -> Vec<u64> {
    s.bytes().map(u64::from).collect()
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
    fn width(&self) -> u32 {
        self.stack.last().map_or(2, |b| b.0)
    }

    fn emit(&mut self, v: u64, width: u32) {
        debug_assert!(width == 64 || v >> width == 0);
        self.cur |= v << self.bits;
        self.bits += width;
        while self.bits >= 32 {
            self.words.push(self.cur as u32);
            self.cur >>= 32;
            self.bits -= 32;
        }
    }

    fn vbr(&mut self, mut v: u64, width: u32) {
        let hi = 1u64 << (width - 1);
        while v >= hi {
            self.emit(v & (hi - 1) | hi, width);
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

    fn finish(mut self) -> Vec<u8> {
        self.align();
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}
