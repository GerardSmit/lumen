//! The parser: tokens to the syntax tree. The first error ends the parse.

use lumen_common::scan::{push_node, TokenStream};
use lumen_common::smuggle::utf16_from_units;

use std::rc::Rc;

use crate::ast::*;
use crate::error::CompileError;
use crate::lexer::{tokenize, tokenize_file, Kw, Tok, Token};
use crate::source::Preprocessor;

type Res<T> = Result<T, CompileError>;

const MAX_DEPTH: u32 = 200;
const MAX_CHAIN: usize = 4096;
const TERM: u8 = 3;

/// Parses a whole `program` or `unit`.
pub fn parse(src: &str) -> Result<Unit, CompileError> {
    Parser::new(tokenize(src)?).unit()
}

/// Keep the token boundaries of declarations for editor documents.
#[cfg(feature = "incremental")]
pub(crate) fn unit_with_tokens(src: &str) -> Res<(Unit, Vec<Token>)> {
    let mut p = Parser::new(tokenize(src)?);
    let unit = p.unit()?;
    Ok((unit, p.toks))
}

/// [`parse`] for the file numbered `file`, with its directives.
pub fn parse_file(src: &str, file: u16, pre: &mut Preprocessor<'_>) -> Result<Unit, CompileError> {
    Parser::new(tokenize_file(src, file, pre)?).unit()
}

/// Parses one `procedure Name(..);` or `function Name(..): T;` heading.
pub fn parse_heading(src: &str) -> Result<(Ident, Signature), CompileError> {
    let mut p = Parser::new(tokenize(src)?);
    let is_function = match p.kw() {
        Some(Kw::Procedure) => false,
        Some(Kw::Function) => true,
        _ => return Err(p.error_expected("'PROCEDURE' or 'FUNCTION'")),
    };
    p.advance();
    let name = p.ident()?;
    let sig = p.signature(is_function)?;
    p.accept(&Tok::Semi);
    if !p.at(&Tok::Eof) {
        return Err(p.syntax_error());
    }
    Ok((name, sig))
}

/// Parses one type.
pub fn parse_type(src: &str) -> Result<TypeExpr, CompileError> {
    let mut p = Parser::new(tokenize(src)?);
    let ty = p.type_expr()?;
    if !p.at(&Tok::Eof) {
        return Err(p.syntax_error());
    }
    Ok(ty)
}

fn is_class_kw(kw: Kw) -> bool {
    matches!(
        kw,
        Kw::Class
            | Kw::Constructor
            | Kw::Destructor
            | Kw::Export
            | Kw::Inherited
            | Kw::Override
            | Kw::Private
            | Kw::Property
            | Kw::Protected
            | Kw::Public
            | Kw::Published
            | Kw::Virtual
    )
}

struct Parser {
    toks: Vec<Token>,
    i: usize,
    /// Only valid for this synchronous parse.
    stack_low: usize,
    depth: u32,
    /// Set while the statement of a `case` arm is parsed (and no block was entered since): a
    /// `; else` then belongs to the `case`.
    in_case: bool,
}

