//! Which variables closures share, and which can be read before they are set.
//!
//! The walk visits a program in the order the compiler writes it, so "before" means the same here
//! as there. Scopes are known by the syntax node that opens them.

use std::rc::{Rc, Weak};

use lumen_vm::ir::sharing::{Sharing, Variable, Way};

use super::expr::bare;
use super::function::name_of;
use crate::ast::*;
use crate::fasthash::{FastMap, FastSet};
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
pub(super) enum Opens { Module, Function, Body, Name, Block, Loop, Catch, Class, Fields, Constructor, Static, Home, With }

pub(super) type Node = *const ();
pub(super) type Id = (Opens, Node);

pub(super) fn node<T: ?Sized>(n: &T) -> Node { (n as *const T).cast() }
pub(super) fn id<T: ?Sized>(opens: Opens, n: &T) -> Id { (opens, node(n)) }

/// What `super` in the functions of a class goes by.
pub(super) const ITS_OWN: [&str; 4] = [PROTOTYPE, CLASS, PARENT, FIELDS];

/// The computed key of a class member, evaluated once.
pub(super) fn key_name(member: usize) -> String { format!("%key{member}") }
/// The functions that decorators put between the initial value of a member and the member.
pub(super) fn transforms_name(member: usize) -> String { format!("%transforms{member}") }

/// What the uses of a variable have in common.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Fact(u8);

impl Fact {
    /// A closure uses it.
    const SHARED: Fact = Fact(1);
    /// Something can read it before its declaration ran.
    const EARLY: Fact = Fact(2);
    /// The program assigns it after its declaration.
    const ASSIGNED: Fact = Fact(4);
    /// A closure does.
    const ASSIGNED_INSIDE: Fact = Fact(8);
    /// Something names it before it has the value it keeps.
    const LOOSE: Fact = Fact(16);
    /// A closure needs the variable itself: it assigns it, or something else can after it was created.
    const CELLED: Fact = Fact(32);

    fn has(self, other: Fact) -> bool { self.0 & other.0 == other.0 }
    fn add(&mut self, other: Fact) { self.0 |= other.0; }
}

#[derive(Default)]
pub(super) struct Facts {
    /// By scope: its variables with something to know.
    names: FastMap<Id, FastMap<String, Fact>>,
    /// Programs in constant text, by the arguments they are written in.
    pub texts: FastMap<Node, Text>,
    /// Variables that `eval` adds to a function.
    pub evaluated: FastMap<Id, Vec<String>>,
    /// The program writes an integer of any size.
    pub big: bool,
    /// Source position and reason of everything that cannot be compiled.
    pub errors: Vec<(u32, String)>,
    /// Functions, by their scope, whose `arguments` something writes or hands on, so that it can
    /// change other than through their parameters.
    exposed: FastSet<Id>,
    /// Functions that nothing can call before their declaration, in the statements of a function.
    late: FastSet<Node>,
    /// The variable around it that holds a function whenever that runs, for those that use it.
    holders: FastMap<Node, String>,
    /// By the scope of a function, or of the fields of a class: the variables around it that it and
    /// the functions in it use. Not of one that holds what may not compile.
    free: FastMap<Id, Free>,
    /// Keeps the scanned nodes stable until compilation hands each deferred
    /// function the pins for just its subtree.
    roots: Vec<Rc<Pins>>,
    /// Deferred lowering can allocate a synthetic default constructor after
    /// another function has gone. Reserve its header address while facts
    /// keyed by that address remain, without keeping the function alive.
    identities: Vec<Weak<Function>>,
    /// The program has a `with` statement.
    pub withs: bool,
}

struct Free {
    names: Box<[String]>,
    pins: Option<Weak<Pins>>,
}

/// One reference per syntax subtree, so keeping a nested function alive
/// doesn't keep its parent or its siblings alive. The shared facts index
/// holds only weak references after the top level has been written.
#[derive(Default)]
pub(super) struct Pins {
    body: Option<BodyPin>,
    children: Vec<Rc<Pins>>,
}

#[derive(Clone)]
pub(super) enum Text {
    Program { body: Rc<Vec<Stmt>>, strict: bool },
    Function(Rc<Function>),
    /// The text is not a program.
    Malformed(String),
}

impl Facts {
    fn of(&self, scope: Id, name: &str) -> Fact {
        self.names.get(&scope).and_then(|names| names.get(name)).copied().unwrap_or_default()
    }
    /// A closure uses the variable.
    pub fn shared(&self, scope: Id, name: &str) -> bool { self.of(scope, name).has(Fact::SHARED) }
    /// Something can read the variable before its declaration ran.
    pub fn early(&self, scope: Id, name: &str) -> bool { self.of(scope, name).has(Fact::EARLY) }
    /// Something assigns the variable after its declaration ran, `inside` a closure.
    pub fn assigned(&self, scope: Id, name: &str, inside: bool) -> bool {
        self.of(scope, name).has(if inside { Fact::ASSIGNED_INSIDE } else { Fact::ASSIGNED })
    }
    /// The variable has one value for as long as anything names it.
    pub fn constant(&self, scope: Id, name: &str) -> bool {
        let fact = self.of(scope, name);
        scope.0 != Opens::Module && !fact.has(Fact::LOOSE) && !fact.has(Fact::ASSIGNED)
    }
    /// Closures share the variable itself, not only the value it has when they are created.
    pub fn celled(&self, scope: Id, name: &str) -> bool {
        self.shared(scope, name) && (scope.0 == Opens::Module || self.of(scope, name).has(Fact::CELLED))
    }
    /// The variable around the function that holds it whenever it runs, when the function uses it.
    pub fn holder(&self, f: &Function) -> Option<&str> { self.holders.get(&node(f)).map(|n| &n[..]) }
    /// The function is created where it is declared, not with the function around it.
    pub fn late(&self, f: &Function) -> bool { self.late.contains(&node(f)) }
    /// The variables around it that a function uses, when it is sure to compile.
    pub fn free(&self, scope: Id) -> Option<(&[String], Option<Rc<Pins>>)> {
        let free = self.free.get(&scope)?;
        let pins = match &free.pins {
            Some(pins) => Some(pins.upgrade()?),
            None => None,
        };
        Some((&free.names, pins))
    }
    pub fn take_pins(&mut self) -> Vec<Rc<Pins>> { std::mem::take(&mut self.roots) }
    /// The `arguments` of the function is written or handed on.
    pub fn exposed(&self, scope: Id) -> bool { self.exposed.contains(&scope) }
}

