//! The classes of a script and the scripts it loads, collected from the syntax tree: their members,
//! their bases, and the types their declarations name.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::{self, BinOp, Class as AstClass, Expr, ExprKind, Extends, Func, Lit, Member, TypeRef, VarDecl};
use crate::runtime::Runtime;
use crate::value::vt;

/// A type as the declarations of a script name it.
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Any,
    Void,
    Nil,
    /// A builtin type by its `vt` id.
    Builtin(i64),
    Array(Rc<Ty>),
    Dict(Rc<Ty>, Rc<Ty>),
    /// A named enum: its values are integers.
    Enum,
    /// A script class by its index in the plan.
    Class(usize),
    /// A native class by name.
    Native(Rc<str>),
}

impl Ty {
    pub fn is_any(&self) -> bool {
        matches!(self, Ty::Any)
    }
}

#[derive(Clone, Debug)]
pub enum Base {
    Script(usize),
    Native(Rc<str>),
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: Rc<str>,
    pub ty: Ty,
    pub decl: VarDecl,
}

impl Field {
    /// Whether the property has a setter or a getter; its storage then lives under a raw key.
    pub fn has_accessor(&self) -> bool {
        self.decl.setter.is_some() || self.decl.getter.is_some()
    }
}

#[derive(Clone, Debug)]
pub struct Const {
    pub name: Rc<str>,
    pub decl_ty: Option<TypeRef>,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct ClassPlan {
    pub name: Rc<str>,
    pub ast: Rc<AstClass>,
    pub outer: Option<usize>,
    /// The file the class is declared in, normalized.
    pub path: Rc<str>,
    pub base: Option<Base>,
    pub inner: Vec<(Rc<str>, usize)>,
    pub enums: Vec<Rc<str>>,
    pub fields: Vec<Field>,
    pub statics: Vec<Field>,
    pub consts: Vec<Const>,
    pub methods: Vec<Rc<Func>>,
    pub signals: Vec<Rc<str>>,
}

#[derive(Default)]
pub struct Plan {
    pub classes: Vec<ClassPlan>,
    /// Classes with their bases before them.
    pub order: Vec<usize>,
    /// Script files already loaded, by normalized path, with their main class.
    pub files: HashMap<Rc<str>, usize>,
    pub main: usize,
}

impl Plan {
    /// Collect the main class of the script at `path` and every script it loads.
    pub fn collect(rt: &mut Runtime, class: &AstClass, path: &str) -> Result<Plan, String> {
        let mut plan = Plan::default();
        let key: Rc<str> = crate::compile::normalize_path(path).into();
        plan.main = plan.add(Rc::new(class.clone()), key.clone(), None);
        plan.files.insert(key.clone(), plan.main);
        plan.link(rt)?;
        Ok(plan)
    }

    /// Load the script at `path` (relative to `from`, or `res://`) and return its main class.
    pub fn load(&mut self, rt: &mut Runtime, path: &str) -> Result<usize, String> {
        let key: Rc<str> = crate::compile::normalize_path(path).into();
        if let Some(&c) = self.files.get(&key) {
            return Ok(c);
        }
        if rt.loading.contains(&key) {
            return Err(format!("Cyclic reference to \"{key}\"."));
        }
        let src = rt.loader.as_mut().and_then(|l| l(&key)).ok_or_else(|| format!("Preload file \"res://{key}\" does not exist."))?;
        let parsed = crate::parser::parse(&src).map_err(|e| format!("Could not parse script \"res://{key}\": line {}: {}", e.line, e.msg))?;
        let id = self.add(Rc::new(parsed.class), key.clone(), None);
        self.files.insert(key, id);
        self.link(rt)?;
        Ok(id)
    }

