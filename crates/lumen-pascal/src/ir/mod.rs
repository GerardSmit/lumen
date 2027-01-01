//! A Pascal Script program written as Lumen IR. One walk over the syntax tree checks the types and
//! writes the operations.
//!
//! Global variables live in one list, `GLOBALS`, that references to them index. Procedures are
//! exported by name. The native route links the library functions a program calls as wrapper
//! functions over the shared intrinsics (see `library`); the bytecode route calls the host
//! functions of the runtime by the same names (see `target`).

mod call;
mod emit;
mod expr;
mod function;
mod library;
mod place;
mod scan;
mod stmt;
mod target;
mod types;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(feature = "aot-dynamic")]
use std::path::Path;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{DisplayStyle, NumberFormat, Rules};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::{UTF16, ZERO_BASED};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::bytecode::{Closure, Lang};
use lumen_vm::ir::{encode, FuncId, Function, Layout, LayoutId, Library, Module, Number, Type as IrType};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::ir::{Args, Binding, Const, Global};

use crate::ast::{Decl, Ident, Pos, Stmt, Unit};
use crate::env::Symbol;
use crate::error::CompileError;
use crate::runtime::{ProcInfo, Program};
use crate::source::Files;
use crate::types::{RecordType, Sig};
use crate::value::Value;

use self::function::{Func, Sym};
#[cfg(feature = "aot-dynamic")]
use self::library::{dependencies, exception_text, library_name, runtime_kinds, wrapper, Shape, LIBS};

pub(super) const GLOBALS: &str = "pas.globals";
use crate::extops::{EXCEPTION_GLOBAL as EXCEPTION, USER_BASE};
const KINDS: &str = "pas.kinds";
const TEXTS: &str = "pas.texts";
const JOINS: &str = "pas.joins";
const VARTYPES: &str = "pas.vartypes";
const OPEN: &str = "pas.opens";
const CLOSE: &str = "pas.closes";
pub(super) const CLASS: &str = "EPascal";
/// Before the name of a class of the host. A program without a host has no such global.
pub(super) const HOST_CLASS_PREFIX: &str = "pas.host.";
pub(super) const MAX_LITERAL: usize = 128;

pub(super) type C<T> = Result<T, CompileError>;

pub(super) fn fail<T>(pos: Pos, msg: impl Into<String>) -> C<T> {
    Err(CompileError::new(pos, msg))
}

pub(super) fn proc_name(slot: u32) -> String {
    format!("pas.p.{slot}")
}

/// The library key of member `member` of native module `module`.
pub(super) fn bound_key(module: &str, member: &str) -> String {
    format!("{module}:{member}")
}

/// The global that holds member `member` of native module `module`.
pub(super) fn bound_global(module: &str, member: &str) -> String {
    format!("{}{}", library::LIB_PREFIX, bound_key(module, member))
}

/// The compiler state of one program.
pub(super) struct Ir<'r> {
    rt: &'r mut crate::runtime::Runtime,
    /// The position of the code being written, for errors that have no node of their own.
    cur: Pos,
    /// The program's own names by lower-case name.
    syms: HashMap<String, Sym>,
    funcs: Vec<Func>,
    /// Script procedures by lower-case name: their name and signature.
    procs: HashMap<String, (Rc<str>, Rc<Sig>, u32)>,
    proc_pos: HashMap<String, Pos>,
    /// Procedures declared `forward` and not yet defined.
    forwards: HashMap<String, (Ident, Rc<Sig>, function::Slot)>,
    functions: BTreeMap<FuncId, Function>,
    next_func: FuncId,
    exports: Vec<(String, FuncId)>,
    layouts: Vec<Layout>,
    layout_ids: HashMap<*const RecordType, LayoutId>,
    /// The global variables of the script, with their types: they start with their defaults.
    script_vars: Vec<(u32, crate::types::TypeRef)>,
    /// Library functions the program calls.
    #[cfg(feature = "aot-dynamic")]
    standalone: bool,
    used: BTreeSet<usize>,
    /// Host functions without a standalone implementation.
    missing: BTreeSet<String>,
    /// The members of native modules the program names, with their modules.
    bound: Vec<(String, String)>,
    /// The host functions the program names, by the key of their library name.
    natives: BTreeMap<String, Value>,
}

