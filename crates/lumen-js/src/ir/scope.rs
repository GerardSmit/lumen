//! Which variables closures share, and which can be read before they are set.
//!
//! The walk visits a program in the order the compiler writes it, so "before" means the same here
//! as there. Scopes are known by the syntax node that opens them.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::*;
use crate::interpreter::{collect_hoist_ops, hoisted_names, pattern_idents, unwrap_export};

pub(super) const THIS: &str = "this";
pub(super) const NEW_TARGET: &str = "new.target";
/// The object a derived constructor starts with, which `super(...)` passes to its parent.
pub(super) const RECEIVER: &str = "%receiver";
pub(super) const ARGUMENTS: &str = "arguments";
pub(super) const DEFAULT: &str = "*default*";
/// The object of a `with` statement.
pub(super) const WITH: &str = "%with";
/// The object literal whose parent `super` means.
pub(super) const HOME: &str = "%home";
/// The prototype object of a class, and the class.
pub(super) const PROTOTYPE: &str = "%prototype";
pub(super) const CLASS: &str = "%class";
/// What a class extends.
pub(super) const PARENT: &str = "%parent";
/// The function that defines the fields of an instance.
pub(super) const FIELDS: &str = "%fields";
/// What decorators of a class left to run on every instance, and on the class.
pub(super) const INITIALIZERS: &str = "%initializers";
pub(super) const CLASS_INITIALIZERS: &str = "%class-initializers";
/// The object that decorators of a class share.
pub(super) const METADATA: &str = "%metadata";

/// What opens a scope. A node and its first child can have one address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Opens { Module, Function, Body, Name, Block, Loop, Catch, Class, Fields, Static, Home, With }

pub(super) type Node = *const ();
pub(super) type Id = (Opens, Node);

pub(super) fn node<T: ?Sized>(n: &T) -> Node { (n as *const T).cast() }
pub(super) fn id<T: ?Sized>(opens: Opens, n: &T) -> Id { (opens, node(n)) }

/// The computed key of a class member, evaluated once.
pub(super) fn key_name(member: usize) -> String { format!("%key{member}") }
/// The functions that decorators put between the initial value of a member and the member.
pub(super) fn transforms_name(member: usize) -> String { format!("%transforms{member}") }

#[derive(Default)]
pub(super) struct Facts {
    shared: HashSet<(Id, String)>,
    early: HashSet<(Id, String)>,
    /// Programs in constant text, by the arguments they are written in.
    pub texts: HashMap<Node, Text>,
    /// Variables that `eval` adds to a function.
    pub evaluated: HashMap<Id, Vec<String>>,
    /// The program writes an integer of any size.
    pub big: bool,
    /// Source position and reason of everything that cannot be compiled.
    pub errors: Vec<(u32, String)>,
    /// Variables the program assigns after their declaration, and those of them a closure assigns.
    assigned: HashSet<(Id, String)>,
    assigned_inside: HashSet<(Id, String)>,
    /// Functions, by their scope, whose `arguments` something writes or hands on, so that it can
    /// change other than through their parameters.
    exposed: HashSet<Id>,
    /// Variables something names before they have the value they keep.
    loose: HashSet<(Id, String)>,
    /// Functions that nothing can call before their declaration, in the statements of a function.
    late: HashSet<Node>,
}

#[derive(Clone)]
pub(super) enum Text {
    Program { body: Rc<Vec<Stmt>>, strict: bool },
    Function(Rc<Function>),
    /// The text is not a program.
    Malformed(String),
}

impl Facts {
    /// A closure uses the variable.
    pub fn shared(&self, scope: Id, name: &str) -> bool { self.shared.contains(&(scope, name.to_string())) }
    /// Something can read the variable before its declaration ran.
    pub fn early(&self, scope: Id, name: &str) -> bool { self.early.contains(&(scope, name.to_string())) }
    /// Something assigns the variable after its declaration ran, `inside` a closure.
    pub fn assigned(&self, scope: Id, name: &str, inside: bool) -> bool {
        let key = (scope, name.to_string());
        if inside { self.assigned_inside.contains(&key) } else { self.assigned.contains(&key) }
    }
    /// The variable has one value for as long as anything names it.
    pub fn constant(&self, scope: Id, name: &str) -> bool {
        let key = (scope, name.to_string());
        scope.0 != Opens::Module && !self.loose.contains(&key) && !self.assigned.contains(&key)
    }
    /// Closures share the variable itself, not only the value it always has.
    pub fn celled(&self, scope: Id, name: &str) -> bool { self.shared(scope, name) && !self.constant(scope, name) }
    /// The function is created where it is declared, not with the function around it.
    pub fn late(&self, f: &Function) -> bool { self.late.contains(&node(f)) }
    /// The `arguments` of the function is written or handed on.
    pub fn exposed(&self, scope: Id) -> bool { self.exposed.contains(&scope) }
}

/// Whether the expression is `arguments`.
fn is_arguments(e: &Expr) -> bool {
    match e {
        Expr::Paren(e) => is_arguments(e),
        Expr::Ident(n) => n == ARGUMENTS,
        _ => false,
    }
}

/// Whether the expression is a property of `arguments`.
fn in_arguments(e: &Expr) -> bool {
    match e {
        Expr::Paren(e) => in_arguments(e),
        Expr::Member { obj, .. } | Expr::Index { obj, .. } => is_arguments(obj),
        _ => false,
    }
}

