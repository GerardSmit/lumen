//! Writes a module as bytecode for the interpreter and the JIT.
//!
//! One encoder serves every language. It gives the registers of the IR places in the frame of the
//! bytecode, writes the core instructions, and asks the language ([`Target::operation`]) for the
//! operations that have none. `docs/lumen-ir.md` lists which these are.
mod assign;
mod emit;
mod fold;
mod gather;
mod live;
mod ops;
mod rewrite;
#[cfg(test)]
mod tests;
mod webs;

pub use emit::Out;

use super::infer::{self, Types};
use super::{Compare, Const, FuncId, Function, Intrinsic, Module, Op, Reg};
use crate::bytecode::{self as bc, Lang, Proto};
use assign::{Assignment, Failure, Loc};
use emit::Emit;
use live::Live;
use rewrite::{runs, Work};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// How a language writes what its interpreter needs beyond the shared instructions. This takes none of
/// its values, so that any thread can write a function ([`Drafts`]).
pub trait Writes<L: Lang> {
    /// The integer `n` when `LoadInt` of `n` makes exactly this constant. Other constants are loaded
    /// from the constant pool.
    fn small(&self, value: &Const) -> Option<i16> { let _ = value; None }
    /// Whether a service of the runtime is an ordinary function in the interpreter. [`Values::constant`] gives
    /// it as a value, and using the service becomes a call.
    fn calls(&self, service: Intrinsic) -> bool { let _ = service; false }
    /// Whether the interpreter's own instruction does what a comparison asks. `operation` writes the
    /// others, always as values.
    fn compares(&self, op: Compare) -> bool { let _ = op; true }
    /// Whether the language binds the arguments of every call of `f` itself, also when there are as many
    /// as parameters.
    fn binds(&self, f: &Function) -> bool { let _ = f; false }
    /// Whether `operation` writes `op` of `f` although a shared instruction exists for it.
    fn takes(&self, f: &Function, op: &Op) -> bool { let _ = (f, op); false }
    /// Whether a value goes as soon as nothing holds it, so that what its going runs (a finalizer)
    /// runs then. A copy to a variable that reads a register for the last time then clears it.
    fn releases(&self) -> bool { false }
    /// Whether an iterator takes two registers: a sequence stepped by index and the index of its next
    /// element, or any other iterator and nothing (see [`bc::Op::IterNext`]).
    fn steps(&self) -> bool { false }
    /// Write an operation the shared instructions cannot express. Its registers are the registers of
    /// the bytecode, runs of them are consecutive, and its branch targets are indexes that
    /// [`Out::place`] and [`Out::refer`] understand. `function` is the function of the module it
    /// belongs to. False when the language has no instruction for it either.
    ///
    /// The operation may call guest code only from registers above those it names. Registers an
    /// instruction uses without naming them need [`bc::Builder::reserve`].
    fn operation(&self, function: &Function, op: &Op, out: &mut Out<'_, L>) -> Result<bool, String>;
}

/// The values of a language in the functions of a module.
pub trait Values<L: Lang> {
    fn constant(&self, value: &Const) -> Result<L::Value, String>;
    /// The data of a function whose code is [elsewhere](super::Traits::elsewhere). Its bytecode is a
    /// [shell](Proto::shell).
    fn later(&self, module: &Module, function: FuncId) -> Option<L::ProtoData> { let _ = (module, function); None }
    /// The data of a function that the language keeps with its bytecode, such as the places of its
    /// handlers or of operations with a meaning of their own.
    fn data(&self, module: &Module, function: FuncId, placed: &Placed) -> L::ProtoData;
}

/// A language that writes functions and gives their values on one thread.
pub trait Target<L: Lang>: Writes<L> + Values<L> {}

impl<L: Lang, T: Writes<L> + Values<L>> Target<L> for T {}

/// An error handler as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handled {
    /// The place of the instruction that enters it.
    pub enter: usize,
    /// The place of the handler.
    pub at: usize,
    pub cleanup: bool,
}

