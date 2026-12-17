//! Python's stack bytecode (`crate::bytecode`) to the shared register bytecode.
//!
//! The front end (lexer, parser, symbol tables, compiler) is unchanged; each code object is
//! translated on its function's first call. Registers: the code's locals (`varnames`, in
//! `bind_into`'s order) first, then its cells (`cellvars`, then `freevars`), then the operand
//! stack (depth `d` is register `sbase + d`), then one scratch register.
//!
//! The operand stack is simulated: an entry is a register it lives in (a local's own register,
//! or a stack register) or a constant, and code is emitted only when an op consumes it. So
//! `LoadFast`/`LoadConst` cost nothing, `x = a + b` is one `Add x, a, b` (the result's register is
//! retargeted onto the local), and the stack-to-register copies of a naive translation do not
//! exist. Invariant: an entry at index `i` lives in a local, a constant, or a stack register
//! `sbase + j` with `j <= i` (`Dup` shares the register of the entry it copies). Ops that break
//! it (`Swap`, `Rot*`, removals from the middle) restore it at once with a parallel move. Every
//! entry is in its own stack register ("flushed") at block boundaries, branches, handler setup
//! and calls.

use std::rc::Rc;

use lumen_vm::bytecode::{Builder, Fold, Label, Op, Proto};

use super::ext::*;
use super::PyProto;
use crate::ast::{BinOp, CmpOp};
use crate::bytecode::{Code, Op as P, UnOp, CO_ASYNC_GENERATOR, CO_CLASS_BODY, CO_COROUTINE, CO_GENERATOR, CO_VARARGS, CO_VARKEYWORDS};
use crate::object::Value;
use crate::vm::Interp;

/// Registers a frame may use (the shared loop's operands are `u8`; one is kept back).
const MAX_REGS: usize = 250;

thread_local! {
    /// Translating for the dynamic tier: method calls are plain attribute calls, function and
    /// class creation name their code statically, and slices, awaits and parameter defaults
    /// have their own ops.
    static DYNAMIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn dynamic() -> bool {
    DYNAMIC.with(|d| d.get())
}

/// How the dynamic tier creates the function of a code object.
#[derive(Clone, Copy, Debug, Default)]
pub struct Site {
    /// Positional defaults arrive as a tuple in the upvalue after the free cells.
    pub defaults: bool,
    /// Keyword-only defaults arrive as a dictionary in the upvalue after the defaults tuple.
    pub kwdefaults: bool,
}

/// The prototype of a code object for the dynamic tier. The caller sets the upvalue count.
pub fn translate_dynamic(code: &Rc<Code>, site: Site) -> Result<Proto<Interp>, String> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            DYNAMIC.with(|d| d.set(false));
        }
    }
    DYNAMIC.with(|d| d.set(true));
    let _reset = Reset;
    translate_with(code, site)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ent {
    Reg(u8),
    Const(u32),
}

/// What an op does to the operand stack: `(pops, pushes)` on the fall-through edge, and the
/// depth change on its jump edge.
struct Effect {
    fall: Option<i32>,
    jump: Option<(usize, i32)>,
    /// A handler entry `(target, depth there)` the op installs.
    handler: Option<(usize, i32)>,
}

fn popcount4(f: u32) -> i32 {
    (f & 15).count_ones() as i32
}

fn effect(op: &P, depth: i32) -> Result<Effect, String> {
    let f = |n: i32| Effect { fall: Some(n), jump: None, handler: None };
    let term = Effect { fall: None, jump: None, handler: None };
    Ok(match *op {
        P::Nop | P::Swap(_) | P::Rot3 | P::Rot4 => f(0),
        P::Pop => f(-1),
        P::Dup => f(1),
        P::DupTwo => f(2),
        P::LoadConst(_) | P::LoadFast(_) | P::LoadGlobal(_) | P::LoadDeref(_) | P::LoadClosure(_) => f(1),
        P::StoreFast(_) | P::StoreGlobal(_) | P::StoreDeref(_) => f(-1),
        P::DelFast(_) | P::DelGlobal(_) | P::DelDeref(_) => f(0),
        P::LoadAttr(_) => f(0),
        P::LoadMethod(_) => f(!dynamic() as i32),
        P::CallMethod(argc) => f(-(argc as i32) - !dynamic() as i32),
        P::StoreAttr(_) => f(-2),
        P::DelAttr(_) => f(-1),
        P::Subscr => f(-1),
        P::StoreSubscr => f(-3),
        P::DelSubscr => f(-2),
        P::Binary(_) | P::Inplace(_) | P::Compare(_) => f(-1),
        P::Unary(_) => f(0),
        P::Jump(t) => Effect { fall: None, jump: Some((t as usize, 0)), handler: None },
        P::JumpIfFalse(t) | P::JumpIfTrue(t) => Effect { fall: Some(-1), jump: Some((t as usize, -1)), handler: None },
        P::JumpIfFalseKeep(t) | P::JumpIfTrueKeep(t) => Effect { fall: Some(-1), jump: Some((t as usize, 0)), handler: None },
        P::GetIter => f(0),
        P::ForIter(t) => Effect { fall: Some(1), jump: Some((t as usize, -1)), handler: None },
        P::BuildTuple(n) | P::BuildList(n) | P::BuildSet(n) | P::BuildSetConst(n) | P::BuildString(n) | P::BuildSlice(n) => f(1 - n as i32),
        P::BuildMap(n) => f(1 - 2 * n as i32),
        P::ListAppend(_) | P::SetAdd(_) | P::ListExtend(_) | P::SetUpdate(_) | P::DictUpdate(_) | P::KwMerge => f(-1),
        P::MapAdd(_) => f(-2),
        P::ListToTuple => f(0),
        P::UnpackSequence(n) => f(n as i32 - 1),
        P::UnpackEx(b, a) => f((b + a) as i32),
        P::FormatValue(_, spec) => f(-(spec as i32)),
        P::MakeFunction(fl) => f(-popcount4(fl)),
        P::Call(argc) => f(-(argc as i32)),
        P::CallKw(argc) => f(-(argc as i32) - 1),
        P::CallEx(fl) => f(-1 - (fl & 1) as i32),
        P::ReturnValue | P::Raise(_) | P::Reraise | P::CleanupReraise | P::EndFinally => term,
        P::SetupBlock(t) => Effect { fall: Some(0), jump: None, handler: Some((t as usize, depth + 1)) },
        P::PopBlock => f(0),
        P::PushExcInfo => f(1),
        P::PopExcInfo(_) => f(-1),
        P::UnwindExc(_) => f(-2),
        P::CheckExcMatch | P::ExcStarWrap | P::ExcStarSplit | P::ExcStarEnd => f(0),
        P::SetupWith(t) => Effect { fall: Some(1), jump: None, handler: Some((t as usize, depth + 1)) },
        P::WithCallExit => f(0),
        P::WithExceptStart => f(1),
        P::WithExceptEnd(t) => Effect { fall: Some(-3), jump: Some((t as usize, -3)), handler: None },
        P::ImportName(_) => f(-1),
        P::ImportFrom(_) => f(1),
        P::LoadBuildClass | P::LoadAssertionError => f(1),
        P::CallIntrinsic1(_) => f(0),
        P::CallIntrinsic2(_) => f(-1),
        P::MatchSequence | P::MatchMapping | P::MatchLen(..) => f(1),
        P::MatchKeys(n) | P::MatchRest(n) => f(1 - n as i32),
        P::MatchClass(..) => f(-1),
        P::MatchSeqItem(_) | P::MatchStarSlice(..) => f(0),
        P::YieldValue | P::GetAwaitable | P::GetYieldFromIter | P::GetAIter | P::AsyncGenWrap => f(0),
        P::YieldFrom => f(-1),
        P::GetANext | P::BeforeAsyncWith => f(1),
        P::EndAsyncFor(t) => Effect { fall: None, jump: Some((t as usize, -2)), handler: None },
        P::LoadName(_) | P::LoadClassDeref(_) | P::LoadLocals => f(1),
        P::StoreName(_) | P::ImportStar => f(-1),
        P::DelName(_) | P::SetupAnnotations | P::LoadFromDictOrDeref(_) | P::LoadFromDictOrGlobals(_) => f(0),
    })
}

/// Stack depth and handler nesting before every reachable op, and the ops control reaches other
/// than by falling through.
struct Flow {
    depth: Vec<Option<i32>>,
    /// Handler targets active before each op (innermost last).
    blocks: Vec<Option<Rc<Vec<usize>>>>,
    target: Vec<bool>,
    max_depth: i32,
}

