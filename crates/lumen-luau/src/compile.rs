//! What the Luau frontend and the runtime share about compiling: [`Options`], the facts handed to a
//! language for each prototype ([`FuncInfo`], [`CompileTarget`]), parameter types, class shapes,
//! and the syntax-tree analyses the Lumen IR frontend ([`crate::ir`]) asks for. Source becomes
//! bytecode only through Lumen IR.

use std::fmt;
use std::rc::Rc;

use lumen_vm::bytecode::Lang;

use crate::ast::*;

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

/// When making a function again gives the one that is there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sharing {
    #[default]
    Never,
    /// If what it captures has the values that it had for the first one, as in Luau.
    Values,
    /// If it captures the variables that the last one did, as in Lua.
    Variables,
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
    pub sharing: Sharing,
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
#[derive(Default)]
pub struct Options {
    /// Compile `return f(...)` as a tail call, as Lua does. Off by default: upstream Luau never does
    /// (stack traces and `error` levels keep every frame).
    pub tail_calls: bool,
    /// Count how often statements (1) and expressions too (2) run, for `getcoverage` (`lua_CompileOptions::coverageLevel`).
    pub coverage_level: u8,
    /// 1: record the parameter types of every function (`lua_CompileOptions::typeInfoLevel`);
    /// 0: only in `--!native` modules.
    pub type_info_level: u8,
    /// Host userdata type names that parameter annotations may name
    /// (`lua_CompileOptions::userdataTypes`): a field read of such a parameter asks the host
    /// first in native code ([`crate::extops::GET_UDATA_FIELD`]).
    pub userdata_types: Vec<Rc<str>>,
    /// Look `a.b` up in the globals each time instead of once for the whole chunk
    /// ([`crate::extops::GET_IMPORT`]): the chunk runs where the globals may change.
    pub live_globals: bool,
    /// Take the statements of Lua that Luau reports as errors ([`crate::parser::parse_as`]).
    pub lua_syntax: bool,
    /// Make a new function each time, also of one that captures nothing: the chunk uses `setfenv`,
    /// which changes the function it is given.
    pub always_new: bool,
}


impl Options {
    /// The options for a chunk, which may ask for native code itself.
    pub(crate) fn for_chunk(&self, chunk: &FuncBody) -> Options {
        let mut opts = self.clone();
        if chunk.attrs.iter().any(|a| &**a == "native") {
            opts.type_info_level = opts.type_info_level.max(1);
        }
        opts.always_new |= chunk.sets_env;
        opts
    }
}

/// The language data of the function `f`.
pub(crate) fn proto_info<L: CompileTarget>(
    f: &FuncBody, name: &str, chunk: &str, opts: &Options, main: bool, sharing: Sharing,
) -> L::ProtoData {
    L::proto_data(&FuncInfo {
        chunk,
        name,
        line: f.line,
        main,
        hinted: f.name.is_empty() && !name.is_empty() && !main,
        attrs: &f.attrs,
        native: f.attrs.iter().any(|a| &**a == "native"),
        sharing,
        upvals: f.upvals.iter().map(|(n, _)| n.clone()).collect(),
        params: f.params.iter().map(|&p| f.locals[p as usize].name.clone()).collect(),
        param_types: param_types(f, opts),
    })
}

/// The parameters' bytecode types (empty: no type information).
fn param_types(f: &FuncBody, opts: &Options) -> Vec<ParamType> {
    if opts.type_info_level == 0 {
        return Vec::new();
    }
    let tys: Vec<ParamType> = f.param_types.iter().map(|t| ParamType::of(t, &opts.userdata_types)).collect();
    if tys.iter().all(|t| *t == ParamType::ANY) {
        return Vec::new();
    }
    tys
}

/// The `(array, hash)` sizes upstream's compiler allocates a table constructor with. `number`: the value of a
/// constant key.
pub(crate) fn table_sizes(
    shapes: &crate::shape::Analysis, e: &Expr, fields: &[TableField], number: &dyn Fn(&Expr) -> Option<f64>,
) -> (usize, usize) {
    if fields.is_empty() {
        let s = shapes.shapes.get(&(e as *const Expr as usize)).copied().unwrap_or_default();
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
                if number(k) == Some((index + 1) as f64) {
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

/// The names of a global, or of a member up to two levels below one, that the chunk never assigns.
pub(crate) fn import_path(shapes: &crate::shape::Analysis, e: &Expr) -> Option<Vec<Rc<[u8]>>> {
    let written = |n: &Rc<str>| shapes.written.contains(n);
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

/// The host userdata type that the annotation of the parameter `id` names.
pub(crate) fn udata_param(f: &FuncBody, opts: &Options, id: LocalId) -> Option<u8> {
    if opts.type_info_level == 0 || opts.userdata_types.is_empty() || f.locals[id as usize].assigned {
        return None;
    }
    let i = f.params.iter().position(|&p| p == id)?;
    match ParamType::of(f.param_types.get(i)?, &opts.userdata_types) {
        ParamType { ty: BcType::Tagged(t), optional: false } => Some(t),
        _ => None,
    }
}

/// The line a statement starts on, for the coverage counter in front of it (blocks and type
/// aliases have none).
pub(crate) fn stat_line(s: &Stat) -> Option<u32> {
    match s {
        Stat::Expr(e) => Some(e.line),
        Stat::Local { line, .. }
        | Stat::Assign { line, .. }
        | Stat::Compound { line, .. }
        | Stat::NumFor { line, .. }
        | Stat::GenFor { line, .. }
        | Stat::Function { line, .. }
        | Stat::Return { line, .. } => Some(*line),
        Stat::Break(line) | Stat::Continue(line) | Stat::Goto(_, line) => Some(*line),
        Stat::LocalFunction { func, .. } => Some(func.line),
        Stat::While { cond, .. } => Some(cond.line),
        Stat::If { conds, .. } => conds.first().map(|a| a.cond.line),
        Stat::Do(_) | Stat::Repeat { .. } | Stat::Class(_) | Stat::Label(..) => None,
    }
    .filter(|&l| l != 0)
}