/// Whether the expression is `arguments`.
fn is_arguments(e: &Expr) -> bool {
    match e {
        Expr::Paren(e) => is_arguments(e),
        Expr::Ident(n) => n.as_ref() == ARGUMENTS,
        _ => false,
    }
}

/// The function that the expression makes.
fn function_in(e: &Expr) -> Option<&Rc<Function>> { if let Expr::Func(f) = bare(e) { Some(f) } else { None } }

/// The name that a function expression has inside itself.
pub(super) fn own_name(f: &Function) -> Option<&str> { f.name.as_deref().filter(|_| f.is_fn_expr && !f.is_arrow) }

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
            any(target, &mut |t| matches!(t, Expr::Ident(n) if n.as_ref() == name))
        }
        Expr::Class(c) => c.members.iter().any(|m| m.kind == MemberKind::StaticBlock),
        Expr::Call { callee, .. } => matches!(&**callee, Expr::Ident(n) if n.as_ref() == "eval"),
        _ => false,
    })
}

#[derive(Clone, Copy)]
struct Name {
    variable: Variable,
    /// Its declaration ran.
    set: bool,
    /// It got its first value.
    settled: bool,
    /// The number of the function declared under it once among the statements of a function, and
    /// by nothing else.
    function: Option<u32>,
    fact: Fact,
    /// The function that it is about to get is visited.
    awaits: bool,
    /// What the uses of it by functions that it holds add when it is not all that names those.
    held: Fact,
}

struct Scope {
    id: Id,
    function: usize,
    names: FastMap<String, Name>,
    /// A declaration here can be skipped, so its name is never known to be set.
    skips: bool,
    /// Functions that use the variable they are the value of.
    holds: Vec<(String, Node)>,
}

impl Scope {
    /// Declare `name`, which is `set` from now on or was before.
    fn declare(&mut self, sharing: &mut Sharing, name: String, set: bool) -> &mut Name {
        let known = self.names.entry(name).or_insert_with(|| {
            Name { variable: sharing.variable(), set, settled: false, function: None, fact: Fact::default(), awaits: false, held: Fact::default() }
        });
        known.set |= set;
        known
    }
}

/// A statement that `break` and `continue` can leave.
struct Target {
    function: usize,
    labels: Vec<String>,
    kind: Leaves,
    /// The ways to its end and to the next round of the loop that it is.
    ended: Way,
    next: Way,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Leaves { Loop, Switch, Labeled }

/// More values than this in one list may not fit an instruction.
const MANY: usize = 200;
/// More captures than this may not fit a closure.
pub(super) const MOST_CAPTURES: usize = 200;

/// What a function uses of what is around it.
#[derive(Default)]
struct Uses {
    /// Each variable with the function that declares it.
    names: FastMap<String, usize>,
    /// Something in it may not compile.
    doubtful: bool,
    /// A scope is keyed by a node inside this body. Even a scope with no
    /// recorded facts must not be reparsed at an address used by another one.
    inner_scopes: bool,
    pins: Pins,
}

impl Uses {
    /// It uses `name` of `function`. Of the objects of `with` statements, which share a name, the
    /// outermost one counts.
    fn add(&mut self, name: &str, function: usize) {
        match self.names.get_mut(name) {
            Some(known) => *known = function.min(*known),
            None => { self.names.insert(name.to_string(), function); }
        }
    }
}

#[derive(Default)]
pub(super) struct Scan {
    pub facts: Facts,
    scopes: Vec<Scope>,
    /// The running functions, innermost last.
    functions: Vec<usize>,
    sharing: Sharing,
    /// What jumps can leave, innermost last, and the labels of the statement that comes next.
    targets: Vec<Target>,
    labels: Vec<String>,
    uses: Vec<Uses>,
    /// The second pass still uses the first pass's node addresses.
    _first: Vec<Rc<Pins>>,
    count: usize,
    strict: Vec<bool>,
    /// `Facts::late` is known.
    placed: bool,
    /// The program compiles the text of functions when it runs.
    compiles: bool,
    /// Every use of a function with a number, in order.
    mentions: Vec<u32>,
    numbered: u32,
}

impl Scan {
    pub fn new(compiles: bool) -> Scan { Scan { compiles, ..Scan::default() } }

