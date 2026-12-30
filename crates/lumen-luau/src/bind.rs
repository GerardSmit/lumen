//! The `lumen_bind` host for Luau (`"luau"`): every `#[op]` / `#[module]` declared once is
//! exposed to Luau as native functions.
//!
//! Mapping: every named parameter is positional (`#[kw]` / `#[kwonly]` included) and extra
//! arguments are ignored, as Lua does; an explicit `nil` for an optional parameter takes its
//! default. A tuple result (and [`Multi`]) is multiple returns, `()` returns nothing. The
//! receiver `This<T>` is the first argument (the `:` call's self), so a method's arguments
//! count from `#2` in errors. `#[proto(..)]` members become metamethods: `repr`/`str`, `len`, `eq`,
//! `lt`, `le`, `call`, `setitem` (`__newindex`), `add`, `sub`, `mul`, `truediv`, `floordiv`, `mod`,
//! `pow`, `neg`; `getitem` is `__index` consulted after the methods. [`lumen_bind::Index`] is 1-based. Errors are Luau errors with
//! `luaL_argerror`'s wording.

use crate::error::{LResult, LuauError};
use crate::obj::{alloc, entry_of, new_bound, new_entry, new_table, new_userdata, table, Obj, ObjKind};
use crate::ops::{to_number_in, type_name};
use crate::runtime::{ClassMeta, Runtime, Within};
use crate::table::Table;
use crate::value::Value;
use lumen_bind::{
    BigInt, Class, FnDesc, FromArg, Host, Index, IntKind, IntoError, IntoRet, Methods, Module,
    ModuleItems, Native, NativeError, NextRet, Slot,
};
use crate::lang::payload;
use lumen_vm::heap::Gc;
use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};

/// The Luau host.
pub struct Luau;

/// Light userdata tag that marks a multiple result in flight (Luau tags stay below 128).
const MULTI_TAG: u8 = 255;
/// The tuple without values.
const NONE: usize = usize::MAX;
/// The tag of the marker for the arguments from an index on.
const ARGS_TAG: u8 = 254;

/// A borrow of an instance among the arguments ([`Userdata::borrows`](crate::obj::Userdata::borrows)),
/// which hold its object until this is dropped.
struct Held(*const Cell<i32>);

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: the object is still held.
        let borrows = unsafe { &*self.0 };
        borrows.set((borrows.get() - 1).max(0));
    }
}

/// The per-call context.
pub struct Cx<'s> {
    rt: *mut Runtime,
    args: &'s [Value],
    this: &'s Value,
    desc: &'static FnDesc,
    recv: bool,
    /// Until the call returns: the first (most often the receiver's), and the others.
    held: Cell<Option<Held>>,
    more: RefCell<Vec<Held>>,
    keep: RefCell<Vec<Box<dyn Any>>>,
}

struct SyncValue(Value);
// SAFETY: `Nil` holds no handle.
unsafe impl Sync for SyncValue {}
static ABSENT: SyncValue = SyncValue(Value::Nil);
static NIL: SyncValue = SyncValue(Value::Nil);

impl<'s> Cx<'s> {
    fn rt(&self) -> &Runtime {
        // SAFETY: the runtime outlives the call; mutable access only goes through `with_ctx`.
        unsafe { &*self.rt }
    }

    /// A number argument. In Lua mode the texts `inf` and `nan` are none.
    #[inline]
    fn number(&self, v: &Value) -> Option<f64> {
        match v {
            Value::Num(n) => Some(*n),
            _ => to_number_in(v, self.rt().lua),
        }
    }

    fn fname(&self) -> &'static str {
        self.desc.fixed_name(Luau::NAME).unwrap_or(self.desc.name)
    }

    /// The 1-based argument number of a slot.
    fn argn(&self, at: Slot) -> u32 {
        match at.index() {
            None => 1,
            Some(i) => i + 1 + self.recv as u32,
        }
    }

    /// The name in messages; `None` for a function that upstream registers without one.
    fn shown_name(&self) -> Option<&'static str> {
        self.desc.hint(Luau::NAME, "unnamed").is_none().then(|| self.fname())
    }

    /// `luaL_argerror`.
    pub fn arg_error(&self, at: Slot, msg: &str) -> LuauError {
        argument_error(self.argn(at), self.shown_name(), msg)
    }

    /// `luaL_typeerror`.
    pub fn type_error(&self, v: &Value, at: Slot, expected: &str) -> LuauError {
        if at.index() == Some(0) {
            if let Some(e) = self.second_error() {
                return e;
            }
        }
        if is_absent(v) {
            wrong_type(v, self.argn(at), self.shown_name(), expected, "")
        } else {
            wrong_type(v, self.argn(at), self.shown_name(), expected, &type_name(self.rt(), v))
        }
    }

    /// The error of the second argument, for the natives that upstream checks it first in, when
    /// the first one is wrong too.
    #[cold]
    fn second_error(&self) -> Option<LuauError> {
        let second = self.args.get(1);
        let expected = if self.desc.hint(Luau::NAME, "number_second_first").is_some() {
            if second.is_some_and(|v| self.number(v).is_some()) {
                return None;
            }
            "number"
        } else if self.desc.hint(Luau::NAME, "string_second_first").is_some() {
            if matches!(second, None | Some(Value::Nil | Value::Str(_) | Value::Num(_))) {
                return None;
            }
            "string"
        } else {
            return None;
        };
        Some(self.type_error(second.unwrap_or(&ABSENT.0), Slot::arg(1), expected))
    }

    /// Keep an argument borrowed until the call returns.
    fn hold(&self, borrow: Held) {
        if let Some(earlier) = self.held.replace(Some(borrow)) {
            self.more.borrow_mut().push(earlier);
        }
    }

    /// Keep `b` alive until the call returns; returns a reference into it.
    fn keep<T: Any>(&self, b: Box<T>) -> &'s T {
        let p: *const T = &*b;
        self.keep.borrow_mut().push(b);
        // SAFETY: the box is owned by `keep` until the context drops, after the call.
        unsafe { &*p }
    }
}

/// Whether `v` is what a `&Value` parameter gets when the argument was not passed.
pub(crate) fn is_absent(v: &Value) -> bool {
    std::ptr::eq(v, &ABSENT.0)
}

/// `luaL_argerror` of argument `argn` of the function `fname`, if it has a name.
pub(crate) fn argument_error(argn: u32, fname: Option<&str>, msg: &str) -> LuauError {
    LuauError::rt(match fname {
        Some(f) => format!("invalid argument #{argn} to '{f}' ({msg})"),
        None => format!("invalid argument #{argn} ({msg})"),
    })
}

