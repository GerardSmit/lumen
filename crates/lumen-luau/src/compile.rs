//! The Luau compiler: the resolved AST of `parser` to the shared register bytecode of
//! `lumen_vm::bytecode`, plus the extension ops of [`extops`](crate::extops).
//!
//! The compiler is generic over the language the prototypes run on ([`CompileTarget`]): the
//! constant pool holds `L::Value`s and each prototype carries `L::ProtoData`, so the runtime's
//! `Lang` (and a test stub) only has to say how a string constant and a prototype's data are
//! made.
//!
//! Conventions:
//! - Locals live in registers, allocated in declaration order; temporaries above them. A local
//!   that is captured and assigned lives in a cell (`NewCell` at each execution of its
//!   declaration, so loop iterations get fresh variables); captured read-only locals are captured
//!   by value. Nothing has to be closed at scope exit.
//! - A numeric `for` keeps its control registers (`limit, step, index`) apart from the loop
//!   variable when the body assigns it, so each iteration starts from the loop's own index and
//!   closures capture per-iteration values.
//! - Locals that are never assigned and are initialized with a constant expression are folded
//!   (as Luau does), and so are arithmetic, comparisons, `not`, `#"literal"`, `and` / `or` and
//!   string concatenation on constants, with Luau's float semantics (constants are deduplicated
//!   by bit pattern, so `-0` and NaN survive).
//! - Branches use 16-bit offsets; a function whose branches do not fit is compiled again with
//!   inverted conditions over 24-bit `JumpX` trampolines.
//! - `return f(...)` is a `TailCall` only with [`Options::tail_calls`] (off by default, as upstream).
//! - The main chunk's `export` bindings are stored into a fresh table at the end of the chunk,
//!   frozen with `table.freeze` and returned (as upstream Luau does).

use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use lumen_vm::bytecode::{Builder, Label, Lang, Op, Proto, CAPTURE_REG, CAPTURE_UPVAL, CMP_NEGATE};

use crate::ast::*;
use crate::extops;
use crate::ops::num_arith;
use crate::table::Tm;

/// What the compiler needs from the language its prototypes run on.
pub trait CompileTarget: Lang {
    /// A string constant.
    fn str_const(s: &[u8]) -> Self::Value;
    /// The language data of a compiled prototype.
    fn proto_data(info: &FuncInfo<'_>) -> Self::ProtoData;
    /// The class object a class declaration starts from (upstream builds it when the chunk
    /// loads; `NEW_CLASS` loads it). A target without classes gets a placeholder.
    fn class_const(shape: &ClassShape<'_>) -> Self::Value {
        Self::str_const(shape.name)
    }
}

/// Facts about a compiled function, for [`CompileTarget::proto_data`].
pub struct FuncInfo<'a> {
    /// The chunk name (`script` in `script:line:` positions).
    pub chunk: &'a str,
    /// The function's debug name (the chunk name for the main chunk).
    pub name: &'a str,
    /// The line it is defined on (0 for the main chunk).
    pub line: u32,
    /// The name is inferred from where the function is stored, not written in its declaration.
    pub hinted: bool,
    pub main: bool,
    /// Attributes (`@native`, `@checked`, ...).
    pub attrs: &'a [Rc<str>],
    /// `@native`: a candidate for eager native compilation.
    pub native: bool,
    /// Upvalue names, by index.
    pub upvals: Vec<Rc<str>>,
    /// Parameter names, by register.
    pub params: Vec<Rc<str>>,
    /// The bytecode type of each parameter; empty when type information is off or every
    /// parameter is `Any`.
    pub param_types: Vec<ParamType>,
}

/// A bytecode type (upstream `LuauBytecodeType`), as the type information of a function's
/// parameters records it: what native code may assume, guarded at its entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BcType {
    Any,
    Nil,
    Boolean,
    Number,
    String,
    Table,
    Function,
    Thread,
    Userdata,
    Vector,
    Buffer,
    /// A userdata of the host type [`Options::userdata_types`]`[i]`.
    Tagged(u8),
}

/// A parameter's bytecode type; `optional` also admits `nil`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParamType {
    pub ty: BcType,
    pub optional: bool,
}

impl ParamType {
    const ANY: ParamType = ParamType { ty: BcType::Any, optional: false };

    /// Upstream `getType` once the parser resolved aliases and generics.
    fn of(t: &TypeAnn, userdata_types: &[Rc<str>]) -> ParamType {
        let ty = match t {
            TypeAnn::Any => BcType::Any,
            TypeAnn::Nil => BcType::Nil,
            TypeAnn::Boolean => BcType::Boolean,
            TypeAnn::Number => BcType::Number,
            TypeAnn::String => BcType::String,
            TypeAnn::Thread => BcType::Thread,
            TypeAnn::Buffer => BcType::Buffer,
            TypeAnn::Vector => BcType::Vector,
            TypeAnn::Table => BcType::Table,
            TypeAnn::Function => BcType::Function,
            TypeAnn::Host(n) => match userdata_types.iter().position(|u| u == n) {
                Some(i) => BcType::Tagged(i as u8),
                None => BcType::Userdata,
            },
            TypeAnn::Union(members) => {
                let mut optional = false;
                let mut ty: Option<ParamType> = None;
                for m in members {
                    let et = ParamType::of(m, userdata_types);
                    if et.ty == BcType::Nil && !et.optional {
                        optional = true;
                    } else if ty.is_none() {
                        ty = Some(et);
                    } else if ty != Some(et) {
                        return ParamType::ANY;
                    }
                }
                return match ty {
                    None => ParamType::ANY,
                    Some(t) if t.ty == BcType::Any => ParamType::ANY,
                    Some(t) => ParamType { ty: t.ty, optional: t.optional || optional },
                };
            }
        };
        ParamType { ty, optional: false }
    }
}

/// The members of a class declaration, as upstream's class shape constant lists them.
pub struct ClassShape<'a> {
    pub name: &'a [u8],
    /// Public properties, in declaration order.
    pub props: Vec<&'a [u8]>,
    pub private_props: usize,
    /// Public methods in declaration order, `__init` last when the class does not define it.
    pub methods: Vec<&'a [u8]>,
    pub private_methods: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    pub line: u32,
    pub msg: String,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.line, self.msg)
    }
}

impl std::error::Error for CompileError {}

#[derive(Clone, Debug)]
pub struct Options {
    /// Compile `return f(...)` as a tail call. Off by default: upstream Luau never does (stack
    /// traces and `error` levels keep every frame).
    pub tail_calls: bool,
    /// Count how often statements (1) and expressions too (2) run, for `getcoverage` (`lua_CompileOptions::coverageLevel`).
    pub coverage_level: u8,
    /// 1: record the parameter types of every function (`lua_CompileOptions::typeInfoLevel`);
    /// 0: only in `--!native` modules.
    pub type_info_level: u8,
    /// Host userdata type names that parameter annotations may name
    /// (`lua_CompileOptions::userdataTypes`): a field read of such a parameter asks the host
    /// first in native code ([`extops::GET_UDATA_FIELD`]).
    pub userdata_types: Vec<Rc<str>>,
}

impl Default for Options {
    fn default() -> Self {
        Options { tail_calls: false, coverage_level: 0, type_info_level: 0, userdata_types: Vec::new() }
    }
}

/// Compile a parsed chunk (the main function of `parser::parse`).
pub fn compile<L: CompileTarget>(
    chunk: &FuncBody,
    chunk_name: &str,
) -> Result<Rc<Proto<L>>, CompileError> {
    compile_with::<L>(chunk, chunk_name, &Options::default())
}

pub fn compile_with<L: CompileTarget>(
    chunk: &FuncBody,
    chunk_name: &str,
    opts: &Options,
) -> Result<Rc<Proto<L>>, CompileError> {
    let up = Upvals {
        cell: vec![false; chunk.upvals.len()],
        konst: vec![None; chunk.upvals.len()],
    };
    let mut opts = opts.clone();
    if chunk.attrs.iter().any(|a| &**a == "native") {
        opts.type_info_level = opts.type_info_level.max(1);
    }
    let shapes = crate::shape::analyze(chunk);
    compile_func::<L>(chunk, chunk_name, chunk_name, &opts, &shapes, &up, true)
}

/// Parse and compile source text.
pub fn compile_source<L: CompileTarget>(
    src: &[u8],
    chunk_name: &str,
) -> Result<Rc<Proto<L>>, CompileError> {
    let body = crate::parser::parse(src, chunk_name).map_err(|e| CompileError {
        line: e.line,
        msg: e.msg,
    })?;
    compile::<L>(&body, chunk_name)
}

// ---- constants ---------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Const {
    Nil,
    Bool(bool),
    Num(f64),
    Str(Rc<[u8]>),
}

