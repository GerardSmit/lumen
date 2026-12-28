//! `impl Lang for Runtime`: Pascal Script on the shared dispatch loop.

use std::cell::Cell;
use std::rc::Rc;

#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{CallSpec, CellSpec, ExtJit, Int64Op, IntWidth, IntDivSpec, IntRound, JitSpec, RcSpec, Truth};
use lumen_vm::bytecode::{
    ArithOp, Callee, Closure, CmpOp, ExtCtx, ExtFlow, Insn, Lang, Moved, NativeCall, NativeRet, Site, VmError,
};
use lumen_vm::bytecode::Proto;
use lumen_vm::exec::IcSlot;
#[cfg(feature = "jit")]
use lumen_vm::heap::GcBox;

use crate::ast::Pos;
use crate::extops::{self as ex, Bits, Conv};
use crate::obj::{alloc, payload, ObjKind, PasFn};
#[cfg(feature = "jit")]
use crate::obj::Obj;
use crate::ops::{self, exc::*, throw, R};
use crate::runtime::{Runtime, VmThread, MAX_DEPTH};
use crate::types::{IntTy, Type};
use crate::value::{PStr, Value};
#[cfg(feature = "jit")]
use crate::value::{T_CELL, T_FUNC};

/// The language data of a prototype.
pub struct PasProto {
    /// The procedure, `""` for the main block.
    pub name: Rc<str>,
    /// `(pc, column)` at each statement, by pc.
    pub cols: Vec<(u32, u32)>,
}

impl PasProto {
    pub fn col_at(&self, pc: usize) -> u32 {
        match self.cols.partition_point(|&(p, _)| p as usize <= pc) {
            0 => 0,
            i => self.cols[i - 1].1,
        }
    }
}

/// Nothing is cached per site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ic;

impl IcSlot for Ic {
    const EMPTY: Ic = Ic;

    fn is_empty(&self) -> bool {
        true
    }
}

const TRIVIAL: u64 = 1 << 0 | 1 << 1 | 1 << 2 | 1 << 3 | 1 << 5 | 1 << 14;

#[cfg(feature = "jit")]
fn kind_offset() -> i32 {
    (GcBox::<Obj>::VALUE_OFFSET + std::mem::offset_of!(Obj, kind)) as i32
}

#[cfg(feature = "jit")]
fn closure_offset() -> i32 {
    #[repr(C)]
    struct Variant {
        tag: u8,
        f: PasFn,
    }
    kind_offset() + (std::mem::offset_of!(Variant, f) + std::mem::offset_of!(PasFn, cl)) as i32
}

#[cfg(feature = "jit")]
fn cell_offset() -> i32 {
    #[repr(C)]
    struct Variant {
        tag: u8,
        v: Value,
    }
    kind_offset() + std::mem::offset_of!(Variant, v) as i32
}

fn mismatch() -> Value {
    throw(TYPE_MISMATCH, "")
}

impl Runtime {
    #[inline]
    fn set_th(&mut self, th: &mut VmThread) {
        self.th = th;
    }

    fn unwrap_ref(&self, v: Value) -> Value {
        match v {
            Value::Cell(_) | Value::Ref(_) => ops::read_ref(self, &v),
            v => v,
        }
    }

    fn class_named(&self, name: &str) -> Option<u32> {
        match self.env.type_named(name).as_deref() {
            Some(Type::Class(c)) => Some(*c),
            _ => None,
        }
    }

    fn is_instance(&self, v: &Value, class: u32) -> bool {
        let Value::Host(g) = v else { return false };
        // SAFETY: host objects are only borrowed mutably by the natives of their class.
        match unsafe { &payload(g).kind } {
            ObjKind::Host(h) => self.env.extends(h.class, class),
            _ => false,
        }
    }

    fn const_text(cx: &ExtCtx<'_, Self>, k: u32) -> String {
        cx.proto.consts.get(k as usize).and_then(ops::text).map(|t| t.into_owned()).unwrap_or_default()
    }
}

/// The integer type a conversion cuts to, when it is to one narrower than 64 bits.
fn int_width(conv: usize) -> Option<IntTy> {
    [IntTy::U8, IntTy::I8, IntTy::U16, IntTy::I16, IntTy::U32, IntTy::I32].into_iter().find(|t| t.conv() as usize == conv)
}