/// `luaL_typeerror`: `v`, of the type `got`, is not the `expected` one.
pub(crate) fn wrong_type(v: &Value, argn: u32, fname: Option<&str>, expected: &str, got: &str) -> LuauError {
    if !is_absent(v) {
        return argument_error(argn, fname, &format!("{expected} expected, got {got}"));
    }
    LuauError::rt(match fname {
        Some(f) => format!("missing argument #{argn} to '{f}' ({expected} expected)"),
        None => format!("missing argument #{argn} ({expected} expected)"),
    })
}

/// Run the native `N`.
fn call<N: Native<Luau>>(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    rt.poll_limits()?;
    let mark = rt.tuples.len();
    let r = run::<N>(rt, args).map(|v| spread(rt, v, args, out));
    rt.tuples.truncate(mark);
    r
}

/// Put all values of `r`, what a native gave for `args`, in `out`. Its tuples are from `mark` on.
#[inline(never)]
pub(crate) fn all_of(rt: &mut Runtime, mark: usize, args: &[Value], r: LResult<Value>, out: &mut Vec<Value>) -> LResult<Value> {
    let r = r.map(|v| {
        spread(rt, v, args, out);
        Value::Nil
    });
    rt.tuples.truncate(mark);
    r
}

/// The first value of `r`, as in [`all_of`].
#[inline]
pub(crate) fn first_of(rt: &mut Runtime, mark: usize, args: &[Value], r: LResult<Value>) -> LResult<Value> {
    let r = r.map(|v| match v {
        Value::LightUserdata(MULTI_TAG, NONE) => Value::Nil,
        Value::LightUserdata(MULTI_TAG, end) => {
            let first = tuple(rt, end).next().map(|i| std::mem::take(&mut rt.tuples[i]));
            whole(rt, first.unwrap_or_default())
        }
        Value::LightUserdata(ARGS_TAG, i) => args.get(i).cloned().unwrap_or_default(),
        v => v,
    });
    rt.tuples.truncate(mark);
    r
}

/// Run the native `N`: its result, a marker when there are several or none.
#[inline(always)]
fn run<N: Native<Luau>>(rt: &mut Runtime, args: &[Value]) -> LResult<Value> {
    let recv = N::DESC.role.has_receiver();
    let (this, args) = if recv {
        (args.first().unwrap_or(&ABSENT.0), args.get(1..).unwrap_or(&[]))
    } else {
        (&NIL.0, args)
    };
    N::call(&Cx {
        rt,
        args,
        this,
        desc: N::DESC,
        recv,
        held: Cell::new(None),
        more: RefCell::new(Vec::new()),
        keep: RefCell::new(Vec::new()),
    })
}

/// The arguments, `nil` for an optional one being as good as none.
#[inline(never)]
fn bind_with_nil<'c, const N: usize>(cx: &'c Cx<'_>) -> [Option<&'c Value>; N] {
    let mut out: [_; N] = std::array::from_fn(|i| cx.args.get(i));
    for (given, p) in out.iter_mut().zip(cx.desc.named()) {
        *given = given.filter(|v| !v.is_nil() || !p.optional());
    }
    out
}

/// Whether `v` stands for the results of a native that has several or none.
#[inline]
pub(crate) fn is_marker(v: &Value) -> bool {
    matches!(v, Value::LightUserdata(MULTI_TAG | ARGS_TAG, _))
}

/// The marker for the values that `Runtime::tuples` has from `start` on. Their number goes behind them.
#[inline]
fn marker(rt: &mut Runtime, start: usize) -> Value {
    let end = rt.tuples.len();
    if end == start {
        return Value::LightUserdata(MULTI_TAG, NONE);
    }
    rt.tuples.push(Value::Num((end - start) as f64));
    Value::LightUserdata(MULTI_TAG, end)
}

/// Where the values are of the tuple whose number of values is at `end`.
fn tuple(rt: &Runtime, end: usize) -> std::ops::Range<usize> {
    match rt.tuples.get(end) {
        Some(Value::Num(n)) => end - *n as usize..end,
        _ => 0..0,
    }
}

/// `v`, or a table of its values for a tuple nested in a list or tuple.
#[inline]
fn whole(rt: &mut Runtime, v: Value) -> Value {
    match v {
        Value::LightUserdata(MULTI_TAG, end) => tuple_table(rt, end),
        v => v,
    }
}

#[cold]
fn tuple_table(rt: &mut Runtime, end: usize) -> Value {
    let mut items = Vec::new();
    for i in tuple(rt, end) {
        let v = std::mem::take(&mut rt.tuples[i]);
        items.push(whole(rt, v));
    }
    new_table(Table::from_array(items))
}

fn spread(rt: &mut Runtime, v: Value, args: &[Value], out: &mut Vec<Value>) {
    match v {
        Value::LightUserdata(MULTI_TAG, end) => {
            for i in tuple(rt, end) {
                let v = std::mem::take(&mut rt.tuples[i]);
                lumen_vm::value::push(out, whole(rt, v));
            }
        }
        Value::LightUserdata(ARGS_TAG, i) => out.extend_from_slice(args.get(i..).unwrap_or(&[])),
        v => out.push(v),
    }
}

/// Multiple results of a native.
pub struct Multi(pub Vec<Value>);

impl IntoRet<Luau> for Multi {
    const MAY_RUN: bool = false;
    fn into_ret(self, ctx: &mut Runtime) -> LResult<Value> {
        let start = ctx.tuples.len();
        ctx.tuples.extend(self.0);
        Ok(marker(ctx, start))
    }
}

/// `N` results of a native.
pub struct Few<const N: usize>(pub [Value; N]);

impl<const N: usize> IntoRet<Luau> for Few<N> {
    const MAY_RUN: bool = false;
    #[inline]
    fn into_ret(self, ctx: &mut Runtime) -> LResult<Value> {
        let start = ctx.tuples.len();
        ctx.tuples.extend(self.0);
        Ok(marker(ctx, start))
    }
}

/// The results that a native put in `Runtime::tuples` from this place on.
pub struct Stacked(pub usize);

impl IntoRet<Luau> for Stacked {
    const MAY_RUN: bool = false;
    #[inline]
    fn into_ret(self, ctx: &mut Runtime) -> LResult<Value> {
        Ok(marker(ctx, self.0))
    }
}

/// The results are the arguments of the native from this one on, the first being 0.
pub struct ArgsFrom(pub usize);

impl IntoRet<Luau> for ArgsFrom {
    const MAY_RUN: bool = false;
    #[inline]
    fn into_ret(self, _: &mut Runtime) -> LResult<Value> {
        Ok(Value::LightUserdata(ARGS_TAG, self.0))
    }
}

/// The results of a native that most often has one.
pub enum OneOr<T> {
    One(Value),
    Other(T),
}

