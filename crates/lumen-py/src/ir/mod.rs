//! Python's syntax tree written as Lumen IR. Every function of a source becomes one IR function:
//! the symbol table says where each name lives (a register, a cell shared with closures, a
//! capture of an enclosing function, or a global), and the tree is walked once. Native compilation
//! never produces bytecode.

mod class;
mod comprehension;
mod expr;
mod function;
#[cfg(feature = "aot-dynamic")]
mod library;
pub(crate) mod natives;
mod pattern;
pub(crate) mod reach;
mod stmt;
pub(crate) mod target;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{DisplayStyle, NumberFormat, Rules};
use lumen_vm::aot_abi::{CODE_POINTS, FROM_END};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::ir::{Const, Function, FuncId, Library as IrLibrary, Module as Program, Number};

use crate::ast::{self, FunctionDef, Stmt, StmtKind};
#[cfg(feature = "aot-dynamic")]
use crate::import::dynamic::{self, Library};
use crate::object::{Kind, SharedNames, Value};
use crate::symtable::{self, SymTable};
use crate::vm::Interp;
use function::Fx;

/// A problem in the source: its line and what is wrong.
#[derive(Debug)]
pub(crate) struct Failure {
    pub line: u32,
    pub msg: String,
}

pub(crate) type R<T> = Result<T, Failure>;

pub(crate) fn fail<T>(line: u32, msg: impl Into<String>) -> R<T> {
    Err(Failure { line, msg: msg.into() })
}

/// A parsed source with its scopes. `module` is the library module it is, when it is one.
pub(crate) struct Source {
    pub tree: Rc<ast::Module>,
    pub scopes: SymTable,
    pub module: Option<String>,
    pub file: String,
}

impl Source {
    /// The tree is held in an `Rc` before its scopes are built, since the scopes name its nodes by
    /// address.
    pub fn new(tree: ast::Module, module: Option<String>, file: &str) -> R<Self> {
        let tree = Rc::new(tree);
        let scopes = symtable::build(&tree).map_err(|e| Failure { line: e.line, msg: e.msg })?;
        Ok(Self { tree, scopes, module, file: file.to_owned() })
    }
}

/// Which name-dependent services the program needs.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Flags {
    #[cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]
    pub reflecting: bool,
    pub docs: bool,
    pub qualnames: bool,
    pub formats: bool,
}

/// The functions of the program being written.
#[derive(Default)]
pub(crate) struct Cx {
    functions: BTreeMap<FuncId, Function>,
    next: FuncId,
    /// Functions that reachability left out, by the address of their definition.
    pub stubs: BTreeSet<usize>,
    /// Placeholder functions that stand for a module body, by the address of their definition.
    pub bodies: BTreeMap<usize, FuncId>,
    /// The attributes assigned through `self` in each class being written, innermost last.
    pub class_attrs: Vec<BTreeSet<Rc<str>>>,
    /// The library modules of the program and the package each belongs to.
    pub packages: BTreeMap<String, String>,
    pub unavailable: BTreeMap<String, String>,
    /// The native modules the embedder registers, see [`Compiler::native`].
    pub natives: BTreeSet<String>,
    pub flags: Flags,
    pub suspends: bool,
    /// What the interpreter keeps of each function, by the number the function was defined under.
    pub infos: BTreeMap<FuncId, UnitInfo>,
    /// The data of the function finished last, until it is defined.
    pub pending: Option<UnitInfo>,
    /// Whether the interpreter itself binds arguments, imports and provides the built-ins.
    pub interp: bool,
    /// `compile(..., 'single')`: expression statements of the module go to `sys.displayhook`.
    pub displays: bool,
}

impl Cx {
    /// A new id for a function that is defined later.
    pub fn reserve(&mut self) -> FuncId {
        self.next += 1;
        self.next - 1
    }

    pub fn define(&mut self, id: FuncId, f: Function) {
        if let Some(info) = self.pending.take() {
            self.infos.insert(id, info);
        }
        self.suspends |= f.traits.generator || f.traits.asynchronous;
        self.functions.insert(id, f);
    }

    pub fn add(&mut self, f: Function) -> FuncId {
        let id = self.reserve();
        self.define(id, f);
        id
    }

    pub fn take(&mut self) -> BTreeMap<FuncId, Function> {
        std::mem::take(&mut self.functions)
    }
}

