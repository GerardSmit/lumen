//! Lumen IR written as the interpreter's bytecode: the entry that compiles one classic script, and
//! the [`Target`] that gives the shared encoder what the interpreter needs.
//!
//! The interpreter has its own built-ins, classes and modules, so a script is compiled without the
//! prelude of the native route. Its globals are found by name in the interpreter's environment at
//! run time, each read and write with a cache of its own, and field names are numbers into the names
//! of the function's chunk, as the inline caches of the shared loop expect them.
//!
//! A frame of the shared loop holds the parameters, then the `arguments` object and the rest list
//! when the function uses them, then `this` (see `bytecode::shared::enter_direct`). [`lay_out`]
//! makes every function take that frame: a method finds its receiver in register 0 because its
//! first instructions move it there.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::rc::Rc;

use lumen_os::parallel::Ahead;

use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::bytecode::{Closure, Op as B, Proto};
use lumen_vm::ir::encode::{self, Out, Placed, Target};
use lumen_vm::ir::{Arith, Compare, Const, FuncId, Function, Inst, Intrinsic, Library, Module, Op, Position, Reg, Results, Rules, Spread};

use super::function::{Compiler, ARGUMENTS_OBJECT};
use super::runtime::{code, Native};
use super::scope::lexical_names;
use super::scope::Facts;
use super::suspend::{IrCoro, Kind};
use super::{rules, scan, Lowered, ModuleInfo, Program, IMPORT};
use crate::ast::{self, Expr, Stmt, NO_POS};
use crate::bytecode::shared::{
    extension as ext, Data, IrFunction, JsLang, Literal, Mark, OwnKey, Pattern, Spelled, Template, FN_ARROW, FN_DERIVED, FN_PLAIN, FN_PRIMED, FN_STRICT, FN_SUSPENDS,
};
use crate::bytecode::{Chunk, IrFrame, IrRef};
use crate::interpreter::{collect_hoist_ops, hoisted_names, Abrupt, Interp};
use crate::value::Value;

/// Positions are byte offsets of the source. Lines of this fixed length give them back.
const LINE: u32 = 1 << 15;
const LINES: u32 = 1 << 12;

/// Keep the byte offset in the line and column without allocating a line table.
pub(super) fn position(pos: u32) -> (u32, u16) {
    (pos / LINE + 1, (pos % LINE) as u16)
}

/// Whether the body starts with a `"use strict"` directive.
fn directive(body: &[Stmt]) -> bool {
    body.iter()
        .take_while(|s| matches!(s, Stmt::Expr(Expr::Str(_))))
        .any(|s| matches!(s, Stmt::Expr(Expr::Str(text)) if &**text == "use strict"))
}

thread_local! { static NEXT: Cell<u32> = const { Cell::new(0) }; }

/// A number for each compilation, so that the private names and hidden globals of two scripts differ.
fn next_id() -> u32 {
    let id = compilations();
    NEXT.set(id.wrapping_add(1));
    id
}

/// The number of the next compilation.
pub(crate) fn compilations() -> u32 {
    NEXT.get()
}

/// Have the numbers below `next` be those of scripts that are there already.
pub(crate) fn skip_compilations(next: u32) {
    NEXT.set(NEXT.get().max(next));
}

/// The names a script declares at its top level, which live in the global environment.
fn top_names(body: &[Stmt], strict: bool) -> Vec<String> {
    let mut names = hoisted_names(&collect_hoist_ops(body, strict, &[]));
    // Scan::module inserts these into a map. Avoid searching the growing list
    // for every lexical declaration in a large script.
    names.extend(lexical_names(body).into_iter().map(|(name, _)| name));
    names
}

/// Compile the statements of a classic script, or the body of a module whose imports the
/// interpreter has linked, to the bytecode of its main function. The names the body declares at its
/// top live in the environment it runs in. Anything the target cannot write is an error, and the
/// caller keeps the old compiler for that body.
pub(crate) fn compile(
    i: &Interp, body: &[Stmt], strict: bool, module: bool, alone: Option<&Rc<ast::Function>>,
) -> Result<Rc<Proto<JsLang>>, String> {
    let ahead = std::env::var("LUMEN_IR_AHEAD").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    compile_with(i, body, strict, module, alone, ahead)
}

fn compile_with(
    i: &Interp, body: &[Stmt], strict: bool, module: bool, alone: Option<&Rc<ast::Function>>, ahead: usize,
) -> Result<Rc<Proto<JsLang>>, String> {
    let strict = module || strict || directive(body);
    if !module && body.iter().any(|s| matches!(s, Stmt::Import(_) | Stmt::ExportDecl(_) | Stmt::ExportNamed { .. } | Stmt::ExportAll { .. } | Stmt::ExportDefault(_))) {
        return Err("a module".into());
    }
    let lowered = vec![Lowered {
        body: body.into(),
        exports: HashMap::new(),
        reexports: Vec::new(),
        stars: Vec::new(),
        top: top_names(body, strict),
    }];
    let program = Program {
        modules: vec![ModuleInfo {
            path: "<script>".into(),
            script: !module,
            strict,
            prefix: String::new(),
            imports: HashMap::new(),
            natives: HashMap::new(),
            exports: HashMap::new(),
            lines: None,
            len: LINES * LINE - 1,
            declared: true,
            defines: false,
        }],
        // Values made elsewhere can be integers of any size.
        big: true,
        paths: vec!["<script>".into()],
    };
    let (mut facts, errors) = scan(&lowered, strict, true);
    if let Some((_, _, message)) = errors.first() {
        return Err(message.clone());
    }
    if !facts.texts.is_empty() || !facts.evaluated.is_empty() {
        return Err("a script that runs text as code".into());
    }
    let debug = i.vm_shared.debug.attached();
    let lazily = !debug && alone.is_none();
    let ahead = if lazily && ahead > 0 && Queue::helps() { ahead.min(MOST_AHEAD) } else { 0 };
    let pins = facts.take_pins();
    let unit = Rc::new(Unit {
        program, facts, strict, id: next_id(), numbers: Cell::default(), empty: OnceCell::new(),
        ahead: OnceCell::new(),
    });
    let mut c = unit.compiler(debug);
    c.completes = true;
    c.lazily = lazily;
    let main = c.module("<script>", &lowered[0].body, strict, module && ast::waits(body))?;
    // Each deferred function now holds its own subtree. Nothing that was
    // compiled here needs the syntax nodes to stay at their old addresses.
    drop(pins);
    let speculate = ahead > 0 && !c.later.is_empty();
    let compiled = unit.compiled(c, main, speculate);
    if ahead > 0 {
        let mut left: VecDeque<_> = compiled.later.values().take(ahead).cloned().collect();
        for used in 0..ahead {
            let Some(later) = left.pop_front() else { break };
            later.compile(debug, true)?;
            let room = ahead - used - 1 - left.len();
            if room > 0 {
                if let Pending::Ready(code, _) = &*later.pending.borrow() {
                    left.extend(code.later.values().take(room).cloned());
                }
            }
        }
    }
    unit.write(i, compiled, None)
}

/// A cap on opt-in speculation. The default pays only for bodies actually called.
const MOST_AHEAD: usize = 4_000;
type Queue = Ahead<Part, Result<Made, String>>;

/// A program whose functions are written when something calls them.
struct Unit {
    program: Program,
    facts: Facts,
    strict: bool,
    /// Tells its private names and hidden globals from those of other programs.
    id: u32,
    /// Where its compilers go on numbering.
    numbers: Cell<(u32, usize)>,
    /// What stands for the chunk of a function that is not written.
    empty: OnceCell<Rc<Chunk>>,
    ahead: OnceCell<Queue>,
}

/// Compiled functions, for any thread to make ready.
struct Part {
    functions: BTreeMap<FuncId, Function>,
    main: FuncId,
    arguments: BTreeMap<FuncId, (Reg, Option<Reg>)>,
    derived: BTreeSet<FuncId>,
    suspends: bool,
    strict: bool,
    /// The functions are typed each on its own.
    apart: bool,
}

/// What only the thread of the interpreter can write.
struct Made {
    ready: encode::Ready,
    layouts: BTreeMap<FuncId, Layout>,
    /// The well-known symbols it uses.
    symbols: BTreeSet<Vec<u8>>,
}

enum Work {
    /// The number of the piece in [`Unit::ahead`].
    Ahead(usize),
    Here(Box<Part>),
}

/// Functions between their compilation and their bytecode.
struct Compiled {
    work: Work,
    sources: BTreeMap<FuncId, Rc<ast::Function>>,
    later: BTreeMap<FuncId, Rc<Later>>,
}

