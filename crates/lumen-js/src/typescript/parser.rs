//! Recursive-descent parser for TypeScript (and plain JavaScript) producing [`super::ast`].
//!
//! It accepts the erasable TypeScript syntax the strip mode supports plus the declarations
//! that need emit (`enum`, `namespace`, parameter properties) so the checker can explain why
//! a file cannot run. It is not a validating parser: it accepts some programs the engine will
//! reject, and it never needs to be exact about early errors. What it must be exact about is
//! byte offsets, because those key the type facts (docs/typed-tier.md §3.1).

use crate::parser::{CHAIN_LINK_BYTES, MAX_PARSE_DEPTH};
use crate::token::{BinaryOp, Keyword, Punct};
use lumen_common::scan::{own_short, push_node, TokenStream};
use super::ast::*;
use super::lexer::{self, Comment, Compact as Token, Kind as Tok, Literals};
use super::types::{
    FnType, IndexSignature, ObjectType, Param, Predicate, Property, Type, TypeParam,
};
use super::{Diagnostic, LineIndex};

/// Speculative calls consume their own errors. Keep the error side of every
/// grammar result small, and only build a diagnostic for a committed parse.
#[derive(Debug)]
enum Failure {
    NoMatch,
    Diagnostic(Box<Diagnostic>),
}

impl Failure {
    fn diagnostic(self) -> Diagnostic {
        match self {
            Self::Diagnostic(d) => *d,
            Self::NoMatch => unreachable!("try_parse consumes a speculative failure"),
        }
    }
}

type PResult<T> = Result<T, Failure>;

/// Parses a whole file.
pub fn parse_module(src: &str, lang: Lang) -> Result<Module, Diagnostic> {
    parse_module_inner(src, lang, None)
}

/// What type erasure has to do to a parsed file (see [`super::strip`]): byte ranges to blank,
/// offsets where a `;` must replace the first blanked byte (ASI hazards), and the constructs
/// strip-only mode cannot run (Node's `ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX`).
#[derive(Debug, Default)]
pub struct StripPlan {
    pub erase: Vec<(u32, u32)>,
    pub semis: Vec<u32>,
    pub unsupported: Vec<(u32, u32, &'static str)>,
    /// Offsets overwritten with `)`: an arrow's return type that spans lines moves the
    /// parameter list's `)` to the type's last character, so `=>` stays on the `)` line
    /// (Node does the same).
    pub parens: Vec<u32>,
}

/// [`parse_module`], also returning the erasure plan.
pub fn parse_module_strip(src: &str, lang: Lang) -> Result<(Module, StripPlan), Diagnostic> {
    let mut plan = StripPlan::default();
    let module = parse_module_inner(src, lang, Some(&mut plan))?;
    Ok((module, plan))
}

fn parse_module_inner<'s>(
    src: &'s str,
    lang: Lang,
    plan: Option<&'s mut StripPlan>,
) -> Result<Module, Diagnostic> {
    let mut p = Parser::new(src, lang, false)?;
    p.plan = plan;
    finish_module(p)
}

#[cfg(feature = "incremental")]
pub(super) fn parse_fragment(src: &str, lang: Lang, enclosing: u32) -> Result<Module, Diagnostic> {
    let mut p = Parser::new(src, lang, false)?;
    p.nesting.depth = enclosing;
    finish_module(p)
}

fn finish_module(mut p: Parser<'_>) -> Result<Module, Diagnostic> {
    let mut stmts = Vec::new();
    while !p.at_eof() {
        let stmt = p.list_stmt().map_err(Failure::diagnostic)?;
        push_node(&mut stmts, stmt, p.at_eof());
    }
    Ok(Module {
        lang: p.lang,
        stmts,
        funcs: p.funcs,
        classes: p.classes,
        comments: p.comments,
    })
}

/// Parses a standalone type expression (a TypeScript type, or a JSDoc/Closure type when
/// `jsdoc` is set).
pub fn parse_type_text(src: &str, jsdoc: bool) -> Result<Type, Diagnostic> {
    let mut p = Parser::new(src, Lang::Ts, jsdoc)?;
    let ty = p.ty().map_err(Failure::diagnostic)?;
    if !p.at_eof() {
        return Err(p.err("Unexpected token after type expression").diagnostic());
    }
    Ok(ty)
}

/// A JSDoc tag type: `...T` (rest) and `T=` (optional) are only valid at the top.
pub fn parse_jsdoc_type(src: &str) -> Result<(Type, bool, bool), Diagnostic> {
    let mut p = Parser::new(src, Lang::Ts, true)?;
    let rest = p.eat_punct("...");
    let ty = p.ty().map_err(Failure::diagnostic)?;
    let optional = p.eat_punct("=");
    if !p.at_eof() {
        return Err(p.err("Unexpected token after type expression").diagnostic());
    }
    Ok((ty, optional, rest))
}

#[derive(Clone, Copy, Default)]
struct Nesting {
    depth: u32,
    links: u32,
}

struct Parser<'s> {
    src: &'s str,
    // Nested try_parse calls restore the enclosing mode on both paths.
    speculative: bool,
    // A parse is synchronous. Share the native stack budget with the
    // JavaScript parser, including nodes built in loops and dropped recursively.
    stack_low: usize,
    nesting: Nesting,
    exhausted: Option<(u32, u32)>,
    lines: std::cell::OnceCell<LineIndex<'s>>,
    toks: Vec<Token>,
    literals: Literals,
    pos: usize,
    // A flat run of tokens whose first possible type argument delimiter
    // is at the same position for every '<' in the run.
    angle_run: std::ops::Range<usize>,
    lang: Lang,
    jsdoc: bool,
    funcs: Vec<Func>,
    classes: Vec<ClassNode>,
    comments: Vec<Comment>,
    fn_stack: Vec<FnId>,
    no_in: bool,
    in_generator: bool,
    in_async: bool,
    /// Set for the `whenTrue` branch of a conditional: an arrow function with a return type
    /// there must be followed by `:` (tsc's `allowReturnTypeInArrowFunction = false`).
    no_ret_arrow: bool,
    /// Inside a `declare` namespace/module/global body: everything is a declaration.
    ambient: bool,
    /// Parsing the `extends` operand of a conditional type.
    disallow_cond: bool,
    /// Only strip callers need source edits. This must not change token consumption
    /// or AST construction, including when a speculative parse rolls back.
    plan: Option<&'s mut StripPlan>,
}

/// Which continuations are legal after the first token of an expression.
/// Keep one expression slot across the productions, including a single
/// operand or a single expression where a comma list was permitted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Goal {
    Primary,
    Unary,
    Assignment,
    Sequence,
}

/// An unconsumed operator. Pass it back to the enclosing precedence level
/// without composing a shift or looking up the same word a second time.
#[derive(Clone, Copy)]
enum Infix {
    Binary { op: BinaryOp, width: u8, prec: u8 },
    As,
    Satisfies,
}

impl Infix {
    #[inline]
    fn precedence(self) -> u8 {
        match self {
            Self::Binary { prec, .. } => prec,
            Self::As | Self::Satisfies => 8, // relational precedence
        }
    }
}

const MEMBER_MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "readonly",
    "static",
    "abstract",
    "override",
    "declare",
    "accessor",
];

/// Punctuators that can begin an expression.
fn starts_expr_punct(p: Punct) -> bool {
    matches!(
        p,
        Punct::LParen | Punct::LBracket | Punct::LBrace | Punct::Plus | Punct::Minus
            | Punct::Tilde | Punct::Bang | Punct::Inc | Punct::Dec | Punct::Lt
            | Punct::Slash | Punct::DivAssign | Punct::At | Punct::Ellipsis
    )
}

impl<'s> Parser<'s> {
    fn new(src: &'s str, lang: Lang, jsdoc: bool) -> Result<Self, Diagnostic> {
        let mut literals = Literals::default();
        let (toks, comments) = lexer::lex_tokens::<Token>(src, &mut literals)?;
        Ok(Parser {
            src,
            literals,
            lines: Default::default(),
            speculative: false,
            stack_low: crate::stack::lowest(),
            nesting: Nesting::default(),
            exhausted: None,
            toks,
            pos: 0,
            angle_run: 0..0,
            lang,
            jsdoc,
            funcs: Vec::new(),
            classes: Vec::new(),
            comments,
            fn_stack: Vec::new(),
            no_in: false,
            in_generator: false,
            in_async: false,
            no_ret_arrow: false,
            ambient: false,
            disallow_cond: false,
            plan: None,
        })
    }

    // ----- erasure plan --------------------------------------------------------------------

    /// Records `[start, end)` as TypeScript-only text (a no-op in JavaScript files).
    fn erase(&mut self, start: u32, end: u32) {
        if self.ts() && end > start {
            if let Some(plan) = &mut self.plan {
                plan.erase.push((start, end));
            }
        }
    }
    /// Erases from `start` to the end of the last consumed token.
    fn erase_from(&mut self, start: u32) {
        if self.plan.is_some() {
            self.erase(start, self.prev_end());
        }
    }
    fn insert_semi(&mut self, at: u32) {
        if let Some(plan) = &mut self.plan {
            plan.semis.push(at);
        }
    }
    fn unsupported(&mut self, start: u32, end: u32, msg: &'static str) {
        if self.ts() && !self.ambient {
            if let Some(plan) = &mut self.plan {
                plan.unsupported.push((start, end, msg));
            }
        }
    }
    /// `: T` if present (TypeScript only), erased.
    fn annotation(&mut self) -> PResult<Option<Type>> {
        if !self.ts() || !self.is_punct(":") {
            return Ok(None);
        }
        let start = self.start();
        self.advance();
        let t = self.ty()?;
        self.erase_from(start);
        Ok(Some(t))
    }
    /// Eats `p` if present (TypeScript only), erasing it.
    #[inline(always)]
    fn eat_erased(&mut self, p: &str) -> bool {
        if !self.ts() || !self.is_punct(p) {
            return false;
        }
        let t = self.advance_loc();
        self.erase(t.start, t.end);
        true
    }
    /// Re-tokenizes from the current token with `/` read as a regex (`true`) or a division.
    fn relex(&mut self, regex: bool) -> PResult<()> {
        self.angle_run = 0..0;
        lexer::relex_tokens(
            self.src, &mut self.toks, &mut self.comments, &mut self.literals, self.pos, regex,
        ).map_err(|d| Failure::Diagnostic(Box::new(d)))
    }

    /// Whether a statement is TypeScript-only (erased entirely by the strip).
    fn type_only(&self, s: &Stmt) -> bool {
        match s {
            Stmt::TypeAlias { .. } | Stmt::Interface { .. } => true,
            Stmt::Var { declare, .. } | Stmt::Enum { declare, .. } => *declare,
            Stmt::Func(id) => self.funcs[*id].body.is_none(),
            Stmt::Class(id) => self.classes[*id].declare,
            Stmt::Namespace { declare, body, .. } => {
                *declare || !body.iter().any(|s| self.ns_concrete(s))
            }
            Stmt::Import { type_only, .. } | Stmt::ExportNamed { type_only, .. } => *type_only,
            Stmt::Export { stmt, .. } => self.type_only(stmt),
            _ => false,
        }
    }

    /// Whether a statement makes a (non-`declare`) namespace instantiated. Node's rule, which is
    /// stricter than tsc's: only type aliases, interfaces and namespaces made of those (even `declare`d ones) keep it erasable.
    fn ns_concrete(&self, s: &Stmt) -> bool {
        match s {
            Stmt::TypeAlias { .. } | Stmt::Interface { .. } => false,
            Stmt::Namespace { body, .. } => body.iter().any(|s| self.ns_concrete(s)),
            Stmt::Export { stmt, .. } => self.ns_concrete(stmt),
            _ => true,
        }
    }

    /// Tokens that continue the previous line's expression in JavaScript when a statement
    /// between them is erased (Node inserts a `;` there).
    fn asi_hazard(&self) -> bool {
        matches!(
            self.tok(),
            Tok::Punct(
                Punct::LParen | Punct::LBracket | Punct::Plus | Punct::Minus | Punct::Slash
                     | Punct::DivAssign
            )
                | Tok::Regex
                | Tok::Template { head: true, .. }
        )
    }

    /// A statement in a statement list: an erased one gets a `;` when the text around it would
    /// otherwise join into one expression.
    fn list_stmt(&mut self) -> PResult<Stmt> {
        if self.plan.is_none() {
            return self.stmt_inner();
        }
        let idx = self.pos;
        let start = self.start();
        let s = self.stmt()?;
        if self.ts() && idx > 0 && self.type_only(&s) && self.asi_hazard() {
            if let Some(plan) = &mut self.plan {
                let prev = self.toks[idx - 1].start;
                if !matches!(self.toks[idx - 1].tok, Tok::Punct(Punct::Semi)) {
                    plan.semis.push(start);
                } else if plan.erase.iter().any(|&(s, e)| s <= prev && prev < e) {
                    // The `;` ending an erased statement before this one: Node keeps that one.
                    plan.semis.push(prev);
                }
            }
        }
        Ok(s)
    }

    /// The body of `if`/`else`/loops/labels: an erased declaration there becomes `;`.
    fn sub_stmt(&mut self) -> PResult<Stmt> {
        if self.plan.is_none() {
            return self.stmt_inner();
        }
        let start = self.start();
        let s = self.stmt()?;
        if self.ts() && self.type_only(&s) {
            self.insert_semi(start);
        }
        Ok(s)
    }

    // ----- token helpers -------------------------------------------------------------------

    fn ts(&self) -> bool {
        self.lang == Lang::Ts
    }
    fn cur(&self) -> &Token {
        &self.toks[self.pos]
    }
    fn tok(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek(&self, k: usize) -> &Tok {
        &self.peek_tok(k).tok
    }
    fn peek_tok(&self, k: usize) -> &Token {
        self.toks.ahead(self.pos, k)
    }
    fn at_eof(&self) -> bool {
        matches!(self.tok(), Tok::Eof)
    }
    fn start(&self) -> u32 {
        self.cur().start
    }
    fn prev_end(&self) -> u32 {
        if self.pos == 0 {
            0
        } else {
            self.toks[self.pos - 1].end
        }
    }
    fn loc_from(&self, start: u32) -> Loc {
        Loc {
            start,
            end: self.prev_end().max(start),
        }
    }
    fn advance(&mut self) -> &Token {
        self.toks.advance_token(&mut self.pos)
    }
    fn advance_loc(&mut self) -> Loc {
        let t = self.advance();
        Loc { start: t.start, end: t.end }
    }
    #[cold]
    fn err(&self, msg: impl std::fmt::Display) -> Failure {
        if self.speculative {
            return Failure::NoMatch;
        }
        let t = self.cur();
        let lines = self.lines.get_or_init(|| LineIndex::new(self.src));
        let d = if let Some((start, end)) = self.exhausted {
            lines.diagnostic(1005, "syntax nesting too deep", start, end)
        } else {
            lines.diagnostic(1005, msg.to_string(), t.start, t.end)
        };
        Failure::Diagnostic(Box::new(d))
    }

    #[cold]
    fn too_deep(&mut self) -> Failure {
        // A failed speculation must not retry the same subtree with a
        // different grammar and exhaust the stack repeatedly. Keep its span.
        if self.exhausted.is_none() {
            self.exhausted = Some((self.cur().start, self.cur().end));
        }
        self.err("syntax nesting too deep")
    }

    #[inline]
    fn enter(&mut self) -> PResult<Nesting> {
        if self.exhausted.is_some() || self.nesting.depth >= MAX_PARSE_DEPTH
            || crate::stack::headroom_above(self.stack_low).is_none()
        {
            return Err(self.too_deep());
        }
        let saved = self.nesting;
        self.nesting.depth += 1;
        Ok(saved)
    }

    #[inline]
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        let saved = self.enter()?;
        let result = f(self);
        self.nesting = saved;
        if self.exhausted.is_some() && result.is_ok() {
            return Err(self.too_deep());
        }
        result
    }

    #[inline(always)]
    fn link(&mut self) -> PResult<()> {
        self.nesting.links += 1;
        if crate::stack::headroom_above(self.stack_low)
            .is_none_or(|room| room / CHAIN_LINK_BYTES <= self.nesting.links as usize)
        {
            return Err(self.too_deep());
        }
        Ok(())
    }
    #[inline(always)]
    fn is_punct(&self, p: &str) -> bool {
        matches!(self.tok(), Tok::Punct(q) if q.is(p))
    }
    #[inline(always)]
    fn peek_is_punct(&self, k: usize, p: &str) -> bool {
        matches!(self.peek(k), Tok::Punct(q) if q.is(p))
    }
    #[inline(always)]
    fn eat_punct(&mut self, p: &str) -> bool {
        if self.is_punct(p) {
            self.advance();
            true
        } else {
            false
        }
    }
    #[inline(always)]
    fn expect_punct(&mut self, p: &str) -> PResult<()> {
        if self.eat_punct(p) {
            Ok(())
        } else {
            Err(self.expected_punct(p))
        }
    }

    #[cold]
    fn expected_punct(&self, p: &str) -> Failure {
        self.err(format_args!("'{p}' expected"))
    }
    #[inline(always)]
    fn text(&self) -> &str {
        self.cur().text(self.src, &self.literals)
    }
    fn take_text(&mut self) -> String {
        let value = own_short(self.text());
        self.advance();
        value
    }
    fn take_number(&mut self) -> f64 {
        let value = self.cur().number(&self.literals);
        self.advance();
        value
    }
    #[inline]
    fn word(&self, k: usize) -> Option<&str> {
        let t = self.peek_tok(k);
        (t.tok == Tok::Ident).then(|| t.text(self.src, &self.literals))
    }
    #[inline(always)]
    fn is_word(&self, w: &str) -> bool {
        let t = self.cur();
        t.tok == Tok::Ident && t.ident_bytes(self.src, &self.literals) == w.as_bytes()
    }
    #[inline(always)]
    fn peek_is_word(&self, k: usize, w: &str) -> bool {
        let t = self.peek_tok(k);
        t.tok == Tok::Ident && t.ident_bytes(self.src, &self.literals) == w.as_bytes()
    }
    #[inline(always)]
    fn eat_word(&mut self, w: &str) -> bool {
        if self.is_word(w) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn expect_word(&mut self, w: &str) -> PResult<()> {
        if self.eat_word(w) {
            Ok(())
        } else {
            Err(self.err(format_args!("'{w}' expected")))
        }
    }
    fn nl_before_cur(&self) -> bool {
        self.cur().nl_before
    }
    fn peek_nl(&self, k: usize) -> bool {
        self.peek_tok(k).nl_before
    }
    fn read_ident(&mut self) -> PResult<(&str, Loc)> {
        if self.tok() != &Tok::Ident {
            return Err(self.err("Identifier expected"));
        }
        let t = *self.advance();
        Ok((t.text(self.src, &self.literals), Loc { start: t.start, end: t.end }))
    }
    fn ident(&mut self) -> PResult<(String, Loc)> {
        let (name, loc) = self.read_ident()?;
        Ok((own_short(name), loc))
    }
    fn binding_ident(&mut self) -> PResult<(String, Loc)> {
        if let Some(n) = self.word(0) {
            if Keyword::from_word(n).is_some() {
                return Err(self.err(format_args!("'{n}' is not a valid binding name")));
            }
        }
        self.ident()
    }
    fn is_ident_tok(&self, k: usize) -> bool {
        self.word(k).is_some_and(|n| Keyword::from_word(n).is_none())
    }
    fn semi(&mut self) -> PResult<()> {
        if self.eat_punct(";") || self.is_punct("}") || self.at_eof() || self.nl_before_cur() {
            Ok(())
        } else {
            Err(self.err("';' expected"))
        }
    }
    /// Index of the token closing the bracket at `open` (`(`/`[`/`{`), or `None`.
    fn matching(&self, open: usize) -> Option<usize> {
        let mut depth = 0i32;
        for (i, t) in self.toks.iter().enumerate().skip(open) {
            match &t.tok {
                Tok::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace) => depth += 1,
                Tok::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                Tok::Template { head, tail, .. } => {
                    if *head && !*tail {
                        depth += 1;
                    } else if !*head && *tail {
                        depth -= 1;
                    }
                }
                Tok::Eof => return None,
                _ => {}
            }
        }
        None
    }