impl Const {
    fn truthy(&self) -> bool {
        !matches!(self, Const::Nil | Const::Bool(false))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum KKey {
    Nil,
    Bool(bool),
    Num(u64),
    Str(Rc<[u8]>),
}

const FOLD_STRING_LIMIT: usize = 4096;
const MAX_UPVALS: usize = 200;
const NO_REG: u8 = u8::MAX;
/// Positional table items stored per `SET_LIST`.
const LIST_BATCH: usize = 16;

fn small_int(n: f64) -> Option<i64> {
    let i = n as i16;
    (i as f64 == n && !(n == 0.0 && n.is_sign_negative())).then_some(i as i64)
}

/// Folds with the runtime's own number semantics.
fn fold_arith(op: BinOp, a: f64, b: f64) -> Option<f64> {
    let tm = match op {
        BinOp::Add => Tm::Add,
        BinOp::Sub => Tm::Sub,
        BinOp::Mul => Tm::Mul,
        BinOp::Div => Tm::Div,
        BinOp::IDiv => Tm::IDiv,
        BinOp::Mod => Tm::Mod,
        BinOp::Pow => Tm::Pow,
        _ => return None,
    };
    Some(num_arith(tm, a, b))
}

// ---- function compilation ----------------------------------------------------------------------

/// What a function's upvalues are, as its parent knows them.
struct Upvals {
    cell: Vec<bool>,
    konst: Vec<Option<Const>>,
}

enum Fail {
    Err(CompileError),
    /// A 16-bit branch offset overflowed: compile the function again in far mode.
    Far,
}

impl From<CompileError> for Fail {
    fn from(e: CompileError) -> Fail {
        Fail::Err(e)
    }
}

type R<T> = Result<T, Fail>;

fn compile_func<L: CompileTarget>(
    f: &FuncBody,
    name: &str,
    chunk: &str,
    opts: &Options,
    shapes: &crate::shape::Analysis,
    up: &Upvals,
    main: bool,
) -> Result<Rc<Proto<L>>, CompileError> {
    match Func::<L>::new(f, name, chunk, opts, shapes, up, main, false).run() {
        Ok(p) => Ok(p),
        Err(Fail::Err(e)) => Err(e),
        Err(Fail::Far) => match Func::<L>::new(f, name, chunk, opts, shapes, up, main, true).run() {
            Ok(p) => Ok(p),
            Err(Fail::Err(e)) => Err(e),
            Err(Fail::Far) => Err(CompileError {
                line: f.line,
                msg: "function is too large to compile".into(),
            }),
        },
    }
}

struct Loop {
    breaks: Vec<Label>,
    conts: Vec<Label>,
}

/// An assignment target.
#[derive(Clone, Copy)]
enum Lv {
    Local(u8),
    Cell(u8),
    Upval(u8),
    Global(u32),
    Field(u8, u32),
    Index(u8, u8),
    /// A private member: object, class, [`extops::GET_PRIVATE`] aux word.
    Private(u8, u8, u32),
}

struct Func<'a, L: CompileTarget> {
    b: Builder<L>,
    f: &'a FuncBody,
    name: &'a str,
    chunk: &'a str,
    opts: &'a Options,
    shapes: &'a crate::shape::Analysis,
    main: bool,
    far: bool,
    reg: Vec<u8>,
    cell: Vec<bool>,
    kconst: Vec<Option<Const>>,
    up: &'a Upvals,
    free: usize,
    max: usize,
    kmap: HashMap<KKey, u32>,
    /// Import paths to their [`extops::GET_IMPORT`] constant.
    imports: HashMap<Vec<Rc<[u8]>>, u32>,
    loops: Vec<Loop>,
    /// Local variables for debuggers, in declaration order: `(local, register, start, end)`
    /// (`usize::MAX` while in scope), and the indexes of those in scope.
    dbg: Vec<(LocalId, u8, usize, usize)>,
    open: Vec<usize>,
}

impl<'a, L: CompileTarget> Func<'a, L> {
    fn new(
        f: &'a FuncBody,
        name: &'a str,
        chunk: &'a str,
        opts: &'a Options,
        shapes: &'a crate::shape::Analysis,
        up: &'a Upvals,
        main: bool,
        far: bool,
    ) -> Self {
        let cell = f.locals.iter().map(|l| l.captured && l.assigned).collect();
        Func {
            b: Builder::new(name, f.params.len().min(255) as u8, f.vararg),
            f,
            name,
            chunk,
            opts,
            shapes,
            main,
            far,
            reg: vec![NO_REG; f.locals.len()],
            cell,
            kconst: vec![None; f.locals.len()],
            up,
            free: 0,
            max: 0,
            kmap: HashMap::new(),
            imports: HashMap::new(),
            loops: Vec::new(),
            dbg: Vec::new(),
            open: Vec::new(),
        }
    }

    fn fail<T>(&self, line: u32, msg: impl Into<String>) -> R<T> {
        Err(Fail::Err(CompileError {
            line,
            msg: msg.into(),
        }))
    }

    /// The parameters' bytecode types (empty: no type information).
    fn param_types(&self) -> Vec<ParamType> {
        if self.opts.type_info_level == 0 {
            return Vec::new();
        }
        let tys: Vec<ParamType> =
            self.f.param_types.iter().map(|t| ParamType::of(t, &self.opts.userdata_types)).collect();
        if tys.iter().all(|t| *t == ParamType::ANY) {
            return Vec::new();
        }
        tys
    }

    /// The host userdata type of local `id`: a parameter annotated with one of
    /// `Options::userdata_types` and never assigned.
    fn udata_param(&self, id: LocalId) -> Option<u8> {
        if self.opts.type_info_level == 0 || self.opts.userdata_types.is_empty() || self.f.locals[id as usize].assigned {
            return None;
        }
        let i = self.f.params.iter().position(|&p| p == id)?;
        match ParamType::of(self.f.param_types.get(i)?, &self.opts.userdata_types) {
            ParamType { ty: BcType::Tagged(t), optional: false } => Some(t),
            _ => None,
        }
    }

    fn run(mut self) -> R<Rc<Proto<L>>> {
        let f = self.f;
        if f.params.len() > 255 {
            return self.fail(
                f.line,
                "Out of registers when trying to allocate function parameters: exceeded limit 255",
            );
        }
        if f.upvals.len() > MAX_UPVALS {
            return self.fail(
                f.line,
                format!("Out of upvalue registers: exceeded limit {MAX_UPVALS}"),
            );
        }
        self.b.upvals(f.upvals.len() as u8);
        self.at(f.line.max(1));
        let np = self.alloc(f.params.len(), f.line)?;
        for (i, &p) in f.params.iter().enumerate() {
            let r = np + i as u8;
            self.reg[p as usize] = r;
            self.activate(p, r);
            if self.cell[p as usize] {
                self.b.abc(Op::NewCell, r, r, 0);
            }
        }
        for s in &f.body.stats {
            self.stat(s)?;
        }
        if self.main && !f.exports.is_empty() {
            self.exports()?;
        } else {
            self.b.abc(Op::Return, 0, 1, 0);
        }
        self.close_locals(|_| true);
        for &(id, r, s, e) in &self.dbg {
            let name = f.locals[id as usize].name.clone();
            self.b.local(&name, r, s, e, self.cell[id as usize]);
        }
        let names = f
            .upvals
            .iter()
            .enumerate()
            .map(|(i, (n, _))| lumen_vm::bytecode::debug::UpvalName {
                name: n.clone(),
                cell: self.up.cell.get(i).copied().unwrap_or(false),
            })
            .collect();
        self.b.upval_names(names);
        self.b.reserve(self.max.max(1) as u8);
        let info = FuncInfo {
            chunk: self.chunk,
            name: self.name,
            line: f.line,
            main: self.main,
            hinted: f.name.is_empty() && !self.name.is_empty() && !self.main,
            attrs: &f.attrs,
            native: f.attrs.iter().any(|a| &**a == "native"),
            upvals: f.upvals.iter().map(|(n, _)| n.clone()).collect(),
            params: f
                .params
                .iter()
                .map(|&p| f.locals[p as usize].name.clone())
                .collect(),
            param_types: self.param_types(),
        };
        let data = L::proto_data(&info);
        match self.b.finish(data) {
            Ok(p) => Ok(Rc::new(p)),
            Err(e) => Err(Fail::Err(CompileError {
                line: f.line,
                msg: format!("internal compiler error: {e}"),
            })),
        }
    }

    // ---- registers, constants, lines -----------------------------------------------------------

    fn alloc(&mut self, n: usize, line: u32) -> R<u8> {
        let r = self.free;
        if r + n > 255 {
            return self.fail(
                line,
                format!(
                    "Out of registers when trying to allocate {n} registers: exceeded limit 255"
                ),
            );
        }
        self.free += n;
        self.max = self.max.max(self.free);
        Ok(r as u8)
    }

    fn set_free(&mut self, f: usize) {
        self.close_locals(|r| r as usize >= f);
        self.free = f;
        self.max = self.max.max(f);
    }

    /// Local `id` (in register `r`) is in scope from here.
    fn activate(&mut self, id: LocalId, r: u8) {
        self.open.push(self.dbg.len());
        self.dbg.push((id, r, self.b.pc(), usize::MAX));
    }

    /// End the scope of the locals in scope whose register `pick` selects.
    fn close_locals(&mut self, pick: impl Fn(u8) -> bool) {
        let pc = self.b.pc();
        let dbg = &mut self.dbg;
        self.open.retain(|&i| {
            if pick(dbg[i].1) {
                dbg[i].3 = pc;
                false
            } else {
                true
            }
        });
    }

    fn at(&mut self, line: u32) {
        if line != 0 {
            self.b.line(line);
        }
    }

