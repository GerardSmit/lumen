//! Truth, equality, ordering, arithmetic and conversion of the dynamic tier.
//! Every decision comes from [`Rules`], hooks or the operand tags.
use crate::math::functions as libm;
use super::*;
use super::number::{converted, trimmed};
use crate::bytecode::{ArithOp, CmpOp};
use alloc::vec;
use core::cmp::Ordering;
use lumen_common::arithmetic::{fmod, trunc_i32_wrapping};

const ADD: u32 = ArithOp::Add as u32;
const SUB: u32 = ArithOp::Sub as u32;
const MUL: u32 = ArithOp::Mul as u32;
const DIV: u32 = ArithOp::Div as u32;
const IDIV: u32 = ArithOp::IDiv as u32;
const MOD: u32 = ArithOp::Mod as u32;
const POW: u32 = ArithOp::Pow as u32;
const CMP_ORDER: [CmpOp; 6] = [CmpOp::Eq, CmpOp::Ne, CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge];
const MAX_REPEAT: usize = 1 << 24;
const MAX_NESTING: u32 = 64;
const TWO_63: f64 = 9_223_372_036_854_775_808.0;

/// A numeric operand after coercion.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Nv {
    Int(i64),
    Int32(i32),
    Float(f64),
    Float32(f32),
}

impl Nv {
    fn is_int(self) -> bool { matches!(self, Self::Int(_) | Self::Int32(_)) }
    fn int(self) -> i64 {
        match self { Self::Int(i) => i, Self::Int32(i) => i64::from(i), _ => 0 }
    }
    fn float(self) -> f64 {
        match self {
            Self::Int(i) => i as f64,
            Self::Int32(i) => f64::from(i),
            Self::Float(f) => f,
            Self::Float32(f) => f64::from(f),
        }
    }
    fn value(self) -> Value {
        match self {
            Self::Int(i) => Value::int(i),
            Self::Int32(i) => Value::plain(Word::int32(i)),
            Self::Float(f) => Value::num(f),
            Self::Float32(f) => Value::plain(Word::float32(f)),
        }
    }
}

fn int32(n: i32) -> Value { Value::plain(Word::int32(n)) }

fn exact_i64(f: f64) -> Option<i64> {
    if !(-TWO_63..TWO_63).contains(&f) { return None; }
    let i = f as i64;
    (i as f64 == f).then_some(i)
}

/// Exact order of an integer and a double, without rounding the integer.
fn order_int_float(i: i64, f: f64) -> Option<Ordering> {
    if f.is_nan() { return None; }
    if f >= TWO_63 { return Some(Ordering::Less); }
    if f < -TWO_63 { return Some(Ordering::Greater); }
    let whole = libm::trunc(f);
    Some(i.cmp(&(whole as i64)).then_with(|| 0.0f64.partial_cmp(&(f - whole)).unwrap_or(Ordering::Equal)))
}

fn num_cmp(x: Nv, y: Nv) -> Option<Ordering> {
    match (x.is_int(), y.is_int()) {
        (true, true) => Some(x.int().cmp(&y.int())),
        (true, false) => order_int_float(x.int(), y.float()),
        (false, true) => order_int_float(y.int(), x.float()).map(Ordering::reverse),
        (false, false) => x.float().partial_cmp(&y.float()),
    }
}

#[inline]
pub(super) fn mix(x: u64) -> u64 {
    let x = x.wrapping_mul(abi::KEY_FACTOR);
    x ^ (x >> 32)
}

/// The hash of a double as a key. Most doubles a program uses end in zero bits, which a product keeps
/// zero, so the high half takes part in the low one first.
fn float_hash(rules: Rules, f: f64) -> u64 {
    if f == 0.0 { return mix(0); }
    if f.is_nan() { return mix(0x7ff8_0000_0000_0000); }
    if rules.has(Rules::NUMERIC_KEYS_UNIFY) {
        if let Some(i) = exact_i64(f) { return mix(i as u64); }
    }
    let bits = f.to_bits();
    mix(bits ^ bits >> 32 ^ 0x5555)
}

/// Power by squaring. The exact result is None when it leaves 64 bits.
fn int_pow(base: i64, exp: u64) -> (Option<i64>, i64) {
    let (mut exact, mut wrapped) = (Some(1i64), 1i64);
    let (mut b, mut b_exact, mut b_wrapped) = (base, Some(base), base);
    let mut e = exp;
    while e > 0 {
        if e & 1 == 1 {
            exact = exact.zip(b_exact).and_then(|(x, y)| x.checked_mul(y));
            wrapped = wrapped.wrapping_mul(b_wrapped);
        }
        e >>= 1;
        if e > 0 {
            b_exact = b_exact.and_then(|x| x.checked_mul(x));
            b_wrapped = b_wrapped.wrapping_mul(b_wrapped);
            b = b_wrapped;
        }
    }
    let _ = b;
    (exact, wrapped)
}

fn floor_div(a: i64, b: i64) -> Option<i64> {
    let q = a.checked_div(b)?;
    Some(if a % b != 0 && ((a < 0) != (b < 0)) { q - 1 } else { q })
}

fn floor_rem(a: i64, b: i64) -> i64 {
    let r = a.wrapping_rem(b);
    if r != 0 && ((r < 0) != (b < 0)) { r + b } else { r }
}

fn arith_hooks(op: u32) -> Option<(Hook, Option<Hook>)> {
    Some(match op {
        ADD => (Hook::Add, Some(Hook::ReflectedAdd)),
        SUB => (Hook::Sub, Some(Hook::ReflectedSub)),
        MUL => (Hook::Mul, Some(Hook::ReflectedMul)),
        DIV => (Hook::Div, Some(Hook::ReflectedDiv)),
        IDIV => (Hook::IDiv, None),
        MOD => (Hook::Mod, None),
        POW => (Hook::Pow, None),
        abi::ARITH_AND => (Hook::And, None),
        abi::ARITH_OR => (Hook::Or, None),
        abi::ARITH_XOR => (Hook::Xor, None),
        abi::ARITH_SHL => (Hook::Shl, None),
        abi::ARITH_SHR => (Hook::Shr, None),
        _ => return None,
    })
}

fn is_object_kind(kind: u32) -> bool { matches!(kind, abi::OBJECT | abi::CLASS | abi::VALUE) }

impl Context {
    fn defined(&self, hook: Hook) -> bool { self.state().module.hooks[hook as usize] != abi::NONE }

    fn promotes(&self) -> bool { cfg!(feature = "aot-bigint") && self.rules().has(Rules::PROMOTE_INTEGERS) }

    #[cfg(not(feature = "aot-bigint"))]
    fn promote(&self, _op: u32, _a: i64, _b: i64) -> Res<Value> { self.raise(abi::OVERFLOW) }

    fn is_object(&self, v: &Value) -> bool {
        v.table_kind().is_some_and(is_object_kind)
            || v.read_table(|t| t.kind == abi::MAP && !t.proto.is_nil()).unwrap_or(false)
    }

    /// Ask the operands for a hook, left first. A HOLE result declines.
    fn dispatch_hooks(&self, hook: Hook, swapped: Option<Hook>, a: &Value, b: &Value) -> Res<Option<Value>> {
        if self.is_object(a) {
            if let Some(result) = self.call_hook_with(a, hook, vec![a.clone(), b.clone()])? { return Ok(Some(result)); }
        }
        if self.is_object(b) {
            let result = match swapped {
                Some(reflected) if self.defined(reflected) => self.call_hook_with(b, reflected, vec![b.clone(), a.clone()])?,
                _ => self.call_hook_with(b, hook, vec![a.clone(), b.clone()])?,
            };
            if result.is_some() { return Ok(result); }
        }
        Ok(None)
    }

    pub(super) fn text_bytes_equal(&self, a: &Value, b: &Value) -> bool {
        // Every text that short is held in its word.
        match (a.tag(), b.tag()) {
            (abi::SHORT, abi::SHORT) => return a.same(b),
            (abi::SHORT, abi::TEXT) | (abi::TEXT, abi::SHORT) => return false,
            _ => {}
        }
        match (self.text_of(a), self.text_of(b)) {
            (Some(x), Some(y)) => x.bytes() == y.bytes(),
            _ => false,
        }
    }

    pub(super) fn text_order(&self, a: &Value, b: &Value) -> Option<Ordering> {
        super::text::plain_order(self, a, b).or_else(|| Some(super::text::order(&self.text_of(a)?, &self.text_of(b)?)))
    }

    fn text_number(&self, v: &Value) -> Option<Nv> {
        if let Some(n) = super::table::counted(v) {
            return Some(if self.rules().has(Rules::DOUBLE_NUMBERS) { Nv::Float(f64::from(n)) } else { Nv::Int(i64::from(n)) });
        }
        if self.rules().has(Rules::DOUBLE_NUMBERS) {
            if let Some(n) = super::text::read_number(self, Intrinsic::NumberOf, v, None) { return Some(Nv::Float(n)); }
        }
        let text = self.display(v, false).ok()?;
        // The integer parser loses the sign of "-0" and would let two
        // text operands select exact integer arithmetic in a Number host.
        if !self.rules().has(Rules::DOUBLE_NUMBERS) {
            if let Ok(i) = trimmed(&text, self.rules()).parse::<i64>() { return Some(Nv::Int(i)); }
        }
        match converted(&text, self.rules()) {
            Some(f) => Some(Nv::Float(f)),
            None => self.rules().has(Rules::COERCES_TO_NUMBER).then_some(Nv::Float(f64::NAN)),
        }
    }

    /// A number without any coercion except booleans as integers.
    fn plain_number(&self, v: &Value) -> Option<Nv> {
        let w = v.word();
        match w.tag {
            abi::INT => Some(Nv::Int(w.bits as i64)),
            abi::INT32 => Some(Nv::Int32(w.bits as i64 as i32)),
            abi::NUM => Some(Nv::Float(f64::from_bits(w.bits))),
            abi::FLOAT32 => Some(Nv::Float32(f32::from_bits(w.bits as u32))),
            abi::BOOL if self.rules().has(Rules::BOOL_IS_INT) => Some(Nv::Int(w.bits as i64)),
            _ => None,
        }
    }

