//! Recursive-descent parser for Luau. Resolves names to locals / upvalues / globals while it
//! parses and skips type annotations, type aliases and type functions.

use crate::ast::*;
use crate::lexer::{tokenize, Tok, Token};
use std::rc::Rc;

#[derive(Debug, Clone)]
pub struct SyntaxError {
    pub line: u32,
    pub msg: String,
}

type P<T> = Result<T, SyntaxError>;

struct FuncState {
    locals: Vec<LocalInfo>,
    upvals: Vec<(Rc<str>, UpvalSource)>,
    scopes: Vec<Vec<(Rc<str>, LocalId)>>,
    /// How many locals the scopes have.
    active: usize,
    /// The jumps of each open block.
    jumps: Vec<Jumps>,
    vararg: bool,
}

/// The labels of a block, and the `goto`s in it and in the blocks inside it that have no label yet.
#[derive(Default)]
struct Jumps {
    labels: Vec<Place>,
    gotos: Vec<Place>,
}

/// A label or a `goto`, with how many locals of the block are in scope at it.
struct Place {
    name: Rc<str>,
    line: u32,
    locals: usize,
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    /// The functions being parsed, outermost first. The main one is at [`Parser::main`].
    funcs: Vec<FuncState>,
    main: usize,
    /// A local named `_ENV` was declared, so names that are no variables may be its fields.
    env_declared: bool,
    /// The chunk assigns `_ENV` where no variable has that name.
    env_assigned: bool,
    /// Loop nesting of the current function, for `break` / `continue` checks.
    loops: Vec<u32>,
    exports: Vec<LocalId>,
    /// The classes being declared, outermost first.
    classes: Vec<ClassCtx>,
    /// Inside a class method body (nested functions included): `e._name` is a private access.
    in_method: bool,
    /// A `--!native` module: every function gets the `native` attribute.
    native_module: bool,
    /// Type aliases by name: the token position after the name.
    aliases: std::collections::HashMap<Rc<str>, usize>,
    /// Generic type names in scope while a parameter annotation is classified.
    generics: Vec<Rc<str>>,
    lua: bool,
    /// The names that some `goto` of the chunk has, once asked for.
    goto_targets: std::cell::OnceCell<std::collections::HashSet<Rc<str>>>,
}

/// A class declaration being parsed: its hidden class local and the private accesses waiting for
/// the class that declares them.
struct ClassCtx {
    hidden: Rc<str>,
    pending: Vec<(Rc<PrivateRef>, u32)>,
}

/// Metamethods a class may define (`kAllowedMetamethods`).
const CLASS_METAMETHODS: [&str; 17] = [
    "__init", "__call", "__concat", "__unm", "__add", "__sub", "__mul", "__div", "__mod", "__pow",
    "__tostring", "__eq", "__lt", "__le", "__iter", "__len", "__idiv",
];

/// A single leading underscore marks a private member; `__` names are metamethods.
fn is_private_name(n: &str) -> bool {
    n.starts_with('_') && !n.starts_with("__")
}

/// The error for a member named `n` with the given access, if its name is illegal for it.
fn class_name_error(n: &str, public: bool) -> Option<&'static str> {
    if !public {
        if n.starts_with("__") {
            return Some("Private class properties cannot start with '__'");
        }
        if !n.starts_with('_') {
            return Some("Private class properties must begin with '_'");
        }
    } else if is_private_name(n) {
        return Some("Public class properties cannot begin with '_'");
    }
    None
}

const ENV: &str = "_ENV";

/// The most locals in scope in a function, and the most upvalues of one (upstream's `kMaxLocalCount` and
/// `kMaxUpvalueCount`).
const MAX_LOCALS: usize = 200;
const MAX_UPVALUES: usize = 200;

/// Parses a chunk: the main function (vararg, no parameters).
///
/// `_ENV` names the environment of the running function. In a chunk that assigns it, `_ENV` is a
/// variable around the main function instead, its only upvalue, and every name that is no variable
/// is a field of it. So all functions of the chunk see the assignment.
pub fn parse(src: &[u8], chunk_name: &str) -> P<Rc<FuncBody>> {
    parse_as(src, chunk_name, false)
}

/// [`parse`]. `lua`: also take what Lua's grammar has and Luau reports as an error, empty statements
/// and calls whose `(` starts a new line.
pub fn parse_as(src: &[u8], chunk_name: &str, lua: bool) -> P<Rc<FuncBody>> {
    let toks = tokenize(src).map_err(|e| SyntaxError { line: e.line, msg: e.msg })?;
    let native = header_hotcomment(src, "native");
    let mut p = Parser::new(toks, native, lua);
    let main = p.chunk(chunk_name)?;
    if !p.env_assigned {
        return Ok(main);
    }
    let mut p = Parser::new(p.toks, native, lua);
    p.open_func(false);
    let env = p.new_local(ENV.into());
    p.activate(env)?;
    p.main = 1;
    p.chunk(chunk_name)
}

/// Whether the comments before the first token hold the hot comment `--!name` (upstream only
/// honours header hot comments for `native` and `optimize`).
fn header_hotcomment(src: &[u8], name: &str) -> bool {
    let mut i = 0;
    loop {
        while i < src.len() && src[i].is_ascii_whitespace() {
            i += 1;
        }
        if !src[i..].starts_with(b"--") {
            return false;
        }
        i += 2;
        if src.get(i) == Some(&b'[') {
            let level = src[i + 1..].iter().take_while(|&&c| c == b'=').count();
            if src.get(i + 1 + level) == Some(&b'[') {
                let close: Vec<u8> = [b"]".as_slice(), &vec![b'='; level], b"]"].concat();
                match src[i..].windows(close.len()).position(|w| w == close.as_slice()) {
                    Some(p) => {
                        i += p + close.len();
                        continue;
                    }
                    None => return false,
                }
            }
        }
        let end = src[i..].iter().position(|&c| c == b'\n').map_or(src.len(), |p| i + p);
        if let Some(body) = src[i..end].strip_prefix(b"!") {
            if body.trim_ascii() == name.as_bytes() {
                return true;
            }
        }
        i = end;
    }
}

/// The type aliases a chunk declares (`type Name = T`, `export type Name<A> = T`), each with the
/// token position after its name; parameter annotations resolve through them wherever they are
/// declared, as upstream's type map does.
fn type_aliases(toks: &[Token]) -> std::collections::HashMap<Rc<str>, usize> {
    let mut m = std::collections::HashMap::new();
    for i in 0..toks.len().saturating_sub(2) {
        if let (Tok::Name(kw), Tok::Name(n)) = (&toks[i].tok, &toks[i + 1].tok) {
            if &**kw == "type" && matches!(toks[i + 2].tok, Tok::Assign | Tok::Lt) {
                m.entry(n.clone()).or_insert(i + 2);
            }
        }
    }
    m
}
fn compound_op(t: &Tok) -> Option<BinOp> {
    Some(match t {
        Tok::PlusEq => BinOp::Add,
        Tok::MinusEq => BinOp::Sub,
        Tok::StarEq => BinOp::Mul,
        Tok::SlashEq => BinOp::Div,
        Tok::DSlashEq => BinOp::IDiv,
        Tok::PercentEq => BinOp::Mod,
        Tok::CaretEq => BinOp::Pow,
        Tok::ConcatEq => BinOp::Concat,
        _ => return None,
    })
}

fn binop(t: &Tok) -> Option<(BinOp, u8, u8)> {
    Some(match t {
        Tok::Or => (BinOp::Or, 1, 1),
        Tok::And => (BinOp::And, 2, 2),
        Tok::Lt => (BinOp::Lt, 3, 3),
        Tok::Gt => (BinOp::Gt, 3, 3),
        Tok::Le => (BinOp::Le, 3, 3),
        Tok::Ge => (BinOp::Ge, 3, 3),
        Tok::Ne => (BinOp::Ne, 3, 3),
        Tok::Eq => (BinOp::Eq, 3, 3),
        Tok::Concat => (BinOp::Concat, 5, 4),
        Tok::Plus => (BinOp::Add, 6, 6),
        Tok::Minus => (BinOp::Sub, 6, 6),
        Tok::Star => (BinOp::Mul, 7, 7),
        Tok::Slash => (BinOp::Div, 7, 7),
        Tok::DSlash => (BinOp::IDiv, 7, 7),
        Tok::Percent => (BinOp::Mod, 7, 7),
        Tok::Caret => (BinOp::Pow, 10, 9),
        _ => return None,
    })
}