/// The variables of the body of a function that are others than the parameters, or `arguments`, of the
/// same name: a closure among the parameters keeps those.
pub(super) fn shadowed(f: &Function) -> Vec<String> {
    let closes = &mut |e: &Expr| matches!(e, Expr::Func(_) | Expr::Class(_));
    if !f.params.iter().any(|p| any_in_pattern(&p.pattern, closes) || p.default.as_deref().is_some_and(|e| any(e, closes))) { return vec![]; }
    let mut names = parameter_names(f);
    if !f.is_arrow && f.scan_flags() & SCAN_ARGUMENTS != 0 { names.push(ARGUMENTS.into()); }
    let hoisted = hoisted_names(&collect_hoist_ops(&f.body(), f.is_strict, &names));
    names.retain(|n| hoisted.contains(n));
    names
}

/// The names a statement list declares for its block, functions aside.
pub(super) fn lexical_names<'a>(stmts: impl IntoIterator<Item = &'a Stmt>) -> Vec<(String, DeclKind)> {
    let mut out = Vec::new();
    for stmt in stmts {
        match unwrap_export(stmt) {
            Stmt::VarDecl { kind, decls } if *kind != DeclKind::Var => declared(*kind, decls, &mut out),
            Stmt::ClassDecl(c) => out.push((c.name.clone().unwrap_or_else(|| DEFAULT.into()), DeclKind::Let)),
            Stmt::Expr(_) if matches!(stmt, Stmt::ExportDefault(_)) => out.push((DEFAULT.into(), DeclKind::Const)),
            _ => {}
        }
    }
    out
}

pub(super) fn declared(kind: DeclKind, decls: &[(Pattern, Option<Expr>)], out: &mut Vec<(String, DeclKind)>) {
    for (pattern, _) in decls { out.extend(names_in(pattern).into_iter().map(|n| (n, kind))); }
}

pub(super) fn names_in(pattern: &Pattern) -> Vec<String> {
    let mut names = Vec::new();
    pattern_idents(pattern, &mut names);
    names
}

pub(super) fn unlabeled(mut stmt: &Stmt) -> &Stmt {
    while let Stmt::Labeled { body, .. } = stmt { stmt = body; }
    stmt
}

/// The functions a block declares.
pub(super) fn block_functions<'a>(stmts: impl IntoIterator<Item = &'a Stmt>) -> Vec<Rc<Function>> {
    stmts.into_iter().filter_map(|s| match unlabeled(s) { Stmt::FuncDecl(f) if f.name.is_some() => Some(f.clone()), _ => None }).collect()
}

/// Every name the parameters bind.
pub(super) fn parameter_names(f: &Function) -> Vec<String> { f.params.iter().flat_map(|p| names_in(&p.pattern)).collect() }

/// The constructor a class spells out.
pub(super) fn constructor(class: &Class) -> Option<&Rc<Function>> {
    class.members.iter().find(|m| m.kind == MemberKind::Constructor).and_then(|m| m.func.as_ref())
}

/// Whether an initializer gives instances this member.
pub(super) fn is_instance_field(m: &ClassMember) -> bool {
    !m.is_static && matches!(m.kind, MemberKind::Field | MemberKind::Accessor)
}

/// The fields of the instances of `class` and their initializers, if each is an ordinary property
/// with a written name and nothing else happens to an instance before the constructor's body.
pub(super) fn plain_fields(class: &Class) -> Option<Rc<[(Rc<str>, Option<Expr>)]>> {
    if is_decorated(class) || class.members.iter().any(needs_brand) { return None; }
    class.members.iter().filter(|m| is_instance_field(m)).map(|m| {
        let key: Rc<str> = match &m.key {
            PropKey::Ident(n) if !n.starts_with('#') => n.as_str().into(),
            PropKey::Str(s) => s.clone(),
            PropKey::Num(n) => super::number_text(*n).into(),
            _ => return None,
        };
        (m.kind == MemberKind::Field).then(|| (key, m.value.clone()))
    }).collect()
}

/// What a private name stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Private {
    /// An entry of each object that has it. The variable of the name holds its key.
    Field,
    /// A function in the variable of the name.
    Method,
    /// A getter in the variable of the name and a setter in [`setter_var`], as far as there are any.
    Accessor { get: bool, set: bool },
}

/// The variable that says what the private name `name` stands for while a class evaluation lasts.
pub(super) fn private_var(name: &str) -> String { format!("%private{name}") }
pub(super) fn setter_var(name: &str) -> String { format!("%set{name}") }
/// The variable with the key that every object with the private method or accessor `name` has.
pub(super) fn brand_var(name: &str) -> String { format!("%brand{name}") }
/// The names of these keys: what stamps the instances of a class, and what stamps the class.
pub(super) const BRAND: &str = "%instance";
pub(super) const STATIC_BRAND: &str = "%static";
/// The parameter that hands the arguments of a constructor on as they are.
pub(super) const PASSED: &str = crate::eval::DEFAULT_CTOR_ARGS;

/// The private name a member declares.
pub(super) fn private_name(m: &ClassMember) -> Option<&str> {
    match &m.key { PropKey::Ident(n) if n.starts_with('#') => Some(n), _ => None }
}

/// Whether objects need the brand of the class for this private member, because the class keeps it.
pub(super) fn needs_brand(m: &ClassMember) -> bool {
    matches!(m.kind, MemberKind::Method | MemberKind::Get | MemberKind::Set | MemberKind::Accessor) && private_name(m).is_some()
}