impl<T: IntoRet<Luau>> IntoRet<Luau> for OneOr<T> {
    const MAY_RUN: bool = T::MAY_RUN;
    #[inline]
    fn into_ret(self, ctx: &mut Runtime) -> LResult<Value> {
        match self {
            OneOr::One(v) => Ok(v),
            OneOr::Other(v) => v.into_ret(ctx),
        }
    }
}

/// The results of a native that may have none at all, which is not `nil`.
pub struct Maybe<T>(pub Option<T>);

impl<T: IntoRet<Luau>> IntoRet<Luau> for Maybe<T> {
    const MAY_RUN: bool = T::MAY_RUN;
    #[inline]
    fn into_ret(self, ctx: &mut Runtime) -> LResult<Value> {
        match self.0 {
            Some(v) => v.into_ret(ctx),
            None => Ok(Value::LightUserdata(MULTI_TAG, NONE)),
        }
    }
}

impl IntoRet<Luau> for Value {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> LResult<Value> {
        Ok(self)
    }
}

impl IntoRet<Luau> for lumen_vm::string::ByteStr {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> LResult<Value> {
        Ok(Value::Str(self))
    }
}

impl lumen_bind::Elem for Value {}

impl IntoError<Luau> for LuauError {
    fn into_error(self, _: &mut Runtime) -> LuauError {
        self
    }
}

impl<'a> FromArg<'a, Luau> for &'a Value {
    #[inline]
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> LResult<Self> {
        Ok(v)
    }
}

impl<'a> FromArg<'a, Luau> for Value {
    #[inline]
    fn from_arg(_: &'a Cx<'_>, v: &'a Value, _: Slot) -> LResult<Self> {
        Ok(v.clone())
    }
}

/// An argument that must be a table (`luaL_checktype(L, n, LUA_TTABLE)`).
pub struct TableArg(pub Gc<Obj>);

impl<'a> FromArg<'a, Luau> for TableArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> LResult<Self> {
        match v {
            Value::Table(g) => Ok(TableArg(g.clone())),
            _ => Err(cx.type_error(v, at, "table")),
        }
    }
}

/// An argument that must be a function.
pub struct FuncArg(pub Value);

impl<'a> FromArg<'a, Luau> for FuncArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> LResult<Self> {
        match v {
            Value::Function(_) => Ok(FuncArg(v.clone())),
            _ => Err(cx.type_error(v, at, "function")),
        }
    }
}

/// An argument that must be present (any value, `nil` included): `luaL_checkany`.
pub struct AnyArg(pub Value);

impl<'a> FromArg<'a, Luau> for AnyArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> LResult<Self> {
        if std::ptr::eq(v, &ABSENT.0) {
            return Err(LuauError::rt(format!("missing argument #{}", cx.argn(at))));
        }
        Ok(AnyArg(v.clone()))
    }
}

/// A class object argument (`luaL_checktype(L, n, LUA_TCLASS)`).
pub struct ClassArg(pub Gc<Obj>);

impl<'a> FromArg<'a, Luau> for ClassArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> LResult<Self> {
        match v {
            Value::Class(g) => Ok(ClassArg(g.clone())),
            _ => Err(cx.type_error(v, at, "class")),
        }
    }
}

/// A buffer argument (`luaL_checkbuffer`).
pub struct BufArg(pub Gc<Obj>);

impl<'a> FromArg<'a, Luau> for BufArg {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> LResult<Self> {
        match v {
            Value::Buffer(g) => Ok(BufArg(g.clone())),
            _ => Err(cx.type_error(v, at, "buffer")),
        }
    }
}

/// A vector argument (`luaL_checkvector`).
impl<'a> FromArg<'a, Luau> for crate::value::Vec3 {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> LResult<Self> {
        match v {
            Value::Vector(x) => Ok(*x),
            _ => Err(cx.type_error(v, at, "vector")),
        }
    }
}

impl IntoRet<Luau> for crate::value::Vec3 {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> LResult<Value> {
        Ok(Value::Vector(self))
    }
}

/// The argument error helpers, for natives that check more than the types.
pub fn arg_error(cx: &Cx<'_>, argn: u32, msg: &str) -> LuauError {
    cx.arg_error(Slot::arg(argn - 1 - cx.recv as u32), msg)
}

