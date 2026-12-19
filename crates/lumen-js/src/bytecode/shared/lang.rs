//! `impl Lang for JsLang`: the JS semantics of the shared loop's hooks, and the extension ops.

use std::cell::Cell;

#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{
    CallSpec, ElemSpec, ExtJit, IcFieldSpec, Int32Op, JitMode, JitSpec, PackFns, RcSpec, Truth,
};
use lumen_vm::bytecode::{
    ArithOp, CallOther, Callee, CmpOp, ExtCtx, ExtFlow, FoldUses, FrameEntry, Insn, Lang, MathCall, Moved, NativeCall,
    NativeRet, Thread, VmError,
};

use super::translate::{ext, Data, Mark, BIT_KINDS};
use crate::bytecode::{IcState, UpdKind};
use crate::interpreter::{Abrupt, Interp};
use crate::value::Value;

/// The interpreter as the shared loop's language. `repr(transparent)`: a `&mut Interp` is a
/// `&mut JsLang`.
#[repr(transparent)]
pub struct JsLang(pub(crate) Interp);

pub(crate) type JsThread = Thread<JsLang>;

impl JsLang {
    #[inline(always)]
    pub(crate) fn of(i: &mut Interp) -> &mut JsLang {
        // SAFETY: `repr(transparent)` over `Interp`.
        unsafe { &mut *(i as *mut Interp as *mut JsLang) }
    }

    /// The thrown value of `a`; a non-throw completion is parked in the state and travels as
    /// the uncatchable `Empty`.
    #[cold]
    pub(crate) fn abrupt(&mut self, a: Abrupt) -> Value {
        match a {
            Abrupt::Throw(v) => v,
            other => {
                self.0.vm_shared.abrupt = Some(other);
                Value::Empty
            }
        }
    }

    pub(crate) fn lift<T>(&mut self, r: Result<T, Abrupt>) -> Result<T, Value> {
        r.map_err(|a| self.abrupt(a))
    }

    /// The chunk name of a field key constant (see `translate::T::name_key`).
    pub(crate) fn field_name(&self, key: &Value) -> std::rc::Rc<str> {
        self.field_name_ref(key).into_owned()
    }

    /// A field key is a name index of the frame's chunk, or the text itself in code that Lumen IR wrote.
    #[inline(always)]
    fn field_name_ref<'a>(&self, key: &Value) -> std::borrow::Cow<'a, std::rc::Rc<str>> {
        match key {
            Value::Num(n) => {
                let f = self.0.vm_shared.frames.last().expect("a JS frame runs");
                // SAFETY: the frame's chunk is alive while the frame runs, and its names never change.
                std::borrow::Cow::Borrowed(unsafe { &(&*f.chunk).names[*n as usize] })
            }
            Value::Str(s) => std::borrow::Cow::Owned(std::rc::Rc::from(s.as_str())),
            _ => unreachable!("field keys are name indices or text"),
        }
    }
}

fn binary_name(op: ArithOp) -> &'static str {
    match op {
        ArithOp::Add => "+",
        ArithOp::Sub => "-",
        ArithOp::Mul => "*",
        ArithOp::Div => "/",
        ArithOp::Mod => "%",
        ArithOp::IDiv => "//",
        ArithOp::Pow => "**",
    }
}

fn cmp_name(op: CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "===",
        CmpOp::Ne => "!==",
        CmpOp::Lt => "<",
        CmpOp::Le => "<=",
        CmpOp::Gt => ">",
        CmpOp::Ge => ">=",
    }
}

/// `===` (never calls back).
#[inline]
pub(crate) fn strict_equals(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Num(x), Value::Num(y)) => x == y,
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Sym(x), Value::Sym(y)) => x.id == y.id,
        (Value::Obj(x), Value::Obj(y)) => crate::value::Gc::ptr_eq(x, y),
        _ => false,
    }
}

impl Lang for JsLang {
    type Value = Value;
    type Ic = IcState;
    type ProtoData = Data;

    // `===`: undefined and null are units, booleans, numbers and objects compare by payload,
    // and no two values of different tags are equal. Strings, BigInts and symbols compare by
    // content: the helper's.
    #[cfg(feature = "jit")]
    const JIT_EQ: Option<lumen_vm::bytecode::jit::EqSpec> = Some(lumen_vm::bytecode::jit::EqSpec {
        identity: 1 << 3 | 1 << 4 | 1 << 8,
        unit: 1 << 0 | 1 << 2,
        distinct: 0x1ff,
    });

