//! `impl Lang for Interp`: Python's values, fast paths and runtime on the shared loop. Fast
//! hooks cover exact ints, floats, strings, lists, tuples and globals; everything else calls
//! the runtime operations (`binary_op`, `compare_op`, `get_attr`,
//! `getitem`, `call`, ...).

use std::cell::Cell;

use lumen_vm::bytecode::{
    ArithOp, CallOther, Callee, Closure, CmpOp, ExtCtx, ExtFlow, FoldUses, Lang, MathCall, Moved, NativeCall, NativeRet,
    Site, Thread, VmError,
};
#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{CallSpec, ExtJit, IntDivSpec, IntRound, JitSpec, RcSpec, TagKind, Truth};
use lumen_vm::bytecode::{Insn, Proto};
use lumen_vm::exec::IcSlot;
use lumen_vm::kind::*;
#[cfg(feature = "jit")]
use lumen_vm::heap::GcBox;

use super::attr_ic;
use super::ext::*;

use super::{globals_of, monitored, PyProto};
use crate::ast::{BinOp, CmpOp as PyCmp};
use crate::bytecode::UnOp;
use crate::object::*;
use crate::vm::{dict_get_name, dict_set_name, Interp};

/// `x op y` for the bitwise binary operator of index `k`, when there is nothing to raise and the
/// result fits.
pub(super) fn int_bits(k: u8, x: i64, y: i64) -> Option<i64> {
    Some(match super::ext::binop_of(k) {
        BinOp::BitAnd => x & y,
        BinOp::BitOr => x | y,
        BinOp::BitXor => x ^ y,
        BinOp::RShift if y >= 0 => x >> y.min(63),
        BinOp::LShift if (0..63).contains(&y) && (x << y) >> y == x => x << y,
        _ => return None,
    })
}

/// Per-site inline-cache state: words that native code reads by their number.
#[derive(Clone, Copy, Default, PartialEq)]
#[repr(transparent)]
pub struct PyIc([u64; 4]);

impl PyIc {
    /// Word `k` of the state in `ic`.
    #[inline(always)]
    pub fn word(ic: &Cell<PyIc>, k: usize) -> &Cell<u64> {
        // SAFETY: a `Cell` lies in memory like what it holds.
        let words: &Cell<[u64; 4]> = unsafe { &*std::ptr::from_ref(ic).cast() };
        &words.as_array_of_cells()[k]
    }
}

impl IcSlot for PyIc {
    const EMPTY: Self = PyIc([0; 4]);

    fn is_empty(&self) -> bool {
        self.0 == [0; 4]
    }
}

type Th = Thread<Interp>;

fn binop(op: ArithOp) -> BinOp {
    match op {
        ArithOp::Add => BinOp::Add,
        ArithOp::Sub => BinOp::Sub,
        ArithOp::Mul => BinOp::Mult,
        ArithOp::Div => BinOp::Div,
        ArithOp::IDiv => BinOp::FloorDiv,
        ArithOp::Mod => BinOp::Mod,
        ArithOp::Pow => BinOp::Pow,
    }
}

fn pycmp(op: CmpOp) -> PyCmp {
    match op {
        CmpOp::Eq => PyCmp::Eq,
        CmpOp::Ne => PyCmp::NotEq,
        CmpOp::Lt => PyCmp::Lt,
        CmpOp::Le => PyCmp::LtE,
        CmpOp::Gt => PyCmp::Gt,
        CmpOp::Ge => PyCmp::GtE,
    }
}

/// An `i64` that converts to `f64` exactly.
#[inline(always)]
fn exact_f64(i: i64) -> Option<f64> {
    const LIM: i64 = 1 << 53;
    (-LIM..=LIM).contains(&i).then_some(i as f64)
}

#[inline(always)]
fn exact_obj(v: &Value) -> Option<&Object> {
    match v {
        Value::Obj(o) if o.cls.is_none() => Some(o),
        _ => None,
    }
}

/// `seq[i]` for an index inside `len` (negative from the end).
#[inline(always)]
fn index_in(i: i64, len: usize) -> Option<usize> {
    let j = if i < 0 { i + len as i64 } else { i };
    (j >= 0 && (j as usize) < len).then_some(j as usize)
}

fn err(e: Obj) -> Value {
    Value::Obj(e)
}

/// `BIN_BASE + k` / `INPLACE_BASE + k`: `R(A) = R(B) op R(C)`.
fn is_binop(op: u8) -> bool {
    (BIN_BASE..BIN_BASE + 13).contains(&op) || (INPLACE_BASE..INPLACE_BASE + 13).contains(&op)
}

impl Lang for Interp {
    type Value = Value;
    type Ic = PyIc;
    type ProtoData = PyProto;
    type JitView = ();
    type JitLook = ();

    const HAS_INT: bool = true;
    const BIND_ARGS: bool = true;
    const SAFEPOINTS: bool = true;

    #[inline]
    fn tick_budget(&self) -> Option<&lumen_common::limits::TickBudget> {
        self.ticks.as_ref()
    }
    const DYNAMIC_NUMBER_PARAMS: bool = true;
    const CONSTANT_FLOAT_DIVISION: bool = true;

