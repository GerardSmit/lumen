//! JS on the dynamic tier: the adapter that tells the shared lowering what JS means.
//!
//! Functions are translated by [`translate::dynamic`], so the core instructions need nothing
//! from here but [`Adapter::core`] for strict equality. The extension instructions run the
//! JS ops that the hosted interpreter executes through its environments. Here they become
//! [`Step`]s over cells (captured bindings), globals (module-level bindings) and the
//! shared services.

use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{
    self as abi, Hook, Intrinsic as I, NumberFormat, Rules, Service as S, ARITH_AND, CMP_IDENTITY, CMP_STRICT, LIST,
    OBJECT,
};
use lumen_vm::aot_abi::{BOUNDS, MISSING, TYPE, UTF16, ZERO_BASED};
use lumen_vm::bytecode::jit::llvm::dynamic::{Adapter, Const, FunctionFacts, Global, Imm, Program, Step};
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::bytecode::{Insn, Op as V, Proto, CMP_NEGATE};

use super::translate::{self, ext, Dynamic};
use super::JsLang;
use crate::ast::{DeclKind, Function, ImportSpec, MemberKind, Pattern, Stmt};
use crate::bytecode::{CapInit, Op, UpdKind};
use crate::value::Value;

mod library;
mod scope;

use scope::{cap_name, Binding, Key, Module, Part, Place, Plan, Role, UnitId};

/// Registers a step sequence may use besides the cells.
const SCRATCH: usize = 10;

struct JsAdapter {
    plan: Plan,
    protos: Vec<Rc<Proto<JsLang>>>,
    strict: bool,
}

fn sv(service: S, a: usize, b: usize, c: usize, imm: u32) -> Step {
    Step::service(service, a, b, c, imm)
}

fn nm(service: S, a: usize, b: usize, c: usize, name: &str) -> Step {
    Step::named(service, a, b, c, Const::Text(name.as_bytes().to_vec()))
}

fn ld(dst: usize, value: Const) -> Step {
    Step::Load { dst, value }
}

fn cp(a: usize, b: usize) -> Step {
    sv(S::Copy, a, b, 0, 0)
}

fn text(s: &str) -> Const {
    Const::Text(s.as_bytes().to_vec())
}

fn intrinsic(dst: usize, id: I, first: usize, count: usize) -> Step {
    Step::Intrinsic { dst, id, first, count }
}

/// The registers of one instruction.
struct Cx<'a> {
    ad: &'a JsAdapter,
    u: UnitId,
    /// First private register.
    base: usize,
    end: usize,
    /// The first operand register of the instruction.
    a: usize,
}

impl Cx<'_> {
    fn cell(&self, b: &Binding) -> Result<usize, String> {
        let at = self.ad.plan.cell_index(self.u, b).ok_or("unknown captured binding")?;
        Ok(self.base + at)
    }
    /// Scratch register `k`.
    fn t(&self, k: usize) -> usize {
        debug_assert!(k < SCRATCH);
        self.base + self.ad.plan.units[self.u].cells.len() + k
    }
    fn tdz(&self, reg: usize) -> Vec<Step> {
        vec![
            ld(self.t(0), Const::Hole),
            sv(S::Compare, self.t(1), reg, self.t(0), CMP_IDENTITY),
            Step::Branch { test: self.t(1), when: false, target: self.end },
            sv(S::Fail, 0, 0, 0, MISSING),
        ]
    }
    fn read(&self, place: &Place, dst: usize, check: bool) -> Result<Vec<Step>, String> {
        Ok(match place {
            Place::Global { name, .. } => vec![nm(S::GetGlobal, dst, 0, usize::from(!check), name)],
            Place::Cell(b) if b.owner() == self.u => vec![sv(S::GetCell, dst, self.cell(b)?, 0, 0)],
            Place::Cell(b) => {
                let idx = self.ad.plan.upval_index(self.u, b).ok_or("uncaptured outer binding")?;
                vec![sv(S::GetUpvalueCell, dst, idx, 0, 0)]
            }
            Place::Namespace(m) => {
                let plan = &self.ad.plan;
                let mut names: Vec<_> = plan.modules[*m].exports.iter().collect();
                names.sort();
                let mut v = vec![sv(S::New, dst, dst, 0, OBJECT)];
                for (name, (module, local)) in names {
                    if local == "*" {
                        return Err("a namespace re-exported inside a namespace".into());
                    }
                    v.push(nm(S::GetGlobal, self.t(0), 0, 0, &plan.key(*module, local)));
                    v.push(nm(S::SetField, self.t(0), dst, 0, name));
                }
                v
            }
        })
    }
    fn write(&self, place: &Place, src: usize) -> Result<Vec<Step>, String> {
        Ok(match place {
            Place::Global { name, .. } => vec![nm(S::SetGlobal, src, 0, 0, name)],
            Place::Cell(b) if b.owner() == self.u => vec![sv(S::SetCell, self.cell(b)?, src, 0, 0)],
            Place::Cell(b) => {
                let idx = self.ad.plan.upval_index(self.u, b).ok_or("uncaptured outer binding")?;
                vec![sv(S::SetUpvalueCell, src, idx, 0, 0)]
            }
            Place::Namespace(_) => return Err("assignment to a module namespace".into()),
        })
    }
    /// The receiver of this activation: the lexical one in arrows and derived constructors.
    fn this_value(&self, dst: usize) -> Result<Vec<Step>, String> {
        let unit = &self.ad.plan.units[self.u];
        if unit.func.is_arrow || unit.chunk.is_derived() {
            return match self.ad.plan.this_cell(self.u) {
                Some(b) => self.read(&Place::Cell(b), dst, true),
                None => Ok(vec![ld(dst, Const::Nil)]),
            };
        }
        Ok(vec![cp(dst, unit.chunk.n_slots)])
    }
    /// The object whose prototype `super` reads, into `dst`.
    fn home(&self, dst: usize) -> Result<Vec<Step>, String> {
        let b = self.ad.plan.home(self.u).ok_or("super outside a class member")?;
        self.read(&Place::Cell(b), dst, false)
    }
    /// The closure of child `child` in `dst`, sharing the cells it captures.
    fn closure(&self, child: UnitId, dst: usize, out: &mut Vec<Step>) -> Result<(), String> {
        out.push(Step::Service {
            service: S::Closure, a: dst as u32, b: 0, c: 0, imm: Imm::Function(child as u64),
        });
        let mut itself = None;
        for (j, b) in self.ad.plan.units[child].upvals.iter().enumerate() {
            if matches!(b, Binding::Callee(c, _) if *c == child) {
                let cell = self.t(8);
                out.push(ld(self.t(9), Const::Nil));
                out.push(sv(S::NewCell, cell, self.t(9), 0, 0));
                out.push(sv(S::Capture, dst, j, cell, 0));
                itself = Some(cell);
            } else if b.owner() == self.u {
                out.push(sv(S::Capture, dst, j, self.cell(b)?, 0));
            } else {
                let idx = self.ad.plan.upval_index(self.u, b).ok_or("uncaptured outer binding")?;
                out.push(sv(S::Capture, dst, j, idx, 1));
            }
        }
        if let Some(cell) = itself {
            out.push(sv(S::SetCell, cell, dst, 0, 0));
        }
        Ok(())
    }
    /// `typeof` of `R(a)` into `R(a)`.
    fn typeof_(&self, a: usize) -> Vec<Step> {
        let s = self.t(2);
        vec![
            cp(s, a),
            intrinsic(a, I::TypeName, s, 1),
            Step::BranchNil { test: s, when: false, empty: true, target: self.end },
            ld(a, text("object")),
            Step::BranchNil { test: s, when: false, empty: false, target: self.end },
            ld(a, text("undefined")),
        ]
    }
    /// Read-modify-write of a variable; the old or new value ends in `R(out)` per `kind`.
    fn update(&self, kind: UpdKind, read: Vec<Step>, write: Vec<Step>, out: usize) -> Vec<Step> {
        let (old, new, one) = (self.t(0), self.t(4), self.t(5));
        let dec = matches!(kind, UpdKind::PreDec | UpdKind::PostDec | UpdKind::DecDiscard);
        let mut steps = read;
        steps.extend([
            intrinsic(old, I::ToNumber, old, 1),
            ld(one, Const::Num(1.0)),
            sv(S::Arith, new, old, one, u32::from(dec)),
        ]);
        steps.extend(write);
        match kind {
            UpdKind::PreInc | UpdKind::PreDec => steps.push(cp(out, new)),
            UpdKind::PostInc | UpdKind::PostDec => steps.push(cp(out, old)),
            UpdKind::IncDiscard | UpdKind::DecDiscard => {}
        }
        steps
    }
}