    /// Runs `f`; on failure restores the position and drops any functions/classes it made.
    fn try_parse<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> Option<T> {
        let (pos, nf, nc) = (self.pos, self.funcs.len(), self.classes.len());
        let (no_in, gen, asy) = (self.no_in, self.in_generator, self.in_async);
        let depth = self.fn_stack.len();
        let lengths = self.plan.as_ref().map(|plan| {
            (plan.erase.len(), plan.semis.len(), plan.unsupported.len(), plan.parens.len())
        });
        let nra = self.no_ret_arrow;
        let nesting = self.nesting;
        let outer = std::mem::replace(&mut self.speculative, true);
        let result = f(self);
        self.speculative = outer;
        match result {
            Ok(v) => Some(v),
            Err(_) => {
                if let (Some(plan), Some((ne, ns, nu, np))) = (&mut self.plan, lengths) {
                    plan.erase.truncate(ne);
                    plan.semis.truncate(ns);
                    plan.unsupported.truncate(nu);
                    plan.parens.truncate(np);
                }
                self.no_ret_arrow = nra;
                self.nesting = nesting;
                self.pos = pos;
                self.funcs.truncate(nf);
                self.classes.truncate(nc);
                self.fn_stack.truncate(depth);
                self.no_in = no_in;
                self.in_generator = gen;
                self.in_async = asy;
                None
            }
        }
    }

    fn reserve_fn(&mut self, kind: FnKind, start: u32) -> FnId {
        let id = self.funcs.len();
        self.funcs.push(Func {
            id,
            kind,
            name: None,
            start,
            end: start,
            doc_anchor: start,
            is_async: false,
            is_generator: false,
            type_params: Vec::new(),
            this_type: None,
            params: Vec::new(),
            ret: None,
            predicate: None,
            body: None,
            class: None,
            is_static: false,
            parent: self.fn_stack.last().copied(),
            declare: false,
            loc: Loc { start, end: start },
        });
        id
    }

    /// The JSDoc comment (`/** */`) that ends right before the token at `start` with only
    /// trivia in between, following tsc's "nearest preceding comment" rule.
    fn jsdoc_before(&self, start: u32) -> Option<Comment> {
        let idx = self.comments.partition_point(|c| c.end <= start);
        let c = *self.comments.get(idx.checked_sub(1)?)?;
        let gap = self.src.get(c.end as usize..start as usize)?;
        (c.is_jsdoc(self.src) && gap.chars().all(char::is_whitespace)).then_some(c)
    }

    // ----- statements ----------------------------------------------------------------------

    fn block_body(&mut self) -> PResult<Vec<Stmt>> {
        self.expect_punct("{")?;
        let mut out = Vec::new();
        while !self.is_punct("}") {
            if self.at_eof() {
                return Err(self.err("'}' expected"));
            }
            push_node(&mut out, self.list_stmt()?, self.is_punct("}"));
        }
        self.advance();
        Ok(out)
    }

    /// A statement; TypeScript-only declarations are erased whole.
    fn stmt(&mut self) -> PResult<Stmt> {
        if self.plan.is_none() {
            return self.stmt_inner();
        }
        let start = self.start();
        let s = self.stmt_inner()?;
        if self.ts() && self.type_only(&s) {
            self.erase_from(start);
        }
        Ok(s)
    }

    #[inline]
    fn stmt_inner(&mut self) -> PResult<Stmt> {
        self.nested(Self::statement)
    }

    fn statement(&mut self) -> PResult<Stmt> {
        let start = self.start();
        let w = match self.tok() {
            Tok::Punct(Punct::LBrace) => {
                let body = self.block_body()?;
                return Ok(Stmt::Block(body, self.loc_from(start)));
            }
            Tok::Punct(Punct::Semi) => {
                self.advance();
                return Ok(Stmt::Empty(self.loc_from(start)));
            }
            Tok::Punct(Punct::At) => {
                self.decorators()?;
                return self.stmt();
            }
            Tok::Ident => self.text(),
            _ => return self.expr_stmt(start),
        };
        let next_same_line = !self.peek_nl(1);
        match w {
            "var" | "const" => {
                if w == "const" && self.peek_is_word(1, "enum") {
                    self.advance();
                    return self.enum_decl(start, false, true);
                }
                self.var_stmt(start, false)
            }
            "let"
                if self.is_ident_tok(1)
                    || self.peek_is_punct(1, "[")
                    || self.peek_is_punct(1, "{") =>
            {
                self.var_stmt(start, false)
            }
            "using" if next_same_line && self.is_ident_tok(1) && !self.peek_is_word(1, "in") => {
                self.var_stmt(start, false)
            }
            "await"
                if next_same_line
                    && self.peek_is_word(1, "using")
                    && !self.peek_nl(2)
                    && self.is_ident_tok(2) =>
            {
                self.var_stmt(start, false)
            }
            "function" => {
                let id = self.function(start, false, FnKind::Decl)?;
                Ok(Stmt::Func(id))
            }
            "async" if next_same_line && self.peek_is_word(1, "function") => {
                let id = self.function(start, true, FnKind::Decl)?;
                Ok(Stmt::Func(id))
            }
            "class" => {
                let id = self.class(start, false, false, false)?;
                Ok(Stmt::Class(id))
            }
            "if" => {
                self.advance();
                self.expect_punct("(")?;
                let test = self.expr()?;
                self.expect_punct(")")?;
                let cons = Box::new(self.sub_stmt()?);
                let alt = if self.eat_word("else") {
                    Some(Box::new(self.sub_stmt()?))
                } else {
                    None
                };
                Ok(Stmt::If {
                    test,
                    cons,
                    alt,
                    loc: self.loc_from(start),
                })
            }
            "for" => self.for_stmt(start),
            "while" => {
                self.advance();
                self.expect_punct("(")?;
                let test = self.expr()?;
                self.expect_punct(")")?;
                let body = Box::new(self.sub_stmt()?);
                Ok(Stmt::While {
                    test,
                    body,
                    loc: self.loc_from(start),
                })
            }
            "do" => {
                self.advance();
                let body = Box::new(self.sub_stmt()?);
                self.expect_word("while")?;
                self.expect_punct("(")?;
                let test = self.expr()?;
                self.expect_punct(")")?;
                self.eat_punct(";");
                Ok(Stmt::DoWhile {
                    body,
                    test,
                    loc: self.loc_from(start),
                })
            }
            "return" => {
                self.advance();
                let arg = if self.is_punct(";")
                    || self.is_punct("}")
                    || self.at_eof()
                    || self.nl_before_cur()
                {
                    None
                } else {
                    Some(self.expr()?)
                };
                self.semi()?;
                Ok(Stmt::Return(arg, self.loc_from(start)))
            }
            "break" | "continue" => {
                let is_break = w == "break";
                self.advance();
                let label = if !self.nl_before_cur() && self.is_ident_tok(0) {
                    Some(self.ident()?.0)
                } else {
                    None
                };
                self.semi()?;
                let loc = self.loc_from(start);
                Ok(if is_break {
                    Stmt::Break(label, loc)
                } else {
                    Stmt::Continue(label, loc)
                })
            }
            "throw" => {
                self.advance();
                let e = self.expr()?;
                self.semi()?;
                Ok(Stmt::Throw(e, self.loc_from(start)))
            }
            "try" => self.try_stmt(start),
            "switch" => self.switch_stmt(start),
            "with" => {
                self.advance();
                self.expect_punct("(")?;
                let obj = self.expr()?;
                self.expect_punct(")")?;
                let body = Box::new(self.sub_stmt()?);
                Ok(Stmt::With {
                    obj,
                    body,
                    loc: self.loc_from(start),
                })
            }
            "debugger" => {
                self.advance();
                self.semi()?;
                Ok(Stmt::Debugger(self.loc_from(start)))
            }
            "import" if !self.peek_is_punct(1, "(") && !self.peek_is_punct(1, ".") => {
                self.import_decl(start)
            }
            "export" => self.export_decl(start),
            "type" if self.ts() && next_same_line && self.is_ident_tok(1) => self.type_alias(start),
            "interface" if self.ts() && next_same_line && self.is_ident_tok(1) => {
                self.interface_decl(start)
            }
            "enum" if self.is_ident_tok(1) => self.advance_word_enum(start),
            "namespace" | "module"
                if self.ts()
                    && next_same_line
                    && (self.is_ident_tok(1) || matches!(self.peek(1), Tok::Str)) =>
            {
                self.namespace(start, false)
            }
            "abstract" if next_same_line && self.peek_is_word(1, "class") => {
                self.advance();
                self.erase_from(start);
                let id = self.class(start, false, true, false)?;
                Ok(Stmt::Class(id))
            }
            // `global { }` inside an ambient module.
            "global" if self.ts() && self.ambient && self.peek_is_punct(1, "{") => {
                self.namespace(start, true)
            }
            "declare" if self.ts() && next_same_line && matches!(self.peek(1), Tok::Ident) => {
                self.declare(start)
            }
            _ if self.peek_is_punct(1, ":") && self.is_ident_tok(0) => {
                let (label, _) = self.ident()?;
                self.advance();
                let body = Box::new(self.sub_stmt()?);
                Ok(Stmt::Labeled {
                    label,
                    body,
                    loc: self.loc_from(start),
                })
            }
            _ => self.expr_stmt(start),
        }
    }

    fn advance_word_enum(&mut self, start: u32) -> PResult<Stmt> {
        self.enum_decl(start, false, false)
    }

    fn expr_stmt(&mut self, start: u32) -> PResult<Stmt> {
        let e = self.expr()?;
        self.semi()?;
        // `a.b = function () {}`: the statement's JSDoc belongs to the function (tsc).
        if let ExprKind::Assign { value, .. } = &e.kind {
            self.anchor_expr(value, start);
        }
        Ok(Stmt::Expr(e))
    }

    fn anchor_expr(&mut self, e: &Expr, anchor: u32) {
        match &e.kind {
            ExprKind::Func(id) => self.funcs[*id].doc_anchor = anchor,
            ExprKind::Class(id) => self.classes[*id].doc_anchor = anchor,
            _ => {}
        }
    }

    fn var_kind(&mut self) -> VarKind {
        let k = match self.word(0) {
            Some("var") => VarKind::Var,
            Some("let") => VarKind::Let,
            Some("using") => VarKind::Using,
            Some("await") => {
                self.advance(); // `await using`
                VarKind::Using
            }
            _ => VarKind::Const,
        };
        self.advance();
        k
    }

    fn var_stmt(&mut self, start: u32, declare: bool) -> PResult<Stmt> {
        let kind = self.var_kind();
        let decls = self.declarators()?;
        self.semi()?;
        for d in &decls {
            if let Some(init) = &d.init {
                self.anchor_expr(init, start);
            }
        }
        Ok(Stmt::Var {
            kind,
            decls,
            declare,
            loc: self.loc_from(start),
        })
    }

    fn declarators(&mut self) -> PResult<Vec<VarDecl>> {
        let mut decls = Vec::new();
        loop {
            let pat = self.pattern()?;
            let definite = self.eat_erased("!");
            let ty = self.annotation()?;
            let init = if self.eat_punct("=") {
                Some(self.assign()?)
            } else {
                None
            };
            let more = self.eat_punct(",");
            push_node(&mut decls, VarDecl { pat, ty, definite, init }, !more);
            if !more {
                return Ok(decls);
            }
        }
    }

    fn for_stmt(&mut self, start: u32) -> PResult<Stmt> {
        self.advance();
        let is_await = self.eat_word("await");
        self.expect_punct("(")?;
        let mut init = None;
        let decl_kind = match self.word(0) {
            Some("var" | "const") => true,
            Some("let") => {
                self.is_ident_tok(1) || self.peek_is_punct(1, "[") || self.peek_is_punct(1, "{")
            }
            Some("using") => self.is_ident_tok(1) && !self.peek_is_word(1, "of"),
            Some("await") => self.peek_is_word(1, "using") && self.is_ident_tok(2),
            _ => false,
        };
        if decl_kind {
            let init_start = self.start();
            let kind = self.var_kind();
            let pat = self.pattern()?;
            if self.is_word("of") || self.is_word("in") {
                let of = self.is_word("of");
                self.advance();
                let right = if of { self.assign()? } else { self.expr()? };
                self.expect_punct(")")?;
                let body = Box::new(self.sub_stmt()?);
                return Ok(Stmt::ForIn {
                    head: ForHead::Var(kind, pat),
                    right,
                    body,
                    of,
                    is_await,
                    loc: self.loc_from(start),
                });
            }
            // Re-parse the declarators with `in` disallowed.
            let definite = self.eat_erased("!");
            let ty = self.annotation()?;
            let saved = self.no_in;
            self.no_in = true;
            let first_init = if self.eat_punct("=") {
                Some(self.assign()?)
            } else {
                None
            };
            let mut decls = vec![VarDecl {
                pat,
                ty,
                definite,
                init: first_init,
            }];
            if self.eat_punct(",") {
                decls.extend(self.declarators()?);
            }
            self.no_in = saved;
            init = Some(Box::new(Stmt::Var {
                kind,
                decls,
                declare: false,
                loc: self.loc_from(init_start),
            }));
        } else if !self.is_punct(";") {
            let saved = self.no_in;
            self.no_in = true;
            let e = self.expr()?;
            self.no_in = saved;
            if self.is_word("of") || self.is_word("in") {
                let of = self.is_word("of");
                self.advance();
                let right = if of { self.assign()? } else { self.expr()? };
                self.expect_punct(")")?;
                let body = Box::new(self.sub_stmt()?);
                return Ok(Stmt::ForIn {
                    head: ForHead::Expr(e),
                    right,
                    body,
                    of,
                    is_await,
                    loc: self.loc_from(start),
                });
            }
            init = Some(Box::new(Stmt::Expr(e)));
        }
        self.expect_punct(";")?;
        let test = if self.is_punct(";") {
            None
        } else {
            Some(self.expr()?)
        };
        self.expect_punct(";")?;
        let update = if self.is_punct(")") {
            None
        } else {
            Some(self.expr()?)
        };
        self.expect_punct(")")?;
        let body = Box::new(self.sub_stmt()?);
        Ok(Stmt::For {
            init,
            test,
            update,
            body,
            loc: self.loc_from(start),
        })
    }

    fn try_stmt(&mut self, start: u32) -> PResult<Stmt> {
        self.advance();
        let block = self.block_body()?;
        let mut param = None;
        let mut handler = None;
        if self.eat_word("catch") {
            if self.eat_punct("(") {
                let pat = self.pattern()?;
                let ty = self.annotation()?;
                self.expect_punct(")")?;
                param = Some((pat, ty));
            }
            handler = Some(self.block_body()?);
        }
        let finalizer = if self.eat_word("finally") {
            Some(self.block_body()?)
        } else {
            None
        };
        if handler.is_none() && finalizer.is_none() {
            return Err(self.err("'catch' or 'finally' expected"));
        }
        Ok(Stmt::Try {
            block,
            param,
            handler,
            finalizer,
            loc: self.loc_from(start),
        })
    }

    fn switch_stmt(&mut self, start: u32) -> PResult<Stmt> {
        self.advance();
        self.expect_punct("(")?;
        let disc = self.expr()?;
        self.expect_punct(")")?;
        self.expect_punct("{")?;
        let mut cases = Vec::new();
        while !self.eat_punct("}") {
            let test = if self.eat_word("default") {
                None
            } else {
                self.expect_word("case")?;
                Some(self.expr()?)
            };
            self.expect_punct(":")?;
            let mut body = Vec::new();
            while !self.is_word("case") && !self.is_word("default") && !self.is_punct("}") {
                if self.at_eof() {
                    return Err(self.err("'}' expected"));
                }
                body.push(self.list_stmt()?);
            }
            cases.push((test, body));
        }
        Ok(Stmt::Switch {
            disc,
            cases,
            loc: self.loc_from(start),
        })
    }

    fn module_specifier(&mut self) -> PResult<&str> {
        if !matches!(self.tok(), Tok::Str) {
            return Err(self.err("Module specifier expected"));
        }
        let t = *self.advance();
        Ok(t.text(self.src, &self.literals))
    }

    fn import_attributes(&mut self) -> PResult<()> {
        if (self.is_word("with") || self.is_word("assert")) && !self.nl_before_cur() {
            self.advance();
            let open = self.pos;
            let close = self
                .matching(open)
                .ok_or_else(|| self.err("'}' expected"))?;
            self.pos = close + 1;
        }
        Ok(())
    }

    fn import_decl(&mut self, start: u32) -> PResult<Stmt> {
        self.advance();
        let mut type_only = false;
        if self.ts()
            && self.is_word("type")
            && (self.is_ident_tok(1) && !self.peek_is_word(1, "from")
                || self.peek_is_punct(1, "{")
                || self.peek_is_punct(1, "*"))
        {
            self.advance();
            type_only = true;
        }
        if let Tok::Str = self.tok() {
            let from = self.take_text();
            self.import_attributes()?;
            self.semi()?;
            return Ok(Stmt::Import {
                names: Vec::new(),
                type_only,
                from,
                loc: self.loc_from(start),
            });
        }
        // `import x = require("y")` / `import x = A.B`.
        if self.is_ident_tok(0) && self.peek_is_punct(1, "=") {
            let (name, _) = self.ident()?;
            self.advance();
            self.expr()?;
            self.semi()?;
            let loc = self.loc_from(start);
            if type_only {
                // `import type x = require("y")` is erased like any type-only import.
                return Ok(Stmt::Import {
                    names: Vec::new(),
                    type_only: true,
                    from: String::new(),
                    loc,
                });
            }
            self.unsupported(
                loc.start,
                loc.end,
                "TypeScript import equals declaration is not supported in strip-only mode",
            );
            return Ok(Stmt::ImportEquals { name, loc });
        }
        let mut names = Vec::new();
        if self.is_ident_tok(0) {
            let (local, _) = self.ident()?;
            names.push(ImportName { local, type_only });
            self.eat_punct(",");
        }
        if self.eat_punct("*") {
            self.expect_word("as")?;
            let (local, _) = self.ident()?;
            names.push(ImportName { local, type_only });
        } else if self.eat_punct("{") {
            while !self.eat_punct("}") {
                let (local, item_type) = self.specifier()?;
                names.push(ImportName {
                    local: own_short(local),
                    type_only: type_only || item_type,
                });
                if !self.eat_punct(",") {
                    self.expect_punct("}")?;
                    break;
                }
            }
        }
        self.expect_word("from")?;
        let from = own_short(self.module_specifier()?);
        self.import_attributes()?;
        self.semi()?;
        Ok(Stmt::Import {
            names,
            type_only,
            from,
            loc: self.loc_from(start),
        })
    }

    /// An import/export specifier `[type] name [as alias]`, parsed the way tsc resolves the
    /// `type`/`as` ambiguities. Both callers only keep the local/exported
    /// name, so borrow that spelling after resolving a possible alias.
    fn specifier(&mut self) -> PResult<(&str, bool)> {
        let start = self.start();
        let name_like = |p: &Self, k: usize| matches!(p.peek(k), Tok::Ident | Tok::Str);
        let type_only = self.ts() && self.is_word("type")
            && if self.peek_is_word(1, "as") {
                // `type as` and `type as as x` name the type-only `as`.
                // `type as x` and `type as as` rename the value `type`.
                if self.peek_is_word(2, "as") { name_like(self, 3) } else { !name_like(self, 2) }
            } else {
                !self.peek_is_punct(1, ",") && !self.peek_is_punct(1, "}")
            };
        if type_only {
            self.advance();
        }
        let mut name = self.spec_name()?;
        if self.eat_word("as") {
            name = self.spec_name()?;
        }
        if type_only && self.plan.is_some() {
            let end = if self.is_punct(",") {
                self.cur().end
            } else {
                self.prev_end()
            };
            self.erase(start, end);
        }
        Ok((name.text(self.src, &self.literals), type_only))
    }

