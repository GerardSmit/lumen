//! Writes a module as bytecode for the interpreter and the JIT.
//!
//! One encoder serves every language. It gives the registers of the IR places in the frame of the
//! bytecode, writes the core instructions, and asks the language ([`Target::operation`]) for the
//! operations that have none. `docs/lumen-ir.md` lists which these are.
mod assign;
mod emit;
mod fold;
mod live;
mod ops;
mod rewrite;
#[cfg(test)]
mod tests;
mod webs;

pub use emit::Out;

use super::infer::{self, Types};
use super::{Compare, Const, FuncId, Function, Intrinsic, Kinds, Module, Op, Reg};
use crate::bytecode::{self as bc, Lang, Proto};
use assign::{Assignment, Failure, Loc};
use emit::Emit;
use live::Live;
use rewrite::{runs, Work};
pub(in crate::ir) use rewrite::regs_mut;

/// Give values that only share one of the registers `of` registers of their own.
pub(in crate::ir) fn separate(f: &mut Function, of: &BTreeSet<Reg>) -> Result<(), String> {
    let mut w = Work::new(f);
    fold::cover(&mut w);
    webs::split(&mut w, Some(of))?;
    *f = w.f;
    Ok(())
}
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// The most pairs of registers that a graph has numbers for.
const PAIRS: usize = u32::MAX as usize / 2;

/// What a language's interpreter needs beyond the shared instructions.
pub trait Target<L: Lang> {
    /// The value of a constant.
    fn constant(&self, value: &Const) -> Result<L::Value, String>;
    /// The integer `n` when `LoadInt` of `n` makes exactly this constant. Other constants are loaded
    /// from the constant pool.
    fn small(&self, value: &Const) -> Option<i16> { let _ = value; None }
    /// Whether a service of the runtime is an ordinary function in the interpreter. `constant` gives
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
    /// Whether every number is of the same kind to the language, so that no instruction depends on which one an
    /// operand is.
    fn one_number(&self) -> bool { false }
    /// The most pairs of registers that may be alive at the same time in one function, each of which takes 16 bytes
    /// while its registers are found. More is an error, so runtimes that run the source of others need less.
    fn pairs(&self) -> usize { PAIRS }
    /// How a loop asks an iterator for its values, when one takes two registers: a sequence stepped by
    /// index and the index of its next element, or any other iterator and what tells how to go on (see
    /// [`bc::Op::IterNext`]).
    fn steps(&self) -> Option<Asks> { None }
    /// The data of a function whose code is [elsewhere](super::Traits::elsewhere). Its bytecode is a
    /// [shell](Proto::shell).
    fn later(&self, module: &Module, function: FuncId) -> Option<L::ProtoData> { let _ = (module, function); None }
    /// The data of a function that the language keeps with its bytecode, such as the places of its
    /// handlers or of operations with a meaning of their own.
    fn data(&self, module: &Module, function: FuncId, placed: &Placed) -> L::ProtoData;
    /// Write an operation the shared instructions cannot express. Its registers are the registers of
    /// the bytecode, runs of them are consecutive, and its branch targets are indexes that
    /// [`Out::place`] and [`Out::refer`] understand. `function` is the function of the module it
    /// belongs to. False when the language has no instruction for it either.
    ///
    /// The operation may call guest code only from registers above those it names. Registers an
    /// instruction uses without naming them need [`bc::Builder::reserve`].
    fn operation(&self, function: &Function, op: &Op, out: &mut Out<'_, L>) -> Result<bool, String>;
}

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

/// Gives every function the calls it can make and finds the types of its registers, when they matter.
fn fit(module: &mut Module, calls: &dyn Fn(Intrinsic) -> bool, needs: &Needs, apart: bool) -> Vec<Types> {
    module.functions.iter_mut().filter(|f| !f.traits.elsewhere).for_each(|f| fold::services(f, calls, needs.receives));
    module.fit();
    if super::logging() { eprintln!("[ir] program\n{module}"); }
    if !needs.types { return vec![]; }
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
        let mut types = fit(&mut module, &|id| target.calls(id), &Needs::of(target), false);
        types.resize(module.functions.len(), Types::default());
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
        super::opt::function(&mut self.module, id, true)?;
        let f = &mut self.module.functions[id];
        fold::services(f, &|service| target.calls(service), L::CALL_RECEIVER);
        super::fit::function(f, false);
        self.types[id] = infer::function(&self.module, id);
        Ok(())
    }