/// The `ExtLeaf` of the instructions with a fast path: 0 when it did the instruction.
///
/// # Safety
/// As `ExtLeaf`: `lang` is the runtime, `proto` the running `Proto<Runtime>`, `regs` its frame's
/// register 0.
#[cfg(feature = "jit")]
unsafe extern "C" fn fast_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let p = &*(proto as *const Proto<Runtime>);
    let word = |k: usize| p.code.get(pc as usize + k).copied().unwrap_or(0);
    let i = Insn { word: word(0), aux: word(1), aux2: 0, len: 2 };
    let (rt, regs) = (&mut *(lang as *mut Runtime), regs as *mut Value);
    if i.opcode() == ex::STGLOB {
        return match rt.globals.get_mut(i.aux as usize) {
            Some(slot) => {
                let old = std::mem::replace(slot, (*regs.add(i.a())).clone());
                drop(old);
                0
            }
            None => 1,
        };
    }
    u32::from(!rt.ext_fast_for(&i, regs, p.consts.as_ptr()))
}

impl Lang for Runtime {
    type Value = Value;
    type Ic = Ic;
    type ProtoData = PasProto;
    type JitView = ();
    type JitLook = ();

    const HAS_INT: bool = true;
    const TYPED_ARITH: bool = true;
    const CONSTANT_FLOAT_DIVISION: bool = true;

    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = Some(JitSpec {
        num_tag: 3,
        nil_tag: 0,
        null_tag: Some(14),
        trivial: TRIVIAL,
        truth: &[Truth::False, Truth::Bool, Truth::Nonzero, Truth::Slow],
        kinds: &const { lumen_vm::bytecode::jit::tag_kinds(crate::value::KINDS) },
        ieee: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul],
        rc: Some(RcSpec { tags: 1 << 4 | 0x3FC0, offset: 0, wide: false, sticky: true, quiet: false }),
        cell: Some(CellSpec { tag: T_CELL, offset: cell_offset, packed: None, kind: None, kind_class: lumen_vm::bytecode::jit::HEAP, class: lumen_vm::bytecode::jit::HEAP, relied: None }),
        call: Some(CallSpec { tag: T_FUNC, kind: Some((kind_offset, 1)), closure: closure_offset }),
        int_tag: Some(2),
        num_ints: false,
        int_div: Some(IntDivSpec { div: ArithOp::Div, round: IntRound::Trunc, checked_rem: false }),
        float_mod: None,
        vector: None,
    });

    #[inline(always)]
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_num(n: f64) -> Value {
        Value::Float(n)
    }
    #[inline(always)]
    fn int(v: &Value) -> Option<i64> {
        match v {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_int(i: i64) -> Value {
        Value::Int(i)
    }
    #[inline(always)]
    fn from_bool(b: bool) -> Value {
        Value::Bool(b)
    }
    #[inline(always)]
    fn trivial(v: &Value) -> bool {
        TRIVIAL >> v.tag() & 1 == 1
    }
    #[inline(always)]
    fn is_nil(v: &Value) -> bool {
        matches!(v, Value::Nil)
    }
    #[inline(always)]
    fn is_null(v: &Value) -> bool {
        matches!(v, Value::Null)
    }
    #[inline(always)]
    fn arith_num(op: ArithOp, a: f64, b: f64) -> Option<f64> {
        match op {
            ArithOp::Add => Some(a + b),
            ArithOp::Sub => Some(a - b),
            ArithOp::Mul => Some(a * b),
            ArithOp::Div if b != 0.0 => Some(a / b),
            ArithOp::Pow => Some(lumen_vm::bytecode::power(a, b)),
            _ => None,
        }
    }

    #[inline(always)]
    fn arith_int(op: ArithOp, a: i64, b: i64) -> Option<Value> {
        match op {
            ArithOp::Add => Some(Value::Int(a.wrapping_add(b))),
            ArithOp::Sub => Some(Value::Int(a.wrapping_sub(b))),
            ArithOp::Mul => Some(Value::Int(a.wrapping_mul(b))),
            ArithOp::Div | ArithOp::IDiv if b != 0 => Some(Value::Int(a.wrapping_div(b))),
            ArithOp::Mod if b != 0 => Some(Value::Int(a.wrapping_rem(b))),
            _ => None,
        }
    }

    fn arith_slow(&mut self, _th: &mut VmThread, op: ArithOp, a: Value, b: Value) -> R<Value> {
        ops::arith(op, &a, &b)
    }

    fn neg_slow(&mut self, _th: &mut VmThread, a: Value) -> R<Value> {
        ops::neg(&a)
    }

    #[inline(always)]
    fn compare_fast(op: CmpOp, a: &Value, b: &Value) -> Option<bool> {
        let (x, y) = match (a, b) {
            (Value::Int(x), Value::Int(y)) => {
                return Some(match op {
                    CmpOp::Eq => x == y,
                    CmpOp::Ne => x != y,
                    CmpOp::Lt => x < y,
                    CmpOp::Le => x <= y,
                    CmpOp::Gt => x > y,
                    CmpOp::Ge => x >= y,
                })
            }
            (Value::Float(x), Value::Float(y)) => (*x, *y),
            (Value::Int(x), Value::Float(y)) => (*x as f64, *y),
            (Value::Float(x), Value::Int(y)) => (*x, *y as f64),
            _ => return None,
        };
        Some(match op {
            CmpOp::Eq => x == y,
            CmpOp::Ne => x != y,
            CmpOp::Lt => x < y,
            CmpOp::Le => x <= y,
            CmpOp::Gt => x > y,
            CmpOp::Ge => x >= y,
        })
    }

    fn compare_slow(&mut self, _th: &mut VmThread, op: CmpOp, a: Value, b: Value) -> R<Value> {
        ops::compare(op, &a, &b).map(Value::Bool)
    }

    #[inline]
    fn kind_of(&self, v: &Value) -> u8 {
        crate::value::KINDS[v.tag() as usize]
    }

    #[inline(always)]
    fn truthy(v: &Value) -> Option<bool> {
        match v {
            Value::Nil => Some(false),
            Value::Bool(b) => Some(*b),
            Value::Int(i) => Some(*i != 0),
            _ => None,
        }
    }

    fn len_slow(&mut self, _th: &mut VmThread, v: Value) -> R<Value> {
        ops::length(&v).map(Value::Int)
    }

    fn concat(&mut self, th: &mut VmThread, first: usize, n: usize) -> R<Value> {
        let mut parts = Vec::with_capacity(n);
        for i in 0..n {
            let v = th.slot(first + i);
            parts.push(match ops::text(v) {
                Some(t) => t,
                None => std::borrow::Cow::Owned(ops::variant_text(v)?),
            });
        }
        let refs: Vec<&str> = parts.iter().map(|p| &**p).collect();
        Ok(Value::Str(PStr::concat_n(&refs)))
    }

    // ---- indexing ---------------------------------------------------------------------------------

    #[inline]
    fn get_index_fast(&mut self, obj: &Value, key: &Value) -> Option<Value> {
        if let (Value::Array(g), Value::Int(i)) = (obj, key) {
            // SAFETY: arrays are only borrowed mutably for a short store.
            if let ObjKind::Array(a) = unsafe { &payload(g).kind } {
                return usize::try_from(*i).ok().and_then(|i| a.get(i)).cloned();
            }
        }
        if let (Value::Ref(_), Value::Int(i)) = (obj, key) {
            if ops::is_globals_container(obj) {
                return usize::try_from(*i).ok().and_then(|i| self.globals.get(i)).cloned();
            }
        }
        None
    }

    fn get_index_slow(&mut self, _th: &mut VmThread, obj: Value, key: Value) -> R<Value> {
        ops::container_get(self, &obj, &key)
    }

    #[inline]
    fn set_index_fast(&mut self, obj: &Value, key: &Value, val: &Value) -> bool {
        if let (Value::Array(g), Value::Int(i)) = (obj, key) {
            let old = match g.try_borrow_mut() {
                Ok(mut b) => match &mut b.kind {
                    ObjKind::Array(a) => match usize::try_from(*i).ok().and_then(|i| a.get_mut(i)) {
                        Some(slot) => std::mem::replace(slot, val.clone()),
                        None => return false,
                    },
                    _ => return false,
                },
                Err(_) => return false,
            };
            drop(old);
            return true;
        }
        if let (Value::Ref(_), Value::Int(i)) = (obj, key) {
            if ops::is_globals_container(obj) {
                if let Some(slot) = usize::try_from(*i).ok().and_then(|i| self.globals.get_mut(i)) {
                    let old = std::mem::replace(slot, val.clone());
                    drop(old);
                    return true;
                }
            }
        }
        false
    }

    fn set_index_slow(&mut self, _th: &mut VmThread, obj: Value, key: Value, val: Value) -> R<()> {
        ops::container_set(self, &obj, &key, val)
    }

    fn get_field_slow(&mut self, _th: &mut VmThread, _obj: Value, _name: &Value, _ic: &Cell<Ic>) -> R<Value> {
        Err(mismatch())
    }

    fn set_field_slow(&mut self, _th: &mut VmThread, obj: Value, name: &Value, val: Value, _ic: &Cell<Ic>) -> R<()> {
        let Some(name) = ops::text(name) else { return Err(mismatch()) };
        ops::set_exception_field(&obj, &name, &val, ex::USER_BASE)
    }

    fn get_global_slow(&mut self, _th: &mut VmThread, _name: &Value, _ic: &Cell<Ic>) -> R<Value> {
        Err(throw(INTERNAL_ERROR, "named globals"))
    }

    fn set_global_slow(&mut self, _th: &mut VmThread, name: &Value, val: Value, _ic: &Cell<Ic>) -> R<()> {
        match ops::text(name).as_deref() {
            Some(ex::EXCEPTION_GLOBAL) => {
                self.current_exc = Some(val);
                Ok(())
            }
            _ => Err(throw(INTERNAL_ERROR, "named globals")),
        }
    }

    // ---- cells and closures -----------------------------------------------------------------------

    fn new_cell(&mut self, v: Value) -> Value {
        ops::new_cell(v)
    }
    fn cell_get(cell: &Value) -> Value {
        ops::cell_get(cell)
    }
    fn cell_set(cell: &Value, v: Value) {
        ops::cell_set(cell, v)
    }
    fn new_closure(&mut self, c: Closure<Self>) -> Value {
        Value::Func(alloc(ObjKind::Closure(PasFn { cl: c })))
    }

    // ---- calls ------------------------------------------------------------------------------------

    #[inline(always)]
    fn callee(v: &Value) -> Callee<'_, Self> {
        if let Value::Func(g) = v {
            // SAFETY: a function object never changes kind; `v` keeps it alive.
            match unsafe { &payload(g).kind } {
                ObjKind::Closure(f) => Callee::Closure(&f.cl),
                ObjKind::Native(_) => Callee::Native,
                _ => Callee::Other,
            }
        } else {
            Callee::Other
        }
    }

    fn call_native(&mut self, th: &mut VmThread, call: NativeCall) -> R<NativeRet> {
        self.set_th(th);
        let Value::Func(g) = th.slot(call.func).clone() else { return Err(throw(INTERNAL_ERROR, "call of a non-function")) };
        // SAFETY: native function objects are immutable.
        let f = match unsafe { &payload(&g).kind } {
            ObjKind::Native(n) => n.f,
            _ => return Err(throw(INTERNAL_ERROR, "call of a bytecode function as a native")),
        };
        let args: Vec<Value> = th.args(&call).to_vec();
        let v = f(self, &args)?;
        th.push(v);
        Ok(NativeRet::Return(1))
    }

    const NATIVE_LEAVES: bool = true;

    #[inline]
    fn native_leaf(&mut self, _: (&Proto<Self>, usize), f: &Value, _: Option<&Value>, args: &[Value]) -> Option<R<Value>> {
        let Value::Func(g) = f else { return None };
        // SAFETY: native function objects are immutable.
        let ObjKind::Native(n) = (unsafe { &payload(g).kind }) else { return None };
        n.leaf.then(|| (n.f)(self, args))
    }

    const RAW_ENTRIES: bool = true;

    #[cfg(feature = "jit")]
    fn raw_entry(&self, f: &Value) -> Option<lumen_bind::RawEntry> {
        let Value::Func(g) = f else { return None };
        // SAFETY: as in `callee`.
        let ObjKind::Native(n) = (unsafe { &payload(g).kind }) else { return None };
        n.desc.raw
    }

    #[cfg(feature = "jit")]
    fn raw_error(&mut self, th: &mut VmThread, _: NativeCall, error: lumen_bind::NativeError) -> Value {
        self.set_th(th);
        <crate::bind::Pas as lumen_bind::Host>::error(self, error)
    }

    #[cfg(feature = "jit")]
    fn raw_wide(&mut self, th: &mut VmThread, _: NativeCall, n: i128) -> R<Value> {
        self.set_th(th);
        <crate::bind::Pas as lumen_bind::Host>::from_int(self, n)
    }

    // ---- extension ops ----------------------------------------------------------------------------

    fn ext_len(op: u8, _word: u32) -> usize {
        if ex::has_aux(op) {
            2
        } else {
            1
        }
    }

    const EXT_FAST: bool = true;

    #[inline(always)]
    unsafe fn ext_fast_for(&self, insn: &Insn, regs: *mut Value, _consts: *const Value) -> bool {
        match insn.opcode() {
            ex::LDGLOB => {
                if let Some(v) = self.globals.get(insn.aux as usize) {
                    *regs.add(insn.a()) = v.clone();
                    return true;
                }
            }
            ex::CONV => {
                if let (Value::Int(n), Some(t)) = (&*regs.add(insn.b()), int_width(insn.c())) {
                    let v = Value::Int(t.wrap(*n));
                    *regs.add(insn.a()) = v;
                    return true;
                }
            }
            ex::LENGTH => {
                let v = &*regs.add(insn.b());
                if let (Value::Str(_) | Value::Array(_), Ok(n)) = (v, ops::length(v)) {
                    *regs.add(insn.a()) = Value::Int(n);
                    return true;
                }
            }
            ex::FIELD => {
                let v = &*regs.add(insn.b());
                if let (Value::Record(_), Ok(f)) = (v, ops::field_get(v, insn.aux as usize)) {
                    *regs.add(insn.a()) = f;
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn ext_target_aux(insn: &Insn) -> Option<usize> {
        matches!(insn.opcode(), ex::BRSAME).then_some(1)
    }

    fn fold_moved(data: &mut PasProto, moved: &Moved) {
        for (pc, _) in &mut data.cols {
            if (*pc as usize) < moved.old_len() {
                *pc = moved.to(*pc as usize) as u32;
            }
        }
    }

    #[cfg(feature = "jit")]
    fn jit_ext(i: &Insn) -> ExtJit {
        let (a, b, c) = (i.a() as u8, i.b() as u8, i.c() as u8);
        match i.opcode() {
            ex::LDGLOB | ex::LENGTH | ex::FIELD => ExtJit::Leaf { writes: Some((a, 1)), leaf: fast_leaf },
            ex::STGLOB => ExtJit::Leaf { writes: None, leaf: fast_leaf },
            ex::SETFIELD | ex::REFSET | ex::CATCH | ex::THROW | ex::APPEND | ex::RESIZE => ExtJit::Call { writes: None, branch: None },
            ex::BRSAME => ExtJit::Call { writes: None, branch: Some(i.aux as usize) },
            ex::BITS | ex::BITSK => {
                let constant = i.opcode() == ex::BITSK;
                let op = match Bits::from_u32(if constant { i.c() as u32 } else { i.aux }.min(4)) {
                    Bits::And => Int64Op::And,
                    Bits::Or => Int64Op::Or,
                    Bits::Xor => Int64Op::Xor,
                    Bits::Shl => Int64Op::Shl,
                    Bits::Shr => return ExtJit::Call { writes: Some((a, 1)), branch: None },
                };
                if constant { ExtJit::Int64K { op, dst: a, x: b, k: i.aux } } else { ExtJit::Int64 { op, dst: a, x: b, y: c } }
            }
            ex::CONV => {
                let width = match Conv::from_u8(c) {
                    Conv::U8 => IntWidth::U8,
                    Conv::I8 => IntWidth::I8,
                    Conv::U16 => IntWidth::U16,
                    Conv::I16 => IntWidth::I16,
                    Conv::U32 => IntWidth::U32,
                    Conv::I32 => IntWidth::I32,
                    Conv::I64 | Conv::Ord => IntWidth::I64,
                    Conv::F64 => return ExtJit::ToNum { dst: a, src: b },
                    _ => return ExtJit::Call { writes: Some((a, 1)), branch: None },
                };
                ExtJit::Int64 { op: Int64Op::Narrow(width), dst: a, x: b, y: b }
            }
            _ => ExtJit::Call { writes: Some((a, 1)), branch: None },
        }
    }

    fn ext(&mut self, th: &mut VmThread, cx: ExtCtx<'_, Self>) -> R<ExtFlow<Value>> {
        self.set_th(th);
        let i = cx.insn;
        let base = cx.base;
        let (a, b, c) = (base + i.a(), base + i.b(), base + i.c());
        let aux = i.aux as usize;
        match i.opcode() {
            ex::LDGLOB => {
                let v = self.globals.get(aux).cloned().ok_or_else(|| throw(OUT_OF_GLOBAL_VARS_RANGE, ""))?;
                th.set_slot(a, v);
            }
            ex::STGLOB => {
                let v = th.slot(a).clone();
                let slot = self.globals.get_mut(aux).ok_or_else(|| throw(OUT_OF_GLOBAL_VARS_RANGE, ""))?;
                let old = std::mem::replace(slot, v);
                drop(old);
            }
            ex::CONV => {
                if i.c() >= Conv::ALL.len() {
                    return Err(throw(INVALID_OPCODE_PARAMETER, "conversion"));
                }
                let r = ops::convert(th.slot(b), Conv::from_u8(i.c() as u8))?;
                th.set_slot(a, r);
            }
            ex::BITS | ex::BOOLBITS => {
                if aux > 4 {
                    return Err(throw(INVALID_OPCODE_PARAMETER, "bit operation"));
                }
                let r = ops::bits(th.slot(b), th.slot(c), Bits::from_u32(i.aux))?;
                th.set_slot(a, r);
            }
            ex::SETOP => {
                let op = match aux {
                    0 => ArithOp::Add,
                    1 => ArithOp::Sub,
                    2 => ArithOp::Mul,
                    _ => return Err(throw(INVALID_OPCODE_PARAMETER, "set operation")),
                };
                let r = ops::arith(op, th.slot(b), th.slot(c))?;
                th.set_slot(a, r);
            }
            ex::NOT | ex::NOTB => {
                let r = ops::not(th.slot(b))?;
                th.set_slot(a, r);
            }
            ex::NOTNULL => {
                if matches!(th.slot(a), Value::Null) {
                    return Err(throw(NULL_VARIANT_ERROR, ""));
                }
            }
            ex::COPY => {
                let r = ops::copy_value(th.slot(b));
                th.set_slot(a, r);
            }
            ex::FIELD => {
                let rec = self.unwrap_ref(th.slot(b).clone());
                th.set_slot(a, ops::field_get(&rec, aux)?);
            }
            ex::SETFIELD => {
                let v = th.slot(a).clone();
                let rec = self.unwrap_ref(th.slot(b).clone());
                let Value::Record(g) = &rec else { return Err(mismatch()) };
                ops::field_set(g, aux, v)?;
            }
            ex::REFEL => {
                let arr = self.unwrap_ref(th.slot(b).clone());
                let k = ops::ordinal(th.slot(c))?;
                th.set_slot(a, ops::ref_elem(&arr, k)?);
            }
            ex::REFFLD => {
                let rec = self.unwrap_ref(th.slot(b).clone());
                th.set_slot(a, ops::ref_field(&rec, aux)?);
            }
            ex::REFGLOB => {
                let r = ops::ref_global(self, i.aux)?;
                th.set_slot(a, r);
            }
            ex::REFGET => {
                let r = ops::read_ref(self, th.slot(b));
                th.set_slot(a, r);
            }
            ex::REFSET => {
                let (r, v) = (th.slot(a).clone(), th.slot(b).clone());
                ops::write_ref(self, &r, v)?;
            }
            ex::STRSET => {
                let (s, ch) = (th.slot(a).clone(), th.slot(c).clone());
                let k = ops::ordinal(th.slot(b))?;
                let r = ops::str_set(&s, k, &ch)?;
                drop(s);
                th.set_slot(a, r);
            }
            ex::MKARR | ex::MKSTATIC => {
                let items: Vec<Value> = (0..i.c()).map(|k| th.slot(b + k).clone()).collect();
                th.set_slot(a, ops::new_array(items));
            }
            ex::MKSET => {
                let mut pairs = Vec::with_capacity(i.c());
                for k in 0..i.c() {
                    pairs.push((ops::ordinal(th.slot(b + 2 * k))?, ops::ordinal(th.slot(b + 2 * k + 1))?));
                }
                th.set_slot(a, ops::set_of_ranges(&pairs));
            }
            ex::IN => {
                let n = ops::ordinal(th.slot(b))?;
                let bits = ops::set_bits(th.slot(c))?;
                th.set_slot(a, Value::Bool(bits.has(n)));
            }
            ex::THROW => {
                let v = th.slot(a).clone();
                return Err(match v {
                    Value::Exc(_) => v,
                    _ => throw(INTERNAL_ERROR, "raise of a value that is no exception"),
                });
            }
            ex::CATCH => {
                self.current_exc = Some(th.slot(a).clone());
            }
            ex::ISCLS => {
                let class = self.class_named(&Self::const_text(&cx, i.aux));
                let r = class.is_some_and(|k| self.is_instance(th.slot(b), k));
                th.set_slot(a, Value::Bool(r));
            }
            ex::ISOF => {
                let class = ops::text(th.slot(c)).and_then(|name| self.class_named(&name));
                let r = class.is_some_and(|k| self.is_instance(th.slot(b), k));
                th.set_slot(a, Value::Bool(r));
            }
            ex::ASCLS => {
                let v = th.slot(b).clone();
                let ok = v.tag() == 0 || self.class_named(&Self::const_text(&cx, i.aux)).is_some_and(|k| self.is_instance(&v, k));
                if !ok {
                    return Err(throw(INTERFACE_NOT_SUPPORTED, ""));
                }
                th.set_slot(a, v);
            }
            ex::STRGET => {
                let k = ops::ordinal(th.slot(c))?;
                let r = ops::str_get(th.slot(b), k)?;
                th.set_slot(a, r);
            }
            ex::LENGTH => {
                let n = ops::length(th.slot(b))?;
                th.set_slot(a, Value::Int(n));
            }
            ex::SETLEN | ex::SETSTRLEN => {
                let cur = th.slot(a).clone();
                let n = ops::ordinal(th.slot(b))?;
                let fill = th.slot(c).clone();
                let r = ops::set_length(&cur, n, &fill)?;
                drop(cur);
                th.set_slot(a, r);
            }
            ex::RESIZE => {
                let n = ops::element_count(ops::ordinal(th.slot(b))?)?;
                ops::resize(th.slot(a), n, th.slot(c))?;
            }
            ex::SETBIT => {
                let n = ops::ordinal(th.slot(b))?;
                let r = ops::set_with(th.slot(a), n, i.aux == 1)?;
                th.set_slot(a, r);
            }
            ex::APPEND => {
                let values: Vec<Value> = (0..i.c()).map(|k| th.slot(b + k).clone()).collect();
                ops::append(th.slot(a), values)?;
            }
            ex::TORECORD => {
                let r = ops::make_record(th.slot(a))?;
                th.set_slot(a, r);
            }
            ex::NEWEXC => {
                let r = ops::new_exception(th.slot(b))?;
                th.set_slot(a, r);
            }
            ex::SAME => {
                let r = ops::same(th.slot(b), th.slot(c));
                th.set_slot(a, Value::Bool(r));
            }
            ex::BRSAME => {
                if ops::same(th.slot(a), th.slot(b)) == (i.c() != 0) {
                    return Ok(ExtFlow::Jump(aux));
                }
            }
            ex::SLICE => {
                let r = ops::slice(th.slot(b), th.slot(c), th.slot(c + 1))?;
                th.set_slot(a, r);
            }
            ex::RANGE => {
                let r = ops::ordinal_range(ops::ordinal(th.slot(b))?, ops::ordinal(th.slot(c))?);
                th.set_slot(a, r);
            }
            ex::SETFROM => {
                let r = ops::set_of_array(th.slot(b))?;
                th.set_slot(a, r);
            }
            ex::SETOF => {
                let values: Vec<Value> = (0..i.c()).map(|k| th.slot(b + k).clone()).collect();
                let r = ops::set_of_values(&values)?;
                th.set_slot(a, r);
            }
            ex::FILLED => {
                let r = ops::filled(ops::ordinal(th.slot(b))?, th.slot(c))?;
                th.set_slot(a, r);
            }
            ex::REPEAT => {
                let r = ops::repeat_text(th.slot(b), ops::ordinal(th.slot(c))?)?;
                th.set_slot(a, r);
            }
            ex::UNITS => {
                let values: Vec<Value> = (0..i.c()).map(|k| th.slot(b + k).clone()).collect();
                let r = ops::text_of_units(&values)?;
                th.set_slot(a, r);
            }
            ex::UNITAT => {
                let r = ops::unit_at(th.slot(b), ops::ordinal(th.slot(c))?)?;
                th.set_slot(a, r);
            }
            ex::ROUND => {
                let r = ops::round_away(th.slot(b))?;
                th.set_slot(a, r);
            }
            ex::BITSK => {
                if i.c() > 4 {
                    return Err(throw(INVALID_OPCODE_PARAMETER, "bit operation"));
                }
                let k = cx.proto.consts.get(aux).cloned().unwrap_or_default();
                let r = ops::bits(th.slot(b), &k, Bits::from_u32(i.c() as u32))?;
                th.set_slot(a, r);
            }
            op => return Err(self.vm_error(VmError::BadOp(op))),
        }
        Ok(ExtFlow::Next)
    }

    // ---- debugger ---------------------------------------------------------------------------------

    fn debug_slot(&mut self) -> Option<&mut lumen_vm::bytecode::debug::DebugSlot<Self>> {
        Some(&mut self.debug)
    }

    fn debug_repr(&mut self, v: &Value) -> String {
        format!("{v:?}")
    }

    fn debug_children(&mut self, v: &Value) -> Vec<(String, Value)> {
        match v {
            Value::Array(_) => ops::items(v).into_iter().enumerate().map(|(i, x)| (i.to_string(), x)).collect(),
            // SAFETY: records are only borrowed mutably for a short store.
            Value::Record(g) => match unsafe { &payload(g).kind } {
                ObjKind::Record(f) => f.iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    // ---- errors -----------------------------------------------------------------------------------

    fn vm_error(&mut self, e: VmError<'_, Value>) -> Value {
        match e {
            VmError::StackOverflow => throw(OUT_OF_STACK_RANGE, &MAX_DEPTH.to_string()),
            VmError::NotCallable(Value::Nil) => throw(NULL_POINTER_EXCEPTION, ""),
            VmError::NotCallable(_) => throw(COULD_NOT_CALL_PROC, ""),
            VmError::ForLoop(..) => mismatch(),
            VmError::YieldOutside => throw(INTERNAL_ERROR, "yield"),
            VmError::BadOp(op) => throw(INVALID_OPCODE, &op.to_string()),
            VmError::OutOfTicks(message) => throw(CUSTOM_ERROR, message),
        }
    }

    fn throw_at(&mut self, exc: &mut Value, at: Site<'_, Self>) {
        let Value::Exc(g) = exc else { return };
        let Ok(mut b) = g.try_borrow_mut() else { return };
        if let ObjKind::Exc(e) = &mut b.kind {
            if e.pos.line == 0 {
                e.pos = Pos { line: at.line(), col: at.proto.data.col_at(at.pc), file: 0 };
                e.proc = at.proto.data.name.clone();
            }
        }
    }

    #[inline]
    fn catchable(&self, exc: &Value) -> bool {
        !ops::exc(exc).is_some_and(|e| e.fatal)
    }

    const SAFEPOINTS: bool = true;

    #[inline]
    fn tick_budget(&self) -> Option<&lumen_common::limits::TickBudget> {
        self.ticks.as_ref()
    }

    fn safepoint(&mut self, _th: &mut VmThread) -> R<()> {
        self.poll_interrupt()
    }
}