/// Compile `source` as a standalone program of the dynamic tier.
#[cfg(feature = "aot-dynamic")]
pub fn compile_dynamic(compiler: &mut Compiler, source: &str, path: &str) -> Result<(), String> {
    let file = Path::new(path);
    let mut rt = crate::cli::file_runtime(file, lumen_os::access::Access::full());
    for (module, text) in compiler.native_signatures() {
        let host = <crate::bind::Pas as lumen_bind::Host>::NAME;
        let declared = lumen_bind::signature::Module::parse_named(module, text, host).map_err(|e| format!("{}: {e}", file.display()))?;
        crate::bind::declare_module(&mut rt, &declared);
    }
    let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let mut files = Files::default();
    let called: Vec<String> = compiler.requested_exports().map(str::to_string).collect();
    let module = compile_files(&mut rt, &name, source, &mut files, &called)
        .map_err(|e| files.locate(e))
        .map_err(|e| format!("{}{e}", file.display()))?;
    compiler.add_program(module)
}

#[cfg(feature = "aot-dynamic")]
fn compile_files(
    rt: &mut crate::runtime::Runtime, name: &str, src: &str, files: &mut Files, called: &[String],
) -> C<Module> {
    let main = crate::compile::parse_source(rt, src, 0, files)?;
    let mut units = Vec::new();
    crate::compile::load_units(rt, &main.uses, files, &mut HashSet::new(), &mut units)?;
    units.push(main);
    let mut ir = Ir::new(rt);
    ir.standalone = true;
    let main = ir.program(name, &units)?;
    // The exception and variant tables are private to the generated functions.
    // Native bindings and globals can also require work before the main block.
    let setup = !ir.rt.globals.is_empty() || !ir.bound.is_empty() || !ir.used.is_empty()
        || ir.functions.values().any(|f| f.code.iter().any(|i| matches!(i.op,
            lumen_vm::ir::Op::GetGlobal { .. } | lumen_vm::ir::Op::SetGlobal { .. })));
    let init = if setup { vec![ir.initializer()?, main] } else { vec![main] };
    ir.libraries()?;
    if !ir.missing.is_empty() {
        let names: Vec<_> = ir.missing.iter().cloned().collect();
        return fail(
            Pos::default(),
            format!("Pascal functions and host class members (TObject, TStringList) without a standalone implementation: {}", names.join(", ")),
        );
    }
    let mut exports = std::mem::take(&mut ir.exports);
    // The program itself names a procedure by its slot.
    for name in called {
        let Some((_, _, slot)) = ir.procs.get(&name.to_lowercase()) else { continue };
        let slot = proc_name(*slot);
        if let Some(&(_, id)) = exports.iter().find(|(n, _)| *n == slot) { exports.push((name.clone(), id)); }
    }
    let mut module = Module {
        rules: rules(),
        usual: Number::Int,
        init,
        exports,
        library: library_table(),
        layouts: std::mem::take(&mut ir.layouts),
        ..Module::default()
    };
    let functions = std::mem::take(&mut ir.functions);
    module.link(functions).map_err(|e| CompileError::new(Pos::default(), e))?;
    Ok(module)
}

/// Compile `src` to the bytecode of the interpreter. The program's variables and procedures live
/// in the global slots of `rt`, and the library functions it calls are the host functions of `rt`.
pub(crate) fn bytecode(rt: &mut crate::runtime::Runtime, name: &str, src: &str) -> Result<Program, CompileError> {
    bytecode_with_unit(rt, name, src).map(|(program, _)| program)
}

/// [`bytecode`], and the main unit it was compiled from.
pub(crate) fn bytecode_with_unit(rt: &mut crate::runtime::Runtime, name: &str, src: &str) -> Result<(Program, Unit), CompileError> {
    let mut files = Files::default();
    encoded(rt, name, src, &mut files).map_err(|e| files.locate(e))
}

