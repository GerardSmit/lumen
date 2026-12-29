//! Recursive-descent parser for Luau. Resolves names to locals / upvalues / globals while it
//! parses and skips type annotations, type aliases and type functions.

use crate::ast::*;
use crate::lexer::{tokenize, Broken, Tok, Token};
use lumen_common::fasthash::{FastMap, FastSet};
use std::collections::HashMap;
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
    /// Their indexes.
    captures: FastMap<UpvalSource, u32>,
    scopes: Vec<Scope>,
    /// How many locals the scopes have, with the hidden ones of Lua's `for` loops.
    active: usize,
    /// The jumps of each open block.
    jumps: Vec<Jumps>,
    vararg: bool,
    /// For each local, what decides whether it takes a register and for how long.
    register: Vec<Register>,
    /// The function or one inside it has a global name, which in Lua is a use of its `_ENV` upvalue.
    globals: bool,
}

#[derive(Default)]
struct Scope {
    locals: Vec<(Rc<str>, LocalId)>,
    /// Those that the statement being parsed refers to.
    referred: Vec<LocalId>,
}

/// A local of one of the functions being parsed, by its place in [`Parser::funcs`].
type Visible = (usize, LocalId);

/// Where a local is declared and last used; positions are token indices.
struct Register {
    line: u32,
    /// The scope that declares it, and the local whose name it hides.
    scope: usize,
    hides: Option<Visible>,
    /// The first local of the statement that declares this one.
    statement: LocalId,
    /// How many values that statement has, if it is a `local` statement.
    values: usize,
    constant_value: bool,
    /// Referred to since the last statement of its block ended.
    referred: bool,
    /// In use until its scope ends.
    pinned: bool,
    start: usize,
    /// The end of the last statement of its block that refers to it.
    last_use: usize,
    scope_end: usize,
}

/// A token that opens a construct, for the error when the construct is not closed.
#[derive(Clone, Copy)]
struct Open {
    name: &'static str,
    line: u32,
    col: u32,
}

/// What [`Parser::simple_type`] read: a type, or a type pack (with its type if it has just one).
enum SimpleType {
    Type(TypeAnn),
    Pack(Option<TypeAnn>),
}

/// How deep the tree around the cursor is.
#[derive(Clone, Copy, Default)]
struct Depth {
    /// Statements and expressions inside each other: what Lua limits.
    levels: u32,
    /// Those, types, and the parts of chains such as `a + b + c` and `a.b.c`: what Luau limits.
    all: u32,
    /// How deep the tree of the innermost open part goes. Each part of a chain puts what came before it one
    /// level down, so this can be far more than what is around the cursor.
    reach: u32,
}

/// The labels of a block, and the `goto`s in it and in the blocks inside it that have no label yet.
#[derive(Default)]
struct Jumps {
    labels: Vec<Place>,
    /// Where in `labels` each name is.
    places: HashMap<Rc<str>, usize>,
    gotos: Vec<Place>,
}

/// A label or a `goto`, with how many locals of the block are in scope at it.
struct Place {
    name: Rc<str>,
    line: u32,
    locals: usize,
}

