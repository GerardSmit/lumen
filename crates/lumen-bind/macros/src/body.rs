//! `#[op(inline)]`: the steps of a fn, out of its Rust source, in the text that `lumen_common::native::body` reads.
//!
//! A compiler puts them in place of a call, where it can look into the callbacks that the fn gets. So they have to do
//! exactly what the compiled fn does: whatever is not known to is an error here, never an approximation.

use crate::parse::*;
use proc_macro::{Delimiter, Spacing, Span, TokenStream, TokenTree};
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    F64,
    I32,
    U32,
    Bool,
    Unit,
}

impl Ty {
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "f64" => Self::F64,
            "i32" => Self::I32,
            "u32" => Self::U32,
            "bool" => Self::Bool,
            "()" => Self::Unit,
            _ => return None,
        })
    }
    fn whole(self) -> bool {
        matches!(self, Self::I32 | Self::U32)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

impl Bin {
    fn arithmetic(self) -> Option<&'static str> {
        Some(match self {
            Self::Add => "add",
            Self::Sub => "sub",
            Self::Mul => "mul",
            Self::Div => "div",
            _ => return None,
        })
    }
}

struct Node {
    at: Span,
    is: Expr,
}

enum Expr {
    Float(f64),
    Int(String, Option<Ty>),
    Bool(bool),
    Var(String),
    Negate(Box<Node>),
    Not(Box<Node>),
    Binary(Bin, Box<Node>, Box<Node>),
    Cast(Box<Node>, Ty),
    Method(Box<Node>, String, Vec<Node>),
    /// `f.call((..))?`, a call without the `?` is the result of the fn.
    Call { f: String, args: Vec<Node>, tried: bool },
    If(Box<Node>, Block, Option<Box<Node>>),
    While(Box<Node>, Block),
    For(String, Box<Node>, Box<Node>, Block),
    Block(Block),
    Assign(String, Option<Bin>, Box<Node>),
    Return(Option<Box<Node>>),
    Break,
    Continue,
    Ok(Option<Box<Node>>),
    Err,
}

enum Stmt {
    Let { name: String, ty: Option<Ty>, value: Node },
    Expr(Node),
}

struct Block {
    stmts: Vec<Stmt>,
    tail: Option<Box<Node>>,
}

// ---- reading ----------------------------------------------------------------------------------

struct Reader {
    toks: VecDeque<TokenTree>,
    end: Span,
}

fn no<T>(at: Span, what: impl Into<String>) -> Res<T> {
    Err((at, format!("{} (see `inline` in the lumen_bind docs)", what.into())))
}