    // Tags: 0 Unbound, 1 None, 2 NotImplemented, 3 Ellipsis, 4 bool, 5 int, 6 float, 7 object.
    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = Some(JitSpec {
        num_tag: 6,
        nil_tag: 0,
        null_tag: None,
        trivial: 0x7f,
        truth: &[
            Truth::False,
            Truth::False,
            // `bool(NotImplemented)` raises.
            Truth::Slow,
            Truth::True,
            Truth::Bool,
            Truth::Nonzero,
            Truth::Nonzero,
            Truth::Slow,
        ],
        kinds: &[
            TagKind::Is(ON_NIL),
            TagKind::Is(ON_NIL),
            TagKind::Is(ON_OBJECT),
            TagKind::Is(ON_OBJECT),
            TagKind::Is(ON_BOOL),
            TagKind::Is(ON_INTEGER),
            TagKind::Is(ON_NUMBER),
            TagKind::Ask,
        ],
        // `Div` raises on a zero divisor.
        ieee: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul],
        rc: Some(RcSpec {
            tags: 1 << 7,
            offset: GcBox::<Object>::STRONG_OFFSET as i32,
            wide: false,
            sticky: true,
            quiet: false,
        }),
        cell: None,
        // Function objects; `JIT_RESOLVE` finds their closures.
        call: Some(CallSpec { tag: 7, kind: None, closure: || 0 }),
        int_tag: Some(5),
        num_ints: false,
        int_div: Some(IntDivSpec { div: ArithOp::IDiv, round: IntRound::Floor, checked_rem: false }),
        float_mod: None,
        vector: None,
    });

    #[cfg(feature = "jit")]
    const JIT_RESOLVE: Option<unsafe extern "C" fn(*const u8) -> *const u8> = Some(resolve_direct);
    #[cfg(feature = "jit")]
    const JIT_FRAME_VISIBLE: bool = true;
    #[cfg(feature = "jit")]
    const JIT_FAST_HOOKS: bool = true;
    #[cfg(feature = "jit")]
    const JIT_RECORD_FIELD: Option<lumen_vm::bytecode::jit::record::Field<PyIc>> = Some(super::jit_field::entry);
    #[cfg(feature = "jit")]
    const JIT_RECORD_INDEX: Option<lumen_vm::bytecode::jit::record::Index> = Some(super::jit_field::index);
    #[cfg(feature = "jit")]
    const JIT_SLOT_GLOBAL: Option<lumen_vm::bytecode::jit::SlotSpec<PyIc>> = Some(super::global_ic::SPEC);

    /// Frame introspection reads the locals and cells (`shared_snapshot`), not the operand stack.
    #[cfg(feature = "jit")]
    fn jit_visible(p: &lumen_vm::bytecode::Proto<Self>) -> usize {
        let d = &p.data;
        // Code written from Lumen IR keeps a variable in any register.
        if d.ir || d.low < d.nlocals {
            return p.max_stack as usize;
        }
        d.cell_base as usize + d.ncells as usize
    }

    #[cfg(feature = "jit")]
    fn jit_ext_reads(_p: &lumen_vm::bytecode::Proto<Self>, insn: &Insn) -> Option<[(u8, u8); 2]> {
        let (op, a, b, c) = (insn.opcode(), insn.a() as u8, insn.b() as u8, insn.c() as u8);
        let one = |r: u8| [(r, 1), (r, 0)];
        let two = |x: u8, y: u8| [(x, 1), (y, 1)];
        Some(match op {
            CHECK_BOUND | DEL_FAST => one(a),
            LOAD_DEREF | UNARY_POS | UNARY_INVERT | GET_ITER | FOR_ITER | LIST_TO_TUPLE => one(b),
            IS | IS_NOT | IN | NOT_IN => two(b, c),
            _ if is_binop(op) => two(b, c),
            LIST_APPEND | SET_ADD | LIST_EXTEND | SET_UPDATE | DICT_UPDATE | DEL_SUBSCR => two(a, b),
            BUILD_TUPLE | BUILD_LIST | BUILD_SET if c != 0 => [(c - 1, b), (a, 0)],
            BUILD_TUPLE | BUILD_LIST | BUILD_SET | BUILD_STRING | BUILD_SLICE => [(a, b), (a, 0)],
            FORMAT => [(a, 1 + (c != 0) as u8), (a, 0)],
            _ => return None,
        })
    }

    fn ext_target_aux(insn: &Insn) -> Option<usize> {
        matches!(insn.opcode(), FOR_ITER | WITH_EXCEPT_END | YIELD_FROM | END_ASYNC_FOR | AWAIT).then_some(1)
    }

    fn fold_uses(insn: &Insn) -> Option<FoldUses> {
        const NONE: (u8, u8) = (0, 0);
        let (op, a, b, c) = (insn.opcode(), insn.a() as u8, insn.b() as u8, insn.c() as u8);
        let (reads, writes) = match op {
            CHECK_BOUND => ([(a, 1), NONE], NONE),
            DISCARD => ([NONE, NONE], (a, 1)),
            DEL_FAST => ([(a, 1), NONE], (a, 1)),
            LOAD_DEREF | UNARY_POS | UNARY_INVERT | GET_ITER => ([(b, 1), NONE], (a, 1)),
            IS | IS_NOT | IN | NOT_IN => ([(b, 1), (c, 1)], (a, 1)),
            _ if is_binop(op) => ([(b, 1), (c, 1)], (a, 1)),
            LIST_APPEND | SET_ADD | LIST_EXTEND | SET_UPDATE | DICT_UPDATE | DEL_SUBSCR => ([(a, 1), (b, 1)], (b, 1)),
            BUILD_TUPLE | BUILD_LIST | BUILD_SET if c != 0 => ([(c - 1, b), NONE], (a, 1)),
            BUILD_TUPLE | BUILD_LIST | BUILD_SET | BUILD_SET_CONST | BUILD_STRING | BUILD_SLICE => {
                ([(a, b), NONE], (a, b.max(1)))
            }
            FOR_ITER => ([(b, 1), NONE], (a.min(b), a.abs_diff(b) + 1)),
            _ => return None,
        };
        Some(FoldUses { reads, writes })
    }

    fn fold_ext<'a>(insn: &Insn, reg: &dyn Fn(usize) -> Option<&'a Value>) -> Option<Value> {
        let (op, b) = (insn.opcode(), insn.b());
        match op {
            UNARY_POS => match reg(b)? {
                v @ (Value::Int(_) | Value::Float(_)) => Some(v.clone()),
                _ => None,
            },
            UNARY_INVERT => match reg(b)? {
                Value::Int(i) => Some(Value::Int(!i)),
                _ => None,
            },
            BUILD_TUPLE => {
                let first = if insn.c() != 0 { insn.c() - 1 } else { insn.a() };
                let items = (0..b).map(|i| reg(first + i).cloned()).collect::<Option<Vec<Value>>>()?;
                Some(Value::tuple(items))
            }
            _ if is_binop(op) => {
                let k = if op >= INPLACE_BASE { op - INPLACE_BASE } else { op - BIN_BASE };
                match (reg(b)?, reg(insn.c())?) {
                    (Value::Int(x), Value::Int(y)) => int_bits(k, *x, *y).map(Value::Int),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn fold_moved(data: &mut PyProto, moved: &Moved) {
        data.moved(moved);
    }

    const MATH: bool = true;

    #[inline]
    fn math_call(&self, f: &Value, args: &[Value]) -> Option<MathCall> {
        let at = self.native_at(f, args)?;
        let native = native_data(if at == 0 { f } else { args.first()? })?;
        let f = super::math::math_fn(native.f as usize)?;
        // Tools see the call.
        (!self.mon.active).then_some(MathCall { f: *f, at: at as _ })
    }

    const NATIVE_LEAVES: bool = true;

    #[inline]
    fn native_leaf(&mut self, _: (&Proto<Self>, usize), f: &Value, _: Option<&Value>, args: &[Value]) -> Option<Result<Value, Value>> {
        let at = self.native_at(f, args)?;
        let native = native_data(if at == 0 { f } else { args.first()? })?;
        let args = &args[at..];
        // Tools see the call, and what waits for one runs before or after it.
        if !native.leaf || self.mon.active || lumen_os::signal::any_pending() || self.has_pending() {
            return None;
        }
        let has_self = native.desc.is_some_and(|d| crate::bind::args::takes_receiver(d));
        let (this, rest) = if has_self { args.split_at_checked(1)? } else { args.split_at(0) };
        let plain = |v: &Value| !matches!(v, Value::Obj(o) if !matches!(o.kind, Kind::Str(_) | Kind::Bytes(_)));
        let is_self = |v: &Value| plain(v) || matches!(v, Value::Obj(o) if matches!(o.kind, Kind::Opaque(_)));
        if !this.iter().all(is_self) || !rest.iter().all(plain) {
            return None;
        }
        Some((native.f)(self, args, &[]).map_err(err))
    }

    const RAW_ENTRIES: bool = true;
    const UNIT_TAG: u8 = 1;

    #[cfg(feature = "jit")]
    #[inline]
    fn native_called(&self, f: &Value, args: &[Value]) -> Option<usize> {
        self.native_at(f, args)
    }

    #[cfg(feature = "jit")]
    fn raw_entry(&self, f: &Value) -> Option<lumen_bind::RawEntry> {
        let d = native_data(f)?.desc?;
        // Keyword-only parameters take no positional argument. Tools see the call.
        d.raw.filter(|raw| raw.args.len() == d.max_pos as usize && !self.mon.active)
    }

    #[cfg(feature = "jit")]
    fn raw_error(&mut self, _: &mut Th, _: NativeCall, error: lumen_bind::NativeError) -> Value {
        err(crate::bind::native_error(self, error))
    }

    #[cfg(feature = "jit")]
    fn raw_wide(&mut self, _: &mut Th, _: NativeCall, n: i128) -> Result<Value, Value> {
        <crate::bind::PyHost as lumen_bind::Host>::from_int(self, n).map_err(err)
    }

    #[cfg(feature = "jit")]
    const RAW_FLAG: Option<fn() -> *const u8> = Some(lumen_os::signal::pending_flag);

    #[cfg(feature = "jit")]
    fn raw_after(&mut self, _: &mut Th) -> Result<(), Value> {
        self.after_native_call().map_err(err)
    }

    #[cfg(feature = "jit")]
    fn jit_ext(insn: &Insn) -> ExtJit {
        let (op, a, b) = (insn.opcode(), insn.a() as u8, insn.b() as u8);
        let one = |r: u8| ExtJit::Call { writes: Some((r, 1)), branch: None };
        match op {
            CHECK_BOUND | LIST_APPEND | SET_ADD | LIST_EXTEND | SET_UPDATE | DICT_UPDATE | DEL_SUBSCR => {
                ExtJit::Call { writes: None, branch: None }
            }
            DISCARD => ExtJit::Clear { reg: a, poll: Some(super::leaf::pending) },
            // is: None alike only itself; bool, int and object payloads compare as words.
            IS | IS_NOT => ExtJit::Equal {
                dst: a,
                x: b,
                y: insn.c() as u8,
                negate: op == IS_NOT,
                identity: 1 << 4 | 1 << 5 | 1 << 7,
                alike: 1 << 1,
                loose: None,
            },
            DEL_FAST | UNARY_POS | UNARY_INVERT | IN | NOT_IN | GET_ITER | LOAD_DEREF
            | LOAD_ASSERTION_ERROR => one(a),
            _ if ((BIN_BASE..BIN_BASE + 13).contains(&op) && super::leaf::is_bits(op - BIN_BASE))
                || ((INPLACE_BASE..INPLACE_BASE + 13).contains(&op) && super::leaf::is_bits(op - INPLACE_BASE)) =>
            {
                ExtJit::Leaf { writes: Some((a, 1)), leaf: super::leaf::int_bits_leaf }
            }
            _ if is_binop(op) => one(a),
            FOR_ITER => ExtJit::LeafBranch {
                writes: Some((a.min(b), a.abs_diff(b) + 1)),
                leaf: super::leaf::for_iter_leaf,
                branch: insn.aux as usize,
                idle: None,
            },
            BUILD_TUPLE | BUILD_LIST | BUILD_SET | BUILD_STRING | BUILD_SLICE => ExtJit::Call {
                writes: Some((a, if insn.c() != 0 { 1 } else { b.max(1) })),
                branch: None,
            },
            WITH_EXCEPT_END | END_ASYNC_FOR => ExtJit::Call { writes: Some((0, 255)), branch: Some(insn.aux as usize) },
            YIELD | YIELD_FROM | super::trace::TRACE => ExtJit::Deopt,
            _ => ExtJit::Call { writes: Some((0, 255)), branch: None },
        }
    }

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
        !matches!(v, Value::Obj(_))
    }
    #[inline(always)]
    fn is_nil(v: &Value) -> bool {
        matches!(v, Value::Unbound)
    }

    #[inline(always)]
    fn arith_num(op: ArithOp, a: f64, b: f64) -> Option<f64> {
        match op {
            ArithOp::Add => Some(a + b),
            ArithOp::Sub => Some(a - b),
            ArithOp::Mul => Some(a * b),
            ArithOp::Div if b != 0.0 => Some(a / b),
            _ => None,
        }
    }

    #[inline(always)]
    fn arith_int(op: ArithOp, a: i64, b: i64) -> Option<Value> {
        match op {
            ArithOp::Add => a.checked_add(b).map(Value::Int),
            ArithOp::Sub => a.checked_sub(b).map(Value::Int),
            ArithOp::Mul => a.checked_mul(b).map(Value::Int),
            ArithOp::Div if b != 0 => Some(Value::Float(exact_f64(a)? / exact_f64(b)?)),
            ArithOp::IDiv if b != 0 => {
                let q = a.checked_div(b)?;
                Some(Value::Int(if (a % b != 0) && ((a < 0) != (b < 0)) { q - 1 } else { q }))
            }
            ArithOp::Mod if b != 0 => {
                let r = a.checked_rem(b)?;
                Some(Value::Int(if r != 0 && ((r < 0) != (b < 0)) { r + b } else { r }))
            }
            _ => None,
        }
    }

    fn arith_slow(&mut self, th: &mut Th, op: ArithOp, a: Value, b: Value) -> Result<Value, Value> {
        let (inplace, same) = match th.frames().next() {
            Some(f) => {
                let start = f.proto.insn_start(f.pc.saturating_sub(1));
                let inplace = f.proto.data.is_inplace(start);
                let w = f.proto.code[start];
                let (ra, rb) = ((w >> 8) as u8 as usize, (w >> 16) as u8 as usize);
                (inplace, (inplace && ra == rb).then_some(ra))
            }
            None => (false, None),
        };
        if !inplace {
            let r = self.binary_op(binop(op), &a, &b).map_err(err);
            drop((a, b));
            self.clear_dead(th);
            return r;
        }
        // `local += x`: the local's own reference is released first, so a uniquely held `str`
        // grows in place.
        if let (Some(slot), ArithOp::Add, Value::Obj(ao)) = (same, op, &a) {
            if let (Kind::Str(ax), Some(by), true) = (&ao.kind, b.as_pystr(), ao.cls.is_none()) {
                self.check_str_len(ax.s.len() + by.s.len()).map_err(err)?;
                drop(th.take_reg(slot));
                return self.str_append_owned(a, &b).map_err(err);
            }
        }
        let r = self.inplace_op(binop(op), a, &b).map_err(err);
        drop(b);
        self.clear_dead(th);
        r
    }

    fn neg_slow(&mut self, th: &mut Th, a: Value) -> Result<Value, Value> {
        let r = self.unary_op(UnOp::Neg, &a).map_err(err);
        drop(a);
        self.clear_dead(th);
        r
    }

    #[inline(always)]
    fn compare_fast(op: CmpOp, a: &Value, b: &Value) -> Option<bool> {
        match (a, b) {
            (Value::Int(x), Value::Float(y)) => Some(op.num(exact_f64(*x)?, *y)),
            (Value::Float(x), Value::Int(y)) => Some(op.num(*x, exact_f64(*y)?)),
            (Value::Obj(x), Value::Obj(y)) if x.cls.is_none() && y.cls.is_none() => match (&x.kind, &y.kind) {
                (Kind::Str(p), Kind::Str(q)) => Some(match op {
                    CmpOp::Eq => p.s == q.s,
                    CmpOp::Ne => p.s != q.s,
                    _ => {
                        let o = lumen_common::smuggle::cmp_code_points(&p.s, &q.s);
                        match op {
                            CmpOp::Lt => o.is_lt(),
                            CmpOp::Le => o.is_le(),
                            CmpOp::Gt => o.is_gt(),
                            _ => o.is_ge(),
                        }
                    }
                }),
                _ => None,
            },
            (Value::None, Value::None) => match op {
                CmpOp::Eq => Some(true),
                CmpOp::Ne => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    fn compare_slow(&mut self, th: &mut Th, op: CmpOp, a: Value, b: Value) -> Result<Value, Value> {
        let r = self.compare_op(pycmp(op), &a, &b).map_err(err);
        drop((a, b));
        self.clear_dead(th);
        r
    }

    fn kind_of(&self, v: &Value) -> u8 {
        match v {
            Value::Unbound | Value::None => ON_NIL,
            Value::NotImplemented | Value::Ellipsis => ON_OBJECT,
            Value::Bool(_) => ON_BOOL,
            Value::Int(_) => ON_INTEGER,
            Value::Float(_) => ON_NUMBER,
            Value::Obj(o) => match &o.kind {
                Kind::Str(_) => ON_TEXT,
                Kind::Int(_) => ON_INTEGER,
                Kind::Float(_) => ON_NUMBER,
                Kind::Tuple(_) => ON_TUPLE,
                Kind::List(_) => ON_LIST,
                Kind::Dict(_) => ON_MAP,
                Kind::Set(_) => ON_SET,
                Kind::FrozenSet(_) => ON_FROZEN_SET,
                Kind::Bytes(_) | Kind::ByteArray(_) => ON_BUFFER,
                Kind::Type(_) => ON_CLASS,
                Kind::Function(_) | Kind::Method(..) | Kind::Native(_) => ON_FUNCTION,
                Kind::Generator(_) => ON_ITERATOR,
                _ => ON_OBJECT,
            },
        }
    }

    #[inline(always)]
    fn truthy(v: &Value) -> Option<bool> {
        match v {
            Value::Bool(b) => Some(*b),
            Value::Int(i) => Some(*i != 0),
            Value::None | Value::Unbound => Some(false),
            Value::Float(f) => Some(*f != 0.0),
            Value::Ellipsis => Some(true),
            Value::NotImplemented => None,
            Value::Obj(o) => {
                if o.cls.is_some() {
                    return None;
                }
                match &o.kind {
                    Kind::Str(s) => Some(s.nchars != 0),
                    Kind::Tuple(t) => Some(!t.is_empty()),
                    Kind::List(l) => l.try_borrow().ok().map(|l| !l.is_empty()),
                    _ => None,
                }
            }
        }
    }

    fn truthy_slow(&mut self, th: &mut Th, v: Value) -> Result<bool, Value> {
        let r = self.truthy(&v).map_err(err);
        drop(v);
        self.clear_dead(th);
        r
    }

    fn len_slow(&mut self, _th: &mut Th, v: Value) -> Result<Value, Value> {
        self.len_of(&v).map(|n| Value::Int(n as i64)).map_err(err)
    }

    fn concat(&mut self, th: &mut Th, first: usize, n: usize) -> Result<Value, Value> {
        let mut s = String::new();
        for i in first..first + n {
            match th.slot(i).as_str() {
                Some(part) => s.push_str(part),
                None => return Err(err(self.new_exc_str("TypeError", "can only concatenate str to str"))),
            }
        }
        Ok(Value::string(s))
    }

    #[inline(always)]
    fn get_index_fast(&mut self, obj: &Value, key: &Value) -> Option<Value> {
        let Value::Int(i) = key else {
            let Kind::Dict(d) = &exact_obj(obj)?.kind else { return None };
            return d.try_borrow().ok()?.record_get(key);
        };
        let o = exact_obj(obj)?;
        match &o.kind {
            Kind::List(l) => {
                let l = l.try_borrow().ok()?;
                l.get(index_in(*i, l.len())?).cloned()
            }
            Kind::Tuple(t) => t.get(index_in(*i, t.len())?).cloned(),
            _ => None,
        }
    }

    fn get_index_slow(&mut self, th: &mut Th, obj: Value, key: Value) -> Result<Value, Value> {
        let r = self.getitem(&obj, &key).map_err(err);
        drop((obj, key));
        self.clear_dead(th);
        r
    }

    #[inline(always)]
    fn set_index_fast(&mut self, obj: &Value, key: &Value, val: &Value) -> bool {
        let Some(o) = exact_obj(obj) else { return false };
        let Value::Int(i) = key else {
            let Kind::Dict(d) = &o.kind else { return false };
            return d.try_borrow_mut().is_ok_and(|mut d| d.record_set(key, val));
        };
        if let Kind::List(l) = &o.kind {
            if let Ok(mut l) = l.try_borrow_mut() {
                if let Some(j) = index_in(*i, l.len()) {
                    let old = std::mem::replace(&mut l[j], val.clone());
                    drop(l);
                    drop(old);
                    self.drain_pending();
                    return true;
                }
            }
        }
        false
    }

    fn set_index_slow(&mut self, th: &mut Th, obj: Value, key: Value, val: Value) -> Result<(), Value> {
        self.setitem(&obj, key, val).map_err(err)?;
        drop(obj);
        self.clear_dead(th);
        self.drain_pending();
        Ok(())
    }

    #[inline]
    fn get_field_fast(&mut self, obj: &Value, name: &Value, ic: &Cell<PyIc>) -> Option<Value> {
        let (Value::Obj(o), Value::Obj(n)) = (obj, name) else { return None };
        attr_ic::in_dict(self, o, n, ic)
    }

    fn get_field_slow(&mut self, th: &mut Th, obj: Value, name: &Value, ic: &Cell<PyIc>) -> Result<Value, Value> {
        let Value::Obj(n) = name else { unreachable!("attribute names are str constants") };
        let r = self.get_attr(&obj, n).map_err(err);
        if r.is_ok() {
            attr_ic::fill_dict(self, &obj, n, ic, attr_ic::DICT);
        }
        drop(obj);
        self.clear_dead(th);
        r
    }

    #[inline]
    fn method_pair_fast(&mut self, obj: &Value, name: &Value, ic: &Cell<PyIc>) -> Option<(Value, Value)> {
        let (Value::Obj(o), Value::Obj(n)) = (obj, name) else { return None };
        if attr_ic::kind(ic) != attr_ic::METHOD || !attr_ic::type_matches(self, o, ic) {
            return attr_ic::in_dict(self, o, n, ic).map(|v| (Value::Obj(self.no_self.clone()), v));
        }
        if let Some(d) = o.dict.borrow().as_ref() {
            if dict_get_name(d, n).is_some() {
                return None;
            }
        }
        Some((Value::Obj(attr_ic::descr(ic)), obj.clone()))
    }

    fn method_pair_slow(&mut self, th: &mut Th, obj: Value, name: &Value, ic: &Cell<PyIc>) -> Result<(Value, Value), Value> {
        let Value::Obj(n) = name else { unreachable!("attribute names are str constants") };
        let r = self.get_method(&obj, n).map_err(err);
        if let Ok((Value::Obj(m), _)) = &r {
            if Obj::ptr_eq(m, &self.no_self) {
                attr_ic::fill_dict(self, &obj, n, ic, attr_ic::DICT);
            } else {
                attr_ic::fill_method(self, &obj, m, ic);
            }
        }
        drop(obj);
        self.clear_dead(th);
        r
    }

    #[inline]
    fn set_field_fast(&mut self, obj: &Value, name: &Value, val: &Value, ic: &Cell<PyIc>) -> bool {
        let (Value::Obj(o), Value::Obj(n)) = (obj, name) else { return false };
        if attr_ic::kind(ic) != attr_ic::SET_DICT || !attr_ic::type_matches(self, o, ic) {
            return false;
        }
        let Ok(d) = o.dict.try_borrow() else { return false };
        let Some(d) = d.as_ref() else { return false };
        let Kind::Dict(dd) = &d.kind else { return false };
        let Ok(mut dd) = dd.try_borrow_mut() else { return false };
        match attr_ic::dict_pos(&dd, n, ic) {
            Some(i) => {
                let old = dd.value(i);
                dd.set_val(i, val.clone());
                drop(dd);
                drop(old);
            }
            None => {
                let Kind::Str(s) = &n.kind else { return false };
                dd.insert_new(s.hash(), Value::Obj(n.clone()), val.clone());
            }
        }
        self.drain_pending();
        true
    }

    fn set_field_slow(&mut self, th: &mut Th, obj: Value, name: &Value, val: Value, ic: &Cell<PyIc>) -> Result<(), Value> {
        let Value::Obj(n) = name else { unreachable!("attribute names are str constants") };
        self.set_attr(&obj, n, val).map_err(err)?;
        attr_ic::fill_dict(self, &obj, n, ic, attr_ic::SET_DICT);
        drop(obj);
        self.clear_dead(th);
        self.drain_pending();
        Ok(())
    }

    fn get_global_slow(&mut self, _th: &mut Th, name: &Value, _ic: &Cell<PyIc>) -> Result<Value, Value> {
        let Value::Obj(n) = name else { unreachable!() };
        Err(err(self.shared_name_err(n)))
    }

    fn set_global_slow(&mut self, _th: &mut Th, _name: &Value, _val: Value, _ic: &Cell<PyIc>) -> Result<(), Value> {
        Ok(())
    }

    #[inline(always)]
    fn get_global_fast_in(&mut self, cl: &Closure<Self>, name: &Value, ic: &Cell<PyIc>) -> Option<Value> {
        let (Some(Value::Obj(g)), Value::Obj(n)) = (cl.upvals.first(), name) else { return None };
        if g.cls.is_some() {
            return None;
        }
        super::global_ic::hit(g, &self.builtins, ic).or_else(|| super::global_ic::fill(g, &self.builtins, n, ic))
    }

    fn get_global_slow_in(&mut self, th: &mut Th, cl: &Closure<Self>, name: &Value, ic: &Cell<PyIc>) -> Result<Value, Value> {
        if let (Some(Value::Obj(g)), Value::Obj(n)) = (cl.upvals.first(), name) {
            if g.cls.is_some() {
                let g = g.clone();
                if let Some(v) = self.load_global(&g, n).map_err(err)? {
                    return Ok(v);
                }
            }
        }
        self.get_global_slow(th, name, ic)
    }

    #[inline(always)]
    fn set_global_fast_in(&mut self, cl: &Closure<Self>, name: &Value, val: &Value, _ic: &Cell<PyIc>) -> bool {
        let (Some(Value::Obj(g)), Value::Obj(n)) = (cl.upvals.first(), name) else { return false };
        dict_set_name(g, n, val.clone());
        if crate::weak::has_pending() || crate::watch::has_pending() {
            return false;
        }
        true
    }

    fn set_global_slow_in(&mut self, _th: &mut Th, _cl: &Closure<Self>, _name: &Value, _val: Value, _ic: &Cell<PyIc>) -> Result<(), Value> {
        // Reached only after the fast hook stored the value, to run what became pending.
        self.drain_pending();
        Ok(())
    }

    fn new_cell(&mut self, v: Value) -> Value {
        let v = if matches!(v, Value::Unbound) { None } else { Some(v) };
        Value::Obj(Object::new(Kind::Cell(std::cell::RefCell::new(v))))
    }

    #[inline(always)]
    fn cell_get(cell: &Value) -> Value {
        if let Value::Obj(o) = cell {
            if let Kind::Cell(c) = &o.kind {
                return c.borrow().clone().unwrap_or_default();
            }
        }
        Value::Unbound
    }

    #[inline(always)]
    fn cell_set(cell: &Value, v: Value) {
        if let Value::Obj(o) = cell {
            if let Kind::Cell(c) = &o.kind {
                let v = if matches!(v, Value::Unbound) { None } else { Some(v) };
                let old = std::mem::replace(&mut *c.borrow_mut(), v);
                drop(old);
            }
        }
    }

    /// The function object of a closure written from Lumen IR: its upvalues are the globals, then the
    /// cells it shares.
    fn new_closure(&mut self, c: Closure<Self>) -> Value {
        let (Some(code), Some(Value::Obj(globals))) = (c.proto.data.code.upgrade(), c.upvals.first()) else {
            return Value::None;
        };
        let cells = c.upvals[1..].to_vec();
        let closure = if cells.is_empty() { None } else { Some(Value::tuple(cells)) };
        let code = Value::Obj(crate::bytecode::Code::object(&code));
        self.make_function_in(globals.clone(), code, closure, None, None, None).unwrap_or(Value::None)
    }

    /// A frame moved onto its debugging twin holds the twin closure in an opaque object.
    fn new_closure_in(&mut self, _parent: &Closure<Self>, c: Closure<Self>) -> Value {
        if c.proto.data.ir && !c.proto.data.twin {
            return self.new_closure(c);
        }
        crate::builtins::native::new_opaque(&self.types.object.clone(), c)
    }

    #[inline(always)]
    fn callee(v: &Value) -> Callee<'_, Self> {
        let Value::Obj(o) = v else { return Callee::Other };
        match &o.kind {
            Kind::Function(f) => {
                if super::debugged() && !f.code.borrow().shared.seen.get() {
                    return Callee::Other;
                }
                let c = if monitored() { f.shared.traced_direct(f) } else { f.shared.direct(f) };
                match c {
                    Some(c) => Callee::Closure(c),
                    None => Callee::Other,
                }
            }
            Kind::Native(_) => Callee::Native,
            // SAFETY: the box behind the cell lives as long as `v`; nothing replaces it.
            Kind::Opaque(cell) => match unsafe { &*cell.as_ptr() }.downcast_ref::<Closure<Interp>>() {
                Some(c) => Callee::Closure(c),
                None => Callee::Other,
            },
            _ => Callee::Other,
        }
    }

    fn call_native(&mut self, th: &mut Th, call: NativeCall) -> Result<NativeRet, Value> {
        let f = th.slot(call.func).clone();
        let Value::Obj(fo) = &f else { unreachable!("natives are objects") };
        let Kind::Native(nd) = &fo.kind else { unreachable!("call_native on a non-native") };
        self.drain_pending();
        if self.mon.active {
            let args: Vec<Value> = th.slots_mut(call.first(), call.nargs).iter_mut().map(std::mem::take).collect();
            return self.native_monitored(th, &f, args, |it, a| (nd.f)(it, a, &[])).map(|_| NativeRet::Return(1));
        }
        // The arguments stay in the call window: code the native runs uses other threads, so
        // nothing moves this thread's registers meanwhile; the return clears them.
        let v = (nd.f)(self, th.args(&call), &[]).map_err(err)?;
        th.push(v);
        self.after_native_call().map_err(err)?;
        Ok(NativeRet::Return(1))
    }

    fn call_other(&mut self, th: &mut Th, call: NativeCall) -> Result<CallOther, Value> {
        let f = th.slot(call.func).clone();
        if let Value::Obj(fo) = &f {
            if Obj::ptr_eq(fo, &self.no_self) {
                // `CALL_METHOD` of a plain attribute: drop the marker and call the attribute.
                let first = call.first();
                let n = call.nargs;
                let s = th.slots_mut(first, n);
                s.rotate_left(1);
                let attr = std::mem::take(&mut s[n - 1]);
                th.set_top(first + n - 1);
                th.set_callee(&call, attr);
                return Ok(CallOther::Retry { nargs: n - 1 });
            }
            if let Kind::Method(m, this) = &fo.kind {
                if let Value::Obj(mo) = m {
                    if let Kind::Function(mf) = &mo.kind {
                        if mf.shared.direct(mf).is_some() {
                            // A bound method of a shared function: call the function with the
                            // instance as argument 0.
                            let first = call.first();
                            let n = call.nargs;
                            th.set_top(first + n + 1);
                            let s = th.slots_mut(first, n + 1);
                            s[..=n].rotate_right(1);
                            s[0] = this.clone();
                            th.set_callee(&call, m.clone());
                            return Ok(CallOther::Retry { nargs: n + 1 });
                        }
                    }
                }
            }
        }
        let args: Vec<Value> = th.slots_mut(call.first(), call.nargs).iter_mut().map(std::mem::take).collect();
        self.drain_pending();
        if self.mon.active {
            let g = f.clone();
            return self.native_monitored(th, &f, args, move |it, a| it.call(&g, a.to_vec(), Vec::new())).map(|_| CallOther::Return(1));
        }
        let v = self.call(&f, args, Vec::new()).map_err(err)?;
        th.push(v);
        self.after_native_call().map_err(err)?;
        Ok(CallOther::Return(1))
    }

    fn bind_args(&mut self, th: &mut Th, c: &Closure<Self>, call: NativeCall) -> Result<(), Value> {
        let f = th.slot(call.func).clone();
        let Value::Obj(fo) = &f else {
            // `call_closure` from `run_closure`: the parameters are bound already.
            return Ok(());
        };
        let Kind::Function(func) = &fo.kind else { return Ok(()) };
        let np = c.proto.nparams as usize;
        let args: Vec<Value> = th.slots_mut(call.first(), call.nargs).iter_mut().map(std::mem::take).collect();
        let code = func.code.borrow().clone();
        let mut locals = std::mem::take(&mut self.sh.bind_buf);
        locals.clear();
        locals.resize(code.varnames.len().max(np), None);
        let r = self.bind_into(func, &code, args, Vec::new(), &mut locals);
        if let Err(e) = r {
            self.sh.bind_buf = locals;
            return Err(err(e));
        }
        let first = call.first();
        th.set_top(first + np);
        for (k, v) in locals.drain(..np).enumerate() {
            th.set_slot(first + k, v.unwrap_or_default());
        }
        self.sh.bind_buf = locals;
        Ok(())
    }

    const DEFAULTS: bool = true;

    #[inline(always)]
    fn fill_defaults(f: &Value, params: &mut [Value]) -> bool {
        let Value::Obj(fo) = f else { return false };
        let Kind::Function(func) = &fo.kind else { return false };
        let Ok(d) = func.defaults.try_borrow() else { return false };
        let Some(from) = d.len().checked_sub(params.len()) else { return false };
        for (p, v) in params.iter_mut().zip(&d[from..]) {
            *p = v.clone();
        }
        true
    }

    fn ext_suspends(insn: &Insn) -> bool {
        insn.opcode() == YIELD
    }

    fn ext_len(op: u8, _word: u32) -> usize {
        super::ext::ext_len(op)
    }

    fn ext(&mut self, th: &mut Th, cx: ExtCtx<'_, Self>) -> Result<ExtFlow<Value>, Value> {
        let dead = if cx.proto.data.dead.is_empty() { None } else { cx.proto.data.dead_at(cx.pc) };
        let r = self.run_ext(th, cx);
        if let (Some(regs), Ok(_)) = (dead, &r) {
            self.clear_regs(th, regs);
        }
        r
    }

    fn vm_error(&mut self, e: VmError<'_, Value>) -> Value {
        let o = match e {
            VmError::StackOverflow => self.new_exc_str("RecursionError", "maximum recursion depth exceeded"),
            VmError::NotCallable(v) => {
                let t = self.type_name_of(v);
                self.new_exc_str("TypeError", &format!("'{}' object is not callable", t))
            }
            VmError::ForLoop(..) => self.new_exc_str("TypeError", "'for' loop operand is not a number"),
            VmError::YieldOutside => self.new_exc_str("RuntimeError", "yield outside generator context"),
            VmError::BadOp(op) => self.new_exc_str("SystemError", &format!("bad shared opcode {op}")),
            VmError::OutOfTicks(message) => self.new_exc_str("RuntimeError", message),
        };
        Value::Obj(o)
    }

    fn throw_at(&mut self, exc: &mut Value, at: Site<'_, Self>) {
        let Value::Obj(e) = exc else { return };
        if at.raised {
            let e2 = self.supersede_by_interrupt(e.clone());
            if !Obj::ptr_eq(&e2, e) {
                *exc = Value::Obj(e2);
            }
            let Value::Obj(e) = &*exc else { return };
            let e = e.clone();
            self.link_context(&e);
            if std::mem::replace(&mut self.no_tb, false) {
                if at.proto.data.twin {
                    self.shared_raise(&at, &e, true);
                }
                return;
            }
        }
        let Value::Obj(e) = &*exc else { return };
        let Some(code) = at.proto.data.code.upgrade() else { return };
        let lasti = at.proto.data.legacy_pc(at.pc);
        let entry = TbEntry {
            file: code.filename.clone(),
            line: code.line_at(lasti),
            lasti: lasti as u32,
            name: code.name.clone(),
            code: code.clone(),
            globals: globals_of(at.closure),
            frame: None,
        };
        if let Kind::Exception(d) = &e.kind {
            d.borrow_mut().tb.push(entry);
        }
        if at.proto.data.twin {
            let e = e.clone();
            self.shared_raise(&at, &e, false);
        }
    }

    const DEBUG_TRAP: Option<u32> = Some(super::trace::TRAP_WORD);

    fn twin_data(p: &lumen_vm::bytecode::Proto<Self>, map: &[usize]) -> PyProto {
        super::trace::twin_data(p, map)
    }

    fn debug_trap_at(p: &lumen_vm::bytecode::Proto<Self>, pc: usize) -> bool {
        super::trace::trap_at(p, pc)
    }

    #[inline(always)]
    fn debug_slot(&mut self) -> Option<&mut lumen_vm::bytecode::debug::DebugSlot<Self>> {
        Some(&mut self.sh.debug)
    }

    fn debug_repr(&mut self, v: &Value) -> String {
        if matches!(v, Value::Unbound) {
            return String::from("<unbound>");
        }
        self.repr_of(v).unwrap_or_else(|_| String::from("?"))
    }

    const UNWIND_HOOK: bool = true;

    fn frame_unwind(&mut self, th: &mut Th, exc: &Value) {
        if th.frames().next().is_some_and(|f| f.proto.data.twin) {
            self.shared_unwind(th, exc);
        }
    }

    fn safepoint(&mut self, _th: &mut Th) -> Result<(), Value> {
        self.preempt();
        self.poll().map_err(err)
    }
}

fn native_data(f: &Value) -> Option<&NativeData> {
    let Value::Obj(o) = f else { return None };
    match &o.kind {
        Kind::Native(nd) => Some(nd),
        _ => None,
    }
}

impl Interp {
    /// Where in the call window of `f` with `args` the native is that it calls. `CALL_METHOD` of a
    /// plain attribute (`math.sqrt(x)`) has it as argument 0.
    #[inline]
    fn native_at(&self, f: &Value, args: &[Value]) -> Option<usize> {
        let Value::Obj(o) = f else { return None };
        match &o.kind {
            Kind::Native(_) => Some(0),
            _ if Obj::ptr_eq(o, &self.no_self) => native_data(args.first()?).map(|_| 1),
            _ => None,
        }
    }

    /// Clear the stack registers the instruction in progress consumes for good
    /// ([`PyProto::dead`]), so what they held is dropped where CPython drops it.
    fn clear_dead(&mut self, th: &mut Th) {
        let Some(f) = th.frames().next() else { return };
        if f.proto.data.dead.is_empty() {
            return;
        }
        let start = f.proto.insn_start(f.pc.saturating_sub(1));
        if let Some(regs) = f.proto.data.dead_at(start) {
            self.clear_regs(th, regs);
        }
    }

    fn clear_regs(&mut self, th: &mut Th, regs: [u8; 3]) {
        let mut any = false;
        for r in regs {
            if r == 255 {
                continue;
            }
            if let Some(s) = th.frame_reg_mut(0, r as usize) {
                if matches!(s, Value::Obj(_)) {
                    drop(std::mem::take(s));
                    any = true;
                }
            }
        }
        if any {
            self.drain_pending();
        }
    }
}

/// `Lang::JIT_RESOLVE`: the closure native code calls directly for the value at `v` (as
/// [`Lang::callee`] finds it), or null.
#[cfg(feature = "jit")]
unsafe extern "C" fn resolve_direct(v: *const u8) -> *const u8 {
    match Interp::callee(&*(v as *const Value)) {
        Callee::Closure(c) => c as *const Closure<Interp> as *const u8,
        _ => std::ptr::null(),
    }
}