fn encoded(rt: &mut crate::runtime::Runtime, name: &str, src: &str, files: &mut Files) -> C<(Program, Unit)> {
    let main = crate::compile::parse_source(rt, src, 0, files)?;
    let mut units = Vec::new();
    crate::compile::load_units(rt, &main.uses, files, &mut HashSet::new(), &mut units)?;
    units.push(main);
    let first_global = rt.globals.len() as u32;
    let program = link(rt, name, &units, first_global);
    if program.is_err() {
        rt.globals.truncate(first_global as usize);
    }
    program.map(|program| (program, units.pop().expect("main unit")))
}

fn link(rt: &mut crate::runtime::Runtime, name: &str, units: &[Unit], first_global: u32) -> C<Program> {
    let mut ir = Ir::new(rt);
    let main = ir.program(name, units)?;
    let mut natives = std::mem::take(&mut ir.natives);
    if let Some(Symbol::Proc(p)) = ir.rt.env.symbols.get(target::INTEGER_MAX) {
        natives.insert(target::INTEGER_MAX.to_string(), p.func.clone());
    }
    let procs = std::mem::take(&mut ir.procs);
    let vars = std::mem::take(&mut ir.script_vars);
    let mut module = Module {
        rules: rules(),
        usual: Number::Int,
        init: vec![main],
        exports: std::mem::take(&mut ir.exports),
        library: Library::default(),
        layouts: std::mem::take(&mut ir.layouts),
        ..Module::default()
    };
    let functions = std::mem::take(&mut ir.functions);
    let rt = ir.rt;
    let fail = |e: String| CompileError::new(Pos::default(), e);
    module.link(functions).map_err(fail)?;
    for f in &mut module.functions {
        for t in f.param_types.iter_mut().chain(std::iter::once(&mut f.result)) {
            if matches!(t, IrType::Float32) {
                *t = IrType::Num;
            }
        }
    }
    module.prepare().map_err(fail)?;
    let protos = encode::module(&mut module, &target::Bytecode::new(natives)).map_err(fail)?;
    let closure = |rt: &mut crate::runtime::Runtime, id: FuncId| -> C<Value> {
        let proto = protos.get(id).cloned().ok_or_else(|| fail("a function without bytecode".into()))?;
        Ok(rt.new_closure(Closure::new(proto, Box::default())))
    };
    for (slot, ty) in vars {
        rt.globals[slot as usize] = crate::compile::default_value(&ty);
    }
    for (export, id) in &module.exports {
        let Some(slot) = export.strip_prefix(target::PROC_PREFIX).and_then(|n| n.parse::<usize>().ok()) else { continue };
        let value = closure(rt, *id)?;
        rt.globals[slot] = value;
    }
    let main = closure(rt, module.init[0])?;
    let procs = procs.into_iter().map(|(key, (name, sig, slot))| (key, ProcInfo { name, sig, slot })).collect();
    Ok(Program { name: name.into(), procs, main, first_global, globals: rt.globals.len() as u32 - first_global, pairs: true })
}

fn rules() -> Rules {
    Rules::new(ZERO_BASED, UTF16, NumberFormat::Significant15)
        .with_display(DisplayStyle::Plain)
        .with(Rules::MISSING_THROWS)
        .with(Rules::ZERO_DIVISION_THROWS)
        .with(Rules::ADD_TEXT)
        .with(Rules::ADD_FORMATS)
        .with(Rules::TEXT_TO_NUMBER)
        .with(Rules::FALSY_ZERO)
        .with(Rules::LOOSE_EQUALITY)
        .with(Rules::STRUCTURAL_EQUALITY)
        .with(Rules::BOOL_IS_INT)
        .with(Rules::MATH_DOMAIN_ERRORS)
        .with(Rules::NIL_IS_EMPTY)
        .with(Rules::TITLE_BOOLEANS)
}

#[cfg(feature = "aot-dynamic")]
fn library_table() -> Library {
    Library {
        globals: vec![(CLASS.to_string(), Global::ErrorClass { base: None })],
        kinds: vec![(abi::ON_NULL, "Null".to_string())],
        errors: runtime_kinds().into_iter().map(|(code, _)| (code, CLASS.to_string())).collect(),
        ..Library::default()
    }
}

fn unit_labels(u: &Unit) -> Vec<Ident> {
    let mut out = Vec::new();
    for d in &u.decls {
        if let Decl::Label(names) = d {
            out.extend(names.iter().cloned());
        }
    }
    out
}

