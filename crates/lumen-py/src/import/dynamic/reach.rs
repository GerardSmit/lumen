//! Which functions of the imported library a program can reach, by name.
//!
//! Importing a library module runs its body, but most of its functions are never called. A
//! function at the top of a library module is compiled when reachable code names it: the module
//! itself, an import from it, an attribute of the module or of an unknown object, or a text
//! constant. A method also needs its class to be named. Text that starts or ends with `_`
//! reaches the names it begins or completes, as in `getattr(self, "visit_" + kind)`. The rest
//! are left out, with the modules only they import, and raise when a program gets to them
//! through a name computed in another way.
use super::*;
use crate::ast::BinOp;
use std::collections::{HashMap, HashSet};

/// Decorators that leave the function reachable through its own name only.
const TRANSPARENT: &[&str] = &["property", "classmethod", "staticmethod", "setter", "getter", "deleter", "abstractmethod", "overload"];

/// What the program needs beyond the prelude.
#[derive(Default)]
pub(super) struct Needs {
    pub reflecting: bool,
    pub complex: bool,
    pub names: BTreeSet<String>,
    pub patterns: BTreeSet<String>,
    pub pattern_flags: BTreeSet<i64>,
}

/// An `import` statement: the package it runs in, the module name, the relative level and the
/// imported names.
pub(super) struct Request {
    pub package: String,
    pub name: String,
    pub level: u32,
    pub from: Vec<String>,
}

/// A function that is compiled only once it is reached.
struct Waiting {
    code: Rc<Code>,
    scope: Scope,
    /// The class of a method at the top of its module.
    class: Option<String>,
    method: bool,
}

/// Where a code object belongs.
#[derive(Clone)]
struct Scope {
    module: Rc<str>,
    package: Rc<str>,
    library: bool,
    /// Global names bound to a module by an import.
    modules: Rc<HashMap<String, String>>,
}

#[derive(Default)]
pub(super) struct Reach {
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
    /// `from module import name`: what a global of the importing module stands for.
    links: HashMap<(String, String), (String, String)>,
    /// Classes whose registration or decorator may reach them without a name.
    open_classes: HashSet<(String, String)>,
    protocols: HashSet<String>,
    waiting: Vec<Waiting>,
    seen: BTreeSet<*const Code>,
}

fn const_of(code: &Code, j: Option<usize>) -> Option<&Value> {
    match code.ops.get(j?)? {
        P::LoadConst(k) => code.consts.get(*k as usize),
        _ => None,
    }
}