/// The address of a function definition: how the symbol table and reachability name it.
pub(crate) fn def_key(f: &FunctionDef) -> usize {
    f as *const FunctionDef as usize
}

#[cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]
pub(crate) fn parse(it: &Interp, text: &str, file: &str) -> Result<ast::Module, String> {
    crate::limits::with_literal_digit_limit(it.int_max_str_digits, || crate::parser::parse(text, file))
        .map_err(|e| format!("{file}:{}: {}", e.line, e.msg))
}

/// The message of a failure in `file`.
pub(crate) fn report(file: &str, f: Failure) -> String {
    format!("{file}:{}: {}", f.line, f.msg)
}

/// Calls `f` for each function definition in `body`, nested ones included.
#[cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]
pub(crate) fn each_def<'a>(body: &'a [Stmt], f: &mut dyn FnMut(&'a FunctionDef)) {
    for s in body {
        match &s.kind {
            StmtKind::FunctionDef(d) => {
                f(d);
                each_def(&d.body, f);
            }
            StmtKind::ClassDef(c) => each_def(&c.body, f),
            StmtKind::If { body, orelse, .. } | StmtKind::While { body, orelse, .. } | StmtKind::For { body, orelse, .. } => {
                each_def(body, f);
                each_def(orelse, f);
            }
            StmtKind::With { body, .. } => each_def(body, f),
            StmtKind::Try { body, handlers, orelse, finalbody, .. } => {
                each_def(body, f);
                for h in handlers {
                    each_def(&h.body, f);
                }
                each_def(orelse, f);
                each_def(finalbody, f);
            }
            StmtKind::Match { cases, .. } => {
                for c in cases {
                    each_def(&c.body, f);
                }
            }
            _ => {}
        }
    }
}

/// The top-level placeholders `__body_*` of the prelude, by name.
#[cfg(feature = "aot-dynamic")]
fn placeholders(body: &[Stmt]) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    each_def(body, &mut |d| {
        if d.name.starts_with("__body_") {
            out.insert(d.name.to_string(), def_key(d));
        }
    });
    out
}

/// Writes the body of a module as the function that runs it.
fn module_function(cx: &mut Cx, source: &Source) -> R<Function> {
    let library = source.module.is_some();
    let mut unit = Fx::new(cx, source, 0, "<module>", 0, source.module.clone(), library);
    unit.prologue(&[], None, false, false)?;
    if unit.cx.interp {
        if let Some(doc) = crate::compile::docstring(&source.tree.body) {
            let d = unit.b.reg();
            unit.b.constant(d, Const::text(&doc));
            unit.name_store("__doc__", d)?;
        }
    }
    let entries = unit.annotations(&source.tree.body, true)?;
    if !entries.is_empty() {
        let ann = unit.annotate(symtable::body_annotate_key(&source.tree.body), &entries, 0)?;
        unit.name_store("__annotate__", ann)?;
    }
    unit.stmts(&source.tree.body)?;
    unit.finish()
}

/// The code of `compile(..., 'eval')`: it returns the value of `e`.
fn expression_function(cx: &mut Cx, source: &Source, e: &ast::Expr) -> R<Function> {
    let mut unit = Fx::new(cx, source, 0, "<module>", 0, source.module.clone(), false);
    unit.prologue(&[], None, false, false)?;
    let v = unit.expr(e)?;
    unit.b.ret(lumen_vm::ir::Args::one(v));
    unit.finish()
}

/// A module body that raises `why` when it runs.
#[cfg(feature = "aot-dynamic")]
fn stub_module(cx: &mut Cx, source: &Source, why: &str) -> R<Function> {
    let mut unit = Fx::new(cx, source, 0, "<module>", 0, source.module.clone(), true);
    unit.prologue(&[], None, false, false)?;
    unit.stub(why);
    unit.finish()
}

