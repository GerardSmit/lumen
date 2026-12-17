//! Builds a module from compiled bytecode.
//!
//! The core instructions of the bytecode mean the same in every language, so their translation is
//! here. A frontend writes the operations of its own instructions through [`Source`].
use super::{Args, Arith, Builder, Capture, Compare, Const, FuncId, Function, Handler, Library, Local, Module, Number, Op, Operand, Results, Rules, Traits};
use crate::bytecode::{self as bc, ArithOp, CmpOp, Insn, Lang, Proto, CAPTURE_REG, CMP_NEGATE};
use std::collections::BTreeMap;
use std::rc::Rc;

/// What a frontend knows about its functions beyond the bytecode.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub traits: Traits,
    /// Declared parameters when they differ from the prototype's.
    pub params: Option<usize>,
    pub required: usize,
    pub names: Vec<String>,
    /// Registers after the prototype's own that keep their value between instructions.
    pub kept: usize,
}

/// The parts of a language the bytecode does not describe.
pub trait Source<L: Lang> {
    fn rules(&self) -> Rules;
    /// None rejects the constant with its place.
    fn constant(&self, value: &L::Value) -> Option<Const>;
    fn facts(&self, p: &Proto<L>) -> Facts { Facts { required: usize::from(p.nparams), ..Facts::default() } }
    /// Write the operations of an instruction that is not a core one, or of a core one whose meaning
    /// differs. False leaves a core instruction to the shared translation.
    ///
    /// Every place in `p` is a label. New labels and registers come from `out`; the registers are
    /// free again after the instruction.
    fn instruction(&self, p: &Proto<L>, pc: usize, i: &Insn, out: &mut Unit<'_, L>) -> Result<bool, String>;
    /// A function that [`Unit::keyed`] names.
    fn function(&self, key: u64) -> Result<Rc<Proto<L>>, String> { Err(format!("unresolved function {key:#x}")) }
    /// Whether the arithmetic instruction at `pc` may change its left operand.
    fn in_place(&self, _: &Proto<L>, _: usize) -> bool { false }
    /// Whether the handler at `pc` also runs when a suspended function is closed.
    fn cleanup(&self, _: &Proto<L>, _: usize) -> bool { true }
    /// The program can be suspended inside an ordinary call.
    fn suspends(&self) -> bool { false }
    fn library(&self) -> Library;
}

/// The functions found so far.
struct Found<L: Lang> {
    protos: Vec<Rc<Proto<L>>>,
    ids: BTreeMap<*const Proto<L>, FuncId>,
    keys: BTreeMap<u64, FuncId>,
}

impl<L: Lang> Found<L> {
    fn id(&mut self, p: &Rc<Proto<L>>) -> FuncId {
        *self.ids.entry(Rc::as_ptr(p)).or_insert_with(|| {
            self.protos.push(p.clone());
            self.protos.len() - 1
        })
    }
    fn keyed(&mut self, source: &dyn Source<L>, key: u64) -> Result<FuncId, String> {
        if let Some(&id) = self.keys.get(&key) { return Ok(id); }
        let id = self.id(&source.function(key)?);
        self.keys.insert(key, id);
        Ok(id)
    }
}

/// The function being written, with everything a [`Builder`] offers.
pub struct Unit<'a, L: Lang> {
    b: Builder,
    source: &'a dyn Source<L>,
    found: &'a mut Found<L>,
    p: &'a Proto<L>,
    /// The register before which the fixed values of the open run end.
    open: Option<usize>,
}

impl<L: Lang> std::ops::Deref for Unit<'_, L> {
    type Target = Builder;
    fn deref(&self) -> &Builder { &self.b }
}
impl<L: Lang> std::ops::DerefMut for Unit<'_, L> {
    fn deref_mut(&mut self) -> &mut Builder { &mut self.b }
}