/// The name of the native running (for messages).
pub fn fname(cx: &Cx<'_>) -> &'static str {
    cx.fname()
}

fn class_instance<T: Class>(cx: &Cx<'_>, v: &Value, at: Slot, mutable: bool) -> LResult<*mut T> {
    let wrong = || cx.type_error(v, at, T::DESC.name_for(Luau::NAME));
    let Value::Userdata(g) = v else { return Err(wrong()) };
    let object = (**g).as_ptr();
    // SAFETY: only the metatable of a userdata changes, which no reference made here reaches, and
    // the arguments hold the object until the context, and the borrow with it, is dropped.
    let ObjKind::Userdata(u) = &(unsafe { &*object }).kind else { return Err(wrong()) };
    let borrows = &u.borrows;
    if borrows.get() < 0 || mutable && borrows.get() > 0 {
        let is_one = lumen_bind::class_view::<T>(&*u.data).is_some();
        return Err(if is_one { cx.arg_error(at, "object is already in use") } else { wrong() });
    }
    let p = if mutable {
        // SAFETY: nothing else has the data borrowed.
        let ObjKind::Userdata(u) = &mut (unsafe { &mut *object }).kind else { return Err(wrong()) };
        lumen_bind::class_view_mut::<T>(&mut *u.data).map(|t| t as *mut T)
    } else {
        lumen_bind::class_view::<T>(&*u.data).map(|t| t as *const T as *mut T)
    };
    let p = p.ok_or_else(wrong)?;
    borrows.set(if mutable { -1 } else { borrows.get() + 1 });
    cx.hold(Held(borrows));
    Ok(p)
}

impl lumen_bind::FilesHost for Luau {
    type Files = lumen_os::access::Files;
    fn files(cx: &Cx<'_>) -> Self::Files {
        <Luau as Host>::with_ctx(cx, |rt| rt.access.files().clone())
    }
}

impl Host for Luau {
    const NAME: &'static str = "luau";
    type Tag = lumen_bind::hosts::Luau;
    type Value = Value;
    type Error = LuauError;
    type Ctx = Runtime;
    type Cx<'s> = Cx<'s>;
    type Entry = crate::obj::BoundFn;

    fn entry<N: Native<Self>>() -> Self::Entry {
        crate::obj::BoundFn { call: call::<N>, leaf: if N::LEAF { Some(run::<N>) } else { None }, path: std::any::type_name::<N>() }
    }

    fn granted(rt: &mut Runtime) -> lumen_bind::Caps {
        rt.access.caps()
    }

    #[inline]
    fn bind<'c, const N: usize>(cx: &'c Cx<'_>) -> LResult<[Option<&'c Value>; N]> {
        if cx.args.iter().take(N).any(Value::is_nil) {
            return Ok(bind_with_nil(cx));
        }
        Ok(std::array::from_fn(|i| cx.args.get(i)))
    }
    fn rest<'c>(cx: &'c Cx<'_>) -> &'c [Value] {
        cx.args.get(cx.desc.max_pos as usize..).unwrap_or(&[])
    }
    fn varkw<'c>(_: &'c Cx<'_>) -> Vec<(&'c str, &'c Value)> {
        Vec::new()
    }
    fn this<'c>(cx: &'c Cx<'_>) -> &'c Value {
        cx.this
    }
    fn absent() -> &'static Value {
        &ABSENT.0
    }
    fn with_ctx<R>(cx: &Cx<'_>, f: impl FnOnce(&mut Runtime) -> R) -> R {
        // SAFETY: the runtime outlives the call and no other reference to it is live.
        f(unsafe { &mut *cx.rt })
    }
    fn ret<R: IntoRet<Self>>(cx: &Cx<'_>, r: R) -> LResult<Value> {
        Self::with_ctx(cx, |rt| r.into_ret(rt))
    }
    fn ret_next<R: NextRet<Self>>(cx: &Cx<'_>, r: R) -> LResult<Value> {
        Self::with_ctx(cx, |rt| r.into_next(rt))
    }
    fn construct<T: Class>(cx: &Cx<'_>, value: T) -> LResult<Value> {
        Self::with_ctx(cx, |rt| Self::new_instance(rt, value))
    }

    fn is_none(v: &Value) -> bool {
        v.is_nil()
    }
    fn to_f64(cx: &Cx<'_>, v: &Value, at: Slot) -> LResult<f64> {
        cx.number(v).ok_or_else(|| cx.type_error(v, at, "number"))
    }
    fn to_int(cx: &Cx<'_>, v: &Value, at: Slot, kind: IntKind) -> LResult<i128> {
        let d = cx.number(v).ok_or_else(|| cx.type_error(v, at, "number"))?;
        let n = d as i64;
        if n as f64 == d && kind.takes(n) && n.unsigned_abs() < 1 << 53 {
            return Ok(n.into());
        }
        if cx.desc.has(lumen_bind::flags::COERCE) {
            // Luau's own conversions (`luaL_checkinteger` / `luaL_checkunsigned`).
            if d.is_nan() {
                return Ok(0);
            }
            let t = d.trunc();
            if !kind.signed && kind.bits <= 32 {
                // `luai_num2unsigned`: through a 64-bit integer, wrapping. Lua 5.2 rounds to the
                // nearest instead, ties to even, and takes the result modulo 2^32.
                let t = if cx.rt().lua { d.round_ties_even().rem_euclid(4_294_967_296.0) } else { t };
                return Ok(((t as i64) as u64 & ((1u64 << kind.bits) - 1)) as i128);
            }
            // Out of range saturates (C leaves it undefined; Luau's fast paths and arm64 saturate).
            return Ok((t as i128).clamp(kind.min(), kind.max()));
        }
        let n = exact_int(d).map_err(|msg| cx.arg_error(at, msg))?;
        if n < kind.min() || n > kind.max() {
            return Err(cx.arg_error(at, "number out of range"));
        }
        Ok(n)
    }
    fn to_index(cx: &Cx<'_>, v: &Value, at: Slot) -> LResult<Index> {
        let d = cx.number(v).ok_or_else(|| cx.type_error(v, at, "number"))?;
        let k = if d.is_nan() { 0 } else { d.trunc().clamp(i32::MIN as f64, i32::MAX as f64) as i64 };
        Ok(match k {
            0 => Index::BEFORE_START,
            k if k > 0 => Index(k - 1),
            k => Index(k),
        })
    }
    fn from_index(_: &mut Runtime, i: Index) -> LResult<Value> {
        Ok(Value::Num(match i.0 {
            i64::MIN => 0.0,
            n if n >= 0 => (n + 1) as f64,
            n => n as f64,
        }))
    }
    fn to_bigint(cx: &Cx<'_>, v: &Value, at: Slot) -> LResult<BigInt> {
        let d = cx.number(v).ok_or_else(|| cx.type_error(v, at, "number"))?;
        exact_int(d).map(BigInt::from_i128).map_err(|msg| cx.arg_error(at, msg))
    }
    fn to_bool(_: &Cx<'_>, v: &Value, _: Slot) -> LResult<bool> {
        Ok(v.truthy())
    }
    fn is_true(v: &Value) -> bool {
        matches!(v, Value::Bool(true))
    }
    fn to_str<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> LResult<&'c str> {
        let b = match v {
            Value::Str(s) => s.as_bytes(),
            Value::Num(n) => cx.keep(Box::new(crate::number::num_to_text(*n, crate::number::style(cx.rt().lua)))).as_bytes(),
            _ => return Err(cx.type_error(v, at, "string")),
        };
        std::str::from_utf8(b).map_err(|_| cx.arg_error(at, "string is not valid UTF-8"))
    }
    /// A string (numbers convert, as `luaL_checklstring` does) or, unless the native is
    /// `coerce` (Luau's own library), a buffer.
    fn to_bytes<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> LResult<&'c [u8]> {
        match v {
            Value::Str(s) => Ok(s.as_bytes()),
            Value::Num(n) => Ok(cx.keep(Box::new(crate::number::num_to_text(*n, crate::number::style(cx.rt().lua)))).as_bytes()),
            Value::Buffer(g) if !cx.desc.has(lumen_bind::flags::COERCE) => {
                let o = g.borrow();
                let ObjKind::Buffer(b) = &o.kind else { unreachable!() };
                let (p, n) = (b.store.as_ptr(), b.store.len());
                // SAFETY: the buffer object is held by the argument for the call; Luau buffers
                // never resize.
                Ok(unsafe { std::slice::from_raw_parts(p, n) })
            }
            _ if cx.desc.has(lumen_bind::flags::COERCE) => Err(cx.type_error(v, at, "string")),
            _ => Err(cx.type_error(v, at, "string or buffer")),
        }
    }
    /// The type check of a byte argument, which the slice is made from later: arguments are
    /// checked in their order.
    #[inline]
    fn reserve_bytes(cx: &Cx<'_>, v: &Value, at: Slot) -> LResult<()> {
        match v {
            Value::Str(_) | Value::Num(_) | Value::Buffer(_) => Ok(()),
            _ => Self::to_bytes(cx, v, at).map(drop),
        }
    }
    fn to_bytes_mut<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> LResult<&'c mut [u8]> {
        match v {
            Value::Buffer(g) => {
                let o = g.borrow();
                let ObjKind::Buffer(b) = &o.kind else { unreachable!() };
                let (p, n) = (b.store.as_ptr(), b.store.len());
                // SAFETY: the buffer object is held by the argument for the call; Luau buffers
                // never resize.
                Ok(unsafe { std::slice::from_raw_parts_mut(p, n) })
            }
            _ => Err(cx.type_error(v, at, "buffer")),
        }
    }
    fn to_byte_vec(cx: &Cx<'_>, v: &Value, at: Slot) -> LResult<Vec<u8>> {
        Self::to_bytes(cx, v, at).map(<[u8]>::to_vec)
    }
    fn to_seq<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> LResult<&'c [Value]> {
        match v {
            Value::Table(g) => {
                let t = table(g);
                Ok(&cx.keep(Box::new(t.items()))[..])
            }
            _ => Err(cx.type_error(v, at, "table")),
        }
    }
    fn class_ref<'c, T: Class>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> LResult<&'c T> {
        // SAFETY: the borrow guard is kept in `cx` for the call.
        class_instance::<T>(cx, v, at, false).map(|p| unsafe { &*p })
    }
    fn class_mut<'c, T: Class>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> LResult<&'c mut T> {
        // SAFETY: as `class_ref`, with an exclusive guard.
        class_instance::<T>(cx, v, at, true).map(|p| unsafe { &mut *p })
    }

    fn unit(ctx: &mut Runtime) -> Value {
        marker(ctx, ctx.tuples.len())
    }
    fn none(_: &mut Runtime) -> Value {
        Value::Nil
    }
    fn from_bool(_: &mut Runtime, b: bool) -> Value {
        Value::Bool(b)
    }
    fn from_f64(_: &mut Runtime, x: f64) -> Value {
        Value::Num(x)
    }
    fn from_int(rt: &mut Runtime, n: i128) -> LResult<Value> {
        if n.unsigned_abs() > MAX_EXACT as u128 {
            return Err(Self::error(rt, NativeError::overflow("integer result is out of the exact range of a Luau number")));
        }
        Ok(Value::Num(n as f64))
    }
    fn from_bigint(rt: &mut Runtime, n: BigInt) -> LResult<Value> {
        match n.to_i64() {
            Some(k) => Self::from_int(rt, k as i128),
            None => Err(Self::error(rt, NativeError::overflow("integer result is out of the exact range of a Luau number"))),
        }
    }
    fn from_str(_: &mut Runtime, s: &str) -> Value {
        Value::str(s)
    }
    fn from_string(_: &mut Runtime, s: String) -> Value {
        Value::str(s)
    }
    fn from_bytes(_: &mut Runtime, b: Vec<u8>) -> Value {
        Value::str(b)
    }
    fn from_list(ctx: &mut Runtime, items: Vec<Value>) -> Value {
        let items = items.into_iter().map(|v| whole(ctx, v)).collect();
        new_table(Table::from_array(items))
    }
    fn from_tuple(ctx: &mut Runtime, items: Vec<Value>) -> Value {
        let start = ctx.tuples.len();
        ctx.tuples.extend(items);
        marker(ctx, start)
    }
    fn new_instance<T: Class>(ctx: &mut Runtime, value: T) -> LResult<Value> {
        let meta = ctx.class_meta.get(&TypeId::of::<T>()).map(|class| class.meta.clone());
        Ok(new_userdata(0, meta, Box::new(value)))
    }
    fn iter_step(_: &mut Runtime, item: Option<Value>) -> LResult<Value> {
        Ok(item.unwrap_or(Value::Nil))
    }
    fn error(rt: &mut Runtime, e: NativeError) -> LuauError {
        native_error(rt, e)
    }

    fn class_object<T: Methods<Self>>(ctx: &mut Runtime) -> LResult<Value> {
        if let Some(class) = ctx.class_meta.get(&TypeId::of::<T>()) {
            if let Value::Table(m) = table(&class.meta).get_str(b"__lumen_class") {
                return Ok(Value::Table(m));
            }
        }
        T::base_class(ctx)?;
        lumen_bind::register_class::<T>();
        let path = std::any::type_name::<T>();
        if let Some(loaded) = ctx.loaded_meta.iter().position(|(of, _)| of == path) {
            let (_, meta) = ctx.loaded_meta.swap_remove(loaded);
            ctx.class_meta.insert(TypeId::of::<T>(), ClassMeta { path, meta });
            return Self::class_object::<T>(ctx);
        }
        let mut members = Vec::new();
        T::base_members(&mut members);
        // A subclass builds its own instances.
        members.retain(|m| m.desc.role != lumen_bind::Role::Constructor);
        T::members(&mut members);
        let parts = ClassParts::collect(&members);
        let methods = parts.methods;
        let mut mt = Table::new();
        let getitem = parts.protos.get("getitem").cloned();
        let index = if parts.getters.is_empty() && getitem.is_none() {
            methods.clone()
        } else {
            new_entry("__index", entry_of!(class_index), vec![methods.clone(), table_or_nil(parts.getters), getitem.unwrap_or_default()])
        };
        mt.set_str("__index", index);
        let setitem = parts.protos.get("setitem").cloned();
        if !parts.setters.is_empty() || setitem.is_some() {
            let name = Value::str(T::DESC.name_for(Self::NAME));
            mt.set_str(
                "__newindex",
                new_entry("__newindex", entry_of!(class_newindex), vec![table_or_nil(parts.setters), setitem.unwrap_or_default(), name]),
            );
        }
        install_protocols::<T>(&mut mt, &parts.protos);
        mt.set_str("__type", Value::str(T::DESC.name_for(Self::NAME)));
        mt.set_str("__lumen_class", methods.clone());
        let mt = alloc(ObjKind::Table(mt));
        ctx.share_names(&mt);
        if let Value::Table(methods) = &methods {
            ctx.share_names(methods);
        }
        ctx.class_meta.insert(TypeId::of::<T>(), ClassMeta { path, meta: mt });
        Ok(methods)
    }

    fn module_object<M: Module<Self>>(ctx: &mut Runtime) -> LResult<Value> {
        let items = ModuleItems::<Luau>::of::<M>();
        let mut t = Table::new();
        for f in items.functions.iter().filter(|f| f.desc.exposed_to(Self::NAME)) {
            let name = f.desc.fixed_name(Self::NAME).unwrap_or(f.desc.name);
            t.set_str(name, new_bound(name, f.entry, f.desc));
        }
        for c in &items.classes {
            if c.desc.exposed_to(Self::NAME) {
                let v = (c.object)(ctx)?;
                t.set_str(c.desc.name_for(Self::NAME), v);
            }
        }
        for k in &items.constants {
            let v = (k.value)(ctx)?;
            t.set_str(k.name, v);
        }
        let m = new_table(t);
        if let Some(init) = items.init {
            init(ctx, &m)?;
        }
        if let Value::Table(m) = &m {
            ctx.share_names(m);
        }
        Ok(m)
    }
}
fn table_or_nil(t: Table) -> Value {
    if t.is_empty() {
        Value::Nil
    } else {
        new_table(t)
    }
}

