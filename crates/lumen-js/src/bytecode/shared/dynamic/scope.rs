//! Static scope resolution for ahead-of-time dynamic code.
//!
//! The hosted interpreter finds free names through environments at run time. Native code has no
//! environments, so every name is resolved here once: to a global, or to a cell that the closure
//! that needs it receives as an upvalue. Classes are planned here too: every member becomes a
//! unit created where the class is evaluated, with the class's own bindings in cells.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::{ArrayElem, Class, ClassMember, Expr, Function, MemberKind, PropKey, Stmt};
use crate::bytecode::{CapInit, Chunk, Op};

pub(super) type UnitId = usize;

/// A binding of a class evaluation that the creator keeps in a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    /// The object instances inherit from, home of the instance members.
    Proto,
    /// The constructor, home of the static members.
    Ctor,
    /// The value of the `extends` clause.
    Parent,
    /// The class's own name inside its body, in its TDZ until the keys are evaluated.
    Name,
    /// The closure that defines the instance fields, or undefined.
    Fields,
    /// The key of the member with this index, computed once.
    Key(usize),
}

/// A variable that lives in a cell of its declaring activation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Binding {
    /// A captured binding of a function activation.
    Cap(UnitId, Rc<str>),
    /// A captured binding of a block of the function: block slot and name.
    Blk(UnitId, u16, Rc<str>),
    /// The closure `.0` itself, which its creator `.1` stores in a cell it hands over.
    Callee(UnitId, UnitId),
    /// A binding of the class site `.1` evaluated by unit `.0`.
    Class(UnitId, usize, Part),
}

