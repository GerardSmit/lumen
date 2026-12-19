//! Which functions of the imported library a program can reach, by name.
//!
//! Importing a library module runs its body, but most of its functions are never called. A
//! function at the top of a library module is compiled when reachable code names it: the module
//! itself, an import from it, an attribute of the module or of an unknown object, or a text
//! constant. A method also needs its class to be named. Text that starts or ends with `_` reaches
//! the names it begins or completes, as in `getattr(self, "visit_" + kind)`. The rest are left
//! out, with the modules only they import, and raise when a program gets to them through a name
//! computed in another way.
// Only the native tier uses all of it; the bytecode frontend shares its names.
#![cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use crate::ast::{BinOp, ClassDef, Constant, Expr, ExprKind, FunctionDef, Module, Pattern, Stmt, StmtKind};
use crate::import::dynamic::{chain, resolve, REFLECTIVE};
use crate::import::dynamic::regex;

/// Decorators that leave the function reachable through its own name only.
const TRANSPARENT: &[&str] = &["property", "classmethod", "staticmethod", "setter", "getter", "deleter", "abstractmethod", "overload"];

/// What the program needs beyond the prelude.
#[derive(Default)]
pub(crate) struct Needs {
    pub reflecting: bool,
    pub complex: bool,
    pub names: BTreeSet<String>,
    pub patterns: BTreeSet<String>,
    pub pattern_flags: BTreeSet<i64>,
}

/// An `import` statement: the package it runs in, the module name, the relative level and the
/// imported names.
pub(crate) struct Request {
    pub package: String,
    pub name: String,
    pub level: u32,
    pub from: Vec<String>,
}

/// A function that is compiled only once it is reached.
struct Waiting {
    root: Rc<Module>,
    key: usize,
    name: String,
    scope: Scope,
    /// The class of a method at the top of its module.
    class: Option<String>,
    method: bool,
}

/// Where the code being visited is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place<'n> {
    Module,
    Class { name: &'n str, top: bool },
    Function,
}

/// The module a code object belongs to, and the names its imports bind to modules.
#[derive(Clone)]
struct Scope {
    module: Rc<str>,
    package: Rc<str>,
    library: bool,
    modules: Rc<HashMap<String, String>>,
}

#[derive(Default)]
pub(crate) struct Reach {
    pub needs: Needs,
    pub requests: Vec<Request>,
    /// Attribute names and text constants, which may name any method.
    anywhere: HashSet<String>,
    /// Text constants of each module, which may name its own functions.
    texts: HashSet<(String, String)>,
    affixes: BTreeSet<String>,
    /// Names looked up in one module.
    within: HashSet<(String, String)>,
    /// Attributes read from what an import bound: a module, or an object of one.
    through: HashSet<(String, String)>,
    imported: HashSet<String>,
    /// `from module import *`: the importing module and the one it copies.
    copies: BTreeSet<(String, String)>,
    /// `from module import name as alias` at module level: what a global of the importer stands for.
    links: HashMap<(String, String), (String, String)>,
    /// Classes whose registration or decorator may reach them without a name.
    open_classes: HashSet<(String, String)>,
    protocols: HashSet<String>,
    waiting: Vec<Waiting>,
    seen: BTreeSet<usize>,
}

fn is_identifier(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c == '_' || c.is_alphanumeric())
}

fn is_special(name: &str) -> bool {
    name.starts_with("__") && name.ends_with("__")
}

fn matches_affix(affix: &str, name: &str) -> bool {
    (affix.ends_with('_') && name.starts_with(affix)) || (affix.starts_with('_') && name.ends_with(affix))
}

fn str_of(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Constant(Constant::Str(s)) => Some(&**s),
        _ => None,
    }
}

/// The imports a body binds directly (not in nested definitions), by the name they bind.
fn imports(body: &[Stmt], package: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    collect_imports(body, package, &mut out);
    out
}