fn child_of(value: &Value) -> Option<&Rc<Code>> {
    match value {
        Value::Obj(o) => match &o.kind {
            Kind::Code(child) => Some(child),
            _ => None,
        },
        _ => None,
    }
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

impl Reach {
    /// The functions that were left out.
    pub fn left_out(&self) -> impl Iterator<Item = &Rc<Code>> {
        self.waiting.iter().map(|w| &w.code)
    }

    /// Special methods the runtime and the prelude call on their own.
    pub fn protocols(&mut self, names: impl Iterator<Item = String>) { self.protocols.extend(names); }

    /// Names the native modules read from objects of the program.
    pub fn mention_attributes(&mut self, source: &str) {
        let words = source.split(|c: char| c != '_' && !c.is_alphanumeric());
        self.protocols.extend(words.filter(|w| is_special(w)).map(str::to_owned));
        for piece in source.split('.').skip(1) {
            let end = piece.find(|c: char| c != '_' && !c.is_alphanumeric()).unwrap_or(piece.len());
            self.anywhere.insert(piece[..end].to_owned());
        }
    }

    fn mention_value(&mut self, value: &Value, module: &str, joined: bool) {
        if let Some(text) = value.as_str() {
            if !is_identifier(text) { return; }
            // One or two underscores alone would reach everything.
            let part = text.ends_with('_') || (joined && text.starts_with('_'));
            if text.len() > 3 && part && !is_special(text) { self.affixes.insert(text.to_owned()); }
            self.texts.insert((module.to_owned(), text.to_owned()));
            self.anywhere.insert(text.to_owned());
        } else if let Some(items) = value.tuple_items() {
            for item in items.iter() { self.mention_value(item, module, false); }
        }
    }

    pub fn program(&mut self, code: &Rc<Code>) { self.start(code, "__main__", "", false); }

    pub fn library(&mut self, code: &Rc<Code>, module: &str, package: &str) { self.start(code, module, package, true); }

    fn start(&mut self, code: &Rc<Code>, module: &str, package: &str, library: bool) {
        let modules = Rc::new(imported_modules(code, package));
        let scope = Scope { module: module.into(), package: package.into(), library, modules };
        self.visit(code, &scope);
    }

    /// `module` is imported somewhere, whether or not it exists.
    pub fn import(&mut self, module: &str) { self.imported.extend(chain(module)); }

    /// Compiles the waiting functions that are reached by now. Whether there were any.
    pub fn settle(&mut self, is_module: impl Fn(&str) -> bool) -> bool {
        for (object, name) in std::mem::take(&mut self.through) {
            if self.imported.contains(&object) || is_module(&object) {
                self.within.insert((object, name));
            } else {
                self.anywhere.insert(name);
            }
        }
        loop {
            let copied: Vec<_> = self.copies.iter()
                .flat_map(|(to, from)| self.within.iter().filter(move |(m, _)| m == to).map(move |(_, n)| (from.clone(), n.clone())))
                .collect();
            let before = self.within.len();
            self.within.extend(copied);
            let linked: Vec<_> = self.links.iter().filter(|(to, _)| self.mentions(&to.0, &to.1)).map(|(_, from)| from.clone()).collect();
            self.within.extend(linked);
            if before == self.within.len() { break; }
        }
        let (reached, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting).into_iter().partition(|w| self.reaches(w));
        self.waiting = rest;
        for w in &reached { self.visit(&w.code, &w.scope); }
        !reached.is_empty()
    }

    /// Whether a global of `module` is used.
    fn mentions(&self, module: &str, name: &str) -> bool {
        let has = |set: &HashSet<(String, String)>, module: &str| set.contains(&(module.to_owned(), name.to_owned()));
        has(&self.within, module) || has(&self.texts, module) || has(&self.texts, "__main__")
    }

    fn reaches(&self, w: &Waiting) -> bool {
        let (name, module) = (&*w.code.name, &*w.scope.module);
        if let Some(class) = &w.class {
            if !self.mentions(module, class) && !self.open_classes.contains(&(module.to_owned(), class.clone())) { return false; }
        }
        if w.method && self.protocols.contains(name) && name != "__annotate__" { return true; }
        self.mentions(module, name)
            || self.affixes.iter().any(|a| matches_affix(a, name))
            || ((w.method || name == "__annotate__") && self.anywhere.contains(name))
    }

    /// Adds what `code` refers to, and the functions it defines.
    fn visit(&mut self, code: &Rc<Code>, scope: &Scope) {
        if !self.seen.insert(Rc::as_ptr(code)) { return; }
        let at_module = &*code.name == "<module>";
        let labels = labels(code);
        let locals = imported_modules(code, &scope.package);
        let mut skipped = 0;
        // The module the attribute being read belongs to.
        let mut base: Option<String> = None;
        for (j, op) in code.ops.iter().enumerate() {
            if j < skipped { continue; }
            let from = base.take();
            match *op {
                P::ImportName(n) => {
                    let Some(name) = name_of(code, n) else { continue };
                    let level = import_level(code, j);
                    let from: Vec<String> = const_of(code, j.checked_sub(1))
                        .and_then(Value::tuple_items)
                        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default();
                    if from.iter().any(|f| f == "*") {
                        if let Ok(target) = resolve(Some(&*scope.package), &name, level) { self.copies.insert((scope.module.to_string(), target)); }
                    }
                    let target = resolve(Some(&*scope.package), &name, level).unwrap_or_default();
                    for (name, alias) in from_imports(code, j) {
                        let item = (target.clone(), name);
                        match alias {
                            Some(alias) if at_module => { self.links.insert((scope.module.to_string(), alias), item); }
                            _ => { self.within.insert(item); }
                        }
                    }
                    self.requests.push(Request { package: scope.package.to_string(), name, level, from });
                }
                P::LoadAttr(n) | P::LoadMethod(n) => {
                    let Some(name) = name_of(code, n) else { continue };
                    if regex::FUNCTIONS.contains(&name.as_str()) {
                        if let Some(s) = (1..=4).find_map(|k| const_of(code, Some(j + k)).and_then(Value::as_str)) {
                            self.needs.patterns.insert(s.to_owned());
                        }
                    }
                    if let Some(bits) = regex::flag_value(&name) { self.needs.pattern_flags.insert(bits); }
                    self.needs.names.insert(format!(".{name}"));
                    match from {
                        Some(module) => {
                            base = Some(format!("{module}.{name}"));
                            self.through.insert((module, name));
                        }
                        None => { self.anywhere.insert(name); }
                    }
                }
                P::LoadGlobal(n) | P::LoadName(n) | P::LoadClassDeref(n) | P::LoadFromDictOrGlobals(n) => {
                    let Some(name) = name_of(code, n) else { continue };
                    if scope.library && at_module && name == "__name__" {
                        if let Some(end) = main_guard(code, j) {
                            skipped = end;
                            continue;
                        }
                    }
                    self.needs.reflecting |= REFLECTIVE.contains(&name.as_str());
                    self.needs.complex |= name == "complex";
                    self.needs.names.insert(name.clone());
                    base = scope.modules.get(&name).cloned();
                    self.within.insert((scope.module.to_string(), name));
                }
                P::LoadFast(n) => base = code.varnames.get(n as usize).and_then(|name| locals.get(&**name)).cloned(),
                P::LoadConst(k) => {
                    let Some(value) = code.consts.get(k as usize) else { continue };
                    if let Some(child) = child_of(value) {
                        self.define(code, j, child, scope, at_module);
                    } else if !labels.contains(&j) {
                        self.needs.complex |= matches!(value, Value::Obj(o) if matches!(o.kind, Kind::Complex(..)));
                        let joined = matches!(code.ops.get(j + 1), Some(P::Binary(BinOp::Add) | P::BuildString(_)));
                        self.mention_value(value, &scope.module, joined);
                    }
                }
                _ => {}
            }
        }
    }

    fn define(&mut self, code: &Rc<Code>, j: usize, child: &Rc<Code>, scope: &Scope, at_module: bool) {
        if at_module && child.has(CO_CLASS_BODY) && !plain_class(code, j, child) {
            self.open_classes.insert((scope.module.to_string(), child.name.to_string()));
        }
        let method = code.has(CO_CLASS_BODY);
        let waits = scope.library && (at_module || method) && !child.has(CO_CLASS_BODY) && plain_function(code, j, child);
        if !waits { return self.visit(child, scope); }
        let top_level = method && !code.qualname.contains('.');
        let class = top_level.then(|| code.name.to_string());
        self.waiting.push(Waiting { code: child.clone(), scope: scope.clone(), class, method });
    }
}

/// The names a `from` import at `j` reads with the global names it binds them to.
fn from_imports(code: &Code, j: usize) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut i = j + 1;
    while let Some(P::ImportFrom(n)) = code.ops.get(i) {
        let alias = match code.ops.get(i + 1) {
            Some(P::StoreName(n) | P::StoreGlobal(n)) => name_of(code, *n),
            _ => None,
        };
        out.extend(name_of(code, *n).map(|name| (name, alias)));
        i += 2;
    }
    out
}

