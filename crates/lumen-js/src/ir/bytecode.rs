//! Lumen IR written as the interpreter's bytecode: the entry that compiles one classic script, and
//! the [`Writes`] and [`Values`] that give the shared encoder what the interpreter needs.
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
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use lumen_os::parallel::Ahead;

use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::bytecode::{Closure, Op as B, Proto};
use lumen_vm::ir::encode::{self, Out, Placed, Values, Writes};
use lumen_vm::ir::{Arith, Compare, Const, FuncId, Function, Inst, Library, Module, Op, Position, Reg, Results, Rules, Spread};

use super::function::{Compiler, Numbers};
use super::runtime::{code, Native, INIT};
use super::scope::lexical_names;
use super::scope::{Facts, Node, Source};
use super::{rules, scan, Lowered, ModuleInfo, Program};
use crate::ast::{self, Expr, Stmt, NO_POS};
use crate::bytecode::shared::{extension as ext, Data, IrFunction, JsLang, Literal, Mark, Spelled, Template, FN_ARROW, FN_DERIVED, FN_PLAIN, FN_PRIMED, FN_STRICT, FN_SUSPENDS};
use crate::bytecode::{Chunk, IrFrame, IrRef};
use crate::interpreter::{collect_hoist_ops, hoisted_names, Abrupt, Interp};
use crate::value::Value;

/// Positions are byte offsets of the source. Lines of this fixed length give them back.
const LINE: u32 = 1 << 15;
const LINES: u32 = 1 << 12;

/// Whether the body starts with a `"use strict"` directive.
fn directive(body: &[Stmt]) -> bool {
    body.iter()
        .take_while(|s| matches!(s, Stmt::Expr(Expr::Str(_))))
        .any(|s| matches!(s, Stmt::Expr(Expr::Str(text)) if &**text == "use strict"))
}

/// A number for each compilation, so that the private names and hidden globals of two scripts differ.
fn next_id() -> u32 {
    thread_local! { static NEXT: Cell<u32> = const { Cell::new(0) }; }
    NEXT.with(|n| {
        let id = n.get();
        n.set(id.wrapping_add(1));
        id
    })
}

/// The names a script declares at its top level, which live in the global environment.
fn top_names(body: &[Stmt], strict: bool) -> Vec<String> {
    let mut names = hoisted_names(&collect_hoist_ops(body, strict, &[]));
    for (name, _) in lexical_names(body) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Compile the statements of a classic script, or the body of a module whose imports the
/// interpreter has linked, to the bytecode of its main function. The names the body declares at its
/// top live in the environment it runs in. Anything the target cannot write is an error, and the
/// caller keeps the old compiler for that body.
///
/// The chunk of `alone` starts without a closure, so its caller can give it one.
pub(crate) fn compile(
    i: &Interp, body: &[Stmt], strict: bool, module: bool, alone: Option<&Rc<ast::Function>>,
) -> Result<(Rc<Proto<JsLang>>, BTreeSet<&'static str>), String> {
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
            lines: (0..LINES).map(|k| k * LINE).collect(),
            len: LINES * LINE - 1,
            declared: true,
        }],
        // Values made elsewhere can be integers of any size.
        big: true,
        paths: vec!["<script>".into()],
    };
    let (facts, errors) = scan(&lowered, strict);
    if let Some((_, _, message)) = errors.first() {
        return Err(message.clone());
    }
    if !facts.texts.is_empty() || !facts.evaluated.is_empty() {
        return Err("a script that runs text as code".into());
    }
    let debug = i.vm_shared.debug.attached();
    let front = Box::new(Front {
        waits: debug || facts.fixed || facts.functions() < FEW,
        program, facts, strict, id: next_id(), numbers: Numbers::default(), debug: AtomicBool::new(debug), count: AtomicUsize::new(0),
        pieces: Ahead::with_stack(lumen_common::stack::THREAD_STACK_SIZE, |piece: Piece| piece.done()),
    });
    let unit = Rc::new(Unit { front, empty: Chunk::for_ir(&IrFrame::default(), false) });
    let mut c = unit.front.compiler();
    c.completes = true;
    c.lazily = !debug && alone.is_none();
    let main = c.module("<script>", &lowered[0].body, strict, false)?;
    let open = alone.and_then(|f| c.sources.iter().find(|(_, s)| s.is(f)).map(|(&id, _)| id));
    unit.write(i, unit.front.compiled(c, main)?, open, None)
}