/// Where the instructions of a function ended up. Indexed by the instructions of the function in
/// the module.
#[derive(Clone, Debug, Default)]
pub struct Placed {
    /// The first word of every instruction, and one more entry for the end. Instructions that were
    /// dropped have the place of the next one.
    pub start: Vec<usize>,
    /// The word that does what the instruction does, behind moves from and to wide registers.
    pub main: Vec<usize>,
    pub end: usize,
    /// The place and register of the handler of the whole function.
    pub frame_handler: Option<(usize, u8)>,
    pub handlers: Vec<Handled>,
    /// By register of the function: the register of the frame, past 255 for wide ones. None also
    /// for a register whose values are in different places.
    pub registers: Vec<Option<u16>>,
}

/// The bytecode of the functions a function makes closures of, by their number in the module.
pub type Protos<'a, L> = &'a dyn Fn(FuncId) -> Option<Rc<Proto<L>>>;

/// Gives every function the calls it can make and finds the types of its registers.
fn fit(module: &mut Module, calls: &dyn Fn(Intrinsic) -> bool, apart: bool) -> Vec<Types> {
    module.functions.iter_mut().for_each(|f| fold::services(f, calls));
    module.fit();
    if super::logging() { eprintln!("[ir] program\n{module}"); }
    if !apart { return infer::module(module); }
    let types = |(id, f): (FuncId, &Function)| if f.traits.elsewhere { Types::default() } else { infer::function(module, id) };
    module.functions.iter().enumerate().map(types).collect()
}

/// A module whose functions are written one at a time, when they are first needed.
pub struct Prepared {
    pub module: Module,
    types: Vec<Types>,
    /// By function: simplified, fitted and typed.
    ready: Vec<bool>,
}

impl Prepared {
    /// A [prepared](Module::prepare) module, fitted and typed as a whole.
    pub fn new<L: Lang>(mut module: Module, target: &dyn Target<L>) -> Self {
        let types = fit(&mut module, &|id| target.calls(id), false);
        let ready = vec![true; module.functions.len()];
        Self { module, types, ready }
    }

    /// A [checked](Module::check) module. [`Prepared::ready`] simplifies, fits and types each
    /// function on its own, which costs only the functions that are written.
    pub fn lazy(module: Module) -> Self {
        let n = module.functions.len();
        Self { module, types: vec![Types::default(); n], ready: vec![false; n] }
    }

    /// Makes function `id` ready to be written.
    pub fn ready<L: Lang>(&mut self, target: &dyn Target<L>, id: FuncId) -> Result<(), String> {
        let Some(ready) = self.ready.get_mut(id) else { return Err("no such function".into()) };
        if std::mem::replace(ready, true) { return Ok(()); }
        super::opt::function(&mut self.module, id)?;
        let f = &mut self.module.functions[id];
        fold::services(f, &|service| target.calls(service));
        super::fit::function(f);
        self.types[id] = infer::function(&self.module, id);
        Ok(())
    }

    /// Writes function `id`, which is [ready](Prepared::ready). A closure it makes needs only
    /// what `protos` gives for its function, which may be a [`Prepared::shell`].
    pub fn function<L: Lang>(&self, target: &dyn Target<L>, id: FuncId, protos: Protos<'_, L>) -> Result<Proto<L>, String> {
        if self.ready.get(id) != Some(&true) { return Err(format!("function {id} is not ready to be written")); }
        let shaped = shape(&self.module.functions[id], &Needs::of(target))?;
        Draft::new(&self.module, target, &self.types[id], id, shaped)?.finish(&self.module, target, id, protos)
    }

    /// Drops the body of function `id` once it is written.
    pub fn forget(&mut self, id: FuncId) {
        if let Some(f) = self.module.functions.get_mut(id) {
            f.code = Vec::new();
            f.locals = Vec::new();
        }
        if let Some(t) = self.types.get_mut(id) { *t = Types::default(); }
    }

    /// Bytecode with the name, parameters and captures of function `id` that only returns: what
    /// closures refer to when the language finds the code it runs elsewhere.
    pub fn shell<L: Lang>(&self, id: FuncId, data: L::ProtoData) -> Result<Proto<L>, String> {
        shell(self.module.functions.get(id).ok_or("no such function")?, data)
    }
}

fn shell<L: Lang>(f: &Function, data: L::ProtoData) -> Result<Proto<L>, String> {
    let nparams = u8::try_from(f.params).map_err(|_| format!("{} parameters", f.params))?;
    let nupvals = u8::try_from(f.captures).map_err(|_| format!("{} captures", f.captures))?;
    let mut b = bc::Builder::<L>::new(&f.name, nparams, f.traits.variadic);
    b.upvals(nupvals).shell();
    b.abc(bc::Op::Return, 0, 1, 0);
    b.finish(data).map_err(|why| why.to_string())
}