    fn add(&mut self, ast: Rc<AstClass>, path: Rc<str>, outer: Option<usize>) -> usize {
        let name: Rc<str> = match (&ast.name, outer) {
            (Some(n), _) => n.clone(),
            (None, Some(_)) => "?".into(),
            (None, None) => path.rsplit('/').next().unwrap_or(&path).into(),
        };
        let id = self.classes.len();
        self.classes.push(ClassPlan {
            name,
            ast: ast.clone(),
            outer,
            path: path.clone(),
            base: None,
            inner: Vec::new(),
            enums: Vec::new(),
            fields: Vec::new(),
            statics: Vec::new(),
            consts: Vec::new(),
            methods: Vec::new(),
            signals: Vec::new(),
        });
        for m in &ast.members {
            match m {
                Member::Var(v) if v.is_static => self.classes[id].statics.push(Field { name: v.name.clone(), ty: Ty::Any, decl: v.clone() }),
                Member::Var(v) => self.classes[id].fields.push(Field { name: v.name.clone(), ty: Ty::Any, decl: v.clone() }),
                Member::Const(k) => self.classes[id].consts.push(Const { name: k.name.clone(), decl_ty: k.ty.clone(), value: k.value.clone() }),
                Member::Enum(e) => self.enum_members(id, e),
                Member::Func(f) => self.classes[id].methods.push(f.clone()),
                Member::Signal(s) => self.classes[id].signals.push(s.name.clone()),
                Member::Class(inner) => {
                    let sub: Rc<str> = format!("{}.{}", path, inner.name.as_deref().unwrap_or("?")).into();
                    let iid = self.add(inner.clone(), sub, Some(id));
                    self.classes[id].inner.push((inner.name.clone().unwrap_or_else(|| "?".into()), iid));
                }
            }
        }
        order_constants(&mut self.classes[id].consts);
        id
    }

    /// A named enum is one constant holding a dictionary; an unnamed one defines a constant per value.
    /// Values without an expression continue the previous value by one.
    fn enum_members(&mut self, id: usize, e: &ast::EnumDecl) {
        let mut prev: Option<Expr> = None;
        let mut entries: Vec<(Expr, Expr)> = Vec::new();
        for (vname, val, line) in &e.values {
            let v = match val {
                Some(v) => subst(v, &entries),
                None => match &prev {
                    None => Expr::new(ExprKind::Lit(Lit::Int(0)), *line, 0),
                    Some(q) => Expr::new(ExprKind::Binary(BinOp::Add, Box::new(q.clone()), Box::new(Expr::new(ExprKind::Lit(Lit::Int(1)), *line, 0))), *line, 0),
                },
            };
            prev = Some(v.clone());
            if e.name.is_none() {
                self.classes[id].consts.push(Const { name: vname.clone(), decl_ty: None, value: v.clone() });
            }
            entries.push((Expr::new(ExprKind::Lit(Lit::Str(vname.clone())), *line, 0), v));
        }
        if let Some(n) = &e.name {
            self.classes[id].enums.push(n.clone());
            let dict = Expr::new(ExprKind::Dict(entries), e.line, 0);
            self.classes[id].consts.push(Const { name: n.clone(), decl_ty: None, value: dict });
        }
    }

    /// Resolve bases, then the types of every member, for all classes that are not resolved yet.
    fn link(&mut self, rt: &mut Runtime) -> Result<(), String> {
        let mut todo: Vec<usize> = (0..self.classes.len()).filter(|&c| self.classes[c].base.is_none()).collect();
        while let Some(id) = todo.pop() {
            if self.classes[id].base.is_some() {
                continue;
            }
            let ast = self.classes[id].ast.clone();
            let base = match &ast.extends {
                None => Base::Native("RefCounted".into()),
                Some(Extends::Path(p, sub)) => {
                    let path = self.rel_path(id, p);
                    let mut c = self.load(rt, &path)?;
                    for s in sub {
                        c = self.inner_named(c, s).ok_or_else(|| format!("Could not find base class \"{s}\"."))?;
                    }
                    Base::Script(c)
                }
                Some(Extends::Name(names)) => self.base_named(rt, id, names)?,
            };
            self.classes[id].base = Some(base);
        }
        for id in 0..self.classes.len() {
            for i in 0..self.classes[id].fields.len() {
                let decl = self.classes[id].fields[i].decl.clone();
                let ty = self.decl_type(rt, id, decl.ty.as_ref())?;
                self.classes[id].fields[i].ty = ty;
            }
            for i in 0..self.classes[id].statics.len() {
                let decl = self.classes[id].statics[i].decl.clone();
                let ty = self.decl_type(rt, id, decl.ty.as_ref())?;
                self.classes[id].statics[i].ty = ty;
            }
        }
        self.order = self.topo();
        Ok(())
    }

    fn decl_type(&mut self, rt: &mut Runtime, id: usize, t: Option<&TypeRef>) -> Result<Ty, String> {
        match t {
            Some(t) => self.resolve_type(rt, id, t),
            None => Ok(Ty::Any),
        }
    }

    /// The path a relative `extends` or `preload` names, seen from the file of class `id`.
    pub fn rel_path(&self, id: usize, p: &str) -> String {
        if p.starts_with("res://") {
            return crate::compile::normalize_path(p);
        }
        let path = &self.classes[id].path;
        let dir = path.rfind('/').map_or("", |i| &path[..i]);
        crate::compile::normalize_path(&format!("{dir}/{p}"))
    }