/// The private names of a class and whether they are static: the brands, then the names its members
/// declare and the backing fields of its accessors.
pub(super) fn private_names(class: &Class) -> Vec<(String, Private, bool)> {
    let mut out: Vec<(String, Private, bool)> = Vec::new();
    for (name, is_static) in [(BRAND, false), (STATIC_BRAND, true)] {
        if class.members.iter().any(|m| needs_brand(m) && m.is_static == is_static) { out.push((name.into(), Private::Field, is_static)); }
    }
    for (i, m) in class.members.iter().enumerate() {
        if m.kind == MemberKind::Accessor { out.push((accessor_name(i), Private::Field, m.is_static)); }
        let Some(name) = private_name(m) else { continue };
        let (get, set) = match m.kind {
            MemberKind::Method => {
                out.push((name.into(), Private::Method, m.is_static));
                continue;
            }
            MemberKind::Get => (true, false),
            MemberKind::Set => (false, true),
            MemberKind::Accessor => (true, true),
            _ => {
                out.push((name.into(), Private::Field, m.is_static));
                continue;
            }
        };
        match out.iter_mut().find(|(n, ..)| n == name) {
            Some((_, Private::Accessor { get: g, set: s }, _)) => (*g, *s) = (*g || get, *s || set),
            _ => out.push((name.into(), Private::Accessor { get, set }, m.is_static)),
        }
    }
    out
}

/// The private name of the field behind the accessor at `member`.
pub(super) fn accessor_name(member: usize) -> String { format!("%accessor{member}") }

/// The variables that a private name of this kind has.
pub(super) fn private_vars(name: &str, kind: Private) -> Vec<String> {
    match kind {
        Private::Field => vec![private_var(name)],
        Private::Method => vec![private_var(name), brand_var(name)],
        Private::Accessor { .. } => vec![private_var(name), setter_var(name), brand_var(name)],
    }
}

pub(super) fn is_decorated(class: &Class) -> bool {
    !class.decorators.is_empty() || class.members.iter().any(|m| !m.decorators.is_empty())
}

/// The scope that names an object literal for `super` in its methods.
pub(super) fn object_home(props: &[PropDef]) -> Option<Id> {
    let methods: Vec<_> = props.iter().filter_map(|p| match p {
        PropDef::Method { func, .. } | PropDef::Getter { func, .. } | PropDef::Setter { func, .. } => Some(func),
        _ => None,
    }).collect();
    let first = methods.first().map(|f| id(Opens::Home, &***f));
    if methods.iter().any(|f| f.may_use_home()) { first } else { None }
}

/// The text an expression always has.
pub(super) fn constant_text(e: &Expr) -> Option<String> {
    match e {
        Expr::Str(s) => Some(s.to_string()),
        Expr::Paren(e) | Expr::ToStr(e) => constant_text(e),
        Expr::Binary { op: "+", left, right } => Some(constant_text(left)? + &constant_text(right)?),
        _ => None,
    }
}

/// Whether evaluating `e` can change the variable `name` of this function.
pub(super) fn assigns(e: &Expr, name: &str) -> bool {
    any(e, &mut |e| match e {
        Expr::Assign { target, .. } | Expr::Update { arg: target, .. } => {
            any(target, &mut |t| matches!(t, Expr::Ident(n) if n == name))
        }
        Expr::Class(c) => c.members.iter().any(|m| m.kind == MemberKind::StaticBlock),
        Expr::Call { callee, .. } => matches!(&**callee, Expr::Ident(n) if n == "eval"),
        _ => false,
    })
}

struct Scope {
    id: Id,
    function: usize,
    /// Whether each name is set.
    names: HashMap<String, bool>,
    /// A declaration here can be skipped, so its name is never known to be set.
    skips: bool,
    /// The names that got their first value.
    settled: HashSet<String>,
    /// The functions declared once among the statements of a function, and by nothing else.
    functions: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Scan {
    pub facts: Facts,
    scopes: Vec<Scope>,
    /// The running functions, innermost last.
    functions: Vec<usize>,
    count: usize,
    strict: Vec<bool>,
    /// `Facts::late` is known.
    placed: bool,
    /// Every use of a name of `Scope::functions`, in order.
    mentions: Vec<(Id, String)>,
}

impl Scan {
    /// A scan after `first`, which found names and functions that it could not take into account.
    pub fn again(first: Facts) -> Scan {
        let mut scan = Scan { placed: true, ..Scan::default() };
        // A function that `eval` declares can replace one of the program.
        if first.evaluated.is_empty() { scan.facts.late = first.late; }
        scan.facts.texts = first.texts;
        scan.facts.evaluated = first.evaluated;
        scan
    }

    /// Whether the facts found leave out what only [`Scan::again`] knows.
    pub fn incomplete(&self) -> bool { !self.placed && !(self.facts.evaluated.is_empty() && self.facts.late.is_empty()) }

    fn open(&mut self, id: Id, names: impl IntoIterator<Item = (String, bool)>) {
        let function = self.here();
        let mut scope = Scope { id, function, names: HashMap::new(), skips: false, settled: HashSet::new(), functions: HashSet::new() };
        for (name, set) in names { *scope.names.entry(name).or_default() |= set; }
        self.scopes.push(scope);
    }
    fn close(&mut self) { self.scopes.pop(); }
    fn enter(&mut self, strict: bool) {
        self.count += 1;
        self.functions.push(self.count);
        self.strict.push(strict);
    }
    fn exit(&mut self) {
        self.functions.pop();
        self.strict.pop();
    }
    fn here(&self) -> usize { self.functions.last().copied().unwrap_or(0) }