    /// A scan after `first`, which found names and functions that it could not take into account.
    pub fn again(first: Scan) -> Scan {
        let mut scan = Scan { placed: true, compiles: first.compiles, ..Scan::default() };
        let first = first.facts;
        scan._first = first.roots;
        // A function that `eval` declares can replace one of the program.
        if first.evaluated.is_empty() { scan.facts.late = first.late; }
        scan.facts.texts = first.texts;
        scan.facts.evaluated = first.evaluated;
        scan
    }

    /// Whether the facts found leave out what only [`Scan::again`] knows.
    pub fn incomplete(&self) -> bool { !self.placed && !(self.facts.evaluated.is_empty() && self.facts.late.is_empty()) }

    fn open(&mut self, id: Id, names: impl IntoIterator<Item = (String, bool)>) {
        if !matches!(id.0, Opens::Module | Opens::Name | Opens::Function | Opens::Body) {
            if let Some(uses) = self.uses.last_mut() { uses.inner_scopes = true; }
        }
        let mut scope = Scope { id, function: self.here(), names: FastMap::default(), skips: false, holds: vec![] };
        for (name, set) in names { scope.declare(&mut self.sharing, name, set); }
        self.scopes.push(scope);
    }
    /// Declare `name` in the scope `at`.
    fn declare(&mut self, at: usize, name: String, set: bool) -> &mut Name { self.scopes[at].declare(&mut self.sharing, name, set) }
    fn close(&mut self) {
        let Some(mut scope) = self.scopes.pop() else { return };
        for found in scope.names.values_mut() {
            if self.sharing.is_shared(found.variable) { found.fact.add(Fact::CELLED); }
        }
        for (name, f) in scope.holds {
            let Some(found) = scope.names.get_mut(&name) else { continue };
            if found.fact.has(Fact::CELLED) { found.fact.add(found.held); } else { self.facts.holders.insert(f, name); }
        }
        let mut names = scope.names.into_iter().filter(|(_, n)| n.fact != Fact::default()).map(|(name, n)| (name, n.fact)).peekable();
        if names.peek().is_none() { return; }
        let known = self.facts.names.entry(scope.id).or_default();
        for (name, fact) in names { known.entry(name).or_default().add(fact); }
    }
    fn enter(&mut self, strict: bool) {
        if let Some(outer) = self.uses.last_mut() { outer.inner_scopes = true; }
        self.count += 1;
        self.functions.push(self.count);
        self.sharing.enter();
        self.uses.push(Uses::default());
        self.strict.push(strict);
    }
    /// End the function, or the fields of a class, whose scope is `at`.
    fn exit(&mut self, at: Id) {
        self.functions.pop();
        self.sharing.leave();
        self.strict.pop();
        let Some(Uses { names, mut doubtful, pins, .. }) = self.uses.pop() else { return };
        let pins = if pins.body.is_some() || !pins.children.is_empty() {
            let pins = Rc::new(pins);
            let weak = Rc::downgrade(&pins);
            match self.uses.last_mut() {
                Some(outer) => outer.pins.children.push(pins),
                None => self.facts.roots.push(pins),
            }
            Some(weak)
        } else {
            None
        };
        if !self.compiles { return; }
        doubtful |= names.len() > MOST_CAPTURES;
        let here = self.here();
        if let Some(outer) = self.uses.last_mut() {
            outer.doubtful |= doubtful;
            for (name, &function) in names.iter().filter(|(_, f)| **f != here) {
                outer.add(name, function);
            }
        }
        if !doubtful {
            let mut names: Vec<String> = names.into_keys().collect();
            names.sort_unstable();
            self.facts.free.insert(at, Free { names: names.into_boxed_slice(), pins });
        }
    }
    fn doubt(&mut self) {
        if let Some(uses) = self.uses.last_mut() { uses.doubtful = true; }
    }
    /// A list of `n` values.
    fn many(&mut self, n: usize) { if n > MANY { self.doubt(); } }
    fn here(&self) -> usize { self.functions.last().copied().unwrap_or(0) }

    fn refer(&mut self, name: &str) {
        let here = self.here();
        for scope in self.scopes.iter_mut().rev() {
            if scope.id.0 == Opens::With && scope.function != here {
                scope.declare(&mut self.sharing, WITH.into(), true).fact.add(Fact::SHARED);
                if let Some(uses) = self.uses.last_mut() { uses.add(WITH, scope.function); }
            }
            let Some(found) = scope.names.get_mut(name) else { continue };
            self.mentions.extend(found.function);
            let mut fact = Fact::default();
            if !found.set { fact.add(Fact::EARLY); }
            if !found.settled { fact.add(Fact::LOOSE); }
            if scope.function != here {
                fact.add(Fact::SHARED);
                if let Some(uses) = self.uses.last_mut() { uses.add(name, scope.function); }
                if found.awaits {
                    found.held.add(fact);
                    return;
                }
                self.sharing.uses(found.variable);
                if !found.set { self.sharing.share(found.variable); }
            }
            found.fact.add(fact);
            return;
        }
    }

    /// Visit a loop. `round` visits what it repeats and gives the way that leaves it without a jump. The
    /// variables from `own` on are others in each round.
    fn repeat(&mut self, labels: Vec<String>, own: Variable, round: impl FnOnce(&mut Self) -> Way) {
        let start = self.sharing.round(own);
        let (left, ended) = self.target(labels, Leaves::Loop, round);
        self.sharing.again(&start);
        let back = self.sharing.way();
        // What leaves it can have been through all of the rounds before.
        self.passing(&back);
        let left = left.or(ended);
        self.sharing.go_on(if left.is_open() { left.or(back) } else { left });
    }