const UNARY_PRI: u8 = 8;

/// `a`, `a.b`: the field `name` of `on`.
fn field(on: Expr, name: &str, line: u32) -> Expr {
    let key = Expr { kind: ExprKind::Str(name.as_bytes().into()), line };
    Expr { kind: ExprKind::Index(Box::new(on), Box::new(key)), line }
}

enum Res {
    Local(LocalId),
    Upval(u32),
}

impl Parser {
    fn new(toks: Vec<Token>, native_module: bool, lua: bool) -> Parser {
        Parser {
            aliases: type_aliases(&toks),
            toks,
            pos: 0,
            funcs: Vec::new(),
            main: 0,
            env_declared: false,
            env_assigned: false,
            loops: vec![0],
            exports: Vec::new(),
            classes: Vec::new(),
            in_method: false,
            native_module,
            generics: Vec::new(),
            lua,
            goto_targets: std::cell::OnceCell::new(),
        }
    }

    fn chunk(&mut self, name: &str) -> P<Rc<FuncBody>> {
        self.open_func(true);
        let body = self.block()?;
        if self.peek() != &Tok::Eof {
            return self.err_expected("<eof>");
        }
        let fs = self.funcs.pop().unwrap_or_else(|| unreachable!());
        Ok(Rc::new(FuncBody {
            name: name.into(),
            params: Vec::new(),
            param_types: Vec::new(),
            vararg: true,
            body,
            line: 0,
            locals: fs.locals,
            upvals: fs.upvals,
            attrs: if self.native_module { vec!["native".into()] } else { Vec::new() },
            exports: std::mem::take(&mut self.exports),
        }))
    }