    fn konst(&mut self, c: &Const) -> u32 {
        let key = match c {
            Const::Nil => KKey::Nil,
            Const::Bool(b) => KKey::Bool(*b),
            Const::Num(n) => KKey::Num(n.to_bits()),
            Const::Str(s) => KKey::Str(s.clone()),
        };
        if let Some(&k) = self.kmap.get(&key) {
            return k;
        }
        let v = match c {
            Const::Nil => L::Value::default(),
            Const::Bool(b) => L::from_bool(*b),
            Const::Num(n) => L::from_num(*n),
            Const::Str(s) => L::str_const(s),
        };
        let k = self.b.konst(v);
        self.kmap.insert(key, k);
        k
    }

    fn kstr(&mut self, s: &[u8]) -> u32 {
        self.konst(&Const::Str(s.into()))
    }

    /// The import path of a global or a `g.a` / `g.a.b` chain from a global the chunk never
    /// assigns (upstream's `canImport` / `canImportChain`; `_G` is mutable).
    fn import_path(&self, e: &Expr) -> Option<Vec<Rc<[u8]>>> {
        let written = |n: &Rc<str>| self.shapes.written.contains(n);
        let root = |o: &Expr| match &o.kind {
            ExprKind::Global(n) if !written(n) && &**n != "_G" => Some(Rc::<[u8]>::from(n.as_bytes())),
            _ => None,
        };
        let key = |k: &Expr| match &k.kind {
            ExprKind::Str(s) => Some(s.clone()),
            _ => None,
        };
        match &e.kind {
            ExprKind::Global(n) if !written(n) => Some(vec![n.as_bytes().into()]),
            ExprKind::Index(o, k) => {
                let k = key(k)?;
                if let Some(r) = root(o) {
                    return Some(vec![r, k]);
                }
                let ExprKind::Index(o2, k2) = &o.kind else { return None };
                Some(vec![root(o2)?, key(k2)?, k])
            }
            _ => None,
        }
    }

    /// Load an importable global (chain) into `t` with [`extops::GET_IMPORT`]; false when `e` is
    /// not one.
    fn import(&mut self, e: &Expr, t: u8) -> bool {
        let Some(path) = self.import_path(e) else { return false };
        let n = path.len();
        let k = match self.imports.get(&path) {
            Some(&k) => k,
            None => {
                let k = self.b.konst(L::Value::default());
                for p in &path {
                    self.b.konst(L::str_const(p));
                }
                self.imports.insert(path, k);
                k
            }
        };
        self.at(e.line);
        self.b.ext(extops::GET_IMPORT, t, 0, n as u8);
        self.b.aux(k);
        true
    }

    fn load_const(&mut self, r: u8, c: &Const) {
        match c {
            Const::Nil => {
                self.b.abc(Op::LoadNil, r, 0, 0);
            }
            Const::Bool(v) => {
                self.b.abc(Op::LoadBool, r, *v as u8, 0);
            }
            Const::Num(n) if small_int(*n).is_some() => {
                let _ = self.b.load_int(r, small_int(*n).unwrap_or(0));
            }
            _ => {
                let k = self.konst(c);
                self.b.load_k(r, k);
            }
        }
    }

    fn mov(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.b.abc(Op::Move, dst, src, 0);
        }
    }

    // ---- branches ------------------------------------------------------------------------------

    fn jmp(&mut self) -> Label {
        if self.far {
            self.b.jump_far()
        } else {
            self.b.jump(Op::Jump, 0)
        }
    }

    /// Jump when the truthiness of `R(r)` is `when`.
    fn jif(&mut self, when: bool, r: u8) -> Label {
        let (op, inv) = if when {
            (Op::JumpIf, Op::JumpIfNot)
        } else {
            (Op::JumpIfNot, Op::JumpIf)
        };
        if self.far {
            self.b.ad(inv, r, 1);
            self.b.jump_far()
        } else {
            self.b.jump(op, r)
        }
    }

    /// Jump when `(R(a) op R(b)) != negate`.
    fn jcmp(&mut self, op: Op, a: u8, b: u8, negate: bool) -> Label {
        if self.far {
            self.b.ad(op, a, 1);
            self.b.aux(b as u32 | if negate { 0 } else { CMP_NEGATE });
            self.b.jump_far()
        } else {
            self.b.cmp_jump(op, a, b, negate)
        }
    }

    fn patch(&mut self, l: Label, target: usize) -> R<()> {
        match self.b.patch(l, target) {
            Ok(()) => Ok(()),
            Err(_) if !self.far => Err(Fail::Far),
            Err(_) => self.fail(
                self.f.line,
                "Exceeded function instruction limit; split the function into parts to compile",
            ),
        }
    }

    fn here(&mut self, l: Label) -> R<()> {
        let pc = self.b.pc();
        self.patch(l, pc)
    }

    fn here_all(&mut self, ls: Vec<Label>) -> R<()> {
        for l in ls {
            self.here(l)?;
        }
        Ok(())
    }

    /// An unconditional loop backedge.
    fn back(&mut self, target: usize) -> R<()> {
        if self.far {
            let l = self.b.jump_far();
            self.patch(l, target)
        } else {
            self.b
                .jump_to(Op::JumpBack, 0, None, target)
                .map_err(|_| Fail::Far)
        }
    }

    /// `ForNLoop` / `ForGenLoop` back to `target`.
    fn loop_back(&mut self, op: Op, a: u8, target: usize) -> R<()> {
        if self.far {
            self.b.ad(op, a, 1);
            self.b.ad(Op::Jump, 0, 1);
            let l = self.b.jump_far();
            self.patch(l, target)
        } else {
            self.b.jump_to(op, a, None, target).map_err(|_| Fail::Far)
        }
    }

    // ---- constant folding ----------------------------------------------------------------------

    fn const_of(&self, e: &Expr) -> Option<Const> {
        Some(match &e.kind {
            ExprKind::Nil => Const::Nil,
            ExprKind::True => Const::Bool(true),
            ExprKind::False => Const::Bool(false),
            ExprKind::Num(n) => Const::Num(*n),
            ExprKind::Str(s) => Const::Str(s.clone()),
            ExprKind::Local(id) => self.kconst[*id as usize].clone()?,
            ExprKind::Upval(i) => self.up.konst.get(*i as usize)?.clone()?,
            ExprKind::Paren(x) => self.const_of(x)?,
            ExprKind::Un(op, x) => {
                let c = self.const_of(x)?;
                match (op, c) {
                    (UnOp::Not, c) => Const::Bool(!c.truthy()),
                    (UnOp::Neg, Const::Num(n)) => Const::Num(-n),
                    (UnOp::Len, Const::Str(s)) => Const::Num(s.len() as f64),
                    _ => return None,
                }
            }
            ExprKind::Bin(op, l, r) => match op {
                BinOp::And | BinOp::Or => {
                    let a = self.const_of(l)?;
                    if a.truthy() == (*op == BinOp::And) {
                        self.const_of(r)?
                    } else {
                        a
                    }
                }
                _ => {
                    let a = self.const_of(l)?;
                    let b = self.const_of(r)?;
                    match (op, a, b) {
                        (BinOp::Eq, a, b) => Const::Bool(a == b),
                        (BinOp::Ne, a, b) => Const::Bool(a != b),
                        (BinOp::Concat, Const::Str(a), Const::Str(b))
                            if a.len() + b.len() <= FOLD_STRING_LIMIT =>
                        {
                            Const::Str([&a[..], &b[..]].concat().into())
                        }
                        (op, Const::Num(a), Const::Num(b)) => match op {
                            BinOp::Lt => Const::Bool(a < b),
                            BinOp::Le => Const::Bool(a <= b),
                            BinOp::Gt => Const::Bool(a > b),
                            BinOp::Ge => Const::Bool(a >= b),
                            _ => Const::Num(fold_arith(*op, a, b)?),
                        },
                        _ => return None,
                    }
                }
            },
            _ => return None,
        })
    }

    // ---- expressions ---------------------------------------------------------------------------