    /// Visit what `break` and `continue` can leave. What the visit gives, and the way that jumps take to the end.
    fn target<T>(&mut self, labels: Vec<String>, kind: Leaves, visit: impl FnOnce(&mut Self) -> T) -> (T, Way) {
        self.targets.push(Target { function: self.here(), labels, kind, ended: Way::NONE, next: Way::NONE });
        let out = visit(self);
        (out, self.targets.pop().map_or(Way::NONE, |t| t.ended))
    }

    /// The jumps of the loop to its next round arrive here.
    fn next_round(&mut self) {
        let Some(next) = self.targets.last_mut().map(|t| std::mem::take(&mut t.next)) else { return };
        self.arrive(next);
    }

    /// `way` leads to here too.
    fn arrive(&mut self, way: Way) {
        let way = self.sharing.way().or(way);
        self.sharing.go_on(way);
    }

    /// Jumps that were visited can have come by `way`.
    fn passing(&mut self, way: &Way) {
        let here = self.here();
        for t in self.targets.iter_mut().rev().take_while(|t| t.function == here) {
            for to in [&mut t.ended, &mut t.next] {
                if to.is_open() { *to = std::mem::take(to).or(way.clone()); }
            }
        }
    }

    /// `break`, or `continue` with `next`.
    fn jump(&mut self, label: Option<&str>, next: bool) {
        let here = self.here();
        let mut inner = self.targets.iter_mut().rev().take_while(|t| t.function == here);
        let found = inner.find(|t| match label {
            Some(label) => t.labels.iter().any(|l| l == label),
            None => t.kind == Leaves::Loop || t.kind == Leaves::Switch && !next,
        });
        let Some(found) = found else { return };
        let to = if next { &mut found.next } else { &mut found.ended };
        *to = std::mem::take(to).or(self.sharing.way());
        self.sharing.stop();
    }

    /// Visit `one` or `other`.
    fn either(&mut self, one: impl FnOnce(&mut Self), other: impl FnOnce(&mut Self)) {
        let before = self.sharing.way();
        one(self);
        let way = self.sharing.way();
        self.sharing.go_on(before);
        other(self);
        self.arrive(way);
    }

    /// `name` has a value from here on. A closure created before needs the variable itself.
    fn given(&mut self, name: &str) {
        let Some(found) = self.scopes.iter().rev().find_map(|s| s.names.get(name)) else { return };
        self.sharing.given(found.variable);
    }

    /// Visit `value`, which `gives` then puts in `to`.
    fn valued(&mut self, to: Option<&str>, value: &Expr, gives: impl FnOnce(&mut Self)) {
        match (to, function_in(value)) {
            (Some(name), Some(f)) => self.holding(name, f, gives),
            _ => {
                self.expr(value);
                gives(self);
            }
        }
    }

    /// Visit `f`, which `gives` then puts in the variable `name`. Until something else gives that a
    /// value, it is `f` whenever `f` runs.
    fn holding(&mut self, name: &str, f: &Rc<Function>, gives: impl FnOnce(&mut Self)) {
        let here = self.here();
        let at = self.scopes.iter().rposition(|s| s.names.contains_key(name)).filter(|&at| {
            let scope = &self.scopes[at];
            scope.function == here && scope.id.0 != Opens::Module && !self.scopes[at..].iter().any(|s| s.id.0 == Opens::With)
        });
        let awaits = |s: &mut Self, on: bool| {
            if let Some(found) = at.and_then(|at| s.scopes[at].names.get_mut(name)) { found.awaits = on; }
        };
        awaits(self, true);
        self.function(f);
        awaits(self, false);
        gives(self);
        let Some(scope) = at.map(|at| &mut self.scopes[at]) else { return };
        let Some(found) = scope.names.get(name).filter(|n| n.held != Fact::default()) else { return };
        self.sharing.uses(found.variable);
        scope.holds.push((name.to_string(), node(&**f)));
    }

    /// Something uses the private name `name`.
    fn private(&mut self, name: &str) {
        for var in private_vars(name, Private::Accessor { get: true, set: true }) { self.refer(&var); }
    }

    /// `name` of the innermost scope has its first value.
    fn settle(&mut self, name: &str) {
        if let Some(found) = self.scopes.last_mut().and_then(|s| s.names.get_mut(name)) { found.settled = true; }
    }

    /// The innermost scope that declares `name`.
    fn declaring(&mut self, name: &str) -> Option<&mut Scope> {
        self.scopes.iter_mut().rev().find(|s| s.names.contains_key(name))
    }

    /// The program assigns `name`.
    fn wrote(&mut self, name: &str) {
        self.given(name);
        let here = self.here();
        let Some(scope) = self.declaring(name) else { return };
        let inside = scope.function != here;
        let Some(found) = scope.names.get_mut(name) else { return };
        found.fact.add(Fact::ASSIGNED);
        if inside { found.fact.add(Fact::ASSIGNED_INSIDE); }
    }

    /// The `arguments` in reach can change other than through the parameters.
    fn expose(&mut self) {
        if let Some(at) = self.declaring(ARGUMENTS).map(|s| s.id) { self.facts.exposed.insert(at); }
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
        self.given(name);
        let Some(scope) = self.declaring(name).filter(|s| !s.skips) else { return };
        if let Some(found) = scope.names.get_mut(name) { (found.set, found.settled) = (true, true); }
    }