/// A class's members sorted by how Luau exposes them; a later member of the same name (the
/// subclass's) replaces an earlier one (the base's).
struct ClassParts {
    methods: Value,
    getters: Table,
    setters: Table,
    protos: std::collections::HashMap<&'static str, Value>,
}

/// The protocols with a Luau mechanism (metamethods, `__index` / `__newindex`); every other
/// protocol is a method under its Rust name.
const LUAU_PROTOCOLS: &[&str] = &[
    "repr", "str", "len", "eq", "ne", "lt", "le", "gt", "ge", "call", "getitem", "setitem", "iter",
    "add", "radd", "sub", "rsub", "mul", "rmul", "truediv", "rtruediv", "floordiv", "rfloordiv",
    "mod", "rmod", "pow", "rpow", "neg",
];

impl ClassParts {
    fn collect(members: &[lumen_bind::FnItem<Luau>]) -> ClassParts {
        use lumen_bind::Role;
        let mut methods = Table::new();
        let mut getters = Table::new();
        let mut setters = Table::new();
        let mut protos = std::collections::HashMap::new();
        for m in members.iter().filter(|m| m.desc.exposed_to(Luau::NAME)) {
            let name = m.desc.fixed_name(Luau::NAME).unwrap_or(m.desc.name);
            match m.desc.role {
                Role::Constructor => methods.set_str("new", new_bound(name, m.entry, m.desc)),
                Role::Getter => getters.set_str(name, new_bound(name, m.entry, m.desc)),
                Role::Setter => {
                    let prop = match m.desc.fixed_name(Luau::NAME) {
                        Some(n) => n,
                        None => lumen_bind::setter_property(name),
                    };
                    setters.set_str(prop, new_bound(name, m.entry, m.desc))
                }
                Role::Proto("next") => {
                    let f = new_bound(name, m.entry, m.desc);
                    methods.set_str("next", f.clone());
                    protos.insert("next", f);
                }
                Role::Proto(p) if LUAU_PROTOCOLS.contains(&p) => {
                    protos.insert(p, new_bound(name, m.entry, m.desc));
                }
                _ => methods.set_str(name, new_bound(name, m.entry, m.desc)),
            }
        }
        ClassParts { methods: new_table(methods), getters, setters, protos }
    }
}

