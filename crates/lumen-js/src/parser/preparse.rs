//! Syntax-only validation of a function body the parser is about to skip.
//!
//! A lazily parsed body must still report its early errors at load. The full parser does that by
//! building (and dropping) the whole AST of every body; this pass walks the same grammar over the
//! token vector without building anything. It only ever answers "valid" or "not sure": anything
//! it does not model exactly (classes, `super`, ...) or any error it finds returns `None`, and
//! the caller runs the full checking parse, which also produces the precise error. So the rules here must accept a subset of what the full parser
//! accepts and may never accept more.

use super::*;

/// What the checking parse of a body reports besides errors.
pub(super) struct Outcome {
    /// Each nested block, object and binding pattern consumed its own braces.
    /// The top-level statement loop therefore stops on the function's `}`.
    pub close: usize,
    /// The first lexical binding a parameter may not share.
    pub clash: Option<String>,
    /// Private names referenced in the body.
    pub private: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Id {
    Normal,
    EvalArgs,
    Undefined,
}

/// The shape of the expression just parsed, as far as later rules look at it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum K {
    Ident(Id),
    /// A member access; `true` for a private name (`a.#x`).
    Member(bool),
    Index,
    Call,
    OptChain,
    Super,
    /// An unparenthesized `&&` / `||` expression (`??` may not mix with these).
    AndOr,
    Other,
}

/// What a statement turned out to be, for the single-statement-context rules.
#[derive(Clone, Copy, PartialEq, Eq)]
enum S {
    Plain,
    Lexical,
    Func { plain: bool },
}

enum Pk<'a> {
    Ident(&'a Name),
    Keyword,
    Str(bool),
    Other,
}

struct Params {
    simple: bool,
    count: usize,
    first_rest: bool,
}

impl Parser {
    /// Validate the body whose `{` is token `open`, returning its closing token.
    pub(super) fn preparse_body(&mut self, open: usize, params: &[&str]) -> Option<Outcome> {
        if self.ts.is_some() || self.jsx.is_some() || self.in_static_block {
            return None;
        }
        // The new function boundary isolates the caller's declarations. Keep
        // the stack allocation across siblings, including a failed attempt
        // that leaves nested blocks or functions open for the full parser.
        let depth = self.decl_scopes.depth;
        let mut pre = Pre {
            stack_low: self.stack_low,
            bracket_tables: &self.bracket_tables,
            toks: &self.toks,
            in_sub: false,
            pos: open + 1,
            bad: false,
            strict: self.strict,
            module: self.module,
            in_generator: self.in_generator,
            in_async: self.in_async,
            in_params: false,
            no_in: false,
            forbid_arguments: self.no_arguments_refs || self.in_field_init,
            super_prop_ok: self.super_prop_ok,
            super_call_ok: self.super_call_ok,
            iter_depth: 0,
            switch_depth: 0,
            labels: Vec::new(),
            iter_labels: Vec::new(),
            scopes: &mut self.decl_scopes,
            bindings: Vec::new(),
            private: Vec::new(),
            depth: 0,
            stmts: 0,
            chain: 0,
            last_paren: false,
        };
        let result = pre.top(params);
        pre.scopes.truncate(depth);
        result
    }
}

struct Pre<'a> {
    stack_low: usize,
    bracket_tables: &'a std::cell::RefCell<BracketTable>,
    toks: &'a TokVec,
    /// Inside a template substitution's own token list.
    in_sub: bool,
    pos: usize,
    /// Set by a token the pass does not model (an escaped keyword, a strict-mode octal).
    bad: bool,
    strict: bool,
    module: bool,
    in_generator: bool,
    in_async: bool,
    in_params: bool,
    no_in: bool,
    forbid_arguments: bool,
    super_prop_ok: bool,
    super_call_ok: bool,
    iter_depth: u32,
    switch_depth: u32,
    labels: Vec<Name>,
    iter_labels: Vec<Name>,
    scopes: &'a mut DeclScopes,
    /// Binding patterns, parameter lists and their nested defaults share
    /// this buffer. Each list owns only the suffix it appended. All token
    /// lists (including substitutions) outlive this syntax-only pass.
    bindings: Vec<&'a Name>,
    private: Vec<Name>,
    depth: u32,
    stmts: u32,
    chain: u32,
    last_paren: bool,
}

/// Nesting beyond this is left to the full parser, which owns the "too deep" errors.
const MAX_DEPTH: u32 = 600;
const MAX_CHAIN: u32 = 96;

impl<'a> Pre<'a> {
    fn top(&mut self, params: &[&str]) -> Option<Outcome> {
        self.scopes.push(true);
        while !self.is_p("}") {
            if matches!(self.kind(), Tok::Eof) {
                return None;
            }
            self.stmt(false)?;
            if self.bad {
                return None;
            }
        }
        if self.bad {
            return None;
        }
        let scope = self.scopes.active().last()?;
        let mut private: Vec<String> = Vec::new();
        for n in &self.private {
            if !private.iter().any(|p| p == n.as_str()) {
                private.push(n.to_string());
            }
        }
        Some(Outcome {
            close: self.pos,
            clash: scope.parameter_clash(params.iter().copied()).map(str::to_owned),
            private,
        })
    }

    // ----- token access -----------------------------------------------------------------------