impl<L: Lang> Unit<'_, L> {
    /// The child function with this index.
    pub fn child(&mut self, index: usize) -> Result<FuncId, String> {
        Ok(self.found.id(self.p.protos.get(index).ok_or("missing child function")?))
    }
    /// A function that [`Source::function`] resolves.
    pub fn keyed(&mut self, key: u64) -> Result<FuncId, String> { self.found.keyed(self.source, key) }
    /// The constant with this index.
    pub fn literal(&self, k: usize) -> Result<Const, String> {
        let value = self.p.consts.get(k).ok_or("constant out of range")?;
        self.source.constant(value).ok_or_else(|| format!("constant {k} has no standalone representation"))
    }
    /// The open values start at this register.
    pub fn set_open(&mut self, at: usize) { self.open = Some(at); }
    /// `count - 1` registers from `first`. Zero means all up to the open values, and those.
    pub fn args(&self, first: usize, count: usize) -> Result<Args, String> {
        if count != 0 { return Ok(Args::run(first, count - 1)); }
        let open = self.open.ok_or("an open run without open values")?;
        Ok(Args::open(first, open.checked_sub(first).ok_or("a malformed open run")?))
    }
    /// `count - 1` registers from `first`, or all results for zero.
    pub fn results(&mut self, first: usize, count: usize) -> Results {
        self.open = (count == 0).then_some(first);
        if count == 0 { Results::Open } else { Results::To { first, count: count - 1 } }
    }

    /// Write the operations of a core instruction.
    pub fn core(&mut self, pc: usize, i: &Insn) -> Result<(), String> {
        use bc::Op as B;
        let (a, b, c) = (i.a(), i.b(), i.c());
        let op = i.op().ok_or("an instruction without a translation")?;
        let target = || i.target(pc).ok_or("invalid branch");
        if let Some(arith) = ArithOp::of(op) {
            let rhs = if op.arithmetic_constant() { Operand::Const(self.literal(c)?) } else { Operand::Reg(c) };
            self.b.emit(Op::Binary { dst: a, op: Arith::from(arith), lhs: b, rhs, in_place: self.source.in_place(self.p, pc) });
            return Ok(());
        }
        let op = match op {
            B::Nop | B::Capture => return Ok(()),
            B::PushHandler => {
                let handler = target()?;
                Op::Enter { handler, value: a, cleanup: self.source.cleanup(self.p, handler) }
            }
            B::PopHandler => Op::Leave,
            B::Move => Op::Copy { dst: a, src: b },
            B::MoveFrom => Op::Copy { dst: a, src: i.aux as usize },
            B::MoveTo => Op::Copy { dst: i.aux as usize, src: a },
            B::LoadNil => Op::Clear { first: a, count: b + 1 },
            B::LoadBool => {
                self.b.emit(Op::Const { dst: a, value: Const::Bool(b != 0) });
                Op::Jump { to: target()? }
            }
            B::LoadInt => Op::Const { dst: a, value: self.source.constant(&L::from_int(i.d() as i64)).ok_or("integer constant")? },
            B::LoadK => Op::Const { dst: a, value: self.literal(i.du())? },
            B::LoadKX => Op::Const { dst: a, value: self.literal(i.aux as usize)? },
            B::GetUpval => Op::GetCapture { dst: a, index: b },
            B::GetUpvalCell => Op::GetCapturedCell { dst: a, index: b },
            B::SetUpvalCell => Op::SetCapturedCell { index: b, src: a },
            B::NewCell => Op::NewCell { dst: a, src: b },
            B::GetCell => Op::GetCell { dst: a, cell: b, unset: false },
            B::SetCell => Op::SetCell { cell: a, src: b },
            B::NewClosure => {
                let function = self.child(i.du())?;
                let captures = (0..usize::from(self.p.protos[i.du()].nupvals)).map(|n| {
                    let w = self.p.insn(pc + i.len as usize + n).ok_or("missing capture")?;
                    Ok(if w.a() == CAPTURE_REG as usize { Capture::Reg(w.b()) } else { Capture::Outer(w.b()) })
                }).collect::<Result<_, String>>()?;
                Op::Closure { dst: a, function, captures }
            }
            B::GetGlobal => Op::GetGlobal { dst: a, name: self.literal(i.k())?, optional: false },
            B::SetGlobal => Op::SetGlobal { name: self.literal(i.k())?, src: a },
            B::GetField => Op::GetField { dst: a, on: b, name: self.literal(i.k())?, called: false },
            B::SetField => Op::SetField { on: b, name: self.literal(i.k())?, src: a },
            B::Method => Op::Method { dst: a, on: b, name: self.literal(i.k())? },
            B::GetIndex => Op::GetIndex { dst: a, on: b, key: c },
            B::SetIndex => Op::SetIndex { on: b, key: c, src: a },
            B::Neg => Op::Negate { dst: a, src: b },
            B::Not => Op::Truth { dst: a, src: b, negate: true },
            B::Len => Op::Length { dst: a, src: b },
            B::Concat => Op::Concat { dst: a, parts: (b..=c).collect() },
            B::Eq | B::Ne | B::Lt | B::Le | B::Gt | B::Ge => Op::Compare { dst: a, op: CmpOp::of(op).unwrap().into(), lhs: b, rhs: c },
            B::Jump | B::JumpBack | B::JumpX => Op::Jump { to: target()? },
            B::JumpIf | B::JumpIfNot => Op::Branch { test: a, when: op == B::JumpIf, to: target()? },
            B::JumpIfEq | B::JumpIfNe | B::JumpIfLt | B::JumpIfLe | B::JumpIfGt | B::JumpIfGe => Op::BranchCompare {
                op: CmpOp::of(op).map(Compare::from).unwrap(), lhs: a, rhs: (i.aux & 0xff) as usize, when: i.aux & CMP_NEGATE == 0, to: target()?,
            },
            B::Call | B::CallWide => {
                let args = self.args(a + 1, if op == B::CallWide { i.aux as usize + 1 } else { b })?;
                Op::Call { callee: a, receiver: None, args, results: self.results(a, c) }
            }
            B::TailCall => Op::TailCall { callee: a, args: self.args(a + 1, b)? },
            B::Return => Op::Return { values: self.args(a, b)? },
            B::Varargs => Op::Varargs { results: self.results(a, b) },
            B::ForNPrep => Op::ForPrep { at: a, exit: target()? },
            B::ForNLoop => Op::ForLoop { at: a, body: target()? },
            B::ForGenPrep => Op::ForInPrep { at: a, to: target()? },
            B::ForGenCall => Op::ForInNext { at: a, count: c.max(1) },
            B::ForGenLoop => Op::ForInLoop { at: a, body: target()? },
            B::Yield => {
                let values = self.args(a, b)?;
                Op::Yield { values, results: self.results(a, c) }
            }
            other => return Err(format!("no translation for {other:?}")),
        };
        self.b.emit(op);
        Ok(())
    }
}