    fn inner_named(&self, class: usize, name: &str) -> Option<usize> {
        self.classes[class].inner.iter().find(|(n, _)| &**n == name).map(|(_, i)| *i)
    }

    fn base_named(&mut self, rt: &mut Runtime, id: usize, names: &[Rc<str>]) -> Result<Base, String> {
        let first = &names[0];
        let found = match self.resolve_class(rt, id, first) {
            Some(Ty::Class(c)) => Some(c),
            Some(Ty::Native(n)) if names.len() == 1 => return Ok(Base::Native(n)),
            _ => None,
        };
        let Some(mut c) = found else { return Err(format!("Could not find base class \"{first}\".")) };
        for n in &names[1..] {
            c = self.inner_named(c, n).ok_or_else(|| format!("Could not find base class \"{n}\"."))?;
        }
        Ok(Base::Script(c))
    }

    /// Bases before the classes that extend them.
    fn topo(&self) -> Vec<usize> {
        fn visit(p: &Plan, c: usize, seen: &mut [bool], out: &mut Vec<usize>) {
            if seen[c] {
                return;
            }
            seen[c] = true;
            if let Some(Base::Script(b)) = &p.classes[c].base {
                visit(p, *b, seen, out);
            }
            out.push(c);
        }
        let mut seen = vec![false; self.classes.len()];
        let mut out = Vec::new();
        for c in 0..self.classes.len() {
            visit(self, c, &mut seen, &mut out);
        }
        out
    }

    /// The class or enum `name` denotes seen from class `id`: its own and inherited inner classes,
    /// then the outer classes, then the globals (`class_name` scripts and native classes).
    pub fn resolve_class(&mut self, rt: &mut Runtime, id: usize, name: &str) -> Option<Ty> { self.find_class(rt, id, name, 0) }

    /// [`Plan::resolve_class`], `depth` constants deep.
    fn find_class(&mut self, rt: &mut Runtime, id: usize, name: &str, depth: usize) -> Option<Ty> {
        let mut cur = Some(id);
        while let Some(c) = cur {
            if &*self.classes[c].name == name && self.classes[c].outer.is_none() {
                return Some(Ty::Class(c));
            }
            if let Some(i) = self.inner_named(c, name) {
                return Some(Ty::Class(i));
            }
            let value = self.classes[c].consts.iter().find(|k| &*k.name == name).map(|k| k.value.clone());
            if let Some(t) = value.and_then(|v| self.class_value(rt, c, &v, depth + 1)) {
                return Some(t);
            }
            if self.classes[c].enums.iter().any(|e| &**e == name) {
                return Some(Ty::Enum);
            }
            let mut base = self.classes[c].base.clone();
            while let Some(Base::Script(b)) = base {
                if let Some(i) = self.inner_named(b, name) {
                    return Some(Ty::Class(i));
                }
                base = self.classes[b].base.clone();
            }
            cur = self.classes[c].outer;
        }
        if let Some(path) = rt.global_scripts.get(name).cloned() {
            return self.load(rt, &path).ok().map(Ty::Class);
        }
        rt.class(name).map(|_| Ty::Native(name.into()))
    }

    /// The class or enum a constant of class `c` holds: a preloaded script, or a class reached from
    /// one through its inner classes.
    fn class_value(&mut self, rt: &mut Runtime, c: usize, e: &Expr, depth: usize) -> Option<Ty> {
        if depth > 16 {
            return None;
        }
        match &e.kind {
            ExprKind::Preload(p) => match &p.kind {
                ExprKind::Lit(Lit::Str(s)) => {
                    let path = self.rel_path(c, s);
                    self.load(rt, &path).ok().map(Ty::Class)
                }
                _ => None,
            },
            ExprKind::Ident(n) => self.find_class(rt, c, n, depth),
            ExprKind::Attr { e, name } => match self.class_value(rt, c, e, depth + 1)? {
                Ty::Class(k) => match self.inner_named(k, name) {
                    Some(i) => Some(Ty::Class(i)),
                    None => self.classes[k].enums.iter().any(|x| **x == **name).then_some(Ty::Enum),
                },
                _ => None,
            },
            _ => None,
        }
    }