/// A function that nothing called yet.
pub(crate) struct Later {
    unit: Rc<Unit>,
    derived: bool,
    pending: RefCell<Pending>,
}

enum Pending {
    Source(super::function::Later),
    /// A function that makes the closure of it, and its number, once it is compiled.
    Ready(Compiled, FuncId),
    Failed(String),
    Writing,
}

impl Later {
    fn compile(&self, debug: bool, ahead: bool) -> Result<(), String> {
        let mut pending = self.pending.borrow_mut();
        match &*pending {
            Pending::Ready(..) => return Ok(()),
            Pending::Failed(why) => return Err(why.clone()),
            Pending::Writing => return Err("a function that is written already".into()),
            Pending::Source(_) => {}
        }
        let Pending::Source(function) = std::mem::replace(&mut *pending, Pending::Writing) else { unreachable!() };
        let mut c = self.unit.compiler(debug);
        c.lazily = !debug;
        let (maker, at) = c.resume(function).inspect_err(|why| *pending = Pending::Failed(why.clone()))?;
        *pending = Pending::Ready(self.unit.compiled(c, maker, ahead), at);
        Ok(())
    }

    fn write(&self, i: &Interp, shown: Rc<ast::Function>) -> Result<Proto<JsLang>, String> {
        self.compile(i.vm_shared.debug.attached(), false)?;
        let Pending::Ready(compiled, at) = self.pending.replace(Pending::Writing) else { return Err("a function that is written already".into()) };
        let maker = self.unit.write(i, compiled, Some((at, shown)))
            .inspect_err(|why| *self.pending.borrow_mut() = Pending::Failed(why.clone()))?;
        let made = Rc::into_inner(maker).and_then(|maker| maker.protos.into_vec().into_iter().next()).and_then(Rc::into_inner);
        made.ok_or_else(|| "a function without its closure".into())
    }
}

/// Write the code of `shell`, which nothing ran yet.
#[cold]
#[inline(never)]
pub(crate) fn write(i: &mut Interp, shell: &Rc<Proto<JsLang>>) -> Result<(), Abrupt> {
    write_code(i, shell).map_err(|why| i.throw("Error", format!("cannot compile {}: {why}", shell.name)))
}

/// [`write`] for a function that nothing calls yet.
pub(crate) fn write_code(i: &Interp, shell: &Rc<Proto<JsLang>>) -> Result<(), String> {
    let Some((later, shown)) = shell.data.ir.as_ref().and_then(|ir| Some((ir.later.clone()?, ir.func.clone()))) else { return Ok(()) };
    let proto = later.write(i, shown)?;
    if !shell.shell {
        return Ok(());
    }
    let class = shell.data.is_class();
    // SAFETY: no frame runs a function without code, and callers hold on to the closure alone.
    unsafe { Proto::fill(shell, proto) };
    if class {
        shell.data.set_class();
    }
    Ok(())
}

impl Unit {
    fn compiler(&self, debug: bool) -> Compiler<'_> {
        let mut c = Compiler::new(&self.program, &self.facts);
        c.number_from(self.numbers.get());
        c.debug = debug;
        c
    }

    /// What `c` compiled, with the function `main`. Other threads go on with it when it is `ahead` of
    /// its first call.
    fn compiled(self: &Rc<Self>, c: Compiler<'_>, main: FuncId, ahead: bool) -> Compiled {
        self.numbers.set(c.numbers());
        let later = c.later.into_iter().map(|(id, function)| {
            let derived = function.derived();
            (id, Rc::new(Later { unit: self.clone(), derived, pending: RefCell::new(Pending::Source(function)) }))
        }).collect();
        let part = Part {
            functions: c.functions, main, arguments: c.arguments, derived: c.derived, suspends: c.suspends, strict: self.strict, apart: c.lazily,
        };
        let work = if ahead { Work::Ahead(self.ahead.get_or_init(|| Queue::new(make)).add(part)) } else { Work::Here(Box::new(part)) };
        Compiled { work, sources: c.sources, later }
    }

    /// The bytecode of the main function of `compiled`. `shown` is a function that function objects have already.
    fn write(
        &self, i: &Interp, compiled: Compiled, shown: Option<(FuncId, Rc<ast::Function>)>,
    ) -> Result<Rc<Proto<JsLang>>, String> {
        let Compiled { work, sources, later } = compiled;
        let made = match work {
            Work::Ahead(piece) => self.ahead.get().and_then(|queue| queue.take(piece)).ok_or("a function that no thread finished")??,
            Work::Here(part) => make(*part)?,
        };
        let target = Bytecode {
            i, id: self.id, sources, layouts: BTreeMap::new(), refs: RefCell::default(), symbols: BTreeMap::new(), later, empty: &self.empty, shown,
        };
        target.write(made)
    }
}

impl Bytecode<'_> {
    /// The bytecode of the main function of `made`.
    fn write(mut self, made: Made) -> Result<Rc<Proto<JsLang>>, String> {
        let Made { mut ready, layouts, symbols } = made;
        let i = self.i;
        let symbol = |name: Vec<u8>| {
            let key = std::str::from_utf8(&name).ok().and_then(|n| n.strip_prefix("Symbol."));
            let symbol = key.and_then(|k| crate::builtins::well_known_key(i, k)).and_then(|k| i.sym_from_key(&k));
            Ok((name, symbol.ok_or("a symbol that is not well known")?))
        };
        self.symbols = symbols.into_iter().map(symbol).collect::<Result<_, String>>()?;
        self.layouts = layouts;
        let protos: Vec<Rc<Proto<JsLang>>> = ready.write(&self)?;
        protos.get(ready.module.init[0]).cloned().ok_or_else(|| "a script without a main function".into())
    }
}

/// Everything about writing `part` that needs no interpreter.
fn make(part: Part) -> Result<Made, String> {
    let mut module = Module {
        rules: rules(part.strict),
        suspends: part.suspends,
        library: Library { reflects: true, ..Library::default() },
        init: vec![part.main],
        ..Module::default()
    };
    module.link(part.functions)?;
    if part.apart { module.prepare_apart()? } else { module.prepare()? }
    module.spell();
    let (mut layouts, mut symbols) = (BTreeMap::new(), BTreeSet::new());
    for f in module.functions.iter_mut().filter(|f| !f.traits.elsewhere) {
        layouts.insert(f.origin, lay_out(f, part.arguments.get(&f.origin).copied(), &part.derived)?);
        for inst in &f.code {
            match &inst.op {
                Op::Const { value: Const::Symbol(name), .. } | Op::GetField { name: Const::Symbol(name), .. } | Op::SetField { name: Const::Symbol(name), .. } => {
                    symbols.insert(name.clone());
                }
                Op::Iterate { .. } => { symbols.insert(ITERATOR.to_vec()); }
                _ => {}
            }
        }
    }
    let ready = encode::Ready::new(module, &calls, &encode::Needs::new(compares, Some(asks()), true, true), part.apart);
    Ok(Made { ready, layouts, symbols })
}

const ITERATOR: &[u8] = b"Symbol.iterator";

fn asks() -> encode::Asks {
    use lumen_vm::kind::{Kinds, ON_FUNCTION, ON_OBJECT};
    encode::Asks {
        iterator: Const::Symbol(ITERATOR.to_vec()),
        next: Const::from("next"),
        done: Const::from("done"),
        value: Const::from("value"),
        functions: Kinds::of(&[ON_FUNCTION]),
        objects: Kinds::of(&[ON_FUNCTION, ON_OBJECT]),
        fails: [code::NOT_ITERABLE, code::NO_ITERATOR, code::NO_RESULT],
    }
}

/// A call with a list is one of a function that passes it on.
fn calls(service: Intrinsic) -> bool {
    matches!(service, Intrinsic::ApplyWithReceiver | Intrinsic::ConstructorCall)
}

/// The interpreter's `Eq` is `===`; `==` and SameValue are instructions of their own.
fn compares(op: Compare) -> bool {
    !matches!(op, Compare::Eq | Compare::Ne | Compare::Same | Compare::Strict)
}

/// Whether the comparison in progress has an operand that is known to be no number and to hold none.
fn of_no_number(out: &Out<'_, JsLang>) -> bool {
    let Op::Compare { lhs, rhs, .. } = out.unplaced() else { return false };
    [*lhs, *rhs].into_iter().any(|r| matches!(out.known(r), Some(Const::Nil | Const::Null | Const::Hole | Const::Bool(_))))
}