    fn refer(&mut self, name: &str) {
        let here = self.here();
        for scope in self.scopes.iter().rev() {
            if scope.id.0 == Opens::With && scope.function != here { self.facts.shared.insert((scope.id, WITH.into())); }
            let Some(&set) = scope.names.get(name) else { continue };
            let found = (scope.id, name.to_string());
            if !set { self.facts.early.insert(found.clone()); }
            if !scope.settled.contains(name) { self.facts.loose.insert(found.clone()); }
            if scope.functions.contains(name) { self.mentions.push(found.clone()); }
            if scope.function != here { self.facts.shared.insert(found); }
            return;
        }
    }

    /// Something uses the private name `name`.
    fn private(&mut self, name: &str) {
        for var in private_vars(name, Private::Accessor { get: true, set: true }) { self.refer(&var); }
    }

    /// `name` of the innermost scope has its first value.
    fn settle(&mut self, name: &str) {
        if let Some(scope) = self.scopes.last_mut() { scope.settled.insert(name.into()); }
    }

    /// The scope that declares `name` and the function it belongs to.
    fn declaring(&self, name: &str) -> Option<(Id, usize)> {
        self.scopes.iter().rev().find(|s| s.names.contains_key(name)).map(|s| (s.id, s.function))
    }

    /// The program assigns `name`.
    fn wrote(&mut self, name: &str) {
        let Some((at, function)) = self.declaring(name) else { return };
        let key = (at, name.to_string());
        if function != self.here() { self.facts.assigned_inside.insert(key.clone()); }
        self.facts.assigned.insert(key);
    }

    /// The `arguments` in reach can change other than through the parameters.
    fn expose(&mut self) {
        if let Some((at, _)) = self.declaring(ARGUMENTS) { self.facts.exposed.insert(at); }
    }

    /// An assignment to `target` other than to a pattern.
    fn assigning(&mut self, target: &Expr) {
        match target {
            Expr::Paren(e) => self.assigning(e),
            Expr::Ident(n) => self.wrote(n),
            e if in_arguments(e) => self.expose(),
            _ => {}
        }
    }

    /// The declaration of `name` ran.
    fn set(&mut self, name: &str) {
        if let Some(scope) = self.scopes.iter_mut().rev().find(|s| s.names.contains_key(name)) {
            if !scope.skips {
                scope.names.insert(name.into(), true);
                scope.settled.insert(name.into());
            }
        }
    }

    /// A module, or a script whose variables are those of the program. `published` are the names
    /// that others read.
    pub fn module(&mut self, body: &Vec<Stmt>, strict: bool, published: impl Iterator<Item = String>) {
        self.enter(strict);
        let at = id(Opens::Module, body);
        self.facts.shared.extend(published.map(|n| (at, n)));
        self.open(at, [(THIS.to_string(), true)]);
        self.body(body, strict, &[]);
        self.close();
        self.exit();
    }

    /// The statements of a function or module, in the scope that is open.
    fn body(&mut self, body: &[Stmt], strict: bool, params: &[String]) {
        let Some(at) = self.scopes.len().checked_sub(1) else { return };
        let scope = self.scopes[at].id;
        let (mut functions, mut others) = (Vec::new(), HashSet::<String>::new());
        for op in collect_hoist_ops(body, strict, params) {
            let (name, f) = match op {
                HoistOp::Var(n) | HoistOp::VarForce(n) => (n, None),
                HoistOp::AnnexB(n, _) => {
                    // Its block sets the variable each time it runs.
                    self.facts.loose.insert((scope, n.clone()));
                    (n, None)
                }
                HoistOp::Fn(n, f) => (n, Some(f)),
            };
            self.scopes[at].names.insert(name.clone(), true);
            match f {
                Some(f) => {
                    if functions.iter().any(|(n, _)| *n == name) { others.insert(name.clone()); }
                    functions.push((name, f));
                }
                None => { others.insert(name); }
            }
        }
        others.extend(params.iter().cloned());
        for (name, _) in &functions {
            if others.contains(name) {
                self.facts.loose.insert((scope, name.clone()));
            } else if scope.0 != Opens::Module {
                self.scopes[at].functions.insert(name.clone());
            }
        }
        for name in self.facts.evaluated.get(&self.scopes[at].id).cloned().unwrap_or_default() {
            self.scopes[at].names.insert(name, true);
        }
        for (name, _) in lexical_names(body) { self.scopes[at].names.entry(name).or_insert(false); }
        let mut spans = HashMap::new();
        for (name, f) in &functions {
            if self.placed && self.facts.late(f) { continue; }
            let from = self.mentions.len();
            self.function(f);
            self.settle(name);
            spans.insert(name.as_str(), from..self.mentions.len());
        }
        // The functions of this body that can have been called.
        let mut called: HashSet<String> = HashSet::new();
        for s in body {
            let from = self.mentions.len();
            match s {
                Stmt::FuncDecl(f) if self.placed && self.facts.late(f) => {
                    self.function(f);
                    f.name.iter().for_each(|n| self.settle(n));
                }
                Stmt::FuncDecl(f) if !self.placed => {
                    let name = f.name.as_deref().unwrap_or(DEFAULT);
                    if self.scopes[at].functions.contains(name) && !called.contains(name) { self.facts.late.insert(node(&**f)); }
                }
                Stmt::VarDecl { kind: DeclKind::Var, decls } => self.variables(decls),
                s => self.stmt(s),
            }
            if self.placed { continue; }
            let mut work = vec![from..self.mentions.len()];
            while let Some(span) = work.pop() {
                for (at, name) in &self.mentions[span] {
                    if *at == scope && called.insert(name.clone()) { work.extend(spans.get(name.as_str()).cloned()); }
                }
            }
        }
    }

