//! Incremental syntax for top-level GDScript functions. The ordinary
//! class parser finds declaration boundaries and checks duplicate names.
//! An edit must preserve the function's identity and lexer context.

use core::ops::Range;
use lumen_common::incremental::{Language, Lines, Unit};
use std::rc::Rc;

use crate::ast::Func;
use crate::lexer::{indexed_tokens, ParserToken, Shared as Tok};
use crate::parser::{declarations, ParseError};

pub struct GdScript;
pub type Document = lumen_common::incremental::Document<GdScript>;

/// Positions are relative to the unit, so moving a sibling never exposes
/// an outdated file position. The parsed tree itself is immutable.
#[derive(Clone)]
pub struct Function {
    syntax: Rc<Func>,
    first_line: u32,
    indent_char: Option<u8>,
}

impl Function {
    pub fn is_static(&self) -> bool {
        self.syntax.is_static
    }

    pub fn parameters(&self) -> impl Iterator<Item = &str> {
        self.syntax.params.iter().chain(&self.syntax.rest).map(|p| p.name.as_ref())
    }

    /// Zero-based line of each direct body statement within this unit.
    pub fn statement_lines(&self) -> impl Iterator<Item = u32> + '_ {
        self.syntax.body.iter().map(|s| s.line - self.first_line)
    }
}

pub(crate) struct Declaration {
    syntax: Rc<Func>,
    first_line: u32,
    next_line: Option<u32>,
}

pub(crate) fn record(
    decls: &mut Vec<Declaration>,
    tokens: &[ParserToken],
    next: &ParserToken,
    syntax: &Rc<Func>,
) {
    // Annotations can open, close or inherit file-wide warning regions.
    // Keep them in the complete parse. A triple-quoted string's token
    // starts on its opening line, so use the next token as the boundary.
    let first = &tokens[0];
    let boundary = |t: &ParserToken| t.line_start && t.indent == 0 && t.col == 1;
    // end_stmt can consume a semicolon even across a newline. If an
    // edit removes the previous semicolon it can pull in the next line.
    if boundary(first)
        && boundary(next)
        && !matches!(next.tok, Tok::P(_))
        && syntax.annotations.is_empty()
        && !tokens.iter().any(|t| matches!(t.tok, Tok::Annotation(_)))
    {
        decls.push(Declaration {
            syntax: syntax.clone(),
            first_line: first.line,
            next_line: (!matches!(next.tok, Tok::Eof)).then_some(next.line),
        });
    }
}

impl Language for GdScript {
    type Tree = Function;
    type Error = ParseError;

    fn parse(&self, source: &str) -> Result<Vec<Unit<Function>>, ParseError> {
        let (tokens, indent_char, closed) = indexed_tokens(source);
        let eof_line = tokens.last().unwrap().line;
        let decls = declarations(tokens)?;
        let mut units = Vec::new();
        let lines = Lines::new(source);
        // Lone CRs inside strings and comments can be literal characters
        // to the lexer. Do not index using different physical line counts.
        if !closed || lines.offset(eof_line as usize + 1, 0).is_some() {
            return Ok(units);
        }
        for Declaration { syntax, first_line, next_line } in decls {
            let Some(from) = lines.offset(first_line as usize, 0) else { continue };
            let end = match next_line {
                Some(n) => {
                    let Some(at) = lines.offset(n as usize, 0) else { continue };
                    at
                }
                None => source.len(),
            };
            let name = syntax.name.as_deref().unwrap().to_owned();
            units.push(Unit::new(from..end, name, Function { syntax, first_line, indent_char }));
        }
        Ok(units)
    }