impl Reader {
    fn new(ts: TokenStream, end: Span) -> Self {
        Self { toks: ts.into_iter().collect(), end }
    }
    fn at(&self) -> Span {
        self.toks.front().map_or(self.end, |t| t.span())
    }
    fn next(&mut self) -> Option<TokenTree> {
        self.toks.pop_front()
    }
    fn is(&self, k: usize, c: char) -> bool {
        self.toks.get(k).is_some_and(|t| is_punct(t, c))
    }
    /// Whether the next tokens are the operator `op`, and no longer one.
    fn sees(&self, op: &str) -> bool {
        let count = op.len();
        for (k, c) in op.chars().enumerate() {
            match self.toks.get(k) {
                Some(TokenTree::Punct(p)) if p.as_char() == c => {
                    let joint = p.spacing() == Spacing::Joint;
                    if k + 1 < count && !joint {
                        return false;
                    }
                    // `a<-b` and `x=-y` join operators that are two.
                    if k + 1 == count && joint && (self.is(count, '=') || op.len() == 1 && self.is(1, c) && c != '-' && c != '!' && c != '?') {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }
    fn takes(&mut self, op: &str) -> bool {
        let there = self.sees(op);
        if there {
            self.toks.drain(..op.len());
        }
        there
    }
    fn word(&mut self, word: &str) -> bool {
        let there = self.toks.front().is_some_and(|t| is_ident(t, word));
        if there {
            self.next();
        }
        there
    }
    fn name(&mut self) -> Res<String> {
        let at = self.at();
        match self.next() {
            Some(TokenTree::Ident(i)) => Ok(i.to_string()),
            _ => no(at, "expected a name"),
        }
    }
    fn group(&mut self, delimiter: Delimiter) -> Option<Reader> {
        match self.toks.front() {
            Some(TokenTree::Group(g)) if g.delimiter() == delimiter => {
                let inner = Reader::new(g.stream(), g.span_close());
                self.next();
                Some(inner)
            }
            _ => None,
        }
    }
    fn block(&mut self) -> Res<Block> {
        let at = self.at();
        match self.group(Delimiter::Brace) {
            Some(inner) => inner.statements(),
            None => no(at, "expected a block"),
        }
    }
    fn ty(&mut self) -> Res<Ty> {
        let at = self.at();
        let name = match self.next() {
            Some(TokenTree::Ident(i)) => i.to_string(),
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis && g.stream().is_empty() => "()".into(),
            _ => String::new(),
        };
        Ty::of(&name).map_or_else(|| no(at, "`inline` knows the types f64, i32, u32 and bool"), Ok)
    }

    fn statements(mut self) -> Res<Block> {
        let mut stmts = Vec::new();
        while !self.toks.is_empty() {
            let at = self.at();
            if self.takes(";") {
                continue;
            }
            if self.is(0, '#') {
                return no(at, "attributes are not taken here");
            }
            if self.word("let") {
                self.word("mut");
                let name = self.name()?;
                let ty = if self.takes(":") { Some(self.ty()?) } else { None };
                if !self.takes("=") {
                    return no(at, "a variable needs its value where it is declared");
                }
                let value = self.expr()?;
                if !self.takes(";") {
                    return no(self.at(), "expected `;`");
                }
                stmts.push(Stmt::Let { name, ty, value });
                continue;
            }
            let block_like = matches!(self.toks.front(), Some(t) if ["if", "while", "for"].iter().any(|w| is_ident(t, w)) || matches!(t, TokenTree::Group(g) if g.delimiter() == Delimiter::Brace));
            // Such a statement ends with its block, whatever follows.
            let node = if block_like { self.atom()? } else { self.expr()? };
            if self.takes(";") {
                stmts.push(Stmt::Expr(node));
            } else if self.toks.is_empty() {
                return Ok(Block { stmts, tail: Some(Box::new(node)) });
            } else if block_like {
                stmts.push(Stmt::Expr(node));
            } else {
                return no(self.at(), "`inline` does not know what follows here");
            }
        }
        Ok(Block { stmts, tail: None })
    }

    fn expr(&mut self) -> Res<Node> {
        let at = self.at();
        if self.word("return") {
            let value = if self.toks.is_empty() || self.is(0, ';') { None } else { Some(Box::new(self.expr()?)) };
            return Ok(Node { at, is: Expr::Return(value) });
        }
        let left = self.binary(0)?;
        let op = [("=", None), ("+=", Some(Bin::Add)), ("-=", Some(Bin::Sub)), ("*=", Some(Bin::Mul)), ("/=", Some(Bin::Div))]
            .into_iter()
            .find(|(op, _)| self.takes(op));
        let Some((_, op)) = op else { return Ok(left) };
        let Expr::Var(name) = left.is else { return no(at, "`inline` assigns to variables only") };
        Ok(Node { at, is: Expr::Assign(name, op, Box::new(self.expr()?)) })
    }

    fn operator(&self) -> Option<(&'static str, Bin, u8)> {
        const OPS: &[(&str, Bin, u8)] = &[
            ("||", Bin::Or, 1),
            ("&&", Bin::And, 2),
            ("<=", Bin::Le, 3),
            (">=", Bin::Ge, 3),
            ("==", Bin::Eq, 3),
            ("!=", Bin::Ne, 3),
            ("<", Bin::Lt, 3),
            (">", Bin::Gt, 3),
            ("+", Bin::Add, 4),
            ("-", Bin::Sub, 4),
            ("*", Bin::Mul, 5),
            ("/", Bin::Div, 5),
        ];
        OPS.iter().find(|(op, ..)| self.sees(op)).copied()
    }

    fn binary(&mut self, least: u8) -> Res<Node> {
        let mut left = self.unary()?;
        while let Some((text, op, strength)) = self.operator().filter(|o| o.2 > least) {
            let at = self.at();
            self.takes(text);
            let right = self.binary(strength)?;
            left = Node { at, is: Expr::Binary(op, Box::new(left), Box::new(right)) };
        }
        Ok(left)
    }

    fn unary(&mut self) -> Res<Node> {
        let mut node = self.prefix()?;
        loop {
            let at = self.at();
            if !self.word("as") { return Ok(node); }
            node = Node { at, is: Expr::Cast(Box::new(node), self.ty()?) };
        }
    }

    fn prefix(&mut self) -> Res<Node> {
        let at = self.at();
        if self.is(0, '-') {
            self.next();
            let inner = self.prefix()?;
            return Ok(match inner.is {
                Expr::Float(x) => Node { at, is: Expr::Float(-x) },
                Expr::Int(digits, ty) => Node { at, is: Expr::Int(format!("-{digits}"), ty) },
                is => Node { at, is: Expr::Negate(Box::new(Node { at: inner.at, is })) },
            });
        }
        if self.is(0, '!') {
            self.next();
            return Ok(Node { at, is: Expr::Not(Box::new(self.prefix()?)) });
        }
        let mut node = self.atom()?;
        loop {
            let at = self.at();
            if self.is(0, '?') {
                self.next();
                match &mut node.is {
                    Expr::Call { tried: tried @ false, .. } => *tried = true,
                    _ => return no(at, "`inline` takes `?` behind the call of a callback only"),
                }
            } else if self.is(0, '.') && !self.is(1, '.') {
                self.next();
                let name = self.name()?;
                let Some(args) = self.group(Delimiter::Parenthesis) else { return no(at, "`inline` does not read fields") };
                let args = args.list()?;
                node = match (node.is, name.as_str()) {
                    (Expr::Var(f), "call") => {
                        let [Node { is: Expr::Block(Block { stmts, tail: None }), .. }] = args.as_slice() else {
                            return no(at, "a callback takes a tuple of arguments");
                        };
                        // The tuple, see `atom`.
                        if !stmts.is_empty() {
                            let Some(Node { is: Expr::Block(b), .. }) = args.into_iter().next() else { unreachable!() };
                            let args = b.stmts.into_iter().filter_map(|s| match s { Stmt::Expr(n) => Some(n), Stmt::Let { .. } => None }).collect();
                            Node { at, is: Expr::Call { f, args, tried: false } }
                        } else {
                            Node { at, is: Expr::Call { f, args: Vec::new(), tried: false } }
                        }
                    }
                    (is, _) => Node { at, is: Expr::Method(Box::new(Node { at: node.at, is }), name, args) },
                };
            } else {
                return Ok(node);
            }
        }
    }

    /// Expressions with commas between them.
    fn list(mut self) -> Res<Vec<Node>> {
        let mut out = Vec::new();
        while !self.toks.is_empty() {
            out.push(self.expr()?);
            if !self.takes(",") && !self.toks.is_empty() {
                return no(self.at(), "`inline` does not know what follows here");
            }
        }
        Ok(out)
    }

    fn atom(&mut self) -> Res<Node> {
        let at = self.at();
        if matches!(self.toks.front(), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace) {
            return Ok(Node { at, is: Expr::Block(self.block()?) });
        }
        if let Some(inner) = self.group(Delimiter::Parenthesis) {
            let tuple = inner.toks.is_empty() || {
                let last = inner.toks.back().is_some_and(|t| is_punct(t, ','));
                last || inner.toks.iter().any(|t| is_punct(t, ','))
            };
            let mut items = inner.list()?;
            if !tuple {
                return match items.pop() {
                    Some(one) if items.is_empty() => Ok(one),
                    _ => no(at, "expected an expression"),
                };
            }
            // Only a callback takes one, which reads the parts out of the block again.
            return Ok(Node { at, is: Expr::Block(Block { stmts: items.into_iter().map(Stmt::Expr).collect(), tail: None }) });
        }
        let Some(token) = self.next() else { return no(at, "expected an expression") };
        match token {
            TokenTree::Literal(l) => number(at, &l.to_string()),
            TokenTree::Ident(word) => match word.to_string().as_str() {
                "true" => Ok(Node { at, is: Expr::Bool(true) }),
                "false" => Ok(Node { at, is: Expr::Bool(false) }),
                "break" => Ok(Node { at, is: Expr::Break }),
                "continue" => Ok(Node { at, is: Expr::Continue }),
                "if" => {
                    if self.toks.front().is_some_and(|t| is_ident(t, "let")) {
                        return no(at, "`inline` does not match patterns");
                    }
                    let test = self.expr()?;
                    let then = self.block()?;
                    let other = if !self.word("else") {
                        None
                    } else if self.toks.front().is_some_and(|t| is_ident(t, "if")) {
                        Some(Box::new(self.atom()?))
                    } else {
                        let at = self.at();
                        Some(Box::new(Node { at, is: Expr::Block(self.block()?) }))
                    };
                    Ok(Node { at, is: Expr::If(Box::new(test), then, other) })
                }
                "while" => {
                    let test = self.expr()?;
                    Ok(Node { at, is: Expr::While(Box::new(test), self.block()?) })
                }
                "for" => {
                    let name = self.name()?;
                    if !self.word("in") {
                        return no(at, "expected `in`");
                    }
                    let from = self.binary(0)?;
                    if !(self.is(0, '.') && self.is(1, '.')) || self.is(2, '=') {
                        return no(self.at(), "`inline` counts over `from..to` only");
                    }
                    self.toks.drain(..2);
                    let to = self.binary(0)?;
                    Ok(Node { at, is: Expr::For(name, Box::new(from), Box::new(to), self.block()?) })
                }
                "Ok" => {
                    let Some(value) = self.group(Delimiter::Parenthesis) else { return no(at, "expected `Ok(..)`") };
                    let value = if matches!(value.toks.front(), Some(TokenTree::Group(g)) if g.stream().is_empty()) { None } else { value.list()?.pop().map(Box::new) };
                    Ok(Node { at, is: Expr::Ok(value) })
                }
                "Err" => {
                    // The fn itself makes the error.
                    if self.group(Delimiter::Parenthesis).is_none() {
                        return no(at, "expected `Err(..)`");
                    }
                    Ok(Node { at, is: Expr::Err })
                }
                word if self.is(0, ':') && self.is(1, ':') => {
                    self.toks.drain(..2);
                    let member = self.name()?;
                    constant(word, &member).map_or_else(|| no(at, format!("`inline` does not know `{word}::{member}`")), |is| Ok(Node { at, is }))
                }
                word if matches!(self.toks.front(), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis) => {
                    no(at, format!("`inline` calls callbacks only, not `{word}`"))
                }
                word if self.is(0, '!') && !self.is(1, '=') => no(at, format!("`inline` runs no macros, `{word}!` is one")),
                word => Ok(Node { at, is: Expr::Var(word.to_string()) }),
            },
            _ => no(at, "`inline` does not know this expression"),
        }
    }
}

fn constant(ty: &str, name: &str) -> Option<Expr> {
    Some(match (ty, name) {
        ("f64", "NAN") => Expr::Float(f64::NAN),
        ("f64", "INFINITY") => Expr::Float(f64::INFINITY),
        ("f64", "NEG_INFINITY") => Expr::Float(f64::NEG_INFINITY),
        ("f64", "MAX") => Expr::Float(f64::MAX),
        ("f64", "MIN") => Expr::Float(f64::MIN),
        ("f64", "EPSILON") => Expr::Float(f64::EPSILON),
        ("i32", "MAX") => Expr::Int(i32::MAX.to_string(), Some(Ty::I32)),
        ("i32", "MIN") => Expr::Int(i32::MIN.to_string(), Some(Ty::I32)),
        ("u32", "MAX") => Expr::Int(u32::MAX.to_string(), Some(Ty::U32)),
        _ => return None,
    })
}

fn number(at: Span, text: &str) -> Res<Node> {
    let text = text.replace('_', "");
    if text.starts_with(|c: char| c.is_ascii_digit()) {
        let hex = text.starts_with("0x") || text.starts_with("0b") || text.starts_with("0o");
        for (suffix, ty) in [("f64", Ty::F64), ("i32", Ty::I32), ("u32", Ty::U32)] {
            let Some(digits) = text.strip_suffix(suffix).filter(|_| !(hex && suffix == "f64")) else { continue };
            if ty == Ty::F64 {
                if let Ok(x) = digits.parse() {
                    return Ok(Node { at, is: Expr::Float(x) });
                }
            } else if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(Node { at, is: Expr::Int(digits.into(), Some(ty)) });
            }
        }
        if text.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(Node { at, is: Expr::Int(text, None) });
        }
        if !hex && text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-')) {
            if let Ok(x) = text.parse() {
                return Ok(Node { at, is: Expr::Float(x) });
            }
        }
    }
    no(at, "`inline` does not know this literal")
}

// ---- writing ----------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
struct Label(usize);

enum Line {
    Text(String),
    Jump(Label),
    Branch(bool, u32, Label),
}

struct Callback {
    args: Vec<Ty>,
    /// None for a result of any type, which only a host knows.
    ret: Ty,
}

enum Held {
    Value(u32, Ty),
    Callback(u32, Callback),
}

struct Loop {
    again: Label,
    done: Label,
}

struct Writer {
    lines: Vec<Line>,
    labels: Vec<Option<usize>>,
    scopes: Vec<Vec<(String, Held)>>,
    regs: u32,
    /// Whether control reaches the next line.
    live: bool,
    /// Whether a callback may have run by now.
    called: bool,
    loops: Vec<Loop>,
    ret: Ty,
    fallible: bool,
}

/// What an expression leaves: a register, or nothing for `()` and where control does not come back.
type Value = Option<(u32, Ty)>;

impl Writer {
    fn line(&mut self, text: String) {
        if self.live {
            self.lines.push(Line::Text(text));
        }
    }
    fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() - 1)
    }
    fn bind(&mut self, label: Label) {
        self.labels[label.0] = Some(self.lines.len());
        self.live |= self.lines.iter().any(|l| matches!(l, Line::Jump(to) | Line::Branch(_, _, to) if *to == label));
    }
    fn jump(&mut self, to: Label) {
        if self.live {
            self.lines.push(Line::Jump(to));
        }
        self.live = false;
    }
    fn branch(&mut self, when: bool, test: u32, to: Label) {
        if self.live {
            self.lines.push(Line::Branch(when, test, to));
        }
    }
    fn ends(&mut self, text: String) {
        self.line(text);
        self.live = false;
    }
    fn reg(&mut self) -> u32 {
        self.regs += 1;
        self.regs - 1
    }
    fn find(&self, name: &str) -> Option<&Held> {
        self.scopes.iter().rev().flat_map(|s| s.iter().rev()).find(|(n, _)| n == name).map(|(_, held)| held)
    }
    fn declare(&mut self, name: String, held: Held) {
        self.scopes.last_mut().expect("a scope").push((name, held));
    }

    /// The type of an expression, None where it has none by itself: a whole literal, and what gives no value.
    fn ty(&self, node: &Node) -> Option<Ty> {
        match &node.is {
            Expr::Float(_) => Some(Ty::F64),
            Expr::Int(_, ty) => *ty,
            Expr::Bool(_) | Expr::Not(_) => Some(Ty::Bool),
            Expr::Var(name) => match self.find(name)? {
                Held::Value(_, ty) => Some(*ty),
                Held::Callback(..) => None,
            },
            Expr::Negate(inner) => self.ty(inner),
            Expr::Binary(op, a, b) => if op.arithmetic().is_some() { self.ty(a).or_else(|| self.ty(b)) } else { Some(Ty::Bool) },
            Expr::Cast(_, ty) => Some(*ty),
            Expr::Method(on, ..) => self.ty(on),
            Expr::Call { f, .. } => match self.find(f)? {
                Held::Callback(_, c) => Some(c.ret),
                Held::Value(..) => None,
            },
            Expr::If(_, then, other) => self.block_ty(then).or_else(|| self.ty(other.as_ref()?)),
            Expr::Block(b) => self.block_ty(b),
            _ => None,
        }
    }
    fn block_ty(&self, b: &Block) -> Option<Ty> {
        // What the block declares is unknown here, which asks for a type where it matters.
        self.ty(b.tail.as_ref()?)
    }

    /// The value of an expression that has one, of type `want`.
    fn value(&mut self, node: &Node, want: Ty) -> Res<u32> {
        match self.expr(node, Some(want))? {
            Some((reg, ty)) if ty == want => Ok(reg),
            Some(_) => no(node.at, "`inline` takes the types f64, i32, u32 and bool as they are, use `as f64`"),
            // Nothing reads what no control reaches.
            None if !self.live => Ok(self.reg()),
            None => no(node.at, "expected a value"),
        }
    }

    /// The values of expressions in order, each as it was when it was read.
    fn values(&mut self, nodes: &[(&Node, Ty)]) -> Res<Vec<u32>> {
        let mut out = Vec::new();
        for (k, (node, ty)) in nodes.iter().enumerate() {
            let mut reg = self.value(node, *ty)?;
            if nodes[k + 1..].iter().any(|(later, _)| changes(later)) {
                let held = self.reg();
                self.line(format!("copy {held} {reg}"));
                reg = held;
            }
            out.push(reg);
        }
        Ok(out)
    }

    fn expr(&mut self, node: &Node, want: Option<Ty>) -> Res<Value> {
        let at = node.at;
        let (dst, ty) = match &node.is {
            Expr::Float(x) => {
                let dst = self.reg();
                self.line(format!("f64 {dst} {x:?}"));
                (dst, Ty::F64)
            }
            Expr::Int(digits, ty) => {
                let Some(ty) = ty.or(want).filter(|ty| ty.whole()) else { return no(at, "give this number a type, as in `0_u32`") };
                let value = if ty == Ty::I32 { digits.parse::<i32>().ok().map(i64::from) } else { digits.parse::<u32>().ok().map(i64::from) };
                let Some(value) = value else { return no(at, "this number does not fit its type") };
                let dst = self.reg();
                self.line(format!("int {dst} {value}"));
                (dst, ty)
            }
            Expr::Bool(b) => {
                let dst = self.reg();
                self.line(format!("bool {dst} {b}"));
                (dst, Ty::Bool)
            }
            Expr::Var(name) => match self.find(name) {
                Some(Held::Value(reg, ty)) => (*reg, *ty),
                Some(Held::Callback(..)) => return no(at, "`inline` only calls a callback"),
                None => return no(at, format!("`inline` knows parameters and local variables only, `{name}` is none")),
            },
            Expr::Negate(inner) => {
                if self.ty(inner) != Some(Ty::F64) {
                    return no(at, "`inline` has no arithmetic on whole numbers, use `as f64`");
                }
                let src = self.value(inner, Ty::F64)?;
                let dst = self.reg();
                self.line(format!("neg {dst} {src}"));
                (dst, Ty::F64)
            }
            Expr::Not(inner) => {
                let src = self.value(inner, Ty::Bool)?;
                let dst = self.reg();
                self.line(format!("not {dst} {src}"));
                (dst, Ty::Bool)
            }
            Expr::Binary(Bin::And | Bin::Or, ..) => {
                let (dst, off, done) = (self.reg(), self.label(), self.label());
                self.test(node, false, off)?;
                self.line(format!("bool {dst} true"));
                self.jump(done);
                self.bind(off);
                self.line(format!("bool {dst} false"));
                self.bind(done);
                (dst, Ty::Bool)
            }
            Expr::Binary(op, a, b) => {
                let Some(ty) = self.ty(a).or_else(|| self.ty(b)) else { return no(at, "the type of this is not clear, give a variable in it one") };
                if let Some(name) = op.arithmetic() {
                    if ty != Ty::F64 {
                        return no(at, "`inline` has no arithmetic on whole numbers, use `as f64`");
                    }
                    let [a, b] = self.values(&[(a, ty), (b, ty)])?[..] else { unreachable!() };
                    let dst = self.reg();
                    self.line(format!("{name} {dst} {a} {b}"));
                    (dst, Ty::F64)
                } else {
                    let [a, b] = self.values(&[(a, ty), (b, ty)])?[..] else { unreachable!() };
                    let (name, a, b) = match op {
                        Bin::Lt => ("lt", a, b),
                        Bin::Le => ("le", a, b),
                        Bin::Gt => ("lt", b, a),
                        Bin::Ge => ("le", b, a),
                        Bin::Eq => ("eq", a, b),
                        _ => ("ne", a, b),
                    };
                    if ty == Ty::Bool && !matches!(op, Bin::Eq | Bin::Ne) {
                        return no(at, "`inline` does not order booleans");
                    }
                    let dst = self.reg();
                    self.line(format!("{name} {dst} {a} {b}"));
                    (dst, Ty::Bool)
                }
            }
            Expr::Cast(inner, to) => {
                let from = self.ty(inner);
                match (from, *to) {
                    (Some(from), to) if from == to => return self.expr(inner, want),
                    (Some(from), Ty::F64) if from.whole() => {
                        let src = self.value(inner, from)?;
                        let dst = self.reg();
                        self.line(format!("float {dst} {src}"));
                        (dst, Ty::F64)
                    }
                    (None, to) if matches!(inner.is, Expr::Int(..)) && to.whole() => return self.expr(inner, Some(to)),
                    _ => return no(at, "`inline` converts whole numbers to f64 only"),
                }
            }
            Expr::Method(on, name, args) => return self.method(at, on, name, args).map(Some),
            Expr::Call { tried: true, .. } => return self.call(node),
            Expr::Call { tried: false, .. } => return no(at, "expected `?` behind the call"),
            Expr::If(test, then, other) => return self.choice(test, then, other.as_deref(), want),
            Expr::Block(b) => return self.block(b, want),
            Expr::While(test, body) => {
                let (again, done) = (self.label(), self.label());
                self.called |= body_calls(body) || calls(test);
                self.labels[again.0] = Some(self.lines.len());
                self.test(test, false, done)?;
                self.repeat(body, again, done, again)?;
                self.bind(done);
                return Ok(None);
            }
            Expr::For(name, from, to, body) => {
                let Some(ty) = self.ty(from).or_else(|| self.ty(to)).filter(|ty| ty.whole()) else {
                    return no(at, "the type of this range is not clear, give a number in it one");
                };
                let [from, to] = self.values(&[(from, ty), (to, ty)])?[..] else { unreachable!() };
                let (at, end, test) = (self.reg(), self.reg(), self.reg());
                self.line(format!("copy {at} {from}"));
                self.line(format!("copy {end} {to}"));
                let (again, next, done) = (self.label(), self.label(), self.label());
                self.called |= body_calls(body);
                self.labels[again.0] = Some(self.lines.len());
                self.line(format!("lt {test} {at} {end}"));
                self.branch(false, test, done);
                self.scopes.push(vec![(name.clone(), Held::Value(at, ty))]);
                self.loops.push(Loop { again: next, done });
                let _ = self.block(body, Some(Ty::Unit))?;
                self.loops.pop();
                self.scopes.pop();
                self.bind(next);
                self.line(format!("next {at}"));
                self.jump(again);
                self.bind(done);
                return Ok(None);
            }
            Expr::Assign(name, op, value) => {
                let Some(&Held::Value(reg, ty)) = self.find(name) else { return no(at, format!("`{name}` is no variable that `inline` knows")) };
                match op {
                    None => {
                        let src = self.value(value, ty)?;
                        self.line(format!("copy {reg} {src}"));
                    }
                    Some(op) => {
                        if ty != Ty::F64 {
                            return no(at, "`inline` has no arithmetic on whole numbers, use `as f64`");
                        }
                        // Rust runs the right side first.
                        let src = self.value(value, ty)?;
                        self.line(format!("{} {reg} {reg} {src}", op.arithmetic().expect("an arithmetic operator")));
                    }
                }
                return Ok(None);
            }
            Expr::Return(value) => {
                match value {
                    Some(value) => self.result(value)?,
                    None => self.ends("return".into()),
                }
                return Ok(None);
            }
            Expr::Break | Expr::Continue => {
                let Some(l) = self.loops.last() else { return no(at, "there is no loop here") };
                let to = if matches!(node.is, Expr::Break) { l.done } else { l.again };
                self.jump(to);
                return Ok(None);
            }
            Expr::Ok(_) | Expr::Err => return no(at, "`inline` takes `Ok` and `Err` as the result of the fn only"),
        };
        Ok(Some((dst, ty)))
    }

    fn repeat(&mut self, body: &Block, again: Label, done: Label, start: Label) -> Res<()> {
        self.loops.push(Loop { again, done });
        let _ = self.block(body, Some(Ty::Unit))?;
        self.loops.pop();
        self.jump(start);
        Ok(())
    }

    /// Go on at `to` when the expression is `when`.
    fn test(&mut self, node: &Node, when: bool, to: Label) -> Res<()> {
        match &node.is {
            Expr::Not(inner) => self.test(inner, !when, to),
            Expr::Binary(op @ (Bin::And | Bin::Or), a, b) => {
                let decides = *op == Bin::Or;
                let before = self.called;
                if when == decides {
                    self.test(a, when, to)?;
                    self.test(b, when, to)?;
                } else {
                    let past = self.label();
                    self.test(a, decides, past)?;
                    self.test(b, when, to)?;
                    self.bind(past);
                }
                self.called |= before;
                Ok(())
            }
            _ => {
                let test = self.value(node, Ty::Bool)?;
                self.branch(when, test, to);
                Ok(())
            }
        }
    }

    /// The register that both ways of a choice leave their value in, for one that has a value.
    fn choice(&mut self, test: &Node, then: &Block, other: Option<&Node>, want: Option<Ty>) -> Res<Value> {
        let (off, done) = (self.label(), self.label());
        self.test(test, false, off)?;
        let (before, dst) = (self.called, self.reg());
        let mut ty = None;
        if let Some((src, of)) = self.block(then, want)? {
            self.line(format!("copy {dst} {src}"));
            ty = Some(of);
        }
        self.jump(done);
        let after = std::mem::replace(&mut self.called, before);
        self.bind(off);
        if let Some(other) = other {
            if let Some((src, of)) = self.expr(other, want.or(ty))? {
                self.line(format!("copy {dst} {src}"));
                ty = Some(of);
            }
        }
        self.called |= after;
        self.bind(done);
        Ok(ty.map(|ty| (dst, ty)))
    }

    fn block(&mut self, b: &Block, want: Option<Ty>) -> Res<Value> {
        self.scopes.push(Vec::new());
        self.statements(b)?;
        let value = match &b.tail {
            Some(tail) => self.expr(tail, want)?,
            None => None,
        };
        self.scopes.pop();
        Ok(value)
    }

    fn statements(&mut self, b: &Block) -> Res<()> {
        for s in &b.stmts {
            match s {
                Stmt::Let { name, ty, value } => {
                    let Some(ty) = ty.or_else(|| self.ty(value)) else { return no(value.at, "give this variable a type, as in `let n: u32 = 0`") };
                    let src = self.value(value, ty)?;
                    let reg = self.reg();
                    self.line(format!("copy {reg} {src}"));
                    self.declare(name.clone(), Held::Value(reg, ty));
                }
                Stmt::Expr(node) => {
                    self.expr(node, None)?;
                }
            }
        }
        Ok(())
    }

    fn method(&mut self, at: Span, on: &Node, name: &str, args: &[Node]) -> Res<(u32, Ty)> {
        let Some(ty) = self.ty(on).filter(|ty| *ty == Ty::F64 || ty.whole() && matches!(name, "min" | "max")) else {
            return no(at, format!("`inline` does not know the method `{name}` of this type"));
        };
        match (name, args) {
            ("abs", []) => {
                let src = self.value(on, ty)?;
                let (dst, zero, test, done) = (self.reg(), self.reg(), self.reg(), self.label());
                self.line(format!("copy {dst} {src}"));
                self.line(format!("f64 {zero} 0.0"));
                self.line(format!("le {test} {dst} {zero}"));
                self.branch(false, test, done);
                self.line(format!("sub {dst} {zero} {dst}"));
                self.bind(done);
                Ok((dst, ty))
            }
            ("min" | "max", [_]) if ty == Ty::F64 => return no(at, "which of two zeros `min` and `max` give depends on the machine, use `if`"),
            ("min" | "max", [other]) => {
                let [a, b] = self.values(&[(on, ty), (other, ty)])?[..] else { unreachable!() };
                let (dst, test, takes, done) = (self.reg(), self.reg(), self.label(), self.label());
                let (low, high) = if name == "min" { (b, a) } else { (a, b) };
                self.line(format!("lt {test} {low} {high}"));
                self.branch(true, test, takes);
                self.line(format!("copy {dst} {a}"));
                self.jump(done);
                self.bind(takes);
                self.line(format!("copy {dst} {b}"));
                self.bind(done);
                Ok((dst, ty))
            }
            ("is_nan", []) => {
                let src = self.value(on, ty)?;
                let dst = self.reg();
                self.line(format!("ne {dst} {src} {src}"));
                Ok((dst, Ty::Bool))
            }
            _ => no(at, format!("`inline` does not know the method `{name}`, but abs and is_nan, and min and max of whole numbers")),
        }
    }

    fn call(&mut self, node: &Node) -> Res<Value> {
        let Expr::Call { f, args, .. } = &node.is else { unreachable!() };
        let (reg, takes, ret) = match self.find(f) {
            Some(Held::Callback(reg, c)) => (*reg, c.args.clone(), c.ret),
            _ => return no(node.at, format!("`{f}` is no callback")),
        };
        if takes.len() != args.len() {
            return no(node.at, "the callback takes another number of arguments");
        }
        let args = self.values(&args.iter().zip(takes).collect::<Vec<_>>())?;
        let dst = self.reg();
        let name = match ret {
            Ty::F64 => "call-number",
            Ty::Bool => "call-truth",
            _ => "call",
        };
        let args: String = args.iter().map(|a| format!(" {a}")).collect();
        self.line(format!("{name} {dst} {reg}{args}"));
        self.called = true;
        Ok((ret != Ty::Unit).then_some((dst, ret)))
    }

    /// End with the expression as the result of the fn.
    fn result(&mut self, node: &Node) -> Res<()> {
        match &node.is {
            Expr::Ok(None) => self.ends("return".into()),
            Expr::Ok(Some(value)) if self.fallible => self.returned(value)?,
            Expr::Err => {
                if self.called {
                    return no(node.at, "`inline` takes no error of the fn itself behind a call of a callback, which would run again");
                }
                self.ends("decline".into());
            }
            Expr::If(test, then, Some(other)) => {
                let off = self.label();
                self.test(test, false, off)?;
                let before = self.called;
                self.result_of(then)?;
                let after = std::mem::replace(&mut self.called, before);
                self.bind(off);
                self.result(other)?;
                self.called |= after;
            }
            Expr::Block(b) => self.result_of(b)?,
            Expr::Return(_) => {
                self.expr(node, None)?;
            }
            Expr::Call { tried: false, .. } if self.fallible => {
                let value = self.call(node)?;
                self.leave(node, value)?;
            }
            _ if self.fallible => return no(node.at, "`inline` takes `Ok(..)`, `Err(..)` or the call of a callback as the result of the fn"),
            _ => self.returned(node)?,
        }
        Ok(())
    }

    fn result_of(&mut self, b: &Block) -> Res<()> {
        self.scopes.push(Vec::new());
        self.statements(b)?;
        match &b.tail {
            Some(tail) => self.result(tail)?,
            None => self.ends("return".into()),
        }
        self.scopes.pop();
        Ok(())
    }

    fn returned(&mut self, node: &Node) -> Res<()> {
        let value = self.expr(node, Some(self.ret))?;
        self.leave(node, value)
    }

    fn leave(&mut self, node: &Node, value: Value) -> Res<()> {
        match value {
            Some((reg, ty)) if ty == self.ret => self.ends(format!("return {reg}")),
            None if self.ret == Ty::Unit || !self.live => self.ends("return".into()),
            _ => return no(node.at, "`inline` returns f64, i32, u32, bool or nothing"),
        }
        Ok(())
    }

    fn finish(self) -> String {
        let place = |label: &Label| self.labels[label.0].expect("a label with a place");
        self.lines
            .iter()
            .map(|line| match line {
                Line::Text(text) => format!("; {text}"),
                Line::Jump(to) => format!("; jump {}", place(to)),
                Line::Branch(when, test, to) => format!("; {} {test} {}", if *when { "if" } else { "unless" }, place(to)),
            })
            .collect()
    }
}

