//! Incremental syntax for top-level Python functions and direct methods
//! of top-level classes. A unit starts on the line of its first decorator
//! or declaration and includes trivia before the next statement. The
//! normal lexer handles indentation, continuations and string literals.

use core::ops::Range;
use lumen_common::incremental::{Language, Lines, Unit};

use crate::ast::{FunctionDef, Pos, StmtKind};
use crate::lexer::{self, Tok};
use crate::parser::{Parser, SyntaxError};

pub struct Python;
pub type Document = lumen_common::incremental::Document<Python>;

/// A parsed declaration. Keep absolute parser coordinates private, since
/// inserting a line in a preceding function can move this unit intact.
pub struct Function {
    syntax: Box<FunctionDef>,
    first_line: u32,
    indent: Box<str>,
}

impl Function {
    pub fn is_method(&self) -> bool {
        !self.indent.is_empty()
    }

    pub fn is_async(&self) -> bool {
        self.syntax.is_async
    }

    pub fn parameters(&self) -> impl Iterator<Item = &str> {
        let args = &self.syntax.args;
        args.posonlyargs
            .iter()
            .chain(&args.args)
            .chain(&args.vararg)
            .chain(&args.kwonlyargs)
            .chain(&args.kwarg)
            .map(|p| p.arg.as_ref())
    }

    /// Zero-based line and character column of each direct body statement
    /// relative to the beginning of the unit.
    pub fn statements(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.syntax.body.iter().map(|s| (s.pos.line - self.first_line, s.pos.col))
    }
}

impl Language for Python {
    type Tree = Function;
    type Error = SyntaxError;

    fn context(&self) -> u64 {
        crate::limits::literal_digit_limit() as u64
    }

    fn parse(&self, source: &str) -> Result<Vec<Unit<Function>>, SyntaxError> {
        let mut parser = Parser::new(lexer::tokenize(source)?, 0);
        // Only the file lexer strips a leading BOM. Locate the units in
        // the original UTF-8 bytes, including CRLF and lone CR line ends.
        let text = source.strip_prefix('\u{feff}').unwrap_or(source);
        let bom = source.len() - text.len();
        let lines = Lines::new(text);
        let start = |line: u32| lines.offset(line as usize, 0).map(|at| at + bom);
        let mut units = Vec::new();
        let mut out = Vec::new();
        parser.methods = Some(Vec::new());
        loop {
            out.clear();
            parser.methods.as_mut().unwrap().clear();
            let Some((first, next)) = parser.next_statement(&mut out)? else { break };
            let first_line = first.line;
            let top = first.col == 0;
            let end = if matches!(next.tok, Tok::EndMarker) {
                Some(source.len())
            } else if next.col == 0 {
                start(next.line)
            } else {
                None
            };
            let Some(end) = end else { continue };
            if !top || out.len() != 1 {
                continue;
            }
            match out.pop().unwrap().kind {
                StmtKind::FunctionDef(syntax) => {
                    let Some(from) = start(first_line) else { continue };
                    let tree = Function { syntax, first_line, indent: "".into() };
                    units.push(Unit::new(from..end, tree.syntax.name.to_string(), tree));
                }
                StmtKind::ClassDef(class) => {
                    let methods = parser.methods.as_ref().unwrap();
                    let Some(level) = methods.first().map(|m| m.indent) else { continue };
                    let Some(at) = start(level.line) else { continue };
                    let Some(indent) = source.get(at..at + level.col as usize) else { continue };
                    // Compare the physical prefixes, including tabs. A line
                    // following a backslash can have a different apparent
                    // indentation from the one the lexer actually entered.
                    if indent.is_empty() || !indent.bytes().all(|b| matches!(b, b' ' | b'\t')) {
                        continue;
                    }
                    let boundary = |pos: Pos| {
                        let at = start(pos.line)?;
                        (pos.col == level.col && source[at..].starts_with(indent)).then_some(at)
                    };
                    let members = class.body.into_iter().filter_map(|s| match s.kind {
                        StmtKind::FunctionDef(f) => Some(f),
                        _ => None,
                    });
                    for (syntax, bounds) in members.zip(methods) {
                        let Some(from) = boundary(bounds.first) else { continue };
                        let Some(to) = bounds.next.map_or(Some(end), boundary) else { continue };
                        let tree = Function { syntax, first_line: bounds.first.line, indent: indent.into() };
                        units.push(Unit::new(from..to, tree.syntax.name.to_string(), tree));
                    }
                }
                _ => {}
            }
        }
        Ok(units)
    }