/// Run a classic script through Lumen IR. None when the target cannot write it: the caller keeps the
/// old compiler for it. `LUMEN_IR_LOG` says why.
pub(crate) fn run_script(i: &mut Interp, body: &[Stmt]) -> Option<Result<Value, Value>> {
    let proto = prepare(i, body, false)?;
    let closure = adopt(i, proto);
    let env = i.global_env.clone();
    let this = i.global_this_value();
    Some(match crate::bytecode::shared::run_main(i, &closure, &env, this) {
        Ok(v) => Ok(v),
        Err(Abrupt::Throw(e)) => Err(e),
        Err(_) => Ok(Value::Undefined),
    })
}

/// Run the body of a linked module through Lumen IR in its environment, as [`run_script`] runs a
/// script.
pub(crate) fn run_module(i: &mut Interp, body: &[Stmt], env: &crate::interpreter::Env) -> Option<Result<(), Value>> {
    let proto = prepare(i, body, true)?;
    let closure = adopt(i, proto);
    Some(match crate::bytecode::shared::run_main(i, &closure, env, Value::Undefined) {
        Ok(_) => Ok(()),
        Err(Abrupt::Throw(e)) => Err(e),
        Err(_) => Ok(()),
    })
}

/// The body of a linked module with a top-level `await`, parked before its first instruction, as
/// [`run_module`] runs one that awaits nothing.
pub(crate) fn suspend_module(i: &mut Interp, body: &[Stmt], env: &crate::interpreter::Env) -> Option<Result<IrCoro, Abrupt>> {
    let proto = prepare(i, body, true)?;
    let closure = crate::bytecode::shared::FnBody::Own(Box::new(adopt(i, proto)));
    Some(IrCoro::new(i, closure, Value::Undefined, env.clone(), Value::Undefined, &[], Kind { strict: true, async_generator: false }))
}

/// The chunk of a function the tree-walker made, from source text run as code or in a program the
/// bytecode route declined, written through Lumen IR. Its free names resolve through the
/// environment it runs in. None for a function only the tree-walker runs: an arrow or a method,
/// whose `this` and home object come from around it, or a body the target cannot write.
pub(crate) fn compile_function(i: &Interp, func: &Rc<ast::Function>) -> Option<Rc<Chunk>> {
    // Lumen IR keeps no activations that the legacy `f.arguments` and `f.caller` could read.
    if func.is_arrow || func.is_method || crate::bytecode::reflect::records(func) || func.ensure_body().is_err() {
        return None;
    }
    let body = [Stmt::Expr(Expr::Func(func.clone()))];
    let main = match compile(i, &body, func.is_strict, false, Some(func)) {
        Ok(done) => done,
        Err(why) => {
            if std::env::var_os("LUMEN_IR_LOG").is_some() {
                eprintln!("[ir] the bytecode route declined a function: {why}");
            }
            return None;
        }
    };
    let proto = main.protos.first()?.clone();
    if proto.nupvals != 0 {
        return None;
    }
    let chunk = proto.data.ir.as_ref()?.chunk.clone();
    Some(chunk.around(Closure::shared(proto)))
}

/// The chunk of `f`, a function of the IR that nothing in source text says. Function objects of it have `shown`.
pub(crate) fn write_function(i: &Interp, shown: &Rc<ast::Function>, f: Function) -> Result<Rc<Chunk>, String> {
    let mut main = lumen_vm::ir::Builder::new("<script>", 0);
    let made = main.reg();
    main.emit(Op::Closure { dst: made, function: 1, captures: vec![] });
    main.ret([made]);
    let part = Part {
        functions: BTreeMap::from([(0, main.finish()?), (1, f)]), main: 0, arguments: BTreeMap::new(), derived: BTreeSet::new(),
        suspends: false, strict: true, apart: false,
    };
    let target = Bytecode {
        i, id: next_id(), sources: BTreeMap::new(), layouts: BTreeMap::new(), refs: RefCell::default(), symbols: BTreeMap::new(),
        later: BTreeMap::new(), empty: &OnceCell::new(), shown: Some((1, shown.clone())),
    };
    let main = target.write(make(part)?)?;
    let proto = main.protos.first().ok_or("a function without its closure")?.clone();
    let chunk = proto.data.ir.as_ref().ok_or("a function without a chunk")?.chunk.clone();
    Ok(chunk.around(Closure::shared(proto)))
}

/// The closure of a main function, whose chunk the script frame running it takes.
fn adopt(i: &mut Interp, proto: Rc<Proto<JsLang>>) -> Closure<JsLang> {
    let closure = Closure::new(proto, Box::new([]));
    let script = i.fn_frames.last().and_then(|f| f.extra.as_ref()).and_then(|x| x.script.as_ref());
    if let (Some(script), Some(ir)) = (script, &closure.proto.data.ir) {
        *script.chunk.borrow_mut() = Some(ir.chunk.clone());
    }
    closure
}

/// The main function of a body. None when the target cannot write it.
fn prepare(i: &Interp, body: &[Stmt], module: bool) -> Option<Rc<Proto<JsLang>>> {
    match compile(i, body, i.strict, module, None) {
        Ok(proto) => Some(proto),
        Err(why) => {
            if std::env::var_os("LUMEN_IR_LOG").is_some() {
                let what = if module { "module" } else { "script" };
                eprintln!("[ir] the bytecode route declined a {what}: {why}");
            }
            None
        }
    }
}

/// Where a function keeps what its frame gives it.
#[derive(Clone, Copy, Debug, Default)]
struct Layout {
    /// The parameters, without the receiver.
    params: usize,
    /// The registers below `this`: the parameters, then the hidden ones.
    slots: usize,
    arguments: Option<u16>,
    rest: Option<u16>,
    /// It reads its receiver.
    this: bool,
    derived: bool,
    /// It takes no receiver.
    arrow: bool,
}

fn slot(n: usize) -> Result<u16, String> {
    u16::try_from(n).map_err(|_| "too many parameters".to_string())
}

