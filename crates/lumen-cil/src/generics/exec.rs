//! The generics extension ops (range 208..=223) and the runtime side of lookups.

use lumen_vm::bytecode::{ExtCtx, ExtFlow};

use super::resolve::LookupKind;
use crate::extops::range;
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{CallTarget, FieldId, MethodId, MethodTable, TypeId};
use crate::value::Value;

pub const GLOOKUP: u8 = range::GENERICS.0;
pub const GLDSFLD: u8 = range::GENERICS.0 + 1;
pub const GSTSFLD: u8 = range::GENERICS.0 + 2;
pub const GVMTARGET: u8 = range::GENERICS.0 + 3;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Resolved {
    Type(TypeId),
    Method(MethodId),
    Field(FieldId),
}

impl Runtime {
    /// The value of a type handle: the address of its `MethodTable` record.
    pub fn type_handle(&self, t: TypeId) -> Value {
        Value::NInt(&*self.ts.ty(t).mt as *const MethodTable as i64)
    }

    /// The type a handle value (see [`Runtime::type_handle`]) names.
    pub fn type_of_handle(&self, v: &Value) -> Option<TypeId> {
        let Value::NInt(p) = v else { return None };
        if *p == 0 {
            return None;
        }
        // SAFETY: handles are produced by `type_handle` from records that live as long as the
        // type system.
        Some(TypeId(unsafe { (*(*p as *const MethodTable)).type_id }))
    }

    /// The runtime type of an object reference (`None` for null and non-objects).
    pub fn runtime_type_of(&mut self, v: &Value) -> Option<TypeId> {
        match v {
            Value::Obj(g) => {
                // SAFETY: the reference keeps the object alive; the type handle never changes.
                Some(unsafe { crate::heap::payload(g).ty })
            }
            Value::Str(_) => self.ts.well_known("System", "String").ok(),
            _ => None,
        }
    }

    /// The value a code variant folds lookup `idx` of context `ctx` into.
    pub(crate) fn folded_lookup(&mut self, ctx: u32, idx: u32) -> Option<Value> {
        Some(match self.lookup_in(ctx, idx).ok()? {
            Resolved::Type(t) => self.type_handle(t),
            Resolved::Method(m) => self.method_value(m),
            Resolved::Field(f) => Value::NInt(f.0 as i64),
        })
    }

    fn lookup_in(&mut self, ctx: u32, idx: u32) -> Result<Resolved, String> {
        if let Some(&r) = self.ts.generics.resolved.get(&(ctx, idx)) {
            return Ok(r);
        }
        let args = self.ts.generics.ctx(ctx).ok_or("dangling generic context")?;
        let l = *self.ts.generics.lookups.get(idx as usize).ok_or("dangling generic lookup")?;
        let r = match l.kind {
            LookupKind::Type => Resolved::Type(self.ts.resolve_type_token(l.asm, l.token, &args)?),
            LookupKind::Method => match self.ts.resolve_callee_in(l.asm, l.token, &args)? {
                CallTarget::Method(m) => Resolved::Method(m),
                CallTarget::Icall { key, .. } => return Err(format!("internal call {key} is not a generic target")),
            },
            LookupKind::Field => Resolved::Field(self.ts.resolve_field_token(l.asm, l.token, &args)?),
        };
        self.ts.generics.resolved.insert((ctx, idx), r);
        Ok(r)
    }

    fn lookup(&mut self, cx: &ExtCtx<'_, Runtime>, idx: u32) -> Result<Resolved, Value> {
        let ctx = match cx.closure.upvals.first() {
            Some(Value::NInt(c)) => *c as u32,
            _ => return Err(self.exc(RtExc::InvalidProgram("generic lookup outside a generic context".into()))),
        };
        self.lookup_in(ctx, idx).map_err(|e| self.exc(RtExc::InvalidProgram(e)))
    }
}

pub fn ext(rt: &mut Runtime, th: &mut VmThread, cx: ExtCtx<'_, Runtime>) -> Result<ExtFlow<Value>, Value> {
    let i = cx.insn;
    let a = cx.base + i.a();
    match i.opcode() {
        GLOOKUP => {
            let v = match cx.proto.consts[i.aux as usize].clone() {
                Value::Ptr(idx) => match rt.lookup(&cx, idx as u32)? {
                    Resolved::Type(t) => rt.type_handle(t),
                    Resolved::Method(m) => rt.method_value(m),
                    Resolved::Field(_) => return Err(rt.exc(RtExc::InvalidProgram("field lookup read as a value".into()))),
                },
                folded => folded,
            };
            th.set_slot(a, v);
        }
        GLDSFLD | GSTSFLD => {
            let f = match cx.proto.consts[i.aux as usize] {
                Value::Ptr(idx) => match rt.lookup(&cx, idx as u32)? {
                    Resolved::Field(f) => f,
                    _ => return Err(rt.exc(RtExc::InvalidProgram("static access to a non-field lookup".into()))),
                },
                Value::NInt(f) => FieldId(f as u32),
                _ => return Err(rt.exc(RtExc::InvalidProgram("bad static field constant".into()))),
            };
            let (owner, slot) = {
                let fd = rt.ts.field(f);
                (fd.owner, fd.slot as usize)
            };
            rt.ensure_class_init(th, owner)?;
            if i.opcode() == GLDSFLD {
                let v = rt.ts.statics_of(owner).borrow()[slot].clone();
                th.set_slot(a, v);
            } else {
                let v = th.slot(a).clone();
                rt.ts.statics_of(owner).borrow_mut()[slot] = v;
            }
        }
        GVMTARGET => {
            let decl = if i.c() == 0 {
                MethodId(i.aux)
            } else {
                match rt.lookup(&cx, i.aux)? {
                    Resolved::Method(m) => m,
                    _ => return Err(rt.exc(RtExc::InvalidProgram("virtual call through a non-method lookup".into()))),
                }
            };
            let recv = th.slot(cx.base + i.b()).clone();
            let Some(ty) = rt.runtime_type_of(&recv) else { return Err(rt.exc(RtExc::NullReference)) };
            let Some(target) = rt.ts.resolve_implementation(ty, decl) else {
                let name = rt.ts.method_name(decl);
                return Err(rt.exc(RtExc::InvalidProgram(format!("no implementation of {name}"))));
            };
            let f = rt.method_value(target);
            th.set_slot(a, f);
        }
        op => return Err(rt.exc(RtExc::InvalidProgram(format!("unknown generics op {op}")))),
    }
    Ok(ExtFlow::Next)
}