    fn spec_name(&mut self) -> PResult<Token> {
        match self.tok() {
            Tok::Str | Tok::Ident => Ok(*self.advance()),
            _ => Err(self.err("Identifier expected")),
        }
    }

    fn export_decl(&mut self, start: u32) -> PResult<Stmt> {
        self.advance();
        if self.eat_word("default") {
            let s = self.start();
            let stmt = if self.is_word("function")
                || (self.is_word("async") && self.peek_is_word(1, "function") && !self.peek_nl(1))
            {
                let is_async = self.is_word("async");
                Some(Stmt::Func(self.function(start, is_async, FnKind::Decl)?))
            } else if self.is_word("class") {
                Some(Stmt::Class(self.class(start, false, false, false)?))
            } else if self.is_word("abstract") && self.peek_is_word(1, "class") {
                self.advance();
                self.erase_from(s);
                Some(Stmt::Class(self.class(start, false, true, false)?))
            } else if self.ts() && self.is_word("interface") && self.is_ident_tok(1) {
                Some(self.interface_decl(s)?)
            } else {
                None
            };
            if let Some(stmt) = stmt {
                return Ok(Stmt::Export {
                    stmt: Box::new(stmt),
                    default: true,
                    loc: self.loc_from(start),
                });
            }
            let expr = self.assign()?;
            self.semi()?;
            self.anchor_expr(&expr, start);
            return Ok(Stmt::ExportDefaultExpr {
                expr,
                loc: self.loc_from(start),
            });
        }
        if self.ts() && self.eat_punct("=") {
            let expr = self.expr()?;
            self.semi()?;
            let loc = self.loc_from(start);
            self.unsupported(
                loc.start,
                loc.end,
                "TypeScript export assignment is not supported in strip-only mode",
            );
            return Ok(Stmt::ExportAssign { expr, loc });
        }
        if self.ts() && self.is_word("as") && self.peek_is_word(1, "namespace") {
            self.advance();
            self.advance();
            self.read_ident()?;
            self.semi()?;
            // Node leaves `export as namespace X` (a .d.ts-only UMD declaration) untouched.
            return Ok(Stmt::ExportNamed {
                names: Vec::new(),
                type_only: false,
                loc: self.loc_from(start),
            });
        }
        let type_only = self.ts()
            && self.is_word("type")
            && (self.peek_is_punct(1, "{") || self.peek_is_punct(1, "*"));
        if type_only {
            self.advance();
        }
        if self.eat_punct("*") {
            if self.eat_word("as") {
                match self.tok() {
                    Tok::Str => {
                        self.advance();
                    }
                    _ => {
                        self.read_ident()?;
                    }
                }
            }
            self.expect_word("from")?;
            self.module_specifier()?;
            self.import_attributes()?;
            self.semi()?;
            return Ok(Stmt::ExportNamed {
                names: Vec::new(),
                type_only,
                loc: self.loc_from(start),
            });
        }
        if self.eat_punct("{") {
            let mut names = Vec::new();
            while !self.eat_punct("}") {
                let (exported, type_only) = self.specifier()?;
                if !type_only {
                    names.push(own_short(exported));
                }
                if !self.eat_punct(",") {
                    self.expect_punct("}")?;
                    break;
                }
            }
            if self.eat_word("from") {
                self.module_specifier()?;
                self.import_attributes()?;
            }
            self.semi()?;
            return Ok(Stmt::ExportNamed {
                names,
                type_only,
                loc: self.loc_from(start),
            });
        }
        // `export <declaration>`: the declaration's own start is after `export`, but JSDoc
        // attaches to the whole statement.
        let inner_start = self.start();
        let stmt = if self.is_word("import") {
            self.import_decl(inner_start)?
        } else {
            self.stmt()?
        };
        match &stmt {
            Stmt::Func(id) => self.funcs[*id].doc_anchor = start,
            Stmt::Class(id) => self.classes[*id].doc_anchor = start,
            Stmt::Var { decls, .. } => {
                for d in decls {
                    if let Some(init) = &d.init {
                        self.anchor_expr(init, start);
                    }
                }
            }
            _ => {}
        }
        Ok(Stmt::Export {
            stmt: Box::new(stmt),
            default: false,
            loc: self.loc_from(start),
        })
    }

    fn type_alias(&mut self, start: u32) -> PResult<Stmt> {
        self.advance();
        let (name, _) = self.ident()?;
        let params = self.type_params_opt()?;
        self.expect_punct("=")?;
        let ty = self.ty()?;
        self.semi()?;
        Ok(Stmt::TypeAlias {
            name,
            params,
            ty,
            loc: self.loc_from(start),
        })
    }

    fn interface_decl(&mut self, start: u32) -> PResult<Stmt> {
        self.advance();
        let (name, _) = self.ident()?;
        let params = self.type_params_opt()?;
        let mut extends = Vec::new();
        if self.eat_word("extends") {
            loop {
                let ty = self.heritage_type()?;
                let more = self.eat_punct(",");
                push_node(&mut extends, ty, !more);
                if !more {
                    break;
                }
            }
        }
        let body = match self.object_type()? {
            Type::Object(o) => o,
            _ => ObjectType::default(),
        };
        Ok(Stmt::Interface {
            name,
            params,
            extends,
            body,
            loc: self.loc_from(start),
        })
    }

    fn enum_decl(&mut self, start: u32, declare: bool, is_const: bool) -> PResult<Stmt> {
        if !declare {
            let end = self.cur().end;
            self.unsupported(
                start,
                end,
                "TypeScript enum is not supported in strip-only mode",
            );
        }
        self.expect_word("enum")?;
        let (name, _) = self.ident()?;
        self.expect_punct("{")?;
        let mut members = Vec::new();
        while !self.eat_punct("}") {
            let m = match self.tok() {
                Tok::Str => self.take_text(),
                _ => self.ident()?.0,
            };
            let init = if self.eat_punct("=") {
                Some(self.assign()?)
            } else {
                None
            };
            members.push((m, init));
            if !self.eat_punct(",") {
                self.expect_punct("}")?;
                break;
            }
        }
        Ok(Stmt::Enum {
            name,
            members,
            is_const,
            declare,
            loc: self.loc_from(start),
        })
    }

    fn namespace(&mut self, start: u32, declare: bool) -> PResult<Stmt> {
        let global = self.is_word("global");
        let module_kw = self.is_word("module");
        if !global {
            self.advance(); // namespace / module
        }
        let string_name = matches!(self.tok(), Tok::Str);
        let name = match self.tok() {
            Tok::Str => self.take_text(),
            _ => {
                let mut n = self.ident()?.0;
                while self.eat_punct(".") {
                    n.push('.');
                    n.push_str(self.read_ident()?.0);
                }
                n
            }
        };
        let saved = self.ambient;
        self.ambient = saved || declare;
        let body = if self.is_punct("{") {
            self.block_body()
        } else {
            self.semi().map(|_| Vec::new())
        };
        self.ambient = saved;
        let body = body?;
        if module_kw && !string_name && self.ts() {
            // Rejected even in ambient context.
            let end = self.prev_end();
            if let Some(plan) = &mut self.plan {
                plan.unsupported.push((
                    start,
                    end,
                    "`module` keyword is not supported. Use `namespace` instead.",
                ));
            }
        } else if self.plan.is_some() && !declare && !global {
            let end = self.prev_end();
            if body.iter().any(|s| self.ns_concrete(s)) {
                self.unsupported(
                    start,
                    end,
                    "TypeScript namespace declaration is not supported in strip-only mode",
                );
            }
        }
        Ok(Stmt::Namespace {
            name,
            declare,
            body,
            loc: self.loc_from(start),
        })
    }

    fn declare(&mut self, start: u32) -> PResult<Stmt> {
        self.advance(); // declare
        let stmt = match self.word(0) {
            Some(w) => match w {
                "var" | "let" | "const" => {
                    if w == "const" && self.peek_is_word(1, "enum") {
                        self.advance();
                        return self.enum_decl(start, true, true);
                    }
                    return self.var_stmt(start, true);
                }
                "function" | "async" => {
                    let is_async = w == "async";
                    let id = self.function(start, is_async, FnKind::Decl)?;
                    self.funcs[id].declare = true;
                    Stmt::Func(id)
                }
                "class" => Stmt::Class(self.class(start, false, false, true)?),
                "abstract" => {
                    self.advance();
                    Stmt::Class(self.class(start, false, true, true)?)
                }
                "enum" => return self.enum_decl(start, true, false),
                "namespace" | "module" | "global" => return self.namespace(start, true),
                "type" => return self.type_alias(start),
                "interface" => return self.interface_decl(start),
                _ => return Err(self.err("Declaration expected after 'declare'")),
            },
            _ => return Err(self.err("Declaration expected after 'declare'")),
        };
        Ok(stmt)
    }

    // ----- functions -----------------------------------------------------------------------

    /// `function` declarations and expressions; the cursor is at `async` or `function`.
    fn function(&mut self, anchor: u32, is_async: bool, kind: FnKind) -> PResult<FnId> {
        let start = self.start();
        if is_async {
            self.advance();
        }
        self.expect_word("function")?;
        let is_generator = self.eat_punct("*");
        let id = self.reserve_fn(kind, start);
        let name = if self.is_ident_tok(0) || self.is_word("yield") || self.is_word("await") {
            Some(self.ident()?.0)
        } else {
            None
        };
        self.funcs[id].name = name;
        self.funcs[id].doc_anchor = anchor;
        self.function_rest(id, is_async, is_generator)?;
        Ok(id)
    }

    /// Type parameters, parameters, return type and body.
    fn function_rest(&mut self, id: FnId, is_async: bool, is_generator: bool) -> PResult<()> {
        let type_params = self.type_params_opt()?;
        self.fn_stack.push(id);
        let (sg, sa) = (self.in_generator, self.in_async);
        self.in_generator = is_generator;
        self.in_async = is_async;
        let result = (|| {
            let (this_type, params) = self.params()?;
            let (ret, predicate) = self.return_annotation()?;
            let body = if self.is_punct("{") {
                let saved = self.no_in;
                self.no_in = false;
                let b = self.block_body();
                self.no_in = saved;
                Some(Body::Block(b?))
            } else if self.ts() {
                // Overload signature, `declare function`, or abstract method.
                self.semi()?;
                None
            } else {
                return Err(self.err("'{' expected"));
            };
            Ok((this_type, params, ret, predicate, body))
        })();
        self.fn_stack.pop();
        self.in_generator = sg;
        self.in_async = sa;
        let (this_type, params, ret, predicate, body) = result?;
        let end = self.prev_end();
        let f = &mut self.funcs[id];
        f.is_async = is_async;
        f.is_generator = is_generator;
        f.type_params = type_params;
        f.this_type = this_type;
        f.params = params;
        f.ret = ret;
        f.predicate = predicate;
        f.body = body;
        f.end = end;
        f.loc.end = end;
        Ok(())
    }

    /// `( params )`, returning a TS `this` parameter separately.
    fn params(&mut self) -> PResult<(Option<Type>, Vec<ParamNode>)> {
        self.parameter_list(std::convert::identity)
    }

    /// Signature types retain just the name, type and calling convention.
    /// Build their final vector as we parse, without storing a second list
    /// of patterns, source ranges and initializer trees first.
    fn signature_params(&mut self) -> PResult<(Option<Type>, Vec<Param>)> {
        self.parameter_list(|p| Param {
            name: match p.pat {
                Pattern::Ident { name, .. } => name,
                Pattern::Destructure { .. } => "_".into(),
            },
            ty: p.ty.unwrap_or(Type::Any),
            optional: p.optional || p.default.is_some(),
            rest: p.rest,
        })
    }

    fn parameter_list<T>(&mut self, map: impl Fn(ParamNode) -> T) -> PResult<(Option<Type>, Vec<T>)> {
        self.expect_punct("(")?;
        let mut this_type = None;
        let mut params = Vec::new();
        while !self.eat_punct(")") {
            if self.is_punct("@") {
                self.decorators()?;
            }
            let start = self.start();
            let mut property = false;
            while self.ts()
                && matches!(self.word(0), Some("public" | "private" | "protected" | "readonly" | "override"))
                && (self.is_ident_tok(1)
                    || self.peek_is_punct(1, "{")
                    || self.peek_is_punct(1, "["))
            {
                self.advance();
                property = true;
            }
            if property {
                let end = self.prev_end();
                self.unsupported(
                    start,
                    end,
                    "TypeScript parameter property is not supported in strip-only mode",
                );
            }
            if self.ts() && self.is_word("this") && (self.peek_is_punct(1, ":")) {
                // `this: T,` is erased with its comma.
                self.advance();
                self.advance();
                this_type = Some(self.ty()?);
                let end = self.prev_end();
                if self.eat_punct(",") {
                    self.erase_from(start);
                    continue;
                }
                self.erase(start, end);
            } else {
                let rest = self.eat_punct("...");
                let pat = self.pattern()?;
                let optional = self.eat_erased("?");
                let ty = self.annotation()?;
                let default = if self.eat_punct("=") {
                    Some(self.assign()?)
                } else {
                    None
                };
                let param = ParamNode {
                    pat,
                    ty,
                    optional,
                    rest,
                    default,
                    property,
                    loc: self.loc_from(start),
                };
                push_node(&mut params, map(param), self.is_punct(")"));
            }
            if !self.eat_punct(",") {
                self.expect_punct(")")?;
                break;
            }
        }
        Ok((this_type, params))
    }

    /// `: ReturnType` after a parameter list, if present, erased.
    fn return_annotation(&mut self) -> PResult<(Option<Type>, Option<Predicate>)> {
        if !self.ts() || !self.is_punct(":") {
            return Ok((None, None));
        }
        let start = self.start();
        self.advance();
        let r = self.return_type()?;
        self.erase_from(start);
        Ok(r)
    }

    /// A return type annotation, with type predicates.
    fn return_type(&mut self) -> PResult<(Option<Type>, Option<Predicate>)> {
        let param_like = |p: &Self, k: usize| p.is_ident_tok(k) || p.peek_is_word(k, "this");
        if self.is_word("asserts") && param_like(self, 1) && !self.peek_nl(1) {
            self.advance();
            let param = self.ident()?.0;
            let ty = if self.eat_word("is") {
                Some(self.ty()?)
            } else {
                None
            };
            return Ok((
                Some(Type::Void),
                Some(Predicate {
                    param,
                    ty,
                    asserts: true,
                }),
            ));
        }
        if param_like(self, 0) && self.peek_is_word(1, "is") && !self.peek_nl(1) {
            let param = self.ident()?.0;
            self.advance();
            let ty = self.ty()?;
            return Ok((
                Some(Type::Boolean),
                Some(Predicate {
                    param,
                    ty: Some(ty),
                    asserts: false,
                }),
            ));
        }
        Ok((Some(self.ty()?), None))
    }

    /// Binding patterns: identifiers, object and array destructuring.
    fn pattern(&mut self) -> PResult<Pattern> {
        let start = self.start();
        if self.is_punct("{") || self.is_punct("[") {
            let mut names = Vec::new();
            let mut defaults = Vec::new();
            self.destructure(&mut names, &mut defaults)?;
            return Ok(Pattern::Destructure {
                names,
                defaults,
                loc: self.loc_from(start),
            });
        }
        let (name, loc) = self.binding_ident()?;
        Ok(Pattern::Ident { name, loc })
    }

    fn destructure(
        &mut self,
        names: &mut Vec<(String, Loc)>,
        defaults: &mut Vec<Expr>,
    ) -> PResult<()> {
        let object = self.is_punct("{");
        self.advance();
        let close = if object { "}" } else { "]" };
        while !self.eat_punct(close) {
            if !object && self.is_punct(",") {
                self.advance();
                continue;
            }
            let rest = self.eat_punct("...");
            if object && !rest {
                // key [: pattern] [= default]
                let key_is_ident = self.is_ident_tok(0) && !self.peek_is_punct(1, ":");
                if key_is_ident {
                    let (n, l) = self.ident()?;
                    names.push((n, l));
                } else {
                    self.prop_key()?;
                    self.expect_punct(":")?;
                    self.binding_elem(names, defaults)?;
                }
            } else {
                self.binding_elem(names, defaults)?;
            }
            if self.eat_punct("=") {
                defaults.push(self.assign()?);
            }
            if !self.eat_punct(",") {
                self.expect_punct(close)?;
                break;
            }
        }
        Ok(())
    }

    fn binding_elem(
        &mut self,
        names: &mut Vec<(String, Loc)>,
        defaults: &mut Vec<Expr>,
    ) -> PResult<()> {
        if self.is_punct("{") || self.is_punct("[") {
            self.nested(|p| p.destructure(names, defaults))
        } else {
            let (n, l) = self.binding_ident()?;
            names.push((n, l));
            Ok(())
        }
    }

    // ----- classes -------------------------------------------------------------------------

    fn decorators(&mut self) -> PResult<()> {
        while self.eat_punct("@") {
            let mut e = self.primary()?;
            self.nested(|p| p.call_member(&mut e, false))?;
        }
        Ok(())
    }

    fn class(
        &mut self,
        anchor: u32,
        is_expr: bool,
        is_abstract: bool,
        declare: bool,
    ) -> PResult<ClassId> {
        let start = self.start();
        self.expect_word("class")?;
        let id = self.classes.len();
        self.classes.push(ClassNode {
            id,
            name: None,
            start,
            end: start,
            doc_anchor: anchor,
            type_params: Vec::new(),
            extends: None,
            extends_args: Vec::new(),
            implements: Vec::new(),
            members: Vec::new(),
            is_abstract,
            declare,
            is_expr,
            parent_fn: self.fn_stack.last().copied(),
        });
        if self.is_ident_tok(0) && !self.is_word("implements") && !(self.is_word("extends")) {
            self.classes[id].name = Some(self.ident()?.0);
        }
        self.classes[id].type_params = self.type_params_opt()?;
        if self.eat_word("extends") {
            // ClassHeritage is a LeftHandSideExpression: calls are allowed (mixins).
            let mut base = self.primary()?;
            self.call_member(&mut base, false)?;
            self.classes[id].extends = Some(base);
            if self.ts() && self.is_punct("<") {
                self.classes[id].extends_args = self.type_args()?;
            }
        }
        if self.ts() && self.is_word("implements") {
            let start = self.start();
            self.advance();
            loop {
                let t = self.heritage_type()?;
                let more = self.eat_punct(",");
                push_node(&mut self.classes[id].implements, t, !more);
                if !more {
                    break;
                }
            }
            self.erase_from(start);
        }
        self.expect_punct("{")?;
        let mut members = Vec::new();
        while !self.eat_punct("}") {
            if self.at_eof() {
                return Err(self.err("'}' expected"));
            }
            if let Some(m) = self.class_member(id)? {
                push_node(&mut members, m, self.is_punct("}"));
            }
        }
        let end = self.prev_end();
        let c = &mut self.classes[id];
        c.members = members;
        c.end = end;
        Ok(id)
    }

    /// Whether the token at offset `k` ends a member name (so a modifier word there is really
    /// the member's name).
    fn member_name_ends(&self, k: usize) -> bool {
        matches!(
            self.peek(k),
            Tok::Punct(
                Punct::LParen | Punct::Assign | Punct::Semi | Punct::Colon | Punct::Question
                     | Punct::Bang | Punct::RBrace | Punct::Lt
            ) | Tok::Eof
        ) || self.peek_nl(k)
    }