/// Translates a Python program for the dynamic tier and adds it to `compiler`.
#[cfg(feature = "aot-dynamic")]
pub(crate) fn compile(compiler: &mut Compiler, source: &str, path: &str) -> Result<(), String> {
    let mut it = Interp::new();
    let user = Source::new(parse(&it, source, path)?, None, path).map_err(|f| report(path, f))?;
    let mut reach = reach::Reach::default();
    reach.mention_attributes(dynamic::PRELUDE);
    let named = library::hooks().into_iter().map(|h| h.1).chain(library::kind_names().into_iter().map(|k| k.1));
    reach.protocols(named.map(str::to_owned));
    reach.program(&user.tree);

    let entries = vec![crate::platform::parent_dir(path), crate::frozen::FROZEN_DIR.to_owned()];
    let mut loaded = Library::default();
    loaded.discover(&mut it, &entries, &mut reach);
    let needs = std::mem::take(&mut reach.needs);

    let mut prelude = String::from(dynamic::PRELUDE);
    if needs.complex {
        prelude.push_str(dynamic::COMPLEX);
    }
    prelude.push('\n');
    prelude.push_str(&dynamic::builtin_parts(&needs.names));
    let mut shared = BTreeSet::new();
    for module in &loaded.natives {
        prelude.push('\n');
        let text = dynamic::module_source(module);
        if !shared.insert(text.as_ptr()) {
            continue;
        }
        prelude.push_str(text);
        if module == "re" {
            prelude.push_str(&dynamic::regex::table_source(&mut it, &needs.patterns, &needs.pattern_flags));
        }
    }
    prelude.push('\n');
    for (name, l) in &loaded.sources {
        prelude.push_str(&loaded.declare(name, l));
    }
    let atexit = loaded.natives.contains("atexit");
    if atexit {
        prelude.push_str("def __body_main():\n    pass\n");
    }
    let prelude_src = Source::new(parse(&it, &prelude, "<prelude>")?, None, "<prelude>").map_err(|f| report("<prelude>", f))?;
    let places = placeholders(&prelude_src.tree.body);

    let mut cx = Cx {
        stubs: reach.left_out().collect(),
        packages: loaded.sources.iter().map(|(n, l)| (n.clone(), l.package.clone())).collect(),
        unavailable: loaded.unavailable.clone(),
        natives: compiler.natives().map(str::to_owned).collect(),
        flags: Flags {
            reflecting: needs.reflecting,
            docs: needs.names.contains(".__doc__") || needs.reflecting,
            qualnames: needs.names.contains(".__qualname__") || needs.reflecting,
            formats: needs.reflecting || needs.names.contains(".__format__"),
        },
        ..Cx::default()
    };
    let first = cx.reserve();
    let mut module_ids = Vec::new();
    for name in loaded.sources.keys() {
        let key = format!("__body_{}", dynamic::ident(name));
        let Some(&addr) = places.get(&key) else {
            return Err(format!("the placeholder of module {name} was not found"));
        };
        let id = cx.reserve();
        cx.bodies.insert(addr, id);
        module_ids.push((name.clone(), id));
    }
    let user_id = cx.reserve();
    let entry = if atexit {
        let addr = *places.get("__body_main").ok_or("the placeholder of the program body was not found")?;
        cx.bodies.insert(addr, user_id);
        cx.reserve()
    } else {
        user_id
    };

    for (name, id) in module_ids {
        let l = &loaded.sources[&name];
        let f = match module_function(&mut cx, &l.source) {
            Ok(f) => f,
            Err(f) => {
                let why = format!("{name} cannot be compiled: {}", f.msg);
                stub_module(&mut cx, &l.source, &why).map_err(|f| report(&l.source.file, f))?
            }
        };
        cx.define(id, f);
    }
    let user_fn = module_function(&mut cx, &user).map_err(|f| report(path, f))?;
    cx.define(user_id, user_fn);
    if !cx.flags.reflecting && loaded.sources.is_empty() && loaded.natives.is_empty()
        && compiler.requested_exports().next().is_none() && !cx.suspends {
        if let Some(program) = library::without_prelude(&cx.functions, user_id) {
            return compiler.add_program(program);
        }
    }
    if atexit {
        let wrapper = Source::new(
            parse(&it, "try:\n    __body_main()\nfinally:\n    _atexit_run()\n", "<main>")?,
            None,
            "<main>",
        )
        .map_err(|f| report("<main>", f))?;
        let f = module_function(&mut cx, &wrapper).map_err(|f| report("<main>", f))?;
        cx.define(entry, f);
    }
    let prelude_fn = module_function(&mut cx, &prelude_src).map_err(|f| report("<prelude>", f))?;
    cx.define(first, prelude_fn);

    let mut program = Program {
        rules: rules(),
        usual: Number::Int,
        suspends: cx.suspends,
        library: ir_library(cx.flags.reflecting),
        init: vec![first, entry],
        ..Program::default()
    };
    program.link(cx.take())?;
    compiler.add_program(program)
}