/// A program with fewer functions than this is compiled before a thread that helps is there.
const FEW: usize = 8;

/// The most functions that are compiled before anything calls them. Programs with more use few of them.
const MOST_AHEAD: usize = 4_000;

/// A program whose functions are written when something calls them.
struct Unit {
    front: Box<Front>,
    /// What stands for the chunk of a function that is not written.
    empty: Rc<Chunk>,
}

impl Drop for Unit {
    fn drop(&mut self) { self.front.pieces.end(); }
}

/// What compiles the functions of a program, each on the thread of the interpreter or on one that is
/// ahead of it.
struct Front {
    program: Program,
    facts: Facts,
    strict: bool,
    /// Tells its private names and hidden globals from those of other programs.
    id: u32,
    numbers: Numbers,
    debug: AtomicBool,
    /// Nothing is compiled before something calls it.
    waits: bool,
    /// The functions that were left.
    count: AtomicUsize,
    pieces: Ahead<Piece, Result<Compiled, String>>,
}

/// A function that nothing called yet.
struct Piece {
    front: *const Front,
    function: super::function::Later,
}

// SAFETY: [`Unit`] keeps `front` until no other thread has a piece. What a front holds does not change
// after the scan, but for the syntax tree, whose reference counts and cells have no lock. A thread that
// compiles a piece takes nothing from the tree but the body of its function and references to the
// functions declared in it, and has left both when the piece is done; no two pieces have one function.
// The thread of the interpreter reads the body of a function and what it declares only when its piece
// is done ([`Front::facts`] keeps every function, so it can let go of the rest of the tree at any time),
// and copies no body ([`ast::Function::without_body`]) because a program with a function that cannot be
// parsed again `waits`.
unsafe impl Send for Piece {}

impl Piece {
    fn done(self) -> Result<Compiled, String> {
        // SAFETY: see above.
        let front = unsafe { &*self.front };
        let mut c = front.compiler();
        c.lazily = !c.debug;
        let (maker, at) = c.resume(&self.function)?;
        let mut done = front.compiled(c, maker)?;
        done.at = at;
        Ok(done)
    }
}

/// Compiled functions, for any thread to make ready.
struct Part {
    functions: BTreeMap<FuncId, Function>,
    main: FuncId,
    arguments: BTreeMap<FuncId, Reg>,
    derived: BTreeSet<FuncId>,
    suspends: bool,
    strict: bool,
    /// [`Unit::id`].
    id: u32,
    /// The functions are typed each on its own.
    apart: bool,
}

/// Functions that miss only what the thread of the interpreter makes.
struct Made {
    drafts: encode::Drafts<JsLang>,
    writer: Writer,
    layouts: BTreeMap<FuncId, Layout>,
    /// The well-known symbols and the helpers it uses.
    symbols: BTreeSet<Vec<u8>>,
    helpers: BTreeSet<&'static str>,
}

// SAFETY: a `Writer` puts no values in the drafts, and what the two of them have a reference count of is
// theirs alone.
unsafe impl Send for Made {}

/// Functions between their compilation and their bytecode.
struct Compiled {
    made: Made,
    sources: BTreeMap<FuncId, Source>,
    later: BTreeMap<FuncId, Left>,
    /// The function that was left, whose closure the main function makes.
    at: FuncId,
}

// SAFETY: a function of the source that is not part of the program belongs to `sources` alone.
unsafe impl Send for Compiled {}

/// A function that was left.
#[derive(Clone, Copy)]
struct Left {
    /// Its number in [`Front::pieces`].
    piece: usize,
    node: Node,
    derived: bool,
}