    fn prop_key(&mut self) -> PResult<(PropKey, bool)> {
        Ok(match self.tok() {
            Tok::Ident | Tok::Private => (PropKey::Ident(self.take_text()), false),
            Tok::Str | Tok::BigInt => (PropKey::Str(self.take_text()), false),
            Tok::Num { .. } => (PropKey::Num(self.take_number()), false),
            Tok::Punct(Punct::LBracket) => {
                self.advance();
                let saved = self.no_in;
                self.no_in = false;
                let e = self.assign();
                self.no_in = saved;
                let e = e?;
                self.expect_punct("]")?;
                (PropKey::Computed(Box::new(e)), true)
            }
            _ => return Err(self.err("Property name expected")),
        })
    }

    fn class_member(&mut self, class: ClassId) -> PResult<Option<Member>> {
        if self.eat_punct(";") {
            return Ok(None);
        }
        let anchor = self.start();
        let anchor_idx = self.pos;
        let m = self.class_member_inner(class, anchor)?;
        if let Some((m, erase_whole)) = m {
            if erase_whole && self.plan.is_some() {
                self.erase_from(anchor);
                // `a = 1 \n declare b: T \n [k] = 2`: without a `;` the field initializer would
                // run into the next member. (Node emits nothing here and breaks such classes;
                // this is a deliberate difference.)
                let next_hazard = self.is_punct("[")
                    || self.is_punct("*")
                    || matches!(self.word(0), Some("in" | "instanceof"));
                let check_hazard = self.ts() && next_hazard;
                if let Some(plan) = &mut self.plan {
                    plan.semis.retain(|&s| s != anchor);
                    if !check_hazard {
                        return Ok(Some(m));
                    }
                    let erased = |at: u32| plan.erase.iter().any(|&(s, e)| s <= at && at < e);
                    let mut k = anchor_idx;
                    while k > 0 && erased(self.toks[k - 1].start) {
                        k -= 1;
                    }
                    if k > 0 && !matches!(self.toks[k - 1].tok, Tok::Punct(
                        Punct::Semi | Punct::LBrace | Punct::RBrace
                    )) {
                        plan.semis.push(anchor);
                    }
                }
            }
            return Ok(Some(m));
        }
        Ok(None)
    }

    /// A class member, and whether it is TypeScript-only (index signatures, `declare` fields,
    /// abstract members, overload signatures), which the strip erases whole.
    fn class_member_inner(
        &mut self,
        class: ClassId,
        anchor: u32,
    ) -> PResult<Option<(Member, bool)>> {
        let decorated = self.is_punct("@");
        if decorated {
            self.decorators()?;
        }
        let mut is_static = false;
        let mut is_abstract = false;
        let mut readonly = false;
        let mut declare = false;
        let mut accessor = false;
        // The member starts with an erased modifier (`private [k]`, `public *g()`): Node puts
        // a `;` there so the previous field cannot swallow what follows.
        let lead_erased = self.plan.is_some() && !decorated
            && matches!(self.word(0), Some("public" | "private" | "protected" | "readonly" | "abstract" | "override" | "declare"))
            && !self.member_name_ends(1);
        while let Some(w) = self.word(0) {
            if !MEMBER_MODIFIERS.contains(&w) || self.member_name_ends(1) {
                break;
            }
            if w == "static" && self.peek_is_punct(1, "{") {
                break;
            }
            match w {
                "static" => is_static = true,
                "abstract" => is_abstract = true,
                "readonly" => readonly = true,
                "declare" => declare = true,
                "accessor" => accessor = true,
                _ => {}
            }
            let erase = !matches!(w, "static" | "accessor");
            let t = self.advance_loc();
            if erase {
                self.erase(t.start, t.end);
            }
        }
        if self.is_word("static") && self.peek_is_punct(1, "{") {
            // A static block has no `FnSource` in the engine, so it is not a keyed function;
            // functions nested in it keep the enclosing function as their parent.
            let start = self.start();
            self.advance();
            let (sa, sg) = (self.in_async, self.in_generator);
            self.in_async = false;
            self.in_generator = false;
            let body = self.block_body();
            self.in_async = sa;
            self.in_generator = sg;
            return Ok(Some((
                Member::StaticBlock(body?, self.loc_from(start)),
                false,
            )));
        }
        // Index signature.
        if self.ts() && self.is_punct("[") && self.is_ident_tok(1) && self.peek_is_punct(2, ":") {
            let start = self.start();
            self.advance();
            self.advance();
            self.advance();
            self.ty()?;
            self.expect_punct("]")?;
            if self.eat_punct(":") {
                self.ty()?;
            }
            self.semi()?;
            return Ok(Some((Member::Index(self.loc_from(start)), true)));
        }
        let member_start = self.start();
        let mut kind = FnKind::Method;
        if (self.is_word("get") || self.is_word("set"))
            && !self.member_name_ends(1)
            && !self.peek_is_punct(1, "*")
        {
            kind = if self.is_word("get") {
                FnKind::Getter
            } else {
                FnKind::Setter
            };
            self.advance();
        }
        let is_async = self.is_word("async") && !self.member_name_ends(1) && !self.peek_nl(1);
        if is_async {
            self.advance();
        }
        let is_generator = self.eat_punct("*");
        let (key, computed) = self.prop_key()?;
        if lead_erased
            && !is_static
            && !accessor
            && (computed
                || is_generator
                || matches!(&key, PropKey::Ident(n) if n == "in" || n == "instanceof"))
        {
            self.insert_semi(anchor);
        }
        let name = key.into_static_name().unwrap_or_else(|| "[computed]".into());
        let optional = self.eat_erased("?");
        if self.is_punct("(") || (self.ts() && self.is_punct("<")) {
            if kind == FnKind::Method && !is_static && name == "constructor" && !computed {
                kind = FnKind::Constructor;
            }
            let id = self.reserve_fn(kind, member_start);
            let f = &mut self.funcs[id];
            f.name = Some(name.clone());
            f.doc_anchor = anchor;
            f.class = Some(class);
            f.is_static = is_static;
            f.loc.start = anchor;
            self.function_rest(id, is_async, is_generator)?;
            let _ = optional;
            let bodiless = self.funcs[id].body.is_none();
            return Ok(Some((
                Member::Method {
                    name,
                    computed,
                    func: id,
                    is_static,
                    is_abstract,
                },
                bodiless || is_abstract,
            )));
        }
        let definite = self.eat_erased("!");
        let ty = self.annotation()?;
        let init = if self.eat_punct("=") {
            // A field initializer is its own function-like scope; `this` is the instance.
            let saved = self.no_in;
            self.no_in = false;
            let e = self.assign();
            self.no_in = saved;
            Some(e?)
        } else {
            None
        };
        self.semi()?;
        Ok(Some((
            Member::Field {
                name,
                computed,
                loc: self.loc_from(member_start),
                ty,
                optional,
                definite,
                readonly,
                is_static,
                declare,
                accessor,
                init,
                doc_anchor: anchor,
            },
            declare || is_abstract,
        )))
    }

    // ----- expressions ---------------------------------------------------------------------

    #[inline]
    fn expr(&mut self) -> PResult<Expr> {
        self.expression(Goal::Sequence)
    }

    #[inline]
    fn assign(&mut self) -> PResult<Expr> {
        self.expression(Goal::Assignment)
    }

    #[inline]
    fn unary(&mut self) -> PResult<Expr> {
        self.expression(Goal::Unary)
    }

    #[inline]
    fn primary(&mut self) -> PResult<Expr> {
        self.expression(Goal::Primary)
    }

    fn sequence(&mut self, start: u32, first: Expr) -> PResult<Expr> {
        let mut items = vec![first];
        while self.eat_punct(",") {
            items.push(self.assign()?);
        }
        Ok(Expr {
            kind: ExprKind::Seq(items),
            loc: self.loc_from(start),
        })
    }

    /// Compose adjacent greater-than and equals tokens only in operator position.
    /// The same tokens can close several nested type arguments in type position.
    #[inline]
    fn punct_op(&self, p: Punct) -> (Punct, u8) {
        if p != Punct::Gt {
            return (p, 1);
        }
        let adjacent = |k: usize, p: Punct| {
            let t = self.peek_tok(k);
            matches!(t.tok, Tok::Punct(q) if q == p) && t.start == self.peek_tok(k - 1).end
        };
        if adjacent(1, Punct::Gt) {
            if adjacent(2, Punct::Gt) {
                if adjacent(3, Punct::Assign) {
                    return (Punct::UShrAssign, 4);
                }
                return (Punct::UShr, 3);
            }
            if adjacent(2, Punct::Assign) {
                return (Punct::ShrAssign, 3);
            }
            return (Punct::Shr, 2);
        }
        if adjacent(1, Punct::Assign) {
            return (Punct::GtEq, 2);
        }
        (Punct::Gt, 1)
    }

    #[inline]
    fn ends_assignment(t: &Tok) -> bool {
        matches!(
            t,
            Tok::Punct(
                Punct::RParen | Punct::RBracket | Punct::RBrace
                    | Punct::Comma | Punct::Semi | Punct::Colon
            ) | Tok::Eof
        )
    }