/// Whether running the expression can write a variable.
fn changes(node: &Node) -> bool {
    match &node.is {
        Expr::Assign(..) | Expr::While(..) | Expr::For(..) | Expr::Return(_) | Expr::Break | Expr::Continue => true,
        Expr::Block(b) => block_changes(b),
        Expr::If(test, then, other) => changes(test) || block_changes(then) || other.as_ref().is_some_and(|o| changes(o)),
        Expr::Negate(a) | Expr::Not(a) | Expr::Cast(a, _) => changes(a),
        Expr::Binary(_, a, b) => changes(a) || changes(b),
        Expr::Method(on, _, args) => changes(on) || args.iter().any(changes),
        Expr::Call { args, .. } => args.iter().any(changes),
        Expr::Ok(value) => value.as_ref().is_some_and(|v| changes(v)),
        Expr::Float(_) | Expr::Int(..) | Expr::Bool(_) | Expr::Var(_) | Expr::Err => false,
    }
}

fn block_changes(b: &Block) -> bool {
    b.stmts.iter().any(|s| match s { Stmt::Let { value, .. } => changes(value), Stmt::Expr(n) => changes(n) }) || b.tail.as_ref().is_some_and(|t| changes(t))
}

fn calls(node: &Node) -> bool {
    match &node.is {
        Expr::Call { .. } => true,
        Expr::Block(b) => body_calls(b),
        Expr::If(test, then, other) => calls(test) || body_calls(then) || other.as_ref().is_some_and(|o| calls(o)),
        Expr::While(test, body) => calls(test) || body_calls(body),
        Expr::For(_, from, to, body) => calls(from) || calls(to) || body_calls(body),
        Expr::Negate(a) | Expr::Not(a) | Expr::Cast(a, _) | Expr::Assign(_, _, a) => calls(a),
        Expr::Binary(_, a, b) => calls(a) || calls(b),
        Expr::Method(on, _, args) => calls(on) || args.iter().any(calls),
        Expr::Ok(value) | Expr::Return(value) => value.as_ref().is_some_and(|v| calls(v)),
        Expr::Float(_) | Expr::Int(..) | Expr::Bool(_) | Expr::Var(_) | Expr::Err | Expr::Break | Expr::Continue => false,
    }
}