#[cfg(feature = "aot-dynamic")]
fn shape_table(shapes: &[(Const, Shape)], field: fn(&Shape) -> Const) -> Vec<(Const, Const)> {
    shapes.iter().map(|(kind, shape)| (kind.clone(), field(shape))).collect()
}

impl<'r> Ir<'r> {
    fn new(rt: &'r mut crate::runtime::Runtime) -> Self {
        Ir {
            rt,
            cur: Pos::default(),
            syms: HashMap::new(),
            funcs: Vec::new(),
            procs: HashMap::new(),
            proc_pos: HashMap::new(),
            forwards: HashMap::new(),
            functions: BTreeMap::new(),
            next_func: 0,
            exports: Vec::new(),
            layouts: Vec::new(),
            layout_ids: HashMap::new(),
            script_vars: Vec::new(),
            #[cfg(feature = "aot-dynamic")]
            standalone: false,
            used: BTreeSet::new(),
            missing: BTreeSet::new(),
            natives: BTreeMap::new(),
            bound: Vec::new(),
        }
    }

    fn program(&mut self, name: &str, units: &[Unit]) -> C<FuncId> {
        for u in units {
            self.decls(&u.decls)?;
        }
        if let Some((id, _, _)) = self.forwards.values().next() {
            return fail(id.pos, format!("Unsatisfied forward '{}'", id.name));
        }
        self.check_events()?;
        let end = units.last().map(|u| u.end).unwrap_or_default();
        let finals: Vec<(Vec<Ident>, &[Stmt])> =
            units.iter().filter(|u| !u.finalization.is_empty()).map(|u| (unit_labels(u), &u.finalization[..])).collect();
        if !finals.is_empty() {
            let id = self.block_func("finalization", &finals, end)?;
            let slot = self.rt.alloc_globals(1);
            self.exports.push((proc_name(slot), id));
            self.procs.insert("finalization".into(), ("finalization".into(), Rc::new(Sig::default()), slot));
        }
        let bodies: Vec<(Vec<Ident>, &[Stmt])> = units.iter().map(|u| (unit_labels(u), &u.main[..])).collect();
        self.block_func(name, &bodies, end)
    }

    fn check_events(&self) -> C<()> {
        for (key, (name, want)) in &self.rt.env.events {
            let Some((proc_name, sig, _)) = self.procs.get(key) else { continue };
            if !crate::types::same_sig(sig, want) {
                let pos = self.proc_pos.get(key).copied().unwrap_or_default();
                return fail(pos, format!("'{}' must be declared as: {}", proc_name, self.rt.env.sig_text(name, want)));
            }
        }
        Ok(())
    }

    /// A parameterless function that runs statement lists outside any procedure.
    fn block_func(&mut self, name: &str, bodies: &[(Vec<Ident>, &[Stmt])], end: Pos) -> C<FuncId> {
        self.funcs.push(Func::new(name, 0));
        for (labels, body) in bodies {
            self.declare_labels(labels);
            self.body(body)?;
        }
        self.finish_body(end)?;
        let (function, _) = self.finish_func(end)?;
        Ok(self.add_function(function))
    }

    /// The function that sets up the globals, before the main block.
    #[cfg(feature = "aot-dynamic")]
    fn initializer(&mut self) -> C<FuncId> {
        self.funcs.push(Func::new("pas.init", 0));
        self.at(Pos::default());
        let globals = self.rt.globals.len() as i64;
        let count = self.int(globals);
        let nil = self.konst(Const::Nil);
        let list = self.alloc();
        self.b().emit(lumen_vm::ir::Op::NewRepeated { dst: list, kind: abi::LIST, count, fill: nil });
        self.b().set_global(GLOBALS, list);
        let scripted: HashSet<u32> = self.script_vars.iter().map(|v| v.0).collect();
        for slot in 0..self.rt.globals.len() {
            if scripted.contains(&(slot as u32)) || matches!(self.rt.globals[slot], Value::Nil) {
                continue;
            }
            let value = self.rt.globals[slot].clone();
            let mark = self.mark();
            let r = self.alloc();
            self.load_value(&value, r)?;
            let key = self.int(slot as i64);
            self.b().emit(lumen_vm::ir::Op::SetIndex { on: list, key, src: r });
            self.release(mark);
        }
        for (slot, t) in self.script_vars.clone() {
            let mark = self.mark();
            let r = self.alloc();
            self.default_into(&t, r)?;
            let key = self.int(i64::from(slot));
            self.b().emit(lumen_vm::ir::Op::SetIndex { on: list, key, src: r });
            self.release(mark);
        }
        self.tables();
        self.bound_modules();
        self.b().constant(nil, Const::Nil);
        self.b().set_global(EXCEPTION, nil);
        self.b().ret(Args::none());
        let (function, _) = self.finish_func(Pos::default())?;
        Ok(self.add_function(function))
    }

