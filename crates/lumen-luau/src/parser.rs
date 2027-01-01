//! Recursive-descent parser for Luau. Resolves names to locals / upvalues / globals while it
//! parses and skips type annotations, type aliases and type functions.

use lumen_common::scan::{push_node, TokenStream};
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
    /// Positions in the parser's scope and register stacks when this function began.
    scope: usize,
    first_register: usize,
    /// Hidden locals of Lua's `for` loops, which have no entries on the binding stack.
    hidden: usize,
    /// Loop nesting starts over in each function.
    loops: u32,
    vararg: bool,
    /// The function or one inside it has a global name, which in Lua is a use of its `_ENV` upvalue.
    globals: bool,
}

impl FuncState {
    /// Small closures can search their upvalues directly. Build the index
    /// once the list grows, keeping the original order of first capture.
    fn capture(&mut self, source: UpvalSource, name: &Rc<str>) -> u32 {
        let next = self.upvals.len() as u32;
        if self.captures.is_empty() {
            if let Some(i) = self.upvals.iter().position(|&(_, src)| src == source) {
                return i as u32;
            }
            if self.upvals.len() == 4 {
                self.captures.extend(self.upvals.iter().enumerate().map(|(i, &(_, src))| (src, i as u32)));
            }
        }
        if !self.captures.is_empty() {
            let index = *self.captures.entry(source).or_insert(next);
            if index != next {
                return index;
            }
        }
        self.upvals.push((name.clone(), source));
        next
    }
}

#[derive(Default)]
struct Scope {
    /// Position of this scope's first binding in [`Parser::active`].
    first: usize,
    /// Locals used by the current statement, linked through their registers.
    referred: Option<LocalId>,
    /// Allocate jump tables only in blocks with a label or a pending goto.
    jumps: Option<Box<Jumps>>,
}

/// Index in [`Parser::funcs`] and local in that function. Function nesting
/// is bounded by the parser's depth limit, even with an enclosing `_ENV`.
type Visible = (u32, LocalId);

/// One-byte identifiers in Lua and Luau all lie in the ASCII interval
/// from A through z (including underscore). They can be indexed directly
/// without hashing or owning a reference to their spelling in every scope.
const LETTERS: usize = (b'z' - b'A' + 1) as usize;

struct Bindings {
    letters: [Option<Visible>; LETTERS],
    other: FastMap<Rc<str>, Visible>,
}

impl Bindings {
    #[inline]
    fn letter(name: &str) -> Option<usize> {
        let &[c] = name.as_bytes() else { return None };
        let slot = c.wrapping_sub(b'A') as usize;
        (slot < LETTERS).then_some(slot)
    }

    #[inline]
    fn get(&self, name: &str) -> Option<(usize, LocalId)> {
        let (level, id) = match Self::letter(name) {
            Some(i) => self.letters[i],
            None => self.other.get(name).copied(),
        }?;
        Some((level as usize, id))
    }

    fn set(&mut self, name: &Rc<str>, visible: Option<Visible>) -> Option<Visible> {
        if let Some(i) = Self::letter(name) {
            return std::mem::replace(&mut self.letters[i], visible);
        }
        match visible {
            Some(local) => self.other.insert(name.clone(), local),
            None => self.other.remove(name),
        }
    }
}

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
    /// In use until its scope ends.
    pinned: bool,
    start: usize,
    last_use: LastUse,
    scope_end: usize,
}

/// When the current statement uses a local, its previous end is obsolete.
/// Use that slot to link the pending locals of its declaring scope instead.
#[derive(Clone, Copy)]
enum LastUse {
    End(usize),
    Pending(Option<LocalId>),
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

/// A label or a `goto`, with the height of the active-local stack at it.
struct Place {
    name: Rc<str>,
    line: u32,
    locals: usize,
}

struct Parser<'a> {
    src: &'a [u8],
    toks: &'a [Token],
    pos: usize,
    /// The functions being parsed, outermost first. The main one is at [`Parser::main`].
    funcs: Vec<FuncState>,
    main: usize,
    /// Scope and register storage is shared across sibling blocks and functions.
    scopes: Vec<Scope>,
    /// Local IDs in activation order. Each scope owns one consecutive range.
    active: Vec<LocalId>,
    /// Register lifetimes by function and local ID, including expired locals.
    registers: Vec<Register>,
    /// The local that each name stands for at the cursor.
    names: Bindings,
    /// A local named `_ENV` was declared, so names that are no variables may be its fields.
    env_declared: bool,
    /// The chunk assigns `_ENV` where no variable has that name.
    env_assigned: bool,
    /// The chunk names the global `setfenv`.
    sets_env: bool,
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
    aliases: std::cell::OnceCell<HashMap<Rc<str>, usize>>,
    lua: bool,
    /// The names that some `goto` of the chunk has, once asked for.
    goto_targets: std::cell::OnceCell<std::collections::HashSet<Rc<str>>>,
    /// The opener of the last `end` / `until` whose indentation does not match.
    suspect: Open,
    /// Only valid for this synchronous parse of the chunk.
    stack_low: usize,
    depth: Depth,
    /// The first limit that is exceeded, reported when the chunk has no syntax error.
    limit: Option<SyntaxError>,
    /// The main chunk has a `return`.
    returns: bool,
    /// Inside a type function: the functions below this index are out of its reach.
    type_floor: Option<usize>,
    #[cfg(feature = "incremental")]
    index: Option<crate::incremental::Index>,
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
    let toks = tokenize(src, lua);
    let native = header_hotcomment(src, "native");
    {
        let mut p = Parser::new(src, &toks, native, lua);
        let main = p.chunk(chunk_name)?;
        if !p.env_assigned {
            return Ok(main);
        }
    }
    // Release the first tree and its parser stacks before resolving again.
    with_environment(src, &toks, native, lua).chunk(chunk_name)
}