/// The functions of the module, in its order. A closure refers to the bytecode of its function, so
/// functions that create each other cannot be written.
pub fn module<L: Lang>(module: &mut Module, target: &dyn Target<L>) -> Result<Vec<Rc<Proto<L>>>, String> {
    let mut drafts = Drafts::new(std::mem::take(module), target, false);
    let protos = drafts.finish(target);
    *module = drafts.module;
    protos
}

/// A module whose functions are written, but for the values of the language in them.
pub struct Drafts<L: Lang> {
    pub module: Module,
    drafts: Vec<Option<Result<Draft<L>, String>>>,
}

impl<L: Lang> Drafts<L> {
    /// `module` is prepared. What functions tell about each other is not looked for when they are
    /// `apart`.
    pub fn new(mut module: Module, writes: &dyn Writes<L>, apart: bool) -> Self {
        let types = fit(&mut module, &|id| writes.calls(id), apart);
        let needs = Needs::of(writes);
        let shaped = lumen_os::parallel::each(&module.functions, super::MUCH, |f| f.code.len(), |f| (!f.traits.elsewhere).then(|| shape(f, &needs)));
        let none = Types::default();
        let draft = |(id, shaped): (FuncId, Option<Result<Shaped, String>>)| {
            Some(shaped?.and_then(|shaped| Draft::new(&module, writes, types.get(id).unwrap_or(&none), id, shaped)))
        };
        let drafts = shaped.into_iter().enumerate().map(draft).collect();
        Self { module, drafts }
    }

    /// The functions, in the order of the module. A closure refers to the bytecode of its function, so
    /// functions that create each other cannot be finished.
    pub fn finish(&mut self, values: &dyn Values<L>) -> Result<Vec<Rc<Proto<L>>>, String> {
        let Self { module, drafts } = self;
        let mut done: Vec<Option<Rc<Proto<L>>>> = Vec::with_capacity(module.functions.len());
        for (id, f) in module.functions.iter().enumerate() {
            done.push(match f.traits.elsewhere {
                true => Some(Rc::new(shell(f, values.later(module, id).ok_or("a function without its code")?)?)),
                false => None,
            });
        }
        let mut active = vec![];
        for id in 0..module.functions.len() { build(module, values, id, drafts, &mut done, &mut active)?; }
        Ok(done.into_iter().flatten().collect())
    }
}

/// What the registers and the order of the instructions of a function depend on, of the target.
struct Needs {
    /// The comparisons with an instruction of the interpreter.
    compares: Vec<Compare>,
    steps: bool,
}

impl Needs {
    fn of<L: Lang, W: Writes<L> + ?Sized>(writes: &W) -> Self {
        let compares = |&op: &Compare| ops::compare(op).is_some() && writes.compares(op);
        Self { compares: Compare::ALL.into_iter().filter(compares).collect(), steps: writes.steps() }
    }
}

/// A function with its instructions as they will be written, and the places of its registers.
struct Shaped {
    w: Work,
    live: Live,
    assignment: Assignment,
    scratch: usize,
}

fn shape(f: &Function, needs: &Needs) -> Result<Shaped, String> {
    let fail = |why: String| cannot(f, why);
    let mut w = Work::new(f);
    fold::cover(&mut w);
    fold::thread_jumps(&mut w);
    fold::yields(&mut w);
    fold::compare_first(&mut w, &|op| needs.compares.contains(&op));
    fold::open_flows(&mut w).map_err(fail)?;
    fold::cover(&mut w);
    webs::split(&mut w).map_err(fail)?;
    if needs.steps { fold::iterators(&mut w); }
    fold::place_open(&mut w).map_err(fail)?;
    let (live, assignment, scratch) = place(&mut w).map_err(fail)?;
    Ok(Shaped { w, live, assignment, scratch })
}