    #[cfg(feature = "aot-dynamic")]
    fn tables(&mut self) {
        let kinds: Vec<(Const, Const)> = runtime_kinds()
            .into_iter()
            .map(|(code, kind)| (Const::Int(i64::from(code)), Const::Int(i64::from(kind))))
            .chain((0..=crate::ops::exc::CUSTOM_ERROR).map(|kind| (Const::Int(USER_BASE + i64::from(kind)), Const::Int(i64::from(kind)))))
            .collect();
        let b = self.b();
        emit::table(b, KINDS, kinds);
        let codes = [(0, 0), (1, 1), (3, 11), (4, 3), (5, 5), (16 + i64::from(abi::ON_TEXT), 0x102), (16 + i64::from(abi::ON_LIST), 0x200C)];
        emit::table(b, VARTYPES, codes.into_iter().map(|(tag, code)| (Const::Int(tag), Const::Int(code))).collect());
        let shapes: Vec<(Const, Shape)> =
            (0..=crate::ops::exc::CUSTOM_ERROR).map(|kind| (Const::Int(i64::from(kind)), exception_text(kind))).collect();
        emit::table(b, TEXTS, shape_table(&shapes, |s| Const::text(&s.prefix)));
        emit::table(b, OPEN, shape_table(&shapes, |s| Const::text(&s.open)));
        emit::table(b, CLOSE, shape_table(&shapes, |s| Const::text(&s.close)));
        emit::table(b, JOINS, shape_table(&shapes, |s| Const::Int(s.mode)));
    }

    /// Load the native modules the program calls into, and put each member it calls into the
    /// global its calls read. A module the runtime lacks raises.
    #[cfg(feature = "aot-dynamic")]
    fn bound_modules(&mut self) {
        const BINDING: Binding = Binding { host: <crate::bind::Pas as lumen_bind::Host>::NAME, records: abi::VALUE, camel: false, exact_doubles: false };
        let mut modules: Vec<String> = Vec::new();
        for (module, _) in &self.bound {
            if !modules.contains(module) {
                modules.push(module.clone());
            }
        }
        for module in modules {
            let mark = self.mark();
            let object = self.alloc();
            self.b().bound_module(object, &module, BINDING);
            let found = self.b().label();
            self.b().branch_nil(object, false, found);
            self.raise(crate::ops::exc::CANNOT_IMPORT, &module);
            self.b().bind(found);
            let members: Vec<String> = self.bound.iter().filter(|(m, _)| *m == module).map(|(_, member)| member.clone()).collect();
            for member in members {
                let f = self.alloc();
                self.b().get_field(f, object, Const::text(&member));
                self.b().set_global(bound_global(&module, &member).as_str(), f);
            }
            self.release(mark);
        }
    }

    /// The wrapper of every library function the program calls, and of those they call.
    #[cfg(feature = "aot-dynamic")]
    fn libraries(&mut self) -> C<()> {
        let mut queue: Vec<usize> = self.used.iter().copied().collect();
        let mut seen = BTreeSet::new();
        while let Some(index) = queue.pop() {
            if !seen.insert(index) {
                continue;
            }
            queue.extend(dependencies(LIBS[index].name).iter().filter_map(|dep| library::library(dep)));
            let function = wrapper(index).map_err(|e| CompileError::new(Pos::default(), e))?;
            let id = self.add_function(function);
            self.exports.push((library_name(index), id));
        }
        Ok(())
    }
}

