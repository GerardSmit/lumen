//! The generics extension ops (range 208..=223) and the runtime side of lookups.

use lumen_vm::bytecode::{ExtCtx, ExtFlow};

use super::resolve::LookupKind;
use crate::extops::range;
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{CallTarget, FieldId, MethodId, MethodTable, TokenHandle, TypeId};
use crate::value::Value;

pub const GLOOKUP: u8 = range::GENERICS.0;
pub const GLDSFLD: u8 = range::GENERICS.0 + 1;
pub const GSTSFLD: u8 = range::GENERICS.0 + 2;
pub const GVMTARGET: u8 = range::GENERICS.0 + 3;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Resolved {
    Type(TypeId),
    Handle(TokenHandle),
    Method(MethodId),
    Field(FieldId),
}

impl Runtime {
    /// Load after class initialization. ldsflda can promote a static to an
    /// addressable cell even after a generic lookup has been specialized.
    pub(crate) fn load_static(&mut self, f: FieldId) -> Value {
        let fd = self.ts.field(f);
        let v = self.ts.statics_of(fd.owner).borrow()[fd.slot as usize].clone();
        match &v {
            Value::Cell(_) => Self::load_static_cell(&v),
            _ => v,
        }
    }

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

    /// The value a code variant folds lookup `idx` of context `ctx` into.
    pub(crate) fn folded_lookup(&mut self, ctx: u32, idx: u32) -> Option<Value> {
        Some(match self.lookup_in(ctx, idx).ok()? {
            Resolved::Type(t) => self.type_handle(t),
            Resolved::Handle(h) => self.handle_object(h).ok()?,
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
            LookupKind::TypeObject => Resolved::Handle(TokenHandle::Type(self.ts.resolve_type_token(l.asm, l.token, &args)?)),
            LookupKind::MemberHandle => Resolved::Handle(self.ts.resolve_handle(l.asm, l.token, &args)?),
            LookupKind::Method => match self.ts.resolve_callee_in(l.asm, l.token, &args)? {
                CallTarget::Method(m) => Resolved::Method(m),
                CallTarget::Icall { key, .. } => return Err(format!("internal call {key} is not a generic target")),
                CallTarget::ArrayMethod { .. } => return Err("array methods are not generic targets".into()),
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
                    Resolved::Handle(h) => rt.handle_object(h)?,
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
            if !rt.static_ready(th, f)? {
                return Ok(ExtFlow::Jump(cx.pc));
            }
            if i.opcode() == GLDSFLD {
                th.set_slot(a, rt.load_static(f));
            } else {
                rt.store_static(f, th.slot(a).clone());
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
            let b = cx.base + i.b();
            let recv = th.slot(b).clone();
            let (f, unbox) = rt.virtual_func(&recv, decl)?;
            // As for LDVIRT, the original register roots the box. Only the
            // copy of the receiver in the outgoing argument window changes.
            if unbox {
                if let Some(o) = crate::objects::obj_of(&recv) {
                    th.set_slot(b, Value::Ptr(o.body() as usize));
                }
            }
            th.set_slot(a, f);
        }
        op => return Err(rt.exc(RtExc::InvalidProgram(format!("unknown generics op {op}")))),
    }
    Ok(ExtFlow::Next)
}