impl JsAdapter {
    fn unit_of(&self, p: &Proto<JsLang>) -> Result<UnitId, String> {
        self.plan.by_chunk.get(&(p.data.chunk as usize)).copied().ok_or_else(|| "prototype of an unknown function".into())
    }

    fn cx<'a>(&'a self, p: &Proto<JsLang>, pc: usize, i: &Insn) -> Result<Cx<'a>, String> {
        Ok(Cx { ad: self, u: self.unit_of(p)?, base: p.max_stack as usize, end: pc + i.len as usize, a: i.a() })
    }

    fn own_cap(&self, cx: &Cx, name: &str) -> Place {
        let unit = &self.plan.units[cx.u];
        if unit.root {
            Place::Global { name: self.plan.key(unit.module, name), library: false }
        } else {
            Place::Cell(Binding::Cap(cx.u, name.into()))
        }
    }

    fn is_lexical(&self, u: UnitId, name: &str) -> bool {
        self.plan.units[u].chunk.cap_inits.iter().any(|c| matches!(c, CapInit::Lexical(n, _) if &**n == name))
    }

    fn is_const(&self, u: UnitId, name: &str) -> bool {
        self.plan.units[u].chunk.cap_inits.iter().any(|c| matches!(c, CapInit::Lexical(n, true) if &**n == name))
    }

    fn enter(&self, cx: &Cx) -> Result<Vec<Step>, String> {
        let unit = &self.plan.units[cx.u];
        let chunk = &unit.chunk;
        let ns = chunk.n_slots;
        let mut out = vec![cp(ns, 0)];
        if !self.strict && !unit.func.is_strict && !unit.func.is_arrow && unit.role.is_none() {
            out.push(intrinsic(ns, I::NilToGlobals, ns, 1));
        }
        let params = chunk.n_params.min(ns);
        if params > 0 {
            out.push(sv(S::Varargs, 0, params + 1, 0, 0));
        }
        let skip = |out: &mut Vec<Step>, slot: usize, from: usize| {
            out.push(sv(S::RestList, cx.t(6), 0, 0, 0));
            out.push(ld(cx.t(7), Const::Num(from as f64)));
            out.push(intrinsic(slot, I::ListSlice, cx.t(6), 2));
        };
        match (chunk.virt_base, chunk.rest_slot, chunk.arguments_slot) {
            (Some(base), Some(slot), _) => skip(&mut out, slot as usize, base as usize),
            (Some(_), None, Some(slot)) => out.push(sv(S::RestList, slot as usize, 0, 0, 0)),
            (Some(_), None, None) => return Err("virtual arguments without a slot".into()),
            (None, Some(slot), _) => skip(&mut out, slot as usize, chunk.n_params),
            (None, None, Some(slot)) => out.push(sv(S::RestList, slot as usize, 0, 0, 0)),
            (None, None, None) => {}
        }
        for &slot in &chunk.var_force_resets {
            out.push(ld(slot as usize, Const::Nil));
        }
        let nil = cx.t(0);
        if !unit.root {
            if chunk.env_this && !unit.func.is_arrow {
                let cell = cx.cell(&Binding::Cap(cx.u, "this".into()))?;
                if chunk.is_derived() {
                    out.extend([ld(nil, Const::Hole), sv(S::NewCell, cell, nil, 0, 0)]);
                } else {
                    out.push(sv(S::NewCell, cell, ns, 0, 0));
                }
            }
            for init in &chunk.cap_inits {
                let cell = cx.cell(&Binding::Cap(cx.u, cap_name(init).into()))?;
                match init {
                    CapInit::Param(k, _) => out.push(sv(S::NewCell, cell, *k as usize, 0, 0)),
                    CapInit::Var(_) | CapInit::Fn(..) => {
                        out.extend([ld(nil, Const::Nil), sv(S::NewCell, cell, nil, 0, 0)]);
                    }
                    CapInit::Lexical(..) => out.extend([ld(nil, Const::Hole), sv(S::NewCell, cell, nil, 0, 0)]),
                }
            }
        } else {
            for init in &chunk.cap_inits {
                let value = match init {
                    CapInit::Var(_) | CapInit::Fn(..) => Const::Nil,
                    CapInit::Lexical(..) => Const::Hole,
                    CapInit::Param(..) => continue,
                };
                let place = self.own_cap(cx, cap_name(init));
                out.push(ld(nil, value));
                out.extend(cx.write(&place, nil)?);
            }
        }
        for init in &chunk.cap_inits {
            if let CapInit::Fn(fidx, name) = init {
                let child = unit.children[*fidx as usize];
                cx.closure(child, nil, &mut out)?;
                out.extend(cx.write(&self.own_cap(cx, name), nil)?);
            }
        }
        if let Some(r) = unit.role.filter(|r| r.role == Role::Ctor && !self.plan.classes[r.site].derived) {
            let cell = Place::Cell(self.plan.class_cell(r.site, Part::Fields));
            out.extend(cx.read(&cell, cx.t(0), false)?);
            out.extend([cp(cx.t(1), ns), sv(S::Call, cx.t(0), 2, 1, 0)]);
        }
        Ok(out)
    }

    /// Evaluate a class: its prototype object, constructor, members and static elements.
    fn make_class(&self, cx: &Cx, cidx: u32) -> Result<Vec<Step>, String> {
        let plan = &self.plan;
        let site = plan.classes.iter().position(|c| c.unit == cx.u && c.cidx == cidx).ok_or("unplanned class")?;
        let class = &plan.classes[site];
        let a = cx.a;
        let cellof = |part| cx.cell(&plan.class_cell(site, part));
        let (proto, ctor, parent, fields) = (cellof(Part::Proto)?, cellof(Part::Ctor)?, cellof(Part::Parent)?, cellof(Part::Fields)?);
        let (t0, t1, t2, t3, t4, t5) = (cx.t(0), cx.t(1), cx.t(2), cx.t(3), cx.t(4), cx.t(5));
        let (base, p) = (cx.t(6), cx.t(7));
        let mut out = vec![ld(t0, Const::Nil)];
        for cell in [proto, ctor, parent, fields] {
            out.push(sv(S::NewCell, cell, t0, 0, 0));
        }
        for (i, m) in class.members.iter().enumerate() {
            if matches!(m.key, Key::Computed(_)) && m.kind == MemberKind::Field {
                out.push(sv(S::NewCell, cellof(Part::Key(i))?, t0, 0, 0));
            }
        }
        let named = class.name.is_some();
        if named {
            out.extend([ld(t0, Const::Hole), sv(S::NewCell, cellof(Part::Name)?, t0, 0, 0)]);
        }
        let call_thunk = |out: &mut Vec<Step>, unit: UnitId, dst: usize, receiver: Option<usize>| -> Result<(), String> {
            cx.closure(unit, dst, out)?;
            out.push(match receiver {
                Some(r) => cp(dst + 1, r),
                None => ld(dst + 1, Const::Nil),
            });
            out.push(sv(S::Call, dst, 2, 2, 0));
            Ok(())
        };
        match class.heritage {
            Some(h) => {
                call_thunk(&mut out, h, t0, None)?;
                out.extend([
                    sv(S::SetCell, parent, t0, 0, 0),
                    cp(t2, t0),
                    ld(t3, text("prototype")),
                    cp(t4, t0),
                    intrinsic(base, I::GetAttribute, t2, 3),
                    cp(p, t0),
                ]);
            }
            None => out.push(ld(base, Const::Nil)),
        }
        let bases = usize::from(class.heritage.is_some());
        out.push(sv(S::NewObject, t5, base, 0, OBJECT));
        out.push(sv(S::SetCell, proto, t5, 0, 0));
        out.push(Step::named(S::NewClass, a, p, bases, text(class.name.as_deref().unwrap_or(""))));
        out.extend([
            sv(S::SetCell, ctor, a, 0, 0),
            nm(S::SetField, t5, a, 0, "prototype"),
            nm(S::SetField, a, t5, 0, "constructor"),
        ]);
        if let Some(name) = class.name.as_deref() {
            out.extend([ld(t0, text(name)), nm(S::SetField, t0, a, 0, "name")]);
        }
        cx.closure(class.fields.ok_or("a class without field definitions")?, t0, &mut out)?;
        out.push(sv(S::SetCell, fields, t0, 0, 0));
        cx.closure(class.ctor, t0, &mut out)?;
        out.push(nm(S::SetField, t0, t5, 0, "%init"));

        let mut deferred = Vec::new();
        for (i, m) in class.members.iter().enumerate() {
            let target = if m.is_static { a } else { t5 };
            let key = match &m.key {
                Key::Text(k) => {
                    out.push(ld(t1, text(k)));
                    None
                }
                Key::Computed(thunk) => {
                    call_thunk(&mut out, *thunk, t1, None)?;
                    out.push(intrinsic(t1, I::ToKey, t1, 1));
                    if m.kind == MemberKind::Field {
                        out.push(sv(S::SetCell, cellof(Part::Key(i))?, t1, 0, 0));
                    }
                    Some(())
                }
            };
            match (m.kind, m.unit) {
                (MemberKind::Method, Some(unit)) => {
                    cx.closure(unit, t0, &mut out)?;
                    out.push(sv(S::SetIndex, t0, target, t1, 0));
                }
                (MemberKind::Get | MemberKind::Set, Some(unit)) => {
                    cx.closure(unit, t0, &mut out)?;
                    out.push(sv(S::Accessor, target, t1, t0, u32::from(m.kind == MemberKind::Set)));
                }
                (MemberKind::StaticBlock, _) | (MemberKind::Field, _) if m.is_static || m.kind == MemberKind::StaticBlock => {
                    deferred.push(i);
                }
                _ => {}
            }
            let _ = key;
        }
        if named {
            out.push(sv(S::SetCell, cellof(Part::Name)?, a, 0, 0));
        }
        for i in deferred {
            let m = &class.members[i];
            match m.unit {
                Some(unit) => call_thunk(&mut out, unit, t0, Some(a))?,
                None => out.push(ld(t0, Const::Nil)),
            }
            if m.kind == MemberKind::Field {
                match &m.key {
                    Key::Text(k) => out.push(nm(S::SetField, t0, a, 0, k)),
                    Key::Computed(_) => {
                        out.push(sv(S::GetCell, t1, cellof(Part::Key(i))?, 0, 0));
                        out.push(sv(S::SetIndex, t0, a, t1, 0));
                    }
                }
            }
        }
        Ok(out)
    }

    /// `super(...)`: run the parent's initializer on the receiver when it has one.
    fn super_parent(&self, cx: &Cx, args: usize, spread: bool) -> Result<Vec<Step>, String> {
        let a = cx.a;
        let ns = self.plan.units[cx.u].chunk.n_slots;
        let (t0, t1, t2) = (cx.t(0), cx.t(1), cx.t(2));
        let role = self.plan.class_role(cx.u).ok_or("super() outside a class")?;
        let proto = Place::Cell(self.plan.class_cell(role.site, Part::Proto));
        let mut out = cx.read(&proto, t0, false)?;
        out.extend([
            sv(S::GetPrototype, t1, t0, 0, 0),
            nm(S::GetField, t2, t1, 0, "%init"),
            Step::BranchNil { test: t2, when: true, empty: false, target: cx.end },
        ]);
        if spread {
            let (f, recv, list) = (cx.t(3), cx.t(4), cx.t(5));
            let fixed = args.saturating_sub(1);
            out.extend([
                cp(f, t2),
                cp(recv, ns),
                sv(S::New, list, a + 2, fixed, LIST),
                sv(S::Extend, list, a + 2 + fixed, 0, 0),
                intrinsic(a, I::ApplyWithReceiver, f, 3),
            ]);
        } else {
            out.extend([cp(a, t2), cp(a + 1, ns), sv(S::Call, a, args + 2, 2, 0)]);
        }
        out.extend([
            Step::BranchNil { test: a, when: true, empty: false, target: cx.end },
            cp(ns, a),
        ]);
        Ok(out)
    }

    /// `super(...)` of a parent that has no `%init`: the parent is constructed with the
    /// arguments and the result, given the receiver's prototype, replaces the receiver.
    fn super_native(&self, cx: &Cx, args: usize, spread: bool) -> Result<Vec<Step>, String> {
        let a = cx.a;
        let ns = self.plan.units[cx.u].chunk.n_slots;
        let (t0, t1, t2, t3, t4, t5) = (cx.t(0), cx.t(1), cx.t(2), cx.t(3), cx.t(4), cx.t(5));
        let role = self.plan.class_role(cx.u).ok_or("super() outside a class")?;
        let mut out = cx.read(&Place::Cell(self.plan.class_cell(role.site, Part::Proto)), t0, false)?;
        out.extend([
            sv(S::GetPrototype, t1, t0, 0, 0),
            nm(S::GetField, t2, t1, 0, "%init"),
            Step::BranchNil { test: t2, when: false, empty: false, target: cx.end },
        ]);
        let fixed = if spread { args.saturating_sub(1) } else { args };
        out.push(sv(S::New, t4, a + 2, fixed, LIST));
        if spread {
            out.push(sv(S::Extend, t4, a + 2 + fixed, 0, 0));
        }
        out.extend(cx.read(&Place::Cell(self.plan.class_cell(role.site, Part::Parent)), t3, false)?);
        out.extend([
            intrinsic(t5, I::ConstructList, t3, 2),
            cp(t1, t5),
            intrinsic(t2, I::GetMetatable, ns, 1),
            intrinsic(t0, I::SetMetatable, t1, 2),
            cp(ns, t5),
        ]);
        Ok(out)
    }

    /// What follows the parent's initializer in `super(...)`: bind `this`, define the fields.
    fn super_bind(&self, cx: &Cx, args: usize, spread: bool) -> Result<Vec<Step>, String> {
        let a = cx.a;
        let unit = &self.plan.units[cx.u];
        let ns = unit.chunk.n_slots;
        let (t0, t1, t2) = (cx.t(0), cx.t(1), cx.t(2));
        let role = self.plan.class_role(cx.u).ok_or("super() outside a class")?;
        let this_binding = self.plan.this_cell(cx.u).ok_or("super() outside a constructor")?;
        let mut out = if this_binding.owner() == cx.u {
            vec![sv(S::GetCell, t0, cx.cell(&this_binding)?, 1, 0)]
        } else {
            let idx = self.plan.upval_index(cx.u, &this_binding).ok_or("uncaptured constructor this")?;
            vec![sv(S::GetUpvalueCell, t0, idx, 0, 0)]
        };
        out.extend([
            ld(t1, Const::Hole),
            intrinsic(t0, I::RawEqual, t0, 2),
            ld(t1, text("Super constructor may only be called once")),
            intrinsic(t2, I::Assert, t0, 2),
        ]);
        out.extend(cx.write(&Place::Cell(this_binding), ns)?);
        out.extend(cx.read(&Place::Cell(self.plan.class_cell(role.site, Part::Fields)), t0, false)?);
        out.extend([cp(t1, ns), sv(S::Call, t0, 2, 1, 0), cp(a, ns)]);
        if !spread && args > 0 {
            out.extend(cx.read(&Place::Cell(self.plan.class_cell(role.site, Part::Proto)), t0, false)?);
            out.extend([
                sv(S::GetPrototype, t1, t0, 0, 0),
                nm(S::GetField, t2, t1, 0, "%init"),
                Step::Branch { test: t2, when: true, target: cx.end },
                nm(S::SetField, a + 2, ns, 0, "message"),
            ]);
        }
        Ok(out)
    }

    fn root_sync(&self, cx: &Cx) -> Vec<Step> {
        let unit = &self.plan.units[cx.u];
        let chunk = &unit.chunk;
        let mut out = Vec::new();
        for name in &self.plan.modules[unit.module].top {
            if chunk.cap_inits.iter().any(|c| cap_name(c) == name) {
                continue;
            }
            if let Some(slot) = chunk.slot_names.iter().position(|s| &**s == name.as_str()) {
                out.push(nm(S::SetGlobal, slot, 0, 0, &self.plan.key(unit.module, name)));
            }
        }
        out
    }

    /// `LoadName`, `LoadCap`, `LoadNameForCall` and the stores of `ext::LOAD_NAME` / `STORE_NAME`.
    fn names(&self, cx: &Cx, chunk: &crate::bytecode::Chunk, i: &Insn) -> Result<Vec<Step>, String> {
        let a = i.a();
        let name = |k: u32| chunk.names[k as usize].to_string();
        let jpc = i.aux as usize;
        match chunk.ops[jpc] {
            Op::LoadCap(k) => {
                let n = name(k);
                let place = self.own_cap(cx, &n);
                let mut out = cx.read(&place, a, true)?;
                if matches!(place, Place::Global { .. }) && self.is_lexical(cx.u, &n) {
                    out.extend(cx.tdz(a));
                }
                Ok(out)
            }
            Op::LoadName(k, _) => cx.read(&self.plan.resolve(cx.u, &name(k)), a, true),
            Op::LoadNameForCall(k, _) => {
                let mut out = vec![ld(a, Const::Nil)];
                out.extend(cx.read(&self.plan.resolve(cx.u, &name(k)), a + 1, true)?);
                Ok(out)
            }
            Op::StoreCap(k) | Op::StoreCapInit(k) => {
                let n = name(k);
                if matches!(chunk.ops[jpc], Op::StoreCap(_)) && self.is_const(cx.u, &n) {
                    return Ok(vec![sv(S::Fail, 0, 0, 0, TYPE)]);
                }
                cx.write(&self.own_cap(cx, &n), a)
            }
            Op::StoreNameCached(k, _) | Op::StoreName(k) => cx.write(&self.plan.resolve(cx.u, &name(k)), a),
            _ => Err("unresolved JS name operation".into()),
        }
    }

    fn calls_with_spread(&self, cx: &Cx, a: usize, n: usize, this: bool) -> Vec<Step> {
        let (f, recv, list) = (cx.t(0), cx.t(1), cx.t(2));
        let (callee, first) = if this { (a + 1, a + 2) } else { (a, a + 1) };
        let fixed = n.saturating_sub(1);
        let mut out = vec![cp(f, callee)];
        out.push(if this { cp(recv, a) } else { ld(recv, Const::Nil) });
        out.push(sv(S::New, list, first, fixed, LIST));
        out.push(sv(S::Extend, list, first + fixed, 0, 0));
        out.push(intrinsic(a, I::ApplyWithReceiver, f, 3));
        out
    }

    fn generic(&self, cx: &Cx, chunk: &crate::bytecode::Chunk, i: &Insn) -> Result<Vec<Step>, String> {
        let a = i.a();
        let jpc = i.aux as usize;
        let op = match chunk.ops[jpc] {
            Op::InEnv(_) => chunk.ops[jpc + 1],
            other => other,
        };
        let name = |k: u32| chunk.names[k as usize].to_string();
        let private = |k: u32| {
            let n = name(k);
            self.plan.private_key(cx.u, &n).unwrap_or(n)
        };
        let (t0, t1, t2) = (cx.t(0), cx.t(1), cx.t(2));
        Ok(match op {
            Op::Plus => vec![intrinsic(a, I::ToNumber, a, 1)],
            Op::BitNot => vec![sv(S::Invert, a, a, 0, 0)],
            Op::Typeof => cx.typeof_(a),
            Op::TypeofName(k) => {
                let mut v = cx.read(&self.plan.resolve(cx.u, &name(k)), a, false)?;
                v.extend(cx.typeof_(a));
                v
            }
            Op::Void => vec![ld(a, Const::Nil)],
            Op::ToStr => vec![sv(S::Format, a, a, 0, 0)],
            Op::Concat(n) => match n {
                0 => vec![ld(a, text(""))],
                1 => vec![],
                n => vec![sv(S::Concat, a, a, a + n as usize - 1, 0)],
            },
            Op::GenBin(k) => match name(k).as_str() {
                "**" => vec![sv(S::Arith, a, a, a + 1, 6)],
                "in" => vec![cp(t0, a + 1), cp(t1, a), intrinsic(a, I::HasAttribute, t0, 2)],
                "instanceof" => vec![sv(S::InstanceOf, a, a, a + 1, 0)],
                other => return Err(format!("binary operator {other}")),
            },
            Op::InstanceOf(_) => vec![sv(S::InstanceOf, a, a, a + 1, 0)],
            Op::Throw => vec![sv(S::Throw, a, 0, 0, 0)],
            Op::Await if jpc >= 2 && matches!(chunk.ops[jpc - 1], Op::JumpIfFalse(_)) && matches!(chunk.ops[jpc - 2], Op::AsyncCloseCall(..)) => {
                vec![Step::Await { dst: a + 1, src: a + 1 }]
            }
            Op::Await => vec![Step::Await { dst: a, src: a }],
            Op::InitialYield => vec![],
            Op::Yield => vec![Step::Yield { dst: a, src: a }, ld(a + 1, Const::Bool(false))],
            Op::YieldDelegate(it) => vec![Step::Delegate { dst: a, src: it as usize }, ld(a + 1, Const::Bool(false))],
            Op::GetAsyncIter => vec![
                sv(S::Iterate, t0, a, 0, 3), cp(a, t0), ld(a + 1, Const::Nil), ld(a + 2, Const::Num(0.0)),
            ],
            Op::AsyncIterNext(it, _, st) => vec![sv(S::Next, a, it as usize, st as usize, 0)],
            Op::AsyncIterResult(st) => vec![cp(a + 1, st as usize)],
            Op::AsyncCloseCall(it, _) => vec![sv(S::CloseIterator, it as usize, a + 1, a, 1)],
            Op::AsyncCloseCheck(_) => vec![],
            Op::AsyncDelegateInit => vec![
                sv(S::Iterate, t0, a, 0, 3), cp(a, t0), ld(a + 1, Const::Nil), ld(a + 2, Const::Num(0.0)),
            ],
            Op::AsyncDelegateCall(it, _, rt) => vec![
                Step::Delegate { dst: t0, src: it as usize },
                cp(a, t0), ld(a + 1, Const::Bool(true)), ld(rt as usize, Const::Bool(false)),
            ],
            Op::AsyncDelegateResult(fs, dn) => vec![ld(dn as usize, Const::Bool(true)), cp(a + 1, fs as usize)],
            Op::AsyncDelegateCloseReject(..) | Op::AsyncDelegateSpecial(_, true) => vec![sv(S::Throw, a, 0, 0, 0)],
            Op::AsyncDelegateSpecial(_, false) => vec![],
            Op::NewSpread(argc) => {
                let argc = argc as usize;
                vec![
                    cp(t0, a),
                    sv(S::New, t1, a + 1, argc - 1, LIST),
                    sv(S::Extend, t1, a + argc, 0, 0),
                    intrinsic(a, I::ConstructList, t0, 2),
                ]
            }
            Op::MakeClass(cidx, _) => return cx.ad.make_class(cx, cidx),
            Op::SuperBase => {
                let mut v = cx.home(a)?;
                v.push(sv(S::GetPrototype, a, a, 0, 0));
                v
            }
            Op::SuperGet(k) => {
                let mut v = cx.home(t0)?;
                v.push(Step::named(S::GetSuper, a, a, t0, text(&name(k))));
                v
            }
            Op::SuperGetElem => {
                let mut v = cx.home(t0)?;
                v.extend([sv(S::GetPrototype, t0, t0, 0, 0), sv(S::GetIndex, a, t0, a + 1, 0)]);
                v
            }
            Op::SuperMethod(k, _) => {
                let mut v = vec![cp(t0, a)];
                v.extend(cx.this_value(a)?);
                v.push(nm(S::GetField, a + 1, t0, 0, &name(k)));
                v
            }
            Op::SuperMethodElem(_) => {
                let mut v = vec![cp(t0, a), cp(t1, a + 1)];
                v.extend(cx.this_value(a)?);
                v.push(sv(S::GetIndex, a + 1, t0, t1, 0));
                v
            }
            Op::SuperCtor => {
                let ns = chunk.n_slots;
                vec![ld(a, Const::Nil), cp(a + 1, ns), nm(S::GetField, a + 1, a + 1, 0, "constructor")]
            }
            Op::SuperCall(n) => return cx.ad.super_parent(cx, n as usize, false),
            Op::SuperCallSpread(n) => return cx.ad.super_parent(cx, n as usize, true),
            Op::LoadNewTarget => match self.plan.class_role(cx.u) {
                Some(r) if r.role == Role::Ctor => {
                    let mut v = cx.this_value(a)?;
                    v.push(nm(S::GetField, a, a, 0, "constructor"));
                    v
                }
                _ => vec![ld(a, Const::Nil)],
            },
            Op::CallSpread(n) | Op::TailCallSpread(n, false) => self.calls_with_spread(cx, a, n as usize, false),
            Op::CallSpreadThis(n) | Op::TailCallSpread(n, true) => self.calls_with_spread(cx, a, n as usize, true),
            Op::New(n) => vec![sv(S::Construct, a, n as usize + 1, 0, 0)],
            Op::MakeArray(n) => vec![sv(S::New, a, a, n as usize, LIST)],
            Op::MakeObject(start, count, _) => {
                let mut v = vec![sv(S::New, t0, a, 0, OBJECT)];
                for k in 0..count as usize {
                    v.push(nm(S::SetField, a + k, t0, 0, &name(start + k as u32)));
                }
                v.push(cp(a, t0));
                v
            }
            Op::NewObject => vec![sv(S::New, a, a, 0, OBJECT)],
            Op::InitProp(k, _) => vec![nm(S::SetField, a + 1, a, 0, &name(k))],
            Op::InitPropComputed(_) => vec![sv(S::SetIndex, a + 2, a, a + 1, 0)],
            Op::CopyDataProps => vec![intrinsic(a, I::ObjectAssign, a, 2)],
            Op::SetProtoLit => vec![sv(S::SetPrototype, a, a + 1, 0, 0)],
            Op::InitMethod(f, n, kind) => {
                let child = cx.ad.plan.units[cx.u].children[f as usize];
                let mut v = Vec::new();
                cx.closure(child, t0, &mut v)?;
                let key = if n == u32::MAX {
                    a + 1
                } else {
                    v.push(ld(t1, text(&name(n))));
                    t1
                };
                match kind {
                    0 if n == u32::MAX => v.push(sv(S::SetIndex, t0, a, key, 0)),
                    0 => v.push(nm(S::SetField, t0, a, 0, &name(n))),
                    1 => v.push(sv(S::Accessor, a, key, t0, 0)),
                    _ => v.push(sv(S::Accessor, a, key, t0, 1)),
                }
                v
            }
            Op::MakeClosure(f, _) => {
                let child = cx.ad.plan.units[cx.u].children[f as usize];
                let mut v = Vec::new();
                cx.closure(child, a, &mut v)?;
                v
            }
            Op::DeleteProp(k, _) => vec![ld(t0, text(&name(k))), sv(S::Delete, a, t0, t1, 0), cp(a, t1)],
            Op::DeleteElem(_) => vec![sv(S::Delete, a, a + 1, t1, 0), cp(a, t1)],
            Op::DestructureGuard => vec![
                Step::BranchNil { test: a, when: false, empty: true, target: cx.end },
                sv(S::Fail, 0, 0, 0, TYPE),
            ],
            Op::DestructureArr(n) => vec![cp(t0, a), sv(S::Unpack, a, t0, n as usize, 0)],
            Op::ObjRest(start, count) => {
                let mut v = vec![sv(S::New, t0, t0, 0, OBJECT), cp(t1, t0), cp(t2, a), intrinsic(t0, I::ObjectAssign, t1, 2)];
                for k in 0..count {
                    v.push(ld(cx.t(3), text(&name(start + k as u32))));
                    v.push(sv(S::Delete, t0, cx.t(3), cx.t(4), 0));
                }
                v.push(cp(a + 1, t0));
                v
            }
            Op::NewArrayLit => vec![sv(S::New, a, a, 0, LIST)],
            Op::ArrayAppend => vec![sv(S::Append, a, a + 1, 1, 0)],
            Op::ArrayAppendSpread => vec![sv(S::Extend, a, a + 1, 0, 0)],
            Op::ArrayHole => vec![ld(t0, Const::Hole), sv(S::Append, a, t0, 1, 0)],
            Op::GetIter => vec![sv(S::Iterate, t0, a, 0, 3), cp(a, t0), ld(a + 1, Const::Nil)],
            Op::ForInKeys => vec![ld(a + 1, text("constructor")), intrinsic(a, I::AllKeys, a, 2)],
            Op::ForInStepL(_, keys, cursor) => vec![
                sv(S::Len, t0, keys as usize, 0, 0),
                sv(S::Compare, t1, cursor as usize, t0, 2),
                sv(S::GetIndex, a, keys as usize, cursor as usize, 0),
                cp(a + 1, t1),
                ld(t2, Const::Num(1.0)),
                sv(S::Arith, cursor as usize, cursor as usize, t2, 0),
            ],
            Op::IterCloseL(s) => vec![sv(S::CloseIterator, s as usize, 0, 0, 0)],
            Op::IterAbortL(s) => vec![sv(S::CloseIterator, s as usize, 0, 0, 0), sv(S::Throw, a, 0, 0, 0)],
            Op::IterRestL(it, _) => vec![sv(S::New, t0, t0, 0, LIST), sv(S::Extend, t0, it as usize, 0, 0), cp(a, t0)],
            Op::GetPrivate(k) => vec![nm(S::GetField, a, a, 0, &private(k))],
            Op::SetPrivate(k) => vec![nm(S::SetField, a + 1, a, 0, &private(k)), cp(a, a + 1)],
            Op::GetPrivateMethod(k) => vec![nm(S::GetField, a + 1, a, 0, &private(k))],
            Op::PrivateIn(k) => vec![ld(t0, text(&private(k))), sv(S::Contains, a, t0, a, 0)],
            Op::UpdatePrivate(k, kind) => cx.update(
                kind,
                vec![nm(S::GetField, t0, a, 0, &private(k))],
                vec![nm(S::SetField, cx.t(4), a, 0, &private(k))],
                a,
            ),
            Op::DefineField(k, _) => vec![nm(S::SetField, a + 1, a, 0, &name(k))],
            Op::LoadLexicalThis => match self.plan.this_cell(cx.u) {
                Some(b) => cx.read(&Place::Cell(b), a, true)?,
                None => vec![ld(a, Const::Nil)],
            },
            Op::GetMethodElem => vec![sv(S::GetIndex, a + 1, a, a + 1, 0)],
            Op::ToPropKey => vec![intrinsic(a + 1, I::ToKey, a + 1, 1)],
            Op::ToPropKeyLocal(_) => vec![intrinsic(a, I::ToKey, a, 1)],
            Op::LoadCallee => {
                let creator = self.plan.units[cx.u].parent.ok_or("the module body has no callee")?.0;
                let idx = self.plan.upval_index(cx.u, &Binding::Callee(cx.u, creator)).ok_or("uncaptured callee")?;
                vec![sv(S::GetUpvalueCell, a, idx, 0, 0)]
            }
            Op::ApplyArgs(slot, _) => {
                vec![cp(t0, a), cp(t1, a + 2), cp(t2, slot as usize), intrinsic(a, I::ApplyWithReceiver, t0, 3)]
            }
            Op::ArgsLen(slot, _) => vec![sv(S::Len, a, slot as usize, 0, 0)],
            Op::ArgsGet(slot, _) => vec![sv(S::GetIndex, a, slot as usize, a, 0)],
            Op::MakeRegExp(body, flags) => {
                vec![ld(t0, text(&name(body))), ld(t1, text(&name(flags))), intrinsic(a, I::RegexCompile, t0, 2)]
            }
            Op::SwitchLK(..) | Op::ArrayCbDone(_) | Op::Debugger => vec![],
            Op::ArrayCbGuard(_) => vec![ld(a + 2, Const::Bool(false))],
            Op::ArrayCbHas => vec![ld(a, Const::Bool(false))],
            Op::BlkNew(..) => vec![],
            Op::BlkDecl(slot, k, _) => {
                let cell = cx.cell(&Binding::Blk(cx.u, slot, chunk.names[k as usize].clone()))?;
                vec![ld(t0, Const::Hole), sv(S::NewCell, cell, t0, 0, 0)]
            }
            Op::BlkCopy(slot) => {
                let mut v = Vec::new();
                for b in &self.plan.units[cx.u].cells {
                    if let Binding::Blk(_, s, _) = b {
                        if *s == slot {
                            let cell = cx.cell(b)?;
                            v.extend([sv(S::GetCell, t0, cell, 0, 0), sv(S::NewCell, cell, t0, 0, 0)]);
                        }
                    }
                }
                v
            }
            Op::BlkLoad(slot, k) => {
                let b = Binding::Blk(cx.u, slot, chunk.names[k as usize].clone());
                vec![sv(S::GetCell, a, cx.cell(&b)?, 0, 0)]
            }
            Op::BlkStore(slot, k) | Op::BlkInit(slot, k) => {
                let b = Binding::Blk(cx.u, slot, chunk.names[k as usize].clone());
                let constant = chunk.ops.iter().any(|o| matches!(*o, Op::BlkDecl(s, n, true) if s == slot && n == k));
                if constant && matches!(op, Op::BlkStore(..)) {
                    vec![sv(S::Fail, 0, 0, 0, TYPE)]
                } else {
                    vec![sv(S::SetCell, cx.cell(&b)?, a, 0, 0)]
                }
            }
            Op::BlkUpdate(slot, k, kind) => {
                let b = Place::Cell(Binding::Blk(cx.u, slot, chunk.names[k as usize].clone()));
                cx.update(kind, cx.read(&b, t0, true)?, cx.write(&b, cx.t(4))?, a)
            }
            Op::UpdateCap(k, kind) => {
                let place = self.own_cap(cx, &name(k));
                cx.update(kind, cx.read(&place, t0, true)?, cx.write(&place, cx.t(4))?, a)
            }
            Op::UpdateName(k, kind) | Op::UpdateNameCached(k, _, kind) => {
                let place = self.plan.resolve(cx.u, &name(k));
                cx.update(kind, cx.read(&place, t0, true)?, cx.write(&place, cx.t(4))?, a)
            }
            Op::UpdateElem(kind) => cx.update(
                kind,
                vec![sv(S::GetIndex, t0, a, a + 1, 0)],
                vec![sv(S::SetIndex, cx.t(4), a, a + 1, 0)],
                a,
            ),
            Op::StoreName(_) | Op::StoreNameCached(..) | Op::StoreCap(_) | Op::StoreCapInit(_) => {
                return self.names(cx, chunk, i);
            }
            other => return Err(format!("JS operation {other:?}")),
        })
    }
}

