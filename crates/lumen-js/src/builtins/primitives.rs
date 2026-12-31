//! Split out of builtins/mod.rs (behavior-preserving move).

use super::declared::{ToBigInt, ToIndex};
use super::*;
use crate::bigint::JsBigInt;
use crate::embed_convert::{ArgCx, JsHost};
use lumen_bind::{FromArg, Slot, This};
use lumen_common::float::text::{self, NumberStyle::Ecma};

pub(crate) const NUMBER_CONSTANTS: &[(&str, f64)] = &[
    ("MAX_SAFE_INTEGER", 9007199254740991.0),
    ("MIN_SAFE_INTEGER", -9007199254740991.0),
    ("MAX_VALUE", f64::MAX),
    ("MIN_VALUE", f64::from_bits(1)), // 5e-324, the smallest subnormal
    ("POSITIVE_INFINITY", f64::INFINITY),
    ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
    ("NaN", f64::NAN),
    ("EPSILON", f64::EPSILON),
];

pub(super) fn install_number(it: &mut Interp) {
    let np = it.number_proto.clone();
    it.def_method(&np, "toLocaleString", 0, |i, this, args| {
        let n = this_number(i, &this)?;
        intl_delegate(
            i,
            "NumberFormat",
            arg(args, 0),
            arg(args, 1),
            "format",
            &[Value::Num(n)],
        )
    });
    it.def_method(&np, "toString", 1, nf_number_to_string);
    it.def_method(&np, "valueOf", 0, nf_number_value_of);
    it.install_builtins::<number_prototype::Module>(&np);
    it.def_method(&np, "toPrecision", 1, nf_number_to_precision);
    it.def_method(&np, "toFixed", 1, nf_number_to_fixed);

    let ctor = it.make_native("Number", 1, nf_number);
    ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(np.clone()), false, false, false),
    );
    np.borrow_mut()
        .props
        .insert("constructor", Property::builtin(Value::Obj(ctor.clone())));
    // The numeric constants are { writable:false, enumerable:false, configurable:false }.
    for &(name, val) in NUMBER_CONSTANTS {
        ctor.borrow_mut()
            .props
            .insert(name, Property::data(Value::Num(val), false, false, false));
    }
    it.def_method(&ctor, "isNaN", 1, nf_number_is_nan);
    it.def_method(&ctor, "isFinite", 1, nf_number_is_finite);
    it.install_builtins::<number_functions::Module>(&ctor);
    it.def_method(&ctor, "isInteger", 1, nf_number_is_integer);
    set_builtin(&it.global, "Number", Value::Obj(ctor));
}

/// thisNumberValue as a receiver.
struct ThisNumber(f64);

impl<'a> FromArg<'a, JsHost> for ThisNumber {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        match v {
            Value::Num(n) => Ok(ThisNumber(*n)),
            _ => cx.with_ctx(|i| this_number(i, v)).map(ThisNumber),
        }
    }
}

#[lumen_bind::module(name = "Number")]
mod number_prototype {
    use super::*;

    #[op(pure, hint(js(builtin)))]
    pub fn to_exponential(i: &mut Interp, this: This<ThisNumber>, fraction_digits: Value) -> Result<Value, Value> {
        let x = this.0.0;
        let f = ab(i.to_number(&fraction_digits))?;
        let f = if f.is_nan() { 0.0 } else { f.trunc() };
        if x.is_nan() {
            return Ok(Value::str("NaN"));
        }
        if x.is_infinite() {
            return Ok(Value::str(if x > 0.0 { "Infinity" } else { "-Infinity" }));
        }
        if !(0.0..=100.0).contains(&f) {
            return Err(i.make_error("RangeError", "toExponential() argument must be between 0 and 100"));
        }
        let digits = (!matches!(fraction_digits, Value::Undefined)).then_some(f as usize);
        Ok(Value::from_string(text::to_exponential(x, digits, Ecma)))
    }
}

#[lumen_bind::module(name = "Number")]
mod number_functions {
    use super::*;

    #[op(pure, hint(js(builtin)))]
    pub fn is_safe_integer(value: Value) -> bool {
        matches!(value, Value::Num(n) if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9007199254740991.0)
    }
}

pub(super) fn nf_number_to_precision(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let n = this_number(i, &this)?;
    if matches!(arg(args, 0), Value::Undefined) {
        return Ok(Value::Str(i.number_text(n)));
    }
    let p = ab(i.to_number(&arg(args, 0)))?.trunc();
    if n.is_nan() {
        return Ok(Value::str("NaN"));
    }
    if n.is_infinite() {
        return Ok(Value::from_string(i.num_to_str(n)));
    }
    if !(1.0..=100.0).contains(&p) {
        return Err(i.make_error(
            "RangeError",
            "toPrecision() argument must be between 1 and 100",
        ));
    }
    Ok(Value::from_string(text::to_precision(n, p as usize, Ecma)))
}