    /// Compile `e` into `R(t)`. `temp`: `t` is a temporary the expression may clobber before it
    /// is done (when it is a local, the expression may still read it).
    fn expr_to(&mut self, e: &Expr, t: u8, temp: bool) -> R<()> {
        self.at(e.line);
        if self.opts.coverage_level >= 2 && e.line != 0 {
            self.b.ext(extops::COVERAGE, 0, 0, 0);
        }
        if let Some(c) = self.const_of(e) {
            self.load_const(t, &c);
            return Ok(());
        }
        let base = self.free;
        match &e.kind {
            ExprKind::Nil
            | ExprKind::True
            | ExprKind::False
            | ExprKind::Num(_)
            | ExprKind::Str(_) => {
                unreachable!("constants are folded")
            }
            ExprKind::Vararg => {
                self.b.abc(Op::Varargs, t, 2, 0);
            }
            ExprKind::Interp(parts, exprs) => self.interp(parts, exprs, t, e.line)?,
            ExprKind::Function(f) => self.closure(f, None, t, e.line)?,
            ExprKind::Table(fields) => {
                if temp {
                    self.table(e, fields, t, e.line)?;
                } else {
                    let r = self.alloc(1, e.line)?;
                    self.table(e, fields, r, e.line)?;
                    self.mov(t, r);
                }
            }
            ExprKind::Bin(op @ (BinOp::And | BinOp::Or), l, r) => {
                if temp {
                    self.and_or(*op, l, r, t)?;
                } else {
                    let x = self.alloc(1, e.line)?;
                    self.and_or(*op, l, r, x)?;
                    self.mov(t, x);
                }
            }
            ExprKind::Bin(BinOp::Concat, ..) => {
                let mut ops = Vec::new();
                self.flatten_concat(e, &mut ops);
                self.concat(&ops, None, t, e.line)?;
            }
            ExprKind::Bin(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                l,
                r,
            ) => {
                let a = self.expr_any(l)?;
                let b = self.expr_any(r)?;
                self.at(e.line);
                let (op, x, y) = match op {
                    BinOp::Eq => (Op::Eq, a, b),
                    BinOp::Ne => (Op::Ne, a, b),
                    BinOp::Lt => (Op::Lt, a, b),
                    BinOp::Le => (Op::Le, a, b),
                    BinOp::Gt => (Op::Lt, b, a),
                    _ => (Op::Le, b, a),
                };
                self.b.abc(op, t, x, y);
            }
            ExprKind::Bin(op, l, r) => {
                let a = self.expr_any(l)?;
                self.arith(*op, a, r, t, e.line)?;
            }
            ExprKind::Un(op, x) => {
                let r = self.expr_any(x)?;
                self.at(e.line);
                let op = match op {
                    UnOp::Neg => Op::Neg,
                    UnOp::Not => Op::Not,
                    UnOp::Len => Op::Len,
                };
                self.b.abc(op, t, r, 0);
            }
            ExprKind::Local(id) => {
                let r = self.local_reg(*id, e.line)?;
                if self.cell[*id as usize] {
                    self.b.abc(Op::GetCell, t, r, 0);
                } else {
                    self.mov(t, r);
                }
            }
            ExprKind::Upval(i) => {
                let op = if self.up.cell[*i as usize] {
                    Op::GetUpvalCell
                } else {
                    Op::GetUpval
                };
                self.b.abc(op, t, *i as u8, 0);
            }
            ExprKind::Global(_) | ExprKind::Index(..) if self.import(e, t) => {}
            ExprKind::Global(n) => {
                let k = self.kstr(n.as_bytes());
                self.b.keyed(Op::GetGlobal, t, 0, k);
            }
            ExprKind::Index(o, k) => {
                let udata = match o.kind {
                    ExprKind::Local(id) => self.udata_param(id),
                    _ => None,
                };
                let o = self.expr_any(o)?;
                match self.const_of(k) {
                    Some(Const::Str(s)) => {
                        let k = self.kstr(&s);
                        self.at(e.line);
                        match udata {
                            Some(ty) => {
                                self.b.ext(extops::GET_UDATA_FIELD, t, o, ty);
                                self.b.aux(k);
                            }
                            None => {
                                self.b.keyed(Op::GetField, t, o, k);
                            }
                        }
                    }
                    _ => {
                        let k = self.expr_any(k)?;
                        self.at(e.line);
                        self.b.abc(Op::GetIndex, t, o, k);
                    }
                }
            }
            ExprKind::Private(o, r) => {
                let (cls, aux) = self.private_target(r, e.line)?;
                let o = self.expr_any(o)?;
                let c = self.expr_any(cls)?;
                self.at(e.line);
                self.b.ext(extops::GET_PRIVATE, t, o, c);
                self.b.aux(aux);
            }
            ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::PrivateMethod(..) => {
                if temp && t as usize + 1 == self.free {
                    self.set_free(t as usize);
                    self.call_at(e, t, 1, false)?;
                } else {
                    let r = self.free as u8;
                    self.call_at(e, r, 1, false)?;
                    self.mov(t, r);
                }
            }
            ExprKind::Paren(x) => self.expr_to(x, t, temp)?,
            ExprKind::IfElse(arms, els) => self.if_expr(arms, els, t, temp)?,
        }
        self.set_free(base);
        Ok(())
    }

    /// A register holding the value of `e`: a plain local's own register, or a new temporary.
    fn expr_any(&mut self, e: &Expr) -> R<u8> {
        let mut x = e;
        while let ExprKind::Paren(inner) = &x.kind {
            x = inner;
        }
        if let ExprKind::Local(id) = x.kind {
            if !self.cell[id as usize] && self.kconst[id as usize].is_none() {
                return self.local_reg(id, e.line);
            }
        }
        self.expr_top(e)
    }

    /// `e` in a new temporary.
    fn expr_top(&mut self, e: &Expr) -> R<u8> {
        let r = self.alloc(1, e.line)?;
        self.expr_to(e, r, true)?;
        Ok(r)
    }

    fn local_reg(&self, id: LocalId, line: u32) -> R<u8> {
        match self.reg[id as usize] {
            NO_REG => self.fail(
                line,
                format!(
                    "internal compiler error: local '{}' used before its declaration",
                    self.f.locals[id as usize].name
                ),
            ),
            r => Ok(r),
        }
    }

    /// `R(t) = R(a) op rhs` for an arithmetic operator.
    fn arith(&mut self, op: BinOp, a: u8, rhs: &Expr, t: u8, line: u32) -> R<()> {
        let (rr, rk) = match op {
            BinOp::Add => (Op::Add, Op::AddK),
            BinOp::Sub => (Op::Sub, Op::SubK),
            BinOp::Mul => (Op::Mul, Op::MulK),
            BinOp::Div => (Op::Div, Op::DivK),
            BinOp::IDiv => (Op::IDiv, Op::IDivK),
            BinOp::Mod => (Op::Mod, Op::ModK),
            BinOp::Pow => (Op::Pow, Op::PowK),
            _ => {
                return self.fail(
                    line,
                    format!("internal compiler error: {op:?} is not arithmetic"),
                )
            }
        };
        if let Some(c @ Const::Num(_)) = self.const_of(rhs) {
            let k = self.konst(&c);
            if k <= 255 {
                self.at(line);
                self.b.abc(rk, t, a, k as u8);
                return Ok(());
            }
        }
        let b = self.expr_any(rhs)?;
        self.at(line);
        self.b.abc(rr, t, a, b);
        Ok(())
    }

    fn and_or(&mut self, op: BinOp, l: &Expr, r: &Expr, t: u8) -> R<()> {
        let and = op == BinOp::And;
        if let Some(c) = self.const_of(l) {
            return if c.truthy() == and {
                self.expr_to(r, t, true)
            } else {
                self.load_const(t, &c);
                Ok(())
            };
        }
        self.expr_to(l, t, true)?;
        let skip = self.jif(!and, t);
        self.expr_to(r, t, true)?;
        self.here(skip)
    }

