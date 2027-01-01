//! Incremental syntax for JavaScript scripts and modules.
//!
//! Reusable units include top-level functions, classes and single `const`,
//! `let` or `var` bindings initialized with a function, arrow or class.
//! An uncertain lexical boundary or a changed binding requires the entire
//! enclosing program.
//!
//! A method edit reparses its enclosing class. The heritage clause affects
//! `super()` in constructors and a later field can declare a private name
//! used by earlier methods. The ordinary class grammar checks both.

use crate::ast::{Class, DeclKind, Expr, FnSource, Function, Pattern, Stmt};
use crate::lexer::{DeclarationBounds, DeclarationGoal};
use crate::parser::parse_for_editor;
use crate::ParseError;
use core::ops::Range;
use lumen_common::incremental::{Language, Unit};
use std::rc::Rc;

/// A document with the same syntax goal throughout its revisions.
pub type Document = lumen_common::incremental::Document<JavaScript>;

/// The ECMAScript grammar used for this file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JavaScript {
    Script,
    Module,
    /// An ECMAScript module with JSX and file-level JSX pragmas.
    Jsx,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Export {
    None,
    Named,
    Default,
}

#[derive(Clone)]
enum Syntax {
    Function(Rc<Function>),
    Class(Rc<Class>),
}

impl Syntax {
    fn source(&self) -> &FnSource {
        match self {
            Self::Function(f) => &f.source,
            Self::Class(c) => &c.source,
        }
    }

    fn name(&self) -> Option<&str> {
        match self {
            Self::Function(f) => f.name.as_deref(),
            Self::Class(c) => c.name.as_deref(),
        }
    }
}

/// A declaration with its eagerly parsed syntax and original context.
///
/// The tree retains its own immutable source. Locations in that source
/// need not match the current revision, so consumers use `Unit::span`
/// for document positions. Runtime state stays private to the engine.
#[derive(Clone)]
pub struct DeclarationTree {
    syntax: Syntax,
    // The binding in `const outer = function inner() {};` is `outer`.
    binding: Option<(DeclKind, Rc<str>)>,
    goal: JavaScript,
    export: Export,
    inherited_strict: bool,
    lexical: Option<DeclarationGoal>,
}

impl DeclarationTree {
    fn function(&self) -> Option<&Rc<Function>> {
        match &self.syntax {
            Syntax::Function(f) => Some(f),
            Syntax::Class(_) => None,
        }
    }

    pub fn is_class(&self) -> bool {
        matches!(self.syntax, Syntax::Class(_))
    }

    /// Direct class members, including fields and static blocks.
    pub fn class_member_count(&self) -> Option<usize> {
        match &self.syntax {
            Syntax::Class(c) => Some(c.members.len()),
            Syntax::Function(_) => None,
        }
    }

    /// Formal parameters, including defaults and rest parameters. Classes
    /// have no parameters of their own, even with an explicit constructor.
    pub fn parameter_count(&self) -> usize {
        self.function().map_or(0, |f| f.params.len())
    }

    /// Source statements directly in the function body. Class members and
    /// a concise arrow's synthetic return are not source statements.
    pub fn statement_count(&self) -> usize {
        let Some(f) = self.function() else { return 0 };
        if f.expr_body {
            return 0;
        }
        f.body.borrow().as_ref().expect("eager editor body").len()
    }

    pub fn is_arrow(&self) -> bool {
        self.function().is_some_and(|f| f.is_arrow)
    }

    /// Classes are always strict. Functions may also introduce strictness
    /// through a directive in their own body.
    pub fn is_strict(&self) -> bool {
        self.function().is_none_or(|f| f.is_strict)
    }

    pub fn is_async(&self) -> bool {
        self.function().is_some_and(|f| f.is_async)
    }

    pub fn is_generator(&self) -> bool {
        self.function().is_some_and(|f| f.is_generator)
    }

    pub fn is_exported(&self) -> bool {
        self.export != Export::None
    }

    pub fn is_default_export(&self) -> bool {
        self.export == Export::Default
    }