    /// `var` among the statements of a function: the first value of a variable is no assignment.
    fn variables(&mut self, decls: &[(Pattern, Option<Expr>)]) {
        for (pattern, value) in decls {
            let Some(v) = value else { continue };
            self.expr(v);
            let names = names_in(pattern);
            let known = self.scopes.last().is_none_or(|s| names.iter().any(|n| s.settled.contains(n)));
            self.pattern(pattern, known);
            if !known { names.iter().for_each(|n| self.settle(n)); }
        }
    }

    fn function(&mut self, f: &Rc<Function>) { self.function_with(f, false) }

    fn function_with(&mut self, f: &Rc<Function>, derived: bool) {
        let own = f.name.as_ref().filter(|_| f.is_fn_expr && !f.is_arrow);
        if let Some(name) = own { self.open(id(Opens::Name, &**f), [(name.clone(), true)]); }
        self.enter(f.is_strict);
        let mut names = Vec::new();
        if !f.is_arrow {
            names.extend([(THIS.to_string(), !derived), (NEW_TARGET.to_string(), true)]);
            if derived { names.push((RECEIVER.to_string(), true)); }
            if f.scan_flags() & SCAN_ARGUMENTS != 0 { names.push((ARGUMENTS.to_string(), true)); }
        }
        let params = parameter_names(f);
        // A default value or pattern can read a parameter that has no value yet.
        let plain = f.params.iter().all(|p| p.default.is_none() && matches!(p.pattern, Pattern::Ident(_)));
        names.extend(params.iter().map(|n| (n.clone(), plain)));
        self.open(id(Opens::Function, &**f), names);
        if !f.is_arrow {
            if !derived { self.settle(THIS); }
            self.settle(NEW_TARGET);
            self.settle(ARGUMENTS);
        }
        for p in &f.params {
            if let Some(d) = &p.default { self.expr(d); }
            self.pattern(&p.pattern, false);
            names_in(&p.pattern).iter().for_each(|n| self.set(n));
        }
        let own_names = shadowed(f);
        if own_names.is_empty() {
            self.body(&f.body(), f.is_strict, &params);
        } else {
            self.open(id(Opens::Body, &**f), own_names.iter().map(|n| (n.clone(), true)));
            own_names.iter().for_each(|n| self.settle(n));
            self.body(&f.body(), f.is_strict, &own_names);
            self.close();
        }
        self.close();
        self.exit();
        if own.is_some() { self.close(); }
    }

    /// Open the scope of a statement list and visit the functions it declares.
    fn block<'a>(&mut self, at: Id, stmts: impl IntoIterator<Item = &'a Stmt> + Clone, extra: Vec<String>, skips: bool) {
        let mut names: Vec<_> = lexical_names(stmts.clone()).into_iter().map(|(n, _)| (n, false)).collect();
        let functions = block_functions(stmts);
        names.extend(functions.iter().filter_map(|f| f.name.clone()).chain(extra).map(|n| (n, true)));
        self.open(at, names);
        if let Some(scope) = self.scopes.last_mut() { scope.skips = skips; }
        functions.iter().for_each(|f| self.function(f));
    }

    fn list(&mut self, at: Id, stmts: &[Stmt], extra: Vec<String>) {
        self.block(at, stmts, extra, false);
        stmts.iter().for_each(|s| self.stmt(s));
        self.close();
    }

