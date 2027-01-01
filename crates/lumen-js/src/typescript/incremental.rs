//! Incremental syntax for the typed front end. Type checking is a separate
//! operation. A body can change its inferred result type and affect callers.

use super::ast::{Body, ExprKind, FnId, FnKind, Func, Member, Module, Pattern, Stmt, VarKind};
use super::parser::parse_fragment;
use super::{parse_module, Diagnostic, Lang};
use lumen_common::incremental::{Language, Unit};
use std::ops::Range;
use std::rc::Rc;

pub type Document = lumen_common::incremental::Document<Lang>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Declaration,
    Variable { kind: VarKind, implicit: bool },
    Method,
}

/// A function with the tables that resolve its nested function and class
/// IDs. All units from a single parse share the tables. Local edits retain
/// just the replacement fragment, never another copy of the complete file.
pub struct Function {
    module: Rc<Module>,
    id: FnId,
    start: usize,
    form: Form,
    name: String,
    exported: Option<bool>,
}

impl Function {
    fn syntax(&self) -> &Func {
        &self.module.funcs[self.id]
    }
    pub fn kind(&self) -> FnKind {
        self.syntax().kind
    }
    pub fn is_async(&self) -> bool {
        self.syntax().is_async
    }
    pub fn is_generator(&self) -> bool {
        self.syntax().is_generator
    }
    pub fn is_static(&self) -> bool {
        self.syntax().is_static
    }
    pub fn is_exported(&self) -> bool {
        self.exported.is_some()
    }

    /// The parameter spans in bytes relative to the start of this unit.
    pub fn parameters(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.syntax()
            .params
            .iter()
            .map(|p| p.loc.start as usize - self.start..p.loc.end as usize - self.start)
    }

    pub fn statement_count(&self) -> usize {
        match &self.syntax().body {
            Some(Body::Block(statements)) => statements.len(),
            _ => 0,
        }
    }

    fn same_declaration(&self, other: &Self) -> bool {
        self.form == other.form
            && self.name == other.name
            && self.exported == other.exported
            && self.syntax().name == other.syntax().name
            && self.kind() == other.kind()
            && self.is_static() == other.is_static()
            && self.is_async() == other.is_async()
            && self.is_generator() == other.is_generator()
    }
}

// A speculative regex read can extend to the end of the line. A slash
// just outside the unit on the same line can change its lexical goal.
fn closed_line_edges(source: &str, span: Range<usize>) -> bool {
    let edge = |c: &char| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    !source[..span.start].chars().rev().take_while(edge).any(|c| c == '/')
        && !source[span.end..].chars().take_while(edge).any(|c| c == '/')
}

impl Language for Lang {
    type Tree = Function;
    type Error = Diagnostic;

    fn parse(&self, source: &str) -> Result<Vec<Unit<Function>>, Diagnostic> {
        Ok(functions(source, parse_module(source, *self)?)
            .into_iter()
            .map(|(range, tree)| Unit::new(range, tree.name.clone(), tree))
            .collect())
    }

    fn can_edit_end(&self, tree: &Function) -> bool {
        matches!(tree.form, Form::Variable { implicit: true, .. })
    }

    fn reparse(&self, source: &str, span: Range<usize>, previous: &Function) -> Option<Function> {
        let text = source.get(span.clone())?;
        if previous.module.lang != *self
            || (self.can_edit_end(previous) && !crate::lexer::implicit_binding_end(&source[span.end..]))
            || !closed_line_edges(source, span)
        {
            return None;
        }
        // Each omitted decorator group enters one more statement. An
        // exported class can have groups on both sides of the export,
        // which also enters a statement. Reserve the maximum possible
        // nesting and let the file parser decide near the limit.
        let (parsed, tree) = if previous.form == Form::Method {
            // A leading identifier escape can change a modifier into an
            // infix operator (`in`, `instanceof`) without changing the first
            // byte or the method name. A preceding field initializer can
            // then consume it across a newline, outside this wrapper.
            if text.starts_with('\\') {
                return None;
            }
            // Let the class grammar consume the modifiers, name and body.
            // A plain class is sufficient for a non-ambient, concrete
            // method. The extent check excludes a second member or a
            // prematurely closed class, including one hidden by a comment.
            const PREFIX: &str = "class C {\n";
            let wrapped = format!("{PREFIX}{text}\n}}");
            let mut found = functions(&wrapped, parse_fragment(&wrapped, *self, 3).ok()?);
            let (range, tree) = found.pop()?;
            if !found.is_empty() || range.start != PREFIX.len() {
                return None;
            }
            (0..range.end - PREFIX.len(), tree)
        } else {
            let mut found = functions(text, parse_fragment(text, *self, 1).ok()?);
            let unit = found.pop()?;
            if !found.is_empty() {
                return None;
            }
            unit
        };
        (parsed == (0..text.len()) && previous.same_declaration(&tree)).then_some(tree)
    }
}

