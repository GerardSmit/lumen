//! The compiler: GDScript syntax trees to `lumen_vm` prototypes and class objects. It is also
//! the analyzer: it resolves names and types, reports Godot's analyzer errors and warnings, and
//! uses static types to skip run-time checks and to hint the JIT.
//!
//! Calling convention: register 0 of every function is `self` (the class for static
//! functions), parameters follow, and functions with defaults or a rest parameter get one more
//! hidden register holding the argument count (`Lang::bind_args` writes it). Upvalue 0 of every
//! closure is the class the function belongs to.

mod expr;
mod stmt;
mod usage;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lumen_vm::bytecode::{Builder, Closure, Fold, Label, Op};
use lumen_vm::heap::Gc;

use crate::ast::{self, Class as AstClass, Expr, ExprKind, Func, Member, TypeRef};
use crate::class::{class_ref, ClassObj, FieldInfo, MethodInfo, StaticVar};
use crate::lang::ext;
use crate::obj::{alloc, payload, GdFn, Obj, ObjKind};
use crate::parser::{self, Warning};
use crate::runtime::Runtime;
use crate::types::{self, TypeSpec};
use crate::value::{vt, Value};

pub type Line = u32;

/// What a prototype carries for the runtime: where it comes from (error positions) and the
/// types its checks refer to.
pub struct GdProto {
    /// The script path as errors show it (`runtime/errors/x.gd`).
    pub path: Rc<str>,
    /// The function name as errors show it (`B.return_int` for inner class `B`).
    pub func: Rc<str>,
    pub types: Vec<TypeSpec>,
    /// Declared parameters (without `self`).
    pub nuser: u32,
    pub required: u32,
    pub rest: bool,
    pub coroutine: bool,
    pub is_static: bool,
    pub ret: TypeSpec,
    /// Names for the debugger's locals (register, name).
    pub locals: Vec<(u8, Rc<str>)>,
    /// Where a run-time error lands (pc, register): the implicit `return null`, so the
    /// function returns null and its caller continues, as in Godot.
    pub catch: Option<(usize, u8)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    Parser,
    Analyzer,
}

/// Why a script did not load.
#[derive(Debug, Clone)]
pub struct LoadError {
    pub kind: ErrorKind,
    /// (line, message), sorted by line.
    pub errors: Vec<(Line, String)>,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (l, m) in &self.errors {
            writeln!(f, "line {l}: {m}")?;
        }
        Ok(())
    }
}

pub struct Loaded {
    pub class: Value,
    pub warnings: Vec<Warning>,
}

/// Compile (but do not cache) a script.
pub fn compile_script(rt: &mut Runtime, path: &str, src: &str) -> Result<Loaded, LoadError> {
    compile_with_class(rt, path, src).map(|(loaded, _)| loaded)
}

fn compile_with_class(rt: &mut Runtime, path: &str, src: &str) -> Result<(Loaded, Rc<AstClass>), LoadError> {
    let parsed = parser::parse(src).map_err(|e| LoadError { kind: ErrorKind::Parser, errors: vec![(e.line, e.msg)] })?;
    let mut c = Compiler::new(rt, path, parsed.ignored.clone());
    c.warnings = parsed.warnings.clone();
    if src.lines().all(|l| { let l = l.trim(); l.is_empty() || l.starts_with('#') }) {
        c.warn(1, "EMPTY_FILE", "Empty script file.".into());
    }
    let syntax = Rc::new(parsed.class);
    let class = c.compile_main(syntax.clone());
    if !c.errors.is_empty() {
        let mut errors = std::mem::take(&mut c.errors);
        errors.sort_by_key(|e| e.0);
        errors.dedup();
        return Err(LoadError { kind: ErrorKind::Analyzer, errors });
    }
    let mut warnings = c.finish_warnings();
    warnings.sort_by_key(|w| w.line);
    let class = class.expect("class without errors");
    Ok((Loaded { class: Value::Class(class), warnings }, syntax))
}

/// Load a script by path through the runtime's loader (cached).
pub fn load_script(rt: &mut Runtime, path: &str) -> Result<Value, LoadError> {
    let key: Rc<str> = normalize_path(path).into();
    if let Some(v) = rt.scripts.get(&key) {
        return Ok(v.clone());
    }
    load_uncached(rt, key).map(|(value, _)| value)
}

/// A fresh compilation can inspect the exact class that produced its methods.
pub(crate) fn load_uncached(rt: &mut Runtime, key: Rc<str>) -> Result<(Value, Rc<AstClass>), LoadError> {
    if rt.loading.contains(&key) {
        return Err(LoadError { kind: ErrorKind::Analyzer, errors: vec![(1, format!("Cyclic reference to \"{key}\"."))] });
    }
    let src = match rt.loader.as_mut().and_then(|l| l(&key)) {
        Some(s) => s,
        None => {
            return Err(LoadError { kind: ErrorKind::Analyzer, errors: vec![(1, format!("Could not load \"{key}\"."))] });
        }
    };
    rt.loading.push(key.clone());
    let r = compile_with_class(rt, &key, &src);
    rt.loading.retain(|p| *p != key);
    let (loaded, syntax) = r?;
    rt.scripts.insert(key, loaded.class.clone());
    if !rt.defer_static_init {
        run_static_init(rt, &loaded.class);
    }
    Ok((loaded.class, syntax))
}