/// Make `f` take the frame of the shared loop: [`Layout::slots`] registers and `this` as its
/// parameters. The receiver of a method moves to register 0 and its parameters one up; the
/// `arguments` list, the rest list and the arguments after the parameters come from the hidden
/// registers; a call without a receiver gets an undefined one.
fn lay_out(f: &mut Function, arguments: Option<(Reg, Option<Reg>)>, derived: &BTreeSet<FuncId>) -> Result<Layout, String> {
    let (arguments, object) = arguments.map_or((None, None), |(list, object)| (Some(list), object));
    let method = usize::from(f.traits.method);
    let params = f.params.checked_sub(method).ok_or("a method without a receiver")?;
    let mut reads = vec![false; f.regs.max(f.params)];
    let (mut wants_arguments, mut wants_rest) = (false, false);
    for inst in &f.code {
        inst.op.visit(&mut |r, written| {
            if !written {
                if let Some(read) = reads.get_mut(r) {
                    *read = true;
                }
            }
        });
        match &inst.op {
            Op::Varargs { results: Results::To { .. } } => wants_arguments = true,
            Op::Varargs { .. } => return Err("arguments without a count".into()),
            Op::RestList { dst, .. } if Some(*dst) == arguments => wants_arguments = true,
            Op::RestList { .. } => wants_rest = true,
            _ => {}
        }
    }
    let arguments_slot = wants_arguments.then_some(params);
    let rest_slot = wants_rest.then_some(params + usize::from(wants_arguments));
    let slots = params + usize::from(wants_arguments) + usize::from(wants_rest);
    let this = method == 1 && reads.first().copied().unwrap_or(false);
    let read = |r: usize| reads.get(r).copied().unwrap_or(false);

    let mut next = f.regs.max(slots + 1);
    let mut fresh = || {
        next += 1;
        next - 1
    };
    let mut prologue = Vec::new();
    let arguments_reg = arguments_slot.map(|s| (fresh(), s));
    let rest_reg = rest_slot.map(|s| (fresh(), s));
    for (dst, src) in arguments_reg.into_iter().chain(rest_reg) {
        prologue.push(Op::Copy { dst, src });
    }
    if method == 1 {
        let receiver = fresh();
        if this {
            prologue.push(Op::Copy { dst: receiver, src: slots });
        }
        for p in (0..params).rev() {
            if read(p + 1) {
                prologue.push(Op::Copy { dst: p + 1, src: p });
            }
        }
        if this {
            prologue.push(Op::Copy { dst: 0, src: receiver });
        }
    }

    let start = Position::default();
    let mut code: Vec<Inst> = prologue.into_iter().map(|op| Inst { op, at: start, rules: None }).collect();
    let mut places = Vec::with_capacity(f.code.len() + 1);
    for Inst { op, at, rules } in std::mem::take(&mut f.code) {
        places.push(code.len());
        let mut put = |op: Op| code.push(Inst { op, at, rules });
        match op {
            Op::RestList { dst, .. } => {
                let from = if Some(dst) == arguments { arguments_reg } else { rest_reg };
                let (src, _) = from.ok_or("a list of arguments without its register")?;
                put(Op::Copy { dst, src });
            }
            Op::Varargs { results: Results::To { first, count } } => {
                let (list, _) = arguments_reg.ok_or("arguments without their register")?;
                let key = fresh();
                for k in 0..count {
                    put(Op::Const { dst: key, value: Const::Num(k as f64) });
                    put(Op::GetIndex { dst: first + k, on: list, key });
                }
            }
            // The list is that object.
            Op::GetGlobal { name: Const::Text(name), .. } if name == ARGUMENTS_OBJECT.as_bytes() => {}
            Op::Call { results: Results::To { first, count: 1 }, .. } if Some(first) == object => {
                put(Op::Copy { dst: first, src: arguments.ok_or("an object without its list")? });
            }
            Op::Call { callee, receiver: None, args, results } => {
                let receiver = fresh();
                put(Op::Const { dst: receiver, value: Const::Nil });
                put(Op::Call { callee, receiver: Some(receiver), args, results });
            }
            Op::TailCall { callee, receiver: None, args } => {
                let receiver = fresh();
                put(Op::Const { dst: receiver, value: Const::Nil });
                put(Op::TailCall { callee, receiver: Some(receiver), args });
            }
            op => put(op),
        }
    }
    places.push(code.len());
    for i in &mut code {
        if let Some(to) = i.op.target_mut() {
            *to = places[*to];
        }
    }
    if let Some(h) = &mut f.frame_handler {
        h.at = places[h.at];
    }
    for l in &mut f.locals {
        (l.from, l.to) = (places[l.from], places[l.to]);
    }
    f.code = code;
    f.regs = next;
    f.params = slots + 1;
    f.required = 0;
    f.only_positional = 0;
    // The hidden registers and `this` are never given by position, so a known call types only the
    // parameters.
    f.only_named = f.params - params;
    f.names.clear();
    f.defaults.clear();
    f.param_types.clear();
    f.traits.method = false;
    f.traits.variadic = false;
    Ok(Layout {
        params,
        slots,
        arguments: arguments_slot.map(slot).transpose()?,
        rest: rest_slot.map(slot).transpose()?,
        this,
        derived: derived.contains(&f.origin),
        arrow: method == 0,
    })
}

/// What one function refers to by number: names, and the caches of its globals and calls.
#[derive(Default)]
struct Refs {
    names: Vec<Rc<str>>,
    index: HashMap<Rc<str>, u32>,
    refs: Vec<IrRef>,
    /// By instruction of the module's function: its reference, and the word it belongs to, counted
    /// from the first word of the instruction.
    of: BTreeMap<usize, (u32, usize)>,
    /// By instruction: arithmetic with update semantics, by the word after it.
    marks: BTreeMap<usize, (usize, Mark)>,
    templates: Vec<Template>,
    own_keys: u32,
    literals: Vec<Literal>,
    lives: Vec<[u64; 4]>,
}

impl Refs {
    fn name(&mut self, text: &str) -> u32 {
        if let Some(&n) = self.index.get(text) {
            return n;
        }
        let n = self.names.len() as u32;
        let text: Rc<str> = Rc::from(text);
        self.names.push(text.clone());
        self.index.insert(text, n);
        n
    }

    /// The reference of instruction `at`. An instruction written again keeps its number.
    fn refer(&mut self, at: usize, r: IrRef, offset: usize) -> u32 {
        let k = match self.of.get(&at) {
            Some(&(k, _)) => k,
            None => {
                self.refs.push(r);
                self.refs.len() as u32 - 1
            }
        };
        self.of.insert(at, (k, offset));
        k
    }
}

/// What the encoder asks the interpreter for.
struct Bytecode<'a> {
    i: &'a Interp,
    id: u32,
    sources: BTreeMap<FuncId, Rc<ast::Function>>,
    layouts: BTreeMap<FuncId, Layout>,
    refs: RefCell<BTreeMap<FuncId, Refs>>,
    /// The well-known symbols the module names, from the interpreter that runs it.
    symbols: BTreeMap<Vec<u8>, Value>,
    /// The function whose chunk starts without a closure.
    /// The functions that are compiled when something calls them, and what stands for their chunk.
    later: BTreeMap<FuncId, Rc<Later>>,
    empty: &'a OnceCell<Rc<Chunk>>,
    /// A function that function objects have already.
    shown: Option<(FuncId, Rc<ast::Function>)>,
}

/// What tells the instruction at `at`, written at `pc`, from other places that make objects, most of the
/// time.
fn new_place(at: usize, pc: usize) -> u32 { 1 + (at * 31 + pc) as u32 % 255 }

fn byte(r: Reg) -> Result<u8, String> { u8::try_from(r).map_err(|_| format!("register {r} does not fit an operand")) }

fn count(n: usize) -> Result<u8, String> { u8::try_from(n + 1).map_err(|_| format!("{n} values do not fit one instruction")) }

fn size(n: usize) -> Result<u8, String> { u8::try_from(n).map_err(|_| format!("{n} values do not fit one instruction")) }

/// The first register of a run, which must be consecutive.
fn first(regs: &[Reg]) -> Result<u8, String> {
    if regs.windows(2).any(|w| w[0] + 1 != w[1]) { return Err("operands are not in consecutive registers".into()); }
    regs.first().map_or(Ok(0), |&r| byte(r))
}

/// Whether `regs` follow `before` directly.
fn behind(before: Reg, regs: &[Reg]) -> bool {
    regs.iter().enumerate().all(|(n, &r)| r == before + 1 + n)
}

/// The extension instruction `op` with registers `a`, `b`, `c` and its auxiliary word.
fn put(out: &mut Out<'_, JsLang>, op: u8, (a, b, c): (u8, u8, u8), aux: u32) {
    out.ext(op, a, b, c);
    out.aux(aux);
}

/// The opcode of a bitwise operator, from [`ext::BIT`].
fn bitwise(op: Arith) -> Option<u8> {
    Some(ext::BIT + match op {
        Arith::And => 0,
        Arith::Or => 1,
        Arith::Xor => 2,
        Arith::Shl => 3,
        Arith::Shr => 4,
        Arith::UShr => 5,
        _ => return None,
    })
}

/// The source offset of a position.
fn offset(at: Position) -> u32 {
    match at.line {
        0 => NO_POS,
        line => (line - 1) * LINE + u32::from(at.column),
    }
}