impl Parser {
    fn new(toks: Vec<Token>) -> Parser {
        Parser {
            toks,
            i: 0,
            stack_low: lumen_common::stack::lowest(),
            depth: 0,
            in_case: false,
        }
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.i].kind
    }

    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks.ahead(self.i, n).kind
    }

    fn pos(&self) -> Pos {
        self.toks[self.i].pos
    }

    fn advance(&mut self) {
        self.toks.advance_token(&mut self.i);
    }

    // Punctuation checks only need the token tag. Keep exact comparisons
    // when the requested token has a payload.
    #[inline]
    fn at(&self, t: &Tok) -> bool {
        match t {
            Tok::Kw(_) | Tok::Ident(_) | Tok::Str(_) | Tok::Int(_) | Tok::Real(_) => self.peek() == t,
            _ => std::mem::discriminant(self.peek()) == std::mem::discriminant(t),
        }
    }

    fn kw(&self) -> Option<Kw> {
        match self.peek() {
            Tok::Kw(k) => Some(*k),
            _ => None,
        }
    }

    fn at_kw(&self, kw: Kw) -> bool {
        self.kw() == Some(kw)
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Ident(n) if n.eq_ignore_ascii_case(word))
    }

    fn at_name(&self) -> bool {
        matches!(self.peek(), Tok::Ident(_) | Tok::Kw(Kw::Out))
    }

    fn at_stop(&self, stop: &[Kw]) -> bool {
        self.kw().is_some_and(|k| stop.contains(&k))
    }

    fn accept(&mut self, t: &Tok) -> bool {
        if self.at(t) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn accept_kw(&mut self, kw: Kw) -> bool {
        if self.at_kw(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn syntax_error(&self) -> CompileError {
        if self.at(&Tok::Eof) {
            CompileError::new(self.pos(), "unexpected end of file")
        } else {
            CompileError::new(self.pos(), "syntax error")
        }
    }

    fn error_expected(&self, what: &str) -> CompileError {
        if self.at(&Tok::Eof) {
            CompileError::new(self.pos(), "unexpected end of file")
        } else {
            CompileError::new(self.pos(), format!("{what} expected"))
        }
    }

    fn class_error(&self) -> CompileError {
        CompileError::new(self.pos(), "classes cannot be declared in a script")
    }

    #[inline]
    fn expect(&mut self, t: Tok, text: &str) -> Res<()> {
        if self.accept(&t) {
            Ok(())
        } else {
            Err(self.error_expected(text))
        }
    }

    fn expect_kw(&mut self, kw: Kw) -> Res<Pos> {
        let pos = self.pos();
        if self.accept_kw(kw) {
            Ok(pos)
        } else {
            Err(self.error_expected(&format!("'{}'", kw.name().to_ascii_uppercase())))
        }
    }

    fn enter(&mut self) -> Res<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH || lumen_common::stack::headroom_above(self.stack_low).is_none() {
            Err(CompileError::new(self.pos(), "nesting is too deep"))
        } else {
            Ok(())
        }
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn chain(&self, n: usize) -> Res<usize> {
        if n >= MAX_CHAIN {
            Err(CompileError::new(self.pos(), "expression is too long"))
        } else {
            Ok(n + 1)
        }
    }

    fn ident(&mut self) -> Res<Ident> {
        let pos = self.pos();
        let name: Rc<str> = match self.peek() {
            Tok::Ident(n) => n.clone(),
            Tok::Kw(Kw::Out) => "out".into(),
            _ => return Err(self.error_expected("identifier")),
        };
        self.advance();
        Ok(Ident { name, pos })
    }

    fn finish_end(&mut self) -> Res<()> {
        if self.accept(&Tok::Dot) || self.at(&Tok::Eof) {
            Ok(())
        } else {
            Err(self.error_expected("'.'"))
        }
    }

    fn unit(&mut self) -> Res<Unit> {
        let mut unit = Unit::default();
        if self.accept_kw(Kw::Unit) {
            unit.name = Some(self.ident()?);
            self.expect(Tok::Semi, "';'")?;
            self.expect_kw(Kw::Interface)?;
            self.decls(Some(&mut unit.uses), &mut unit.decls, true)?;
            self.expect_kw(Kw::Implementation)?;
            self.decls(Some(&mut unit.uses), &mut unit.decls, false)?;
            if self.accept_kw(Kw::Initialization) || self.accept_kw(Kw::Begin) {
                unit.main = self.stmt_list(&[Kw::Finalization, Kw::End])?;
            }
            if self.accept_kw(Kw::Finalization) {
                unit.finalization = self.stmt_list(&[Kw::End])?;
            }
            unit.end = self.pos();
            self.expect_kw(Kw::End)?;
            self.finish_end()?;
            return Ok(unit);
        }
        if self.accept_kw(Kw::Program) {
            unit.name = Some(self.ident()?);
            if self.accept(&Tok::LParen) {
                while !self.at(&Tok::RParen) {
                    if self.at(&Tok::Eof) {
                        return Err(self.syntax_error());
                    }
                    self.advance();
                }
                self.advance();
            }
            self.expect(Tok::Semi, "';'")?;
        }
        self.decls(Some(&mut unit.uses), &mut unit.decls, false)?;
        if self.at(&Tok::Eof) {
            unit.end = self.pos();
            return Ok(unit);
        }
        self.expect_kw(Kw::Begin)?;
        unit.main = self.stmt_list(&[Kw::End])?;
        unit.end = self.pos();
        self.expect_kw(Kw::End)?;
        self.finish_end()?;
        Ok(unit)
    }

    fn decls(&mut self, mut uses: Option<&mut Vec<Ident>>, out: &mut Vec<Decl>, interface: bool) -> Res<()> {
        loop {
            match self.kw() {
                Some(Kw::Uses) => {
                    if uses.is_none() {
                        return Err(self.syntax_error());
                    }
                    self.advance();
                    loop {
                        let id = self.ident()?;
                        if let Some(list) = uses.as_mut() {
                            list.push(id);
                        }
                        if !self.accept(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(Tok::Semi, "';'")?;
                }
                Some(Kw::Const) => {
                    self.advance();
                    while self.at_name() {
                        let name = self.ident()?;
                        let ty = if self.accept(&Tok::Colon) { Some(self.type_expr()?) } else { None };
                        self.expect(Tok::Eq, "'='")?;
                        let value = self.expression()?;
                        self.expect(Tok::Semi, "';'")?;
                        out.push(Decl::Const { name, ty, value });
                    }
                }
                Some(Kw::Type) => {
                    self.advance();
                    while self.at_name() {
                        let name = self.ident()?;
                        self.expect(Tok::Eq, "'='")?;
                        let ty = self.type_expr()?;
                        self.expect(Tok::Semi, "';'")?;
                        out.push(Decl::Type { name, ty });
                    }
                }
                Some(Kw::Var) => {
                    self.advance();
                    while self.at_name() {
                        let mut names = vec![self.ident()?];
                        while self.accept(&Tok::Comma) {
                            names.push(self.ident()?);
                        }
                        self.expect(Tok::Colon, "':'")?;
                        let ty = self.type_expr()?;
                        if self.at(&Tok::Eq) {
                            return Err(CompileError::new(self.pos(), "variables cannot have an initial value"));
                        }
                        self.expect(Tok::Semi, "';'")?;
                        out.push(Decl::Var { names, ty });
                    }
                }
                Some(Kw::Label) => {
                    self.advance();
                    let mut names = vec![self.ident()?];
                    while self.accept(&Tok::Comma) {
                        names.push(self.ident()?);
                    }
                    self.expect(Tok::Semi, "';'")?;
                    out.push(Decl::Label(names));
                }
                Some(Kw::Procedure) | Some(Kw::Function) => {
                    let decl = self.proc_decl(interface)?;
                    out.push(Decl::Proc(decl));
                }
                Some(k) if is_class_kw(k) => return Err(self.class_error()),
                _ => return Ok(()),
            }
        }
    }

    fn at_convention(&self) -> bool {
        matches!(
            self.peek(),
            Tok::Ident(n) if ["stdcall", "cdecl", "register", "pascal", "safecall", "overload"]
                .iter()
                .any(|d| n.eq_ignore_ascii_case(d))
        )
    }

    fn proc_decl(&mut self, interface: bool) -> Res<ProcDecl> {
        let is_function = self.at_kw(Kw::Function);
        self.advance();
        let name = self.ident()?;
        if self.at(&Tok::Dot) {
            return Err(self.class_error());
        }
        let sig = self.signature(is_function)?;
        self.expect(Tok::Semi, "';'")?;
        let mut body = None;
        loop {
            if self.accept_kw(Kw::Forward) {
                self.expect(Tok::Semi, "';'")?;
                body = Some(ProcBody::Forward);
            } else if self.accept_kw(Kw::External) {
                let text = match self.peek() {
                    Tok::Str(u) => Some(Rc::<str>::from(utf16_from_units(u))),
                    _ => None,
                };
                if text.is_some() {
                    self.advance();
                }
                self.expect(Tok::Semi, "';'")?;
                body = Some(ProcBody::External(text.unwrap_or_else(|| "".into())));
            } else if self.at_convention() {
                self.advance();
                self.expect(Tok::Semi, "';'")?;
            } else {
                break;
            }
        }
        let body = match body {
            Some(b) => b,
            None if interface => ProcBody::Forward,
            None => {
                let mut decls = Vec::new();
                // Local declarations can recursively introduce more routines
                // before the first statement gets a chance to check the stack.
                self.enter()?;
                let locals = self.decls(None, &mut decls, false);
                self.leave();
                locals?;
                self.expect_kw(Kw::Begin)?;
                let stmts = self.stmt_list(&[Kw::End])?;
                let end = self.expect_kw(Kw::End)?;
                self.expect(Tok::Semi, "';'")?;
                ProcBody::Block { decls, body: stmts, end }
            }
        };
        Ok(ProcDecl { name, sig, body })
    }

    fn param_mode(&mut self) -> ParamMode {
        match self.kw() {
            Some(Kw::Const) => {
                self.advance();
                ParamMode::Const
            }
            Some(Kw::Var) => {
                self.advance();
                ParamMode::Var
            }
            Some(Kw::Out) if !matches!(self.peek_at(1), Tok::Colon | Tok::Comma) => {
                self.advance();
                ParamMode::Out
            }
            _ => ParamMode::Value,
        }
    }

    fn signature(&mut self, is_function: bool) -> Res<Signature> {
        let mut params = Vec::new();
        if self.accept(&Tok::LParen) {
            if !self.at(&Tok::RParen) {
                loop {
                    let mode = self.param_mode();
                    let start = params.len();
                    // Keep the last name until we know its type and whether
                    // this is the only parameter in the heading.
                    let mut name = self.ident()?;
                    while self.accept(&Tok::Comma) {
                        params.push(Param { name, mode, ty: None });
                        name = self.ident()?;
                    }
                    let ty = if self.accept(&Tok::Colon) {
                        Some(Rc::new(self.type_expr()?))
                    } else if mode == ParamMode::Value {
                        return Err(self.error_expected("':'"));
                    } else {
                        None
                    };
                    for param in &mut params[start..] {
                        param.ty = ty.clone();
                    }
                    let more = self.accept(&Tok::Semi);
                    push_node(&mut params, Param { name, mode, ty }, !more);
                    if !more {
                        break;
                    }
                }
            }
            self.expect(Tok::RParen, "')'")?;
        }
        let ret = if is_function {
            self.expect(Tok::Colon, "':'")?;
            Some(self.type_expr()?)
        } else {
            None
        };
        Ok(Signature { params, ret, is_function })
    }

    fn type_expr(&mut self) -> Res<TypeExpr> {
        self.enter()?;
        let r = self.type_expr_inner();
        self.leave();
        r
    }

    fn type_expr_inner(&mut self) -> Res<TypeExpr> {
        let pos = self.pos();
        if let Some(k) = self.kw() {
            return match k {
                Kw::Set => {
                    self.advance();
                    self.expect_kw(Kw::Of)?;
                    let elem = self.type_expr()?;
                    Ok(TypeExpr { pos, kind: TypeKind::Set(Box::new(elem)) })
                }
                Kw::Array => self.array_type(pos),
                Kw::Record => {
                    self.advance();
                    let mut fields = Vec::new();
                    loop {
                        if self.at_kw(Kw::End) {
                            break;
                        }
                        let mut names = vec![self.ident()?];
                        while self.accept(&Tok::Comma) {
                            names.push(self.ident()?);
                        }
                        self.expect(Tok::Colon, "':'")?;
                        let ty = self.type_expr()?;
                        fields.push((names, ty));
                        if !self.accept(&Tok::Semi) {
                            break;
                        }
                    }
                    self.expect_kw(Kw::End)?;
                    Ok(TypeExpr { pos, kind: TypeKind::Record(fields) })
                }
                Kw::Procedure | Kw::Function => {
                    self.advance();
                    let sig = self.signature(k == Kw::Function)?;
                    let method = if self.accept_kw(Kw::Of) {
                        if !self.is_word("object") {
                            return Err(self.error_expected("'OBJECT'"));
                        }
                        self.advance();
                        true
                    } else {
                        false
                    };
                    Ok(TypeExpr { pos, kind: TypeKind::Proc { sig: Rc::new(sig), method } })
                }
                k if is_class_kw(k) => Err(self.class_error()),
                _ => Err(self.error_expected("identifier")),
            };
        }
        if self.accept(&Tok::LParen) {
            let mut items = Vec::new();
            loop {
                let id = self.ident()?;
                let value = if self.accept(&Tok::Eq) { Some(self.expression()?) } else { None };
                items.push((id, value));
                if !self.accept(&Tok::Comma) {
                    break;
                }
            }
            self.expect(Tok::RParen, "')'")?;
            return Ok(TypeExpr { pos, kind: TypeKind::Enum(items) });
        }
        if self.accept(&Tok::Caret) {
            let target = self.type_expr()?;
            return Ok(TypeExpr { pos, kind: TypeKind::Pointer(Box::new(target)) });
        }
        if self.is_word("packed") && matches!(self.peek_at(1), Tok::Kw(Kw::Array | Kw::Record | Kw::Set)) {
            self.advance();
            return self.type_expr_inner();
        }
        let mut name = self.ident()?.name;
        while self.accept(&Tok::Dot) {
            name = self.ident()?.name;
        }
        if name.eq_ignore_ascii_case("string") && self.accept(&Tok::LBrack) {
            self.expression()?;
            self.expect(Tok::RBrack, "']'")?;
        }
        Ok(TypeExpr { pos, kind: TypeKind::Name(name) })
    }

    fn array_type(&mut self, pos: Pos) -> Res<TypeExpr> {
        self.advance();
        if self.accept(&Tok::LBrack) {
            let mut dims = Vec::new();
            loop {
                let lo = self.expression()?;
                if self.accept(&Tok::DotDot) {
                    let hi = self.expression()?;
                    dims.push((lo, hi));
                } else if let ExprKind::Name(n) = &lo.kind {
                    let bound = |f: &str| Expr {
                        pos: lo.pos,
                        kind: ExprKind::Call(
                            Box::new(Expr { pos: lo.pos, kind: ExprKind::Name(f.into()) }),
                            vec![Expr { pos: lo.pos, kind: ExprKind::Name(n.clone()) }],
                        ),
                    };
                    let (low, high) = (bound("Low"), bound("High"));
                    dims.push((low, high));
                } else {
                    return Err(self.error_expected("'..'"));
                }
                if !self.accept(&Tok::Comma) {
                    break;
                }
            }
            self.expect(Tok::RBrack, "']'")?;
            self.expect_kw(Kw::Of)?;
            let mut elem = self.type_expr()?;
            for (lo, hi) in dims.into_iter().rev() {
                elem = TypeExpr { pos, kind: TypeKind::StaticArray { lo, hi, elem: Box::new(elem) } };
            }
            return Ok(elem);
        }
        self.expect_kw(Kw::Of)?;
        if self.accept_kw(Kw::Const) {
            return Ok(TypeExpr { pos, kind: TypeKind::ConstArray });
        }
        let elem = self.type_expr()?;
        Ok(TypeExpr { pos, kind: TypeKind::DynArray(Box::new(elem)) })
    }

    fn stmt_list(&mut self, stop: &[Kw]) -> Res<Vec<Stmt>> {
        let saved = std::mem::replace(&mut self.in_case, false);
        let mut out = Vec::new();
        while self.accept(&Tok::Semi) {}
        let mut done = self.at_stop(stop);
        while !done {
            let statement = self.statement_after_labels(&mut out)?;
            // Look past empty statements before sizing the first allocation.
            // The common single-statement block ends with `;` and then END.
            let mut separated = false;
            while self.accept(&Tok::Semi) {
                separated = true;
            }
            done = self.at_stop(stop);
            if !matches!(statement.kind, StmtKind::Empty) {
                push_node(&mut out, statement, done);
            }
            if !done && !separated {
                return Err(self.error_expected("';'"));
            }
        }
        self.in_case = saved;
        Ok(out)
    }

    /// One statement as a single node (a labelled one becomes a block of the label and the rest).
    fn statement(&mut self) -> Res<Stmt> {
        let pos = self.pos();
        let mut labels = Vec::new();
        let statement = self.statement_after_labels(&mut labels)?;
        if labels.is_empty() {
            return Ok(statement);
        }
        if !matches!(statement.kind, StmtKind::Empty) {
            labels.push(statement);
        }
        if labels.len() == 1 {
            return Ok(labels.pop().unwrap());
        }
        Ok(Stmt { pos, kind: StmtKind::Block(labels) })
    }

    /// Append any labels to their enclosing list. An ordinary nested
    /// statement goes straight to its caller without an intermediate list.
    fn statement_after_labels(&mut self, labels: &mut Vec<Stmt>) -> Res<Stmt> {
        self.enter()?;
        let r = self.statement_inner(labels);
        self.leave();
        r
    }

    fn statement_inner(&mut self, labels: &mut Vec<Stmt>) -> Res<Stmt> {
        let pos = self.pos();
        if matches!(self.peek(), Tok::Ident(_)) {
            if matches!(self.peek_at(1), Tok::Colon) {
                let id = self.ident()?;
                self.advance();
                labels.push(Stmt { pos, kind: StmtKind::Label(id) });
                return self.statement_after_labels(labels);
            }
            if self.is_word("on") && matches!(self.peek_at(1), Tok::Ident(_)) {
                return Err(CompileError::new(pos, "'on' clauses are not supported; use ExceptionType"));
            }
        }
        let kind = match self.kw() {
            Some(Kw::Begin) => {
                self.advance();
                let body = self.stmt_list(&[Kw::End])?;
                self.expect_kw(Kw::End)?;
                StmtKind::Block(body)
            }
            Some(Kw::If) => self.if_stmt()?,
            Some(Kw::While) => {
                self.advance();
                let cond = self.expression()?;
                self.expect_kw(Kw::Do)?;
                let body = Box::new(self.statement()?);
                StmtKind::While { cond, body }
            }
            Some(Kw::Repeat) => {
                self.advance();
                let body = self.stmt_list(&[Kw::Until])?;
                self.expect_kw(Kw::Until)?;
                let until = self.expression()?;
                StmtKind::Repeat { body, until }
            }
            Some(Kw::For) => {
                self.advance();
                let var = self.primary()?;
                self.expect(Tok::Assign, "':='")?;
                let from = self.expression()?;
                let down = if self.accept_kw(Kw::To) {
                    false
                } else if self.accept_kw(Kw::Downto) {
                    true
                } else {
                    return Err(self.error_expected("'TO'"));
                };
                let to = self.expression()?;
                self.expect_kw(Kw::Do)?;
                let body = Box::new(self.statement()?);
                StmtKind::For { var, from, to, down, body }
            }
            Some(Kw::Case) => self.case_stmt()?,
            Some(Kw::With) => {
                self.advance();
                let mut values = vec![self.expression()?];
                while self.accept(&Tok::Comma) {
                    values.push(self.expression()?);
                }
                self.expect_kw(Kw::Do)?;
                let body = Box::new(self.statement()?);
                StmtKind::With { values, body }
            }
            Some(Kw::Try) => self.try_stmt()?,
            Some(Kw::Exit) => {
                self.advance();
                if self.accept(&Tok::LParen) {
                    let value = self.expression()?;
                    self.expect(Tok::RParen, "')'")?;
                    StmtKind::Exit(Some(value))
                } else {
                    StmtKind::Exit(None)
                }
            }
            Some(Kw::Goto) => {
                self.advance();
                StmtKind::Goto(self.ident()?)
            }
            Some(Kw::End | Kw::Else | Kw::Until | Kw::Except | Kw::Finally) => StmtKind::Empty,
            Some(k) if is_class_kw(k) => return Err(self.class_error()),
            _ => {
                if self.at(&Tok::Semi) {
                    StmtKind::Empty
                } else {
                    self.simple_stmt()?
                }
            }
        };
        Ok(Stmt { pos, kind })
    }

    fn simple_stmt(&mut self) -> Res<StmtKind> {
        let target = self.expression()?;
        if self.accept(&Tok::Assign) {
            let value = self.expression()?;
            return Ok(StmtKind::Assign { target, value });
        }
        if !matches!(
            target.kind,
            ExprKind::Name(_) | ExprKind::Field(..) | ExprKind::Index(..) | ExprKind::Call(..) | ExprKind::Deref(_)
        ) {
            return Err(self.error_expected("':='"));
        }
        Ok(StmtKind::Expr(target))
    }

    fn if_stmt(&mut self) -> Res<StmtKind> {
        self.advance();
        let cond = self.expression()?;
        self.expect_kw(Kw::Then)?;
        let then = Box::new(self.statement()?);
        let other = if self.accept_kw(Kw::Else) {
            Some(Box::new(self.statement()?))
        } else if !self.in_case && self.at(&Tok::Semi) && matches!(self.peek_at(1), Tok::Kw(Kw::Else)) {
            return Err(CompileError::new(self.pos(), "';' is not allowed before 'ELSE'"));
        } else {
            None
        };
        Ok(StmtKind::If { cond, then, other })
    }

    fn case_stmt(&mut self) -> Res<StmtKind> {
        self.advance();
        let value = self.expression()?;
        self.expect_kw(Kw::Of)?;
        let mut arms = Vec::new();
        let mut other = None;
        loop {
            if self.accept(&Tok::Semi) {
                continue;
            }
            if self.at_kw(Kw::End) {
                break;
            }
            if self.accept_kw(Kw::Else) {
                other = Some(self.stmt_list(&[Kw::End])?);
                break;
            }
            let mut labels = Vec::new();
            loop {
                let lo = self.expression()?;
                let hi = if self.accept(&Tok::DotDot) { Some(self.expression()?) } else { None };
                let more = self.accept(&Tok::Comma);
                push_node(&mut labels, (lo, hi), !more);
                if !more {
                    break;
                }
            }
            self.expect(Tok::Colon, "':'")?;
            let saved = std::mem::replace(&mut self.in_case, true);
            let body = self.statement()?;
            self.in_case = saved;
            arms.push(CaseArm { labels, body });
            if !(self.at(&Tok::Semi) || self.at_kw(Kw::End) || self.at_kw(Kw::Else)) {
                return Err(self.error_expected("';'"));
            }
        }
        self.expect_kw(Kw::End)?;
        Ok(StmtKind::Case { value, arms, other })
    }

    fn try_stmt(&mut self) -> Res<StmtKind> {
        self.advance();
        let body = self.stmt_list(&[Kw::Except, Kw::Finally, Kw::End])?;
        let mut parts: Vec<TryPart> = Vec::new();
        loop {
            let is_except = if self.at_kw(Kw::Except) {
                true
            } else if self.at_kw(Kw::Finally) {
                false
            } else {
                break;
            };
            let repeated = match parts.first() {
                None => false,
                Some(TryPart::Except(_)) => is_except,
                Some(TryPart::Finally(_)) => !is_except,
            };
            if parts.len() >= 2 || repeated {
                return Err(self.error_expected("'END'"));
            }
            self.advance();
            let list = self.stmt_list(&[Kw::Except, Kw::Finally, Kw::End])?;
            parts.push(if is_except { TryPart::Except(list) } else { TryPart::Finally(list) });
        }
        if parts.is_empty() {
            return Err(self.error_expected("'EXCEPT' or 'FINALLY'"));
        }
        self.expect_kw(Kw::End)?;
        Ok(StmtKind::Try { body, parts })
    }

    fn expression(&mut self) -> Res<Expr> {
        self.binary(1)
    }

    /// Relational, additive and term operators, all left-associative. A
    /// leading sign consumes a whole term, whereas NOT consumes one factor.
    fn binary(&mut self, min: u8) -> Res<Expr> {
        let mut left = self.factor()?;
        let mut previous = 0;
        let mut n = 0;
        loop {
            let (op, level) = match self.peek() {
                Tok::Eq => (BinOp::Eq, 1),
                Tok::Ne => (BinOp::Ne, 1),
                Tok::Lt => (BinOp::Lt, 1),
                Tok::Le => (BinOp::Le, 1),
                Tok::Gt => (BinOp::Gt, 1),
                Tok::Ge => (BinOp::Ge, 1),
                Tok::Kw(Kw::In) => (BinOp::In, 1),
                Tok::Kw(Kw::Is) => (BinOp::Is, 1),
                Tok::Plus => (BinOp::Add, 2),
                Tok::Minus => (BinOp::Sub, 2),
                Tok::Kw(Kw::Or) => (BinOp::Or, 2),
                Tok::Kw(Kw::Xor) => (BinOp::Xor, 2),
                Tok::Star => (BinOp::Mul, TERM),
                Tok::Slash => (BinOp::Div, TERM),
                Tok::Kw(Kw::Div) => (BinOp::IntDiv, TERM),
                Tok::Kw(Kw::Mod) => (BinOp::Mod, TERM),
                Tok::Kw(Kw::And) => (BinOp::And, TERM),
                Tok::Kw(Kw::Shl) => (BinOp::Shl, TERM),
                Tok::Kw(Kw::Shr) => (BinOp::Shr, TERM),
                Tok::Kw(Kw::As) => (BinOp::As, TERM),
                _ => break,
            };
            if level < min {
                break;
            }
            let pos = self.pos();
            self.advance();
            let right = if level == TERM { self.factor()? } else { self.binary(level + 1)? };
            left = Expr { pos, kind: ExprKind::Binary(op, Box::new(left), Box::new(right)) };
            // A lower precedence starts its own chain. Tighter operators
            // on the right are counted separately by the recursive call.
            n = self.chain(if previous == level { n } else { 0 })?;
            previous = level;
        }
        Ok(left)
    }

    fn factor(&mut self) -> Res<Expr> {
        self.enter()?;
        let r = self.factor_inner();
        self.leave();
        r
    }

    fn factor_inner(&mut self) -> Res<Expr> {
        let pos = self.pos();
        match self.peek() {
            Tok::Minus => {
                self.advance();
                let operand = self.binary(TERM)?;
                let kind = match operand.kind {
                    ExprKind::Int(v) => ExprKind::Int(v.wrapping_neg()),
                    ExprKind::Real(v) => ExprKind::Real(-v),
                    _ => ExprKind::Unary(UnOp::Neg, Box::new(operand)),
                };
                Ok(Expr { pos, kind })
            }
            Tok::Plus => {
                self.advance();
                self.binary(TERM)
            }
            Tok::Kw(Kw::Not) => {
                self.advance();
                let operand = self.factor()?;
                Ok(Expr { pos, kind: ExprKind::Unary(UnOp::Not, Box::new(operand)) })
            }
            _ => self.primary(),
        }
    }

    #[inline]
    fn primary(&mut self) -> Res<Expr> {
        let pos = self.pos();
        let e = self.atom()?;
        if matches!(self.peek(), Tok::Dot | Tok::LBrack | Tok::LParen | Tok::Caret) {
            self.suffixes(pos, e)
        } else {
            Ok(e)
        }
    }

    fn suffixes(&mut self, pos: Pos, mut e: Expr) -> Res<Expr> {
        let mut n = 0;
        loop {
            let kind = match self.peek() {
                Tok::Dot => {
                    self.advance();
                    let id = self.ident()?;
                    ExprKind::Field(Box::new(e), id)
                }
                Tok::LBrack => {
                    self.advance();
                    ExprKind::Index(Box::new(e), self.arguments(Tok::RBrack, "']'")?)
                }
                Tok::LParen => {
                    self.advance();
                    let args = if self.accept(&Tok::RParen) {
                        Vec::new()
                    } else {
                        self.arguments(Tok::RParen, "')'")?
                    };
                    ExprKind::Call(Box::new(e), args)
                }
                Tok::Caret => {
                    self.advance();
                    ExprKind::Deref(Box::new(e))
                }
                _ => break,
            };
            e = Expr { pos, kind };
            n = self.chain(n)?;
        }
        Ok(e)
    }

    /// Nonempty arguments shared by calls and subscripts.
    fn arguments(&mut self, close: Tok, text: &str) -> Res<Vec<Expr>> {
        let mut args = Vec::new();
        loop {
            let arg = self.expression()?;
            if self.at(&Tok::Colon) {
                return Err(CompileError::new(self.pos(), "width specifiers are not supported"));
            }
            let more = self.accept(&Tok::Comma);
            push_node(&mut args, arg, !more);
            if !more {
                break;
            }
        }
        self.expect(close, text)?;
        Ok(args)
    }

    #[inline(always)]
    fn atom(&mut self) -> Res<Expr> {
        let pos = self.pos();
        let kind = match self.peek() {
            Tok::Int(v) => ExprKind::Int(*v),
            Tok::Real(v) => ExprKind::Real(*v),
            Tok::Str(units) if units.len() == 1 => ExprKind::Char(units[0]),
            Tok::Str(units) => ExprKind::Str(utf16_from_units(units).into()),
            Tok::Ident(name) => ExprKind::Name(name.clone()),
            Tok::Kw(Kw::Out) => ExprKind::Name("out".into()),
            Tok::Kw(Kw::Nil) => ExprKind::Nil,
            _ => return self.compound_atom(pos),
        };
        self.advance();
        Ok(Expr { pos, kind })
    }

    fn compound_atom(&mut self, pos: Pos) -> Res<Expr> {
        match self.peek() {
            Tok::LParen => {
                self.advance();
                let inner = self.expression()?;
                self.expect(Tok::RParen, "')'")?;
                Ok(inner)
            }
            Tok::LBrack => {
                self.advance();
                let mut items = Vec::new();
                if !self.at(&Tok::RBrack) {
                    loop {
                        let lo = self.expression()?;
                        let hi = if self.accept(&Tok::DotDot) { Some(self.expression()?) } else { None };
                        let more = self.accept(&Tok::Comma);
                        push_node(&mut items, (lo, hi), !more);
                        if !more {
                            break;
                        }
                    }
                }
                self.expect(Tok::RBrack, "']'")?;
                Ok(Expr { pos, kind: ExprKind::List(items) })
            }
            Tok::At => {
                self.advance();
                // The operand is a primary, so this recursion bypasses factor's guard.
                self.enter()?;
                let target = self.primary();
                self.leave();
                Ok(Expr { pos, kind: ExprKind::AddrOf(Box::new(target?)) })
            }
            Tok::Kw(k) if is_class_kw(*k) => Err(self.class_error()),
            _ => Err(self.syntax_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(src: &str) -> Vec<Stmt> {
        parse(&format!("begin {src} end.")).unwrap().main
    }

    fn message(src: &str) -> String {
        parse(src).unwrap_err().message
    }

    #[test]
    fn program_with_declarations() {
        let u = parse(
            "program P; uses a, B; const K = 3; var x, y: Integer; \
             function Foo(a, b: Integer; var c: string): Integer; begin Result := a; end; \
             begin Foo(1, 2, x); end.",
        )
        .unwrap();
        assert_eq!(&*u.name.unwrap().name, "P");
        assert_eq!(u.uses.len(), 2);
        assert_eq!(u.decls.len(), 3);
        assert_eq!(u.main.len(), 1);
        let Decl::Proc(p) = &u.decls[2] else { panic!() };
        assert_eq!(p.sig.params.len(), 3);
        assert_eq!(p.sig.params[2].mode, ParamMode::Var);
    }

    #[test]
    fn selectors_keep_their_order_and_string_operands() {
        let stmts = body("x := f('héllo', 'λ')[2]^.End;");
        let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!() };
        let ExprKind::Field(base, field) = &value.kind else { panic!() };
        assert_eq!(&*field.name, "End");
        let ExprKind::Deref(inner) = &base.kind else { panic!() };
        let ExprKind::Index(call, index) = &inner.kind else { panic!() };
        assert!(matches!(index[0].kind, ExprKind::Int(2)));
        let ExprKind::Call(_, args) = &call.kind else { panic!() };
        assert!(matches!(&args[0].kind, ExprKind::Str(s) if &**s == "héllo"));
        assert!(matches!(&args[1].kind, ExprKind::Char(c) if *c == 'λ' as u16));
    }

    #[test]
    fn grouped_primaries_keep_their_positions_and_postfixes() {
        let src = "begin x := (f)([1..3, 5], @obj.p)^; end.";
        let parsed = parse(src).unwrap();
        let StmtKind::Assign { value, .. } = &parsed.main[0].kind else { panic!() };
        assert_eq!(value.pos.col, src.find('(').unwrap() as u32 + 1);
        let ExprKind::Deref(call) = &value.kind else { panic!() };
        let ExprKind::Call(name, args) = &call.kind else { panic!() };
        assert!(matches!(name.kind, ExprKind::Name(_)));
        assert!(matches!(&args[0].kind, ExprKind::List(v) if v.len() == 2 && v[0].1.is_some()));
        assert!(matches!(&args[1].kind, ExprKind::AddrOf(t) if matches!(t.kind, ExprKind::Field(..))));
        assert!(parse("begin x := (f)(a,); end.").is_err());
    }

    #[test]
    fn mixed_operator_chains_keep_precedence_associativity_and_positions() {
        let src = "begin x := a * b - c - d < e + f div g; end.";
        let parsed = parse(src).unwrap();
        let StmtKind::Assign { value, .. } = &parsed.main[0].kind else { panic!() };
        let ExprKind::Binary(BinOp::Lt, left, right) = &value.kind else { panic!() };
        assert_eq!(value.pos.col, src.find('<').unwrap() as u32 + 1);
        assert_eq!(left.pos.col, src.rfind('-').unwrap() as u32 + 1);
        let ExprKind::Binary(BinOp::Sub, prev, _) = &left.kind else { panic!() };
        let ExprKind::Binary(BinOp::Sub, first, _) = &prev.kind else { panic!() };
        assert!(matches!(first.kind, ExprKind::Binary(BinOp::Mul, ..)));
        let ExprKind::Binary(BinOp::Add, _, last) = &right.kind else { panic!() };
        assert!(matches!(last.kind, ExprKind::Binary(BinOp::IntDiv, ..)));
    }

    #[test]
    fn nested_labels_empty_statements_and_arguments() {
        let stmts = body("if ok then one: two: run; while ok do done: ; if ok then ; f()[i, j](x)");
        let StmtKind::If { then, .. } = &stmts[0].kind else { panic!() };
        let StmtKind::Block(parts) = &then.kind else { panic!() };
        assert_eq!(parts.len(), 3);
        assert!(matches!(parts[0].kind, StmtKind::Label(_)));
        assert!(matches!(parts[1].kind, StmtKind::Label(_)));
        assert!(matches!(parts[2].kind, StmtKind::Expr(_)));
        let StmtKind::While { body, .. } = &stmts[1].kind else { panic!() };
        assert!(matches!(body.kind, StmtKind::Label(_)));
        let StmtKind::If { then, .. } = &stmts[2].kind else { panic!() };
        assert!(matches!(then.kind, StmtKind::Empty));
        let StmtKind::Expr(e) = &stmts[3].kind else { panic!() };
        let ExprKind::Call(index, args) = &e.kind else { panic!() };
        assert_eq!(args.len(), 1);
        let ExprKind::Index(call, index) = &index.kind else { panic!() };
        assert_eq!(index.len(), 2);
        assert!(matches!(&call.kind, ExprKind::Call(_, args) if args.is_empty()));
        assert_eq!(message("begin x[] end."), "syntax error");
        assert_eq!(message("begin f(1,) end."), "syntax error");
        assert_eq!(message("begin x[i:3] end."), "width specifiers are not supported");
    }

    #[test]
    fn trailing_empty_statements_keep_compact_blocks_and_separator_errors() {
        let stmts = body(";;; repeat ;; run;;; until done;;;");
        let [Stmt { kind: StmtKind::Repeat { body: inner, .. }, .. }] = stmts.as_slice() else { panic!() };
        assert_eq!(stmts.capacity(), 1);
        assert_eq!(inner.capacity(), 1);
        assert!(matches!(inner[0].kind, StmtKind::Expr(_)));
        let stmts = body(";; start: ;; first;;; second;;");
        assert_eq!(stmts.len(), 3);
        assert!(matches!(stmts[0].kind, StmtKind::Label(_)));
        let error = parse("begin first\n  second; end.").unwrap_err();
        assert_eq!(error.message, "';' expected");
        assert_eq!(error.pos, Pos { file: 0, line: 2, col: 3 });
    }

    #[test]
    fn nested_routines_share_the_nesting_limit() {
        let routines = |n| format!("{}{}", "procedure P; ".repeat(n), "begin end; ".repeat(n));
        assert!(parse(&routines(3)).is_ok());
        assert_eq!(message(&routines(MAX_DEPTH as usize + 1)), "nesting is too deep");
    }

    #[test]
    fn address_operands_keep_selectors_and_share_the_nesting_limit() {
        let stmts = body("x := @@f[i].field;");
        let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!() };
        let ExprKind::AddrOf(outer) = &value.kind else { panic!() };
        let ExprKind::AddrOf(inner) = &outer.kind else { panic!() };
        assert!(matches!(inner.kind, ExprKind::Field(..)));
        let source = format!("begin x := {}y; end.", "@".repeat(MAX_DEPTH as usize + 1));
        assert_eq!(message(&source), "nesting is too deep");
    }

    #[test]
    fn unary_minus_binds_the_whole_term() {
        let stmts = body("x := -a * b + 1; y := -5;");
        let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!() };
        let ExprKind::Binary(BinOp::Add, l, _) = &value.kind else { panic!() };
        let ExprKind::Unary(UnOp::Neg, inner) = &l.kind else { panic!() };
        assert!(matches!(inner.kind, ExprKind::Binary(BinOp::Mul, ..)));
        let StmtKind::Assign { value, .. } = &stmts[1].kind else { panic!() };
        assert!(matches!(value.kind, ExprKind::Int(-5)));
        let stmts = body("x := -1 shr 28;");
        let StmtKind::Assign { value, .. } = &stmts[0].kind else { panic!() };
        let ExprKind::Unary(UnOp::Neg, inner) = &value.kind else { panic!() };
        assert!(matches!(inner.kind, ExprKind::Binary(BinOp::Shr, ..)));
    }

    #[test]
    fn semicolon_before_else() {
        assert!(message("begin if a then b; else c; end.").contains("not allowed before 'ELSE'"));
        let stmts = body("case a of 1: if b then c; else d; end;");
        let StmtKind::Case { arms, other, .. } = &stmts[0].kind else { panic!() };
        assert_eq!(arms.len(), 1);
        assert!(matches!(&arms[0].body.kind, StmtKind::If { other: None, .. }));
        assert_eq!(other.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn try_forms_and_labels() {
        let stmts = body("try a; except b; end; try c; finally d; except e; end; lbl: x := 1;");
        let StmtKind::Try { parts, .. } = &stmts[0].kind else { panic!() };
        assert_eq!(parts.len(), 1);
        let StmtKind::Try { parts, .. } = &stmts[1].kind else { panic!() };
        assert!(matches!(parts[..], [TryPart::Finally(_), TryPart::Except(_)]));
        assert!(matches!(stmts[2].kind, StmtKind::Label(_)));
        assert!(matches!(stmts[3].kind, StmtKind::Assign { .. }));
    }

    #[test]
    fn types() {
        let t = parse_type("array[Boolean] of record a, b: Integer; end").unwrap();
        let TypeKind::StaticArray { lo, elem, .. } = &t.kind else { panic!() };
        assert!(matches!(lo.kind, ExprKind::Call(..)));
        let TypeKind::Record(fields) = &elem.kind else { panic!() };
        assert_eq!(fields[0].0.len(), 2);
        let t = parse_type("array[1..3, 0..1] of ^Char").unwrap();
        let TypeKind::StaticArray { elem, .. } = &t.kind else { panic!() };
        assert!(matches!(elem.kind, TypeKind::StaticArray { .. }));
        let t = parse_type("function(a: Integer): Byte of object").unwrap();
        assert!(matches!(t.kind, TypeKind::Proc { method: true, .. }));
        let t = parse_type("string[20]").unwrap();
        assert!(matches!(&t.kind, TypeKind::Name(n) if &**n == "string"));
    }

    #[test]
    fn headings() {
        let (name, sig) = parse_heading("function Add(a, b: Integer; out c): Integer;").unwrap();
        assert_eq!(&*name.name, "Add");
        assert!(sig.is_function);
        assert_eq!(sig.params.len(), 3);
        assert!(Rc::ptr_eq(sig.params[0].ty.as_ref().unwrap(), sig.params[1].ty.as_ref().unwrap()));
        assert_eq!(sig.params[2].mode, ParamMode::Out);
        assert!(sig.params[2].ty.is_none());
        let (_, single) = parse_heading("procedure P(const item: Integer)").unwrap();
        assert_eq!((single.params.len(), single.params.capacity()), (1, 1));
        assert_eq!(single.params[0].mode, ParamMode::Const);
        assert_eq!(single.params[0].name.pos.col, 19);
        assert!(parse_heading("procedure P(a: Integer) x").is_err());
    }

    #[test]
    fn unit_interface_headings_are_forward() {
        let u = parse("unit U; interface procedure P; implementation procedure P; begin end; end.").unwrap();
        assert_eq!(u.decls.len(), 2);
        let Decl::Proc(first) = &u.decls[0] else { panic!() };
        assert!(matches!(first.body, ProcBody::Forward));
        let Decl::Proc(second) = &u.decls[1] else { panic!() };
        assert!(matches!(second.body, ProcBody::Block { .. }));
    }

    #[test]
    fn error_messages() {
        assert_eq!(message("begin x := 1"), "unexpected end of file");
        assert_eq!(message("var x: Integer = 3;"), "variables cannot have an initial value");
        assert_eq!(message("type T = class end;"), "classes cannot be declared in a script");
        assert!(message("begin try a; except on E: Exception do b; end; end.").contains("'on' clauses"));
        assert_eq!(message("begin x := 1 y := 2; end."), "';' expected");
        assert_eq!(message("procedure P; x"), "'BEGIN' expected");
        assert_eq!(message("begin for i = 1 to 2 do a; end."), "':=' expected");
        assert!(message("begin Write(x:5); end.").contains("width"));
    }

    #[test]
    fn main_block_may_be_missing_and_nesting_is_limited() {
        let u = parse("var a: Integer;").unwrap();
        assert!(u.main.is_empty());
        let deep = format!("begin x := {}1{}; end.", "(".repeat(5000), ")".repeat(5000));
        assert!(message(&deep).contains("too deep"));
    }
}
