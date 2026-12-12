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
use crate::obj::{alloc, new_native, new_table, new_userdata, table, Obj, ObjKind};
use crate::ops::{to_number, type_name};
use crate::runtime::Runtime;
use crate::table::Table;
use crate::value::Value;
use lumen_bind::{
    BigInt, Class, FnDesc, FromArg, Host, Index, IntKind, IntoError, IntoRet, Methods, Module,
    ModuleItems, Native, NativeError, NextRet, Slot,
};
use lumen_vm::heap::{Gc, Ref, RefMut};
use std::any::{Any, TypeId};
use std::cell::RefCell;

/// The Luau host.
pub struct Luau;

/// Light userdata tag that marks a multiple result in flight (Luau tags stay below 128).
const MULTI_TAG: u8 = 255;

trait Guard {}
impl<T> Guard for T {}

/// The per-call context.
pub struct Cx<'s> {
    rt: *mut Runtime,
    args: &'s [Value],
    this: &'s Value,
    desc: &'static FnDesc,
    recv: bool,
    // Declared before `keep`: borrow guards drop before the objects they borrow.
    guards: RefCell<Vec<Box<dyn Guard>>>,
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

    /// `luaL_argerror`.
    pub fn arg_error(&self, at: Slot, msg: &str) -> LuauError {
        LuauError::rt(format!(
            "invalid argument #{} to '{}' ({msg})",
            self.argn(at),
            self.fname()
        ))
    }

    /// `luaL_typeerror`.
    pub fn type_error(&self, v: &Value, at: Slot, expected: &str) -> LuauError {
        if std::ptr::eq(v, &ABSENT.0) {
            LuauError::rt(format!(
                "missing argument #{} to '{}' ({expected} expected)",
                self.argn(at),
                self.fname()
            ))
        } else {
            self.arg_error(at, &format!("{expected} expected, got {}", type_name(self.rt(), v)))
        }
    }

    /// Hold a borrow guard of an object kept by [`Cx::keep`] until the call returns.
    fn guard<G: Guard>(&self, g: G) {
        // SAFETY: the guard borrows an object boxed in `keep`, which outlives `guards`.
        let g: Box<dyn Guard + '_> = Box::new(g);
        let g = unsafe { std::mem::transmute::<Box<dyn Guard + '_>, Box<dyn Guard>>(g) };
        self.guards.borrow_mut().push(g);
    }

    /// Keep `b` alive until the call returns; returns a reference into it.
    fn keep<T: Any>(&self, b: Box<T>) -> &'s T {
        let p: *const T = &*b;
        self.keep.borrow_mut().push(b);
        // SAFETY: the box is owned by `keep` until the context drops, after the call.
        unsafe { &*p }
    }
}

/// Run the native `N`.
fn call<N: Native<Luau>>(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let recv = N::DESC.role.has_receiver();
    let (this, args) = if recv {
        (args.first().unwrap_or(&ABSENT.0), args.get(1..).unwrap_or(&[]))
    } else {
        (&NIL.0, args)
    };
    let mark = rt.tuples.len();
    let r = {
        let cx = Cx {
            rt,
            args,
            this,
            desc: N::DESC,
            recv,
            guards: RefCell::new(Vec::new()),
            keep: RefCell::new(Vec::new()),
        };
        N::call(&cx)
    };
    let r = r.map(|v| spread(rt, v, out));
    rt.tuples.truncate(mark);
    r
}

fn marker(rt: &mut Runtime, items: Vec<Value>) -> Value {
    rt.tuples.push(items);
    Value::LightUserdata(MULTI_TAG, rt.tuples.len() - 1)
}

fn take_marker(rt: &mut Runtime, v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::LightUserdata(MULTI_TAG, i) => rt.tuples.get_mut(*i).map(std::mem::take),
        _ => None,
    }
}

/// A tuple nested in a list or tuple becomes a table.
fn materialize(rt: &mut Runtime, items: Vec<Value>) -> Vec<Value> {
    items
        .into_iter()
        .map(|v| match take_marker(rt, &v) {
            Some(inner) => {
                let inner = materialize(rt, inner);
                new_table(Table::from_array(inner))
            }
            None => v,
        })
        .collect()
}

fn spread(rt: &mut Runtime, v: Value, out: &mut Vec<Value>) {
    match take_marker(rt, &v) {
        Some(items) => {
            let items = materialize(rt, items);
            out.extend(items);
        }
        None => out.push(v),
    }
}