    /// A number as arithmetic sees an operand, coercing by the rules.
    fn operand(&self, v: &Value, text: bool) -> Option<Nv> {
        if let Some(n) = self.plain_number(v) { return Some(n); }
        let rules = self.rules();
        match v.tag() {
            abi::BOOL if rules.has(Rules::COERCES_TO_NUMBER) => Some(Nv::Float(f64::from(u8::from(v.word().bits != 0)))),
            abi::NIL if rules.has(Rules::COERCES_TO_NUMBER) => Some(Nv::Float(f64::NAN)),
            abi::NULL if rules.has(Rules::COERCES_TO_NUMBER) => Some(Nv::Float(0.0)),
            abi::REF | abi::TEXT | abi::SHORT if text && rules.has(Rules::TEXT_TO_NUMBER) && v.is_text() => {
                if rules.has(Rules::SYMBOLS_DO_NOT_CONVERT) && text::is_symbol(v) { return None; }
                self.text_number(v)
            }
            _ => None,
        }
    }

    pub(super) fn truthy(&self, v: &Value) -> Res<bool> {
        let rules = self.rules();
        Ok(match v.tag() {
            abi::NIL | abi::NULL | abi::HOLE => false,
            abi::BOOL => v.word().bits != 0,
            abi::INT | abi::INT32 | abi::BIG_UINT => !rules.has(Rules::FALSY_ZERO) || v.word().bits != 0,
            abi::NUM | abi::FLOAT32 => {
                let n = v.as_num().unwrap_or(0.0);
                let zero = rules.has(Rules::FALSY_ZERO);
                !(zero && n == 0.0) && !(zero && rules.has(Rules::FALSY_NAN) && n.is_nan())
            }
            abi::REF | abi::TEXT | abi::SHORT => return self.truthy_ref(v),
            _ => true,
        })
    }

    fn truthy_ref(&self, v: &Value) -> Res<bool> {
        let rules = self.rules();
        if v.is_text() { return Ok(!rules.has(Rules::FALSY_EMPTY_TEXT) || self.text_units(v) != 0); }
        #[cfg(feature = "aot-bigint")]
        if let Some(zero) = self.big_is_zero(v) { return Ok(!zero || !rules.has(Rules::FALSY_ZERO)); }
        let Some(kind) = v.table_kind() else { return Ok(true) };
        if is_object_kind(kind) {
            if let Some(h) = self.hook(v, Hook::Truth) {
                let result = self.call_value(&h, vec![v.clone()])?;
                return self.truthy(&result);
            }
            if let Some(inner) = self.unboxed(v) { return self.truthy(&inner); }
            if rules.has(Rules::FALSY_EMPTY_TABLE) {
                if let Some(h) = self.hook(v, Hook::Len) {
                    let result = self.call_value(&h, vec![v.clone()])?;
                    return Ok(self.to_num(&result)? != 0.0);
                }
            }
            return Ok(true);
        }
        Ok(!rules.has(Rules::FALSY_EMPTY_TABLE) || self.length(v)? != 0)
    }

    /// Whether the value is an object or a function, which stands for no number or text by itself.
    pub(super) fn object_like(&self, v: &Value) -> bool {
        if !matches!(v.tag(), abi::REF | abi::NATIVE) || v.is_text() { return false; }
        #[cfg(feature = "aot-bigint")]
        if self.is_big(v) { return false; }
        true
    }

    /// The primitive an object or a function stands for under [`Rules::OBJECT_PRIMITIVES`], None for
    /// any other value. `hint` is what the operation prefers: "number", "string" or "default".
    pub(super) fn primitive(&self, v: &Value, hint: &str) -> Res<Option<Value>> {
        if !self.object_like(v) || !self.rules().has(Rules::OBJECT_PRIMITIVES) { return Ok(None); }
        match self.given_primitive(v, hint)? { Some(given) => Ok(Some(given)), None => self.library_text(v).map(Some) }
    }

    /// The primitive that the roles of an object or a function give, None when it stands for the text of the library.
    pub(super) fn given_primitive(&self, v: &Value, hint: &str) -> Res<Option<Value>> {
        // No program can change what an object around a symbol stands for.
        if let Some(symbol) = v.read_table(|t| t.wrapped().filter(|inner| text::is_symbol(inner)).cloned()).flatten() { return Ok(Some(symbol)); }
        let Some(role) = self.role(v, Hook::ToPrimitive)?.filter(|r| !r.is_empty()) else { return self.ordinary_primitive(v, hint) };
        if !self.is_callable(&role) {
            return self.raise_with(TYPE, abi::MSG_PRIMITIVE_ROLE, alloc::vec![self.kind_name(&role), self.display_plain(&role, false)?]);
        }
        let hint = self.new_text(hint)?;
        let answer = self.call_method(&role, v, Some(hint))?;
        if self.object_like(&answer) { self.no_primitive() } else { Ok(Some(answer)) }
    }

    /// [`Context::given_primitive`] without the role that is made for it.
    pub(super) fn ordinary_primitive(&self, v: &Value, hint: &str) -> Res<Option<Value>> {
        let roles = if hint == "string" { [Hook::ToText, Hook::ToFloat] } else { [Hook::ToFloat, Hook::ToText] };
        for role in roles {
            match self.role(v, role)? {
                Some(method) if self.is_callable(&method) => {
                    let answer = self.call_method(&method, v, None)?;
                    if !self.object_like(&answer) { return Ok(Some(answer)); }
                }
                None if self.t_null_end(v)? => {}
                None => match v.read_table(|t| t.wrapped().cloned()).flatten() {
                    Some(inner) if role == Hook::ToFloat => return Ok(Some(inner)),
                    Some(inner) => return self.display_text(&inner, false).map(Some),
                    None if role == Hook::ToText => return Ok(None),
                    None => {}
                },
                _ => {}
            }
        }
        self.no_primitive()
    }

    fn no_primitive<T>(&self) -> Res<T> { self.raise_with(TYPE, abi::MSG_NO_PRIMITIVE, Vec::new()) }

    /// Call what a value has as a method.
    fn call_method(&self, method: &Value, on: &Value, arg: Option<Value>) -> Res<Value> {
        let receiver = self.receiver_for(method, on.clone())?;
        // A method of the library can convert `on` again.
        self.with_native_depth(|| self.call_value(method, receiver.into_iter().chain(arg).collect()))
    }

    pub(super) fn to_num(&self, v: &Value) -> Res<f64> {
        #[cfg(feature = "aot-bigint")]
        if let Some(n) = self.big_float(v) {
            return if self.distinct_bigints() { self.raise_with(TYPE, abi::MSG_BIG_OPERAND, Vec::new()) } else { Ok(n) };
        }
        if let Some(n) = self.operand(v, true) { return Ok(n.float()); }
        if let Some(p) = self.primitive(v, "number")? { return self.to_num(&p); }
        if text::is_symbol(v) { self.refuse_symbol("number")?; }
        match v.table_kind() {
            Some(abi::OBJECT) => match self.converted(v, &[Hook::ToFloat, Hook::ToIndex, Hook::ToInteger])? {
                Some(n) => self.to_num(&n),
                None if self.unboxed(v).is_some() => self.to_num(&self.unboxed(v).unwrap_or(Value::NIL)),
                None if self.rules().has(Rules::COERCES_TO_NUMBER) => self.num_of_text(v),
                None => self.raise_with(TYPE, abi::MSG_NUMBER_REQUIRED, alloc::vec![self.kind_name(v)]),
            },
            Some(_) if self.rules().has(Rules::COERCES_TO_NUMBER) => self.num_of_text(v),
            _ => self.raise_with(TYPE, abi::MSG_NUMBER_REQUIRED, alloc::vec![self.kind_name(v)]),
        }
    }

    fn num_of_text(&self, v: &Value) -> Res<f64> {
        let shown = self.display(v, false)?;
        let text = self.new_text(&shown)?;
        self.to_num(&text)
    }

    #[inline]
    pub(super) fn to_int(&self, v: &Value) -> Res<i64> { v.as_index().map_or_else(|| self.made_int(v), Ok) }

    /// [`Context::to_int`] for anything but a whole number.
    #[cold]
    #[inline(never)]
    fn made_int(&self, v: &Value) -> Res<i64> {
        match self.operand(v, true) {
            Some(n) if n.is_int() => Ok(n.int()),
            Some(n) if self.rules().has(Rules::COERCES_TO_NUMBER) => {
                let f = n.float();
                Ok(if f.is_nan() { 0 } else { libm::trunc(f).clamp(i64::MIN as f64, i64::MAX as f64) as i64 })
            }
            Some(n) => exact_i64(n.float()).map_or_else(|| self.raise(TYPE), Ok),
            None => {
                if let Some(p) = self.primitive(v, "number")? { return self.to_int(&p); }
                if text::is_symbol(v) { self.refuse_symbol("number")?; }
                #[cfg(feature = "aot-bigint")]
                if self.distinct_bigints() && self.is_big(v) { return self.raise_with(TYPE, abi::MSG_BIG_OPERAND, Vec::new()); }
                if v.table_kind() != Some(abi::OBJECT) { return self.raise(TYPE); }
                match self.converted(v, &[Hook::ToInteger, Hook::ToIndex])? {
                    Some(n) => self.to_int(&n),
                    None if self.unboxed(v).is_some() => self.to_int(&self.unboxed(v).unwrap_or(Value::NIL)),
                    None => self.raise(TYPE),
                }
            }
        }
    }

    /// The value a boxed object stands for: its own field named by `NAME_BOXED`.
    pub(super) fn unboxed(&self, v: &Value) -> Option<Value> {
        if v.read_table(|t| t.kind == abi::OBJECT && t.flags & BOXED != 0 && t.text_elements().is_none()) != Some(true) { return None; }
        let constant = self.state().module.kind_names.iter().find(|(k, _)| *k == abi::NAME_BOXED).map(|(_, c)| *c)?;
        let inner = self.raw_get(v, self.constant(constant)).ok().flatten()?;
        (inner.tag() != abi::HOLE).then_some(inner)
    }

    /// The global function the program names for `hook`.
    pub(super) fn global_by_role(&self, hook: Hook) -> Res<Option<Value>> {
        let Some(&index) = self.state().module.hooks.get(hook as usize) else { return Ok(None) };
        if index == abi::NONE { return Ok(None); }
        let globals = self.state().globals.clone();
        self.raw_get(&globals, self.constant(index))
    }

    /// Both global arithmetic hooks take (opcode, left, right) as free
    /// callbacks. A language may also give an unbound function a receiver
    /// parameter. Do not shift the left operand into the opcode slot.
    fn arithmetic_by_role(&self, hook: Hook, op: u32, a: &Value, b: &Value) -> Res<Option<Value>> {
        let Some(function) = self.global_by_role(hook)? else { return Ok(None) };
        let answer = self.call_free(&function, vec![Value::int(i64::from(op)), a.clone(), b.clone()])?;
        if answer.is_nil() { return Ok(None); }
        Ok(self.collect(&answer)?.into_iter().next())
    }