impl Bytecode<'_> {
    fn text<'t>(&self, c: &'t Const) -> Option<Cow<'t, str>> {
        match c {
            Const::Text(t) => Some(String::from_utf8_lossy(t)),
            _ => None,
        }
    }

    /// The key of a global that the frontend keeps for itself (its name starts with `%`).
    fn hidden(&self, name: &str) -> String {
        format!("#{name}\u{1}{}", self.id)
    }

    /// The constant of a field name: its number among the names of the function.
    fn field(&self, function: &Function, name: &Const, out: &mut Out<'_, JsLang>) -> Result<u32, String> {
        let symbol = |name| match self.symbols.get(name)? {
            Value::Sym(s) => Some(Interp::sym_key(s)),
            _ => None,
        };
        let text = match name {
            Const::Symbol(name) => symbol(name).map(|key| Cow::Owned(key.as_str().to_string())),
            name => self.text(name),
        };
        let Some(text) = text else { return out.constant(name) };
        let n = self.refs.borrow_mut().entry(function.origin).or_default().name(&text);
        out.constant(&Const::Num(f64::from(n)))
    }

    /// The constant of a read or write of the global `name` at instruction `at`.
    fn global(&self, function: &Function, at: usize, name: &str, write: bool, out: &mut Out<'_, JsLang>) -> Result<u32, String> {
        let r = {
            let mut all = self.refs.borrow_mut();
            let refs = all.entry(function.origin).or_default();
            let n = refs.name(name);
            refs.refer(at, if write { IrRef::Write(n) } else { IrRef::Read(n) }, 0)
        };
        out.constant(&Const::Num(f64::from(r)))
    }

    /// The site of the call at instruction `at`, whose `Call` is `offset` words into it.
    fn site(&self, function: &Function, at: usize, construct: bool, offset_words: usize) -> u32 {
        let pos = function.code.get(at).map_or(NO_POS, |i| offset(i.at));
        self.refs.borrow_mut().entry(function.origin).or_default().refer(at, IrRef::Site { construct, pos }, offset_words)
    }

    /// The keys of the object literal in progress, when each is a fixed name that is no array index
    /// and not `__proto__`, at most once each.
    fn record_keys(out: &Out<'_, JsLang>) -> Option<Vec<Rc<str>>> {
        let Op::New { items, .. } = out.unplaced() else { return None };
        let mut keys: Vec<Rc<str>> = Vec::with_capacity(items.len() / 2);
        for pair in items.chunks(2) {
            let Some(Const::Text(text)) = out.known(pair[0]) else { return None };
            let key = std::str::from_utf8(text).ok()?;
            let index = !key.is_empty() && key.bytes().all(|c| c.is_ascii_digit());
            if index || key == "__proto__" || key.starts_with('\0') || keys.iter().any(|k| &**k == key) {
                return None;
            }
            keys.push(Rc::from(key));
        }
        Some(keys)
    }

    /// The last operand of an `ITERATE` whose source is not read again.
    fn last_loop(&self, function: &Function, live: [u64; 4]) -> u8 {
        let lives = &mut self.refs.borrow_mut();
        let lives = &mut lives.entry(function.origin).or_default().lives;
        let k = lives.iter().position(|l| *l == live).unwrap_or(lives.len());
        let Some(c) = u8::try_from(k).ok().and_then(|k| k.checked_add(code::ITERATE_LAST)) else { return 0 };
        if k == lives.len() {
            lives.push(live);
        }
        c
    }

    /// The aux word of an object literal with these keys.
    fn template(&self, function: &Function, keys: Vec<Rc<str>>) -> u32 {
        let mut all = self.refs.borrow_mut();
        let templates = &mut all.entry(function.origin).or_default().templates;
        templates.push(Template { keys: keys.into_boxed_slice(), props: OnceCell::new() });
        templates.len() as u32 - 1
    }

    /// The aux word of an instruction that works on an entry of an object itself.
    fn own_site(&self, function: &Function, out: &mut Out<'_, JsLang>) -> Option<u32> {
        let mut all = self.refs.borrow_mut();
        let keys = &mut all.entry(function.origin).or_default().own_keys;
        let key = u16::try_from(*keys).ok()?;
        let site = u16::try_from(out.site()).ok()?;
        *keys += 1;
        Some(u32::from(site) << 16 | u32::from(key))
    }

    /// The aux word of a container of constants.
    fn literal(&self, function: &Function, value: &Const) -> Result<u32, String> {
        let made = match value {
            Const::Spelled(text) => Literal::Spelled(Box::new(Spelled { text: text.clone(), again: Cell::new(false), made: OnceCell::new() })),
            Const::Regex { source, flags } => {
                let text = |t: &[u8]| String::from_utf8_lossy(t).into_owned();
                Literal::Pattern(Box::new(Pattern::new(text(source), text(flags))))
            }
            value => super::runtime::made(&|c| self.constant(c), value, &mut HashMap::new())?,
        };
        let mut all = self.refs.borrow_mut();
        let literals = &mut all.entry(function.origin).or_default().literals;
        literals.push(made);
        Ok(literals.len() as u32 - 1)
    }

    /// The function of the source that function objects of `f` have, without its chunk.
    fn shown(&self, f: &Function, strict: bool) -> Rc<ast::Function> {
        if let Some((_, shown)) = self.shown.as_ref().filter(|(id, _)| *id == f.origin) {
            return shown.clone();
        }
        let mut func = match self.sources.get(&f.origin) {
            Some(source) => source.without_body(),
            None => ast::Function::synthetic(Some(f.name.clone()), Vec::new(), strict, true),
        };
        func.code = OnceCell::new();
        func.fn_maps = OnceCell::new();
        Rc::new(func)
    }

    fn mark(&self, function: &Function, at: usize, after: usize, mark: Mark) {
        self.refs.borrow_mut().entry(function.origin).or_default().marks.insert(at, (after, mark));
    }
}

