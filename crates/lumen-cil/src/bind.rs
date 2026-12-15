//! The `lumen-bind` host for C# (P1-6): internal calls of `System.Private.CoreLib` declared once
//! with `lumen_bind` attributes, exposed to the CIL runtime as plain natives.
//!
//! A declaration names the managed method it implements with `rename(cil = "<key>")`, where the
//! key is the one the type system derives for the method (`System.Math::Sqrt(r8)` for an FCall, or
//! `libSystem.Native!SystemNative_Write` / `QCall!Environment_GetProcessorCount` for a P/Invoke or
//! QCall, see [`crate::corelib::natives`]). An instance method declares its receiver as the first
//! parameter, typed [`Value`].
//!
//! Integers come in as `int32`, `int64`, `native int` or pointer values and are wrapped to the
//! declared Rust width; results are widened to the stack type the managed signature declares
//! (`i64`/`u64` -> `int64`, `isize`/`usize` -> `native int`, everything narrower -> `int32`, `f32`
//! -> `float32`).

use std::collections::HashMap;

use lumen_bind::{
    BigInt, Class, ErrorKind, FnDesc, FnItem, FromArg, Host, IntKind, IntoRet, Methods, Module, ModuleItems, Native, NativeError,
    NextRet, Slot,
};

use crate::heap::NativeEntry;
use crate::runtime::Runtime;
use crate::value::{Value, W};

type R<T> = Result<T, Value>;

/// The engine context a native takes as &mut CilCtx: the runtime.
pub type CilCtx = Runtime;

/// The CIL host: natives take managed stack values and return a stack value or a thrown one.
pub struct Cil;

pub struct Cx<'s> {
    rt: *mut Runtime,
    args: &'s [Value],
    desc: &'static FnDesc,
}

struct SyncValue(Value);
// SAFETY: holds `Value::Null`, which owns no handle.
unsafe impl Sync for SyncValue {}
static NULL: SyncValue = SyncValue(Value::Null);

/// The stack type a native's Rust return type is widened to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ret {
    Keep,
    I4,
    I8,
    NInt,
    R4,
}

/// The [`Ret`] of a Rust signature `(..) -> T` or `(..) -> Result<T, E>`. Constant, so that a call
/// does not look at the text.
const fn ret_of(signature: &str) -> Ret {
    let s = signature.as_bytes();
    let mut at = s.len();
    while at >= 2 && !(s[at - 2] == b'-' && s[at - 1] == b'>') {
        at -= 1;
    }
    if at < 2 {
        at = 0;
    }
    while at < s.len() && s[at] == b' ' {
        at += 1;
    }
    if starts(s, at, b"Result<") {
        at += b"Result<".len();
    }
    while at < s.len() && s[at] == b' ' {
        at += 1;
    }
    const NAMES: [(&[u8], Ret); 12] = [
        (b"i64", Ret::I8),
        (b"u64", Ret::I8),
        (b"isize", Ret::NInt),
        (b"usize", Ret::NInt),
        (b"i8", Ret::I4),
        (b"u8", Ret::I4),
        (b"i16", Ret::I4),
        (b"u16", Ret::I4),
        (b"i32", Ret::I4),
        (b"u32", Ret::I4),
        (b"bool", Ret::I4),
        (b"f32", Ret::R4),
    ];
    let mut k = 0;
    while k < NAMES.len() {
        let (name, ret) = NAMES[k];
        let end = at + name.len();
        if starts(s, at, name) && (end == s.len() || matches!(s[end], b' ' | b',' | b'>')) {
            return ret;
        }
        k += 1;
    }
    Ret::Keep
}

const fn starts(s: &[u8], at: usize, with: &[u8]) -> bool {
    let mut k = 0;
    while k < with.len() {
        if at + k >= s.len() || s[at + k] != with[k] {
            return false;
        }
        k += 1;
    }
    true
}

fn widen(v: Value, ret: Ret) -> Value {
    match (ret, &v) {
        (Ret::I4, Value::I8(x)) => Value::i4(*x as i32),
        (Ret::I8, Value::I4(W(x))) => Value::I8(*x as i64),
        (Ret::NInt, Value::I8(x)) => Value::NInt(*x),
        (Ret::NInt, Value::I4(W(x))) => Value::NInt(*x as i64),
        (Ret::R4, Value::R8(x)) => Value::r4(*x as f32),
        _ => v,
    }
}

fn thunk<N: Native<Cil>>(rt: &mut Runtime, args: &[Value]) -> R<Value> {
    let cx = Cx { rt, args, desc: N::DESC };
    let v = N::call(&cx)?;
    Ok(widen(v, const { ret_of(N::DESC.rust_signature) }))
}

/// The managed exception a native raises, as the runtime represents thrown values.
pub fn throw(rt: &mut Runtime, type_name: &str, message: &str) -> Value {
    rt.exc(crate::runtime::RtExc::Other { type_name: type_name.into(), message: message.into() })
}