    /// A module, or a script whose variables are those of the program. `published` are the names
    /// that others read.
    pub fn module(&mut self, body: &std::borrow::Cow<'_, [Stmt]>, strict: bool, published: impl Iterator<Item = String>) {
        self.enter(strict);
        let at = id(Opens::Module, body);
        self.facts.names.entry(at).or_default().extend(published.map(|n| (n, Fact::SHARED)));
        self.open(at, [(THIS.to_string(), true)]);
        self.body(body, strict, &[]);
        self.close();
        self.exit(at);
    }

    /// The statements of a function or module, in the scope that is open.
    fn body(&mut self, body: &[Stmt], strict: bool, params: &[String]) {
        let Some(at) = self.scopes.len().checked_sub(1) else { return };
        let scope = self.scopes[at].id;
        let (mut functions, mut others): (Vec<(String, Rc<Function>)>, _) = (Vec::new(), FastSet::<String>::default());
        let mut declared = FastSet::<String>::default();
        for op in collect_hoist_ops(body, strict, params) {
            let (name, f) = match op {
                HoistOp::Var(n) | HoistOp::VarForce(n) => (n, None),
                HoistOp::AnnexB(n, _) => {
                    // Its block sets the variable each time it runs.
                    let found = self.declare(at, n.clone(), true);
                    found.fact.add(Fact::LOOSE);
                    let variable = found.variable;
                    self.sharing.share(variable);
                    (n, None)
                }
                HoistOp::Fn(n, f) => (n, Some(f)),
            };
            self.declare(at, name.clone(), true);
            match f {
                Some(f) => {
                    if !declared.insert(name.clone()) { others.insert(name.clone()); }
                    functions.push((name, f));
                }
                None => { others.insert(name); }
            }
        }
        others.extend(params.iter().cloned());
        for (name, _) in &functions {
            let number = self.numbered;
            let found = self.declare(at, name.clone(), true);
            if others.contains(name) {
                found.fact.add(Fact::LOOSE);
            } else if scope.0 != Opens::Module {
                found.function = Some(number);
                self.numbered += 1;
            }
        }
        for name in self.facts.evaluated.get(&scope).cloned().unwrap_or_default() { self.declare(at, name, true); }
        for (name, _) in lexical_names(body) { self.declare(at, name, false); }
        let numbers: FastMap<&str, u32> =
            functions.iter().filter_map(|(n, _)| Some((n.as_str(), self.scopes[at].names.get(n)?.function?))).collect();
        let mut spans = FastMap::default();
        for (name, f) in &functions {
            if self.placed && self.facts.late(f) { continue; }
            let from = self.mentions.len();
            self.declares_function(name, f);
            if let Some(&number) = numbers.get(name.as_str()) { spans.insert(number, from..self.mentions.len()); }
        }
        // The functions of this body that can have been called.
        let mut called = FastSet::default();
        for s in body {
            let from = self.mentions.len();
            match s {
                Stmt::FuncDecl(f) if self.placed && self.facts.late(f) => {
                    self.declares_function(f.name.as_deref().unwrap_or(DEFAULT), f);
                }
                Stmt::FuncDecl(f) if !self.placed => {
                    let number = numbers.get(f.name.as_deref().unwrap_or(DEFAULT));
                    if number.is_some_and(|n| !called.contains(n)) { self.facts.late.insert(node(&**f)); }
                }
                Stmt::VarDecl { kind: DeclKind::Var, decls } => self.variables(decls),
                s => self.stmt(s),
            }
            if self.placed || numbers.is_empty() { continue; }
            let mut work = vec![from..self.mentions.len()];
            while let Some(span) = work.pop() {
                for number in &self.mentions[span] {
                    let Some(inside) = spans.get(number) else { continue };
                    if called.insert(*number) { work.push(inside.clone()); }
                }
            }
        }
    }

    /// The function `f` declared as `name` of the innermost scope is created.
    fn declares_function(&mut self, name: &str, f: &Rc<Function>) {
        self.holding(name, f, |s| {
            s.given(name);
            s.settle(name);
        });
    }

    /// `var` among the statements of a function: the first value of a variable is no assignment.
    fn variables(&mut self, decls: &[(Pattern, Option<Expr>)]) {
        for (pattern, value) in decls {
            let Some(v) = value else { continue };
            self.valued(name_of(pattern), v, |s| {
                let names = names_in(pattern);
                let known = s.scopes.last().is_none_or(|s| names.iter().any(|n| s.names.get(n).is_some_and(|n| n.settled)));
                s.pattern(pattern, known);
                if known { return; }
                for n in &names {
                    s.given(n);
                    s.settle(n);
                }
            });
        }
    }

    fn function(&mut self, f: &Rc<Function>) { self.function_with(f, false) }