/// The names the runtime gives to what it provides to Python programs.
#[cfg(feature = "aot-dynamic")]
fn ir_library(reflects: bool) -> IrLibrary {
    IrLibrary {
        globals: library::globals(),
        methods: library::methods().into_iter().map(|(k, n, f)| (k, n.to_string(), f)).collect(),
        properties: library::properties().into_iter().map(|(k, n, f)| (k, n.to_string(), f)).collect(),
        hooks: library::hooks().into_iter().map(|(h, n)| (h, n.to_string())).collect(),
        kinds: library::kind_names().into_iter().map(|(k, n)| (k, n.to_string())).collect(),
        errors: library::errors().into_iter().map(|(c, n)| (c, n.to_string())).collect(),
        messages: library::messages().into_iter().map(|(c, n)| (c, n.to_string())).collect(),
        views: Vec::new(),
        reflects,
        definitions: Vec::new(),
    }
}

/// The rules of every Python program: what operators and accesses do where languages differ.
pub(crate) fn rules() -> Rules {
    [
        Rules::FALSY_ZERO,
        Rules::FALSY_EMPTY_TEXT,
        Rules::FALSY_EMPTY_TABLE,
        Rules::MISSING_THROWS,
        Rules::NUMERIC_KEYS_UNIFY,
        Rules::ADD_TEXT,
        Rules::ADD_LISTS,
        Rules::MUL_REPEATS,
        Rules::TRUE_DIVISION,
        Rules::ZERO_DIVISION_THROWS,
        Rules::FLOOR_MOD,
        Rules::CHECKED_INTEGERS,
        Rules::PROMOTE_INTEGERS,
        Rules::NIL_MUTATORS,
        Rules::MUTATION_CHECK,
        Rules::CHECKED_ARITY,
        Rules::STRUCTURAL_EQUALITY,
        Rules::ITERATES_KEYS,
        Rules::BOOL_IS_INT,
        Rules::INTEGER_POWER,
        Rules::MATH_DOMAIN_ERRORS,
        Rules::LAZY_ASYNC,
        Rules::TITLE_BOOLEANS,
        Rules::BINDS_METHODS,
        Rules::PERCENT_FORMATS,
        Rules::SPLIT_WHITESPACE,
        Rules::FIELD_ROLES,
        Rules::COMPENSATED_SUM,
        Rules::HOLE_PARAMETERS,
        Rules::STRUCTURAL_KEYS,
        Rules::FROZEN_KEYS,
    ]
    .into_iter()
    .fold(Rules::new(FROM_END, CODE_POINTS, NumberFormat::Repr).with_display(DisplayStyle::Literal), Rules::with)
}

/// A constant of the module image, or None for a value with no standalone form.
pub(super) fn constant(v: &Value) -> Option<Const> {
    Some(match v {
        Value::Unbound | Value::None => Const::Nil,
        Value::Bool(b) => Const::Bool(*b),
        Value::Int(n) => Const::Int(*n),
        Value::Float(f) => Const::Num(*f),
        Value::Obj(o) => match &o.kind {
            Kind::Str(_) => Const::Text(v.as_str()?.as_bytes().to_vec()),
            Kind::Int(n) => {
                let (negative, words) = n.words();
                Const::Big { negative, magnitude: words.iter().flat_map(|w| w.to_le_bytes()).collect() }
            }
            Kind::Bytes(b) => Const::Bytes(b.clone()),
            Kind::Tuple(items) => Const::Tuple(items.iter().map(constant).collect::<Option<Vec<_>>>()?),
            Kind::FrozenSet(items) => Const::FrozenSet(items.borrow().iter().map(|e| constant(&e.key)).collect::<Option<_>>()?),
            _ => return None,
        },
        Value::NotImplemented | Value::Ellipsis => return None,
    })
}

/// What the interpreter keeps of a function beside its bytecode.
#[derive(Clone, Default)]
pub(crate) struct UnitInfo {
    pub name: Rc<str>,
    pub qualname: Rc<str>,
    pub filename: Rc<str>,
    pub first_line: u32,
    pub varnames: Vec<Rc<str>>,
    pub cellvars: Vec<Rc<str>>,
    pub freevars: Vec<Rc<str>>,
    pub argcount: u32,
    pub posonly: u32,
    pub kwonly: u32,
    pub flags: u32,
    pub doc: Option<Rc<str>>,
    /// The body of a module: its names live in the namespace it runs in, which `exec` can make
    /// another mapping than its globals.
    pub namespace: bool,
    /// The registers that hold what a block keeps while it runs (a loop's iterator, the exception
    /// an `except` clause handles and the one it replaced), outer blocks first. A move of the
    /// frame to another line checks them.
    pub held: Vec<(crate::jump::Slot, lumen_vm::ir::Reg)>,
}

