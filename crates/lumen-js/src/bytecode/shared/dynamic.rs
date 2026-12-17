//! JS on the dynamic tier: the JS instructions the shared translation cannot express alone, written
//! as Lumen IR operations over cells (captured bindings), globals (module-level bindings) and the
//! library, and the translation of a program's sources into one module.

use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, ARITH_AND, LIST, OBJECT};
use lumen_vm::aot_abi::{BOUNDS, MISSING, TYPE, UTF16, ZERO_BASED};
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::bytecode::{Insn, Op as V, Proto, CMP_NEGATE};
use lumen_vm::ir::import::{self, Facts, Unit};
use lumen_vm::ir::{run, Args, Arith, Capture, Compare, Const, Intrinsic as I, Library, NumberFormat, Op, Operand, Over, Results, Rules, Spread};

use super::translate::{self, ext, Dynamic};
use super::JsLang;
use crate::ast::{DeclKind, Function, ImportSpec, MemberKind, Pattern, Stmt};
use crate::bytecode::{CapInit, Op as JsOp, UpdKind};
use crate::value::Value;

mod library;
mod scope;

use scope::{cap_name, Binding, Key, Module, Part, Place, Plan, Role, UnitId};

/// Scratch registers of one instruction.
const SCRATCH: usize = 10;

struct JsSource {
    plan: Plan,
    protos: Vec<Rc<Proto<JsLang>>>,
    strict: bool,
}

fn rest_from(cx: &Cx, out: &mut Unit<'_, JsLang>, slot: usize, from: usize) {
    out.emit(Op::RestList { dst: cx.t(6), tuple: false });
    out.emit(Op::Const { dst: cx.t(7), value: Const::Num(from as f64) });
    out.emit(Op::library(slot, I::ListSlice, [cx.t(6), cx.t(6) + 1]));
}

fn owned_names<K>(entries: Vec<(K, &'static str)>) -> Vec<(K, String)> {
    entries.into_iter().map(|(k, n)| (k, n.to_string())).collect()
}

/// The registers of one instruction.
struct Cx<'a> {
    ad: &'a JsSource,
    u: UnitId,
    /// First register of the cells.
    base: usize,
    scratch: usize,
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
        self.scratch + k
    }
    fn tdz(&self, reg: usize) -> Vec<Op> {
        vec![
            Op::Const { dst: self.t(0), value: Const::Hole },
            Op::Compare { dst: self.t(1), op: Compare::Same, lhs: reg, rhs: self.t(0) },
            Op::Branch { test: self.t(1), when: false, to: self.end },
            Op::Fail { code: MISSING },
        ]
    }
    fn read(&self, place: &Place, dst: usize, check: bool) -> Result<Vec<Op>, String> {
        Ok(match place {
            Place::Global { name, .. } => vec![Op::GetGlobal { dst, name: name.into(), optional: !check }],
            Place::Cell(b) if b.owner() == self.u => vec![Op::GetCell { dst, cell: self.cell(b)?, unset: false }],
            Place::Cell(b) => {
                let idx = self.ad.plan.upval_index(self.u, b).ok_or("uncaptured outer binding")?;
                vec![Op::GetCapturedCell { dst, index: idx }]
            }
            Place::Namespace(m) => {
                let plan = &self.ad.plan;
                let mut names: Vec<_> = plan.modules[*m].exports.iter().collect();
                names.sort();
                let mut v = vec![Op::New { dst, kind: OBJECT, items: vec![] }];
                for (name, (module, local)) in names {
                    if local == "*" {
                        return Err("a namespace re-exported inside a namespace".into());
                    }
                    v.push(Op::GetGlobal { dst: self.t(0), name: plan.key(*module, local).as_str().into(), optional: false });
                    v.push(Op::SetField { on: dst, name: name.into(), src: self.t(0) });
                }
                v
            }
        })
    }
    fn write(&self, place: &Place, src: usize) -> Result<Vec<Op>, String> {
        Ok(match place {
            Place::Global { name, .. } => vec![Op::SetGlobal { name: name.into(), src }],
            Place::Cell(b) if b.owner() == self.u => vec![Op::SetCell { cell: self.cell(b)?, src }],
            Place::Cell(b) => {
                let idx = self.ad.plan.upval_index(self.u, b).ok_or("uncaptured outer binding")?;
                vec![Op::SetCapturedCell { index: idx, src }]
            }
            Place::Namespace(_) => return Err("assignment to a module namespace".into()),
        })
    }
    /// The receiver of this activation: the lexical one in arrows and derived constructors.
    fn this_value(&self, dst: usize) -> Result<Vec<Op>, String> {
        let unit = &self.ad.plan.units[self.u];
        if unit.func.is_arrow || unit.chunk.is_derived() {
            return match self.ad.plan.this_cell(self.u) {
                Some(b) => self.read(&Place::Cell(b), dst, true),
                None => Ok(vec![Op::Const { dst: dst, value: Const::Nil }]),
            };
        }
        Ok(vec![Op::Copy { dst: dst, src: unit.chunk.n_slots }])
    }
    /// The object whose prototype `super` reads, into `dst`.
    fn home(&self, dst: usize) -> Result<Vec<Op>, String> {
        let b = self.ad.plan.home(self.u).ok_or("super outside a class member")?;
        self.read(&Place::Cell(b), dst, false)
    }
    /// The closure of child `child` in `dst`, sharing the cells it captures.
    fn closure(&self, child: UnitId, dst: usize, out: &mut Unit<'_, JsLang>) -> Result<(), String> {
        let mut captures = Vec::new();
        let mut itself = None;
        for b in self.ad.plan.units[child].upvals.iter() {
            if matches!(b, Binding::Callee(c, _) if *c == child) {
                let cell = self.t(8);
                out.emit(Op::Const { dst: self.t(9), value: Const::Nil });
                out.emit(Op::NewCell { dst: cell, src: self.t(9) });
                captures.push(Capture::Reg(cell));
                itself = Some(cell);
            } else if b.owner() == self.u {
                captures.push(Capture::Reg(self.cell(b)?));
            } else {
                let idx = self.ad.plan.upval_index(self.u, b).ok_or("uncaptured outer binding")?;
                captures.push(Capture::Outer(idx));
            }
        }
        let function = out.keyed(child as u64)?;
        out.emit(Op::Closure { dst, function, captures });
        if let Some(cell) = itself {
            out.emit(Op::SetCell { cell, src: dst });
        }
        Ok(())
    }
    fn call_thunk(&self, out: &mut Unit<'_, JsLang>, unit: UnitId, dst: usize, receiver: Option<usize>) -> Result<(), String> {
        self.closure(unit, dst, out)?;
        out.emit(match receiver {
            Some(r) => Op::Copy { dst: dst + 1, src: r },
            None => Op::Const { dst: dst + 1, value: Const::Nil },
        });
        out.emit(Op::Call { callee: dst, receiver: None, args: Args::one(dst + 1), results: Results::one(dst) });
        Ok(())
    }
    /// `typeof` of `R(a)` into `R(a)`.
    fn typeof_(&self, a: usize) -> Vec<Op> {
        let s = self.t(2);
        vec![
            Op::Copy { dst: s, src: a },
            Op::library(a, I::TypeName, [s]),
            Op::BranchNil { test: s, when: false, empty: true, to: self.end },
            Op::Const { dst: a, value: Const::text("object") },
            Op::BranchNil { test: s, when: false, empty: false, to: self.end },
            Op::Const { dst: a, value: Const::text("undefined") },
        ]
    }
    /// Read-modify-write of a variable; the old or new value ends in `R(out)` per `kind`.
    fn update(&self, kind: UpdKind, read: Vec<Op>, write: Vec<Op>, out: usize) -> Vec<Op> {
        let (old, new, one) = (self.t(0), self.t(4), self.t(5));
        let dec = matches!(kind, UpdKind::PreDec | UpdKind::PostDec | UpdKind::DecDiscard);
        let mut steps = read;
        steps.extend([
            Op::library(old, I::ToNumber, [old]),
            Op::Const { dst: one, value: Const::Num(1.0) },
            Op::Binary { dst: new, op: if dec { Arith::Sub } else { Arith::Add }, lhs: old, rhs: Operand::Reg(one), in_place: false },
        ]);
        steps.extend(write);
        match kind {
            UpdKind::PreInc | UpdKind::PreDec => steps.push(Op::Copy { dst: out, src: new }),
            UpdKind::PostInc | UpdKind::PostDec => steps.push(Op::Copy { dst: out, src: old }),
            UpdKind::IncDiscard | UpdKind::DecDiscard => {}
        }
        steps
    }
}