    #[inline]
    fn kind(&self) -> &'a Tok {
        let toks: &'a TokVec = self.toks;
        &toks[self.pos].kind
    }
    #[inline]
    fn tok(&self) -> &'a Token {
        let toks: &'a TokVec = self.toks;
        &toks[self.pos]
    }
    #[inline]
    fn peek(&self, ahead: usize) -> Option<&'a Tok> {
        let toks: &'a TokVec = self.toks;
        toks.get(self.pos + ahead).map(|t| &t.kind)
    }
    fn nl_at(&self, ahead: usize) -> bool {
        self.toks.get(self.pos + ahead).is_some_and(|t| t.nl_before())
    }
    #[inline]
    fn advance(&mut self) {
        let t = self.tok();
        if (t.escaped() && !matches!(t.kind, Tok::Str(_))) || (t.legacy_octal() && self.strict) {
            self.bad = true;
        }
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
    }
    #[inline(always)]
    fn is_p(&self, p: &str) -> bool {
        matches!(self.kind(), Tok::Punct(x) if x.is(p))
    }
    #[inline(always)]
    fn is_kw(&self, k: &str) -> bool {
        matches!(self.kind(), Tok::Keyword(x) if x.is(k))
    }
    #[inline]
    fn is_word(&self, w: &str) -> bool {
        matches!(self.kind(), Tok::Ident(x) if x == w)
    }
    #[inline(always)]
    fn eat_p(&mut self, p: &str) -> bool {
        if self.is_p(p) {
            self.advance();
            true
        } else {
            false
        }
    }
    #[inline(always)]
    fn eat_kw(&mut self, k: &str) -> bool {
        if self.is_kw(k) {
            self.advance();
            true
        } else {
            false
        }
    }
    #[inline(always)]
    fn expect_p(&mut self, p: &str) -> Option<()> {
        self.eat_p(p).then_some(())
    }
    fn at_eof(&self) -> bool {
        matches!(self.kind(), Tok::Eof)
    }
    fn can_end_stmt(&self) -> bool {
        self.is_p(";") || self.is_p("}") || self.at_eof() || self.tok().nl_before()
    }
    fn semicolon(&mut self) -> Option<()> {
        if self.eat_p(";") || self.can_end_stmt() {
            Some(())
        } else {
            None
        }
    }

    fn matching_paren(&self, open: usize) -> Option<usize> {
        if self.in_sub {
            scan_paren(self.toks, open, usize::MAX)
        } else {
            self.bracket_tables.borrow_mut().matching_paren(self.toks, open)
        }
    }

    // ----- scopes and limits ------------------------------------------------------------------

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH || (self.depth & 15 == 1 && crate::stack::headroom_above(self.stack_low).is_none()) {
            return None;
        }
        let r = f(self);
        self.depth -= 1;
        r
    }
    fn chained<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let saved = self.chain;
        let r = f(self);
        self.chain = saved;
        r
    }
    fn chain_link(&mut self) -> Option<()> {
        self.chain += 1;
        if self.chain > 8 {
            if self.chain > MAX_CHAIN {
                return None;
            }
            let room = crate::stack::headroom_above(self.stack_low)?;
            if room / CHAIN_LINK_BYTES <= self.chain as usize + 8 {
                return None;
            }
        }
        Some(())
    }

    // ----- statements -------------------------------------------------------------------------

    fn stmt(&mut self, single: bool) -> Option<S> {
        self.stmts = self.stmts.wrapping_add(1);
        if self.stmts & 7 == 0 && crate::stack::headroom_above(self.stack_low).is_none() {
            return None;
        }
        match self.kind() {
            Tok::Punct(Punct::LBrace) => {
                self.advance();
                self.block_rest(None)?;
                Some(S::Plain)
            }
            Tok::Punct(Punct::Semi) => {
                self.advance();
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Var) => {
                self.var_decl(DeclKind::Var)?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Const) => {
                self.var_decl(DeclKind::Const)?;
                Some(S::Lexical)
            }
            Tok::Ident(w)
                if w == "let"
                    && matches!(self.peek(1), Some(Tok::Ident(_) | Tok::Punct(Punct::LBracket | Punct::LBrace)))
                    && (!single || matches!(self.peek(1), Some(Tok::Punct(Punct::LBracket)))) =>
            {
                self.var_decl(DeclKind::Let)?;
                Some(S::Lexical)
            }
            Tok::Ident(w) if w == "using" && matches!(self.peek(1), Some(Tok::Ident(_))) => None,
            Tok::Ident(w)
                if w == "await"
                    && self.in_async
                    && matches!(self.peek(1), Some(Tok::Ident(u)) if u == "using") =>
            {
                None
            }
            Tok::Keyword(Keyword::Function) => {
                let f = self.function(false, false)?;
                let name = f.name?;
                if !single {
                    self.declare_fn(name, f.is_async, f.is_gen)?;
                }
                Some(S::Func {
                    plain: !f.is_async && !f.is_gen,
                })
            }
            Tok::Ident(w)
                if w == "async"
                    && matches!(self.peek(1), Some(Tok::Keyword(Keyword::Function)))
                    && !self.nl_at(1) =>
            {
                self.advance();
                let f = self.function(true, false)?;
                let name = f.name?;
                if !single {
                    self.declare_fn(name, f.is_async, f.is_gen)?;
                }
                Some(S::Func { plain: false })
            }
            Tok::Keyword(Keyword::Class | Keyword::Import | Keyword::Export) | Tok::Punct(Punct::At) => None,
            Tok::Keyword(Keyword::If) => {
                self.advance();
                self.expect_p("(")?;
                self.expr()?;
                self.expect_p(")")?;
                self.substatement(true)?;
                if self.eat_kw("else") {
                    self.substatement(true)?;
                }
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::While) => {
                self.advance();
                self.expect_p("(")?;
                self.expr()?;
                self.expect_p(")")?;
                self.loop_body()?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::With) => {
                if self.strict {
                    return None;
                }
                self.advance();
                self.expect_p("(")?;
                self.expr()?;
                self.expect_p(")")?;
                self.substatement(false)?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Do) => {
                self.advance();
                self.loop_body()?;
                if !self.eat_kw("while") {
                    return None;
                }
                self.expect_p("(")?;
                self.expr()?;
                self.expect_p(")")?;
                self.eat_p(";");
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::For) => {
                self.scopes.push(false);
                self.for_inner()?;
                self.scopes.pop()?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Return) => {
                self.advance();
                if !self.can_end_stmt() {
                    self.expr()?;
                }
                self.semicolon()?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Break) => {
                self.advance();
                match self.opt_label() {
                    Some(label) => {
                        if !self.labels.contains(&label) {
                            return None;
                        }
                    }
                    None => {
                        if self.iter_depth == 0 && self.switch_depth == 0 {
                            return None;
                        }
                    }
                }
                self.semicolon()?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Continue) => {
                self.advance();
                match self.opt_label() {
                    Some(label) => {
                        if !self.labels.contains(&label) || !self.iter_labels.contains(&label) {
                            return None;
                        }
                    }
                    None => {
                        if self.iter_depth == 0 {
                            return None;
                        }
                    }
                }
                self.semicolon()?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Throw) => {
                self.advance();
                if self.tok().nl_before() {
                    return None;
                }
                self.expr()?;
                self.semicolon()?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Try) => {
                self.try_stmt()?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Switch) => {
                self.switch_stmt()?;
                Some(S::Plain)
            }
            Tok::Keyword(Keyword::Debugger) => {
                self.advance();
                self.semicolon()?;
                Some(S::Plain)
            }
            Tok::Ident(_) if matches!(self.peek(1), Some(Tok::Punct(Punct::Colon))) => self.labeled(),
            _ => {
                self.expr()?;
                self.semicolon()?;
                Some(S::Plain)
            }
        }
    }

    fn opt_label(&mut self) -> Option<Name> {
        if self.tok().nl_before() {
            return None;
        }
        let Tok::Ident(name) = self.kind() else {
            return None;
        };
        let name = name.clone();
        self.advance();
        Some(name)
    }

    fn check_label(&self, name: &str) -> Option<()> {
        let reserved = (name == "yield" && (self.strict || self.in_generator))
            || (self.strict
                && matches!(
                    name,
                    "let"
                        | "implements"
                        | "interface"
                        | "package"
                        | "private"
                        | "protected"
                        | "public"
                        | "static"
                ))
            || (name == "await" && (self.module || self.in_async))
            || name.starts_with('#');
        (!reserved).then_some(())
    }

    fn labeled(&mut self) -> Option<S> {
        let mut chain: Vec<Name> = Vec::new();
        loop {
            let Tok::Ident(name) = self.kind() else {
                break;
            };
            if !matches!(self.peek(1), Some(Tok::Punct(Punct::Colon))) {
                break;
            }
            self.check_label(name)?;
            if self.labels.contains(name) {
                return None;
            }
            let name = name.clone();
            self.advance();
            self.advance();
            self.labels.push(name.clone());
            chain.push(name);
        }
        let iter_ahead = matches!(self.kind(), Tok::Keyword(Keyword::For | Keyword::While | Keyword::Do));
        if iter_ahead {
            self.iter_labels.extend(chain.iter().cloned());
        }
        let result = if !self.strict && self.is_kw("function") {
            let f = self.function(false, false)?;
            if f.is_async || f.is_gen {
                return None;
            }
            self.declare_fn(f.name?, false, false)?;
            S::Func { plain: false }
        } else {
            self.substatement(true)?;
            S::Plain
        };
        for _ in &chain {
            self.labels.pop();
            if iter_ahead {
                self.iter_labels.pop();
            }
        }
        Some(result)
    }

    /// The body of an `if`/loop/`with`: no lexical or class declaration, and a plain function
    /// declaration only where Annex B allows it.
    fn substatement(&mut self, annexb_fn: bool) -> Option<()> {
        match self.stmt(true)? {
            S::Plain => Some(()),
            S::Lexical => None,
            S::Func { plain } => (plain && annexb_fn && !self.strict).then_some(()),
        }
    }

    fn loop_body(&mut self) -> Option<()> {
        // Restore rather than decrement: a nested function body that fails leaves its own
        // `iter_depth = 0` behind (`fn_body` restores only on success), and that `None` reaches
        // here with the count already reset.
        let saved = self.iter_depth;
        self.iter_depth += 1;
        let r = self.substatement(false);
        self.iter_depth = saved;
        r
    }

    /// The rest of a `{ ... }` block whose `{` is consumed.
    fn block_rest(&mut self, catch: Option<&Name>) -> Option<()> {
        self.scopes.push(false);
        while !self.is_p("}") {
            if self.at_eof() {
                return None;
            }
            self.stmt(false)?;
            if self.bad {
                return None;
            }
        }
        self.advance();
        if let Some(name) = catch {
            let scope = self.scopes.active_mut().last_mut()?;
            if scope.lexical.contains(name) || scope.fn_lexical.contains(name) {
                return None;
            }
        }
        self.scopes.pop()
    }

    fn declare_fn(&mut self, name: &Name, is_async: bool, is_gen: bool) -> Option<()> {
        scope_declare_fn(self.scopes, name, is_async, is_gen, self.strict).then_some(())
    }

    fn declare_name(&mut self, kind: DeclKind, name: &Name) -> Option<()> {
        if kind != DeclKind::Var && name == "let" {
            return None;
        }
        scope_declare_binding(self.scopes, kind, name).then_some(())
    }

    fn declare_bindings(&mut self, kind: DeclKind, start: usize) -> Option<()> {
        for i in start..self.bindings.len() {
            self.declare_name(kind, self.bindings[i])?;
        }
        self.bindings.truncate(start);
        Some(())
    }

    fn var_decl(&mut self, kind: DeclKind) -> Option<()> {
        self.advance();
        loop {
            let start = self.bindings.len();
            let simple = if matches!(self.kind(), Tok::Ident(_)) {
                Some(self.binding_name()?)
            } else {
                self.binding_pattern()?;
                None
            };
            if self.eat_p("=") {
                self.assign()?;
            } else if kind == DeclKind::Const || simple.is_none() {
                return None;
            }
            // Any conflict hands the full declaration to the diagnostic parser.
            if let Some(name) = simple {
                self.declare_name(kind, name)?;
            } else {
                self.declare_bindings(kind, start)?;
            }
            if !self.eat_p(",") {
                break;
            }
        }
        self.semicolon()
    }

    fn try_stmt(&mut self) -> Option<()> {
        self.advance();
        self.expect_p("{")?;
        self.block_rest(None)?;
        let mut handled = false;
        if self.eat_kw("catch") {
            handled = true;
            // Destructured catch bindings need the full parser's extra
            // lexical scope. A plain name permits a hoisted var (Annex B).
            let param = if self.eat_p("(") {
                let name = self.binding_name()?;
                self.expect_p(")")?;
                Some(name)
            } else {
                None
            };
            self.expect_p("{")?;
            self.block_rest(param)?;
        }
        if self.eat_kw("finally") {
            handled = true;
            self.expect_p("{")?;
            self.block_rest(None)?;
        }
        handled.then_some(())
    }

    fn switch_stmt(&mut self) -> Option<()> {
        self.scopes.push(false);
        self.advance();
        self.expect_p("(")?;
        self.expr()?;
        self.expect_p(")")?;
        self.expect_p("{")?;
        self.switch_depth += 1;
        let mut seen_default = false;
        while !self.is_p("}") && !self.at_eof() {
            if self.eat_kw("case") {
                self.expr()?;
            } else if self.eat_kw("default") {
                if seen_default {
                    return None;
                }
                seen_default = true;
            } else {
                return None;
            }
            self.expect_p(":")?;
            while !self.is_p("}") && !self.is_kw("case") && !self.is_kw("default") && !self.at_eof()
            {
                self.stmt(false)?;
                if self.bad {
                    return None;
                }
            }
        }
        self.switch_depth -= 1;
        self.expect_p("}")?;
        self.scopes.pop()?;
        Some(())
    }

    fn for_inner(&mut self) -> Option<()> {
        self.advance();
        if self.is_word("await") {
            return None;
        }
        self.expect_p("(")?;
        let decl = if self.is_kw("var") {
            self.advance();
            Some(DeclKind::Var)
        } else if self.is_kw("const") {
            self.advance();
            Some(DeclKind::Const)
        } else if self.is_word("let")
            && matches!(self.peek(1), Some(Tok::Ident(_) | Tok::Punct(Punct::LBracket | Punct::LBrace)))
        {
            self.advance();
            Some(DeclKind::Let)
        } else if self.is_word("using") && matches!(self.peek(1), Some(Tok::Ident(_))) {
            return None;
        } else if self.is_word("await") {
            return None;
        } else {
            None
        };

        if let Some(kind) = decl {
            let start = self.bindings.len();
            let first_simple = self.binding_pattern()?;
            if self.is_kw("in") || self.is_word("of") {
                let of = self.is_word("of");
                self.advance();
                self.declare_bindings(kind, start)?;
                if of {
                    self.assign()?;
                } else {
                    self.expr_allow_in()?;
                }
                self.expect_p(")")?;
                return self.loop_body();
            }
            let first_has_init = self.eat_p("=");
            if first_has_init {
                self.assign_no_in()?;
            }
            let mut missing_init = !first_has_init && (!first_simple || kind == DeclKind::Const);
            if !self.strict
                && kind == DeclKind::Var
                && first_simple
                && first_has_init
                && self.is_kw("in")
            {
                return None;
            }
            while self.eat_p(",") {
                let simple = self.binding_pattern()?;
                if self.eat_p("=") {
                    self.assign_no_in()?;
                } else if !simple || kind == DeclKind::Const {
                    missing_init = true;
                }
            }
            self.expect_p(";")?;
            if missing_init {
                return None;
            }
            self.declare_bindings(kind, start)?;
            return self.finish_c_for();
        }

        if self.eat_p(";") {
            return self.finish_c_for();
        }
        let bare_async = self.is_word("async");
        let let_head = self.is_word("let");
        let init = self.expr_no_in()?;
        if self.is_kw("in") || self.is_word("of") {
            let of = self.is_word("of");
            if of && let_head {
                return None;
            }
            self.advance();
            if of {
                self.assign()?;
            } else {
                self.expr_allow_in()?;
            }
            self.expect_p(")")?;
            self.loop_body()?;
            if of && bare_async {
                return None;
            }
            return match init {
                K::Ident(Id::Normal) => Some(()),
                K::Ident(Id::EvalArgs) => (!self.strict).then_some(()),
                K::Member(_) | K::Index => Some(()),
                _ => None,
            };
        }
        self.expect_p(";")?;
        self.finish_c_for()
    }

    fn finish_c_for(&mut self) -> Option<()> {
        if !self.is_p(";") {
            self.expr()?;
        }
        self.expect_p(";")?;
        if !self.is_p(")") {
            self.expr()?;
        }
        self.expect_p(")")?;
        self.loop_body()
    }

    // ----- bindings ---------------------------------------------------------------------------

    fn binding_ident(&mut self) -> Option<()> {
        let name = self.binding_name()?;
        self.bindings.push(name);
        Some(())
    }

    fn binding_name(&mut self) -> Option<&'a Name> {
        let Tok::Ident(name) = self.kind() else {
            return None;
        };
        if name.starts_with('#')
            || (self.strict && is_strict_reserved_binding(name))
            || ((self.in_async || self.module) && name == "await")
            || (self.in_generator && name == "yield")
        {
            return None;
        }
        self.advance();
        Some(name)
    }

    /// A binding target; `true` when it is a plain identifier.
    fn binding_pattern(&mut self) -> Option<bool> {
        match self.kind() {
            Tok::Punct(Punct::LBracket) => {
                self.nested(Self::array_pattern)?;
                Some(false)
            }
            Tok::Punct(Punct::LBrace) => {
                self.nested(Self::object_pattern)?;
                Some(false)
            }
            _ => {
                self.binding_ident()?;
                Some(true)
            }
        }
    }

    fn array_pattern(&mut self) -> Option<()> {
        self.expect_p("[")?;
        while !self.is_p("]") {
            if self.is_p(",") {
                self.advance();
                continue;
            }
            if self.eat_p("...") {
                self.binding_pattern()?;
                break;
            }
            self.binding_pattern()?;
            if self.eat_p("=") {
                self.assign()?;
            }
            if !self.eat_p(",") {
                break;
            }
        }
        self.expect_p("]")
    }

    fn object_pattern(&mut self) -> Option<()> {
        self.expect_p("{")?;
        while !self.is_p("}") {
            if self.eat_p("...") {
                self.binding_ident()?;
                break;
            }
            let key = self.prop_key()?;
            if self.eat_p(":") {
                self.binding_pattern()?;
                if self.eat_p("=") {
                    self.assign()?;
                }
            } else {
                let Pk::Ident(name) = key else {
                    return None;
                };
                self.check_shorthand(name)?;
                if self.strict && is_strict_reserved_binding(name) {
                    return None;
                }
                self.bindings.push(name);
                if self.eat_p("=") {
                    self.assign()?;
                }
            }
            if !self.eat_p(",") {
                break;
            }
        }
        self.expect_p("}")
    }

    fn check_shorthand(&self, name: &str) -> Option<()> {
        if name.starts_with('#')
            || (self.strict
                && is_strict_reserved_binding(name)
                && name != "eval"
                && name != "arguments")
            || ((self.in_async || self.module) && name == "await")
            || (self.in_generator && name == "yield")
        {
            None
        } else {
            Some(())
        }
    }

    // ----- expressions ------------------------------------------------------------------------

    fn expr(&mut self) -> Option<K> {
        let first = self.assign()?;
        if self.is_p(",") {
            while self.eat_p(",") {
                self.assign()?;
            }
            Some(K::Other)
        } else {
            Some(first)
        }
    }
    fn expr_allow_in(&mut self) -> Option<K> {
        let saved = std::mem::replace(&mut self.no_in, false);
        let r = self.expr();
        self.no_in = saved;
        r
    }
    fn assign_allow_in(&mut self) -> Option<K> {
        let saved = std::mem::replace(&mut self.no_in, false);
        let r = self.assign();
        self.no_in = saved;
        r
    }
    fn assign_no_in(&mut self) -> Option<K> {
        let saved = std::mem::replace(&mut self.no_in, true);
        let r = self.assign();
        self.no_in = saved;
        r
    }
    fn expr_no_in(&mut self) -> Option<K> {
        let saved = std::mem::replace(&mut self.no_in, true);
        let r = self.expr();
        self.no_in = saved;
        r
    }

    fn assign(&mut self) -> Option<K> {
        if self.in_generator && self.is_word("yield") {
            return self.yield_expr();
        }
        let mut left = match assignment_head(self.toks, self.pos, false, |i| self.matching_paren(i)) {
            Some(AssignHead::Arrow(is_async)) => return self.parse_arrow(is_async),
            Some(AssignHead::Atom) => return self.nested(|p| p.chained(|p| {
                let value = p.primary()?;
                p.chain_link()?;
                Some(value)
            })),
            Some(AssignHead::Postfix) => self.nested(Self::postfix)?,
            None => {
                if matches!(self.kind(), Tok::Punct(Punct::LBracket | Punct::LBrace)) {
                    // A literal followed by `=` is a destructuring assignment target.
                    let close = self.matching_paren(self.pos)?;
                    if matches!(
                        self.toks.get(close + 1).map(|t| &t.kind),
                        Some(Tok::Punct(Punct::Assign))
                    ) {
                        self.assign_pattern()?;
                        self.expect_p("=")?;
                        self.nested(Self::assign)?;
                        return Some(K::Other);
                    }
                }
                self.binary_operand(0)?
            }
        };
        if expression_end(self.kind()) {
            return Some(left);
        }
        left = self.binary(left, 0)?;
        if self.eat_p("?") {
            self.nested(Self::assign_allow_in)?;
            self.expect_p(":")?;
            self.nested(Self::assign)?;
            left = K::Other;
        }
        if let Tok::Punct(op) = self.kind() {
            if op.is_assignment() {
                match left {
                    K::Ident(Id::Normal | Id::Undefined) | K::Member(_) | K::Index => {}
                    K::Ident(Id::EvalArgs) if !self.strict => {}
                    _ => return None,
                }
                self.advance();
                self.nested(Self::assign)?;
                return Some(K::Other);
            }
        }
        Some(left)
    }

    /// An array or object literal read as a destructuring assignment pattern.
    fn assign_pattern(&mut self) -> Option<()> {
        self.nested(|s| {
            if s.is_p("[") {
                s.array_assign_pattern()
            } else {
                s.object_assign_pattern()
            }
        })
    }

    /// A simple assignment target: an identifier or a member access.
    fn simple_target(&mut self) -> Option<()> {
        match self.lhs()? {
            K::Ident(Id::Normal) | K::Member(_) | K::Index => Some(()),
            K::Ident(Id::EvalArgs) if !self.strict => Some(()),
            _ => None,
        }
    }

    fn pattern_target(&mut self) -> Option<()> {
        if matches!(self.kind(), Tok::Punct(Punct::LBracket | Punct::LBrace)) {
            let close = self.matching_paren(self.pos)?;
            if matches!(
                self.toks.get(close + 1).map(|t| &t.kind),
                Some(Tok::Punct(Punct::Assign | Punct::Comma | Punct::RBracket | Punct::RBrace))
            ) {
                return self.assign_pattern();
            }
        }
        self.simple_target()
    }

    fn array_assign_pattern(&mut self) -> Option<()> {
        self.expect_p("[")?;
        let saved = std::mem::replace(&mut self.no_in, false);
        while !self.is_p("]") {
            if self.is_p(",") {
                self.advance();
                continue;
            }
            if self.eat_p("...") {
                self.pattern_target()?;
                if !self.is_p("]") {
                    return None;
                }
                break;
            }
            self.pattern_target()?;
            if self.eat_p("=") {
                self.assign()?;
            }
            if !self.eat_p(",") {
                break;
            }
        }
        self.no_in = saved;
        self.expect_p("]")
    }

    fn object_assign_pattern(&mut self) -> Option<()> {
        self.expect_p("{")?;
        let saved = std::mem::replace(&mut self.no_in, false);
        while !self.is_p("}") {
            if self.eat_p("...") {
                self.simple_target()?;
                if !self.is_p("}") {
                    return None;
                }
                break;
            }
            let key = self.prop_key()?;
            if self.eat_p(":") {
                self.pattern_target()?;
            } else {
                let Pk::Ident(name) = key else {
                    return None;
                };
                self.check_shorthand(name)?;
                if (self.strict && (name == "eval" || name == "arguments"))
                    || (name == "arguments" && self.forbid_arguments)
                {
                    return None;
                }
            }
            if self.eat_p("=") {
                self.assign()?;
            }
            if !self.eat_p(",") {
                break;
            }
        }
        self.no_in = saved;
        self.expect_p("}")
    }

    fn yield_expr(&mut self) -> Option<K> {
        if self.in_params {
            return None;
        }
        self.advance();
        let delegate = !self.tok().nl_before() && self.eat_p("*");
        let no_arg = !delegate
            && (self.tok().nl_before()
                || matches!(
                    self.kind(),
                    Tok::Punct(Punct::Semi | Punct::RParen | Punct::RBracket | Punct::RBrace | Punct::Comma | Punct::Colon) | Tok::Eof
                ));
        if !no_arg {
            self.nested(Self::assign)?;
        }
        Some(K::Other)
    }

    fn binary_operand(&mut self, min_prec: u8) -> Option<K> {
        if let Tok::Ident(n) = self.kind() {
            if n.starts_with('#') {
                // `#x in obj`: the brand check, valid only as the left operand of `in`.
                if min_prec > 8 || self.no_in || !matches!(self.peek(1), Some(Tok::Keyword(Keyword::In))) {
                    return None;
                }
                self.private.push(n.clone());
                self.advance();
                self.last_paren = false;
                return Some(K::Other);
            }
        }
        self.unary()
    }

    fn binary(&mut self, left: K, min_prec: u8) -> Option<K> {
        self.chained(|s| s.binary_chain(left, min_prec))
    }

    fn binary_chain(&mut self, mut left: K, min_prec: u8) -> Option<K> {
        let mut left_paren = self.last_paren;
        loop {
            let Some((op, prec)) = binary_op(self.tok(), self.no_in) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            let nullish = op == BinaryOp::Punct(Punct::Nullish);
            if nullish && !left_paren && left == K::AndOr {
                return None;
            }
            self.advance();
            self.chain_link()?;
            let next_prec = op.rhs_precedence(prec);
            let mut right = self.binary_operand(next_prec)?;
            if !expression_end(self.kind()) {
                right = self.binary(right, next_prec)?;
            }
            if nullish && !self.last_paren && right == K::AndOr {
                return None;
            }
            left_paren = false;
            self.last_paren = false;
            left = if matches!(op, BinaryOp::Punct(Punct::AndAnd | Punct::OrOr)) {
                K::AndOr
            } else {
                K::Other
            };
        }
        Some(left)
    }

    fn unary(&mut self) -> Option<K> {
        self.nested(Self::unary_inner)
    }

    fn unary_inner(&mut self) -> Option<K> {
        if self.in_async && self.is_word("await") {
            if self.in_params {
                return None;
            }
            self.advance();
            self.unary()?;
            if self.is_p("**") {
                return None;
            }
            return Some(K::Other);
        }
        let op = match self.kind() {
            Tok::Punct(p @ (Punct::Plus | Punct::Minus | Punct::Bang | Punct::Tilde)) => Some(p.as_str()),
            Tok::Keyword(k @ (Keyword::Typeof | Keyword::Void | Keyword::Delete)) => Some(k.as_str()),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let arg = self.unary()?;
            if op == "delete"
                && ((self.strict && matches!(arg, K::Ident(_))) || arg == K::Member(true)
                    || arg == K::OptChain)
            {
                return None;
            }
            if self.is_p("**") {
                return None;
            }
            return Some(K::Other);
        }
        if self.is_p("++") || self.is_p("--") {
            self.advance();
            let arg = self.unary()?;
            self.update_target(arg)?;
            return Some(K::Other);
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Option<K> {
        let expr = self.lhs()?;
        if !self.tok().nl_before() && matches!(self.kind(), Tok::Punct(Punct::Inc | Punct::Dec)) {
            self.advance();
            self.update_target(expr)?;
            return Some(K::Other);
        }
        Some(expr)
    }

    fn update_target(&self, k: K) -> Option<()> {
        match k {
            K::Ident(Id::Normal) | K::Member(_) | K::Index => Some(()),
            K::Ident(Id::EvalArgs) if !self.strict => Some(()),
            _ => None,
        }
    }

    fn lhs(&mut self) -> Option<K> {
        self.chained(|p| p.lhs_chain(true))
    }

    fn member_expr(&mut self) -> Option<K> {
        self.chained(|p| p.lhs_chain(false))
    }

    fn lhs_chain(&mut self, calls: bool) -> Option<K> {
        let mut k = if self.is_kw("new") {
            self.advance();
            if self.is_p(".") || (self.in_async && self.is_word("await")) {
                return None;
            }
            let callee = self.nested(Self::member_expr)?;
            if callee == K::OptChain || callee == K::Super {
                return None;
            }
            let had_args = self.is_p("(");
            if had_args {
                self.args()?;
            } else if self.is_p("?.") {
                return None;
            }
            K::Other
        } else {
            self.primary()?
        };
        let mut had_optional = false;
        let mut member_depth = Some(self.chain);
        loop {
            self.chain_link()?;
            let Some(tail) = suffix(self.kind(), calls, false, &mut member_depth, &mut self.chain) else {
                break;
            };
            match tail {
                Suffix::Call => {
                    self.args()?;
                    k = K::Call;
                }
                Suffix::Dot => {
                    self.advance();
                    let private = self.property_name()?;
                    if private && k == K::Super {
                        return None;
                    }
                    k = K::Member(private);
                }
                Suffix::Index => {
                    self.advance();
                    self.expr_allow_in()?;
                    self.expect_p("]")?;
                    k = K::Index;
                }
                Suffix::Template => {
                    let Tok::Template(parts) = self.kind() else { unreachable!() };
                    if had_optional {
                        return None;
                    }
                    self.advance();
                    self.template(parts, true)?;
                    k = K::Other;
                }
                Suffix::Optional => {
                    had_optional = true;
                    self.advance();
                    if self.is_p("(") {
                        self.args()?;
                        k = K::Call;
                    } else if self.eat_p("[") {
                        self.expr_allow_in()?;
                        self.expect_p("]")?;
                        k = K::Index;
                    } else {
                        k = K::Member(self.property_name()?);
                    }
                }
                Suffix::Type => unreachable!(),
            }
        }
        Some(if had_optional { K::OptChain } else { k })
    }

    /// A property name after `.`: any identifier or keyword; `true` for a private name.
    fn property_name(&mut self) -> Option<bool> {
        match self.kind() {
            Tok::Ident(n) => {
                let private = n.starts_with('#');
                if private {
                    self.private.push(n.clone());
                }
                self.advance();
                Some(private)
            }
            Tok::Keyword(_) => {
                self.advance();
                Some(false)
            }
            _ => None,
        }
    }

    fn args(&mut self) -> Option<()> {
        self.expect_p("(")?;
        let saved = std::mem::replace(&mut self.no_in, false);
        while !self.is_p(")") {
            self.eat_p("...");
            self.assign()?;
            if !self.eat_p(",") {
                break;
            }
        }
        self.no_in = saved;
        self.expect_p(")")
    }

    // Keep references and simple values out of the larger stack frame
    // needed for functions, regular expressions and nested syntax.
    #[inline(always)]
    fn primary(&mut self) -> Option<K> {
        self.last_paren = false;
        match self.kind() {
            Tok::Num(_) | Tok::BigInt(_) | Tok::Str(_) | Tok::Data(_) => {
                self.advance();
                Some(K::Other)
            }
            Tok::Keyword(Keyword::True | Keyword::False | Keyword::Null | Keyword::This) => {
                self.advance();
                Some(K::Other)
            }
            Tok::Ident(n) => {
                if n == "async"
                    && matches!(self.peek(1), Some(Tok::Keyword(Keyword::Function)))
                    && !self.nl_at(1)
                {
                    return self.compound_primary();
                }
                self.ident_ref(n.as_str())
            }
            _ => self.compound_primary(),
        }
    }

    fn compound_primary(&mut self) -> Option<K> {
        match self.kind() {
            Tok::Template(parts) => {
                self.advance();
                self.template(parts, false)?;
                Some(K::Other)
            }
            Tok::Regex(re) => {
                self.advance();
                crate::regex::Regex::new(&re.body, &re.flags).ok()?;
                Some(K::Other)
            }
            Tok::Keyword(Keyword::Super) => {
                self.advance();
                let ok = if self.is_p(".") || self.is_p("[") {
                    self.super_prop_ok
                } else {
                    self.is_p("(") && self.super_call_ok
                };
                ok.then_some(K::Super)
            }
            Tok::Keyword(Keyword::Function) => {
                self.function(false, true)?;
                Some(K::Other)
            }
            Tok::Ident(_) => {
                // The caller recognized an async function expression.
                self.advance();
                self.function(true, true)?;
                Some(K::Other)
            }
            Tok::Punct(Punct::LParen) => {
                self.advance();
                let inner = self.expr_allow_in()?;
                self.expect_p(")")?;
                self.last_paren = true;
                Some(inner)
            }
            Tok::Punct(Punct::LBracket) => {
                self.array()?;
                self.last_paren = false;
                Some(K::Other)
            }
            Tok::Punct(Punct::LBrace) => {
                self.object()?;
                self.last_paren = false;
                Some(K::Other)
            }
            _ => None,
        }
    }

    #[inline(always)]
    fn ident_ref(&mut self, name: &str) -> Option<K> {
        let mut id = Id::Normal;
        match name {
            "arguments" => {
                if self.forbid_arguments {
                    return None;
                }
                id = Id::EvalArgs;
            }
            "eval" => id = Id::EvalArgs,
            "undefined" => id = Id::Undefined,
            "yield" | "await" => {
                if (name == "yield" && self.in_generator)
                    || (name == "await" && (self.in_async || self.module))
                {
                    return None;
                }
                self.advance();
                if self.strict && is_strict_reserved_word(name) {
                    return None;
                }
                // The lexer reads a `/` after these as the start of a regex.
                if matches!(self.kind(), Tok::Regex(_)) {
                    return None;
                }
                return Some(K::Ident(Id::Normal));
            }
            _ => {
                if name.starts_with('#') {
                    return None;
                }
            }
        }
        if self.strict && is_strict_reserved_word(name) {
            return None;
        }
        self.advance();
        Some(K::Ident(id))
    }

    fn array(&mut self) -> Option<()> {
        self.expect_p("[")?;
        let saved = std::mem::replace(&mut self.no_in, false);
        while !self.is_p("]") {
            if self.is_p(",") {
                self.advance();
                continue;
            }
            self.eat_p("...");
            self.assign()?;
            if !self.eat_p(",") {
                break;
            }
        }
        self.no_in = saved;
        self.expect_p("]")
    }

    fn prop_key(&mut self) -> Option<Pk<'a>> {
        match self.kind() {
            Tok::Ident(n) => {
                if n.starts_with('#') {
                    return None;
                }
                self.advance();
                Some(Pk::Ident(n))
            }
            Tok::Keyword(_) => {
                self.advance();
                Some(Pk::Keyword)
            }
            Tok::Str(s) => {
                let proto = &**s == "__proto__";
                self.advance();
                Some(Pk::Str(proto))
            }
            Tok::Num(_) => {
                self.advance();
                Some(Pk::Other)
            }
            Tok::Punct(Punct::LBracket) => {
                self.advance();
                self.assign_allow_in()?;
                self.expect_p("]")?;
                Some(Pk::Other)
            }
            _ => None,
        }
    }

    fn object(&mut self) -> Option<()> {
        self.expect_p("{")?;
        let saved = std::mem::replace(&mut self.no_in, false);
        let mut proto_seen = false;
        while !self.is_p("}") {
            if self.eat_p("...") {
                self.assign()?;
                if !self.eat_p(",") {
                    break;
                }
                continue;
            }
            let accessor = (self.is_word("get") || self.is_word("set"))
                && !matches!(self.peek(1), Some(Tok::Punct(Punct::Colon | Punct::Comma | Punct::RBrace | Punct::LParen)));
            if accessor {
                let is_get = self.is_word("get");
                self.advance();
                self.prop_key()?;
                let params = self.method(false, false)?;
                let arity_ok = if is_get {
                    params.count == 0
                } else {
                    params.count == 1 && !params.first_rest
                };
                if !arity_ok {
                    return None;
                }
                if !self.eat_p(",") {
                    break;
                }
                continue;
            }
            let is_async = self.is_word("async")
                && !matches!(self.peek(1), Some(Tok::Punct(Punct::Colon | Punct::Comma | Punct::RBrace | Punct::LParen | Punct::Assign)));
            if is_async {
                self.advance();
                if self.tok().nl_before() {
                    return None;
                }
            }
            let is_gen = self.eat_p("*");
            let key = self.prop_key()?;
            if (is_async || is_gen) && !self.is_p("(") {
                return None;
            }
            if self.is_p("(") {
                self.method(is_gen, is_async)?;
            } else if self.eat_p(":") {
                let is_proto = match &key {
                    Pk::Ident(n) => n.as_str() == "__proto__",
                    Pk::Str(p) => *p,
                    _ => false,
                };
                if is_proto {
                    if proto_seen {
                        return None;
                    }
                    proto_seen = true;
                }
                self.assign()?;
            } else {
                // Shorthand `{ x }`; `{ x = d }` is only meaningful as a pattern.
                let Pk::Ident(name) = key else {
                    return None;
                };
                self.check_shorthand(name)?;
                if name == "arguments" && self.forbid_arguments {
                    return None;
                }
                if self.is_p("=") {
                    return None;
                }
            }
            if !self.eat_p(",") {
                break;
            }
        }
        self.no_in = saved;
        self.expect_p("}")
    }

    fn template(&mut self, parts: &'a [TplPart], tagged: bool) -> Option<()> {
        if tagged {
            for part in parts {
                if let TplPart::Sub(sub) = part {
                    self.sub_expr(sub)?;
                }
            }
            return Some(());
        }
        self.chained(|s| {
            for part in parts {
                s.chain_link()?;
                match part {
                    TplPart::Str { cooked, .. } => {
                        cooked.as_ref()?;
                    }
                    TplPart::Sub(sub) => s.sub_expr(sub)?,
                }
            }
            Some(())
        })
    }

    fn sub_expr(&mut self, sub: &'a SubToks) -> Option<()> {
        let (toks, pos, in_sub, no_in, last_paren) = (
            self.toks,
            self.pos,
            self.in_sub,
            self.no_in,
            self.last_paren,
        );
        self.toks = &sub.0;
        self.pos = 0;
        self.in_sub = true;
        self.no_in = false;
        let r = self.expr();
        let done = r.is_some() && self.at_eof();
        self.toks = toks;
        self.pos = pos;
        self.in_sub = in_sub;
        self.no_in = no_in;
        self.last_paren = last_paren;
        done.then_some(())
    }

    // ----- functions --------------------------------------------------------------------------

    /// `function` / `async function` (the `async` already consumed), cursor at `function`.
    fn function(&mut self, is_async: bool, is_expr: bool) -> Option<FnInfo<'a>> {
        self.advance();
        let is_gen = self.eat_p("*");
        let mut name = None;
        if let Tok::Ident(n) = self.kind() {
            if n.starts_with('#') {
                return None;
            }
            if !is_expr
                && ((n == "await" && (self.in_async || self.module))
                    || (n == "yield" && (self.in_generator || self.strict)))
            {
                return None;
            }
            if is_expr && ((is_gen && n == "yield") || (is_async && n == "await")) {
                return None;
            }
            name = Some(n);
            self.advance();
        }
        let (sg, sa) = (self.in_generator, self.in_async);
        self.in_generator = is_gen;
        self.in_async = is_async;
        let sargs = std::mem::replace(&mut self.forbid_arguments, false);
        let ssuper = std::mem::replace(&mut self.super_prop_ok, false);
        let scall = std::mem::replace(&mut self.super_call_ok, false);
        let start = self.bindings.len();
        let params = self.params()?;
        let body_strict = self.fn_body(start, params.simple)?;
        self.forbid_arguments = sargs;
        self.super_prop_ok = ssuper;
        self.super_call_ok = scall;
        self.in_generator = sg;
        self.in_async = sa;
        let strict = body_strict || self.strict;
        let pnames = &self.bindings[start..];
        if strict {
            if name.is_some_and(|n| is_strict_reserved_binding(n)) {
                return None;
            }
            if pnames.iter().any(|n| is_strict_reserved_binding(n)) {
                return None;
            }
        }
        if (strict || !params.simple) && duplicate_name(pnames).is_some() {
            return None;
        }
        self.bindings.truncate(start);
        Some(FnInfo {
            name,
            is_async,
            is_gen,
        })
    }

    /// An object-literal method or accessor: parameters and body, cursor at `(`.
    fn method(&mut self, is_gen: bool, is_async: bool) -> Option<Params> {
        let (sg, sa) = (self.in_generator, self.in_async);
        self.in_generator = is_gen;
        self.in_async = is_async;
        let sargs = std::mem::replace(&mut self.forbid_arguments, false);
        let ssuper = std::mem::replace(&mut self.super_prop_ok, true);
        let scall = std::mem::replace(&mut self.super_call_ok, false);
        let start = self.bindings.len();
        let params = self.params()?;
        if duplicate_name(&self.bindings[start..]).is_some() {
            return None;
        }
        let strict_body = self.fn_body(start, params.simple)?;
        self.forbid_arguments = sargs;
        self.super_prop_ok = ssuper;
        self.super_call_ok = scall;
        self.in_generator = sg;
        self.in_async = sa;
        if strict_body && !self.strict && self.bindings[start..].iter().any(|n| is_strict_reserved_binding(n)) {
            return None;
        }
        self.bindings.truncate(start);
        Some(params)
    }

    fn params(&mut self) -> Option<Params> {
        self.expect_p("(")?;
        let saved = std::mem::replace(&mut self.in_params, true);
        let mut info = Params {
            simple: true,
            count: 0,
            first_rest: false,
        };
        while !self.is_p(")") {
            let rest = self.eat_p("...");
            let ident = self.binding_pattern()?;
            let mut default = false;
            if !rest && self.eat_p("=") {
                self.nested(Self::assign)?;
                default = true;
            }
            if info.count == 0 {
                info.first_rest = rest;
            }
            info.count += 1;
            info.simple &= ident && !rest && !default;
            if rest || !self.eat_p(",") {
                break;
            }
        }
        self.expect_p(")")?;
        self.in_params = saved;
        Some(info)
    }

    /// A `{ ... }` function body, cursor at `{`. Returns whether the body is strict (its own
    /// directive or inherited).
    fn fn_body(&mut self, start: usize, params_simple: bool) -> Option<bool> {
        self.expect_p("{")?;
        // A skimmed body has no tokens here; the full checking parse re-lexes it.
        if matches!(self.kind(), Tok::Skim) {
            return None;
        }
        let inner_strict = prologue_has_use_strict_in(self.toks, self.pos);
        if inner_strict && !params_simple {
            return None;
        }
        let saved_strict = self.strict;
        if inner_strict {
            self.strict = true;
        }
        let (siter, sswitch, sparams) = (self.iter_depth, self.switch_depth, self.in_params);
        let slabels = std::mem::take(&mut self.labels);
        let siter_labels = std::mem::take(&mut self.iter_labels);
        self.iter_depth = 0;
        self.switch_depth = 0;
        self.in_params = false;
        self.scopes.push(true);
        while !self.is_p("}") {
            if self.at_eof() {
                return None;
            }
            self.stmt(false)?;
            if self.bad {
                return None;
            }
        }
        self.advance();
        let scope = self.scopes.active().last()?;
        let pnames = self.bindings[start..].iter().map(|n| n.as_str());
        if scope.parameter_clash(pnames).is_some() {
            return None;
        }
        self.scopes.pop()?;
        self.iter_depth = siter;
        self.switch_depth = sswitch;
        self.in_params = sparams;
        self.labels = slabels;
        self.iter_labels = siter_labels;
        let strict = self.strict;
        self.strict = saved_strict;
        Some(strict)
    }

    fn parse_arrow(&mut self, is_async: bool) -> Option<K> {
        if is_async {
            self.advance();
        }
        let start = self.bindings.len();
        if let Tok::Ident(name) = self.kind() {
            if (self.strict && is_strict_reserved_binding(name))
                || ((is_async || self.in_async || self.module) && name == "await")
                || (self.in_generator && name == "yield")
                || name.starts_with('#')
            {
                return None;
            }
            self.advance();
            self.advance(); // =>
            // A single name cannot repeat. Only a block can introduce
            // strict mode or a lexical declaration that conflicts with it.
            if self.is_p("{") {
                self.bindings.push(name);
            }
            return self.finish_arrow(start, true, is_async);
        }
        let sa = self.in_async;
        self.in_async = sa || is_async;
        let params = self.params()?;
        self.in_async = sa;
        self.expect_p("=>")?;
        self.finish_arrow(start, params.simple, is_async)
    }

    fn finish_arrow(&mut self, start: usize, simple: bool, is_async: bool) -> Option<K> {
        if duplicate_name(&self.bindings[start..]).is_some() {
            return None;
        }
        let sg = std::mem::replace(&mut self.in_generator, false);
        let sa = self.in_async;
        self.in_async = is_async;
        if self.is_p("{") {
            let strict_body = self.fn_body(start, simple)?;
            if strict_body && !self.strict && self.bindings[start..].iter().any(|n| is_strict_reserved_binding(n)) {
                return None;
            }
        } else {
            self.nested(Self::assign)?;
        }
        self.bindings.truncate(start);
        self.in_generator = sg;
        self.in_async = sa;
        Some(K::Other)
    }
}

struct FnInfo<'a> {
    name: Option<&'a Name>,
    is_async: bool,
    is_gen: bool,
}