/// Rewrites what the interpreter spells differently: `None` is the NULL constant there (NIL stands for
/// an unset value), and the ending kinds of a `finally` compare by value.
fn lower(functions: &mut BTreeMap<FuncId, Function>) {
    use lumen_vm::ir::{Compare, Op};
    for f in functions.values_mut() {
        for inst in &mut f.code {
            match &mut inst.op {
                Op::Const { value, .. } if *value == Const::Nil => *value = Const::Null,
                Op::BranchCompare { op, .. } | Op::Compare { op, .. } if matches!(op, Compare::Strict) => *op = Compare::Eq,
                _ => {}
            }
        }
    }
}

/// Writes one module as bytecode for the interpreter, which provides the built-ins and the import
/// machinery itself, and gives its code object.
/// Why a source has no bytecode: an error in the source that Python reports as a `SyntaxError`, or
/// something the frontend cannot write.
pub(crate) enum Refusal {
    Syntax(Failure),
    Other(String),
}

/// What a source is compiled as, as `compile`'s mode names it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Exec,
    /// One expression, whose value the code returns.
    Eval,
    /// Statements whose expression values are displayed.
    Single,
}

pub(crate) fn bytecode(tree: ast::Module, file: &str, mode: Mode, names: &SharedNames) -> Result<Rc<crate::bytecode::Code>, Refusal> {
    let source = Source::new(tree, None, file).map_err(Refusal::Syntax)?;
    write_bytecode(&source, file, mode, names).map_err(Refusal::Other)
}

fn write_bytecode(source: &Source, file: &str, mode: Mode, names: &SharedNames) -> Result<Rc<crate::bytecode::Code>, String> {
    let mut cx = Cx { interp: true, displays: mode == Mode::Single, flags: Flags { formats: true, ..Flags::default() }, ..Cx::default() };
    let main = cx.reserve();
    let body = match (mode, &source.tree.body[..]) {
        (Mode::Eval, [ast::Stmt { kind: StmtKind::Expr(e), .. }]) => expression_function(&mut cx, source, e),
        (Mode::Eval, _) => return Err("an expression to evaluate that is not one expression".into()),
        _ => module_function(&mut cx, source),
    }
    .map_err(|f| report(file, f))?;
    cx.define(main, body);
    let infos = std::mem::take(&mut cx.infos);
    let suspends = cx.suspends;
    let mut functions = cx.take();
    lower(&mut functions);
    let mut program = Program {
        rules: rules(),
        usual: Number::Int,
        suspends,
        library: IrLibrary::default(),
        init: vec![main],
        ..Program::default()
    };
    program.link(functions)?;
    program.check()?;
    let target = target::Bytecode::new(infos, names.clone());
    target::Unit::start(target, lumen_vm::ir::encode::Prepared::lazy(program))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_keep_their_kind() {
        assert!(constant(&Value::None) == Some(Const::Nil));
        assert!(constant(&Value::Int(7)) == Some(Const::Int(7)));
        assert!(constant(&Value::Bool(true)) == Some(Const::Bool(true)));
        assert!(constant(&Value::str("é")) == Some(Const::Text("é".as_bytes().to_vec())));
        assert!(constant(&Value::Ellipsis).is_none());
        assert!(constant(&Value::tuple(vec![Value::Int(1)])) == Some(Const::Tuple(vec![Const::Int(1)])));
        assert!(constant(&Value::tuple(vec![Value::Ellipsis])).is_none());
    }

    #[test]
    fn rules_use_python_policies() {
        let rules = rules();
        assert_eq!(rules.index(), FROM_END);
        assert_eq!(rules.units(), CODE_POINTS);
        assert_eq!(rules.format(), NumberFormat::Repr);
        assert!(rules.has(Rules::FLOOR_MOD) && rules.has(Rules::BOOL_IS_INT));
        assert!(!rules.has(Rules::FALSY_NAN));
    }
}