    fn expression(&mut self, goal: Goal) -> PResult<Expr> {
        // On failure the parse ends or try_parse restores the saved state.
        let saved = self.enter()?;
        let start = self.start();
        let assignment = matches!(goal, Goal::Assignment | Goal::Sequence);
        let mut value;
        'operand: {
            if assignment {
                let allow_ret = !std::mem::take(&mut self.no_ret_arrow);
                let maybe_arrow = match self.tok() {
                    Tok::Ident => self.peek_is_punct(1, "=>") || self.is_word("async"),
                    Tok::Punct(Punct::LParen) => true,
                    Tok::Punct(Punct::Lt) => self.ts(),
                    _ => false,
                };
                if maybe_arrow {
                    if let Some(arrow) = self.try_arrow(allow_ret)? {
                        value = arrow;
                        break 'operand;
                    }
                }
                if self.in_generator && self.is_word("yield") {
                    value = self.yield_expr(start)?;
                    break 'operand;
                }
            }

            // Prefix operators consume their own unary operand, including
            // all of its calls and postfixes. A primary has no tails here.
            let mut postfix = goal != Goal::Primary;
            let kind = match *self.tok() {
                Tok::Num { .. } => ExprKind::Num(self.take_number()),
                Tok::Str => ExprKind::Str(self.take_text()),
                Tok::BigInt => ExprKind::BigInt(self.take_text()),
                Tok::Private => ExprKind::Ident(self.take_text()),
                Tok::Regex => {
                    self.advance();
                    ExprKind::Regex
                }
                Tok::Ident => {
                    let word = self.text();
                    match Keyword::from_word(word) {
                        None if postfix && word == "await" && self.await_prefix() => {
                            postfix = false;
                            self.advance();
                            ExprKind::Await(Box::new(self.unary()?))
                        }
                        Some(kw @ (Keyword::Typeof | Keyword::Void | Keyword::Delete)) if postfix => {
                            postfix = false;
                            self.prefix(kw.as_str(), false)?
                        }
                        Some(Keyword::New) if postfix => self.new_expr(false)?.kind,
                        None if word == "async" && self.peek_is_word(1, "function") && !self.peek_nl(1) => {
                            ExprKind::Func(self.function(start, true, FnKind::Expr)?)
                        }
                        None | Some(Keyword::New) => {
                            let name = own_short(word);
                            self.advance();
                            ExprKind::Ident(name)
                        }
                        Some(Keyword::This) => {
                            self.advance();
                            ExprKind::This
                        }
                        Some(Keyword::Super) => {
                            self.advance();
                            ExprKind::Super
                        }
                        Some(Keyword::Null) => {
                            self.advance();
                            ExprKind::Null
                        }
                        Some(kw @ (Keyword::True | Keyword::False)) => {
                            self.advance();
                            ExprKind::Bool(kw == Keyword::True)
                        }
                        Some(Keyword::Function) => ExprKind::Func(self.function(start, false, FnKind::Expr)?),
                        Some(Keyword::Class) => ExprKind::Class(self.class(start, true, false, false)?),
                        Some(Keyword::Import) => self.import_expr()?,
                        Some(_) => return Err(self.err(format_args!("Unexpected keyword '{word}'"))),
                    }
                }
                Tok::Punct(p @ (Punct::Bang | Punct::Tilde | Punct::Plus | Punct::Minus
                    | Punct::Inc | Punct::Dec)) if postfix => {
                    postfix = false;
                    self.prefix(p.as_str(), matches!(p, Punct::Inc | Punct::Dec))?
                }
                Tok::Punct(Punct::Lt) if postfix && self.ts() => {
                    postfix = false;
                    self.type_assertion()?
                }
                Tok::Punct(Punct::LParen) => self.grouped(start)?,
                Tok::Punct(Punct::LBracket) => self.array_literal()?,
                Tok::Punct(Punct::LBrace) => self.object_literal()?,
                Tok::Punct(Punct::At) => {
                    self.decorators()?;
                    ExprKind::Class(self.class(start, true, false, false)?)
                }
                Tok::Punct(Punct::Slash | Punct::DivAssign) => {
                    // In operand position a slash starts a regular expression.
                    self.relex(true)?;
                    if !matches!(self.tok(), Tok::Regex) {
                        return Err(self.err("Unterminated regular expression"));
                    }
                    self.advance();
                    ExprKind::Regex
                }
                Tok::Template { .. } => ExprKind::Template(self.template()?),
                _ => return Err(self.err("Expression expected")),
            };
            value = Expr { kind, loc: self.loc_from(start) };
            if !Self::ends_assignment(self.tok()) {
                if postfix {
                    self.postfix_tail(&mut value)?;
                }
                if assignment && !Self::ends_assignment(self.tok()) {
                    self.assignment_tail(&mut value)?;
                }
            }
        }
        if goal == Goal::Sequence && self.is_punct(",") {
            value = self.sequence(start, value)?;
        }
        self.nesting = saved;
        if self.exhausted.is_some() {
            return Err(self.too_deep());
        }
        Ok(value)
    }

    fn yield_expr(&mut self, start: u32) -> PResult<Expr> {
        self.advance();
        self.eat_punct("*");
        let arg = if self.nl_before_cur()
            || Self::ends_assignment(self.tok())
            || (self.is_word("in") && self.no_in)
        {
            None
        } else {
            Some(Box::new(self.assign()?))
        };
        Ok(Expr {
            kind: ExprKind::Yield(arg),
            loc: self.loc_from(start),
        })
    }

    fn assignment_tail(&mut self, target: &mut Expr) -> PResult<()> {
        if let Some(op) = self.infix()? {
            let _ = self.binary_tail(target, 0, op)?;
        }
        if self.eat_punct("?") {
            self.conditional_tail(target)?;
        }
        let Tok::Punct(p) = self.tok() else { return Ok(()) };
        let (op, n) = self.punct_op(*p);
        if op.is_assignment() {
            self.pos += usize::from(n);
            let value = self.assign()?;
            if op == Punct::Assign && matches!(target.kind, ExprKind::Object(_) | ExprKind::Array(_)) {
                target.kind = ExprKind::Unsupported("destructuring assignment");
            }
            target.kind = ExprKind::Assign {
                op: op.as_str(),
                target: self.operand(target)?,
                value: Box::new(value),
            };
            target.loc = self.loc_from(target.loc.start);
        }
        Ok(())
    }

    /// Avoid looking for a closing parenthesis in a grouped expression like
    /// ((a + b) * c). Leave decorators, binding patterns and TS modifiers to params().
    fn may_start_params(&self, k: usize) -> bool {
        match self.peek(k) {
            Tok::Punct(
                Punct::RParen | Punct::Ellipsis | Punct::At | Punct::LBrace | Punct::LBracket
            ) => true,
            Tok::Ident => match self.peek(k + 1) {
                Tok::Punct(
                    Punct::RParen | Punct::Comma | Punct::Assign | Punct::Colon | Punct::Question
                ) => true,
                Tok::Ident | Tok::Punct(Punct::LBrace | Punct::LBracket) => self.ts(),
                _ => false,
            },
            _ => false,
        }
    }

    /// Arrow functions (`x =>`, `async x =>`, `(…) =>`, `(…): T =>`, `<T>(…) =>`).
    fn try_arrow(&mut self, allow_ret: bool) -> PResult<Option<Expr>> {
        let start = self.start();
        let initial_pos = self.pos;
        let is_async = self.is_word("async")
            && !self.peek_nl(1)
            && (self.peek_is_punct(1, "(")
                || (self.ts() && self.peek_is_punct(1, "<"))
                || (self.peek_is_punct(2, "=>") && self.is_ident_tok(1)));
        let k = usize::from(is_async);
        // `x => …`
        if self.peek_is_punct(k + 1, "=>") && !self.peek_nl(k + 1) && self.is_ident_tok(k) {
            if is_async {
                self.advance();
            }
            let id = self.reserve_fn(FnKind::Arrow, start);
            let (name, loc) = self.ident()?;
            self.advance(); // =>
            self.funcs[id].params = vec![ParamNode {
                pat: Pattern::Ident { name, loc },
                ty: None,
                optional: false,
                rest: false,
                default: None,
                property: false,
                loc,
            }];
            return self.arrow_body(id, is_async, start).map(Some);
        }
        let open = self.pos + k;
        let candidate = match &self.toks[open].tok {
            Tok::Punct(Punct::LParen) if self.may_start_params(k + 1) => self.matching(open).is_some_and(|close| {
                let next = &self.toks[(close + 1).min(self.toks.len() - 1)];
                (matches!(next.tok, Tok::Punct(Punct::Arrow)) && !next.nl_before)
                    || (self.ts() && matches!(next.tok, Tok::Punct(Punct::Colon)))
            }),
            Tok::Punct(Punct::Lt) => self.ts(),
            _ => false,
        };
        if !candidate {
            return Ok(None);
        }
        let initial_classes = self.classes.len();
        let head = self.try_parse(|p| {
            if is_async {
                p.advance();
            }
            let id = p.reserve_fn(FnKind::Arrow, start);
            let type_params = p.type_params_opt()?;
            // The engine's arrow source starts at `async` or at the parameter list; type
            // parameters are blanked by the strip.
            if !is_async {
                p.funcs[id].start = p.start();
            }
            p.fn_stack.push(id);
            let (sa, sg) = (p.in_async, p.in_generator);
            p.in_async = is_async;
            p.in_generator = false;
            let r = (|| {
                let (this_type, params) = p.params()?;
                let close = p.plan.as_ref().and_then(|_| p.pos.checked_sub(1));
                let (ret, predicate) = p.return_annotation()?;
                if !p.is_punct("=>") || p.nl_before_cur() {
                    return Err(p.err("'=>' expected"));
                }
                if let (Some(k), true) = (close, ret.is_some() && p.ts()) {
                    let (cs, ce) = (p.toks[k].start, p.toks[k].end);
                    let arrow = p.start();
                    let between = &p.src[ce as usize..arrow as usize];
                    if between.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
                        let last_end = p.toks[p.pos - 1].end as usize;
                        let last = p.src[..last_end]
                            .char_indices()
                            .next_back()
                            .map_or(0, |c| c.0);
                        p.erase(cs, ce);
                        if let Some(plan) = &mut p.plan {
                            plan.parens.push(last as u32);
                        }
                    }
                }
                p.advance();
                Ok((this_type, params, ret, predicate))
            })();
            p.fn_stack.pop();
            p.in_async = sa;
            p.in_generator = sg;
            let (this_type, params, ret, predicate) = r?;
            let f = &mut p.funcs[id];
            f.type_params = type_params;
            f.this_type = this_type;
            f.params = params;
            f.ret = ret;
            f.predicate = predicate;
            Ok(id)
        });
        match head {
            Some(id) if !allow_ret && self.funcs[id].ret.is_some() => {
                // `c ? (x): T => y : z`: only an arrow when a `:` follows its body.
                let fstart = self.funcs[id].start;
                let arrow = self.try_parse(|p| {
                    let e = p.arrow_body(id, is_async, fstart)?;
                    if p.is_punct(":") {
                        Ok(e)
                    } else {
                        Err(p.err("':' expected"))
                    }
                });
                if arrow.is_none() {
                    // The abandoned head can contain classes in parameter defaults
                    // whose methods refer to its provisional function IDs.
                    self.pos = initial_pos;
                    self.funcs.truncate(id);
                    self.classes.truncate(initial_classes);
                    if let Some(plan) = &mut self.plan {
                        plan.erase.retain(|&(s, _)| s < start);
                        plan.semis.retain(|&s| s < start);
                        plan.unsupported.retain(|&(s, _, _)| s < start);
                        plan.parens.retain(|&s| s < start);
                    }
                }
                Ok(arrow)
            }
            Some(id) => {
                let fstart = self.funcs[id].start;
                self.arrow_body(id, is_async, fstart).map(Some)
            }
            None => Ok(None),
        }
    }

    fn arrow_body(&mut self, id: FnId, is_async: bool, start: u32) -> PResult<Expr> {
        self.fn_stack.push(id);
        let (sa, sg) = (self.in_async, self.in_generator);
        self.in_async = is_async;
        self.in_generator = false;
        let body = if self.is_punct("{") {
            let saved = self.no_in;
            self.no_in = false;
            let b = self.block_body();
            self.no_in = saved;
            b.map(Body::Block)
        } else {
            self.assign().map(|e| Body::Expr(Box::new(e)))
        };
        self.fn_stack.pop();
        self.in_async = sa;
        self.in_generator = sg;
        let body = body?;
        let end = self.prev_end();
        let f = &mut self.funcs[id];
        f.is_async = is_async;
        f.body = Some(body);
        f.end = end;
        f.loc = Loc {
            start: f.loc.start.min(start),
            end,
        };
        Ok(Expr {
            kind: ExprKind::Func(id),
            loc: Loc { start, end },
        })
    }

    /// Reuse the caller's slot for the parent node. Only the child moves,
    /// into the box required by the AST. The caller immediately sets its new kind.
    #[inline(always)]
    fn operand(&mut self, e: &mut Expr) -> PResult<Box<Expr>> {
        self.link()?;
        Ok(Box::new(Expr {
            kind: std::mem::replace(&mut e.kind, ExprKind::Null),
            loc: e.loc,
        }))
    }

    fn conditional_tail(&mut self, test: &mut Expr) -> PResult<()> {
        let saved = self.no_in;
        self.no_in = false;
        self.no_ret_arrow = true;
        let cons = self.assign();
        self.no_ret_arrow = false;
        self.no_in = saved;
        let cons = cons?;
        self.expect_punct(":")?;
        let alt = self.assign()?;
        test.kind = ExprKind::Cond {
            test: self.operand(test)?,
            cons: Box::new(cons),
            alt: Box::new(alt),
        };
        test.loc = self.loc_from(test.loc.start);
        Ok(())
    }

    #[inline(always)]
    fn infix(&mut self) -> PResult<Option<Infix>> {
        if matches!(self.tok(), Tok::Regex) {
            // In operator position a slash is a division.
            self.relex(false)?;
        }
        let (op, width) = match *self.tok() {
            Tok::Punct(p) => {
                let (p, width) = self.punct_op(p);
                (BinaryOp::Punct(p), width)
            }
            Tok::Ident => match self.cur().ident_bytes(self.src, &self.literals) {
                b"instanceof" => (BinaryOp::Instanceof, 1),
                b"in" if !self.no_in => (BinaryOp::In, 1),
                b"as" if self.ts() && !self.nl_before_cur() => return Ok(Some(Infix::As)),
                b"satisfies" if self.ts() && !self.nl_before_cur() => return Ok(Some(Infix::Satisfies)),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        Ok(op.precedence().map(|prec| Infix::Binary { op, width, prec }))
    }

    /// The left operand is complete. Recurse only when a following operator
    /// belongs to the right operand, including right-associative powers.
    fn binary_tail(&mut self, left: &mut Expr, min_prec: u8, mut op: Infix) -> PResult<Option<Infix>> {
        loop {
            let next = match op {
                Infix::As | Infix::Satisfies => {
                    self.type_relation(left, matches!(op, Infix::As))?;
                    self.infix()?
                }
                Infix::Binary { op, width, prec } => {
                    // infix() recognized this many adjacent non-EOF tokens.
                    self.pos += usize::from(width);
                    let mut right = Box::new(self.unary()?);
                    let rhs = op.rhs_precedence(prec);
                    let next = match self.infix()? {
                        Some(next) if next.precedence() >= rhs => {
                            self.nested(|p| p.binary_tail(&mut right, rhs, next))?
                        }
                        next => next,
                    };
                    left.kind = ExprKind::Binary {
                        op: op.as_str(),
                        left: self.operand(left)?,
                        right,
                    };
                    next
                }
            };
            left.loc = self.loc_from(left.loc.start);
            match next {
                Some(next) if next.precedence() >= min_prec => op = next,
                _ => return Ok(next),
            }
        }
    }

    fn type_relation(&mut self, left: &mut Expr, is_as: bool) -> PResult<()> {
        let as_start = self.start();
        self.advance();
        left.kind = if is_as {
            let ty = if self.eat_word("const") { None } else { Some(self.ty()?) };
            ExprKind::As { expr: self.operand(left)?, ty: ty.map(Box::new) }
        } else {
            let ty = self.ty()?;
            ExprKind::Satisfies { expr: self.operand(left)?, ty: Box::new(ty) }
        };
        self.erase_from(as_start);
        // `a as T` ends the expression; a following call, index or template
        // on the next line would join it in JavaScript.
        if self.plan.is_some() && self.nl_before_cur()
            && matches!(
                self.tok(),
                Tok::Punct(Punct::LParen | Punct::LBracket) | Tok::Template { head: true, .. }
            )
        {
            self.insert_semi(as_start);
        }
        Ok(())
    }

    /// Top-level await and await expressions in async functions.
    fn await_prefix(&self) -> bool {
        self.in_async
            || (self.fn_stack.is_empty()
                && !self.peek_nl(1)
                && !matches!(
                    self.peek(1),
                    Tok::Punct(
                        Punct::RParen | Punct::RBracket | Punct::RBrace | Punct::Comma
                            | Punct::Semi | Punct::Assign | Punct::Colon | Punct::Dot
                            | Punct::OptChain | Punct::Arrow
                    ) | Tok::Eof
                ))
    }

    fn prefix(&mut self, op: &'static str, update: bool) -> PResult<ExprKind> {
        self.advance();
        let arg = Box::new(self.unary()?);
        Ok(if update {
            ExprKind::Update { op, prefix: true, arg }
        } else {
            ExprKind::Unary { op, arg }
        })
    }

    fn type_assertion(&mut self) -> PResult<ExprKind> {
        // Generic arrows have already been tried in assignment position.
        let t = self.cur();
        self.unsupported(
            t.start,
            t.end,
            "The angle-bracket syntax for type assertions, `<T>expr`, is not supported in type strip mode. Instead, use the 'as' syntax: `expr as T`.",
        );
        self.advance();
        let ty = self.ty()?;
        self.expect_punct(">")?;
        Ok(ExprKind::TypeAssert { ty: Box::new(ty), expr: Box::new(self.unary()?) })
    }

    #[inline]
    fn postfix_tail(&mut self, e: &mut Expr) -> PResult<()> {
        // Field reads need neither argument parsing nor type speculation.
        // Leave calls, indexing, optional chains and later suffixes together.
        while self.eat_punct(".") {
            self.named_member(e, false)?;
        }
        if matches!(self.tok(),
            Tok::Punct(Punct::OptChain | Punct::LBracket | Punct::LParen
                | Punct::Bang | Punct::Lt) | Tok::Template { head: true, .. }
        ) {
            self.call_member(e, false)?;
        }
        if let Tok::Punct(op @ (Punct::Inc | Punct::Dec)) = self.tok() {
            if !self.nl_before_cur() {
                let op = op.as_str();
                self.advance();
                e.kind = ExprKind::Update {
                    op,
                    prefix: false,
                    arg: self.operand(e)?,
                };
                e.loc = self.loc_from(e.loc.start);
            }
        }
        Ok(())
    }

    fn new_expr(&mut self, inner: bool) -> PResult<Expr> {
        let start = self.start();
        self.advance();
        if !inner && self.eat_punct(".") {
            self.read_ident()?;
            return Ok(Expr {
                kind: ExprKind::MetaProp,
                loc: self.loc_from(start),
            });
        }
        // In `new new X()()` the inner `new X()` is itself the callee.
        let callee = if !inner && self.is_word("new") {
            self.nested(|p| p.new_expr(true))?
        } else {
            let mut callee = self.primary()?;
            self.call_member(&mut callee, true)?;
            callee
        };
        let type_args = if !inner && self.ts() && self.is_punct("<") && self.type_args_may_close() {
            self.try_parse(Self::type_args).unwrap_or_default()
        } else {
            Vec::new()
        };
        let args = if self.is_punct("(") { self.args()? } else { Vec::new() };
        Ok(Expr {
            kind: ExprKind::New {
                callee: Box::new(callee),
                args,
                type_args,
            },
            loc: self.loc_from(start),
        })
    }

    fn args(&mut self) -> PResult<Vec<Expr>> {
        self.expect_punct("(")?;
        let saved = self.no_in;
        self.no_in = false;
        let mut args = Vec::new();
        let r = (|| {
            while !self.eat_punct(")") {
                let start = self.start();
                let arg = if self.eat_punct("...") {
                    let e = self.assign()?;
                    Expr {
                        kind: ExprKind::Spread(Box::new(e)),
                        loc: self.loc_from(start),
                    }
                } else {
                    self.assign()?
                };
                let more = self.eat_punct(",");
                push_node(&mut args, arg, !more);
                if !more {
                    self.expect_punct(")")?;
                    break;
                }
            }
            Ok(())
        })();
        self.no_in = saved;
        r.map(|_| args)
    }

    #[inline]
    fn named_member(&mut self, e: &mut Expr, optional: bool) -> PResult<()> {
        let t = *self.advance();
        if !matches!(t.tok, Tok::Ident | Tok::Private) {
            return Err(self.err("Identifier expected"));
        }
        let name = own_short(t.text(self.src, &self.literals));
        e.kind = ExprKind::Member {
            obj: self.operand(e)?,
            name,
            name_loc: Loc { start: t.start, end: t.end },
            optional,
        };
        e.loc.end = t.end.max(e.loc.start);
        Ok(())
    }

    /// Both ordinary and optional indexes contain a full expression.
    /// An `in` inside the brackets never separates a for-in head.
    fn index_member(&mut self, e: &mut Expr, optional: bool) -> PResult<()> {
        let saved = std::mem::replace(&mut self.no_in, false);
        let index = self.expr();
        self.no_in = saved;
        let index = index?;
        self.expect_punct("]")?;
        e.kind = ExprKind::Index {
            obj: self.operand(e)?,
            index: Box::new(index),
            optional,
        };
        e.loc = self.loc_from(e.loc.start);
        Ok(())
    }

    /// Member accesses, calls, tagged templates and TS postfix operators after a primary.
    /// With `no_call`, stops before a call (for `new` callees).
    fn call_member(&mut self, e: &mut Expr, no_call: bool) -> PResult<()> {
        let start = e.loc.start;
        loop {
            match self.tok() {
                Tok::Punct(Punct::Dot) => {
                    self.advance();
                    self.named_member(e, false)?;
                }
                Tok::Punct(Punct::OptChain) => {
                    if no_call {
                        break;
                    }
                    self.advance();
                    let type_args = if self.ts() && self.is_punct("<") {
                        self.type_args()?
                    } else {
                        Vec::new()
                    };
                    if self.is_punct("(") {
                        let args = self.args()?;
                        e.kind = ExprKind::Call {
                            callee: self.operand(e)?,
                            args,
                            optional: true,
                            type_args,
                        };
                        e.loc = self.loc_from(start);
                    } else if self.eat_punct("[") {
                        self.index_member(e, true)?;
                    } else {
                        self.named_member(e, true)?;
                    }
                }
                Tok::Punct(Punct::LBracket) => {
                    self.advance();
                    self.index_member(e, false)?;
                }
                Tok::Punct(Punct::LParen) if !no_call => {
                    let args = self.args()?;
                    e.kind = ExprKind::Call {
                        callee: self.operand(e)?,
                        args,
                        optional: false,
                        type_args: Vec::new(),
                    };
                    e.loc = self.loc_from(start);
                }
                Tok::Template { head: true, .. } => {
                    let parts = self.template()?;
                    e.kind = ExprKind::TaggedTemplate(self.operand(e)?, parts);
                    e.loc = self.loc_from(start);
                }
                Tok::Punct(Punct::Bang) if self.ts() && !self.nl_before_cur() => {
                    let t = self.advance_loc();
                    self.erase(t.start, t.end);
                    e.kind = ExprKind::NonNull(self.operand(e)?);
                    e.loc = self.loc_from(start);
                }
                Tok::Punct(Punct::Lt) if self.ts() && !no_call => {
                    if !self.type_args_may_close() {
                        break;
                    }
                    // `f<T>(x)` / `` f<T>`…` `` / `f<T>` (an instantiation expression): type
                    // arguments only when what follows cannot continue a comparison (tsc's
                    // `canFollowTypeArgumentsInExpression`).
                    let args = self.try_parse(|p| {
                        let a = p.type_args()?;
                        if p.is_punct("(")
                            || matches!(p.tok(), Tok::Template { head: true, .. })
                            || p.can_follow_type_args()
                        {
                            Ok(a)
                        } else {
                            Err(p.err("not a call"))
                        }
                    });
                    let Some(type_args) = args else { break };
                    if self.is_punct("(") {
                        let args = self.args()?;
                        e.kind = ExprKind::Call {
                            callee: self.operand(e)?,
                            args,
                            optional: false,
                            type_args,
                        };
                        e.loc = self.loc_from(start);
                    }
                }
                _ => break,
            }
        }
        Ok(())
    }

    /// A comparison like `i < limit;` needs no speculative type or name
    /// allocation. Commas alone cannot rule out a type list. Remember the
    /// boundary so a list of comparisons like `[a < b, c < d, ...]` scans
    /// once, without recursively treating the rest of the list as generics.
    ///
    /// A group can contain its own terminators, and slashes can change the
    /// token stream. Leave those, templates and every possible '>' to the
    /// grammar. Only an unambiguous missing '>' rules out a type argument.
    fn type_args_may_close(&mut self) -> bool {
        if !self.angle_run.contains(&self.pos) {
            let mut end = self.pos + 1;
            while !matches!(self.toks[end].tok,
                Tok::Punct(Punct::Gt | Punct::Semi | Punct::Slash | Punct::DivAssign
                    | Punct::LParen | Punct::LBracket | Punct::LBrace
                    | Punct::RParen | Punct::RBracket | Punct::RBrace)
                | Tok::Template { .. } | Tok::Regex | Tok::Eof
            ) {
                end += 1;
            }
            self.angle_run = self.pos..end;
        }
        !matches!(self.toks[self.angle_run.end].tok,
            Tok::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace | Punct::Semi) | Tok::Eof
        )
    }

    /// After `f<T>`: whether the type arguments stand alone (an instantiation expression)
    /// rather than `<`/`>` being comparisons.
    fn can_follow_type_args(&self) -> bool {
        match self.tok() {
            Tok::Punct(Punct::Lt | Punct::Gt | Punct::Plus | Punct::Minus) => false,
            _ if self.nl_before_cur() => true,
            Tok::Punct(p) => BinaryOp::Punct(*p).precedence().is_some() || !starts_expr_punct(*p),
            Tok::Ident => matches!(self.text(), "in" | "instanceof" | "as" | "satisfies"),
            Tok::Eof => true,
            _ => false,
        }
    }

    fn template(&mut self) -> PResult<Vec<Expr>> {
        let mut parts = Vec::new();
        loop {
            let t = self.advance();
            let Tok::Template { tail, .. } = t.tok else {
                return Err(self.err("Template expected"));
            };
            if tail {
                return Ok(parts);
            }
            let saved = self.no_in;
            self.no_in = false;
            let e = self.expr();
            self.no_in = saved;
            let e = e?;
            let Tok::Template { head: false, tail } = *self.tok() else {
                return Err(self.err("'}' expected"));
            };
            push_node(&mut parts, e, tail);
        }
    }

    fn import_expr(&mut self) -> PResult<ExprKind> {
        self.advance();
        if self.eat_punct(".") {
            self.read_ident()?;
            return Ok(ExprKind::MetaProp);
        }
        let arg = self.args()?.into_iter().next()
            .ok_or_else(|| self.err("import() needs an argument"))?;
        Ok(ExprKind::ImportCall(Box::new(arg)))
    }

    fn grouped(&mut self, start: u32) -> PResult<ExprKind> {
        let cast = if self.lang == Lang::Js {
            self.jsdoc_before(start)
                .and_then(|c| super::jsdoc::cast_type(self.src, c))
        } else {
            None
        };
        self.advance();
        let saved = std::mem::replace(&mut self.no_in, false);
        let expr = self.expr();
        self.no_in = saved;
        let expr = Box::new(expr?);
        self.expect_punct(")")?;
        Ok(match cast {
            Some(ty) => ExprKind::JsDocCast { ty: Box::new(ty), expr },
            None => ExprKind::Paren(expr),
        })
    }

    fn array_literal(&mut self) -> PResult<ExprKind> {
        self.advance();
        let saved = self.no_in;
        self.no_in = false;
        let mut items = Vec::new();
        let r = (|| {
            while !self.eat_punct("]") {
                if self.eat_punct(",") {
                    push_node(&mut items, None, self.is_punct("]"));
                    continue;
                }
                let s = self.start();
                let e = if self.eat_punct("...") {
                    let e = self.assign()?;
                    Expr {
                        kind: ExprKind::Spread(Box::new(e)),
                        loc: self.loc_from(s),
                    }
                } else {
                    self.assign()?
                };
                let more = self.eat_punct(",");
                push_node(&mut items, Some(e), !more || self.is_punct("]"));
                if !more {
                    self.expect_punct("]")?;
                    break;
                }
            }
            Ok(())
        })();
        self.no_in = saved;
        r?;
        Ok(ExprKind::Array(items))
    }

    fn object_literal(&mut self) -> PResult<ExprKind> {
        self.advance();
        let saved = self.no_in;
        self.no_in = false;
        let mut props = Vec::new();
        let r = (|| {
            while !self.eat_punct("}") {
                let prop = self.object_prop()?;
                let more = self.eat_punct(",");
                push_node(&mut props, prop, !more || self.is_punct("}"));
                if !more {
                    self.expect_punct("}")?;
                    break;
                }
            }
            Ok(())
        })();
        self.no_in = saved;
        r?;
        Ok(ExprKind::Object(props))
    }

    fn object_prop(&mut self) -> PResult<Prop> {
        let anchor = self.start();
        if self.eat_punct("...") {
            return Ok(Prop::Spread(self.assign()?));
        }
        let mut kind = FnKind::Method;
        if (self.is_word("get") || self.is_word("set"))
            && !matches!(self.peek(1), Tok::Punct(
                Punct::Comma | Punct::Colon | Punct::RBrace | Punct::LParen | Punct::Assign
            ))
        {
            kind = if self.is_word("get") {
                FnKind::Getter
            } else {
                FnKind::Setter
            };
            self.advance();
        }
        let is_async = kind == FnKind::Method
            && self.is_word("async")
            && !matches!(self.peek(1), Tok::Punct(
                Punct::Comma | Punct::Colon | Punct::RBrace | Punct::LParen | Punct::Assign
            ))
            && !self.peek_nl(1);
        if is_async {
            self.advance();
        }
        let is_generator = self.eat_punct("*");
        let key_start = self.start();
        let shorthand = matches!(self.tok(), Tok::Ident);
        let (key, _) = self.prop_key()?;
        if self.is_punct("(")
            || (self.ts() && self.is_punct("<"))
            || kind != FnKind::Method
            || is_async
            || is_generator
        {
            let id = self.reserve_fn(kind, anchor);
            self.funcs[id].name = key.static_name();
            self.function_rest(id, is_async, is_generator)?;
            return Ok(Prop::Method { key, func: id });
        }
        if self.eat_punct(":") {
            let value = self.assign()?;
            self.anchor_expr(&value, anchor);
            return Ok(Prop::KeyValue { key, value });
        }
        let PropKey::Ident(name) = key else {
            return Err(self.err("':' expected"));
        };
        if !shorthand {
            return Err(self.err("':' expected"));
        }
        let loc = self.loc_from(key_start);
        if self.eat_punct("=") {
            // Cover grammar for a destructuring target (`({ a = 1 } = obj)`).
            self.assign()?;
        }
        Ok(Prop::Shorthand { name, loc })
    }

    // ----- types ---------------------------------------------------------------------------

    fn type_params_opt(&mut self) -> PResult<Vec<TypeParam>> {
        if !self.ts() || !self.is_punct("<") {
            return Ok(Vec::new());
        }
        let start = self.start();
        let out = self.type_params_list()?;
        self.erase_from(start);
        Ok(out)
    }

    fn type_params_list(&mut self) -> PResult<Vec<TypeParam>> {
        self.advance();
        let mut out = Vec::new();
        while !self.eat_punct(">") {
            // `const T`, `in T`, `out T` modifiers.
            while matches!(self.word(0), Some("const" | "in" | "out"))
                && self.is_ident_tok(1)
            {
                self.advance();
            }
            let (name, _) = self.ident()?;
            let constraint = if self.eat_word("extends") {
                Some(self.ty()?)
            } else {
                None
            };
            let default = if self.eat_punct("=") {
                Some(self.ty()?)
            } else {
                None
            };
            let more = self.eat_punct(",");
            push_node(&mut out, TypeParam { name, constraint, default }, !more || self.is_punct(">"));
            if !more {
                self.expect_punct(">")?;
                break;
            }
        }
        Ok(out)
    }

    /// `<T, U>` (erased).
    fn type_args(&mut self) -> PResult<Vec<Type>> {
        let start = self.start();
        self.expect_punct("<")?;
        let mut out = Vec::new();
        while !self.eat_punct(">") {
            let ty = self.ty()?;
            let more = self.eat_punct(",");
            push_node(&mut out, ty, !more || self.is_punct(">"));
            if !more {
                self.expect_punct(">")?;
                break;
            }
        }
        self.erase_from(start);
        Ok(out)
    }

    fn heritage_type(&mut self) -> PResult<Type> {
        let name = self.ident()?.0;
        self.reference_tail(name, true)
    }

    /// Heritage clauses allow a newline before the arguments. JSDoc
    /// additionally accepts the spelling `Name.<T>`.
    fn reference_tail(&mut self, mut name: String, heritage: bool) -> PResult<Type> {
        let jsdoc = self.jsdoc && !heritage;
        while self.eat_punct(".") {
            if jsdoc && self.is_punct("<") {
                break;
            }
            let part = self.read_ident()?.0;
            name.reserve(1 + part.len());
            name.push('.');
            name.push_str(part);
        }
        let arguments = if self.is_punct("<") && (heritage || !self.nl_before_cur()) {
            self.type_args()?
        } else {
            Vec::new()
        };
        if jsdoc {
            return Ok(jsdoc_named(name, arguments));
        }
        Ok(Type::Reference { name, arguments })
    }

    /// A full type, including function, constructor and conditional types.
    pub(crate) fn ty(&mut self) -> PResult<Type> {
        self.ty_cond(true)
    }

    /// A type; `allow_cond` is false for the `extends` operand of a conditional type, which
    /// cannot itself be a conditional type (tsc's `disallowConditionalTypes` context).
    fn ty_cond(&mut self, allow_cond: bool) -> PResult<Type> {
        let saved = self.disallow_cond;
        self.disallow_cond = !allow_cond;
        let r = self.nested(|p| p.ty_cond_inner(allow_cond));
        self.disallow_cond = saved;
        r
    }

    fn ty_cond_inner(&mut self, allow_cond: bool) -> PResult<Type> {
        if self.jsdoc && self.is_word("function") && self.peek_is_punct(1, "(") {
            return self.jsdoc_function_type();
        }
        if self.is_punct("<") {
            let type_params = self.type_params_opt()?;
            return self.fn_type(type_params, false);
        }
        if self.is_word("new") || (self.is_word("abstract") && self.peek_is_word(1, "new")) {
            self.eat_word("abstract");
            self.advance();
            let type_params = self.type_params_opt()?;
            return self.fn_type(type_params, true);
        }
        if self.is_punct("(") && self.is_fn_type_start() {
            return self.fn_type(Vec::new(), false);
        }
        // Most types consist of one operand. Start lists only at a real
        // separator, keeping the large Type payload out of intermediate
        // results at the two precedence levels.
        self.eat_punct("|");
        self.eat_punct("&");
        let mut t = self.operator_ty()?;
        if self.is_punct("&") || self.is_punct("|") {
            t = self.composite_type(t)?;
        }
        if allow_cond && self.is_word("extends") && !self.nl_before_cur() {
            // Conditional type: out of scope.
            self.advance();
            self.ty_cond(false)?;
            self.expect_punct("?")?;
            self.ty()?;
            self.expect_punct(":")?;
            self.ty()?;
            return Ok(Type::Opaque("conditional type".into()));
        }
        Ok(t)
    }

    /// At `(`: whether a function type starts here (tsc's
    /// `isUnambiguouslyStartOfFunctionType`), not a parenthesized type.
    fn is_fn_type_start(&self) -> bool {
        if let Tok::Punct(Punct::RParen | Punct::Ellipsis) = self.peek(1) {
            return true;
        }
        let mut k = 1;
        // Parameter modifiers.
        while matches!(self.word(k), Some("public" | "private" | "protected" | "readonly"))
            && matches!(self.peek(k + 1), Tok::Ident | Tok::Punct(Punct::LBracket | Punct::LBrace))
        {
            k += 1;
        }
        match self.peek(k) {
            Tok::Ident => k += 1,
            Tok::Punct(Punct::LBracket | Punct::LBrace) => match self.matching(self.pos + k) {
                Some(close) => k = close + 1 - self.pos,
                None => return false,
            },
            _ => return false,
        }
        match self.peek(k) {
            Tok::Punct(Punct::Colon | Punct::Comma | Punct::Question | Punct::Assign) => true,
            Tok::Punct(Punct::RParen) => self.peek_is_punct(k + 1, "=>"),
            _ => false,
        }
    }

    fn fn_type(&mut self, type_params: Vec<TypeParam>, construct: bool) -> PResult<Type> {
        let (this, params) = self.signature_params()?;
        self.expect_punct("=>")?;
        let (ret, predicate) = self.return_type()?;
        Ok(Type::Function(Box::new(FnType {
            type_params,
            this,
            params,
            ret: ret.unwrap_or(Type::Void),
            predicate,
            construct,
        })))
    }

    fn jsdoc_function_type(&mut self) -> PResult<Type> {
        self.advance(); // function
        self.expect_punct("(")?;
        let mut params = Vec::new();
        let mut this = None;
        let mut construct = false;
        while !self.eat_punct(")") {
            if (self.is_word("this") || self.is_word("new")) && self.peek_is_punct(1, ":") {
                let is_new = self.is_word("new");
                self.advance();
                self.advance();
                let t = self.ty()?;
                if is_new {
                    construct = true;
                } else {
                    this = Some(t);
                }
            } else {
                let rest = self.eat_punct("...");
                let ty = self.ty()?;
                let optional = self.eat_punct("=");
                params.push(Param {
                    name: format!("p{}", params.len()),
                    ty: if rest { Type::Array(Box::new(ty)) } else { ty },
                    optional,
                    rest,
                });
            }
            if !self.eat_punct(",") {
                self.expect_punct(")")?;
                break;
            }
        }
        let ret = if self.eat_punct(":") {
            self.ty()?
        } else {
            Type::Void
        };
        Ok(Type::Function(Box::new(FnType {
            type_params: Vec::new(),
            this,
            params,
            ret,
            predicate: None,
            construct,
        })))
    }

    /// Each union member can itself start with an optional '&' and
    /// contain an intersection. Parenthesized operands stay nested.
    fn composite_type(&mut self, mut member: Type) -> PResult<Type> {
        let mut union = Vec::new();
        loop {
            if self.eat_punct("&") {
                let mut parts = vec![member, self.operator_ty()?];
                while self.eat_punct("&") {
                    parts.push(self.operator_ty()?);
                }
                member = Type::Intersection(parts);
            }
            if !self.eat_punct("|") {
                if union.is_empty() {
                    return Ok(member);
                }
                union.push(member);
                return Ok(Type::Union(union));
            }
            if union.is_empty() {
                union.reserve_exact(2);
            }
            union.push(member);
            self.eat_punct("&");
            member = self.operator_ty()?;
        }
    }

    fn operator_ty(&mut self) -> PResult<Type> {
        let word = match self.tok() {
            Tok::Ident => self.cur().ident_bytes(self.src, &self.literals),
            _ => &[][..],
        };
        if word == b"keyof"
            && !matches!(
                self.peek(1),
                Tok::Punct(
                    Punct::RParen | Punct::RBracket | Punct::Comma | Punct::Gt | Punct::Semi
                         | Punct::Assign | Punct::Pipe | Punct::Amp | Punct::RBrace
                         | Punct::Question | Punct::Colon | Punct::Dot
                )
                    | Tok::Eof
            )
        {
            self.advance();
            self.nested(Self::operator_ty)?;
            return Ok(Type::Opaque("keyof".into()));
        }
        if word == b"unique" && self.peek_is_word(1, "symbol") {
            self.advance();
            self.advance();
            return Ok(Type::Symbol);
        }
        if word == b"readonly"
            && matches!(self.peek(1), Tok::Ident | Tok::Punct(
                Punct::LParen | Punct::LBracket | Punct::LBrace
            ))
        {
            self.advance();
            return Ok(match self.nested(Self::operator_ty)? {
                Type::Array(t) => Type::ReadonlyArray(t),
                Type::Tuple(ts) => Type::ReadonlyArray(Box::new(Type::union(ts))),
                t => t,
            });
        }
        if word == b"infer" && self.is_ident_tok(1) {
            self.advance();
            self.advance();
            if self.is_word("extends") {
                // `infer U extends C`: in a conditional's check position a following `?`
                // means the `extends` starts the conditional instead (tsc's
                // `tryParseConstraintOfInferType`).
                let outer_disallow = self.disallow_cond;
                self.try_parse(|p| {
                    p.advance();
                    let t = p.ty_cond(false)?;
                    if !outer_disallow && p.is_punct("?") {
                        return Err(p.err("conditional"));
                    }
                    Ok(t)
                });
            }
            return Ok(Type::Opaque("infer".into()));
        }
        if self.jsdoc {
            if self.is_punct("?") {
                // `?` alone is any; `?T` is `T | null`.
                if matches!(
                    self.peek(1),
                    Tok::Punct(
                        Punct::RParen | Punct::Comma | Punct::Gt | Punct::RBracket | Punct::RBrace
                             | Punct::Assign | Punct::Pipe
                    ) | Tok::Eof
                ) {
                    self.advance();
                    return Ok(Type::Any);
                }
                self.advance();
                let t = self.nested(Self::operator_ty)?;
                return Ok(Type::union(vec![t, Type::Null]));
            }
            if self.eat_punct("!") {
                return self.nested(Self::operator_ty);
            }
        }
        self.nested(Self::postfix_ty)
    }

    fn postfix_ty(&mut self) -> PResult<Type> {
        // Consume an identifier just once, including escaped primitive
        // names. Qualified names and generic arguments share one continuation
        // with extends/implements clauses.
        let mut t = if self.tok() == &Tok::Ident {
            let token = *self.advance();
            match token.ident_bytes(self.src, &self.literals) {
                b"any" => Type::Any,
                b"unknown" => Type::Unknown,
                b"never" => Type::Never,
                b"void" => Type::Void,
                b"undefined" => Type::Undefined,
                b"null" => Type::Null,
                b"boolean" => Type::Boolean,
                b"number" => Type::Number,
                b"bigint" => Type::BigInt,
                b"string" => Type::String,
                b"symbol" => Type::Symbol,
                b"object" => Type::NonPrimitive,
                b"true" => Type::BooleanLiteral(true),
                b"false" => Type::BooleanLiteral(false),
                b"this" => Type::This,
                b"typeof" => self.type_query()?,
                b"import" => {
                    self.import_type()?;
                    Type::Opaque("import type".into())
                }
                _ => {
                    let name = own_short(token.text(self.src, &self.literals));
                    self.reference_tail(name, false)?
                }
            }
        } else {
            self.non_word_type()?
        };
        loop {
            if self.is_punct("[") && !self.nl_before_cur() {
                self.advance();
                if self.eat_punct("]") {
                    self.link()?;
                    t = Type::Array(Box::new(t));
                } else {
                    self.ty()?;
                    self.expect_punct("]")?;
                    t = Type::Opaque("indexed access type".into());
                }
            } else if self.jsdoc && self.is_punct("?") && !matches!(self.peek(1), Tok::Ident) {
                self.advance();
                t = Type::union(vec![t, Type::Null]);
            } else if self.jsdoc && self.is_punct("!") {
                self.advance();
            } else {
                return Ok(t);
            }
        }
    }

    fn non_word_type(&mut self) -> PResult<Type> {
        match *self.tok() {
            Tok::Str => Ok(Type::StringLiteral(self.take_text())),
            Tok::Num { .. } => Ok(Type::NumberLiteral(self.take_number())),
            Tok::BigInt => Ok(Type::BigIntLiteral(self.take_text())),
            Tok::Punct(Punct::Minus) => {
                self.advance();
                let t = *self.advance();
                match t.tok {
                    Tok::Num { .. } => Ok(Type::NumberLiteral(-t.number(&self.literals))),
                    Tok::BigInt => {
                        let b = t.text(self.src, &self.literals);
                        Ok(Type::BigIntLiteral(format!("-{b}")))
                    }
                    _ => Err(self.err("Number expected")),
                }
            }
            Tok::Template { head, tail } => {
                if head && tail {
                    return Ok(Type::StringLiteral(self.take_text()));
                }
                self.advance();
                loop {
                    self.ty()?;
                    match &self.advance().tok {
                        Tok::Template { tail: true, .. } => break,
                        Tok::Template { .. } => {}
                        _ => return Err(self.err("'}' expected")),
                    }
                }
                Ok(Type::Opaque("template literal type".into()))
            }
            Tok::Punct(Punct::LBrace) => self.object_type(),
            Tok::Punct(Punct::LBracket) => self.tuple_type(),
            Tok::Punct(Punct::LParen) => {
                self.advance();
                let t = self.ty()?;
                self.expect_punct(")")?;
                Ok(t)
            }
            Tok::Punct(Punct::Star) if self.jsdoc => {
                self.advance();
                Ok(Type::Any)
            }
            _ => Err(self.err("Type expected")),
        }
    }

    fn type_query(&mut self) -> PResult<Type> {
        if self.eat_word("import") {
            self.import_type()?;
        } else {
            self.read_ident()?;
            while self.eat_punct(".") {
                let t = self.advance();
                if !matches!(t.tok, Tok::Ident | Tok::Private) {
                    return Err(self.err("Identifier expected"));
                }
            }
            if self.is_punct("<") && !self.nl_before_cur() {
                self.type_args()?;
            }
        }
        Ok(Type::Opaque("typeof type".into()))
    }

    /// The `import` keyword has already been consumed.
    fn import_type(&mut self) -> PResult<()> {
        self.expect_punct("(")?;
        self.module_specifier()?;
        self.expect_punct(")")?;
        while self.eat_punct(".") {
            self.read_ident()?;
        }
        if self.is_punct("<") {
            self.type_args()?;
        }
        Ok(())
    }

    fn tuple_type(&mut self) -> PResult<Type> {
        self.expect_punct("[")?;
        let mut elems = Vec::new();
        let mut variadic = false;
        while !self.eat_punct("]") {
            let rest = self.eat_punct("...");
            // Named member `name: T` / `name?: T`.
            let (ty, optional) = if matches!(self.tok(), Tok::Ident)
                && (self.peek_is_punct(1, ":")
                    || (self.peek_is_punct(1, "?") && self.peek_is_punct(2, ":")))
            {
                self.advance();
                let optional = self.eat_punct("?");
                self.advance();
                (self.ty()?, optional)
            } else {
                (self.ty()?, self.eat_punct("?"))
            };
            let ty = if optional { Type::union(vec![ty, Type::Undefined]) } else { ty };
            variadic |= rest;
            let more = self.eat_punct(",");
            push_node(&mut elems, ty, !more || self.is_punct("]"));
            if !more {
                self.expect_punct("]")?;
                break;
            }
        }
        if variadic {
            // `[A, ...B[]]`: only the element union is kept.
            let members = elems
                .into_iter()
                .map(|t| match t {
                    Type::Array(e) | Type::ReadonlyArray(e) => *e,
                    t => t,
                })
                .collect();
            return Ok(Type::Array(Box::new(Type::union(members))));
        }
        Ok(Type::Tuple(elems))
    }

    fn type_member_sep(&mut self) -> PResult<()> {
        if self.eat_punct(";") || self.eat_punct(",") || self.is_punct("}") || self.nl_before_cur()
        {
            Ok(())
        } else {
            Err(self.err("';' expected"))
        }
    }

    fn member_signature(&mut self, construct: bool) -> PResult<FnType> {
        let type_params = self.type_params_opt()?;
        let (this, params) = self.signature_params()?;
        let (ret, predicate) = if !self.eat_punct(":") {
            (Some(Type::Any), None)
        } else if construct {
            (Some(self.ty()?), None)
        } else {
            self.return_type()?
        };
        Ok(FnType {
            type_params,
            this: if construct { None } else { this },
            params,
            ret: ret.unwrap_or(Type::Any),
            predicate,
            construct,
        })
    }

    fn object_type(&mut self) -> PResult<Type> {
        let open = self.pos;
        self.expect_punct("{")?;
        // Mapped type: `{ [K in T]: U }` (with optional `readonly`/`+`/`-` modifiers).
        let mut k = 0;
        while matches!(self.peek(k), Tok::Punct(
            Punct::Plus | Punct::Minus
        )) || self.peek_is_word(k, "readonly") {
            k += 1;
        }
        if self.peek_is_punct(k, "[") && self.is_ident_tok(k + 1) && self.peek_is_word(k + 2, "in")
        {
            let close = self
                .matching(open)
                .ok_or_else(|| self.err("'}' expected"))?;
            self.pos = close + 1;
            return Ok(Type::Opaque("mapped type".into()));
        }
        let mut obj = ObjectType::default();
        while !self.eat_punct("}") {
            if self.at_eof() {
                return Err(self.err("'}' expected"));
            }
            let readonly = self.is_word("readonly") && !self.member_name_ends(1);
            if readonly {
                self.advance();
            }
            // Index signature.
            if self.is_punct("[") && self.is_ident_tok(1) && self.peek_is_punct(2, ":") {
                self.advance();
                self.advance();
                self.advance();
                let key = self.ty()?;
                self.expect_punct("]")?;
                let value = if self.eat_punct(":") {
                    self.ty()?
                } else {
                    Type::Any
                };
                self.type_member_sep()?;
                push_node(&mut obj.index, IndexSignature { key, value, readonly }, self.is_punct("}"));
                continue;
            }
            // Call / construct signatures.
            if self.is_punct("(") || self.is_punct("<") {
                let signature = self.member_signature(false)?;
                self.type_member_sep()?;
                push_node(&mut obj.calls, signature, self.is_punct("}"));
                continue;
            }
            if self.is_word("new") && (self.peek_is_punct(1, "(") || self.peek_is_punct(1, "<")) {
                self.advance();
                let signature = self.member_signature(true)?;
                self.type_member_sep()?;
                push_node(&mut obj.constructs, signature, self.is_punct("}"));
                continue;
            }
            let mut accessor = None;
            if (self.is_word("get") || self.is_word("set")) && !self.member_name_ends(1) {
                accessor = Some(self.is_word("get"));
                self.advance();
            }
            let (key, _) = self.prop_key()?;
            let name = key.into_static_name().unwrap_or_else(|| "[computed]".into());
            let optional = self.eat_punct("?");
            let property = if self.is_punct("(") || self.is_punct("<") {
                let f = self.member_signature(false)?;
                match accessor {
                    Some(true) => Property {
                        name,
                        optional,
                        readonly: true,
                        method: false,
                        ty: f.ret,
                    },
                    Some(false) => {
                        self.type_member_sep()?;
                        continue;
                    }
                    None => Property {
                        name,
                        optional,
                        readonly,
                        method: true,
                        ty: Type::Function(Box::new(f)),
                    },
                }
            } else {
                let ty = if self.eat_punct(":") {
                    self.ty()?
                } else {
                    Type::Any
                };
                Property { name, optional, readonly, method: false, ty }
            };
            self.type_member_sep()?;
            push_node(&mut obj.props, property, self.is_punct("}"));
        }
        Ok(Type::Object(obj))
    }
}