pub(super) fn nf_number_to_fixed(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let n = this_number(i, &this)?;
    // ToIntegerOrInfinity(fractionDigits): undefined/NaN → 0, otherwise truncate toward zero.
    let raw = ab(i.to_number(&arg(args, 0)))?;
    let d = if raw.is_nan() { 0.0 } else { raw.trunc() };
    // Spec: fractionDigits in 0..=100, else RangeError (also guards a giant `format!`).
    if !(0.0..=100.0).contains(&d) {
        return Err(i.make_error(
            "RangeError",
            "toFixed() digits argument must be between 0 and 100",
        ));
    }
    if d == 0.0 && lumen_common::float::IntegerBuffer::exact_value(n).is_some() {
        return Ok(Value::Str(i.number_text(n)));
    }
    Ok(Value::from_string(text::to_fixed(n, d as usize, Ecma)))
}

pub(super) fn nf_number_to_string(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let n = this_number(i, &this)?;
    let radix = match arg(args, 0) {
        Value::Undefined => 10.0,
        v => {
            let r = ab(i.to_number(&v))?;
            if r.is_nan() { 0.0 } else { r.trunc() }
        }
    };
    if !(2.0..=36.0).contains(&radix) {
        return Err(i.make_error("RangeError", "toString() radix must be between 2 and 36"));
    }
    if radix == 10.0 {
        Ok(Value::Str(i.number_text(n)))
    } else {
        Ok(Value::from_string(to_radix_string(n, radix as u32)))
    }
}

/// Number::toString(radix) for non-decimal radices: the shortest digit string that round-trips
/// (V8's DoubleToRadixCString): fraction digits stop once the remaining value is below half an ulp,
/// and integer digits beyond double precision are zeros.
fn to_radix_string(n: f64, radix: u32) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n.is_infinite() {
        return if n < 0.0 { "-Infinity" } else { "Infinity" }.to_string();
    }
    if n == 0.0 {
        return "0".to_string();
    }
    let chars = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let neg = n < 0.0;
    let value = n.abs();
    let radix_f = radix as f64;
    let mut integer = value.floor();
    let mut fraction = value - integer;
    let mut delta = (0.5 * (f64::from_bits(value.to_bits() + 1) - value)).max(f64::from_bits(1));
    let mut frac_digits: Vec<u8> = Vec::new();
    if fraction >= delta {
        loop {
            fraction *= radix_f;
            delta *= radix_f;
            let digit = fraction as usize;
            frac_digits.push(digit as u8);
            fraction -= digit as f64;
            if (fraction > 0.5 || (fraction == 0.5 && digit & 1 == 1)) && fraction + delta > 1.0 {
                loop {
                    match frac_digits.pop() {
                        None => {
                            integer += 1.0;
                            break;
                        }
                        Some(d) if (d as u32) + 1 < radix => {
                            frac_digits.push(d + 1);
                            break;
                        }
                        Some(_) => {}
                    }
                }
                break;
            }
            if fraction < delta {
                break;
            }
        }
    }
    let mut int_digits: Vec<u8> = Vec::new();
    while integer >= 9007199254740992.0 {
        integer /= radix_f;
        int_digits.push(b'0');
    }
    loop {
        let rem = integer % radix_f;
        int_digits.push(chars[rem as usize]);
        integer = (integer - rem) / radix_f;
        if integer <= 0.0 {
            break;
        }
    }
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.extend(int_digits.iter().rev().map(|&b| b as char));
    if !frac_digits.is_empty() {
        out.push('.');
        out.extend(frac_digits.iter().map(|&d| chars[d as usize] as char));
    }
    out
}

pub(super) fn install_boolean(it: &mut Interp) {
    let bp = it.boolean_proto.clone();
    it.def_method(&bp, "toString", 0, nf_boolean_to_string);
    it.def_method(&bp, "valueOf", 0, nf_boolean_value_of);
    let ctor = it.make_native("Boolean", 1, nf_boolean);
    ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(bp.clone()), false, false, false),
    );
    bp.borrow_mut()
        .props
        .insert("constructor", Property::builtin(Value::Obj(ctor.clone())));
    set_builtin(&it.global, "Boolean", Value::Obj(ctor));
}