/// A function that nothing called yet.
#[derive(Clone)]
pub(crate) struct Later {
    unit: Rc<Unit>,
    left: Left,
}

impl Later {
    fn write(&self, i: &Interp, shown: Rc<ast::Function>) -> Result<(Proto<JsLang>, BTreeSet<&'static str>), String> {
        let front = &self.unit.front;
        front.debug.store(i.vm_shared.debug.attached(), Ordering::Relaxed);
        let compiled = front.pieces.take(self.left.piece).ok_or("a function that is written already")??;
        let at = compiled.at;
        let (maker, helpers) = self.unit.write(i, compiled, None, Some((at, shown)))?;
        front.facts.release(self.left.node);
        let made = Rc::into_inner(maker).and_then(|maker| maker.protos.into_vec().into_iter().next()).and_then(Rc::into_inner);
        Ok((made.ok_or("a function without its closure")?, helpers))
    }
}

/// Write the code of `shell`, which nothing ran yet.
#[cold]
#[inline(never)]
pub(crate) fn write(i: &mut Interp, shell: &Rc<Proto<JsLang>>) -> Result<(), Abrupt> {
    let Some((later, shown)) = shell.data.ir.as_ref().and_then(|ir| Some((ir.later.clone()?, ir.func.clone()))) else { return Ok(()) };
    let written = later.write(i, shown);
    let (proto, helpers) = written.map_err(|why| i.throw("Error", &format!("cannot compile {}: {why}", shell.name)))?;
    install(i, &helpers).map_err(Abrupt::Throw)?;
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

impl Front {
    fn compiler(&self) -> Compiler<'_> {
        let mut c = Compiler::new(&self.program, &self.facts, &self.numbers);
        c.debug = self.debug.load(Ordering::Relaxed);
        c
    }

    /// What `c` compiled, with the function `main`. Other threads go on with what it left.
    fn compiled(&self, c: Compiler<'_>, main: FuncId) -> Result<Compiled, String> {
        let later = c.later.into_iter().map(|(id, function)| {
            let (node, derived) = (function.function, function.derived());
            let piece = Piece { front: self, function };
            let ahead = !self.waits && self.count.fetch_add(1, Ordering::Relaxed) < MOST_AHEAD;
            let piece = if ahead { self.pieces.add(piece) } else { self.pieces.keep(piece) };
            (id, Left { piece, node, derived })
        });
        let later = later.collect();
        let made = make(Part {
            functions: c.functions, main, arguments: c.arguments, derived: c.derived, suspends: c.suspends, strict: self.strict, id: self.id, apart: c.lazily,
        })?;
        Ok(Compiled { made, sources: c.sources, later, at: main })
    }
}

