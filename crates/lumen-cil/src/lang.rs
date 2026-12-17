//! `Lang` for CIL: the runtime as the shared dispatch loop's language.
//!
//! Values are typed (`value.rs`), so the number hooks only claim what the loop may compute with
//! core ops: `float64` (`num`) and `int64` (`int`, `HAS_INT`). Everything else, `int32`,
//! `native int`, `float32`, unsigned and checked forms, goes through the typed extension ops
//! (`extops`), which `ext_fast` runs on the registers directly.
//!
//! The shared JIT compiles hot methods: `R8` is its number tag, `I8` its integer tag and `I4`
//! its 32-bit integer tag (`JIT_I32`); `crate::jit` holds the spec and the extension-op lowering.

use std::cell::Cell;

#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{EqSpec, ExtJit, JitSpec};
use lumen_vm::bytecode::{
    ArithOp, CallOther, Callee, Closure, CmpOp, ExtCtx, ExtFlow, Insn, Lang, NativeCall, NativeRet, Operand, Proto, Site, Storage, VmError,
};
use lumen_vm::exec::IcSlot;

use crate::arith::{self, ArithError};
use crate::extops::{self, AOp, Cond};
use crate::heap::{alloc, payload, MethodFn, ObjData, NO_TYPE};
use crate::objects::{self, field_parts};
use crate::valuetypes::address;
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::translate::CilProto;
use crate::types::{FieldId, InitState, MethodId, Store, TypeId};
use crate::value::{Value, W};

type R<T> = Result<T, Value>;

/// Core bytecode IC slot. Virtual lookups share the type system's dispatch cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ic(pub u64);

impl IcSlot for Ic {
    const EMPTY: Ic = Ic(0);
}

impl Runtime {
    fn set_th(&mut self, th: &mut VmThread) {
        self.th = th as *mut VmThread;
    }

    pub(crate) fn arith_err(&mut self, e: ArithError) -> Value {
        self.exc(match e {
            ArithError::DivideByZero => RtExc::DivideByZero,
            ArithError::Overflow => RtExc::Overflow,
            ArithError::NonFinite => RtExc::Other {
                type_name: "System.ArithmeticException".into(),
                message: "Overflow or underflow in the arithmetic operation.".into(),
            },
            ArithError::Invalid => RtExc::InvalidProgram("operands of an operation have invalid types".into()),
        })
    }

    fn bad(&mut self, what: &str) -> Value {
        self.exc(RtExc::InvalidProgram(what.into()))
    }
}

fn aop_of(op: ArithOp) -> AOp {
    match op {
        ArithOp::Add => AOp::Add,
        ArithOp::Sub => AOp::Sub,
        ArithOp::Mul => AOp::Mul,
        ArithOp::Div | ArithOp::IDiv => AOp::Div,
        ArithOp::Mod => AOp::Rem,
        ArithOp::Pow => AOp::Add,
    }
}

fn cond_of(op: CmpOp) -> Cond {
    match op {
        CmpOp::Eq => Cond::Eq,
        CmpOp::Ne => Cond::Ne,
        CmpOp::Lt => Cond::Lt,
        CmpOp::Le => Cond::Le,
        CmpOp::Gt => Cond::Gt,
        CmpOp::Ge => Cond::Ge,
    }
}

impl Lang for Runtime {
    type Value = Value;
    type Ic = Ic;
    type ProtoData = CilProto;

    const HAS_INT: bool = true;
    const TYPED_ARITH: bool = true;

    #[inline(always)]
    fn int32(v: &Value) -> Option<i32> {
        v.as_i4()
    }

    #[inline(always)]
    fn from_int32(n: i32) -> Value {
        Value::i4(n)
    }

    #[inline(always)]
    fn float32(v: &Value) -> Option<f32> {
        if let Value::R4(W(n)) = v { Some(*n) } else { None }
    }

    #[inline(always)]
    fn from_float32(n: f32) -> Value {
        Value::r4(n)
    }

    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = Some(crate::jit::SPEC);
    #[cfg(feature = "jit")]
    const JIT_EQ: Option<EqSpec> = Some(crate::jit::EQ);
    #[cfg(feature = "jit")]
    const JIT_I32: Option<u8> = Some(crate::value::T_I4);
    #[cfg(feature = "jit")]
    const JIT_F32: Option<u8> = Some(crate::value::T_R4);
    #[cfg(feature = "jit")]
    const JIT_FACTS: bool = true;
    #[cfg(feature = "jit")]
    const JIT_TAIL_CALLS: bool = true;