fn flow(code: &Code) -> Result<Flow, String> {
    let n = code.ops.len();
    let mut depth: Vec<Option<i32>> = vec![None; n + 1];
    let mut blocks: Vec<Option<Rc<Vec<usize>>>> = vec![None; n + 1];
    let mut target = vec![false; n + 1];
    let mut max_depth = 0;
    let mut work = vec![0usize];
    depth[0] = Some(0);
    blocks[0] = Some(Rc::new(Vec::new()));
    type Blocks = Vec<Option<Rc<Vec<usize>>>>;
    let visit = |depth: &mut Vec<Option<i32>>, blocks: &mut Blocks, at: usize, d: i32, b: Rc<Vec<usize>>, work: &mut Vec<usize>| -> Result<(), String> {
        if at >= n {
            return Err(format!("control runs past the end at {at}"));
        }
        if d < 0 {
            return Err(format!("negative stack depth at {at}"));
        }
        match depth[at] {
            Some(old) if old != d => return Err(format!("stack depth {old} / {d} at {at}")),
            Some(_) => {
                if blocks[at].as_deref() != Some(&*b) {
                    return Err(format!("handler nesting differs at {at}"));
                }
            }
            None => {
                depth[at] = Some(d);
                blocks[at] = Some(b);
                work.push(at);
            }
        }
        Ok(())
    };
    while let Some(i) = work.pop() {
        let d = depth[i].unwrap();
        let b = blocks[i].clone().unwrap();
        max_depth = max_depth.max(d);
        let op = &code.ops[i];
        let e = effect(op, d)?;
        let mut nb = b.clone();
        match op {
            P::SetupBlock(t) | P::SetupWith(t) => {
                let mut v = (*b).clone();
                v.push(*t as usize);
                nb = Rc::new(v);
            }
            P::PopBlock => {
                let mut v = (*b).clone();
                if v.pop().is_none() {
                    return Err(format!("PopBlock without a block at {i}"));
                }
                nb = Rc::new(v);
            }
            _ => {}
        }
        if let Some((t, hd)) = e.handler {
            target[t] = true;
            max_depth = max_depth.max(hd);
            visit(&mut depth, &mut blocks, t, hd, b.clone(), &mut work)?;
        }
        if let Some(fd) = e.fall {
            let nd = d + fd;
            max_depth = max_depth.max(nd);
            visit(&mut depth, &mut blocks, i + 1, nd, nb.clone(), &mut work)?;
        }
        if let Some((t, jd)) = e.jump {
            target[t] = true;
            visit(&mut depth, &mut blocks, t, d + jd, nb, &mut work)?;
        }
    }
    Ok(Flow { depth, blocks, target, max_depth })
}

/// Locals definitely bound before each op (forward analysis; `del` unbinds, a handler entry
/// sees what every op of its protected range sees).
fn bound(code: &Code, fl: &Flow, nparams: usize) -> Vec<Option<Vec<u64>>> {
    let n = code.ops.len();
    let nl = code.varnames.len();
    let words = nl.div_ceil(64).max(1);
    let mut st: Vec<Option<Vec<u64>>> = vec![None; n + 1];
    let mut init = vec![0u64; words];
    for i in 0..nparams.min(nl) {
        init[i / 64] |= 1 << (i % 64);
    }
    st[0] = Some(init);
    let mut work = vec![0usize];
    let merge = |st: &mut Vec<Option<Vec<u64>>>, at: usize, s: &[u64], work: &mut Vec<usize>| {
        if at > n || fl.depth[at].is_none() {
            return;
        }
        match &mut st[at] {
            None => {
                st[at] = Some(s.to_vec());
                work.push(at);
            }
            Some(old) => {
                let mut changed = false;
                for (o, x) in old.iter_mut().zip(s) {
                    let v = *o & *x;
                    if v != *o {
                        *o = v;
                        changed = true;
                    }
                }
                if changed {
                    work.push(at);
                }
            }
        }
    };
    while let Some(i) = work.pop() {
        let s = st[i].clone().unwrap();
        if let Some(b) = &fl.blocks[i] {
            for &h in b.iter() {
                merge(&mut st, h, &s, &mut work);
            }
        }
        let mut out = s.clone();
        match code.ops[i] {
            P::StoreFast(x) => out[x as usize / 64] |= 1 << (x % 64),
            P::DelFast(x) => out[x as usize / 64] &= !(1 << (x % 64)),
            _ => {}
        }
        let d = fl.depth[i].unwrap_or(0);
        if let Ok(e) = effect(&code.ops[i], d) {
            if let Some((t, _)) = e.handler {
                merge(&mut st, t, &s, &mut work);
            }
            if e.fall.is_some() {
                merge(&mut st, i + 1, &out, &mut work);
            }
            if let Some((t, _)) = e.jump {
                merge(&mut st, t, &out, &mut work);
            }
        }
    }
    st
}

fn has(set: &[u64], i: usize) -> bool {
    set.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 != 0)
}

/// The prototype of a code object, or why it does not translate.
pub fn translate(code: &Rc<Code>) -> Result<Proto<Interp>, String> {
    translate_with(code, Site::default())
}

fn translate_with(code: &Rc<Code>, site: Site) -> Result<Proto<Interp>, String> {
    // A class body of the dynamic tier receives its namespace in register 0.
    let ns_param = (dynamic() && code.has(CO_CLASS_BODY)) as usize;
    let nlocals = code.varnames.len() + ns_param;
    let ncells = code.cellvars.len() + code.freevars.len();
    let nparams = code.argcount as usize
        + code.kwonly as usize
        + code.has(CO_VARARGS) as usize
        + code.has(CO_VARKEYWORDS) as usize
        + ns_param;
    let fl = flow(code)?;
    // Locals that do not fit below the cells and the stack live past them (`hi_base..`),
    // reached through `MoveFrom` / `MoveTo`.
    let rest = ncells + fl.max_depth as usize + 1;
    let low = nlocals.min(MAX_REGS.saturating_sub(rest));
    if low + rest > MAX_REGS || low < nparams.min(nlocals) {
        return Err(format!("{} registers", nlocals + rest));
    }
    let sbase = low + ncells;
    let total = sbase + fl.max_depth as usize + 1;
    let hi_base = total;
    if hi_base + (nlocals - low) > lumen_vm::bytecode::MAX_REGS {
        return Err(format!("{} registers", nlocals + rest));
    }
    let bound = bound(code, &fl, nparams);
    let mut t = Tr {
        code,
        b: Builder::new(&code.name, nparams as u8, false),
        vs: Vec::new(),
        sbase: sbase as u8,
        scratch: (total - 1) as u8,
        cell_base: low as u8,
        low,
        hi_base,
        op_pc: vec![usize::MAX; code.ops.len() + 1],
        fwd: Vec::new(),
        ext_fwd: Vec::new(),
        last_def: None,
        inplace: Vec::new(),
        dead: Vec::new(),
        pcmap: Vec::new(),
        nconsts: code.consts.len() as u32,
        name_k: vec![None; code.names.len()],
        awaiting: false,
        super_at: None,
    };
    for v in code.consts.iter() {
        t.b.konst(v.clone());
    }
    t.b.reserve_wide(hi_base + (nlocals - low));
    t.b.bind(code.kwonly != 0 || code.has(CO_VARARGS) || code.has(CO_VARKEYWORDS));
    t.b.line(code.first_line);
    if ncells != 0 {
        t.b.ext(ENTER, low as u8, code.cellvars.len() as u8, code.freevars.len() as u8);
    } else if fl.target[0] {
        // Nothing branches to pc 0, so a trap there is only reached at frame entry.
        t.b.word(Op::Nop as u32);
    }
    if dynamic() {
        let argc = code.argcount as usize;
        let kwonly = code.kwonly as usize;
        let collects = kwonly != 0 || code.has(CO_VARKEYWORDS);
        let nfree = code.freevars.len();
        if nparams < low {
            t.b.ext(INIT_UNBOUND, nparams as u8, (low - nparams) as u8, 0);
        }
        if collects {
            t.b.ext(BIND_NAMES, argc as u8, 0, 0);
        }
        if code.has(CO_VARARGS) {
            t.b.ext(BIND_REST, (argc + kwonly) as u8, 0, 0);
        }
        if site.defaults {
            t.b.ext(CHECK_ARGS, argc as u8, 0, nfree as u8);
            for i in 0..argc {
                t.b.ext(BIND_DEFAULT, i as u8, i as u8, nfree as u8);
                t.b.aux(argc as u32);
            }
        }
        for j in 0..kwonly {
            let name = t.b.konst(Value::str(&code.varnames[argc + j]));
            t.b.ext(KW_TAKE, (argc + j) as u8, 0, 0);
            t.b.aux(name);
            let up = if site.kwdefaults { nfree + site.defaults as usize } else { 255 };
            t.b.ext(KW_DEFAULT, (argc + j) as u8, 0, up as u8);
            t.b.aux(name);
        }
        if collects {
            let target = if code.has(CO_VARKEYWORDS) { (argc + kwonly + code.has(CO_VARARGS) as usize) as u8 } else { 255 };
            t.b.ext(KW_REST, target, 0, 0);
        }
    }
    let mut fused = false;
    for i in 0..code.ops.len() {
        let Some(d) = fl.depth[i] else { continue };
        if fused {
            // The second op of a compare-and-jump pair (never a branch target).
            fused = false;
            continue;
        }
        if fl.target[i] {
            t.flush();
            t.last_def = None;
        }
        t.vs_reset_to(d as usize, fl.target[i]);
        t.op_pc[i] = t.b.pc();
        t.b.line(code.line_at(i));
        let start = t.b.pc();
        let next_is_target = fl.target.get(i + 1).copied().unwrap_or(false);
        fused = t.op(i, &code.ops[i], bound[i].as_deref().unwrap_or(&[]), next_is_target)?;
        t.note_pcs(start, i);
    }
    t.finish(code, nlocals, ncells)
}