impl Unit {
    /// The bytecode of the main function of `compiled`, and the helpers it calls. The chunk of `open`
    /// starts without a closure. `shown` is a function that function objects have already.
    fn write(
        self: &Rc<Self>, i: &Interp, compiled: Compiled, open: Option<FuncId>, shown: Option<(FuncId, Rc<ast::Function>)>,
    ) -> Result<(Rc<Proto<JsLang>>, BTreeSet<&'static str>), String> {
        let Compiled { made, sources, later, .. } = compiled;
        let Made { mut drafts, writer, layouts, symbols, helpers } = made;
        let symbol = |name: Vec<u8>| {
            let key = std::str::from_utf8(&name).ok().and_then(|n| n.strip_prefix("Symbol."));
            let symbol = key.and_then(|k| crate::builtins::well_known_key(i, k)).and_then(|k| i.sym_from_key(&k));
            Ok((name, symbol.ok_or("a symbol that is not well known")?))
        };
        let symbols = symbols.into_iter().map(symbol).collect::<Result<_, String>>()?;
        let target = Bytecode { i, writer, unit: self, sources, layouts, symbols, open, later, shown };
        let protos: Vec<Rc<Proto<JsLang>>> = drafts.finish(&target)?;
        let main = protos.get(drafts.module.init[0]).cloned().ok_or("a script without a main function")?;
        Ok((main, helpers))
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
    let (mut layouts, mut symbols, mut helpers) = (BTreeMap::new(), BTreeSet::new(), BTreeSet::new());
    for f in module.functions.iter_mut().filter(|f| !f.traits.elsewhere) {
        layouts.insert(f.origin, lay_out(f, part.arguments.get(&f.origin).copied(), &part.derived)?);
        for inst in &f.code {
            match &inst.op {
                Op::GetGlobal { name: Const::Text(name), .. } if name.starts_with(b"__") => {
                    helpers.extend(super::library::HELPERS.iter().map(|&(h, _)| h).filter(|h| h.as_bytes() == name.as_slice()));
                }
                Op::Const { value: Const::Symbol(name), .. } => {
                    symbols.insert(name.clone());
                }
                _ => {}
            }
        }
    }
    let writer = Writer { id: part.id, refs: RefCell::default() };
    let mut drafts = encode::Drafts::new(module, &writer, part.apart);
    for f in &mut drafts.module.functions {
        (f.code, f.locals) = (Vec::new(), Vec::new());
    }
    Ok(Made { drafts, writer, layouts, symbols, helpers })
}

/// The interpreter's `Eq` is `===`; `==` and SameValue are instructions of their own.
fn compares(op: Compare) -> bool { !matches!(op, Compare::Eq | Compare::Ne | Compare::Same | Compare::Strict) }

/// Defines the helpers the script calls that the global object does not have yet, from the parts of
/// the library that define them.
fn install(i: &mut Interp, helpers: &BTreeSet<&'static str>) -> Result<(), Value> {
    let global = i.global_this_value();
    let mut parts: Vec<&str> = Vec::new();
    for name in helpers {
        if !matches!(i.get_member(&global, name).map_err(crate::interpreter::abrupt_value)?, Value::Undefined) { continue; }
        let Some(&(_, trigger)) = super::library::HELPERS.iter().find(|(h, _)| h == name) else { continue };
        if !parts.contains(&trigger) { parts.push(trigger); }
    }
    let env = i.global_env.clone();
    for trigger in parts {
        let Some(code) = super::library::part(trigger) else { continue };
        let code = format!("(function (__host) {{\n{code}\n}})({{ globals: function () {{ return globalThis; }} }});");
        i.perform_eval(&code, &env, false).map_err(crate::interpreter::abrupt_value)?;
    }
    Ok(())
}

/// Run a classic script through Lumen IR. None when the target cannot write it: the caller keeps the
/// old compiler for it. `LUMEN_IR_LOG` says why.
pub(crate) fn run_script(i: &mut Interp, body: &[Stmt]) -> Option<Result<Value, Value>> {
    let proto = prepare(i, body, false)?;
    let proto = match proto {
        Ok(proto) => proto,
        Err(e) => return Some(Err(e)),
    };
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
    let proto = match prepare(i, body, true)? {
        Ok(proto) => proto,
        Err(e) => return Some(Err(e)),
    };
    let closure = adopt(i, proto);
    Some(match crate::bytecode::shared::run_main(i, &closure, env, Value::Undefined) {
        Ok(_) => Ok(()),
        Err(Abrupt::Throw(e)) => Err(e),
        Err(_) => Ok(()),
    })
}

/// The chunk of a function the tree-walker made, from source text run as code or in a program the
/// bytecode route declined, written through Lumen IR. Its free names resolve through the
/// environment it runs in. None for a function only the tree-walker runs: an arrow or a method,
/// whose `this` and home object come from around it, or a body the target cannot write.
pub(crate) fn compile_function(i: &Interp, func: &Rc<ast::Function>) -> Option<Rc<Chunk>> {
    // Lumen IR keeps no activations that the legacy `f.arguments` and `f.caller` could read.
    let reflected = !func.is_strict && crate::bytecode::reflect::enabled();
    if func.is_arrow || func.is_method || reflected || func.ensure_body().is_err() {
        return None;
    }
    let body = [Stmt::Expr(Expr::Func(func.clone()))];
    let (main, helpers) = match compile(i, &body, func.is_strict, false, Some(func)) {
        Ok(done) => done,
        Err(why) => {
            if std::env::var_os("LUMEN_IR_LOG").is_some() {
                eprintln!("[ir] the bytecode route declined a function: {why}");
            }
            return None;
        }
    };
    let proto = main.protos.first()?.clone();
    if !helpers.is_empty() || proto.nupvals != 0 {
        return None;
    }
    let chunk = proto.data.ir.as_ref()?.chunk.clone();
    chunk.close(Closure::new(proto, Box::new([])));
    Some(chunk)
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

/// The main function of a body with the helpers it calls installed. None when the target cannot
/// write it.
fn prepare(i: &mut Interp, body: &[Stmt], module: bool) -> Option<Result<Rc<Proto<JsLang>>, Value>> {
    match compile(i, body, i.strict, module, None) {
        Ok((proto, helpers)) => Some(install(i, &helpers).map(|()| proto)),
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
fn lay_out(f: &mut Function, arguments: Option<Reg>, derived: &BTreeSet<FuncId>) -> Result<Layout, String> {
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
    literals: Vec<Const>,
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

/// What writes the operations of the interpreter, and what they refer to by number.
struct Writer {
    /// [`Unit::id`].
    id: u32,
    refs: RefCell<BTreeMap<FuncId, Refs>>,
}

/// The values of what a [`Writer`] wrote.
struct Bytecode<'a> {
    i: &'a Interp,
    writer: Writer,
    unit: &'a Rc<Unit>,
    sources: BTreeMap<FuncId, Source>,
    layouts: BTreeMap<FuncId, Layout>,
    /// The well-known symbols the module names, from the interpreter that runs it.
    symbols: BTreeMap<Vec<u8>, Value>,
    /// The function whose chunk starts without a closure.
    open: Option<FuncId>,
    /// The functions that are compiled when something calls them.
    later: BTreeMap<FuncId, Left>,
    /// A function that function objects have already.
    shown: Option<(FuncId, Rc<ast::Function>)>,
}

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

impl Writer {
    /// The property key a text of the frontend spells: its constructor and private names become keys
    /// of the interpreter that no script can write.
    fn key<'t>(&self, text: &'t str) -> Cow<'t, str> {
        let Some(hidden) = text.strip_prefix('\0') else { return text.into() };
        if hidden == "init" {
            return INIT.into();
        }
        match hidden.split_once('\u{1}') {
            Some((name, serial)) => format!("#{}\u{1}{}.{serial}", name.trim_start_matches('#'), self.id).into(),
            None => text.into(),
        }
    }

    fn text<'t>(&self, c: &'t Const) -> Option<Cow<'t, str>> {
        let Const::Text(t) = c else { return None };
        Some(match std::str::from_utf8(t) {
            Ok(t) => self.key(t),
            Err(_) => self.key(&String::from_utf8_lossy(t)).into_owned().into(),
        })
    }