fn install_protocols<T: Class>(mt: &mut Table, protos: &std::collections::HashMap<&'static str, Value>) {
    let get = |p: &str| protos.get(p).cloned();
    if let Some(f) = get("str").or_else(|| get("repr")) {
        mt.set_str("__tostring", f);
        mt.set_str("__concat", new_entry("__concat", entry_of!(concat), Vec::new()));
    }
    if let Some(f) = get("len") {
        mt.set_str("__len", f);
    }
    if let Some(f) = get("call") {
        mt.set_str("__call", f);
    }
    if get("iter").is_some() || get("next").is_some() {
        mt.set_str("__iter", new_entry("__iter", entry_of!(class_iter), vec![get("iter").unwrap_or_default()]));
    }
    if let Some(f) = get("neg") {
        mt.set_str("__unm", f);
    }
    let binary: &[(&str, &str, &str, bool)] = &[
        ("__add", "add", "radd", false),
        ("__sub", "sub", "rsub", false),
        ("__mul", "mul", "rmul", false),
        ("__div", "truediv", "rtruediv", false),
        ("__idiv", "floordiv", "rfloordiv", false),
        ("__mod", "mod", "rmod", false),
        ("__pow", "pow", "rpow", false),
        // `a > b` is `b < a`: `gt` / `ge` serve a class value on the right.
        ("__lt", "lt", "gt", false),
        ("__le", "le", "ge", false),
        ("__eq", "eq", "eq", false),
    ];
    for &(event, fwd, refl, negate) in binary {
        let (f, r) = (get(fwd), get(refl));
        if f.is_some() || r.is_some() {
            mt.set_str(event, binop_native::<T>(event, f, r, negate));
        }
    }
    if get("eq").is_none() {
        if let Some(ne) = get("ne") {
            mt.set_str("__eq", binop_native::<T>("__eq", Some(ne.clone()), Some(ne), true));
        }
    }
}

fn binop_native<T: Class>(event: &'static str, fwd: Option<Value>, refl: Option<Value>, negate: bool) -> Value {
    new_entry(
        event,
        entry_of!(binop::<T>),
        vec![fwd.unwrap_or_default(), refl.unwrap_or_default(), Value::Bool(negate), Value::str(event)],
    )
}

fn is_instance<T: Class>(v: &Value) -> bool {
    let Value::Userdata(g) = v else { return false };
    matches!(&g.borrow().kind, ObjKind::Userdata(u) if lumen_bind::class_view::<T>(&*u.data).is_some())
}

/// A binary metamethod: the class value may be either operand. On the left it runs the
/// protocol (`mul`), on the right the reflected one (`rmul`), as Python dispatches them.
fn binop<T: Class>(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let ups = rt.callee_upvals();
    let a = args.first().cloned().unwrap_or_default();
    let b = args.get(1).cloned().unwrap_or_default();
    let r = if !ups[0].is_nil() && is_instance::<T>(&a) {
        rt.call(&ups[0], &[a, b])?
    } else if !ups[1].is_nil() && is_instance::<T>(&b) {
        rt.call(&ups[1], &[b, a])?
    } else {
        let event = match &ups[3] {
            Value::Str(s) => String::from_utf8_lossy(&s.as_bytes()[2..]).into_owned(),
            _ => String::new(),
        };
        let what = if matches!(event.as_str(), "lt" | "le") { "compare" } else { "perform arithmetic on" };
        let (ta, tb) = (type_name(rt, &a), type_name(rt, &b));
        return Err(LuauError::rt(format!("attempt to {what} {ta} and {tb} ({event})")));
    };
    let v = r.into_iter().next().unwrap_or_default();
    out.push(if matches!(ups[2], Value::Bool(true)) { Value::Bool(!v.truthy()) } else { v });
    Ok(())
}

