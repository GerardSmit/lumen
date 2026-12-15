//! The syntax tree. Names keep their spelling; Pascal compares them without case.

use std::rc::Rc;

/// A 1-based source position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
    /// 0: the main file, otherwise one of `source::Files`.
    pub file: u16,
}

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: Rc<str>,
    pub pos: Pos,
}

impl Ident {
    /// The name in the form scopes look it up by.
    pub fn key(&self) -> String {
        self.name.to_ascii_lowercase()
    }
}

/// A source file: a `program` (the header is optional) or a `unit`.
#[derive(Debug, Default)]
pub struct Unit {
    pub name: Option<Ident>,
    pub uses: Vec<Ident>,
    pub decls: Vec<Decl>,
    /// The main block (`begin .. end.`), or a unit's `initialization` part.
    pub main: Vec<Stmt>,
    /// A unit's `finalization` part.
    pub finalization: Vec<Stmt>,
    /// Where the closing `end.` is.
    pub end: Pos,
}

#[derive(Debug)]
pub enum Decl {
    Const { name: Ident, ty: Option<TypeExpr>, value: Expr },
    Type { name: Ident, ty: TypeExpr },
    /// `name1, name2: ty`
    Var { names: Vec<Ident>, ty: TypeExpr },
    Proc(ProcDecl),
    Label(Vec<Ident>),
}

#[derive(Debug)]
pub struct ProcDecl {
    pub name: Ident,
    pub sig: Signature,
    pub body: ProcBody,
}

#[derive(Debug)]
pub enum ProcBody {
    /// `forward;`, or a heading in a unit's `interface` part.
    Forward,
    /// `external 'text';`
    External(Rc<str>),
    Block { decls: Vec<Decl>, body: Vec<Stmt>, end: Pos },
}

#[derive(Debug, Default)]
pub struct Signature {
    pub params: Vec<Param>,
    /// The result type of a function.
    pub ret: Option<TypeExpr>,
    pub is_function: bool,
}

/// One parameter (`a, b: T` gives two).
#[derive(Debug)]
pub struct Param {
    pub name: Ident,
    pub mode: ParamMode,
    /// `None`: an untyped parameter.
    pub ty: Option<Rc<TypeExpr>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamMode {
    Value,
    Const,
    Var,
    Out,
}

#[derive(Debug)]
pub struct TypeExpr {
    pub pos: Pos,
    pub kind: TypeKind,
}

#[derive(Debug)]
pub enum TypeKind {
    Name(Rc<str>),
    /// `(A, B = 3)`
    Enum(Vec<(Ident, Option<Expr>)>),
    /// `set of T`
    Set(Box<TypeExpr>),
    /// `array[lo..hi] of T`; `array[a..b, c..d] of T` nests.
    StaticArray { lo: Expr, hi: Expr, elem: Box<TypeExpr> },
    /// `array of T`
    DynArray(Box<TypeExpr>),
    /// `array of const`
    ConstArray,
    Record(Vec<(Vec<Ident>, TypeExpr)>),
    /// `procedure(..)` / `function(..): T`, with `of object` when `method`.
    Proc { sig: Rc<Signature>, method: bool },
    /// `^T`
    Pointer(Box<TypeExpr>),
}

#[derive(Debug)]
pub struct Stmt {
    pub pos: Pos,
    pub kind: StmtKind,
}

#[derive(Debug)]
pub enum StmtKind {
    Empty,
    Block(Vec<Stmt>),
    /// A call, `break`, `continue` (both are ordinary names) or another expression on its own.
    Expr(Expr),
    Assign { target: Expr, value: Expr },
    If { cond: Expr, then: Box<Stmt>, other: Option<Box<Stmt>> },
    While { cond: Expr, body: Box<Stmt> },
    Repeat { body: Vec<Stmt>, until: Expr },
    For { var: Expr, from: Expr, to: Expr, down: bool, body: Box<Stmt> },
    Case { value: Expr, arms: Vec<CaseArm>, other: Option<Vec<Stmt>> },
    With { values: Vec<Expr>, body: Box<Stmt> },
    /// `try .. except .. end`, `try .. finally .. end`, and the nested forms
    /// `try .. except .. finally .. end` and `try .. finally .. except .. end`. The parts are in
    /// source order.
    Try { body: Vec<Stmt>, parts: Vec<TryPart> },
    /// `exit` or `exit(value)`
    Exit(Option<Expr>),
    Goto(Ident),
    /// `name:` before a statement.
    Label(Ident),
}

#[derive(Debug)]
pub enum TryPart {
    Except(Vec<Stmt>),
    Finally(Vec<Stmt>),
}

#[derive(Debug)]
pub struct CaseArm {
    /// Values, or ranges `lo..hi`.
    pub labels: Vec<(Expr, Option<Expr>)>,
    pub body: Stmt,
}

#[derive(Debug)]
pub struct Expr {
    pub pos: Pos,
    pub kind: ExprKind,
}

#[derive(Debug)]
pub enum ExprKind {
    /// A whole number; one past the range of `Int64` wraps (as a `UInt64`).
    Int(i64),
    Real(f64),
    /// A string that is not one character long.
    Str(Rc<str>),
    /// A one-character string or `#n`, as a UTF-16 unit.
    Char(u16),
    Nil,
    Name(Rc<str>),
    /// `a.b`
    Field(Box<Expr>, Ident),
    /// `a[i, j]`
    Index(Box<Expr>, Vec<Expr>),
    /// `f(x, y)`, also with no arguments (`f()`)
    Call(Box<Expr>, Vec<Expr>),
    /// `p^`
    Deref(Box<Expr>),
    /// `@p`
    AddrOf(Box<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `[a, b..c]`: a set or an array, as its use decides.
    List(Vec<(Expr, Option<Expr>)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    /// `/`
    Div,
    /// `div`
    IntDiv,
    Mod,
    Shl,
    Shr,
    And,
    Or,
    Xor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Is,
    As,
}