    /// The key of a global that the frontend keeps for itself (its name starts with `%`).
    fn hidden(&self, name: &str) -> String {
        format!("#{name}\u{1}{}", self.id)
    }

    /// The constant of a field name: its number among the names of the function.
    fn field(&self, function: &Function, name: &Const, out: &mut Out<'_, JsLang>) -> Result<u32, String> {
        let Some(text) = self.text(name) else { return out.constant(name) };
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

    /// The aux word of an object literal with these keys.
    fn template(&self, function: &Function, keys: Vec<Rc<str>>) -> u32 {
        let mut all = self.refs.borrow_mut();
        let templates = &mut all.entry(function.origin).or_default().templates;
        templates.push(Template { keys: keys.into_boxed_slice(), props: OnceCell::new() });
        templates.len() as u32 - 1
    }

    /// The aux word of a container of constants.
    fn literal(&self, function: &Function, value: &Const) -> Result<u32, String> {
        if !matches!(value, Const::Spelled(_)) && !holds(value) { return Err("a constant the interpreter has no value for".into()); }
        let mut all = self.refs.borrow_mut();
        let literals = &mut all.entry(function.origin).or_default().literals;
        literals.push(value.clone());
        Ok(literals.len() as u32 - 1)
    }

    fn mark(&self, function: &Function, at: usize, after: usize, mark: Mark) {
        self.refs.borrow_mut().entry(function.origin).or_default().marks.insert(at, (after, mark));
    }
}

/// Whether an `Op::Literal` can have it.
fn holds(value: &Const) -> bool {
    match value {
        Const::List(items) => items.iter().all(holds),
        Const::Map(pairs) => pairs.iter().all(|(k, v)| holds(k) && holds(v)),
        Const::Nil | Const::Null | Const::Hole | Const::Bool(_) | Const::Num(_) | Const::Int(_) | Const::Int32(_) | Const::Float32(_)
        | Const::Text(_) | Const::Big { .. } => true,
        _ => false,
    }
}

impl Bytecode<'_> {
    fn literal(&self, value: &Const) -> Literal {
        match value {
            Const::Spelled(text) => Literal::Spelled(Box::new(Spelled { text: text.clone(), again: Cell::new(false), made: OnceCell::new() })),
            value => super::runtime::made(&|c| self.constant(c), value, &mut HashMap::new()).expect("a constant that has a value"),
        }
    }