fn collect_imports(body: &[Stmt], package: &str, out: &mut HashMap<String, String>) {
    for s in body {
        match &s.kind {
            StmtKind::Import(names) => {
                for a in names {
                    match &a.asname {
                        Some(alias) => {
                            out.insert(alias.to_string(), a.name.to_string());
                        }
                        None => {
                            let top = a.name.split('.').next().unwrap_or("").to_owned();
                            out.insert(top.clone(), top);
                        }
                    }
                }
            }
            StmtKind::ImportFrom { module, names, level } => {
                let Ok(target) = resolve(Some(package), module.as_deref().unwrap_or(""), *level) else { continue };
                for a in names {
                    if &*a.name == "*" {
                        continue;
                    }
                    let bound = a.asname.clone().unwrap_or_else(|| a.name.clone());
                    out.insert(bound.to_string(), format!("{target}.{}", a.name));
                }
            }
            StmtKind::If { body, orelse, .. } | StmtKind::While { body, orelse, .. } | StmtKind::For { body, orelse, .. } => {
                collect_imports(body, package, out);
                collect_imports(orelse, package, out);
            }
            StmtKind::With { body, .. } => collect_imports(body, package, out),
            StmtKind::Try { body, handlers, orelse, finalbody, .. } => {
                collect_imports(body, package, out);
                for h in handlers {
                    collect_imports(&h.body, package, out);
                }
                collect_imports(orelse, package, out);
                collect_imports(finalbody, package, out);
            }
            _ => {}
        }
    }
}

/// Whether a function is bound to its own name and nothing else.
fn plain_function(f: &FunctionDef) -> bool {
    match f.decorators.as_slice() {
        [] => true,
        [d] => {
            let name = match &d.kind {
                ExprKind::Name { id, .. } => Some(&**id),
                ExprKind::Attribute { attr, .. } => Some(&**attr),
                _ => None,
            };
            name.is_some_and(|n| TRANSPARENT.contains(&n))
        }
        _ => false,
    }
}

/// Whether a class statement only creates the class: no decorator and no keyword.
fn plain_class(c: &ClassDef) -> bool {
    c.decorators.is_empty() && c.keywords.is_empty()
}

fn find_def(body: &[Stmt], key: usize) -> Option<&FunctionDef> {
    let mut found = None;
    super::each_def(body, &mut |d| {
        if super::def_key(d) == key {
            found = Some(d);
        }
    });
    found
}