    fn decls(&mut self, kind: DeclKind, decls: &[(Pattern, Option<Expr>)]) {
        for (pattern, value) in decls {
            if let Some(v) = value { self.expr(v); }
            self.pattern(pattern, kind == DeclKind::Var && value.is_some());
            if kind != DeclKind::Var { names_in(pattern).iter().for_each(|n| self.set(n)); }
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Expr(e) => {
                self.expr(e);
                // A constructor whose own statement calls its parent has a receiver from here on.
                if matches!(e, Expr::Call { callee, .. } if matches!(**callee, Expr::Super)) {
                    let here = self.here();
                    if let Some(scope) = self.scopes.last_mut() {
                        if scope.id.0 == Opens::Function && scope.function == here && scope.names.contains_key(THIS) {
                            scope.names.insert(THIS.into(), true);
                        }
                    }
                }
            }
            Stmt::VarDecl { kind, decls } => self.decls(*kind, decls),
            Stmt::FuncDecl(_) | Stmt::Empty | Stmt::Debugger | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Import(_)
            | Stmt::ExportNamed { .. } | Stmt::ExportAll { .. } => {}
            Stmt::Return(e) => e.iter().for_each(|e| self.expr(e)),
            Stmt::Throw(e) => self.expr(e),
            Stmt::If { test, cons, alt } => {
                self.expr(test);
                self.branch(cons);
                if let Some(a) = alt { self.branch(a); }
            }
            Stmt::Block(body) => self.list(id(Opens::Block, body), body, vec![]),
            Stmt::While { test, body } => {
                self.expr(test);
                self.branch(body);
            }
            Stmt::DoWhile { body, test } => {
                self.branch(body);
                self.expr(test);
            }
            Stmt::For { init, test, update, body } => {
                let mut names = Vec::new();
                if let Some(ForInit::VarDecl { kind, decls }) = init.as_deref() {
                    if *kind != DeclKind::Var { declared(*kind, decls, &mut names); }
                }
                let at = init.as_deref().filter(|_| !names.is_empty()).map(|i| id(Opens::Loop, i));
                if let Some(at) = at { self.open(at, names.into_iter().map(|(n, _)| (n, false))); }
                match init.as_deref() {
                    Some(ForInit::VarDecl { kind, decls }) => self.decls(*kind, decls),
                    Some(ForInit::Expr(e)) => self.expr(e),
                    None => {}
                }
                if let Some(t) = test { self.expr(t); }
                self.branch(body);
                if let Some(u) = update { self.expr(u); }
                if at.is_some() { self.close(); }
            }
            Stmt::ForInOf { decl, left, right, body, .. } => {
                let own = matches!(decl, Some(k) if *k != DeclKind::Var);
                let names = if own { names_in(left) } else { vec![] };
                self.open(id(Opens::Loop, left), names.iter().map(|n| (n.clone(), false)));
                if is_arguments(right) { self.refer(ARGUMENTS) } else { self.expr(right) }
                self.pattern(left, !own);
                names.iter().for_each(|n| self.set(n));
                self.branch(body);
                self.close();
            }
            Stmt::Try { block, handler, finalizer } => {
                self.list(id(Opens::Block, block), block, vec![]);
                if let Some(h) = handler {
                    self.block(id(Opens::Catch, &**h), &h.1, h.0.iter().flat_map(names_in).collect(), false);
                    if let Some(p) = &h.0 {
                        self.pattern(p, false);
                        names_in(p).iter().for_each(|n| self.settle(n));
                    }
                    h.1.iter().for_each(|s| self.stmt(s));
                    self.close();
                }
                if let Some(f) = finalizer { self.list(id(Opens::Block, f), f, vec![]); }
            }
            Stmt::Switch { disc, cases } => {
                self.expr(disc);
                self.block(id(Opens::Block, cases), cases.iter().flat_map(|c| &c.body), vec![], true);
                cases.iter().filter_map(|c| c.test.as_ref()).for_each(|t| self.expr(t));
                cases.iter().flat_map(|c| &c.body).for_each(|s| self.stmt(s));
                self.close();
            }
            Stmt::Labeled { body, .. } => self.branch(body),
            Stmt::With { obj, body } => {
                self.expr(obj);
                self.open(id(Opens::With, obj), []);
                self.branch(body);
                self.close();
            }
            Stmt::ClassDecl(c) => {
                self.class(c);
                self.set(c.name.as_deref().unwrap_or(DEFAULT));
            }
            Stmt::ExportDecl(inner) => self.stmt(inner),
            Stmt::ExportDefault(inner) => {
                self.stmt(inner);
                if matches!(**inner, Stmt::Expr(_)) { self.set(DEFAULT); }
            }
        }
    }

    /// A statement that is the body of another one. A function declared there has its own block.
    fn branch(&mut self, s: &Stmt) {
        if !matches!(s, Stmt::FuncDecl(_)) { return self.stmt(s); }
        self.block(id(Opens::Block, s), [s], vec![], false);
        self.close();
    }

    fn key(&mut self, key: &PropKey) {
        if let PropKey::Computed(e) = key { self.expr(e); }
    }

    /// The expressions in a pattern, and its names when it assigns them.
    fn pattern(&mut self, p: &Pattern, assigns: bool) {
        match p {
            Pattern::Ident(n) => if assigns { self.refer(n); self.wrote(n); },
            Pattern::Array(elems) => for e in elems {
                match e {
                    ArrayPatElem::Hole => {}
                    ArrayPatElem::Elem { pattern, default } => {
                        default.iter().for_each(|d| self.expr(d));
                        self.pattern(pattern, assigns);
                    }
                    ArrayPatElem::Rest(p) => self.pattern(p, assigns),
                }
            },
            Pattern::Object(o) => {
                for p in &o.props {
                    self.key(&p.key);
                    p.default.iter().for_each(|d| self.expr(d));
                    self.pattern(&p.value, assigns);
                }
                if let Some(rest) = &o.rest { self.pattern(rest, assigns); }
            }
            Pattern::Member(e) => match crate::parser::destructuring_target(e) {
                Some(p) if matches!(**e, Expr::Array(_) | Expr::Object(_)) => self.pattern(&p, assigns),
                _ => {
                    if in_arguments(e) { self.expose(); }
                    self.expr(e)
                }
            }
        }
    }

    fn args(&mut self, args: &[ArrayElem]) {
        for a in args {
            match a {
                // Spreading reads the elements.
                ArrayElem::Spread(e) if is_arguments(e) => self.refer(ARGUMENTS),
                ArrayElem::Item(e) | ArrayElem::Spread(e) => self.expr(e),
                ArrayElem::Hole => {}
            }
        }
    }

    /// The arguments of a call that only reads the elements of `arguments` when it is one of them:
    /// `f.apply(this, arguments)`, `x.slice.call(arguments, ...)` and `Array.from(arguments)`.
    fn reading_args(&mut self, callee: &Expr, args: &[ArrayElem]) {
        let at = match callee {
            Expr::Member { prop, .. } if prop == "apply" => Some(1),
            Expr::Member { obj, prop, .. } if prop == "call" && matches!(&**obj, Expr::Member { prop, .. } if prop == "slice") => Some(0),
            Expr::Member { obj, prop, .. } if prop == "from" && matches!(&**obj, Expr::Ident(n) if n == "Array") => Some(0),
            _ => None,
        };
        for (i, a) in args.iter().enumerate() {
            match a {
                ArrayElem::Item(e) if Some(i) == at && is_arguments(e) => self.refer(ARGUMENTS),
                a => self.args(core::slice::from_ref(a)),
            }
        }
    }

    fn declares(&self, name: &str) -> bool { self.scopes.iter().any(|s| s.names.contains_key(name)) }