/// JSDoc's special names (§4.5): bare `Object`/`Function`/`Array` are `any`; boxed primitive
/// names mean the primitive; `Object.<K, V>` is an index signature.
fn jsdoc_named(name: String, arguments: Vec<Type>) -> Type {
    match (name.as_str(), arguments.len()) {
        ("Object" | "object" | "Function" | "function" | "Array" | "array", 0) => Type::Any,
        ("String", 0) => Type::String,
        ("Number", 0) => Type::Number,
        ("Boolean", 0) => Type::Boolean,
        ("Symbol", 0) => Type::Symbol,
        ("BigInt", 0) => Type::BigInt,
        ("Array" | "array", 1) => Type::Array(Box::new(arguments.into_iter().next().unwrap())),
        ("Object" | "object", 2) => {
            let mut it = arguments.into_iter();
            let key = it.next().unwrap();
            let value = it.next().unwrap();
            Type::Object(ObjectType {
                index: vec![IndexSignature {
                    key,
                    value,
                    readonly: false,
                }],
                ..ObjectType::default()
            })
        }
        _ => Type::Reference { name, arguments },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_syntax_rejects_recursion_and_speculative_arrow_retries() {
        let n = MAX_PARSE_DEPTH as usize + 1;
        for (prefix, suffix) in [
            ("!", ""),
            ("x = ", ""),
            ("x ** ", ""),
            ("{", "}"),
            ("(x = ", ") => x"),
        ] {
            let make = |n: usize| format!("{}0{}", prefix.repeat(n), suffix.repeat(n));
            assert!(parse_module(&make(3), Lang::Ts).is_ok(), "{prefix}");
            let src = make(n);
            let d = parse_module(&src, Lang::Ts).unwrap_err();
            assert_eq!(d.message, "syntax nesting too deep", "{prefix}");
            assert!(d.span.start < src.len());
        }
        let ty = format!("{}number", "keyof ".repeat(n));
        assert_eq!(parse_type_text(&ty, false).unwrap_err().message, "syntax nesting too deep");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn iterative_syntax_reserves_stack_for_tree_walks() {
        for (src, is_type) in [
            (format!("obj{}", ".field".repeat(512)), false),
            (format!("x{}", " + x".repeat(512)), false),
            (format!("number{}", "[]".repeat(512)), true),
        ] {
            let mut p = Parser::new(&src, Lang::Ts, false).unwrap();
            p.stack_low = p.stack_low.max(crate::stack::stack_pointer().saturating_sub(128 * 1024));
            let err = if is_type { p.ty().unwrap_err() } else { p.expr().unwrap_err() };
            assert_eq!(err.diagnostic().message, "syntax nesting too deep");
        }
    }

    #[test]
    fn type_closers_and_composed_operators_preserve_precedence() {
        fn expression(src: &str) -> ExprKind {
            let mut p = Parser::new(src, Lang::Ts, false).unwrap();
            let e = p.expr().unwrap();
            assert!(p.at_eof(), "{src}");
            assert_eq!(e.loc, Loc { start: 0, end: src.len() as u32 });
            e.kind
        }

        for operator in [">>=", ">>>=", "<<=", "&&=", "??="] {
            let ExprKind::Assign { op, value, .. } = expression(&format!("x {operator} y >> z + 1"))
                else { panic!("{operator}") };
            assert_eq!(op, operator);
            let ExprKind::Binary { op: ">>", right, .. } = value.kind else { panic!() };
            assert!(matches!(right.kind, ExprKind::Binary { op: "+", .. }));
        }
        let ExprKind::Binary { op: ">=", left, .. } = expression("f<A<B>>(x) >>> 1 >= 0")
            else { panic!() };
        let ExprKind::Binary { op: ">>>", left, .. } = left.kind else { panic!() };
        assert!(matches!(left.kind, ExprKind::Call { type_args, .. } if type_args.len() == 1));
        let ExprKind::Binary { op: "**", right, .. } = expression("x ** y ** z") else { panic!() };
        assert!(matches!(right.kind, ExprKind::Binary { op: "**", .. }));
        for src in ["x > > y", "x > = y", "x >> /* gap */ = y"] {
            assert!(parse_module(src, Lang::Ts).is_err(), "{src}");
        }
    }

    #[test]
    fn expression_goals_keep_arrows_yield_and_comma_boundaries() {
        let src = "function* g() { return yield x, y => y, z; }";
        for lang in [Lang::Js, Lang::Ts] {
            let m = parse_module(src, lang).unwrap();
            let Some(Body::Block(body)) = &m.funcs[0].body else { panic!() };
            let Stmt::Return(Some(e), _) = &body[0] else { panic!() };
            let ExprKind::Seq(items) = &e.kind else { panic!() };
            assert_eq!(items.len(), 3);
            assert!(matches!(items[0].kind, ExprKind::Yield(Some(_))));
            assert!(matches!(items[1].kind, ExprKind::Func(1)));
            assert!(matches!(&items[2].kind, ExprKind::Ident(w) if w == "z"));
            for (item, expected) in items.iter().zip(["yield x", "y => y", "z"]) {
                assert_eq!(&src[item.loc.start as usize..item.loc.end as usize], expected);
            }
            assert_eq!(&src[e.loc.start as usize..e.loc.end as usize], "yield x, y => y, z");
        }
    }

    #[test]
    fn dot_and_optional_access_preserve_name_and_receiver_spans() {
        let src = r"λ.default.\u0061?.b().#x";
        for lang in [Lang::Js, Lang::Ts] {
            let mut parser = Parser::new(src, lang, false).unwrap();
            let e = parser.expr().unwrap();
            assert!(parser.at_eof());
            let text = |loc: Loc| &src[loc.start as usize..loc.end as usize];
            let mut receiver = &e;
            for (decoded, raw, opt) in [
                ("#x", "#x", false),
                ("b", "b", true),
                ("a", r"\u0061", false),
                ("default", "default", false),
            ] {
                if let ExprKind::Call { callee, .. } = &receiver.kind {
                    receiver = callee;
                }
                let ExprKind::Member { obj, name, name_loc, optional } = &receiver.kind
                    else { panic!("{receiver:?}") };
                assert_eq!((name.as_str(), text(*name_loc), *optional), (decoded, raw, opt));
                assert_eq!(receiver.loc, Loc { start: 0, end: name_loc.end });
                receiver = obj;
            }
            assert_eq!(text(receiver.loc), "λ");
            for bad in ["obj.", "obj?.", "obj().next."] {
                let err = parse_module(bad, lang).unwrap_err();
                assert_eq!(err.span.start, bad.len());
                assert_eq!(err.message, "Identifier expected");
            }
        }
    }

    #[test]
    fn expression_goals_keep_prefixes_and_constructor_calls_separate() {
        let src = "fn(-x.y(), ++a[i], new NS.C(1).m(), (a, b), [4, , 5]);";
        for lang in [Lang::Js, Lang::Ts] {
            let m = parse_module(src, lang).unwrap();
            let Stmt::Expr(e) = &m.stmts[0] else { panic!() };
            let ExprKind::Call { args, .. } = &e.kind else { panic!() };
            assert_eq!(args.len(), 5);
            assert!(matches!(&args[0].kind, ExprKind::Unary { arg, .. } if matches!(arg.kind, ExprKind::Call { .. })));
            assert!(matches!(&args[1].kind, ExprKind::Update { prefix: true, arg, .. } if matches!(arg.kind, ExprKind::Index { .. })));
            let ExprKind::Call { callee, .. } = &args[2].kind else { panic!() };
            assert!(matches!(&callee.kind, ExprKind::Member { obj, .. } if matches!(obj.kind, ExprKind::New { .. })));
            assert!(matches!(&args[3].kind, ExprKind::Paren(e) if matches!(e.kind, ExprKind::Seq(_))));
            assert!(matches!(&args[4].kind, ExprKind::Array(v) if v.len() == 3 && v[1].is_none()));
            for (item, expected) in args.iter().zip(["-x.y()", "++a[i]", "new NS.C(1).m()", "(a, b)", "[4, , 5]"]) {
                assert_eq!(&src[item.loc.start as usize..item.loc.end as usize], expected);
            }
            for bad in ["x + ;", "x = ;", "x ? y : ;", "x => ;", "typeof ;", "f(1, ;"] {
                let err = parse_module(bad, lang).unwrap_err();
                assert_eq!(err.span.start, bad.find(';').unwrap(), "{bad}");
                assert_eq!(err.message, "Expression expected");
            }
        }
    }

    #[test]
    fn expression_tails_keep_associativity_and_operand_ranges() {
        let src = "x = y += a + b * c ** d ** e - f ? g : h";
        for lang in [Lang::Js, Lang::Ts] {
            let mut parser = Parser::new(src, lang, false).unwrap();
            let e = parser.expr().unwrap();
            assert!(parser.at_eof());
            let text = |e: &Expr| &src[e.loc.start as usize..e.loc.end as usize];
            assert_eq!(text(&e), src);
            let ExprKind::Assign { op: "=", value, .. } = &e.kind else { panic!() };
            let ExprKind::Assign { op: "+=", value, .. } = &value.kind else { panic!() };
            let ExprKind::Cond { test, cons, alt } = &value.kind else { panic!() };
            assert_eq!((text(cons), text(alt)), ("g", "h"));
            let ExprKind::Binary { op: "-", left, right } = &test.kind else { panic!() };
            assert_eq!((text(left), text(right)), ("a + b * c ** d ** e", "f"));
            let ExprKind::Binary { op: "+", right, .. } = &left.kind else { panic!() };
            let ExprKind::Binary { op: "*", right, .. } = &right.kind else { panic!() };
            let ExprKind::Binary { op: "**", left, right } = &right.kind else { panic!() };
            assert_eq!((text(left), text(right)), ("c", "d ** e"));
            assert!(matches!(right.kind, ExprKind::Binary { op: "**", .. }));
        }
    }

    #[test]
    fn casts_keep_their_annotations_and_source_ranges() {
        let src = "x as const; x as number; x satisfies number; <number>x;";
        let m = parse_module(src, Lang::Ts).unwrap();
        for (i, statement) in m.stmts.iter().enumerate() {
            let Stmt::Expr(e) = statement else { panic!() };
            let (expr, annotation) = match &e.kind {
                ExprKind::As { expr, ty } => (expr, ty.as_deref()),
                ExprKind::Satisfies { expr, ty } | ExprKind::TypeAssert { expr, ty } => (expr, Some(ty.as_ref())),
                _ => panic!(),
            };
            assert_eq!(annotation, (i != 0).then_some(&Type::Number));
            assert_eq!(&src[expr.loc.start as usize..expr.loc.end as usize], "x");
        }
        let m = parse_module("/** @type {number} */ (x);", Lang::Js).unwrap();
        let Stmt::Expr(e) = &m.stmts[0] else { panic!() };
        let ExprKind::JsDocCast { ty, .. } = &e.kind else { panic!() };
        assert_eq!(**ty, Type::Number);
    }

    #[test]
    fn expression_tails_preserve_type_erasure_and_chained_receivers() {
        let src = "new pkg.Factory<T>(x)?.field![i].f<U>(y)++; x + y as T satisfies U && z;";
        let (m, plan) = parse_module_strip(src, Lang::Ts).unwrap();
        let erased: Vec<_> = plan.erase.iter().map(|&(s, e)| &src[s as usize..e as usize]).collect();
        assert_eq!(erased, ["<T>", "!", "<U>", "as T", "satisfies U"]);
        let Stmt::Expr(e) = &m.stmts[0] else { panic!() };
        let ExprKind::Update { op: "++", prefix: false, arg } = &e.kind else { panic!() };
        let ExprKind::Call { callee, type_args, .. } = &arg.kind else { panic!() };
        assert_eq!(type_args.len(), 1);
        let ExprKind::Member { obj, .. } = &callee.kind else { panic!() };
        let ExprKind::Index { obj, .. } = &obj.kind else { panic!() };
        let ExprKind::NonNull(field) = &obj.kind else { panic!() };
        let ExprKind::Member { obj, optional: true, .. } = &field.kind else { panic!() };
        assert_eq!(&src[obj.loc.start as usize..obj.loc.end as usize], "new pkg.Factory<T>(x)");
        assert!(matches!(obj.kind, ExprKind::New { .. }));
        let Stmt::Expr(e) = &m.stmts[1] else { panic!() };
        let ExprKind::Binary { op: "&&", left, .. } = &e.kind else { panic!() };
        let ExprKind::Satisfies { expr, .. } = &left.kind else { panic!() };
        let ExprKind::As { expr, .. } = &expr.kind else { panic!() };
        assert!(matches!(expr.kind, ExprKind::Binary { op: "+", .. }));
    }

    #[test]
    fn postfix_forms_after_a_primary_or_unary_operand() {
        let src = "x++; ++y; -obj.fn?.(a).prop[i]; tag`hello`; new.target.member;";
        for lang in [Lang::Js, Lang::Ts] {
            let m = parse_module(src, lang).unwrap();
            let kind = |i: usize| match &m.stmts[i] {
                Stmt::Expr(e) => &e.kind,
                _ => panic!(),
            };
            assert!(matches!(kind(0), ExprKind::Update { prefix: false, .. }));
            assert!(matches!(kind(1), ExprKind::Update { prefix: true, .. }));
            assert!(matches!(kind(2), ExprKind::Unary { arg, .. } if matches!(arg.kind, ExprKind::Index { .. })));
            assert!(matches!(kind(3), ExprKind::TaggedTemplate(..)));
            assert!(matches!(kind(4), ExprKind::Member { obj, .. } if matches!(obj.kind, ExprKind::MetaProp)));
        }
    }

    #[test]
    fn expression_tails_keep_no_in_asi_and_rhs_errors() {
        let src = "for (k in obj) { f(k in obj); } new new Foo()().x; of / a / b; x\n++y;";
        for lang in [Lang::Js, Lang::Ts] {
            let m = parse_module(src, lang).unwrap();
            assert_eq!(m.stmts.len(), 5);
            let Stmt::Expr(e) = &m.stmts[2] else { panic!() };
            let ExprKind::Binary { op: "/", left, .. } = &e.kind else { panic!() };
            assert!(matches!(left.kind, ExprKind::Binary { op: "/", .. }));
            let Stmt::Expr(e) = &m.stmts[4] else { panic!() };
            assert!(matches!(e.kind, ExprKind::Update { op: "++", prefix: true, .. }));
            for bad in ["x + y * ;", "x ** y ** ;", "x ? y : ;", "x >>= ;", "f(a, b + );"] {
                let err = parse_module(bad, lang).unwrap_err();
                assert_eq!(err.span.start, bad.find([';', ')']).unwrap(), "{bad}");
                assert_eq!(err.message, "Expression expected", "{bad}");
            }
        }
    }

    #[test]
    fn arrow_lookahead_keeps_grouping_modifiers_and_contextual_names() {
        let src = r"async => async;
                    async x => x;
                    async <T>(x: T) => x;
                    ({ x }, [y], ...zs) => x + y;
                    (x?: number): number => x ?? 0;
                    ((a + b) * f(c));
                    async(x + y);
                    (x) ? (y) : z;";
        let m = parse_module(src, Lang::Ts).unwrap();
        assert_eq!(m.funcs.len(), 5);
        assert!(!m.funcs[0].is_async);
        assert!(m.funcs[1].is_async && m.funcs[2].is_async);
        assert_eq!(m.funcs[3].params.len(), 3);
        assert!(m.funcs[4].params[0].optional);
        assert!(matches!(m.stmts[5], Stmt::Expr(Expr { kind: ExprKind::Paren(_), .. })));
        assert!(matches!(m.stmts[6], Stmt::Expr(Expr { kind: ExprKind::Call { .. }, .. })));
        assert!(matches!(m.stmts[7], Stmt::Expr(Expr { kind: ExprKind::Cond { .. }, .. })));
    }

    #[test]
    fn indexes_allow_in_inside_for_initializers() {
        for lang in [Lang::Js, Lang::Ts] {
            for source in [
                "for (a[k in obj];;) {}",
                "for (a?.[k in obj];;) {}",
                "for (let t = a?.[b?.[x in y] in z];;) {}",
                "for (a[b?.[x in y]] in obj) {}",
            ] {
                assert!(parse_module(source, lang).is_ok(), "{source}");
            }
            assert!(parse_module("for (a?.[k in ];;) {}", lang).is_err());
        }
    }

    #[test]
    fn reserved_words_are_allowed_as_properties_but_not_bindings() {
        for lang in [Lang::Js, Lang::Ts] {
            for word in crate::token::KEYWORDS {
                assert!(parse_module(&format!("obj.{word};"), lang).is_ok(), "{word}");
                assert!(parse_module(&format!("const {word} = 1;"), lang).is_err(), "{word}");
            }
            assert!(parse_module(r"const \u0069f = 1;", lang).is_err());
            let m = parse_module(r"let \u0061sync = obj?.\u0069f; async;", lang).unwrap();
            let Stmt::Var { decls, .. } = &m.stmts[0] else { panic!() };
            let init = decls[0].init.as_ref().unwrap();
            assert!(matches!(&init.kind, ExprKind::Member { name, optional: true, .. } if name == "if"));
        }
    }

    #[test]
    fn conditional_rolls_back_classes_from_abandoned_arrow_parameters() {
        let src = "class A {} const a = flag ? (x = class X { m() { return 1; } }) : T => y;";
        let (stripped, plan) = parse_module_strip(src, Lang::Ts).unwrap();
        assert!(plan.erase.is_empty());
        for m in [parse_module(src, Lang::Ts).unwrap(), stripped] {
            assert_eq!(m.classes.len(), 2);
            let x = &m.classes[1];
            assert_eq!(x.name.as_deref(), Some("X"));
            assert_eq!(x.parent_fn, None);
            let Member::Method { func, .. } = &x.members[0] else { panic!() };
            assert_eq!(m.funcs[*func].class, Some(x.id));
            assert_eq!(m.funcs.len(), 2);
            assert_eq!(m.funcs[1].kind, FnKind::Arrow);
        }
    }

    #[test]
    fn optional_strip_plan_preserves_ast_and_source_positions() {
        fn both(src: &str, lang: Lang) -> StripPlan {
            let ast = parse_module(src, lang).unwrap();
            let (with_plan, plan) = parse_module_strip(src, lang).unwrap();
            // The public AST has no PartialEq. Compare all fields, including source ranges.
            assert_eq!(format!("{ast:?}"), format!("{with_plan:?}"), "{src}");
            plan
        }

        let arrow = "const f = <T>(x: T):\nT => x;";
        let plan = both(arrow, Lang::Ts);
        assert_eq!(plan.parens, [arrow.rfind('T').unwrap() as u32]);
        assert!(plan.erase.iter().any(|&(s, e)| &arrow[s as usize..e as usize] == ")"));

        // The would-be return annotation belongs to the conditional, so discard
        // the speculative arrow head and all of its source edits.
        let plan = both("const f = c ? (x): T => y;", Lang::Ts);
        assert!(plan.erase.is_empty() && plan.parens.is_empty());

        let asi = "call()\ntype T = number\n(next())";
        assert_eq!(both(asi, Lang::Ts).semis, [asi.find("type").unwrap() as u32]);
        assert_eq!(both("x as T\n(y);", Lang::Ts).semis, [2]);
        let class = "class C { a = 1\ndeclare b: T\n[k] = 2; }";
        assert_eq!(both(class, Lang::Ts).semis, [class.find("declare").unwrap() as u32]);
        let plan = both("namespace N { enum E { A } }", Lang::Ts);
        assert_eq!(plan.unsupported.len(), 2);
        let plan = both("/** @type {number} */ const n = (1);", Lang::Js);
        assert!(plan.erase.is_empty() && plan.semis.is_empty());
    }

    #[test]
    fn optional_strip_plan_preserves_diagnostics() {
        for src in ["type T = number;\nconst λ: T = ;", "const f = (a: T): T => ;"] {
            let err = parse_module(src, Lang::Ts).unwrap_err();
            assert_eq!(err, parse_module_strip(src, Lang::Ts).unwrap_err(), "{src}");
        }
    }

    #[test]
    fn delimited_atoms_keep_operator_context_and_diagnostics() {
        let src = r#"function* g() { yield; }
                     f(x, 42, true, null, "s", 9n, /x/, x => x, x + y * z);
                     flag ? x : y;"#;
        for lang in [Lang::Js, Lang::Ts] {
            let m = parse_module(src, lang).unwrap();
            let Some(Body::Block(body)) = &m.funcs[0].body else { panic!() };
            assert!(matches!(body[0], Stmt::Expr(Expr { kind: ExprKind::Yield(None), .. })));
            let Stmt::Expr(Expr { kind: ExprKind::Call { args, .. }, .. }) = &m.stmts[1]
                else { panic!() };
            assert_eq!(args.len(), 9);
            assert!(matches!(args[7].kind, ExprKind::Func(_)));
            let ExprKind::Binary { op: "+", right, .. } = &args[8].kind else { panic!() };
            assert!(matches!(right.kind, ExprKind::Binary { op: "*", .. }));
            assert!(matches!(m.stmts[2], Stmt::Expr(Expr { kind: ExprKind::Cond { .. }, .. })));
            for bad in ["new;", "typeof;", "void;", "delete;", "async function f() { await; }"] {
                let err = parse_module(bad, lang).unwrap_err();
                assert_eq!(err.span.start, bad.find(';').unwrap(), "{bad}");
                assert_eq!(err.message, "Expression expected", "{bad}");
            }
        }
    }

    #[test]
    fn keyword_probes_use_decoded_words_and_never_prefixes() {
        let src = r"const λ = \u006eew C();
                    \u0074ypeof λ;
                    λ \u0069n obj;
                    λ \u0069nstanceof C;
                    \u0061sync x => \u0061wait x;
                    asyncλ; newer; typeofX; void0; deleteX;";
        let m = parse_module(src, Lang::Ts).unwrap();
        let Stmt::Var { decls, .. } = &m.stmts[0] else { panic!() };
        assert!(matches!(decls[0].init.as_ref().unwrap().kind, ExprKind::New { .. }));
        let expr = |idx: usize| match &m.stmts[idx] {
            Stmt::Expr(e) => &e.kind,
            _ => panic!(),
        };
        assert!(matches!(expr(1), ExprKind::Unary { op: "typeof", .. }));
        assert!(matches!(expr(2), ExprKind::Binary { op: "in", .. }));
        assert!(matches!(expr(3), ExprKind::Binary { op: "instanceof", .. }));
        assert!(m.funcs[0].is_async);
        assert!(matches!(&m.funcs[0].body, Some(Body::Expr(e)) if matches!(e.kind, ExprKind::Await(_))));
        for i in 5..10 {
            assert!(matches!(expr(i), ExprKind::Ident(_)));
        }
    }

    #[test]
    fn single_item_lists_keep_holes_trailing_commas_and_template_parts() {
        let src = "const items: [{ text: string }] = [{ text: `x${v}`, },];";
        let module = parse_module(src, Lang::Ts).unwrap();
        let [Stmt::Var { decls, .. }] = module.stmts.as_slice() else { panic!() };
        let Some(Type::Tuple(types)) = &decls[0].ty else { panic!() };
        let [Type::Object(obj)] = types.as_slice() else { panic!() };
        assert_eq!(obj.props[0].ty, Type::String);
        let ExprKind::Array(items) = &decls[0].init.as_ref().unwrap().kind else { panic!() };
        let [Some(Expr { kind: ExprKind::Object(props), .. })] = items.as_slice() else { panic!() };
        let [Prop::KeyValue { value, .. }] = props.as_slice() else { panic!() };
        let ExprKind::Template(parts) = &value.kind else { panic!() };
        assert_eq!(&src[parts[0].loc.start as usize..parts[0].loc.end as usize], "v");
        let module = parse_module("[,]; [x,,y];", Lang::Js).unwrap();
        for (i, len) in [1, 3].into_iter().enumerate() {
            let Stmt::Expr(Expr { kind: ExprKind::Array(items), .. }) = &module.stmts[i]
                else { panic!() };
            assert_eq!(items.len(), len);
            assert!(items[i].is_none());
        }
    }

    #[test]
    fn comparisons_do_not_reparse_the_rest_of_a_list_as_generics() {
        let count = MAX_PARSE_DEPTH as usize + 1;
        let src = format!("[{}]", "left < right,".repeat(count));
        let (m, plan) = parse_module_strip(&src, Lang::Ts).unwrap();
        let Stmt::Expr(Expr { kind: ExprKind::Array(items), .. }) = &m.stmts[0] else { panic!() };
        assert_eq!(items.len(), count);
        assert!(items.iter().all(|item| matches!(item,
            Some(Expr { kind: ExprKind::Binary { op: "<", .. }, .. })
        )));
        assert!(plan.erase.is_empty());

        let src = concat!(
            "i < limit; new C < n; f<Outer<Inner>, [T], { a: T; b: U }>(v); ",
            "g<`x${T}`>(v); h<T>; tag<T>`x`; a < b > c; of / a / b; z < q;"
        );
        let (m, plan) = parse_module_strip(src, Lang::Ts).unwrap();
        assert_eq!(m.stmts.len(), 9);
        for i in [0, 1, 6, 7, 8] {
            assert!(matches!(m.stmts[i], Stmt::Expr(Expr { kind: ExprKind::Binary { .. }, .. })));
        }
        let Stmt::Expr(Expr { kind: ExprKind::Call { type_args, .. }, .. }) = &m.stmts[2]
            else { panic!() };
        assert_eq!(type_args.len(), 3);
        let erased: Vec<_> = plan.erase.iter().map(|&(s, e)| &src[s as usize..e as usize]).collect();
        assert_eq!(erased, [
            "<Inner>", "<Outer<Inner>, [T], { a: T; b: U }>", "<`x${T}`>", "<T>", "<T>"
        ]);
        for (src, message) in [("λ < ;", "Expression expected"), ("type λ = F<T;", "'>' expected")] {
            let err = parse_module(src, Lang::Ts).unwrap_err();
            assert_eq!(err.span.start, src.find(';').unwrap());
            assert_eq!(err.message, message);
        }
    }

    #[test]
    fn specifiers_keep_only_the_selected_alias_and_erase_complete_type_items() {
        let items = r#"type, type as, type as x, type as as, type as as y, thing, type A, "k" as λ, f as \u0042"#;
        let src = format!(r#"import {{ {items} }} from "pkg"; export {{ {items} }} from "pkg";"#);
        let (m, plan) = parse_module_strip(&src, Lang::Ts).unwrap();
        let Stmt::Import { names, from, .. } = &m.stmts[0] else { panic!() };
        assert_eq!(from, "pkg");
        let locals: Vec<_> = names.iter().map(|n| (n.local.as_str(), n.type_only)).collect();
        assert_eq!(locals, [
            ("type", false), ("as", true), ("x", false), ("as", false), ("y", true),
            ("thing", false), ("A", true), ("λ", false), ("B", false),
        ]);
        let Stmt::ExportNamed { names, .. } = &m.stmts[1] else { panic!() };
        assert_eq!(names, &["type", "x", "as", "thing", "λ", "B"]);
        let erased: Vec<_> = plan.erase.iter().map(|&(s, e)| &src[s as usize..e as usize]).collect();
        assert_eq!(erased, ["type as,", "type as as y,", "type A,"].repeat(2));
        let src = r#"import { x as } from "pkg";"#;
        let err = parse_module(src, Lang::Ts).unwrap_err();
        assert_eq!(err.span.start, src.find('}').unwrap());
        assert_eq!(err.message, "Identifier expected");
    }

    #[test]
    fn signatures_keep_parameter_and_accessor_semantics() {
        let src = "(this: C, { x }: Point, count = 1, ...items: number[]) => boolean";
        let Type::Function(f) = parse_type_text(src, false).unwrap() else { panic!() };
        assert!(matches!(&f.this, Some(Type::Reference { name, .. }) if name == "C"));
        assert_eq!(f.params[0].name, "_");
        assert!(matches!(&f.params[0].ty, Type::Reference { name, .. } if name == "Point"));
        assert!(f.params[1].optional);
        assert_eq!(f.params[1].ty, Type::Any);
        assert!(f.params[2].rest);
        assert_eq!(f.params[2].ty, Type::Array(Box::new(Type::Number)));

        let src = "{ (this: C, x: string): x is X; new <T>(x: T): Box<T>; \
                   m(a?: T): T; get value(): number; set value(v: number); }";
        let Type::Object(obj) = parse_type_text(src, false).unwrap() else { panic!() };
        assert_eq!(obj.calls[0].predicate.as_ref().unwrap().param, "x");
        assert_eq!(obj.calls[0].ret, Type::Boolean);
        assert!(obj.constructs[0].construct);
        assert_eq!(obj.constructs[0].type_params[0].name, "T");
        assert_eq!(obj.props.len(), 2);
        let Type::Function(m) = &obj.props[0].ty else { panic!() };
        assert!(m.params[0].optional);
        assert!(obj.props[1].readonly);
        assert_eq!(obj.props[1].ty, Type::Number);
    }

    #[test]
    fn named_types_keep_postfixes_newlines_and_jsdoc_conventions() {
        let ty = parse_type_text(r"\u006eumber[] | & string & (T | U)", false).unwrap();
        let Type::Union(types) = ty else { panic!() };
        assert_eq!(types[0], Type::Array(Box::new(Type::Number)));
        let Type::Intersection(parts) = &types[1] else { panic!() };
        assert_eq!(parts[0], Type::String);
        assert!(matches!(&parts[1], Type::Union(v) if v.len() == 2));
        assert_eq!(parse_type_text("Array.<Number>", true).unwrap(), Type::Array(Box::new(Type::Number)));
        for (src, kind) in [
            ("typeof import('m').foo<T>", "typeof type"),
            ("typeof Foo.#bar", "typeof type"),
            ("import('m').foo<T>", "import type"),
            ("T extends infer U extends string ? U : never", "conditional type"),
        ] {
            assert_eq!(parse_type_text(src, false).unwrap(), Type::Opaque(kind.into()));
        }
        let src = "interface C extends pkg.Base\n<string> {} class D implements pkg.Base\n<string> {}";
        let m = parse_module(src, Lang::Ts).unwrap();
        let Stmt::Interface { extends, .. } = &m.stmts[0] else { panic!() };
        assert_eq!(extends, &m.classes[0].implements);
        assert!(matches!(&extends[0], Type::Reference { name, arguments }
            if name == "pkg.Base" && arguments == &[Type::String]));
        assert_eq!(parse_type_text("pkg.Base\n<string>", false).unwrap_err().span.start, 9);
    }

    #[test]
    fn signature_types_keep_nested_names_members_and_precedence() {
        for plain in ["number", "| number", "& number", "| & number"] {
            assert_eq!(parse_type_text(plain, false).unwrap(), Type::Number);
        }
        let ty = parse_type_text(r"| pkg.\u0041<string,> & B & C | D | E", false).unwrap();
        let Type::Union(union) = ty else { panic!() };
        assert_eq!(union.len(), 3);
        let Type::Intersection(parts) = &union[0] else { panic!() };
        assert_eq!(parts.len(), 3);
        let Type::Reference { name, arguments } = &parts[0] else { panic!() };
        assert_eq!(name, "pkg.A");
        assert_eq!(arguments, &[Type::String]);

        let src = "(box?: { helper<T>(item: A.B<T>, cb?: (x: T) => string): T }) => boolean";
        let Type::Function(f) = parse_type_text(src, false).unwrap() else { panic!() };
        assert_eq!(f.params[0].name, "box");
        assert!(f.params[0].optional);
        let Type::Object(obj) = &f.params[0].ty else { panic!() };
        assert_eq!(obj.props[0].name, "helper");
        let Type::Function(helper) = &obj.props[0].ty else { panic!() };
        assert_eq!(helper.type_params[0].name, "T");
        assert!(matches!(&helper.params[0].ty, Type::Reference { name, .. } if name == "A.B"));
        assert!(helper.params[1].optional);
        let Type::Function(cb) = &helper.params[1].ty else { panic!() };
        assert_eq!(cb.params[0].name, "x");
        assert_eq!(cb.ret, Type::String);
        for bad in ["A &", "A |", "A.", "A<T,"] {
            let err = parse_type_text(bad, false).unwrap_err();
            assert_eq!(err.span.start, bad.len());
        }
    }

    #[test]
    fn compact_payloads_reach_the_owned_ast() {
        let src = String::from(r#"const \u03bb = { "\u006b": 2.5, 1: 6n }; λ?.\u006b;"#);
        let module = parse_module(&src, Lang::Ts).unwrap();
        drop(src);
        let Stmt::Var { decls, .. } = &module.stmts[0] else { panic!() };
        assert!(matches!(&decls[0].pat, Pattern::Ident { name, .. } if name == "λ"));
        let init = decls[0].init.as_ref().unwrap();
        let ExprKind::Object(props) = &init.kind else { panic!() };
        let Prop::KeyValue { key, value } = &props[0] else { panic!() };
        assert!(matches!(key, PropKey::Str(k) if k == "k"));
        assert!(matches!(value.kind, ExprKind::Num(2.5)));
        let Prop::KeyValue { key, value } = &props[1] else { panic!() };
        assert!(matches!(key, PropKey::Num(1.0)));
        assert!(matches!(&value.kind, ExprKind::BigInt(n) if n == "6n"));
        let Stmt::Expr(e) = &module.stmts[1] else { panic!() };
        assert!(matches!(&e.kind, ExprKind::Member { name, optional: true, .. } if name == "k"));
        assert_eq!(parse_type_text("-12", false).unwrap(), Type::NumberLiteral(-12.0));
        assert_eq!(parse_type_text("-3n", false).unwrap(), Type::BigIntLiteral("-3n".into()));
    }

    #[test]
    fn owned_member_spellings_preserve_byte_lengths_and_escapes() {
        for n in [0, 1, 2, 3, 5, 6, 8, 14, 16, 30, 32, 34] {
            let name = "λ".to_owned() + &"x".repeat(n);
            let src = format!(r#"{name}.\u03bb{}("{}", "{name}");"#, "x".repeat(n), "y".repeat(n));
            let m = parse_module(&src, Lang::Ts).unwrap();
            drop(src);
            let Stmt::Expr(e) = &m.stmts[0] else { panic!() };
            let ExprKind::Call { callee, args, .. } = &e.kind else { panic!() };
            let ExprKind::Member { obj, name: key, .. } = &callee.kind else { panic!() };
            assert_eq!(key, &name);
            assert!(matches!(&obj.kind, ExprKind::Ident(id) if id == &name));
            assert!(matches!(&args[0].kind, ExprKind::Str(text) if text == &"y".repeat(n)));
            assert!(matches!(&args[1].kind, ExprKind::Str(text) if text == &name));
        }
    }

    #[test]
    fn parsed_names_and_literals_outlive_the_input() {
        let reference = parse_type_text(&String::from(r"foo.\u0062ar"), false).unwrap();
        assert!(matches!(reference, Type::Reference { name, .. } if name == "foo.bar"));
        let literal = parse_type_text(&String::from(r"`a\nb`"), false).unwrap();
        assert!(matches!(literal, Type::StringLiteral(s) if s == "a\nb"));
        let src = r"class A { #a = 1; b() { return this.#a; } } const x = { name, other: 2 };";
        assert!(parse_module(src, Lang::Ts).is_ok());
    }

    #[test]
    fn speculative_slash_failure_reports_the_lexical_error() {
        // "of" can precede a regex or be a binding. As a default expression
        // it is the dividend, so the backslash must start an identifier escape.
        let src = r"const f = (x = of /\x/i) => x;";
        for lang in [Lang::Ts, Lang::Js] {
            let error = parse_module(src, lang).unwrap_err();
            assert_eq!(error.code, 1127);
            assert_eq!(error.message, "Invalid escape in identifier");
            assert_eq!(error.span.start, src.find(r"\x").unwrap());
            assert_eq!(parse_module_strip(src, lang).unwrap_err(), error);
        }
    }

    #[test]
    fn failed_speculation_does_not_index_the_file_or_mask_the_next_error() {
        let src = "λ < x;\nconst 变量 = ;";
        let mut p = Parser::new(src, Lang::Ts, false).unwrap();
        p.list_stmt().unwrap();
        assert!(p.lines.get().is_none());
        let err = p.list_stmt().unwrap_err().diagnostic();
        assert_eq!(err.span.start, src.rfind(';').unwrap());
        assert_eq!((err.code, err.span.line, err.span.column), (1005, 2, 12));
        assert_eq!(err.message, "Expression expected");
        assert_eq!(err, parse_module_strip(src, Lang::Ts).unwrap_err());

        let mut p = Parser::new("x", Lang::Ts, false).unwrap();
        let attempt = p.try_parse(|p| {
            assert!(p.try_parse(|p| p.expect_punct("?")).is_none());
            assert!(p.try_parse(|p| p.ident()).is_some());
            p.expect_punct(";")
        });
        assert!(attempt.is_none());
        assert!(p.lines.get().is_none());
        let error = p.expect_punct("=").unwrap_err().diagnostic();
        assert_eq!(error.span.start, 0);
        assert_eq!(error.message, "'=' expected");
    }

    #[test]
    fn speculative_diagnostics_keep_utf8_positions_and_reuse_lines() {
        let src = "const λ = 1;\nλ < x";
        let mut p = Parser::new(src, Lang::Ts, false).unwrap();
        assert!(p.lines.get().is_none());
        let first = p.err("one").diagnostic();
        assert_eq!((first.span.line, first.span.column), (1, 1));
        let index = p.lines.get().unwrap() as *const _;
        while !p.at_eof() && !p.is_punct("<") {
            p.advance();
        }
        let next = p.err("two").diagnostic();
        assert_eq!((next.span.line, next.span.column), (2, 3));
        assert!(core::ptr::eq(index, p.lines.get().unwrap()));
        assert!(parse_module(src, Lang::Ts).is_ok());
    }
}
