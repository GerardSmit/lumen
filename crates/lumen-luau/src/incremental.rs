//! Top-level Lua and Luau function declarations for an editable document.
//!
//! The normal parser records token boundaries, including the closing `end`.
//! Each function retains its lexical context so a later edit needs only the
//! tokens of that declaration. Chunk-wide resolution falls back to a full parse.

use crate::ast::{FuncBody, LocalId, LocalInfo, Stat};
use crate::lexer::{Tok, Token};
use crate::parser::{self, SyntaxError};
use core::ops::Range;
use lumen_common::incremental::{Language, Unit};
use std::rc::Rc;

/// A document in either dialect.
pub type Document = lumen_common::incremental::Document<Luau>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Luau {
    Luau,
    Lua,
}

/// A parsed declaration. The original tree stays private since an earlier
/// edit can shift its absolute lines and change chunk compiler state.
#[derive(Clone)]
pub struct Function {
    body: Rc<FuncBody>,
    header: Rc<[u8]>,
    before: usize,
    scope: Option<Rc<Scope>>,
}

impl Function {
    /// Parameter names in source order, including a method's implicit `self`.
    pub fn parameters(&self) -> impl Iterator<Item = &str> {
        self.body.params.iter().map(move |&id| self.body.locals[id as usize].name.as_ref())
    }

    /// The enclosing variables used by this function or its nested functions.
    pub fn captures(&self) -> impl Iterator<Item = &str> {
        self.body.upvals.iter().map(|(name, _)| name.as_ref())
    }

    /// Whether the function accepts a trailing `...`.
    pub fn is_variadic(&self) -> bool {
        self.body.vararg
    }
}

pub(crate) struct Binding {
    pub name: Rc<str>,
    pub constant: bool,
    pub visible: bool,
}

/// A single table shared by every declaration. Only bindings before the
/// declaration can be referenced. A local function introduces itself.
pub(crate) struct Scope {
    pub native: bool,
    lua: bool,
    pub bindings: Vec<Binding>,
}

#[derive(Default)]
pub(crate) struct Index {
    pub visible: Vec<LocalId>,
    items: Vec<(Range<usize>, String, Function)>,
}

impl Index {
    pub(crate) fn scope(
        &mut self,
        native: bool,
        lua: bool,
        locals: &[LocalInfo],
        previous: Option<&Rc<Scope>>,
    ) {
        let scope = previous.cloned().unwrap_or_else(|| {
            let mut bindings: Vec<_> = locals
                .iter()
                .map(|local| Binding { name: local.name.clone(), constant: local.constant, visible: false })
                .collect();
            for &id in &self.visible {
                bindings[id as usize].visible = true;
            }
            Rc::new(Scope { native, lua, bindings })
        });
        for (_, _, function) in &mut self.items {
            function.scope = Some(scope.clone());
        }
    }

    pub(crate) fn record(&mut self, src: &[u8], tokens: &[Token], s: &Stat, before: usize, after: usize) {
        let body = match s {
            Stat::Function { func, .. } if after == before => func,
            Stat::LocalFunction { id, func } if *id as usize == before && after == before + 1 => func,
            _ => return,
        };
        let (Some(first), Some(last)) = (tokens.first(), tokens.last()) else { return };
        if !matches!(last.tok, Tok::End) {
            return;
        }
        // Keep the entire declaration prefix through the name, including
        // attributes and local/const/export. A method and a field differ.
        let Some(at) = tokens.iter().position(|t| matches!(t.tok, Tok::Function)) else { return };
        let mut name = String::new();
        let mut end = first.at;
        for t in &tokens[at + 1..] {
            match &t.tok {
                Tok::Name(n) => name.push_str(n),
                Tok::Dot => name.push('.'),
                Tok::Colon => name.push(':'),
                Tok::Lt | Tok::LParen => break,
                _ => return,
            }
            end = t.end;
        }
        if name.is_empty() {
            return;
        }
        self.items.push((
            first.at..last.end,
            name,
            Function { body: body.clone(), header: src[first.at..end].into(), before, scope: None },
        ));
    }
}

impl Language for Luau {
    type Tree = Function;
    type Error = SyntaxError;

    fn parse(&self, source: &str) -> Result<Vec<Unit<Function>>, SyntaxError> {
        let index = parser::indexed(source, *self == Self::Lua, None)?;
        Ok(index.items.into_iter().map(|(span, name, tree)| Unit::new(span, name, tree)).collect())
    }