/// `res://a/b.gd` and `a/b.gd` name the same script.
pub fn normalize_path(p: &str) -> String {
    let p = p.strip_prefix("res://").unwrap_or(p);
    let mut parts: Vec<&str> = Vec::new();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Run the static initializers of a script class and its inner classes (static variables,
/// then `_static_init`).
pub fn run_static_init(rt: &mut Runtime, class: &Value) {
    let Value::Class(g) = class else { return };
    // SAFETY: classes are not mutably borrowed once built.
    let (init, inner): (Option<Value>, Vec<Value>) = {
        let k = unsafe { class_ref(g) };
        let init = k.constants.get("@static_init").cloned();
        (init, k.inner.iter().map(|c| Value::Class(c.clone())).collect())
    };
    if let Some(f) = init {
        let _ = rt.call_fn(&f, std::slice::from_ref(class));
    }
    // Declaration order, except that a base initializes before the classes extending it.
    let depth = |v: &Value| {
        let Value::Class(c) = v else { return 0 };
        let mut n = 0;
        let mut b = unsafe { class_ref(c) }.base.clone();
        while let Some(x) = b {
            n += 1;
            b = unsafe { class_ref(&x) }.base.clone();
        }
        n
    };
    let mut inner = inner;
    inner.sort_by_key(depth);
    for c in inner {
        run_static_init(rt, &c);
    }
}

// ---- compiler state -----------------------------------------------------------------------------

#[derive(Clone)]
enum ConstState {
    Pending(Rc<Expr>, Option<TypeRef>, Line),
    Evaluating,
    Done(Value, TypeSpec),
    Failed,
}

/// A class being compiled.
struct ClassCtx {
    ast: Rc<AstClass>,
    obj: Gc<Obj>,
    outer: Option<usize>,
    /// The prefix of function names in errors (`""`, `"B."`).
    prefix: Rc<str>,
    consts: HashMap<Rc<str>, ConstState>,
    /// The type of each named enum (qualified name).
    enums: HashMap<Rc<str>, Rc<str>>,
    /// Member names of this class (for shadowing warnings and lookups).
    declared: HashMap<Rc<str>, Line>,
    /// Instance fields declared here with accessors (name → (setter fn, getter fn)).
    accessors: HashMap<Rc<str>, (Option<Rc<str>>, Option<Rc<str>>)>,
    based: bool,
    resolving: bool,
}

#[derive(Clone)]
struct Local {
    name: Rc<str>,
    reg: u8,
    ty: TypeSpec,
    constant: Option<Value>,
    is_const: bool,
    line: Line,
    used: bool,
    assigned: bool,
    /// Declared but not yet initialized (`var x = x` sees the outer `x`).
    pending: bool,
}

struct LoopCtx {
    breaks: Vec<Label>,
    continues: Vec<Label>,
    /// The pc `continue` jumps back to, when known before the body.
    cont: Option<usize>,
}

/// A function being compiled.
struct FnState {
    b: Builder<Runtime>,
    /// Registers below the locals: `self`, the parameters and the hidden argument count.
    nparams: u8,
    /// Registers below this hold temporaries that outlive statements (a `match` subject).
    pinned: u8,
    locals: Vec<Local>,
    scopes: Vec<usize>,
    top: u8,
    /// Upvalues: (name, capture kind, index in the enclosing function); index 0 is the class.
    upvals: Vec<(Rc<str>, u8, u8, TypeSpec)>,
    loops: Vec<LoopCtx>,
    is_static: bool,
    is_lambda: bool,
    name: Rc<str>,
    ret: TypeSpec,
    ret_void: bool,
    types: Vec<TypeSpec>,
    coroutine: bool,
    class: usize,
    /// Field accessor being compiled (bare uses of the field are raw).
    accessor_of: Option<Rc<str>>,
    debug_locals: Vec<(u8, Rc<str>)>,
    /// `true` inside a static variable initializer (calling instance methods is an error).
    static_init: bool,
    catch: Option<(usize, u8)>,
}

pub struct Compiler<'r> {
    rt: &'r mut Runtime,
    /// The binary expression being compiled is a compound assignment (`a += b`).
    assign_op: bool,
    /// The comparison being compiled is a condition: it branches (to `fused`) when false
    /// instead of producing a boolean.
    fuse_cmp: bool,
    fused: Option<Label>,
    path: Rc<str>,
    errors: Vec<(Line, String)>,
    warnings: Vec<Warning>,
    ignored: Vec<(String, u32, u32)>,
    classes: Vec<ClassCtx>,
    funcs: Vec<FnState>,
    /// The class whose members are being compiled.
    cur: usize,
    file_name: Rc<str>,
}

pub type CResult<T> = Result<T, ()>;

impl<'r> Compiler<'r> {
    fn new(rt: &'r mut Runtime, path: &str, ignored: Vec<(String, u32, u32)>) -> Self {
        let path = normalize_path(path);
        let file_name: Rc<str> = path.rsplit('/').next().unwrap_or(&path).into();
        Compiler {
            rt,
            assign_op: false,
            fuse_cmp: false,
            fused: None,
            path: path.into(),
            errors: Vec::new(),
            warnings: Vec::new(),
            ignored,
            classes: Vec::new(),
            funcs: Vec::new(),
            cur: 0,
            file_name,
        }
    }

    fn error(&mut self, line: Line, msg: impl Into<String>) {
        self.errors.push((line, msg.into()));
    }

    fn warn(&mut self, line: Line, code: &'static str, msg: String) {
        if self.ignored.iter().any(|(c, a, b)| c.eq_ignore_ascii_case(code) && line >= *a && line <= *b) {
            return;
        }
        self.warnings.push(Warning { line, code, msg });
    }

    fn finish_warnings(&mut self) -> Vec<Warning> {
        std::mem::take(&mut self.warnings)
    }

    // ---- classes ---------------------------------------------------------------------------------

    fn compile_main(&mut self, ast: Rc<AstClass>) -> Option<Gc<Obj>> {
        let name: Rc<str> = ast.name.clone().unwrap_or_else(|| self.file_name.clone());
        let id = self.declare_class(ast, name, None, "".into(), true);
        self.resolve_class(id);
        if !self.errors.is_empty() {
            return None;
        }
        self.compile_class_bodies(id);
        if !self.errors.is_empty() {
            return None;
        }
        self.link_inherited();
        self.warn_unused_members();
        Some(self.classes[id].obj.clone())
    }

    fn warn_unused_members(&mut self) {
        for i in 0..self.classes.len() {
            let ast = self.classes[i].ast.clone();
            let used = usage::names_used(&ast);
            for m in &ast.members {
                match m {
                    Member::Var(v) if v.name.starts_with('_') && !used.contains(&v.name) => {
                        self.warn(v.line, "UNUSED_PRIVATE_CLASS_VARIABLE", format!("The class variable \"{}\" is declared but never used in the class.", v.name));
                    }
                    Member::Signal(s) if !used.contains(&s.name) => {
                        self.warn(s.line, "UNUSED_SIGNAL", format!("The signal \"{}\" is declared but never explicitly used in the class.", s.name));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Inherited methods were copied from the bases before their bodies were compiled: point
    /// them at the compiled functions (bases first).
    fn link_inherited(&mut self) {
        let objs: Vec<Gc<Obj>> = self.classes.iter().map(|c| c.obj.clone()).collect();
        let depth = |g: &Gc<Obj>| {
            let mut d = 0;
            // SAFETY: as above.
            let mut c = unsafe { class_ref(g) }.base.clone();
            while let Some(b) = c {
                d += 1;
                c = unsafe { class_ref(&b) }.base.clone();
            }
            d
        };
        let mut order: Vec<usize> = (0..objs.len()).collect();
        order.sort_by_key(|&i| depth(&objs[i]));
        for i in order {
            // SAFETY: as above.
            let Some(base) = unsafe { class_ref(&objs[i]) }.base.clone() else { continue };
            let inherited = unsafe { class_ref(&base) }.methods.clone();
            let own: std::collections::HashSet<Rc<str>> =
                self.classes[i].ast.members.iter().filter_map(|m| match m { Member::Func(f) => f.name.clone(), _ => None }).collect();
            let mut o = objs[i].borrow_mut();
            if let ObjKind::Class(k) = &mut o.kind {
                for (n, m) in k.methods.iter_mut() {
                    if !own.contains(n) {
                        if let Some(b) = inherited.get(n) {
                            *m = b.clone();
                        }
                    }
                }
            }
        }
    }

    /// Create the class object and record the names of its members (recursively for inner
    /// classes); nothing is resolved yet.
    fn declare_class(&mut self, ast: Rc<AstClass>, name: Rc<str>, outer: Option<usize>, prefix: Rc<str>, is_main: bool) -> usize {
        let mut k = ClassObj::native(&name, None);
        k.is_script = true;
        k.global_name = if is_main { ast.name.clone() } else { None };
        k.path = self.path.clone();
        k.is_abstract = ast.is_abstract;
        k.is_tool = ast.is_tool;
        k.outer = outer.map(|o| self.classes[o].obj.clone());
        let obj = alloc(ObjKind::Class(k));
        let id = self.classes.len();
        self.classes.push(ClassCtx {
            ast: ast.clone(),
            obj: obj.clone(),
            outer,
            prefix,
            consts: HashMap::new(),
            enums: HashMap::new(),
            declared: HashMap::new(),
            accessors: HashMap::new(),
            based: false,
            resolving: false,
        });
        if is_main {
            self.rt.loading_classes.insert(self.path.clone(), obj.clone());
        }
        for m in &ast.members {
            match m {
                Member::Const(c) => {
                    self.classes[id].consts.insert(c.name.clone(), ConstState::Pending(Rc::new(c.value.clone()), c.ty.clone(), c.line));
                    self.classes[id].declared.insert(c.name.clone(), c.line);
                }
                Member::Enum(e) => self.declare_enum(id, e),
                Member::Class(inner) => {
                    let iname = inner.name.clone().unwrap_or_else(|| "?".into());
                    let prefix: Rc<str> = format!("{}{}.", self.classes[id].prefix, iname).into();
                    let iid = self.declare_class(inner.clone(), iname.clone(), Some(id), prefix, false);
                    let io = self.classes[iid].obj.clone();
                    if let ObjKind::Class(k) = &mut self.classes[id].obj.borrow_mut().kind {
                        k.constants.insert(iname.clone(), Value::Class(io.clone()));
                        k.inner.push(io.clone());
                    }
                    self.classes[id].consts.insert(iname.clone(), ConstState::Done(Value::Class(io.clone()), TypeSpec::Meta(io)));
                    self.classes[id].declared.insert(iname, inner.line);
                }
                Member::Var(v) => {
                    self.classes[id].declared.insert(v.name.clone(), v.line);
                }
                Member::Func(f) => {
                    if let Some(n) = &f.name {
                        self.classes[id].declared.insert(n.clone(), f.line);
                    }
                }
                Member::Signal(s) => {
                    self.classes[id].declared.insert(s.name.clone(), s.line);
                }
            }
        }
        id
    }

    fn declare_enum(&mut self, id: usize, e: &ast::EnumDecl) {
        match &e.name {
            Some(n) => {
                let q: Rc<str> = format!("{}.{}", self.class_type_prefix(id), n).into();
                self.classes[id].enums.insert(n.clone(), q);
                self.classes[id].consts.insert(n.clone(), ConstState::Pending(Rc::new(enum_expr(e)), None, e.line));
                self.classes[id].declared.insert(n.clone(), e.line);
            }
            None => {
                let mut prev: Option<Expr> = None;
                for (name, val, line) in &e.values {
                    let ex = match val {
                        Some(v) => v.clone(),
                        None => match &prev {
                            None => Expr::new(ExprKind::Lit(ast::Lit::Int(0)), *line, 0),
                            Some(p) => Expr::new(
                                ExprKind::Binary(ast::BinOp::Add, Box::new(p.clone()), Box::new(Expr::new(ExprKind::Lit(ast::Lit::Int(1)), *line, 0))),
                                *line,
                                0,
                            ),
                        },
                    };
                    prev = Some(Expr::new(ExprKind::Ident(name.clone()), *line, 0));
                    self.classes[id].consts.insert(name.clone(), ConstState::Pending(Rc::new(ex), Some(enum_int_type(*line)), *line));
                    self.classes[id].declared.insert(name.clone(), *line);
                }
            }
        }
    }

    /// The qualified name prefix of types declared in class `id` (`file.gd`, `file.gd.Inner`, or
    /// the global class name).
    fn class_type_prefix(&self, id: usize) -> String {
        let c = &self.classes[id];
        match c.outer {
            None => c.ast.name.as_deref().map(str::to_string).unwrap_or_else(|| self.file_name.to_string()),
            Some(o) => format!("{}.{}", self.class_type_prefix(o), c.ast.name.as_deref().unwrap_or("?")),
        }
    }

    /// Resolve the base class, then fields, signals and method signatures of class `id` and its
    /// inner classes.
    fn resolve_class(&mut self, id: usize) {
        self.resolve_base(id);
        let inner: Vec<usize> = (0..self.classes.len()).filter(|&i| self.classes[i].outer == Some(id)).collect();
        self.resolve_members(id);
        for i in inner {
            self.resolve_class(i);
        }
    }

    fn resolve_base(&mut self, id: usize) {
        if self.classes[id].based {
            return;
        }
        if self.classes[id].resolving {
            let line = self.classes[id].ast.line;
            self.error(line, "Cyclic inheritance.");
            return;
        }
        self.classes[id].resolving = true;
        let ast = self.classes[id].ast.clone();
        let line = ast.line.max(1);
        let base: Option<Gc<Obj>> = match &ast.extends {
            None => self.rt.class("RefCounted"),
            Some(ast::Extends::Path(p, sub)) => {
                let path = self.resolve_rel_path(p);
                match self.load_dependency(&path, line) {
                    Some(Value::Class(mut c)) => {
                        let mut ok = true;
                        for s in sub {
                            // SAFETY: classes are not mutably borrowed while compiling.
                            match unsafe { class_ref(&c) }.constant(s) {
                                Some(Value::Class(i)) => c = i,
                                _ => {
                                    self.error(line, format!("Could not find base class \"{s}\"."));
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        ok.then_some(c)
                    }
                    _ => None,
                }
            }
            Some(ast::Extends::Name(names)) => self.resolve_base_name(id, names, line),
        };
        if let Some(b) = &base {
            if let Some(bid) = self.classes.iter().position(|c| Gc::ptr_eq(&c.obj, b)) {
                self.resolve_base(bid);
                if bid == id {
                    self.error(line, "Cyclic inheritance.");
                }
            }
        }
        self.classes[id].resolving = false;
        self.classes[id].based = true;
        let obj = self.classes[id].obj.clone();
        if let Some(b) = base {
            // SAFETY: as above.
            let bk = unsafe { class_ref(&b) };
            let (fields, field_map, methods, signals, natives, native, refc, inst) =
                (bk.fields.clone(), bk.field_map.clone(), bk.methods.clone(), bk.signals.clone(), bk.natives.clone(), bk.native.clone(), bk.ref_counted, bk.instantiable);
            let mut o = obj.borrow_mut();
            let ObjKind::Class(k) = &mut o.kind else { unreachable!() };
            k.fields = fields;
            k.field_map = field_map;
            k.methods = methods;
            k.signals = signals;
            k.natives = natives;
            k.native = native;
            k.ref_counted = refc;
            k.instantiable = inst || true;
            k.base = Some(b);
        }
    }

    fn resolve_base_name(&mut self, id: usize, names: &[Rc<str>], line: Line) -> Option<Gc<Obj>> {
        let first = &names[0];
        let mut cur: Option<Gc<Obj>> = None;
        // Inner classes visible from here (outer chain), then globals.
        let mut scope = self.classes[id].outer;
        while let Some(s) = scope {
            if let Some(ConstState::Done(Value::Class(c), _)) = self.classes[s].consts.get(first) {
                cur = Some(c.clone());
                break;
            }
            if self.classes[s].consts.contains_key(first) {
                if let Some(Value::Class(c)) = self.class_const(s, first) {
                    cur = Some(c);
                    break;
                }
            }
            scope = self.classes[s].outer;
        }
        if cur.is_none() {
            if let Some(Value::Class(c)) = self.global_class(first) {
                cur = Some(c);
            }
        }
        let Some(mut c) = cur else {
            self.error(line, format!("Could not find base class \"{first}\"."));
            return None;
        };
        for n in &names[1..] {
            // SAFETY: as above.
            match unsafe { class_ref(&c) }.constant(n) {
                Some(Value::Class(i)) => c = i,
                _ => {
                    self.error(line, format!("Could not find base class \"{n}\"."));
                    return None;
                }
            }
        }
        Some(c)
    }

    fn resolve_rel_path(&self, p: &str) -> String {
        if p.starts_with("res://") {
            return normalize_path(p);
        }
        let dir = match self.path.rfind('/') {
            Some(i) => &self.path[..i],
            None => "",
        };
        normalize_path(&format!("{dir}/{p}"))
    }

    fn load_dependency(&mut self, path: &str, line: Line) -> Option<Value> {
        let key = normalize_path(path);
        if let Some(c) = self.rt.loading_classes.get(key.as_str()) {
            return Some(Value::Class(c.clone()));
        }
        match load_script(self.rt, &key) {
            Ok(v) => Some(v),
            Err(e) => {
                let msg = if e.errors.first().is_some_and(|(_, m)| m.starts_with("Could not load")) {
                    format!("Preload file \"{}\" does not exist.", path_display(path))
                } else {
                    format!("Could not parse script \"{}\".", path_display(path))
                };
                self.error(line, msg);
                None
            }
        }
    }

    /// A global class by name: `class_name` scripts, native and host classes.
    fn global_class(&mut self, name: &str) -> Option<Value> {
        if let Some(c) = self.rt.class(name) {
            return Some(Value::Class(c));
        }
        if let Some(c) = self.classes.first().filter(|c| c.ast.name.as_deref() == Some(name)) {
            return Some(Value::Class(c.obj.clone()));
        }
        let path = self.rt.global_scripts.get(name).cloned()?;
        if let Some(c) = self.rt.loading_classes.get(&path) {
            return Some(Value::Class(c.clone()));
        }
        load_script(self.rt, &path).ok()
    }

    fn resolve_members(&mut self, id: usize) {
        let ast = self.classes[id].ast.clone();
        let obj = self.classes[id].obj.clone();
        let saved = self.cur;
        self.cur = id;
        // Base members a declaration here must not redeclare.
        let base = unsafe { class_ref(&obj) }.base.clone();
        for m in &ast.members {
            let (name, line) = match m {
                Member::Var(v) => (v.name.clone(), v.line),
                Member::Const(c) => (c.name.clone(), c.line),
                Member::Signal(s) => (s.name.clone(), s.line),
                Member::Enum(e) => match &e.name {
                    Some(n) => (n.clone(), e.line),
                    None => continue,
                },
                _ => continue,
            };
            if let Some(b) = &base {
                if self.class_has_member(b, &name) {
                    // SAFETY: as above.
                    let bname = class_display(b);
                    self.error(line, format!("The member \"{name}\" already exists in parent class {bname}."));
                }
            }
        }
        for m in &ast.members {
            match m {
                Member::Var(v) => self.declare_var(id, v),
                Member::Signal(s) => {
                    let params: Vec<Rc<str>> = s.params.iter().map(|p| p.name.clone()).collect();
                    let mut o = obj.borrow_mut();
                    let ObjKind::Class(k) = &mut o.kind else { unreachable!() };
                    k.signals.insert(s.name.clone(), params);
                }
                Member::Func(f) => self.declare_method(id, f),
                _ => {}
            }
        }
        // Constants are evaluated eagerly (in order) so runtime lookups find them.
        let names: Vec<Rc<str>> = ast
            .members
            .iter()
            .filter_map(|m| match m {
                Member::Const(c) => Some(c.name.clone()),
                Member::Enum(e) => e.name.as_ref().map(|n| n.clone()),
                _ => None,
            })
            .collect();
        let unnamed: Vec<Rc<str>> = ast
            .members
            .iter()
            .filter_map(|m| match m {
                Member::Enum(e) if e.name.is_none() => Some(e.values.iter().map(|v| v.0.clone()).collect::<Vec<_>>()),
                _ => None,
            })
            .flatten()
            .collect();
        for n in names.iter().chain(&unnamed) {
            self.class_const(id, n);
        }
        let mut abstract_methods = false;
        // SAFETY: as above.
        for m in unsafe { class_ref(&obj) }.methods.values() {
            if m.is_abstract {
                abstract_methods = true;
            }
        }
        if abstract_methods && !ast.is_abstract && unsafe { class_ref(&obj) }.methods.values().any(|m| m.is_abstract && m.script) {
            let own_abstract = ast.members.iter().any(|m| matches!(m, Member::Func(f) if f.bodyless));
            if own_abstract {
                self.error(
                    ast.line.max(1),
                    format!(
                        "Class \"{}\" is not abstract but contains abstract methods. Mark the class as \"@abstract\" or remove \"@abstract\" from all methods in this class.",
                        self.classes[id].ast.name.as_deref().unwrap_or(&self.file_name)
                    ),
                );
            }
        }
        self.cur = saved;
    }

    fn class_has_member(&self, c: &Gc<Obj>, name: &str) -> bool {
        // SAFETY: as above.
        let k = unsafe { class_ref(c) };
        if !k.is_script {
            return false;
        }
        k.field_map.contains_key(name) || k.signals.contains_key(name) || k.constant(name).is_some() || ClassObj::static_slot(c, name).is_some()
    }

    fn declare_var(&mut self, id: usize, v: &ast::VarDecl) {
        let ty = match &v.ty {
            Some(t) => self.resolve_type(t, id).unwrap_or(TypeSpec::Variant),
            None => {
                if v.infer {
                    match &v.value {
                        Some(e) => self.infer_static(e, id),
                        None => TypeSpec::Variant,
                    }
                } else {
                    TypeSpec::Variant
                }
            }
        };
        if v.infer && ty.is_variant() {
            if let Some(e) = &v.value {
                if self.is_weak_value(e) {
                    self.error(v.line, format!("Cannot infer the type of \"{}\" variable because the value doesn't have a set type.", v.name));
                }
            }
        }
        let obj = self.classes[id].obj.clone();
        let (setter, getter) = (accessor_name(&v.name, &v.setter, "@set"), accessor_name(&v.name, &v.getter, "@get"));
        if setter.is_some() || getter.is_some() {
            self.classes[id].accessors.insert(v.name.clone(), (setter.clone(), getter.clone()));
        }
        if v.ty.is_none() && !v.infer && !v.is_static {
            self.untyped_warning(v.line, "Variable", &v.name);
        }
        for a in &v.annotations {
            if &*a.name == "onready" && !self.is_node_class(&obj) {
                self.error(a.line, "\"@onready\" can only be used in classes that inherit \"Node\".");
            }
            if a.name.starts_with("export") && v.is_static {
                self.error(a.line, format!("Annotation \"@{}\" cannot be applied to a static variable.", a.name));
            }
        }
        let mut o = obj.borrow_mut();
        let ObjKind::Class(k) = &mut o.kind else { unreachable!() };
        if v.is_static {
            k.statics.push(StaticVar { name: v.name.clone(), ty: ty.clone(), value: types::default_value(&ty), setter, getter });
        } else {
            k.field_map.insert(v.name.clone(), k.fields.len() as u32);
            k.fields.push(FieldInfo { name: v.name.clone(), ty, setter, getter });
        }
    }

    fn untyped_warning(&mut self, line: Line, what: &str, name: &str) {
        let _ = (line, what, name);
    }

    fn is_node_class(&self, c: &Gc<Obj>) -> bool {
        // SAFETY: as above.
        let k = unsafe { class_ref(c) };
        let mut n = Some(self.rt.class(&k.native).unwrap_or_else(|| c.clone()));
        while let Some(x) = n {
            let kx = unsafe { class_ref(&x) };
            if &*kx.name == "Node" {
                return true;
            }
            n = kx.base.clone();
        }
        false
    }

    fn declare_method(&mut self, id: usize, f: &Rc<Func>) {
        let Some(name) = f.name.clone() else { return };
        let params: Vec<TypeSpec> = f
            .params
            .iter()
            .map(|p| match &p.ty {
                Some(t) => self.resolve_type(t, id).unwrap_or(TypeSpec::Variant),
                None if p.infer => p.default.as_ref().map_or(TypeSpec::Variant, |d| self.infer_static(d, id)),
                None => TypeSpec::Variant,
            })
            .collect();
        let ret = if f.ret_void {
            TypeSpec::Void
        } else {
            match &f.ret {
                Some(t) => self.resolve_type(t, id).unwrap_or(TypeSpec::Variant),
                None => TypeSpec::Variant,
            }
        };
        let required = f.params.iter().take_while(|p| p.default.is_none()).count() as u32;
        let is_abstract = f.bodyless;
        let info = MethodInfo {
            name: name.clone(),
            func: Value::Nil,
            is_static: f.is_static,
            param_names: f.params.iter().map(|p| p.name.clone()).collect(),
            params,
            required,
            rest: f.rest.is_some(),
            ret,
            is_coroutine: contains_await(&f.body),
            is_abstract,
            script: true,
        };
        let obj = self.classes[id].obj.clone();
        // Signature compatibility with the parent's method.
        // SAFETY: as above.
        if let Some(parent) = unsafe { class_ref(&obj) }.methods.get(&name).cloned() {
            if parent.script && !self.signature_compatible(&parent, &info) && &*name != "_init" && &*name != "_static_init" {
                self.error(f.line, format!("The function signature doesn't match the parent. Parent signature is \"{}\".", signature_text(&parent)));
            }
        }
        if &*name == "_static_init" && f.ret.is_some() {
            self.error(f.line, "Static constructor cannot have an explicit return type.");
        }
        let mut o = obj.borrow_mut();
        let ObjKind::Class(k) = &mut o.kind else { unreachable!() };
        k.methods.insert(name, Rc::new(info));
    }

    fn signature_compatible(&self, parent: &MethodInfo, m: &MethodInfo) -> bool {
        if parent.is_static != m.is_static {
            return false;
        }
        if m.params.len() < parent.params.len() || m.required > parent.required.max(parent.params.len() as u32) {
            return false;
        }
        if m.params.len() > parent.params.len() && m.required > parent.params.len() as u32 {
            return false;
        }
        if parent.rest && !m.rest {
            return false;
        }
        for (p, q) in parent.params.iter().zip(&m.params) {
            if !q.is_variant() && !types::assignable(p, q) {
                return false;
            }
        }
        if !parent.ret.is_variant() && !m.ret.is_variant() && !types::assignable(&m.ret, &parent.ret)
            && !(matches!(parent.ret, TypeSpec::Void) && matches!(m.ret, TypeSpec::Void)) {
                return false;
            }
        if matches!(parent.ret, TypeSpec::Void) != matches!(m.ret, TypeSpec::Void) && !m.ret.is_variant() {
            return false;
        }
        true
    }

    /// A class constant (evaluated on first use; `None` when it does not exist or failed).
    fn class_const(&mut self, id: usize, name: &str) -> Option<Value> {
        let st = self.classes[id].consts.get(name).cloned()?;
        match st {
            ConstState::Done(v, _) => Some(v),
            ConstState::Failed => None,
            ConstState::Evaluating => {
                let line = self.classes[id].ast.members.iter().find_map(|m| match m {
                    Member::Const(c) if &*c.name == name => Some(c.line),
                    Member::Enum(e) if e.name.as_deref() == Some(name) => Some(e.line),
                    _ => None,
                }).unwrap_or(1);
                self.error(line, format!("Could not resolve member \"{name}\": Cyclic reference."));
                self.classes[id].consts.insert(name.into(), ConstState::Failed);
                None
            }
            ConstState::Pending(e, ty, line) => {
                self.classes[id].consts.insert(name.into(), ConstState::Evaluating);
                let saved = self.cur;
                self.cur = id;
                let declared = ty.as_ref().and_then(|t| self.resolve_type(t, id));
                let r = self.const_eval(&e, true);
                self.cur = saved;
                if matches!(self.classes[id].consts.get(name), Some(ConstState::Failed)) {
                    return None;
                }
                match r {
                    Some(mut v) => {
                        let st = self.static_type_of_value(&v);
                        if let Some(t) = &declared {
                            if matches!(t, TypeSpec::Array(_) | TypeSpec::Dict(..)) {
                                if let Ok(c) = crate::ops::coerce(self.rt, v.clone(), t, crate::ops::Coerce::Literal) {
                                    v = c;
                                }
                            }
                            if !t.is_variant() && !crate::ops::type_matches(self.rt, &v, t) {
                                if let TypeSpec::Builtin(id2) = t {
                                    if crate::ops::can_convert_strict(v.type_id(), *id2) {
                                        v = crate::ops::convert_to(self.rt, &v, *id2).unwrap_or(v);
                                    } else {
                                        self.error(line, format!("Cannot assign a value of type \"{}\" as \"{}\".", st.name(), t.name()));
                                    }
                                }
                            }
                        }
                        crate::builtins::make_read_only(&v);
                        let t = declared.clone().filter(|t| !t.is_variant()).unwrap_or(st);
                        let t = if let Some(q) = self.classes[id].enums.get(name) { TypeSpec::Builtin(vt::DICTIONARY).with_enum(q) } else { t };
                        self.classes[id].consts.insert(name.into(), ConstState::Done(v.clone(), t));
                        let obj = self.classes[id].obj.clone();
                        let mut o = obj.borrow_mut();
                        if let ObjKind::Class(k) = &mut o.kind {
                            k.constants.insert(name.into(), v.clone());
                        }
                        Some(v)
                    }
                    None => {
                        if self.errors.is_empty() || !self.errors.iter().any(|(l, _)| *l == line) {
                            self.error(line, format!("Assigned value for constant \"{name}\" isn't a constant expression."));
                        }
                        self.classes[id].consts.insert(name.into(), ConstState::Failed);
                        None
                    }
                }
            }
        }
    }

    /// The static type of a class constant.
    fn class_const_type(&mut self, id: usize, name: &str) -> TypeSpec {
        self.class_const(id, name);
        match self.classes[id].consts.get(name) {
            Some(ConstState::Done(_, t)) => t.clone(),
            _ => TypeSpec::Variant,
        }
    }

    // ---- types -----------------------------------------------------------------------------------

    /// Resolve a type annotation (errors reported).
    fn resolve_type(&mut self, t: &TypeRef, id: usize) -> Option<TypeSpec> {
        let r = self.resolve_type_quiet(t, id);
        if r.is_none() && !self.errors.iter().any(|(l, _)| *l == t.line) {
            if t.path.len() > 1 {
                let base = t.path[..t.path.len() - 1].join(".");
                self.error(t.line, format!("Could not find type \"{}\" under base \"{base}\".", t.path.last().unwrap()));
            } else {
                self.error(t.line, format!("Could not find type \"{}\" in the current scope.", t.path[0]));
            }
        }
        r
    }

    fn resolve_type_quiet(&mut self, t: &TypeRef, id: usize) -> Option<TypeSpec> {
        let first = &*t.path[0];
        if t.path.len() == 1 {
            match first {
                "Variant" => return Some(TypeSpec::Variant),
                "void" => return Some(TypeSpec::Void),
                "Array" => {
                    return Some(match t.params.first() {
                        Some(p) => {
                            let e = self.resolve_type(p, id)?;
                            if e.is_variant() {
                                TypeSpec::Builtin(vt::ARRAY)
                            } else {
                                TypeSpec::Array(Rc::new(e))
                            }
                        }
                        None => TypeSpec::Builtin(vt::ARRAY),
                    })
                }
                "Dictionary" => {
                    return Some(match (t.params.first(), t.params.get(1)) {
                        (Some(k), Some(v)) => {
                            let (k, v) = (self.resolve_type(k, id)?, self.resolve_type(v, id)?);
                            if k.is_variant() && v.is_variant() {
                                TypeSpec::Builtin(vt::DICTIONARY)
                            } else {
                                TypeSpec::Dict(Rc::new(k), Rc::new(v))
                            }
                        }
                        _ => TypeSpec::Builtin(vt::DICTIONARY),
                    })
                }
                _ => {}
            }
            if let Some(i) = vt::by_name(first) {
                if self.rt.class(first).is_none() || i < 5 || i == vt::STRING_NAME || i == vt::NODE_PATH || i >= vt::OBJECT {
                    if i == vt::OBJECT {
                        return self.rt.class("Object").map(TypeSpec::Object);
                    }
                    return Some(TypeSpec::Builtin(i));
                }
                return Some(TypeSpec::Builtin(i));
            }
        }
        if (t.path.len() == 1 && crate::builtins::is_global_enum(first))
            || (t.path.len() == 2 && first == "Variant" && matches!(&*t.path[1], "Type" | "Operator"))
            || (t.path.len() == 2 && &*t.path[1] == "Axis" && first.starts_with("Vector"))
        {
            return Some(types::INT);
        }
        // Scoped names: local constants, class members along the outer chain, globals.
        let mut cur = self.lookup_type_root(first, id)?;
        for n in &t.path[1..] {
            cur = match &cur {
                TypeSpec::Meta(c) => {
                    // Inner class or enum of a class.
                    if let Some(cid) = self.classes.iter().position(|k| Gc::ptr_eq(&k.obj, c)) {
                        if let Some(q) = self.classes[cid].enums.get(n.as_ref()).cloned() {
                            TypeSpec::Enum(q)
                        } else {
                            match self.class_const(cid, n) {
                                Some(Value::Class(k)) => TypeSpec::Meta(k),
                                Some(_) => {
                                    self.error(t.line, format!("Member \"{n}\" under base \"{}\" is not a valid type.", class_display(c)));
                                    return Some(TypeSpec::Variant);
                                }
                                None => return None,
                            }
                        }
                    } else {
                        // SAFETY: as above.
                        match unsafe { class_ref(c) }.constant(n) {
                            Some(Value::Class(k)) => TypeSpec::Meta(k),
                            Some(Value::Dict(_)) => TypeSpec::Enum(format!("{}.{}", class_display(c), n).into()),
                            _ => return None,
                        }
                    }
                }
                _ => return None,
            };
        }
        Some(match cur {
            TypeSpec::Meta(c) => TypeSpec::Object(c),
            t => t,
        })
    }

    /// The first segment of a type name: an enum or class type (`Meta`).
    fn lookup_type_root(&mut self, name: &str, id: usize) -> Option<TypeSpec> {
        // Local constants of the functions being compiled.
        for f in self.funcs.iter().rev() {
            for l in f.locals.iter().rev() {
                if &*l.name == name && l.is_const {
                    return match &l.constant {
                        Some(Value::Class(c)) => Some(TypeSpec::Meta(c.clone())),
                        _ => None,
                    };
                }
            }
        }
        let mut scope = Some(id);
        while let Some(s) = scope {
            if let Some(q) = self.classes[s].enums.get(name).cloned() {
                return Some(TypeSpec::Enum(q));
            }
            if self.classes[s].consts.contains_key(name) {
                return match self.class_const(s, name) {
                    Some(Value::Class(c)) => Some(TypeSpec::Meta(c)),
                    _ => None,
                };
            }
            // Inherited inner classes and enums.
            let base = unsafe { class_ref(&self.classes[s].obj) }.base.clone();
            if let Some(b) = base {
                if let Some(t) = self.type_in_class(&b, name) {
                    return Some(t);
                }
            }
            scope = self.classes[s].outer;
        }
        if let Some(Value::Class(c)) = self.global_class(name) {
            return Some(TypeSpec::Meta(c));
        }
        None
    }

    fn type_in_class(&mut self, c: &Gc<Obj>, name: &str) -> Option<TypeSpec> {
        if let Some(cid) = self.classes.iter().position(|k| Gc::ptr_eq(&k.obj, c)) {
            if let Some(q) = self.classes[cid].enums.get(name).cloned() {
                return Some(TypeSpec::Enum(q));
            }
            if self.classes[cid].consts.contains_key(name) {
                if let Some(Value::Class(k)) = self.class_const(cid, name) {
                    return Some(TypeSpec::Meta(k));
                }
            }
        } else {
            // SAFETY: as above.
            match unsafe { class_ref(c) }.constant(name) {
                Some(Value::Class(k)) => return Some(TypeSpec::Meta(k)),
                Some(Value::Dict(_)) if unsafe { class_ref(c) }.is_script => {
                    return Some(TypeSpec::Enum(format!("{}.{}", class_display(c), name).into()));
                }
                _ => {}
            }
        }
        let base = unsafe { class_ref(c) }.base.clone()?;
        self.type_in_class(&base, name)
    }

    fn static_type_of_value(&self, v: &Value) -> TypeSpec {
        match v {
            Value::Nil => TypeSpec::Nil,
            Value::Object(_) => match crate::ops::class_of(v) {
                Some(c) => TypeSpec::Object(c),
                None => TypeSpec::Variant,
            },
            Value::Class(c) => TypeSpec::Meta(c.clone()),
            Value::Array(g) => match crate::ops::with_array(g, |a| a.elem.clone()) {
                Some(e) => TypeSpec::Array(e),
                None => TypeSpec::Builtin(vt::ARRAY),
            },
            Value::Dict(g) => match crate::ops::with_dict(g, |d| (d.key.clone(), d.val.clone())) {
                (Some(k), Some(w)) => TypeSpec::Dict(k, w),
                _ => TypeSpec::Builtin(vt::DICTIONARY),
            },
            v => TypeSpec::Builtin(v.type_id()),
        }
    }

    /// A best-effort static type of a class-level initializer (for `:=` members).
    fn infer_static(&mut self, e: &Expr, id: usize) -> TypeSpec {
        let saved = self.cur;
        self.cur = id;
        let t = self.peek_type(e);
        self.cur = saved;
        t
    }

    /// Whether an initializer certainly has no static type (`null`, untyped calls).
    fn is_weak_value(&mut self, e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::Lit(ast::Lit::Null))
    }

    // ---- bodies ----------------------------------------------------------------------------------

    fn compile_class_bodies(&mut self, id: usize) {
        let ast = self.classes[id].ast.clone();
        let obj = self.classes[id].obj.clone();
        self.cur = id;
        // Field initializers.
        let fields: Vec<&ast::VarDecl> = ast
            .members
            .iter()
            .filter_map(|m| match m {
                Member::Var(v) if !v.is_static => Some(v),
                _ => None,
            })
            .collect();
        if !fields.is_empty() {
            if let Some(f) = self.compile_field_init(id, &fields, false) {
                let mut o = obj.borrow_mut();
                if let ObjKind::Class(k) = &mut o.kind {
                    k.init = Some(f);
                }
            }
        }
        let statics: Vec<&ast::VarDecl> = ast
            .members
            .iter()
            .filter_map(|m| match m {
                Member::Var(v) if v.is_static => Some(v),
                _ => None,
            })
            .collect();
        let has_static_init = unsafe { class_ref(&obj) }.methods.get("_static_init").is_some_and(|m| m.script)
            && ast.members.iter().any(|m| matches!(m, Member::Func(f) if f.name.as_deref() == Some("_static_init")));
        // Accessors and methods.
        for m in &ast.members {
            match m {
                Member::Func(f) => self.compile_method(id, f),
                Member::Var(v) => self.compile_accessors(id, v),
                _ => {}
            }
        }
        if !statics.is_empty() || has_static_init {
            if let Some(f) = self.compile_field_init(id, &statics, has_static_init) {
                let mut o = obj.borrow_mut();
                if let ObjKind::Class(k) = &mut o.kind {
                    k.constants.insert("@static_init".into(), f);
                }
            }
        }
        let inner: Vec<usize> = (0..self.classes.len()).filter(|&i| self.classes[i].outer == Some(id)).collect();
        for i in inner {
            self.compile_class_bodies(i);
            self.cur = id;
        }
    }

    fn new_fn(&mut self, name: &str, nparams: u8, id: usize, is_static: bool, is_lambda: bool) -> FnState {
        let b = Builder::new(name, nparams, false);
        FnState {
            b,
            nparams,
            pinned: 0,
            locals: Vec::new(),
            scopes: vec![0],
            top: nparams,
            upvals: vec![("@class".into(), lumen_vm::bytecode::CAPTURE_UPVAL, 0, TypeSpec::Variant)],
            loops: Vec::new(),
            is_static,
            is_lambda,
            name: name.into(),
            ret: TypeSpec::Variant,
            ret_void: false,
            types: Vec::new(),
            coroutine: false,
            class: id,
            accessor_of: None,
            debug_locals: Vec::new(),
            static_init: false,
            catch: None,
        }
    }

    /// The function initializing a class's own fields (or static variables, which also runs
    /// `_static_init`).
    fn compile_field_init(&mut self, id: usize, vars: &[&ast::VarDecl], static_init: bool) -> Option<Value> {
        let is_static = vars.first().is_some_and(|v| v.is_static) || static_init;
        let name = if is_static { "@static_init" } else { "@implicit_new" };
        let mut f = self.new_fn(name, 1, id, is_static, false);
        f.static_init = is_static;
        self.funcs.push(f);
        for v in vars {
            let Some(init) = &v.value else { continue };
            if v.annotations.iter().any(|a| &*a.name == "onready") {
                continue;
            }
            self.f().b.line(v.line);
            let mark = self.f().top;
            let ty = self.member_type(id, &v.name, v.is_static);
            let (r, st) = match self.expr(init) {
                Ok(x) => x,
                Err(()) => {
                    self.f().top = mark;
                    continue;
                }
            };
            self.check_assign(v.line, &st, &ty, Some(init));
            let r = self.coerce_reg(r, &st, &ty, Some(init));
            if v.is_static {
                let cls = self.alloc();
                self.f().b.abc(Op::GetUpval, cls, 0, 0);
                let k = self.str_k(&v.name);
                self.emit_ext_k(ext::SETRAW_STATIC, r, cls, k);
            } else {
                let idx = self.field_index(id, &v.name);
                self.emit_ext_k(ext::SETRAW, r, 0, idx);
            }
            self.f().top = mark;
        }
        if static_init {
            let mark = self.f().top;
            let base = self.alloc();
            let _ = self.alloc();
            let k = self.str_k("_static_init");
            self.f().b.abc(Op::Move, base + 1, 0, 0);
            self.f().b.keyed(Op::Method, base, 0, k);
            self.f().b.abc(Op::Call, base, 2, 1);
            self.f().top = mark;
        }
        self.implicit_return();
        self.finish_fn(id, None)
    }

    fn member_type(&self, id: usize, name: &str, is_static: bool) -> TypeSpec {
        // SAFETY: as above.
        let k = unsafe { class_ref(&self.classes[id].obj) };
        if is_static {
            k.statics.iter().find(|s| &*s.name == name).map_or(TypeSpec::Variant, |s| s.ty.clone())
        } else {
            k.field_map.get(name).map_or(TypeSpec::Variant, |&i| k.fields[i as usize].ty.clone())
        }
    }

    fn field_index(&self, id: usize, name: &str) -> u32 {
        // SAFETY: as above.
        unsafe { class_ref(&self.classes[id].obj) }.field_map.get(name).copied().unwrap_or(0)
    }

    fn compile_accessors(&mut self, id: usize, v: &ast::VarDecl) {
        for (acc, is_set) in [(&v.setter, true), (&v.getter, false)] {
            let Some(ast::Accessor::Inline { param, body, line }) = acc else { continue };
            let fname: Rc<str> = format!("{}{}", if is_set { "@set_" } else { "@get_" }, v.name).into();
            let ty = self.member_type(id, &v.name, v.is_static);
            let func = Func {
                name: Some(fname.clone()),
                params: if is_set {
                    vec![ast::Param { name: param.clone().unwrap_or_else(|| "value".into()), ty: None, infer: false, default: None, line: *line }]
                } else {
                    vec![]
                },
                rest: None,
                ret: None,
                ret_void: false,
                body: body.clone(),
                is_static: v.is_static,
                annotations: vec![],
                line: *line,
                end_line: *line,
                is_lambda: false,
                bodyless: false,
            };
            let params = if is_set { vec![ty.clone()] } else { vec![] };
            let info = MethodInfo {
                name: fname.clone(),
                func: Value::Nil,
                is_static: v.is_static,
                params: params.clone(),
                param_names: if is_set { vec!["value".into()] } else { vec![] },
                required: params.len() as u32,
                rest: false,
                ret: if is_set { TypeSpec::Void } else { ty.clone() },
                is_coroutine: false,
                is_abstract: false,
                script: false,
            };
            {
                let obj = self.classes[id].obj.clone();
                let mut o = obj.borrow_mut();
                if let ObjKind::Class(k) = &mut o.kind {
                    k.methods.insert(fname.clone(), Rc::new(info));
                }
            }
            let display: Rc<str> = format!("{}{}", self.classes[id].prefix, if is_set { format!("@{}_setter", v.name) } else { format!("@{}_getter", v.name) }).into();
            self.compile_function(id, &Rc::new(func), Some(v.name.clone()), Some(params), display);
        }
    }

    fn compile_method(&mut self, id: usize, f: &Rc<Func>) {
        if f.bodyless {
            return;
        }
        let name = f.name.clone().unwrap_or_else(|| "?".into());
        let display: Rc<str> = format!("{}{}", self.classes[id].prefix, name).into();
        self.compile_function(id, f, None, None, display);
    }

    /// Compile a method (or accessor) and store its function value in the class.
    fn compile_function(&mut self, id: usize, f: &Rc<Func>, accessor_of: Option<Rc<str>>, param_types: Option<Vec<TypeSpec>>, display: Rc<str>) {
        let name = f.name.clone().unwrap_or_else(|| "?".into());
        let info = unsafe { class_ref(&self.classes[id].obj) }.methods.get(&name).cloned();
        let params = param_types.or_else(|| info.as_ref().map(|m| m.params.clone())).unwrap_or_default();
        let ret = info.as_ref().map_or(TypeSpec::Variant, |m| m.ret.clone());
        let Some(func) = self.compile_body(id, f, params, ret, accessor_of, display, false) else { return };
        let obj = self.classes[id].obj.clone();
        let mut o = obj.borrow_mut();
        if let ObjKind::Class(k) = &mut o.kind {
            if let Some(m) = k.methods.get(&name).cloned() {
                let mut m = (*m).clone();
                m.func = func;
                k.methods.insert(name, Rc::new(m));
            }
        }
    }

    /// Compile a function body (method, accessor or lambda) and return its function value
    /// (`None` on errors). Lambdas return their prototype through the builder of the enclosing
    /// function instead (see `expr::lambda`).
    #[allow(clippy::too_many_arguments)]
    fn compile_body(
        &mut self,
        id: usize,
        f: &Rc<Func>,
        params: Vec<TypeSpec>,
        ret: TypeSpec,
        accessor_of: Option<Rc<str>>,
        display: Rc<str>,
        lambda: bool,
    ) -> Option<Value> {
        let st = self.begin_body(id, f, params, ret, accessor_of, display, lambda);
        if st.is_err() {
            self.funcs.pop();
            return None;
        }
        self.finish_fn(id, Some(f))
    }

    /// Push the function state for `f`, emit its prologue and body.
    #[allow(clippy::too_many_arguments)]
    fn begin_body(
        &mut self,
        id: usize,
        f: &Rc<Func>,
        params: Vec<TypeSpec>,
        ret: TypeSpec,
        accessor_of: Option<Rc<str>>,
        display: Rc<str>,
        lambda: bool,
    ) -> CResult<()> {
        let nuser = f.params.len();
        let bind = f.params.iter().any(|p| p.default.is_some()) || f.rest.is_some();
        let nparams = 1 + nuser + f.rest.is_some() as usize + bind as usize;
        let mut st = self.new_fn(&display, nparams as u8, id, f.is_static, lambda);
        st.ret = ret.clone();
        st.ret_void = f.ret_void;
        st.accessor_of = accessor_of;
        st.coroutine = contains_await(&f.body);
        if bind {
            st.b.bind(true);
        }
        st.b.line(f.line);
        self.funcs.push(st);
        for (i, p) in f.params.iter().enumerate() {
            let ty = params.get(i).cloned().unwrap_or(TypeSpec::Variant);
            self.check_shadow(&p.name, p.line, "parameter");
            self.f().locals.push(Local {
                name: p.name.clone(),
                reg: (1 + i) as u8,
                ty,
                constant: None,
                is_const: false,
                line: p.line,
                used: false,
                assigned: false,
                pending: false,
            });
            self.f().debug_locals.push(((1 + i) as u8, p.name.clone()));
        }
        if let Some(r) = &f.rest {
            let reg = (1 + nuser) as u8;
            self.f().locals.push(Local {
                name: r.name.clone(),
                reg,
                ty: TypeSpec::Builtin(vt::ARRAY),
                constant: None,
                is_const: false,
                line: r.line,
                used: false,
                assigned: false,
                pending: false,
            });
        }
        // Defaults (evaluated in the callee when the argument was not passed) and parameter
        // conversions.
        let argc = (nparams - 1) as u8;
        if bind {
            self.f().b.ext(ext::ARGC, argc, 0, 0);
        }
        for (i, p) in f.params.iter().enumerate() {
            let reg = (1 + i) as u8;
            let ty = params.get(i).cloned().unwrap_or(TypeSpec::Variant);
            if let Some(d) = &p.default {
                let mark = self.f().top;
                let n = self.alloc();
                self.f().b.load_int(n, i as i64 + 1);
                let skip = self.f().b.cmp_jump(Op::JumpIfGe, argc, n, false);
                self.f().top = mark;
                self.f().b.line(p.line);
                let dt = self.expr_to(d, reg)?;
                self.check_assign(p.line, &dt, &ty, Some(d));
                let literal = matches!(d.kind, ExprKind::Array(_) | ExprKind::Dict(_));
                if !ty.is_variant() && (literal || !types::assignable(&dt, &ty)) {
                    self.emit_coerce(reg, &ty, literal);
                }
                let done = self.f().b.jump(Op::Jump, 0);
                self.f().b.here(skip).map_err(|_| ())?;
                if !ty.is_variant() {
                    self.emit_coerce(reg, &ty, false);
                }
                self.f().b.here(done).map_err(|_| ())?;
            } else if !ty.is_variant() {
                self.emit_coerce(reg, &ty, false);
            }
        }
        // `_init` without an explicit `super()` call runs the parent's first.
        if f.name.as_deref() == Some("_init") && !lambda && !calls_super_init(&f.body) {
            let base = unsafe { class_ref(&self.classes[id].obj) }.base.clone();
            if let Some(b) = base {
                if unsafe { class_ref(&b) }.methods.get("_init").is_some_and(|m| m.script) {
                    let mark = self.f().top;
                    let r = self.alloc();
                    let _ = self.alloc();
                    let k = self.str_k("_init");
                    self.emit_ext_k(ext::SUPER, r, 0, k);
                    self.f().b.abc(Op::Move, r + 1, 0, 0);
                    self.f().b.abc(Op::Call, r, 2, 1);
                    self.f().top = mark;
                }
            }
        }
        self.block(&f.body)?;
        // Implicit `return` (null; typed non-void functions error unless every path returns).
        self.f().b.line(f.end_line.max(f.line));
        self.implicit_return();
        if !ret.is_variant() && !matches!(ret, TypeSpec::Void) && !lambda && !always_returns(&f.body) && !f.bodyless {
            self.error(f.line, "Not all code paths return a value.");
        }
        self.warn_unused_params(f, lambda);
        Ok(())
    }

    /// The `return null` ending every function, which is also where a run-time error lands
    /// (`Lang::frame_catch`).
    fn implicit_return(&mut self) {
        let r = self.alloc();
        let pc = self.f().b.pc();
        self.f().catch = Some((pc, r));
        self.f().b.abc(Op::LoadNil, r, 0, 0);
        self.f().b.abc(Op::Return, r, 2, 0);
    }

    /// Finish the function on top of the stack into a function value.
    fn finish_fn(&mut self, id: usize, f: Option<&Rc<Func>>) -> Option<Value> {
        let st = self.funcs.pop()?;
        let proto = self.build_proto(st, f)?;
        let class = Value::Class(self.classes[id].obj.clone());
        let co = proto.data.coroutine;
        let cl = Closure { proto: Rc::new(proto), upvals: vec![class].into_boxed_slice() };
        let kind = if co { ObjKind::CoClosure(GdFn { cl }) } else { ObjKind::Closure(GdFn { cl }) };
        Some(Value::Func(alloc(kind)))
    }

    fn build_proto(&mut self, st: FnState, f: Option<&Rc<Func>>) -> Option<lumen_vm::bytecode::Proto<Runtime>> {
        // Native-code hints from the static types: scalar parameters are guarded to their tag,
        // and fully typed functions compile at their first entry.
        let nuser_params = f.map_or(0, |f| f.params.len());
        let param_ty = |i: usize| st.locals.iter().find(|l| l.reg as usize == i + 1).map(|l| l.ty.clone()).unwrap_or(TypeSpec::Variant);
        let masks: Vec<u64> = std::iter::once(0)
            .chain((0..nuser_params).map(|i| match crate::lang::coerce_hint(&param_ty(i)) {
                0 => 0,
                c => 1u64 << (c - 1),
            }))
            .collect();
        let typed = f.is_some_and(|f| f.rest.is_none())
            && masks[1..].iter().all(|&m| m != 0)
            && (st.ret_void || crate::lang::coerce_hint(&st.ret) != 0)
            && !st.coroutine;
        let FnState { mut b, nparams, upvals, name, types, coroutine, is_static, ret, debug_locals, catch, .. } = st;
        b.upvals(upvals.len() as u8);
        b.upval_names(upvals.iter().map(|u| lumen_vm::bytecode::debug::UpvalName { name: u.0.clone(), cell: false }).collect());
        let (nuser, required, rest) = match f {
            Some(f) => (f.params.len() as u32, f.params.iter().take_while(|p| p.default.is_none()).count() as u32, f.rest.is_some()),
            None => (0, 0, false),
        };
        let data = GdProto {
            path: self.path.clone(),
            func: name,
            types,
            nuser,
            required,
            rest,
            coroutine,
            is_static,
            ret,
            locals: debug_locals,
            catch,
        };
        b.fold(Fold { temps: nparams as usize, entries: catch.iter().map(|c| c.0).collect() });
        match b.finish(data) {
            Ok(p) => {
                if std::env::var_os("LUMEN_GD_DISASM").is_some() {
                    eprintln!("{}", p.disassemble());
                }
                if masks.iter().any(|&m| m != 0) {
                    p.set_param_guards(masks);
                }
                if typed {
                    p.request_native();
                }
                Some(p)
            }
            Err(e) => {
                self.error(f.map_or(1, |f| f.line), format!("internal compiler error: {e}"));
                None
            }
        }
    }

    // ---- helpers ---------------------------------------------------------------------------------

    /// The class of the code being compiled (a function's class, or the class whose members
    /// are being resolved).
    fn cur_class(&self) -> usize {
        self.funcs.last().map_or(self.cur, |f| f.class)
    }

    fn f(&mut self) -> &mut FnState {
        self.funcs.last_mut().expect("no function")
    }

    fn alloc(&mut self) -> u8 {
        let f = self.f();
        let r = f.top;
        f.top = f.top.checked_add(1).expect("too many registers");
        f.b.reserve(f.top);
        r
    }

    fn konst(&mut self, v: Value) -> u32 {
        self.f().b.konst(v)
    }

    fn str_k(&mut self, s: &str) -> u32 {
        let v = self.rt.intern(s);
        self.konst(v)
    }

    fn type_k(&mut self, t: &TypeSpec) -> u32 {
        let f = self.f();
        if let Some(i) = f.types.iter().position(|x| x == t) {
            return i as u32;
        }
        f.types.push(t.clone());
        (f.types.len() - 1) as u32
    }

    /// An extension op `A B` with a constant / index operand in its aux word.
    fn emit_ext_k(&mut self, op: u8, a: u8, b: u8, k: u32) {
        self.f().b.ext(op, a, b, 0);
        self.f().b.aux(k);
    }

    /// Convert register `r` to type `t` in place (run-time check).
    fn emit_coerce(&mut self, r: u8, t: &TypeSpec, literal: bool) {
        if t.is_variant() || matches!(t, TypeSpec::Void) {
            return;
        }
        let k = self.type_k(t);
        self.f().b.ext(ext::COERCE, r, literal as u8, crate::lang::coerce_hint(t));
        self.f().b.aux(k);
    }

    fn check_shadow(&mut self, name: &str, line: Line, what: &str) {
        let _ = what;
        let cur = self.cur;
        if self.classes[cur].declared.contains_key(name) && (what == "parameter" || !self.f().is_lambda) {
            let kind = self.member_kind(cur, name);
            let mline = self.classes[cur].declared[name];
            self.warn(
                line,
                "SHADOWED_VARIABLE",
                format!("The local {} \"{}\" is shadowing an already-declared {} at line {} in the current class.", what_word(what), name, kind, mline),
            );
            return;
        }
        let base = unsafe { class_ref(&self.classes[cur].obj) }.base.clone();
        if let Some(b) = base {
            // SAFETY: as above.
            let k = unsafe { class_ref(&b) };
            if k.is_script && (k.field_map.contains_key(name) || k.methods.get(name).is_some_and(|m| m.script)) {
                let kind = if k.field_map.contains_key(name) { "variable" } else { "method" };
                self.warn(
                    line,
                    "SHADOWED_VARIABLE_BASE_CLASS",
                    format!("The local {} \"{}\" is shadowing an already-declared {} in the base class \"{}\".", what_word(what), name, kind, class_display(&b)),
                );
            } else if (!k.is_script || k.native.as_ref() != "RefCounted")
                && k.natives.contains_key(name) {
                    self.warn(
                        line,
                        "SHADOWED_VARIABLE_BASE_CLASS",
                        format!("The local {} \"{}\" is shadowing an already-declared method in the base class \"{}\".", what_word(what), name, k.native),
                    );
                }
        }
        if crate::builtins::is_global_name(self.rt, name) {
            let kind = crate::builtins::global_kind(self.rt, name);
            self.warn(line, "SHADOWED_GLOBAL_IDENTIFIER", format!("The {} \"{}\" has the same name as a {}.", what_word(what), name, kind));
        }
    }

    fn member_kind(&self, id: usize, name: &str) -> &'static str {
        for m in &self.classes[id].ast.members {
            match m {
                Member::Var(v) if &*v.name == name => return "variable",
                Member::Const(c) if &*c.name == name => return "constant",
                Member::Func(f) if f.name.as_deref() == Some(name) => return "function",
                Member::Signal(s) if &*s.name == name => return "signal",
                Member::Enum(e) if e.name.as_deref() == Some(name) => return "enum",
                Member::Enum(e) if e.values.iter().any(|v| &*v.0 == name) => return "enum member",
                Member::Class(c) if c.name.as_deref() == Some(name) => return "class",
                _ => {}
            }
        }
        "variable"
    }

    fn warn_unused_params(&mut self, f: &Func, lambda: bool) {
        if f.bodyless {
            return;
        }
        let fname = if lambda { f.name.as_deref().unwrap_or("<anonymous lambda>") } else { f.name.as_deref().unwrap_or("") }.to_string();
        let unused: Vec<(Rc<str>, Line)> = f
            .params
            .iter()
            .filter(|p| !p.name.starts_with('_'))
            .filter(|p| self.f().locals.iter().any(|l| l.name == p.name && l.line == p.line && !l.used))
            .map(|p| (p.name.clone(), p.line))
            .collect();
        for (n, line) in unused {
            self.warn(line, "UNUSED_PARAMETER", format!("The parameter \"{n}\" is never used in the function \"{fname}()\". If this is intended, prefix it with an underscore: \"_{n}\"."));
        }
    }
}

fn what_word(w: &str) -> &str {
    if w == "parameter" { "function parameter" } else { w }
}

pub fn path_display(p: &str) -> String {
    format!("res://{}", normalize_path(p))
}

fn class_display(c: &Gc<Obj>) -> String {
    // SAFETY: classes are not mutably borrowed while compiling.
    let k = unsafe { class_ref(c) };
    if k.is_script {
        match (&k.global_name, &k.outer) {
            (Some(n), _) => n.to_string(),
            (None, Some(_)) => k.name.to_string(),
            (None, None) => format!("\"{}\"", path_display(&k.path)),
        }
    } else {
        k.name.to_string()
    }
}

fn accessor_name(field: &str, a: &Option<ast::Accessor>, prefix: &str) -> Option<Rc<str>> {
    match a {
        None => None,
        Some(ast::Accessor::Named(n, _)) => Some(n.clone()),
        Some(ast::Accessor::Inline { .. }) => Some(format!("{}_{}", prefix, field).into()),
    }
}

fn enum_int_type(line: Line) -> TypeRef {
    TypeRef { path: vec!["int".into()], params: vec![], line }
}

/// A named enum as a dictionary literal expression (`{A = 0, B = A + 1}` semantics).
fn enum_expr(e: &ast::EnumDecl) -> Expr {
    let line = e.line;
    let mut entries = Vec::new();
    let mut prev: Option<Expr> = None;
    for (name, val, l) in &e.values {
        let v = match val {
            Some(v) => subst_idents(v, &entries),
            None => match &prev {
                None => Expr::new(ExprKind::Lit(ast::Lit::Int(0)), *l, 0),
                Some(p) => Expr::new(ExprKind::Binary(ast::BinOp::Add, Box::new(p.clone()), Box::new(Expr::new(ExprKind::Lit(ast::Lit::Int(1)), *l, 0))), *l, 0),
            },
        };
        prev = Some(v.clone());
        entries.push((Expr::new(ExprKind::Lit(ast::Lit::Str(name.clone())), *l, 0), v));
    }
    Expr::new(ExprKind::Call { callee: Box::new(Expr::new(ExprKind::Ident("@enum".into()), line, 0)), args: vec![Expr::new(ExprKind::Dict(entries), line, 0)] }, line, 0)
}

/// `e` with references to earlier members of the same enum replaced by their values.
fn subst_idents(e: &Expr, earlier: &[(Expr, Expr)]) -> Expr {
    let sub = |x: &Expr| Box::new(subst_idents(x, earlier));
    let kind = match &e.kind {
        ExprKind::Ident(n) => {
            let found = earlier.iter().rev().find(|(k, _)| matches!(&k.kind, ExprKind::Lit(ast::Lit::Str(s)) if s == n));
            return found.map_or_else(|| e.clone(), |(_, v)| v.clone());
        }
        ExprKind::Binary(op, a, b) => ExprKind::Binary(*op, sub(a), sub(b)),
        ExprKind::Unary(op, a) => ExprKind::Unary(*op, sub(a)),
        ExprKind::Ternary { cond, then, other } => ExprKind::Ternary { cond: sub(cond), then: sub(then), other: sub(other) },
        _ => return e.clone(),
    };
    Expr::new(kind, e.line, e.col)
}

pub fn signature_text(m: &MethodInfo) -> String {
    let mut ps: Vec<String> = m.params.iter().map(|p| p.name()).collect();
    if m.rest {
        ps.push("...".into());
    }
    let ret = match &m.ret {
        TypeSpec::Void => "void".to_string(),
        t => t.name(),
    };
    format!("{}({}) -> {}", m.name, ps.join(", "), ret)
}

pub fn contains_await(body: &[ast::Stmt]) -> bool {
    fn ex(e: &Expr) -> bool {
        use ExprKind::*;
        match &e.kind {
            Await(_) => true,
            Lambda(_) => false,
            Array(xs) => xs.iter().any(ex),
            Dict(xs) => xs.iter().any(|(k, v)| ex(k) || ex(v)),
            Unary(_, a) | Is { e: a, .. } | As { e: a, .. } | Attr { e: a, .. } | Preload(a) => ex(a),
            Binary(_, a, b) | Index { e: a, idx: b } => ex(a) || ex(b),
            Ternary { cond, then, other } => ex(cond) || ex(then) || ex(other),
            Call { callee, args } => ex(callee) || args.iter().any(ex),
            Super { args, .. } => args.as_ref().is_some_and(|a| a.iter().any(ex)),
            Assign { target, value, .. } => ex(target) || ex(value),
            _ => false,
        }
    }
    fn st(s: &ast::Stmt) -> bool {
        use ast::StmtKind::*;
        match &s.kind {
            Var(v) => v.value.as_ref().is_some_and(ex),
            Const(c) => ex(&c.value),
            Expr(e) => ex(e),
            Assign { target, value, .. } => ex(target) || ex(value),
            If { cond, then, elifs, other } => {
                ex(cond) || contains_await(then) || elifs.iter().any(|(c, b)| ex(c) || contains_await(b)) || other.as_ref().is_some_and(|o| contains_await(o))
            }
            While { cond, body } => ex(cond) || contains_await(body),
            For { iter, body, .. } => ex(iter) || contains_await(body),
            Match { subject, branches } => ex(subject) || branches.iter().any(|b| b.guard.as_ref().is_some_and(ex) || contains_await(&b.body)),
            Return(Some(e)) => ex(e),
            Assert { cond, msg } => ex(cond) || msg.as_ref().is_some_and(ex),
            _ => false,
        }
    }
    body.iter().any(st)
}

fn calls_super_init(body: &[ast::Stmt]) -> bool {
    body.iter().any(|s| match &s.kind {
        ast::StmtKind::Expr(e) => matches!(&e.kind, ExprKind::Super { name: None, args: Some(_) } | ExprKind::Super { name: Some(_), .. } if matches!(&e.kind, ExprKind::Super { name: None, .. } | ExprKind::Super { name: Some(_), .. }) && super_init(e)),
        _ => false,
    })
}

fn super_init(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Super { name: None, args: Some(_) } => true,
        ExprKind::Super { name: Some(n), args: Some(_) } => &**n == "_init",
        _ => false,
    }
}

/// Whether every path through `body` ends in `return` (or never falls through).
pub fn always_returns(body: &[ast::Stmt]) -> bool {
    body.iter().any(|s| match &s.kind {
        ast::StmtKind::Return(_) => true,
        ast::StmtKind::If { then, elifs, other: Some(o), .. } => always_returns(then) && elifs.iter().all(|(_, b)| always_returns(b)) && always_returns(o),
        ast::StmtKind::Match { branches, .. } => {
            branches.iter().any(|b| b.guard.is_none() && b.patterns.iter().any(|p| matches!(p, ast::Pattern::Wildcard | ast::Pattern::Bind(..))))
                && branches.iter().all(|b| always_returns(&b.body))
        }
        ast::StmtKind::While { cond, body } => {
            matches!(cond.kind, ExprKind::Lit(ast::Lit::Bool(true))) && !contains_break(body)
        }
        _ => false,
    })
}

fn contains_break(body: &[ast::Stmt]) -> bool {
    body.iter().any(|s| match &s.kind {
        ast::StmtKind::Break => true,
        ast::StmtKind::If { then, elifs, other, .. } => contains_break(then) || elifs.iter().any(|(_, b)| contains_break(b)) || other.as_ref().is_some_and(|o| contains_break(o)),
        ast::StmtKind::Match { branches, .. } => branches.iter().any(|b| contains_break(&b.body)),
        _ => false,
    })
}

impl TypeSpec {
    /// A named enum's dictionary type, remembered by its qualified name.
    fn with_enum(self, q: &Rc<str>) -> TypeSpec {
        let _ = q;
        TypeSpec::Builtin(vt::DICTIONARY)
    }
}

#[allow(dead_code)]
fn unused(_: HashSet<u8>, _: &Gc<Obj>) {
    let _ = payload;
}