    /// The function of the source that function objects of `f` have, without its chunk.
    fn shown(&self, f: &Function, strict: bool) -> Rc<ast::Function> {
        if let Some((_, shown)) = self.shown.as_ref().filter(|(id, _)| *id == f.origin) {
            return shown.clone();
        }
        let written = self.sources.get(&f.origin).and_then(|source| self.unit.front.facts.shown(source));
        Rc::new(written.unwrap_or_else(|| ast::Function::synthetic(Some(f.name.clone()), Vec::new(), strict, true)))
    }
}

impl Values<JsLang> for Bytecode<'_> {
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
            Const::Text(_) => match self.writer.text(value).unwrap_or_default() {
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
            Const::Symbol(name) => self.symbols.get(name).cloned().ok_or("a symbol that is not well known")?,
            _ => return Err("a constant the interpreter has no value for".into()),
        })
    }

    fn later(&self, module: &Module, function: FuncId) -> Option<Data> {
        let f = &module.functions[function];
        let left = *self.later.get(&f.origin)?;
        let func = self.shown(f, true);
        let mut flags = 0;
        if func.is_strict {
            flags |= FN_STRICT;
        }
        if func.is_arrow {
            flags |= FN_ARROW;
        }
        if left.derived {
            flags |= FN_DERIVED;
        }
        if func.is_generator || func.is_async {
            flags |= FN_SUSPENDS;
        }
        let ir = IrFunction {
            func, chunk: self.unit.empty.clone(), cleanup: Box::default(), templates: Box::default(), literals: Box::default(),
            later: Some(Later { unit: self.unit.clone(), left }),
        };
        Some(Data::later(ir, flags))
    }

    fn data(&self, module: &Module, function: FuncId, placed: &Placed) -> Data {
        let f = &module.functions[function];
        let mut refs = self.writer.refs.borrow_mut().remove(&f.origin).unwrap_or_default();
        let templates = std::mem::take(&mut refs.templates).into_boxed_slice();
        let literals = refs.literals.iter().map(|value| self.literal(value)).collect();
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
        let chunk = Chunk::for_ir(&frame, self.open == Some(f.origin));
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
        Data::ir(IrFunction { func, chunk, cleanup: cleanup.into_boxed_slice(), templates, literals, later: None }, flags, calls, marks)
    }
}

impl Writes<JsLang> for Writer {
    fn steps(&self) -> bool {
        true
    }

