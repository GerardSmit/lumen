//! The GDScript parser: a Pratt parser over [`crate::lexer`] tokens with Godot's precedences,
//! block structure from the tokens' line starts and indentation, and Godot's parser error
//! messages. Only the first error is kept (Godot's test runner reports the first one too).

use lumen_common::fasthash::FastMap;
use lumen_common::scan::{push_node, TokenStream};
use std::rc::Rc;

use crate::ast::*;
use crate::lexer::{parser_tokens, Kw, ParserToken as Token, Shared as Tok, P};

#[derive(Clone, Debug)]
pub struct ParseError {
    pub msg: String,
    pub line: u32,
}

/// A warning the parser reports (`~~ WARNING at line N: (CODE) message`).
#[derive(Clone, Debug)]
pub struct Warning {
    pub line: u32,
    pub code: &'static str,
    pub msg: String,
}

pub struct Parsed {
    pub class: Class,
    pub warnings: Vec<Warning>,
    /// `@warning_ignore` regions and lines: (code, from line, to line).
    pub ignored: Vec<(String, u32, u32)>,
}

type PResult<T> = Result<T, ParseError>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Prec {
    Assignment,
    Cast,
    Ternary,
    LogicOr,
    LogicAnd,
    LogicNot,
    ContentTest,
    Comparison,
    BitOr,
    BitXor,
    BitAnd,
    BitShift,
    AddSub,
    Factor,
    Sign,
    BitNot,
    Power,
    TypeTest,
    Await,
    Call,
}

impl Prec {
    fn next(self) -> Prec {
        use Prec::*;
        match self {
            Assignment => Cast,
            Cast => Ternary,
            Ternary => LogicOr,
            LogicOr => LogicAnd,
            LogicAnd => LogicNot,
            LogicNot => ContentTest,
            ContentTest => Comparison,
            Comparison => BitOr,
            BitOr => BitXor,
            BitXor => BitAnd,
            BitAnd => BitShift,
            BitShift => AddSub,
            AddSub => Factor,
            Factor => Sign,
            Sign => BitNot,
            BitNot => Power,
            Power => TypeTest,
            TypeTest => Await,
            Await => Call,
            Call => Call,
        }
    }
}

const VAR_ANNOTATIONS: &[&str] = &[
    "export", "export_enum", "export_file", "export_file_path", "export_dir", "export_global_file",
    "export_global_dir", "export_multiline", "export_placeholder", "export_range", "export_exp_easing",
    "export_color_no_alpha", "export_node_path", "export_flags", "export_flags_2d_render",
    "export_flags_2d_physics", "export_flags_2d_navigation", "export_flags_3d_render",
    "export_flags_3d_physics", "export_flags_3d_navigation", "export_flags_avoidance",
    "export_storage", "export_custom", "export_tool_button", "onready",
];
const STANDALONE_CLASS_ANNOTATIONS: &[&str] = &["export_category", "export_group", "export_subgroup"];
const SCRIPT_ANNOTATIONS: &[&str] = &["tool", "icon", "static_unload"];