fn build<L: Lang>(
    m: &Module, values: &dyn Values<L>, id: FuncId, drafts: &mut [Option<Result<Draft<L>, String>>],
    done: &mut Vec<Option<Rc<Proto<L>>>>, active: &mut Vec<FuncId>,
) -> Result<(), String> {
    if done[id].is_some() { return Ok(()); }
    if active.contains(&id) {
        return Err(format!("cannot encode {}: it and a function it creates closures of create each other, which bytecode cannot hold", m.functions[id].name));
    }
    let draft = drafts[id].take().ok_or("a function that is already written")??;
    active.push(id);
    for &function in &draft.children { build(m, values, function, drafts, done, active)?; }
    active.pop();
    let p = draft.finish(m, values, id, &|f| done.get(f).cloned().flatten())?;
    done[id] = Some(Rc::new(p));
    Ok(())
}

/// The bytecode of a function without what takes values of the language: its constants, the functions
/// it makes closures of and its data.
struct Draft<L: Lang> {
    b: bc::Builder<L>,
    /// By their number in the pool, which holds nil values for them.
    constants: Vec<(u32, Const)>,
    /// In the order of [`Proto::protos`].
    children: Vec<FuncId>,
    placed: Placed,
}

impl<L: Lang> Draft<L> {
    fn new(m: &Module, writes: &dyn Writes<L>, types: &Types, id: FuncId, shaped: Shaped) -> Result<Self, String> {
        let f = &m.functions[id];
        let fail = |why: String| cannot(f, why);
        let nparams = u8::try_from(f.params).map_err(|_| fail(format!("{} parameters", f.params)))?;
        let nupvals = u8::try_from(f.captures).map_err(|_| fail(format!("{} captures", f.captures)))?;
        let Shaped { w, live, assignment, scratch } = shaped;
        let targets = jump_targets(&w);
        let n = w.f.code.len();
        let mut far = false;
        let written = loop {
            let mut b = bc::Builder::<L>::new(&f.name, nparams, f.traits.variadic);
            b.upvals(nupvals).bind(writes.binds(f));
            let out = Out {
                b, writes, w: &w, live: &live, assignment: &assignment, loc: &assignment.loc, types, module: m, function: f, places: vec![None; n + 1],
                pending: vec![], rules: m.function_rules(f), far, raise: assignment.raise.then(|| assignment.wide.max(256) as u32), scratch, held: 0, changed: vec![],
                consts: BTreeMap::new(), constants: vec![], children: vec![], open: None,
                open_out: None, at: 0, last_term: false, targets: targets.clone(), handled: vec![], mains: vec![0; n], usual: m.usual,
            };
            match out.run(f.params) {
                Ok(done) => break done,
                Err(Emit::TooFar) if !far => far = true,
                Err(Emit::TooFar) => return Err(fail("a branch is out of range".into())),
                Err(Emit::Error(why)) => return Err(fail(why)),
            }
        };
        let mut b = written.b;
        b.reserve_wide(assignment.wide);
        b.upval_names(f.captured.iter().map(|c| bc::debug::UpvalName { name: Rc::from(&*c.name), cell: c.cell }).collect());
        let cells: BTreeSet<Reg> = w.f.code.iter().filter_map(|i| match i.op {
            Op::NewCell { dst: r, .. } | Op::GetCell { cell: r, .. } | Op::SetCell { cell: r, .. } => Some(r),
            _ => None,
        }).collect();
        for l in &w.f.locals {
            let place = match assignment.loc.get(l.reg) {
                Some(Loc::Reg(c)) => u16::from(*c),
                Some(Loc::Wide(wide)) => *wide,
                _ => continue,
            };
            b.local_wide(&l.name, place, written.places[l.from], written.places[l.to], cells.contains(&l.reg));
        }
        Ok(Self { b, constants: written.constants, children: written.children, placed: written.placed })
    }

    fn finish(self, m: &Module, values: &dyn Values<L>, id: FuncId, protos: Protos<'_, L>) -> Result<Proto<L>, String> {
        let f = &m.functions[id];
        let fail = |why: String| cannot(f, why);
        let Self { mut b, constants, children, placed } = self;
        for (k, c) in &constants { b.set_konst(*k, values.constant(c).map_err(fail)?); }
        for child in children { b.child(protos(child).ok_or("a closure of a function that has no bytecode")?); }
        let data = values.data(m, id, &placed);
        let proto = b.finish(data).map_err(|why| fail(why.to_string()))?;
        if super::logging() { eprintln!("[ir] bytecode of {}\n{}", f.name, proto.disassemble()); }
        #[cfg(feature = "jit")]
        {
            let masks = guards::<L>(f);
            if masks.iter().any(|&mask| mask != 0) { proto.set_param_guards(masks); }
        }
        Ok(proto)
    }
}