/// `CHECK_BOUND` / `DEL_FAST` operands for local `x` whose value is in register `r`: the local's
/// index is `r` itself, or `b | (c - 1) << 8` when `c != 0`.
fn bound_operands(x: usize, r: u8) -> (u8, u8, u8) {
    if x == r as usize {
        (r, 0, 0)
    } else {
        (r, x as u8, (x >> 8) as u8 + 1)
    }
}

struct Tr<'a> {
    code: &'a Code,
    b: Builder<Interp>,
    vs: Vec<Ent>,
    sbase: u8,
    scratch: u8,
    cell_base: u8,
    /// Locals `0..low` are registers `0..low`; local `x >= low` is register `hi_base + x - low`.
    low: usize,
    hi_base: usize,
    /// Shared pc of each legacy op.
    op_pc: Vec<usize>,
    /// Forward core branches: (label, legacy target).
    fwd: Vec<(Label, usize)>,
    /// Forward extension-op branch targets: (aux word pc, legacy target).
    ext_fwd: Vec<(usize, usize)>,
    /// The last instruction (its pc) writes only `A`, the stack register of the top entry.
    last_def: Option<(usize, usize)>,
    inplace: Vec<u32>,
    dead: Vec<(u32, [u8; 3])>,
    /// `(first word, legacy op)` per emitted run.
    pcmap: Vec<(usize, u32)>,
    nconsts: u32,
    name_k: Vec<Option<u32>>,
    /// `GET_AWAITABLE` ran and its `YIELD_FROM` has not (dynamic tier).
    awaiting: bool,
    /// The op index of a `super()` call whose result only an attribute read may use (dynamic tier).
    super_at: Option<usize>,
}