    /// The operands with each object that converts to a number or a primitive replaced by it, when
    /// any does.
    fn valued_pair(&self, a: &Value, b: &Value, hint: &str) -> Res<Option<(Value, Value)>> {
        if !self.rules().has(Rules::PROTOTYPE_FIELD) { return Ok(None); }
        let convert = |v: &Value| -> Res<Option<Value>> {
            if let Some(p) = self.primitive(v, hint)? { return Ok(Some(p)); }
            if v.table_kind() == Some(abi::OBJECT) { self.converted(v, &[Hook::ToFloat]) } else { Ok(None) }
        };
        let (x, y) = (convert(a)?, convert(b)?);
        if x.is_none() && y.is_none() { return Ok(None); }
        Ok(Some((x.unwrap_or_else(|| a.clone()), y.unwrap_or_else(|| b.clone()))))
    }

    /// The operands with each boxed one replaced by its value, when any is boxed.
    fn unboxed_pair(&self, a: &Value, b: &Value) -> Option<(Value, Value)> {
        let (x, y) = (self.unboxed(a), self.unboxed(b));
        if x.is_none() && y.is_none() { return None; }
        Some((x.unwrap_or_else(|| a.clone()), y.unwrap_or_else(|| b.clone())))
    }

    /// The number an object answers to the first of `roles` it defines.
    fn converted(&self, v: &Value, roles: &[Hook]) -> Res<Option<Value>> {
        for role in roles {
            let Some(function) = self.hook(v, *role) else { continue };
            let answer = self.call_value(&function, vec![v.clone()])?;
            return if self.operand(&answer, true).is_some() { Ok(Some(answer)) } else { self.raise(TYPE) };
        }
        Ok(None)
    }

    /// Equality with the language's rules, running hooks.
    pub(super) fn equal(&self, a: &Value, b: &Value) -> Res<bool> { self.equality(a, b, false, 0) }

    /// Whether two values are equal, when their kinds alone tell how to answer that: no hook, conversion or
    /// other representation of either has a say.
    pub(super) fn plainly_equal(&self, a: &Value, b: &Value, strict: bool) -> Option<bool> {
        let (ta, tb) = (a.tag(), b.tag());
        if ta == tb {
            match ta {
                abi::NUM => return Some(f64::from_bits(a.word().bits) == f64::from_bits(b.word().bits)),
                abi::BOOL | abi::SHORT => return Some(a.word().bits == b.word().bits),
                abi::TEXT if (a.word().aux | b.word().aux) & abi::TEXT_SYMBOL == 0 => return Some(a.same(b) || self.text_bytes_equal(a, b)),
                abi::REF if strict => {
                    if a.same(b) { return Some(true); }
                    let (ka, kb) = (a.table_kind()?, b.table_kind()?);
                    let whole = !self.rules().has(Rules::STRUCTURAL_EQUALITY) && ka != abi::VALUE && kb != abi::VALUE;
                    return whole.then_some(false);
                }
                _ => return None,
            }
        }
        // A table that is no value equals nothing of another kind.
        let whole = |v: &Value| !self.rules().has(Rules::STRUCTURAL_EQUALITY) && v.table_kind().is_some_and(|kind| kind != abi::VALUE);
        let simple = |v: &Value| match v.tag() {
            abi::NIL | abi::HOLE | abi::BOOL | abi::NUM | abi::SHORT | abi::TEXT => true,
            abi::REF => whole(v),
            _ => false,
        };
        (strict && simple(a) && simple(b)).then_some(false)
    }