/// Translate one function. What cannot be translated is an error only when it can run.
fn function<L: Lang>(source: &dyn Source<L>, found: &mut Found<L>, p: &Proto<L>) -> Result<Function, String> {
    let facts = source.facts(p);
    let params = facts.params.unwrap_or(usize::from(p.nparams));
    let mut b = Builder::new(&*p.name, params);
    b.regs(usize::from(p.max_stack).saturating_sub(params) + facts.kept);
    b.labels(p.code.len() + 1);
    let mark = b.mark();
    let f = b.function();
    f.traits = facts.traits;
    f.traits.variadic |= p.vararg;
    (f.required, f.names, f.captures) = (facts.required, facts.names, usize::from(p.nupvals));
    f.frame_handler = L::frame_catch(p).map(|(at, value)| Handler { at, value: usize::from(value), cleanup: source.cleanup(p, at) });
    f.locals = p.debug.locals.iter().map(|l| Local {
        name: l.name.clone(), reg: usize::from(l.reg), from: (l.start as usize).min(p.code.len()), to: (l.end as usize).min(p.code.len()),
    }).collect();

    let mut unit = Unit { b, source, found, p, open: None };
    let mut errors = BTreeMap::new();
    let mut bound = 0;
    for (pc, i) in p.insns() {
        (bound..=pc).for_each(|at| unit.b.bind(at));
        bound = pc + 1;
        unit.b.at(p.line_at(pc), 0);
        unit.b.release(mark);
        let done = source.instruction(p, pc, &i, &mut unit).and_then(|own| if own { Ok(()) } else { unit.core(pc, &i) });
        if let Err(why) = done {
            errors.insert(unit.b.function().code.len(), format!("line {}, pc {pc}: {why}", p.line_at(pc)));
            unit.emit(Op::Fail { code: 0 });
        }
    }
    (bound..=p.code.len()).for_each(|at| unit.b.bind(at));
    let mut f = unit.b.finish()?;
    let reached = super::prune::reachable(&f)?;
    if let Some((_, why)) = errors.iter().find(|(at, _)| reached[**at]) { return Err(why.clone()); }
    super::prune::function(&mut f, &reached);
    Ok(f)
}

/// Translate a program: `roots` run in order, then the entries without a name. Entries with one are
/// published as globals.
pub fn module<L: Lang>(source: &dyn Source<L>, roots: &[Rc<Proto<L>>], entries: &[(String, u64)]) -> Result<Module, String> {
    let mut found = Found { protos: vec![], ids: BTreeMap::new(), keys: BTreeMap::new() };
    let usual = match source.constant(&L::from_int(1)) {
        Some(Const::Num(_)) => Number::Double,
        Some(Const::Int(_)) => Number::Int,
        _ => Number::Int32,
    };
    let mut m = Module { rules: source.rules(), usual, suspends: source.suspends(), library: source.library(), ..Module::default() };
    m.init = roots.iter().map(|p| found.id(p)).collect();
    for (name, key) in entries {
        let id = found.keyed(source, *key)?;
        if name.is_empty() { m.init.push(id); } else { m.exports.push((name.clone(), id)); }
    }
    let mut work: Vec<FuncId> = m.init.iter().copied().chain(m.exports.iter().map(|e| e.1)).collect();
    let mut functions: BTreeMap<FuncId, Function> = BTreeMap::new();
    while let Some(id) = work.pop() {
        if functions.contains_key(&id) { continue; }
        let p = found.protos[id].clone();
        let f = function(source, &mut found, &p).map_err(|why| format!("cannot compile {}: {why}", p.name))?;
        work.extend(f.code.iter().filter_map(|i| match i.op { Op::Closure { function, .. } => Some(function), _ => None }));
        functions.insert(id, f);
    }
    m.functions = (0..found.protos.len()).map(|id| functions.remove(&id).unwrap_or_default()).collect();
    super::prune::module(&mut m);
    Ok(m)
}