/// `__concat` of a class with `str` / `repr`: both operands through `tostring`.
fn concat(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let a = crate::ops::tostring(rt, args.first().unwrap_or(&Value::Nil))?;
    let b = crate::ops::tostring(rt, args.get(1).unwrap_or(&Value::Nil))?;
    out.push(Value::Str(lumen_vm::string::ByteStr::join(&a, &b)));
    Ok(())
}

/// `__iter`: `iter` (or the value itself, for an iterator) gives the iterator; each step calls
/// its `next`, and `nil` ends the loop.
fn class_iter(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let ups = rt.callee_upvals();
    let this = args.first().cloned().unwrap_or_default();
    let it = if ups[0].is_nil() {
        this
    } else {
        rt.call(&ups[0], &[this])?.into_iter().next().unwrap_or_default()
    };
    out.push(new_entry("next", entry_of!(iter_step), Vec::new()));
    out.push(it);
    out.push(Value::Nil);
    Ok(())
}

pub(crate) fn iter_step(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let it = args.first().cloned().unwrap_or_default();
    let next = crate::ops::index(rt, &it, &Value::str("next"))?;
    let item = rt.call(&next, &[it])?.into_iter().next().unwrap_or_default();
    out.push(item);
    Ok(())
}

/// `__index` of a class with getters or a `getitem`: methods, then getters (properties), then
/// the item getter.
fn class_index(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let Some(f) = rt.callee.clone() else { return Ok(()) };
    let [this, key] = [0, 1].map(|i| args.get(i).unwrap_or(&NIL.0));
    out.push(class_get(rt, &f, this, key)?);
    Ok(())
}

/// `__newindex` of a class with setters or a `setitem`.
fn class_newindex(rt: &mut Runtime, args: &[Value], _: &mut Vec<Value>) -> LResult<()> {
    let Some(f) = rt.callee.clone() else { return Ok(()) };
    let [this, key, value] = [0, 1, 2].map(|i| args.get(i).unwrap_or(&NIL.0));
    class_set(rt, &f, this, key, value)
}

fn upvals_of(f: &Gc<Obj>, native: crate::obj::NativeFn) -> Option<&[Value]> {
    // SAFETY: nothing changes what a native function captured while a reference to that is live:
    // only `set_callee_upval` does, for natives that are none of a class.
    match unsafe { &payload(f).kind } {
        ObjKind::Native(n) if std::ptr::fn_addr_eq(n.f, native) => Some(&n.upvals),
        _ => None,
    }
}

/// The members that the `__index` handler `f` looks names up in, if it is that of a bound class.
pub(crate) fn class_members(f: &Gc<Obj>) -> Option<&[Value]> {
    upvals_of(f, class_index)
}

/// Whether `f` is the `__newindex` handler of a bound class.
pub(crate) fn sets_members(f: &Gc<Obj>) -> bool {
    upvals_of(f, class_newindex).is_some()
}

/// Call a member of a class as the class's handler does.
fn call_member(rt: &mut Runtime, f: &Value, args: &[Value]) -> LResult<Value> {
    let within = std::mem::replace(&mut rt.within, Within::Native);
    let mut out = rt.bufs.pop().unwrap_or_default();
    let r = rt.call_into(f, args, &mut out);
    rt.within = within;
    let first = out.drain(..).next().unwrap_or_default();
    rt.bufs.push(out);
    r.map(|()| first)
}

/// `this[key]` with `f`, the `__index` handler of its class.
pub(crate) fn class_get(rt: &mut Runtime, f: &Gc<Obj>, this: &Value, key: &Value) -> LResult<Value> {
    let Some([methods, getters, getitem]) = class_members(f) else { return Ok(Value::Nil) };
    let found = match methods {
        Value::Table(g) if table(g).meta.is_none() => table(g).get(key),
        // Its `__index` can lead back here.
        methods => {
            rt.enter_ccall()?;
            let found = crate::ops::index(rt, methods, key);
            rt.cnest -= 1;
            found?
        }
    };
    if !found.is_nil() {
        return Ok(found);
    }
    if let (Value::Table(g), Value::Str(_)) = (getters, key) {
        let getter = table(g).get(key);
        if !getter.is_nil() {
            return call_member(rt, &getter, std::slice::from_ref(this));
        }
    }
    if getitem.is_nil() {
        return Ok(Value::Nil);
    }
    call_member(rt, getitem, &[this.clone(), key.clone()])
}

/// `this[key] = value` with `f`, the `__newindex` handler of its class.
pub(crate) fn class_set(rt: &mut Runtime, f: &Gc<Obj>, this: &Value, key: &Value, value: &Value) -> LResult<()> {
    let Some([setters, setitem, class]) = upvals_of(f, class_newindex) else { return Ok(()) };
    if let (Value::Table(g), Value::Str(_)) = (setters, key) {
        let setter = table(g).get(key);
        if !setter.is_nil() {
            return call_member(rt, &setter, &[this.clone(), value.clone()]).map(drop);
        }
    }
    if !setitem.is_nil() {
        return call_member(rt, setitem, &[this.clone(), key.clone(), value.clone()]).map(drop);
    }
    let k = crate::ops::tostring(rt, key)?;
    let class = crate::ops::tostring(rt, class)?;
    Err(LuauError::rt(format!(
        "'{}' is not a settable property of {}",
        String::from_utf8_lossy(k.as_bytes()),
        String::from_utf8_lossy(class.as_bytes())
    )))
}

/// Install module `M` as the global `name` (or merge its functions into the globals when
/// `name` is `None`, as the base library does).
pub fn install_module<M: Module<Luau>>(rt: &mut Runtime, name: Option<&str>) -> LResult<Value> {
    let m = Luau::module_object::<M>(rt)?;
    match name {
        Some(n) => {
            rt.set_global(n, m.clone());
            crate::obj::table_mut(&native_table(rt)).set_str(n, m.clone());
        }
        None => {
            if let Value::Table(g) = &m {
                for (k, v) in table(g).entries() {
                    let _ = crate::obj::table_mut(&rt.globals).set(k, v);
                }
            }
        }
    }
    Ok(m)
}

/// Register module `M` for `require("<its Luau name>")` without a global; returns the module.
pub fn register_module<M: Module<Luau>>(rt: &mut Runtime) -> LResult<Value> {
    let m = Luau::module_object::<M>(rt)?;
    crate::obj::table_mut(&native_table(rt)).set_str(M::DESC.name_for(Luau::NAME), m.clone());
    Ok(m)
}

fn native_table(rt: &mut Runtime) -> Gc<Obj> {
    const KEY: &[u8] = b"_NATIVE_MODULES";
    let found = table(&rt.registry).get_str(KEY);
    let g = match found {
        Value::Table(g) => g,
        _ => {
            let t = new_table(Table::new());
            crate::obj::table_mut(&rt.registry).set_str("_NATIVE_MODULES", t.clone());
            t.as_table().cloned().expect("a table")
        }
    };
    g
}

