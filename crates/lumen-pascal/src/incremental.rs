//! Editor syntax for Pascal programs and units without external include files.

use crate::ast::{Decl, Pos, ProcBody, ProcDecl};
use crate::error::CompileError;
use crate::lexer::{Kw, Tok};
use crate::parser;
use lumen_common::incremental::{Language, Lines, Unit};
use std::ops::Range;

pub type Document = lumen_common::incremental::Document<Pascal>;

#[derive(Debug, Clone, Copy)]
pub struct Pascal;

/// A procedure or function implementation. Positions in the parser's AST
/// belong to the revision that built it. Only expose position-independent
/// information here, with the current source extent supplied by the unit.
pub struct Routine(ProcDecl);

impl Routine {
    pub fn is_function(&self) -> bool {
        self.0.sig.is_function
    }
    pub fn parameter_count(&self) -> usize {
        self.0.sig.params.len()
    }
    pub fn statement_count(&self) -> usize {
        match &self.0.body {
            ProcBody::Block { body, .. } => body.len(),
            _ => 0,
        }
    }
}

impl Language for Pascal {
    type Tree = Routine;
    type Error = CompileError;

    fn parse(&self, source: &str) -> Result<Vec<Unit<Routine>>, CompileError> {
        Ok(routines(source)?
            .into_iter()
            .map(|(range, tree)| Unit::new(range, tree.0.name.name.to_string(), tree))
            .collect())
    }

    fn reparse(&self, source: &str, span: Range<usize>, previous: &Routine) -> Option<Routine> {
        let text = source.get(span)?;
        let mut found = routines(text).ok()?;
        let (parsed, routine) = found.pop()?;
        (found.is_empty()
            && parsed == (0..text.len())
            && routine.0.name.name == previous.0.name.name
            && routine.is_function() == previous.is_function())
        .then_some(routine)
    }
}

/// A block declaration starts with a keyword and ends with a mandatory
/// semicolon. Both edges are tokens, even if a nested block or comment
/// happens to contain another 'end'. Account for directives conservatively:
/// a symbol defined inside a routine could affect the rest of the unit.
fn routines(source: &str) -> Result<Vec<(Range<usize>, Routine)>, CompileError> {
    let (unit, tokens) = parser::unit_with_tokens(source)?;
    let mut result = Vec::new();
    let lines = Lines::lf(source);
    let offset = |pos: Pos| lines.offset(pos.line as usize, pos.col as usize - 1);
    let mut cursor = 0;
    for decl in unit.decls {
        let Decl::Proc(proc) = decl else { continue };
        let ProcBody::Block { end, .. } = &proc.body else { continue };
        // The name immediately follows the keyword. A single cursor over
        // the token list also works for several declarations on one line.
        let mut at = |pos: Pos| {
            cursor += tokens.get(cursor..)?.iter().position(|t| t.pos == pos)?;
            Some(cursor)
        };
        let Some((head, tail)) = at(proc.name.pos).zip(at(*end)) else { break };
        let Some(first) = head.checked_sub(1).and_then(|i| tokens.get(i)) else { continue };
        let Some(last) = tokens.get(tail + 1) else { continue };
        if !matches!(first.kind, Tok::Kw(Kw::Function | Kw::Procedure)) || !matches!(last.kind, Tok::Semi) {
            continue;
        }
        let Some((start, semi)) = offset(first.pos).zip(offset(last.pos)) else { continue };
        let span = start..semi + 1;
        let text = &source[span.clone()];
        if !text.contains("{$") && !text.contains("(*$") {
            result.push((span, Routine(proc)));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::incremental::Scope;

    #[test]
    fn only_a_complete_implementation_is_replaced() {
        let src = "unit Foo; interface procedure P; implementation\r\n\
                   procedure P; begin end; function Q(x: Integer): Integer;\n\
                   procedure Nested; begin end; begin Result := x; end;\n\
                   procedure R; begin end; end.";
        let mut d = Document::new(Pascal, src);
        assert!(d.error().is_none(), "{:?}", d.error());
        assert_eq!(d.units().iter().map(Unit::name).collect::<Vec<_>>(), ["P", "Q", "R"]);
        let old = d.units().to_vec();
        let start = src.find("Result :=").unwrap();
        let edit = d.edit(start..start, "Nested; (* end; λ *)\n").unwrap();
        assert_eq!(edit.scope, Scope::Unit(1));
        assert_eq!(edit.reused, 2);
        assert_eq!(edit.reparsed_bytes, d.units()[1].span().len());
        assert!(old[0].same_tree(&d.units()[0]));
        assert!(old[2].same_tree(&d.units()[2]));
        assert!(!old[1].same_tree(&d.units()[1]));
        assert_eq!(d.units()[1].tree().statement_count(), 2);
        assert_eq!(&d.text()[d.units()[2].span()], "procedure R; begin end;");
        let fresh = Pascal.parse(d.text()).unwrap();
        assert!(d.units().iter().zip(&fresh).all(|(a, b)| a.span() == b.span()));
        d.edit(start..start, ":=").unwrap();
        assert_eq!(d.error(), parser::parse(d.text()).err().as_ref());
        assert!(d.error().is_some());
        assert_eq!(d.edit(start..start + 2, "").unwrap().scope, Scope::Unit(1));
        assert!(old[2].same_tree(&d.units()[2]));
    }

    #[test]
    fn a_new_declaration_or_directive_rechecks_the_file() {
        let mut d = Document::new(Pascal, "procedure P; begin end; procedure Q; begin end;");
        let pos = d.text().find("end;").unwrap();
        assert_eq!(d.edit(pos..pos, "end; procedure Added; begin ").unwrap().scope, Scope::File);
        assert_eq!(d.units().len(), 3);
        assert_eq!(d.edit(pos..pos, "{$DEFINE MORE}").unwrap().scope, Scope::File);
        assert_eq!(d.units().len(), 2);
        assert!(parser::parse(d.text()).is_ok());
    }
}
