//! The GDScript syntax tree.

use std::rc::Rc;

pub type Line = u32;

#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Rc<str>),
    StrName(Rc<str>),
    NodePath(Rc<str>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    In,
    NotIn,
}

impl BinOp {
    pub fn text(self) -> &'static str {
        use BinOp::*;
        match self {
            Add => "+",
            Sub => "-",
            Mul => "*",
            Div => "/",
            Mod => "%",
            Pow => "**",
            Shl => "<<",
            Shr => ">>",
            BitAnd => "&",
            BitOr => "|",
            BitXor => "^",
            Eq => "==",
            Ne => "!=",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
            And => "and",
            Or => "or",
            In => "in",
            NotIn => "not in",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Pos,
    Not,
    BitNot,
}

/// A type in a declaration: `int`, `Array[int]`, `Dictionary[String, int]`, `Outer.Inner`.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeRef {
    pub path: Vec<Rc<str>>,
    pub params: Vec<TypeRef>,
    pub line: Line,
}

impl TypeRef {
    pub fn name(&self) -> String {
        let mut s = self.path.join(".");
        if !self.params.is_empty() {
            s.push('[');
            s.push_str(&self.params.iter().map(|p| p.name()).collect::<Vec<_>>().join(", "));
            s.push(']');
        }
        s
    }
    pub fn is_variant(&self) -> bool {
        self.path.len() == 1 && &*self.path[0] == "Variant"
    }
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: Line,
    pub col: u32,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Lit(Lit),
    Ident(Rc<str>),
    SelfRef,
    Array(Vec<Expr>),
    /// `{k: v}`; Lua-style `{k = v}` keys are string literals.
    Dict(Vec<(Expr, Expr)>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `a if cond else b`
    Ternary { cond: Box<Expr>, then: Box<Expr>, other: Box<Expr> },
    Is { e: Box<Expr>, ty: TypeRef, negated: bool },
    As { e: Box<Expr>, ty: TypeRef },
    Call { callee: Box<Expr>, args: Vec<Expr> },
    Attr { e: Box<Expr>, name: Rc<str> },
    Index { e: Box<Expr>, idx: Box<Expr> },
    /// `super(args)` (name `None`) or `super.name(args)`; `super.name` without a call when
    /// `args` is `None`.
    Super { name: Option<Rc<str>>, args: Option<Vec<Expr>> },
    Await(Box<Expr>),
    Preload(Box<Expr>),
    /// `$path` / `%name`.
    GetNode { path: Rc<str>, unique: bool },
    Lambda(Rc<Func>),
    /// An assignment met inside an expression (only valid as a statement).
    Assign { target: Box<Expr>, op: Option<BinOp>, value: Box<Expr> },
}

impl Expr {
    pub fn new(kind: ExprKind, line: Line, col: u32) -> Expr {
        Expr { kind, line, col }
    }
}

#[derive(Clone, Debug)]
pub struct Annotation {
    pub name: Rc<str>,
    pub args: Vec<Expr>,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: Rc<str>,
    pub ty: Option<TypeRef>,
    /// `:=` infers the type from the default.
    pub infer: bool,
    pub default: Option<Expr>,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub struct Func {
    pub name: Option<Rc<str>>,
    pub params: Vec<Param>,
    /// `...args`
    pub rest: Option<Param>,
    pub ret: Option<TypeRef>,
    /// `-> void`
    pub ret_void: bool,
    pub body: Vec<Stmt>,
    pub is_static: bool,
    pub annotations: Vec<Annotation>,
    pub line: Line,
    pub end_line: Line,
    pub is_lambda: bool,
    /// No body (`@abstract func f()`).
    pub bodyless: bool,
}

impl Func {
    /// The function an inline accessor of `property` stands for: `@set_<property>(value)` or
    /// `@get_<property>()`.
    pub fn accessor(property: &str, setter: bool, param: &Option<Rc<str>>, body: &[Stmt], line: Line, is_static: bool) -> Func {
        Func {
            name: Some(format!("{}_{property}", if setter { "@set" } else { "@get" }).into()),
            params: if setter {
                vec![Param { name: param.clone().unwrap_or_else(|| "value".into()), ty: None, infer: false, default: None, line }]
            } else {
                vec![]
            },
            rest: None,
            ret: None,
            ret_void: false,
            body: body.to_vec(),
            is_static,
            annotations: vec![],
            line,
            end_line: line,
            is_lambda: false,
            bodyless: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Accessor {
    /// `set(value): body` / `get: body`
    Inline { param: Option<Rc<str>>, body: Vec<Stmt>, line: Line },
    /// `set = name` / `get = name`
    Named(Rc<str>, Line),
}

#[derive(Clone, Debug)]
pub struct VarDecl {
    pub name: Rc<str>,
    pub ty: Option<TypeRef>,
    pub infer: bool,
    pub value: Option<Expr>,
    pub is_static: bool,
    pub annotations: Vec<Annotation>,
    pub setter: Option<Accessor>,
    pub getter: Option<Accessor>,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub name: Rc<str>,
    pub ty: Option<TypeRef>,
    pub infer: bool,
    pub value: Expr,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub struct EnumDecl {
    pub name: Option<Rc<str>>,
    pub values: Vec<(Rc<str>, Option<Expr>, Line)>,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub struct SignalDecl {
    pub name: Rc<str>,
    pub params: Vec<Param>,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub enum Pattern {
    Lit(Expr),
    /// A constant expression (identifier, attribute chain).
    Expr(Expr),
    Bind(Rc<str>, Line),
    Wildcard,
    Array(Vec<Pattern>, bool),
    /// `{key: pattern}`; the value pattern may be absent (`{"key"}`); `..` when open.
    Dict(Vec<(Expr, Option<Pattern>)>, bool),
}

#[derive(Clone, Debug)]
pub struct MatchBranch {
    pub patterns: Vec<Pattern>,
    pub guard: Option<Expr>,
    pub body: Vec<Stmt>,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Var(VarDecl),
    Const(ConstDecl),
    Expr(Expr),
    Assign { target: Expr, op: Option<BinOp>, value: Expr },
    If { cond: Expr, then: Vec<Stmt>, elifs: Vec<(Expr, Vec<Stmt>)>, other: Option<Vec<Stmt>> },
    While { cond: Expr, body: Vec<Stmt> },
    For { var: Rc<str>, ty: Option<TypeRef>, iter: Expr, body: Vec<Stmt> },
    Match { subject: Expr, branches: Vec<MatchBranch> },
    Return(Option<Expr>),
    Break,
    Continue,
    Pass,
    Breakpoint,
    Assert { cond: Expr, msg: Option<Expr> },
}

#[derive(Clone, Debug)]
pub enum Extends {
    /// `extends "res://path.gd"` (optionally followed by `.Inner`).
    Path(Rc<str>, Vec<Rc<str>>),
    /// `extends A.B`
    Name(Vec<Rc<str>>),
}

#[derive(Clone, Debug)]
pub enum Member {
    Var(VarDecl),
    Const(ConstDecl),
    Func(Rc<Func>),
    Signal(SignalDecl),
    Enum(EnumDecl),
    Class(Rc<Class>),
}

#[derive(Clone, Debug, Default)]
pub struct Class {
    pub name: Option<Rc<str>>,
    pub extends: Option<Extends>,
    pub members: Vec<Member>,
    pub annotations: Vec<Annotation>,
    pub is_tool: bool,
    pub is_abstract: bool,
    pub line: Line,
}