    fn flatten_concat<'e>(&self, e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match &e.kind {
            ExprKind::Bin(BinOp::Concat, l, r) if self.const_of(e).is_none() => {
                self.flatten_concat(l, out);
                self.flatten_concat(r, out);
            }
            _ => out.push(e),
        }
    }

    /// `R(t) = [R(first) ..] ops[0] .. ops[1] .. ...` as one `Concat` over fresh registers.
    fn concat(&mut self, ops: &[&Expr], first: Option<u8>, t: u8, line: u32) -> R<()> {
        let start = self.free as u8;
        if let Some(f) = first {
            let r = self.alloc(1, line)?;
            self.mov(r, f);
        }
        for e in ops {
            self.expr_top(e)?;
        }
        self.at(line);
        self.b.abc(Op::Concat, t, start, self.free as u8 - 1);
        Ok(())
    }

    fn interp(&mut self, parts: &[Rc<[u8]>], exprs: &[Expr], t: u8, line: u32) -> R<()> {
        let start = self.free;
        for (i, p) in parts.iter().enumerate() {
            if !p.is_empty() {
                let r = self.alloc(1, line)?;
                self.load_const(r, &Const::Str(p.clone()));
            }
            if let Some(e) = exprs.get(i) {
                let r = self.expr_top(e)?;
                if !matches!(self.const_of(e), Some(Const::Str(_))) {
                    self.at(line);
                    self.b.ext(extops::TO_STRING, r, r, 0);
                }
            }
        }
        self.at(line);
        match self.free - start {
            0 => self.load_const(t, &Const::Str(Rc::from(&b""[..]))),
            1 => self.mov(t, start as u8),
            _ => {
                self.b.abc(Op::Concat, t, start as u8, self.free as u8 - 1);
            }
        }
        Ok(())
    }

    /// The `(array, hash)` sizes upstream's compiler allocates a table constructor with.
    fn table_alloc(&self, e: &Expr, fields: &[TableField]) -> (usize, usize) {
        if fields.is_empty() {
            let s = self.shapes.shapes.get(&(e as *const Expr as usize)).copied().unwrap_or_default();
            return (s.0 as usize, s.1 as usize);
        }
        let items = fields.iter().filter(|f| matches!(f, TableField::Item(_))).count();
        let mut hash = fields.len() - items;
        let str_key = |k: &Expr| matches!(k.kind, ExprKind::Str(_));
        let records = fields
            .iter()
            .filter(|f| matches!(f, TableField::Pair(k, _) if str_key(k)))
            .count();
        let mut index = 0usize;
        if items == 0 && hash > 0 {
            for f in fields {
                if let TableField::Pair(k, _) = f {
                    if self.const_of(k) == Some(Const::Num((index + 1) as f64)) {
                        index += 1;
                    }
                }
            }
            if hash == records + index {
                hash = records;
            } else {
                index = 0;
            }
        }
        if items == 0 && index == 0 && hash == records && (1..=32).contains(&records) {
            // A template table (`DUPTABLE`) is sized by its distinct keys.
            let mut seen: Vec<&[u8]> = Vec::new();
            for f in fields {
                if let TableField::Pair(Expr { kind: ExprKind::Str(s), .. }, _) = f {
                    if !seen.contains(&&s[..]) {
                        seen.push(s);
                    }
                }
            }
            return (0, seen.len());
        }
        let vararg_tail = matches!(fields.last(), Some(TableField::Item(Expr { kind: ExprKind::Vararg, .. })));
        (items - vararg_tail as usize + index, hash)
    }

    fn table(&mut self, e: &Expr, fields: &[TableField], t: u8, line: u32) -> R<()> {
        let (array, hash) = self.table_alloc(e, fields);
        self.at(line);
        self.b.ext(extops::NEW_TABLE, t, 0, 0);
        self.b.aux(extops::table_sizes(array, hash));
        let start = self.free;
        let mut index = 1usize;
        let mut pending = 0usize;
        for (i, f) in fields.iter().enumerate() {
            match f {
                TableField::Item(e) => {
                    if i + 1 == fields.len() && e.is_multi() {
                        let r = self.free as u8;
                        self.call_at(e, r, -1, false)?;
                        self.at(line);
                        self.b.ext(extops::SET_LIST, t, start as u8, 0);
                        self.b.aux(index as u32);
                        pending = 0;
                    } else {
                        self.expr_top(e)?;
                        pending += 1;
                        if pending == LIST_BATCH {
                            self.flush_list(t, start, &mut index, &mut pending, line);
                        }
                    }
                }
                TableField::Pair(k, v) => {
                    let s = self.free;
                    match self.const_of(k) {
                        Some(Const::Str(name)) => {
                            let kk = self.kstr(&name);
                            let vr = self.expr_any(v)?;
                            self.at(k.line);
                            self.b.keyed(Op::SetField, vr, t, kk);
                        }
                        _ => {
                            let kr = self.expr_any(k)?;
                            let vr = self.expr_any(v)?;
                            self.at(k.line);
                            self.b.abc(Op::SetIndex, vr, t, kr);
                        }
                    }
                    self.set_free(s);
                }
            }
        }
        if pending > 0 {
            self.flush_list(t, start, &mut index, &mut pending, line);
        }
        self.set_free(start);
        Ok(())
    }

    fn flush_list(
        &mut self,
        t: u8,
        start: usize,
        index: &mut usize,
        pending: &mut usize,
        line: u32,
    ) {
        self.at(line);
        self.b
            .ext(extops::SET_LIST, t, start as u8, *pending as u8 + 1);
        self.b.aux(*index as u32);
        *index += *pending;
        *pending = 0;
        self.set_free(start);
    }

    fn if_expr(
        &mut self,
        arms: &[(Option<LocalId>, Expr, Expr)],
        els: &Expr,
        t: u8,
        temp: bool,
    ) -> R<()> {
        let mut ends = Vec::new();
        let mut done = false;
        for (bind, cond, val) in arms {
            if bind.is_none() {
                if let Some(c) = self.const_of(cond) {
                    if c.truthy() {
                        self.expr_to(val, t, temp)?;
                        done = true;
                        break;
                    }
                    continue;
                }
            }
            let s = self.free;
            let next = self.cond_or_bind(*bind, cond)?;
            self.expr_to(val, t, temp)?;
            self.set_free(s);
            ends.push(self.jmp());
            self.here_all(next)?;
        }
        if !done {
            self.expr_to(els, t, temp)?;
        }
        self.here_all(ends)
    }

    /// The condition of an `if` arm, optionally bound to a local: jumps out when false. The bound
    /// local's register stays allocated.
    fn cond_or_bind(&mut self, bind: Option<LocalId>, cond: &Expr) -> R<Vec<Label>> {
        match bind {
            None => self.cond_jump(cond, false),
            Some(id) => {
                let r = self.declare(id, cond.line)?;
                self.expr_to(cond, r, true)?;
                self.init_local(id, r);
                if !self.f.locals[id as usize].assigned {
                    self.kconst[id as usize] = self.const_of(cond);
                }
                Ok(vec![self.jif(false, r)])
            }
        }
    }

    /// Jumps (returned, to patch) taken when the truthiness of `e` is `when`; falls through
    /// otherwise.
    fn cond_jump(&mut self, e: &Expr, when: bool) -> R<Vec<Label>> {
        if let Some(c) = self.const_of(e) {
            return Ok(if c.truthy() == when {
                vec![self.jmp()]
            } else {
                Vec::new()
            });
        }
        self.at(e.line);
        let s = self.free;
        let out = match &e.kind {
            ExprKind::Paren(x) => return self.cond_jump(x, when),
            ExprKind::Un(UnOp::Not, x) => return self.cond_jump(x, !when),
            ExprKind::Bin(op @ (BinOp::And | BinOp::Or), l, r) => {
                // `and` jumps on false when either side is false; `or` dually.
                let short = (*op == BinOp::Or) == when;
                if short {
                    let mut v = self.cond_jump(l, when)?;
                    v.extend(self.cond_jump(r, when)?);
                    v
                } else {
                    let skip = self.cond_jump(l, !when)?;
                    let v = self.cond_jump(r, when)?;
                    self.here_all(skip)?;
                    v
                }
            }
            ExprKind::Bin(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                l,
                r,
            ) => {
                let a = self.expr_any(l)?;
                let b = self.expr_any(r)?;
                self.at(e.line);
                let (op, x, y, neg) = match op {
                    BinOp::Eq => (Op::JumpIfEq, a, b, !when),
                    BinOp::Ne => (Op::JumpIfEq, a, b, when),
                    BinOp::Lt => (Op::JumpIfLt, a, b, !when),
                    BinOp::Le => (Op::JumpIfLe, a, b, !when),
                    BinOp::Gt => (Op::JumpIfLt, b, a, !when),
                    _ => (Op::JumpIfLe, b, a, !when),
                };
                vec![self.jcmp(op, x, y, neg)]
            }
            _ => {
                let r = self.expr_any(e)?;
                vec![self.jif(when, r)]
            }
        };
        self.set_free(s);
        Ok(out)
    }

    /// A call (or `...`) with its window at `base` (`base` is the first free register), `want`
    /// results there (`-1`: all, up to the top). `tail`: a `TailCall`.
    fn call_at(&mut self, e: &Expr, base: u8, want: i32, tail: bool) -> R<()> {
        debug_assert_eq!(self.free, base as usize);
        let b = match &e.kind {
            ExprKind::Call(f, args) => {
                self.alloc(1, e.line)?;
                self.expr_to(f, base, true)?;
                self.args(args)?
            }
            ExprKind::Method(o, name, args) => {
                self.alloc(2, e.line)?;
                let r = self.expr_any(o)?;
                let k = self.kstr(name.as_bytes());
                self.at(e.line);
                self.b.keyed(Op::Method, base, r, k);
                self.set_free(base as usize + 2);
                match self.args(args)? {
                    0 => 0,
                    b if b < 255 => b + 1,
                    _ => return self.fail(e.line, "Out of registers: too many arguments"),
                }
            }
            ExprKind::PrivateMethod(o, r, args) => {
                let (cls, aux) = self.private_target(r, e.line)?;
                self.alloc(2, e.line)?;
                let o = self.expr_any(o)?;
                let c = self.expr_any(cls)?;
                self.at(e.line);
                self.b.ext(extops::GET_PRIVATE, base, o, c);
                self.b.aux(aux | extops::PRIVATE_NAMECALL);
                self.set_free(base as usize + 2);
                match self.args(args)? {
                    0 => 0,
                    b if b < 255 => b + 1,
                    _ => return self.fail(e.line, "Out of registers: too many arguments"),
                }
            }
            ExprKind::Vararg => {
                if want != 0 {
                    self.at(e.line);
                    self.b.abc(Op::Varargs, base, (want + 1) as u8, 0);
                }
                self.set_free(base as usize + want.max(0) as usize);
                return Ok(());
            }
            _ => return self.fail(e.line, "internal compiler error: not a call"),
        };
        self.at(e.line);
        if tail {
            self.b.abc(Op::TailCall, base, b, 0);
        } else {
            self.b.abc(Op::Call, base, b, (want + 1) as u8);
        }
        if base as usize + want.max(0) as usize > 255 {
            return self.fail(e.line, "Out of registers: exceeded limit 255");
        }
        self.set_free(base as usize + want.max(0) as usize);
        Ok(())
    }

    /// Arguments at the first free register; the `B` operand of the call.
    fn args(&mut self, args: &[Expr]) -> R<u8> {
        Ok(match self.explist(args, -1)? {
            None => 0,
            Some(n) if n < 255 => n as u8 + 1,
            Some(_) => {
                return self.fail(
                    args.last().map_or(0, |e| e.line),
                    "Out of registers: too many arguments",
                )
            }
        })
    }

    /// Evaluate `exprs` into consecutive registers from the first free one, adjusted to `want`
    /// values (`-1`: keep all; a trailing call or `...` then sets the top and `None` comes back).
    fn explist(&mut self, exprs: &[Expr], want: i32) -> R<Option<usize>> {
        let base = self.free;
        let n = exprs.len();
        for (i, e) in exprs.iter().enumerate() {
            if i + 1 == n && e.is_multi() {
                let need = if want < 0 {
                    -1
                } else {
                    (want - i as i32).max(0)
                };
                let at = self.free as u8;
                self.call_at(e, at, need, false)?;
                if want < 0 {
                    return Ok(None);
                }
                self.set_free(base + want as usize);
                return Ok(Some(want as usize));
            }
            self.expr_top(e)?;
        }
        if want < 0 {
            return Ok(Some(n));
        }
        let want = want as usize;
        if want > n {
            let line = exprs.last().map_or(0, |e| e.line);
            let r = self.alloc(want - n, line)?;
            self.b.abc(Op::LoadNil, r, (want - n - 1) as u8, 0);
        }
        self.set_free(base + want);
        Ok(Some(want))
    }

    fn closure(&mut self, f: &Rc<FuncBody>, name: Option<&str>, t: u8, line: u32) -> R<()> {
        let mut caps = Vec::with_capacity(f.upvals.len());
        let mut up = Upvals {
            cell: Vec::new(),
            konst: Vec::new(),
        };
        for (n, src) in &f.upvals {
            match *src {
                UpvalSource::Local(id) => {
                    let r = self.reg[id as usize];
                    if r == NO_REG {
                        return self.fail(
                            line,
                            format!(
                                "internal compiler error: '{n}' captured before its declaration"
                            ),
                        );
                    }
                    caps.push((CAPTURE_REG, r));
                    up.cell.push(self.cell[id as usize]);
                    up.konst.push(self.kconst[id as usize].clone());
                }
                UpvalSource::Upval(j) => {
                    caps.push((CAPTURE_UPVAL, j as u8));
                    up.cell.push(self.up.cell[j as usize]);
                    up.konst.push(self.up.konst[j as usize].clone());
                }
            }
        }
        let p = compile_func::<L>(
            f,
            name.unwrap_or(&f.name),
            self.chunk,
            self.opts,
            self.shapes,
            &up,
            false,
        )?;
        let idx = self.b.child(p);
        if idx > i16::MAX as u32 {
            return self.fail(
                line,
                "Exceeded function limit; simplify the code to compile",
            );
        }
        self.at(line);
        self.b.closure(t, idx, &caps);
        Ok(())
    }

    // ---- assignment ----------------------------------------------------------------------------

    /// An assignment target; `fresh` evaluates its object and key into new temporaries (so later
    /// stores of the same statement cannot change them).
    fn lvalue(&mut self, e: &Expr, fresh: bool) -> R<Lv> {
        Ok(match &e.kind {
            ExprKind::Local(id) => {
                let r = self.local_reg(*id, e.line)?;
                if self.cell[*id as usize] {
                    Lv::Cell(r)
                } else {
                    Lv::Local(r)
                }
            }
            ExprKind::Upval(i) => {
                if !self.up.cell[*i as usize] {
                    return self.fail(
                        e.line,
                        "internal compiler error: assignment to an upvalue without a cell",
                    );
                }
                Lv::Upval(*i as u8)
            }
            ExprKind::Global(n) => Lv::Global(self.kstr(n.as_bytes())),
            ExprKind::Index(o, k) => {
                let o = if fresh {
                    self.expr_top(o)?
                } else {
                    self.expr_any(o)?
                };
                match self.const_of(k) {
                    Some(Const::Str(s)) => Lv::Field(o, self.kstr(&s)),
                    _ => Lv::Index(
                        o,
                        if fresh {
                            self.expr_top(k)?
                        } else {
                            self.expr_any(k)?
                        },
                    ),
                }
            }
            ExprKind::Private(o, r) => {
                let (cls, aux) = self.private_target(r, e.line)?;
                let (o, c) = if fresh {
                    (self.expr_top(o)?, self.expr_top(cls)?)
                } else {
                    (self.expr_any(o)?, self.expr_any(cls)?)
                };
                Lv::Private(o, c, aux)
            }
            _ => return self.fail(e.line, "Assigned expression must be a variable or a field"),
        })
    }

    /// The class expression and aux word of a resolved private access.
    fn private_target<'e>(&self, r: &'e PrivateRef, line: u32) -> R<(&'e Expr, u32)> {
        let Some(res) = r.res.get() else {
            return self.fail(line, "Attempt to access undefined private field");
        };
        let aux = res.index as u32 | (res.is_static as u32) << 8;
        Ok((&r.classes[res.level as usize], aux))
    }

    fn store(&mut self, lv: Lv, v: u8) {
        match lv {
            Lv::Local(r) => self.mov(r, v),
            Lv::Cell(r) => {
                self.b.abc(Op::SetCell, r, v, 0);
            }
            Lv::Upval(i) => {
                self.b.abc(Op::SetUpvalCell, v, i, 0);
            }
            Lv::Global(k) => {
                self.b.keyed(Op::SetGlobal, v, 0, k);
            }
            Lv::Field(o, k) => {
                self.b.keyed(Op::SetField, v, o, k);
            }
            Lv::Index(o, k) => {
                self.b.abc(Op::SetIndex, v, o, k);
            }
            Lv::Private(o, c, aux) => {
                self.b.ext(extops::SET_PRIVATE, v, o, c);
                self.b.aux(aux);
            }
        }
    }

    fn load_lv(&mut self, lv: Lv, t: u8) {
        match lv {
            Lv::Local(r) => self.mov(t, r),
            Lv::Cell(r) => {
                self.b.abc(Op::GetCell, t, r, 0);
            }
            Lv::Upval(i) => {
                self.b.abc(Op::GetUpvalCell, t, i, 0);
            }
            Lv::Global(k) => {
                self.b.keyed(Op::GetGlobal, t, 0, k);
            }
            Lv::Field(o, k) => {
                self.b.keyed(Op::GetField, t, o, k);
            }
            Lv::Index(o, k) => {
                self.b.abc(Op::GetIndex, t, o, k);
            }
            Lv::Private(o, c, aux) => {
                self.b.ext(extops::GET_PRIVATE, t, o, c);
                self.b.aux(aux);
            }
        }
    }

    // ---- statements ----------------------------------------------------------------------------

    fn block(&mut self, b: &Block) -> R<()> {
        let s = self.free;
        for st in &b.stats {
            self.stat(st)?;
        }
        self.set_free(s);
        Ok(())
    }

    /// A register for a new local.
    fn declare(&mut self, id: LocalId, line: u32) -> R<u8> {
        let r = self.alloc(1, line)?;
        self.reg[id as usize] = r;
        Ok(r)
    }

    /// After a local's value is in its register: box it when it needs a cell.
    fn init_local(&mut self, id: LocalId, r: u8) {
        if self.cell[id as usize] {
            self.b.abc(Op::NewCell, r, r, 0);
        }
    }

    fn stat(&mut self, s: &Stat) -> R<()> {
        let start = self.free;
        if self.opts.coverage_level >= 1 {
            if let Some(line) = stat_line(s) {
                self.at(line);
                self.b.ext(extops::COVERAGE, 0, 0, 0);
            }
        }
        match s {
            Stat::Expr(e) => {
                self.at(e.line);
                let r = self.free as u8;
                self.call_at(e, r, 0, false)?;
                self.set_free(start);
            }
            Stat::Local { ids, exprs, line } => self.local_stat(ids, exprs, *line)?,
            Stat::Assign {
                targets,
                exprs,
                line,
            } => {
                self.at(*line);
                self.assign(targets, exprs)?;
                self.set_free(start);
            }
            Stat::Compound {
                target,
                op,
                expr,
                line,
            } => {
                self.at(*line);
                self.compound(target, *op, expr, *line)?;
                self.set_free(start);
            }
            Stat::Do(b) => self.block(b)?,
            Stat::While { bind, cond, body } => {
                let top = self.b.pc();
                self.at(cond.line);
                let exits = match bind {
                    None => self.cond_jump(cond, false)?,
                    Some(id) => {
                        let r = self.declare(*id, cond.line)?;
                        self.expr_to(cond, r, true)?;
                        self.init_local(*id, r);
                        self.activate(*id, r);
                        vec![self.jif(false, r)]
                    }
                };
                self.loops.push(Loop {
                    breaks: Vec::new(),
                    conts: Vec::new(),
                });
                self.block(body)?;
                let lp = self.loops.pop().unwrap_or_else(|| unreachable!());
                for c in lp.conts {
                    self.patch(c, top)?;
                }
                self.back(top)?;
                self.here_all(exits)?;
                self.here_all(lp.breaks)?;
                self.set_free(start);
            }
            Stat::Repeat { body, cond } => {
                let top = self.b.pc();
                self.loops.push(Loop {
                    breaks: Vec::new(),
                    conts: Vec::new(),
                });
                // Locals declared after the first `continue` are out of scope in the condition.
                let mut cond_open = None;
                for st in &body.stats {
                    self.stat(st)?;
                    if cond_open.is_none() && self.loops.last().is_some_and(|l| !l.conts.is_empty()) {
                        cond_open = Some(self.open.len());
                    }
                }
                let lp = self.loops.pop().unwrap_or_else(|| unreachable!());
                if !lp.conts.is_empty() {
                    self.check_continue_until(body, cond)?;
                }
                if let Some(n) = cond_open {
                    let pc = self.b.pc();
                    for i in self.open.split_off(n.min(self.open.len())) {
                        self.dbg[i].3 = pc;
                    }
                }
                self.here_all(lp.conts)?;
                self.at(cond.line);
                let exits = self.cond_jump(cond, true)?;
                self.back(top)?;
                self.here_all(exits)?;
                self.here_all(lp.breaks)?;
                self.set_free(start);
            }
            Stat::If { conds, else_ } => self.if_stat(conds, else_.as_ref())?,
            Stat::Class(c) => self.class(c)?,
            Stat::NumFor {
                var,
                start: from,
                limit,
                step,
                body,
                line,
            } => {
                self.at(*line);
                let base = self.alloc(3, *line)?;
                self.expr_to(from, base + 2, true)?;
                self.expr_to(limit, base, true)?;
                match step {
                    Some(st) => self.expr_to(st, base + 1, true)?,
                    None => self.load_const(base + 1, &Const::Num(1.0)),
                }
                self.at(*line);
                let prep = if self.far {
                    self.b.ad(Op::ForNPrep, base, 1);
                    self.b.ad(Op::Jump, 0, 1);
                    self.b.jump_far()
                } else {
                    self.b.jump(Op::ForNPrep, base)
                };
                let top = self.b.pc();
                if self.f.locals[*var as usize].assigned {
                    let v = self.declare(*var, *line)?;
                    if self.cell[*var as usize] {
                        self.b.abc(Op::NewCell, v, base + 2, 0);
                    } else {
                        self.b.abc(Op::Move, v, base + 2, 0);
                    }
                    self.activate(*var, v);
                } else {
                    self.reg[*var as usize] = base + 2;
                    self.activate(*var, base + 2);
                }
                self.loops.push(Loop {
                    breaks: Vec::new(),
                    conts: Vec::new(),
                });
                self.block(body)?;
                let lp = self.loops.pop().unwrap_or_else(|| unreachable!());
                self.here_all(lp.conts)?;
                self.at(*line);
                self.loop_back(Op::ForNLoop, base, top)?;
                self.here(prep)?;
                self.here_all(lp.breaks)?;
                self.set_free(start);
            }
            Stat::GenFor {
                vars,
                exprs,
                body,
                line,
            } => {
                self.at(*line);
                let base = self.free as u8;
                self.explist(exprs, 3)?;
                if vars.len() > 200 {
                    return self.fail(*line, "Out of registers: too many loop variables");
                }
                self.alloc(vars.len().max(3), *line)?;
                for (i, &v) in vars.iter().enumerate() {
                    self.reg[v as usize] = base + 3 + i as u8;
                }
                self.at(*line);
                let prep = if self.far {
                    self.b.ad(Op::ForGenPrep, base, 0);
                    self.b.jump_far()
                } else {
                    self.b.jump(Op::ForGenPrep, base)
                };
                let top = self.b.pc();
                for &v in vars {
                    let r = self.reg[v as usize];
                    self.init_local(v, r);
                }
                for &v in vars {
                    let r = self.reg[v as usize];
                    self.activate(v, r);
                }
                self.loops.push(Loop {
                    breaks: Vec::new(),
                    conts: Vec::new(),
                });
                self.block(body)?;
                let lp = self.loops.pop().unwrap_or_else(|| unreachable!());
                self.here_all(lp.conts)?;
                self.here(prep)?;
                self.at(*line);
                self.b.abc(Op::ForGenCall, base, 0, vars.len() as u8);
                self.loop_back(Op::ForGenLoop, base, top)?;
                self.here_all(lp.breaks)?;
                self.set_free(start);
            }
            Stat::Function { target, func, line } => {
                self.at(*line);
                let lv = self.lvalue(target, false)?;
                match lv {
                    Lv::Local(r) => self.closure(func, None, r, *line)?,
                    _ => {
                        let t = self.alloc(1, *line)?;
                        self.closure(func, None, t, *line)?;
                        self.at(*line);
                        self.store(lv, t);
                    }
                }
                self.set_free(start);
            }
            Stat::LocalFunction { id, func } => {
                self.at(func.line);
                let r = self.declare(*id, func.line)?;
                if self.cell[*id as usize] {
                    self.b.abc(Op::LoadNil, r, 0, 0);
                    self.b.abc(Op::NewCell, r, r, 0);
                    let t = self.alloc(1, func.line)?;
                    self.closure(func, None, t, func.line)?;
                    self.b.abc(Op::SetCell, r, t, 0);
                    self.set_free(r as usize + 1);
                } else {
                    self.closure(func, None, r, func.line)?;
                }
                self.activate(*id, r);
            }
            Stat::Return { exprs, line } => {
                self.at(*line);
                match exprs.as_slice() {
                    [] => {
                        self.b.abc(Op::Return, 0, 1, 0);
                    }
                    [e] if self.opts.tail_calls
                        && matches!(e.kind, ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::PrivateMethod(..)) =>
                    {
                        let base = self.free as u8;
                        self.call_at(e, base, -1, true)?;
                    }
                    [e] if !e.is_multi() => {
                        let r = self.expr_any(e)?;
                        self.at(*line);
                        self.b.abc(Op::Return, r, 2, 0);
                    }
                    _ => {
                        let base = self.free as u8;
                        let n = self.explist(exprs, -1)?;
                        self.at(*line);
                        let b = match n {
                            None => 0,
                            Some(n) if n < 255 => n as u8 + 1,
                            Some(_) => {
                                return self.fail(*line, "Out of registers: too many return values")
                            }
                        };
                        self.b.abc(Op::Return, base, b, 0);
                    }
                }
                self.set_free(start);
            }
            Stat::Break(line) => {
                self.at(*line);
                let j = self.jmp();
                match self.loops.last_mut() {
                    Some(l) => l.breaks.push(j),
                    None => return self.fail(*line, "break statement must be inside a loop"),
                }
            }
            Stat::Continue(line) => {
                self.at(*line);
                let j = self.jmp();
                match self.loops.last_mut() {
                    Some(l) => l.conts.push(j),
                    None => return self.fail(*line, "continue statement must be inside a loop"),
                }
            }
        }
        Ok(())
    }

    fn local_stat(&mut self, ids: &[LocalId], exprs: &[Expr], line: u32) -> R<()> {
        self.at(line);
        let base = self.free;
        match (ids, exprs) {
            (
                [id],
                [Expr {
                    kind: ExprKind::Function(f),
                    line: fl,
                }],
            ) => {
                let r = self.alloc(1, line)?;
                let name = self.f.locals[*id as usize].name.clone();
                self.closure(f, Some(&name), r, *fl)?;
            }
            _ => {
                if ids.len() > 255 {
                    return self.fail(line, "Out of registers: too many locals");
                }
                self.explist(exprs, ids.len() as i32)?;
            }
        }
        let multi_tail = exprs.last().is_some_and(|e| e.is_multi());
        for (i, &id) in ids.iter().enumerate() {
            let r = (base + i) as u8;
            self.reg[id as usize] = r;
            self.init_local(id, r);
            self.activate(id, r);
            if !self.f.locals[id as usize].assigned {
                self.kconst[id as usize] = if i < exprs.len() {
                    if multi_tail && i + 1 == exprs.len() {
                        None
                    } else {
                        self.const_of(&exprs[i])
                    }
                } else if multi_tail {
                    None
                } else {
                    Some(Const::Nil)
                };
            }
        }
        self.set_free(base + ids.len());
        Ok(())
    }

    fn assign(&mut self, targets: &[Expr], exprs: &[Expr]) -> R<()> {
        if let ([t], [e]) = (targets, exprs) {
            let lv = self.lvalue(t, false)?;
            if let Lv::Local(r) = lv {
                return self.expr_to(e, r, false);
            }
            let v = self.expr_any(e)?;
            self.at(t.line);
            self.store(lv, v);
            return Ok(());
        }
        let mut lvs = Vec::with_capacity(targets.len());
        for t in targets {
            lvs.push(self.lvalue(t, true)?);
        }
        let base = self.free;
        if targets.len() > 255 {
            return self.fail(
                targets[0].line,
                "Out of registers: too many assignment targets",
            );
        }
        self.explist(exprs, targets.len() as i32)?;
        for (i, (lv, t)) in lvs.into_iter().zip(targets).enumerate() {
            self.at(t.line);
            self.store(lv, (base + i) as u8);
        }
        Ok(())
    }

    fn compound(&mut self, target: &Expr, op: BinOp, rhs: &Expr, line: u32) -> R<()> {
        let lv = self.lvalue(target, false)?;
        let cur = match lv {
            Lv::Local(r) => r,
            _ => {
                let t = self.alloc(1, line)?;
                self.at(line);
                self.load_lv(lv, t);
                t
            }
        };
        if op == BinOp::Concat {
            let mut ops = Vec::new();
            self.flatten_concat(rhs, &mut ops);
            self.concat(&ops, Some(cur), cur, line)?;
        } else {
            self.arith(op, cur, rhs, cur, line)?;
        }
        if !matches!(lv, Lv::Local(_)) {
            self.at(line);
            self.store(lv, cur);
        }
        Ok(())
    }

    fn if_stat(&mut self, conds: &[IfArm], else_: Option<&Block>) -> R<()> {
        let mut ends = Vec::new();
        let n = conds.len();
        let mut done = false;
        for (i, arm) in conds.iter().enumerate() {
            self.at(arm.cond.line);
            let last = i + 1 == n && else_.is_none();
            if arm.bind.is_none() {
                if let Some(c) = self.const_of(&arm.cond) {
                    if c.truthy() {
                        self.block(&arm.block)?;
                        done = true;
                        break;
                    }
                    continue;
                }
            }
            let s = self.free;
            let next = self.cond_or_bind(arm.bind, &arm.cond)?;
            self.block(&arm.block)?;
            self.set_free(s);
            if !last && !terminates(&arm.block) {
                ends.push(self.jmp());
            }
            self.here_all(next)?;
        }
        if !done {
            if let Some(b) = else_ {
                self.block(b)?;
            }
        }
        self.here_all(ends)
    }

    fn class(&mut self, c: &ClassDecl) -> R<()> {
        self.at(c.line);
        // `dst` receives the class object; `hidden` is the local private accesses in methods read
        // it from, set right after `NEW_CLASS`, before the methods capture it.
        let (dst, store, hidden) = match &c.target {
            ClassTarget::Local(id) => {
                let r = self.declare(*id, c.line)?;
                let h = self.declare(c.hidden, c.line)?;
                if self.cell[*id as usize] {
                    (self.alloc(1, c.line)?, Some(Lv::Cell(r)), h)
                } else {
                    (r, None, h)
                }
            }
            ClassTarget::Assign(e) => {
                let h = self.declare(c.hidden, c.line)?;
                let (dst, store) = match self.lvalue(e, false)? {
                    Lv::Local(r)
                        if !c
                            .extends
                            .as_ref()
                            .is_some_and(|x| refers_to_reg(self, x, r)) =>
                    {
                        (r, None)
                    }
                    lv => (self.alloc(1, c.line)?, Some(lv)),
                };
                (dst, store, h)
            }
        };
        let sup = match &c.extends {
            Some(e) => self.expr_any(e)?,
            None => extops::NO_SUPER,
        };
        let mut methods: Vec<&[u8]> = c.methods.iter().filter(|m| m.public).map(|m| m.name.as_bytes()).collect();
        if !c.methods.iter().any(|m| &*m.name == "__init") {
            methods.push(b"__init");
        }
        let shape = ClassShape {
            name: c.name.as_bytes(),
            props: c.fields.iter().filter(|f| f.public).map(|f| f.name.as_bytes()).collect(),
            private_props: c.fields.iter().filter(|f| !f.public).count(),
            methods,
            private_methods: c.methods.iter().filter(|m| !m.public).count(),
        };
        let k = self.b.konst(L::class_const(&shape));
        self.at(c.line);
        self.b.ext(
            extops::NEW_CLASS,
            dst,
            sup,
            if c.open { extops::CLASS_OPEN } else { 0 },
        );
        self.b.aux(k);
        self.mov(hidden, dst);
        if let (ClassTarget::Local(_), Some(Lv::Cell(r))) = (&c.target, store) {
            self.b.abc(Op::NewCell, r, dst, 0);
        }
        let mut private_index = 0u32;
        for m in &c.methods {
            let s = self.free;
            let t = self.alloc(1, m.func.line)?;
            self.closure(&m.func, Some(&m.name), t, m.func.line)?;
            let (vis, aux) = if m.public {
                (extops::VIS_PUBLIC, self.kstr(m.name.as_bytes()))
            } else {
                private_index += 1;
                (extops::VIS_PRIVATE, private_index - 1)
            };
            self.at(m.func.line);
            self.b.ext(extops::CLASS_METHOD, dst, vis, t);
            self.b.aux(aux);
            self.set_free(s);
        }
        if let (ClassTarget::Assign(_), Some(lv)) = (&c.target, store) {
            self.store(lv, dst);
        }
        self.set_free(hidden as usize + 1);
        Ok(())
    }

    /// The main chunk's tail: `return table.freeze({ name = value, ... })` over the exports.
    fn exports(&mut self) -> R<()> {
        let f = self.f;
        let exports = &f.exports;
        let t = self.alloc(1, 0)?;
        self.b.ext(extops::NEW_TABLE, t, 0, 0);
        self.b.aux(extops::table_sizes(0, exports.len()));
        for &id in exports {
            let s = self.free;
            let r = self.local_reg(id, 0)?;
            let v = if self.cell[id as usize] {
                let v = self.alloc(1, 0)?;
                self.b.abc(Op::GetCell, v, r, 0);
                v
            } else {
                r
            };
            let k = self.kstr(f.locals[id as usize].name.as_bytes());
            self.b.keyed(Op::SetField, v, t, k);
            self.set_free(s);
        }
        let f = self.alloc(2, 0)?;
        let table = self.kstr(b"table");
        let freeze = self.kstr(b"freeze");
        self.b.keyed(Op::GetGlobal, f, 0, table);
        self.b.keyed(Op::GetField, f, f, freeze);
        self.b.abc(Op::Move, f + 1, t, 0);
        self.b.abc(Op::Call, f, 2, 2);
        self.b.abc(Op::Return, f, 2, 0);
        Ok(())
    }

    /// Luau rejects `continue` in `repeat ... until cond` when `cond` uses a local the `continue`
    /// jumps over.
    fn check_continue_until(&self, body: &Block, cond: &Expr) -> R<()> {
        let Some((i, line)) = body
            .stats
            .iter()
            .enumerate()
            .find_map(|(i, s)| continue_line(s).map(|l| (i, l)))
        else {
            return Ok(());
        };
        let mut later = Vec::new();
        for s in &body.stats[i + 1..] {
            match s {
                Stat::Local { ids, .. } => later.extend(ids.iter().copied()),
                Stat::LocalFunction { id, .. } => later.push(*id),
                Stat::Class(c) => {
                    if let ClassTarget::Local(id) = c.target {
                        later.push(id);
                    }
                }
                _ => {}
            }
        }
        let mut used = Vec::new();
        expr_locals(cond, &mut used);
        match used.into_iter().find(|id| later.contains(id)) {
            Some(id) => self.fail(
                cond.line,
                format!(
                    "Local {} used in the repeat..until condition is undefined because continue statement on line {line} jumps over it",
                    self.f.locals[id as usize].name
                ),
            ),
            None => Ok(()),
        }
    }
}