impl JsSource {
    fn unit_of(&self, p: &Proto<JsLang>) -> Result<UnitId, String> {
        self.plan.by_chunk.get(&(p.data.chunk as usize)).copied().ok_or_else(|| "prototype of an unknown function".into())
    }

    fn cx<'a>(&'a self, p: &Proto<JsLang>, pc: usize, i: &Insn, out: &mut Unit<'_, JsLang>) -> Result<Cx<'a>, String> {
        Ok(Cx { ad: self, u: self.unit_of(p)?, base: p.max_stack as usize, scratch: out.regs(SCRATCH), end: pc + i.len as usize, a: i.a() })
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

    fn enter(&self, cx: &Cx, out: &mut Unit<'_, JsLang>) -> Result<(), String> {
        let unit = &self.plan.units[cx.u];
        let chunk = &unit.chunk;
        let ns = chunk.n_slots;
        out.emit(Op::Copy { dst: ns, src: 0 });
        if !self.strict && !unit.func.is_strict && !unit.func.is_arrow && unit.role.is_none() {
            out.emit(Op::library(ns, I::NilToGlobals, [ns]));
        }
        let params = chunk.n_params.min(ns);
        if params > 0 {
            out.emit(Op::Varargs { results: Results::To { first: 0, count: params } });
        }
        match (chunk.virt_base, chunk.rest_slot, chunk.arguments_slot) {
            (Some(base), Some(slot), _) => rest_from(cx, out, slot as usize, base as usize),
            (Some(_), None, Some(slot)) => out.emit(Op::RestList { dst: slot as usize, tuple: false }),
            (Some(_), None, None) => return Err("virtual arguments without a slot".into()),
            (None, Some(slot), _) => rest_from(cx, out, slot as usize, chunk.n_params),
            (None, None, Some(slot)) => out.emit(Op::RestList { dst: slot as usize, tuple: false }),
            (None, None, None) => {}
        }
        for &slot in &chunk.var_force_resets {
            out.emit(Op::Const { dst: slot as usize, value: Const::Nil });
        }
        let nil = cx.t(0);
        if !unit.root {
            if chunk.env_this && !unit.func.is_arrow {
                let cell = cx.cell(&Binding::Cap(cx.u, "this".into()))?;
                if chunk.is_derived() {
                    out.extend([Op::Const { dst: nil, value: Const::Hole }, Op::NewCell { dst: cell, src: nil }]);
                } else {
                    out.emit(Op::NewCell { dst: cell, src: ns });
                }
            }
            for init in &chunk.cap_inits {
                let cell = cx.cell(&Binding::Cap(cx.u, cap_name(init).into()))?;
                match init {
                    CapInit::Param(k, _) => out.emit(Op::NewCell { dst: cell, src: *k as usize }),
                    CapInit::Var(_) | CapInit::Fn(..) => {
                        out.extend([Op::Const { dst: nil, value: Const::Nil }, Op::NewCell { dst: cell, src: nil }]);
                    }
                    CapInit::Lexical(..) => out.extend([Op::Const { dst: nil, value: Const::Hole }, Op::NewCell { dst: cell, src: nil }]),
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
                out.emit(Op::Const { dst: nil, value: value });
                out.extend(cx.write(&place, nil)?);
            }
        }
        for init in &chunk.cap_inits {
            if let CapInit::Fn(fidx, name) = init {
                let child = unit.children[*fidx as usize];
                cx.closure(child, nil, out)?;
                out.extend(cx.write(&self.own_cap(cx, name), nil)?);
            }
        }
        if let Some(r) = unit.role.filter(|r| r.role == Role::Ctor && !self.plan.classes[r.site].derived) {
            let cell = Place::Cell(self.plan.class_cell(r.site, Part::Fields));
            out.extend(cx.read(&cell, cx.t(0), false)?);
            out.extend([Op::Copy { dst: cx.t(1), src: ns }, Op::Call { callee: cx.t(0), receiver: None, args: Args::one(cx.t(0) + 1), results: Results::NONE }]);
        }
        Ok(())
    }

    /// Evaluate a class: its prototype object, constructor, members and static elements.
    fn make_class(&self, cx: &Cx, cidx: u32, out: &mut Unit<'_, JsLang>) -> Result<(), String> {
        let plan = &self.plan;
        let site = plan.classes.iter().position(|c| c.unit == cx.u && c.cidx == cidx).ok_or("unplanned class")?;
        let class = &plan.classes[site];
        let a = cx.a;
        let cellof = |part| cx.cell(&plan.class_cell(site, part));
        let (proto, ctor, parent, fields) = (cellof(Part::Proto)?, cellof(Part::Ctor)?, cellof(Part::Parent)?, cellof(Part::Fields)?);
        let (t0, t1, t2, t3, t4, t5) = (cx.t(0), cx.t(1), cx.t(2), cx.t(3), cx.t(4), cx.t(5));
        let (base, p) = (cx.t(6), cx.t(7));
        out.emit(Op::Const { dst: t0, value: Const::Nil });
        for cell in [proto, ctor, parent, fields] {
            out.emit(Op::NewCell { dst: cell, src: t0 });
        }
        for (i, m) in class.members.iter().enumerate() {
            if matches!(m.key, Key::Computed(_)) && m.kind == MemberKind::Field {
                out.emit(Op::NewCell { dst: cellof(Part::Key(i))?, src: t0 });
            }
        }
        let named = class.name.is_some();
        if named {
            out.extend([Op::Const { dst: t0, value: Const::Hole }, Op::NewCell { dst: cellof(Part::Name)?, src: t0 }]);
        }
        match class.heritage {
            Some(h) => {
                cx.call_thunk(out, h, t0, None)?;
                out.extend([
                    Op::SetCell { cell: parent, src: t0 },
                    Op::Copy { dst: t2, src: t0 },
                    Op::Const { dst: t3, value: Const::text("prototype") },
                    Op::Copy { dst: t4, src: t0 },
                    Op::library(base, I::GetAttribute, [t2, t2 + 1, t2 + 2]),
                    Op::Copy { dst: p, src: t0 },
                ]);
            }
            None => out.emit(Op::Const { dst: base, value: Const::Nil }),
        }
        let bases = usize::from(class.heritage.is_some());
        out.emit(Op::NewObject { dst: t5, kind: OBJECT, proto: base });
        out.emit(Op::SetCell { cell: proto, src: t5 });
        out.emit(Op::NewClass { dst: a, name: Const::text(class.name.as_deref().unwrap_or("")), bases: run(p, bases) });
        out.extend([
            Op::SetCell { cell: ctor, src: a },
            Op::SetField { on: a, name: "prototype".into(), src: t5 },
            Op::SetField { on: t5, name: "constructor".into(), src: a },
        ]);
        if let Some(name) = class.name.as_deref() {
            out.extend([Op::Const { dst: t0, value: Const::text(name) }, Op::SetField { on: a, name: "name".into(), src: t0 }]);
        }
        cx.closure(class.fields.ok_or("a class without field definitions")?, t0, out)?;
        out.emit(Op::SetCell { cell: fields, src: t0 });
        cx.closure(class.ctor, t0, out)?;
        out.emit(Op::SetField { on: t5, name: "%init".into(), src: t0 });

        let mut deferred = Vec::new();
        for (i, m) in class.members.iter().enumerate() {
            let target = if m.is_static { a } else { t5 };
            let key = match &m.key {
                Key::Text(k) => {
                    out.emit(Op::Const { dst: t1, value: Const::text(k) });
                    None
                }
                Key::Computed(thunk) => {
                    cx.call_thunk(out, *thunk, t1, None)?;
                    out.emit(Op::library(t1, I::ToKey, [t1]));
                    if m.kind == MemberKind::Field {
                        out.emit(Op::SetCell { cell: cellof(Part::Key(i))?, src: t1 });
                    }
                    Some(())
                }
            };
            match (m.kind, m.unit) {
                (MemberKind::Method, Some(unit)) => {
                    cx.closure(unit, t0, out)?;
                    out.emit(Op::SetIndex { on: target, key: t1, src: t0 });
                }
                (MemberKind::Get | MemberKind::Set, Some(unit)) => {
                    cx.closure(unit, t0, out)?;
                    out.emit(Op::Accessor { on: target, key: t1, function: t0, setter: m.kind == MemberKind::Set });
                }
                (MemberKind::StaticBlock, _) | (MemberKind::Field, _) if m.is_static || m.kind == MemberKind::StaticBlock => {
                    deferred.push(i);
                }
                _ => {}
            }
            let _ = key;
        }
        if named {
            out.emit(Op::SetCell { cell: cellof(Part::Name)?, src: a });
        }
        for i in deferred {
            let m = &class.members[i];
            match m.unit {
                Some(unit) => cx.call_thunk(out, unit, t0, Some(a))?,
                None => out.emit(Op::Const { dst: t0, value: Const::Nil }),
            }
            if m.kind == MemberKind::Field {
                match &m.key {
                    Key::Text(k) => out.emit(Op::SetField { on: a, name: k.into(), src: t0 }),
                    Key::Computed(_) => {
                        out.emit(Op::GetCell { dst: t1, cell: cellof(Part::Key(i))?, unset: false });
                        out.emit(Op::SetIndex { on: a, key: t1, src: t0 });
                    }
                }
            }
        }
        Ok(())
    }

    /// `super(...)`: run the parent's initializer on the receiver when it has one.
    fn super_parent(&self, cx: &Cx, args: usize, spread: bool) -> Result<Vec<Op>, String> {
        let a = cx.a;
        let ns = self.plan.units[cx.u].chunk.n_slots;
        let (t0, t1, t2) = (cx.t(0), cx.t(1), cx.t(2));
        let role = self.plan.class_role(cx.u).ok_or("super() outside a class")?;
        let proto = Place::Cell(self.plan.class_cell(role.site, Part::Proto));
        let mut out = cx.read(&proto, t0, false)?;
        out.extend([
            Op::GetPrototype { dst: t1, src: t0 },
            Op::GetField { dst: t2, on: t1, name: "%init".into(), called: false },
            Op::BranchNil { test: t2, when: true, empty: false, to: cx.end },
        ]);
        if spread {
            let (f, recv, list) = (cx.t(3), cx.t(4), cx.t(5));
            let fixed = args.saturating_sub(1);
            out.extend([
                Op::Copy { dst: f, src: t2 },
                Op::Copy { dst: recv, src: ns },
                Op::New { dst: list, kind: LIST, items: run(a + 2, fixed) },
                Op::Extend { to: list, from: a + 2 + fixed },
                Op::library(a, I::ApplyWithReceiver, [f, f + 1, f + 2]),
            ]);
        } else {
            out.extend([Op::Copy { dst: a, src: t2 }, Op::Copy { dst: a + 1, src: ns }, Op::Call { callee: a, receiver: None, args: Args::run(a + 1, args + 1), results: Results::one(a) }]);
        }
        out.extend([
            Op::BranchNil { test: a, when: true, empty: false, to: cx.end },
            Op::Copy { dst: ns, src: a },
        ]);
        Ok(out)
    }

    /// `super(...)` of a parent that has no `%init`: the parent is constructed with the
    /// arguments and the result, given the receiver's prototype, replaces the receiver.
    fn super_native(&self, cx: &Cx, args: usize, spread: bool) -> Result<Vec<Op>, String> {
        let a = cx.a;
        let ns = self.plan.units[cx.u].chunk.n_slots;
        let (t0, t1, t2, t3, t4, t5) = (cx.t(0), cx.t(1), cx.t(2), cx.t(3), cx.t(4), cx.t(5));
        let role = self.plan.class_role(cx.u).ok_or("super() outside a class")?;
        let mut out = cx.read(&Place::Cell(self.plan.class_cell(role.site, Part::Proto)), t0, false)?;
        out.extend([
            Op::GetPrototype { dst: t1, src: t0 },
            Op::GetField { dst: t2, on: t1, name: "%init".into(), called: false },
            Op::BranchNil { test: t2, when: false, empty: false, to: cx.end },
        ]);
        let fixed = if spread { args.saturating_sub(1) } else { args };
        out.push(Op::New { dst: t4, kind: LIST, items: run(a + 2, fixed) });
        if spread {
            out.push(Op::Extend { to: t4, from: a + 2 + fixed });
        }
        out.extend(cx.read(&Place::Cell(self.plan.class_cell(role.site, Part::Parent)), t3, false)?);
        out.extend([
            Op::library(t5, I::ConstructList, [t3, t3 + 1]),
            Op::Copy { dst: t1, src: t5 },
            Op::library(t2, I::GetMetatable, [ns]),
            Op::library(t0, I::SetMetatable, [t1, t1 + 1]),
            Op::Copy { dst: ns, src: t5 },
        ]);
        Ok(out)
    }

    /// What follows the parent's initializer in `super(...)`: bind `this`, define the fields.
    fn super_bind(&self, cx: &Cx, args: usize, spread: bool) -> Result<Vec<Op>, String> {
        let a = cx.a;
        let unit = &self.plan.units[cx.u];
        let ns = unit.chunk.n_slots;
        let (t0, t1, t2) = (cx.t(0), cx.t(1), cx.t(2));
        let role = self.plan.class_role(cx.u).ok_or("super() outside a class")?;
        let this_binding = self.plan.this_cell(cx.u).ok_or("super() outside a constructor")?;
        let mut out = if this_binding.owner() == cx.u {
            vec![Op::GetCell { dst: t0, cell: cx.cell(&this_binding)?, unset: true }]
        } else {
            let idx = self.plan.upval_index(cx.u, &this_binding).ok_or("uncaptured constructor this")?;
            vec![Op::GetCapturedCell { dst: t0, index: idx }]
        };
        out.extend([
            Op::Const { dst: t1, value: Const::Hole },
            Op::library(t0, I::RawEqual, [t0, t0 + 1]),
            Op::Const { dst: t1, value: Const::text("Super constructor may only be called once") },
            Op::library(t2, I::Assert, [t0, t0 + 1]),
        ]);
        out.extend(cx.write(&Place::Cell(this_binding), ns)?);
        out.extend(cx.read(&Place::Cell(self.plan.class_cell(role.site, Part::Fields)), t0, false)?);
        out.extend([Op::Copy { dst: t1, src: ns }, Op::Call { callee: t0, receiver: None, args: Args::one(t0 + 1), results: Results::NONE }, Op::Copy { dst: a, src: ns }]);
        if !spread && args > 0 {
            out.extend(cx.read(&Place::Cell(self.plan.class_cell(role.site, Part::Proto)), t0, false)?);
            out.extend([
                Op::GetPrototype { dst: t1, src: t0 },
                Op::GetField { dst: t2, on: t1, name: "%init".into(), called: false },
                Op::Branch { test: t2, when: true, to: cx.end },
                Op::SetField { on: ns, name: "message".into(), src: a + 2 },
            ]);
        }
        Ok(out)
    }

    fn root_sync(&self, cx: &Cx) -> Vec<Op> {
        let unit = &self.plan.units[cx.u];
        let chunk = &unit.chunk;
        let mut out = Vec::new();
        for name in &self.plan.modules[unit.module].top {
            if chunk.cap_inits.iter().any(|c| cap_name(c) == name) {
                continue;
            }
            if let Some(slot) = chunk.slot_names.iter().position(|s| &**s == name.as_str()) {
                out.push(Op::SetGlobal { name: self.plan.key(unit.module, name).as_str().into(), src: slot });
            }
        }
        out
    }

    /// `LoadName`, `LoadCap`, `LoadNameForCall` and the stores of `ext::LOAD_NAME` / `STORE_NAME`.
    fn names(&self, cx: &Cx, chunk: &crate::bytecode::Chunk, i: &Insn) -> Result<Vec<Op>, String> {
        let a = i.a();
        let name = |k: u32| chunk.names[k as usize].to_string();
        let jpc = i.aux as usize;
        match chunk.ops[jpc] {
            JsOp::LoadCap(k) => {
                let n = name(k);
                let place = self.own_cap(cx, &n);
                let mut out = cx.read(&place, a, true)?;
                if matches!(place, Place::Global { .. }) && self.is_lexical(cx.u, &n) {
                    out.extend(cx.tdz(a));
                }
                Ok(out)
            }
            JsOp::LoadName(k, _) => cx.read(&self.plan.resolve(cx.u, &name(k)), a, true),
            JsOp::LoadNameForCall(k, _) => {
                let mut out = vec![Op::Const { dst: a, value: Const::Nil }];
                out.extend(cx.read(&self.plan.resolve(cx.u, &name(k)), a + 1, true)?);
                Ok(out)
            }
            JsOp::StoreCap(k) | JsOp::StoreCapInit(k) => {
                let n = name(k);
                if matches!(chunk.ops[jpc], JsOp::StoreCap(_)) && self.is_const(cx.u, &n) {
                    return Ok(vec![Op::Fail { code: TYPE }]);
                }
                cx.write(&self.own_cap(cx, &n), a)
            }
            JsOp::StoreNameCached(k, _) | JsOp::StoreName(k) => cx.write(&self.plan.resolve(cx.u, &name(k)), a),
            _ => Err("unresolved JS name operation".into()),
        }
    }

    fn calls_with_spread(&self, cx: &Cx, a: usize, n: usize, this: bool) -> Vec<Op> {
        let (f, recv, list) = (cx.t(0), cx.t(1), cx.t(2));
        let (callee, first) = if this { (a + 1, a + 2) } else { (a, a + 1) };
        let fixed = n.saturating_sub(1);
        let mut out = vec![Op::Copy { dst: f, src: callee }];
        out.push(if this { Op::Copy { dst: recv, src: a } } else { Op::Const { dst: recv, value: Const::Nil } });
        out.push(Op::New { dst: list, kind: LIST, items: run(first, fixed) });
        out.push(Op::Extend { to: list, from: first + fixed });
        out.push(Op::library(a, I::ApplyWithReceiver, [f, f + 1, f + 2]));
        out
    }

    fn generic(&self, cx: &Cx, chunk: &crate::bytecode::Chunk, i: &Insn, out: &mut Unit<'_, JsLang>) -> Result<(), String> {
        let a = i.a();
        let jpc = i.aux as usize;
        let op = match chunk.ops[jpc] {
            JsOp::InEnv(_) => chunk.ops[jpc + 1],
            other => other,
        };
        let name = |k: u32| chunk.names[k as usize].to_string();
        let private = |k: u32| {
            let n = name(k);
            self.plan.private_key(cx.u, &n).unwrap_or(n)
        };
        let (t0, t1, t2) = (cx.t(0), cx.t(1), cx.t(2));
        let ops = match op {
            JsOp::Plus => vec![Op::library(a, I::ToNumber, [a])],
            JsOp::BitNot => vec![Op::Invert { dst: a, src: a }],
            JsOp::Typeof => cx.typeof_(a),
            JsOp::TypeofName(k) => {
                let mut v = cx.read(&self.plan.resolve(cx.u, &name(k)), a, false)?;
                v.extend(cx.typeof_(a));
                v
            }
            JsOp::Void => vec![Op::Const { dst: a, value: Const::Nil }],
            JsOp::ToStr => vec![Op::Format { dst: a, src: a, quoted: false, spec: None }],
            JsOp::Concat(n) => match n {
                0 => vec![Op::Const { dst: a, value: Const::text("") }],
                1 => vec![],
                n => vec![Op::Concat { dst: a, parts: (a..=a + n as usize - 1).collect() }],
            },
            JsOp::GenBin(k) => match name(k).as_str() {
                "**" => vec![Op::Binary { dst: a, op: Arith::Pow, lhs: a, rhs: Operand::Reg(a + 1), in_place: false }],
                "in" => vec![Op::Copy { dst: t0, src: a + 1 }, Op::Copy { dst: t1, src: a }, Op::library(a, I::HasAttribute, [t0, t0 + 1])],
                "instanceof" => vec![Op::InstanceOf { dst: a, src: a, class: a + 1 }],
                other => return Err(format!("binary operator {other}")),
            },
            JsOp::InstanceOf(_) => vec![Op::InstanceOf { dst: a, src: a, class: a + 1 }],
            JsOp::Throw => vec![Op::Throw { value: a, keeps_frames: false }],
            JsOp::Await if jpc >= 2 && matches!(chunk.ops[jpc - 1], JsOp::JumpIfFalse(_)) && matches!(chunk.ops[jpc - 2], JsOp::AsyncCloseCall(..)) => {
                vec![Op::Await { dst: a + 1, src: a + 1 }]
            }
            JsOp::Await => vec![Op::Await { dst: a, src: a }],
            JsOp::InitialYield => vec![],
            JsOp::Yield => vec![Op::Yield { values: Args::one(a), results: Results::one(a) }, Op::Const { dst: a + 1, value: Const::Bool(false) }],
            JsOp::YieldDelegate(it) => vec![Op::Delegate { dst: a, src: it as usize }, Op::Const { dst: a + 1, value: Const::Bool(false) }],
            JsOp::GetAsyncIter => vec![
                Op::Iterate { dst: t0, src: a, over: Over::Default }, Op::Copy { dst: a, src: t0 }, Op::Const { dst: a + 1, value: Const::Nil }, Op::Const { dst: a + 2, value: Const::Num(0.0) },
            ],
            JsOp::AsyncIterNext(it, _, st) => vec![Op::Next { dst: a, iterator: it as usize, has: st as usize }],
            JsOp::AsyncIterResult(st) => vec![Op::Copy { dst: a + 1, src: st as usize }],
            JsOp::AsyncCloseCall(it, _) => vec![Op::CloseIterator { iterator: it as usize, result: Some((a + 1, a)) }],
            JsOp::AsyncCloseCheck(_) => vec![],
            JsOp::AsyncDelegateInit => vec![
                Op::Iterate { dst: t0, src: a, over: Over::Default }, Op::Copy { dst: a, src: t0 }, Op::Const { dst: a + 1, value: Const::Nil }, Op::Const { dst: a + 2, value: Const::Num(0.0) },
            ],
            JsOp::AsyncDelegateCall(it, _, rt) => vec![
                Op::Delegate { dst: t0, src: it as usize },
                Op::Copy { dst: a, src: t0 }, Op::Const { dst: a + 1, value: Const::Bool(true) }, Op::Const { dst: rt as usize, value: Const::Bool(false) },
            ],
            JsOp::AsyncDelegateResult(fs, dn) => vec![Op::Const { dst: dn as usize, value: Const::Bool(true) }, Op::Copy { dst: a + 1, src: fs as usize }],
            JsOp::AsyncDelegateCloseReject(..) | JsOp::AsyncDelegateSpecial(_, true) => vec![Op::Throw { value: a, keeps_frames: false }],
            JsOp::AsyncDelegateSpecial(_, false) => vec![],
            JsOp::NewSpread(argc) => {
                let argc = argc as usize;
                vec![
                    Op::Copy { dst: t0, src: a },
                    Op::New { dst: t1, kind: LIST, items: run(a + 1, argc - 1) },
                    Op::Extend { to: t1, from: a + argc },
                    Op::library(a, I::ConstructList, [t0, t0 + 1]),
                ]
            }
            JsOp::MakeClass(cidx, _) => {
                cx.ad.make_class(cx, cidx, out)?;
                vec![]
            }
            JsOp::SuperBase => {
                let mut v = cx.home(a)?;
                v.push(Op::GetPrototype { dst: a, src: a });
                v
            }
            JsOp::SuperGet(k) => {
                let mut v = cx.home(t0)?;
                v.push(Op::GetParent { dst: a, receiver: a, after: t0, name: Const::text(&name(k)) });
                v
            }
            JsOp::SuperGetElem => {
                let mut v = cx.home(t0)?;
                v.extend([Op::GetPrototype { dst: t0, src: t0 }, Op::GetIndex { dst: a, on: t0, key: a + 1 }]);
                v
            }
            JsOp::SuperMethod(k, _) => {
                let mut v = vec![Op::Copy { dst: t0, src: a }];
                v.extend(cx.this_value(a)?);
                v.push(Op::GetField { dst: a + 1, on: t0, name: name(k).as_str().into(), called: false });
                v
            }
            JsOp::SuperMethodElem(_) => {
                let mut v = vec![Op::Copy { dst: t0, src: a }, Op::Copy { dst: t1, src: a + 1 }];
                v.extend(cx.this_value(a)?);
                v.push(Op::GetIndex { dst: a + 1, on: t0, key: t1 });
                v
            }
            JsOp::SuperCtor => {
                let ns = chunk.n_slots;
                vec![Op::Const { dst: a, value: Const::Nil }, Op::Copy { dst: a + 1, src: ns }, Op::GetField { dst: a + 1, on: a + 1, name: "constructor".into(), called: false }]
            }
            JsOp::SuperCall(n) => cx.ad.super_parent(cx, n as usize, false)?,
            JsOp::SuperCallSpread(n) => cx.ad.super_parent(cx, n as usize, true)?,
            JsOp::LoadNewTarget => match self.plan.class_role(cx.u) {
                Some(r) if r.role == Role::Ctor => {
                    let mut v = cx.this_value(a)?;
                    v.push(Op::GetField { dst: a, on: a, name: "constructor".into(), called: false });
                    v
                }
                _ => vec![Op::Const { dst: a, value: Const::Nil }],
            },
            JsOp::CallSpread(n) | JsOp::TailCallSpread(n, false) => self.calls_with_spread(cx, a, n as usize, false),
            JsOp::CallSpreadThis(n) | JsOp::TailCallSpread(n, true) => self.calls_with_spread(cx, a, n as usize, true),
            JsOp::New(n) => vec![Op::Construct { dst: a, class: a, args: run(a + 1, n as usize) }],
            JsOp::MakeArray(n) => vec![Op::New { dst: a, kind: LIST, items: run(a, n as usize) }],
            JsOp::MakeObject(start, count, _) => {
                let mut v = vec![Op::New { dst: t0, kind: OBJECT, items: vec![] }];
                for k in 0..count as usize {
                    v.push(Op::SetField { on: t0, name: name(start + k as u32).as_str().into(), src: a + k });
                }
                v.push(Op::Copy { dst: a, src: t0 });
                v
            }
            JsOp::NewObject => vec![Op::New { dst: a, kind: OBJECT, items: vec![] }],
            JsOp::InitProp(k, _) => vec![Op::SetField { on: a, name: name(k).as_str().into(), src: a + 1 }],
            JsOp::InitPropComputed(_) => vec![Op::SetIndex { on: a, key: a + 1, src: a + 2 }],
            JsOp::CopyDataProps => vec![Op::library(a, I::ObjectAssign, [a, a + 1])],
            JsOp::SetProtoLit => vec![Op::SetPrototype { on: a, proto: a + 1 }],
            JsOp::InitMethod(f, n, kind) => {
                let child = cx.ad.plan.units[cx.u].children[f as usize];
                let mut v = Vec::new();
                cx.closure(child, t0, out)?;
                let key = if n == u32::MAX {
                    a + 1
                } else {
                    v.push(Op::Const { dst: t1, value: Const::text(&name(n)) });
                    t1
                };
                match kind {
                    0 if n == u32::MAX => v.push(Op::SetIndex { on: a, key, src: t0 }),
                    0 => v.push(Op::SetField { on: a, name: name(n).as_str().into(), src: t0 }),
                    1 => v.push(Op::Accessor { on: a, key, function: t0, setter: false }),
                    _ => v.push(Op::Accessor { on: a, key, function: t0, setter: true }),
                }
                v
            }
            JsOp::MakeClosure(f, _) => {
                let child = cx.ad.plan.units[cx.u].children[f as usize];
                cx.closure(child, a, out)?;
                vec![]
            }
            JsOp::DeleteProp(k, _) => vec![Op::Const { dst: t0, value: Const::text(&name(k)) }, Op::Delete { on: a, key: t0, existed: t1 }, Op::Copy { dst: a, src: t1 }],
            JsOp::DeleteElem(_) => vec![Op::Delete { on: a, key: a + 1, existed: t1 }, Op::Copy { dst: a, src: t1 }],
            JsOp::DestructureGuard => vec![
                Op::BranchNil { test: a, when: false, empty: true, to: cx.end },
                Op::Fail { code: TYPE },
            ],
            JsOp::DestructureArr(n) => vec![Op::Copy { dst: t0, src: a }, Op::Unpack { first: a, count: n as usize, src: t0, how: Spread::Pad }],
            JsOp::ObjRest(start, count) => {
                let mut v = vec![Op::New { dst: t0, kind: OBJECT, items: vec![] }, Op::Copy { dst: t1, src: t0 }, Op::Copy { dst: t2, src: a }, Op::library(t0, I::ObjectAssign, [t1, t1 + 1])];
                for k in 0..count {
                    v.push(Op::Const { dst: cx.t(3), value: Const::text(&name(start + k as u32)) });
                    v.push(Op::Delete { on: t0, key: cx.t(3), existed: cx.t(4) });
                }
                v.push(Op::Copy { dst: a + 1, src: t0 });
                v
            }
            JsOp::NewArrayLit => vec![Op::New { dst: a, kind: LIST, items: vec![] }],
            JsOp::ArrayAppend => vec![Op::Append { to: a, items: Args::run(a + 1, 1) }],
            JsOp::ArrayAppendSpread => vec![Op::Extend { to: a, from: a + 1 }],
            JsOp::ArrayHole => vec![Op::Const { dst: t0, value: Const::Hole }, Op::Append { to: a, items: Args::run(t0, 1) }],
            JsOp::GetIter => vec![Op::Iterate { dst: t0, src: a, over: Over::Default }, Op::Copy { dst: a, src: t0 }, Op::Const { dst: a + 1, value: Const::Nil }],
            JsOp::ForInKeys => vec![Op::Const { dst: a + 1, value: Const::text("constructor") }, Op::library(a, I::AllKeys, [a, a + 1])],
            JsOp::ForInStepL(_, keys, cursor) => vec![
                Op::Length { dst: t0, src: keys as usize },
                Op::Compare { dst: t1, op: Compare::Lt, lhs: cursor as usize, rhs: t0 },
                Op::GetIndex { dst: a, on: keys as usize, key: cursor as usize },
                Op::Copy { dst: a + 1, src: t1 },
                Op::Const { dst: t2, value: Const::Num(1.0) },
                Op::Binary { dst: cursor as usize, op: Arith::Add, lhs: cursor as usize, rhs: Operand::Reg(t2), in_place: false },
            ],
            JsOp::IterCloseL(s) => vec![Op::CloseIterator { iterator: s as usize, result: None }],
            JsOp::IterAbortL(s) => vec![Op::CloseIterator { iterator: s as usize, result: None }, Op::Throw { value: a, keeps_frames: false }],
            JsOp::IterRestL(it, _) => vec![Op::New { dst: t0, kind: LIST, items: vec![] }, Op::Extend { to: t0, from: it as usize }, Op::Copy { dst: a, src: t0 }],
            JsOp::GetPrivate(k) => vec![Op::GetField { dst: a, on: a, name: private(k).as_str().into(), called: false }],
            JsOp::SetPrivate(k) => vec![Op::SetField { on: a, name: private(k).as_str().into(), src: a + 1 }, Op::Copy { dst: a, src: a + 1 }],
            JsOp::GetPrivateMethod(k) => vec![Op::GetField { dst: a + 1, on: a, name: private(k).as_str().into(), called: false }],
            JsOp::PrivateIn(k) => vec![Op::Const { dst: t0, value: Const::text(&private(k)) }, Op::Contains { dst: a, item: t0, on: a }],
            JsOp::UpdatePrivate(k, kind) => cx.update(
                kind,
                vec![Op::GetField { dst: t0, on: a, name: private(k).as_str().into(), called: false }],
                vec![Op::SetField { on: a, name: private(k).as_str().into(), src: cx.t(4) }],
                a,
            ),
            JsOp::DefineField(k, _) => vec![Op::SetField { on: a, name: name(k).as_str().into(), src: a + 1 }],
            JsOp::LoadLexicalThis => match self.plan.this_cell(cx.u) {
                Some(b) => cx.read(&Place::Cell(b), a, true)?,
                None => vec![Op::Const { dst: a, value: Const::Nil }],
            },
            JsOp::GetMethodElem => vec![Op::GetIndex { dst: a + 1, on: a, key: a + 1 }],
            JsOp::ToPropKey => vec![Op::library(a + 1, I::ToKey, [a + 1])],
            JsOp::ToPropKeyLocal(_) => vec![Op::library(a, I::ToKey, [a])],
            JsOp::LoadCallee => {
                let creator = self.plan.units[cx.u].parent.ok_or("the module body has no callee")?.0;
                let idx = self.plan.upval_index(cx.u, &Binding::Callee(cx.u, creator)).ok_or("uncaptured callee")?;
                vec![Op::GetCapturedCell { dst: a, index: idx }]
            }
            JsOp::ApplyArgs(slot, _) => {
                vec![Op::Copy { dst: t0, src: a }, Op::Copy { dst: t1, src: a + 2 }, Op::Copy { dst: t2, src: slot as usize }, Op::library(a, I::ApplyWithReceiver, [t0, t0 + 1, t0 + 2])]
            }
            JsOp::ArgsLen(slot, _) => vec![Op::Length { dst: a, src: slot as usize }],
            JsOp::ArgsGet(slot, _) => vec![Op::GetIndex { dst: a, on: slot as usize, key: a }],
            JsOp::MakeRegExp(body, flags) => {
                vec![Op::Const { dst: t0, value: Const::text(&name(body)) }, Op::Const { dst: t1, value: Const::text(&name(flags)) }, Op::library(a, I::RegexCompile, [t0, t0 + 1])]
            }
            JsOp::SwitchLK(..) | JsOp::ArrayCbDone(_) | JsOp::Debugger => vec![],
            JsOp::ArrayCbGuard(_) => vec![Op::Const { dst: a + 2, value: Const::Bool(false) }],
            JsOp::ArrayCbHas => vec![Op::Const { dst: a, value: Const::Bool(false) }],
            JsOp::BlkNew(..) => vec![],
            JsOp::BlkDecl(slot, k, _) => {
                let cell = cx.cell(&Binding::Blk(cx.u, slot, chunk.names[k as usize].clone()))?;
                vec![Op::Const { dst: t0, value: Const::Hole }, Op::NewCell { dst: cell, src: t0 }]
            }
            JsOp::BlkCopy(slot) => {
                let mut v = Vec::new();
                for b in &self.plan.units[cx.u].cells {
                    if let Binding::Blk(_, s, _) = b {
                        if *s == slot {
                            let cell = cx.cell(b)?;
                            v.extend([Op::GetCell { dst: t0, cell, unset: false }, Op::NewCell { dst: cell, src: t0 }]);
                        }
                    }
                }
                v
            }
            JsOp::BlkLoad(slot, k) => {
                let b = Binding::Blk(cx.u, slot, chunk.names[k as usize].clone());
                vec![Op::GetCell { dst: a, cell: cx.cell(&b)?, unset: false }]
            }
            JsOp::BlkStore(slot, k) | JsOp::BlkInit(slot, k) => {
                let b = Binding::Blk(cx.u, slot, chunk.names[k as usize].clone());
                let constant = chunk.ops.iter().any(|o| matches!(*o, JsOp::BlkDecl(s, n, true) if s == slot && n == k));
                if constant && matches!(op, JsOp::BlkStore(..)) {
                    vec![Op::Fail { code: TYPE }]
                } else {
                    vec![Op::SetCell { cell: cx.cell(&b)?, src: a }]
                }
            }
            JsOp::BlkUpdate(slot, k, kind) => {
                let b = Place::Cell(Binding::Blk(cx.u, slot, chunk.names[k as usize].clone()));
                cx.update(kind, cx.read(&b, t0, true)?, cx.write(&b, cx.t(4))?, a)
            }
            JsOp::UpdateCap(k, kind) => {
                let place = self.own_cap(cx, &name(k));
                cx.update(kind, cx.read(&place, t0, true)?, cx.write(&place, cx.t(4))?, a)
            }
            JsOp::UpdateName(k, kind) | JsOp::UpdateNameCached(k, _, kind) => {
                let place = self.plan.resolve(cx.u, &name(k));
                cx.update(kind, cx.read(&place, t0, true)?, cx.write(&place, cx.t(4))?, a)
            }
            JsOp::UpdateElem(kind) => cx.update(
                kind,
                vec![Op::GetIndex { dst: t0, on: a, key: a + 1 }],
                vec![Op::SetIndex { on: a, key: a + 1, src: cx.t(4) }],
                a,
            ),
            JsOp::StoreName(_) | JsOp::StoreNameCached(..) | JsOp::StoreCap(_) | JsOp::StoreCapInit(_) => self.names(cx, chunk, i)?,
            other => return Err(format!("JS operation {other:?}")),
        };
        out.extend(ops);
        Ok(())
    }

    fn extension(&self, cx: &Cx, i: &Insn, out: &mut Unit<'_, JsLang>) -> Result<(), String> {
        let chunk = &*cx.ad.plan.units[cx.u].chunk;
        let (a, b, c) = (i.a(), i.b(), i.c());
        let ops = match i.opcode() {
            ext::ENTER => return self.enter(cx, out),
            ext::ROOT_SYNC => self.root_sync(cx),
            ext::LOAD_LOCAL => {
                let mut v = vec![Op::Copy { dst: a, src: b }];
                v.extend(cx.tdz(a));
                v
            }
            ext::LOOSE_EQ => vec![Op::Compare { dst: a, op: Compare::Eq, lhs: b, rhs: c }],
            ext::LOOSE_NE => vec![Op::Compare { dst: a, op: Compare::Ne, lhs: b, rhs: c }],
            op if (ext::BIT..ext::BIT_END).contains(&op) => vec![Op::Binary {
                dst: a,
                op: Arith::from_id(ARITH_AND + u32::from(op - ext::BIT)).ok_or("an unknown operator")?,
                lhs: b,
                rhs: Operand::Reg(c),
                in_place: false,
            }],
            ext::LOAD_NAME | ext::LOAD_NAME_CALL | ext::STORE_NAME => self.names(cx, chunk, i)?,
            ext::DEBUGGER => vec![],
            ext::TO_KEY => vec![Op::library(a, I::ToKey, [a])],
            ext::TYPEOF => cx.typeof_(a),
            ext::ITER_STEP => match chunk.ops[i.aux as usize] {
                JsOp::IterStepL(it, _) => vec![Op::Next { dst: a, iterator: it as usize, has: a + 1 }],
                _ => return Err("iterator step".into()),
            },
            ext::SUPER_BIND => match chunk.ops[i.aux as usize] {
                JsOp::SuperCall(n) => self.super_bind(cx, n as usize, false)?,
                JsOp::SuperCallSpread(n) => self.super_bind(cx, n as usize, true)?,
                _ => return Err("super call".into()),
            },
            ext::SUPER_NATIVE => match chunk.ops[i.aux as usize] {
                JsOp::SuperCall(n) => self.super_native(cx, n as usize, false)?,
                JsOp::SuperCallSpread(n) => self.super_native(cx, n as usize, true)?,
                _ => return Err("super call".into()),
            },
            ext::GET_CONSTRUCTOR => vec![
                Op::GetField { dst: a, on: a, name: "constructor".into(), called: false },
                Op::BranchNil { test: a, when: false, empty: false, to: cx.end },
                Op::GetGlobal { dst: a, name: "Object".into(), optional: false },
            ],
            ext::DERIVED_RETURN => {
                let mut v = vec![Op::BranchNil { test: cx.a, when: false, empty: false, to: cx.end }];
                v.extend(cx.this_value(cx.a)?);
                v
            }
            ext::OP | ext::OP_SLOTS | ext::OP_EXIT | ext::OP_LEAF => return self.generic(cx, chunk, i, out),
            other => return Err(format!("JS extension opcode {other}")),
        };
        out.extend(ops);
        Ok(())
    }
}

impl import::Source<JsLang> for JsSource {
    fn rules(&self) -> Rules {
        let rules = Rules::new(ZERO_BASED, UTF16, NumberFormat::Shortest);
        let rules = if self.strict { rules } else { rules.with(Rules::IGNORED_WRITES) };
        rules
            .with(Rules::FALSY_ZERO).with(Rules::FALSY_NAN).with(Rules::FALSY_EMPTY_TEXT)
            .with(Rules::SPARSE_LISTS).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS)
            .with(Rules::ADD_TEXT).with(Rules::ADD_FORMATS).with(Rules::TRUE_DIVISION)
            .with(Rules::TEXT_TO_NUMBER).with(Rules::LOOSE_EQUALITY).with(Rules::COERCES_TO_NUMBER)
            .with(Rules::DISTINCT_NULL).with(Rules::ORDERS_BY_TEXT).with(Rules::INSPECTS_VALUES).with(Rules::PARSES_PREFIXES)
            .with(Rules::INDEFINITE_POWER).with(Rules::EMPTY_NAMES)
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

    fn facts(&self, p: &Proto<JsLang>) -> Facts {
        let mut facts = Facts::default();
        facts.traits.method = true;
        facts.traits.variadic = true;
        if let Ok(u) = self.unit_of(p) {
            let unit = &self.plan.units[u];
            facts.traits.generator = unit.func.is_generator;
            if unit.func.is_async {
                facts.traits.asynchronous = true;
                facts.traits.promise = !unit.func.is_generator;
            }
            facts.kept = unit.cells.len();
        }
        facts
    }

    fn instruction(&self, p: &Proto<JsLang>, pc: usize, i: &Insn, out: &mut Unit<'_, JsLang>) -> Result<bool, String> {
        let cx = self.cx(p, pc, i, out)?;
        if i.is_ext() {
            self.extension(&cx, i, out)?;
            return Ok(true);
        }
        let (a, b, c) = (i.a(), i.b(), i.c());
        match i.op() {
            // The receiver is below the callee.
            Some(V::Call) => {
                let args = out.args(a + 1, b)?;
                let results = out.results(a, c);
                out.emit(Op::Call { callee: a, receiver: Some(a - 1), args, results });
            }
            // A value above its own object is the callee of a method call.
            Some(V::GetField) if b + 1 == a => match self.constant(&p.consts[i.k()]) {
                Some(name) => out.emit(Op::GetField { dst: a, on: b, name, called: true }),
                None => return Ok(false),
            },
            Some(V::Eq) => out.emit(Op::Compare { dst: a, op: Compare::Strict, lhs: b, rhs: c }),
            Some(V::Ne) => out.extend([Op::Compare { dst: a, op: Compare::Strict, lhs: b, rhs: c }, Op::Truth { dst: a, src: a, negate: true }]),
            Some(op @ (V::JumpIfEq | V::JumpIfNe)) => {
                let target = i.target(pc).ok_or("compare and jump without a target")?;
                let negated = i.aux & CMP_NEGATE != 0;
                let t = cx.t(0);
                out.emit(Op::Compare { dst: t, op: Compare::Strict, lhs: a, rhs: (i.aux & 0xff) as usize });
                out.emit(Op::Branch { test: t, when: if op == V::JumpIfEq { !negated } else { negated }, to: target });
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn cleanup(&self, p: &Proto<JsLang>, pc: usize) -> bool {
        let Ok(u) = self.unit_of(p) else { return true };
        let chunk = &self.plan.units[u].chunk;
        let Some(target) = (0..chunk.ops.len()).find_map(|j| match chunk.ops[j] {
            JsOp::PushHandler(t) if p.data.pc_map[j] as usize == pc => Some(t),
            _ => None,
        }) else {
            return true;
        };
        match chunk.ops.get(target as usize) {
            Some(JsOp::IterAbortL(_)) => true,
            Some(JsOp::StoreLocal(s)) => &*chunk.slot_names[*s as usize] == "%fin_val%",
            _ => false,
        }
    }

    fn function(&self, key: u64) -> Result<Rc<Proto<JsLang>>, String> {
        self.protos.get(key as usize).cloned().ok_or_else(|| format!("unresolved function {key:#x}"))
    }

    fn library(&self) -> Library {
        Library {
            globals: library::globals(),
            methods: library::methods().into_iter().map(|(k, n, i)| (k, n.to_string(), i)).collect(),
            properties: library::properties().into_iter().map(|(k, n, i)| (k, n.to_string(), i)).collect(),
            hooks: owned_names(library::hooks()),
            kinds: owned_names(library::kind_names()),
            errors: owned_names(vec![
                (MISSING, "ReferenceError"), (TYPE, "TypeError"), (BOUNDS, "RangeError"), (abi::MALFORMED, "SyntaxError"),
                (abi::NOT_CALLABLE, "TypeError"), (abi::NOT_ITERABLE, "TypeError"), (abi::STACK_LIMIT, "RangeError"),
                (abi::DOMAIN, "RangeError"),
            ]),
            messages: owned_names(library::messages()),
            ..Library::default()
        }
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
    let source = JsSource { plan, protos, strict: strict_module };
    compiler.add_program(import::module(&source, &roots, &[])?)
}