fn native_exception(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Type | ErrorKind::Buffer => "System.ArgumentException",
        ErrorKind::Value => "System.ArgumentException",
        ErrorKind::Overflow => "System.OverflowException",
        ErrorKind::Index => "System.IndexOutOfRangeException",
        ErrorKind::Key => "System.Collections.Generic.KeyNotFoundException",
        ErrorKind::ZeroDivision => "System.DivideByZeroException",
        ErrorKind::Memory => "System.OutOfMemoryException",
        ErrorKind::NotImplemented => "System.NotImplementedException",
        ErrorKind::Os(_) => "System.IO.IOException",
        ErrorKind::Runtime | ErrorKind::Named(_) => "System.InvalidOperationException",
    }
}

impl Host for Cil {
    const NAME: &'static str = "cil";
    type Tag = lumen_bind::hosts::Other;
    type Value = Value;
    type Error = Value;
    type Ctx = Runtime;
    type Cx<'s> = Cx<'s>;
    type Entry = NativeEntry;

    fn entry<N: Native<Self>>() -> NativeEntry {
        thunk::<N>
    }

    fn bind<'c, const N: usize>(cx: &'c Cx<'_>) -> R<[Option<&'c Value>; N]> {
        let mut out = [None; N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = cx.args.get(i);
        }
        for (i, p) in cx.desc.named().enumerate() {
            if out[i].is_none() && !p.optional() {
                return Err(Self::fail(cx, &format!("{}: argument {} is missing", cx.desc.name, p.name)));
            }
        }
        Ok(out)
    }

    fn rest<'c>(cx: &'c Cx<'_>) -> &'c [Value] {
        cx.args.get(cx.desc.max_pos as usize..).unwrap_or(&[])
    }

    fn varkw<'c>(_: &'c Cx<'_>) -> Vec<(&'c str, &'c Value)> {
        Vec::new()
    }

    fn this<'c>(cx: &'c Cx<'_>) -> &'c Value {
        cx.args.first().unwrap_or(&NULL.0)
    }

    fn absent() -> &'static Value {
        &NULL.0
    }

    fn with_ctx<T>(cx: &Cx<'_>, f: impl FnOnce(&mut Runtime) -> T) -> T {
        // SAFETY: the thunk is called with the runtime that owns the running thread; nothing else
        // borrows it while a native runs.
        f(unsafe { &mut *cx.rt })
    }

    fn ret<T: IntoRet<Self>>(cx: &Cx<'_>, r: T) -> R<Value> {
        // SAFETY: as in `with_ctx`.
        r.into_ret(unsafe { &mut *cx.rt })
    }

    fn ret_next<T: NextRet<Self>>(cx: &Cx<'_>, r: T) -> R<Value> {
        // SAFETY: as in `with_ctx`.
        r.into_next(unsafe { &mut *cx.rt })
    }

    fn construct<T: Class>(cx: &Cx<'_>, _: T) -> R<Value> {
        Err(Self::fail(cx, "classes are not supported by the CIL host"))
    }

    fn is_none(v: &Value) -> bool {
        v.is_null()
    }

    fn to_f64(cx: &Cx<'_>, v: &Value, at: Slot) -> R<f64> {
        v.as_float().ok_or_else(|| Self::bad_arg(cx, at, "float"))
    }

    fn to_int(cx: &Cx<'_>, v: &Value, at: Slot, kind: IntKind) -> R<i128> {
        let raw: i64 = match v {
            Value::I4(W(x)) => *x as i64,
            Value::I8(x) | Value::NInt(x) => *x,
            Value::Ptr(p) => *p as i64,
            Value::Null => 0,
            _ => return Err(Self::bad_arg(cx, at, "integer")),
        };
        Ok(match (kind.bits, kind.signed) {
            (8, true) => raw as i8 as i128,
            (8, false) => raw as u8 as i128,
            (16, true) => raw as i16 as i128,
            (16, false) => raw as u16 as i128,
            (32, true) => raw as i32 as i128,
            (32, false) => raw as u32 as i128,
            (_, true) => raw as i128,
            (_, false) => raw as u64 as i128,
        })
    }

    fn to_bigint(cx: &Cx<'_>, _: &Value, at: Slot) -> R<BigInt> {
        Err(Self::bad_arg(cx, at, "big integer"))
    }

    fn is_true(v: &Value) -> bool {
        matches!(v, Value::I4(W(x)) if *x != 0)
    }

    fn to_bool(cx: &Cx<'_>, v: &Value, at: Slot) -> R<bool> {
        v.as_integer().map(|x| x != 0).ok_or_else(|| Self::bad_arg(cx, at, "bool"))
    }

    fn to_str<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> R<&'c str> {
        match v {
            Value::Str(s) => Ok(s.as_str()),
            _ => Err(Self::bad_arg(cx, at, "string")),
        }
    }

    fn to_bytes<'c>(cx: &'c Cx<'_>, _: &'c Value, at: Slot) -> R<&'c [u8]> {
        Err(Self::bad_arg(cx, at, "byte buffer (use a raw pointer parameter)"))
    }

    fn to_bytes_mut<'c>(cx: &'c Cx<'_>, _: &'c Value, at: Slot) -> R<&'c mut [u8]> {
        Err(Self::bad_arg(cx, at, "byte buffer (use a raw pointer parameter)"))
    }

    fn to_byte_vec(cx: &Cx<'_>, _: &Value, at: Slot) -> R<Vec<u8>> {
        Err(Self::bad_arg(cx, at, "byte buffer (use a raw pointer parameter)"))
    }

    fn to_seq<'c>(cx: &'c Cx<'_>, _: &'c Value, at: Slot) -> R<&'c [Value]> {
        Err(Self::bad_arg(cx, at, "sequence"))
    }

    fn class_ref<'c, T: Class>(cx: &'c Cx<'_>, _: &'c Value, at: Slot) -> R<&'c T> {
        Err(Self::bad_arg(cx, at, "class instance"))
    }

    fn class_mut<'c, T: Class>(cx: &'c Cx<'_>, _: &'c Value, at: Slot) -> R<&'c mut T> {
        Err(Self::bad_arg(cx, at, "class instance"))
    }

    fn unit(_: &mut Runtime) -> Value {
        Value::Null
    }

    fn none(_: &mut Runtime) -> Value {
        Value::Null
    }

    fn from_bool(_: &mut Runtime, b: bool) -> Value {
        Value::bool(b)
    }

    fn from_f64(_: &mut Runtime, x: f64) -> Value {
        Value::R8(x)
    }

    fn from_int(_: &mut Runtime, n: i128) -> R<Value> {
        Ok(Value::I8(n as i64))
    }

    fn from_bigint(rt: &mut Runtime, _: BigInt) -> R<Value> {
        Err(throw(rt, "System.OverflowException", "big integers have no CIL representation"))
    }

    fn from_str(rt: &mut Runtime, s: &str) -> Value {
        rt.new_string(s).unwrap_or_else(|e| e)
    }

    fn from_string(rt: &mut Runtime, s: String) -> Value {
        rt.new_string(&s).unwrap_or_else(|e| e)
    }

    fn from_bytes(_: &mut Runtime, _: Vec<u8>) -> Value {
        Value::Null
    }

    fn from_list(_: &mut Runtime, _: Vec<Value>) -> Value {
        Value::Null
    }

    fn from_tuple(_: &mut Runtime, _: Vec<Value>) -> Value {
        Value::Null
    }

    fn new_instance<T: Class>(rt: &mut Runtime, _: T) -> R<Value> {
        Err(throw(rt, "System.NotSupportedException", "classes are not supported by the CIL host"))
    }

    fn iter_step(_: &mut Runtime, item: Option<Value>) -> R<Value> {
        Ok(item.unwrap_or(Value::Null))
    }

    fn error(rt: &mut Runtime, e: NativeError) -> Value {
        throw(rt, native_exception(e.kind), &e.message)
    }

    fn class_object<T: Methods<Self>>(_: &mut Runtime) -> R<Value> {
        Ok(Value::Null)
    }

    fn module_object<M: Module<Self>>(_: &mut Runtime) -> R<Value> {
        Ok(Value::Null)
    }
}