    fn jit_plain(&self, i: &Insn) -> bool {
        crate::translate::facts::plain(self, i)
    }

    #[cfg(feature = "jit")]
    fn jit_outside_writes(&self, p: &Proto<Self>) -> Vec<u8> {
        p.data.eh.regions.iter().flat_map(|r| r.clauses.iter().map(|c| c.cont_reg).chain([r.stack_reg])).collect()
    }
    #[cfg(feature = "jit")]
    const JIT_RESOLVE: Option<unsafe extern "C" fn(*const u8) -> *const u8> = Some(crate::jit::resolve_direct);

    fn jit_memory(i: &Insn) -> Option<lumen_vm::bytecode::MemoryOp> {
        crate::translate::facts::memory(i)
    }

    #[cfg(feature = "jit")]
    fn jit_slot(&self, i: &Insn) -> Option<lumen_vm::bytecode::jit::FixedSlot> {
        crate::jit::slot(self, i)
    }

    #[cfg(feature = "jit")]
    fn jit_pin_operand(i: &Insn) -> Option<u8> {
        (i.opcode() == crate::extops::XFER && i.b() == 1).then_some(i.a() as u8)
    }

    fn tail_return(&mut self, p: &Proto<Self>, owner: &Value) {
        let pins = objects::tail_pins(owner);
        if !pins.is_null() && self.sig_transfers(p.data.method) {
            self.transfer_pin(&pins);
        }
    }

    #[cfg(feature = "jit")]
    fn jit_transfer_pin(&mut self, owner: &Value) {
        self.transfer_pin(owner);
    }

    #[cfg(feature = "jit")]
    fn jit_adopt_dst(i: &Insn) -> Option<u8> {
        (i.opcode() == crate::extops::ADOPT).then_some(i.a() as u8)
    }

    #[cfg(feature = "jit")]
    fn jit_can_adopt_pin(&self, owner: &Value) -> bool {
        matches!(owner, Value::Obj(_)) && !self.has_pending_pins()
    }

    #[cfg(feature = "llvm")]
    fn llvm_calls(&mut self, p: &Proto<Self>) -> lumen_vm::bytecode::jit::llvm::KernelCalls {
        crate::llvm::calls(self, p)
    }

    #[cfg(feature = "llvm")]
    fn llvm_can_call(&self, callee: &Value, expected: &Value) -> bool {
        !self.debug.attached() && matches!((callee, expected), (Value::Func(a), Value::Func(b))
            if lumen_vm::heap::Gc::as_ptr(a) == lumen_vm::heap::Gc::as_ptr(b))
    }

    #[cfg(feature = "llvm")]
    fn llvm_value_buffer(&mut self, bytes: usize) -> usize {
        self.vt.result_buffer(bytes)
    }

    #[cfg(feature = "jit")]
    fn jit_scalar(i: &Insn) -> Option<lumen_vm::bytecode::jit::ScalarOp> {
        crate::jit::scalar(i)
    }

    #[cfg(feature = "jit")]
    fn jit_ext(i: &Insn) -> ExtJit {
        crate::jit::lower(i)
    }

    #[cfg(feature = "jit")]
    fn jit_ext_fast(i: &Insn) -> bool {
        // A folded generic lookup has a JIT-specific leaf.
        i.opcode() != crate::generics::GLOOKUP
    }

    #[cfg(feature = "jit")]
    fn jit_ext_reads(_p: &Proto<Self>, i: &Insn) -> Option<[(u8, u8); 2]> {
        crate::translate::facts::reads(i)
    }

