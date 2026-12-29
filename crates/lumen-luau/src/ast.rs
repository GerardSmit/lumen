//! The syntax tree. Names are resolved by the parser: a local is a [`LocalId`] into its
//! function's [`FuncBody::locals`], an upvalue an index into its [`FuncBody::upvals`], anything
//! else a global. Type annotations are parsed and dropped, except a parameter's, which is kept as the
//! [`TypeAnn`] the bytecode's type information derives from.

use std::rc::Rc;

pub type Line = u32;
pub type LocalId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    IDiv,
    Mod,
    Pow,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    /// The metamethod event name, as runtime errors spell it (`add`, `idiv`).
    pub fn event(self) -> &'static str {
        match self {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div => "div",
            BinOp::IDiv => "idiv",
            BinOp::Mod => "mod",
            BinOp::Pow => "pow",
            BinOp::Concat => "concat",
            _ => "?",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    Len,
}

#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: Line,
}

#[derive(Debug)]
pub enum ExprKind {
    Nil,
    True,
    False,
    Vararg,
    Num(f64),
    Str(Rc<[u8]>),
    /// Interpolated string: `parts.len() == exprs.len() + 1`.
    Interp(Vec<Rc<[u8]>>, Vec<Expr>),
    Function(Rc<FuncBody>),
    Table(Vec<TableField>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Un(UnOp, Box<Expr>),
    Local(LocalId),
    Upval(u32),
    Global(Rc<str>),
    /// `_ENV` where no variable has that name: the environment of the running function.
    Environment,
    Index(Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Method(Box<Expr>, Rc<str>, Vec<Expr>),
    /// `(e)`: truncates a multi-value expression to one value.
    Paren(Box<Expr>),
    /// `if c then a elseif c2 then b else d`; an arm may bind its condition (`if local x = c then x`).
    IfElse(Vec<(Option<LocalId>, Expr, Expr)>, Box<Expr>),
    /// `e._name` in a class method body: a private member of an enclosing class.
    Private(Box<Expr>, Rc<PrivateRef>),
    /// `e:_name(args)` in a class method body.
    PrivateMethod(Box<Expr>, Rc<PrivateRef>, Vec<Expr>),
}

impl Expr {
    pub fn is_multi(&self) -> bool {
        matches!(
            self.kind,
            ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::PrivateMethod(..) | ExprKind::Vararg
        )
    }
}

#[derive(Debug)]
pub enum TableField {
    /// A positional item.
    Item(Expr),
    /// `name = v` / `[k] = v`
    Pair(Expr, Expr),
}

#[derive(Debug)]
pub struct Block {
    pub stats: Vec<Stat>,
}

#[derive(Debug)]
pub enum Stat {
    Expr(Expr),
    Local { ids: Vec<LocalId>, exprs: Vec<Expr>, line: Line },
    Assign { targets: Vec<Expr>, exprs: Vec<Expr>, line: Line },
    Compound { target: Expr, op: BinOp, expr: Expr, line: Line },
    Do(Block),
    /// `while local x = e do`: `bind` is the local the condition value is stored in.
    While { bind: Option<LocalId>, cond: Expr, body: Block },
    /// The condition sees the body's locals.
    Repeat { body: Block, cond: Expr },
    /// `if local x = e then`: an arm may bind its condition value to a local seen only by its block.
    If { conds: Vec<IfArm>, else_: Option<Block> },
    Class(Box<ClassDecl>),
    NumFor { var: LocalId, start: Expr, limit: Expr, step: Option<Expr>, body: Block, line: Line },
    GenFor { vars: Vec<LocalId>, exprs: Vec<Expr>, body: Block, line: Line },
    /// `function a.b.c()` / `function a:m()`: `target` is the assignment target.
    Function { target: Expr, func: Rc<FuncBody>, line: Line },
    LocalFunction { id: LocalId, func: Rc<FuncBody> },
    Return { exprs: Vec<Expr>, line: Line },
    Break(Line),
    Continue(Line),
    /// `goto name`: the innermost [`Stat::Label`] of that name in the blocks around it.
    Goto(Rc<str>, Line),
    /// `::name::`
    Label(Rc<str>, Line),
}

#[derive(Debug, Clone)]
pub struct LocalInfo {
    pub name: Rc<str>,
    /// A nested function refers to it.
    pub captured: bool,
    /// Assigned after its declaration, as a `local function` of Lua that captures itself is by it.
    pub assigned: bool,
    /// Assigned by something else than its declaration.
    pub written: bool,
    /// The chunk itself declares it, outside of its loops: there is one each time the chunk runs.
    pub single: bool,
    /// Its first value is a constant.
    pub fixed: bool,
    /// Declared with `const` (or as a class / export binding): assignment is a syntax error.
    pub constant: bool,
}

impl LocalInfo {
    /// Something else than its declaration assigns it.
    pub(crate) fn write(&mut self) {
        (self.assigned, self.written) = (true, true);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpvalSource {
    /// A local of the enclosing function.
    Local(LocalId),
    /// An upvalue of the enclosing function.
    Upval(u32),
}

#[derive(Debug)]
pub struct FuncBody {
    pub name: Rc<str>,
    /// Parameter locals; for a method the first is `self`.
    pub params: Vec<LocalId>,
    /// The annotation of each parameter (`Any` when it has none; a method's `self` is `Table`).
    pub param_types: Vec<TypeAnn>,
    pub vararg: bool,
    pub body: Block,
    pub line: Line,
    pub locals: Vec<LocalInfo>,
    pub upvals: Vec<(Rc<str>, UpvalSource)>,
    /// `@native`, `@checked`, ...; every function of a `--!native` module has `native`.
    pub attrs: Vec<Rc<str>>,
    /// The main chunk's `export` bindings, in declaration order (the module's exports).
    pub exports: Vec<LocalId>,
    /// The main chunk's: it names the global `setfenv`.
    pub sets_env: bool,
}

#[derive(Debug)]
pub struct IfArm {
    pub bind: Option<LocalId>,
    pub cond: Expr,
    pub block: Block,
}

/// Where a class declaration stores the class object.
#[derive(Debug)]
pub enum ClassTarget {
    /// `local class C` / `const class C` / `export class C`
    Local(LocalId),
    /// `class C`: assigns an existing local, upvalue or global.
    Assign(Expr),
}

#[derive(Debug)]
pub struct ClassField {
    pub name: Rc<str>,
    pub public: bool,
}

#[derive(Debug)]
pub struct ClassMethod {
    pub name: Rc<str>,
    pub public: bool,
    pub func: Rc<FuncBody>,
}

/// A private member access: the enclosing classes at the access (outermost first, each the
/// hidden local holding the class object) and, once the class declaring `name` is parsed, which
/// of them it is.
#[derive(Debug)]
pub struct PrivateRef {
    pub name: Rc<str>,
    pub classes: Vec<Expr>,
    pub res: std::cell::Cell<Option<PrivateRes>>,
}

#[derive(Debug, Clone, Copy)]
pub struct PrivateRes {
    /// Index into [`PrivateRef::classes`].
    pub level: u8,
    /// Index among the declaring class's own private fields or private methods.
    pub index: u8,
    pub is_static: bool,
}

/// `[open] class Name [extends Base] ... end`
#[derive(Debug)]
pub struct ClassDecl {
    pub name: Rc<str>,
    pub target: ClassTarget,
    pub open: bool,
    pub extends: Option<Expr>,
    pub fields: Vec<ClassField>,
    pub methods: Vec<ClassMethod>,
    /// The hidden local holding the class object, for private member access from methods.
    pub hidden: LocalId,
    pub line: Line,
}

/// A parameter's type annotation as far as the bytecode's type information goes (upstream's
/// `getType`): aliases and generics resolved, `T?` a union with `nil`, intersections and
/// anything else `Any`. A name that is no primitive, alias or generic is a host type.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeAnn {
    Any,
    Nil,
    Boolean,
    Number,
    String,
    Thread,
    Buffer,
    Vector,
    Table,
    Function,
    Host(Rc<str>),
    Union(Vec<TypeAnn>),
}