    fn equality(&self, a: &Value, b: &Value, strict: bool, depth: u32) -> Res<bool> {
        if depth > MAX_NESTING { return Err(self.fail(RESOURCE, CALL_DEPTH)); }
        let rules = self.rules();
        let loose = !strict && rules.has(Rules::LOOSE_EQUALITY);
        let (ta, tb) = (a.tag(), b.tag());
        if a.is_empty() || b.is_empty() {
            return Ok(if loose { a.is_empty() && b.is_empty() } else { ta == tb });
        }
        if abi::compound(ta) && abi::compound(tb) {
            if a.same(b) { return Ok(true); }
            if a.is_text() && b.is_text() { return Ok(self.text_bytes_equal(a, b)); }
        }
        #[cfg(feature = "aot-bigint")]
        {
            if strict && self.big_mismatch(a, b) { return Ok(false); }
            if let Some(order) = self.big_cmp(a, b) { return Ok(order == Some(Ordering::Equal)); }
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(done) = self.typed_equal(a, b) { return done; }
        #[cfg(feature = "aot-buffer")]
        if let Some(order) = self.memory_cmp(a, b) { return Ok(order == Ordering::Equal); }
        #[cfg(feature = "aot-buffer")]
        if let Some(order) = self.frozen_cmp(a, b) { return Ok(order == Ordering::Equal); }
        if let (Some(x), Some(y)) = (self.plain_number(a), self.plain_number(b)) {
            return Ok(num_cmp(x, y) == Some(Ordering::Equal));
        }
        if loose {
            if let (Some(x), Some(y)) = (self.operand(a, true), self.operand(b, true)) {
                return Ok(num_cmp(x, y) == Some(Ordering::Equal));
            }
            let object = |v: &Value| if rules.has(Rules::OBJECT_PRIMITIVES) { self.object_like(v) } else { v.table_kind().is_some() };
            if rules.has(Rules::COERCES_TO_NUMBER) && object(a) != object(b) {
                let (object, other, flip) = if object(a) { (a, b, false) } else { (b, a, true) };
                let primitive = match self.primitive(object, "default")? {
                    Some(p) => p,
                    None => match self.converted(object, &[Hook::ToFloat])? {
                        Some(n) => n,
                        None => { let shown = self.display(object, false)?; self.new_text(&shown)? }
                    },
                };
                return if flip { self.equality(other, &primitive, strict, depth + 1) } else { self.equality(&primitive, other, strict, depth + 1) };
            }
        }
        if ta != abi::REF || tb != abi::REF {
            if !strict && (a.table_kind().is_some_and(is_object_kind) || b.table_kind().is_some_and(is_object_kind)) {
                if let Some(result) = self.dispatch_hooks(Hook::Eq, Some(Hook::Eq), a, b)? { return self.truthy(&result); }
            }
            if let Some((x, y)) = self.unboxed_pair(a, b) { return self.equality(&x, &y, strict, depth + 1); }
            return Ok(ta == tb && a.word().bits == b.word().bits);
        }
        self.equal_tables(a, b, strict, depth)
    }

    fn equal_tables(&self, a: &Value, b: &Value, strict: bool, depth: u32) -> Res<bool> {
        let (Some(ka), Some(kb)) = (a.table_kind(), b.table_kind()) else { return Ok(false) };
        if !strict && (self.is_object(a) || self.is_object(b)) {
            if let Some(result) = self.dispatch_hooks(Hook::Eq, Some(Hook::Eq), a, b)? { return self.truthy(&result); }
        }
        if ka != kb { return Ok(false); }
        if !self.rules().has(Rules::STRUCTURAL_EQUALITY) && ka != abi::VALUE { return Ok(false); }
        match ka {
            abi::LIST | abi::TUPLE => {
                let (x, y) = (self.collect(a)?, self.collect(b)?);
                if x.len() != y.len() { return Ok(false); }
                for (p, q) in x.iter().zip(&y) {
                    if !self.equality(p, q, strict, depth + 1)? { return Ok(false); }
                }
                Ok(true)
            }
            abi::SET => {
                if self.length(a)? != self.length(b)? { return Ok(false); }
                for item in self.collect(a)? {
                    if !self.contains(b, &item)? { return Ok(false); }
                }
                Ok(true)
            }
            abi::MAP | abi::VALUE => {
                if self.length(a)? != self.length(b)? { return Ok(false); }
                let keys = self.iterate(a, 1)?;
                while let Some(key) = self.advance(&keys)? {
                    let (Some(x), Some(y)) = (self.raw_get(a, &key)?, self.raw_get(b, &key)?) else { return Ok(false) };
                    if !self.equality(&x, &y, strict, depth + 1)? { return Ok(false); }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn keyed_by_elements(&self, v: &Value) -> bool {
        let rules = self.rules();
        match v.table_kind() {
            Some(abi::TUPLE) => rules.has(Rules::STRUCTURAL_EQUALITY),
            Some(abi::LIST | abi::SET) => rules.has(Rules::STRUCTURAL_KEYS),
            _ => false,
        }
    }

    fn field_values(&self, v: &Value) -> Res<Vec<Value>> {
        let it = self.iterate(v, 0)?;
        let mut out = Vec::new();
        while let Some(x) = self.advance(&it)? { self.push(&mut out, x)?; }
        Ok(out)
    }

    /// Arithmetic on each field of a value type, with another value type of the
    /// same fields or with a number applied to every field.
    fn componentwise(&self, op: u32, a: &Value, b: &Value) -> Res<Value> {
        let (shape, other_value) = if a.table_kind() == Some(abi::VALUE) { (a, b) } else { (b, a) };
        let other_fields = other_value.table_kind() == Some(abi::VALUE);
        if other_fields && self.length(a)? != self.length(b)? { return self.raise(TYPE); }
        let out = self.new_object_with(abi::VALUE, &super::library::prototype(shape))?;
        let keys = self.iterate(shape, 1)?;
        while let Some(key) = self.advance(&keys)? {
            let side = |v: &Value| -> Res<Value> {
                if v.table_kind() == Some(abi::VALUE) { self.lookup(v, &key)?.map_or_else(|| self.raise(TYPE), Ok) } else { Ok(v.clone()) }
            };
            let value = self.arith(op, &side(a)?, &side(b)?)?;
            let value = match value.as_num() {
                Some(n) if self.rules().has(Rules::FLOAT32_VALUES) => Value::num(f64::from(n as f32)),
                _ => value,
            };
            let own = side(shape)?;
            let value = match value.as_num() {
                Some(n) if own.tag() == abi::INT && value.tag() == abi::NUM => Value::int(n as i64),
                _ => value,
            };
            self.set_field(&out, &key, value)?;
        }
        Ok(out)
    }

    /// Key equality without hooks. Consistent with [`Context::hash`].
    pub(super) fn identical(&self, a: &Value, b: &Value) -> bool {
        let (ta, tb) = (a.tag(), b.tag());
        // Nothing else stands for a nil, a null or a hole.
        if ta.min(tb) <= abi::HOLE { return ta == tb; }
        if ta == tb && matches!(ta, abi::SHORT | abi::TEXT) { return a.same(b) || ta == abi::TEXT && self.text_bytes_equal(a, b); }
        let rules = self.rules();
        #[cfg(feature = "aot-bigint")]
        if let Some(same) = self.big_same(a, b) { return same; }
        #[cfg(feature = "aot-buffer")]
        if let Some(order) = self.memory_cmp(a, b) { return order == Ordering::Equal; }
        #[cfg(feature = "aot-buffer")]
        if let Some(order) = self.frozen_cmp(a, b) { return order == Ordering::Equal; }
        if abi::counted(ta) || abi::counted(tb) {
            if ta != tb { return false; }
            if a.same(b) { return true; }
            if a.is_text() { return b.is_text() && self.text_bytes_equal(a, b); }
            if a.table_kind() == Some(abi::VALUE) && b.table_kind() == Some(abi::VALUE) {
                let (pa, pb) = (super::library::prototype(a), super::library::prototype(b));
                if pa.tag() != pb.tag() || pa.word().bits != pb.word().bits { return false; }
                let (Ok(x), Ok(y)) = (self.field_values(a), self.field_values(b)) else { return false };
                return x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| self.identical(p, q));
            }
            if a.table_kind() == b.table_kind() && self.keyed_by_elements(a) {
                let (Ok(x), Ok(y)) = (self.collect(a), self.collect(b)) else { return false };
                if a.table_kind() == Some(abi::SET) {
                    return x.len() == y.len() && x.iter().all(|p| y.iter().any(|q| self.identical(p, q)));
                }
                return x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| self.identical(p, q));
            }
            return false;
        }
        match (self.plain_number(a), self.plain_number(b)) {
            (Some(x), Some(y)) => match (x.is_int(), y.is_int()) {
                (true, true) => x.int() == y.int(),
                (false, false) => {
                    let (f, g) = (x.float(), y.float());
                    f == g || (f.is_nan() && g.is_nan())
                }
                (true, false) => rules.has(Rules::NUMERIC_KEYS_UNIFY) && exact_i64(y.float()) == Some(x.int()),
                (false, true) => rules.has(Rules::NUMERIC_KEYS_UNIFY) && exact_i64(x.float()) == Some(y.int()),
            },
            _ => ta == tb && a.word().bits == b.word().bits,
        }
    }

    /// The hash of a text: the one its buffer caches, spread over 64 bits.
    pub(super) fn text_hash(&self, v: &Value) -> u64 {
        if let Some(s) = super::Short::of(v.word()) { return mix(u64::from(crate::string::StrCore::hash_of(s.bytes()))); }
        let cached = v.with_text(|t| t.buffer.cached_hash()).or_else(|| self.text_of(v).map(|t| t.buffer.cached_hash()));
        cached.map_or(0, |h| mix(u64::from(h)))
    }

    pub(super) fn hash(&self, v: &Value) -> Res<u64> {
        let rules = self.rules();
        if matches!(v.tag(), abi::INT | abi::INT32) { return Ok(mix(v.word().bits)); }
        if v.tag() == abi::NUM { return Ok(float_hash(rules, f64::from_bits(v.word().bits))); }
        #[cfg(feature = "aot-bigint")]
        if let Some(h) = self.big_hash(v) { return Ok(h); }
        #[cfg(feature = "aot-buffer")]
        if let Some(h) = self.frozen_hash(v) { return Ok(h); }
        if v.tag() == abi::SHORT {
            return Ok(self.name_hint(v).map_or_else(|| self.text_hash(v), |(_, hint)| hint.hash));
        }
        if abi::counted(v.tag()) {
            if v.is_text() {
                return Ok(self.name_hint(v).map_or_else(|| self.text_hash(v), |(_, hint)| hint.hash));
            }
            if rules.has(Rules::FROZEN_KEYS) && matches!(v.table_kind(), Some(abi::LIST | abi::MAP | abi::SET))
                && v.with_table(|t| t.frozen()) != Some(true) {
                return self.raise_with(abi::TYPE, abi::MSG_UNHASHABLE, alloc::vec![self.kind_name(v)]);
            }
            if self.keyed_by_elements(v) {
                let mut h = mix(v.table_kind().unwrap_or(abi::TUPLE) as u64);
                if v.table_kind() == Some(abi::SET) {
                    let mut sum = 0u64;
                    for item in self.collect(v)? { sum = sum.wrapping_add(mix(self.hash(&item)?)); }
                    return Ok(mix(h ^ sum));
                }
                for item in self.collect(v)? { h = mix(h ^ self.hash(&item)?); }
                return Ok(h);
            }
            if v.table_kind() == Some(abi::VALUE) {
                let mut h = mix(abi::VALUE as u64);
                for item in self.field_values(v)? { h = mix(h ^ self.hash(&item)?); }
                return Ok(h);
            }
            return Ok(mix(v.word().bits));
        }
        Ok(match self.plain_number(v) {
            Some(n) if n.is_int() => mix(n.int() as u64),
            Some(n) => float_hash(rules, n.float()),
            None => mix(u64::from(v.tag()) << 56 ^ v.word().bits),
        })
    }

    /// `op` is in `bytecode::CmpOp` order, then [`abi::CMP_IDENTITY`] and [`abi::CMP_STRICT`].
    pub(super) fn compare(&self, op: u32, a: &Value, b: &Value) -> Res<bool> {
        match op {
            0 => self.equal(a, b),
            1 => Ok(!self.equal(a, b)?),
            2..=5 => self.order(CMP_ORDER[op as usize], a, b),
            abi::CMP_IDENTITY => Ok(self.identical(a, b)),
            abi::CMP_STRICT => self.equality(a, b, true, 0),
            _ => self.raise(abi::MALFORMED),
        }
    }

    fn order(&self, op: CmpOp, a: &Value, b: &Value) -> Res<bool> {
        let (hook, swapped) = match op {
            CmpOp::Lt => (Hook::Lt, Hook::Gt),
            CmpOp::Le => (Hook::Le, Hook::Ge),
            CmpOp::Gt => (Hook::Gt, Hook::Lt),
            _ => (Hook::Ge, Hook::Le),
        };
        if self.is_object(a) || self.is_object(b) {
            if let Some(result) = self.dispatch_hooks(hook, Some(swapped), a, b)? { return self.truthy(&result); }
        }
        if a.table_kind() == Some(abi::SET) && b.table_kind() == Some(abi::SET) {
            let subset = |x: &Value, y: &Value| -> Res<bool> {
                let r = self.intrinsic(Intrinsic::SetIsSubset, vec![x.clone(), y.clone()])?;
                self.truthy(&r)
            };
            let (la, lb) = (self.length(a)?, self.length(b)?);
            return Ok(match op {
                CmpOp::Lt => la < lb && subset(a, b)?,
                CmpOp::Le => subset(a, b)?,
                CmpOp::Gt => lb < la && subset(b, a)?,
                _ => subset(b, a)?,
            });
        }
        let ord = self.ordering(op, a, b)?;
        Ok(ord.is_some_and(|o| op.holds(o)))
    }

    fn ordering(&self, op: CmpOp, a: &Value, b: &Value) -> Res<Option<Ordering>> {
        if text::is_symbol(a) && !self.object_like(b) || text::is_symbol(b) && !self.object_like(a) { self.refuse_symbol("number")?; }
        #[cfg(feature = "aot-bigint")]
        if let Some(order) = self.big_cmp(a, b) { return Ok(order); }
        #[cfg(feature = "aot-buffer")]
        if let Some(order) = self.memory_cmp(a, b) { return Ok(Some(order)); }
        #[cfg(feature = "aot-buffer")]
        if let Some(order) = self.frozen_cmp(a, b) { return Ok(Some(order)); }
        if a.is_text() && b.is_text() { return Ok(self.text_order(a, b)); }
        let coerces = self.rules().has(Rules::COERCES_TO_NUMBER);
        if let (Some(x), Some(y)) = (self.operand(a, coerces), self.operand(b, coerces)) { return Ok(num_cmp(x, y)); }
        if let (Some(ka), Some(kb)) = (a.table_kind(), b.table_kind()) {
            if ka == kb && matches!(ka, abi::LIST | abi::TUPLE) && self.rules().has(Rules::STRUCTURAL_EQUALITY) {
                let (x, y) = (self.collect(a)?, self.collect(b)?);
                for (p, q) in x.iter().zip(&y) {
                    if self.equal(p, q)? { continue; }
                    return Ok(Some(if self.order(CmpOp::Lt, p, q)? { Ordering::Less } else { Ordering::Greater }));
                }
                return Ok(Some(x.len().cmp(&y.len())));
            }
        }
        if let Some((x, y)) = self.unboxed_pair(a, b) { return self.ordering(op, &x, &y); }
        if let Some((x, y)) = self.valued_pair(a, b, "number")? { return self.ordering(op, &x, &y); }
        let (ka, kb) = (self.kind_name(a), self.kind_name(b));
        let symbol = match op { CmpOp::Lt => "<", CmpOp::Le => "<=", CmpOp::Gt => ">", _ => ">=" };
        if ka == kb { return self.raise_with(TYPE, abi::MSG_COMPARE_SAME, alloc::vec![ka, symbol.into()]); }
        self.raise_with(TYPE, abi::MSG_COMPARE, alloc::vec![ka, kb, symbol.into()])
    }

    pub(super) fn arith(&self, op: u32, a: &Value, b: &Value) -> Res<Value> {
        if op == ADD && self.rules().has(Rules::ADD_TEXT) {
            if let Some(v) = self.join_plain(a, b) { return v; }
        }
        #[cfg(feature = "aot-bigint")]
        if let Some(v) = self.big_binary(op, a, b)? { return Ok(v); }
        #[cfg(feature = "aot-buffer")]
        if let Some(v) = self.memory_binary(op, a, b)? { return Ok(v); }
        #[cfg(feature = "aot-buffer")]
        if let Some(v) = self.frozen_binary(op, a, b)? { return Ok(v); }
        if abi::compound(a.tag()) || abi::compound(b.tag()) {
            if let Some(v) = self.arith_refs(op, a, b)? { return Ok(v); }
        }
        let (Some(x), Some(y)) = (self.operand(a, true), self.operand(b, true)) else {
            if let Some((x, y)) = self.unboxed_pair(a, b) { return self.arith(op, &x, &y); }
            let hint = if op == ADD { "default" } else { "number" };
            if let Some((x, y)) = self.valued_pair(a, b, hint)? { return self.arith(op, &x, &y); }
            if let Some(done) = self.arithmetic_by_role(Hook::ArithOther, op, a, b)? { return Ok(done); }
            if op != ADD && self.rules().has(Rules::COERCES_TO_NUMBER) {
                return self.arith(op, &Value::num(self.to_num(a)?), &Value::num(self.to_num(b)?));
            }
            if op == ADD && a.is_text() && self.rules().has(Rules::FIELD_ROLES) {
                return self.raise_with(TYPE, abi::MSG_CONCAT_TEXT, alloc::vec![self.kind_name(b)]);
            }
            const NAMES: [&str; 13] = ["add", "sub", "mul", "div", "idiv", "mod", "pow", "band", "bor", "bxor", "shl", "shr", "ushr"];
            let name = NAMES.get(op as usize & 255).copied().unwrap_or("operator");
            const SYMBOLS: [&str; 13] = ["+", "-", "*", "/", "//", "%", "**", "&", "|", "^", "<<", ">>", ">>>"];
            let symbol = SYMBOLS.get(op as usize & 255).copied().unwrap_or("?");
            return self.raise_with(TYPE, abi::MSG_ARITH, alloc::vec![name.into(), self.kind_name(a), self.kind_name(b), symbol.into()]);
        };
        if op >= abi::ARITH_AND {
            if let (abi::BOOL, abi::BOOL, true) = (a.tag(), b.tag(), self.rules().has(Rules::BOOL_IS_INT)) {
                if let Some(bits) = self.bitwise(op, x, y)?.as_index() {
                    return Ok(Value::bool(bits != 0));
                }
            }
            return self.bitwise(op, x, y);
        }
        match (x, y) {
            (Nv::Int32(p), Nv::Int32(q)) => self.int_op(op, i64::from(p), i64::from(q), true),
            _ if x.is_int() && y.is_int() => self.int_op(op, x.int(), y.int(), false),
            _ => self.float_op(op, x, y),
        }
    }

    fn format_operand(&self, v: &Value) -> Res<Value> {
        if v.is_text() { return Ok(v.clone()); }
        let text = self.display(v, false)?;
        self.new_text(&text)
    }

    /// Operations on text, lists, sets and hooks. None means numbers apply.
    fn arith_refs(&self, op: u32, a: &Value, b: &Value) -> Res<Option<Value>> {
        let rules = self.rules();
        if let Some((hook, swapped)) = arith_hooks(op) {
            if let Some(v) = self.dispatch_hooks(hook, swapped, a, b)? { return Ok(Some(v)); }
        }
        if rules.has(Rules::COMPONENTWISE_VALUES) && op <= POW && (a.table_kind() == Some(abi::VALUE) || b.table_kind() == Some(abi::VALUE)) {
            return self.componentwise(op, a, b).map(Some);
        }
        // Both operands convert, from left to right, before the operation looks at either. An object that is added can
        // turn out to be a number.
        if rules.has(Rules::OBJECT_PRIMITIVES) && (self.object_like(a) || self.object_like(b)) {
            let hint = if op == ADD { "default" } else { "number" };
            if let Some((x, y)) = self.valued_pair(a, b, hint)? { return self.arith(op, &x, &y).map(Some); }
        }
        let (text_a, text_b) = (a.is_text(), b.is_text());
        match op {
            ADD => {
                if text::is_symbol(a) || text::is_symbol(b) {
                    let text = |v: &Value| v.is_text() && !text::is_symbol(v);
                    self.refuse_symbol(if text(a) || text(b) { "string" } else { "number" })?;
                }
                if rules.has(Rules::ADD_TEXT) {
                    if text_a && text_b {
                        return self.concat(&[a.clone(), b.clone()]).map(Some);
                    }
                    if rules.has(Rules::ADD_FORMATS) {
                        let parts = [self.format_operand(a)?, self.format_operand(b)?];
                        return self.concat(&parts).map(Some);
                    }
                }
                if rules.has(Rules::ADD_LISTS) {
                    if let (Some(ka), Some(kb)) = (a.table_kind(), b.table_kind()) {
                        if ka == kb && matches!(ka, abi::LIST | abi::TUPLE) {
                            let joined = copies::joined(self, ka, |f| for v in [a, b] { f(copies::Source::all(v)) })?;
                            let (la, lb) = (a.with_table(|t| (t.labels, t.name.clone())), b.read_table(|t| t.labels));
                            if let (Some((labels, class)), Some(other)) = (la, lb) {
                                if labels == other && labels != (0, 0) {
                                    joined.with_table(|t| { t.labels = labels; t.name = class; });
                                }
                            }
                            return Ok(Some(joined));
                        }
                    }
                }
            }
            MUL if rules.has(Rules::MUL_REPEATS) => {
                let (seq, count) = if self.sequence(a) { (a, b) } else if self.sequence(b) { (b, a) } else { return Ok(None) };
                let n = match self.operand(count, false) {
                    Some(n) if n.is_int() => n.int(),
                    _ => return self.raise(TYPE),
                };
                return self.repeat(seq, n).map(Some);
            }
            MOD if text_a && rules.has(Rules::PERCENT_FORMATS) => {
                let mut args = vec![a.clone()];
                if b.table_kind() == Some(abi::TUPLE) { args.extend(self.collect(b)?); } else { args.push(b.clone()); }
                return self.intrinsic(Intrinsic::TextFormatPercent, args).map(Some);
            }
            abi::ARITH_OR if a.table_kind() == Some(abi::MAP) && b.table_kind() == Some(abi::MAP) => {
                let merged = self.intrinsic(Intrinsic::MapCopy, vec![a.clone()])?;
                self.intrinsic(Intrinsic::MapUpdate, vec![merged.clone(), b.clone()])?;
                return Ok(Some(merged));
            }
            abi::ARITH_OR | abi::ARITH_AND | abi::ARITH_XOR | SUB
                if a.table_kind() == Some(abi::SET) && b.table_kind() == Some(abi::SET) =>
            {
                let id = match op {
                    abi::ARITH_OR => Intrinsic::SetUnion,
                    abi::ARITH_AND => Intrinsic::SetIntersection,
                    abi::ARITH_XOR => Intrinsic::SetSymmetricDifference,
                    _ => Intrinsic::SetDifference,
                };
                return self.intrinsic(id, vec![a.clone(), b.clone()]).map(Some);
            }
            _ => {}
        }
        Ok(None)
    }

    fn sequence(&self, v: &Value) -> bool {
        v.is_text() || matches!(v.table_kind(), Some(abi::LIST | abi::TUPLE))
    }

    fn repeat(&self, seq: &Value, n: i64) -> Res<Value> {
        if v_is_text(seq) {
            return self.intrinsic(Intrinsic::TextRepeat, vec![seq.clone(), Value::int(n.max(0))]);
        }
        let kind = seq.table_kind().unwrap_or(abi::LIST);
        let items = self.collect(seq)?;
        let times = usize::try_from(n.max(0)).unwrap_or(usize::MAX);
        if !items.len().checked_mul(times).is_some_and(|total| total <= MAX_REPEAT) { return self.exhausted(); }
        let mut out = Vec::new();
        self.try_storage(|| out.try_reserve(items.len() * times).ok())?;
        for _ in 0..times { out.extend(items.iter().cloned()); }
        self.new_list(kind, out)
    }

    fn int_op(&self, op: u32, a: i64, b: i64, narrow: bool) -> Res<Value> {
        let rules = self.rules();
        let checked = rules.has(Rules::CHECKED_INTEGERS);
        let finish = |exact: Option<i64>, wrapped: i64| -> Res<Value> {
            if narrow {
                match exact {
                    Some(v) if i32::try_from(v).is_ok() => Ok(int32(v as i32)),
                    _ if checked => self.raise(abi::OVERFLOW),
                    _ => Ok(int32(wrapped as i32)),
                }
            } else {
                match exact {
                    Some(v) => Ok(Value::int(v)),
                    None if self.promotes() => self.promote(op, a, b),
                    None if checked => self.raise(abi::OVERFLOW),
                    None => Ok(Value::int(wrapped)),
                }
            }
        };
        match op {
            ADD => finish(a.checked_add(b), a.wrapping_add(b)),
            SUB => finish(a.checked_sub(b), a.wrapping_sub(b)),
            MUL => finish(a.checked_mul(b), a.wrapping_mul(b)),
            DIV if rules.has(Rules::TRUE_DIVISION) => {
                if b == 0 && rules.has(Rules::ZERO_DIVISION_THROWS) { return self.zero_division(); }
                Ok(Value::num(a as f64 / b as f64))
            }
            DIV | IDIV | MOD if b == 0 => self.zero_division(),
            DIV => finish(a.checked_div(b), a.wrapping_div(b)),
            IDIV if rules.has(Rules::FLOOR_MOD) => finish(floor_div(a, b), a.wrapping_div(b)),
            IDIV => finish(a.checked_div(b), a.wrapping_div(b)),
            MOD if rules.has(Rules::FLOOR_MOD) => finish(Some(floor_rem(a, b)), floor_rem(a, b)),
            MOD => finish(Some(a.wrapping_rem(b)), a.wrapping_rem(b)),
            POW => {
                if rules.has(Rules::INTEGER_POWER) && b >= 0 {
                    let (exact, wrapped) = int_pow(a, b as u64);
                    finish(exact, wrapped)
                } else {
                    self.float_op(op, Nv::Float(a as f64), Nv::Float(b as f64))
                }
            }
            _ => self.raise(abi::MALFORMED),
        }
    }

    fn float_op(&self, op: u32, x: Nv, y: Nv) -> Res<Value> {
        let rules = self.rules();
        let single_part = |n: Nv| matches!(n, Nv::Float32(_) | Nv::Int32(_));
        let single = single_part(x) && single_part(y) && matches!((x, y), (Nv::Float32(_), _) | (_, Nv::Float32(_)));
        let (a, b) = (x.float(), y.float());
        let zero_throws = rules.has(Rules::ZERO_DIVISION_THROWS);
        let r = match op {
            ADD | SUB | MUL => ArithOp::ieee(match op { ADD => ArithOp::Add, SUB => ArithOp::Sub, _ => ArithOp::Mul }, a, b).unwrap_or(f64::NAN),
            DIV | IDIV | MOD if b == 0.0 && zero_throws => return self.zero_division(),
            DIV => a / b,
            IDIV if rules.has(Rules::FLOOR_MOD) => libm::floor(a / b),
            IDIV => libm::trunc(a / b),
            MOD if rules.has(Rules::FLOOR_MOD) => if rules.has(Rules::DOUBLE_NUMBERS) { a - libm::floor(a / b) * b } else { lumen_common::scalar::floor_mod(a, b) },
            MOD => fmod(a, b),
            POW => {
                if zero_throws && a == 0.0 && b < 0.0 { return self.raise(abi::ZERO_DIVISION); }
                if rules.has(Rules::INDEFINITE_POWER) { lumen_common::ecma_math::pow(a, b, libm::pow) } else { libm::pow(a, b) }
            }
            _ => return self.raise(abi::MALFORMED),
        };
        Ok(if single { Value::plain(Word::float32(r as f32)) } else { Value::num(r) })
    }

    fn shift(&self, op: u32, l: i64, n: i64) -> Res<i64> {
        let rules = self.rules();
        let (op, n) = if n < 0 {
            if rules.checks_bit_rhs() { return self.raise(abi::DOMAIN); }
            (if op == abi::ARITH_SHL { abi::ARITH_USHR } else { abi::ARITH_SHL }, n.unsigned_abs())
        } else {
            (op, n as u64)
        };
        Ok(match op {
            abi::ARITH_SHL if n >= 64 => if l != 0 && rules.has(Rules::CHECKED_INTEGERS) { return self.raise(abi::OVERFLOW) } else { 0 },
            abi::ARITH_SHL => {
                let r = l.wrapping_shl(n as u32);
                if rules.has(Rules::CHECKED_INTEGERS) && (r >> n) != l { return self.raise(abi::OVERFLOW); }
                r
            }
            abi::ARITH_SHR => if n >= 64 { if l < 0 { -1 } else { 0 } } else { l >> n },
            _ => if n >= 64 { 0 } else { ((l as u64) >> n) as i64 },
        })
    }

    fn bitwise(&self, op: u32, x: Nv, y: Nv) -> Res<Value> {
        let rules = self.rules();
        // The operand tags describe storage. Coercing rules take precedence
        // over either integer representation, including two intrinsic results.
        if rules.number_bits() {
            return rules.bitwise_number(op, x.float(), y.float()).map_or_else(|| self.raise(abi::DOMAIN), |v| Ok(Value::num(v)));
        }
        if let (Nv::Int32(l), Nv::Int32(r)) = (x, y) {
            return rules.bitwise_i32(op, l, r).map_or_else(|| self.raise(abi::DOMAIN), |v| Ok(int32(v)));
        }
        if x.is_int() && y.is_int() { return self.wide_bitwise(op, x.int(), y.int()); }
        match (exact_i64(x.float()), exact_i64(y.float())) {
            (Some(l), Some(r)) => self.wide_bitwise(op, l, r),
            _ => self.raise(TYPE),
        }
    }

    fn wide_bitwise(&self, op: u32, l: i64, r: i64) -> Res<Value> {
        #[cfg(feature = "aot-bigint")]
        if op == abi::ARITH_SHL && self.promotes() && l != 0 && r > 0 && (r >= 64 || (l.wrapping_shl(r as u32) >> r) != l) {
            return self.big_op(op, &lumen_common::bigint::BigInt::from_i64(l), &lumen_common::bigint::BigInt::from_i64(r));
        }
        Ok(Value::int(match op {
            abi::ARITH_AND => l & r,
            abi::ARITH_OR => l | r,
            abi::ARITH_XOR => l ^ r,
            _ => self.shift(op, l, r)?,
        }))
    }

    fn not_negatable<T>(&self, v: &Value) -> Res<T> {
        self.raise_with(TYPE, abi::MSG_NEGATE, alloc::vec![self.kind_name(v)])
    }

    fn negate(&self, v: &Value) -> Res<Value> {
        #[cfg(feature = "aot-bigint")]
        if let Some(r) = self.big_negate(v) { return r; }
        if self.is_object(v) {
            return match self.call_hook(v, Hook::Neg, vec![])? { Some(r) => Ok(r), None => {
                if self.rules().has(Rules::COMPONENTWISE_VALUES) && v.table_kind() == Some(abi::VALUE) {
                    self.componentwise(SUB, &Value::num(0.0), v)
                } else {
                    self.negate_object(v)
                }
            } };
        }
        let checked = self.rules().has(Rules::CHECKED_INTEGERS);
        match self.operand(v, true) {
            Some(Nv::Int(i)) => match i.checked_neg() {
                Some(n) => Ok(Value::int(n)),
                None if self.promotes() => self.promote(SUB, 0, i),
                None if checked => self.raise(abi::OVERFLOW),
                None => Ok(Value::int(i)),
            },
            Some(Nv::Int32(i)) => match i.checked_neg() {
                Some(n) => Ok(int32(n)),
                None if checked => self.raise(abi::OVERFLOW),
                None => Ok(int32(i)),
            },
            Some(Nv::Float(f)) => Ok(Value::num(-f)),
            Some(Nv::Float32(f)) => Ok(Value::plain(Word::float32(-f))),
            None => self.negate_object(v),
        }
    }

    fn negate_object(&self, v: &Value) -> Res<Value> {
        if text::is_symbol(v) { self.refuse_symbol("number")?; }
        match self.primitive(v, "number")? { Some(p) => self.negate(&p), None => self.not_negatable(v) }
    }

    /// `v + by` in the kind of number `v` is, overflowing as addition does. Other values become numbers first.
    pub(super) fn increment(&self, v: &Value, by: i32) -> Res<Value> {
        let (by, step) = (i64::from(by), abi::float_step(by));
        #[cfg(feature = "aot-bigint")]
        if let Some(big) = self.big_value(v) {
            return self.big_op(ADD, &big, &lumen_common::bigint::BigInt::from_i64(by));
        }
        match self.plain_number(v) {
            Some(Nv::Int(i)) => self.int_op(ADD, i, by, false),
            Some(Nv::Int32(i)) => self.int_op(ADD, i64::from(i), by, true),
            Some(Nv::Float(f)) => Ok(Value::num(f + step)),
            Some(Nv::Float32(f)) => Ok(Value::plain(Word::float32(f + step as f32))),
            None => match self.primitive(v, "number")? {
                Some(given) => self.increment(&given, by as i32),
                None => Ok(Value::num(self.to_num(v)? + step)),
            },
        }
    }

    fn complement(&self, v: &Value) -> Res<Value> {
        #[cfg(feature = "aot-bigint")]
        if let Some(r) = self.big_complement(v) { return r; }
        if self.is_object(v) {
            return match self.call_hook(v, Hook::Invert, vec![])? { Some(r) => Ok(r), None => self.complement_object(v) };
        }
        let rules = self.rules();
        match self.operand(v, true) {
            Some(n) if rules.has(Rules::COERCES_TO_NUMBER) => Ok(Value::num(rules.invert_number(n.float()))),
            Some(Nv::Int(i)) => Ok(Value::int(!i)),
            Some(Nv::Int32(i)) => Ok(int32(!i)),
            Some(n) if rules.has(Rules::UNSIGNED_BITS) => Ok(Value::num(rules.invert_number(n.float()))),
            Some(n) => exact_i64(n.float()).map_or_else(|| self.raise(TYPE), |i| Ok(Value::int(!i))),
            None => self.complement_object(v),
        }
    }

    fn complement_object(&self, v: &Value) -> Res<Value> {
        if text::is_symbol(v) { self.refuse_symbol("number")?; }
        match self.primitive(v, "number")? { Some(p) => self.complement(&p), None => self.raise(TYPE) }
    }

    fn length_of(&self, v: &Value) -> Res<Value> {
        if v.is_text() { return Ok(Value::int(self.text_units(v) as i64)); }
        if v.table_kind().is_none() {
            return if v.tag() <= abi::HOLE && self.rules().has(Rules::NIL_IS_EMPTY) { Ok(Value::int(0)) } else { self.raise_with(TYPE, abi::MSG_LENGTH, alloc::vec![self.kind_name(v)]) };
        }
        if let Some(h) = self.hook(v, Hook::Len) { return self.call_value(&h, vec![v.clone()]); }
        Ok(Value::int(self.length(v)? as i64))
    }

    fn join(&self, parts: &[Value]) -> Res<Value> {
        let strict = self.rules().has(Rules::STRICT_CONCAT);
        let mut texts = Vec::new();
        self.try_storage(|| texts.try_reserve(parts.len()).ok())?;
        for (i, part) in parts.iter().enumerate() {
            if strict && !part.is_text() && (self.plain_number(part).is_none() || part.tag() == abi::BOOL) {
                let (lhs, rhs) = if i + 1 < parts.len() { (part, &parts[i + 1]) } else { (&parts[i.saturating_sub(1)], part) };
                return self.raise_with(TYPE, abi::MSG_CONCAT, alloc::vec![self.kind_name(lhs), self.kind_name(rhs)]);
            }
            texts.push(self.format_operand(part)?);
        }
        self.concat(&texts)
    }

    fn concat_all(&self, parts: Vec<Value>) -> Res<Value> {
        if !parts.iter().any(|p| self.is_object(p)) { return self.join(&parts); }
        let Some((last, rest)) = parts.split_last() else { return self.join(&parts) };
        let mut acc = last.clone();
        for part in rest.iter().rev() {
            acc = if self.is_object(part) || self.is_object(&acc) {
                match self.dispatch_hooks(Hook::Concat, None, part, &acc)? {
                    Some(v) => v,
                    None => self.join(&[part.clone(), acc])?,
                }
            } else {
                self.join(&[part.clone(), acc])?
            };
        }
        Ok(acc)
    }

    pub(in crate::managed::dynamic) fn convert(&self, v: &Value, tag: u32, mode: u32) -> Res<Value> {
        let source = match v.tag() {
            abi::BOOL => Some(Nv::Int(i64::from(v.word().bits != 0))),
            _ => self.operand(v, true),
        };
        match tag {
            abi::BOOL => Ok(Value::bool(self.truthy(v)?)),
            abi::REF => self.format_operand(v),
            abi::NUM => source.map(|n| Value::num(n.float())).map_or_else(|| self.raise(TYPE), Ok),
            abi::FLOAT32 => source.map(|n| Value::plain(Word::float32(n.float() as f32))).map_or_else(|| self.raise(TYPE), Ok),
            abi::INT => {
                let Some(n) = source else { return self.raise(TYPE) };
                if n.is_int() { return Ok(Value::int(n.int())); }
                let f = n.float();
                match exact_i64(libm::trunc(f)) {
                    Some(i) => Ok(Value::int(i)),
                    None if mode == 2 => self.raise(abi::OVERFLOW),
                    None if mode == 3 && f >= TWO_63 => Ok(Value::int((((f - TWO_63) as u64) | (1 << 63)) as i64)),
                    None => Ok(Value::int(f as i64)),
                }
            }
            abi::INT32 => {
                let Some(n) = source else { return self.raise(TYPE) };
                let (exact, saturated, wrapped) = if n.is_int() {
                    let i = n.int();
                    (i32::try_from(i).ok(), i.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32, i as i32)
                } else {
                    let f = libm::trunc(n.float());
                    (exact_i64(f).and_then(|i| i32::try_from(i).ok()), f as i32, trunc_i32_wrapping(f))
                };
                match (exact, mode) {
                    (Some(i), _) => Ok(int32(i)),
                    (None, 2) => self.raise(abi::OVERFLOW),
                    (None, 1) => Ok(int32(saturated)),
                    (None, _) => Ok(int32(wrapped)),
                }
            }
            _ => self.raise(TYPE),
        }
    }

    fn for_prepare(&self, regs: &Regs, a: u32) -> Res<bool> {
        let (limit, step, index) = (regs.get(a), regs.get(a + 1), regs.get(a + 2));
        let (Some(l), Some(s), Some(i)) = (self.operand(&limit, true), self.operand(&step, true), self.operand(&index, true))
            else { return self.raise(TYPE) };
        if i.is_int() && s.is_int() {
            let (i, s) = (i.int(), s.int());
            if s == 0 && !super::library::strict_calls(self) { return self.raise(abi::ZERO_DIVISION); }
            let l = if l.is_int() {
                l.int()
            } else {
                let f = l.float();
                if f.is_nan() { return Ok(false); }
                if f >= TWO_63 { i64::MAX } else if f < -TWO_63 { i64::MIN }
                else if s > 0 { libm::floor(f) as i64 } else { libm::ceil(f) as i64 }
            };
            regs.set(a, Value::int(l));
            regs.set(a + 1, Value::int(s));
            regs.set(a + 2, Value::int(i));
            return Ok(if s > 0 { i <= l } else { i >= l });
        }
        let (l, s, i) = (l.float(), s.float(), i.float());
        if s == 0.0 && !super::library::strict_calls(self) { return self.raise(abi::ZERO_DIVISION); }
        regs.set(a, Value::num(l));
        regs.set(a + 1, Value::num(s));
        regs.set(a + 2, Value::num(i));
        Ok(if s > 0.0 { i <= l } else { i >= l })
    }

    fn for_advance(&self, regs: &Regs, a: u32) -> Res<bool> {
        let (limit, step, index) = (regs.word(a), regs.word(a + 1), regs.word(a + 2));
        if limit.tag == abi::INT && step.tag == abi::INT && index.tag == abi::INT {
            let (l, s) = (limit.bits as i64, step.bits as i64);
            let Some(next) = (index.bits as i64).checked_add(s) else { return Ok(false) };
            regs.set(a + 2, Value::int(next));
            return Ok(if s > 0 { next <= l } else { next >= l });
        }
        if limit.tag == abi::NUM && step.tag == abi::NUM && index.tag == abi::NUM {
            let (l, s) = (f64::from_bits(limit.bits), f64::from_bits(step.bits));
            let next = f64::from_bits(index.bits) + s;
            regs.set(a + 2, Value::num(next));
            return Ok(if s > 0.0 { next <= l } else { next >= l });
        }
        self.raise(TYPE)
    }
}

fn v_is_text(v: &Value) -> bool { v.is_text() }

service! {
    fn lumen_d1_copy(ctx, r, a, b, c, imm) {
        r.set(a, r.get(b));
        Ok(())
    }
    fn lumen_d1_clear(ctx, r, a, b, c, imm) {
        if b == 0 { r.peek(a, |v| ctx.t_open_spares(v)); }
        for i in a..=a.saturating_add(b) { r.set(i, Value::NIL); }
        Ok(())
    }
    fn lumen_d1_load(ctx, r, a, b, c, imm) {
        r.set(a, ctx.constant(imm).clone());
        Ok(())
    }
    fn lumen_d1_arith(ctx, r, a, b, c, imm) {
        if imm & 0xff == ADD && ctx.rules().has(Rules::ADD_TEXT) {
            let constant = (imm & abi::CONSTANT != 0).then(|| ctx.constant(c));
            if a == b && (constant.is_some() || c != a)
                && ctx.append_quick(&r, a, constant.map_or_else(|| r.word(c), Value::word)) { return Ok(()); }
            let joined = r.peek(b, |x| match constant {
                Some(y) => ctx.join_plain(x, y),
                None => r.peek(c, |y| ctx.join_plain(x, y)),
            });
            if let Some(v) = joined {
                r.set(a, v?);
                return Ok(());
            }
        }
        let x = r.get(b);
        let y = if imm & abi::CONSTANT != 0 { ctx.constant(c).clone() } else { r.get(c) };
        let op = imm & 0xff;
        if imm & abi::IN_PLACE != 0 && x.table_kind() == Some(abi::OBJECT) {
            if let Some(done) = ctx.arithmetic_by_role(Hook::InplaceOp, op, &x, &y)? {
                r.set(a, done);
                return Ok(());
            }
        }
        let extend = imm & abi::IN_PLACE != 0 && op == ADD && x.table_kind() == Some(abi::LIST)
            && ctx.rules().has(Rules::ADD_LISTS);
        let v = if extend {
            ctx.intrinsic(Intrinsic::ListExtend, vec![x.clone(), y])?
        } else {
            ctx.arith(op, &x, &y)?
        };
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_neg(ctx, r, a, b, c, imm) {
        let v = ctx.negate(&r.get(b))?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_increment(ctx, r, a, b, c, imm) {
        let v = ctx.increment(&r.get(b), imm as i32)?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_invert(ctx, r, a, b, c, imm) {
        let v = ctx.complement(&r.get(b))?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_test(ctx, r, a, b, c, imm) {
        let t = ctx.truthy(&r.get(b))?;
        r.set(a, Value::bool(t != (imm != 0)));
        Ok(())
    }
    fn lumen_d1_is_kind(ctx, r, a, b, c, imm) {
        let kind = super::library::kind_of(ctx, &r.get(b));
        r.set(a, Value::bool(crate::kind::Kinds(imm).has(kind) != (c != 0)));
        Ok(())
    }
    fn lumen_d1_compare(ctx, r, a, b, c, imm) {
        let plain = match imm {
            0 | 1 | abi::CMP_STRICT => r.peek(b, |x| r.peek(c, |y| ctx.plainly_equal(x, y, imm == abi::CMP_STRICT))).map(|same| same != (imm == 1)),
            2..=5 => r.peek(b, |x| r.peek(c, |y| super::text::plain_order(ctx, x, y))).map(|order| CMP_ORDER[imm as usize].holds(order)),
            _ => None,
        };
        let t = match plain { Some(t) => t, None => ctx.compare(imm, &r.get(b), &r.get(c))? };
        r.set(a, Value::bool(t));
        Ok(())
    }
    fn lumen_d1_len(ctx, r, a, b, c, imm) {
        let v = match ctx.length_of(&r.get(b))? {
            n if n.tag() == abi::INT && ctx.rules().has(Rules::DOUBLE_NUMBERS) => Value::num(n.word().bits as i64 as f64),
            n => n,
        };
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_concat(ctx, r, a, b, c, imm) {
        let count = c.saturating_sub(b).saturating_add(1);
        let v = match ctx.concat_quick(&r, b, count, (a == b || imm == 1).then_some(a)) {
            Some(v) => v?,
            None => ctx.concat_all(r.list(ctx, b, count)?)?,
        };
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_convert(ctx, r, a, b, c, imm) {
        let v = ctx.convert(&r.get(b), imm, c)?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_for_prep(ctx, r, a, b, c, imm) {
        let runs = ctx.for_prepare(&r, a)?;
        r.set(b, Value::bool(runs));
        Ok(())
    }
    fn lumen_d1_for_loop(ctx, r, a, b, c, imm) {
        let goes = ctx.for_advance(&r, a)?;
        r.set(b, Value::bool(goes));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_operands_follow_the_host_number_representation() {
        use crate::managed::dynamic::image::tests::with_names;
        let rules = Rules::COERCES_TO_NUMBER.with(Rules::TEXT_TO_NUMBER);
        with_names(rules.with(Rules::DOUBLE_NUMBERS), &[], |ctx| {
            let text = |s: &str| ctx.new_text(s).unwrap();
            let arithmetic = |op, x: &str, y: &str| ctx.arith(op, &text(x), &text(y)).unwrap();
            assert_eq!(arithmetic(MUL, "-0", "1").word(), Word::num(-0.0));
            assert_eq!(arithmetic(SUB, "9007199254740993", "9007199254740992").word(), Word::num(0.0));
            assert!(arithmetic(MOD, "1", "0").as_num().unwrap().is_nan());
        });
        with_names(rules, &[], |ctx| {
            assert!(matches!(ctx.text_number(&ctx.new_text("4").unwrap()), Some(Nv::Int(4))));
        });
    }

    #[test]
    fn objects_stand_for_their_primitive_only_where_the_rule_says_so() {
        use crate::managed::dynamic::image::tests::with_hooks;
        let plain = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::COERCES_TO_NUMBER).with(Rules::TEXT_TO_NUMBER).with(Rules::DOUBLE_NUMBERS)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        let hooks = [(Hook::ToFloat, 0), (Hook::ToPrimitive, 1)];
        let list = |ctx: &Context, n: f64| ctx.new_list(abi::LIST, vec![Value::num(n)]).unwrap();
        with_hooks(plain.with(Rules::OBJECT_PRIMITIVES), &["valueOf", "toPrimitive"], &[], &hooks, |ctx| {
            let (three, ten) = (list(ctx, 3.0), list(ctx, 10.0));
            assert_eq!(ctx.negate(&three).unwrap().word(), Word::num(-3.0));
            assert_eq!(ctx.complement(&three).unwrap().word(), Word::num(-4.0));
            assert_eq!(ctx.to_int(&three), Ok(3));
            assert_eq!(ctx.arith(MUL, &three, &ten).unwrap().word(), Word::num(30.0));
            // A number and a list compare as numbers, two lists as their texts.
            assert_eq!(ctx.compare(2, &three, &Value::num(10.0)), Ok(true));
            assert_eq!(ctx.compare(2, &three, &ten), Ok(false));
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            assert_eq!(ctx.to_int(&object), Ok(0));
            assert!(ctx.to_num(&object).unwrap().is_nan());
            // Each method answers with the length of its argument, the hint here.
            let length = Value::plain(Word::native(Intrinsic::Length as u32));
            ctx.raw_set(&object, ctx.constant(1).clone(), length).unwrap();
            assert_eq!(ctx.to_num(&object), Ok(6.0));
            assert_eq!(ctx.primitive(&object, "default").unwrap().unwrap().as_num(), Some(7.0));
            ctx.raw_set(&object, ctx.constant(1).clone(), Value::num(1.0)).unwrap();
            assert_eq!(ctx.to_num(&object), Err(EXCEPTION));
            assert_eq!(ctx.pending.replace(0), TYPE);
            assert!(ctx.primitive(&Value::num(1.0), "number").unwrap().is_none());
        });
        with_hooks(plain, &["valueOf"], &[], &hooks[..1], |ctx| {
            let three = list(ctx, 3.0);
            assert_eq!(ctx.to_int(&three), Err(EXCEPTION));
            assert_eq!(ctx.pending.replace(0), TYPE);
            assert_eq!(ctx.negate(&three).unwrap_err(), EXCEPTION);
            assert_eq!(ctx.pending.replace(0), TYPE);
        });
    }

    #[test]
    fn a_wrapper_stands_for_its_primitive_and_an_object_without_a_library_for_none() {
        use crate::managed::dynamic::image::tests::with_names;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::COERCES_TO_NUMBER).with(Rules::DOUBLE_NUMBERS).with(Rules::TEXT_TO_NUMBER).with(Rules::PROTOTYPE_FIELD)
            .with(Rules::OBJECT_PRIMITIVES);
        with_names(rules, &[], |ctx| {
            let wrap = |v: Value| ctx.new_table(Table::wrapper(Value::NIL, v)).unwrap();
            let (seven, text) = (wrap(Value::num(7.0)), wrap(ctx.new_text("12").unwrap()));
            assert_eq!(ctx.arith(ADD, &seven, &Value::num(1.0)).unwrap().word(), Word::num(8.0));
            assert_eq!(ctx.arith(MUL, &text, &seven).unwrap().word(), Word::num(84.0));
            assert_eq!(ctx.display(&seven, false).unwrap(), "7");
            assert!(ctx.primitive(&seven, "string").unwrap().unwrap().is_text());
            let bare = ctx.new_object_with(abi::OBJECT, &Value::NULL).unwrap();
            for on in [&bare, &ctx.new_object_with(abi::OBJECT, &bare).unwrap()] {
                assert_eq!(ctx.to_num(on), Err(EXCEPTION));
                assert_eq!(ctx.pending.replace(0), TYPE);
            }
        });
    }

    #[test]
    fn library_functions_convert_arguments_only_where_the_rule_says_so() {
        use crate::managed::dynamic::image::tests::with_names;
        use Intrinsic as I;
        let plain = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::COERCES_TO_NUMBER).with(Rules::DOUBLE_NUMBERS).with(Rules::PARSES_PREFIXES);
        for converts in [false, true] {
            let rules = if converts { plain.with(Rules::CONVERTS_ARGUMENTS) } else { plain };
            with_names(rules, &[], |ctx| {
                let find = ctx.intrinsic(I::TextFind, vec![ctx.new_text("is true").unwrap(), Value::bool(true)]);
                if converts { assert_eq!(find.unwrap().as_num(), Some(3.0)); } else {
                    assert_eq!(find.unwrap_err(), EXCEPTION);
                    assert_eq!(ctx.pending.replace(0), TYPE);
                }
                let numbers = || ctx.new_list(abi::LIST, vec![Value::int(1), Value::int(2)]).unwrap();
                let kept = |args: &[Value]| {
                    let list = numbers();
                    let mut all = vec![list.clone()];
                    all.extend(args.iter().cloned());
                    ctx.intrinsic(I::ListSplice, all).unwrap();
                    ctx.length(&list).unwrap()
                };
                assert_eq!(kept(&[Value::int(0)]), 0);
                assert_eq!(kept(&[Value::int(0), Value::NIL]), if converts { 2 } else { 0 });
                assert_eq!(kept(&[]), if converts { 2 } else { 0 });
            });
        }
    }

    #[test]
    fn bitwise_coercion_precedes_integer_tags_and_keeps_domain_checks() {
        use crate::managed::dynamic::image::tests::with_names;
        let coerces = Rules::COERCES_TO_NUMBER;
        with_names(coerces, &[], |ctx| {
            let shift = |x: Value, y: Value| ctx.arith(abi::ARITH_USHR, &x, &y).unwrap().word();
            assert_eq!(shift(int32(-1), int32(0)), Word::num(4294967295.0));
            assert_eq!(shift(Value::int(-1), int32(32)), Word::num(4294967295.0));
            assert_eq!(shift(int32(-1), Value::int(-1)), Word::num(1.0));
            assert_eq!(shift(Value::int(9_007_199_254_740_993), int32(0)), Word::num(0.0));
            assert_eq!(ctx.arith(abi::ARITH_OR, &int32(-2), &int32(1)).unwrap().word(), Word::num(-1.0));
            assert_eq!(ctx.complement(&Value::int(1 << 32)).unwrap().word(), Word::num(-1.0));
            assert_eq!(ctx.complement(&int32(0)).unwrap().word(), Word::num(-1.0));
        });
        with_names(Rules::default(), &[], |ctx| {
            assert_eq!(ctx.arith(abi::ARITH_USHR, &int32(-1), &int32(0)).unwrap().word(), Word::int32(-1));
            assert_eq!(ctx.arith(abi::ARITH_SHL, &Value::int(1), &int32(32)).unwrap().word(), Word::int(1 << 32));
        });
        with_names(Rules::UNSIGNED_BITS, &[], |ctx| {
            assert_eq!(ctx.arith(abi::ARITH_OR, &int32(-1), &int32(0)).unwrap().word(), Word::num(4294967295.0));
            assert_eq!(ctx.complement(&int32(0)).unwrap().word(), Word::int32(-1));
        });
        for rules in [coerces.with(Rules::CHECKED_INTEGERS), Rules::MATH_DOMAIN_ERRORS] {
            with_names(rules, &[], |ctx| {
                assert_eq!(ctx.arith(abi::ARITH_XOR, &int32(1), &int32(-1)).unwrap_err(), EXCEPTION);
                assert_eq!(ctx.pending.replace(0), abi::DOMAIN);
            });
        }
    }

    #[test]
    fn integers_and_doubles_order_exactly() {
        assert_eq!(order_int_float(i64::MAX, 9_223_372_036_854_775_808.0), Some(Ordering::Less));
        assert_eq!(order_int_float(3, 3.5), Some(Ordering::Less));
        assert_eq!(order_int_float(-3, -3.5), Some(Ordering::Greater));
        assert_eq!(order_int_float(3, 3.0), Some(Ordering::Equal));
        assert_eq!(order_int_float(1, f64::NAN), None);
        assert_eq!(order_int_float(i64::MIN, -9_223_372_036_854_775_808.0), Some(Ordering::Equal));
        assert_eq!(order_int_float(9_007_199_254_740_993, 9_007_199_254_740_992.0), Some(Ordering::Greater));
    }

    #[test]
    fn powers_report_overflow_and_wrap() {
        assert_eq!(int_pow(2, 10), (Some(1024), 1024));
        assert_eq!(int_pow(-2, 3), (Some(-8), -8));
        assert_eq!(int_pow(7, 0), (Some(1), 1));
        let (exact, wrapped) = int_pow(2, 64);
        assert_eq!((exact, wrapped), (None, 0));
        assert_eq!(int_pow(3, 40).0, None);
    }

    #[test]
    fn floor_division_follows_the_divisor() {
        assert_eq!(floor_div(-7, 2), Some(-4));
        assert_eq!(floor_div(7, -2), Some(-4));
        assert_eq!(floor_div(i64::MIN, -1), None);
        assert_eq!(floor_rem(-7, 2), 1);
        assert_eq!(floor_rem(7, -2), -1);
        assert_eq!(floor_rem(i64::MIN, -1), 0);
        assert_eq!(lumen_common::scalar::floor_mod(-1.0, 3.0), 2.0);
    }

    #[test]
    fn texts_are_in_the_order_of_their_units() {
        use crate::managed::dynamic::image::tests::with_names;
        use crate::aot_abi::{BYTES, CODE_POINTS, UTF16, ZERO_BASED};
        for (mode, order) in [(BYTES, Ordering::Less), (CODE_POINTS, Ordering::Less), (UTF16, Ordering::Greater)] {
            with_names(Rules::new(ZERO_BASED, mode, abi::NumberFormat::Shortest), &[], |ctx| {
                let text = |s: &str| ctx.new_text(s).unwrap();
                for start in ["", "a start that needs a buffer "] {
                    let [low, high] = ["\u{ffff}", "\u{10000}"].map(|end| ctx.concat(&[text(start), text(end)]).unwrap());
                    for (op, wanted) in [(2, order.is_lt()), (3, order.is_le()), (4, order.is_gt()), (5, order.is_ge())] {
                        assert_eq!(ctx.compare(op, &low, &high).unwrap(), wanted);
                        assert_eq!(ctx.compare(op, &low, &low).unwrap(), op % 2 == 1);
                    }
                }
            });
        }
    }

    #[test]
    fn number_classes_compare_across_widths() {
        assert_eq!(num_cmp(Nv::Int32(2), Nv::Float(2.0)), Some(Ordering::Equal));
        assert_eq!(num_cmp(Nv::Float32(0.5), Nv::Int(1)), Some(Ordering::Less));
        assert_eq!(num_cmp(Nv::Float(f64::NAN), Nv::Float(f64::NAN)), None);
        assert_eq!(exact_i64(9_223_372_036_854_775_808.0), None);
        assert_eq!(exact_i64(-9_223_372_036_854_775_808.0), Some(i64::MIN));
    }
}