fn import_level(code: &Code, j: usize) -> u32 {
    match const_of(code, j.checked_sub(2)) {
        Some(Value::Int(l)) => *l as u32,
        _ => 0,
    }
}

/// The names that `import` statements directly in `code` bind to modules. A name imported from a
/// module is listed too, since it can be a submodule.
fn imported_modules(code: &Code, package: &str) -> HashMap<String, String> {
    let stored = |j: usize| match code.ops.get(j) {
        Some(P::StoreName(n) | P::StoreGlobal(n)) => name_of(code, *n),
        Some(P::StoreFast(n)) => code.varnames.get(*n as usize).map(|n| n.to_string()),
        _ => None,
    };
    let (mut out, mut bound) = (HashMap::new(), HashSet::new());
    for (j, op) in code.ops.iter().enumerate() {
        let P::ImportName(n) = *op else { continue };
        let Some(Ok(module)) = name_of(code, n).map(|name| resolve(Some(package), &name, import_level(code, j))) else { continue };
        let mut i = j + 1;
        if let Some(alias) = stored(i) {
            let whole = module.split('.').next().unwrap_or(&module).to_owned();
            bound.insert(i);
            out.insert(alias, if module.contains('.') && import_level(code, j) == 0 { whole } else { module });
            continue;
        }
        while let Some(P::ImportFrom(n)) = code.ops.get(i) {
            let (Some(name), Some(alias)) = (name_of(code, *n), stored(i + 1)) else { break };
            bound.insert(i + 1);
            out.insert(alias, format!("{module}.{name}"));
            i += 2;
        }
    }
    // A name with other values too says nothing about the object.
    for j in 0..code.ops.len() {
        let cleared = matches!(const_of(code, j.checked_sub(1)), Some(Value::None));
        if bound.contains(&j) || cleared { continue; }
        if let Some(name) = stored(j) { out.remove(&name); }
    }
    out
}