    fn reparse(&self, source: &str, span: Range<usize>, previous: &Function) -> Option<Function> {
        let text = source.get(span.clone())?;
        // A trailing comment can run across a lone CR. Require a real LF
        // at a cut, and a balanced, noncontinued end from indexed_tokens.
        if span.end < source.len() && !text.ends_with('\n') {
            return None;
        }
        let units = self.parse(text).ok()?;
        let [unit] = units.as_slice() else { return None };
        let tree = unit.tree();
        if unit.span() != (0..text.len())
            || tree.syntax.name != previous.syntax.name
            || tree.is_static() != previous.is_static()
        {
            return None;
        }
        // The indentation character is shared by the entire script. Even
        // edits removing a block must keep the original style as the guard.
        if tree.indent_char.is_some() && tree.indent_char != previous.indent_char {
            return None;
        }
        Some(Function { indent_char: previous.indent_char, ..tree.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::incremental::Scope;

    fn assert_full_error(doc: &Document) {
        let fresh = crate::parser::parse(doc.text()).err().unwrap();
        let err = doc.error().unwrap();
        assert_eq!((err.line, &err.msg), (fresh.line, &fresh.msg));
    }

    #[test]
    fn changes_reuse_the_original_sibling_across_line_shifts() {
        let src = "extends Node\r\n# λ\r\nstatic func f(x):\r\n\treturn x\r\nfunc g():\r\n\treturn 2\r\n";
        let mut doc = Document::new(GdScript, src);
        let old = doc.units().to_vec();
        assert_eq!(old.len(), 2);
        let at = src.find("return x").unwrap();
        let insert = "x += 1\r\n\t";
        let change = doc.edit(at..at, insert).unwrap();
        assert_eq!(change.scope, Scope::Unit(0));
        assert_eq!(change.reused, 1);
        assert_eq!(change.reparsed_bytes, doc.units()[0].span().len());
        assert!(!doc.units()[0].same_tree(&old[0]));
        assert!(doc.units()[1].same_tree(&old[1]));
        assert_eq!(doc.units()[1].span().start, old[1].span().start + insert.len());
        let f = doc.units()[0].tree();
        assert!(f.is_static());
        assert_eq!(f.parameters().collect::<Vec<_>>(), ["x"]);
        assert_eq!(f.statement_lines().collect::<Vec<_>>(), [1, 2]);
        let full = GdScript.parse(doc.text()).unwrap();
        for (now, fresh) in doc.units().iter().zip(&full) {
            assert_eq!(now.span(), fresh.span());
            assert!(now.tree().statement_lines().eq(fresh.tree().statement_lines()));
        }
    }

    #[test]
    fn multiline_literal_recovery_and_lexical_boundaries() {
        let src = "func f():\n    return \"\"\"a\nfunc fake(): pass\nb\"\"\"\nfunc g(): pass\n";
        let mut doc = Document::new(GdScript, src);
        let sibling = doc.units()[1].clone();
        assert_eq!(sibling.name(), "g");
        let close = src.find("b\"\"\"").unwrap() + 1;
        doc.edit(close..close + 3, "").unwrap();
        assert_full_error(&doc);
        assert!(doc.units().is_empty());
        assert_eq!(doc.edit(close..close, "\"\"\"").unwrap().scope, Scope::Unit(0));
        assert!(doc.units()[1].same_tree(&sibling));
        let end = doc.units()[0].span().end - 1;
        assert_eq!(doc.edit(end..end, " \\").unwrap().scope, Scope::File);
        assert_full_error(&doc);
    }

    #[test]
    fn a_semicolon_on_the_next_line_is_not_a_fence() {
        let src = "func f(): pass;\n;var y = 1\nfunc g(): pass\n";
        let mut doc = Document::new(GdScript, src);
        assert!(doc.error().is_none());
        assert_eq!(doc.units().iter().map(Unit::name).collect::<Vec<_>>(), ["g"]);
        let at = src.find(';').unwrap();
        assert_eq!(doc.edit(at..at + 1, "").unwrap().scope, Scope::File);
        let fresh = GdScript.parse(doc.text()).unwrap();
        assert_eq!(doc.units()[0].span(), fresh[0].span());
        assert_eq!(doc.units()[0].tree().statement_lines().collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn file_indentation_member_names_and_annotations_are_rechecked() {
        let src = "func f():\n    pass\nfunc g():\n    pass\n";
        let mut doc = Document::new(GdScript, src);
        let indent = src.find("    ").unwrap();
        assert_eq!(doc.edit(indent..indent + 4, "\t").unwrap().scope, Scope::File);
        assert_full_error(&doc);
        let mut doc = Document::new(GdScript, src);
        assert_eq!(doc.edit(5..6, "g").unwrap().scope, Scope::File);
        assert_full_error(&doc);
        let mut doc = Document::new(GdScript, src);
        let at = src.find("pass").unwrap();
        let warning = "@warning_ignore_start(\"unused_variable\")\n    ";
        assert_eq!(doc.edit(at..at, warning).unwrap().scope, Scope::File);
        assert!(doc.error().is_none());
        assert_eq!(doc.units().len(), 1);
        assert_eq!(doc.units()[0].name(), "g");
    }
}