    fn small(&self, value: &Const) -> Option<i16> {
        let Const::Num(n) = value else { return None };
        let small = *n as i16;
        (f64::from(small).to_bits() == n.to_bits()).then_some(small)
    }

    fn compares(&self, op: Compare) -> bool {
        compares(op)
    }

    fn takes(&self, f: &Function, op: &Op) -> bool {
        match op {
            Op::GetField { .. } | Op::SetField { .. } | Op::DefineField { .. } | Op::GetGlobal { .. } | Op::SetGlobal { .. } | Op::Increment { .. } | Op::Yield { .. } => true,
            Op::Return { .. } => f.traits.generator && f.traits.asynchronous,
            _ => false,
        }
    }

    fn operation(&self, function: &Function, op: &Op, out: &mut Out<'_, JsLang>) -> Result<bool, String> {
        let at = out.origin();
        let suspends_async = function.traits.asynchronous;
        match op {
            Op::GetField { dst, on, name, .. } => {
                let k = self.field(function, name, out)?;
                out.keyed(B::GetField, byte(*dst)?, byte(*on)?, k);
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
                if text.starts_with('%') {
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
            Op::New { dst, kind: abi::OBJECT, items } if items.is_empty() => put(out, code::NEW_OBJECT, (byte(*dst)?, 0, 0), 0),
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
                put(out, code::NEW_LITERAL, (byte(*dst)?, 0, 0), k);
            }
            Op::NewSized { dst, kind: abi::LIST, .. } => put(out, code::NEW_LIST, (byte(*dst)?, 0, 0), 0),
            Op::NewSized { dst, kind: abi::OBJECT, keys, .. } => put(out, code::NEW_OBJECT, (byte(*dst)?, 0, 0), *keys),
            Op::NewCopy { dst, kind: abi::OBJECT, from, room } => put(out, code::NEW_COPY, (byte(*dst)?, byte(*from)?, 0), *room),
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
                put(out, code::NATIVE, (byte(*dst)?, first(args)?, size(args.len())?), native as u32);
                if matches!(native, Native::ApplyWithReceiver) {
                    self.site(function, at, false, 0);
                }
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
                out.abc(B::Call, byte(*callee)?, b, c);
                self.site(function, at, false, 0);
            }
            Op::TailCall { callee, receiver: Some(receiver), args } => {
                if *receiver + 1 != *callee {
                    return Err("the receiver of a call is not below its callee".into());
                }
                if !behind(*callee, &args.regs) {
                    return Err("the arguments of a call are not behind its callee".into());
                }
                let (a, b) = (byte(*callee)?, if args.open { 0 } else { count(args.regs.len())? });
                out.abc(B::TailCall, a, b, 0);
                self.site(function, at, false, 0);
                // Where the frame stays, the call returns here.
                out.abc(B::Return, a, 2, 0);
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
            Op::Iterate { dst, src, .. } => put(out, code::ITERATE, (byte(*dst)?, byte(*src)?, 0), 0),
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
            Op::Await { dst, src } => put(out, code::AWAIT, (byte(*dst)?, byte(*src)?, 0), 0),
            Op::Delegate { dst, src } => {
                if suspends_async {
                    return Err("yield* in an asynchronous generator".into());
                }
                let t = out.temp()?;
                put(out, code::ITERATE, (t, byte(*src)?, 1), 0);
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
                    Some(&v) if suspends_async => put(out, code::AWAIT, (t, byte(v)?, 0), 0),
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
            Op::Return { values } => {
                if values.open || values.regs.len() > 1 {
                    return Err("a return of several values".into());
                }
                match values.regs.first() {
                    Some(&v) => {
                        let t = out.temp()?;
                        put(out, code::AWAIT, (t, byte(v)?, 0), 0);
                        out.abc(B::Return, t, 2, 0);
                    }
                    None => {
                        out.abc(B::Return, 0, 1, 0);
                    }
                }
            }
            Op::Reached => {}
            _ => return Ok(false),
        }
        Ok(true)
    }
}