    /// A program in constant text becomes part of this one.
    fn text(&mut self, args: &Vec<ArrayElem>, pos: u32, evaluates: bool) {
        let at = node(args);
        if self.facts.texts.contains_key(&at) { return self.scan_text(at); }
        // `eval` returns anything that is not text.
        let plain = |e: &Expr| matches!(e, Expr::Num(_) | Expr::Bool(_) | Expr::Null | Expr::Undefined | Expr::Func(_) | Expr::Object(_) | Expr::Array(_));
        if evaluates && args.first().is_none_or(|a| matches!(a, ArrayElem::Item(e) if plain(e))) { return; }
        let parts: Option<Vec<String>> = args.iter()
            .map(|a| match a { ArrayElem::Item(e) => constant_text(e), _ => None })
            .collect();
        let Some(parts) = parts else {
            self.facts.errors.push((pos, "the text of a program must be constant, because a compiled program has no compiler".into()));
            return;
        };
        let strict = self.strict.last().copied().unwrap_or(false);
        let inside = self.declares(NEW_TARGET);
        let parsed = crate::parser::with_eager_bodies(|| {
            if evaluates {
                return crate::parser::parse_script_eval(&parts[0], strict, inside, inside, &[]).map(|body| {
                    let directive = matches!(body.first(), Some(Stmt::Expr(Expr::Str(s))) if &**s == "use strict");
                    Text::Program { body: Rc::new(body), strict: strict || directive }
                });
            }
            let (body, params) = parts.split_last().map_or(("", &[][..]), |(b, p)| (b.as_str(), p));
            let source = format!("(function anonymous({}\n) {{\n{body}\n}})", params.join(","));
            crate::parser::parse_dynamic_function(&source).map(|body| {
                let mut found = None;
                for s in &body {
                    if let Stmt::Expr(e) = s {
                        any(e, &mut |e| { if let Expr::Func(f) = e { found = Some(f.clone()); } found.is_some() });
                    }
                }
                found.map_or(Text::Malformed("not a function".into()), Text::Function)
            })
        });
        let text = parsed.unwrap_or_else(|e| Text::Malformed(e.message));
        if let Text::Program { body, strict: false } = &text {
            let hoisted = hoisted_names(&collect_hoist_ops(body, false, &[]));
            let owner = self.scopes.iter().rev().find(|s| matches!(s.id.0, Opens::Function | Opens::Module));
            if let (Some(owner), false) = (owner, hoisted.is_empty()) {
                self.facts.evaluated.entry(owner.id).or_default().extend(hoisted);
            }
        }
        self.facts.texts.insert(at, text);
        self.scan_text(at);
    }