    fn name(&self) -> &str {
        match &self.binding {
            Some((_, name)) => name,
            None => self.syntax.name().unwrap_or("default"),
        }
    }

    fn declaration(
        stmt: &Stmt,
        span: &Range<usize>,
        goal: JavaScript,
        inherited_strict: bool,
        bounds: Option<&DeclarationBounds>,
    ) -> Option<Self> {
        let (export, inner) = match stmt {
            Stmt::ExportDefault(inner) => (Export::Default, inner.as_ref()),
            Stmt::ExportDecl(inner) => (Export::Named, inner.as_ref()),
            _ => (Export::None, stmt),
        };
        let (syntax, binding) = match inner {
            Stmt::FuncDecl(f) => (Syntax::Function(f.clone()), None),
            Stmt::ClassDecl(c) => (Syntax::Class(c.clone()), None),
            Stmt::VarDecl { kind, decls }
                if matches!(kind, DeclKind::Const | DeclKind::Let | DeclKind::Var) =>
            {
                let [(Pattern::Ident(name), Some(expr))] = decls.as_slice() else { return None };
                let syntax = match expr {
                    Expr::Func(f) => Syntax::Function(f.clone()),
                    Expr::Class(c) => Syntax::Class(c.clone()),
                    _ => return None,
                };
                (syntax, Some((*kind, Rc::<str>::from(name.as_str()))))
            }
            _ => return None,
        };
        let FnSource::Range { start, end, .. } = syntax.source() else { return None };
        let lexical = match bounds {
            Some(bounds) if binding.is_some() => Some(bounds.binding(span.start as u32, *start, span.end as u32)?),
            Some(bounds) => bounds.goal(*start, *end),
            None => None,
        };
        Some(Self { syntax, binding, goal, export, inherited_strict, lexical })
    }
}

impl Language for JavaScript {
    type Tree = DeclarationTree;
    type Error = ParseError;

    fn context(&self) -> u64 {
        u64::from(crate::builtins::natives::syntax_allowed())
    }

    fn parse(&self, source: &str) -> Result<Vec<Unit<DeclarationTree>>, ParseError> {
        let mut units = Vec::new();
        parse_for_editor(
            source,
            *self != Self::Script,
            (*self == Self::Jsx).then_some(source),
            false,
            None,
            |stmt, span, strict, bounds| {
                if let Some(tree) = DeclarationTree::declaration(stmt, &span, *self, strict, bounds) {
                    units.push(Unit::new(span, tree.name().to_owned(), tree));
                }
            },
        )?;
        Ok(units)
    }

    fn can_edit_end(&self, tree: &DeclarationTree) -> bool {
        matches!(tree.lexical, Some(DeclarationGoal::Binding { implicit: Some(_) }))
    }