fn body_calls(b: &Block) -> bool {
    b.stmts.iter().any(|s| match s { Stmt::Let { value, .. } => calls(value), Stmt::Expr(n) => calls(n) }) || b.tail.as_ref().is_some_and(|t| calls(t))
}

// ---- the fn -----------------------------------------------------------------------------------

/// The types of the arguments and of the result of a `Callback<'_, (A, B), R>`.
fn callback(ty: &[TokenTree]) -> Option<Callback> {
    let open = ty.iter().position(|t| is_punct(t, '<'))?;
    if !is_ident(ty.get(open.checked_sub(1)?)?, "Callback") {
        return None;
    }
    let inner = &ty[open + 1..ty.len() - 1];
    let types: Vec<_> = split_commas(inner).into_iter().filter(|t| !t.first().is_some_and(|t| is_punct(t, '\''))).collect();
    let [args, ret] = types.as_slice() else { return None };
    let [TokenTree::Group(args)] = args.as_slice() else { return None };
    let args: Vec<TokenTree> = args.stream().into_iter().collect();
    let of = |ty: &[TokenTree]| Ty::of(&type_str(ty));
    let ret = of(ret).filter(|ty| !ty.whole())?;
    let args = split_commas(&args).iter().map(|ty| of(ty).filter(|ty| *ty != Ty::Unit)).collect::<Option<_>>()?;
    Some(Callback { args, ret })
}