fn is_known_annotation(n: &str) -> bool {
    VAR_ANNOTATIONS.contains(&n)
        || STANDALONE_CLASS_ANNOTATIONS.contains(&n)
        || SCRIPT_ANNOTATIONS.contains(&n)
        || matches!(n, "rpc" | "warning_ignore" | "warning_ignore_start" | "warning_ignore_restore" | "abstract")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Local {
    Var,
    Const,
    Param,
}

// Blocks and nested functions share a namespace. A declaration cannot
// shadow a live name, so one lookup covers all enclosing blocks.
#[derive(Default)]
struct Locals {
    names: FastMap<Rc<str>, Local>,
    order: Vec<Rc<str>>,
    starts: Vec<usize>,
}

pub struct Parser {
    toks: Vec<Token>,
    stack_low: usize,
    p: usize,
    /// Bracket nesting: line breaks are ignored inside brackets.
    nl_depth: u32,
    /// Indentation of the innermost block being parsed.
    block_indent: Vec<u32>,
    scopes: Locals,
    loop_depth: Vec<u32>,
    /// A lambda body is being parsed inline: a closing bracket or comma ends a statement.
    inline_lambda: u32,
    warnings: Vec<Warning>,
    ignored: Vec<(String, u32, u32)>,
    /// Open `@warning_ignore_start` regions: code, line.
    open_ignores: Vec<(String, u32)>,
    pending_annotations: Vec<Annotation>,
    #[cfg(feature = "incremental")]
    declarations: Option<Vec<crate::incremental::Declaration>>,
}

fn err<T>(msg: impl Into<String>, line: u32) -> PResult<T> {
    Err(ParseError { msg: msg.into(), line })
}

fn parser(toks: Vec<Token>) -> Parser {
    Parser {
        toks,
        stack_low: lumen_common::stack::lowest(),
        p: 0,
        nl_depth: 0,
        block_indent: vec![0],
        scopes: Locals::default(),
        loop_depth: vec![0],
        inline_lambda: 0,
        warnings: Vec::new(),
        ignored: Vec::new(),
        open_ignores: Vec::new(),
        pending_annotations: Vec::new(),
        #[cfg(feature = "incremental")]
        declarations: None,
    }
}

#[cfg(feature = "incremental")]
pub(crate) fn declarations(toks: Vec<Token>) -> PResult<Vec<crate::incremental::Declaration>> {
    let mut p = parser(toks);
    p.declarations = Some(Vec::new());
    p.script()?;
    Ok(p.declarations.unwrap())
}

pub fn parse(src: &str) -> Result<Parsed, ParseError> {
    let mut p = parser(parser_tokens(src));
    let class = p.script()?;
    let end = p.toks.last().map_or(0, |t| t.line);
    for (code, line) in std::mem::take(&mut p.open_ignores) {
        p.ignored.push((code, line, end));
    }
    Ok(Parsed { class, warnings: p.warnings, ignored: p.ignored })
}

impl Parser {
    // Expressions, patterns, type arguments, class bodies and statements
    // can all nest independently on a host-supplied native stack.
    #[inline]
    fn check_stack(&self) -> PResult<()> {
        if lumen_common::stack::headroom_above(self.stack_low).is_none() {
            return err("Nesting is too deep.", self.line());
        }
        Ok(())
    }

    fn t(&self) -> &Token {
        &self.toks[self.p]
    }
    fn tok(&self) -> &Tok {
        &self.toks[self.p].tok
    }
    fn peek_tok(&self, k: usize) -> &Tok {
        &self.toks.ahead(self.p, k).tok
    }
    fn line(&self) -> u32 {
        self.t().line
    }
    fn bump(&mut self) -> &Token {
        self.toks.advance_token(&mut self.p)
    }
    fn is_p(&self, p: P) -> bool {
        matches!(self.tok(), Tok::P(q) if *q == p)
    }
    fn is_kw(&self, k: Kw) -> bool {
        matches!(self.tok(), Tok::Kw(q) if *q == k)
    }
    fn eat_p(&mut self, p: P) -> bool {
        if self.is_p(p) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn eat_kw(&mut self, k: Kw) -> bool {
        if self.is_kw(k) {
            self.bump();
            true
        } else {
            false
        }
    }
    /// At a line break that matters (outside brackets) or at the end.
    fn is_eol(&self) -> bool {
        matches!(self.tok(), Tok::Eof) || (self.nl_depth == 0 && self.t().line_start)
    }
    fn found(&self) -> String {
        if self.is_eol() && !matches!(self.tok(), Tok::Eof) {
            "\"Newline\"".into()
        } else {
            format!("\"{}\"", self.tok().describe())
        }
    }
    fn found_tok(&self) -> String {
        format!("\"{}\"", self.tok().describe())
    }
    /// Raises a pending tokenizer error at the current position.
    fn check_error(&self) -> PResult<()> {
        if let Tok::Error(m) = self.tok() {
            return err(m.clone(), self.line());
        }
        Ok(())
    }
    fn expect_p(&mut self, p: P, msg: &str) -> PResult<()> {
        self.check_error()?;
        if self.eat_p(p) {
            Ok(())
        } else {
            err(msg, self.line())
        }
    }
    fn ident(&mut self) -> Option<Rc<str>> {
        match self.tok() {
            Tok::Ident(s) => {
                let name = s.clone();
                self.bump();
                Some(name)
            }
            _ => None,
        }
    }
    /// An identifier, or a keyword usable as one (`match`, `when`).
    fn name_like(&mut self) -> Option<Rc<str>> {
        match self.tok() {
            Tok::Ident(s) => {
                let name = s.clone();
                self.bump();
                Some(name)
            }
            Tok::Kw(Kw::Match) => {
                self.bump();
                Some("match".into())
            }
            Tok::Kw(Kw::When) => {
                self.bump();
                Some("when".into())
            }
            _ => None,
        }
    }

    // ---- scopes -------------------------------------------------------------------------------

    fn push_block(&mut self) {
        self.scopes.starts.push(self.scopes.order.len());
    }

    fn pop_block(&mut self) {
        let start = self.scopes.starts.pop().unwrap();
        for name in self.scopes.order.drain(start..) {
            self.scopes.names.remove(&name);
        }
    }

    fn declare(&mut self, name: &Rc<str>, kind: Local, line: u32) -> PResult<()> {
        use std::collections::hash_map::Entry;
        match self.scopes.names.entry(name.clone()) {
            Entry::Occupied(entry) => {
                let what = match entry.get() {
                    Local::Const => "constant",
                    Local::Param => "parameter",
                    Local::Var => "variable",
                };
                err(format!("There is already a {what} named \"{name}\" declared in this scope."), line)
            }
            Entry::Vacant(entry) => {
                entry.insert(kind);
                self.scopes.order.push(name.clone());
                Ok(())
            }
        }
    }

    // ---- script and class bodies --------------------------------------------------------------

    fn script(&mut self) -> PResult<Class> {
        let mut class = Class { line: 1, ..Default::default() };
        let mut seen_header = false;
        // Script annotations and the header (`extends`, `class_name`) come first.
        loop {
            self.check_error()?;
            match self.tok() {
                Tok::Annotation(name) if matches!(name.as_ref(), "warning_ignore_start" | "warning_ignore_restore" | "warning_ignore") => {
                    let a = self.annotation()?;
                    if &*a.name == "warning_ignore" {
                        self.pending_annotations.push(a);
                        let _ = self.take_annotations("statement");
                    } else {
                        self.ignore_region(&a)?;
                    }
                }
                Tok::Str(_) if self.t().line_start => {
                    self.bump();
                    self.end_stmt("expression")?;
                }
                Tok::Annotation(name) if SCRIPT_ANNOTATIONS.contains(&name.as_ref()) || &**name == "abstract" => {
                    if seen_header && &**name != "abstract" {
                        return err(
                            format!("Annotation \"@{name}\" must be at the top of the script, before \"extends\" and \"class_name\"."),
                            self.line(),
                        );
                    }
                    let a = self.annotation()?;
                    match &*a.name {
                        "tool" => {
                            if class.is_tool {
                                return err("\"@tool\" annotation can only be used once.", a.line);
                            }
                            class.is_tool = true;
                        }
                        "icon" => {
                            if class.annotations.iter().any(|x| &*x.name == "icon") {
                                return err("\"@icon\" annotation can only be used once.", a.line);
                            }
                        }
                        "abstract" => {
                            // `@abstract` before `class_name` / `extends` or a function.
                            if self.is_kw(Kw::Func) || self.is_kw(Kw::Static) || self.is_kw(Kw::Class) {
                                self.pending_annotations.push(a);
                                break;
                            }
                            class.is_abstract = true;
                        }
                        _ => {}
                    }
                    class.annotations.push(a);
                }
                Tok::Kw(Kw::ClassName) => {
                    seen_header = true;
                    self.bump();
                    let n = self.ident().ok_or_else(|| ParseError {
                        msg: "Expected identifier for the global class name after \"class_name\".".into(),
                        line: self.line(),
                    })?;
                    class.name = Some(n);
                    if self.is_kw(Kw::Extends) {
                        continue;
                    }
                    self.end_stmt("class_name statement")?;
                }
                Tok::Kw(Kw::Extends) => {
                    seen_header = true;
                    self.bump();
                    class.extends = Some(self.extends()?);
                    if self.is_kw(Kw::ClassName) {
                        continue;
                    }
                    self.end_stmt("\"extends\"")?;
                }
                _ => break,
            }
        }
        self.class_members(&mut class, 0)?;
        if !matches!(self.tok(), Tok::Eof) {
            self.check_error()?;
            return err(format!("Unexpected {} in class body.", self.found_class()), self.line());
        }
        Ok(class)
    }

    fn found_class(&self) -> String {
        match self.tok() {
            Tok::Ident(s) => format!("identifier \"{s}\""),
            t => format!("\"{}\"", t.describe()),
        }
    }

    fn extends(&mut self) -> PResult<Extends> {
        self.check_error()?;
        match self.tok() {
            Tok::Str(s) => {
                let path = s.clone();
                self.bump();
                let mut sub = Vec::new();
                while self.eat_p(P::Period) {
                    sub.push(self.ident().ok_or_else(|| ParseError {
                        msg: "Expected superclass name after \".\".".into(),
                        line: self.line(),
                    })?);
                }
                Ok(Extends::Path(path, sub))
            }
            Tok::Ident(_) => {
                let mut path = vec![self.ident().unwrap()];
                while self.eat_p(P::Period) {
                    path.push(self.ident().ok_or_else(|| ParseError {
                        msg: "Expected superclass name after \".\".".into(),
                        line: self.line(),
                    })?);
                }
                Ok(Extends::Name(path))
            }
            _ => err("Expected superclass name after \"extends\".", self.line()),
        }
    }

    /// Members at indentation `indent` (the script body, or an inner class's block).
    fn class_members(&mut self, class: &mut Class, indent: u32) -> PResult<()> {
        let mut names: FastMap<Rc<str>, &'static str> = FastMap::default();
        loop {
            self.check_error()?;
            if matches!(self.tok(), Tok::Eof) {
                break;
            }
            if self.t().line_start && self.t().indent < indent {
                break;
            }
            if self.t().line_start && self.t().indent > indent && indent == 0 {
                return err("Unexpected indent.", self.line());
            }
            let line = self.line();
            match self.tok() {
                Tok::Annotation(_) => {
                    let a = self.annotation()?;
                    let name = &*a.name;
                    match name {
                        "warning_ignore_start" | "warning_ignore_restore" => self.ignore_region(&a)?,
                        "tool" | "icon" | "static_unload" => {
                            return err(
                                format!("Annotation \"@{name}\" must be at the top of the script, before \"extends\" and \"class_name\"."),
                                a.line,
                            )
                        }
                        n if STANDALONE_CLASS_ANNOTATIONS.contains(&n) => class.annotations.push(a),
                        _ => self.pending_annotations.push(a),
                    }
                    if self.is_eol() {
                        continue;
                    }
                    continue;
                }
                Tok::Kw(Kw::Var) => {
                    let v = self.var_decl(false, true)?;
                    self.check_member(&mut names, &v.name, "variable", line)?;
                    class.members.push(Member::Var(v));
                }
                Tok::Kw(Kw::Static) if matches!(self.peek_tok(1), Tok::Kw(Kw::Var)) => {
                    self.bump();
                    let mut v = self.var_decl(true, true)?;
                    v.is_static = true;
                    self.check_member(&mut names, &v.name, "variable", line)?;
                    class.members.push(Member::Var(v));
                }
                Tok::Kw(Kw::Const) => {
                    self.take_annotations("constant")?;
                    let c = self.const_decl()?;
                    self.check_member(&mut names, &c.name, "constant", line)?;
                    class.members.push(Member::Const(c));
                }
                Tok::Kw(Kw::Func) | Tok::Kw(Kw::Static) => {
                    #[cfg(feature = "incremental")]
                    let start = self.p;
                    let anns = self.take_annotations("function")?;
                    let is_static = self.eat_kw(Kw::Static);
                    if !self.is_kw(Kw::Func) {
                        return err("Expected \"func\" or \"var\" after \"static\".".to_string(), self.line());
                    }
                    let mut f = self.func(false)?;
                    f.is_static = is_static;
                    f.annotations = anns;
                    if f.name.as_deref() == Some("_static_init") {
                        if !is_static {
                            return err("Static constructor must be declared static.", f.line);
                        }
                        if !f.params.is_empty() || f.rest.is_some() {
                            return err("Static constructor cannot have parameters.", f.line);
                        }
                    }
                    self.check_member(&mut names, f.name.as_ref().unwrap(), "function", line)?;
                    let f = Rc::new(f);
                    #[cfg(feature = "incremental")]
                    if indent == 0 {
                        if let Some(decls) = &mut self.declarations {
                            crate::incremental::record(decls, &self.toks[start..self.p], &self.toks[self.p], &f);
                        }
                    }
                    class.members.push(Member::Func(f));
                }
                Tok::Kw(Kw::Signal) => {
                    self.take_annotations("signal")?;
                    let s = self.signal()?;
                    self.check_member(&mut names, &s.name, "signal", line)?;
                    class.members.push(Member::Signal(s));
                }
                Tok::Kw(Kw::Enum) => {
                    self.take_annotations("enum")?;
                    let e = self.enum_decl()?;
                    if let Some(n) = &e.name {
                        self.check_member(&mut names, n, "enum", line)?;
                    }
                    class.members.push(Member::Enum(e));
                }
                Tok::Kw(Kw::Class) => {
                    let anns = self.take_annotations("class")?;
                    let c = self.inner_class(anns)?;
                    self.check_member(&mut names, c.name.as_ref().unwrap(), "class", line)?;
                    class.members.push(Member::Class(Rc::new(c)));
                }
                Tok::Kw(Kw::Pass) => {
                    self.bump();
                    self.end_stmt("\"pass\"")?;
                }
                Tok::P(P::Semicolon) => {
                    self.bump();
                }
                Tok::Str(_) | Tok::Int(_) | Tok::Float(_) => {
                    self.bump();
                    self.end_stmt("expression")?;
                }
                Tok::Kw(Kw::Extends) if class.extends.is_none() && class.members.is_empty() && indent > 0 => {
                    self.bump();
                    class.extends = Some(self.extends()?);
                    self.end_stmt("\"extends\"")?;
                }
                Tok::Ident(n) if &**n == "export" => {
                    return err(
                        "The \"export\" keyword was removed in Godot 4. Use an export annotation (\"@export\", \"@export_range\", etc.) instead.",
                        line,
                    )
                }
                Tok::Kw(Kw::ClassName) | Tok::Kw(Kw::Extends) => {
                    let what = if self.is_kw(Kw::ClassName) { "class_name" } else { "extends" };
                    return err(format!("\"{what}\" can only be used once."), line);
                }
                _ => return err(format!("Unexpected {} in class body.", self.found_class()), line),
            }
        }
        if !self.pending_annotations.is_empty() {
            let a = &self.pending_annotations[0];
            return err(format!("Annotation \"@{}\" cannot be applied to a class body end.", a.name), a.line);
        }
        Ok(())
    }

    fn check_member(&mut self, names: &mut FastMap<Rc<str>, &'static str>, name: &Rc<str>, kind: &'static str, line: u32) -> PResult<()> {
        if let Some(prev) = names.insert(name.clone(), kind) {
            let msg = match (kind, prev) {
                ("function", p) => format!("Function \"{name}\" has the same name as a previously declared {p}."),
                ("variable", "function") => format!("Variable \"{name}\" has the same name as a previously declared function."),
                (k, "function") => format!("{} \"{name}\" has the same name as a previously declared function.", capitalize(k)),
                (_, p) => format!("There is already a {p} named \"{name}\" declared in this scope."),
            };
            return err(msg, line);
        }
        Ok(())
    }

    fn inner_class(&mut self, anns: Vec<Annotation>) -> PResult<Class> {
        self.check_stack()?;
        let line = self.line();
        self.bump();
        let name = self.ident().ok_or_else(|| ParseError { msg: "Expected identifier for the class name after \"class\".".into(), line })?;
        let mut c = Class { name: Some(name), line, ..Default::default() };
        c.is_abstract = anns.iter().any(|a| &*a.name == "abstract");
        c.annotations = anns;
        if self.eat_kw(Kw::Extends) {
            c.extends = Some(self.extends()?);
        }
        self.check_error()?;
        if !self.eat_p(P::Colon) {
            return err("Expected \":\" after class declaration.".to_string(), self.line());
        }
        if !self.is_eol() {
            // A single-line body (`class A: pass`).
            self.class_members_inline(&mut c)?;
            return Ok(c);
        }
        let parent = *self.block_indent.last().unwrap();
        if matches!(self.tok(), Tok::Eof) || self.t().indent <= parent {
            return err("Expected indented block after class declaration.", self.line());
        }
        let indent = self.t().indent;
        self.block_indent.push(indent);
        let saved = std::mem::take(&mut self.scopes);
        let r = self.class_members(&mut c, indent);
        self.scopes = saved;
        self.block_indent.pop();
        r?;
        Ok(c)
    }

    fn class_members_inline(&mut self, c: &mut Class) -> PResult<()> {
        loop {
            match self.tok() {
                Tok::Kw(Kw::Pass) => {
                    self.bump();
                }
                Tok::Kw(Kw::Var) => {
                    let v = self.var_decl(false, true)?;
                    c.members.push(Member::Var(v));
                    continue;
                }
                Tok::Kw(Kw::Func) => {
                    let f = self.func(false)?;
                    c.members.push(Member::Func(Rc::new(f)));
                    continue;
                }
                _ => {}
            }
            if self.eat_p(P::Semicolon) && !self.is_eol() {
                continue;
            }
            break;
        }
        Ok(())
    }

    fn take_annotations(&mut self, target: &str) -> PResult<Vec<Annotation>> {
        let anns = std::mem::take(&mut self.pending_annotations);
        for a in &anns {
            let ok = match target {
                "variable" => VAR_ANNOTATIONS.contains(&&*a.name) || matches!(&*a.name, "warning_ignore" | "export_category"),
                "function" => matches!(&*a.name, "rpc" | "warning_ignore" | "abstract"),
                "class" => matches!(&*a.name, "warning_ignore" | "abstract"),
                "statement" => &*a.name == "warning_ignore",
                _ => &*a.name == "warning_ignore",
            };
            if !ok {
                let what = match target {
                    "variable" | "statement" => format!("a {target}"),
                    "constant" => "a constant".into(),
                    "enum" => "an enum".into(),
                    t => format!("a {t}"),
                };
                return err(format!("Annotation \"@{}\" cannot be applied to {what}.", a.name), a.line);
            }
            if &*a.name == "warning_ignore" {
                for arg in &a.args {
                    if let ExprKind::Lit(Lit::Str(s)) = &arg.kind {
                        let end = self.line();
                        self.ignored.push((s.to_ascii_uppercase(), a.line, end));
                    }
                }
            }
        }
        Ok(anns)
    }

    fn ignore_region(&mut self, a: &Annotation) -> PResult<()> {
        for arg in &a.args {
            let ExprKind::Lit(Lit::Str(s)) = &arg.kind else { continue };
            let code = s.to_ascii_uppercase();
            if &*a.name == "warning_ignore_start" {
                if let Some((_, l)) = self.open_ignores.iter().find(|(c, _)| *c == code) {
                    return err(format!("Warning \"{code}\" is already being ignored by \"@warning_ignore_start\" at line {l}."), a.line);
                }
                self.open_ignores.push((code, a.line));
            } else {
                match self.open_ignores.iter().position(|(c, _)| *c == code) {
                    Some(i) => {
                        let (c, l) = self.open_ignores.remove(i);
                        self.ignored.push((c, l, a.line));
                    }
                    None => {
                        return err(format!("Warning \"{code}\" is not being ignored by \"@warning_ignore_start\"."), a.line)
                    }
                }
            }
        }
        Ok(())
    }

    fn annotation(&mut self) -> PResult<Annotation> {
        let line = self.line();
        let Tok::Annotation(name) = &self.bump().tok else { unreachable!() };
        let name = name.clone();
        match name.as_ref() {
            "deprecated" | "experimental" => {
                return err(format!("\"@{name}\" annotation does not exist. Use \"## @{name}: Reason here.\" instead."), line)
            }
            "tutorial" => {
                return err(
                    "\"@tutorial\" annotation does not exist. Use \"## @tutorial(Title): https://example.com\" instead.",
                    line,
                )
            }
            n if !is_known_annotation(n) => return err(format!("Unrecognized annotation: \"@{name}\"."), line),
            _ => {}
        }
        let mut args = Vec::new();
        if self.is_p(P::LParen) && !self.t().line_start {
            self.bump();
            self.nl_depth += 1;
            while !self.is_p(P::RParen) {
                self.check_error()?;
                if self.is_p(P::Comma) || matches!(self.tok(), Tok::Eof) {
                    self.nl_depth -= 1;
                    return err("Expected expression as the annotation argument.", self.line());
                }
                let arg = self.expr()?;
                push_node(&mut args, arg, self.is_p(P::RParen));
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
            self.nl_depth -= 1;
            self.expect_p(P::RParen, "Expected \")\" after annotation arguments.")?;
        }
        Ok(Annotation { name, args, line })
    }

    // ---- declarations ------------------------------------------------------------------------

    fn type_ref(&mut self) -> PResult<TypeRef> {
        self.check_stack()?;
        let line = self.line();
        self.check_error()?;
        let first = match self.tok() {
            Tok::Ident(_) => self.ident().unwrap(),
            Tok::Kw(Kw::Void) => {
                self.bump();
                "void".into()
            }
            Tok::Kw(Kw::Null) => {
                self.bump();
                "null".into()
            }
            _ => return err("Expected type specifier after \":\".".to_string(), line),
        };
        let mut path = vec![first];
        while self.is_p(P::Period) && matches!(self.peek_tok(1), Tok::Ident(_)) {
            self.bump();
            path.push(self.ident().unwrap());
        }
        let mut params = Vec::new();
        if self.is_p(P::LBracket) {
            self.bump();
            self.nl_depth += 1;
            loop {
                let param = self.type_ref()?;
                let last = !self.eat_p(P::Comma) || self.is_p(P::RBracket);
                push_node(&mut params, param, last);
                if last {
                    break;
                }
            }
            self.nl_depth -= 1;
            self.expect_p(P::RBracket, "Expected closing \"]\" after collection type.")?;
        }
        Ok(TypeRef { path, params, line })
    }

    fn var_decl(&mut self, is_static: bool, member: bool) -> PResult<VarDecl> {
        let line = self.line();
        let anns = if member {
            
            self.take_annotations("variable")?
        } else {
            self.take_annotations("statement")?
        };
        self.bump(); // var
        self.check_error()?;
        let name = self.name_like().ok_or_else(|| ParseError { msg: "Expected variable name after \"var\".".into(), line: self.line() })?;
        let mut v = VarDecl {
            name,
            ty: None,
            infer: false,
            value: None,
            is_static,
            annotations: anns,
            setter: None,
            getter: None,
            line,
        };
        if self.eat_p(P::ColonEq) || (self.is_p(P::Colon) && matches!(self.peek_tok(1), Tok::P(P::Eq)) && { self.bump(); self.bump(); true }) {
            v.infer = true;
            v.value = Some(self.expr_after("Expected expression for variable initial value after \":=\".")?);
        } else {
            if self.is_p(P::Colon) {
                // `var x: Type` or `var x:` followed by an accessor block.
                let colon_line_end = {
                    let n = &self.toks[self.p + 1];
                    n.line_start || matches!(n.tok, Tok::Eof)
                };
                if member && colon_line_end {
                    self.bump();
                    self.accessors(&mut v)?;
                    return Ok(v);
                }
                self.bump();
                v.ty = Some(self.type_ref()?);
            }
            if self.eat_p(P::Eq) {
                v.value = Some(self.expr_after("Expected expression for variable initial value after \"=\".")?);
            }
        }
        if member && self.is_p(P::Colon) {
            self.bump();
            self.accessors(&mut v)?;
            return Ok(v);
        }
        self.end_stmt("variable declaration")?;
        Ok(v)
    }

    fn accessors(&mut self, v: &mut VarDecl) -> PResult<()> {
        // `set = f, get = g` on the same line, or a block of `set(value):` / `get:` bodies.
        if !self.is_eol() {
            loop {
                let which = self.ident().ok_or_else(|| ParseError {
                    msg: "Expected \"get\" or \"set\" for property declaration.".into(),
                    line: self.line(),
                })?;
                let line = self.line();
                self.expect_p(P::Eq, &format!("Expected \"=\" after \"{which}\"."))?;
                let f = self.ident().ok_or_else(|| ParseError { msg: format!("Expected {which}ter function name after \"=\"."), line })?;
                match &*which {
                    "set" => v.setter = Some(Accessor::Named(f, line)),
                    "get" => v.getter = Some(Accessor::Named(f, line)),
                    _ => return err("Expected \"get\" or \"set\" for property declaration.", line),
                }
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
            return self.end_stmt("property declaration").map(|_| ());
        }
        let parent = *self.block_indent.last().unwrap();
        if self.t().indent <= parent {
            return err("Expected indented block after property declaration.", self.line());
        }
        let indent = self.t().indent;
        self.block_indent.push(indent);
        while self.t().line_start && self.t().indent == indent && !matches!(self.tok(), Tok::Eof) {
            let line = self.line();
            let which = self.ident().ok_or_else(|| ParseError { msg: "Expected \"get\" or \"set\" for property declaration.".into(), line })?;
            if self.is_p(P::Eq) {
                self.bump();
                let f = self.ident().unwrap_or_else(|| "".into());
                match &*which {
                    "set" => v.setter = Some(Accessor::Named(f, line)),
                    _ => v.getter = Some(Accessor::Named(f, line)),
                }
                if self.eat_p(P::Comma) {
                    let line = self.line();
                    let which = self.ident().unwrap_or_else(|| "".into());
                    self.expect_p(P::Eq, "Expected \"=\".")?;
                    let f = self.ident().unwrap_or_else(|| "".into());
                    match &*which {
                        "set" => v.setter = Some(Accessor::Named(f, line)),
                        _ => v.getter = Some(Accessor::Named(f, line)),
                    }
                }
                self.end_stmt("property declaration")?;
                continue;
            }
            match &*which {
                "get" => {
                    if self.eat_p(P::LParen) {
                        self.expect_p(P::RParen, "Expected \")\" after \"get(\".")?;
                    }
                    if self.eat_p(P::Eq) {
                        let f = self.ident().unwrap_or_else(|| "".into());
                        v.getter = Some(Accessor::Named(f, line));
                        self.end_stmt("property declaration")?;
                        continue;
                    }
                    self.expect_p(P::Colon, "Expected \":\" after \"get\".")?;
                    self.push_block();
                    self.loop_depth.push(0);
                    let body = self.suite("\"get\"");
                    self.loop_depth.pop();
                    self.pop_block();
                    v.getter = Some(Accessor::Inline { param: None, body: body?, line });
                }
                "set" => {
                    if self.eat_p(P::Eq) {
                        let f = self.ident().unwrap_or_else(|| "".into());
                        v.setter = Some(Accessor::Named(f, line));
                        self.end_stmt("property declaration")?;
                        continue;
                    }
                    self.expect_p(P::LParen, "Expected \"(\" after \"set\".")?;
                    let param = self.ident().ok_or_else(|| ParseError { msg: "Expected parameter name after \"(\".".into(), line })?;
                    self.expect_p(P::RParen, "Expected \")\" after parameter name.")?;
                    self.expect_p(P::Colon, "Expected \":\" after \"set(...)\".")?;
                    self.push_block();
                    self.declare(&param, Local::Param, line)?;
                    self.loop_depth.push(0);
                    let body = self.suite("\"set\"");
                    self.loop_depth.pop();
                    self.pop_block();
                    v.setter = Some(Accessor::Inline { param: Some(param), body: body?, line });
                }
                _ => {
                    self.block_indent.pop();
                    return err("Expected \"get\" or \"set\" for property declaration.", line);
                }
            }
        }
        self.block_indent.pop();
        Ok(())
    }

    fn const_decl(&mut self) -> PResult<ConstDecl> {
        let line = self.line();
        self.bump();
        self.check_error()?;
        let name = self.name_like().ok_or_else(|| ParseError { msg: "Expected constant name after \"const\".".into(), line: self.line() })?;
        let mut ty = None;
        let mut infer = false;
        if self.eat_p(P::ColonEq) || (self.is_p(P::Colon) && matches!(self.peek_tok(1), Tok::P(P::Eq)) && { self.bump(); self.bump(); true }) {
            infer = true;
        } else {
            if self.eat_p(P::Colon) {
                ty = Some(self.type_ref()?);
            }
            if !self.eat_p(P::Eq) {
                return err("Expected initializer after constant name.", self.line());
            }
        }
        let value = self.expr_after("Expected initializer expression for constant.")?;
        self.end_stmt("constant declaration")?;
        Ok(ConstDecl { name, ty, infer, value, line })
    }

    fn signal(&mut self) -> PResult<SignalDecl> {
        let line = self.line();
        self.bump();
        let name = self.ident().ok_or_else(|| ParseError { msg: "Expected signal name after \"signal\".".into(), line })?;
        let mut params = Vec::new();
        if self.eat_p(P::LParen) {
            self.nl_depth += 1;
            while !self.is_p(P::RParen) {
                let pl = self.line();
                let n = self.ident().ok_or_else(|| ParseError { msg: "Expected signal parameter name.".into(), line: pl })?;
                let mut ty = None;
                if self.eat_p(P::Colon) {
                    ty = Some(self.type_ref()?);
                }
                if self.is_p(P::Eq) {
                    self.nl_depth -= 1;
                    return err("Signal parameters cannot have a default value.", pl);
                }
                let param = Param { name: n, ty, infer: false, default: None, line: pl };
                push_node(&mut params, param, self.is_p(P::RParen));
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
            self.nl_depth -= 1;
            self.expect_p(P::RParen, "Expected closing \")\" after signal parameters.")?;
        }
        self.end_stmt("signal declaration")?;
        Ok(SignalDecl { name, params, line })
    }

    fn enum_decl(&mut self) -> PResult<EnumDecl> {
        let line = self.line();
        self.bump();
        let name = self.ident();
        self.expect_p(P::LBrace, "Expected \"{\" after \"enum\".")?;
        self.nl_depth += 1;
        let mut values = Vec::new();
        while !self.is_p(P::RBrace) {
            self.check_error()?;
            let vl = self.line();
            let n = self.ident().ok_or_else(|| ParseError { msg: "Expected identifier for enum key.".into(), line: vl })?;
            let v = if self.eat_p(P::Eq) { Some(self.expr()?) } else { None };
            values.push((n, v, vl));
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.nl_depth -= 1;
        self.expect_p(P::RBrace, "Expected closing \"}\" for enum.")?;
        self.end_stmt("enum")?;
        Ok(EnumDecl { name, values, line })
    }

    fn params(&mut self, f: &mut Func) -> PResult<()> {
        self.nl_depth += 1;
        while !self.is_p(P::RParen) {
            self.check_error()?;
            let line = self.line();
            let rest = self.eat_p(P::PeriodPeriodPeriod);
            if f.rest.is_some() {
                self.nl_depth -= 1;
                return err("Cannot have parameters after the rest parameter.", line);
            }
            let name = self.name_like().ok_or_else(|| ParseError { msg: "Expected parameter name.".into(), line })?;
            let mut p = Param { name, ty: None, infer: false, default: None, line };
            if self.eat_p(P::ColonEq) || (self.is_p(P::Colon) && matches!(self.peek_tok(1), Tok::P(P::Eq)) && { self.bump(); self.bump(); true }) {
                p.infer = true;
                p.default = Some(self.expr()?);
            } else {
                if self.eat_p(P::Colon) {
                    p.ty = Some(self.type_ref()?);
                }
                if self.eat_p(P::Eq) {
                    p.default = Some(self.expr_after("Expected expression for parameter default value after \"=\".")?);
                }
            }
            if rest {
                if p.default.is_some() {
                    self.nl_depth -= 1;
                    return err("The rest parameter cannot have a default value.", line);
                }
                f.rest = Some(p);
            } else {
                push_node(&mut f.params, p, self.is_p(P::RParen));
            }
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.nl_depth -= 1;
        self.check_error()?;
        if !self.eat_p(P::RParen) {
            return err("Expected closing \")\" after function parameters.", self.line());
        }
        Ok(())
    }

    /// `func name(params) -> T: body` (or a lambda when `lambda`).
    fn func(&mut self, lambda: bool) -> PResult<Func> {
        let line = self.line();
        self.bump(); // func
        let name = if lambda {
            self.ident()
        } else {
            Some(self.name_like().ok_or_else(|| ParseError { msg: "Expected function name after \"func\".".into(), line })?)
        };
        let mut f = Func {
            name,
            params: Vec::new(),
            rest: None,
            ret: None,
            ret_void: false,
            body: Vec::new(),
            is_static: false,
            annotations: Vec::new(),
            line,
            end_line: line,
            is_lambda: lambda,
            bodyless: false,
        };
        self.check_error()?;
        if !self.eat_p(P::LParen) {
            let what = if lambda { "lambda" } else { "function name" };
            return err(format!("Expected opening \"(\" after {what}."), self.line());
        }
        self.push_block();
        let r = self.func_rest(&mut f, lambda);
        self.pop_block();
        r?;
        Ok(f)
    }

    fn func_rest(&mut self, f: &mut Func, lambda: bool) -> PResult<()> {
        self.params(f)?;
        for p in f.params.iter().chain(f.rest.iter()) {
            self.declare(&p.name, Local::Param, p.line)?;
        }
        if self.eat_p(P::Arrow) {
            if self.eat_kw(Kw::Void) {
                f.ret_void = true;
            } else {
                f.ret = Some(self.type_ref()?);
            }
        }
        self.check_error()?;
        if !self.is_p(P::Colon) {
            if !lambda && f.annotations.iter().any(|a| &*a.name == "abstract") || (!lambda && self.is_eol()) {
                f.bodyless = true;
                return self.end_stmt("bodyless function declaration").map(|_| ());
            }
            if !lambda {
                f.bodyless = true;
                return self.end_stmt("bodyless function declaration").map(|_| ());
            }
            return err("Expected \":\" after lambda declaration.", self.line());
        }
        self.bump();
        self.loop_depth.push(0);
        let saved_inline = self.inline_lambda;
        if !lambda {
            self.inline_lambda = 0;
        }
        let body = self.suite(if lambda { "lambda declaration" } else { "function declaration" });
        self.inline_lambda = saved_inline;
        self.loop_depth.pop();
        f.body = body?;
        f.end_line = self.toks[self.p.saturating_sub(1)].line;
        if f.name.as_deref() == Some("_init") || f.name.as_deref() == Some("_static_init") {
            check_ctor_returns(&f.body)?;
        }
        Ok(())
    }

    // ---- statements ----------------------------------------------------------------------------

    /// The statements after a `:`, on the same line or as an indented block.
    fn suite(&mut self, ctx: &str) -> PResult<Vec<Stmt>> {
        self.push_block();
        let r = self.suite_inner(ctx);
        self.pop_block();
        r
    }

    fn suite_inner(&mut self, ctx: &str) -> PResult<Vec<Stmt>> {
        let mut out = Vec::new();
        self.check_error()?;
        if !(self.t().line_start || matches!(self.tok(), Tok::Eof)) {
            if self.at_inline_end() {
                return Ok(out);
            }
            self.line_stmts(&mut out, None)?;
            return Ok(out);
        }
        let parent = *self.block_indent.last().unwrap();
        if matches!(self.tok(), Tok::Eof) || self.t().indent <= parent {
            return err(format!("Expected indented block after {ctx}."), self.line());
        }
        let indent = self.t().indent;
        self.block_indent.push(indent);
        let saved_depth = std::mem::replace(&mut self.nl_depth, 0);
        let r = (|| {
            while !matches!(self.tok(), Tok::Eof) && self.t().line_start && self.t().indent >= indent {
                self.check_error()?;
                if self.t().indent > indent {
                    return err("Unexpected indent.", self.line());
                }
                self.line_stmts(&mut out, Some(indent))?;
            }
            Ok(())
        })();
        self.nl_depth = saved_depth;
        self.block_indent.pop();
        r?;
        Ok(out)
    }

    /// The statements of one line (separated by `;`).
    fn line_stmts(&mut self, out: &mut Vec<Stmt>, indent: Option<u32>) -> PResult<()> {
        let mut first = true;
        loop {
            if !first || self.is_p(P::Semicolon) {
                while self.eat_p(P::Semicolon) {}
                if self.is_eol() || self.at_inline_end() {
                    return Ok(());
                }
            }
            first = false;
            let semi = self.statement(out, indent)?;
            if semi && !self.is_eol() && !self.at_inline_end() {
                continue;
            }
            return Ok(());
        }
    }

    fn at_inline_end(&self) -> bool {
        self.inline_lambda > 0 && matches!(self.tok(), Tok::P(P::RParen | P::RBracket | P::RBrace | P::Comma))
    }

    /// Ends a simple statement: `;` (returns true), a line break, or the end of an inline lambda.
    fn end_stmt(&mut self, what: &str) -> PResult<bool> {
        if self.eat_p(P::Semicolon) {
            return Ok(true);
        }
        if self.is_p(P::Question) {
            return err(
                "Unexpected \"?\" in source. If you want a ternary operator, use \"truthy_value if true_condition else falsy_value\".",
                self.line(),
            );
        }
        if self.is_eol() || self.at_inline_end() {
            return Ok(false);
        }
        self.check_error()?;
        err(format!("Expected end of statement after {what}, found {} instead.", self.found()), self.line())
    }

    /// One statement; returns whether it ended with `;`.
    fn statement(&mut self, out: &mut Vec<Stmt>, indent: Option<u32>) -> PResult<bool> {
        self.check_stack()?;
        self.check_error()?;
        let line = self.line();
        // A newline ends an inline suite. In a block, only a dedent
        // ends it. Size the first allocation once that boundary is known.
        let mut push = |p: &Self, kind: StmtKind| {
            let last = out.is_empty() && (matches!(p.tok(), Tok::Eof) || p.at_inline_end()
                || (p.t().line_start && indent.is_none_or(|level| p.t().indent < level)));
            push_node(out, Stmt { kind, line }, last);
        };
        match self.tok() {
            Tok::Annotation(_) => {
                let a = self.annotation()?;
                let name = &*a.name;
                if !matches!(name, "warning_ignore") {
                    if matches!(name, "warning_ignore_start" | "warning_ignore_restore") {
                        self.ignore_region(&a)?;
                        return Ok(false);
                    }
                    return err(format!("Annotation \"@{name}\" cannot be applied to a statement."), a.line);
                }
                self.pending_annotations.push(a);
                if self.is_eol() {
                    return Ok(false);
                }
                return self.statement(out, indent);
            }
            Tok::Kw(Kw::Var) => {
                let v = self.var_decl(false, false)?;
                let ends = self.toks[self.p.saturating_sub(1)].tok == Tok::P(P::Semicolon);
                self.declare(&v.name, Local::Var, line)?;
                push(self, StmtKind::Var(v));
                return Ok(ends);
            }
            Tok::Kw(Kw::Const) => {
                self.take_annotations("statement")?;
                let c = self.const_decl()?;
                let ends = self.toks[self.p.saturating_sub(1)].tok == Tok::P(P::Semicolon);
                self.declare(&c.name, Local::Const, line)?;
                push(self, StmtKind::Const(c));
                return Ok(ends);
            }
            _ => {}
        }
        self.take_annotations("statement")?;
        match self.tok() {
            Tok::Kw(Kw::Pass) => {
                self.bump();
                push(self, StmtKind::Pass);
                self.end_stmt("\"pass\"")
            }
            Tok::Kw(Kw::Break) | Tok::Kw(Kw::Continue) => {
                let brk = self.is_kw(Kw::Break);
                self.bump();
                if *self.loop_depth.last().unwrap() == 0 {
                    let w = if brk { "break" } else { "continue" };
                    return err(format!("Cannot use \"{w}\" outside of a loop."), line);
                }
                push(self, if brk { StmtKind::Break } else { StmtKind::Continue });
                self.end_stmt(if brk { "\"break\"" } else { "\"continue\"" })
            }
            Tok::Kw(Kw::Breakpoint) => {
                self.bump();
                push(self, StmtKind::Breakpoint);
                self.end_stmt("\"breakpoint\"")
            }
            Tok::Kw(Kw::Return) => {
                self.bump();
                let v = if self.is_eol() || self.is_p(P::Semicolon) || self.at_inline_end() { None } else { Some(self.expr()?) };
                push(self, StmtKind::Return(v));
                self.end_stmt("return statement")
            }
            Tok::Kw(Kw::Assert) => {
                self.bump();
                self.expect_p(P::LParen, "Expected \"(\" after \"assert\".")?;
                self.nl_depth += 1;
                let cond = self.expr_after("Expected expression to assert.")?;
                let mut msg = None;
                if self.eat_p(P::Comma) && !self.is_p(P::RParen) {
                    msg = Some(self.expr()?);
                    self.eat_p(P::Comma);
                }
                self.nl_depth -= 1;
                self.expect_p(P::RParen, "Expected \")\" after assert expression.")?;
                push(self, StmtKind::Assert { cond, msg });
                self.end_stmt("\"assert\"")
            }
            Tok::Kw(Kw::If) => {
                self.bump();
                let kind = self.if_rest()?;
                push(self, kind);
                Ok(false)
            }
            Tok::Kw(Kw::While) => {
                self.bump();
                let cond = self.expr_noassign("Expected conditional expression after \"while\".")?;
                self.check_error()?;
                if !self.eat_p(P::Colon) {
                    return err(format!("Expected \":\" after \"while\" condition, found {} instead.", self.found()), self.line());
                }
                *self.loop_depth.last_mut().unwrap() += 1;
                let body = self.suite("\"while\" block");
                *self.loop_depth.last_mut().unwrap() -= 1;
                push(self, StmtKind::While { cond, body: body? });
                Ok(false)
            }
            Tok::Kw(Kw::For) => {
                self.bump();
                let var = self.name_like().ok_or_else(|| ParseError { msg: "Expected loop variable name after \"for\".".into(), line })?;
                let mut ty = None;
                if self.eat_p(P::Colon) {
                    ty = Some(self.type_ref()?);
                }
                self.check_error()?;
                if !self.eat_kw(Kw::In) {
                    return err("Expected \"in\" after \"for\" variable name.".to_string(), self.line());
                }
                let iter = self.expr_noassign("Expected iterable after \"in\".")?;
                self.check_error()?;
                if !self.eat_p(P::Colon) {
                    return err(format!("Expected \":\" after \"for\" condition, found {} instead.", self.found()), self.line());
                }
                *self.loop_depth.last_mut().unwrap() += 1;
                self.push_block();
                let r = self.declare(&var, Local::Var, line).and_then(|_| self.suite("\"for\" block"));
                self.pop_block();
                *self.loop_depth.last_mut().unwrap() -= 1;
                push(self, StmtKind::For { var, ty, iter, body: r? });
                Ok(false)
            }
            Tok::Kw(Kw::Match) if !self.match_as_ident() => {
                self.bump();
                let kind = self.match_rest()?;
                push(self, kind);
                Ok(false)
            }
            Tok::Kw(Kw::Yield) => err("\"yield\" was removed in Godot 4. Use \"await\" instead.", line),
            Tok::P(P::Question) => err(
                "Unexpected \"?\" in source. If you want a ternary operator, use \"truthy_value if true_condition else falsy_value\".",
                line,
            ),
            Tok::Kw(Kw::Elif) | Tok::Kw(Kw::Else) => err(format!("Expected statement, found {} instead.", self.found_tok()), line),
            Tok::Kw(Kw::In) | Tok::Kw(Kw::Class) | Tok::Kw(Kw::Signal) | Tok::Kw(Kw::Enum) | Tok::Kw(Kw::Static) | Tok::Kw(Kw::Extends) | Tok::Kw(Kw::ClassName) => {
                err(format!("Expected statement, found {} instead.", self.found_tok()), line)
            }
            _ => {
                // Only statements allow assignment. Keep both operands
                // inline instead of boxing them in a temporary expression.
                let target = self.expr_prec(Prec::Assignment)?;
                if let Some(op) = self.assign_op().filter(|_| !self.is_eol()) {
                    let at = self.p;
                    self.bump();
                    self.check_error()?;
                    if self.is_eol() || self.is_p(P::Semicolon) {
                        let sym = self.toks[at].tok.describe();
                        return err(format!("Expected an expression after \"{sym}\"."), self.line());
                    }
                    let value = self.expr()?;
                    push(self, StmtKind::Assign { target, op, value });
                } else if matches!(target.kind, ExprKind::Lambda(_)) {
                    return err("Standalone lambdas cannot be accessed. Consider assigning it to a variable.", line);
                } else {
                    push(self, StmtKind::Expr(target));
                }
                self.end_stmt("expression")
            }
        }
    }

    fn match_as_ident(&self) -> bool {
        // `match` followed by an operator or line end is the identifier.
        match self.peek_tok(1) {
            Tok::P(p) => !matches!(p, P::LParen | P::LBracket | P::LBrace | P::Minus | P::Plus | P::Bang | P::Tilde | P::Dollar),
            Tok::Eof => true,
            _ => self.toks[self.p + 1].line_start,
        }
    }

    fn if_rest(&mut self) -> PResult<StmtKind> {
        let cond = self.expr_noassign("Expected conditional expression after \"if\".")?;
        self.check_error()?;
        if !self.eat_p(P::Colon) {
            return err(format!("Expected \":\" after \"if\" condition, found {} instead.", self.found()), self.line());
        }
        let then = self.suite("\"if\" block")?;
        let mut elifs = Vec::new();
        let mut other = None;
        let indent = *self.block_indent.last().unwrap();
        loop {
            let at_branch = |s: &Self| {
                // `elif` / `else` continue the `if` at the same indentation (or on the same line
                // for a single-line `if` in an inline lambda).
                (s.t().line_start && s.t().indent == indent) || !s.t().line_start || s.nl_depth > 0
            };
            if self.is_kw(Kw::Elif) && at_branch(self) {
                self.bump();
                let c = self.expr_noassign("Expected conditional expression after \"elif\".")?;
                self.check_error()?;
                if !self.eat_p(P::Colon) {
                    return err(format!("Expected \":\" after \"elif\" condition, found {} instead.", self.found()), self.line());
                }
                let b = self.suite("\"elif\" block")?;
                elifs.push((c, b));
            } else if self.is_kw(Kw::Else) && at_branch(self) {
                self.bump();
                self.check_error()?;
                if !self.eat_p(P::Colon) {
                    return err("Expected \":\" after \"else\".".to_string(), self.line());
                }
                other = Some(self.suite("\"else\" block")?);
                break;
            } else {
                break;
            }
        }
        Ok(StmtKind::If { cond, then, elifs, other })
    }

    fn match_rest(&mut self) -> PResult<StmtKind> {
        let subject = self.expr_noassign("Expected expression to test after \"match\".")?;
        self.check_error()?;
        if !self.eat_p(P::Colon) {
            return err("Expected \":\" after \"match\" expression.".to_string(), self.line());
        }
        if !self.is_eol() {
            return err("Expected a newline after \"match\" statement.", self.line());
        }
        let parent = *self.block_indent.last().unwrap();
        if self.t().indent <= parent || matches!(self.tok(), Tok::Eof) {
            return err("Expected indented block after \"match\" statement.", self.line());
        }
        let indent = self.t().indent;
        self.block_indent.push(indent);
        let mut branches = Vec::new();
        let r = (|| {
            while !matches!(self.tok(), Tok::Eof) && self.t().line_start && self.t().indent == indent {
                self.check_error()?;
                if let Tok::Annotation(_) = self.tok() {
                    let a = self.annotation()?;
                    self.pending_annotations.push(a);
                    self.take_annotations("statement")?;
                    continue;
                }
                if self.is_kw(Kw::Pass) {
                    self.bump();
                    self.end_stmt("\"pass\"")?;
                    continue;
                }
                let bl = self.line();
                let mut patterns = Vec::new();
                loop {
                    patterns.push(self.pattern(true)?);
                    if !self.eat_p(P::Comma) {
                        break;
                    }
                }
                if patterns.len() > 1 && patterns.iter().any(has_bind) {
                    return err("Cannot use a variable bind with multiple patterns.", bl);
                }
                let mut guard = None;
                if self.eat_kw(Kw::When) {
                    guard = Some(self.expr_noassign("Expected expression for pattern guard after \"when\".")?);
                }
                self.check_error()?;
                if !self.eat_p(P::Colon) {
                    return err("Expected \":\" after \"match\" patterns.".to_string(), self.line());
                }
                self.push_block();
                let mut binds = Vec::new();
                for p in &patterns {
                    collect_binds(p, &mut binds);
                }
                let mut r = Ok(Vec::new());
                for (b, l) in &binds {
                    if let Err(e) = self.declare(b, Local::Var, *l) {
                        r = Err(e);
                    }
                }
                if r.is_ok() {
                    r = self.suite_inner("\"match\" branch");
                }
                self.pop_block();
                branches.push(MatchBranch { patterns, guard, body: r?, line: bl });
            }
            Ok(())
        })();
        self.block_indent.pop();
        r?;
        Ok(StmtKind::Match { subject, branches })
    }

    fn pattern(&mut self, top: bool) -> PResult<Pattern> {
        self.check_stack()?;
        self.check_error()?;
        let line = self.line();
        match self.tok() {
            Tok::Kw(Kw::Var) => {
                self.bump();
                let n = self.name_like().ok_or_else(|| ParseError { msg: "Expected bind name after \"var\".".into(), line })?;
                Ok(Pattern::Bind(n, line))
            }
            Tok::Ident(n) if &**n == "_" => {
                self.bump();
                Ok(Pattern::Wildcard)
            }
            Tok::P(P::PeriodPeriod) if !top => {
                self.bump();
                Ok(Pattern::Wildcard)
            }
            Tok::P(P::LBracket) => {
                self.bump();
                self.nl_depth += 1;
                let mut items = Vec::new();
                let mut open = false;
                while !self.is_p(P::RBracket) {
                    if self.eat_p(P::PeriodPeriod) {
                        open = true;
                        self.eat_p(P::Comma);
                        break;
                    }
                    items.push(self.pattern(false)?);
                    if !self.eat_p(P::Comma) {
                        break;
                    }
                }
                self.nl_depth -= 1;
                self.expect_p(P::RBracket, "Expected \"]\" to close the array pattern.")?;
                Ok(Pattern::Array(items, open))
            }
            Tok::P(P::LBrace) => {
                self.bump();
                self.nl_depth += 1;
                let mut items = Vec::new();
                let mut open = false;
                while !self.is_p(P::RBrace) {
                    if self.eat_p(P::PeriodPeriod) {
                        open = true;
                        self.eat_p(P::Comma);
                        break;
                    }
                    let k = self.expr_prec(Prec::Ternary)?;
                    let v = if self.eat_p(P::Colon) { Some(self.pattern(false)?) } else { None };
                    items.push((k, v));
                    if !self.eat_p(P::Comma) {
                        break;
                    }
                }
                self.nl_depth -= 1;
                self.expect_p(P::RBrace, "Expected \"}\" to close the dictionary pattern.")?;
                Ok(Pattern::Dict(items, open))
            }
            _ => {
                let e = self.expr_prec(Prec::Ternary)?;
                Ok(match &e.kind {
                    ExprKind::Lit(_) => Pattern::Lit(e),
                    ExprKind::Unary(UnOp::Neg, inner) if matches!(inner.kind, ExprKind::Lit(_)) => Pattern::Lit(e),
                    _ => Pattern::Expr(e),
                })
            }
        }
    }

    // ---- expressions ---------------------------------------------------------------------------

    pub fn expr(&mut self) -> PResult<Expr> {
        self.expr_prec(Prec::Cast)
    }

    fn expr_after(&mut self, msg: &str) -> PResult<Expr> {
        self.check_error()?;
        if self.is_eol() || self.is_p(P::Semicolon) {
            return err(msg, self.line());
        }
        self.expr()
    }

    fn expr_noassign(&mut self, msg: &str) -> PResult<Expr> {
        self.check_error()?;
        if self.is_eol() || self.is_p(P::Colon) || matches!(self.tok(), Tok::Kw(Kw::Var | Kw::Const | Kw::Return | Kw::Pass)) {
            return err(msg, self.line());
        }
        self.expr()
    }

    fn assign_op(&self) -> Option<Option<BinOp>> {
        let Tok::P(p) = self.tok() else { return None };
        Some(match p {
            P::Eq => None,
            P::PlusEq => Some(BinOp::Add),
            P::MinusEq => Some(BinOp::Sub),
            P::StarEq => Some(BinOp::Mul),
            P::StarStarEq => Some(BinOp::Pow),
            P::SlashEq => Some(BinOp::Div),
            P::PercentEq => Some(BinOp::Mod),
            P::ShlEq => Some(BinOp::Shl),
            P::ShrEq => Some(BinOp::Shr),
            P::AmpEq => Some(BinOp::BitAnd),
            P::PipeEq => Some(BinOp::BitOr),
            P::CaretEq => Some(BinOp::BitXor),
            _ => return None,
        })
    }

    fn infix_prec(&self) -> Option<Prec> {
        if self.is_eol() {
            return None;
        }
        Some(match self.tok() {
            Tok::P(p) => match p {
                P::Plus | P::Minus => Prec::AddSub,
                P::Star | P::Slash | P::Percent => Prec::Factor,
                P::StarStar => Prec::Power,
                P::Shl | P::Shr => Prec::BitShift,
                P::Amp => Prec::BitAnd,
                P::Caret => Prec::BitXor,
                P::Pipe => Prec::BitOr,
                P::EqEq | P::Ne | P::Lt | P::Le | P::Gt | P::Ge => Prec::Comparison,
                P::AmpAmp => Prec::LogicAnd,
                P::PipePipe => Prec::LogicOr,
                P::LParen | P::LBracket | P::Period => Prec::Call,
                _ => return None,
            },
            Tok::Kw(k) => match k {
                Kw::And => Prec::LogicAnd,
                Kw::Or => Prec::LogicOr,
                Kw::In => Prec::ContentTest,
                Kw::Not if matches!(self.peek_tok(1), Tok::Kw(Kw::In)) => Prec::ContentTest,
                Kw::Is => Prec::TypeTest,
                Kw::As => Prec::Cast,
                Kw::If => Prec::Ternary,
                _ => return None,
            },
            _ => return None,
        })
    }

    fn expr_prec(&mut self, min: Prec) -> PResult<Expr> {
        self.check_stack()?;
        let mut lhs = self.prefix()?;
        while let Some(prec) = self.infix_prec() {
            if prec < min {
                break;
            }
            lhs = self.infix(lhs, prec)?;
        }
        // An assignment ends the outer statement's target. Everywhere
        // else, including a nested operand, it is an error at the operator.
        if min != Prec::Assignment && self.assign_op().is_some() && !self.is_eol() {
            return err("Assignment is not allowed inside an expression.", self.line());
        }
        Ok(lhs)
    }

    fn operand(&mut self, prec: Prec, op: &str) -> PResult<Expr> {
        self.check_error()?;
        if self.is_eol() || matches!(self.tok(), Tok::P(P::RParen | P::RBracket | P::RBrace | P::Comma | P::Semicolon | P::Colon)) {
            return err(format!("Expected expression after \"{op}\" operator."), self.line());
        }
        self.expr_prec(prec)
    }

    fn infix(&mut self, lhs: Expr, prec: Prec) -> PResult<Expr> {
        let (line, col) = (lhs.line, lhs.col);
        let at = self.p;
        self.bump();
        let bin = |op: BinOp, l: Expr, r: Expr| Expr::new(ExprKind::Binary(op, Box::new(l), Box::new(r)), line, col);
        Ok(match self.toks[at].tok {
            Tok::P(p) => match p {
                P::LParen => {
                    let args = self.call_args()?;
                    Expr::new(ExprKind::Call { callee: Box::new(lhs), args }, line, col)
                }
                P::LBracket => {
                    self.nl_depth += 1;
                    self.check_error()?;
                    if self.is_p(P::RBracket) {
                        self.nl_depth -= 1;
                        return err("Expected expression after \"[\".", self.line());
                    }
                    let idx = self.expr()?;
                    self.nl_depth -= 1;
                    self.expect_p(P::RBracket, "Expected \"]\" after subscription index.")?;
                    Expr::new(ExprKind::Index { e: Box::new(lhs), idx: Box::new(idx) }, line, col)
                }
                P::Period => {
                    self.check_error()?;
                    let name: Rc<str> = match self.tok() {
                        Tok::Ident(s) => s.clone(),
                        Tok::Kw(k) => k.name().into(),
                        _ => return err("Expected identifier after \".\" for attribute access.", self.line()),
                    };
                    self.bump();
                    Expr::new(ExprKind::Attr { e: Box::new(lhs), name }, line, col)
                }
                _ => {
                    let op = match p {
                        P::Plus => BinOp::Add,
                        P::Minus => BinOp::Sub,
                        P::Star => BinOp::Mul,
                        P::Slash => BinOp::Div,
                        P::Percent => BinOp::Mod,
                        P::StarStar => BinOp::Pow,
                        P::Shl => BinOp::Shl,
                        P::Shr => BinOp::Shr,
                        P::Amp => BinOp::BitAnd,
                        P::Caret => BinOp::BitXor,
                        P::Pipe => BinOp::BitOr,
                        P::EqEq => BinOp::Eq,
                        P::Ne => BinOp::Ne,
                        P::Lt => BinOp::Lt,
                        P::Le => BinOp::Le,
                        P::Gt => BinOp::Gt,
                        P::Ge => BinOp::Ge,
                        P::AmpAmp => BinOp::And,
                        P::PipePipe => BinOp::Or,
                        _ => unreachable!(),
                    };
                    let r = self.operand(prec.next(), p.text())?;
                    bin(op, lhs, r)
                }
            },
            Tok::Kw(k) => match k {
                Kw::And => {
                    let r = self.operand(prec.next(), "and")?;
                    bin(BinOp::And, lhs, r)
                }
                Kw::Or => {
                    let r = self.operand(prec.next(), "or")?;
                    bin(BinOp::Or, lhs, r)
                }
                Kw::In => {
                    let r = self.operand(prec.next(), "in")?;
                    bin(BinOp::In, lhs, r)
                }
                Kw::Not => {
                    self.bump(); // in
                    let r = self.operand(prec.next(), "not in")?;
                    bin(BinOp::NotIn, lhs, r)
                }
                Kw::Is => {
                    let negated = self.eat_kw(Kw::Not);
                    let ty = self.type_ref()?;
                    Expr::new(ExprKind::Is { e: Box::new(lhs), ty, negated }, line, col)
                }
                Kw::As => {
                    let ty = self.type_ref()?;
                    Expr::new(ExprKind::As { e: Box::new(lhs), ty }, line, col)
                }
                Kw::If => {
                    self.check_error()?;
                    if self.is_eol() || matches!(self.tok(), Tok::Kw(Kw::Var | Kw::Const | Kw::If | Kw::Else | Kw::For | Kw::While | Kw::Return | Kw::Pass)) {
                        return err("Expected conditional expression after \"if\".", self.line());
                    }
                    let cond = self.expr_prec(Prec::LogicOr)?;
                    self.check_error()?;
                    if !self.eat_kw(Kw::Else) {
                        return err("Expected \"else\" after ternary operator condition.", self.line());
                    }
                    self.check_error()?;
                    if self.is_eol() || self.at_inline_end() {
                        return err("Expected expression after \"else\".", self.line());
                    }
                    let other = self.expr_prec(Prec::Ternary)?;
                    Expr::new(ExprKind::Ternary { cond: Box::new(cond), then: Box::new(lhs), other: Box::new(other) }, line, col)
                }
                _ => unreachable!(),
            },
            _ => unreachable!(),
        })
    }

    fn call_args(&mut self) -> PResult<Vec<Expr>> {
        self.nl_depth += 1;
        let mut args = Vec::new();
        let r = (|| {
            while !self.is_p(P::RParen) {
                self.check_error()?;
                if self.is_p(P::Comma) {
                    return err("Expected expression as the function argument.", self.line());
                }
                if matches!(self.tok(), Tok::Eof) {
                    break;
                }
                let arg = self.expr()?;
                push_node(&mut args, arg, self.is_p(P::RParen));
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
            Ok(())
        })();
        self.nl_depth -= 1;
        r?;
        self.check_error()?;
        if !self.eat_p(P::RParen) {
            return err("Expected closing \")\" after call arguments.", self.line());
        }
        Ok(args)
    }

    fn prefix(&mut self) -> PResult<Expr> {
        self.check_error()?;
        let t = self.t();
        let (line, col) = (t.line, t.col);
        let mk = |k: ExprKind| Expr::new(k, line, col);
        Ok(match &t.tok {
            &Tok::Int(n) => {
                self.bump();
                mk(ExprKind::Lit(Lit::Int(n)))
            }
            &Tok::Float(f) => {
                self.bump();
                mk(ExprKind::Lit(Lit::Float(f)))
            }
            Tok::Str(s) => {
                let text = s.clone();
                self.bump();
                mk(ExprKind::Lit(Lit::Str(text)))
            }
            Tok::StrName(s) => {
                let text = s.clone();
                self.bump();
                mk(ExprKind::Lit(Lit::StrName(text)))
            }
            Tok::NodePath(s) => {
                let text = s.clone();
                self.bump();
                mk(ExprKind::Lit(Lit::NodePath(text)))
            }
            Tok::Ident(s) => {
                let text = s.clone();
                self.bump();
                mk(ExprKind::Ident(text))
            }
            &Tok::Kw(k) => match k {
                Kw::True | Kw::False => {
                    self.bump();
                    mk(ExprKind::Lit(Lit::Bool(k == Kw::True)))
                }
                Kw::Null => {
                    self.bump();
                    mk(ExprKind::Lit(Lit::Null))
                }
                Kw::SelfKw => {
                    self.bump();
                    mk(ExprKind::SelfRef)
                }
                Kw::Match | Kw::When => {
                    self.bump();
                    mk(ExprKind::Ident(k.name().into()))
                }
                Kw::Not => {
                    self.bump();
                    let e = self.operand(Prec::LogicNot, "not")?;
                    mk(ExprKind::Unary(UnOp::Not, Box::new(e)))
                }
                Kw::Await => {
                    self.bump();
                    self.check_error()?;
                    if self.is_eol() {
                        return err("Expected signal or coroutine after \"await\".", self.line());
                    }
                    let e = self.expr_prec(Prec::Await)?;
                    mk(ExprKind::Await(Box::new(e)))
                }
                Kw::Preload => {
                    self.bump();
                    self.expect_p(P::LParen, "Expected \"(\" after \"preload\".")?;
                    self.nl_depth += 1;
                    let e = self.expr_after("Expected resource path after \"(\".");
                    self.eat_p(P::Comma);
                    self.nl_depth -= 1;
                    let e = e?;
                    self.expect_p(P::RParen, "Expected \")\" after preload path.")?;
                    mk(ExprKind::Preload(Box::new(e)))
                }
                Kw::Func => {
                    self.inline_lambda += 1;
                    let f = self.func(true);
                    self.inline_lambda -= 1;
                    let f = f?;
                    mk(ExprKind::Lambda(Rc::new(f)))
                }
                Kw::Super => {
                    self.bump();
                    if self.eat_p(P::Period) {
                        let name: Rc<str> = match self.tok() {
                            Tok::Ident(s) => s.clone(),
                            &Tok::Kw(k) => k.name().into(),
                            _ => return err("Expected function name after \".\".", self.line()),
                        };
                        self.bump();
                        if self.is_p(P::LParen) && !self.is_eol() {
                            self.bump();
                            let args = self.call_args()?;
                            mk(ExprKind::Super { name: Some(name), args: Some(args) })
                        } else {
                            mk(ExprKind::Super { name: Some(name), args: None })
                        }
                    } else if self.is_p(P::LParen) {
                        self.bump();
                        let args = self.call_args()?;
                        mk(ExprKind::Super { name: None, args: Some(args) })
                    } else {
                        return err("Expected \".\" or \"(\" after \"super\".", self.line());
                    }
                }
                Kw::Yield => return err("\"yield\" was removed in Godot 4. Use \"await\" instead.", line),
                _ => return err(format!("Expected expression, found {} instead.", self.found()), line),
            },
            &Tok::P(p) => match p {
                P::LParen => {
                    self.bump();
                    self.nl_depth += 1;
                    let e = self.expr();
                    self.nl_depth -= 1;
                    let e = e?;
                    self.check_error()?;
                    if !self.eat_p(P::RParen) {
                        return err("Expected closing \")\" after grouping expression.", self.line());
                    }
                    e
                }
                P::LBracket => {
                    self.bump();
                    self.nl_depth += 1;
                    let mut items = Vec::new();
                    let r = (|| {
                        while !self.is_p(P::RBracket) {
                            self.check_error()?;
                            if self.is_p(P::Comma) || matches!(self.tok(), Tok::Eof) {
                                return err("Expected expression as array element.", self.line());
                            }
                            let item = self.expr()?;
                            push_node(&mut items, item, self.is_p(P::RBracket));
                            if !self.eat_p(P::Comma) {
                                break;
                            }
                        }
                        Ok(())
                    })();
                    self.nl_depth -= 1;
                    r?;
                    self.check_error()?;
                    if !self.eat_p(P::RBracket) {
                        return err("Expected closing \"]\" after array elements.", self.line());
                    }
                    mk(ExprKind::Array(items))
                }
                P::LBrace => {
                    self.bump();
                    self.nl_depth += 1;
                    let r = self.dict_items();
                    self.nl_depth -= 1;
                    let items = r?;
                    self.check_error()?;
                    if !self.eat_p(P::RBrace) {
                        return err("Expected closing \"}\" after dictionary elements.", self.line());
                    }
                    mk(ExprKind::Dict(items))
                }
                P::Minus | P::Plus | P::Tilde | P::Bang => {
                    self.bump();
                    let (op, prec) = match p {
                        P::Minus => (UnOp::Neg, Prec::Sign),
                        P::Plus => (UnOp::Pos, Prec::Sign),
                        P::Tilde => (UnOp::BitNot, Prec::BitNot),
                        _ => (UnOp::Not, Prec::LogicNot),
                    };
                    let e = self.operand(prec, p.text())?;
                    mk(ExprKind::Unary(op, Box::new(e)))
                }
                P::Dollar | P::Percent => {
                    self.bump();
                    let unique = p == P::Percent;
                    let path = self.node_path(if unique { "%" } else { "$" })?;
                    mk(ExprKind::GetNode { path, unique })
                }
                P::Question => {
                    return err(
                        "Unexpected \"?\" in source. If you want a ternary operator, use \"truthy_value if true_condition else falsy_value\".",
                        line,
                    )
                }
                _ => return err(format!("Expected expression, found {} instead.", self.found()), line),
            },
            Tok::Eof => return err("Expected expression, found end of file instead.", line),
            Tok::Error(m) => return err(m.clone(), line),
            other => return err(format!("Expected expression, found {} instead.", other.describe()), line),
        })
    }

    fn node_path(&mut self, sigil: &str) -> PResult<Rc<str>> {
        let seg = |s: &mut Self, after: &str| -> PResult<Rc<str>> {
            if s.t().line_start && s.nl_depth == 0 {
                return err(format!("Expected node path as string or identifier after \"{after}\"."), s.line());
            }
            let name = match s.tok() {
                Tok::Ident(x) | Tok::Str(x) => x.clone(),
                Tok::Kw(k) => k.name().into(),
                Tok::P(P::Percent) if after == "$" || after == "/" => {
                    s.bump();
                    let (Tok::Ident(rest) | Tok::Str(rest)) = s.tok() else {
                        return err("Expected node path as string or identifier after \"%\".", s.line());
                    };
                    format!("%{rest}").into()
                }
                _ => return err(format!("Expected node path as string or identifier after \"{after}\"."), s.line()),
            };
            s.bump();
            Ok(name)
        };
        let first = seg(self, sigil)?;
        if first.contains('/') || !self.is_p(P::Slash) || self.t().line_start {
            return Ok(first);
        }
        let mut path = first.to_string();
        while self.is_p(P::Slash) && !self.t().line_start {
            self.bump();
            path.push('/');
            path.push_str(&seg(self, "/")?);
        }
        Ok(path.into())
    }

    fn dict_items(&mut self) -> PResult<Vec<(Expr, Expr)>> {
        let mut items: Vec<(Expr, Expr)> = Vec::new();
        while !self.is_p(P::RBrace) {
            self.check_error()?;
            if self.is_p(P::Comma) || matches!(self.tok(), Tok::Eof) {
                return err("Expected expression as dictionary key.", self.line());
            }
            // Lua style: `name = value`.
            if let (Tok::Ident(n) | Tok::Str(n), Tok::P(P::Eq)) = (self.tok(), self.peek_tok(1)) {
                let name = n.clone();
                let (line, col) = (self.line(), self.t().col);
                self.bump();
                self.bump();
                let v = self.expr_after("Expected expression as dictionary value.")?;
                items.push((Expr::new(ExprKind::Lit(Lit::StrName(name)), line, col), v));
            } else {
                let k = self.expr()?;
                self.check_error()?;
                if self.eat_p(P::Colon) {
                    self.check_error()?;
                    if self.is_p(P::Comma) || self.is_p(P::RBrace) {
                        return err("Expected expression as dictionary value.", self.line());
                    }
                    let v = self.expr()?;
                    items.push((k, v));
                } else if self.is_p(P::Eq) {
                    return err("Expected identifier as Lua-style dictionary key (e.g: \"{ key = value }\").", self.line());
                } else {
                    return err("Expected \":\" or \"=\" after dictionary key.", self.line());
                }
            }
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        Ok(items)
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn has_bind(p: &Pattern) -> bool {
    let mut v = Vec::new();
    collect_binds(p, &mut v);
    !v.is_empty()
}

fn collect_binds(p: &Pattern, out: &mut Vec<(Rc<str>, u32)>) {
    match p {
        Pattern::Bind(n, l) => out.push((n.clone(), *l)),
        Pattern::Array(items, _) => items.iter().for_each(|x| collect_binds(x, out)),
        Pattern::Dict(items, _) => items.iter().filter_map(|(_, v)| v.as_ref()).for_each(|x| collect_binds(x, out)),
        _ => {}
    }
}

fn check_ctor_returns(body: &[Stmt]) -> PResult<()> {
    for s in body {
        match &s.kind {
            StmtKind::Return(Some(_)) => return err("Constructor cannot return a value.", s.line),
            StmtKind::If { then, elifs, other, .. } => {
                check_ctor_returns(then)?;
                for (_, b) in elifs {
                    check_ctor_returns(b)?;
                }
                if let Some(o) = other {
                    check_ctor_returns(o)?;
                }
            }
            StmtKind::While { body, .. } | StmtKind::For { body, .. } => check_ctor_returns(body)?,
            StmtKind::Match { branches, .. } => {
                for b in branches {
                    check_ctor_returns(&b.body)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignment_statements_keep_operands_positions_and_precedence() {
        let src = "func amend(thing, i, rhs):\n\tthing.parts[i] += rhs * 2\n\tthing = rhs if i else 0\n";
        let parsed = parse(src).unwrap();
        let Member::Func(f) = &parsed.class.members[0] else { panic!() };
        let StmtKind::Assign { target, op, value } = &f.body[0].kind else { panic!() };
        assert_eq!((*op, f.body[0].line), (Some(BinOp::Add), 2));
        assert_eq!((target.line, target.col, value.line, value.col), (2, 2, 2, 20));
        let ExprKind::Index { e, idx } = &target.kind else { panic!() };
        assert!(matches!(&e.kind, ExprKind::Attr { name, .. } if &**name == "parts"));
        assert!(matches!(&idx.kind, ExprKind::Ident(name) if &**name == "i"));
        assert!(matches!(value.kind, ExprKind::Binary(BinOp::Mul, ..)));
        let StmtKind::Assign { op: None, value, .. } = &f.body[1].kind else { panic!() };
        assert!(matches!(value.kind, ExprKind::Ternary { .. }));
    }

    #[test]
    fn assignment_errors_stay_at_the_first_invalid_operator() {
        for text in ["a = b = c", "f(a += 1)", "(a = x)", "return a = 0", "a + b = c"] {
            let e = parse(&format!("func f():\n\t{text}\n")).err().unwrap();
            assert_eq!(e.line, 2, "{text}");
            assert_eq!(e.msg, "Assignment is not allowed inside an expression.", "{text}");
        }
        let e = parse("func f():\n\ta <<= ;").err().unwrap();
        assert_eq!((e.line, e.msg.as_str()), (2, "Expected an expression after \"<<=\"."));
        let e = parse("func f():\n\ta =\n\treturn 1").err().unwrap();
        assert_eq!((e.line, e.msg.as_str()), (3, "Expected an expression after \"=\"."));
    }

    #[test]
    fn single_statement_suites_keep_indented_and_inline_boundaries() {
        let src = "func f():\n\tif true:\n\t\treturn 1\n\telse: return 2\nfunc g(): first(); second()\nfunc h(): pass\n";
        let parsed = parse(src).unwrap();
        let [Member::Func(f), Member::Func(g), Member::Func(h)] = parsed.class.members.as_slice() else { panic!() };
        let StmtKind::If { then, other: Some(other), .. } = &f.body[0].kind else { panic!() };
        for body in [&f.body, then, other, &h.body] {
            assert_eq!((body.len(), body.capacity()), (1, 1));
        }
        assert_eq!((f.body[0].line, then[0].line, other[0].line), (2, 3, 4));
        assert_eq!(g.body.len(), 2);
        assert!(g.body.iter().all(|s| s.line == 5));
        assert_eq!(h.body[0].line, 6);
    }

    #[test]
    fn member_conflicts_report_the_prior_kind_in_the_current_class() {
        let e = parse("class Nested:\n\tfunc same(): pass\nvar same\nfunc same(): pass").err().unwrap();
        assert_eq!(e.line, 4);
        assert_eq!(e.msg, "Function \"same\" has the same name as a previously declared variable.");
    }

    #[test]
    fn single_parameters_keep_nested_types_and_an_optional_trailing_comma() {
        let src = "@export_group(\"Geometry\")\nsignal moved(points: Array[Vector2,])\n";
        let parsed = parse(src).unwrap();
        let Member::Signal(signal) = &parsed.class.members[0] else { panic!() };
        assert_eq!(parsed.class.annotations[0].args.capacity(), 1);
        assert_eq!(signal.params.capacity(), 1);
        let ty = signal.params[0].ty.as_ref().unwrap();
        assert_eq!((ty.params.capacity(), ty.line), (1, 2));
        assert_eq!(ty.name(), "Array[Vector2]");
    }
}