/// Multiple results of a native (`select`, `unpack`, `string.byte`).
pub struct Multi(pub Vec<Value>);

impl IntoRet<Luau> for Multi {
    const MAY_RUN: bool = false;
    fn into_ret(self, ctx: &mut Runtime) -> LResult<Value> {
        Ok(marker(ctx, self.0))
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

fn class_instance<'c, 's, T: Class>(cx: &'c Cx<'s>, v: &'c Value, at: Slot, mutable: bool) -> LResult<*mut T> {
    let Value::Userdata(g) = v else {
        return Err(cx.type_error(v, at, T::DESC.name_for(Luau::NAME)));
    };
    let g = cx.keep(Box::new(g.clone()));
    let conflict = || cx.arg_error(at, "object is already in use");
    if mutable {
        let mut r: RefMut<'_, Obj> = g.try_borrow_mut().map_err(|_| conflict())?;
        let ObjKind::Userdata(u) = &mut r.kind else {
            return Err(cx.type_error(v, at, T::DESC.name_for(Luau::NAME)));
        };
        let p: *mut T = u
            .data
            .downcast_mut::<T>()
            .ok_or_else(|| cx.type_error(v, at, T::DESC.name_for(Luau::NAME)))?;
        cx.guard(r);
        Ok(p)
    } else {
        let r: Ref<'_, Obj> = g.try_borrow().map_err(|_| conflict())?;
        let ObjKind::Userdata(u) = &r.kind else {
            return Err(cx.type_error(v, at, T::DESC.name_for(Luau::NAME)));
        };
        let p = u
            .data
            .downcast_ref::<T>()
            .ok_or_else(|| cx.type_error(v, at, T::DESC.name_for(Luau::NAME)))? as *const T
            as *mut T;
        cx.guard(r);
        Ok(p)
    }
}

impl Host for Luau {
    const NAME: &'static str = "luau";
    type Value = Value;
    type Error = LuauError;
    type Ctx = Runtime;
    type Cx<'s> = Cx<'s>;
    type Entry = crate::obj::NativeFn;

    fn entry<N: Native<Self>>() -> Self::Entry {
        call::<N>
    }

    fn bind<'c, const N: usize>(cx: &'c Cx<'_>) -> LResult<[Option<&'c Value>; N]> {
        let mut out = [None; N];
        for (i, p) in cx.desc.named().enumerate().take(N) {
            out[i] = match cx.args.get(i) {
                Some(Value::Nil) if p.optional() => None,
                a => a,
            };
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
        to_number(v).ok_or_else(|| cx.type_error(v, at, "number"))
    }
    fn to_int(cx: &Cx<'_>, v: &Value, at: Slot, kind: IntKind) -> LResult<i128> {
        let d = to_number(v).ok_or_else(|| cx.type_error(v, at, "number"))?;
        if d.is_nan() {
            return Ok(0);
        }
        let t = d.trunc();
        if !kind.signed && kind.bits <= 32 {
            // `luai_num2unsigned`: through a 64-bit integer, wrapping.
            return Ok(((t as i64) as u64 & ((1u64 << kind.bits) - 1)) as i128);
        }
        // Out of range saturates (C leaves it undefined; Luau's fast paths and arm64 saturate).
        Ok((t as i128).clamp(kind.min(), kind.max()))
    }
    fn to_index(cx: &Cx<'_>, v: &Value, at: Slot) -> LResult<Index> {
        let d = to_number(v).ok_or_else(|| cx.type_error(v, at, "number"))?;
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
        Err(cx.type_error(v, at, "integer"))
    }
    fn to_bool(_: &Cx<'_>, v: &Value, _: Slot) -> LResult<bool> {
        Ok(v.truthy())
    }
    fn is_true(v: &Value) -> bool {
        matches!(v, Value::Bool(true))
    }
    fn to_str<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> LResult<&'c str> {
        let b = Self::to_bytes(cx, v, at)?;
        std::str::from_utf8(b).map_err(|_| cx.arg_error(at, "string is not valid UTF-8"))
    }
    fn to_bytes<'c>(cx: &'c Cx<'_>, v: &'c Value, at: Slot) -> LResult<&'c [u8]> {
        match v {
            Value::Str(s) => Ok(s.as_bytes()),
            Value::Num(n) => Ok(cx.keep(Box::new(crate::number::num_to_string(*n))).as_bytes()),
            _ => Err(cx.type_error(v, at, "string")),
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
                let items: Vec<Value> = (1..=t.len() as i64).map(|i| t.get_int(i)).collect();
                Ok(&cx.keep(Box::new(items))[..])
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
        marker(ctx, Vec::new())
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
    fn from_int(_: &mut Runtime, n: i128) -> LResult<Value> {
        Ok(Value::Num(n as f64))
    }
    fn from_bigint(_: &mut Runtime, n: BigInt) -> Value {
        Value::Num(n.to_f64())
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
        let items = materialize(ctx, items);
        new_table(Table::from_array(items))
    }
    fn from_tuple(ctx: &mut Runtime, items: Vec<Value>) -> Value {
        marker(ctx, items)
    }
    fn new_instance<T: Class>(ctx: &mut Runtime, value: T) -> LResult<Value> {
        let meta = ctx.class_meta.get(&TypeId::of::<T>()).cloned();
        Ok(new_userdata(0, meta, Box::new(value)))
    }
    fn iter_step(_: &mut Runtime, item: Option<Value>) -> LResult<Value> {
        Ok(item.unwrap_or(Value::Nil))
    }
    fn error(_: &mut Runtime, e: NativeError) -> LuauError {
        LuauError::rt(e.message.as_ref())
    }

    fn class_object<T: Methods<Self>>(ctx: &mut Runtime) -> LResult<Value> {
        use lumen_bind::Role;
        let mut members = Vec::new();
        T::members(&mut members);
        let mut methods = Table::new();
        let mut mt = Table::new();
        let mut getitem = None;
        for m in members.iter().filter(|m| m.desc.exposed_to(Self::NAME)) {
            let name = m.desc.fixed_name(Self::NAME).unwrap_or(m.desc.name);
            let f = new_native(name, m.entry, Vec::new());
            match m.desc.role {
                Role::Constructor => methods.set_str("new", f),
                Role::Setter => methods.set_str(&format!("set_{name}"), f),
                Role::Proto("getitem") => getitem = getitem.or(Some(f)),
                Role::Proto(p) => {
                    let event = match p {
                        "repr" | "str" => "__tostring",
                        "len" => "__len",
                        "eq" => "__eq",
                        "lt" => "__lt",
                        "le" => "__le",
                        "call" => "__call",
                        "setitem" => "__newindex",
                        "add" => "__add",
                        "sub" => "__sub",
                        "mul" => "__mul",
                        "truediv" => "__div",
                        "floordiv" => "__idiv",
                        "mod" => "__mod",
                        "pow" => "__pow",
                        "neg" => "__unm",
                        _ => continue,
                    };
                    if mt.get_str(event.as_bytes()).is_nil() {
                        mt.set_str(event, f);
                    }
                }
                _ => methods.set_str(name, f),
            }
        }
        let methods = new_table(methods);
        let index = match getitem {
            Some(g) => new_native("__index", <Self as Host>::entry::<class_index::Op>(), vec![methods.clone(), g]),
            None => methods.clone(),
        };
        mt.set_str("__index", index);
        mt.set_str("__type", Value::str(T::DESC.name_for(Self::NAME)));
        let mt = alloc(ObjKind::Table(mt));
        ctx.class_meta.insert(TypeId::of::<T>(), mt);
        Ok(methods)
    }

    fn module_object<M: Module<Self>>(ctx: &mut Runtime) -> LResult<Value> {
        let items = ModuleItems::<Luau>::of::<M>();
        let mut t = Table::new();
        for f in items.functions.iter().filter(|f| f.desc.exposed_to(Self::NAME)) {
            let name = f.desc.fixed_name(Self::NAME).unwrap_or(f.desc.name);
            t.set_str(name, new_native(name, f.entry, Vec::new()));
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
        Ok(m)
    }
}

/// `__index` of a class with a `#[proto(getitem)]`: the methods first, then the item getter.
#[lumen_bind::op(name = "__index")]
fn class_index(rt: &mut crate::runtime::LuauCtx, this: Value, key: Value) -> LResult<Value> {
    let ups = rt.callee_upvals();
    let found = crate::ops::index(rt, &ups[0], &key)?;
    if !found.is_nil() {
        return Ok(found);
    }
    Ok(rt.call(&ups[1], &[this, key])?.into_iter().next().unwrap_or_default())
}

/// Install module `M` as the global `name` (or merge its functions into the globals when
/// `name` is `None`, as the base library does).
pub fn install_module<M: Module<Luau>>(rt: &mut Runtime, name: Option<&str>) -> LResult<Value> {
    let m = Luau::module_object::<M>(rt)?;
    match name {
        Some(n) => rt.set_global(n, m.clone()),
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