fn functions(source: &str, parsed: Module) -> Vec<(Range<usize>, Function)> {
    let module = Rc::new(parsed);
    let mut result = Vec::new();
    for stmt in &module.stmts {
        let (stmt, export) = match stmt {
            Stmt::Export { stmt, default, loc } => (stmt.as_ref(), Some((loc.start, *default))),
            _ => (stmt, None),
        };
        let mut add = |form: Form, id: FnId, start: u32, end: u32, name: &str| {
            let f = &module.funcs[id];
            if f.declare || f.body.is_none() || f.parent.is_some() {
                return;
            }
            let start = if form == Form::Method { start } else { export.map_or(start, |e| e.0) };
            let span = start as usize..end as usize;
            if source.get(span.clone()).is_none_or(str::is_empty) {
                return;
            }
            result.push((
                span,
                Function {
                    module: module.clone(),
                    id,
                    start: start as usize,
                    form,
                    name: name.into(),
                    exported: (form != Form::Method).then_some(export).flatten().map(|e| e.1),
                },
            ));
        };
        match stmt {
            Stmt::Func(id) => {
                let f = &module.funcs[*id];
                if let Some(name) = &f.name {
                    add(Form::Declaration, *id, f.start, f.end, name);
                }
            }
            Stmt::Var { kind, decls, declare: false, loc }
                if matches!(kind, VarKind::Const | VarKind::Let | VarKind::Var) =>
            {
                // Recheck the following text on each edit when the
                // initializer ends without an explicit terminator.
                let [decl] = decls.as_slice() else { continue };
                let Pattern::Ident { name, .. } = &decl.pat else { continue };
                let Some(ExprKind::Func(id)) = decl.init.as_ref().map(|init| &init.kind) else { continue };
                let implicit = source.as_bytes().get(loc.end.saturating_sub(1) as usize) != Some(&b';');
                add(Form::Variable { kind: *kind, implicit }, *id, loc.start, loc.end, name);
            }
            Stmt::Class(id) => {
                let class = &module.classes[*id];
                if class.declare || class.is_abstract {
                    continue;
                }
                for member in &class.members {
                    if let Member::Method { name, func, computed: false, is_abstract: false, .. } = member {
                        let f = &module.funcs[*func];
                        add(Form::Method, *func, f.loc.start, f.end, name);
                    }
                }
            }
            _ => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::incremental::Scope;

    fn check(d: &Document) {
        let fresh = Lang::Ts.parse(d.text()).unwrap();
        assert_eq!(fresh.len(), d.units().len());
        for (now, full) in d.units().iter().zip(&fresh) {
            assert_eq!(now.span(), full.span());
            assert_eq!(now.name(), full.name());
            assert!(now.tree().same_declaration(full.tree()));
            assert_eq!(now.tree().statement_count(), full.tree().statement_count());
            assert!(now.tree().parameters().eq(full.tree().parameters()));
        }
    }

    #[test]
    fn typed_declarations_methods_and_block_arrows_share_siblings() {
        let src = "export async function a<T>(x: T) { return x; }\n\
                   export class C {\n  public static b(v: number) { return v + 1; }\n\
                   get name() { return 'λ'; }\n}\n\
                   const twice = (n: number) => { return n * 2; };";
        let mut d = Document::new(Lang::Ts, src);
        assert!(d.error().is_none(), "{:?}", d.error());
        assert_eq!(d.units().iter().map(Unit::name).collect::<Vec<_>>(), ["a", "b", "name", "twice"]);
        assert!(d.units()[1].tree().is_static());
        assert!(d.units()[0].tree().is_exported());
        for (i, find, put) in [
            (0, "return x", "const f = () => x;\nreturn f()"),
            (1, "v + 1", "v + /[}]/.test('}') ? 3 : 2"),
            (2, "'λ'", "`λ ${{ x: 1 }.x}`"),
            (3, "n * 2", "n + n"),
        ] {
            let old = d.units().to_vec();
            let at = d.text().find(find).unwrap();
            let change = d.edit(at..at + find.len(), put).unwrap();
            assert_eq!(change.scope, Scope::Unit(i), "{find}");
            assert_eq!(change.reused, 3);
            for (j, unit) in d.units().iter().enumerate() {
                assert_eq!(unit.same_tree(&old[j]), i != j);
            }
            check(&d);
        }
    }

    #[test]
    fn whole_file_update_reuses_trees_around_one_concise_arrow() {
        let src = "function a() {}\nexport var f = (x: number) => x + 1;\nfunction z() {}";
        let mut doc = Document::new(Lang::Ts, src);
        let old = doc.units().to_vec();
        assert_eq!(old.len(), 3);
        let changed = src.replace("+ 1", "* 123");
        let delta = doc.update(&changed);
        assert_eq!(delta.scope, Scope::Unit(1));
        assert_eq!(delta.reused, 2);
        assert_eq!(delta.reparsed_bytes, doc.units()[1].span().len());
        assert_eq!(doc.units()[1].tree().statement_count(), 0);
        for i in [0, 2] {
            assert!(doc.units()[i].same_tree(&old[i]));
        }
        check(&doc);
        assert_eq!(doc.update(&changed.replace("var", "const")).scope, Scope::File);
        check(&doc);
    }

    #[test]
    fn semicolonless_arrows_allow_edits_to_their_last_token() {
        let src = "export const f = (a: number) => a + 1\nfunction g() {}\nconst h = (n: number) => n";
        let mut d = Document::new(Lang::Ts, src);
        let before = d.units().to_vec();
        assert_eq!(before.len(), 3);
        let next = src.replace("a + 1", "a + 12");
        let delta = d.update(&next);
        assert_eq!(delta.scope, Scope::Unit(0));
        assert_eq!(delta.reused, 2);
        let end = d.text().len();
        let delta = d.edit(end - 1..end, "n * 2").unwrap();
        assert_eq!(delta.scope, Scope::Unit(2));
        assert!(d.units()[1].same_tree(&before[1]));
        check(&d);
        let end = d.units()[0].span().end;
        assert_eq!(d.edit(end..end, "\nconst j = () => true").unwrap().scope, Scope::File);
        assert_eq!(d.units().len(), 4);
        check(&d);
    }

    #[test]
    fn implicit_ends_recheck_the_neighbor_and_report_bad_edits() {
        let src = "const f = (x: number) => x + 1\nconsume(f)";
        let mut d = Document::new(Lang::Ts, src);
        assert_eq!(d.update(&src.replace("+ 1", "+ 2")).scope, Scope::File);
        check(&d);
        let src = "const f = (x: number) => x + 1\nexport function g() {}";
        let mut d = Document::new(Lang::Ts, src);
        let g = d.units()[1].clone();
        assert_eq!(d.update(&src.replace("+ 1", "+")).scope, Scope::File);
        assert_eq!(d.error(), Some(&parse_module(d.text(), Lang::Ts).unwrap_err()));
        assert!(d.units().is_empty());
        assert_eq!(d.update(src).scope, Scope::Unit(0));
        assert!(d.units()[1].same_tree(&g));
        check(&d);
    }

    #[test]
    fn escaped_leading_word_can_continue_the_previous_field() {
        for name in ["in", "instanceof"] {
            let src = format!("class C {{ x = 1\n\\u0070ublic {name}() {{}} }}");
            let mut d = Document::new(Lang::Ts, src.as_str());
            assert_eq!(d.units().len(), 1);
            assert_eq!(d.units()[0].name(), name);
            let at = src.find("0070ublic").unwrap();
            let change = d.edit(at..at + "0070ublic i".len(), "0069").unwrap();
            assert_eq!(change.scope, Scope::File);
            let full = parse_module(d.text(), Lang::Ts).unwrap_err();
            assert_eq!(d.error(), Some(&full));
        }
    }

    #[test]
    fn omitted_enclosing_statements_cannot_raise_the_nesting_limit() {
        let n = crate::parser::MAX_PARSE_DEPTH as usize - 1;
        let blocks = format!("{}{}", "{".repeat(n), "}".repeat(n));
        for src in ["export class C { f(){} }", "@dec function f(){}"] {
            let mut d = Document::new(Lang::Ts, src);
            assert_eq!(d.units().len(), 1);
            let at = src.find('}').unwrap();
            assert_eq!(d.edit(at..at, &blocks).unwrap().scope, Scope::File);
            let fresh = parse_module(d.text(), Lang::Ts).unwrap_err();
            assert_eq!(fresh.message, "syntax nesting too deep");
            assert_eq!(d.error().unwrap().message, fresh.message);
        }
    }

    #[test]
    fn mismatched_grammar_and_invalid_spans_reject_fragment_reuse() {
        let src = "function f(){ return 'λ'; }";
        let d = Document::new(Lang::Ts, src);
        let unit = &d.units()[0];
        let split = src.find('λ').unwrap() + 1;
        assert!(Lang::Ts.reparse(src, split..src.len(), unit.tree()).is_none());
        assert!(Lang::Js.reparse(src, unit.span(), unit.tree()).is_none());
    }

    #[test]
    fn incomplete_edits_use_full_diagnostics_and_keep_the_old_context_for_repair() {
        let mut d = Document::new(Lang::Ts, "function f() {}\nfunction g() {}");
        let old = d.units()[1].clone();
        let at = d.text().find('}').unwrap();
        let broken = "const λ = (";
        d.edit(at..at, broken).unwrap();
        assert!(d.error().is_some());
        assert_eq!(d.error(), parse_module(d.text(), Lang::Ts).err().as_ref());
        assert!(d.units().is_empty());
        d.edit(at..at + broken.len(), "return 3;").unwrap();
        assert!(old.same_tree(&d.units()[1]));
        assert_eq!(d.edit(at..at, "} function added() {").unwrap().scope, Scope::File);
        check(&d);
        assert_eq!(d.units().len(), 3);
    }
}