impl Tr<'_> {
    fn reg(&self, i: usize) -> u8 {
        self.sbase + i as u8
    }

    /// The register of local `x >= low`.
    fn wide(&self, x: u32) -> u32 {
        (self.hi_base + x as usize - self.low) as u32
    }

    fn note_pcs(&mut self, start: usize, legacy: usize) {
        if self.b.pc() > start || self.pcmap.is_empty() {
            self.pcmap.push((start, legacy as u32));
        }
    }

    fn vs_reset_to(&mut self, d: usize, target: bool) {
        if target || self.vs.len() != d {
            debug_assert!(target || self.vs.len() == d, "simulated depth {} != {}", self.vs.len(), d);
            self.vs.clear();
            for i in 0..d {
                let r = self.reg(i);
                self.vs.push(Ent::Reg(r));
            }
        }
    }

    fn name_const(&mut self, i: u32) -> u32 {
        if let Some(k) = self.name_k[i as usize] {
            return k;
        }
        let k = self.b.konst(Value::Obj(self.code.names[i as usize].clone()));
        self.name_k[i as usize] = Some(k);
        k
    }

    // ---- the simulated stack ------------------------------------------------------------

    fn push_reg(&mut self, r: u8) {
        self.vs.push(Ent::Reg(r));
    }

    /// Push the result an instruction just wrote into the next stack register.
    fn push_def(&mut self, pc: usize) {
        let d = self.vs.len();
        let r = self.reg(d);
        self.vs.push(Ent::Reg(r));
        self.last_def = Some((pc, d));
    }

    /// Push the result an instruction wrote into `a`, the first register of its own input
    /// window (not retargetable).
    fn push_win(&mut self, a: u8) {
        debug_assert_eq!(a, self.reg(self.vs.len()));
        self.vs.push(Ent::Reg(a));
        self.last_def = None;
    }

    fn top(&self, k: usize) -> usize {
        self.vs.len() - 1 - k
    }

    /// Load a constant into register `r`.
    fn load_const(&mut self, r: u8, k: u32) {
        let v = &self.code.consts.get(k as usize);
        match v {
            Some(Value::Int(n)) if self.b.load_int(r, *n).is_some() => {}
            Some(Value::Bool(b)) => {
                self.b.abc(Op::LoadBool, r, *b as u8, 0);
            }
            _ => self.b.load_k(r, k),
        }
    }

    /// The register entry `i` lives in (a constant is loaded into its stack register).
    fn operand(&mut self, i: usize) -> u8 {
        match self.vs[i] {
            Ent::Reg(r) => r,
            Ent::Const(k) => {
                let r = self.reg(i);
                self.load_const(r, k);
                self.vs[i] = Ent::Reg(r);
                self.last_def = None;
                r
            }
        }
    }

    /// Entry `i` into its own stack register.
    fn materialize(&mut self, i: usize) {
        let home = self.reg(i);
        match self.vs[i] {
            Ent::Reg(r) if r == home => {}
            Ent::Reg(r) => {
                self.b.abc(Op::Move, home, r, 0);
                self.vs[i] = Ent::Reg(home);
                self.last_def = None;
            }
            Ent::Const(k) => {
                self.load_const(home, k);
                self.vs[i] = Ent::Reg(home);
                self.last_def = None;
            }
        }
    }

    /// Entries `from..` into their own stack registers (lowest first: safe under the invariant).
    fn flush_from(&mut self, from: usize) {
        for i in from..self.vs.len() {
            self.materialize(i);
        }
    }

    fn flush(&mut self) {
        self.flush_from(0);
    }

    /// Every entry into its own stack register when the invariant may not hold (after a
    /// permutation): a parallel move through the scratch register.
    fn shuffle(&mut self) {
        let n = self.vs.len();
        // Pending moves `dst <- src` for entries not home; constants load last.
        let mut moves: Vec<(u8, u8)> = Vec::new();
        for i in 0..n {
            if let Ent::Reg(r) = self.vs[i] {
                let home = self.reg(i);
                if r != home {
                    moves.push((home, r));
                }
            }
        }
        while !moves.is_empty() {
            let ready = (0..moves.len()).find(|&m| {
                let dst = moves[m].0;
                !moves.iter().any(|&(_, s)| s == dst)
            });
            match ready {
                Some(m) => {
                    let (dst, src) = moves.remove(m);
                    self.b.abc(Op::Move, dst, src, 0);
                }
                None => {
                    let (dst, src) = moves[0];
                    let _ = dst;
                    self.b.abc(Op::Move, self.scratch, src, 0);
                    for mv in moves.iter_mut() {
                        if mv.1 == src {
                            mv.1 = self.scratch;
                        }
                    }
                }
            }
        }
        for i in 0..n {
            let home = self.reg(i);
            if let Ent::Const(k) = self.vs[i] {
                self.load_const(home, k);
            }
            self.vs[i] = Ent::Reg(home);
        }
        self.last_def = None;
    }

    /// Before local `r` is written: entries still reading its old value get their own copy.
    fn protect_local(&mut self, r: u8) {
        for i in 0..self.vs.len() {
            if self.vs[i] == Ent::Reg(r) {
                let home = self.reg(i);
                self.b.abc(Op::Move, home, r, 0);
                self.vs[i] = Ent::Reg(home);
                self.last_def = None;
            }
        }
    }

    fn pop(&mut self) -> Ent {
        self.vs.pop().expect("simulated stack underflow")
    }

    fn pop_n(&mut self, n: usize) {
        let l = self.vs.len() - n;
        self.vs.truncate(l);
    }

    // ---- emission helpers -----------------------------------------------------------------

    fn ext(&mut self, op: u8, a: u8, b: u8, c: u8) -> usize {
        self.last_def = None;
        self.b.ext(op, a, b, c)
    }

    fn aux(&mut self, w: u32) {
        self.b.aux(w);
    }

    /// An extension-op branch target aux word for legacy op `t`.
    fn ext_target(&mut self, t: usize) {
        if self.op_pc[t] != usize::MAX {
            let pc = self.op_pc[t] as u32;
            self.b.aux(pc);
        } else {
            let at = self.b.pc();
            self.b.aux(0);
            self.ext_fwd.push((at, t));
        }
    }

    /// A core branch (`op` with `a`, `aux`) to legacy op `t`.
    fn branch(&mut self, op: Op, a: u8, aux: Option<u32>, t: usize) -> Result<(), String> {
        self.last_def = None;
        if self.op_pc[t] != usize::MAX {
            let op = if op == Op::Jump { Op::JumpBack } else { op };
            self.b.jump_to(op, a, aux, self.op_pc[t]).map_err(|e| e.msg)
        } else {
            let l = match aux {
                Some(x) if op.info().aux == lumen_vm::bytecode::Aux::One => {
                    let l = self.b.cmp_jump(op, a, (x & 0xff) as u8, x & lumen_vm::bytecode::CMP_NEGATE != 0);
                    l
                }
                _ => self.b.jump(op, a),
            };
            self.fwd.push((l, t));
            Ok(())
        }
    }

    /// The registers of the top `n` entries, flushed so they are consecutive: the first.
    fn window(&mut self, n: usize) -> u8 {
        let from = self.vs.len() - n;
        self.flush_from(from);
        self.reg(from)
    }

    // ---- ops ------------------------------------------------------------------------------

    /// Translate one op; `true` when it fused with the next one.
    fn op(&mut self, i: usize, op: &P, bound: &[u64], next_is_target: bool) -> Result<bool, String> {
        let code = self.code;
        if dynamic() {
            if let Some(fused) = self.dynamic_op(i, op, next_is_target)? {
                return Ok(fused);
            }
        }
        match *op {
            P::Nop => {}
            P::Pop => {
                // CPython drops a discarded value at once (`__del__`, weakref callbacks, closing
                // files): a stack register must not keep it alive until it is reused.
                if let Ent::Reg(r) = self.pop() {
                    if r >= self.sbase && !self.vs.contains(&Ent::Reg(r)) {
                        self.ext(DISCARD, r, 0, 0);
                    }
                }
            }
            P::Dup => {
                let e = *self.vs.last().unwrap();
                self.vs.push(e);
                self.last_def = None;
            }
            P::DupTwo => {
                let n = self.vs.len();
                let (a, b) = (self.vs[n - 2], self.vs[n - 1]);
                self.vs.push(a);
                self.vs.push(b);
                self.last_def = None;
            }
            P::Swap(k) => {
                let l = self.vs.len();
                self.vs.swap(l - 1, l - k as usize);
                self.shuffle();
            }
            P::Rot3 => {
                let c = self.pop();
                let l = self.vs.len();
                self.vs.insert(l - 2, c);
                self.shuffle();
            }
            P::Rot4 => {
                let c = self.pop();
                let l = self.vs.len();
                self.vs.insert(l - 3, c);
                self.shuffle();
            }
            P::LoadConst(k) => {
                self.vs.push(Ent::Const(k));
                self.last_def = None;
            }
            P::LoadFast(x) if (x as usize) < self.low => {
                if !has(bound, x as usize) {
                    self.ext(CHECK_BOUND, x as u8, 0, 0);
                }
                self.push_reg(x as u8);
                self.last_def = None;
            }
            P::LoadFast(x) => {
                let r = self.reg(self.vs.len());
                let pc = self.b.pc();
                self.b.abc(Op::MoveFrom, r, 0, 0);
                self.b.word(self.wide(x));
                if has(bound, x as usize) {
                    self.push_def(pc);
                } else {
                    let (a, b, c) = bound_operands(x as usize, r);
                    self.ext(CHECK_BOUND, a, b, c);
                    self.push_reg(r);
                    self.last_def = None;
                }
            }
            P::StoreFast(x) if (x as usize) < self.low => self.store_local(x as u8),
            P::StoreFast(x) => {
                let t = self.top(0);
                let r = self.operand(t);
                self.b.abc(Op::MoveTo, r, 0, 0);
                self.b.word(self.wide(x));
                if r >= self.sbase && !self.vs[..t].contains(&Ent::Reg(r)) {
                    self.b.abc(Op::LoadNil, r, 0, 0);
                }
                self.pop();
                self.last_def = None;
            }
            P::DelFast(x) if (x as usize) < self.low => {
                self.protect_local(x as u8);
                self.ext(DEL_FAST, x as u8, 0, 0);
            }
            P::DelFast(x) => {
                let s = self.scratch;
                self.b.abc(Op::MoveFrom, s, 0, 0);
                self.b.word(self.wide(x));
                let (a, b, c) = bound_operands(x as usize, s);
                self.ext(DEL_FAST, a, b, c);
                self.b.abc(Op::MoveTo, s, 0, 0);
                self.b.word(self.wide(x));
            }
            P::LoadGlobal(n) => {
                let k = self.name_const(n);
                let d = self.vs.len();
                let r = self.reg(d);
                let pc = self.b.pc();
                self.b.keyed(Op::GetGlobal, r, 0, k);
                self.push_def(pc);
            }
            P::StoreGlobal(n) => {
                let k = self.name_const(n);
                let t = self.top(0);
                let v = self.operand(t);
                self.b.keyed(Op::SetGlobal, v, 0, k);
                self.pop();
                self.last_def = None;
            }
            P::DelGlobal(n) => {
                let k = self.name_const(n);
                self.ext(DEL_GLOBAL, 0, 0, 0);
                self.aux(k);
            }
            P::LoadDeref(c) => {
                let d = self.vs.len();
                let r = self.reg(d);
                let pc = self.ext(LOAD_DEREF, r, self.cell_base + c as u8, c as u8);
                self.push_def(pc);
            }
            P::StoreDeref(c) => {
                let t = self.top(0);
                let v = self.operand(t);
                self.b.abc(Op::SetCell, self.cell_base + c as u8, v, 0);
                self.pop();
                self.last_def = None;
            }
            P::DelDeref(c) => {
                self.ext(DEL_DEREF, self.cell_base + c as u8, c as u8, 0);
            }
            P::LoadClosure(c) => {
                self.push_reg(self.cell_base + c as u8);
                self.last_def = None;
            }
            P::LoadAttr(n) => {
                let k = self.name_const(n);
                let t = self.top(0);
                let o = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.b.pc();
                self.b.keyed(Op::GetField, r, o, k);
                self.kill(pc, &[o], Some(r));
                self.push_def(pc);
            }
            P::LoadMethod(n) => {
                let k = self.name_const(n);
                let t = self.top(0);
                let o = self.operand(t);
                self.pop();
                let a = self.reg(self.vs.len());
                let pc = self.b.pc();
                self.b.keyed(Op::Method, a, o, k);
                if o != a + 1 {
                    self.kill(pc, &[o], Some(a));
                }
                self.last_def = None;
                self.push_reg(a);
                self.push_reg(a + 1);
            }
            P::CallMethod(argc) => {
                let n = argc as usize + 2;
                let a = self.window(n);
                self.pop_n(n);
                self.b.abc(Op::Call, a, n as u8, 2);
                self.last_def = None;
                self.push_reg(a);
            }
            P::StoreAttr(n) => {
                let k = self.name_const(n);
                let (to, tv) = (self.top(0), self.top(1));
                let o = self.operand(to);
                let v = self.operand(tv);
                let pc = self.b.pc();
                self.b.keyed(Op::SetField, v, o, k);
                self.pop_n(2);
                self.kill(pc, &[v, o], None);
                self.last_def = None;
            }
            P::DelAttr(n) => {
                let k = self.name_const(n);
                let t = self.top(0);
                let o = self.operand(t);
                self.ext(DEL_ATTR, o, 0, 0);
                self.aux(k);
                self.pop();
            }
            P::Subscr => {
                let (tk, to) = (self.top(0), self.top(1));
                let key = self.operand(tk);
                let o = self.operand(to);
                self.pop_n(2);
                let r = self.reg(self.vs.len());
                let pc = self.b.abc(Op::GetIndex, r, o, key);
                self.kill(pc, &[o, key], Some(r));
                self.push_def(pc);
            }
            P::StoreSubscr => {
                let (tk, to, tv) = (self.top(0), self.top(1), self.top(2));
                let key = self.operand(tk);
                let o = self.operand(to);
                let v = self.operand(tv);
                let pc = self.b.abc(Op::SetIndex, v, o, key);
                self.pop_n(3);
                self.kill(pc, &[v, o, key], None);
                self.last_def = None;
            }
            P::DelSubscr => {
                let (tk, to) = (self.top(0), self.top(1));
                let key = self.operand(tk);
                let o = self.operand(to);
                self.ext(DEL_SUBSCR, o, key, 0);
                self.pop_n(2);
            }
            P::Binary(op) => self.binary(op, false),
            P::Inplace(op) => self.binary(op, true),
            P::Unary(op) => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = match op {
                    UnOp::Neg => self.b.abc(Op::Neg, r, x, 0),
                    UnOp::Not => self.b.abc(Op::Not, r, x, 0),
                    UnOp::Pos => self.ext(UNARY_POS, r, x, 0),
                    UnOp::Invert => self.ext(UNARY_INVERT, r, x, 0),
                };
                self.kill(pc, &[x], Some(r));
                self.push_def(pc);
            }
            P::Compare(op) => {
                if let (Some(cop), false) = (core_cmp(op), next_is_target) {
                    if let Some(jump @ (P::JumpIfFalse(_) | P::JumpIfTrue(_))) = code.ops.get(i + 1) {
                        let (ty, tx) = (self.top(0), self.top(1));
                        let y = self.operand(ty);
                        let x = self.operand(tx);
                        self.pop_n(2);
                        self.flush();
                        let (t, negate) = match *jump {
                            P::JumpIfFalse(t) => (t, true),
                            P::JumpIfTrue(t) => (t, false),
                            _ => unreachable!(),
                        };
                        let jop = match cop {
                            Op::Eq => Op::JumpIfEq,
                            Op::Ne => Op::JumpIfNe,
                            Op::Lt => Op::JumpIfLt,
                            Op::Le => Op::JumpIfLe,
                            Op::Gt => Op::JumpIfGt,
                            _ => Op::JumpIfGe,
                        };
                        let aux = y as u32 | if negate { lumen_vm::bytecode::CMP_NEGATE } else { 0 };
                        let pc = self.b.pc();
                        self.branch(jop, x, Some(aux), t as usize)?;
                        self.kill(pc, &[x, y], None);
                        return Ok(true);
                    }
                }
                let (ty, tx) = (self.top(0), self.top(1));
                let y = self.operand(ty);
                let x = self.operand(tx);
                self.pop_n(2);
                let r = self.reg(self.vs.len());
                let pc = match core_cmp(op) {
                    Some(cop) => self.b.abc(cop, r, x, y),
                    None => {
                        let e = match op {
                            CmpOp::Is => IS,
                            CmpOp::IsNot => IS_NOT,
                            CmpOp::In => IN,
                            _ => NOT_IN,
                        };
                        self.ext(e, r, x, y)
                    }
                };
                self.kill(pc, &[x, y], Some(r));
                self.push_def(pc);
            }
            P::Jump(t) => {
                self.flush();
                self.branch(Op::Jump, 0, None, t as usize)?;
            }
            P::JumpIfFalse(t) | P::JumpIfTrue(t) => {
                let tt = self.top(0);
                let x = self.operand(tt);
                self.pop();
                self.flush();
                let jop = if matches!(op, P::JumpIfFalse(_)) { Op::JumpIfNot } else { Op::JumpIf };
                let pc = self.b.pc();
                self.branch(jop, x, None, t as usize)?;
                self.kill(pc, &[x], None);
            }
            P::JumpIfFalseKeep(t) | P::JumpIfTrueKeep(t) => {
                self.flush();
                let x = self.reg(self.top(0));
                let jop = if matches!(op, P::JumpIfFalseKeep(_)) { Op::JumpIfNot } else { Op::JumpIf };
                self.branch(jop, x, None, t as usize)?;
                self.pop();
            }
            P::GetIter => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(GET_ITER, r, x, 0);
                self.push_def(pc);
            }
            P::ForIter(t) => {
                self.flush();
                let it = self.reg(self.top(0));
                let r = self.reg(self.vs.len());
                let pc = self.ext(FOR_ITER, r, it, 0);
                self.ext_target(t as usize);
                self.push_def(pc);
            }
            P::BuildTuple(n) | P::BuildList(n) | P::BuildSet(n) | P::BuildSetConst(n) | P::BuildString(n) | P::BuildSlice(n) => {
                let a = self.window(n as usize);
                let e = match op {
                    P::BuildTuple(_) => BUILD_TUPLE,
                    P::BuildList(_) => BUILD_LIST,
                    P::BuildSet(_) => BUILD_SET,
                    P::BuildSetConst(_) => BUILD_SET_CONST,
                    P::BuildString(_) => BUILD_STRING,
                    _ => BUILD_SLICE,
                };
                self.pop_n(n as usize);
                let _ = self.ext(e, a, n as u8, 0);
                self.push_win(a);
            }
            P::BuildMap(n) => {
                let a = self.window(2 * n as usize);
                self.pop_n(2 * n as usize);
                let _ = self.ext(BUILD_MAP, a, n as u8, 0);
                self.push_win(a);
            }
            P::ListAppend(n) | P::SetAdd(n) | P::ListExtend(n) | P::SetUpdate(n) | P::DictUpdate(n) => {
                let tv = self.top(0);
                let v = self.operand(tv);
                let tl = self.top(n as usize);
                let l = self.operand(tl);
                let e = match op {
                    P::ListAppend(_) => LIST_APPEND,
                    P::SetAdd(_) => SET_ADD,
                    P::ListExtend(_) => LIST_EXTEND,
                    P::SetUpdate(_) => SET_UPDATE,
                    _ => DICT_UPDATE,
                };
                self.ext(e, l, v, 0);
                self.pop();
            }
            P::MapAdd(n) => {
                let (tv, tk) = (self.top(0), self.top(1));
                let v = self.operand(tv);
                let k = self.operand(tk);
                let td = self.top(1 + n as usize);
                let d = self.operand(td);
                self.ext(MAP_ADD, d, k, v);
                self.pop_n(2);
            }
            P::KwMerge => {
                let tv = self.top(0);
                let v = self.operand(tv);
                let td = self.top(1);
                let d = self.operand(td);
                let tf = self.top(3);
                let f = self.operand(tf);
                self.ext(KW_MERGE, d, v, f);
                self.pop();
            }
            P::ListToTuple => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(LIST_TO_TUPLE, r, x, 0);
                self.push_def(pc);
            }
            P::UnpackSequence(n) => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                self.ext(UNPACK, r, x, n as u8);
                for _ in 0..n {
                    let d = self.vs.len();
                    let r = self.reg(d);
                    self.push_reg(r);
                }
            }
            P::UnpackEx(before, after) => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                self.ext(UNPACK_EX, r, x, 0);
                self.aux(before | after << 16);
                for _ in 0..before + after + 1 {
                    let d = self.vs.len();
                    let r = self.reg(d);
                    self.push_reg(r);
                }
            }
            P::FormatValue(conv, spec) => {
                let n = 1 + spec as usize;
                let a = self.window(n);
                self.pop_n(n);
                let _ = self.ext(FORMAT, a, conv, spec as u8);
                self.push_win(a);
            }
            P::MakeFunction(flags) => {
                let n = 1 + popcount4(flags) as usize;
                let a = self.window(n);
                self.pop_n(n);
                let _ = self.ext(MAKE_FUNCTION, a, flags as u8, 0);
                self.push_win(a);
            }
            P::Call(argc) => {
                let n = argc as usize + 1;
                let a = self.window(n);
                self.pop_n(n);
                self.b.abc(Op::Call, a, n as u8, 2);
                self.last_def = None;
                self.push_reg(a);
            }
            P::CallKw(argc) => {
                let n = argc as usize + 2;
                let a = self.window(n);
                self.pop_n(n);
                self.ext(CALL_KW, a, argc as u8, 0);
                self.push_reg(a);
            }
            P::CallEx(flags) => {
                let n = 2 + (flags & 1) as usize;
                let a = self.window(n);
                self.pop_n(n);
                self.ext(CALL_EX, a, flags as u8, 0);
                self.push_reg(a);
            }
            P::ReturnValue => {
                let t = self.top(0);
                let x = self.operand(t);
                self.b.abc(Op::Return, x, 2, 0);
                self.pop();
                self.last_def = None;
            }
            P::Raise(n) => {
                let a = if n == 0 { 0 } else { self.window(n as usize) };
                self.pop_n(n as usize);
                self.ext(RAISE, a, n as u8, 0);
            }
            P::SetupBlock(t) => {
                self.flush();
                let slot = self.reg(self.vs.len());
                self.branch(Op::PushHandler, slot, None, t as usize)?;
            }
            P::PopBlock => {
                self.b.abc(Op::PopHandler, 0, 0, 0);
                self.last_def = None;
            }
            P::PushExcInfo => {
                self.flush();
                let a = self.reg(self.top(0));
                self.ext(PUSH_EXC_INFO, a, a + 1, 0);
                let r = self.reg(self.vs.len());
                self.push_reg(r);
            }
            P::PopExcInfo(keep) => {
                self.flush();
                let idx = self.vs.len() - 1 - keep as usize;
                self.ext(SET_HANDLED, self.reg(idx), 0, 0);
                self.vs.remove(idx);
                self.shuffle();
            }
            P::UnwindExc(keep) => {
                self.flush();
                let idx = self.vs.len() - 2 - keep as usize;
                self.ext(SET_HANDLED, self.reg(idx), 0, 0);
                self.vs.remove(idx);
                self.vs.remove(idx);
                self.shuffle();
            }
            P::CheckExcMatch => {
                let (tt, te) = (self.top(0), self.top(1));
                let ty = self.operand(tt);
                let exc = self.operand(te);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(CHECK_EXC, r, exc, ty);
                self.push_def(pc);
            }
            P::ExcStarWrap | P::ExcStarEnd => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let e = if matches!(op, P::ExcStarWrap) { EXC_STAR_WRAP } else { EXC_STAR_END };
                let pc = self.ext(e, r, x, 0);
                self.push_def(pc);
            }
            P::ExcStarSplit => {
                let a = self.window(2);
                self.ext(EXC_STAR_SPLIT, a, 0, 0);
            }
            P::Reraise => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                self.ext(RERAISE, x, 0, 0);
            }
            P::CleanupReraise => {
                let a = self.window(3);
                self.pop_n(3);
                self.ext(CLEANUP_RERAISE, a, 0, 0);
            }
            P::EndFinally => {
                let a = self.window(2);
                self.pop_n(2);
                self.ext(END_FINALLY, a, 0, 0);
            }
            P::SetupWith(t) => {
                self.flush();
                let a = self.reg(self.top(0));
                self.ext(SETUP_WITH, a, a + 1, 0);
                let slot = a + 1;
                self.branch(Op::PushHandler, slot, None, t as usize)?;
                self.push_reg(slot);
            }
            P::WithCallExit => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(WITH_CALL_EXIT, r, x, 0);
                self.push_def(pc);
            }
            P::WithExceptStart => {
                let (te, tx) = (self.top(0), self.top(1));
                let exc = self.operand(te);
                let exit = self.operand(tx);
                let r = self.reg(self.vs.len());
                let pc = self.ext(WITH_EXCEPT_START, r, exit, exc);
                self.push_def(pc);
            }
            P::WithExceptEnd(t) => {
                let (tr, te) = (self.top(0), self.top(1));
                let res = self.operand(tr);
                let exc = self.operand(te);
                self.pop_n(3);
                self.flush();
                self.ext(WITH_EXCEPT_END, res, exc, 0);
                self.ext_target(t as usize);
            }
            P::ImportName(n) => {
                let k = self.name_const(n);
                let (tf, tl) = (self.top(0), self.top(1));
                let from = self.operand(tf);
                let level = self.operand(tl);
                self.pop_n(2);
                let r = self.reg(self.vs.len());
                let pc = self.ext(IMPORT_NAME, r, level, from);
                self.aux(k);
                self.push_def(pc);
            }
            P::ImportFrom(n) => {
                let k = self.name_const(n);
                let t = self.top(0);
                let m = self.operand(t);
                let r = self.reg(self.vs.len());
                let pc = self.ext(IMPORT_FROM, r, m, 0);
                self.aux(k);
                self.push_def(pc);
            }
            P::LoadBuildClass | P::LoadAssertionError => {
                let r = self.reg(self.vs.len());
                let e = if matches!(op, P::LoadBuildClass) { LOAD_BUILD_CLASS } else { LOAD_ASSERTION_ERROR };
                let pc = self.ext(e, r, 0, 0);
                self.push_def(pc);
            }
            P::CallIntrinsic1(k) => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(INTRINSIC1, r, x, k as u8);
                self.push_def(pc);
            }
            P::CallIntrinsic2(k) => {
                let (ty, tx) = (self.top(0), self.top(1));
                let y = self.operand(ty);
                let x = self.operand(tx);
                self.pop_n(2);
                let r = self.reg(self.vs.len());
                let pc = self.ext(INTRINSIC2, r, x, y);
                self.aux(k);
                self.push_def(pc);
            }
            P::MatchSequence | P::MatchMapping => {
                let t = self.top(0);
                let x = self.operand(t);
                let r = self.reg(self.vs.len());
                let e = if matches!(op, P::MatchSequence) { MATCH_SEQUENCE } else { MATCH_MAPPING };
                let pc = self.ext(e, r, x, 0);
                self.push_def(pc);
            }
            P::MatchLen(n, star) => {
                let t = self.top(0);
                let x = self.operand(t);
                let r = self.reg(self.vs.len());
                let pc = self.ext(MATCH_LEN, r, x, star as u8);
                self.aux(n);
                self.push_def(pc);
            }
            P::MatchSeqItem(k) => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(MATCH_SEQ_ITEM, r, x, 0);
                self.aux(k as u32);
                self.push_def(pc);
            }
            P::MatchStarSlice(before, after) => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(MATCH_STAR_SLICE, r, x, 0);
                self.aux(before | after << 16);
                self.push_def(pc);
            }
            P::MatchKeys(n) | P::MatchRest(n) => {
                let subj_at = if matches!(op, P::MatchKeys(_)) { self.top(n as usize) } else { self.top(n as usize + 1) };
                let subj = self.operand(subj_at);
                let a = if n == 0 { self.reg(self.vs.len()) } else { self.window(n as usize) };
                self.pop_n(n as usize);
                let e = if matches!(op, P::MatchKeys(_)) { MATCH_KEYS } else { MATCH_REST };
                let _ = self.ext(e, a, n as u8, subj);
                self.push_win(a);
            }
            P::MatchClass(npos, nkw) => {
                let ts = self.top(2);
                let subj = self.operand(ts);
                let a = self.window(2);
                self.pop_n(2);
                let _ = self.ext(MATCH_CLASS, a, subj, 0);
                self.aux(npos | nkw << 16);
                self.push_win(a);
            }
            P::YieldValue => {
                let t = self.top(0);
                let v = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(YIELD, r, v, 0);
                self.push_def(pc);
            }
            P::YieldFrom => {
                // `L: YIELD_FROM it, v, exit; JumpBack L`. A suspension resumes at the
                // `JumpBack` with the sent value in `v`, so the op sends it on; completion
                // writes the result over `it` and jumps to `exit`.
                self.flush();
                let a = self.reg(self.top(1));
                let delegate = if core::mem::take(&mut self.awaiting) { AWAIT } else { YIELD_FROM };
                let start = self.ext(delegate, a, a + 1, 0);
                let at = self.b.pc();
                self.aux(0);
                self.b.jump_to(Op::JumpBack, 0, None, start).map_err(|e| e.msg)?;
                let exit = self.b.pc() as u32;
                self.b.set_word(at, exit);
                self.pop_n(2);
                self.push_win(a);
            }
            P::GetAwaitable | P::GetYieldFromIter | P::GetAIter | P::AsyncGenWrap => {
                let t = self.top(0);
                let x = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let e = match op {
                    P::GetAwaitable => GET_AWAITABLE,
                    P::GetYieldFromIter => GET_YIELD_FROM_ITER,
                    P::GetAIter => GET_AITER,
                    _ => ASYNC_GEN_WRAP,
                };
                let pc = self.ext(e, r, x, 0);
                self.push_def(pc);
            }
            P::GetANext => {
                let t = self.top(0);
                let x = self.operand(t);
                let r = self.reg(self.vs.len());
                let pc = self.ext(GET_ANEXT, r, x, 0);
                self.push_def(pc);
            }
            P::BeforeAsyncWith => {
                self.flush();
                let a = self.reg(self.top(0));
                self.ext(BEFORE_ASYNC_WITH, a, a + 1, 0);
                self.push_reg(a + 1);
            }
            P::EndAsyncFor(t) => {
                self.flush();
                let (e, ai) = (self.reg(self.top(0)), self.reg(self.top(1)));
                self.ext(END_ASYNC_FOR, e, ai, 0);
                self.ext_target(t as usize);
                self.pop_n(2);
            }
            P::LoadName(n) | P::LoadFromDictOrGlobals(n) => {
                let k = self.name_const(n);
                let pc = if matches!(op, P::LoadName(_)) {
                    let r = self.reg(self.vs.len());
                    self.ext(LOAD_NAME, r, 0, 0)
                } else {
                    let t = self.top(0);
                    let m = self.operand(t);
                    self.pop();
                    let r = self.reg(self.vs.len());
                    self.ext(LOAD_FROM_DICT_OR_GLOBALS, r, m, 0)
                };
                self.aux(k);
                self.push_def(pc);
            }
            P::StoreName(n) => {
                let k = self.name_const(n);
                let t = self.top(0);
                let v = self.operand(t);
                let pc = self.ext(STORE_NAME, v, 0, 0);
                self.aux(k);
                self.pop();
                self.kill(pc, &[v], None);
            }
            P::DelName(n) => {
                let k = self.name_const(n);
                self.ext(DEL_NAME, 0, 0, 0);
                self.aux(k);
            }
            P::LoadClassDeref(c) => {
                let r = self.reg(self.vs.len());
                let pc = self.ext(LOAD_CLASSDEREF, r, self.cell_base + c as u8, c as u8);
                self.push_def(pc);
            }
            P::LoadFromDictOrDeref(c) => {
                let t = self.top(0);
                let m = self.operand(t);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(LOAD_FROM_DICT_OR_DEREF, r, m, c as u8);
                self.push_def(pc);
            }
            P::LoadLocals => {
                let r = self.reg(self.vs.len());
                let pc = self.ext(LOAD_LOCALS, r, 0, 0);
                self.push_def(pc);
            }
            P::SetupAnnotations => {
                self.ext(SETUP_ANNOTATIONS, 0, 0, 0);
            }
            P::ImportStar => {
                let t = self.top(0);
                let m = self.operand(t);
                self.ext(IMPORT_STAR, m, 0, 0);
                self.pop();
            }
        }
        Ok(false)
    }

    fn store_local(&mut self, x: u8) {
        let t = self.top(0);
        let others = self.vs[..t].contains(&Ent::Reg(x));
        match (self.last_def, self.vs[t]) {
            (Some((pc, d)), Ent::Reg(r)) if d == t && r == self.reg(d) && !others => {
                // Retarget the instruction that computed the value onto the local.
                let w = self.b_word(pc);
                let old = self.reg(d);
                if let Some(e) = self.dead.iter_mut().find(|e| e.0 == pc as u32) {
                    if let Some(s) = e.1.iter_mut().find(|r| **r == 255) {
                        *s = old;
                    }
                }
                self.b.set_word(pc, (w & !0xff00) | (x as u32) << 8);
            }
            (_, e) => {
                self.protect_local(x);
                match e {
                    Ent::Reg(r) if r == x => {}
                    Ent::Reg(r) => {
                        self.b.abc(Op::Move, x, r, 0);
                        // A stack register left holding the value would keep it alive after the
                        // local is rebound or deleted (CPython's refcount semantics).
                        if r >= self.sbase && !self.vs[..t].contains(&Ent::Reg(r)) {
                            self.b.abc(Op::LoadNil, r, 0, 0);
                        }
                    }
                    Ent::Const(k) => self.load_const(x, k),
                }
            }
        }
        self.pop();
        self.last_def = None;
    }

    /// The operands `regs` of the instruction at `pc` (its consumed entries already popped) that
    /// are stack registers no entry still reads: dead once it ran ([`PyProto::dead`]).
    fn kill(&mut self, pc: usize, regs: &[u8], dest: Option<u8>) {
        let mut out = [255u8; 3];
        let mut n = 0;
        for &r in regs {
            if r >= self.sbase && r < self.scratch && Some(r) != dest && !self.vs.contains(&Ent::Reg(r)) && !out.contains(&r) && n < 2 {
                out[n] = r;
                n += 1;
            }
        }
        if n != 0 {
            self.dead.push((pc as u32, out));
        }
    }

    fn b_word(&self, pc: usize) -> u32 {
        self.b.word_at(pc)
    }

    fn binary(&mut self, op: BinOp, inplace: bool) {
        let core = match op {
            BinOp::Add => Some((Op::Add, Op::AddK)),
            BinOp::Sub => Some((Op::Sub, Op::SubK)),
            BinOp::Mult => Some((Op::Mul, Op::MulK)),
            BinOp::Div => Some((Op::Div, Op::DivK)),
            BinOp::FloorDiv => Some((Op::IDiv, Op::IDivK)),
            BinOp::Mod => Some((Op::Mod, Op::ModK)),
            BinOp::Pow => Some((Op::Pow, Op::PowK)),
            _ => None,
        };
        let (ty, tx) = (self.top(0), self.top(1));
        let pc;
        let mut used = [255u8; 2];
        let r = self.reg(tx);
        match core {
            Some((rop, kop)) => {
                let yk = match self.vs[ty] {
                    Ent::Const(k) if k <= 255 && matches!(self.code.consts.get(k as usize), Some(Value::Int(_) | Value::Float(_))) => Some(k),
                    _ => None,
                };
                match yk {
                    Some(k) => {
                        let x = self.operand(tx);
                        used[0] = x;
                        pc = self.b.abc(kop, r, x, k as u8);
                    }
                    None => {
                        let y = self.operand(ty);
                        let x = self.operand(tx);
                        used = [x, y];
                        pc = self.b.abc(rop, r, x, y);
                    }
                }
                if inplace {
                    self.inplace.push(pc as u32);
                }
            }
            None => {
                let y = self.operand(ty);
                let x = self.operand(tx);
                used = [x, y];
                let base = if inplace { INPLACE_BASE } else { BIN_BASE };
                pc = self.ext(base + binop_index(op), r, x, y);
            }
        }
        self.pop_n(2);
        self.kill(pc, &used, Some(r));
        self.push_def(pc);
    }

    fn finish(mut self, code: &Rc<Code>, nlocals: usize, ncells: usize) -> Result<Proto<Interp>, String> {
        // Terminal extension ops (`RAISE`, `RERAISE`, ...) look like fall-through to the verifier.
        self.b.abc(Op::Return, 0, 1, 0);
        for (l, t) in std::mem::take(&mut self.fwd) {
            let pc = self.op_pc[t];
            if pc == usize::MAX {
                return Err(format!("branch to untranslated op {t}"));
            }
            self.b.patch(l, pc).map_err(|e| e.msg)?;
        }
        for (at, t) in std::mem::take(&mut self.ext_fwd) {
            let pc = self.op_pc[t];
            if pc == usize::MAX {
                return Err(format!("branch to untranslated op {t}"));
            }
            self.b.set_word(at, pc as u32);
        }
        let words = self.b.pc();
        // Variable tables for debuggers: locals, then the cells (a captured argument lives in its
        // cell), for the whole function.
        for (i, name) in code.varnames.iter().enumerate() {
            if !code.cellvars.contains(name) {
                let r = if i < self.low { i } else { self.hi_base + i - self.low };
                self.b.local_wide(name, r as u16, 0, words, false);
            }
        }
        for (j, name) in code.cellvars.iter().chain(code.freevars.iter()).enumerate() {
            self.b.local(name, self.cell_base + j as u8, 0, words, true);
        }
        let mut upvals = vec![lumen_vm::bytecode::debug::UpvalName { name: "__globals__".into(), cell: false }];
        upvals.extend(code.freevars.iter().map(|n| lumen_vm::bytecode::debug::UpvalName { name: n.as_ref().into(), cell: true }));
        self.b.upval_names(upvals);
        let mut pcmap = vec![0u32; words.max(1)];
        let runs = std::mem::take(&mut self.pcmap);
        for (j, &(start, legacy)) in runs.iter().enumerate() {
            let end = runs.get(j + 1).map_or(words, |r| r.0);
            for w in pcmap.iter_mut().take(end).skip(start) {
                *w = legacy;
            }
        }
        let mut inplace = std::mem::take(&mut self.inplace);
        inplace.sort_unstable();
        let data = PyProto {
            code: Rc::downgrade(code),
            pcmap: pcmap.into(),
            inplace: inplace.into(),
            dead: {
                let mut d = std::mem::take(&mut self.dead);
                d.sort_unstable_by_key(|e| e.0);
                d.into()
            },
            nlocals: nlocals as u16,
            low: self.low as u16,
            hi_base: self.hi_base as u16,
            cell_base: self.cell_base,
            ncells: ncells as u8,
            nconsts: self.nconsts,
            gen: code.flags & (CO_GENERATOR | CO_COROUTINE | CO_ASYNC_GENERATOR) != 0,
            ns_at: 1 + code.freevars.len(),
            twin: false,
        };
        #[cfg(feature = "jit")]
        let gen = data.gen;
        if self.low == nlocals {
            // The last `Return` stays: a frame's `f_lineno` may be set past the code before it.
            self.b.fold(Fold { temps: self.sbase as usize, entries: vec![words - 1] });
        }
        let p = self.b.finish(data).map_err(|e| e.to_string())?;
        // A generator body parks at every `yield`, which native code exits for: it would enter
        // and leave native code on every resume.
        #[cfg(feature = "jit")]
        if gen {
            p.tier.fstate.set(lumen_vm::exec::tier::FS_DEAD);
        }
        Ok(p)
    }
}