    fn scan_text(&mut self, at: Node) {
        match self.facts.texts.get(&at).cloned() {
            Some(Text::Program { body, strict }) => {
                let ops = collect_hoist_ops(&body, strict, &[]);
                let names = if strict { hoisted_names(&ops) } else { vec![] };
                let lexical = lexical_names(&*body).into_iter().map(|(n, _)| (n, false));
                self.open(id(Opens::Block, &*body), names.into_iter().map(|n| (n, true)).chain(lexical).collect::<Vec<_>>());
                for op in &ops {
                    if let HoistOp::Fn(n, f) = op {
                        self.refer(n);
                        self.function(f);
                    }
                }
                body.iter().for_each(|s| self.stmt(s));
                self.close();
            }
            Some(Text::Function(f)) => {
                let outer = std::mem::take(&mut self.scopes);
                self.function(&f);
                self.scopes = outer;
            }
            _ => {}
        }
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::BigInt(_) => self.facts.big = true,
            Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Undefined | Expr::Regex { .. }
            | Expr::ImportMeta => {}
            Expr::Ident(n) => {
                // What only reads `arguments` is matched before it gets here.
                if n == ARGUMENTS { self.expose(); }
                self.refer(n)
            }
            Expr::This => self.refer(THIS),
            Expr::NewTarget => self.refer(NEW_TARGET),
            Expr::Super => {
                self.refer(THIS);
                let literal = self.scopes.iter().rev().find_map(|s| {
                    if s.names.contains_key(HOME) { Some(true) } else { s.names.contains_key(PROTOTYPE).then_some(false) }
                });
                match literal {
                    Some(false) => [PROTOTYPE, CLASS].iter().for_each(|n| self.refer(n)),
                    _ => self.refer(HOME),
                }
            }
            Expr::Unary { op: "typeof", arg } if is_arguments(arg) => self.refer(ARGUMENTS),
            Expr::Unary { op: "delete", arg } if in_arguments(arg) => {
                self.expose();
                self.expr(arg);
            }
            Expr::Update { arg, .. } => {
                self.assigning(arg);
                self.expr(arg);
            }
            Expr::Paren(a) | Expr::ToStr(a) | Expr::Await(a) | Expr::OptionalChain(a) | Expr::Unary { arg: a, .. } => self.expr(a),
            Expr::Member { obj, prop, .. } => {
                if prop.starts_with('#') { self.private(prop); }
                if is_arguments(obj) { self.refer(ARGUMENTS) } else { self.expr(obj) }
            }
            Expr::PrivateIn { name, obj } => {
                self.private(name);
                self.expr(obj);
            }
            Expr::Array(list) => self.args(list),
            Expr::Object(props) => {
                let home = object_home(props);
                if let Some(at) = home { self.open(at, [(HOME.to_string(), true)]); }
                for p in props {
                    match p {
                        PropDef::KeyValue { key, value } | PropDef::Cover { key, value } => {
                            self.key(key);
                            self.expr(value);
                        }
                        PropDef::Method { key, func } | PropDef::Getter { key, func } | PropDef::Setter { key, func } => {
                            self.key(key);
                            self.function(func);
                        }
                        PropDef::Spread(e) | PropDef::Proto(e) => self.expr(e),
                    }
                }
                if home.is_some() { self.close(); }
            }
            Expr::Func(f) => self.function(f),
            Expr::Class(c) => self.class(c),
            Expr::Yield { arg, .. } => arg.iter().for_each(|e| self.expr(e)),
            Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::Assign { target, value, .. } => {
                match &**target {
                    t @ (Expr::Array(_) | Expr::Object(_)) => match crate::parser::destructuring_target(t) {
                        Some(p) => self.pattern(&p, true),
                        None => self.expr(t),
                    },
                    t => {
                        self.assigning(t);
                        self.expr(t);
                    }
                }
                self.expr(value);
            }
            Expr::Cond { test, cons, alt } => {
                self.expr(test);
                self.expr(cons);
                self.expr(alt);
            }
            Expr::Call { callee, args, pos, .. } => {
                match &**callee {
                    Expr::Super => [THIS, NEW_TARGET, RECEIVER, PROTOTYPE, CLASS, PARENT, FIELDS].iter().for_each(|n| self.refer(n)),
                    Expr::Ident(n) if n == "eval" && !self.declares(n) => {
                        // The text can do anything with `arguments`.
                        self.expose();
                        self.text(args, *pos, true)
                    }
                    Expr::Ident(n) if n == "Function" && !self.declares(n) => self.text(args, *pos, false),
                    // A method of `arguments` receives it.
                    other => {
                        if in_arguments(other) { self.expose(); }
                        self.expr(other)
                    }
                }
                self.reading_args(callee, args);
            }
            Expr::New { callee, args, pos } => {
                match &**callee {
                    Expr::Ident(n) if n == "Function" && !self.declares(n) => self.text(args, *pos, false),
                    other => self.expr(other),
                }
                self.args(args);
            }
            Expr::Index { obj, index, .. } => {
                if is_arguments(obj) { self.refer(ARGUMENTS) } else { self.expr(obj) }
                self.expr(index);
            }
            Expr::Seq(list) => list.iter().for_each(|e| self.expr(e)),
            Expr::TaggedTemplate { tag, subs, .. } => {
                self.expr(tag);
                subs.iter().for_each(|e| self.expr(e));
            }
            Expr::ImportCall { spec, options, .. } => {
                self.expr(spec);
                options.iter().for_each(|e| self.expr(e));
            }
        }
    }

    fn class(&mut self, c: &Rc<Class>) {
        self.strict.push(true);
        let fixed = [PROTOTYPE, CLASS, PARENT, FIELDS, INITIALIZERS, CLASS_INITIALIZERS, METADATA];
        let mut names: Vec<_> = fixed.iter().map(|n| (n.to_string(), true)).collect();
        names.extend(c.name.clone().map(|n| (n, false)));
        for (i, m) in c.members.iter().enumerate() {
            if matches!(m.key, PropKey::Computed(_)) { names.push((key_name(i), true)); }
            if !m.decorators.is_empty() { names.push((transforms_name(i), true)); }
        }
        let private = private_names(c);
        names.extend(private.iter().flat_map(|(n, kind, _)| private_vars(n, *kind)).map(|n| (n, true)));
        self.open(id(Opens::Class, &**c), names);
        c.decorators.iter().for_each(|d| self.expr(d));
        if let Some(s) = &c.superclass { self.expr(s); }
        for m in &c.members {
            m.decorators.iter().for_each(|d| self.expr(d));
            self.key(&m.key);
            if let (Some(f), MemberKind::Method | MemberKind::Get | MemberKind::Set) = (&m.func, m.kind) { self.function(f); }
        }
        // The initializers of an instance run inside a function of their own.
        self.enter(true);
        private.iter().filter(|(_, kind, _)| *kind == Private::Field).for_each(|(n, ..)| self.refer(&private_var(n)));
        // So do the functions that let a decorator use a private member.
        c.members.iter().filter(|m| !m.decorators.is_empty()).filter_map(private_name).for_each(|n| self.private(n));
        for (i, _) in c.members.iter().enumerate().filter(|(_, m)| is_instance_field(m)) {
            self.refer(&key_name(i));
            self.refer(&transforms_name(i));
        }
        if is_decorated(c) { self.refer(INITIALIZERS); }
        if c.superclass.is_some() { [PROTOTYPE, CLASS, PARENT, FIELDS].iter().for_each(|n| self.refer(n)); }
        self.open(id(Opens::Fields, &**c), [(THIS.to_string(), true), (NEW_TARGET.to_string(), true)]);
        c.members.iter().filter(|m| is_instance_field(m)).filter_map(|m| m.value.as_ref()).for_each(|v| self.expr(v));
        self.close();
        self.exit();
        if let Some(f) = constructor(c) { self.function_with(f, c.superclass.is_some()); }
        if let Some(name) = &c.name { self.set(name); }
        for m in &c.members {
            let block = m.func.as_ref().filter(|_| m.kind == MemberKind::StaticBlock);
            let value = m.value.as_ref().filter(|_| m.is_static);
            if block.is_none() && value.is_none() { continue; }
            self.open(id(Opens::Static, m), [(THIS.to_string(), true), (NEW_TARGET.to_string(), true)]);
            if let Some(v) = value { self.expr(v); }
            if let Some(f) = block { self.body(&f.body(), true, &[]); }
            self.close();
        }
        self.close();
        self.strict.pop();
    }
}