pub(super) fn nf_number_value_of(i: &mut Interp, this: Value, _: &[Value]) -> Result<Value, Value> {
    Ok(Value::Num(this_number(i, &this)?))
}

pub(super) fn nf_boolean_to_string(i: &mut Interp, this: Value, _: &[Value]) -> Result<Value, Value> {
    Ok(Value::str(if this_boolean(i, &this)? { "true" } else { "false" }))
}

pub(super) fn nf_boolean_value_of(i: &mut Interp, this: Value, _: &[Value]) -> Result<Value, Value> {
    Ok(Value::Bool(this_boolean(i, &this)?))
}

pub(super) fn nf_boolean(i: &mut Interp, _this: Value, args: &[Value]) -> Result<Value, Value> {
    let b = Value::Bool(i.to_boolean(&arg(args, 0)));
    maybe_box(i, b)
}

/// thisBooleanValue: a Boolean primitive or Boolean wrapper, else TypeError.
fn this_boolean(i: &mut Interp, this: &Value) -> Result<bool, Value> {
    match this {
        Value::Bool(b) => Ok(*b),
        Value::Obj(o) => match o.borrow().bool_wrap() {
            Some(b) => Ok(b),
            None => Err(i.make_error(
                "TypeError",
                "Boolean method called on incompatible receiver",
            )),
        },
        _ => Err(i.make_error(
            "TypeError",
            "Boolean method called on incompatible receiver",
        )),
    }
}

/// thisSymbolValue: a Symbol primitive or Symbol wrapper object, else TypeError.
fn this_symbol(i: &Interp, this: &Value) -> Result<Rc<SymbolData>, Value> {
    match this {
        Value::Sym(s) => Ok(s.clone()),
        Value::Obj(o) => match o.borrow().sym_wrap() {
            Some(s) => Ok(s),
            None => Err(i.make_error("TypeError", "Symbol method called on incompatible receiver")),
        },
        _ => Err(i.make_error("TypeError", "Symbol method called on incompatible receiver")),
    }
}

/// thisSymbolValue as a receiver.
struct ThisSymbol(Rc<SymbolData>);

impl<'a> FromArg<'a, JsHost> for ThisSymbol {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        this_symbol(cx.interp(), v).map(ThisSymbol)
    }
}

/// The receiver of `description`, which has an error of its own.
struct Described(Rc<SymbolData>);

impl<'a> FromArg<'a, JsHost> for Described {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        let i = cx.interp();
        this_symbol(i, v)
            .map(Described)
            .map_err(|_| i.make_error("TypeError", "Symbol.prototype.description requires a symbol"))
    }
}

#[lumen_bind::module(name = "Symbol")]
mod symbol_prototype {
    use super::*;

    #[op(pure, hint(js(builtin)))]
    pub fn to_string(this: This<ThisSymbol>) -> Value {
        Value::from_string(this.0.0.shown())
    }

    #[op(pure, hint(js(builtin)))]
    pub fn value_of(this: This<ThisSymbol>) -> Value {
        Value::Sym(this.0.0)
    }

    #[op(pure, hint(js(getter)))]
    pub fn description(this: This<Described>) -> Value {
        this.0.0.description.clone().map_or(Value::Undefined, Value::Str)
    }
}

#[lumen_bind::module(name = "Symbol")]
mod symbol_functions {
    use super::*;

    #[op(name = "for", coerce, atomic, hint(js(builtin)))]
    pub fn registered(i: &mut Interp, key: &str) -> Value {
        if let Some(d) = crate::interpreter::sym_for_get(key) {
            return Value::Sym(d);
        }
        let sym = i.new_symbol(Some(Rc::from(key)));
        if let Value::Sym(d) = &sym {
            crate::interpreter::sym_for_insert(key.to_string(), d.clone());
        }
        sym
    }

    #[op(leaf, pure, hint(js(builtin)))]
    pub fn key_for(i: &mut Interp, symbol: Value) -> Result<Value, Value> {
        let Value::Sym(s) = symbol else {
            return Err(i.make_error("TypeError", "Symbol.keyFor: argument is not a Symbol"));
        };
        Ok(crate::interpreter::sym_for_key_of(&s).map(Value::from_string).unwrap_or(Value::Undefined))
    }
}