impl Tr<'_> {
    fn is_super(&self, name: u32) -> bool {
        self.code.names.get(name as usize).is_some_and(|o| Value::Obj(o.clone()).as_str() == Some("super"))
    }

    /// Ops that translate differently for the dynamic tier. `None` keeps the shared translation.
    fn dynamic_op(&mut self, i: usize, op: &P, next_is_target: bool) -> Result<Option<bool>, String> {
        let code = self.code;
        Ok(Some(match *op {
            P::LoadMethod(n) => return self.op(i, &P::LoadAttr(n), &[], next_is_target).map(Some),
            P::CallMethod(argc) => return self.op(i, &P::Call(argc), &[], next_is_target).map(Some),
            P::LoadBuildClass => {
                let r = self.reg(self.vs.len());
                let pc = self.ext(LOAD_BUILD_CLASS, r, 0, 0);
                self.push_def(pc);
                false
            }
            P::LoadGlobal(n) if self.is_super(n) && matches!(code.ops.get(i + 1), Some(P::Call(0))) => {
                let k = self.b.konst(Value::None);
                self.vs.push(Ent::Const(k));
                self.last_def = None;
                false
            }
            P::Call(0) if i > 0 && matches!(code.ops[i - 1], P::LoadGlobal(n) if self.is_super(n)) => {
                if !matches!(code.ops.get(i + 1), Some(P::LoadAttr(_) | P::LoadMethod(_))) {
                    let Some(j) = code.cellvars.iter().chain(code.freevars.iter()).position(|c| &**c == "__class__") else {
                        return Err("super() outside a method".into());
                    };
                    if code.argcount == 0 {
                        return Err("super() in a function without parameters".into());
                    }
                    self.pop();
                    let r = self.reg(self.vs.len());
                    let pc = self.ext(SUPER_NEW, r, self.cell_base + j as u8, 0);
                    self.push_def(pc);
                    return Ok(Some(false));
                }
                self.super_at = Some(i);
                false
            }
            P::LoadAttr(n) if i > 0 && self.super_at == Some(i - 1) => {
                self.super_at = None;
                let Some(j) = code.cellvars.iter().chain(code.freevars.iter()).position(|c| &**c == "__class__") else {
                    return Err("super() outside a method".into());
                };
                if code.argcount == 0 {
                    return Err("super() in a function without parameters".into());
                }
                let k = self.name_const(n);
                self.pop();
                let r = self.reg(self.vs.len());
                let pc = self.ext(GET_SUPER, r, self.cell_base + j as u8, 0);
                self.aux(k);
                self.push_def(pc);
                false
            }
            P::CallKw(argc) => {
                let Some(&Ent::Const(k)) = self.vs.last() else {
                    return Err("keyword names are not constant".into());
                };
                self.pop();
                let m = argc as usize + 1;
                let a = self.window(m);
                self.pop_n(m);
                self.ext(CALL_KW_K, a, argc as u8, 0);
                self.aux(k);
                self.push_win(a);
                false
            }
            P::MakeFunction(flags) => {
                let Some(&Ent::Const(k)) = self.vs.last() else {
                    return Err("a function creation without a constant code object".into());
                };
                if !matches!(&code.consts[k as usize], Value::Obj(o) if matches!(o.kind, crate::object::Kind::Code(_))) {
                    return Err("a function creation without a constant code object".into());
                }
                self.pop();
                let n = popcount4(flags) as usize;
                let a = self.window(n);
                self.pop_n(n);
                self.ext(MAKE_FUNCTION_K, a, flags as u8, 0);
                self.aux(k);
                self.push_win(a);
                false
            }
            P::BuildSlice(n) => {
                let next = code.ops.get(i + 1);
                let store = matches!(next, Some(P::StoreSubscr));
                let delete = matches!(next, Some(P::DelSubscr));
                if next_is_target || !(store || delete || matches!(next, Some(P::Subscr))) {
                    return Ok(None);
                }
                if n == 2 {
                    let k = self.b.konst(Value::None);
                    self.vs.push(Ent::Const(k));
                }
                let a = self.window(3);
                self.pop_n(3);
                if delete {
                    let to = self.top(0);
                    let o = self.operand(to);
                    self.ext(SLICE_SET, o, 255, a);
                    self.pop();
                } else if store {
                    let (to, tv) = (self.top(0), self.top(1));
                    let o = self.operand(to);
                    let v = self.operand(tv);
                    self.ext(SLICE_SET, o, v, a);
                    self.pop_n(2);
                } else {
                    let to = self.top(0);
                    let o = self.operand(to);
                    self.pop();
                    let r = self.reg(self.vs.len());
                    let pc = self.ext(SLICE_GET, r, o, a);
                    self.push_def(pc);
                }
                true
            }
            P::ImportName(n) => {
                let (Some(&Ent::Const(fk)), Some(&Ent::Const(lk))) = (self.vs.last(), self.vs.get(self.vs.len() - 2)) else {
                    return Err("an import with a computed level or from-list".into());
                };
                let Some(Value::Int(level)) = code.consts.get(lk as usize) else {
                    return Err("an import with a computed level".into());
                };
                let level = *level as u8;
                let from = if matches!(code.consts.get(fk as usize), Some(Value::None)) { 0 } else { fk + 1 };
                let k = self.name_const(n);
                self.pop_n(2);
                let r = self.reg(self.vs.len());
                let pc = self.ext(IMPORT_MODULE, r, level, 0);
                self.aux(k);
                self.aux(from);
                self.push_def(pc);
                false
            }
            P::GetAwaitable => {
                self.awaiting = true;
                return Ok(None);
            }
            _ => return Ok(None),
        }))
    }
}