impl Target<JsLang> for Bytecode<'_> {
    fn steps(&self) -> Option<encode::Asks> {
        Some(asks())
    }

    fn constant(&self, value: &Const) -> Result<Value, String> {
        Ok(match value {
            Const::Nil => Value::Undefined,
            Const::Null => Value::Null,
            Const::Hole => Value::Empty,
            Const::Bool(b) => Value::Bool(*b),
            Const::Num(n) => Value::Num(*n),
            Const::Int(n) => Value::Num(*n as f64),
            Const::Int32(n) => Value::Num(f64::from(*n)),
            Const::Float32(n) => Value::Num(f64::from(*n)),
            Const::Text(_) => match self.text(value).unwrap_or_default() {
                text => self.i.program_text(&text),
            },
            Const::Big { negative, magnitude } => {
                let words = magnitude
                    .chunks(8)
                    .map(|c| {
                        let mut w = [0u8; 8];
                        w[..c.len()].copy_from_slice(c);
                        u64::from_le_bytes(w)
                    })
                    .collect();
                Value::BigInt(crate::bigint::JsBigInt::from_words(*negative, words))
            }
            Const::Native(Intrinsic::ApplyWithReceiver) => self.i.call_list().clone(),
            Const::Native(Intrinsic::ConstructorCall) => self.i.construct_list().clone(),
            Const::Symbol(name) => self.symbols.get(name).cloned().ok_or("a symbol that is not well known")?,
            _ => return Err("a constant the interpreter has no value for".into()),
        })
    }

    fn small(&self, value: &Const) -> Option<i16> {
        let Const::Num(n) = value else { return None };
        let small = *n as i16;
        (f64::from(small).to_bits() == n.to_bits()).then_some(small)
    }

    fn compares(&self, op: Compare) -> bool {
        compares(op)
    }

    fn calls(&self, service: Intrinsic) -> bool {
        calls(service)
    }

    fn takes(&self, _: &Function, op: &Op) -> bool {
        match op {
            Op::GetField { .. } | Op::SetField { .. } | Op::DefineField { .. } | Op::GetGlobal { .. } | Op::SetGlobal { .. } | Op::Increment { .. } | Op::Yield { .. } => true,
            _ => false,
        }
    }

    fn later(&self, module: &Module, function: FuncId) -> Option<Data> {
        let f = &module.functions[function];
        let later = self.later.get(&f.origin)?;
        let func = self.shown(f, true);
        if let Pending::Source(source) = &*later.pending.borrow() {
            source.release_body();
        }
        let mut flags = 0;
        if func.is_strict {
            flags |= FN_STRICT;
        }
        if func.is_arrow {
            flags |= FN_ARROW;
        }
        if later.derived {
            flags |= FN_DERIVED;
        }
        if func.is_generator || func.is_async {
            flags |= FN_SUSPENDS;
        }
        let chunk = self.empty.get_or_init(|| Chunk::for_ir(&IrFrame::default())).clone();
        let ir = IrFunction {
            func, chunk, cleanup: Box::default(), templates: Box::default(), own_keys: Box::default(),
            literals: Box::default(), lives: Box::default(), later: Some(later.clone()), mould: Default::default(),
        };
        Some(Data::later(ir, flags))
    }

    fn data(&self, module: &Module, function: FuncId, placed: &Placed) -> Data {
        let f = &module.functions[function];
        let mut refs = self.refs.borrow_mut().remove(&f.origin).unwrap_or_default();
        let templates = std::mem::take(&mut refs.templates).into_boxed_slice();
        let own_keys = (0..refs.own_keys).map(|_| OwnKey::default()).collect();
        let literals = std::mem::take(&mut refs.literals).into_boxed_slice();
        let lives = std::mem::take(&mut refs.lives).into_boxed_slice();
        let layout = self.layouts.get(&f.origin).copied().unwrap_or_default();
        let place = |at: usize, words: usize| placed.main.get(at).map(|&pc| pc + words);
        let mut calls = vec![u32::MAX; placed.end + 1];
        for (&at, &(r, words)) in &refs.of {
            if !matches!(refs.refs.get(r as usize), Some(IrRef::Site { .. })) {
                continue;
            }
            if let Some(pc) = place(at, words) {
                if let Some(entry) = calls.get_mut(pc) {
                    *entry = r;
                }
            }
        }
        let mut marks: Vec<(u32, Mark)> =
            refs.marks.iter().filter_map(|(&at, &(after, mark))| Some((place(at, after)? as u32, mark))).collect();
        marks.sort_by_key(|&(pc, _)| pc);
        let mut cleanup: Vec<u32> = placed.handlers.iter().filter(|h| h.cleanup).map(|h| h.at as u32).collect();
        if let (Some(h), Some((at, _))) = (&f.frame_handler, placed.frame_handler) {
            if h.cleanup {
                cleanup.push(at as u32);
            }
        }
        let frame = IrFrame {
            names: refs.names,
            refs: refs.refs,
            params: layout.params,
            slots: layout.slots,
            arguments: layout.arguments,
            rest: layout.rest,
            this: layout.this,
            derived: layout.derived,
        };
        let chunk = Chunk::for_ir(&frame);
        let strict = !module.function_rules(f).has(Rules::IGNORED_WRITES);
        let func = self.shown(f, strict);
        let _ = func.code.set(Some(chunk.clone()));
        let suspends = f.traits.generator || f.traits.asynchronous;
        let mut flags = 0;
        if strict {
            flags |= FN_STRICT;
        }
        if layout.arrow {
            flags |= FN_ARROW;
        }
        if layout.arguments.is_none() && layout.rest.is_none() && !suspends {
            flags |= FN_PLAIN;
        }
        if layout.derived {
            flags |= FN_DERIVED;
        }
        if suspends {
            flags |= FN_SUSPENDS;
        }
        if f.traits.primed {
            flags |= FN_PRIMED;
        }
        Data::ir(IrFunction { func, chunk, cleanup: cleanup.into_boxed_slice(), templates, own_keys, literals, lives, later: None, mould: Default::default() }, flags, calls, marks)
    }

    fn operation(&self, function: &Function, op: &Op, out: &mut Out<'_, JsLang>) -> Result<bool, String> {
        let at = out.origin();
        match op {
            Op::GetField { dst, on, name, .. } => {
                let k = self.field(function, name, out)?;
                out.keyed(B::GetField, byte(*dst)?, byte(*on)?, k);
            }
            Op::SetField { on, name, src } if out.own_rules().is_some_and(|r| !r.has(Rules::IGNORED_WRITES)) => {
                let k = out.constant(name)?;
                put(out, code::SET_STRICT, (byte(*on)?, 0, byte(*src)?), k);
            }
            Op::SetIndex { on, key, src } if out.own_rules().is_some_and(|r| !r.has(Rules::IGNORED_WRITES)) => {
                put(out, code::SET_STRICT, (byte(*on)?, byte(*key)?, byte(*src)?), code::IN_REGISTER);
            }
            Op::SetField { on, name, src } => {
                let k = self.field(function, name, out)?;
                out.keyed(B::SetField, byte(*src)?, byte(*on)?, k);
            }
            Op::DefineField { on, name, src } => {
                let k = self.field(function, name, out)?;
                out.define_field(byte(*src)?, byte(*on)?, k);
            }
            Op::GetGlobal { dst, name, optional } => {
                let text = self.text(name).ok_or("a global without a name")?;
                if let Some(at) = super::library::HELPERS.iter().position(|(helper, _)| *helper == text) {
                    put(out, code::GET_HELPER, (byte(*dst)?, 0, 0), at as u32);
                } else if text == IMPORT {
                    put(out, code::IMPORT, (byte(*dst)?, 0, 0), 0);
                } else if text.starts_with("%importmeta") {
                    put(out, code::IMPORT_META, (byte(*dst)?, 0, 0), 0);
                } else if text.starts_with('%') {
                    let k = out.constant(&Const::from(self.hidden(&text)))?;
                    put(out, code::GET_HIDDEN, (byte(*dst)?, 0, 0), k);
                } else if *optional {
                    let k = out.constant(name)?;
                    put(out, code::GLOBAL_OPTIONAL, (byte(*dst)?, 0, 0), k);
                } else {
                    let k = self.global(function, at, &text, false, out)?;
                    out.keyed(B::GetGlobal, byte(*dst)?, 0, k);
                }
            }
            Op::SetGlobal { name, src } => {
                let text = self.text(name).ok_or("a global without a name")?;
                if text.starts_with('%') {
                    let k = out.constant(&Const::from(self.hidden(&text)))?;
                    put(out, code::SET_HIDDEN, (byte(*src)?, 0, 0), k);
                } else {
                    let k = self.global(function, at, &text, true, out)?;
                    out.keyed(B::SetGlobal, byte(*src)?, 0, k);
                }
            }
            Op::Increment { dst, src, by } => {
                let (d, s) = (byte(*dst)?, byte(*src)?);
                let k = out.constant(&Const::Num(f64::from(*by)))?;
                // `x - 0` is `x`, a negative zero too, and an integer that stays one.
                let (op, op_k) = if *by == 0 { (B::Sub, B::SubK) } else { (B::Add, B::AddK) };
                let start = out.pc();
                match u8::try_from(k) {
                    Ok(k) => {
                        out.abc(op_k, d, s, k);
                    }
                    Err(_) => {
                        let t = out.temp()?;
                        out.load_k(t, k);
                        out.abc(op, d, s, t);
                    }
                }
                // A value that is no number steps as `++` and `--` do, BigInt included.
                match *by {
                    1 => self.mark(function, at, out.pc() - start, Mark::Inc),
                    -1 => self.mark(function, at, out.pc() - start, Mark::Dec),
                    0 => self.mark(function, at, out.pc() - start, Mark::Same),
                    _ => {}
                }
            }
            Op::Invert { dst, src } => put(out, code::INVERT, (byte(*dst)?, byte(*src)?, 0), 0),
            Op::Format { dst, src, quoted: false, spec: None } => put(out, code::FORMAT, (byte(*dst)?, byte(*src)?, 0), 0),
            Op::Delete { on, key, existed } => {
                let strict = !out.rules().has(Rules::IGNORED_WRITES);
                put(out, code::DELETE, (byte(*on)?, byte(*key)?, byte(*existed)?), u32::from(strict));
            }
            Op::Contains { dst, item, on } => put(out, code::BINARY, (byte(*dst)?, byte(*item)?, byte(*on)?), 0),
            Op::InstanceOf { dst, src, class } => put(out, code::BINARY, (byte(*dst)?, byte(*src)?, byte(*class)?), 1),
            Op::Define { on, key, src, enumerable } => {
                put(out, code::DEFINE, (byte(*on)?, byte(*key)?, byte(*src)?), u32::from(*enumerable));
            }
            Op::Accessor { on, key, function: f, setter, enumerable } => {
                let aux = u32::from(*setter) | u32::from(*enumerable) << 1;
                put(out, code::ACCESSOR, (byte(*on)?, byte(*key)?, byte(*f)?), aux);
            }
            Op::New { dst, kind: abi::LIST, items } => put(out, code::NEW_LIST, (byte(*dst)?, first(items)?, size(items.len())?), 0),
            Op::New { dst, kind: abi::OBJECT, items } if items.is_empty() => {
                put(out, code::NEW_OBJECT, (byte(*dst)?, 0, 0), new_place(at, out.pc()));
            }
            Op::New { dst, kind: abi::OBJECT, items } if items.len() % 2 == 0 && !items.contains(dst) => {
                match (Self::record_keys(out), first(items)) {
                    (Some(keys), Ok(base)) => {
                        let t = self.template(function, keys);
                        put(out, code::NEW_RECORD, (byte(*dst)?, base, size(items.len() / 2)?), t);
                    }
                    _ => {
                        put(out, code::NEW_OBJECT, (byte(*dst)?, 0, 0), 0);
                        for pair in items.chunks(2) {
                            put(out, code::DEFINE, (byte(*dst)?, byte(pair[0])?, byte(pair[1])?), 1);
                        }
                    }
                }
            }
            Op::Literal { dst, value, maps: abi::OBJECT } => {
                let k = self.literal(function, value)?;
                put(out, code::NEW_LITERAL, (byte(*dst)?, u8::from(matches!(**value, Const::Regex { .. })), 0), k);
            }
            Op::NewSized { dst, kind: abi::LIST, .. } => put(out, code::NEW_LIST, (byte(*dst)?, 0, 0), 0),
            Op::NewSized { dst, kind: abi::OBJECT, keys, .. } => put(out, code::NEW_OBJECT, (byte(*dst)?, 0, 0), new_place(at, out.pc()) | (*keys).min(1 << 16) << 8),
            Op::NewCopy { dst, kind: abi::OBJECT, from, room } => {
                let site = out.site() as u32;
                put(out, code::NEW_COPY, (byte(*dst)?, byte(*from)?, (*room).min(255) as u8), site);
            }
            Op::NewObject { dst, proto, .. } => put(out, code::NEW_OBJECT, (byte(*dst)?, byte(*proto)?, 1), 0),
            Op::NewClass { dst, bases, members: None, .. } => {
                let parent = bases.first().map_or(Ok(0), |&r| byte(r))?;
                put(out, code::NEW_CLASS, (byte(*dst)?, parent, u8::from(!bases.is_empty())), 0);
            }
            Op::Append { to, items } if !items.open => {
                put(out, code::APPEND, (byte(*to)?, first(&items.regs)?, size(items.regs.len())?), 0);
            }
            Op::Extend { to, from } => put(out, code::EXTEND, (byte(*to)?, byte(*from)?, u8::from(out.paired())), 0),
            Op::SetPrototype { on, proto } => put(out, code::SET_PROTOTYPE, (byte(*on)?, byte(*proto)?, 0), 0),
            Op::GetPrototype { dst, src } => put(out, code::GET_PROTOTYPE, (byte(*dst)?, byte(*src)?, 0), 0),
            Op::GetParent { dst, receiver, after, name } => {
                let k = out.constant(name)?;
                put(out, code::GET_PARENT, (byte(*dst)?, byte(*receiver)?, byte(*after)?), k);
            }
            Op::NewTarget { dst } => put(out, code::NEW_TARGET, (byte(*dst)?, 0, 0), 0),
            Op::Throw { value, .. } => put(out, code::THROW, (byte(*value)?, 0, 0), 0),
            Op::Fail { code: why } => put(out, code::FAIL, (0, 0, 0), *why),
            Op::Library { dst, id, args } => {
                let native = Native::of(*id).ok_or("a runtime function the interpreter does not have")?;
                let cached = match native {
                    Native::GetOwn => Some(code::GET_OWN),
                    Native::SetOwn => Some(code::SET_OWN),
                    Native::AddOwn => Some(code::ADD_OWN),
                    _ => None,
                };
                if let Some((op, aux)) = cached.and_then(|op| Some((op, self.own_site(function, out)?))) {
                    put(out, op, (byte(*dst)?, first(args)?, 0), aux);
                    return Ok(true);
                }
                if native == Native::CopyProperties {
                    let site = out.site() as u32;
                    put(out, code::COPY_FIELDS, (byte(*dst)?, first(args)?, size(args.len())?), site);
                    return Ok(true);
                }
                put(out, code::NATIVE, (byte(*dst)?, first(args)?, size(args.len())?), native as u32);
            }
            Op::CheckSet { src, name } => {
                let k = out.constant(name)?;
                put(out, code::CHECK_SET, (byte(*src)?, 0, 0), k);
            }
            Op::GetCell { dst, cell, unset: true } => {
                out.abc(B::GetCell, byte(*dst)?, byte(*cell)?, 0);
            }
            Op::Compare { dst, op: Compare::Eq, lhs, rhs } => put(out, ext::LOOSE_EQ, (byte(*dst)?, byte(*lhs)?, byte(*rhs)?), 0),
            Op::Compare { dst, op: Compare::Ne, lhs, rhs } => put(out, ext::LOOSE_NE, (byte(*dst)?, byte(*lhs)?, byte(*rhs)?), 0),
            // Only of numbers and of what holds them `===` thinks otherwise.
            Op::Compare { dst, op: Compare::Same, lhs, rhs } if of_no_number(out) => {
                out.abc(B::Eq, byte(*dst)?, byte(*lhs)?, byte(*rhs)?);
            }
            Op::Compare { dst, op: Compare::Same, lhs, rhs } => put(out, code::SAME, (byte(*dst)?, byte(*lhs)?, byte(*rhs)?), 0),
            Op::Compare { dst, op: Compare::Strict, lhs, rhs } => {
                out.abc(B::Eq, byte(*dst)?, byte(*lhs)?, byte(*rhs)?);
            }
            Op::Binary { dst, op: arith, lhs, rhs, .. } if bitwise(*arith).is_some() => {
                let opcode = bitwise(*arith).ok_or("not bitwise")?;
                let (d, l) = (byte(*dst)?, byte(*lhs)?);
                let r = out.operand(rhs)?;
                put(out, opcode, (d, l, r), 0);
            }
            Op::Call { callee, receiver: Some(receiver), args, results } => {
                if *receiver + 1 != *callee {
                    return Err("the receiver of a call is not below its callee".into());
                }
                if !behind(*callee, &args.regs) {
                    return Err("the arguments of a call are not behind its callee".into());
                }
                let c = match results {
                    Results::Open => 0,
                    Results::To { first, count: n } => {
                        if *n > 0 && first != callee {
                            return Err("the results of a call do not start at its callee".into());
                        }
                        count(*n)?
                    }
                };
                let b = if args.open { 0 } else { count(args.regs.len())? };
                let called = if let Op::Call { callee, .. } = out.unplaced() { out.known(*callee) } else { None };
                let constructs = matches!(called, Some(Const::Native(Intrinsic::ConstructorCall)));
                let behind = out.behind();
                out.abc(B::Call, byte(*callee)?, b, c);
                self.site(function, at, constructs, behind);
            }
            Op::TailCall { callee, receiver: Some(receiver), args } => {
                if *receiver + 1 != *callee {
                    return Err("the receiver of a call is not below its callee".into());
                }
                if !behind(*callee, &args.regs) {
                    return Err("the arguments of a call are not behind its callee".into());
                }
                let (a, b) = (byte(*callee)?, if args.open { 0 } else { count(args.regs.len())? });
                out.abc(B::Call, a, b, 2);
                self.site(function, at, false, 0);
                // Marked, as the call may replace the frame.
                out.abc(B::Return, a, 2, 1);
            }
            Op::Construct { dst, class, args } => {
                if !behind(*class, args) {
                    return Err("the arguments of a construct are not behind its class".into());
                }
                let (a, argc) = (byte(*class)?, size(args.len())?);
                let site = self.site(function, at, true, 3);
                // A direct construct moves the window up by one for the instance, below the callee.
                out.reserve_wide(usize::from(a) + usize::from(argc) + 2);
                out.ext(ext::NEW_PREP, a, argc, 0);
                out.aux(site);
                let after = out.pc() + 3;
                out.aux(after as u32);
                out.abc(B::Call, a + 1, argc + 1, 2);
                out.abc(B::Move, a, a + 1, 0);
                if dst != class {
                    out.abc(B::Move, byte(*dst)?, a, 0);
                }
            }
            Op::Iterate { .. } | Op::Next { .. } | Op::CloseIterator { .. } if !out.paired() => {
                return Err("an iterator without a register for its position".into());
            }
            Op::Iterate { dst, src, .. } => {
                let (dst, src) = (byte(*dst)?, byte(*src)?);
                let last = dst == src || !out.kept(src);
                let c = if last { self.last_loop(function, out.kept_places()) } else { 0 };
                put(out, code::ITERATE, (dst, src, c), 0);
            }
            Op::Next { dst, iterator, has } => {
                out.abc(B::IterNext, byte(*dst)?, byte(*iterator)?, byte(*has)?);
            }
            Op::CloseIterator { iterator, result } => {
                let (value, called) = match result {
                    Some((v, c)) => (byte(*v)?, byte(*c)?),
                    None => (0, 0),
                };
                put(out, code::CLOSE, (byte(*iterator)?, value, called), u32::from(result.is_some()));
            }
            Op::Unpack { first: to, count: n, src, how: Spread::Pad } => {
                put(out, code::UNPACK, (byte(*to)?, byte(*src)?, size(*n)?), 0);
            }
            Op::Await { dst, src } => {
                let called = matches!(*out.unplaced(), Op::Await { dst, src } if out.fresh_result(src, dst));
                put(out, code::AWAIT, (byte(*dst)?, byte(*src)?, u8::from(called)), 0);
            }
            Op::Delegate { dst, src } => {
                let t = out.temp()?;
                if function.traits.asynchronous {
                    put(out, code::ITERATE_ASYNC, (t, byte(*src)?, 0), 0);
                    out.abc(B::LoadNil, byte(*dst)?, 0, 0);
                    put(out, code::DELEGATE_ASYNC, (byte(*dst)?, t, 0), 0);
                    return Ok(true);
                }
                put(out, code::ITERATE, (t, byte(*src)?, code::ITERATE_RECORD), 0);
                put(out, code::DELEGATE, (byte(*dst)?, t, 0), 0);
            }
            Op::IterateAsync { dst, src } => put(out, code::ITERATE_ASYNC, (byte(*dst)?, byte(*src)?, 0), 0),
            Op::NextAsync { dst, iterator, has } => {
                let (t, record) = (out.temp()?, byte(*iterator)?);
                put(out, code::ASYNC_STEP, (t, record, 0), 0);
                put(out, code::ASYNC_RESULT, (byte(*dst)?, record, byte(*has)?), u32::from(t));
            }
            Op::CloseAsync { iterator } => {
                let (t, record) = (out.temp()?, byte(*iterator)?);
                // Without a `return` method nothing is awaited and the check is skipped.
                let after = out.pc() + 4;
                put(out, code::CLOSE_ASYNC, (t, record, 0), after as u32);
                put(out, code::ASYNC_CHECK, (t, record, 0), 0);
            }
            // The value goes out and the resume value comes back in a register of its own: the
            // shared `Yield` writes what it resumes with over what it yielded.
            Op::Yield { values, results } => {
                if values.open || values.regs.len() > 1 {
                    return Err("a yield of several values".into());
                }
                let Results::To { first: back, count: n } = results else { return Err("a yield with open results".into()) };
                let t = out.temp()?;
                match values.regs.first() {
                    Some(&v) => {
                        out.abc(B::Move, t, byte(v)?, 0);
                    }
                    None => {
                        out.abc(B::LoadNil, t, 0, 0);
                    }
                }
                out.abc(B::Yield, t, 2, count(*n)?);
                if *n > 0 {
                    out.abc(B::Move, byte(*back)?, t, 0);
                }
            }
            Op::Reached => {}
            _ => return Ok(false),
        }
        Ok(true)
    }
}