impl Adapter<JsLang> for JsAdapter {
    fn rules(&self) -> Rules {
        let rules = Rules::new(ZERO_BASED, UTF16, NumberFormat::Ecma);
        let rules = if self.strict { rules } else { rules.with(Rules::IGNORED_WRITES) };
        rules
            .with(Rules::FALSY_ZERO).with(Rules::FALSY_NAN).with(Rules::FALSY_EMPTY_TEXT)
            .with(Rules::SPARSE_LISTS).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS)
            .with(Rules::ADD_TEXT).with(Rules::ADD_FORMATS).with(Rules::TRUE_DIVISION)
            .with(Rules::TEXT_TO_NUMBER).with(Rules::LOOSE_EQUALITY).with(Rules::ECMA_COERCION)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::UNBOUND_NAMES_THROW).with(Rules::RANGES_FROM_END).with(Rules::CONSTRUCTOR_RESULT).with(Rules::CLASS_NEEDS_NEW).with(Rules::DISTINCT_BIGINTS).with(Rules::NAMES_CALLEES).with(Rules::ITERATOR_RECORDS)
    }

    fn constant(&self, value: &Value) -> Option<Const> {
        Some(match value {
            Value::Undefined => Const::Nil,
            Value::Empty => Const::Hole,
            Value::Null => Const::Null,
            Value::Bool(b) => Const::Bool(*b),
            Value::Num(n) => Const::Num(*n),
            Value::BigInt(b) => {
                let (negative, words) = b.words();
                Const::Big { negative, magnitude: words.iter().flat_map(|w| w.to_le_bytes()).collect() }
            }
            Value::Str(s) => {
                Const::Text(s.as_str().as_bytes().to_vec())
            }
            _ => return None,
        })
    }

    fn facts(&self, p: &Proto<JsLang>) -> FunctionFacts {
        let mut facts = FunctionFacts { flags: abi::METHOD_BODY | abi::VARARG, ..Default::default() };
        if let Ok(u) = self.unit_of(p) {
            let unit = &self.plan.units[u];
            if unit.func.is_generator {
                facts.flags |= abi::GENERATOR_BODY;
            }
            if unit.func.is_async {
                facts.flags |= abi::ASYNC_BODY;
                if !unit.func.is_generator {
                    facts.flags |= abi::PROMISE_BODY;
                }
            }
            facts.temporaries = unit.cells.len() + SCRATCH;
        }
        facts
    }

    fn extension(&self, p: &Proto<JsLang>, pc: usize, i: &Insn) -> Result<Vec<Step>, String> {
        let cx = self.cx(p, pc, i)?;
        let chunk = &*self.plan.units[cx.u].chunk;
        let (a, b, c) = (i.a(), i.b(), i.c());
        match i.opcode() {
            ext::ENTER => self.enter(&cx),
            ext::ROOT_SYNC => Ok(self.root_sync(&cx)),
            ext::LOAD_LOCAL => {
                let mut v = vec![cp(a, b)];
                v.extend(cx.tdz(a));
                Ok(v)
            }
            ext::LOOSE_EQ => Ok(vec![sv(S::Compare, a, b, c, 0)]),
            ext::LOOSE_NE => Ok(vec![sv(S::Compare, a, b, c, 1)]),
            op if (ext::BIT..ext::BIT_END).contains(&op) => {
                Ok(vec![sv(S::Arith, a, b, c, ARITH_AND + u32::from(op - ext::BIT))])
            }
            ext::LOAD_NAME | ext::LOAD_NAME_CALL | ext::STORE_NAME => self.names(&cx, chunk, i),
            ext::DEBUGGER => Ok(vec![]),
            ext::TO_KEY => Ok(vec![intrinsic(a, I::ToKey, a, 1)]),
            ext::TYPEOF => Ok(cx.typeof_(a)),
            ext::ITER_STEP => match chunk.ops[i.aux as usize] {
                Op::IterStepL(it, _) => Ok(vec![sv(S::Next, a, it as usize, a + 1, 0)]),
                _ => Err("iterator step".into()),
            },
            ext::SUPER_BIND => match chunk.ops[i.aux as usize] {
                Op::SuperCall(n) => self.super_bind(&cx, n as usize, false),
                Op::SuperCallSpread(n) => self.super_bind(&cx, n as usize, true),
                _ => Err("super call".into()),
            },
            ext::SUPER_NATIVE => match chunk.ops[i.aux as usize] {
                Op::SuperCall(n) => self.super_native(&cx, n as usize, false),
                Op::SuperCallSpread(n) => self.super_native(&cx, n as usize, true),
                _ => Err("super call".into()),
            },
            ext::GET_CONSTRUCTOR => Ok(vec![
                nm(S::GetField, a, a, 0, "constructor"),
                Step::BranchNil { test: a, when: false, empty: false, target: cx.end },
                nm(S::GetGlobal, a, 0, 0, "Object"),
            ]),
            ext::DERIVED_RETURN => {
                let mut out = vec![Step::BranchNil { test: cx.a, when: false, empty: false, target: cx.end }];
                out.extend(cx.this_value(cx.a)?);
                Ok(out)
            }
            ext::OP | ext::OP_SLOTS | ext::OP_EXIT | ext::OP_LEAF => self.generic(&cx, chunk, i),
            other => Err(format!("JS extension opcode {other}")),
        }
    }

    fn core(&self, p: &Proto<JsLang>, pc: usize, i: &Insn) -> Result<Option<Vec<Step>>, String> {
        let cx = self.cx(p, pc, i)?;
        let (a, b, c) = (i.a(), i.b(), i.c());
        Ok(Some(match i.op() {
            // The receiver is below the callee.
            Some(V::Call) => vec![sv(S::Call, a, b, c | abi::RECEIVER as usize, 0)],
            // A value above its own object is the callee of a method call.
            Some(V::GetField) if b + 1 == a => match self.constant(&p.consts[i.k()]) {
                Some(name) => vec![Step::named(S::GetField, a, b, 1, name)],
                None => return Ok(None),
            },
            Some(V::Eq) => vec![sv(S::Compare, a, b, c, CMP_STRICT)],
            Some(V::Ne) => vec![sv(S::Compare, a, b, c, CMP_STRICT), sv(S::Test, a, a, 0, 1)],
            Some(op @ (V::JumpIfEq | V::JumpIfNe)) => {
                let target = i.target(pc).ok_or("compare and jump without a target")?;
                let negated = i.aux & CMP_NEGATE != 0;
                let t = cx.t(0);
                vec![
                    sv(S::Compare, t, a, (i.aux & 0xff) as usize, CMP_STRICT),
                    Step::Branch { test: t, when: if op == V::JumpIfEq { !negated } else { negated }, target },
                ]
            }
            _ => return Ok(None),
        }))
    }

    fn cleanup(&self, p: &Proto<JsLang>, pc: usize) -> bool {
        let Ok(u) = self.unit_of(p) else { return true };
        let chunk = &self.plan.units[u].chunk;
        let Some(target) = (0..chunk.ops.len()).find_map(|j| match chunk.ops[j] {
            Op::PushHandler(t) if p.data.pc_map[j] as usize == pc => Some(t),
            _ => None,
        }) else {
            return true;
        };
        match chunk.ops.get(target as usize) {
            Some(Op::IterAbortL(_)) => true,
            Some(Op::StoreLocal(s)) => &*chunk.slot_names[*s as usize] == "%fin_val%",
            _ => false,
        }
    }

    fn function(&self, key: u64) -> Result<Rc<Proto<JsLang>>, String> {
        self.protos.get(key as usize).cloned().ok_or_else(|| format!("unresolved function {key:#x}"))
    }

    fn globals(&self) -> Vec<(String, Global)> {
        library::globals()
    }

    fn methods(&self) -> Vec<(u8, &'static str, I)> {
        library::methods()
    }

    fn properties(&self) -> Vec<(u8, &'static str, I)> {
        library::properties()
    }

    fn hooks(&self) -> Vec<(Hook, &'static str)> {
        library::hooks()
    }

    fn kind_names(&self) -> Vec<(u8, &'static str)> {
        library::kind_names()
    }

    fn messages(&self) -> Vec<(u32, &'static str)> {
        library::messages()
    }

    fn errors(&self) -> Vec<(u32, &'static str)> {
        vec![
            (MISSING, "ReferenceError"), (TYPE, "TypeError"), (BOUNDS, "RangeError"), (abi::MALFORMED, "SyntaxError"),
            (abi::NOT_CALLABLE, "TypeError"), (abi::NOT_ITERABLE, "TypeError"), (abi::STACK_LIMIT, "RangeError"),
            (abi::DOMAIN, "RangeError"),
        ]
    }
}