pub(super) fn install_symbol(it: &mut Interp) {
    let sp = it.symbol_proto.clone();
    it.install_builtins::<symbol_prototype::Module>(&sp);

    let ctor = it.make_native("Symbol", 0, |i, _this, args| {
        if i.constructing {
            return Err(i.make_error("TypeError", "Symbol is not a constructor"));
        }
        let desc = match arg(args, 0) {
            Value::Undefined => None,
            v => Some(ab(i.to_string(&v))?),
        };
        Ok(i.new_symbol(desc.map(Into::into)))
    });
    ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(sp.clone()), false, false, false),
    );
    sp.borrow_mut()
        .props
        .insert("constructor", Property::builtin(Value::Obj(ctor.clone())));

    // The intrinsic %Symbol% is cached so well-known-symbol lookups survive `globalThis.Symbol`
    // being replaced by user code.
    it.extra_protos.insert("%SymbolCtor%", ctor.clone());
    // Well-known symbols (each a unique, frozen instance on the constructor).
    for name in [
        "iterator",
        "asyncIterator",
        "hasInstance",
        "isConcatSpreadable",
        "match",
        "matchAll",
        "replace",
        "search",
        "species",
        "split",
        "toPrimitive",
        "toStringTag",
        "unscopables",
        "dispose",
        "asyncDispose",
        "metadata",
    ] {
        // Reuse the descriptor if this Interp already minted it (a secondary realm): well-known
        // symbols are shared across realms.
        let sym = match it.wk_syms.iter().find(|(n, _, _)| *n == name) {
            Some((_, v, _)) => v.clone(),
            None => {
                let s = it.new_symbol(Some(Rc::from(format!("Symbol.{name}").as_str())));
                let Value::Sym(data) = &s else {
                    unreachable!("new_symbol must return a symbol")
                };
                let key: Rc<str> = Rc::from(Interp::sym_key(data));
                it.wk_syms.push((name, s.clone(), key));
                s
            }
        };
        if name == "iterator" {
            if let Value::Sym(d) = &sym {
                it.iterator_sym = Some(d.clone());
            }
        }
        ctor.borrow_mut()
            .props
            .insert(name, Property::data(sym, false, false, false));
    }

    it.install_builtins::<symbol_functions::Module>(&ctor);
    set_builtin(&it.global, "Symbol", Value::Obj(ctor));

    // These need the well-known symbols, which are only reachable via the global Symbol now installed.
    // Symbol.prototype[@@toPrimitive](hint) returns thisSymbolValue; { writable:false }.
    let to_prim = it.make_native("[Symbol.toPrimitive]", 1, |i, this, _| {
        Ok(Value::Sym(this_symbol(i, &this)?))
    });
    if let Some(key) = well_known_key(it, "toPrimitive") {
        sp.borrow_mut()
            .props
            .insert(key, Property::data(Value::Obj(to_prim), false, false, true));
    }
    // Symbol.prototype[@@toStringTag] = "Symbol"; { writable:false }.
    if let Some(key) = well_known_key(it, "toStringTag") {
        sp.borrow_mut().props.insert(
            key,
            Property::data(Value::from_string("Symbol".to_string()), false, false, true),
        );
    }
}

/// thisBigIntValue: a BigInt primitive or BigInt wrapper object, else TypeError.
fn this_bigint(i: &Interp, this: &Value) -> Result<JsBigInt, Value> {
    match this {
        Value::BigInt(n) => Ok(n.clone()),
        Value::Obj(o) => match o.borrow().bigint_wrap() {
            Some(n) => Ok(n),
            None => Err(i.make_error("TypeError", "BigInt method called on incompatible receiver")),
        },
        _ => Err(i.make_error("TypeError", "BigInt method called on incompatible receiver")),
    }
}

/// thisBigIntValue as a receiver.
struct ThisBigInt(JsBigInt);

impl<'a> FromArg<'a, JsHost> for ThisBigInt {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        this_bigint(cx.interp(), v).map(ThisBigInt)
    }
}

#[lumen_bind::module(name = "BigInt")]
mod bigint_prototype {
    use super::*;

    #[op(pure, hint(js(builtin)))]
    pub fn to_string(i: &mut Interp, this: This<ThisBigInt>, #[default(Value::Undefined)] radix: Value) -> Result<Value, Value> {
        let radix = match radix {
            Value::Undefined => 10,
            v => {
                let r = ab(i.to_number(&v))?.trunc();
                if !(2.0..=36.0).contains(&r) {
                    return Err(i.make_error("RangeError", "toString radix must be between 2 and 36"));
                }
                r as u32
            }
        };
        match ab(i.bigint_to_string(&this.0.0, radix))? {
            Some(s) => Ok(Value::from_string(s)),
            None => Err(i.make_error("RangeError", "Invalid string length")),
        }
    }

    #[op(pure, hint(js(builtin)))]
    pub fn value_of(this: This<ThisBigInt>) -> Value {
        Value::BigInt(this.0.0)
    }
}