/// A native module registered with [`register_module`] or [`install_module`] under `name`.
pub fn native_module(rt: &Runtime, name: &str) -> Option<Value> {
    let Value::Table(g) = table(&rt.registry).get_str(b"_NATIVE_MODULES") else {
        return None;
    };
    let m = table(&g).get_str(name.as_bytes());
    (!m.is_nil()).then_some(m)
}

impl lumen_bind::CallHost for Luau {
    fn check_callable(cx: &Cx<'_>, v: &Value, at: Slot) -> LResult<()> {
        let callable = match v {
            Value::Function(_) => true,
            _ => matches!(crate::ops::get_tm(cx.rt(), v, crate::table::Tm::Call), Value::Function(_)),
        };
        if callable {
            Ok(())
        } else {
            Err(cx.type_error(v, at, "function"))
        }
    }

    fn call_value(rt: &mut Runtime, f: &Value, args: Vec<Value>) -> LResult<Value> {
        rt.call_first(f, &args)
    }

    fn number(rt: &mut Runtime, v: &Value) -> LResult<f64> {
        crate::ops::to_number_in(v, rt.lua).ok_or_else(|| {
            LuauError::rt(format!("callback result of type {} is not a number", type_name(rt, v)))
        })
    }

    fn truth(_: &mut Runtime, v: &Value) -> LResult<bool> {
        Ok(v.truthy())
    }

    fn to_data(rt: &mut Runtime, v: &Value) -> LResult<lumen_bind::Data> {
        use lumen_bind::Data;
        Ok(match v {
            Value::Nil => Data::None,
            Value::Bool(b) => Data::Bool(*b),
            Value::Num(n) => Data::Float(*n),
            Value::Str(s) => match std::str::from_utf8(s.as_bytes()) {
                Ok(s) => Data::Str(s.to_owned()),
                Err(_) => Data::Bytes(s.as_bytes().to_vec()),
            },
            Value::Buffer(g) => match &g.borrow().kind {
                ObjKind::Buffer(b) => Data::Bytes(b.store.to_vec()),
                _ => Data::None,
            },
            Value::Table(g) => {
                let items: Vec<Value> = {
                    let t = table(g);
                    (1..=t.len() as i64).map(|i| t.get_int(i)).collect()
                };
                let mut out = Vec::with_capacity(items.len());
                for item in &items {
                    out.push(Self::to_data(rt, item)?);
                }
                Data::List(out)
            }
            _ => {
                let t = type_name(rt, v);
                return Err(LuauError::rt(format!("callback result of type {t} has no neutral value")));
            }
        })
    }
}

impl lumen_bind::StateHost for Luau {
    fn with_state<T: 'static, X>(cx: &Cx<'_>, f: impl FnOnce(&mut lumen_bind::State<T>) -> X) -> LResult<X> {
        Self::with_ctx(cx, |rt| match rt.state.get_mut(&TypeId::of::<T>()).and_then(|b| b.downcast_mut::<T>()) {
            Some(t) => Ok(f(lumen_bind::State::from_mut(t))),
            None => Err(LuauError::rt(format!(
                "no host state of type {} is installed",
                std::any::type_name::<T>()
            ))),
        })
    }
}

/// `#[op(async)]`: lumen-luau has no scheduler or worker threads, so the work runs when the
/// native is called and the call returns its result.
impl lumen_bind::SpawnHost for Luau {
    fn spawn_blocking<X: IntoRet<Self> + Send + 'static>(
        cx: &Cx<'_>,
        work: impl FnOnce() -> X + Send + 'static,
    ) -> LResult<Value> {
        let r = work();
        Self::with_ctx(cx, |rt| r.into_ret(rt))
    }

    fn async_ret(_: &Cx<'_>, r: LResult<Value>) -> LResult<Value> {
        r
    }
}

/// The largest integer every `f64` below it represents exactly (2^53).
const MAX_EXACT: i64 = 1 << 53;

/// `d` as an integer, when it is one and lies within the exact range of a Luau number (the
/// argument error otherwise).
fn exact_int(d: f64) -> Result<i128, &'static str> {
    if d.fract() != 0.0 || d.is_nan() {
        return Err("number has no integer representation");
    }
    if d.abs() > MAX_EXACT as f64 {
        return Err("number out of range");
    }
    Ok(d as i128)
}

/// The neutral name of an error kind (`error.kind` of a native error in Luau).
fn kind_name(k: lumen_bind::ErrorKind) -> &'static str {
    use lumen_bind::ErrorKind as K;
    match k {
        K::Type => "type",
        K::Value => "value",
        K::Overflow => "overflow",
        K::Index => "index",
        K::Key => "key",
        K::ZeroDivision => "zero_division",
        K::Runtime => "runtime",
        K::Buffer => "buffer",
        K::Memory => "memory",
        K::Os(_) => "os",
        K::NotImplemented => "not_implemented",
        K::Named(n) => n,
    }
}

/// A [`NativeError`] as a Luau error value: a table with `message`, `kind`, `code` (from
/// `with_code`), `errno` (OS errors) and the error's properties, whose `tostring` is the message.
pub fn native_error(rt: &mut Runtime, e: NativeError) -> LuauError {
    let mut t = Table::new();
    t.set_str("message", Value::str(e.message.as_ref()));
    t.set_str("kind", Value::str(kind_name(e.kind)));
    if let Some(code) = &e.code {
        t.set_str("code", Value::str(code.as_ref()));
    }
    if let lumen_bind::ErrorKind::Os(n) = e.kind {
        t.set_str("errno", Value::Num(n as f64));
    }
    for (name, data) in e.props {
        if let Ok(v) = <lumen_bind::Data as IntoRet<Luau>>::into_ret(data, rt) {
            t.set_str(&name, v);
        }
    }
    t.meta = Some(error_meta(rt));
    LuauError::thrown(new_table(t))
}

fn error_meta(rt: &mut Runtime) -> Gc<Obj> {
    const KEY: &[u8] = b"lumen_bind.error";
    let found = table(&rt.registry).get_str(KEY);
    if let Value::Table(m) = found {
        return m;
    }
    let mut mt = Table::new();
    mt.set_str("__tostring", new_entry("__tostring", entry_of!(error_tostring), Vec::new()));
    let m = alloc(ObjKind::Table(mt));
    crate::obj::table_mut(&rt.registry).set_str("lumen_bind.error", Value::Table(m.clone()));
    m
}

fn error_tostring(_: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let msg = match args.first() {
        Some(Value::Table(g)) => table(g).get_str(b"message"),
        _ => Value::Nil,
    };
    out.push(msg);
    Ok(())
}