fn refers_to_reg<L: CompileTarget>(f: &Func<'_, L>, e: &Expr, r: u8) -> bool {
    let mut ids = Vec::new();
    expr_locals(e, &mut ids);
    ids.iter().any(|&id| f.reg[id as usize] == r)
}

/// The block ends in a jump (no fallthrough).
fn terminates(b: &Block) -> bool {
    matches!(
        b.stats.last(),
        Some(Stat::Return { .. } | Stat::Break(_) | Stat::Continue(_))
    )
}

/// The line of a `continue` in `s` that belongs to the enclosing loop.
fn continue_line(s: &Stat) -> Option<u32> {
    let in_block = |b: &Block| b.stats.iter().find_map(continue_line);
    match s {
        Stat::Continue(l) => Some(*l),
        Stat::Do(b) => in_block(b),
        Stat::If { conds, else_ } => conds
            .iter()
            .find_map(|a| in_block(&a.block))
            .or_else(|| else_.as_ref().and_then(in_block)),
        _ => None,
    }
}

/// The locals an expression reads (not through nested functions).
fn expr_locals(e: &Expr, out: &mut Vec<LocalId>) {
    match &e.kind {
        ExprKind::Local(id) => out.push(*id),
        ExprKind::Interp(_, es) => es.iter().for_each(|x| expr_locals(x, out)),
        ExprKind::Table(fields) => {
            for f in fields {
                match f {
                    TableField::Item(v) => expr_locals(v, out),
                    TableField::Pair(k, v) => {
                        expr_locals(k, out);
                        expr_locals(v, out);
                    }
                }
            }
        }
        ExprKind::Bin(_, l, r) | ExprKind::Index(l, r) => {
            expr_locals(l, out);
            expr_locals(r, out);
        }
        ExprKind::Un(_, x) | ExprKind::Paren(x) => expr_locals(x, out),
        ExprKind::Call(f, args) | ExprKind::Method(f, _, args) => {
            expr_locals(f, out);
            args.iter().for_each(|x| expr_locals(x, out));
        }
        ExprKind::Private(o, r) => {
            expr_locals(o, out);
            r.classes.iter().for_each(|x| expr_locals(x, out));
        }
        ExprKind::PrivateMethod(o, r, args) => {
            expr_locals(o, out);
            r.classes.iter().for_each(|x| expr_locals(x, out));
            args.iter().for_each(|x| expr_locals(x, out));
        }
        ExprKind::IfElse(arms, els) => {
            for (_, c, v) in arms {
                expr_locals(c, out);
                expr_locals(v, out);
            }
            expr_locals(els, out);
        }
        _ => {}
    }
}

/// The line a statement starts on, for the coverage counter in front of it (blocks and type
/// aliases have none).
fn stat_line(s: &Stat) -> Option<u32> {
    match s {
        Stat::Expr(e) => Some(e.line),
        Stat::Local { line, .. }
        | Stat::Assign { line, .. }
        | Stat::Compound { line, .. }
        | Stat::NumFor { line, .. }
        | Stat::GenFor { line, .. }
        | Stat::Function { line, .. }
        | Stat::Return { line, .. } => Some(*line),
        Stat::Break(line) | Stat::Continue(line) => Some(*line),
        Stat::LocalFunction { func, .. } => Some(func.line),
        Stat::While { cond, .. } => Some(cond.line),
        Stat::If { conds, .. } => conds.first().map(|a| a.cond.line),
        Stat::Do(_) | Stat::Repeat { .. } | Stat::Class(_) => None,
    }
    .filter(|&l| l != 0)
}