/// The constants that only label something: the public names in `__all__`, the names a `from`
/// import reads, and the name of a class in its own statement.
fn labels(code: &Code) -> HashSet<usize> {
    let mut out = HashSet::new();
    let named = |n: u32, name: &str| name_of(code, n).as_deref() == Some(name);
    let is_item = |i: &usize| matches!(code.ops[*i], P::LoadConst(_) | P::BuildList(_) | P::BuildTuple(_) | P::ListExtend(_) | P::ListAppend(_));
    for (j, op) in code.ops.iter().enumerate() {
        match *op {
            P::StoreName(n) if named(n, "__all__") => out.extend((0..j).rev().take_while(is_item)),
            P::LoadName(n) if named(n, "__all__") && matches!(code.ops.get(j + 1), Some(P::LoadMethod(_))) => {
                out.extend((j + 2..code.ops.len()).take_while(is_item));
            }
            P::StoreName(n) if j > 0 && (named(n, "__qualname__") || named(n, "__module__")) => { out.insert(j - 1); }
            P::ImportName(_) if j > 0 => { out.insert(j - 1); }
            P::LoadBuildClass => out.extend([j + 3]),
            _ => {}
        }
    }
    out
}

/// The end of the block after `if __name__ == "__main__":` whose condition starts at `j`.
fn main_guard(code: &Code, j: usize) -> Option<usize> {
    if const_of(code, Some(j + 1)).and_then(Value::as_str) != Some("__main__") { return None; }
    match (code.ops.get(j + 2)?, code.ops.get(j + 3)?) {
        (P::Compare(_), P::JumpIfFalse(end)) => Some(*end as usize),
        _ => None,
    }
}

fn stores(code: &Code, i: usize, name: &str) -> bool {
    matches!(code.ops.get(i), Some(P::StoreName(n)) if name_of(code, *n).as_deref() == Some(name))
}

/// Whether the function made from the constant at `j` is bound to its own name and nothing else.
fn plain_function(code: &Code, j: usize, child: &Code) -> bool {
    if child.name.starts_with('<') || !matches!(code.ops.get(j + 1), Some(P::MakeFunction(_))) { return false; }
    if &*child.name == "__annotate__" { return true; }
    let decorator = j.checked_sub(1).and_then(|i| match code.ops[i] {
        P::LoadName(n) | P::LoadGlobal(n) | P::LoadAttr(n) => name_of(code, n),
        _ => None,
    });
    let transparent = decorator.is_some_and(|d| TRANSPARENT.contains(&d.as_str()));
    stores(code, j + 2, &child.name)
        || (transparent && matches!(code.ops.get(j + 2), Some(P::Call(1))) && stores(code, j + 3, &child.name))
}

/// Whether a class statement only creates the class: no decorator and no keyword.
fn plain_class(code: &Code, j: usize, child: &Code) -> bool {
    let Some(end) = (j..code.ops.len()).find(|&i| stores(code, i, &child.name)) else { return false };
    matches!(code.ops[end - 1], P::Call(_)) && !matches!(code.ops[end - 2], P::Call(_))
}

/// A function with the signature of `code` that raises `why` when it runs.
pub(super) fn stub(it: &mut Interp, code: &Code, why: &str) -> Result<Rc<Code>, String> {
    let text = format!("def f():\n    raise NotImplementedError({why:?})\n");
    let module = it.compile_source(&text, &code.filename).map_err(|e| it.format_exception(&e))?;
    let body = module.consts.iter().find_map(|v| match v {
        Value::Obj(o) => match &o.kind {
            Kind::Code(child) => Some(child.clone()),
            _ => None,
        },
        _ => None,
    });
    let body = body.ok_or("the stub was not compiled")?;
    Ok(Rc::new(Code {
        name: code.name.clone(),
        qualname: code.qualname.clone(),
        filename: code.filename.clone(),
        first_line: code.first_line,
        ops: body.ops.clone(),
        lines: vec![code.first_line; body.ops.len()],
        consts: body.consts.clone(),
        names: body.names.clone(),
        varnames: code.varnames.clone(),
        cellvars: Vec::new(),
        freevars: code.freevars.clone(),
        argcount: code.argcount,
        posonly: code.posonly,
        kwonly: code.kwonly,
        flags: code.flags,
        cell_args: Vec::new(),
        doc: code.doc.clone(),
        pyobj: Default::default(),
        info: Default::default(),
        shared: Default::default(),
    }))
}