    /// The type a declaration names, seen from class `id`.
    pub fn resolve_type(&mut self, rt: &mut Runtime, id: usize, t: &TypeRef) -> Result<Ty, String> {
        let first = &*t.path[0];
        if t.path.len() == 1 {
            match first {
                "Variant" => return Ok(Ty::Any),
                "void" => return Ok(Ty::Void),
                "Array" => {
                    return Ok(match t.params.first() {
                        Some(p) => match self.resolve_type(rt, id, p)? {
                            Ty::Any => Ty::Builtin(vt::ARRAY),
                            e => Ty::Array(Rc::new(e)),
                        },
                        None => Ty::Builtin(vt::ARRAY),
                    })
                }
                "Dictionary" => {
                    return Ok(match (t.params.first(), t.params.get(1)) {
                        (Some(k), Some(v)) => match (self.resolve_type(rt, id, k)?, self.resolve_type(rt, id, v)?) {
                            (Ty::Any, Ty::Any) => Ty::Builtin(vt::DICTIONARY),
                            (k, v) => Ty::Dict(Rc::new(k), Rc::new(v)),
                        },
                        _ => Ty::Builtin(vt::DICTIONARY),
                    })
                }
                _ => {}
            }
            if let Some(i) = vt::by_name(first) {
                return Ok(Ty::Builtin(i));
            }
        }
        if crate::builtins::is_engine_enum(&t.path) {
            return Ok(Ty::Enum);
        }
        let mut cur = self.resolve_class(rt, id, first).ok_or_else(|| format!("Could not find type \"{first}\" in the current scope."))?;
        for n in &t.path[1..] {
            let Ty::Class(c) = cur else { return Err(format!("Could not find type \"{n}\" under base \"{first}\".")) };
            cur = match self.inner_named(c, n) {
                Some(i) => Ty::Class(i),
                None if self.classes[c].enums.iter().any(|e| **e == **n) => Ty::Enum,
                None => return Err(format!("Could not find type \"{n}\" under base \"{first}\".")),
            };
        }
        Ok(cur)
    }
}

/// `e` with references to earlier entries of the same enum replaced by their values.
/// Put constants that others use before them. A cycle keeps the written order.
fn order_constants(consts: &mut Vec<Const>) {
    fn visit(at: usize, consts: &[Const], seen: &mut [bool], out: &mut Vec<Const>) {
        if std::mem::replace(&mut seen[at], true) { return; }
        for (other, c) in consts.iter().enumerate() {
            if uses(&consts[at].value, &c.name) { visit(other, consts, seen, out); }
        }
        out.push(consts[at].clone());
    }
    let mut out = Vec::with_capacity(consts.len());
    let mut seen = vec![false; consts.len()];
    for at in 0..consts.len() { visit(at, consts, &mut seen, &mut out); }
    *consts = out;
}

/// Whether a constant expression reads `name`.
fn uses(e: &Expr, name: &str) -> bool {
    match &e.kind {
        ExprKind::Ident(n) => &**n == name,
        ExprKind::Array(items) => items.iter().any(|x| uses(x, name)),
        ExprKind::Dict(entries) => entries.iter().any(|(k, v)| uses(k, name) || uses(v, name)),
        ExprKind::Unary(_, a) | ExprKind::Is { e: a, .. } | ExprKind::As { e: a, .. } | ExprKind::Attr { e: a, .. } => uses(a, name),
        ExprKind::Binary(_, a, b) | ExprKind::Index { e: a, idx: b } => uses(a, name) || uses(b, name),
        ExprKind::Ternary { cond, then, other } => [cond, then, other].iter().any(|x| uses(x, name)),
        ExprKind::Call { callee, args } => uses(callee, name) || args.iter().any(|x| uses(x, name)),
        _ => false,
    }
}

fn subst(e: &Expr, earlier: &[(Expr, Expr)]) -> Expr {
    let sub = |x: &Expr| Box::new(subst(x, earlier));
    let kind = match &e.kind {
        ExprKind::Ident(n) => {
            let found = earlier.iter().rev().find(|(k, _)| matches!(&k.kind, ExprKind::Lit(Lit::Str(s)) if s == n));
            return found.map_or_else(|| e.clone(), |(_, v)| v.clone());
        }
        ExprKind::Binary(op, a, b) => ExprKind::Binary(*op, sub(a), sub(b)),
        ExprKind::Unary(op, a) => ExprKind::Unary(*op, sub(a)),
        ExprKind::Ternary { cond, then, other } => ExprKind::Ternary { cond: sub(cond), then: sub(then), other: sub(other) },
        _ => return e.clone(),
    };
    Expr::new(kind, e.line, e.col)
}