#[cfg(all(test, feature = "compiler"))]
mod tests {
    use super::*;

    #[test]
    fn only_deferred_subtrees_keep_their_scanned_bodies() {
        let engine = crate::Engine::new();
        let body = crate::parser::parse_script_lazy(
            "function parent(x) { function child(y) { { let z = x + y; return z; } } return child; }
             function other() { { let z = 7; return z; } }",
        ).unwrap();
        let [Stmt::FuncDecl(parent), Stmt::FuncDecl(other)] = body.as_slice() else { panic!("two functions") };
        let main = compile_with(&engine.interp, &body, false, false, None, 0).unwrap();
        let parent_shell = main.protos.iter().find(|p| &*p.name == "parent").unwrap();
        let other_shell = main.protos.iter().find(|p| &*p.name == "other").unwrap();
        let unit = {
            let later = parent_shell.data.ir.as_ref().unwrap().later.as_ref().unwrap();
            assert!(matches!(&*later.pending.borrow(), Pending::Source(_)));
            assert!(later.unit.ahead.get().is_none());
            Rc::downgrade(&later.unit)
        };
        let child = match &parent.body()[0] {
            Stmt::FuncDecl(child) => child.clone(),
            _ => panic!("a child function"),
        };
        assert!(!parent.release_body());
        assert!(!child.release_body());
        write_code(&engine.interp, parent_shell).unwrap();
        assert!(parent.parsed_body().is_none());
        assert!(!child.release_body());
        let child_shell = parent_shell.protos.first().unwrap();
        assert_eq!(child_shell.nupvals, 1);
        write_code(&engine.interp, child_shell).unwrap();
        assert!(child.parsed_body().is_none());
        assert!(!other.release_body());
        assert!(unit.upgrade().is_some());
        write_code(&engine.interp, other_shell).unwrap();
        assert!(other.parsed_body().is_none());
        assert!(unit.upgrade().is_none());
    }