    fn function_with(&mut self, f: &Rc<Function>, derived: bool) {
        // Capture analysis needs the complete subtree. Leave its enclosing scope
        // to the interpreter until the child can be compiled at a real call.
        #[cfg(feature = "streaming")]
        if self.compiles && f.defer_scope() {
            if self.facts.errors.is_empty() {
                self.facts.errors.push((0, "a deferred function in a streamed image".into()));
            }
            return;
        }
        if self.compiles { self.facts.identities.push(Rc::downgrade(f)); }
        self.enter(f.is_strict);
        // A releasable body can otherwise be rebuilt at different addresses
        // while a deferred compiler still looks up scopes by their nodes.
        if f.lazy.borrow().is_some() {
            if let Some(uses) = self.uses.last_mut() { uses.pins.body = Some(f.pin_body()); }
        }
        let own = own_name(f);
        if let Some(name) = own { self.open(id(Opens::Name, &**f), [(name.to_string(), true)]); }
        let mut names = Vec::new();
        if !f.is_arrow {
            names.extend([(THIS.to_string(), !derived), (NEW_TARGET.to_string(), true)]);
            if derived { names.push((RECEIVER.to_string(), true)); }
            if f.scan_flags() & SCAN_ARGUMENTS != 0 { names.push((ARGUMENTS.to_string(), true)); }
        }
        self.many(f.params.len());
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
        if own.is_some() { self.close(); }
        // A text-backed leaf with only header-keyed scopes can be rebuilt
        // without changing any node the compiler looks up. A prefetched
        // image may no longer be readable by the time the function runs.
        if self.compiles && f.lazy.borrow().as_ref().is_some_and(|body| body.aot.is_none()) {
            if let Some(uses) = self.uses.last_mut().filter(|uses| !uses.inner_scopes) {
                uses.pins.body = None;
            }
        }
        self.exit(id(Opens::Function, &**f));
    }

    /// Open the scope of a statement list and visit the functions it declares, after what `first` gives
    /// the names `extra`.
    fn block<'a>(
        &mut self, at: Id, stmts: impl IntoIterator<Item = &'a Stmt> + Clone, extra: Vec<String>, skips: bool, first: impl FnOnce(&mut Self),
    ) {
        let mut names: Vec<_> = lexical_names(stmts.clone()).into_iter().map(|(n, _)| (n, false)).collect();
        let functions = block_functions(stmts);
        names.extend(functions.iter().filter_map(|f| f.name.clone()).map(|n| (n, true)));
        names.extend(extra.into_iter().map(|n| (n, false)));
        self.open(at, names);
        if let Some(scope) = self.scopes.last_mut() { scope.skips = skips; }
        first(self);
        for f in &functions { self.holding(f.name.as_deref().unwrap_or(DEFAULT), f, |s| s.given(f.name.as_deref().unwrap_or(DEFAULT))); }
    }

    fn list(&mut self, at: Id, stmts: &[Stmt]) {
        self.block(at, stmts, vec![], false, |_| {});
        stmts.iter().for_each(|s| self.stmt(s));
        self.close();
    }