    fn reparse(
        &self,
        source: &str,
        span: Range<usize>,
        previous: &DeclarationTree,
    ) -> Option<DeclarationTree> {
        let lexical = previous.lexical?;
        if previous.goal != *self || source.len() > u32::MAX as usize {
            return None;
        }
        let text = source.get(span.clone())?;
        if self.can_edit_end(previous) && !crate::lexer::implicit_binding_end(&source[span.end..]) {
            return None;
        }
        let mut replacement = None;
        // Parse the declaration, including the header. A new directive can
        // change the legality of its own parameters, even in a sloppy file.
        parse_for_editor(
            text,
            *self != Self::Script,
            (*self == Self::Jsx).then_some(source),
            previous.inherited_strict,
            Some(lexical),
            |stmt, range, strict, bounds| {
                // Require one complete statement through the original last
                // byte. A comment can swallow the closing brace or semicolon.
                if range == (0..text.len()) {
                    replacement = DeclarationTree::declaration(stmt, &range, *self, strict, bounds);
                }
            },
        )
        .ok()?;
        let next = replacement?;
        (next.lexical == Some(lexical)
            && next.export == previous.export
            && next.binding == previous.binding
            && next.is_class() == previous.is_class()
            && next.syntax.name() == previous.syntax.name()
            && next.is_arrow() == previous.is_arrow()
            && next.is_async() == previous.is_async()
            && next.is_generator() == previous.is_generator())
        .then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::incremental::Scope;

    fn agrees(doc: &Document, goal: JavaScript) {
        let full = crate::parser::with_eager_bodies(|| match goal {
            JavaScript::Script => crate::parser::parse_script(doc.text(), false),
            JavaScript::Module => crate::parser::parse_module(doc.text()),
            JavaScript::Jsx => crate::parser::parse_module_jsx(doc.text(), false, &Default::default()),
        });
        let diagnostic = |e: &ParseError| (e.message.clone(), e.line, e.at_eof);
        assert_eq!(doc.error().map(diagnostic), full.err().as_ref().map(diagnostic));
        if doc.error().is_none() {
            let fresh = Document::new(goal, doc.text());
            assert!(fresh.error().is_none());
            assert_eq!(doc.units().len(), fresh.units().len());
            for (unit, other) in doc.units().iter().zip(fresh.units()) {
                assert_eq!(unit.name(), other.name());
                assert_eq!(unit.span(), other.span());
                let (a, b) = (unit.tree(), other.tree());
                assert_eq!(a.syntax.source().as_str(), b.syntax.source().as_str());
                assert_eq!(a.class_member_count(), b.class_member_count());
                assert_eq!(a.parameter_count(), b.parameter_count());
                assert_eq!(a.statement_count(), b.statement_count());
                assert_eq!(a.is_strict(), b.is_strict());
                assert_eq!(a.is_generator(), b.is_generator());
                assert_eq!(a.is_arrow(), b.is_arrow());
                assert_eq!(a.binding, b.binding);
                assert_eq!(a.is_async(), b.is_async());
                assert_eq!(a.export, b.export);
            }
        }
    }

    #[test]
    fn jsx_edits_keep_file_pragmas_and_recheck_module_names() {
        let goal = JavaScript::Jsx;
        let mut d = Document::new(goal, "/* @jsx h */\nfunction A(){return <X n={1}/>}\nfunction B(){}");
        agrees(&d, goal);
        let b = d.units()[1].clone();
        let at = d.text().find("{1}").unwrap() + 1;
        assert_eq!(d.edit(at..at + 1, "n + 2").unwrap().scope, Scope::Unit(0));
        assert!(d.units()[1].same_tree(&b));
        agrees(&d, goal);
        let at = d.text().find("n + 2").unwrap();
        assert_eq!(d.edit(at..at + 5, "$lumen$jsx").unwrap().scope, Scope::File);
        agrees(&d, goal);
        assert_eq!(d.edit(at..at + 10, "x").unwrap().scope, Scope::File);
        agrees(&d, goal);
    }

    #[test]
    fn contextual_division_does_not_publish_overlapping_ranges() {
        let goal = JavaScript::Script;
        for word in ["await", "yield"] {
            let src = format!(
                "function before(){{}} {word} / 1; function f(){{}} function g(){{}} var x = 1 / 2; function after(){{}}"
            );
            let mut doc = Document::new(goal, src.as_str());
            assert!(doc.error().is_none(), "{:?}", doc.error());
            let names: Vec<_> = doc.units().iter().map(|u| u.name()).collect();
            assert_eq!(names, ["before", "after"]);
            let at = src.find("f()").unwrap();
            let change = doc.edit(at..at + 1, "renamed").unwrap();
            assert_eq!(change.reparsed_bytes, doc.text().len());
            agrees(&doc, goal);
        }
    }

    #[test]
    fn shifted_siblings_reuse_the_parsed_functions() {
        let goal = JavaScript::Script;
        let src = "function a(){} function b(x){return x;} function c(){return a();}";
        let mut doc = Document::new(goal, src);
        let old = doc.units().to_vec();
        let pos = src.find("return x").unwrap();
        let insert = "const π = `${/}/.test(x)}`;\n";
        let change = doc.edit(pos..pos, insert).unwrap();
        assert_eq!(change.reused, 2);
        assert_eq!(change.reparsed_bytes, doc.units()[1].span().len());
        assert_eq!(doc.units()[1].tree().statement_count(), 2);
        assert_eq!(doc.units()[2].span().start, old[2].span().start + insert.len());
        assert!(!doc.units()[1].same_tree(&old[1]));
        for i in [0, 2] {
            assert!(doc.units()[i].same_tree(&old[i]));
            assert!(Rc::ptr_eq(doc.units()[i].tree().function().unwrap(), old[i].tree().function().unwrap()));
        }
        agrees(&doc, goal);
        let at = doc.text().find("return a").unwrap();
        assert_eq!(doc.edit(at..at, "let y; ").unwrap().reused, 2);
        agrees(&doc, goal);
    }

    #[test]
    fn directives_recheck_parameters_and_recover_with_original_context() {
        let goal = JavaScript::Script;
        let src = "function f(a,a){return a;}\nfunction g(){}";
        let mut doc = Document::new(goal, src);
        let sibling = doc.units()[1].clone();
        let at = src.find("return").unwrap();
        let directive = "'use strict';";
        doc.edit(at..at, directive).unwrap();
        assert!(doc.error().is_some());
        agrees(&doc, goal);
        let change = doc.edit(at..at + directive.len(), "let b;").unwrap();
        assert_eq!(change.reused, 1);
        assert!(doc.units()[1].same_tree(&sibling));
        agrees(&doc, goal);

        let src = "'use strict'; function f(){return 1;} function g(){}";
        let mut doc = Document::new(goal, src);
        let at = src.find("return").unwrap();
        doc.edit(at..at, "with (obj) {}").unwrap();
        assert!(doc.error().is_some());
        agrees(&doc, goal);
    }

    #[test]
    fn exported_declarations_keep_the_module_goal_and_linkage() {
        let goal = JavaScript::Module;
        let src = "export async function* f(x){yield x;}\nexport default function(){return 1;}";
        let mut doc = Document::new(goal, src);
        assert_eq!(doc.units()[1].name(), "default");
        assert!(doc.units()[1].tree().is_default_export());
        let at = src.find("yield").unwrap();
        assert_eq!(doc.edit(at..at, "await x; ").unwrap().reused, 1);
        assert!(doc.units()[0].tree().is_generator());
        assert!(doc.units()[0].tree().is_async());
        assert!(doc.units()[0].tree().is_strict());
        agrees(&doc, goal);
        let at = doc.text().find("return").unwrap();
        assert_eq!(doc.edit(at..at, "const url = import.meta; ").unwrap().reused, 1);
        agrees(&doc, goal);
    }

    #[test]
    fn changed_names_and_boundary_escapes_validate_the_whole_file() {
        let goal = JavaScript::Module;
        let src = "function f(){return 1;}\nfunction g(){}\nexport { f };";
        for (old, new) in [
            ("f()", "h()"),
            ("return 1;", "return 1;} function h(){"),
            ("return 1;", "return 1;} //"),
            ("return 1;", "return 1; /*"),
            ("return 1;", "function nested(){return this.#missing;}"),
        ] {
            let mut doc = Document::new(goal, src);
            let at = src.find(old).unwrap();
            let change = doc.edit(at..at + old.len(), new).unwrap();
            assert_eq!(change.reparsed_bytes, doc.text().len());
            agrees(&doc, goal);
        }
    }

    #[test]
    fn declarations_after_implicit_semicolons_remain_local() {
        let goal = JavaScript::Script;
        let src = "const x = 1\nfunction a(){return x}\nasync function b(){return await a()}";
        let mut doc = Document::new(goal, src);
        for (i, find) in ["return x", "return await"].into_iter().enumerate() {
            let at = doc.text().find(find).unwrap();
            let report = doc.edit(at..at, "let local;\n").unwrap();
            assert_eq!(report.reused, 1);
            assert_eq!(report.reparsed_bytes, doc.units()[i].span().len());
            agrees(&doc, goal);
        }
    }

    #[test]
    fn block_arrow_keeps_binding_context_and_reuses_shifted_siblings() {
        let goal = JavaScript::Module;
        let src = "function a(){} export const π = async (x, y = 2) => { return await x(y); } /*end*/ ;\n/re/.test(s); function b(){}";
        let mut doc = Document::new(goal, src);
        let old = doc.units().to_vec();
        assert_eq!(old[1].name(), "π");
        assert!(old[1].tree().is_exported());
        assert!(old[1].tree().is_async());
        assert!(old[1].tree().is_arrow());
        assert_eq!(old[1].tree().parameter_count(), 2);
        let at = src.find("return").unwrap();
        let body = "const t = `${/;[}]/.test(s)}`;\n";
        let change = doc.edit(at..at, body).unwrap();
        assert_eq!(change.reused, 2);
        assert_eq!(change.reparsed_bytes, doc.units()[1].span().len());
        assert_eq!(doc.units()[1].tree().statement_count(), 2);
        assert!(doc.units()[0].same_tree(&old[0]));
        assert!(doc.units()[2].same_tree(&old[2]));
        assert_eq!(doc.units()[2].span().start, old[2].span().start + body.len());
        agrees(&doc, goal);
        doc.edit(at..at, "'use strict';").unwrap();
        assert!(doc.error().is_some()); // non-simple parameter list
        agrees(&doc, goal);
        let change = doc.edit(at..at + "'use strict';".len(), "let z;").unwrap();
        assert_eq!(change.reused, 2);
        assert!(doc.units()[2].same_tree(&old[2]));
        agrees(&doc, goal);
    }

    #[test]
    fn variables_keep_the_external_name_and_explicit_semicolon() {
        for stmt in [
            "const f = x => x + 42;",
            "var f = function inner(x) { return x / 42; };",
            "let f = async function* (x) { yield await x(42); };",
            "let f = /* ; = */ (x => ({ value: 42 })) /* ; */ ;",
            "const f = (x = 0) => x = 42;",
        ] {
            let goal = JavaScript::Script;
            let src = format!("function before(){{}} {stmt} /after/.test(s); function after(){{}}");
            let mut doc = Document::new(goal, src.as_str());
            assert_eq!(doc.units().len(), 3, "{stmt}");
            assert_eq!(doc.units()[1].name(), "f");
            assert_eq!(&src[doc.units()[1].span()], stmt);
            let at = src.find("42").unwrap();
            let change = doc.edit(at..at + 2, "1234").unwrap();
            assert_eq!(change.reused, 2, "{stmt}");
            assert_eq!(change.reparsed_bytes, stmt.len() + 2);
            agrees(&doc, goal);
        }
    }

    #[test]
    fn implicit_boundaries_preserve_the_next_declaration() {
        for (goal, prefix) in [(JavaScript::Script, ""), (JavaScript::Module, "export ")] {
            let src = format!(
                "function h() {{}}\r\n{prefix}const f = a => a + 1\r\nconst g = () => 2\nfunction z() {{}}"
            );
            let mut doc = Document::new(goal, src.as_str());
            let old = doc.units().to_vec();
            assert_eq!(old.len(), 4);
            let longer = src.replace("+ 1", "+ 10");
            let change = doc.update(&longer);
            assert_eq!(change.scope, lumen_common::incremental::Scope::Unit(1));
            assert_eq!(change.reused, 3);
            assert_eq!(doc.units()[2].span().start, old[2].span().start + 1);
            let at = doc.text().find("=> 2").unwrap() + 3;
            assert_eq!(doc.edit(at..at + 1, "123").unwrap().reused, 3);
            for i in [0, 3] {
                assert!(old[i].same_tree(&doc.units()[i]));
            }
            agrees(&doc, goal);
            let end = doc.units()[1].span().end;
            let added = doc.edit(end..end, "\nconst newName = () => 1").unwrap();
            assert_eq!(added.scope, lumen_common::incremental::Scope::File);
            assert_eq!(doc.units().len(), 5);
            agrees(&doc, goal);
        }
    }

    #[test]
    fn implicit_bindings_require_a_safe_exit_and_unchanged_slash_goal() {
        let goal = JavaScript::Script;
        let mut end = Document::new(goal, "let f = a => a + 1");
        assert_eq!(end.update("let f = a => a + 12").scope, lumen_common::incremental::Scope::Unit(0));
        agrees(&end, goal);
        for (old, new) in [
            ("const f = a => a + 1\nname()", "const f = a => a * 2\nname()"),
            ("const f = a => 1\nfunction z() {}", "const f = a => {return 1}\nfunction z() {}"),
            ("const f = a => 1\nconst g = a => 2", "const f = a => 1 +\nconst g = a => 2"),
        ] {
            let mut doc = Document::new(goal, old);
            assert_eq!(doc.update(new).scope, lumen_common::incremental::Scope::File, "{new}");
            agrees(&doc, goal);
        }
    }

    #[test]
    fn ambiguous_bindings_are_not_units() {
        for src in [
            "const f = () => {} // ;\n",
            "let f = x => x /* ; */",
            "const a = () => {}, b = () => {};",
            "let [f] = [() => {}];",
            "var f = (() => {})();",
            "const f = () => { return {x: 1, class: 0}; };",
        ] {
            let doc = Document::new(JavaScript::Script, src);
            assert!(doc.error().is_none(), "{src}");
            assert!(doc.units().is_empty(), "{src}");
        }
    }

    #[test]
    fn changed_binding_identity_and_semicolon_escapes_revalidate_the_file() {
        let goal = JavaScript::Module;
        let src = "export var f = function inner(x){return x;}; var f; function next(){}";
        for (old, new) in [
            ("var f", "const f"),
            ("var f", "var g"),
            ("inner", "renamed"),
            ("return x;", "let x;"),
            ("return x;", "return x; }; const extra = () => {"),
            ("return x;", "return x;}; //"),
            ("return x;", "return {a: 1, class: 0};"),
        ] {
            let mut doc = Document::new(goal, src);
            assert_eq!(doc.units().len(), 2);
            let at = src.find(old).unwrap();
            let change = doc.edit(at..at + old.len(), new).unwrap();
            assert_eq!(change.reparsed_bytes, doc.text().len(), "{new}");
            if new == "const f" {
                assert!(doc.error().is_some()); // the later var f now conflicts
            }
            agrees(&doc, goal);
        }
    }

    #[test]
    fn method_edit_checks_the_whole_class_and_reuses_other_declarations() {
        let goal = JavaScript::Module;
        let src = "function before(x){return x;}\n\
                   export class Counter extends Base {\n\
                     constructor(x){ super(); this.#n = x; }\n\
                     add(by = 1){ this.#n += by; return this.#n; }\n\
                     #n;\n\
                   }\n/re/.test(s); class Tail { static value = 2; }";
        let mut doc = Document::new(goal, src);
        let old = doc.units().to_vec();
        assert_eq!(old.len(), 3);
        assert_eq!(old[1].name(), "Counter");
        assert!(old[1].tree().is_class());
        assert!(old[1].tree().is_exported());
        assert!(old[1].tree().is_strict());
        assert_eq!(old[1].tree().class_member_count(), Some(3));
        assert_eq!(old[1].tree().parameter_count(), 0);
        assert_eq!(old[1].tree().statement_count(), 0);
        let at = src.find("this.#n +=").unwrap();
        let insert = "const π = `${/}/.test(s)}`;\n";
        let change = doc.edit(at..at, insert).unwrap();
        assert_eq!(change.reused, 2);
        assert_eq!(change.reparsed_bytes, doc.units()[1].span().len());
        assert!(!doc.units()[1].same_tree(&old[1]));
        assert!(doc.units()[0].same_tree(&old[0]));
        assert!(doc.units()[2].same_tree(&old[2]));
        assert_eq!(doc.units()[2].span().start, old[2].span().start + insert.len());
        agrees(&doc, goal);

        // A later field supplies private names to the earlier constructor and method.
        let at = doc.text().rfind("#n;").unwrap();
        doc.edit(at..at + 2, "#missing").unwrap();
        assert!(doc.error().is_some());
        agrees(&doc, goal);
        let change = doc.edit(at..at + "#missing".len(), "#n").unwrap();
        assert_eq!(change.reused, 2);
        assert!(doc.units()[2].same_tree(&old[2]));
        agrees(&doc, goal);
    }

    #[test]
    fn classes_preserve_their_lexical_goal_and_outer_binding() {
        for (goal, declaration, name) in [
            (JavaScript::Script, "class C { get value(){return 41;} }", "C"),
            (JavaScript::Module, "export default class { static f(){return 41;} }", "default"),
            (JavaScript::Script, "const C = class Inner { async f(){return 41;} };", "C"),
            (JavaScript::Module, "export let C = class extends mixin(B) { f(){return 41;} };", "C"),
        ] {
            // No semicolon before the class. The script after it may still be sloppy.
            let src = format!("const x = 1\n{declaration}\nfunction tail(){{}}");
            let mut doc = Document::new(goal, src.as_str());
            assert_eq!(doc.units().len(), 2, "{declaration}");
            assert_eq!(doc.units()[0].name(), name);
            assert!(doc.units()[0].tree().is_class());
            let at = src.find("41").unwrap();
            let change = doc.edit(at..at + 2, "42 / 2").unwrap();
            assert_eq!(change.reused, 1, "{declaration}");
            assert_eq!(change.reparsed_bytes, declaration.len() + 4);
            assert_eq!(doc.units()[1].tree().is_strict(), goal == JavaScript::Module);
            agrees(&doc, goal);
        }
    }

    #[test]
    fn class_early_errors_scope_and_boundary_escapes_use_full_diagnostics() {
        let goal = JavaScript::Script;
        let src = "let taken; class C extends Base { constructor(){super();} read(){return this.#n;} #n; }\nfunction tail(a,a){}";
        for (old, new) in [
            ("C extends Base", "C"),
            ("C extends Base", "taken extends Base"),
            ("read()", "constructor()"),
            ("read()", "#n()"),
            ("return this.#n;", "with (obj) {}"),
            ("return this.#n;", "super();"),
            ("return this.#n;", "return 0;} static { arguments;"),
        ] {
            let mut doc = Document::new(goal, src);
            assert_eq!(doc.units().len(), 2);
            let at = src.find(old).unwrap();
            let change = doc.edit(at..at + old.len(), new).unwrap();
            assert_eq!(change.reparsed_bytes, doc.text().len(), "{new}");
            assert!(doc.error().is_some(), "{new}");
            agrees(&doc, goal);
        }
        let src = "export class C { m(){return 1;} }\nfunction tail(){}";
        for (old, new) in [
            ("class C { m(){return 1;} ", "function C(){return 1;"),
            ("return 1;", "return 1;} } class Escape { m(){"),
            ("return 1;", "return 1;} } //"),
            ("return 1;", "return {x: 1, class: 0};"),
        ] {
            let mut doc = Document::new(JavaScript::Module, src);
            let at = src.find(old).unwrap();
            let change = doc.edit(at..at + old.len(), new).unwrap();
            assert_eq!(change.reparsed_bytes, doc.text().len(), "{new}");
            assert!(doc.error().is_none(), "{new}");
            agrees(&doc, JavaScript::Module);
        }
    }

    #[test]
    fn slash_context_must_converge_at_the_closing_brace() {
        let goal = JavaScript::Script;
        let src = "function f(){return 1;}\n{} /ok/.test(s); function g(){}";
        let mut doc = Document::new(goal, src);
        let at = src.find('1').unwrap();
        assert_eq!(doc.edit(at..at + 1, "/[}]/.test(s)").unwrap().reused, 1);
        agrees(&doc, goal);
        let at = doc.text().find("/[}]").unwrap();
        let change = doc.edit(at..at + "/[}]/.test(s)".len(), "{x:1, class:0}").unwrap();
        assert_eq!(change.reparsed_bytes, doc.text().len());
        agrees(&doc, goal);
    }
}