    const DYNAMIC_NUMBER_PARAMS: bool = true;
    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = Some(JitSpec {
        num_tag: 4,
        nil_tag: 0,
        // Undefined, Empty, Null, Bool, Num.
        trivial: 0b1_1111,
        truth: &[
            Truth::False,
            Truth::False,
            Truth::False,
            Truth::Bool,
            Truth::NonzeroNotNan,
            Truth::Slow,
            Truth::Slow,
            Truth::True,
            Truth::Slow,
        ],
        ieee: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div],
        // Strings (`StrCore`) and objects (`Gc`) count in a saturating `u32` at the start of
        // their allocation; symbols and BigInts are `Rc`s (released by helpers).
        rc: Some(RcSpec {
            tags: 1 << 6 | 1 << 8,
            offset: 0,
            wide: false,
            sticky: true,
        }),
        cell: None,
        call: Some(CallSpec {
            tag: 8,
            kind: None,
            closure: || 0,
        }),
        int_tag: None,
        num_ints: true,
        int_div: None,
        float_mod: Some(lumen_vm::bytecode::jit::FloatMod::Fmod),
        vector: None,
    });

    #[cfg(feature = "jit")]
    fn jit_mode(&self) -> JitMode {
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *OFF.get_or_init(|| std::env::var_os("LUMEN_NO_JIT").is_some()) {
            return JitMode::Off;
        }
        match self.0.jit_mode {
            crate::JitMode::Disabled => JitMode::Off,
            crate::JitMode::Eager => JitMode::Eager,
            crate::JitMode::Hot => JitMode::from_env(),
        }
    }

    const CALL_RECEIVER: bool = true;
    #[cfg(feature = "jit")]
    const KIND_FEEDBACK: bool = true;

    #[cfg(feature = "jit")]
    fn jit_ext_reads(_: &lumen_vm::bytecode::Proto<Self>, insn: &Insn) -> Option<[(u8, u8); 2]> {
        const NONE: (u8, u8) = (0, 0);
        let (b, c) = (insn.b() as u8, insn.c() as u8);
        Some(match insn.opcode() {
            ext::LOOSE_EQ | ext::LOOSE_NE => [(b, 1), (c, 1)],
            op if (ext::BIT..ext::BIT_END).contains(&op) => [(b, 1), (c, 1)],
            ext::NEW_PREP => [(insn.a() as u8, b.saturating_add(1)), NONE],
            _ => return None,
        })
    }

    #[cfg(feature = "jit")]
    fn jit_ext(insn: &Insn) -> ExtJit {
        let (a, b, c) = (insn.a() as u8, insn.b() as u8, insn.c() as u8);
        match insn.opcode() {
            ext::NEW_PREP => ExtJit::LeafBranch {
                writes: match b as u16 + 2 {
                    0 => None,
                    n => Some((a, n.min(255 - a as u16) as u8)),
                },
                leaf: super::ext::new_leaf,
                branch: insn.aux2 as usize,
                idle: None,
            },
            ext::LOOSE_EQ | ext::LOOSE_NE => {
                const BIT: fn(u8) -> u64 = |t| 1 << t;
                // Value tags: Bool, Num, Sym, Obj compare by payload; Undefined and Null alike,
                // unless an object can equal them too.
                let nullish = BIT(0) | BIT(2);
                let dda = super::HTML_DDA.load(std::sync::atomic::Ordering::Relaxed);
                ExtJit::Equal {
                    dst: a,
                    x: b,
                    y: c,
                    negate: insn.opcode() == ext::LOOSE_NE,
                    identity: BIT(3) | BIT(4) | BIT(7) | BIT(8) | if dda { nullish } else { 0 },
                    alike: if dda { 0 } else { nullish },
                }
            }
            op if (ext::BIT..ext::BIT_END).contains(&op) => {
                const OPS: [Int32Op; 6] = [Int32Op::And, Int32Op::Or, Int32Op::Xor, Int32Op::Shl, Int32Op::Shr, Int32Op::UShr];
                ExtJit::Int32 { op: OPS[(op - ext::BIT) as usize], dst: a, x: b, y: c }
            }
            op if (ext::IR..ext::IR_END).contains(&op) => crate::ir::runtime::jit(insn),
            _ => ExtJit::Deopt,
        }
    }

    #[inline(always)]
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_num(n: f64) -> Value {
        Value::Num(n)
    }
    #[inline(always)]
    fn from_bool(b: bool) -> Value {
        Value::Bool(b)
    }
    #[inline(always)]
    fn trivial(v: &Value) -> bool {
        matches!(v, Value::Undefined | Value::Empty | Value::Null | Value::Bool(_) | Value::Num(_))
    }
    #[inline(always)]
    fn is_nil(v: &Value) -> bool {
        matches!(v, Value::Undefined)
    }

    #[inline(always)]
    fn arith_num(op: ArithOp, a: f64, b: f64) -> Option<f64> {
        Some(match op {
            ArithOp::Add => a + b,
            ArithOp::Sub => a - b,
            ArithOp::Mul => a * b,
            ArithOp::Div => a / b,
            ArithOp::Mod => crate::eval::js_mod(a, b),
            ArithOp::IDiv | ArithOp::Pow => return None,
        })
    }

    fn add_borrowed(
        p: &lumen_vm::bytecode::Proto<Self>,
        after: usize,
        a: &Value,
        b: &Value,
    ) -> Option<Value> {
        let joined = match (a, b) {
            (Value::Str(x), Value::Str(y)) if x.len() + y.len() <= crate::interpreter::MAX_STR_LEN => {
                crate::lstr::LStr::concat_all(&[x, y])
            }
            // The bytecode for ++ and unary numeric conversion also
            // uses Add. Those sites must first coerce a string to a number.
            (Value::Str(s), Value::Num(n)) if p.data.mark(after).is_none() => s.concat_integer(*n, true),
            (Value::Num(n), Value::Str(s)) if p.data.mark(after).is_none() => s.concat_integer(*n, false),
            _ => None,
        };
        joined.map(Value::Str)
    }

    fn arith_slow(&mut self, th: &mut JsThread, op: ArithOp, a: Value, b: Value) -> Result<Value, Value> {
        let mark = th.frames().next().and_then(|f| f.proto.data.mark(f.pc));
        if let Some(m) = mark {
            let kind = match m {
                Mark::Inc => UpdKind::PreInc,
                Mark::Dec => UpdKind::PreDec,
            };
            let r = crate::bytecode::step_value(&mut self.0, kind, a, |_, _| Ok(()));
            return self.lift(r).map(|v| v.unwrap_or_default());
        }
        let r = self.0.binary(binary_name(op), a, b);
        self.lift(r)
    }

    fn neg_slow(&mut self, _: &mut JsThread, a: Value) -> Result<Value, Value> {
        let r = crate::native_ops::unary(&mut self.0, "-", a);
        self.lift(r)
    }

    #[inline]
    fn compare_fast(op: CmpOp, a: &Value, b: &Value) -> Option<bool> {
        match op {
            CmpOp::Eq => Some(strict_equals(a, b)),
            CmpOp::Ne => Some(!strict_equals(a, b)),
            _ => None,
        }
    }

    fn compare_slow(&mut self, _: &mut JsThread, op: CmpOp, a: Value, b: Value) -> Result<Value, Value> {
        let r = self.0.binary(cmp_name(op), a, b);
        self.lift(r)
    }

    fn compare_truth_slow(&mut self, th: &mut JsThread, op: CmpOp, a: Value, b: Value) -> Result<bool, Value> {
        let v = self.compare_slow(th, op, a, b)?;
        Ok(self.0.to_boolean(&v))
    }

    #[inline(always)]
    fn truthy(v: &Value) -> Option<bool> {
        Some(match v {
            Value::Undefined | Value::Empty | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(s) => !s.is_empty(),
            Value::Sym(_) => true,
            // The [[IsHTMLDDA]] objects are never `ic_plain`.
            Value::Obj(o) => match o.try_borrow() {
                Ok(b) if b.ic_plain.get() => true,
                _ => return None,
            },
            Value::BigInt(_) => return None,
        })
    }

    fn truthy_slow(&mut self, _: &mut JsThread, v: Value) -> Result<bool, Value> {
        Ok(self.0.to_boolean(&v))
    }

    fn len_slow(&mut self, _: &mut JsThread, v: Value) -> Result<Value, Value> {
        let r = self.0.get_member(&v, "length");
        self.lift(r)
    }

    fn concat(&mut self, th: &mut JsThread, first: usize, n: usize) -> Result<Value, Value> {
        let mut parts = Vec::with_capacity(n);
        for k in 0..n {
            parts.push(match th.slot(first + k).clone() {
                Value::Str(s) => s,
                other => {
                    let r = self.0.to_string(&other);
                    self.lift(r)?
                }
            });
        }
        if parts.iter().map(|p| p.len()).sum::<usize>() > crate::interpreter::MAX_STR_LEN {
            let e = self.0.throw("RangeError", "Invalid string length");
            return Err(self.abrupt(e));
        }
        let refs: Vec<&crate::lstr::LStr> = parts.iter().collect();
        match crate::lstr::LStr::concat_all(&refs) {
            Some(s) => Ok(Value::Str(s)),
            None => {
                let mut joined = parts[0].clone();
                for p in &parts[1..] { joined = crate::lstr::LStr::join(&joined, p); }
                Ok(Value::Str(joined))
            }
        }
    }

    #[inline]
    fn get_index_fast(&mut self, obj: &Value, key: &Value) -> Option<Value> {
        match (obj, key) {
            (Value::Obj(o), Value::Num(n)) => match self.0.elem_hit(o, *n) {
                Some(v) => Some(v),
                None => self.0.fast_get_elem(o, *n),
            },
            (Value::Str(s), Value::Num(n)) => {
                crate::bytecode::str_index_fast(s, *n).or_else(|| crate::bytecode::str_index_units(&mut self.0, s, *n))
            }
            (Value::Obj(o), Value::Str(k)) => self.0.fast_get_str(o, k),
            _ => None,
        }
    }

    fn get_index_slow(&mut self, _: &mut JsThread, obj: Value, key: Value) -> Result<Value, Value> {
        if matches!(obj, Value::Undefined | Value::Null) {
            let msg = self.0.null_read_message(&obj, Some(&key));
            let e = self.0.throw("TypeError", msg);
            return Err(self.abrupt(e));
        }
        let r = self.0.get_elem_slow(&obj, &key);
        self.lift(r)
    }

    #[inline]
    fn set_index_fast(&mut self, obj: &Value, key: &Value, val: &Value) -> bool {
        match (obj, key) {
            (Value::Obj(o), Value::Num(n)) => self.0.fast_set_elem(o, *n, val.clone()).is_ok(),
            (Value::Obj(o), Value::Str(k)) => self.0.fast_set_str(o, k, val.clone()).is_ok(),
            _ => false,
        }
    }

    fn set_index_slow(&mut self, _: &mut JsThread, obj: Value, key: Value, val: Value) -> Result<(), Value> {
        let r = self.0.set_elem_slow(&obj, &key, val);
        self.lift(r)
    }

    #[inline(always)]
    fn get_field_fast(&mut self, obj: &Value, name: &Value, ic: &Cell<IcState>) -> Option<Value> {
        match obj {
            Value::Obj(_) => Interp::ic_data_hit(obj, ic),
            Value::Str(_) => self.0.ic_string_proto_hit(&**self.field_name_ref(name), ic),
            _ => None,
        }
    }

    fn get_field_slow(&mut self, _: &mut JsThread, obj: Value, name: &Value, ic: &Cell<IcState>) -> Result<Value, Value> {
        let name = self.field_name(name);
        let r = self.0.get_prop_ic(&obj, &name, ic);
        self.lift(r)
    }

    #[inline]
    fn set_field_fast(&mut self, obj: &Value, name: &Value, val: &Value, ic: &Cell<IcState>) -> bool {
        match obj {
            Value::Obj(o) => {
                Interp::ic_set_hit(o, val, ic) || {
                    let name = self.field_name_ref(name);
                    self.0.try_ic_set(o, &name, val, ic)
                }
            }
            _ => false,
        }
    }

    fn set_field_slow(
        &mut self,
        _: &mut JsThread,
        obj: Value,
        name: &Value,
        val: Value,
        ic: &Cell<IcState>,
    ) -> Result<(), Value> {
        let name = self.field_name(name);
        let r = self.0.set_prop_ic(&obj, &name, val, ic);
        self.lift(r)
    }

    fn get_global_slow(&mut self, _: &mut JsThread, name: &Value, _: &Cell<IcState>) -> Result<Value, Value> {
        let name = self.field_name(name);
        let env = crate::interpreter::Env::clone(&self.0.vm_shared.frames.last().expect("a JS frame runs").env);
        let r = self.0.get_var(&name, &env);
        self.lift(r)
    }

    fn set_global_slow(&mut self, _: &mut JsThread, name: &Value, val: Value, _: &Cell<IcState>) -> Result<(), Value> {
        let name = self.field_name(name);
        let env = crate::interpreter::Env::clone(&self.0.vm_shared.frames.last().expect("a JS frame runs").env);
        let r = self.0.assign_var(&name, val, &env);
        self.lift(r)
    }

    // Code that Lumen IR wrote reads and stores globals by the place of their op in its chunk.
    #[inline]
    fn get_global_fast_in(&mut self, cl: &lumen_vm::bytecode::Closure<Self>, name: &Value, ic: &Cell<IcState>) -> Option<Value> {
        let Value::Num(op) = name else { return self.get_global_fast(name, ic) };
        let chunk = cl.proto.data.chunk();
        let (_, c) = chunk.name_op(*op as usize);
        let f = self.0.vm_shared.frames.last()?;
        chunk.name_ic_hit(&self.0, &f.env, c)
    }

    fn get_global_slow_in(
        &mut self,
        th: &mut JsThread,
        cl: &lumen_vm::bytecode::Closure<Self>,
        name: &Value,
        ic: &Cell<IcState>,
    ) -> Result<Value, Value> {
        let Value::Num(op) = name else { return self.get_global_slow(th, name, ic) };
        let chunk = cl.proto.data.chunk();
        let (n, c) = chunk.name_op(*op as usize);
        let env = crate::interpreter::Env::clone(&self.0.vm_shared.frames.last().expect("a JS frame runs").env);
        let r = chunk.load_name_ic(&mut self.0, &env, n, c);
        self.lift(r)
    }

    #[inline]
    fn set_global_fast_in(
        &mut self,
        cl: &lumen_vm::bytecode::Closure<Self>,
        name: &Value,
        val: &Value,
        _: &Cell<IcState>,
    ) -> bool {
        let Value::Num(op) = name else { return false };
        let chunk = cl.proto.data.chunk();
        let (_, c) = chunk.name_op(*op as usize);
        let Some(f) = self.0.vm_shared.frames.last() else { return false };
        chunk.store_name_hit(&self.0, &f.env, c, val.clone()).is_ok()
    }

    fn set_global_slow_in(
        &mut self,
        th: &mut JsThread,
        cl: &lumen_vm::bytecode::Closure<Self>,
        name: &Value,
        val: Value,
        ic: &Cell<IcState>,
    ) -> Result<(), Value> {
        let Value::Num(op) = name else { return self.set_global_slow(th, name, val, ic) };
        let chunk = cl.proto.data.chunk();
        let (n, c) = chunk.name_op(*op as usize);
        let env = crate::interpreter::Env::clone(&self.0.vm_shared.frames.last().expect("a JS frame runs").env);
        let val = match initialize_binding(&env, chunk.name_text(n), val) {
            Ok(()) => return Ok(()),
            Err(v) => v,
        };
        let r = chunk.store_name_ic(&mut self.0, &env, n, c, val);
        self.lift(r)
    }

    fn new_cell(&mut self, v: Value) -> Value {
        let cell = crate::value::Object::new_bare(None);
        cell.borrow_mut().call = crate::value::Callable::Cell(crate::value::PackedValue::pack(v));
        Value::Obj(cell)
    }
    #[inline]
    fn cell_get(cell: &Value) -> Value {
        let Value::Obj(o) = cell else { return Value::Undefined };
        match &o.borrow().call {
            crate::value::Callable::Cell(v) => v.unpack(),
            _ => Value::Undefined,
        }
    }
    #[inline]
    fn cell_set(cell: &Value, v: Value) {
        let Value::Obj(o) = cell else { return };
        let old = match &mut o.borrow_mut().call {
            crate::value::Callable::Cell(slot) => std::mem::replace(slot, crate::value::PackedValue::pack(v)),
            _ => return,
        };
        drop(old);
    }
    fn new_closure(&mut self, c: lumen_vm::bytecode::Closure<Self>) -> Value {
        super::function_object(&mut self.0, c)
    }

    #[inline]
    fn callee(v: &Value) -> Callee<'_, Self> {
        if let Value::Obj(o) = v {
            if let Some(c) = super::direct_closure(o) {
                return Callee::Closure(c);
            }
        }
        Callee::Other
    }

    fn call_other(&mut self, th: &mut JsThread, call: NativeCall) -> Result<CallOther, Value> {
        let callee = th.slot(call.func);
        let this = th.slot(call.func - 1).clone();
        let site = th.frames().next().and_then(|f| Some((f.proto.data.call_site(f.pc.checked_sub(1)?)?, f.proto.data.chunk)));
        if let Some((jpc, _)) = site {
            self.0.cur_site = crate::interpreter::frames::SITE_PC | jpc as u32;
        }
        let leaf = self.0.leaf_native(callee);
        // `f.call(receiver, ...args)` of a function with a frame runs `f` in a frame of this
        // thread, as a direct call would, instead of nesting a run of the VM under the native.
        if leaf.is_some_and(|f| f as usize == crate::builtins::function_proto::nf_function_call as crate::value::NativeFn as usize) {
            if let Value::Obj(target) = &this {
                if super::direct_closure(target).is_some() {
                    let (first, n) = (call.first(), call.nargs);
                    let receiver = if n > 0 { th.slot(first).clone() } else { Value::Undefined };
                    for k in 1..n {
                        let v = th.slot(first + k).clone();
                        th.set_slot(first + k - 1, v);
                    }
                    if n > 0 { th.set_slot(first + n - 1, Value::Undefined); }
                    th.set_callee(&call, this);
                    th.window_mut(call.func - 1, call.func)[0] = receiver;
                    return Ok(CallOther::Retry { nargs: n.saturating_sub(1) });
                }
            }
        }
        // Consult the actual callee on each invocation, including at a JIT call site.
        // The native wrapper knows its argument layouts even for an aliased op.
        let result = if let Some(f) = leaf {
            self.0.call_native_fast(f, this, th.args(&call))
        } else {
            self.0.call(callee.clone(), this, th.args(&call))
        };
        match result {
            Ok(v) => {
                th.push(v);
                Ok(CallOther::Return(1))
            }
            Err(e) => {
                let e = match site {
                    // SAFETY: the chunk owns the running prototype.
                    Some((jpc, chunk)) => crate::bytecode::call_error(&mut self.0, unsafe { &*chunk }, jpc, callee, e),
                    None => e,
                };
                Err(self.abrupt(e))
            }
        }
    }

    const FRAME_HOOKS: bool = true;

    const DIRECT_LEAVES: bool = true;

    #[inline]
    fn direct_leaf(
        &mut self,
        closure: &lumen_vm::bytecode::Closure<Self>,
        callee: &Value,
        args: &[Value],
        budget: lumen_vm::bytecode::CallBudget,
    ) -> Option<(Value, u32)> {
        let i = &mut self.0;
        let data = &closure.proto.data;
        // A normal direct entry first establishes the function flags. The
        // direct callee lookup has already checked realms and reflection.
        let flags = data.fn_flags.get();
        if flags & super::translate::FN_PLAIN == 0
            || i.vm_shared.construct_next || i.vm_shared.debug.attached() || i.cpu_prof.is_some()
            || i.depth + 1 >= i.depth_limit || i.depth >= i.max_depth
        {
            return None;
        }
        #[cfg(feature = "profiler")]
        if i.call_trace.is_some() {
            return None;
        }
        let chunk = data.chunk();
        if chunk.uses_this() {
            return None;
        }
        let params = chunk.n_params.min(chunk.n_slots);
        let depth = (i.depth_limit - i.depth - 1).min(i.max_depth - i.depth);
        let budget = budget.limit(i.leaf_ticks_left(), depth);
        let result = lumen_vm::bytecode::NumericLeaf::direct_in(&closure.proto, params, args, budget, |_| false)?;
        if flags & super::translate::FN_ARROW == 0 && !i.class_info.is_empty() {
            let Value::Obj(o) = callee else { return None };
            if i.class_info.contains_key(&(crate::value::Gc::as_ptr(o) as usize)) {
                return None;
            }
        }
        i.try_leaf_ticks(result.1).then_some(result)
    }

    #[inline]
    fn frame_enter(&mut self, th: &mut JsThread, at: FrameEntry) -> Result<(), Value> {
        let r = super::enter_direct(&mut self.0, th, at);
        self.lift(r)
    }

    #[inline]
    fn frame_leave(&mut self, th: &mut JsThread, ret: Option<(usize, usize)>) {
        super::leave_direct(&mut self.0, th, ret);
    }

    #[inline]
    fn tail_call_ok(&mut self, _: &JsThread) -> bool {
        super::tail_call_ok(&self.0)
    }

    fn frame_tail(&mut self, th: &mut JsThread, at: FrameEntry) -> Result<(), Value> {
        let r = super::tail_direct(&mut self.0, th, at);
        self.lift(r)
    }

    #[cfg(feature = "jit")]
    const JIT_RESOLVE: Option<unsafe extern "C" fn(*const u8) -> *const u8> = Some(resolve_direct);

    #[cfg(feature = "jit")]
    const JIT_FRAME: Option<lumen_vm::bytecode::jit::FrameLeaves> = Some(lumen_vm::bytecode::jit::FrameLeaves {
        enter: super::native_call::enter_fast,
        leave: super::native_call::leave_fast,
        inline: Some((2, super::native_call::SITE_INLINE)),
    });

    #[cfg(feature = "jit")]
    const CALL_FEEDBACK: bool = true;

    const NATIVE_LEAVES: bool = true;

    #[inline]
    fn native_leaf(&mut self, callee: &Value, receiver: Option<&Value>, args: &[Value]) -> Option<Value> {
        let i = &mut self.0;
        if i.vm_shared.construct_next {
            return None;
        }
        let f = i.leaf_native(callee)?;
        i.try_native_leaf(f, receiver?, args)
    }

    const MATH: bool = true;

    #[inline]
    fn math_call(&self, f: &Value, _: &[Value]) -> Option<MathCall> {
        let Value::Obj(o) = f else { return None };
        let b = o.try_borrow().ok()?;
        let crate::value::Callable::Native(f) = &b.call else { return None };
        crate::builtins::math::math_fn(*f as usize).map(|f| MathCall { f: *f, at: 0 })
    }

    fn ext_target_aux(insn: &Insn) -> Option<usize> {
        match insn.opcode() {
            ext::NEW_PREP => Some(2),
            op if crate::ir::runtime::jumps(op) => Some(1),
            _ => None,
        }
    }

    fn fold_uses(insn: &Insn) -> Option<FoldUses> {
        const NONE: (u8, u8) = (0, 0);
        let (a, b, c) = (insn.a() as u8, insn.b() as u8, insn.c() as u8);
        let (reads, writes) = match insn.opcode() {
            ext::LOOSE_EQ | ext::LOOSE_NE => ([(b, 1), (c, 1)], (a, 1)),
            op if (ext::BIT..ext::BIT_END).contains(&op) => ([(b, 1), (c, 1)], (a, 1)),
            ext::NEW_PREP => ([(a, b.saturating_add(1)), NONE], (a, b.saturating_add(2))),
            _ => return None,
        };
        Some(FoldUses { reads, writes })
    }

    fn fold_ext<'a>(insn: &Insn, reg: &dyn Fn(usize) -> Option<&'a Value>) -> Option<Value> {
        let pair = || Some((reg(insn.b())?, reg(insn.c())?));
        match insn.opcode() {
            ext::LOOSE_EQ | ext::LOOSE_NE => {
                // Only operands that need no conversion.
                let eq = match pair()? {
                    (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
                    (x @ Value::Num(_), y @ Value::Num(_))
                    | (x @ Value::Bool(_), y @ Value::Bool(_))
                    | (x @ Value::Str(_), y @ Value::Str(_)) => strict_equals(x, y),
                    _ => return None,
                };
                Some(Value::Bool(eq != (insn.opcode() == ext::LOOSE_NE)))
            }
            op if (ext::BIT..ext::BIT_END).contains(&op) => match pair()? {
                (Value::Num(x), Value::Num(y)) => Some(Value::Num(BIT_KINDS[(op - ext::BIT) as usize].num(*x, *y))),
                _ => None,
            },
            _ => None,
        }
    }

    fn fold_moved(data: &mut Data, moved: &Moved) {
        data.moved(moved);
    }

    #[cfg(feature = "jit")]
    fn jit_entry_reg(p: &lumen_vm::bytecode::Proto<Self>, r: usize, nargs: usize) -> lumen_vm::bytecode::jit::EntryReg {
        use super::translate::{FN_ARROW, FN_PLAIN, FN_STRICT};
        use lumen_vm::bytecode::jit::EntryReg;
        let flags = p.data.fn_flags.get();
        let chunk = p.data.chunk();
        if flags & FN_PLAIN == 0 {
            return EntryReg::Unknown;
        }
        if r < chunk.n_params {
            return if r < nargs { EntryReg::Arg(r) } else { EntryReg::Nil };
        }
        if r < chunk.n_slots {
            return EntryReg::Nil;
        }
        if r > chunk.n_slots || flags & FN_ARROW != 0 {
            return EntryReg::Unknown;
        }
        // A sloppy function's `this` is its receiver only when that is an object.
        if flags & FN_STRICT != 0 {
            EntryReg::Receiver
        } else {
            EntryReg::ReceiverTagged(8)
        }
    }

    #[cfg(feature = "jit")]
    fn jit_bind(&mut self, callee: &Value, caller: &lumen_vm::bytecode::Proto<Self>, pc: usize) -> [u64; 4] {
        super::native_call::bind_site(&self.0, callee, caller, pc)
    }

    #[inline]
    #[cfg(feature = "jit")]
    fn jit_rebind(&mut self, callee: &Value, words: &mut [u64; 4], _: &lumen_vm::bytecode::Proto<Self>, _: usize) {
        super::native_call::rebind_site(callee, words);
    }

    #[cfg(feature = "jit")]
    fn jit_call_epoch(&self) -> *const u32 {
        super::call_epoch()
    }

    #[cfg(feature = "jit")]
    const JIT_ELEM: Option<ElemSpec> = Some(ElemSpec {
        get: elem_get,
        set_num: Some(elem_set_num),
        get_native: Some(elem_get_native),
        set_num_native: Some(elem_set_num_native),
        words: PackFns::of::<crate::value::JsPack>(),
    });

    #[cfg(feature = "jit")]
    const JIT_FIELD: Option<IcFieldSpec<crate::bytecode::IcState>> = Some(IcFieldSpec {
        get: field_get,
        words: PackFns::of::<crate::value::JsPack>(),
        num: Some(lumen_vm::bytecode::jit::FieldNum { key: length_key, get: length_get }),
        set: Some(lumen_vm::bytecode::jit::FieldSet {
            plain_ref: field_plain_ref,
            plain_put: super::emit::layout::prop_put_plain,
            create: field_create,
        }),
    });

    #[cfg(feature = "jit")]
    const AOT_SLOT_FIELD: Option<lumen_vm::bytecode::jit::LiveSlotFn> = Some(super::emit::layout::live_field);

    #[cfg(feature = "jit")]
    const JIT_SLOT_FIELD: Option<lumen_vm::bytecode::jit::SlotSpec<crate::bytecode::IcState>> = Some(lumen_vm::bytecode::jit::SlotSpec {
        layout: lumen_vm::bytecode::jit::SlotLayout::Word(PackFns::of::<crate::value::JsPack>()),
        class: super::emit::layout::VALUE_CLASS,
        get: None,
        set: Some(field_slot),
    });

    fn call_native(&mut self, _: &mut JsThread, _: NativeCall) -> Result<NativeRet, Value> {
        Err(self.vm_error(VmError::BadOp(lumen_vm::bytecode::Op::Call as u8)))
    }

    fn ext_len(op: u8, _: u32) -> usize {
        if op == ext::NEW_PREP {
            3
        } else {
            2
        }
    }

    fn ext(&mut self, th: &mut JsThread, cx: ExtCtx<'_, Self>) -> Result<ExtFlow<Value>, Value> {
        super::ext::run(self, th, cx)
    }

    const EXT_LEAF: bool = true;

    #[inline(always)]
    unsafe fn ext_leaf(&mut self, _: &lumen_vm::bytecode::Proto<Self>, _: usize, insn: &Insn, regs: *mut Value) -> bool {
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let op = insn.opcode();
        match op {
            ext::LOOSE_EQ | ext::LOOSE_NE => {
                let eq = match (&*regs.add(b), &*regs.add(c)) {
                    (Value::Num(x), Value::Num(y)) => x == y,
                    (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
                    (Value::Undefined | Value::Null, Value::Num(_) | Value::Bool(_))
                    | (Value::Num(_) | Value::Bool(_), Value::Undefined | Value::Null) => false,
                    (Value::Bool(x), Value::Bool(y)) => x == y,
                    _ => return false,
                };
                put_reg(regs.add(a), Value::Bool(eq != (op == ext::LOOSE_NE)));
                true
            }
            op if (ext::BIT..ext::BIT_END).contains(&op) => {
                let (Value::Num(x), Value::Num(y)) = (&*regs.add(b), &*regs.add(c)) else {
                    return false;
                };
                let v = Value::Num(BIT_KINDS[(op - ext::BIT) as usize].num(*x, *y));
                put_reg(regs.add(a), v);
                true
            }
            _ => false,
        }
    }

    fn vm_error(&mut self, e: VmError<'_, Value>) -> Value {
        let a = match e {
            VmError::StackOverflow => self.0.throw("RangeError", "Maximum call stack size exceeded"),
            VmError::NotCallable(_) => self.0.throw("TypeError", "not a function"),
            VmError::ForLoop(..) | VmError::YieldOutside => self.0.throw("TypeError", "invalid operation"),
            VmError::BadOp(op) => self.0.throw("InternalError", format!("shared loop: bad op {op}")),
        };
        self.abrupt(a)
    }

    #[inline]
    fn catchable(exc: &Value) -> bool {
        !matches!(exc, Value::Empty)
    }

    #[inline(always)]
    fn debug_slot(&mut self) -> Option<&mut lumen_vm::bytecode::debug::DebugSlot<Self>> {
        Some(&mut self.0.vm_shared.debug)
    }

    fn debug_repr(&mut self, v: &Value) -> String {
        self.0.console_format(std::slice::from_ref(v)).unwrap_or_else(|| "?".into())
    }

    const SAFEPOINTS: bool = true;

    fn safepoint(&mut self, _: &mut JsThread) -> Result<(), Value> {
        let r = self.0.gc_check();
        self.lift(r)
    }
}

/// The store of a binding that is still in its dead zone initializes it. A declaration does that; code
/// that assigns a variable before its declaration ran reads it first, which fails.
fn initialize_binding(env: &crate::interpreter::Env, name: &str, v: Value) -> Result<(), Value> {
    let mut cur = Some(env.clone());
    while let Some(scope) = cur {
        let mut b = scope.borrow_mut();
        if b.with_obj().is_some() {
            return Err(v);
        }
        if let Some(bd) = b.vars.get_mut(name) {
            if bd.initialized || bd.import {
                return Err(v);
            }
            bd.value = v;
            bd.initialized = true;
            return Ok(());
        }
        let parent = b.parent.clone();
        drop(b);
        cur = parent;
    }
    Err(v)
}

/// Overwrite register `dst`, skipping the drop of a trivial old value.
///
/// # Safety
/// `dst` points to an initialized register.
#[inline(always)]
unsafe fn put_reg(dst: *mut Value, v: Value) {
    if <JsLang as Lang>::trivial(&*dst) {
        std::ptr::write(dst, v);
    } else {
        *dst = v;
    }
}

/// `Lang::JIT_ELEM`: dense elements of plain arrays and ordinary objects (the engine's layout
/// emitters).
#[cfg(feature = "jit")]
fn elem_get(fb: &mut lumen_codegen::FunctionBuilder<'_>, obj: lumen_codegen::Value, idx: lumen_codegen::Value, miss: lumen_codegen::Block) -> lumen_codegen::Value {
    super::emit::layout::elem_get_word(fb, obj, idx, miss)
}

/// `Lang::JIT_FIELD`: the engine's property-IC emitter over the site's cache state.
#[cfg(feature = "jit")]
fn field_get(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    cells: *const Cell<crate::bytecode::IcState>,
    obj: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) -> Option<lumen_codegen::Value> {
    let ic = super::emit::layout::prop_ic_cells(site_cells(cells))?;
    Some(super::emit::layout::prop_word(fb, obj, &ic, miss))
}

/// The site's cache cells (`FieldSet`'s `cells`).
#[cfg(feature = "jit")]
fn site_cells<'a>(cells: *const Cell<crate::bytecode::IcState>) -> &'a [Cell<crate::bytecode::IcState>] {
    // SAFETY: the shared JIT passes a site's first cell; a site owns `IC_WAYS` consecutive cells.
    unsafe { std::slice::from_raw_parts(cells, lumen_vm::bytecode::IC_WAYS) }
}

/// `FieldSet::plain_ref`: the own writable property the site's ways resolve, its value droppable.
#[cfg(feature = "jit")]
fn field_plain_ref(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    cells: *const Cell<crate::bytecode::IcState>,
    obj: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) -> Option<lumen_codegen::Value> {
    let ic = super::emit::layout::prop_ic_cells(site_cells(cells)).filter(|ic| ic.has_own())?;
    Some(super::emit::layout::prop_plain_ref(fb, obj, &ic, miss))
}

/// `JIT_SLOT_FIELD`'s store: the value word of the own writable property the site's ways resolve.
#[cfg(feature = "jit")]
fn field_slot(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    cells: *const Cell<crate::bytecode::IcState>,
    _name: *const u8,
    obj: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) -> Option<lumen_codegen::Value> {
    let ic = super::emit::layout::prop_ic_cells(site_cells(cells)).filter(|ic| ic.has_own())?;
    Some(super::emit::layout::prop_word_ref(fb, obj, &ic, miss))
}
/// `FieldSet::create`: the engine's property creation over the site's creation ways.
#[cfg(feature = "jit")]
fn field_create(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    cells: *const Cell<crate::bytecode::IcState>,
    obj: lumen_codegen::Value,
    word: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) -> bool {
    let ways = super::emit::layout::create_ways(site_cells(cells).iter());
    if ways.is_empty() {
        return false;
    }
    super::emit::layout::prop_create(fb, obj, &ways, word, miss);
    true
}

#[cfg(feature = "jit")]
fn elem_set_num(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    obj: lumen_codegen::Value,
    idx: lumen_codegen::Value,
    n: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) {
    super::emit::layout::elem_set_num(fb, obj, idx, n, miss)
}

/// `ElemSpec::get_native`: the same, and typed arrays through the element window.
#[cfg(feature = "jit")]
fn elem_get_native(fb: &mut lumen_codegen::FunctionBuilder<'_>, obj: lumen_codegen::Value, idx: lumen_codegen::Value, miss: lumen_codegen::Block) -> lumen_codegen::Value {
    super::emit::layout::elem_get_word_native(fb, obj, idx, miss)
}

/// `ElemSpec::set_num_native`: the same, and typed arrays through the element window.
#[cfg(feature = "jit")]
fn elem_set_num_native(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    obj: lumen_codegen::Value,
    idx: lumen_codegen::Value,
    n: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) {
    super::emit::layout::elem_set_num_native(fb, obj, idx, n, miss)
}

/// `Lang::JIT_RESOLVE`: the closure native code calls directly for the value at `v`.
#[cfg(feature = "jit")]
unsafe extern "C" fn resolve_direct(v: *const u8) -> *const u8 {
    match &*(v as *const Value) {
        Value::Obj(o) => super::direct_closure(o).map_or(std::ptr::null(), |c| c as *const _ as *const u8),
        _ => std::ptr::null(),
    }
}

// The IC layouts agree: a JS property site's ways are a shared IC slot's.
const _: () = assert!(lumen_vm::bytecode::IC_WAYS == crate::bytecode::PROP_IC_WAYS);

/// `FieldNum::key`: the key constant names `length`.
#[cfg(feature = "jit")]
fn length_key(proto: *const u8, k: usize) -> bool {
    // SAFETY: the shared JIT passes a prototype of this language.
    let p = unsafe { &*(proto as *const lumen_vm::bytecode::Proto<JsLang>) };
    match p.consts.get(k) {
        Some(Value::Num(n)) => p.data.chunk().names.get(*n as usize).is_some_and(|s| &**s == "length"),
        _ => false,
    }
}

/// `FieldNum::get`: `length` of an array or an all-ASCII string (the engine's layout emitter).
#[cfg(feature = "jit")]
fn length_get(fb: &mut lumen_codegen::FunctionBuilder<'_>, obj: lumen_codegen::Value, miss: lumen_codegen::Block) -> lumen_codegen::Value {
    super::emit::layout::length(fb, obj, miss)
}