fn with_environment<'a>(src: &'a [u8], toks: &'a [Token], native: bool, lua: bool) -> Parser<'a> {
    let mut p = Parser::new(src, toks, native, lua);
    p.open_func(false);
    let env = p.new_local(ENV.into());
    p.activate(env);
    p.main = 1;
    p
}

/// Run the ordinary chunk parser, optionally in the lexical scope at a declaration.
#[cfg(feature = "incremental")]
pub(crate) fn indexed(
    src: &str,
    lua: bool,
    prefix: Option<(&Rc<crate::incremental::Scope>, usize)>,
) -> P<crate::incremental::Index> {
    let src = src.as_bytes();
    let toks = tokenize(src, lua);
    let native = prefix.map_or_else(|| header_hotcomment(src, "native"), |(scope, _)| scope.native);
    let mut p = Parser::new(src, &toks, native, lua);
    p.index = Some(Default::default());
    p.open_func(true);
    if let Some((scope, before)) = prefix {
        for binding in &scope.bindings[..before] {
            // Reserve even expired slots so captured LocalIds are unchanged.
            let id = p.new_local(binding.name.clone());
            p.fs().locals[id as usize].constant = binding.constant;
            if binding.visible {
                p.activate(id);
            }
        }
    }
    let root = p.chunk_body("")?;
    if p.env_assigned {
        // A second pass changes global resolution throughout this chunk.
        if prefix.is_some() {
            return Ok(Default::default());
        }
        drop(root);
        drop(p);
        let mut full = with_environment(src, &toks, native, lua);
        full.index = Some(Default::default());
        full.chunk("")?;
        return Ok(full.index.take().expect("recording declarations"));
    }
    let mut index = p.index.take().expect("recording declarations");
    // A changed capture can affect the outer register limit. Aliases and
    // goto targets are consulted even before their declaration in the file.
    // A bare CR can end a lexer comment before the hot-comment scan
    // stops at LF. Such a header can depend on the first function body.
    let header = &src[..toks[0].at];
    if root.locals.len() <= MAX_LOCALS && !root.sets_env
        && !header.iter().enumerate().any(|(i, &c)| c == b'\r' && src.get(i + 1) != Some(&b'\n'))
        && !toks.iter().any(|t| matches!(&t.tok, Tok::Name(n) if &**n == "goto"))
        && p.aliases.get_or_init(|| type_aliases(&toks)).is_empty()
    {
        index.scope(native, lua, &root.locals, prefix.map(|(scope, _)| scope));
    }
    Ok(index)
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
fn field(on: Expr, name: Rc<str>, line: u32) -> Expr {
    let key = Expr { kind: ExprKind::Str(name.into()), line };
    Expr { kind: ExprKind::Index(Box::new(on), Box::new(key)), line }
}

impl<'a> Parser<'a> {
    fn new(src: &'a [u8], toks: &'a [Token], native_module: bool, lua: bool) -> Self {
        Parser {
            src,
            suspect: Open { name: "", line: 1, col: 0 },
            stack_low: lumen_common::stack::lowest(),
            depth: Depth::default(),
            limit: None,
            returns: false,
            type_floor: None,
            #[cfg(feature = "incremental")]
            index: None,
            aliases: std::cell::OnceCell::new(),
            toks,
            pos: 0,
            funcs: Vec::new(),
            main: 0,
            scopes: Vec::new(),
            active: Vec::new(),
            registers: Vec::new(),
            names: Bindings { letters: [None; LETTERS], other: FastMap::default() },
            env_declared: false,
            env_assigned: false,
            sets_env: false,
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
        self.chunk_body(name)
    }

    fn chunk_body(&mut self, name: &str) -> P<Rc<FuncBody>> {
        let body = self.block()?;
        if self.peek() != &Tok::Eof {
            return self.err_expected("<eof>");
        }
        #[cfg(feature = "incremental")]
        if let Some(index) = &mut self.index {
            let first = self.scopes[self.funcs[self.main].scope].first;
            // Only the second pass with an enclosing `_ENV` has a prefix.
            if first != 0 {
                self.active.drain(..first);
            }
            index.visible = std::mem::take(&mut self.active);
        }
        // The chunk has no following statement that can see restored names.
        let fs = self.finish_func();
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

    fn peek(&self) -> &'a Tok {
        &self.toks[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks.ahead(self.pos, n).tok
    }

    fn line(&self) -> u32 {
        self.toks[self.pos].line
    }

    fn advance(&mut self) -> &Tok {
        &self.toks.advance_token(&mut self.pos).tok
    }

    #[inline]
    fn at(&self, t: &Tok) -> bool {
        match t {
            Tok::Name(_) | Tok::Num(_) | Tok::Char(_) | Tok::Broken(_) | Tok::Str(_) | Tok::Attr(_)
            | Tok::InterpBegin(_) | Tok::InterpMid(_) | Tok::InterpEnd(_) | Tok::InterpSimple(_) => self.peek() == t,
            _ => std::mem::discriminant(self.peek()) == std::mem::discriminant(t),
        }
    }

    #[inline]
    fn check(&mut self, t: &Tok) -> bool {
        if self.at(t) {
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
        let room = lumen_common::stack::headroom_above(self.stack_low).unwrap_or(0);
        if room < self.depth.reach as usize * TREE_LEVEL || !self.lua && self.depth.all as usize > MAX_DEPTH {
            return self.err(too_deep(what));
        }
        Ok(())
    }

    /// Counts a construct inside another one.
    #[inline]
    fn deeper(&mut self, what: &str) -> P<()> {
        self.depth.levels += 1;
        if self.lua && self.depth.levels > MAX_LUA_LEVELS {
            return self.err(format!("too many C levels (limit is {MAX_LUA_LEVELS})"));
        }
        self.longer(what)
    }

    /// How the token at the cursor reads in a message.
    fn got(&self) -> String {
        self.toks[self.pos].describe(self.src)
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
        if self.at(&t) {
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
        self.name_ref(what).cloned()
    }

    /// Local and upvalue accesses keep only an index. Borrow the spelling
    /// until resolution decides whether the tree actually needs to own it.
    fn name_ref(&mut self, what: &str) -> P<&'a Rc<str>> {
        match self.peek() {
            Tok::Name(n) if !(self.lua && &**n == "goto") => {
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
            scope: self.scopes.len(),
            first_register: self.registers.len(),
            hidden: 0,
            loops: 0,
            vararg,
            globals: false,
        });
        self.open_scope();
    }

    fn fs(&mut self) -> &mut FuncState {
        self.funcs.last_mut().unwrap_or_else(|| unreachable!())
    }

    fn register(&mut self, id: LocalId) -> &mut Register {
        let first = self.fs().first_register;
        &mut self.registers[first + id as usize]
    }

    /// Creates a local (not yet in scope).
    fn new_local(&mut self, name: Rc<str>) -> LocalId {
        // `setfenv` assigns the `_ENV` of the function it is given.
        let assigned = &*name == ENV;
        self.env_declared |= assigned;
        let single = self.funcs.len() - 1 == self.main && self.funcs[self.main].loops == 0;
        let line = self.line();
        let fs = self.fs();
        let id = fs.locals.len() as LocalId;
        fs.locals.push(LocalInfo { name, captured: false, assigned, written: assigned, single, fixed: false, constant: false });
        self.registers.push(Register {
            line,
            scope: 0,
            hides: None,
            statement: id,
            values: 0,
            constant_value: false,
            pinned: false,
            start: 0,
            last_use: LastUse::End(0),
            scope_end: usize::MAX,
        });
        id
    }

    fn activate(&mut self, id: LocalId) {
        let (pos, level) = (self.pos, self.funcs.len() - 1);
        let fs = &self.funcs[level];
        let name = &fs.locals[id as usize].name;
        let register = &mut self.registers[fs.first_register + id as usize];
        (register.start, register.last_use) = (pos, LastUse::End(pos));
        register.scope = self.scopes.len() - 1;
        register.hides = self.names.set(name, Some((level as u32, id)));
        self.active.push(id);
        if self.lua {
            self.check_locals();
        }
    }

    /// Lua limits the locals in scope, whether they are used or not.
    fn check_locals(&mut self) {
        let fs = self.funcs.last().unwrap_or_else(|| unreachable!());
        let count = self.active.len() - self.scopes[fs.scope].first + fs.hidden;
        if count > MAX_LOCALS && self.limit.is_none() {
            let msg = format!("too many local variables (limit is {MAX_LOCALS})");
            self.limit = Some(SyntaxError { line: self.line(), msg });
        }
    }

    /// Keeps the local in use until its scope ends.
    fn pin(&mut self, id: LocalId) {
        self.register(id).pinned = true;
    }

    /// Notes which locals of the innermost block the statement that ends here refers to.
    fn end_statement(&mut self) {
        let mut pending = self.scopes.last_mut().and_then(|scope| scope.referred.take());
        while let Some(id) = pending {
            let pos = self.pos;
            let last = &mut self.register(id).last_use;
            let LastUse::Pending(next) = *last else { unreachable!() };
            *last = LastUse::End(pos);
            pending = next;
        }
    }

    fn refer(&mut self, id: LocalId) {
        // Lua counts all active locals. Pinned locals already live to the end of their scope.
        if self.lua {
            return;
        }
        let first = self.fs().first_register;
        let register = &mut self.registers[first + id as usize];
        if !register.pinned && matches!(register.last_use, LastUse::End(_)) {
            let scope = &mut self.scopes[register.scope];
            register.last_use = LastUse::Pending(scope.referred.replace(id));
        }
    }

    fn open_scope(&mut self) {
        self.scopes.push(Scope { first: self.active.len(), ..Scope::default() });
    }

    /// Restore the previous bindings in reverse activation order, including
    /// multiple declarations of the same name within a single block.
    fn close_scope(&mut self) {
        let fs = self.funcs.last().unwrap_or_else(|| unreachable!());
        let scope = self.scopes.pop().unwrap_or_else(|| unreachable!());
        // The function's own scope lasts for its entire register history.
        let end = if self.scopes.len() == fs.scope { usize::MAX } else { self.pos };
        for id in self.active.drain(scope.first..).rev() {
            let register = &mut self.registers[fs.first_register + id as usize];
            register.scope_end = end;
            self.names.set(&fs.locals[id as usize].name, register.hides);
        }
    }

    /// Check the full register history before reusing its storage for a sibling.
    fn finish_func(&mut self) -> FuncState {
        let fs = self.funcs.pop().unwrap_or_else(|| unreachable!());
        self.check_registers(&fs);
        self.registers.truncate(fs.first_register);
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
        let registers = &self.registers[fs.first_register..];
        // Where the locals that are in use end, and where the registers that locals have are free again.
        let (mut ends, mut taken): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
        let mut first = 0;
        while first < fs.locals.len() {
            let statement = &registers[first];
            let count = registers[first..].iter().take_while(|r| r.statement == statement.statement).count();
            let group = first..first + count;
            first += count;
            let constant = |i: usize| registers[i].constant_value && !fs.locals[i].assigned;
            if statement.values <= count && group.clone().all(constant) {
                continue;
            }
            taken.retain(|&end| end >= statement.start);
            let error = if count > MAX_PARAMS || count > 1 && taken.len() + count > MAX_PARAMS {
                Some(format!("Out of registers when trying to allocate {count} registers: exceeded limit 255"))
            } else if count == MAX_PARAMS && statement.values == 1 {
                Some("Exceeded result count limit; simplify the code to compile".into())
            } else {
                None
            };
            if let Some(msg) = error {
                self.limit.get_or_insert(SyntaxError { line: statement.line, msg });
                return;
            }
            for i in group {
                let (register, local) = (&registers[i], &fs.locals[i]);
                ends.retain(|&end| end >= register.start);
                let end = match register.last_use {
                    LastUse::End(pos) if !register.pinned && !local.captured => pos,
                    // Pending uses after a block's last statement include the condition of `repeat`.
                    _ => register.scope_end,
                };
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
            _ if lumen_common::stack::headroom_above(self.stack_low).is_none() => false,
            ExprKind::Nil | ExprKind::True | ExprKind::False | ExprKind::Num(_) | ExprKind::Str(_) => true,
            ExprKind::Paren(e) | ExprKind::Un(_, e) => self.constant_value(e),
            ExprKind::Bin(_, a, b) => self.constant_value(a) && self.constant_value(b),
            ExprKind::Local(id) => {
                let fs = &self.funcs[self.funcs.len() - 1];
                self.registers[fs.first_register + *id as usize].constant_value && !fs.locals[*id as usize].assigned
            }
            ExprKind::Upval(_) => true,
            ExprKind::IfElse(arms, other) => {
                self.constant_value(other)
                    && arms.iter().all(|(_, c, v)| self.constant_value(c) && self.constant_value(v))
            }
            _ => false,
        }
    }

    /// Resolve directly in the current function or thread a capture
    /// through each enclosing function, sharing the declaration's spelling.
    fn variable(&mut self, name: &str) -> Option<ExprKind> {
        let (level, id) = self.names.get(name)?;
        if level + 1 == self.funcs.len() {
            self.refer(id);
            return Some(ExprKind::Local(id));
        }
        let (outer, inner) = self.funcs.split_at_mut(level + 1);
        let local = &mut outer[level].locals[id as usize];
        local.captured = true;
        let mut src = UpvalSource::Local(id);
        for fs in inner {
            src = UpvalSource::Upval(fs.capture(src, &local.name));
        }
        let UpvalSource::Upval(index) = src else { unreachable!() };
        Some(ExprKind::Upval(index))
    }

    /// What `name` stands for at `line`: a variable, or a field of the environment.
    fn resolve(&mut self, name: &Rc<str>, line: u32) -> Expr {
        if let Some(kind) = self.variable(name) {
            return Expr { kind, line };
        }
        if &**name == ENV {
            return Expr { kind: ExprKind::Environment, line };
        }
        match self.env_declared.then(|| self.variable(ENV)).flatten() {
            Some(kind) => field(Expr { kind, line }, name.clone(), line),
            None => {
                self.fs().globals = true;
                self.sets_env |= &**name == "setfenv";
                Expr { kind: ExprKind::Global(name.clone()), line }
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
        let outside = self.active.len();
        while !self.block_follow() {
            if self.lua && self.check(&Tok::Semi) {
                continue;
            }
            let around = self.enter();
            self.deeper("block")?;
            #[cfg(feature = "incremental")]
            let start = (self.pos, self.funcs[self.main].locals.len());
            let statement = self.statement()?;
            self.leave(around);
            self.end_statement();
            let Some(s) = statement else {
                self.check(&Tok::Semi);
                continue;
            };
            #[cfg(feature = "incremental")]
            if let Some(index) = &mut self.index {
                let root = &self.funcs[self.main];
                if self.funcs.len() == self.main + 1 && self.scopes.len() == root.scope + 1 {
                    index.record(self.src, &self.toks[start.0..self.pos], &s, start.1, root.locals.len());
                }
            }
            // Lua takes statements after `break`.
            let last = matches!(s, Stat::Return { .. } | Stat::Continue(_))
                || (!self.lua && matches!(s, Stat::Break(_)));
            self.check(&Tok::Semi);
            let single = stats.is_empty() && (last || self.block_follow());
            push_node(&mut stats, s, single);
            if last {
                break;
            }
        }
        // At a label that ends the block its locals are out of scope already, except in a loop
        // whose condition still sees them.
        if self.peek() != &Tok::Until {
            let last = stats.iter().rev().take_while(|s| matches!(s, Stat::Label(..))).count();
            if last != 0 {
                self.jumps().labels.iter_mut().rev().take(last).for_each(|label| label.locals = outside);
            }
        }
        self.close_jumps()?;
        Ok(Block { stats })
    }

    /// The jumps of the block being parsed.
    fn jumps(&mut self) -> &mut Jumps {
        self.scopes.last_mut().unwrap_or_else(|| unreachable!()).jumps.get_or_insert_with(Default::default)
    }

    /// The end of a block: its `goto`s meet its labels, and the others go on to the block around it.
    fn close_jumps(&mut self) -> P<()> {
        let scope = self.scopes.len() - 1;
        let Some(jumps) = self.scopes[scope].jumps.take() else { return Ok(()) };
        let Jumps { labels, places, gotos } = *jumps;
        let fs = self.funcs.last().unwrap_or_else(|| unreachable!());
        for goto in gotos {
            let Place { name, line, locals: from } = goto;
            if let Some(label) = places.get(&name).map(|&at| &labels[at]) {
                // The hidden local of a class has a name no source can have.
                let skipped = self.active.get(from..label.locals).unwrap_or_default().iter()
                    .map(|&id| &fs.locals[id as usize].name)
                    .find(|name| !name.starts_with('('));
                if let Some(local) = skipped {
                    return Err(SyntaxError { line, msg: format!("<goto {name}> jumps into the scope of local '{local}'") });
                }
            } else if scope > fs.scope {
                // At entry to this block the parent had exactly these bindings.
                let locals = self.scopes[scope].first;
                let outer = &mut self.scopes[scope - 1].jumps;
                outer.get_or_insert_with(Default::default).gotos.push(Place { name, line, locals });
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
        let locals = self.active.len();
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
        let locals = self.active.len();
        self.jumps().gotos.push(Place { name: name.clone(), line, locals });
        Ok(Stat::Goto(name, line))
    }

    /// A block in its own scope.
    fn scoped_block(&mut self) -> P<Block> {
        self.open_scope();
        let b = self.block()?;
        self.close_scope();
        Ok(b)
    }

    /// A variable of a `for` loop, which every turn has its own of.
    fn loop_local(&mut self, name: Rc<str>) -> LocalId {
        let id = self.new_local(name);
        self.fs().locals[id as usize].single = false;
        id
    }

    fn loop_body(&mut self) -> P<Block> {
        self.fs().loops += 1;
        let b = self.block()?;
        self.fs().loops -= 1;
        Ok(b)
    }

    fn statement(&mut self) -> P<Option<Stat>> {
        let line = self.line();
        let s = match self.peek() {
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
            Tok::Name(n) if &**n == "class" && matches!(self.peek_at(1), Tok::Name(_)) => {
                self.advance();
                self.class_stat(line, None, false)?
            }
            Tok::Name(n) if &**n == "open" && matches!(self.peek_at(1), Tok::Name(c) if &**c == "class") => {
                self.advance();
                self.advance();
                self.class_stat(line, None, true)?
            }
            Tok::Attr(_) | Tok::AttrOpen => self.attributed_stat(line)?,
            Tok::Break => {
                self.advance();
                if self.fs().loops == 0 {
                    return Err(SyntaxError { line, msg: "break statement must be inside a loop".into() });
                }
                Stat::Break(line)
            }
            Tok::Name(n) if &**n == "goto" && (self.lua || matches!(self.peek_at(1), Tok::Name(_))) => {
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
            match self.peek() {
                Tok::Attr(a) => {
                    self.check_attr(a, &out)?;
                    out.push(a.clone());
                    self.advance();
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
        let block = self.block()?;
        self.close_scope();
        Ok((IfArm { bind, cond, block }, open))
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

    fn open_for_scope(&mut self) {
        if self.lua {
            self.fs().hidden += LUA_FOR_LOCALS;
            self.check_locals();
        }
        self.open_scope();
    }

    fn for_body(&mut self, open: Open) -> P<Block> {
        let body = self.loop_body()?;
        self.close_scope();
        if self.lua {
            self.fs().hidden -= LUA_FOR_LOCALS;
        }
        self.expect_match(Tok::End, open)?;
        Ok(body)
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
            self.open_for_scope();
            let var = self.loop_local(first);
            self.activate(var);
            self.pin(var);
            let body = self.for_body(open)?;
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
        self.open_for_scope();
        let vars: Vec<LocalId> = names.into_iter().map(|n| self.loop_local(n)).collect();
        for &v in &vars {
            self.activate(v);
            self.pin(v);
        }
        let body = self.for_body(open)?;
        Ok(Stat::GenFor { vars, exprs, body, line })
    }

    fn function_stat(&mut self, line: u32, attrs: Vec<Rc<str>>, open: Open) -> P<Stat> {
        let nline = self.line();
        let mut short = self.name("function name")?;
        let mut target = self.resolve(&short, nline);
        let mut method = false;
        loop {
            match self.peek() {
                Tok::Dot | Tok::Colon => {
                    let colon = self.peek() == &Tok::Colon;
                    self.advance();
                    let k = self.name(if colon { "method name" } else { "field name" })?;
                    short = k.clone();
                    target = field(target, k, line);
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
        let first = self.binding()?;
        let mut others = Vec::new();
        while self.check(&Tok::Comma) {
            others.push(self.binding()?);
        }
        let exprs = if self.check(&Tok::Assign) { self.exprlist()? } else { Vec::new() };
        if constant && !exprs.last().is_some_and(|e| e.is_multi()) && exprs.len() != 1 + others.len() {
            return Err(SyntaxError { line, msg: "Missing initializer in const declaration".into() });
        }
        let ids: Vec<LocalId> = std::iter::once(first).chain(others).map(|n| self.new_local(n)).collect();
        for (i, &id) in ids.iter().enumerate() {
            let value = match exprs.get(i) {
                Some(e) => self.constant_value(e),
                None => !exprs.last().is_some_and(|e| e.is_multi()),
            };
            let local = &mut self.fs().locals[id as usize];
            (local.constant, local.fixed) = (constant, value);
            let register = self.register(id);
            (register.statement, register.values, register.constant_value) = (ids[0], exprs.len(), value);
            self.activate(id);
        }
        Ok(Stat::Local { ids, exprs, line })
    }

    /// Whether the `export` just read stands where it may.
    fn check_export(&mut self) -> P<()> {
        if self.funcs.len() != self.main + 1 || self.scopes.len() != self.funcs[self.main].scope + 1 {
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
            self.pin(id);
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
                let e = self.resolve(&name, nline);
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
        let classes = names.iter().map(|n| self.resolve(n, line)).collect();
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
        let word = match &self.toks[first].tok {
            Tok::Name(n) if self.pos == first + 1 => Some(n.as_ref()),
            _ => None,
        };
        match word {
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
                if self.fs().loops == 0 {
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
                let ty = if self.check(&Tok::Colon) { self.param_type(&generics)? } else { TypeAnn::Any };
                let id = self.new_local(n);
                self.activate(id);
                self.pin(id);
                let more = self.check(&Tok::Comma);
                push_node(&mut params, id, !more);
                push_node(&mut param_types, ty, !more);
                if !more {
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
        self.close_scope();
        let fs = self.finish_func();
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
        let mut exprs = Vec::new();
        loop {
            let item = self.expr()?;
            let more = self.check(&Tok::Comma);
            push_node(&mut exprs, item, !more);
            if !more {
                return Ok(exprs);
            }
            if matches!(self.peek(), Tok::RParen) {
                return self.err("Expected expression after ',' but got ')' instead");
            }
        }
    }

    pub fn expr(&mut self) -> P<Expr> {
        self.subexpr(0)
    }

    fn subexpr(&mut self, limit: u8) -> P<Expr> {
        let around = self.enter();
        self.deeper("expression")?;
        let left = self.operand()?;
        let expr = match binop(self.peek()) {
            Some((op, lp, rp)) if lp > limit => self.binary_tail(left, op, rp, limit)?,
            _ => left,
        };
        if matches!(self.peek(), Tok::Amp | Tok::Pipe | Tok::Char(b'!')) {
            self.check_confusables(limit)?;
        }
        self.leave(around);
        Ok(expr)
    }

    /// Keep the right operand and the work of folding a chain off the
    /// recursive path for standalone values and for the leaves of a tree.
    fn binary_tail(&mut self, mut left: Expr, mut op: BinOp, mut rp: u8, limit: u8) -> P<Expr> {
        loop {
            let line = self.line();
            self.advance();
            let right = self.subexpr(rp)?;
            left = fold_binary(op, left, right, line);
            self.longer("expression")?;
            match binop(self.peek()) {
                Some((next, lp, rhs)) if lp > limit => (op, rp) = (next, rhs),
                _ => return Ok(left),
            }
        }
    }

    fn unary(&mut self, op: UnOp, line: u32) -> P<Expr> {
        self.advance();
        Ok(fold_unary(op, self.subexpr(UNARY_PRI)?, line))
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

    /// One dispatch for unary operators, literal values and names. A
    /// type assertion belongs to the operand *inside* a unary operator.
    #[inline]
    fn operand(&mut self) -> P<Expr> {
        let line = self.line();
        let e = match self.peek() {
            Tok::Not => return self.unary(UnOp::Not, line),
            Tok::Minus => return self.unary(UnOp::Neg, line),
            Tok::Hash => return self.unary(UnOp::Len, line),
            Tok::Char(b'!') => return self.err("Unexpected '!'; did you mean 'not'?"),
            Tok::Num(n) => {
                let kind = ExprKind::Num(*n);
                self.advance();
                Expr { kind, line }
            }
            Tok::Nil | Tok::True | Tok::False => {
                let kind = match self.advance() {
                    Tok::True => ExprKind::True,
                    Tok::False => ExprKind::False,
                    _ => ExprKind::Nil,
                };
                Expr { kind, line }
            }
            Tok::Str(_) | Tok::InterpSimple(_) | Tok::InterpBegin(_) => self.string_expr()?,
            // No selector, type instantiation or call can follow. A bare
            // name still goes through the normal scope and type checks.
            Tok::Name(_) if !matches!(self.peek_at(1), Tok::Dot | Tok::LBracket | Tok::Lt | Tok::Colon
                | Tok::LParen | Tok::Str(_) | Tok::LBrace) => self.primary_expr()?,
            Tok::Name(_) | Tok::LParen => self.suffixed_expr()?,
            _ => self.other_operand(line)?,
        };
        if matches!(self.peek(), Tok::DColon) && !self.at_label() {
            self.advance();
            self.parse_type()?;
        }
        Ok(e)
    }

    fn string_expr(&mut self) -> P<Expr> {
        if matches!(self.peek(), Tok::InterpBegin(_)) {
            return self.interp();
        }
        self.check_escapes()?;
        let line = self.line();
        let (Tok::Str(s) | Tok::InterpSimple(s)) = self.advance() else { unreachable!() };
        Ok(Expr { kind: ExprKind::Str(s.clone()), line })
    }

    fn other_operand(&mut self, line: u32) -> P<Expr> {
        let kind = match self.peek() {
            Tok::BadNum => return self.err("Malformed number"),
            Tok::Broken(Broken::String) => return self.err("Malformed string; did you forget to finish it?"),
            Tok::Broken(Broken::DoubleBrace) => return self.err(DOUBLE_BRACE),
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
            _ => return self.err_expected("identifier when parsing expression"),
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
            let v = self.expr()?;
            self.close_scope();
            arms.push((bind, c, v));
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
            parts.push(s.clone());
        }
        loop {
            match self.peek() {
                Tok::InterpMid(_) | Tok::InterpEnd(_) => {
                    return self.err("Malformed interpolated string, expected expression inside '{}'");
                }
                Tok::Broken(Broken::String | Broken::InterpTail) => return self.err(NO_QUOTE),
                _ => exprs.push(self.expr()?),
            }
            match self.peek() {
                Tok::InterpMid(s) | Tok::InterpEnd(s) => {
                    if self.toks[self.pos].bad {
                        return self.err(BAD_ESCAPE);
                    }
                    parts.push(s.clone());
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
        match self.peek() {
            Tok::Name(n) => {
                if let Some(floor) = self.type_floor {
                    if self.names.get(n).is_some_and(|(level, _)| level < floor) {
                        return self.err(format!("Type function cannot reference outer local '{n}'"));
                    }
                }
                let n = self.name_ref("expression")?;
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
        if !self.lua && matches!(self.peek(), Tok::LParen)
            && self.toks[self.pos - 1].line != self.line()
            && self.last_line_of(self.pos - 1) != self.line()
        {
            return self.err("Ambiguous syntax: this looks like an argument list for a function call, but could also be a start of new statement; use ';' to separate statements");
        }
        Ok(())
    }

    fn suffixed_expr(&mut self) -> P<Expr> {
        let (first, around) = (self.line(), self.enter());
        let mut e = self.primary_expr()?;
        loop {
            let line = self.line();
            match self.peek() {
                Tok::Dot => {
                    self.advance();
                    let n = self.name("")?;
                    if let Some(r) = self.private_ref(&n, line) {
                        e = Expr { kind: ExprKind::Private(Box::new(e), r), line };
                    } else {
                        e = field(e, n, line);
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
        match self.peek() {
            Tok::Str(_) => Ok(vec![self.string_expr()?]),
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
        while !matches!(self.peek(), Tok::RBrace) {
            let field = if matches!(self.peek(), Tok::LBracket) {
                let bracket = self.here("[");
                self.advance();
                let k = self.expr()?;
                self.expect_match(Tok::RBracket, bracket)?;
                self.expect(Tok::Assign, "when parsing table field")?;
                let v = self.expr()?;
                TableField::Pair(k, v)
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
                TableField::Pair(Expr { kind: ExprKind::Str(n.into()), line: kl }, v)
            } else {
                TableField::Item(self.expr()?)
            };
            let more = self.check(&Tok::Comma) || self.check(&Tok::Semi);
            push_node(&mut fields, field, !more || matches!(self.peek(), Tok::RBrace));
            if !more {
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
        // Forward references need an index of the whole chunk, only for named parameter types.
        if let Some(&at) = self.aliases.get_or_init(|| type_aliases(self.toks)).get(&n) {
            if seen.contains(&n) {
                return TypeAnn::Any;
            }
            seen.push(n);
            let pos = std::mem::replace(&mut self.pos, at);
            let depth = self.depth;
            let scopes = self.scopes.len();
            let alias = (|| {
                let generics = if self.peek() == &Tok::Lt { self.generic_list(true)? } else { Vec::new() };
                self.expect(Tok::Assign, "when parsing type alias")?;
                P::Ok((self.parse_type()?, generics))
            })();
            if alias.is_err() {
                // A forward alias can fail inside a function or conditional
                // in `typeof`. Resume in the parameter's original scope.
                while self.scopes.len() > scopes {
                    let function = self.scopes.len() == self.fs().scope + 1;
                    self.close_scope();
                    if function {
                        self.finish_func();
                    }
                }
            }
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
        if !matches!(self.peek(), Tok::Pipe | Tok::Question | Tok::Amp | Tok::Dots) {
            if let Some(t) = first {
                return Ok(t);
            }
        }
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
                self.string_expr()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_indices_survive_growth_and_sibling_scopes() {
        use UpvalSource::{Local, Upval};
        let src = b"local a, b, c, d, e = values()
            do
                local a = value()
                local function middle(x)
                    local function inner()
                        return x, c, a, b, e, d, x, c, a, b, e, d
                    end
                    return inner, e, d
                end
            end
            local function sibling(x) return a, x, a end";
        let sources = |f: &FuncBody| f.upvals.iter().map(|p| p.1).collect::<Vec<_>>();
        for lua in [false, true] {
            let root = parse_as(src, "m", lua).unwrap();
            let Stat::Do(block) = &root.body.stats[1] else { panic!() };
            let Stat::LocalFunction { func, .. } = &block.stats[1] else { panic!() };
            assert_eq!(sources(func), [Local(2), Local(5), Local(1), Local(4), Local(3)]);
            let Stat::LocalFunction { func, .. } = &func.body.stats[0] else { panic!() };
            assert_eq!(sources(func), [Local(0), Upval(0), Upval(1), Upval(2), Upval(3), Upval(4)]);
            let Stat::Return { exprs, .. } = &func.body.stats[0] else { panic!() };
            assert_eq!(exprs.len(), 12);
            for (i, e) in exprs.iter().enumerate() {
                assert!(matches!(e.kind, ExprKind::Upval(n) if n as usize == i % 6));
            }
            let Stat::LocalFunction { func, .. } = &root.body.stats[2] else { panic!() };
            assert_eq!(sources(func), [Local(0)]);
        }
    }

    #[test]
    fn jumps_use_the_enclosing_block_height_and_stop_at_functions() {
        let src = b"local before = 1
            local function f(p)
                local left = 2
                do local tmp = 3
                    do goto target end
                end
                local skipped = 4
                ::target::
                return p
            end";
        for lua in [false, true] {
            let e = parse_as(src, "m", lua).unwrap_err();
            assert_eq!(e.line, 5);
            assert_eq!(e.msg, "<goto target> jumps into the scope of local 'skipped'");
            let e = parse_as(b"::outer::\nfunction f()\n do goto outer end\nend", "m", lua).unwrap_err();
            assert_eq!(e.line, 3);
            assert_eq!(e.msg, "no visible label 'outer' for <goto>");
            parse_as(b"function f(p) do goto target end local a = p\n::target:: end", "m", lua).unwrap();
        }
    }

    #[test]
    fn failed_forward_alias_lookahead_restores_nested_scopes() {
        let src = b"function f(x: State) return x end
            type State = typeof(function()
                do
                    local x = 1
                    return ...
                end
            end)";
        let e = parse(src, "m").unwrap_err();
        assert_eq!(e.line, 5);
        assert_eq!(e.msg, "Cannot use '...' outside of a vararg function");
    }

    #[test]
    fn repeat_condition_keeps_all_referenced_locals_alive() {
        let names = (1..MAX_LOCALS).map(|i| format!("v{i}")).collect::<Vec<_>>().join(",");
        let start = format!("local root = 1\nfunction f(p)\nrepeat\nlocal {names} = values()\n");
        let call = format!("use({names},v1,v2)");
        let src = format!("{start}{call}\nlocal extra = value()\nuntil true\nend");
        parse(src.as_bytes(), "m").unwrap();
        let src = format!("{start}local extra = value();\nuntil {call}\nend");
        let e = parse(src.as_bytes(), "m").unwrap_err();
        assert_eq!(e.line, 5);
        assert_eq!(e.msg, "Out of local registers when trying to allocate extra: exceeded limit 200");
    }

    #[test]
    fn lua_hidden_loop_locals_are_scoped_to_the_current_function() {
        let decl = |n| "local x;".repeat(n);
        let start = format!("for i = 1, 2 do\nfor j in items do\n{}\n", decl(MAX_LOCALS - 8));
        let src = format!("{start}function f() {} end\nend end\n{}", decl(MAX_LOCALS), decl(MAX_LOCALS));
        parse_as(src.as_bytes(), "m", true).unwrap();
        let src = format!("{start}local extra;\nend end");
        let e = parse_as(src.as_bytes(), "m", true).unwrap_err();
        assert_eq!(e.line, 4);
        assert_eq!(e.msg, "too many local variables (limit is 200)");
        let e = parse_as(b"while x do\nfunction f() break end\nend", "m", true).unwrap_err();
        assert_eq!(e.line, 2);
        assert_eq!(e.msg, "break statement must be inside a loop");
    }

    #[cfg(feature = "incremental")]
    #[test]
    fn declaration_index_excludes_expired_locals_and_the_environment_wrapper() {
        for prefix in ["", "_ENV = other\n"] {
            let src = format!("{prefix}local x = 1\ndo local x = 2 end\nlocal function f() return x end");
            for lua in [false, true] {
                assert_eq!(indexed(&src, lua, None).unwrap().visible, [0, 2]);
            }
        }
    }
}