    #[test]
    fn a_synthetic_constructor_cannot_inherit_a_retired_functions_facts() {
        let engine = crate::Engine::new();
        let body = crate::parser::parse_script_lazy(
            "function retired(x) { return x; }
             function make(value) { class Box { field = value; } return Box; }",
        ).unwrap();
        let Stmt::FuncDecl(retired) = &body[0] else { panic!("a function") };
        let before = Rc::weak_count(retired);
        let main = compile_with(&engine.interp, &body, false, false, None, 0).unwrap();
        let first = main.protos.iter().find(|p| &*p.name == "retired").unwrap();
        let second = main.protos.iter().find(|p| &*p.name == "make").unwrap();
        write_code(&engine.interp, first).unwrap();
        // Check the reservation directly. Allocator reuse is nondeterministic.
        assert!(Rc::weak_count(retired) > before);
        let old = Rc::downgrade(retired);
        drop(body);
        assert!(old.upgrade().is_none());
        drop(old);
        write_code(&engine.interp, second).unwrap();
        assert!(second.protos.iter().any(|p| &*p.name == "Box" && !p.shell));
    }

    #[test]
    fn text_leaves_reparse_without_invalidating_header_or_block_scopes() {
        let engine = crate::Engine::new();
        let body = crate::parser::parse_script_lazy(
            "function leaf(x) { let before = x; x++; return before + x; }
             function blocked(x) { { let y = x; return y; } }",
        ).unwrap();
        let [Stmt::FuncDecl(leaf), Stmt::FuncDecl(blocked)] = body.as_slice() else { panic!("two functions") };
        let old_body = Rc::downgrade(&leaf.body());
        let main = compile_with(&engine.interp, &body, false, false, None, 0).unwrap();
        assert!(leaf.parsed_body().is_none());
        assert!(old_body.upgrade().is_none());
        let nested = Rc::downgrade(&blocked.body());
        assert!(!blocked.release_body());
        for shell in &main.protos { write_code(&engine.interp, shell).unwrap(); }
        assert!(blocked.parsed_body().is_none());
        assert!(nested.upgrade().is_none());
        assert!(leaf.parsed_body().is_none());
        assert!(main.protos.iter().all(|p| !p.shell));
    }

    #[test]
    fn a_declined_script_releases_its_scan_pins() {
        let engine = crate::Engine::new();
        let body = crate::parser::parse_script_lazy("function read(s) { return eval(s); }").unwrap();
        let Stmt::FuncDecl(read) = &body[0] else { panic!("a function") };
        assert!(compile_with(&engine.interp, &body, false, false, None, 0).is_err());
        assert!(read.release_body());
    }

    #[test]
    fn lookahead_is_bounded_even_with_more_siblings() {
        let engine = crate::Engine::new();
        let body = crate::parser::parse_script_lazy(
            "function a() { return () => 1; } function b() { return 2; } function c() { return 3; }",
        ).unwrap();
        let main = compile_with(&engine.interp, &body, false, false, None, 1).unwrap();
        let count = main.protos.iter().filter(|p| {
            let later = p.data.ir.as_ref().unwrap().later.as_ref().unwrap();
            matches!(&*later.pending.borrow(), Pending::Ready(..))
        }).count();
        assert_eq!(count, usize::from(Queue::helps()));
        for shell in &main.protos { write_code(&engine.interp, shell).unwrap(); }
    }

    #[test]
    fn packed_positions_round_trip_at_line_boundaries() {
        for pos in [0, LINE - 1, LINE, LINE + 1, LINES * LINE - 1] {
            let (line, column) = position(pos);
            assert_eq!(offset(Position { line, column }), pos);
        }
    }

    /// A script that is declined still runs, but finds the variables of its functions by name: many times
    /// as slow, with the same output.
    #[test]
    fn functions_that_use_themselves_from_a_closure_are_written() {
        let programs = [
            "(() => { function f(v) { return v.map((x) => f(x)); } f([]); })()",
            "(() => { function f(v) { return v.map(f).map((x) => [x].map(() => f(x))); } return (o) => f(o); })()",
            "function outer() { const f = (v) => v.map((x) => f(x)); return f([]); }",
            "function outer() { const f = function named(v) { return v.map((x) => named(f(x))); }; return f([]); }",
            "function outer() { class A { go(v) { return f(v); } } function f(v) { return v.map((x) => f(x)); } return A; }",
            "function outer() { { function f(v) { return () => () => f(v); } f(1); } }",
            "function outer() { function* f(v) { yield* v.map((x) => f(x)); } async function g() { return () => g(); } }",
            "function outer() { let f = (v) => () => f(v); f = 1; return f; }",
        ];
        for program in programs {
            let engine = crate::Engine::new();
            let body = crate::parser::parse_script(program, false).unwrap_or_else(|_| panic!("{program} parses"));
            assert_eq!(super::compile(&engine.interp, &body, false, false, None).err(), None, "{program}");
        }
    }
}