    // ---- tokens ------------------------------------------------------------------------------

    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        let i = (self.pos + n).min(self.toks.len() - 1);
        &self.toks[i].tok
    }

    fn line(&self) -> u32 {
        self.toks[self.pos].line
    }

    fn advance(&mut self) -> Tok {
        let t = self.toks[self.pos].tok.clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn check(&mut self, t: &Tok) -> bool {
        if self.peek() == t {
            self.advance();
            true
        } else {
            false
        }
    }

    fn err<T>(&self, msg: impl Into<String>) -> P<T> {
        Err(SyntaxError { line: self.line(), msg: msg.into() })
    }

    fn err_at<T>(&self, line: u32, msg: impl Into<String>) -> P<T> {
        Err(SyntaxError { line, msg: msg.into() })
    }

    fn err_expected<T>(&self, what: &str) -> P<T> {
        self.err(format!("Expected {what}, got {}", self.peek().describe()))
    }

    fn expect(&mut self, t: Tok, ctx: &str) -> P<()> {
        if self.check(&t) {
            Ok(())
        } else if ctx.is_empty() {
            self.err_expected(&format!("'{}'", t.text()))
        } else {
            self.err(format!("Expected '{}' {ctx}, got {}", t.text(), self.peek().describe()))
        }
    }

    /// `end` closing the construct opened by `open` at `line`.
    fn expect_match(&mut self, t: Tok, open: &str, line: u32) -> P<()> {
        if self.check(&t) {
            return Ok(());
        }
        self.err(format!("Expected '{}' (to close '{open}' at line {line}), got {}", t.text(), self.peek().describe()))
    }

    fn name(&mut self) -> P<Rc<str>> {
        match self.peek().clone() {
            Tok::Name(n) => {
                self.advance();
                Ok(n)
            }
            _ => self.err_expected("identifier"),
        }
    }

    fn is_name(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Name(n) if &**n == s)
    }

    // ---- scopes ------------------------------------------------------------------------------

    fn open_func(&mut self, vararg: bool) {
        self.funcs.push(FuncState {
            locals: Vec::new(),
            upvals: Vec::new(),
            scopes: vec![Vec::new()],
            active: 0,
            jumps: Vec::new(),
            vararg,
        });
        self.loops.push(0);
    }

    fn fs(&mut self) -> &mut FuncState {
        self.funcs.last_mut().unwrap_or_else(|| unreachable!())
    }

    /// Creates a local (not yet in scope).
    fn new_local(&mut self, name: Rc<str>) -> LocalId {
        // `setfenv` assigns the `_ENV` of the function it is given.
        let assigned = &*name == ENV;
        self.env_declared |= assigned;
        let fs = self.fs();
        fs.locals.push(LocalInfo { name, captured: false, assigned, constant: false });
        (fs.locals.len() - 1) as LocalId
    }

    fn activate(&mut self, id: LocalId) -> P<()> {
        let fs = self.fs();
        let name = fs.locals[id as usize].name.clone();
        if fs.active == MAX_LOCALS {
            return self.err(format!("Out of local registers when trying to allocate {name}: exceeded limit {MAX_LOCALS}"));
        }
        fs.active += 1;
        fs.scopes.last_mut().unwrap_or_else(|| unreachable!()).push((name, id));
        Ok(())
    }

    fn open_scope(&mut self) {
        self.fs().scopes.push(Vec::new());
    }

    fn close_scope(&mut self) {
        let fs = self.fs();
        fs.active -= fs.scopes.pop().map_or(0, |scope| scope.len());
    }

    fn resolve_in(&mut self, level: usize, name: &str) -> Option<Res> {
        let fs = &self.funcs[level];
        for scope in fs.scopes.iter().rev() {
            for (n, id) in scope.iter().rev() {
                if &**n == name {
                    return Some(Res::Local(*id));
                }
            }
        }
        if level == 0 {
            return None;
        }
        let src = match self.resolve_in(level - 1, name)? {
            Res::Local(id) => {
                self.funcs[level - 1].locals[id as usize].captured = true;
                UpvalSource::Local(id)
            }
            Res::Upval(i) => UpvalSource::Upval(i),
        };
        let fs = &mut self.funcs[level];
        let found = fs.upvals.iter().position(|(_, s)| match (s, &src) {
            (UpvalSource::Local(a), UpvalSource::Local(b)) => a == b,
            (UpvalSource::Upval(a), UpvalSource::Upval(b)) => a == b,
            _ => false,
        });
        let idx = found.unwrap_or_else(|| {
            fs.upvals.push((name.into(), src));
            fs.upvals.len() - 1
        });
        Some(Res::Upval(idx as u32))
    }

    /// The local or upvalue called `name`.
    fn variable(&mut self, name: &str) -> Option<ExprKind> {
        Some(match self.resolve_in(self.funcs.len() - 1, name)? {
            Res::Local(id) => ExprKind::Local(id),
            Res::Upval(i) => ExprKind::Upval(i),
        })
    }

    /// What `name` stands for at `line`: a variable, or a field of the environment.
    fn resolve(&mut self, name: Rc<str>, line: u32) -> Expr {
        if let Some(kind) = self.variable(&name) {
            return Expr { kind, line };
        }
        if &*name == ENV {
            return Expr { kind: ExprKind::Environment, line };
        }
        match self.env_declared.then(|| self.variable(ENV)).flatten() {
            Some(kind) => field(Expr { kind, line }, &name, line),
            None => Expr { kind: ExprKind::Global(name), line },
        }
    }

    fn mark_assigned(&mut self, e: &Expr) {
        let level = self.funcs.len() - 1;
        match e.kind {
            ExprKind::Local(id) => self.funcs[level].locals[id as usize].assigned = true,
            ExprKind::Upval(i) => self.mark_upval_assigned(level, i),
            ExprKind::Environment => self.env_assigned = true,
            _ => {}
        }
    }

    fn mark_upval_assigned(&mut self, level: usize, idx: u32) {
        match self.funcs[level].upvals[idx as usize].1 {
            UpvalSource::Local(id) => self.funcs[level - 1].locals[id as usize].assigned = true,
            UpvalSource::Upval(j) => self.mark_upval_assigned(level - 1, j),
        }
    }

    // ---- statements --------------------------------------------------------------------------

    fn block_follow(&self) -> bool {
        matches!(self.peek(), Tok::Eof | Tok::End | Tok::Else | Tok::Elseif | Tok::Until)
    }

    fn block(&mut self) -> P<Block> {
        let mut stats = Vec::new();
        let outside = self.locals_in_scope(0);
        self.fs().jumps.push(Jumps::default());
        while !self.block_follow() {
            if self.lua && self.check(&Tok::Semi) {
                continue;
            }
            if self.peek() == &Tok::Return {
                let line = self.line();
                self.advance();
                let exprs = if self.block_follow() || self.peek() == &Tok::Semi { Vec::new() } else { self.exprlist()? };
                self.check(&Tok::Semi);
                stats.push(Stat::Return { exprs, line });
                if !self.block_follow() {
                    return self.err_expected("<eof>");
                }
                break;
            }
            if let Some(s) = self.statement()? {
                stats.push(s);
            }
            self.check(&Tok::Semi);
        }
        // At a label that ends the block its locals are out of scope already, except in a loop
        // whose condition still sees them.
        if self.peek() != &Tok::Until {
            let last = stats.iter().rev().take_while(|s| matches!(s, Stat::Label(..))).count();
            self.jumps().labels.iter_mut().rev().take(last).for_each(|label| label.locals = outside);
        }
        self.close_jumps()?;
        Ok(Block { stats })
    }

    /// The jumps of the block being parsed.
    fn jumps(&mut self) -> &mut Jumps {
        self.fs().jumps.last_mut().unwrap_or_else(|| unreachable!())
    }

    /// How many locals the scope `out` levels out has so far.
    fn locals_in_scope(&mut self, out: usize) -> usize {
        self.fs().scopes.iter().rev().nth(out).map_or(0, Vec::len)
    }

    /// The end of a block: its `goto`s meet its labels, and the others go on to the block around it.
    fn close_jumps(&mut self) -> P<()> {
        let around = self.locals_in_scope(1);
        let fs = self.fs();
        let Jumps { labels, gotos } = fs.jumps.pop().unwrap_or_default();
        let locals = fs.scopes.last().map_or(&[][..], |s| &s[..]);
        for goto in gotos {
            let Place { name, line, locals: from } = goto;
            if let Some(label) = labels.iter().find(|l| l.name == name) {
                // The hidden local of a class has a name no source can have.
                let skipped = locals.get(from..label.locals).unwrap_or_default().iter().find(|(n, _)| !n.starts_with('('));
                if let Some((local, _)) = skipped {
                    return Err(SyntaxError { line, msg: format!("<goto {name}> jumps into the scope of local '{local}'") });
                }
            } else if let Some(outer) = fs.jumps.last_mut() {
                outer.gotos.push(Place { name, line, locals: around });
            } else {
                return Err(SyntaxError { line, msg: format!("no visible label '{name}' for <goto>") });
            }
        }
        Ok(())
    }

    /// Whether the `::name::` after an expression at the cursor is a label and not a chain of casts
    /// `:: type :: type`.
    fn at_label(&self) -> bool {
        if self.peek() != &Tok::DColon || self.peek_at(2) != &Tok::DColon {
            return false;
        }
        let Tok::Name(label) = self.peek_at(1) else { return false };
        let new_line = self.pos > 0 && self.toks[self.pos - 1].line != self.line();
        new_line || !self.type_follows(3) || self.is_goto_target(label)
    }

    /// Whether the tokens from `n` ahead can be the type of a cast and not the next statement.
    fn type_follows(&self, n: usize) -> bool {
        match self.peek_at(n) {
            Tok::Name(name) => match self.peek_at(n + 1) {
                Tok::LParen => &**name == "typeof",
                Tok::Name(_) => &**name != "goto",
                Tok::LBrace
                | Tok::LBracket
                | Tok::Str(_)
                | Tok::InterpSimple(_)
                | Tok::InterpBegin(_)
                | Tok::Colon
                | Tok::Assign
                | Tok::PlusEq
                | Tok::MinusEq
                | Tok::StarEq
                | Tok::SlashEq
                | Tok::DSlashEq
                | Tok::PercentEq
                | Tok::CaretEq
                | Tok::ConcatEq => false,
                _ => true,
            },
            Tok::Nil
            | Tok::True
            | Tok::False
            | Tok::Str(_)
            | Tok::InterpSimple(_)
            | Tok::LBrace
            | Tok::LParen
            | Tok::Lt
            | Tok::Pipe
            | Tok::Amp => true,
            _ => false,
        }
    }

    fn is_goto_target(&self, label: &str) -> bool {
        let targets = self.goto_targets.get_or_init(|| {
            let targets = self.toks.windows(2).filter_map(|w| match (&w[0].tok, &w[1].tok) {
                (Tok::Name(goto), Tok::Name(name)) if &**goto == "goto" => Some(name.clone()),
                _ => None,
            });
            targets.collect()
        });
        targets.contains(label)
    }

    fn label(&mut self, line: u32) -> P<Stat> {
        self.advance();
        let name = self.name()?;
        self.expect(Tok::DColon, "after label name")?;
        let locals = self.locals_in_scope(0);
        let labels = &mut self.jumps().labels;
        if let Some(same) = labels.iter().find(|l| l.name == name) {
            let msg = format!("label '{name}' already defined on line {}", same.line);
            return Err(SyntaxError { line, msg });
        }
        labels.push(Place { name: name.clone(), line, locals });
        Ok(Stat::Label(name, line))
    }

    fn goto_stat(&mut self, line: u32) -> P<Stat> {
        self.advance();
        let name = self.name()?;
        let locals = self.locals_in_scope(0);
        self.jumps().gotos.push(Place { name: name.clone(), line, locals });
        Ok(Stat::Goto(name, line))
    }

    /// A block in its own scope.
    fn scoped_block(&mut self) -> P<Block> {
        self.open_scope();
        let b = self.block();
        self.close_scope();
        b
    }

    fn loop_body(&mut self) -> P<Block> {
        *self.loops.last_mut().unwrap_or_else(|| unreachable!()) += 1;
        let b = self.block();
        *self.loops.last_mut().unwrap_or_else(|| unreachable!()) -= 1;
        b
    }

    fn statement(&mut self) -> P<Option<Stat>> {
        let line = self.line();
        let s = match self.peek().clone() {
            Tok::If => self.if_stat()?,
            Tok::While => {
                self.advance();
                let bind = self.cond_binding("while local")?;
                let cond = self.expr()?;
                self.expect(Tok::Do, "when parsing while loop")?;
                self.open_scope();
                let bind = bind.map(|(n, constant)| self.declare_now(n, constant)).transpose()?;
                let body = self.loop_body()?;
                self.close_scope();
                self.expect_match(Tok::End, "while", line)?;
                Stat::While { bind, cond, body }
            }
            Tok::Do => {
                self.advance();
                let b = self.scoped_block()?;
                self.expect_match(Tok::End, "do", line)?;
                Stat::Do(b)
            }
            Tok::For => self.for_stat()?,
            Tok::Repeat => {
                self.advance();
                self.open_scope();
                let body = self.loop_body()?;
                self.expect_match(Tok::Until, "repeat", line)?;
                let cond = self.expr()?;
                self.close_scope();
                Stat::Repeat { body, cond }
            }
            Tok::Function => {
                self.advance();
                self.function_stat(line, Vec::new())?
            }
            Tok::Local => {
                self.advance();
                self.local_decl(line, Vec::new(), false)?
            }
            Tok::Name(n) if &*n == "const" && matches!(self.peek_at(1), Tok::Name(_) | Tok::Function) => {
                self.advance();
                self.local_decl(line, Vec::new(), true)?
            }
            Tok::Name(n) if &*n == "class" && matches!(self.peek_at(1), Tok::Name(_)) => {
                self.advance();
                self.class_stat(line, None, false)?
            }
            Tok::Name(n) if &*n == "open" && matches!(self.peek_at(1), Tok::Name(c) if &**c == "class") => {
                self.advance();
                self.advance();
                self.class_stat(line, None, true)?
            }
            Tok::Name(n)
                if &*n == "export"
                    && (matches!(self.peek_at(1), Tok::Local | Tok::Function)
                        || matches!(self.peek_at(1), Tok::Name(t) if matches!(&**t, "const" | "class" | "open"))) =>
            {
                self.advance();
                self.export_stat(line, Vec::new())?
            }
            Tok::Attr(_) | Tok::AttrOpen => {
                let attrs = self.attributes()?;
                if self.check(&Tok::Function) {
                    self.function_stat(line, attrs)?
                } else if self.peek() == &Tok::Local && self.peek_at(1) == &Tok::Function {
                    self.advance();
                    self.local_decl(line, attrs, false)?
                } else if self.is_name("const") && self.peek_at(1) == &Tok::Function {
                    self.advance();
                    self.local_decl(line, attrs, true)?
                } else if self.is_name("export") {
                    self.advance();
                    self.export_stat(line, attrs)?
                } else {
                    return self.err(format!(
                        "Expected 'function', 'local function', 'const function', 'declare function' or a function type declaration after attribute, but got {} instead",
                        self.peek().describe()
                    ));
                }
            }
            Tok::Break => {
                self.advance();
                if *self.loops.last().unwrap_or(&0) == 0 {
                    return Err(SyntaxError { line, msg: "break statement must be inside a loop".into() });
                }
                Stat::Break(line)
            }
            Tok::Name(n) if &*n == "goto" && matches!(self.peek_at(1), Tok::Name(_)) => self.goto_stat(line)?,
            Tok::DColon => self.label(line)?,
            Tok::Name(n) if &*n == "continue" && self.is_keyword_stat() => {
                self.advance();
                if *self.loops.last().unwrap_or(&0) == 0 {
                    return Err(SyntaxError { line, msg: "continue statement must be inside a loop".into() });
                }
                Stat::Continue(line)
            }
            Tok::Name(n) if &*n == "export" && matches!(self.peek_at(1), Tok::Name(t) if &**t == "type") => {
                self.advance();
                self.advance();
                self.type_alias()?;
                return Ok(None);
            }
            Tok::Name(n)
                if &*n == "type" && (matches!(self.peek_at(1), Tok::Name(_)) || self.peek_at(1) == &Tok::Function) =>
            {
                self.advance();
                self.type_alias()?;
                return Ok(None);
            }
            _ => self.expr_stat()?,
        };
        Ok(Some(s))
    }

    /// Whether the contextual keyword at the cursor (`continue`) starts a statement rather than
    /// an expression.
    fn is_keyword_stat(&self) -> bool {
        !matches!(
            self.peek_at(1),
            Tok::LParen
                | Tok::Dot
                | Tok::LBracket
                | Tok::Colon
                | Tok::Assign
                | Tok::Comma
                | Tok::LBrace
                | Tok::Str(_)
                | Tok::InterpSimple(_)
                | Tok::InterpBegin(_)
                | Tok::PlusEq
                | Tok::MinusEq
                | Tok::StarEq
                | Tok::SlashEq
                | Tok::DSlashEq
                | Tok::PercentEq
                | Tok::CaretEq
                | Tok::ConcatEq
        )
    }

    fn attributes(&mut self) -> P<Vec<Rc<str>>> {
        let mut out = Vec::new();
        loop {
            match self.peek().clone() {
                Tok::Attr(a) => {
                    self.advance();
                    out.push(self.check_attr(a)?);
                }
                Tok::AttrOpen => {
                    self.advance();
                    loop {
                        let n = self.name()?;
                        out.push(self.check_attr(n)?);
                        // Parameters: a literal table, string, or parenthesized list.
                        match self.peek() {
                            Tok::LBrace | Tok::Str(_) | Tok::LParen => {
                                self.call_args()?;
                            }
                            _ => {}
                        }
                        if !self.check(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(Tok::RBracket, "to close attribute list")?;
                }
                _ => return Ok(out),
            }
        }
    }

    fn check_attr(&self, a: Rc<str>) -> P<Rc<str>> {
        match &*a {
            "native" | "checked" | "deprecated" | "debugnoinline" => Ok(a),
            _ => self.err(format!("Invalid attribute '@{a}'")),
        }
    }

    fn if_stat(&mut self) -> P<Stat> {
        let line = self.line();
        self.advance();
        let mut conds = vec![self.if_arm()?];
        let mut else_ = None;
        loop {
            match self.peek() {
                Tok::Elseif => {
                    self.advance();
                    conds.push(self.if_arm()?);
                }
                Tok::Else => {
                    self.advance();
                    else_ = Some(self.scoped_block()?);
                    self.expect_match(Tok::End, "if", line)?;
                    break;
                }
                _ => {
                    self.expect_match(Tok::End, "if", line)?;
                    break;
                }
            }
        }
        Ok(Stat::If { conds, else_ })
    }

    /// `cond then block` after `if` / `elseif`, with an optional `local x =` / `const x =` binding.
    fn if_arm(&mut self) -> P<IfArm> {
        let bind = self.cond_binding("if local")?;
        let cond = self.expr()?;
        self.expect(Tok::Then, "when parsing if statement")?;
        self.open_scope();
        let bind = bind.map(|(n, constant)| self.declare_now(n, constant)).transpose()?;
        let block = self.block();
        self.close_scope();
        Ok(IfArm { bind, cond, block: block? })
    }

    /// `local x =` / `const x =` at the start of an `if` / `while` condition.
    fn cond_binding(&mut self, what: &str) -> P<Option<(Rc<str>, bool)>> {
        let constant = self.is_name("const") && matches!(self.peek_at(1), Tok::Name(_));
        if self.peek() != &Tok::Local && !constant {
            return Ok(None);
        }
        self.advance();
        let n = self.binding()?;
        if self.peek() == &Tok::Comma {
            return self.err(format!("Expected '=' after variable name in '{what}', got ','; only a single binding is allowed"));
        }
        self.expect(Tok::Assign, &format!("when parsing {what} declaration"))?;
        Ok(Some((n, constant)))
    }

    /// Creates a local and brings it into scope.
    fn declare_now(&mut self, name: Rc<str>, constant: bool) -> P<LocalId> {
        let id = self.new_local(name);
        self.fs().locals[id as usize].constant = constant;
        self.activate(id)?;
        Ok(id)
    }

    fn binding(&mut self) -> P<Rc<str>> {
        let n = self.name()?;
        if self.check(&Tok::Colon) {
            self.skip_type()?;
        }
        Ok(n)
    }

    fn for_stat(&mut self) -> P<Stat> {
        let line = self.line();
        self.advance();
        let first = self.binding()?;
        if self.check(&Tok::Assign) {
            let start = self.expr()?;
            self.expect(Tok::Comma, "when parsing for loop")?;
            let limit = self.expr()?;
            let step = if self.check(&Tok::Comma) { Some(self.expr()?) } else { None };
            self.expect(Tok::Do, "when parsing for loop")?;
            self.open_scope();
            let var = self.new_local(first);
            self.activate(var)?;
            let body = self.loop_body()?;
            self.close_scope();
            self.expect_match(Tok::End, "for", line)?;
            return Ok(Stat::NumFor { var, start, limit, step, body, line });
        }
        let mut names = vec![first];
        while self.check(&Tok::Comma) {
            names.push(self.binding()?);
        }
        self.expect(Tok::In, "when parsing for loop")?;
        let exprs = self.exprlist()?;
        self.expect(Tok::Do, "when parsing for loop")?;
        self.open_scope();
        let vars: Vec<LocalId> = names.into_iter().map(|n| self.new_local(n)).collect();
        for &v in &vars {
            self.activate(v)?;
        }
        let body = self.loop_body()?;
        self.close_scope();
        self.expect_match(Tok::End, "for", line)?;
        Ok(Stat::GenFor { vars, exprs, body, line })
    }

    fn function_stat(&mut self, line: u32, attrs: Vec<Rc<str>>) -> P<Stat> {
        let nline = self.line();
        let n = self.name()?;
        let mut full = n.to_string();
        let mut target = self.resolve(n, nline);
        let mut method = false;
        loop {
            match self.peek() {
                Tok::Dot | Tok::Colon => {
                    let colon = self.peek() == &Tok::Colon;
                    self.advance();
                    let k = self.name()?;
                    full.push(if colon { ':' } else { '.' });
                    full.push_str(&k);
                    target = field(target, &k, line);
                    if colon {
                        method = true;
                        break;
                    }
                }
                _ => break,
            }
        }
        if matches!(target.kind, ExprKind::Local(_) | ExprKind::Upval(_)) {
            self.check_assignable(&target)?;
        }
        let short: Rc<str> = full.rsplit(['.', ':']).next().unwrap_or(&full).into();
        let func = self.func_body(short, method, line, attrs)?;
        self.mark_assigned(&target);
        Ok(Stat::Function { target, func, line })
    }

    /// After `local` / `const`: a function, a class or a variable list.
    fn local_decl(&mut self, line: u32, attrs: Vec<Rc<str>>, constant: bool) -> P<Stat> {
        if self.check(&Tok::Function) {
            return self.local_function(attrs, constant);
        }
        let open = self.is_name("open") && matches!(self.peek_at(1), Tok::Name(c) if &**c == "class");
        if open || (self.is_name("class") && matches!(self.peek_at(1), Tok::Name(_))) {
            if !attrs.is_empty() {
                return self.err("Attributes are not supported on class declarations");
            }
            if open {
                self.advance();
            }
            self.advance();
            return self.class_stat(line, Some(constant), open);
        }
        if !attrs.is_empty() {
            return self.err_expected("'function' after attribute");
        }
        self.local_stat(line, constant)
    }

    fn local_function(&mut self, attrs: Vec<Rc<str>>, constant: bool) -> P<Stat> {
        let line = self.line();
        let n = self.name()?;
        let id = self.new_local(n.clone());
        // The closure is created before it is stored, so a self-reference needs a cell.
        self.fs().locals[id as usize].assigned = true;
        self.fs().locals[id as usize].constant = constant;
        self.activate(id)?;
        let func = self.func_body(n, false, line, attrs)?;
        Ok(Stat::LocalFunction { id, func })
    }

    fn local_stat(&mut self, line: u32, constant: bool) -> P<Stat> {
        let mut names = vec![self.binding()?];
        while self.check(&Tok::Comma) {
            names.push(self.binding()?);
        }
        let exprs = if self.check(&Tok::Assign) { self.exprlist()? } else { Vec::new() };
        if constant && !exprs.last().is_some_and(|e| e.is_multi()) && exprs.len() != names.len() {
            return Err(SyntaxError { line, msg: "Missing initializer in const declaration".into() });
        }
        let ids: Vec<LocalId> = names.into_iter().map(|n| self.new_local(n)).collect();
        for &id in &ids {
            self.fs().locals[id as usize].constant = constant;
            self.activate(id)?;
        }
        Ok(Stat::Local { ids, exprs, line })
    }

    /// After `export`: a `local` / `const` / `function` / `class` declaration whose bindings
    /// become the module's exports.
    fn export_stat(&mut self, line: u32, attrs: Vec<Rc<str>>) -> P<Stat> {
        if self.funcs.len() != self.main + 1 || self.fs().scopes.len() != 1 {
            return self.err("'export' may only be applied to top-level statements");
        }
        let s = if self.check(&Tok::Local) {
            self.local_decl(line, attrs, false)?
        } else if self.is_name("const") {
            self.advance();
            self.local_decl(line, attrs, true)?
        } else if self.check(&Tok::Function) {
            self.local_function(attrs, true)?
        } else {
            self.local_decl(line, attrs, true)?
        };
        let ids = match &s {
            Stat::Local { ids, .. } => ids.clone(),
            Stat::LocalFunction { id, .. } => vec![*id],
            Stat::Class(c) => match c.target {
                ClassTarget::Local(id) => vec![id],
                ClassTarget::Assign(_) => Vec::new(),
            },
            _ => Vec::new(),
        };
        for id in ids {
            let name = self.fs().locals[id as usize].name.clone();
            if self.exports.iter().any(|&e| self.funcs[self.main].locals[e as usize].name == name) {
                return self.err(format!("Duplicate exported identifier '{name}'"));
            }
            self.exports.push(id);
        }
        Ok(s)
    }

    /// `class Name [extends Base] members end`, after the `class` keyword. `local`: `None` for the
    /// assignment form, `Some(constant)` for `local` / `const` / `export` classes.
    fn class_stat(&mut self, line: u32, local: Option<bool>, open: bool) -> P<Stat> {
        let nline = self.line();
        let name = self.name()?;
        let extends = if self.is_name("extends") {
            self.advance();
            Some(self.suffixed_expr()?)
        } else {
            None
        };
        let target = match local {
            Some(constant) => ClassTarget::Local(self.declare_now(name.clone(), constant)?),
            None => {
                let e = self.resolve(name.clone(), nline);
                self.check_assignable(&e)?;
                self.mark_assigned(&e);
                ClassTarget::Assign(e)
            }
        };
        let hidden_name: Rc<str> = format!("(class {})", self.classes.len()).into();
        let hidden = self.declare_now(hidden_name.clone(), true)?;
        self.classes.push(ClassCtx { hidden: hidden_name, pending: Vec::new() });
        let mut fields = Vec::new();
        let mut methods: Vec<ClassMethod> = Vec::new();
        while !matches!(self.peek(), Tok::End | Tok::Eof) {
            let access = if self.is_name("public") {
                self.advance();
                Some(true)
            } else if self.is_name("private") {
                self.advance();
                Some(false)
            } else {
                None
            };
            if self.check(&Tok::Function) {
                let mline = self.line();
                let m = self.name()?;
                let public = access.unwrap_or(true);
                let in_method = std::mem::replace(&mut self.in_method, true);
                let func = self.func_body(m.clone(), false, mline, Vec::new());
                self.in_method = in_method;
                let func = func?;
                if let Some(e) = class_name_error(&m, public) {
                    return self.err_at(mline, e);
                }
                if m.starts_with("__") {
                    if matches!(&*m, "__index" | "__newindex" | "__mode" | "__metatable" | "__type") {
                        return self.err_at(mline, format!("Classes cannot define '{m}' as a metamethod"));
                    }
                    if !CLASS_METAMETHODS.contains(&&*m) {
                        return self.err_at(
                            mline,
                            format!("Cannot use '{m}' as a method name: names starting with '__' are reserved"),
                        );
                    }
                }
                if fields.iter().any(|f: &ClassField| f.name == m) || methods.iter().any(|x| x.name == m) {
                    return self.err_at(mline, format!("Duplicate class member '{m}'"));
                }
                methods.push(ClassMethod { name: m, public, func });
            } else if let Some(public) = access {
                let fline = self.line();
                let f = self.name()?;
                if self.check(&Tok::Colon) {
                    self.skip_type()?;
                }
                if let Some(e) = class_name_error(&f, public) {
                    return self.err_at(fline, e);
                }
                if f.starts_with("__") {
                    return self.err_at(fline, "Class properties cannot start with '__'");
                }
                if fields.iter().any(|x: &ClassField| x.name == f) || methods.iter().any(|x| x.name == f) {
                    return self.err_at(fline, format!("Duplicate class member '{f}'"));
                }
                fields.push(ClassField { name: f, public });
            } else {
                return self.err("Only class properties and functions can be declared within a class");
            }
        }
        self.expect_match(Tok::End, "class", line)?;
        let ctx = self.classes.pop().unwrap_or_else(|| unreachable!());
        let level = self.classes.len() as u8;
        for (r, at) in ctx.pending {
            let field = fields.iter().filter(|f| !f.public).position(|f| *f.name == *r.name);
            let method = methods.iter().filter(|m| !m.public).position(|m| *m.name == *r.name);
            let res = match (field, method) {
                (Some(i), _) => Some(PrivateRes { level, index: i as u8, is_static: false }),
                (None, Some(i)) => Some(PrivateRes { level, index: i as u8, is_static: true }),
                (None, None) => None,
            };
            match (res, self.classes.last_mut()) {
                (Some(res), _) => r.res.set(Some(res)),
                (None, Some(outer)) => outer.pending.push((r, at)),
                (None, None) => return self.err_at(at, "Attempt to access undefined private field"),
            }
        }
        Ok(Stat::Class(Box::new(ClassDecl { name, target, open, extends, fields, methods, hidden, line })))
    }

    /// A private access to `name` at `line`, when inside a class method body.
    fn private_ref(&mut self, name: &Rc<str>, line: u32) -> Option<Rc<PrivateRef>> {
        if !self.in_method || !is_private_name(name) || self.classes.is_empty() {
            return None;
        }
        let names: Vec<Rc<str>> = self.classes.iter().map(|c| c.hidden.clone()).collect();
        let classes = names.into_iter().map(|n| self.resolve(n, line)).collect();
        let r = Rc::new(PrivateRef { name: name.clone(), classes, res: std::cell::Cell::new(None) });
        if let Some(c) = self.classes.last_mut() {
            c.pending.push((r.clone(), line));
        }
        Some(r)
    }

    fn expr_stat(&mut self) -> P<Stat> {
        let line = self.line();
        let e = self.suffixed_expr()?;
        if let Some(op) = compound_op(self.peek()) {
            self.advance();
            self.check_assignable(&e)?;
            let rhs = self.expr()?;
            self.mark_assigned(&e);
            return Ok(Stat::Compound { target: e, op, expr: rhs, line });
        }
        if matches!(self.peek(), Tok::Assign | Tok::Comma) {
            let mut targets = vec![e];
            while self.check(&Tok::Comma) {
                targets.push(self.suffixed_expr()?);
            }
            self.expect(Tok::Assign, "when parsing assignment")?;
            for t in &targets {
                self.check_assignable(t)?;
            }
            let exprs = self.exprlist()?;
            for t in &targets {
                self.mark_assigned(t);
            }
            return Ok(Stat::Assign { targets, exprs, line });
        }
        if !matches!(e.kind, ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::PrivateMethod(..)) {
            return Err(SyntaxError {
                line,
                msg: "Incomplete statement: expected assignment or a function call".into(),
            });
        }
        Ok(Stat::Expr(e))
    }

    fn check_assignable(&self, e: &Expr) -> P<()> {
        let level = self.funcs.len() - 1;
        let local = match e.kind {
            ExprKind::Local(id) => Some(&self.funcs[level].locals[id as usize]),
            ExprKind::Upval(i) => Some(self.upval_local(level, i)),
            ExprKind::Global(_) | ExprKind::Environment | ExprKind::Index(..) | ExprKind::Private(..) => None,
            _ => return Err(SyntaxError { line: e.line, msg: "Assigned expression must be a variable or a field".into() }),
        };
        match local {
            Some(l) if l.constant => {
                Err(SyntaxError { line: e.line, msg: format!("Variable '{}' is constant and may not be reassigned", l.name) })
            }
            _ => Ok(()),
        }
    }

    /// The local an upvalue of function `level` ultimately refers to.
    fn upval_local(&self, level: usize, idx: u32) -> &LocalInfo {
        match self.funcs[level].upvals[idx as usize].1 {
            UpvalSource::Local(id) => &self.funcs[level - 1].locals[id as usize],
            UpvalSource::Upval(j) => self.upval_local(level - 1, j),
        }
    }

    // ---- functions ---------------------------------------------------------------------------

    fn func_body(&mut self, name: Rc<str>, method: bool, line: u32, mut attrs: Vec<Rc<str>>) -> P<Rc<FuncBody>> {
        let generics = if self.peek() == &Tok::Lt { self.skip_generic_decl()? } else { Vec::new() };
        if self.native_module && !attrs.iter().any(|a| &**a == "native") {
            attrs.push("native".into());
        }
        self.expect(Tok::LParen, "when parsing function")?;
        self.open_func(false);
        let mut params = Vec::new();
        let mut param_types = Vec::new();
        if method {
            let id = self.new_local("self".into());
            self.activate(id)?;
            params.push(id);
            param_types.push(TypeAnn::Table);
        }
        let mut vararg = false;
        if self.peek() != &Tok::RParen {
            loop {
                if self.check(&Tok::Dots) {
                    vararg = true;
                    if self.check(&Tok::Colon) {
                        self.skip_type_or_pack()?;
                    }
                    break;
                }
                let n = self.name()?;
                param_types.push(if self.check(&Tok::Colon) { self.param_type(&generics)? } else { TypeAnn::Any });
                let id = self.new_local(n);
                self.activate(id)?;
                params.push(id);
                if !self.check(&Tok::Comma) {
                    break;
                }
            }
        }
        self.fs().vararg = vararg;
        self.expect(Tok::RParen, "when parsing function")?;
        if self.check(&Tok::Colon) {
            self.skip_return_type()?;
        }
        let body = self.block()?;
        self.expect_match(Tok::End, "function", line)?;
        self.loops.pop();
        let fs = self.funcs.pop().unwrap_or_else(|| unreachable!());
        if let Some((name, _)) = fs.upvals.get(MAX_UPVALUES) {
            return self.err_at(line, format!("Out of upvalue registers when trying to allocate {name}: exceeded limit {MAX_UPVALUES}"));
        }
        Ok(Rc::new(FuncBody {
            name,
            params,
            param_types,
            vararg,
            body,
            line,
            locals: fs.locals,
            upvals: fs.upvals,
            attrs,
            exports: Vec::new(),
        }))
    }

    // ---- expressions -------------------------------------------------------------------------

    fn exprlist(&mut self) -> P<Vec<Expr>> {
        let mut v = vec![self.expr()?];
        while self.check(&Tok::Comma) {
            v.push(self.expr()?);
        }
        Ok(v)
    }

    pub fn expr(&mut self) -> P<Expr> {
        self.subexpr(0)
    }

    fn subexpr(&mut self, limit: u8) -> P<Expr> {
        let line = self.line();
        let unop = match self.peek() {
            Tok::Not => Some(UnOp::Not),
            Tok::Minus => Some(UnOp::Neg),
            Tok::Hash => Some(UnOp::Len),
            _ => None,
        };
        let mut left = if let Some(op) = unop {
            self.advance();
            let e = self.subexpr(UNARY_PRI)?;
            fold_unary(op, e, line)
        } else {
            self.as_expr()?
        };
        while let Some((op, lp, rp)) = binop(self.peek()) {
            if lp <= limit {
                break;
            }
            let line = self.line();
            self.advance();
            let right = self.subexpr(rp)?;
            left = fold_binary(op, left, right, line);
        }
        Ok(left)
    }

    fn as_expr(&mut self) -> P<Expr> {
        let e = self.simple_expr()?;
        while !self.at_label() && self.check(&Tok::DColon) {
            self.skip_type()?;
        }
        Ok(e)
    }

    fn simple_expr(&mut self) -> P<Expr> {
        let line = self.line();
        let kind = match self.peek().clone() {
            Tok::Num(n) => {
                self.advance();
                ExprKind::Num(n)
            }
            Tok::Str(s) => {
                self.advance();
                ExprKind::Str(s)
            }
            Tok::InterpSimple(s) => {
                self.advance();
                ExprKind::Str(s)
            }
            Tok::InterpBegin(_) => return self.interp(),
            Tok::Nil => {
                self.advance();
                ExprKind::Nil
            }
            Tok::True => {
                self.advance();
                ExprKind::True
            }
            Tok::False => {
                self.advance();
                ExprKind::False
            }
            Tok::Dots => {
                self.advance();
                if !self.fs().vararg {
                    return Err(SyntaxError { line, msg: "Cannot use '...' outside of a vararg function".into() });
                }
                ExprKind::Vararg
            }
            Tok::LBrace => return self.table(),
            Tok::Function => {
                self.advance();
                ExprKind::Function(self.func_body("".into(), false, line, Vec::new())?)
            }
            Tok::Attr(_) | Tok::AttrOpen => {
                let attrs = self.attributes()?;
                self.expect(Tok::Function, "after attribute")?;
                ExprKind::Function(self.func_body("".into(), false, line, attrs)?)
            }
            Tok::If => return self.if_expr(),
            _ => return self.suffixed_expr(),
        };
        Ok(Expr { kind, line })
    }

    fn if_expr(&mut self) -> P<Expr> {
        let line = self.line();
        self.advance();
        let mut arms = Vec::new();
        loop {
            let bind = self.cond_binding("if local")?;
            let c = self.expr()?;
            self.expect(Tok::Then, "when parsing if expression")?;
            self.open_scope();
            let bind = bind.map(|(n, constant)| self.declare_now(n, constant)).transpose()?;
            let v = self.expr();
            self.close_scope();
            arms.push((bind, c, v?));
            if self.check(&Tok::Elseif) {
                continue;
            }
            if self.check(&Tok::Else) {
                let e = self.expr()?;
                return Ok(Expr { kind: ExprKind::IfElse(arms, Box::new(e)), line });
            }
            return self.err_expected("'else' when parsing if-then-else expression");
        }
    }

    fn interp(&mut self) -> P<Expr> {
        let line = self.line();
        let mut parts = Vec::new();
        let mut exprs = Vec::new();
        if let Tok::InterpBegin(s) = self.advance() {
            parts.push(s);
        }
        loop {
            if matches!(self.peek(), Tok::InterpMid(_) | Tok::InterpEnd(_)) {
                return self.err("Malformed interpolated string, expected expression inside '{}'");
            }
            exprs.push(self.expr()?);
            match self.advance() {
                Tok::InterpMid(s) => parts.push(s),
                Tok::InterpEnd(s) => {
                    parts.push(s);
                    return Ok(Expr { kind: ExprKind::Interp(parts, exprs), line });
                }
                Tok::RBrace => return self.err("Malformed interpolated string"),
                t => {
                    return self.err(format!("Malformed interpolated string; did you forget to add a '}}'? (got {})", t.describe()));
                }
            }
        }
    }

    fn primary_expr(&mut self) -> P<Expr> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Name(n) => {
                self.advance();
                Ok(self.resolve(n, line))
            }
            Tok::LParen => {
                self.advance();
                let e = self.expr()?;
                self.expect_match(Tok::RParen, "(", line)?;
                Ok(Expr { kind: ExprKind::Paren(Box::new(e)), line })
            }
            _ => self.err_expected("identifier when parsing expression"),
        }
    }

    fn suffixed_expr(&mut self) -> P<Expr> {
        let mut e = self.primary_expr()?;
        loop {
            let line = self.line();
            match self.peek().clone() {
                Tok::Dot => {
                    self.advance();
                    let n = self.name()?;
                    if let Some(r) = self.private_ref(&n, line) {
                        e = Expr { kind: ExprKind::Private(Box::new(e), r), line };
                        continue;
                    }
                    e = field(e, &n, line);
                }
                Tok::LBracket => {
                    self.advance();
                    let k = self.expr()?;
                    self.expect(Tok::RBracket, "")?;
                    e = Expr { kind: ExprKind::Index(Box::new(e), Box::new(k)), line };
                }
                Tok::Lt if self.peek_at(1) == &Tok::Lt => {
                    // `f<<T>>(...)`: explicit type instantiation, no runtime effect.
                    self.skip_explicit_type_args()?;
                    if !matches!(self.peek(), Tok::LParen | Tok::Str(_) | Tok::LBrace | Tok::InterpSimple(_)) {
                        return self.err_expected("'(', '{' or <string> after explicit type instantiation");
                    }
                }
                Tok::Colon => {
                    self.advance();
                    let n = self.name()?;
                    if self.peek() == &Tok::Lt && self.peek_at(1) == &Tok::Lt {
                        self.skip_explicit_type_args()?;
                    }
                    let private = self.private_ref(&n, line);
                    let args = self.call_args()?;
                    e = match private {
                        Some(r) => Expr { kind: ExprKind::PrivateMethod(Box::new(e), r, args), line },
                        None => Expr { kind: ExprKind::Method(Box::new(e), n, args), line },
                    };
                }
                Tok::LParen | Tok::Str(_) | Tok::LBrace | Tok::InterpSimple(_) => {
                    if !self.lua && self.peek() == &Tok::LParen && self.toks[self.pos - 1].line != line {
                        return self.err("Ambiguous syntax: this looks like an argument list for a function call, but could also be a start of new statement; use ';' to separate statements");
                    }
                    let args = self.call_args()?;
                    e = Expr { kind: ExprKind::Call(Box::new(e), args), line };
                }
                _ => return Ok(e),
            }
        }
    }

    fn call_args(&mut self) -> P<Vec<Expr>> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Str(s) | Tok::InterpSimple(s) => {
                self.advance();
                Ok(vec![Expr { kind: ExprKind::Str(s), line }])
            }
            Tok::LBrace => Ok(vec![self.table()?]),
            Tok::LParen => {
                self.advance();
                if self.check(&Tok::RParen) {
                    return Ok(Vec::new());
                }
                let v = self.exprlist()?;
                self.expect_match(Tok::RParen, "(", line)?;
                Ok(v)
            }
            _ => self.err_expected("'(', '{' or <string> when parsing function call"),
        }
    }

    fn table(&mut self) -> P<Expr> {
        let line = self.line();
        self.expect(Tok::LBrace, "")?;
        let mut fields = Vec::new();
        while self.peek() != &Tok::RBrace {
            if self.peek() == &Tok::LBracket {
                let kl = self.line();
                self.advance();
                let k = self.expr()?;
                self.expect(Tok::RBracket, "when parsing table key")?;
                self.expect(Tok::Assign, "when parsing table field")?;
                let v = self.expr()?;
                let _ = kl;
                fields.push(TableField::Pair(k, v));
            } else if matches!(self.peek(), Tok::Name(_)) && self.peek_at(1) == &Tok::Assign {
                let kl = self.line();
                let n = self.name()?;
                self.advance();
                let mut v = self.expr()?;
                if let ExprKind::Function(f) = &mut v.kind {
                    if let Some(f) = Rc::get_mut(f) {
                        f.name = n.clone();
                    }
                }
                fields.push(TableField::Pair(Expr { kind: ExprKind::Str(n.as_bytes().into()), line: kl }, v));
            } else {
                fields.push(TableField::Item(self.expr()?));
            }
            if !self.check(&Tok::Comma) && !self.check(&Tok::Semi) {
                break;
            }
        }
        self.expect_match(Tok::RBrace, "{", line)?;
        Ok(Expr { kind: ExprKind::Table(fields), line })
    }

    // ---- parameter types (upstream `getType`) ------------------------------------------------

    /// A parameter's annotation (after the `:`), classified; `generics` are the function's.
    fn param_type(&mut self, generics: &[Rc<str>]) -> P<TypeAnn> {
        let saved = std::mem::replace(&mut self.generics, generics.to_vec());
        let mut seen = Vec::new();
        let r = self.type_ann(&mut seen);
        self.generics = saved;
        r
    }

    fn type_ann(&mut self, seen: &mut Vec<Rc<str>>) -> P<TypeAnn> {
        if matches!(self.peek(), Tok::Pipe | Tok::Amp) {
            self.advance();
        }
        let mut members = Vec::new();
        let mut intersection = false;
        loop {
            members.push(self.simple_type_ann(seen)?);
            while self.check(&Tok::Question) {
                members.push(TypeAnn::Nil);
            }
            match self.peek() {
                Tok::Pipe => {}
                Tok::Amp => intersection = true,
                _ => break,
            }
            self.advance();
        }
        Ok(if intersection {
            TypeAnn::Any
        } else if members.len() == 1 {
            members.pop().unwrap_or(TypeAnn::Any)
        } else {
            TypeAnn::Union(members)
        })
    }

    fn simple_type_ann(&mut self, seen: &mut Vec<Rc<str>>) -> P<TypeAnn> {
        match self.peek().clone() {
            Tok::Nil => {
                self.advance();
                Ok(TypeAnn::Nil)
            }
            Tok::True | Tok::False => {
                self.advance();
                Ok(TypeAnn::Boolean)
            }
            Tok::Str(_) | Tok::InterpSimple(_) => {
                self.advance();
                Ok(TypeAnn::String)
            }
            Tok::Name(n) if !(&*n == "typeof" && self.peek_at(1) == &Tok::LParen) && self.peek_at(1) != &Tok::Dot => {
                self.advance();
                if self.peek() == &Tok::Lt {
                    self.skip_type_args()?;
                }
                Ok(self.named_type(n, seen))
            }
            Tok::LBrace => {
                self.skip_table_type()?;
                Ok(TypeAnn::Table)
            }
            Tok::LParen if !self.paren_is_function() => {
                self.advance();
                let t = self.type_ann(seen)?;
                self.expect(Tok::RParen, "when parsing function type")?;
                Ok(t)
            }
            Tok::Lt | Tok::LParen => {
                self.skip_simple_type()?;
                Ok(TypeAnn::Function)
            }
            _ => {
                self.skip_simple_type()?;
                Ok(TypeAnn::Any)
            }
        }
    }

    /// At `(`: whether it starts a function type (`(...) -> R`) rather than a parenthesized type.
    fn paren_is_function(&self) -> bool {
        let mut depth = 0usize;
        let mut i = self.pos;
        while i < self.toks.len() {
            match self.toks[i].tok {
                Tok::LParen => depth += 1,
                Tok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return self.toks.get(i + 1).is_some_and(|t| t.tok == Tok::Arrow)
                            || i == self.pos + 1
                            || self.toks[self.pos + 1..i].iter().any(|t| t.tok == Tok::Comma);
                    }
                }
                Tok::Eof => return true,
                _ => {}
            }
            i += 1;
        }
        true
    }

    fn named_type(&mut self, n: Rc<str>, seen: &mut Vec<Rc<str>>) -> TypeAnn {
        if let Some(&at) = self.aliases.get(&n) {
            if seen.contains(&n) {
                return TypeAnn::Any;
            }
            seen.push(n);
            let pos = std::mem::replace(&mut self.pos, at);
            let r = (|| {
                let generics = if self.peek() == &Tok::Lt { self.skip_generic_decl()? } else { Vec::new() };
                self.expect(Tok::Assign, "when parsing type alias")?;
                let saved = std::mem::replace(&mut self.generics, generics);
                let t = self.type_ann(seen);
                self.generics = saved;
                t
            })();
            self.pos = pos;
            seen.pop();
            return r.unwrap_or(TypeAnn::Any);
        }
        if self.generics.contains(&n) {
            return TypeAnn::Any;
        }
        match &*n {
            "nil" => TypeAnn::Nil,
            "boolean" => TypeAnn::Boolean,
            "number" => TypeAnn::Number,
            "string" => TypeAnn::String,
            "thread" => TypeAnn::Thread,
            "buffer" => TypeAnn::Buffer,
            "vector" => TypeAnn::Vector,
            "any" | "unknown" => TypeAnn::Any,
            _ => TypeAnn::Host(n),
        }
    }

    // ---- types (parsed and dropped) ----------------------------------------------------------

    fn type_alias(&mut self) -> P<()> {
        if self.check(&Tok::Function) {
            // `type function name(...) ... end`: a type-level function; its body is parsed in a
            // throwaway scope and dropped.
            let line = self.line();
            let n = self.name()?;
            let saved_loops = self.loops.clone();
            self.func_body(n, false, line, Vec::new())?;
            self.loops = saved_loops;
            return Ok(());
        }
        self.name()?;
        if self.peek() == &Tok::Lt {
            self.skip_generic_decl()?;
        }
        self.expect(Tok::Assign, "when parsing type alias")?;
        self.skip_type()
    }

    /// `<T, U = number, V...>` on a function or alias.
    fn skip_generic_decl(&mut self) -> P<Vec<Rc<str>>> {
        self.expect(Tok::Lt, "")?;
        let mut names = Vec::new();
        loop {
            if self.peek() == &Tok::Gt {
                break;
            }
            names.push(self.name()?);
            self.check(&Tok::Dots);
            if self.check(&Tok::Assign) {
                self.skip_type_or_pack()?;
            }
            if !self.check(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::Gt, "when parsing generic list")?;
        Ok(names)
    }

    fn skip_return_type(&mut self) -> P<()> {
        self.skip_type_or_pack()
    }

    /// A type, a `...T` pack, or a parenthesized type list.
    fn skip_type_or_pack(&mut self) -> P<()> {
        if self.check(&Tok::Dots) {
            return self.skip_type();
        }
        self.skip_type()?;
        // A generic pack `T...`.
        self.check(&Tok::Dots);
        Ok(())
    }

    fn skip_type(&mut self) -> P<()> {
        // Leading `|` / `&` is allowed.
        if matches!(self.peek(), Tok::Pipe | Tok::Amp) {
            self.advance();
        }
        loop {
            self.skip_simple_type()?;
            loop {
                if self.check(&Tok::Question) {
                    continue;
                }
                break;
            }
            if matches!(self.peek(), Tok::Pipe | Tok::Amp) {
                self.advance();
                continue;
            }
            return Ok(());
        }
    }

    fn skip_type_args(&mut self) -> P<()> {
        self.expect(Tok::Lt, "")?;
        loop {
            if self.peek() == &Tok::Gt {
                break;
            }
            if self.check(&Tok::Dots) {
                self.skip_type()?;
            } else if self.peek() == &Tok::LParen {
                // A type pack argument `(A, B)` or a function type.
                self.skip_type()?;
            } else {
                self.skip_type()?;
                self.check(&Tok::Dots);
            }
            if !self.check(&Tok::Comma) {
                break;
            }
        }
        self.expect_type_close()
    }

    /// `<<T, U...>>` of an explicit type instantiation.
    fn skip_explicit_type_args(&mut self) -> P<()> {
        self.advance();
        self.advance();
        loop {
            if self.peek() == &Tok::Gt {
                break;
            }
            if self.check(&Tok::Dots) {
                self.skip_type()?;
            } else {
                self.skip_type()?;
                self.check(&Tok::Dots);
            }
            if !self.check(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::Gt, "when parsing explicit type instantiation")?;
        self.expect(Tok::Gt, "when parsing explicit type instantiation")
    }

    /// `>` closing a type argument list; `>=` / `>>` never appear as tokens here.
    fn expect_type_close(&mut self) -> P<()> {
        self.expect(Tok::Gt, "when parsing type arguments")
    }

    fn skip_simple_type(&mut self) -> P<()> {
        match self.peek().clone() {
            Tok::Nil | Tok::True | Tok::False | Tok::Str(_) | Tok::InterpSimple(_) => {
                self.advance();
                Ok(())
            }
            Tok::Name(n) => {
                self.advance();
                if &*n == "typeof" && self.peek() == &Tok::LParen {
                    self.advance();
                    // The expression is parsed (for its syntax) in the current scope and dropped.
                    self.expr()?;
                    return self.expect(Tok::RParen, "when parsing typeof");
                }
                if self.check(&Tok::Dot) {
                    self.name()?;
                }
                if self.peek() == &Tok::Lt {
                    self.skip_type_args()?;
                }
                Ok(())
            }
            Tok::LBrace => self.skip_table_type(),
            Tok::Lt => {
                self.skip_generic_decl()?;
                self.skip_function_type()
            }
            Tok::LParen => self.skip_function_type(),
            Tok::Dots => {
                self.advance();
                self.skip_type()
            }
            _ => self.err_expected("type"),
        }
    }

    /// `(A, b: B, ...C) -> R`, or a parenthesized type.
    fn skip_function_type(&mut self) -> P<()> {
        self.expect(Tok::LParen, "")?;
        let mut count = 0;
        if self.peek() != &Tok::RParen {
            loop {
                if matches!(self.peek(), Tok::Name(_)) && self.peek_at(1) == &Tok::Colon {
                    self.advance();
                    self.advance();
                }
                if self.check(&Tok::Dots) {
                    self.skip_type()?;
                } else {
                    self.skip_type()?;
                }
                count += 1;
                if !self.check(&Tok::Comma) {
                    break;
                }
            }
        }
        self.expect(Tok::RParen, "when parsing function type")?;
        if self.check(&Tok::Arrow) {
            return self.skip_type_or_pack();
        }
        let _ = count;
        Ok(())
    }

    fn skip_table_type(&mut self) -> P<()> {
        self.expect(Tok::LBrace, "")?;
        while self.peek() != &Tok::RBrace {
            if (self.is_name("read") || self.is_name("write"))
                && (matches!(self.peek_at(1), Tok::Name(_)) || self.peek_at(1) == &Tok::LBracket)
            {
                self.advance();
            }
            if self.peek() == &Tok::LBracket {
                self.advance();
                self.skip_type()?;
                self.expect(Tok::RBracket, "")?;
                self.expect(Tok::Colon, "when parsing table indexer")?;
                self.skip_type()?;
            } else if matches!(self.peek(), Tok::Name(_)) && self.peek_at(1) == &Tok::Colon {
                self.advance();
                self.advance();
                self.skip_type()?;
            } else {
                // `{T}`: an array type.
                self.skip_type()?;
            }
            if !self.check(&Tok::Comma) && !self.check(&Tok::Semi) {
                break;
            }
        }
        self.expect(Tok::RBrace, "when parsing table type")
    }
}

/// Constant-folds `-<number>` (so `-1` is a constant, as in Lua).
fn fold_unary(op: UnOp, e: Expr, line: u32) -> Expr {
    if let (UnOp::Neg, ExprKind::Num(n)) = (op, &e.kind) {
        return Expr { kind: ExprKind::Num(-n), line: e.line };
    }
    Expr { kind: ExprKind::Un(op, Box::new(e)), line }
}

fn fold_binary(op: BinOp, l: Expr, r: Expr, line: u32) -> Expr {
    if let (ExprKind::Num(a), ExprKind::Num(b)) = (&l.kind, &r.kind) {
        let (a, b) = (*a, *b);
        let v = match op {
            BinOp::Add => Some(a + b),
            BinOp::Sub => Some(a - b),
            BinOp::Mul => Some(a * b),
            BinOp::Div => Some(a / b),
            BinOp::Pow => Some(a.powf(b)),
            _ => None,
        };
        if let Some(v) = v {
            return Expr { kind: ExprKind::Num(v), line };
        }
    }
    Expr { kind: ExprKind::Bin(op, Box::new(l), Box::new(r)), line }
}