    fn reparse(&self, source: &str, span: Range<usize>, previous: &Function) -> Option<Function> {
        let text = source.get(span.clone())?;
        // Preserve the enclosing indentation. A newline before the next
        // verified prefix makes EOF dedents equivalent to the real ones.
        // An open bracket, string or final backslash continuation fails
        // normal tokenization, so none can consume the following statement.
        if span.end < source.len() && !text.ends_with(['\r', '\n']) {
            return None;
        }
        if !text.starts_with(previous.indent.as_ref()) {
            return None;
        }
        let mut parser = Parser::new(lexer::tokenize(text).ok()?, 0);
        let syntax = parser.isolated_function(previous.indent.len())?;
        if syntax.name != previous.syntax.name || syntax.is_async != previous.syntax.is_async {
            return None;
        }
        Some(Function { syntax, first_line: 1, indent: previous.indent.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::incremental::Scope;

    #[test]
    fn decorated_function_changes_move_siblings_without_rebuilding_them() {
        let src = "\u{feff}x = 'λ'\r\n@dec\r\nasync def f(x):\r\n\treturn f'{x}'\r\ndef g(y): return y\r";
        let mut doc = Document::new(Python, src);
        let old = doc.units().to_vec();
        assert_eq!(old.len(), 2);
        assert!(src[old[0].span()].starts_with("@dec"));
        let at = src.find("return").unwrap();
        let insert = "x += 1\r\n\t";
        let change = doc.edit(at..at, insert).unwrap();
        assert_eq!(change.scope, Scope::Unit(0));
        assert_eq!(change.reused, 1);
        assert_eq!(change.reparsed_bytes, doc.units()[0].span().len());
        assert!(!doc.units()[0].same_tree(&old[0]));
        assert!(doc.units()[1].same_tree(&old[1]));
        assert_eq!(doc.units()[1].span().start, old[1].span().start + insert.len());
        let f = doc.units()[0].tree();
        assert!(f.is_async());
        assert_eq!(f.parameters().collect::<Vec<_>>(), ["x"]);
        assert_eq!(f.statements().collect::<Vec<_>>(), [(2, 1), (3, 1)]);
        let full = Python.parse(doc.text()).unwrap();
        for (now, fresh) in doc.units().iter().zip(&full) {
            assert_eq!(now.span(), fresh.span());
            assert!(now.tree().statements().eq(fresh.tree().statements()));
        }
    }

    #[test]
    fn class_methods_keep_their_decorators_indentation_and_siblings() {
        let src = "\u{feff}@register\r\nclass Café:\r\n\tlabel = 'λ'\r\n\t@wrap(\r\n\t\t1)\r\n\t@staticmethod\r\n\tasync def f(x):\r\n\t\treturn f'{x}'\r\n\tdef g(self): pass\r\ndef h(): pass\r";
        let mut doc = Document::new(Python, src);
        assert!(doc.error().is_none(), "{:?}", doc.error());
        assert_eq!(doc.units().iter().map(Unit::name).collect::<Vec<_>>(), ["f", "g", "h"]);
        let old = doc.units().to_vec();
        assert!(src[old[0].span()].starts_with("\t@wrap("));
        assert_eq!(&src[old[1].span()], "\tdef g(self): pass\r\n");
        assert!(old[1].tree().is_method());
        assert!(!old[2].tree().is_method());
        let at = src.find("return").unwrap();
        let insert = "def nested(): pass\r\n\t\t";
        let change = doc.edit(at..at, insert).unwrap();
        assert_eq!(change.scope, Scope::Unit(0));
        assert_eq!(change.reused, 2);
        let method = &doc.units()[0];
        assert_eq!(change.reparsed_bytes, method.span().len());
        assert!(method.tree().is_method() && method.tree().is_async());
        assert_eq!(method.tree().parameters().collect::<Vec<_>>(), ["x"]);
        assert_eq!(method.tree().statements().collect::<Vec<_>>(), [(4, 2), (5, 2)]);
        assert_eq!(method.tree().syntax.decorators.len(), 2);
        let fresh = Python.parse(doc.text()).unwrap();
        assert_eq!(fresh.len(), 3);
        for (i, unit) in doc.units().iter().enumerate() {
            assert_eq!(unit.same_tree(&old[i]), i != 0);
            assert_eq!(unit.span(), fresh[i].span());
            assert!(unit.tree().statements().eq(fresh[i].tree().statements()));
        }
        let at = doc.text().find("pass\r\ndef h").unwrap();
        assert_eq!(doc.edit(at..at + 4, "return 2").unwrap().scope, Scope::Unit(1));
    }

    #[test]
    fn class_boundaries_and_errors_get_whole_file_diagnostics() {
        let src = "class C:\n    def f(self):\n        return 7\n    def g(self): pass\n";
        let mut doc = Document::new(Python, src);
        let sibling = doc.units()[1].clone();
        let at = src.find('7').unwrap();
        for bad in ["(", "1 \\", "1\n    else: pass"] {
            assert_eq!(doc.edit(at..at + 1, bad).unwrap().scope, Scope::File);
            assert!(doc.error().is_some(), "{bad}");
            assert_eq!(doc.error(), crate::parse(doc.text(), "src.py").err().as_ref());
            assert_eq!(doc.edit(at..at + bad.len(), "7").unwrap().scope, Scope::Unit(0));
            assert!(doc.units()[1].same_tree(&sibling));
        }
        let added = "\n    def extra(self): pass";
        assert_eq!(doc.edit(at + 1..at + 1, added).unwrap().scope, Scope::File);
        assert_eq!(doc.units().iter().map(Unit::name).collect::<Vec<_>>(), ["f", "extra", "g"]);
        let mut doc = Document::new(Python, src);
        let at = src.find("    def f").unwrap() + 1;
        assert_eq!(doc.edit(at..at + 1, "\t").unwrap().scope, Scope::File);
        assert!(doc.error().is_some());
        assert_eq!(doc.error(), crate::parse(doc.text(), "src.py").err().as_ref());
    }

    #[test]
    fn only_direct_methods_with_a_known_indentation_are_reusable() {
        let src = "class C:\n    class Inner:\n        def hidden(): pass\n    if flag:\n        def conditional(): pass\n    def ok(): pass\n    value = 2\n";
        let doc = Document::new(Python, src);
        assert_eq!(doc.units().iter().map(Unit::name).collect::<Vec<_>>(), ["ok"]);
        assert_eq!(&src[doc.units()[0].span()], "    def ok(): pass\n");
        // A continuation bypasses the lexer's ordinary indentation check.
        let src = "class C:\r    def a(): pass\r\\\r  def b(): pass\r";
        let doc = Document::new(Python, src);
        assert!(doc.error().is_none(), "{:?}", doc.error());
        assert!(doc.units().is_empty());
    }

    #[test]
    fn broken_suite_uses_whole_file_diagnostics_and_can_recover_locally() {
        let src = "x = 0\ndef f():\n    return 7\ndef g(): pass\n";
        let mut doc = Document::new(Python, src);
        let sibling = doc.units()[1].clone();
        let at = src.find('7').unwrap();
        doc.edit(at..at + 1, "(").unwrap();
        assert!(doc.units().is_empty());
        assert_eq!(doc.error(), crate::parse(doc.text(), "src.py").err().as_ref());
        assert_eq!(doc.edit(at..at + 1, "123").unwrap().scope, Scope::Unit(0));
        assert!(doc.units()[1].same_tree(&sibling));
        let at = doc.text().find("123").unwrap();
        assert_eq!(doc.edit(at..at + 3, "1 \\").unwrap().scope, Scope::File);
        assert!(doc.error().is_some());
        assert_eq!(doc.error(), crate::parse(doc.text(), "src.py").err().as_ref());
    }

    #[test]
    fn declaration_boundaries_names_and_digit_limits_invalidate_reuse() {
        let src = "def f(): pass\ndef g(): pass\n";
        let mut doc = Document::new(Python, src);
        let at = src.find("pass").unwrap();
        assert_eq!(doc.edit(at..at + 4, "pass\ndef h(): pass").unwrap().scope, Scope::File);
        assert_eq!(doc.units().iter().map(Unit::name).collect::<Vec<_>>(), ["f", "h", "g"]);
        assert_eq!(doc.edit(4..5, "renamed").unwrap().scope, Scope::File);
        assert_eq!(doc.units()[0].name(), "renamed");

        let src = format!("def f(): pass\nx = {}\n", "1".repeat(650));
        let mut doc = Document::new(Python, src);
        assert!(doc.error().is_none());
        let changed = crate::limits::with_literal_digit_limit(640, || doc.edit(0..0, "").unwrap());
        assert_eq!(changed.scope, Scope::File);
        assert!(doc.error().is_some());
    }
}