impl Cil {
    fn fail(cx: &Cx<'_>, message: &str) -> Value {
        // SAFETY: as in `with_ctx`.
        throw(unsafe { &mut *cx.rt }, "System.ExecutionEngineException", message)
    }

    fn bad_arg(cx: &Cx<'_>, at: Slot, expected: &str) -> Value {
        let which = at.index().map_or("this".to_string(), |i| i.to_string());
        Self::fail(cx, &format!("{}: argument {which} is not a {expected}", cx.desc.name))
    }
}

impl<'a> FromArg<'a, Cil> for Value {
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> R<Value> {
        Ok(v.clone())
    }
}

impl IntoRet<Cil> for Value {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> R<Value> {
        Ok(self)
    }
}

impl lumen_bind::IntoError<Cil> for Value {
    fn into_error(self, _: &mut Runtime) -> Value {
        self
    }
}

/// A raw address argument or result: a managed or unmanaged pointer, `native int` or `nuint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Addr(pub usize);

impl<'a> FromArg<'a, Cil> for Addr {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> R<Addr> {
        match v {
            Value::Ptr(p) => Ok(Addr(*p)),
            Value::NInt(x) | Value::I8(x) => Ok(Addr(*x as usize)),
            Value::I4(W(x)) => Ok(Addr(*x as isize as usize)),
            Value::Null => Ok(Addr(0)),
            _ => Err(Cil::bad_arg(cx, at, "pointer")),
        }
    }
}

impl IntoRet<Cil> for Addr {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> R<Value> {
        Ok(Value::Ptr(self.0))
    }
}

/// The natives of one `#[lumen_bind::module]`, keyed by the managed method each implements.
pub type Table = HashMap<&'static str, NativeEntry>;

/// Add every op of module `M` that names a managed method (`rename(cil = ..)`) to `table`.
pub fn install<M: Module<Cil>>(table: &mut Table) {
    let items = ModuleItems::<Cil>::of::<M>();
    for FnItem { desc, entry, .. } in items.functions {
        if let Some(key) = desc.fixed_name(Cil::NAME) {
            table.insert(key, entry);
        }
    }
}