struct Parser {
    src: Rc<[u8]>,
    toks: Vec<Token>,
    pos: usize,
    /// The functions being parsed, outermost first. The main one is at [`Parser::main`].
    funcs: Vec<FuncState>,
    main: usize,
    /// The local that each name stands for at the cursor.
    names: FastMap<Rc<str>, Visible>,
    /// A local named `_ENV` was declared, so names that are no variables may be its fields.
    env_declared: bool,
    /// The chunk assigns `_ENV` where no variable has that name.
    env_assigned: bool,
    /// The chunk names the global `setfenv`.
    sets_env: bool,
    /// Loop nesting of the current function, for `break` / `continue` checks.
    loops: Vec<u32>,
    exports: Vec<LocalId>,
    /// Their names.
    exported: FastSet<Rc<str>>,
    /// The classes being declared, outermost first.
    classes: Vec<ClassCtx>,
    /// Inside a class method body (nested functions included): `e._name` is a private access.
    in_method: bool,
    /// A `--!native` module: every function gets the `native` attribute.
    native_module: bool,
    /// Type aliases by name: the token position after the name.
    aliases: std::collections::HashMap<Rc<str>, usize>,
    lua: bool,
    /// The names that some `goto` of the chunk has, once asked for.
    goto_targets: std::cell::OnceCell<std::collections::HashSet<Rc<str>>>,
    /// The opener of the last `end` / `until` whose indentation does not match.
    suspect: Open,
    depth: Depth,
    /// The first limit that is exceeded, reported when the chunk has no syntax error.
    limit: Option<SyntaxError>,
    /// The main chunk has a `return`.
    returns: bool,
    /// Inside a type function: the functions below this index are out of its reach.
    type_floor: Option<usize>,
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

/// The deepest tree and the longest union (upstream's `LuauRecursionLimit` and `LuauTypeLengthLimit`), and how
/// deep Lua nests (`LUAI_MAXCCALLS`).
const MAX_DEPTH: usize = 1000;
const MAX_MEMBERS: usize = 1000;
const MAX_LUA_LEVELS: u32 = 200;
const TYPE: &str = "type annotation";
/// The stack that dropping one level of the tree takes, at most. Lua has no limit for chains.
const TREE_LEVEL: usize = 512;

/// The error for a tree that is too deep.
pub(crate) fn too_deep(what: &str) -> String {
    format!("Exceeded allowed recursion depth; simplify your {what} to make the code compile")
}

/// The most locals in scope in a function, and the most upvalues of one (upstream's `kMaxLocalCount` and
/// `kMaxUpvalueCount`).
const MAX_LOCALS: usize = 200;
const MAX_UPVALUES: usize = 200;
const MAX_LUA_UPVALUES: usize = 255;
const MAX_PARAMS: usize = 255;
/// The unnamed locals a `for` loop of Lua has.
const LUA_FOR_LOCALS: usize = 3;

/// Parses a chunk: the main function (vararg, no parameters).
///
/// `_ENV` names the environment of the running function. In a chunk that assigns it, `_ENV` is a
/// variable around the main function instead, its only upvalue, and every name that is no variable
/// is a field of it. So all functions of the chunk see the assignment.
pub fn parse(src: &[u8], chunk_name: &str) -> P<Rc<FuncBody>> {
    parse_as(src, chunk_name, false)
}

/// [`parse`]. `lua`: also take what Lua's grammar has and Luau reports as an error, empty statements,
/// and calls whose `(` starts a new line.
pub fn parse_as(src: &[u8], chunk_name: &str, lua: bool) -> P<Rc<FuncBody>> {
    let src: Rc<[u8]> = src.into();
    let toks = tokenize(&src, lua);
    let native = header_hotcomment(&src, "native");
    let mut p = Parser::new(src.clone(), toks, native, lua);
    let main = p.chunk(chunk_name)?;
    if !p.env_assigned {
        return Ok(main);
    }
    let mut p = Parser::new(src, p.toks, native, lua);
    p.open_func(false);
    let env = p.new_local(ENV.into());
    p.activate(env);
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
    fn new(src: Rc<[u8]>, toks: Vec<Token>, native_module: bool, lua: bool) -> Parser {
        Parser {
            src,
            suspect: Open { name: "", line: 1, col: 0 },
            depth: Depth::default(),
            limit: None,
            returns: false,
            type_floor: None,
            aliases: type_aliases(&toks),
            toks,
            pos: 0,
            funcs: Vec::new(),
            main: 0,
            names: FastMap::default(),
            env_declared: false,
            env_assigned: false,
            sets_env: false,
            loops: vec![0],
            exports: Vec::new(),
            exported: FastSet::default(),
            classes: Vec::new(),
            in_method: false,
            native_module,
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
        let fs = self.close_func();
        self.check_registers(&fs);
        if let Some(e) = self.limit.take() {
            return Err(e);
        }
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
            sets_env: self.sets_env,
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

    /// Begins a part of the tree. Gives what [`leave`](Parser::leave) needs at its end.
    fn enter(&mut self) -> Depth {
        let around = self.depth;
        self.depth.reach = around.all;
        around
    }

    fn leave(&mut self, around: Depth) {
        self.depth = Depth { reach: around.reach.max(self.depth.reach), ..around };
    }

    /// Counts a part of a chain, which makes the tree deeper, though the parser is not.
    fn longer(&mut self, what: &str) -> P<()> {
        self.depth.all += 1;
        self.depth.reach += 1;
        let room = lumen_common::stack::headroom().unwrap_or(0);
        if room < self.depth.reach as usize * TREE_LEVEL || !self.lua && self.depth.all as usize > MAX_DEPTH {
            return self.err(too_deep(what));
        }
        Ok(())
    }

    /// Counts a construct inside another one.
    fn deeper(&mut self, what: &str) -> P<()> {
        self.depth.levels += 1;
        if self.lua && self.depth.levels > MAX_LUA_LEVELS {
            return self.err(format!("too many C levels (limit is {MAX_LUA_LEVELS})"));
        }
        self.longer(what)
    }

    /// How the token at the cursor reads in a message.
    fn got(&self) -> String {
        self.toks[self.pos].describe(&self.src)
    }

    fn err_expected<T>(&self, what: &str) -> P<T> {
        self.err(format!("Expected {what}, got {}", self.got()))
    }

    fn expect(&mut self, t: Tok, ctx: &str) -> P<()> {
        if self.check(&t) {
            Ok(())
        } else if ctx.is_empty() {
            self.err_expected(&format!("'{}'", t.text()))
        } else {
            self.err(format!("Expected '{}' {ctx}, got {}", t.text(), self.got()))
        }
    }

    /// The token at the cursor as the opener of a construct called `name`.
    fn here(&self, name: &'static str) -> Open {
        let t = &self.toks[self.pos];
        Open { name, line: t.line, col: t.col }
    }

    fn mismatch(&self, t: &Tok, open: Open) -> String {
        let at = if self.line() == open.line {
            format!("column {}", open.col)
        } else {
            format!("line {}", open.line)
        };
        format!("Expected '{}' (to close '{}' at {at}), got {}", t.text(), open.name, self.got())
    }

    /// The token closing the construct that `open` began.
    fn expect_match(&mut self, t: Tok, open: Open) -> P<()> {
        let block = matches!(t, Tok::End | Tok::Until);
        if self.peek() == &t {
            let col = self.toks[self.pos].col;
            if block && self.line() != open.line && col != open.col && self.suspect.line < open.line {
                self.suspect = open;
            }
            self.advance();
            return Ok(());
        }
        let mut msg = self.mismatch(&t, open);
        if block && self.suspect.line > open.line {
            let Open { name, line, .. } = self.suspect;
            msg.push_str(&format!("; did you forget to close '{name}' at line {line}?"));
        }
        self.err(msg)
    }

    /// A name; `what` says what it names, for the error.
    fn name(&mut self, what: &str) -> P<Rc<str>> {
        match self.peek().clone() {
            Tok::Name(n) if !(self.lua && &*n == "goto") => {
                self.advance();
                Ok(n)
            }
            _ if what.is_empty() => self.err_expected("identifier"),
            _ => self.err_expected(&format!("identifier when parsing {what}")),
        }
    }

    fn is_name(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Name(n) if &**n == s)
    }

    /// The string at the cursor, whose escape sequences must all mean something.
    fn check_escapes(&self) -> P<()> {
        if self.toks[self.pos].bad {
            return self.err(if self.lua {
                "invalid escape sequence"
            } else {
                "String literal contains malformed escape sequence"
            });
        }
        Ok(())
    }

    // ---- scopes ------------------------------------------------------------------------------

    fn open_func(&mut self, vararg: bool) {
        self.funcs.push(FuncState {
            locals: Vec::new(),
            upvals: Vec::new(),
            captures: FastMap::default(),
            scopes: vec![Scope::default()],
            active: 0,
            jumps: Vec::new(),
            vararg,
            register: Vec::new(),
            globals: false,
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
        let single = self.funcs.len() - 1 == self.main && self.loops.last() == Some(&0);
        let line = self.line();
        let fs = self.fs();
        fs.register.push(Register {
            line,
            scope: 0,
            hides: None,
            statement: fs.locals.len() as LocalId,
            values: 0,
            constant_value: false,
            referred: false,
            pinned: false,
            start: 0,
            last_use: 0,
            scope_end: usize::MAX,
        });
        fs.locals.push(LocalInfo { name, captured: false, assigned, written: assigned, single, fixed: false, constant: false });
        (fs.locals.len() - 1) as LocalId
    }

    fn activate(&mut self, id: LocalId) {
        let (pos, level) = (self.pos, self.funcs.len() - 1);
        let fs = &mut self.funcs[level];
        let name = fs.locals[id as usize].name.clone();
        let register = &mut fs.register[id as usize];
        (register.start, register.last_use) = (pos, pos);
        register.scope = fs.scopes.len() - 1;
        register.hides = self.names.insert(name.clone(), (level, id));
        fs.scopes[register.scope].locals.push((name, id));
        self.count_locals(1);
    }

    /// Lua limits the locals in scope, whether they are used or not.
    fn count_locals(&mut self, more: usize) {
        let fs = self.fs();
        fs.active += more;
        let active = fs.active;
        if self.lua && active > MAX_LOCALS {
            let msg = format!("too many local variables (limit is {MAX_LOCALS})");
            let line = self.line();
            self.limit.get_or_insert(SyntaxError { line, msg });
        }
    }

    /// Keeps the local in use until its scope ends.
    fn pin(&mut self, id: LocalId) {
        self.fs().register[id as usize].pinned = true;
    }

    /// Notes which locals of the innermost block the statement that ends here refers to.
    fn end_statement(&mut self) {
        let pos = self.pos;
        let fs = self.fs();
        let Some(scope) = fs.scopes.last_mut() else { return };
        for id in scope.referred.drain(..) {
            let register = &mut fs.register[id as usize];
            (register.referred, register.last_use) = (false, pos);
        }
    }

    fn refer(&mut self, (level, id): Visible) {
        let fs = &mut self.funcs[level];
        let register = &mut fs.register[id as usize];
        if !std::mem::replace(&mut register.referred, true) {
            fs.scopes[register.scope].referred.push(id);
        }
    }

    fn open_scope(&mut self) {
        self.fs().scopes.push(Scope::default());
    }

    fn close_scope(&mut self) {
        let pos = self.pos;
        let fs = self.fs();
        let Scope { locals, .. } = fs.scopes.pop().unwrap_or_default();
        for &(_, id) in &locals {
            let register = &mut fs.register[id as usize];
            register.scope_end = pos;
            // Referred to after the last statement, as by the condition of `repeat`.
            register.pinned |= register.referred;
        }
        fs.active -= locals.len();
        let hides: Vec<_> = locals.into_iter().map(|(name, id)| (name, fs.register[id as usize].hides)).collect();
        self.uncover(hides);
    }

    /// The names of locals that end stand for what these locals hide again.
    fn uncover(&mut self, ended: Vec<(Rc<str>, Option<Visible>)>) {
        for (name, hidden) in ended.into_iter().rev() {
            match hidden {
                Some(local) => self.names.insert(name, local),
                None => self.names.remove(&name),
            };
        }
    }

    /// The end of the function being parsed, whose parameters are in scope until here.
    fn close_func(&mut self) -> FuncState {
        let mut fs = self.funcs.pop().unwrap_or_else(|| unreachable!());
        let left = std::mem::take(&mut fs.scopes).into_iter().flat_map(|scope| scope.locals);
        self.uncover(left.map(|(name, id)| (name, fs.register[id as usize].hides)).collect());
        fs
    }

    /// Records that more than [`MAX_LOCALS`] locals need a register at once. As upstream, a local
    /// is in use from its declaration to the last statement of its block that refers to it, or to
    /// the end of its scope if it is a parameter or a closure captures it. The locals of a
    /// statement whose values are all constants that never change take no register. Those that one
    /// statement declares together keep their registers until their scope ends.
    fn check_registers(&mut self, fs: &FuncState) {
        if self.lua || fs.locals.len() <= MAX_LOCALS {
            return;
        }
        // Where the locals that are in use end, and where the registers that locals have are free again.
        let (mut ends, mut taken): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
        let mut first = 0;
        while first < fs.locals.len() {
            let statement = &fs.register[first];
            let count = fs.register[first..].iter().take_while(|r| r.statement == statement.statement).count();
            let group = first..first + count;
            first += count;
            let constant = |i: usize| fs.register[i].constant_value && !fs.locals[i].assigned;
            if statement.values <= count && group.clone().all(constant) {
                continue;
            }
            taken.retain(|&end| end >= fs.register[group.start].start);
            let registers = if count > MAX_PARAMS || count > 1 && taken.len() + count > MAX_PARAMS {
                Some(format!("Out of registers when trying to allocate {count} registers: exceeded limit 255"))
            } else if count == MAX_PARAMS && statement.values == 1 {
                Some("Exceeded result count limit; simplify the code to compile".into())
            } else {
                None
            };
            if let Some(msg) = registers {
                self.limit.get_or_insert(SyntaxError { line: statement.line, msg });
                return;
            }
            for i in group {
                let (register, local) = (&fs.register[i], &fs.locals[i]);
                ends.retain(|&end| end >= register.start);
                let end = if register.pinned || local.captured { register.scope_end } else { register.last_use };
                ends.push(end);
                taken.push(if count > 1 { register.scope_end } else { end });
                if ends.len() > MAX_LOCALS {
                    let msg = format!("Out of local registers when trying to allocate {}: exceeded limit {MAX_LOCALS}", local.name);
                    self.limit.get_or_insert(SyntaxError { line: register.line, msg });
                    return;
                }
            }
        }
    }

    /// Whether `e` is made of constants only.
    fn constant_value(&self, e: &Expr) -> bool {
        match &e.kind {
            _ if lumen_common::stack::exhausted() => false,
            ExprKind::Nil | ExprKind::True | ExprKind::False | ExprKind::Num(_) | ExprKind::Str(_) => true,
            ExprKind::Paren(e) | ExprKind::Un(_, e) => self.constant_value(e),
            ExprKind::Bin(_, a, b) => self.constant_value(a) && self.constant_value(b),
            ExprKind::Local(id) => {
                let fs = &self.funcs[self.funcs.len() - 1];
                fs.register[*id as usize].constant_value && !fs.locals[*id as usize].assigned
            }
            ExprKind::Upval(_) => true,
            ExprKind::IfElse(arms, other) => {
                self.constant_value(other)
                    && arms.iter().all(|(_, c, v)| self.constant_value(c) && self.constant_value(v))
            }
            _ => false,
        }
    }

    /// The variable of the function at `level` that is `local`, which has this name.
    fn reach(&mut self, level: usize, name: &str, local: Visible) -> Res {
        if level == local.0 {
            self.refer(local);
            return Res::Local(local.1);
        }
        let src = match self.reach(level - 1, name, local) {
            Res::Local(id) => {
                self.funcs[level - 1].locals[id as usize].captured = true;
                UpvalSource::Local(id)
            }
            Res::Upval(i) => UpvalSource::Upval(i),
        };
        let fs = &mut self.funcs[level];
        let upvals = &mut fs.upvals;
        Res::Upval(*fs.captures.entry(src).or_insert_with(|| {
            upvals.push((name.into(), src));
            upvals.len() as u32 - 1
        }))
    }

    /// The local or upvalue called `name`.
    fn variable(&mut self, name: &str) -> Option<ExprKind> {
        let local = *self.names.get(name)?;
        Some(match self.reach(self.funcs.len() - 1, name, local) {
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
            None => {
                self.fs().globals = true;
                self.sets_env |= &*name == "setfenv";
                Expr { kind: ExprKind::Global(name), line }
            }
        }
    }

    fn mark_assigned(&mut self, e: &Expr) {
        let level = self.funcs.len() - 1;
        match e.kind {
            ExprKind::Local(id) => self.funcs[level].locals[id as usize].write(),
            ExprKind::Upval(i) => self.mark_upval_assigned(level, i),
            ExprKind::Environment => self.env_assigned = true,
            _ => {}
        }
    }

    fn mark_upval_assigned(&mut self, level: usize, idx: u32) {
        match self.funcs[level].upvals[idx as usize].1 {
            UpvalSource::Local(id) => self.funcs[level - 1].locals[id as usize].write(),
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
            let around = self.enter();
            self.deeper("block")?;
            let statement = self.statement()?;
            self.leave(around);
            self.end_statement();
            let Some(s) = statement else {
                self.check(&Tok::Semi);
                continue;
            };
            // Lua takes statements after `break`.
            let last = matches!(s, Stat::Return { .. } | Stat::Continue(_))
                || (!self.lua && matches!(s, Stat::Break(_)));
            stats.push(s);
            self.check(&Tok::Semi);
            if last {
                break;
            }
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
        self.fs().scopes.iter().rev().nth(out).map_or(0, |s| s.locals.len())
    }

    /// The end of a block: its `goto`s meet its labels, and the others go on to the block around it.
    fn close_jumps(&mut self) -> P<()> {
        let around = self.locals_in_scope(1);
        let fs = self.fs();
        let Jumps { labels, places, gotos } = fs.jumps.pop().unwrap_or_default();
        let locals = fs.scopes.last().map_or(&[][..], |s| &s.locals[..]);
        for goto in gotos {
            let Place { name, line, locals: from } = goto;
            if let Some(label) = places.get(&name).map(|&at| &labels[at]) {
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
        if self.peek() != &Tok::DColon {
            return false;
        }
        let new_line = self.pos > 0 && self.toks[self.pos - 1].line != self.line();
        // Lua has no casts; a `::` on a new line begins a label.
        if self.lua && new_line {
            return true;
        }
        if self.peek_at(2) != &Tok::DColon {
            return false;
        }
        let Tok::Name(label) = self.peek_at(1) else { return false };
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
        let name = self.name("")?;
        self.expect(Tok::DColon, "after label name")?;
        let locals = self.locals_in_scope(0);
        let Jumps { labels, places, .. } = self.jumps();
        if let Some(&same) = places.get(&name) {
            let msg = format!("label '{name}' already defined on line {}", labels[same].line);
            return Err(SyntaxError { line, msg });
        }
        places.insert(name.clone(), labels.len());
        labels.push(Place { name: name.clone(), line, locals });
        Ok(Stat::Label(name, line))
    }

    fn goto_stat(&mut self, line: u32) -> P<Stat> {
        self.advance();
        let name = self.name("")?;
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

    /// A variable of a `for` loop, which every turn has its own of.
    fn loop_local(&mut self, name: Rc<str>) -> LocalId {
        let id = self.new_local(name);
        self.fs().locals[id as usize].single = false;
        id
    }

    fn loop_body(&mut self) -> P<Block> {
        *self.loops.last_mut().unwrap_or_else(|| unreachable!()) += 1;
        let b = self.block()?;
        *self.loops.last_mut().unwrap_or_else(|| unreachable!()) -= 1;
        Ok(b)
    }

    fn statement(&mut self) -> P<Option<Stat>> {
        let line = self.line();
        let s = match self.peek().clone() {
            Tok::If => self.if_stat()?,
            Tok::While => {
                self.advance();
                let bind = self.cond_binding("while local")?;
                let cond = self.expr()?;
                let open = self.here("do");
                self.expect(Tok::Do, "when parsing while loop")?;
                self.open_scope();
                let bind = bind.map(|(n, constant)| self.declare_now(n, constant));
                let body = self.loop_body()?;
                self.close_scope();
                self.expect_match(Tok::End, open)?;
                Stat::While { bind, cond, body }
            }
            Tok::Do => {
                let open = self.here("do");
                self.advance();
                let b = self.scoped_block()?;
                self.expect_match(Tok::End, open)?;
                Stat::Do(b)
            }
            Tok::For => self.for_stat()?,
            Tok::Repeat => {
                let open = self.here("repeat");
                self.advance();
                self.open_scope();
                let body = self.loop_body()?;
                self.expect_match(Tok::Until, open)?;
                let cond = self.expr()?;
                self.close_scope();
                Stat::Repeat { body, cond }
            }
            Tok::Function => {
                let open = self.here("function");
                self.advance();
                self.function_stat(line, Vec::new(), open)?
            }
            Tok::Local => {
                let start = self.here("function");
                self.advance();
                self.local_decl(line, Vec::new(), false, start)?
            }
            Tok::Return => {
                self.advance();
                let exprs = if self.block_follow() || self.peek() == &Tok::Semi { Vec::new() } else { self.exprlist()? };
                if self.funcs.len() == self.main + 1 {
                    if !self.exports.is_empty() {
                        return self.export_conflict(line);
                    }
                    self.returns = true;
                }
                Stat::Return { exprs, line }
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
            Tok::Attr(_) | Tok::AttrOpen => self.attributed_stat(line)?,
            Tok::Break => {
                self.advance();
                if *self.loops.last().unwrap_or(&0) == 0 {
                    return Err(SyntaxError { line, msg: "break statement must be inside a loop".into() });
                }
                Stat::Break(line)
            }
            Tok::Name(n) if &*n == "goto" && (self.lua || matches!(self.peek_at(1), Tok::Name(_))) => {
                self.goto_stat(line)?
            }
            Tok::DColon if matches!(self.peek_at(1), Tok::Name(_)) && self.peek_at(2) == &Tok::DColon => {
                self.label(line)?
            }
            _ => return self.expr_stat(),
        };
        Ok(Some(s))
    }

    fn export_conflict<T>(&self, line: u32) -> P<T> {
        self.err_at(line, "Exporting values is not compatible with top-level return (export/return conflict)")
    }

    /// A statement that begins with attributes: a function declaration.
    fn attributed_stat(&mut self, line: u32) -> P<Stat> {
        let start = self.here("function");
        let attrs = self.attributes()?;
        if self.peek() == &Tok::Function {
            let open = self.here("function");
            self.advance();
            return self.function_stat(line, attrs, open);
        }
        let export = self.is_name("export");
        let kind = if self.peek() == &Tok::Local || self.is_name("const") {
            "local"
        } else if export {
            "export"
        } else {
            return self.err(format!(
                "Expected 'function', 'local function', 'const function', 'declare function' or a function type declaration after attribute, but got {} instead",
                self.got()
            ));
        };
        let constant = kind == "local" && self.peek() != &Tok::Local;
        self.advance();
        if export {
            self.check_export()?;
        }
        if self.peek() != &Tok::Function {
            return self.err(format!("Expected 'function' after {kind} declaration with attribute, but got {} instead", self.got()));
        }
        if export {
            self.export_stat(line, attrs, start)
        } else {
            self.local_decl(line, attrs, constant, start)
        }
    }

    fn attributes(&mut self) -> P<Vec<Rc<str>>> {
        let mut out: Vec<Rc<str>> = Vec::new();
        loop {
            match self.peek().clone() {
                Tok::Attr(a) => {
                    self.check_attr(&a, &out)?;
                    self.advance();
                    out.push(a);
                }
                Tok::AttrOpen => {
                    let open = self.here("@[");
                    self.advance();
                    if self.peek() == &Tok::RBracket {
                        return self.err("Attribute list cannot be empty");
                    }
                    loop {
                        let line = self.line();
                        let n = self.name("attribute name")?;
                        let args = match self.peek() {
                            Tok::Str(_) | Tok::LBrace | Tok::LParen => self.call_args()?,
                            _ => Vec::new(),
                        };
                        if !args.iter().all(is_literal) {
                            return self.err("Only literals can be passed as arguments for attributes");
                        }
                        self.check_attr(&n, &out)?;
                        if &*n == "deprecated" {
                            if let Some(msg) = deprecated_error(&args) {
                                return self.err_at(line, msg);
                            }
                        }
                        out.push(n);
                        if !self.check(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect_match(Tok::RBracket, open)?;
                }
                _ => return Ok(out),
            }
        }
    }

    fn check_attr(&self, a: &str, have: &[Rc<str>]) -> P<()> {
        if a.is_empty() {
            return self.err("Attribute name is missing");
        }
        if !matches!(a, "native" | "checked" | "deprecated") {
            return self.err(format!("Invalid attribute '@{a}'"));
        }
        if have.iter().any(|h| &**h == a) {
            return self.err(format!("Cannot duplicate attribute '@{a}'"));
        }
        Ok(())
    }

    fn if_stat(&mut self) -> P<Stat> {
        self.advance();
        let (arm, mut open) = self.if_arm()?;
        let mut conds = vec![arm];
        let mut else_ = None;
        loop {
            match self.peek() {
                Tok::Elseif => {
                    if !self.lua {
                        self.longer("expression")?;
                    }
                    self.advance();
                    let (arm, then) = self.if_arm()?;
                    conds.push(arm);
                    open = then;
                }
                Tok::Else => {
                    let open = self.here("else");
                    self.advance();
                    else_ = Some(self.scoped_block()?);
                    self.expect_match(Tok::End, open)?;
                    break;
                }
                _ => {
                    self.expect_match(Tok::End, open)?;
                    break;
                }
            }
        }
        Ok(Stat::If { conds, else_ })
    }

    /// `cond then block` after `if` / `elseif`, with an optional `local x =` / `const x =` binding.
    fn if_arm(&mut self) -> P<(IfArm, Open)> {
        let bind = self.cond_binding("if local")?;
        let cond = self.expr()?;
        let open = self.here("then");
        self.expect(Tok::Then, "when parsing if statement")?;
        self.open_scope();
        let bind = bind.map(|(n, constant)| self.declare_now(n, constant));
        let block = self.block();
        self.close_scope();
        Ok((IfArm { bind, cond, block: block? }, open))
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
    fn declare_now(&mut self, name: Rc<str>, constant: bool) -> LocalId {
        let id = self.new_local(name);
        self.fs().locals[id as usize].constant = constant;
        self.activate(id);
        self.pin(id);
        id
    }

    fn binding(&mut self) -> P<Rc<str>> {
        let n = self.name("variable name")?;
        if self.check(&Tok::Colon) {
            self.parse_type()?;
        }
        Ok(n)
    }

    fn for_stat(&mut self) -> P<Stat> {
        let line = self.line();
        self.advance();
        let first = self.binding()?;
        if self.check(&Tok::Assign) {
            let start = self.expr()?;
            self.expect(Tok::Comma, "when parsing index range")?;
            let limit = self.expr()?;
            let step = if self.check(&Tok::Comma) { Some(self.expr()?) } else { None };
            let open = self.here("do");
            self.expect(Tok::Do, "when parsing for loop")?;
            let hidden = if self.lua { LUA_FOR_LOCALS } else { 0 };
            self.count_locals(hidden);
            self.open_scope();
            let var = self.loop_local(first);
            self.activate(var);
            self.pin(var);
            let body = self.loop_body()?;
            self.close_scope();
            self.fs().active -= hidden;
            self.expect_match(Tok::End, open)?;
            return Ok(Stat::NumFor { var, start, limit, step, body, line });
        }
        let mut names = vec![first];
        while self.check(&Tok::Comma) {
            names.push(self.binding()?);
        }
        self.expect(Tok::In, "when parsing for loop")?;
        let exprs = self.exprlist()?;
        let open = self.here("do");
        self.expect(Tok::Do, "when parsing for loop")?;
        // The loop's own three values take registers too.
        if !self.lua && names.len() + 3 > MAX_PARAMS {
            let msg = format!("Out of registers when trying to allocate {} registers: exceeded limit 255", names.len());
            self.limit.get_or_insert(SyntaxError { line, msg });
        }
        let hidden = if self.lua { LUA_FOR_LOCALS } else { 0 };
        self.count_locals(hidden);
        self.open_scope();
        let vars: Vec<LocalId> = names.into_iter().map(|n| self.loop_local(n)).collect();
        for &v in &vars {
            self.activate(v);
            self.pin(v);
        }
        let body = self.loop_body()?;
        self.close_scope();
        self.fs().active -= hidden;
        self.expect_match(Tok::End, open)?;
        Ok(Stat::GenFor { vars, exprs, body, line })
    }

    fn function_stat(&mut self, line: u32, attrs: Vec<Rc<str>>, open: Open) -> P<Stat> {
        let nline = self.line();
        let n = self.name("function name")?;
        let mut full = n.to_string();
        let mut target = self.resolve(n, nline);
        let mut method = false;
        loop {
            match self.peek() {
                Tok::Dot | Tok::Colon => {
                    let colon = self.peek() == &Tok::Colon;
                    self.advance();
                    let k = self.name(if colon { "method name" } else { "field name" })?;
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
            self.check_assignable(&target, target.line)?;
        }
        let short: Rc<str> = full.rsplit(['.', ':']).next().unwrap_or(&full).into();
        let func = self.func_body(short, method, line, attrs, open)?;
        self.mark_assigned(&target);
        Ok(Stat::Function { target, func, line })
    }

    /// After `local` / `const`: a function, a class or a variable list. `start` is where the
    /// statement began.
    fn local_decl(&mut self, line: u32, attrs: Vec<Rc<str>>, constant: bool, start: Open) -> P<Stat> {
        if self.peek() == &Tok::Function {
            let mut open = self.here("function");
            if open.line == start.line {
                open.col = start.col;
            }
            self.advance();
            return self.local_function(attrs, constant, open);
        }
        let open = self.is_name("open") && matches!(self.peek_at(1), Tok::Name(c) if &**c == "class");
        if open || (self.is_name("class") && matches!(self.peek_at(1), Tok::Name(_))) {
            if open {
                self.advance();
            }
            self.advance();
            return self.class_stat(line, Some(constant), open);
        }
        self.local_stat(line, constant)
    }

    fn local_function(&mut self, attrs: Vec<Rc<str>>, constant: bool, open: Open) -> P<Stat> {
        let line = self.line();
        let n = self.name("variable name")?;
        let id = self.new_local(n.clone());
        self.fs().locals[id as usize].constant = constant;
        self.activate(id);
        let func = self.func_body(n, false, line, attrs, open)?;
        // Functions of Lua show what they capture, themselves included, which is there before they are.
        if self.lua && func.upvals.iter().any(|&(_, src)| src == UpvalSource::Local(id)) {
            self.fs().locals[id as usize].assigned = true;
        }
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
        let values: Vec<bool> = (0..names.len())
            .map(|i| match exprs.get(i) {
                Some(e) => self.constant_value(e),
                None => !exprs.last().is_some_and(|e| e.is_multi()),
            })
            .collect();
        let ids: Vec<LocalId> = names.into_iter().map(|n| self.new_local(n)).collect();
        for (&id, value) in ids.iter().zip(values) {
            let local = &mut self.fs().locals[id as usize];
            (local.constant, local.fixed) = (constant, value);
            let register = &mut self.fs().register[id as usize];
            (register.statement, register.values, register.constant_value) = (ids[0], exprs.len(), value);
            self.activate(id);
        }
        Ok(Stat::Local { ids, exprs, line })
    }

    /// Whether the `export` just read stands where it may.
    fn check_export(&mut self) -> P<()> {
        if self.funcs.len() != self.main + 1 || self.fs().scopes.len() != 1 {
            return self.err_at(self.toks[self.pos - 1].line, "'export' may only be applied to top-level statements");
        }
        Ok(())
    }

    /// After `export`: a `local` / `const` / `function` / `class` declaration whose bindings
    /// become the module's exports.
    fn export_stat(&mut self, line: u32, attrs: Vec<Rc<str>>, start: Open) -> P<Stat> {
        self.check_export()?;
        let s = if self.check(&Tok::Local) {
            if self.peek() == &Tok::Function {
                return self.err_at(line, "'export' must be followed by an identifier or 'function'; try removing 'local'");
            }
            self.local_decl(line, attrs, false, start)?
        } else if self.is_name("const") {
            self.advance();
            if self.peek() == &Tok::Function {
                return self.err_at(line, "'export' must be followed by an identifier or 'function'");
            }
            self.local_decl(line, attrs, true, start)?
        } else {
            self.local_decl(line, attrs, true, start)?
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
        if self.returns && !ids.is_empty() {
            return self.export_conflict(line);
        }
        for id in ids {
            let name = self.fs().locals[id as usize].name.clone();
            if !self.exported.insert(name.clone()) {
                return self.err(format!("Duplicate exported identifier '{name}'"));
            }
            self.funcs[self.main].register[id as usize].pinned = true;
            self.exports.push(id);
        }
        Ok(s)
    }

    /// `class Name [extends Base] members end`, after the `class` keyword. `local`: `None` for the
    /// assignment form, `Some(constant)` for `local` / `const` / `export` classes.
    fn class_stat(&mut self, line: u32, local: Option<bool>, open: bool) -> P<Stat> {
        let open_at = Open { name: "class", line, col: self.toks[self.pos.saturating_sub(1)].col };
        let nline = self.line();
        let name = self.name("class name")?;
        let extends = if self.is_name("extends") {
            self.advance();
            Some(self.suffixed_expr()?)
        } else {
            None
        };
        let target = match local {
            Some(constant) => ClassTarget::Local(self.declare_now(name.clone(), constant)),
            None => {
                let e = self.resolve(name.clone(), nline);
                self.check_assignable(&e, nline)?;
                self.mark_assigned(&e);
                ClassTarget::Assign(e)
            }
        };
        let hidden_name: Rc<str> = format!("(class {})", self.classes.len()).into();
        let hidden = self.declare_now(hidden_name.clone(), true);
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
            if self.peek() == &Tok::Function {
                let open = self.here("function");
                self.advance();
                let mline = self.line();
                let m = self.name("method name")?;
                let public = access.unwrap_or(true);
                let in_method = std::mem::replace(&mut self.in_method, true);
                let func = self.func_body(m.clone(), false, mline, Vec::new(), open);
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
                let f = self.name("property name")?;
                if self.check(&Tok::Colon) {
                    self.parse_type()?;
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
        self.expect_match(Tok::End, open_at)?;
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

    fn expr_stat(&mut self) -> P<Option<Stat>> {
        let start = self.here("function");
        let line = start.line;
        let first = self.pos;
        let word = match self.peek() {
            Tok::Name(n) => Some(n.clone()),
            _ => None,
        };
        let e = self.suffixed_expr()?;
        if matches!(e.kind, ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::PrivateMethod(..)) {
            return Ok(Some(Stat::Expr(e)));
        }
        if matches!(self.peek(), Tok::Assign | Tok::Comma) {
            self.check_assignable(&e, line)?;
            let mut targets = vec![e];
            while self.check(&Tok::Comma) {
                let line = self.line();
                let t = self.suffixed_expr()?;
                self.check_assignable(&t, line)?;
                targets.push(t);
            }
            self.expect(Tok::Assign, "when parsing assignment")?;
            let exprs = self.exprlist()?;
            for t in &targets {
                self.mark_assigned(t);
            }
            return Ok(Some(Stat::Assign { targets, exprs, line }));
        }
        if let Some(op) = compound_op(self.peek()) {
            self.check_assignable(&e, line)?;
            self.advance();
            let rhs = self.expr()?;
            self.mark_assigned(&e);
            return Ok(Some(Stat::Compound { target: e, op, expr: rhs, line }));
        }
        // The words that begin a statement only where no call or assignment can.
        match word.filter(|_| self.pos == first + 1).as_deref() {
            Some("type") => {
                self.type_alias()?;
                return Ok(None);
            }
            Some("export") if self.is_name("type") => {
                self.advance();
                self.type_alias()?;
                return Ok(None);
            }
            Some("export")
                if matches!(self.peek(), Tok::Local | Tok::Function)
                    || matches!(self.peek(), Tok::Name(t) if matches!(&**t, "const" | "class" | "open")) =>
            {
                return self.export_stat(line, Vec::new(), start).map(Some);
            }
            Some("continue") => {
                if *self.loops.last().unwrap_or(&0) == 0 {
                    return Err(SyntaxError { line, msg: "continue statement must be inside a loop".into() });
                }
                return Ok(Some(Stat::Continue(line)));
            }
            Some("const") => return self.local_decl(line, Vec::new(), true, start).map(Some),
            _ => {}
        }
        Err(SyntaxError { line, msg: "Incomplete statement: expected assignment or a function call".into() })
    }

    /// Whether `e`, which begins on `line`, can be assigned to.
    fn check_assignable(&self, e: &Expr, line: u32) -> P<()> {
        let level = self.funcs.len() - 1;
        let local = match e.kind {
            ExprKind::Local(id) => Some(&self.funcs[level].locals[id as usize]),
            ExprKind::Upval(i) => Some(self.upval_local(level, i)),
            ExprKind::Global(_) | ExprKind::Environment | ExprKind::Index(..) | ExprKind::Private(..) => None,
            _ => return Err(SyntaxError { line, msg: "Assigned expression must be a variable or a field".into() }),
        };
        match local {
            Some(l) if l.constant => {
                Err(SyntaxError { line, msg: format!("Variable '{}' is constant and may not be reassigned", l.name) })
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

    fn func_body(&mut self, name: Rc<str>, method: bool, line: u32, mut attrs: Vec<Rc<str>>, open: Open) -> P<Rc<FuncBody>> {
        let generics = if self.peek() == &Tok::Lt { self.generic_list(false)? } else { Vec::new() };
        if self.native_module && !attrs.iter().any(|a| &**a == "native") {
            attrs.push("native".into());
        }
        let paren = self.here("(");
        self.expect(Tok::LParen, "when parsing function")?;
        self.open_func(false);
        let mut params = Vec::new();
        let mut param_types = Vec::new();
        if method {
            let id = self.new_local("self".into());
            self.activate(id);
            self.pin(id);
            params.push(id);
            param_types.push(TypeAnn::Table);
        }
        let mut vararg = false;
        if self.peek() != &Tok::RParen {
            loop {
                if self.check(&Tok::Dots) {
                    vararg = true;
                    if self.check(&Tok::Colon) {
                        if matches!(self.peek(), Tok::Name(_)) && self.peek_at(1) == &Tok::Dots {
                            self.type_pack()?;
                        } else {
                            self.parse_type()?;
                        }
                    }
                    break;
                }
                let n = self.name("variable name")?;
                param_types.push(if self.check(&Tok::Colon) { self.param_type(&generics)? } else { TypeAnn::Any });
                let id = self.new_local(n);
                self.activate(id);
                self.pin(id);
                params.push(id);
                if !self.check(&Tok::Comma) {
                    break;
                }
            }
        }
        self.fs().vararg = vararg;
        self.expect_match(Tok::RParen, paren)?;
        if params.len() > MAX_PARAMS {
            let msg = format!("Out of registers when trying to allocate {} registers: exceeded limit 255", params.len());
            self.limit.get_or_insert(SyntaxError { line, msg });
        }
        if self.peek() == &Tok::Arrow {
            return self.err("Function return type annotations are written after ':' instead of '->'");
        }
        if self.check(&Tok::Colon) {
            self.return_type()?;
            if self.peek() == &Tok::Comma {
                return self.err("Expected a statement, got ','; did you forget to wrap the list of return types in parentheses?");
            }
        }
        let body = self.block()?;
        self.expect_match(Tok::End, open)?;
        self.loops.pop();
        let fs = self.close_func();
        self.check_registers(&fs);
        self.fs().globals |= fs.globals;
        if self.lua {
            if fs.upvals.len() + usize::from(fs.globals) > MAX_LUA_UPVALUES {
                let msg = format!("too many upvalues (limit is {MAX_LUA_UPVALUES})");
                self.limit.get_or_insert(SyntaxError { line, msg });
            }
        } else if let Some((name, _)) = fs.upvals.get(MAX_UPVALUES) {
            let msg = format!("Out of upvalue registers when trying to allocate {name}: exceeded limit {MAX_UPVALUES}");
            self.limit.get_or_insert(SyntaxError { line, msg });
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
            sets_env: false,
        }))
    }

    // ---- expressions -------------------------------------------------------------------------

    fn exprlist(&mut self) -> P<Vec<Expr>> {
        let mut v = vec![self.expr()?];
        while self.check(&Tok::Comma) {
            if self.peek() == &Tok::RParen {
                return self.err("Expected expression after ',' but got ')' instead");
            }
            v.push(self.expr()?);
        }
        Ok(v)
    }

    pub fn expr(&mut self) -> P<Expr> {
        self.subexpr(0)
    }

    fn subexpr(&mut self, limit: u8) -> P<Expr> {
        let around = self.enter();
        self.deeper("expression")?;
        let line = self.line();
        let unop = match self.peek() {
            Tok::Not => Some(UnOp::Not),
            Tok::Minus => Some(UnOp::Neg),
            Tok::Hash => Some(UnOp::Len),
            Tok::Char(b'!') => return self.err("Unexpected '!'; did you mean 'not'?"),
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
            self.longer("expression")?;
        }
        self.check_confusables(limit)?;
        self.leave(around);
        Ok(left)
    }

    /// Operators of other languages where a binary operator could follow.
    fn check_confusables(&self, limit: u8) -> P<()> {
        let Some(next) = self.toks.get(self.pos + 1) else { return Ok(()) };
        if self.toks[self.pos].end != next.at {
            return Ok(());
        }
        let (found, meant, priority) = match (self.peek(), &next.tok) {
            (Tok::Amp, Tok::Amp) => ("&&", "and", 2),
            (Tok::Pipe, Tok::Pipe) => ("||", "or", 1),
            (Tok::Char(b'!'), Tok::Assign) => ("!=", "~=", 3),
            _ => return Ok(()),
        };
        if priority > limit {
            return self.err(format!("Unexpected '{found}'; did you mean '{meant}'?"));
        }
        Ok(())
    }

    fn as_expr(&mut self) -> P<Expr> {
        let e = self.simple_expr()?;
        if self.peek() == &Tok::DColon && !self.at_label() {
            self.advance();
            self.parse_type()?;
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
            Tok::BadNum => return self.err("Malformed number"),
            Tok::Str(s) | Tok::InterpSimple(s) => {
                self.check_escapes()?;
                self.advance();
                ExprKind::Str(s)
            }
            Tok::InterpBegin(_) => return self.interp(),
            Tok::Broken(Broken::String) => return self.err("Malformed string; did you forget to finish it?"),
            Tok::Broken(Broken::DoubleBrace) => return self.err(DOUBLE_BRACE),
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
                if !self.fs().vararg {
                    return self.err("Cannot use '...' outside of a vararg function");
                }
                self.advance();
                ExprKind::Vararg
            }
            Tok::LBrace => return self.table(),
            Tok::Function => {
                let open = self.here("function");
                self.advance();
                ExprKind::Function(self.func_body("".into(), false, line, Vec::new(), open)?)
            }
            Tok::Attr(_) | Tok::AttrOpen => {
                let attrs = self.attributes()?;
                if self.peek() != &Tok::Function {
                    return self.err_at(line, format!("Expected 'function' declaration after attribute, but got {} instead", self.got()));
                }
                let open = self.here("function");
                self.advance();
                ExprKind::Function(self.func_body("".into(), false, line, attrs, open)?)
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
            self.expect(Tok::Then, "when parsing if then else expression")?;
            self.open_scope();
            let bind = bind.map(|(n, constant)| self.declare_now(n, constant));
            let v = self.expr();
            self.close_scope();
            arms.push((bind, c, v?));
            if self.check(&Tok::Elseif) {
                self.longer("expression")?;
                continue;
            }
            self.expect(Tok::Else, "when parsing if then else expression")?;
            let e = self.expr()?;
            return Ok(Expr { kind: ExprKind::IfElse(arms, Box::new(e)), line });
        }
    }

    fn interp(&mut self) -> P<Expr> {
        const BAD_ESCAPE: &str = "Interpolated string literal contains malformed escape sequence";
        const NO_QUOTE: &str = "Malformed interpolated string; did you forget to add a '`'?";
        let line = self.line();
        let mut parts = Vec::new();
        let mut exprs = Vec::new();
        if self.toks[self.pos].bad {
            return self.err(BAD_ESCAPE);
        }
        if let Tok::InterpBegin(s) = self.advance() {
            parts.push(s);
        }
        loop {
            match self.peek() {
                Tok::InterpMid(_) | Tok::InterpEnd(_) => {
                    return self.err("Malformed interpolated string, expected expression inside '{}'");
                }
                Tok::Broken(Broken::String | Broken::InterpTail) => return self.err(NO_QUOTE),
                _ => exprs.push(self.expr()?),
            }
            match self.peek().clone() {
                Tok::InterpMid(s) | Tok::InterpEnd(s) => {
                    if self.toks[self.pos].bad {
                        return self.err(BAD_ESCAPE);
                    }
                    parts.push(s);
                    if matches!(self.advance(), Tok::InterpEnd(_)) {
                        return Ok(Expr { kind: ExprKind::Interp(parts, exprs), line });
                    }
                }
                Tok::Broken(Broken::InterpTail) => return self.err(NO_QUOTE),
                Tok::Broken(Broken::String) | Tok::Eof => {
                    return self.err("Malformed interpolated string; did you forget to add a '}'?");
                }
                Tok::Broken(Broken::DoubleBrace) => return self.err(DOUBLE_BRACE),
                _ => return self.err(format!("Malformed interpolated string, got {}", self.got())),
            }
        }
    }

    fn primary_expr(&mut self) -> P<Expr> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Name(n) => {
                if let Some(floor) = self.type_floor {
                    if self.names.get(&n).is_some_and(|&(level, _)| level < floor) {
                        return self.err(format!("Type function cannot reference outer local '{n}'"));
                    }
                }
                let n = self.name("expression")?;
                Ok(self.resolve(n, line))
            }
            Tok::LParen => {
                let open = self.here("(");
                self.advance();
                let e = self.expr()?;
                if self.peek() == &Tok::Assign {
                    let msg = self.mismatch(&Tok::RParen, open);
                    return self.err(format!("{msg}; did you mean to use '{{' when defining a table?"));
                }
                self.expect_match(Tok::RParen, open)?;
                Ok(Expr { kind: ExprKind::Paren(Box::new(e)), line })
            }
            _ => self.err_expected("identifier when parsing expression"),
        }
    }

    /// The line that the token at `at` ends on.
    fn last_line_of(&self, at: usize) -> u32 {
        let t = &self.toks[at];
        t.line + self.src[t.at..t.end].iter().filter(|&&b| b == b'\n').count() as u32
    }

    /// Luau takes no `(` on a new line for the arguments of a call.
    fn check_ambiguous_call(&self) -> P<()> {
        if !self.lua && self.peek() == &Tok::LParen && self.last_line_of(self.pos - 1) != self.line() {
            return self.err("Ambiguous syntax: this looks like an argument list for a function call, but could also be a start of new statement; use ';' to separate statements");
        }
        Ok(())
    }

    fn suffixed_expr(&mut self) -> P<Expr> {
        let (first, around) = (self.line(), self.enter());
        let mut e = self.primary_expr()?;
        loop {
            let line = self.line();
            match self.peek().clone() {
                Tok::Dot => {
                    self.advance();
                    let n = self.name("")?;
                    if let Some(r) = self.private_ref(&n, line) {
                        e = Expr { kind: ExprKind::Private(Box::new(e), r), line };
                    } else {
                        e = field(e, &n, line);
                    }
                }
                Tok::LBracket => {
                    let open = self.here("[");
                    self.advance();
                    let k = self.expr()?;
                    self.expect_match(Tok::RBracket, open)?;
                    e = Expr { kind: ExprKind::Index(Box::new(e), Box::new(k)), line };
                }
                Tok::Lt if self.peek_at(1) == &Tok::Lt => self.type_instantiation()?,
                Tok::Colon => {
                    self.advance();
                    let n = self.name("method name")?;
                    if self.peek() == &Tok::Lt && self.peek_at(1) == &Tok::Lt {
                        self.type_instantiation()?;
                    }
                    let private = self.private_ref(&n, line);
                    if !matches!(self.peek(), Tok::LParen | Tok::Str(_) | Tok::LBrace) {
                        return self.err_at(first, if self.toks[self.pos - 1].line == self.line() {
                            format!("Expected '(', '{{' or <string> when parsing function call, got {}", self.got())
                        } else {
                            "Expected function call arguments after '('".into()
                        });
                    }
                    self.check_ambiguous_call()?;
                    let args = self.call_args()?;
                    e = match private {
                        Some(r) => Expr { kind: ExprKind::PrivateMethod(Box::new(e), r, args), line },
                        None => Expr { kind: ExprKind::Method(Box::new(e), n, args), line },
                    };
                }
                Tok::LParen | Tok::Str(_) | Tok::LBrace => {
                    self.check_ambiguous_call()?;
                    let args = self.call_args()?;
                    e = Expr { kind: ExprKind::Call(Box::new(e), args), line };
                }
                _ => {
                    self.leave(around);
                    return Ok(e);
                }
            }
            self.longer("expression")?;
        }
    }

    fn call_args(&mut self) -> P<Vec<Expr>> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Str(s) => {
                self.check_escapes()?;
                self.advance();
                Ok(vec![Expr { kind: ExprKind::Str(s), line }])
            }
            Tok::LBrace => Ok(vec![self.table()?]),
            Tok::LParen => {
                let open = self.here("(");
                self.advance();
                if self.check(&Tok::RParen) {
                    return Ok(Vec::new());
                }
                let v = self.exprlist()?;
                self.expect_match(Tok::RParen, open)?;
                Ok(v)
            }
            _ => self.err_expected("'(', '{' or <string> when parsing function call"),
        }
    }

    fn table(&mut self) -> P<Expr> {
        let open = self.here("{");
        let line = open.line;
        self.expect(Tok::LBrace, "")?;
        let mut fields = Vec::new();
        while self.peek() != &Tok::RBrace {
            if self.peek() == &Tok::LBracket {
                let bracket = self.here("[");
                self.advance();
                let k = self.expr()?;
                self.expect_match(Tok::RBracket, bracket)?;
                self.expect(Tok::Assign, "when parsing table field")?;
                let v = self.expr()?;
                fields.push(TableField::Pair(k, v));
            } else if matches!(self.peek(), Tok::Name(_)) && self.peek_at(1) == &Tok::Assign {
                let kl = self.line();
                let n = self.name("table field")?;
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
                if matches!(self.peek(), Tok::LBracket | Tok::Name(_)) {
                    return self.err("Expected ',' after table constructor element");
                }
                break;
            }
        }
        self.expect_match(Tok::RBrace, open)?;
        Ok(Expr { kind: ExprKind::Table(fields), line })
    }

    // ---- parameter types (upstream `getType`) ------------------------------------------------

    /// A parameter's annotation (after the `:`), classified; `generics` are the function's.
    fn param_type(&mut self, generics: &[Rc<str>]) -> P<TypeAnn> {
        let t = self.parse_type()?;
        Ok(self.classify(t, generics, &mut Vec::new()))
    }

    /// What the names in `t` stand for.
    fn classify(&mut self, t: TypeAnn, generics: &[Rc<str>], seen: &mut Vec<Rc<str>>) -> TypeAnn {
        let n = match t {
            TypeAnn::Host(n) => n,
            TypeAnn::Union(members) => {
                return TypeAnn::Union(members.into_iter().map(|m| self.classify(m, generics, seen)).collect());
            }
            t => return t,
        };
        if let Some(&at) = self.aliases.get(&n) {
            if seen.contains(&n) {
                return TypeAnn::Any;
            }
            seen.push(n);
            let pos = std::mem::replace(&mut self.pos, at);
            let depth = self.depth;
            let alias = (|| {
                let generics = if self.peek() == &Tok::Lt { self.generic_list(true)? } else { Vec::new() };
                self.expect(Tok::Assign, "when parsing type alias")?;
                P::Ok((self.parse_type()?, generics))
            })();
            (self.pos, self.depth) = (pos, depth);
            let t = match alias {
                Ok((t, generics)) => self.classify(t, &generics, seen),
                Err(_) => TypeAnn::Any,
            };
            seen.pop();
            return t;
        }
        if generics.contains(&n) {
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

    // ---- types -------------------------------------------------------------------------------
    //
    // Only what a parameter's annotation needs is kept; a name is a `TypeAnn::Host` until
    // `classify` looks at it.

    fn type_alias(&mut self) -> P<()> {
        if self.peek() == &Tok::Function {
            // `type function name(...) ... end`: a type-level function; its body is parsed in a
            // throwaway scope and dropped.
            let open = self.here("function");
            self.advance();
            let line = self.line();
            let n = self.name("type function name")?;
            let floor = self.type_floor.replace(self.funcs.len());
            let body = self.func_body(n, false, line, Vec::new(), open);
            self.type_floor = floor;
            body?;
            return Ok(());
        }
        self.name("type name")?;
        if self.peek() == &Tok::Lt {
            self.generic_list(true)?;
        }
        self.expect(Tok::Assign, "when parsing type alias")?;
        self.parse_type()?;
        Ok(())
    }

    /// `<T, U..., V = number>` of a function or (with `defaults`) of a type alias.
    fn generic_list(&mut self, defaults: bool) -> P<Vec<Rc<str>>> {
        let open = self.here("<");
        self.expect(Tok::Lt, "")?;
        let mut names = Vec::new();
        let (mut packs, mut defaulted) = (false, false);
        loop {
            names.push(self.name("")?);
            if packs || self.peek() == &Tok::Dots {
                if !self.check(&Tok::Dots) {
                    return self.err("Generic types come before generic type packs");
                }
                packs = true;
                if defaults && self.check(&Tok::Assign) {
                    defaulted = true;
                    if self.pack_follows() {
                        self.type_pack()?;
                    } else {
                        let line = self.line();
                        if matches!(self.simple_type(true)?, SimpleType::Type(_)) {
                            return self.err_at(line, "Expected type pack after '=', got type");
                        }
                    }
                } else if defaulted {
                    return self.err("Expected default type pack after type pack name");
                }
            } else if defaults && (defaulted || self.peek() == &Tok::Assign) {
                defaulted = true;
                if !self.check(&Tok::Assign) {
                    return self.err("Expected default type after type name");
                }
                self.parse_type()?;
            }
            if !self.check(&Tok::Comma) {
                break;
            }
            if self.peek() == &Tok::Gt {
                return self.err("Expected type after ',' but got '>' instead");
            }
        }
        self.expect_match(Tok::Gt, open)?;
        Ok(names)
    }

    fn parse_type(&mut self) -> P<TypeAnn> {
        let first = match self.peek() {
            Tok::Pipe | Tok::Amp => None,
            _ => Some(self.member_type()?),
        };
        self.type_suffix(first)
    }

    fn member_type(&mut self) -> P<TypeAnn> {
        Ok(match self.simple_type(false)? {
            SimpleType::Type(t) => t,
            SimpleType::Pack(t) => t.unwrap_or(TypeAnn::Any),
        })
    }

    /// The `|`, `&` and `?` that follow the first member of a type.
    fn type_suffix(&mut self, first: Option<TypeAnn>) -> P<TypeAnn> {
        let mut members: Vec<TypeAnn> = first.into_iter().collect();
        let (mut union, mut intersection) = (false, false);
        loop {
            match self.peek() {
                Tok::Pipe => {
                    self.advance();
                    members.push(self.member_type()?);
                    union = true;
                }
                Tok::Question => {
                    self.advance();
                    if members.last() != Some(&TypeAnn::Nil) {
                        members.push(TypeAnn::Nil);
                    }
                    union = true;
                }
                Tok::Amp => {
                    self.advance();
                    members.push(self.member_type()?);
                    intersection = true;
                }
                Tok::Dots => return self.err("Unexpected '...' after type annotation"),
                _ => break,
            }
            if members.len() > MAX_MEMBERS {
                return self.err("Exceeded allowed type length; simplify your type annotation to make the code compile");
            }
            if union && intersection {
                return self.err("Mixing union and intersection types is not allowed; consider wrapping in parentheses.");
            }
        }
        Ok(if intersection {
            TypeAnn::Any
        } else if members.len() == 1 {
            members.pop().unwrap_or(TypeAnn::Any)
        } else {
            TypeAnn::Union(members)
        })
    }

    /// A type that is no union or intersection; `pack`: a parenthesized type pack may stand here.
    fn simple_type(&mut self, pack: bool) -> P<SimpleType> {
        let around = self.enter();
        self.deeper(TYPE)?;
        let t = self.simple_type_here(pack)?;
        self.leave(around);
        Ok(t)
    }

    fn simple_type_here(&mut self, pack: bool) -> P<SimpleType> {
        let t = match self.peek().clone() {
            Tok::Nil => {
                self.advance();
                TypeAnn::Nil
            }
            Tok::True | Tok::False => {
                self.advance();
                TypeAnn::Boolean
            }
            Tok::Str(_) => {
                self.check_escapes()?;
                self.advance();
                TypeAnn::String
            }
            Tok::InterpSimple(_) | Tok::InterpBegin(_) => {
                let line = self.line();
                self.simple_expr()?;
                return self.err_at(line, "Interpolated string literals cannot be used as types");
            }
            Tok::Broken(Broken::String) => return self.err("Malformed string; did you forget to finish it?"),
            Tok::Name(n) => {
                self.advance();
                let mut known = false;
                if self.check(&Tok::Dot) {
                    self.name("field name")?;
                    known = true;
                } else if self.peek() == &Tok::Dots {
                    return self.err("Unexpected '...' after type name; type pack is not allowed in this context");
                } else if &*n == "typeof" {
                    let open = self.here("(");
                    self.expect(Tok::LParen, "when parsing typeof type")?;
                    self.expr()?;
                    self.expect_match(Tok::RParen, open)?;
                    return Ok(SimpleType::Type(TypeAnn::Any));
                }
                if self.peek() == &Tok::Lt {
                    self.type_params()?;
                }
                if known { TypeAnn::Any } else { TypeAnn::Host(n) }
            }
            Tok::LBrace => {
                self.table_type()?;
                TypeAnn::Table
            }
            Tok::LParen | Tok::Lt => return self.function_type(pack),
            Tok::Function => {
                return self.err("Using 'function' as a type annotation is not supported, consider replacing with a function type annotation e.g. '(...any) -> ...any'");
            }
            Tok::Attr(_) | Tok::AttrOpen => return self.err("attributes are not allowed in declaration context"),
            // The type is missing where the token before it ends.
            _ => return self.err_at(self.toks[self.pos.saturating_sub(1)].line, format!("Expected type, got {}", self.got())),
        };
        Ok(SimpleType::Type(t))
    }

    fn pack_follows(&self) -> bool {
        self.peek() == &Tok::Dots || (matches!(self.peek(), Tok::Name(_)) && self.peek_at(1) == &Tok::Dots)
    }

    /// `...T` or `T...`.
    fn type_pack(&mut self) -> P<()> {
        if self.check(&Tok::Dots) {
            self.parse_type()?;
        } else {
            self.advance();
            self.advance();
        }
        Ok(())
    }

    /// The types between the parentheses of a function type or a return type: how many there are,
    /// the last of them, whether a pack ends them and whether any is named.
    fn type_list(&mut self) -> P<(usize, Option<TypeAnn>, bool, bool)> {
        let (mut count, mut last, mut tail, mut named) = (0, None, false, false);
        while self.peek() != &Tok::RParen {
            if self.pack_follows() {
                self.type_pack()?;
                tail = true;
                break;
            }
            if matches!(self.peek(), Tok::Name(_)) && self.peek_at(1) == &Tok::Colon {
                self.advance();
                self.advance();
                named = true;
            }
            last = Some(self.parse_type()?);
            count += 1;
            if !self.check(&Tok::Comma) {
                break;
            }
            if self.peek() == &Tok::RParen {
                return self.err("Expected type after ',' but got ')' instead");
            }
        }
        Ok((count, last, tail, named))
    }

    /// `<G>(A, b: B, ...C) -> R`, a parenthesized type or a type pack.
    fn function_type(&mut self, pack: bool) -> P<SimpleType> {
        self.deeper(TYPE)?;
        let first = self.line();
        let generic = self.peek() == &Tok::Lt;
        if generic {
            self.generic_list(false)?;
        }
        let open = self.here("(");
        self.expect(Tok::LParen, "when parsing function parameters")?;
        let (count, last, tail, named) = self.type_list()?;
        self.expect_match(Tok::RParen, open)?;
        if !generic && self.peek() != &Tok::Arrow {
            let single = last.filter(|_| count == 1 && !tail);
            if self.peek() != &Tok::Colon {
                if pack {
                    return Ok(SimpleType::Pack(single));
                }
                if let Some(t) = single.filter(|_| !named) {
                    return Ok(SimpleType::Type(t));
                }
            }
        }
        self.deeper(TYPE)?;
        if self.peek() == &Tok::Colon {
            return self.err("Return types in function type annotations are written after '->' instead of ':'");
        }
        if self.peek() != &Tok::Arrow && !generic && count == 0 {
            return self.err_at(first, "Expected '->' after '()' when parsing function type; did you mean 'nil'?");
        }
        self.expect(Tok::Arrow, "when parsing function type")?;
        self.return_type()?;
        Ok(SimpleType::Type(TypeAnn::Function))
    }

    /// What follows the `->` of a function type or the `:` of a function.
    fn return_type(&mut self) -> P<()> {
        let around = self.enter();
        self.deeper(TYPE)?;
        self.return_type_here()?;
        self.leave(around);
        Ok(())
    }

    fn return_type_here(&mut self) -> P<()> {
        if self.peek() != &Tok::LParen {
            if self.pack_follows() {
                return self.type_pack();
            }
            self.parse_type()?;
            return Ok(());
        }
        let open = self.here("(");
        self.advance();
        let (count, last, tail, named) = self.type_list()?;
        self.expect_match(Tok::RParen, open)?;
        if self.peek() != &Tok::Arrow && !named {
            if count == 1 && !tail {
                self.type_suffix(last)?;
            }
            return Ok(());
        }
        self.deeper(TYPE)?;
        self.expect(Tok::Arrow, "when parsing function type")?;
        self.return_type()?;
        self.type_suffix(Some(TypeAnn::Function))?;
        Ok(())
    }

    /// `<T, U..., (A, B), ...C>` after the name of a type.
    fn type_params(&mut self) -> P<()> {
        let open = self.here("<");
        self.expect(Tok::Lt, "")?;
        let mut first = true;
        loop {
            if self.pack_follows() {
                self.type_pack()?;
            } else if self.peek() == &Tok::LParen {
                match self.simple_type(true)? {
                    SimpleType::Type(t) => {
                        self.type_suffix(Some(t))?;
                    }
                    SimpleType::Pack(Some(t)) if matches!(self.peek(), Tok::Pipe | Tok::Amp | Tok::Question) => {
                        self.type_suffix(Some(t))?;
                    }
                    SimpleType::Pack(_) => {}
                }
            } else if self.peek() == &Tok::Gt && first {
                break;
            } else {
                self.parse_type()?;
            }
            first = false;
            if !self.check(&Tok::Comma) {
                break;
            }
        }
        self.expect_match(Tok::Gt, open)
    }

    /// `<<T, U...>>` of an explicit type instantiation; it has no effect at run time.
    fn type_instantiation(&mut self) -> P<()> {
        let open = self.here("<");
        self.advance();
        self.type_params()?;
        self.expect_match(Tok::Gt, open)
    }

    fn table_type(&mut self) -> P<()> {
        self.deeper(TYPE)?;
        let open = self.here("{");
        self.expect(Tok::LBrace, "")?;
        let (mut indexer, mut property) = (false, false);
        while self.peek() != &Tok::RBrace {
            if (self.is_name("read") || self.is_name("write")) && self.peek_at(1) != &Tok::Colon {
                self.advance();
            }
            if self.peek() == &Tok::LBracket {
                let bracket = self.here("[");
                self.advance();
                if matches!(self.peek(), Tok::Str(_)) && self.peek_at(1) == &Tok::RBracket {
                    self.check_escapes()?;
                    self.advance();
                    self.advance();
                    property = true;
                } else {
                    if indexer {
                        return self.err("Cannot have more than one table indexer");
                    }
                    self.parse_type()?;
                    self.expect_match(Tok::RBracket, bracket)?;
                    indexer = true;
                }
                self.expect(Tok::Colon, "when parsing table field")?;
                self.parse_type()?;
            } else if !indexer && !property && !(matches!(self.peek(), Tok::Name(_)) && self.peek_at(1) == &Tok::Colon) {
                // `{T}`: an array type.
                self.parse_type()?;
                break;
            } else {
                self.name("table field")?;
                self.expect(Tok::Colon, "when parsing table field")?;
                self.parse_type()?;
                property = true;
            }
            if !self.check(&Tok::Comma) && !self.check(&Tok::Semi) {
                break;
            }
        }
        self.expect_match(Tok::RBrace, open)
    }
}

const DOUBLE_BRACE: &str = "Double braces are not permitted within interpolated strings; did you mean '\\{'?";

/// Whether `e` may be an argument of an attribute.
fn is_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Nil | ExprKind::True | ExprKind::False | ExprKind::Num(_) | ExprKind::Str(_) => true,
        ExprKind::Table(fields) => fields.iter().all(|f| match f {
            TableField::Item(v) => is_literal(v),
            TableField::Pair(k, v) => is_literal(k) && is_literal(v),
        }),
        _ => false,
    }
}

/// What is wrong with the arguments of `@deprecated`.
fn deprecated_error(args: &[Expr]) -> Option<String> {
    let table = match args {
        [] => return None,
        [Expr { kind: ExprKind::Table(fields), .. }] => fields,
        [_] => return Some("Unknown argument type for @deprecated".into()),
        _ => return Some("@deprecated can be parametrized only by 1 argument".into()),
    };
    for f in table {
        let TableField::Pair(Expr { kind: ExprKind::Str(key), .. }, value) = f else {
            return Some("Only constants keys 'use' and 'reason' are allowed for @deprecated attribute".into());
        };
        let key = String::from_utf8_lossy(key);
        if key != "use" && key != "reason" {
            return Some(format!("Unknown argument '{key}' for @deprecated. Only string constants for 'use' and 'reason' are allowed"));
        }
        if !matches!(value.kind, ExprKind::Str(_)) {
            return Some(format!("Only constant string allowed as value for '{key}'"));
        }
    }
    None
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