#[lumen_bind::module(name = "BigInt")]
mod bigint_functions {
    use super::*;

    #[op(name = "asIntN", pure, hint(js(builtin)))]
    pub fn as_int_n(bits: ToIndex, bigint: ToBigInt) -> Value {
        Value::BigInt(bigint.0.as_int_n(bits.0 as u64))
    }

    #[op(name = "asUintN", pure, hint(js(builtin)))]
    pub fn as_uint_n(i: &mut Interp, bits: ToIndex, bigint: ToBigInt) -> Result<Value, Value> {
        bigint.0.as_uint_n(bits.0 as u64).map(Value::BigInt).map_err(|e| i.make_error("RangeError", e.message()))
    }
}

pub(super) fn install_bigint(it: &mut Interp) {
    let proto = Object::new(Some(it.object_proto.clone()));
    it.extra_protos.insert("BigInt", proto.clone());
    it.install_builtins::<bigint_prototype::Module>(&proto);
    it.def_method(&proto, "toLocaleString", 0, |i, this, args| {
        let b = this_bigint(i, &this)?;
        intl_delegate(
            i,
            "NumberFormat",
            arg(args, 0),
            arg(args, 1),
            "format",
            &[Value::BigInt(b)],
        )
    });
    let Value::Obj(ctor) = it.op_function::<bigint_call::Op>() else { unreachable!() };
    ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(proto.clone()), false, false, false),
    );
    proto
        .borrow_mut()
        .props
        .insert("constructor", Property::builtin(Value::Obj(ctor.clone())));
    it.install_builtins::<bigint_functions::Module>(&ctor);
    set_builtin(&it.global, "BigInt", Value::Obj(ctor));

    // BigInt.prototype[@@toStringTag] = "BigInt"; { writable:false, enumerable:false, configurable:true }.
    if let Some(key) = well_known_key(it, "toStringTag") {
        proto.borrow_mut().props.insert(
            key,
            Property::data(Value::from_string("BigInt".to_string()), false, false, true),
        );
    }
}

#[lumen_bind::op(name = "BigInt", pure, hint(js(builtin)))]
fn bigint_call(i: &mut Interp, value: Value) -> Result<Value, Value> {
    if i.constructing {
        return Err(i.make_error("TypeError", "BigInt is not a constructor"));
    }
    // ToPrimitive(value, number) first; a Number primitive then goes through
    // NumberToBigInt (RangeError for NaN/Infinity/non-integral), unlike plain ToBigInt.
    let prim = match value {
        v @ Value::Obj(_) => {
            i.needs_frame()?;
            ab(i.to_primitive(&v, crate::eval::Hint::Number))?
        }
        v => v,
    };
    match prim {
        Value::BigInt(n) => Ok(Value::BigInt(n)),
        Value::Num(n) => JsBigInt::from_f64(n)
            .map(Value::BigInt)
            .ok_or_else(|| i.make_error("RangeError", "The number cannot be converted to a BigInt")),
        Value::Bool(b) => Ok(Value::BigInt(JsBigInt::from_u64(b as u64))),
        Value::Str(s) => ab(i.to_bigint(&Value::Str(s))).map(Value::BigInt),
        _ => Err(i.make_error("TypeError", "Cannot convert value to a BigInt")),
    }
}

/// `Number(value)`; a number argument is returned as it is (`builtins::math` lists it as such).
pub(crate) fn nf_number(i: &mut Interp, _this: Value, args: &[Value]) -> Result<Value, Value> {
    let n = match args.first() {
        None => 0.0,
        // Number(bigint) explicitly converts (only *implicit* ToNumber of a BigInt throws).
        Some(v) => match ab(i.to_numeric(v.clone()))? {
            Value::BigInt(n) => n.to_f64(),
            v => ab(i.to_number(&v))?,
        },
    };
    maybe_box(i, Value::Num(n))
}

/// `Number.isNaN(value)`.
pub(crate) fn nf_number_is_nan(_i: &mut Interp, _this: Value, args: &[Value]) -> Result<Value, Value> {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Num(n) if n.is_nan())))
}

/// `Number.isFinite(value)`.
pub(crate) fn nf_number_is_finite(_i: &mut Interp, _this: Value, args: &[Value]) -> Result<Value, Value> {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Num(n) if n.is_finite())))
}

/// `Number.isInteger(value)`.
pub(crate) fn nf_number_is_integer(_i: &mut Interp, _this: Value, args: &[Value]) -> Result<Value, Value> {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Num(n) if n.is_finite() && n.fract() == 0.0)))
}