struct Source {
    path: String,
    body: Vec<Stmt>,
    imports: Vec<(String, Vec<ImportSpec>)>,
}

fn parse(path: &str, src: &str, module: bool) -> Result<Source, String> {
    let (parsed, dynamic) = crate::parser::with_runtime_refusals(|| {
        crate::parser::with_eager_bodies(|| {
            if module {
                crate::parser::parse_module(src)
            } else {
                crate::parser::parse_script(src, false)
            }
        })
    });
    let mut body = parsed.map_err(|e| format!("{path}: SyntaxError: {} (line {})", e.message, e.line))?;
    if module {
        for (k, spec) in dynamic.iter().enumerate().rev() {
            body.insert(0, Stmt::Import(crate::ast::ImportDecl {
                source: spec.clone(),
                specs: vec![ImportSpec::Namespace(format!("%ns{k}"))],
                attr_type: None,
            }));
        }
    }
    let mut imports = Vec::new();
    for stmt in &body {
        match stmt {
            Stmt::Import(d) => {
                if d.attr_type.is_some() {
                    return Err(format!("{path}: import attributes are not supported"));
                }
                imports.push((d.source.to_string(), d.specs.clone()));
            }
            Stmt::ExportNamed { source: Some(from), .. } | Stmt::ExportAll { source: from, .. } => {
                imports.push((from.to_string(), Vec::new()));
            }
            _ => {}
        }
    }
    Ok(Source { path: path.replace('\\', "/"), body, imports })
}