    #[inline(always)]
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::R8(f) => Some(*f),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_num(n: f64) -> Value {
        Value::R8(n)
    }
    #[inline(always)]
    fn int(v: &Value) -> Option<i64> {
        match v {
            Value::I8(i) => Some(*i),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_int(i: i64) -> Value {
        Value::I8(i)
    }
    #[inline(always)]
    fn from_bool(b: bool) -> Value {
        Value::bool(b)
    }
    #[inline(always)]
    fn trivial(v: &Value) -> bool {
        v.tag() <= crate::value::T_BOOL
    }
    #[inline(always)]
    fn is_nil(v: &Value) -> bool {
        matches!(v, Value::Null)
    }

    #[inline(always)]
    fn arith_num(op: ArithOp, a: f64, b: f64) -> Option<f64> {
        match op {
            ArithOp::Add => Some(a + b),
            ArithOp::Sub => Some(a - b),
            ArithOp::Mul => Some(a * b),
            ArithOp::Div => Some(a / b),
            ArithOp::Mod => Some(lumen_common::float::fmod(a, b)),
            _ => None,
        }
    }

    #[inline(always)]
    fn arith_int(op: ArithOp, a: i64, b: i64) -> Option<Value> {
        match op {
            ArithOp::Add => Some(Value::I8(a.wrapping_add(b))),
            ArithOp::Sub => Some(Value::I8(a.wrapping_sub(b))),
            ArithOp::Mul => Some(Value::I8(a.wrapping_mul(b))),
            // A zero divisor and `MIN / -1` take the slow path, which throws.
            ArithOp::Div => a.checked_div(b).map(Value::I8),
            ArithOp::Mod => a.checked_rem(b).map(Value::I8),
            _ => None,
        }
    }

    fn arith_slow(&mut self, _th: &mut VmThread, op: ArithOp, a: Value, b: Value) -> R<Value> {
        if op == ArithOp::Pow {
            return Err(self.bad("no such operation"));
        }
        arith::binary(aop_of(op), &a, &b).map_err(|e| self.arith_err(e))
    }

    fn neg_slow(&mut self, _th: &mut VmThread, a: Value) -> R<Value> {
        arith::unary(AOp::Neg, &a).map_err(|e| self.arith_err(e))
    }

    #[inline]
    fn compare_fast(op: CmpOp, a: &Value, b: &Value) -> Option<bool> {
        if let (Value::I4(W(x)), Value::I4(W(y))) = (a, b) {
            return Some(match op {
                CmpOp::Eq => x == y,
                CmpOp::Ne => x != y,
                CmpOp::Lt => x < y,
                CmpOp::Le => x <= y,
                CmpOp::Gt => x > y,
                CmpOp::Ge => x >= y,
            });
        }
        arith::compare(cond_of(op), a, b).ok()
    }

    fn compare_slow(&mut self, _th: &mut VmThread, op: CmpOp, a: Value, b: Value) -> R<Value> {
        arith::compare(cond_of(op), &a, &b).map(Value::bool).map_err(|e| self.arith_err(e))
    }

    #[inline]
    fn truthy(v: &Value) -> Option<bool> {
        Some(match v {
            Value::Null => false,
            Value::I4(W(x)) => *x != 0,
            Value::I8(x) | Value::NInt(x) => *x != 0,
            Value::Ptr(p) => *p != 0,
            Value::Bool(b) => *b,
            _ => true,
        })
    }

    fn len_slow(&mut self, _th: &mut VmThread, _v: Value) -> R<Value> {
        Err(self.bad("length of a non-array"))
    }

    fn concat(&mut self, _th: &mut VmThread, _first: usize, _n: usize) -> R<Value> {
        Err(self.bad("concatenation is not an IL operation"))
    }

    fn get_index_slow(&mut self, _th: &mut VmThread, _obj: Value, _key: Value) -> R<Value> {
        Err(self.bad("indexed access is not an IL operation"))
    }

    fn set_index_slow(&mut self, _th: &mut VmThread, _obj: Value, _key: Value, _val: Value) -> R<()> {
        Err(self.bad("indexed access is not an IL operation"))
    }

    fn get_field_slow(&mut self, _th: &mut VmThread, _obj: Value, _name: &Value, _ic: &Cell<Ic>) -> R<Value> {
        Err(self.bad("named field access is not an IL operation"))
    }

    fn set_field_slow(&mut self, _th: &mut VmThread, _obj: Value, _name: &Value, _val: Value, _ic: &Cell<Ic>) -> R<()> {
        Err(self.bad("named field access is not an IL operation"))
    }

    fn get_global_slow(&mut self, _th: &mut VmThread, _name: &Value, _ic: &Cell<Ic>) -> R<Value> {
        Err(self.bad("globals do not exist in IL"))
    }

    fn set_global_slow(&mut self, _th: &mut VmThread, _name: &Value, _val: Value, _ic: &Cell<Ic>) -> R<()> {
        Err(self.bad("globals do not exist in IL"))
    }

    fn new_cell(&mut self, v: Value) -> Value {
        Value::Cell(alloc(NO_TYPE, ObjData::Cell(v)))
    }

    fn cell_get(cell: &Value) -> Value {
        match cell {
            // SAFETY: cells are borrowed mutably only by `cell_set`.
            Value::Cell(g) => match unsafe { payload(g).data() } {
                ObjData::Cell(v) => v.clone(),
                _ => Value::Null,
            },
            _ => Value::Null,
        }
    }

    fn cell_set(cell: &Value, v: Value) {
        if let Value::Cell(g) = cell {
            if let ObjData::Cell(x) = g.borrow_mut().data_mut() {
                *x = v;
            }
        }
    }

    fn new_closure(&mut self, c: Closure<Self>) -> Value {
        let method = c.proto.data.method;
        let g = alloc(NO_TYPE, ObjData::Method(MethodFn::new(method, false)));
        // SAFETY: nothing else has seen the object yet.
        if let ObjData::Method(m) = unsafe { payload(&g).data() } {
            m.set_closure(c);
        }
        Value::Func(g)
    }

    #[inline(always)]
    fn callee(v: &Value) -> Callee<'_, Self> {
        if let Value::Func(g) = v {
            // SAFETY: a function object never changes kind; `v` keeps it alive.
            match unsafe { payload(g).data() } {
                ObjData::Method(m) => match m.closure() {
                    Some(c) => Callee::Closure(c),
                    None => Callee::Other,
                },
                ObjData::Native(_) => Callee::Native,
                _ => Callee::Other,
            }
        } else {
            Callee::Other
        }
    }

    fn call_native(&mut self, th: &mut VmThread, call: NativeCall) -> R<NativeRet> {
        self.set_th(th);
        let Value::Func(g) = th.slot(call.func).clone() else { unreachable!("call_native on a non-function") };
        // SAFETY: native function objects are immutable.
        let f = match unsafe { payload(&g).data() } {
            ObjData::Native(n) => {
                self.native_name = &*n.name as *const str;
                crate::crash::note_native(&n.name);
                if self.trace_natives {
                    eprintln!("native {}", n.name);
                }
                n.f
            }
            _ => unreachable!("call_native on a bytecode function"),
        };
        // A callback can move the stack: the native gets its arguments elsewhere.
        let v = match th.args(&call) {
            [] => f(self, &[]),
            [a] => f(self, &[a.clone()]),
            [a, b] => f(self, &[a.clone(), b.clone()]),
            [a, b, c] => f(self, &[a.clone(), b.clone(), c.clone()]),
            [a, b, c, d] => f(self, &[a.clone(), b.clone(), c.clone(), d.clone()]),
            args => f(self, &args.to_vec()),
        }?;
        th.push(v);
        if self.managed_thread_parked(th) {
            // The scheduler returns this same result after a pause,
            // or supplies the wait's actual status when it resolves.
            return Ok(NativeRet::Yield(1));
        }
        Ok(NativeRet::Return(1))
    }

    fn call_other(&mut self, th: &mut VmThread, call: NativeCall) -> R<CallOther> {
        self.set_th(th);
        let f = th.slot(call.func).clone();
        if let Value::Func(g) = &f {
            // SAFETY: as above.
            if let ObjData::Method(m) = unsafe { payload(g).data() } {
                if let Some(t) = self.method_initializer(m.method) {
                    if self.needs_class_pause(th, t) {
                        // Keep the entire argument window alive, including
                        // any receiver inserted by delegate dispatch.
                        let gate = self.class_call_gate(m.method, t, f.clone(), call.nargs)?;
                        th.set_callee(&call, gate);
                        return Ok(CallOther::Retry { nargs: call.nargs });
                    }
                }
                let closure = if !m.body && self.ts.method(m.method).impl_flags & 0x20 != 0 {
                    self.synchronized_closure(th, m.method)?
                } else {
                    self.build_closure(th, m.method, m.body)?
                };
                if self.method_initializer(m.method).is_some() {
                    // This call is reentrant. A shared closure would bypass
                    // the guard on other threads and after a .cctor failure.
                    th.set_callee(&call, self.new_closure(closure));
                } else {
                    m.set_closure(closure);
                }
                return Ok(CallOther::Retry { nargs: call.nargs });
            }
        }
        if let Value::Obj(g) = &f {
            return crate::delegates::invoke(self, th, call, g.clone());
        }
        if f.is_null() {
            return Err(self.exc(RtExc::NullReference));
        }
        Err(self.vm_error(VmError::NotCallable(&f)))
    }

    const EXT_FAST: bool = true;

    fn ext_len(op: u8, _word: u32) -> usize {
        extops::len(op)
    }

    #[inline(always)]
    unsafe fn ext_fast_state(&mut self, key: usize, i: &Insn, regs: *mut Value) -> bool {
        match i.opcode() {
            extops::FRAME | extops::FRAME_END | extops::RETV => self.fast_frame(key, i, regs),
            _ => false,
        }
    }

    #[inline(always)]
    unsafe fn ext_fast_for(&self, i: &Insn, regs: *mut Value, consts: *const Value) -> bool {
        let value = match i.opcode() {
            extops::LDVIRT => {
                let Some(obj) = objects::obj_of(&*regs.add(i.b())) else { return false };
                // Leave null checks, first resolution and boxed receiver rewriting to
                // the normal path. Only publish the callee after all guards succeed.
                let Some((target, false)) = self.ts.cached_virtual(obj.type_id(), MethodId(i.aux)) else { return false };
                let Some(f) = self.cached_method(target) else { return false };
                f.clone()
            }
            extops::LDSTR => {
                let Some(v) = self.cached_literal(i.aux) else { return false };
                v.clone()
            }
            extops::LDSFLD | extops::STSFLD => {
                let field = self.ts.field(FieldId(i.aux));
                let ty = self.ts.ty(field.owner);
                // Running or failed initializers need normal class-init semantics.
                // Taking a field's address can promote it to a Cell at any time.
                if !matches!(ty.init.get(), InitState::Done) {
                    return false;
                }
                let slot = field.slot as usize;
                if i.opcode() == extops::STSFLD {
                    let mut fields = ty.statics.borrow_mut();
                    if matches!(fields[slot], Value::Cell(_)) {
                        return false;
                    }
                    fields[slot] = (*regs.add(i.a())).clone();
                    return true;
                }
                let fields = ty.statics.borrow();
                if matches!(fields[slot], Value::Cell(_)) {
                    return false;
                }
                fields[slot].clone()
            }
            _ => return Self::ext_fast(i, regs, consts),
        };
        *regs.add(i.a()) = value;
        true
    }

    #[inline(always)]
    unsafe fn ext_fast(i: &Insn, regs: *mut Value, _consts: *const Value) -> bool {
        let r = |k: usize| &*regs.add(k);
        let v = match i.opcode() {
            extops::ENDFINALLY if i.c() != 0 => return matches!(r(i.a()), Value::I4(_)),
            extops::ARITH => {
                let Some(op) = AOp::from_u32(i.aux) else { return false };
                match arith::arith(op, i.aux, r(i.b()), r(i.c())) {
                    Ok(v) => v,
                    Err(_) => return false,
                }
            }
            extops::CONV => match arith::convert(i.aux, r(i.b())) {
                Ok(v) => v,
                Err(_) => return false,
            },
            extops::CMP => {
                let Some(c) = Cond::from_u32(i.aux) else { return false };
                if let (Value::I4(W(x)), Value::I4(W(y))) = (r(i.b()), r(i.c())) {
                    Value::bool(arith::compare_i4(c, *x, *y))
                } else {
                    match arith::compare(c, r(i.b()), r(i.c())) {
                        Ok(b) => Value::bool(b),
                        Err(_) => return false,
                    }
                }
            }
            extops::ISTYPE => Value::bool(objects::obj_of(r(i.b())).is_some_and(|o| o.type_id() == TypeId(i.aux))),
            // The common value-type operations cannot re-enter the VM. Leave null
            // checks, exceptional cases and atomic updates to exec_value_op.
            extops::COPY | extops::TAKE | extops::ZERO if i.c() != 0 && i.aux & (extops::BLOCK | extops::ELEMS) == 0 => {
                let Some(dst) = address(r(i.a())).filter(|&p| p != 0) else { return false };
                if i.opcode() == extops::ZERO {
                    crate::corelib::mem::fill(dst, 0, i.c());
                } else {
                    let Some(src) = address(r(i.b())).filter(|&p| p != 0) else { return false };
                    crate::corelib::mem::copy(dst, src, i.c());
                }
                return true;
            }
            extops::LEA => match r(i.b()) {
                Value::Ptr(p) => Value::Ptr(*p + i.aux as usize),
                _ => return false,
            },
            extops::LDIND => {
                let st = Store::from_u8(i.aux as u8);
                if i.aux & (extops::ATOMIC_XCHG | extops::ATOMIC_ADD | extops::ATOMIC_CAS) != 0 || st == Store::Struct {
                    return false;
                }
                match address(r(i.b())) {
                    Some(p) if p != 0 => objects::load(p as *const u8, st),
                    _ => return false,
                }
            }
            extops::STIND => {
                match address(r(i.a())) {
                    Some(p) if p != 0 => objects::store(p as *mut u8, Store::from_u8(i.aux as u8), r(i.b())),
                    _ => return false,
                }
                return true;
            }
            extops::ADDR => {
                let (off, _, from_ptr) = field_parts(i.aux);
                match r(i.b()) {
                    Value::Obj(g) if !from_ptr => {
                        let o = payload(g);
                        if !o.is_managed() {
                            return false;
                        }
                        Value::Ptr(o.at(off) as usize)
                    }
                    v => match address(v) {
                        Some(p) if p != 0 => Value::Ptr(p + off),
                        _ => return false,
                    },
                }
            }
            extops::LDELEMA => {
                let (Value::Obj(g), Some(idx)) = (r(i.b()), r(i.c()).as_integer()) else { return false };
                let o = payload(g);
                if !o.is_managed() || idx < 0 || idx >= o.len() as i64 {
                    return false;
                }
                Value::Ptr(o.body() as usize + idx as usize * o.method_table().component_size())
            }
            extops::LDFLD => {
                let (off, st, from_ptr) = objects::field_parts(i.aux);
                match r(i.b()) {
                    Value::Obj(g) if !from_ptr => {
                        let o = payload(g);
                        if !o.is_managed() || st == Store::Struct {
                            return false;
                        }
                        objects::load(o.at(off), st)
                    }
                    Value::Ptr(p) if from_ptr && *p != 0 && st != Store::Struct => objects::load((*p + off) as *const u8, st),
                    _ => return false,
                }
            }
            extops::STFLD => {
                let (off, st, from_ptr) = objects::field_parts(i.aux);
                if st == Store::Struct {
                    return false;
                }
                match r(i.a()) {
                    Value::Obj(g) if !from_ptr => {
                        let o = payload(g);
                        if !o.is_managed() {
                            return false;
                        }
                        objects::store(o.at(off), st, r(i.b()));
                    }
                    Value::Ptr(p) if from_ptr && *p != 0 => objects::store((*p + off) as *mut u8, st, r(i.b())),
                    _ => return false,
                }
                return true;
            }
            extops::NULLCHK => return !matches!(r(i.a()), Value::Null | Value::Ptr(0)),
            extops::LDLEN => match r(i.b()) {
                Value::Obj(g) if payload(g).is_managed() => Value::NInt(payload(g).len() as i64),
                _ => return false,
            },
            extops::LDELEM => {
                let st = Store::from_u8(i.aux as u8);
                let (Value::Obj(g), Some(idx)) = (r(i.b()), r(i.c()).as_integer()) else { return false };
                let o = payload(g);
                if !o.is_managed() || st == Store::Struct || idx < 0 || idx >= o.len() as i64 {
                    return false;
                }
                objects::load_elem(o, st, idx as usize)
            }
            extops::STELEM => {
                let st = Store::from_u8(i.aux as u8);
                let (Value::Obj(g), Some(idx)) = (r(i.a()), r(i.b()).as_integer()) else { return false };
                let o = payload(g);
                if !o.is_managed() || st == Store::Struct || idx < 0 || idx >= o.len() as i64 {
                    return false;
                }
                let v = r(i.c());
                if i.aux & extops::ELEM_CHECKED != 0 && !v.is_null() {
                    return false;
                }
                objects::store(o.body().add(idx as usize * st.size()), st, v);
                return true;
            }
            _ => return false,
        };
        let slot = regs.add(i.a());
        if Self::trivial(&*slot) {
            slot.write(v);
        } else {
            *slot = v;
        }
        true
    }

    fn ext(&mut self, th: &mut VmThread, cx: ExtCtx<'_, Self>) -> R<ExtFlow<Value>> {
        self.set_th(th);
        let i = cx.insn;
        let base = cx.base;
        let (a, b, c) = (base + i.a(), base + i.b(), base + i.c());
        match i.opcode() {
            extops::ARITH => {
                let op = AOp::from_u32(i.aux).ok_or_else(|| self.bad("unknown arithmetic operation"))?;
                let v = arith::arith(op, i.aux, th.slot(b), th.slot(c)).map_err(|e| self.arith_err(e))?;
                th.set_slot(a, v);
            }
            extops::CONV => {
                let v = arith::convert(i.aux, th.slot(b)).map_err(|e| self.arith_err(e))?;
                th.set_slot(a, v);
            }
            extops::CMP => {
                let cond = Cond::from_u32(i.aux).ok_or_else(|| self.bad("unknown comparison"))?;
                let r = arith::compare(cond, th.slot(b), th.slot(c)).map_err(|e| self.arith_err(e))?;
                th.set_slot(a, Value::bool(r));
            }
            extops::ISTYPE => {
                let is = objects::obj_of(th.slot(b)).is_some_and(|o| o.type_id() == TypeId(i.aux));
                th.set_slot(a, Value::bool(is));
            }
            extops::LDSTR => th.set_slot(a, self.load_literal(i.aux)?),
            extops::LDSFLD | extops::STSFLD | extops::LDSFLDA => {
                let f = FieldId(i.aux);
                if !self.static_ready(th, f)? {
                    return Ok(ExtFlow::Jump(cx.pc));
                }
                match i.opcode() {
                    extops::LDSFLD => th.set_slot(a, self.load_static(f)),
                    extops::STSFLD => self.store_static(f, th.slot(a).clone()),
                    _ => th.set_slot(a, Value::Ptr(self.static_address(f)?)),
                }
            }
            192..=207 => return self.eh_ext(th, cx),
            op if op == extops::ARRAY_REF || (extops::range::OBJECTS.0..=extops::range::OBJECTS.1).contains(&op) => self.ext_op(th, i, base)?,
            extops::XFER | extops::ADOPT | extops::TAIL_PINS => self.pin_op(th, i, base)?,
            extops::LDFTN | extops::LDVIRTFTN | extops::NEWDELEGATE => crate::delegates::ext(self, th, cx)?,
            extops::AWAIT | extops::ASYNC_START => return crate::async_rt::ext(self, th, cx),
            extops::FRAME..=extops::FNPTR | extops::MKREFANY | extops::REFANYVAL | extops::REFANYTYPE | extops::PIN => self.exec_value_op(th, i, base)?,
            op if (extops::range::GENERICS.0..=extops::range::GENERICS.1).contains(&op) => return crate::generics::ext(self, th, cx),
            op => return Err(self.vm_error(VmError::BadOp(op))),
        }
        Ok(ExtFlow::Next)
    }

    const INLINE_CALLS: bool = true;

    fn can_inline(&self, callee: &Proto<Self>) -> bool {
        // NoInlining, Synchronized and NoOptimization ask for a frame of their own.
        let m = callee.data.method;
        self.ts.method(m).impl_flags & (0x08 | 0x20 | 0x40) == 0
            && !callee.data.eh.transparent_adapter
            && callee.data.eh.regions.is_empty()
            && callee.data.lookups.is_empty()
            && !crate::async_rt::is_async(self, m)
    }

    fn ext_operands(i: &Insn) -> Option<[Operand; 3]> {
        extops::operands(i)
    }

    fn fixed_result(&self, p: &Proto<Self>, i: &Insn) -> Option<Value> {
        if i.opcode() == crate::generics::GLOOKUP && p.ctx_key != 0 {
            // A code variant holds the resolved value in place of the lookup index.
            return p.consts.get(i.aux as usize).filter(|v| !matches!(v, Value::Ptr(_))).cloned();
        }
        self.fixed_static(i)
    }

    fn storage(&self, i: &Insn) -> Option<Storage> {
        self.frame_storage(i)
    }

    fn open_part(&self, open: &Insn, a: u8, anchor: u8, at: u32) -> [Insn; 2] {
        self.frame_part(open, a, anchor, at)
    }

    fn grown_block(&mut self, bytes: u32, parts: &[(u32, Insn)]) -> u32 {
        self.grown_frame(bytes, parts)
    }

    fn with_block(&self, i: &Insn, block: u32) -> Insn {
        Insn { aux: block | i.aux & extops::FRAME_TRIM, ..*i }
    }

    fn finds_callee(i: &Insn) -> bool {
        i.opcode() == extops::LDVIRT
    }

    fn receiver_class(v: &Value) -> usize {
        objects::obj_of(v).map_or(usize::MAX, |o| o.type_id().0 as usize + 1)
    }

    fn callee_for(&self, i: &Insn, class: usize) -> Option<(Value, Insn)> {
        let ty = TypeId(u32::try_from(class - 1).ok()?);
        let (target, false) = self.ts.cached_virtual(ty, MethodId(i.aux))? else { return None };
        let test = Insn { word: extops::ISTYPE as u32, aux: ty.0, aux2: 0, len: 2 };
        Some((self.cached_method(target)?.clone(), test))
    }

    fn moved_data(&self, p: &Proto<Self>, map: &[usize]) -> Option<CilProto> {
        let data = &p.data;
        let fixed = self.debug.attached()
            || self.ts.method(data.method).impl_flags & 0x40 != 0
            || !data.lookups.is_empty()
            || crate::async_rt::is_async(self, data.method);
        (!fixed).then(|| CilProto { method: data.method, lookups: Vec::new(), eh: data.eh.moved(map) })
    }

    fn set_better(&mut self, f: &Value, better: Closure<Self>) {
        if let Value::Func(g) = f {
            // SAFETY: a function object never changes kind; `f` keeps it alive.
            if let ObjData::Method(m) = unsafe { payload(g).data() } {
                m.set_better(better);
            }
        }
    }

    fn debug_slot(&mut self) -> Option<&mut lumen_vm::bytecode::debug::DebugSlot<Self>> {
        Some(&mut self.debug)
    }

    fn debug_repr(&mut self, v: &Value) -> String {
        self.debug_text(v)
    }

    fn vm_error(&mut self, e: VmError<'_, Value>) -> Value {
        match e {
            VmError::StackOverflow => self.exc(RtExc::StackOverflow),
            VmError::NotCallable(v) => self.exc(RtExc::InvalidProgram(format!("a value of type {} is not callable", v.kind_name()))),
            VmError::ForLoop(..) => self.exc(RtExc::InvalidProgram("numeric for is not an IL operation".into())),
            VmError::YieldOutside => self.exc(RtExc::InvalidProgram("yield outside a coroutine".into())),
            VmError::BadOp(op) => self.exc(RtExc::InvalidProgram(format!("unknown extension opcode {op}"))),
        }
    }

    fn throw_at(&mut self, exc: &mut Value, at: Site<'_, Self>) {
        self.note_throw(exc, &at);
    }

    fn throw_event(&mut self, th: &VmThread, exc: &Value) -> Option<bool> {
        self.debugger_throw(th, exc)
    }

    fn catchable(exc: &Value) -> bool {
        crate::exceptions::catchable(exc)
    }

    const SAFEPOINTS: bool = true;
    const YIELD_AT_POLL: bool = true;

    fn safepoint(&mut self, th: &mut VmThread) -> R<()> {
        if self.interrupted() || self.eh.worker_failure.is_some() {
            self.set_th(th);
            return self.poll_interrupt();
        }
        self.poll_managed_threads(th)
    }
}