    /// Writes function `id`, which is [ready](Prepared::ready). A closure it makes needs only
    /// what `protos` gives for its function, which may be a [`Prepared::shell`].
    pub fn function<L: Lang>(&self, target: &dyn Target<L>, id: FuncId, protos: Protos<'_, L>) -> Result<Proto<L>, String> {
        if self.ready.get(id) != Some(&true) { return Err(format!("function {id} is not ready to be written")); }
        let ready = shape(&self.module.functions[id], &Needs::of(target))?;
        function(&self.module, target, &self.types[id], id, ready, protos)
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

/// Why there can be no registers for `f`, as far as a look at single instructions tells. Work on a function
/// takes the square of the most registers alive at once, so this comes before it.
fn too_wide(f: &Function) -> Option<String> {
    let widest = f.code.iter().map(|i| runs(&i.op).iter().map(|&(_, len)| len).max().unwrap_or(0).max(row(&i.op))).max()?;
    (widest > 256).then(|| format!("cannot encode {}: an operation needs {widest} registers in a row", f.name))
}

/// How many registers a call or a concatenation has its operands in, one after the other.
fn row(op: &Op) -> usize {
    match op {
        Op::Call { args, receiver, .. } | Op::TailCall { args, receiver, .. } => 1 + usize::from(receiver.is_some()) + args.regs.len(),
        Op::Construct { args, .. } => 1 + args.len(),
        Op::Concat { parts, .. } => parts.len(),
        _ => 0,
    }
}

/// The numbers of parameters and captures of `f`.
fn counts(f: &Function) -> Result<(u8, u8), String> {
    let count = |n: usize, what: &str| u8::try_from(n).map_err(|_| format!("cannot encode {}: {n} {what}", f.name));
    Ok((count(f.params, "parameters")?, count(f.captures, "captures")?))
}

fn shell<L: Lang>(f: &Function, data: L::ProtoData) -> Result<Proto<L>, String> {
    let (nparams, nupvals) = counts(f)?;
    let mut b = bc::Builder::<L>::new(&f.name, nparams, f.traits.variadic);
    b.upvals(nupvals).shell();
    b.abc(bc::Op::Return, 0, 1, 0);
    b.finish(data).map_err(|why| why.to_string())
}

/// The functions of the module, in its order. A closure refers to the bytecode of its function, so
/// functions that create each other cannot be written.
pub fn module<L: Lang>(module: &mut Module, target: &dyn Target<L>) -> Result<Vec<Rc<Proto<L>>>, String> {
    let mut ready = Ready::new(std::mem::take(module), &|id| target.calls(id), &Needs::of(target), false);
    let protos = ready.write(target);
    *module = ready.module;
    protos
}

/// A module with everything done to write it that takes no values of the language, so that any thread
/// can make it ready.
pub struct Ready {
    pub module: Module,
    types: Vec<Types>,
    shaped: Vec<Option<Result<Shaped, String>>>,
}

impl Ready {
    /// `module` is prepared, and `calls` is [`Target::calls`]. What functions tell about each other is
    /// not looked for when they are `apart`.
    pub fn new(mut module: Module, calls: &dyn Fn(Intrinsic) -> bool, needs: &Needs, apart: bool) -> Self {
        // Shapes of large functions are much work, and one function that does not fit spoils all.
        if let Some(why) = module.functions.iter().find_map(|f| counts(f).err().or_else(|| too_wide(f))) {
            let shaped = module.functions.iter().map(|_| Some(Err(why.clone()))).collect();
            return Self { module, types: vec![], shaped };
        }
        let types = fit(&mut module, calls, needs, apart);
        // Deferred functions have no body. A single large body with a few small helpers
        // leaves too little work to share, even when it makes hundreds of closures.
        let (ops, largest) = module.functions.iter().filter(|f| !f.traits.elsewhere)
            .map(|f| f.code.len()).fold((0, 0), |(sum, max), n| (sum + n, max.max(n)));
        let prepare = |f: &Function| (!f.traits.elsewhere).then(|| shape(f, needs));
        let shaped = if ops < super::MUCH || ops - largest < super::MUCH / lumen_os::parallel::threads() {
            module.functions.iter().map(prepare).collect()
        } else {
            super::each(module.functions.iter(), prepare)
        };
        Self { module, types, shaped }
    }

    /// The functions, in the order of the module. A closure refers to the bytecode of its function, so
    /// functions that create each other cannot be written.
    pub fn write<L: Lang>(&mut self, target: &dyn Target<L>) -> Result<Vec<Rc<Proto<L>>>, String> {
        let Self { module, types, shaped } = self;
        let mut done: Vec<Option<Rc<Proto<L>>>> = Vec::with_capacity(module.functions.len());
        for (id, f) in module.functions.iter().enumerate() {
            done.push(match f.traits.elsewhere {
                true => Some(Rc::new(shell(f, target.later(module, id).ok_or("a function without its code")?)?)),
                false => None,
            });
        }
        let mut active = vec![];
        for id in 0..module.functions.len() { build(module, target, types, id, shaped, &mut done, &mut active)?; }
        Ok(done.into_iter().flatten().collect())
    }
}

/// What the registers and the order of the instructions of a function depend on, of the target.
pub struct Needs {
    /// The comparisons with an instruction of the interpreter.
    compares: Vec<Compare>,
    steps: Option<Asks>,
    receives: bool,
    /// Whether the instructions depend on the types of registers.
    types: bool,
    releases: bool,
    pairs: usize,
}

/// The code for a loop over an iterator that the language does not step itself: the loop calls the
/// functions of the iterator.
pub struct Asks {
    /// The field of what is looped over with the function that makes an iterator.
    pub iterator: Const,
    /// The field of an iterator with the function that gives its next result.
    pub next: Const,
    /// The fields of a result: whether there is no value, and the value.
    pub done: Const,
    pub value: Const,
    pub functions: Kinds,
    pub objects: Kinds,
    /// The failures of something without a function for an iterator, of an iterator that is no object
    /// and of a result that is none.
    pub fails: [u32; 3],
}

impl Needs {
    /// From [`Target::compares`], [`Target::steps`], [`Lang::CALL_RECEIVER`] and [`Target::one_number`].
    pub fn new(compares: impl Fn(Compare) -> bool, steps: Option<Asks>, receives: bool, one_number: bool) -> Self {
        let compares = Compare::ALL.into_iter().filter(|&op| ops::compare(op).is_some() && compares(op)).collect();
        Self { compares, steps, receives, types: !one_number, releases: false, pairs: PAIRS }
    }

    fn of<L: Lang>(target: &dyn Target<L>) -> Self {
        let new = Self::new(|op| target.compares(op), target.steps(), L::CALL_RECEIVER, target.one_number());
        let releases = target.releases();
        Self { pairs: target.pairs(), types: new.types || L::TYPED_ARITH || releases, releases, ..new }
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
    // Computing values in the windows of calls ties more registers together, which can be too much.
    shape_with(f, needs, true).or_else(|_| shape_with(f, needs, false))
}

fn shape_with(f: &Function, needs: &Needs, in_place: bool) -> Result<Shaped, String> {
    let fail = |why: String| format!("cannot encode {}: {why}", f.name);
    let mut w = Work::new(f);
    w.in_place = in_place;
    fold::cover(&mut w);
    fold::thread_jumps(&mut w);
    fold::yields(&mut w);
    fold::compare_first(&mut w, &|op| needs.compares.contains(&op));
    fold::open_flows(&mut w).map_err(fail)?;
    fold::cover(&mut w);
    webs::split(&mut w, None).map_err(fail)?;
    if let Some(asks) = &needs.steps { fold::iterators(&mut w, asks); }
    fold::in_place(&mut w, 0);
    fold::place_open(&mut w).map_err(fail)?;
    let (live, assignment, scratch) = place(&mut w, needs).map_err(fail)?;
    Ok(Shaped { w, live, assignment, scratch })
}

fn build<L: Lang>(
    m: &Module, target: &dyn Target<L>, types: &[Types], id: FuncId, shaped: &mut [Option<Result<Shaped, String>>],
    done: &mut Vec<Option<Rc<Proto<L>>>>, active: &mut Vec<FuncId>,
) -> Result<(), String> {
    if done[id].is_some() { return Ok(()); }
    if active.contains(&id) {
        return Err(format!("cannot encode {}: it and a function it creates closures of create each other, which bytecode cannot hold", m.functions[id].name));
    }
    active.push(id);
    for inst in &m.functions[id].code {
        if let Op::Closure { function, .. } = inst.op { build(m, target, types, function, shaped, done, active)?; }
    }
    active.pop();
    let none = Types::default();
    let ready = shaped[id].take().ok_or("a function that is already written")??;
    let p = function(m, target, types.get(id).unwrap_or(&none), id, ready, &|f| done.get(f).cloned().flatten())?;
    done[id] = Some(Rc::new(p));
    Ok(())
}

fn function<L: Lang>(
    m: &Module, target: &dyn Target<L>, types: &Types, id: FuncId, ready: Shaped, protos: Protos<'_, L>,
) -> Result<Proto<L>, String> {
    let f = &m.functions[id];
    let fail = |why: String| format!("cannot encode {}: {why}", f.name);
    let (nparams, nupvals) = counts(f)?;
    let Shaped { w, live, assignment, scratch } = ready;
    let targets = jump_targets(&w);
    let released: BTreeSet<_> = w.f.code.iter().filter_map(|i| match i.op { Op::Release { src } => Some(src), _ => None }).collect();
    let n = w.f.code.len();
    let mut far = false;
    let written = loop {
        let mut b = bc::Builder::<L>::new(&f.name, nparams, f.traits.variadic);
        b.upvals(nupvals).bind(target.binds(f));
        let out = Out {
            b, target, w: &w, live: &live, loc: &assignment.loc, types, protos, function: f, places: vec![None; n + 1],
            pending: vec![], rules: m.function_rules(f), far, raise: assignment.raise.then(|| assignment.wide.max(256) as u32), scratch, held: 0, changed: vec![], consts: BTreeMap::new(), children: BTreeMap::new(), open: None,
            open_out: None, at: 0, last_term: false, targets: targets.clone(), released: released.clone(), handled: vec![], mains: vec![0; n], usual: m.usual,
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
    let data = target.data(m, id, &written.placed);
    let proto = b.finish(data).map_err(|why| fail(why.to_string()))?;
    if super::logging() { eprintln!("[ir] bytecode of {}\n{}", f.name, proto.disassemble()); }
    #[cfg(feature = "jit")]
    {
        let masks = guards::<L>(f);
        if masks.iter().any(|&mask| mask != 0) { proto.set_param_guards(masks); }
    }
    Ok(proto)
}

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

/// How often only the calls that are found in trouble move, before all do. What is found grows slowly, and each
/// time costs work on the whole function.
const ROUNDS: usize = 8;

/// How many temporary registers there are for every instruction.
const TEMPS: usize = 4;

/// Cap how much of the frame is set aside for an instruction's wide operands and temporaries.
const MAX_SCRATCH: usize = 64;

/// Registers for the function, calls given windows where they must be, and wide registers for what
/// does not fit. The registers from the last number on are for moves in and out of wide ones and for
/// temporary values.
fn place(w: &mut Work, needs: &Needs) -> Result<(Live, Assignment, usize), String> {
    let (mut spill, mut raise, mut limit) = (false, false, 256 - TEMPS);
    // Only rebuilt calls change the code; the other retries keep its liveness and graph.
    let mut known: Option<(Live, assign::Graph)> = None;
    let mut rounds = 0;
    loop {
        let (live, graph) = match &known {
            Some((live, graph)) => (live, graph),
            None => {
                fold::cover(w);
                let live = live::analyze(w, &w.f.locals)?;
                // Under pressure, try intervals before building a large interference graph.
                // Deterministic finalization still needs the graph's exact copy lifetimes.
                let pressure = live.pressure();
                if !needs.releases && pressure > 256 - MAX_SCRATCH {
                    let scratch = scratch_need(w, &live);
                    if scratch < MAX_SCRATCH && pressure > 256 - scratch {
                        if let Some(assignment) = assign::intervals(w, &live, 256 - scratch) {
                            return Ok((live, assignment, 256 - scratch));
                        }
                    }
                }
                let graph = assign::graph(w, &live, needs.pairs)?;
                let (live, graph) = known.insert((live, graph));
                (&*live, &*graph)
            }
        };
        match assign::allocate(w, live, graph, limit, spill, raise) {
            Ok(assignment) => {
                let free = if spill { limit } else { assignment.used };
                return Ok((known.unwrap().0, assignment, free));
            }
            Err(Failure::Windows(mut bad)) => {
                rounds += 1;
                if rounds > ROUNDS { bad.extend(assign::windows(w).iter().map(|win| win.at)); }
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
    // Runs are already narrow. Count each remaining register once, even when both read and written.
    let mut seen = vec![usize::MAX; w.f.regs];
    let mut need = TEMPS;
    for (at, inst) in w.f.code.iter().enumerate() {
        for (first, len) in runs(&inst.op) { seen[first..first + len].fill(at); }
        let mut count = TEMPS;
        for &r in live.uses[at].iter().chain(&live.defs[at]) {
            if seen[r] == at { continue; }
            seen[r] = at;
            count += 1;
            if count == MAX_SCRATCH { return count; }
        }
        need = need.max(count);
    }
    need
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