fn cannot(f: &Function, why: String) -> String { format!("cannot encode {}: {why}", f.name) }

/// The tags that the types of the parameters promise.
#[cfg(feature = "jit")]
fn guards<L: Lang>(f: &Function) -> Vec<u64> {
    use super::Type;
    let Some(spec) = L::JIT else { return vec![] };
    f.param_types.iter().take(f.params).map(|t| match t {
        Type::Num => 1u64 << spec.num_tag,
        Type::Int => spec.int_tag.map_or(0, |tag| 1u64 << tag),
        Type::Bool => 1u64 << <L::Value as crate::value::VmValue>::BOOL_TAG,
        _ => 0,
    }).collect()
}

/// How many temporary registers there are for every instruction.
const TEMPS: usize = 4;

/// Registers for the function, calls given windows where they must be, and wide registers for what
/// does not fit. The registers from the last number on are for moves in and out of wide ones and for
/// temporary values.
fn place(w: &mut Work) -> Result<(Live, Assignment, usize), String> {
    let (mut spill, mut raise, mut limit, mut rebuilt) = (false, false, 256 - TEMPS, 0);
    // Only rebuilt calls change the code; the other retries keep what is known of its registers.
    let mut known: Option<(Live, assign::Conflicts)> = None;
    fold::cover(w);
    let live = live::analyze(w, true)?;
    if !gather::gather(w, &live) {
        let conflicts = assign::conflicts(w, &live);
        known = Some((live, conflicts));
    }
    loop {
        fold::cover(w);
        let (live, conflicts) = match &known {
            Some((live, conflicts)) => (live, conflicts),
            None => {
                let live = live::analyze(w, true)?;
                let conflicts = assign::conflicts(w, &live);
                let (live, conflicts) = known.insert((live, conflicts));
                (&*live, &*conflicts)
            }
        };
        match assign::allocate(w, live, conflicts, limit, spill, raise) {
            Ok(assignment) => {
                let free = if spill { limit } else { assignment.used };
                return Ok((known.unwrap().0, assignment, free));
            }
            Err(Failure::Windows(bad)) => {
                rebuilt += 1;
                if rebuilt > w.f.code.len() + 8 { return Err("calls cannot be given windows".into()); }
                fold::rebuild_calls(w, &bad)?;
                known = None;
            }
            Err(Failure::Exhausted(why)) => {
                if !spill {
                    spill = true;
                    limit = 256 - scratch_need(w, live);
                } else if !raise && raisable(w) {
                    raise = true;
                } else {
                    return Err(why);
                }
            }
        }
    }
}

/// Whether every operation that runs a frame above its registers can run raised: calls and
/// constructions without open values, in a function that neither suspends nor catches for its
/// whole frame.
fn raisable(w: &Work) -> bool {
    let f = &w.f;
    f.frame_handler.is_none() && !f.traits.generator && !f.traits.asynchronous && w.anchors.is_empty() && w.outs.is_empty()
        && f.code.iter().all(|i| match &i.op {
            Op::TailCall { .. } | Op::ForInNext { .. } | Op::Yield { .. } => false,
            op => op.open() == (false, false),
        })
}

/// How many registers the widest instruction needs for the wide registers it uses.
fn scratch_need(w: &Work, live: &Live) -> usize {
    let need = w.f.code.iter().enumerate().map(|(at, inst)| {
        let kept: BTreeSet<Reg> = runs(&inst.op).iter().flat_map(|&(first, len)| first..first + len).collect();
        let loose: BTreeSet<Reg> = live.uses[at].iter().chain(&live.defs[at]).copied().filter(|r| !kept.contains(r)).collect();
        loose.len() + TEMPS
    });
    need.max().unwrap_or(0).clamp(TEMPS, 64)
}

/// Whether anything branches to the instruction.
fn jump_targets(w: &Work) -> Vec<bool> {
    let mut targets = vec![false; w.f.code.len() + 1];
    for inst in &w.f.code {
        match inst.op {
            Op::Enter { handler, .. } => targets[handler] = true,
            _ => if let Some(to) = inst.op.target() { targets[to] = true; },
        }
    }
    if let Some(h) = w.f.frame_handler { targets[h.at] = true; }
    targets
}