impl Reach {
    /// The functions that were left out, by the address of their definition.
    pub fn left_out(&self) -> impl Iterator<Item = usize> + '_ {
        self.waiting.iter().map(|w| w.key)
    }

    /// Special methods the runtime and the prelude call on their own.
    pub fn protocols(&mut self, names: impl Iterator<Item = String>) {
        self.protocols.extend(names);
    }

    /// Names the native modules read from objects of the program.
    pub fn mention_attributes(&mut self, source: &str) {
        let words = source.split(|c: char| c != '_' && !c.is_alphanumeric());
        self.protocols.extend(words.filter(|w| is_special(w)).map(str::to_owned));
        for piece in source.split('.').skip(1) {
            let end = piece.find(|c: char| c != '_' && !c.is_alphanumeric()).unwrap_or(piece.len());
            self.anywhere.insert(piece[..end].to_owned());
        }
    }

    fn mention_text(&mut self, text: &str, module: &str, joined: bool) {
        if !is_identifier(text) {
            return;
        }
        let part = text.ends_with('_') || (joined && text.starts_with('_'));
        if text.len() > 3 && part && !is_special(text) {
            self.affixes.insert(text.to_owned());
        }
        self.texts.insert((module.to_owned(), text.to_owned()));
        self.anywhere.insert(text.to_owned());
    }

    /// The program's own code.
    pub fn program(&mut self, tree: &Rc<Module>) {
        self.start(tree, "__main__", "", false);
    }

    /// A library module.
    pub fn library(&mut self, tree: &Rc<Module>, module: &str, package: &str) {
        self.start(tree, module, package, true);
    }

    fn start(&mut self, tree: &Rc<Module>, module: &str, package: &str, library: bool) {
        let modules = Rc::new(imports(&tree.body, package));
        let scope = Scope { module: module.into(), package: package.into(), library, modules: modules.clone() };
        self.visit_block(tree, &tree.body, &scope, Place::Module, &HashMap::new());
    }

    /// `module` is imported somewhere, whether or not it exists.
    pub fn import(&mut self, module: &str) {
        self.imported.extend(chain(module));
    }

    /// Compiles the waiting functions that are reached by now; reports whether there were any.
    pub fn settle(&mut self, is_module: impl Fn(&str) -> bool) -> bool {
        for (object, name) in std::mem::take(&mut self.through) {
            if self.imported.contains(&object) || is_module(&object) {
                self.within.insert((object, name));
            } else {
                self.anywhere.insert(name);
            }
        }
        loop {
            let copied: Vec<_> = self
                .copies
                .iter()
                .flat_map(|(to, from)| self.within.iter().filter(move |(m, _)| m == to).map(move |(_, n)| (from.clone(), n.clone())))
                .collect();
            let before = self.within.len();
            self.within.extend(copied);
            let linked: Vec<_> = self.links.iter().filter(|(to, _)| self.mentions(&to.0, &to.1)).map(|(_, from)| from.clone()).collect();
            self.within.extend(linked);
            if before == self.within.len() {
                break;
            }
        }
        let (reached, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting).into_iter().partition(|w| self.reaches(w));
        self.waiting = rest;
        let reached_any = !reached.is_empty();
        for w in reached {
            if let Some(def) = find_def(&w.root.body, w.key) {
                let scope = w.scope.clone();
                self.visit_function(&w.root, def, &scope);
            }
        }
        reached_any
    }

    /// Whether a global of `module` is used.
    fn mentions(&self, module: &str, name: &str) -> bool {
        let has = |set: &HashSet<(String, String)>, module: &str| set.contains(&(module.to_owned(), name.to_owned()));
        has(&self.within, module) || has(&self.texts, module) || has(&self.texts, "__main__")
    }

    fn reaches(&self, w: &Waiting) -> bool {
        let (name, module) = (w.name.as_str(), &*w.scope.module);
        if let Some(class) = &w.class {
            if !self.mentions(module, class) && !self.open_classes.contains(&(module.to_owned(), class.clone())) {
                return false;
            }
        }
        if w.method && self.protocols.contains(name) && name != "__annotate__" {
            return true;
        }
        self.mentions(module, name)
            || self.affixes.iter().any(|a| matches_affix(a, name))
            || ((w.method || name == "__annotate__") && self.anywhere.contains(name))
    }

    /// The module an expression names, through the imports of the function and of the module.
    fn module_of(&self, e: &Expr, scope: &Scope, locals: &HashMap<String, String>) -> Option<String> {
        match &e.kind {
            ExprKind::Name { id, .. } => locals.get(&**id).or_else(|| scope.modules.get(&**id)).cloned(),
            ExprKind::Attribute { value, attr, .. } => self.module_of(value, scope, locals).map(|m| format!("{m}.{attr}")),
            _ => None,
        }
    }

    fn visit_block(&mut self, root: &Rc<Module>, body: &[Stmt], scope: &Scope, place: Place, locals: &HashMap<String, String>) {
        for s in body {
            self.stmt(root, s, scope, place, locals);
        }
    }

    fn visit_function(&mut self, root: &Rc<Module>, f: &FunctionDef, scope: &Scope) {
        if !self.seen.insert(super::def_key(f)) {
            return;
        }
        let locals = imports(&f.body, &scope.package);
        self.visit_block(root, &f.body, scope, Place::Function, &locals);
    }

    fn stmt(&mut self, root: &Rc<Module>, s: &Stmt, scope: &Scope, place: Place, locals: &HashMap<String, String>) {
        match &s.kind {
            StmtKind::Import(names) => {
                for a in names {
                    self.requests.push(Request { package: scope.package.to_string(), name: a.name.to_string(), level: 0, from: vec![] });
                }
            }
            StmtKind::ImportFrom { module, names, level } => {
                let name = module.as_deref().unwrap_or("").to_owned();
                let target = resolve(Some(&*scope.package), &name, *level).unwrap_or_default();
                let from: Vec<String> = names.iter().map(|a| a.name.to_string()).filter(|n| n != "*").collect();
                if names.iter().any(|a| &*a.name == "*") {
                    self.copies.insert((scope.module.to_string(), target.clone()));
                }
                for a in names.iter().filter(|a| &*a.name != "*") {
                    let item = (target.clone(), a.name.to_string());
                    match &a.asname {
                        Some(alias) if place == Place::Module => {
                            self.links.insert((scope.module.to_string(), alias.to_string()), item);
                        }
                        _ => {
                            self.within.insert(item);
                        }
                    }
                }
                self.requests.push(Request { package: scope.package.to_string(), name, level: *level, from });
            }
            StmtKind::FunctionDef(f) => {
                for d in &f.decorators {
                    self.expr(d, scope, locals, true, false);
                }
                self.arguments(&f.args, scope, locals);
                if let Some(r) = &f.returns {
                    self.expr(r, scope, locals, true, false);
                }
                self.define(root, f, scope, place);
            }
            StmtKind::ClassDef(c) => {
                for d in &c.decorators {
                    self.expr(d, scope, locals, true, false);
                }
                for b in &c.bases {
                    self.expr(b, scope, locals, true, false);
                }
                for k in &c.keywords {
                    self.expr(&k.value, scope, locals, true, false);
                }
                if place == Place::Module && !plain_class(c) {
                    self.open_classes.insert((scope.module.to_string(), c.name.to_string()));
                }
                let class_place = Place::Class { name: &c.name, top: place == Place::Module };
                self.visit_block(root, &c.body, scope, class_place, &HashMap::new());
            }
            StmtKind::Return(v) => {
                if let Some(v) = v {
                    self.expr(v, scope, locals, true, false);
                }
            }
            StmtKind::Delete(ts) => {
                for t in ts {
                    self.expr(t, scope, locals, true, false);
                }
            }
            StmtKind::Assign { targets, value } => {
                let label = targets.iter().any(|t| matches!(&t.kind, ExprKind::Name { id, .. } if matches!(&**id, "__all__" | "__module__" | "__qualname__")));
                self.expr(value, scope, locals, !label, false);
                for t in targets {
                    self.target(t, scope, locals);
                }
            }
            StmtKind::AugAssign { target, value, .. } => {
                self.expr(target, scope, locals, true, false);
                self.expr(value, scope, locals, true, false);
            }
            StmtKind::AnnAssign { target, annotation, value, .. } => {
                self.target(target, scope, locals);
                self.expr(annotation, scope, locals, true, false);
                if let Some(v) = value {
                    self.expr(v, scope, locals, true, false);
                }
            }
            StmtKind::For { target, iter, body, orelse, .. } => {
                self.target(target, scope, locals);
                self.expr(iter, scope, locals, true, false);
                self.visit_block(root, body, scope, place, locals);
                self.visit_block(root, orelse, scope, place, locals);
            }
            StmtKind::While { test, body, orelse } => {
                self.expr(test, scope, locals, true, false);
                self.visit_block(root, body, scope, place, locals);
                self.visit_block(root, orelse, scope, place, locals);
            }
            StmtKind::If { test, body, orelse } => {
                self.expr(test, scope, locals, true, false);
                if !(scope.library && place == Place::Module && is_main_guard(test)) {
                    self.visit_block(root, body, scope, place, locals);
                }
                self.visit_block(root, orelse, scope, place, locals);
            }
            StmtKind::With { items, body, .. } => {
                for it in items {
                    self.expr(&it.context_expr, scope, locals, true, false);
                    if let Some(t) = &it.optional_vars {
                        self.target(t, scope, locals);
                    }
                }
                self.visit_block(root, body, scope, place, locals);
            }
            StmtKind::Try { body, handlers, orelse, finalbody, .. } => {
                self.visit_block(root, body, scope, place, locals);
                for h in handlers {
                    if let Some(t) = &h.typ {
                        self.expr(t, scope, locals, true, false);
                    }
                    self.visit_block(root, &h.body, scope, place, locals);
                }
                self.visit_block(root, orelse, scope, place, locals);
                self.visit_block(root, finalbody, scope, place, locals);
            }
            StmtKind::Match { subject, cases } => {
                self.expr(subject, scope, locals, true, false);
                for c in cases {
                    self.pattern(&c.pattern, scope, locals);
                    if let Some(g) = &c.guard {
                        self.expr(g, scope, locals, true, false);
                    }
                    self.visit_block(root, &c.body, scope, place, locals);
                }
            }
            StmtKind::Raise { exc, cause } => {
                for e in [exc, cause].into_iter().flatten() {
                    self.expr(e, scope, locals, true, false);
                }
            }
            StmtKind::Assert { test, msg } => {
                self.expr(test, scope, locals, true, false);
                if let Some(m) = msg {
                    self.expr(m, scope, locals, true, false);
                }
            }
            StmtKind::Expr(e) => self.expr(e, scope, locals, true, false),
            StmtKind::TypeAlias { value, .. } => self.expr(value, scope, locals, true, false),
            StmtKind::Global(_) | StmtKind::Nonlocal(_) | StmtKind::Pass | StmtKind::Break | StmtKind::Continue => {}
        }
    }

    fn define(&mut self, root: &Rc<Module>, f: &FunctionDef, scope: &Scope, place: Place) {
        let waits = scope.library && matches!(place, Place::Module | Place::Class { .. }) && plain_function(f);
        if !waits {
            self.visit_function(root, f, scope);
            return;
        }
        let (class, method) = match place {
            Place::Class { name, top } => (top.then(|| name.to_owned()), true),
            _ => (None, false),
        };
        self.waiting.push(Waiting {
            root: root.clone(),
            key: super::def_key(f),
            name: f.name.to_string(),
            scope: scope.clone(),
            class,
            method,
        });
    }

    fn arguments(&mut self, args: &crate::ast::Arguments, scope: &Scope, locals: &HashMap<String, String>) {
        for d in args.defaults.iter().chain(args.kw_defaults.iter().flatten()) {
            self.expr(d, scope, locals, true, false);
        }
    }

    fn target(&mut self, t: &Expr, scope: &Scope, locals: &HashMap<String, String>) {
        match &t.kind {
            ExprKind::Name { .. } => {}
            ExprKind::Attribute { value, .. } => self.expr(value, scope, locals, true, false),
            ExprKind::Subscript { value, slice, .. } => {
                self.expr(value, scope, locals, true, false);
                self.expr(slice, scope, locals, true, false);
            }
            ExprKind::Tuple { elts, .. } | ExprKind::List { elts, .. } => {
                for e in elts {
                    self.target(e, scope, locals);
                }
            }
            ExprKind::Starred { value, .. } => self.target(value, scope, locals),
            _ => self.expr(t, scope, locals, true, false),
        }
    }

    fn pattern(&mut self, p: &Pattern, scope: &Scope, locals: &HashMap<String, String>) {
        match p {
            Pattern::MatchValue(e) => self.expr(e, scope, locals, true, false),
            Pattern::MatchSequence(ps) | Pattern::MatchOr(ps) => {
                for x in ps {
                    self.pattern(x, scope, locals);
                }
            }
            Pattern::MatchMapping { keys, patterns, .. } => {
                for k in keys {
                    self.expr(k, scope, locals, true, false);
                }
                for x in patterns {
                    self.pattern(x, scope, locals);
                }
            }
            Pattern::MatchClass { cls, patterns, kwd_patterns, .. } => {
                self.expr(cls, scope, locals, true, false);
                for x in patterns.iter().chain(kwd_patterns.iter()) {
                    self.pattern(x, scope, locals);
                }
            }
            Pattern::MatchAs { pattern: Some(inner), .. } => self.pattern(inner, scope, locals),
            Pattern::MatchSingleton(_) | Pattern::MatchAs { pattern: None, .. } | Pattern::MatchStar(_) => {}
        }
    }

    /// Notes what `e` refers to. `mention` is false for the text of labels, which name nothing.
    fn expr(&mut self, e: &Expr, scope: &Scope, locals: &HashMap<String, String>, mention: bool, joined: bool) {
        match &e.kind {
            ExprKind::Constant(c) => match c {
                Constant::Str(s) => {
                    if mention {
                        self.mention_text(s, &scope.module, joined);
                    }
                }
                Constant::Complex(_) => self.needs.complex = true,
                _ => {}
            },
            ExprKind::Name { id, ctx } => {
                if *ctx != crate::ast::Ctx::Load || locals.contains_key(&**id) {
                    return;
                }
                self.needs.reflecting |= REFLECTIVE.contains(&&**id);
                self.needs.complex |= &**id == "complex";
                self.needs.names.insert(id.to_string());
                self.within.insert((scope.module.to_string(), id.to_string()));
            }
            ExprKind::Attribute { value, attr, ctx } => {
                if *ctx == crate::ast::Ctx::Load {
                    self.needs.names.insert(format!(".{attr}"));
                    if let Some(bits) = regex::flag_value(attr) {
                        self.needs.pattern_flags.insert(bits);
                    }
                    match self.module_of(value, scope, locals) {
                        Some(module) => {
                            self.through.insert((module, attr.to_string()));
                        }
                        None => {
                            self.anywhere.insert(attr.to_string());
                        }
                    }
                }
                self.expr(value, scope, locals, mention, false);
            }
            ExprKind::Call { func, args, keywords } => {
                if let ExprKind::Attribute { attr, .. } = &func.kind {
                    if regex::FUNCTIONS.contains(&&**attr) {
                        if let Some(s) = args.first().and_then(str_of) {
                            self.needs.patterns.insert(s.to_owned());
                        }
                    }
                }
                self.expr(func, scope, locals, mention, false);
                for a in args {
                    self.expr(a, scope, locals, mention, false);
                }
                for k in keywords {
                    self.expr(&k.value, scope, locals, mention, false);
                }
            }
            ExprKind::BinOp { left, op, right } => {
                let join = *op == BinOp::Add;
                self.expr(left, scope, locals, mention, join);
                self.expr(right, scope, locals, mention, false);
            }
            ExprKind::JoinedStr(parts) => {
                for p in parts {
                    self.expr(p, scope, locals, mention, true);
                }
            }
            ExprKind::Lambda { args, body } => {
                self.arguments(args, scope, locals);
                self.expr(body, scope, &HashMap::new(), mention, false);
            }
            ExprKind::ListComp { elt, generators } | ExprKind::SetComp { elt, generators } | ExprKind::GeneratorExp { elt, generators } => {
                self.expr(elt, scope, locals, mention, false);
                self.generators(generators, scope, locals);
            }
            ExprKind::DictComp { key, value, generators } => {
                self.expr(key, scope, locals, mention, false);
                self.expr(value, scope, locals, mention, false);
                self.generators(generators, scope, locals);
            }
            ExprKind::BoolOp { values, .. } => {
                for v in values {
                    self.expr(v, scope, locals, mention, false);
                }
            }
            ExprKind::NamedExpr { target, value } => {
                self.expr(target, scope, locals, mention, false);
                self.expr(value, scope, locals, mention, false);
            }
            ExprKind::UnaryOp { operand, .. } | ExprKind::Await(operand) | ExprKind::YieldFrom(operand) | ExprKind::Starred { value: operand, .. } => {
                self.expr(operand, scope, locals, mention, false)
            }
            ExprKind::IfExp { test, body, orelse } => {
                for x in [test, body, orelse] {
                    self.expr(x, scope, locals, mention, false);
                }
            }
            ExprKind::Dict { keys, values } => {
                for k in keys.iter().flatten() {
                    self.expr(k, scope, locals, mention, false);
                }
                for v in values {
                    self.expr(v, scope, locals, mention, false);
                }
            }
            ExprKind::Set(elts) | ExprKind::List { elts, .. } | ExprKind::Tuple { elts, .. } | ExprKind::TemplateStr(elts) => {
                for x in elts {
                    self.expr(x, scope, locals, mention, false);
                }
            }
            ExprKind::Yield(v) => {
                if let Some(v) = v {
                    self.expr(v, scope, locals, mention, false);
                }
            }
            ExprKind::Compare { left, comparators, .. } => {
                self.expr(left, scope, locals, mention, false);
                for c in comparators {
                    self.expr(c, scope, locals, mention, false);
                }
            }
            ExprKind::Subscript { value, slice, .. } => {
                self.expr(value, scope, locals, mention, false);
                self.expr(slice, scope, locals, mention, false);
            }
            ExprKind::Slice { lower, upper, step } => {
                for x in [lower, upper, step].into_iter().flatten() {
                    self.expr(x, scope, locals, mention, false);
                }
            }
            ExprKind::FormattedValue { value, format_spec, .. } | ExprKind::Interpolation { value, format_spec, .. } => {
                self.expr(value, scope, locals, mention, false);
                if let Some(s) = format_spec {
                    self.expr(s, scope, locals, mention, true);
                }
            }
        }
    }

    fn generators(&mut self, generators: &[crate::ast::Comprehension], scope: &Scope, locals: &HashMap<String, String>) {
        for g in generators {
            self.target(&g.target, scope, locals);
            self.expr(&g.iter, scope, locals, true, false);
            for c in &g.ifs {
                self.expr(c, scope, locals, true, false);
            }
        }
    }
}

/// `__name__ == "__main__"`, the guard of a script's main block.
fn is_main_guard(test: &Expr) -> bool {
    match &test.kind {
        ExprKind::Compare { left, comparators, .. } => {
            matches!(&left.kind, ExprKind::Name { id, .. } if &**id == "__name__")
                && comparators.first().and_then(str_of) == Some("__main__")
        }
        _ => false,
    }
}