fn core_cmp(op: CmpOp) -> Option<Op> {
    Some(match op {
        CmpOp::Eq => Op::Eq,
        CmpOp::NotEq => Op::Ne,
        CmpOp::Lt => Op::Lt,
        CmpOp::LtE => Op::Le,
        CmpOp::Gt => Op::Gt,
        CmpOp::GtE => Op::Ge,
        _ => return None,
    })
}

pub fn binop_index(op: BinOp) -> u8 {
    match op {
        BinOp::Add => 0,
        BinOp::Sub => 1,
        BinOp::Mult => 2,
        BinOp::MatMult => 3,
        BinOp::Div => 4,
        BinOp::Mod => 5,
        BinOp::Pow => 6,
        BinOp::LShift => 7,
        BinOp::RShift => 8,
        BinOp::BitOr => 9,
        BinOp::BitXor => 10,
        BinOp::BitAnd => 11,
        BinOp::FloorDiv => 12,
    }
}

pub fn binop_of(i: u8) -> BinOp {
    [
        BinOp::Add,
        BinOp::Sub,
        BinOp::Mult,
        BinOp::MatMult,
        BinOp::Div,
        BinOp::Mod,
        BinOp::Pow,
        BinOp::LShift,
        BinOp::RShift,
        BinOp::BitOr,
        BinOp::BitXor,
        BinOp::BitAnd,
        BinOp::FloorDiv,
    ][i as usize]
}