    fn decls(&mut self, kind: DeclKind, decls: &[(Pattern, Option<Expr>)]) {
        for (pattern, value) in decls {
            let gives = |s: &mut Self| {
                s.pattern(pattern, kind == DeclKind::Var && value.is_some());
                if kind != DeclKind::Var { names_in(pattern).iter().for_each(|n| s.set(n)); }
            };
            match value {
                Some(value) => self.valued(name_of(pattern), value, gives),
                None => gives(self),
            }
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        let mut labels = std::mem::take(&mut self.labels);
        match s {
            Stmt::Labeled { label, body } => {
                labels.push(label.clone());
                self.labels = labels;
                self.branch(body);
                self.labels.clear();
            }
            Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For { .. } | Stmt::ForInOf { .. } => self.repeats(s, labels),
            Stmt::Switch { disc, cases } => {
                self.expr(disc);
                self.block(id(Opens::Block, cases), cases.iter().flat_map(|c| &c.body), vec![], true, |_| {});
                cases.iter().filter_map(|c| c.test.as_ref()).for_each(|t| self.expr(t));
                let start = self.sharing.way();
                let (_, ended) = self.target(labels, Leaves::Switch, |s| {
                    for c in cases {
                        s.arrive(start.clone());
                        c.body.iter().for_each(|x| s.stmt(x));
                    }
                });
                self.arrive(ended.or(start));
                self.close();
            }
            s if !labels.is_empty() => {
                let (_, ended) = self.target(labels, Leaves::Labeled, |scan| scan.stmt(s));
                self.arrive(ended);
            }
            Stmt::Expr(e) => {
                self.expr(e);
                // A constructor whose own statement calls its parent has a receiver from here on.
                if matches!(e, Expr::Call { callee, .. } if matches!(**callee, Expr::Super)) {
                    let here = self.here();
                    if let Some(scope) = self.scopes.last_mut() {
                        if scope.id.0 == Opens::Function && scope.function == here {
                            if let Some(this) = scope.names.get_mut(THIS) { this.set = true; }
                        }
                    }
                }
            }
            Stmt::VarDecl { kind, decls } => self.decls(*kind, decls),
            Stmt::FuncDecl(_) | Stmt::Empty | Stmt::Debugger | Stmt::Import(_) | Stmt::ExportNamed { .. } | Stmt::ExportAll { .. } => {}
            Stmt::Break(label) => self.jump(label.as_deref(), false),
            Stmt::Continue(label) => self.jump(label.as_deref(), true),
            Stmt::Return(e) => {
                e.iter().for_each(|e| self.expr(e));
                self.sharing.stop();
            }
            Stmt::Throw(e) => {
                self.expr(e);
                self.sharing.stop();
            }
            Stmt::If { test, cons, alt } => {
                self.expr(test);
                self.either(|s| s.branch(cons), |s| alt.iter().for_each(|a| s.branch(a)));
            }
            Stmt::Block(body) => self.list(id(Opens::Block, body), body),
            Stmt::Try { block, handler, finalizer } => {
                let (before, start) = (self.sharing.way(), self.sharing.point());
                self.list(id(Opens::Block, block), block);
                // Anything in it can throw, or stop the function.
                let stopped = |s: &Self| if before.is_open() { before.clone().or(s.sharing.all_since(start)) } else { Way::NONE };
                if let Some(h) = handler {
                    let done = self.sharing.way();
                    self.sharing.go_on(stopped(self));
                    self.block(id(Opens::Catch, &**h), &h.1, h.0.iter().flat_map(names_in).collect(), false, |s| {
                        let Some(p) = &h.0 else { return };
                        s.pattern(p, false);
                        names_in(p).iter().for_each(|n| s.set(n));
                    });
                    h.1.iter().for_each(|s| self.stmt(s));
                    self.close();
                    self.arrive(done);
                }
                if let Some(f) = finalizer {
                    let (done, last) = (self.sharing.way(), self.sharing.point());
                    self.sharing.go_on(stopped(self));
                    self.list(id(Opens::Block, f), f);
                    // Jumps go on where they lead to once it is done.
                    let through = self.sharing.all_since(last);
                    self.passing(&through);
                    let on = done.is_open() && self.sharing.way().is_open();
                    self.sharing.go_on(if on { done.or(through) } else { Way::NONE });
                }
            }
            Stmt::With { obj, body } => {
                self.facts.withs = true;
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

    fn repeats(&mut self, s: &Stmt, labels: Vec<String>) {
        let next = self.sharing.next();
        match s {
            Stmt::While { test, body } => self.repeat(labels, next, |s| {
                s.expr(test);
                let left = s.sharing.way();
                s.branch(body);
                s.next_round();
                left
            }),
            Stmt::DoWhile { body, test } => self.repeat(labels, next, |s| {
                s.branch(body);
                s.next_round();
                s.expr(test);
                s.sharing.way()
            }),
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
                // Each round has variables of its own, which start with the values that those before had.
                let renew = |s: &mut Self| {
                    let Some(scope) = s.scopes.last().filter(|_| at.is_some()) else { return };
                    scope.names.values().for_each(|n| s.sharing.renew(n.variable));
                };
                renew(self);
                self.repeat(labels, self.sharing.next(), |s| {
                    let left = test.as_deref().map_or(Way::NONE, |t| {
                        s.expr(t);
                        s.sharing.way()
                    });
                    s.branch(body);
                    s.next_round();
                    renew(s);
                    if let Some(u) = update { s.expr(u); }
                    left
                });
                if at.is_some() { self.close(); }
            }
            Stmt::ForInOf { decl, left, right, body, .. } => {
                let own = matches!(decl, Some(k) if *k != DeclKind::Var);
                let names = if own { names_in(left) } else { vec![] };
                self.open(id(Opens::Loop, left), names.iter().map(|n| (n.clone(), false)));
                if is_arguments(right) { self.refer(ARGUMENTS) } else { self.expr(right) }
                self.repeat(labels, next, |s| {
                    let left_at = s.sharing.way();
                    s.pattern(left, !own);
                    names.iter().for_each(|n| s.set(n));
                    s.branch(body);
                    s.next_round();
                    left_at
                });
                self.close();
            }
            _ => unreachable!("a loop"),
        }
    }

    /// A statement that is the body of another one. A function declared there has its own block.
    fn branch(&mut self, s: &Stmt) {
        if !matches!(s, Stmt::FuncDecl(_)) { return self.stmt(s); }
        self.block(id(Opens::Block, s), [s], vec![], false, |_| {});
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
        self.many(args.len());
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
            Expr::Member { prop, .. } if prop.as_ref() == "apply" => Some(1),
            Expr::Member { obj, prop, .. } if prop.as_ref() == "call" && matches!(&**obj, Expr::Member { prop, .. } if prop.as_ref() == "slice") => Some(0),
            Expr::Member { obj, prop, .. } if prop.as_ref() == "from" && matches!(&**obj, Expr::Ident(n) if n.as_ref() == "Array") => Some(0),
            _ => None,
        };
        self.many(args.len());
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
        let plain = |e: &Expr| matches!(e, Expr::Data(_) | Expr::Num(_) | Expr::Bool(_) | Expr::Null | Expr::Undefined | Expr::Func(_) | Expr::Object(_) | Expr::Array(_));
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
                    match op {
                        HoistOp::Fn(n, f) => {
                            self.refer(n);
                            self.function(f);
                            self.given(n);
                        }
                        HoistOp::AnnexB(n, _) => {
                            if let Some(v) = self.declaring(n).and_then(|s| s.names.get(n)).map(|n| n.variable) { self.sharing.share(v); }
                        }
                        HoistOp::Var(_) | HoistOp::VarForce(_) => {}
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
            Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Undefined | Expr::Data(_) | Expr::Regex { .. }
            | Expr::ImportMeta => {}
            Expr::Ident(n) => {
                // What only reads `arguments` is matched before it gets here.
                if n.as_ref() == ARGUMENTS { self.expose(); }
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
                self.many(props.len());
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
            Expr::Assign { op, target, value } => match &**target {
                t @ (Expr::Array(_) | Expr::Object(_)) => {
                    self.expr(value);
                    match crate::parser::destructuring_target(t) {
                        Some(p) => self.pattern(&p, true),
                        None => self.expr(t),
                    }
                }
                t => {
                    self.expr(t);
                    let name = match bare(t) { Expr::Ident(n) if *op == "=" => Some(&n[..]), _ => None };
                    self.valued(name, value, |s| s.assigning(t));
                }
            },
            Expr::Cond { test, cons, alt } => {
                self.expr(test);
                self.either(|s| s.expr(cons), |s| s.expr(alt));
            }
            Expr::Call { callee, args, pos, .. } => {
                match &**callee {
                    Expr::Super => [THIS, NEW_TARGET, RECEIVER, PROTOTYPE, CLASS, PARENT, FIELDS].iter().for_each(|n| self.refer(n)),
                    Expr::Ident(n) if n.as_ref() == "eval" && !self.declares(n) => {
                        // The text can do anything with `arguments`.
                        self.expose();
                        self.text(args, *pos, true)
                    }
                    Expr::Ident(n) if n.as_ref() == "Function" && !self.compiles && !self.declares(n) => self.text(args, *pos, false),
                    // A method of `arguments` receives it.
                    other => {
                        if in_arguments(other) { self.expose(); }
                        self.expr(other)
                    }
                }
                self.reading_args(callee, args);
                if matches!(**callee, Expr::Super) { self.given(THIS); }
            }
            Expr::New { callee, args, pos } => {
                match &**callee {
                    Expr::Ident(n) if n.as_ref() == "Function" && !self.compiles && !self.declares(n) => self.text(args, *pos, false),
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
                self.many(subs.len());
                self.expr(tag);
                subs.iter().for_each(|e| self.expr(e));
            }
            Expr::ImportCall { spec, options, .. } => {
                self.doubt();
                self.expr(spec);
                options.iter().for_each(|e| self.expr(e));
            }
        }
    }

    fn class(&mut self, c: &Rc<Class>) {
        self.strict.push(true);
        // The parts of a class are visited in another order than they are evaluated in.
        self.repeat(vec![], self.sharing.next(), |s| {
            s.parts(c);
            s.sharing.way()
        });
        self.strict.pop();
    }

    /// Visit an expression of the class whose scope is open in which `super` is that of the code around it.
    fn outside(&mut self, part: impl FnOnce(&mut Self)) {
        let own: Vec<_> = ITS_OWN.iter().filter_map(|&n| self.scopes.last_mut()?.names.remove_entry(n)).collect();
        part(self);
        if let Some(scope) = self.scopes.last_mut() { scope.names.extend(own); }
    }

    fn parts(&mut self, c: &Rc<Class>) {
        self.open(id(Opens::Class, &**c), c.name.clone().map(|n| (n, false)));
        // The names of the class itself mean nothing there yet, but those of a class around this one do.
        if let Some(s) = &c.superclass { self.expr(s); }
        let fixed = [(PROTOTYPE, true), (CLASS, true), (PARENT, true), (FIELDS, false), (INITIALIZERS, false), (CLASS_INITIALIZERS, false), (METADATA, false)];
        let mut names: Vec<_> = fixed.iter().map(|(n, set)| (n.to_string(), *set)).collect();
        for (i, m) in c.members.iter().enumerate() {
            if matches!(m.key, PropKey::Computed(_)) { names.push((key_name(i), false)); }
            if !m.decorators.is_empty() { names.push((transforms_name(i), false)); }
        }
        // The keys of private names are there from the start, their functions are not.
        let private = private_names(c);
        for (name, kind, _) in &private {
            let vars = private_vars(name, *kind).into_iter();
            names.extend(vars.map(|n| { let key = *kind == Private::Field || n == brand_var(name); (n, key) }));
        }
        let at = self.scopes.len() - 1;
        for (name, set) in names { self.declare(at, name, set); }
        self.outside(|s| c.decorators.iter().for_each(|d| s.expr(d)));
        for m in &c.members {
            self.outside(|s| {
                m.decorators.iter().for_each(|d| s.expr(d));
                s.key(&m.key);
            });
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
        self.open(id(Opens::Fields, &**c), [(THIS.to_string(), true), (NEW_TARGET.to_string(), true)]);
        c.members.iter().filter(|m| is_instance_field(m)).filter_map(|m| m.value.as_ref()).for_each(|v| self.expr(v));
        self.close();
        self.exit(id(Opens::Fields, &**c));
        self.set(FIELDS);
        match constructor(c) {
            Some(f) => self.function_with(f, c.superclass.is_some()),
            None if c.superclass.is_some() => {
                self.enter(true);
                [CLASS, FIELDS].iter().for_each(|n| self.refer(n));
                self.exit(id(Opens::Constructor, &**c));
            }
            None => {}
        }
        if let Some(name) = &c.name { self.set(name); }
        for m in &c.members {
            let block = m.func.as_ref().filter(|_| m.kind == MemberKind::StaticBlock);
            let value = m.value.as_ref().filter(|_| m.is_static);
            if block.is_none() && value.is_none() { continue; }
            self.open(id(Opens::Static, m), [(THIS.to_string(), true), (NEW_TARGET.to_string(), true)]);
            if let Some(v) = value { self.expr(v); }
            if let Some(f) = block {
                #[cfg(feature = "streaming")]
                if self.compiles && f.defer_scope() {
                    self.facts.errors.push((0, "a deferred class initializer".into()));
                    self.close();
                    continue;
                }
                if f.lazy.borrow().is_some() {
                    if let Some(uses) = self.uses.last_mut() {
                        uses.pins.children.push(Rc::new(Pins { body: Some(f.pin_body()), children: vec![] }));
                    }
                }
                self.body(&f.body(), true, &[]);
            }
            self.close();
        }
        self.close();
    }
}