    fn reparse(&self, source: &str, span: Range<usize>, previous: &Function) -> Option<Function> {
        let scope = previous.scope.as_ref()?;
        if scope.lua != (*self == Self::Lua) {
            return None;
        }
        let text = source.get(span)?;
        let mut index = parser::indexed(text, scope.lua, Some((scope, previous.before))).ok()?;
        let (covered, _, tree) = index.items.pop()?;
        // A token swallowed by a string/comment, an earlier closing `end`,
        // a second statement or a different declaration escapes this unit.
        if !index.items.is_empty()
            || covered != (0..text.len())
            || tree.header != previous.header
            || tree.before != previous.before
            || tree.scope.is_none()
        {
            return None;
        }
        Some(tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{TypeAnn, UpvalSource};

    fn same_as_full(doc: &Document, language: Luau) {
        let full = parser::parse_as(doc.text().as_bytes(), "", language == Luau::Lua);
        match full {
            Err(error) => {
                let found = doc.error().unwrap();
                assert_eq!((found.line, &found.msg), (error.line, &error.msg));
            }
            Ok(root) => {
                assert!(doc.error().is_none());
                let declarations: Vec<_> = root
                    .body
                    .stats
                    .iter()
                    .filter_map(|s| match s {
                        Stat::Function { func, .. } | Stat::LocalFunction { func, .. } => Some(func),
                        _ => None,
                    })
                    .collect();
                assert_eq!(doc.units().len(), declarations.len());
                for (unit, full) in doc.units().iter().zip(declarations) {
                    let parsed = &unit.tree().body;
                    assert_eq!(parsed.name, full.name);
                    assert_eq!(parsed.attrs, full.attrs);
                    assert_eq!(parsed.param_types, full.param_types);
                    assert_eq!(parsed.upvals, full.upvals);
                    assert_eq!(parsed.body.stats.len(), full.body.stats.len());
                }
            }
        }
    }

    #[test]
    fn local_recursion_and_methods_keep_lexical_slots_across_shifts() {
        let src = "--!native\r\n-- λ\r\nlocal base = 7\r\ndo local gone = 9 end\r\n\
                   local function f(k) return f(k) + base end\r\n\
                   function mod:use(x) return f(x) end";
        for language in [Luau::Luau, Luau::Lua] {
            let mut doc = Document::new(language, src);
            same_as_full(&doc, language);
            let sibling = doc.units()[1].clone();
            assert_eq!(sibling.name(), "mod:use");
            assert_eq!(sibling.tree().parameters().collect::<Vec<_>>(), ["self", "x"]);
            let old = "return f(k) + base";
            let at = src.find(old).unwrap();
            let text = "local function inner() return k + base end\nreturn f(inner())";
            let change = doc.edit(at..at + old.len(), text).unwrap();
            assert_eq!(change.reused, 1);
            assert_eq!(change.reparsed_bytes, doc.units()[0].span().len());
            assert!(sibling.same_tree(&doc.units()[1]));
            assert_eq!(doc.units()[1].span().start, sibling.span().start + text.len() - old.len());
            assert_eq!(&doc.text()[doc.units()[1].span()], "function mod:use(x) return f(x) end");
            same_as_full(&doc, language);

            let first = doc.units()[0].clone();
            let at = doc.text().rfind("f(x)").unwrap();
            let change = doc.edit(at..at + 4, "f(x) + base + gone").unwrap();
            assert_eq!(change.reused, 1);
            assert!(first.same_tree(&doc.units()[0]));
            let method = doc.units()[1].tree();
            assert_eq!(method.captures().collect::<Vec<_>>(), ["f", "base"]);
            assert_eq!(method.body.upvals[0].1, UpvalSource::Local(2));
            same_as_full(&doc, language);
        }
    }

    #[test]
    fn syntax_errors_use_document_lines_and_repairs_reuse_the_sibling() {
        let src = "function a() return 3 end\n\nfunction b(x) return x + 1 end";
        let mut doc = Document::new(Luau::Luau, src);
        let first = doc.units()[0].clone();
        let at = src.rfind('1').unwrap();
        doc.edit(at..at + 1, "(").unwrap();
        assert!(doc.error().is_some());
        same_as_full(&doc, Luau::Luau);
        let change = doc.edit(at..at + 1, "123").unwrap();
        assert_eq!(change.reused, 1);
        assert!(first.same_tree(&doc.units()[0]));
        same_as_full(&doc, Luau::Luau);

        let src = "const limit = 8\nfunction read() return limit end\nfunction g() end";
        let mut doc = Document::new(Luau::Luau, src);
        let at = src.find("return").unwrap();
        doc.edit(at..at, "limit = 2; ").unwrap();
        assert!(doc.error().is_some());
        same_as_full(&doc, Luau::Luau);
    }

    #[test]
    fn a_changed_declaration_or_an_escaped_end_needs_the_chunk() {
        let src = "function f() return 1 end\n--]]\nfunction sibling() end";
        for (old, new) in
            [("f()", "renamed()"), ("1", "1 end function extra() return 2"), ("1", "1 end --[[")]
        {
            let mut doc = Document::new(Luau::Luau, src);
            let at = src.find(old).unwrap();
            let change = doc.edit(at..at + old.len(), new).unwrap();
            assert_eq!(change.reused, 0);
            same_as_full(&doc, Luau::Luau);
        }
    }

    #[test]
    fn edits_that_change_chunk_wide_resolution_fall_back() {
        let src = "function f() return 1 end\nfunction typed(x: T) return x end";
        for text in ["type T = number; ", "setfenv(1, {}); ", "goto here; ::here:: "] {
            let mut doc = Document::new(Luau::Luau, src);
            let at = src.find("return").unwrap();
            let change = doc.edit(at..at, text).unwrap();
            assert_eq!(change.reused, 0);
            same_as_full(&doc, Luau::Luau);
            if text.starts_with("type") {
                assert_eq!(doc.units()[1].tree().body.param_types, [TypeAnn::Number]);
            }
        }
        let src = "function f() return 1 end\nfunction sibling() return shared end";
        let mut doc = Document::new(Luau::Lua, src);
        let at = src.find("return").unwrap();
        assert_eq!(doc.edit(at..at, "_ENV = {}; ").unwrap().reused, 0);
        same_as_full(&doc, Luau::Lua);
        assert_eq!(doc.units()[1].tree().captures().collect::<Vec<_>>(), ["_ENV"]);
    }
}