/// The index of the source `spec` names when imported by `from`.
fn resolve_spec(sources: &[Source], from: &str, spec: &str) -> Option<usize> {
    if !spec.starts_with('.') {
        return None;
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for seg in spec.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    let norm = |p: &str| p.trim_start_matches("./").to_string();
    let exts = ["", ".js", ".mjs", ".cjs", ".ts", ".mts", ".cts", "/index.js", "/index.ts"];
    exts.iter().find_map(|e| {
        let want = format!("{joined}{e}");
        sources.iter().position(|s| norm(&s.path) == norm(&want))
    })
}

fn visit(n: usize, deps: &[Vec<usize>], state: &mut [u8], order: &mut Vec<usize>) {
    if state[n] != 0 {
        return;
    }
    state[n] = 1;
    for &d in &deps[n] {
        visit(d, deps, state, order);
    }
    state[n] = 2;
    order.push(n);
}

fn declared(stmt: &Stmt, out: &mut Vec<String>) {
    match stmt {
        Stmt::FuncDecl(f) => out.extend(f.name.clone()),
        Stmt::ClassDecl(c) => out.extend(c.name.clone()),
        Stmt::VarDecl { decls, .. } => {
            for (pattern, _) in decls {
                if let Pattern::Ident(n) = pattern {
                    out.push(n.clone());
                }
            }
        }
        _ => {}
    }
}

struct Lowered {
    body: Vec<Stmt>,
    exports: HashMap<String, String>,
    /// `(exported, specifier, imported)` of `export { imported as exported } from specifier`.
    reexports: Vec<(String, String, String)>,
    /// Specifiers of `export * from`.
    stars: Vec<String>,
    top: Vec<String>,
}

fn lower(source: &Source) -> Result<Lowered, String> {
    let mut out = Lowered {
        body: Vec::new(), exports: HashMap::new(), reexports: Vec::new(), stars: Vec::new(), top: Vec::new(),
    };
    let unsupported = |what: &str| format!("{}: {what} is not supported", source.path);
    for stmt in &source.body {
        match stmt {
            Stmt::Import(_) => {}
            Stmt::ExportDecl(inner) => {
                let mut names = Vec::new();
                declared(inner, &mut names);
                for n in names {
                    out.exports.insert(n.clone(), n.clone());
                    out.top.push(n);
                }
                out.body.push((**inner).clone());
            }
            Stmt::ExportNamed { specs, source: None } => {
                for s in specs {
                    out.exports.insert(s.exported.clone(), s.local.clone());
                }
            }
            Stmt::ExportNamed { specs, source: Some(from) } => {
                for s in specs {
                    out.reexports.push((s.exported.clone(), from.to_string(), s.local.clone()));
                }
            }
            Stmt::ExportAll { source: from, exported: None } => out.stars.push(from.to_string()),
            Stmt::ExportAll { source: from, exported: Some(name) } => {
                out.reexports.push((name.to_string(), from.to_string(), "*".to_string()));
            }
            Stmt::ExportDefault(inner) => match &**inner {
                Stmt::Expr(e) => {
                    out.body.push(Stmt::VarDecl {
                        kind: DeclKind::Const,
                        decls: vec![(Pattern::Ident("*default*".into()), Some(e.clone()))],
                    });
                    out.exports.insert("default".into(), "*default*".into());
                    out.top.push("*default*".into());
                }
                decl @ (Stmt::FuncDecl(_) | Stmt::ClassDecl(_)) => {
                    let mut names = Vec::new();
                    declared(decl, &mut names);
                    let Some(n) = names.pop() else { return Err(unsupported("an anonymous default declaration")) };
                    out.exports.insert("default".into(), n.clone());
                    out.top.push(n);
                    out.body.push(decl.clone());
                }
                _ => return Err(unsupported("this default export")),
            },
            other => {
                declared(other, &mut out.top);
                out.body.push(other.clone());
            }
        }
    }
    Ok(out)
}

/// Compile `sources` (path, text) as one program for the dynamic tier. Modules initialise in
/// dependency order. The module nobody imports last is the program's own: its top-level
/// bindings are globals under their plain names.
pub(crate) fn compile(
    compiler: &mut Compiler, sources: &[(String, String)], strict_module: bool,
) -> Result<(), String> {
    let mut parsed = Vec::new();
    let prelude: String = library::PRELUDE
        .iter()
        .filter(|(trigger, _)| {
            trigger.split('|').any(|t| sources.iter().any(|(_, text)| text.contains(t)))
        })
        .map(|(_, code)| *code)
        .collect();
    if !prelude.is_empty() {
        parsed.push(parse("<prelude>", &prelude, strict_module)?);
    }
    for (path, text) in sources {
        parsed.push(parse(path, text, strict_module)?);
    }
    let mut deps = vec![Vec::new(); parsed.len()];
    for (n, s) in parsed.iter().enumerate() {
        for (spec, _) in &s.imports {
            let target = resolve_spec(&parsed, &s.path, spec)
                .ok_or_else(|| format!("{}: cannot resolve import {spec}", s.path))?;
            deps[n].push(target);
        }
    }
    let mut state = vec![0u8; parsed.len()];
    let mut order = Vec::new();
    for n in 0..parsed.len() {
        visit(n, &deps, &mut state, &mut order);
    }
    let ordinal: HashMap<usize, usize> = order.iter().enumerate().map(|(o, &n)| (n, o)).collect();
    let mut lowered = Vec::new();
    for &n in &order {
        lowered.push(lower(&parsed[n])?);
    }
    let mut plan = Plan::default();
    let last = order.len().saturating_sub(1);
    for (o, &n) in order.iter().enumerate() {
        let mut imports = HashMap::new();
        for (spec, specs) in &parsed[n].imports {
            let target = ordinal[&resolve_spec(&parsed, &parsed[n].path, spec).ok_or("unresolved import")?];
            for s in specs {
                match s {
                    ImportSpec::Default(local) => imports.insert(local.clone(), (target, "default".to_string())),
                    ImportSpec::Named { imported, local } => imports.insert(local.clone(), (target, imported.clone())),
                    ImportSpec::Namespace(local) => imports.insert(local.clone(), (target, "*".to_string())),
                    _ => return Err(format!("{}: this import form is not supported", parsed[n].path)),
                };
            }
        }
        let mut exports: HashMap<String, (usize, String)> =
            lowered[o].exports.iter().map(|(e, l)| (e.clone(), (o, l.clone()))).collect();
        let from = |spec: &String| -> Result<usize, String> {
            let n = resolve_spec(&parsed, &parsed[n].path, spec).ok_or("unresolved re-export")?;
            Ok(ordinal[&n])
        };
        for (exported, spec, imported) in &lowered[o].reexports {
            let t = from(spec)?;
            let found = plan.modules.get(t).and_then(|m| m.exports.get(imported)).cloned();
            exports.insert(exported.clone(), found.unwrap_or((t, imported.clone())));
        }
        for spec in &lowered[o].stars {
            let t = from(spec)?;
            if let Some(m) = plan.modules.get(t) {
                for (name, at) in &m.exports {
                    if name != "default" {
                        exports.entry(name.clone()).or_insert_with(|| at.clone());
                    }
                }
            }
        }
        plan.modules.push(Module {
            prefix: if o == last { String::new() } else { format!("m{o}:") },
            imports,
            exports,
            top: lowered[o].top.clone(),
            root: 0,
        });
    }
    for (o, l) in lowered.into_iter().enumerate() {
        let _ = (&l.reexports, &l.stars);
        let strict = strict_module;
        let func = Function::synthetic(Some(format!("<module {}>", parsed[order[o]].path)), l.body, strict, false);
        let root = plan.add(Rc::new(func), None, o, true)?;
        plan.modules[o].root = root;
    }
    plan.close()?;
    let mut protos = Vec::new();
    for unit in &plan.units {
        let d = Dynamic { nupvals: unit.upvals.len() as u8, root: unit.root };
        let proto = translate::dynamic(&unit.chunk, d)
            .map_err(|why| format!("{}: {why}", unit.func.name.as_deref().unwrap_or("<anonymous>")))?;
        protos.push(Rc::new(proto));
    }
    let roots: Vec<_> = plan.modules.iter().map(|m| protos[m.root].clone()).collect();
    let adapter = JsAdapter { plan, protos, strict: strict_module };
    let mut engine = crate::Engine::new();
    let lang = JsLang::of(&mut engine.interp);
    compiler.add_dynamic(Program { lang: &*lang, adapter: &adapter, roots, entries: vec![] })
}
