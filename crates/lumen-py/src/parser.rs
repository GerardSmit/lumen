//! Python parser: tokens from [`crate::lexer`] to [`crate::ast::Module`].
//!
//! A hand-written recursive-descent parser for the Python 3.12 grammar (plus PEP 758 bare
//! `except A, B:`). PEP 695 type parameters are parsed and discarded.

mod expr;
mod fstring;
mod pattern;
mod stmt;

use lumen_common::scan::TokenStream;
use crate::ast::{self, Expr, Ident, Pos};
use crate::lexer::{self, Tok, Token};
pub use crate::syntax_error::SyntaxError;

type PResult<T> = Result<T, SyntaxError>;

const MAX_DEPTH: u32 = 250;
/// Longest left-nested chain (`a + b + ...`, `a.b.c...`, `elif` ladders) the parser accepts, so
/// later passes over the tree stay within stack limits.
const MAX_CHAIN: u32 = 1000;

pub fn parse(src: &str, _filename: &str) -> Result<ast::Module, SyntaxError> {
    let toks = lexer::tokenize(src)?;
    Parser::new(toks, 0).module()
}

#[cfg(feature = "incremental")]
pub(crate) struct MethodBounds {
    pub indent: Pos,
    pub first: Pos,
    pub next: Option<Pos>,
}

pub(crate) struct Parser {
    toks: Vec<Token>,
    p: usize,
    /// Only valid for this synchronous parse.
    stack_low: usize,
    depth: u32,
    #[cfg(feature = "incremental")]
    pub(crate) methods: Option<Vec<MethodBounds>>,
}

impl Parser {
    pub(crate) fn new(toks: Vec<Token>, depth: u32) -> Self {
        Parser {
            toks, p: 0, stack_low: lumen_common::stack::lowest(), depth,
            #[cfg(feature = "incremental")]
            methods: None,
        }
    }

    fn tok(&self) -> &Tok {
        &self.toks[self.p].tok
    }

    fn peek(&self, n: usize) -> &Tok {
        &self.toks.ahead(self.p, n).tok
    }

    fn pos(&self) -> Pos {
        let t = &self.toks[self.p];
        Pos {
            line: t.line,
            col: t.col,
        }
    }

    fn advance(&mut self) {
        self.toks.advance_token(&mut self.p);
    }

    fn at_op(&self, s: &str) -> bool {
        matches!(self.tok(), Tok::Op(o) if *o == s)
    }

    fn at_kw(&self, s: &str) -> bool {
        matches!(self.tok(), Tok::Kw(k) if *k == s)
    }

    fn at_name(&self, s: &str) -> bool {
        matches!(self.tok(), Tok::Name(n) if &**n == s)
    }

    fn eat_op(&mut self, s: &str) -> bool {
        let ok = self.at_op(s);
        if ok {
            self.advance();
        }
        ok
    }

    fn eat_kw(&mut self, s: &str) -> bool {
        let ok = self.at_kw(s);
        if ok {
            self.advance();
        }
        ok
    }

    fn expect_op(&mut self, s: &str) -> PResult<()> {
        if self.eat_op(s) {
            return Ok(());
        }
        if s == ":" {
            return self.error("expected ':'");
        }
        Err(self.unexpected())
    }

    fn expect_kw(&mut self, s: &str) -> PResult<()> {
        if self.eat_kw(s) {
            Ok(())
        } else {
            Err(self.unexpected())
        }
    }

    fn error<T>(&self, msg: impl Into<String>) -> PResult<T> {
        let pos = self.pos();
        Err(SyntaxError {
            msg: msg.into(),
            line: pos.line,
            col: pos.col,
        })
    }

    fn error_at<T>(&self, pos: Pos, msg: impl Into<String>) -> PResult<T> {
        Err(SyntaxError {
            msg: msg.into(),
            line: pos.line,
            col: pos.col,
        })
    }

    fn unexpected(&self) -> SyntaxError {
        let msg = match self.tok() {
            Tok::Indent => "unexpected indent",
            Tok::EndMarker => "unexpected EOF while parsing",
            _ => "invalid syntax",
        };
        let pos = self.pos();
        SyntaxError {
            msg: msg.into(),
            line: pos.line,
            col: pos.col,
        }
    }

    fn ident(&mut self) -> PResult<Ident> {
        if let Tok::Name(n) = self.tok() {
            let n = n.clone();
            self.advance();
            Ok(n)
        } else {
            Err(self.unexpected())
        }
    }

    fn enter(&mut self) -> PResult<()> {
        if self.depth >= MAX_DEPTH || lumen_common::stack::headroom_above(self.stack_low).is_none() {
            return self.error("too many nested parentheses");
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    /// A class method lexed from its own physical line has an extra
    /// INDENT/DEDENT pair. Any other member or trailing token escapes it.
    #[cfg(feature = "incremental")]
    pub(crate) fn isolated_function(&mut self, indent: usize) -> Option<Box<ast::FunctionDef>> {
        if indent != 0 {
            if !matches!(self.tok(), Tok::Indent) { return None; }
            self.advance();
        }
        let mut out = Vec::new();
        let (first, _) = self.next_statement(&mut out).ok()??;
        if first.line != 1 || first.col as usize != indent || out.len() != 1 {
            return None;
        }
        if indent != 0 {
            if !matches!(self.tok(), Tok::Dedent) { return None; }
            self.advance();
        }
        if !matches!(self.tok(), Tok::EndMarker) { return None; }
        let ast::StmtKind::FunctionDef(syntax) = out.pop()?.kind else { return None };
        Some(syntax)
    }

    fn module(&mut self) -> PResult<ast::Module> {
        let mut body = Vec::new();
        while self.next_statement(&mut body)?.is_some() {}
        Ok(ast::Module { body })
    }

    /// The first token includes any decorators. The token after the whole
    /// statement lies beyond its suite's DEDENT, even for nested blocks.
    pub(crate) fn next_statement(
        &mut self,
        out: &mut Vec<ast::Stmt>,
    ) -> PResult<Option<(&Token, &Token)>> {
        while matches!(self.tok(), Tok::Newline) {
            self.advance();
        }
        if matches!(self.tok(), Tok::EndMarker) {
            return Ok(None);
        }
        let first = self.p;
        self.statement(out)?;
        Ok(Some((&self.toks[first], &self.toks[self.p])))
    }
}

fn mk(pos: Pos, kind: ast::ExprKind) -> Expr {
    Expr { pos, kind }
}