/// The text of the body of the fn in `toks`.
pub fn text(toks: &[TokenTree], sig: &Sig) -> Res<String> {
    let Some(TokenTree::Group(body)) = toks.last() else { return no(sig.name_span, "expected the body of the fn") };
    let ret_ts = sig.ret.as_ref().map_or_else(|| "()".into(), |r| type_str(r));
    let fallible = matches!(base_name(&ret_ts), "Result" | "NativeResult");
    let ret_ts = if fallible {
        let inner = ret_ts.split_once('<').map_or("", |(_, inner)| inner);
        inner.split([',', '>']).next().unwrap_or_default().to_string()
    } else {
        ret_ts
    };
    let Some(ret) = Ty::of(&ret_ts) else { return no(sig.name_span, "`inline` returns f64, i32, u32, bool or nothing, or a `NativeResult` of one") };
    let mut w = Writer {
        lines: Vec::new(),
        labels: Vec::new(),
        scopes: vec![Vec::new()],
        regs: sig.params.len() as u32,
        live: true,
        called: false,
        loops: Vec::new(),
        ret,
        fallible,
    };
    let mut kinds = Vec::new();
    for (k, p) in sig.params.iter().enumerate() {
        if p.attrs.iter().any(|a| matches!(a.path.as_str(), "varargs" | "varkw")) {
            return no(p.span, "`inline` takes a fixed number of parameters");
        }
        if p.attrs.iter().any(|a| a.path == "kwonly") {
            return no(p.span, "`inline` takes parameters that have a position");
        }
        let reg = k as u32;
        let held = match Ty::of(&p.ts).filter(|ty| *ty != Ty::Unit) {
            Some(ty) => {
                kinds.push(p.ts.clone());
                Held::Value(reg, ty)
            }
            None => {
                let Some(c) = callback(&p.ty) else {
                    return no(p.span, "`inline` takes f64, i32, u32, bool and callbacks with types, as in `Callback<'_, (f64, u32), f64>`");
                };
                kinds.push("fn".into());
                Held::Callback(reg, c)
            }
        };
        w.declare(p.name.clone(), held);
    }
    let body = Reader::new(body.stream(), body.span_close()).statements()?;
    w.result_of(&body)?;
    Ok(format!("{}{}", kinds.join(","), w.finish()))
}