impl Binding {
    pub(super) fn owner(&self) -> UnitId {
        match self {
            Self::Cap(u, _) | Self::Blk(u, ..) | Self::Class(u, ..) => *u,
            Self::Callee(_, creator) => *creator,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Place {
    /// A global by name. `library` is set when no program binding declares it.
    Global { name: String, library: bool },
    Cell(Binding),
    /// The namespace object of a module.
    Namespace(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    Ctor,
    Method,
    StaticMethod,
    Fields,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ClassRole {
    pub site: usize,
    pub role: Role,
}

pub(super) struct Unit {
    pub func: Rc<Function>,
    pub chunk: Rc<Chunk>,
    /// The creating unit and the block environment slot the closure is created in.
    pub parent: Option<(UnitId, Option<u16>)>,
    pub module: usize,
    pub root: bool,
    /// Children by index into the chunk's function templates, then those of its classes.
    pub children: Vec<UnitId>,
    /// Cells of other activations this closure carries.
    pub upvals: Vec<Binding>,
    /// Cells this activation owns, in register order.
    pub cells: Vec<Binding>,
    pub role: Option<ClassRole>,
}

pub(super) struct Module {
    /// Prepended to the global names of this module's top-level bindings.
    pub prefix: String,
    /// Local name to `(module, exported name)`.
    pub imports: HashMap<String, (usize, String)>,
    /// Exported name to the module and local name that hold it. The local name `*` is the
    /// namespace of the module.
    pub exports: HashMap<String, (usize, String)>,
    /// Names declared at the top level.
    pub top: Vec<String>,
    pub root: UnitId,
}

/// How a member's key is known.
pub(super) enum Key {
    Text(String),
    /// Evaluated when the class is, by this unit.
    Computed(UnitId),
}

pub(super) struct Member {
    pub kind: MemberKind,
    pub is_static: bool,
    pub key: Key,
    pub private: bool,
    /// The method, accessor, static block, or the thunk that yields a static field's value.
    pub unit: Option<UnitId>,
}

pub(super) struct ClassSite {
    pub unit: UnitId,
    pub name: Option<Rc<str>>,
    pub heritage: Option<UnitId>,
    pub ctor: UnitId,
    pub derived: bool,
    pub fields: Option<UnitId>,
    pub members: Vec<Member>,
    pub privates: Vec<String>,
    /// Source order of the `MakeClass` operand in the creating chunk.
    pub cidx: u32,
}

#[derive(Default)]
pub(super) struct Plan {
    pub units: Vec<Unit>,
    pub modules: Vec<Module>,
    pub by_chunk: HashMap<usize, UnitId>,
    pub classes: Vec<ClassSite>,
}

pub(super) fn cap_name(c: &CapInit) -> &str {
    match c {
        CapInit::Param(_, n) | CapInit::Var(n) | CapInit::Fn(_, n) | CapInit::Lexical(n, _) => n,
    }
}

/// The text of a class member key that needs no evaluation.
fn static_key(key: &PropKey) -> Result<Option<String>, String> {
    Ok(match key {
        PropKey::Ident(n) => Some(n.clone()),
        PropKey::Str(s) => Some(s.to_string()),
        PropKey::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => Some(format!("{}", *n as i64)),
        PropKey::Num(_) => return Err("a fractional numeric class member key".into()),
        PropKey::Computed(_) => None,
    })
}

fn thunk(body: Vec<Stmt>, arrow: bool) -> Function {
    let mut f = Function::synthetic(None, body, true, !arrow);
    f.is_arrow = arrow;
    f
}

/// The class with each `accessor x` member replaced by a private backing field and a getter/setter pair.
fn expand_accessors(class: &Rc<Class>) -> Result<Rc<Class>, String> {
    if !class.members.iter().any(|m| m.kind == MemberKind::Accessor) {
        return Ok(class.clone());
    }
    let mut out = (**class).clone();
    out.members.clear();
    for m in &class.members {
        if m.kind != MemberKind::Accessor {
            out.members.push(m.clone());
            continue;
        }
        let name = match &m.key {
            PropKey::Ident(n) if !n.starts_with('#') => n.clone(),
            PropKey::Str(n) => n.to_string(),
            _ => return Err("auto-accessors are not supported for a private or computed name".into()),
        };
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
            return Err("auto-accessors are not supported for this name".into());
        }
        let backing = format!("#__accessor_{name}");
        let kw = if m.is_static { "static " } else { "" };
        let src = format!("(class {{ {kw}get {name}() {{ return this.{backing}; }} {kw}set {name}(v) {{ this.{backing} = v; }} }})");
        let parsed = crate::parser::with_eager_bodies(|| crate::parser::parse_script(&src, false))
            .map_err(|e| e.message.to_string())?;
        let class_of = |e: Expr| match e {
            Expr::Class(c) => Some(c),
            Expr::Paren(p) => match *p {
                Expr::Class(c) => Some(c),
                _ => None,
            },
            _ => None,
        };
        let Some(Stmt::Expr(e)) = parsed.into_iter().next() else { return Err("auto-accessor expansion".into()) };
        let Some(pair) = class_of(e) else { return Err("auto-accessor expansion".into()) };
        out.members.push(ClassMember {
            key: PropKey::Ident(backing),
            kind: MemberKind::Field,
            is_static: m.is_static,
            func: None,
            value: m.value.clone(),
            decorators: Vec::new(),
        });
        out.members.extend(pair.members.iter().cloned());
    }
    Ok(Rc::new(out))
}

fn call_intrinsic(args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(Expr::Ident(crate::bytecode::class_fields::DEFINE_FIELD.to_string())),
        args: args.into_iter().map(ArrayElem::Item).collect(),
        optional: false,
        pos: crate::ast::NO_POS,
    }
}

impl Plan {
    pub(super) fn add(
        &mut self, func: Rc<Function>, parent: Option<(UnitId, Option<u16>)>, module: usize, root: bool,
    ) -> Result<UnitId, String> {
        self.add_unit(func, parent, module, root, None, false)
    }

    fn add_unit(
        &mut self, func: Rc<Function>, parent: Option<(UnitId, Option<u16>)>, module: usize, root: bool,
        role: Option<ClassRole>, derived: bool,
    ) -> Result<UnitId, String> {
        let compiled = crate::bytecode::with_relaxed_arguments(|| {
            if derived { crate::bytecode::compile_derived(&func) } else { crate::bytecode::compile(&func) }
        });
        let chunk = compiled.ok_or_else(|| {
            let why = crate::bytecode::take_bail_reason().unwrap_or_else(|| "an unsupported construct".into());
            let head = func.source.head(60).unwrap_or_default().replace('\n', " ");
            format!("function {} ({head}) uses constructs outside the supported JavaScript subset: {why}",
                func.name.as_deref().unwrap_or("<anonymous>"))
        })?;
        let id = self.units.len();
        self.by_chunk.insert(Rc::as_ptr(&chunk) as usize, id);
        let mut cells = Vec::new();
        if !root {
            for init in &chunk.cap_inits {
                cells.push(Binding::Cap(id, cap_name(init).into()));
            }
            if chunk.env_this && !func.is_arrow {
                cells.push(Binding::Cap(id, "this".into()));
            }
        }
        for op in &chunk.ops {
            if let Op::BlkDecl(slot, k, _) = *op {
                let b = Binding::Blk(id, slot, chunk.names[k as usize].clone());
                if !cells.contains(&b) {
                    cells.push(b);
                }
            }
        }
        self.units.push(Unit {
            func, chunk: chunk.clone(), parent, module, root, children: vec![], upvals: vec![], cells, role,
        });
        for fidx in 0..chunk.funcs.len() {
            let site = chunk.ops.iter().enumerate().find_map(|(pc, op)| match *op {
                Op::MakeClosure(f, _) | Op::InitMethod(f, ..) if f as usize == fidx => Some(
                    pc.checked_sub(1).and_then(|p| match chunk.ops[p] {
                        Op::InEnv(s) => Some(s),
                        _ => None,
                    }),
                ),
                _ => None,
            });
            let child = self.add(chunk.funcs[fidx].clone(), Some((id, site.flatten())), module, false)?;
            self.units[id].children.push(child);
        }
        for (pc, op) in chunk.ops.iter().enumerate() {
            if let Op::MakeClass(cidx, _) = *op {
                let env = pc.checked_sub(1).and_then(|p| match chunk.ops[p] {
                    Op::InEnv(s) => Some(s),
                    _ => None,
                });
                self.add_class(id, cidx, chunk.classes[cidx as usize].clone(), env, module)?;
            }
        }
        Ok(id)
    }

    fn child(
        &mut self, creator: UnitId, env: Option<u16>, module: usize, func: Function, role: Option<ClassRole>,
        derived: bool,
    ) -> Result<UnitId, String> {
        let id = self.add_unit(Rc::new(func), Some((creator, env)), module, false, role, derived)?;
        self.units[creator].children.push(id);
        Ok(id)
    }

    fn add_class(
        &mut self, creator: UnitId, cidx: u32, class: Rc<Class>, env: Option<u16>, module: usize,
    ) -> Result<(), String> {
        if !class.decorators.is_empty() || class.members.iter().any(|m| !m.decorators.is_empty()) {
            return Err("decorators are not supported".into());
        }
        let class = expand_accessors(&class)?;
        let site = self.classes.len();
        let derived = class.superclass.is_some();
        let mut privates: Vec<String> = Vec::new();
        for m in &class.members {
            if let PropKey::Ident(n) = &m.key {
                if n.starts_with('#') && !privates.contains(n) {
                    privates.push(n.clone());
                }
            }
        }
        self.classes.push(ClassSite {
            unit: creator, name: class.name.as_deref().map(Rc::from), heritage: None, ctor: 0, derived,
            fields: None, members: Vec::new(), privates, cidx,
        });
        let cell = |part| Binding::Class(creator, site, part);
        for part in [Part::Proto, Part::Ctor, Part::Parent, Part::Fields] {
            self.units[creator].cells.push(cell(part));
        }
        if class.name.is_some() {
            self.units[creator].cells.push(cell(Part::Name));
        }
        let role = |role| Some(ClassRole { site, role });

        let heritage = match &class.superclass {
            Some(e) => {
                let body = vec![Stmt::Return(Some((**e).clone()))];
                Some(self.child(creator, env, module, thunk(body, true), None, false)?)
            }
            None => None,
        };
        let ctor_func = class
            .members
            .iter()
            .find(|m| m.kind == MemberKind::Constructor)
            .and_then(|m| m.func.clone())
            .unwrap_or_else(|| Rc::new(crate::eval::default_constructor(derived)));
        let ctor = self.add_unit(ctor_func, Some((creator, env)), module, false, role(Role::Ctor), derived)?;
        self.units[creator].children.push(ctor);

        let mut members = Vec::new();
        let mut field_stmts = Vec::new();
        for (i, m) in class.members.iter().enumerate() {
            if m.kind == MemberKind::Constructor {
                continue;
            }
            if m.kind == MemberKind::Accessor {
                return Err("auto-accessors are not supported".into());
            }
            let private = matches!(&m.key, PropKey::Ident(n) if n.starts_with('#'));
            let key = match static_key(&m.key)? {
                Some(k) if private => Key::Text(format!("\0{k}\u{1}{site}")),
                Some(k) => Key::Text(k),
                None => {
                    let PropKey::Computed(e) = &m.key else { unreachable!() };
                    let body = vec![Stmt::Return(Some(e.clone()))];
                    Key::Computed(self.child(creator, env, module, thunk(body, true), None, false)?)
                }
            };
            let mut unit = None;
            match m.kind {
                MemberKind::Method | MemberKind::Get | MemberKind::Set | MemberKind::StaticBlock => {
                    let func = m.func.clone().ok_or("a class member without a body")?;
                    let r = if m.is_static || m.kind == MemberKind::StaticBlock { Role::StaticMethod } else { Role::Method };
                    let id = self.add_unit(func, Some((creator, env)), module, false, role(r), false)?;
                    self.units[creator].children.push(id);
                    unit = Some(id);
                }
                MemberKind::Field if m.is_static => {
                    if matches!(key, Key::Computed(_)) {
                        self.units[creator].cells.push(cell(Part::Key(members.len())));
                    }
                    if let Some(init) = &m.value {
                        let body = vec![Stmt::Return(Some(init.clone()))];
                        unit = Some(self.child(creator, env, module, thunk(body, false), role(Role::StaticMethod), false)?);
                    }
                }
                MemberKind::Field => {
                    let init = m.value.clone().unwrap_or(Expr::Undefined);
                    field_stmts.push(match &key {
                        Key::Text(k) => Stmt::Expr(call_intrinsic(vec![Expr::Str(k.as_str().into()), init, Expr::Bool(false)])),
                        Key::Computed(_) => {
                            self.units[creator].cells.push(cell(Part::Key(members.len())));
                            Stmt::Expr(Expr::Assign {
                                op: "=",
                                target: Box::new(Expr::Index {
                                    obj: Box::new(Expr::This),
                                    index: Box::new(Expr::Ident(format!("%fk{}%", members.len()))),
                                    optional: false,
                                }),
                                value: Box::new(init),
                            })
                        }
                    });
                }
                MemberKind::Constructor | MemberKind::Accessor => {}
            }
            members.push(Member { kind: m.kind, is_static: m.is_static, key, private, unit });
        }
        let fields = Some(self.child(creator, env, module, thunk(field_stmts, false), role(Role::Fields), false)?);
        let s = &mut self.classes[site];
        s.heritage = heritage;
        s.ctor = ctor;
        s.fields = fields;
        s.members = members;
        Ok(())
    }

    fn blk_parent(&self, u: UnitId, slot: u16) -> Option<u16> {
        self.units[u].chunk.ops.iter().find_map(|op| match *op {
            Op::BlkNew(s, parent) if s == slot && parent != u16::MAX => Some(parent),
            _ => None,
        })
    }

    fn blk_has(&self, u: UnitId, slot: u16, name: &str) -> bool {
        let chunk = &self.units[u].chunk;
        chunk.ops.iter().any(|op| matches!(*op, Op::BlkDecl(s, k, _) if s == slot && &*chunk.names[k as usize] == name))
    }

    /// The global that denotes a binding of module `m`.
    pub(super) fn key(&self, m: usize, name: &str) -> String {
        format!("{}{name}", self.modules[m].prefix)
    }

    /// What a free name of `u` denotes.
    pub(super) fn resolve(&self, u: UnitId, name: &str) -> Place {
        let mut cur = u;
        while let Some((p, site)) = self.units[cur].parent {
            if let Some(r) = self.units[cur].role {
                let class = &self.classes[r.site];
                if class.name.as_deref() == Some(name) {
                    return Place::Cell(Binding::Class(p, r.site, Part::Name));
                }
                let computed = name.strip_prefix("%fk").and_then(|s| s.strip_suffix('%')).and_then(|s| s.parse().ok());
                if let Some(i) = computed {
                    return Place::Cell(Binding::Class(p, r.site, Part::Key(i)));
                }
            }
            let mut slot = site;
            while let Some(s) = slot {
                if self.blk_has(p, s, name) {
                    return Place::Cell(Binding::Blk(p, s, name.into()));
                }
                slot = self.blk_parent(p, s);
            }
            if self.units[p].chunk.cap_inits.iter().any(|c| cap_name(c) == name) {
                return if self.units[p].root {
                    Place::Global { name: self.key(self.units[p].module, name), library: false }
                } else {
                    Place::Cell(Binding::Cap(p, name.into()))
                };
            }
            cur = p;
        }
        let module = self.units[u].module;
        if let Some((target, exported)) = self.modules[module].imports.get(name) {
            let (m, local) = self.modules[*target].exports.get(exported).cloned().unwrap_or((*target, exported.clone()));
            return if local == "*" {
                Place::Namespace(m)
            } else {
                Place::Global { name: self.key(m, &local), library: false }
            };
        }
        Place::Global { name: name.to_string(), library: true }
    }

    /// The cell holding the receiver an arrow function reads lexically, or None at module level.
    pub(super) fn this_cell(&self, u: UnitId) -> Option<Binding> {
        let mut cur = u;
        while self.units[cur].func.is_arrow {
            cur = self.units[cur].parent?.0;
        }
        (!self.units[cur].root).then(|| Binding::Cap(cur, "this".into()))
    }

    /// The class member `u` is, or the one an arrow function chain around it belongs to.
    pub(super) fn class_role(&self, u: UnitId) -> Option<ClassRole> {
        let mut cur = u;
        loop {
            if let Some(r) = self.units[cur].role {
                return Some(r);
            }
            if !self.units[cur].func.is_arrow {
                return None;
            }
            cur = self.units[cur].parent?.0;
        }
    }

    pub(super) fn class_cell(&self, site: usize, part: Part) -> Binding {
        Binding::Class(self.classes[site].unit, site, part)
    }

    /// The object whose prototype is the `super` base of `u`.
    pub(super) fn home(&self, u: UnitId) -> Option<Binding> {
        let r = self.class_role(u)?;
        let part = if r.role == Role::StaticMethod { Part::Ctor } else { Part::Proto };
        Some(self.class_cell(r.site, part))
    }

    /// The unique key of private name `name` as seen from `u`.
    pub(super) fn private_key(&self, u: UnitId, name: &str) -> Option<String> {
        let mut cur = u;
        loop {
            if let Some(r) = self.units[cur].role {
                if self.classes[r.site].privates.iter().any(|p| p == name) {
                    return Some(format!("\0{name}\u{1}{}", r.site));
                }
            }
            cur = self.units[cur].parent?.0;
        }
    }

    fn direct_needs(&self, u: UnitId, out: &mut Vec<Binding>) {
        let chunk = &self.units[u].chunk;
        let mut push = |b: Binding| {
            if !out.contains(&b) {
                out.push(b);
            }
        };
        let role = self.class_role(u);
        if let Some(r) = self.units[u].role {
            if r.role == Role::Ctor && !self.classes[r.site].derived {
                push(self.class_cell(r.site, Part::Fields));
            }
        }
        for op in &chunk.ops {
            let name = match *op {
                Op::LoadName(k, _) | Op::LoadNameForCall(k, _) | Op::StoreName(k) | Op::StoreNameCached(k, _)
                | Op::UpdateName(k, _) | Op::UpdateNameCached(k, _, _) | Op::TypeofName(k) => Some(k),
                _ => None,
            };
            if let Some(k) = name {
                if let Place::Cell(b) = self.resolve(u, &chunk.names[k as usize]) {
                    push(b);
                }
            }
            match op {
                Op::LoadCallee => {
                    if let Some((creator, _)) = self.units[u].parent {
                        push(Binding::Callee(u, creator));
                    }
                }
                Op::LoadLexicalThis => {
                    if let Some(b) = self.this_cell(u) {
                        push(b);
                    }
                }
                Op::SuperBase | Op::SuperGet(_) | Op::SuperGetElem | Op::SuperMethod(..) | Op::SuperMethodElem(_) => {
                    if let Some(b) = self.home(u) {
                        push(b);
                    }
                }
                Op::SuperCtor | Op::SuperCall(_) | Op::SuperCallSpread(_) => {
                    if let Some(b) = self.this_cell(u) {
                        push(b);
                    }
                    if let Some(r) = role {
                        push(self.class_cell(r.site, Part::Proto));
                        push(self.class_cell(r.site, Part::Fields));
                        push(self.class_cell(r.site, Part::Parent));
                    }
                }
                _ => {}
            }
        }
    }

    /// Fill every unit's upvalue list. Children come after their parents.
    pub(super) fn close(&mut self) -> Result<(), String> {
        for u in (0..self.units.len()).rev() {
            let mut needs = Vec::new();
            self.direct_needs(u, &mut needs);
            for &c in &self.units[u].children {
                for b in &self.units[c].upvals {
                    if !needs.contains(b) {
                        needs.push(b.clone());
                    }
                }
            }
            needs.retain(|b| b.owner() != u);
            if needs.len() > 255 {
                return Err("too many captured variables".into());
            }
            self.units[u].upvals = needs;
        }
        Ok(())
    }

    pub(super) fn cell_index(&self, u: UnitId, b: &Binding) -> Option<usize> {
        self.units[u].cells.iter().position(|c| c == b)
    }

    pub(super) fn upval_index(&self, u: UnitId, b: &Binding) -> Option<usize> {
        self.units[u].upvals.iter().position(|c| c == b)
    }
}
